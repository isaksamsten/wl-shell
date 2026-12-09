//! `bus:own` and `bus:export` against a private bus (skipped without
//! `dbus-daemon`): calls, late replies, errors, properties, signals,
//! introspection, names lost and taken, and names kept over a reload.
//!
//! One test, since the runtime's bus is the process's (the first
//! `DBUS_SESSION_BUS_ADDRESS` it sees).

use std::collections::HashMap;
use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures_lite::StreamExt;
use wl_shell_lua::{Event, InstanceSpec, Reply, RequestKind, Role, Runtime, Settings, Source};
use zbus::zvariant::{OwnedValue, Value};
use zbus::{Connection, MatchRule, MessageStream};

struct Daemon(Child);

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn daemon() -> Option<(Daemon, String)> {
    let mut child = Command::new("dbus-daemon")
        .args(["--session", "--nofork", "--print-address=1"])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut line = String::new();
    BufReader::new(child.stdout.take()?)
        .read_line(&mut line)
        .ok()?;
    let address = line.trim().to_string();
    (!address.is_empty()).then(|| (Daemon(child), address))
}

const PLUGIN: &str = r#"
local bus = shell.dbus.session()
local got = {}
local function put(k, v) got[k] = v; shell.redraw() end
local gen, notes, title, obj = nil, {}, 'none', nil
local notifications

local function export()
  obj = bus:export('/org/example/Notes', 'org.example.Notes', {
    methods = {
      Add = { 's', 'u', function(args, call)
        notes[#notes + 1] = args[1]
        obj:signal('Added', { #notes, args[1] })
        return #notes
      end },
      Gen = { '', 's', function() return gen end },
      Sender = { '', 's', function(args, call) return call.sender end },
      Later = { 's', 's', function(args, call)
        shell.timer(50, function() call:reply(args[1] .. '!') end)
        return call:later()
      end },
      Fail = { '', '', function() error({ name = 'org.example.Error.Nope', message = 'nope' }) end },
      Broken = { '', '', function() error('broken', 0) end },
      Wrong = { '', 'u', function() return 'text' end },
      Hints = { 'a{sv}', 's', function(args) return args[1].urgency .. ':' .. args[1].category end },
      Crash = { '', '', function() while true do end end },
    },
    signals = { Added = 'us' },
    properties = {
      Count = { 'u', get = function() return #notes end },
      Title = { 's', get = function() return title end,
                set = function(v) title = v; obj:changed('Title') end },
    },
  })
  notifications = bus:export('/org/freedesktop/Notifications', 'org.freedesktop.Notifications', {
    methods = {
      Notify = { 'susssasa{sv}i', 'u', function(args)
        local hints = args[7]
        assert(hints.urgency == 2)
        if hints['image-data'] == nil then return 0 end
        assert(type(hints['image-data']) == 'userdata')
        got.image = hints['image-data']
        return 42
      end },
    },
  })
  local ok, err = pcall(bus.export, bus, '/org/example/Notes', 'org.example.Notes', {})
  put('again', not ok and tostring(err):match('exported already') and 'refused' or tostring(err))
end

local function own(name, opts)
  opts = opts or {}
  opts.on_acquired = function() put(name, 'acquired') end
  opts.on_lost = function(why) put(name, why) end
  bus:own('org.example.' .. name, opts)
end

return {
  services = { 'org.example.Notes' },
  setup = function(opts)
    gen = opts.gen
    if opts.none then return end
    if (opts.delay or 0) > 0 then shell.timer(opts.delay, export) else export() end
    own('Notes')
    own('Taken')
    own('Yield', { allow_replacement = true })
    local ok, err = pcall(bus.own, bus, 'org.example.Notes')
    put('twice', not ok and tostring(err):match('owned already') and 'refused' or tostring(err))
  end,
  label = function() return shell.json.encode { Notes=got.Notes, Taken=got.Taken, Yield=got.Yield, twice=got.twice, again=got.again } end,
  popup = function() return shell.ui.image { pixels = got.image } end,
}
"#;

const NAME: &str = "org.example.Notes";
const PATH: &str = "/org/example/Notes";
const IFACE: &str = "org.example.Notes";
const ID: &str = "plugin:notes";
const WAIT: Duration = Duration::from_secs(10);

fn spec(options: serde_json::Value) -> InstanceSpec {
    InstanceSpec {
        id: ID.into(),
        plugin: "notes".into(),
        source: Source::Code {
            name: "notes".into(),
            code: Arc::from(PLUGIN),
        },
        // A plugin table: kept for its `services`.
        role: Role::Plugin,
        app: None,
        options,
        budget: 1_000_000,
        shared: false,
    }
}

fn label(rt: &Runtime, recv: &Receiver<Event>) -> serde_json::Value {
    let Some(ticket) = rt.request(ID, RequestKind::Label, Duration::from_secs(5)) else {
        return serde_json::Value::Null;
    };
    let end = Instant::now() + Duration::from_secs(5);
    while let Ok(e) = recv.recv_timeout(end.saturating_duration_since(Instant::now())) {
        if let Event::Answer(a) = e
            && a.id == ticket.id
        {
            return match a.result {
                Ok(Reply::Label(Some(l))) => serde_json::from_str(&l).unwrap(),
                _ => serde_json::Value::Null,
            };
        }
    }
    serde_json::Value::Null
}

/// Until the plugin's label has `key` = `want`.
fn until_label(rt: &Runtime, recv: &Receiver<Event>, key: &str, want: &str) {
    let end = Instant::now() + WAIT;
    loop {
        let got = label(rt, recv);
        if got[key] == want {
            return;
        }
        assert!(Instant::now() < end, "{key}: got {got}, want {want}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn block<T>(f: impl Future<Output = T>) -> T {
    async_io::block_on(f)
}

/// Call `method` on the plugin's object.
fn call<B>(conn: &Connection, method: &str, body: &B) -> zbus::Result<zbus::Message>
where
    B: serde::Serialize + zbus::zvariant::DynamicType,
{
    block(conn.call_method(Some(NAME), PATH, Some(IFACE), method, body))
}

fn text(conn: &Connection, method: &str) -> zbus::Result<String> {
    call(conn, method, &())?.body().deserialize()
}

/// The error a call failed with: its name and text.
fn error(r: zbus::Result<zbus::Message>) -> (String, String) {
    match r {
        Err(zbus::Error::MethodError(name, text, _)) => {
            (name.to_string(), text.unwrap_or_default())
        }
        r => panic!("expected an error, got {r:?}"),
    }
}

fn has_owner(conn: &Connection, name: &str) -> bool {
    let reply = block(conn.call_method(
        Some("org.freedesktop.DBus"),
        "/org/freedesktop/DBus",
        Some("org.freedesktop.DBus"),
        "NameHasOwner",
        &(name,),
    ))
    .unwrap();
    reply.body().deserialize().unwrap()
}

fn owner(conn: &Connection, name: &str) -> String {
    let reply = block(conn.call_method(
        Some("org.freedesktop.DBus"),
        "/org/freedesktop/DBus",
        Some("org.freedesktop.DBus"),
        "GetNameOwner",
        &(name,),
    ))
    .unwrap();
    reply.body().deserialize().unwrap()
}

/// Until `name` has an owner (`owned`) or not.
fn until_owner(conn: &Connection, name: &str, owned: bool, within: Duration) {
    let end = Instant::now() + within;
    while has_owner(conn, name) != owned {
        assert!(Instant::now() < end, "{name}: owned should be {owned}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn introspect(conn: &Connection, path: &str) -> String {
    let reply = block(conn.call_method(
        Some(NAME),
        path,
        Some("org.freedesktop.DBus.Introspectable"),
        "Introspect",
        &(),
    ))
    .unwrap();
    reply.body().deserialize().unwrap()
}

fn property(conn: &Connection, method: &str, body: &(&str, &str)) -> zbus::Result<zbus::Message> {
    block(conn.call_method(
        Some(NAME),
        PATH,
        Some("org.freedesktop.DBus.Properties"),
        method,
        body,
    ))
}

/// The next signal on `stream`, as its member and body.
fn signal(stream: &mut MessageStream) -> zbus::Message {
    block(futures_lite::future::or(
        async { stream.next().await.unwrap().unwrap() },
        async {
            async_io::Timer::after(WAIT).await;
            panic!("no signal in time")
        },
    ))
}

#[test]
fn a_plugin_serves_a_bus_name() {
    let Some((_daemon, address)) = daemon() else {
        eprintln!("no dbus-daemon: skipped");
        return;
    };
    unsafe { std::env::set_var("DBUS_SESSION_BUS_ADDRESS", &address) };
    let client = block(async {
        let conn = zbus::connection::Builder::address(address.as_str())?
            .build()
            .await?;
        // Another program's: the plugin can't have it.
        conn.request_name("org.example.Taken").await?;
        Ok::<_, zbus::Error>(conn)
    })
    .unwrap();
    let rule = |member: &str| {
        MatchRule::builder()
            .msg_type(zbus::message::Type::Signal)
            .path(PATH)
            .unwrap()
            .member(member.to_string())
            .unwrap()
            .build()
    };
    let mut added = block(MessageStream::for_match_rule(rule("Added"), &client, None)).unwrap();
    let mut changed = block(MessageStream::for_match_rule(
        rule("PropertiesChanged"),
        &client,
        None,
    ))
    .unwrap();

    let (send, recv) = channel();
    let send = Mutex::new(send);
    let rt = Runtime::new(Settings::default(), move |e| {
        let _ = send.lock().unwrap().send(e);
    })
    .unwrap();
    rt.configure(vec![spec(serde_json::json!({ "gen": "1" }))]);
    until_label(&rt, &recv, "Notes", "acquired");
    until_label(&rt, &recv, "Taken", "exists");
    until_label(&rt, &recv, "Yield", "acquired");
    let got = label(&rt, &recv);
    assert_eq!(
        (got["twice"].as_str(), got["again"].as_str()),
        (Some("refused"), Some("refused"))
    );

    // Calls, and a signal.
    let n: u32 = call(&client, "Add", &("a",))
        .unwrap()
        .body()
        .deserialize()
        .unwrap();
    assert_eq!(n, 1);
    let s = signal(&mut added);
    assert_eq!(
        s.body().deserialize::<(u32, String)>().unwrap(),
        (1, "a".into())
    );
    let n: u32 = call(&client, "Add", &("b",))
        .unwrap()
        .body()
        .deserialize()
        .unwrap();
    assert_eq!(n, 2);
    assert_eq!(text(&client, "Gen").unwrap(), "1");
    assert_eq!(
        text(&client, "Sender").unwrap(),
        client.unique_name().unwrap().as_str()
    );
    let later: String = call(&client, "Later", &("x",))
        .unwrap()
        .body()
        .deserialize()
        .unwrap();
    assert_eq!(later, "x!");
    let mut hints: HashMap<&str, Value> = HashMap::new();
    hints.insert("urgency", Value::U8(2));
    hints.insert("category", Value::from("im"));
    let h: String = call(&client, "Hints", &(hints,))
        .unwrap()
        .body()
        .deserialize()
        .unwrap();
    assert_eq!(h, "2:im");

    // Notification image variants are decoded on the bus worker and arrive
    // as shared pixels, not Lua strings. A malformed hint is ignored.
    let notify = |stride| {
        let pixels = zbus::zvariant::Structure::from((
            1i32,
            1i32,
            stride,
            true,
            8i32,
            4i32,
            vec![220u8, 0, 40, 128],
        ));
        let hints = HashMap::from([
            ("image-data", Value::from(pixels)),
            ("urgency", Value::U8(2)),
        ]);
        let reply = block(client.call_method(
            Some(NAME),
            "/org/freedesktop/Notifications",
            Some("org.freedesktop.Notifications"),
            "Notify",
            &(
                "Demo",
                0u32,
                "",
                "Summary",
                "Body",
                Vec::<String>::new(),
                hints,
                0i32,
            ),
        ))
        .unwrap();
        reply.body().deserialize::<u32>().unwrap()
    };
    assert_eq!(notify(2), 0);
    assert_eq!(notify(4), 42);
    let ticket = rt.request(ID, RequestKind::Popup, WAIT).unwrap();
    let node = loop {
        if let Event::Answer(a) = recv.recv_timeout(WAIT).unwrap()
            && a.id == ticket.id
        {
            let Reply::Popup(Some(node)) = a.result.unwrap() else {
                panic!("expected a tree");
            };
            break node;
        }
    };
    assert!(
        matches!(&node.kind, wl_shell_lua::ui::Kind::Image { pixels: Some(image), .. } if image.data == [20, 0, 110, 128])
    );

    // Errors.
    assert_eq!(
        error(call(&client, "Fail", &())),
        ("org.example.Error.Nope".into(), "nope".into())
    );
    assert_eq!(
        error(call(&client, "Broken", &())),
        ("org.freedesktop.DBus.Error.Failed".into(), "broken".into())
    );
    assert_eq!(
        error(call(&client, "Wrong", &())).0,
        "org.freedesktop.DBus.Error.Failed"
    );
    assert_eq!(
        error(call(&client, "Add", &(5u32,))).0,
        "org.freedesktop.DBus.Error.InvalidArgs"
    );
    assert_eq!(
        error(call(&client, "Nope", &())).0,
        "org.freedesktop.DBus.Error.UnknownMethod"
    );
    let elsewhere = block(client.call_method(Some(NAME), "/nowhere", Some(IFACE), "Gen", &()));
    assert_eq!(
        error(elsewhere).0,
        "org.freedesktop.DBus.Error.UnknownObject"
    );
    block(client.call_method(
        Some(NAME),
        PATH,
        Some("org.freedesktop.DBus.Peer"),
        "Ping",
        &(),
    ))
    .unwrap();

    // Properties.
    let count: OwnedValue = property(&client, "Get", &(IFACE, "Count"))
        .unwrap()
        .body()
        .deserialize()
        .unwrap();
    assert_eq!(u32::try_from(count).unwrap(), 2);
    let all: HashMap<String, OwnedValue> = block(client.call_method(
        Some(NAME),
        PATH,
        Some("org.freedesktop.DBus.Properties"),
        "GetAll",
        &(IFACE,),
    ))
    .unwrap()
    .body()
    .deserialize()
    .unwrap();
    assert_eq!(all.len(), 2);
    block(client.call_method(
        Some(NAME),
        PATH,
        Some("org.freedesktop.DBus.Properties"),
        "Set",
        &(IFACE, "Title", Value::from("Hello")),
    ))
    .unwrap();
    let s = signal(&mut changed);
    let (iface, props, _): (String, HashMap<String, OwnedValue>, Vec<String>) =
        s.body().deserialize().unwrap();
    assert_eq!(iface, IFACE);
    assert_eq!(
        String::try_from(props["Title"].try_clone().unwrap()).unwrap(),
        "Hello"
    );
    let set = block(client.call_method(
        Some(NAME),
        PATH,
        Some("org.freedesktop.DBus.Properties"),
        "Set",
        &(IFACE, "Count", Value::U32(7)),
    ));
    assert_eq!(error(set).0, "org.freedesktop.DBus.Error.PropertyReadOnly");
    let get = property(&client, "Get", &(IFACE, "Nope"));
    assert_eq!(error(get).0, "org.freedesktop.DBus.Error.UnknownProperty");

    // Introspection.
    let root = introspect(&client, "/");
    assert!(root.contains("<node name=\"org\"/>"), "{root}");
    let xml = introspect(&client, PATH);
    assert!(
        xml.contains("<interface name=\"org.example.Notes\">"),
        "{xml}"
    );
    assert!(xml.contains("<method name=\"Add\">"), "{xml}");
    assert!(xml.contains("<signal name=\"Added\">"), "{xml}");
    assert!(
        xml.contains("<property name=\"Title\" type=\"s\" access=\"readwrite\"/>"),
        "{xml}"
    );

    // A name another program takes over.
    block(client.request_name_with_flags(
        "org.example.Yield",
        zbus::fdo::RequestNameFlags::ReplaceExisting.into(),
    ))
    .unwrap();
    until_label(&rt, &recv, "Yield", "taken");

    // A reload keeps the name, and holds calls until the new state
    // exports again.
    let before = owner(&client, NAME);
    rt.configure(vec![spec(serde_json::json!({ "gen": "2", "delay": 300 }))]);
    let end = Instant::now() + WAIT;
    loop {
        let g = text(&client, "Gen").expect("a call during the reload");
        if g == "2" {
            break;
        }
        assert!(Instant::now() < end, "still {g}");
    }
    assert_eq!(owner(&client, NAME), before);
    until_label(&rt, &recv, "Notes", "acquired");
    let count: OwnedValue = property(&client, "Get", &(IFACE, "Count"))
        .unwrap()
        .body()
        .deserialize()
        .unwrap();
    assert_eq!(u32::try_from(count).unwrap(), 0);

    // A state that fails releases its names at once (and gets them
    // again once it restarts).
    let crashed = call(&client, "Crash", &());
    assert!(crashed.is_err());
    until_owner(&client, NAME, false, Duration::from_millis(900));
    until_owner(&client, NAME, true, WAIT);
    // (It exports 300 ms after it owns the name.)
    until_label(&rt, &recv, "again", "refused");
    assert_eq!(text(&client, "Gen").unwrap(), "2");

    // A new state that doesn't take them up: calls fail, and the names
    // go, once the old state's time is up.
    let reloaded = Instant::now();
    rt.configure(vec![spec(serde_json::json!({ "gen": "3", "none": true }))]);
    // (The old state may answer one more before it goes.)
    let held = loop {
        match call(&client, "Gen", &()) {
            Ok(_) => assert!(reloaded.elapsed() < Duration::from_secs(1)),
            r => break error(r),
        }
    };
    assert_eq!(held.0, "org.freedesktop.DBus.Error.UnknownObject");
    assert!(
        reloaded.elapsed() >= Duration::from_secs(4),
        "{:?}",
        reloaded.elapsed()
    );
    until_owner(&client, NAME, false, Duration::from_secs(2));

    // Stopping it releases them at once.
    rt.configure(vec![spec(serde_json::json!({ "gen": "4" }))]);
    until_owner(&client, NAME, true, WAIT);
    rt.configure(vec![]);
    until_owner(&client, NAME, false, Duration::from_millis(900));
}
