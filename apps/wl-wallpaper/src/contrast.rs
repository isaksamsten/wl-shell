//! How light the wallpaper is under a desktop widget, the scheme its
//! theme follows from that, and the dim painted behind it. Pure, and
//! tested.
//!
//! A box is measured over a 32×32 grid of samples, averaged in linear
//! light (Rec. 709). Its `luminance` is the lightness of that average
//! (CIE L*, 0 to 1), so 0.5 is a perceptual middle gray, about where
//! black and white text read equally well; its color is the average,
//! back in sRGB. Images are measured from a small copy kept with their
//! buffer (`Thumb`), so measuring costs microseconds and no decoding.
//!
//! The scheme is dark under 0.5, with a hysteresis of 0.05 so a
//! wallpaper near the middle doesn't flip between two that differ
//! slightly.
//!
//! A dim darkens the wallpaper behind a box (lightens it, where the
//! wallpaper there is light), fully inside the box and feathered outside
//! it.

use wl_shell_config::Scheme;
use wl_shell_render::Image;

/// Dark below, light above.
pub const MIDDLE: f64 = 0.5;
/// How far past the middle the luminance must go to flip the scheme.
pub const HYSTERESIS: f64 = 0.05;
/// Samples per side of a box.
const GRID: u32 = 32;
/// The longest side of a thumbnail.
const THUMB: u32 = 512;

/// The wallpaper under a widget.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Backdrop {
    /// Lightness, 0 to 1.
    pub luminance: f64,
    /// The average color, 0xRRGGBB.
    pub color: u32,
}

fn to_linear(c: u8) -> f64 {
    let c = c as f64 / 255.0;
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

fn to_srgb(l: f64) -> u8 {
    let l = l.clamp(0.0, 1.0);
    let c = if l <= 0.0031308 {
        l * 12.92
    } else {
        1.055 * l.powf(1.0 / 2.4) - 0.055
    };
    (c * 255.0).round() as u8
}

/// CIE L* of the relative luminance `y`, 0 to 1.
pub fn lightness(y: f64) -> f64 {
    let y = y.clamp(0.0, 1.0);
    let l = if y > 216.0 / 24389.0 {
        116.0 * y.cbrt() - 16.0
    } else {
        y * 24389.0 / 27.0
    };
    l / 100.0
}

/// Averages linear [r, g, b] into a backdrop.
fn backdrop_of(sum: [f64; 3], n: f64) -> Backdrop {
    let [r, g, b] = sum.map(|c| c / n.max(1.0));
    let y = 0.2126 * r + 0.7152 * g + 0.0722 * b;
    Backdrop {
        luminance: lightness(y),
        color: u32::from_be_bytes([0, to_srgb(r), to_srgb(g), to_srgb(b)]),
    }
}

/// The backdrop of a plain color, 0xRRGGBBAA.
pub fn of_color(rgba: u32) -> Backdrop {
    let [r, g, b, _] = rgba.to_be_bytes();
    backdrop_of([to_linear(r), to_linear(g), to_linear(b)], 1.0)
}

/// Measure the rect `(x, y, w, h)` (clipped) of a `size` big picture of
/// opaque BGRA pixels `px(x, y)`, each sample counting as much as
/// `weight(x, y)` says (all alike, if none does); None if nothing of it
/// is on it.
fn measure_with(
    size: (u32, u32),
    (x, y, w, h): (f64, f64, f64, f64),
    px: impl Fn(u32, u32) -> [u8; 4],
    weight: impl Fn(f64, f64) -> f64,
) -> Option<Backdrop> {
    let (sw, sh) = (size.0 as f64, size.1 as f64);
    let (x0, y0) = (x.max(0.0), y.max(0.0));
    let (x1, y1) = ((x + w).min(sw), (y + h).min(sh));
    if x1 <= x0 || y1 <= y0 {
        return None;
    }
    let (mut sum, mut plain) = ([0.0; 3], [0.0; 3]);
    let mut total = 0.0;
    for j in 0..GRID {
        let sy = y0 + (j as f64 + 0.5) * (y1 - y0) / GRID as f64;
        for i in 0..GRID {
            let sx = x0 + (i as f64 + 0.5) * (x1 - x0) / GRID as f64;
            let [b, g, r, _] = px((sx as u32).min(size.0 - 1), (sy as u32).min(size.1 - 1));
            let w = weight(sx, sy);
            total += w;
            for (c, v) in [r, g, b].map(to_linear).into_iter().enumerate() {
                sum[c] += v * w;
                plain[c] += v;
            }
        }
    }
    let n = (GRID * GRID) as f64;
    Some(match total >= n / 100.0 {
        true => backdrop_of(sum.map(|c| c / total), 1.0),
        false => backdrop_of(plain, n),
    })
}

fn pixel(img: &Image, x: u32, y: u32) -> [u8; 4] {
    let i = (y as usize * img.width as usize + x as usize) * 4;
    img.data[i..i + 4].try_into().expect("4 bytes")
}

/// Measure the rect `(x, y, w, h)` of `img`, in its pixels.
pub fn measure(img: &Image, rect: (f64, f64, f64, f64)) -> Option<Backdrop> {
    measure_with(
        (img.width, img.height),
        rect,
        |x, y| pixel(img, x, y),
        |_, _| 1.0,
    )
}

/// A small copy of a wallpaper buffer, to measure.
#[derive(Clone, Debug, PartialEq)]
pub struct Thumb {
    pub image: Image,
    /// The size of the buffer it is a copy of.
    pub of: (u32, u32),
}

impl Thumb {
    /// `img`, averaged down to at most `THUMB` pixels a side.
    pub fn new(img: &Image) -> Self {
        let (w, h) = (img.width.max(1), img.height.max(1));
        let f = w.max(h).div_ceil(THUMB).max(1);
        let (tw, th) = (w.div_ceil(f), h.div_ceil(f));
        let mut data = Vec::with_capacity(tw as usize * th as usize * 4);
        for ty in 0..th {
            for tx in 0..tw {
                let mut sum = [0u32; 4];
                let mut n = 0;
                for y in ty * f..((ty + 1) * f).min(img.height) {
                    for x in tx * f..((tx + 1) * f).min(img.width) {
                        let p = pixel(img, x, y);
                        for c in 0..4 {
                            sum[c] += p[c] as u32;
                        }
                        n += 1;
                    }
                }
                let n = n.max(1);
                data.extend(sum.map(|s| ((s + n / 2) / n) as u8));
            }
        }
        Thumb {
            image: Image {
                width: tw,
                height: th,
                data,
            },
            of: (img.width, img.height),
        }
    }

    /// Measure the rect `(x, y, w, h)` of the buffer it is a copy of, in
    /// that buffer's pixels.
    #[cfg(test)]
    pub fn measure(&self, rect: (f64, f64, f64, f64)) -> Option<Backdrop> {
        self.measure_in_sight(rect, |_, _| 1.0)
    }

    /// `measure`, only of what isn't covered: a point of the buffer counts
    /// as much as `in_sight(x, y)` says, 0 to 1.
    pub fn measure_in_sight(
        &self,
        (x, y, w, h): (f64, f64, f64, f64),
        in_sight: impl Fn(f64, f64) -> f64,
    ) -> Option<Backdrop> {
        let fx = self.image.width as f64 / self.of.0.max(1) as f64;
        let fy = self.image.height as f64 / self.of.1.max(1) as f64;
        measure_with(
            (self.image.width, self.image.height),
            (x * fx, y * fy, w * fx, h * fy),
            |x, y| pixel(&self.image, x, y),
            |x, y| in_sight(x / fx, y / fy),
        )
    }
}

/// The scheme for a widget over `luminance`, which was `last` before.
pub fn scheme(luminance: f64, last: Option<Scheme>) -> Scheme {
    match last {
        Some(Scheme::Dark) if luminance < MIDDLE + HYSTERESIS => Scheme::Dark,
        Some(Scheme::Light) if luminance >= MIDDLE - HYSTERESIS => Scheme::Light,
        _ if luminance < MIDDLE => Scheme::Dark,
        _ => Scheme::Light,
    }
}

/// A box's dim, in buffer pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Dim {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
    /// How much, in thousandths.
    pub amount: u16,
    /// How far outside the box it fades out.
    pub feather: u32,
}

/// Darken `img` behind `d`, or lighten it where it is light there.
/// Whether it lightened.
pub fn dim(img: &mut Image, d: &Dim) -> bool {
    let rect = (d.x as f64, d.y as f64, d.w as f64, d.h as f64);
    let lighten = measure(img, rect).is_some_and(|b| b.luminance >= MIDDLE);
    let amount = d.amount.min(1000) as f64 / 1000.0;
    if amount <= 0.0 {
        return lighten;
    }
    let f = d.feather as i64;
    let (iw, ih) = (img.width as i64, img.height as i64);
    let (bx0, by0) = (d.x as i64, d.y as i64);
    let (bx1, by1) = (bx0 + d.w.max(0) as i64, by0 + d.h.max(0) as i64);
    let (x0, x1) = ((bx0 - f).max(0), (bx1 + f).min(iw));
    let (y0, y1) = ((by0 - f).max(0), (by1 + f).min(ih));
    for y in y0..y1 {
        let dy = (by0 - y).max(y + 1 - by1).max(0) as f64;
        for x in x0..x1 {
            let dx = (bx0 - x).max(x + 1 - bx1).max(0) as f64;
            let dist = (dx * dx + dy * dy).sqrt();
            let t = match f {
                0 if dist > 0.0 => 0.0,
                0 => 1.0,
                f => (1.0 - dist / f as f64).clamp(0.0, 1.0),
            };
            let w = amount * t * t * (3.0 - 2.0 * t);
            if w <= 0.0 {
                continue;
            }
            let i = ((y * iw + x) * 4) as usize;
            for c in &mut img.data[i..i + 3] {
                let v = *c as f64;
                *c = match lighten {
                    true => v + (255.0 - v) * w,
                    false => v * (1.0 - w),
                }
                .round() as u8;
            }
        }
    }
    lighten
}

#[cfg(test)]
mod tests {
    use super::*;

    fn image(w: u32, h: u32, f: impl Fn(u32, u32) -> [u8; 4]) -> Image {
        let mut data = Vec::new();
        for y in 0..h {
            for x in 0..w {
                data.extend(f(x, y));
            }
        }
        Image {
            width: w,
            height: h,
            data,
        }
    }

    fn gray(v: u8) -> [u8; 4] {
        [v, v, v, 255]
    }

    #[test]
    fn luminance_of_known_images() {
        let black = image(64, 64, |_, _| gray(0));
        let white = image(64, 64, |_, _| gray(255));
        let all = (0.0, 0.0, 64.0, 64.0);
        assert_eq!(measure(&black, all).unwrap().luminance, 0.0);
        assert!((measure(&white, all).unwrap().luminance - 1.0).abs() < 1e-9);
        assert_eq!(measure(&white, all).unwrap().color, 0xffffff);
        // Half black, half white: averaged in linear light, so lighter
        // than sRGB's middle gray.
        let half = image(64, 64, |x, _| gray(if x < 32 { 0 } else { 255 }));
        let b = measure(&half, all).unwrap();
        assert!((b.luminance - lightness(0.5)).abs() < 1e-9);
        assert!(b.luminance > 0.7);
        // Only the box counts.
        let left = measure(&half, (0.0, 0.0, 32.0, 64.0)).unwrap();
        assert_eq!(left.luminance, 0.0);
        assert!(measure(&half, (100.0, 0.0, 10.0, 10.0)).is_none());
        // Mid gray (sRGB 119) is about the middle.
        assert!((of_color(0x777777ff).luminance - 0.5).abs() < 0.01);
        // Green is lighter than blue.
        assert!(of_color(0x00ff00ff).luminance > of_color(0x0000ffff).luminance);
        assert_eq!(of_color(0x102030ff).color, 0x102030);
    }

    #[test]
    fn thumbnails_measure_like_the_buffer() {
        let img = image(1500, 900, |x, y| gray(((x / 7 + y / 3) % 256) as u8));
        let t = Thumb::new(&img);
        assert!(t.image.width <= THUMB && t.image.height <= THUMB);
        let rect = (300.0, 120.0, 600.0, 400.0);
        let (a, b) = (measure(&img, rect).unwrap(), t.measure(rect).unwrap());
        assert!((a.luminance - b.luminance).abs() < 0.03, "{a:?} {b:?}");
    }

    #[test]
    fn only_what_is_in_sight_counts() {
        // Black above, white below, where the widget is covered.
        let img = image(1024, 1024, |_, y| gray(if y < 512 { 0 } else { 255 }));
        let t = Thumb::new(&img);
        let all = (0.0, 0.0, 1024.0, 1024.0);
        assert!(t.measure(all).unwrap().luminance > 0.7);
        let above = |_, y| if y < 512.0 { 1.0 } else { 0.0 };
        let b = t.measure_in_sight(all, above).unwrap();
        assert_eq!((b.luminance, b.color), (0.0, 0));
        // All covered: all of it.
        assert_eq!(t.measure_in_sight(all, |_, _| 0.0), t.measure(all));
    }

    #[test]
    fn hysteresis() {
        use Scheme::*;
        assert_eq!(scheme(0.3, None), Dark);
        assert_eq!(scheme(0.5, None), Light);
        assert_eq!(scheme(0.53, Some(Dark)), Dark);
        assert_eq!(scheme(0.56, Some(Dark)), Light);
        assert_eq!(scheme(0.47, Some(Light)), Light);
        assert_eq!(scheme(0.44, Some(Light)), Dark);
    }

    #[test]
    fn dim_darkens_dark_and_lightens_light() {
        let d = Dim {
            x: 20,
            y: 20,
            w: 20,
            h: 20,
            amount: 500,
            feather: 10,
        };
        let mut img = image(80, 80, |_, _| gray(100));
        let before = measure(&img, (20.0, 20.0, 20.0, 20.0)).unwrap().luminance;
        assert!(!dim(&mut img, &d));
        assert_eq!(pixel(&img, 30, 30), gray(50));
        // Feathered: less just outside, nothing far away.
        let edge = pixel(&img, 44, 30)[0];
        assert!(edge > 50 && edge < 100, "{edge}");
        assert_eq!(pixel(&img, 70, 70), gray(100));
        assert_eq!(pixel(&img, 5, 5), gray(100));
        let after = measure(&img, (20.0, 20.0, 20.0, 20.0)).unwrap().luminance;
        assert!(after < before);
        let mut img = image(80, 80, |_, _| gray(220));
        assert!(dim(&mut img, &d));
        assert_eq!(pixel(&img, 30, 30), gray(238));
        // Off the image: clipped.
        let far = Dim { x: -50, y: 70, ..d };
        dim(&mut img, &far);
    }
}
