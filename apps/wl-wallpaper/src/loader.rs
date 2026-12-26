//! The worker: decode an image file and make an output's buffer of it
//! (see fit.rs), off the event loop. Requests go over a channel; results
//! come back through a calloop channel.
//!
//! Requests that arrive together are done together, so outputs that show
//! the same file decode it once; the decoded image is dropped as soon as
//! they are done. A request no output wants anymore (`Loader::want`) is
//! skipped, and a stale result is dropped by the caller.
//!
//! A wallpaper buffer comes with a small copy of itself (`Thumb`), to
//! measure the contrast under desktop widgets, and with their dims
//! painted into it (contrast.rs); a color with dims is a buffer too.
//! Where a widget has glass, it comes with a blurred copy of itself too
//! (`Loaded::glass`), at a quarter of its size, dims included. With dims,
//! it comes without them too (`Loaded::clean`), for the root surface, which
//! compositors may show without the widgets (umbriel's overview).
//!
//! Depth maps (depth.rs) are jobs of their own (`MapKey`), so one that
//! comes late doesn't make the wallpaper again. They are done right after
//! the buffers of the same file.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Instant, SystemTime};

use calloop::channel;
use image::imageops::{self, FilterType};
use image::{DynamicImage, ImageDecoder, ImageReader, RgbaImage};
use wl_shell_log::{info, warn};
use wl_shell_render::{Image, blur};

use crate::config::Fit;
use crate::contrast::{self, Dim, Thumb};
use crate::depth::DepthMap;
use crate::fit::{self, Placement, Rect};

/// One output buffer: the file (and its modification time, so a changed
/// file is another buffer), the buffer's size, and how the image fills it.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Key {
    /// None: just `color` (with dims).
    pub path: Option<PathBuf>,
    pub mtime: Option<SystemTime>,
    /// Buffer pixels.
    pub size: (u32, u32),
    pub fit: Fit,
    /// 0xRRGGBBff, around and behind the image.
    pub color: u32,
    /// For a backdrop: blurred, scaled down and tinted.
    pub backdrop: Option<Blur>,
    /// Desktop widgets' dims, painted over it.
    pub dims: Vec<Dim>,
    /// For desktop widgets' glass: a blurred copy, by this radius
    /// (buffer pixels).
    pub glass: Option<u32>,
}

impl Key {
    /// What it is made of, for messages.
    fn name(&self) -> String {
        match &self.path {
            Some(p) => p.display().to_string(),
            None => format!("#{:06x}", self.color >> 8),
        }
    }
}

/// The depth map for one output's buffer.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct MapKey {
    pub path: PathBuf,
    pub mtime: Option<SystemTime>,
    /// The buffer's size.
    pub size: (u32, u32),
    pub fit: Fit,
}

impl MapKey {
    /// The map of the wallpaper `key`; None if it has no depth: a color,
    /// a backdrop, or tiled.
    pub fn of(key: &Key) -> Option<Self> {
        if key.backdrop.is_some() || key.fit == Fit::Tile {
            return None;
        }
        Some(Self {
            path: key.path.clone()?,
            mtime: key.mtime,
            size: key.size,
            fit: key.fit,
        })
    }
}

/// Glass is blurred at most this much smaller than the buffer.
const GLASS_DOWNSCALE: u32 = 4;

/// How a backdrop is made of the wallpaper.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Blur {
    /// Buffer pixels.
    pub radius: u32,
    /// Premultiplied 0xRRGGBBAA over the blurred image.
    pub tint: u32,
}

pub struct Loaded {
    pub key: Key,
    pub result: Result<Image, String>,
    /// For a wallpaper (not a backdrop): a copy to measure.
    pub thumb: Option<Arc<Thumb>>,
    /// With `Key::glass`: the blurred copy.
    pub glass: Option<Arc<Image>>,
    /// With dims: the image without them.
    pub clean: Option<Image>,
}

/// What the worker is done with.
pub enum Done {
    Image(Box<Loaded>),
    /// None: there is no map (or a broken one).
    Map(MapKey, Option<Arc<DepthMap>>),
}

/// Requests, done together.
#[derive(Default)]
struct Batch {
    images: Vec<Key>,
    maps: Vec<MapKey>,
}

#[derive(Default)]
struct Wanted {
    images: HashSet<Key>,
    maps: HashSet<MapKey>,
}

pub struct Loader {
    jobs: mpsc::Sender<Batch>,
    /// Requests not sent yet.
    queue: Batch,
    wanted: Arc<Mutex<Wanted>>,
}

impl Loader {
    pub fn spawn() -> std::io::Result<(Self, channel::Channel<Done>)> {
        let (jobs, inbox) = mpsc::channel::<Batch>();
        let (results, channel) = channel::channel();
        let wanted: Arc<Mutex<Wanted>> = Arc::default();
        let worker_wanted = wanted.clone();
        std::thread::Builder::new()
            .name("wl-wallpaper-loader".into())
            .spawn(move || work(inbox, results, worker_wanted))?;
        let loader = Self {
            jobs,
            queue: Batch::default(),
            wanted,
        };
        Ok((loader, channel))
    }

    /// Make the buffer for `key`, once `flush`ed.
    pub fn request(&mut self, key: Key) {
        self.queue.images.push(key);
    }

    /// Read the map for `key`, once `flush`ed.
    pub fn request_map(&mut self, key: MapKey) {
        self.queue.maps.push(key);
    }

    /// Send the requests since the last flush, together, so that outputs
    /// showing the same file decode it once. Only `images` and `maps` are
    /// still wanted: older requests for others are skipped.
    pub fn flush(&mut self, images: HashSet<Key>, maps: HashSet<MapKey>) {
        *self.wanted.lock().unwrap() = Wanted { images, maps };
        if !(self.queue.images.is_empty() && self.queue.maps.is_empty()) {
            let _ = self.jobs.send(std::mem::take(&mut self.queue));
        }
    }
}

fn work(inbox: mpsc::Receiver<Batch>, results: channel::Sender<Done>, wanted: Arc<Mutex<Wanted>>) {
    while let Ok(Batch {
        images: mut batch,
        mut maps,
    }) = inbox.recv()
    {
        for more in inbox.try_iter() {
            batch.extend(more.images);
            maps.extend(more.maps);
        }
        // False once nobody listens.
        let read = |keys: Vec<MapKey>| {
            let is_wanted = |k: &MapKey| wanted.lock().unwrap().maps.contains(k);
            (keys.into_iter().filter(is_wanted)).all(|key| {
                let map = read_map(&key).map(Arc::new);
                results.send(Done::Map(key, map)).is_ok()
            })
        };
        let mut seen = HashSet::new();
        batch.retain(|k| seen.insert(k.clone()));
        // Group by file, in order.
        while let Some(head) = batch.first().cloned() {
            let (same, rest): (Vec<Key>, Vec<Key>) = batch
                .into_iter()
                .partition(|k| k.path == head.path && k.mtime == head.mtime);
            batch = rest;
            let is_wanted = |k: &Key| wanted.lock().unwrap().images.contains(k);
            if !same.iter().any(is_wanted) {
                continue;
            }
            let start = Instant::now();
            let decoded = match &head.path {
                Some(path) => decode(path).map(Some),
                None => Ok(None),
            };
            if let Ok(Some(img)) = &decoded {
                info!(
                    "{}: {}x{}, decoded in {} ms",
                    head.name(),
                    img.width(),
                    img.height(),
                    start.elapsed().as_millis()
                );
            }
            // Wallpapers and their backdrops are made of one sharp
            // image per size, fit and color, made once.
            let keys = backdrops_first(same.into_iter().filter(is_wanted).collect());
            let mut sharp: Option<((u32, u32), Fit, u32, Image)> = None;
            for (n, key) in keys.iter().enumerate() {
                let start = Instant::now();
                let base = (key.size, key.fit, key.color);
                let last_of_base = !keys[n + 1..].iter().any(|k| base_of(k) == base);
                let result = match &decoded {
                    Ok(img) => {
                        if sharp.as_ref().is_none_or(|s| (s.0, s.1, s.2) != base) {
                            sharp = Some((
                                key.size,
                                key.fit,
                                key.color,
                                render_sharp(img.as_ref(), key),
                            ));
                        }
                        let made = &sharp.as_ref().expect("made").3;
                        Ok(match key.backdrop {
                            Some(b) => blurred(made, b),
                            // The last of its base can have it.
                            None if last_of_base => sharp.take().expect("made").3,
                            None => made.clone(),
                        })
                    }
                    Err(e) => Err(e.clone()),
                };
                let (result, thumb, glass, clean) = match result {
                    Ok(mut img) if key.backdrop.is_none() => {
                        let clean = (!key.dims.is_empty()).then(|| img.clone());
                        for d in &key.dims {
                            contrast::dim(&mut img, d);
                        }
                        let thumb = Arc::new(Thumb::new(&img));
                        let glass = key.glass.map(|r| Arc::new(glass(&img, r)));
                        (Ok(img), Some(thumb), glass, clean)
                    }
                    r => (r, None, None, None),
                };
                if result.is_ok() {
                    info!(
                        "{}: {}x{} ({}{}) made in {} ms",
                        key.name(),
                        key.size.0,
                        key.size.1,
                        key.fit.name(),
                        match (key.backdrop, key.glass) {
                            (Some(_), _) => ", backdrop",
                            (None, Some(_)) => ", glass",
                            (None, None) => "",
                        },
                        start.elapsed().as_millis()
                    );
                }
                let key = key.clone();
                let loaded = Loaded {
                    key,
                    result,
                    thumb,
                    glass,
                    clean,
                };
                if results.send(Done::Image(Box::new(loaded))).is_err() {
                    return;
                }
            }
            let (same, rest) = maps
                .into_iter()
                .partition(|k| Some(&k.path) == head.path.as_ref());
            maps = rest;
            if !read(same) {
                return;
            }
        }
        if !read(maps) {
            return;
        }
        release_memory();
    }
}

/// The depth map for `key` from the cache; None if it isn't there, or
/// can't be read.
fn read_map(key: &MapKey) -> Option<DepthMap> {
    let start = Instant::now();
    let file = wl_shell_depth::Key::of(&key.path).ok()?;
    let file = file.file(&wl_shell_depth::cache_dir()?);
    if !file.exists() {
        return None;
    }
    let map = wl_shell_depth::Map::read(&file)
        .inspect_err(|e| warn!("{e}"))
        .ok()?;
    let size = turned_size(&key.path)?;
    let placed = DepthMap::place(&map, size, key.fit, key.size)?;
    info!(
        "{}: depth map for {}x{} read in {} ms",
        key.path.display(),
        key.size.0,
        key.size.1,
        start.elapsed().as_millis()
    );
    Some(placed)
}

/// The size of the image at `path`, turned as its EXIF orientation says,
/// from its header only.
fn turned_size(path: &Path) -> Option<(u32, u32)> {
    use image::metadata::Orientation::*;
    let reader = ImageReader::open(path).ok()?.with_guessed_format().ok()?;
    let mut decoder = reader.into_decoder().ok()?;
    let (w, h) = decoder.dimensions();
    Some(match decoder.orientation() {
        Ok(Rotate90 | Rotate270 | Rotate90FlipH | Rotate270FlipH) => (h, w),
        _ => (w, h),
    })
}

/// What a key's sharp image is made for: (size, fit, color).
fn base_of(k: &Key) -> ((u32, u32), Fit, u32) {
    (k.size, k.fit, k.color)
}

/// `keys` (of one file) in an order to make them in: the backdrops of a
/// wallpaper before it, so it can be handed over once they are made of it.
fn backdrops_first(mut keys: Vec<Key>) -> Vec<Key> {
    let bases: Vec<_> = keys.iter().map(base_of).collect();
    keys.sort_by_key(|k| {
        let first = bases.iter().position(|b| *b == base_of(k));
        (first, k.backdrop.is_none())
    });
    keys
}

/// Give the memory of decoded and scaled images back to the system: the
/// allocator keeps it otherwise, and an idle daemon should be small.
fn release_memory() {
    #[cfg(target_env = "gnu")]
    // SAFETY: malloc_trim only releases free memory.
    unsafe {
        libc::malloc_trim(0);
    }
}

/// Decode the file at `path`, turned as its EXIF orientation says, as
/// premultiplied BGRA (in an `RgbaImage`, whose filters don't care about
/// the order of channels).
pub fn decode(path: &Path) -> Result<RgbaImage, String> {
    let err = |e: &dyn std::fmt::Display| format!("{}: {e}", path.display());
    let mut decoder = ImageReader::open(path)
        .map_err(|e| err(&e))?
        .with_guessed_format()
        .map_err(|e| err(&e))?
        .into_decoder()
        .map_err(|e| err(&e))?;
    let orientation = decoder.orientation().ok();
    let mut img = DynamicImage::from_decoder(decoder).map_err(|e| err(&e))?;
    if let Some(orientation) = orientation {
        img.apply_orientation(orientation);
    }
    let mut rgba = img.into_rgba8();
    if rgba.width() == 0 || rgba.height() == 0 {
        return Err(err(&"empty image"));
    }
    for px in rgba.as_chunks_mut::<4>().0 {
        let [r, g, b, a] = [px[0], px[1], px[2], px[3]];
        let pre = |c: u8| ((c as u32 * a as u32 + 127) / 255) as u8;
        px.copy_from_slice(&[pre(b), pre(g), pre(r), a]);
    }
    Ok(rgba)
}

/// Check that `path` is an image we can decode, from its header only.
pub fn probe(path: &Path) -> Result<(u32, u32), String> {
    let err = |e: &dyn std::fmt::Display| format!("{}: {e}", path.display());
    ImageReader::open(path)
        .map_err(|e| err(&e))?
        .with_guessed_format()
        .map_err(|e| err(&e))?
        .into_dimensions()
        .map_err(|e| err(&e))
}

/// The buffer for `key` from the decoded `img`: `key.color` with the image
/// over it where `key.fit` puts it, and its dims; for a backdrop, that
/// (without dims) blurred and tinted, at a fraction of the size.
#[cfg(test)]
pub fn render(img: &RgbaImage, key: &Key) -> Image {
    let mut sharp = render_sharp(Some(img), key);
    match key.backdrop {
        Some(b) => blurred(&sharp, b),
        None => {
            for d in &key.dims {
                contrast::dim(&mut sharp, d);
            }
            sharp
        }
    }
}

/// The backdrop of the wallpaper `sharp`.
fn blurred(sharp: &Image, b: Blur) -> Image {
    let pixels = blur::Pixels {
        width: sharp.width,
        height: sharp.height,
        data: &sharp.data,
    };
    blur::blurred(pixels, sharp.width, sharp.height, b.radius, b.tint)
}

/// The glass of the wallpaper `img` (dims and all): blurred by `radius`,
/// at most `GLASS_DOWNSCALE` times smaller.
pub fn glass(img: &Image, radius: u32) -> Image {
    let pixels = blur::Pixels {
        width: img.width,
        height: img.height,
        data: &img.data,
    };
    let (w, h) = (img.width, img.height);
    blur::blurred_at_most(pixels, w, h, radius, 0, GLASS_DOWNSCALE)
}

/// `key.color`, with `img` (if any) over it where `key.fit` puts it.
fn render_sharp(img: Option<&RgbaImage>, key: &Key) -> Image {
    let (bw, bh) = (key.size.0.max(1), key.size.1.max(1));
    let [r, g, b, _] = key.color.to_be_bytes();
    let mut data = Vec::with_capacity(bw as usize * bh as usize * 4);
    for _ in 0..bw as usize * bh as usize {
        data.extend_from_slice(&[b, g, r, 255]);
    }
    let mut out = Image {
        width: bw,
        height: bh,
        data,
    };
    let Some(img) = img else {
        return out;
    };
    match fit::place(key.fit, img.dimensions(), (bw, bh)) {
        Placement::Scaled { src, dst } => {
            let scaled = resample(img, src, dst.w, dst.h);
            over(&mut out, &scaled, dst.x as i64, dst.y as i64);
        }
        Placement::Tile => {
            let (iw, ih) = img.dimensions();
            for y in (0..bh).step_by(ih as usize) {
                for x in (0..bw).step_by(iw as usize) {
                    over(&mut out, img, x as i64, y as i64);
                }
            }
        }
    }
    out
}

/// The part `src` of `img` scaled to `w`x`h`: averaged down by whole
/// factors first, then Lanczos3 for the rest.
fn resample(img: &RgbaImage, src: Rect<f64>, w: u32, h: u32) -> RgbaImage {
    let (iw, ih) = img.dimensions();
    let x0 = (src.x.floor() as u32).min(iw - 1);
    let y0 = (src.y.floor() as u32).min(ih - 1);
    let x1 = ((src.x + src.w).ceil() as u32).clamp(x0 + 1, iw);
    let y1 = ((src.y + src.h).ceil() as u32).clamp(y0 + 1, ih);
    let (cw, ch) = (x1 - x0, y1 - y0);
    if (cw, ch) == (w, h) {
        return imageops::crop_imm(img, x0, y0, cw, ch).to_image();
    }
    let (fx, fy) = ((cw / w).max(1), (ch / h).max(1));
    let reduced = if fx > 1 || fy > 1 {
        average(img, (x0, y0, cw, ch), fx, fy)
    } else {
        imageops::crop_imm(img, x0, y0, cw, ch).to_image()
    };
    if reduced.dimensions() == (w, h) {
        return reduced;
    }
    imageops::resize(&reduced, w, h, FilterType::Lanczos3)
}

/// The rect `(x, y, w, h)` of `img`, each `fx`x`fy` block averaged into a
/// pixel (the blocks at the right and bottom edges may be smaller).
fn average(img: &RgbaImage, (x, y, w, h): (u32, u32, u32, u32), fx: u32, fy: u32) -> RgbaImage {
    let (ow, oh) = (w.div_ceil(fx), h.div_ceil(fy));
    let stride = img.width() as usize * 4;
    let src = img.as_raw();
    let mut out = Vec::with_capacity(ow as usize * oh as usize * 4);
    let mut sums = vec![0u32; ow as usize * 4];
    for j in 0..oh {
        sums.fill(0);
        let rows = (y + j * fy)..(y + ((j + 1) * fy).min(h));
        let n_rows = rows.len() as u32;
        for row in rows {
            let line = &src[row as usize * stride..][..stride];
            for i in 0..ow {
                let cols = (x + i * fx)..(x + ((i + 1) * fx).min(w));
                let sum = &mut sums[i as usize * 4..][..4];
                for col in cols {
                    let p = &line[col as usize * 4..][..4];
                    for c in 0..4 {
                        sum[c] += p[c] as u32;
                    }
                }
            }
        }
        for i in 0..ow {
            let n_cols = ((i + 1) * fx).min(w) - i * fx;
            let n = n_rows * n_cols;
            for c in 0..4 {
                out.push(((sums[i as usize * 4 + c] + n / 2) / n) as u8);
            }
        }
    }
    RgbaImage::from_raw(ow, oh, out).expect("sized")
}

/// Draw the premultiplied `src` over `dst` at `(x, y)`, clipped.
fn over(dst: &mut Image, src: &RgbaImage, x: i64, y: i64) {
    let (dw, dh) = (dst.width as i64, dst.height as i64);
    let (sw, sh) = (src.width() as i64, src.height() as i64);
    let (x0, x1) = (x.max(0), (x + sw).min(dw));
    let (y0, y1) = (y.max(0), (y + sh).min(dh));
    if x0 >= x1 || y0 >= y1 {
        return;
    }
    let len = (x1 - x0) as usize * 4;
    for row in y0..y1 {
        let s = ((row - y) * sw + (x0 - x)) as usize * 4;
        let d = (row * dw + x0) as usize * 4;
        let (s, d) = (&src.as_raw()[s..s + len], &mut dst.data[d..d + len]);
        for (sp, dp) in s.as_chunks::<4>().0.iter().zip(d.as_chunks_mut::<4>().0) {
            let a = sp[3] as u32;
            if a == 255 {
                dp.copy_from_slice(sp);
                continue;
            }
            for c in 0..4 {
                let v = sp[c] as u32 + (dp[c] as u32 * (255 - a) + 127) / 255;
                dp[c] = v.min(255) as u8;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(fit: Fit, size: (u32, u32), color: u32) -> Key {
        Key {
            path: Some("/x.png".into()),
            mtime: None,
            size,
            fit,
            color,
            backdrop: None,
            dims: Vec::new(),
            glass: None,
        }
    }

    /// An image of BGRA pixels from `f(x, y)`.
    fn image(w: u32, h: u32, f: impl Fn(u32, u32) -> [u8; 4]) -> RgbaImage {
        RgbaImage::from_fn(w, h, |x, y| image::Rgba(f(x, y)))
    }

    fn px(img: &Image, x: u32, y: u32) -> [u8; 4] {
        let i = ((y * img.width + x) * 4) as usize;
        img.data[i..i + 4].try_into().unwrap()
    }

    const RED: [u8; 4] = [0, 0, 255, 255];
    const BLUE: [u8; 4] = [255, 0, 0, 255];

    #[test]
    fn contain_has_color_around() {
        let img = image(20, 10, |_, _| RED);
        let out = render(&img, &key(Fit::Contain, (40, 40), 0x0000ffff));
        assert_eq!((out.width, out.height), (40, 40));
        assert_eq!(px(&out, 20, 0), BLUE);
        assert_eq!(px(&out, 20, 39), BLUE);
        assert_eq!(px(&out, 20, 20), RED);
        assert_eq!(px(&out, 0, 20), RED);
    }

    #[test]
    fn cover_crops_the_middle() {
        // Left third blue, the rest red; covering a square shows the middle.
        let img = image(300, 100, |x, _| if x < 100 { BLUE } else { RED });
        let out = render(&img, &key(Fit::Cover, (50, 50), 0x000000ff));
        assert_eq!((out.width, out.height), (50, 50));
        assert!(out.data.chunks(4).all(|p| p == RED));
    }

    #[test]
    fn uniform_stays_uniform_scaled_down_and_up() {
        let img = image(1000, 700, |_, _| [10, 20, 30, 255]);
        for size in [(37, 23), (333, 233), (1920, 1080), (3, 1)] {
            for fit in [Fit::Cover, Fit::Fill, Fit::Contain] {
                let out = render(&img, &key(fit, size, 0x1e140aff));
                let at = format!("{fit:?} {size:?}");
                assert_eq!((out.width, out.height), size, "{at}");
                assert!(out.data.chunks(4).all(|p| p == [10, 20, 30, 255]), "{at}");
            }
        }
    }

    #[test]
    fn transparent_images_go_over_the_color() {
        let img = image(4, 4, |_, _| [0, 0, 0, 0]);
        let out = render(&img, &key(Fit::Fill, (8, 8), 0x336699ff));
        assert!(out.data.chunks(4).all(|p| p == [0x99, 0x66, 0x33, 255]));
        // Half-transparent white (premultiplied) over black: gray.
        let img = image(4, 4, |_, _| [128, 128, 128, 128]);
        let out = render(&img, &key(Fit::Fill, (4, 4), 0x000000ff));
        assert!(out.data.chunks(4).all(|p| p == [128, 128, 128, 255]));
    }

    #[test]
    fn center_and_tile_are_one_to_one() {
        let img = image(3, 2, |x, y| [x as u8, y as u8, 0, 255]);
        let out = render(&img, &key(Fit::Tile, (7, 5), 0xffffffff));
        for y in 0..5 {
            for x in 0..7 {
                assert_eq!(px(&out, x, y), [(x % 3) as u8, (y % 2) as u8, 0, 255]);
            }
        }
        let out = render(&img, &key(Fit::Center, (7, 6), 0xffffffff));
        assert_eq!(px(&out, 0, 0), [255, 255, 255, 255]);
        assert_eq!(px(&out, 2, 2), [0, 0, 0, 255]);
        assert_eq!(px(&out, 4, 3), [2, 1, 0, 255]);
    }

    #[test]
    fn averaging_keeps_the_mean() {
        // A checkerboard averages to gray.
        let img = image(64, 64, |x, y| {
            if (x + y) % 2 == 0 {
                [255; 4]
            } else {
                [0, 0, 0, 255]
            }
        });
        let out = average(&img, (0, 0, 64, 64), 4, 4);
        assert_eq!(out.dimensions(), (16, 16));
        assert!(
            out.as_raw()
                .chunks(4)
                .all(|p| p[0].abs_diff(128) <= 1 && p[3] == 255)
        );
        // Partial blocks at the edges.
        let out = average(&img, (1, 1, 9, 9), 4, 4);
        assert_eq!(out.dimensions(), (3, 3));
    }

    #[test]
    fn only_images_have_depth() {
        let k = key(Fit::Cover, (10, 10), 0);
        let map = MapKey::of(&k).unwrap();
        assert_eq!((map.size, map.fit), ((10, 10), Fit::Cover));
        // Neither dims nor glass make another map.
        let glassy = Key {
            glass: Some(3),
            ..k.clone()
        };
        assert_eq!(MapKey::of(&glassy), Some(map));
        assert_eq!(MapKey::of(&key(Fit::Tile, (10, 10), 0)), None);
        assert_eq!(MapKey::of(&Key { path: None, ..k }), None);
    }

    #[test]
    fn backdrops_go_before_their_wallpaper() {
        let blur = Some(Blur { radius: 1, tint: 0 });
        let a = key(Fit::Cover, (10, 10), 0);
        let b = key(Fit::Cover, (20, 20), 0);
        let ab = Key {
            backdrop: blur,
            ..a.clone()
        };
        let bb = Key {
            backdrop: blur,
            ..b.clone()
        };
        let order = backdrops_first(vec![a.clone(), b.clone(), bb.clone(), ab.clone()]);
        assert_eq!(order, [ab, a, bb, b]);
    }

    #[test]
    fn backdrops_are_small_and_tinted() {
        let img = image(400, 200, |_, _| [200, 200, 200, 255]);
        let mut k = key(Fit::Cover, (1920, 1080), 0x000000ff);
        k.backdrop = Some(Blur {
            radius: 48,
            tint: 0x00000080,
        });
        let out = render(&img, &k);
        assert!(out.width < 1920 / 4 && out.height < 1080 / 4);
        assert!(
            out.data
                .chunks(4)
                .all(|p| p[0].abs_diff(100) <= 1 && p[3] == 255)
        );
    }

    #[test]
    fn dims_are_painted_into_wallpapers_and_colors() {
        let dim = Dim {
            x: 0,
            y: 0,
            w: 4,
            h: 4,
            amount: 500,
            feather: 0,
        };
        let img = image(8, 8, |_, _| [100, 100, 100, 255]);
        let mut k = key(Fit::Fill, (8, 8), 0x000000ff);
        k.dims = vec![dim];
        let out = render(&img, &k);
        assert_eq!(px(&out, 1, 1), [50, 50, 50, 255]);
        assert_eq!(px(&out, 6, 6), [100, 100, 100, 255]);
        // A color with dims, made without a file.
        k.path = None;
        let mut out = render_sharp(None, &k);
        assert_eq!(px(&out, 1, 1), [0, 0, 0, 255]);
        contrast::dim(&mut out, &dim);
        assert_eq!(px(&out, 6, 6), [0, 0, 0, 255]);
    }

    #[test]
    fn glass_is_blurred_and_smaller() {
        // Black and white halves: blurred, gray where they meet.
        let img = image(
            400,
            200,
            |x, _| if x < 200 { [0, 0, 0, 255] } else { [255; 4] },
        );
        let mut k = key(Fit::Fill, (400, 200), 0x000000ff);
        k.glass = Some(24);
        let out = glass(&render(&img, &k), 24);
        assert_eq!((out.width, out.height), (100, 50));
        assert!(out.data.chunks(4).all(|p| p[3] == 255));
        let px = |x: u32| out.data[((25 * out.width + x) * 4) as usize];
        assert_eq!((px(0), px(99)), (0, 255));
        assert!(px(49) > 20 && px(50) < 235, "{} {}", px(49), px(50));
    }

    #[test]
    fn decode_premultiplies_and_swaps() {
        let dir = std::env::temp_dir().join(format!("wl-wallpaper-decode-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("a.png");
        let rgba = RgbaImage::from_raw(2, 1, vec![255, 0, 0, 255, 255, 255, 255, 128]).unwrap();
        rgba.save(&path).unwrap();
        assert_eq!(probe(&path), Ok((2, 1)));
        let img = decode(&path).unwrap();
        assert_eq!(img.as_raw(), &[0, 0, 255, 255, 128, 128, 128, 128]);
        assert!(decode(&dir.join("missing.png")).is_err());
        std::fs::write(dir.join("bad.png"), "not an image").unwrap();
        assert!(decode(&dir.join("bad.png")).is_err());
        assert!(probe(&dir.join("bad.png")).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// `cargo test -p wl-wallpaper --release -- --ignored --nocapture
    /// timing` with WL_WALLPAPER_IMAGE set to a large file.
    #[test]
    #[ignore]
    fn timing() {
        let Some(path) = std::env::var_os("WL_WALLPAPER_IMAGE") else {
            return;
        };
        let start = Instant::now();
        let img = decode(Path::new(&path)).unwrap();
        eprintln!("decode {:?}: {:?}", img.dimensions(), start.elapsed());
        for size in [(3840, 2160), (2560, 1440), (5120, 2160)] {
            let start = Instant::now();
            render(&img, &key(Fit::Cover, size, 0x000000ff));
            eprintln!("cover {size:?}: {:?}", start.elapsed());
        }
    }

    /// `cargo test -p wl-wallpaper --release -- --ignored --nocapture
    /// depths` with WL_WALLPAPER_IMAGE set to an image that has a depth
    /// map: the depth of an 820x300 box at each anchor on 2560x1600.
    #[test]
    #[ignore]
    fn depths() {
        let Some(path) = std::env::var_os("WL_WALLPAPER_IMAGE") else {
            return;
        };
        let key = MapKey {
            path: path.into(),
            mtime: None,
            size: (2560, 1600),
            fit: Fit::Cover,
        };
        let map = read_map(&key).expect("no map: run wl-depth");
        for (row, y) in [("top", 48.0), ("middle", 650.0), ("bottom", 1252.0)] {
            for (col, x) in [("left", 48.0), ("middle", 870.0), ("right", 1692.0)] {
                let found = crate::depth::find(&map, (x, y, 820.0, 300.0));
                eprintln!("{row} {col}: {found:?}");
            }
        }
    }
}
