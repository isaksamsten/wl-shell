//! Pictures of an output's desktop, for wl-expose (`wl-wallpaper`'s
//! `snapshot` request): the wallpaper as shown, dims and all, with the
//! widgets drawn over it where they are, at the wallpaper buffer's size.
//! What moves on a widget is drawn as it is at the time. Pure, tested.
//!
//! Each picture has a token that changes whenever what it shows does,
//! so a client that has one can ask whether it is still good, and get
//! nothing new if it is.

use std::hash::{DefaultHasher, Hash, Hasher};

use wl_shell_render::Image;

/// x, y, w and h in a picture's pixels, not rounded.
pub type Place = (f64, f64, f64, f64);

/// A buffer's pixels drawn into a picture.
pub struct Layer<'a> {
    /// Premultiplied BGRA, `width * 4` bytes a row.
    pub pixels: &'a [u8],
    pub width: u32,
    pub height: u32,
    /// Where it goes (it is scaled to fit).
    pub rect: Place,
}

/// A picture's token, from what makes it: the wallpaper's serial and
/// size, and each widget layer's serial and place. Unique to this
/// process, so a restarted daemon's never match an old one.
pub fn token(wallpaper: u64, size: (u32, u32), layers: &[(u64, Place)]) -> String {
    let mut hasher = DefaultHasher::new();
    (wallpaper, size).hash(&mut hasher);
    for (serial, (x, y, w, h)) in layers {
        (serial, x.to_bits(), y.to_bits(), w.to_bits(), h.to_bits()).hash(&mut hasher);
    }
    format!("{:x}-{:016x}", std::process::id(), hasher.finish())
}

/// A `width`x`height` picture of the opaque 0xRRGGBBff `color`.
pub fn filled(width: u32, height: u32, color: u32) -> Image {
    let [r, g, b, _] = color.to_be_bytes();
    let n = width as usize * height as usize;
    Image {
        width,
        height,
        data: [b, g, r, 255].repeat(n),
    }
}

/// Draw `layer` over `dst`, scaled to its rect (bilinear), clipped to
/// `dst`. Pixels whose centers are in the rect are drawn.
pub fn draw(dst: &mut Image, layer: &Layer) {
    let (x, y, w, h) = layer.rect;
    let (sw, sh) = (layer.width as usize, layer.height as usize);
    if w <= 0.0 || h <= 0.0 || sw == 0 || sh == 0 || layer.pixels.len() < sw * sh * 4 {
        return;
    }
    let (dw, dh) = (dst.width as i64, dst.height as i64);
    // The pixels whose centers are inside.
    let x0 = ((x - 0.5).ceil() as i64).clamp(0, dw);
    let x1 = ((x + w - 0.5).ceil() as i64).clamp(0, dw);
    let y0 = ((y - 0.5).ceil() as i64).clamp(0, dh);
    let y1 = ((y + h - 0.5).ceil() as i64).clamp(0, dh);
    if x0 >= x1 || y0 >= y1 {
        return;
    }
    let one_to_one = w == sw as f64 && h == sh as f64 && x.fract() == 0.0 && y.fract() == 0.0;
    let (fx, fy) = (sw as f64 / w, sh as f64 / h);
    let src = layer.pixels;
    let px = |i: usize, j: usize| -> [f64; 4] {
        let o = (j * sw + i) * 4;
        [0, 1, 2, 3].map(|c| src[o + c] as f64)
    };
    for row in y0..y1 {
        let d_row = (row * dw) as usize * 4;
        for col in x0..x1 {
            let s: [u8; 4] = if one_to_one {
                let (i, j) = ((col as f64 - x) as usize, (row as f64 - y) as usize);
                let o = (j * sw + i) * 4;
                [src[o], src[o + 1], src[o + 2], src[o + 3]]
            } else {
                // The source point under this pixel's center.
                let u = ((col as f64 + 0.5 - x) * fx - 0.5).clamp(0.0, (sw - 1) as f64);
                let v = ((row as f64 + 0.5 - y) * fy - 0.5).clamp(0.0, (sh - 1) as f64);
                let (i0, j0) = (u.floor() as usize, v.floor() as usize);
                let (i1, j1) = ((i0 + 1).min(sw - 1), (j0 + 1).min(sh - 1));
                let (tu, tv) = (u - i0 as f64, v - j0 as f64);
                let (a, b, c, d) = (px(i0, j0), px(i1, j0), px(i0, j1), px(i1, j1));
                [0, 1, 2, 3].map(|k| {
                    let top = a[k] + (b[k] - a[k]) * tu;
                    let bottom = c[k] + (d[k] - c[k]) * tu;
                    (top + (bottom - top) * tv).round().clamp(0.0, 255.0) as u8
                })
            };
            let a = s[3] as u32;
            if a == 0 {
                continue;
            }
            let dp = &mut dst.data[d_row + col as usize * 4..][..4];
            if a == 255 {
                dp.copy_from_slice(&s);
                continue;
            }
            for k in 0..4 {
                let v = s[k] as u32 + (dp[k] as u32 * (255 - a) + 127) / 255;
                dp[k] = v.min(255) as u8;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RED: [u8; 4] = [0, 0, 255, 255];
    const BLUE: [u8; 4] = [255, 0, 0, 255];

    fn px(img: &Image, x: u32, y: u32) -> [u8; 4] {
        let i = ((y * img.width + x) * 4) as usize;
        img.data[i..i + 4].try_into().unwrap()
    }

    #[test]
    fn fills_in_bgra() {
        let img = filled(2, 2, 0x0000ffff);
        assert_eq!((px(&img, 0, 0), px(&img, 1, 1)), (BLUE, BLUE));
    }

    #[test]
    fn draws_one_to_one_clipped() {
        let mut img = filled(4, 4, 0x0000ffff);
        let red = RED.repeat(4);
        let layer = Layer {
            pixels: &red,
            width: 2,
            height: 2,
            rect: (3.0, 3.0, 2.0, 2.0),
        };
        draw(&mut img, &layer);
        assert_eq!(px(&img, 3, 3), RED);
        assert_eq!(px(&img, 2, 3), BLUE);
        assert_eq!(px(&img, 3, 2), BLUE);
    }

    #[test]
    fn scales_up_and_down() {
        // A 2x1 layer, red then blue, drawn 4x2: each half its color.
        let src = [RED, BLUE].concat();
        let mut img = filled(4, 2, 0x000000ff);
        draw(
            &mut img,
            &Layer {
                pixels: &src,
                width: 2,
                height: 1,
                rect: (0.0, 0.0, 4.0, 2.0),
            },
        );
        assert_eq!((px(&img, 0, 0), px(&img, 3, 1)), (RED, BLUE));
        // A uniform 4x4 layer drawn into 2x2 at 1.5x1.5: those pixels whose
        // centers are inside, from its left and top edges on.
        let src = RED.repeat(16);
        let mut img = filled(4, 4, 0x000000ff);
        draw(
            &mut img,
            &Layer {
                pixels: &src,
                width: 4,
                height: 4,
                rect: (1.5, 1.5, 2.0, 2.0),
            },
        );
        assert_eq!((px(&img, 1, 1), px(&img, 2, 2)), (RED, RED));
        assert_eq!(
            (px(&img, 0, 0), px(&img, 3, 3)),
            ([0, 0, 0, 255], [0, 0, 0, 255])
        );
    }

    #[test]
    fn blends_premultiplied() {
        let mut img = filled(1, 1, 0xffffffff);
        // Half-transparent black.
        let src = [0, 0, 0, 128];
        draw(
            &mut img,
            &Layer {
                pixels: &src,
                width: 1,
                height: 1,
                rect: (0.0, 0.0, 1.0, 1.0),
            },
        );
        assert_eq!(px(&img, 0, 0), [127, 127, 127, 255]);
    }

    #[test]
    fn tokens_follow_what_makes_them() {
        let a = token(1, (10, 10), &[(2, (0.0, 0.0, 5.0, 5.0))]);
        assert_eq!(a, token(1, (10, 10), &[(2, (0.0, 0.0, 5.0, 5.0))]));
        assert_ne!(a, token(1, (10, 10), &[(3, (0.0, 0.0, 5.0, 5.0))]));
        assert_ne!(a, token(1, (10, 10), &[(2, (1.0, 0.0, 5.0, 5.0))]));
        assert_ne!(a, token(4, (10, 10), &[(2, (0.0, 0.0, 5.0, 5.0))]));
        assert_ne!(a, token(1, (10, 10), &[]));
    }
}
