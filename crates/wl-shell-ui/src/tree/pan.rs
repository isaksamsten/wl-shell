//! Panning sideways scroll areas (`ui.scroll{ horizontal = true }`): the
//! state and decisions of `TreeView`'s pans, kept apart from the
//! surfaces so they can be tested without a compositor.
//!
//! A left press in one (not on a slider, a toggle, an input, a link or a
//! node that drags out) becomes a pan once the pointer has moved
//! `PAN_START` more sideways than up or down: the press is then no
//! click, and the content follows the pointer. Moving up or down first
//! leaves the press alone. A touchpad's sideways scroll pans the area
//! under the pointer and keeps it until its fingers lift (`stop`, or
//! `PAN_IDLE` without scrolling).
//!
//! When a pan ends, the area glides on: a snapping one to a stop (a
//! child at its left edge), the nearest to where it was let go, one
//! stop on from where it started if it was flung (`FLING`), but never
//! further than one stop from there; one that doesn't snap coasts on a
//! little in the direction it was going.

/// How far a press moves sideways before it pans, logical pixels.
pub const PAN_START: f32 = 6.0;
/// A touchpad quiet this long has let go, seconds.
pub const PAN_IDLE: f64 = 0.12;
/// Faster than this when let go, a snapping area goes on to the next
/// stop: logical pixels a second.
const FLING: f32 = 300.0;
/// The velocity is measured over this much of the end of the pan,
/// seconds.
const SAMPLE_FOR: f64 = 0.1;
/// How far an area that doesn't snap coasts: its velocity times this.
const COAST: f32 = 0.25;

/// What pans an area.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Source {
    /// A left press at (`x`, `y`), at `at` (its offset then); `engaged`
    /// once it has moved far enough sideways.
    Pointer {
        x: f32,
        y: f32,
        at: f32,
        engaged: bool,
    },
    Touchpad,
}

/// A pan of one area.
#[derive(Clone, Debug, PartialEq)]
pub struct Pan {
    pub key: String,
    pub source: Source,
    /// Its offset when the pan started.
    pub from: f32,
    /// Its largest offset.
    pub max: f32,
    /// Its stops (`Hit::snaps`): empty if it doesn't snap.
    pub snaps: Vec<f32>,
    /// Its recent offsets, and when.
    samples: Vec<(f64, f32)>,
}

impl Pan {
    pub fn new(key: &str, source: Source, from: f32, max: f32, snaps: &[f32], now: f64) -> Self {
        Self {
            key: key.to_string(),
            source,
            from,
            max,
            snaps: snaps.to_vec(),
            samples: vec![(now, from)],
        }
    }

    pub fn engaged(&self) -> bool {
        !matches!(self.source, Source::Pointer { engaged: false, .. })
    }

    /// It is at offset `at` at `now`.
    pub fn moved(&mut self, now: f64, at: f32) {
        self.samples.push((now, at));
        let keep = (self.samples.iter()).position(|(t, _)| now - t <= SAMPLE_FOR * 2.0);
        if let Some(i) = keep
            .filter(|&i| i > 0)
            .map(|i| i.min(self.samples.len() - 2))
        {
            self.samples.drain(..i);
        }
    }

    /// When it last moved.
    pub fn last(&self) -> f64 {
        self.samples.last().map_or(0.0, |(t, _)| *t)
    }

    /// How fast it was moving at `now`, offset a second: over the last
    /// `SAMPLE_FOR` (0 if it has been still that long).
    pub fn velocity(&self, now: f64) -> f32 {
        let recent: Vec<&(f64, f32)> = (self.samples.iter())
            .filter(|(t, _)| now - t <= SAMPLE_FOR)
            .collect();
        match (recent.first(), recent.last()) {
            (Some((t0, a)), Some((t1, b))) if t1 - t0 > 1e-3 => (b - a) / (t1 - t0) as f32,
            _ => 0.0,
        }
    }

    /// Where it glides to, let go at offset `at` going `v`.
    pub fn target(&self, at: f32, v: f32) -> f32 {
        let at = at.clamp(0.0, self.max);
        if self.snaps.is_empty() {
            return (at + v * COAST).clamp(0.0, self.max);
        }
        let stops = stops(&self.snaps, self.max);
        let base = nearest(&stops, self.from);
        if v.abs() >= FLING {
            // Flung back past where it started: there.
            let ahead = snap_step(&self.snaps, base, self.max, v.signum() as i32);
            return match (at - base) * v.signum() >= -0.5 {
                true => ahead,
                false => base,
            };
        }
        let lo = snap_step(&self.snaps, base, self.max, -1);
        let hi = snap_step(&self.snaps, base, self.max, 1);
        nearest(&stops, at).clamp(lo, hi)
    }
}

/// Whether a press at (`x0`, `y0`), now at (`x`, `y`), pans: Some(true)
/// sideways, Some(false) up or down (it never will), None not yet.
pub fn engages(x0: f32, y0: f32, x: f32, y: f32) -> Option<bool> {
    let (dx, dy) = ((x - x0).abs(), (y - y0).abs());
    if dx >= PAN_START && dx > dy {
        Some(true)
    } else if dy >= PAN_START && dy >= dx {
        Some(false)
    } else {
        None
    }
}

/// A scroll area's stops: `snaps` (each child at its start), 0 and
/// `max`, in order, without near doubles.
fn stops(snaps: &[f32], max: f32) -> Vec<f32> {
    wl_shell_render::ui::layout::snap_stops(snaps, max)
}

/// The page (from 0) a snapping area with `snaps` and largest offset
/// `max` is on at offset `at`: its stop nearest there.
pub fn page(snaps: &[f32], max: f32, at: f32) -> usize {
    let stops = stops(snaps, max);
    (stops.iter().enumerate())
        .min_by(|(_, a), (_, b)| (*a - at).abs().total_cmp(&(*b - at).abs()))
        .map_or(0, |(i, _)| i)
}

/// The stop nearest `at`.
fn nearest(stops: &[f32], at: f32) -> f32 {
    (stops.iter().copied())
        .min_by(|a, b| (a - at).abs().total_cmp(&(b - at).abs()))
        .unwrap_or(0.0)
}

/// Snapping scroll area offset `at` moved `steps` stops along (back if
/// negative). The stops are `snaps` (each child at its start), 0 and
/// `max`.
pub fn snap_step(snaps: &[f32], at: f32, max: f32, steps: i32) -> f32 {
    let stops = stops(snaps, max);
    let mut at = at.clamp(0.0, max);
    for _ in 0..steps.unsigned_abs() {
        at = match steps > 0 {
            true => stops.iter().copied().find(|&s| s > at + 0.5).unwrap_or(max),
            false => stops
                .iter()
                .rev()
                .copied()
                .find(|&s| s < at - 0.5)
                .unwrap_or(0.0),
        };
    }
    at
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Three pages 100 wide: stops at 0, 100 and 200.
    fn pages(from: f32) -> Pan {
        Pan::new(
            "p",
            Source::Touchpad,
            from,
            200.0,
            &[0.0, 100.0, 200.0],
            0.0,
        )
    }

    #[test]
    fn a_press_pans_once_it_moves_sideways() {
        assert_eq!(engages(0.0, 0.0, 3.0, 1.0), None);
        assert_eq!(engages(0.0, 0.0, -7.0, 2.0), Some(true));
        assert_eq!(engages(0.0, 0.0, 4.0, 8.0), Some(false));
    }

    #[test]
    fn let_go_slowly_it_settles_on_the_nearest_page() {
        let p = pages(0.0);
        assert_eq!(p.target(40.0, 0.0), 0.0);
        assert_eq!(p.target(60.0, 0.0), 100.0);
        // Never more than a page from where it started.
        let p = pages(100.0);
        assert_eq!(p.target(200.0, 0.0), 200.0);
        let p = pages(0.0);
        assert_eq!(p.target(190.0, 0.0), 100.0);
    }

    #[test]
    fn flung_it_goes_a_page_on() {
        let p = pages(0.0);
        assert_eq!(p.target(20.0, 800.0), 100.0);
        // From the last page, no further.
        let p = pages(200.0);
        assert_eq!(p.target(200.0, 800.0), 200.0);
        assert_eq!(p.target(180.0, -800.0), 100.0);
        // Dragged back, then flung forward: back where it started.
        let p = pages(100.0);
        assert_eq!(p.target(60.0, 800.0), 100.0);
    }

    #[test]
    fn its_page_is_the_nearest_stop() {
        let snaps = [0.0, 100.0, 200.0];
        assert_eq!(page(&snaps, 200.0, 0.0), 0);
        assert_eq!(page(&snaps, 200.0, 140.0), 1);
        assert_eq!(page(&snaps, 200.0, 200.0), 2);
        // Children at 0, 100, 200, 300 with 250 shown: the last two
        // pages are one stop (max 150).
        assert_eq!(page(&[0.0, 100.0, 200.0, 300.0], 150.0, 150.0), 2);
        let stops = wl_shell_render::ui::layout::snap_stops(&snaps, 200.0);
        assert_eq!(
            wl_shell_render::ui::layout::snap_position(&stops, 150.0),
            1.5
        );
        assert_eq!(
            wl_shell_render::ui::layout::snap_position(&stops, 300.0),
            2.0
        );
    }

    #[test]
    fn without_snapping_it_coasts() {
        let p = Pan::new("p", Source::Touchpad, 0.0, 500.0, &[], 0.0);
        assert_eq!(p.target(100.0, 400.0), 200.0);
        assert_eq!(p.target(100.0, -1000.0), 0.0);
    }

    #[test]
    fn its_velocity_is_the_end_of_the_pan() {
        let mut p = pages(0.0);
        p.moved(0.30, 10.0);
        p.moved(0.32, 20.0);
        p.moved(0.34, 30.0);
        assert!(
            (p.velocity(0.34) - 500.0).abs() < 1.0,
            "{}",
            p.velocity(0.34)
        );
        // Held still before letting go: none.
        assert_eq!(p.velocity(0.6), 0.0);
    }

    #[test]
    fn snapping_steps_a_child_at_a_time() {
        // Children at 0, 100, 200, 300; 250 of 400 shown: max 150.
        let snaps = [0.0, 100.0, 200.0, 300.0];
        assert_eq!(snap_step(&snaps, 0.0, 150.0, 1), 100.0);
        assert_eq!(snap_step(&snaps, 100.0, 150.0, 1), 150.0);
        assert_eq!(snap_step(&snaps, 150.0, 150.0, 1), 150.0);
        assert_eq!(snap_step(&snaps, 150.0, 150.0, -1), 100.0);
        assert_eq!(snap_step(&snaps, 0.0, 150.0, 2), 150.0);
        // From between stops: to the next one either way.
        assert_eq!(snap_step(&snaps, 40.0, 150.0, 1), 100.0);
        assert_eq!(snap_step(&snaps, 40.0, 150.0, -1), 0.0);
        assert_eq!(snap_step(&snaps, 40.0, 150.0, 0), 40.0);
    }
}
