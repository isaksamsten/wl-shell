//! The calendar plugin against a fake Evolution Data Server on a
//! private bus (skipped without `dbus-daemon`): the calendars to show come
//! from the source registry, their events from a view, and the view's
//! changes show up; times in other zones are read in them, including a
//! zone only EDS has the definition of; an event's alarm shows a reminder
//! banner, once.

use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use wl_shell_lua::ui::{Kind, Node};
use wl_shell_lua::{
    Axis, Event, InstanceSpec, Reply, RequestKind, Role, Runtime, Settings, Source, Span, Tile,
    View as ViewKind,
};
use zbus::interface;
use zbus::zvariant::OwnedObjectPath;

const CALENDAR: &str = include_str!("../../../plugins/calendar/init.lua");
const WAIT: Duration = Duration::from_secs(10);
const SOURCES: &str = "/org/gnome/evolution/dataserver/SourceManager";
const VIEW_IFACE: &str = "org.gnome.evolution.dataserver.CalendarView";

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

/// A source in the registry.
struct SourceObject {
    uid: String,
    data: String,
}

#[interface(name = "org.gnome.evolution.dataserver.Source")]
impl SourceObject {
    #[zbus(property, name = "UID")]
    fn uid(&self) -> String {
        self.uid.clone()
    }

    #[zbus(property)]
    fn data(&self) -> String {
        self.data.clone()
    }
}

/// Opens the calendar of a source UID at `/cal/<uid>`.
struct Factory;

#[interface(name = "org.gnome.evolution.dataserver.CalendarFactory")]
impl Factory {
    fn open_calendar(&self, uid: String) -> (String, String) {
        (
            format!("/cal/{uid}"),
            "org.gnome.evolution.dataserver.Calendar8".into(),
        )
    }
}

/// A calendar, its view at `/view/<uid>`.
struct Calendar {
    uid: String,
    opened: Arc<Mutex<Vec<String>>>,
}

#[interface(name = "org.gnome.evolution.dataserver.Calendar")]
impl Calendar {
    fn open(&self) -> Vec<String> {
        self.opened.lock().unwrap().push(self.uid.clone());
        Vec::new()
    }

    fn get_view(&self, _query: String) -> OwnedObjectPath {
        OwnedObjectPath::try_from(format!("/view/{}", self.uid)).unwrap()
    }

    fn refresh(&self) {}

    /// The one zone only the invites define: three hours east of UTC.
    fn get_timezone(&self, tzid: String) -> zbus::fdo::Result<String> {
        match tzid.as_str() {
            "Customized Time Zone" => Ok("BEGIN:VTIMEZONE\r\nTZID:Customized Time Zone\r\n\
                BEGIN:STANDARD\r\nDTSTART:16010101T000000\r\nTZOFFSETFROM:+0300\r\n\
                TZOFFSETTO:+0300\r\nEND:STANDARD\r\nEND:VTIMEZONE\r\n"
                .into()),
            _ => Err(zbus::fdo::Error::Failed("Object not found".into())),
        }
    }
}

/// A view: its events come with `ObjectsAdded`, sent by the test.
struct View;

#[interface(name = "org.gnome.evolution.dataserver.CalendarView")]
impl View {
    fn start(&self) {}
    fn dispose(&self) {}
}

/// The local `day` (`today`, `tomorrow`) in `date`'s `format`.
fn date(day: &str, format: &str) -> String {
    let out = Command::new("date")
        .env("LC_ALL", "C")
        .args(["-d", day, format])
        .output()
        .unwrap();
    String::from_utf8(out.stdout).unwrap().trim().to_string()
}

/// Tomorrow, local time, as an iCalendar DATE.
fn tomorrow() -> String {
    date("tomorrow", "+%Y%m%d")
}

/// A timed event all of today, so it is on now.
fn all_of_today(uid: &str, title: &str) -> String {
    format!(
        "BEGIN:VEVENT\r\nUID:{uid}\r\nDTSTART:{}T000000\r\nDTEND:{}T000000\r\nSUMMARY:{title}\r\nEND:VEVENT\r\n",
        date("today", "+%Y%m%d"),
        tomorrow()
    )
}

/// A meeting in ten minutes with a link and an alarm a quarter of an hour
/// before it, so it is due already. Local time is UTC.
fn meeting(uid: &str, title: &str) -> String {
    format!(
        "BEGIN:VEVENT\r\nUID:{uid}\r\nDTSTART:{}\r\nDTEND:{}\r\nSUMMARY:{title}\r\n\
         URL:https://meet.google.com/abc-defg-hij\r\nBEGIN:VALARM\r\nACTION:DISPLAY\r\n\
         TRIGGER;RELATED=START:-PT15M\r\nEND:VALARM\r\nEND:VEVENT\r\n",
        date("+10 min", "+%Y%m%dT%H%M%SZ"),
        date("+40 min", "+%Y%m%dT%H%M%SZ"),
    )
}

/// An all-day event tomorrow, so the agenda shows it.
fn vevent(uid: &str, title: &str) -> String {
    format!(
        "BEGIN:VEVENT\r\nUID:{uid}\r\nDTSTART;VALUE=DATE:{}\r\nSUMMARY:{title}\r\nEND:VEVENT\r\n",
        tomorrow()
    )
}

/// An hour from noon tomorrow in a zone only EDS knows.
fn custom(uid: &str, title: &str) -> String {
    let day = tomorrow();
    format!(
        "BEGIN:VEVENT\r\nUID:{uid}\r\nDTSTART;TZID=Customized Time Zone:{day}T120000\r\n\
         DTEND;TZID=Customized Time Zone:{day}T130000\r\nSUMMARY:{title}\r\nEND:VEVENT\r\n"
    )
}

/// An hour from 18:00 in Tokyo, tomorrow and the day after, with the zone
/// by its Windows name, as Outlook writes it.
fn tokyo(uid: &str, title: &str) -> String {
    let day = tomorrow();
    format!(
        "BEGIN:VEVENT\r\nUID:{uid}\r\nDTSTART;TZID=\"Tokyo Standard Time\":{day}T180000\r\n\
         DTEND;TZID=\"Tokyo Standard Time\":{day}T190000\r\nRRULE:FREQ=DAILY;COUNT=2\r\nSUMMARY:{title}\r\nEND:VEVENT\r\n"
    )
}

fn source_data(name: &str, calendar: &str) -> String {
    format!("[Data Source]\nDisplayName={name}\nEnabled=true\nParent=\n\n{calendar}")
}

/// The fake EDS: a registry with a calendar shown, one hidden in GNOME
/// Calendar, and an address book.
fn fake_eds(address: &str, opened: Arc<Mutex<Vec<String>>>) -> zbus::Connection {
    let sources = [
        (
            "work",
            source_data(
                "Work",
                "[Calendar]\nBackendName=caldav\nColor=#ff0000\nSelected=true\n",
            ),
        ),
        (
            "hidden",
            source_data("Hidden", "[Calendar]\nBackendName=local\nSelected=false\n"),
        ),
        (
            "people",
            source_data("People", "[Address Book]\nBackendName=local\n"),
        ),
    ];
    async_io::block_on(async {
        let mut b = zbus::connection::Builder::address(address)?
            .name("org.gnome.evolution.dataserver.Sources5")?
            .name("org.gnome.evolution.dataserver.Calendar8")?
            .serve_at(SOURCES, zbus::fdo::ObjectManager)?
            .serve_at("/org/gnome/evolution/dataserver/CalendarFactory", Factory)?;
        for (i, (uid, data)) in sources.into_iter().enumerate() {
            let source = SourceObject {
                uid: uid.into(),
                data,
            };
            b = b.serve_at(format!("{SOURCES}/Source_{i}"), source)?;
            let calendar = Calendar {
                uid: uid.into(),
                opened: opened.clone(),
            };
            b = b
                .serve_at(format!("/cal/{uid}"), calendar)?
                .serve_at(format!("/view/{uid}"), View)?;
        }
        b.build().await
    })
    .expect("a fake EDS")
}

fn emit(conn: &zbus::Connection, uid: &str, member: &str, items: Vec<String>) {
    async_io::block_on(conn.emit_signal(
        None::<&str>,
        format!("/view/{uid}").as_str(),
        VIEW_IFACE,
        member,
        &(items,),
    ))
    .unwrap();
}

fn texts(tree: &Node) -> Vec<String> {
    (tree.walk().into_iter())
        .filter_map(|n| match &n.kind {
            Kind::Text { text, .. } => Some(text.clone()),
            _ => None,
        })
        .collect()
}

struct Plugin {
    rt: Runtime,
    recv: Receiver<Event>,
    /// The latest span asked for along a bottom dock.
    span: std::cell::Cell<Span>,
    /// The banners shown (true) and closed (false), by key, in order.
    banners: std::cell::RefCell<Vec<(String, bool)>>,
}

impl Plugin {
    /// Keeps what an event that isn't an answer says.
    fn note(&self, e: Event) {
        match e {
            Event::Failed { error, .. } => panic!("{error}"),
            // Asked for in setup, it comes with what the widget provides.
            Event::Loaded { caps, .. } => {
                if let Some(w) = caps.widget {
                    self.span.set(w.span.horizontal);
                }
            }
            Event::Span { span, .. } => self.span.set(span.horizontal),
            Event::Banner { key, banner, .. } => {
                self.banners.borrow_mut().push((key, banner.is_some()))
            }
            _ => {}
        }
    }

    /// Takes in the events that come for `d`.
    fn pump(&self, d: Duration) {
        let end = Instant::now() + d;
        while let Some(left) = end.checked_duration_since(Instant::now()) {
            match self.recv.recv_timeout(left) {
                Ok(e) => self.note(e),
                Err(_) => return,
            }
        }
    }

    fn request(&self, kind: RequestKind) -> Reply {
        let ticket = self.rt.request("c", kind, WAIT).unwrap();
        let end = Instant::now() + WAIT;
        loop {
            match self
                .recv
                .recv_timeout(end - Instant::now())
                .expect("no answer")
            {
                Event::Answer(a) if a.id == ticket.id => match a.result {
                    Ok(r) => return r,
                    Err(e) => panic!("{e}"),
                },
                e => self.note(e),
            }
        }
    }

    fn popup(&self) -> Vec<String> {
        match self.request(RequestKind::Popup) {
            Reply::Popup(Some(tree)) => texts(&tree),
            r => panic!("{r:?}"),
        }
    }

    /// The texts of the icon on a bottom dock's tile of `span`.
    fn icon(&self, span: Span) -> Vec<String> {
        let tile = Tile {
            w: 96.0 * span.icons(),
            h: 96.0,
            span,
            axis: Axis::Horizontal,
            scale: 1,
            output: None,
        };
        match self.request(RequestKind::Icon(tile)) {
            Reply::Icon(Some(tree)) => texts(&tree),
            r => panic!("{r:?}"),
        }
    }

    /// Until the popup has `want` and not `gone`, doing `poke` (a signal
    /// that may come before the plugin listens) each time.
    fn wait(&self, want: &str, gone: Option<&str>, poke: impl Fn()) {
        let end = Instant::now() + WAIT;
        loop {
            poke();
            let got = self.popup();
            let has = |t: &str| got.iter().any(|g| g == t);
            if has(want) && !gone.is_some_and(has) {
                return;
            }
            assert!(Instant::now() < end, "want {want:?}, not {gone:?}: {got:?}");
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

#[test]
fn shown_calendars_are_read_and_followed() {
    let Some((_daemon, address)) = daemon() else {
        eprintln!("no dbus-daemon: skipped");
        return;
    };
    // The runtime's session bus is this one.
    unsafe { std::env::set_var("DBUS_SESSION_BUS_ADDRESS", &address) };
    // Local time is UTC, for the event in Tokyo.
    unsafe { std::env::set_var("TZ", "UTC") };
    let opened = Arc::new(Mutex::new(Vec::new()));
    let eds = fake_eds(&address, opened.clone());

    let (send, recv) = channel();
    let send = Mutex::new(send);
    let rt = Runtime::new(Settings::default(), move |e| {
        let _ = send.lock().unwrap().send(e);
    })
    .unwrap();
    rt.configure(vec![InstanceSpec {
        id: "c".into(),
        plugin: "calendar".into(),
        source: Source::Code {
            name: "calendar".into(),
            code: Arc::from(CALENDAR),
        },
        role: Role::Widget,
        app: None,
        options: serde_json::json!({ "span": "extra-wide" }),
        budget: 1_000_000,
        shared: false,
    }]);
    let p = Plugin {
        rt,
        recv,
        span: std::cell::Cell::new(Span::Normal),
        banners: Default::default(),
    };

    // The view's events.
    p.wait("Alpha", None, || {
        emit(
            &eds,
            "work",
            "ObjectsAdded",
            vec![
                vevent("a", "Alpha"),
                vevent("b", "Beta"),
                tokyo("t", "Tokyo"),
                custom("c", "Custom"),
            ],
        )
    });
    // 18:00 in Tokyo is 09:00 here, on both days.
    let got = p.popup();
    let after = |title: &str| -> Vec<&str> {
        (got.iter().enumerate())
            .filter(|(_, t)| *t == title)
            .map(|(i, _)| got[i + 1].as_str())
            .collect()
    };
    assert_eq!(
        after("Tokyo"),
        ["09:00 – 10:00", "09:00 – 10:00"],
        "{got:?}"
    );
    // Noon three hours east is 09:00 too, once EDS said what the zone is.
    assert_eq!(after("Custom"), ["09:00 – 10:00"], "{got:?}");
    // Only the calendar shown in GNOME Calendar was opened.
    assert_eq!(*opened.lock().unwrap(), ["work"]);
    // Changed: the new version replaces the old.
    p.wait("Gamma", Some("Alpha"), || {
        emit(&eds, "work", "ObjectsModified", vec![vevent("a", "Gamma")])
    });
    // Removed.
    p.wait("Beta", Some("Gamma"), || {
        emit(&eds, "work", "ObjectsRemoved", vec!["a\n".into()])
    });

    // Wider on a bottom dock: with nothing left today, the weekday.
    let weekday = date("today", "+%A");
    assert_eq!(
        p.icon(Span::ExtraWide),
        [weekday.as_str(), "No more events today"]
    );
    assert_eq!(p.span.get(), Span::ExtraWide);
    let short = date("today", "+%a");
    assert_eq!(p.icon(Span::Wide), [short.as_str(), "No events"]);
    // An event on now shows beside the page.
    let end = Instant::now() + WAIT;
    loop {
        emit(
            &eds,
            "work",
            "ObjectsAdded",
            vec![all_of_today("s", "Standup")],
        );
        let got = p.icon(Span::ExtraWide);
        if got == ["Now", "Standup"] {
            break;
        }
        assert!(Instant::now() < end, "{got:?}");
        std::thread::sleep(Duration::from_millis(50));
    }
    // A side dock's square tile: the page alone.
    assert!(p.icon(Span::Normal).is_empty());

    // An alarm that is due: a reminder banner, with how soon it is and a
    // button to join the meeting.
    let planning = meeting("m", "Planning");
    let end = Instant::now() + WAIT;
    let key = loop {
        emit(&eds, "work", "ObjectsAdded", vec![planning.clone()]);
        p.pump(Duration::from_millis(200));
        if let Some((k, _)) = p.banners.borrow().iter().find(|(_, shown)| *shown) {
            break k.clone();
        }
        assert!(Instant::now() < end, "no reminder");
    };
    let got = match p.request(RequestKind::Tree(ViewKind::Banner(key.clone()))) {
        Reply::Popup(Some(tree)) => texts(&tree),
        r => panic!("{r:?}"),
    };
    let has = |want: &dyn Fn(&str) -> bool| got.iter().any(|t| want(t));
    assert!(has(&|t| t == "Planning"), "{got:?}");
    assert!(
        has(&|t| t.starts_with("In ") && t.contains(" min · ")),
        "{got:?}"
    );
    assert!(
        has(&|t| t == "Join") && has(&|t| t == "Snooze 5 min"),
        "{got:?}"
    );
    // Dismissed, it doesn't come again when the event is sent again.
    let closed = RequestKind::Closed {
        view: ViewKind::Banner(key),
        why: "dismissed".into(),
    };
    p.request(closed);
    p.banners.borrow_mut().clear();
    emit(&eds, "work", "ObjectsModified", vec![planning.clone()]);
    p.pump(Duration::from_millis(1500));
    assert!(!p.banners.borrow().iter().any(|(_, shown)| *shown));

    desktop_agenda(&eds, &planning);
}

/// The plugin as wl-wallpaper runs it (`shell.host` and the functions it
/// leaves out, as in its widgets.rs): `desktop(frame)` is today's date
/// and the events to come, on glass, the one with a link opening it; no
/// reminders, no span, and nothing it can't call.
fn desktop_agenda(eds: &zbus::Connection, planning: &str) {
    let (send, recv) = channel();
    let send = Mutex::new(send);
    let settings = Settings {
        host: "wallpaper",
        without: &["span", "banner", "area", "clipboard", "raise", "attention"],
        ..Settings::default()
    };
    let rt = Runtime::new(settings, move |e| {
        let _ = send.lock().unwrap().send(e);
    })
    .unwrap();
    rt.configure(vec![InstanceSpec {
        id: "d".into(),
        plugin: "calendar".into(),
        source: Source::Code {
            name: "calendar".into(),
            code: Arc::from(CALENDAR),
        },
        role: Role::Widget,
        app: None,
        options: serde_json::json!({ "span": "extra-wide", "month": true }),
        budget: 1_000_000,
        shared: false,
    }]);
    let frame = wl_shell_lua::Frame {
        w: 2000.0,
        h: 1000.0,
        scale: 1,
        output: None,
        anchor: "top-left".into(),
        scheme: "dark".into(),
        backdrop: None,
        ..Default::default()
    };
    let desktop = || -> Arc<Node> {
        let ticket = rt
            .request("d", RequestKind::Desktop(frame.clone()), WAIT)
            .unwrap();
        let end = Instant::now() + WAIT;
        loop {
            match recv.recv_timeout(end - Instant::now()).expect("no answer") {
                Event::Answer(a) if a.id == ticket.id => match a.result {
                    Ok(Reply::Desktop(Some(tree))) => return tree,
                    r => panic!("{r:?}"),
                },
                Event::Failed { error, .. } => panic!("{error}"),
                Event::Span { .. } => panic!("no span on the desktop"),
                Event::Banner { .. } => panic!("no reminders on the desktop"),
                _ => {}
            }
        }
    };
    let end = Instant::now() + WAIT;
    let tree = loop {
        let events = vec![
            vevent("b", "Beta"),
            all_of_today("s", "Standup"),
            planning.to_string(),
        ];
        emit(eds, "work", "ObjectsAdded", events);
        let tree = desktop();
        let t = texts(&tree);
        if ["Beta", "Standup", "Planning"]
            .iter()
            .all(|w| t.iter().any(|g| g == w))
        {
            break tree;
        }
        assert!(Instant::now() < end, "{t:?}");
        std::thread::sleep(Duration::from_millis(50));
    };
    let t = texts(&tree);
    // Today's date, then the month, then the agenda by day.
    assert_eq!(t[0], date("today", "+%-d"), "{t:?}");
    assert_eq!(t[1], date("today", "+%A"), "{t:?}");
    let at = |w: &str| t.iter().position(|g| g == w).unwrap();
    assert!(
        at("Standup") < at("Planning") && at("Planning") < at("Beta"),
        "{t:?}"
    );
    let after = |w: &str| t[at(w) + 1].as_str();
    assert!(after("Standup").starts_with("Now · "), "{t:?}");
    assert!(t.iter().any(|g| g.starts_with("Tomorrow · ")), "{t:?}");
    assert!(format!("{tree:?}").contains("Glass"), "on glass");
    // Only the meeting has a link: its row alone takes clicks.
    let clickable = (tree.walk().into_iter())
        .filter(|n| n.handlers.click)
        .count();
    assert_eq!(clickable, 1);
}
