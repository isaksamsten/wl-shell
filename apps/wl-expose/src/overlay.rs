//! Full-screen layer surface: a card on an opaque background, with one
//! subsurface per window thumbnail on it.
//!
//! The main surface shows the background color, or the config's background
//! image blurred and tinted with it. The card shows wl-wallpaper's picture
//! of the output (its wallpaper and widgets) if it sent one, which the
//! overlay waits for before mapping (`wait_for_wallpaper`), with the plain
//! color around it; else the config's image. Above the main surface are
//! the card's shadow, the card, and over the card a screenshot of the
//! output. The two start at full size and shrink all the way into place
//! over the background. Everything else is in
//! `content`, a transparent subsurface that hides it all until the
//! thumbnails start spreading out. With wp_alpha_modifier_v1, that starts
//! early in the shrink, as the screenshot fades out and the thumbnails fade
//! in; otherwise the screenshot disappears at once near its end. Thumbnails
//! of windows the window stream placed on the output start as their
//! windows in the screenshot, stacked like them (opening.rs); the others
//! start smaller, pulled toward the center.
//!
//! Colors are single-pixel buffers (or 1x1 shm buffers if the compositor
//! lacks wp_single_pixel_buffer_manager_v1) scaled with viewports;
//! thumbnails attach the capture buffers directly and let the compositor
//! scale them. Shadows are up to four shm strips around each thumbnail,
//! below every thumbnail. App icons (shm, one buffer per app) sit on the
//! thumbnails' bottom edges, above every thumbnail, and the selected
//! window's title pill is above everything. Icons and pills are rendered by
//! the worker thread and attached when they arrive. The selected thumbnail
//! is raised above the others and zoomed (animated on frame callbacks, like
//! the opening), its shadow and icon following it. With a `close-command`,
//! the selected window gets a close button on its top-right corner, on top
//! of everything. All subsurfaces have an empty input region, so pointer
//! events arrive on the main surface and are hit-tested here.
//!
//! Closing (picking or cancelling) gives up the keyboard and input first,
//! so the result can be acted on right away. When the window stream says
//! where the windows are, the opening then plays backwards: the card grows
//! back to the output and the thumbnails return to their windows, the
//! picked one on top, and once there it goes at once: it matches the
//! desktop then, while fading would show what is below each surface
//! through it (alpha is per surface). Otherwise it fades out (with
//! wp_alpha_modifier_v1; else it goes at once).
//!
//! A window whose close was requested shrinks and dims until it goes. A
//! closed window's thumbnail shrinks and fades out, and the others move to
//! their new places.

use std::cell::RefCell;
use std::collections::HashMap;
use std::os::fd::AsFd;
use std::rc::Rc;
use std::sync::atomic::{AtomicU8, Ordering};
use std::time::{Duration, Instant};

use smithay_client_toolkit::{
    compositor::{FrameCallbackData, Region},
    dispatch2::Dispatch2,
    globals::ProvidesBoundGlobal,
    shell::{
        WaylandSurface,
        wlr_layer::{Anchor, KeyboardInteractivity, Layer, LayerSurface},
    },
    shm::raw::RawPool,
};
use wayland_client::{
    Connection, Proxy, QueueHandle,
    protocol::{
        wl_buffer::WlBuffer, wl_output::Transform, wl_output::WlOutput, wl_shm,
        wl_subsurface::WlSubsurface, wl_surface::WlSurface,
    },
};
use wayland_protocols::{
    ext::foreign_toplevel_list::v1::client::ext_foreign_toplevel_handle_v1::ExtForeignToplevelHandleV1,
    wp::{
        alpha_modifier::v1::client::wp_alpha_modifier_surface_v1::WpAlphaModifierSurfaceV1,
        viewporter::client::wp_viewport::WpViewport,
    },
};

use wl_shell_core::capture::{Capture, CaptureEvent, CaptureId, Frame};
use wl_shell_core::globals::{Globals, Ignore};
use wl_shell_core::toplevel::Toplevel;
use wl_shell_core::windows::Placed;
use wl_shell_core::{FrameClock, Shell};
use wl_shell_daemon::SharedImage;
use wl_shell_log::warn;
use wl_shell_render::worker::PillRequest;
use wl_shell_render::{Image, blur, icons, shadow, text};

use crate::app::Expose;
use crate::assets::Assets;
use crate::close_button;
use crate::config::Config;
use crate::ipc::Request;
use crate::layout::{self, Dir};
use crate::opening::{self, Start};

type Qh = QueueHandle<Shell<Expose>>;

/// Layout size of a window whose capture size is not known yet.
const DEFAULT_SIZE: (f64, f64) = (800.0, 500.0);

/// Space between the icon and the title pill, logical pixels.
const PILL_GAP: i32 = 6;

/// A layout rect in surface-local logical pixels.
#[derive(Clone, Copy, Debug, Default)]
pub struct IRect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl IRect {
    fn contains(&self, x: f64, y: f64) -> bool {
        x >= self.x as f64
            && x < (self.x + self.w) as f64
            && y >= self.y as f64
            && y < (self.y + self.h) as f64
    }
}

/// `r` rounded to whole pixels by its edges, so neighbors never overlap
/// or leave gaps; at least 1x1.
fn round_edges(r: layout::Rect) -> IRect {
    let (x0, y0) = (r.x.round() as i32, r.y.round() as i32);
    let (x1, y1) = ((r.x + r.w).round() as i32, (r.y + r.h).round() as i32);
    IRect {
        x: x0,
        y: y0,
        w: (x1 - x0).max(1),
        h: (y1 - y0).max(1),
    }
}

/// A desync subsurface scaled with a viewport, without input.
struct Sub {
    surface: WlSurface,
    subsurface: WlSubsurface,
    viewport: WpViewport,
    /// While it is faded in or out.
    alpha: Option<WpAlphaModifierSurfaceV1>,
}

impl Sub {
    fn new(g: &Globals, parent: &WlSurface, no_input: &Region, qh: &Qh) -> Self {
        let (subsurface, surface) = g.subcompositor.create_subsurface(parent.clone(), qh);
        subsurface.set_desync();
        let viewport = g.viewporter.get_viewport(&surface, qh, Ignore);
        surface.set_input_region(Some(no_input.wl_region()));
        Self {
            surface,
            subsurface,
            viewport,
            alpha: None,
        }
    }

    /// Start fading: show it at `a` (0 to 1) from the next commit. False
    /// without wp_alpha_modifier_v1.
    fn start_fade(&mut self, g: &Globals, a: f64, qh: &Qh) -> bool {
        let Some(manager) = &g.alpha_modifier else {
            return false;
        };
        if self.alpha.is_none() {
            self.alpha = Some(manager.get_surface(&self.surface, qh, Ignore));
        }
        self.set_alpha(a);
        true
    }

    /// Show it at `a` (0 to 1) from the next commit, while fading.
    fn set_alpha(&self, a: f64) {
        if let Some(alpha) = &self.alpha {
            alpha.set_multiplier((a.clamp(0.0, 1.0) * u32::MAX as f64).round() as u32);
        }
    }

    /// Stop fading: fully opaque again from the next commit.
    fn end_fade(&mut self) {
        if let Some(alpha) = self.alpha.take() {
            alpha.destroy();
        }
    }

    fn attach(&self, buffer: &WlBuffer) {
        self.surface.attach(Some(buffer), 0, 0);
        self.surface.damage_buffer(0, 0, i32::MAX, i32::MAX);
    }

    fn place(&self, r: IRect) {
        self.subsurface.set_position(r.x, r.y);
        self.viewport.set_destination(r.w, r.h);
    }
}

impl Drop for Sub {
    fn drop(&mut self) {
        // Before the surface, or it is a protocol error.
        self.end_fade();
        self.viewport.destroy();
        self.subsurface.destroy();
        self.surface.destroy();
    }
}

/// What a thumbnail currently shows.
#[derive(Clone, Copy, PartialEq)]
struct Shown {
    width: u32,
    height: u32,
    transform: Transform,
}

fn transform_swaps(t: Transform) -> bool {
    u32::from(t) & 1 != 0 // 90 and 270, flipped or not
}

/// A window's shadow: top, bottom, left and right strips.
struct Shadow {
    strips: [Sub; 4],
    /// The attached buffers.
    buffers: [Option<WlBuffer>; 4],
    /// Strip rects relative to the thumbnail.
    rects: [Option<shadow::Rect>; 4],
    /// Thumbnail size and scale the buffers were rendered for.
    rendered: Option<(i32, i32, i32)>,
}

impl Shadow {
    fn new(g: &Globals, parent: &WlSurface, no_input: &Region, qh: &Qh) -> Self {
        Self {
            strips: std::array::from_fn(|_| Sub::new(g, parent, no_input, qh)),
            buffers: Default::default(),
            rects: [None; 4],
            rendered: None,
        }
    }

    /// Render the shadow of a `w`x`h` thumbnail, unless it already is at
    /// this scale. Committed by `place`.
    fn render(
        &mut self,
        g: &Globals,
        settings: &shadow::Settings,
        (w, h): (i32, i32),
        scale: i32,
        qh: &Qh,
    ) {
        let key = (w, h, scale);
        if self.rendered != Some(key) {
            self.rendered = Some(key);
            let strips = shadow::render(w, h, settings, scale);
            for (k, strip) in strips.into_iter().enumerate() {
                if let Some(old) = self.buffers[k].take() {
                    retire(&old);
                }
                let buffer = strip.as_ref().and_then(|s| match strip_buffer(g, s, qh) {
                    Ok(b) => Some(b),
                    Err(e) => {
                        warn!("shadow buffer: {e}");
                        None
                    }
                });
                let sub = &self.strips[k];
                match &buffer {
                    Some(b) => sub.attach(b),
                    None => sub.surface.attach(None, 0, 0),
                }
                self.rects[k] = buffer.is_some().then(|| strip.unwrap().rect);
                self.buffers[k] = buffer;
            }
        }
    }

    /// Follow the thumbnail laid out at `base` and shown at `shown`: the
    /// strips are scaled like the thumbnail rather than re-rendered.
    fn place(&self, base: IRect, shown: IRect) {
        let zx = shown.w as f64 / base.w as f64;
        let zy = shown.h as f64 / base.h as f64;
        let edge = |v: i32, z: f64| (v as f64 * z).round() as i32;
        for (sub, rect) in self.strips.iter().zip(self.rects) {
            if let Some(s) = rect {
                let (x0, y0) = (edge(s.x, zx), edge(s.y, zy));
                let (x1, y1) = (edge(s.x + s.w, zx), edge(s.y + s.h, zy));
                sub.place(IRect {
                    x: shown.x + x0,
                    y: shown.y + y0,
                    w: (x1 - x0).max(1),
                    h: (y1 - y0).max(1),
                });
            }
            sub.surface.commit();
        }
    }
}

impl Drop for Shadow {
    fn drop(&mut self) {
        // Like capture buffers, attached ones may be destroyed right away.
        for buffer in self.buffers.iter().flatten() {
            buffer.destroy();
        }
    }
}

/// An shm buffer holding premultiplied ARGB8888 `pixels`. The pool is gone
/// once this returns; the buffer keeps the memory alive.
fn shm_buffer<U>(
    g: &Globals,
    width: u32,
    height: u32,
    pixels: &[u8],
    data: U,
    qh: &Qh,
) -> std::io::Result<WlBuffer>
where
    Shell<Expose>: wayland_client::Dispatch<WlBuffer, U>,
    U: Send + Sync + 'static,
{
    let len = pixels.len();
    if len > i32::MAX as usize || len != width as usize * height as usize * 4 || len == 0 {
        return Err(std::io::Error::other("bad buffer size"));
    }
    let mut pool = RawPool::new(len, &g.shm).map_err(std::io::Error::other)?;
    pool.mmap()[..len].copy_from_slice(pixels);
    Ok(pool.create_buffer(
        0,
        width as i32,
        height as i32,
        width as i32 * 4,
        wl_shm::Format::Argb8888,
        data,
        qh,
    ))
}

fn strip_buffer(g: &Globals, strip: &shadow::Strip, qh: &Qh) -> std::io::Result<WlBuffer> {
    let data = OnceBuffer::default();
    shm_buffer(g, strip.width, strip.height, &strip.pixels, data, qh)
}

/// User data of a buffer that is attached once and replaced later (shadow
/// strips, title pills): it is destroyed once it is both replaced (retired)
/// and released by the compositor, whichever comes last.
#[derive(Default)]
struct OnceBuffer(AtomicU8);

const RELEASED: u8 = 1;
const RETIRED: u8 = 2;

fn retire(buffer: &WlBuffer) {
    if let Some(data) = buffer.data::<OnceBuffer>()
        && data.0.fetch_or(RETIRED, Ordering::Relaxed) & RELEASED != 0
    {
        buffer.destroy();
    }
}

impl<D> Dispatch2<WlBuffer, D> for OnceBuffer {
    fn event(
        &self,
        _: &mut D,
        buffer: &WlBuffer,
        _: wayland_client::protocol::wl_buffer::Event,
        _: &Connection,
        _: &QueueHandle<D>,
    ) {
        // The only event is release. Each buffer is attached exactly once.
        if self.0.fetch_or(RELEASED, Ordering::Relaxed) & RETIRED != 0 {
            buffer.destroy();
        }
    }
}

pub struct Window {
    pub id: CaptureId,
    pub handle: ExtForeignToplevelHandleV1,
    pub identifier: String,
    app_id: String,
    title: String,
    capture: Capture,
    sub: Sub,
    /// None with shadows disabled.
    shadow: Option<Shadow>,
    /// None with icons disabled.
    icon: Option<Icon>,
    /// Where the layout put the thumbnail, unzoomed.
    pub rect: IRect,
    /// The capture frame attached to the thumbnail; None: the placeholder.
    shown: Option<Shown>,
    /// Current zoom factor; 1: unzoomed.
    zoom: f64,
    /// The running zoom animation, if any.
    anim: Option<ZoomAnim>,
    /// Where its window is on the output, to open from and, closing
    /// backwards, to return to; None: unknown.
    start: Option<Start>,
    /// Moving to a new place after a relayout, if it is.
    moving: Option<Move>,
    /// Its close was requested: shown shrunk and dimmed until it goes.
    pending_close: bool,
}

/// A zoom animation from `from` to `to`, started at `start`.
#[derive(Clone, Copy)]
struct ZoomAnim {
    from: f64,
    to: f64,
    start: Instant,
}

impl ZoomAnim {
    /// The zoom at `now`, eased out (cubic); None once finished.
    fn at(&self, now: Instant, duration: Duration) -> Option<f64> {
        let t = now.saturating_duration_since(self.start).as_secs_f64();
        let t = t / duration.as_secs_f64().max(f64::MIN_POSITIVE);
        (t < 1.0).then(|| {
            let e = 1.0 - (1.0 - t).powi(3);
            self.from + (self.to - self.from) * e
        })
    }
}

/// A thumbnail on its way from `from` to where it is laid out (zoomed),
/// after a relayout.
#[derive(Clone, Copy)]
struct Move {
    from: layout::Rect,
    /// Set on the first frame.
    start: Option<Instant>,
    /// How far it is, eased, 0 to 1.
    eased: f64,
}

/// How long thumbnails take to move to their new places.
const MOVE_DURATION: Duration = Duration::from_millis(250);

/// A closed window's thumbnail on its way out: it shrinks around its
/// center and fades.
struct Leaving {
    win: Window,
    /// Where it was shown when it closed.
    from: IRect,
    /// Set on the first frame.
    start: Option<Instant>,
    /// How far it is, 0 to 1.
    t: f64,
}

/// How long a closed window's thumbnail takes to go, and how small it gets.
const LEAVE_DURATION: Duration = Duration::from_millis(180);
const LEAVE_SCALE: f64 = 0.85;

impl Leaving {
    fn rect(&self) -> IRect {
        scaled(self.from, 1.0 - (1.0 - LEAVE_SCALE) * ease_out(self.t))
    }

    fn alpha(&self) -> f64 {
        1.0 - smoothstep(self.t)
    }
}

/// The zoom of a window whose close was requested, and its opacity there:
/// it dims as it shrinks.
const PENDING_ZOOM: f64 = 0.92;
const PENDING_ALPHA: f64 = 0.55;

/// `r` scaled by `s` around its center.
fn scaled(r: IRect, s: f64) -> IRect {
    let (cx, cy) = (r.x as f64 + r.w as f64 / 2.0, r.y as f64 + r.h as f64 / 2.0);
    let (w, h) = (r.w as f64 * s, r.h as f64 * s);
    round_edges(layout::Rect::new(cx - w / 2.0, cy - h / 2.0, w, h))
}

fn rect_f(r: IRect) -> layout::Rect {
    layout::Rect::new(r.x as f64, r.y as f64, r.w as f64, r.h as f64)
}

/// A window's app icon, centered on the thumbnail's bottom edge.
struct Icon {
    sub: Sub,
    rect: IRect,
    /// The icon attached, if any.
    attached: Option<icons::Key>,
}

impl Window {
    /// Every subsurface of the window that shows something.
    fn subs(&mut self) -> impl Iterator<Item = &mut Sub> {
        std::iter::once(&mut self.sub)
            .chain(self.shadow.iter_mut().flat_map(|s| s.strips.iter_mut()))
            .chain(self.icon.iter_mut().map(|i| &mut i.sub))
    }

    /// Its opacity from being shrunk for a requested close; 1 otherwise.
    fn dim(&self) -> f64 {
        if self.zoom >= 1.0 {
            return 1.0;
        }
        let k = ((1.0 - self.zoom) / (1.0 - PENDING_ZOOM)).clamp(0.0, 1.0);
        1.0 - (1.0 - PENDING_ALPHA) * k
    }

    /// Logical size of the window's content, for the layout.
    fn size(&self, scale: i32) -> layout::Item {
        let (w, h, transform) = match (self.shown, self.capture.size()) {
            (Some(s), _) => (s.width, s.height, s.transform),
            (None, Some((w, h))) => (w, h, Transform::Normal),
            (None, None) => {
                return layout::Item {
                    w: DEFAULT_SIZE.0,
                    h: DEFAULT_SIZE.1,
                };
            }
        };
        let (w, h) = if transform_swaps(transform) {
            (h, w)
        } else {
            (w, h)
        };
        // Capture sizes are in buffer pixels; never show windows larger than
        // their real size on a scaled output.
        let scale = scale as f64;
        layout::Item {
            w: w as f64 / scale,
            h: h as f64 / scale,
        }
    }
}

struct Style {
    gap: f64,
    margin: f64,
    /// Zoom factor of the selected thumbnail; 1: none.
    zoom: f64,
    zoom_duration: Duration,
    max_scale: f64,
    shadow: Option<shadow::Settings>,
    /// Logical pixels; 0: no icons.
    icon_size: i32,
    icon_theme: Option<String>,
    icon_shadow: Option<shadow::IconShadow>,
    /// For letter icons.
    font: String,
    /// None: no title pill.
    title: Option<text::Style>,
    /// The opening transition; 0: none.
    open_duration: Duration,
    /// The closing transition; 0: none.
    close_duration: Duration,
    /// Card size relative to the output.
    card_scale: f64,
    /// The background color; with a wallpaper, its tint.
    background: u32,
    background_blur: u32,
    /// The close button.
    close: close_button::Look,
}

impl Style {
    /// How far the icon reaches below the thumbnail: the lower half.
    fn icon_below(&self) -> i32 {
        self.icon_size - self.icon_size / 2
    }

    /// How far below the thumbnail the title pill starts.
    fn pill_offset(&self) -> i32 {
        self.icon_below() + PILL_GAP
    }

    /// Space the layout keeps free below each thumbnail: the lower half of
    /// the icon, then the title pill.
    fn below(&self) -> f64 {
        match &self.title {
            Some(t) => (self.pill_offset() + text::pill_height(t.size)) as f64,
            None => self.icon_below() as f64,
        }
    }

    /// The icon of a thumbnail shown at `shown`: centered on its bottom edge.
    fn icon_rect(&self, shown: IRect) -> IRect {
        let s = self.icon_size;
        IRect {
            x: shown.x + (shown.w - s) / 2,
            y: shown.y + shown.h - s / 2,
            w: s,
            h: s,
        }
    }
}

/// Place `win`'s thumbnail, shadow and icon for the thumbnail shown at
/// `shown`, and commit them.
fn place_parts(win: &mut Window, shown: IRect, style: &Style) {
    let icon_rect = style.icon_rect(shown);
    // The icon's image reaches past it by its shadow.
    let pad = style.icon_shadow.map_or(0, |s| s.pad());
    win.sub.place(shown);
    win.sub.surface.commit();
    if let Some(sh) = &win.shadow {
        sh.place(win.rect, shown);
    }
    if let Some(icon) = &mut win.icon {
        icon.rect = icon_rect;
        icon.sub.place(IRect {
            x: icon_rect.x - pad,
            y: icon_rect.y - pad,
            w: icon_rect.w + 2 * pad,
            h: icon_rect.h + 2 * pad,
        });
        icon.sub.surface.commit();
    }
}

/// The title pill on screen: what it shows and where.
struct ShownPill {
    window: CaptureId,
    request: PillRequest,
    buffer: WlBuffer,
    width: i32,
    height: i32,
}

/// A background image in an shm buffer, shared by every overlay of a daemon,
/// with its blurred backgrounds.
pub struct Wallpaper {
    buffer: WlBuffer,
    width: u32,
    height: u32,
    /// Holds the pixels, which the blurred backgrounds are made from.
    pixels: Pixels,
    /// Whether it is also shown around the card, blurred and tinted (the
    /// config's image); else the background color is.
    backdrop: bool,
    /// Blurred backgrounds, most recently used first.
    blurred: RefCell<Vec<(BlurKey, WlBuffer)>>,
}

/// A wallpaper's pixels: decoded here, or wl-wallpaper's picture.
enum Pixels {
    Pool(RefCell<RawPool>),
    Shared(SharedImage),
}

impl Pixels {
    /// Read the first `len` bytes.
    fn with_data<R>(&self, len: usize, f: impl FnOnce(&[u8]) -> R) -> R {
        match self {
            Pixels::Pool(pool) => f(&pool.borrow_mut().mmap()[..len]),
            Pixels::Shared(img) => f(&img.data()[..len]),
        }
    }
}

/// What a blurred background was made for: output size, blur and tint.
type BlurKey = (u32, u32, u32, u32);

/// Blurred backgrounds kept per wallpaper (outputs of different sizes).
const MAX_BLURRED: usize = 4;

impl Wallpaper {
    pub fn new(g: &Globals, img: &Image, qh: &Qh) -> std::io::Result<Self> {
        let mut pool = RawPool::new(img.data.len(), &g.shm).map_err(std::io::Error::other)?;
        pool.mmap()[..img.data.len()].copy_from_slice(&img.data);
        let (w, h) = (img.width as i32, img.height as i32);
        let buffer =
            pool.create_buffer(0, w, h, img.stride(), wl_shm::Format::Argb8888, Ignore, qh);
        Ok(Self {
            buffer,
            width: img.width,
            height: img.height,
            pixels: Pixels::Pool(RefCell::new(pool)),
            backdrop: true,
            blurred: RefCell::new(Vec::new()),
        })
    }

    /// wl-wallpaper's picture of an output, shown from the memory it
    /// shares: nothing is copied.
    pub fn shared(g: &Globals, img: SharedImage, qh: &Qh) -> std::io::Result<Self> {
        let shm = g.shm.bound_global().map_err(std::io::Error::other)?;
        let pool = shm.create_pool(img.as_fd(), img.len() as i32, qh, Ignore);
        let (w, h, stride) = (img.width as i32, img.height as i32, img.stride() as i32);
        let format = wl_shm::Format::Argb8888;
        let buffer = pool.create_buffer(0, w, h, stride, format, qh, Ignore);
        // The buffer keeps the memory.
        pool.destroy();
        Ok(Self {
            buffer,
            width: img.width,
            height: img.height,
            pixels: Pixels::Shared(img),
            backdrop: false,
            blurred: RefCell::new(Vec::new()),
        })
    }

    /// The viewport source that makes the image cover a `w`x`h` rect.
    fn cover(&self, w: u32, h: u32) -> (f64, f64, f64, f64) {
        wl_shell_render::fit::cover(self.width, self.height, w, h)
    }

    /// The image blurred by `blur` with `tint` over it, for a `w`x`h`
    /// output, to be scaled up to it; made once and cached.
    fn blurred(
        &self,
        g: &Globals,
        (w, h): (u32, u32),
        blur: u32,
        tint: u32,
        qh: &Qh,
    ) -> std::io::Result<WlBuffer> {
        let key = (w, h, blur, tint);
        let mut cache = self.blurred.borrow_mut();
        if let Some(i) = cache.iter().position(|(k, _)| *k == key) {
            let entry = cache.remove(i);
            let buffer = entry.1.clone();
            cache.insert(0, entry);
            return Ok(buffer);
        }
        let len = self.width as usize * self.height as usize * 4;
        let img = self.pixels.with_data(len, |data| {
            let pixels = blur::Pixels {
                width: self.width,
                height: self.height,
                data,
            };
            blur::blurred(pixels, w, h, blur, tint)
        });
        let buffer = shm_buffer(g, img.width, img.height, &img.data, Ignore, qh)?;
        cache.insert(0, (key, buffer.clone()));
        // Only the newest one can be attached: one overlay at a time.
        if cache.len() > MAX_BLURRED
            && let Some((_, old)) = cache.pop()
        {
            old.destroy();
        }
        Ok(buffer)
    }
}

impl Drop for Wallpaper {
    fn drop(&mut self) {
        self.buffer.destroy();
        for (_, buffer) in self.blurred.get_mut() {
            buffer.destroy();
        }
    }
}

/// The output screenshot the card starts covered by.
struct Screenshot {
    id: CaptureId,
    capture: Capture,
    /// The frame, once captured: its buffer (owned by `capture`) and transform.
    frame: Option<(WlBuffer, Transform)>,
}

impl Screenshot {
    /// Start capturing `output`; None if it can't.
    fn start(output: &WlOutput, g: &Globals, qh: &Qh) -> Option<Self> {
        let id = CaptureId::next();
        let capture = Capture::output(id, output, g, false, qh)?;
        Some(Self {
            id,
            capture,
            frame: None,
        })
    }
}

/// The opening transition, started at `start`.
#[derive(Clone, Copy)]
struct Opening {
    /// When the first frame was shown, from which it runs; None until then,
    /// as getting the first frame on screen can take long.
    start: Option<Instant>,
    /// The card starts as the screenshot at full output size and shrinks;
    /// otherwise only the thumbnails slide in.
    shrink: bool,
    /// The screenshot fades out as the thumbnails fade in, with
    /// wp_alpha_modifier_v1; otherwise they swap at once.
    crossfade: bool,
}

/// The closing transition.
#[derive(Clone, Copy)]
struct Closing {
    start: Instant,
    /// The opening backwards, to where the window stream says the windows
    /// are; otherwise only the fade-out.
    reverse: bool,
    /// Closing backwards, the last frame (everything back) was shown: it
    /// goes on the next.
    arrived: bool,
    /// The card's shrink and the thumbnails' slide it starts from: less
    /// than 1 if the opening was still running.
    from: (f64, f64),
}

/// The share of `open-duration` the card takes to shrink into place, as the
/// screenshot over the blurred background; the thumbnails then slide in over
/// the rest of it, on the wallpaper.
const SHRINK_SHARE: f64 = 0.6;
/// Without a crossfade, the share of the shrink still left when the
/// screenshot disappears and the thumbnails start spreading: eased out, the
/// card has nearly arrived by then and finishes under them.
const SPREAD_OVERLAP: f64 = 0.7;
/// With a crossfade, the share of the shrink after which the screenshot
/// starts fading out to the wallpaper and the thumbnails start fading in and
/// spreading; the fade is done when the card arrives.
const FADE_START: f64 = 0.45;
/// How far toward the center of the content the thumbnails start, as a
/// share of their distance to it (1 = all start at the center), and how
/// small they start; they spread outward to their places.
const SPREAD_FROM_CENTER: f64 = 0.4;
const SLIDE_SCALE: f64 = 0.88;
/// Closing with only the fade-out, its share of `close-duration`.
const PLAIN_FADE_SHARE: f64 = 0.6;

/// Ease out (cubic), `t` clamped to 0..=1.
fn ease_out(t: f64) -> f64 {
    let t = t.clamp(0.0, 1.0);
    1.0 - (1.0 - t).powi(3)
}

/// Ease in and out (smoothstep), `t` clamped to 0..=1.
fn smoothstep(t: f64) -> f64 {
    let t = t.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// How far along an animation of `duration` is after `elapsed`, 0 to 1.
fn progress(elapsed: Duration, duration: Duration) -> f64 {
    if duration.is_zero() {
        return 1.0;
    }
    elapsed.as_secs_f64() / duration.as_secs_f64()
}

pub struct Overlay {
    // Field order is drop order: children before their parent surface.
    pub windows: Vec<Window>,
    /// Closed windows' thumbnails on their way out.
    leaving: Vec<Leaving>,
    pub selected: Option<usize>,
    /// The selected window's title; None with titles disabled.
    pill_sub: Option<Sub>,
    /// The selected window's close button; None without a close-command.
    close_sub: Option<Sub>,
    /// An empty subsurface right above every thumbnail: the selected one is
    /// raised to just below it.
    stack_top: Sub,
    /// The parent of every window's subsurfaces and the pill: a transparent
    /// pixel that hides them all until it is attached.
    content: Sub,
    /// The card: the wallpaper, or the card color without one.
    card: Sub,
    /// Over the card, the same size: the screenshot during the opening.
    card_shot: Sub,
    /// None with shadows disabled.
    card_shadow: Option<Shadow>,
    /// Until it has faded out; None without one.
    screenshot: Option<Screenshot>,
    viewport: WpViewport,
    /// The main surface's alpha modifier, while closing.
    main_alpha: Option<WpAlphaModifierSurfaceV1>,
    layer: LayerSurface,
    /// Opaque; the main surface's buffer without a wallpaper.
    background: WlBuffer,
    wallpaper: Option<Rc<Wallpaper>>,
    /// wl-wallpaper's picture of the output is on its way: the overlay
    /// doesn't map before it is in (or the deadline passes).
    wallpaper_pending: bool,
    /// The card without a wallpaper.
    card_color: WlBuffer,
    /// Attached to `content` to show it.
    transparent: WlBuffer,
    placeholder: WlBuffer,
    /// Icon buffers, shared by the windows of an app.
    icon_buffers: HashMap<icons::Key, WlBuffer>,
    /// Replaced icon buffers, possibly still attached.
    stale_buffers: Vec<WlBuffer>,
    /// The pill attached to `pill_sub`.
    pill: Option<ShownPill>,
    /// The pill requested from the worker, until it arrives.
    pill_wanted: Option<(CaptureId, PillRequest)>,
    /// The window the close button is on: the selected one.
    close_on: Option<CaptureId>,
    /// The window the close button is attached for, and whether the
    /// pointer is on it.
    close_shown: Option<(CaptureId, bool)>,
    /// Close button buffers by scale and hover.
    close_buffers: HashMap<(i32, bool), WlBuffer>,
    /// Where the pointer is, while on the overlay.
    pointer: Option<(f64, f64)>,
    assets: Rc<Assets>,
    g: Rc<Globals>,
    qh: Qh,
    style: Style,

    width: u32,
    height: u32,
    scale: i32,
    configured: bool,
    mapped: bool,
    /// The first-frame timeout expired: map even without all frames.
    deadline_passed: bool,
    /// The opening screenshot waits for the output the overlay is on, which
    /// `entered` tells; the overlay doesn't map before.
    awaiting_output: bool,
    /// A transparent buffer is attached, so the compositor shows the
    /// surface (and says which output it is on) before the real map.
    blank: bool,
    /// A frame callback for an animation is pending.
    frame_pending: bool,
    /// The time of the last frame while animations run.
    clock: FrameClock,
    /// The time animations were last advanced to; they never go back.
    animated_to: Instant,
    /// The card's final rect; the layout is inside it unless the margin is
    /// negative.
    card_rect: IRect,
    /// Where thumbnails and pills may go: the card, grown by a negative
    /// margin, within the output.
    content_rect: IRect,
    /// `content` is attached.
    content_shown: bool,
    /// The running opening transition, if any.
    opening: Option<Opening>,
    /// The card's way from the full output (0) to `card_rect` (1).
    shrink: f64,
    /// The thumbnails' way out from near the center (0) to their place (1).
    slide: f64,
    /// The thumbnails' opacity in the opening crossfade, 0 to 1; the
    /// screenshot's is the rest.
    fade: f64,
    /// The closing transition, once closing.
    closing: Option<Closing>,
    /// Everything's opacity in the closing fade-out, 1 to 0.
    close_alpha: f64,
    /// The output the overlay is on, once known.
    output: Option<WlOutput>,
}

impl Overlay {
    /// Create the overlay for `toplevels`, in layout order, on the focused
    /// output, and start capturing them and, for the opening transition,
    /// the output: at once if it is `only_output`, else when `entered`
    /// tells which one it is. Icons and titles come from `assets`.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        g: Rc<Globals>,
        toplevels: Vec<(ExtForeignToplevelHandleV1, Toplevel)>,
        only_output: Option<&WlOutput>,
        req: &Request,
        config: &Config,
        wallpaper: Option<Rc<Wallpaper>>,
        assets: Rc<Assets>,
        qh: &Qh,
    ) -> std::io::Result<Self> {
        let theme = config.theme();
        let background = color_buffer(&g, over_black(theme.background), qh)?;
        let card_color = color_buffer(&g, theme.card_color, qh)?;
        let transparent = color_buffer(&g, 0, qh)?;
        let placeholder = color_buffer(&g, theme.placeholder, qh)?;
        // Copied by set_input_region, so it is destroyed at the end of new().
        let no_input = Region::new(&g.compositor).map_err(std::io::Error::other)?;

        let surface = g.compositor.create_surface(qh);
        let viewport = g.viewporter.get_viewport(&surface, qh, Ignore);
        // No output: the compositor puts it on the focused one.
        let layer = g.layer_shell.create_layer_surface(
            qh,
            surface,
            Layer::Overlay,
            Some("wl-expose"),
            None,
        );
        layer.set_anchor(Anchor::TOP | Anchor::BOTTOM | Anchor::LEFT | Anchor::RIGHT);
        layer.set_size(0, 0);
        layer.set_exclusive_zone(-1);
        layer.set_keyboard_interactivity(KeyboardInteractivity::Exclusive);

        // Stacking is creation order: the card's shadow, the card, the
        // screenshot over it, then everything else in `content`.
        let shadow = config.shadow();
        let card_shadow = shadow
            .is_some()
            .then(|| Shadow::new(&g, layer.wl_surface(), &no_input, qh));
        let card = Sub::new(&g, layer.wl_surface(), &no_input, qh);
        let card_shot = Sub::new(&g, layer.wl_surface(), &no_input, qh);
        let content = Sub::new(&g, layer.wl_surface(), &no_input, qh);
        content.place(IRect {
            x: 0,
            y: 0,
            w: 1,
            h: 1,
        });
        let parent = &content.surface;

        // Every shadow below every thumbnail.
        let shadows: Vec<Option<Shadow>> = toplevels
            .iter()
            .map(|_| {
                shadow
                    .is_some()
                    .then(|| Shadow::new(&g, parent, &no_input, qh))
            })
            .collect();

        let mut windows: Vec<Window> = toplevels
            .into_iter()
            .zip(shadows)
            .map(|((handle, toplevel), shadow)| {
                // Unique across overlays, so late events for a previous
                // overlay's captures never reach this one's.
                let id = CaptureId::next();
                Window {
                    id,
                    capture: Capture::window(id, &handle, &g, req.live, req.cursors, qh),
                    sub: Sub::new(&g, parent, &no_input, qh),
                    shadow,
                    icon: None,
                    handle,
                    identifier: toplevel.identifier,
                    app_id: toplevel.app_id,
                    title: toplevel.title,
                    rect: IRect::default(),
                    shown: None,
                    zoom: 1.0,
                    anim: None,
                    start: None,
                    moving: None,
                    pending_close: false,
                }
            })
            .collect();
        let stack_top = Sub::new(&g, parent, &no_input, qh);
        // Above every thumbnail, then the pill above everything.
        if config.icon_size > 0 {
            for win in &mut windows {
                win.icon = Some(Icon {
                    sub: Sub::new(&g, parent, &no_input, qh),
                    rect: IRect::default(),
                    attached: None,
                });
            }
        }
        let title = config.title_style();
        let pill_sub = title.is_some().then(|| Sub::new(&g, parent, &no_input, qh));
        let close_sub =
            (config.close_command.is_some()).then(|| Sub::new(&g, parent, &no_input, qh));

        let shot = config.open_duration > 0;
        let awaiting_output = shot && only_output.is_none();
        let screenshot = only_output
            .filter(|_| shot)
            .and_then(|output| Screenshot::start(output, &g, qh));

        // Initial commit without a buffer; the map happens once frames are in.
        layer.commit();

        Ok(Self {
            windows,
            leaving: Vec::new(),
            selected: None,
            pill_sub,
            close_sub,
            stack_top,
            content,
            card,
            card_shot,
            card_shadow,
            screenshot,
            viewport,
            main_alpha: None,
            layer,
            background,
            wallpaper,
            wallpaper_pending: false,
            card_color,
            transparent,
            placeholder,
            icon_buffers: HashMap::new(),
            stale_buffers: Vec::new(),
            pill: None,
            pill_wanted: None,
            close_on: None,
            close_shown: None,
            close_buffers: HashMap::new(),
            pointer: None,
            assets,
            g,
            qh: qh.clone(),
            style: Style {
                gap: config.gap as f64,
                margin: config.margin as f64,
                zoom: config.zoom,
                zoom_duration: Duration::from_millis(config.zoom_duration.into()),
                max_scale: config.max_scale,
                shadow,
                icon_size: config.icon_size as i32,
                icon_theme: theme.icon_theme.clone(),
                icon_shadow: config.icon_shadow(),
                font: config.font.clone(),
                title,
                open_duration: Duration::from_millis(config.open_duration.into()),
                close_duration: Duration::from_millis(config.close_duration.into()),
                card_scale: config.card_scale,
                background: theme.background,
                background_blur: theme.background_blur,
                close: config.close_look(),
            },
            width: 0,
            height: 0,
            scale: 1,
            configured: false,
            mapped: false,
            deadline_passed: false,
            awaiting_output,
            blank: false,
            frame_pending: false,
            clock: FrameClock::default(),
            animated_to: Instant::now(),
            card_rect: IRect::default(),
            content_rect: IRect::default(),
            content_shown: false,
            opening: None,
            shrink: 1.0,
            slide: 1.0,
            fade: 1.0,
            closing: None,
            close_alpha: 1.0,
            output: only_output.cloned(),
        })
    }

    pub fn surface(&self) -> &WlSurface {
        self.layer.wl_surface()
    }

    /// The output the overlay is on, once known.
    pub fn output(&self) -> Option<&WlOutput> {
        self.output.as_ref()
    }

    pub fn mapped(&self) -> bool {
        self.mapped
    }

    /// Map the surface with nothing in it, to learn which output it is on.
    fn show_blank(&mut self) {
        self.blank = true;
        let surface = self.layer.wl_surface();
        surface.attach(Some(&self.transparent), 0, 0);
        surface.damage_buffer(0, 0, i32::MAX, i32::MAX);
        self.layer.commit();
    }

    /// The overlay is on `output` (`wl_surface.enter`): its scale, and
    /// the screenshot of it for the opening, if that is still wanted.
    pub fn entered(&mut self, output: &WlOutput, scale: Option<i32>) {
        if let Some(scale) = scale {
            self.set_scale(scale);
        }
        self.output = Some(output.clone());
        if !self.awaiting_output || self.mapped {
            return;
        }
        self.awaiting_output = false;
        self.screenshot = Screenshot::start(output, &self.g, &self.qh);
    }

    /// Where the shown windows are on the overlay's output, from the
    /// window stream (None: unknown): those it lists open from there.
    /// Only before mapping, as the opening starts then.
    pub fn set_starts(&mut self, placed: Option<&[Placed]>) {
        if self.mapped {
            return;
        }
        let ids = self.windows.iter().map(|w| w.identifier.as_str());
        let starts = opening::starts(ids, placed.unwrap_or_default());
        for (win, start) in self.windows.iter_mut().zip(starts) {
            win.start = start;
        }
    }

    pub fn index_of(&self, id: CaptureId) -> Option<usize> {
        self.windows.iter().position(|w| w.id == id)
    }

    /// Subsurface positions and stacking are applied on the parent commit:
    /// `content` for what is in it, the main surface for the card and
    /// `content`. Before mapping, the map commit takes care of that.
    fn commit_parent(&self) {
        if self.mapped {
            self.content.surface.commit();
            self.layer.commit();
        }
    }

    pub fn configure(&mut self, width: u32, height: u32) {
        let changed = !self.configured || (width, height) != (self.width, self.height);
        self.configured = true;
        self.width = width;
        self.height = height;
        if width > 0 && height > 0 {
            self.viewport.set_destination(width as i32, height as i32);
        }
        if !self.mapped && self.awaiting_output && !self.blank {
            self.show_blank();
        }
        if !self.mapped {
            return;
        }
        if changed {
            self.attach_background();
            self.attach_card();
            self.relayout();
        } else {
            self.layer.commit();
        }
    }

    /// Attach the main surface's buffer: the config's background image,
    /// blurred, with the background color over it; or the opaque
    /// background color (also around wl-wallpaper's picture, whose copy
    /// would show the desktop's widgets twice).
    fn attach_background(&self) {
        let blurred = (self.wallpaper.as_ref())
            .filter(|wp| wp.backdrop && self.width > 0 && self.height > 0)
            .and_then(|wp| {
                // In buffer pixels, so an unblurred one stays sharp.
                let s = self.scale.max(1) as u32;
                let size = (self.width * s, self.height * s);
                let (blur, tint) = (self.style.background_blur * s, self.style.background);
                wp.blurred(&self.g, size, blur, tint, &self.qh)
                    .inspect_err(|e| warn!("background buffer: {e}"))
                    .ok()
            });
        let surface = self.layer.wl_surface();
        surface.attach(Some(blurred.as_ref().unwrap_or(&self.background)), 0, 0);
        surface.damage_buffer(0, 0, i32::MAX, i32::MAX);
    }

    /// Attach the card's buffer: the wallpaper, cropped like the output, or
    /// the card color. Committed by `place_card`.
    fn attach_card(&self) {
        let card = &self.card;
        match &self.wallpaper {
            Some(wp) if self.width > 0 && self.height > 0 => {
                // Cropped like the output, which the card's shape is.
                let (x, y, w, h) = wp.cover(self.width, self.height);
                card.viewport.set_source(x, y, w, h);
                card.attach(&wp.buffer);
            }
            _ => {
                card.viewport.set_source(-1.0, -1.0, -1.0, -1.0);
                card.attach(&self.card_color);
            }
        }
    }

    /// Attach the screenshot over the card. Committed by `place_card`.
    fn attach_shot(&self) {
        if let Some((buffer, transform)) = self.screenshot.as_ref().and_then(|s| s.frame.as_ref()) {
            self.card_shot.surface.set_buffer_transform(*transform);
            self.card_shot.attach(buffer);
        }
    }

    /// Every subsurface in `content` that shows something.
    fn content_subs(&mut self) -> impl Iterator<Item = &mut Sub> {
        let windows = self.windows.iter_mut().flat_map(Window::subs);
        windows
            .chain(self.pill_sub.iter_mut())
            .chain(self.close_sub.iter_mut())
    }

    /// Every subsurface that shows something: the card, its screenshot and
    /// shadow, and what is in `content`.
    fn all_subs(&mut self) -> impl Iterator<Item = &mut Sub> {
        let card = [&mut self.card, &mut self.card_shot].into_iter().chain(
            self.card_shadow
                .iter_mut()
                .flat_map(|s| s.strips.iter_mut()),
        );
        let windows = self.windows.iter_mut().flat_map(Window::subs);
        let leaving = self.leaving.iter_mut().flat_map(|l| l.win.subs());
        card.chain(windows)
            .chain(leaving)
            .chain(self.pill_sub.iter_mut())
            .chain(self.close_sub.iter_mut())
    }

    /// Start the crossfade from the screenshot to the thumbnails: false
    /// without wp_alpha_modifier_v1.
    fn start_crossfade(&mut self) -> bool {
        let g = self.g.clone();
        let qh = self.qh.clone();
        if !self.card_shot.start_fade(&g, 1.0, &qh) {
            return false;
        }
        for sub in self.content_subs() {
            sub.start_fade(&g, 0.0, &qh);
        }
        self.fade = 0.0;
        true
    }

    /// Crossfade `t` of the way (0 to 1) from the screenshot to the
    /// wallpaper and the thumbnails, or without a crossfade, swap at 1. The
    /// screenshot is committed by `place_card`, the windows by
    /// `place_window`.
    fn crossfade(&mut self, t: f64) {
        if self.screenshot.is_none() {
            return;
        }
        if t >= 1.0 {
            self.fade = 1.0;
            self.release_shot();
            // While closing, they keep fading.
            // While closing, they keep fading; windows shrunk for a close
            // keep their dimming.
            if self.closing.is_none() {
                let windows = (self.windows.iter_mut())
                    .filter(|w| !w.pending_close && w.zoom >= 1.0)
                    .flat_map(Window::subs);
                for sub in windows
                    .chain(self.pill_sub.iter_mut())
                    .chain(self.close_sub.iter_mut())
                {
                    sub.end_fade();
                }
            }
        } else {
            self.fade = t;
        }
        self.apply_alpha();
        if let Some(sub) = &self.pill_sub {
            sub.surface.commit();
        }
    }

    /// Set the opacity of every fading surface from the opening crossfade,
    /// the closing transition, requested closes and closed windows.
    /// Committing is the caller's.
    fn apply_alpha(&mut self) {
        let (fade, c) = (self.fade, self.close_alpha);
        if let Some(alpha) = &self.main_alpha {
            alpha.set_multiplier((c.clamp(0.0, 1.0) * u32::MAX as f64).round() as u32);
        }
        self.card.set_alpha(c);
        self.card_shot.set_alpha((1.0 - fade) * c);
        for sub in self.card_shadow.iter().flat_map(|s| &s.strips) {
            sub.set_alpha(c);
        }
        // Closing backwards, what the desktop doesn't show fades on the
        // way: icons, the pill, the close button, and the thumbnails of
        // windows it doesn't place.
        let going = match self.closing {
            Some(cl) if cl.reverse => self.slide,
            _ => 1.0,
        };
        let a = fade * c;
        for win in &mut self.windows {
            let dim = a * win.dim();
            let thumb = if win.start.is_none() {
                dim * going
            } else {
                dim
            };
            win.sub.set_alpha(thumb);
            for sub in win.shadow.iter().flat_map(|s| &s.strips) {
                sub.set_alpha(thumb);
            }
            if let Some(icon) = &win.icon {
                icon.sub.set_alpha(dim * going);
            }
        }
        for sub in self.pill_sub.iter().chain(&self.close_sub) {
            sub.set_alpha(a * going);
        }
        for l in &mut self.leaving {
            let la = a * l.alpha();
            for sub in l.win.subs() {
                sub.set_alpha(la);
            }
        }
    }

    /// Start closing, after giving up the keyboard and letting input
    /// through to what is below: backwards to where `placed` (from the
    /// window stream; None: unknown) says the windows are, the `picked`
    /// one (an identifier) on top, then fading out; or only fading out.
    /// False if it can't (not mapped, no wp_alpha_modifier_v1, or no
    /// `close-duration`): the overlay should go right away then. Otherwise
    /// it runs on frame callbacks until `closed`.
    pub fn start_closing(&mut self, picked: Option<&str>, placed: Option<&[Placed]>) -> bool {
        if self.closing.is_some() {
            return true;
        }
        let Some(manager) = self.g.alpha_modifier.clone() else {
            return false;
        };
        if !self.mapped || self.style.close_duration.is_zero() {
            return false;
        }
        let ids = self.windows.iter().map(|w| w.identifier.as_str());
        let ends = placed.map(|p| opening::starts(ids, p));
        let picked = picked.and_then(|id| self.windows.iter().position(|w| w.identifier == id));
        // Backwards only if the picked window returns to its place: one
        // that isn't there is on another workspace, which is shown next.
        let reverse = self.width > 0
            && self.height > 0
            && ends.as_ref().is_some_and(|e| {
                e.iter().any(Option::is_some) && picked.is_none_or(|i| e[i].is_some())
            });
        if reverse && let Some(ends) = ends {
            for (win, end) in self.windows.iter_mut().zip(ends) {
                win.start = end;
            }
            // Stacked like the windows, with the picked one raised.
            self.stack_starts();
            if let Some(win) = picked.map(|i| &self.windows[i]) {
                win.sub.subsurface.place_below(&self.stack_top.surface);
            }
            self.opening = None;
        }
        self.closing = Some(Closing {
            start: Instant::now(),
            reverse,
            arrived: false,
            from: (self.shrink, self.slide),
        });
        self.layer
            .set_keyboard_interactivity(KeyboardInteractivity::None);
        // Copied by set_input_region, so it can go right away.
        match Region::new(&self.g.compositor) {
            Ok(none) => self.surface().set_input_region(Some(none.wl_region())),
            Err(e) => warn!("input region: {e}"),
        }
        let surface = self.layer.wl_surface();
        self.main_alpha = Some(manager.get_surface(surface, &self.qh, Ignore));
        let g = self.g.clone();
        let qh = self.qh.clone();
        for sub in self.all_subs() {
            sub.start_fade(&g, 1.0, &qh); // corrected by apply_alpha
        }
        self.animate(Instant::now()); // applies the alphas, requests a frame
        self.commit_parent();
        true
    }

    /// Advance the closing transition to `now`: the card and thumbnails
    /// backwards, then gone at once, or the fade-out. Places the card; the
    /// rest is the caller's. Returns whether it is still running.
    fn advance_closing(&mut self, now: Instant) -> bool {
        let Some(c) = self.closing else {
            return false;
        };
        let t = progress(
            now.saturating_duration_since(c.start),
            self.style.close_duration,
        );
        if c.reverse {
            if c.arrived {
                self.close_alpha = 0.0;
                return false;
            }
            let back = 1.0 - ease_out(t);
            self.shrink = c.from.0 * back;
            self.slide = c.from.1 * back;
            self.place_card();
            // Show it all the way back for a frame, then go.
            if t >= 1.0
                && let Some(closing) = &mut self.closing
            {
                closing.arrived = true;
            }
            true
        } else {
            let t = t / PLAIN_FADE_SHARE;
            self.close_alpha = 1.0 - smoothstep(t);
            t < 1.0
        }
    }

    /// The closing transition is done: the overlay can go.
    pub fn closed(&self) -> bool {
        self.closing.is_some() && self.close_alpha <= 0.0
    }

    /// Hide the screenshot and release it.
    fn release_shot(&mut self) {
        self.card_shot.surface.attach(None, 0, 0);
        self.card_shot.end_fade();
        self.card_shot.surface.commit();
        // Attached buffers may be destroyed; the surface keeps its contents
        // until the detach applies.
        self.screenshot = None;
    }

    /// Show the windows, icons and pill.
    fn show_content(&mut self) {
        if !self.content_shown {
            self.content_shown = true;
            self.content.attach(&self.transparent);
            self.content.surface.commit();
        }
    }

    /// The card at its current point of the shrink, unrounded.
    fn card_shown(&self) -> layout::Rect {
        let f = self.card_rect;
        let t = self.shrink;
        let lerp = |a: i32, b: i32| a as f64 + (b - a) as f64 * t;
        let (x0, y0) = (lerp(0, f.x), lerp(0, f.y));
        let (x1, y1) = (
            lerp(self.width as i32, f.x + f.w),
            lerp(self.height as i32, f.y + f.h),
        );
        layout::Rect::new(x0, y0, x1 - x0, y1 - y0)
    }

    /// The card at its current point of the shrink, and its shadow.
    fn card_shown_rect(&self) -> IRect {
        round_edges(self.card_shown())
    }

    /// Place the card and its shadow where they are shown, and commit them.
    fn place_card(&self) {
        if self.card_rect.w <= 0 || self.card_rect.h <= 0 {
            return;
        }
        let shown = self.card_shown_rect();
        self.card.place(shown);
        self.card.surface.commit();
        self.card_shot.place(shown);
        self.card_shot.surface.commit();
        if let Some(sh) = &self.card_shadow {
            sh.place(self.card_rect, shown);
        }
    }

    pub fn set_scale(&mut self, scale: i32) {
        if scale < 1 || scale == self.scale {
            return;
        }
        self.scale = scale;
        if self.mapped {
            self.attach_background();
            self.attach_close();
            self.relayout();
        }
    }

    pub fn relayout(&mut self) {
        self.relayout_with(false);
    }

    /// Lay out the windows again; with `moving`, those that move get to
    /// their new places on an animation.
    fn relayout_with(&mut self, moving: bool) {
        if !self.configured || self.width == 0 || self.height == 0 {
            self.commit_parent();
            return;
        }
        // The output scaled around its center, so the screenshot keeps its
        // aspect ratio.
        let (width, height) = (self.width as f64, self.height as f64);
        let s = self.style.card_scale;
        let (cw, ch) = ((width * s).round().max(1.0), (height * s).round().max(1.0));
        self.card_rect = IRect {
            x: ((width - cw) / 2.0).round() as i32,
            y: ((height - ch) / 2.0).round() as i32,
            w: cw as i32,
            h: ch as i32,
        };
        if let (Some(sh), Some(settings)) = (&mut self.card_shadow, &self.style.shadow) {
            let size = (self.card_rect.w, self.card_rect.h);
            sh.render(&self.g, settings, size, self.scale, &self.qh);
        }
        self.place_card();
        // A negative margin grows the layout area past the card, but never
        // off the output.
        let c = self.card_rect;
        let card = layout::Rect::new(c.x as f64, c.y as f64, c.w as f64, c.h as f64);
        let m = self.style.margin;
        let (x0, y0) = ((card.x + m).max(0.0), (card.y + m).max(0.0));
        let x1 = (card.x + card.w - m).min(width);
        let y1 = (card.y + card.h - m).min(height);
        let mut area = layout::Rect::new(x0, y0, x1 - x0, y1 - y0);
        if area.w <= 0.0 || area.h <= 0.0 {
            area = card;
        }
        self.content_rect = if m < 0.0 {
            IRect {
                x: area.x.round() as i32,
                y: area.y.round() as i32,
                w: area.w.round() as i32,
                h: area.h.round() as i32,
            }
        } else {
            c
        };
        if self.windows.is_empty() {
            self.commit_parent();
            return;
        }
        // Where the windows are shown now, to move from.
        let animate = moving && self.mapped && self.opening.is_none() && self.closing.is_none();
        let from: Vec<Option<layout::Rect>> = (self.windows.iter())
            .map(|w| (animate && w.rect.w > 0 && w.rect.h > 0).then(|| self.moved_rect(w)))
            .collect();

        // Lay out in a canonical order, not the order the windows were passed
        // in (which may be e.g. most recently used), so the same windows always
        // get the same placement. The window order itself (selection, cycling)
        // is left alone.
        let mut order: Vec<usize> = (0..self.windows.len()).collect();
        order.sort_by(|&a, &b| {
            let (a, b) = (&self.windows[a], &self.windows[b]);
            (&a.identifier, &a.app_id, &a.title).cmp(&(&b.identifier, &b.app_id, &b.title))
        });
        let items: Vec<layout::Item> = order
            .iter()
            .map(|&i| self.windows[i].size(self.scale))
            .collect();
        let params = layout::Params {
            spacing: self.style.gap,
            max_scale: self.style.max_scale,
            below: self.style.below(),
        };
        let rects = layout::compute(&items, area, &params);

        for (&i, r) in order.iter().zip(rects) {
            let win = &mut self.windows[i];
            // Round edges rather than sizes so neighbors never overlap.
            let (x0, y0) = (r.x.round() as i32, r.y.round() as i32);
            let (x1, y1) = ((r.x + r.w).round() as i32, (r.y + r.h).round() as i32);
            win.rect = IRect {
                x: x0,
                y: y0,
                w: (x1 - x0).max(1),
                h: (y1 - y0).max(1),
            };
            if win.shown.is_none() {
                win.sub.attach(&self.placeholder);
            }
            if let (Some(sh), Some(settings)) = (&mut win.shadow, &self.style.shadow) {
                let size = (win.rect.w, win.rect.h);
                sh.render(&self.g, settings, size, self.scale, &self.qh);
            }
        }
        for (i, from) in from.into_iter().enumerate() {
            let Some(from) = from else { continue };
            if from != rect_f(self.zoomed_rect(&self.windows[i])) {
                self.windows[i].moving = Some(Move {
                    from,
                    start: None,
                    eased: 0.0,
                });
            }
        }
        for i in 0..self.windows.len() {
            self.place_window(i); // commits the thumbnail, shadow and icon
        }
        self.update_icons(); // commits every icon
        self.update_selection(); // commits the parent
    }

    /// Where `win` ends up: its layout rect zoomed around its center, kept
    /// inside the content rect. Input hit-tests this, also during the opening.
    fn zoomed_rect(&self, win: &Window) -> IRect {
        let r = win.rect;
        if win.zoom == 1.0 {
            return r;
        }
        let w = (r.w as f64 * win.zoom).round().max(1.0) as i32;
        let h = (r.h as f64 * win.zoom).round().max(1.0) as i32;
        let fit = |pos: i32, size: i32, min: i32, max: i32| match max - size {
            room if room >= min => pos.clamp(min, room),
            _ => pos,
        };
        let c = self.content_rect;
        IRect {
            x: fit(r.x - (w - r.w) / 2, w, c.x, c.x + c.w),
            y: fit(r.y - (h - r.h) / 2, h, c.y, c.y + c.h),
            w,
            h,
        }
    }

    /// Where `win` is on its way to its zoomed rect after a relayout.
    fn moved_rect(&self, win: &Window) -> layout::Rect {
        let to = rect_f(self.zoomed_rect(win));
        match win.moving {
            Some(m) => opening::lerp(m.from, to, m.eased),
            None => to,
        }
    }

    /// Where `win` is shown: zoomed, on its way to a new place after a
    /// relayout, and during the opening on its way to its place, from where
    /// its window is if known (as the card shows it), else smaller and
    /// pulled toward the center. Closing backwards, the same way back.
    fn shown_rect(&self, win: &Window) -> IRect {
        let r = round_edges(self.moved_rect(win));
        if self.slide >= 1.0 {
            return r;
        }
        if let Some(start) = win.start
            && self.width > 0
            && self.height > 0
        {
            let output = (self.width as f64, self.height as f64);
            let from = opening::on_card(start.rect, output, self.card_shown());
            let to = layout::Rect::new(r.x as f64, r.y as f64, r.w as f64, r.h as f64);
            return round_edges(opening::lerp(from, to, self.slide));
        }
        let left = 1.0 - self.slide;
        let s = 1.0 - (1.0 - SLIDE_SCALE) * left;
        let w = (r.w as f64 * s).round().max(1.0) as i32;
        let h = (r.h as f64 * s).round().max(1.0) as i32;
        // Offset of the window's center from the content's center, pulled
        // in by the share still left to go.
        let c = self.content_rect;
        let (cx, cy) = (c.x as f64 + c.w as f64 / 2.0, c.y as f64 + c.h as f64 / 2.0);
        let (rx, ry) = (r.x as f64 + r.w as f64 / 2.0, r.y as f64 + r.h as f64 / 2.0);
        let pull = SPREAD_FROM_CENTER * left;
        let (x, y) = (rx + (cx - rx) * pull, ry + (cy - ry) * pull);
        IRect {
            x: (x - w as f64 / 2.0).round() as i32,
            y: (y - h as f64 / 2.0).round() as i32,
            w,
            h,
        }
    }

    /// The icon of a thumbnail shown at `shown`: centered on its bottom edge.
    fn icon_rect(&self, shown: IRect) -> IRect {
        self.style.icon_rect(shown)
    }

    /// Place window `i`'s thumbnail, shadow and icon where it is shown, and
    /// commit them.
    fn place_window(&mut self, i: usize) {
        let shown = self.shown_rect(&self.windows[i]);
        place_parts(&mut self.windows[i], shown, &self.style);
        if self.close_on == Some(self.windows[i].id) {
            self.place_close();
        }
    }

    /// The zoom window `i` heads for.
    fn zoom_target(&self, i: usize) -> f64 {
        if self.closing.is_some() {
            1.0 // as the window is
        } else if self.windows[i].pending_close {
            PENDING_ZOOM
        } else if self.selected == Some(i) {
            self.style.zoom
        } else {
            1.0
        }
    }

    /// Advance the opening transition to `now`: shrink the card, and on the
    /// way crossfade from the screenshot on it to the wallpaper and the
    /// windows, which spread out while the card settles. Returns whether it
    /// is still running.
    fn animate_opening(&mut self, now: Instant) -> bool {
        let Some(o) = self.opening else {
            return false;
        };
        let elapsed = o
            .start
            .map_or(Duration::ZERO, |s| now.saturating_duration_since(s));
        let duration = self.style.open_duration;
        let shrink_time = if o.shrink {
            duration.mul_f64(SHRINK_SHARE)
        } else {
            Duration::ZERO
        };
        let card = progress(elapsed, shrink_time);
        self.shrink = ease_out(card);
        let spread_start = if o.crossfade {
            shrink_time.mul_f64(FADE_START)
        } else {
            shrink_time.mul_f64(1.0 - SPREAD_OVERLAP)
        };
        let started = elapsed >= spread_start;
        if started {
            // The windows start fading in (or appear) and moving.
            self.show_content();
        }
        let fade = if o.crossfade {
            let t = progress(
                elapsed.saturating_sub(spread_start),
                shrink_time.saturating_sub(spread_start),
            );
            smoothstep(t)
        } else if started {
            1.0
        } else {
            0.0
        };
        self.crossfade(fade);
        let slide_time = duration.saturating_sub(spread_start);
        let slide = progress(elapsed.saturating_sub(spread_start), slide_time);
        self.slide = if started { ease_out(slide) } else { 0.0 };
        self.place_card();
        let done = started && card >= 1.0 && slide >= 1.0;
        if done {
            let stacked = self.stacked_by_start();
            self.opening = None;
            if stacked {
                self.raise_selected();
            }
        }
        !done
    }

    /// Advance the opening and closing transitions, start zoom animations
    /// toward the current targets, advance them, moves and closed windows
    /// to `now`, and place what moved. Until mapped, zooms jump to their
    /// targets. The parent commit is the caller's.
    fn animate(&mut self, now: Instant) {
        // A frame's time can trail the clock that input (and with it a
        // started animation) went by.
        let now = now.max(self.animated_to);
        self.animated_to = now;
        let opening = self.opening.is_some();
        let mut running = self.animate_opening(now);
        running |= self.advance_closing(now);
        let exiting = self.closing.is_some_and(|c| c.reverse);
        let duration = self.style.zoom_duration;
        let can_animate = self.mapped && !duration.is_zero();
        let mut moved = vec![opening || exiting; self.windows.len()];
        for (i, moved) in moved.iter_mut().enumerate() {
            let target = self.zoom_target(i);
            let win = &mut self.windows[i];
            let before = win.zoom;
            match win.anim {
                Some(a) if a.to == target => {}
                _ if win.zoom == target => win.anim = None,
                _ if can_animate => {
                    win.anim = Some(ZoomAnim {
                        from: win.zoom,
                        to: target,
                        start: now,
                    });
                }
                _ => {
                    win.anim = None;
                    win.zoom = target;
                }
            }
            if let Some(a) = win.anim {
                match a.at(now, duration) {
                    Some(z) => {
                        win.zoom = z;
                        running = true;
                    }
                    None => {
                        win.zoom = a.to;
                        win.anim = None;
                    }
                }
            }
            if let Some(m) = &mut win.moving {
                let start = *m.start.get_or_insert(now);
                let t = progress(now.saturating_duration_since(start), MOVE_DURATION);
                m.eased = ease_out(t);
                if t >= 1.0 {
                    win.moving = None;
                } else {
                    running = true;
                }
                *moved = true;
            }
            *moved |= win.zoom != before;
        }
        for l in &mut self.leaving {
            let start = *l.start.get_or_insert(now);
            l.t = progress(now.saturating_duration_since(start), LEAVE_DURATION).min(1.0);
        }
        self.leaving.retain(|l| l.t < 1.0);
        running |= !self.leaving.is_empty();
        // Before placing, whose commits apply it.
        self.apply_alpha();
        for (i, moved) in moved.into_iter().enumerate() {
            if moved {
                self.place_window(i);
            }
        }
        for l in &mut self.leaving {
            let shown = l.rect();
            place_parts(&mut l.win, shown, &self.style);
        }
        if self.closing.is_some() {
            for sub in self.all_subs() {
                sub.surface.commit();
            }
        }
        if running && self.mapped && !self.frame_pending {
            let surface = self.layer.wl_surface();
            surface.frame(&self.qh, FrameCallbackData(surface.clone()));
            self.frame_pending = true;
        }
    }

    /// The frame callback of the animations, with its timestamp: draw their
    /// next step. The first one after mapping starts the opening.
    pub fn frame_done(&mut self, time: u32) {
        self.frame_pending = false;
        let now = self.clock.frame(time).max(self.animated_to);
        if let Some(o) = &mut self.opening
            && o.start.is_none()
        {
            o.start = Some(now);
        }
        self.animate(now);
        // Nothing asked for another frame: nothing runs.
        if !self.frame_pending {
            self.clock.stop();
        }
        self.place_pill();
        self.commit_parent();
    }

    /// The icon key of `app_id` at the current scale.
    fn icon_key(&self, app_id: &str) -> icons::Key {
        icons::Key::new(
            app_id,
            self.style.icon_size as u32,
            self.style.icon_theme.clone(),
            self.style.icon_shadow,
            self.scale,
        )
    }

    /// The icon buffer for `key`, made from the received image. None if the
    /// image isn't there yet; it is requested then.
    fn icon_buffer(&mut self, key: &icons::Key) -> Option<WlBuffer> {
        if let Some(buffer) = self.icon_buffers.get(key) {
            return Some(buffer.clone());
        }
        let img = self.assets.icon(key, &self.style.font)?;
        match shm_buffer(&self.g, img.width, img.height, &img.data, Ignore, &self.qh) {
            Ok(buffer) => {
                self.icon_buffers.insert(key.clone(), buffer.clone());
                Some(buffer)
            }
            Err(e) => {
                warn!("icon buffer: {e}");
                None
            }
        }
    }

    /// Attach every window's current icon that is available, request the
    /// others, and commit the icons.
    fn update_icons(&mut self) {
        for i in 0..self.windows.len() {
            let Some(icon) = &self.windows[i].icon else {
                continue;
            };
            let key = self.icon_key(&self.windows[i].app_id);
            if icon.attached.as_ref() != Some(&key)
                && let Some(buffer) = self.icon_buffer(&key)
                && let Some(icon) = &mut self.windows[i].icon
            {
                icon.sub.attach(&buffer);
                icon.attached = Some(key);
            }
            if let Some(icon) = &self.windows[i].icon {
                icon.sub.surface.commit();
            }
        }
    }

    /// An icon arrived from the worker.
    pub fn icon_ready(&mut self, key: &icons::Key) {
        let wanted = self
            .windows
            .iter()
            .any(|w| w.icon.is_some() && self.icon_key(&w.app_id) == *key);
        // Before mapping, the map's relayout attaches it.
        if wanted && self.mapped {
            self.update_icons();
        }
    }

    /// The desktop entries changed: get every icon again.
    pub fn icons_reloaded(&mut self) {
        // Attached buffers may be in use; keep them until the overlay goes.
        self.stale_buffers
            .extend(self.icon_buffers.drain().map(|(_, buffer)| buffer));
        for icon in self.windows.iter_mut().filter_map(|w| w.icon.as_mut()) {
            icon.attached = None;
        }
        if self.mapped {
            self.update_icons();
        }
    }

    /// The title or app_id of a shown window changed.
    pub fn update_toplevel(&mut self, handle: &ExtForeignToplevelHandleV1, toplevel: &Toplevel) {
        let Some(i) = self.windows.iter().position(|w| w.handle == *handle) else {
            return;
        };
        let win = &mut self.windows[i];
        let app_changed = win.app_id != toplevel.app_id;
        let title_changed = win.title != toplevel.title;
        win.app_id.clone_from(&toplevel.app_id);
        win.title.clone_from(&toplevel.title);
        if app_changed && self.mapped {
            self.update_icons();
        }
        if title_changed && self.selected == Some(i) {
            self.update_pill();
            self.commit_parent();
        }
    }

    /// Run `f` on a window's (or the screenshot's) capture and apply what
    /// it reports.
    pub fn capture_update(
        &mut self,
        id: CaptureId,
        f: impl FnOnce(&mut Capture, &Globals) -> Option<CaptureEvent>,
    ) {
        if self.screenshot.as_ref().is_some_and(|s| s.id == id) {
            return self.screenshot_update(f);
        }
        let Some(i) = self.index_of(id) else { return };
        let event = f(&mut self.windows[i].capture, &self.g);
        match event {
            Some(CaptureEvent::Frame(frame)) => self.show_frame(i, frame),
            Some(CaptureEvent::Failed(why)) => {
                let win = &self.windows[i];
                warn!("capture of '{}' failed: {why}", win.identifier);
                // Without configure, the placeholder is attached on the next relayout.
                if win.shown.is_none() && self.configured {
                    win.sub.attach(&self.placeholder);
                    win.sub.surface.commit();
                }
            }
            None => {}
        }
    }

    fn screenshot_update(
        &mut self,
        f: impl FnOnce(&mut Capture, &Globals) -> Option<CaptureEvent>,
    ) {
        let Some(shot) = &mut self.screenshot else {
            return;
        };
        match f(&mut shot.capture, &self.g) {
            // Static, so the only one; it is shown when the overlay maps.
            Some(CaptureEvent::Frame(frame)) => {
                shot.frame = Some((frame.buffer, frame.transform));
            }
            Some(CaptureEvent::Failed(why)) => {
                warn!("output capture failed: {why}");
                self.screenshot = None; // maybe_map goes on without it
            }
            None => {}
        }
    }
    fn show_frame(&mut self, i: usize, frame: Frame) {
        let scale = self.scale;
        let win = &mut self.windows[i];
        // The layout used the announced capture size until now; only a
        // different size (or a rotation) moves anything.
        let laid_out = win.size(scale);
        win.shown = Some(Shown {
            width: frame.width,
            height: frame.height,
            transform: frame.transform,
        });
        let resized = win.size(scale) != laid_out;
        win.sub.surface.set_buffer_transform(frame.transform);
        win.sub.attach(&frame.buffer);
        if resized && self.mapped {
            self.relayout_with(true); // commits every thumbnail
        } else {
            win.sub.surface.commit();
        }
    }

    /// Raise and zoom the selection, and move the title pill to it.
    pub fn update_selection(&mut self) {
        // During an opening from the windows' places, it is raised once
        // that is done.
        if !self.stacked_by_start() {
            self.raise_selected();
        }
        self.animate(Instant::now());
        self.update_pill();
        self.sync_close();
        self.commit_parent();
    }

    /// The selected window, once laid out.
    fn selected_window(&self) -> Option<&Window> {
        let win = self.windows.get(self.selected?)?;
        (win.rect.w > 0 && win.rect.h > 0).then_some(win)
    }

    /// Show the selected window's title: keep, move or replace the pill, or
    /// request a new one from the worker. The parent commit is the caller's.
    fn update_pill(&mut self) {
        let (Some(sub), Some(style)) = (&self.pill_sub, &self.style.title) else {
            return;
        };
        let wanted = self
            .selected_window()
            .filter(|w| !w.title.trim().is_empty())
            .map(|w| {
                let max_width = w.rect.w.max(text::MIN_PILL_WIDTH).min(self.content_rect.w);
                let request = PillRequest {
                    text: w.title.clone(),
                    spans: Vec::new(),
                    max_width,
                    scale: self.scale,
                    style: style.clone(),
                };
                (w.id, request)
            });
        // A pill of another window goes right away; an outdated one of the
        // same window stays until its replacement arrives.
        let keep = matches!((&self.pill, &wanted), (Some(p), Some((id, _))) if p.window == *id);
        if !keep && let Some(old) = self.pill.take() {
            retire(&old.buffer);
            sub.surface.attach(None, 0, 0);
            sub.surface.commit();
        }
        let current = self.pill.as_ref().map(|p| (p.window, &p.request));
        match wanted {
            Some((id, request)) if current != Some((id, &request)) => {
                if self.pill_wanted.as_ref() != Some(&(id, request.clone())) {
                    self.assets.pill(id, request.clone());
                    self.pill_wanted = Some((id, request));
                }
            }
            _ => self.pill_wanted = None,
        }
        self.place_pill();
    }

    /// Put the pill below its window's icon, centered and inside the content
    /// rect.
    fn place_pill(&self) {
        let (Some(sub), Some(pill)) = (&self.pill_sub, &self.pill) else {
            return;
        };
        let Some(win) = self.windows.iter().find(|w| w.id == pill.window) else {
            return;
        };
        let r = self.shown_rect(win);
        let c = self.content_rect;
        let max_x = (c.x + c.w - pill.width).max(c.x);
        sub.place(IRect {
            x: (r.x + (r.w - pill.width) / 2).clamp(c.x, max_x),
            y: r.y + r.h + self.style.pill_offset(),
            w: pill.width,
            h: pill.height,
        });
        sub.surface.commit();
    }

    /// A pill arrived from the worker, tagged with its window's capture ID.
    pub fn pill_ready(&mut self, tag: u64, request: PillRequest, pill: text::Pill) {
        let window = match &self.pill_wanted {
            Some((id, wanted)) if u64::from(id.raw()) == tag && *wanted == request => *id,
            _ => return, // the selection or title changed meanwhile
        };
        self.pill_wanted = None;
        let Some(sub) = &self.pill_sub else { return };
        let img = &pill.image;
        let buffer = match shm_buffer(
            &self.g,
            img.width,
            img.height,
            &img.data,
            OnceBuffer::default(),
            &self.qh,
        ) {
            Ok(buffer) => buffer,
            Err(e) => {
                warn!("title buffer: {e}");
                return;
            }
        };
        sub.attach(&buffer);
        if let Some(old) = self.pill.take() {
            retire(&old.buffer);
        }
        self.pill = Some(ShownPill {
            window,
            request,
            buffer,
            width: pill.width,
            height: pill.height,
        });
        self.place_pill();
        self.commit_parent();
    }

    /// The first-frame timeout expired.
    pub fn deadline_passed(&mut self) {
        self.deadline_passed = true;
        self.maybe_map();
    }

    /// wl-wallpaper was asked for its picture of the output: wait for it
    /// (`set_wallpaper`) before mapping, at most until the deadline.
    pub fn wait_for_wallpaper(&mut self) {
        if !self.mapped {
            self.wallpaper_pending = true;
        }
    }

    /// wl-wallpaper's picture arrived (None: it didn't, and what the
    /// config names stays): the card and the background show it, from
    /// the map, or now if the deadline passed before it came.
    pub fn set_wallpaper(&mut self, wallpaper: Option<Rc<Wallpaper>>) {
        self.wallpaper_pending = false;
        let Some(wallpaper) = wallpaper else {
            return self.maybe_map();
        };
        // The old one goes once the new one is attached.
        let _old = self.wallpaper.replace(wallpaper);
        if self.mapped {
            self.attach_background();
            self.attach_card();
            self.card.surface.commit();
            self.layer.commit();
        } else {
            self.maybe_map();
        }
    }

    /// Map once configured, every capture knows its size (frames fill in
    /// as they arrive) and the screenshot is in, or the deadline passed.
    pub fn maybe_map(&mut self) {
        if self.mapped || !self.configured {
            return;
        }
        let shot_ready =
            !self.awaiting_output && self.screenshot.as_ref().is_none_or(|s| s.frame.is_some());
        let ready =
            shot_ready && !self.wallpaper_pending && self.windows.iter().all(|w| w.capture.sized());
        if !self.deadline_passed && !ready {
            return;
        }
        self.mapped = true;
        self.awaiting_output = false; // the deadline passed first
        // Without a screenshot, the card starts as the wallpaper in place.
        let shrink = self.screenshot.as_ref().is_some_and(|s| s.frame.is_some());
        if !shrink {
            self.screenshot = None;
        }
        self.attach_background();
        let animated = !self.style.open_duration.is_zero();
        // The thumbnails start transparent, to fade in.
        let crossfade = shrink && animated && self.start_crossfade();
        self.opening = animated.then_some(Opening {
            start: None,
            shrink,
            crossfade,
        });
        if shrink {
            // The screen looks unchanged: the screenshot covers the output.
            (self.shrink, self.slide) = (0.0, 0.0);
        } else {
            self.shrink = 1.0;
            self.slide = if animated { 0.0 } else { 1.0 };
            self.show_content();
        }
        if self.opening.is_some() {
            self.stack_starts();
        }
        self.attach_card();
        self.attach_shot();
        self.relayout(); // commits the parent, mapping it
    }

    /// Whether thumbnails that start where their windows are keep their
    /// windows' stacking: during the opening, if any do.
    fn stacked_by_start(&self) -> bool {
        self.opening.is_some() && self.windows.iter().any(|w| w.start.is_some())
    }

    /// Stack the thumbnails that start where their windows are like the
    /// windows, the topmost on top, above the others. Applied on the
    /// parent commit.
    fn stack_starts(&self) {
        let starts: Vec<Option<Start>> = self.windows.iter().map(|w| w.start).collect();
        for i in opening::raise_order(&starts) {
            (self.windows[i].sub.subsurface).place_below(&self.stack_top.surface);
        }
    }

    /// Raise the selected thumbnail above the others. Applied on the
    /// parent commit.
    fn raise_selected(&self) {
        if let Some(win) = self.selected.and_then(|i| self.windows.get(i)) {
            win.sub.subsurface.place_below(&self.stack_top.surface);
        }
    }

    /// The window whose thumbnail or icon is at (`x`, `y`). Windows are
    /// where they end up, also while they move in.
    pub fn hit(&self, x: f64, y: f64) -> Option<usize> {
        if !self.mapped {
            return None;
        }
        // Icons are on top, so they win where they cover a thumbnail; the
        // selection is raised and zoomed, so it wins over the others.
        let on_icon =
            |w: &Window| w.icon.is_some() && self.icon_rect(self.zoomed_rect(w)).contains(x, y);
        let on_selected = (self.selected_window())
            .filter(|w| self.zoomed_rect(w).contains(x, y))
            .and(self.selected);
        (self.windows.iter().position(on_icon))
            .or(on_selected)
            .or_else(|| self.windows.iter().position(|w| w.rect.contains(x, y)))
    }

    pub fn select(&mut self, i: usize) {
        if i < self.windows.len() && self.selected != Some(i) {
            self.selected = Some(i);
            self.update_selection();
        }
    }

    /// Move to the nearest window in `dir`.
    pub fn move_selection(&mut self, dir: Dir) {
        let Some(cur) = self.selected else {
            self.select(0);
            return;
        };
        let rects: Vec<layout::Rect> = self
            .windows
            .iter()
            .map(|w| {
                let r = w.rect;
                layout::Rect::new(r.x as f64, r.y as f64, r.w as f64, r.h as f64)
            })
            .collect();
        if let Some(next) = layout::neighbor(&rects, cur, dir) {
            self.select(next);
        }
    }

    /// Cycle in input order.
    pub fn cycle(&mut self, step: isize) {
        let n = self.windows.len();
        if n == 0 {
            return;
        }
        let next = match self.selected {
            Some(cur) => (cur as isize + step).rem_euclid(n as isize) as usize,
            None if step > 0 => 0,
            None => n - 1,
        };
        self.select(next);
    }

    /// Remove a closed window: its thumbnail shrinks and fades out, and the
    /// others move to their new places. The selection moves to its
    /// successor.
    pub fn remove(&mut self, i: usize) {
        let from = self.shown_rect(&self.windows[i]);
        let mut win = self.windows.remove(i);
        if self.mapped && self.g.alpha_modifier.is_some() {
            let (g, qh) = (self.g.clone(), self.qh.clone());
            for sub in win.subs() {
                sub.start_fade(&g, 1.0, &qh); // corrected by apply_alpha
            }
            self.leaving.push(Leaving {
                win,
                from,
                start: None,
                t: 0.0,
            });
        }
        let n = self.windows.len();
        self.selected = match self.selected {
            _ if n == 0 => None,
            Some(s) if s > i => Some(s - 1),
            Some(s) if s == i => Some(i.min(n - 1)),
            other => other,
        };
        if n > 0 {
            self.relayout_with(true); // moves the close button, animates
        } else {
            self.sync_close();
            self.animate(Instant::now());
            self.commit_parent();
        }
    }

    /// The close of window `i` was requested: it shrinks and dims until it
    /// goes (`remove`) or the request times out (`close_timed_out`).
    /// Returns its ID.
    pub fn mark_closing(&mut self, i: usize) -> Option<CaptureId> {
        let (g, qh) = (self.g.clone(), self.qh.clone());
        let alpha = self.fade * self.close_alpha;
        let win = self.windows.get_mut(i)?;
        win.pending_close = true;
        let id = win.id;
        for sub in win.subs() {
            sub.start_fade(&g, alpha, &qh); // corrected by apply_alpha
        }
        self.animate(Instant::now());
        self.commit_parent();
        Some(id)
    }

    /// The window `id` didn't close after all (it asked first, or ignored
    /// the request): it comes back.
    pub fn close_timed_out(&mut self, id: CaptureId) {
        let Some(i) = self.index_of(id) else { return };
        self.windows[i].pending_close = false;
        self.animate(Instant::now());
        self.commit_parent();
    }

    /// The pointer moved to (`x`, `y`): select the window under it, or
    /// whose close button it is on, and highlight the close button.
    pub fn hover(&mut self, x: f64, y: f64) {
        self.pointer = Some((x, y));
        if let Some(i) = self.close_hit(x, y).or_else(|| self.hit(x, y)) {
            self.select(i);
        }
        if self.sync_close() {
            self.commit_parent();
        }
    }

    /// The pointer left the overlay.
    pub fn unhover(&mut self) {
        self.pointer = None;
        if self.sync_close() {
            self.commit_parent();
        }
    }

    /// The window whose close button is at (`x`, `y`).
    pub fn close_hit(&self, x: f64, y: f64) -> Option<usize> {
        if !self.mapped || self.close_sub.is_none() {
            return None;
        }
        let i = self.index_of(self.close_on?)?;
        let r = self.close_rect(self.zoomed_rect(&self.windows[i]));
        r.contains(x, y).then_some(i)
    }

    /// The close button of a window shown at `shown`: centered on its
    /// top-right corner, on the output.
    fn close_rect(&self, shown: IRect) -> IRect {
        let s = self.style.close.size();
        let max_x = (self.width as i32 - s).max(0);
        let max_y = (self.height as i32 - s).max(0);
        IRect {
            x: (shown.x + shown.w - s / 2).clamp(0, max_x),
            y: (shown.y - s / 2).clamp(0, max_y),
            w: s,
            h: s,
        }
    }

    /// Put the close button on the selected window, highlighted if the
    /// pointer is on it. Returns whether anything changed; the parent
    /// commit is the caller's then.
    fn sync_close(&mut self) -> bool {
        if self.close_sub.is_none() {
            return false;
        }
        let on = self.selected_window().map(|w| w.id);
        self.close_on = on; // close_hit looks at it
        let hovered = (self.pointer).is_some_and(|(x, y)| self.close_hit(x, y).is_some());
        let state = on.map(|id| (id, hovered));
        if state == self.close_shown {
            return false;
        }
        let moved = on != self.close_shown.map(|(id, _)| id);
        self.close_shown = state;
        self.attach_close();
        if moved {
            self.place_close();
        }
        true
    }

    /// Attach the close button's buffer while it is on a window, at the
    /// current scale, or detach it. Committed right away.
    fn attach_close(&mut self) {
        let buffer = (self.close_shown).and_then(|(_, hovered)| self.close_buffer(hovered));
        let Some(sub) = &self.close_sub else { return };
        match &buffer {
            Some(buffer) => sub.attach(buffer),
            None => sub.surface.attach(None, 0, 0),
        }
        sub.surface.commit();
    }

    /// The close button's buffer at the current scale, `hovered` or not,
    /// drawn when first needed.
    fn close_buffer(&mut self, hovered: bool) -> Option<WlBuffer> {
        let key = (self.scale, hovered);
        if let Some(buffer) = self.close_buffers.get(&key) {
            return Some(buffer.clone());
        }
        let img = close_button::render(&self.style.close, self.scale, hovered);
        match shm_buffer(&self.g, img.width, img.height, &img.data, Ignore, &self.qh) {
            Ok(buffer) => {
                self.close_buffers.insert(key, buffer.clone());
                Some(buffer)
            }
            Err(e) => {
                warn!("close button buffer: {e}");
                None
            }
        }
    }

    /// Put the close button on its window's corner where the window is
    /// shown, and commit it.
    fn place_close(&self) {
        let Some(sub) = &self.close_sub else { return };
        let Some(win) = (self.close_on).and_then(|id| self.windows.iter().find(|w| w.id == id))
        else {
            return;
        };
        let r = self.close_rect(self.shown_rect(win));
        let pad = self.style.close.pad();
        sub.place(IRect {
            x: r.x - pad,
            y: r.y - pad,
            w: r.w + 2 * pad,
            h: r.h + 2 * pad,
        });
        sub.surface.commit();
    }
}

impl Drop for Overlay {
    fn drop(&mut self) {
        // Before the surface, or it is a protocol error.
        if let Some(alpha) = self.main_alpha.take() {
            alpha.destroy();
        }
        self.viewport.destroy();
        self.background.destroy();
        self.placeholder.destroy();
        self.card_color.destroy();
        self.transparent.destroy();
        // Like capture buffers, attached ones may be destroyed right away.
        for buffer in self.icon_buffers.values().chain(&self.stale_buffers) {
            buffer.destroy();
        }
        if let Some(pill) = &self.pill {
            pill.buffer.destroy();
        }
        for buffer in self.close_buffers.values() {
            buffer.destroy();
        }
    }
}

/// A 1x1 buffer of an 0xRRGGBBAA color, for scaling with a viewport.
fn color_buffer(g: &Globals, rgba: u32, qh: &Qh) -> std::io::Result<WlBuffer> {
    // Both buffer kinds take premultiplied alpha.
    let [r, gr, b, a] = rgba.to_be_bytes().map(|c| c as f64 / 255.0);
    let [r, gr, b] = [r, gr, b].map(|c| c * a);
    if let Some(single_pixel) = &g.single_pixel {
        let c = |v: f64| (v * u32::MAX as f64) as u32;
        return Ok(single_pixel.create_u32_rgba_buffer(c(r), c(gr), c(b), c(a), qh, Ignore));
    }
    let mut pool = RawPool::new(4, &g.shm).map_err(std::io::Error::other)?;
    let c = |v: f64| (v * 255.0).round() as u32;
    let pixel = c(a) << 24 | c(r) << 16 | c(gr) << 8 | c(b);
    pool.mmap()[..4].copy_from_slice(&pixel.to_le_bytes());
    Ok(pool.create_buffer(0, 1, 1, 4, wl_shm::Format::Argb8888, Ignore, qh))
}

/// An 0xRRGGBBAA color drawn over black, opaque.
fn over_black(rgba: u32) -> u32 {
    let [r, g, b, a] = rgba.to_be_bytes();
    let c = |v: u8| ((v as u32 * a as u32 + 127) / 255) as u8;
    u32::from_be_bytes([c(r), c(g), c(b), 0xff])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opaque_background() {
        assert_eq!(over_black(0x000000b3), 0x000000ff);
        assert_eq!(over_black(0xff8000ff), 0xff8000ff);
        assert_eq!(over_black(0xff000080), 0x800000ff);
        assert_eq!(over_black(0xffffff00), 0x000000ff);
    }

    #[test]
    fn easing() {
        assert_eq!(ease_out(-1.0), 0.0);
        assert_eq!(ease_out(0.0), 0.0);
        assert_eq!(ease_out(1.0), 1.0);
        assert_eq!(ease_out(2.0), 1.0);
        assert!(ease_out(0.5) > 0.5);
        let ms = Duration::from_millis;
        assert_eq!(progress(ms(125), ms(250)), 0.5);
        assert_eq!(progress(ms(1), Duration::ZERO), 1.0);
    }
}
