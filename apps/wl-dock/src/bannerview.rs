//! Banners on screen: the stack of cards rising out of a dock.
//!
//! One layer surface per output that shows them (layer `overlay`, no
//! keyboard), over the whole output and transparent; its input region is
//! the cards only. Each banner is a card: the popup's background and
//! shadow in nine slices (`shapes::place_card`, so it can be any size),
//! and the plugin's tree on it (`wl_shell_ui::tree::TreeView`), all subsurfaces.
//!
//! The cards stack above the dock's panel (beside a side dock), newest
//! nearest it; with more waiting, a `+N` badge sits past the last one. On
//! a hidden dock they rise from the screen edge, and while an area shows
//! they move out of its way. A card slides out of the dock and fades in
//! on a spring, the others move up to make room; closing slides it back
//! down into the dock. Hovering a card shows a `×` at its corner, which
//! dismisses it; so does a swipe away from the dock (or along it, for a
//! bottom dock) past a third of its width. A swipe that falls short
//! springs back.
//!
//! Beside a side dock, `[banners] align` places the stack along the
//! panel (its top, middle or bottom) as `[osd] align` does the OSD's
//! slot. There a card comes and goes as the OSD does: in its place,
//! sliding in from the dock's edge and back as it fades, while the
//! others spring to keep the stack aligned.
//!
//! What the stack shows comes from banners.rs (`sync`); a timeout pauses
//! while the pointer is on its card (the owner asks `hovered`). A card
//! that times out may show a countdown: a thin bar along its bottom that
//! shrinks from both ends toward the middle as its time runs, and stops
//! while it is paused.
//!
//! An OSD (`kind = 'osd'`) has a slot of its own: the first in the
//! stack's column, centered above a bottom dock or aligned alongside
//! a side dock. While it shows, the stack starts past it and springs back when
//! it goes. One card is the slot: a new OSD takes it over (its tree
//! changes, its height springs to the new one's), so it never moves while
//! it is replaced or updated. It slides in 12 px from the dock and fades out
//! where it is. It has no `×`, swipe, countdown or `+N`, and it is in the
//! input region only if its tree takes the pointer (`has_hits`).

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use smithay_client_toolkit::compositor::{FrameCallbackData, Region};
use smithay_client_toolkit::seat::pointer::{BTN_LEFT, PointerEvent, PointerEventKind};
use smithay_client_toolkit::shell::WaylandSurface;
use smithay_client_toolkit::shell::wlr_layer::{
    Anchor as Edges, KeyboardInteractivity, Layer, LayerSurface,
};
use wayland_client::QueueHandle;
use wayland_client::protocol::{wl_buffer::WlBuffer, wl_output::WlOutput, wl_surface::WlSurface};
use wayland_protocols::wp::viewporter::client::wp_viewport::WpViewport;

use wl_shell_core::globals::{Globals, Ignore};
use wl_shell_core::{Core, FrameClock, Shell};
use wl_shell_lua::channel::{PopupEvent, Swipe};
use wl_shell_render::shadow;
use wl_shell_render::ui::{self, Kind, ThemeColor};
use wl_shell_render::worker::Assets;
use wl_shell_ui::cache::{self, Cache};
use wl_shell_ui::shapes::{self, ShapeKey};
use wl_shell_ui::{IRect, Rect, Spring, Sub};

use crate::app::WlDock;
use crate::banners::{BannerId, Timer};
use crate::config::{Position, SideAlign};
use crate::view::DockPlace;
use wl_shell_ui::tree::{self as treeview, TreeStyle};

type Qh = QueueHandle<Shell<WlDock>>;
type TreeView = treeview::TreeView<WlDock>;

/// Between the cards, and between the stack and the dock (or the edge).
const GAP: f64 = 10.0;
/// How far an OSD slides in from the dock.
const SLIDE: f64 = 12.0;
/// Around the tree on its card.
const PAD: f64 = 12.0;
/// The tallest a banner's tree is laid out.
const MAX_H: f32 = 420.0;
/// A swipe past this much of the card's width dismisses it.
const SWIPE: f64 = 0.33;
/// A press that moves this far is a swipe.
const DRAG: f64 = 6.0;
/// The `×`'s inset from the card's corner.
const CLOSE_INSET: f64 = 6.0;
/// The countdown bar's thickness, and its distance from the card's
/// bottom.
const BAR_H: f64 = 2.0;
const BAR_INSET: f64 = 5.0;

/// How the banners look, from the dock's style and `[banners]`.
#[derive(Clone, Debug, PartialEq)]
pub struct BannerStyle {
    pub width: f64,
    /// Where the stack sits along a side dock's panel (`[banners] align`).
    pub align: SideAlign,
    /// An OSD's width (`[osd] width`).
    pub osd_width: f64,
    pub osd_length: f64,
    pub osd_align: SideAlign,
    pub background: u32,
    pub radius: f64,
    pub shadow: Option<shadow::Settings>,
    pub theme: Arc<ui::Theme>,
    pub animations: bool,
    /// The springs', ms.
    pub response: f64,
}

/// A banner to show: its tree, and its time if it counts down.
pub type Shown = (BannerId, Arc<ui::Node>, Option<Timer>);

/// What happened on the banners, for the plugins.
#[derive(Debug, PartialEq)]
pub enum BannerInput {
    None,
    /// Node `key` of a banner's tree.
    Event(BannerId, String, PopupEvent),
    /// The user dismissed it (its `×`, or a swipe).
    Dismiss(BannerId),
}

struct Card {
    id: BannerId,
    /// The OSD's slot, not a card in the stack.
    osd: bool,
    vertical: bool,
    tree: TreeView,
    bg: [Sub; 9],
    /// The countdown, and its time (None: it shows none).
    bar: Sub,
    timer: Option<Timer>,
    /// How far its near edge is from where the stack starts.
    pos: Spring,
    /// 0: in the dock, 1: out.
    presence: Spring,
    /// Placed once its tree was first painted.
    placed: bool,
    /// An OSD's height as drawn, which springs to its tree's.
    size: Spring,
    leaving: bool,
    /// Where a swipe took it, and how much of that is left as it springs
    /// back (1: all).
    swipe: (f64, f64),
    back: Spring,
    /// Dismissed by a swipe: it fades where it is.
    swiped: bool,
    /// As drawn, and where its tree is.
    rect: Rect,
    origin: (f64, f64),
}

impl Card {
    fn height(&self) -> f64 {
        self.tree.size().map_or(0.0, |(_, h)| h + 2.0 * PAD)
    }

    /// Its height as drawn.
    fn drawn_height(&self) -> f64 {
        match self.osd && self.placed {
            true => self.size.value,
            false => self.height(),
        }
    }

    /// It takes the pointer: any card, an OSD whose tree has handlers.
    fn takes_pointer(&self) -> bool {
        !self.osd || self.tree.has_hits()
    }

    fn offset(&self) -> (f64, f64) {
        let k = if self.swiped { 1.0 } else { self.back.value };
        (self.swipe.0 * k, self.swipe.1 * k)
    }
}

/// A press on a card.
struct Press {
    id: BannerId,
    at: (f64, f64),
    on_close: bool,
    locked: bool,
    swiping: bool,
}

pub struct BannerView {
    // Field order is drop order: children before their parent surface.
    cards: Vec<Card>,
    /// The `+N` past the stack, and the `×` over the hovered card.
    more: Option<(usize, TreeView)>,
    close: TreeView,
    layer: LayerSurface,
    viewport: WpViewport,
    transparent: WlBuffer,
    /// The countdown's color.
    bar_color: Option<WlBuffer>,
    no_input: Region,
    g: Rc<Globals>,
    qh: Qh,
    assets: Rc<Assets>,
    cache: Rc<RefCell<Cache>>,

    /// The output it is on: given, or once the compositor says.
    pub output: Option<WlOutput>,
    /// Tells it from the next one (for its trees' timer).
    pub id: u64,
    style: BannerStyle,
    anchor: Option<DockPlace>,
    /// An area's rect on this surface, to stay out of.
    avoid: Option<Rect>,
    size: (f64, f64),
    scale: i32,
    configured: bool,
    input: Vec<IRect>,
    hovered: Option<BannerId>,
    close_at: Option<Rect>,
    pressed: Option<Press>,
    frame_pending: bool,
    clock: FrameClock,
}

impl BannerView {
    /// The banners' surface on `output` (None: the compositor puts it on
    /// the focused one), mapped transparent.
    pub fn new(
        core: &Core<WlDock>,
        assets: Rc<Assets>,
        cache: Rc<RefCell<Cache>>,
        output: Option<&WlOutput>,
        style: BannerStyle,
    ) -> Result<Self, String> {
        let g = core.g.clone();
        let qh = core.qh.clone();
        let transparent = cache::color_buffer(&g, 0, &qh).map_err(|e| e.to_string())?;
        let bar_color = cache::color_buffer(&g, style.theme.get(ThemeColor::Muted), &qh).ok();
        let no_input = Region::new(&g.compositor).map_err(|e| e.to_string())?;
        let surface = g.compositor.create_surface(&qh);
        let viewport = g.viewporter.get_viewport(&surface, &qh, Ignore);
        let layer = (g.layer_shell).create_layer_surface(
            &qh,
            surface,
            Layer::Overlay,
            Some("wl-dock-banners"),
            output,
        );
        layer.set_anchor(Edges::TOP | Edges::BOTTOM | Edges::LEFT | Edges::RIGHT);
        layer.set_exclusive_zone(-1);
        layer.set_keyboard_interactivity(KeyboardInteractivity::None);
        (layer.wl_surface()).set_input_region(Some(no_input.wl_region()));
        layer.commit();
        let mut close = TreeView::new(
            g.clone(),
            assets.clone(),
            &qh,
            Arc::new(badge("×")),
            tree_style(&style, (64.0, 64.0)),
            1,
        )?;
        close.attach(layer.wl_surface());
        Ok(Self {
            cards: Vec::new(),
            more: None,
            close,
            layer,
            viewport,
            transparent,
            bar_color,
            no_input,
            g,
            qh,
            assets,
            cache,
            output: output.cloned(),
            id: treeview::next_tag(),
            style,
            anchor: None,
            avoid: None,
            size: (0.0, 0.0),
            scale: 1,
            configured: false,
            input: Vec::new(),
            hovered: None,
            close_at: None,
            pressed: None,
            frame_pending: false,
            clock: FrameClock::default(),
        })
    }

    pub fn surface(&self) -> &WlSurface {
        self.layer.wl_surface()
    }

    pub fn is(&self, layer: &LayerSurface) -> bool {
        self.layer.wl_surface() == layer.wl_surface()
    }

    /// Nothing shows or leaves: it can go.
    pub fn gone(&self) -> bool {
        self.cards.is_empty()
    }

    /// The banner the pointer is on.
    pub fn hovered(&self) -> Option<&BannerId> {
        self.hovered.as_ref()
    }

    pub fn configure(&mut self, width: u32, height: u32) {
        let first = !self.configured;
        self.configured = true;
        self.size = (width as f64, height as f64);
        if width > 0 && height > 0 {
            self.viewport.set_destination(width as i32, height as i32);
        }
        if first {
            let surface = self.layer.wl_surface();
            surface.attach(Some(&self.transparent), 0, 0);
            surface.damage_buffer(0, 0, i32::MAX, i32::MAX);
        }
        self.kick();
        self.render();
    }

    pub fn set_scale(&mut self, scale: i32) {
        let scale = scale.max(1);
        if scale == self.scale {
            return;
        }
        self.scale = scale;
        for c in &mut self.cards {
            c.tree.set_scale(scale);
        }
        if let Some((_, more)) = &mut self.more {
            more.set_scale(scale);
        }
        self.close.set_scale(scale);
        self.kick();
    }

    /// Where the dock it rises out of is (None: no dock; from the bottom
    /// edge), and an area to stay out of (on this surface).
    pub fn set_place(&mut self, anchor: Option<DockPlace>, avoid: Option<Rect>) {
        if (anchor, avoid) != (self.anchor, self.avoid) {
            self.anchor = anchor;
            self.avoid = avoid;
            self.kick();
        }
    }

    /// The banners to show, nearest the dock first (with the time of
    /// those that count down), how many wait, and the OSD. New ones come
    /// out of the dock; those no longer shown go back. A new OSD takes
    /// over the slot's card.
    pub fn sync(
        &mut self,
        shown: &[Shown],
        waiting: usize,
        osd: Option<(BannerId, Arc<ui::Node>)>,
    ) {
        for (id, tree, timer) in shown {
            match (self.cards.iter_mut()).find(|c| !c.osd && c.id == *id && !c.leaving) {
                Some(c) => {
                    c.tree.set_tree(tree.clone());
                    c.timer = *timer;
                }
                None => {
                    if let Some(card) = self.card(id, tree, *timer, false) {
                        self.cards.push(card);
                    }
                }
            }
        }
        if let Some((id, tree)) = &osd {
            let mut tree = tree.clone();
            let vertical = tree
                .walk()
                .iter()
                .any(|n| matches!(n.kind, Kind::Progress { vertical: true, .. }));
            if vertical {
                Arc::make_mut(&mut tree).layout.height =
                    Some(ui::Length::Px((self.style.osd_length - 2.0 * PAD) as f32));
            }
            match self.cards.iter_mut().find(|c| c.osd && !c.leaving) {
                Some(c) => {
                    if self.hovered.as_ref() == Some(&c.id) {
                        self.hovered = Some(id.clone());
                    }
                    c.id = id.clone();
                    c.vertical = vertical;
                    c.tree.set_tree(tree);
                }
                None => {
                    if let Some(mut card) = self.card(id, &tree, None, true) {
                        card.vertical = vertical;
                        self.cards.push(card);
                    }
                }
            }
        }
        let now = Instant::now();
        let animations = self.style.animations;
        let side_motion = self.side_motion();
        for c in self.cards.iter_mut().filter(|c| !c.leaving) {
            if c.osd {
                if osd.as_ref().is_some_and(|(id, _)| *id == c.id) {
                    continue;
                }
                // It fades where it is.
                c.leaving = true;
                c.tree.freeze();
                match animations {
                    true => c.presence.retarget(0.0),
                    false => c.presence.snap(0.0),
                }
            } else if !shown.iter().any(|(id, ..)| *id == c.id) {
                c.leaving = true;
                c.tree.freeze();
                c.timer = c.timer.map(|t| t.stopped(now));
                c.presence.retarget(0.0);
                // Back into the dock: down the column, or (beside a side
                // dock, see `side_motion`) toward its edge as it fades.
                if !c.swiped && !side_motion {
                    c.pos.retarget(-(c.height() + GAP));
                }
            }
        }
        // Shown in that order.
        let order =
            |c: &Card| (shown.iter()).position(|(id, ..)| *id == c.id && !c.leaving && !c.osd);
        self.cards.sort_by_key(|c| order(c).unwrap_or(usize::MAX));
        self.set_more(waiting);
        // The `×` stays on top of the cards.
        self.close.detach();
        self.close.attach(self.layer.wl_surface());
        self.kick();
    }

    /// A new card (or the OSD's) for banner `id`, its tree attached.
    fn card(
        &self,
        id: &BannerId,
        tree: &Arc<ui::Node>,
        timer: Option<Timer>,
        osd: bool,
    ) -> Option<Card> {
        let mut max = self.tree_max(self.width(osd));
        if osd {
            max.1 = max.1.max((self.style.osd_length - 2.0 * PAD) as f32);
        }
        let style = tree_style(&self.style, max);
        let tree = TreeView::new(
            self.g.clone(),
            self.assets.clone(),
            &self.qh,
            tree.clone(),
            style,
            self.scale,
        )
        .ok()?;
        let parent = self.layer.wl_surface().clone();
        let sub = || Sub::new(&self.g, &parent, &self.no_input, &self.qh);
        let bg = std::array::from_fn(|_| sub());
        let bar = sub();
        let spring = || Spring::new(0.0, self.style.response);
        let mut card = Card {
            id: id.clone(),
            osd,
            vertical: false,
            tree,
            bg,
            bar,
            timer,
            pos: spring(),
            presence: spring(),
            placed: false,
            size: spring(),
            leaving: false,
            swipe: (0.0, 0.0),
            back: spring(),
            swiped: false,
            rect: Rect::default(),
            origin: (0.0, 0.0),
        };
        card.tree.attach(&parent);
        Some(card)
    }

    /// A card's width, or the OSD's.
    fn width(&self, osd: bool) -> f64 {
        match osd {
            true => self.style.osd_width,
            false => self.style.width,
        }
    }

    /// The shown banners' times changed (one paused or runs again).
    pub fn set_timers(&mut self, timers: &[(BannerId, Option<Timer>)]) {
        for c in self.cards.iter_mut().filter(|c| !c.leaving && !c.osd) {
            if let Some((_, t)) = timers.iter().find(|(id, _)| *id == c.id) {
                c.timer = *t;
            }
        }
        self.kick();
    }

    fn tree_max(&self, width: f64) -> (f32, f32) {
        (((width - 2.0 * PAD).max(40.0)) as f32, MAX_H)
    }

    fn set_more(&mut self, waiting: usize) {
        if waiting == 0 {
            self.more = None;
            return;
        }
        if self.more.as_ref().is_some_and(|(n, _)| *n == waiting) {
            return;
        }
        let tree = Arc::new(badge(&format!("+{waiting}")));
        match &mut self.more {
            Some((n, t)) => {
                *n = waiting;
                t.set_tree(tree);
            }
            None => {
                let style = tree_style(&self.style, (200.0, 64.0));
                if let Ok(mut t) = TreeView::new(
                    self.g.clone(),
                    self.assets.clone(),
                    &self.qh,
                    tree,
                    style,
                    self.scale,
                ) {
                    t.attach(self.layer.wl_surface());
                    self.more = Some((waiting, t));
                }
            }
        }
    }

    // -- the worker ----------------------------------------------------------

    /// A painted tree arrived; true if it is one of these.
    pub fn ui_ready(&mut self, tag: u64, request: &ui::Request, r: &ui::Rendered) -> bool {
        let trees = (self.cards.iter_mut().map(|c| &mut c.tree))
            .chain(self.more.as_mut().map(|(_, t)| t))
            .chain([&mut self.close]);
        let mut found = None;
        for t in trees {
            if let Some(whole) = t.ui_ready(tag, request, r) {
                found = Some(whole);
                break;
            }
        }
        match found {
            Some(true) => self.kick(),
            Some(false) => self.render(),
            None => return false,
        }
        true
    }

    pub fn sheet_ready(&mut self, tag: u64, sheet: &ui::Sheet) -> bool {
        let ours = (self.cards.iter_mut()).any(|c| c.tree.sheet_ready(tag, sheet));
        if ours {
            self.render();
        }
        ours
    }

    pub fn image_arrived(&mut self, src: &str) {
        for c in &mut self.cards {
            c.tree.image_arrived(src);
        }
    }

    /// When the trees' live layers are due again.
    pub fn tick_due(&mut self) -> Option<Duration> {
        (self.cards.iter_mut())
            .filter_map(|c| c.tree.tick_due())
            .min()
    }

    pub fn tick(&mut self) {
        for c in &mut self.cards {
            c.tree.tick();
        }
        self.render();
    }

    // -- placing -------------------------------------------------------------

    /// Where the stack starts, on this surface: (the line it rises from,
    /// across the dock; the middle of the column, along it). For a bottom
    /// dock: a y and an x; for a side dock: an x and the bottom of the
    /// column.
    fn base(&self) -> (Position, f64, f64) {
        let (w, h) = self.size;
        let width = self.style.width;
        let Some(a) = self.anchor else {
            return (Position::Bottom, h - GAP, w / 2.0);
        };
        let panel = a.on_output(a.panel, self.size);
        match a.position {
            Position::Bottom => {
                let line = if a.shown { panel.y - GAP } else { h - GAP };
                let mut mid = panel.x + panel.w / 2.0;
                // Out of an area's way.
                if let Some(r) = self.avoid
                    && mid + width / 2.0 > r.x
                    && mid - width / 2.0 < r.right()
                {
                    mid = match r.right() + GAP + width <= w {
                        true => r.right() + GAP + width / 2.0,
                        false => r.x - GAP - width / 2.0,
                    };
                }
                let mid = mid.clamp(width / 2.0 + GAP, (w - width / 2.0 - GAP).max(width / 2.0));
                (Position::Bottom, line, mid)
            }
            Position::Left => {
                let mut line = if a.shown { panel.right() + GAP } else { GAP };
                if let Some(r) = self.avoid
                    && r.x < line + width
                {
                    line = line.max(r.right() + GAP);
                }
                (Position::Left, line, panel.bottom())
            }
            Position::Right => {
                let mut line = if a.shown { panel.x - GAP } else { w - GAP };
                if let Some(r) = self.avoid
                    && r.right() > line - width
                {
                    line = line.min(r.x - GAP);
                }
                (Position::Right, line, panel.bottom())
            }
        }
    }

    /// A card `w` by `h` whose near edge is `pos` from where the stack
    /// starts. Beside a side dock it lines up with the panel's side; on
    /// a bottom dock, it is centered on the stack's middle.
    fn rect_at(&self, pos: f64, w: f64, h: f64) -> Rect {
        match self.base() {
            (Position::Bottom, line, mid) => Rect::new(mid - w / 2.0, line - pos - h, w, h),
            (Position::Left, line, bottom) => Rect::new(line, bottom - pos - h, w, h),
            (Position::Right, line, bottom) => Rect::new(line - w, bottom - pos - h, w, h),
        }
    }

    /// Beside a side dock, cards come and go as the OSD does: in their
    /// place, sliding in from the dock's edge, rather than rising up the
    /// column.
    fn side_motion(&self) -> bool {
        self.anchor.is_some_and(|a| a.position != Position::Bottom)
    }

    /// Point the OSD at its slot and the cards at their places in the
    /// stack, which starts past the OSD. Without an OSD, beside a side
    /// dock, the stack as a whole is aligned on the panel (`[banners]
    /// align`).
    fn layout(&mut self) {
        // Not on an output yet (the compositor puts it on the focused
        // one): its dock, and so where the cards go, isn't known. Placed
        // now, they would start as if from a bottom dock and spring over
        // once it is; they wait, unseen, instead.
        if self.output.is_none() {
            return;
        }
        let animations = self.style.animations;
        let side_motion = self.side_motion();
        let side = self
            .anchor
            .filter(|a| a.position != Position::Bottom)
            .map(|a| a.on_output(a.panel, self.size));
        let mut down = false;
        let mut at = 0.0;
        let mut slotted = false;
        if let Some(c) = self.cards.iter_mut().find(|c| c.osd && !c.leaving) {
            let h = c.height();
            if h > 0.0 {
                let slot = side.map_or(0.0, |panel| {
                    down = self.style.osd_align == SideAlign::Start;
                    slot_offset(panel, h, self.size.1, self.style.osd_align)
                });
                if !c.placed {
                    // The entrance follows the dock edge, not the stack axis.
                    c.placed = true;
                    c.size.snap(h);
                    c.pos.snap(slot);
                    match animations {
                        true => c.presence.retarget(1.0),
                        false => c.presence.snap(1.0),
                    }
                }
                if animations {
                    c.pos.retarget(slot);
                } else {
                    c.pos.snap(slot);
                }
                match animations {
                    true => c.size.retarget(h),
                    false => c.size.snap(h),
                }
                at = if down { slot - GAP } else { slot + h + GAP };
                slotted = true;
            }
        }
        if !slotted && let Some(panel) = side {
            let (n, sum) = (self.cards.iter())
                .filter(|c| !c.leaving && !c.osd)
                .map(Card::height)
                .filter(|&h| h > 0.0)
                .fold((0, 0.0), |(n, sum), h| (n + 1, sum + h));
            if n > 0 {
                let total = sum + GAP * (n - 1) as f64;
                at = slot_offset(panel, total, self.size.1, self.style.align);
            }
        }
        for c in self.cards.iter_mut().filter(|c| !c.leaving && !c.osd) {
            let h = c.height();
            if h <= 0.0 {
                continue;
            }
            if down {
                at -= h;
            }
            if !c.placed {
                c.placed = true;
                match side_motion {
                    // In its place, sliding in from the dock's edge.
                    true => c.pos.snap(at),
                    // Out of the dock.
                    false => c.pos.snap(-(h + GAP)),
                }
                c.presence.retarget(1.0);
            }
            if animations {
                c.pos.retarget(at);
            } else {
                c.pos.snap(at);
                c.presence.snap(1.0);
            }
            at += if down { -GAP } else { h + GAP };
        }
    }

    // -- input ---------------------------------------------------------------

    fn card_at(&self, x: f64, y: f64) -> Option<usize> {
        (self.cards.iter())
            .rposition(|c| !c.leaving && c.placed && c.takes_pointer() && c.rect.contains(x, y))
    }

    /// (`x`, `y`) on card `i`'s tree.
    fn local(&self, i: usize, x: f64, y: f64) -> (f32, f32) {
        let (ox, oy) = self.cards[i].origin;
        ((x - ox) as f32, (y - oy) as f32)
    }

    /// Which way a swipe may go, for (dx, dy) as dragged.
    fn swipe_of(&self, (dx, dy): (f64, f64)) -> (f64, f64) {
        match self.base().0 {
            Position::Bottom => (dx, dy.min(0.0)),
            Position::Left => (dx.max(0.0), 0.0),
            Position::Right => (dx.min(0.0), 0.0),
        }
    }

    fn swiped_far(&self, (dx, dy): (f64, f64), h: f64) -> bool {
        dx.abs() > SWIPE * self.style.width || dy.abs() > 0.6 * h.max(1.0)
    }

    /// A pointer event on the surface: what it means for the plugins.
    pub fn pointer(&mut self, e: &PointerEvent) -> BannerInput {
        let (x, y) = e.position;
        let over = self.card_at(x, y);
        // The hovered card's tree hears the pointer leave it.
        let hovered = over.map(|i| self.cards[i].id.clone());
        let swiping = self.pressed.as_ref().is_some_and(|p| p.swiping);
        if hovered != self.hovered && !swiping {
            if let Some(i) =
                (self.hovered.as_ref()).and_then(|h| self.cards.iter().position(|c| c.id == *h))
            {
                let leave = PointerEventKind::Leave { serial: 0 };
                self.cards[i].tree.pointer(&leave, -1.0, -1.0);
            }
            self.hovered = hovered;
            self.kick();
        }
        let on_close = self.close_at.is_some_and(|r| r.contains(x, y));
        match e.kind {
            PointerEventKind::Leave { .. } => {
                if !swiping {
                    self.hovered = None;
                    self.kick();
                }
                BannerInput::None
            }
            PointerEventKind::Press { button, .. } => {
                let Some(i) = over else {
                    return BannerInput::None;
                };
                if button != BTN_LEFT {
                    // A right press turns a flip under it.
                    let (lx, ly) = self.local(i, x, y);
                    self.cards[i].tree.pointer(&e.kind, lx, ly);
                    return BannerInput::None;
                }
                let (lx, ly) = self.local(i, x, y);
                // An OSD is never swiped, and has no `×`.
                let osd = self.cards[i].osd;
                let on_close = on_close && !osd;
                let locked = osd || self.cards[i].tree.locks_swipe(lx, ly);
                if !on_close
                    && let Some((key, ev)) = (self.cards[i].tree.pointer(&e.kind, lx, ly))
                        .and_then(treeview::TreeOutput::event)
                {
                    self.pressed = Some(Press {
                        id: self.cards[i].id.clone(),
                        at: (x, y),
                        locked,
                        on_close,
                        swiping: false,
                    });
                    return BannerInput::Event(self.cards[i].id.clone(), key, ev);
                }
                self.pressed = Some(Press {
                    id: self.cards[i].id.clone(),
                    at: (x, y),
                    locked,
                    on_close,
                    swiping: false,
                });
                BannerInput::None
            }
            PointerEventKind::Motion { .. } | PointerEventKind::Enter { .. } => {
                if let Some(p) = &mut self.pressed
                    && !p.locked
                    && !p.on_close
                {
                    let d = (x - p.at.0, y - p.at.1);
                    if !p.swiping && d.0.hypot(d.1) >= DRAG {
                        p.swiping = true;
                    }
                    if p.swiping {
                        let id = p.id.clone();
                        let swipe = self.swipe_of(d);
                        if let Some(c) = self.cards.iter_mut().find(|c| c.id == id) {
                            c.swipe = swipe;
                            c.back.snap(1.0);
                        }
                        self.kick();
                        return BannerInput::None;
                    }
                }
                if let Some(i) = over {
                    let (lx, ly) = self.local(i, x, y);
                    if let Some((key, ev)) = (self.cards[i].tree.pointer(&e.kind, lx, ly))
                        .and_then(treeview::TreeOutput::event)
                    {
                        return BannerInput::Event(self.cards[i].id.clone(), key, ev);
                    }
                }
                BannerInput::None
            }
            PointerEventKind::Release { button, .. } if button == BTN_LEFT => {
                let Some(p) = self.pressed.take() else {
                    return BannerInput::None;
                };
                let Some(i) = self.cards.iter().position(|c| c.id == p.id && !c.leaving) else {
                    return BannerInput::None;
                };
                if p.swiping {
                    let far = {
                        let c = &self.cards[i];
                        self.swiped_far(c.swipe, c.height())
                    };
                    let c = &mut self.cards[i];
                    if far {
                        c.swiped = true;
                        if let Some((key, ev)) = c
                            .tree
                            .banner_swipe(Swipe::from_delta(c.swipe.0 as f32, c.swipe.1 as f32))
                        {
                            c.swiped = false;
                            c.back.retarget(0.0);
                            self.kick();
                            return BannerInput::Event(p.id, key, ev);
                        }
                        return BannerInput::Dismiss(p.id);
                    }
                    c.tree.cancel_press();
                    c.back.retarget(0.0);
                    self.kick();
                    return BannerInput::None;
                }
                if p.on_close && on_close {
                    return BannerInput::Dismiss(p.id);
                }
                if !p.on_close {
                    let (lx, ly) = self.local(i, x, y);
                    if let Some((key, ev)) = (self.cards[i].tree.pointer(&e.kind, lx, ly))
                        .and_then(treeview::TreeOutput::event)
                    {
                        return BannerInput::Event(p.id, key, ev);
                    }
                }
                BannerInput::None
            }
            PointerEventKind::Axis { .. } => {
                if let Some(i) = over {
                    let (lx, ly) = self.local(i, x, y);
                    self.cards[i].tree.pointer(&e.kind, lx, ly);
                }
                BannerInput::None
            }
            _ => BannerInput::None,
        }
    }

    // -- frames --------------------------------------------------------------

    pub fn kick(&mut self) {
        if !self.configured || self.frame_pending {
            return;
        }
        self.clock.start();
        self.request_frame();
        self.layer.commit();
    }

    fn request_frame(&mut self) {
        let surface = self.layer.wl_surface();
        surface.frame(&self.qh, FrameCallbackData(surface.clone()));
        self.frame_pending = true;
    }

    fn moving(&self) -> bool {
        (self.cards.iter()).any(|c| {
            !c.pos.settled()
                || !c.presence.settled()
                || !c.size.settled()
                || (!c.swiped && !c.back.settled())
                || (c.placed && c.timer.is_some_and(|t| t.running()))
        })
    }

    /// A frame callback on its surface: advance the springs and draw.
    pub fn frame_done(&mut self, time: u32) {
        for c in &mut self.cards {
            c.tree.frame_done();
        }
        if !self.frame_pending {
            return;
        }
        self.frame_pending = false;
        let dt = self.clock.tick(time);
        for c in &mut self.cards {
            c.pos.advance(dt);
            c.presence.advance(dt);
            c.size.advance(dt);
            c.back.advance(dt);
        }
        // Those that went back into the dock (or faded) are gone.
        self.cards
            .retain(|c| !(c.leaving && c.presence.settled() && c.presence.value <= 0.0));
        if !self.moving() {
            self.clock.stop();
        }
        self.render();
    }

    fn gate(&self, a: f64) -> f64 {
        let a = a.clamp(0.0, 1.0);
        match self.g.alpha_modifier {
            Some(_) => a,
            None if a >= 0.5 => 1.0,
            None => 0.0,
        }
    }

    /// Draw the cards where they are now, and commit.
    pub fn render(&mut self) {
        if !self.configured || self.size.0 <= 0.0 {
            return;
        }
        self.layout();
        let scale = self.scale as f64;
        let radius = self.style.radius.max(1.0).round();
        let side = 2.0 * radius + 4.0;
        let shape = self.cache.borrow_mut().shape(
            &self.g,
            ShapeKey::Panel {
                w: side as i32,
                h: side as i32,
                radius: radius as i32,
                color: self.style.background,
                shadow: self.style.shadow,
                scale: self.scale,
            },
            &self.qh,
        );
        let mut input = Vec::new();
        let mut close_at = None;
        let down = self.style.osd_align == SideAlign::Start
            && self.anchor.is_some_and(|a| a.position != Position::Bottom)
            && self.cards.iter().any(|c| c.osd && !c.leaving && c.placed);
        let mut far: Option<f64> = None;
        let now = Instant::now();
        let side_motion = self.side_motion();
        for i in 0..self.cards.len() {
            let (pos, h, full, w, presence, offset, placed) = {
                let c = &self.cards[i];
                (
                    c.pos.value,
                    c.drawn_height(),
                    c.height(),
                    if c.vertical {
                        c.tree
                            .size()
                            .map_or(self.style.osd_width, |(w, _)| w + 2.0 * PAD)
                    } else {
                        self.width(c.osd)
                    },
                    c.presence.value,
                    c.offset(),
                    c.placed,
                )
            };
            if !placed || h <= 0.0 {
                continue;
            }
            let mut base = self.rect_at(pos, w, h);
            // An OSD slides in from the dock's edge, and fades where it is.
            // Beside a side dock, cards slide in and back out that way.
            let c = &self.cards[i];
            let slides = match c.osd {
                true => !c.leaving,
                false => side_motion && !c.swiped,
            };
            if slides {
                let edge = self.anchor.map_or(Position::Bottom, |a| a.position);
                let (dx, dy) = entrance_offset(edge, presence);
                base.x += dx;
                base.y += dy;
            }
            let rect = Rect::new(base.x + offset.0, base.y + offset.1, base.w, base.h);
            // A swiped card fades as it goes.
            let away = (offset.0.abs() / w).max(offset.1.abs() / h.max(1.0));
            let alpha = self.gate(presence * (1.0 - away).clamp(0.2, 1.0));
            let c = &mut self.cards[i];
            c.rect = rect;
            shapes::place_card(&mut c.bg, shape.as_ref(), rect, (side, side), scale, alpha);
            // Its tree in the middle, while an OSD's height springs.
            c.origin = (rect.x + PAD, rect.y + (h - full) / 2.0 + PAD);
            c.tree.present(c.origin, &|r| r, alpha);
            // The countdown, in the bottom padding: what is left of its
            // time, shrinking toward the middle.
            let bar = c.timer.filter(|_| !c.osd).and_then(|t| {
                let inset = radius.max(PAD);
                let full = rect.w - 2.0 * inset;
                let w = full * t.fraction(now);
                let y = rect.bottom() - BAR_INSET - BAR_H;
                (w >= 1.0).then(|| Rect::new(rect.x + inset + (full - w) / 2.0, y, w, BAR_H))
            });
            match bar {
                Some(r) => c.bar.present(self.bar_color.as_ref(), r, alpha),
                None => c.bar.clear(),
            }
            if !c.leaving {
                far = Some(if down {
                    far.unwrap_or(pos).min(pos - GAP)
                } else {
                    far.unwrap_or(pos).max(pos + h + GAP)
                });
                if c.takes_pointer() {
                    input.push(IRect::round(rect));
                }
                if !c.osd
                    && self.hovered.as_ref() == Some(&c.id)
                    && self.pressed.as_ref().is_none_or(|p| !p.swiping)
                {
                    close_at = Some(rect);
                }
            }
        }
        // The `+N` past the stack.
        if let Some((_, more)) = &self.more
            && let Some((w, h)) = more.size()
        {
            let pos = far.unwrap_or_default() - if down { h } else { 0.0 };
            let r = self.rect_at(pos, self.style.width, h);
            let at = (r.x + (r.w - w) / 2.0, r.y);
            let alpha = self.gate(1.0);
            if let Some((_, more)) = &mut self.more {
                more.present(at, &|r| r, alpha);
            }
        }
        // The `×` at the hovered card's corner.
        self.close_at = None;
        match (close_at, self.close.size()) {
            (Some(card), Some((w, h))) => {
                let at = (card.right() - w - CLOSE_INSET, card.y + CLOSE_INSET);
                self.close_at = Some(Rect::new(at.0, at.1, w, h));
                self.close.present(at, &|r| r, 1.0);
            }
            _ => self.close.hide(),
        }
        if input != self.input {
            if let Ok(region) = Region::new(&self.g.compositor) {
                for r in &input {
                    region.add(r.x, r.y, r.w, r.h);
                }
                (self.layer.wl_surface()).set_input_region(Some(region.wl_region()));
            }
            self.input = input;
        }
        if self.moving() && !self.frame_pending {
            self.request_frame();
        }
        self.layer.commit();
        for c in &mut self.cards {
            c.tree.flush();
        }
        if let Some((_, more)) = &mut self.more {
            more.flush();
        }
        self.close.flush();
    }
}

fn entrance_offset(edge: Position, presence: f64) -> (f64, f64) {
    let distance = SLIDE * (1.0 - presence);
    match edge {
        Position::Left => (-distance, 0.0),
        Position::Right => (distance, 0.0),
        Position::Bottom => (0.0, distance),
    }
}

/// Distance up from the panel's bottom to the OSD's bottom edge.
fn slot_offset(panel: Rect, height: f64, screen: f64, align: SideAlign) -> f64 {
    let top = match align {
        SideAlign::Start => panel.y,
        SideAlign::Center => panel.y + (panel.h - height) / 2.0,
        SideAlign::End => panel.bottom() - height,
    };
    panel.bottom() - top.clamp(GAP, (screen - height - GAP).max(GAP)) - height
}

impl Drop for BannerView {
    fn drop(&mut self) {
        // The cards' subsurfaces go before the surface.
        self.cards.clear();
        self.more = None;
        self.close.detach();
        self.transparent.destroy();
        if let Some(b) = &self.bar_color {
            b.destroy();
        }
    }
}

/// What a banner's tree is painted with.
fn tree_style(style: &BannerStyle, max: (f32, f32)) -> TreeStyle {
    TreeStyle {
        theme: style.theme.clone(),
        app: None,
        radius: 0.0,
        max,
        animations: style.animations,
        initially_armed: true,
        glass: None,
        // It drags nothing out (yet).
        drag_threshold: 6.0,
    }
}

/// A small pill with `text` (the `+N`, the `×`).
pub fn badge(text: &str) -> ui::Node {
    ui::Node::new(Kind::Box {
        variant: Some(ui::BoxVariant::Badge),
    })
    .with_children(vec![ui::Node::text(text)])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn osd_enters_from_the_dock_edge() {
        assert_eq!(entrance_offset(Position::Left, 0.0), (-SLIDE, 0.0));
        assert_eq!(entrance_offset(Position::Right, 0.0), (SLIDE, 0.0));
        assert_eq!(entrance_offset(Position::Bottom, 0.0), (0.0, SLIDE));
        for edge in [Position::Left, Position::Right, Position::Bottom] {
            assert_eq!(entrance_offset(edge, 1.0), (0.0, 0.0));
        }
    }

    #[test]
    fn side_slot_aligns_to_panel_and_stays_on_screen() {
        let panel = Rect::new(0.0, 100.0, 60.0, 600.0);
        let top = |align| panel.bottom() - slot_offset(panel, 260.0, 900.0, align) - 260.0;
        assert_eq!(top(SideAlign::Start), 100.0);
        assert_eq!(top(SideAlign::Center), 270.0);
        assert_eq!(top(SideAlign::End), 440.0);
        let short = Rect::new(0.0, 0.0, 60.0, 100.0);
        assert_eq!(
            slot_offset(short, 260.0, 900.0, SideAlign::Center),
            -160.0 - GAP
        );
    }

    #[test]
    fn badges() {
        let b = badge("+3");
        assert_eq!(b.count(), 2);
        assert!(matches!(&b.children[0].kind, Kind::Text { text, .. } if text == "+3"));
    }
}
