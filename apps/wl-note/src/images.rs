//! Pictures in notes: how large an
//! image block shows, and the image's size in pixels, which the layout
//! needs before the pixels come. Pure but for asking the worker, unit
//! tested.
//!
//! - **Size.** As wide as the text area at most, never larger than its
//!   pixels at the output's scale (a 2× screenshot shows at the size it
//!   was on screen), and never taller than `HEIGHT_CAP` of the text
//!   area. A size typed after the alt text (`|300`, `|300x200`) wins
//!   over the height cap and the pixels, and only the text area's width
//!   caps it. Until the image's size is known it holds a 3:2 box.
//! - **Dimensions** are read from the image's header on the worker
//!   (`Assets::dims`) and kept by path and modification time
//!   (`Dims`), so a changed file is read again.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use wl_shell_render::worker::Assets;

use crate::markdown::SizeSpec;

/// The most of the text area's height a picture takes.
pub const HEIGHT_CAP: f64 = 0.7;
/// A picture whose size isn't known yet: its height over its width.
const PENDING_ASPECT: f64 = 2.0 / 3.0;

/// How large a picture shows, logical pixels: an image `px` pixels (None:
/// not known yet) on an output at `scale`, asked to be `spec`, in a text
/// area `area_w` × `area_h`.
pub fn size(
    px: Option<(u32, u32)>,
    spec: Option<SizeSpec>,
    area_w: f64,
    area_h: f64,
    scale: f64,
) -> (u32, u32) {
    let area_w = area_w.max(1.0);
    let aspect = px.map_or(PENDING_ASPECT, |(w, h)| h.max(1) as f64 / w.max(1) as f64);
    let (mut w, mut h) = match spec {
        Some(SizeSpec::Width(sw)) => (sw as f64, sw as f64 * aspect),
        Some(SizeSpec::Box(bw, bh)) => {
            let w = (bw as f64).min(bh as f64 / aspect);
            (w, w * aspect)
        }
        None => {
            let natural = px.map_or(f64::MAX, |(w, _)| w as f64 / scale.max(1.0));
            let mut w = natural.min(area_w);
            let mut h = w * aspect;
            let cap = (area_h * HEIGHT_CAP).max(1.0);
            if h > cap {
                (h, w) = (cap, cap / aspect);
            }
            (w, h)
        }
    };
    if w > area_w {
        (w, h) = (area_w, area_w * aspect);
    }
    (w.floor().max(1.0) as u32, h.floor().max(1.0) as u32)
}

/// An image's size in pixels, as last modified then: None if it can't
/// be read as an image.
type Known = (Option<SystemTime>, Option<(u32, u32)>);

/// Images' sizes in pixels, by path and modification time.
#[derive(Default)]
pub struct Dims {
    known: HashMap<PathBuf, Known>,
}

impl Dims {
    /// The size of `path` as last modified at `mtime`: None until it is
    /// known (it is asked for), then None inside if it isn't an image.
    pub fn get(
        &self,
        assets: &Assets,
        path: &Path,
        mtime: Option<SystemTime>,
    ) -> Option<Option<(u32, u32)>> {
        match self.known.get(path) {
            Some((m, dims)) if *m == mtime => Some(*dims),
            _ => {
                assets.dims(path, mtime);
                None
            }
        }
    }

    /// A size arrived; whether it is news.
    pub fn insert(
        &mut self,
        path: PathBuf,
        mtime: Option<SystemTime>,
        dims: Option<(u32, u32)>,
    ) -> bool {
        self.known.insert(path, (mtime, dims)) != Some((mtime, dims))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes() {
        let area = |px, spec| size(px, spec, 230.0, 200.0, 1.0);
        // The text area's width caps it.
        assert_eq!(area(Some((1000, 500)), None), (230, 115));
        // Its pixels at the output's scale cap it.
        assert_eq!(size(Some((200, 100)), None, 230.0, 200.0, 2.0), (100, 50));
        assert_eq!(area(Some((200, 100)), None), (200, 100));
        // 70% of the text area's height caps it.
        assert_eq!(area(Some((100, 400)), None), (35, 140));
        // A width typed wins over the height cap and the pixels…
        assert_eq!(
            size(
                Some((100, 400)),
                Some(SizeSpec::Width(150)),
                400.0,
                200.0,
                2.0
            ),
            (150, 600)
        );
        // …but not over the text area's width.
        assert_eq!(
            area(Some((1000, 500)), Some(SizeSpec::Width(300))),
            (230, 115)
        );
        // A box: fitted in, either way.
        assert_eq!(
            size(
                Some((1000, 500)),
                Some(SizeSpec::Box(300, 200)),
                400.0,
                200.0,
                1.0
            ),
            (300, 150)
        );
        assert_eq!(
            area(Some((100, 400)), Some(SizeSpec::Box(300, 200))),
            (50, 200)
        );
        // Not known yet: a 3:2 box.
        assert_eq!(area(None, None), (210, 140));
        assert_eq!(size(None, None, 230.0, 400.0, 1.0), (230, 153));
        assert_eq!(area(None, Some(SizeSpec::Width(90))), (90, 60));
    }
}
