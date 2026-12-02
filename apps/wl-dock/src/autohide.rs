//! Autohide: when a dock slides off its edge and comes back, and how far
//! it slides. Pure, unit tested.
//!
//! A dock with `autohide` is shown while the pointer is on it or a strip
//! or menu of it is open (`held`). Hidden, its input region is a thin
//! band along its edge (`autohide-trigger`): the pointer resting there
//! for `reveal-delay` brings it back. Shown, it hides `hide-delay` after
//! the pointer leaves, once nothing holds it. Without autohide it is
//! always shown. In `dodge` mode, it is also shown while no window
//! overlaps it (`covered`, from `window-event-stream`), and hides only
//! once one does.
//! The view keeps one timer for the change `next` asks for and applies
//! it when it fires.

use std::time::Duration;

use wl_shell_render::shadow;
use wl_shell_ui::Rect;

use crate::config::Position;
use crate::layout::Metrics;

/// A dock's autohide settings.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Settings {
    pub enabled: bool,
    /// Only hide while a window overlaps the dock.
    pub dodge: bool,
    pub reveal_delay: Duration,
    pub hide_delay: Duration,
    /// The trigger band's thickness while hidden, logical pixels.
    pub trigger: f64,
}

/// Where a dock that is `shown` (or hidden) is headed, with the pointer
/// on it or not, a popup holding it open or not, and a window covering
/// its resting place or not (true when unknown): Some(shown, after), or
/// None to stay as it is.
pub fn next(
    s: &Settings,
    shown: bool,
    pointer_in: bool,
    held: bool,
    covered: bool,
) -> Option<(bool, Duration)> {
    let want = !s.enabled || pointer_in || held || (s.dodge && !covered);
    if want == shown {
        return None;
    }
    let delay = match (s.enabled, want) {
        // Turned off: back at once.
        (false, _) => Duration::ZERO,
        (true, true) => s.reveal_delay,
        (true, false) => s.hide_delay,
    };
    Some((want, delay))
}

/// How far the panel's shadow reaches past it.
pub fn shadow_reach(s: Option<&shadow::Settings>) -> f64 {
    s.map_or(0.0, |s| {
        let offset = s.offset.0.abs().max(s.offset.1.abs()) as f64;
        1.5 * s.softness.max(0.0) + s.spread.max(0) as f64 + offset
    })
}

/// How far the resting dock reaches from its edge, with the panel's
/// shadow reaching `shadow` past the panel: sliding it this far takes it
/// off the output.
pub fn reach(m: &Metrics, shadow: f64) -> f64 {
    (m.panel_v() + m.panel() + shadow).max(m.icon_v() + m.icon + m.icon_shadow)
}

/// How far toward its edge a dock `shown` (0: hidden, 1: shown) is slid,
/// for a dock that reaches `reach` from it.
pub fn slide(shown: f64, reach: f64) -> f64 {
    (1.0 - shown.clamp(0.0, 1.0)) * reach
}

/// The output rect of `r` on a dock surface `surface` (w, h) big, on the
/// `position` edge of an `output` (w, h) big. The surface spans the
/// output along its edge, starting at its corner; other layer surfaces'
/// exclusive zones may move it, which this doesn't know of.
pub fn on_output(r: Rect, position: Position, surface: (f64, f64), output: (f64, f64)) -> Rect {
    let (dx, dy) = match position {
        Position::Bottom => (0.0, output.1 - surface.1),
        Position::Left => (0.0, 0.0),
        Position::Right => (output.0 - surface.0, 0.0),
    };
    Rect::new(r.x + dx, r.y + dy, r.w, r.h)
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: Duration = Duration::from_millis(1);

    fn on() -> Settings {
        Settings {
            enabled: true,
            dodge: false,
            reveal_delay: 150 * MS,
            hide_delay: 500 * MS,
            trigger: 2.0,
        }
    }

    /// Plain autohide ignores what covers the dock.
    fn plain(s: &Settings, shown: bool, pointer_in: bool, held: bool) -> Option<(bool, Duration)> {
        let a = next(s, shown, pointer_in, held, false);
        assert_eq!(a, next(s, shown, pointer_in, held, true));
        a
    }

    #[test]
    fn without_autohide_the_dock_stays() {
        let s = Settings {
            enabled: false,
            ..on()
        };
        for (pointer_in, held) in [(false, false), (true, false), (false, true)] {
            assert_eq!(plain(&s, true, pointer_in, held), None);
            // Turned off while hidden: back at once.
            assert_eq!(
                plain(&s, false, pointer_in, held),
                Some((true, Duration::ZERO))
            );
        }
    }

    #[test]
    fn the_pointer_on_the_edge_reveals_after_the_delay() {
        assert_eq!(plain(&on(), false, true, false), Some((true, 150 * MS)));
        // Leaving first: it stays hidden.
        assert_eq!(plain(&on(), false, false, false), None);
    }

    #[test]
    fn leaving_hides_after_the_delay() {
        assert_eq!(plain(&on(), true, false, false), Some((false, 500 * MS)));
        assert_eq!(plain(&on(), true, true, false), None);
    }

    #[test]
    fn popups_hold_the_dock() {
        assert_eq!(plain(&on(), true, false, true), None);
        assert_eq!(plain(&on(), false, false, true), Some((true, 150 * MS)));
    }

    #[test]
    fn dodge_hides_only_under_a_window() {
        let s = Settings {
            dodge: true,
            ..on()
        };
        // Uncovered: it stays, or comes back, without the pointer.
        assert_eq!(next(&s, true, false, false, false), None);
        assert_eq!(next(&s, false, false, false, false), Some((true, 150 * MS)));
        // A window moves over it: it hides after the delay.
        assert_eq!(next(&s, true, false, false, true), Some((false, 500 * MS)));
        // But not under the pointer or while held; revealed, it stays.
        assert_eq!(next(&s, true, true, false, true), None);
        assert_eq!(next(&s, true, false, true, true), None);
        assert_eq!(next(&s, false, true, false, true), Some((true, 150 * MS)));
        // Turned off, dodging doesn't matter.
        let off = Settings {
            enabled: false,
            ..s
        };
        assert_eq!(next(&off, true, false, false, true), None);
    }

    #[test]
    fn slides_the_whole_reach() {
        assert_eq!(slide(1.0, 80.0), 0.0);
        assert_eq!(slide(0.0, 80.0), 80.0);
        assert_eq!(slide(0.25, 80.0), 60.0);
        // Overshooting springs don't push it off its rest or past hidden.
        assert_eq!(slide(1.1, 80.0), 0.0);
        assert_eq!(slide(-0.1, 80.0), 80.0);
    }

    #[test]
    fn reach_covers_the_panel_and_its_shadow() {
        let m = Metrics {
            icon: 48.0,
            padding: 6.0,
            margin: 6.0,
            magnification: 2.0,
            label: 30.0,
            icon_shadow: 11.0,
        };
        // The icon's shadow reaches past the panel without a panel shadow.
        assert_eq!(reach(&m, 0.0), 12.0 + 48.0 + 11.0);
        let s = shadow::Settings {
            color: 0x00000066,
            softness: 24.0,
            spread: 0,
            offset: (0, 4),
        };
        assert_eq!(shadow_reach(Some(&s)), 40.0);
        assert_eq!(reach(&m, shadow_reach(Some(&s))), 6.0 + 60.0 + 40.0);
        assert_eq!(shadow_reach(None), 0.0);
    }

    #[test]
    fn surfaces_sit_on_their_edge() {
        let r = Rect::new(10.0, 20.0, 30.0, 40.0);
        let output = (1920.0, 1080.0);
        assert_eq!(
            on_output(r, Position::Bottom, (1920.0, 150.0), output),
            Rect::new(10.0, 950.0, 30.0, 40.0)
        );
        assert_eq!(on_output(r, Position::Left, (150.0, 1080.0), output), r);
        assert_eq!(
            on_output(r, Position::Right, (150.0, 1080.0), output),
            Rect::new(1780.0, 20.0, 30.0, 40.0)
        );
    }
}
