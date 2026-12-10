//! wl-expose's request to its daemon, in the shared line protocol (see
//! `wl_shell_daemon::ipc`). Pure, unit tested.

use wl_shell_daemon::ipc::{self, line, payload};

/// What to show; the command line minus appearance (that is the daemon's
/// config).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Request {
    pub ids: Vec<String>,
    pub select: Option<String>,
    pub live: bool,
    pub cursors: bool,
    pub timeout_ms: u32,
}

impl Default for Request {
    fn default() -> Self {
        Self {
            ids: Vec::new(),
            select: None,
            live: true,
            cursors: false,
            timeout_ms: 500,
        }
    }
}

impl ipc::Request for Request {
    fn encode_lines(&self) -> String {
        let mut out = String::new();
        for id in &self.ids {
            out += &line("id", Some(id));
        }
        if let Some(select) = &self.select {
            out += &line("select", Some(select));
        }
        if !self.live {
            out += &line("static", None);
        }
        if self.cursors {
            out += &line("cursors", None);
        }
        out += &line("timeout", Some(&self.timeout_ms.to_string()));
        out
    }

    fn decode_line(&mut self, word: &str, p: Option<&str>, text: &str) -> Result<(), String> {
        match (word, p) {
            ("id", p) => self.ids.push(payload(p, text)?),
            ("select", p) => self.select = Some(payload(p, text)?),
            ("static", None) => self.live = false,
            ("cursors", None) => self.cursors = true,
            ("timeout", p) => {
                self.timeout_ms = payload(p, text)?
                    .parse()
                    .map_err(|_| format!("'{text}': bad timeout"))?
            }
            _ => return Err(format!("unknown request line '{text}'")),
        }
        Ok(())
    }
}

/// What wl-expose asks wl-wallpaper's daemon as it opens: a picture of
/// output `output`'s desktop, unless it is still the one `have` names
/// (wl-wallpaper's ipc.rs). Only sent, never received here.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SnapshotRequest {
    pub output: String,
    pub have: Option<String>,
}

impl ipc::Request for SnapshotRequest {
    fn encode_lines(&self) -> String {
        let mut out = line("snapshot", None) + &line("output", Some(&self.output));
        if let Some(have) = &self.have {
            out += &line("have", Some(have));
        }
        out
    }

    fn decode_line(&mut self, _: &str, _: Option<&str>, text: &str) -> Result<(), String> {
        Err(format!("unknown request line '{text}'"))
    }
}

/// wl-wallpaper's `shared` answer: the picture's token, width and height.
pub fn parse_snapshot(what: &str) -> Result<(String, u32, u32), String> {
    let bad = || format!("bad picture from wl-wallpaper: '{what}'");
    let mut parts = what.split(' ');
    let (Some(token), Some(w), Some(h), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err(bad());
    };
    let size = |s: &str| s.parse::<u32>().ok().filter(|&v| v > 0);
    match (size(w), size(h)) {
        (Some(w), Some(h)) if !token.is_empty() => Ok((token.to_string(), w, h)),
        _ => Err(bad()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wl_shell_daemon::Request as _;

    #[test]
    fn request_roundtrip() {
        let req = Request {
            ids: vec!["1".into(), "x y".into(), "a\nb".into()],
            select: Some("x y".into()),
            live: false,
            cursors: true,
            timeout_ms: 250,
        };
        assert_eq!(Request::decode(req.encode().as_bytes()), Ok(Some(req)));
        let default = Request::default();
        assert_eq!(default.encode(), "timeout 500\nend\n");
        assert_eq!(
            Request::decode(default.encode().as_bytes()),
            Ok(Some(default))
        );
    }

    #[test]
    fn request_incomplete_or_bad() {
        assert_eq!(Request::decode(b""), Ok(None));
        assert_eq!(Request::decode(b"id 1\nen"), Ok(None));
        assert!(Request::decode(b"bogus\nend\n").is_err());
        assert!(Request::decode(b"id\nend\n").is_err());
        assert!(Request::decode(b"timeout x\nend\n").is_err());
        assert!(Request::decode(b"\xff\nend\n").is_err());
    }

    #[test]
    fn snapshot_request_and_answer() {
        let req = SnapshotRequest {
            output: "DP-1".into(),
            have: Some("1a-ff".into()),
        };
        assert_eq!(req.encode(), "snapshot\noutput DP-1\nhave 1a-ff\nend\n");
        let fresh = SnapshotRequest {
            output: "eDP-1".into(),
            have: None,
        };
        assert_eq!(fresh.encode(), "snapshot\noutput eDP-1\nend\n");
        assert_eq!(
            parse_snapshot("1a-ff 3840 2160"),
            Ok(("1a-ff".into(), 3840, 2160))
        );
        for bad in ["", "t 1", "t 0 1", "t x 1", "t 1 1 1", " 1 1"] {
            assert!(parse_snapshot(bad).is_err(), "{bad:?}");
        }
    }
}
