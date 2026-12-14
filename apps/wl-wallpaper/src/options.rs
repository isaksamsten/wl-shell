use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::{Parser, Subcommand, ValueEnum};
use wl_shell_config::Scheme;
use wl_shell_config::de::parse_color;

use crate::ipc::WallpaperRequest;
use crate::state::Value;

/// A wallpaper behind every output that switches between a dark and a
/// light image with the desktop's color scheme, with a crossfade.
///
/// Start `wl-wallpaper --daemon` with your compositor. The other commands
/// talk to the running daemon (except `outputs`).
#[derive(Parser, Debug)]
#[command(version = wl_shell_core::VERSION, arg_required_else_help = true)]
pub struct Options {
    /// Run the daemon: show the wallpapers and listen for commands
    #[arg(long)]
    pub daemon: bool,

    /// Config file (default: $XDG_CONFIG_HOME/wl-wallpaper/config.toml)
    #[arg(long, value_name = "PATH", global = true)]
    pub config: Option<PathBuf>,

    #[command(subcommand)]
    pub command: Option<Cmd>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum SchemeArg {
    Dark,
    Light,
}

impl From<SchemeArg> for Scheme {
    fn from(s: SchemeArg) -> Self {
        match s {
            SchemeArg::Dark => Scheme::Dark,
            SchemeArg::Light => Scheme::Light,
        }
    }
}

#[derive(Subcommand, Debug, PartialEq, Eq)]
pub enum Cmd {
    /// Show an image file or a #RRGGBB color. It is kept as an override of
    /// the config until `reset`, also across restarts
    Set {
        /// Only on the outputs this pattern matches (a connector name, a
        /// description, `<make> <model>`, or a glob)
        #[arg(long, short, value_name = "PATTERN")]
        output: Option<String>,
        /// In this scheme (default: the one in use, or both if the config
        /// makes no difference between them)
        #[arg(long, value_enum)]
        scheme: Option<SchemeArg>,
        #[arg(value_name = "PATH|COLOR")]
        value: String,
    },
    /// Remove overrides, going back to the config
    Reset {
        /// Only the override set for this pattern
        #[arg(long, short, value_name = "PATTERN")]
        output: Option<String>,
        /// Only in this scheme (default: both)
        #[arg(long, value_enum)]
        scheme: Option<SchemeArg>,
    },
    /// Print what each output shows: `<output>\t<path or #RRGGBB>`
    Get {
        /// Only the outputs this pattern (or output name) matches
        #[arg(long, short, value_name = "PATTERN")]
        output: Option<String>,
    },
    /// Read the config and the overrides again
    Reload,
    /// Bring the dashboard in over the windows (the wallpaper blurred,
    /// with its widgets), send it away, or toggle it
    Dashboard {
        /// Only on the outputs this pattern (or output name) matches
        #[arg(long, short, value_name = "PATTERN")]
        output: Option<String>,
        #[arg(value_enum, default_value = "toggle")]
        action: DashAction,
    },
    /// List connected displays, their config names, and their wallpapers
    Outputs,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum DashAction {
    Toggle,
    On,
    Off,
}

impl Options {
    /// Parse the command line. On `--help`, `--version` or an error, prints
    /// and returns the exit code (0 or 1).
    pub fn parse_args() -> Result<Self, ExitCode> {
        Self::try_parse().and_then(Self::check).map_err(|e| {
            let _ = e.print();
            if e.use_stderr() {
                ExitCode::FAILURE
            } else {
                ExitCode::SUCCESS
            }
        })
    }
}

impl Options {
    /// `--daemon` takes no command; `--config` goes with both.
    fn check(self) -> Result<Self, clap::Error> {
        use clap::CommandFactory;
        if self.daemon && self.command.is_some() {
            return Err(Self::command().error(
                clap::error::ErrorKind::ArgumentConflict,
                "--daemon can't be used with a command",
            ));
        }
        Ok(self)
    }
}

/// The request for `cmd`, run in `cwd`; `is_file` says if a path names a
/// file. None for commands that aren't requests.
pub fn request(
    cmd: &Cmd,
    cwd: &Path,
    is_file: impl Fn(&Path) -> bool,
) -> Option<Result<WallpaperRequest, String>> {
    Some(Ok(match cmd {
        Cmd::Set {
            output,
            scheme,
            value,
        } => {
            let value = match classify(value, cwd, is_file) {
                Ok(value) => value,
                Err(e) => return Some(Err(e)),
            };
            WallpaperRequest::Set {
                output: output.clone(),
                scheme: scheme.map(Into::into),
                value: Some(value),
            }
        }
        Cmd::Reset { output, scheme } => WallpaperRequest::Reset {
            output: output.clone(),
            scheme: scheme.map(Into::into),
        },
        Cmd::Get { output } => WallpaperRequest::Get {
            output: output.clone(),
        },
        Cmd::Reload => WallpaperRequest::Reload,
        Cmd::Dashboard { output, action } => WallpaperRequest::Dashboard {
            output: output.clone(),
            show: match action {
                DashAction::Toggle => None,
                DashAction::On => Some(true),
                DashAction::Off => Some(false),
            },
        },
        Cmd::Outputs => return None,
    }))
}

/// `set`'s argument: `#RRGGBB` (or `RRGGBB` that isn't a file) is a color;
/// anything else must be a file, made absolute against `cwd`, since the
/// daemon runs elsewhere.
pub fn classify(arg: &str, cwd: &Path, is_file: impl Fn(&Path) -> bool) -> Result<Value, String> {
    if arg.starts_with('#') {
        return parse_color(arg)
            .map(|c| Value::Color(c | 0xff))
            .map_err(|e| format!("{e} (or a file)"));
    }
    if arg.is_empty() {
        return Err("expected an image file or a #RRGGBB color".into());
    }
    let path = cwd.join(arg);
    if is_file(&path) {
        return Ok(Value::Image(path));
    }
    if let Ok(c) = parse_color(arg) {
        return Ok(Value::Color(c | 0xff));
    }
    Err(format!("{}: no such file", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory;

    fn parse(args: &[&str]) -> Result<Options, clap::Error> {
        Options::try_parse_from([&["wl-wallpaper"], args].concat()).and_then(Options::check)
    }

    fn cmd(args: &[&str]) -> Cmd {
        parse(args).unwrap().command.unwrap()
    }

    #[test]
    fn cli() {
        Options::command().debug_assert();
        assert!(parse(&["--daemon"]).unwrap().daemon);
        let o = parse(&["--daemon", "--config", "c.toml"]).unwrap();
        assert_eq!(o.config.as_deref(), Some(Path::new("c.toml")));
        assert!(parse(&[]).is_err());
        assert!(parse(&["--daemon", "reload"]).is_err());
        assert!(parse(&["set"]).is_err());
        assert!(parse(&["set", "--scheme", "dim", "a.png"]).is_err());
        assert!(parse(&["get", "a.png"]).is_err());
        assert_eq!(
            cmd(&["set", "-o", "DP-1", "--scheme", "light", "a.png"]),
            Cmd::Set {
                output: Some("DP-1".into()),
                scheme: Some(SchemeArg::Light),
                value: "a.png".into(),
            }
        );
        assert_eq!(
            cmd(&["reset", "--scheme", "dark"]),
            Cmd::Reset {
                output: None,
                scheme: Some(SchemeArg::Dark),
            }
        );
        assert_eq!(cmd(&["get"]), Cmd::Get { output: None });
        assert_eq!(cmd(&["reload"]), Cmd::Reload);
        assert_eq!(
            cmd(&["dashboard"]),
            Cmd::Dashboard {
                output: None,
                action: DashAction::Toggle
            }
        );
        assert_eq!(
            cmd(&["dashboard", "-o", "DP-1", "off"]),
            Cmd::Dashboard {
                output: Some("DP-1".into()),
                action: DashAction::Off
            }
        );
        assert!(parse(&["dashboard", "maybe"]).is_err());
        for args in [
            ["outputs", "--config", "c.toml"],
            ["--config", "c.toml", "outputs"],
        ] {
            let o = parse(&args).unwrap();
            assert_eq!(o.command, Some(Cmd::Outputs));
            assert!(o.config.is_some());
        }
    }

    #[test]
    fn values() {
        let cwd = Path::new("/home/u");
        let files = |p: &Path| p == Path::new("/home/u/a.png") || p == Path::new("/home/u/abcdef");
        assert_eq!(
            classify("a.png", cwd, files),
            Ok(Value::Image("/home/u/a.png".into()))
        );
        assert_eq!(
            classify("/home/u/a.png", cwd, files),
            Ok(Value::Image("/home/u/a.png".into()))
        );
        assert_eq!(
            classify("#102030", cwd, files),
            Ok(Value::Color(0x102030ff))
        );
        assert_eq!(classify("102030", cwd, files), Ok(Value::Color(0x102030ff)));
        // A file wins over a color without '#'.
        assert_eq!(
            classify("abcdef", cwd, files),
            Ok(Value::Image("/home/u/abcdef".into()))
        );
        assert!(classify("#abcdef", cwd, files).is_ok());
        assert!(
            classify("missing.png", cwd, files)
                .unwrap_err()
                .contains("no such file")
        );
        assert!(classify("#12", cwd, files).is_err());
        assert!(classify("", cwd, files).is_err());
    }

    #[test]
    fn requests() {
        let cwd = Path::new("/w");
        let files = |_: &Path| true;
        let req = |args: &[&str]| request(&cmd(args), cwd, files);
        assert_eq!(
            req(&["set", "x.jpg"]),
            Some(Ok(WallpaperRequest::Set {
                output: None,
                scheme: None,
                value: Some(Value::Image("/w/x.jpg".into())),
            }))
        );
        assert_eq!(
            req(&["reset", "-o", "DP-1"]),
            Some(Ok(WallpaperRequest::Reset {
                output: Some("DP-1".into()),
                scheme: None,
            }))
        );
        assert_eq!(req(&["reload"]), Some(Ok(WallpaperRequest::Reload)));
        assert_eq!(
            req(&["dashboard", "on"]),
            Some(Ok(WallpaperRequest::Dashboard {
                output: None,
                show: Some(true),
            }))
        );
        assert_eq!(req(&["outputs"]), None);
        assert!(
            request(&cmd(&["set", "nope"]), cwd, |_| false)
                .unwrap()
                .is_err()
        );
    }
}
