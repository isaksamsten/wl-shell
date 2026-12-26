//! The runtime end to end: real Lua states on the pool.

use std::path::PathBuf;
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use wl_shell_lua::{
    AppInfo, Event, InstanceSpec, Pending, Reply, RequestKind, Role, Runtime, Settings, Source,
};

const WAIT: Duration = Duration::from_secs(5);

fn runtime() -> (Runtime, Receiver<Event>) {
    let (send, recv) = channel();
    let send = Mutex::new(send);
    let settings = Settings {
        threads: 2,
        ..Settings::default()
    };
    let rt = Runtime::new(settings, move |e| {
        let _ = send.lock().unwrap().send(e);
    })
    .unwrap();
    (rt, recv)
}

fn code(id: &str, code: &str) -> InstanceSpec {
    InstanceSpec {
        id: id.into(),
        plugin: id.into(),
        source: Source::Code {
            name: id.into(),
            code: Arc::from(code),
        },
        role: Role::Widget,
        app: None,
        options: serde_json::json!({}),
        budget: 1_000_000,
        shared: false,
    }
}

/// The next event `pick` takes, skipping others.
fn next<T>(recv: &Receiver<Event>, mut pick: impl FnMut(Event) -> Option<T>) -> T {
    let end = Instant::now() + WAIT;
    loop {
        let left = end.saturating_duration_since(Instant::now());
        let e = recv.recv_timeout(left).expect("no such event in time");
        if let Some(t) = pick(e) {
            return t;
        }
    }
}

fn loaded(recv: &Receiver<Event>, id: &str) -> wl_shell_lua::Capabilities {
    next(recv, |e| match e {
        Event::Loaded { instance, caps } if instance == id => Some(caps),
        Event::Failed { instance, error } if instance == id => panic!("failed: {error}"),
        _ => None,
    })
}

fn failed(recv: &Receiver<Event>, id: &str) -> String {
    next(recv, |e| match e {
        Event::Failed { instance, error } if instance == id => Some(error),
        _ => None,
    })
}

fn label(rt: &Runtime, recv: &Receiver<Event>, id: &str) -> Result<Option<String>, String> {
    let ticket = rt.request(id, RequestKind::Label, WAIT).unwrap();
    next(recv, |e| match e {
        Event::Answer(a) if a.id == ticket.id => Some(a.result.map(|r| match r {
            Reply::Label(l) => l,
            _ => unreachable!(),
        })),
        _ => None,
    })
}

/// The host functions are one table under `shell`, which `shell.host`
/// names; no host has a global of its own. Reassigning `shell` doesn't
/// lose the app it backs (`set_app`).
#[test]
fn the_shell_namespace_is_the_hosts() {
    let (rt, recv) = runtime();
    rt.configure(vec![code(
        "ns",
        "return { label = function() \
           return tostring(dock) .. ',' .. shell.host .. ',' .. type(shell.ui) \
         end }",
    )]);
    loaded(&recv, "ns");
    assert_eq!(
        label(&rt, &recv, "ns").unwrap().as_deref(),
        Some("nil,dock,table")
    );

    // Another host: still `shell`, and no global of its name.
    let (send, recv) = channel();
    let send = Mutex::new(send);
    let settings = Settings {
        threads: 1,
        host: "wallpaper",
        ..Settings::default()
    };
    let rt = Runtime::new(settings, move |e| {
        let _ = send.lock().unwrap().send(e);
    })
    .unwrap();
    let mut spec = code(
        "ns",
        "local app, host = shell.app, shell.host; shell = nil; return { label = function() \
           return tostring(wallpaper) .. ',' .. host .. ',' .. tostring(app.name) \
         end }",
    );
    spec.app = Some(AppInfo::new("foot"));
    rt.configure(vec![spec]);
    loaded(&recv, "ns");
    assert_eq!(
        label(&rt, &recv, "ns").unwrap().as_deref(),
        Some("nil,wallpaper,foot")
    );
    rt.set_app(
        "ns",
        AppInfo {
            name: Some("Foot".into()),
            ..AppInfo::new("foot")
        },
    );
    next(&recv, |e| {
        matches!(e, Event::Redraw(i) if i == "ns").then_some(())
    });
    assert_eq!(
        label(&rt, &recv, "ns").unwrap().as_deref(),
        Some("nil,wallpaper,Foot")
    );
}

/// A desktop widget's `desktop(frame)` gets its box and the wallpaper
/// under it; a host leaves out what it doesn't have.
#[test]
fn desktop_frames() {
    let (send, recv) = channel();
    let send = Mutex::new(send);
    let settings = Settings {
        threads: 1,
        host: "wallpaper",
        without: &["span", "banner", "area"],
        ..Settings::default()
    };
    let rt = Runtime::new(settings, move |e| {
        let _ = send.lock().unwrap().send(e);
    })
    .unwrap();
    rt.configure(vec![code(
        "d",
        "return { desktop = function(f) \
           local b = f.backdrop \
           return shell.ui.text { string.format('%gx%g@%d %s %s %s %s %.2f %s %s', \
             f.w, f.h, f.scale, tostring(f.output), f.anchor, f.scheme, b.color, b.luminance, \
             tostring(shell.span), tostring(shell.banner)) } \
         end }",
    )]);
    let caps = loaded(&recv, "d");
    assert!(caps.widget.is_some_and(|w| w.desktop && !w.icon));
    let frame = wl_shell_lua::Frame {
        w: 360.0,
        h: 120.0,
        scale: 2,
        output: Some("DP-1".into()),
        anchor: "bottom-left".into(),
        scheme: "light".into(),
        backdrop: Some(wl_shell_lua::Backdrop {
            luminance: 0.75,
            color: 0x102030,
        }),
        ..Default::default()
    };
    let ticket = rt.request("d", RequestKind::Desktop(frame), WAIT).unwrap();
    let tree = next(&recv, |e| match e {
        Event::Answer(a) if a.id == ticket.id => Some(a.result),
        _ => None,
    });
    let Ok(Reply::Desktop(Some(tree))) = tree else {
        panic!("no tree: {tree:?}");
    };
    let text = format!("{tree:?}");
    assert!(
        text.contains("360x120@2 DP-1 bottom-left light #102030 0.75 nil nil"),
        "{text}"
    );
}

/// A desktop tree's nodes hear their events, each output's tree its own
/// (`per_output`); clicks outside them go to `on_click(button, output)`.
#[test]
fn desktop_interaction() {
    use wl_shell_lua::channel::PopupEvent;
    let (rt, recv) = runtime();
    rt.configure(vec![code(
        "d",
        "local log = {}
         return {
           per_output = true,
           desktop = function(f)
             return shell.ui.button { key = 'b', label = 'x', on_click = function()
               log[#log + 1] = 'b@' .. f.output
             end }
           end,
           on_click = function(btn, output) log[#log + 1] = btn .. '@' .. tostring(output) end,
           label = function() return table.concat(log, ',') end,
         }",
    )]);
    loaded(&recv, "d");
    let ask = |kind| {
        let ticket = rt.request("d", kind, WAIT).unwrap();
        next(&recv, |e| match e {
            Event::Answer(a) if a.id == ticket.id => Some(a.result.unwrap()),
            _ => None,
        })
    };
    for output in ["DP-1", "eDP-1"] {
        let frame = wl_shell_lua::Frame {
            w: 100.0,
            h: 100.0,
            scale: 1,
            output: Some(output.into()),
            anchor: "top-right".into(),
            scheme: "dark".into(),
            backdrop: None,
            ..Default::default()
        };
        assert!(matches!(
            ask(RequestKind::Desktop(frame)),
            Reply::Desktop(Some(_))
        ));
    }
    let click = |output: &str| RequestKind::DesktopInteraction {
        output: Some(output.into()),
        item: None,
        key: "b".into(),
        event: PopupEvent::Click,
    };
    assert_eq!(ask(click("DP-1")), Reply::Done);
    assert_eq!(ask(click("eDP-1")), Reply::Done);
    // No tree was drawn for every output: nothing hears it.
    let shared = RequestKind::DesktopInteraction {
        output: None,
        item: None,
        key: "b".into(),
        event: PopupEvent::Click,
    };
    assert_eq!(ask(shared), Reply::Done);
    let outside = RequestKind::DesktopClick {
        button: "right".into(),
        output: Some("DP-1".into()),
        item: None,
    };
    assert_eq!(ask(outside), Reply::Done);
    assert_eq!(
        label(&rt, &recv, "d"),
        Ok(Some("b@DP-1,b@eDP-1,right@DP-1".into()))
    );
}

/// A desktop hook may return items: each a tree with a key and a
/// place, read with errors naming the item; each item's nodes hear
/// their own events, and clicks, the wheel and moves name the item.
#[test]
fn desktop_items() {
    use wl_shell_lua::channel::PopupEvent;
    let (rt, recv) = runtime();
    rt.configure(vec![code(
        "d",
        "local log, bad, many = {}, false, false
         local ui = shell.ui
         local function note(k)
           return ui.button { key = 'b', label = k, on_click = function() log[#log + 1] = 'b:' .. k end }
         end
         return {
           desktop = function(f)
             if bad then
               return ui.items { { key = 'a', tree = note('a') }, { key = 'c', tree = ui.col { ui.col { 3 } } } }
             end
             if many then
               local l = {}
               for i = 1, 70 do l[i] = { key = 'n' .. i, tree = ui.text { 'x' } } end
               return ui.items(l)
             end
             local seen = {}
             for k, i in pairs(f.items) do seen[#seen + 1] = k .. '=' .. i.scheme .. '@' .. i.output end
             table.sort(seen)
             return ui.items {
               { key = 'a', x = 0.25, y = 2, movable = true, output = 'DP-1', tree = note('a') },
               { key = 'c', tree = ui.text { table.concat(f.outputs, ',') .. ';' .. table.concat(seen, ',') } },
             }
           end,
           on_click = function(btn, output, key) log[#log + 1] = btn .. '@' .. tostring(output) .. ':' .. tostring(key) end,
           on_scroll = function(dir, output, key) log[#log + 1] = dir .. ':' .. tostring(key) end,
           on_move = function(key, x, y, output) log[#log + 1] = string.format('%s>%.1f,%.1f@%s', key, x, y, output) end,
           on_message = function(msg) bad = msg.payload == 'bad'; many = msg.payload == 'many' end,
           topics = { 'set' },
           label = function() return table.concat(log, ' ') end,
         }",
    )]);
    loaded(&recv, "d");
    let ask = |kind| {
        let ticket = rt.request("d", kind, WAIT).unwrap();
        next(&recv, |e| match e {
            Event::Answer(a) if a.id == ticket.id => Some(a.result),
            _ => None,
        })
    };
    let mut frame = wl_shell_lua::Frame {
        w: 1000.0,
        h: 800.0,
        scale: 1,
        anchor: "top-left".into(),
        scheme: "dark".into(),
        outputs: vec!["DP-1".into(), "eDP-1".into()],
        ..Default::default()
    };
    frame.items.insert(
        "a".into(),
        wl_shell_lua::ItemFrame {
            output: "DP-1".into(),
            scheme: "light".into(),
            backdrop: None,
            ..Default::default()
        },
    );
    let Ok(Reply::DesktopItems(items, _)) = ask(RequestKind::Desktop(frame.clone())) else {
        panic!("no items");
    };
    let keys: Vec<&str> = items.iter().map(|i| i.key.as_str()).collect();
    assert_eq!(keys, ["a", "c"]);
    let a = &items[0];
    assert_eq!(
        (a.at, a.movable, a.output.as_deref()),
        (Some((0.25, 1.0)), true, Some("DP-1"))
    );
    let c = &items[1];
    assert_eq!((c.at, c.movable, c.output.as_deref()), (None, false, None));
    let text = format!("{:?}", c.tree);
    assert!(text.contains("DP-1,eDP-1;a=light@DP-1"), "{text}");
    // Each item's nodes, by the item's key.
    let tell = |kind| assert_eq!(ask(kind), Ok(Reply::Done));
    tell(RequestKind::DesktopInteraction {
        output: None,
        item: Some("a".into()),
        key: "b".into(),
        event: PopupEvent::Click,
    });
    // Not the tree's: nothing hears it.
    tell(RequestKind::DesktopInteraction {
        output: None,
        item: None,
        key: "b".into(),
        event: PopupEvent::Click,
    });
    tell(RequestKind::DesktopClick {
        button: "left".into(),
        output: Some("DP-1".into()),
        item: Some("c".into()),
    });
    tell(RequestKind::DesktopScroll {
        dir: "up".into(),
        output: Some("DP-1".into()),
        item: Some("a".into()),
    });
    tell(RequestKind::DesktopMove {
        key: "a".into(),
        x: 0.5,
        y: 0.0,
        output: "eDP-1".into(),
    });
    assert_eq!(
        label(&rt, &recv, "d"),
        Ok(Some("b:a left@DP-1:c up:a a>0.5,0.0@eDP-1".into()))
    );
    // A bad item is named in the error.
    let set = |what: &str| {
        let msg = wl_shell_lua::Message::new("set", serde_json::json!(what), "test");
        tell(RequestKind::Message(msg));
    };
    set("bad");
    let err = ask(RequestKind::Desktop(frame.clone())).unwrap_err();
    assert!(err.contains("items[2].tree.col[1].col[1]"), "{err}");
    // More than 64: the rest are left out.
    set("many");
    let Ok(Reply::DesktopItems(items, _)) = ask(RequestKind::Desktop(frame)) else {
        panic!("no items");
    };
    assert_eq!(items.len(), wl_shell_lua::MAX_DESKTOP_ITEMS);
}

/// Items say how they move: `animate`, `from`, `delay`, `parent` and
/// `at`, and `ui.items(list, {leaving})`; the frame says where items
/// and widgets are. A bad parent and a cycle are named in the error.
#[test]
fn desktop_item_motion() {
    use wl_shell_lua::{Leaving, Toward};
    let (rt, recv) = runtime();
    rt.configure(vec![code(
        "m",
        "local ui, mode = shell.ui, 'ok'
         return {
           desktop = function(f)
             local t = ui.text { 'x' }
             if mode == 'orphan' then
               return ui.items { { key = 'a', tree = t }, { key = 'b', parent = 'z', tree = t } }
             elseif mode == 'cycle' then
               return ui.items {
                 { key = 'a', parent = 'c', tree = t },
                 { key = 'b', parent = 'a', tree = t },
                 { key = 'c', parent = 'b', tree = t },
               }
             elseif mode == 'at' then
               return ui.items { { key = 'a', at = { 1, 2 }, tree = t } }
             elseif mode == 'grow' then
               return ui.items {
                 { key = 'pin', target = true, behind = true, tree = t },
                 { key = 'panel', grow = true, from = 'pin', tree = ui.box { variant = 'glass', t } },
               }
             elseif mode == 'grow-from' then
               return ui.items { { key = 'a', grow = true, from = { 0, 12 }, tree = ui.box { t } } }
             elseif mode == 'grow-box' then
               return ui.items { { key = 'a', tree = t }, { key = 'b', grow = true, from = 'a', tree = t } }
             elseif mode == 'target' then
               return ui.items { { key = 'a', target = 1, tree = t } }
             end
             local a, w = f.items.p, f.widgets['DP-1'] and f.widgets['DP-1'][1]
             local seen = a and string.format('%g,%g,%g,%g/%g,%g', a.rect.x, a.rect.y, a.rect.w, a.rect.h, a.area.w, a.area.h) or 'none'
             local wseen = w and string.format('%g,%g,%g,%g', w.x, w.y, w.w, w.h) or 'none'
             local opts = ({ key = { leaving = 'p' }, off = { leaving = { 48, 0 } }, gone = { leaving = false } })[mode]
             return ui.items({
               { key = 'p', animate = true, from = { 0, 12 }, tree = ui.text { seen .. ';' .. wseen } },
               { key = 'c', parent = 'p', at = { 10, 20.5 }, from = 'p', delay = 4000, tree = t },
               { key = 'd', parent = 'c', delay = 20.4, tree = t },
             }, opts)
           end,
           on_message = function(msg) mode = msg.payload end,
           topics = { 'set' },
         }",
    )]);
    loaded(&recv, "m");
    let ask = |kind| {
        let ticket = rt.request("m", kind, WAIT).unwrap();
        next(&recv, |e| match e {
            Event::Answer(a) if a.id == ticket.id => Some(a.result),
            _ => None,
        })
    };
    let set = |what: &str| {
        let msg = wl_shell_lua::Message::new("set", serde_json::json!(what), "test");
        assert_eq!(ask(RequestKind::Message(msg)), Ok(Reply::Done));
    };
    let mut frame = wl_shell_lua::Frame {
        w: 1000.0,
        h: 800.0,
        scale: 1,
        anchor: "top-left".into(),
        scheme: "dark".into(),
        ..Default::default()
    };
    frame.items.insert(
        "p".into(),
        wl_shell_lua::ItemFrame {
            output: "DP-1".into(),
            scheme: "dark".into(),
            backdrop: None,
            rect: [10.0, 20.0, 300.0, 200.0],
            area: [1000.0, 800.0],
        },
    );
    frame
        .widgets
        .insert("DP-1".into(), vec![[700.0, 0.0, 300.0, 100.0]]);
    let Ok(Reply::DesktopItems(items, leaving)) = ask(RequestKind::Desktop(frame.clone())) else {
        panic!("no items");
    };
    assert_eq!(leaving, Leaving::Back);
    let (p, c, d) = (&items[0], &items[1], &items[2]);
    assert!(p.animate && !c.animate);
    assert_eq!(p.from, Some(Toward::Offset(0.0, 12.0)));
    assert_eq!(c.from, Some(Toward::Item("p".into())));
    assert_eq!((c.parent.as_deref(), c.offset), (Some("p"), (10.0, 20.5)));
    assert_eq!((d.parent.as_deref(), d.offset), (Some("c"), (0.0, 0.0)));
    // Delays are whole milliseconds, at most a second.
    assert_eq!(
        (p.delay, c.delay, d.delay),
        (0, wl_shell_lua::MAX_ITEM_DELAY, 20)
    );
    let text = format!("{:?}", p.tree);
    assert!(
        text.contains("10,20,300,200/1000,800;700,0,300,100"),
        "{text}"
    );
    // Where the ones that go go.
    for (mode, want) in [
        ("key", Leaving::To(Toward::Item("p".into()))),
        ("off", Leaving::To(Toward::Offset(48.0, 0.0))),
        ("gone", Leaving::Gone),
    ] {
        set(mode);
        let Ok(Reply::DesktopItems(_, leaving)) = ask(RequestKind::Desktop(frame.clone())) else {
            panic!("no items");
        };
        assert_eq!(leaving, want, "{mode}");
    }
    // Growing out of another item, and drop targets.
    set("grow");
    let Ok(Reply::DesktopItems(items, _)) = ask(RequestKind::Desktop(frame.clone())) else {
        panic!("no items");
    };
    assert!(items[0].target && !items[0].grow);
    assert!(items[1].grow && !items[1].target);
    assert!(items[0].behind && !items[1].behind);
    // Errors name the item.
    for (mode, want) in [
        ("orphan", "items[2].parent: no item \"z\""),
        ("cycle", "items[1].parent: \"a\" is placed on itself"),
        ("at", "items[1].at: only with a parent"),
        (
            "grow-from",
            "items[1].grow: needs `from` to be an item's key",
        ),
        (
            "grow-box",
            "items[2].grow: its tree's root must be a ui.box",
        ),
        ("target", "items[1].target: expected a boolean"),
    ] {
        set(mode);
        let err = ask(RequestKind::Desktop(frame.clone())).unwrap_err();
        assert!(err.contains(want), "{mode}: {err}");
    }
}

#[test]
fn popup_handlers_run_on_the_instance() {
    let (rt, recv) = runtime();
    rt.configure(vec![code("p", "local n = 0; return { popup = function() return shell.ui.button{key='btn', label='Next', on_click=function() n=n+1 end} end, label=function() return n end }")]);
    assert!(loaded(&recv, "p").widget.unwrap().popup);
    let request = |kind| {
        let ticket = rt.request("p", kind, WAIT).unwrap();
        next(&recv, |e| match e {
            Event::Answer(a) if a.id == ticket.id => Some(a.result.unwrap()),
            _ => None,
        })
    };
    assert!(matches!(request(RequestKind::Popup), Reply::Popup(Some(_))));
    assert_eq!(
        request(RequestKind::Interaction {
            key: "btn".into(),
            event: wl_shell_lua::channel::PopupEvent::Click
        }),
        Reply::Done
    );
    assert_eq!(label(&rt, &recv, "p").unwrap().as_deref(), Some("1"));
}

#[test]
fn flips_and_drags_reach_their_handlers() {
    use wl_shell_lua::channel::PopupEvent;
    let (rt, recv) = runtime();
    rt.configure(vec![code(
        "f",
        "local log = {}
         local ui = shell.ui
         return {
           popup = function()
             return ui.flip{ key = 'cell', on_flip = function(back) log[#log + 1] = 'flip:' .. tostring(back) end,
               ui.col{ key = 'front', drag = { path = '/tmp/x.png', on_done = function(a)
                 log[#log + 1] = 'done:' .. tostring(a) end } },
               ui.col{},
             }
           end,
           label = function() return table.concat(log, ',') end,
         }",
    )]);
    loaded(&recv, "f");
    let request = |kind| {
        let ticket = rt.request("f", kind, WAIT).unwrap();
        next(&recv, |e| match e {
            Event::Answer(a) if a.id == ticket.id => Some(a.result.unwrap()),
            _ => None,
        })
    };
    assert!(matches!(request(RequestKind::Popup), Reply::Popup(Some(_))));
    for (key, event) in [
        ("cell", PopupEvent::Flip(true)),
        ("front", PopupEvent::DragDone(Some("move"))),
        ("front", PopupEvent::DragDone(None)),
    ] {
        let key = key.into();
        assert_eq!(
            request(RequestKind::Interaction { key, event }),
            Reply::Done
        );
    }
    assert_eq!(
        label(&rt, &recv, "f").unwrap().as_deref(),
        Some("flip:true,done:move,done:nil")
    );
}

#[test]
fn notification_ui_and_input_handlers() {
    use wl_shell_lua::channel::{Activation, PopupEvent, Swipe};
    use wl_shell_lua::ui::{Kind, TextStyle};

    let (rt, recv) = runtime();
    rt.configure(vec![code("views", r#"
        local ui = shell.ui
        local log = {}
        local function add(s) log[#log + 1] = s end
        return {
          label = function()
            assert(shell.activation_token() == nil)
            return table.concat(log, ',')
          end,
          popup = function() return ui.col {
            key = 'root', swipe = add,
            ui.text { '<a href="https://example.test/">Link</a>', key='text', markup=true, on_link=add },
            ui.code { lines = { 'first', { 'second', color='accent', background='card' } }, line_numbers=true },
            ui.time { at = 123 },
            ui.image { pixels = {1, 1, 4, true, 8, 4, string.char(220, 0, 40, 128)} },
            ui.button { key='button', shortcut='Ctrl+Return', armed=false, on_click=function()
              add(shell.activation_token('app.example') or 'no token')
              assert(shell.activation_token() == nil)
            end },
          } end,
        }
    "#)]);
    loaded(&recv, "views");
    let ask = |kind, activation| {
        let ticket = rt
            .request_with_activation("views", kind, WAIT, activation)
            .unwrap();
        next(&recv, |e| match e {
            Event::Answer(a) if a.id == ticket.id => Some(a.result.unwrap()),
            _ => None,
        })
    };
    let Reply::Popup(Some(tree)) = ask(RequestKind::Popup, None) else {
        panic!("expected a tree");
    };
    assert!(tree.handlers.swipe && tree.children[0].handlers.link);
    let lines = &tree.children[1].children;
    assert!(
        matches!(&lines[1].kind, Kind::Text { text, style: TextStyle::Code, color: Some(_), .. } if text == "2  second")
    );
    assert!(lines[1].look.background.is_some());
    assert!(matches!(tree.children[2].kind, Kind::Time { at: 123 }));
    assert!(
        matches!(&tree.children[3].kind, Kind::Image { pixels: Some(img), .. } if img.data == [20, 0, 110, 128])
    );
    assert!(
        matches!(&tree.children[4].kind, Kind::Button { shortcut: Some(s), armed: false, .. } if s == "Ctrl+Return")
    );
    for (key, event, activation) in [
        (
            "text",
            PopupEvent::Link("https://example.test/".into()),
            None,
        ),
        ("root", PopupEvent::Swipe(Swipe::Left), None),
        (
            "button",
            PopupEvent::Click,
            Some(Activation::new(|app| {
                assert_eq!(app.as_deref(), Some("app.example"));
                Some("valid-token".into())
            })),
        ),
        ("button", PopupEvent::Click, None),
    ] {
        assert_eq!(
            ask(
                RequestKind::Interaction {
                    key: key.into(),
                    event
                },
                activation
            ),
            Reply::Done
        );
    }
    assert_eq!(
        label(&rt, &recv, "views").unwrap().as_deref(),
        Some("https://example.test/,left,valid-token,no token")
    );
}

#[test]
fn item_clicks_and_the_app() {
    let (rt, recv) = runtime();
    let source = "local got = 'none'
        local app = shell.app
        return {
          on_click = function(button) got = button end,
          on_app = function() got = 'renamed' end,
          label = function()
            if not app then return 'nil:' .. got end
            return app.id .. ':' .. tostring(app.desktop) .. ':' .. app.name .. ':' .. got
          end,
        }";
    let mut app = code("app", source);
    app.app = Some(AppInfo::new("foot"));
    rt.configure(vec![code("w", source), app]);
    // Either may load first.
    let mut waiting = vec!["w", "app"];
    while !waiting.is_empty() {
        let (id, caps) = next(&recv, |e| match e {
            Event::Loaded { instance, caps } => Some((instance, caps)),
            _ => None,
        });
        assert!(caps.widget.unwrap().on_click);
        waiting.retain(|w| *w != id);
    }
    let ticket = rt
        .request("w", RequestKind::Click("middle".into()), WAIT)
        .unwrap();
    let done = next(&recv, |e| match e {
        Event::Answer(a) if a.id == ticket.id => Some(a.result),
        _ => None,
    });
    assert_eq!(done, Ok(Reply::Done));
    assert_eq!(label(&rt, &recv, "w"), Ok(Some("nil:middle".into())));
    assert_eq!(
        label(&rt, &recv, "app"),
        Ok(Some("foot:nil:foot:none".into()))
    );
    // The dock learns the app's other names: the same table changes, the
    // plugin hears of it and redraws.
    let names = AppInfo {
        desktop: Some("org.codeberg.dnkl.foot".into()),
        name: Some("Foot".into()),
        ..AppInfo::new("foot")
    };
    rt.set_app("app", names.clone());
    next(&recv, |e| {
        matches!(e, Event::Redraw(i) if i == "app").then_some(())
    });
    assert_eq!(
        label(&rt, &recv, "app"),
        Ok(Some("foot:org.codeberg.dnkl.foot:Foot:renamed".into()))
    );
    // The same names again: nothing.
    rt.set_app("app", names);
    assert!(recv.recv_timeout(Duration::from_millis(200)).is_err());
}

#[test]
fn item_scrolling() {
    let (rt, recv) = runtime();
    rt.configure(vec![code(
        "w",
        "local got = {}
         return {
           on_scroll = function(dir, output) got[#got + 1] = dir .. '@' .. tostring(output) end,
           label = function() return table.concat(got, ',') end,
         }",
    )]);
    assert!(loaded(&recv, "w").widget.unwrap().on_scroll);
    for (dir, output) in [("down", Some("DP-1")), ("left", None)] {
        let kind = RequestKind::Scroll {
            dir: dir.into(),
            output: output.map(Into::into),
        };
        let ticket = rt.request("w", kind, WAIT).unwrap();
        let done = next(&recv, |e| match e {
            Event::Answer(a) if a.id == ticket.id => Some(a.result),
            _ => None,
        });
        assert_eq!(done, Ok(Reply::Done));
    }
    assert_eq!(
        label(&rt, &recv, "w"),
        Ok(Some("down@DP-1,left@nil".into()))
    );
}

#[test]
fn modules_load_once_and_the_clock() {
    let dir = std::env::temp_dir().join(format!("wl-shell-lua-greet-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("greet.lua"),
        "return { hi = function() return 'hi' end }",
    )
    .unwrap();
    let (send, recv) = channel();
    let send = Mutex::new(send);
    let settings = Settings {
        threads: 1,
        dirs: vec![dir.clone()],
        ..Settings::default()
    };
    let rt = Runtime::new(settings, move |e| {
        let _ = send.lock().unwrap().send(e);
    })
    .unwrap();
    rt.configure(vec![code(
        "a",
        "local g = require 'greet'
         assert(require 'greet' == g)
         assert(not pcall(require, 'other'))
         return { label = function()
           local now = shell.now()
           assert(math.type(now) == 'float' and math.abs(now - os.time()) < 2)
           return g.hi()
         end }",
    )]);
    loaded(&recv, "a");
    assert_eq!(label(&rt, &recv, "a"), Ok(Some("hi".into())));
    std::fs::remove_dir_all(&dir).unwrap();
}

/// `require` looks along the search path as Lua does (`?.lua`, then
/// `?/init.lua`), and nowhere else: not in the plugin's folder, unless
/// that is on the path, and nothing is built in.
#[test]
fn modules_along_the_search_path() {
    let root = std::env::temp_dir().join(format!("wl-shell-lua-dirs-{}", std::process::id()));
    let (own, first, second) = (root.join("own"), root.join("first"), root.join("second"));
    for dir in [&own, &first.join("pkg/private"), &second] {
        std::fs::create_dir_all(dir).unwrap();
    }
    std::fs::write(own.join("a.lua"), "return 'own'").unwrap();
    std::fs::write(first.join("pkg/init.lua"), "return 'first'").unwrap();
    std::fs::write(first.join("pkg/private/color.lua"), "return 'private'").unwrap();
    std::fs::write(second.join("pkg.lua"), "return 'second'").unwrap();
    std::fs::write(second.join("b.lua"), "return 'second'").unwrap();
    let (send, recv) = channel();
    let send = Mutex::new(send);
    let settings = Settings {
        threads: 1,
        dirs: vec![first.clone(), second.clone()],
        ..Settings::default()
    };
    let rt = Runtime::new(settings, move |e| {
        let _ = send.lock().unwrap().send(e);
    })
    .unwrap();
    let path = own.join("p.lua");
    std::fs::write(
        &path,
        "local got = table.concat({ require('pkg'), require('pkg.private.color'),
                                    require('b') }, ',')
         assert(not pcall(require, 'a'))
         assert(not pcall(require, 'c'))
         assert(not pcall(require, '../a'))
         -- Where `require` finds a module, without loading it.
         local found = shell.searchpath('pkg.private.color')
         assert(found:find('pkg/private/color.lua', 1, true), found)
         local none, why = shell.searchpath('c')
         assert(none == nil and why:find('no module \"c\"', 1, true), why)
         assert(shell.searchpath('../a') == nil)
         return { label = function() return got end }",
    )
    .unwrap();
    rt.configure(vec![InstanceSpec {
        source: Source::File(path),
        ..code("p", "")
    }]);
    loaded(&recv, "p");
    assert_eq!(
        label(&rt, &recv, "p"),
        Ok(Some("first,private,second".into()))
    );
    // Another path: the instance starts again, along it.
    rt.set_dirs(vec![second.clone(), first.clone()]);
    loaded(&recv, "p");
    assert_eq!(
        label(&rt, &recv, "p"),
        Ok(Some("second,private,second".into()))
    );
    std::fs::remove_dir_all(&root).unwrap();
}

#[test]
fn a_label_with_options() {
    let (rt, recv) = runtime();
    let mut spec = code(
        "a",
        "local name
         return { setup = function(o) name = o.name end, label = function() return name end }",
    );
    spec.options = serde_json::json!({ "name": "Hello" });
    rt.configure(vec![spec]);
    assert!(loaded(&recv, "a").widget.unwrap().label);
    assert_eq!(label(&rt, &recv, "a"), Ok(Some("Hello".into())));
}

#[test]
fn timers_redraw() {
    let (rt, recv) = runtime();
    rt.configure(vec![code(
        "a",
        "local n = 0
         return {
           setup = function()
             local t = shell.every(20, function() n = n + 1; shell.redraw() end)
             shell.timer(10, function() end):cancel()
           end,
           label = function() return tostring(n) end,
         }",
    )]);
    loaded(&recv, "a");
    for _ in 0..3 {
        next(&recv, |e| {
            matches!(e, Event::Redraw(i) if i == "a").then_some(())
        });
    }
    let n: u32 = label(&rt, &recv, "a").unwrap().unwrap().parse().unwrap();
    assert!(n >= 3);
}

#[test]
fn spawned_lines_and_exit() {
    let (rt, recv) = runtime();
    rt.configure(vec![code(
        "a",
        "local lines, code = {}, nil
         return {
           setup = function()
             shell.spawn({'sh', '-c', 'echo one; echo two; exit 3'}, {
               on_line = function(l) lines[#lines + 1] = l end,
               on_exit = function(c) code = c; shell.redraw() end,
             })
           end,
           label = function() return table.concat(lines, ',') .. ':' .. tostring(code) end,
         }",
    )]);
    loaded(&recv, "a");
    next(&recv, |e| matches!(e, Event::Redraw(_)).then_some(()));
    assert_eq!(label(&rt, &recv, "a"), Ok(Some("one,two:3".into())));
}

#[test]
fn json_read_and_clipboard() {
    let (rt, recv) = runtime();
    let file = std::env::temp_dir().join(format!("wl-shell-lua-read-{}", std::process::id()));
    std::fs::write(&file, "text").unwrap();
    let code_ = format!(
        "return {{ label = function()
           local v = shell.json.decode('{{\"a\": [1, 2], \"b\": null}}')
           assert(v.a[2] == 2 and v.b == nil)
           local s = shell.json.encode({{ x = 'y' }})
           local t = shell.read({:?})
           local none, err = shell.read('/nonexistent/file')
           assert(none == nil and err)
           shell.clipboard('copied')
           return s .. t
         end }}",
        file.to_string_lossy()
    );
    rt.configure(vec![code("a", &code_)]);
    loaded(&recv, "a");
    let ticket = rt.request("a", RequestKind::Label, WAIT).unwrap();
    let mut copied = None;
    let answer = next(&recv, |e| match e {
        Event::Clipboard { text, .. } => {
            copied = Some(text);
            None
        }
        Event::Answer(a) if a.id == ticket.id => Some(a.result),
        _ => None,
    });
    assert_eq!(answer, Ok(Reply::Label(Some("{\"x\":\"y\"}text".into()))));
    assert_eq!(copied.as_deref(), Some("copied"));
    std::fs::remove_file(file).unwrap();
}

#[test]
fn the_sandbox() {
    let (rt, recv) = runtime();
    rt.configure(vec![code(
        "a",
        "return { label = function()
           assert(io == nil and debug == nil and package == nil)
           assert(os.execute == nil and os.remove == nil and os.exit == nil)
           assert(dofile == nil and loadfile == nil and string.dump == nil)
           assert(type(os.date('%Y')) == 'string' and type(os.time()) == 'number')
           assert(load('return 1 + 1')() == 2)
           assert(load('return x', 'c', 't', { x = 5 })() == 5)
           assert(not pcall(require, 'foo'))
           assert(not pcall(require, '../etc'))
           return 'ok'
         end }",
    )]);
    loaded(&recv, "a");
    assert_eq!(label(&rt, &recv, "a"), Ok(Some("ok".into())));
}

#[test]
fn a_hook_error_keeps_the_state() {
    let (rt, recv) = runtime();
    rt.configure(vec![code(
        "a",
        "local n = 0
         return { label = function() n = n + 1; if n == 1 then error('boom') end return 'x' .. n end }",
    )]);
    loaded(&recv, "a");
    assert!(label(&rt, &recv, "a").unwrap_err().contains("boom"));
    assert_eq!(label(&rt, &recv, "a"), Ok(Some("x2".into())));
}

/// Attentions: set in setup and in hooks, replaced and cleared by key,
/// limited per state, and cleared when the state goes.
#[test]
fn attentions_are_set_and_cleared() {
    use wl_shell_lua::MAX_ATTENTIONS;
    let (rt, recv) = runtime();
    let source = "return {
          setup = function(opts) shell.attention{ key = 'setup', color = '#ff0000', pulses = opts.n } end,
          label = function()
            shell.attention{ key = 'agent', app = 'foot', reveal = true }
            shell.attention.clear('setup')
            shell.attention.clear('never set')
            local ok, e = pcall(function()
              for i = 1, 20 do shell.attention{ key = 'k' .. i } end
            end)
            return tostring(e)
          end,
        }";
    let mut spec = code("a", source);
    spec.options = serde_json::json!({ "n": 1 });
    rt.configure(vec![spec.clone()]);
    type Got = (String, Option<wl_shell_lua::Attention>);
    let attention = |e: Event| match e {
        Event::Attention {
            instance,
            key,
            attention,
        } if instance == "a" => Some((key, attention)),
        _ => None,
    };
    // Set up before it says it loaded.
    let (key, a) = next(&recv, attention);
    let a = a.unwrap();
    assert_eq!((key.as_str(), a.pulses), ("setup", 1));
    assert_eq!(a.color, wl_shell_lua::ui::Color::Rgba(0xff0000ff));
    loaded(&recv, "a");
    let ticket = rt.request("a", RequestKind::Label, WAIT).unwrap();
    let mut got: Vec<Got> = Vec::new();
    let label = next(&recv, |e| match e {
        Event::Answer(a) if a.id == ticket.id => Some(a.result),
        e => {
            got.extend(attention(e));
            None
        }
    });
    let Ok(Reply::Label(Some(label))) = label else {
        panic!("{label:?}");
    };
    assert!(label.contains("more than 16"), "{label}");
    let agent = got[0].1.as_ref().unwrap();
    assert_eq!(
        (got[0].0.as_str(), agent.apps.as_slice(), agent.reveal),
        ("agent", ["foot".to_string()].as_slice(), true)
    );
    assert_eq!(got[1], ("setup".to_string(), None));
    // Then as many as fit.
    assert_eq!(got.len(), 2 + MAX_ATTENTIONS - 1);
    assert!(got[2..].iter().all(|(_, a)| a.is_some()));
    // Restarted: the old state's go, the new one sets its own.
    spec.options = serde_json::json!({ "n": 2 });
    rt.configure(vec![spec]);
    let mut cleared = Vec::new();
    let setup = next(&recv, |e| match attention(e)? {
        (key, None) => {
            cleared.push(key);
            None
        }
        (_, Some(a)) => Some(a),
    });
    assert_eq!(setup.pulses, 2);
    assert_eq!(cleared.len(), MAX_ATTENTIONS);
    assert!(cleared.contains(&"agent".to_string()));
}

/// Banners and areas: shown and opened from hooks, their trees asked for
/// by key with their own handlers, closed by the plugin or by the host
/// (which the plugin hears), and closed when the state goes.
#[test]
fn banners_and_areas() {
    use wl_shell_lua::channel::PopupEvent;
    use wl_shell_lua::{AreaKind, BannerPriority, View};
    let (rt, recv) = runtime();
    let source = "local log = {}
        local area
        return {
          label = function() return table.concat(log, ',') end,
          on_click = function(what)
            if what == 'left' then
              shell.banner.show{ key = 'n-1', timeout = 0, priority = 'critical' }
              shell.banner.show{ key = 'n-2' }
              area = shell.area.open{ key = 'perm', kind = 'prompt', priority = 'high',
                                     attention = { color = '#e5a50a' } }
            elseif what == 'middle' then
              area:close()
              shell.banner.close('n-2')
            end
          end,
          banner = function(key, ctx)
            if ctx.vertical then
              assert(ctx.position == 'left' or ctx.position == 'right')
              return shell.ui.progress{ orientation = 'vertical', value = 0.5 }
            end
            assert(ctx.position == 'bottom')
            return shell.ui.button{ key = 'x', label = key,
                                   on_click = function() log[#log + 1] = 'click ' .. key end }
          end,
          area = function(key) return shell.ui.text(key) end,
          on_banner_closed = function(key, why) log[#log + 1] = key .. ' ' .. why end,
        }";
    rt.configure(vec![code("v", source)]);
    loaded(&recv, "v");
    let request = |kind| {
        let ticket = rt.request("v", kind, WAIT).unwrap();
        let mut events = Vec::new();
        let reply = next(&recv, |e| match e {
            Event::Answer(a) if a.id == ticket.id => Some(a.result.unwrap()),
            e => {
                events.push(e);
                None
            }
        });
        (reply, events)
    };
    let (_, events) = request(RequestKind::Click("left".into()));
    let banners: Vec<_> = (events.iter())
        .filter_map(|e| match e {
            Event::Banner { key, banner, .. } => Some((key.clone(), banner.clone().unwrap())),
            _ => None,
        })
        .collect();
    assert_eq!(banners.len(), 2);
    assert_eq!(
        (banners[0].1.timeout, banners[0].1.priority),
        (None, BannerPriority::Critical)
    );
    assert_eq!(banners[1].1.timeout, Some(Duration::from_secs(5)));
    let area = (events.iter())
        .find_map(|e| match e {
            Event::Area { area, .. } => area.clone(),
            _ => None,
        })
        .unwrap();
    assert_eq!((area.kind, area.high), (AreaKind::Prompt, true));
    assert!(area.attention.is_some());
    // Their trees, by key, with their own handlers.
    let tree = |view| match request(RequestKind::Tree(view)).0 {
        Reply::Popup(tree) => tree,
        r => panic!("{r:?}"),
    };
    assert!(tree(View::Banner("n-1".into())).is_some());
    assert!(tree(View::Banner("n-2".into())).is_some());
    for view in [View::LeftBanner, View::RightBanner] {
        let bar = tree(view("n-1".into())).unwrap();
        assert!(matches!(
            bar.kind,
            wl_shell_lua::ui::Kind::Progress { vertical: true, .. }
        ));
    }
    assert!(tree(View::Area("perm".into())).is_some());
    assert!(tree(View::Banner("never".into())).is_none());
    let click = |key: &str| {
        request(RequestKind::ViewInteraction {
            view: View::Banner(key.into()),
            key: "x".into(),
            event: PopupEvent::Click,
        })
    };
    click("n-1");
    click("n-2");
    // The host closes one: the plugin hears it, once.
    let closed = |key: &str, why: &str| {
        request(RequestKind::Closed {
            view: View::Banner(key.into()),
            why: why.into(),
        })
    };
    closed("n-2", "timeout");
    closed("n-2", "timeout");
    assert_eq!(
        label(&rt, &recv, "v").unwrap().as_deref(),
        Some("click n-1,click n-2,n-2 timeout")
    );
    assert!(tree(View::Banner("n-2".into())).is_none());
    // The plugin closes its area; closing a closed banner says nothing.
    let (_, events) = request(RequestKind::Click("middle".into()));
    let gone: Vec<_> = (events.iter())
        .filter_map(|e| match e {
            Event::Area {
                key, area: None, ..
            } => Some(format!("area {key}")),
            Event::Banner {
                key, banner: None, ..
            } => Some(format!("banner {key}")),
            _ => None,
        })
        .collect();
    assert_eq!(gone, ["area perm"]);
    // Restarted: what is left of it closes.
    rt.configure(vec![code("v", &format!("{source} -- again"))]);
    let key = next(&recv, |e| match e {
        Event::Banner {
            key, banner: None, ..
        } => Some(key),
        _ => None,
    });
    assert_eq!(key, "n-1");
}

#[test]
fn an_endless_loop_hits_the_budget_and_restarts() {
    let (rt, recv) = runtime();
    let mut spec = code(
        "a",
        "return { label = function() while true do pcall(function() while true do end end) end end }",
    );
    spec.budget = 100_000;
    rt.configure(vec![spec.clone()]);
    loaded(&recv, "a");
    rt.configure(vec![
        spec,
        code("b", "return { label = function() return 'b' end }"),
    ]);
    loaded(&recv, "b");
    let started = Instant::now();
    let err = label(&rt, &recv, "a").unwrap_err();
    assert!(err.contains("budget"), "{err}");
    assert!(started.elapsed() < Duration::from_secs(2));
    // (It said Failed before the answer.) Not running until it restarts.
    assert!(label(&rt, &recv, "a").unwrap_err().contains("not running"));
    // The others go on, and it comes back after the backoff.
    assert_eq!(label(&rt, &recv, "b"), Ok(Some("b".into())));
    loaded(&recv, "a");
}

#[test]
fn a_late_answer_is_dropped() {
    let (rt, recv) = runtime();
    // Busy for a while (under its budget), then answers.
    let mut spec = code(
        "a",
        "return { label = function()
           local t = os.clock() + 0.2
           while os.clock() < t do end
           return 'late'
         end }",
    );
    spec.budget = u64::MAX / 2;
    rt.configure(vec![spec]);
    loaded(&recv, "a");
    let mut pending = Pending::default();
    let ticket = rt
        .request("a", RequestKind::Label, Duration::from_millis(50))
        .unwrap();
    pending.insert("a", ticket.clone());
    // A request that is already late isn't run at all: only one answer.
    let skipped = rt
        .request("a", RequestKind::Label, Duration::from_millis(50))
        .unwrap();
    let answer = next(&recv, |e| match e {
        Event::Answer(a) => Some(a),
        _ => None,
    });
    assert_eq!(answer.id, ticket.id);
    assert_eq!(answer.result, Ok(Reply::Label(Some("late".into()))));
    assert!(Instant::now() > ticket.deadline);
    assert!(pending.accept(answer, Instant::now()).is_none());
    assert!(recv.recv_timeout(Duration::from_millis(300)).map_or(
        true,
        |e| !matches!(e, Event::Answer(a) if a.id == skipped.id)
    ));
}

#[test]
fn compile_errors_wait_for_a_reload() {
    let (rt, recv) = runtime();
    let dir = std::env::temp_dir().join(format!("wl-shell-lua-reload-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path: PathBuf = dir.join("p.lua");
    std::fs::write(&path, "return {").unwrap();
    std::fs::write(dir.join("helper.lua"), "return { v = 'mod' }").unwrap();
    let spec = InstanceSpec {
        source: Source::File(path.clone()),
        ..code("a", "")
    };
    // Its folder on the search path, for `require`.
    rt.set_dirs(vec![dir.clone()]);
    rt.configure(vec![spec.clone()]);
    failed(&recv, "a");
    std::fs::write(
        &path,
        "local h = require('helper')
         return { label = function() return h.v end }",
    )
    .unwrap();
    rt.reload(&path);
    loaded(&recv, "a");
    assert_eq!(label(&rt, &recv, "a"), Ok(Some("mod".into())));
    // Configuring the same spec again changes nothing; gone, it stops.
    rt.configure(vec![spec]);
    rt.configure(vec![]);
    assert!(rt.instances().is_empty());
    assert!(rt.request("a", RequestKind::Label, WAIT).is_none());
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn plugin_tables_only_keep_launcher_states() {
    let (rt, recv) = runtime();
    let spec = |id: &str, code_: &str| InstanceSpec {
        role: Role::Plugin,
        ..code(id, code_)
    };
    let w = spec(
        "w",
        "return { setup = function() error('not set up') end, label = function() return 'w' end }",
    );
    rt.configure(vec![w.clone()]);
    assert!(loaded(&recv, "w").widget.is_some());
    let l = spec(
        "l",
        "return { actions = { { id = 'x', run = function() end } }, setup = function() end }",
    );
    rt.configure(vec![w, l]);
    assert!(loaded(&recv, "l").launcher());
    assert!(label(&rt, &recv, "w").unwrap_err().contains("not running"));
}

/// The image-shrink and follow-logs examples, through the runtime: what
/// applies is found in Rust, choices come back with their own fields,
/// and `run` gets the subject and the choice.
#[test]
fn launcher_actions_choose_and_run() {
    use wl_shell_lua::{Choice, Registry, Subject};
    let (rt, recv) = runtime();
    let source = "
        return {
          actions = {
            { id = 'shrink', name = 'Shrink image', icon = 'image-x-generic',
              when = { kind = 'file', mime = 'image/*' },
              choices = function(s)
                return { { id = '50', name = '50%', factor = 0.5 }, { id = '25', name = '25%' },
                         { id = '50', name = 'again' } }
              end,
              run = function(s, choice)
                shell.clipboard(s.name .. ' ' .. choice.id .. ' ' .. tostring(choice.factor))
              end },
            { id = 'logs', name = 'Follow logs', icon = 'utilities-terminal',
              when = { kind = 'app', running = true },
              run = function(s, choice) shell.clipboard('logs ' .. s.id .. ' ' .. tostring(choice)) end },
            { id = 'stuck', when = { kind = 'file' },
              choices = function(s) while true do end end,
              run = function() end },
          },
        }";
    let spec = InstanceSpec {
        role: Role::Plugin,
        ..code("plugin:demo", source)
    };
    rt.configure(vec![spec]);
    let mut registry = Registry::default();
    registry.insert("plugin:demo", loaded(&recv, "plugin:demo"));
    let image = Subject::File {
        path: "/tmp/cat.png".into(),
        name: "cat.png".into(),
        dir: false,
        mime: vec!["image/png".into(), "application/octet-stream".into()],
    };
    let app = |running| Subject::App {
        id: "foot".into(),
        name: "Foot".into(),
        running,
        pinned: true,
        windows: Vec::new(),
    };
    let ids = |s: &Subject| {
        (registry.actions_for(s, |_| true).into_iter())
            .map(|(_, a)| a.id.clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(ids(&image), ["shrink", "stuck"]);
    assert_eq!(ids(&app(true)), ["logs"]);
    assert!(ids(&app(false)).is_empty());

    let ask = |kind| {
        let ticket = rt.request("plugin:demo", kind, WAIT).unwrap();
        next(&recv, |e| match e {
            Event::Answer(a) if a.id == ticket.id => Some(a.result),
            _ => None,
        })
    };
    let Ok(Reply::Choices(choices)) = ask(RequestKind::Choices {
        action: "shrink".into(),
        subject: image.clone(),
    }) else {
        panic!("no choices");
    };
    // A repeated id is dropped.
    let names: Vec<&str> = choices.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(names, ["50%", "25%"]);
    let choice: Choice = choices[0].clone();
    let clipboard = |recv: &Receiver<Event>| {
        next(recv, |e| match e {
            Event::Clipboard { text, .. } => Some(text),
            _ => None,
        })
    };
    let run = RequestKind::Run {
        action: "shrink".into(),
        subject: image.clone(),
        choice: Some(choice),
    };
    rt.request("plugin:demo", run, WAIT).unwrap();
    assert_eq!(clipboard(&recv), "cat.png 50 0.5");
    let run = RequestKind::Run {
        action: "logs".into(),
        subject: app(true),
        choice: None,
    };
    rt.request("plugin:demo", run, WAIT).unwrap();
    assert_eq!(clipboard(&recv), "logs foot nil");
    // An unknown action is an error, not a crash.
    let e = ask(RequestKind::Choices {
        action: "nope".into(),
        subject: image.clone(),
    });
    assert!(e.unwrap_err().contains("no action"));
    // `choices` that never answers within the host's deadline: the
    // answer is late (dropped by `Pending`), and the state restarts.
    let mut pending = Pending::default();
    let ticket = rt
        .request(
            "plugin:demo",
            RequestKind::Choices {
                action: "stuck".into(),
                subject: image,
            },
            Duration::from_millis(500),
        )
        .unwrap();
    pending.insert("plugin:demo", ticket.clone());
    let answer = next(&recv, |e| match e {
        Event::Answer(a) if a.id == ticket.id => Some(a),
        _ => None,
    });
    assert!(answer.result.unwrap_err().contains("budget"));
    loaded(&recv, "plugin:demo");
}

/// The SSH and calculator examples, through the runtime: `items()` is a
/// list, `search` emits (at once, and later from a timer) with its
/// query's generation, `run` gets the item back, and `invalidate()`
/// says the items changed.
#[test]
fn launcher_sources_list_search_and_run() {
    use wl_shell_lua::{Item, ItemKind};
    let (rt, recv) = runtime();
    let source = r#"
        local config = 'Host alpha\n  User me\nHost beta *.example.com\nHost gamma\n'
        return {
          sources = {
            { id = 'ssh', name = 'SSH', trigger = '>', icon = 'network-server',
              items = function()
                local out = {}
                for host in ('\n' .. config):gmatch('\nHost%s+([^%s*]+)') do
                  out[#out + 1] = { id = host, title = host, icon = 'network-server' }
                end
                return out
              end,
              run = function(item) shell.clipboard('ssh ' .. item.id) end },
            { id = 'calc', name = 'Calculator', trigger = '=',
              search = function(query, emit)
                if query == 'later' then
                  shell.timer(10, function() emit{ { id = 'late', title = 'late' } } end)
                  return
                end
                local f = load('return ' .. query, 'calc', 't', { math = math })
                local ok, v = pcall(f or error)
                if ok and v then emit{ { id = 'result', title = tostring(v), subtitle = query } } end
              end,
              run = function(item) shell.clipboard(item.title) end },
            { id = 'files', trigger = "'", items = function()
                return { { kind = 'file', title = 'notes', path = '/tmp/notes.md' } }
              end },
          },
          actions = { { id = 'refresh', run = function()
            config = config .. 'Host delta\n'
            shell.invalidate()
          end } },
        }"#;
    let spec = InstanceSpec {
        role: Role::Plugin,
        ..code("plugin:demo", source)
    };
    rt.configure(vec![spec]);
    let caps = loaded(&recv, "plugin:demo");
    let triggers: Vec<char> = caps.sources.iter().map(|s| s.trigger).collect();
    assert_eq!(triggers, ['>', '=', '\'']);
    assert!(caps.sources[1].search && !caps.sources[0].search);
    let ask = |kind| {
        let ticket = rt.request("plugin:demo", kind, WAIT).unwrap();
        next(&recv, |e| match e {
            Event::Answer(a) if a.id == ticket.id => Some(a.result),
            _ => None,
        })
    };
    let items = |source: &str| match ask(RequestKind::Items {
        source: source.into(),
    }) {
        Ok(Reply::Items(items)) => items,
        r => panic!("no items: {r:?}"),
    };
    let hosts: Vec<String> = items("ssh").into_iter().map(|i| i.id).collect();
    assert_eq!(hosts, ["alpha", "beta", "gamma"]);
    let files = items("files");
    assert_eq!(
        files[0].kind,
        ItemKind::File {
            path: "/tmp/notes.md".into()
        }
    );
    let clipboard = |recv: &Receiver<Event>| {
        next(recv, |e| match e {
            Event::Clipboard { text, .. } => Some(text),
            _ => None,
        })
    };
    let open = |source: &str, item: Item| {
        let kind = RequestKind::Open {
            source: source.into(),
            item,
        };
        rt.request("plugin:demo", kind, WAIT).unwrap();
    };
    open("ssh", items("ssh").remove(1));
    assert_eq!(clipboard(&recv), "ssh beta");

    // A search emits with its generation.
    let emitted = |recv: &Receiver<Event>| {
        next(recv, |e| match e {
            Event::Emit {
                source,
                generation,
                items,
                ..
            } => Some((source, generation, items)),
            _ => None,
        })
    };
    let search = |query: &str, generation| {
        let kind = RequestKind::Search {
            source: "calc".into(),
            query: query.into(),
            generation,
        };
        rt.request("plugin:demo", kind, WAIT).unwrap();
    };
    search("2 * 21", 1);
    let (source, generation, results) = emitted(&recv);
    assert_eq!((source.as_str(), generation), ("calc", 1));
    assert_eq!(results[0].title, "42");
    assert_eq!(results[0].subtitle.as_deref(), Some("2 * 21"));
    open("calc", results[0].clone());
    assert_eq!(clipboard(&recv), "42");
    // Later, from a timer, still with its own generation.
    search("later", 2);
    search("1 + 1", 3);
    let mut got = [emitted(&recv), emitted(&recv)];
    got.sort_by_key(|(_, g, _)| *g);
    assert_eq!((got[0].1, got[0].2[0].title.as_str()), (2, "late"));
    assert_eq!((got[1].1, got[1].2[0].title.as_str()), (3, "2"));
    // An unknown source is an error, not a crash.
    let e = ask(RequestKind::Items {
        source: "nope".into(),
    });
    assert!(e.unwrap_err().contains("no source"));

    // `invalidate()`: the items are asked for again, and have changed.
    let kind = RequestKind::Run {
        action: "refresh".into(),
        subject: files[0].subject("files"),
        choice: None,
    };
    rt.request("plugin:demo", kind, WAIT).unwrap();
    next(&recv, |e| match e {
        Event::Invalidate(i) if i == "plugin:demo" => Some(()),
        _ => None,
    });
    assert_eq!(items("ssh").len(), 4);
}

/// Send `message` to `id`; the request's id (the ask's).
fn send(rt: &Runtime, id: &str, message: wl_shell_lua::Message) -> wl_shell_lua::RequestId {
    rt.request(id, RequestKind::Message(message), WAIT)
        .unwrap()
        .id
}

/// The reply to the ask `ask`.
fn reply_to(
    recv: &Receiver<Event>,
    ask: wl_shell_lua::RequestId,
) -> Option<wl_shell_lua::MessageReply> {
    next(recv, |e| match e {
        Event::Reply { ask: a, reply, .. } if a == ask => Some(reply),
        _ => None,
    })
}

fn ask(topic: &str, payload: serde_json::Value) -> wl_shell_lua::Message {
    wl_shell_lua::Message {
        ask: true,
        ..wl_shell_lua::Message::new(topic, payload, "socket")
    }
}

/// `on_message` and its `reply`: at once (with an exit code and stderr),
/// later, cancelled, twice (an error), never (then the asker goes away:
/// `on_cancel`, or the state goes: no answer), and from a hook that fails.
#[test]
fn messages_and_replies() {
    use wl_shell_lua::{Message, MessageReply};
    let (rt, recv) = runtime();
    let source = "
        local seen, kept = 'none', nil
        return {
          topics = { 'ask', 'tell' },
          label = function() return seen end,
          on_message = function(msg, reply)
            if msg.topic == 'tell' then
              seen = msg.payload .. ':' .. msg.meta.who .. ':' .. msg.from .. ':' .. tostring(reply)
              return
            end
            local mode = msg.payload.mode
            if mode == 'now' then
              reply({ n = msg.payload.n + 1 }, { exit = 2, stderr = 'careful' })
            elseif mode == 'later' then
              shell.timer(10, function() reply('late') end)
            elseif mode == 'cancel' then
              reply.cancel()
            elseif mode == 'twice' then
              reply('first')
              local ok, err = pcall(reply, 'second')
              seen = tostring(ok) .. ':' .. tostring(err):match('answered already')
            elseif mode == 'keep' then
              kept = reply
            elseif mode == 'boom' then
              error('boom')
            end
          end,
          on_cancel = function(id) seen = 'cancelled:' .. tostring(id == kept.id) end,
        }";
    let mut spec = InstanceSpec {
        role: Role::Plugin,
        ..code("p", source)
    };
    rt.configure(vec![spec.clone()]);
    let caps = loaded(&recv, "p");
    assert_eq!(caps.topics, ["ask", "tell"]);

    // An emit: the payload as it came, the meta, the sender; no reply.
    let mut tell = Message::new("tell", "hi".into(), "socket");
    tell.meta.insert("who".into(), "claude".into());
    send(&rt, "p", tell);
    assert_eq!(
        label(&rt, &recv, "p"),
        Ok(Some("hi:claude:socket:nil".into()))
    );

    let id = send(
        &rt,
        "p",
        ask("ask", serde_json::json!({ "mode": "now", "n": 41 })),
    );
    let reply = reply_to(&recv, id).expect("a reply");
    assert_eq!(
        reply,
        MessageReply {
            out: serde_json::json!({ "n": 42 }),
            exit: 2,
            stderr: Some("careful".into()),
        }
    );
    assert_eq!(reply.stdout(), "{\"n\":42}\n");
    let id = send(&rt, "p", ask("ask", serde_json::json!({ "mode": "later" })));
    assert_eq!(reply_to(&recv, id).unwrap().out, "late");
    let id = send(
        &rt,
        "p",
        ask("ask", serde_json::json!({ "mode": "cancel" })),
    );
    assert_eq!(reply_to(&recv, id), None);
    let id = send(&rt, "p", ask("ask", serde_json::json!({ "mode": "twice" })));
    assert_eq!(reply_to(&recv, id).unwrap().out, "first");
    assert_eq!(
        label(&rt, &recv, "p"),
        Ok(Some("false:answered already".into()))
    );
    let id = send(&rt, "p", ask("ask", serde_json::json!({ "mode": "boom" })));
    assert_eq!(reply_to(&recv, id), None);

    // Kept, then its asker goes away.
    let id = send(&rt, "p", ask("ask", serde_json::json!({ "mode": "keep" })));
    rt.request("p", RequestKind::Cancel(id), WAIT).unwrap();
    assert_eq!(label(&rt, &recv, "p"), Ok(Some("cancelled:true".into())));
    // Kept, then the state restarts: no answer.
    let id = send(&rt, "p", ask("ask", serde_json::json!({ "mode": "keep" })));
    label(&rt, &recv, "p").unwrap();
    spec.options = serde_json::json!({ "changed": true });
    rt.configure(vec![spec]);
    assert_eq!(reply_to(&recv, id), None);
    loaded(&recv, "p");

    // No `on_message`, or not running: no answer either.
    rt.configure(vec![code(
        "q",
        "return { label = function() return 'q' end }",
    )]);
    loaded(&recv, "q");
    let id = send(&rt, "q", ask("ask", serde_json::Value::Null));
    assert_eq!(reply_to(&recv, id), None);
    rt.configure(vec![code("r", "return {")]);
    failed(&recv, "r");
    let id = send(&rt, "r", ask("ask", serde_json::Value::Null));
    assert_eq!(reply_to(&recv, id), None);
}

/// `shell.emit` and `shell.ask`: the host hears the message (with the
/// sender's name, and an id for an ask) and answers the ask with
/// `Replied`; a message sent while handling one counts a hop more, and
/// a loop stops.
#[test]
fn plugins_send_messages() {
    use wl_shell_lua::{MAX_HOPS, Message, MessageReply};
    let (rt, recv) = runtime();
    let source = "
        local got = 'none'
        return {
          topics = { 'echo' },
          label = function() return got end,
          on_click = function()
            shell.emit('news', { n = 1 })
            shell.ask('question', 'why?', function(out, err)
              got = tostring(out and out.answer) .. ':' .. tostring(err)
            end)
            assert(not pcall(shell.emit, 'bad topic'))
          end,
          on_message = function(msg)
            local ok, err = pcall(shell.emit, 'echo', msg.payload)
            if not ok then got = 'stopped' end
          end,
        }";
    rt.configure(vec![code("a", source)]);
    loaded(&recv, "a");
    rt.request("a", RequestKind::Click("left".into()), WAIT)
        .unwrap();
    let message = |recv: &Receiver<Event>| {
        next(recv, |e| match e {
            Event::Message {
                instance,
                message,
                ask,
            } => Some((instance, message, ask)),
            _ => None,
        })
    };
    let (instance, news, ask) = message(&recv);
    assert_eq!(instance, "a");
    assert_eq!(
        (
            news.topic.as_str(),
            news.from.as_str(),
            news.ask,
            news.hops,
            ask
        ),
        ("news", "a", false, 0, None)
    );
    assert_eq!(news.payload, serde_json::json!({ "n": 1 }));
    let (_, question, ask) = message(&recv);
    assert_eq!(
        (question.payload.as_str(), question.ask),
        (Some("why?"), true)
    );
    let ask = ask.expect("an ask's id");
    let reply = MessageReply {
        out: serde_json::json!({ "answer": 42 }),
        ..MessageReply::default()
    };
    rt.request(
        "a",
        RequestKind::Replied {
            ask,
            reply: Ok(reply),
        },
        WAIT,
    )
    .unwrap();
    assert_eq!(label(&rt, &recv, "a"), Ok(Some("42:nil".into())));
    // Answered once: a second reply finds nothing.
    let none = Err("nobody".to_string());
    rt.request("a", RequestKind::Replied { ask, reply: none }, WAIT)
        .unwrap();
    assert_eq!(label(&rt, &recv, "a"), Ok(Some("42:nil".into())));

    // Each echo is a hop more, until it stops.
    let mut echo = Message::new("echo", "x".into(), "socket");
    send(&rt, "a", echo.clone());
    let (_, out, _) = message(&recv);
    assert_eq!(out.hops, 1);
    echo.hops = MAX_HOPS - 1;
    send(&rt, "a", echo.clone());
    assert_eq!(message(&recv).1.hops, MAX_HOPS);
    echo.hops = MAX_HOPS;
    send(&rt, "a", echo);
    assert_eq!(label(&rt, &recv, "a"), Ok(Some("stopped".into())));
}

/// `shell.screenshot`: the host hears what to take and where it goes
/// (checked first), and answers the callback as it answers an ask: with
/// the shot, or why there is none. A host without it leaves it out.
#[test]
fn plugins_ask_for_screenshots() {
    use wl_shell_lua::{MessageReply, SHOT_CANCELLED, Screenshot, ShotMode, shot_json};
    let (rt, recv) = runtime();
    let source = "
        local got = 'none'
        return {
          label = function() return got end,
          on_click = function(button)
            if button == 'middle' then
              assert(not pcall(shell.screenshot, { mode = 'window', path = '/tmp/x.png' }, print))
              assert(not pcall(shell.screenshot, { path = 'x.png' }, print))
              assert(not pcall(shell.screenshot, {}, print))
              shell.screenshot({ mode = 'screen', output = 'DP-1', path = '/tmp/b.png', copy = true },
                function(shot, why) got = tostring(why) end)
              return
            end
            shell.screenshot({ path = '/tmp/a.png' }, function(shot, why)
              got = shot and (shot.path .. ' ' .. shot.width .. 'x' .. shot.height .. ' ' .. shot.output)
                or tostring(why)
            end)
          end,
        }";
    rt.configure(vec![code("a", source)]);
    loaded(&recv, "a");
    let shot = |recv: &Receiver<Event>| {
        next(recv, |e| match e {
            Event::Screenshot {
                instance,
                ask,
                request,
            } => Some((instance, ask, request)),
            _ => None,
        })
    };
    rt.request("a", RequestKind::Click("left".into()), WAIT)
        .unwrap();
    let (instance, ask, request) = shot(&recv);
    assert_eq!(instance, "a");
    assert_eq!(
        request,
        Screenshot {
            mode: ShotMode::Area,
            output: None,
            path: "/tmp/a.png".into(),
            copy: false,
        }
    );
    let reply = MessageReply {
        out: shot_json(std::path::Path::new("/tmp/a.png"), 40, 30, "DP-1"),
        ..MessageReply::default()
    };
    let kind = RequestKind::Replied {
        ask,
        reply: Ok(reply),
    };
    rt.request("a", kind, WAIT).unwrap();
    assert_eq!(
        label(&rt, &recv, "a"),
        Ok(Some("/tmp/a.png 40x30 DP-1".into()))
    );

    // Bad requests raise; a good one the user cancels.
    rt.request("a", RequestKind::Click("middle".into()), WAIT)
        .unwrap();
    let (_, ask, request) = shot(&recv);
    assert_eq!(
        (request.mode, request.output.as_deref(), request.copy),
        (ShotMode::Screen, Some("DP-1"), true)
    );
    let kind = RequestKind::Replied {
        ask,
        reply: Err(SHOT_CANCELLED.into()),
    };
    rt.request("a", kind, WAIT).unwrap();
    assert_eq!(label(&rt, &recv, "a"), Ok(Some("cancelled".into())));

    // The wallpaper has none.
    let (send, recv) = channel();
    let send = Mutex::new(send);
    let settings = Settings {
        threads: 1,
        host: "wallpaper",
        without: &["screenshot"],
        ..Settings::default()
    };
    let rt = Runtime::new(settings, move |e| {
        let _ = send.lock().unwrap().send(e);
    })
    .unwrap();
    rt.configure(vec![code(
        "w",
        "return { label = function() return type(shell.screenshot) end }",
    )]);
    loaded(&recv, "w");
    assert_eq!(label(&rt, &recv, "w"), Ok(Some("nil".into())));
}

/// A shared placement of a plugin that takes messages uses its plugin
/// table's state: its requests are answered in its name by that state,
/// and that state's redraws are its too. Of a plugin that doesn't, it
/// runs its own.
#[test]
fn shared_placements() {
    let (rt, recv) = runtime();
    let svc = "
        local n = 0
        return {
          topics = { 'bump' },
          setup = function(o) n = o.start or 0 end,
          label = function() return tostring(n) end,
          on_message = function() n = n + 1; shell.redraw() end,
        }";
    let plain = "local n = 0
        return { setup = function() n = n + 1 end, label = function() return 'own ' .. n end }";
    let plugin = |id: &str, plugin: &str, code_: &str| InstanceSpec {
        role: Role::Plugin,
        plugin: plugin.into(),
        options: serde_json::json!({ "start": 10 }),
        ..code(id, code_)
    };
    let widget = |id: &str, plugin: &str, code_: &str| InstanceSpec {
        shared: true,
        plugin: plugin.into(),
        ..code(id, code_)
    };
    rt.configure(vec![
        widget("widget:svc", "svc", svc),
        plugin("plugin:svc", "svc", svc),
        widget("widget:plain", "plain", plain),
        plugin("plugin:plain", "plain", plain),
    ]);
    let mut waiting = vec!["widget:svc", "plugin:svc", "widget:plain", "plugin:plain"];
    while !waiting.is_empty() {
        let id = next(&recv, |e| match e {
            Event::Loaded { instance, .. } => Some(instance),
            Event::Failed { instance, error } => panic!("{instance}: {error}"),
            _ => None,
        });
        waiting.retain(|w| *w != id);
    }
    // The plugin table's state, with its options.
    assert_eq!(label(&rt, &recv, "widget:svc"), Ok(Some("10".into())));
    send(
        &rt,
        "plugin:svc",
        wl_shell_lua::Message::new("bump", serde_json::Value::Null, "socket"),
    );
    let mut redrawn = vec!["widget:svc", "plugin:svc"];
    while !redrawn.is_empty() {
        let id = next(&recv, |e| match e {
            Event::Redraw(i) => Some(i),
            _ => None,
        });
        redrawn.retain(|w| *w != id);
    }
    assert_eq!(label(&rt, &recv, "widget:svc"), Ok(Some("11".into())));
    // Its own, set up once; the plugin table's isn't kept.
    assert_eq!(label(&rt, &recv, "widget:plain"), Ok(Some("own 1".into())));
    assert!(
        label(&rt, &recv, "plugin:plain")
            .unwrap_err()
            .contains("not running")
    );

    // Without the plugin table, it runs its own state.
    rt.configure(vec![widget("widget:svc", "svc", svc)]);
    loaded(&recv, "widget:svc");
    assert_eq!(label(&rt, &recv, "widget:svc"), Ok(Some("0".into())));
}
