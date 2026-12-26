//! From the model's output to a map: scale its values, then sharpen its
//! edges against the photo with a guided filter on the colors (He et al.,
//! "Guided Image Filtering").

use std::ops::Range;

use image::{ImageBuffer, Luma, RgbImage, imageops, imageops::FilterType};
use wl_shell_depth::Map;

/// The guided filter's radius, in pixels of the map.
const RADIUS: usize = 8;
/// How much the colors must differ to be an edge.
const EPSILON: f64 = 1e-4;
/// Rows done at a time, to use little memory.
const BAND: usize = 128;

/// The model's output, larger is nearer.
pub type Raw = ImageBuffer<Luma<f32>, Vec<f32>>;

/// The map for the photo `guide`, at its size.
pub fn refine(mut raw: Raw, guide: &RgbImage) -> Map {
    normalize(&mut raw);
    let (width, height) = guide.dimensions();
    let coarse = imageops::resize(&raw, width, height, FilterType::CatmullRom);
    let depth = guided(guide, coarse.as_raw())
        .into_iter()
        .map(|d| (d.clamp(0.0, 1.0) * 65535.0).round() as u16)
        .collect();
    Map {
        width,
        height,
        depth,
    }
}

/// Scale the values so that the 1st and 99th percentiles are 0 and 1, and
/// clip the rest: one near object doesn't flatten everything else.
fn normalize(raw: &mut Raw) {
    let mut sorted = raw.as_raw().clone();
    sorted.sort_unstable_by(f32::total_cmp);
    let (low, high) = (percentile(&sorted, 0.01), percentile(&sorted, 0.99));
    let range = (high - low).max(1e-6);
    for v in raw.iter_mut() {
        *v = ((*v - low) / range).clamp(0.0, 1.0);
    }
}

fn percentile(sorted: &[f32], p: f32) -> f32 {
    let at = (sorted.len() - 1) as f32 * p;
    let (i, part) = (at as usize, at.fract());
    let next = sorted[(i + 1).min(sorted.len() - 1)];
    sorted[i] + (next - sorted[i]) * part
}

/// Some rows of an image, one value per pixel.
struct Plane {
    rows: Range<usize>,
    data: Vec<f32>,
}

impl Plane {
    fn new(width: usize, rows: Range<usize>, value: impl FnMut(usize) -> f32) -> Self {
        let data = (rows.start * width..rows.end * width).map(value).collect();
        Self { rows, data }
    }

    /// The mean around each pixel of `rows`. Beyond this plane's rows and
    /// the sides, the outermost pixels repeat.
    fn mean(&self, width: usize, rows: Range<usize>) -> Plane {
        let r = RADIUS as isize;
        let line = |y: isize| {
            let y = y.clamp(self.rows.start as isize, self.rows.end as isize - 1);
            &self.data[(y as usize - self.rows.start) * width..][..width]
        };
        let n = ((2 * RADIUS + 1) * (2 * RADIUS + 1)) as f64;
        // Each column's sum over the rows around.
        let mut columns = vec![0f64; width];
        let first = rows.start as isize;
        for y in first - r..=first + r {
            for (c, v) in columns.iter_mut().zip(line(y)) {
                *c += *v as f64;
            }
        }
        let mut data = Vec::with_capacity(rows.len() * width);
        for y in rows.clone() {
            let y = y as isize;
            if y > first {
                let (new, old) = (line(y + r), line(y - r - 1));
                for ((c, new), old) in columns.iter_mut().zip(new).zip(old) {
                    *c += *new as f64 - *old as f64;
                }
            }
            let column = |x: isize| columns[x.clamp(0, width as isize - 1) as usize];
            let mut sum: f64 = (-r..=r).map(column).sum();
            for x in 0..width as isize {
                data.push((sum / n) as f32);
                sum += column(x + r + 1) - column(x - r);
            }
        }
        Plane { rows, data }
    }
}

/// The pairs of channels with a covariance of their own.
const PAIRS: [(usize, usize); 6] = [(0, 0), (0, 1), (0, 2), (1, 1), (1, 2), (2, 2)];

/// `coarse` (of `guide`'s size), with its edges where the guide's are.
fn guided(guide: &RgbImage, coarse: &[f32]) -> Vec<f32> {
    let (width, height) = (guide.width() as usize, guide.height() as usize);
    let color = |i: usize, c: usize| guide.as_raw()[i * 3 + c] as f32 / 255.0;
    let grown = |r: &Range<usize>| r.start.saturating_sub(RADIUS)..(r.end + RADIUS).min(height);
    let mut out = Vec::with_capacity(width * height);
    for start in (0..height).step_by(BAND) {
        let rows = start..(start + BAND).min(height);
        // The fits are needed around the band, the pixels around those.
        let fits = grown(&rows);
        let pixels = grown(&fits);
        let mean = |value: &dyn Fn(usize) -> f32| {
            Plane::new(width, pixels.clone(), value)
                .mean(width, fits.clone())
                .data
        };
        let mean_i = [0, 1, 2].map(|c| mean(&|i| color(i, c)));
        let mean_p = mean(&|i| coarse[i]);
        let mean_ip = [0, 1, 2].map(|c| mean(&|i| color(i, c) * coarse[i]));
        let mean_ii = PAIRS.map(|(a, b)| mean(&|i| color(i, a) * color(i, b)));

        // Around each pixel, the depth as a linear function of the color.
        let mut fit = [(); 4].map(|()| Vec::with_capacity(mean_p.len()));
        for i in 0..mean_p.len() {
            let m = [0, 1, 2].map(|c| mean_i[c][i] as f64);
            let p = mean_p[i] as f64;
            let cov = [0, 1, 2].map(|c| mean_ip[c][i] as f64 - m[c] * p);
            let mut var = [0f64; 6];
            for (n, &(a, b)) in PAIRS.iter().enumerate() {
                let eps = if a == b { EPSILON } else { 0.0 };
                var[n] = mean_ii[n][i] as f64 - m[a] * m[b] + eps;
            }
            let a = solve(var, cov);
            for c in 0..3 {
                fit[c].push(a[c] as f32);
            }
            fit[3].push((p - a[0] * m[0] - a[1] * m[1] - a[2] * m[2]) as f32);
        }
        let [a0, a1, a2, b] = fit.map(|data| {
            let plane = Plane {
                rows: fits.clone(),
                data,
            };
            plane.mean(width, rows.clone()).data
        });
        for (n, i) in (rows.start * width..rows.end * width).enumerate() {
            out.push(a0[n] * color(i, 0) + a1[n] * color(i, 1) + a2[n] * color(i, 2) + b[n]);
        }
    }
    out
}

/// Solve `s * x = v` for the symmetric `s`, given as its `PAIRS`.
fn solve([rr, rg, rb, gg, gb, bb]: [f64; 6], v: [f64; 3]) -> [f64; 3] {
    let c00 = gg * bb - gb * gb;
    let c01 = rb * gb - rg * bb;
    let c02 = rg * gb - rb * gg;
    let c11 = rr * bb - rb * rb;
    let c12 = rg * rb - rr * gb;
    let c22 = rr * gg - rg * rg;
    let det = rr * c00 + rg * c01 + rb * c02;
    [
        (c00 * v[0] + c01 * v[1] + c02 * v[2]) / det,
        (c01 * v[0] + c11 * v[1] + c12 * v[2]) / det,
        (c02 * v[0] + c12 * v[1] + c22 * v[2]) / det,
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percentiles_clip_the_extremes() {
        let mut raw = Raw::from_fn(1001, 1, |x, _| Luma([x as f32]));
        normalize(&mut raw);
        let at = |x: u32| raw.get_pixel(x, 0).0[0];
        assert_eq!((at(0), at(10), at(990), at(1000)), (0.0, 0.0, 1.0, 1.0));
        assert!((at(500) - 0.5).abs() < 1e-4);
        // Flat, not a division by zero.
        let mut flat = Raw::from_pixel(8, 8, Luma([3.0]));
        normalize(&mut flat);
        assert!(flat.iter().all(|v| *v == 0.0));
    }

    #[test]
    fn solves() {
        let x = solve([4.0, 1.0, 0.5, 3.0, 0.25, 2.0], [7.5, 7.75, 7.0]);
        for (x, want) in x.iter().zip([1.0, 2.0, 3.0]) {
            assert!((x - want).abs() < 1e-12, "{x} {want}");
        }
    }

    /// Means over bands are those of the whole image, summed directly.
    #[test]
    fn means_repeat_the_edges() {
        let (w, h) = (23usize, 40usize);
        let value = |i: usize| (i * 7919 % 101) as f32;
        let all = Plane::new(w, 0..h, value);
        let r = RADIUS as isize;
        for rows in [0..h, 0..5, 17..20, 30..h] {
            let pixels = rows.start.saturating_sub(RADIUS)..(rows.end + RADIUS).min(h);
            let got = Plane::new(w, pixels, value).mean(w, rows.clone());
            for y in rows.clone() {
                for x in 0..w {
                    let mut sum = 0.0;
                    for dy in -r..=r {
                        for dx in -r..=r {
                            let y = (y as isize + dy).clamp(0, h as isize - 1) as usize;
                            let x = (x as isize + dx).clamp(0, w as isize - 1) as usize;
                            sum += all.data[y * w + x];
                        }
                    }
                    let got = got.data[(y - rows.start) * w + x];
                    assert!((got - sum / 289.0).abs() < 1e-3, "{rows:?} {x} {y}");
                }
            }
        }
    }

    /// A soft edge goes where the photo's is, also across bands, when only
    /// the hue changes there.
    #[test]
    fn edges_follow_the_colors() {
        let (w, h) = (96u32, BAND as u32 + 40);
        let edge = 45;
        let guide = RgbImage::from_fn(w, h, |x, _| {
            image::Rgb(if x < edge {
                [180, 60, 90]
            } else {
                [40, 130, 90]
            })
        });
        let coarse: Vec<f32> = (0..w * h)
            .map(|i| (((i % w) as f32 - 41.0) / 8.0).clamp(0.0, 1.0))
            .collect();
        let out = guided(&guide, &coarse);
        for y in 0..h {
            let at = |x: u32| out[(y * w + x) as usize];
            assert!(at(edge) - at(edge - 1) > 0.6, "row {y}");
            assert!(at(4) < 0.02 && at(w - 5) > 0.98, "row {y}");
        }
    }
}
