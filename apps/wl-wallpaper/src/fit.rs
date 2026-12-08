//! Where an image goes in an output's buffer, for each fit mode.
//!
//! Every wallpaper buffer is the output's size in buffer pixels, opaque,
//! with `color` around (and behind) the image, so a crossfade is between
//! two opaque surfaces and nothing else shows through it. `place` says
//! which part of the image to scale to which rect of that buffer.

use crate::config::Fit;

/// A rect in pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rect<T> {
    pub x: T,
    pub y: T,
    pub w: T,
    pub h: T,
}

/// How to draw an image into the buffer.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Placement {
    /// Scale `src` (image pixels, inside the image) to `dst` (buffer
    /// pixels, inside the buffer, never empty).
    Scaled { src: Rect<f64>, dst: Rect<u32> },
    /// Repeat the image from the top left, unscaled.
    Tile,
}

/// Where an `iw`x`ih` image goes in a `bw`x`bh` buffer with `fit`. Sizes
/// of 0 count as 1.
pub fn place(fit: Fit, (iw, ih): (u32, u32), (bw, bh): (u32, u32)) -> Placement {
    let (iw, ih, bw, bh) = (iw.max(1), ih.max(1), bw.max(1), bh.max(1));
    let whole = Rect {
        x: 0.0,
        y: 0.0,
        w: iw as f64,
        h: ih as f64,
    };
    let full = Rect {
        x: 0,
        y: 0,
        w: bw,
        h: bh,
    };
    match fit {
        Fit::Cover => {
            let (x, y, w, h) = wl_shell_render::fit::cover(iw, ih, bw, bh);
            Placement::Scaled {
                src: Rect { x, y, w, h },
                dst: full,
            }
        }
        Fit::Fill => Placement::Scaled {
            src: whole,
            dst: full,
        },
        Fit::Contain => {
            let k = (bw as f64 / iw as f64).min(bh as f64 / ih as f64);
            let w = ((iw as f64 * k).round() as u32).clamp(1, bw);
            let h = ((ih as f64 * k).round() as u32).clamp(1, bh);
            Placement::Scaled {
                src: whole,
                dst: Rect {
                    x: (bw - w) / 2,
                    y: (bh - h) / 2,
                    w,
                    h,
                },
            }
        }
        Fit::Center => {
            let (w, h) = (iw.min(bw), ih.min(bh));
            Placement::Scaled {
                src: Rect {
                    x: ((iw - w) / 2) as f64,
                    y: ((ih - h) / 2) as f64,
                    w: w as f64,
                    h: h as f64,
                },
                dst: Rect {
                    x: (bw - w) / 2,
                    y: (bh - h) / 2,
                    w,
                    h,
                },
            }
        }
        Fit::Tile => Placement::Tile,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FITS: [Fit; 4] = [Fit::Cover, Fit::Contain, Fit::Fill, Fit::Center];

    fn scaled(fit: Fit, image: (u32, u32), buffer: (u32, u32)) -> (Rect<f64>, Rect<u32>) {
        match place(fit, image, buffer) {
            Placement::Scaled { src, dst } => (src, dst),
            Placement::Tile => panic!("tile"),
        }
    }

    #[test]
    fn cover_fills_and_crops() {
        let (src, dst) = scaled(Fit::Cover, (4000, 1000), (1920, 1080));
        assert_eq!(
            dst,
            Rect {
                x: 0,
                y: 0,
                w: 1920,
                h: 1080
            }
        );
        assert_eq!(src.y, 0.0);
        assert!((src.h - 1000.0).abs() < 0.01);
        assert!((src.w - 1000.0 * 1920.0 / 1080.0).abs() < 0.01);
        assert!((src.x - (4000.0 - src.w) / 2.0).abs() < 0.01);
    }

    #[test]
    fn contain_fits_inside_centered() {
        let (src, dst) = scaled(Fit::Contain, (4000, 1000), (1920, 1080));
        assert_eq!(
            src,
            Rect {
                x: 0.0,
                y: 0.0,
                w: 4000.0,
                h: 1000.0
            }
        );
        assert_eq!(
            dst,
            Rect {
                x: 0,
                y: 300,
                w: 1920,
                h: 480
            }
        );
        let (_, dst) = scaled(Fit::Contain, (1000, 2000), (1920, 1080));
        assert_eq!(
            dst,
            Rect {
                x: 690,
                y: 0,
                w: 540,
                h: 1080
            }
        );
        // Scaled up, too.
        let (_, dst) = scaled(Fit::Contain, (16, 9), (1920, 1080));
        assert_eq!(
            dst,
            Rect {
                x: 0,
                y: 0,
                w: 1920,
                h: 1080
            }
        );
    }

    #[test]
    fn fill_stretches() {
        let (src, dst) = scaled(Fit::Fill, (10, 1000), (1920, 1080));
        assert_eq!(
            src,
            Rect {
                x: 0.0,
                y: 0.0,
                w: 10.0,
                h: 1000.0
            }
        );
        assert_eq!(
            dst,
            Rect {
                x: 0,
                y: 0,
                w: 1920,
                h: 1080
            }
        );
    }

    #[test]
    fn center_is_one_to_one() {
        // Smaller: centered, color around.
        let (src, dst) = scaled(Fit::Center, (101, 50), (1920, 1080));
        assert_eq!(
            src,
            Rect {
                x: 0.0,
                y: 0.0,
                w: 101.0,
                h: 50.0
            }
        );
        assert_eq!(
            dst,
            Rect {
                x: 909,
                y: 515,
                w: 101,
                h: 50
            }
        );
        // Larger: cropped around the middle.
        let (src, dst) = scaled(Fit::Center, (4000, 3000), (1920, 1080));
        assert_eq!(
            src,
            Rect {
                x: 1040.0,
                y: 960.0,
                w: 1920.0,
                h: 1080.0
            }
        );
        assert_eq!(
            dst,
            Rect {
                x: 0,
                y: 0,
                w: 1920,
                h: 1080
            }
        );
        assert_eq!(src.w as u32, dst.w);
    }

    #[test]
    fn tile() {
        assert_eq!(place(Fit::Tile, (64, 64), (1920, 1080)), Placement::Tile);
    }

    #[test]
    fn never_outside_the_image_or_buffer() {
        let sizes = [
            (1, 1),
            (3, 7),
            (1366, 768),
            (1920, 1080),
            (7680, 4320),
            (6000, 1),
            (1, 6000),
            (0, 0),
            (5119, 2161),
        ];
        for fit in FITS {
            for image in sizes {
                for buffer in sizes {
                    let (src, dst) = scaled(fit, image, buffer);
                    let (iw, ih) = (image.0.max(1) as f64, image.1.max(1) as f64);
                    let (bw, bh) = (buffer.0.max(1), buffer.1.max(1));
                    let at = format!("{fit:?} {image:?} {buffer:?}: {src:?} {dst:?}");
                    assert!(src.x >= 0.0 && src.y >= 0.0, "{at}");
                    assert!(src.w > 0.0 && src.h > 0.0, "{at}");
                    assert!(src.x + src.w <= iw && src.y + src.h <= ih, "{at}");
                    assert!(dst.w >= 1 && dst.h >= 1, "{at}");
                    assert!(dst.x + dst.w <= bw && dst.y + dst.h <= bh, "{at}");
                }
            }
        }
    }

    #[test]
    fn extreme_aspect_ratios_keep_a_pixel() {
        let (_, dst) = scaled(Fit::Contain, (6000, 1), (1920, 1080));
        assert_eq!((dst.w, dst.h), (1920, 1));
        let (src, _) = scaled(Fit::Cover, (6000, 1), (1920, 1080));
        assert!(src.w > 0.0 && src.w < 2.0, "{src:?}");
    }
}
