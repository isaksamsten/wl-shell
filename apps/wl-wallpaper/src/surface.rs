//! One output's wallpaper (or its blurred backdrop): a background layer
//! surface, and the crossfade between images on it.
//!
//! ```text
//! layer surface  (background, anchored to all edges, exclusive zone -1,
//! │               no keyboard, namespace "wl-wallpaper" or
//! │               "wl-wallpaper-backdrop"; input: only the widgets')
//! │  buffer: the image shown fully (output-sized and opaque; smaller for
//! │          a backdrop, scaled up) without the widgets' dims, or before
//! │          one, single-pixel `color`; viewport → the output's size
//! ├─ slot 0      subsurface: the image fading in over the root, or the
//! │              one shown, with dims; or none
//! └─ slot 1      subsurface: the same, for the other
//! ```
//!
//! The image shown is on the root itself, not only a subsurface:
//! compositors that mirror the background layer by the root's buffer
//! alone (umbriel's overview) show the wallpaper then. They don't show
//! the widgets, so the root's copy is without their dims (`clean`), and
//! one with them goes on a slot over it; without dims, the slot is empty.
//! The one fading in is on the other slot, raised above, its alpha
//! animated with wp_alpha_modifier_v1 on frame callbacks; once it is
//! opaque it moves to the root (and keeps its slot only for its dims),
//! the other is emptied in the same commit (the slots are sync
//! subsurfaces), and frames stop.
//!
//! Desktop widgets' subsurfaces go on the root above the slots (made
//! after them, and a raised slot is only raised above the other), with
//! the cutouts of the wallpaper over those behind something (app.rs),
//! which follow the fade in the same commits. A new
//! wallpaper can wait (`staged`) for the widgets to be drawn for it, so
//! their new colors and the fade start in one commit. No subsurface
//! takes input: the root's input region is the rects of the widgets
//! that take the pointer (none without them), so a click beside them is
//! the compositor's, as with no widgets.

use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use smithay_client_toolkit::compositor::{FrameCallbackData, Region};
use smithay_client_toolkit::shell::WaylandSurface;
use smithay_client_toolkit::shell::wlr_layer::{
    Anchor, KeyboardInteractivity, Layer, LayerSurface,
};
use wayland_client::protocol::{wl_buffer::WlBuffer, wl_output::WlOutput, wl_surface::WlSurface};
use wayland_protocols::wp::viewporter::client::wp_viewport::WpViewport;
use wl_shell_core::FrameClock;
use wl_shell_core::globals::{Globals, Ignore};
use wl_shell_core::{Program, Shell};
use wl_shell_log::warn;
use wl_shell_render::Image;
use wl_shell_ui::cache::{Kept, color_buffer};
use wl_shell_ui::{IRect, Sub};

use crate::contrast::Thumb;
use crate::loader::Key;

/// What a surface shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// The wallpaper.
    Wallpaper,
    /// The wallpaper blurred, for niri's overview backdrop.
    Backdrop,
}

impl Kind {
    /// The layer surface's namespace, for compositor rules.
    pub fn namespace(self) -> &'static str {
        match self {
            Kind::Wallpaper => "wl-wallpaper",
            Kind::Backdrop => "wl-wallpaper-backdrop",
        }
    }
}

/// A wl_buffer, destroyed when the last surface showing it lets go, and
/// for a wallpaper image, a copy to measure, and its pixels kept mapped
/// (for pictures of the desktop: snapshot.rs); for a wallpaper whose
/// widgets have glass (or a color), the picture glass shows.
#[derive(Debug)]
pub struct Buffer {
    pub wl: WlBuffer,
    /// Unique in the process: buffer IDs are reused.
    pub serial: u64,
    pub thumb: Option<Arc<Thumb>>,
    pub glass: Option<Arc<Image>>,
    pub pixels: Option<Kept>,
    /// With the widgets' dims: the image without them, for the root.
    pub clean: Option<WlBuffer>,
}

impl Drop for Buffer {
    fn drop(&mut self) {
        self.wl.destroy();
        if let Some(clean) = &self.clean {
            clean.destroy();
        }
    }
}

/// What a slot shows.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Content {
    Image(Key),
    /// 0xRRGGBBff, filling the output.
    Color(u32),
}

/// What a slot holds: the content, its buffer, and the buffer size it was
/// made for.
#[derive(Clone, Debug)]
pub struct Shown {
    pub content: Content,
    pub buffer: Rc<Buffer>,
    pub made_for: (u32, u32),
}

/// A wallpaper waiting to be shown until the widgets are drawn for it,
/// or `until`.
#[derive(Clone, Debug)]
pub struct Staged {
    pub shown: Shown,
    pub transition: Duration,
    pub until: Instant,
}

/// The size of a buffer covering a surface of `logical` size: the output's
/// mode, which is exact at any scale, if the surface covers the output;
/// else the logical size times the integer `scale` (oversampled at
/// fractional scales, and scaled down by the compositor).
pub fn buffer_size(logical: (u32, u32), scale: i32, mode: Option<(u32, u32)>) -> (u32, u32) {
    let s = scale.max(1) as u32;
    let (lw, lh) = (logical.0.max(1), logical.1.max(1));
    let scaled = (lw * s, lh * s);
    let Some((mw, mh)) = mode.filter(|&(w, h)| w > 0 && h > 0) else {
        return scaled;
    };
    // The same aspect, to a pixel of rounding of the logical size.
    let aspect = |w: u32, h: u32| w as f64 / h as f64;
    let tolerance = aspect(lw + 1, lh) - aspect(lw, lh);
    let covers = (aspect(mw, mh) - aspect(lw, lh)).abs() <= tolerance.max(0.005)
        && mw <= scaled.0
        && mh <= scaled.1
        && mw >= lw
        && mh >= lh;
    if covers { (mw, mh) } else { scaled }
}

/// The crossfade between two slots, without Wayland: tested.
#[derive(Clone, Debug)]
pub struct Crossfade<T> {
    slots: [Option<T>; 2],
    /// The slot shown fully, below the other.
    current: usize,
    /// Seconds into the fade of the other slot, and its length.
    fade: Option<(f64, f64)>,
}

impl<T> Default for Crossfade<T> {
    fn default() -> Self {
        Self {
            slots: [None, None],
            current: 0,
            fade: None,
        }
    }
}

/// Slow at both ends.
pub fn ease_in_out(t: f64) -> f64 {
    let t = t.clamp(0.0, 1.0);
    if t < 0.5 {
        4.0 * t * t * t
    } else {
        1.0 - (-2.0 * t + 2.0).powi(3) / 2.0
    }
}

impl<T> Crossfade<T> {
    /// Show `item`, fading it in over `seconds`; at once if 0 or if
    /// nothing is shown yet. During a fade, whichever of the two is more
    /// visible stays, and `item` fades in over it.
    pub fn show(&mut self, item: T, seconds: f64) {
        if let Some((t, len)) = self.fade.take() {
            let incoming = 1 - self.current;
            if ease_in_out(t / len) >= 0.5 {
                self.slots[self.current] = None;
                self.current = incoming;
            } else {
                self.slots[incoming] = None;
            }
        }
        let other = 1 - self.current;
        if seconds <= 0.0 || self.slots[self.current].is_none() {
            self.slots[self.current] = Some(item);
            self.slots[other] = None;
            return;
        }
        self.slots[other] = Some(item);
        self.fade = Some((0.0, seconds));
    }

    /// Move the fade on by `dt` seconds. Whether it goes on.
    pub fn advance(&mut self, dt: f64) -> bool {
        let Some((t, len)) = &mut self.fade else {
            return false;
        };
        *t += dt.max(0.0);
        if *t < *len {
            return true;
        }
        self.slots[self.current] = None;
        self.current = 1 - self.current;
        self.fade = None;
        false
    }

    pub fn fading(&self) -> bool {
        self.fade.is_some()
    }

    /// The slot shown fully.
    #[cfg(test)]
    pub fn current(&self) -> usize {
        self.current
    }

    /// The slot fading in and its alpha.
    pub fn incoming(&self) -> Option<(usize, f64)> {
        let (t, len) = self.fade?;
        Some((1 - self.current, ease_in_out(t / len)))
    }

    pub fn slot(&self, i: usize) -> Option<&T> {
        self.slots[i].as_ref()
    }

    /// What will be shown once the fade is over.
    pub fn last(&self) -> Option<&T> {
        match self.fade {
            Some(_) => self.slots[1 - self.current].as_ref(),
            None => self.slots[self.current].as_ref(),
        }
    }
}

/// What the root shows.
enum Root {
    Nothing,
    Color(u32),
    /// Kept alive while attached.
    Image(Rc<Buffer>),
}

pub struct OutputSurface {
    pub output: WlOutput,
    pub kind: Kind,
    g: Rc<Globals>,
    /// Before the layer surface, so they go first.
    subs: [Sub; 2],
    layer: LayerSurface,
    viewport: WpViewport,
    /// The slot raised above the other.
    raised: usize,
    fade: Crossfade<Shown>,
    /// The root's color, while no image is shown.
    color: u32,
    /// A single-pixel buffer of a color, for the root.
    color_buffer: Option<(u32, WlBuffer)>,
    /// What is attached to the root.
    root: Root,
    /// Logical size, once configured.
    pub size: Option<(u32, u32)>,
    pub scale: i32,
    /// The output's mode in pixels, if known.
    pub mode_size: Option<(u32, u32)>,
    /// What it is to show next, until it is shown.
    pub pending: Option<Content>,
    /// With `preload`: what the other scheme shows, until it is loaded,
    /// and then its buffer, kept for a switch.
    pub preload: Option<Content>,
    pub held: Option<(Content, Rc<Buffer>)>,
    /// A wallpaper waiting for the widgets (see `Staged`).
    pub staged: Option<Staged>,
    clock: FrameClock,
    frame_pending: bool,
    /// Where it takes the pointer: the widgets' rects, as set last.
    input: Vec<IRect>,
}

impl OutputSurface {
    pub fn new<P: Program>(
        g: Rc<Globals>,
        output: &WlOutput,
        kind: Kind,
        qh: &wayland_client::QueueHandle<Shell<P>>,
    ) -> std::io::Result<Self> {
        // Copied by set_input_region, so it is destroyed at the end.
        let no_input = Region::new(&g.compositor).map_err(std::io::Error::other)?;
        let surface = g.compositor.create_surface(qh);
        let viewport = g.viewporter.get_viewport(&surface, qh, Ignore);
        surface.set_input_region(Some(no_input.wl_region()));
        let layer = g.layer_shell.create_layer_surface(
            qh,
            surface,
            Layer::Background,
            Some(kind.namespace()),
            Some(output),
        );
        layer.set_anchor(Anchor::TOP | Anchor::BOTTOM | Anchor::LEFT | Anchor::RIGHT);
        layer.set_size(0, 0);
        layer.set_exclusive_zone(-1);
        layer.set_keyboard_interactivity(KeyboardInteractivity::None);
        let subs = [
            Sub::new(&g, layer.wl_surface(), &no_input, qh),
            Sub::new(&g, layer.wl_surface(), &no_input, qh),
        ];
        // Mapped on configure.
        layer.commit();
        Ok(Self {
            output: output.clone(),
            kind,
            g,
            layer,
            viewport,
            subs,
            raised: 1,
            fade: Crossfade::default(),
            color: 0x000000ff,
            color_buffer: None,
            root: Root::Nothing,
            size: None,
            scale: 1,
            mode_size: None,
            pending: None,
            preload: None,
            held: None,
            staged: None,
            clock: FrameClock::default(),
            frame_pending: false,
            input: Vec::new(),
        })
    }

    pub fn surface(&self) -> &WlSurface {
        self.layer.wl_surface()
    }

    pub fn is(&self, layer: &LayerSurface) -> bool {
        self.layer.wl_surface() == layer.wl_surface()
    }

    /// The slot on top of the other: widgets go above it.
    pub fn top_slot(&self) -> &WlSurface {
        self.subs[self.raised].surface()
    }

    /// The buffer size: see `buffer_size`.
    pub fn buffer_size(&self) -> Option<(u32, u32)> {
        Some(buffer_size(self.size?, self.scale, self.mode_size))
    }

    /// What is (or will be, once a fade ends) shown, and what it was made
    /// for.
    pub fn shown(&self) -> Option<&Shown> {
        self.fade.last()
    }

    /// What is shown now: fully, and fading in over it (with its alpha).
    pub fn showing(&self) -> (Option<&Shown>, Option<(&Shown, f64)>) {
        let incoming = self.fade.incoming();
        let over = incoming.and_then(|(i, a)| Some((self.fade.slot(i)?, a)));
        (self.fade.slot(self.fade.current), over)
    }

    /// Commit the root (for the widgets' subsurfaces), once it is
    /// configured.
    pub fn commit_root(&self) {
        if self.size.is_some() {
            self.layer.wl_surface().commit();
        }
    }

    /// Take the pointer at `rects` only (logical pixels; the widgets'),
    /// from the next commit of the root. Whether they changed.
    pub fn set_input(&mut self, rects: Vec<IRect>) -> bool {
        if rects == self.input {
            return false;
        }
        match Region::new(&self.g.compositor) {
            Ok(region) => {
                for r in &rects {
                    region.add(r.x, r.y, r.w, r.h);
                }
                // Copied: the region goes at the end.
                (self.layer.wl_surface()).set_input_region(Some(region.wl_region()));
                self.input = rects;
                true
            }
            Err(e) => {
                warn!("input region: {e}");
                false
            }
        }
    }

    /// The compositor says how large it is.
    pub fn configure<P: Program>(
        &mut self,
        (w, h): (u32, u32),
        qh: &wayland_client::QueueHandle<Shell<P>>,
    ) {
        self.size = Some((w.max(1), h.max(1)));
        self.render(qh);
    }

    /// The root's color: shown before the first image, and while no
    /// image is shown.
    pub fn set_root_color<P: Program>(
        &mut self,
        color: u32,
        qh: &wayland_client::QueueHandle<Shell<P>>,
    ) {
        if self.color == color {
            return;
        }
        self.color = color;
        // Before the first configure, a buffer is a protocol error.
        if self.size.is_some() {
            self.render(qh);
        }
    }

    /// Attach `image` to the root, or without one, the color, unless it
    /// is there already.
    fn attach_root<P: Program>(
        &mut self,
        image: Option<Rc<Buffer>>,
        qh: &wayland_client::QueueHandle<Shell<P>>,
    ) {
        let surface = self.layer.wl_surface().clone();
        let Some(image) = image else {
            let color = self.color;
            if matches!(self.root, Root::Color(c) if c == color) {
                return;
            }
            let mut old = None;
            if self.color_buffer.as_ref().is_none_or(|(c, _)| *c != color) {
                match color_buffer(&self.g, color, qh) {
                    Ok(buffer) => old = self.color_buffer.replace((color, buffer)),
                    Err(e) => {
                        warn!("color buffer: {e}");
                        return;
                    }
                }
            }
            if let Some((_, buffer)) = &self.color_buffer {
                surface.attach(Some(buffer), 0, 0);
                surface.damage_buffer(0, 0, i32::MAX, i32::MAX);
                self.root = Root::Color(color);
            }
            // After the new one is attached.
            if let Some((_, buffer)) = old {
                buffer.destroy();
            }
            return;
        };
        if matches!(&self.root, Root::Image(b) if b.serial == image.serial) {
            return;
        }
        surface.attach(Some(image.clean.as_ref().unwrap_or(&image.wl)), 0, 0);
        surface.damage_buffer(0, 0, i32::MAX, i32::MAX);
        // The one it replaces goes after the attach.
        self.root = Root::Image(image);
    }

    /// Show `shown`, fading over `transition` if something made for the
    /// same size is shown already and fades are possible; else at once.
    pub fn present<P: Program>(
        &mut self,
        shown: Shown,
        transition: Duration,
        qh: &wayland_client::QueueHandle<Shell<P>>,
    ) {
        self.swap(shown, transition);
        self.render(qh);
    }

    /// `present`, from the next `render` on.
    pub fn swap(&mut self, shown: Shown, transition: Duration) {
        if self.pending.as_ref() == Some(&shown.content) {
            self.pending = None;
        }
        let same_size = self.shown().is_some_and(|s| s.made_for == shown.made_for);
        let seconds = match (same_size, &self.g.alpha_modifier) {
            (true, Some(_)) => transition.as_secs_f64(),
            _ => 0.0,
        };
        self.fade.show(shown, seconds);
        if self.fade.fading() {
            self.clock.restart();
        }
    }

    /// Ask for a frame callback of the root with its next commit (items
    /// move on with each: app.rs), unless one is on its way.
    pub fn want_frame<P: Program>(&mut self, qh: &wayland_client::QueueHandle<Shell<P>>) {
        if !self.frame_pending && self.size.is_some() {
            let surface = self.layer.wl_surface();
            surface.frame(qh, FrameCallbackData(surface.clone()));
            self.frame_pending = true;
        }
    }

    /// A frame callback of the root fired: a crossfade moves on, from the
    /// next `render` on. Whether there is one.
    pub fn frame(&mut self, time: u32) -> bool {
        self.frame_pending = false;
        if !self.fade.fading() {
            return false;
        }
        let dt = self.clock.tick(time);
        if !self.fade.advance(dt) {
            self.clock.stop();
        }
        true
    }

    /// Put the image shown on the root (without dims), and on its slot
    /// with them, the one fading in on its own, and commit, asking for a
    /// frame while fading.
    pub fn render<P: Program>(&mut self, qh: &wayland_client::QueueHandle<Shell<P>>) {
        let Some((w, h)) = self.size else {
            return;
        };
        self.viewport.set_destination(w as i32, h as i32);
        let rect = IRect {
            x: 0,
            y: 0,
            w: w as i32,
            h: h as i32,
        };
        let incoming = self.fade.incoming();
        let current = match incoming {
            Some((i, _)) => 1 - i,
            None => self.fade.current,
        };
        let shown = self.fade.slot(current).map(|s| s.buffer.clone());
        self.attach_root(shown, qh);
        if let Some((i, _)) = incoming
            && self.raised != i
        {
            self.subs[i].place_above(self.subs[1 - i].surface());
            self.raised = i;
        }
        for (i, sub) in self.subs.iter_mut().enumerate() {
            let alpha = match incoming {
                Some((j, a)) if j == i => Some(a),
                // The one shown, if the root's copy is without its dims.
                _ if i == current => (self.fade.slot(i))
                    .and_then(|s| s.buffer.clean.as_ref())
                    .map(|_| 1.0),
                _ => None,
            };
            match (alpha, self.fade.slot(i)) {
                (Some(alpha), Some(shown)) => {
                    sub.show(&shown.buffer.wl);
                    sub.place(rect);
                    sub.set_alpha(alpha);
                }
                _ => sub.hide(),
            }
            sub.commit();
        }
        let surface = self.layer.wl_surface();
        if self.fade.fading() && !self.frame_pending {
            surface.frame(qh, FrameCallbackData(surface.clone()));
            self.frame_pending = true;
        }
        surface.commit();
    }
}

impl Drop for OutputSurface {
    fn drop(&mut self) {
        // The viewport before its surface; the subsurfaces and the layer
        // surface go with their fields.
        self.viewport.destroy();
        if let Some((_, buffer)) = self.color_buffer.take() {
            buffer.destroy();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn slots(f: &Crossfade<&'static str>) -> [Option<&'static str>; 2] {
        [f.slot(0).copied(), f.slot(1).copied()]
    }

    #[test]
    fn buffers_cover_the_mode() {
        // Scale 1.25: the mode, not 2x.
        assert_eq!(
            buffer_size((3072, 1728), 2, Some((3840, 2160))),
            (3840, 2160)
        );
        assert_eq!(
            buffer_size((1735, 1085), 2, Some((2880, 1800))),
            (2880, 1800)
        );
        // Integer scales.
        assert_eq!(
            buffer_size((1920, 1080), 2, Some((3840, 2160))),
            (3840, 2160)
        );
        assert_eq!(
            buffer_size((1920, 1080), 1, Some((1920, 1080))),
            (1920, 1080)
        );
        // No mode, or one the surface doesn't cover.
        assert_eq!(buffer_size((1920, 1080), 2, None), (3840, 2160));
        assert_eq!(
            buffer_size((1000, 1080), 2, Some((3840, 2160))),
            (2000, 2160)
        );
        assert_eq!(
            buffer_size((1920, 1080), 1, Some((3840, 2160))),
            (1920, 1080)
        );
        assert_eq!(buffer_size((0, 0), 0, Some((0, 0))), (1, 1));
    }

    #[test]
    fn the_first_is_shown_at_once() {
        let mut f = Crossfade::default();
        f.show("a", 0.4);
        assert!(!f.fading());
        assert_eq!(f.slot(f.current()), Some(&"a"));
        assert_eq!(f.last(), Some(&"a"));
    }

    #[test]
    fn fades_and_swaps_roles() {
        let mut f = Crossfade::default();
        f.show("a", 0.0);
        f.show("b", 0.4);
        assert!(f.fading());
        assert_eq!(f.incoming(), Some((1, 0.0)));
        assert_eq!(f.last(), Some(&"b"));
        assert!(f.advance(0.2));
        let (i, a) = f.incoming().unwrap();
        assert_eq!(i, 1);
        assert!((a - 0.5).abs() < 1e-9);
        assert_eq!(slots(&f), [Some("a"), Some("b")]);
        assert!(!f.advance(0.25));
        // The old one is gone; the new one is current.
        assert_eq!(slots(&f), [None, Some("b")]);
        assert_eq!(f.current(), 1);
        assert_eq!(f.incoming(), None);
        // The next fades into slot 0.
        f.show("c", 0.4);
        assert_eq!(f.incoming(), Some((0, 0.0)));
        assert_eq!(slots(&f), [Some("c"), Some("b")]);
    }

    #[test]
    fn zero_transition_cuts() {
        let mut f = Crossfade::default();
        f.show("a", 0.0);
        f.show("b", 0.0);
        assert!(!f.fading());
        assert_eq!(slots(&f), [Some("b"), None]);
        assert!(!f.advance(1.0));
    }

    #[test]
    fn a_change_early_in_a_fade_keeps_the_old_one() {
        let mut f = Crossfade::default();
        f.show("a", 0.0);
        f.show("b", 1.0);
        f.advance(0.1);
        f.show("c", 1.0);
        // "a" was mostly visible: "c" fades in over it, "b" is dropped.
        assert_eq!(f.slot(f.current()), Some(&"a"));
        assert_eq!(f.incoming(), Some((1, 0.0)));
        assert_eq!(slots(&f), [Some("a"), Some("c")]);
    }

    #[test]
    fn a_change_late_in_a_fade_keeps_the_new_one() {
        let mut f = Crossfade::default();
        f.show("a", 0.0);
        f.show("b", 1.0);
        f.advance(0.9);
        f.show("c", 1.0);
        // "b" was mostly visible: it is current, "c" fades in over it.
        assert_eq!(f.slot(f.current()), Some(&"b"));
        assert_eq!(f.incoming(), Some((0, 0.0)));
        assert_eq!(slots(&f), [Some("c"), Some("b")]);
        assert!(!f.advance(1.0));
        assert_eq!(slots(&f), [Some("c"), None]);
    }

    #[test]
    fn a_cut_during_a_fade_ends_it() {
        let mut f = Crossfade::default();
        f.show("a", 0.0);
        f.show("b", 1.0);
        f.advance(0.7);
        f.show("c", 0.0);
        assert!(!f.fading());
        assert_eq!(f.slot(f.current()), Some(&"c"));
        assert_eq!(slots(&f).iter().flatten().count(), 1);
    }

    #[test]
    fn easing() {
        assert_eq!(ease_in_out(0.0), 0.0);
        assert_eq!(ease_in_out(1.0), 1.0);
        assert!((ease_in_out(0.5) - 0.5).abs() < 1e-9);
        assert!(ease_in_out(0.1) < 0.1 && ease_in_out(0.9) > 0.9);
        assert_eq!(ease_in_out(2.0), 1.0);
    }
}
