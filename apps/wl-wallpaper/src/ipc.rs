//! What `wl-wallpaper set`, `reset`, `get` and `reload` ask the daemon, and
//! wl-expose's `snapshot`, in the shared line protocol (see
//! `wl_shell_daemon::ipc`). Pure, unit tested.
//!
//! `set`, `reset` and `reload` are answered `done` (or an error); `get`
//! with `picked` and one `<output-key>\t<path or color>` line per output.
//! `snapshot` (with `output <key>`, and `have <token>` for the picture the
//! client has) is answered `shared <token> <width> <height>` with the
//! picture's memfd (see `wl_shell_daemon::shared` and snapshot.rs), or
//! `done` if the client's is still good. `dashboard` (with `output
//! <pattern>`, and `show on|off`; without it, it toggles) is answered
//! `done`.

use wl_shell_config::Scheme;
use wl_shell_daemon::ipc::{Request, line, payload};

use crate::state::{Value, scheme_name};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum WallpaperRequest {
    /// Nothing asked (an empty request).
    #[default]
    Nothing,
    /// Show `value` on the outputs `output` matches (None: all), in
    /// `scheme` (None: the one in use).
    Set {
        output: Option<String>,
        scheme: Option<Scheme>,
        value: Option<Value>,
    },
    /// Remove overrides: of `output` (None: all), in `scheme` (None: both).
    Reset {
        output: Option<String>,
        scheme: Option<Scheme>,
    },
    /// What each output (or those `output` matches) shows.
    Get { output: Option<String> },
    /// Read the config and the overrides again.
    Reload,
    /// A picture of output `output`'s desktop (None: the only output),
    /// unless it is still the one `have` names.
    Snapshot {
        output: Option<String>,
        have: Option<String>,
    },
    /// Bring the dashboard in (`Some(true)`), send it away
    /// (`Some(false)`) or toggle it (None), on the outputs `output`
    /// matches (None: all).
    Dashboard {
        output: Option<String>,
        show: Option<bool>,
    },
}

fn parse_scheme(s: &str) -> Result<Scheme, String> {
    match s {
        "dark" => Ok(Scheme::Dark),
        "light" => Ok(Scheme::Light),
        _ => Err(format!("unknown scheme {s:?}: expected dark or light")),
    }
}

impl Request for WallpaperRequest {
    fn encode_lines(&self) -> String {
        let output = |o: &Option<String>| {
            o.as_deref()
                .map_or(String::new(), |o| line("output", Some(o)))
        };
        let scheme =
            |s: &Option<Scheme>| s.map_or(String::new(), |s| line("scheme", Some(scheme_name(s))));
        match self {
            WallpaperRequest::Nothing => String::new(),
            WallpaperRequest::Set {
                output: o,
                scheme: s,
                value,
            } => {
                let mut out = line("set", None) + &output(o) + &scheme(s);
                match value {
                    Some(Value::Image(path)) => {
                        out += &line("image", Some(&path.to_string_lossy()));
                    }
                    Some(c @ Value::Color(_)) => out += &line("color", Some(&c.to_string())),
                    None => {}
                }
                out
            }
            WallpaperRequest::Reset {
                output: o,
                scheme: s,
            } => line("reset", None) + &output(o) + &scheme(s),
            WallpaperRequest::Get { output: o } => line("get", None) + &output(o),
            WallpaperRequest::Reload => line("reload", None),
            WallpaperRequest::Snapshot { output: o, have } => {
                let have = have
                    .as_deref()
                    .map_or(String::new(), |t| line("have", Some(t)));
                line("snapshot", None) + &output(o) + &have
            }
            WallpaperRequest::Dashboard { output: o, show } => {
                let show = show.map_or(String::new(), |s| {
                    line("show", Some(if s { "on" } else { "off" }))
                });
                line("dashboard", None) + &output(o) + &show
            }
        }
    }

    fn decode_line(&mut self, word: &str, p: Option<&str>, text: &str) -> Result<(), String> {
        use WallpaperRequest::*;
        let unknown = || format!("unknown request line '{text}'");
        match (word, p, &mut *self) {
            ("set", None, Nothing) => {
                *self = Set {
                    output: None,
                    scheme: None,
                    value: None,
                }
            }
            ("reset", None, Nothing) => {
                *self = Reset {
                    output: None,
                    scheme: None,
                }
            }
            ("get", None, Nothing) => *self = Get { output: None },
            ("reload", None, Nothing) => *self = Reload,
            ("snapshot", None, Nothing) => {
                *self = Snapshot {
                    output: None,
                    have: None,
                }
            }
            ("dashboard", None, Nothing) => {
                *self = Dashboard {
                    output: None,
                    show: None,
                }
            }
            ("show", p, Dashboard { show, .. }) => {
                *show = Some(match payload(p, text)?.as_str() {
                    "on" => true,
                    "off" => false,
                    s => return Err(format!("show: expected on or off, got '{s}'")),
                });
            }
            (
                "output",
                p,
                Set { output, .. }
                | Reset { output, .. }
                | Get { output }
                | Snapshot { output, .. }
                | Dashboard { output, .. },
            ) => {
                *output = Some(payload(p, text)?);
            }
            ("have", p, Snapshot { have, .. }) => *have = Some(payload(p, text)?),
            ("scheme", p, Set { scheme, .. } | Reset { scheme, .. }) => {
                *scheme = Some(parse_scheme(&payload(p, text)?)?);
            }
            ("image", p, Set { value, .. }) => {
                *value = Some(Value::Image(payload(p, text)?.into()));
            }
            ("color", p, Set { value, .. }) => {
                let c = payload(p, text)?;
                match Value::parse(&c, None)? {
                    color @ Value::Color(_) => *value = Some(color),
                    Value::Image(_) => return Err(format!("not a color: '{c}'")),
                }
            }
            _ => return Err(unknown()),
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use WallpaperRequest::*;

    #[test]
    fn round_trip() {
        for req in [
            Nothing,
            Set {
                output: None,
                scheme: None,
                value: Some(Value::Image("/a b/c\nd.jpg".into())),
            },
            Set {
                output: Some("Dell Inc. *".into()),
                scheme: Some(Scheme::Light),
                value: Some(Value::Color(0x102030ff)),
            },
            Reset {
                output: None,
                scheme: None,
            },
            Reset {
                output: Some("DP-1".into()),
                scheme: Some(Scheme::Dark),
            },
            Get { output: None },
            Get {
                output: Some("eDP-1".into()),
            },
            Reload,
            Snapshot {
                output: Some("DP-1".into()),
                have: Some("1a-ff".into()),
            },
            Snapshot {
                output: None,
                have: None,
            },
            Dashboard {
                output: None,
                show: None,
            },
            Dashboard {
                output: Some("DP-*".into()),
                show: Some(false),
            },
            Dashboard {
                output: None,
                show: Some(true),
            },
        ] {
            assert_eq!(
                WallpaperRequest::decode(req.encode().as_bytes()),
                Ok(Some(req))
            );
        }
        assert_eq!(Reload.encode(), "reload\nend\n");
    }

    #[test]
    fn bad_input() {
        let bad = |s: &str| WallpaperRequest::decode(s.as_bytes()).is_err();
        assert!(bad("output DP-1\nend\n"));
        assert!(bad("get\nscheme dark\nend\n"));
        assert!(bad("reload\noutput DP-1\nend\n"));
        assert!(bad("set\nscheme dim\nend\n"));
        assert!(bad("set\ncolor red\nend\n"));
        assert!(bad("set\ncolor /a.png\nend\n"));
        assert!(bad("set\nimage\nend\n"));
        assert!(bad("reset\nimage /a.png\nend\n"));
        assert!(bad("get\nget\nend\n"));
        assert!(bad("set x\nend\n"));
        assert!(bad("bogus\nend\n"));
        assert!(bad("get\nhave x\nend\n"));
        assert!(bad("snapshot\nscheme dark\nend\n"));
        assert!(bad("dashboard\nshow maybe\nend\n"));
        assert!(bad("get\nshow on\nend\n"));
    }
}
