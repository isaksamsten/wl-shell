//! An area on screen: the dock's panel grown into a surface that shows a
//! plugin's tree.
//!
//! A layer surface over the whole output (layer `overlay`), made like the
//! launcher's: created without an output, so the compositor puts it on
//! the focused one, and mapped transparent. Once `wl_surface.enter` says
//! which output that is, the dock there hands over its panel (`attach`
//! with a `Handover`): the panel (drawn here from then on, in its color,
//! cross-fading to the area's) springs to the area's rect, as wide as
//! the tree (at most `max-width` of the output) and as tall (at most
//! `max-height`), while the dock's icons shrink into it. From a bottom
//! dock it grows up from the panel's rest place, centered on it; from a
//! side dock it grows out from its edge, centered on it the other way.
//! The tree fades in as it settles. Closing runs it backwards and the
//! dock takes its panel back.
//!
//! A dock that can't hand over (it is taken over already), or none,
//! hands nothing over: the area grows out of the plugin's item (or the
//! bottom edge) as a bubble beside the dock, as a widget's popup does,
//! and fades.
//!
//! The panel and the area are drawn in nine slices (`shapes::place_card`)
//! so they can be any size; the tree is a `TreeView`.
//!
//! A panel (`kind = 'panel'`) takes the keyboard while it is open, and
//! takes every click on the output: one outside it closes it. A prompt
//! never grabs: the keyboard comes on demand (a click on it) or with
//! `focus` (`wl-dock area --focus`), and only its own rect takes clicks.
//! A prompt's buttons are disarmed for `arm` after it settles: painted
//! disabled, taking no clicks, so a click meant for something else
//! doesn't land on Allow. Its inputs take keys while it has the keyboard
//! (`set_keyboard`, `key`).

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use smithay_client_toolkit::compositor::{FrameCallbackData, Region};
use smithay_client_toolkit::seat::keyboard::{KeyEvent, Keysym, Modifiers};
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
use wl_shell_lua::AreaKind;
use wl_shell_lua::channel::PopupEvent;
use wl_shell_render::shadow;
use wl_shell_render::ui::{self, Kind};
use wl_shell_render::worker::Assets;
use wl_shell_ui::cache::{self, Cache};
use wl_shell_ui::shapes::{self, ShapeKey};
use wl_shell_ui::{IRect, Rect, Spring, Sub};

use crate::app::WlDock;
use crate::areas::AreaId;
use crate::config::Position;
use crate::view::{DockPlace, Handover};
use wl_shell_ui::tree::{self as treeview, TreeKey, TreeStyle};

type Qh = QueueHandle<Shell<WlDock>>;
type TreeView = treeview::TreeView<WlDock>;

/// Around the tree.
const PAD: f64 = 14.0;
/// The narrowest an area is.
const MIN_W: f64 = 200.0;
/// Between a side dock (or the edge) and the area.
const GAP: f64 = 10.0;
/// What a bubble grows from, of its size.
const BUBBLE_FROM: f64 = 0.85;

/// How areas look, from the dock's style and `[area]`.
#[derive(Clone, Debug, PartialEq)]
pub struct AreaStyle {
    pub background: u32,
    pub radius: f64,
    pub shadow: Option<shadow::Settings>,
    /// The dock panel's color, radius and shadow.
    pub panel: (u32, u32, Option<shadow::Settings>),
    pub theme: Arc<ui::Theme>,
    pub animations: bool,
    /// The springs', ms.
    pub response: f64,
    /// Of the output.
    pub max_width: f64,
    pub max_height: f64,
    pub arm: Duration,
}

/// What happened on the area.
#[derive(Debug, PartialEq)]
pub enum AreaInput {
    None,
    /// Node `key` of its tree.
    Event(String, PopupEvent),
    /// A click outside a panel: it closes.
    Dismiss,
}

/// Where it comes from.
#[derive(Clone, Copy, Debug)]
enum Origin {
    /// The dock's panel (on this surface), handed over, from the dock at
    /// `position`.
    Panel {
        from: Rect,
        rest: Rect,
        position: Position,
    },
    /// Beside a side dock, out of the plugin's item (on this surface).
    Side {
        position: Position,
        item: Rect,
        dock: Rect,
    },
    /// The bottom edge, without a dock.
    Edge,
}

pub struct AreaView {
    // Field order is drop order: children before their parent surface.
    tree: TreeView,
    card: [Sub; 9],
    panel: [Sub; 9],
    layer: LayerSurface,
    viewport: WpViewport,
    transparent: WlBuffer,
    no_input: Region,
    g: Rc<Globals>,
    qh: Qh,
    cache: Rc<RefCell<Cache>>,

    pub id: AreaId,
    pub kind: AreaKind,
    /// Tells it from the next one (for its tree's timer).
    pub serial: u64,
    style: AreaStyle,
    output: Option<WlOutput>,
    origin: Option<Origin>,
    size: (f64, f64),
    scale: i32,
    configured: bool,
    /// 0: at its origin, 1: open.
    open: Spring,
    closing: bool,
    /// The rect it springs from when its size changes while open, and
    /// how far it got (0 to 1).
    resize: Option<(Rect, Spring)>,
    /// The rect as last placed for the tree's size.
    target: Option<Rect>,
    /// As drawn.
    rect: Rect,
    /// A prompt's buttons take clicks from then on (None: not yet
    /// settled).
    armed_at: Option<Instant>,
    armed: bool,
    /// A timer is set for arming.
    arm_timer: bool,
    input: Option<IRect>,
    frame_pending: bool,
    clock: FrameClock,
}

impl AreaView {
    /// The area `id` (`kind`) with `tree`, its surface mapped transparent
    /// on the focused output.
    pub fn new(
        core: &Core<WlDock>,
        assets: Rc<Assets>,
        cache: Rc<RefCell<Cache>>,
        id: AreaId,
        kind: AreaKind,
        tree: Arc<ui::Node>,
        style: AreaStyle,
    ) -> Result<Self, String> {
        let g = core.g.clone();
        let qh = core.qh.clone();
        let transparent = cache::color_buffer(&g, 0, &qh).map_err(|e| e.to_string())?;
        let no_input = Region::new(&g.compositor).map_err(|e| e.to_string())?;
        let surface = g.compositor.create_surface(&qh);
        let viewport = g.viewporter.get_viewport(&surface, &qh, Ignore);
        let layer = (g.layer_shell).create_layer_surface(
            &qh,
            surface,
            Layer::Overlay,
            Some("wl-dock-area"),
            None,
        );
        layer.set_anchor(Edges::TOP | Edges::BOTTOM | Edges::LEFT | Edges::RIGHT);
        layer.set_exclusive_zone(-1);
        layer.set_keyboard_interactivity(match kind {
            AreaKind::Panel => KeyboardInteractivity::Exclusive,
            AreaKind::Prompt => KeyboardInteractivity::OnDemand,
        });
        (layer.wl_surface()).set_input_region(Some(no_input.wl_region()));
        let parent = layer.wl_surface().clone();
        let sub = || Sub::new(&g, &parent, &no_input, &qh);
        let panel = std::array::from_fn(|_| sub());
        let card = std::array::from_fn(|_| sub());
        layer.commit();
        // A prompt is disarmed until it settled and `arm` went by.
        let armed = kind == AreaKind::Panel || style.arm.is_zero();
        let tree_style = TreeStyle {
            theme: style.theme.clone(),
            app: None,
            radius: 0.0,
            // Until the output's size is known.
            max: (640.0, 620.0),
            animations: style.animations,
            initially_armed: armed,
            glass: None,
            // It drags nothing out (yet).
            drag_threshold: 6.0,
        };
        let mut tree = TreeView::new(g.clone(), assets, &qh, tree, tree_style, 1)?;
        tree.attach(&parent);
        Ok(Self {
            tree,
            card,
            panel,
            layer,
            viewport,
            transparent,
            no_input,
            g,
            qh,
            cache,
            id,
            kind,
            serial: treeview::next_tag(),
            open: Spring::new(0.0, style.response),
            style,
            output: None,
            origin: None,
            size: (0.0, 0.0),
            scale: 1,
            configured: false,
            closing: false,
            resize: None,
            target: None,
            rect: Rect::default(),
            armed_at: None,
            armed,
            arm_timer: false,
            input: None,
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

    /// The output it is on, once attached.
    pub fn output(&self) -> Option<&WlOutput> {
        self.output.as_ref()
    }

    /// Whether a dock handed its panel over.
    pub fn handed_over(&self) -> bool {
        matches!(self.origin, Some(Origin::Panel { .. }))
    }

    pub fn closing(&self) -> bool {
        self.closing
    }

    /// Closed and back where it came from: it can go.
    pub fn gone(&self) -> bool {
        self.closing && (self.open.settled() || self.origin.is_none() || self.target.is_none())
    }

    /// Its rect on its surface while it shows (for banners to stay out
    /// of).
    pub fn rect(&self) -> Option<Rect> {
        (!self.closing && self.target.is_some()).then_some(self.rect)
    }

    pub fn configure(&mut self, width: u32, height: u32) {
        let first = !self.configured;
        self.configured = true;
        let (dx, dy) = (width as f64 - self.size.0, height as f64 - self.size.1);
        self.size = (width as f64, height as f64);
        // What came from the dock is anchored to its edge (some
        // compositors send `enter` before the first configure).
        if let Some(Origin::Panel {
            from,
            rest,
            position,
        }) = &mut self.origin
        {
            let (dx, dy) = match position {
                Position::Bottom => (0.0, dy),
                Position::Left => (0.0, 0.0),
                Position::Right => (dx, 0.0),
            };
            for r in [from, rest] {
                r.x += dx;
                r.y += dy;
            }
        }
        if width > 0 && height > 0 {
            self.viewport.set_destination(width as i32, height as i32);
        }
        if first {
            let surface = self.layer.wl_surface();
            surface.attach(Some(&self.transparent), 0, 0);
            surface.damage_buffer(0, 0, i32::MAX, i32::MAX);
        }
        self.relayout();
        self.kick();
    }

    pub fn set_scale(&mut self, scale: i32) {
        let scale = scale.max(1);
        if scale != self.scale {
            self.scale = scale;
            self.tree.set_scale(scale);
            self.kick();
        }
    }

    /// The dock on `output` takes it over: it grows out of the dock's
    /// panel (`handover`), else out of the plugin's `item` beside the
    /// dock at `anchor` (on the dock's surface), else out of the bottom
    /// edge.
    pub fn attach(
        &mut self,
        output: WlOutput,
        scale: i32,
        handover: Option<Handover>,
        anchor: Option<DockPlace>,
        item: Option<Rect>,
    ) {
        self.output = Some(output);
        self.scale = scale.max(1);
        self.tree.set_scale(self.scale);
        let size = self.size;
        self.origin = Some(match (handover, anchor) {
            (Some(h), _) => Origin::Panel {
                from: h.on_output(h.panel, size),
                rest: h.on_output(h.rest, size),
                position: h.position,
            },
            (None, Some(a)) if a.position != Position::Bottom => {
                let dock = a.panel;
                let item = item.unwrap_or(dock);
                // On this surface: as the dock's, along its edge.
                let shift = |r: Rect| match a.position {
                    Position::Right => Rect::new(r.x + self.size.0 - a.size.0, r.y, r.w, r.h),
                    _ => r,
                };
                Origin::Side {
                    position: a.position,
                    item: shift(item),
                    dock: shift(dock),
                }
            }
            _ => Origin::Edge,
        });
        self.open = Spring::new(0.0, self.style.response);
        self.relayout();
        self.kick();
    }

    /// The plugin drew a new tree.
    pub fn set_tree(&mut self, tree: Arc<ui::Node>) {
        if !self.closing {
            self.tree.set_tree(tree);
        }
    }

    pub fn image_arrived(&mut self, src: &str) {
        self.tree.image_arrived(src);
    }

    /// Run it back into where it came from: the dock's panel now at
    /// `back` (on the dock's surface), if it was handed over. It gives up
    /// the keyboard and input at once.
    pub fn close(&mut self, back: Option<Handover>) {
        if self.closing {
            return;
        }
        self.closing = true;
        self.tree.freeze();
        self.layer
            .set_keyboard_interactivity(KeyboardInteractivity::None);
        (self.layer.wl_surface()).set_input_region(Some(self.no_input.wl_region()));
        self.input = None;
        if let (Some(Origin::Panel { from, .. }), Some(back)) = (&mut self.origin, back) {
            *from = back.on_output(back.panel, self.size);
        }
        // From where it is now.
        self.target = self.target.map(|_| self.rect);
        self.resize = None;
        self.open.retarget(0.0);
        self.layer.commit();
        self.kick();
    }

    /// Take the keyboard (`wl-dock area --focus`): a prompt's shortcuts
    /// work from now on.
    pub fn focus(&mut self) {
        if !self.closing && self.kind == AreaKind::Prompt {
            self.layer
                .set_keyboard_interactivity(KeyboardInteractivity::Exclusive);
            self.layer.commit();
        }
    }

    // -- placing -------------------------------------------------------------

    /// The rect for the tree's size now, from where it comes.
    fn place(&self) -> Option<Rect> {
        let origin = self.origin?;
        let (tw, th) = self.tree.size()?;
        let (sw, sh) = self.size;
        if sw <= 0.0 || sh <= 0.0 {
            return None;
        }
        let w = (tw + 2.0 * PAD)
            .max(MIN_W)
            .min(self.style.max_width * sw)
            .round();
        let h = (th + 2.0 * PAD).min(self.style.max_height * sh).round();
        let clamp_x = |x: f64| x.clamp(GAP, (sw - GAP - w).max(GAP));
        let clamp_y = |y: f64| y.clamp(GAP, (sh - GAP - h).max(GAP));
        Some(match origin {
            // Out of the dock's rest place, centered on it: up from a
            // bottom dock (its bottom on the panel's), out from a side
            // dock (its outer edge on the panel's).
            Origin::Panel { rest, position, .. } => {
                let (cx, cy) = rest.center();
                match position {
                    Position::Bottom => {
                        Rect::new(clamp_x(cx - w / 2.0), clamp_y(rest.bottom() - h), w, h)
                    }
                    Position::Left => Rect::new(clamp_x(rest.x), clamp_y(cy - h / 2.0), w, h),
                    Position::Right => {
                        Rect::new(clamp_x(rest.right() - w), clamp_y(cy - h / 2.0), w, h)
                    }
                }
            }
            Origin::Side {
                position,
                item,
                dock,
            } => {
                let (_, cy) = item.center();
                let x = match position {
                    Position::Right => dock.x - GAP - w,
                    _ => dock.right() + GAP,
                };
                Rect::new(clamp_x(x), clamp_y(cy - h / 2.0), w, h)
            }
            Origin::Edge => Rect::new(clamp_x((sw - w) / 2.0), clamp_y(sh - GAP - h), w, h),
        })
    }

    /// The tree's size or the surface's changed: the area moves there.
    fn relayout(&mut self) {
        if self.closing {
            return;
        }
        let max = (
            ((self.style.max_width * self.size.0 - 2.0 * PAD).max(80.0)) as f32,
            ((self.style.max_height * self.size.1 - 2.0 * PAD).max(60.0)) as f32,
        );
        if self.size.0 > 0.0 {
            self.tree.set_max(max);
        }
        let Some(to) = self.place() else { return };
        match self.target {
            None => {
                // The first time: it opens.
                self.target = Some(to);
                self.open.retarget(1.0);
            }
            Some(old) if old != to => {
                let mut t = Spring::new(0.0, self.style.response);
                t.retarget(1.0);
                self.resize = Some((self.rect, t));
                self.target = Some(to);
            }
            Some(_) => {}
        }
    }

    /// Where it comes from (and goes back to).
    fn origin_rect(&self, to: Rect) -> Rect {
        match self.origin {
            Some(Origin::Panel { from, .. }) => from,
            _ => to.scaled_center(BUBBLE_FROM),
        }
    }

    // -- the worker ----------------------------------------------------------

    /// A painted tree arrived; true if it is this area's.
    pub fn ui_ready(&mut self, tag: u64, request: &ui::Request, r: &ui::Rendered) -> bool {
        match self.tree.ui_ready(tag, request, r) {
            None => false,
            Some(whole) => {
                if whole {
                    self.relayout();
                    self.kick();
                } else {
                    self.render();
                }
                true
            }
        }
    }

    pub fn sheet_ready(&mut self, tag: u64, sheet: &ui::Sheet) -> bool {
        let ours = self.tree.sheet_ready(tag, sheet);
        if ours {
            self.render();
        }
        ours
    }

    /// When its tree's live layers are due again, or its buttons arm.
    pub fn tick_due(&mut self) -> Option<Duration> {
        let arm = (self.armed_at)
            .filter(|_| !self.armed && !self.arm_timer)
            .map(|at| at.saturating_duration_since(Instant::now()));
        self.arm_timer |= arm.is_some();
        let tree = self.tree.tick_due();
        arm.into_iter().chain(tree).min()
    }

    /// The timer; returns what the tree tells the plugin.
    pub fn tick(&mut self) -> Vec<(String, PopupEvent)> {
        self.arm_timer = false;
        if !self.armed && self.armed_at.is_some_and(|at| at <= Instant::now()) {
            self.armed = true;
            self.tree.set_armed(true);
        }
        self.tree.tick();
        self.render();
        self.tree.take_events()
    }

    /// What keys told the plugin since the last call.
    pub fn take_events(&mut self) -> Vec<(String, PopupEvent)> {
        self.tree.take_events()
    }

    /// Its surface got or lost the keyboard.
    pub fn set_keyboard(&mut self, keyboard: bool) {
        self.tree.set_keyboard(keyboard && !self.closing);
    }

    /// A key, while it has the keyboard: its focused input's, if it takes
    /// it.
    pub fn key(&mut self, event: &KeyEvent, mods: Modifiers) -> TreeKey {
        if self.closing || self.target.is_none() {
            return TreeKey::Ignored;
        }
        self.tree.key(event, mods)
    }

    /// The clipboard's text, for its focused input.
    pub fn paste(&mut self, text: &str) {
        if !self.closing {
            self.tree.paste(text);
        }
    }

    // -- input ---------------------------------------------------------------

    /// A shortcut from the keyboard, once this surface has focus.
    pub fn shortcut(&self, sym: Keysym, mods: Modifiers) -> Option<(String, PopupEvent)> {
        if self.closing || self.target.is_none() {
            return None;
        }
        self.tree.shortcut(sym, mods)
    }

    /// A pointer event on the surface.
    pub fn pointer(&mut self, e: &PointerEvent) -> AreaInput {
        if self.closing || self.target.is_none() {
            return AreaInput::None;
        }
        let (x, y) = e.position;
        let r = self.rect;
        if !r.contains(x, y)
            && self.kind == AreaKind::Panel
            && matches!(
                e.kind,
                PointerEventKind::Press {
                    button: BTN_LEFT,
                    ..
                }
            )
        {
            return AreaInput::Dismiss;
        }
        let (lx, ly) = ((x - r.x - PAD) as f32, (y - r.y - PAD) as f32);
        match self
            .tree
            .pointer(&e.kind, lx, ly)
            .and_then(treeview::TreeOutput::event)
        {
            Some((key, ev)) => AreaInput::Event(key, ev),
            None => AreaInput::None,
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
        !self.open.settled() || self.resize.as_ref().is_some_and(|(_, t)| !t.settled())
    }

    pub fn frame_done(&mut self, time: u32) {
        self.tree.frame_done();
        if !self.frame_pending {
            return;
        }
        self.frame_pending = false;
        let dt = self.clock.tick(time);
        self.open.advance(dt);
        if let Some((_, t)) = &mut self.resize {
            t.advance(dt);
            if t.settled() {
                self.resize = None;
            }
        }
        // Settled open: a prompt arms after `arm`.
        if !self.closing && self.open.settled() && self.open.value >= 1.0 && self.armed_at.is_none()
        {
            self.armed_at = Some(Instant::now() + self.style.arm);
        }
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

    pub fn render(&mut self) {
        if !self.configured || self.size.0 <= 0.0 {
            return;
        }
        let scale = self.scale as f64;
        let m = self.open.value.clamp(0.0, 1.0);
        // Until the tree is painted, a handed-over panel stays where the
        // dock left it.
        let (rect, fade) = match self.target {
            Some(to) => {
                let to = match &self.resize {
                    Some((from, t)) => from.lerp(to, t.value),
                    None => to,
                };
                (self.origin_rect(to).lerp(to, self.open.value), m)
            }
            None => match self.origin {
                Some(Origin::Panel { from, .. }) => (from, 0.0),
                _ => (Rect::default(), 0.0),
            },
        };
        self.rect = rect;
        let panel_shape = {
            let (color, radius, shadow) = self.style.panel;
            self.shape(color, radius as f64, shadow)
        };
        let card_shape = self.shape(self.style.background, self.style.radius, self.style.shadow);
        // The panel turns into the area; a bubble just fades.
        let (panel_alpha, card_alpha) = match self.origin {
            Some(Origin::Panel { .. }) => (self.gate(1.0 - fade), self.gate(fade)),
            Some(_) => (0.0, self.gate(fade)),
            None => (0.0, 0.0),
        };
        let (shape, rendered) = panel_shape.unzip();
        shapes::place_card(
            &mut self.panel,
            shape.as_ref(),
            rect,
            rendered.unwrap_or((1.0, 1.0)),
            scale,
            panel_alpha,
        );
        let (shape, rendered) = card_shape.unzip();
        shapes::place_card(
            &mut self.card,
            shape.as_ref(),
            rect,
            rendered.unwrap_or((1.0, 1.0)),
            scale,
            card_alpha,
        );
        // The tree fades in as it settles, clipped to the area.
        let tree_alpha = self.gate(((m - 0.6) / 0.4).clamp(0.0, 1.0));
        if self.target.is_some() && tree_alpha > 0.0 {
            self.tree
                .present((rect.x + PAD, rect.y + PAD), &|r| r, tree_alpha);
        } else {
            self.tree.hide();
        }
        // A panel takes every click on the output (one outside closes
        // it); a prompt only its own.
        if !self.closing && self.target.is_some() {
            let input = match self.kind {
                AreaKind::Panel => IRect::round(Rect::new(0.0, 0.0, self.size.0, self.size.1)),
                AreaKind::Prompt => IRect::round(rect),
            };
            if self.input != Some(input)
                && let Ok(region) = Region::new(&self.g.compositor)
            {
                region.add(input.x, input.y, input.w, input.h);
                (self.layer.wl_surface()).set_input_region(Some(region.wl_region()));
                self.input = Some(input);
            }
        }
        if self.moving() && !self.frame_pending {
            self.request_frame();
        }
        self.layer.commit();
        self.tree.flush();
    }

    /// A rounded card of `color` (nine slices of it), and the size it was
    /// rendered for.
    fn shape(
        &self,
        color: u32,
        radius: f64,
        shadow: Option<shadow::Settings>,
    ) -> Option<(shapes::Shape, (f64, f64))> {
        let radius = radius.max(1.0).round();
        let side = 2.0 * radius + 4.0;
        let key = ShapeKey::Panel {
            w: side as i32,
            h: side as i32,
            radius: radius as i32,
            color,
            shadow,
            scale: self.scale,
        };
        let shape = self.cache.borrow_mut().shape(&self.g, key, &self.qh)?;
        Some((shape, (side, side)))
    }
}

impl Drop for AreaView {
    fn drop(&mut self) {
        self.tree.detach();
        self.transparent.destroy();
    }
}

/// `tree` with where it is in the queue above it (`1 of 3`).
pub fn with_position(tree: Arc<ui::Node>, position: Option<(usize, usize)>) -> Arc<ui::Node> {
    let Some((i, n)) = position else {
        return tree;
    };
    let mut header = ui::Node::text(format!("{i} of {n}"));
    if let Kind::Text { style, align, .. } = &mut header.kind {
        *style = ui::TextStyle::Caption;
        *align = ui::TextAlign::End;
    }
    Arc::new(ui::Node::new(Kind::Col).with_children(vec![header, (*tree).clone()]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_queue_position_heads_the_tree() {
        let tree = Arc::new(ui::Node::text("Allow?"));
        assert!(Arc::ptr_eq(&with_position(tree.clone(), None), &tree));
        let t = with_position(tree, Some((1, 3)));
        let texts: Vec<String> = (t.walk().into_iter())
            .filter_map(|n| match &n.kind {
                Kind::Text { text, .. } => Some(text.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(texts, ["1 of 3", "Allow?"]);
    }
}
