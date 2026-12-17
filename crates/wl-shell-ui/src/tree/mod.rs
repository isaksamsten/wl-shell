//! A plugin's tree on screen: painting it, its live layers and animated
//! canvases, and its interaction state. wl-dock's widget popups, banners
//! and areas show their trees with one.
//!
//! The tree is painted by the worker `apart`: without its live and
//! animated nodes, which are shown on subsurfaces of their own at their
//! rects. Live sliders and progress bars (`live = {rate, at}`),
//! indeterminate ones and values easing in (`transition`) are painted
//! alone again and again as they move (as often as that moves them a
//! pixel, at most 30 times a second), so a playing track's seek bar
//! advances without repainting the tree. Animated canvases (`frames`)
//! are painted once into a frame sheet and played from it (anim.rs), at
//! most 60 frames a second. One timer paces them all, set again once the
//! compositor shows the last frame. Live nodes inside a scroll area are
//! painted with the tree instead, as they are at the time.
//! Timestamps likewise update just their label, except inside scroll
//! areas, where the native renderer repaints the clipped tree.
//!
//! Interaction state (hover, pressed, slider drags, scroll offsets) is
//! kept here and painted without asking the plugin; what it changes is
//! repainted: only the live layers if nothing else is touched.
//!
//! The subsurfaces go on a parent the owner gives (`attach`), and are
//! placed where it says (`present`); the owner commits the parent, then
//! lets the replaced buffers go (`flush`). While something moves, the
//! view asks for the parent's frame callbacks; the owner routes them
//! back (`frame_done`) from its `Program::frame`. With `own_frames`, it
//! asks for its painted tree's subsurface's callbacks instead, so they
//! stop when the tree is covered, not the parent (wl-wallpaper's
//! widgets, on an output-sized parent); `want_frame` asks for one even
//! if nothing moves, to learn whether it is seen.
//!
//! Disarmed (`set_armed(false)`, a prompt's buttons right after it
//! opens), its buttons are painted disabled and take no clicks.
//!
//! Inputs are edited here, never waiting for the plugin: a click puts
//! the caret in one (a double click selects a word, a drag selects),
//! and once the surface has the keyboard (`set_keyboard`) keys edit it
//! (`key`; `crate::field`), the caret blinks, and an `autofocus`
//! input takes the caret if none has it. The focused input is a live
//! layer, so typing and blinking repaint only it. A new tree's `value`
//! replaces what was typed only when it differs from the value given
//! last and isn't an echo of what `on_change` was told, so a plugin
//! that keeps its draft (or redraws on a timer) never clobbers the text,
//! and one that sets it to `''` after `on_submit` clears it. `on_change`
//! hears the text at most every `CHANGE_EVERY` (the last change always
//! goes, from the timer), `on_submit` hears Enter. What the timer or the
//! keys tell the plugin waits in `take_events`.
//!
//! Flips (`ui.flip`) turn here too (gesture.rs): a right press on one, a
//! `flip = true` button, a click on its back's buttons, the pointer
//! leaving it, Escape (`key` takes it while one is on its back). Their
//! turns are painted on ticks, as gliding scroll areas are; `on_flip`
//! hears them through `take_events`. Nodes shown on hover show while
//! the pointer is inside their tracked ancestor (`State::inside`). A
//! left press on a node with `drag` that moves `TreeStyle::drag_threshold`
//! is no click but a drag (`TreeOutput::Drag`): the owner starts it,
//! with `drag_icon` under the pointer.
//!
//! Sideways scroll areas pan here too (pan.rs): a press that moves
//! sideways in one, or a touchpad's sideways scroll over one, moves it
//! with the pointer, and when it lets go it glides on, as the wheel's
//! steps do, to a stop if it snaps.

use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use smithay_client_toolkit::compositor::{FrameCallbackData, Region};
use smithay_client_toolkit::seat::keyboard::{KeyEvent, Keysym, Modifiers};
use smithay_client_toolkit::seat::pointer::{AxisScroll, PointerEventKind};
use wayland_client::protocol::wl_pointer::AxisSource;
use wayland_client::protocol::{wl_buffer::WlBuffer, wl_surface::WlSurface};
use wayland_client::{Proxy, QueueHandle, backend::ObjectId};

use wl_shell_core::globals::Globals;
use wl_shell_core::{Program, Shell};
use wl_shell_log::warn;
use wl_shell_render::Image;
use wl_shell_render::ui::{self, Kind, PopupEvent, Swipe};
use wl_shell_render::worker::Assets;

use crate::cache;
use crate::field::{Field, FieldKey};
use crate::{Rect, Spring, Sub};

pub mod anim;
pub mod gesture;
pub mod pan;

use anim::{Pacer, Sheets};
use gesture::{FlipClick, Flips};
use pan::{Pan, Source, snap_step};

/// A dragged slider's `on_change` at most this often.
const CHANGE_EVERY: Duration = Duration::from_millis(33);
/// A live layer is repainted at most and at least this often, seconds.
const LIVE_FASTEST: f64 = 1.0 / 30.0;
const LIVE_SLOWEST: f64 = 1.0;
/// Scrolling by a wheel's click, logical pixels.
const WHEEL_STEP: f32 = 32.0;
/// A touchpad's travel that moves a snapping scroll area a child along.
const SNAP_SWIPE: f32 = 40.0;
/// A touchpad's travel that is one notch to an `on_scroll`.
const WHEEL_SWIPE: f32 = 50.0;
/// How long a snapping scroll area takes to glide to its next stop, ms.
const SNAP_RESPONSE: f64 = 220.0;
/// The most time one step of a glide covers, seconds.
const GLIDE_MAX_STEP: f64 = 0.05;
const BTN_LEFT: u32 = 0x110;
const BTN_RIGHT: u32 = 0x111;
const ROW_SWIPE: f32 = 40.0;

/// The caret's blink: shown, then hidden, this long each, seconds; it
/// stops (shown) after `BLINK_FOR` without typing.
const BLINK: f64 = 0.53;
const BLINK_FOR: f64 = 15.0;
/// Two presses this close on an input are a double click.
const DOUBLE_CLICK: Duration = Duration::from_millis(400);

/// An input's text as typed here.
#[derive(Clone)]
struct Typed {
    key: String,
    /// The value the plugin gave last.
    given: String,
    field: Field,
    /// Texts `on_change` was told, which the plugin may give back as
    /// its value.
    sent: Vec<String>,
}

impl Typed {
    /// The plugin gives `value`: it replaces the text if it is news.
    fn give(&mut self, value: &str) {
        if value == self.given {
            return;
        }
        self.given = value.to_string();
        if value == self.field.text {
            self.sent.clear();
        } else if let Some(i) = self.sent.iter().position(|s| s == value) {
            // An echo of what was typed: what came after it stays.
            self.sent.drain(..=i);
        } else {
            self.field.set_text(value);
            self.sent.clear();
        }
    }
}

/// What a key did, for the owner.
#[derive(Debug, PartialEq)]
pub enum TreeKey {
    /// Not an input's: the owner's (shortcuts, Escape).
    Ignored,
    /// An input took it.
    Taken,
    /// Put this on the clipboard.
    Copy(String),
    /// Read the clipboard and `paste` it.
    Paste,
}

/// What a pointer event on a tree means for its owner.
#[derive(Debug, PartialEq)]
pub enum TreeOutput {
    /// Tell the plugin: node `key` heard this.
    Event(String, PopupEvent),
    /// A press on a node with `drag` moved far enough: drag it out.
    Drag(DragStart),
}

impl TreeOutput {
    /// The event for the plugin, if it is one (for owners that don't
    /// drag out).
    pub fn event(self) -> Option<(String, PopupEvent)> {
        match self {
            TreeOutput::Event(key, event) => Some((key, event)),
            TreeOutput::Drag(_) => None,
        }
    }
}

/// A drag out of a node, for its owner to start.
#[derive(Clone, Debug, PartialEq)]
pub struct DragStart {
    /// The node's key: its `drag.on_done` hears how it ended
    /// (`PopupEvent::DragDone`), if `notify`.
    pub key: String,
    /// The file it offers; it exists.
    pub path: std::path::PathBuf,
    pub notify: bool,
    /// The press's serial.
    pub serial: u32,
    /// Where the press went down on the node, logical pixels from its
    /// top left.
    pub hotspot: (f32, f32),
}

/// A drag's icon: the node as painted.
pub struct DragImage {
    pub image: Image,
    /// The image's scale.
    pub scale: i32,
    /// Its logical size on screen (smaller than the image over the
    /// scale, if the node is big).
    pub size: (i32, i32),
    /// Where the pointer is on it, logical pixels.
    pub hotspot: (i32, i32),
}

/// The largest a drag's icon is, logical pixels.
const DRAG_ICON_MAX: f32 = 128.0;
/// Tags of tree requests, unique in the process.
pub fn next_tag() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1 << 52);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// The painted tree.
struct Painted {
    request: ui::Request,
    hits: Vec<ui::Hit>,
    live: Vec<ui::LivePart>,
    /// Logical size, whole pixels.
    size: (f64, f64),
    buffer: WlBuffer,
    time_due: Option<i64>,
    /// The image, if the tree has nodes that drag out (their icons are
    /// cut from it).
    pixels: Option<Image>,
}

/// A live node on its own subsurface.
struct LiveLayer {
    sub: Sub,
    part: ui::LivePart,
    /// The paint in flight.
    wanted: Option<u64>,
    /// Another paint is due once it's in.
    again: bool,
    buffer: Option<WlBuffer>,
    time_due: Option<i64>,
}

impl LiveLayer {
    fn key(&self) -> Option<&str> {
        self.part.node.key.as_deref()
    }

    fn interval(&self, scale: i32) -> Option<f64> {
        interval(&self.part, scale)
    }
}

/// How long a live `part`'s value takes to move a pixel at `scale`, kept
/// between `LIVE_FASTEST` and `LIVE_SLOWEST`; None if it doesn't move.
fn interval(part: &ui::LivePart, scale: i32) -> Option<f64> {
    let (lo, hi, live) = match part.node.kind {
        Kind::Slider { min, max, live, .. } => (min, max, live?),
        Kind::Progress { max, live, .. } => (0.0, max, live?),
        _ => return None,
    };
    if live.rate == 0.0 || !live.rate.is_finite() {
        return None;
    }
    let length = match part.node.kind {
        Kind::Progress { vertical: true, .. } => part.rect.h,
        _ => part.rect.w,
    };
    let px = (length as f64 * scale as f64).max(1.0);
    let per_px = (hi - lo).abs() / px;
    Some((per_px / live.rate.abs()).clamp(LIVE_FASTEST, LIVE_SLOWEST))
}

/// The subsurfaces, once attached to a parent.
struct Layers {
    // Field order is drop order.
    lives: Vec<LiveLayer>,
    /// Per animated canvas (`TreeView::sheets`).
    sheet_subs: Vec<Sub>,
    content: Sub,
    parent: WlSurface,
}

/// `layers`' subsurfaces bottom to top: the content, then the live
/// layers and the canvases' (at `sheets`, their indices in the tree) in
/// tree order.
fn stacked<'a>(layers: &'a Layers, sheets: &[usize]) -> Vec<&'a Sub> {
    let mut order: Vec<(usize, &Sub)> = (layers.lives.iter())
        .map(|l| (l.part.index, &l.sub))
        .chain(sheets.iter().copied().zip(&layers.sheet_subs))
        .collect();
    order.sort_by_key(|(i, _)| *i);
    std::iter::once(&layers.content)
        .chain(order.into_iter().map(|(_, s)| s))
        .collect()
}

/// One layer of what a tree shows, for a picture of it
/// (`TreeView::shots`).
pub struct Shot<'a> {
    /// Unique in the process to the buffer it is, which is new whenever
    /// it changes (buffer IDs are reused; these never are).
    pub serial: u64,
    /// Where it is shown, logical pixels from the tree's origin.
    pub rect: Rect,
    pub pixels: &'a cache::Kept,
}

/// What to paint a tree with, besides the tree.
#[derive(Clone)]
pub struct TreeStyle {
    pub theme: Arc<ui::Theme>,
    /// The widget's app, for `ui.app_icon{}`.
    pub app: Option<String>,
    /// The image's corners are cut round to this.
    pub radius: f32,
    /// The largest it is laid out, logical pixels.
    pub max: (f32, f32),
    /// Animations play.
    pub animations: bool,
    /// Whether prompt buttons are armed on the first frame.
    pub initially_armed: bool,
    /// The picture behind it, for its glass boxes (None: they are
    /// cards).
    pub glass: Option<ui::Glass>,
    /// How far a press on a node with `drag` moves before it drags,
    /// logical pixels.
    pub drag_threshold: f32,
}

pub struct TreeView<P: Program> {
    layers: Option<Layers>,
    content: Option<Painted>,
    /// The tree's paint in flight, and whether another is due after it.
    wanted: Option<u64>,
    again: bool,
    /// Replaced buffers, destroyed once the parent no longer shows them.
    stale: Vec<WlBuffer>,
    no_input: Region,
    g: Rc<Globals>,
    assets: Rc<Assets>,
    qh: QueueHandle<Shell<P>>,

    style: TreeStyle,
    scale: i32,
    tree: Arc<ui::Node>,
    state: ui::State,
    pressed_link: Option<Arc<str>>,
    swipe: Option<(String, f32, f32)>,
    /// Its buttons take clicks.
    armed: bool,
    /// Closing: it paints nothing more and takes no input.
    frozen: bool,
    /// When a dragged slider last told the plugin.
    last_change: Option<Instant>,
    /// The timer for what moves.
    pacer: Pacer,
    /// Plays the animated nodes.
    player: ui::Player,
    /// The animated canvases, and their frame sheets.
    sheets: Sheets<WlBuffer>,

    /// The inputs' texts, in tree order.
    typed: Vec<Typed>,
    /// Where carets go in the inputs, as last painted.
    fields: Vec<ui::FieldInfo>,
    /// The surface has the keyboard.
    keyboard: bool,
    /// An `autofocus` input took the caret once.
    autofocused: bool,
    /// When the caret last moved (it blinks from then).
    blink_from: f64,
    /// The input whose last change `on_change` hasn't heard yet, and
    /// when it last heard one.
    unsent: Option<String>,
    text_sent: Option<Instant>,
    /// The input a press is selecting in.
    selecting: Option<String>,
    /// The last press on an input, for double clicks.
    last_press: Option<(Instant, String)>,
    /// A touchpad's travel over a snapping scroll area, not yet a step.
    snap_rest: f32,
    /// A wheel's or touchpad's travel over the node with `on_scroll`
    /// `key`, not yet a notch: its key, whether sideways, and the steps.
    wheel_rest: Option<(String, bool, f32)>,
    /// Snapping scroll areas gliding to a stop: their key, offset spring
    /// and when it was last advanced. `state.scroll` follows them.
    gliding: Vec<(String, Spring, f64)>,
    /// The page each sideways snapping scroll area is on (or gliding
    /// to), from 0, as last seen: `on_page` hears it change.
    pages: Vec<(String, usize)>,
    /// What to tell the plugin, from keys and the timer.
    outbox: Vec<(String, PopupEvent)>,
    /// Frame callbacks are asked of the tree's subsurface, not the
    /// parent.
    own_frames: bool,
    /// The next `present` asks for a frame callback.
    probe: bool,
    /// With `set_keep_pixels`: the pixels of its buffers, and their
    /// serials (`Shot::serial`), by buffer.
    kept: Option<KeptMap>,
    /// Held hovered from outside (`hold_hover`).
    held: bool,
    /// The flips' sides and turns.
    flips: Flips,
    /// Turns made by input, for `on_flip`.
    turned: Vec<gesture::Turn>,
    /// The tree has nodes shown on hover: `State::inside` changing
    /// repaints it.
    reveals: bool,
    /// A left press on a node with `drag`: its key, where, and its
    /// serial.
    drag_press: Option<(String, f32, f32, u32)>,
    /// A sideways scroll area being panned (or a press that may pan it).
    pan: Option<Pan>,
    /// A high-resolution wheel's sideways travel, not yet a step.
    hwheel_rest: f32,
}

impl<P: Program> TreeView<P> {
    /// A view of `tree`, painted at once; it shows once it is attached
    /// and presented.
    pub fn new(
        g: Rc<Globals>,
        assets: Rc<Assets>,
        qh: &QueueHandle<Shell<P>>,
        tree: Arc<ui::Node>,
        style: TreeStyle,
        scale: i32,
    ) -> Result<Self, String> {
        let mut t = Self::unpainted(g, assets, qh, tree, style, scale)?;
        t.sync_typed();
        t.sync_flips();
        t.paint();
        Ok(t)
    }

    fn unpainted(
        g: Rc<Globals>,
        assets: Rc<Assets>,
        qh: &QueueHandle<Shell<P>>,
        tree: Arc<ui::Node>,
        style: TreeStyle,
        scale: i32,
    ) -> Result<Self, String> {
        let no_input = Region::new(&g.compositor).map_err(|e| e.to_string())?;
        Ok(Self {
            layers: None,
            content: None,
            wanted: None,
            again: false,
            stale: Vec::new(),
            no_input,
            g,
            assets,
            qh: qh.clone(),
            player: ui::Player::new(style.animations),
            flips: Flips::new(style.animations),
            turned: Vec::new(),
            reveals: tree.reveals(),
            drag_press: None,
            pan: None,
            hwheel_rest: 0.0,
            armed: style.initially_armed,
            style,
            scale: scale.max(1),
            tree,
            state: ui::State::default(),
            pressed_link: None,
            swipe: None,
            frozen: false,
            last_change: None,
            pacer: Pacer::default(),
            sheets: Sheets::default(),
            typed: Vec::new(),
            fields: Vec::new(),
            keyboard: false,
            autofocused: false,
            blink_from: 0.0,
            unsent: None,
            text_sent: None,
            selecting: None,
            last_press: None,
            snap_rest: 0.0,
            wheel_rest: None,
            gliding: Vec::new(),
            pages: Vec::new(),
            outbox: Vec::new(),
            own_frames: false,
            probe: false,
            kept: None,
            held: false,
        })
    }

    /// Its logical size, once painted.
    pub fn size(&self) -> Option<(f64, f64)> {
        self.content.as_ref().map(|c| c.size)
    }

    /// Whether it is painted, its live layers too, and none is being
    /// painted again.
    pub fn ready(&self) -> bool {
        self.content.is_some()
            && self.wanted.is_none()
            && (self.layers.iter())
                .flat_map(|l| &l.lives)
                .all(|l| l.buffer.is_some())
    }

    /// The plugin drew a new tree.
    pub fn set_tree(&mut self, tree: Arc<ui::Node>) {
        if self.tree != tree {
            self.tree = tree;
            self.reveals = self.tree.reveals();
            self.sync_typed();
            self.sync_flips();
            self.paint();
        }
    }

    /// The flips of the tree: kept by key, turned where `flipped`
    /// changed.
    fn sync_flips(&mut self) {
        let turned = self.flips.sync(&self.tree, anim::now());
        self.turned.extend(turned);
        self.flips_turned();
    }

    /// Flips turned (`self.turned`): their `on_flip` hears it, and the
    /// state shows where they are.
    fn flips_turned(&mut self) {
        for (key, back) in std::mem::take(&mut self.turned) {
            if self.handlers(&key).flip {
                self.outbox.push((key, PopupEvent::Flip(back)));
            }
        }
        self.state.flips = self.flips.shown();
    }

    /// The remote image `src` arrived: paint again if the tree shows it.
    pub fn image_arrived(&mut self, src: &str) {
        if self.tree.shows_image(src) {
            self.paint();
        }
    }

    pub fn set_scale(&mut self, scale: i32) {
        let scale = scale.max(1);
        if scale != self.scale {
            self.scale = scale;
            self.paint();
        }
    }

    /// Lay it out at most `max` big.
    pub fn set_max(&mut self, max: (f32, f32)) {
        if max != self.style.max {
            self.style.max = max;
            self.paint();
        }
    }

    /// Paint it with `theme` (theme colors are resolved as it is painted,
    /// so the tree needn't change).
    pub fn set_theme(&mut self, theme: Arc<ui::Theme>) {
        if *theme != *self.style.theme {
            self.style.theme = theme;
            self.paint();
        }
    }

    /// Paint its glass boxes from `glass` (None: as cards).
    pub fn set_glass(&mut self, glass: Option<ui::Glass>) {
        if glass != self.style.glass {
            self.style.glass = glass;
            self.paint();
        }
    }

    /// Let its buttons take clicks, or not (they are painted disabled).
    pub fn set_armed(&mut self, armed: bool) {
        if armed != self.armed {
            self.armed = armed;
            self.paint();
        }
    }

    /// Let animations play, or not (`[widgets] animations`): off, loops
    /// stand at their start and values jump.
    pub fn set_animations(&mut self, on: bool) {
        if on != self.style.animations {
            self.style.animations = on;
            self.player.set_enabled(on);
            self.flips.set_animations(on);
            self.state.flips = self.flips.shown();
            self.paint();
        }
    }

    /// Ask for frame callbacks on the tree's own subsurface, not the
    /// parent's (see the module's docs).
    pub fn set_own_frames(&mut self, on: bool) {
        if on != self.own_frames {
            self.own_frames = on;
            // A callback asked of the other surface may never come.
            self.pacer.shown();
        }
    }

    /// The surface its frame callbacks come on, once it is attached.
    pub fn frame_surface(&self) -> Option<&WlSurface> {
        let layers = self.layers.as_ref()?;
        Some(match self.own_frames {
            true => layers.content.surface(),
            false => &layers.parent,
        })
    }

    /// Ask for a frame callback with the next `present`, even if nothing
    /// moves (unless one is on its way): to learn that it is seen.
    pub fn want_frame(&mut self) {
        self.probe = true;
    }

    /// Whether it waits for a frame callback it asked for.
    pub fn frame_pending(&self) -> bool {
        self.pacer.waiting()
    }

    /// Closing: no more paints, and no input. A change `on_change`
    /// hasn't heard yet waits in `take_events`.
    pub fn freeze(&mut self) {
        if let Some(key) = self.unsent.take() {
            self.send_text(&key, Instant::now());
        }
        self.frozen = true;
    }

    // -- inputs --------------------------------------------------------------

    /// What keys and the timer told the plugin since the last call.
    pub fn take_events(&mut self) -> Vec<(String, PopupEvent)> {
        std::mem::take(&mut self.outbox)
    }

    /// Whether (`x`, `y`) is on an input that takes text.
    pub fn input_at(&self, x: f32, y: f32) -> bool {
        (self.content.as_ref()).is_some_and(|c| {
            (c.hits.iter().rev())
                .find(|h| h.rect.contains(x, y))
                .is_some_and(|h| h.kind == "input" && h.enabled)
        })
    }

    /// A view of the same tree in the same state, painted at once (for a
    /// popup opened again in this one's place).
    pub fn fork(&self) -> Result<Self, String> {
        let mut t = Self::unpainted(
            self.g.clone(),
            self.assets.clone(),
            &self.qh,
            self.tree.clone(),
            self.style.clone(),
            self.scale,
        )?;
        t.armed = self.armed;
        t.adopt(self);
        if t.wanted.is_none() {
            t.paint();
        }
        Ok(t)
    }

    /// Take over `other`'s inputs, caret, scroll offsets and hover (a
    /// popup opened again in its place).
    pub fn adopt(&mut self, other: &TreeView<P>) {
        let before = self.state.clone();
        self.typed = other.typed.clone();
        self.fields = other.fields.clone();
        self.autofocused = other.autofocused;
        self.blink_from = other.blink_from;
        self.unsent = other.unsent.clone();
        self.text_sent = other.text_sent;
        self.gliding = other.gliding.clone();
        self.pages = other.pages.clone();
        self.flips = other.flips.clone();
        self.state = ui::State {
            pressed: None,
            sliders: Vec::new(),
            ..other.state.clone()
        };
        self.sync_typed();
        self.sync_flips();
        if before != self.state {
            self.paint();
        }
    }

    /// The surface got or lost the keyboard: the caret shows (and an
    /// `autofocus` input takes it), or hides.
    pub fn set_keyboard(&mut self, keyboard: bool) {
        if keyboard == self.keyboard {
            return;
        }
        let before = self.state.clone();
        self.keyboard = keyboard;
        self.blink_from = anim::now();
        self.sync_typed();
        self.repaint(&before);
    }

    /// The value of the tree's inputs, against what was typed: keep the
    /// typed text unless the plugin gives a new one; forget inputs that
    /// are gone, and the caret if its input is gone or disabled.
    fn sync_typed(&mut self) {
        let mut typed = Vec::new();
        let mut enabled = Vec::new();
        let mut first = None;
        for n in self.tree.walk() {
            let (
                Kind::Input {
                    value,
                    enabled: on,
                    autofocus,
                    ..
                },
                Some(key),
            ) = (&n.kind, &n.key)
            else {
                continue;
            };
            let mut t = match self.typed.iter().position(|t| &t.key == key) {
                Some(i) => self.typed.swap_remove(i),
                None => Typed {
                    key: key.clone(),
                    given: value.clone(),
                    field: Field::new(value),
                    sent: Vec::new(),
                },
            };
            t.give(value);
            typed.push(t);
            if *on {
                enabled.push(key.clone());
                if *autofocus && first.is_none() {
                    first = Some(key.clone());
                }
            }
        }
        self.typed = typed;
        let focus = (self.state.focus.as_ref()).map(|c| c.key.clone());
        let mut focus = focus.filter(|k| enabled.contains(k));
        if focus.is_none() && self.keyboard && !self.autofocused && !self.frozen {
            focus = first;
            self.autofocused |= focus.is_some();
        }
        if focus.is_none()
            && let Some(key) = self.unsent.take()
        {
            self.send_text(&key, Instant::now());
        }
        self.sync_fields(focus);
    }

    /// The inputs' texts and the caret (in input `focus`) into the
    /// state.
    fn sync_fields(&mut self, focus: Option<String>) {
        self.state.inputs = (self.typed.iter())
            .map(|t| (t.key.clone(), t.field.text.clone()))
            .collect();
        let now = anim::now();
        let shown = self.caret_shown(now);
        self.state.focus = focus.and_then(|key| {
            let t = self.typed.iter().find(|t| t.key == key)?;
            let scroll = (self.state.focus.as_ref())
                .filter(|c| c.key == key)
                .map_or(0.0, |c| c.scroll);
            Some(ui::Caret {
                caret: t.field.caret,
                anchor: t.field.anchor(),
                scroll,
                shown,
                key,
            })
        });
    }

    fn focus_key(&self) -> Option<String> {
        self.state.focus.as_ref().map(|c| c.key.clone())
    }

    /// Whether the caret shows at `now`: it blinks while the surface
    /// has the keyboard, for `BLINK_FOR` after it last moved.
    fn caret_shown(&self, now: f64) -> bool {
        let t = now - self.blink_from;
        self.keyboard && (t >= BLINK_FOR || (t / BLINK).floor() as i64 % 2 == 0)
    }

    /// When the caret blinks next, if it does.
    fn blink_due(&self, now: f64) -> Option<f64> {
        let t = now - self.blink_from;
        (self.keyboard && self.state.focus.is_some() && t < BLINK_FOR)
            .then(|| ((t / BLINK).floor() + 1.0) * BLINK - t)
    }

    /// The caret moved or the text changed: show it, steady for a blink.
    fn caret_moved(&mut self) {
        self.blink_from = anim::now();
        let focus = self.focus_key();
        self.sync_fields(focus);
    }

    fn typed_mut(&mut self, key: &str) -> Option<&mut Typed> {
        self.typed.iter_mut().find(|t| t.key == key)
    }

    /// Node `key`'s handlers.
    fn handlers(&self, key: &str) -> ui::Handlers {
        (self.tree.walk().into_iter())
            .find(|n| n.key.as_deref() == Some(key))
            .map(|n| n.handlers)
            .unwrap_or_default()
    }

    fn secret(&self, key: &str) -> bool {
        (self.tree.walk().into_iter()).any(|n| {
            n.key.as_deref() == Some(key) && matches!(n.kind, Kind::Input { secret: true, .. })
        })
    }

    /// Input `key`'s text changed: `on_change` hears it, at most every
    /// `CHANGE_EVERY` (else from the timer).
    fn text_changed(&mut self, key: &str) {
        if !self.handlers(key).change {
            return;
        }
        let now = Instant::now();
        if let Some(other) = self.unsent.take_if(|k| k != key) {
            self.send_text(&other, now);
        }
        match self.text_sent {
            Some(t) if now - t < CHANGE_EVERY => self.unsent = Some(key.to_string()),
            _ => self.send_text(key, now),
        }
    }

    /// Tell input `key`'s `on_change` its text.
    fn send_text(&mut self, key: &str, now: Instant) {
        if self.unsent.as_deref() == Some(key) {
            self.unsent = None;
        }
        self.text_sent = Some(now);
        let Some(t) = self.typed_mut(key) else { return };
        let text = t.field.text.clone();
        t.sent.push(text.clone());
        if t.sent.len() > 64 {
            t.sent.remove(0);
        }
        (self.outbox).push((key.to_string(), PopupEvent::Text(text.into())));
    }

    /// A key, while the surface has the keyboard: the focused input's;
    /// Escape, while a flip is on its back, turns them back.
    pub fn key(&mut self, event: &KeyEvent, mods: Modifiers) -> TreeKey {
        if self.frozen {
            return TreeKey::Ignored;
        }
        if event.keysym == Keysym::Escape && self.flips.any_back() {
            let before = self.state.clone();
            let turned = self.flips.all_front(anim::now());
            self.turned.extend(turned);
            self.flips_turned();
            self.repaint(&before);
            return TreeKey::Taken;
        }
        let Some(key) = self.focus_key() else {
            return TreeKey::Ignored;
        };
        let before = self.state.clone();
        let out = self.edit(&key, event, mods);
        if before != self.state {
            self.repaint(&before);
        }
        out
    }

    fn edit(&mut self, key: &str, event: &KeyEvent, mods: Modifiers) -> TreeKey {
        let sym = event.keysym;
        if matches!(sym, Keysym::Return | Keysym::KP_Enter) {
            if !self.handlers(key).submit || mods.ctrl || mods.alt {
                return TreeKey::Ignored;
            }
            if self.unsent.as_deref() == Some(key) {
                self.send_text(key, Instant::now());
            }
            let Some(t) = self.typed_mut(key) else {
                return TreeKey::Ignored;
            };
            // What the plugin gives from now on is news.
            t.sent.clear();
            let text = t.field.text.clone();
            (self.outbox).push((key.to_string(), PopupEvent::Submit(text.into())));
            return TreeKey::Taken;
        }
        let ctrl_copy = matches!(sym, Keysym::c | Keysym::C | Keysym::x | Keysym::X);
        if mods.ctrl && ctrl_copy && self.secret(key) {
            // A secret never leaves.
            return TreeKey::Taken;
        }
        let Some(t) = self.typed_mut(key) else {
            return TreeKey::Ignored;
        };
        let utf8 = event.utf8.as_deref();
        let out = t.field.key(sym, mods.ctrl, mods.shift, mods.alt, utf8);
        match out {
            FieldKey::Ignored => return TreeKey::Ignored,
            FieldKey::Paste => return TreeKey::Paste,
            _ => {}
        }
        self.caret_moved();
        match out {
            FieldKey::Edited => {
                self.text_changed(key);
                TreeKey::Taken
            }
            FieldKey::Cut(s) => {
                self.text_changed(key);
                TreeKey::Copy(s)
            }
            FieldKey::Copy(s) => TreeKey::Copy(s),
            _ => TreeKey::Taken,
        }
    }

    /// The clipboard's `text`, for the focused input (on one line).
    pub fn paste(&mut self, text: &str) {
        let Some(key) = self.focus_key().filter(|_| !self.frozen) else {
            return;
        };
        let line: String = (text.chars())
            .map(|c| if c.is_control() { ' ' } else { c })
            .take(4096)
            .collect();
        let line = line.trim_end();
        let before = self.state.clone();
        let Some(t) = self.typed_mut(&key).filter(|_| !line.is_empty()) else {
            return;
        };
        t.field.insert(line);
        self.caret_moved();
        self.text_changed(&key);
        self.repaint(&before);
    }

    /// A press at `x` (from input `key`'s left edge, `rect`) puts the
    /// caret there (Shift: selects to there; a double click: the word).
    fn press_input(&mut self, key: &str, x: f32, shift: bool) {
        let pad = ui::layout::input_padding(&self.style.theme).0;
        let at = (self.fields.iter())
            .find(|f| f.key == key)
            .map(|f| f.index_at(x, pad));
        let now = Instant::now();
        let double =
            (self.last_press.as_ref()).is_some_and(|(t, k)| k == key && now - *t < DOUBLE_CLICK);
        self.last_press = Some((now, key.to_string()));
        if self.focus_key().as_deref() != Some(key)
            && let Some(other) = self.unsent.take()
        {
            self.send_text(&other, Instant::now());
        }
        let Some(t) = self.typed_mut(key) else { return };
        let at = at.unwrap_or(t.field.text.len());
        match (double, shift) {
            (true, _) => t.field.select_word(at),
            (false, true) => t.field.drag_to(at),
            (false, false) => t.field.set_caret(at),
        }
        self.selecting = Some(key.to_string());
        self.blink_from = anim::now();
        self.sync_fields(Some(key.to_string()));
    }

    /// A drag from a press on input `key`, now at `x` from its left edge:
    /// it selects to there.
    fn drag_input(&mut self, key: &str, x: f32) {
        let pad = ui::layout::input_padding(&self.style.theme).0;
        let Some(at) = (self.fields.iter())
            .find(|f| f.key == key)
            .map(|f| f.index_at(x, pad))
        else {
            return;
        };
        if let Some(t) = self.typed_mut(key)
            && t.field.caret != at
        {
            t.field.drag_to(at);
            self.caret_moved();
        }
    }

    /// Keep where carets go in what was just painted; the focused
    /// input's scroll is what was painted.
    fn fields_painted(&mut self, fields: &[ui::FieldInfo]) {
        for f in fields {
            match self.fields.iter_mut().find(|g| g.key == f.key) {
                Some(g) => *g = f.clone(),
                None => self.fields.push(f.clone()),
            }
            if let Some(c) = self.state.focus.as_mut().filter(|c| c.key == f.key) {
                c.scroll = f.scroll;
            }
        }
        let keys: Vec<&str> = self.typed.iter().map(|t| t.key.as_str()).collect();
        self.fields.retain(|f| keys.contains(&f.key.as_str()));
    }

    /// Put its subsurfaces on `parent` (above what is there), if they
    /// aren't.
    pub fn attach(&mut self, parent: &WlSurface) {
        if self.layers.as_ref().is_some_and(|l| l.parent == *parent) {
            return;
        }
        self.detach();
        let content = Sub::new(&self.g, parent, &self.no_input, &self.qh);
        self.layers = Some(Layers {
            lives: Vec::new(),
            sheet_subs: Vec::new(),
            content,
            parent: parent.clone(),
        });
        self.sync_lives();
    }

    /// Take its subsurfaces off their parent (which is going).
    pub fn detach(&mut self) {
        if let Some(mut l) = self.layers.take() {
            for live in &mut l.lives {
                self.stale.extend(live.buffer.take());
            }
            // Its surfaces go, and a callback asked of them with them.
            if self.own_frames {
                self.pacer.shown();
            }
        }
    }

    // -- the worker ----------------------------------------------------------

    /// The pointer state, at this time.
    fn state_now(&self) -> ui::State {
        ui::State {
            now: anim::now(),
            ..self.state.clone()
        }
    }

    /// The tree as painted: disarmed, without working buttons.
    fn painted_tree(&self) -> Arc<ui::Node> {
        match self.armed {
            true => self.tree.clone(),
            false => Arc::new(disarm(&self.tree)),
        }
    }

    /// Paint the tree with the current state (after the paint in flight).
    fn paint(&mut self) {
        if self.frozen {
            return;
        }
        if self.wanted.is_some() {
            self.again = true;
            return;
        }
        let request = ui::Request {
            app: self.style.app.clone(),
            state: self.state_now(),
            radius: self.style.radius,
            apart: true,
            glass: self.style.glass.clone(),
            ..ui::Request::new(
                self.painted_tree(),
                ui::Bounds::Content {
                    max_w: self.style.max.0,
                    max_h: self.style.max.1,
                },
                self.scale,
                self.style.theme.clone(),
            )
        };
        let tag = next_tag();
        self.assets.ui(tag, request);
        self.wanted = Some(tag);
    }

    /// Paint live layer `i` with the current state (after its paint in
    /// flight).
    fn paint_live(&mut self, i: usize) {
        let mut state = self.state_now();
        let (Some(layers), Some(c)) = (&mut self.layers, &self.content) else {
            return;
        };
        let Some(l) = layers.lives.get_mut(i) else {
            return;
        };
        if l.wanted.is_some() {
            l.again = true;
            return;
        }
        // Where an easing value or a sweeping bar is now.
        state.values = self.player.values([&l.part.node], state.now);
        let request = ui::Request {
            state,
            ..c.request.part(&l.part)
        };
        let tag = next_tag();
        self.assets.ui(tag, request);
        l.wanted = Some(tag);
    }

    /// A painted tree or live layer arrived: None if it isn't this
    /// view's, Some(true) if it is the whole tree (whose size may have
    /// changed), Some(false) for a live layer.
    pub fn ui_ready(&mut self, tag: u64, request: &ui::Request, r: &ui::Rendered) -> Option<bool> {
        if self.wanted == Some(tag) {
            self.wanted = None;
            self.content_ready(request, r);
            if std::mem::take(&mut self.again) {
                self.paint();
            }
            return Some(true);
        }
        let layers = self.layers.as_mut()?;
        let i = layers.lives.iter().position(|l| l.wanted == Some(tag))?;
        let l = &mut layers.lives[i];
        l.wanted = None;
        l.time_due = r.time_due;
        match new_buffer(&self.g, &self.qh, &mut self.kept, &r.image) {
            Ok(buffer) => {
                if let Some(old) = l.buffer.replace(buffer) {
                    self.stale.push(old);
                }
            }
            Err(e) => warn!("tree buffer: {e}"),
        }
        let again = std::mem::take(&mut l.again);
        self.fields_painted(&r.fields);
        if again {
            self.paint_live(i);
        }
        Some(false)
    }

    fn content_ready(&mut self, request: &ui::Request, r: &ui::Rendered) {
        let buffer = match new_buffer(&self.g, &self.qh, &mut self.kept, &r.image) {
            Ok(buffer) => buffer,
            Err(e) => return warn!("tree buffer: {e}"),
        };
        let painted = Painted {
            request: request.clone(),
            hits: r.hits.clone(),
            live: r.live.clone(),
            size: (
                r.width.ceil().max(1.0) as f64,
                r.height.ceil().max(1.0) as f64,
            ),
            buffer,
            time_due: r.time_due,
            pixels: request.tree.drags().then(|| r.image.clone()),
        };
        if let Some(old) = self.content.replace(painted) {
            self.stale.push(old.buffer);
        }
        self.fields_painted(&r.fields);
        // Keep what revealing (or an area's `offset`) scrolled to, unless
        // the wheel moved the area since; and which nodes asked, so they
        // scroll only once.
        for (key, offset) in &r.scroll {
            let at = |s: &ui::State| s.scroll.iter().position(|(k, _)| k == key);
            let sent = at(&request.state).map(|i| request.state.scroll[i].1);
            match at(&self.state) {
                Some(i) if Some(self.state.scroll[i].1) == sent => {
                    self.state.scroll[i].1 = *offset;
                    // Revealing moved it: it stops gliding.
                    if sent.is_some_and(|s| (s - *offset).abs() >= 0.5) {
                        self.gliding.retain(|(k, ..)| k != key);
                    }
                }
                Some(_) => {}
                None => self.state.scroll.push((key.clone(), *offset)),
            }
        }
        self.state.revealed = r.revealed.clone();
        self.state.placed = r.placed.clone();
        if !self.frozen {
            self.sync_lives();
        }
    }

    /// Give each live part of the tree a layer, and paint them all; and
    /// each animated canvas one, playing its frame sheet.
    fn sync_lives(&mut self) {
        let (canvases, parts): (Vec<ui::LivePart>, Vec<ui::LivePart>) =
            (self.content.as_ref().map_or(Vec::new(), |c| c.live.clone()))
                .into_iter()
                .partition(|p| matches!(p.node.kind, Kind::Canvas { anim: Some(_), .. }));
        let Some(layers) = &mut self.layers else {
            return;
        };
        let now = anim::now();
        // The canvases' sheets: painted only if they paint differently
        // (before the player forgets the nodes they replace).
        if let Some(c) = &self.content {
            let (paint, stale) = self.sheets.sync(canvases, &c.request, &self.player, now);
            self.stale.extend(stale);
            for (i, request) in paint {
                let tag = next_tag();
                self.assets.sheet(tag, request);
                self.sheets.asked(i, tag);
            }
        }
        (self.player).sync(
            parts.iter().map(|p| &p.node).chain(self.sheets.nodes()),
            now,
        );
        // Layers go on top, in tree order.
        while layers.lives.len() > parts.len() {
            if let Some(mut l) = layers.lives.pop() {
                l.sub.hide();
                self.stale.extend(l.buffer.take());
            }
        }
        for (i, part) in parts.into_iter().enumerate() {
            match layers.lives.get_mut(i) {
                Some(l) => l.part = part,
                None => {
                    let sub = Sub::new(&self.g, &layers.parent, &self.no_input, &self.qh);
                    layers.lives.push(LiveLayer {
                        sub,
                        part,
                        wanted: None,
                        again: false,
                        buffer: None,
                        time_due: None,
                    });
                }
            }
        }
        while layers.sheet_subs.len() > self.sheets.layers.len() {
            if let Some(mut sub) = layers.sheet_subs.pop() {
                sub.hide();
            }
        }
        while layers.sheet_subs.len() < self.sheets.layers.len() {
            let sub = Sub::new(&self.g, &layers.parent, &self.no_input, &self.qh);
            layers.sheet_subs.push(sub);
        }
        // Every layer over the content and the ones before it in the tree,
        // so a still leaf left out over an animated canvas stays on top.
        let sheets: Vec<usize> = (self.sheets.layers.iter()).map(|l| l.part.index).collect();
        let order = stacked(layers, &sheets);
        for pair in order.windows(2) {
            pair[1].place_above(pair[0].surface());
        }
        for i in 0..layers.lives.len() {
            self.paint_live(i);
        }
    }

    /// Stack its subsurfaces right above `sibling` (a sibling's surface,
    /// or the parent), in their order, from the parent's next commit on;
    /// its topmost surface, for the next to go above. None if it isn't
    /// attached.
    pub fn stack_above(&self, sibling: &WlSurface) -> Option<WlSurface> {
        let layers = self.layers.as_ref()?;
        let sheets: Vec<usize> = (self.sheets.layers.iter()).map(|l| l.part.index).collect();
        let order = stacked(layers, &sheets);
        let mut below = sibling.clone();
        for sub in order {
            sub.place_above(&below);
            below = sub.surface().clone();
        }
        Some(below)
    }

    /// A frame sheet arrived; true if it is this view's.
    pub fn sheet_ready(&mut self, tag: u64, sheet: &ui::Sheet) -> bool {
        if !self.sheets.wants(tag) {
            return false;
        }
        let (g, qh, kept) = (&self.g, &self.qh, &mut self.kept);
        let buffers = (sheet.images.iter())
            .filter_map(|image| match new_buffer(g, qh, kept, image) {
                Ok(buffer) => Some(buffer),
                Err(e) => {
                    warn!("tree frame buffer: {e}");
                    None
                }
            })
            .collect();
        let old = (self.sheets).arrived(tag, buffers, sheet.step, &mut self.player, anim::now());
        self.stale.extend(old);
        true
    }

    /// How soon live layer `l` moves, if it does.
    fn live_due(&self, l: &LiveLayer, now: f64) -> Option<f64> {
        let dragged = (self.state.sliders.iter()).any(|(k, _)| Some(k.as_str()) == l.key());
        if dragged {
            return None;
        }
        let live = l.interval(self.scale);
        let anim = self.player.due(&l.part.node, now, LIVE_FASTEST);
        live.into_iter().chain(anim).reduce(f64::min)
    }

    /// Whether anything on it moves (the caret's blink included).
    fn moves(&self, now: f64) -> bool {
        let lives = (self.layers.iter()).flat_map(|l| &l.lives);
        (lives.into_iter()).any(|l| self.live_due(l, now).is_some())
            || self
                .sheets
                .due(&self.player, now, anim::POPUP_FPS)
                .is_some()
            || self.blink_due(now).is_some()
            || self.unsent.is_some()
            || !self.gliding.is_empty()
            || self.flips.moving()
    }

    /// When the gliding scroll areas move next, if they do and the tree
    /// isn't being painted (each step waits for the last one's paint).
    fn glide_due(&self, now: f64) -> Option<f64> {
        if self.wanted.is_some() {
            return None;
        }
        let last = (self.gliding.iter()).map(|(_, _, t)| *t).reduce(f64::max)?;
        Some((last + 1.0 / anim::POPUP_FPS - now).max(0.0))
    }

    /// Move the gliding scroll areas on to `now`; the ones at their stop
    /// stop gliding.
    fn glide(&mut self, now: f64) {
        for (key, s, last) in &mut self.gliding {
            // At most a few frames' worth a step: a late tick (a slow
            // paint) slows the glide rather than skipping it.
            s.advance((now - *last).min(GLIDE_MAX_STEP));
            *last = now;
            // The last fraction of a pixel isn't worth a paint.
            if (s.value - s.target).abs() < 0.25 && s.velocity.abs() < 4.0 {
                s.snap(s.target);
            }
            let v = s.value as f32;
            match self.state.scroll.iter_mut().find(|(k, _)| k == key) {
                Some(e) => e.1 = v,
                None => self.state.scroll.push((key.clone(), v)),
            }
        }
        self.gliding.retain(|(_, s, _)| !s.settled());
    }

    /// When the text change `on_change` hasn't heard is due, seconds.
    fn unsent_due(&self) -> Option<f64> {
        self.unsent.as_ref()?;
        let since = self.text_sent.map_or(CHANGE_EVERY, |t| t.elapsed());
        Some(CHANGE_EVERY.saturating_sub(since).as_secs_f64())
    }

    /// If the live layers or animated canvases move and none is being
    /// painted, when they are due again. Once per tick, and only once the
    /// last one is on screen.
    pub fn tick_due(&mut self) -> Option<Duration> {
        if self.frozen {
            return None;
        }
        let layers = self.layers.as_ref()?;
        if layers.lives.iter().any(|l| l.wanted.is_some()) {
            return None;
        }
        let now = anim::now();
        let lives = layers.lives.iter().filter_map(|l| self.live_due(l, now));
        let sheets = self.sheets.due(&self.player, now, anim::POPUP_FPS);
        let due = lives.chain(sheets).reduce(f64::min);
        // Check long deadlines periodically so a new tree can bring them
        // forward. No redraw or frame callback is needed while waiting.
        let time = self
            .content
            .as_ref()
            .and_then(|c| c.time_due)
            .filter(|_| self.wanted.is_none())
            .into_iter()
            .chain(layers.lives.iter().filter_map(|l| l.time_due))
            .min()
            .map(|at| (at as f64 - now).clamp(0.001, 1.0));
        let inputs = self.blink_due(now).into_iter().chain(self.unsent_due());
        let glide = self.glide_due(now);
        // A turning flip's next step, like a glide's, after the last
        // one's paint; or the pointer's grace off one running out.
        let flips = self.flips.due(now).filter(|_| self.wanted.is_none());
        // A touchpad's pan, once it has been still long enough to have
        // let go.
        let pan = (self.pan.as_ref())
            .filter(|p| p.source == Source::Touchpad)
            .map(|p| (p.last() + pan::PAN_IDLE - now).max(0.0));
        let due = (due
            .into_iter()
            .chain(time)
            .chain(inputs)
            .chain(glide)
            .chain(flips)
            .chain(pan))
        .reduce(f64::min);
        self.pacer.arm(due)
    }

    /// The timer: paint the moving live layers at this time (the owner
    /// presents the canvases' frames for it).
    pub fn tick(&mut self) {
        self.pacer.fired();
        if self.frozen {
            return;
        }
        let now = anim::now();
        if self
            .content
            .as_ref()
            .and_then(|c| c.time_due)
            .is_some_and(|at| at as f64 <= now)
            && self.wanted.is_none()
        {
            self.paint();
        }
        let n = self.layers.as_ref().map_or(0, |l| l.lives.len());
        for i in 0..n {
            let moves = (self.layers.as_ref())
                .and_then(|l| l.lives.get(i))
                .is_some_and(|l| {
                    self.live_due(l, now).is_some()
                        || l.time_due.is_some_and(|at| at as f64 <= now) && l.wanted.is_none()
                });
            if moves {
                self.paint_live(i);
            }
        }
        // The caret blinks; a change `on_change` hasn't heard goes; the
        // scroll areas glide.
        let before = self.state.clone();
        if (self.pan.as_ref())
            .is_some_and(|p| p.source == Source::Touchpad && now - p.last() >= pan::PAN_IDLE)
        {
            self.settle_pan(now);
        }
        self.glide(now);
        let turned = self.flips.advance(now);
        self.turned.extend(turned);
        self.flips_turned();
        self.tell_pages();
        let shown = self.caret_shown(now);
        if let Some(c) = self.state.focus.as_mut() {
            c.shown = shown;
        }
        if self.unsent_due().is_some_and(|d| d <= 0.0)
            && let Some(key) = self.unsent.take()
        {
            self.send_text(&key, Instant::now());
        }
        if before != self.state {
            self.repaint(&before);
        }
    }

    /// The parent's frame callback: what it drew is on screen.
    pub fn frame_done(&mut self) {
        self.pacer.shown();
    }

    // -- input ---------------------------------------------------------------

    /// Whether the painted content takes the pointer anywhere (a button,
    /// a slider, a node with a handler).
    pub fn has_hits(&self) -> bool {
        self.content.as_ref().is_some_and(|c| !c.hits.is_empty())
    }

    /// Whether a press at (`x`, `y`) is a node's: one that takes presses
    /// (a button, a slider, a toggle, an input, a link, `on_click`),
    /// swipes, or pans (a sideways scroll area with more than it shows).
    /// Elsewhere it is the owner's.
    pub fn takes_press(&self, x: f32, y: f32) -> bool {
        (self.content.as_ref()).is_some_and(|c| {
            (c.hits.iter()).any(|h| {
                (h.press || h.swipe || (h.horizontal && overflows(h))) && h.rect.contains(x, y)
            })
        })
    }

    /// Whether a right press at (`x`, `y`) turns a flip (so it is no
    /// right click for the owner).
    pub fn turns_at(&self, x: f32, y: f32) -> bool {
        (self.content.as_ref()).is_some_and(|c| gesture::right_press(&c.hits, x, y).is_some())
    }

    /// Whether the wheel at (`x`, `y`) is a node's: one with `on_scroll`,
    /// or a scroll area with more than it shows. Elsewhere it is the
    /// owner's.
    pub fn takes_wheel(&self, x: f32, y: f32) -> bool {
        (self.content.as_ref()).is_some_and(|c| {
            (c.hits.iter()).any(|h| h.rect.contains(x, y) && (h.wheel || overflows(h)))
        })
    }

    /// Whether a press at (`x`, `y`) may move what the tree is on (a
    /// desktop item): nothing there keeps presses of its own (a button,
    /// a slider, a toggle, an input, a link, a node with `swipe`, a
    /// scroll area). An empty spot or one with only `on_click` may.
    pub fn lets_move(&self, x: f32, y: f32) -> bool {
        (self.content.as_ref()).is_some_and(|c| {
            !(c.hits.iter()).any(|h| {
                h.rect.contains(x, y)
                    && (h.swipe
                        || h.link.is_some()
                        || matches!(
                            h.kind,
                            "button" | "slider" | "toggle" | "input" | "link" | "scroll"
                        ))
            })
        })
    }

    /// Whether a child control should take the press instead of dragging
    /// the banner. A clickable root may still be dragged to dismiss it.
    pub fn locks_swipe(&self, x: f32, y: f32) -> bool {
        self.content.as_ref().is_some_and(|c| {
            let pans =
                (c.hits.iter()).any(|h| h.horizontal && overflows(h) && h.rect.contains(x, y));
            pans || c
                .hits
                .iter()
                .rev()
                .find(|h| h.press && h.rect.contains(x, y))
                .is_some_and(|h| {
                    h.kind == "link"
                        || matches!(h.kind, "slider" | "toggle")
                        || c.request.tree.key.as_ref() != Some(&h.key)
                })
        })
    }

    pub fn banner_swipe(&mut self, dir: Swipe) -> Option<(String, PopupEvent)> {
        self.cancel_press();
        self.tree.handlers.swipe.then(|| {
            (
                self.tree.key.clone().unwrap_or_default(),
                PopupEvent::Swipe(dir),
            )
        })
    }

    pub fn cancel_press(&mut self) {
        let before = self.state.clone();
        self.state.pressed = None;
        self.pressed_link = None;
        self.swipe = None;
        self.drag_press = None;
        self.settle_pan(anim::now());
        self.tell_pages();
        self.repaint(&before);
    }

    /// Hold it hovered from outside, or let go (`on`): a desktop item
    /// that is a drop target, while a moved item is over it. Its first
    /// node that takes the pointer (its outermost) is hovered and every
    /// canvas with `hover` eases there; the pointer changes nothing
    /// while it is held.
    pub fn hold_hover(&mut self, on: bool) {
        if on == self.held {
            return;
        }
        self.held = on;
        let before = self.state.clone();
        self.state.hovered = match on {
            true => (self.content.as_ref())
                .and_then(|c| c.hits.iter().find(|h| h.enabled))
                .map(|h| h.key.clone()),
            false => None,
        };
        if self.player.set_hover(None, on, anim::now()) && before == self.state {
            // Only canvases ease: they play from the next paint's tick.
            return self.paint();
        }
        if before != self.state {
            self.repaint(&before);
        }
    }

    /// Whether it is held hovered (`hold_hover`).
    pub fn held(&self) -> bool {
        self.held
    }

    /// An actual key press, only called by a focused area.
    pub fn shortcut(&self, sym: Keysym, mods: Modifiers) -> Option<(String, PopupEvent)> {
        if self.frozen {
            return None;
        }
        let c = self.content.as_ref()?;
        self.tree.walk().into_iter().find_map(|n| {
            let Kind::Button {
                enabled: true,
                armed,
                shortcut: Some(s),
                ..
            } = &n.kind
            else {
                return None;
            };
            let key = n.key.as_ref()?;
            (n.handlers.click
                && (!armed || self.armed)
                && shortcut_matches(s, sym, mods)
                && c.hits
                    .iter()
                    .any(|h| h.kind == "button" && h.enabled && &h.key == key))
            .then(|| (key.clone(), PopupEvent::Click))
        })
    }

    /// A pointer event at (`x`, `y`) in the tree. Repaints what it
    /// changes; returns what to tell the plugin (a node's key and what
    /// happened to it), or a drag to start.
    pub fn pointer(&mut self, kind: &PointerEventKind, x: f32, y: f32) -> Option<TreeOutput> {
        if self.frozen || self.held {
            return None;
        }
        let before = self.state.clone();
        let action = match self.pointer_input(kind, x, y) || self.pan_input(kind, x, y) {
            true => None,
            false => match self.drag_motion(kind, x, y) {
                Some(drag) => Some(TreeOutput::Drag(drag)),
                None => (self.input(kind, x, y)).map(|(key, ev)| TreeOutput::Event(key, ev)),
            },
        };
        if !self.turned.is_empty() {
            self.flips_turned();
        }
        self.tell_pages();
        if before != self.state {
            self.repaint(&before);
        }
        action
    }

    // -- panning -------------------------------------------------------------

    /// Scroll area `key`'s offset now.
    fn offset(&self, key: &str) -> f32 {
        (self.state.scroll.iter())
            .find(|(k, _)| k == key)
            .map_or(0.0, |(_, v)| *v)
    }

    fn set_offset(&mut self, key: &str, v: f32) {
        match self.state.scroll.iter_mut().find(|(k, _)| k == key) {
            Some(e) => e.1 = v,
            None => self.state.scroll.push((key.to_string(), v)),
        }
    }

    /// The sideways snapping scroll areas that are now going to another
    /// page than they were (not while a pan holds them): their
    /// `on_page` hears which. One seen the first time is on its page
    /// untold.
    fn tell_pages(&mut self) {
        let Some(c) = &self.content else { return };
        let mut now = Vec::new();
        for h in (c.hits.iter()).filter(|h| h.kind == "scroll" && h.horizontal) {
            if h.snaps.is_empty() || self.pan.as_ref().is_some_and(|p| p.key == h.key) {
                continue;
            }
            let max = (h.content - h.rect.w).max(0.0);
            let to = (self.gliding.iter())
                .find(|(k, ..)| *k == h.key)
                .map_or_else(|| self.offset(&h.key), |(_, s, _)| s.target as f32);
            now.push((h.key.clone(), pan::page(&h.snaps, max, to)));
        }
        for (key, page) in now {
            match self.pages.iter_mut().find(|(k, _)| *k == key) {
                Some((_, was)) if *was == page => {}
                Some((_, was)) => {
                    *was = page;
                    if self.handlers(&key).page {
                        self.outbox.push((key, PopupEvent::Page(page + 1)));
                    }
                }
                None => self.pages.push((key, page)),
            }
        }
    }

    /// Stop scroll area `key` gliding, where it is now.
    fn catch(&mut self, key: &str) -> f32 {
        self.gliding.retain(|(k, ..)| k != key);
        self.offset(key)
    }

    /// Glide scroll area `key` from `at` to `to`, setting off at
    /// `velocity` (offset a second); there at once with animations off.
    fn glide_to(&mut self, key: &str, at: f32, to: f32, velocity: f32) {
        self.gliding.retain(|(k, ..)| k != key);
        if !self.style.animations || ((to - at).abs() < 0.5 && velocity.abs() < 1.0) {
            return self.set_offset(key, to);
        }
        let mut s = Spring::new(at as f64, SNAP_RESPONSE);
        s.velocity = velocity as f64;
        s.retarget(to as f64);
        self.gliding.push((key.to_string(), s, anim::now()));
        self.set_offset(key, at);
    }

    /// The pan ends at `now`: its area glides on to where it settles. A
    /// press that never panned only lets the area it caught settle.
    fn settle_pan(&mut self, now: f64) {
        let Some(mut p) = self.pan.take() else { return };
        let at = self.offset(&p.key);
        let v = match p.source {
            Source::Pointer { engaged: false, .. } => 0.0,
            // Its fingers lifted after its last scroll.
            Source::Touchpad => p.velocity(p.last()),
            Source::Pointer { .. } => p.velocity(now),
        };
        if !p.engaged() {
            p.from = at;
        }
        let to = p.target(at, v);
        self.glide_to(&p.key, at, to, v);
    }

    /// The touchpad's pan moves its area by `d`.
    fn pan_by(&mut self, d: f32, now: f64) {
        let Some((key, max)) = (self.pan.as_ref()).map(|p| (p.key.clone(), p.max)) else {
            return;
        };
        let at = (self.offset(&key) + d).clamp(0.0, max);
        self.set_offset(&key, at);
        if let Some(p) = &mut self.pan {
            p.moved(now, at);
        }
    }

    /// A sideways scroll area pans: a press that moves sideways in one,
    /// or a touchpad's (or a tilting wheel's) sideways scroll over one;
    /// true if that took the event.
    fn pan_input(&mut self, kind: &PointerEventKind, x: f32, y: f32) -> bool {
        let now = anim::now();
        match kind {
            PointerEventKind::Leave { .. } => {
                self.settle_pan(now);
                false
            }
            PointerEventKind::Press {
                button: BTN_LEFT, ..
            } => {
                self.settle_pan(now);
                let Some(c) = &self.content else {
                    return false;
                };
                // What keeps a press of its own, even in one.
                let press = (c.hits.iter().rev()).find(|h| h.press && h.rect.contains(x, y));
                let keeps = press.is_some_and(|h| {
                    matches!(h.kind, "slider" | "toggle" | "input" | "link") || h.drag
                });
                let area = deepest(&c.hits, x, y, |h| h.horizontal && overflows(h))
                    .map(|i| &c.hits[i])
                    .filter(|_| !keeps)
                    .map(|h| {
                        (
                            h.key.clone(),
                            (h.content - h.rect.w).max(0.0),
                            h.snaps.clone(),
                        )
                    });
                if let Some((key, max, snaps)) = area {
                    // A press stops it gliding.
                    let at = self.catch(&key);
                    let source = Source::Pointer {
                        x,
                        y,
                        at,
                        engaged: false,
                    };
                    self.pan = Some(Pan::new(&key, source, at, max, &snaps, now));
                }
                false
            }
            PointerEventKind::Motion { .. } => {
                let Some(Pan {
                    key,
                    source:
                        Source::Pointer {
                            x: x0,
                            y: y0,
                            at,
                            engaged,
                        },
                    max,
                    ..
                }) = self.pan.clone()
                else {
                    return false;
                };
                let x0 = match engaged {
                    true => x0,
                    false => match pan::engages(x0, y0, x, y) {
                        None => return false,
                        // Up or down: not a pan.
                        Some(false) => {
                            self.settle_pan(now);
                            return false;
                        }
                        // A pan: no click, swipe or drag. It moves from
                        // here, without jumping the way it came.
                        Some(true) => {
                            self.state.pressed = None;
                            self.pressed_link = None;
                            self.swipe = None;
                            self.drag_press = None;
                            if let Some(p) = &mut self.pan {
                                p.source = Source::Pointer {
                                    x,
                                    y: y0,
                                    at,
                                    engaged: true,
                                };
                            }
                            x
                        }
                    },
                };
                let to = (at - (x - x0)).clamp(0.0, max);
                self.set_offset(&key, to);
                if let Some(p) = &mut self.pan {
                    p.moved(now, to);
                }
                true
            }
            PointerEventKind::Release {
                button: BTN_LEFT, ..
            } => {
                let engaged = self.pan.as_ref().is_some_and(Pan::engaged);
                if self
                    .pan
                    .as_ref()
                    .is_some_and(|p| p.source != Source::Touchpad)
                {
                    self.settle_pan(now);
                }
                if engaged {
                    self.state.pressed = None;
                }
                engaged
            }
            PointerEventKind::Axis {
                horizontal,
                vertical,
                source,
                ..
            } => self.pan_axis(horizontal, vertical, *source, x, y, now),
            _ => false,
        }
    }

    /// The wheel or a touchpad over a sideways scroll area: a touchpad
    /// pans it, a wheel steps it (a child at a time if it snaps); true if
    /// that took the event.
    fn pan_axis(
        &mut self,
        horizontal: &AxisScroll,
        vertical: &AxisScroll,
        source: Option<AxisSource>,
        x: f32,
        y: f32,
        now: f64,
    ) -> bool {
        let clicks = |a: &AxisScroll| a.discrete != 0 || a.value120 != 0;
        let fingers = match source {
            Some(AxisSource::Finger | AxisSource::Continuous) => true,
            Some(_) => false,
            None => !clicks(horizontal) && !clicks(vertical),
        };
        // A touchpad's pan keeps its area until it lets go, wherever the
        // pointer goes, and up and down are no one else's meanwhile.
        if self
            .pan
            .as_ref()
            .is_some_and(|p| p.source == Source::Touchpad)
        {
            if fingers {
                self.pan_by(horizontal.absolute as f32, now);
            }
            if horizontal.stop || !fingers {
                self.settle_pan(now);
            }
            return true;
        }
        let Some(c) = &self.content else {
            return false;
        };
        let Some(i) = deepest(&c.hits, x, y, |h| h.horizontal && overflows(h)) else {
            return false;
        };
        // A node with `on_scroll` in it hears the wheel itself.
        let wheel = deepest(&c.hits, x, y, |h| h.wheel);
        if wheel.is_some_and(|w| w > i) {
            return false;
        }
        let h = &c.hits[i];
        let (key, max, snaps) = (
            h.key.clone(),
            (h.content - h.rect.w).max(0.0),
            h.snaps.clone(),
        );
        // Something under it scrolls up and down, or hears the wheel.
        let upright =
            wheel.is_some() || deepest(&c.hits, x, y, |h| !h.horizontal && overflows(h)).is_some();
        if fingers {
            let (sx, sy) = (horizontal.absolute as f32, vertical.absolute as f32);
            // Only its main direction counts.
            if sx == 0.0 || sx.abs() < sy.abs() {
                return false;
            }
            let at = self.catch(&key);
            self.pan = Some(Pan::new(&key, Source::Touchpad, at, max, &snaps, now));
            self.pan_by(sx, now);
            if horizontal.stop {
                self.settle_pan(now);
            }
            return true;
        }
        // A wheel tilted, or turned where nothing else scrolls.
        let a = match (clicks(horizontal), clicks(vertical) && !upright) {
            (true, _) => horizontal,
            (false, true) => vertical,
            (false, false) => return false,
        };
        let steps = match a.discrete {
            0 => {
                self.hwheel_rest += a.value120 as f32 / 120.0;
                let n = self.hwheel_rest.trunc();
                self.hwheel_rest -= n;
                n as i32
            }
            d => {
                self.hwheel_rest = 0.0;
                d
            }
        };
        if steps == 0 {
            return true;
        }
        // From where it is gliding to, so quick clicks add up, keeping
        // its speed.
        let at = self.offset(&key);
        let glide = (self.gliding.iter())
            .find(|(k, ..)| *k == key)
            .map(|(_, s, _)| (s.target as f32, s.velocity as f32));
        let (from, v) = glide.unwrap_or((at, 0.0));
        let to = match snaps.is_empty() {
            true => (from + steps as f32 * WHEEL_STEP).clamp(0.0, max),
            false => snap_step(&snaps, from, max, steps),
        };
        self.glide_to(&key, at, to, v);
        true
    }

    /// A press on a node with `drag` that has moved far enough: the drag,
    /// its press cancelled (no click, no pressed look). A file that isn't
    /// there isn't dragged.
    fn drag_motion(&mut self, kind: &PointerEventKind, x: f32, y: f32) -> Option<DragStart> {
        if !matches!(kind, PointerEventKind::Motion { .. }) {
            return None;
        }
        let (key, px, py, serial) = self.drag_press.as_ref()?;
        if !gesture::drags((*px, *py), (x, y), self.style.drag_threshold) {
            return None;
        }
        let (key, px, py, serial) = (key.clone(), *px, *py, *serial);
        self.drag_press = None;
        let c = self.content.as_ref()?;
        let rect = c.hits.iter().find(|h| h.key == key && h.drag)?.rect;
        let spec = (c.request.tree.walk().into_iter())
            .find(|n| n.key.as_ref() == Some(&key))
            .and_then(|n| n.drag.clone())?;
        if !spec.path.exists() {
            return None;
        }
        self.state.pressed = None;
        self.pressed_link = None;
        self.swipe = None;
        Some(DragStart {
            key,
            path: spec.path,
            notify: spec.notify,
            serial,
            hotspot: (px - rect.x, py - rect.y),
        })
    }

    /// Node `key`'s icon for a drag (`start`): the node as painted, at
    /// most `DRAG_ICON_MAX` big (shrunk on screen if it is bigger), with
    /// the pointer where the press went down on it.
    pub fn drag_icon(&self, start: &DragStart) -> Option<DragImage> {
        let c = self.content.as_ref()?;
        let img = c.pixels.as_ref()?;
        let rect = c.hits.iter().find(|h| h.key == start.key)?.rect;
        let s = self.scale.max(1) as f32;
        let x0 = ((rect.x * s).floor().max(0.0) as u32).min(img.width);
        let y0 = ((rect.y * s).floor().max(0.0) as u32).min(img.height);
        let x1 = (((rect.x + rect.w) * s).ceil().max(0.0) as u32).min(img.width);
        let y1 = (((rect.y + rect.h) * s).ceil().max(0.0) as u32).min(img.height);
        let image = crop(img, x0, y0, x1, y1)?;
        let (w, h) = (image.width as f32 / s, image.height as f32 / s);
        let k = (DRAG_ICON_MAX / w.max(h)).min(1.0);
        Some(DragImage {
            image,
            scale: self.scale.max(1),
            size: (
                (w * k).round().max(1.0) as i32,
                (h * k).round().max(1.0) as i32,
            ),
            hotspot: (
                (start.hotspot.0 * k).round() as i32,
                (start.hotspot.1 * k).round() as i32,
            ),
        })
    }

    /// A press on an input puts the caret there, and a drag from it
    /// selects; true if an input took the event.
    fn pointer_input(&mut self, kind: &PointerEventKind, x: f32, y: f32) -> bool {
        let Some(c) = self.content.as_ref() else {
            return false;
        };
        let on = (c.hits.iter().rev())
            .find(|h| h.press && h.rect.contains(x, y))
            .filter(|h| h.kind == "input" && h.enabled)
            .map(|h| (h.key.clone(), h.rect.x));
        let selecting = (self.selecting.as_ref())
            .and_then(|k| c.hits.iter().find(|h| &h.key == k && h.kind == "input"))
            .map(|h| (h.key.clone(), h.rect.x));
        match kind {
            PointerEventKind::Motion { .. } => match selecting {
                Some((key, left)) => {
                    self.drag_input(&key, x - left);
                    true
                }
                None => false,
            },
            PointerEventKind::Release {
                button: BTN_LEFT, ..
            } if self.selecting.is_some() => {
                self.selecting = None;
                true
            }
            PointerEventKind::Press {
                button: BTN_LEFT, ..
            } => match on {
                Some((key, left)) => {
                    self.state.pressed = None;
                    self.pressed_link = None;
                    self.swipe = None;
                    self.press_input(&key, x - left, false);
                    true
                }
                None => false,
            },
            _ => false,
        }
    }

    fn input(&mut self, kind: &PointerEventKind, x: f32, y: f32) -> Option<(String, PopupEvent)> {
        let c = self.content.as_ref()?;
        let hit = c.hits.iter().rev().find(|h| h.rect.contains(x, y));
        let press = c
            .hits
            .iter()
            .rev()
            .find(|h| h.press && h.rect.contains(x, y));
        let state = &mut self.state;
        state.hovered = hit.filter(|h| h.enabled).map(|h| h.key.clone());
        // Every tracked node under it, for what shows on hover; a flip on
        // its back that it is off turns back soon.
        let now = anim::now();
        state.inside = match kind {
            PointerEventKind::Leave { .. } => Vec::new(),
            _ => gesture::inside(&c.hits, x, y),
        };
        self.flips.track(&state.inside, now);
        match kind {
            PointerEventKind::Leave { .. } => {
                state.hovered = None;
                return None;
            }
            // A right press turns the flip under it over (or back).
            PointerEventKind::Press {
                button: BTN_RIGHT, ..
            } => {
                if let Some(key) = gesture::right_press(&c.hits, x, y) {
                    let turned = self.flips.toggle(&key, &self.tree, now);
                    self.turned.extend(turned);
                }
                return None;
            }
            PointerEventKind::Axis {
                horizontal,
                vertical,
                ..
            } => {
                // Up and down: the innermost area that scrolls that way
                // (sideways ones pan, `pan_axis`).
                let area = (c.hits.iter().rev())
                    .find(|h| h.kind == "scroll" && !h.horizontal && h.rect.contains(x, y));
                // A node with `on_scroll` hears the wheel sideways, and up
                // and down where no scroll area takes them: a notch (or
                // WHEEL_SWIPE of a touchpad's travel) at a time.
                let wheel = (c.hits.iter().rev()).find(|h| h.wheel && h.rect.contains(x, y));
                if let Some(h) = wheel {
                    let steps = |a: &AxisScroll| match (a.value120, a.discrete) {
                        (0, 0) => a.absolute as f32 / WHEEL_SWIPE,
                        (0, d) => d as f32,
                        (v, _) => v as f32 / 120.0,
                    };
                    let (sx, sy) = (steps(horizontal), steps(vertical));
                    // A touchpad is never quite straight: only its main
                    // direction counts.
                    let along = sx != 0.0 && sx.abs() >= sy.abs();
                    if along || area.is_none() {
                        let (s, ahead, back) = match along {
                            true => (sx, Swipe::Right, Swipe::Left),
                            false => (sy, Swipe::Down, Swipe::Up),
                        };
                        // Another node, the other way or turning around
                        // starts over.
                        let mut rest = match self.wheel_rest.take() {
                            Some((k, a, r)) if k == h.key && a == along && r * s >= 0.0 => r,
                            _ => 0.0,
                        };
                        rest += s;
                        let event = (rest.abs() >= 1.0 - 1e-4).then(|| {
                            let dir = if rest > 0.0 { ahead } else { back };
                            rest -= rest.signum();
                            (h.key.clone(), PopupEvent::Scroll(dir))
                        });
                        if horizontal.stop || vertical.stop {
                            rest = 0.0;
                        }
                        self.wheel_rest = Some((h.key.clone(), along, rest));
                        return event;
                    }
                }
                if let Some(h) = area {
                    let i = (state.scroll.iter())
                        .position(|(k, _)| k == &h.key)
                        .unwrap_or_else(|| {
                            state.scroll.push((h.key.clone(), 0.0));
                            state.scroll.len() - 1
                        });
                    let dy = if vertical.absolute != 0.0 {
                        vertical.absolute as f32
                    } else {
                        vertical.discrete as f32 * WHEEL_STEP
                    };
                    let max = (h.content - h.rect.h).max(0.0);
                    let at = state.scroll[i].1;
                    state.scroll[i].1 = match h.snaps.is_empty() {
                        true => (at + dy).clamp(0.0, max),
                        // A child at a time: a wheel's click each, or a
                        // swipe's SNAP_SWIPE of travel.
                        false => {
                            let steps = if vertical.discrete != 0 {
                                self.snap_rest = 0.0;
                                vertical.discrete
                            } else {
                                self.snap_rest += dy;
                                let n = (self.snap_rest / SNAP_SWIPE).trunc();
                                self.snap_rest -= n * SNAP_SWIPE;
                                n as i32
                            };
                            if vertical.stop {
                                self.snap_rest = 0.0;
                            }
                            // From where it is gliding to, so quick clicks
                            // add up; it glides there unless animations
                            // are off.
                            let gliding = self.gliding.iter().position(|(k, ..)| k == &h.key);
                            let from = gliding.map_or(at, |j| self.gliding[j].1.target as f32);
                            let to = snap_step(&h.snaps, from, max, steps);
                            match (self.style.animations, gliding) {
                                (false, _) => to,
                                (true, Some(j)) => {
                                    self.gliding[j].1.retarget(to as f64);
                                    at
                                }
                                (true, None) if (to - at).abs() >= 0.5 => {
                                    let mut s = Spring::new(at as f64, SNAP_RESPONSE);
                                    s.retarget(to as f64);
                                    self.gliding.push((h.key.clone(), s, anim::now()));
                                    at
                                }
                                (true, None) => to,
                            }
                        }
                    };
                }
                return None;
            }
            PointerEventKind::Press {
                button: BTN_LEFT,
                serial,
                ..
            } => {
                state.pressed = press
                    .filter(|h| {
                        h.enabled
                            && (h.kind != "button"
                                || button_enabled(&self.tree, &h.key, self.armed))
                    })
                    .map(|h| h.key.clone());
                self.pressed_link = press.and_then(|h| h.link.clone());
                // A press on a node that drags out may become a drag.
                self.drag_press =
                    (press.filter(|h| h.drag && h.enabled)).map(|h| (h.key.clone(), x, y, *serial));
                self.swipe = if press.is_some_and(|h| {
                    matches!(h.kind, "slider" | "toggle" | "link")
                        || h.drag
                        || (h.kind == "button" && (!h.swipe || !h.enabled))
                }) {
                    None
                } else {
                    c.hits
                        .iter()
                        .rev()
                        .find(|h| h.swipe && h.enabled && h.rect.contains(x, y))
                        .map(|h| (h.key.clone(), x, y))
                };
                self.last_change = None;
            }
            PointerEventKind::Release {
                button: BTN_LEFT, ..
            }
            | PointerEventKind::Enter { .. }
            | PointerEventKind::Motion { .. } => {}
            _ => return None,
        }
        let release = matches!(kind, PointerEventKind::Release { .. });
        if release {
            self.drag_press = None;
        }
        if release
            && let Some((swipe, sx, sy)) = self.swipe.take()
            && (x - sx).hypot(y - sy) >= ROW_SWIPE
        {
            state.pressed = None;
            self.pressed_link = None;
            return Some((swipe, PopupEvent::Swipe(Swipe::from_delta(x - sx, y - sy))));
        }
        let link = if release {
            self.pressed_link.take()
        } else {
            self.pressed_link.clone()
        };
        let key = match release {
            true => state.pressed.take(),
            false => state.pressed.clone(),
        }?;
        let h = c
            .hits
            .iter()
            .find(|h| h.key == key && h.enabled && h.press && h.link == link)?;
        let nodes = c.request.tree.walk();
        let n = nodes.into_iter().find(|n| n.key.as_ref() == Some(&key))?;
        let over = press.is_some_and(|h| h.key == key && h.link == link);
        if matches!(n.kind, Kind::Button { .. }) && !button_enabled(&self.tree, &key, self.armed) {
            return None;
        }
        if let Some(url) = link {
            return (release && over).then_some((key, PopupEvent::Link(url)));
        }
        let event = match n.kind {
            Kind::Slider { min, max, .. } => {
                let f = ((x - h.rect.x) / h.rect.w.max(1.0)).clamp(0.0, 1.0) as f64;
                let v = min + (max - min) * f;
                state.sliders.retain(|(k, _)| *k != key);
                if release {
                    PopupEvent::Commit(v)
                } else {
                    state.sliders.push((key.clone(), v));
                    let now = Instant::now();
                    if self.last_change.is_some_and(|t| now - t < CHANGE_EVERY) {
                        return None;
                    }
                    self.last_change = Some(now);
                    PopupEvent::Change(v)
                }
            }
            Kind::Toggle { value, .. } if release && over => PopupEvent::Toggle(!value),
            Kind::Input { .. } => return None,
            Kind::Button { .. } if release && over => {
                // On a flip, it may turn it: after the click, which the
                // plugin hears unless it only turns it.
                if let Some((flip, what)) = gesture::button_flip(h) {
                    let turned = match what {
                        FlipClick::Toggle => self.flips.toggle(&flip, &self.tree, now),
                        FlipClick::Front => self.flips.turn(&flip, false, &self.tree, now),
                    };
                    self.turned.extend(turned);
                }
                if !gesture::click_heard(h.flip, n.handlers.click) {
                    return None;
                }
                PopupEvent::Click
            }
            _ if release && over => PopupEvent::Click,
            _ => return None,
        };
        Some((key, event))
    }

    /// The state changed from `before`: repaint the tree if that shows
    /// in it, else only the live layers it touches. A canvas with `hover`
    /// eases there or back (its sheet plays from the next tick, which
    /// the tree's paint sets).
    fn repaint(&mut self, before: &ui::State) {
        if before.hovered != self.state.hovered {
            let now = anim::now();
            if let Some(k) = &before.hovered {
                self.player.set_hover(Some(k), false, now);
            }
            if let Some(k) = &self.state.hovered {
                self.player.set_hover(Some(k), true, now);
            }
        }
        let after = &self.state;
        let mut touched: Vec<Option<String>> = Vec::new();
        if before.hovered != after.hovered {
            touched.extend([before.hovered.clone(), after.hovered.clone()]);
        }
        if before.pressed != after.pressed {
            touched.extend([before.pressed.clone(), after.pressed.clone()]);
        }
        if before.sliders != after.sliders {
            let keys = before.sliders.iter().chain(&after.sliders);
            touched.extend(keys.map(|(k, _)| Some(k.clone())));
        }
        // A caret moving within its input repaints that; one going to
        // another input (or none) the tree, which leaves the focused one
        // out.
        let focus_key = |s: &ui::State| s.focus.as_ref().map(|c| c.key.clone());
        let refocused = focus_key(before) != focus_key(after);
        if before.focus != after.focus {
            touched.push(focus_key(after));
        }
        if before.inputs != after.inputs {
            let changed = (after.inputs.iter()).filter(|i| !before.inputs.contains(i));
            touched.extend(changed.map(|(k, _)| Some(k.clone())));
        }
        let lives: Vec<Option<String>> = (self.layers.iter())
            .flat_map(|l| &l.lives)
            .map(|l| l.key().map(str::to_owned))
            .collect();
        let whole = before.scroll != after.scroll
            || refocused
            || before.flips != after.flips
            || (self.reveals && before.inside != after.inside)
            || (touched.iter()).any(|k| k.is_some() && !lives.contains(k));
        if whole {
            // The live layers follow once it's in.
            return self.paint();
        }
        for (i, key) in lives.iter().enumerate() {
            if key.is_some() && touched.contains(key) {
                self.paint_live(i);
            }
        }
    }

    // -- drawing -------------------------------------------------------------

    /// Show it with its top left corner at `origin` on the parent, every
    /// rect passed through `xf` (a scale while it opens), with `alpha`.
    /// While anything moves (or after `want_frame`), asks for the
    /// parent's frame callback, or its own with `own_frames` (the next
    /// tick waits for it). The owner commits the parent, then calls
    /// `flush`.
    pub fn present(&mut self, origin: (f64, f64), xf: &dyn Fn(Rect) -> Rect, alpha: f64) {
        if self.layers.is_none() || self.content.is_none() {
            return;
        }
        let now = anim::now();
        let ask = !self.frozen && !self.pacer.waiting() && (self.probe || self.moves(now));
        // Asked now, or one is on its way.
        self.probe = false;
        let (Some(layers), Some(c)) = (&mut self.layers, &self.content) else {
            return;
        };
        if ask && self.own_frames {
            // Before its commit, which takes the request.
            let surface = layers.content.surface();
            surface.frame(&self.qh, FrameCallbackData(surface.clone()));
        }
        let (cx, cy) = origin;
        let tree = Rect::new(cx, cy, c.size.0, c.size.1);
        layers.content.present(Some(&c.buffer), xf(tree), alpha);
        let at = |r: ui::Rect| {
            Rect::new(
                (cx + r.x as f64).round(),
                (cy + r.y as f64).round(),
                (r.w as f64).round().max(1.0),
                (r.h as f64).round().max(1.0),
            )
        };
        for l in &mut layers.lives {
            l.sub.present(l.buffer.as_ref(), xf(at(l.part.rect)), alpha);
        }
        // The canvases' frames for now.
        for (i, sub) in layers.sheet_subs.iter_mut().enumerate() {
            let Some(l) = self.sheets.layers.get(i) else {
                sub.clear();
                continue;
            };
            let buffer = self.sheets.shown(i, &self.player, now);
            sub.present(buffer, xf(at(l.part.rect)), alpha);
        }
        if ask && !self.own_frames {
            let parent = layers.parent.clone();
            parent.frame(&self.qh, FrameCallbackData(parent.clone()));
        }
        if ask {
            self.pacer.drew();
        }
    }

    /// Hide its subsurfaces (the owner commits the parent).
    pub fn hide(&mut self) {
        if let Some(layers) = &mut self.layers {
            layers.content.clear();
            for l in &mut layers.lives {
                l.sub.clear();
            }
            for sub in &mut layers.sheet_subs {
                sub.clear();
            }
        }
    }

    /// The parent was committed: the buffers it no longer shows go.
    pub fn flush(&mut self) {
        for buffer in self.stale.drain(..) {
            if let Some(kept) = &mut self.kept {
                kept.remove(&buffer.id());
            }
            buffer.destroy();
        }
    }

    // -- pictures ------------------------------------------------------------

    /// Keep the pixels of the buffers painted from now on, for `shots`
    /// (wl-wallpaper's pictures of the desktop); they are the buffers'
    /// own memory, kept mapped.
    pub fn set_keep_pixels(&mut self, on: bool) {
        if on != self.kept.is_some() {
            self.kept = on.then(HashMap::new);
        }
    }

    /// What it shows now, bottom first: the painted tree, then its live
    /// layers and its canvases' frames as they are stacked. Only those
    /// whose pixels are kept (`set_keep_pixels`).
    pub fn shots(&self) -> Vec<Shot<'_>> {
        let (Some(kept), Some(c), Some(layers)) = (&self.kept, &self.content, &self.layers) else {
            return Vec::new();
        };
        let shot = |buffer: &WlBuffer, rect: Rect| {
            (kept.get(&buffer.id())).map(|(serial, pixels)| Shot {
                serial: *serial,
                rect,
                pixels,
            })
        };
        let at = |r: ui::Rect| {
            Rect::new(
                (r.x as f64).round(),
                (r.y as f64).round(),
                (r.w as f64).round().max(1.0),
                (r.h as f64).round().max(1.0),
            )
        };
        let mut out: Vec<Shot> = shot(&c.buffer, Rect::new(0.0, 0.0, c.size.0, c.size.1))
            .into_iter()
            .collect();
        let now = anim::now();
        let lives = (layers.lives.iter())
            .filter_map(|l| Some((l.part.index, l.buffer.as_ref()?, l.part.rect)));
        let sheets = (self.sheets.layers.iter().enumerate()).filter_map(|(i, l)| {
            let buffer = self.sheets.shown(i, &self.player, now)?;
            Some((l.part.index, buffer, l.part.rect))
        });
        let mut above: Vec<_> = lives.chain(sheets).collect();
        above.sort_by_key(|(index, ..)| *index);
        out.extend(above.into_iter().filter_map(|(_, b, r)| shot(b, at(r))));
        out
    }
}

impl<P: Program> Drop for TreeView<P> {
    fn drop(&mut self) {
        // The subsurfaces go first.
        self.detach();
        self.stale.extend(self.sheets.drain());
        if let Some(c) = self.content.take() {
            self.stale.push(c.buffer);
        }
        self.flush();
    }
}

/// The kept pixels of a view's buffers, and their serials, by buffer.
type KeptMap = HashMap<ObjectId, (u64, cache::Kept)>;

/// A buffer of `img`, its pixels kept in `kept` if that is on.
fn new_buffer<P: Program>(
    g: &Globals,
    qh: &QueueHandle<Shell<P>>,
    kept: &mut Option<KeptMap>,
    img: &Image,
) -> std::io::Result<WlBuffer> {
    let Some(kept) = kept else {
        return cache::shm_buffer(g, img, qh);
    };
    let (buffer, pixels) = cache::shm_buffer_kept(g, img, qh)?;
    kept.insert(buffer.id(), (next_tag(), pixels));
    Ok(buffer)
}

fn button_enabled(tree: &ui::Node, key: &str, armed: bool) -> bool {
    tree.walk().into_iter().any(|n| {
        n.key.as_deref() == Some(key)
            && matches!(n.kind, Kind::Button { enabled: true, armed: waits, .. } if !waits || armed)
    })
}

/// The innermost hit at (`x`, `y`) that is `f`: its index (hits are in
/// tree order, so one in another comes after it).
fn deepest(hits: &[ui::Hit], x: f32, y: f32, f: impl Fn(&ui::Hit) -> bool) -> Option<usize> {
    (hits.iter().enumerate().rev())
        .find(|(_, h)| h.rect.contains(x, y) && f(h))
        .map(|(i, _)| i)
}

/// Whether `h` is a scroll area with more than it shows, its way.
fn overflows(h: &ui::Hit) -> bool {
    h.kind == "scroll"
        && match h.horizontal {
            true => h.content > h.rect.w + 0.5,
            false => h.content > h.rect.h,
        }
}

fn shortcut_matches(s: &str, sym: Keysym, mods: Modifiers) -> bool {
    if sym == Keysym::NoSymbol {
        return false;
    }
    let mut parts = s.split('+');
    let Some(name) = parts.next_back() else {
        return false;
    };
    let (mut ctrl, mut shift) = (false, false);
    for modifier in parts {
        match modifier {
            "Ctrl" if !ctrl => ctrl = true,
            "Shift" if !shift => shift = true,
            _ => return false,
        }
    }
    if mods.ctrl != ctrl
        || mods.shift != shift
        || mods.alt
        || mods.logo
        || name.is_empty()
        || name.contains('\0')
    {
        return false;
    }
    let sym = if sym == Keysym::ISO_Left_Tab && shift {
        Keysym::Tab
    } else {
        sym
    };
    xkbcommon::xkb::keysym_get_name(sym).eq_ignore_ascii_case(name)
        || xkbcommon::xkb::keysym_from_name(name, xkbcommon::xkb::KEYSYM_NO_FLAGS) == sym
}

/// Whether `tree` has an input that takes text.
pub fn takes_text(tree: &ui::Node) -> bool {
    (tree.walk().into_iter()).any(|n| matches!(n.kind, Kind::Input { enabled: true, .. }))
}

/// The pixels of `img` from (`x0`, `y0`) to (`x1`, `y1`), exclusive;
/// None if that is empty.
fn crop(img: &Image, x0: u32, y0: u32, x1: u32, y1: u32) -> Option<Image> {
    let (x1, y1) = (x1.min(img.width), y1.min(img.height));
    if x0 >= x1 || y0 >= y1 {
        return None;
    }
    let (w, h) = (x1 - x0, y1 - y0);
    let stride = img.width as usize * 4;
    let mut data = Vec::with_capacity((w * h * 4) as usize);
    for y in y0..y1 {
        let from = y as usize * stride + x0 as usize * 4;
        data.extend_from_slice(img.data.get(from..from + w as usize * 4)?);
    }
    Some(Image {
        width: w,
        height: h,
        data,
    })
}

/// `n` with its buttons disabled.
pub fn disarm(n: &ui::Node) -> ui::Node {
    let mut n = n.clone();
    fn go(n: &mut ui::Node) {
        if let Kind::Button {
            enabled,
            armed: true,
            ..
        } = &mut n.kind
        {
            *enabled = false;
        }
        n.children.iter_mut().for_each(go);
    }
    go(&mut n);
    n
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seek(w: f32, rate: f64) -> ui::LivePart {
        ui::LivePart {
            index: 0,
            rect: ui::Rect {
                x: 0.0,
                y: 0.0,
                w,
                h: 10.0,
            },
            alpha: 1.0,
            node: ui::Node::new(Kind::Slider {
                value: 0.0,
                min: 0.0,
                max: 200.0,
                enabled: true,
                live: Some(ui::Live { rate, at: 0.0 }),
                transition: 0.0,
            }),
        }
    }

    #[test]
    fn live_layers_repaint_as_often_as_they_move_a_pixel() {
        // A 200 s track over 200 px: once a second, twice at scale 2.
        assert_eq!(interval(&seek(200.0, 1.0), 1), Some(1.0));
        assert_eq!(interval(&seek(200.0, 1.0), 2), Some(0.5));
        // Never faster than 30 times a second, and paused is still.
        assert_eq!(interval(&seek(200.0, 1000.0), 1), Some(LIVE_FASTEST));
        assert_eq!(interval(&seek(200.0, 0.0), 1), None);
        // Not live: not a layer that moves.
        let mut still = seek(200.0, 1.0);
        still.node.kind = Kind::Progress {
            vertical: false,
            value: 0.0,
            max: 1.0,
            live: None,
            indeterminate: false,
            transition: 0.0,
        };
        assert_eq!(interval(&still, 1), None);
    }

    #[test]
    fn values_replace_the_typed_text_only_when_they_are_news() {
        let mut t = Typed {
            key: "note".into(),
            given: String::new(),
            field: Field::new(""),
            sent: Vec::new(),
        };
        // Typing; `on_change` hears "Bu", then "Buy".
        t.field.insert("Buy");
        t.sent = vec!["Bu".into(), "Buy".into()];
        t.field.insert(" st");
        // A redraw with the old value (a timer) changes nothing.
        t.give("");
        assert_eq!(t.field.text, "Buy st");
        // The plugin keeps its draft: an echo, even a late one.
        t.give("Bu");
        assert_eq!((t.field.text.as_str(), t.sent.len()), ("Buy st", 1));
        t.give("Buy");
        assert_eq!(t.field.text, "Buy st");
        assert!(t.sent.is_empty());
        // Its own value replaces the text: cleared after a submit.
        t.give("");
        assert_eq!((t.field.text.as_str(), t.field.caret), ("", 0));
        t.give("Hello");
        assert_eq!((t.field.text.as_str(), t.field.caret), ("Hello", 5));
    }

    #[test]
    fn disarming_disables_only_buttons_that_take_part() {
        let button = |armed| {
            ui::Node::new(Kind::Button {
                variant: ui::ButtonVariant::Filled,
                enabled: true,
                selected: false,
                tooltip: None,
                armed,
                shortcut: None,
            })
        };
        let tree = ui::Node::new(Kind::Col).with_children(vec![
            button(true),
            ui::Node::new(Kind::Row).with_children(vec![
                button(true),
                button(false),
                ui::Node::text("x"),
            ]),
        ]);
        let off = disarm(&tree);
        let enabled: Vec<bool> = (off.walk().into_iter())
            .filter_map(|n| match n.kind {
                Kind::Button { enabled, .. } => Some(enabled),
                _ => None,
            })
            .collect();
        assert_eq!(enabled, [false, false, true]);
        assert_eq!(off.count(), tree.count());
    }

    #[test]
    fn shortcuts_match_the_xkb_key_and_exact_modifiers() {
        let none = Modifiers::default();
        let ctrl = Modifiers { ctrl: true, ..none };
        let shift = Modifiers {
            shift: true,
            ..none
        };
        assert!(shortcut_matches("Return", Keysym::Return, none));
        assert!(!shortcut_matches("Return", Keysym::Return, ctrl));
        assert!(shortcut_matches("Ctrl+Return", Keysym::Return, ctrl));
        assert!(shortcut_matches("Shift+a", Keysym::A, shift));
        assert!(shortcut_matches("Shift+Tab", Keysym::ISO_Left_Tab, shift));
        assert!(!shortcut_matches("Ctrl+Ctrl+Return", Keysym::Return, ctrl));
        assert!(!shortcut_matches("NotAKey", Keysym::NoSymbol, none));
    }
}
