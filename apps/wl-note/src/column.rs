//! One output's column of notes: its layer surface, the scene on it, and
//! the pointer and keys on it.
//!
//! A layer surface anchored to the edge and both sides, as wide as a
//! sheet and its shadow (so revealing or opening never resizes it), with
//! an exclusive zone of 0, or of the edge band with `reserve-edge-band`.
//! The surface itself shows a transparent pixel, and its input region is
//! only what shows of the notes and the edge bands, so clicks anywhere
//! else go through.
//!
//! Each note is a sync subsurface showing its paper (papers.rs), placed by
//! the deck's springs (deck.rs). A paper is drawn at its natural size, its
//! side that comes out first `out` from the edge, and cut to the card's
//! length along the edge while that grows or shrinks; it reaches past the
//! surface and is cropped to it, so it never shows on a neighboring
//! output. Which paper follows the most the note is out for, now or
//! heading to (`Role`):
//!
//! - **Marker:** a small rounded strip, seen edge-on.
//! - **Header:** a tab: the note's margin with its title turned a
//!   quarter, a dashed crease; lifted under the pointer.
//! - **Sheet, revealed:** the whole sheet, tilted, with its title and
//!   text drawn on (cut with a fade), and its file bar.
//! - **Sheet, open:** straight, with the editable body drawn on the main
//!   thread, and the bar's icons above the paper.
//!
//! The open note zooms (deck.rs): its sheet grows out in all directions
//! to `zoom-width` × `zoom-height`, over its neighbors, and shrinks back.
//! Its paper is drawn once at the zoomed size and shown as two pieces of
//! it, its top and its foot, cut to the sheet's length as that grows, so
//! nothing is ever stretched; the text is laid out at the zoomed size
//! from the start, and cut to the sheet. The zoom button at the bottom
//! of the margin fades in while the pointer is on an open or revealed
//! sheet.
//!
//! The file bar's icons are subsurfaces too (thumbnails or type icons,
//! monochrome in the note's text color until hovered): the shelf button
//! first, then the newest files, with the hovered one's name beside them,
//! and on an open sheet the controls at its end. The shelf button swaps
//! the sheet's text for the shelf (shelf.rs): every file on boards, as
//! previews (or type icons) standing on them, scrolled by rows. Its
//! boards, prints and labels are subsurfaces at the tilted sheet's turned
//! centers, the boards drawn turned with it.
//!
//! An open note's image blocks (markdown.rs) show their pictures, as
//! prints like the shelf's, on subsurfaces under the text, placed at
//! their lines less the scroll and cropped to the text's rect: the
//! editor's buffer leaves their boxes empty (images.rs has their sizes,
//! known from the files' headers before their pixels come), so
//! scrolling and typing only move them. One that can't be shown is a
//! faint box with the broken-image icon and its name struck through.
//! A click on a picture puts the caret on its line, a double click opens
//! it, and dragging it offers the file.
//!
//! At header level a margin can be dragged along the column to reorder
//! it (deck.rs, reorder.rs): a press on a margin opens it on release,
//! unless the pointer moved along the edge first. A hidden note crumples
//! into the edge: its paper shrinks toward it and fades.
//!
//! An open drawer (drawer.rs) is the deck's open card under the key
//! `drawer::KEY`, last in the column: a kraft sheet whose margin names it
//! and whose body (the filter, the scope, the rows, drawn as one image by
//! drawerview.rs on the main thread, drawn again only when something
//! changed) takes the pointer and the keys. It is closed by a note opening,
//! its margin, Escape or its button; picking a row asks the program to
//! show the note again (`Act::Show`).
//!
//! The keyboard is only taken by an open note: opening asks for it
//! (`exclusive`), and once it has it, `on-demand` lets a click elsewhere
//! take it away while the note stays open. Closing gives it back.
//!
//! Frames are only drawn while a spring moves: an idle column costs
//! nothing.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use smithay_client_toolkit::{
    compositor::{FrameCallbackData, Region},
    seat::{
        keyboard::{KeyEvent, Keysym, Modifiers},
        pointer::{AxisScroll, BTN_LEFT, PointerEvent, PointerEventKind},
    },
    shell::{
        WaylandSurface,
        wlr_layer::{Anchor, KeyboardInteractivity, Layer, LayerSurface},
    },
};
use wayland_client::protocol::wl_data_device_manager::DndAction;
use wayland_client::{
    QueueHandle,
    protocol::{wl_buffer::WlBuffer, wl_output::WlOutput, wl_surface::WlSurface},
};
use wayland_protocols::wp::viewporter::client::wp_viewport::WpViewport;
use wl_shell_core::dnd::DragIcon;
use wl_shell_core::globals::{Globals, Ignore};
use wl_shell_core::reexports::calloop::RegistrationToken;
use wl_shell_core::{Core, FrameClock, Shell};
use wl_shell_log::warn;
use wl_shell_notes::due::{self, Local, Preset, TimeOfDay};
use wl_shell_notes::{Color, PRESETS};
use wl_shell_render::Image;
use wl_shell_render::doc::{self, Doc, DocStyle, Target};
use wl_shell_render::edit::{EditLayout, EditStyle, ImagePlace, LineImage, Pos};
use wl_shell_render::icons::NamedIcon;
use wl_shell_render::paper::{self, Paper};
use wl_shell_render::shadow::IconShadow;
use wl_shell_render::text::{self, Field, Text};
use wl_shell_render::worker::{Assets, PillRequest, PreviewKey};
use wl_shell_ui::anim::Spring;
use wl_shell_ui::cache::shm_buffer;
use wl_shell_ui::geom::clip;
use wl_shell_ui::{IRect, Rect, Sub, cache, lerp};

use crate::app::WlNote;
use crate::bar;
use crate::complete;
use crate::config::{ColumnLayout, Config, Edge, NoteLayer, dim};
use crate::deck::{Card, Deck, Group, Item, LIFT, Look, Metrics, On, Role};
use crate::draft::Draft;
use crate::drawer::{self, Drawer};
use crate::drawerview::{self, Lines};
use crate::files;
use crate::images;
use crate::markdown::{self, Content};
use crate::papers::{Papers, Sheet};
use crate::row::{self, Available, Button, Mode};
use crate::shelf::{self, Scroll};
use wl_shell_ui::field::Field as FilterField;

/// The text's distance from a sheet's body's sides, and from its top.
const PAD_X: f64 = 12.0;
const PAD_Y: f64 = 10.0;
/// How far papers reach behind the edge past how far they are out, so
/// a tilt or a lift never shows their end.
const BEHIND: f64 = 10.0;
/// How much larger than its markers a group's backdrop is, on each side.
const BACKDROP_PAD: f64 = 3.0;
/// Corner radii of tabs and sheets.
const TAB_RADIUS: f64 = 7.0;
const SHEET_RADIUS: f64 = 8.0;
/// A label starts this far from its margin's top.
const LABEL_PAD: f64 = 8.0;
/// The zoom button's slot at the bottom of a note's margin, in line with
/// the bar: the title and the crease end above it, and so does the light
/// of the sheet (the foot is flat paper, so a zoomed sheet's foot is the
/// same as the sheet's).
const FOOT_SLOT: f64 = 24.0;
/// The zoom button fades in and out over this.
const ZOOM_FADE: Duration = Duration::from_millis(100);
/// What the zoom button says it does.
const ZOOM_LABEL: &str = "Enlarge note";
const UNZOOM_LABEL: &str = "Restore note size";
/// Between a label's letters, ems.
const LABEL_SPACING: f32 = 0.12;
/// The font titles, labels and names are set in.
const UI_FONT: &str = "sans-serif";
/// The notice's line size, of the font size (a doc's level 2 heading).
const NOTICE_SCALE: f64 = 1.15;
/// File bar icons and the gap between them.
const ICON: f64 = 16.0;
const ICON_GAP: f64 = 8.0;
const COMPLETION_ROW: f64 = 24.0;
const COMPLETION_ROWS: usize = 6;
const ROW_ICON: u32 = 14;
const ROW_COUNT_ICON: u32 = 10;
const TRASH_RED: u32 = 0xcb3535ff;
const PALETTE_TIME: Duration = Duration::from_millis(150);
/// Name labels kept.
const LINES: usize = 48;
/// A wheel click or an arrow key scrolls this far.
const LINE: f64 = 40.0;
/// How far the pointer moves along the edge with a margin pressed before
/// it is dragged rather than clicked.
const DRAG_START: f64 = 6.0;
/// What a crumpled note shrinks to.
const CRUMPLED: f64 = 0.2;
/// A paper fades into the next smaller one (a sheet into its header, a
/// header into its marker) over this much of the last of its way in (and
/// out of it over the first of its way out).
const PAPER_FADE: f64 = 0.5;
/// Icons for files whose own aren't known (yet).
const FILE_ICONS: [&str; 3] = ["text-x-generic", "application-x-generic", "unknown"];
/// What the archive icon says it does.
const ARCHIVE_LABEL: &str = "Archive note";
/// What disabled note controls say when the note's settings are invalid.
const INVALID_SETTINGS_LABEL: &str = "Fix the note’s settings to use this control";
/// A file without a preview on the shelf: its type icon, this large.
const SHELF_ICON: f64 = 48.0;
/// A preview is a print: a white border, and a small shadow, which grows
/// as it is lifted.
const PRINT_BORDER: u32 = 2;
const PRINT_SHADOW: IconShadow = IconShadow {
    color: 0x00000048,
    softness: 3,
    offset: (0, 1),
};
const PRINT_LIFTED: IconShadow = IconShadow {
    color: 0x00000050,
    softness: 7,
    offset: (0, 4),
};
/// A shelf item's remove badge: a dark disc with a white cross and rim,
/// which reads on light and dark previews alike, red under the pointer.
/// It sits inside the print's top right corner, `REMOVE_INSET` in.
const REMOVE_SIZE: f64 = 18.0;
const REMOVE_INSET: f64 = 3.0;
const REMOVE_DISC: u32 = 0x1c1c1cd8;
const REMOVE_RIM: u32 = 0xffffffe0;
const REMOVE_SHADOW: IconShadow = IconShadow {
    color: 0x00000060,
    softness: 3,
    offset: (0, 1),
};
/// A picture fades in over this once its pixels are here.
const IMAGE_FADE: Duration = Duration::from_millis(120);
/// A picture that can't be shown: a faint box this tall, with this icon
/// and its name struck through.
const MISSING_HEIGHT: u32 = 40;
const MISSING_ICONS: [&str; 3] = ["image-missing", "image-x-generic", "unknown"];

/// The fonts on the main thread, loaded in the background.
pub type Fonts = Rc<RefCell<Option<Text>>>;

/// What the column looks like and how it behaves, from the config.
#[derive(Clone, Debug, PartialEq)]
pub struct Style {
    pub edge: Edge,
    pub layer: NoteLayer,
    pub metrics: Metrics,
    pub marker_radius: f64,
    /// Keep windows off the edge band.
    pub reserve_band: bool,
    pub file_bar: f64,
    pub reveal_delay: Duration,
    pub hide_delay: Duration,
    pub response: f64,
    row_buttons: Vec<Button>,
    pub shadow: Option<IconShadow>,
    /// Lifted headers' and sheets'.
    pub lifted: Option<IconShadow>,
    pub font: String,
    pub font_size: f64,
    pub link: u32,
    /// The `+` button's color and its plus's.
    pub plus_color: u32,
    pub plus_glyph: u32,
    /// Behind each group's markers (alpha 0: none).
    pub backdrop: u32,
    /// An overdue note's due time and clock.
    pub overdue: u32,
    /// The drawers' paper.
    pub drawer: u32,
    /// The shelf's boards.
    pub shelf: u32,
    /// The due presets' times of day.
    pub morning: TimeOfDay,
    pub evening: TimeOfDay,
    palette: [u32; PRESETS.len()],
    /// Image blocks show as pictures.
    pub images: bool,
}

impl Style {
    pub fn new(config: &Config, layout: ColumnLayout) -> Self {
        let theme = config.theme();
        let (white, ink) = theme.preset("white");
        Self {
            edge: layout.edge,
            layer: layout.layer,
            metrics: Metrics {
                marker_width: config.column.marker_width as f64,
                marker_length: config.column.marker_length as f64,
                marker_gap: config.column.marker_gap as f64,
                band: config.column.edge_band as f64,
                padding: config.column.marker_padding as f64,
                header: config.column.header as f64,
                header_length: config.column.header_length as f64,
                sheet_width: config.sheet.width as f64,
                sheet_height: config.sheet.height as f64,
                plus: 22.0,
                group_gap: config.column.group_gap as f64,
                backdrop_headers: config.column.group_backdrop_headers,
                zoom_width: config.sheet.zoom_width as f64,
                zoom_height: config.sheet.zoom_height as f64,
            },
            marker_radius: config.column.marker_radius as f64,
            reserve_band: config.column.reserve_edge_band,
            file_bar: config.sheet.file_bar as f64,
            reveal_delay: Duration::from_millis(config.column.reveal_delay as u64),
            hide_delay: Duration::from_millis(config.column.hide_delay as u64),
            response: config.column.response as f64,
            row_buttons: config.row.buttons.clone(),
            shadow: config.shadow(),
            lifted: config.lifted_shadow(),
            font: config.sheet.font.clone(),
            font_size: config.sheet.font_size as f64,
            link: theme.link_color,
            plus_color: (white & !0xff) | 0xe6,
            plus_glyph: (ink & !0xff) | 0xb0,
            backdrop: theme.group_backdrop,
            overdue: theme.overdue,
            drawer: config.drawer_color(),
            shelf: config.shelf_color(),
            morning: config.due.morning,
            evening: config.due.evening,
            palette: PRESETS.map(|name| config.paper_color(Some(&Color::Preset(name)))),
            images: config.sheet.images,
        }
    }

    /// Whether going from `self` to `new` takes a new surface.
    pub fn needs_new_surface(&self, new: &Style) -> bool {
        self.edge != new.edge || self.layer != new.layer
    }

    /// The surface's width: a zoomed sheet and its shadow, so zooming
    /// never resizes it either.
    fn width(&self) -> u32 {
        let reach = (self.lifted.or(self.shadow)).map_or(0, |s| s.pad()) as f64;
        let w = self.metrics.sheet_width.max(self.metrics.zoom_width);
        (w + 2.0 * reach + 16.0).ceil() as u32
    }

    fn doc_style(&self, color: u32) -> DocStyle {
        DocStyle {
            font: self.font.clone(),
            heading_font: Some(UI_FONT.into()),
            size: self.font_size,
            color,
            link: self.link,
        }
    }

    /// The labels' and names' text style.
    fn small(&self, color: u32) -> text::Style {
        text::Style {
            font: UI_FONT.into(),
            size: (self.font_size * 0.8).max(9.0),
            color,
            background: 0,
        }
    }

    /// A line of the notice above the open note's text.
    fn notice_line(&self) -> f64 {
        text::line_height(self.font_size * NOTICE_SCALE) as f64
    }

    /// A sheet's size, folded.
    fn sheet(&self) -> Size {
        Size {
            w: self.metrics.sheet_width,
            h: self.metrics.sheet_height,
        }
    }

    /// The body's width of a sheet `w` wide: beside the margin.
    fn body_w(&self, w: f64) -> f64 {
        w - self.metrics.header
    }

    /// The width text wraps at on a sheet `w` wide.
    fn content_w(&self, w: f64) -> f64 {
        (self.body_w(w) - 2.0 * PAD_X).max(20.0)
    }

    /// The exclusive zone: the edge band, if reserved.
    fn exclusive_zone(&self) -> i32 {
        match self.reserve_band {
            true => self.metrics.band.round() as i32,
            false => 0,
        }
    }
}

/// A sheet's size, logical pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Size {
    w: f64,
    h: f64,
}

/// Whether the open note can be pinned to the context's window.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Pin {
    /// There is no window to pin to.
    None,
    /// Its frontmatter is broken: it isn't edited.
    Locked,
    /// Not pinned to it; the window's app ID.
    Unpinned(String),
    /// Pinned; unpinning leaves it global.
    Pinned { global_after: bool },
    /// Promote a scratch note to an ordinary note.
    Keep,
}

/// A file on a note.
#[derive(Clone, Debug, PartialEq)]
pub struct FileLink {
    pub path: PathBuf,
    /// For a relative stash entry, its spelling in frontmatter.
    relative: Option<PathBuf>,
    pub exists: bool,
    /// Its size, if it is a file, and when it was last modified.
    pub size: Option<u64>,
    pub mtime: Option<std::time::SystemTime>,
}

impl FileLink {
    /// `path` as it is on disk now.
    pub fn of(path: PathBuf) -> Self {
        let meta = std::fs::metadata(&path).ok();
        Self {
            exists: meta.is_some(),
            size: meta.as_ref().filter(|m| m.is_file()).map(|m| m.len()),
            mtime: meta.and_then(|m| m.modified().ok()),
            path,
            relative: None,
        }
    }

    pub fn in_stash(dir: &Path, path: &Path) -> Self {
        let mut file = Self::of(dir.join(path));
        file.relative = path.is_relative().then(|| path.to_path_buf());
        file
    }

    fn stash_path(&self) -> &Path {
        self.relative.as_deref().unwrap_or(&self.path)
    }
}

/// A note to show: its card, and what is on it.
#[derive(Clone)]
pub struct Shown {
    pub item: Item,
    pub content: Rc<Content>,
    /// Its text color.
    pub text: u32,
    /// The stash's existing files, oldest first.
    pub files: Vec<FileLink>,
    pub stash_undo: Option<bar::StashUndo>,
    /// The files of its image blocks.
    pub images: Vec<FileLink>,
    /// Its folder, which relative paths in it are from.
    pub dir: PathBuf,
    pub pin: Pin,
    pub color: Color,
    pub due: Option<DueShown>,
}

/// A note's due time as its sheet shows it.
#[derive(Clone, Debug, PartialEq)]
pub struct DueShown {
    /// "Due Fri 20 Nov 09:00".
    pub label: String,
    pub overdue: bool,
}

/// What the column knows of a note shown.
struct NoteView {
    content: Rc<Content>,
    text: u32,
    files: Vec<FileLink>,
    stash_undo: Option<bar::StashUndo>,
    images: Vec<FileLink>,
    dir: PathBuf,
    pin: Pin,
    color: Color,
    paper: u32,
    scratch: bool,
    due: Option<DueShown>,
    /// The color of its marker and margin, if not the paper's.
    accent: Option<u32>,
}

/// What a pointer event or a key asks of the program.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Act {
    /// Open this note.
    Open(String),
    /// Close the open note.
    Close,
    /// Toggle this note's n-th checkbox.
    Task(String, u32),
    /// Open this note's n-th link.
    Link(String, u32),
    OpenLink(String, String),
    Save,
    QueueSave,
    Reload,
    KeepMine,
    Copy(String),
    Paste(u64),
    /// Open this note in the editor.
    Edit(String),
    /// Make a new note.
    New(bool),
    Row(Button),
    /// Keep as an app note (optionally matching its title).
    Keep(String, bool),
    /// Keep at this gap in the app or global group.
    KeepAt(String, Group, Vec<String>, usize),
    /// Open this file.
    File(PathBuf),
    /// Remove the selected paths, or the whole stash after Select All.
    RemoveFiles(String, Option<Vec<PathBuf>>),
    UndoFiles(String, u64),
    /// Pin this note to the context's app (or, with true, its window).
    Pin(String, bool),
    /// Unpin it from the context's window.
    Unpin(String),
    /// Hide this note.
    Hide(String),
    /// Show this hidden note again, and open it (or not).
    Show(String, bool),
    /// Make a new note from this template (a path in `.templates`).
    Template(String),
    Color(String, Color),
    /// Set this note's due time (a TOML date or datetime), or with None
    /// clear it.
    Due(String, Option<String>),
    Trash(String),
    /// Take a screenshot onto this note.
    Screenshot(String),
    /// Zoom this note, opening it, or zoom it back.
    Zoom(String),
    /// This note was dropped at this slot of these notes (the group it
    /// lands in, in order).
    Reorder(String, Vec<String>, usize),
}

/// The column's timers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Timer {
    /// The pointer rested on a margin: reveal it.
    Reveal,
    /// The pointer left the column: back to markers.
    Hide,
    Trash,
    RowRest,
    RowHide,
}

/// A card's subsurface, and the paper it shows.
struct Slot {
    key: String,
    sub: Sub,
    /// A zoomed sheet's foot: its paper is shown as two pieces, `sub`
    /// the top and this the foot (see `zoom_pieces`).
    foot: Sub,
    /// Its marker, under a header as that fades into it or out of it.
    under: Sub,
    /// The paper shown, and its sheet.
    shown: Option<(Paper, Sheet)>,
    /// Where its paper is on the surface (unclipped).
    paper: Rect,
    /// Where it takes the pointer, if it does.
    hit: Option<Rect>,
}

/// A body viewport already drawn; animation only repositions it.
struct BodyShown {
    image: Sized,
    scroll: f64,
}

/// A picture in the open note's text: its file, as it was when laid
/// out, and where its box is in the text (logical pixels from its top
/// left, before scrolling).
struct BodyImage {
    line: usize,
    path: PathBuf,
    mtime: Option<SystemTime>,
    /// It can't be shown (it isn't there, or isn't an image).
    missing: bool,
    place: ImagePlace,
}

/// A buffer and its logical size.
#[derive(Clone)]
struct Sized {
    buffer: WlBuffer,
    w: f64,
    h: f64,
}

/// What of a sheet's file bar is somewhere.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BarHit {
    /// The n-th file's icon.
    File(usize),
    RemoveFile(usize),
    UndoFiles,
    /// The shelf button (the back button, on the shelf).
    Shelf,
    Color,
    Swatch(Color),
    /// The clock that opens the due choices.
    Clock,
    /// One of the due choices (None: clear it).
    Due(Option<Preset>),
    Trash,
    Archive,
    Pin,
    /// The camera: a screenshot onto the note.
    Screenshot,
    /// The zoom button at the bottom of the margin.
    Zoom,
}

/// Where the parts of a sheet's file bar are, on the surface.
struct BarLayout {
    /// The shelf button, and the count on it: how many files the note
    /// has (0 on the shelf).
    shelf: Option<(usize, Rect)>,
    color: Option<Rect>,
    swatches: Vec<(Color, Rect)>,
    clock: Option<Rect>,
    due_row: Vec<(Option<Preset>, Rect)>,
    trash: Option<Rect>,
    archive: Option<Rect>,
    pin: Option<Rect>,
    /// The camera, on an open sheet's bar and on the shelf's caption line.
    cameras: Vec<Rect>,
    /// The zoom button: its slot (where it is hit) and its icon.
    zoom: Option<(Rect, Rect)>,
    stash_undo: Option<Rect>,
    hit_pad: f64,
    /// Where names go: from `name_x`, up to `name_end`, centered on
    /// `mid`.
    name_x: f64,
    name_end: f64,
    mid: f64,
}

/// A bar's subsurfaces.
struct BarSubs {
    icons: Vec<Sub>,
    badge: Sub,
    name: Sub,
    /// A hovered control's tooltip.
    tip: Sub,
    archive: Sub,
    pin: Sub,
    labels: Vec<Sub>,
    /// The shelf's boards, prints and labels, bottom first.
    shelf: Vec<Sub>,
}

/// The shelf on the open or revealed sheet: whose, how far it is
/// scrolled, and the item the keyboard is on (its place, newest first).
struct ShelfView {
    key: String,
    scroll: Scroll,
    cursor: Option<usize>,
}

impl ShelfView {
    fn new(key: &str) -> Self {
        Self {
            key: key.into(),
            scroll: Scroll::default(),
            cursor: None,
        }
    }
}

struct FileSelection {
    key: String,
    paths: HashSet<PathBuf>,
    all: bool,
}

/// The zoom button of the sheet the pointer is on (or was): it fades in
/// while the pointer is on it, and out once it leaves.
#[derive(Clone, Debug, PartialEq)]
struct ZoomButton {
    key: String,
    shown: bool,
    /// Since then, from how much it showed.
    since: Instant,
    from: f64,
}

impl ZoomButton {
    /// How much it shows at `now`, 0 to 1.
    fn alpha(&self, now: Instant) -> f64 {
        let t = now.saturating_duration_since(self.since).as_secs_f64();
        let t = (t / ZOOM_FADE.as_secs_f64()).clamp(0.0, 1.0);
        match self.shown {
            true => self.from + (1.0 - self.from) * t,
            false => self.from * (1.0 - t),
        }
    }

    fn fading(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.since) < ZOOM_FADE
    }

    /// The pointer is on `key`'s sheet (or on none): the button shown
    /// follows, from how much it shows at `now`. Returns whether that
    /// changed anything.
    fn follow(button: &mut Option<ZoomButton>, key: Option<&str>, now: Instant) -> bool {
        match (button.as_mut(), key) {
            (Some(g), Some(k)) if g.key == k => {
                if g.shown {
                    return false;
                }
                (g.from, g.since, g.shown) = (g.alpha(now), now, true);
                true
            }
            (Some(g), None) => {
                if !g.shown {
                    return false;
                }
                (g.from, g.since, g.shown) = (g.alpha(now), now, false);
                true
            }
            (_, Some(k)) => {
                *button = Some(ZoomButton {
                    key: k.into(),
                    shown: true,
                    since: now,
                    from: 0.0,
                });
                true
            }
            (None, None) => false,
        }
    }
}

/// A shelf's board as drawn, for its width, tilt, color and scale: the
/// image is centered on the board's (turned) center.
struct BoardImage {
    key: (i32, u64, u32, i32),
    image: Sized,
}

/// A part of the shelf: a buffer at `rect`, showing `src` of it.
struct Piece {
    buffer: WlBuffer,
    rect: Rect,
    src: Option<[f64; 4]>,
    alpha: f64,
}

/// A press on a margin or a revealed sheet: a click, or the start of a
/// drag.
struct Press {
    key: String,
    /// Where it was.
    x: f64,
    y: f64,
    /// From the pointer to the card's center, along the edge, once
    /// dragged.
    offset: f64,
    /// On a revealed sheet: a click there does what it does on it.
    revealed: bool,
    dragging: bool,
}

struct FilePress {
    key: String,
    path: PathBuf,
    at: (f64, f64),
    serial: u32,
    ctrl: bool,
    stash: bool,
}

pub struct FileDrag {
    key: String,
    /// A shelf or bar drag can write links; an inline image drag only exports the file.
    pub links: Option<String>,
}

/// A drop is resolved against the sheet at button release, not when the
/// data (or a copy) arrives. Only reuse the offset in the same text.
pub enum FileTarget {
    New,
    NewScratch,
    NewGlobal,
    /// A template of the open Templates drawer: a new note from it, with
    /// the files linked.
    Template(String),
    Note {
        key: String,
        editor: Option<(usize, String)>,
    },
}

/// A name label: its text, color, width and whether it is struck
/// through, a tooltip, or a count on a button (smaller).
#[derive(Clone, Debug, PartialEq)]
struct LineKey {
    text: String,
    color: u32,
    width: i32,
    strike: bool,
    tooltip: bool,
    badge: bool,
}

impl LineKey {
    fn style(&self, style: &Style) -> text::Style {
        let mut style = style.small(self.color);
        if self.tooltip {
            style.background = 0x202020e6;
        }
        if self.badge {
            style.size = (style.size * 0.75).max(7.0);
        }
        style
    }
}

struct RowSlot {
    disc: Sub,
    glyph: Sub,
    count: Sub,
    out: Spring,
}

/// What of the drawer's body is somewhere.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DrawerHit {
    Filter,
    Scope,
    /// The n-th row in view.
    Row(usize),
    /// The button (the trash icon, or the ✓) on the n-th row in view.
    Action(usize),
}

/// The open drawer.
struct DrawerState {
    drawer: Drawer,
    /// The filter, being typed.
    filter: FilterField,
    /// How far the filter is scrolled sideways.
    field_scroll: f64,
    hover: Option<DrawerHit>,
    /// Wheel movement not yet a row.
    wheel: f64,
}

/// What picking the row of the note `key` in a drawer of `kind` asks for
/// (`ctrl` held): a hidden note is shown again, and opened unless Ctrl
/// leaves the drawer to bring back several; a due note is opened (shown
/// again if it is hidden); a template makes a new note.
fn pick(kind: drawer::Kind, key: String, ctrl: bool) -> Act {
    match kind {
        drawer::Kind::Hidden => Act::Show(key, !ctrl),
        drawer::Kind::Due => Act::Show(key, true),
        drawer::Kind::Templates => Act::Template(key),
    }
}

#[derive(Clone, Copy)]
enum CompletionRow {
    File(usize),
    Note(usize),
}

#[derive(Default)]
struct CompletionView {
    query: Option<(complete::Kind, String)>,
    notes: Vec<complete::NoteTarget>,
    rows: Vec<CompletionRow>,
    selected: usize,
    top: usize,
    hits: Vec<(usize, Rect)>,
    subs: Vec<Sub>,
    background: Option<((i32, i32, u32, i32), Sized)>,
}

pub struct Column {
    pub output: WlOutput,
    /// The output's key.
    pub name: String,
    /// Its connector name, which the output stream's lines use.
    pub connector: Option<String>,
    layer: LayerSurface,
    viewport: WpViewport,
    transparent: WlBuffer,
    no_input: Region,
    g: Rc<Globals>,
    qh: QueueHandle<Shell<WlNote>>,
    style: Style,
    papers: Rc<RefCell<Papers>>,
    assets: Rc<Assets>,
    fonts: Fonts,
    width: u32,
    height: u32,
    scale: i32,
    configured: bool,
    deck: Deck,
    notes: HashMap<String, NoteView>,
    slots: Vec<Slot>,
    plus: Sub,
    /// Each group's backdrop, by `Group`: its top, middle and bottom.
    backdrops: [[Sub; 3]; Group::ALL.len()],
    /// The backdrops' buffer: a rounded rect cut in three, and what it
    /// was drawn for (scale, color, width, radius).
    backdrop_shown: Option<((i32, u32, i32, i32), WlBuffer)>,
    /// The `+` button's buffer, and the scale it was drawn at.
    plus_shown: Option<(i32, WlBuffer, paper::Rendered)>,
    /// Where the `+` button is, while it takes the pointer.
    plus_rect: Option<Rect>,
    row_slots: [RowSlot; Button::ALL.len()],
    row_label: Sub,
    row_label_for: Option<Button>,
    row_disc: Option<Sized>,
    row_hits: Vec<(Button, Rect)>,
    row_hold: Option<Rect>,
    row_available: Available,
    row_mode: Mode,
    row_last: Mode,
    row_drag: bool,
    row_timer: Option<(Timer, RegistrationToken)>,
    /// The open note's text and bar; the revealed note's bar.
    text: Sub,
    open_bar: BarSubs,
    reveal_bar: BarSubs,
    /// The buffer `text` shows.
    text_shown: Option<WlBuffer>,
    /// The notes to show, without the drawer.
    items: Vec<Item>,
    /// The drawer, while open (a card of the deck, `drawer::KEY`), the
    /// kind it last was (its margin shows it while it leaves), its body
    /// as drawn, and whether that is out of date.
    drawer: Option<DrawerState>,
    drawer_kind: drawer::Kind,
    drawer_shown: Option<Sized>,
    drawer_dirty: bool,
    drawer_lines: Lines,
    pub draft: Option<Draft>,
    completion: CompletionView,
    layout: EditLayout,
    links: Vec<String>,
    body_shown: Option<BodyShown>,
    /// The pictures in the open note's text, their subsurfaces (under
    /// the text; the missing ones' icons and names too), their previews
    /// (None: there is none) and when those arrived (they fade in).
    body_images: Vec<BodyImage>,
    image_subs: Vec<Sub>,
    image_previews: HashMap<PreviewKey, Option<Sized>>,
    image_arrived: HashMap<PreviewKey, Instant>,
    /// Images' sizes in pixels.
    dims: images::Dims,
    notice: Sub,
    notice_shown: Option<(String, Sized)>,
    body_dirty: bool,
    follow_caret: bool,
    focused: bool,
    selecting: bool,
    last_click: Option<(Instant, f64, f64, u8)>,
    goal_x: Option<f64>,
    paste_serial: u64,
    /// Replaced buffers, destroyed by `trim` once not shown.
    stale: Vec<WlBuffer>,
    /// How far the open note's text is scrolled.
    scroll: f64,
    /// Files' icon names (thumbnail first), and those asked for.
    file_icons: HashMap<PathBuf, Vec<String>>,
    asked_icons: HashSet<PathBuf>,
    /// Icons as decoded (None: there is none), and as buffers, plain
    /// (None) or tinted.
    icons: HashMap<NamedIcon, Option<Arc<Image>>>,
    icon_buffers: HashMap<(NamedIcon, Option<u32>), WlBuffer>,
    /// Name labels, most recently used first; None: asked for.
    lines: Vec<(LineKey, Option<Sized>)>,
    /// What the bars hover.
    bar_hover: Option<(String, BarHit)>,
    selected_files: Option<FileSelection>,
    file_press: Option<FilePress>,
    file_drag: Option<FileDrag>,
    trash: bar::Trash,
    palette_since: Option<Instant>,
    /// The due choices are out, since then.
    due_since: Option<Instant>,
    dots: HashMap<(u32, u32, bool), WlBuffer>,
    /// The shelves on the open and revealed sheets, respectively.
    all_files: [Option<ShelfView>; 2],
    /// Previews asked for: None if a file has none.
    previews: HashMap<PreviewKey, Option<Sized>>,
    boards: Vec<BoardImage>,
    /// The selection's and the keyboard's backdrop on the shelf, and its
    /// size, color and scale.
    highlight: Option<((i32, i32, u32, i32), WlBuffer)>,
    /// The shelf's remove badge at a scale: as it rests, and hovered;
    /// where its image reaches past it.
    remove_badge: Option<(i32, [WlBuffer; 2], wl_shell_render::shadow::Rect)>,
    /// The shelf item lifted under the pointer, since then; the one that
    /// settles back, since then, from how far up it was.
    lifted: Option<(String, usize, Instant, f64)>,
    settling: Option<(String, usize, Instant, f64)>,
    /// The surfaces' order last applied, bottom first.
    stacking: Vec<WlSurface>,
    /// The input region last set.
    input: Option<Vec<IRect>>,
    /// Where the pointer is on the surface, while it is.
    pointer: Option<(f64, f64)>,
    /// The note waiting to be revealed, and its timer.
    reveal: Option<(String, RegistrationToken)>,
    hide: Option<RegistrationToken>,
    /// A press on a margin, until released.
    press: Option<Press>,
    keyboard: KeyboardInteractivity,
    frame_pending: bool,
    /// The time of the last frame drawn while anything moves.
    clock: FrameClock,
    /// Buffers attached by the last frame.
    attached: Vec<WlBuffer>,
    /// On its way out, e.g. to another output: its notes slide away, and
    /// the program drops it once they are gone (`retired`).
    pub retiring: bool,
    /// Out of the way of a screenshot.
    stow: Stow,
    /// Frame callbacks asked for and done.
    frames: (u64, u64),
    /// The zoom button shown.
    zoom_button: Option<ZoomButton>,
    /// The open note's text was laid out for a sheet this size.
    laid_for: Option<Size>,
    /// Zooming this note waits for its zoomed paper.
    zoom_pending: Option<String>,
}

/// Whether the column is out of the way of a screenshot: nothing of it
/// shows and nothing takes input, while its state (the open note, the
/// shelf) stays for when it comes back.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stow {
    Shown,
    /// Hidden by the commit whose frame callback is the n-th asked for.
    Hiding(u64),
    /// That commit is on screen.
    Hidden,
}

impl BarSubs {
    fn new(
        g: &Globals,
        parent: &WlSurface,
        no_input: &Region,
        qh: &QueueHandle<Shell<WlNote>>,
    ) -> Self {
        Self {
            icons: Vec::new(),
            badge: Sub::new(g, parent, no_input, qh),
            name: Sub::new(g, parent, no_input, qh),
            tip: Sub::new(g, parent, no_input, qh),
            pin: Sub::new(g, parent, no_input, qh),
            archive: Sub::new(g, parent, no_input, qh),
            labels: Vec::new(),
            shelf: Vec::new(),
        }
    }

    fn clear(&mut self) {
        for s in (self.icons.iter_mut())
            .chain(&mut self.labels)
            .chain(&mut self.shelf)
            .chain([
                &mut self.badge,
                &mut self.name,
                &mut self.tip,
                &mut self.archive,
                &mut self.pin,
            ])
        {
            s.clear();
        }
    }

    /// Show `plan` (or nothing), with `new` making icon subsurfaces as
    /// needed. Returns the label buffers it attached.
    fn apply(&mut self, plan: Option<BarPlan>, mut new: impl FnMut() -> Sub) -> Vec<WlBuffer> {
        let Some(plan) = plan.filter(|p| p.alpha > 0.0) else {
            self.clear();
            return Vec::new();
        };
        while self.icons.len() < plan.icons.len() {
            self.icons.push(new());
        }
        for (i, sub) in self.icons.iter_mut().enumerate() {
            match plan.icons.get(i) {
                Some((buffer, rect, a)) => sub.present(buffer.as_ref(), *rect, plan.alpha * a),
                None => sub.clear(),
            }
        }
        while self.labels.len() < plan.labels.len() {
            self.labels.push(new());
        }
        for (i, sub) in self.labels.iter_mut().enumerate() {
            match plan.labels.get(i) {
                Some((buffer, rect, a)) => sub.present(Some(buffer), *rect, plan.alpha * a),
                None => sub.clear(),
            }
        }
        let one = |sub: &mut Sub, part: &Option<(WlBuffer, Rect)>| match part {
            Some((buffer, rect)) => sub.present(Some(buffer), *rect, plan.alpha),
            None => sub.clear(),
        };
        one(&mut self.badge, &plan.badge);
        one(&mut self.name, &plan.name);
        one(&mut self.tip, &plan.tip);
        let icon = |sub: &mut Sub, part: &Option<(Option<WlBuffer>, Rect, f64)>| match part {
            Some((buffer, rect, a)) => sub.present(buffer.as_ref(), *rect, plan.alpha * a),
            None => sub.clear(),
        };
        icon(&mut self.archive, &plan.archive);
        icon(&mut self.pin, &plan.pin);
        while self.shelf.len() < plan.shelf.len() {
            self.shelf.push(new());
        }
        for (i, sub) in self.shelf.iter_mut().enumerate() {
            match plan.shelf.get(i) {
                Some(p) if plan.alpha * p.alpha > 0.0 => {
                    sub.show(&p.buffer);
                    sub.crop(p.src);
                    sub.place(IRect::round(p.rect));
                    sub.set_alpha(plan.alpha * p.alpha);
                    sub.commit();
                }
                _ => sub.clear(),
            }
        }
        (plan.badge.iter().chain(&plan.name).chain(&plan.tip))
            .map(|(b, _)| b.clone())
            .chain(plan.labels.iter().map(|(b, _, _)| b.clone()))
            .chain(plan.shelf.iter().map(|p| p.buffer.clone()))
            .collect()
    }
}

impl Column {
    /// An empty column on `output` (named `name`, whose connector is
    /// `connector`, if it has one) at `scale`.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        core: &Core<WlNote>,
        output: WlOutput,
        name: String,
        connector: Option<String>,
        scale: i32,
        style: Style,
        papers: Rc<RefCell<Papers>>,
        assets: Rc<Assets>,
        fonts: Fonts,
    ) -> std::io::Result<Self> {
        let g = core.g.clone();
        let qh = core.qh.clone();
        let transparent = cache::color_buffer(&g, 0, &qh)?;
        let no_input = Region::new(&g.compositor).map_err(std::io::Error::other)?;
        let surface = g.compositor.create_surface(&qh);
        let viewport = g.viewporter.get_viewport(&surface, &qh, Ignore);
        let layer = match style.layer {
            NoteLayer::Top => Layer::Top,
            NoteLayer::Overlay => Layer::Overlay,
        };
        let layer = (g.layer_shell).create_layer_surface(
            &qh,
            surface,
            layer,
            Some("wl-note"),
            Some(&output),
        );
        let side = match style.edge {
            Edge::Left => Anchor::LEFT,
            Edge::Right => Anchor::RIGHT,
        };
        layer.set_anchor(side | Anchor::TOP | Anchor::BOTTOM);
        layer.set_size(style.width(), 0);
        layer.set_exclusive_zone(style.exclusive_zone());
        layer.set_keyboard_interactivity(KeyboardInteractivity::None);
        // Nothing takes input until there are notes.
        (layer.wl_surface()).set_input_region(Some(no_input.wl_region()));
        // Mapped on configure.
        layer.commit();
        let parent = layer.wl_surface().clone();
        let sub = || Sub::new(&g, &parent, &no_input, &qh);
        let (plus, text, notice) = (sub(), sub(), sub());
        let row_slots = std::array::from_fn(|i| RowSlot {
            disc: sub(),
            glyph: sub(),
            count: sub(),
            out: Spring::new(0.0, style.response + i as f64 * 35.0),
        });
        let row_label = sub();
        let backdrops = std::array::from_fn(|_| std::array::from_fn(|_| sub()));
        let open_bar = BarSubs::new(&g, &parent, &no_input, &qh);
        let reveal_bar = BarSubs::new(&g, &parent, &no_input, &qh);
        let deck = Deck::new(style.metrics, style.response);
        let column = Self {
            output,
            name,
            connector,
            layer,
            viewport,
            transparent,
            no_input,
            g,
            qh,
            style,
            papers,
            assets,
            fonts,
            width: 0,
            height: 0,
            scale: scale.max(1),
            configured: false,
            deck,
            notes: HashMap::new(),
            slots: Vec::new(),
            plus,
            backdrops,
            backdrop_shown: None,
            plus_shown: None,
            plus_rect: None,
            row_slots,
            row_label,
            row_label_for: None,
            row_disc: None,
            row_hits: Vec::new(),
            row_hold: None,
            row_available: Available::default(),
            row_mode: Mode::Closed,
            row_last: Mode::Closed,
            row_drag: false,
            row_timer: None,
            text,
            open_bar,
            reveal_bar,
            text_shown: None,
            items: Vec::new(),
            drawer: None,
            drawer_kind: drawer::Kind::Hidden,
            drawer_shown: None,
            drawer_dirty: true,
            drawer_lines: Lines::default(),
            draft: None,
            completion: CompletionView::default(),
            layout: EditLayout::default(),
            links: Vec::new(),
            body_shown: None,
            body_images: Vec::new(),
            image_subs: Vec::new(),
            image_previews: HashMap::new(),
            image_arrived: HashMap::new(),
            dims: images::Dims::default(),
            notice,
            notice_shown: None,
            body_dirty: true,
            follow_caret: false,
            focused: false,
            selecting: false,
            last_click: None,
            goal_x: None,
            paste_serial: 0,
            stale: Vec::new(),
            scroll: 0.0,
            file_icons: HashMap::new(),
            asked_icons: HashSet::new(),
            icons: HashMap::new(),
            icon_buffers: HashMap::new(),
            lines: Vec::new(),
            bar_hover: None,
            selected_files: None,
            file_press: None,
            file_drag: None,
            trash: bar::Trash::default(),
            palette_since: None,
            due_since: None,
            dots: HashMap::new(),
            all_files: [None, None],
            previews: HashMap::new(),
            boards: Vec::new(),
            highlight: None,
            remove_badge: None,
            lifted: None,
            settling: None,
            stacking: Vec::new(),
            input: None,
            pointer: None,
            reveal: None,
            hide: None,
            press: None,
            keyboard: KeyboardInteractivity::None,
            frame_pending: false,
            clock: FrameClock::default(),
            attached: Vec::new(),
            retiring: false,
            stow: Stow::Shown,
            frames: (0, 0),
            zoom_button: None,
            laid_for: None,
            zoom_pending: None,
        };
        column.ask_standard_icons();
        Ok(column)
    }

    pub fn surface(&self) -> &WlSurface {
        self.layer.wl_surface()
    }

    pub fn is(&self, layer: &LayerSurface) -> bool {
        self.layer.wl_surface() == layer.wl_surface()
    }

    pub fn style(&self) -> &Style {
        &self.style
    }

    /// The open note, if any.
    pub fn open_key(&self) -> Option<&str> {
        self.deck.open().filter(|k| *k != drawer::KEY)
    }

    /// Zoom the open note, or zoom it back (a drawer doesn't zoom). It
    /// starts growing once its zoomed paper is drawn (`start_zoom`), so
    /// it never grows showing its small one.
    pub fn toggle_zoom(&mut self) {
        let Some(key) = self.open_key().map(String::from) else {
            return;
        };
        if self.deck.zoomed() {
            self.deck.set_zoom(false);
        } else if self.zoom_pending.take().is_none() {
            self.zoom_pending = Some(key);
        }
        self.kick();
    }

    /// Start the zoom asked for, once the open note's zoomed paper is
    /// ready (it is asked for meanwhile). It is given up if the note
    /// closed.
    fn start_zoom(&mut self) {
        let Some(key) = &self.zoom_pending else {
            return;
        };
        if self.open_key() != Some(key.as_str()) {
            self.zoom_pending = None;
            return;
        }
        let Some(card) = self.deck.cards().iter().find(|c| c.key == *key) else {
            return;
        };
        let paper = self.sheet_paper(card, self.zoom_sheet());
        if self.papers.borrow_mut().get(&paper).is_some() {
            self.zoom_pending = None;
            self.deck.set_zoom(true);
        }
    }

    /// Retiring, and its notes are gone (or were never shown): it can go.
    pub fn retired(&self) -> bool {
        self.retiring && (!self.configured || (self.deck.cards().is_empty() && !self.deck.moving()))
    }

    /// `key` is being hidden: it crumples into the edge as it leaves.
    pub fn crumple(&mut self, key: &str) {
        self.deck.crumple(key);
        self.kick();
    }

    /// The notes shown, in order.
    pub fn keys(&self) -> impl Iterator<Item = &str> {
        (self.deck.cards().iter())
            .filter(|c| !c.leaving && c.key != drawer::KEY)
            .map(|c| c.key.as_str())
    }

    /// The notes whose file bars are visible, and the files they show.
    pub fn visible_files(&self) -> impl Iterator<Item = (&str, &Path, &[FileLink])> {
        [self.deck.open(), self.deck.revealed()]
            .into_iter()
            .flatten()
            .filter_map(|key| {
                let note = self.notes.get(key)?;
                Some((key, note.dir.as_path(), note.files.as_slice()))
            })
    }

    /// A new style (`needs_new_surface` is false for it).
    pub fn set_style(&mut self, style: Style) {
        if style == self.style {
            return;
        }
        self.layer.set_size(style.width(), 0);
        self.layer.set_exclusive_zone(style.exclusive_zone());
        self.deck.set_metrics(style.metrics, style.response);
        self.style = style;
        self.forget_drawn();
        // The drawer's paper.
        if self.drawer.is_some() {
            self.sync_deck();
        }
        self.kick();
    }

    pub fn configure(&mut self, width: u32, height: u32) {
        let first = !self.configured;
        self.configured = true;
        (self.width, self.height) = (width, height);
        if width > 0 && height > 0 {
            self.viewport.set_destination(width as i32, height as i32);
        }
        if first {
            let surface = self.layer.wl_surface();
            surface.attach(Some(&self.transparent), 0, 0);
            surface.damage_buffer(0, 0, i32::MAX, i32::MAX);
        }
        self.deck.resize(height as f64);
        self.render();
    }

    pub fn set_scale(&mut self, scale: i32) {
        if scale < 1 || scale == self.scale {
            return;
        }
        self.scale = scale;
        self.forget_drawn();
        self.ask_standard_icons();
        self.kick();
    }

    /// Forget icons, labels and the button drawn for another scale or
    /// style; the subsurfaces showing them are cleared, so they can go.
    fn forget_drawn(&mut self) {
        self.open_bar.clear();
        self.reveal_bar.clear();
        self.plus.clear();
        self.row_label.clear();
        for slot in &mut self.row_slots {
            slot.disc.clear();
            slot.glyph.clear();
            slot.count.clear();
        }
        self.stale.extend(self.row_disc.take().map(|s| s.buffer));
        for sub in self.backdrops.iter_mut().flatten() {
            sub.clear();
        }
        self.stale
            .extend(self.backdrop_shown.take().map(|(_, b)| b));
        self.text.clear();
        self.clear_completion_view();
        self.stale
            .extend(self.completion.background.take().map(|(_, s)| s.buffer));
        self.notice.clear();
        self.stale
            .extend(self.drawer_shown.take().map(|s| s.buffer));
        self.drawer_lines.clear();
        self.drawer_dirty = true;
        self.stale
            .extend(self.body_shown.take().map(|b| b.image.buffer));
        self.stale
            .extend(self.notice_shown.take().map(|(_, s)| s.buffer));
        self.body_dirty = true;
        self.stale.extend(self.icon_buffers.drain().map(|(_, b)| b));
        self.stale.extend(self.dots.drain().map(|(_, b)| b));
        self.stale.extend(
            self.lines
                .drain(..)
                .filter_map(|(_, s)| s.map(|s| s.buffer)),
        );
        self.stale.extend(self.plus_shown.take().map(|(_, b, _)| b));
        self.icons.clear();
        self.stale.extend(
            (self.previews.drain())
                .filter_map(|(_, s)| s.map(|s| s.buffer))
                .chain(self.boards.drain(..).map(|b| b.image.buffer))
                .chain(self.highlight.take().map(|(_, b)| b)),
        );
        for sub in &mut self.image_subs {
            sub.clear();
        }
        self.stale
            .extend((self.image_previews.drain()).filter_map(|(_, s)| s.map(|s| s.buffer)));
        self.image_arrived.clear();
    }

    /// Show `notes`, animating the change (see deck.rs). The program keeps
    /// the open note among them.
    pub fn set_notes(&mut self, notes: Vec<Shown>) {
        // Notes that turned overdue since they were last shown pulse.
        let overdue = |due: &Option<DueShown>| due.as_ref().is_some_and(|d| d.overdue);
        let turned: Vec<String> = (notes.iter())
            .filter(|n| overdue(&n.due))
            .filter(|n| {
                self.notes
                    .get(&n.item.key)
                    .is_some_and(|old| !overdue(&old.due))
            })
            .map(|n| n.item.key.clone())
            .collect();
        let before = std::mem::take(&mut self.notes);
        self.notes = (notes.iter())
            .map(|n| {
                let view = NoteView {
                    content: n.content.clone(),
                    text: n.text,
                    files: n.files.clone(),
                    stash_undo: n.stash_undo,
                    images: n.images.clone(),
                    dir: n.dir.clone(),
                    pin: n.pin.clone(),
                    color: n.color,
                    paper: n.item.look.color,
                    scratch: n.item.group == Group::Scratch,
                    due: n.due.clone(),
                    accent: n.item.look.accent,
                };
                (n.item.key.clone(), view)
            })
            .collect();
        self.items = notes.into_iter().map(|n| n.item).collect();
        self.sync_deck();
        for key in &turned {
            self.deck.pulse(key);
        }
        self.reset_file_views();
        // Files added (dropped, say): the shelf goes to the top, where
        // the newest are.
        let now = Instant::now();
        for view in self.all_files.iter_mut().flatten() {
            let files = &self.notes[&view.key].files;
            let old = before
                .get(&view.key)
                .map_or(&[][..], |n| n.files.as_slice());
            if files.len() > old.len() {
                view.scroll.to(0, now);
            }
            if files
                .iter()
                .map(|f| &f.path)
                .ne(old.iter().map(|f| &f.path))
            {
                view.cursor = None;
                // These hits index the old stash. Don't let a new item
                // inherit a visible remove target after files shift.
                if self.bar_hover.as_ref().is_some_and(|(key, hit)| {
                    *key == view.key && matches!(hit, BarHit::File(_) | BarHit::RemoveFile(_))
                }) {
                    self.bar_hover = None;
                }
                self.lifted = self.lifted.take().filter(|(key, ..)| *key != view.key);
                self.settling = self.settling.take().filter(|(key, ..)| *key != view.key);
            }
        }
        if let Some(selection) = &mut self.selected_files {
            selection.paths.retain(|path| {
                self.notes
                    .get(&selection.key)
                    .is_some_and(|n| n.files.iter().any(|f| &f.path == path))
            });
            if selection.paths.is_empty() {
                self.selected_files = None;
            }
        }
        // Previews only of the files shown.
        let shown: HashSet<&PathBuf> = (self.notes.values())
            .flat_map(|n| n.files.iter().map(|f| &f.path))
            .collect();
        let mut gone = Vec::new();
        self.previews.retain(|k, v| {
            let keep = shown.contains(&k.path) && k.scale == self.scale;
            if !keep {
                gone.extend(v.take().map(|s| s.buffer));
            }
            keep
        });
        self.stale.extend(gone);
        // The open note went (removed, hidden): the keyboard goes back.
        if self.deck.open().is_none() {
            self.draft = None;
            self.focused = false;
            self.selecting = false;
            self.paste_serial = self.paste_serial.wrapping_add(1);
            self.palette_since = None;
            self.due_since = None;
            self.trash.clear();
            self.set_keyboard(KeyboardInteractivity::None);
        }
        if let Some(key) = self.open_key()
            && before.get(key).map(|n| &n.files) != self.notes.get(key).map(|n| &n.files)
        {
            self.completion.query = None;
        }
        self.refresh_completion();
        let paths: Vec<PathBuf> = (self.notes.values())
            .flat_map(|n| n.files.iter().map(|f| f.path.clone()))
            .collect();
        for path in paths {
            self.ask_file_icons(&path);
        }
        // The pictures' sizes, ahead of their notes opening.
        for f in self.notes.values().flat_map(|n| &n.images) {
            if f.exists {
                self.dims.get(&self.assets, &f.path, f.mtime);
            }
        }
        self.body_dirty = true;
        self.kick();
    }

    pub fn rename_note(&mut self, from: &str, to: &str) {
        self.deck.rename(from, to);
        if let Some(view) = self.notes.remove(from) {
            self.notes.insert(to.to_owned(), view);
        }
        if let Some(slot) = self.slots.iter_mut().find(|s| s.key == from) {
            to.clone_into(&mut slot.key);
        }
        if let Some(d) = self.draft.as_mut().filter(|d| d.key == from) {
            to.clone_into(&mut d.key);
        }
        self.body_dirty = true;
    }

    /// A sheet arrived: show it.
    pub fn paper_ready(&mut self) {
        self.kick();
    }

    /// The paper buffers on screen, which must not be destroyed.
    pub fn shown_buffers(&self) -> Vec<WlBuffer> {
        (self.slots.iter())
            .filter_map(|s| s.shown.as_ref().map(|(_, s)| s.shape.buffer.clone()))
            .collect()
    }

    /// Destroy the replaced buffers no longer shown.
    pub fn trim(&mut self) {
        let shown: Vec<WlBuffer> = self
            .text_shown
            .iter()
            .chain(&self.attached)
            .cloned()
            .collect();
        self.stale.retain(|b| {
            let keep = shown.contains(b);
            if !keep {
                b.destroy();
            }
            keep
        });
    }

    // -- what the notes do -------------------------------------------------

    /// Open `key`: its sheet comes out and stays, and it asks for the
    /// keyboard. The program has already saved any previous draft.
    pub fn open(&mut self, core: &Core<WlNote>, key: &str) {
        // One drawer or note at a time.
        self.drop_drawer();
        let again = self.deck.open() == Some(key);
        self.cancel_reveal(core);
        self.deck.open_note(key);
        if !again {
            self.dismiss_completion();
            self.palette_since = None;
            self.due_since = None;
            self.trash.clear();
            self.reset_file_views();
            self.scroll = 0.0;
            self.layout = EditLayout::default();
            self.body_images.clear();
            self.body_dirty = true;
            self.last_click = None;
            self.selecting = false;
            self.goal_x = None;
            self.paste_serial = self.paste_serial.wrapping_add(1);
        }
        self.set_keyboard(KeyboardInteractivity::Exclusive);
        self.kick();
    }

    /// Close the open note and give the keyboard back.
    pub fn close(&mut self) {
        self.drop_drawer();
        self.dismiss_completion();
        self.completion.notes.clear();
        self.draft = None;
        self.body_dirty = true;
        self.selecting = false;
        self.focused = false;
        self.paste_serial = self.paste_serial.wrapping_add(1);
        self.deck.close();
        self.palette_since = None;
        self.due_since = None;
        self.trash.clear();
        self.reset_file_views();
        self.set_keyboard(KeyboardInteractivity::None);
        self.kick();
    }

    /// The open note's keyboard focus came: keep it until a click
    /// elsewhere takes it.
    pub fn keyboard_enter(&mut self) {
        self.focused = true;
        self.drawer_dirty = true;
        self.body_dirty = true;
        self.kick();
        if self.keyboard == KeyboardInteractivity::Exclusive {
            self.set_keyboard(KeyboardInteractivity::OnDemand);
        }
    }

    /// The keyboard went elsewhere, e.g. to a window clicked: the note
    /// stays open.
    pub fn keyboard_leave(&mut self) {
        self.focused = false;
        self.dismiss_completion();
        self.drawer_dirty = true;
        self.selecting = false;
        self.body_dirty = true;
        self.paste_serial = self.paste_serial.wrapping_add(1);
        self.kick();
    }

    fn set_keyboard(&mut self, k: KeyboardInteractivity) {
        if k == self.keyboard {
            return;
        }
        self.keyboard = k;
        self.layer.set_keyboard_interactivity(k);
        if self.configured {
            self.layer.commit();
        }
    }

    // -- input -------------------------------------------------------------

    pub fn pointer(
        &mut self,
        core: &mut Core<WlNote>,
        event: &PointerEvent,
        mods: &Modifiers,
    ) -> Vec<Act> {
        let (x, y) = event.position;
        match &event.kind {
            PointerEventKind::Enter { .. } | PointerEventKind::Motion { .. } => {
                if self.file_drag.is_some() {
                    return Vec::new();
                }
                if self.file_press.is_some() {
                    self.file_press_moved(core, x, y);
                    return Vec::new();
                }
                if self.selecting {
                    self.drag_selection(x, y);
                    return Vec::new();
                }
                match self.press.is_some() {
                    true => self.press_moved(core, x, y),
                    false => self.hover_at(core, x, y),
                }
                Vec::new()
            }
            PointerEventKind::Leave { .. } => {
                self.file_press = None;
                if self.file_drag.is_none() {
                    self.pointer_left(core);
                }
                Vec::new()
            }
            PointerEventKind::Press { button, serial, .. } if *button == BTN_LEFT => {
                self.click(core, x, y, mods, *serial)
            }
            PointerEventKind::Release { button, .. } if *button == BTN_LEFT => {
                self.selecting = false;
                if let Some(p) = self.file_press.take() {
                    return self.file_release(core, p, x, y).into_iter().collect();
                }
                self.release(core, x, y)
            }
            PointerEventKind::Axis { vertical, .. } => {
                if let Some(row) = self.completion_at(x, y) {
                    let d = axis(vertical);
                    if d != 0.0 {
                        self.scroll_completion(row, d.signum() as isize);
                    }
                    return Vec::new();
                }
                if self.drawer.is_some() && self.on_at(x, y) == On::Sheet(drawer::KEY.into()) {
                    self.drawer_wheel(axis(vertical));
                    return Vec::new();
                }
                if let On::Sheet(key) = self.on_at(x, y)
                    && let Some(area) = self.shelf_area(&key)
                    && area.contains(x, y)
                {
                    let d = axis(vertical);
                    if self.showing_files(&key) {
                        if d != 0.0 {
                            self.scroll_shelf(&key, d.signum() as isize);
                        }
                    } else if self.deck.open() == Some(&key) {
                        self.scroll_by(d);
                    }
                }
                Vec::new()
            }
            _ => Vec::new(),
        }
    }

    /// A key while the column has the keyboard.
    pub fn key(&mut self, event: &KeyEvent, mods: &Modifiers) -> Vec<Act> {
        if self.drawer.is_some() {
            return self.drawer_key(event, mods);
        }
        let Some(key) = self.deck.open().map(String::from) else {
            return Vec::new();
        };
        self.paste_serial = self.paste_serial.wrapping_add(1);
        let sym = event.keysym;
        if let Some(acts) = self.completion_key(sym, mods) {
            return acts;
        }
        if mods.ctrl && !mods.alt {
            match sym {
                Keysym::v | Keysym::V => return vec![Act::Paste(self.paste_serial)],
                Keysym::c | Keysym::C | Keysym::x | Keysym::X if !self.showing_files(&key) => {
                    let cut = matches!(sym, Keysym::x | Keysym::X);
                    let (text, changed) = if let Some(d) = &mut self.draft {
                        let text = if cut {
                            d.editor.cut()
                        } else {
                            d.editor.selected().map(str::to_owned)
                        };
                        let changed = cut && text.is_some();
                        (text, changed)
                    } else {
                        (None, false)
                    };
                    self.follow_caret = changed;
                    self.draft_changed();
                    let mut acts: Vec<_> = text.into_iter().map(Act::Copy).collect();
                    if changed {
                        acts.push(Act::QueueSave);
                    }
                    return acts;
                }
                _ => {}
            }
        }
        if self.showing_files(&key)
            && let Some(acts) = self.shelf_key(&key, event, mods)
        {
            return acts;
        }
        match event.keysym {
            Keysym::Escape if self.palette_since.take().is_some() => self.kick(),
            Keysym::Escape if self.due_since.take().is_some() => self.kick(),
            Keysym::Escape if self.showing_files(&key) => {
                self.all_files[0] = None;
                self.kick();
            }
            Keysym::Escape => return vec![Act::Close],
            Keysym::Return | Keysym::KP_Enter if mods.ctrl && mods.shift => {
                return vec![Act::Zoom(key)];
            }
            Keysym::F11 => return vec![Act::Zoom(key)],
            Keysym::Return | Keysym::KP_Enter if mods.ctrl => return vec![Act::Close],
            Keysym::e | Keysym::E if mods.ctrl => return vec![Act::Edit(key)],
            Keysym::s | Keysym::S if mods.ctrl => return vec![Act::Save],
            _ => return self.body_key(event, mods),
        }
        Vec::new()
    }

    fn body_key(&mut self, event: &KeyEvent, mods: &Modifiers) -> Vec<Act> {
        if self.deck.open().is_some_and(|k| self.showing_files(k)) || mods.alt {
            return Vec::new();
        }
        let page = self.body_height() as f64 * 0.9;
        let stash = self
            .deck
            .open()
            .and_then(|k| self.notes.get(k))
            .map_or(&[][..], |n| n.files.as_slice());
        let Some(d) = &mut self.draft else {
            return Vec::new();
        };
        let e = &mut d.editor;
        let version = e.version();
        let (ctrl, shift) = (mods.ctrl, mods.shift);
        let goal = self.goal_x.take();
        match event.keysym {
            Keysym::Left | Keysym::KP_Left => e.left(ctrl, shift),
            Keysym::Right | Keysym::KP_Right => e.right(ctrl, shift),
            Keysym::Home | Keysym::KP_Home if ctrl => e.doc_start(shift),
            Keysym::End | Keysym::KP_End if ctrl => e.doc_end(shift),
            Keysym::Home | Keysym::KP_Home => e.home(shift),
            Keysym::End | Keysym::KP_End => e.end(shift),
            Keysym::Up
            | Keysym::KP_Up
            | Keysym::Down
            | Keysym::KP_Down
            | Keysym::Page_Up
            | Keysym::Page_Down => {
                let pos = e.line_col(e.caret());
                let up = matches!(event.keysym, Keysym::Up | Keysym::KP_Up | Keysym::Page_Up);
                let dir = if up { -1 } else { 1 };
                let dy = matches!(event.keysym, Keysym::Page_Up | Keysym::Page_Down)
                    .then_some(page * f64::from(dir));
                let x = goal
                    .or_else(|| self.layout.caret(pos).map(|c| c.x))
                    .unwrap_or(0.0);
                let (line, col) = self.layout.vertical(pos, x, dir, dy);
                e.set_caret(e.offset(line, col), shift);
                self.goal_x = Some(x);
            }
            Keysym::BackSpace => e.backspace(ctrl),
            Keysym::Delete | Keysym::KP_Delete => e.delete(ctrl),
            Keysym::Return | Keysym::KP_Enter => e.enter(),
            Keysym::Tab | Keysym::ISO_Left_Tab => {
                e.indent(shift || event.keysym == Keysym::ISO_Left_Tab)
            }
            Keysym::a | Keysym::A if ctrl => e.select_all(),
            Keysym::z | Keysym::Z if ctrl && !shift => {
                e.undo();
            }
            Keysym::z | Keysym::Z | Keysym::y | Keysym::Y if ctrl => {
                e.redo();
            }
            _ if !ctrl => {
                let Some(s) = &event.utf8 else {
                    return Vec::new();
                };
                e.type_with_completion(s, |kind| match kind {
                    complete::Kind::Note => !self.completion.notes.is_empty(),
                    _ => stash
                        .iter()
                        .any(|f| complete::allows(kind, &f.path, f.size.is_some())),
                });
            }
            _ => return Vec::new(),
        }
        let changed = e.version() != version;
        self.follow_caret = true;
        self.draft_changed();
        if changed {
            vec![Act::QueueSave]
        } else {
            Vec::new()
        }
    }

    pub fn accepts_paste(&self, serial: u64) -> bool {
        !self.retiring && serial == self.paste_serial && self.deck.open().is_some()
    }

    pub fn paste(&mut self, serial: u64, text: &str) -> bool {
        if !self.accepts_paste(serial) || text.is_empty() {
            return false;
        }
        if let Some(st) = &mut self.drawer {
            st.filter.insert(text);
            self.drawer_filter_changed();
            return false;
        }
        let Some(d) = &mut self.draft else {
            return false;
        };
        d.editor.paste(text);
        self.follow_caret = true;
        self.draft_changed();
        true
    }

    /// One of the column's timers fired.
    pub fn timer_due(&mut self, which: Timer) {
        match which {
            Timer::Reveal => {
                if let Some((key, _)) = self.reveal.take() {
                    self.deck.reveal_due(&key);
                }
            }
            Timer::Hide => {
                self.hide = None;
                if self.pointer.is_none() && self.file_drag.is_none() {
                    self.deck.hide_due();
                }
            }
            Timer::Trash => self.drawer_dirty = true,
            Timer::RowRest => {
                self.row_timer = None;
                if self
                    .pointer
                    .is_some_and(|(x, y)| self.on_at(x, y) == On::Plus)
                {
                    self.set_row_mode(Mode::Rest);
                }
            }
            Timer::RowHide => {
                self.row_timer = None;
                self.set_row_mode(Mode::Closed);
            }
        }
        self.kick();
    }

    fn start_reveal(&mut self, core: &Core<WlNote>, key: String) {
        if self.reveal.as_ref().is_some_and(|(k, _)| *k == key) {
            return;
        }
        self.cancel_reveal(core);
        if self.style.reveal_delay.is_zero() {
            self.reveal = None;
            self.deck.reveal_due(&key);
            return;
        }
        let surface = self.surface().clone();
        let timer = core.timer(self.style.reveal_delay, move |app: &mut WlNote, core| {
            app.column_timer(core, &surface, Timer::Reveal);
        });
        match timer {
            Ok(token) => self.reveal = Some((key, token)),
            Err(e) => warn!("{e}"),
        }
    }

    fn cancel_reveal(&mut self, core: &Core<WlNote>) {
        if let Some((_, token)) = self.reveal.take() {
            core.loop_handle.remove(token);
        }
    }

    fn start_hide(&mut self, core: &Core<WlNote>) {
        if self.hide.is_some() {
            return;
        }
        if self.style.hide_delay.is_zero() {
            self.deck.hide_due();
            return;
        }
        let surface = self.surface().clone();
        let timer = core.timer(self.style.hide_delay, move |app: &mut WlNote, core| {
            app.column_timer(core, &surface, Timer::Hide);
        });
        match timer {
            Ok(token) => self.hide = Some(token),
            Err(e) => warn!("{e}"),
        }
    }

    fn cancel_hide(&mut self, core: &Core<WlNote>) {
        if let Some(token) = self.hide.take() {
            core.loop_handle.remove(token);
        }
    }

    pub fn pointer_left(&mut self, core: &Core<WlNote>) {
        self.pointer = None;
        self.selecting = false;
        self.bar_hover = None;
        ZoomButton::follow(&mut self.zoom_button, None, Instant::now());
        self.trash.clear();
        if let Some(st) = &mut self.drawer
            && st.hover.take().is_some()
        {
            self.drawer_dirty = true;
        }
        // The open note's shelf stays, for the keys.
        self.all_files[1] = None;
        self.lifted = None;
        if self.press.take().is_some() {
            self.deck.drag_cancel();
        }
        self.row_drag = false;
        self.update_row_hover(core);
        self.cancel_reveal(core);
        self.deck.point(On::Outside);
        self.start_hide(core);
        self.kick();
    }

    pub fn dragged_file_note(&self) -> Option<&str> {
        self.file_drag.as_ref().map(|drag| drag.key.as_str())
    }

    pub fn file_drag(&self, key: &str) -> Option<&FileDrag> {
        self.file_drag.as_ref().filter(|drag| drag.key == key)
    }

    pub fn file_drag_done(&mut self, core: &Core<WlNote>) {
        self.file_drag = None;
        if core.input.pointer_on(self.surface()) {
            let (x, y) = core.input.pointer_pos;
            self.hover_at(core, x, y);
        } else {
            self.pointer_left(core);
        }
    }

    pub fn file_hover(&mut self, core: &Core<WlNote>, x: f64, y: f64) {
        if self.file_drag.is_none() {
            self.row_drag = true;
            self.hover_at(core, x, y);
        }
    }

    pub fn file_target(&self, x: f64, y: f64) -> Option<FileTarget> {
        if self.retiring {
            return None;
        }
        if let Some(button) = self.row_at(x, y) {
            return match button {
                Button::Window => Some(FileTarget::NewScratch),
                Button::Global => Some(FileTarget::NewGlobal),
                _ => None,
            };
        }
        if self.row_hold.is_some_and(|r| r.contains(x, y)) && self.on_at(x, y) != On::Plus {
            return None;
        }
        let key = match self.on_at(x, y) {
            // Only a template takes a drop (the drawer's other rows are notes).
            On::Sheet(key) if key == drawer::KEY => return self.drawer_file_target(x, y),
            On::Margin(key) if self.notes.get(&key).is_some_and(|n| n.scratch) => {
                return Some(FileTarget::NewScratch);
            }
            On::Sheet(key)
                if self.notes.get(&key).is_some_and(|n| n.scratch)
                    && self
                        .face(&key)
                        .is_some_and(|face| self.margin_rect(face).contains(x, y)) =>
            {
                return Some(FileTarget::NewScratch);
            }
            On::Sheet(key) | On::Margin(key) => key,
            On::Strip if self.deck.over_scratch(y) => return Some(FileTarget::NewScratch),
            On::Plus | On::Strip => return Some(FileTarget::New),
            On::Outside => return None,
        };
        let editor = (|| {
            let draft = self.draft.as_ref().filter(|d| d.key == key)?;
            let area = self.editor_rect(self.face(&key)?);
            if self.showing_files(&key) || !area.contains(x, y) {
                return None;
            }
            let (line, col) = self.layout.index_at(x - area.x, y - area.y + self.scroll);
            Some((
                draft.editor.offset(line, col),
                draft.editor.text().to_owned(),
            ))
        })();
        Some(FileTarget::Note { key, editor })
    }

    /// Add dropped text at the recorded offset if the editor still
    /// has the same text, otherwise append it.
    pub fn attach_text(&mut self, key: &str, editor: Option<(usize, String)>, added: &str) {
        let Some(draft) = self.draft.as_mut().filter(|d| d.key == key) else {
            return;
        };
        let body = draft.editor.text();
        let (at, text) = match editor {
            Some((at, expected)) if expected == body => {
                (at, files::text_lines(added).collect::<Vec<_>>().join("\n"))
            }
            _ => (body.len(), files::append_text(body, added, "\n")),
        };
        draft.editor.set_caret(at, false);
        draft.editor.paste(&text);
        self.paste_serial = self.paste_serial.wrapping_add(1);
        self.follow_caret = true;
        self.draft_changed();
    }

    pub fn stash_added(&mut self, key: &str) {
        for view in self.all_files.iter_mut().flatten().filter(|v| v.key == key) {
            view.scroll.to(0, Instant::now());
            view.cursor = None;
        }
        self.kick();
    }

    fn file_press_moved(&mut self, core: &mut Core<WlNote>, x: f64, y: f64) {
        let Some(p) = &self.file_press else { return };
        if (x - p.at.0).hypot(y - p.at.1) < DRAG_START {
            return;
        }
        let p = self.file_press.take().unwrap();
        let Some(note) = self.notes.get(&p.key).filter(|_| self.deck.held(&p.key)) else {
            return;
        };
        let (paths, links) = if p.stash {
            let selected = self
                .selected_files
                .as_ref()
                .filter(|s| s.key == p.key && s.paths.contains(&p.path));
            let dragged: Vec<_> = note
                .files
                .iter()
                .filter(|f| {
                    selected.map_or(f.path == p.path, |s| s.paths.contains(&f.path))
                        && f.path.exists()
                })
                .collect();
            if dragged.is_empty() {
                return;
            }
            let links =
                complete::dropped_links(dragged.iter().map(|f| (f.stash_path(), f.size.is_some())));
            (
                dragged.iter().map(|f| f.path.clone()).collect(),
                Some(links),
            )
        } else if p.path.exists() {
            (vec![p.path.clone()], None)
        } else {
            return;
        };
        let buffer = self.file_buffer(&p.path, None);
        let icon = buffer.as_ref().map(|buffer| DragIcon {
            buffer,
            scale: self.scale,
            size: None,
            hotspot: (ICON as i32 / 2, ICON as i32 / 2),
        });
        match core.start_drag(
            self.surface(),
            p.serial,
            files::offer(&paths),
            DndAction::Copy,
            icon,
        ) {
            Ok(()) => {
                self.cancel_hide(core);
                if p.stash && self.open_key() == Some(&p.key) {
                    // The shelf covers the editor. Reveal the text so it can take the drop.
                    self.all_files[0] = None;
                    self.dismiss_completion();
                    self.kick();
                }
                self.file_drag = Some(FileDrag { key: p.key, links });
            }
            Err(e) => warn!("cannot drag {}: {e}", p.path.display()),
        }
    }

    fn file_release(&mut self, core: &Core<WlNote>, p: FilePress, x: f64, y: f64) -> Option<Act> {
        let hit = self.bar_at(x, y);
        self.hover_at(core, x, y);
        let (key, BarHit::File(i)) = hit? else {
            return None;
        };
        if key != p.key || self.notes.get(&key)?.files.get(i)?.path != p.path {
            return None;
        }
        let act = if p.ctrl {
            if p.path.exists() {
                if !self.selected_files.as_ref().is_some_and(|s| s.key == key) {
                    self.selected_files = Some(FileSelection {
                        key,
                        paths: HashSet::new(),
                        all: false,
                    });
                }
                let selection = self.selected_files.as_mut().unwrap();
                selection.all = false;
                if !selection.paths.remove(&p.path) {
                    selection.paths.insert(p.path);
                }
            }
            None
        } else {
            self.selected_files = None;
            Some(Act::File(p.path))
        };
        self.kick();
        act
    }

    /// The pointer is at (`x`, `y`): follow it with the levels, and the
    /// bars' hover.
    fn hover_at(&mut self, core: &Core<WlNote>, x: f64, y: f64) {
        let was_over_plus = self
            .pointer
            .is_some_and(|(x, y)| self.on_at(x, y) == On::Plus);
        self.pointer = Some((x, y));
        self.cancel_hide(core);
        if let Some(row) = self.completion_at(x, y)
            && self.completion.selected != row
        {
            self.completion.selected = row;
            self.kick();
        }
        let on = self.on_at(x, y);
        self.update_row_hover(core);
        let mut changed = self.leave_file_views(&on) || was_over_plus != (on == On::Plus);
        changed |= self.update_bar_hover(x, y);
        changed |= ZoomButton::follow(&mut self.zoom_button, zoom_key(&on), Instant::now());
        changed |= self.drawer.is_some() && self.update_drawer_hover(x, y);
        let before = (
            self.deck.level(),
            self.deck.revealed().map(String::from),
            self.deck.hover().map(String::from),
        );
        match self.deck.point(on) {
            Some(key) => self.start_reveal(core, key),
            None => self.cancel_reveal(core),
        }
        let after = (
            self.deck.level(),
            self.deck.revealed().map(String::from),
            self.deck.hover().map(String::from),
        );
        if before != after {
            changed = true;
        }
        if changed {
            self.kick();
        }
    }

    /// The pointer moved with a margin (or a revealed sheet) pressed: past
    /// `DRAG_START` along the edge, its margin is dragged.
    fn press_moved(&mut self, core: &Core<WlNote>, x: f64, y: f64) {
        self.pointer = Some((x, y));
        let Some(p) = &mut self.press else {
            return;
        };
        if !p.dragging {
            if (y - p.y).abs() < DRAG_START {
                return;
            }
            let (key, start) = (p.key.clone(), p.y + p.offset);
            p.dragging = true;
            if !self.deck.drag_start(&key, start) {
                // Not something to drag: neither a drag nor a click.
                self.press = None;
                return self.hover_at(core, x, y);
            }
            self.cancel_reveal(core);
            self.bar_hover = None;
        }
        if let Some(p) = &self.press {
            self.deck.drag_to(y + p.offset);
            self.kick();
        }
    }

    /// The button went up: a pressed margin opens (a revealed sheet does
    /// what a click on it does), a dragged one drops: into its place in
    /// the order, pinned to the context's app or unpinned if it went to
    /// the other group.
    fn release(&mut self, core: &Core<WlNote>, x: f64, y: f64) -> Vec<Act> {
        let Some(p) = self.press.take() else {
            return Vec::new();
        };
        let acts = match (p.dragging, p.revealed) {
            (false, false) => vec![Act::Open(p.key)],
            (false, true) => self.revealed_click(p.key, p.x, p.y).into_iter().collect(),
            (true, _) => match self.deck.drag_end() {
                Some(l) if matches!(l.group, Group::Scratch | Group::Drawer) => Vec::new(),
                Some(l) => {
                    // The slot is among the notes of the group it lands
                    // in, which the order is changed among.
                    let keys = (self.deck.cards().iter())
                        .filter(|c| !c.leaving && c.group == l.group)
                        .map(|c| c.key.clone())
                        .collect();
                    if self.notes.get(&l.key).is_some_and(|n| n.scratch) {
                        vec![Act::KeepAt(l.key, l.group, keys, l.gap)]
                    } else {
                        let mut acts = vec![Act::Reorder(l.key.clone(), keys, l.gap)];
                        if l.moved {
                            acts.push(match l.group {
                                Group::Window => Act::Pin(l.key, false),
                                Group::Global => Act::Unpin(l.key),
                                Group::Scratch | Group::Drawer => unreachable!(),
                            });
                        }
                        acts
                    }
                }
                None => Vec::new(),
            },
        };
        self.hover_at(core, x, y);
        self.kick();
        acts
    }

    fn click(
        &mut self,
        core: &Core<WlNote>,
        x: f64,
        y: f64,
        mods: &Modifiers,
        serial: u32,
    ) -> Vec<Act> {
        self.paste_serial = self.paste_serial.wrapping_add(1);
        if let Some(row) = self.completion_at(x, y) {
            return self.accept_completion(row);
        }
        self.dismiss_completion();
        let on = self.on_at(x, y);
        if let Some(button) = self.row_at(x, y) {
            return vec![Act::Row(button)];
        }
        if on == On::Strip && self.row_hold.is_some_and(|r| r.contains(x, y)) {
            return Vec::new();
        }
        if self.drawer.is_some() && on == On::Sheet(drawer::KEY.into()) {
            return self.drawer_click(core, x, y, mods);
        }
        let left_files = self.leave_file_views(&on);
        if self.update_bar_hover(x, y) || left_files {
            self.kick();
        }
        let hit = self.bar_hover.clone();
        if !matches!(
            hit,
            Some((_, BarHit::File(_) | BarHit::RemoveFile(_) | BarHit::Shelf))
        ) && self.selected_files.take().is_some()
        {
            self.kick();
        }
        let keeps_palette = matches!(hit, Some((_, BarHit::Color | BarHit::Swatch(_))));
        let keeps_due = matches!(hit, Some((_, BarHit::Clock | BarHit::Due(_))));
        if (self.palette_since.is_some() && !keeps_palette)
            || (self.due_since.is_some() && !keeps_due)
        {
            self.palette_since = None;
            self.due_since = None;
            self.kick();
            if !matches!(hit, Some((_, BarHit::UndoFiles))) {
                return Vec::new();
            }
        }
        let open = self.deck.open().map(String::from);
        let mut acts = Vec::new();
        if let Some((key, hit)) = hit {
            if let BarHit::File(i) = hit {
                if let Some(path) = self
                    .notes
                    .get(&key)
                    .and_then(|n| n.files.get(i))
                    .map(|f| f.path.clone())
                {
                    self.cancel_reveal(core);
                    self.file_press = Some(FilePress {
                        key,
                        path,
                        at: (x, y),
                        serial,
                        ctrl: mods.ctrl,
                        stash: true,
                    });
                }
            } else {
                acts.extend(self.bar_click(core, &key, hit, mods.shift));
            }
            return acts;
        }
        match on {
            On::Plus => acts.push(Act::New(mods.shift)),
            // Opened on release, unless it is dragged.
            On::Margin(k) => {
                self.cancel_reveal(core);
                let card_y = (self.deck.cards().iter())
                    .find(|c| c.key == k)
                    .map_or(y, |c| c.y.value);
                self.press = Some(Press {
                    key: k,
                    x,
                    y,
                    offset: card_y - y,
                    revealed: false,
                    dragging: false,
                });
            }
            On::Sheet(k) if open.as_deref() == Some(k.as_str()) => {
                acts.extend(self.open_click(&k, x, y, mods.shift, serial));
            }
            On::Sheet(k) if self.showing_files(&k) => {}
            On::Sheet(k) => {
                self.cancel_reveal(core);
                self.press = Some(Press {
                    key: k,
                    x,
                    y,
                    offset: 0.0,
                    revealed: true,
                    dragging: false,
                });
            }
            On::Strip | On::Outside => {}
        }
        acts
    }

    /// What a click at (`x`, `y`) on the open note `key` does.
    fn open_click(&mut self, key: &str, x: f64, y: f64, shift: bool, serial: u32) -> Option<Act> {
        let face = self.face(key)?;
        if self.margin_rect(face).contains(x, y) {
            return Some(Act::Close);
        }
        let banner = self.notice_rect(face);
        if banner.contains(x, y) && self.draft.as_ref()?.conflict.is_some() {
            let (reload, keep) = self.notice_buttons(banner);
            return if reload.contains(x, y) {
                Some(Act::Reload)
            } else if keep.contains(x, y) {
                Some(Act::KeepMine)
            } else {
                None
            };
        }
        let area = self.editor_rect(face);
        if self.showing_files(key) || !area.contains(x, y) {
            return None;
        }
        let (dx, dy) = (x - area.x, y - area.y + self.scroll);
        let now = Instant::now();
        let count = self
            .last_click
            .filter(|(t, px, py, n)| {
                *n < 3
                    && now.duration_since(*t) < Duration::from_millis(400)
                    && (x - px).hypot(y - py) < 5.0
            })
            .map_or(1, |(_, _, _, n)| n + 1);
        self.last_click = Some((now, x, y, count));
        // A picture: the caret goes on its line, and it can be dragged
        // out; a double click opens it.
        if !shift && let Some(i) = self.image_at(dx, dy, count == 1) {
            let (line, path) = (self.body_images[i].line, self.body_images[i].path.clone());
            self.selecting = false;
            if count >= 2 {
                self.file_press = None;
                return path.exists().then_some(Act::File(path));
            }
            let e = &mut self.draft.as_mut()?.editor;
            let at = e.offset(line, e.text().len());
            e.set_caret(at, false);
            self.file_press = Some(FilePress {
                key: key.into(),
                path,
                at: (x, y),
                serial,
                ctrl: false,
                stash: false,
            });
            self.goal_x = None;
            self.draft_changed();
            return None;
        }
        let draft = self.draft.as_mut()?;
        if !shift && count == 1 {
            match doc::hit(self.layout.hits(), dx, dy) {
                Some(Target::Task(n)) if draft.editor.toggle_task(n as usize) => {
                    self.draft_changed();
                    return Some(Act::QueueSave);
                }
                Some(Target::Link(n)) => {
                    return self
                        .links
                        .get(n as usize)
                        .map(|url| Act::OpenLink(key.to_owned(), url.clone()));
                }
                _ => {}
            }
        }
        let (line, col) = self.layout.index_at(dx, dy);
        let e = &mut draft.editor;
        let at = e.offset(line, col);
        match (shift, count) {
            (false, 2) => e.select_word(at),
            (false, 3) => e.select_line(at),
            _ => e.set_caret(at, shift),
        }
        self.selecting = true;
        self.goal_x = None;
        self.follow_caret = true;
        self.draft_changed();
        None
    }

    /// The picture at (`dx`, `dy`) in the open note's text, if any; with
    /// `band`, not where its source shows over it.
    fn image_at(&self, dx: f64, dy: f64, band: bool) -> Option<usize> {
        let active = (self.draft.as_ref())
            .filter(|_| self.focused)
            .map(|d| d.editor.active_lines());
        self.body_images.iter().position(|img| {
            let p = img.place;
            let covered = band
                && active.as_ref().is_some_and(|a| a.contains(&img.line))
                && (self.layout.caret((img.line, 0))).is_some_and(|c| dy < c.y + c.h);
            Rect::new(p.x, p.y, p.w, p.h).contains(dx, dy) && !covered
        })
    }

    fn drag_selection(&mut self, x: f64, y: f64) {
        let Some(face) = self.deck.open().and_then(|k| self.face(k)) else {
            return;
        };
        let area = self.editor_rect(face);
        let (line, col): Pos = self.layout.index_at(x - area.x, y - area.y + self.scroll);
        if let Some(d) = &mut self.draft {
            let at = d.editor.offset(line, col);
            d.editor.set_caret(at, true);
            self.follow_caret = true;
            self.draft_changed();
        }
    }

    /// What a click at (`x`, `y`) on the revealed note `key` does: its
    /// files, checkboxes and links work; anywhere else opens it.
    fn revealed_click(&self, key: String, x: f64, y: f64) -> Option<Act> {
        if self.showing_files(&key) {
            return None;
        }
        let target = (self.slots.iter().find(|s| s.key == key))
            .and_then(|s| Some((s.paper, s.shown.as_ref()?)))
            .and_then(|(r, (_, sheet))| doc::hit(&sheet.hits, x - r.x, y - r.y));
        Some(match target {
            Some(Target::Task(n)) => Act::Task(key, n),
            Some(Target::Link(n)) => Act::Link(key, n),
            None => Act::Open(key),
        })
    }

    fn bar_click(
        &mut self,
        core: &Core<WlNote>,
        key: &str,
        hit: BarHit,
        shift: bool,
    ) -> Option<Act> {
        let note = self.notes.get(key)?;
        match hit {
            BarHit::File(_) => None,
            BarHit::RemoveFile(i) => {
                let path = note.files.get(i)?.path.clone();
                Some(Act::RemoveFiles(key.into(), Some(vec![path])))
            }
            BarHit::UndoFiles => Some(Act::UndoFiles(key.into(), note.stash_undo?.id)),
            BarHit::Zoom => Some(Act::Zoom(key.to_string())),
            BarHit::Shelf => {
                let i = self.view_index(key);
                self.all_files[i] = (!self.showing_files(key)).then(|| ShelfView::new(key));
                self.selected_files = None;
                self.lifted = None;
                self.settling = None;
                self.kick();
                None
            }
            BarHit::Color => {
                self.palette_since = if self.palette_since.is_some() || note.pin == Pin::Locked {
                    None
                } else {
                    Some(Instant::now())
                };
                self.due_since = None;
                self.kick();
                None
            }
            BarHit::Clock => {
                self.due_since = if self.due_since.is_some() || note.pin == Pin::Locked {
                    None
                } else {
                    Some(Instant::now())
                };
                self.palette_since = None;
                self.kick();
                None
            }
            BarHit::Due(choice) => {
                self.due_since = None;
                self.kick();
                match choice {
                    None => Some(Act::Due(key.into(), None)),
                    Some(preset) => {
                        let now = due::now();
                        let all = due::presets(now, &Local, self.style.morning, self.style.evening);
                        let (_, when) = all.into_iter().find(|(p, _)| *p == preset)?;
                        Some(Act::Due(
                            key.into(),
                            Some(when.datetime(&Local).to_string()),
                        ))
                    }
                }
            }
            BarHit::Swatch(color) => {
                let changed = note.color != color;
                self.palette_since = None;
                self.due_since = None;
                self.kick();
                changed.then(|| Act::Color(key.into(), color))
            }
            BarHit::Trash => {
                let confirmed = self.trash.click(Instant::now());
                if !confirmed {
                    let surface = self.surface().clone();
                    if let Err(e) = core.timer(bar::TRASH_TIMEOUT, move |app: &mut WlNote, core| {
                        app.column_timer(core, &surface, Timer::Trash);
                    }) {
                        warn!("trash confirmation: {e}");
                    }
                }
                self.kick();
                confirmed.then(|| Act::Trash(key.into()))
            }
            BarHit::Archive => Some(Act::Hide(key.to_string())),
            BarHit::Screenshot => Some(Act::Screenshot(key.to_string())),
            BarHit::Pin => match &note.pin {
                Pin::Unpinned(_) => Some(Act::Pin(key.to_string(), shift)),
                Pin::Pinned { .. } => Some(Act::Unpin(key.to_string())),
                Pin::Keep => Some(Act::Keep(key.to_string(), shift)),
                Pin::None | Pin::Locked => None,
            },
        }
    }

    fn update_bar_hover(&mut self, x: f64, y: f64) -> bool {
        let next = self.bar_at(x, y);
        if next == self.bar_hover {
            return false;
        }
        // A shelf item rises under the pointer, the one left settles.
        let item = |h: &Option<(String, BarHit)>| match h {
            Some((k, BarHit::File(i) | BarHit::RemoveFile(i))) if self.showing_files(k) => {
                Some((k.clone(), *i))
            }
            _ => None,
        };
        let (old, new) = (item(&self.bar_hover), item(&next));
        if old != new {
            let now = Instant::now();
            let from = |(k, i): &(String, usize)| self.lift_of(k, *i, now);
            let settling = old.map(|o| (from(&o), o));
            let lifted = new.map(|n| (from(&n), n));
            self.settling = settling.map(|(from, (k, i))| (k, i, now, from));
            self.lifted = lifted.map(|(from, (k, i))| (k, i, now, from));
        }
        self.trash.clear();
        self.bar_hover = next;
        true
    }

    /// How far up the shelf item `i` of `key` is at `now`, 0 to 1.
    fn lift_of(&self, key: &str, i: usize, now: Instant) -> f64 {
        let t = |since: Instant| {
            let t = now.saturating_duration_since(since).as_secs_f64();
            shelf::ease(t / shelf::LIFT_TIME.as_secs_f64())
        };
        match (&self.lifted, &self.settling) {
            (Some((k, j, since, from)), _) if k == key && *j == i => {
                from + (1.0 - from) * t(*since)
            }
            (_, Some((k, j, since, from))) if k == key && *j == i => from * (1.0 - t(*since)),
            _ => 0.0,
        }
    }

    /// Whether the shelves scroll or an item rises or settles.
    fn shelf_moving(&self) -> bool {
        let now = Instant::now();
        let lifting = (self.lifted.iter().map(|(_, _, since, _)| since))
            .chain(self.settling.iter().map(|(_, _, since, _)| since))
            .any(|since| now.saturating_duration_since(*since) < shelf::LIFT_TIME);
        lifting || (self.all_files.iter().flatten()).any(|v| v.scroll.moving(now))
    }

    fn view_index(&self, key: &str) -> usize {
        usize::from(self.deck.open() != Some(key))
    }

    fn showing_files(&self, key: &str) -> bool {
        self.all_files[self.view_index(key)]
            .as_ref()
            .is_some_and(|v| v.key == key)
    }

    fn reset_file_views(&mut self) {
        for (view, key) in self
            .all_files
            .iter_mut()
            .zip([self.deck.open(), self.deck.revealed()])
        {
            if view
                .as_ref()
                .is_some_and(|v| Some(v.key.as_str()) != key || !self.notes.contains_key(&v.key))
            {
                *view = None;
            }
        }
    }

    /// The pointer is on `on`: a revealed sheet's shelf goes when it
    /// leaves the sheet (the open one's stays, for the keys).
    fn leave_file_views(&mut self, on: &On) -> bool {
        let view = &mut self.all_files[1];
        if view
            .as_ref()
            .is_some_and(|v| !matches!(on, On::Sheet(s) if *s == v.key))
        {
            *view = None;
            return true;
        }
        false
    }

    /// Where `key`'s text is, and its shelf when it shows.
    fn shelf_area(&self, key: &str) -> Option<Rect> {
        let face = self.face(key)?;
        let area = self.text_rect(face);
        let hit = self.slots.iter().find(|s| s.key == key)?.hit?;
        intersect(area, hit)
    }

    /// `key`'s shelf as it is now, if it shows, before its sheet's tilt.
    fn shelf_layout(&self, key: &str) -> Option<shelf::Shelf> {
        let view = self.all_files[self.view_index(key)].as_ref()?;
        (view.key == key).then_some(())?;
        let row = view.scroll.at(Instant::now());
        let count = self.notes.get(key)?.files.len();
        Some(shelf::layout(self.shelf_area(key)?, count, row))
    }

    /// Scroll `key`'s shelf `by` rows.
    fn scroll_shelf(&mut self, key: &str, by: isize) {
        let Some(shelf) = self.shelf_layout(key) else {
            return;
        };
        let i = self.view_index(key);
        if let Some(view) = &mut self.all_files[i] {
            let row = (view.scroll.row.min(shelf.last_row))
                .saturating_add_signed(by)
                .min(shelf.last_row);
            if row != view.scroll.row {
                view.scroll.to(row, Instant::now());
                self.kick();
            }
        }
    }

    /// A key on the open note's shelf; None if it isn't the shelf's (the
    /// rest then has it: Escape goes back to the text).
    fn shelf_key(&mut self, key: &str, event: &KeyEvent, mods: &Modifiers) -> Option<Vec<Act>> {
        let shelf = self.shelf_layout(key)?;
        let note = self.notes.get(key)?;
        let locked = note.pin == Pin::Locked;
        let files = &note.files;
        let count = files.len();
        let now = Instant::now();
        let view = self.all_files[0].as_mut()?;
        let step = match event.keysym {
            Keysym::a | Keysym::A if mods.ctrl => {
                let paths = files.iter().map(|f| f.path.clone()).collect();
                self.selected_files = Some(FileSelection {
                    key: key.into(),
                    paths,
                    all: true,
                });
                self.kick();
                return Some(Vec::new());
            }
            Keysym::Delete | Keysym::KP_Delete | Keysym::BackSpace => {
                if locked {
                    return Some(Vec::new());
                }
                let selected = self.selected_files.as_ref().filter(|s| s.key == key);
                if selected.is_some_and(|s| s.all) {
                    return Some(vec![Act::RemoveFiles(key.into(), None)]);
                }
                let paths: Vec<_> = if let Some(s) = selected.filter(|s| !s.paths.is_empty()) {
                    s.paths.iter().cloned().collect()
                } else {
                    view.cursor
                        .and_then(|order| count.checked_sub(order + 1))
                        .and_then(|i| files.get(i))
                        .map(|f| f.path.clone())
                        .into_iter()
                        .collect()
                };
                let act = (!paths.is_empty()).then(|| Act::RemoveFiles(key.into(), Some(paths)));
                return Some(act.into_iter().collect());
            }
            Keysym::Return | Keysym::KP_Enter if !mods.ctrl => {
                let file = view.cursor.and_then(|order| {
                    let i = count.checked_sub(order + 1)?;
                    files.get(i).filter(|f| f.path.exists())
                });
                return Some(
                    file.map(|f| Act::File(f.path.clone()))
                        .into_iter()
                        .collect(),
                );
            }
            Keysym::Page_Up | Keysym::KP_Page_Up | Keysym::Page_Down | Keysym::KP_Page_Down => {
                let row = view.scroll.row.min(shelf.last_row);
                let row = match event.keysym {
                    Keysym::Page_Up | Keysym::KP_Page_Up => row.saturating_sub(shelf.visible),
                    _ => (row + shelf.visible).min(shelf.last_row),
                };
                view.scroll.to(row, now);
                self.kick();
                return Some(Vec::new());
            }
            Keysym::Home | Keysym::KP_Home => {
                view.scroll.to(0, now);
                self.kick();
                return Some(Vec::new());
            }
            Keysym::End | Keysym::KP_End => {
                view.scroll.to(shelf.last_row, now);
                self.kick();
                return Some(Vec::new());
            }
            Keysym::Left | Keysym::KP_Left => shelf::Move::Left,
            Keysym::Right | Keysym::KP_Right => shelf::Move::Right,
            Keysym::Up | Keysym::KP_Up => shelf::Move::Up,
            Keysym::Down | Keysym::KP_Down => shelf::Move::Down,
            _ => return None,
        };
        self.selected_files = None;
        view.cursor = shelf::step(view.cursor, step, shelf.columns, count);
        if let Some(order) = view.cursor {
            let row = view.scroll.row.min(shelf.last_row);
            let row = shelf::follow(order, row, shelf.columns, shelf.visible);
            view.scroll.to(row.min(shelf.last_row), now);
        }
        self.kick();
        Some(Vec::new())
    }

    /// A tilted sheet's tilt and the point it is turned about.
    fn sheet_turn(&self, key: &str) -> (f64, (f64, f64)) {
        let slot = self.slots.iter().find(|s| s.key == key);
        let tilt = (slot.and_then(|s| s.shown.as_ref())).map_or(0.0, |(p, _)| p.tilt);
        (tilt, slot.map_or((0.0, 0.0), |s| s.paper.center()))
    }

    /// The item of `key` at (`x`, `y`), or its remove button.
    fn shelf_at(&self, key: &str, x: f64, y: f64) -> Option<BarHit> {
        let shelf = self.shelf_layout(key)?;
        let (tilt, center) = self.sheet_turn(key);
        let (x, y) = rotate((x, y), center, -tilt);
        if !shelf.rows.contains(x, y) {
            return None;
        }
        let note = self.notes.get(key)?;
        let unlocked = note.pin != Pin::Locked;
        shelf.items.into_iter().find_map(|(i, b, l)| {
            let hovering = matches!(&self.bar_hover, Some((k, BarHit::File(j) | BarHit::RemoveFile(j))) if k == key && *j == i);
            // The badge as drawn, lifted or not, and a little around it.
            let remove = (unlocked && hovering)
                .then(|| note.files.get(i))
                .flatten()
                .map(|f| self.shelf_remove(f, b))
                .map(|r| Rect::new(r.x - 2.0, r.y - 2.0 - shelf::LIFT, r.w + 4.0, r.h + 4.0 + shelf::LIFT));
            if remove.is_some_and(|r| r.contains(x, y)) {
                return Some(BarHit::RemoveFile(i));
            }
            (b.contains(x, y) || l.contains(x, y)).then_some(BarHit::File(i))
        })
    }

    /// Where the remove badge of `f`, in the shelf box `b`, rests: inside
    /// the top right corner of its print (or of its type icon, or of the
    /// box while neither is known).
    fn shelf_remove(&self, f: &FileLink, b: Rect) -> Rect {
        let key = self.preview_key(f, b.w, b.h, false);
        let pad = key.pad() as f64;
        let under = match self.preview(&key) {
            // As `shelf_plan` stands it, less its shadow.
            Some(Some(img)) => Rect::new(
                b.center().0 - img.w / 2.0 + pad,
                b.bottom() - (img.h - 2.0 * pad),
                img.w - 2.0 * pad,
                img.h - 2.0 * pad,
            ),
            Some(None) => shelf_icon(b),
            None => b,
        };
        Rect::new(
            under.right() - REMOVE_INSET - REMOVE_SIZE,
            under.y + REMOVE_INSET,
            REMOVE_SIZE,
            REMOVE_SIZE,
        )
    }

    /// What the pointer at (`x`, `y`) is on, topmost first.
    fn on_at(&self, x: f64, y: f64) -> On {
        if self.row_at(x, y).is_some() {
            return On::Strip;
        }
        for card in self.deck.paint_order().into_iter().rev() {
            let hit = (self.slots.iter().find(|s| s.key == card.key)).and_then(|s| s.hit);
            if card.present() && hit.is_some_and(|r| r.contains(x, y)) {
                return match self.deck.held(&card.key) {
                    true => On::Sheet(card.key.clone()),
                    false => On::Margin(card.key.clone()),
                };
            }
        }
        if self.plus_rect.is_some_and(|r| r.contains(x, y)) {
            return On::Plus;
        }
        if self.row_hold.is_some_and(|r| r.contains(x, y)) {
            return On::Strip;
        }
        match self.band_rects().iter().any(|r| r.contains(x, y)) {
            true => On::Strip,
            false => On::Outside,
        }
    }

    /// The file bar part at (`x`, `y`), of the topmost sheet there.
    fn bar_at(&self, x: f64, y: f64) -> Option<(String, BarHit)> {
        let On::Sheet(key) = self.on_at(x, y) else {
            return None;
        };
        if self.deck.open() == Some(&key) && self.open_alpha(&key) <= 0.0 {
            return None;
        }
        let layout = self.bar_layout(&key)?;
        let near = |r: &Rect| r.outset(layout.hit_pad).contains(x, y);
        // Before the margin it is at the bottom of.
        if layout.zoom.is_some_and(|(slot, _)| slot.contains(x, y)) {
            return Some((key, BarHit::Zoom));
        }
        if !layout.color.is_some_and(|r| r.contains(x, y))
            && let Some((color, _)) = layout.swatches.iter().rev().find(|(_, r)| r.contains(x, y))
        {
            return Some((key, BarHit::Swatch(*color)));
        }
        if !layout.clock.is_some_and(|r| r.contains(x, y))
            && let Some((choice, _)) = layout.due_row.iter().rev().find(|(_, r)| r.contains(x, y))
        {
            return Some((key, BarHit::Due(*choice)));
        }
        for (rect, hit) in [
            (layout.color, BarHit::Color),
            (layout.clock, BarHit::Clock),
            (layout.trash, BarHit::Trash),
            (layout.archive, BarHit::Archive),
            (layout.pin, BarHit::Pin),
            (layout.shelf.map(|(_, r)| r), BarHit::Shelf),
        ] {
            if rect.is_some_and(|r| near(&r)) {
                return Some((key, hit));
            }
        }
        if layout.cameras.iter().any(near) {
            return Some((key, BarHit::Screenshot));
        }
        if layout.stash_undo.is_some_and(|r| r.contains(x, y)) {
            return Some((key, BarHit::UndoFiles));
        }
        self.shelf_at(&key, x, y).map(|hit| (key, hit))
    }

    fn scroll_by(&mut self, d: f64) {
        let max = self.max_scroll();
        let scroll = (self.scroll + d).clamp(0.0, max);
        if scroll != self.scroll {
            self.dismiss_completion();
            self.scroll = scroll;
            self.kick();
        }
    }

    fn notice_height(&self) -> f64 {
        if self.notice_text().is_some() {
            self.style.notice_line() * if self.has_conflict() { 2.0 } else { 1.0 }
        } else {
            0.0
        }
    }

    fn has_conflict(&self) -> bool {
        self.draft.as_ref().is_some_and(|d| d.conflict.is_some())
    }

    fn notice_text(&self) -> Option<&str> {
        let draft = self.draft.as_ref()?;
        if let Some(disk) = &draft.conflict {
            let (message, _) = conflict_copy(disk.is_some());
            Some(message)
        } else {
            draft.error.as_deref().or(draft.base().error.as_deref())
        }
    }

    fn body_height(&self) -> i32 {
        let sheet = self.open_sheet();
        (sheet.h - PAD_Y - self.style.file_bar - self.notice_height())
            .floor()
            .max(1.0) as i32
    }

    fn max_scroll(&self) -> f64 {
        (self.layout.height() - self.body_height() as f64).max(0.0)
    }

    pub fn draft_changed(&mut self) {
        self.body_dirty = true;
        self.refresh_completion();
        self.kick();
    }

    pub fn set_linkable_notes(&mut self, notes: Vec<complete::NoteTarget>) {
        let list = &mut self.completion;
        if list.notes != notes {
            list.notes = notes;
            if matches!(list.query, Some((complete::Kind::Note, _))) {
                list.query = None;
                self.refresh_completion();
                self.kick();
            }
        }
    }

    fn refresh_completion(&mut self) {
        let active = self.draft.as_ref().and_then(|d| {
            let note = self.notes.get(&d.key)?;
            let t = d.editor.completion()?;
            Some((t.kind, &d.editor.text()[t.query.clone()], &note.files))
        });
        let list = &mut self.completion;
        if let Some((kind, query, stash)) = active {
            if list
                .query
                .as_ref()
                .is_some_and(|(k, q)| *k == kind && q == query)
            {
                return;
            }
            list.rows = if kind == complete::Kind::Note {
                complete::rank_notes(&list.notes, query)
                    .into_iter()
                    .map(CompletionRow::Note)
                    .collect()
            } else {
                let entries = stash
                    .iter()
                    .enumerate()
                    .map(|(i, f)| (i, f.path.as_path(), f.size.is_some()));
                complete::candidates(entries, kind, query)
                    .into_iter()
                    .map(CompletionRow::File)
                    .collect()
            };
            list.query = Some((kind, query.to_owned()));
        } else {
            list.rows.clear();
            list.query = None;
        }
        list.top = 0;
        list.selected = 0;
        list.hits.clear();
    }

    fn dismiss_completion(&mut self) {
        if let Some(d) = &mut self.draft
            && d.editor.completion().is_some()
        {
            d.editor.dismiss_completion();
            self.refresh_completion();
            self.kick();
        }
    }

    fn completion_key(&mut self, sym: Keysym, mods: &Modifiers) -> Option<Vec<Act>> {
        if self.completion.rows.is_empty() || mods.alt || mods.shift {
            return None;
        }
        match (mods.ctrl, sym) {
            (false, Keysym::Escape) => self.dismiss_completion(),
            (false, Keysym::Up | Keysym::KP_Up) | (true, Keysym::p | Keysym::P) => {
                self.move_completion(-1)
            }
            (false, Keysym::Down | Keysym::KP_Down) | (true, Keysym::n | Keysym::N) => {
                self.move_completion(1)
            }
            (false, Keysym::Tab | Keysym::Return | Keysym::KP_Enter) => {
                return Some(self.accept_completion(self.completion.selected));
            }
            _ => return None,
        }
        Some(Vec::new())
    }

    fn completion_at(&self, x: f64, y: f64) -> Option<usize> {
        self.completion
            .hits
            .iter()
            .find(|(_, rect)| rect.contains(x, y))
            .map(|&(row, _)| row)
    }

    fn move_completion(&mut self, by: isize) {
        let list = &mut self.completion;
        let row = list
            .selected
            .saturating_add_signed(by)
            .min(list.rows.len().saturating_sub(1));
        if row != list.selected {
            list.selected = row;
            self.kick();
        }
    }

    fn scroll_completion(&mut self, hovered: usize, by: isize) {
        let list = &mut self.completion;
        let Some(&(first, _)) = list.hits.first() else {
            return;
        };
        let top = list
            .top
            .saturating_add_signed(by)
            .min(list.rows.len() - list.hits.len());
        if top != list.top {
            list.selected = hovered - first + top;
            list.top = top;
            self.kick();
        }
    }

    fn accept_completion(&mut self, row: usize) -> Vec<Act> {
        let Some(row) = self.completion.rows.get(row).copied() else {
            return Vec::new();
        };
        let Some(d) = &mut self.draft else {
            return Vec::new();
        };
        let Some(note) = self.notes.get(&d.key) else {
            return Vec::new();
        };
        let target = match row {
            CompletionRow::File(i) => note.files.get(i).and_then(|f| {
                f.path
                    .exists()
                    .then_some(complete::Target::File(f.stash_path()))
            }),
            CompletionRow::Note(i) => self.completion.notes.get(i).and_then(|n| {
                n.path.is_file().then_some(complete::Target::Note {
                    path: &n.path,
                    dir: &note.dir,
                    title: &n.title,
                })
            }),
        };
        if !target.is_some_and(|target| d.editor.accept_completion(target)) {
            self.dismiss_completion();
            return Vec::new();
        }
        self.goal_x = None;
        self.follow_caret = true;
        self.draft_changed();
        vec![Act::QueueSave]
    }

    fn edit_style(&self) -> Option<EditStyle> {
        let note = self.notes.get(self.deck.open()?)?;
        Some(EditStyle {
            font: self.style.font.clone(),
            heading_font: Some(UI_FONT.into()),
            size: self.style.font_size,
            color: note.text,
            link: self.style.link,
            selection: (self.style.link & !0xff) | 0x48,
            background: note.paper,
        })
    }

    fn layout_body(&mut self, style: &EditStyle) {
        let width = self.style.content_w(self.open_sheet().w) as i32;
        let area_h = self.body_height() as f64;
        let Some(draft) = &self.draft else { return };
        let editor = &draft.editor;
        let active = if self.focused {
            editor.active_lines()
        } else {
            0..0
        };
        let markdown::Source {
            mut lines,
            links,
            images,
        } = markdown::source_lines(editor.text(), active, self.style.images);
        // The pictures' boxes, known before their pixels come.
        let dir = self.notes.get(&draft.key).map(|n| n.dir.clone());
        let mut found = Vec::new();
        for b in &images {
            let Some(path) = dir.as_ref().and_then(|d| markdown::image_path(&b.dest, d)) else {
                continue;
            };
            let f = FileLink::of(path);
            let dims = match f.exists {
                true => self.dims.get(&self.assets, &f.path, f.mtime),
                false => Some(None),
            };
            let missing = dims == Some(None);
            let border = 2 * PRINT_BORDER;
            let (w, h) = match missing {
                true => (width.clamp(1, 220) as u32, MISSING_HEIGHT),
                false => {
                    let (w, h) = images::size(
                        dims.flatten(),
                        b.size,
                        (width - border as i32) as f64,
                        area_h - border as f64,
                        self.scale as f64,
                    );
                    (w + border, h + border)
                }
            };
            if let Some(line) = lines.get_mut(b.line) {
                line.image = Some(LineImage { w, h, missing });
                found.push((b.line, f.path, f.mtime, missing));
            }
        }
        self.links = links;
        {
            let mut fonts = self.fonts.borrow_mut();
            let Some(fonts) = fonts.as_mut() else { return };
            fonts.edit_layout(&mut self.layout, lines, style, width, self.scale);
        }
        let places = self.layout.images();
        self.body_images = (found.into_iter())
            .filter_map(|(line, path, mtime, missing)| {
                let place = *places.iter().find(|p| p.line == line)?;
                Some(BodyImage {
                    line,
                    path,
                    mtime,
                    missing,
                    place,
                })
            })
            .collect();
        // Only the pictures still shown, at their sizes, are kept.
        let wanted: HashSet<PreviewKey> = (self.body_images.iter())
            .map(|b| self.image_key(b))
            .collect();
        let mut gone = Vec::new();
        self.image_previews.retain(|k, v| {
            let keep = wanted.contains(k);
            if !keep {
                gone.extend(v.take().map(|s| s.buffer));
            }
            keep
        });
        self.stale.extend(gone);
        self.image_arrived.retain(|k, _| wanted.contains(k));
    }

    /// The preview a picture in the text shows: a print of it, at its
    /// box's size.
    fn image_key(&self, b: &BodyImage) -> PreviewKey {
        PreviewKey {
            path: b.path.clone(),
            mtime: b.mtime,
            w: b.place.w.round().max(1.0) as u32,
            h: b.place.h.round().max(1.0) as u32,
            scale: self.scale,
            border: PRINT_BORDER,
            shadow: Some(PRINT_SHADOW),
            grow: true,
        }
    }

    /// The preview `key` of a picture in the text: None until it is here
    /// (it is asked for), then None inside if there is none.
    fn image_preview(&self, key: &PreviewKey) -> Option<Option<Sized>> {
        match self.image_previews.get(key) {
            Some(shown) => Some(shown.clone()),
            None => {
                self.assets.preview(key);
                None
            }
        }
    }

    /// An image's size arrived.
    pub fn dims_ready(
        &mut self,
        path: PathBuf,
        mtime: Option<SystemTime>,
        dims: Option<(u32, u32)>,
    ) {
        let shown = self.body_images.iter().any(|b| b.path == path);
        if self.dims.insert(path, mtime, dims) && shown {
            self.body_dirty = true;
            self.kick();
        }
    }

    fn draw_body(&mut self) {
        let Some(style) = self.edit_style() else {
            return;
        };
        // Zooming lays it out again, at the zoomed size (and back).
        let size = self.open_sheet();
        if self.laid_for != Some(size) {
            self.laid_for = Some(size);
            self.body_dirty = true;
        }
        if self.body_dirty {
            self.layout_body(&style);
        }
        let Some(draft) = &self.draft else { return };
        let height = self.body_height();
        let editor = &draft.editor;
        let caret = self.focused.then(|| editor.line_col(editor.caret()));
        if self.follow_caret
            && let Some(c) = caret.and_then(|p| self.layout.caret(p))
        {
            self.scroll = self.scroll.min(c.y).max(c.y + c.h - height as f64);
        }
        self.scroll = self.scroll.clamp(0.0, self.max_scroll());
        if !self.body_dirty
            && self
                .body_shown
                .as_ref()
                .is_some_and(|b| b.scroll == self.scroll)
        {
            return;
        }
        let selection = caret
            .and_then(|_| editor.selection())
            .map(|r| (editor.line_col(r.start), editor.line_col(r.end)));
        let drawn = {
            let mut fonts = self.fonts.borrow_mut();
            let Some(fonts) = fonts.as_mut() else { return };
            fonts.edit_draw(&self.layout, &style, self.scroll, height, selection, caret)
        };
        let buffer = match shm_buffer(&self.g, &drawn, &self.qh) {
            Ok(b) => b,
            Err(e) => return warn!("editor buffer: {e}"),
        };
        let s = self.scale as f64;
        let image = Sized {
            buffer,
            w: drawn.width as f64 / s,
            h: drawn.height as f64 / s,
        };
        self.stale.extend(
            self.body_shown
                .replace(BodyShown {
                    image,
                    scroll: self.scroll,
                })
                .map(|b| b.image.buffer),
        );
        self.body_dirty = false;
        self.follow_caret = false;
    }

    /// The fonts arrived: the editor and drawer can be drawn.
    pub fn fonts_ready(&mut self) {
        self.kick();
    }

    // -- icons and names -----------------------------------------------------

    /// The icon `names` (the first found) at the bar's size.
    fn named(&self, names: &[&str]) -> NamedIcon {
        NamedIcon {
            name: names.first().map_or(String::new(), |n| n.to_string()),
            fallbacks: names.iter().skip(1).map(|n| n.to_string()).collect(),
            size: ICON as u32 * self.scale as u32,
            theme: None,
            shadow: None,
            scale: self.scale,
        }
    }

    fn generic_icon(&self) -> NamedIcon {
        self.named(&FILE_ICONS)
    }

    fn pin_icon(&self, unpin: bool) -> NamedIcon {
        self.named(&[if unpin {
            "builtin:unpin"
        } else {
            "builtin:pin"
        }])
    }

    fn archive_icon(&self) -> NamedIcon {
        self.named(&["builtin:archive"])
    }

    fn trash_icon(&self) -> NamedIcon {
        self.named(&["builtin:trash"])
    }

    fn clock_icon(&self) -> NamedIcon {
        self.named(&["builtin:clock"])
    }

    /// The due choices to offer now, in the order they are laid out:
    /// the presets still to come, and to clear the due time if there is
    /// one.
    fn due_choices(&self, has_due: bool) -> Vec<Option<Preset>> {
        let now = due::now();
        let presets = due::presets(now, &Local, self.style.morning, self.style.evening);
        (presets.into_iter().map(|(p, _)| Some(p)))
            .chain(has_due.then_some(None))
            .collect()
    }

    /// A file's own icon, once its names are known.
    fn file_icon(&self, path: &PathBuf) -> Option<NamedIcon> {
        let names = self.file_icons.get(path)?;
        let names: Vec<&str> = names.iter().map(String::as_str).collect();
        (!names.is_empty()).then(|| self.named(&names))
    }

    /// A file's type icon on the shelf (never its thumbnail: a preview
    /// is the picture), at the shelf's size.
    fn shelf_type_icon(&self, path: &PathBuf) -> NamedIcon {
        let own = (self.file_icons.get(path).into_iter().flatten())
            .map(String::as_str)
            .filter(|n| !n.contains("/thumbnails/"));
        let names: Vec<&str> = own.chain(FILE_ICONS).collect();
        NamedIcon {
            size: (SHELF_ICON * self.scale as f64) as u32,
            ..self.named(&names)
        }
    }

    /// A file's preview on the shelf, in a box `w`x`h`, lifted or not.
    fn preview_key(&self, f: &FileLink, w: f64, h: f64, lifted: bool) -> PreviewKey {
        PreviewKey {
            path: f.path.clone(),
            mtime: f.mtime,
            w: w.floor().max(1.0) as u32,
            h: h.floor().max(1.0) as u32,
            scale: self.scale,
            border: PRINT_BORDER,
            shadow: Some(if lifted { PRINT_LIFTED } else { PRINT_SHADOW }),
            grow: false,
        }
    }

    /// The preview `key`: None until it is here (it is asked for), then
    /// None inside if the file has none.
    fn preview(&self, key: &PreviewKey) -> Option<Option<Sized>> {
        match self.previews.get(key) {
            Some(shown) => Some(shown.clone()),
            None => {
                self.assets.preview(key);
                None
            }
        }
    }

    /// A preview arrived (None: the file has none).
    pub fn preview_ready(&mut self, key: &PreviewKey, image: Option<Arc<Image>>) {
        // A picture in the text (theirs grow; the shelf's don't, so they
        // are never the same).
        let picture = (self.body_images.iter()).any(|b| !b.missing && self.image_key(b) == *key);
        let shown = (self.notes.values()).any(|n| n.files.iter().any(|f| f.path == key.path));
        if key.scale != self.scale || !(shown || picture) {
            return;
        }
        let s = self.scale as f64;
        let sized = image.and_then(|img| {
            let buffer = (shm_buffer(&self.g, &img, &self.qh))
                .inspect_err(|e| warn!("preview buffer: {e}"))
                .ok()?;
            Some(Sized {
                buffer,
                w: img.width as f64 / s,
                h: img.height as f64 / s,
            })
        });
        let previews = match picture {
            true => {
                self.image_arrived.insert(key.clone(), Instant::now());
                &mut self.image_previews
            }
            false => &mut self.previews,
        };
        if let Some(Some(old)) = previews.insert(key.clone(), sized) {
            self.stale.push(old.buffer);
        }
        self.kick();
    }

    fn ask_standard_icons(&self) {
        for key in [
            self.generic_icon(),
            self.pin_icon(false),
            self.pin_icon(true),
            self.archive_icon(),
            self.trash_icon(),
            self.clock_icon(),
            self.named(&["builtin:close"]),
            self.named(&["builtin:shelf"]),
            self.named(&["builtin:back"]),
            self.named(&["builtin:screenshot"]),
            self.named(&["builtin:zoom-in"]),
            self.named(&["builtin:zoom-out"]),
        ] {
            self.assets.named_icon(&key);
        }
    }

    fn ask_file_icons(&mut self, path: &PathBuf) {
        if !self.file_icons.contains_key(path) && self.asked_icons.insert(path.clone()) {
            self.assets.file_icons(path, false);
        }
    }

    /// A file's icon names arrived (its thumbnail, else its type's).
    pub fn file_icons_ready(&mut self, path: PathBuf, names: Vec<String>) {
        self.asked_icons.remove(&path);
        self.file_icons.insert(path.clone(), names);
        if let Some(key) = self.file_icon(&path) {
            self.assets.named_icon(&key);
        }
        self.kick();
    }

    /// An icon arrived (None: there is none).
    pub fn icon_ready(&mut self, key: NamedIcon, image: Option<Arc<Image>>) {
        let scale = self.scale as u32;
        let bar_icon = [ICON, SHELF_ICON]
            .iter()
            .any(|size| key.size == (size * scale as f64) as u32);
        let row_icon = [ROW_ICON * scale, ROW_COUNT_ICON * scale].contains(&key.size)
            && Button::ALL.iter().any(|button| key.name == button.icon());
        if key.shadow.is_some() || !(bar_icon || row_icon) {
            return;
        }
        self.icons.insert(key, image);
        // The drawer's trash icon may be this one.
        self.drawer_dirty = true;
        self.kick();
    }

    /// The buffer of the icon `key`, `tint`ed (or as it is): None until it
    /// arrived, or if there is none.
    fn icon_buffer(&mut self, key: &NamedIcon, tint: Option<u32>) -> Option<WlBuffer> {
        // Thumbnails show as they are.
        let tint = tint.filter(|_| !key.name.contains("/thumbnails/"));
        if let Some(b) = self.icon_buffers.get(&(key.clone(), tint)) {
            return Some(b.clone());
        }
        let image = match self.icons.get(key) {
            Some(image) => image.clone()?,
            None => {
                self.assets.named_icon(key);
                return None;
            }
        };
        let image = match tint {
            Some(c) => tinted(&image, c),
            None => (*image).clone(),
        };
        let buffer = shm_buffer(&self.g, &image, &self.qh)
            .inspect_err(|e| warn!("icon buffer: {e}"))
            .ok()?;
        self.icon_buffers
            .insert((key.clone(), tint), buffer.clone());
        Some(buffer)
    }

    /// A file's icon: its own, else a generic one.
    fn file_buffer(&mut self, path: &PathBuf, tint: Option<u32>) -> Option<WlBuffer> {
        let own = self.file_icon(path);
        if let Some(own) = own
            && let Some(b) = self.icon_buffer(&own, tint)
        {
            return Some(b);
        }
        let generic = self.generic_icon();
        self.icon_buffer(&generic, tint)
    }

    fn dot(&mut self, paper: u32, ink: u32, selected: bool) -> Option<WlBuffer> {
        let key = (paper, ink, selected);
        if let Some(buffer) = self.dots.get(&key) {
            return Some(buffer.clone());
        }
        let size = ICON as u32 * self.scale as u32;
        let mut rgba = Vec::new();
        for y in 0..size {
            for x in 0..size {
                let coord = |i| ((i as f64 + 0.5) / size as f64 - 0.5) * ICON;
                let r = coord(x).hypot(coord(y));
                let (color, coverage) = if r <= 4.5 {
                    (paper, 1.0)
                } else if selected && r >= 6.0 {
                    (
                        ink,
                        ((r - 6.0).min(7.8 - r) * self.scale as f64 + 0.5).clamp(0.0, 1.0),
                    )
                } else {
                    (ink, (5.7 - r).clamp(0.0, 1.0))
                };
                let [r, g, b, a] = color.to_be_bytes();
                rgba.extend([r, g, b, (a as f64 * coverage).round() as u8]);
            }
        }
        let image = Image {
            width: size,
            height: size,
            data: wl_shell_render::image::to_argb8888(&rgba),
        };
        let buffer = shm_buffer(&self.g, &image, &self.qh)
            .inspect_err(|e| warn!("color dot: {e}"))
            .ok()?;
        if self.dots.len() >= 64 {
            self.stale.extend(self.dots.drain().map(|(_, b)| b));
        }
        self.dots.insert(key, buffer.clone());
        Some(buffer)
    }

    /// A name label: None until the worker drew it (it is asked for).
    fn line(&mut self, key: LineKey) -> Option<Sized> {
        if let Some(i) = self.lines.iter().position(|(k, _)| *k == key) {
            let entry = self.lines.remove(i);
            let sized = entry.1.clone();
            self.lines.insert(0, entry);
            return sized;
        }
        let request = PillRequest {
            text: key.text.clone(),
            spans: Vec::new(),
            max_width: key.width.max(1),
            scale: self.scale,
            style: key.style(&self.style),
        };
        if key.tooltip {
            self.assets.pill(0, request);
        } else {
            self.assets.line(0, request);
        }
        self.lines.insert(0, (key, None));
        while self.lines.len() > LINES {
            if let Some((_, Some(s))) = self.lines.pop() {
                self.stale.push(s.buffer);
            }
        }
        None
    }

    /// A line of text from the worker: a name label, if still wanted.
    pub fn line_ready(&mut self, request: &PillRequest, pill: &text::Pill) {
        if request.scale != self.scale {
            return;
        }
        let mut changed = false;
        for (key, sized) in &mut self.lines {
            let same = key.text == request.text
                && key.width.max(1) == request.max_width
                && key.style(&self.style) == request.style;
            if !same || sized.is_some() {
                continue;
            }
            let mut image = pill.image.clone();
            if key.strike {
                strike(&mut image, key.color, self.scale);
            }
            match shm_buffer(&self.g, &image, &self.qh) {
                Ok(buffer) => {
                    *sized = Some(Sized {
                        buffer,
                        w: pill.width as f64,
                        h: pill.height as f64,
                    });
                    changed = true;
                }
                Err(e) => warn!("label buffer: {e}"),
            }
        }
        if changed {
            self.kick();
        }
    }

    // -- the drawer --------------------------------------------------------

    /// What the open drawer lists, if one is open.
    pub fn drawer_kind(&self) -> Option<drawer::Kind> {
        self.drawer.as_ref().map(|st| st.drawer.kind())
    }

    /// The notes to show, and the drawer if it is open, as the deck's
    /// cards: the drawer is the last one, a sheet of its own.
    fn sync_deck(&mut self) {
        let mut items = self.items.clone();
        if self.drawer.is_some() {
            items.push(Item {
                key: drawer::KEY.into(),
                look: Look {
                    color: self.style.drawer,
                    tilt: 0.0,
                    accent: None,
                },
                group: Group::Drawer,
                cross: false,
            });
        }
        self.deck.set(items);
    }

    /// Open a drawer of `entries`: its sheet comes out and stays, and it
    /// asks for the keyboard. The program has already saved any draft.
    pub fn open_drawer(&mut self, kind: drawer::Kind, entries: Vec<drawer::Entry>) {
        // A note or another drawer goes.
        self.close();
        self.drawer_kind = kind;
        self.drawer = Some(DrawerState {
            drawer: Drawer::new(kind, entries),
            filter: FilterField::new(""),
            field_scroll: 0.0,
            hover: None,
            wheel: 0.0,
        });
        self.deck.open_note(drawer::KEY);
        self.sync_deck();
        self.drawer_dirty = true;
        self.set_keyboard(KeyboardInteractivity::Exclusive);
        self.kick();
    }

    /// The drawer `kind`, if open, lists `entries` now.
    pub fn set_drawer_entries(&mut self, kind: drawer::Kind, entries: Vec<drawer::Entry>) {
        if let Some(st) = self.drawer.as_mut().filter(|st| st.drawer.kind() == kind) {
            st.drawer.set_entries(entries);
            self.drawer_changed();
        }
    }

    /// Close the drawer, if open, without giving the keyboard back (the
    /// caller does, or asks for it again): its card leaves.
    fn drop_drawer(&mut self) {
        if self.drawer.take().is_none() {
            return;
        }
        self.stale
            .extend(self.drawer_shown.take().map(|s| s.buffer));
        self.trash.clear();
        if self.deck.open() == Some(drawer::KEY) {
            self.deck.close();
        }
        self.sync_deck();
    }

    /// The drawer's margin: its name, turned.
    fn drawer_margin(&self, role: Role, sheet: Size) -> paper::Margin {
        let m = &self.style.metrics;
        let ink = self.drawer_ink();
        paper::Margin {
            width: m.header as i32,
            ink,
            crease: true,
            label: Some(paper::Label {
                text: self.drawer_kind.label().to_uppercase(),
                style: self.style.small((ink & !0xff) | 0xc8),
                spacing: LABEL_SPACING,
                top: LABEL_PAD as i32,
                len: label_len(role, sheet.h, m.header_length, 0.0),
            }),
        }
    }

    /// The text's color on the drawer's paper.
    fn drawer_ink(&self) -> u32 {
        Config::ink_on(self.style.drawer)
    }

    /// Something about the drawer changed: draw it again.
    fn drawer_changed(&mut self) {
        self.drawer_dirty = true;
        self.kick();
    }

    /// Where the drawer's body is on an open sheet.
    fn drawer_area(&self, face: Rect) -> Rect {
        let body = self.body_rect(face);
        Rect::new(
            body.x + PAD_X,
            face.y + PAD_Y,
            self.style.content_w(face.w),
            (face.h - 2.0 * PAD_Y).max(0.0),
        )
    }

    /// The drawer's body and what is where on it (from its corner).
    fn drawer_layout(&self) -> Option<(Rect, drawer::Layout)> {
        let st = self.drawer.as_ref()?;
        let face = self.face(drawer::KEY)?;
        let area = self.drawer_area(face);
        let size = self.style.font_size;
        let (row, foot) = (drawerview::row_height(size), drawerview::foot_height(size));
        let layout = drawer::layout(area.w, area.h, row, foot, st.drawer.len());
        Some((area, layout))
    }

    /// The same, and the drawer is told how many rows that has room for.
    fn drawer_geometry(&mut self) -> Option<(Rect, drawer::Layout)> {
        let (area, layout) = self.drawer_layout()?;
        let st = self.drawer.as_mut()?;
        if st.drawer.set_capacity(layout.capacity()) {
            self.drawer_dirty = true;
        }
        Some((area, layout))
    }

    /// What a file dropped at (`x`, `y`) on the open drawer makes: a
    /// note from the template there, on the Templates drawer.
    fn drawer_file_target(&self, x: f64, y: f64) -> Option<FileTarget> {
        let st = self.drawer.as_ref()?;
        if st.drawer.kind() != drawer::Kind::Templates {
            return None;
        }
        let (area, layout) = self.drawer_layout()?;
        let (x, y) = (x - area.x, y - area.y);
        let shown = st.drawer.window().len();
        let n = (layout.rows.iter().take(shown)).position(|r| r.contains(x, y))?;
        Some(FileTarget::Template(st.drawer.row(n)?.key.clone()))
    }

    /// What of the drawer is at (`x`, `y`).
    fn drawer_hit(&mut self, x: f64, y: f64) -> Option<DrawerHit> {
        let (area, layout) = self.drawer_geometry()?;
        let (x, y) = (x - area.x, y - area.y);
        if !Rect::new(0.0, 0.0, area.w, area.h).contains(x, y) {
            return None;
        }
        if layout.scope.contains(x, y) {
            return Some(DrawerHit::Scope);
        }
        if layout.filter.contains(x, y) {
            return Some(DrawerHit::Filter);
        }
        let st = self.drawer.as_ref()?;
        let shown = st.drawer.window().len();
        let has_action = st.drawer.kind().row_action().is_some();
        for (n, row) in layout.rows.iter().enumerate().take(shown) {
            if row.contains(x, y) {
                let on_action =
                    has_action && drawer::trash_rect(*row, drawerview::ICON).contains(x, y);
                return Some(match on_action {
                    true => DrawerHit::Action(n),
                    false => DrawerHit::Row(n),
                });
            }
        }
        None
    }

    /// The pointer moved over the drawer (or it moved under it). Returns
    /// whether what is hovered changed.
    fn update_drawer_hover(&mut self, x: f64, y: f64) -> bool {
        let hit = self.drawer_hit(x, y);
        let Some(st) = &mut self.drawer else {
            return false;
        };
        if st.hover == hit {
            return false;
        }
        st.hover = hit;
        // An armed trash button is for the row it was armed on.
        self.trash.clear();
        self.drawer_dirty = true;
        true
    }

    /// A click at (`x`, `y`) on the drawer's sheet.
    fn drawer_click(&mut self, core: &Core<WlNote>, x: f64, y: f64, mods: &Modifiers) -> Vec<Act> {
        let Some(face) = self.face(drawer::KEY) else {
            return Vec::new();
        };
        if self.margin_rect(face).contains(x, y) {
            return vec![Act::Close];
        }
        let Some(hit) = self.drawer_hit(x, y) else {
            return Vec::new();
        };
        let row_key = |st: &DrawerState, n: usize| st.drawer.row(n).map(|e| e.key.clone());
        match hit {
            DrawerHit::Scope => {
                if let Some(st) = &mut self.drawer {
                    st.drawer.toggle_scope();
                }
                self.drawer_changed();
                Vec::new()
            }
            DrawerHit::Filter => {
                self.drawer_place_caret(x);
                Vec::new()
            }
            DrawerHit::Row(n) => {
                let key = self.drawer.as_mut().and_then(|st| {
                    st.drawer.select(n);
                    row_key(st, n)
                });
                let kind = self.drawer_kind();
                self.drawer_changed();
                // Ctrl, on a hidden note: show it again and leave the
                // drawer, to bring back several.
                (kind.zip(key))
                    .map(|(kind, k)| pick(kind, k, mods.ctrl))
                    .into_iter()
                    .collect()
            }
            DrawerHit::Action(n) => {
                let Some(key) = self.drawer.as_ref().and_then(|st| row_key(st, n)) else {
                    return Vec::new();
                };
                match self.drawer_kind().and_then(drawer::Kind::row_action) {
                    Some(drawer::RowAction::Clear) => vec![Act::Due(key, None)],
                    Some(drawer::RowAction::Trash) => {
                        let confirmed = self.trash.click(Instant::now());
                        if !confirmed {
                            let surface = self.surface().clone();
                            if let Err(e) =
                                core.timer(bar::TRASH_TIMEOUT, move |app: &mut WlNote, core| {
                                    app.column_timer(core, &surface, Timer::Trash);
                                })
                            {
                                warn!("trash confirmation: {e}");
                            }
                        }
                        self.drawer_changed();
                        confirmed.then_some(Act::Trash(key)).into_iter().collect()
                    }
                    None => Vec::new(),
                }
            }
        }
    }

    /// The wheel moved `d` over the drawer: whole rows scroll.
    fn drawer_wheel(&mut self, d: f64) {
        let row = drawerview::row_height(self.style.font_size);
        let Some(st) = &mut self.drawer else {
            return;
        };
        st.wheel += d;
        let rows = (st.wheel / row).trunc();
        if rows != 0.0 {
            st.wheel -= rows * row;
            st.drawer.scroll(rows as isize);
            self.drawer_changed();
        }
    }

    /// The filter's text changed: list what matches it.
    fn drawer_filter_changed(&mut self) {
        if let Some(st) = &mut self.drawer {
            let text = st.filter.text.clone();
            st.drawer.set_filter(&text);
        }
        self.drawer_changed();
    }

    /// A key while the drawer is open: typing filters, the arrows move,
    /// Enter picks (Ctrl: and the drawer stays), Tab switches the scope,
    /// Escape closes.
    fn drawer_key(&mut self, event: &KeyEvent, mods: &Modifiers) -> Vec<Act> {
        self.paste_serial = self.paste_serial.wrapping_add(1);
        let serial = self.paste_serial;
        let sym = event.keysym;
        let Some(st) = &mut self.drawer else {
            return Vec::new();
        };
        let (ctrl, shift) = (mods.ctrl, mods.shift);
        let anchor = st.filter.anchor();
        let mut acts = Vec::new();
        let mut edited = false;
        let mut moved = true;
        match sym {
            Keysym::Escape => return vec![Act::Close],
            Keysym::Return | Keysym::KP_Enter => {
                let kind = st.drawer.kind();
                return (st.drawer.selected())
                    .map(|e| pick(kind, e.key.clone(), ctrl))
                    .into_iter()
                    .collect();
            }
            Keysym::v | Keysym::V if ctrl => return vec![Act::Paste(serial)],
            Keysym::c | Keysym::C | Keysym::x | Keysym::X if ctrl => {
                let cut = matches!(sym, Keysym::x | Keysym::X);
                let text = match cut {
                    true => st.filter.cut(),
                    false => st.filter.selected().map(str::to_owned),
                };
                edited = cut && text.is_some();
                acts.extend(text.map(Act::Copy));
            }
            Keysym::a | Keysym::A if ctrl => st.filter.select_all(),
            Keysym::u | Keysym::U if ctrl => {
                st.filter.select_all();
                edited = st.filter.cut().is_some();
            }
            Keysym::n | Keysym::N if ctrl => st.drawer.step(1),
            Keysym::p | Keysym::P if ctrl => st.drawer.step(-1),
            Keysym::Down | Keysym::KP_Down => st.drawer.step(1),
            Keysym::Up | Keysym::KP_Up => st.drawer.step(-1),
            Keysym::Page_Down => st.drawer.step(st.drawer.page()),
            Keysym::Page_Up => st.drawer.step(-st.drawer.page()),
            Keysym::Home | Keysym::KP_Home if ctrl => st.drawer.jump(false),
            Keysym::End | Keysym::KP_End if ctrl => st.drawer.jump(true),
            Keysym::Tab | Keysym::ISO_Left_Tab => st.drawer.toggle_scope(),
            Keysym::BackSpace => {
                st.filter.backspace(ctrl);
                edited = true;
            }
            Keysym::Delete | Keysym::KP_Delete => {
                st.filter.delete(ctrl);
                edited = true;
            }
            Keysym::Left | Keysym::KP_Left => st.filter.left(ctrl),
            Keysym::Right | Keysym::KP_Right => st.filter.right(ctrl),
            Keysym::Home | Keysym::KP_Home => st.filter.home(),
            Keysym::End | Keysym::KP_End => st.filter.end(),
            _ if !ctrl && !mods.alt => match &event.utf8 {
                Some(s) => {
                    st.filter.insert(s);
                    edited = true;
                }
                None => moved = false,
            },
            _ => moved = false,
        }
        if shift
            && matches!(
                sym,
                Keysym::Left
                    | Keysym::KP_Left
                    | Keysym::Right
                    | Keysym::KP_Right
                    | Keysym::Home
                    | Keysym::KP_Home
                    | Keysym::End
                    | Keysym::KP_End
            )
            && !ctrl
        {
            st.filter.extend_from(anchor);
        }
        match (edited, moved) {
            (true, _) => self.drawer_filter_changed(),
            (false, true) => self.drawer_changed(),
            (false, false) => {}
        }
        acts
    }

    /// The filter as a field to draw.
    fn drawer_filter_field(&self) -> Option<Field> {
        let st = self.drawer.as_ref()?;
        let sheet = self.sheet_of(drawer::KEY);
        let width = drawer::field_width(self.style.content_w(sheet.w));
        Some(Field {
            text: st.filter.text.clone(),
            caret: self.focused.then_some(st.filter.caret),
            selection: st
                .filter
                .selection()
                .map(|r| (r, (self.style.link & !0xff) | 0x48)),
            style: text::Style {
                font: UI_FONT.into(),
                size: drawerview::title_size(self.style.font_size),
                color: self.drawer_ink(),
                background: 0,
            },
            bold: false,
            width: width.round() as i32,
            scroll: st.field_scroll,
            scale: self.scale,
        })
    }

    /// A click at `x` on the filter: the caret goes there.
    fn drawer_place_caret(&mut self, x: f64) {
        let Some((area, layout)) = self.drawer_geometry() else {
            return;
        };
        let Some(field) = self.drawer_filter_field() else {
            return;
        };
        let from = area.x + layout.filter.x + drawer::INSET;
        let at = {
            let mut fonts = self.fonts.borrow_mut();
            let Some(fonts) = fonts.as_mut() else {
                return;
            };
            fonts.field_index(&field, x - from)
        };
        if let Some(st) = &mut self.drawer {
            st.filter.set_caret(at);
        }
        self.drawer_changed();
    }

    /// Draw the drawer's body if anything about it changed (and the fonts
    /// are there).
    fn draw_drawer(&mut self) {
        let Some((area, layout)) = self.drawer_geometry() else {
            return;
        };
        if !self.drawer_dirty && self.drawer_shown.is_some() {
            return;
        }
        let Some(field) = self.drawer_filter_field() else {
            return;
        };
        let Some(st) = &self.drawer else {
            return;
        };
        let ink = self.drawer_ink();
        let armed = self.trash.armed(Instant::now());
        let hover = st.hover;
        let d = &st.drawer;
        let rows: Vec<drawerview::Row> = (0..d.window().len())
            .filter_map(|n| {
                let e = d.row(n)?;
                Some(drawerview::Row {
                    title: e.title.clone(),
                    sub: e.subtitle(),
                    color: e.color,
                    overdue: e.overdue,
                    dim: e.dim,
                    selected: d.is_selected(n),
                    hovered: matches!(
                        hover,
                        Some(DrawerHit::Row(i) | DrawerHit::Action(i)) if i == n
                    ),
                })
            })
            .collect();
        let action = match (hover, d.kind().row_action()) {
            (Some(DrawerHit::Row(n) | DrawerHit::Action(n)), Some(kind)) if n < rows.len() => {
                let lit = matches!(hover, Some(DrawerHit::Action(_)));
                match kind {
                    drawer::RowAction::Trash => {
                        let tint = match (lit, armed) {
                            (true, true) => TRASH_RED,
                            (true, false) => ink,
                            _ => (ink & !0xff) | 0xa0,
                        };
                        (self.icons.get(&self.trash_icon()))
                            .and_then(|i| i.as_ref())
                            .map(|image| (n, drawerview::Action::Icon(tinted(image, tint))))
                    }
                    drawer::RowAction::Clear => {
                        let color = if lit { ink } else { (ink & !0xff) | 0xa0 };
                        Some((n, drawerview::Action::Glyph("✓", color)))
                    }
                }
            }
            _ => None,
        };
        let empty = d.is_empty().then(|| {
            match (d.filter().trim().is_empty(), d.elsewhere()) {
                (true, elsewhere) => d.kind().empty(elsewhere),
                (false, false) => "No matches",
                (false, true) => "No matches here · Tab for all",
            }
            .to_owned()
        });
        let view = drawerview::View {
            scale: self.scale,
            w: area.w,
            h: area.h,
            layout: &layout,
            font: UI_FONT,
            size: self.style.font_size,
            ink,
            overdue: self.style.overdue,
            filter: field,
            placeholder: match d.kind() {
                drawer::Kind::Templates => "Search templates",
                _ => "Search notes",
            },
            scope: match d.kind().scoped() {
                true => d.scope().label().to_owned(),
                false => String::new(),
            },
            scope_lit: hover == Some(DrawerHit::Scope),
            rows,
            action,
            empty,
            above: d.above(),
            more: d.below(),
        };
        let (image, scroll) = {
            let mut fonts = self.fonts.borrow_mut();
            let Some(fonts) = fonts.as_mut() else {
                return;
            };
            drawerview::compose(fonts, &mut self.drawer_lines, &view)
        };
        let buffer = match shm_buffer(&self.g, &image, &self.qh) {
            Ok(buffer) => buffer,
            Err(e) => return warn!("drawer buffer: {e}"),
        };
        let s = self.scale as f64;
        let sized = Sized {
            buffer,
            w: image.width as f64 / s,
            h: image.height as f64 / s,
        };
        self.stale
            .extend(self.drawer_shown.replace(sized).map(|s| s.buffer));
        if let Some(st) = &mut self.drawer {
            st.field_scroll = scroll;
        }
        self.drawer_dirty = false;
    }

    /// The drawer's body, on its sheet.
    fn place_drawer(&mut self, face: Option<Rect>, alpha: f64, surface: Rect) {
        self.notice.clear();
        self.show_bar(true, None);
        let Some(face) = face else {
            self.text.clear();
            return;
        };
        self.draw_drawer();
        let area = self.drawer_area(face);
        if let Some(image) = &self.drawer_shown {
            let s = self.scale as f64;
            self.text_shown = place_image(&mut self.text, image, area, surface, s, alpha);
        }
        if self.text_shown.is_none() {
            self.text.clear();
        }
    }

    // -- frames ------------------------------------------------------------

    fn request_frame(&mut self) {
        let surface = self.layer.wl_surface();
        surface.frame(&self.qh, FrameCallbackData(surface.clone()));
        self.frame_pending = true;
        self.frames.0 += 1;
    }

    // -- screenshots ---------------------------------------------------------

    /// Get out of the way of a screenshot: hide everything at once, and
    /// know when that is on screen (`stowed`).
    pub fn stow(&mut self) {
        if self.stow != Stow::Shown {
            return;
        }
        if !self.configured {
            self.stow = Stow::Hidden;
            return;
        }
        self.clear_all();
        self.set_input(&[]);
        self.input = Some(Vec::new());
        // A callback of its own, even if one is pending for an earlier
        // commit.
        self.request_frame();
        self.stow = Stow::Hiding(self.frames.0);
        self.layer.commit();
    }

    /// Whether the column's hiding for a screenshot is on screen.
    pub fn stowed(&self) -> bool {
        self.stow == Stow::Hidden
    }

    /// Come back as it was after a screenshot; an open note (or drawer)
    /// asks for the keyboard again.
    pub fn unstow(&mut self) {
        if self.stow == Stow::Shown {
            return;
        }
        self.stow = Stow::Shown;
        self.input = None;
        if self.deck.open().is_some() {
            self.keyboard = KeyboardInteractivity::None;
            self.set_keyboard(KeyboardInteractivity::Exclusive);
        }
        self.clock.restart();
        self.render();
    }

    /// Hide every subsurface.
    fn clear_all(&mut self) {
        for slot in &mut self.slots {
            slot.sub.clear();
            slot.foot.clear();
            slot.under.clear();
        }
        for sub in (self.backdrops.iter_mut().flatten()).chain([
            &mut self.plus,
            &mut self.row_label,
            &mut self.text,
            &mut self.notice,
        ]) {
            sub.clear();
        }
        for sub in &mut self.image_subs {
            sub.clear();
        }
        self.clear_completion_view();
        for slot in &mut self.row_slots {
            slot.disc.clear();
            slot.glyph.clear();
            slot.count.clear();
        }
        self.open_bar.clear();
        self.reveal_bar.clear();
    }

    /// Something changed: draw it on the next frame.
    pub fn kick(&mut self) {
        if !self.configured || self.frame_pending {
            return;
        }
        self.clock.start();
        self.request_frame();
        self.layer.commit();
    }

    /// The frame callback, with its timestamp: advance the springs and draw.
    pub fn frame_done(&mut self, time: u32) {
        self.frame_pending = false;
        self.frames.1 += 1;
        if let Stow::Hiding(n) = self.stow
            && self.frames.1 >= n
        {
            self.stow = Stow::Hidden;
        }
        let dt = self.clock.tick(time);
        let moving = self.deck.advance(dt);
        for slot in &mut self.row_slots {
            slot.out.advance(dt);
        }
        let moving = moving || self.row_moving();
        if !moving {
            self.clock.stop();
        }
        self.render();
    }

    /// Apply the current state to every subsurface and commit, asking for
    /// another frame while anything moves.
    pub fn render(&mut self) {
        if !self.configured || self.width == 0 || self.height == 0 {
            return;
        }
        if self.stow != Stow::Shown {
            // Nothing shows until it comes back, which draws it all.
            self.clock.stop();
            self.layer.commit();
            return;
        }
        self.place_all();
        let now = Instant::now();
        let animating_palette = [self.palette_since, self.due_since]
            .into_iter()
            .flatten()
            .any(|t| t.elapsed() < PALETTE_TIME);
        let fading = self.zoom_button.as_ref().is_some_and(|g| g.fading(now));
        let moving = self.deck.moving()
            || self.row_moving()
            || self.shelf_moving()
            || fading
            || (self.image_arrived.values())
                .any(|t| now.saturating_duration_since(*t) < IMAGE_FADE);
        if (moving || animating_palette) && !self.frame_pending {
            self.request_frame();
        }
        self.layer.commit();
    }

    // -- geometry ----------------------------------------------------------

    fn surface_rect(&self) -> Rect {
        Rect::new(0.0, 0.0, self.width as f64, self.height as f64)
    }

    /// How far behind the edge a card goes to be out of sight, shadow
    /// included.
    fn reach(&self) -> f64 {
        (self.style.lifted.or(self.style.shadow)).map_or(0, |s| s.pad()) as f64 + BEHIND
    }

    /// How far a card is out now, its presence included.
    fn out_now(&self, card: &Card) -> f64 {
        lerp(-self.reach(), card.out.value, card.presence.value)
    }

    /// A rect `w` wide whose side that comes out is `out` from the edge.
    fn out_rect(&self, out: f64, w: f64, y: f64, h: f64) -> Rect {
        match self.style.edge {
            Edge::Right => Rect::new(self.width as f64 - out, y, w, h),
            Edge::Left => Rect::new(out - w, y, w, h),
        }
    }

    /// Where a card's paper starts along the edge now: at the top of its
    /// length, so a paper growing or shrinking (a header into a sheet, or
    /// back, or into its marker) keeps its top, title and all, where the
    /// card's top is, rather than sliding past it from being centered, and
    /// one paper replacing another mid-way starts where it did.
    fn top(card: &Card) -> f64 {
        card.y.value - card.len.value / 2.0
    }

    /// Where the part of a card that is out takes the pointer: as far as
    /// it is out, `l` long from `top`.
    fn hit_rect(&self, card: &Card, top: f64, l: f64) -> Option<Rect> {
        let o = self.out_now(card);
        let r = match self.style.edge {
            Edge::Right => Rect::new(self.width as f64 - o, top, o, l),
            Edge::Left => Rect::new(0.0, top, o, l),
        };
        intersect(r, self.surface_rect())
    }

    /// The size `card`'s sheet lays out at: its text, bar, shelf and
    /// margin are placed for it. Zoomed (or on the way back from it), the
    /// zoomed size.
    fn sheet(&self, card: &Card) -> Size {
        match self.deck.zooming() == Some(card.key.as_str()) {
            true => self.zoom_sheet(),
            false => self.style.sheet(),
        }
    }

    /// A zoomed sheet's size.
    fn zoom_sheet(&self) -> Size {
        let (w, h) = self.deck.zoom_size();
        Size { w, h }
    }

    /// Whether `key` is the open note, zoomed.
    fn zoomed(&self, key: &str) -> bool {
        self.deck.zoomed() && self.deck.open() == Some(key)
    }

    /// How long `card`'s sheet shows: a zooming one as long as the card
    /// is (it grows and shrinks with it), else its whole length.
    fn shown_len(&self, card: &Card) -> f64 {
        let sheet = self.sheet(card);
        match self.deck.zooming() == Some(card.key.as_str()) {
            true => (card.len.value).clamp(self.style.metrics.sheet_height, sheet.h),
            false => sheet.h,
        }
    }

    /// The same, of `key` (a sheet's, if it isn't shown).
    fn sheet_of(&self, key: &str) -> Size {
        match self.deck.cards().iter().find(|c| c.key == key) {
            Some(card) => self.sheet(card),
            None => self.style.sheet(),
        }
    }

    /// The open card's sheet.
    fn open_sheet(&self) -> Size {
        self.deck
            .open()
            .map_or(self.style.sheet(), |k| self.sheet_of(k))
    }

    /// Where a held note's sheet is, as on screen (without what reaches
    /// behind the edge).
    fn face(&self, key: &str) -> Option<Rect> {
        let card = self.deck.cards().iter().find(|c| c.key == key)?;
        let (w, h) = (self.sheet(card).w, self.shown_len(card));
        Some(self.out_rect(self.out_now(card), w, Self::top(card), h))
    }

    fn margin_rect(&self, face: Rect) -> Rect {
        margin_of(face, self.style.metrics.header, self.style.edge)
    }

    fn body_rect(&self, face: Rect) -> Rect {
        let mw = self.style.metrics.header;
        match self.style.edge {
            Edge::Right => Rect::new(face.x + mw, face.y, face.w - mw, face.h),
            Edge::Left => Rect::new(face.x, face.y, face.w - mw, face.h),
        }
    }

    fn text_rect(&self, face: Rect) -> Rect {
        let body = self.body_rect(face);
        let h = (face.h - PAD_Y - self.style.file_bar).max(0.0);
        let w = self.style.content_w(face.w);
        Rect::new(body.x + PAD_X, face.y + PAD_Y, w, h)
    }

    fn notice_rect(&self, face: Rect) -> Rect {
        let area = self.text_rect(face);
        Rect::new(area.x, area.y, area.w, self.notice_height().min(area.h))
    }

    fn editor_rect(&self, face: Rect) -> Rect {
        let area = self.text_rect(face);
        let h = self.notice_rect(face).h;
        Rect::new(area.x, area.y + h, area.w, area.h - h)
    }

    fn notice_buttons(&self, area: Rect) -> (Rect, Rect) {
        let y = area.y + self.style.notice_line();
        let h = (area.bottom() - y).max(0.0);
        let w = (area.w / 2.0).floor();
        (Rect::new(area.x, y, w, h), Rect::new(area.x + w, y, w, h))
    }

    fn place_notice(&mut self, face: Rect, surface: Rect, alpha: f64) {
        let area = self.notice_rect(face);
        let Some(message) = self.notice_text() else {
            self.notice.clear();
            return;
        };
        let actions = self.draft.as_ref().and_then(|d| {
            d.conflict
                .as_ref()
                .map(|disk| conflict_copy(disk.is_some()).1)
        });
        let label = if let Some([left, right]) = actions {
            format!("{message}\n{left}\n{right}")
        } else {
            message.to_owned()
        };
        if self.notice_shown.as_ref().is_none_or(|(s, _)| *s != label) {
            let drawn = {
                let mut fonts = self.fonts.borrow_mut();
                let Some(fonts) = fonts.as_mut() else { return };
                let mut field = Field {
                    text: message.to_owned(),
                    caret: None,
                    selection: None,
                    style: self.style.small(TRASH_RED),
                    bold: true,
                    width: area.w.floor().max(1.0) as i32,
                    scroll: 0.0,
                    scale: self.scale,
                };
                let mut image = fonts.field(&field).image;
                if let Some(actions) = actions {
                    let s = self.scale as usize;
                    let row = self.style.notice_line() as usize * s;
                    let width = image.width as usize;
                    let height = row * 2;
                    image.height = height as u32;
                    image.data.resize(width * height * 4, 0);
                    field.width /= 2;
                    for (i, name) in actions.into_iter().enumerate() {
                        field.text = name.into();
                        let button = fonts.field(&field).image;
                        let w = button.width as usize;
                        for (j, pixels) in button.data.chunks_exact(w * 4).take(row).enumerate() {
                            let start = ((row + j) * width + i * w) * 4;
                            image.data[start..start + w * 4].copy_from_slice(pixels);
                        }
                    }
                }
                image
            };
            if let Ok(buffer) = shm_buffer(&self.g, &drawn, &self.qh) {
                let sized = Sized {
                    buffer,
                    w: drawn.width as f64 / self.scale as f64,
                    h: drawn.height as f64 / self.scale as f64,
                };
                self.stale.extend(
                    self.notice_shown
                        .replace((label, sized))
                        .map(|(_, s)| s.buffer),
                );
            }
        }
        if let Some((_, image)) = &self.notice_shown
            && let Some(buffer) = place_image(
                &mut self.notice,
                image,
                area,
                surface,
                self.scale as f64,
                alpha,
            )
        {
            self.attached.push(buffer);
        } else {
            self.notice.clear();
        }
    }

    fn bar_rect(&self, face: Rect) -> Rect {
        let body = self.body_rect(face);
        let h = self.style.file_bar;
        let w = self.style.content_w(face.w);
        Rect::new(body.x + PAD_X, face.bottom() - h, w, h)
    }

    /// The edge bands (see `Deck::bands`).
    fn band_rects(&self) -> Vec<Rect> {
        (self.deck.bands().into_iter())
            .map(|(top, bottom, w)| self.out_rect(w, w, top, bottom - top))
            .collect()
    }

    /// Where the parts of `key`'s file bar are, if it shows one.
    fn bar_layout(&self, key: &str) -> Option<BarLayout> {
        let note = self.notes.get(key)?;
        let open = self.deck.open() == Some(key);
        if !self.deck.held(key) {
            return None;
        }
        let face = self.face(key)?;
        let bar = self.bar_rect(face);
        let mid = bar.y + bar.h / 2.0;
        let preview_palette = !open && note.pin != Pin::Locked;
        let has_details = !note.files.is_empty() || note.due.is_some() || note.stash_undo.is_some();
        let grid = self.showing_files(key);
        let camera = open && self.row_available.screenshot;
        // A hovered sheet has the camera too, at the bar's end, for a
        // screenshot in one click (on the shelf, its own camera is there).
        let preview_camera = !open && !grid && self.row_available.screenshot;
        let slots = if camera {
            8.0
        } else if open {
            7.0
        } else if preview_palette && has_details {
            if preview_camera { 4.0 } else { 3.0 }
        } else if preview_camera {
            2.0
        } else {
            1.0
        };
        let pitch = (ICON + ICON_GAP).min(bar.w / slots);
        let size = ICON.min(pitch * 0.85);
        let rect = |x| Rect::new(x, mid - size / 2.0, size, size);
        let slot = |i: usize| rect(bar.x + i as f64 * pitch);
        let control = |i: usize| open.then(|| rect(bar.right() - size - i as f64 * pitch));
        let color = control(if note.scratch { 2 } else { 3 });
        let palette_open = open && self.palette_since.is_some();
        // The color row slides over the clock, which is out of its way.
        let clock = control(if note.scratch { 3 } else { 4 }).filter(|_| !palette_open);
        // The camera, the first control, left of the clock; on a hovered
        // sheet, at the bar's end.
        let camera = if open {
            (control(if note.scratch { 4 } else { 5 })).filter(|_| camera && !palette_open)
        } else {
            preview_camera.then(|| rect(bar.right() - size))
        };
        // Leave room for attachments or the due label beside the preview palette.
        let palette_left = if preview_palette && has_details {
            bar.x + bar.w / 3.0
        } else {
            bar.x
        };
        let file_end = if preview_palette {
            palette_left
        } else {
            camera
                .or(clock)
                .or(color)
                .map_or(bar.right(), |r| r.x - (pitch - size))
        };
        let count = note.files.len();
        let swatches = match (color, self.palette_since) {
            (Some(dot), Some(start)) => {
                let p = (start.elapsed().as_secs_f64() / PALETTE_TIME.as_secs_f64()).min(1.0);
                let colors: Vec<_> = bar::colors(note.color).collect();
                let rects = bar::palette(bar.x, dot, colors.len(), 1.0 - (1.0 - p).powi(3));
                colors.into_iter().zip(rects).collect()
            }
            _ if preview_palette => {
                // Up to the bar's end, or to the camera there.
                let anchor =
                    camera.map_or(rect(bar.right()), |c| rect(c.x - (pitch - size).max(4.0)));
                let colors: Vec<_> = bar::colors(note.color).collect();
                let rects = bar::palette(palette_left, anchor, colors.len(), 1.0);
                colors.into_iter().zip(rects).collect()
            }
            _ => Vec::new(),
        };
        let due_row = match (clock, self.due_since) {
            (Some(clock), Some(start)) if !grid => {
                let p = (start.elapsed().as_secs_f64() / PALETTE_TIME.as_secs_f64()).min(1.0);
                let choices = self.due_choices(note.due.is_some());
                let widths: Vec<f64> = (choices.iter())
                    .map(|c| bar::cell_width(due_label(*c)))
                    .collect();
                let cells = bar::row(
                    bar.x,
                    bar.right(),
                    clock,
                    &widths,
                    4.0,
                    1.0 - (1.0 - p).powi(3),
                );
                choices.into_iter().zip(cells).collect()
            }
            _ => Vec::new(),
        };
        let picking = !due_row.is_empty();
        // On the shelf, the camera is at the caption line's end too.
        let shelf_camera = (grid && self.row_available.screenshot)
            .then(|| self.shelf_layout(key))
            .flatten()
            .map(|shelf| shelf_camera(shelf.caption));
        let shelf = ((grid || count > 0) && !palette_open && !picking)
            .then(|| (if grid { 0 } else { count }, slot(0)));
        let name_x = bar.x + if shelf.is_some() { pitch } else { 0.0 };
        let stash_undo = note.stash_undo.map(|undo| {
            let wanted = (undo.label().chars().count() as f64 * 6.0 + 12.0).min(bar.w);
            if file_end - name_x >= wanted && swatches.is_empty() && !picking {
                Rect::new(name_x, bar.y, wanted, bar.h)
            } else {
                Rect::new(bar.right() - wanted, bar.y - bar.h - 3.0, wanted, bar.h)
            }
        });
        let mut layout = BarLayout {
            shelf,
            // The due row takes the whole bar: the controls step aside.
            pin: control(0).filter(|_| !picking),
            cameras: (camera.filter(|_| !picking).into_iter())
                .chain(shelf_camera)
                .collect(),
            zoom: {
                let slot = zoom_slot(self.margin_rect(face));
                Some((slot, zoom_icon(slot)))
            },
            archive: if note.scratch { None } else { control(1) }.filter(|_| !picking),
            trash: control(if note.scratch { 1 } else { 2 }).filter(|_| !picking),
            color: color.filter(|_| !picking),
            stash_undo,
            swatches,
            clock: clock.filter(|_| !picking),
            due_row,
            hit_pad: (pitch - size) / 2.0,
            name_x,
            name_end: file_end,
            mid,
        };
        // On a tilted sheet, the icons follow the tilt.
        let slot = self.slots.iter().find(|s| s.key == key)?;
        let tilt = slot.shown.as_ref().map_or(0.0, |(p, _)| p.tilt);
        if tilt != 0.0 {
            let (cx, cy) = slot.paper.center();
            let turn = |r: Rect| {
                let (x, y) = rotate(r.center(), (cx, cy), tilt);
                Rect::new(x - r.w / 2.0, y - r.h / 2.0, r.w, r.h)
            };
            if let Some((_, r)) = &mut layout.shelf {
                *r = turn(*r);
            }
            for (_, r) in &mut layout.swatches {
                *r = turn(*r);
            }
            if let Some((slot, icon)) = &mut layout.zoom {
                (*slot, *icon) = (turn(*slot), turn(*icon));
            }
            for r in &mut layout.cameras {
                *r = turn(*r);
            }
            if let Some(r) = &mut layout.stash_undo {
                *r = turn(*r);
            }
            let (x, mid) = rotate((layout.name_x, layout.mid), (cx, cy), tilt);
            layout.name_end += x - layout.name_x;
            (layout.name_x, layout.mid) = (x, mid);
        }
        Some(layout)
    }

    // -- papers --------------------------------------------------------------

    /// A note's margin: its title turned, and the crease. A sheet's
    /// title may take the whole margin above its foot (the zoom button),
    /// so as the sheet comes down from its header the title comes down
    /// with it, and it is cut in the same place revealed, open and zoomed.
    fn margin(&self, card: &Card, role: Role) -> Option<paper::Margin> {
        // Its title is as long zoomed as not, so the sheets match.
        let sheet = self.style.sheet();
        if card.key == drawer::KEY {
            return Some(self.drawer_margin(role, sheet));
        }
        let note = self.notes.get(&card.key)?;
        let m = &self.style.metrics;
        // On an accent color the text is whatever reads on that.
        let text = margin_ink(note);
        let ink = (text & !0xff) | 0xc8;
        Some(paper::Margin {
            width: m.header as i32,
            ink: text,
            crease: true,
            label: Some(paper::Label {
                text: note.content.title.to_uppercase(),
                style: self.style.small(ink),
                spacing: LABEL_SPACING,
                top: LABEL_PAD as i32,
                len: label_len(role, sheet.h, m.header_length, self.foot()),
            }),
        })
    }

    /// The paper a card is drawn with in `role`.
    fn paper(&self, card: &Card, role: Role) -> Paper {
        let m = &self.style.metrics;
        let base = Paper {
            w: (m.marker_width + BEHIND).round() as i32,
            h: self.deck.marker_length().round() as i32,
            color: card.look.color,
            edge: self.style.edge.into(),
            tilt: card.look.tilt,
            sliver: true,
            accent: card.look.accent,
            radius: self.style.marker_radius,
            curl: false,
            margin: None,
            bar: 0,
            shadow: None,
            scale: self.scale,
            content: None,
            light: 0,
        };
        match role {
            Role::Marker => base,
            Role::Header | Role::Lifted => Paper {
                w: (m.header + LIFT + BEHIND).round() as i32,
                h: m.header_length.round() as i32,
                sliver: false,
                radius: TAB_RADIUS,
                margin: self.margin(card, role),
                shadow: match role {
                    Role::Lifted => self.style.lifted,
                    _ => self.style.shadow,
                },
                ..base
            },
            Role::Sheet => self.sheet_paper(card, self.sheet(card)),
        }
    }

    /// The paper of `card`'s sheet, `sheet` large.
    fn sheet_paper(&self, card: &Card, sheet: Size) -> Paper {
        let m = &self.style.metrics;
        let note = self.notes.get(&card.key);
        let open = self.deck.open() == Some(card.key.as_str());
        let footer =
            note.is_some_and(|n| n.pin != Pin::Locked || !n.files.is_empty() || n.due.is_some());
        let drawer = card.key == drawer::KEY;
        let bar = if drawer {
            0.0
        } else if open || footer {
            self.style.file_bar
        } else {
            0.0
        };
        let content = note
            .filter(|_| !open && !self.showing_files(&card.key))
            .map(|n| {
                let clip = sheet.h - PAD_Y - bar.max(PAD_Y);
                let line = text::line_height(self.style.font_size) as f64;
                let x = match self.style.edge {
                    Edge::Right => m.header + PAD_X,
                    Edge::Left => BEHIND + PAD_X,
                };
                paper::Content {
                    doc: Doc {
                        blocks: n.content.blocks.clone(),
                        style: self.style.doc_style(n.text),
                        width: self.style.content_w(sheet.w) as i32,
                        max_height: (clip + 2.0 * line) as i32,
                        scale: self.scale,
                    },
                    x: x as i32,
                    y: PAD_Y as i32,
                    clip: Some(clip as i32),
                }
            });
        Paper {
            w: (sheet.w + BEHIND).round() as i32,
            h: sheet.h.round() as i32,
            tilt: if open { 0.0 } else { card.look.tilt },
            sliver: false,
            radius: SHEET_RADIUS,
            margin: self.margin(card, Role::Sheet),
            bar: bar as i32,
            shadow: self.style.lifted,
            content,
            // The light ends above the foot, as far down a zoomed sheet
            // as a sheet, so their tops and feet are the same paper.
            light: match drawer {
                true => 0,
                false => (m.sheet_height - self.foot()).round().max(1.0) as i32,
            },
            ..self.paper(card, Role::Marker)
        }
    }

    /// How high a note's foot is: the zoom button's slot, and the bar.
    /// The title, the crease and the light end above it.
    fn foot(&self) -> f64 {
        FOOT_SLOT.max(self.style.file_bar)
    }

    // -- the scene ---------------------------------------------------------

    fn place_all(&mut self) {
        self.start_zoom();
        self.attached.clear();
        let surface = self.surface_rect();
        let scale = self.scale as f64;
        let cards: Vec<Card> = self.deck.cards().to_vec();
        self.slots.retain(|s| cards.iter().any(|c| c.key == s.key));
        for card in &cards {
            if !self.slots.iter().any(|s| s.key == card.key) {
                let (g, parent) = (&self.g, self.layer.wl_surface());
                let under = Sub::new(g, parent, &self.no_input, &self.qh);
                let sub = Sub::new(g, parent, &self.no_input, &self.qh);
                let foot = Sub::new(g, parent, &self.no_input, &self.qh);
                self.slots.push(Slot {
                    key: card.key.clone(),
                    sub,
                    foot,
                    under,
                    shown: None,
                    paper: Rect::default(),
                    hit: None,
                });
            }
            let role = self.deck.role(&card.key).max(self.deck.role_now(card));
            let want = self.paper(card, role);
            let ready = match card.crumpling() {
                true => None,
                false => self.papers.borrow_mut().get(&want),
            };
            // Have the next level ready: headers (for the labels to show
            // at once), and the sheet of the note likely to be revealed.
            if role < Role::Header {
                let header = self.paper(card, Role::Header);
                self.papers.borrow_mut().get(&header);
            }
            if role < Role::Sheet && self.deck.hover() == Some(card.key.as_str()) {
                let sheet = self.paper(card, Role::Sheet);
                self.papers.borrow_mut().get(&sheet);
            }
            // And the open note's zoomed paper, for the zoom button.
            if self.deck.open() == Some(card.key.as_str())
                && card.key != drawer::KEY
                && self.deck.zooming().is_none()
            {
                let zoomed = self.sheet_paper(card, self.zoom_sheet());
                self.papers.borrow_mut().get(&zoomed);
            }
            let reach = self.reach();
            let width = self.width as f64;
            let edge = self.style.edge;
            let Some(i) = self.slots.iter().position(|s| s.key == card.key) else {
                continue;
            };
            // A crumpling note keeps the paper it had.
            let crumpling = card.crumpling() && self.slots[i].shown.is_some();
            if let Some(sheet) = ready {
                self.slots[i].shown = Some((want, sheet));
            }
            let Some((p, _)) = &self.slots[i].shown else {
                self.slots[i].sub.clear();
                self.slots[i].foot.clear();
                self.slots[i].under.clear();
                self.slots[i].hit = None;
                continue;
            };
            let (pw, ph) = (p.w as f64, p.h as f64);
            // A paper folding into the next smaller one (a sheet into its
            // header, a header into its marker) fades into it, drawn under
            // it, over the last of the way, and one coming out of it fades
            // in over it, so the paper doesn't change at once as the card
            // passes the smaller one's size. Neither is cut to the card's
            // length: each slides whole from and to the card's top.
            // The papers go Sheet, Lifted, Header, Marker, each fading into
            // the next as `role_now` crosses into it: the papers given up
            // there are the ones faded into. (A lifted header differs from
            // a header only by its shadow.)
            let m = &self.style.metrics;
            let lifted = self.style.lifted != self.style.shadow && p.shadow == self.style.lifted;
            let shown_role = match () {
                _ if p.sliver => Role::Marker,
                _ if p.radius == SHEET_RADIUS => Role::Sheet,
                _ if lifted => Role::Lifted,
                _ => Role::Header,
            };
            let (lower, from, to) = match shown_role {
                Role::Sheet => (Role::Lifted, m.header + LIFT + 0.5, m.sheet_width),
                Role::Lifted => (Role::Header, m.header + 0.5, m.header + LIFT),
                _ => (Role::Marker, m.marker_width + 0.5, m.header),
            };
            let fading = shown_role != Role::Marker && !crumpling && to > from;
            // A zoomed sheet's paper (larger than a sheet) is shown as two
            // pieces: its top, as long as the card less the foot, and its
            // foot below that, so it grows and shrinks with the card.
            let pieces = !crumpling && shown_role == Role::Sheet && ph > m.sheet_height.round();
            let len = match pieces {
                true => card.len.value.clamp(m.sheet_height, ph),
                false => ph,
            };
            let fade = match fading {
                true => ((card.out.value - from) / ((to - from) * PAPER_FADE)).clamp(0.0, 1.0),
                false => 1.0,
            };
            // Asked for all along, so it is ready to fade into.
            let lower_paper = self.paper(card, lower);
            let under = match fading {
                true => (self.papers.borrow_mut().get(&lower_paper)).filter(|_| fade < 1.0),
                false => None,
            };
            let fade = if under.is_some() { fade } else { 1.0 };
            let under = under.and_then(|s| {
                let out = card.out.value.min(self.deck.size(lower).0);
                let uo = lerp(-reach, out, card.presence.value);
                let (uw, uh) = (lower_paper.w as f64, lower_paper.h as f64);
                let top = Self::top(card);
                let at = match edge {
                    Edge::Right => Rect::new(width - uo, top, uw, uh),
                    Edge::Left => Rect::new(uo - uw, top, uw, uh),
                };
                let r = s.shape.rect;
                let image = Rect::new(at.x + r.x as f64, at.y + r.y as f64, r.w as f64, r.h as f64);
                let size = (r.w as f64 * scale, r.h as f64 * scale);
                Some((s, clip(image, size, None, surface)?))
            });
            // Crumpling, it stays out and shrinks toward the edge instead.
            let o = match crumpling {
                true => card.out.value,
                false => lerp(-reach, card.out.value, card.presence.value),
            };
            let top = Self::top(card);
            let paper = match edge {
                Edge::Right => Rect::new(width - o, top, pw, len),
                Edge::Left => Rect::new(o - pw, top, pw, len),
            };
            let hit = self.hit_rect(card, top, len).filter(|_| card.present());
            let foot = self.foot();
            let slot = &mut self.slots[i];
            slot.paper = paper;
            slot.hit = hit;
            let Some((_, sheet)) = &slot.shown else {
                continue;
            };
            let r = sheet.shape.rect;
            let mut image = Rect::new(
                paper.x + r.x as f64,
                paper.y + r.y as f64,
                r.w as f64,
                r.h as f64,
            );
            let p = card.presence.value.clamp(0.0, 1.0);
            let alpha = match crumpling {
                true => {
                    let edge_x = match edge {
                        Edge::Right => width,
                        Edge::Left => 0.0,
                    };
                    image = image.scaled(lerp(CRUMPLED, 1.0, p), edge_x, card.y.value);
                    p * p
                }
                false => fade,
            };
            let size = (r.w as f64 * scale, r.h as f64 * scale);
            let placed = clip(image, size, None, surface);
            match placed {
                Some((rect, src)) if card.presence.value > 0.0 && alpha > 0.0 => {
                    if pieces {
                        let cut = paper.y + len - foot;
                        let [top, foot] = zoom_pieces(image, size, cut, ph - len);
                        let buffer = &sheet.shape.buffer;
                        show_part(&mut slot.sub, buffer, top, size, surface, alpha);
                        show_part(&mut slot.foot, buffer, foot, size, surface, alpha);
                    } else {
                        slot.sub.show(&sheet.shape.buffer);
                        slot.sub.crop(src);
                        slot.sub.place(IRect::round(rect));
                        slot.sub.set_alpha(alpha);
                        slot.sub.commit();
                        slot.foot.clear();
                    }
                }
                _ => {
                    slot.sub.clear();
                    slot.foot.clear();
                }
            }
            match under {
                Some((s, (rect, src))) if card.presence.value > 0.0 => {
                    slot.under.show(&s.shape.buffer);
                    slot.under.crop(src);
                    slot.under.place(IRect::round(rect));
                    slot.under.commit();
                }
                _ => slot.under.clear(),
            }
        }

        self.place_plus();
        self.place_row();
        self.place_backdrops();
        if self.press.is_none()
            && let Some((x, y)) = self.pointer
        {
            // Geometry can move under a stationary pointer, including
            // away from an armed trash button.
            let on = self.on_at(x, y);
            if self.leave_file_views(&on) {
                self.kick();
            }
            self.update_bar_hover(x, y);
            ZoomButton::follow(&mut self.zoom_button, zoom_key(&on), Instant::now());
            if self.drawer.is_some() {
                self.update_drawer_hover(x, y);
            }
        }
        self.place_open();
        let revealed = self.deck.revealed().map(String::from);
        let plan = revealed.as_deref().and_then(|k| self.bar_plan(k, false));
        self.show_bar(false, plan);
        self.restack();

        // Input: what shows of the notes, the button and the bands.
        let mut input: Vec<IRect> = (self.slots.iter())
            .filter_map(|s| s.hit)
            .chain(self.plus_rect)
            .chain(self.row_hold)
            .chain(
                self.band_rects()
                    .into_iter()
                    .filter_map(|r| intersect(r, surface)),
            )
            .map(IRect::round)
            .collect();
        input.dedup();
        if self.input.as_ref() != Some(&input) {
            self.set_input(&input);
            self.input = Some(input);
        }
    }

    /// The groups' backdrops: a rounded rect, cut in three so the middle
    /// stretches, `BACKDROP_PAD` larger than the markers along the edge
    /// and out of it, and reaching behind it like them.
    fn place_backdrops(&mut self) {
        let m = self.style.metrics;
        let color = self.style.backdrop;
        let r = (self.style.marker_radius + BACKDROP_PAD).round().max(1.0) as i32;
        let out = m.marker_width + BACKDROP_PAD;
        let w = (out + BEHIND).round() as i32;
        let key = (self.scale, color, w, r);
        let visible = color & 0xff != 0;
        if visible && self.backdrop_shown.as_ref().is_none_or(|(k, _)| *k != key) {
            let image = paper::rounded(w, 2 * r + 1, r as f64, color, self.scale);
            match shm_buffer(&self.g, &image, &self.qh) {
                Ok(buffer) => {
                    let old = self.backdrop_shown.replace((key, buffer));
                    self.stale.extend(old.map(|(_, b)| b));
                }
                Err(e) => warn!("backdrop buffer: {e}"),
            }
        }
        let surface = self.surface_rect();
        let s = self.scale as f64;
        let (wf, rf) = (w as f64, r as f64);
        let x = match self.style.edge {
            Edge::Right => self.width as f64 - out,
            Edge::Left => out - wf,
        };
        let backdrops = *self.deck.backdrops();
        for (subs, b) in self.backdrops.iter_mut().zip(backdrops) {
            let alpha = b.alpha.value.clamp(0.0, 1.0);
            let shown = self
                .backdrop_shown
                .as_ref()
                .filter(|_| visible && alpha > 0.0);
            let Some((_, buffer)) = shown else {
                for sub in subs.iter_mut() {
                    sub.clear();
                }
                continue;
            };
            let (top, bottom) = (b.top.value - BACKDROP_PAD, b.bottom.value + BACKDROP_PAD);
            let len = (bottom - top).max(0.0);
            let cap = rf.min(len / 2.0);
            let (bw, rp) = (wf * s, rf * s);
            let parts = [
                (Rect::new(x, top, wf, cap), [0.0, 0.0, bw, rp]),
                (
                    Rect::new(x, top + cap, wf, len - 2.0 * cap),
                    [0.0, rp, bw, s],
                ),
                (Rect::new(x, bottom - cap, wf, cap), [0.0, rp + s, bw, rp]),
            ];
            for (sub, (rect, src)) in subs.iter_mut().zip(parts) {
                match clip(rect, (bw, rp * 2.0 + s), Some(src), surface) {
                    Some((rect, src)) => {
                        sub.show(buffer);
                        sub.crop(src);
                        sub.place(IRect::round(rect));
                        sub.set_alpha(alpha);
                        sub.commit();
                    }
                    None => sub.clear(),
                }
            }
            self.attached.push(buffer.clone());
        }
    }

    /// The `+` button: out from header level on, in the screen's bottom
    /// corner, centered on the headers' width.
    fn place_plus(&mut self) {
        let m = self.style.metrics;
        if self
            .plus_shown
            .as_ref()
            .is_none_or(|(s, _, _)| *s != self.scale)
        {
            let r = paper::button(
                m.plus as i32,
                self.style.plus_color,
                self.style.plus_glyph,
                self.style.shadow,
                self.scale,
            );
            match shm_buffer(&self.g, &r.image, &self.qh) {
                Ok(buffer) => {
                    let old = self.plus_shown.replace((self.scale, buffer, r));
                    self.stale.extend(old.map(|(_, b, _)| b));
                }
                Err(e) => warn!("button buffer: {e}"),
            }
        }
        let p = self.deck.plus.value;
        let dist = lerp(-m.plus, m.header / 2.0, p);
        let cx = match self.style.edge {
            Edge::Right => self.width as f64 - dist,
            Edge::Left => dist,
        };
        let cy = self.deck.plus_center();
        let rect = Rect::new(cx - m.plus / 2.0, cy - m.plus / 2.0, m.plus, m.plus);
        self.plus_rect = (p > 0.5).then_some(rect);
        let surface = self.surface_rect();
        let Some((_, buffer, r)) = &self.plus_shown else {
            return;
        };
        let sr = r.rect;
        let image = Rect::new(
            rect.x + sr.x as f64,
            rect.y + sr.y as f64,
            sr.w as f64,
            sr.h as f64,
        );
        let s = self.scale as f64;
        match clip(image, (sr.w as f64 * s, sr.h as f64 * s), None, surface) {
            Some((rect, src)) if p > 0.0 => {
                self.plus.show(buffer);
                self.plus.crop(src);
                self.plus.place(IRect::round(rect));
                self.plus.set_alpha(p.clamp(0.0, 1.0));
                self.plus.commit();
            }
            _ => self.plus.clear(),
        }
    }

    pub fn set_row_available(&mut self, available: Available) {
        if self.row_available != available {
            self.row_available = available;
            self.kick();
        }
    }

    fn row_moving(&self) -> bool {
        self.row_slots.iter().any(|slot| !slot.out.settled())
    }

    fn row_at(&self, x: f64, y: f64) -> Option<Button> {
        if self.plus_rect.is_some_and(|plus| plus.contains(x, y)) {
            return None;
        }
        self.row_hits
            .iter()
            .rev()
            .find_map(|&(button, rect)| rect.contains(x, y).then_some(button))
    }

    fn set_row_mode(&mut self, mode: Mode) {
        if self.row_mode != mode {
            self.row_mode = mode;
            if mode != Mode::Closed {
                self.row_last = mode;
            }
            self.kick();
        }
    }

    pub fn update_row_hover(&mut self, core: &Core<WlNote>) {
        let over_plus = self
            .pointer
            .is_some_and(|(x, y)| self.on_at(x, y) == On::Plus);
        let in_row = self
            .pointer
            .is_some_and(|(x, y)| self.row_hold.is_some_and(|r| r.contains(x, y)));
        let timer = if self.retiring {
            None
        } else if (over_plus || in_row) && self.row_drag {
            self.set_row_mode(Mode::Drag);
            None
        } else if self.row_mode == Mode::Drag && !self.row_drag && (over_plus || in_row) {
            self.set_row_mode(Mode::Rest);
            None
        } else if self.row_mode != Mode::Closed {
            (!(over_plus || in_row)).then_some((Timer::RowHide, self.style.hide_delay))
        } else {
            (over_plus && !self.row_drag && self.press.is_none())
                .then_some((Timer::RowRest, self.style.reveal_delay))
        };
        if self.row_timer.map(|(kind, _)| kind) != timer.map(|(kind, _)| kind) {
            self.cancel_row_timer(core);
            if let Some((kind, delay)) = timer {
                let surface = self.surface().clone();
                if delay.is_zero() {
                    self.timer_due(kind);
                } else {
                    match core.timer(delay, move |app: &mut WlNote, core| {
                        app.column_timer(core, &surface, kind);
                    }) {
                        Ok(token) => self.row_timer = Some((kind, token)),
                        Err(e) => warn!("row timer: {e}"),
                    }
                }
            }
        }
        let label = if self.row_drag || self.retiring {
            None
        } else {
            self.pointer.and_then(|(x, y)| self.row_at(x, y))
        };
        if label != self.row_label_for {
            self.row_label_for = label;
            self.kick();
        }
    }

    pub fn cancel_row_timer(&mut self, core: &Core<WlNote>) {
        if let Some((_, token)) = self.row_timer.take() {
            core.loop_handle.remove(token);
        }
    }

    fn place_row(&mut self) {
        self.row_hits.clear();
        self.row_hold = None;
        let m = self.style.metrics;
        let width = self.width as f64;
        let edge = self.style.edge;
        let cx = if edge == Edge::Left {
            m.header / 2.0
        } else {
            width - m.header / 2.0
        };
        let plus = Rect::new(
            cx - m.plus / 2.0,
            self.deck.plus_center() - m.plus / 2.0,
            m.plus,
            m.plus,
        );
        let available = self.row_available;
        let buttons = row::buttons(&self.style.row_buttons, available, self.row_mode);
        let previous = row::buttons(&self.style.row_buttons, available, self.row_last);
        let layout = |buttons: &[Button]| {
            row::places(buttons, plus, edge, width, m.sheet_width).collect::<Vec<_>>()
        };
        let targets = layout(&buttons);
        let previous = layout(&previous);
        let surface = self.surface_rect();
        let scale = self.scale as f64;
        let alpha = self.deck.plus.value.clamp(0.0, 1.0);
        let mut label = None;
        if alpha > 0.0 && !targets.is_empty() && self.row_disc.is_none() && !self.retiring {
            let size = m.plus as i32;
            let image = paper::rounded(size, size, m.plus / 2.0, self.style.plus_color, self.scale);
            if let Ok(buffer) =
                shm_buffer(&self.g, &image, &self.qh).inspect_err(|e| warn!("row button: {e}"))
            {
                self.row_disc = Some(Sized {
                    buffer,
                    w: m.plus,
                    h: m.plus,
                });
            }
        }
        for (i, button) in Button::ALL.into_iter().enumerate() {
            let target = targets.iter().find(|(b, _)| *b == button).map(|(_, r)| *r);
            let active = target.is_some() && !self.retiring;
            let immediate = active && (button == Button::Undo || self.row_mode == Mode::Drag);
            let out = &mut self.row_slots[i].out;
            let goal = if active { 1.0 } else { 0.0 };
            if immediate || alpha == 0.0 || self.retiring {
                out.snap(goal);
            } else {
                out.retarget(goal);
            }
            let p = out.value.clamp(0.0, 1.0);
            let rect =
                target.or_else(|| previous.iter().find(|(b, _)| *b == button).map(|(_, r)| *r));
            let shown = rect.filter(|_| alpha * p > 0.0 && !self.retiring);
            let mut disc = None;
            let mut glyph = None;
            let mut badge = None;
            if let Some(rect) = shown {
                let start = self.plus_rect.map_or(plus.x, |r| r.x);
                let area = Rect::new(lerp(start, rect.x, p), rect.y, rect.w, rect.h);
                if let Some(image) = &self.row_disc {
                    disc = place_image(
                        &mut self.row_slots[i].disc,
                        image,
                        area,
                        surface,
                        scale,
                        alpha * p,
                    );
                }
                let count = row::count(button, available).and_then(|text| {
                    self.line(LineKey {
                        text,
                        color: self.style.plus_glyph,
                        width: m.plus as i32,
                        strike: false,
                        tooltip: false,
                        badge: false,
                    })
                });
                let size = if count.is_some() {
                    ROW_COUNT_ICON
                } else {
                    ROW_ICON
                } as f64;
                let mut key = self.named(&[button.icon()]);
                key.size = (size * scale) as u32;
                let count_width = count.as_ref().map_or(0.0, |image| image.w);
                if let Some(buffer) = self.icon_buffer(&key, Some(self.style.plus_glyph)) {
                    let image = Sized {
                        buffer,
                        w: size,
                        h: size,
                    };
                    let x = area.x + (area.w - size - count_width) / 2.0;
                    let y = area.y + (area.h - size) / 2.0;
                    glyph = place_image(
                        &mut self.row_slots[i].glyph,
                        &image,
                        Rect::new(x, y, image.w, image.h),
                        surface,
                        scale,
                        alpha * p,
                    );
                    if let Some(count) = count {
                        let rect = Rect::new(
                            x + size,
                            area.y + (area.h - count.h) / 2.0,
                            count.w,
                            count.h,
                        );
                        badge = place_image(
                            &mut self.row_slots[i].count,
                            &count,
                            rect,
                            surface,
                            scale,
                            alpha * p,
                        );
                    }
                }
                if active && alpha > 0.5 && p > 0.5 && disc.is_some() && glyph.is_some() {
                    self.row_hits.push((button, area));
                    if self.row_label_for == Some(button) {
                        label = Some((button, area));
                    }
                }
            }
            if disc.is_none() {
                self.row_slots[i].disc.clear();
            }
            if glyph.is_none() {
                self.row_slots[i].glyph.clear();
            }
            if badge.is_none() {
                self.row_slots[i].count.clear();
            }
            self.attached
                .extend(disc.into_iter().chain(glyph).chain(badge));
        }
        if let (Some(plus), Some((_, end))) = (self.plus_rect, targets.last()) {
            let x = plus.x.min(end.x);
            let right = plus.right().max(end.right());
            self.row_hold = intersect(Rect::new(x, plus.y, right - x, plus.h), surface);
        }
        let label = if !self.row_drag
            && !self.retiring
            && self.press.is_none()
            && self
                .pointer
                .is_some_and(|(x, y)| self.on_at(x, y) == On::Plus)
        {
            self.plus_rect.map(|rect| ("New note".into(), rect))
        } else {
            label.map(|(button, rect)| (row::label(button, available), rect))
        };
        let placed = label.and_then(|(text, rect)| {
            let (image, area) = self.tooltip(text, false, rect)?;
            place_image(&mut self.row_label, &image, area, surface, scale, alpha)
        });
        if placed.is_none() {
            self.row_label.clear();
        }
        self.attached.extend(placed);
    }

    fn tooltip(&mut self, text: String, strike: bool, anchor: Rect) -> Option<(Sized, Rect)> {
        let surface = self.surface_rect();
        let image = self.line(LineKey {
            text,
            color: 0xffffffff,
            width: surface.w.min(320.0) as i32,
            strike,
            tooltip: true,
            badge: false,
        })?;
        let x = (anchor.x + (anchor.w - image.w) / 2.0)
            .clamp(surface.x, (surface.right() - image.w).max(surface.x));
        let y = (anchor.y - image.h - 4.0).max(surface.y);
        let area = Rect::new(x, y, image.w, image.h);
        Some((image, area))
    }

    /// How much the open note's parts on top of its paper show: once its
    /// straight sheet is shown (zoomed or not), as it comes out.
    fn open_alpha(&self, key: &str) -> f64 {
        let Some(card) = self.deck.cards().iter().find(|c| c.key == key) else {
            return 0.0;
        };
        let straight = (self.slots.iter().find(|s| s.key == key))
            .and_then(|s| s.shown.as_ref())
            .is_some_and(|(p, _)| {
                *p == self.paper(card, Role::Sheet)
                    || *p == self.sheet_paper(card, self.style.sheet())
                    || *p == self.sheet_paper(card, self.zoom_sheet())
            });
        if !straight {
            return 0.0;
        }
        let t = self.out_t(card);
        t * t * card.presence.value.clamp(0.0, 1.0)
    }

    /// How far `card` is out from its header to its sheet, 0 to 1 (a
    /// zoomed one is all the way out).
    fn out_t(&self, card: &Card) -> f64 {
        let m = &self.style.metrics;
        ((card.out.value - m.header) / (m.sheet_width - m.header)).clamp(0.0, 1.0)
    }

    /// The open note's text, notice and bar.
    fn place_open(&mut self) {
        let surface = self.surface_rect();
        let s = self.scale as f64;
        let key = self.deck.open().map(String::from);
        let alpha = key.as_deref().map_or(0.0, |k| self.open_alpha(k));
        let face = key
            .as_deref()
            .and_then(|k| self.face(k))
            .filter(|_| alpha > 0.0);
        self.text_shown = None;
        if key.as_deref() == Some(drawer::KEY) {
            self.clear_completion_view();
            self.place_images(None, surface, 0.0);
            return self.place_drawer(face, alpha, surface);
        }
        let mut pictures = None;
        if let Some(f) = face {
            self.place_notice(f, surface, alpha);
            if key.as_deref().is_some_and(|k| !self.showing_files(k)) {
                self.draw_body();
                if let Some(b) = &self.body_shown {
                    let area = self.editor_rect(f);
                    self.text_shown =
                        place_image(&mut self.text, &b.image, area, surface, s, alpha);
                    pictures = self.text_shown.is_some().then_some(area);
                }
            }
        } else {
            self.notice.clear();
        }
        if self.text_shown.is_none() {
            self.text.clear();
        }
        self.place_images(pictures, surface, alpha);
        // The bar.
        let plan = (key.as_deref().filter(|_| face.is_some())).and_then(|k| self.bar_plan(k, true));
        let plan = plan.map(|p| BarPlan { alpha, ..p });
        self.show_bar(true, plan);
        self.place_completion(pictures, surface, alpha);
    }

    fn clear_completion_view(&mut self) {
        self.completion.hits.clear();
        for sub in &mut self.completion.subs {
            sub.clear();
        }
    }

    fn completion_rect(&self, area: Rect, surface: Rect) -> Option<(Rect, usize)> {
        let d = self.draft.as_ref()?;
        let t = d.editor.completion()?;
        let bounds = intersect(area, surface)?;
        let pos = |at| self.layout.caret(d.editor.line_col(at));
        let caret = pos(d.editor.caret())?;
        let trigger = pos(t.start)?;
        let y = area.y + caret.y - self.scroll;
        if y >= bounds.bottom() || y + caret.h <= bounds.y {
            return None;
        }
        let below = y + caret.h + 2.0;
        let above = y - 2.0;
        let wanted = self.completion.rows.len().min(COMPLETION_ROWS);
        let after = (bounds.bottom() - below).max(0.0);
        let before = (above - bounds.y).max(0.0);
        let flip = after < wanted as f64 * COMPLETION_ROW && before > after;
        let room = if flip { before } else { after };
        let count = wanted.min((room / COMPLETION_ROW).floor() as usize);
        let w = bounds.w.min(246.0).floor();
        if count == 0 || w < 48.0 {
            return None;
        }
        let h = count as f64 * COMPLETION_ROW;
        let x = (area.x + trigger.x).clamp(bounds.x, bounds.right() - w);
        Some((
            Rect::new(x, if flip { above - h } else { below }, w, h),
            count,
        ))
    }

    fn place_completion(&mut self, area: Option<Rect>, surface: Rect, alpha: f64) {
        let popup = area.and_then(|a| {
            let (rect, count) = self.completion_rect(a, surface)?;
            let note = self.notes.get(&self.draft.as_ref()?.key)?;
            Some((rect, count, note.paper))
        });
        let Some((rect, count, paper_color)) = popup else {
            self.clear_completion_view();
            return;
        };
        let color = dim(paper_color, 0.88);
        let ink = Config::ink_on(color);
        let badge = (rect.w as i32, rect.h as i32, color, self.scale);
        if self
            .completion
            .background
            .as_ref()
            .is_none_or(|(k, _)| *k != badge)
        {
            let image = paper::rounded(badge.0, badge.1, 4.0, color, self.scale);
            let Ok(buffer) = shm_buffer(&self.g, &image, &self.qh) else {
                self.clear_completion_view();
                return;
            };
            let bg = Sized {
                buffer,
                w: rect.w,
                h: rect.h,
            };
            self.stale.extend(
                self.completion
                    .background
                    .replace((badge, bg))
                    .map(|(_, s)| s.buffer),
            );
        }
        let (_, background) = self.completion.background.as_ref().unwrap();
        let mut parts = vec![(background.buffer.clone(), rect)];
        let list = &mut self.completion;
        let selected = list.selected;
        list.top = list
            .top
            .min(selected)
            .max((selected + 1).saturating_sub(count))
            .min(list.rows.len() - count);
        let top = list.top;
        let visible = list.rows[top..top + count].to_vec();
        let mut hits = Vec::with_capacity(count);
        for (i, entry) in visible.into_iter().enumerate() {
            let row = Rect::new(
                rect.x,
                rect.y + i as f64 * COMPLETION_ROW,
                rect.w,
                COMPLETION_ROW,
            );
            hits.push((top + i, row));
            if top + i == selected
                && let Some(highlight) = self.highlight(row.w - 4.0, row.h - 2.0)
            {
                parts.push((
                    highlight.buffer,
                    Rect::new(row.x + 2.0, row.y + 1.0, highlight.w, highlight.h),
                ));
            }
            let icon = Rect::new(row.x + 6.0, row.y + (row.h - ICON) / 2.0, ICON, ICON);
            let (title, buffer) = match entry {
                CompletionRow::File(i) => {
                    let key = &self.draft.as_ref().unwrap().key;
                    let path = self.notes[key].files[i].path.clone();
                    (bar::name(&path), self.file_buffer(&path, None))
                }
                CompletionRow::Note(i) => {
                    let n = &self.completion.notes[i];
                    (n.title.clone(), self.dot(n.color, ink, false))
                }
            };
            if let Some(buffer) = buffer {
                parts.push((buffer, icon));
            }
            let x = icon.right() + 6.0;
            if let Some(line) = self.line(LineKey {
                text: title.replace(char::is_control, " "),
                width: (row.right() - x - 6.0) as i32,
                color: ink,
                strike: false,
                tooltip: false,
                badge: false,
            }) {
                parts.push((
                    line.buffer,
                    Rect::new(x, row.y + (row.h - line.h) / 2.0, line.w, line.h),
                ));
            }
        }
        let list = &mut self.completion;
        list.hits = hits;
        while list.subs.len() < parts.len() {
            list.subs.push(Sub::new(
                &self.g,
                self.layer.wl_surface(),
                &self.no_input,
                &self.qh,
            ));
        }
        for (i, sub) in list.subs.iter_mut().enumerate() {
            if let Some((buffer, rect)) = parts.get(i) {
                sub.present(Some(buffer), *rect, alpha);
                self.attached.push(buffer.clone());
            } else {
                sub.clear();
            }
        }
    }

    /// The pictures in the open note's text, in its `area` (None: none
    /// show), cropped to it.
    fn place_images(&mut self, area: Option<Rect>, surface: Rect, alpha: f64) {
        let mut used = 0;
        let pad = PRINT_SHADOW.pad() as f64;
        // Their shadows may reach past the text's sides, not its ends.
        let bounds =
            area.and_then(|a| intersect(Rect::new(a.x - pad, a.y, a.w + 2.0 * pad, a.h), surface));
        if let (Some(area), Some(bounds)) = (area, bounds) {
            let now = Instant::now();
            let ink = (self.deck.open())
                .and_then(|k| self.notes.get(k))
                .map_or(0x000000ff, |n| n.text);
            for i in 0..self.body_images.len() {
                let (place, missing) = (self.body_images[i].place, self.body_images[i].missing);
                let r = Rect::new(
                    area.x + place.x,
                    area.y + place.y - self.scroll,
                    place.w,
                    place.h,
                );
                if intersect(r, bounds).is_none() {
                    continue;
                }
                // What shows of it: (buffer, where, alpha).
                let mut parts: Vec<(WlBuffer, Rect, f64)> = Vec::new();
                let key = self.image_key(&self.body_images[i]);
                let preview = match missing {
                    true => Some(None),
                    false => self.image_preview(&key),
                };
                match preview {
                    Some(Some(img)) => {
                        let t = (self.image_arrived.get(&key))
                            .map_or(1.0, |since| {
                                now.saturating_duration_since(*since).as_secs_f64()
                                    / IMAGE_FADE.as_secs_f64()
                            })
                            .clamp(0.0, 1.0);
                        let (cx, cy) = r.center();
                        let at = Rect::new(cx - img.w / 2.0, cy - img.h / 2.0, img.w, img.h);
                        parts.push((img.buffer, at, t));
                    }
                    // It can't be shown: the broken-image icon, and its
                    // name struck through.
                    Some(None) => {
                        let icon = self.named(&MISSING_ICONS);
                        let x = r.x + (r.h - ICON) / 2.0;
                        let y = r.y + (r.h - ICON) / 2.0;
                        if let Some(b) = self.icon_buffer(&icon, Some(ink)) {
                            parts.push((b, Rect::new(x, y, ICON, ICON), 0.5));
                        }
                        let path = &self.body_images[i].path;
                        let name = (path.file_name().unwrap_or(path.as_os_str()))
                            .to_string_lossy()
                            .into_owned();
                        let line = self.line(LineKey {
                            text: name,
                            color: ink,
                            width: (r.right() - x - ICON - 12.0).max(10.0) as i32,
                            strike: true,
                            tooltip: false,
                            badge: false,
                        });
                        if let Some(l) = line {
                            let at = Rect::new(x + ICON + 6.0, r.y + (r.h - l.h) / 2.0, l.w, l.h);
                            parts.push((l.buffer, at, 0.6));
                        }
                    }
                    // On its way: its box is empty until then.
                    None => {}
                }
                let s = self.scale as f64;
                for (buffer, at, a) in parts {
                    if used == self.image_subs.len() {
                        let sub =
                            Sub::new(&self.g, self.layer.wl_surface(), &self.no_input, &self.qh);
                        self.image_subs.push(sub);
                    }
                    let size = (at.w * s, at.h * s);
                    let src = [0.0, 0.0, size.0, size.1];
                    let sub = &mut self.image_subs[used];
                    if show_part(sub, &buffer, (at, src), size, bounds, alpha * a) {
                        self.attached.push(buffer);
                        used += 1;
                    }
                }
            }
        }
        for sub in &mut self.image_subs[used..] {
            sub.clear();
        }
    }

    /// What `key`'s bar shows: buffers and where (`open`: its open
    /// sheet's, else its revealed sheet's).
    fn bar_plan(&mut self, key: &str, open: bool) -> Option<BarPlan> {
        let layout = self.bar_layout(key)?;
        let alpha = match open {
            true => 1.0,
            false => {
                let card = self.deck.cards().iter().find(|c| c.key == key)?;
                let shown = (self.slots.iter().find(|s| s.key == key))
                    .and_then(|s| s.shown.as_ref())
                    .is_some_and(|(p, _)| *p == self.paper(card, Role::Sheet));
                let t = self.out_t(card);
                if shown { t * t } else { 0.0 }
            }
        };
        let note = self.notes.get(key)?;
        let (ink, files, pin) = (note.text, note.files.clone(), note.pin.clone());
        let margin_ink = margin_ink(note);
        let (current, paper) = (note.color, note.paper);
        let due = note.due.clone();
        let stash_undo = note.stash_undo;
        let grid = self.showing_files(key);
        let armed = open && self.trash.armed(Instant::now());
        let hover = (self.bar_hover.as_ref())
            .filter(|(k, _)| k == key)
            .map(|(_, h)| *h);
        let mut plan = BarPlan {
            alpha,
            ..BarPlan::default()
        };
        if alpha <= 0.0 {
            return Some(plan);
        }
        if grid {
            self.shelf_plan(key, &mut plan);
        }
        if let Some((count, rect)) = layout.shelf {
            let lit = hover == Some(BarHit::Shelf);
            let icon = self.named(&[if grid {
                "builtin:back"
            } else {
                "builtin:shelf"
            }]);
            let a = if lit { 1.0 } else { 0.8 };
            plan.icons
                .push((self.icon_buffer(&icon, Some(ink)), rect, a));
            // How many files there are, on the button's corner.
            if !grid
                && let Some(text) = bar::count(count)
                && let Some(l) = self.line(LineKey {
                    text,
                    color: ink,
                    width: 24,
                    strike: false,
                    tooltip: false,
                    badge: true,
                })
            {
                let r = Rect::new(rect.right() - l.w / 2.0, rect.y - l.h / 2.0 + 1.0, l.w, l.h);
                plan.badge = Some((l.buffer, r));
            }
        }
        for &(color, rect) in &layout.swatches {
            let fill = match color {
                Color::Preset(name) => PRESETS
                    .iter()
                    .position(|p| *p == name)
                    .map_or(paper, |i| self.style.palette[i]),
                Color::Rgb(_) => paper,
            };
            plan.icons
                .push((self.dot(fill, ink, current == color), rect, 1.0));
        }
        if let Some(rect) = layout.color {
            let a = if pin == Pin::Locked { 0.4 } else { 1.0 };
            plan.icons.push((self.dot(paper, ink, false), rect, a));
        }
        if let Some(rect) = layout.clock {
            let (tint, a) = match (&due, pin == Pin::Locked) {
                (_, true) => (ink, 0.4),
                (Some(d), _) if d.overdue => (self.style.overdue, 1.0),
                (Some(_), _) => (ink, 1.0),
                (None, _) if hover == Some(BarHit::Clock) => (ink, 1.0),
                (None, _) => (ink, 0.75),
            };
            let icon = self.clock_icon();
            plan.icons
                .push((self.icon_buffer(&icon, Some(tint)), rect, a));
        }
        for &(choice, rect) in &layout.due_row {
            let lit = hover == Some(BarHit::Due(choice));
            let key = LineKey {
                text: due_label(choice).into(),
                color: ink,
                width: rect.w.ceil() as i32 + 8,
                strike: false,
                tooltip: false,
                badge: false,
            };
            if let Some(l) = self.line(key) {
                let r = Rect::new(
                    rect.x + (rect.w - l.w) / 2.0,
                    rect.y + (rect.h - l.h) / 2.0,
                    l.w,
                    l.h,
                );
                plan.labels.push((l.buffer, r, if lit { 1.0 } else { 0.7 }));
            }
        }
        if let Some(rect) = layout.trash {
            let tint = if armed { TRASH_RED } else { ink };
            let a = if hover == Some(BarHit::Trash) {
                1.0
            } else {
                0.75
            };
            plan.icons
                .push((self.icon_buffer(&self.trash_icon(), Some(tint)), rect, a));
        }
        if let Some(rect) = layout.pin {
            let lit = hover == Some(BarHit::Pin);
            let (icon, tint, a) = match &pin {
                Pin::Pinned { .. } => (self.pin_icon(lit), None, 1.0),
                Pin::Unpinned(_) if lit => (self.pin_icon(false), None, 1.0),
                Pin::Unpinned(_) => (self.pin_icon(false), Some(ink), 0.75),
                Pin::Keep => (self.pin_icon(false), (!lit).then_some(ink), 1.0),
                Pin::None | Pin::Locked => (self.pin_icon(false), Some(ink), 0.3),
            };
            plan.pin = Some((self.icon_buffer(&icon, tint), rect, a));
        }
        if let Some(rect) = layout.archive {
            let lit = hover == Some(BarHit::Archive);
            let (tint, a) = if lit { (None, 1.0) } else { (Some(ink), 0.75) };
            let icon = self.archive_icon();
            plan.archive = Some((self.icon_buffer(&icon, tint), rect, a));
        }
        // The zoom button, in the margin's ink, while the pointer is on
        // the sheet.
        let button = self.zoom_button.as_ref().filter(|g| g.key == key);
        let button_alpha = button.map_or(0.0, |g| g.alpha(Instant::now()));
        if let Some((_, rect)) = layout.zoom
            && button_alpha > 0.0
        {
            let lit = hover == Some(BarHit::Zoom);
            let icon = self.named(&[match self.zoomed(key) {
                true => "builtin:zoom-out",
                false => "builtin:zoom-in",
            }]);
            let a = button_alpha * if lit { 1.0 } else { 0.7 };
            plan.icons
                .push((self.icon_buffer(&icon, Some(margin_ink)), rect, a));
        }
        for &rect in &layout.cameras {
            let a = if hover == Some(BarHit::Screenshot) {
                1.0
            } else {
                0.75
            };
            let icon = self.named(&["builtin:screenshot"]);
            plan.icons
                .push((self.icon_buffer(&icon, Some(ink)), rect, a));
        }
        // The name of what is hovered (on the shelf, what the keys are on).
        let cursor = (self.all_files[self.view_index(key)].as_ref())
            .filter(|v| grid && v.key == key)
            .and_then(|v| v.cursor)
            .and_then(|order| files.len().checked_sub(order + 1));
        let shown = match hover {
            None => cursor,
            Some(BarHit::File(i)) => Some(i),
            _ => None,
        };
        let details = (shown.filter(|_| grid).and_then(|i| files.get(i))).map(|f| {
            let mtime = f
                .mtime
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_secs() as i64);
            shelf::details(&bar::name(&f.path), f.size, mtime, &Local)
        });
        let zoom_label = match self.zoomed(key) {
            true => UNZOOM_LABEL,
            false => ZOOM_LABEL,
        };
        let detailed = details.is_some();
        let name = match hover {
            _ if details.is_some() => details,
            Some(BarHit::File(i)) => files.get(i).map(|f| bar::name(&f.path)),
            Some(BarHit::RemoveFile(_)) => Some("Remove file from note".into()),
            Some(BarHit::Shelf) if grid => Some("Back to note".into()),
            Some(BarHit::Shelf) => Some(format!("All files ({})", files.len())),
            Some(BarHit::Color) => Some(
                if pin == Pin::Locked {
                    INVALID_SETTINGS_LABEL
                } else {
                    "Change color"
                }
                .into(),
            ),
            Some(BarHit::Clock) => Some(
                if pin == Pin::Locked {
                    INVALID_SETTINGS_LABEL
                } else if due.is_some() {
                    "Change due time"
                } else {
                    "Set due time"
                }
                .into(),
            ),
            Some(BarHit::Due(None)) => Some("Clear due time".into()),
            Some(BarHit::Due(Some(preset))) => {
                let now = due::now();
                let all = due::presets(now, &Local, self.style.morning, self.style.evening);
                all.into_iter()
                    .find(|(p, _)| *p == preset)
                    .map(|(p, d)| format!("{}: {}", p.name(), d.when(&Local, now)))
            }
            Some(BarHit::Trash) => Some(
                if armed {
                    "Click again to move to Trash"
                } else {
                    "Move to Trash"
                }
                .into(),
            ),
            Some(BarHit::Archive) => Some(ARCHIVE_LABEL.to_string()),
            Some(BarHit::Screenshot) => Some("Take screenshot for this note".into()),
            Some(BarHit::Zoom) => Some(zoom_label.into()),
            Some(BarHit::Pin) => Some(pin_label(&pin)),
            _ => None,
        };
        if let (Some(undo), Some(rect)) = (stash_undo, layout.stash_undo) {
            let color = if hover == Some(BarHit::UndoFiles) {
                ink
            } else {
                (ink & !0xff) | 0xc0
            };
            if let Some(l) = self.line(LineKey {
                text: undo.label(),
                color,
                width: rect.w as i32,
                strike: false,
                tooltip: false,
                badge: false,
            }) {
                let r = Rect::new(rect.x, rect.center().1 - l.h / 2.0, l.w, l.h);
                plan.name = Some((l.buffer, r));
            }
        } else if let Some(text) = name {
            // A control's name: a tooltip over it.
            let anchor = match hover {
                _ if detailed => None,
                Some(BarHit::Shelf) => layout.shelf.map(|(_, r)| r),
                Some(BarHit::Color) => layout.color,
                Some(BarHit::Clock) => layout.clock,
                Some(BarHit::Due(c)) => layout
                    .due_row
                    .iter()
                    .find(|(d, _)| *d == c)
                    .map(|(_, r)| *r),
                Some(BarHit::Trash) => layout.trash,
                Some(BarHit::Archive) => layout.archive,
                Some(BarHit::Pin) => layout.pin,
                Some(BarHit::Zoom) => layout.zoom.map(|(_, icon)| icon),
                // The camera nearest the pointer (one on the bar, one
                // on the shelf's caption line).
                Some(BarHit::Screenshot) => {
                    let (px, py) = self.pointer.unwrap_or_default();
                    let dist = |r: &Rect| {
                        let (cx, cy) = r.center();
                        (cx - px).powi(2) + (cy - py).powi(2)
                    };
                    (layout.cameras.iter().copied()).min_by(|a, b| dist(a).total_cmp(&dist(b)))
                }
                _ => None,
            };
            if let Some(anchor) = anchor {
                if let Some((l, r)) = self.tooltip(text, false, anchor) {
                    plan.tip = Some((l.buffer, r));
                }
            } else {
                let area = self.bar_rect(self.face(key)?);
                let (start, end) = (layout.name_x, layout.name_end);
                let above =
                    end - start < 90.0 || !layout.swatches.is_empty() || !layout.due_row.is_empty();
                let width = if above { area.w } else { end - start };
                if let Some(l) = self.line(LineKey {
                    text,
                    color: ink,
                    width: width as i32,
                    strike: false,
                    tooltip: false,
                    badge: false,
                }) {
                    let (x, y) = if above {
                        (area.right() - l.w, area.y - l.h - 3.0)
                    } else {
                        (start, layout.mid - l.h / 2.0)
                    };
                    plan.name = Some((l.buffer, Rect::new(x, y, l.w, l.h)));
                }
            }
        }
        // With nothing hovered, the due time, beside the controls.
        if plan.name.is_none()
            && layout.stash_undo.is_none()
            && let Some(d) = &due
            && !grid
            && (!open || layout.swatches.is_empty())
            && layout.due_row.is_empty()
        {
            let room = layout.name_end - layout.name_x;
            let wanted = d.label.chars().count() as f64 * 6.0;
            if room >= wanted
                && let Some(l) = self.line(LineKey {
                    text: d.label.clone(),
                    color: if d.overdue { self.style.overdue } else { ink },
                    width: room as i32,
                    strike: false,
                    tooltip: false,
                    badge: false,
                })
            {
                let r = Rect::new(layout.name_end - l.w, layout.mid - l.h / 2.0, l.w, l.h);
                plan.name = Some((l.buffer, r));
            }
        }
        Some(plan)
    }

    /// Show the plan for the revealed (or open) note's bar.
    fn show_bar(&mut self, open: bool, plan: Option<BarPlan>) {
        let (g, no_input, qh) = (&self.g, &self.no_input, &self.qh);
        let parent = self.layer.wl_surface();
        let bar = match open {
            true => &mut self.open_bar,
            false => &mut self.reveal_bar,
        };
        let attached = bar.apply(plan, || Sub::new(g, parent, no_input, qh));
        self.attached.extend(attached);
    }

    /// Stack the subsurfaces: the `+` button at the bottom, then the
    /// notes in their paint order, each held one with its parts on top
    /// of it.
    fn restack(&mut self) {
        let mut order: Vec<&Sub> = self.backdrops.iter().flatten().collect();
        order.push(&self.plus);
        for card in self.deck.paint_order() {
            if let Some(slot) = self.slots.iter().find(|s| s.key == card.key) {
                order.extend([&slot.under, &slot.sub, &slot.foot]);
            }
            if self.deck.open() == Some(card.key.as_str()) {
                // The pictures, under the text.
                order.extend(&self.image_subs);
                order.extend([&self.text, &self.notice]);
                order.extend(self.open_bar.subs());
                order.extend(&self.completion.subs);
            }
            if self.deck.revealed() == Some(card.key.as_str()) {
                order.extend(self.reveal_bar.subs());
            }
        }
        for slot in &self.row_slots {
            order.extend([&slot.disc, &slot.glyph, &slot.count]);
        }
        order.push(&self.row_label);
        let surfaces: Vec<WlSurface> = order.iter().map(|s| s.surface().clone()).collect();
        if surfaces == self.stacking {
            return;
        }
        for pair in order.windows(2) {
            pair[1].place_above(pair[0].surface());
        }
        self.stacking = surfaces;
    }

    fn set_input(&self, rects: &[IRect]) {
        let region = match Region::new(&self.g.compositor) {
            Ok(region) => region,
            Err(e) => return warn!("input region: {e}"),
        };
        for r in rects {
            region.add(r.x, r.y, r.w, r.h);
        }
        // Copied on commit; the region can go right away.
        (self.layer.wl_surface()).set_input_region(Some(region.wl_region()));
    }

    // -- the shelf -----------------------------------------------------------

    /// The shelf's parts on `key`'s sheet, bottom first: the caption, the
    /// boards, and the items standing on them, each cut to the rows and
    /// turned with the sheet.
    fn shelf_plan(&mut self, key: &str, plan: &mut BarPlan) {
        let Some(shelf) = self.shelf_layout(key) else {
            return;
        };
        let Some(note) = self.notes.get(key) else {
            return;
        };
        let (ink, files) = (note.text, note.files.clone());
        let unlocked = note.pin != Pin::Locked;
        let hovered = self
            .bar_hover
            .as_ref()
            .filter(|(k, _)| k == key)
            .map(|(_, h)| *h);
        let count = files.len();
        let s = self.scale as f64;
        let (tilt, center) = self.sheet_turn(key);
        let turn = |r: Rect| {
            let (x, y) = rotate(r.center(), center, tilt);
            Rect::new(x - r.w / 2.0, y - r.h / 2.0, r.w, r.h)
        };
        let rows = turn(shelf.rows);
        let piece = |plan: &mut BarPlan, image: &Sized, rect: Rect, bounds: Rect, alpha: f64| {
            let px = (image.w * s, image.h * s);
            if let Some((rect, src)) = clip(rect, px, None, bounds) {
                plan.shelf.push(Piece {
                    buffer: image.buffer.clone(),
                    rect,
                    src,
                    alpha,
                });
            }
        };
        let caption = LineKey {
            text: shelf::caption(count),
            color: (ink & !0xff) | 0x99,
            width: match self.row_available.screenshot {
                true => (shelf.caption.w - ICON - 6.0) as i32,
                false => shelf.caption.w as i32,
            },
            strike: false,
            tooltip: false,
            badge: false,
        };
        if let Some(l) = self.line(caption) {
            let c = shelf.caption;
            let r = Rect::new(c.x, c.y + (c.h - l.h) / 2.0, l.w, l.h);
            piece(plan, &l, turn(r), turn(c).outset(2.0), 1.0);
        }
        if let Some(board) = self.board_image(shelf.rows.w, tilt, self.style.shelf) {
            for b in &shelf.boards {
                let (cx, cy) = turn(*b).center();
                let r = Rect::new(cx - board.w / 2.0, cy - board.h / 2.0, board.w, board.h);
                piece(plan, &board, r, rows, 1.0);
            }
        }
        let now = Instant::now();
        let cursor = (self.all_files[self.view_index(key)].as_ref()).and_then(|v| v.cursor);
        for (i, b, l) in shelf.items {
            let Some(f) = files.get(i) else {
                continue;
            };
            let selected = (self.selected_files.as_ref())
                .is_some_and(|s| s.key == key && s.paths.contains(&f.path));
            let lift = self.lift_of(key, i, now);
            let dy = -shelf::LIFT * lift;
            // The selection, and the keyboard's item, behind it.
            let keyed = cursor == Some(shelf::order(i, count));
            let cell = Rect::new(l.x, b.y - 2.0, l.w, l.bottom() - b.y + 2.0);
            if (selected || keyed)
                && let Some(h) = self.highlight(cell.w, cell.h)
            {
                let alpha = if selected { 1.0 } else { 0.55 };
                piece(plan, &h, turn(cell), rows, alpha);
            }
            // A preview standing on the board (the print's bottom on the
            // box's), else the type icon; nothing while it is asked for.
            let print = |this: &Self, lifted: bool| {
                let key = this.preview_key(f, b.w, b.h, lifted);
                let pad = key.pad() as f64;
                let image = this.preview(&key)?;
                Some(image.map(|img| {
                    let (cx, bottom) = (b.center().0, b.bottom() + dy + pad);
                    let r = Rect::new(cx - img.w / 2.0, bottom - img.h, img.w, img.h);
                    (img, r)
                }))
            };
            match print(self, false) {
                Some(Some((img, r))) => {
                    piece(plan, &img, turn(r), rows, 1.0);
                    if lift > 0.0
                        && let Some(Some((up, r))) = print(self, true)
                    {
                        piece(plan, &up, turn(r), rows, lift);
                    }
                }
                Some(None) => {
                    let icon = self.shelf_type_icon(&f.path);
                    if let Some(buffer) = self.icon_buffer(&icon, None) {
                        let r = shelf_icon(b);
                        let r = Rect::new(r.x, r.y + dy, r.w, r.h);
                        let image = Sized {
                            buffer,
                            w: SHELF_ICON,
                            h: SHELF_ICON,
                        };
                        piece(plan, &image, turn(r), rows, 1.0);
                    }
                }
                None => {}
            }
            let label = LineKey {
                text: bar::name(&f.path),
                color: ink,
                width: l.w as i32,
                strike: false,
                tooltip: false,
                badge: false,
            };
            if let Some(line) = self.line(label) {
                let r = Rect::new(l.x + (l.w - line.w) / 2.0, l.y, line.w, line.h);
                piece(plan, &line, turn(r), rows, 1.0);
            }
            if unlocked
                && matches!(hovered, Some(BarHit::File(j) | BarHit::RemoveFile(j)) if i == j)
            {
                // On the print, rising with it.
                let r = self.shelf_remove(f, b);
                let hot = hovered == Some(BarHit::RemoveFile(i));
                if let Some((image, pad)) = self.remove_badge(hot) {
                    let r = Rect::new(
                        r.x + pad.x as f64,
                        r.y + dy + pad.y as f64,
                        pad.w as f64,
                        pad.h as f64,
                    );
                    piece(plan, &image, turn(r), rows, 1.0);
                }
            }
        }
    }

    /// A shelf's board `w` long, turned `tilt`, in `color`: drawn once.
    fn board_image(&mut self, w: f64, tilt: f64, color: u32) -> Option<Sized> {
        let key = (w.round() as i32, tilt.to_bits(), color, self.scale);
        if let Some(b) = self.boards.iter().find(|b| b.key == key) {
            return Some(b.image.clone());
        }
        let (image, rect) = paper::board(key.0, color, tilt, self.scale);
        let buffer = (shm_buffer(&self.g, &image, &self.qh))
            .inspect_err(|e| warn!("board buffer: {e}"))
            .ok()?;
        let image = Sized {
            buffer,
            w: rect.w as f64,
            h: rect.h as f64,
        };
        // The open sheet's and a few revealed ones'.
        if self.boards.len() >= 4 {
            let old = self.boards.remove(0);
            self.stale.push(old.image.buffer);
        }
        self.boards.push(BoardImage {
            key,
            image: image.clone(),
        });
        Some(image)
    }

    /// The shelf's remove badge, `hot` (under the pointer) or not, and
    /// where its image reaches past it: drawn once a scale.
    fn remove_badge(&mut self, hot: bool) -> Option<(Sized, wl_shell_render::shadow::Rect)> {
        if self
            .remove_badge
            .as_ref()
            .is_none_or(|(s, _, _)| *s != self.scale)
        {
            let draw = |disc: u32| {
                paper::badge(
                    REMOVE_SIZE as i32,
                    disc,
                    paper::Mark::Cross,
                    0xffffffff,
                    Some(REMOVE_RIM),
                    Some(REMOVE_SHADOW),
                    self.scale,
                )
            };
            let (rest, lit) = (draw(REMOVE_DISC), draw(TRASH_RED));
            let buffer = |r: &paper::Rendered| {
                (shm_buffer(&self.g, &r.image, &self.qh))
                    .inspect_err(|e| warn!("badge buffer: {e}"))
                    .ok()
            };
            let buffers = [buffer(&rest)?, buffer(&lit)?];
            let old = (self.remove_badge).replace((self.scale, buffers, rest.rect));
            self.stale.extend(old.into_iter().flat_map(|(_, b, _)| b));
        }
        let (_, buffers, rect) = self.remove_badge.as_ref()?;
        let image = Sized {
            buffer: buffers[hot as usize].clone(),
            w: rect.w as f64,
            h: rect.h as f64,
        };
        Some((image, *rect))
    }

    /// The backdrop of a selected shelf item, `w`x`h`.
    fn highlight(&mut self, w: f64, h: f64) -> Option<Sized> {
        let color = (self.style.link & !0xff) | 0x38;
        let key = (w.round() as i32, h.round() as i32, color, self.scale);
        let sized = |buffer: WlBuffer| Sized {
            buffer,
            w: key.0 as f64,
            h: key.1 as f64,
        };
        if let Some((k, b)) = &self.highlight
            && *k == key
        {
            return Some(sized(b.clone()));
        }
        let image = paper::rounded(key.0, key.1, 6.0, color, self.scale);
        let buffer = (shm_buffer(&self.g, &image, &self.qh))
            .inspect_err(|e| warn!("highlight buffer: {e}"))
            .ok()?;
        let old = self.highlight.replace((key, buffer.clone()));
        self.stale.extend(old.map(|(_, b)| b));
        Some(sized(buffer))
    }
}

/// What a file bar shows this frame.
#[derive(Default)]
struct BarPlan {
    /// The bar's, times each part's.
    alpha: f64,
    icons: Vec<(Option<WlBuffer>, Rect, f64)>,
    /// Name labels and the due choices, with each one's alpha.
    labels: Vec<(WlBuffer, Rect, f64)>,
    /// The count on the shelf button.
    badge: Option<(WlBuffer, Rect)>,
    archive: Option<(Option<WlBuffer>, Rect, f64)>,
    pin: Option<(Option<WlBuffer>, Rect, f64)>,
    name: Option<(WlBuffer, Rect)>,
    /// The hovered control's tooltip, over it.
    tip: Option<(WlBuffer, Rect)>,
    /// The shelf, when it shows.
    shelf: Vec<Piece>,
}

impl BarSubs {
    /// Bottom first.
    fn subs(&self) -> impl Iterator<Item = &Sub> {
        (self.shelf.iter())
            .chain(&self.icons)
            .chain(&self.labels)
            .chain([&self.badge, &self.archive, &self.pin, &self.name, &self.tip])
    }
}

fn place_image(
    sub: &mut Sub,
    image: &Sized,
    area: Rect,
    surface: Rect,
    scale: f64,
    alpha: f64,
) -> Option<WlBuffer> {
    let rect = Rect::new(area.x, area.y, image.w, image.h);
    let (rect, src) = clip(
        rect,
        (image.w * scale, image.h * scale),
        None,
        intersect(area, surface)?,
    )?;
    sub.show(&image.buffer);
    sub.crop(src);
    sub.place(IRect::round(rect));
    sub.set_alpha(alpha);
    sub.commit();
    Some(image.buffer.clone())
}

/// `image`, a buffer `size` pixels, cut along the edge at `y`: the part
/// above and the part below, each with the part of the buffer it shows.
fn split(image: Rect, size: (f64, f64), y: f64) -> [(Rect, [f64; 4]); 2] {
    let y = y.clamp(image.y, image.bottom());
    let k = size.1 / image.h.max(f64::EPSILON);
    let (above, below) = (y - image.y, image.bottom() - y);
    [
        (
            Rect::new(image.x, image.y, image.w, above),
            [0.0, 0.0, size.0, above * k],
        ),
        (
            Rect::new(image.x, y, image.w, below),
            [0.0, above * k, size.0, below * k],
        ),
    ]
}

/// A zoomed paper's `image` (a buffer `size` pixels) shown shorter by
/// `drop`: its top down to `cut`, and its foot (what is below `cut +
/// drop`) moved up under it, each with the part of the buffer it shows.
fn zoom_pieces(image: Rect, size: (f64, f64), cut: f64, drop: f64) -> [(Rect, [f64; 4]); 2] {
    let drop = drop.max(0.0);
    let [top, _] = split(image, size, cut);
    let [_, (foot, src)] = split(image, size, cut + drop);
    let moved = Rect::new(foot.x, foot.y - drop, foot.w, foot.h);
    [top, (moved, src)]
}

/// Show the part `src` of `buffer` (`size` pixels) at `rect`, cut to
/// `bounds`, with `alpha`; or nothing, if none of it is in them. Returns
/// whether it shows.
fn show_part(
    sub: &mut Sub,
    buffer: &WlBuffer,
    (rect, src): (Rect, [f64; 4]),
    size: (f64, f64),
    bounds: Rect,
    alpha: f64,
) -> bool {
    match clip(rect, size, Some(src), bounds) {
        Some((rect, src)) if alpha > 0.0 => {
            sub.show(buffer);
            sub.crop(src);
            sub.place(IRect::round(rect));
            sub.set_alpha(alpha);
            sub.commit();
            true
        }
        _ => {
            sub.clear();
            false
        }
    }
}

/// Where a type icon stands in a shelf item's box: on its bottom.
fn shelf_icon(b: Rect) -> Rect {
    let (cx, size) = (b.center().0, SHELF_ICON);
    Rect::new(cx - size / 2.0, b.bottom() - size, size, size)
}

/// Where the shelf's camera is: at its caption line's end.
fn shelf_camera(caption: Rect) -> Rect {
    let y = caption.y + (caption.h - ICON) / 2.0;
    Rect::new(caption.right() - ICON, y, ICON, ICON)
}

/// The note whose zoom button shows with the pointer on `on`: the
/// sheet's it is on (a drawer has none).
fn zoom_key(on: &On) -> Option<&str> {
    match on {
        On::Sheet(k) if k != drawer::KEY => Some(k),
        _ => None,
    }
}

/// Where a sheet's margin is, of its `face`: `header` wide, on the side
/// that comes out.
fn margin_of(face: Rect, header: f64, edge: Edge) -> Rect {
    match edge {
        Edge::Right => Rect::new(face.x, face.y, header, face.h),
        Edge::Left => Rect::new(face.right() - header, face.y, header, face.h),
    }
}

/// The zoom button's slot: the bottom of the `margin`, where it is hit.
fn zoom_slot(margin: Rect) -> Rect {
    let h = FOOT_SLOT.min(margin.h);
    Rect::new(margin.x, margin.bottom() - h, margin.w, h)
}

/// The zoom button's icon, centered in its slot.
fn zoom_icon(slot: Rect) -> Rect {
    let (cx, cy) = slot.center();
    let size = ICON.min(slot.w).min(slot.h);
    Rect::new(cx - size / 2.0, cy - size / 2.0, size, size)
}

/// How long a margin's label may be, in `role`, of a sheet `sheet_h`
/// high (or a header `header_length` long). A note's sheet keeps its
/// `foot` free (for the zoom button); 0 for none.
fn label_len(role: Role, sheet_h: f64, header_length: f64, foot: f64) -> i32 {
    let len = match (role, foot > 0.0) {
        (Role::Sheet, true) => sheet_h - LABEL_PAD - foot,
        (Role::Sheet, false) => sheet_h - 2.0 * LABEL_PAD,
        _ => header_length * 0.7 - 2.0 * LABEL_PAD,
    };
    len.max(8.0) as i32
}

/// The ink of a note's margin: its text's, or what reads on its accent.
fn margin_ink(note: &NoteView) -> u32 {
    note.accent.map_or(note.text, Config::ink_on)
}

/// The same actions either reload and overwrite a file, or discard and restore a draft.
fn conflict_copy(file_exists: bool) -> (&'static str, [&'static str; 2]) {
    if file_exists {
        ("File changed on disk", ["Reload file", "Overwrite file"])
    } else {
        ("Note file was removed", ["Discard draft", "Restore note"])
    }
}

/// What a due choice says in the row.
fn due_label(choice: Option<Preset>) -> &'static str {
    choice.map_or("×", Preset::short)
}

/// What the pin icon says it does.
fn pin_label(pin: &Pin) -> String {
    match pin {
        Pin::None => "No app to pin to".into(),
        Pin::Locked => INVALID_SETTINGS_LABEL.into(),
        Pin::Keep => "Keep as app note".into(),
        Pin::Unpinned(app) => format!("Pin to {app}"),
        Pin::Pinned { global_after: true } => "Unpin and show everywhere".into(),
        Pin::Pinned {
            global_after: false,
        } => "Unpin".into(),
    }
}

/// (`x`, `y`) turned `deg` degrees clockwise around `c`.
fn rotate((x, y): (f64, f64), c: (f64, f64), deg: f64) -> (f64, f64) {
    let (s, co) = deg.to_radians().sin_cos();
    let (dx, dy) = (x - c.0, y - c.1);
    (c.0 + dx * co - dy * s, c.1 + dx * s + dy * co)
}

/// `img` in one color, `rgba`, keeping its shape.
fn tinted(img: &Image, rgba: u32) -> Image {
    let [r, g, b, a] = rgba.to_be_bytes();
    let ink = a as f64 / 255.0 * 0.85;
    let mut data = Vec::with_capacity(img.data.len());
    for px in img.data.as_chunks::<4>().0 {
        let alpha = px[3] as f64 / 255.0 * ink;
        let c = |v: u8| (v as f64 * alpha).round() as u8;
        data.extend_from_slice(&[c(b), c(g), c(r), (alpha * 255.0).round() as u8]);
    }
    Image { data, ..*img }
}

/// A line through `img` (a line of text), in `rgba`.
fn strike(img: &mut Image, rgba: u32, scale: i32) {
    let [r, g, b, a] = rgba.to_be_bytes();
    let alpha = a as f64 / 255.0;
    let src = [b, g, r].map(|v| v as f64 * alpha);
    let w = img.width as usize;
    let y0 = (img.height as f64 * 0.55).round() as usize;
    for y in y0..(y0 + scale.max(1) as usize).min(img.height as usize) {
        for x in 0..w {
            let i = (y * w + x) * 4;
            let px = &mut img.data[i..i + 4];
            for k in 0..3 {
                px[k] = (src[k] + px[k] as f64 * (1.0 - alpha)).round().min(255.0) as u8;
            }
            px[3] = (alpha * 255.0 + px[3] as f64 * (1.0 - alpha))
                .round()
                .min(255.0) as u8;
        }
    }
}

fn intersect(a: Rect, b: Rect) -> Option<Rect> {
    let (x0, y0) = (a.x.max(b.x), a.y.max(b.y));
    let (x1, y1) = (a.right().min(b.right()), a.bottom().min(b.bottom()));
    (x1 > x0 && y1 > y0).then(|| Rect::new(x0, y0, x1 - x0, y1 - y0))
}

/// How far a wheel event scrolls, logical pixels.
fn axis(a: &AxisScroll) -> f64 {
    match (a.absolute, a.discrete) {
        (v, _) if v != 0.0 => v,
        (_, d) => d as f64 * LINE,
    }
}

impl Drop for Column {
    fn drop(&mut self) {
        self.slots.clear();
        self.forget_drawn();
        for b in self.stale.drain(..) {
            b.destroy();
        }
        self.viewport.destroy();
        self.transparent.destroy();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rects() {
        let a = Rect::new(0.0, 0.0, 10.0, 10.0);
        assert_eq!(
            intersect(a, Rect::new(5.0, -5.0, 10.0, 10.0)),
            Some(Rect::new(5.0, 0.0, 5.0, 5.0))
        );
        assert_eq!(intersect(a, Rect::new(10.0, 0.0, 5.0, 5.0)), None);
    }

    #[test]
    fn rotating() {
        let (x, y) = rotate((10.0, 0.0), (0.0, 0.0), 90.0);
        assert!((x - 0.0).abs() < 1e-9 && (y - 10.0).abs() < 1e-9);
        assert_eq!(rotate((3.0, 4.0), (3.0, 4.0), 12.0), (3.0, 4.0));
    }

    #[test]
    fn tinting_keeps_the_shape() {
        let img = Image {
            width: 2,
            height: 1,
            data: vec![10, 200, 30, 255, 0, 0, 0, 0],
        };
        let t = tinted(&img, 0x204060ff);
        assert_eq!(t.data[4..], [0, 0, 0, 0]);
        let a = t.data[3];
        assert!(a > 200 && a < 255);
        // Premultiplied blue, green, red of the ink.
        assert_eq!(t.data[0], (0x60 as f64 * a as f64 / 255.0).round() as u8);
    }

    #[test]
    fn pin_labels() {
        assert_eq!(
            pin_label(&Pin::Pinned { global_after: true }),
            "Unpin and show everywhere"
        );
        assert!(pin_label(&Pin::Unpinned("firefox".into())).starts_with("Pin to firefox"));
    }

    #[test]
    fn conflict_labels_describe_the_effect_on_the_file() {
        assert_eq!(conflict_copy(true).1, ["Reload file", "Overwrite file"]);
        assert_eq!(conflict_copy(false).1, ["Discard draft", "Restore note"]);
    }

    /// A sheet's face, out 300 from the right or the left edge of a
    /// surface 400 wide.
    fn face(edge: Edge) -> Rect {
        match edge {
            Edge::Right => Rect::new(100.0, 50.0, 300.0, 220.0),
            Edge::Left => Rect::new(0.0, 50.0, 300.0, 220.0),
        }
    }

    #[test]
    fn the_zoom_button_is_at_the_bottom_of_the_margin() {
        let header = 28.0;
        for (edge, x) in [(Edge::Right, 100.0), (Edge::Left, 272.0)] {
            let margin = margin_of(face(edge), header, edge);
            assert_eq!(margin, Rect::new(x, 50.0, header, 220.0), "{edge:?}");
            let slot = zoom_slot(margin);
            // The whole width of the margin, in line with the bar.
            assert_eq!(slot, Rect::new(x, 270.0 - FOOT_SLOT, header, FOOT_SLOT));
            let icon = zoom_icon(slot);
            assert_eq!((icon.w, icon.h), (ICON, ICON));
            assert_eq!(icon.center(), slot.center());
            // Not on the body.
            let body_x = match edge {
                Edge::Right => 140.0,
                Edge::Left => 260.0,
            };
            assert!(!slot.contains(body_x, 260.0));
            assert!(slot.contains(x + 1.0, 269.0) && !slot.contains(x + 1.0, 240.0));
        }
    }

    #[test]
    fn labels_end_above_the_foot() {
        let len = label_len(Role::Sheet, 220.0, 100.0, FOOT_SLOT);
        assert_eq!(len as f64, 220.0 - LABEL_PAD - FOOT_SLOT);
        // A drawer has no zoom button; headers are as they were.
        assert_eq!(label_len(Role::Sheet, 220.0, 100.0, 0.0), 204);
        assert_eq!(label_len(Role::Header, 220.0, 100.0, FOOT_SLOT), 54);
        assert_eq!(label_len(Role::Lifted, 220.0, 100.0, 0.0), 54);
    }

    #[test]
    fn splitting_a_paper_at_its_foot() {
        let image = Rect::new(10.0, 20.0, 50.0, 100.0);
        let [(top, ts), (foot, fs)] = split(image, (100.0, 200.0), 90.0);
        assert_eq!(top, Rect::new(10.0, 20.0, 50.0, 70.0));
        assert_eq!(foot, Rect::new(10.0, 90.0, 50.0, 30.0));
        assert_eq!(ts, [0.0, 0.0, 100.0, 140.0]);
        assert_eq!(fs, [0.0, 140.0, 100.0, 60.0]);
        // Outside the image: all of it is one piece.
        let [(top, _), (foot, _)] = split(image, (100.0, 200.0), 500.0);
        assert_eq!((top, foot.h), (image, 0.0));
    }

    #[test]
    fn a_zooming_paper_is_its_top_and_its_foot() {
        // A zoomed paper 100 long at 2x, shown 60 long: its top 40 and
        // its foot's 20 under that.
        let image = Rect::new(10.0, 20.0, 50.0, 100.0);
        let [(top, ts), (foot, fs)] = zoom_pieces(image, (100.0, 200.0), 60.0, 40.0);
        assert_eq!(top, Rect::new(10.0, 20.0, 50.0, 40.0));
        assert_eq!(ts, [0.0, 0.0, 100.0, 80.0]);
        assert_eq!(foot, Rect::new(10.0, 60.0, 50.0, 20.0));
        assert_eq!(fs, [0.0, 160.0, 100.0, 40.0]);
        // They meet, and add up to what shows.
        assert_eq!(top.bottom(), foot.y);
        assert_eq!(foot.bottom() - top.y, 60.0);
        // At its whole length, the paper as it is.
        let [(top, _), (foot, fs)] = zoom_pieces(image, (100.0, 200.0), 100.0, 0.0);
        assert_eq!((top.h + foot.h, foot.y, fs[1]), (100.0, 100.0, 160.0));
    }

    #[test]
    fn the_zoom_button_fades_in_and_out() {
        let t0 = Instant::now();
        let mut button = None;
        assert!(!ZoomButton::follow(&mut button, None, t0));
        assert!(ZoomButton::follow(&mut button, Some("a"), t0));
        let g = button.clone().unwrap();
        assert_eq!(g.alpha(t0), 0.0);
        assert_eq!(g.alpha(t0 + ZOOM_FADE / 2), 0.5);
        assert_eq!(g.alpha(t0 + ZOOM_FADE), 1.0);
        // Still on it: nothing changes.
        assert!(!ZoomButton::follow(
            &mut button,
            Some("a"),
            t0 + ZOOM_FADE / 2
        ));
        // Off it halfway: out from where it was.
        let t1 = t0 + ZOOM_FADE / 2;
        assert!(ZoomButton::follow(&mut button, None, t1));
        let g = button.clone().unwrap();
        assert_eq!(g.alpha(t1), 0.5);
        assert_eq!(g.alpha(t1 + ZOOM_FADE), 0.0);
        // Onto another sheet: its own, from nothing.
        assert!(ZoomButton::follow(&mut button, Some("b"), t1));
        assert_eq!(button.as_ref().unwrap().key, "b");
        assert_eq!(button.as_ref().unwrap().alpha(t1), 0.0);
        assert_eq!(zoom_key(&On::Sheet(drawer::KEY.into())), None);
        assert_eq!(zoom_key(&On::Sheet("b".into())), Some("b"));
        assert_eq!(zoom_key(&On::Margin("b".into())), None);
    }
}
