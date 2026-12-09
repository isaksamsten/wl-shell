//! The notifications plugin as the notification server on a
//! private bus (skipped without `dbus-daemon`): Notify shows banners and
//! keeps a history, replaces in place, actions and closing say so on the
//! bus, other plugins post, do not disturb holds banners back but for
//! critical ones, the history opens as an area, and the tile is a stack
//! of cards, one per sender with unread notifications.
//!
//! One test, since the runtime's bus is the process's.

use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures_lite::StreamExt;
use serde_json::json;
use wl_shell_lua::channel::PopupEvent;
use wl_shell_lua::ui::{Cmd, Color, Drive, Easing, Kind, Node};
use wl_shell_lua::{
    AreaKind, Attention, Banner, BannerPriority, Event, InstanceSpec, Message, Reply, RequestId,
    RequestKind, Role, Runtime, Settings, Source, View,
};
use zbus::zvariant::Value;
use zbus::{Connection, MatchRule, MessageStream};

const NOTIFICATIONS: &str = include_str!("../../../plugins/notifications/init.lua");
const ID: &str = "plugin:notifications";
const NAME: &str = "org.freedesktop.Notifications";
const PATH: &str = "/org/freedesktop/Notifications";
const WAIT: Duration = Duration::from_secs(10);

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

fn block<T>(f: impl Future<Output = T>) -> T {
    async_io::block_on(f)
}

fn texts(tree: &Node) -> Vec<String> {
    (tree.walk().into_iter())
        .filter_map(|n| match &n.kind {
            Kind::Text { text, .. } => Some(text.clone()),
            _ => None,
        })
        .collect()
}

/// The card stack's canvas, as the tile shows it at rest.
struct Stack {
    key: String,
    drive: Drive,
    still: Vec<Cmd>,
}

impl Stack {
    fn of(tree: &Node) -> Stack {
        match &tree.kind {
            Kind::Canvas {
                commands,
                anim: Some(a),
                ..
            } => Stack {
                key: tree.key.clone().unwrap_or_default(),
                drive: a.drive,
                still: commands.clone(),
            },
            k => panic!("not an animated canvas: {k:?}"),
        }
    }

    /// The cards drawn (50 by 36).
    fn cards(&self) -> Vec<&Cmd> {
        (self.still.iter())
            .filter(|c| {
                matches!(
                    c,
                    Cmd::Rect {
                        w: 50.0,
                        h: 36.0,
                        ..
                    }
                )
            })
            .collect()
    }

    /// Whether a card is critical red.
    fn critical(&self) -> bool {
        let red = Color::parse("#e01b24").unwrap();
        (self.cards().iter()).any(|c| matches!(c, Cmd::Rect { ink, .. } if ink.fill == Some(red)))
    }

    /// Its texts: letters, counts and the `+n` chip.
    fn texts(&self) -> Vec<&str> {
        (self.still.iter())
            .filter_map(|c| match c {
                Cmd::Text { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect()
    }

    fn from(&self) -> Option<f64> {
        match self.drive {
            Drive::Value { from, .. } => from,
            _ => None,
        }
    }

    fn hover(&self) -> Option<f64> {
        match self.drive {
            Drive::Value { hover, .. } => hover,
            _ => None,
        }
    }
}

struct Plugin {
    rt: Runtime,
    recv: Receiver<Event>,
    seen: RefCell<VecDeque<Event>>,
}

impl Plugin {
    fn take<T>(&self, what: &str, f: impl Fn(&Event) -> Option<T>) -> T {
        {
            let mut seen = self.seen.borrow_mut();
            if let Some(i) = seen.iter().position(|e| f(e).is_some()) {
                let e = seen.remove(i).unwrap();
                return f(&e).unwrap();
            }
        }
        let end = Instant::now() + WAIT;
        loop {
            let left = end.saturating_duration_since(Instant::now());
            let e = (self.recv.recv_timeout(left)).unwrap_or_else(|_| panic!("no {what}"));
            if let Event::Failed { error, .. } = &e {
                panic!("{error}");
            }
            match f(&e) {
                Some(t) => return t,
                None => self.seen.borrow_mut().push_back(e),
            }
        }
    }

    fn none(&self, what: &str, f: impl Fn(&Event) -> bool) {
        let end = Instant::now() + Duration::from_millis(300);
        while let Ok(e) = self
            .recv
            .recv_timeout(end.saturating_duration_since(Instant::now()))
        {
            assert!(!f(&e), "unexpected {what}: {e:?}");
            self.seen.borrow_mut().push_back(e);
        }
        assert!(!self.seen.borrow().iter().any(&f), "unexpected {what}");
    }

    /// Forget the events `f` takes that came so far.
    fn forget(&self, f: impl Fn(&Event) -> bool) {
        while let Ok(e) = self.recv.try_recv() {
            self.seen.borrow_mut().push_back(e);
        }
        self.seen.borrow_mut().retain(|e| !f(e));
    }

    fn request(&self, kind: RequestKind) -> RequestId {
        self.rt.request(ID, kind, WAIT).unwrap().id
    }

    fn answer(&self, kind: RequestKind) -> Reply {
        let id = self.request(kind);
        self.take("an answer", |e| match e {
            Event::Answer(a) if a.id == id => Some(a.result.clone().unwrap()),
            _ => None,
        })
    }

    fn tree(&self, view: View) -> Vec<String> {
        match self.answer(RequestKind::Tree(view)) {
            Reply::Popup(Some(tree)) => texts(&tree),
            r => panic!("{r:?}"),
        }
    }

    fn label(&self) -> String {
        match self.answer(RequestKind::Label) {
            Reply::Label(Some(l)) => l,
            r => panic!("{r:?}"),
        }
    }

    fn click(&self, view: View, key: &str) {
        self.request(RequestKind::ViewInteraction {
            view,
            key: key.into(),
            event: PopupEvent::Click,
        });
    }

    /// Send a message on `topic`; with `ask`, its reply.
    fn message(&self, topic: &str, payload: serde_json::Value, ask: bool) -> serde_json::Value {
        let mut m = Message::new(topic, payload, "other");
        m.ask = ask;
        let id = self.request(RequestKind::Message(m));
        if !ask {
            return serde_json::Value::Null;
        }
        self.take("a reply", |e| match e {
            Event::Reply { ask, reply, .. } if *ask == id => {
                Some(reply.clone().map(|r| r.out).unwrap_or_default())
            }
            _ => None,
        })
    }

    /// The banner `key` showed (or was updated).
    fn banner(&self, key: &str) -> Banner {
        self.take("a banner", |e| match e {
            Event::Banner {
                key: k,
                banner: Some(b),
                ..
            } if k == key => Some(b.clone()),
            _ => None,
        })
    }

    fn banner_closed(&self, key: &str) {
        self.take("a banner closing", |e| match e {
            Event::Banner {
                key: k,
                banner: None,
                ..
            } => (k == key).then_some(()),
            _ => None,
        })
    }

    /// The `unread` attention changed: whether it is set.
    fn unread(&self) -> bool {
        self.take("an attention", |e| match e {
            Event::Attention { key, attention, .. } if key == "unread" => Some(attention.is_some()),
            _ => None,
        })
    }

    /// The `unread` attention changed: it, if it is set.
    fn unread_set(&self) -> Option<Attention> {
        self.take("an attention", |e| match e {
            Event::Attention { key, attention, .. } if key == "unread" => Some(attention.clone()),
            _ => None,
        })
    }

    /// The tile: the card stack.
    fn stack(&self) -> Stack {
        let tile = wl_shell_lua::Tile {
            w: 64.0,
            h: 64.0,
            span: wl_shell_lua::Span::Normal,
            axis: wl_shell_lua::Axis::Horizontal,
            scale: 1,
            output: None,
        };
        match self.answer(RequestKind::Icon(tile)) {
            Reply::Icon(Some(tree)) => Stack::of(&tree),
            r => panic!("{r:?}"),
        }
    }
}

type Hints<'a> = HashMap<&'a str, Value<'a>>;

fn notify(
    conn: &Connection,
    replaces: u32,
    summary: &str,
    body: &str,
    actions: &[&str],
    hints: Hints<'_>,
    timeout: i32,
) -> u32 {
    let reply = block(conn.call_method(
        Some(NAME),
        PATH,
        Some(NAME),
        "Notify",
        &("Demo", replaces, "", summary, body, actions, hints, timeout),
    ))
    .unwrap();
    reply.body().deserialize().unwrap()
}

/// The next signal on `stream`: its member and its two arguments.
fn signal(stream: &mut MessageStream) -> (String, u32, String) {
    let m = block(futures_lite::future::or(
        async { stream.next().await.unwrap().unwrap() },
        async {
            async_io::Timer::after(WAIT).await;
            panic!("no signal in time")
        },
    ));
    let member = m.header().member().unwrap().to_string();
    match member.as_str() {
        "NotificationClosed" => {
            let (id, why): (u32, u32) = m.body().deserialize().unwrap();
            (member, id, why.to_string())
        }
        _ => {
            let (id, s): (u32, String) = m.body().deserialize().unwrap();
            (member, id, s)
        }
    }
}

#[test]
fn a_notification_server_in_the_dock() {
    let Some((_daemon, address)) = daemon() else {
        eprintln!("no dbus-daemon: skipped");
        return;
    };
    unsafe { std::env::set_var("DBUS_SESSION_BUS_ADDRESS", &address) };
    let client = block(async {
        zbus::connection::Builder::address(address.as_str())?
            .build()
            .await
    })
    .unwrap();
    let rule = MatchRule::builder()
        .msg_type(zbus::message::Type::Signal)
        .interface(NAME)
        .unwrap()
        .build();
    let mut signals = block(MessageStream::for_match_rule(rule, &client, None)).unwrap();

    let (send, recv) = channel();
    let send = Mutex::new(send);
    let rt = Runtime::new(Settings::default(), move |e| {
        let _ = send.lock().unwrap().send(e);
    })
    .unwrap();
    rt.configure(vec![InstanceSpec {
        id: ID.into(),
        plugin: "notifications".into(),
        source: Source::Code {
            name: "notifications".into(),
            code: Arc::from(NOTIFICATIONS),
        },
        role: Role::Plugin,
        app: None,
        options: json!({ "timeout": 3000, "rules": { "Quiet": { "banner": false } } }),
        budget: 1_000_000,
        shared: false,
    }]);
    let p = Plugin {
        rt,
        recv,
        seen: RefCell::default(),
    };
    let end = Instant::now() + WAIT;
    let owned = || -> bool {
        let reply = block(client.call_method(
            Some("org.freedesktop.DBus"),
            "/org/freedesktop/DBus",
            Some("org.freedesktop.DBus"),
            "NameHasOwner",
            &(NAME,),
        ))
        .unwrap();
        reply.body().deserialize().unwrap()
    };
    while !owned() {
        assert!(Instant::now() < end, "never owned the name");
        std::thread::sleep(Duration::from_millis(20));
    }

    // The server.
    let info: (String, String, String, String) =
        block(client.call_method(Some(NAME), PATH, Some(NAME), "GetServerInformation", &()))
            .unwrap()
            .body()
            .deserialize()
            .unwrap();
    assert_eq!((info.0.as_str(), info.3.as_str()), ("wl-dock", "1.2"));
    let caps: Vec<String> =
        block(client.call_method(Some(NAME), PATH, Some(NAME), "GetCapabilities", &()))
            .unwrap()
            .body()
            .deserialize()
            .unwrap();
    for cap in ["actions", "body-markup", "body-hyperlinks", "persistence"] {
        assert!(caps.iter().any(|c| c == cap), "{cap}: {caps:?}");
    }

    // Nothing unread: an empty tray, which doesn't fan out.
    let empty = p.stack();
    assert!(empty.cards().is_empty(), "{:?}", empty.still);
    assert_eq!((empty.key.as_str(), empty.hover()), ("stack:0", None));

    // A notification: a banner for the default time, and the dock lights
    // up from the plugin's own item (its card drops onto the stack too).
    let id = notify(&client, 0, "Hello", "<b>World</b>", &[], Hints::new(), -1);
    assert_eq!(id, 1);
    let b = p.banner("n1");
    assert_eq!(
        (b.timeout, b.priority),
        (Some(Duration::from_millis(3000)), BannerPriority::Normal)
    );
    let lit = p.unread_set().expect("the unread light");
    assert!(lit.apps.is_empty() && lit.plugins.is_empty(), "{lit:?}");
    let shown = p.tree(View::Banner("n1".into()));
    for want in ["Demo", "Hello", "<b>World</b>"] {
        assert!(shown.iter().any(|t| t == want), "{want}: {shown:?}");
    }
    assert!(p.label().contains("1 new"));
    // One card, a letter for an app without an icon, dropping in once.
    let s = p.stack();
    assert_eq!(s.cards().len(), 1);
    assert_eq!(s.texts(), ["D"]);
    assert_eq!(s.key, "stack:1");
    assert_eq!(
        s.drive,
        Drive::Value {
            value: 0.5,
            transition: 700.0,
            live: None,
            from: Some(0.0),
            hover: Some(1.0),
            easing: Easing::Linear,
        }
    );
    assert!(!s.critical());
    // Drawn again for another reason: it doesn't drop again.
    let again = p.stack();
    assert_eq!((again.from(), again.key.as_str()), (None, "stack:1"));

    // Replaced in place.
    assert_eq!(
        notify(&client, 1, "Hello again", "", &[], Hints::new(), 0),
        1
    );
    assert_eq!(p.banner("n1").timeout, None);
    let shown = p.tree(View::Banner("n1".into()));
    assert!(shown.iter().any(|t| t == "Hello again"), "{shown:?}");

    // A click on a notification is its default action; it closes.
    let id = notify(
        &client,
        0,
        "Two",
        "",
        &["default", "Open", "later", "Later"],
        Hints::new(),
        -1,
    );
    assert_eq!(id, 2);
    p.banner("n2");
    let shown = p.tree(View::Banner("n2".into()));
    assert!(shown.iter().any(|t| t == "Later"), "{shown:?}");
    assert!(!shown.iter().any(|t| t == "Open"), "{shown:?}");
    p.click(View::Banner("n2".into()), "open");
    assert_eq!(
        signal(&mut signals),
        ("ActionInvoked".into(), 2, "default".into())
    );
    assert_eq!(
        signal(&mut signals),
        ("NotificationClosed".into(), 2, "2".into())
    );
    p.banner_closed("n2");

    // Another action; a resident one stays.
    let resident = Hints::from([("resident", Value::Bool(true))]);
    let id = notify(&client, 0, "Three", "", &["reply", "Reply"], resident, -1);
    p.banner("n3");
    // Two unread from one sender: one card, which counts them, and the
    // stack's key follows the newest.
    let s = p.stack();
    assert_eq!(s.cards().len(), 1);
    assert_eq!(s.texts(), ["D", "2"]);
    assert_eq!(
        (s.key.clone(), s.from()),
        (format!("stack:{id}"), Some(0.0))
    );
    // (Its handlers are the tree's.)
    assert!(
        p.tree(View::Banner("n3".into()))
            .iter()
            .any(|t| t == "Reply")
    );
    p.click(View::Banner("n3".into()), "a:reply");
    assert_eq!(
        signal(&mut signals),
        ("ActionInvoked".into(), id, "reply".into())
    );
    p.banner_closed("n3");

    // Closed by the call.
    block(client.call_method(Some(NAME), PATH, Some(NAME), "CloseNotification", &(1u32,))).unwrap();
    assert_eq!(
        signal(&mut signals),
        ("NotificationClosed".into(), 1, "3".into())
    );
    p.banner_closed("n1");

    // A transient one that times out is gone; a kept one that times out
    // stays in the history.
    let transient = Hints::from([("transient", Value::Bool(true))]);
    let id = notify(&client, 0, "Fleeting", "", &[], transient, -1);
    let key = format!("n{id}");
    p.banner(&key);
    p.request(RequestKind::Closed {
        view: View::Banner(key),
        why: "timeout".into(),
    });
    assert_eq!(
        signal(&mut signals),
        ("NotificationClosed".into(), id, "1".into())
    );

    // A rule: no banner, but kept.
    let reply = block(client.call_method(
        Some(NAME),
        PATH,
        Some(NAME),
        "Notify",
        &(
            "Quiet",
            0u32,
            "",
            "Shh",
            "",
            Vec::<&str>::new(),
            Hints::new(),
            -1i32,
        ),
    ))
    .unwrap();
    let quiet: u32 = reply.body().deserialize().unwrap();
    p.none("a banner", |e| {
        matches!(
            e,
            Event::Banner {
                banner: Some(_),
                ..
            }
        )
    });

    // Other plugins post, and get the ID.
    let posted = p.message(
        "notifications.post",
        json!({ "app": "Builds", "summary": "Build done", "body": "wl-shell" }),
        true,
    );
    let posted = posted.as_u64().unwrap() as u32;
    p.banner(&format!("n{posted}"));
    p.forget(|e| matches!(e, Event::Attention { .. }));

    // Six senders (Quiet, Builds and these): five cards and a `+1`; a
    // critical one's card is red.
    for (app, urgency) in [
        ("A", "normal"),
        ("B", "critical"),
        ("C", "normal"),
        ("E", "normal"),
    ] {
        let id = p.message(
            "notifications.post",
            json!({ "app": app, "summary": "Hi", "urgency": urgency }),
            true,
        );
        p.banner(&format!("n{}", id.as_u64().unwrap()));
    }
    p.forget(|e| matches!(e, Event::Attention { .. }));
    let s = p.stack();
    assert_eq!(s.cards().len(), 5);
    assert!(s.texts().contains(&"+1"), "{:?}", s.texts());
    assert!(s.critical());
    // The newest on top, with its letter.
    assert!(s.texts().contains(&"E"), "{:?}", s.texts());

    // The history: grouped by app, newest first; opening it reads them.
    assert_eq!(p.message("notifications.toggle", json!(null), true), "open");
    assert_eq!(
        p.take("the history", |e| match e {
            Event::Area {
                key, area: Some(a), ..
            } if key == "history" => Some(a.kind),
            _ => None,
        }),
        AreaKind::Panel
    );
    assert!(!p.unread());
    let shown = p.tree(View::Area("history".into()));
    let at = |want: &str| shown.iter().position(|t| t == want);
    for want in ["Builds", "Build done", "Quiet", "Shh", "Demo", "Three"] {
        assert!(at(want).is_some(), "{want}: {shown:?}");
    }
    assert!(
        at("Builds") < at("Quiet") && at("Quiet") < at("Demo"),
        "{shown:?}"
    );
    assert!(!shown.iter().any(|t| t == "Fleeting"), "{shown:?}");
    assert_eq!(p.label(), "Notifications");

    // Dismissed from the history.
    p.click(View::Area("history".into()), &format!("h{quiet}:x"));
    assert_eq!(
        signal(&mut signals),
        ("NotificationClosed".into(), quiet, "2".into())
    );

    // Do not disturb: no banners, but critical ones.
    assert_eq!(p.message("notifications.dnd", json!(null), true), "on");
    assert!(p.label().starts_with("Do not disturb"));
    // A frosted sheet covers the (now empty: all read) tray.
    let frosted = p.stack();
    assert!(frosted.cards().is_empty());
    assert!(frosted.still.len() > empty.still.len());
    notify(&client, 0, "Hush", "", &[], Hints::new(), -1);
    p.none("a banner", |e| {
        matches!(
            e,
            Event::Banner {
                banner: Some(_),
                ..
            }
        )
    });
    let critical = Hints::from([("urgency", Value::U8(2))]);
    let id = notify(&client, 0, "Fire", "", &[], critical, -1);
    let b = p.banner(&format!("n{id}"));
    assert_eq!((b.priority, b.timeout), (BannerPriority::Critical, None));
    assert_eq!(p.message("notifications.dnd", json!("off"), true), "off");

    // Clear all: every one kept closes.
    p.click(View::Area("history".into()), "clear");
    let mut closed = Vec::new();
    for _ in 0..3 {
        let (member, id, why) = signal(&mut signals);
        assert_eq!((member.as_str(), why.as_str()), ("NotificationClosed", "2"));
        closed.push(id);
    }
    closed.sort();
    assert_eq!(closed.len(), 3, "Three, Hush and Fire: {closed:?}");
    let shown = p.tree(View::Area("history".into()));
    assert!(shown.iter().any(|t| t == "No notifications"), "{shown:?}");

    // Kept across restarts with `persist`.
    let state = std::env::temp_dir().join(format!("wl-dock-notifications-{}", std::process::id()));
    unsafe { std::env::set_var("XDG_STATE_HOME", &state) };
    let spec = |options| InstanceSpec {
        id: ID.into(),
        plugin: "notifications".into(),
        source: Source::Code {
            name: "notifications".into(),
            code: Arc::from(NOTIFICATIONS),
        },
        role: Role::Plugin,
        app: None,
        options,
        budget: 1_000_000,
        shared: false,
    };
    p.forget(|e| matches!(e, Event::Loaded { .. }));
    p.rt.configure(vec![spec(json!({ "persist": true }))]);
    p.take("a reload", |e| {
        matches!(e, Event::Loaded { .. }).then_some(())
    });
    let id = notify(&client, 0, "Remember me", "", &[], Hints::new(), -1);
    let file = state.join("wl-dock/notifications.json");
    let end = Instant::now() + WAIT;
    while !std::fs::read_to_string(&file).is_ok_and(|t| t.contains("Remember me")) {
        assert!(Instant::now() < end, "not saved");
        std::thread::sleep(Duration::from_millis(50));
    }
    p.rt.configure(vec![spec(json!({ "persist": true, "history": 50 }))]);
    p.take("a reload", |e| {
        matches!(e, Event::Loaded { .. }).then_some(())
    });
    assert!(p.label().contains("1 new"), "{}", p.label());
    // A sender with a desktop entry: the light is on its app.
    p.forget(|e| matches!(e, Event::Attention { .. }));
    let foot = Hints::from([("desktop-entry", Value::from("foot"))]);
    let id = notify(&client, 0, "From foot", "", &[], foot, -1);
    p.banner(&format!("n{id}"));
    let lit = p.unread_set().expect("the unread light");
    assert_eq!(lit.apps, ["foot"], "{lit:?}");
    assert_eq!(p.message("notifications.toggle", json!(true), true), "open");
    let shown = p.tree(View::Area("history".into()));
    assert!(shown.iter().any(|t| t == "Remember me"), "{shown:?}");
    // New ones come after it.
    assert!(notify(&client, 0, "Next", "", &[], Hints::new(), -1) > id);

    // `attention = false`: no light, however many come.
    p.rt.configure(vec![spec(json!({ "persist": true, "attention": false }))]);
    p.take("a reload", |e| {
        matches!(e, Event::Loaded { .. }).then_some(())
    });
    p.forget(|e| matches!(e, Event::Attention { .. }));
    let id = notify(&client, 0, "Dark", "", &[], Hints::new(), -1);
    p.banner(&format!("n{id}"));
    p.none(
        "a light",
        |e| matches!(e, Event::Attention { key, attention: Some(_), .. } if key == "unread"),
    );
    let _ = std::fs::remove_dir_all(&state);
}
