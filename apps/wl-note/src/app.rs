//! The program: the config, the notes, their arrangement and the context,
//! and the columns showing them.
//!
//! - **Notes.** The notes directory is read into an `Index` and watched
//!   with inotify, the whole tree (`watch_tree`). Any event rescans it
//!   (only changed files are read again), after the loop's dispatch, so a
//!   burst of events is one rescan.
//! - **The arrangement** (the order and the hidden notes) is kept in the
//!   state files (`wl_shell_notes::state`), watched too, so editing them
//!   by hand or with `wl-note hide` shows at once. Renames inside the
//!   notes directory (a file manager, `git mv`) move their entries, so a
//!   renamed note keeps its place; an open note follows its file. Nothing
//!   here rewrites a note to arrange it.
//! - **Context.** The window the notes follow: the most recently focused
//!   open window, from the `mru-event-stream`. Focus on anything else
//!   (wl-note's own surfaces, the dock, a launcher: layer surfaces, which
//!   the stream doesn't report) changes nothing, so clicking a note never
//!   takes it away. Title changes count, and a new context only shows
//!   once it held for `settle` (context.rs). When the context's window
//!   closes, the most recent one left takes over. Without a stream, only
//!   global notes show.
//! - **Outputs.** `output` says where the columns are (column.rs): on the
//!   outputs a pattern matches (else the first enabled one), on every
//!   output (`all`), or on the context's (`focused`, from the
//!   `output-event-stream`; without it, the first). `[outputs.<pattern>]`
//!   tables disable outputs and set their `edge` and `layer`; a disabled
//!   output has no column (outputs.rs). Following the focus, the column
//!   slides away on the old output and in on the new one, but not while a
//!   note is open in it: the user put it there. One note is open at a
//!   time, on any output.
//! - **The columns** follow the pointer by themselves; they ask for the
//!   rest (`Act`): opening and closing notes, toggling a checkbox,
//!   retitling, pinning and unpinning (written to the file, which inotify
//!   brings back), hiding and reordering (written to the state), opening a
//!   link or a file (`files.open-command`) or the note (`editor.command`), and
//!   making a note. An open note stays in its column whatever the context
//!   does, where it was, until it is closed.
//! - **The socket.** `wl-note new` and `wl-note focus` come over it
//!   (ipc.rs). A new note is attached to the context's app (or global),
//!   written at once, put at the end of the order, and opened in the
//!   editor if it has no text yet, else opened. A note opened by name is
//!   shown again if hidden, and shows even if it doesn't belong to the
//!   context, until it is closed.
//! - **Due notes.** A note with a `due` that has passed is overdue: its
//!   marker and margin turn `appearance.overdue`, and with
//!   `due.everywhere` it shows in the global group wherever the context
//!   is. One timer (alarm.rs, on the real-time clock) is armed for the
//!   earliest `due` still to come among the notes, and armed again
//!   whenever the notes change; when it fires, the notes are shown again,
//!   and the ones that just turned overdue pulse. Nothing runs between.
//! - **Drawers.** The Hidden button of the `+` row opens a drawer (the
//!   column's, drawer.rs) listing the hidden notes: every one of them is
//!   handed over (`drawer_entries`), each saying whether it belongs to the
//!   context, and the drawer decides what shows. It is handed them again
//!   whenever the notes are shown again. Picking one takes it out of the
//!   `hidden` file, which is all that is written. The Due button's drawer
//!   lists the notes with a `due` (overdue first, hidden ones dimmed);
//!   its ✓ clears the `due`. The Templates button's drawer lists the
//!   files of `.templates` (an `Index` of their own, watched with its
//!   own `watch_tree`): picking one writes a new note from it
//!   (template.rs), and so does a file drop on one.
//! - **Fonts on the main thread**, for the open note's editable title,
//!   are loaded on a thread of their own at the start.
//! - **Screenshots** (select.rs): the camera on an open note's bar or on
//!   a shelf, the `+` row's Screenshot button and `wl-note screenshot`.
//!   The columns hide (`Column::stow`) and, once that is on screen (their
//!   frame callbacks), every output is captured once; overlays show the
//!   frozen frames to select on. The selection is encoded as a PNG on a
//!   thread of its own, saved in `.files/` like a dropped image, and
//!   linked onto its note (or a new one); then the columns come back as
//!   they were.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant};

use smithay_client_toolkit::seat::keyboard::KeyEvent;
use smithay_client_toolkit::seat::pointer::PointerEvent;
use smithay_client_toolkit::shell::wlr_layer::{LayerSurface, LayerSurfaceConfigure};
use wayland_client::protocol::{
    wl_data_device_manager::DndAction, wl_output::WlOutput, wl_surface::WlSurface,
};
use wayland_protocols::ext::foreign_toplevel_list::v1::client::ext_foreign_toplevel_handle_v1::ExtForeignToplevelHandleV1;
use wl_shell_config::{Reloader, TreeEvent};
use wl_shell_core::capture::{Capture, CaptureEvent, CaptureId};
use wl_shell_core::globals::Globals;
use wl_shell_core::reexports::calloop::generic::Generic;
use wl_shell_core::reexports::calloop::{Interest, Mode, PostAction, RegistrationToken, channel};
use wl_shell_core::spawn::{self, Output};
use wl_shell_core::stream::{Hooks, LineStream};
use wl_shell_core::{Core, Program, Shell};
use wl_shell_daemon::{Incoming, Listener, Reply};
use wl_shell_log::warn;
use wl_shell_notes::due::{self, Local};
use wl_shell_notes::{Index, Note, State, Window, index::Entry, state, toml_edit};
use wl_shell_render::text::Text;
use wl_shell_render::worker::{Assets, Done};

use crate::alarm::{Alarm, Wake};
use crate::column::{Act, Column, DueShown, FileLink, FileTarget, Fonts, Pin, Shown, Style, Timer};
use crate::config::{self, ColumnLayout, Config, OnClose};
use crate::context::{Proposal, Settle};
use crate::deck::{self, Group, Item, Look};
use crate::draft::{Draft, SaveBody, read_note, save_body};
use crate::drawer::{self, Entry as DrawerEntry};
use crate::ipc::{self, NewNote, NoteRequest};
use crate::markdown::{self, Content};
use crate::outputs::{self, Whereabouts};
use crate::papers::Papers;
use crate::row::{self, Available, Button};
use crate::select::{Outcome, Phase, Screenshot, Target as ShotTarget};
use crate::{bar, complete, create, files, find, list, reorder, scratch, select, stash, template};

/// Windows whose output is remembered at most: the stream may report
/// windows the toplevel list never announces, so not all are forgotten.
const MAX_PLACED: usize = 4096;
/// How long a screenshot waits for the column to be out of the way (its
/// frame callback), and for the outputs' frames.
const SHOT_HIDE_WAIT: Duration = Duration::from_millis(300);
const SHOT_CAPTURE_WAIT: Duration = Duration::from_secs(3);
/// Recheck visible stashes for files outside the notes directory's watch.
const STASH_REFRESH: Duration = Duration::from_secs(1);

/// The window the notes follow.
#[derive(Clone, Debug, PartialEq)]
struct Ctx {
    window: Window,
    /// Its ext identifier, for the output it is on.
    id: String,
}

/// An output a column goes on, and its layout there.
struct Target {
    output: WlOutput,
    /// The output's key, which names its column.
    key: String,
    /// Its connector name, if it has one.
    connector: Option<String>,
    scale: i32,
    layout: ColumnLayout,
}

/// A drag over a column that wl-note takes.
struct FileOffer {
    surface: WlSurface,
    at: (f64, f64),
    local: bool,
    /// The types to read, best first (`files::readable`).
    mimes: Vec<String>,
}

struct FileDrop {
    surface: WlSurface,
    dir: PathBuf,
    target: FileTarget,
    app: Option<String>,
    window: Option<Ctx>,
}

struct PasteNote {
    surface: WlSurface,
    dir: PathBuf,
    target: PasteTarget,
    /// The types still to read if this one brings nothing.
    rest: Vec<String>,
    /// A web URL to take if no image comes (`files::read`).
    fallback: Option<files::Dropped>,
}

enum PasteTarget {
    New(Option<String>),
    Edit(u64),
}

fn clipboard_mimes(core: &Core<WlNote>) -> Vec<String> {
    files::readable(&core.selection_mime_types())
}

enum Removal {
    Hide(PathBuf),
    Trash(Trash),
}

struct Trash {
    path: PathBuf,
    identity: (u64, u64),
    command: String,
}

struct PendingStashRemoval {
    note: PathBuf,
    root: PathBuf,
    deadline: Instant,
    removal: stash::Removal,
    owned: Vec<Trash>,
}

impl Trash {
    fn new(path: PathBuf, template: &str) -> std::io::Result<Self> {
        if !spawn::uses(template, "paths") {
            return Err(std::io::Error::other("expected {paths}"));
        }
        let identity = Self::identity(&path)?;
        // A standalone shell argument also works for non-UTF-8 paths.
        let command = spawn::fill(template, &[("paths", "\"$1\"")]);
        Ok(Self {
            path,
            identity,
            command,
        })
    }

    fn identity(path: &Path) -> std::io::Result<(u64, u64)> {
        use std::os::unix::fs::MetadataExt;
        let meta = std::fs::symlink_metadata(path)?;
        Ok((meta.dev(), meta.ino()))
    }

    fn spawn(&self) -> std::io::Result<std::process::Child> {
        if Self::identity(&self.path)? != self.identity {
            return Err(std::io::Error::other(
                "file was replaced while waiting to trash it",
            ));
        }
        std::process::Command::new("sh")
            .args(["-c", &self.command, "wl-note-trash"])
            .arg(&self.path)
            .stdin(std::process::Stdio::null())
            .spawn()
    }
}

fn trash_status(status: std::process::ExitStatus) -> std::io::Result<()> {
    if status.success() {
        Ok(())
    } else {
        Err(std::io::Error::other(status.to_string()))
    }
}

pub struct WlNote {
    /// The config, reloaded when its file changes.
    reloader: Reloader<Config>,
    /// The config in use.
    config: Config,
    /// The config file was touched since it was last read.
    config_touched: bool,
    index: Index,
    scratch: Option<Index>,
    scratch_touched: bool,
    /// Closed window directories and their last live metadata, if seen.
    scratch_closed: HashMap<String, Option<Window>>,
    /// The settled context may still refer to a just-closed window.
    scratch_dead_context: Option<String>,
    /// Something in the notes directory changed since the last scan.
    notes_touched: bool,
    /// The notes directory's watch.
    tree: Option<RegistrationToken>,
    /// The templates (`.templates` in the notes directory), as notes of
    /// their own, and their watch.
    templates: Index,
    templates_touched: bool,
    templates_tree: Option<RegistrationToken>,
    /// Renames in the notes directory not followed yet, as (from, to).
    moves: Vec<(PathBuf, PathBuf)>,
    /// Notes with a Move to Trash command in flight (absolute paths).
    trash_pending: HashSet<PathBuf>,
    undo: row::Undo<Removal>,
    undo_timer: Option<RegistrationToken>,
    stash_removals: HashMap<u64, PendingStashRemoval>,
    next_stash_removal: u64,
    /// The order and the hidden notes.
    state: State,
    /// Where they are kept; None: nowhere (no `$HOME`), so only for now.
    state_dir: Option<PathBuf>,
    /// The state files were touched since they were last read.
    state_touched: bool,
    /// The worker, started with the program.
    assets: Option<Rc<Assets>>,
    papers: Option<Rc<RefCell<Papers>>>,
    /// The columns: those shown, and those retiring.
    columns: Vec<Column>,
    stash_timer: bool,
    file_offer: Option<FileOffer>,
    file_drop_serial: u64,
    save_timer: Option<RegistrationToken>,
    /// Drafts whose surfaces were forcibly removed, keyed by absolute path.
    detached_drafts: HashMap<PathBuf, Draft>,
    /// The outputs, the config or the context's output changed since the
    /// columns were placed.
    outputs_dirty: bool,
    /// The window the notes follow; None: only global notes.
    context: Settle<Option<Ctx>>,
    /// When a pending context is due, and the timer that checks.
    settle_timer: Option<(Instant, RegistrationToken)>,
    /// Warned that there is no `mru-event-stream`.
    warned_stream: bool,
    /// Warned that no output is enabled for a column.
    warned_no_output: bool,
    /// The `output-event-stream`, for `output = "focused"`.
    output_stream: LineStream<Self>,
    /// Which output each window is on, by ID, as the stream says.
    window_outputs: HashMap<String, String>,
    /// The notes shown may have changed.
    dirty: bool,
    /// Sheets may have been replaced: destroy the ones no longer shown.
    trim: bool,
    /// The socket `new` and `focus` come over; None if it couldn't be
    /// bound.
    listener: Option<Listener<NoteRequest>>,
    /// The columns' open notes when the notes were last shown: once one
    /// closes, the notes are shown again (it may not belong to the
    /// context), and the columns may move.
    last_open: Vec<Option<String>>,
    /// Fonts for the main thread, once loaded.
    fonts: Fonts,
    /// The timer for the next due note.
    alarm: Option<Alarm>,
    /// The notes changed since the alarm was last armed.
    alarm_stale: bool,
    /// The screenshot being taken (select.rs).
    screenshot: Option<Screenshot>,
}

impl WlNote {
    /// Read the config (`explicit`, or the default file).
    pub fn new(explicit: Option<PathBuf>) -> Result<Self, String> {
        let reloader = Reloader::<Config>::load(explicit).map_err(|e| format!("config: {e}"))?;
        let config = reloader.config().clone();
        Ok(Self {
            index: Index::new(config.notes_dir()),
            templates: Index::new(template::dir(&config.notes_dir())),
            templates_touched: false,
            templates_tree: None,
            scratch: None,
            scratch_touched: false,
            scratch_closed: HashMap::new(),
            scratch_dead_context: None,
            config,
            reloader,
            config_touched: false,
            notes_touched: false,
            tree: None,
            moves: Vec::new(),
            trash_pending: HashSet::new(),
            undo: row::Undo::new(),
            undo_timer: None,
            stash_removals: HashMap::new(),
            next_stash_removal: 0,
            state: State::default(),
            state_dir: None,
            state_touched: false,
            assets: None,
            papers: None,
            columns: Vec::new(),
            stash_timer: false,
            file_offer: None,
            file_drop_serial: 0,
            save_timer: None,
            detached_drafts: HashMap::new(),
            outputs_dirty: true,
            context: Settle::new(None),
            settle_timer: None,
            warned_stream: false,
            warned_no_output: false,
            output_stream: LineStream::new(
                "output-event-stream",
                Hooks {
                    locate: |shell: &mut Shell<Self>| &mut shell.program.output_stream,
                    line: |shell, line| shell.program.output_line(line),
                    changed: |shell| shell.program.outputs_dirty = true,
                },
            ),
            window_outputs: HashMap::new(),
            dirty: true,
            trim: false,
            listener: None,
            last_open: Vec::new(),
            fonts: Rc::new(RefCell::new(None)),
            alarm: None,
            alarm_stale: true,
            screenshot: None,
        })
    }

    /// Connected, with the window list and the outputs received: start the
    /// worker and the streams, read and watch the notes and their state,
    /// and show them.
    pub fn started(&mut self, core: &mut Core<Self>) -> Result<(), String> {
        self.reloader
            .refresh(&core.loop_handle, &mut |m| warn!("{m}"));
        self.config = self.reloader.config().clone();
        self.start_worker(core)?;
        self.load_fonts(core);
        self.watch_config(core);
        self.open_state(core);
        self.open_notes(core);
        self.open_scratch(core);
        self.open_alarm(core);
        self.use_stream(core);
        self.use_output_stream(core);
        // The first context shows at once.
        self.context.set(Self::candidate(core, None));
        match Listener::bind(core) {
            Ok(listener) => self.listener = Some(listener),
            Err(e) => warn!("no `new` or `focus` from the command line: {e}"),
        }
        self.after_dispatch(core);
        Ok(())
    }

    /// Start the timer for due notes. Without it, notes still turn
    /// overdue, but only when something else shows them again.
    fn open_alarm(&mut self, core: &Core<Self>) {
        let alarm = match Alarm::new() {
            Ok(alarm) => alarm,
            Err(e) => return warn!("no timer for due notes: {e}"),
        };
        let source = Generic::new(alarm.clone(), Interest::READ, Mode::Level);
        let inserted = core
            .loop_handle
            .insert_source(source, |_, _, shell: &mut Shell<Self>| {
                let app = &mut shell.program;
                if let Some(alarm) = &app.alarm
                    && alarm.wake() != Wake::Nothing
                {
                    // A note fell due, or the clock was set.
                    app.alarm_stale = true;
                    app.dirty = true;
                }
                Ok(PostAction::Continue)
            });
        match inserted {
            Ok(_) => self.alarm = Some(alarm),
            Err(e) => warn!("no timer for due notes: {e}"),
        }
    }

    /// Arm the timer for the earliest due time to come, if the notes
    /// changed since.
    fn rearm_alarm(&mut self) {
        if !std::mem::take(&mut self.alarm_stale) {
            return;
        }
        let Some(alarm) = &self.alarm else {
            return;
        };
        let notes = self
            .index
            .iter()
            .chain(self.scratch.iter().flat_map(Index::iter));
        let next = due::next_due(notes.filter_map(|(_, e)| e.note.due()), &Local, due::now());
        if let Err(e) = alarm.set(next) {
            warn!("arming the timer for due notes: {e}");
        }
    }

    fn start_worker(&mut self, core: &Core<Self>) -> Result<(), String> {
        let (assets, results) =
            Assets::spawn().map_err(|e| format!("failed to start the worker: {e}"))?;
        core.loop_handle
            .insert_source(results, |event, _, shell: &mut Shell<Self>| {
                if let channel::Event::Msg(done) = event {
                    shell.program.worker_done(&shell.core, done);
                }
            })
            .map_err(|e| format!("failed to watch the worker: {e}"))?;
        let assets = Rc::new(assets);
        self.papers = Some(Rc::new(RefCell::new(Papers::new(assets.clone()))));
        self.assets = Some(assets);
        Ok(())
    }

    /// Load the fonts for the main thread on a thread of their own.
    fn load_fonts(&mut self, core: &Core<Self>) {
        let (send, fonts) = channel::channel::<Text>();
        let spawned = std::thread::Builder::new()
            .name("wl-note-fonts".into())
            .spawn(move || {
                let _ = send.send(Text::new());
            });
        if let Err(e) = spawned {
            return warn!("no fonts for titles: {e}");
        }
        let inserted =
            core.loop_handle
                .insert_source(fonts, |event, _, shell: &mut Shell<Self>| {
                    if let channel::Event::Msg(text) = event {
                        *shell.program.fonts.borrow_mut() = Some(text);
                        for column in &mut shell.program.columns {
                            column.fonts_ready();
                        }
                    }
                });
        if let Err(e) = inserted {
            warn!("no fonts for titles: {e}");
        }
    }

    /// Reload the config when its file changes. Without its directory,
    /// there is nothing to watch (and nothing to reload).
    fn watch_config(&mut self, core: &Core<Self>) {
        let Some(path) = self.reloader.path() else {
            return;
        };
        let watched =
            wl_shell_config::watch_file(&core.loop_handle, &path, |shell: &mut Shell<Self>| {
                shell.program.config_touched = true;
            });
        if let Err(e) = watched
            && e.kind() != std::io::ErrorKind::NotFound
        {
            warn!("not watching {}: {e}", path.display());
        }
    }

    /// Find the state directory (created if missing), and watch its
    /// files.
    fn open_state(&mut self, core: &Core<Self>) {
        let Some(dir) = state::dir() else {
            return warn!(
                "neither XDG_STATE_HOME nor HOME is set: the order and archive aren't kept"
            );
        };
        if let Err(e) = std::fs::create_dir_all(&dir) {
            warn!("{}: {e}", dir.display());
        }
        for name in [state::ORDER, state::HIDDEN] {
            let path = dir.join(name);
            let watched =
                wl_shell_config::watch_file(&core.loop_handle, &path, |shell: &mut Shell<Self>| {
                    shell.program.state_touched = true;
                });
            if let Err(e) = watched {
                warn!("not watching {}: {e}", path.display());
            }
        }
        self.state_dir = Some(dir);
        self.state_touched = true;
        self.reload_state();
    }

    /// Read the state files again, if they were touched. Notes hidden
    /// from elsewhere (`wl-note hide`) crumple too.
    fn reload_state(&mut self) {
        if !std::mem::take(&mut self.state_touched) {
            return;
        }
        let Some(dir) = &self.state_dir else {
            return;
        };
        let (state, errors) = State::load(dir);
        for e in errors {
            warn!("{e}");
        }
        if state != self.state {
            for p in state.hidden.paths() {
                if self.state.is_hidden(p) {
                    continue;
                }
                let key = p.to_string_lossy();
                for column in &mut self.columns {
                    column.crumple(&key);
                }
            }
            self.state = state;
            self.dirty = true;
        }
    }

    /// Write the order and/or the hidden file.
    fn save_state(&mut self, order: bool, hidden: bool) {
        let Some(dir) = &self.state_dir else {
            return;
        };
        if order && let Err(e) = self.state.save_order(dir) {
            warn!("{}: {e}", dir.join(state::ORDER).display());
        }
        if hidden && let Err(e) = self.state.save_hidden(dir) {
            warn!("{}: {e}", dir.join(state::HIDDEN).display());
        }
    }

    /// Read the notes directory (created if missing) and watch it.
    fn open_notes(&mut self, core: &mut Core<Self>) {
        if let Some(token) = self.tree.take() {
            core.loop_handle.remove(token);
        }
        self.moves.clear();
        let dir = self.config.notes_dir();
        if let Err(e) = std::fs::create_dir_all(&dir) {
            warn!("{}: {e}", dir.display());
        }
        let watched = wl_shell_config::watch_tree(
            &core.loop_handle,
            &dir,
            |shell: &mut Shell<Self>, events| shell.program.tree_events(events),
        );
        match watched {
            Ok(token) => self.tree = Some(token),
            Err(e) => warn!("not watching {}: {e}", dir.display()),
        }
        self.index = Index::new(dir);
        self.notes_touched = true;
        self.rescan(core);
        self.open_templates(core);
    }

    /// Read the templates directory (created if missing) and watch it.
    fn open_templates(&mut self, core: &Core<Self>) {
        if let Some(token) = self.templates_tree.take() {
            core.loop_handle.remove(token);
        }
        let dir = template::dir(self.index.dir());
        if let Err(e) = std::fs::create_dir_all(&dir) {
            warn!("{}: {e}", dir.display());
        }
        let watched =
            wl_shell_config::watch_tree(&core.loop_handle, &dir, |shell: &mut Shell<Self>, _| {
                shell.program.templates_touched = true
            });
        match watched {
            Ok(token) => self.templates_tree = Some(token),
            Err(e) => warn!("not watching {}: {e}", dir.display()),
        }
        self.templates = Index::new(dir);
        self.templates_touched = true;
        self.scan_templates();
    }

    /// Read the templates again, if they were touched.
    fn scan_templates(&mut self) {
        if !std::mem::take(&mut self.templates_touched) {
            return;
        }
        let changes = self.templates.scan();
        for e in &changes.errors {
            warn!("{e}");
        }
        for rel in changes.added.iter().chain(&changes.changed) {
            if let Some(e) = self.templates.get(rel)
                && let Some(error) = &e.note.error
            {
                warn!("template {}: {error}", rel.display());
            }
        }
        if !changes.is_empty() {
            // The Templates drawer, and the button.
            self.dirty = true;
        }
    }

    fn open_scratch(&mut self, core: &Core<Self>) {
        let Some(root) = self.state_dir.as_ref().map(|p| p.join("scratch")) else {
            return;
        };
        if let Err(e) = std::fs::create_dir_all(&root) {
            return warn!("{}: {e}", root.display());
        }
        match wl_shell_config::watch_tree(&core.loop_handle, &root, |shell: &mut Shell<Self>, _| {
            shell.program.scratch_touched = true;
        }) {
            Ok(_) => {}
            Err(e) => warn!("not watching {}: {e}", root.display()),
        }
        // Shell::connect completed the initial toplevel roundtrips before started().
        let live = core
            .toplevels()
            .into_iter()
            .filter(|(_, t)| !t.identifier.is_empty())
            .map(|(_, t)| scratch::directory(&t.identifier))
            .collect();
        match scratch::orphans(&root, &live) {
            Ok(gone) => self
                .scratch_closed
                .extend(gone.into_iter().map(|dir| (dir, None))),
            Err(e) => warn!("{}: {e}", root.display()),
        }
        self.scratch = Some(Index::new(root));
        self.scratch_touched = true;
    }

    fn scan_scratch(&mut self) {
        if !std::mem::take(&mut self.scratch_touched) {
            return;
        }
        let Some(index) = &mut self.scratch else {
            return;
        };
        let changes = index.scan();
        for e in &changes.errors {
            warn!("{e}");
        }
        if !changes.is_empty() {
            self.dirty = true;
            self.alarm_stale = true;
            self.observe_drafts();
        }
    }

    fn scratch_rel<'a>(&self, key: &'a Path) -> Option<&'a Path> {
        let rel = key.strip_prefix(self.scratch.as_ref()?.dir()).ok()?;
        scratch::owner(rel)?;
        Some(rel)
    }

    fn entry(&self, key: &Path) -> Option<&Entry> {
        if let Some(rel) = self.scratch_rel(key) {
            self.scratch.as_ref()?.get(rel)
        } else {
            self.index.get(key)
        }
    }

    fn scratch_context(&self) -> Option<&Ctx> {
        self.context
            .value()
            .as_ref()
            .filter(|c| !c.id.is_empty() && self.scratch_dead_context.as_ref() != Some(&c.id))
    }

    fn touch_note(&mut self, path: &Path) {
        if self.scratch_rel(path).is_some() {
            self.scratch_touched = true;
        } else {
            self.notes_touched = true;
        }
    }

    /// Process a closed window once, except for sheets and drafts still in use.
    fn retire_scratch(&mut self, core: &mut Core<Self>) {
        let Some(index) = &self.scratch else {
            return;
        };
        let root = index.dir().to_path_buf();
        let closed: Vec<_> = self.scratch_closed.keys().cloned().collect();
        for dir in closed {
            let paths: Vec<_> = scratch::notes(self.scratch.as_ref().unwrap(), &dir)
                .map(|p| root.join(p))
                .collect();
            let mut deferred = false;
            for path in paths {
                let key = path.to_string_lossy();
                if self
                    .columns
                    .iter()
                    .any(|c| c.open_key() == Some(&key) || c.dragged_file_note() == Some(&key))
                    || self.detached_drafts.contains_key(&path)
                    || matches!(self.undo.action(), Some(Removal::Trash(trash)) if trash.path == path)
                {
                    deferred = true;
                    continue;
                }
                if self.trash_pending.contains(&path) {
                    continue;
                }
                let result = match read_note(&path) {
                    Ok(None) => continue,
                    Ok(Some(text)) => {
                        let note = Note::parse(text);
                        match scratch::disposition(self.config.scratch.on_close, &note) {
                            OnClose::Delete => {
                                std::fs::remove_file(&path).map_err(|e| e.to_string())
                            }
                            OnClose::Trash => {
                                self.trash_note(core, &key);
                                Ok(())
                            }
                            OnClose::Keep => {
                                self.keep_scratch(core, &key, false, false).map(|_| ())
                            }
                        }
                    }
                    Err(e) => Err(e.to_string()),
                };
                if let Err(e) = result {
                    warn!("{}: {e}", path.display());
                }
                self.scratch_touched = true;
            }
            if !deferred {
                self.scratch_closed.remove(&dir);
                scratch::remove_empty(&root.join(&dir));
            }
        }
    }

    /// Something changed in the notes directory: rescan, and follow the
    /// renames of notes and directories (not those to other names, such
    /// as an editor's backup copy).
    fn tree_events(&mut self, events: Vec<TreeEvent>) {
        for e in events {
            if let TreeEvent::Moved { from, to, dir } = e
                && (dir || is_note(&to))
            {
                self.moves.push((from, to));
            }
        }
        self.notes_touched = true;
    }

    /// Read the notes directory again, and follow the renames in it.
    fn rescan(&mut self, core: &mut Core<Self>) {
        if !std::mem::take(&mut self.notes_touched) {
            return;
        }
        let changes = self.index.scan();
        for rel in &changes.removed {
            if self.trash_pending.contains(&self.index.dir().join(rel)) {
                let key = rel.to_string_lossy();
                for column in &mut self.columns {
                    column.crumple(&key);
                }
            }
        }
        for e in &changes.errors {
            warn!("{e}");
        }
        for rel in changes.added.iter().chain(&changes.changed) {
            if let Some(e) = self.index.get(rel)
                && let Some(error) = &e.note.error
            {
                warn!("{}: {error}", rel.display());
            }
        }
        if !changes.is_empty() {
            self.dirty = true;
            self.alarm_stale = true;
        }
        let moves = std::mem::take(&mut self.moves);
        let (mut order, mut hidden) = (false, false);
        for (from, to) in &moves {
            let (o, h) = self.state.rename(from, to);
            (order, hidden) = (order || o, hidden || h);
            if let Some(Removal::Hide(path)) = self.undo.action_mut()
                && let Ok(rest) = path.strip_prefix(from)
            {
                *path = if rest.as_os_str().is_empty() {
                    to.clone()
                } else {
                    to.join(rest)
                };
            }
            // An open note follows its file.
            for i in 0..self.columns.len() {
                let Some(open) = self.columns[i].open_key().map(PathBuf::from) else {
                    continue;
                };
                let Ok(rest) = open.strip_prefix(from) else {
                    continue;
                };
                let new = match rest.as_os_str().is_empty() {
                    true => to.clone(),
                    false => to.join(rest),
                };
                if self.index.get(&open).is_none() && self.index.get(&new).is_some() {
                    let key = new.to_string_lossy().into_owned();
                    self.columns[i].open(core, &key);
                    if let Some(draft) = &mut self.columns[i].draft {
                        draft.key = key;
                    }
                    self.dirty = true;
                }
            }
        }
        if !changes.is_empty() {
            self.observe_drafts();
        }
        if order || hidden {
            self.save_state(order, hidden);
            self.dirty = true;
        }
    }

    /// Run the `mru-event-stream`, if there is one.
    fn use_stream(&mut self, core: &mut Core<Self>) {
        let command = self.config.integration.mru_event_stream.as_deref();
        if command.is_none_or(|c| c.trim().is_empty()) && !self.warned_stream {
            warn!("no integration.mru-event-stream: only global notes are shown");
            self.warned_stream = true;
        }
        core.use_focus_stream(command);
    }

    /// Run the `output-event-stream`, if there is one and the column
    /// follows the focus.
    fn use_output_stream(&mut self, core: &Core<Self>) {
        let command = self
            .config
            .integration
            .output_event_stream
            .as_deref()
            .filter(|_| self.config.output == wl_shell_config::output::Mode::Focused);
        let handle = core.loop_handle.clone();
        self.output_stream.configure(command, &handle);
    }

    /// A line of the output stream: `<output> <id>`.
    fn output_line(&mut self, line: &str) {
        let Some((output, id)) = parse_output_line(line) else {
            return;
        };
        if self.window_outputs.get(id).is_some_and(|o| o == output) {
            return;
        }
        if self.window_outputs.len() >= MAX_PLACED && !self.window_outputs.contains_key(id) {
            self.window_outputs.clear();
        }
        self.window_outputs
            .insert(id.to_string(), output.to_string());
        if self.context.value().as_ref().is_some_and(|c| c.id == id) {
            self.outputs_dirty = true;
        }
    }

    /// After every event loop dispatch: follow config and notes changes,
    /// place the columns, and show the notes, once for however many
    /// events arrived.
    pub fn after_dispatch(&mut self, core: &mut Core<Self>) {
        let touched = std::mem::take(&mut self.config_touched);
        if (touched || self.reloader.scheme_changed())
            && (self.reloader).refresh(&core.loop_handle, &mut |m| warn!("{m}"))
        {
            self.config_changed(core);
        }
        // The state first, so renames follow what is on disk.
        self.reload_state();
        self.rescan(core);
        self.scan_scratch();
        self.scan_templates();
        self.serve(core);
        // A note kept open goes once it is closed, and the column may
        // follow the focus again.
        if self.open_keys() != self.last_open {
            self.dirty = true;
            self.outputs_dirty = true;
        }
        // A seat can disappear without delivering a source cancellation.
        if !core.dnd.dragging() {
            self.release_file_drag(core);
        }
        self.retire_scratch(core);
        self.scan_scratch();
        if std::mem::take(&mut self.outputs_dirty) {
            self.sync_columns(core);
        }
        self.advance_screenshot(core);
        self.rearm_alarm();
        if std::mem::take(&mut self.dirty) {
            self.show_notes();
        }
        self.rearm_stash_timer(core);
        self.update_row_availability(core);
        // Columns gone from their outputs, once their notes slid away.
        let before = self.columns.len();
        self.columns.retain(|c| !c.retired());
        if self.columns.len() != before {
            self.trim = true;
        }
        if std::mem::take(&mut self.trim) {
            if let Some(papers) = &self.papers {
                let shown: Vec<_> = self
                    .columns
                    .iter()
                    .flat_map(Column::shown_buffers)
                    .collect();
                papers.borrow_mut().trim(&shown);
            }
            for column in &mut self.columns {
                column.trim();
            }
        }
    }

    fn config_changed(&mut self, core: &mut Core<Self>) {
        let old = std::mem::replace(&mut self.config, self.reloader.config().clone());
        if let Some(papers) = &self.papers {
            papers.borrow_mut().clear();
        }
        if old.notes_dir() != self.config.notes_dir()
            || self.config.row.undo_time == 0
            || !self.config.row.buttons.contains(&Button::Undo)
        {
            self.flush_undo(core);
        }
        if old.notes_dir() != self.config.notes_dir() {
            self.remove_columns(core, |_| true);
            self.open_notes(core);
        }
        if old.integration.mru_event_stream != self.config.integration.mru_event_stream {
            self.warned_stream = false;
            self.use_stream(core);
            self.update_context(core, None);
        }
        self.use_output_stream(core);
        self.outputs_dirty = true;
        self.dirty = true;
        self.trim = true;
    }

    // -- the context ---------------------------------------------------------

    /// The window the notes should follow: the most recently focused one
    /// still open (leaving out `closed`, which is closing). None without
    /// a stream, or before any window was seen focused.
    fn candidate(core: &Core<Self>, closed: Option<&ExtForeignToplevelHandleV1>) -> Option<Ctx> {
        if !core.focus_stream.configured() {
            return None;
        }
        let open: Vec<_> = (core.toplevels().into_iter())
            .filter(|(h, _)| Some(h) != closed)
            .map(|(_, t)| t)
            .collect();
        let id = core
            .mru
            .most_recent(open.iter().map(|t| t.identifier.as_str()))?;
        let t = open.iter().find(|t| t.identifier == id)?;
        Some(Ctx {
            window: Window::new(&t.app_id, &t.title),
            id: t.identifier.clone(),
        })
    }

    /// The context's window.
    fn window(&self) -> Option<&Window> {
        self.context.value().as_ref().map(|c| &c.window)
    }

    /// The focus, the windows or a title changed: follow, once settled.
    fn update_context(&mut self, core: &Core<Self>, closed: Option<&ExtForeignToplevelHandleV1>) {
        let candidate = Self::candidate(core, closed);
        let settle = Duration::from_millis(self.config.integration.settle as u64);
        let p = self.context.propose(candidate, Instant::now(), settle);
        self.context_settled(core, p);
    }

    fn context_settled(&mut self, core: &Core<Self>, p: Proposal) {
        match p {
            Proposal::Same => self.cancel_settle(core),
            Proposal::Changed => {
                self.cancel_settle(core);
                self.scratch_dead_context = None;
                self.dirty = true;
                self.outputs_dirty = true;
            }
            Proposal::Wait(at) => {
                if self.settle_timer.as_ref().is_some_and(|(t, _)| *t == at) {
                    return;
                }
                self.cancel_settle(core);
                let after = at.saturating_duration_since(Instant::now());
                let timer = core.timer(after, |app: &mut Self, core| {
                    app.settle_timer = None;
                    let p = app.context.due(Instant::now());
                    app.context_settled(core, p);
                });
                match timer {
                    Ok(token) => self.settle_timer = Some((at, token)),
                    Err(e) => warn!("{e}"),
                }
            }
        }
    }

    fn cancel_settle(&mut self, core: &Core<Self>) {
        if let Some((_, token)) = self.settle_timer.take() {
            core.loop_handle.remove(token);
        }
    }

    // -- the columns ---------------------------------------------------------

    /// The output the context's window is on, if the stream said.
    fn context_output(&self) -> Option<&str> {
        if !self.output_stream.running() {
            return None;
        }
        let id = &self.context.value().as_ref()?.id;
        self.window_outputs.get(id).map(String::as_str)
    }

    /// The outputs the columns go on, with their layouts (see the module's
    /// comment).
    fn targets(&self, core: &Core<Self>) -> Vec<Target> {
        let list = core.outputs();
        let idents: Vec<_> = list.iter().map(|o| config::ident(&o.ident)).collect();
        let unmatched = self.config.output.unmatched(&idents);
        let layouts: Vec<Option<ColumnLayout>> = (idents.iter())
            .map(|ident| self.config.column(ident, unmatched))
            .collect();
        let enabled: Vec<bool> = layouts.iter().map(Option::is_some).collect();
        let index = |output: &WlOutput| list.iter().position(|o| o.wl == *output);
        let current = self.columns.iter().find(|c| !c.retiring);
        // An open note, a drawer or a dragged file keep the column where
        // it is.
        let held = current.filter(|c| {
            c.open_key().is_some() || c.drawer_kind().is_some() || c.dragged_file_note().is_some()
        });
        let at = Whereabouts {
            held: held.and_then(|c| index(&c.output)),
            context: self.context_output().and_then(|connector| {
                list.iter()
                    .position(|o| o.ident.name.as_deref() == Some(connector))
            }),
            current: current.and_then(|c| index(&c.output)),
        };
        let rule = outputs::rule(&self.config.output, unmatched);
        outputs::pick(rule, &enabled, at)
            .into_iter()
            .filter_map(|i| {
                let o = &list[i];
                Some(Target {
                    output: o.wl.clone(),
                    key: o.key.clone(),
                    connector: o.ident.name.clone(),
                    scale: o.scale,
                    layout: layouts[i]?,
                })
            })
            .collect()
    }

    /// Create, restyle, move or retire the columns to match the outputs,
    /// the config and the context.
    fn sync_columns(&mut self, core: &mut Core<Self>) {
        let (Some(papers), Some(assets)) = (self.papers.clone(), self.assets.clone()) else {
            return; // not started yet
        };
        let targets = self.targets(core);
        if targets.is_empty() && !core.outputs().is_empty() {
            if !std::mem::replace(&mut self.warned_no_output, true) {
                warn!("no enabled output: no notes are shown (see `wl-note outputs`)");
            }
        } else {
            self.warned_no_output = false;
        }
        let styles: Vec<Style> = (targets.iter())
            .map(|t| Style::new(&self.config, t.layout))
            .collect();
        let target_of =
            |c: &Column| (targets.iter()).position(|t| t.output == c.output && t.key == c.name);
        // A new edge or layer takes new surfaces.
        self.remove_columns(core, |c| {
            target_of(c).is_some_and(|i| c.style().needs_new_surface(&styles[i]))
        });
        for column in &mut self.columns {
            match target_of(&*column) {
                Some(i) => {
                    if column.retiring {
                        column.retiring = false;
                        self.dirty = true;
                    }
                    column.set_style(styles[i].clone());
                    column.set_scale(targets[i].scale);
                }
                None if !column.retiring => {
                    // Its notes slide away; it goes once they are gone.
                    if column.draft.as_ref().is_some_and(Draft::dirty) {
                        continue;
                    }
                    if column.dragged_file_note().is_some() {
                        continue;
                    }
                    column.close();
                    column.retiring = true;
                    column.cancel_row_timer(core);
                    column.set_notes(Vec::new());
                }
                None => {}
            }
        }
        for (target, style) in targets.iter().zip(&styles) {
            if self
                .columns
                .iter()
                .any(|c| c.output == target.output && c.name == target.key)
            {
                continue;
            }
            let column = Column::new(
                core,
                target.output.clone(),
                target.key.clone(),
                target.connector.clone(),
                target.scale,
                style.clone(),
                papers.clone(),
                assets.clone(),
                self.fonts.clone(),
            );
            match column {
                Ok(column) => {
                    self.columns.push(column);
                    self.dirty = true;
                }
                Err(e) => warn!("failed to create a column: {e}"),
            }
        }
    }

    /// The column whose surface is `surface`.
    fn column_at(&self, surface: &WlSurface) -> Option<usize> {
        self.columns.iter().position(|c| c.surface() == surface)
    }

    /// The column the CLI's notes open in: the one on the context's
    /// output, else the first shown.
    fn main_column(&self) -> Option<usize> {
        let shown = |c: &Column| !c.retiring;
        let output = self.context_output();
        (self.columns.iter())
            .position(|c| shown(c) && output.is_some_and(|o| c.connector.as_deref() == Some(o)))
            .or_else(|| self.columns.iter().position(shown))
    }

    /// The columns' open notes.
    fn open_keys(&self) -> Vec<Option<String>> {
        (self.columns.iter())
            .filter(|c| !c.retiring)
            .map(|c| {
                // A drawer counts as open, too.
                (c.open_key().map(String::from))
                    .or_else(|| c.drawer_kind().map(|k| format!("\0{}", k.label())))
            })
            .collect()
    }

    /// Read the stash in frontmatter order, leaving out missing paths
    /// without changing the note. `join` also accepts absolute paths.
    fn stash_files(dir: &Path, paths: &[PathBuf]) -> Vec<FileLink> {
        paths
            .iter()
            .map(|p| FileLink::in_stash(dir, p))
            .filter(|f| f.exists)
            .collect()
    }

    /// Keep the original paths available even when every file is missing.
    fn visible_stashes(&self) -> impl Iterator<Item = (&Path, &[PathBuf], &[FileLink])> {
        self.columns
            .iter()
            .filter(|c| !c.retiring)
            .flat_map(move |column| {
                column.visible_files().filter_map(move |(key, dir, shown)| {
                    let note = self.entry(Path::new(key)).map(|e| &e.note).or_else(|| {
                        column
                            .draft
                            .as_ref()
                            .filter(|d| d.key == key)
                            .map(Draft::base)
                    })?;
                    (!note.meta.files.is_empty()).then_some((
                        dir,
                        note.meta.files.as_slice(),
                        shown,
                    ))
                })
            })
    }

    fn rearm_stash_timer(&mut self, core: &Core<Self>) {
        if self.stash_timer || self.visible_stashes().next().is_none() {
            return;
        }
        match core.timer(STASH_REFRESH, |app, _| {
            app.stash_timer = false;
            let changed = app
                .visible_stashes()
                .any(|(dir, paths, shown)| Self::stash_files(dir, paths).as_slice() != shown);
            app.dirty |= changed;
        }) {
            Ok(_) => self.stash_timer = true,
            Err(e) => warn!("stash refresh: {e}"),
        }
    }

    /// What the column shows of the note `path`.
    fn shown(
        &self,
        path: &Path,
        window: Option<&Window>,
        fallback: Option<&Note>,
    ) -> Option<Shown> {
        let note = self.entry(path).map(|e| &e.note).or(fallback)?;
        if self.trash_pending.contains(&self.index.dir().join(path))
            || matches!(self.undo.action(), Some(Removal::Trash(trash)) if trash.path == self.index.dir().join(path))
        {
            return None;
        }
        let key = path.to_string_lossy().into_owned();
        let scratch = self.scratch_rel(path).is_some();
        let now = due::now();
        let due = note.due();
        let overdue = due.is_some_and(|d| d.overdue(&Local, now));
        let color = note
            .meta
            .color
            .as_ref()
            .or_else(|| scratch.then_some(&self.config.scratch.color));
        let look = Look {
            color: self.config.paper_color(color),
            tilt: deck::tilt(&key, self.config.sheet.tilt),
            accent: overdue.then(|| self.config.overdue_color()),
        };
        let dir = self.path(&key);
        let dir = dir.parent().unwrap_or(self.index.dir()).to_path_buf();
        let files = Self::stash_files(&dir, &note.meta.files);
        let stash_undo = self.stash_undo(&self.path(&key));
        let content = Content::of_note(note, &list::name(path));
        // The pictures' files, so their sizes are known by the time the
        // note opens.
        let images = match self.config.sheet.images {
            true => (markdown::image_blocks(note.body()).iter())
                .filter_map(|b| markdown::image_path(&b.dest, &dir))
                .map(FileLink::of)
                .collect(),
            false => Vec::new(),
        };
        let (group, pin, cross) = if scratch {
            let valid = note.error.is_none();
            (
                Group::Scratch,
                if valid { Pin::Keep } else { Pin::Locked },
                valid,
            )
        } else {
            let pin = pin_state(note, window);
            // Overdue, and shown where it doesn't belong (`due.everywhere`).
            let elsewhere = self.config.due.everywhere && overdue && !note.matches(window);
            let group = if note.global() || elsewhere {
                Group::Global
            } else {
                Group::Window
            };
            let cross = matches!(
                (group, &pin),
                (Group::Global, Pin::Unpinned(_))
                    | (Group::Window, Pin::Pinned { global_after: true })
            );
            (group, pin, cross)
        };
        Some(Shown {
            item: Item {
                key,
                look,
                group,
                cross,
            },
            content: Rc::new(content),
            text: self.config.text_color(color),
            files,
            stash_undo,
            images,
            dir,
            pin,
            color: color.copied().unwrap_or(self.config.sheet.default_color),
            due: due.map(|d| DueShown {
                label: d.label(&Local, now),
                overdue,
            }),
        })
    }

    /// Show the context's notes in every column, and each one's open
    /// note where it was.
    fn show_notes(&mut self) {
        let window = self.window().cloned();
        let window = window.as_ref();
        let (everywhere, now) = (self.config.due.everywhere, due::now());
        let wanted = |note: &Note| {
            note.matches(window)
                || (everywhere && note.due().is_some_and(|d| d.overdue(&Local, now)))
        };
        let mut paths: Vec<PathBuf> = (self.state.shown_where(&self.index, wanted).into_iter())
            .map(Path::to_path_buf)
            .collect();
        if let (Some(index), Some(c)) = (&self.scratch, self.scratch_context()) {
            paths.extend(
                scratch::notes(index, &scratch::directory(&c.id)).map(|p| index.dir().join(p)),
            );
        }
        let mut lists = Vec::new();
        for column in &self.columns {
            if column.retiring {
                lists.push(None);
                continue;
            }
            let mut mine = paths.clone();
            for key in [column.open_key(), column.dragged_file_note()]
                .into_iter()
                .flatten()
            {
                let path = PathBuf::from(key);
                if !mine.contains(&path)
                    && ((self.entry(&path).is_some() && !self.state.is_hidden(&path))
                        || column
                            .draft
                            .as_ref()
                            .is_some_and(|d| d.key == key && d.dirty()))
                {
                    let at = column.keys().position(|k| k == key).unwrap_or(mine.len());
                    mine.insert(at.min(mine.len()), path);
                }
            }
            let notes = mine
                .iter()
                .filter_map(|p| {
                    let fallback = column
                        .draft
                        .as_ref()
                        .filter(|d| Path::new(&d.key) == p)
                        .map(Draft::base);
                    self.shown(p, window, fallback)
                })
                .collect();
            let linkable = column
                .open_key()
                .map(|key| self.linkable_notes(Path::new(key)));
            lists.push(Some((notes, linkable)));
        }
        for (column, notes) in self.columns.iter_mut().zip(lists) {
            if let Some((notes, linkable)) = notes {
                column.set_notes(notes);
                column.set_linkable_notes(linkable.unwrap_or_default());
            }
        }
        // The drawers list what they do now.
        let drawers: Vec<_> = (self.columns.iter().enumerate())
            .filter_map(|(i, c)| Some((i, c.drawer_kind()?)))
            .collect();
        for (i, kind) in drawers {
            let entries = self.drawer_entries(kind);
            self.columns[i].set_drawer_entries(kind, entries);
        }
        self.last_open = self.open_keys();
    }

    /// Whether the note at `path` (absolute) is being trashed: it is
    /// gone, even if its file isn't yet.
    fn trashing(&self, path: &Path) -> bool {
        self.trash_pending.contains(path)
            || matches!(self.undo.action(), Some(Removal::Trash(trash)) if trash.path == path)
    }

    fn linkable_notes(&self, open: &Path) -> Vec<complete::NoteTarget> {
        // Templates and window scratch notes have their own indices.
        let mut notes: Vec<_> = self
            .index
            .iter()
            .filter_map(|(rel, entry)| {
                let path = self.index.dir().join(rel);
                (rel != open && !self.trashing(&path)).then(|| {
                    complete::NoteTarget::new(
                        path,
                        &entry.note,
                        self.config.paper_color(entry.note.meta.color.as_ref()),
                        self.state.is_hidden(rel),
                        entry.modified(),
                    )
                })
            })
            .collect();
        notes.sort_by_key(|n| (std::cmp::Reverse(n.modified), n.hidden));
        notes
    }

    /// How many notes are hidden from this context, and how many
    /// anywhere (those still to be trashed aren't).
    fn hidden_counts(&self) -> (usize, usize) {
        let window = self.window();
        let hidden: Vec<bool> = (self.state.hidden.paths().iter())
            .filter_map(|rel| {
                let note = &self.index.get(rel)?.note;
                (!self.trashing(&self.index.dir().join(rel))).then(|| note.matches(window))
            })
            .collect();
        (hidden.iter().filter(|&&here| here).count(), hidden.len())
    }

    /// How many notes have a `due`, and how many of those are overdue
    /// (those still to be trashed aren't counted).
    fn due_counts(&self) -> (usize, usize) {
        let now = due::now();
        let dues: Vec<bool> = (self.index.iter())
            .filter_map(|(rel, e)| {
                let due = e.note.due()?;
                (!self.trashing(&self.index.dir().join(rel))).then(|| due.overdue(&Local, now))
            })
            .collect();
        (dues.len(), dues.iter().filter(|&&over| over).count())
    }

    /// What a drawer of `kind` can list: for the hidden notes, the one
    /// hidden last first; for the due ones, the overdue first, then the
    /// soonest (hidden ones too, dimmed); for the templates, by path.
    fn drawer_entries(&self, kind: drawer::Kind) -> Vec<DrawerEntry> {
        let window = self.window();
        let now = due::now();
        match kind {
            drawer::Kind::Hidden => (self.state.hidden.paths().iter().rev())
                .filter_map(|rel| {
                    let note = &self.index.get(rel)?.note;
                    if self.trashing(&self.index.dir().join(rel)) {
                        return None;
                    }
                    Some(DrawerEntry::of(
                        rel.to_string_lossy().into_owned(),
                        &list::name(rel),
                        note,
                        self.config.paper_color(note.meta.color.as_ref()),
                        note.matches(window),
                        note.due().is_some_and(|d| d.overdue(&Local, now)),
                    ))
                })
                .collect(),
            drawer::Kind::Due => {
                let mut entries: Vec<DrawerEntry> = (self.index.iter())
                    .filter_map(|(rel, e)| {
                        let due = e.note.due()?;
                        if self.trashing(&self.index.dir().join(rel)) {
                            return None;
                        }
                        let at = due.at(&Local);
                        Some(
                            DrawerEntry::of(
                                rel.to_string_lossy().into_owned(),
                                &list::name(rel),
                                &e.note,
                                self.config.paper_color(e.note.meta.color.as_ref()),
                                e.note.matches(window),
                                at <= now,
                            )
                            .due(at, due.when(&Local, now))
                            .dimmed(self.state.is_hidden(rel)),
                        )
                    })
                    .collect();
                drawer::sort_due(&mut entries);
                entries
            }
            drawer::Kind::Templates => (self.templates.iter())
                .map(|(rel, e)| {
                    DrawerEntry::template(
                        rel.to_string_lossy().into_owned(),
                        &list::name(rel),
                        &e.note,
                        self.config.paper_color(e.note.meta.color.as_ref()),
                    )
                })
                .collect(),
        }
    }

    /// The Hidden button (or another's): open its drawer in the column
    /// `from`, or close it if it is open. A note or drawer open anywhere
    /// goes first: one at a time.
    fn toggle_drawer(&mut self, _: &mut Core<Self>, from: &WlSurface, kind: drawer::Kind) {
        let Some(i) = self.column_at(from) else {
            return;
        };
        if self.columns[i].drawer_kind() == Some(kind) {
            self.columns[i].close();
            return;
        }
        for j in 0..self.columns.len() {
            if !self.save_draft(j, false) {
                return;
            }
        }
        self.close_elsewhere(i);
        let entries = self.drawer_entries(kind);
        self.columns[i].open_drawer(kind, entries);
    }

    /// Close the notes and drawers open in the columns but `i`.
    fn close_elsewhere(&mut self, i: usize) {
        for j in 0..self.columns.len() {
            let open = self.columns[j].open_key().is_some();
            if j != i && (open || self.columns[j].drawer_kind().is_some()) {
                self.columns[j].close();
            }
        }
    }

    /// A hidden note picked from a drawer: it is shown again, and opened
    /// where it belongs unless `open` is false (then the drawer stays, to
    /// bring back several). Only the `hidden` file changes.
    fn show_hidden(&mut self, core: &mut Core<Self>, from: &WlSurface, key: &str, open: bool) {
        let Some(i) = self.column_at(from) else {
            return;
        };
        if self.state.hidden.remove(Path::new(key)) {
            self.save_state(false, true);
        }
        self.dirty = true;
        if open && self.index.get(Path::new(key)).is_some() {
            // The drawer goes as the note comes out (see `Column::open`).
            self.open_in(core, i, key);
            // Among the notes before its card is made, so it is kept.
            self.show_notes();
            self.dirty = false;
        }
    }

    /// One of a column's timers fired.
    pub fn column_timer(&mut self, _: &mut Core<Self>, surface: &WlSurface, which: Timer) {
        if let Some(i) = self.column_at(surface) {
            self.columns[i].timer_due(which);
        }
    }

    // -- what the columns ask for ------------------------------------------

    fn acts(&mut self, core: &mut Core<Self>, from: &WlSurface, acts: Vec<Act>) {
        for act in acts {
            self.act(core, from, act);
        }
    }

    fn act(&mut self, core: &mut Core<Self>, from: &WlSurface, act: Act) {
        let Some(i) = self.column_at(from) else {
            return;
        };
        match act {
            Act::Open(key) => self.open_in(core, i, &key),
            Act::Close => {
                if !self.save_draft(i, false) {
                    return;
                }
                self.columns[i].close();
            }
            Act::Task(key, n) => self.toggle_task(&key, n as usize),
            Act::Link(key, n) => self.open_link(core, i, &key, n as usize),
            Act::OpenLink(key, dest) => self.open_destination(core, i, &key, &dest),
            Act::QueueSave => self.queue_save(core),
            Act::Save => {
                self.save_draft(i, false);
            }
            Act::KeepMine => {
                self.save_draft(i, true);
            }
            Act::Reload => self.reload_draft(i),
            Act::Copy(text) => {
                if let Err(e) = core.set_selection(
                    files::TEXT
                        .into_iter()
                        .map(|m| (m.into(), text.as_bytes().to_vec()))
                        .collect(),
                ) {
                    warn!("copying text: {e}");
                }
            }
            Act::Paste(serial) => self.paste_editor(core, from, serial),
            Act::File(path) => self.open_path(core, &path.to_string_lossy()),
            Act::RemoveFiles(key, paths) => self.remove_stash_files(core, &key, paths.as_deref()),
            Act::UndoFiles(key, id) => self.undo_stash_removal(&key, id),
            Act::Edit(key) => {
                self.save_draft(i, false);
                self.edit(core, &key);
            }
            Act::New(window) => {
                if let Err(e) = self.new_note(
                    core,
                    NewNote {
                        window,
                        ..NewNote::default()
                    },
                ) {
                    warn!("{e}");
                }
            }
            Act::Row(Button::Undo) => self.undo_removal(core),
            Act::Row(Button::Hidden) => self.toggle_drawer(core, from, drawer::Kind::Hidden),
            Act::Row(Button::Due) => self.toggle_drawer(core, from, drawer::Kind::Due),
            Act::Row(Button::Templates) => self.toggle_drawer(core, from, drawer::Kind::Templates),
            Act::Template(key) => match self.template_note(core, &key, None) {
                Ok(key) => self.open_created(core, from, &key),
                Err(e) => warn!("new note from a template: {e}"),
            },
            Act::Show(key, open) => self.show_hidden(core, from, &key, open),
            Act::Row(Button::Paste) => self.paste_note(core, from),
            Act::Row(button @ (Button::Window | Button::Global)) => {
                let new = NewNote {
                    window: button == Button::Window,
                    global: button == Button::Global,
                    ..NewNote::default()
                };
                match self.make_note(core, new) {
                    Ok(key) => self.open_created(core, from, &key),
                    Err(e) => warn!("{e}"),
                }
            }
            Act::Keep(key, exact) => {
                if let Err(e) = self.keep_scratch(core, &key, exact, false) {
                    warn!("{e}");
                }
            }
            Act::KeepAt(key, group, shown, gap) => {
                match self.keep_scratch(core, &key, false, group == Group::Global) {
                    Ok(key) => self.reorder(&key, &shown, gap),
                    Err(e) => warn!("{e}"),
                }
            }
            Act::Pin(key, exact) => {
                let Some(window) = self.window().cloned() else {
                    return;
                };
                self.edit_note(&key, |note| note.pin(&window, exact));
            }
            Act::Unpin(key) => {
                let Some(window) = self.window().cloned() else {
                    return;
                };
                self.edit_note(&key, |note| note.unpin(&window));
            }
            Act::Hide(key) => self.hide_note(core, &key),
            Act::Color(key, color) => {
                self.edit_note(&key, |note| note.set_value("color", bar::color_name(color)))
            }
            Act::Due(key, when) => {
                let due = match when.as_deref().map(str::parse::<toml_edit::Datetime>) {
                    Some(Ok(dt)) => Some(dt),
                    Some(Err(e)) => return warn!("due time {when:?}: {e}"),
                    None => None,
                };
                self.edit_note(&key, |note| note.set_due(due));
            }
            Act::Trash(key) => self.queue_trash(core, &key),
            Act::Reorder(key, shown, gap) => self.reorder(&key, &shown, gap),
            Act::Screenshot(key) => {
                if let Err(e) = self.start_screenshot(core, ShotTarget::Note(key)) {
                    warn!("screenshot: {e}");
                }
            }
            // Zooming a note that isn't open opens it, zoomed.
            Act::Zoom(key) => {
                if self.columns[i].open_key() != Some(key.as_str()) {
                    self.open_in(core, i, &key);
                }
                if let Some(column) = self.columns.get_mut(i)
                    && column.open_key() == Some(key.as_str())
                {
                    column.toggle_zoom();
                }
            }
            Act::Row(Button::Screenshot) => {
                let app = self.window().map(|w| w.app_id.clone());
                if let Err(e) = self.start_screenshot(core, ShotTarget::New(app)) {
                    warn!("screenshot: {e}");
                }
            }
        }
    }

    /// Open `key` in the column `i`, closing whatever is open in the
    /// others: one note is open at a time.
    fn open_in(&mut self, core: &mut Core<Self>, i: usize, key: &str) {
        let path = self.path(key);
        if self.trash_pending.contains(&path)
            || matches!(self.undo.action(), Some(Removal::Trash(trash)) if trash.path == path)
        {
            return;
        }
        for j in 0..self.columns.len() {
            if (j != i || self.columns[j].open_key() != Some(key)) && !self.save_draft(j, false) {
                return;
            }
        }
        let draft = self.detached_drafts.remove(&path).or_else(|| {
            // Another column may just have saved this note; the index
            // will catch up on the next dispatch.
            read_note(&path)
                .ok()
                .flatten()
                .map(|source| Draft::new(key.to_owned(), Note::parse(source)))
        });
        self.close_elsewhere(i);
        let Some(column) = self.columns.get_mut(i) else {
            return;
        };
        column.open(core, key);
        if column.draft.as_ref().is_none_or(|d| d.key != key) {
            column.draft = draft;
            column.draft_changed();
        }
    }

    /// Hide `key`: it crumples into the edge (closing first, if open),
    /// and goes in the hidden file.
    fn hide_note(&mut self, core: &mut Core<Self>, key: &str) {
        for i in 0..self.columns.len() {
            if self.columns[i].open_key() == Some(key) {
                if !self.save_draft(i, false) {
                    return;
                }
                self.columns[i].close();
            }
            self.columns[i].crumple(key);
        }
        if self.state.hidden.push(Path::new(key)) {
            self.save_state(false, true);
            self.remember_removal(core, Removal::Hide(PathBuf::from(key)));
        }
        self.dirty = true;
    }

    fn queue_trash(&mut self, core: &mut Core<Self>, key: &str) {
        let path = self.path(key);
        if matches!(self.undo.action(), Some(Removal::Trash(old)) if old.path == path) {
            return;
        }
        if let Some(i) = self.columns.iter().position(|c| c.open_key() == Some(key))
            && !self.save_draft(i, false)
        {
            return;
        }
        let Some(trash) = self.prepare_trash(key) else {
            return;
        };
        for i in 0..self.columns.len() {
            if self.columns[i].open_key() == Some(key) {
                self.columns[i].close();
            }
            self.columns[i].crumple(key);
        }
        self.remember_removal(core, Removal::Trash(trash));
        self.dirty = true;
    }

    fn trash_note(&mut self, core: &Core<Self>, key: &str) {
        if let Some(trash) = self.prepare_trash(key) {
            self.run_trash(core, trash);
        }
    }

    fn prepare_trash(&self, key: &str) -> Option<Trash> {
        self.entry(Path::new(key))?;
        let path = self.path(key);
        if self.trash_pending.contains(&path) {
            return None;
        }
        Trash::new(path.clone(), &self.config.files.trash_command)
            .inspect_err(|e| warn!("files.trash-command: {}: {e}", path.display()))
            .ok()
    }

    fn run_trash(&mut self, core: &Core<Self>, trash: Trash) {
        let path = trash.path.clone();
        let (send, results) = channel::channel();
        let tracked = path.clone();
        let registered = core
            .loop_handle
            .insert_source(results, move |event, _, shell| {
                if let channel::Event::Msg(result) = event {
                    if let Err(e) = result {
                        warn!("files.trash-command: {}: {e}", tracked.display());
                    }
                    let app = &mut shell.program;
                    app.touch_note(&tracked);
                    if app.scratch_rel(&tracked).is_some()
                        && let Some(dir) = tracked.parent()
                    {
                        scratch::remove_empty(dir);
                    }
                    app.rescan(&mut shell.core);
                    app.trash_pending.remove(&tracked);
                    app.dirty = true;
                }
            });
        let token = match registered {
            Ok(token) => token,
            Err(e) => return warn!("files.trash-command: {e}"),
        };
        // Start the process before returning, so a shutdown cannot race its launch.
        let mut child = match trash.spawn() {
            Ok(child) => child,
            Err(e) => {
                core.loop_handle.remove(token);
                return warn!("files.trash-command: {e}");
            }
        };
        let started = std::thread::Builder::new()
            .name("wl-note-trash".into())
            .spawn(move || {
                let _ = send.send(child.wait().and_then(trash_status));
            });
        match started {
            Ok(_) => {
                self.trash_pending.insert(path);
            }
            Err(e) => {
                core.loop_handle.remove(token);
                warn!("files.trash-command: {e}");
            }
        }
    }

    fn cancel_undo_timer(&mut self, core: &Core<Self>) {
        if let Some(token) = self.undo_timer.take() {
            core.loop_handle.remove(token);
        }
    }

    fn remember_removal(&mut self, core: &Core<Self>, action: Removal) {
        self.cancel_undo_timer(core);
        let delay = Duration::from_millis(self.config.row.undo_time.into());
        if let Some(Removal::Trash(old)) = self.undo.replace(Instant::now() + delay, action) {
            self.run_trash(core, old);
        }
        if delay.is_zero() || !self.config.row.buttons.contains(&Button::Undo) {
            self.flush_undo(core);
            return;
        }
        match core.timer(delay, |app: &mut Self, core| {
            app.undo_timer = None;
            if let Some(Removal::Trash(trash)) = app.undo.take() {
                app.run_trash(core, trash);
                app.dirty = true;
            }
        }) {
            Ok(token) => self.undo_timer = Some(token),
            Err(e) => {
                warn!("undo timer: {e}");
                self.flush_undo(core);
            }
        }
    }

    fn flush_undo(&mut self, core: &Core<Self>) {
        self.cancel_undo_timer(core);
        if let Some(Removal::Trash(trash)) = self.undo.take() {
            self.run_trash(core, trash);
            self.dirty = true;
        }
    }

    fn undo_removal(&mut self, core: &Core<Self>) {
        self.cancel_undo_timer(core);
        if let Some(expired) = self.undo.expire(Instant::now()) {
            if let Removal::Trash(trash) = expired {
                self.run_trash(core, trash);
            }
        } else if let Some(Removal::Hide(path)) = self.undo.take()
            && self.state.hidden.remove(&path)
        {
            self.save_state(false, true);
        }
        self.dirty = true;
    }

    pub fn shutdown(&mut self) {
        self.save_open_drafts();
        if let Some(Removal::Trash(trash)) = self.undo.take()
            && let Err(e) = trash
                .spawn()
                .and_then(|mut child| child.wait())
                .and_then(trash_status)
        {
            warn!("files.trash-command: {}: {e}", trash.path.display());
        }
    }

    /// `key` was dropped at slot `gap` of a group showing `shown`: move it
    /// there in the order, keeping the notes not shown, and the other
    /// group's, in their places.
    fn reorder(&mut self, key: &str, shown: &[String], gap: usize) {
        let full = self.state.full_order(&self.index);
        let shown: Vec<&Path> = shown.iter().map(Path::new).collect();
        let new = reorder::land(&full, &shown, Path::new(key), gap);
        if new != full {
            self.state.order.set(new);
            self.save_state(true, false);
        }
        // Back to its slot, or to its new one.
        self.dirty = true;
    }

    /// The absolute path of the note `key`.
    fn path(&self, key: &str) -> PathBuf {
        self.index.dir().join(key)
    }

    fn observe_drafts(&mut self) {
        for c in &mut self.columns {
            if let Some(d) = &mut c.draft {
                let path = self.index.dir().join(&d.key);
                match read_note(&path) {
                    Ok(disk) => d.observe(disk.as_deref()),
                    Err(e) => d.error = Some(format!("Could not read note: {e}")),
                }
                c.draft_changed();
            }
        }
    }

    fn queue_save(&mut self, core: &Core<Self>) {
        if let Some(token) = self.save_timer.take() {
            core.loop_handle.remove(token);
        }
        let delay = Duration::from_millis(self.config.editor.save_delay.into());
        if delay.is_zero() {
            self.save_open_drafts();
        } else {
            match core.timer(delay, |app: &mut Self, _| {
                app.save_timer = None;
                app.save_open_drafts();
            }) {
                Ok(token) => self.save_timer = Some(token),
                Err(e) => {
                    warn!("save timer: {e}");
                    self.save_open_drafts();
                }
            }
        }
    }

    fn save_open_drafts(&mut self) {
        for i in 0..self.columns.len() {
            self.save_draft(i, false);
        }
    }

    fn save_draft(&mut self, i: usize, force: bool) -> bool {
        let Some(d) = &mut self.columns[i].draft else {
            return true;
        };
        let path = self.index.dir().join(&d.key);
        let result = save_body(d, &path, force);
        self.columns[i].draft_changed();
        match result {
            Ok(SaveBody::Unchanged) => true,
            Ok(SaveBody::Written) => {
                self.touch_note(&path);
                true
            }
            Ok(SaveBody::Conflict) => false,
            Err(e) => {
                let message = format!("Could not save note: {e}");
                self.columns[i].draft.as_mut().unwrap().error = Some(message.clone());
                warn!("{}: {message}", path.display());
                false
            }
        }
    }

    fn reload_draft(&mut self, i: usize) {
        let Some(d) = &mut self.columns[i].draft else {
            return;
        };
        let path = self.index.dir().join(&d.key);
        match read_note(&path) {
            Ok(Some(disk)) => d.reload(Note::parse(disk)),
            Ok(None) => {
                self.columns[i].close();
            }
            Err(e) => {
                warn!("{}: cannot reload: {e}", path.display());
                return;
            }
        }
        self.touch_note(&path);
        self.dirty = true;
        self.columns[i].draft_changed();
    }

    fn remove_columns(&mut self, core: &mut Core<Self>, remove: impl Fn(&Column) -> bool) {
        for i in (0..self.columns.len()).rev() {
            if !remove(&self.columns[i]) {
                continue;
            }
            let saved = self.save_draft(i, false);
            if !saved && let Some(draft) = self.columns[i].draft.take() {
                let path = self.path(&draft.key);
                warn!(
                    "{}: unsaved draft retained; reopen the note to resolve it",
                    path.display()
                );
                self.detached_drafts.insert(path, draft);
            }
            self.columns[i].close();
            self.columns[i].cancel_row_timer(core);
            self.columns.remove(i);
        }
    }

    /// Apply a sheet control to the latest file, after flushing its body draft.
    fn edit_note(&mut self, key: &str, f: impl FnOnce(&mut Note) -> Result<(), String>) {
        if let Some(i) = self.columns.iter().position(|c| c.open_key() == Some(key))
            && !self.save_draft(i, false)
        {
            return;
        }
        let path = self.path(key);
        let current = match std::fs::read_to_string(&path) {
            Ok(now) => now,
            Err(e) => return warn!("{}: {e}", path.display()),
        };
        let mut note = Note::parse(current.clone());
        if let Err(e) = f(&mut note) {
            return warn!("{}: {e}", path.display());
        }
        if note.text() == current {
            return;
        }
        match wl_shell_notes::write_atomic(&path, note.text()) {
            Ok(()) => {
                self.touch_note(&path);
                self.observe_drafts();
            }
            Err(e) => warn!("{}: {e}", path.display()),
        }
    }

    /// Check or uncheck the n-th checkbox of `key`, in its file.
    fn toggle_task(&mut self, key: &str, n: usize) {
        let rel = Path::new(key);
        let Some(entry) = self.entry(rel) else {
            return;
        };
        let content = Content::of_note(&entry.note, &list::name(rel));
        let Some(range) = content.tasks.get(n).cloned() else {
            return;
        };
        let expected = entry.note.text().to_owned();
        self.edit_note(key, |note| {
            if note.text() != expected {
                return Err("changed on disk; checkbox not toggled".into());
            }
            let new = markdown::toggle(note.text(), range).ok_or("no checkbox to toggle")?;
            *note = Note::parse(new);
            Ok(())
        });
    }

    /// Open `target` (a path or URL) with `files.open-command`.
    fn open_path(&self, core: &Core<Self>, target: &str) {
        let command = spawn::fill(
            &self.config.files.open_command,
            &[("path", &spawn::quote(target))],
        );
        let output = Output::Prefixed("files.open-command".into());
        if let Err(e) = spawn::shell(&core.loop_handle, &command, output) {
            warn!("files.open-command: {e}");
        }
    }

    /// Follow the n-th link of a note's rendered body.
    fn open_link(&mut self, core: &mut Core<Self>, i: usize, key: &str, n: usize) {
        let Some(entry) = self.entry(Path::new(key)) else {
            return;
        };
        let content = Content::of_note(&entry.note, "");
        let Some(dest) = content.links.get(n) else {
            return;
        };
        self.open_destination(core, i, key, dest);
    }

    /// Only local files in the notes index are opened in the column.
    fn linked_note(&self, key: &str, dest: &str) -> Option<&Path> {
        use wl_shell_render::files::uri_path;

        let path = if has_scheme(dest) {
            uri_path(dest)?
        } else {
            if dest.starts_with("//") {
                return None;
            }
            let dest = dest.split(['#', '?']).next().filter(|s| !s.is_empty())?;
            // Decode the URL path, without treating `+` as a space.
            let decoded = uri_path(&format!("file:///{dest}"))?;
            let decoded = decoded.strip_prefix("/").ok()?;
            if dest.starts_with('/') {
                Path::new("/").join(decoded)
            } else if dest.starts_with("~/") {
                PathBuf::from(std::env::var_os("HOME")?).join(decoded.strip_prefix("~").ok()?)
            } else {
                self.path(key).parent()?.join(decoded)
            }
        };
        if !path.is_file() {
            return None;
        }
        // Resolve `..` and aliases in the directory, but keep the indexed
        // name of the file itself (the index also admits symlinks to files).
        let root = self.index.dir().canonicalize().ok()?;
        let dir = path.parent()?.canonicalize().ok()?;
        let rel = dir.strip_prefix(root).ok()?.join(path.file_name()?);
        let rel = self.index.get_key(&rel)?;
        (!self.trashing(&self.index.dir().join(rel))).then_some(rel)
    }

    fn open_destination(&mut self, core: &mut Core<Self>, i: usize, key: &str, dest: &str) {
        if dest.starts_with('#') || dest.is_empty() {
            return; // a heading in the note itself
        }
        if let Some(rel) = self
            .linked_note(key, dest)
            .and_then(Path::to_str)
            .map(str::to_owned)
        {
            self.open_in(core, i, &rel);
            if self.columns[i].open_key() == Some(&rel) {
                if self.state.hidden.remove(Path::new(&rel)) {
                    self.save_state(false, true);
                }
                // Keep even a note that doesn't belong to this context.
                self.show_notes();
            }
            return;
        }
        let target = match has_scheme(dest) {
            true => dest.to_owned(),
            // Relative to the note.
            false => {
                let dir = self.path(key);
                let dir = dir.parent().unwrap_or(self.index.dir());
                let dest = dest.split('#').next().unwrap_or(dest);
                dir.join(expand(dest)).to_string_lossy().into_owned()
            }
        };
        self.open_path(core, &target);
    }

    /// Open the note `key` with `editor.command`.
    fn edit(&self, core: &Core<Self>, key: &str) {
        let path = self.path(key).to_string_lossy().into_owned();
        let command = spawn::fill(
            &self.config.editor.command,
            &[("path", &spawn::quote(&path))],
        );
        let output = Output::Prefixed("editor.command".into());
        if let Err(e) = spawn::shell(&core.loop_handle, &command, output) {
            warn!("editor.command: {e}");
        }
    }

    /// Make a note: attached to the context's app unless `global` (or
    /// there is no context), written at once, put at the end of the
    /// order, and opened in the built-in editor.
    fn new_note(&mut self, core: &mut Core<Self>, new: NewNote) -> Result<(), String> {
        let key = self.make_note(core, new)?;
        self.focus_note(core, &key);
        Ok(())
    }

    fn make_note(&mut self, core: &mut Core<Self>, new: NewNote) -> Result<String, String> {
        if new.window {
            if new.global {
                return Err("--window conflicts with --global".into());
            }
            let ctx = self
                .scratch_context()
                .cloned()
                .ok_or("Focus a window before creating a scratch note")?;
            return self.write_scratch(&ctx, &new, &[]);
        }
        let app = match new.global {
            true => None,
            false => self.window().map(|w| w.app_id.clone()),
        };
        let text = create::text(
            app.as_deref(),
            new.color.as_deref(),
            new.title.as_deref(),
            new.text.as_deref(),
            &[],
            new.due.as_deref(),
        )?;
        self.write_new_note(core, &text)
    }

    fn write_scratch(
        &mut self,
        ctx: &Ctx,
        new: &NewNote,
        files: &[PathBuf],
    ) -> Result<String, String> {
        let index = self
            .scratch
            .as_ref()
            .ok_or("scratch storage is unavailable")?;
        let color = bar::color_name(self.config.scratch.color);
        let text = create::text(
            None,
            Some(new.color.as_deref().unwrap_or(&color)),
            new.title.as_deref(),
            new.text.as_deref(),
            files,
            new.due.as_deref(),
        )?;
        let path = scratch::create(index.dir(), &ctx.id, &text)?;
        self.scratch_touched = true;
        self.scan_scratch();
        Ok(path.to_string_lossy().into_owned())
    }

    fn keep_scratch(
        &mut self,
        core: &mut Core<Self>,
        key: &str,
        exact: bool,
        global: bool,
    ) -> Result<String, String> {
        let path = Path::new(key);
        let rel = self.scratch_rel(path).ok_or("not a scratch note")?;
        let owner = scratch::owner(rel).unwrap();
        if self.detached_drafts.contains_key(path) {
            return Err("reopen the note to resolve its unsaved draft before keeping it".into());
        }
        if self.trash_pending.contains(path) {
            return Err("the note is being trashed".into());
        }
        if let Some(i) = self.columns.iter().position(|c| c.open_key() == Some(key))
            && !self.save_draft(i, false)
        {
            return Err("resolve the note's unsaved changes before keeping it".into());
        }
        let window = if global {
            None
        } else {
            let window = core
                .toplevels()
                .into_iter()
                .find(|(_, t)| scratch::directory(&t.identifier) == owner)
                .map(|(_, t)| Window::new(t.app_id, t.title))
                .or_else(|| self.scratch_closed.get(owner).and_then(Clone::clone))
                .filter(|w| !w.app_id.is_empty());
            if window.is_none() {
                warn!(
                    "{}: window app unavailable; keeping as a global note",
                    path.display()
                );
            }
            window
        };
        let dest = self.index.dir();
        let new = scratch::keep(path, dest, window.as_ref().map(|w| (w, exact)))?;
        let rel = new.strip_prefix(dest).unwrap();
        let new_key = rel.to_string_lossy().into_owned();
        if self.state.order.push(rel) {
            self.save_state(true, false);
        }
        for c in &mut self.columns {
            c.rename_note(key, &new_key);
        }
        if let Some(dir) = path.parent() {
            scratch::remove_empty(dir);
        }
        self.scratch_touched = true;
        self.notes_touched = true;
        self.rescan(core);
        self.scan_scratch();
        self.dirty = true;
        Ok(new_key)
    }

    fn write_imported_note(
        &mut self,
        core: &mut Core<Self>,
        app: Option<&str>,
        body: Option<&str>,
        paths: &[PathBuf],
    ) -> Result<String, String> {
        let dir = self.index.dir();
        let files = files::stash_paths(dir, dir, paths);
        let text = create::text(app, None, None, body, &files, None)?;
        self.write_new_note(core, &text)
    }

    fn write_new_note(&mut self, core: &mut Core<Self>, text: &str) -> Result<String, String> {
        let dir = self.index.dir().to_path_buf();
        std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        let path = wl_shell_notes::create_new(&dir, &create::now_stem(), text)
            .map_err(|e| format!("{}: {e}", dir.display()))?;
        let rel = path.strip_prefix(&dir).unwrap_or(&path).to_path_buf();
        let key = rel.to_string_lossy().into_owned();
        if self.state.order.push(&rel) {
            self.save_state(true, false);
        }
        // In the index (and the column) right away.
        self.notes_touched = true;
        self.rescan(core);
        Ok(key)
    }

    /// Open `key` with the keyboard, showing it even if it doesn't belong
    /// to the context.
    fn focus_note(&mut self, core: &mut Core<Self>, key: &str) {
        let Some(i) = self.main_column() else {
            return;
        };
        self.open_in(core, i, key);
        // Among the notes before its card is made, so it is kept.
        self.show_notes();
        self.dirty = false;
    }

    fn open_created(&mut self, core: &mut Core<Self>, surface: &WlSurface, key: &str) {
        if let Some(i) = self
            .column_at(surface)
            .filter(|&i| !self.columns[i].retiring)
            .or_else(|| self.main_column())
        {
            self.open_in(core, i, key);
            self.show_notes();
        }
    }

    fn update_row_availability(&mut self, core: &Core<Self>) {
        let clear = match self.undo.action() {
            Some(Removal::Hide(path)) => !self.state.is_hidden(path) || self.entry(path).is_none(),
            Some(Removal::Trash(trash)) => self
                .entry(
                    trash
                        .path
                        .strip_prefix(self.index.dir())
                        .unwrap_or(&trash.path),
                )
                .is_none(),
            None => false,
        };
        if clear {
            self.cancel_undo_timer(core);
            self.undo.take();
        }
        let (hidden_here, hidden_all) = self.hidden_counts();
        let (due_all, due_overdue) = self.due_counts();
        let available = Available {
            undo: self.undo.action().map(|action| match action {
                Removal::Hide(_) => row::Removed::Hide,
                Removal::Trash(_) => row::Removed::Trash,
            }),
            window: self.scratch.is_some() && self.scratch_context().is_some(),
            paste: !clipboard_mimes(core).is_empty(),
            screenshot: core.g.output_source_manager.is_some(),
            templates: self.templates.len(),
            hidden_here,
            hidden_all,
            due_all,
            due_overdue,
        };
        for column in &mut self.columns {
            column.set_row_available(available);
        }
    }

    /// Write a new note from the template `key` (relative to the
    /// templates' directory) for the context's window, with what `add`
    /// brings (files for the stash, or text), and return its key. It is
    /// attached to what the template names (`{app}` and `{window}` in it
    /// are the context's), global if it names nothing.
    fn template_note(
        &mut self,
        core: &mut Core<Self>,
        key: &str,
        add: Option<&files::Dropped>,
    ) -> Result<String, String> {
        // What was just written is read.
        self.templates_touched = true;
        self.scan_templates();
        let template = &self
            .templates
            .get(Path::new(key))
            .ok_or("the template is gone")?;
        let (app, title) = match self.window() {
            Some(w) => (w.app_id.as_str(), w.title.as_str()),
            None => ("", ""),
        };
        let vars = template::Vars::now(app, title);
        let text = template::text(&template.note, &vars, add)?;
        self.write_new_note(core, &text)
    }

    fn paste_note(&mut self, core: &mut Core<Self>, surface: &WlSurface) {
        let target = PasteTarget::New(self.window().map(|w| w.app_id.clone()));
        self.start_paste(core, surface, target, clipboard_mimes(core));
    }

    fn paste_editor(&mut self, core: &mut Core<Self>, surface: &WlSurface, serial: u64) {
        let Some(i) = self.column_at(surface) else {
            return;
        };
        let mimes = core.selection_mime_types();
        let mimes = if self.columns[i].drawer_kind().is_some() {
            files::preferred_text(&mimes).into_iter().collect()
        } else {
            files::readable(&mimes)
        };
        self.start_paste(core, surface, PasteTarget::Edit(serial), mimes);
    }

    fn start_paste(
        &mut self,
        core: &mut Core<Self>,
        surface: &WlSurface,
        target: PasteTarget,
        mut mimes: Vec<String>,
    ) {
        if mimes.is_empty() {
            return;
        }
        let mime = mimes.remove(0);
        let paste = PasteNote {
            surface: surface.clone(),
            dir: self.index.dir().to_path_buf(),
            target,
            rest: mimes,
            fallback: None,
        };
        self.read_paste(core, mime, paste);
    }

    fn read_paste(&mut self, core: &mut Core<Self>, mime: String, mut paste: PasteNote) {
        let read = mime.clone();
        if let Err(e) = core.read_selection(&read, move |app, core, data| {
            if app.index.dir() != paste.dir {
                return;
            }
            let editor = if let PasteTarget::Edit(serial) = paste.target {
                let Some(i) = app.column_at(&paste.surface).filter(|&i| {
                    core.input.keyboard_focus() == Some(&paste.surface)
                        && app.columns[i].accepts_paste(serial)
                }) else {
                    return;
                };
                Some(i)
            } else {
                None
            };
            let dropped = if editor.is_some() && files::is_text(&mime) && paste.fallback.is_none() {
                // Plain text in the editor or drawer stays verbatim.
                String::from_utf8(data)
                    .ok()
                    .filter(|s| !s.is_empty())
                    .map(files::Dropped::Text)
            } else {
                files::read(&mime, &data, &paste.rest, &mut paste.fallback)
                    .keep(&paste.dir, &data)
                    .map_err(|e| warn!("pasting an image: {e}"))
                    .ok()
                    .flatten()
            };
            let dropped = match dropped {
                Some(dropped) => dropped,
                None if !paste.rest.is_empty() => {
                    let next = paste.rest.remove(0);
                    return app.read_paste(core, next, paste);
                }
                None => match paste.fallback.take() {
                    Some(dropped) => dropped,
                    None => return,
                },
            };
            match (paste.target, editor, dropped) {
                (PasteTarget::New(context), _, dropped) => {
                    let (body, paths) = dropped.into_note_parts(true);
                    match app.write_imported_note(core, context.as_deref(), body.as_deref(), &paths)
                    {
                        Ok(key) => app.open_created(core, &paste.surface, &key),
                        Err(e) => warn!("pasting note: {e}"),
                    }
                }
                (PasteTarget::Edit(serial), Some(i), files::Dropped::Text(text)) => {
                    if app.columns[i].paste(serial, &text) {
                        app.queue_save(core);
                    }
                }
                (PasteTarget::Edit(_), Some(i), files::Dropped::Files(paths)) => {
                    if let Some(key) = app.columns[i].draft.as_ref().map(|d| d.key.clone())
                        && let Err(e) = app.add_to_stash(&key, &paths)
                    {
                        warn!("pasting files: {e}");
                    }
                }
                (PasteTarget::Edit(_), None, _) => unreachable!(),
            }
        }) {
            warn!("reading clipboard: {e}");
        }
    }

    // -- file drops --------------------------------------------------------

    fn release_file_drag(&mut self, core: &Core<Self>) {
        for column in &mut self.columns {
            if column.dragged_file_note().is_some() {
                column.file_drag_done(core);
                self.dirty = true;
                self.outputs_dirty = true;
            }
        }
    }

    fn track_file_offer(&mut self, core: &Core<Self>, at: (f64, f64)) {
        let Some(offer) = &mut self.file_offer else {
            return;
        };
        offer.at = at;
        if let Some(c) = self
            .columns
            .iter_mut()
            .find(|c| c.surface() == &offer.surface && !c.retiring)
        {
            c.file_hover(core, at.0, at.1);
        }
    }

    fn leave_file_offer(&mut self, core: &Core<Self>) {
        let Some(offer) = self.file_offer.take() else {
            return;
        };
        if let Some(i) = self.column_at(&offer.surface)
            && self.columns[i].dragged_file_note().is_none()
        {
            self.columns[i].pointer_left(core);
        }
    }

    /// Read the drop as `mimes[0]`, the next type if that brings nothing
    /// usable, and take it; `fallback` is what to take if nothing else
    /// comes (`files::read`). Once another drag came, its offer isn't
    /// this one's: it is neither read again nor finished.
    fn read_drop(
        &mut self,
        core: &mut Core<Self>,
        drop: FileDrop,
        mut mimes: Vec<String>,
        mut fallback: Option<files::Dropped>,
    ) {
        if mimes.is_empty() {
            core.dnd.finish();
            return self.take_drop(core, drop, fallback);
        }
        let mime = mimes.remove(0);
        let serial = self.file_drop_serial;
        let read = core.dnd_receive(&mime.clone(), move |app, core, data| {
            let current = app.file_drop_serial == serial;
            let dropped = if app.index.dir() == drop.dir {
                files::read(&mime, &data, &mimes, &mut fallback)
                    .keep(&drop.dir, &data)
                    .map_err(|e| warn!("keeping the dropped image: {e}"))
                    .ok()
                    .flatten()
            } else {
                None
            };
            if dropped.is_none() && current && !mimes.is_empty() {
                return app.read_drop(core, drop, mimes, fallback);
            }
            if current {
                core.dnd.finish();
            }
            app.take_drop(core, drop, dropped.or(fallback));
        });
        if let Err(e) = read {
            warn!("reading the drop: {e}");
            core.dnd.finish();
        }
    }

    fn take_drop(
        &mut self,
        core: &mut Core<Self>,
        drop: FileDrop,
        dropped: Option<files::Dropped>,
    ) {
        let Some(dropped) = dropped else {
            return warn!("the drop brought nothing to take");
        };
        if let Err(e) = self.apply_drop(core, drop, dropped) {
            warn!("taking the drop: {e}");
        }
    }

    fn read_drop_note(path: &Path) -> Result<Note, String> {
        read_note(path)
            .map_err(|e| format!("{}: {e}", path.display()))?
            .map(Note::parse)
            .ok_or_else(|| format!("{} is no longer there", path.display()))
    }

    fn apply_drop(
        &mut self,
        core: &mut Core<Self>,
        drop: FileDrop,
        dropped: files::Dropped,
    ) -> Result<(), String> {
        if self.index.dir() != drop.dir {
            return Err("notes directory changed during drop".into());
        }
        match drop.target {
            FileTarget::New | FileTarget::NewScratch | FileTarget::NewGlobal => {
                let (body, paths) = dropped.into_note_parts(false);
                let key = if matches!(drop.target, FileTarget::NewScratch) {
                    let ctx = drop.window.ok_or("no window for a scratch note")?;
                    if !core.toplevels().iter().any(|(_, t)| t.identifier == ctx.id) {
                        return Err("the scratch window closed during the drop".into());
                    }
                    self.write_scratch(
                        &ctx,
                        &NewNote {
                            text: body,
                            ..NewNote::default()
                        },
                        &paths,
                    )?
                } else {
                    let context = if matches!(drop.target, FileTarget::NewGlobal) {
                        None
                    } else {
                        drop.app.as_deref()
                    };
                    self.write_imported_note(core, context, body.as_deref(), &paths)?
                };
                self.open_created(core, &drop.surface, &key);
            }
            FileTarget::Template(key) => {
                let dropped = match dropped {
                    files::Dropped::Files(paths) => {
                        let dir = self.index.dir();
                        files::Dropped::Files(files::stash_paths(dir, dir, &paths))
                    }
                    text => text,
                };
                let key = self.template_note(core, &key, Some(&dropped))?;
                self.open_created(core, &drop.surface, &key);
            }
            FileTarget::Note { key, editor } => match dropped {
                files::Dropped::Files(paths) => self.add_to_stash(&key, &paths)?,
                files::Dropped::Text(text) => self.drop_text(&key, &text, &drop.surface, editor)?,
            },
        }
        Ok(())
    }

    /// Change only the on-disk frontmatter, retaining the open body draft.
    fn edit_stash<T>(
        &mut self,
        key: &str,
        edit: impl FnOnce(&mut Note, &Path, &Path) -> Result<T, String>,
    ) -> Result<T, String> {
        let path = self.path(key);
        if self.detached_drafts.contains_key(&path) {
            return Err(
                "reopen the note to resolve its unsaved draft before changing its stash".into(),
            );
        }
        let mut note = Self::read_drop_note(&path)?;
        let open = self
            .columns
            .iter()
            .position(|c| c.draft.as_ref().is_some_and(|d| d.key == key));
        if let Some(i) = open {
            let draft = self.columns[i].draft.as_mut().unwrap();
            if draft.dirty() && draft.base().body() != note.body() {
                draft.observe(Some(note.text()));
                self.columns[i].draft_changed();
                return Err("resolve the note's unsaved changes before changing its stash".into());
            }
        }
        let root = self.index.dir();
        let before = note.text().to_owned();
        let result = edit(&mut note, root, path.parent().unwrap_or(root))?;
        if note.text() == before {
            return Ok(result);
        }
        wl_shell_notes::write_atomic(&path, note.text())
            .map_err(|e| format!("{}: {e}", path.display()))?;
        if let Some(i) = open {
            let draft = self.columns[i].draft.as_mut().unwrap();
            if draft.base().body() == note.body() {
                draft.updated_frontmatter(note);
            } else {
                draft.reload(note);
                self.columns[i].draft_changed();
            }
        }
        self.touch_note(&path);
        Ok(result)
    }

    fn add_to_stash(&mut self, key: &str, paths: &[PathBuf]) -> Result<(), String> {
        self.edit_stash(key, |note, root, dir| {
            files::add_to_stash(note, root, dir, paths)
        })?;
        for column in &mut self.columns {
            column.stash_added(key);
        }
        Ok(())
    }

    fn stash_undo(&self, path: &Path) -> Option<bar::StashUndo> {
        let now = Instant::now();
        self.stash_removals
            .iter()
            .filter(|(_, p)| p.note == path && now < p.deadline)
            .max_by_key(|(id, _)| *id)
            .map(|(&id, p)| bar::StashUndo {
                id,
                count: p.removal.removed.len(),
            })
    }

    fn remove_stash_files(&mut self, core: &Core<Self>, key: &str, selected: Option<&[PathBuf]>) {
        let pending = match self.detach_stash_files(key, selected) {
            Ok(Some(pending)) => pending,
            Ok(None) => return,
            Err(e) => return warn!("{}: {e}", self.path(key).display()),
        };
        self.next_stash_removal += 1;
        let id = self.next_stash_removal;
        if let Err(e) = core.timer(stash::UNDO_TIME, move |app, _| {
            app.expire_stash_removal(id, Instant::now())
        }) {
            // Without an undo window, leave the files on disk.
            return warn!("stash undo timer: {e}");
        }
        self.stash_removals.insert(id, pending);
        self.dirty = true;
    }

    fn detach_stash_files(
        &mut self,
        key: &str,
        selected: Option<&[PathBuf]>,
    ) -> Result<Option<PendingStashRemoval>, String> {
        let note = self.path(key);
        let removal = self.edit_stash(key, |note, _, dir| {
            stash::Removal::take(note, dir, selected)
        })?;
        if removal.removed.is_empty() {
            return Ok(None);
        }
        let root = self.index.dir().to_path_buf();
        let dir = note.parent().unwrap_or(&root);
        let paths: HashSet<_> = removal
            .removed
            .iter()
            .filter_map(|p| stash::owned_path(&root, &dir.join(p)))
            .collect();
        let owned = paths
            .into_iter()
            .filter_map(|path| {
                Trash::new(path.clone(), &self.config.files.trash_command)
                    .inspect_err(|e| warn!("files.trash-command: {}: {e}", path.display()))
                    .ok()
            })
            .collect();
        Ok(Some(PendingStashRemoval {
            note,
            root,
            deadline: Instant::now() + stash::UNDO_TIME,
            removal,
            owned,
        }))
    }

    fn undo_stash_removal(&mut self, key: &str, id: u64) {
        let path = self.path(key);
        let Some(pending) = self.stash_removals.remove(&id) else {
            return;
        };
        if pending.note != path || Instant::now() >= pending.deadline {
            self.stash_removals.insert(id, pending);
            return;
        }
        if let Err(e) = self.edit_stash(key, |note, _, _| pending.removal.restore(note)) {
            warn!("{}: cannot undo stash removal: {e}", path.display());
            self.stash_removals.insert(id, pending);
        }
        self.dirty = true;
    }

    fn expire_stash_removal(&mut self, id: u64, now: Instant) {
        if !self
            .stash_removals
            .get(&id)
            .is_some_and(|p| now >= p.deadline)
        {
            return;
        }
        let Some(pending) = self.stash_removals.remove(&id) else {
            return;
        };
        self.dirty = true;
        if pending.root != self.index.dir() || pending.owned.is_empty() {
            return;
        }
        let mut candidates: HashSet<_> = pending.owned.iter().map(|t| t.path.clone()).collect();
        // A later removal of the same file can still be undone. Its own
        // timer will check again if it expires without an undo.
        for other in self.stash_removals.values() {
            for trash in &other.owned {
                candidates.remove(&trash.path);
            }
        }
        if candidates.is_empty() {
            return;
        }
        if let Err(e) = self.keep_stash_refs(&mut candidates) {
            return warn!("keeping removed stash files: {e}");
        }
        for trash in pending.owned {
            if !candidates.contains(&trash.path)
                || stash::owned_path(&pending.root, &trash.path).as_ref() != Some(&trash.path)
            {
                continue;
            }
            match trash.spawn() {
                Ok(mut child) => {
                    std::thread::spawn(move || {
                        if let Err(e) = child.wait().and_then(trash_status) {
                            warn!("files.trash-command: {}: {e}", trash.path.display());
                        }
                    });
                }
                Err(e) => warn!("files.trash-command: {}: {e}", trash.path.display()),
            }
        }
    }

    fn keep_stash_refs(&self, candidates: &mut HashSet<PathBuf>) -> Result<(), String> {
        stash::keep_index_refs(self.index.dir(), candidates)?;
        for index in std::iter::once(&self.templates).chain(self.scratch.as_ref()) {
            if candidates.is_empty() {
                break;
            }
            let dir = index.dir();
            if dir
                .try_exists()
                .map_err(|e| format!("{}: {e}", dir.display()))?
            {
                stash::keep_index_refs(dir, candidates)?;
            }
        }
        // An unsaved body can have a new link too, even in a detached draft.
        let open = self.columns.iter().filter_map(|c| c.draft.as_ref());
        for draft in open
            .chain(self.detached_drafts.values())
            .filter(|d| d.dirty())
        {
            let path = self.path(&draft.key);
            let dir = path.parent().unwrap_or(self.index.dir());
            stash::keep_body_refs(draft.editor.text(), dir, candidates);
        }
        Ok(())
    }

    fn drop_text(
        &mut self,
        key: &str,
        added: &str,
        surface: &WlSurface,
        editor: Option<(usize, String)>,
    ) -> Result<(), String> {
        let path = self.path(key);
        if let Some(i) = self
            .columns
            .iter()
            .position(|c| c.draft.as_ref().is_some_and(|d| d.key == key))
        {
            let editor = editor.filter(|_| self.columns[i].surface() == surface);
            self.columns[i].attach_text(key, editor, added);
            self.save_draft(i, false);
        } else if self.detached_drafts.contains_key(&path) {
            return Err("reopen the note to resolve its unsaved draft before adding to it".into());
        } else {
            let note = Self::read_drop_note(&path)?;
            let text = files::append_to_note(&note, added);
            wl_shell_notes::write_atomic(&path, &text)
                .map_err(|e| format!("{}: {e}", path.display()))?;
            self.touch_note(&path);
        }
        Ok(())
    }

    // -- the socket --------------------------------------------------------

    /// Answer what came over the socket.
    fn serve(&mut self, core: &mut Core<Self>) {
        let Some(listener) = &self.listener else {
            return;
        };
        for incoming in listener.take() {
            let Incoming::Request { client, req } = incoming else {
                continue;
            };
            let result = match req {
                NoteRequest::Nothing => Err("nothing asked".into()),
                NoteRequest::New(new) => self.new_note(core, new),
                NoteRequest::Focus(note) => self.focus_request(core, note.as_deref()),
                NoteRequest::Step(step) => self.step_request(core, step),
                NoteRequest::Zoom(note) => self.zoom_request(core, note.as_deref()),
                NoteRequest::Screenshot(s) => self.screenshot_request(core, s),
                NoteRequest::Keep(query) => (|| {
                    self.scan_scratch();
                    let index = self
                        .scratch
                        .as_ref()
                        .ok_or("scratch storage is unavailable")?;
                    let notes: Vec<_> = index
                        .iter()
                        .filter(|(p, _)| scratch::owner(p).is_some())
                        .map(|(p, e)| (p, e.note.title()))
                        .collect();
                    let path = index.dir().join(find::find(index.dir(), &notes, &query)?);
                    self.keep_scratch(core, &path.to_string_lossy(), false, false)
                        .map(|_| ())
                })(),
            };
            client.answer(match result {
                Ok(()) => Reply::Done,
                Err(e) => Reply::Error(e),
            });
        }
    }

    /// `wl-note focus [note]` (and `show --focus`): a hidden note is shown
    /// again.
    fn focus_request(&mut self, core: &mut Core<Self>, note: Option<&str>) -> Result<(), String> {
        let Some(main) = self.main_column() else {
            return Err("No display enabled for notes. See `wl-note outputs`.".into());
        };
        let key = match note {
            Some(q) => self.find_to_open(core, q)?,
            // Toggles.
            None if self.columns.iter().any(|c| c.open_key().is_some()) => {
                for i in 0..self.columns.len() {
                    if self.columns[i].open_key().is_some() {
                        if !self.save_draft(i, false) {
                            return Err(
                                "resolve the open note's unsaved changes before closing it".into(),
                            );
                        }
                        self.columns[i].close();
                    }
                }
                return Ok(());
            }
            None => match self.columns[main].keys().next() {
                Some(k) => k.to_string(),
                None => return Err("no notes shown".into()),
            },
        };
        self.focus_note(core, &key);
        Ok(())
    }

    /// The note `q` names (see find.rs), unarchived if it was archived:
    /// for `focus` and `zoom`.
    fn find_to_open(&mut self, core: &mut Core<Self>, q: &str) -> Result<String, String> {
        // `show --focus` changed the state just now, maybe before its
        // inotify event arrives.
        self.state_touched = true;
        self.reload_state();
        self.notes_touched = true;
        self.rescan(core);
        let notes: Vec<(&Path, Option<&str>)> = self
            .index
            .iter()
            .map(|(p, e)| (p, e.note.title()))
            .collect();
        let found = find::find(self.index.dir(), &notes, q)?.to_path_buf();
        if self.state.hidden.remove(&found) {
            self.save_state(false, true);
        }
        Ok(found.to_string_lossy().into_owned())
    }

    /// `wl-note zoom [note]`: unfold the note, opening it first, or fold
    /// it if it is the unfolded one. Without a note: the open one, else
    /// the first shown.
    fn zoom_request(&mut self, core: &mut Core<Self>, note: Option<&str>) -> Result<(), String> {
        let Some(main) = self.main_column() else {
            return Err("No display enabled for notes. See `wl-note outputs`.".into());
        };
        let open =
            (0..self.columns.len()).find_map(|i| Some((i, self.columns[i].open_key()?.to_owned())));
        let key = match (note, &open) {
            (Some(q), _) => self.find_to_open(core, q)?,
            (None, Some((_, key))) => key.clone(),
            (None, None) => match self.columns[main].keys().next() {
                Some(k) => k.to_string(),
                None => return Err("no notes shown".into()),
            },
        };
        let i = match open {
            Some((i, k)) if k == key => i,
            _ => {
                self.focus_note(core, &key);
                main
            }
        };
        let Some(column) = self.columns.get_mut(i) else {
            return Ok(());
        };
        if column.open_key() != Some(key.as_str()) {
            return Err("resolve the open note's unsaved changes before switching".into());
        }
        column.toggle_zoom();
        Ok(())
    }

    /// `wl-note focus --next`/`--prev`: open the note after (before) the
    /// open one in its column, else the first (last) in the main column.
    fn step_request(&mut self, core: &mut Core<Self>, step: ipc::Step) -> Result<(), String> {
        let Some(main) = self.main_column() else {
            return Err("No display enabled for notes. See `wl-note outputs`.".into());
        };
        let i = (0..self.columns.len())
            .find(|&i| self.columns[i].open_key().is_some())
            .unwrap_or(main);
        let column = &self.columns[i];
        let keys: Vec<&str> = column.keys().collect();
        let open = column.open_key();
        let Some(key) = step.pick(&keys, open).map(str::to_owned) else {
            return Err("no notes shown".into());
        };
        if open == Some(key.as_str()) {
            return Ok(());
        }
        self.open_in(core, i, &key);
        self.show_notes();
        self.dirty = false;
        if self.columns[i].open_key() != Some(key.as_str()) {
            return Err("resolve the open note's unsaved changes before switching".into());
        }
        Ok(())
    }

    // -- screenshots --------------------------------------------------------

    /// `wl-note screenshot`: onto the note named so, else the open note,
    /// else (or with `--new`) a new one.
    fn screenshot_request(
        &mut self,
        core: &mut Core<Self>,
        req: ipc::Screenshot,
    ) -> Result<(), String> {
        let open = || {
            self.columns
                .iter()
                .find_map(|c| c.open_key().map(String::from))
        };
        let target = match (&req.note, req.new) {
            (Some(q), _) => {
                self.notes_touched = true;
                self.rescan(core);
                let notes: Vec<(&Path, Option<&str>)> = (self.index.iter())
                    .map(|(p, e)| (p, e.note.title()))
                    .collect();
                let found = find::find(self.index.dir(), &notes, q)?;
                ShotTarget::Note(found.to_string_lossy().into_owned())
            }
            (None, false) if let Some(key) = open() => ShotTarget::Note(key),
            (None, _) => ShotTarget::New(self.window().map(|w| w.app_id.clone())),
        };
        self.start_screenshot(core, target)
    }

    /// Take a screenshot onto `target`: the columns get out of the way
    /// first (`advance_screenshot` goes on once they are).
    fn start_screenshot(&mut self, core: &Core<Self>, target: ShotTarget) -> Result<(), String> {
        if self.screenshot.is_some() {
            return Err("A screenshot is already in progress".into());
        }
        let shot = select::new(core, target, self.fonts.clone())?;
        for column in &mut self.columns {
            column.stow();
        }
        self.screenshot = Some(shot);
        // To look again once the wait is over, if nothing else comes.
        for wait in [SHOT_HIDE_WAIT, SHOT_CAPTURE_WAIT] {
            if let Err(e) = core.timer(wait, |_: &mut Self, _| {}) {
                warn!("screenshot: {e}");
            }
        }
        Ok(())
    }

    /// Go on with the screenshot: capture once the columns are out of
    /// the way, and show the overlays once the frames are in.
    fn advance_screenshot(&mut self, core: &Core<Self>) {
        let Some(shot) = &mut self.screenshot else {
            return;
        };
        // Columns made meanwhile too.
        for column in &mut self.columns {
            column.stow();
        }
        let result = match shot.phase {
            Phase::Hiding => {
                let hidden = self.columns.iter().all(Column::stowed);
                match hidden || shot.since.elapsed() >= SHOT_HIDE_WAIT {
                    true => shot.capture(core, None),
                    false => Ok(()),
                }
            }
            Phase::Capturing if shot.captured() => shot.show(),
            Phase::Capturing if shot.since.elapsed() >= SHOT_CAPTURE_WAIT => {
                Err("Timed out waiting for screen capture".into())
            }
            _ => Ok(()),
        };
        if let Err(e) = result {
            warn!("screenshot: {e}");
            self.end_screenshot();
        }
    }

    /// The screenshot is over (taken or not): the overlays go, and the
    /// columns come back as they were.
    fn end_screenshot(&mut self) {
        self.screenshot = None;
        for column in &mut self.columns {
            column.unstow();
        }
        self.dirty = true;
    }

    /// What an event on the overlays asked for.
    fn screenshot_outcome(&mut self, core: &Core<Self>, outcome: Outcome) {
        let copy = match outcome {
            Outcome::Nothing => return,
            Outcome::Cancel => return self.end_screenshot(),
            Outcome::Save { copy } => copy,
        };
        let Some(shot) = &mut self.screenshot else {
            return;
        };
        let Some(taken) = shot.take() else {
            // Nothing selected (or nothing left of it): keep selecting.
            return;
        };
        // Saving since then: what tells this screenshot from a later one.
        let since = shot.since;
        // Encoded on a thread of its own; the overlays stay meanwhile (and
        // keep the keyboard, for the clipboard).
        let (send, result) = channel::channel();
        let registered =
            core.loop_handle
                .insert_source(result, move |event, _, shell: &mut Shell<Self>| {
                    if let channel::Event::Msg(png) = event {
                        shell
                            .program
                            .screenshot_encoded(&mut shell.core, since, png, copy);
                    }
                });
        let token = match registered {
            Ok(token) => token,
            Err(e) => {
                warn!("screenshot: {e}");
                return self.end_screenshot();
            }
        };
        let started = std::thread::Builder::new()
            .name("wl-note-screenshot".into())
            .spawn(move || {
                let _ = send.send(select::png(&taken.rgb, taken.width, taken.height));
            });
        if let Err(e) = started {
            core.loop_handle.remove(token);
            warn!("screenshot: {e}");
            self.end_screenshot();
        }
    }

    /// The screenshot is a PNG now: copy it (with Ctrl+C), save it with
    /// the notes, and add it to the stash.
    fn screenshot_encoded(
        &mut self,
        core: &mut Core<Self>,
        since: Instant,
        png: Result<Vec<u8>, String>,
        copy: bool,
    ) {
        let Some(target) = (self.screenshot.as_ref())
            .filter(|s| s.phase == Phase::Saving && s.since == since)
            .map(|s| s.target.clone())
        else {
            return;
        };
        let png = match png {
            Ok(png) => png,
            Err(e) => {
                warn!("screenshot: encoding: {e}");
                return self.end_screenshot();
            }
        };
        // While an overlay still has the keyboard.
        if copy && let Err(e) = core.set_selection(vec![("image/png".into(), png.clone())]) {
            warn!("screenshot: copying: {e}");
        }
        self.end_screenshot();
        let result =
            files::keep_image(self.index.dir(), "png", &png).and_then(|path| match target {
                ShotTarget::Note(key) => self.add_to_stash(&key, &[path]),
                ShotTarget::New(app) => {
                    let key = self.write_imported_note(core, app.as_deref(), None, &[path])?;
                    self.focus_note(core, &key);
                    Ok(())
                }
            });
        if let Err(e) = result {
            warn!("screenshot: {e}");
        }
    }

    fn worker_done(&mut self, core: &Core<Self>, done: Done) {
        if let Some(assets) = &self.assets {
            assets.received(&done);
        }
        match done {
            Done::Paper { paper, rendered } => {
                if let Some(papers) = &self.papers
                    && (papers.borrow_mut()).insert(&core.g, &core.qh, paper, &rendered)
                {
                    for column in &mut self.columns {
                        column.paper_ready();
                    }
                }
            }
            Done::FileIcons { path, icons } => {
                for column in &mut self.columns {
                    column.file_icons_ready(path.clone(), icons.clone());
                }
            }
            Done::Preview { key, image } => {
                for column in &mut self.columns {
                    column.preview_ready(&key, image.clone());
                }
            }
            Done::Dims { path, mtime, dims } => {
                for column in &mut self.columns {
                    column.dims_ready(path.clone(), mtime, dims);
                }
            }
            Done::Named { key, image } => {
                for column in &mut self.columns {
                    column.icon_ready(key.clone(), image.clone());
                }
            }
            Done::Pill { request, pill, .. } => {
                for column in &mut self.columns {
                    column.line_ready(&request, &pill);
                }
            }
            _ => {}
        }
    }
}

/// Whether `rel` (in the notes directory) is where a note can be: a
/// `.md` file outside dot directories, not a dot file.
fn is_note(rel: &Path) -> bool {
    rel.extension().is_some_and(|e| e == "md")
        && !rel
            .components()
            .any(|c| c.as_os_str().as_encoded_bytes().starts_with(b"."))
}

/// A line of the output stream: `<output-name> <id>`. Everything after
/// the first space is the ID.
fn parse_output_line(line: &str) -> Option<(&str, &str)> {
    let (output, id) = line.trim_start().split_once(' ')?;
    let id = id.trim_end_matches(['\r', '\n']);
    (!output.is_empty() && !id.is_empty()).then_some((output, id))
}

/// What the pin icon of `note` does with `window` as the context.
fn pin_state(note: &Note, window: Option<&Window>) -> Pin {
    match window {
        _ if note.error.is_some() => Pin::Locked,
        None => Pin::None,
        Some(w) if w.app_id.is_empty() => Pin::None,
        Some(w) if note.pinned_to(w) => Pin::Pinned {
            global_after: note.unpin_leaves_global(w),
        },
        Some(w) => Pin::Unpinned(w.app_id.clone()),
    }
}

/// Whether a link's destination is a URL (`https:`, `mailto:`, `file:`)
/// rather than a path.
fn has_scheme(dest: &str) -> bool {
    dest.split_once(':').is_some_and(|(scheme, _)| {
        scheme.len() > 1
            && scheme.starts_with(|c: char| c.is_ascii_alphabetic())
            && (scheme.chars()).all(|c| c.is_ascii_alphanumeric() || "+-.".contains(c))
    })
}

/// A path with `~/` expanded.
fn expand(path: &str) -> String {
    wl_shell_render::icons::expand_home(path)
}

impl Program for WlNote {
    const DATA_DEVICE: bool = true;
    const BACKGROUND_SELECTION: bool = true;

    fn dnd_enter(
        &mut self,
        core: &mut Core<Self>,
        surface: &WlSurface,
        at: (f64, f64),
        mimes: &[String],
    ) {
        self.leave_file_offer(core);
        self.file_drop_serial = self.file_drop_serial.wrapping_add(1);
        let local = mimes.contains(&files::local_drag_mime());
        let mimes = files::readable(mimes);
        let accepted = !mimes.is_empty()
            && self
                .column_at(surface)
                .is_some_and(|i| !self.columns[i].retiring);
        if accepted {
            core.dnd
                .accept(Some(&mimes[0]), DndAction::Copy, DndAction::Copy);
            self.file_offer = Some(FileOffer {
                surface: surface.clone(),
                at,
                local,
                mimes,
            });
            self.track_file_offer(core, at);
        } else {
            core.dnd
                .accept(None, DndAction::empty(), DndAction::empty());
        }
    }

    fn dnd_motion(&mut self, core: &mut Core<Self>, at: (f64, f64)) {
        self.track_file_offer(core, at);
    }

    fn dnd_leave(&mut self, core: &mut Core<Self>) {
        self.leave_file_offer(core);
    }

    fn dnd_drop(&mut self, core: &mut Core<Self>) {
        if core.dnd.action() != DndAction::Copy {
            self.leave_file_offer(core);
            return core.dnd.finish();
        }
        let drop = (|| {
            let o = self.file_offer.as_ref()?;
            let i = self.column_at(&o.surface)?;
            let mut target = self.columns[i].file_target(o.at.0, o.at.1)?;
            if o.local
                && let FileTarget::Note { key, editor } = &mut target
                && let Some(drag) = self.columns.iter().find_map(|c| c.file_drag(key))
            {
                // On the source note, only its editor takes the drop. It gets
                // Markdown from the original stash paths, not a stash update.
                if let (Some(links), Some(editor)) = (drag.links.clone(), editor.take()) {
                    self.columns[i].attach_text(key, Some(editor), &links);
                    self.queue_save(core);
                }
                return None;
            }
            let drop = FileDrop {
                surface: o.surface.clone(),
                dir: self.index.dir().to_path_buf(),
                target,
                app: self.window().map(|w| w.app_id.clone()),
                window: self.scratch_context().cloned(),
            };
            Some((drop, o.mimes.clone()))
        })();
        self.leave_file_offer(core);
        if let Some((drop, mimes)) = drop {
            return self.read_drop(core, drop, mimes, None);
        }
        core.dnd.finish();
    }

    fn drag_source_done(&mut self, core: &mut Core<Self>, _: Option<DndAction>) {
        self.release_file_drag(core);
    }

    fn toplevel_new(&mut self, core: &mut Core<Self>, _: &ExtForeignToplevelHandleV1) {
        // The focused window may only be announced now.
        self.update_context(core, None);
    }

    fn toplevel_update(&mut self, core: &mut Core<Self>, _: &ExtForeignToplevelHandleV1) {
        self.update_context(core, None);
    }

    fn toplevel_closed(&mut self, core: &mut Core<Self>, handle: &ExtForeignToplevelHandleV1) {
        if let Some(t) = core.toplevel(handle) {
            self.window_outputs.remove(&t.identifier);
            if !t.identifier.is_empty() {
                if self
                    .context
                    .value()
                    .as_ref()
                    .is_some_and(|c| c.id == t.identifier)
                {
                    self.scratch_dead_context = Some(t.identifier.clone());
                }
                self.scratch_closed.insert(
                    scratch::directory(&t.identifier),
                    Some(Window::new(t.app_id, t.title)),
                );
                self.scratch_touched = true;
                self.dirty = true;
            }
        }
        self.update_context(core, Some(handle));
    }

    fn focus_changed(&mut self, core: &mut Core<Self>) {
        self.update_context(core, None);
    }

    fn capture_update(
        &mut self,
        _: &mut Core<Self>,
        id: CaptureId,
        f: impl FnOnce(&mut Capture, &Globals) -> Option<CaptureEvent>,
    ) {
        if let Some(shot) = self.screenshot.as_mut().filter(|s| s.has_capture(id)) {
            shot.capture_update(id, f);
        }
    }

    fn output_new(&mut self, _: &mut Core<Self>, _: &WlOutput) {
        self.outputs_dirty = true;
    }

    fn output_update(&mut self, _: &mut Core<Self>, _: &WlOutput) {
        self.outputs_dirty = true;
    }

    fn output_removed(&mut self, core: &mut Core<Self>, output: &WlOutput) {
        if let Some(shot) = &mut self.screenshot
            && !shot.output_removed(output)
        {
            self.end_screenshot();
        }
        self.remove_columns(core, |c| c.output == *output);
        self.outputs_dirty = true;
    }

    /// The compositor closed a column, e.g. because its output is going
    /// away. It comes back if the outputs or the config change.
    fn layer_closed(&mut self, core: &mut Core<Self>, layer: &LayerSurface) {
        if self.screenshot.as_ref().is_some_and(|s| s.is(layer)) {
            return self.end_screenshot();
        }
        self.remove_columns(core, |c| c.is(layer));
    }

    fn layer_configure(
        &mut self,
        _: &mut Core<Self>,
        layer: &LayerSurface,
        configure: LayerSurfaceConfigure,
    ) {
        if let Some(shot) = self.screenshot.as_mut().filter(|s| s.is(layer)) {
            let (width, height) = configure.new_size;
            return shot.configure(layer, width, height);
        }
        if let Some(column) = self.columns.iter_mut().find(|c| c.is(layer)) {
            let (width, height) = configure.new_size;
            column.configure(width, height);
        }
    }

    fn scale_factor_changed(&mut self, _: &mut Core<Self>, surface: &WlSurface, factor: i32) {
        if let Some(column) = self.columns.iter_mut().find(|c| c.surface() == surface) {
            column.set_scale(factor);
        }
    }

    fn pointer(&mut self, core: &mut Core<Self>, event: &PointerEvent) {
        if let Some(shot) = &mut self.screenshot
            && shot.owns_surface(&event.surface)
        {
            let outcome = shot.pointer(core, event);
            return self.screenshot_outcome(core, outcome);
        }
        let Some(i) = self.column_at(&event.surface) else {
            return;
        };
        let mods = core.input.modifiers;
        let acts = self.columns[i].pointer(core, event, &mods);
        self.acts(core, &event.surface, acts);
    }

    fn key(&mut self, core: &mut Core<Self>, event: &KeyEvent, _: bool) {
        let Some(surface) = core.input.keyboard_focus().cloned() else {
            return;
        };
        if let Some(shot) = &mut self.screenshot
            && shot.owns_surface(&surface)
        {
            let outcome = shot.key(event, &core.input.modifiers);
            return self.screenshot_outcome(core, outcome);
        }
        let Some(i) = self.column_at(&surface) else {
            return;
        };
        let acts = self.columns[i].key(event, &core.input.modifiers);
        self.acts(core, &surface, acts);
    }

    fn keyboard_enter(&mut self, _: &mut Core<Self>, surface: &WlSurface) {
        if let Some(column) = self.columns.iter_mut().find(|c| c.surface() == surface) {
            column.keyboard_enter();
        }
    }

    fn keyboard_leave(&mut self, _: &mut Core<Self>, surface: &WlSurface) {
        if let Some(i) = self.column_at(surface) {
            self.columns[i].keyboard_leave();
        }
    }

    fn frame(&mut self, core: &mut Core<Self>, surface: &WlSurface, time: u32) {
        if let Some(column) = self.columns.iter_mut().find(|c| c.surface() == surface) {
            column.frame_done(time);
            column.update_row_hover(core);
            self.trim = true;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn output_lines() {
        assert_eq!(parse_output_line("DP-1 42"), Some(("DP-1", "42")));
        assert_eq!(
            parse_output_line("  HDMI-A-1 a b\n"),
            Some(("HDMI-A-1", "a b"))
        );
        assert_eq!(parse_output_line("DP-1"), None);
        assert_eq!(parse_output_line(""), None);
    }

    #[test]
    fn notes_to_follow() {
        assert!(is_note(Path::new("a.md")));
        assert!(is_note(Path::new("work/a.md")));
        // An editor's backup, or temporary files.
        assert!(!is_note(Path::new("a.md~")));
        assert!(!is_note(Path::new(".a.md.swp")));
        assert!(!is_note(Path::new(".git/a.md")));
    }

    /// A program with the notes in `dir` read, `hidden` hidden, and no
    /// window in focus.
    fn app_with_hidden(dir: &Path, hidden: &[&str]) -> WlNote {
        let config = dir.join("config.toml");
        std::fs::write(&config, "").unwrap();
        let mut app = WlNote::new(Some(config)).unwrap();
        app.index = Index::load(dir.join("notes")).0;
        app.state.hidden.set(hidden.iter().map(PathBuf::from));
        app
    }

    #[test]
    fn note_completion_excludes_self_and_templates_and_ranks_by_title_and_recency() {
        let dir = TempDir::new("linkable-notes");
        let root = dir.0.join("notes");
        std::fs::create_dir(root.join(".templates")).unwrap();
        std::fs::write(root.join(".templates/release.md"), "# Release").unwrap();
        std::fs::write(root.join("open.md"), "# Release").unwrap();
        let mut app = app_with_hidden(&dir.0, &["hidden.md"]);
        app.templates = Index::load(root.join(".templates")).0;
        assert_eq!(app.templates.len(), 1);
        let open = Path::new("open.md");
        assert!(app.linkable_notes(open).is_empty());

        for (name, body, seconds) in [
            ("new.md", "# Meeting\nRelease", 40),
            ("hidden.md", "# Release", 30),
            ("release.md", "# Release", 20),
            ("old.md", "# Release", 10),
        ] {
            let path = root.join(name);
            std::fs::write(&path, body).unwrap();
            std::fs::File::open(path)
                .unwrap()
                .set_modified(std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(seconds))
                .unwrap();
        }
        app.index.scan();
        let notes = app.linkable_notes(open);
        let names = |query| -> Vec<&str> {
            complete::rank_notes(&notes, query)
                .into_iter()
                .map(|i| notes[i].path.file_name().unwrap().to_str().unwrap())
                .collect()
        };
        assert_eq!(names(""), ["new.md", "hidden.md", "release.md", "old.md"]);
        assert_eq!(
            names("rEl"),
            ["release.md", "old.md", "hidden.md", "new.md"]
        );
        assert!(names("nowhere").is_empty());
    }

    #[test]
    fn only_local_indexed_note_links_open_in_the_column() {
        let dir = TempDir::new("linked-notes");
        let root = dir.0.join("notes");
        for folder in ["journal", "work", ".templates"] {
            std::fs::create_dir(root.join(folder)).unwrap();
        }
        for name in [
            "journal/open.md",
            "work/call bob.md",
            "work/#50%.md",
            "work/report.pdf",
            ".templates/a.md",
        ] {
            std::fs::write(root.join(name), "# A title shared by several notes").unwrap();
        }
        std::fs::write(dir.0.join("outside.md"), "# Outside").unwrap();
        let app = app_with_hidden(&dir.0, &["work/call bob.md"]);
        let key = "journal/open.md";
        let abs = root.join("work/call bob.md");
        let uri = wl_shell_render::files::file_uri(&abs);
        for dest in [
            "../work/call bob.md",
            "../work/./call%20bob.md#heading",
            abs.to_str().unwrap(),
            &uri,
        ] {
            assert_eq!(
                app.linked_note(key, dest),
                Some(Path::new("work/call bob.md")),
                "{dest}"
            );
        }
        let text = "[[50";
        let (_, link) = complete::replacement(
            text,
            &complete::trigger(text, text.len()).unwrap(),
            complete::Target::Note {
                path: &root.join("work/#50%.md"),
                dir: &root.join("journal"),
                title: "50%",
            },
        )
        .unwrap();
        let dest = &markdown::parse(&link, 0).links[0];
        assert_eq!(app.linked_note(key, dest), Some(Path::new("work/#50%.md")));

        for dest in [
            "#heading",
            "https://host/work/call%20bob.md",
            "file://host/work/call%20bob.md",
            "//host/work/call%20bob.md",
            "../work/report.pdf",
            "../.templates/a.md",
            "../work/missing.md",
            "../../outside.md",
            "Release",
        ] {
            assert_eq!(app.linked_note(key, dest), None, "{dest}");
        }
    }

    #[test]
    fn stash_undo_cancels_trash_and_expiry_only_trashes_unreferenced_owned_files() {
        let dir = TempDir::new("stash-trash");
        let root = dir.0.join("notes");
        let store = root.join(".files");
        let trash = dir.0.join("trash");
        std::fs::create_dir_all(&store).unwrap();
        std::fs::create_dir(&trash).unwrap();
        let shot = store.join("a shot.png");
        let shared = store.join("shared.png");
        let external = dir.0.join("external.png");
        for path in [&shot, &shared, &external] {
            std::fs::write(path, "image").unwrap();
        }
        let note = root.join("a.md");
        let mut original = Note::parse("# Body\n");
        original
            .add_files(&[
                ".files/a shot.png".into(),
                ".files/shared.png".into(),
                external.clone(),
            ])
            .unwrap();
        std::fs::write(&note, original.text()).unwrap();
        let mut app = app_with_hidden(&dir.0, &["b.md"]);
        app.config.files.trash_command =
            format!("mv -- {{paths}} {}", spawn::quote(&trash.to_string_lossy()));

        let pending = app.detach_stash_files("a.md", None).unwrap().unwrap();
        let deadline = pending.deadline;
        app.stash_removals.insert(1, pending);
        assert!(WlNote::read_drop_note(&note).unwrap().meta.files.is_empty());
        app.expire_stash_removal(1, deadline - Duration::from_millis(1));
        assert!(shot.exists());
        assert_eq!(app.stash_undo(&note).unwrap().count, 3);
        app.undo_stash_removal("a.md", 1);
        app.expire_stash_removal(1, deadline);
        assert!(shot.exists());
        assert_eq!(
            WlNote::read_drop_note(&note).unwrap().meta.files,
            original.meta.files
        );

        let pending = app.detach_stash_files("a.md", None).unwrap().unwrap();
        let deadline = pending.deadline;
        app.stash_removals.insert(2, pending);
        // A link written after removal (and not in the running index).
        std::fs::write(root.join("b.md"), "![Shared](.files/shared.png)\n").unwrap();
        app.expire_stash_removal(2, deadline);
        let end = Instant::now() + Duration::from_secs(3);
        while !trash.join("a shot.png").exists() {
            assert!(
                Instant::now() < end,
                "trash command did not move the screenshot"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(!shot.exists());
        assert!(shared.exists());
        assert!(external.exists());
        assert_eq!(WlNote::read_drop_note(&note).unwrap().body(), "# Body\n");
    }

    fn focus(app: &mut WlNote, app_id: &str) {
        app.context.set(Some(Ctx {
            window: Window::new(app_id, "a window"),
            id: app_id.into(),
        }));
    }

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("wl-note-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(dir.join("notes")).unwrap();
            Self(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn the_stash_shows_existing_files_without_changing_the_note() {
        let dir = TempDir::new("stash-files");
        let notes = dir.0.join("notes");
        let work = notes.join("work");
        std::fs::create_dir(&work).unwrap();
        let absolute = dir.0.join("first.pdf");
        let relative = notes.join("second.png");
        for path in [&absolute, &relative] {
            std::fs::write(path, b"file").unwrap();
        }
        let path = work.join("stash.md");
        let text = format!(
            "+++\n# Keep the stash\nfiles = [{:?}, '../missing.pdf', '../second.png']\n+++\n",
            absolute.to_str().unwrap(),
        );
        std::fs::write(&path, &text).unwrap();
        let mtime = path.metadata().unwrap().modified().unwrap();
        let uri = wl_shell_render::files::file_uri(&absolute);
        std::fs::write(notes.join("legacy.md"), format!("[still a link]({uri})\n")).unwrap();
        let app = app_with_hidden(&dir.0, &[]);
        let shown = || app.shown(Path::new("work/stash.md"), None, None).unwrap();
        let files = shown().files;
        assert_eq!(files.len(), 2);
        assert_eq!(files[0].path, absolute);
        assert_eq!(files[1].path, work.join("../second.png"));
        assert!(files.iter().all(|f| f.exists));

        let legacy = app.shown(Path::new("legacy.md"), None, None).unwrap();
        assert_eq!(legacy.content.links, [uri]);
        assert!(legacy.files.is_empty());

        std::fs::remove_file(&relative).unwrap();
        let hidden = shown().files;
        assert_eq!(hidden, files[..1]);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
        assert_eq!(path.metadata().unwrap().modified().unwrap(), mtime);

        std::fs::write(relative, b"restored").unwrap();
        let restored = shown().files;
        assert_eq!(restored.len(), 2);
        assert_eq!(restored[1].path, files[1].path);
    }

    #[test]
    fn dropping_files_and_a_browser_image_changes_only_the_stash() {
        let dir = TempDir::new("drop-stash");
        let root = dir.0.join("notes");
        let work = root.join("work");
        std::fs::create_dir(&work).unwrap();
        let path = work.join("stash.md");
        let body = "# Notes\r\n\r\nThis stays as written.  \r\nEnd";
        std::fs::write(&path, body).unwrap();
        let mut app = app_with_hidden(&dir.0, &[]);
        let key = "work/stash.md";
        let paths = [
            dir.0.join("first.pdf"),
            root.join("second.pdf"),
            work.join("third.pdf"),
        ];
        for p in &paths {
            std::fs::write(p, b"file").unwrap();
        }
        let offer = files::offer(&paths);
        let mut fallback = None;
        let files::Read::Take(files::Dropped::Files(dropped)) =
            files::read(&offer[0].0, &offer[0].1, &[], &mut fallback)
        else {
            panic!("expected local files")
        };
        app.add_to_stash(key, &dropped).unwrap();

        let png = b"\x89PNG\r\n\x1a\n image";
        assert_eq!(
            files::read(
                files::URI_LIST,
                b"https://a.se/page\r\n",
                &["image/png".into()],
                &mut fallback
            ),
            files::Read::Next
        );
        let Some(files::Dropped::Files(image)) = files::read("image/png", png, &[], &mut fallback)
            .keep(&root, png)
            .unwrap()
            .or(fallback)
        else {
            panic!("expected only the browser image")
        };
        app.add_to_stash(key, &image).unwrap();
        let note = WlNote::read_drop_note(&path).unwrap();
        assert_eq!(note.body(), body);
        let relative_image = Path::new("..").join(image[0].strip_prefix(&root).unwrap());
        assert_eq!(
            note.meta.files,
            [
                paths[0].clone(),
                "../second.pdf".into(),
                "third.pdf".into(),
                relative_image.clone()
            ]
        );
        let visible = WlNote::stash_files(&work, &note.meta.files);
        assert_eq!(visible.len(), 4);
        assert_eq!(visible.last().unwrap().path, work.join(relative_image));

        // Dropping a shelf URI containing `..` moves the same file to
        // the end without duplicating it or changing its stored spelling.
        app.add_to_stash(key, &[visible[1].path.clone()]).unwrap();
        let note = WlNote::read_drop_note(&path).unwrap();
        assert_eq!(note.body(), body);
        assert_eq!(note.meta.files.len(), 4);
        assert_eq!(note.meta.files.last().unwrap(), Path::new("../second.pdf"));
    }

    #[test]
    fn the_hidden_drawer_lists_what_belongs_to_the_context() {
        let dir = TempDir::new("drawer-entries");
        let notes = dir.0.join("notes");
        for (name, text) in [
            ("web.md", "+++\napps = [\"firefox\"]\n+++\n# Web\n\nlinks\n"),
            (
                "term.md",
                "+++\napps = [\"foot\"]\n+++\n# Shell tips\nuse fzf\n",
            ),
            ("any.md", "# Groceries\nmilk\n"),
            ("visible.md", "not hidden\n"),
            ("old.md", "+++\ndue = 2000-01-01\n+++\nlate\n"),
        ] {
            std::fs::write(notes.join(name), text).unwrap();
        }
        // Hidden in this order: the drawer shows the last one first.
        let mut app = app_with_hidden(
            &dir.0,
            &["web.md", "term.md", "any.md", "old.md", "gone.md"],
        );
        let keys = |app: &WlNote| -> Vec<(String, bool)> {
            (app.drawer_entries(drawer::Kind::Hidden).into_iter())
                .map(|e| (e.key, e.here))
                .collect()
        };
        // Without a window: only the global notes belong.
        assert_eq!(
            keys(&app),
            [
                ("old.md".to_string(), true),
                ("any.md".to_string(), true),
                ("term.md".to_string(), false),
                ("web.md".to_string(), false),
            ]
        );
        assert_eq!(app.hidden_counts(), (2, 4));
        // On two apps, the right ones.
        focus(&mut app, "firefox");
        let here: Vec<_> = (keys(&app).into_iter()).filter(|(_, h)| *h).collect();
        assert_eq!(
            here.iter().map(|(k, _)| k.as_str()).collect::<Vec<_>>(),
            ["old.md", "any.md", "web.md"]
        );
        assert_eq!(app.hidden_counts(), (3, 4));
        focus(&mut app, "foot");
        let here: Vec<_> = (keys(&app).into_iter()).filter(|(_, h)| *h).collect();
        assert_eq!(
            here.iter().map(|(k, _)| k.as_str()).collect::<Vec<_>>(),
            ["old.md", "any.md", "term.md"]
        );
        assert_eq!(app.hidden_counts(), (3, 4));
        // What they say.
        let entries = app.drawer_entries(drawer::Kind::Hidden);
        let find = |k: &str| entries.iter().find(|e| e.key == k).unwrap();
        assert_eq!(
            (find("web.md").title.as_str(), find("web.md").app.as_str()),
            ("Web", "firefox")
        );
        assert_eq!(
            (
                find("term.md").title.as_str(),
                find("term.md").line.as_str()
            ),
            ("Shell tips", "use fzf")
        );
        assert_eq!(find("any.md").app, "all apps");
        assert!(find("old.md").overdue && !find("any.md").overdue);
        // A note being trashed is gone from the drawer and the count.
        let trash = Trash {
            path: notes.join("any.md"),
            identity: Trash::identity(&notes.join("any.md")).unwrap(),
            command: "true".into(),
        };
        app.undo.replace(
            Instant::now() + Duration::from_secs(5),
            Removal::Trash(trash),
        );
        assert!(keys(&app).iter().all(|(k, _)| k != "any.md"));
        assert_eq!(app.hidden_counts(), (2, 3));
        // Showing a note again takes it out of the list of hidden ones and
        // leaves its file alone.
        let before = std::fs::read(notes.join("web.md")).unwrap();
        let mtime = notes.join("web.md").metadata().unwrap().modified().unwrap();
        assert!(app.state.hidden.remove(Path::new("web.md")));
        assert_eq!(std::fs::read(notes.join("web.md")).unwrap(), before);
        assert_eq!(
            notes.join("web.md").metadata().unwrap().modified().unwrap(),
            mtime
        );
        assert!(keys(&app).iter().all(|(k, _)| k != "web.md"));
    }

    #[test]
    fn the_due_drawer_finds_an_overdue_note_while_it_is_hidden() {
        let dir = TempDir::new("due-entries");
        let notes = dir.0.join("notes");
        for (name, text) in [
            ("soon.md", "+++\ndue = 2998-01-01\n+++\n# Soon\nsoon\n"),
            ("late.md", "+++\ndue = 2999-01-01\n+++\n# Late\nlate\n"),
            (
                "old.md",
                "+++\ndue = 2001-01-01\napps = [\"firefox\"]\n+++\n# Old\nlong ago\n",
            ),
            ("older.md", "+++\ndue = 2000-01-01\n+++\n# Older\nlonger\n"),
            ("plain.md", "no due time\n"),
            ("bad.md", "+++\ndue = \"tomorrow\"\n+++\nnot a time\n"),
        ] {
            std::fs::write(notes.join(name), text).unwrap();
        }
        // The oldest overdue one is hidden: it is still in the drawer.
        let mut app = app_with_hidden(&dir.0, &["older.md"]);
        let keys = |app: &WlNote| -> Vec<(String, bool, bool, bool)> {
            (app.drawer_entries(drawer::Kind::Due).into_iter())
                .map(|e| (e.key, e.overdue, e.dim, e.here))
                .collect()
        };
        let f = |key: &str, overdue, dim, here| (key.to_string(), overdue, dim, here);
        // Overdue first, then the soonest; hidden ones dimmed; notes with
        // no (or a broken) due time aren't there.
        assert_eq!(
            keys(&app),
            [
                f("older.md", true, true, true),
                f("old.md", true, false, false),
                f("soon.md", false, false, true),
                f("late.md", false, false, true),
            ]
        );
        assert_eq!(app.due_counts(), (4, 2));
        // For the window the note belongs to.
        focus(&mut app, "firefox");
        assert!(
            keys(&app)
                .iter()
                .any(|e| *e == f("old.md", true, false, true))
        );
        // What a row says: when, where, what.
        let entries = app.drawer_entries(drawer::Kind::Due);
        let old = entries.iter().find(|e| e.key == "old.md").unwrap();
        assert_eq!(old.title, "Old");
        assert!(
            old.due.contains("Jan") && old.due.contains("2001"),
            "{}",
            old.due
        );
        assert!(
            old.subtitle().ends_with("firefox · long ago"),
            "{}",
            old.subtitle()
        );
        // Clearing a due time (the ✓) takes the note out of it; its
        // file's other keys stay.
        let mut note = Note::parse(std::fs::read_to_string(notes.join("old.md")).unwrap());
        note.set_due(None).unwrap();
        assert!(note.text().contains("apps = [\"firefox\"]"));
        std::fs::write(notes.join("old.md"), note.text()).unwrap();
        app.index.scan();
        assert!(keys(&app).iter().all(|e| e.0 != "old.md"));
        assert_eq!(app.due_counts(), (3, 1));
        // A note being trashed is gone from it and the count.
        let trash = Trash {
            path: notes.join("soon.md"),
            identity: Trash::identity(&notes.join("soon.md")).unwrap(),
            command: "true".into(),
        };
        app.undo.replace(
            Instant::now() + Duration::from_secs(5),
            Removal::Trash(trash),
        );
        assert!(keys(&app).iter().all(|e| e.0 != "soon.md"));
        assert_eq!(app.due_counts(), (2, 1));
    }

    #[test]
    fn the_templates_drawer_lists_the_templates_directory() {
        let dir = TempDir::new("template-entries");
        let notes = dir.0.join("notes");
        let templates = template::dir(&notes);
        std::fs::create_dir_all(&templates).unwrap();
        std::fs::write(templates.join("meeting.md"), "# Meeting {date}\n\nagenda\n").unwrap();
        std::fs::write(
            templates.join("mail.md"),
            "+++\napps = [\"thunderbird\"]\ncolor = \"blue\"\n+++\n# Reply\n",
        )
        .unwrap();
        std::fs::write(templates.join("notes.txt"), "not a template").unwrap();
        std::fs::write(notes.join("note.md"), "a note\n").unwrap();
        let mut app = app_with_hidden(&dir.0, &[]);
        app.templates = Index::load(&templates).0;
        let entries = app.drawer_entries(drawer::Kind::Templates);
        assert_eq!(
            entries.iter().map(|e| e.key.as_str()).collect::<Vec<_>>(),
            ["mail.md", "meeting.md"]
        );
        assert!(entries.iter().all(|e| e.here && !e.overdue));
        assert_eq!(entries[1].title, "Meeting {date}");
        assert_eq!(entries[0].app, "thunderbird");
        assert_eq!(entries[1].app, "all apps");
        // The color is the template's own.
        assert_ne!(entries[0].color, entries[1].color);
        // They aren't notes: not in the index, nor the hidden count.
        assert!(app.index.get(Path::new("meeting.md")).is_none());
        assert_eq!(app.index.len(), 1);
        assert_eq!(app.templates.len(), 2);
        assert_eq!(app.hidden_counts(), (0, 0));
    }

    #[test]
    fn delayed_trash_leaves_the_file_until_commit() {
        let root = std::env::temp_dir().join(format!("wl-note-trash-test-{}", std::process::id()));
        std::fs::create_dir(&root).unwrap();
        struct Cleanup(PathBuf);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let _cleanup = Cleanup(root.clone());
        let note = |name: &str| {
            let path = root.join(name);
            std::fs::write(&path, "a note").unwrap();
            Trash {
                identity: Trash::identity(&path).unwrap(),
                path,
                command: "mv -- \"$1\" \"$1.trashed\"".into(),
            }
        };
        let mut slot = row::Undo::new();
        let now = Instant::now();
        let end = now + Duration::from_secs(5);
        let commit = |action| {
            if let Some(Removal::Trash(trash)) = action {
                trash_status(trash.spawn().unwrap().wait().unwrap()).unwrap();
            }
        };

        let undo = note("undo me.md");
        let untouched = undo.path.clone();
        let mtime = untouched.metadata().unwrap().modified().unwrap();
        commit(slot.replace(end, Removal::Trash(undo)));
        drop(slot.take());
        assert_eq!(untouched.metadata().unwrap().modified().unwrap(), mtime);

        for (i, event) in ["timeout", "new action", "shutdown"]
            .into_iter()
            .enumerate()
        {
            let trash = note(event);
            let path = trash.path.clone();
            commit(slot.replace(end, Removal::Trash(trash)));
            commit(slot.expire(now));
            assert!(path.exists(), "{event}");
            commit(match i {
                0 => slot.expire(end),
                1 => slot.replace(end, Removal::Hide(untouched.clone())),
                _ => slot.take(),
            });
            assert!(!path.exists(), "{event}");
            assert!(root.join(format!("{event}.trashed")).exists());
        }

        let replaced = note("replaced.md");
        std::fs::rename(&replaced.path, root.join("original.md")).unwrap();
        std::fs::write(&replaced.path, "a different note").unwrap();
        assert!(replaced.spawn().is_err());
        assert!(replaced.path.exists());
    }
}
