//! Screenshots onto notes: wl-shell-ui's screenshot (every output
//! captured once, frozen, with an overlay on each to select an area on),
//! for a note. The selection is handed to the program, which saves it
//! with the notes and links it onto a note (app.rs: hiding the column,
//! saving, linking).

use wl_shell_core::Core;
use wl_shell_ui::screenshot::{self, Options};

pub use wl_shell_ui::screenshot::{Outcome, Phase, png};

use crate::app::WlNote;
use crate::column::Fonts;

/// Where the screenshot goes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    /// Onto this note.
    Note(String),
    /// Onto a new note, for this app (None: global).
    New(Option<String>),
}

pub type Screenshot = screenshot::Screenshot<WlNote, Target>;

/// One to take for `target`, starting with the column going away.
pub fn new(core: &Core<WlNote>, target: Target, fonts: Fonts) -> Result<Screenshot, String> {
    let options = Options {
        namespace: "wl-note-screenshot".into(),
        ok: "✓ Add to note".into(),
    };
    Screenshot::new(core, target, options, fonts)
}
