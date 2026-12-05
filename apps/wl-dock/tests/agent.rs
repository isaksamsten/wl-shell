//! The bundled agent plugin: a permission ask opens a prompt with a
//! preview, and its buttons answer in the agent's hook format (or not at
//! all: Terminal, an unknown agent, a client that went away); decisions
//! go into the history, and notifications go to the notifications
//! plugin, or light the dock without it.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::json;
use wl_shell_lua::channel::PopupEvent;
use wl_shell_lua::ui::{Kind, Node};
use wl_shell_lua::{
    AreaKind, Event, InstanceSpec, Message, MessageReply, Reply, RequestId, RequestKind, Role,
    Runtime, Settings, Source, View,
};

const AGENT: &str = include_str!("../plugins/agent.lua");
const ID: &str = "plugin:agent";
const WAIT: Duration = Duration::from_secs(10);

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
    /// Events seen while waiting for others.
    seen: RefCell<VecDeque<Event>>,
}

impl Plugin {
    fn start(options: serde_json::Value) -> Plugin {
        let (send, recv) = channel();
        let send = Mutex::new(send);
        let rt = Runtime::new(Settings::default(), move |e| {
            let _ = send.lock().unwrap().send(e);
        })
        .unwrap();
        rt.configure(vec![InstanceSpec {
            id: ID.into(),
            plugin: "agent".into(),
            source: Source::Code {
                name: "agent".into(),
                code: Arc::from(AGENT),
            },
            role: Role::Plugin,
            app: None,
            options,
            budget: 1_000_000,
            shared: false,
        }]);
        let p = Plugin {
            rt,
            recv,
            seen: RefCell::default(),
        };
        p.take("loaded", |e| {
            matches!(e, Event::Loaded { .. }).then_some(())
        });
        p
    }

    /// The first event `f` takes, seen already or still to come.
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

    /// That no event `f` takes comes for a while.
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

    fn request(&self, kind: RequestKind) -> RequestId {
        self.rt.request(ID, kind, WAIT).unwrap().id
    }

    fn tree(&self, view: View) -> Arc<Node> {
        let id = self.request(RequestKind::Tree(view));
        self.take("tree", |e| match e {
            Event::Answer(a) if a.id == id => match &a.result {
                Ok(Reply::Popup(Some(tree))) => Some(tree.clone()),
                r => panic!("{r:?}"),
            },
            _ => None,
        })
    }

    fn click(&self, area: &str, key: &str) {
        self.request(RequestKind::ViewInteraction {
            view: View::Area(area.into()),
            key: key.into(),
            event: PopupEvent::Click,
        });
    }

    /// Ask `agent.permission` as `agent` would, with `payload`.
    fn ask(&self, agent: Option<&str>, payload: serde_json::Value) -> RequestId {
        let mut m = Message::new("agent.permission", payload, "socket");
        m.ask = true;
        if let Some(agent) = agent {
            m.meta.insert("agent".into(), agent.into());
        }
        self.request(RequestKind::Message(m))
    }

    fn emit(&self, topic: &str, payload: serde_json::Value, agent: &str) {
        let mut m = Message::new(topic, payload, "socket");
        m.meta.insert("agent".into(), agent.into());
        self.request(RequestKind::Message(m));
    }

    /// The area `key` opened: its kind.
    fn opened(&self, key: &str) -> AreaKind {
        self.take("an area", |e| match e {
            Event::Area {
                key: k,
                area: Some(a),
                ..
            } if k == key => Some(a.kind),
            _ => None,
        })
    }

    fn closed(&self, key: &str) {
        self.take("the area closing", |e| match e {
            Event::Area {
                key: k, area: None, ..
            } => (k == key).then_some(()),
            _ => None,
        })
    }

    /// The reply to the ask `id`.
    fn reply(&self, id: RequestId) -> Option<MessageReply> {
        self.take("a reply", |e| match e {
            Event::Reply { ask, reply, .. } if *ask == id => Some(reply.clone()),
            _ => None,
        })
    }

    /// The next message the plugin sends on `topic`: its payload, and
    /// its ask's id.
    fn sent(&self, topic: &str) -> (serde_json::Value, Option<u64>) {
        self.take(topic, |e| match e {
            Event::Message { message, ask, .. } if message.topic == topic => {
                Some((message.payload.clone(), *ask))
            }
            _ => None,
        })
    }
}

fn decision(allow: bool, why: Option<&str>) -> serde_json::Value {
    let decision = match allow {
        true => json!({ "behavior": "allow" }),
        false => json!({ "behavior": "deny", "message": why.unwrap() }),
    };
    json!({ "hookSpecificOutput": { "hookEventName": "PermissionRequest", "decision": decision } })
}

#[test]
fn prompts_answer_in_the_hook_format() {
    let home = std::env::var("HOME").unwrap_or_default();
    let p = Plugin::start(json!({ "terminal": "foot", "preview_lines": 3 }));

    // A command: allowed.
    let ask = p.ask(
        Some("claude"),
        json!({
            "hook_event_name": "PermissionRequest",
            "cwd": format!("{home}/src/x"),
            "tool_name": "Bash",
            "tool_input": { "command": "ls -la\npwd", "description": "List files" },
        }),
    );
    assert_eq!(p.opened("perm-1"), AreaKind::Prompt);
    let shown = texts(&p.tree(View::Area("perm-1".into())));
    for want in [
        "Claude Code wants to run a command",
        "~/src/x",
        "List files",
        "ls -la",
        "pwd",
        "Deny",
        "Allow",
        "Terminal",
    ] {
        assert!(shown.iter().any(|t| t == want), "{want}: {shown:?}");
    }
    p.click("perm-1", "allow");
    let reply = p.reply(ask).expect("an answer");
    assert_eq!(reply.out, decision(true, None));
    assert_eq!(reply.stdout(), format!("{}\n", decision(true, None)));
    p.closed("perm-1");
    // The decision goes into the history, quietly.
    let (log, _) = p.sent("notifications.post");
    assert_eq!(log["summary"], "Allowed Bash in ~/src/x");
    assert_eq!(log["body"], "ls -la");
    assert_eq!(log["quiet"], true);

    // An edit: a diff, cut at preview_lines; denied.
    let ask = p.ask(
        Some("claude"),
        json!({
            "cwd": "/tmp",
            "tool_name": "Edit",
            "tool_input": {
                "file_path": format!("{home}/a.rs"),
                "old_string": "a\nb\nc\nd\ne",
                "new_string": "a\nb\nX\nY\nZ\nd\ne",
            },
        }),
    );
    p.opened("perm-2");
    let shown = texts(&p.tree(View::Area("perm-2".into())));
    for want in [
        "Claude Code wants to edit a.rs",
        "~/a.rs",
        "  a",
        "  b",
        "- c",
        "+5 more lines",
    ] {
        assert!(shown.iter().any(|t| t == want), "{want}: {shown:?}");
    }
    assert!(!shown.iter().any(|t| t == "+ Z"), "{shown:?}");
    p.click("perm-2", "deny");
    let why = "The user denied this Edit call from the dock.";
    assert_eq!(p.reply(ask).unwrap().out, decision(false, Some(why)));
    p.closed("perm-2");
    assert_eq!(
        p.sent("notifications.post").0["summary"],
        "Denied Edit in /tmp"
    );

    // Codex's patch; Terminal answers nothing and raises the terminal.
    let ask = p.ask(
        Some("codex"),
        json!({
            "cwd": format!("{home}/src/proj"),
            "tool_name": "apply_patch",
            "tool_input": { "command": "*** Begin Patch\n+new\n-old" },
        }),
    );
    p.opened("perm-3");
    let shown = texts(&p.tree(View::Area("perm-3".into())));
    for want in [
        "Codex wants to apply a patch",
        "*** Begin Patch",
        "+new",
        "-old",
    ] {
        assert!(shown.iter().any(|t| t == want), "{want}: {shown:?}");
    }
    p.click("perm-3", "terminal");
    assert_eq!(p.reply(ask), None);
    p.closed("perm-3");
    let raised = p.take("a raise", |e| match e {
        Event::Raise { app, title, .. } => Some((app.clone(), title.clone())),
        _ => None,
    });
    assert_eq!(raised, ("foot".into(), Some("proj".into())));

    // Another tool: its input as JSON.
    let ask = p.ask(
        Some("claude"),
        json!({ "tool_name": "mcp__fs__read", "tool_input": { "path": "/etc/hosts" } }),
    );
    p.opened("perm-4");
    let shown = texts(&p.tree(View::Area("perm-4".into())));
    assert!(
        shown.iter().any(|t| t == "  \"path\": \"/etc/hosts\""),
        "{shown:?}"
    );
    assert!(
        shown
            .iter()
            .any(|t| t == "Claude Code wants to use read (fs)")
    );
    // The client goes away: the prompt goes.
    p.request(RequestKind::Cancel(ask));
    p.closed("perm-4");

    // Unknown or missing agents, and payloads that aren't hook events,
    // get no answer and no prompt.
    for (agent, payload) in [
        (Some("aider"), json!({ "tool_name": "Bash" })),
        (None, json!({ "tool_name": "Bash" })),
        (Some("claude"), json!("not json")),
    ] {
        let ask = p.ask(agent, payload);
        assert_eq!(p.reply(ask), None);
    }
    p.none("a prompt", |e| {
        matches!(e, Event::Area { area: Some(_), .. })
    });
}

#[test]
fn notifications_go_to_the_notifications_plugin() {
    let home = std::env::var("HOME").unwrap_or_default();
    let p = Plugin::start(json!({ "terminal": "foot" }));
    p.emit(
        "agent.notify",
        json!({
            "hook_event_name": "Stop",
            "cwd": format!("{home}/src/x"),
            "last_assistant_message": "All <done>.\nMore.",
        }),
        "claude",
    );
    let (post, ask) = p.sent("notifications.post");
    assert_eq!(post["summary"], "Claude Code is done");
    assert_eq!(post["app"], "Claude Code");
    assert_eq!(post["body"], "All &lt;done&gt;.\n<i>~/src/x</i>");
    assert_eq!(post["tag"], "agent:x");
    assert_eq!(post["actions"][0]["key"], "default");
    // The notifications plugin posted it: nothing else.
    p.request(RequestKind::Replied {
        ask: ask.unwrap(),
        reply: Ok(MessageReply {
            out: json!(7),
            ..Default::default()
        }),
    });
    p.none("an attention", |e| matches!(e, Event::Attention { .. }));

    // A click on it raises the terminal.
    let mut m = Message::new(
        "notifications.action",
        json!({ "id": 7, "key": "default", "tag": "agent:x" }),
        "notifications",
    );
    m.meta.clear();
    p.request(RequestKind::Message(m));
    let raised = p.take("a raise", |e| match e {
        Event::Raise { app, title, .. } => Some((app.clone(), title.clone())),
        _ => None,
    });
    assert_eq!(raised, ("foot".into(), Some("x".into())));

    // Without the notifications plugin, the dock lights up.
    p.emit(
        "agent.notify",
        json!({ "hook_event_name": "Notification", "message": "Waiting for input" }),
        "codex",
    );
    let (post, ask) = p.sent("notifications.post");
    assert_eq!(
        (post["summary"].as_str(), post["body"].as_str()),
        (Some("Codex"), Some("Waiting for input"))
    );
    p.request(RequestKind::Replied {
        ask: ask.unwrap(),
        reply: Err("no plugin takes notifications.post".into()),
    });
    let style = p.take("an attention", |e| match e {
        Event::Attention {
            key,
            attention: Some(a),
            ..
        } if key == "notify" => Some(a.style),
        _ => None,
    });
    assert_eq!(style, wl_shell_lua::AttentionStyle::Pulse);
}
