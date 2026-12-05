//! What `wl-dock --launcher`, `--activate`, `emit`, `ask` and `area`
//! ask the running dock, in the shared line protocol (see
//! `wl_shell_daemon::ipc`). Pure, unit tested.
//!
//! `area focus` gives the area that shows the keyboard, `area dismiss`
//! closes it; both are answered `done`, or an error without one.
//!
//! For the launcher, the dock answers `picked <app>` once the launcher
//! opened an app, and `cancelled` when it closed without (or a second
//! `--launcher` closed it), or an error, e.g. without a bottom dock on
//! the focused output. `activate` is answered `done` as soon as the dock
//! has it: the mode goes on without the client.
//!
//! A message is `emit <topic>` or `ask <topic>`, then a `set <key>=<value>`
//! line per `--set`, and a `payload <text>` line with what the client read
//! on stdin, if anything. `emit` is answered `done` as soon as the dock
//! has it. `ask` waits: `picked <output>` with the plugin's reply (an
//! [`Output`] as JSON), or `cancelled` when there is none (no plugin
//! takes the topic, it cancelled, failed or reloaded).

use serde::{Deserialize, Serialize};
use wl_shell_daemon::ipc::{Request, line, payload};
use wl_shell_lua::topic_ok;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum DockRequest {
    /// Nothing asked (an empty request).
    #[default]
    Nothing,
    /// Open the launcher, or close it if it is open.
    Launcher,
    /// Keyboard activation: act on item n (1–10), or only show the
    /// numbers (None).
    Activate(Option<u8>),
    /// A message for the plugins that take its topic.
    Message(MessageRequest),
    /// Something for the area that shows.
    Area(AreaCommand),
}

/// `wl-dock area`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AreaCommand {
    /// Give it the keyboard (a prompt's shortcuts work then).
    Focus,
    /// Close it, as Escape does.
    Dismiss,
}

/// `wl-dock emit` or `wl-dock ask`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MessageRequest {
    pub topic: String,
    /// Kept open until a plugin replies, or there is no reply.
    pub ask: bool,
    /// The `--set` pairs, in order.
    pub meta: Vec<(String, String)>,
    /// What the client read on stdin; None without it.
    pub payload: Option<String>,
}

/// What a client of an ask prints and ends with: the plugin's reply.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Output {
    pub stdout: String,
    #[serde(default)]
    pub stderr: String,
    #[serde(default)]
    pub exit: u8,
}

impl Output {
    pub fn encode(&self) -> String {
        serde_json::to_string(self).unwrap_or_default()
    }

    pub fn decode(text: &str) -> Result<Self, String> {
        serde_json::from_str(text).map_err(|e| format!("bad reply: {e}"))
    }
}

/// `key=value`, as `--set` and `set` lines give it.
pub fn key_value(text: &str) -> Result<(String, String), String> {
    match text.split_once('=') {
        Some((k, v)) if !k.is_empty() => Ok((k.to_string(), v.to_string())),
        _ => Err(format!("'{text}': expected KEY=VALUE")),
    }
}

impl Request for DockRequest {
    fn encode_lines(&self) -> String {
        match self {
            DockRequest::Nothing => String::new(),
            DockRequest::Launcher => line("launcher", None),
            DockRequest::Activate(None) => line("activate", None),
            DockRequest::Activate(Some(n)) => line("activate", Some(&n.to_string())),
            DockRequest::Message(m) => {
                let word = if m.ask { "ask" } else { "emit" };
                let mut out = line(word, Some(&m.topic));
                for (k, v) in &m.meta {
                    out += &line("set", Some(&format!("{k}={v}")));
                }
                if let Some(p) = &m.payload {
                    out += &line("payload", Some(p));
                }
                out
            }
            DockRequest::Area(AreaCommand::Focus) => line("area", Some("focus")),
            DockRequest::Area(AreaCommand::Dismiss) => line("area", Some("dismiss")),
        }
    }

    fn decode_line(&mut self, word: &str, p: Option<&str>, text: &str) -> Result<(), String> {
        let message = match self {
            DockRequest::Message(m) => Some(m),
            _ => None,
        };
        match (word, p, message) {
            ("set", p, Some(m)) => {
                m.meta.push(key_value(&payload(p, text)?)?);
                return Ok(());
            }
            ("payload", p, Some(m)) if m.payload.is_none() => {
                m.payload = Some(payload(p, text)?);
                return Ok(());
            }
            _ => {}
        }
        *self = match (word, p) {
            ("launcher", None) => DockRequest::Launcher,
            ("activate", None) => DockRequest::Activate(None),
            ("activate", p) => {
                let n = payload(p, text)?;
                match n.parse::<u8>() {
                    Ok(n @ 1..=10) => DockRequest::Activate(Some(n)),
                    _ => return Err(format!("'{text}': expected 1 to 10")),
                }
            }
            (word @ ("emit" | "ask"), p) => {
                let topic = payload(p, text)?;
                if !topic_ok(&topic) {
                    return Err(format!("'{text}': bad topic (letters, digits, ., - and _)"));
                }
                DockRequest::Message(MessageRequest {
                    topic,
                    ask: word == "ask",
                    meta: Vec::new(),
                    payload: None,
                })
            }
            ("area", p) => match payload(p, text)?.as_str() {
                "focus" => DockRequest::Area(AreaCommand::Focus),
                "dismiss" => DockRequest::Area(AreaCommand::Dismiss),
                _ => return Err(format!("'{text}': expected focus or dismiss")),
            },
            _ => return Err(format!("unknown request line '{text}'")),
        };
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        let message = |ask, payload: Option<&str>| {
            DockRequest::Message(MessageRequest {
                topic: "agent.permission".into(),
                ask,
                meta: vec![
                    ("agent".into(), "claude".into()),
                    ("x".into(), "a=b\nc".into()),
                ],
                payload: payload.map(str::to_string),
            })
        };
        for req in [
            DockRequest::Nothing,
            DockRequest::Launcher,
            DockRequest::Activate(None),
            DockRequest::Activate(Some(1)),
            message(false, None),
            message(true, Some("{\"tool\": \"Bash\"}\n\\n")),
            DockRequest::Area(AreaCommand::Focus),
            DockRequest::Area(AreaCommand::Dismiss),
            message(true, Some("{\"tool\": \"Bash\"}\n\\n")),
            message(true, Some("")),
        ] {
            assert_eq!(
                DockRequest::decode(req.encode().as_bytes()),
                Ok(Some(req.clone()))
            );
        }
        assert_eq!(DockRequest::Launcher.encode(), "launcher\nend\n");
        assert_eq!(DockRequest::Activate(Some(2)).encode(), "activate 2\nend\n");
        assert!(DockRequest::decode(b"launcher now\nend\n").is_err());
        assert!(DockRequest::decode(b"apps\nend\n").is_err());
        assert!(DockRequest::decode(b"activate 0\nend\n").is_err());
        assert!(DockRequest::decode(b"activate 11\nend\n").is_err());
        assert!(DockRequest::decode(b"activate x\nend\n").is_err());
        assert_eq!(
            DockRequest::Area(AreaCommand::Focus).encode(),
            "area focus\nend\n"
        );
        assert!(DockRequest::decode(b"area\nend\n").is_err());
        assert!(DockRequest::decode(b"area grab\nend\n").is_err());
    }

    #[test]
    fn messages() {
        let req = DockRequest::decode(b"emit a.b\nset k=v=w\npayload x\\ny\nend\n");
        assert_eq!(
            req,
            Ok(Some(DockRequest::Message(MessageRequest {
                topic: "a.b".into(),
                ask: false,
                meta: vec![("k".into(), "v=w".into())],
                payload: Some("x\ny".into()),
            })))
        );
        let err = |s: &[u8]| DockRequest::decode(s).unwrap_err();
        assert!(err(b"emit\nend\n").contains("missing"));
        assert!(err(b"ask a/b\nend\n").contains("bad topic"));
        assert!(err(b"emit a\nset novalue\nend\n").contains("KEY=VALUE"));
        assert!(err(b"emit a\nset =v\nend\n").contains("KEY=VALUE"));
        assert!(err(b"set k=v\nend\n").contains("unknown"));
        assert!(err(b"payload x\nend\n").contains("unknown"));
        assert!(err(b"emit a\npayload x\npayload y\nend\n").contains("unknown"));
    }

    #[test]
    fn outputs() {
        let out = Output {
            stdout: "{\"a\":1}\n".into(),
            stderr: "no".into(),
            exit: 2,
        };
        assert_eq!(Output::decode(&out.encode()), Ok(out));
        assert_eq!(
            Output::decode("{\"stdout\":\"x\"}").map(|o| (o.stderr, o.exit)),
            Ok((String::new(), 0))
        );
        assert!(Output::decode("x").is_err());
    }
}
