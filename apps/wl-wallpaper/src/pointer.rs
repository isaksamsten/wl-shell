//! The pointer over desktop widgets, without Wayland (tested): which
//! widget an event is for, clicks outside the widgets' nodes, and the
//! wheel's steps.
//!
//! An event is for the widget under the pointer, except while a button
//! is held: then it is for the widget the button was pressed on, so a
//! slider dragged off its widget still follows, and its release ends
//! there. A press outside the widget's nodes is a click for its
//! `on_click` if the button is released on the same widget. The wheel
//! outside them goes to its `on_scroll` a step at a time: a wheel's
//! notch, or `WHEEL_SWIPE` of a touchpad's travel, along its main
//! direction only.

use smithay_client_toolkit::seat::pointer::AxisScroll;

/// A widget: its output's key and its placement's name.
pub type DeskId = (String, String);

/// A touchpad's travel that is one step of `on_scroll`, logical pixels.
const WHEEL_SWIPE: f64 = 50.0;

pub const BTN_LEFT: u32 = 0x110;
const BTN_RIGHT: u32 = 0x111;
const BTN_MIDDLE: u32 = 0x112;

/// A button's name for `on_click`; None for the others.
pub fn button_name(button: u32) -> Option<&'static str> {
    match button {
        BTN_LEFT => Some("left"),
        BTN_MIDDLE => Some("middle"),
        BTN_RIGHT => Some("right"),
        _ => None,
    }
}

/// A held button: on which widget, which, and whether outside its nodes.
#[derive(Clone, Debug, PartialEq)]
struct Grab {
    desk: DeskId,
    button: u32,
    outside: bool,
}

#[derive(Debug, Default)]
pub struct Pointer {
    /// The widget events go to now.
    over: Option<DeskId>,
    grab: Option<Grab>,
    /// The wheel's travel over a widget not yet a step: sideways, and
    /// down (negative: the other way).
    wheel: Option<(DeskId, f64, f64)>,
}

impl Pointer {
    /// The pointer is over `under` (None: no widget). Who the event is
    /// for (the grabbing widget, if a button is held), and the widget it
    /// was for before, if that is another (its hover ends).
    pub fn moved(&mut self, under: Option<DeskId>) -> (Option<DeskId>, Option<DeskId>) {
        let target = match &self.grab {
            Some(g) => Some(g.desk.clone()),
            None => under,
        };
        let left = match self.over == target {
            true => None,
            false => std::mem::replace(&mut self.over, target.clone()),
        };
        (target, left)
    }

    /// `button` was pressed on `desk`, outside its nodes or not. Another
    /// button held already keeps the grab.
    pub fn press(&mut self, desk: DeskId, button: u32, outside: bool) {
        if self.grab.is_none() {
            self.grab = Some(Grab {
                desk,
                button,
                outside,
            });
        }
    }

    /// `button` was released over `under`: the button's name if that
    /// is a click on the widget outside its nodes. Releasing the button
    /// that grabbed lets go; `moved` then finds the widget under it.
    pub fn release(&mut self, button: u32, under: Option<&DeskId>) -> Option<&'static str> {
        let g = self.grab.take_if(|g| g.button == button)?;
        (g.outside && under == Some(&g.desk))
            .then(|| button_name(button))
            .flatten()
    }

    /// The pointer left the wallpaper: the widget it was over (its hover
    /// ends) and whether a button was held on it (the press is off).
    pub fn left(&mut self) -> Option<(DeskId, bool)> {
        let grabbed = self.grab.take().is_some();
        self.wheel = None;
        self.over.take().map(|d| (d, grabbed))
    }

    /// The wheel over `desk`, outside its nodes: the steps it makes
    /// (`"up"`, `"down"`, `"left"`, `"right"`).
    pub fn wheel(
        &mut self,
        desk: &DeskId,
        horizontal: &AxisScroll,
        vertical: &AxisScroll,
    ) -> Vec<&'static str> {
        let steps = |a: &AxisScroll| match (a.value120, a.discrete) {
            (0, 0) => a.absolute / WHEEL_SWIPE,
            (0, d) => d as f64,
            (v, _) => v as f64 / 120.0,
        };
        let (mut sx, mut sy) = (steps(horizontal), steps(vertical));
        // A touchpad is never quite straight: only its main direction
        // counts.
        if sx.abs() < sy.abs() {
            sx = 0.0;
        } else {
            sy = 0.0;
        }
        let (mut tx, mut ty) = match self.wheel.take() {
            Some((d, tx, ty)) if d == *desk => (tx, ty),
            _ => (0.0, 0.0),
        };
        // Turning around starts over.
        let add = |total: &mut f64, steps: f64| {
            if *total * steps < 0.0 {
                *total = 0.0;
            }
            *total += steps;
        };
        add(&mut tx, sx);
        add(&mut ty, sy);
        let fire = |total: &mut f64, ahead: &'static str, back: &'static str| {
            let mut dirs = Vec::new();
            while total.abs() >= 1.0 - 1e-6 {
                dirs.push(if *total > 0.0 { ahead } else { back });
                *total -= total.signum();
            }
            dirs
        };
        let mut dirs = fire(&mut tx, "right", "left");
        dirs.extend(fire(&mut ty, "down", "up"));
        // A touchpad's lift ends its travel.
        if horizontal.stop || vertical.stop {
            (tx, ty) = (0.0, 0.0);
        }
        self.wheel = Some((desk.clone(), tx, ty));
        dirs
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn desk(name: &str) -> DeskId {
        ("DP-1".into(), name.into())
    }

    fn axis(absolute: f64, discrete: i32) -> AxisScroll {
        AxisScroll {
            absolute,
            discrete,
            value120: discrete * 120,
            ..Default::default()
        }
    }

    fn swipe(absolute: f64) -> AxisScroll {
        AxisScroll {
            absolute,
            ..Default::default()
        }
    }

    #[test]
    fn hover_moves_between_widgets() {
        let mut p = Pointer::default();
        assert_eq!(p.moved(Some(desk("a"))), (Some(desk("a")), None));
        assert_eq!(p.moved(Some(desk("a"))), (Some(desk("a")), None));
        assert_eq!(p.moved(Some(desk("b"))), (Some(desk("b")), Some(desk("a"))));
        // Beside them: nobody's, and b's hover ends.
        assert_eq!(p.moved(None), (None, Some(desk("b"))));
        assert_eq!(p.moved(None), (None, None));
    }

    #[test]
    fn a_held_button_keeps_the_widget() {
        let mut p = Pointer::default();
        p.moved(Some(desk("a")));
        p.press(desk("a"), BTN_LEFT, false);
        // Dragged off it, and over another: still a's.
        assert_eq!(p.moved(None), (Some(desk("a")), None));
        assert_eq!(p.moved(Some(desk("b"))), (Some(desk("a")), None));
        // Another button changes nothing; its release neither.
        p.press(desk("b"), BTN_RIGHT, true);
        assert_eq!(p.release(BTN_RIGHT, Some(&desk("b"))), None);
        assert_eq!(p.moved(Some(desk("b"))), (Some(desk("a")), None));
        // On a node: no click; released, the widget under it has it.
        assert_eq!(p.release(BTN_LEFT, Some(&desk("b"))), None);
        assert_eq!(p.moved(Some(desk("b"))), (Some(desk("b")), Some(desk("a"))));
    }

    #[test]
    fn clicks_outside_nodes() {
        let mut p = Pointer::default();
        p.moved(Some(desk("a")));
        p.press(desk("a"), BTN_RIGHT, true);
        assert_eq!(p.release(BTN_RIGHT, Some(&desk("a"))), Some("right"));
        p.press(desk("a"), BTN_MIDDLE, true);
        assert_eq!(p.release(BTN_MIDDLE, Some(&desk("a"))), Some("middle"));
        // Released elsewhere: no click.
        p.press(desk("a"), BTN_LEFT, true);
        assert_eq!(p.release(BTN_LEFT, None), None);
        p.press(desk("a"), BTN_LEFT, true);
        assert_eq!(p.release(BTN_LEFT, Some(&desk("b"))), None);
        // Some other button: no name.
        p.press(desk("a"), 0x113, true);
        assert_eq!(p.release(0x113, Some(&desk("a"))), None);
    }

    #[test]
    fn leaving_lets_go() {
        let mut p = Pointer::default();
        assert_eq!(p.left(), None);
        p.moved(Some(desk("a")));
        p.press(desk("a"), BTN_LEFT, false);
        assert_eq!(p.left(), Some((desk("a"), true)));
        assert_eq!(p.moved(Some(desk("b"))), (Some(desk("b")), None));
        assert_eq!(p.left(), Some((desk("b"), false)));
    }

    #[test]
    fn the_wheel_steps() {
        let mut p = Pointer::default();
        let none = AxisScroll::default();
        let a = desk("a");
        assert_eq!(p.wheel(&a, &none, &axis(15.0, 1)), ["down"]);
        assert_eq!(p.wheel(&a, &none, &axis(-30.0, -2)), ["up", "up"]);
        assert_eq!(p.wheel(&a, &axis(15.0, 1), &none), ["right"]);
        // A touchpad: WHEEL_SWIPE a step, along its main direction.
        assert!(p.wheel(&a, &swipe(3.0), &swipe(30.0)).is_empty());
        assert_eq!(p.wheel(&a, &swipe(-4.0), &swipe(30.0)), ["down"]);
        // Turning around starts over.
        assert!(p.wheel(&a, &none, &swipe(-40.0)).is_empty());
        assert_eq!(p.wheel(&a, &none, &swipe(-10.0)), ["up"]);
        // Another widget starts over too.
        assert!(p.wheel(&a, &none, &swipe(40.0)).is_empty());
        assert!(p.wheel(&desk("b"), &none, &swipe(40.0)).is_empty());
        // A lift ends the travel.
        let lift = AxisScroll {
            stop: true,
            ..Default::default()
        };
        assert!(p.wheel(&desk("b"), &none, &swipe(5.0)).is_empty());
        p.wheel(&desk("b"), &none, &lift);
        assert!(p.wheel(&desk("b"), &none, &swipe(45.0)).is_empty());
    }
}
