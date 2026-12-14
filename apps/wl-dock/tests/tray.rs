//! The tray plugin on a private bus (skipped without `dbus-daemon`), with
//! fake StatusNotifierItems and a dbusmenu: another watcher holding the
//! name is hosted, then taken over when it goes; items register by name
//! and by path, show in the property and the signals, and go with their
//! connection; the shelf's cells, chip, ledge and attention dot; the
//! panel's cards and menu rows, a card's Activate and a row's Event; an
//! item needing attention lights the dock and hops; app placements match
//! their items by `Id`, `Title` and systemd scope, and leave the shelf.
//!
//! One test, since the runtime's bus is the process's.

use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures_lite::StreamExt;
use serde_json::json;
use wl_shell_lua::channel::PopupEvent;
use wl_shell_lua::ui::{Cmd, Color, Drive, Kind, Node, ThemeColor};
use wl_shell_lua::{
    AppInfo, AreaKind, Axis, Event, InstanceSpec, Message, Reply, RequestId, RequestKind, Role,
    Runtime, Settings, Source, Span, Tile, View,
};
use zbus::object_server::SignalEmitter;
use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};
use zbus::{Connection, MatchRule, MessageStream, interface};

const ID: &str = "plugin:tray";
const WATCHER: &str = "org.kde.StatusNotifierWatcher";
const WATCHER_PATH: &str = "/StatusNotifierWatcher";
const ITEM_PATH: &str = "/StatusNotifierItem";
const MENU_PATH: &str = "/MenuBar";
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

type Log = Arc<Mutex<Vec<String>>>;

fn wait_for(log: &Log, what: &str) {
    let end = Instant::now() + WAIT;
    while !log.lock().unwrap().iter().any(|l| l == what) {
        assert!(
            Instant::now() < end,
            "no {what:?}: {:?}",
            log.lock().unwrap()
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

// -- the fakes ----------------------------------------------------------------

type Pixmap = (i32, i32, Vec<u8>);

#[derive(Clone)]
struct Spec {
    id: &'static str,
    title: &'static str,
    category: &'static str,
    status: &'static str,
    icon: &'static str,
    pixmap: Vec<Pixmap>,
    menu: bool,
    item_is_menu: bool,
    tooltip: (&'static str, &'static str),
}

impl Spec {
    fn new(id: &'static str, title: &'static str, category: &'static str) -> Spec {
        Spec {
            id,
            title,
            category,
            status: "Active",
            icon: "",
            pixmap: Vec::new(),
            menu: false,
            item_is_menu: false,
            tooltip: ("", ""),
        }
    }
}

struct Item {
    s: Spec,
    status: String,
    log: Log,
}

#[interface(name = "org.kde.StatusNotifierItem")]
impl Item {
    fn activate(&self, _x: i32, _y: i32) {
        self.log
            .lock()
            .unwrap()
            .push(format!("Activate {}", self.s.id));
    }

    fn secondary_activate(&self, _x: i32, _y: i32) {
        (self.log.lock().unwrap()).push(format!("SecondaryActivate {}", self.s.id));
    }

    fn scroll(&self, delta: i32, orientation: String) {
        (self.log.lock().unwrap()).push(format!("Scroll {} {delta} {orientation}", self.s.id));
    }

    fn provide_xdg_activation_token(&self, _token: String) {}

    #[zbus(signal)]
    async fn new_status(e: &SignalEmitter<'_>, status: String) -> zbus::Result<()>;

    #[zbus(property)]
    fn id(&self) -> String {
        self.s.id.into()
    }

    #[zbus(property)]
    fn title(&self) -> String {
        self.s.title.into()
    }

    #[zbus(property)]
    fn category(&self) -> String {
        self.s.category.into()
    }

    #[zbus(property)]
    fn status(&self) -> String {
        self.status.clone()
    }

    #[zbus(property)]
    fn icon_name(&self) -> String {
        self.s.icon.into()
    }

    #[zbus(property)]
    fn icon_pixmap(&self) -> Vec<Pixmap> {
        self.s.pixmap.clone()
    }

    #[zbus(property)]
    fn icon_theme_path(&self) -> String {
        String::new()
    }

    #[zbus(property)]
    fn tool_tip(&self) -> (String, Vec<Pixmap>, String, String) {
        let (title, body) = self.s.tooltip;
        (String::new(), Vec::new(), title.into(), body.into())
    }

    #[zbus(property)]
    fn menu(&self) -> OwnedObjectPath {
        let path = if self.s.menu { MENU_PATH } else { "/" };
        OwnedObjectPath::try_from(path).unwrap()
    }

    #[zbus(property)]
    fn item_is_menu(&self) -> bool {
        self.s.item_is_menu
    }
}

struct Menu {
    log: Log,
}

/// A menu entry: `(ia{sv}av)` as a variant.
fn entry(id: i32, props: &[(&str, Value<'static>)], children: Vec<OwnedValue>) -> OwnedValue {
    let props: HashMap<String, OwnedValue> = (props.iter())
        .map(|(k, v)| (k.to_string(), v.try_to_owned().unwrap()))
        .collect();
    let children: Vec<Value> = children.into_iter().map(Value::from).collect();
    Value::from((id, props, children)).try_to_owned().unwrap()
}

#[interface(name = "com.canonical.dbusmenu")]
impl Menu {
    #[allow(clippy::type_complexity)]
    fn get_layout(
        &self,
        _parent: i32,
        _depth: i32,
        _props: Vec<String>,
    ) -> (u32, (i32, HashMap<String, OwnedValue>, Vec<OwnedValue>)) {
        self.log.lock().unwrap().push("GetLayout".into());
        let s = |s: &str| Value::from(s.to_string());
        let children = vec![
            entry(1, &[("label", s("_Connect"))], vec![]),
            entry(2, &[("type", s("separator"))], vec![]),
            entry(
                3,
                &[
                    ("label", s("Enable _Wi-Fi")),
                    ("toggle-type", s("checkmark")),
                    ("toggle-state", Value::I32(1)),
                ],
                vec![],
            ),
            entry(
                4,
                &[("label", s("_More")), ("children-display", s("submenu"))],
                vec![entry(5, &[("label", s("A__bout"))], vec![])],
            ),
            entry(
                6,
                &[("label", s("Secret")), ("visible", Value::Bool(false))],
                vec![],
            ),
            entry(
                7,
                &[
                    ("label", s("_Quit")),
                    ("shortcut", Value::from(vec![vec!["Control", "q"]])),
                ],
                vec![],
            ),
        ];
        (1, (0, HashMap::new(), children))
    }

    fn about_to_show(&self, id: i32) -> bool {
        self.log.lock().unwrap().push(format!("AboutToShow {id}"));
        false
    }

    fn event(&self, id: i32, event: String, _data: OwnedValue, _timestamp: u32) {
        self.log.lock().unwrap().push(format!("Event {id} {event}"));
    }
}

/// An item on its own connection (as `name`, if given), its menu too.
fn item(address: &str, name: Option<&str>, path: &str, spec: Spec, log: &Log) -> Connection {
    block(async {
        let mut b = zbus::connection::Builder::address(address)?;
        if let Some(name) = name {
            b = b.name(name.to_string())?;
        }
        let menu = spec.menu;
        b = b.serve_at(
            path.to_string(),
            Item {
                status: spec.status.into(),
                s: spec,
                log: log.clone(),
            },
        )?;
        if menu {
            b = b.serve_at(MENU_PATH, Menu { log: log.clone() })?;
        }
        b.build().await
    })
    .expect("a fake item")
}

fn register(conn: &Connection, arg: &str) {
    block(conn.call_method(
        Some(WATCHER),
        WATCHER_PATH,
        Some(WATCHER),
        "RegisterStatusNotifierItem",
        &(arg,),
    ))
    .unwrap();
}

/// Set the item at `path` on `conn` to `status`, saying so.
fn set_status(conn: &Connection, path: &str, status: &str) {
    block(async {
        let iface = conn
            .object_server()
            .interface::<_, Item>(path)
            .await
            .unwrap();
        iface.get_mut().await.status = status.into();
        Item::new_status(iface.signal_emitter(), status.into())
            .await
            .unwrap();
    });
}

/// Another program's watcher, with `items` registered.
struct OtherWatcher {
    items: Vec<String>,
    log: Log,
}

#[interface(name = "org.kde.StatusNotifierWatcher")]
impl OtherWatcher {
    fn register_status_notifier_host(&self, service: String) {
        (self.log.lock().unwrap()).push(format!("RegisterStatusNotifierHost {service}"));
    }

    fn register_status_notifier_item(&self, _service: String) {}

    #[zbus(property)]
    fn registered_status_notifier_items(&self) -> Vec<String> {
        self.items.clone()
    }

    #[zbus(property)]
    fn is_status_notifier_host_registered(&self) -> bool {
        true
    }
}

// -- the plugin -----------------------------------------------------------------

fn plugins() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../plugins")
}

fn spec(id: &str, role: Role, app: Option<AppInfo>, options: serde_json::Value) -> InstanceSpec {
    InstanceSpec {
        id: id.into(),
        plugin: "tray".into(),
        source: Source::File(wl_shell_lua::modules::find(&[plugins()], "tray").unwrap()),
        role,
        app,
        options,
        budget: 1_000_000,
        shared: false,
    }
}

fn texts(tree: &Node) -> Vec<String> {
    (tree.walk().into_iter())
        .filter_map(|n| match &n.kind {
            Kind::Text { text, .. } => Some(text.clone()),
            _ => None,
        })
        .collect()
}

fn keys(tree: &Node) -> Vec<String> {
    (tree.walk().into_iter())
        .filter_map(|n| n.key.clone())
        .collect()
}

const TILE: Tile = Tile {
    w: 64.0,
    h: 64.0,
    span: Span::Normal,
    axis: Axis::Horizontal,
    scale: 1,
    output: None,
};

/// The shelf as the tile shows it at rest.
struct Shelf {
    key: String,
    drive: Option<Drive>,
    still: Vec<Cmd>,
}

impl Shelf {
    fn of(tree: &Node) -> Shelf {
        match &tree.kind {
            Kind::Canvas { commands, anim, .. } => Shelf {
                key: tree.key.clone().unwrap_or_default(),
                drive: anim.as_ref().map(|a| a.drive),
                still: commands.clone(),
            },
            k => panic!("not a canvas: {k:?}"),
        }
    }

    /// The sides of the images that show.
    fn images(&self) -> Vec<f32> {
        (self.still.iter())
            .filter_map(|c| match c {
                Cmd::Image { w, opacity, .. } if *opacity > 0.01 => Some(*w),
                _ => None,
            })
            .collect()
    }

    /// The ledge's dots' fills.
    fn dots(&self) -> Vec<Option<Color>> {
        (self.still.iter())
            .filter_map(|c| match c {
                Cmd::Circle { y, r, ink, .. } if *y == 85.0 && *r == 2.5 => Some(ink.fill),
                _ => None,
            })
            .collect()
    }

    fn texts(&self) -> Vec<&str> {
        (self.still.iter())
            .filter_map(|c| match c {
                Cmd::Text { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect()
    }

    fn has_fill(&self, color: Color) -> bool {
        (self.still.iter()).any(|c| matches!(c, Cmd::Circle { ink, .. } if ink.fill == Some(color)))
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

    fn forget(&self, f: impl Fn(&Event) -> bool) {
        while let Ok(e) = self.recv.try_recv() {
            self.seen.borrow_mut().push_back(e);
        }
        self.seen.borrow_mut().retain(|e| !f(e));
    }

    fn request(&self, id: &str, kind: RequestKind) -> RequestId {
        self.rt.request(id, kind, WAIT).unwrap().id
    }

    fn answer(&self, id: &str, kind: RequestKind) -> Reply {
        let rid = self.request(id, kind);
        self.take("an answer", |e| match e {
            Event::Answer(a) if a.id == rid => Some(a.result.clone().unwrap()),
            _ => None,
        })
    }

    fn label(&self, id: &str) -> Option<String> {
        match self.answer(id, RequestKind::Label) {
            Reply::Label(l) => l,
            r => panic!("{r:?}"),
        }
    }

    /// Ask for `id`'s label until `ok` holds for it.
    fn label_until(&self, id: &str, ok: impl Fn(&str) -> bool) -> String {
        let end = Instant::now() + WAIT;
        loop {
            let l = self.label(id).unwrap_or_default();
            if ok(&l) {
                return l;
            }
            assert!(Instant::now() < end, "{id}: label {l:?}");
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn icon(&self, id: &str) -> Option<Arc<Node>> {
        self.icon_in(id, TILE)
    }

    fn icon_in(&self, id: &str, tile: Tile) -> Option<Arc<Node>> {
        match self.answer(id, RequestKind::Icon(tile)) {
            Reply::Icon(i) => i,
            r => panic!("{r:?}"),
        }
    }

    fn shelf(&self) -> Shelf {
        Shelf::of(&self.icon(ID).expect("a shelf"))
    }

    fn popup(&self, id: &str) -> Option<Arc<Node>> {
        match self.answer(id, RequestKind::Popup) {
            Reply::Popup(p) => p,
            r => panic!("{r:?}"),
        }
    }

    fn area(&self) -> Arc<Node> {
        match self.answer(ID, RequestKind::Tree(View::Area("tray".into()))) {
            Reply::Popup(Some(tree)) => tree,
            r => panic!("{r:?}"),
        }
    }

    /// The area's texts once `ok` holds for them.
    fn area_until(&self, ok: impl Fn(&[String]) -> bool) -> Arc<Node> {
        let end = Instant::now() + WAIT;
        loop {
            let tree = self.area();
            if ok(&texts(&tree)) {
                return tree;
            }
            assert!(Instant::now() < end, "area: {:?}", texts(&tree));
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn click_area(&self, key: &str) {
        self.request(
            ID,
            RequestKind::ViewInteraction {
                view: View::Area("tray".into()),
                key: key.into(),
                event: PopupEvent::Click,
            },
        );
    }

    fn message(&self, topic: &str, payload: serde_json::Value, ask: bool) -> serde_json::Value {
        let mut m = Message::new(topic, payload, "other");
        m.ask = ask;
        let rid = self.request(ID, RequestKind::Message(m));
        if !ask {
            return serde_json::Value::Null;
        }
        self.take("a reply", |e| match e {
            Event::Reply { ask, reply, .. } if *ask == rid => {
                Some(reply.clone().map(|r| r.out).unwrap_or_default())
            }
            _ => None,
        })
    }

    /// The next message `from` sends on `topic`, passed on to the
    /// service as the dock would.
    fn route(&self, from: &str, topic: &str) -> serde_json::Value {
        let m = self.take("a message", |e| match e {
            Event::Message {
                instance, message, ..
            } if instance == from && message.topic == topic => Some(message.clone()),
            _ => None,
        });
        let payload = m.payload.clone();
        self.request(ID, RequestKind::Message(m));
        payload
    }

    /// The attention `key` of `instance` changed: whether it is set.
    fn attention(&self, instance: &str) -> bool {
        self.take("an attention", |e| match e {
            Event::Attention {
                instance: i,
                key,
                attention,
                ..
            } if i == instance && key == "tray" => Some(attention.is_some()),
            _ => None,
        })
    }

    /// The items the watcher lists.
    fn registered(&self, client: &Connection) -> Vec<String> {
        let reply = block(client.call_method(
            Some(WATCHER),
            WATCHER_PATH,
            Some("org.freedesktop.DBus.Properties"),
            "Get",
            &(WATCHER, "RegisteredStatusNotifierItems"),
        ))
        .unwrap();
        let v: OwnedValue = reply.body().deserialize().unwrap();
        Vec::<String>::try_from(v).unwrap()
    }
}

/// The next watcher signal on `stream`: its member and argument.
fn signal(stream: &mut MessageStream) -> (String, String) {
    let m = block(futures_lite::future::or(
        async { stream.next().await.unwrap().unwrap() },
        async {
            async_io::Timer::after(WAIT).await;
            panic!("no signal in time")
        },
    ));
    let member = m.header().member().unwrap().to_string();
    let arg: String = m.body().deserialize().unwrap_or_default();
    (member, arg)
}

fn owner(client: &Connection, name: &str) -> Option<String> {
    let reply = block(client.call_method(
        Some("org.freedesktop.DBus"),
        "/org/freedesktop/DBus",
        Some("org.freedesktop.DBus"),
        "GetNameOwner",
        &(name,),
    ))
    .ok()?;
    reply.body().deserialize().ok()
}

#[test]
fn a_tray_in_the_dock() {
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
    let log: Log = Arc::default();

    // Another program is the watcher, with an item already.
    let network = Spec {
        status: "Active",
        icon: "network-wireless-symbolic",
        menu: true,
        tooltip: ("Wi-Fi", "Connected to <b>home</b>"),
        ..Spec::new("nm-applet", "Network", "SystemServices")
    };
    let network_name = "org.kde.StatusNotifierItem-100-1";
    let network_conn = item(&address, Some(network_name), ITEM_PATH, network, &log);
    let network_key = format!("{network_name}{ITEM_PATH}");
    let other = block(async {
        zbus::connection::Builder::address(address.as_str())?
            .name(WATCHER)?
            .serve_at(
                WATCHER_PATH,
                OtherWatcher {
                    items: vec![network_key.clone()],
                    log: log.clone(),
                },
            )?
            .build()
            .await
    })
    .unwrap();

    let (send, recv) = channel();
    let send = Mutex::new(send);
    let settings = Settings {
        dirs: vec![plugins()],
        ..Settings::default()
    };
    let rt = Runtime::new(settings, move |e| {
        let _ = send.lock().unwrap().send(e);
    })
    .unwrap();
    let service = spec(ID, Role::Plugin, None, json!({ "order": ["steam"] }));
    rt.configure(vec![service.clone()]);
    let p = Plugin {
        rt,
        recv,
        seen: RefCell::default(),
    };

    // Hosted: it registers as a host there and shows that watcher's items.
    p.label_until(ID, |l| l.starts_with("Tray · hosted by "));
    wait_for(
        &log,
        "RegisterStatusNotifierHost org.kde.StatusNotifierHost-wl-dock",
    );
    let end = Instant::now() + WAIT;
    loop {
        let list = p.message("tray.list", json!(null), true);
        if list.to_string().contains("nm-applet") {
            assert_eq!(list[0]["title"], "Network", "{list}");
            assert_eq!(list[0]["category"], "SystemServices", "{list}");
            break;
        }
        assert!(Instant::now() < end, "never hosted: {list}");
        std::thread::sleep(Duration::from_millis(50));
    }

    // It goes: the plugin takes the name, and keeps the item.
    drop(other);
    p.label_until(ID, |l| l == "Tray · 1 app");
    let end = Instant::now() + WAIT;
    while owner(&client, WATCHER).is_none() {
        assert!(Instant::now() < end, "never took the name");
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(p.registered(&client), std::slice::from_ref(&network_key));

    // Watching the watcher's signals from here on.
    let rule = MatchRule::builder()
        .msg_type(zbus::message::Type::Signal)
        .interface(WATCHER)
        .unwrap()
        .build();
    let mut signals = block(MessageStream::for_match_rule(rule, &client, None)).unwrap();

    // Registering by path (libappindicator): the service is the caller.
    // Slack's pixmaps: a red 16 and a blue 32.
    let px = |side: i32, argb: [u8; 4]| (side, side, argb.repeat((side * side) as usize));
    let slack = Spec {
        pixmap: vec![px(16, [255, 255, 0, 0]), px(32, [255, 0, 0, 255])],
        menu: false,
        ..Spec::new("chrome_status_icon_1", "Slack", "Communications")
    };
    let slack_path = "/org/ayatana/NotificationItem/slack";
    let slack_conn = item(&address, None, slack_path, slack, &log);
    register(&slack_conn, slack_path);
    let slack_key = format!("{}{slack_path}", slack_conn.unique_name().unwrap());
    assert_eq!(
        signal(&mut signals),
        ("StatusNotifierItemRegistered".into(), slack_key.clone())
    );
    // Again: nothing changes.
    register(&slack_conn, slack_path);

    // By name: Steam, passive, a menu and nothing else.
    let steam = Spec {
        status: "Passive",
        icon: "steam",
        menu: true,
        item_is_menu: true,
        ..Spec::new("steam", "Steam", "ApplicationStatus")
    };
    let steam_name = "org.kde.StatusNotifierItem-300-1";
    let steam_conn = item(&address, Some(steam_name), ITEM_PATH, steam, &log);
    register(&steam_conn, steam_name);
    let steam_key = format!("{steam_name}{ITEM_PATH}");
    assert_eq!(
        signal(&mut signals),
        ("StatusNotifierItemRegistered".into(), steam_key.clone())
    );
    assert_eq!(
        p.registered(&client),
        [network_key.clone(), slack_key.clone(), steam_key.clone()]
    );
    p.label_until(ID, |l| l == "Tray · 3 apps");

    // The shelf: the two shown side by side at 30; a dot for each of the
    // three on the ledge, the passive one faint.
    let s = p.shelf();
    assert_eq!(s.key, "tray:tile");
    assert!(matches!(s.drive, Some(Drive::Value { hover: Some(_), .. })));
    assert_eq!(s.images(), [30.0, 30.0], "{:?}", s.still);
    let text = Some(Color::Theme(ThemeColor::Text));
    let track = Some(Color::Theme(ThemeColor::Track));
    assert_eq!(s.dots(), [text, text, track]);

    // Three more: three in the grid at 26 and a `+3` chip.
    let mut more = Vec::new();
    for (i, (id, title)) in [("a", "Alpha"), ("b", "Beta"), ("c", "Gamma")]
        .into_iter()
        .enumerate()
    {
        let name = format!("org.kde.StatusNotifierItem-{}-1", 400 + i);
        let conn = item(
            &address,
            Some(&name),
            ITEM_PATH,
            Spec::new(id, title, "ApplicationStatus"),
            &log,
        );
        register(&conn, &name);
        signal(&mut signals);
        more.push(conn);
    }
    p.label_until(ID, |l| l == "Tray · 6 apps");
    let s = p.shelf();
    // Network's icon and Slack's pixmap, and a letter for Alpha, which
    // has no icon; a slide to their places.
    assert_eq!(s.images(), [26.0, 26.0], "{:?}", s.still);
    assert!(s.texts().contains(&"+2"), "{:?}", s.texts());
    assert!(s.texts().contains(&"A"), "{:?}", s.texts());
    // An extra-wide tile on a bottom dock: a row of all five, no chip.
    let wide = Tile {
        w: 128.0,
        span: Span::ExtraWide,
        ..TILE
    };
    let w = Shelf::of(&p.icon_in(ID, wide).expect("a shelf"));
    assert_eq!(w.images(), [26.0, 26.0], "{:?}", w.still);
    assert!(
        !w.texts().iter().any(|t| t.starts_with('+')),
        "{:?}",
        w.texts()
    );
    for letter in ["A", "B", "G"] {
        assert!(w.texts().contains(&letter), "{letter}: {:?}", w.texts());
    }
    assert!(matches!(
        s.drive,
        Some(Drive::Value {
            transition: 350.0,
            ..
        })
    ));

    // An item going with its connection.
    let gone = more.pop().unwrap();
    let gone_key = format!("{}{ITEM_PATH}", "org.kde.StatusNotifierItem-402-1");
    drop(gone);
    loop {
        let (member, arg) = signal(&mut signals);
        if member == "StatusNotifierItemUnregistered" {
            assert_eq!(arg, gone_key);
            break;
        }
    }
    assert!(!p.registered(&client).contains(&gone_key));
    p.label_until(ID, |l| l == "Tray · 5 apps");

    // Slack needs attention: the dock lights up, it hops out (600 ms), it
    // goes first with Communications' red dot, and the label says so.
    let before = p.shelf();
    p.forget(|e| matches!(e, Event::Attention { .. }));
    set_status(&slack_conn, slack_path, "NeedsAttention");
    assert!(p.attention(ID));
    p.label_until(ID, |l| l == "Tray · Slack needs attention");
    let s = p.shelf();
    let value = |d: Option<Drive>| match d {
        Some(Drive::Value { value, .. }) => value,
        d => panic!("{d:?}"),
    };
    assert_ne!(value(s.drive), value(before.drive));
    assert!(matches!(
        s.drive,
        Some(Drive::Value {
            transition: 600.0,
            easing: wl_shell_lua::ui::Easing::Linear,
            ..
        })
    ));
    assert!(s.has_fill(Color::parse("#e01b24").unwrap()));
    let accent = Some(Color::Theme(ThemeColor::Accent));
    assert_eq!(s.dots()[0], accent, "{:?}", s.dots());
    // Once it stops, the light goes.
    set_status(&slack_conn, slack_path, "Active");
    assert!(!p.attention(ID));

    // The panel: a rail of icons, the passive one left out, and the first
    // selected, its menu beside it without its mnemonics.
    assert_eq!(p.message("tray.toggle", json!(null), true), "open");
    assert_eq!(
        p.take("the panel", |e| match e {
            Event::Area {
                key, area: Some(a), ..
            } if key == "tray" => Some(a.kind),
            _ => None,
        }),
        AreaKind::Panel
    );
    wait_for(&log, "AboutToShow 0");
    let tree = p.area_until(|t| t.iter().any(|t| t == "Connect"));
    let shown = texts(&tree);
    for want in [
        "Network",
        "Wi-Fi · Connected to <b>home</b>",
        "Open",
        "Connect",
        "Enable Wi-Fi",
        "More",
        "Quit",
        "Ctrl+Q",
    ] {
        assert!(shown.iter().any(|t| t == want), "{want}: {shown:?}");
    }
    assert!(!shown.iter().any(|t| t == "Secret"), "{shown:?}");
    let rail = keys(&tree);
    for want in [
        format!("i:{network_key}"),
        format!("i:{slack_key}"),
        "show-hidden".into(),
    ] {
        assert!(rail.contains(&want), "{want}: {rail:?}");
    }
    assert!(!rail.contains(&format!("i:{steam_key}")), "{rail:?}");
    // A submenu replaces the rows, with a way back.
    p.click_area(&format!("i:{network_key}:m:4"));
    wait_for(&log, "AboutToShow 4");
    let tree = p.area_until(|t| t.iter().any(|t| t == "A_bout"));
    assert!(!texts(&tree).iter().any(|t| t == "Connect"));
    assert!(texts(&tree).iter().any(|t| t == "More"));
    p.click_area(&format!("i:{network_key}:m:back"));
    p.area_until(|t| t.iter().any(|t| t == "Connect"));
    // A checkmark stays open; a plain entry closes the panel.
    p.click_area(&format!("i:{network_key}:m:3"));
    wait_for(&log, "Event 3 clicked");
    p.forget(|e| matches!(e, Event::Area { .. }));
    p.click_area(&format!("i:{network_key}:m:1"));
    wait_for(&log, "Event 1 clicked");
    p.take("the panel closing", |e| match e {
        Event::Area {
            key, area: None, ..
        } if key == "tray" => Some(()),
        _ => None,
    });

    // `tray.open` opens it at an item, hidden or not.
    p.message("tray.open", json!("steam"), false);
    let tree = p.area_until(|t| t.iter().any(|t| t == "Steam"));
    assert!(keys(&tree).contains(&format!("i:{steam_key}")));
    // Only a menu: no Open, and a click shows its menu instead.
    assert!(!keys(&tree).contains(&format!("i:{steam_key}:open")));
    p.message("tray.activate", json!("Steam"), true);
    assert!(!log.lock().unwrap().iter().any(|l| l == "Activate steam"));
    // Selecting another in the rail; its Open activates it.
    p.click_area(&format!("i:{network_key}"));
    p.area_until(|t| t.iter().any(|t| t == "Network"));
    p.click_area(&format!("i:{network_key}:open"));
    wait_for(&log, "Activate nm-applet");

    // App placements: Slack by its Title, nm-applet by its Id.
    let slack_app = "app:slack";
    let network_app = "app:nm";
    p.forget(|e| matches!(e, Event::Message { .. }));
    p.rt.configure(vec![
        service.clone(),
        spec(
            slack_app,
            Role::Widget,
            Some(AppInfo::new("slack")),
            json!({}),
        ),
        spec(
            network_app,
            Role::Widget,
            Some(AppInfo::new("nm-applet")),
            json!({}),
        ),
    ]);
    p.label_until(slack_app, |l| l == "Slack");
    p.label_until(network_app, |l| l == "Wi-Fi");
    // Its tile: the app's icon, with the item's in a disc.
    let badge = p.icon(slack_app).expect("a badge");
    assert!(matches!(badge.kind, Kind::Stack { .. }), "{badge:?}");
    assert!(matches!(badge.children[0].kind, Kind::AppIcon { .. }));
    assert!(matches!(badge.children[1].kind, Kind::Canvas { .. }));
    // Its popup: Open, and Menu where there is one.
    let popup = p.popup(network_app).expect("a popup");
    assert!(
        texts(&popup).iter().any(|t| t == "Menu"),
        "{:?}",
        texts(&popup)
    );
    p.request(
        network_app,
        RequestKind::Interaction {
            key: "open".into(),
            event: PopupEvent::Click,
        },
    );
    log.lock().unwrap().retain(|l| l != "Activate nm-applet");
    wait_for(&log, "Activate nm-applet");
    // Their claims reach the service: they leave the shelf.
    let before = p.shelf().images().len();
    let claim = p.route(slack_app, "tray.claim");
    assert_eq!(claim["key"], json!(slack_key), "{claim}");
    p.route(network_app, "tray.claim");
    let end = Instant::now() + WAIT;
    loop {
        let images = p.shelf().images();
        if images.len() == before - 2 {
            break;
        }
        assert!(Instant::now() < end, "still on the shelf: {images:?}");
        std::thread::sleep(Duration::from_millis(50));
    }
    // Slack's attention lights its app, from its own state.
    p.forget(|e| matches!(e, Event::Attention { .. }));
    set_status(&slack_conn, slack_path, "NeedsAttention");
    assert!(p.attention(slack_app));
    // Menu from an app's popup opens the panel at its card.
    p.request(
        network_app,
        RequestKind::Interaction {
            key: "menu".into(),
            event: PopupEvent::Click,
        },
    );
    assert_eq!(p.route(network_app, "tray.open"), json!(network_key));

    // Matching by scope: the units systemd puts apps in.
    let probe = InstanceSpec {
        source: Source::Code {
            name: "probe".into(),
            code: Arc::from(
                "local m = require('tray.match')
                 return { label = function()
                   local out = {}
                   for _, c in ipairs({
                     '0::/user.slice/user-1000.slice/user@1000.service/app.slice/app-gnome-org.gnome.Nautilus-1234.scope',
                     '0::/user.slice/user-1000.slice/user@1000.service/app.slice/app-flatpak-com.slack.Slack-5678.scope',
                     '0::/user.slice/user-1000.slice/user@1000.service/app.slice/app-org.kde.konsole@a1b2.service',
                     '0::/user.slice/user-1000.slice/user@1000.service/app.slice/app-niri-steam\\\\x2dnative-42.scope',
                   }) do
                     local n = m.scope_names(c)
                     out[#out + 1] = n[#n]
                   end
                   return table.concat(out, ' ')
                 end }",
            ),
        },
        ..spec("probe", Role::Widget, None, json!({}))
    };
    p.rt.configure(vec![service, probe]);
    assert_eq!(
        p.label("probe").unwrap(),
        "org.gnome.Nautilus com.slack.Slack org.kde.konsole steam-native"
    );

    drop((network_conn, slack_conn, steam_conn, more));
}
