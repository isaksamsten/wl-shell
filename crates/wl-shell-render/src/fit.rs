//! Fitting an image into a rect: which part of it to show, scaled.

/// The source rect (x, y, w, h in image pixels) of an `iw`x`ih` image that,
/// scaled to `w`x`h`, covers it without distortion: centered, cropping the
/// overflowing axis.
///
/// The rect is rounded down to 1/256 pixel, the precision of `wl_fixed`,
/// and always lies inside the image, so it can be used as a viewport
/// source as it is: a source rect outside the buffer is a protocol error.
pub fn cover(iw: u32, ih: u32, w: u32, h: u32) -> (f64, f64, f64, f64) {
    let (iw, ih, w, h) = (iw as f64, ih as f64, w.max(1) as f64, h.max(1) as f64);
    let scale = (w / iw).max(h / ih);
    let (sw, sh) = ((w / scale).min(iw), (h / scale).min(ih));
    let floor = |v: f64| (v * 256.0).floor() / 256.0;
    let min = 1.0 / 256.0;
    let (sw, sh) = (floor(sw).max(min), floor(sh).max(min));
    (floor((iw - sw) / 2.0), floor((ih - sh) / 2.0), sw, sh)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crops_the_overflowing_axis() {
        // Same aspect: everything.
        assert_eq!(cover(1920, 1080, 3840, 2160), (0.0, 0.0, 1920.0, 1080.0));
        // Wider image: crop the sides.
        assert_eq!(cover(2000, 1000, 1000, 1000), (500.0, 0.0, 1000.0, 1000.0));
        // Taller image: crop top and bottom.
        assert_eq!(cover(1000, 2000, 1000, 1000), (0.0, 500.0, 1000.0, 1000.0));
    }

    #[test]
    fn never_outside_the_image() {
        for (iw, ih, w, h) in [
            (1366, 768, 1920, 1200),
            (3, 7, 2560, 1440),
            (1, 1, 5, 3),
            (6000, 1, 1920, 1080),
            (1, 6000, 1920, 1080),
            (7681, 4321, 3, 2),
            (100, 100, 0, 0),
        ] {
            let (x, y, sw, sh) = cover(iw, ih, w, h);
            assert!(x >= 0.0 && y >= 0.0 && sw > 0.0 && sh > 0.0);
            assert!(x + sw <= iw as f64 && y + sh <= ih as f64);
            // Exact in wl_fixed.
            for v in [x, y, sw, sh] {
                assert_eq!((v * 256.0).fract(), 0.0);
            }
        }
    }
}
