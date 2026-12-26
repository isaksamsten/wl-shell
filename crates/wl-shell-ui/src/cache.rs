//! A cache of ready `WlBuffer`s, so drawing a frame renders nothing:
//!
//! - Icons and app name labels, by key (one per app and output scale),
//!   and icons by name (menu rows). A widget's tiles are icons too: a new
//!   tile replaces the app's older ones of its size, and until it is
//!   there, the older one (or the app's icon) stands in. They are rendered by the worker; the
//!   program turns the results into buffers as they arrive. A tile whose
//!   animated canvases play apart also keeps what it left out
//!   (`PaintedTile`), so every view showing it can play them, not only
//!   those that saw it painted.
//! - Shapes (shapes.rs), rendered here on first use for a size, color and
//!   scale. The most recently used few dozen are kept.
//!
//! Replaced buffers are only destroyed by `trim`, which the program calls
//! when none can be attached anymore (between shows, or after a frame that
//! no longer uses them): one replaced mid-frame may still be attached, or
//! about to be with the next parent commit.

use std::collections::HashMap;
use std::ffi::c_void;
use std::ptr::NonNull;

use smithay_client_toolkit::shm::raw::RawPool;
use wayland_client::{
    QueueHandle,
    protocol::{wl_buffer::WlBuffer, wl_shm},
};

use wl_shell_core::globals::{Globals, Ignore};
use wl_shell_core::{Program, Shell};
use wl_shell_log::warn;
use wl_shell_render::worker::LabelKey;
use wl_shell_render::{Image, icons, shadow, text, ui};

use crate::shapes::{Shape, ShapeKey, strip_image};

/// Shapes kept: a strip of a dozen cards has four shadow strips each.
const MAX_SHAPES: usize = 64;
/// Labels kept per app: a few names, at a few scales.
const MAX_LABELS_PER_APP: usize = 8;

/// A buffer and its logical size.
#[derive(Clone, Debug)]
pub struct Sized {
    pub buffer: WlBuffer,
    pub width: i32,
    pub height: i32,
}

/// What a widget's tile left out when it was painted (`Done::Tile`):
/// its animated canvases, and the request that painted it.
#[derive(Clone, Debug)]
pub struct PaintedTile {
    pub request: ui::Request,
    pub live: Vec<ui::LivePart>,
}

#[derive(Default)]
pub struct Cache {
    icons: HashMap<icons::Key, WlBuffer>,
    /// Tiles' left-out parts, by the key of their icon.
    tiles: HashMap<icons::Key, PaintedTile>,
    /// None: there is no such icon.
    named: HashMap<icons::NamedIcon, Option<WlBuffer>>,
    labels: Vec<(LabelKey, Sized)>,
    /// Most recently used first.
    shapes: Vec<(ShapeKey, Shape)>,
    /// Replaced buffers, destroyed by `trim`.
    stale: Vec<WlBuffer>,
}

impl Cache {
    pub fn icon(&self, key: &icons::Key) -> Option<WlBuffer> {
        self.icons.get(key).cloned()
    }

    /// The icon of `key`; for a tile that isn't there yet, the app's
    /// last tile (of its size if there is one), else the app's icon.
    pub fn icon_or_older(&self, key: &icons::Key) -> Option<WlBuffer> {
        if let Some(b) = self.icons.get(key) {
            return Some(b.clone());
        }
        let tile = key.tile?;
        let same = |k: &icons::Key| {
            k.app_id == key.app_id && k.scale == key.scale && k.shadow == key.shadow
        };
        let older = (self.icons.iter())
            .filter(|(k, _)| same(k) && k.tile.is_some())
            .max_by_key(|(k, _)| {
                let t = k.tile.unwrap_or(tile);
                ((t.w, t.h) == (tile.w, tile.h), t.version)
            });
        match older {
            Some((_, b)) => Some(b.clone()),
            None => self.icons.get(&key.clone().with_tile(None)).cloned(),
        }
    }

    pub fn insert_icon<P: Program>(
        &mut self,
        g: &Globals,
        key: icons::Key,
        img: &Image,
        qh: &QueueHandle<Shell<P>>,
    ) {
        match shm_buffer(g, img, qh) {
            Ok(buffer) => {
                // A tile replaces its app's older ones of its size.
                if let Some(tile) = key.tile {
                    let older: Vec<icons::Key> = (self.icons.keys())
                        .filter(|k| {
                            k.app_id == key.app_id
                                && k.scale == key.scale
                                && k.shadow == key.shadow
                                && k.tile.is_some_and(|t| {
                                    (t.w, t.h) == (tile.w, tile.h) && t.version != tile.version
                                })
                        })
                        .cloned()
                        .collect();
                    for k in older {
                        self.stale.extend(self.icons.remove(&k));
                        self.tiles.remove(&k);
                    }
                }
                if let Some(old) = self.icons.insert(key, buffer) {
                    self.stale.push(old);
                }
            }
            Err(e) => warn!("icon buffer: {e}"),
        }
    }

    /// What tile `key` left out when it was painted, if it was.
    pub fn tile(&self, key: &icons::Key) -> Option<&PaintedTile> {
        self.tiles.get(key)
    }

    /// Keep what tile `key` left out (it arrives after its icon; without
    /// the icon there is nothing to play it over).
    pub fn insert_tile(&mut self, key: icons::Key, request: ui::Request, live: Vec<ui::LivePart>) {
        if self.icons.contains_key(&key) {
            self.tiles.insert(key, PaintedTile { request, live });
        }
    }

    /// The icon named by `key`: None if it hasn't arrived, Some(None) if
    /// there is none.
    pub fn named_icon(&self, key: &icons::NamedIcon) -> Option<Option<WlBuffer>> {
        self.named.get(key).cloned()
    }

    pub fn insert_named_icon<P: Program>(
        &mut self,
        g: &Globals,
        key: icons::NamedIcon,
        img: Option<&Image>,
        qh: &QueueHandle<Shell<P>>,
    ) {
        let buffer = img.and_then(|img| {
            shm_buffer(g, img, qh)
                .inspect_err(|e| warn!("icon buffer: {e}"))
                .ok()
        });
        if let Some(Some(old)) = self.named.insert(key, buffer) {
            self.stale.push(old);
        }
    }

    pub fn label(&self, key: &LabelKey) -> Option<&Sized> {
        self.labels.iter().find(|(k, _)| k == key).map(|(_, s)| s)
    }

    /// The widest cached label of these.
    pub fn widest_label<'a>(&self, keys: impl IntoIterator<Item = &'a LabelKey>) -> i32 {
        keys.into_iter()
            .filter_map(|k| self.label(k))
            .map(|s| s.width)
            .max()
            .unwrap_or(0)
    }

    pub fn insert_label<P: Program>(
        &mut self,
        g: &Globals,
        key: LabelKey,
        pill: &text::Pill,
        qh: &QueueHandle<Shell<P>>,
    ) {
        let buffer = match shm_buffer(g, &pill.image, qh) {
            Ok(buffer) => buffer,
            Err(e) => return warn!("label buffer: {e}"),
        };
        let sized = Sized {
            buffer,
            width: pill.width,
            height: pill.height,
        };
        match self.labels.iter_mut().find(|(k, _)| *k == key) {
            Some((_, old)) => self.stale.push(std::mem::replace(old, sized).buffer),
            None => {
                // Labels that change (a widget's clock) push out their
                // app's oldest ones.
                let app = key.app_id.clone();
                self.labels.push((key, sized));
                let of_app =
                    |l: &[(LabelKey, Sized)]| l.iter().filter(|(k, _)| k.app_id == app).count();
                while of_app(&self.labels) > MAX_LABELS_PER_APP {
                    if let Some(i) = self.labels.iter().position(|(k, _)| k.app_id == app) {
                        self.stale.push(self.labels.remove(i).1.buffer);
                    }
                }
            }
        }
    }

    /// The shape for `key`, rendered now if it isn't cached.
    pub fn shape<P: Program>(
        &mut self,
        g: &Globals,
        key: ShapeKey,
        qh: &QueueHandle<Shell<P>>,
    ) -> Option<Shape> {
        if let Some(i) = self.shapes.iter().position(|(k, _)| *k == key) {
            let entry = self.shapes.remove(i);
            let shape = entry.1.clone();
            self.shapes.insert(0, entry);
            return Some(shape);
        }
        let (img, rect) = key.render()?;
        let buffer = shm_buffer(g, &img, qh)
            .inspect_err(|e| warn!("shape buffer: {e}"))
            .ok()?;
        let shape = Shape { buffer, rect };
        self.shapes.insert(0, (key, shape.clone()));
        Some(shape)
    }

    /// The four sides of a `w`x`h` card's shadow (top, bottom, left,
    /// right; None where empty), rendered together if any is missing.
    pub fn card_shadow<P: Program>(
        &mut self,
        g: &Globals,
        (w, h): (i32, i32),
        shadow: shadow::Settings,
        scale: i32,
        qh: &QueueHandle<Shell<P>>,
    ) -> [Option<Shape>; 4] {
        let key = |side: u8| ShapeKey::CardShadow {
            w,
            h,
            shadow,
            side,
            scale,
        };
        let cached = |cache: &Self, side| cache.shapes.iter().any(|(k, _)| *k == key(side));
        if (0..4).all(|side| cached(self, side)) {
            return [0, 1, 2, 3].map(|side| self.shape(g, key(side), qh));
        }
        let strips = shadow::render(w, h, &shadow, scale);
        let mut side = 0;
        strips.map(|strip| {
            let k = key(side);
            side += 1;
            let strip = strip?;
            let img = strip_image(strip.width, strip.height, strip.pixels);
            let buffer = shm_buffer(g, &img, qh)
                .inspect_err(|e| warn!("shadow buffer: {e}"))
                .ok()?;
            let shape = Shape {
                buffer,
                rect: strip.rect,
            };
            match self.shapes.iter_mut().find(|(sk, _)| *sk == k) {
                Some((_, old)) => self
                    .stale
                    .push(std::mem::replace(old, shape.clone()).buffer),
                None => self.shapes.insert(0, (k, shape.clone())),
            }
            Some(shape)
        })
    }

    /// Forget icons and labels, e.g. because the config or the desktop
    /// entries changed.
    pub fn clear_icons(&mut self) {
        self.stale.extend(self.icons.drain().map(|(_, b)| b));
        self.tiles.clear();
        self.stale.extend(self.named.drain().filter_map(|(_, b)| b));
        self.stale
            .extend(self.labels.drain(..).map(|(_, s)| s.buffer));
    }

    /// Forget shapes, e.g. because the config changed.
    pub fn clear_shapes(&mut self) {
        self.stale
            .extend(self.shapes.drain(..).map(|(_, s)| s.buffer));
    }

    /// When no replaced buffer can be attached anymore: destroy them, and
    /// the least recently used shapes.
    pub fn trim(&mut self) {
        while self.shapes.len() > MAX_SHAPES {
            if let Some((_, s)) = self.shapes.pop() {
                self.stale.push(s.buffer);
            }
        }
        for buffer in self.stale.drain(..) {
            buffer.destroy();
        }
    }
}

/// An shm buffer holding `img`. The pool is gone once this returns; the
/// buffer keeps the memory alive.
pub fn shm_buffer<P: Program>(
    g: &Globals,
    img: &Image,
    qh: &QueueHandle<Shell<P>>,
) -> std::io::Result<WlBuffer> {
    Ok(shm_pool(g, img, qh)?.0)
}

/// An shm buffer of `size` that is empty but for `part`, at (`x`, `y`) on
/// it. The empty rows take no memory.
pub fn shm_buffer_part<P: Program>(
    g: &Globals,
    size: (u32, u32),
    part: &Image,
    (x, y): (u32, u32),
    qh: &QueueHandle<Shell<P>>,
) -> std::io::Result<WlBuffer> {
    let stride = size.0 as usize * 4;
    let len = stride * size.1 as usize;
    let row = part.width as usize * 4;
    let fits = x as u64 + part.width as u64 <= size.0 as u64
        && y as u64 + part.height as u64 <= size.1 as u64
        && part.data.len() == row * part.height as usize;
    if len > i32::MAX as usize || row == 0 || part.height == 0 || !fits {
        return Err(std::io::Error::other("bad buffer size"));
    }
    // New files read as zeros.
    let mut pool = RawPool::new(len, &g.shm).map_err(std::io::Error::other)?;
    let map = pool.mmap();
    for (j, src) in part.data.chunks_exact(row).enumerate() {
        let start = (y as usize + j) * stride + x as usize * 4;
        map[start..start + row].copy_from_slice(src);
    }
    Ok(pool.create_buffer(
        0,
        size.0 as i32,
        size.1 as i32,
        stride as i32,
        wl_shm::Format::Argb8888,
        Ignore,
        qh,
    ))
}

/// `shm_buffer`, with its memory kept mapped, so what it shows can be read
/// back without a copy (and without the memory a copy would take). Only
/// the mapping is kept, not the file: a view may hold hundreds of these,
/// and a descriptor each would run out of them.
pub fn shm_buffer_kept<P: Program>(
    g: &Globals,
    img: &Image,
    qh: &QueueHandle<Shell<P>>,
) -> std::io::Result<(WlBuffer, Kept)> {
    let (buffer, pool) = shm_pool(g, img, qh)?;
    let len = img.data.len();
    // SAFETY: a new shared read-only mapping of the pool's `len` bytes
    // (its file is at least that long, and only we could shrink it);
    // unmapped on drop, and only read through `with_data`. It outlives
    // the file, closed when `pool` drops.
    let ptr = unsafe {
        rustix::mm::mmap(
            std::ptr::null_mut(),
            len,
            rustix::mm::ProtFlags::READ,
            rustix::mm::MapFlags::SHARED,
            &pool,
            0,
        )?
    };
    let map = NonNull::new(ptr).ok_or_else(|| std::io::Error::other("mmap returned null"))?;
    let kept = Kept {
        map,
        len,
        width: img.width,
        height: img.height,
    };
    Ok((buffer, kept))
}

fn shm_pool<P: Program>(
    g: &Globals,
    img: &Image,
    qh: &QueueHandle<Shell<P>>,
) -> std::io::Result<(WlBuffer, RawPool)> {
    let len = img.data.len();
    if len > i32::MAX as usize || len != img.width as usize * img.height as usize * 4 || len == 0 {
        return Err(std::io::Error::other("bad buffer size"));
    }
    let mut pool = RawPool::new(len, &g.shm).map_err(std::io::Error::other)?;
    pool.mmap()[..len].copy_from_slice(&img.data);
    let buffer = pool.create_buffer(
        0,
        img.width as i32,
        img.height as i32,
        img.width as i32 * 4,
        wl_shm::Format::Argb8888,
        Ignore,
        qh,
    );
    Ok((buffer, pool))
}

/// The pixels of a buffer made by `shm_buffer_kept`: premultiplied BGRA,
/// `width * 4` bytes a row.
pub struct Kept {
    map: NonNull<c_void>,
    len: usize,
    pub width: u32,
    pub height: u32,
}

// SAFETY: a read-only mapping, owned alone and never written through.
unsafe impl Send for Kept {}
unsafe impl Sync for Kept {}

impl Kept {
    /// Read the pixels.
    pub fn with_data<R>(&self, f: impl FnOnce(&[u8]) -> R) -> R {
        // SAFETY: the mapping is `len` readable bytes and lives as long
        // as `self`; nothing writes the buffer's memory after it is made.
        f(unsafe { std::slice::from_raw_parts(self.map.as_ptr().cast::<u8>(), self.len) })
    }
}

impl Drop for Kept {
    fn drop(&mut self) {
        // SAFETY: the mapping made in `shm_buffer_kept`, unmapped once;
        // `with_data`'s borrows end with `self`.
        unsafe {
            let _ = rustix::mm::munmap(self.map.as_ptr(), self.len);
        }
    }
}

impl std::fmt::Debug for Kept {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Kept({}x{})", self.width, self.height)
    }
}

/// A 1x1 buffer of an 0xRRGGBBAA color, for scaling with a viewport.
pub fn color_buffer<P: Program>(
    g: &Globals,
    rgba: u32,
    qh: &QueueHandle<Shell<P>>,
) -> std::io::Result<WlBuffer> {
    // Both buffer kinds take premultiplied alpha.
    let [r, gr, b, a] = rgba.to_be_bytes().map(|c| c as f64 / 255.0);
    let [r, gr, b] = [r, gr, b].map(|c| c * a);
    if let Some(single_pixel) = &g.single_pixel {
        let c = |v: f64| (v * u32::MAX as f64) as u32;
        return Ok(single_pixel.create_u32_rgba_buffer(c(r), c(gr), c(b), c(a), qh, Ignore));
    }
    let c = |v: f64| (v * 255.0).round() as u8;
    let img = Image {
        width: 1,
        height: 1,
        data: vec![c(b), c(gr), c(r), c(a)],
    };
    shm_buffer(g, &img, qh)
}
