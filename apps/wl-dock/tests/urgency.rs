//! The urgency plugin: urgent windows, as a stream or messages tell them,
//! light their apps' items. The stream is a recorded one, as `command`.

use std::path::PathBuf;
use std::sync::{Arc, Mutex, mpsc::Receiver, mpsc::channel};
use std::time::{Duration, Instant};

use wl_shell_lua::{Event, InstanceSpec, Message, RequestKind, Role, Runtime, Settings, Source};

const URGENCY: &str = include_str!("../plugins/urgency.lua");
const WAIT: Duration = Duration::from_secs(10);

/// What the plugin did to an attention: its key, and the apps it lights
/// (None: cleared).
type Change = (String, Option<Vec<String>>);

/// A shell command printing `lines`, then staying (so it doesn't
/// restart).
fn printing(lines: &[&str]) -> String {
    let quoted: Vec<String> = (lines.iter())
        .map(|l| format!("'{}'", l.replace('\'', r"'\''")))
        .collect();
    format!("printf '%s\\n' {}; exec sleep 30", quoted.join(" "))
}

/// Run the plugin with `options`.
fn start(options: serde_json::Value) -> (Runtime, Receiver<Event>) {
    let (send, recv) = channel();
    let send = Mutex::new(send);
    let rt = Runtime::new(Settings::default(), move |e| {
        let _ = send.lock().unwrap().send(e);
    })
    .unwrap();
    rt.configure(vec![InstanceSpec {
        id: "plugin:urgency".into(),
        plugin: "urgency".into(),
        source: Source::Code {
            name: "urgency".into(),
            code: Arc::from(URGENCY),
        },
        role: Role::Plugin,
        app: None,
        options,
        budget: 1_000_000,
        shared: false,
    }]);
    (rt, recv)
}

/// The next `n` attention changes.
fn changes(recv: &Receiver<Event>, n: usize) -> Vec<Change> {
    let end = Instant::now() + WAIT;
    let mut out = Vec::new();
    while out.len() < n {
        let left = end.saturating_duration_since(Instant::now());
        match recv.recv_timeout(left) {
            Ok(Event::Attention { key, attention, .. }) => {
                out.push((key, attention.map(|a| a.apps)));
            }
            Ok(Event::Failed { error, .. }) => panic!("{error}"),
            Ok(_) => {}
            Err(_) => panic!("only {out:?}"),
        }
    }
    out
}

/// No more attention changes come.
fn quiet(recv: &Receiver<Event>) {
    let end = Instant::now() + Duration::from_millis(300);
    while let Ok(e) = recv.recv_timeout(end.saturating_duration_since(Instant::now())) {
        assert!(!matches!(e, Event::Attention { .. }), "{e:?}");
    }
}

fn set(key: &str, apps: &[&str]) -> Change {
    (
        key.into(),
        Some(apps.iter().map(|s| s.to_string()).collect()),
    )
}

fn cleared(key: &str) -> Change {
    (key.into(), None)
}

/// A fresh folder for this test.
fn folder(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("wl-dock-urgency-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn lines_from_a_command() {
    let lines = [
        "urgent 7 foot",
        // Another of its windows: it pulses again.
        "urgent 8 foot",
        "clear 7",
        "clear 8",
        // No app: the whole dock.
        "urgent 9",
        "focus 9",
        "urgent 10 kitty",
        "urgent 11 slack",
        "reset",
        "nonsense here",
    ];
    let (_rt, recv) = start(serde_json::json!({
        "command": printing(&lines),
        "ignore": ["slack"],
    }));
    assert_eq!(
        changes(&recv, 7),
        [
            set("urgent:foot", &["foot"]),
            set("urgent:foot", &["foot"]),
            cleared("urgent:foot"),
            set("urgent", &[]),
            cleared("urgent"),
            set("urgent:kitty", &["kitty"]),
            cleared("urgent:kitty"),
        ]
    );
    quiet(&recv);
}

#[test]
fn an_adapter_file() {
    let dir = folder("adapter");
    let path = dir.join("test.lua");
    // `<id> <app> <urgent> <focused>` per window, `;` between them: a
    // snapshot of every window, as some compositors send.
    let adapter = r#"
        return {
          command = 'never run: the command option wins',
          line = function(line, s)
            local all = {}
            for id, app, urgent, focused in line:gmatch('(%d+) (%S+) (%a+) (%a+)') do
              all[#all + 1] = { id = tonumber(id), app = app,
                                urgent = urgent == 'yes', focused = focused == 'yes' }
            end
            s:all(all)
          end,
        }
    "#;
    std::fs::write(&path, adapter).unwrap();
    let lines = [
        // foot asks; kitty asks too but has the focus.
        "1 foot yes no; 2 kitty yes yes",
        // The same again (a title changed): nothing new.
        "1 foot yes no; 2 kitty yes yes",
        // foot is focused, kitty no longer is.
        "1 foot no yes; 2 kitty yes no",
    ];
    let (_rt, recv) = start(serde_json::json!({
        "adapter": path.to_str().unwrap(),
        "command": printing(&lines),
    }));
    assert_eq!(
        changes(&recv, 3),
        [
            set("urgent:foot", &["foot"]),
            cleared("urgent:foot"),
            set("urgent:kitty", &["kitty"]),
        ]
    );
    quiet(&recv);

    // Saved: the stream starts over with it.
    let renamed = adapter.replace("app = app", "app = app .. '-2'");
    std::fs::write(&path, renamed).unwrap();
    assert_eq!(
        changes(&recv, 3),
        [
            cleared("urgent:kitty"),
            set("urgent:foot-2", &["foot-2"]),
            cleared("urgent:foot-2"),
        ]
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn lines_as_messages() {
    // No stream: only messages tell.
    let (rt, recv) = start(serde_json::json!({}));
    let emit = |text: &str| {
        let m = Message::new("urgency", text.into(), "socket");
        rt.request("plugin:urgency", RequestKind::Message(m), WAIT)
            .unwrap();
    };
    emit("urgent 3 foot\nurgent 4 kitty\n");
    let mut got = changes(&recv, 2);
    got.sort();
    assert_eq!(
        got,
        [
            set("urgent:foot", &["foot"]),
            set("urgent:kitty", &["kitty"])
        ]
    );
    emit("clear 3");
    assert_eq!(changes(&recv, 1), [cleared("urgent:foot")]);
    quiet(&recv);
}

#[test]
fn the_lights_go_with_the_stream() {
    // A stream that exits: its lights go until it is back, and then it
    // tells them again.
    let (_rt, recv) = start(serde_json::json!({
        "command": "echo 'urgent 1 foot'; sleep 0.2",
    }));
    assert_eq!(
        changes(&recv, 3),
        [
            set("urgent:foot", &["foot"]),
            cleared("urgent:foot"),
            set("urgent:foot", &["foot"]),
        ]
    );
}
