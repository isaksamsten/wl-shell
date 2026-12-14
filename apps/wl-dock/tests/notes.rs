//! The notes plugin as wl-wallpaper runs it, against a fake `wl-note`
//! that prints a notes folder and a listing: the archived notes that say
//! `desktop = true` are sheets with their Markdown, the others are in the
//! `+` card; a click on a sheet unarchives it into wl-note's column, a
//! click on its tape takes it off the desktop, and the card's rows put
//! notes on the desktop and take them off. A change in the notes folder
//! reads them again. Each sheet is an item of its own, which keeps the
//! place the user moved it to in a state file, read back at setup; the
//! places of notes wl-note no longer lists go.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use wl_shell_lua::channel::PopupEvent;
use wl_shell_lua::ui::{Kind, Node};
use wl_shell_lua::{
    DesktopItem, Event, InstanceSpec, Reply, RequestKind, Role, Runtime, Settings, Source,
};

const NOTES: &str = include_str!("../../../plugins/notes/init.lua");
const WAIT: Duration = Duration::from_secs(10);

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

fn temp() -> PathBuf {
    let dir = std::env::temp_dir().join(format!("wl-dock-notes-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("notes")).unwrap();
    dir
}

/// A `wl-note` that logs its arguments and answers `path` and `list`.
fn fake_wl_note(dir: &Path) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let script = dir.join("wl-note");
    let d = dir.display();
    std::fs::write(
        &script,
        format!(
            "#!/bin/sh\necho \"$*\" >> '{d}/log'\ncase \"$1\" in\n  path) echo '{d}/notes/' ;;\n  list) cat '{d}/list.json' ;;\nesac\n"
        ),
    )
    .unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    script
}

fn listing(dir: &Path, notes: &[(&str, &str, bool)]) {
    listed(
        dir,
        &notes
            .iter()
            .map(|&(p, t, d)| (p, t, true, d))
            .collect::<Vec<_>>(),
    );
}

/// The listing of `wl-note list --all`: (path, title, archived, desktop).
fn listed(dir: &Path, notes: &[(&str, &str, bool, bool)]) {
    let notes: Vec<_> = (notes.iter())
        .map(|(path, title, archived, desktop)| {
            serde_json::json!({
                "path": path, "title": title, "color": "blue", "global": true,
                "archived": archived, "desktop": desktop, "due": null, "overdue": false,
                "match": [], "tags": [], "error": null, "warnings": [],
            })
        })
        .collect();
    std::fs::write(
        dir.join("list.json"),
        serde_json::to_string(&notes).unwrap(),
    )
    .unwrap();
}

struct Plugin {
    rt: Runtime,
    recv: Receiver<Event>,
}

impl Plugin {
    fn ask(&self, kind: RequestKind) -> Reply {
        let ticket = self.rt.request("n", kind, WAIT).unwrap();
        let end = Instant::now() + WAIT;
        loop {
            match (self.recv.recv_timeout(end - Instant::now())).expect("no answer") {
                Event::Answer(a) if a.id == ticket.id => return a.result.unwrap(),
                Event::Failed { error, .. } => panic!("{error}"),
                _ => {}
            }
        }
    }

    fn items(&self) -> Vec<DesktopItem> {
        let frame = wl_shell_lua::Frame {
            w: 1200.0,
            h: 900.0,
            scale: 1,
            output: None,
            anchor: "top-left".into(),
            scheme: "dark".into(),
            backdrop: None,
            outputs: vec!["DP-1".into()],
            ..Default::default()
        };
        match self.ask(RequestKind::Desktop(frame)) {
            Reply::DesktopItems(items, _) => items.to_vec(),
            r => panic!("{r:?}"),
        }
    }

    /// Every item's tree under one root, to look through.
    fn desktop(&self) -> Option<Arc<Node>> {
        let trees = self
            .items()
            .into_iter()
            .map(|i| (*i.tree).clone())
            .collect();
        Some(Arc::new(Node::new(Kind::Col).with_children(trees)))
    }

    /// The items, once `check` holds for them.
    fn wait_items(&self, what: &str, check: impl Fn(&[DesktopItem]) -> bool) -> Vec<DesktopItem> {
        let end = Instant::now() + WAIT;
        loop {
            let items = self.items();
            if check(&items) {
                return items;
            }
            assert!(Instant::now() < end, "{what}: {items:?}");
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// The tree, once `check` holds for it.
    fn wait(&self, what: &str, check: impl Fn(&Node) -> bool) -> Arc<Node> {
        let end = Instant::now() + WAIT;
        loop {
            if let Some(tree) = self.desktop()
                && check(&tree)
            {
                return tree;
            }
            assert!(
                Instant::now() < end,
                "{what}: {:?}",
                self.desktop().map(|t| texts(&t))
            );
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// A click on node `key` of item `item`.
    fn click(&self, item: &str, key: &str) {
        let kind = RequestKind::DesktopInteraction {
            item: Some(item.into()),
            output: None,
            key: key.into(),
            event: PopupEvent::Click,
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

fn notes(dir: &Path, script: &Path) -> Plugin {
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
        id: "n".into(),
        plugin: "notes".into(),
        source: Source::Code {
            name: "notes".into(),
            code: Arc::from(NOTES),
        },
        role: Role::Widget,
        app: None,
        options: serde_json::json!({
            "command": script.to_string_lossy(),
            "state": dir.join("state/notes.json").to_string_lossy(),
        }),
        budget: 1_000_000,
        shared: false,
    }]);
    Plugin { rt, recv }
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

#[test]
fn notes_on_the_desktop() {
    let dir = temp();
    let script = fake_wl_note(&dir);
    std::fs::write(
        dir.join("notes/groceries.md"),
        "+++\ndesktop = true\ncolor = \"blue\"\n+++\n# Groceries\n\n- [ ] milk\n- [x] eggs\n- bread\n\nSee **the** [list](https://e.test/a_b) now\n",
    )
    .unwrap();
    std::fs::write(dir.join("notes/old.md"), "# Old\nstuff\n").unwrap();
    listing(
        &dir,
        &[
            ("groceries.md", "Groceries", true),
            ("old.md", "Old", false),
        ],
    );

    let p = notes(&dir, &script);

    // The desktop note is a sheet with its Markdown; the other isn't.
    let tree = p.wait("the sheet", |t| texts(t).iter().any(|s| s == "Groceries"));
    let t = texts(&tree);
    let has = |s: &str| t.iter().any(|g| g == s);
    assert!(has("☐") && has("milk") && has("☑") && has("eggs"), "{t:?}");
    assert!(has("•") && has("bread"), "{t:?}");
    assert!(
        has("See <b>the</b> <a href=\"https://e.test/a_b\">list</a> now"),
        "{t:?}"
    );
    assert!(!has("Old"), "{t:?}");
    let k = keys(&tree);
    assert!(k.iter().any(|k| k == "note:groceries.md") && k.iter().any(|k| k == "plus"));
    assert!(
        (tree.walk().iter()).any(|n| matches!(n.kind, Kind::Canvas { .. })),
        "on paper"
    );
    // Each sheet an item that moves, placed by the host until moved; the
    // `+` in the anchor's corner, on top, not moving.
    let items = p.items();
    let summary: Vec<_> = (items.iter())
        .map(|i| (i.key.as_str(), i.at, i.movable))
        .collect();
    assert_eq!(
        summary,
        [("groceries.md", None, true), ("+", Some((0.0, 0.0)), false)]
    );

    // The `+` lists the archive; a row puts its note on the desktop, the
    // × takes one off.
    p.click("+", "plus");
    let tree = p.wait("the card", |t| texts(t).iter().any(|s| s == "Old"));
    assert!(texts(&tree).iter().any(|s| s == "From the archive"));
    p.click("+", "off:old.md");
    wait_log(&dir, "desktop old.md");
    p.click("+", "off-btn:groceries.md");
    wait_log(&dir, "desktop --off groceries.md");
    p.click("+", "close");
    p.wait("closed", |t| keys(t).iter().any(|k| k == "plus"));

    // Moved: it stays where it was left, on top of the sheets, and the
    // place is written down.
    listing(
        &dir,
        &[("groceries.md", "Groceries", true), ("old.md", "Old", true)],
    );
    std::fs::write(dir.join("notes/old.md"), "# Old\nstuff\n").unwrap();
    p.wait_items("both", |i| i.len() == 3);
    p.moved("groceries.md", 0.5, 0.25);
    let items = p.wait_items("moved", |i| i[1].at.is_some());
    let keys_of =
        |items: &[DesktopItem]| -> Vec<String> { items.iter().map(|i| i.key.clone()).collect() };
    assert_eq!(keys_of(&items), ["old.md", "groceries.md", "+"]);
    assert_eq!(items[1].at, Some((0.5, 0.25)));
    assert_eq!(items[1].output.as_deref(), Some("DP-1"));
    let state = || std::fs::read_to_string(dir.join("state/notes.json")).unwrap_or_default();
    let saved: serde_json::Value = serde_json::from_str(&state()).unwrap();
    assert_eq!(saved["version"], 1);
    assert_eq!(saved["notes"]["groceries.md"]["x"], 0.5);
    assert_eq!(saved["notes"]["groceries.md"]["output"], "DP-1");
    assert_eq!(saved["order"], serde_json::json!(["groceries.md"]));

    // A click on a sheet sends it to the column, to edit; it keeps its
    // place while it is there.
    p.click("groceries.md", "note:groceries.md");
    wait_log(&dir, "unarchive --focus groceries.md");
    p.wait("gone", |t| !texts(t).iter().any(|s| s == "Groceries"));
    listed(
        &dir,
        &[
            ("groceries.md", "Groceries", false, true),
            ("old.md", "Old", true, true),
        ],
    );
    std::fs::write(dir.join("notes/old.md"), "# Old\nstuff, again\n").unwrap();
    p.wait("read again", |t| {
        let t = texts(t);
        t.iter().any(|s| s == "Old") && t.iter().any(|s| s == "stuff, again")
    });
    assert!(state().contains("groceries.md"), "{}", state());

    // Read back at setup: back where it was left.
    drop(p);
    listing(
        &dir,
        &[("groceries.md", "Groceries", true), ("old.md", "Old", true)],
    );
    let p = notes(&dir, &script);
    let items = p.wait_items("read back", |i| i.len() == 3);
    assert_eq!(keys_of(&items), ["old.md", "groceries.md", "+"]);
    assert_eq!(items[1].at, Some((0.5, 0.25)));

    // Ripping its tape takes it off the desktop, back to the archive,
    // without opening it.
    p.click("old.md", "tape:old.md");
    wait_log(&dir, "desktop --off old.md");
    p.wait("ripped", |t| !texts(t).iter().any(|s| s == "Old"));
    let log = std::fs::read_to_string(dir.join("log")).unwrap();
    assert!(
        !log.lines().any(|l| l == "unarchive --focus old.md"),
        "{log}"
    );

    // Deleted: its place goes.
    listing(&dir, &[("old.md", "Old", false)]);
    std::fs::write(dir.join("notes/old.md"), "# Old\nstuff\n").unwrap();
    let end = Instant::now() + WAIT;
    while state().contains("groceries.md") {
        assert!(Instant::now() < end, "not pruned: {}", state());
        std::thread::sleep(Duration::from_millis(50));
    }
    let saved: serde_json::Value = serde_json::from_str(&state()).unwrap();
    // Nothing left (an empty list, which Lua's tables can't tell from an
    // empty object).
    let empty = |v: &serde_json::Value| {
        v.as_array().is_some_and(Vec::is_empty) || v.as_object().is_some_and(|o| o.is_empty())
    };
    assert!(empty(&saved["order"]) && empty(&saved["notes"]), "{saved}");

    std::fs::remove_dir_all(dir).unwrap();
}
