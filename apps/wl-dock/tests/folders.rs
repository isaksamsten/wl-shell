//! The folders plugin as wl-wallpaper runs it, on folders in a temporary
//! directory: pins from `pins` and from `path`, with their own options
//! over the placement's, one per path; their places kept in a state
//! file, also for pins taken out of the config; the list for opening a
//! pin, going into a folder and back, turning a page and closing; a
//! missing folder that appears; a new file while open; opening a file;
//! and moving a file onto a pin where its name is taken.

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

use wl_shell_lua::ui::{Kind, Node};
use wl_shell_lua::{
    DesktopItem, Event, InstanceSpec, ItemFrame, Leaving, Reply, RequestKind, Role, Runtime,
    Settings, Source, Toward,
};

const WAIT: Duration = Duration::from_secs(10);

fn plugins() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../plugins")
}

fn texts(tree: &Node) -> Vec<String> {
    (tree.walk().into_iter())
        .filter_map(|n| match &n.kind {
            Kind::Text { text, .. } => Some(text.clone()),
            _ => None,
        })
        .collect()
}

fn temp(name: &str) -> PathBuf {
    let dir = (std::env::temp_dir()).join(format!("wl-dock-folders-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// A program that logs its arguments to `log`.
fn logger(dir: &Path, name: &str) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let script = dir.join(name);
    std::fs::write(
        &script,
        format!("#!/bin/sh\necho \"{name} $*\" >> '{}/log'\n", dir.display()),
    )
    .unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    script
}

fn wait_log(dir: &Path, want: &str) {
    let end = Instant::now() + WAIT;
    loop {
        let log = std::fs::read_to_string(dir.join("log")).unwrap_or_default();
        if log.lines().any(|l| l == want) {
            return;
        }
        assert!(Instant::now() < end, "{want}: {log}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Where the host shows the items: by key, (x, y, w, h) in the area.
type Shown = Vec<(String, [f64; 4])>;

struct Plugin {
    rt: Runtime,
    recv: Receiver<Event>,
}

impl Plugin {
    fn new(options: serde_json::Value) -> Plugin {
        let (send, recv) = channel();
        let send = Mutex::new(send);
        let settings = Settings {
            host: "wallpaper",
            without: &["span", "banner", "area", "clipboard", "raise", "attention"],
            dirs: vec![plugins()],
            ..Settings::default()
        };
        let rt = Runtime::new(settings, move |e| {
            let _ = send.lock().unwrap().send(e);
        })
        .unwrap();
        rt.configure(vec![InstanceSpec {
            id: "f".into(),
            plugin: "folders".into(),
            source: Source::File(wl_shell_lua::modules::find(&[plugins()], "folders").unwrap()),
            role: Role::Widget,
            app: None,
            options,
            budget: 10_000_000,
            shared: false,
        }]);
        Plugin { rt, recv }
    }

    fn ask(&self, kind: RequestKind) -> Reply {
        let ticket = self.rt.request("f", kind, WAIT).unwrap();
        let end = Instant::now() + WAIT;
        loop {
            match (self.recv.recv_timeout(end - Instant::now())).expect("no answer") {
                Event::Answer(a) if a.id == ticket.id => return a.result.unwrap(),
                Event::Failed { error, .. } => panic!("{error}"),
                _ => {}
            }
        }
    }

    /// The list, with the items shown where `shown` says.
    fn list(&self, shown: &Shown) -> (Vec<DesktopItem>, Leaving) {
        let mut frame = wl_shell_lua::Frame {
            w: 1000.0,
            h: 800.0,
            scale: 1,
            output: None,
            anchor: "top-left".into(),
            scheme: "dark".into(),
            backdrop: None,
            outputs: vec!["DP-1".into()],
            ..Default::default()
        };
        for (key, rect) in shown {
            frame.items.insert(
                key.clone(),
                ItemFrame {
                    output: "DP-1".into(),
                    scheme: "light".into(),
                    backdrop: None,
                    rect: *rect,
                    area: [1000.0, 800.0],
                },
            );
        }
        match self.ask(RequestKind::Desktop(frame)) {
            Reply::DesktopItems(items, leaving) => (items.to_vec(), leaving),
            r => panic!("{r:?}"),
        }
    }

    fn items(&self) -> Vec<DesktopItem> {
        self.list(&Vec::new()).0
    }

    /// The list, once `check` holds for it.
    fn wait(
        &self,
        what: &str,
        shown: &Shown,
        check: impl Fn(&[DesktopItem]) -> bool,
    ) -> (Vec<DesktopItem>, Leaving) {
        let end = Instant::now() + WAIT;
        loop {
            let (items, leaving) = self.list(shown);
            if check(&items) {
                return (items, leaving);
            }
            assert!(Instant::now() < end, "{what}: {:#?}", keys(&items));
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn click(&self, button: &str, item: &str) {
        let kind = RequestKind::DesktopClick {
            button: button.into(),
            output: Some("DP-1".into()),
            item: Some(item.into()),
        };
        assert_eq!(self.ask(kind), Reply::Done);
    }

    fn scroll(&self, dir: &str, item: &str) {
        let kind = RequestKind::DesktopScroll {
            dir: dir.into(),
            output: Some("DP-1".into()),
            item: Some(item.into()),
        };
        assert_eq!(self.ask(kind), Reply::Done);
    }

    fn moved(&self, key: &str, x: f64, y: f64) {
        let kind = RequestKind::DesktopMove {
            key: key.into(),
            x,
            y,
            output: "DP-1".into(),
        };
        assert_eq!(self.ask(kind), Reply::Done);
    }
}

fn keys(items: &[DesktopItem]) -> Vec<String> {
    items.iter().map(|i| i.key.clone()).collect()
}

fn find<'a>(items: &'a [DesktopItem], key: &str) -> &'a DesktopItem {
    (items.iter())
        .find(|i| i.key == key)
        .unwrap_or_else(|| panic!("no {key}: {:?}", keys(items)))
}

fn label(items: &[DesktopItem], key: &str) -> Vec<String> {
    texts(&find(items, key).tree)
}

#[test]
fn folders_on_the_desktop() {
    let dir = temp("desktop");
    let a = dir.join("a");
    let b = dir.join("b");
    let c = dir.join("c");
    std::fs::create_dir_all(a.join("sub")).unwrap();
    std::fs::create_dir_all(&b).unwrap();
    std::fs::write(a.join("one.png"), b"\x89PNG not really").unwrap();
    std::fs::write(a.join("two.txt"), "two").unwrap();
    std::fs::write(a.join(".hidden"), "").unwrap();
    std::fs::write(a.join("sub/x.txt"), "x").unwrap();
    std::fs::write(b.join("two.txt"), "taken").unwrap();
    let open = logger(&dir, "open");
    let files = logger(&dir, "files");
    let state = dir.join("state/folders.json");
    let s = |p: &Path| p.to_string_lossy().into_owned();
    let options = |pins: serde_json::Value| {
        serde_json::json!({
            "pins": pins,
            "columns": 3,
            "rows": 1,
            "sort": "name",
            "open": [s(&open)],
            "files": [s(&files)],
            "tumbler": false,
            "state": s(&state),
        })
    };
    let all = serde_json::json!([
        { "path": s(&a) },
        { "path": s(&b), "name": "Bee", "color": "#ff0000", "rows": 2 },
        { "path": s(&a), "name": "again" },
        { "path": s(&c) },
    ]);
    let p = Plugin::new(options(all.clone()));

    // Pins in config order, one per path; each placed by the host, moved
    // by the user, and a drop target. A missing folder says so.
    let items = p.items();
    let (ka, kb, kc) = (
        format!("pin:{}", s(&a)),
        format!("pin:{}", s(&b)),
        format!("pin:{}", s(&c)),
    );
    assert_eq!(keys(&items), [ka.clone(), kb.clone(), kc.clone()]);
    assert!(
        items
            .iter()
            .all(|i| i.movable && i.target && i.at.is_none())
    );
    assert_eq!(label(&items, &ka), ["a · 3"], "no dotfiles");
    assert_eq!(label(&items, &kb), ["Bee · 1"]);
    assert_eq!(label(&items, &kc), ["c", "Not found"]);
    // Its face: the png as its own picture (no tumbler), the text as an
    // icon.
    let (items, _) = p.wait("the picture", &Vec::new(), |i| {
        format!("{:?}", find(i, &ka).tree).contains("one.png")
    });
    assert!(format!("{:?}", find(&items, &ka).tree).contains("text-x-generic"));

    // Moved: kept, and written down.
    p.moved(&ka, 0.5, 0.25);
    let items = p.items();
    assert_eq!(find(&items, &ka).at, Some((0.5, 0.25)));
    assert_eq!(find(&items, &ka).output.as_deref(), Some("DP-1"));
    let saved: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&state).unwrap()).unwrap();
    assert_eq!(saved["version"], 1);
    assert_eq!(saved["pins"][s(&a)]["x"], 0.5);
    p.moved(&kb, 1.0, 1.0);

    // Opened: the panel grows out of the pin, on it, and the files come
    // out of the folder one after the other onto the panel, a page of
    // three; the wheel turns to the next.
    p.click("left", &ka);
    let shown: Shown = vec![
        (ka.clone(), [400.0, 200.0, 136.0, 140.0]),
        (kb.clone(), [0.0, 0.0, 136.0, 140.0]),
    ];
    let (items, leaving) = p.list(&shown);
    let panel = find(&items, "panel");
    assert!(panel.grow && panel.animate);
    assert_eq!(panel.parent.as_deref(), Some(ka.as_str()));
    assert_eq!(panel.from, Some(Toward::Item(ka.clone())));
    // Beside the pin, to the right, where there is the most room.
    assert_eq!(panel.offset.0, 136.0 + 12.0);
    let tiles: Vec<&DesktopItem> = items
        .iter()
        .filter(|i| i.key.starts_with("file:"))
        .collect();
    let tile_keys: Vec<&str> = tiles.iter().map(|i| i.key.as_str()).collect();
    let file = |p: &Path| format!("file:{}", s(p));
    assert_eq!(
        tile_keys,
        [
            file(&a.join("one.png")),
            file(&a.join("sub")),
            file(&a.join("two.txt"))
        ]
    );
    assert!(tiles.iter().all(|t| t.parent.as_deref() == Some("panel")));
    assert_eq!(tiles[0].from, Some(Toward::Item(ka.clone())));
    let delays: Vec<u32> = tiles.iter().map(|t| t.delay).collect();
    assert_eq!(delays, [0, 20, 40]);
    assert!(tiles[1].target && !tiles[1].movable, "a folder");
    assert!(tiles[0].movable && !tiles[0].target, "a file");
    assert_eq!(leaving, Leaving::To(Toward::Offset(0.0, 0.0)));
    assert!(texts(&panel.tree).iter().any(|t| t == "a"));

    // A new file while it is open: a second page.
    std::fs::write(a.join("three.txt"), "3").unwrap();
    p.wait("a new file", &shown, |i| {
        texts(&find(i, &ka).tree).iter().any(|t| t == "a · 4")
    });
    p.scroll("down", "panel");
    let (items, leaving) = p.list(&shown);
    let tile_keys: Vec<String> = (items.iter())
        .filter(|i| i.key.starts_with("file:"))
        .map(|i| i.key.clone())
        .collect();
    assert_eq!(tile_keys, [file(&a.join("two.txt"))]);
    assert!(matches!(leaving, Leaving::To(Toward::Offset(dx, 0.0)) if dx < 0.0));
    p.scroll("up", "panel");

    // Into a folder: its files come out of its tile, the others go left;
    // back with the right button, the other way.
    p.click("left", &file(&a.join("sub")));
    let (items, leaving) = p.list(&shown);
    let x = find(&items, &file(&a.join("sub/x.txt")));
    assert_eq!(x.from, Some(Toward::Item(file(&a.join("sub")))));
    assert_eq!(leaving, Leaving::To(Toward::Offset(-48.0, 0.0)));
    assert!(
        texts(&find(&items, "panel").tree)
            .iter()
            .any(|t| t == "sub")
    );
    // The middle button on a folder: the file manager.
    p.click("right", "panel");
    let (items, leaving) = p.list(&shown);
    assert_eq!(leaving, Leaving::To(Toward::Offset(48.0, 0.0)));
    assert_eq!(
        find(&items, &file(&a.join("one.png"))).from,
        Some(Toward::Offset(-48.0, 0.0))
    );
    p.click("middle", &file(&a.join("sub")));
    wait_log(&dir, &format!("files {}", s(&a.join("sub"))));

    // A file dropped onto a pin where its name is taken: it leaves into
    // the pin at once, and is moved there under a free name.
    let two = file(&a.join("two.txt"));
    p.scroll("down", "panel");
    p.scroll("down", "panel");
    let mut dropped = shown.clone();
    dropped.push((two.clone(), [0.0, 0.0, 100.0, 120.0]));
    p.list(&dropped);
    p.moved(&two, 0.0, 0.0);
    let (items, leaving) = p.list(&dropped);
    assert_eq!(leaving, Leaving::To(Toward::Item(kb.clone())));
    assert!(!keys(&items).contains(&two));
    let end = Instant::now() + WAIT;
    while !b.join("two (2).txt").exists() || a.join("two.txt").exists() {
        assert!(Instant::now() < end, "not moved");
        std::thread::sleep(Duration::from_millis(50));
    }
    assert_eq!(std::fs::read_to_string(b.join("two.txt")).unwrap(), "taken");
    p.wait("moved", &shown, |i| {
        texts(&find(i, &kb).tree).iter().any(|t| t == "Bee · 2")
    });
    // Dropped where there is no target: it springs back.
    let three = file(&a.join("three.txt"));
    let mut beside = shown.clone();
    beside.push((three.clone(), [700.0, 600.0, 100.0, 120.0]));
    p.list(&beside);
    p.moved(&three, 0.8, 0.8);
    let (items, _) = p.list(&beside);
    assert!(keys(&items).contains(&three));
    assert!(a.join("three.txt").exists());

    // Opening a file: opened, and the panel closes, back into the pin.
    p.scroll("up", "panel");
    p.click("left", &file(&a.join("one.png")));
    wait_log(&dir, &format!("open {}", s(&a.join("one.png"))));
    let (items, leaving) = p.wait("closed", &shown, |i| !keys(i).contains(&"panel".into()));
    assert_eq!(items.len(), 3);
    assert_eq!(leaving, Leaving::To(Toward::Item(ka.clone())));

    // Opening another pin closes the open one; a click on it closes it.
    p.click("left", &ka);
    p.click("left", &kb);
    let (items, leaving) = p.list(&shown);
    assert_eq!(find(&items, "panel").parent.as_deref(), Some(kb.as_str()));
    assert_eq!(leaving, Leaving::To(Toward::Item(ka.clone())));
    p.click("left", &kb);
    assert!(!keys(&p.items()).contains(&"panel".to_string()));

    // The missing folder appears.
    std::fs::create_dir_all(&c).unwrap();
    p.wait("found", &Vec::new(), |i| {
        label(i, &kc) == ["c · 0", "Empty"]
    });

    // Taken out of the config, its place is kept; put back, it is where
    // it was.
    drop(p);
    let p = Plugin::new(options(serde_json::json!([{ "path": s(&a) }])));
    let items = p.items();
    assert_eq!(keys(&items), std::slice::from_ref(&ka));
    assert_eq!(items[0].at, Some((0.5, 0.25)));
    drop(p);
    let saved: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&state).unwrap()).unwrap();
    assert_eq!(saved["pins"][s(&b)]["x"], 1.0);
    let p = Plugin::new(options(all));
    assert_eq!(find(&p.items(), &kb).at, Some((1.0, 1.0)));

    // A placement with only `path`: one pin.
    drop(p);
    let p = Plugin::new(serde_json::json!({
        "path": s(&b),
        "tumbler": false,
        "state": s(&state),
    }));
    assert_eq!(keys(&p.items()), [kb]);

    std::fs::remove_dir_all(dir).unwrap();
}

/// With `git`: the branch under the name, and a dot while anything is
/// uncommitted, again when the index changes.
#[test]
fn a_git_pin() {
    let dir = temp("git");
    let repo = dir.join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    let git = |args: &[&str]| {
        std::process::Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args(args)
            .output()
            .is_ok_and(|o| o.status.success())
    };
    if !git(&["init", "-q", "-b", "trunk"]) {
        eprintln!("no git: skipped");
        return;
    }
    std::fs::write(repo.join("a.txt"), "a").unwrap();
    let p = Plugin::new(serde_json::json!({
        "pins": [{ "path": repo.to_string_lossy(), "git": true }],
        "tumbler": false,
        "state": dir.join("state.json").to_string_lossy(),
    }));
    let key = format!("pin:{}", repo.to_string_lossy());
    let dirty = |items: &[DesktopItem]| {
        (find(items, &key).tree.walk().iter()).any(|n| n.key.as_deref() == Some("dirty"))
    };
    p.wait("the branch", &Vec::new(), |i| {
        label(i, &key).contains(&"trunk".to_string()) && dirty(i)
    });
    // Committed: clean.
    assert!(git(&["add", "a.txt"]));
    assert!(git(&[
        "-c",
        "user.name=t",
        "-c",
        "user.email=t@t",
        "commit",
        "-q",
        "-m",
        "a"
    ]));
    p.wait("clean", &Vec::new(), |i| !dirty(i));
    std::fs::remove_dir_all(dir).unwrap();
}
