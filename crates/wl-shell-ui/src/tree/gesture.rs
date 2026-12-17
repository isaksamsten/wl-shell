//! What turns a tree's flips over and back, and when a press drags a
//! node out: the state and decisions of `TreeView`'s gestures, kept
//! apart from the surfaces so they can be tested without a compositor.
//!
//! A flip (`ui.flip`) turns over on a right press on it (the innermost
//! one under the pointer; on its back, it turns back), on a click on a
//! button with `flip = true` in it, and from the plugin when its
//! `flipped` changes. A click on another button on its back turns it
//! back unless that button says `flip = false`. Only one is on its back
//! at a time: turning one over turns the others back (not the ones it is
//! in). A flip on its back turns back once the pointer has been off it
//! for `FLIP_GRACE`, and all of them on Escape.
//!
//! A turn takes `FLIP_TIME`, eased in and out; with animations off it is
//! done at once. Its state is kept by the flip's key, so a new tree
//! keeps each flip's side; a flip whose key is gone is forgotten, and a
//! new one starts on its front (on its back if it says `flipped = true`).

use wl_shell_render::ui::{self, Easing, Kind};

/// How long a flip takes to turn over, seconds.
pub const FLIP_TIME: f64 = 0.24;
/// How long the pointer may be off a flip's back before it turns back,
/// seconds.
pub const FLIP_GRACE: f64 = 0.4;
/// The most time one step of a turn covers, seconds: a late tick slows
/// it rather than skipping it.
const MAX_STEP: f64 = 0.05;
/// The most frames a second a turn asks for.
const FPS: f64 = 60.0;

/// One flip's state.
#[derive(Clone, Debug, PartialEq)]
struct Flip {
    key: String,
    /// It is turning to (or on) its back.
    back: bool,
    /// How far it has turned, linear in time: 0 its front, 1 its back.
    progress: f64,
    /// When `progress` last moved.
    last: f64,
    /// Its `flipped` in the last tree.
    given: Option<bool>,
    /// When it turns back for the pointer being off it.
    leave_at: Option<f64>,
}

impl Flip {
    fn target(&self) -> f64 {
        if self.back { 1.0 } else { 0.0 }
    }

    fn moving(&self) -> bool {
        self.progress != self.target()
    }
}

/// A turn: the flip's key, and whether it turned to its back.
pub type Turn = (String, bool);

/// The flips of a tree, by key.
#[derive(Clone, Debug, Default)]
pub struct Flips {
    list: Vec<Flip>,
    /// Turns take `FLIP_TIME` (else they are done at once).
    animate: bool,
}

impl Flips {
    pub fn new(animate: bool) -> Self {
        Flips {
            list: Vec::new(),
            animate,
        }
    }

    /// Turns take time, or not: off, the turning ones are done at once.
    pub fn set_animations(&mut self, on: bool) {
        self.animate = on;
        if !on {
            for f in &mut self.list {
                f.progress = f.target();
            }
        }
    }

    /// The flips of a new `tree`: the ones still there keep their side,
    /// unless their `flipped` changed; new ones start on their front, or
    /// on their back if they say so. The turns `flipped` made.
    pub fn sync(&mut self, tree: &ui::Node, now: f64) -> Vec<Turn> {
        let mut list = Vec::new();
        let mut asked = Vec::new();
        for n in tree.walk() {
            let (Kind::Flip { flipped }, Some(key)) = (&n.kind, &n.key) else {
                continue;
            };
            if list.iter().any(|f: &Flip| &f.key == key) {
                continue;
            }
            match self.list.iter().position(|f| &f.key == key) {
                Some(i) => {
                    let mut f = self.list.swap_remove(i);
                    if *flipped != f.given
                        && let Some(back) = *flipped
                    {
                        asked.push((key.clone(), back));
                    }
                    f.given = *flipped;
                    list.push(f);
                }
                None => {
                    let back = *flipped == Some(true);
                    list.push(Flip {
                        key: key.clone(),
                        back,
                        progress: if back { 1.0 } else { 0.0 },
                        last: now,
                        given: *flipped,
                        leave_at: None,
                    });
                }
            }
        }
        self.list = list;
        let mut turned = Vec::new();
        for (key, back) in asked {
            turned.extend(self.turn(&key, back, tree, now));
        }
        turned
    }

    /// Whether flip `key` is on (or turning to) its back.
    pub fn back(&self, key: &str) -> bool {
        self.list.iter().any(|f| f.key == key && f.back)
    }

    /// Whether any is on (or turning to) its back.
    pub fn any_back(&self) -> bool {
        self.list.iter().any(|f| f.back)
    }

    /// Turn flip `key` (of `tree`) to its back or its front; to its
    /// back, every other one but those it is in turns back. The turns
    /// made.
    pub fn turn(&mut self, key: &str, back: bool, tree: &ui::Node, now: f64) -> Vec<Turn> {
        if !self.list.iter().any(|f| f.key == key) {
            return Vec::new();
        }
        let keep = match back {
            true => outer_flips(tree, key),
            false => Vec::new(),
        };
        let mut turned = Vec::new();
        let animate = self.animate;
        for f in &mut self.list {
            let to = match f.key == key {
                true => back,
                false if back && f.back && !keep.contains(&f.key) => false,
                false => continue,
            };
            f.leave_at = None;
            if f.back == to {
                continue;
            }
            f.back = to;
            f.last = now;
            if !animate {
                f.progress = f.target();
            }
            turned.push((f.key.clone(), to));
        }
        turned
    }

    /// Turn flip `key` over: to its back from its front, and back.
    pub fn toggle(&mut self, key: &str, tree: &ui::Node, now: f64) -> Vec<Turn> {
        let back = !self.back(key);
        self.turn(key, back, tree, now)
    }

    /// Turn every one back (Escape).
    pub fn all_front(&mut self, now: f64) -> Vec<Turn> {
        let mut turned = Vec::new();
        for f in &mut self.list {
            f.leave_at = None;
            if f.back {
                f.back = false;
                f.last = now;
                if !self.animate {
                    f.progress = 0.0;
                }
                turned.push((f.key.clone(), false));
            }
        }
        turned
    }

    /// The pointer is inside the tracked nodes `inside` (none: it left):
    /// a flip on its back that it is off turns back after `FLIP_GRACE`,
    /// unless it comes back first.
    pub fn track(&mut self, inside: &[String], now: f64) {
        for f in self.list.iter_mut().filter(|f| f.back) {
            match inside.contains(&f.key) {
                true => f.leave_at = None,
                false => {
                    f.leave_at.get_or_insert(now + FLIP_GRACE);
                }
            }
        }
    }

    /// Move the turning ones on to `now`; the ones the pointer has been
    /// off for long enough turn back. The turns made.
    pub fn advance(&mut self, now: f64) -> Vec<Turn> {
        let mut turned = Vec::new();
        for f in &mut self.list {
            if f.back && f.leave_at.is_some_and(|t| t <= now) {
                f.back = false;
                f.leave_at = None;
                f.last = now;
                if !self.animate {
                    f.progress = 0.0;
                }
                turned.push((f.key.clone(), false));
                continue;
            }
            if f.moving() {
                let step = (now - f.last).clamp(0.0, MAX_STEP) / FLIP_TIME;
                f.progress = match f.back {
                    true => (f.progress + step).min(1.0),
                    false => (f.progress - step).max(0.0),
                };
            }
            f.last = now;
        }
        turned
    }

    /// Whether any is turning.
    pub fn moving(&self) -> bool {
        self.list.iter().any(Flip::moving)
    }

    /// How soon one moves on or turns back, seconds, if any does.
    pub fn due(&self, now: f64) -> Option<f64> {
        let steps = (self.list.iter())
            .filter(|f| f.moving())
            .map(|f| (f.last + 1.0 / FPS - now).max(0.0));
        let grace = (self.list.iter())
            .filter_map(|f| f.leave_at)
            .map(|t| (t - now).max(0.0));
        steps.chain(grace).reduce(f64::min)
    }

    /// The ones not on their front, and how far they have turned (eased,
    /// 0 to 1), for `ui::State::flips`.
    pub fn shown(&self) -> Vec<(String, f32)> {
        (self.list.iter())
            .filter(|f| f.progress > 0.0)
            .map(|f| (f.key.clone(), Easing::InOut.at(f.progress) as f32))
            .collect()
    }
}

/// The keys of the flips in `tree` that flip `key` is in.
fn outer_flips(tree: &ui::Node, key: &str) -> Vec<String> {
    fn go(n: &ui::Node, key: &str, path: &mut Vec<String>) -> bool {
        if matches!(n.kind, Kind::Flip { .. }) && n.key.as_deref() == Some(key) {
            return true;
        }
        let flip = match (&n.kind, &n.key) {
            (Kind::Flip { .. }, Some(k)) => Some(k.clone()),
            _ => None,
        };
        let pushed = flip.is_some();
        path.extend(flip);
        if n.children.iter().any(|c| go(c, key, path)) {
            return true;
        }
        if pushed {
            path.pop();
        }
        false
    }
    let mut path = Vec::new();
    match go(tree, key, &mut path) {
        true => path,
        false => Vec::new(),
    }
}

/// The keys of the tracked nodes at (`x`, `y`), outermost first, each
/// once: for `ui::State::inside`.
pub fn inside(hits: &[ui::Hit], x: f32, y: f32) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for h in hits.iter().filter(|h| h.rect.contains(x, y)) {
        if !out.contains(&h.key) {
            out.push(h.key.clone());
        }
    }
    out
}

/// The flip a right press at (`x`, `y`) turns: the innermost one the
/// topmost node there is in (or is).
pub fn right_press(hits: &[ui::Hit], x: f32, y: f32) -> Option<String> {
    (hits.iter().rev())
        .find(|h| h.rect.contains(x, y))
        .and_then(|h| h.flip_of.clone())
}

/// What a click on a button does to its flip.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FlipClick {
    /// `flip = true`: turn it over.
    Toggle,
    /// On its back: turn it back.
    Front,
}

/// What a click on button `hit` does to its flip (`hit.flip_of`).
pub fn button_flip(hit: &ui::Hit) -> Option<(String, FlipClick)> {
    let flip = hit.flip_of.clone()?;
    match hit.flip {
        Some(true) => Some((flip, FlipClick::Toggle)),
        Some(false) => None,
        None => hit.back.then_some((flip, FlipClick::Front)),
    }
}

/// Whether a click on a button tells the plugin: not one with `flip =
/// true` and no `on_click`, which only turns its flip.
pub fn click_heard(flip: Option<bool>, on_click: bool) -> bool {
    on_click || flip != Some(true)
}

/// Whether a press at `from` that is now at `to` has moved far enough to
/// drag (more than `threshold`, logical pixels).
pub fn drags(from: (f32, f32), to: (f32, f32), threshold: f32) -> bool {
    (to.0 - from.0).hypot(to.1 - from.1) > threshold
}

#[cfg(test)]
mod tests {
    use super::*;
    use wl_shell_render::ui::{Hit, Node, Rect};

    fn flip(key: &str, flipped: Option<bool>, front: Vec<Node>, back: Vec<Node>) -> Node {
        let mut n = Node::new(Kind::Flip { flipped }).with_children(vec![
            Node::new(Kind::Col).with_children(front),
            Node::new(Kind::Col).with_children(back),
        ]);
        n.key = Some(key.into());
        n
    }

    fn cells(a: Option<bool>, b: Option<bool>) -> Node {
        Node::new(Kind::Row).with_children(vec![
            flip("a", a, vec![], vec![]),
            flip("b", b, vec![], vec![]),
        ])
    }

    fn hit(key: &str, x: f32, flip_of: Option<&str>, back: bool, flip: Option<bool>) -> Hit {
        Hit {
            key: key.into(),
            kind: "button",
            rect: Rect {
                x,
                y: 0.0,
                w: 10.0,
                h: 10.0,
            },
            enabled: true,
            content: 0.0,
            snaps: Vec::new(),
            horizontal: false,
            link: None,
            swipe: false,
            wheel: false,
            press: true,
            drag: false,
            flip,
            flip_of: flip_of.map(str::to_string),
            back,
        }
    }

    #[test]
    fn a_right_press_turns_the_innermost_flip_under_it() {
        let hits = [
            // A flip at 0..10 and a button on its front, then one outside.
            hit("a", 0.0, Some("a"), false, None),
            hit("btn", 0.0, Some("a"), false, None),
            hit("other", 20.0, None, false, None),
        ];
        assert_eq!(right_press(&hits, 5.0, 5.0).as_deref(), Some("a"));
        assert_eq!(right_press(&hits, 25.0, 5.0), None);
        assert_eq!(right_press(&hits, 50.0, 5.0), None);
        // Front to back, and back again.
        let tree = cells(None, None);
        let mut f = Flips::new(false);
        f.sync(&tree, 0.0);
        assert_eq!(f.toggle("a", &tree, 0.0), [("a".into(), true)]);
        assert_eq!(f.shown(), [("a".into(), 1.0)]);
        assert_eq!(f.toggle("a", &tree, 0.0), [("a".into(), false)]);
        assert!(f.shown().is_empty());
    }

    #[test]
    fn buttons_turn_their_flip() {
        // `flip = true`: over, either side; heard only with `on_click`.
        let more = hit("more", 0.0, Some("a"), false, Some(true));
        assert_eq!(button_flip(&more), Some(("a".into(), FlipClick::Toggle)));
        assert!(!click_heard(Some(true), false));
        assert!(click_heard(Some(true), true));
        // On the back, a button turns it back, unless it says not to.
        let copy = hit("copy", 0.0, Some("a"), true, None);
        assert_eq!(button_flip(&copy), Some(("a".into(), FlipClick::Front)));
        assert!(click_heard(None, true));
        let stay = hit("stay", 0.0, Some("a"), true, Some(false));
        assert_eq!(button_flip(&stay), None);
        // On the front, or outside any flip, nothing.
        assert_eq!(button_flip(&hit("x", 0.0, Some("a"), false, None)), None);
        assert_eq!(button_flip(&hit("y", 0.0, None, false, None)), None);
    }

    #[test]
    fn one_back_at_a_time_but_not_the_one_it_is_in() {
        let tree = cells(None, None);
        let mut f = Flips::new(false);
        f.sync(&tree, 0.0);
        f.turn("a", true, &tree, 0.0);
        let turned = f.turn("b", true, &tree, 0.0);
        assert_eq!(turned, [("a".into(), false), ("b".into(), true)]);
        assert!(!f.back("a") && f.back("b"));
        // A flip on another's back leaves that one showing.
        let nested = flip(
            "outer",
            None,
            vec![],
            vec![flip("inner", None, vec![], vec![])],
        );
        let mut f = Flips::new(false);
        f.sync(&nested, 0.0);
        f.turn("outer", true, &nested, 0.0);
        assert_eq!(
            f.turn("inner", true, &nested, 0.0),
            [("inner".into(), true)]
        );
        assert!(f.back("outer"));
    }

    #[test]
    fn leaving_turns_it_back_after_the_grace() {
        let tree = cells(None, None);
        let mut f = Flips::new(false);
        f.sync(&tree, 0.0);
        f.turn("a", true, &tree, 0.0);
        // Off it, and back within the grace: it stays.
        f.track(&[], 1.0);
        assert!(f.due(1.0).is_some_and(|d| (d - FLIP_GRACE).abs() < 1e-9));
        assert!(f.advance(1.2).is_empty());
        f.track(&["a".into()], 1.3);
        assert!(f.advance(2.0).is_empty() && f.back("a"));
        assert_eq!(f.due(2.0), None);
        // Off it for longer: it turns back.
        f.track(&["b".into()], 3.0);
        assert!(f.advance(3.3).is_empty());
        assert_eq!(f.advance(3.0 + FLIP_GRACE), [("a".into(), false)]);
        assert!(!f.any_back());
    }

    #[test]
    fn escape_turns_them_all_back() {
        let tree = cells(None, None);
        let mut f = Flips::new(false);
        f.sync(&tree, 0.0);
        assert!(f.all_front(0.0).is_empty());
        f.turn("a", true, &tree, 0.0);
        assert_eq!(f.all_front(0.0), [("a".into(), false)]);
    }

    #[test]
    fn a_new_tree_keeps_sides_by_key_and_applies_changed_flipped() {
        let mut f = Flips::new(false);
        // New: on its back if it says so.
        f.sync(&cells(None, Some(true)), 0.0);
        assert!(!f.back("a") && f.back("b"));
        // The user turns `a`; a tree that still says nothing keeps it.
        f.turn("a", true, &cells(None, Some(true)), 0.0);
        assert!(f.sync(&cells(None, Some(true)), 0.0).is_empty());
        assert!(f.back("a"));
        // `flipped` changing turns it.
        let turned = f.sync(&cells(Some(false), Some(true)), 0.0);
        assert_eq!(turned, [("a".into(), false)]);
        // Leaving it set doesn't fight the user.
        f.turn("a", true, &cells(Some(false), Some(true)), 0.0);
        assert!(f.sync(&cells(Some(false), Some(true)), 0.0).is_empty());
        assert!(f.back("a"));
        // A key that is gone is forgotten.
        let one = Node::new(Kind::Row).with_children(vec![flip("b", Some(true), vec![], vec![])]);
        f.sync(&one, 0.0);
        f.sync(&cells(None, Some(true)), 0.0);
        assert!(!f.back("a"));
    }

    #[test]
    fn turns_take_time_eased() {
        let tree = cells(None, None);
        let mut f = Flips::new(true);
        f.sync(&tree, 0.0);
        f.turn("a", true, &tree, 10.0);
        assert!(f.moving());
        assert!(f.due(10.0).is_some_and(|d| (d - 1.0 / FPS).abs() < 1e-9));
        let mut now = 10.0;
        while f.moving() {
            now += 1.0 / FPS;
            f.advance(now);
            let t = f.shown()[0].1;
            assert!((0.0..=1.0).contains(&t));
        }
        assert!((now - 10.0 - FLIP_TIME).abs() < 2.0 / FPS, "{now}");
        assert_eq!(f.shown(), [("a".into(), 1.0)]);
        // Halfway back, a right press turns it over again from there.
        f.toggle("a", &tree, now);
        f.advance(now + 0.05);
        let mid = f.shown()[0].1;
        assert!(mid < 1.0);
        f.toggle("a", &tree, now + 0.05);
        f.advance(now + 0.1);
        assert!(f.shown()[0].1 > mid);
        // Off, at once.
        f.set_animations(false);
        assert!(!f.moving());
    }

    #[test]
    fn inside_lists_every_tracked_node_under_the_pointer() {
        let hits = [
            hit("cell", 0.0, None, false, None),
            hit("more", 0.0, None, false, None),
            hit("cell", 0.0, None, false, None),
            hit("other", 20.0, None, false, None),
        ];
        assert_eq!(inside(&hits, 5.0, 5.0), ["cell", "more"]);
        assert!(inside(&hits, 50.0, 5.0).is_empty());
    }

    #[test]
    fn a_press_drags_past_the_threshold() {
        assert!(!drags((0.0, 0.0), (3.0, 4.0), 6.0));
        assert!(drags((0.0, 0.0), (6.0, 4.0), 6.0));
    }
}
