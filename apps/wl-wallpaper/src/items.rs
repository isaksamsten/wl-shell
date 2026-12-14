//! Desktop items in their area: where an item is from its fractions and
//! back, keeping it inside, and where the host puts the items that have
//! no place of their own. Pure, and tested.
//!
//! An item's `x` and `y` are fractions of the room it can move in, not
//! of the area: 0 puts its left (top) edge on the area's, 1 its right
//! (bottom) edge on the area's. So an item at a corner stays at that
//! corner when the area or the item changes size, and no position puts
//! it outside (one larger than its area is at the area's top left).
//!
//! Host placement (`place`): in list order, each item without a place
//! goes to the first spot, flowing from the placement's anchor (rows
//! away from its edge; at `left` and `right`, columns), `gap` apart,
//! that overlaps neither an item placed already nor a widget. One that
//! fits nowhere goes where the flow would put it if nothing else were
//! there, overlapping.
//!
//! Items placed on a parent (`place_children`) are `at` from its top
//! left corner, wherever the parent is (placed by the host, by the
//! plugin, or by the user), kept in the area too.

use crate::desktop::{Align, Anchor, Rect};

/// How close counts as touching, logical pixels.
const EPS: f64 = 0.5;

/// The room an item `own` long has to move in along an area `len` long.
fn room(len: f64, own: f64) -> f64 {
    (len - own).max(0.0)
}

/// Where an item `size` big is in `area` at the fractions `at`.
pub fn rect_at(area: Rect, size: (f64, f64), at: (f64, f64)) -> Rect {
    let x = area.x + room(area.w, size.0) * at.0.clamp(0.0, 1.0);
    let y = area.y + room(area.h, size.1) * at.1.clamp(0.0, 1.0);
    Rect::new(x.round(), y.round(), size.0, size.1)
}

/// The fractions that put an item at `rect` in `area`, as far inside as
/// it can be.
pub fn fractions(area: Rect, rect: Rect) -> (f64, f64) {
    let f = |pos: f64, start: f64, len: f64, own: f64| {
        let room = room(len, own);
        match room > 0.0 {
            true => ((pos - start) / room).clamp(0.0, 1.0),
            false => 0.0,
        }
    };
    (
        f(rect.x, area.x, area.w, rect.w),
        f(rect.y, area.y, area.h, rect.h),
    )
}

/// The top left corner (`x`, `y`) of an item `size` big, kept inside
/// `area`.
pub fn clamp(area: Rect, size: (f64, f64), (x, y): (f64, f64)) -> (f64, f64) {
    (
        x.clamp(area.x, area.x + room(area.w, size.0)),
        y.clamp(area.y, area.y + room(area.h, size.1)),
    )
}

/// An item to place: its size once its tree is painted, and its place
/// if it has one (fractions).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Want {
    pub size: Option<(f64, f64)>,
    pub at: Option<(f64, f64)>,
}

/// Whether `a` and `b` are closer than `gap` apart (overlapping, if
/// `gap` is 0).
fn crowds(a: Rect, b: Rect, gap: f64) -> bool {
    a.x < b.x + b.w + gap - EPS
        && b.x < a.x + a.w + gap - EPS
        && a.y < b.y + b.h + gap - EPS
        && b.y < a.y + a.h + gap - EPS
}

/// The spots along one axis an item `own` long may start at in the span
/// from `start`, `len` long, flowing from `align`: the anchored side
/// (or the middle), and `gap` past each of `edges` (the obstacles'
/// (start, length) on this axis); with how far each is from where the
/// flow starts, nearest first.
fn spots(
    align: Align,
    start: f64,
    len: f64,
    own: f64,
    gap: f64,
    edges: &[(f64, f64)],
) -> Vec<(f64, f64)> {
    let end = start + len;
    let mid = start + len / 2.0;
    let base = match align {
        Align::Start => start,
        Align::End => end - own,
        Align::Middle => mid - own / 2.0,
    };
    let mut at = vec![base];
    for &(s, l) in edges {
        if align != Align::End {
            at.push(s + l + gap);
        }
        if align != Align::Start {
            at.push(s - gap - own);
        }
    }
    let far = |c: f64| match align {
        Align::Start => c - start,
        Align::End => end - (c + own),
        Align::Middle => (c + own / 2.0 - mid).abs(),
    };
    let mut out: Vec<(f64, f64)> = (at.into_iter())
        .map(f64::round)
        .filter(|&c| c >= start - EPS && c + own <= end + EPS)
        .map(|c| (far(c), c))
        .collect();
    out.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.total_cmp(&b.1)));
    out.dedup_by(|a, b| (a.1 - b.1).abs() < EPS);
    out
}

/// Where the items go in `area` (None: not painted yet, so nowhere),
/// for a placement at `anchor`, `gap` apart, around `widgets`: those
/// with a place of their own there, the others by the flow.
pub fn place(
    area: Rect,
    anchor: Anchor,
    gap: f64,
    items: &[Want],
    widgets: &[Rect],
) -> Vec<Option<Rect>> {
    let mut out: Vec<Option<Rect>> = (items.iter())
        .map(|w| match (w.size, w.at) {
            (Some(size), Some(at)) => Some(rect_at(area, size, at)),
            _ => None,
        })
        .collect();
    let mut taken: Vec<Rect> = widgets.to_vec();
    taken.extend(out.iter().flatten());
    let (ha, va) = anchor.aligns();
    let columns = matches!(anchor, Anchor::Left | Anchor::Right);
    for (k, want) in items.iter().enumerate() {
        let (Some(size), None) = (want.size, want.at) else {
            continue;
        };
        let (w, h) = size;
        let xs = |taken: &[Rect]| {
            let edges: Vec<(f64, f64)> = taken.iter().map(|r| (r.x, r.w)).collect();
            spots(ha, area.x, area.w, w, gap, &edges)
        };
        let ys = |taken: &[Rect]| {
            let edges: Vec<(f64, f64)> = taken.iter().map(|r| (r.y, r.h)).collect();
            spots(va, area.y, area.h, h, gap, &edges)
        };
        let free = |r: Rect, near: &[Rect]| !near.iter().any(|t| crowds(r, *t, gap));
        let mut found = None;
        // Along the main axis (rows: down or up; columns: sideways),
        // then along the row; only what is in the row's band can be in
        // the way.
        'flow: {
            if columns {
                for (_, x) in xs(&taken) {
                    let band: Vec<Rect> = (taken.iter().copied())
                        .filter(|t| x < t.x + t.w + gap - EPS && t.x < x + w + gap - EPS)
                        .collect();
                    for (_, y) in ys(&band) {
                        let r = Rect::new(x, y, w, h);
                        if free(r, &band) {
                            found = Some(r);
                            break 'flow;
                        }
                    }
                }
            } else {
                for (_, y) in ys(&taken) {
                    let band: Vec<Rect> = (taken.iter().copied())
                        .filter(|t| y < t.y + t.h + gap - EPS && t.y < y + h + gap - EPS)
                        .collect();
                    for (_, x) in xs(&band) {
                        let r = Rect::new(x, y, w, h);
                        if free(r, &band) {
                            found = Some(r);
                            break 'flow;
                        }
                    }
                }
            }
        }
        // Nowhere: where the flow starts, as if nothing were there.
        let r = found.unwrap_or_else(|| {
            let x = spots(ha, area.x, area.w, w, gap, &[]).first().map(|s| s.1);
            let y = spots(va, area.y, area.h, h, gap, &[]).first().map(|s| s.1);
            let (x, y) = clamp(area, size, (x.unwrap_or(area.x), y.unwrap_or(area.y)));
            Rect::new(x.round(), y.round(), w, h)
        });
        taken.push(r);
        out[k] = Some(r);
    }
    out
}

/// Where the items placed on a parent go (`parents[k]`: its index, and
/// `at` from its top left corner), kept in `area`, once their parent is
/// placed and they are painted (`sizes`): filled in `rects`, where the
/// others are already.
pub fn place_children(
    area: Rect,
    rects: &mut [Option<Rect>],
    parents: &[Option<(usize, (f64, f64))>],
    sizes: &[Option<(f64, f64)>],
) {
    // A pass per generation: a chain is at most as long as the list.
    for _ in 0..rects.len() {
        let mut more = false;
        for k in 0..rects.len() {
            let (Some((p, (dx, dy))), None, Some(size)) = (parents[k], rects[k], sizes[k]) else {
                continue;
            };
            let Some(parent) = rects.get(p).copied().flatten() else {
                continue;
            };
            let (x, y) = clamp(area, size, (parent.x + dx, parent.y + dy));
            rects[k] = Some(Rect::new(x.round(), y.round(), size.0, size.1));
            more = true;
        }
        if !more {
            break;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const AREA: Rect = Rect {
        x: 100.0,
        y: 50.0,
        w: 1000.0,
        h: 500.0,
    };

    #[test]
    fn fractions_at_the_corners_and_the_middle() {
        let size = (200.0, 100.0);
        assert_eq!(
            rect_at(AREA, size, (0.0, 0.0)),
            Rect::new(100.0, 50.0, 200.0, 100.0)
        );
        assert_eq!(
            rect_at(AREA, size, (1.0, 1.0)),
            Rect::new(900.0, 450.0, 200.0, 100.0)
        );
        assert_eq!(
            rect_at(AREA, size, (0.5, 0.5)),
            Rect::new(500.0, 250.0, 200.0, 100.0)
        );
        // Out of range: kept in.
        assert_eq!(
            rect_at(AREA, size, (2.0, -1.0)),
            Rect::new(900.0, 50.0, 200.0, 100.0)
        );
        for at in [(0.0, 0.0), (1.0, 1.0), (0.5, 0.25)] {
            assert_eq!(fractions(AREA, rect_at(AREA, size, at)), at);
        }
        // Dropped half off the area: as far as it goes.
        let off = Rect::new(-50.0, 600.0, 200.0, 100.0);
        assert_eq!(fractions(AREA, off), (0.0, 1.0));
    }

    #[test]
    fn an_item_larger_than_its_area() {
        let r = rect_at(AREA, (1200.0, 100.0), (1.0, 1.0));
        assert_eq!((r.x, r.y), (100.0, 450.0));
        assert_eq!(fractions(AREA, r), (0.0, 1.0));
        assert_eq!(clamp(AREA, (1200.0, 100.0), (500.0, 0.0)), (100.0, 50.0));
    }

    #[test]
    fn an_area_that_shrinks_keeps_its_corners() {
        let small = Rect::new(100.0, 50.0, 500.0, 300.0);
        let size = (200.0, 100.0);
        let r = rect_at(small, size, (1.0, 1.0));
        assert_eq!((r.x + r.w, r.y + r.h), (600.0, 350.0));
        let r = rect_at(small, size, (0.0, 1.0));
        assert_eq!((r.x, r.y + r.h), (100.0, 350.0));
    }

    #[test]
    fn clamped_while_moved() {
        let size = (200.0, 100.0);
        assert_eq!(clamp(AREA, size, (-500.0, 2000.0)), (100.0, 450.0));
        assert_eq!(clamp(AREA, size, (300.0, 60.0)), (300.0, 60.0));
    }

    fn flow(anchor: Anchor, n: usize, widgets: &[Rect]) -> Vec<Rect> {
        let items = vec![
            Want {
                size: Some((200.0, 100.0)),
                at: None
            };
            n
        ];
        (place(AREA, anchor, 20.0, &items, widgets).into_iter())
            .map(Option::unwrap)
            .collect()
    }

    #[test]
    fn placed_from_each_anchor() {
        use Anchor::*;
        // The first item at the anchor's corner, the second next to it.
        let cases = [
            (TopLeft, (100.0, 50.0), (320.0, 50.0)),
            (TopRight, (900.0, 50.0), (680.0, 50.0)),
            (BottomLeft, (100.0, 450.0), (320.0, 450.0)),
            (BottomRight, (900.0, 450.0), (680.0, 450.0)),
            (Top, (500.0, 50.0), (280.0, 50.0)),
            (Bottom, (500.0, 450.0), (280.0, 450.0)),
            (Center, (500.0, 250.0), (280.0, 250.0)),
            // Columns from the sides: the next one below or above.
            (Left, (100.0, 250.0), (100.0, 130.0)),
            (Right, (900.0, 250.0), (900.0, 130.0)),
        ];
        for (anchor, first, second) in cases {
            let r = flow(anchor, 2, &[]);
            assert_eq!((r[0].x, r[0].y), first, "{anchor:?}");
            assert_eq!((r[1].x, r[1].y), second, "{anchor:?}");
        }
    }

    #[test]
    fn rows_wrap_away_from_the_edge() {
        // Four fit in a row of 1000: the fifth starts the next row.
        let r = flow(Anchor::TopLeft, 5, &[]);
        assert_eq!((r[3].x, r[3].y), (760.0, 50.0));
        assert_eq!((r[4].x, r[4].y), (100.0, 170.0));
        let r = flow(Anchor::BottomRight, 5, &[]);
        assert_eq!((r[4].x, r[4].y), (900.0, 330.0));
    }

    #[test]
    fn around_placed_items_and_widgets() {
        let clock = Rect::new(100.0, 50.0, 300.0, 80.0);
        let items = [
            Want {
                size: Some((200.0, 100.0)),
                at: Some((1.0, 0.0)),
            },
            Want {
                size: Some((200.0, 100.0)),
                at: None,
            },
            Want {
                size: Some((200.0, 100.0)),
                at: None,
            },
            // Not painted yet: nowhere, and in nobody's way.
            Want {
                size: None,
                at: None,
            },
        ];
        let r = place(AREA, Anchor::TopLeft, 20.0, &items, &[clock]);
        assert_eq!(r[0], Some(Rect::new(900.0, 50.0, 200.0, 100.0)));
        // Past the clock, then past the first.
        assert_eq!(r[1], Some(Rect::new(420.0, 50.0, 200.0, 100.0)));
        assert_eq!(r[2], Some(Rect::new(640.0, 50.0, 200.0, 100.0)));
        assert_eq!(r[3], None);
        // None overlaps another, nor the clock.
        let all: Vec<Rect> = r.iter().flatten().copied().chain([clock]).collect();
        for (i, a) in all.iter().enumerate() {
            for b in &all[i + 1..] {
                assert!(!crowds(*a, *b, 0.0), "{a:?} {b:?}");
            }
        }
    }

    #[test]
    fn an_item_that_fits_nowhere() {
        let wall = Rect::new(0.0, 0.0, 2000.0, 2000.0);
        let items = [Want {
            size: Some((200.0, 100.0)),
            at: None,
        }];
        let r = place(AREA, Anchor::BottomRight, 20.0, &items, &[wall]);
        assert_eq!(r[0], Some(Rect::new(900.0, 450.0, 200.0, 100.0)));
        // Larger than the area: at its top left.
        let big = [Want {
            size: Some((1200.0, 600.0)),
            at: None,
        }];
        let r = place(AREA, Anchor::BottomRight, 20.0, &big, &[]);
        assert_eq!(r[0], Some(Rect::new(100.0, 50.0, 1200.0, 600.0)));
    }

    #[test]
    fn children_on_their_parents() {
        let size = Some((100.0, 50.0));
        // A panel placed by the host, a badge on a tile (listed before
        // it), the tile on the panel, and one on an item not painted.
        let unplaced = Want {
            size: None,
            at: None,
        };
        let wants = [
            Want {
                size: Some((400.0, 300.0)),
                at: None,
            },
            unplaced,
            unplaced,
            unplaced,
            unplaced,
        ];
        let mut rects = place(AREA, Anchor::TopLeft, 20.0, &wants, &[]);
        let parents = [
            None,
            Some((2, (5.0, 5.0))),
            Some((0, (20.0, 40.0))),
            Some((4, (0.0, 0.0))),
            None,
        ];
        let sizes = [None, Some((10.0, 10.0)), size, size, None];
        place_children(AREA, &mut rects, &parents, &sizes);
        assert_eq!(rects[2], Some(Rect::new(120.0, 90.0, 100.0, 50.0)));
        assert_eq!(rects[1], Some(Rect::new(125.0, 95.0, 10.0, 10.0)));
        assert_eq!((rects[3], rects[4]), (None, None));
        // The parent moved (by the user) near the area's edge: the tile
        // follows, kept in the area.
        let mut rects = vec![Some(Rect::new(1000.0, 500.0, 100.0, 50.0)), None];
        let parents = [None, Some((0, (20.0, 40.0)))];
        place_children(AREA, &mut rects, &parents, &[None, size]);
        assert_eq!(rects[1], Some(Rect::new(1000.0, 500.0, 100.0, 50.0)));
    }
}
