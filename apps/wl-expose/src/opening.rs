//! The opening's rect maths for thumbnails that start where their windows
//! are on screen (from `window-event-stream`). Pure, unit tested.
//!
//! The screenshot on the card shows every window where it is. A thumbnail
//! with a start rect begins as its window in the screenshot: the start
//! rect mapped through the card's current transform (output to card), so
//! it covers its own pixels as it fades in. From there it moves to its
//! slot.

use wl_shell_core::windows::Placed;

use crate::layout::Rect;

/// Where a shown window starts the opening.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Start {
    /// Its rect on the output, output-local (which is surface-local: the
    /// overlay covers the whole output).
    pub rect: Rect,
    /// Its place in the stream's line, 0 first (topmost, if the script
    /// knows).
    pub rank: usize,
}

/// The start of each of the windows `ids`, from `placed`, what the stream
/// said of the overlay's output; None for windows it doesn't list by ID
/// (other workspaces, other outputs, no ID).
pub fn starts<'a>(ids: impl IntoIterator<Item = &'a str>, placed: &[Placed]) -> Vec<Option<Start>> {
    (ids.into_iter())
        .map(|id| {
            let rank = placed.iter().position(|p| p.id.as_deref() == Some(id))?;
            let r = placed[rank].rect;
            let rect = Rect::new(r.x, r.y, r.w, r.h);
            (rect.w > 0.0 && rect.h > 0.0).then_some(Start { rect, rank })
        })
        .collect()
}

/// `r` on an output `output` (w, h) big, on the card shown at `card`,
/// which shows the output scaled.
pub fn on_card(r: Rect, output: (f64, f64), card: Rect) -> Rect {
    let sx = card.w / output.0.max(1.0);
    let sy = card.h / output.1.max(1.0);
    Rect::new(card.x + r.x * sx, card.y + r.y * sy, r.w * sx, r.h * sy)
}

/// `t` of the way (0 to 1) from `a` to `b`.
pub fn lerp(a: Rect, b: Rect, t: f64) -> Rect {
    let l = |a: f64, b: f64| a + (b - a) * t;
    Rect::new(l(a.x, b.x), l(a.y, b.y), l(a.w, b.w), l(a.h, b.h))
}

/// The order to raise the windows with a start in, each to the top, so
/// that the first in the stream ends up on top: the last first. The ones
/// without stay below.
pub fn raise_order(starts: &[Option<Start>]) -> Vec<usize> {
    let mut order: Vec<usize> = (0..starts.len()).filter(|&i| starts[i].is_some()).collect();
    order.sort_by_key(|&i| std::cmp::Reverse(starts[i].map(|s| s.rank)));
    order
}

#[cfg(test)]
mod tests {
    use super::*;
    use wl_shell_core::windows;

    fn placed(x: f64, y: f64, w: f64, h: f64, id: Option<&str>) -> Placed {
        Placed {
            rect: windows::Rect::new(x, y, w, h),
            id: id.map(Into::into),
        }
    }

    #[test]
    fn starts_by_id() {
        let line = [
            placed(0.0, 0.0, 960.0, 1080.0, Some("a")),
            placed(10.0, 10.0, 100.0, 100.0, None),
            placed(960.0, 0.0, 960.0, 1080.0, Some("b")),
            placed(5.0, 5.0, 0.0, 10.0, Some("empty")),
        ];
        let s = starts(["b", "c", "a", "empty"], &line);
        assert_eq!(
            s,
            [
                Some(Start {
                    rect: Rect::new(960.0, 0.0, 960.0, 1080.0),
                    rank: 2
                }),
                None,
                Some(Start {
                    rect: Rect::new(0.0, 0.0, 960.0, 1080.0),
                    rank: 0
                }),
                None,
            ]
        );
        assert_eq!(starts(["a"], &[]), [None]);
    }

    #[test]
    fn mapped_onto_the_card() {
        let output = (1920.0, 1080.0);
        let r = Rect::new(960.0, 0.0, 960.0, 540.0);
        // The card at full size: unchanged.
        assert_eq!(on_card(r, output, Rect::new(0.0, 0.0, 1920.0, 1080.0)), r);
        // Shrunk to half around the center.
        let card = Rect::new(480.0, 270.0, 960.0, 540.0);
        assert_eq!(
            on_card(r, output, card),
            Rect::new(960.0, 270.0, 480.0, 270.0)
        );
        // Off the output stays off the card.
        let off = Rect::new(-200.0, 0.0, 400.0, 1080.0);
        assert_eq!(
            on_card(off, output, card),
            Rect::new(380.0, 270.0, 200.0, 540.0)
        );
    }

    #[test]
    fn interpolates() {
        let a = Rect::new(0.0, 0.0, 100.0, 100.0);
        let b = Rect::new(100.0, 50.0, 50.0, 200.0);
        assert_eq!(lerp(a, b, 0.0), a);
        assert_eq!(lerp(a, b, 1.0), b);
        assert_eq!(lerp(a, b, 0.5), Rect::new(50.0, 25.0, 75.0, 150.0));
    }

    #[test]
    fn topmost_raised_last() {
        let at = |rank| {
            Some(Start {
                rect: Rect::new(0.0, 0.0, 1.0, 1.0),
                rank,
            })
        };
        assert_eq!(raise_order(&[at(1), None, at(0), at(2)]), [3, 0, 2]);
        assert_eq!(raise_order(&[None, None]), Vec::<usize>::new());
    }
}
