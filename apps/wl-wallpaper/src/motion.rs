//! How desktop items move between one list and the next, without
//! Wayland: springs, retargeting, delays, where an item comes in from and
//! where one that goes leaves to. Pure, and tested.
//!
//! An item's `Motion` is a spring per value: its position (damped a
//! little under critical, so it overshoots a touch and settles in about
//! `POSITION_MS`), its size and its opacity (critically damped). A new
//! target mid-flight heads there from where it is, keeping its speed, so
//! quick changes never jump. A delay holds the new target back (the
//! springs go on meanwhile). Springs advance by the time since the last
//! step, exactly for any step, so a step after a long pause (a covered
//! desktop gets no frames) lands where the motion would be by then.
//!
//! The rects are in the item's own space: on the area for an item of its
//! own, from its parent's top left corner for one placed on a parent
//! (the app adds where the parent is shown, so children ride along).

use wl_shell_lua::{Leaving, Toward};

use crate::desktop::Rect;

/// About how long a move takes to settle, ms; and how damped it is.
pub const POSITION_MS: f64 = 350.0;
const POSITION_DAMPING: f64 = 0.8;
/// About how long a change of size or opacity takes, ms.
pub const SIZE_MS: f64 = 300.0;

/// Closer than this to its target, and slower than ten times it a
/// second, a value is there: pixels, and opacity.
const PIXEL: f64 = 0.3;
const OPAQUE: f64 = 0.002;

/// A damped spring on one value (damping at most 1: critical).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Spring {
    pub value: f64,
    pub velocity: f64,
    pub target: f64,
    /// Angular frequency, 1/s.
    omega: f64,
    damping: f64,
    /// Close enough (`PIXEL`, `OPAQUE`).
    near: f64,
}

impl Spring {
    /// At rest at `value`, settling in about `ms` (to 2%), `damping`
    /// (0-1), there once closer than `near`.
    pub fn new(value: f64, ms: f64, damping: f64, near: f64) -> Self {
        let damping = damping.clamp(0.1, 1.0);
        Spring {
            value,
            velocity: 0.0,
            target: value,
            // The envelope e^(-ζωt) (with 1+ωt at ζ = 1) is about 2%
            // at ζωt ≈ 3.9 (5.8 at ζ = 1).
            omega: match damping >= 1.0 {
                true => 5.8,
                false => 3.9 / damping,
            } / (ms.max(1.0) / 1000.0),
            damping,
            near,
        }
    }

    pub fn settled(&self) -> bool {
        self.value == self.target && self.velocity == 0.0
    }

    /// Jump to `value` and stop there.
    pub fn snap(&mut self, value: f64) {
        self.value = value;
        self.target = value;
        self.velocity = 0.0;
    }

    /// Advance by `dt` seconds (exactly, for any `dt`); whether it still
    /// moves.
    pub fn advance(&mut self, dt: f64) -> bool {
        if self.settled() {
            return false;
        }
        let (w, z, t) = (self.omega, self.damping, dt.max(0.0));
        let x0 = self.value - self.target;
        let v0 = self.velocity;
        let (x, v) = match z >= 1.0 {
            true => {
                let c2 = v0 + w * x0;
                let decay = (-w * t).exp();
                ((x0 + c2 * t) * decay, (c2 - w * (x0 + c2 * t)) * decay)
            }
            false => {
                let wd = w * (1.0 - z * z).sqrt();
                let a = z * w;
                let c2 = (v0 + a * x0) / wd;
                let (sin, cos) = (wd * t).sin_cos();
                let decay = (-a * t).exp();
                let x = decay * (x0 * cos + c2 * sin);
                let v = decay * ((-a * x0 + wd * c2) * cos + (-a * c2 - wd * x0) * sin);
                (x, v)
            }
        };
        self.value = self.target + x;
        self.velocity = v;
        if x.abs() < self.near && v.abs() < self.near * 10.0 {
            self.snap(self.target);
            return false;
        }
        true
    }
}

/// An item's place, size and opacity on their way somewhere.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Motion {
    x: Spring,
    y: Spring,
    w: Spring,
    h: Spring,
    alpha: Spring,
    /// Seconds before `next` becomes the target.
    wait: f64,
    next: Option<(Rect, f64)>,
}

fn position(v: f64) -> Spring {
    Spring::new(v, POSITION_MS, POSITION_DAMPING, PIXEL)
}

fn size(v: f64) -> Spring {
    Spring::new(v, SIZE_MS, 1.0, PIXEL)
}

fn opacity(v: f64) -> Spring {
    Spring::new(v, SIZE_MS, 1.0, OPAQUE)
}

/// Whether `a` and `b` are the same place and size, to a pixel's
/// rounding.
pub fn same(a: Rect, b: Rect) -> bool {
    let near = |p: f64, q: f64| (p - q).abs() < 0.5;
    near(a.x, b.x) && near(a.y, b.y) && near(a.w, b.w) && near(a.h, b.h)
}

impl Motion {
    /// At rest at `rect`, opaque.
    pub fn rest(rect: Rect) -> Self {
        Motion {
            x: position(rect.x),
            y: position(rect.y),
            w: size(rect.w),
            h: size(rect.h),
            alpha: opacity(1.0),
            wait: 0.0,
            next: None,
        }
    }

    /// Coming in: transparent at `from`, heading for `to` after `delay`
    /// seconds.
    pub fn enter(from: Rect, to: Rect, delay: f64) -> Self {
        let mut m = Motion::rest(from);
        m.alpha.snap(0.0);
        m.retarget(to, 1.0, delay);
        m
    }

    /// Where it is headed, and how opaque, once it is there.
    pub fn target(&self) -> (Rect, f64) {
        self.next.unwrap_or_else(|| {
            let r = Rect::new(self.x.target, self.y.target, self.w.target, self.h.target);
            (r, self.alpha.target)
        })
    }

    /// Head for `to` at `alpha` after `delay` seconds, from where it is,
    /// keeping its speed; nothing if it is headed there already.
    pub fn retarget(&mut self, to: Rect, alpha: f64, delay: f64) {
        let (now, a) = self.target();
        if same(now, to) && (a - alpha).abs() < OPAQUE {
            return;
        }
        match delay > 0.0 {
            true => {
                self.wait = delay;
                self.next = Some((to, alpha));
            }
            false => {
                self.wait = 0.0;
                self.next = None;
                self.aim(to, alpha);
            }
        }
    }

    fn aim(&mut self, to: Rect, alpha: f64) {
        self.x.target = to.x;
        self.y.target = to.y;
        self.w.target = to.w;
        self.h.target = to.h;
        self.alpha.target = alpha;
    }

    /// Be at `to` at `alpha` at once (`animations = false`, an item that
    /// doesn't `animate`); nothing if it is headed there already.
    pub fn jump(&mut self, to: Rect, alpha: f64) {
        let (now, a) = self.target();
        if same(now, to) && (a - alpha).abs() < OPAQUE {
            return;
        }
        *self = Motion::rest(to);
        self.alpha.snap(alpha);
    }

    /// Move it all by (`dx`, `dy`): the same motion in another space.
    pub fn shift(&mut self, dx: f64, dy: f64) {
        for (s, d) in [(&mut self.x, dx), (&mut self.y, dy)] {
            s.value += d;
            s.target += d;
        }
        if let Some((r, _)) = &mut self.next {
            r.x += dx;
            r.y += dy;
        }
    }

    /// Advance by `dt` seconds; whether it still moves.
    pub fn advance(&mut self, dt: f64) -> bool {
        let mut dt = dt.max(0.0);
        if self.next.is_some() {
            if dt < self.wait {
                self.wait -= dt;
                self.springs(dt);
                return true;
            }
            self.springs(self.wait);
            dt -= self.wait;
            self.wait = 0.0;
            if let Some((to, alpha)) = self.next.take() {
                self.aim(to, alpha);
            }
        }
        self.springs(dt)
    }

    fn springs(&mut self, dt: f64) -> bool {
        let mut moves = false;
        for s in [
            &mut self.x,
            &mut self.y,
            &mut self.w,
            &mut self.h,
            &mut self.alpha,
        ] {
            moves |= s.advance(dt);
        }
        moves
    }

    /// Where it is now, its size never under a pixel, and how opaque.
    pub fn now(&self) -> (Rect, f64) {
        let r = Rect::new(
            self.x.value,
            self.y.value,
            self.w.value.max(1.0),
            self.h.value.max(1.0),
        );
        (r, self.alpha.value.clamp(0.0, 1.0))
    }

    /// At rest: not waiting, and every spring where it is headed.
    pub fn settled(&self) -> bool {
        self.next.is_none()
            && self.x.settled()
            && self.y.settled()
            && self.w.settled()
            && self.h.settled()
            && self.alpha.settled()
    }
}

/// `r` moved by (`dx`, `dy`).
pub fn moved(r: Rect, (dx, dy): (f64, f64)) -> Rect {
    Rect::new(r.x + dx, r.y + dy, r.w, r.h)
}

/// Where an item coming in starts (on its area), for its `from`: that
/// item's rect (`rect_of` says where the items are shown), or this far
/// from its own place (`own`). None if that item isn't anywhere: it only
/// fades in.
pub fn enter_from(from: &Toward, own: Rect, rect_of: impl Fn(&str) -> Option<Rect>) -> Rect {
    match from {
        Toward::Item(key) => rect_of(key).unwrap_or(own),
        Toward::Offset(dx, dy) => moved(own, (*dx, *dy)),
    }
}

/// Where an item that went from the list leaves to (on its area), from
/// where it is (`own`): as the list says (`leaving`), else back to its
/// own `from`. Into an item that isn't shown, it fades where it is.
/// None: it is gone at once.
pub fn leave_to(
    leaving: &Leaving,
    from: Option<&Toward>,
    own: Rect,
    rect_of: impl Fn(&str) -> Option<Rect>,
) -> Option<Rect> {
    match leaving {
        Leaving::Gone => None,
        Leaving::To(to) => Some(enter_from(to, own, rect_of)),
        Leaving::Back => Some(from.map_or(own, |f| enter_from(f, own, rect_of))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FRAME: f64 = 1.0 / 60.0;

    fn run(m: &mut Motion, seconds: f64) -> bool {
        let mut moving = true;
        let mut t = 0.0;
        while t < seconds - 1e-9 {
            moving = m.advance(FRAME);
            t += FRAME;
        }
        moving
    }

    #[test]
    fn a_spring_settles_by_its_time() {
        let mut s = position(0.0);
        s.target = 100.0;
        let (mut peak, mut t) = (0.0f64, 0.0);
        let mut at_its_time = None;
        while s.advance(FRAME) {
            peak = peak.max(s.value);
            t += FRAME;
            if t >= POSITION_MS / 1000.0 {
                at_its_time.get_or_insert(s.value);
            }
            assert!(t < 1.0, "never settles");
        }
        // A little overshoot; within 2% by its time, and still (to a
        // third of a pixel) soon after.
        assert!(peak > 100.0 && peak < 103.0, "{peak}");
        let near = at_its_time.unwrap();
        assert!((near - 100.0).abs() < 2.0, "{near}");
        assert!(t < POSITION_MS / 1000.0 * 2.0, "{t}");
        assert_eq!(s.value, 100.0);
        // Critically damped: never past it.
        let mut s = size(0.0);
        s.target = 100.0;
        while s.advance(FRAME) {
            assert!(s.value <= 100.0);
        }
    }

    #[test]
    fn steps_dont_change_the_path() {
        for mut s in [position(0.0), size(0.0)] {
            s.target = 50.0;
            let mut b = s;
            for _ in 0..100 {
                s.advance(0.001);
            }
            b.advance(0.1);
            assert!((s.value - b.value).abs() < 1e-6, "{} {}", s.value, b.value);
            assert!((s.velocity - b.velocity).abs() < 1e-6);
        }
    }

    #[test]
    fn retargeting_mid_flight_keeps_place_and_speed() {
        let a = Rect::new(0.0, 0.0, 100.0, 100.0);
        let mut m = Motion::rest(a);
        m.retarget(Rect::new(200.0, 0.0, 100.0, 100.0), 1.0, 0.0);
        run(&mut m, 0.1);
        let (before, _) = m.now();
        let speed = m.x.velocity;
        assert!(before.x > 0.0 && before.x < 200.0 && speed > 0.0);
        m.retarget(Rect::new(0.0, 300.0, 100.0, 100.0), 1.0, 0.0);
        assert_eq!(m.now().0, before);
        assert_eq!(m.x.velocity, speed);
        // Still heading right a moment, then back.
        m.advance(FRAME);
        assert!(m.now().0.x > before.x);
        run(&mut m, 2.0);
        assert!(m.settled());
        assert_eq!(m.now(), (Rect::new(0.0, 300.0, 100.0, 100.0), 1.0));
        // The same target again: nothing to do.
        m.retarget(Rect::new(0.0, 300.0, 100.0, 100.0), 1.0, 0.2);
        assert!(m.settled());
    }

    #[test]
    fn delays_hold_the_target_back() {
        let from = Rect::new(0.0, 0.0, 50.0, 50.0);
        let to = Rect::new(100.0, 100.0, 100.0, 100.0);
        let mut m = Motion::enter(from, to, 0.1);
        assert_eq!(m.now(), (from, 0.0));
        assert_eq!(m.target(), (to, 1.0));
        run(&mut m, 0.05);
        assert_eq!(m.now(), (from, 0.0), "waits");
        assert!(!m.settled());
        run(&mut m, 0.1);
        let (r, a) = m.now();
        assert!(r.x > 0.0 && a > 0.0);
        // A long step (a covered desktop) lands at the end.
        assert!(!m.advance(10.0));
        assert_eq!(m.now(), (to, 1.0));
    }

    #[test]
    fn jumps_and_shifts() {
        let mut m = Motion::enter(
            Rect::new(0.0, 0.0, 10.0, 10.0),
            Rect::new(50.0, 0.0, 10.0, 10.0),
            0.0,
        );
        m.jump(Rect::new(70.0, 0.0, 10.0, 10.0), 1.0);
        assert!(m.settled());
        assert_eq!(m.now().0.x, 70.0);
        m.retarget(Rect::new(100.0, 0.0, 10.0, 10.0), 1.0, 0.0);
        m.advance(FRAME);
        let (r, _) = m.now();
        m.shift(-50.0, 5.0);
        assert_eq!(m.now().0, moved(r, (-50.0, 5.0)));
        assert_eq!(m.target().0, Rect::new(50.0, 5.0, 10.0, 10.0));
    }

    #[test]
    fn where_items_come_in_from_and_leave_to() {
        let own = Rect::new(100.0, 100.0, 50.0, 50.0);
        let pin = Rect::new(10.0, 10.0, 96.0, 96.0);
        let rect_of = |k: &str| (k == "pin").then_some(pin);
        let key = |k: &str| Toward::Item(k.into());
        assert_eq!(enter_from(&key("pin"), own, rect_of), pin);
        assert_eq!(
            enter_from(&Toward::Offset(0.0, 12.0), own, rect_of),
            moved(own, (0.0, 12.0))
        );
        // Gone: in place.
        assert_eq!(enter_from(&key("gone"), own, rect_of), own);
        // Leaving: into an item, by an offset, at once.
        let to = |l: Leaving, from: Option<Toward>| leave_to(&l, from.as_ref(), own, rect_of);
        assert_eq!(to(Leaving::To(key("pin")), None), Some(pin));
        assert_eq!(
            to(Leaving::To(Toward::Offset(48.0, 0.0)), None),
            Some(moved(own, (48.0, 0.0)))
        );
        assert_eq!(to(Leaving::To(key("gone")), None), Some(own));
        assert_eq!(to(Leaving::Gone, Some(key("pin"))), None);
        // By default back where it came from, if that still shows.
        assert_eq!(to(Leaving::Back, Some(key("pin"))), Some(pin));
        assert_eq!(to(Leaving::Back, Some(key("gone"))), Some(own));
        assert_eq!(to(Leaving::Back, None), Some(own));
    }

    #[test]
    fn leaving_fades_out() {
        let own = Rect::new(0.0, 0.0, 10.0, 10.0);
        let mut m = Motion::rest(own);
        m.retarget(own, 0.0, 0.02);
        assert!(run(&mut m, 0.1));
        assert!(m.now().1 < 1.0);
        run(&mut m, 1.0);
        assert!(m.settled());
        assert_eq!(m.now().1, 0.0);
    }
}
