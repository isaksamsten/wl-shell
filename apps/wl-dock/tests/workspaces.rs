//! The workspaces plugin's popup: each workspace's map pans along its
//! strip in a sideways scroll area that opens on the view.

use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use wl_shell_lua::ui::{Kind, Node};
use wl_shell_lua::{Event, InstanceSpec, Reply, RequestKind, Role, Runtime, Settings, Source};
use wl_shell_render::ui;

const WORKSPACES: &str = include_str!("../../../plugins/workspaces/init.lua");
const WAIT: Duration = Duration::from_secs(10);

/// umbriel's stream: one 1920 x 1080 monitor, one workspace, and a strip
/// of three columns, one half a screen to the left of the view and one
/// half a screen to its right.
fn stream() -> String {
    let lines = [
        serde_json::json!({ "event": "outputs", "data": [
            { "name": "DP-1", "position": { "x": 0, "y": 0 },
              "logical_size": { "width": 1920, "height": 1080 } },
        ]}),
        serde_json::json!({ "event": "workspaces", "data": [
            { "id": 1, "output": "DP-1", "index": 1, "active": true, "focused": true },
        ]}),
        serde_json::json!({ "event": "windows", "data": [
            { "id": 1, "app_id": "a", "workspace": 1, "x": -960, "y": 0, "w": 960, "h": 1080 },
            { "id": 2, "app_id": "b", "workspace": 1, "x": 0, "y": 0, "w": 1920, "h": 1080,
              "focused": true },
            { "id": 3, "app_id": "c", "workspace": 1, "x": 1920, "y": 0, "w": 960, "h": 1080 },
        ]}),
    ];
    let text: Vec<String> = lines.iter().map(|l| l.to_string()).collect();
    format!("printf '%s\\n' '{}'; sleep 30", text.join("' '"))
}

fn request(rt: &Runtime, recv: &Receiver<Event>, kind: RequestKind) -> Reply {
    let ticket = rt.request("ws", kind, WAIT).unwrap();
    let end = Instant::now() + WAIT;
    loop {
        match recv.recv_timeout(end - Instant::now()).expect("no answer") {
            Event::Answer(a) if a.id == ticket.id => return a.result.unwrap(),
            Event::Failed { instance, error } => panic!("{instance}: {error}"),
            _ => {}
        }
    }
}

fn find<'a>(tree: &'a Node, key: &str) -> Option<&'a Node> {
    tree.walk()
        .into_iter()
        .find(|n| n.key.as_deref() == Some(key))
}

struct NoImages;

impl ui::Resources for NoImages {
    fn app_icon(&mut self, _: &str, _: u32) -> Option<Arc<wl_shell_render::Image>> {
        None
    }
    fn icon(&mut self, _: &str, _: u32) -> Option<Arc<wl_shell_render::Image>> {
        None
    }
    fn image(&mut self, _: &str) -> Option<Arc<wl_shell_render::Image>> {
        None
    }
}

#[test]
fn a_map_opens_on_the_view_and_pans_along_the_strip() {
    let (send, recv) = channel();
    let send = Mutex::new(send);
    let rt = Runtime::new(Settings::default(), move |e| {
        let _ = send.lock().unwrap().send(e);
    })
    .unwrap();
    rt.configure(vec![InstanceSpec {
        id: "ws".into(),
        plugin: "workspaces".into(),
        source: Source::Code {
            name: "workspaces".into(),
            code: Arc::from(WORKSPACES),
        },
        role: Role::Widget,
        app: None,
        options: serde_json::json!({ "compositor": "umbriel", "command": stream() }),
        budget: 1_000_000,
        shared: false,
    }]);

    // Until it has heard the stream: the popup with the map.
    let end = Instant::now() + WAIT;
    let tree = loop {
        if let Reply::Popup(Some(tree)) = request(&rt, &recv, RequestKind::Popup)
            && find(&tree, "map:1").is_some()
        {
            break tree;
        }
        assert!(Instant::now() < end, "no map");
        std::thread::sleep(Duration::from_millis(20));
    };
    let map = find(&tree, "map:1").unwrap();
    assert!(matches!(
        map.kind,
        Kind::Scroll {
            horizontal: true,
            ..
        }
    ));
    // The map is 228 wide, the view 200 of it at 1920 / 200 to a pixel:
    // the column to its left is 100 wide, so the view is 100 along.
    let offset = map.offset.unwrap();
    assert!((offset - 100.0).abs() < 0.01, "{offset}");

    let req = ui::Request::new(
        tree.clone(),
        ui::Bounds::Content {
            max_w: 600.0,
            max_h: 800.0,
        },
        1,
        Arc::new(ui::Theme::default()),
    );
    let mut text = wl_shell_render::text::Text::new();
    let r = ui::render(&req, &mut text, &mut NoImages);
    // Painted, it goes there.
    let (_, at) = r.scroll.iter().find(|(k, _)| k == "map:1").unwrap();
    assert!((at - 100.0).abs() < 0.01, "{at}");
    // Its content is the strip (four screens' halves wide: 400) with the
    // peek on either end (14 each); it pans 200.
    let hit = r.hits.iter().find(|h| h.key == "map:1").unwrap();
    assert!((hit.rect.w - 228.0).abs() < 0.01, "{}", hit.rect.w);
    assert!((hit.content - 428.0).abs() < 0.5, "{}", hit.content);
    // Each window is a button on it.
    for id in ["w:1", "w:2", "w:3"] {
        assert!(find(&tree, id).is_some(), "{id}");
    }
}
