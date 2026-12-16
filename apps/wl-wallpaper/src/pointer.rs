//! The pointer over desktop widgets and items, without Wayland (tested):
//! which one an event is for, clicks outside their nodes, moving items,
//! and the wheel's steps.
//!
//! An event is for the widget or item under the pointer (the app finds
//! it: widgets over items, the topmost first), except while a button is
//! held: then it is for the one the button was pressed on, so a slider
//! dragged off its widget still follows, and its release ends there. A
//! press outside the nodes' handlers is a click for its `on_click` if
//! the button is released on the same one. The wheel outside them goes
//! to its `on_scroll` a step at a time: a wheel's notch, or
//! `WHEEL_SWIPE` of a touchpad's travel, along its main direction only.
//!
//! A left press on a movable item, where it may start a move, becomes a
//! move once the pointer goes `MOVE_START` from it: then its release is
//! no click. Until then, a release is a click, as without moving. While
//! it moves, the drop target its center is over (`target_at`) is held
//! hovered (`hold`), until the center leaves it or the move ends.

use smithay_client_toolkit::seat::pointer::AxisScroll;

/// A widget or an item: its output's key, its placement's name, and the
/// item's key (None: a widget).
pub type DeskId = (String, String, Option<String>);

/// A touchpad's travel that is one step of `on_scroll`, logical pixels.
const WHEEL_SWIPE: f64 = 50.0;

/// How far the pointer goes from a press on a movable item before it is
/// a move (as wl-note's `DRAG_START`), logical pixels.
pub const MOVE_START: f64 = 6.0;

pub const BTN_LEFT: u32 = 0x110;
pub const BTN_RIGHT: u32 = 0x111;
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

/// A held button: on which widget, which, and whether outside its
/// nodes; where it was pressed, whether that may start a move, and
/// whether it is one.
#[derive(Clone, Debug, PartialEq)]
struct Grab {
    desk: DeskId,
    button: u32,
    outside: bool,
    from: (f64, f64),
    movable: bool,
    moving: bool,
}

/// Where a move is: just started, or on, by (`dx`, `dy`) from the press.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Drag {
    Start(f64, f64),
    Step(f64, f64),
}

/// What a release was: a click outside the nodes (its button's name),
/// and whether it ended a move.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Released {
    pub click: Option<&'static str>,
    pub moved: bool,
}

#[derive(Debug, Default)]
pub struct Pointer {
    /// The widget events go to now.
    over: Option<DeskId>,
    grab: Option<Grab>,
    /// The wheel's travel over a widget not yet a step: sideways, and
    /// down (negative: the other way).
    wheel: Option<(DeskId, f64, f64)>,
    /// The drop target held hovered while an item moves over it.
    held: Option<DeskId>,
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

    /// `button` was pressed on `desk` at `at`, outside its nodes or not,
    /// where it may start a move (`movable`) or not. Another button held
    /// already keeps the grab.
    pub fn press(
        &mut self,
        desk: DeskId,
        button: u32,
        outside: bool,
        at: (f64, f64),
        movable: bool,
    ) {
        if self.grab.is_none() {
            self.grab = Some(Grab {
                desk,
                button,
                outside,
                from: at,
                movable: movable && button == BTN_LEFT,
                moving: false,
            });
        }
    }

    /// The pointer went to `at` with a button held: a move that starts
    /// (past `MOVE_START` from the press) or goes on, if the press may
    /// move its item.
    pub fn drag(&mut self, at: (f64, f64)) -> Option<Drag> {
        let g = self.grab.as_mut().filter(|g| g.movable)?;
        let (dx, dy) = (at.0 - g.from.0, at.1 - g.from.1);
        if g.moving {
            return Some(Drag::Step(dx, dy));
        }
        if dx.hypot(dy) < MOVE_START {
            return None;
        }
        g.moving = true;
        Some(Drag::Start(dx, dy))
    }

    /// The item being moved, if one is.
    pub fn moving(&self) -> Option<&DeskId> {
        (self.grab.as_ref()).filter(|g| g.moving).map(|g| &g.desk)
    }

    /// The move ends without a release (its item went, or its plugin
    /// reloaded): the button stays held, but moves nothing more.
    pub fn stop_move(&mut self) -> Option<DeskId> {
        let g = self.grab.as_mut().filter(|g| g.moving)?;
        g.movable = false;
        g.moving = false;
        g.outside = false;
        Some(g.desk.clone())
    }

    /// `button` was released over `under`: the button's name if that
    /// is a click on the widget outside its nodes (not after a move),
    /// and whether it ended a move. Releasing the button that grabbed
    /// lets go; `moved` then finds the widget under it.
    pub fn release(&mut self, button: u32, under: Option<&DeskId>) -> Released {
        let Some(g) = self.grab.take_if(|g| g.button == button) else {
            return Released::default();
        };
        let click = (g.outside && !g.moving && under == Some(&g.desk))
            .then(|| button_name(button))
            .flatten();
        Released {
            click,
            moved: g.moving,
        }
    }

    /// A moved item's center is over the drop target `target` now (None:
    /// none, or the move ended): the one to hold hovered from now, and
    /// the one to let go, where that changed.
    pub fn hold(&mut self, target: Option<DeskId>) -> (Option<DeskId>, Option<DeskId>) {
        if self.held == target {
            return (None, None);
        }
        let gone = std::mem::replace(&mut self.held, target.clone());
        (target, gone)
    }

    /// The pointer left the wallpaper: the widget it was over (its hover
    /// ends), whether a button was held on it (the press is off), and
    /// whether that moved an item (the move ends where it is).
    pub fn left(&mut self) -> Option<(DeskId, bool, bool)> {
        let grab = self.grab.take();
        let grabbed = grab.is_some();
        let moving = grab.is_some_and(|g| g.moving);
        self.wheel = None;
        self.over.take().map(|d| (d, grabbed, moving))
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

/// Which of `targets` (whether each is a widget, and where it is, in
/// stacking order) is at (`x`, `y`): widgets before items, the topmost
/// (the last) first. None: beside them all, so the compositor's.
pub fn pick(targets: &[(bool, crate::desktop::Rect)], x: f64, y: f64) -> Option<usize> {
    let hit = |k: &usize| {
        let r = targets[*k].1;
        x >= r.x && x < r.x + r.w && y >= r.y && y < r.y + r.h
    };
    let widgets = (0..targets.len()).rev().filter(|&k| targets[k].0).find(hit);
    widgets.or_else(|| {
        (0..targets.len())
            .rev()
            .filter(|&k| !targets[k].0)
            .find(hit)
    })
}

/// Which of `targets` (drop targets, where they are, in stacking order)
/// a moved item centered at (`x`, `y`) is over: the topmost.
pub fn target_at(targets: &[crate::desktop::Rect], (x, y): (f64, f64)) -> Option<usize> {
    (0..targets.len()).rev().find(|&k| {
        let r = targets[k];
        x >= r.x && x < r.x + r.w && y >= r.y && y < r.y + r.h
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::desktop::Rect;

    fn desk(name: &str) -> DeskId {
        ("DP-1".into(), name.into(), None)
    }

    fn item(key: &str) -> DeskId {
        ("DP-1".into(), "notes".into(), Some(key.into()))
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

    fn click(name: &'static str) -> Released {
        Released {
            click: Some(name),
            moved: false,
        }
    }

    const NONE: Released = Released {
        click: None,
        moved: false,
    };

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
    fn widgets_over_items_and_empty_area_falls_through() {
        let sheet = Rect::new(100.0, 100.0, 200.0, 200.0);
        let other = Rect::new(150.0, 150.0, 200.0, 200.0);
        let clock = Rect::new(250.0, 250.0, 100.0, 50.0);
        // Items in list order, then the widgets: the clock is over both,
        // though the items come first.
        let targets = [(false, sheet), (false, other), (true, clock)];
        assert_eq!(pick(&targets, 260.0, 260.0), Some(2));
        // The later item is over the earlier one.
        assert_eq!(pick(&targets, 160.0, 160.0), Some(1));
        assert_eq!(pick(&targets, 110.0, 110.0), Some(0));
        // Between them, in the area: nobody's.
        assert_eq!(pick(&targets, 50.0, 400.0), None);
        // A widget before the items in the list is still over them.
        let targets = [(true, clock), (false, other)];
        assert_eq!(pick(&targets, 260.0, 260.0), Some(0));
    }

    #[test]
    fn a_held_button_keeps_the_widget() {
        let mut p = Pointer::default();
        p.moved(Some(desk("a")));
        p.press(desk("a"), BTN_LEFT, false, (0.0, 0.0), false);
        // Dragged off it, and over another: still a's.
        assert_eq!(p.moved(None), (Some(desk("a")), None));
        assert_eq!(p.moved(Some(desk("b"))), (Some(desk("a")), None));
        // Another button changes nothing; its release neither.
        p.press(desk("b"), BTN_RIGHT, true, (0.0, 0.0), false);
        assert_eq!(p.release(BTN_RIGHT, Some(&desk("b"))), NONE);
        assert_eq!(p.moved(Some(desk("b"))), (Some(desk("a")), None));
        // On a node: no click; released, the widget under it has it.
        assert_eq!(p.release(BTN_LEFT, Some(&desk("b"))), NONE);
        assert_eq!(p.moved(Some(desk("b"))), (Some(desk("b")), Some(desk("a"))));
    }

    #[test]
    fn clicks_outside_nodes() {
        let mut p = Pointer::default();
        let at = (0.0, 0.0);
        p.moved(Some(desk("a")));
        p.press(desk("a"), BTN_RIGHT, true, at, false);
        assert_eq!(p.release(BTN_RIGHT, Some(&desk("a"))), click("right"));
        p.press(desk("a"), BTN_MIDDLE, true, at, false);
        assert_eq!(p.release(BTN_MIDDLE, Some(&desk("a"))), click("middle"));
        // Released elsewhere: no click.
        p.press(desk("a"), BTN_LEFT, true, at, false);
        assert_eq!(p.release(BTN_LEFT, None), NONE);
        p.press(desk("a"), BTN_LEFT, true, at, false);
        assert_eq!(p.release(BTN_LEFT, Some(&desk("b"))), NONE);
        // Some other button: no name.
        p.press(desk("a"), 0x113, true, at, false);
        assert_eq!(p.release(0x113, Some(&desk("a"))), NONE);
    }

    #[test]
    fn a_press_under_the_threshold_is_a_click() {
        let mut p = Pointer::default();
        p.moved(Some(item("a")));
        p.press(item("a"), BTN_LEFT, true, (100.0, 100.0), true);
        assert_eq!(p.drag((103.0, 104.0)), None);
        assert_eq!(p.moving(), None);
        assert_eq!(p.release(BTN_LEFT, Some(&item("a"))), click("left"));
    }

    #[test]
    fn over_it_a_move_and_no_click() {
        let mut p = Pointer::default();
        p.moved(Some(item("a")));
        p.press(item("a"), BTN_LEFT, true, (100.0, 100.0), true);
        assert_eq!(p.drag((104.0, 105.0)), Some(Drag::Start(4.0, 5.0)));
        assert_eq!(p.moving(), Some(&item("a")));
        // Back near where it started: still a move.
        assert_eq!(p.drag((101.0, 100.0)), Some(Drag::Step(1.0, 0.0)));
        // Over another item meanwhile: still a's.
        assert_eq!(p.moved(Some(item("b"))), (Some(item("a")), None));
        assert_eq!(
            p.release(BTN_LEFT, Some(&item("a"))),
            Released {
                click: None,
                moved: true
            }
        );
        assert_eq!(p.moving(), None);
    }

    #[test]
    fn presses_that_never_move() {
        let mut p = Pointer::default();
        // On a slider or a button (the app says it can't move from
        // there): dragging is the node's.
        p.press(item("a"), BTN_LEFT, false, (0.0, 0.0), false);
        assert_eq!(p.drag((50.0, 0.0)), None);
        assert_eq!(p.release(BTN_LEFT, Some(&item("a"))), NONE);
        // Nor does another button move a movable item.
        p.press(item("a"), BTN_RIGHT, true, (0.0, 0.0), true);
        assert_eq!(p.drag((50.0, 0.0)), None);
        assert_eq!(p.release(BTN_RIGHT, Some(&item("a"))), click("right"));
    }

    #[test]
    fn a_held_move_off_the_output() {
        let mut p = Pointer::default();
        p.moved(Some(item("a")));
        p.press(item("a"), BTN_LEFT, true, (10.0, 10.0), true);
        p.drag((30.0, 10.0));
        // The pointer is past the output's edge: the motion still comes
        // (the press's grab), and the move goes on; the app keeps the
        // item in its area.
        assert_eq!(p.moved(None), (Some(item("a")), None));
        assert_eq!(p.drag((-200.0, -50.0)), Some(Drag::Step(-210.0, -60.0)));
        assert!(p.release(BTN_LEFT, None).moved);
    }

    #[test]
    fn a_move_stopped_without_a_release() {
        let mut p = Pointer::default();
        p.moved(Some(item("a")));
        p.press(item("a"), BTN_LEFT, true, (0.0, 0.0), true);
        p.drag((20.0, 0.0));
        assert_eq!(p.stop_move(), Some(item("a")));
        assert_eq!(p.drag((40.0, 0.0)), None);
        // Its release is neither a click nor the end of a move.
        assert_eq!(p.release(BTN_LEFT, Some(&item("a"))), NONE);
        // The compositor took the grab mid-move: it ends there.
        p.moved(Some(item("a")));
        p.press(item("a"), BTN_LEFT, true, (0.0, 0.0), true);
        p.drag((20.0, 0.0));
        assert_eq!(p.left(), Some((item("a"), true, true)));
    }

    #[test]
    fn a_target_is_held_while_a_moved_item_is_over_it() {
        let pin = Rect::new(0.0, 0.0, 100.0, 100.0);
        let folder = Rect::new(50.0, 50.0, 80.0, 80.0);
        let targets = [pin, folder];
        // The topmost under the center; none beside them.
        assert_eq!(target_at(&targets, (20.0, 20.0)), Some(0));
        assert_eq!(target_at(&targets, (60.0, 60.0)), Some(1));
        assert_eq!(target_at(&targets, (300.0, 20.0)), None);
        let mut p = Pointer::default();
        assert_eq!(p.hold(Some(item("pin"))), (Some(item("pin")), None));
        // Still over it: nothing changes.
        assert_eq!(p.hold(Some(item("pin"))), (None, None));
        // On to another: that one is held, the first let go.
        assert_eq!(
            p.hold(Some(item("folder"))),
            (Some(item("folder")), Some(item("pin")))
        );
        // Off it (or the move ends): let go.
        assert_eq!(p.hold(None), (None, Some(item("folder"))));
        assert_eq!(p.hold(None), (None, None));
    }

    #[test]
    fn leaving_lets_go() {
        let mut p = Pointer::default();
        assert_eq!(p.left(), None);
        p.moved(Some(desk("a")));
        p.press(desk("a"), BTN_LEFT, false, (0.0, 0.0), false);
        assert_eq!(p.left(), Some((desk("a"), true, false)));
        assert_eq!(p.moved(Some(desk("b"))), (Some(desk("b")), None));
        assert_eq!(p.left(), Some((desk("b"), false, false)));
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
