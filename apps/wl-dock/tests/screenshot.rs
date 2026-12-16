//! The screenshot plugin, with the dock's side played here: its topics
//! ask the host for a screenshot (`shell.screenshot`) at a free path in
//! its folder; once the host says it is saved, an ask's reply is the
//! path, a banner shows it, and the widget's popup lists it, newest
//! first. A cancelled one answers nothing; a failed one says why.

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

use wl_shell_lua::ui::{Kind, Node};
use wl_shell_lua::{
    Axis, Event, InstanceSpec, Message, MessageReply, Reply, RequestId, RequestKind, Role, Runtime,
    SHOT_CANCELLED, Screenshot, Settings, ShotMode, Source, Span, Tile, View, shot_json,
};

const WAIT: Duration = Duration::from_secs(10);
const ID: &str = "plugin:screenshot";

fn plugins() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../plugins")
}

struct Dock {
    rt: Runtime,
    recv: Receiver<Event>,
}

impl Dock {
    /// The next event `pick` takes, skipping others.
    fn next<T>(&self, what: &str, mut pick: impl FnMut(Event) -> Option<T>) -> T {
        let end = Instant::now() + WAIT;
        loop {
            match self
                .recv
                .recv_timeout(end.saturating_duration_since(Instant::now()))
            {
                Ok(Event::Failed { error, .. }) => panic!("failed: {error}"),
                Ok(e) => {
                    if let Some(v) = pick(e) {
                        return v;
                    }
                }
                Err(_) => panic!("no {what}"),
            }
        }
    }

    fn request(&self, kind: RequestKind) -> Reply {
        let ticket = self.rt.request(ID, kind, WAIT).unwrap();
        self.next("answer", |e| match e {
            Event::Answer(a) if a.id == ticket.id => Some(a.result.unwrap()),
            _ => None,
        })
    }

    /// Send `topic` (an ask) with `payload`: the request's id.
    fn ask(&self, topic: &str, payload: serde_json::Value) -> RequestId {
        let message = Message {
            ask: true,
            ..Message::new(topic, payload, "socket")
        };
        let kind = RequestKind::Message(message);
        self.rt.request(ID, kind, WAIT).unwrap().id
    }

    /// The screenshot the plugin asks for.
    fn wanted(&self) -> (u64, Screenshot) {
        self.next("screenshot", |e| match e {
            Event::Screenshot { ask, request, .. } => Some((ask, request)),
            _ => None,
        })
    }

    /// Tell the plugin what came of its screenshot `ask`.
    fn answer(&self, ask: u64, reply: Result<serde_json::Value, String>) {
        let reply = reply.map(|out| MessageReply {
            out,
            ..MessageReply::default()
        });
        self.rt
            .request(ID, RequestKind::Replied { ask, reply }, WAIT)
            .unwrap();
    }

    /// The plugin's reply to the ask `id`.
    fn reply(&self, id: RequestId) -> Option<MessageReply> {
        self.next("reply", |e| match e {
            Event::Reply { ask, reply, .. } if ask == id => Some(reply),
            _ => None,
        })
    }

    fn popup(&self) -> Node {
        match self.request(RequestKind::Popup) {
            Reply::Popup(Some(tree)) => (*tree).clone(),
            r => panic!("{r:?}"),
        }
    }

    /// The standalone widget's icon: a canvas.
    fn icon(&self) -> Node {
        let tile = Tile {
            w: 96.0,
            h: 96.0,
            span: Span::Normal,
            axis: Axis::Horizontal,
            scale: 1,
            output: None,
        };
        match self.request(RequestKind::Icon(tile)) {
            Reply::Icon(Some(tree)) => (*tree).clone(),
            r => panic!("{r:?}"),
        }
    }

    fn label(&self) -> Option<String> {
        match self.request(RequestKind::Label) {
            Reply::Label(l) => l,
            r => panic!("{r:?}"),
        }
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

/// The images of the popup's recent screenshots, in order.
fn shown(tree: &Node) -> Vec<String> {
    (tree.walk().into_iter())
        .filter(|n| n.key.as_deref().is_some_and(|k| k.starts_with("shot")))
        .filter_map(|n| {
            n.walk().into_iter().find_map(|c| match &c.kind {
                Kind::Image { src, .. } => Some(src.clone()),
                _ => None,
            })
        })
        .collect()
}

/// A PNG `w`x`h`, as the dock writes it.
fn write_png(path: &Path, w: u32, h: u32) {
    let rgb = vec![128u8; (w * h * 3) as usize];
    std::fs::write(path, wl_shell_ui::screenshot::png(&rgb, w, h).unwrap()).unwrap();
}

#[test]
fn screenshots_from_topics() {
    let dir = std::env::temp_dir().join(format!("wl-dock-screenshot-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("cache")).unwrap();
    // The only test in this binary, before any thread reads it.
    unsafe { std::env::set_var("XDG_CACHE_HOME", dir.join("cache")) };
    let folder = dir.join("Shots");

    let (send, recv) = channel();
    let send = Mutex::new(send);
    let settings = Settings {
        threads: 2,
        dirs: vec![plugins()],
        ..Settings::default()
    };
    let rt = Runtime::new(settings, move |e| {
        let _ = send.lock().unwrap().send(e);
    })
    .unwrap();
    rt.configure(vec![InstanceSpec {
        id: ID.into(),
        plugin: "screenshot".into(),
        source: Source::File(plugins().join("screenshot/init.lua")),
        role: Role::Plugin,
        app: None,
        options: serde_json::json!({
            "folder": folder.to_string_lossy(),
            "name": "shot",
        }),
        budget: 1_000_000,
        shared: false,
    }]);
    let dock = Dock { rt, recv };
    let caps = dock.next("load", |e| match e {
        Event::Loaded { caps, .. } => Some(caps),
        _ => None,
    });
    assert_eq!(caps.topics, ["screenshot.screen", "screenshot.draw"]);
    // Nothing yet: a camera, and the popup says so.
    assert_eq!(dock.label().as_deref(), Some("Screenshots"));
    assert!(
        texts(&dock.popup())
            .iter()
            .any(|t| t == "No screenshots yet")
    );
    let camera = dock.icon();
    assert!(matches!(camera.kind, Kind::Canvas { .. }));
    assert!(!format!("{camera:?}").contains("File("));

    // Drawing one: an area, at a path in the folder, copied.
    let id = dock.ask("screenshot.draw", serde_json::Value::Null);
    let (ask, request) = dock.wanted();
    let first = folder.join("shot.png");
    assert_eq!(
        request,
        Screenshot {
            mode: ShotMode::Area,
            output: None,
            path: first.clone(),
            copy: true,
        }
    );
    // The dock made the folder and wrote it.
    std::fs::create_dir_all(&folder).unwrap();
    write_png(&first, 8, 6);
    dock.answer(ask, Ok(shot_json(&first, 8, 6, "DP-1")));
    // A banner shows it, and then the ask has its reply: the path.
    let key = dock.next("banner", |e| match e {
        Event::Banner {
            key,
            banner: Some(_),
            ..
        } => Some(key),
        _ => None,
    });
    let reply = dock.reply(id).expect("a reply");
    assert_eq!(reply.out, serde_json::json!(first.to_string_lossy()));
    let banner = match dock.request(RequestKind::Tree(View::Banner(key))) {
        Reply::Popup(Some(tree)) => (*tree).clone(),
        r => panic!("{r:?}"),
    };
    let said = texts(&banner);
    assert!(said.contains(&"shot.png".to_string()), "{said:?}");
    assert!(said.contains(&"8 × 6 · Copied".to_string()), "{said:?}");

    // A display whole, by name, not copied; the name is taken, so it
    // gets another.
    let id = dock.ask(
        "screenshot.screen",
        serde_json::json!({ "output": "HDMI-A-1", "copy": false }),
    );
    let (ask, request) = dock.wanted();
    let second = folder.join("shot (2).png");
    assert_eq!(
        (
            request.mode,
            request.output.as_deref(),
            &request.path,
            request.copy
        ),
        (ShotMode::Screen, Some("HDMI-A-1"), &second, false)
    );
    write_png(&second, 4, 4);
    // Newer than the first.
    let later = std::time::SystemTime::now() + Duration::from_secs(5);
    std::fs::File::options()
        .write(true)
        .open(&second)
        .unwrap()
        .set_modified(later)
        .unwrap();
    dock.answer(ask, Ok(shot_json(&second, 4, 4, "HDMI-A-1")));
    assert!(dock.reply(id).is_some());

    // The popup lists both, newest first.
    let end = Instant::now() + WAIT;
    loop {
        let got = shown(&dock.popup());
        let want = [second.to_string_lossy(), first.to_string_lossy()];
        // Each is its thumbnail, or the file itself without one.
        if got.len() == 2 && got[0] == want[0] && got[1] == want[1] {
            break;
        }
        assert!(Instant::now() < end, "{got:?}");
        std::thread::sleep(Duration::from_millis(50));
    }
    // The icon is the newest, in a frame.
    let icon = dock.icon();
    assert!(matches!(icon.kind, Kind::Canvas { .. }));
    assert!(format!("{icon:?}").contains("File("), "{icon:?}");

    // Each is a flip: its front drags the file out, and has a ⋯ shown on
    // hover that turns it; its back's Copy Path copies the path.
    let popup = dock.popup();
    let flips: Vec<&Node> = (popup.walk().into_iter())
        .filter(|n| matches!(n.kind, Kind::Flip { .. }))
        .collect();
    assert_eq!(flips.len(), 2);
    for (flip, path) in flips.iter().zip([&second, &first]) {
        let front = &flip.children[0];
        assert_eq!(front.drag.as_ref().map(|d| &d.path), Some(path));
        assert!(
            front
                .walk()
                .into_iter()
                .any(|n| { n.shown == wl_shell_lua::ui::Shown::Hover && n.flip == Some(true) })
        );
    }
    let copy = (flips[0].children[1].walk().into_iter())
        .find_map(|n| n.key.clone().filter(|k| k.starts_with("copy:")))
        .expect("Copy Path");
    let event = wl_shell_lua::channel::PopupEvent::Click;
    let kind = RequestKind::Interaction { key: copy, event };
    // (The clipboard goes out before the answer.)
    dock.rt.request(ID, kind, WAIT).unwrap();
    let copied = dock.next("clipboard", |e| match e {
        Event::Clipboard { text, .. } => Some(text),
        _ => None,
    });
    assert_eq!(copied, second.to_string_lossy());

    // A plain string names the display; cancelled, the ask has no answer.
    let id = dock.ask("screenshot.screen", serde_json::json!(" DP-2 \n"));
    let (ask, request) = dock.wanted();
    assert_eq!(request.output.as_deref(), Some("DP-2"));
    dock.answer(ask, Err(SHOT_CANCELLED.into()));
    assert_eq!(dock.reply(id), None);

    // A failure says why, and exits 1.
    let id = dock.ask("screenshot.draw", serde_json::Value::Null);
    let (ask, _) = dock.wanted();
    dock.answer(ask, Err("the compositor can't capture the screen".into()));
    let reply = dock.reply(id).expect("a reply");
    assert_eq!(reply.exit, 1);
    assert!(reply.stderr.unwrap().contains("can't capture"));

    std::fs::remove_dir_all(&dir).unwrap();
}
