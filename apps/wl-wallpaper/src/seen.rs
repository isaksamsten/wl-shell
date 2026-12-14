//! Whether a desktop widget is seen, from its frame callbacks, without
//! Wayland (tested).
//!
//! The compositor is assumed to stop sending frame callbacks to a
//! surface nobody sees (covered by a window, an output off), as the
//! protocol allows. A widget asks for one with every present (a new
//! tree, a moving frame); if it hasn't come `HIDDEN_AFTER` after it was
//! asked for, the widget is hidden, and seen again once it comes. One
//! timer checks, set only while a callback is awaited and none is set,
//! so an animation playing at 60 frames a second sets one every
//! `HIDDEN_AFTER`, and a hidden widget none after the one that found it
//! hidden.

use std::time::{Duration, Instant};

/// How long a frame callback may take before its widget is hidden.
pub const HIDDEN_AFTER: Duration = Duration::from_secs(2);

#[derive(Debug, Default)]
pub struct Seen {
    /// Since when it waits for a frame callback.
    since: Option<Instant>,
    /// The check's timer is set.
    armed: bool,
    hidden: bool,
}

impl Seen {
    pub fn hidden(&self) -> bool {
        self.hidden
    }

    /// It asked for a frame callback at `now` (one it waited for already
    /// still counts from then). The check's timer to set, if none is.
    pub fn asked(&mut self, now: Instant) -> Option<Duration> {
        self.since.get_or_insert(now);
        if self.armed || self.hidden {
            return None;
        }
        self.armed = true;
        Some(HIDDEN_AFTER)
    }

    /// The frame callback came: true if it was hidden till now.
    pub fn shown(&mut self) -> bool {
        self.since = None;
        std::mem::take(&mut self.hidden)
    }

    /// It won't be seen until a frame callback says so (its surface is
    /// taken off the screen): true if it was seen till now.
    pub fn hide(&mut self) -> bool {
        self.since = None;
        !std::mem::replace(&mut self.hidden, true)
    }

    /// The callback it waited for won't come (its surface went): it
    /// waits for none.
    pub fn forget(&mut self) {
        self.since = None;
    }

    /// The check's timer, at `now`: whether it is hidden from now on, and
    /// when to check again (a callback asked for since is awaited).
    pub fn check(&mut self, now: Instant) -> (bool, Option<Duration>) {
        self.armed = false;
        match self.since {
            Some(since) if now >= since + HIDDEN_AFTER => {
                let became = !self.hidden;
                self.hidden = true;
                (became, None)
            }
            Some(since) if !self.hidden => {
                self.armed = true;
                (false, Some(since + HIDDEN_AFTER - now))
            }
            _ => (false, None),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: Duration = Duration::from_millis(1);

    #[test]
    fn a_still_widget_seen_sets_one_timer() {
        let t0 = Instant::now();
        let mut s = Seen::default();
        assert_eq!(s.asked(t0), Some(HIDDEN_AFTER));
        assert!(!s.shown());
        assert_eq!(s.check(t0 + HIDDEN_AFTER), (false, None));
        assert!(!s.hidden());
    }

    #[test]
    fn an_animation_seen_checks_every_two_seconds() {
        let t0 = Instant::now();
        let mut s = Seen::default();
        assert_eq!(s.asked(t0), Some(HIDDEN_AFTER));
        // Frames, 60 a second: no more timers.
        let mut t = t0;
        while t < t0 + HIDDEN_AFTER {
            assert!(!s.shown());
            t += 16 * MS;
            assert_eq!(s.asked(t), None);
        }
        // The check: the last frame asked for is recent; again from it.
        let (hidden, again) = s.check(t0 + HIDDEN_AFTER);
        assert!(!hidden);
        assert_eq!(again, Some(t + HIDDEN_AFTER - (t0 + HIDDEN_AFTER)));
    }

    #[test]
    fn covered_it_is_hidden_once_then_seen_again() {
        let t0 = Instant::now();
        let mut s = Seen::default();
        s.asked(t0);
        // No callback: hidden, and no more timers.
        assert_eq!(s.check(t0 + HIDDEN_AFTER + MS), (true, None));
        assert!(s.hidden());
        assert_eq!(s.asked(t0 + 3 * HIDDEN_AFTER), None);
        // Uncovered: the callback comes.
        assert!(s.shown());
        assert!(!s.hidden() && !s.shown());
        assert_eq!(s.asked(t0 + 4 * HIDDEN_AFTER), Some(HIDDEN_AFTER));
    }

    #[test]
    fn a_callback_that_wont_come_doesnt_hide_it() {
        let t0 = Instant::now();
        let mut s = Seen::default();
        s.asked(t0);
        s.forget();
        assert_eq!(s.check(t0 + HIDDEN_AFTER), (false, None));
        assert!(!s.hidden());
    }
}
