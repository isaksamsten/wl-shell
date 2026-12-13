use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Args, Parser, Subcommand};

/// A dock: pinned and running apps, one icon per app ID, magnified around
/// the pointer, and pinned folders. Start it with the compositor. `pin`,
/// `unpin` and `pins` edit the pins ($XDG_STATE_HOME/wl-dock/pinned),
/// which a running dock picks up; `emit` and `ask` send messages to its
/// plugins.
#[derive(Parser, Debug)]
#[command(version = wl_shell_core::VERSION, args_conflicts_with_subcommands = true)]
pub struct Options {
    /// Config file (default: $XDG_CONFIG_HOME/wl-dock/config.toml)
    #[arg(long, value_name = "PATH")]
    pub config: Option<PathBuf>,

    /// Turn the running dock on the focused output into a search bar for
    /// apps (or close it if open). Exits 0 once an app was opened, 1 if
    /// cancelled. Needs a dock there; a side dock's goes to the bottom.
    #[arg(long, conflicts_with = "config")]
    pub launcher: bool,

    /// Keyboard activation, for a compositor binding Super+N: act on dock
    /// item N (1-9, and 0 or 10 for the tenth) while the modifier is
    /// held. Without N, only show the items' numbers. Exits at once.
    #[arg(
        long,
        value_name = "N",
        num_args = 0..=1,
        value_parser = clap::value_parser!(u8).range(0..=10),
        conflicts_with_all = ["config", "launcher"],
    )]
    pub activate: Option<Option<u8>>,

    #[command(subcommand)]
    pub command: Option<Cmd>,
}

#[derive(Subcommand, Debug, PartialEq, Eq)]
pub enum Cmd {
    /// Pin an app (by app ID), a standalone widget (`@name`, of the
    /// config's `[widget.<name>]`) or a folder (by path) to the end of its
    /// part of the dock; files can't be pinned
    Pin {
        #[arg(value_name = "APP-ID|@WIDGET|FOLDER")]
        item: String,
    },
    /// Unpin an app or a folder, or remove a widget
    Unpin {
        #[arg(value_name = "APP-ID|@WIDGET|FOLDER")]
        item: String,
    },
    /// Print the pins, in dock order
    Pins,
    /// List the outputs, what to call them in the config, and what the
    /// config makes of each
    Outputs {
        /// Config file (default: $XDG_CONFIG_HOME/wl-dock/config.toml)
        #[arg(long, value_name = "PATH")]
        config: Option<PathBuf>,
    },
    /// Send a message to the plugins that take its topic, with what stdin
    /// gives as its payload; exits 0 at once, printing nothing
    Emit(MessageArgs),
    /// Ask the plugin that takes the topic, with what stdin gives as the
    /// payload, and print its reply. Without one (no dock, no plugin, a
    /// timeout, or the plugin cancels), prints nothing and exits 0
    Ask {
        #[command(flatten)]
        message: MessageArgs,
        /// Give up after this many seconds
        #[arg(
            long,
            value_name = "S",
            default_value_t = 300,
            value_parser = clap::value_parser!(u64).range(1..=86400),
        )]
        timeout: u64,
    },
    /// Act on the area a plugin opened out of the dock (a prompt or a
    /// panel); bind `--focus` to a key to answer prompts from the
    /// keyboard
    Area {
        /// Give it the keyboard: its shortcuts work, and Escape closes it
        #[arg(long, required_unless_present = "dismiss", conflicts_with = "dismiss")]
        focus: bool,
        /// Close it, as Escape does
        #[arg(long)]
        dismiss: bool,
    },
}

/// What `emit` and `ask` send.
#[derive(Args, Debug, PartialEq, Eq)]
pub struct MessageArgs {
    /// The topic: letters, digits, ., - and _
    #[arg(long, value_parser = topic)]
    pub topic: String,
    /// A string the plugin gets in `msg.meta`, to tell callers apart;
    /// repeatable
    #[arg(long = "set", value_name = "KEY=VALUE", value_parser = crate::ipc::key_value)]
    pub set: Vec<(String, String)>,
    /// Send no payload (the default when stdin is a terminal)
    #[arg(long)]
    pub no_stdin: bool,
}

fn topic(s: &str) -> Result<String, String> {
    match wl_shell_lua::topic_ok(s) {
        true => Ok(s.to_string()),
        false => Err("expected letters, digits, ., - and _".into()),
    }
}

impl Options {
    /// Parse the command line. On `--help`, `--version` or an error, prints
    /// and returns the exit code (0 or 1).
    pub fn parse_args() -> Result<Self, ExitCode> {
        Self::try_parse().map_err(|e| {
            let _ = e.print();
            if e.use_stderr() {
                ExitCode::FAILURE
            } else {
                ExitCode::SUCCESS
            }
        })
    }

    /// The item `--activate` asks for, if it was given: Some(None) to
    /// only show the numbers; 0 is the tenth.
    pub fn activate(&self) -> Option<Option<u8>> {
        self.activate
            .map(|n| n.map(|n| if n == 0 { 10 } else { n }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory;

    fn parse(args: &[&str]) -> Result<Options, clap::Error> {
        Options::try_parse_from([&["wl-dock"], args].concat())
    }

    #[test]
    fn cli() {
        Options::command().debug_assert();
        let o = parse(&[]).unwrap();
        assert!(o.config.is_none() && o.command.is_none());
        let o = parse(&["--config", "c.toml"]).unwrap();
        assert_eq!(o.config.as_deref(), Some(std::path::Path::new("c.toml")));
        assert!(parse(&["next"]).is_err());
    }

    #[test]
    fn launcher() {
        let o = parse(&["--launcher"]).unwrap();
        assert!(o.launcher && o.command.is_none());
        assert!(!parse(&[]).unwrap().launcher);
        assert!(parse(&["--launcher", "--config", "c.toml"]).is_err());
        assert!(parse(&["--launcher", "pins"]).is_err());
    }

    #[test]
    fn activate() {
        let a = |args: &[&str]| parse(args).map(|o| o.activate());
        assert_eq!(a(&[]).unwrap(), None);
        assert_eq!(a(&["--activate"]).unwrap(), Some(None));
        assert_eq!(a(&["--activate", "2"]).unwrap(), Some(Some(2)));
        assert_eq!(a(&["--activate", "0"]).unwrap(), Some(Some(10)));
        assert_eq!(a(&["--activate", "10"]).unwrap(), Some(Some(10)));
        assert!(parse(&["--activate", "11"]).is_err());
        assert!(parse(&["--activate", "x"]).is_err());
        assert!(parse(&["--activate", "1", "--launcher"]).is_err());
        assert!(parse(&["--activate", "pins"]).is_err());
    }

    #[test]
    fn pin_commands() {
        let cmd = |args: &[&str]| parse(args).unwrap().command;
        assert_eq!(
            cmd(&["pin", "firefox"]),
            Some(Cmd::Pin {
                item: "firefox".into()
            })
        );
        assert_eq!(
            cmd(&["unpin", "firefox"]),
            Some(Cmd::Unpin {
                item: "firefox".into()
            })
        );
        assert_eq!(cmd(&["pins"]), Some(Cmd::Pins));
        assert_eq!(cmd(&["outputs"]), Some(Cmd::Outputs { config: None }));
        assert_eq!(
            cmd(&["outputs", "--config", "c.toml"]),
            Some(Cmd::Outputs {
                config: Some("c.toml".into())
            })
        );
        assert!(parse(&["pin"]).is_err());
        assert!(parse(&["pins", "x"]).is_err());
    }

    #[test]
    fn message_commands() {
        let cmd = |args: &[&str]| parse(args).map(|o| o.command.unwrap());
        assert_eq!(
            cmd(&["emit", "--topic", "notifications.toggle"]).unwrap(),
            Cmd::Emit(MessageArgs {
                topic: "notifications.toggle".into(),
                set: Vec::new(),
                no_stdin: false,
            })
        );
        let args = [
            "ask",
            "--topic",
            "agent.permission",
            "--set",
            "agent=codex",
            "--set",
            "hook=a=b",
            "--no-stdin",
        ];
        assert_eq!(
            cmd(&args).unwrap(),
            Cmd::Ask {
                message: MessageArgs {
                    topic: "agent.permission".into(),
                    set: vec![
                        ("agent".into(), "codex".into()),
                        ("hook".into(), "a=b".into())
                    ],
                    no_stdin: true,
                },
                timeout: 300,
            }
        );
        let ask = |extra: &[&str]| cmd(&[&["ask", "--topic", "t"], extra].concat());
        assert!(matches!(
            ask(&["--timeout", "5"]),
            Ok(Cmd::Ask { timeout: 5, .. })
        ));
        assert!(ask(&["--timeout", "0"]).is_err());
        assert!(ask(&["--set", "novalue"]).is_err());
        assert!(cmd(&["emit"]).is_err());
        assert!(cmd(&["emit", "--topic", "a b"]).is_err());
        assert!(cmd(&["emit", "--topic", "t", "--timeout", "5"]).is_err());
    }

    #[test]
    fn area_command() {
        let cmd = |args: &[&str]| parse(args).map(|o| o.command.unwrap());
        assert_eq!(
            cmd(&["area", "--focus"]).unwrap(),
            Cmd::Area {
                focus: true,
                dismiss: false
            }
        );
        assert_eq!(
            cmd(&["area", "--dismiss"]).unwrap(),
            Cmd::Area {
                focus: false,
                dismiss: true
            }
        );
        assert!(cmd(&["area"]).is_err());
        assert!(cmd(&["area", "--focus", "--dismiss"]).is_err());
    }
}
