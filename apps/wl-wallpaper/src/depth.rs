//! Widgets behind what is near in the wallpaper: at which depth one goes,
//! and the cutout of the wallpaper drawn over it again. Pure, and tested.
//!
//! A wallpaper's depth map (made by `wl-depth`) is placed as the image is
//! on its buffer, at half its size (`DepthMap`). The depths under a
//! widget's box are split into a far and a near group with Otsu's method
//! (`find`), and the widget goes between them, unless one of the limits
//! says that wouldn't look right: then it is in front, as without a map.
//!
//! The mask is a smoothstep around the split, and a cutout is the
//! wallpaper's own pixels times that (`layer`), premultiplied. While one
//! wallpaper fades into another, it is their mixed pixels times their
//! mixed masks (`blend`): over what the output shows then, it changes
//! nothing but the widget. A cutout's box is grown to logical pixels that
//! are whole buffer pixels too (`cover`), so it is scaled exactly as the
//! wallpaper is, and has no seams.

use wl_shell_depth::Map;
use wl_shell_ui::IRect;

use crate::config::Fit;
use crate::desktop::Rect;
use crate::fit::{self, Placement};

/// The least variance between the groups, of all: less is an even slope.
const MIN_SEPARABILITY: f64 = 0.80;
/// The least distance between the groups' means: less is one surface.
const MIN_GAP: f64 = 0.10;
/// The most pixels near the threshold (`SOFT_BAND` of the gap to either
/// side): more is a soft edge.
const MAX_SOFT: f64 = 0.10;
const SOFT_BAND: f64 = 0.20;
/// The least of the box that is covered: less isn't worth it.
const MIN_COVERED: f64 = 0.05;
/// The most of what the widget paints that is hidden.
const MAX_HIDDEN: f64 = 0.50;
/// Half the mask's edge, of the gap, and at least.
const EDGE: f64 = 0.15;
const MIN_EDGE: f64 = 0.02;
/// Depths are counted in this many bins.
const BINS: usize = 1024;
/// A box grown to steps longer than this (logical pixels) is instead a
/// buffer of the output's size, mostly empty.
const MAX_STEP: u32 = 16;
/// A box that changed by at most this share of its size keeps its depth.
const SAME_BOX: f64 = 0.10;

/// A depth map as its image is on a wallpaper buffer, at half its size.
#[derive(Clone, Debug, PartialEq)]
pub struct DepthMap {
    width: u32,
    height: u32,
    /// The buffer's size.
    of: (u32, u32),
    /// 0 (far, and outside the image) to 65535 (near).
    depth: Vec<u16>,
}

impl DepthMap {
    /// `map`, of an image of size `image`, where `fit` puts that on a
    /// buffer of size `of`. None if it is tiled.
    pub fn place(map: &Map, image: (u32, u32), fit: Fit, of: (u32, u32)) -> Option<Self> {
        let of = (of.0.max(1), of.1.max(1));
        let Placement::Scaled { src, dst } = fit::place(fit, image, of) else {
            return None;
        };
        let (width, height) = (of.0.div_ceil(2), of.1.div_ceil(2));
        // Where the pixels of an axis are in the map; None: outside.
        let axis = |n: u32, of: u32, dst: (u32, u32), src: (f64, f64), image: u32, map: u32| {
            (0..n)
                .map(|i| {
                    let at = (i as f64 + 0.5) * of as f64 / n as f64 - dst.0 as f64;
                    let inside = at >= 0.0 && at <= dst.1 as f64;
                    let at = src.0 + at / dst.1 as f64 * src.1;
                    inside.then(|| lerp_at(at * map as f64 / image.max(1) as f64 - 0.5, map))
                })
                .collect::<Vec<_>>()
        };
        let (dx, sx) = ((dst.x, dst.w), (src.x, src.w));
        let (dy, sy) = ((dst.y, dst.h), (src.y, src.h));
        let xs = axis(width, of.0, dx, sx, image.0, map.width);
        let ys = axis(height, of.1, dy, sy, image.1, map.height);
        let mut depth = vec![0; width as usize * height as usize];
        for (row, y) in depth.chunks_exact_mut(width as usize).zip(&ys) {
            let Some((y0, y1, ty)) = *y else { continue };
            let line = |y: usize| &map.depth[y * map.width as usize..][..map.width as usize];
            let (a, b) = (line(y0), line(y1));
            for (d, x) in row.iter_mut().zip(&xs) {
                let Some((x0, x1, tx)) = *x else { continue };
                let mix = |l: &[u16]| l[x0] as f32 + (l[x1] as f32 - l[x0] as f32) * tx;
                let (top, bottom) = (mix(a), mix(b));
                *d = (top + (bottom - top) * ty).round() as u16;
            }
        }
        Some(Self {
            width,
            height,
            of,
            depth,
        })
    }

    /// The depths (0 to 1) of `out.len()` pixels of the buffer's row `y`,
    /// from `x` on.
    fn row(&self, x: u32, y: u32, out: &mut [f32]) {
        let place =
            |i: u32, of: u32, n: u32| lerp_at((i as f64 + 0.5) * n as f64 / of as f64 - 0.5, n);
        let (y0, y1, ty) = place(y, self.of.1, self.height);
        let line = |y: usize| &self.depth[y * self.width as usize..][..self.width as usize];
        let (a, b) = (line(y0), line(y1));
        for (d, i) in out.iter_mut().zip(x..) {
            let (x0, x1, tx) = place(i, self.of.0, self.width);
            let mix = |l: &[u16]| l[x0] as f32 + (l[x1] as f32 - l[x0] as f32) * tx;
            let (top, bottom) = (mix(a), mix(b));
            *d = (top + (bottom - top) * ty) / 65535.0;
        }
    }

    /// The depth (0 to 1) at a point of the buffer.
    fn at(&self, x: f64, y: f64) -> f64 {
        let clamp = |v: f64, n: u32| (v.max(0.0) as u32).min(n - 1);
        let mut out = [0.0];
        self.row(clamp(x, self.of.0), clamp(y, self.of.1), &mut out);
        out[0] as f64
    }
}

/// The two of `n` samples around `at`, and how far it is to the second.
fn lerp_at(at: f64, n: u32) -> (usize, usize, f32) {
    let last = n.max(1) as usize - 1;
    let at = at.clamp(0.0, last as f64);
    let i = at as usize;
    (i, (i + 1).min(last), (at - i as f64) as f32)
}

/// Where a widget is in depth: what is nearer than `threshold` covers it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Split {
    pub threshold: f64,
    /// Between the means of the far and the near group.
    pub gap: f64,
}

impl Split {
    /// How much a pixel at `depth` covers the widget, 0 to 1.
    pub fn mask(&self, depth: f64) -> f64 {
        let edge = (EDGE * self.gap).max(MIN_EDGE);
        let t = ((depth - self.threshold + edge) / (2.0 * edge)).clamp(0.0, 1.0);
        t * t * (3.0 - 2.0 * t)
    }
}

/// Why a widget is in front.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Front {
    /// Nothing of its box is on the wallpaper.
    Outside,
    /// The depths are one group, or an even slope.
    Even,
    /// The groups are too close: one surface.
    Close,
    /// Too much is near the threshold: a soft edge.
    Soft,
    /// Too little would cover it.
    Uncovered,
    /// Too much of what it paints would be hidden.
    Hidden,
}

impl std::fmt::Display for Front {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Front::Outside => "it is off the wallpaper",
            Front::Even => "nothing stands out under it",
            Front::Close => "what is near is too close to the rest",
            Front::Soft => "the edges under it are soft",
            Front::Uncovered => "too little would cover it",
            Front::Hidden => "too much of it would be hidden",
        })
    }
}

/// What a widget paints: premultiplied BGRA, where it is on the buffer.
pub struct Painted<'a> {
    pub pixels: &'a [u8],
    pub width: u32,
    pub height: u32,
    /// x, y, w and h, in the buffer's pixels.
    pub rect: (f64, f64, f64, f64),
}

/// The depth for a widget whose box is `rect` (in the buffer's pixels):
/// between what is far and what is near under it, if that looks right.
/// How much of the widget that hides is for `hidden` to say.
pub fn find(map: &DepthMap, (x, y, w, h): (f64, f64, f64, f64)) -> Result<Split, Front> {
    let to =
        |v: f64, of: u32, n: u32| (v * n as f64 / of as f64).round().clamp(0.0, n as f64) as usize;
    let (x0, x1) = (to(x, map.of.0, map.width), to(x + w, map.of.0, map.width));
    let (y0, y1) = (to(y, map.of.1, map.height), to(y + h, map.of.1, map.height));
    if x0 >= x1 || y0 >= y1 {
        return Err(Front::Outside);
    }
    let mut bins = vec![0u64; BINS];
    for row in map.depth.chunks_exact(map.width as usize).take(y1).skip(y0) {
        for d in &row[x0..x1] {
            bins[*d as usize * BINS / 65536] += 1;
        }
    }
    split(&bins)
}

/// Otsu's threshold of the depths counted in `bins`, within the limits.
fn split(bins: &[u64]) -> Result<Split, Front> {
    let depth = |i: usize| (i as f64 + 0.5) / bins.len() as f64;
    let n: f64 = bins.iter().sum::<u64>() as f64;
    let sum: f64 = (bins.iter().enumerate())
        .map(|(i, c)| depth(i) * *c as f64)
        .sum();
    let mean = sum / n;
    let variance = (bins.iter().enumerate())
        .map(|(i, c)| (depth(i) - mean).powi(2) * *c as f64)
        .sum::<f64>()
        / n;
    // The threshold after each bin: the best, and where it stops being
    // the best (between the groups, all are as good: the middle).
    let (mut far_n, mut far_sum) = (0.0, 0.0);
    let mut best: Option<(f64, usize, usize, f64)> = None;
    for (i, c) in bins.iter().enumerate() {
        far_n += *c as f64;
        far_sum += depth(i) * *c as f64;
        let near_n = n - far_n;
        if far_n == 0.0 || near_n <= 0.0 {
            continue;
        }
        let gap = (sum - far_sum) / near_n - far_sum / far_n;
        let between = far_n / n * (near_n / n) * gap * gap;
        match &mut best {
            Some((b, _, last, _)) if *c == 0 && *last + 1 == i && between >= *b * (1.0 - 1e-9) => {
                *last = i;
            }
            Some((b, ..)) if between <= *b => {}
            _ => best = Some((between, i, i, gap)),
        }
    }
    let Some((between, first, last, gap)) = best else {
        return Err(Front::Even);
    };
    if gap < MIN_GAP {
        return Err(Front::Close);
    }
    if between < MIN_SEPARABILITY * variance {
        return Err(Front::Even);
    }
    let threshold = ((first + last) as f64 / 2.0 + 1.0) / bins.len() as f64;
    let share = |within: &dyn Fn(f64) -> bool| {
        (bins.iter().enumerate())
            .filter(|(i, _)| within(depth(*i)))
            .map(|(_, c)| *c as f64)
            .sum::<f64>()
            / n
    };
    if share(&|d| (d - threshold).abs() <= SOFT_BAND * gap) > MAX_SOFT {
        return Err(Front::Soft);
    }
    if share(&|d| d > threshold) < MIN_COVERED {
        return Err(Front::Uncovered);
    }
    Ok(Split { threshold, gap })
}

/// Whether too much of the opaque pixels in `painted` would be hidden at
/// `split`.
pub fn hides_too_much(map: &DepthMap, split: Split, painted: &[Painted]) -> bool {
    hidden(map, split, painted) > MAX_HIDDEN
}

/// How much of the opaque pixels in `painted` is hidden, 0 to 1.
fn hidden(map: &DepthMap, split: Split, painted: &[Painted]) -> f64 {
    let (mut all, mut covered) = (0.0, 0.0);
    for p in painted {
        let (w, h) = (p.width as usize, p.height as usize);
        if w == 0 || h == 0 || p.pixels.len() < w * h * 4 {
            continue;
        }
        let (x, y, rw, rh) = p.rect;
        // Every other pixel is enough. Weighted by the size they show at.
        let weight = rw * rh / (w * h) as f64;
        for j in (0..h).step_by(2) {
            for i in (0..w).step_by(2) {
                if p.pixels[(j * w + i) * 4 + 3] < 128 {
                    continue;
                }
                let at = |v: usize, start: f64, len: f64, n: usize| {
                    start + (v as f64 + 0.5) * len / n as f64
                };
                let depth = map.at(at(i, x, rw, w), at(j, y, rh, h));
                all += weight;
                covered += weight * split.mask(depth);
            }
        }
    }
    if all > 0.0 { covered / all } else { 0.0 }
}

/// How much of a widget at `split` the point (`x`, `y`) of the buffer
/// leaves in sight, for the contrast under it.
pub fn in_sight(map: &DepthMap, split: Split, x: f64, y: f64) -> f64 {
    1.0 - split.mask(map.at(x, y))
}

/// Whether the box `b` is about `a`: a widget there keeps the depth it
/// has at `a`, so that it doesn't jump as its text changes.
pub fn same_box(a: Rect, b: Rect) -> bool {
    let near = |a: f64, b: f64, len: f64| (a - b).abs() <= SAME_BOX * len.max(1.0);
    near(a.x, b.x, a.w) && near(a.w, b.w, a.w) && near(a.y, b.y, a.h) && near(a.h, b.h, a.h)
}

/// A rect in buffer pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Px {
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
}

/// The buffer of a cutout, and where it goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cover {
    /// Logical pixels on the output.
    pub at: IRect,
    /// The buffer's size.
    pub size: (u32, u32),
    /// What of the wallpaper's buffer it has.
    pub px: Px,
    /// Where on its own buffer it has that; the rest is empty.
    pub offset: (u32, u32),
}

fn gcd(a: u32, b: u32) -> u32 {
    if b == 0 { a } else { gcd(b, a % b) }
}

/// The cutout for a box at `rect` on an output of size `logical` whose
/// wallpaper is a buffer of size `buffer`; None if it is off the output.
pub fn cover(rect: Rect, logical: (u32, u32), buffer: (u32, u32)) -> Option<Cover> {
    let (lw, lh) = (logical.0.max(1), logical.1.max(1));
    let (bw, bh) = (buffer.0.max(1), buffer.1.max(1));
    // From `start` to `end`, in steps of `step`.
    let span = |start: f64, len: f64, step: u32, max: u32| {
        let clamp = |v: f64| v.clamp(0.0, max as f64) as u32;
        let a = clamp((start / step as f64).floor() * step as f64);
        let b = clamp(((start + len) / step as f64).ceil() * step as f64);
        (a < b).then_some((a, b - a))
    };
    let (sx, sy) = (lw / gcd(lw, bw), lh / gcd(lh, bh));
    if sx > MAX_STEP || sy > MAX_STEP {
        let (fx, fy) = (bw as f64 / lw as f64, bh as f64 / lh as f64);
        let (x, w) = span(rect.x * fx, rect.w * fx, 1, bw)?;
        let (y, h) = span(rect.y * fy, rect.h * fy, 1, bh)?;
        return Some(Cover {
            at: IRect {
                x: 0,
                y: 0,
                w: lw as i32,
                h: lh as i32,
            },
            size: (bw, bh),
            px: Px { x, y, w, h },
            offset: (x, y),
        });
    }
    let (x, w) = span(rect.x, rect.w, sx, lw)?;
    let (y, h) = span(rect.y, rect.h, sy, lh)?;
    let to = |v: u32, l: u32, b: u32| (v as u64 * b as u64 / l as u64) as u32;
    let px = Px {
        x: to(x, lw, bw),
        y: to(y, lh, bh),
        w: to(w, lw, bw),
        h: to(h, lh, bh),
    };
    Some(Cover {
        at: IRect {
            x: x as i32,
            y: y as i32,
            w: w as i32,
            h: h as i32,
        },
        size: (px.w, px.h),
        px,
        offset: (0, 0),
    })
}

/// The part `px` of a wallpaper buffer (`pixels`, opaque BGRA, of the size
/// `map` is of) that covers a widget at `split`: premultiplied BGRA.
pub fn layer(pixels: &[u8], map: &DepthMap, split: Split, px: Px) -> Vec<u8> {
    let (bw, bh) = map.of;
    let mut out = vec![0; px.w as usize * px.h as usize * 4];
    if px.w == 0 || px.x + px.w > bw || px.y + px.h > bh {
        return out;
    }
    if pixels.len() < bw as usize * bh as usize * 4 {
        return out;
    }
    let mut depths = vec![0.0; px.w as usize];
    for (row, y) in out.chunks_exact_mut(px.w as usize * 4).zip(px.y..) {
        map.row(px.x, y, &mut depths);
        let start = (y as usize * bw as usize + px.x as usize) * 4;
        let src = &pixels[start..][..row.len()];
        let px = row.as_chunks_mut::<4>().0.iter_mut();
        for ((d, s), depth) in px.zip(src.as_chunks::<4>().0).zip(&depths) {
            let a = (split.mask(*depth as f64) * 255.0).round() as u32;
            let times = |c: u8| ((c as u32 * a + 127) / 255) as u8;
            *d = [times(s[0]), times(s[1]), times(s[2]), a as u8];
        }
    }
    out
}

/// The part `px` of a buffer of size `size` (BGRA).
pub fn crop(pixels: &[u8], size: (u32, u32), px: Px) -> Vec<u8> {
    let stride = size.0 as usize * 4;
    let (x, w) = (px.x as usize * 4, px.w as usize * 4);
    (px.y..px.y + px.h)
        .flat_map(|y| &pixels[y as usize * stride + x..][..w])
        .copied()
        .collect()
}

/// How much each pixel of the part `px` of the buffer covers a widget at
/// `split`.
pub fn mask(map: &DepthMap, split: Split, px: Px) -> Vec<u8> {
    let mut depths = vec![0.0; px.w as usize];
    let mut out = Vec::with_capacity(px.w as usize * px.h as usize);
    for y in px.y..px.y + px.h {
        map.row(px.x, y, &mut depths);
        out.extend((depths.iter()).map(|d| (split.mask(*d as f64) * 255.0).round() as u8));
    }
    out
}

/// The cutout while wallpapers fade into each other: `walls` (opaque
/// BGRA) mixed by their weights (which add up to 1), times `masks` added
/// up, each times its weight (at most 1 in all). Premultiplied BGRA.
pub fn blend(walls: &[(&[u8], f64)], masks: &[(&[u8], f64)], pixels: usize) -> Vec<u8> {
    let fixed = |w: f64| (w.clamp(0.0, 1.0) * 65536.0).round() as u32;
    let walls: Vec<(&[u8], u32)> = walls.iter().map(|(p, w)| (*p, fixed(*w))).collect();
    let masks: Vec<(&[u8], u32)> = masks.iter().map(|(m, w)| (*m, fixed(*w))).collect();
    let mix = |of: &[(&[u8], u32)], i: usize| {
        let sum: u32 = of.iter().map(|(v, w)| v[i] as u32 * w).sum();
        ((sum + 32768) >> 16).min(255)
    };
    let mut out = vec![0; pixels * 4];
    for (i, d) in out.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        let a = mix(&masks, i);
        if a == 0 {
            continue;
        }
        let c = |c: usize| ((mix(&walls, i * 4 + c) * a + 127) / 255) as u8;
        *d = [c(0), c(1), c(2), a as u8];
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A map of a `w`x`h` buffer with the depths `f(x, y)`, 0 to 1, of its
    /// own pixels (half as many).
    fn map(w: u32, h: u32, f: impl Fn(u32, u32) -> f64) -> DepthMap {
        let (width, height) = (w.div_ceil(2), h.div_ceil(2));
        let depth = (0..height)
            .flat_map(|y| (0..width).map(move |x| (x, y)))
            .map(|(x, y)| (f(x, y) * 65535.0).round() as u16)
            .collect();
        DepthMap {
            width,
            height,
            of: (w, h),
            depth,
        }
    }

    const ALL: (f64, f64, f64, f64) = (0.0, 0.0, 200.0, 200.0);

    #[test]
    fn two_levels_split_in_the_middle() {
        let m = map(200, 200, |_, y| if y < 60 { 0.2 } else { 0.6 });
        let s = find(&m, ALL).unwrap();
        assert!((s.threshold - 0.4).abs() < 0.01, "{s:?}");
        assert!((s.gap - 0.4).abs() < 0.01, "{s:?}");
        assert_eq!((s.mask(0.2), s.mask(0.6)), (0.0, 1.0));
        assert!((s.mask(s.threshold) - 0.5).abs() < 1e-9);
        // Only the box counts.
        let far = find(&m, (0.0, 0.0, 200.0, 100.0));
        assert_eq!(far, Err(Front::Even));
        assert_eq!(find(&m, (300.0, 0.0, 50.0, 50.0)), Err(Front::Outside));
    }

    #[test]
    fn each_limit_keeps_it_in_front() {
        // Flat, and a slope.
        assert_eq!(find(&map(200, 200, |_, _| 0.5), ALL), Err(Front::Even));
        let slope = map(200, 200, |x, _| x as f64 / 100.0);
        assert_eq!(find(&slope, ALL), Err(Front::Even));
        // Levels too close to each other.
        let close = map(200, 200, |x, _| if x < 50 { 0.30 } else { 0.38 });
        assert_eq!(find(&close, ALL), Err(Front::Close));
        // A ramp between the levels.
        let soft = |len: u32| {
            map(200, 200, move |x, _| {
                let t = (x as f64 - 30.0) / len as f64;
                0.2 + 0.4 * t.clamp(0.0, 1.0)
            })
        };
        assert_eq!(find(&soft(40), ALL), Err(Front::Soft));
        assert!(find(&soft(10), ALL).is_ok());
        // Hardly anything near.
        let corner = |n: u32| map(200, 200, move |x, _| if x < n { 0.8 } else { 0.2 });
        assert_eq!(find(&corner(4), ALL), Err(Front::Uncovered));
        assert!(find(&corner(6), ALL).is_ok());
    }

    #[test]
    fn what_it_paints_may_be_half_hidden() {
        let m = map(200, 200, |_, y| if y < 50 { 0.2 } else { 0.8 });
        let s = find(&m, ALL).unwrap();
        // Opaque rows from `from` to `to`, the rest of the box empty.
        let hidden = |from: usize, to: usize| {
            let mut pixels = vec![0; 200 * 200 * 4];
            pixels[from * 800..to * 800].fill(255);
            let p = Painted {
                pixels: &pixels,
                width: 200,
                height: 200,
                rect: ALL,
            };
            (super::hidden(&m, s, &[p]) * 100.0).round() as i32
        };
        assert_eq!(hidden(0, 90), 0);
        assert_eq!(hidden(110, 200), 100);
        // Three rows in four in sight.
        assert!((hidden(40, 120) - 25).abs() <= 1);
        assert_eq!(super::hidden(&m, s, &[]), 0.0);
        let opaque = [255; 4];
        let at = |y: f64| {
            let p = Painted {
                pixels: &opaque,
                width: 1,
                height: 1,
                rect: (0.0, y, 10.0, 10.0),
            };
            hides_too_much(&m, s, &[p])
        };
        assert!(!at(20.0) && at(150.0));
    }

    #[test]
    fn a_changed_digit_keeps_the_depth() {
        let a = Rect::new(500.0, 40.0, 300.0, 100.0);
        assert!(same_box(a, a));
        assert!(same_box(a, Rect::new(512.0, 40.0, 288.0, 100.0)));
        assert!(!same_box(a, Rect::new(500.0, 40.0, 340.0, 100.0)));
        assert!(!same_box(a, Rect::new(500.0, 60.0, 300.0, 100.0)));
    }

    #[test]
    fn boxes_grow_to_whole_pixels() {
        let rect = Rect::new(101.0, 51.0, 301.0, 99.0);
        // Scale 1: as it is.
        let c = cover(rect, (1920, 1080), (1920, 1080)).unwrap();
        assert_eq!((c.at.x, c.at.y, c.at.w, c.at.h), (101, 51, 301, 99));
        assert_eq!((c.size, c.offset), ((301, 99), (0, 0)));
        // 1.25: every 4th; 1.5: every 2nd.
        for (logical, step, f) in [((3072, 1728), 4, 1.25), ((2560, 1440), 2, 1.5)] {
            let c = cover(rect, logical, (3840, 2160)).unwrap();
            for v in [c.at.x, c.at.y, c.at.w, c.at.h] {
                assert_eq!(v % step, 0, "{c:?}");
            }
            let r = c.at;
            assert!(r.x <= 101 && r.x + r.w >= 402 && r.y <= 51 && r.y + r.h >= 150);
            let px = [c.px.x, c.px.y, c.px.w, c.px.h].map(f64::from);
            assert_eq!(px, [r.x, r.y, r.w, r.h].map(|v| v as f64 * f));
            assert_eq!(c.size, (c.px.w, c.px.h));
        }
        // No small steps: a buffer of the output's size.
        let c = cover(rect, (1734, 1084), (2880, 1800)).unwrap();
        assert_eq!((c.at.w, c.at.h, c.size), (1734, 1084, (2880, 1800)));
        assert_eq!(c.offset, (c.px.x, c.px.y));
        assert!(c.px.x as f64 <= 101.0 * 2880.0 / 1734.0);
        // Clipped to the output, or off it.
        let c = cover(Rect::new(-10.0, 0.0, 50.0, 50.0), (100, 100), (200, 200)).unwrap();
        assert_eq!((c.at.x, c.at.w, c.px.w), (0, 40, 80));
        assert_eq!(
            cover(Rect::new(200.0, 0.0, 9.0, 9.0), (100, 100), (200, 200)),
            None
        );
    }

    #[test]
    fn maps_go_where_the_image_does() {
        // Near on the right half.
        let raw = Map {
            width: 40,
            height: 20,
            depth: (0..800)
                .map(|i| if i % 40 < 20 { 0 } else { 65535 })
                .collect(),
        };
        let place = |fit, of| DepthMap::place(&raw, (400, 200), fit, of);
        let m = place(Fit::Fill, (100, 100)).unwrap();
        assert_eq!((m.width, m.height), (50, 50));
        assert_eq!((m.at(10.0, 50.0), m.at(90.0, 50.0)), (0.0, 1.0));
        // Far around it.
        let m = place(Fit::Contain, (100, 100)).unwrap();
        assert_eq!((m.at(90.0, 10.0), m.at(90.0, 50.0)), (0.0, 1.0));
        // At the image's size, not the map's: only its middle shows.
        let m = place(Fit::Center, (100, 100)).unwrap();
        assert_eq!((m.at(40.0, 50.0), m.at(60.0, 50.0)), (0.0, 1.0));
        assert_eq!(place(Fit::Tile, (100, 100)), None);
        // An odd size.
        let m = place(Fit::Cover, (101, 33)).unwrap();
        assert_eq!(m.at(100.0, 32.0), 1.0);
    }

    /// `src` (premultiplied) over `dst`.
    fn over(dst: [f64; 4], src: [f64; 4]) -> [f64; 4] {
        [0, 1, 2, 3].map(|c| src[c] + dst[c] * (1.0 - src[3] / 255.0))
    }

    /// Over the crossfading wallpapers, the cutout changes nothing where
    /// the widget is empty, covers it as much as the two finished scenes
    /// mixed do, and is each one's own cutout at the ends.
    #[test]
    fn blending_follows_the_crossfade() {
        let split = Split {
            threshold: 0.5,
            gap: 0.4,
        };
        let px = Px {
            x: 0,
            y: 0,
            w: 40,
            h: 2,
        };
        // Near from the 10th, and from the 30th pixel on.
        let near = |from: u32| map(40, 2, move |x, _| if x * 2 < from { 0.1 } else { 0.9 });
        let (w1, w2) = ([10.0, 200.0, 60.0, 255.0], [240.0, 20.0, 90.0, 255.0]);
        let fill = |c: [f64; 4]| c.map(|v| v as u8).repeat(80);
        let (p1, p2) = (fill(w1), fill(w2));
        let (m1, m2) = (mask(&near(10), split, px), mask(&near(30), split, px));
        let at = |f: f64| blend(&[(&p1, 1.0 - f), (&p2, f)], &[(&m1, 1.0 - f), (&m2, f)], 80);
        for f in [0.0, 0.25, 0.5, 1.0] {
            let cut = at(f);
            let mixed = [0, 1, 2, 3].map(|c| w1[c] * (1.0 - f) + w2[c] * f);
            for x in 0..40usize {
                let c = [0, 1, 2, 3].map(|c| cut[x * 4 + c] as f64);
                // Nothing of the widget there: just the wallpapers.
                let empty = over(mixed, c);
                for c in 0..4 {
                    assert!((empty[c] - mixed[c]).abs() <= 1.5, "{f} {x}: {empty:?}");
                }
                let covered = m1[x] as f64 * (1.0 - f) + m2[x] as f64 * f;
                assert!((c[3] - covered).abs() <= 1.0, "{f} {x}");
            }
        }
        assert_eq!(at(0.0), layer(&p1, &near(10), split, px));
        assert_eq!(at(1.0), layer(&p2, &near(30), split, px));
        // Covered by both all along: the widget never shines through.
        assert_eq!(at(0.5)[38 * 4 + 3], 255);
        assert!(at(0.3).chunks(4).all(|p| p[..3].iter().all(|c| *c <= p[3])));
        // The part of a buffer.
        let part = Px {
            x: 1,
            w: 1,
            h: 2,
            ..px
        };
        let ramp: Vec<u8> = (0..24).collect();
        assert_eq!(crop(&ramp, (3, 2), part), [4, 5, 6, 7, 16, 17, 18, 19]);
    }

    #[test]
    fn layers_are_the_wallpaper_times_the_mask() {
        let m = map(20, 20, |x, _| if x < 5 { 0.1 } else { 0.9 });
        let split = Split {
            threshold: 0.5,
            gap: 0.8,
        };
        let pixels: Vec<u8> = (0..400).flat_map(|i| [i as u8, 7, 9, 255]).collect();
        let px = Px {
            x: 2,
            y: 3,
            w: 16,
            h: 4,
        };
        let l = layer(&pixels, &m, split, px);
        assert_eq!(l.len(), 16 * 4 * 4);
        assert_eq!(l[..4], [0; 4]);
        // Its last pixel in the first row: (17, 3).
        assert_eq!(l[15 * 4..16 * 4], [77, 7, 9, 255]);
        assert_eq!(in_sight(&m, split, 1.0, 1.0), 1.0);
        assert_eq!(in_sight(&m, split, 19.0, 1.0), 0.0);
    }
}
