//! Messages from outside the dock: `wl-dock emit` and `wl-dock ask`.
//!
//! The client sends the topic, its `--set` pairs and what it read on
//! stdin to the running dock (ipc.rs), which hands them to the plugins
//! that take the topic (widgets.rs routes them) and knows nothing of
//! what is in them. `emit` returns at once. `ask` waits for the plugin's
//! reply and prints it as it is given, with the exit code and stderr the
//! plugin set.
//!
//! **Without a reply, nothing is printed and the exit code is 0**: when
//! the dock isn't running, no plugin takes the topic, the plugin fails,
//! reloads or cancels, or the reply doesn't come within `--timeout`. That
//! is "no answer" to the hook protocols the plugins target (Claude Code
//! and Codex then ask in the terminal); silence is never approval.
//! Errors (a topic `[messages] ask-topics` doesn't list) go to stderr,
//! still with exit code 0.
//!
//! Only topics in `[messages] ask-topics` may be asked over the socket,
//! so a plugin that declares a topic can't hold a blocking hook it
//! wasn't meant for; `emit` takes any topic.

use std::io::{BufRead, BufReader, IsTerminal, Read, Write};
use std::os::unix::net::UnixStream;
use std::process::ExitCode;
use std::time::{Duration, Instant};

use wl_shell_daemon::ipc::{self, Reply, Request};
use wl_shell_log::warn;
use wl_shell_lua::{Message, MessageReply};

use crate::ipc::{DockRequest, MessageRequest, Output};
use crate::options::MessageArgs;

/// How long `emit` waits for the dock to take it.
pub const EMIT_TIMEOUT: Duration = Duration::from_secs(5);

/// The message `req` asks the plugins: a payload that parses as JSON is
/// decoded, anything else is a string, and no payload is nothing.
pub fn message(req: MessageRequest) -> Message {
    let payload = match req.payload {
        None => serde_json::Value::Null,
        Some(text) => serde_json::from_str(&text).unwrap_or(serde_json::Value::String(text)),
    };
    Message {
        meta: req.meta.into_iter().collect(),
        ask: req.ask,
        ..Message::new(req.topic, payload, "socket")
    }
}

/// What the client of an ask prints for `reply`.
pub fn output(reply: &MessageReply) -> Output {
    Output {
        stdout: reply.stdout(),
        stderr: reply.stderr.clone().unwrap_or_default(),
        exit: reply.exit,
    }
}

/// Run `wl-dock emit` (`ask` false) or `wl-dock ask`, giving up after
/// `timeout`.
pub fn client(args: &MessageArgs, ask: bool, timeout: Duration) -> ExitCode {
    let payload = match args.no_stdin || std::io::stdin().is_terminal() {
        true => None,
        false => {
            let mut bytes = Vec::new();
            if let Err(e) = std::io::stdin().read_to_end(&mut bytes) {
                warn!("stdin: {e}");
                return ExitCode::SUCCESS;
            }
            Some(String::from_utf8_lossy(&bytes).into_owned()).filter(|s| !s.is_empty())
        }
    };
    let req = DockRequest::Message(MessageRequest {
        topic: args.topic.clone(),
        ask,
        meta: args.set.clone(),
        payload,
    });
    match send(&req, timeout) {
        Some(out) => {
            let mut stdout = std::io::stdout().lock();
            let _ = stdout.write_all(out.stdout.as_bytes());
            let _ = stdout.flush();
            if !out.stderr.is_empty() {
                let mut stderr = std::io::stderr().lock();
                let _ = stderr.write_all(out.stderr.as_bytes());
                if !out.stderr.ends_with('\n') {
                    let _ = stderr.write_all(b"\n");
                }
            }
            ExitCode::from(out.exit)
        }
        None => ExitCode::SUCCESS,
    }
}

/// Send `req` and wait up to `timeout` for the reply; None without one.
/// Giving up closes the connection, which cancels the ask.
fn send(req: &DockRequest, timeout: Duration) -> Option<Output> {
    let path = ipc::socket_path(wl_shell_log::name())?;
    // Not running: no answer.
    let mut stream = UnixStream::connect(&path).ok()?;
    if let Err(e) = stream.write_all(req.encode().as_bytes()) {
        warn!("dock: {e}");
        return None;
    }
    let deadline = Instant::now() + timeout;
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() || reader.get_ref().set_read_timeout(Some(left)).is_err() {
            return None;
        }
        line.clear();
        match reader.read_line(&mut line) {
            Ok(0) | Err(_) => return None,
            Ok(_) => {}
        }
        match Reply::decode(line.trim_end_matches('\n')) {
            Ok(Reply::Warn(m)) => warn!("{m}"),
            Ok(Reply::Picked(text)) => match Output::decode(&text) {
                Ok(out) => return Some(out),
                Err(e) => {
                    warn!("dock: {e}");
                    return None;
                }
            },
            Ok(Reply::Done | Reply::Cancelled | Reply::Shared(_)) => return None,
            Ok(Reply::Error(m)) => {
                warn!("{m}");
                return None;
            }
            Err(e) => {
                warn!("dock: {e}");
                return None;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn req(payload: Option<&str>) -> MessageRequest {
        MessageRequest {
            topic: "agent.permission".into(),
            ask: true,
            meta: vec![("agent".into(), "claude".into())],
            payload: payload.map(str::to_string),
        }
    }

    #[test]
    fn payloads() {
        let m = message(req(Some("{\"tool_name\": \"Bash\"}")));
        assert_eq!(m.payload, serde_json::json!({ "tool_name": "Bash" }));
        assert_eq!((m.from.as_str(), m.ask, m.hops), ("socket", true, 0));
        assert_eq!(m.meta["agent"], "claude");
        assert_eq!(message(req(Some("plain text\n"))).payload, "plain text\n");
        assert_eq!(message(req(Some("42"))).payload, 42);
        assert_eq!(message(req(None)).payload, serde_json::Value::Null);
    }

    #[test]
    fn outputs() {
        let reply = MessageReply {
            out: serde_json::json!({ "decision": "deny" }),
            exit: 2,
            stderr: Some("denied".into()),
        };
        assert_eq!(
            output(&reply),
            Output {
                stdout: "{\"decision\":\"deny\"}\n".into(),
                stderr: "denied".into(),
                exit: 2,
            }
        );
        assert_eq!(output(&MessageReply::default()), Output::default());
    }
}
