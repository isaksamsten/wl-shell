//! The dashboard: the wallpaper, blurred, over every window, with the
//! desktop widgets in front of it, as macOS's Dashboard was.
//!
//! ```text
//! layer surface  (overlay or top, anchored to all edges, exclusive zone -1,
//! │               keyboard exclusive while open, namespace
//! │               "wl-wallpaper-dashboard"; input: all of it while open,
//! │               none while it goes)
//! │  buffer: a transparent pixel, viewport → the output's size
//! ├─ veil        subsurface: the wallpaper's glass picture (blurred, a
//! │              quarter of its size), tinted, scaled up
//! └─ widget …    the widgets that show on it (`TreeView`s, moved here
//!                from the wallpaper's root while it is open)
//! ```
//!
//! It is made when asked for and goes once it has gone out, so a closed
//! dashboard costs nothing. The veil is the blur glass boxes are painted
//! from (`Buffer::glass`), so glass on the dashboard matches what is
//! around it. Coming in, the veil fades in and the widgets zoom in from
//! a little larger as they fade in, a beat behind it (`Fade`); going, the
//! same backwards. Each step is one commit of its root, on its frame
//! callbacks. Without alpha-modifier-v1, it comes and goes at once.
//!
//! Without Wayland and tested: `Fade`, `zoom` and `tinted`.

use std::rc::Rc;
use std::sync::Arc;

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
use wl_shell_ui::cache::{color_buffer, shm_buffer};
use wl_shell_ui::{IRect, Rect, Sub};

use crate::config::{self, DashLayer};
use crate::surface::ease_in_out;

/// The layer surface's namespace, for compositor rules.
pub const NAMESPACE: &str = "wl-wallpaper-dashboard";

/// How far into the veil's fade the widgets start (and, going, how
/// early they are gone).
const WIDGETS_LAG: f64 = 0.25;

/// Where the dashboard is between gone (0) and in (1), and which way it
/// goes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Fade {
    at: f64,
    open: bool,
    /// Seconds from one end to the other.
    len: f64,
}

impl Fade {
    /// Gone, about to come in over `len` seconds.
    pub fn new(len: f64) -> Self {
        Self {
            at: 0.0,
            open: true,
            len: len.max(0.0),
        }
    }

    /// Come in, or go; whether that changed which way it goes.
    pub fn set(&mut self, open: bool) -> bool {
        std::mem::replace(&mut self.open, open) != open
    }

    pub fn open(&self) -> bool {
        self.open
    }

    /// Move on by `dt` seconds; whether it still moves.
    pub fn advance(&mut self, dt: f64) -> bool {
        let step = if self.len > 0.0 {
            dt.max(0.0) / self.len
        } else {
            1.0
        };
        self.at = match self.open {
            true => (self.at + step).min(1.0),
            false => (self.at - step).max(0.0),
        };
        self.moving()
    }

    /// Not at the end it goes to.
    pub fn moving(&self) -> bool {
        match self.open {
            true => self.at < 1.0,
            false => self.at > 0.0,
        }
    }

    /// It went out all the way.
    pub fn gone(&self) -> bool {
        !self.open && self.at <= 0.0
    }

    /// The veil's alpha.
    pub fn veil(&self) -> f64 {
        ease_in_out(self.at)
    }

    /// The widgets' progress, 0 to 1: a beat behind the veil.
    pub fn widgets(&self) -> f64 {
        ease_in_out((self.at - WIDGETS_LAG) / (1.0 - WIDGETS_LAG))
    }
}

/// `r` scaled by `s` about `center`.
pub fn zoom(r: Rect, center: (f64, f64), s: f64) -> Rect {
    let (cx, cy) = center;
    Rect::new(cx + (r.x - cx) * s, cy + (r.y - cy) * s, r.w * s, r.h * s)
}

/// The scale of the widgets at `progress` (0 to 1), starting at `zoom`.
pub fn scale(zoom: f64, progress: f64) -> f64 {
    1.0 + (zoom - 1.0) * (1.0 - progress.clamp(0.0, 1.0))
}

/// `img` (premultiplied BGRA) with the 0xRRGGBBAA `tint` over it,
/// opaque.
pub fn tinted(img: &Image, tint: u32) -> Image {
    let [r, g, b, a] = tint.to_be_bytes().map(|c| c as u32);
    let mix = |c: u8, t: u32| ((t * a + c as u32 * (255 - a) + 127) / 255) as u8;
    let mut data = img.data.clone();
    for px in data.as_chunks_mut::<4>().0 {
        *px = [mix(px[0], b), mix(px[1], g), mix(px[2], r), 255];
    }
    Image {
        width: img.width,
        height: img.height,
        data,
    }
}

/// What the veil shows: a wallpaper's glass picture, or a color.
#[derive(Clone, Debug)]
pub enum Veil {
    Picture(Arc<Image>),
    Color(u32),
}

impl Veil {
    fn same(&self, other: &Veil) -> bool {
        match (self, other) {
            (Veil::Picture(a), Veil::Picture(b)) => Arc::ptr_eq(a, b),
            (Veil::Color(a), Veil::Color(b)) => a == b,
            _ => false,
        }
    }
}

pub struct Dashboard {
    g: Rc<Globals>,
    /// Before the layer surface, so it goes first.
    veil: Sub,
    layer: LayerSurface,
    viewport: WpViewport,
    /// The transparent pixel on the root.
    root: Option<WlBuffer>,
    /// What the veil shows, its tint, and its buffer.
    shown: Option<(Veil, u32, WlBuffer)>,
    pub fade: Fade,
    /// How much larger the widgets start.
    pub zoom: f64,
    pub tint: u32,
    /// Logical size, once configured.
    pub size: Option<(u32, u32)>,
    clock: FrameClock,
    frame_pending: bool,
    /// `want_frame` asked for one.
    wants_frame: bool,
    /// Something changed since the last commit.
    pub dirty: bool,
}

impl Dashboard {
    /// A dashboard on `output`, coming in once the compositor configures
    /// it.
    pub fn new<P: Program>(
        g: Rc<Globals>,
        output: &WlOutput,
        settings: &config::Dashboard,
        qh: &wayland_client::QueueHandle<Shell<P>>,
    ) -> std::io::Result<Self> {
        // Its subsurfaces take no input: the root takes it all.
        let no_input = Region::new(&g.compositor).map_err(std::io::Error::other)?;
        let surface = g.compositor.create_surface(qh);
        let viewport = g.viewporter.get_viewport(&surface, qh, Ignore);
        let layer = g.layer_shell.create_layer_surface(
            qh,
            surface,
            match settings.layer {
                DashLayer::Overlay => Layer::Overlay,
                DashLayer::Top => Layer::Top,
            },
            Some(NAMESPACE),
            Some(output),
        );
        layer.set_anchor(Anchor::TOP | Anchor::BOTTOM | Anchor::LEFT | Anchor::RIGHT);
        layer.set_size(0, 0);
        layer.set_exclusive_zone(-1);
        layer.set_keyboard_interactivity(KeyboardInteractivity::Exclusive);
        let veil = Sub::new(&g, layer.wl_surface(), &no_input, qh);
        layer.commit();
        // No fade without alpha.
        let len = match &g.alpha_modifier {
            Some(_) => settings.transition as f64 / 1000.0,
            None => 0.0,
        };
        Ok(Self {
            g,
            veil,
            layer,
            viewport,
            root: None,
            shown: None,
            fade: Fade::new(len),
            zoom: settings.zoom,
            tint: settings.tint,
            size: None,
            clock: FrameClock::default(),
            frame_pending: false,
            wants_frame: false,
            dirty: true,
        })
    }

    pub fn surface(&self) -> &WlSurface {
        self.layer.wl_surface()
    }

    /// The veil's surface: its widgets go above it.
    pub fn veil_surface(&self) -> &WlSurface {
        self.veil.surface()
    }

    pub fn is(&self, layer: &LayerSurface) -> bool {
        self.layer.wl_surface() == layer.wl_surface()
    }

    /// Its root, once configured: what its widgets go on.
    pub fn root(&self) -> Option<&WlSurface> {
        self.size.map(|_| self.layer.wl_surface())
    }

    /// The compositor says how large it is.
    pub fn configure<P: Program>(
        &mut self,
        (w, h): (u32, u32),
        qh: &wayland_client::QueueHandle<Shell<P>>,
    ) {
        if self.size.is_none() {
            self.clock.restart();
        }
        self.size = Some((w.max(1), h.max(1)));
        if self.root.is_none() {
            match color_buffer(&self.g, 0x00000000, qh) {
                Ok(buffer) => {
                    let surface = self.layer.wl_surface();
                    surface.attach(Some(&buffer), 0, 0);
                    surface.damage_buffer(0, 0, i32::MAX, i32::MAX);
                    self.root = Some(buffer);
                }
                Err(e) => warn!("dashboard: {e}"),
            }
        }
        self.dirty = true;
    }

    /// Come in, or go: while it goes, it takes neither the pointer nor
    /// the keyboard. Whether that changed anything.
    pub fn set_open(&mut self, open: bool) -> bool {
        if !self.fade.set(open) {
            return false;
        }
        let surface = self.layer.wl_surface();
        if open {
            surface.set_input_region(None);
            (self.layer).set_keyboard_interactivity(KeyboardInteractivity::Exclusive);
        } else {
            match Region::new(&self.g.compositor) {
                // Copied: the region goes at the end.
                Ok(none) => surface.set_input_region(Some(none.wl_region())),
                Err(e) => warn!("dashboard: {e}"),
            }
            (self.layer).set_keyboard_interactivity(KeyboardInteractivity::None);
        }
        self.clock.restart();
        self.dirty = true;
        true
    }

    /// The config changed: how it zooms, its tint and how long it takes
    /// from now on (the layer stays until it is made again).
    pub fn settle(&mut self, settings: &config::Dashboard) {
        self.zoom = settings.zoom;
        if self.tint != settings.tint {
            self.tint = settings.tint;
            self.dirty = true;
        }
        if self.g.alpha_modifier.is_some() {
            self.fade.len = settings.transition as f64 / 1000.0;
        }
    }

    /// Show `veil` (tinted with `tint`), if it isn't shown already.
    pub fn set_veil<P: Program>(&mut self, veil: Veil, qh: &wayland_client::QueueHandle<Shell<P>>) {
        let tint = self.tint;
        if (self.shown.as_ref()).is_some_and(|(v, t, _)| v.same(&veil) && *t == tint) {
            return;
        }
        let buffer = match &veil {
            Veil::Picture(img) => shm_buffer(&self.g, &tinted(img, tint), qh),
            Veil::Color(c) => {
                let [r, g, b, _] = c.to_be_bytes();
                let px = Image {
                    width: 1,
                    height: 1,
                    data: vec![b, g, r, 255],
                };
                let [b, g, r, _] = tinted(&px, tint).data[..] else {
                    unreachable!("one pixel")
                };
                color_buffer(&self.g, u32::from_be_bytes([r, g, b, 255]), qh)
            }
        };
        match buffer {
            Ok(buffer) => {
                if let Some((_, _, old)) = self.shown.replace((veil, tint, buffer)) {
                    // Attached until the next commit: the compositor has
                    // its contents.
                    old.destroy();
                }
                self.dirty = true;
            }
            Err(e) => warn!("dashboard: {e}"),
        }
    }

    /// Its frame callback: the fade moves on. Whether it moves still.
    pub fn frame(&mut self, time: u32) -> bool {
        self.frame_pending = false;
        let dt = self.clock.tick(time);
        let moving = self.fade.advance(dt);
        if !moving {
            self.clock.stop();
        }
        self.dirty = true;
        moving
    }

    /// Ask for a frame callback with the next commit even if the fade
    /// doesn't move: items on it move (app.rs).
    pub fn want_frame(&mut self) {
        self.dirty = true;
        self.wants_frame = true;
    }

    /// The veil as the fade is, and a commit of the root (with its
    /// widgets' subsurfaces), asking for a frame while it moves. Once
    /// configured.
    pub fn render<P: Program>(&mut self, qh: &wayland_client::QueueHandle<Shell<P>>) {
        let Some((w, h)) = self.size else {
            return;
        };
        self.dirty = false;
        self.viewport.set_destination(w as i32, h as i32);
        let alpha = self.fade.veil();
        match &self.shown {
            Some((_, _, buffer)) if alpha > 0.0 => {
                self.veil.show(buffer);
                self.veil.place(IRect {
                    x: 0,
                    y: 0,
                    w: w as i32,
                    h: h as i32,
                });
                self.veil.set_alpha(alpha);
            }
            _ => self.veil.hide(),
        }
        self.veil.commit();
        let surface = self.layer.wl_surface();
        let wants = std::mem::take(&mut self.wants_frame);
        if (self.fade.moving() || wants) && !self.frame_pending {
            surface.frame(qh, FrameCallbackData(surface.clone()));
            self.frame_pending = true;
        }
        surface.commit();
    }
}

impl Drop for Dashboard {
    fn drop(&mut self) {
        // The viewport before its surface; the veil and the layer surface
        // go with their fields.
        self.viewport.destroy();
        if let Some(buffer) = self.root.take() {
            buffer.destroy();
        }
        if let Some((_, _, buffer)) = self.shown.take() {
            buffer.destroy();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn comes_in_and_goes() {
        let mut f = Fade::new(0.4);
        assert!(f.open() && f.moving() && !f.gone());
        assert_eq!((f.veil(), f.widgets()), (0.0, 0.0));
        assert!(f.advance(0.1));
        // The widgets wait for the veil.
        assert!(f.veil() > 0.0);
        assert_eq!(f.widgets(), 0.0);
        assert!(f.advance(0.1));
        assert!(f.widgets() > 0.0 && f.widgets() < f.veil());
        assert!(!f.advance(0.3));
        assert_eq!((f.veil(), f.widgets()), (1.0, 1.0));
        // Asked again: nothing changes.
        assert!(!f.set(true));
        // Going: the widgets first.
        assert!(f.set(false));
        assert!(f.moving());
        f.advance(0.1);
        assert!(f.widgets() < f.veil());
        // Back in, halfway.
        assert!(f.set(true));
        f.advance(0.05);
        assert!(f.moving() && f.veil() < 1.0);
        assert!(f.set(false));
        assert!(!f.advance(1.0));
        assert!(f.gone());
        assert_eq!(f.veil(), 0.0);
    }

    #[test]
    fn without_a_transition_it_jumps() {
        let mut f = Fade::new(0.0);
        assert!(!f.advance(0.0));
        assert_eq!(f.veil(), 1.0);
        f.set(false);
        assert!(!f.advance(0.0));
        assert!(f.gone());
    }

    #[test]
    fn zooms_about_the_center() {
        let r = Rect::new(100.0, 50.0, 200.0, 100.0);
        assert_eq!(zoom(r, (200.0, 100.0), 1.0), r);
        let z = zoom(r, (200.0, 100.0), 1.5);
        assert_eq!(z, Rect::new(50.0, 25.0, 300.0, 150.0));
        // A part of the tree moves away from its center.
        let part = Rect::new(250.0, 100.0, 10.0, 10.0);
        assert_eq!(
            zoom(part, (200.0, 100.0), 2.0),
            Rect::new(300.0, 100.0, 20.0, 20.0)
        );
        assert_eq!(scale(1.2, 0.0), 1.2);
        assert_eq!(scale(1.2, 1.0), 1.0);
        assert!((scale(1.2, 0.5) - 1.1).abs() < 1e-9);
    }

    #[test]
    fn tints() {
        let img = Image {
            width: 2,
            height: 1,
            data: vec![255, 255, 255, 255, 0, 0, 0, 255],
        };
        assert_eq!(tinted(&img, 0x00000000).data, img.data);
        // Black at a half over white, and over black.
        assert_eq!(
            tinted(&img, 0x00000080).data,
            [127, 127, 127, 255, 0, 0, 0, 255]
        );
        // Red, opaque: red everywhere (BGRA).
        assert_eq!(
            tinted(&img, 0xff0000ff).data,
            [0, 0, 255, 255, 0, 0, 255, 255]
        );
    }
}
