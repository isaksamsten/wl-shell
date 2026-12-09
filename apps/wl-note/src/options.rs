use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand};

/// Sticky notes at the edge of your screen. App notes follow the focused window.
///
/// Start wl-note with your Wayland compositor. The `new`, `keep`, `focus`,
/// `screenshot`, and `unarchive --focus` commands need wl-note to be running.
#[derive(Parser, Debug)]
#[command(version = wl_shell_core::VERSION)]
pub struct Options {
    /// Config file (default: $XDG_CONFIG_HOME/wl-note/config.toml)
    #[arg(long, value_name = "PATH", global = true)]
    pub config: Option<PathBuf>,

    #[command(subcommand)]
    pub command: Option<Cmd>,
}

#[derive(Subcommand, Debug, PartialEq, Eq)]
pub enum Cmd {
    /// List notes in column order. Use --app or --title to show notes for a
    /// matching window, including notes shown everywhere.
    List {
        /// The window's app ID
        #[arg(long, value_name = "ID")]
        app: Option<String>,
        /// The window's title
        #[arg(long, value_name = "TITLE")]
        title: Option<String>,
        /// List only archived notes
        #[arg(long = "archived", alias = "hidden", conflicts_with = "all")]
        hidden: bool,
        /// Include archived notes
        #[arg(long)]
        all: bool,
        /// Print a JSON array
        #[arg(long)]
        json: bool,
        /// List only window scratch notes
        #[arg(long, conflicts_with_all = ["app", "title", "hidden", "all"])]
        scratch: bool,
    },
    /// Print the notes directory
    Path,
    /// Create and open a note for the focused app. If no app is focused,
    /// the note is shown everywhere.
    New {
        /// Show this note everywhere
        #[arg(long)]
        global: bool,
        /// Scratch note for the focused window, not its app
        #[arg(long, conflicts_with = "global")]
        window: bool,
        /// A preset (yellow, orange, pink, purple, blue, green, gray,
        /// white) or #rrggbb
        #[arg(long, value_name = "COLOR")]
        color: Option<String>,
        /// Set the note's title
        #[arg(long, value_name = "TITLE")]
        title: Option<String>,
        /// Fill the note with TEXT, or use - to read from stdin
        #[arg(long, value_name = "TEXT")]
        text: Option<String>,
        /// Set a due time: a date (2026-11-20), date and time
        /// (2026-11-20T09:00), HH:MM, +30m, +2h, +3d, +1w, today, or tomorrow
        #[arg(long, value_name = "WHEN")]
        due: Option<String>,
    },
    /// Set a note's due time (see `new --due` for formats), or clear it with `none`
    Due {
        /// A path, file name or title
        #[arg(value_name = "NOTE")]
        note: String,
        #[arg(value_name = "WHEN|none")]
        when: String,
    },
    /// Keep a window's scratch note as an app note
    Keep {
        #[arg(value_name = "NOTE")]
        note: String,
    },
    /// Open a note by path, file name, or title, unarchiving it if needed.
    /// With no note specified, close the open note or open the first visible one.
    /// With --next or --prev, open the note after or before the open one in
    /// column order, wrapping around.
    Focus {
        #[arg(value_name = "NOTE", conflicts_with_all = ["next", "prev"])]
        note: Option<String>,
        /// Open the next note in the column (the first if none is open)
        #[arg(long, conflicts_with = "prev")]
        next: bool,
        /// Open the previous note in the column (the last if none is open)
        #[arg(long)]
        prev: bool,
    },
    /// Unfold a note to its zoomed size, opening it if needed, or fold it
    /// back if it is the unfolded one. With no note specified, toggle the
    /// open note, or open the first visible one unfolded.
    Zoom {
        #[arg(value_name = "NOTE")]
        note: Option<String>,
    },
    /// Capture part of a display and add it to a note. With no note specified,
    /// add it to the open note, or create one if none is open.
    Screenshot {
        #[arg(value_name = "NOTE", conflicts_with = "new")]
        note: Option<String>,
        /// Add the screenshot to a new note for the focused app
        #[arg(long)]
        new: bool,
    },
    /// Archive a note: take it out of the column without deleting its file
    #[command(name = "archive", alias = "hide")]
    Hide {
        #[arg(value_name = "NOTE")]
        note: String,
    },
    /// Bring an archived note back to the column
    #[command(name = "unarchive", alias = "show")]
    Show {
        /// Open the note after unarchiving it
        #[arg(long)]
        focus: bool,
        #[arg(value_name = "NOTE")]
        note: String,
    },
    /// Put a note on the desktop: mark it `desktop = true` and archive it.
    /// Unarchived, it is back in the column, and archiving it puts it on
    /// the desktop again. With --off, take it off the desktop (it stays
    /// archived).
    Desktop {
        /// Remove `desktop = true` instead
        #[arg(long)]
        off: bool,
        #[arg(value_name = "NOTE")]
        note: String,
    },
    /// Remove missing notes from the saved order and archive lists
    Prune,
    /// List connected displays, their config names, and where notes will appear
    Outputs,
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
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory;

    fn parse(args: &[&str]) -> Result<Options, clap::Error> {
        Options::try_parse_from([&["wl-note"], args].concat())
    }

    #[test]
    fn cli() {
        Options::command().debug_assert();
        let o = parse(&[]).unwrap();
        assert!(o.config.is_none() && o.command.is_none());
        let o = parse(&["--config", "c.toml"]).unwrap();
        assert_eq!(o.config.as_deref(), Some(std::path::Path::new("c.toml")));
        assert!(parse(&["nope"]).is_err());
    }

    #[test]
    fn list() {
        let o = parse(&["list", "--app", "firefox", "--config", "c.toml"]).unwrap();
        assert!(o.config.is_some());
        assert_eq!(
            o.command,
            Some(Cmd::List {
                app: Some("firefox".into()),
                title: None,
                hidden: false,
                all: false,
                scratch: false,
                json: false
            })
        );
        let o = parse(&["list", "--json", "--title", "x y", "--all"]).unwrap();
        assert_eq!(
            o.command,
            Some(Cmd::List {
                app: None,
                title: Some("x y".into()),
                hidden: false,
                all: true,
                scratch: false,
                json: true
            })
        );
        assert!(parse(&["list", "--archived", "--all"]).is_err());
        assert!(matches!(
            parse(&["list", "--hidden"]).unwrap().command,
            Some(Cmd::List { hidden: true, .. })
        ));
        assert_eq!(parse(&["path"]).unwrap().command, Some(Cmd::Path));
        assert!(parse(&["path", "x"]).is_err());
    }

    #[test]
    fn new_and_focus() {
        let o = parse(&["new", "--global", "--color", "pink", "--text", "-"]).unwrap();
        assert_eq!(
            o.command,
            Some(Cmd::New {
                global: true,
                window: false,
                color: Some("pink".into()),
                title: None,
                text: Some("-".into()),
                due: None,
            })
        );
        let o = parse(&["focus"]).unwrap();
        assert_eq!(
            o.command,
            Some(Cmd::Focus {
                note: None,
                next: false,
                prev: false
            })
        );
        let o = parse(&["focus", "work/release.md"]).unwrap();
        assert_eq!(
            o.command,
            Some(Cmd::Focus {
                note: Some("work/release.md".into()),
                next: false,
                prev: false
            })
        );
        assert!(parse(&["focus", "a", "b"]).is_err());
        assert!(matches!(
            parse(&["focus", "--next"]).unwrap().command,
            Some(Cmd::Focus {
                note: None,
                next: true,
                prev: false
            })
        ));
        assert!(matches!(
            parse(&["focus", "--prev"]).unwrap().command,
            Some(Cmd::Focus {
                note: None,
                next: false,
                prev: true
            })
        ));
        assert!(parse(&["focus", "--next", "--prev"]).is_err());
        assert!(parse(&["focus", "--next", "groceries"]).is_err());
    }

    #[test]
    fn scratch_commands() {
        assert!(matches!(
            parse(&["new", "--window"]).unwrap().command,
            Some(Cmd::New { window: true, .. })
        ));
        assert!(parse(&["new", "--global", "--window"]).is_err());
        assert!(matches!(
            parse(&["list", "--scratch", "--json"]).unwrap().command,
            Some(Cmd::List {
                scratch: true,
                json: true,
                ..
            })
        ));
        assert!(parse(&["list", "--scratch", "--app", "foot"]).is_err());
        assert_eq!(
            parse(&["keep", "terminal/scratch.md"]).unwrap().command,
            Some(Cmd::Keep {
                note: "terminal/scratch.md".into()
            })
        );
    }

    #[test]
    fn hide_show_prune() {
        let o = parse(&["archive", "groceries"]).unwrap();
        assert_eq!(
            o.command,
            Some(Cmd::Hide {
                note: "groceries".into()
            })
        );
        assert!(parse(&["archive"]).is_err());
        // The old names still work.
        assert_eq!(parse(&["hide", "groceries"]).unwrap().command, o.command);
        let o = parse(&["unarchive", "--focus", "groceries"]).unwrap();
        assert_eq!(
            o.command,
            Some(Cmd::Show {
                focus: true,
                note: "groceries".into()
            })
        );
        assert_eq!(
            parse(&["show", "--focus", "groceries"]).unwrap().command,
            o.command
        );
        assert_eq!(parse(&["prune"]).unwrap().command, Some(Cmd::Prune));
    }

    #[test]
    fn desktop_command() {
        assert_eq!(
            parse(&["desktop", "groceries"]).unwrap().command,
            Some(Cmd::Desktop {
                off: false,
                note: "groceries".into()
            })
        );
        assert_eq!(
            parse(&["desktop", "--off", "groceries"]).unwrap().command,
            Some(Cmd::Desktop {
                off: true,
                note: "groceries".into()
            })
        );
        assert!(parse(&["desktop"]).is_err());
    }

    #[test]
    fn outputs_command() {
        assert_eq!(parse(&["outputs"]).unwrap().command, Some(Cmd::Outputs));
        let o = parse(&["outputs", "--config", "c.toml"]).unwrap();
        assert_eq!(o.command, Some(Cmd::Outputs));
        assert!(o.config.is_some());
        assert!(parse(&["outputs", "--output", "DP-1"]).is_err());
    }

    #[test]
    fn zoom_command() {
        assert_eq!(
            parse(&["zoom"]).unwrap().command,
            Some(Cmd::Zoom { note: None })
        );
        assert_eq!(
            parse(&["zoom", "groceries"]).unwrap().command,
            Some(Cmd::Zoom {
                note: Some("groceries".into())
            })
        );
        assert!(parse(&["zoom", "a", "b"]).is_err());
    }

    #[test]
    fn screenshot_command() {
        assert_eq!(
            parse(&["screenshot"]).unwrap().command,
            Some(Cmd::Screenshot {
                note: None,
                new: false
            })
        );
        assert_eq!(
            parse(&["screenshot", "--new"]).unwrap().command,
            Some(Cmd::Screenshot {
                note: None,
                new: true
            })
        );
        assert_eq!(
            parse(&["screenshot", "groceries"]).unwrap().command,
            Some(Cmd::Screenshot {
                note: Some("groceries".into()),
                new: false
            })
        );
        assert!(parse(&["screenshot", "groceries", "--new"]).is_err());
    }

    #[test]
    fn due_commands() {
        let o = parse(&["new", "--due", "+2h", "--title", "Call"]).unwrap();
        assert!(matches!(
            o.command,
            Some(Cmd::New { due: Some(ref d), .. }) if d == "+2h"
        ));
        assert_eq!(
            parse(&["due", "groceries", "tomorrow"]).unwrap().command,
            Some(Cmd::Due {
                note: "groceries".into(),
                when: "tomorrow".into()
            })
        );
        assert_eq!(
            parse(&["due", "groceries", "none"]).unwrap().command,
            Some(Cmd::Due {
                note: "groceries".into(),
                when: "none".into()
            })
        );
        assert!(parse(&["due", "groceries"]).is_err());
        assert!(parse(&["due"]).is_err());
    }
}
