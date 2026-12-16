//! A widget's popup on screen: an xdg_popup of the dock surface, a speech
//! bubble like the menu's (menuview.rs) pointing at the widget's icon,
//! with the plugin's tree painted inside (`wl_shell_ui::tree::TreeView`).
//!
//! Opening takes a few steps, none blocking: the tree is painted first
//! (its size is the bubble's body), then the popup is created next to the
//! icon, and the bubble rendered for where the compositor put it, its
//! tail pointing at the icon's center even when the popup was slid along
//! the dock. It shows once it is configured and both are there, growing
//! out of the tail's tip like the menu; closing, it fades out quickly and
//! the dock drops it once it's gone.
//!
//! On the popup, as subsurfaces: the bubble (its shadow included), then
//! the tree and its live layers (`TreeView`). A popup whose tree changes
//! size is moved (xdg_popup v3), or opened again. Its input region is the
//! bubble, not its shadow.
//!
//! A popup opens grabbing (with the serial of the click that opened it)
//! when its tree has an input; it then has the keyboard, and stays open
//! when the pointer leaves it. A grab must be asked for before a popup
//! maps, so a hover popup is promoted on a press into an input
//! (`promote`): a grabbing popup opens in its place with the tree in the
//! same state, already open, and the old one goes once the new one shows.

use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use smithay_client_toolkit::compositor::Region;
use smithay_client_toolkit::seat::keyboard::{KeyEvent, Keysym, Modifiers};
use smithay_client_toolkit::seat::pointer::PointerEvent;
use smithay_client_toolkit::shell::wlr_layer::LayerSurface;
use smithay_client_toolkit::shell::xdg::{XdgPositioner, popup::Popup};
use wayland_client::{
    Proxy, QueueHandle,
    protocol::{wl_buffer::WlBuffer, wl_seat::WlSeat, wl_surface::WlSurface},
};
use wayland_protocols::wp::viewporter::client::wp_viewport::WpViewport;

use wl_shell_core::Shell;
use wl_shell_core::dnd::DragIcon;
use wl_shell_core::globals::{Globals, Ignore};
use wl_shell_core::popup::{self, ConstraintAdjustment, PopupConfigure};
use wl_shell_log::warn;
use wl_shell_lua::channel::PopupEvent;
use wl_shell_render::Image;
use wl_shell_render::bubble::{self, Bubble};
use wl_shell_render::ui;
use wl_shell_render::worker::Assets;
use wl_shell_ui::cache;
use wl_shell_ui::{IRect, Rect, Spring, Sub, lerp};

use crate::app::WlDock;
use crate::config::Position;
use crate::menu::{self, Metrics, Place};
use crate::menuview::MenuStyle;
use wl_shell_ui::tree::{self as treeview, TreeKey, TreeStyle};

type Qh = QueueHandle<Shell<WlDock>>;
type TreeView = treeview::TreeView<WlDock>;

/// Opening: the scale and fade, ms.
const OPEN_RESPONSE: f64 = 120.0;
/// Closing: the fade, ms.
const CLOSE_RESPONSE: f64 = 80.0;
/// The bubble grows from this scale.
const OPEN_SCALE: f64 = 0.9;
/// The largest a tree is laid out, logical pixels.
const MAX_W: f32 = 640.0;
const MAX_H: f32 = 620.0;

/// The popup and the bubble's subsurface.
struct Surface {
    // Field order is drop order: children before their parent.
    bubble: Sub,
    viewport: WpViewport,
    popup: Popup,
    place: Place,
    /// The popup's position on the dock surface, once configured.
    at: Option<(f64, f64)>,
}

impl Drop for Surface {
    fn drop(&mut self) {
        self.viewport.destroy();
    }
}

pub struct WidgetView {
    // Field order is drop order: the tree's subsurfaces before the popup.
    tree: TreeView,
    surface: Option<Surface>,
    /// The popup this one replaces (`promote`), shown until this one
    /// is; its tree's subsurfaces go first.
    old: Option<(TreeView, Surface)>,
    /// The grab it opens with: a seat and an input event's serial.
    grab: Option<(WlSeat, u32)>,
    /// The bubble shown, and the one asked for.
    bubble: Option<(Bubble, WlBuffer)>,
    bubble_wanted: Option<(u64, Bubble)>,
    /// Replaced buffers, destroyed once the popup no longer shows them.
    stale: Vec<WlBuffer>,
    no_input: Region,
    transparent: WlBuffer,
    g: Rc<Globals>,
    assets: Rc<Assets>,
    qh: Qh,
    layer: LayerSurface,

    /// The app whose widget this is.
    pub app: String,
    /// Tells this popup from the next one (for its live layers' timer).
    pub id: u64,
    style: MenuStyle,
    position: Position,
    /// The icon on the dock surface.
    icon: Rect,
    scale: i32,

    /// 0: hidden, 1: open.
    open: Spring,
    shown: bool,
    closing: bool,
    /// A node was dragged out: it is the drag's origin, kept until the
    /// drag ends (`release`) though it fades.
    held: bool,
    /// The drag's icon, alive as long as the drag can show it.
    drag_buffer: Option<WlBuffer>,
}

impl WidgetView {
    /// The popup of `app`'s widget showing `tree`, for its icon at `icon`
    /// on the dock `layer` at `position`. It shows once the tree is
    /// painted and the popup configured.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        g: Rc<Globals>,
        assets: Rc<Assets>,
        qh: &Qh,
        layer: &LayerSurface,
        app: String,
        tree: Arc<ui::Node>,
        style: MenuStyle,
        theme: Arc<ui::Theme>,
        position: Position,
        icon: Rect,
        scale: i32,
        animations: bool,
        grab: Option<(WlSeat, u32)>,
    ) -> Result<Self, String> {
        let transparent = cache::color_buffer(&g, 0, qh).map_err(|e| e.to_string())?;
        let no_input = Region::new(&g.compositor).map_err(|e| e.to_string())?;
        let tree_style = TreeStyle {
            theme,
            // A standalone widget has no app of its own.
            app: crate::dock::widget_name(&app)
                .is_none()
                .then(|| app.clone()),
            radius: style.metrics.radius as f32,
            max: (MAX_W, MAX_H),
            animations,
            initially_armed: true,
            glass: None,
            drag_threshold: style.drag_threshold as f32,
        };
        let tree = TreeView::new(g.clone(), assets.clone(), qh, tree, tree_style, scale)?;
        Ok(Self {
            tree,
            surface: None,
            old: None,
            grab,
            bubble: None,
            bubble_wanted: None,
            stale: Vec::new(),
            no_input,
            transparent,
            g,
            assets,
            qh: qh.clone(),
            layer: layer.clone(),
            app,
            id: treeview::next_tag(),
            style,
            position,
            icon,
            scale: scale.max(1),
            open: Spring::new(0.0, OPEN_RESPONSE),
            shown: false,
            closing: false,
            held: false,
            drag_buffer: None,
        })
    }

    pub fn is(&self, popup: &Popup) -> bool {
        self.surface.as_ref().is_some_and(|s| s.popup == *popup)
    }

    /// Whether `popup` is the one it replaces (`promote`).
    pub fn is_old(&self, popup: &Popup) -> bool {
        self.old.as_ref().is_some_and(|(_, s)| s.popup == *popup)
    }

    /// The one it replaces is gone: drop it.
    pub fn drop_old(&mut self) {
        if let Some((mut tree, surface)) = self.old.take() {
            tree.detach();
            drop(tree);
            drop(surface);
        }
    }

    pub fn has_surface(&self, surface: &WlSurface) -> bool {
        self.surface
            .as_ref()
            .is_some_and(|s| s.popup.wl_surface() == surface)
    }

    /// Whether it grabs: it has the keyboard, and stays open when the
    /// pointer leaves.
    pub fn grabbing(&self) -> bool {
        self.grab.is_some()
    }

    /// Whether (`x`, `y`) on its surface is on an input that takes text.
    pub fn input_at(&self, (x, y): (f64, f64)) -> bool {
        let Some((cx, cy)) = self.content_origin() else {
            return false;
        };
        self.tree.input_at((x - cx) as f32, (y - cy) as f32)
    }

    /// Open again in its place, grabbing with `grab` (a press on an
    /// input): the tree is painted again in the same state, and the
    /// popup shows already open, over the old one, which then goes.
    pub fn promote(&mut self, grab: (WlSeat, u32)) {
        if self.grab.is_some() || self.closing || self.old.is_some() {
            return;
        }
        let Some(surface) = self.surface.take() else {
            return;
        };
        let tree = match self.tree.fork() {
            Ok(tree) => tree,
            Err(e) => {
                self.surface = Some(surface);
                return warn!("cannot promote the widget's popup: {e}");
            }
        };
        let mut old = std::mem::replace(&mut self.tree, tree);
        // The new tree tells the plugin from now on.
        old.freeze();
        self.old = Some((old, surface));
        self.grab = Some(grab);
    }

    /// Its surface got or lost the keyboard.
    pub fn set_keyboard(&mut self, surface: &WlSurface, keyboard: bool) {
        if self.has_surface(surface) {
            self.tree.set_keyboard(keyboard && !self.closing);
        }
    }

    /// A key, while it has the keyboard.
    pub fn key(&mut self, event: &KeyEvent, mods: Modifiers) -> TreeKey {
        match self.closing {
            true => TreeKey::Ignored,
            false => self.tree.key(event, mods),
        }
    }

    /// A button's shortcut, while it has the keyboard.
    pub fn shortcut(&self, sym: Keysym, mods: Modifiers) -> Option<(String, PopupEvent)> {
        match self.closing {
            true => None,
            false => self.tree.shortcut(sym, mods),
        }
    }

    /// The clipboard's text, for its focused input.
    pub fn paste(&mut self, text: &str) {
        if !self.closing {
            self.tree.paste(text);
        }
    }

    /// What its inputs told the plugin from keys and the timer.
    pub fn take_events(&mut self) -> Vec<(String, PopupEvent)> {
        self.tree.take_events()
    }

    pub fn closing(&self) -> bool {
        self.closing
    }

    /// Faded out (or closed before it showed): it can go, unless a drag
    /// from it still needs its surface.
    pub fn gone(&self) -> bool {
        self.closing && !self.held && (!self.shown || self.open.settled())
    }

    /// A node was dragged out of it: fade out, but stay until `release`
    /// (Mutter cancels a drag whose origin goes).
    pub fn hold(&mut self) {
        self.held = true;
        self.close();
    }

    /// The drag from it ended: it can go.
    pub fn release(&mut self) {
        self.held = false;
    }

    /// The icon for a drag out of node `start.key`: the node as painted,
    /// in a buffer it keeps.
    pub fn drag_icon(&mut self, start: &treeview::DragStart) -> Option<DragIcon<'_>> {
        let icon = self.tree.drag_icon(start)?;
        let buffer = match cache::shm_buffer(&self.g, &icon.image, &self.qh) {
            Ok(buffer) => buffer,
            Err(e) => {
                warn!("drag icon buffer: {e}");
                return None;
            }
        };
        if let Some(old) = self.drag_buffer.replace(buffer) {
            old.destroy();
        }
        Some(DragIcon {
            buffer: self.drag_buffer.as_ref()?,
            scale: icon.scale,
            size: Some(icon.size),
            hotspot: icon.hotspot,
        })
    }

    /// Fade out; the dock drops it after. The pointer goes through it
    /// meanwhile.
    pub fn close(&mut self) {
        if self.closing {
            return;
        }
        self.closing = true;
        self.tree.freeze();
        // One it was replacing goes at once.
        self.drop_old();
        let mut fade = Spring::new(self.open.value, CLOSE_RESPONSE);
        fade.retarget(0.0);
        self.open = fade;
        if let Some(s) = &self.surface
            && let Ok(region) = Region::new(&self.g.compositor)
        {
            s.popup
                .wl_surface()
                .set_input_region(Some(region.wl_region()));
        }
    }

    pub fn moving(&self) -> bool {
        self.shown && !self.open.settled()
    }

    /// Advance the opening or closing by `dt` seconds. Returns whether
    /// it moves.
    pub fn advance(&mut self, dt: f64) -> bool {
        self.shown && self.open.advance(dt)
    }

    /// The plugin drew a new tree.
    pub fn set_tree(&mut self, tree: Arc<ui::Node>) {
        if !self.closing {
            self.tree.set_tree(tree);
        }
    }

    /// The remote image `src` arrived: paint again if the tree shows it.
    pub fn image_arrived(&mut self, src: &str) {
        if !self.closing {
            self.tree.image_arrived(src);
        }
    }

    // -- the worker ----------------------------------------------------------

    /// A painted tree or live layer arrived; true if it is this popup's.
    pub fn ui_ready(&mut self, tag: u64, request: &ui::Request, r: &ui::Rendered) -> bool {
        match self.tree.ui_ready(tag, request, r) {
            None => false,
            Some(false) => true,
            Some(true) => {
                if !self.closing {
                    match &self.surface {
                        None => self.realize(),
                        Some(_) => self.resize(),
                    }
                }
                true
            }
        }
    }

    /// A frame sheet arrived; true if it is this popup's.
    pub fn sheet_ready(&mut self, tag: u64, sheet: &ui::Sheet) -> bool {
        self.tree.sheet_ready(tag, sheet)
    }

    /// If the live layers or animated canvases move and none is being
    /// painted, set the timer: when they are due again (and this popup's
    /// ID). Once per tick, and only once the last one is on screen.
    pub fn tick_due(&mut self) -> Option<(u64, Duration)> {
        if self.closing {
            return None;
        }
        self.surface.as_ref()?;
        Some((self.id, self.tree.tick_due()?))
    }

    /// The timer: paint the moving live layers at this time, and show
    /// the canvases' frames for it.
    pub fn tick(&mut self) {
        self.tree.tick();
        self.render();
    }

    /// The popup's frame callback: what it drew is on screen.
    pub fn frame_done(&mut self) {
        self.tree.frame_done();
    }

    /// A bubble arrived; true if it is this popup's.
    pub fn bubble_ready(&mut self, tag: u64, bubble: &Bubble, image: &Image) -> bool {
        if self.bubble_wanted.as_ref().is_none_or(|(t, _)| *t != tag) {
            return false;
        }
        self.bubble_wanted = None;
        match cache::shm_buffer(&self.g, image, &self.qh) {
            Ok(buffer) => {
                if let Some((_, old)) = self.bubble.replace((bubble.clone(), buffer)) {
                    self.stale.push(old);
                }
            }
            Err(e) => warn!("widget bubble buffer: {e}"),
        }
        true
    }

    fn request_bubble(&mut self, bubble: Bubble) {
        let shown = self.bubble.as_ref().map(|(b, _)| b);
        let asked = self.bubble_wanted.as_ref().map(|(_, b)| b);
        if shown == Some(&bubble) || asked == Some(&bubble) {
            return;
        }
        let tag = treeview::next_tag();
        self.assets.bubble(tag, bubble.clone());
        self.bubble_wanted = Some((tag, bubble));
    }

    // -- the popup -----------------------------------------------------------

    /// The bubble's body for a tree `size` big: at least long enough
    /// along the dock for the tail between its corners.
    fn body(&self, size: (f64, f64)) -> (f64, f64) {
        let m = &self.style.metrics;
        let room = (2.0 * (m.radius + menu::CORNER_ROOM) + m.tail.0 + 2.0 * bubble::JOIN).ceil();
        match self.position {
            Position::Bottom => (size.0.max(room), size.1),
            Position::Left | Position::Right => (size.0, size.1.max(room)),
        }
    }

    /// The bubble for a `body`, with its tail at `tail` along its edge
    /// (None: the middle).
    fn bubble_for(&self, body: (f64, f64), tail: Option<f64>) -> Bubble {
        let m = &self.style.metrics;
        let (w, h) = body;
        let edge = match self.position {
            Position::Bottom => w,
            Position::Left | Position::Right => h,
        };
        let radius = m.radius.min(w.min(h) / 2.0);
        Bubble {
            w,
            h,
            radius,
            side: menu::side(self.position),
            tail_at: tail.unwrap_or_else(|| menu::tail_at(edge / 2.0, 0.0, edge, radius, m.tail.0)),
            tail_width: m.tail.0,
            tail_height: m.tail.1,
            fill: self.style.background,
            border: self.style.border,
            separators: Vec::new(),
            separator: 0,
            shadow: self.style.shadow,
            scale: self.scale,
        }
    }

    /// Where the popup goes for a tree `size` big.
    fn place_for(&self, size: (f64, f64)) -> Place {
        let body = self.body(size);
        Place {
            position: self.position,
            icon: self.icon,
            bounds: self.bubble_for(body, None).bounds(),
            body,
            tail_height: self.style.metrics.tail.1,
        }
    }

    fn positioner(&self, place: &Place) -> Option<XdgPositioner> {
        let p = popup::positioner(&self.g)?;
        let (w, h) = place.size();
        let (anchor, gravity, (dx, dy)) = place.positioner();
        p.set_size(w, h);
        let a = IRect::round(self.icon);
        p.set_anchor_rect(a.x, a.y, a.w.max(1), a.h.max(1));
        p.set_anchor(anchor);
        p.set_gravity(gravity);
        p.set_offset(dx, dy);
        // Along the dock only: across it, the tail would leave the icon.
        p.set_constraint_adjustment(match self.position {
            Position::Bottom => ConstraintAdjustment::SlideX,
            Position::Left | Position::Right => ConstraintAdjustment::SlideY,
        });
        Some(p)
    }

    /// The tree is painted: open the popup for it.
    fn realize(&mut self) {
        let Some(size) = self.tree.size() else {
            return;
        };
        let place = self.place_for(size);
        let Some(positioner) = self.positioner(&place) else {
            return self.close();
        };
        let grab = self.grab.as_ref().map(|(seat, serial)| (seat, *serial));
        let popup = match popup::layer_popup(&self.g, &self.layer, &positioner, grab, &self.qh) {
            Ok(popup) => popup,
            Err(e) => {
                warn!("cannot show the widget's popup: {e}");
                return self.close();
            }
        };
        let parent = popup.wl_surface().clone();
        let bubble = Sub::new(&self.g, &parent, &self.no_input, &self.qh);
        let viewport = self.g.viewporter.get_viewport(&parent, &self.qh, Ignore);
        self.surface = Some(Surface {
            bubble,
            viewport,
            popup,
            place,
            at: None,
        });
        // The tree goes over the bubble.
        self.tree.attach(&parent);
        // Opened again (promoted, or without xdg_popup v3), its bubble is
        // there: the configure points its tail.
        if self.bubble.is_none() {
            self.request_bubble(self.bubble_for(place.body, None));
        }
    }

    /// The tree was painted again: if its size changed, move the popup
    /// for it (or open it again, without xdg_popup v3).
    fn resize(&mut self) {
        let Some(size) = self.tree.size() else {
            return;
        };
        let place = self.place_for(size);
        let Some(s) = &mut self.surface else { return };
        if s.place.body == place.body {
            return;
        }
        if s.popup.xdg_popup().version() < 3 {
            // A new popup, with new layers.
            self.tree.detach();
            self.surface = None;
            return self.realize();
        }
        s.place = place;
        if let Some(p) = self.positioner(&place)
            && let Some(s) = &self.surface
        {
            s.popup.reposition(&p, 0);
        }
        // The configure that follows points the tail.
        self.request_bubble(self.bubble_for(place.body, None));
    }

    /// The compositor placed the popup: point the tail at the icon from
    /// there.
    pub fn configure(&mut self, configure: &PopupConfigure) {
        let Some(s) = &mut self.surface else { return };
        let (x, y) = configure.position;
        s.at = Some((x as f64, y as f64));
        let (w, h) = (configure.width.max(1), configure.height.max(1));
        let surface = s.popup.wl_surface();
        surface.attach(Some(&self.transparent), 0, 0);
        surface.damage_buffer(0, 0, i32::MAX, i32::MAX);
        s.viewport.set_destination(w, h);
        s.popup.xdg_surface().set_window_geometry(0, 0, w, h);
        let m = &self.style.metrics;
        let place = s.place;
        let (bw, bh) = place.body;
        let radius = m.radius.min(bw.min(bh) / 2.0);
        let tail = place.configured_tail((x as f64, y as f64), radius, m.tail.0);
        // Input on the bubble, not on its shadow.
        if !self.closing
            && let Ok(region) = Region::new(&self.g.compositor)
        {
            let (ox, oy) = place.body_origin();
            for r in input_rects(place.body, self.position, tail, radius, m) {
                let r = IRect::round(Rect::new(r.x + ox, r.y + oy, r.w, r.h));
                region.add(r.x, r.y, r.w, r.h);
            }
            surface.set_input_region(Some(region.wl_region()));
        }
        self.request_bubble(self.bubble_for(place.body, Some(tail)));
        self.render();
    }

    // -- input ---------------------------------------------------------------

    /// The tree's top left corner on the popup: centered in the body.
    fn content_origin(&self) -> Option<(f64, f64)> {
        let s = self.surface.as_ref()?;
        let size = self.tree.size()?;
        let (ox, oy) = s.place.body_origin();
        let (bw, bh) = s.place.body;
        Some((
            ox + ((bw - size.0) / 2.0).round(),
            oy + ((bh - size.1) / 2.0).round(),
        ))
    }

    /// A pointer event on the popup. Repaints what it changes; returns
    /// what to tell the plugin: a node's key and what happened to it.
    pub fn pointer(&mut self, e: &PointerEvent) -> Option<treeview::TreeOutput> {
        if self.closing {
            return None;
        }
        let (cx, cy) = self.content_origin()?;
        let (x, y) = ((e.position.0 - cx) as f32, (e.position.1 - cy) as f32);
        self.tree.pointer(&e.kind, x, y)
    }

    // -- drawing -------------------------------------------------------------

    fn gate(&self, a: f64) -> f64 {
        let a = a.clamp(0.0, 1.0);
        match self.g.alpha_modifier {
            Some(_) => a,
            None if a >= 0.5 => 1.0,
            None => 0.0,
        }
    }

    /// Draw it and commit, once it's configured and its bubble and tree
    /// are there. The first time, it starts opening.
    pub fn render(&mut self) {
        let configured = self.surface.as_ref().is_some_and(|s| s.at.is_some());
        // Promoted: only once all of it is painted, so it shows as the
        // old one did.
        let drawn = self.tree.size().is_some()
            && self.bubble.is_some()
            && (self.shown || self.bubble_wanted.is_none())
            && (self.old.is_none() || self.tree.ready());
        if !configured || !drawn {
            return;
        }
        if !self.shown && !self.closing {
            self.shown = true;
            self.open.retarget(1.0);
        }
        let alpha = self.gate(self.open.value);
        let scale = match self.closing {
            true => 1.0,
            false => lerp(OPEN_SCALE, 1.0, self.open.value.clamp(0.0, 1.0)),
        };
        let Some(origin) = self.content_origin() else {
            return;
        };
        let (Some(s), Some((bubble, bubble_buffer))) = (&mut self.surface, &self.bubble) else {
            return;
        };
        let (ox, oy) = s.place.body_origin();
        let (tx, ty) = bubble.tip();
        // Everything grows out of the tail's tip.
        let (tx, ty) = (ox + tx, oy + ty);
        let xf = move |r: Rect| r.scaled(scale, tx, ty);
        let (bw, bh) = s.place.size();
        let whole = Rect::new(0.0, 0.0, bw as f64, bh as f64);
        s.bubble.present(Some(bubble_buffer), xf(whole), alpha);
        let surface = s.popup.wl_surface().clone();
        self.tree.present(origin, &xf, alpha);
        surface.commit();
        // It shows: one it replaces goes.
        self.drop_old();
        self.tree.flush();
        for buffer in self.stale.drain(..) {
            buffer.destroy();
        }
    }
}

impl Drop for WidgetView {
    fn drop(&mut self) {
        // The tree's subsurfaces and the popup go first.
        self.drop_old();
        self.tree.detach();
        self.surface = None;
        if let Some((_, buffer)) = self.bubble.take() {
            buffer.destroy();
        }
        for buffer in self.stale.drain(..) {
            buffer.destroy();
        }
        self.transparent.destroy();
        if let Some(buffer) = self.drag_buffer.take() {
            buffer.destroy();
        }
    }
}

/// The bubble's input region in body coordinates: the `body` without its
/// rounded corners' outsides, and the tail at `tail` along its edge.
fn input_rects(
    body: (f64, f64),
    position: Position,
    tail: f64,
    radius: f64,
    m: &Metrics,
) -> Vec<Rect> {
    let (w, h) = body;
    // Where a corner's arc is close to the rect's edge.
    let cut = (radius * 0.3).round();
    let (tw, th) = m.tail;
    let mut rects = vec![
        Rect::new(0.0, cut, w, h - 2.0 * cut),
        Rect::new(cut, 0.0, w - 2.0 * cut, h),
    ];
    if tw > 0.0 && th > 0.0 {
        rects.push(match position {
            Position::Bottom => Rect::new(tail - tw / 2.0, h, tw, th),
            Position::Left => Rect::new(-th, tail - tw / 2.0, th, tw),
            Position::Right => Rect::new(w, tail - tw / 2.0, th, tw),
        });
    }
    rects
}

#[cfg(test)]
mod tests {
    use super::*;

    fn metrics() -> Metrics {
        Metrics {
            row_height: 28.0,
            padding: 6.0,
            group_gap: 8.0,
            max_width: 320.0,
            radius: 12.0,
            tail: (18.0, 9.0),
        }
    }

    #[test]
    fn input_covers_the_body_and_tail() {
        let rects = input_rects((200.0, 100.0), Position::Bottom, 60.0, 12.0, &metrics());
        let inside = |x, y| rects.iter().any(|r| r.contains(x, y));
        assert!(inside(100.0, 50.0));
        assert!(inside(60.0, 104.0), "the tail");
        assert!(!inside(0.5, 0.5), "a corner");
        assert!(!inside(150.0, 104.0), "beside the tail");
        let rects = input_rects((200.0, 100.0), Position::Left, 50.0, 12.0, &metrics());
        assert!(rects.iter().any(|r| r.contains(-4.0, 50.0)));
    }
}
