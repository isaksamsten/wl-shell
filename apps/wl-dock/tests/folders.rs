//! The folders plugin as wl-wallpaper runs it, on folders in a temporary
//! directory: pins from `pins` and from `path`, with their own options
//! over the placement's, one per path; their places kept in a state
//! file, also for pins taken out of the config; the list for opening a
//! pin, going into a folder and back, turning a page and closing; a
//! missing folder that appears; a new file while open; opening a file;
//! and moving a file onto a pin where its name is taken. Stacks: the
//! built-ins, groups in order, `rest`, patterns, `kind`, `depth`, their
//! keys, opening one, and drops onto them. And `shell/thumbs.lua`'s
//! names, on `shell.md5`.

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
        let source = wl_shell_lua::modules::find(&[plugins()], "folders").unwrap();
        Plugin::of(source, options)
    }

    /// The plugin in file `source`.
    fn of(source: PathBuf, options: serde_json::Value) -> Plugin {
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
            source: Source::File(source),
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

    /// A frame of the desktop, 1000 x 800, nothing shown.
    fn frame() -> wl_shell_lua::Frame {
        wl_shell_lua::Frame {
            w: 1000.0,
            h: 800.0,
            scale: 1,
            output: None,
            anchor: "top-left".into(),
            scheme: "dark".into(),
            backdrop: None,
            outputs: vec!["DP-1".into()],
            ..Default::default()
        }
    }

    /// The list, with the items shown where `shown` says.
    fn list(&self, shown: &Shown) -> (Vec<DesktopItem>, Leaving) {
        let mut frame = Plugin::frame();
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

/// The texts a pin's canvases draw: a stack's badge.
fn badge(tree: &Node) -> Vec<String> {
    use wl_shell_lua::ui::canvas::Cmd;
    (tree.walk().into_iter())
        .filter_map(|n| match &n.kind {
            Kind::Canvas { commands, .. } => Some(commands),
            _ => None,
        })
        .flatten()
        .filter_map(|c| match c {
            Cmd::Text { text, .. } => Some(text.clone()),
            _ => None,
        })
        .collect()
}

/// A pin as it says what it is: a folder's label (`a · 3`), or a stack's
/// name and its badge, the same way.
fn counted(items: &[DesktopItem], key: &str) -> String {
    let tree = &find(items, key).tree;
    match badge(tree).as_slice() {
        [] => texts(tree)[0].clone(),
        [n] => format!("{} · {n}", texts(tree)[0]),
        b => panic!("{key}: badges {b:?}"),
    }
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

fn tile_keys(items: &[DesktopItem]) -> Vec<String> {
    (items.iter())
        .filter(|i| i.key.starts_with("file:"))
        .map(|i| i.key.clone())
        .collect()
}

/// Stacks: the built-ins, and groups of a pin's own, each file in the
/// first that matches (by name, by path, `**`, `kind`), from two levels
/// of subfolders; the rest in `Other` (or nowhere); empty stacks hidden,
/// and a folder without any one pin; their places by `path#stack`;
/// opening one, flat, and a folder from it; dropping a file onto another
/// stack of its folder (back) and onto another folder's (moved).
#[test]
fn stacks() {
    let dir = temp("stacks");
    let s = |p: &Path| p.to_string_lossy().into_owned();
    let write = |p: PathBuf| {
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, "x").unwrap();
    };
    let down = dir.join("down");
    for f in [
        "pic.png",
        "clip.mp4",
        "notes.txt",
        "a.zip",
        "x.bin",
        "sub/inner.png",
    ] {
        write(down.join(f));
    }
    let docs = dir.join("docs");
    for f in [
        "mom_1.pdf",
        "MOM_2.PDF",
        "taxes/mom_x.pdf",
        "invoice_3.pdf",
        "stuff_faktura.odt",
        "taxes/2025/t.pdf",
        "deep.txt",
        "a/b/deep.txt",
        "a/b/c/deep.txt",
        "report.pdf",
        "photo.jpg",
        "notes.md",
        "x.bin",
        ".secret/hidden.pdf",
    ] {
        write(docs.join(f));
    }
    std::fs::create_dir_all(docs.join("old.pdf")).unwrap();
    let pics = dir.join("pics");
    write(pics.join("a.png"));
    write(pics.join("b.txt"));
    let empty = dir.join("empty");
    std::fs::create_dir_all(&empty).unwrap();
    let state = dir.join("state.json");
    let p = Plugin::new(serde_json::json!({
        "pins": [
            { "path": s(&down), "stacks": true },
            { "path": s(&docs), "depth": 2, "stacks": [
                { "name": "Mom", "match": "mom_*.pdf", "color": "#f7768e" },
                { "name": "Invoices", "match": ["invoice*", "*FAKTURA*"] },
                { "name": "Taxes", "match": "taxes/**" },
                { "name": "Deep", "match": "**/deep.txt" },
                { "name": "PDFs", "match": "*.pdf", "kind": "document" },
                { "name": "Pictures", "kind": "image" },
                "documents",
            ]},
            { "path": s(&pics), "stacks": ["images"], "rest": false },
            { "path": s(&empty), "stacks": true },
        ],
        "tumbler": false,
        "state": s(&state),
    }));
    let key = |p: &Path, stack: &str| format!("pin:{}#{stack}", s(p));
    let file = |p: &Path| format!("file:{}", s(p));

    // The built-ins, in their order, without the empty `Audio`; a folder
    // is in `Folders`, and depth 0 doesn't look into it.
    let items = p.items();
    let mut want: Vec<(String, String)> = [
        ("Folders", 1),
        ("Images", 1),
        ("Videos", 1),
        ("Documents", 1),
        ("Archives", 1),
        ("Other", 1),
    ]
    .iter()
    .map(|(n, c)| (key(&down, n), format!("{n} · {c}")))
    .collect();
    // The first group that matches wins (`Mom` over `PDFs`, by name at
    // any depth, case ignored); `taxes/**` by path; `**/` none or any
    // folders, down to `depth`; `kind` and `match` both (the folder
    // `old.pdf` isn't a document); folders only at the top, in `Other`;
    // dot folders not gone into.
    want.extend(
        [
            ("Mom", 3),
            ("Invoices", 2),
            ("Taxes", 1),
            ("Deep", 2),
            ("PDFs", 1),
            ("Pictures", 1),
            ("Documents", 1),
            ("Other", 4),
        ]
        .iter()
        .map(|(n, c)| (key(&docs, n), format!("{n} · {c}"))),
    );
    // `rest = false`: `b.txt` is nowhere.
    want.push((key(&pics, "Images"), "Images · 1".into()));
    let got: Vec<(String, String)> = (items.iter())
        .map(|i| (i.key.clone(), counted(&items, &i.key)))
        .collect();
    // A folder with no stack to show: one pin, as without stacks.
    let kempty = format!("pin:{}", s(&empty));
    want.push((kempty.clone(), "empty · 0".into()));
    assert_eq!(got, want);
    assert!(items.iter().all(|i| i.movable && i.target));
    // A stack is no folder: its name, and its folder's under it; the
    // folder's own pin has its count in its label.
    assert_eq!(label(&items, &key(&docs, "Mom")), ["Mom", "docs"]);
    assert_eq!(label(&items, &key(&down, "Other")), ["Other", "down"]);
    assert!(badge(&find(&items, &kempty).tree).is_empty());

    // A stack's place, by `path#stack`.
    let mom = key(&docs, "Mom");
    p.moved(&mom, 0.5, 0.5);
    let saved: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&state).unwrap()).unwrap();
    assert_eq!(saved["pins"][format!("{}#Mom", s(&docs))]["x"], 0.5);

    // An empty stack comes once it has a file; the folder's own pin goes.
    write(down.join("song.mp3"));
    write(empty.join("a.png"));
    p.wait("audio", &Vec::new(), |i| {
        keys(i).contains(&key(&down, "Audio"))
            && keys(i).contains(&key(&empty, "Images"))
            && !keys(i).contains(&kempty)
    });

    // Opened: its files, flat, from the subfolders too (under their
    // names); the crumbs are the folder's and the stack's.
    p.click("left", &mom);
    let invoices = key(&docs, "Invoices");
    let down_images = key(&down, "Images");
    let shown: Shown = vec![
        (mom.clone(), [400.0, 200.0, 136.0, 140.0]),
        (invoices.clone(), [0.0, 0.0, 136.0, 140.0]),
        (down_images.clone(), [0.0, 600.0, 136.0, 140.0]),
    ];
    let (items, _) = p.list(&shown);
    let panel = find(&items, "panel");
    assert_eq!(panel.parent.as_deref(), Some(mom.as_str()));
    let header = texts(&panel.tree);
    assert!(header.contains(&"docs".into()) && header.contains(&"Mom".into()));
    let x = file(&docs.join("taxes/mom_x.pdf"));
    assert_eq!(
        tile_keys(&items),
        [
            file(&docs.join("mom_1.pdf")),
            file(&docs.join("MOM_2.PDF")),
            x.clone()
        ]
    );
    assert_eq!(find(&items, &x).from, Some(Toward::Item(mom.clone())));
    assert_eq!(label(&items, &x), ["mom_x.pdf", "taxes"]);

    // Onto another stack of its folder: back to its slot.
    let mut onto = shown.clone();
    onto.push((x.clone(), [0.0, 0.0, 100.0, 120.0]));
    p.list(&onto);
    p.moved(&x, 0.0, 0.0);
    let (items, leaving) = p.list(&onto);
    assert!(keys(&items).contains(&x));
    assert_ne!(leaving, Leaving::To(Toward::Item(invoices.clone())));
    assert!(docs.join("taxes/mom_x.pdf").exists());

    // Onto another folder's: into that folder, where it is a document.
    let mut onto = shown.clone();
    onto.push((x.clone(), [0.0, 612.0, 100.0, 120.0]));
    p.list(&onto);
    p.moved(&x, 0.0, 0.9);
    let (items, leaving) = p.list(&onto);
    assert_eq!(leaving, Leaving::To(Toward::Item(down_images.clone())));
    assert!(!keys(&items).contains(&x));
    let end = Instant::now() + WAIT;
    while !down.join("mom_x.pdf").exists() || docs.join("taxes/mom_x.pdf").exists() {
        assert!(Instant::now() < end, "not moved");
        std::thread::sleep(Duration::from_millis(50));
    }
    let down_docs = key(&down, "Documents");
    // Mom is open: its pile has lifted off (no badge), its tiles say.
    p.wait("moved", &shown, |i| {
        counted(i, &down_docs) == "Documents · 2" && badge(&find(i, &mom).tree).is_empty()
    });
    assert_eq!(tile_keys(&p.list(&shown).0).len(), 2);

    // The `Folders` stack: a folder opens in the panel, unfiltered.
    let folders = key(&down, "Folders");
    p.click("left", &folders);
    let shown: Shown = vec![(folders.clone(), [400.0, 200.0, 136.0, 140.0])];
    let (items, _) = p.list(&shown);
    assert_eq!(tile_keys(&items), [file(&down.join("sub"))]);
    p.click("left", &file(&down.join("sub")));
    let (items, _) = p.list(&shown);
    assert_eq!(tile_keys(&items), [file(&down.join("sub/inner.png"))]);
    let header = texts(&find(&items, "panel").tree);
    for crumb in ["down", "Folders", "sub"] {
        assert!(header.contains(&crumb.into()), "{header:?}");
    }
    // Back: the stack again.
    p.click("right", "panel");
    let (items, _) = p.list(&shown);
    assert_eq!(tile_keys(&items), [file(&down.join("sub"))]);

    std::fs::remove_dir_all(dir).unwrap();
}

/// `shell/thumbs.lua` names thumbnails as before it used `shell.md5`
/// (and as wl-dock does).
#[test]
fn thumbnail_names() {
    let dir = temp("thumbs");
    let probe = dir.join("probe.lua");
    std::fs::write(
        &probe,
        r#"
local thumbs = require("shell.thumbs")
local P = { api = 1 }
function P.desktop()
	return shell.ui.text({ thumbs.cached("/tmp/a b/ü & ö (1).png", "normal") })
end
return P
"#,
    )
    .unwrap();
    let p = Plugin::of(probe, serde_json::json!({}));
    let Reply::Desktop(Some(tree)) = p.ask(RequestKind::Desktop(Plugin::frame())) else {
        panic!("no tree");
    };
    let name = wl_shell_render::files::thumbnail_name(Path::new("/tmp/a b/ü & ö (1).png"));
    let text = &texts(&tree)[0];
    assert!(
        text.ends_with(&format!("/normal/{name}")),
        "{text} vs {name}"
    );
    std::fs::remove_dir_all(dir).unwrap();
}

/// `stacks.lua`'s globs, as Lua patterns.
#[test]
fn globs() {
    let dir = temp("globs");
    let probe = dir.join("probe.lua");
    std::fs::write(
        &probe,
        r#"
local stacks = require("folders.stacks")
local P = { api = 1 }
local function matches(glob, s)
	for _, p in ipairs(stacks.compile(glob)) do
		if s:lower():find(p) then
			return true
		end
	end
	return false
end
local cases = {
	{ "*.pdf", "a.pdf", true }, { "*.pdf", "a/b.pdf", false },
	{ "**/x.txt", "x.txt", true }, { "**/x.txt", "a/b/x.txt", true },
	{ "taxes/**", "taxes/a/b", true }, { "taxes/**", "taxes", false },
	{ "/taxes/*", "taxes/a", true },
	{ "a?c", "abc", true }, { "a?c", "a/c", false },
	{ "[ab]x", "bx", true }, { "[!ab]x", "cx", true }, { "[!ab]x", "ax", false },
	{ "[!a]x", "/x", false }, { "[a-c]1", "B1", true },
	{ "a.b", "axb", false }, { "%(1)+.txt", "%(1)+.txt", true }, { "[%^]", "^", true },
	{ "**/a/**/b", "a/b", true }, { "**/a/**/b", "x/a/y/z/b", true },
	{ "*FAKTURA*", "Stuff_Faktura.odt", true }, { "[", "[", true }, { "a]", "a]", true },
}
function P.desktop()
	local failed = {}
	for _, c in ipairs(cases) do
		if matches(c[1], c[2]) ~= c[3] then
			failed[#failed + 1] = c[1] .. " " .. c[2]
		end
	end
	assert(stacks.compile("") == nil)
	return shell.ui.text({ #failed == 0 and "ok" or table.concat(failed, "; ") })
end
return P
"#,
    )
    .unwrap();
    let p = Plugin::of(probe, serde_json::json!({}));
    let Reply::Desktop(Some(tree)) = p.ask(RequestKind::Desktop(Plugin::frame())) else {
        panic!("no tree");
    };
    assert_eq!(texts(&tree), ["ok"]);
    std::fs::remove_dir_all(dir).unwrap();
}
