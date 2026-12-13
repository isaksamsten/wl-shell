//! Banners: short-lived cards plugins show (`shell.banner.show{…}`), as
//! the docks stack them. Pure but for the clock it is given; unit tested.
//!
//! The stack shows at most `max` banners that have a tree: critical ones
//! first, then normal, then low, the newest first within each (nearest
//! the dock). The others wait, and show as the stack shrinks. A banner's
//! timeout runs only while it shows, and stops while the pointer is on
//! it; a critical banner never times out. A banner shown again with its
//! key is updated in place: it is the newest, and its time starts over.
//! At most `MAX_WAITING` wait: past that the oldest waiting one goes
//! (`replaced`).
//!
//! An OSD (`kind = 'osd'`) is kept with the rest but never in the stack:
//! it has a slot of its own, doesn't count toward `max` and never waits.
//! One shows at a time, the newest with a tree. When a new one's tree
//! comes, the others go (`replaced`), so the slot never empties in
//! between. Its time runs while it shows, and stops while hovered.

use std::sync::Arc;
use std::time::{Duration, Instant};

use wl_shell_lua::ui::Node;
use wl_shell_lua::{Banner, BannerKind, BannerPriority};

use crate::config::Position;

impl Position {
    pub fn banner(self, key: String) -> wl_shell_lua::View {
        use wl_shell_lua::View;
        match self {
            Self::Bottom => View::Banner(key),
            Self::Left => View::LeftBanner(key),
            Self::Right => View::RightBanner(key),
        }
    }
}

/// The most banners kept that don't show.
pub const MAX_WAITING: usize = 64;

/// A banner's identity: its plugin instance and key.
pub type BannerId = (String, String);

/// A banner as the stack keeps it.
#[derive(Clone, Debug)]
pub struct Held {
    pub instance: String,
    pub banner: Banner,
    trees: [Option<Arc<Node>>; 3],
    /// How long it has left to show; None: until it is closed.
    left: Option<Duration>,
    /// How long it showed for, from the start.
    total: Option<Duration>,
    /// Since when its time runs (it shows, and isn't hovered).
    running: Option<Instant>,
    hovered: bool,
}

impl Held {
    pub fn tree(&self, position: Position) -> Option<&Arc<Node>> {
        self.trees[position as usize].as_ref()
    }

    fn ready(&self) -> bool {
        self.trees.iter().any(Option::is_some)
    }

    pub fn id(&self) -> BannerId {
        (self.instance.clone(), self.banner.key.clone())
    }

    /// An OSD, which has its own slot.
    pub fn is_osd(&self) -> bool {
        self.banner.kind == BannerKind::Osd
    }

    fn rank(&self) -> (std::cmp::Reverse<BannerPriority>, std::cmp::Reverse<u64>) {
        (
            std::cmp::Reverse(self.banner.priority),
            std::cmp::Reverse(self.banner.serial),
        )
    }

    /// Its time left at `now`.
    fn left_at(&self, now: Instant) -> Option<Duration> {
        let left = self.left?;
        Some(match self.running {
            Some(since) => left.saturating_sub(now.saturating_duration_since(since)),
            None => left,
        })
    }

    /// Its time, if it has a timeout.
    pub fn timer(&self) -> Option<Timer> {
        Some(Timer {
            total: self.total?,
            left: self.left?,
            since: self.running,
        })
    }
}

/// A banner's time: how much it had, how much was left `since` it last
/// ran (None: it doesn't run now).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Timer {
    pub total: Duration,
    pub left: Duration,
    pub since: Option<Instant>,
}

impl Timer {
    /// Its time left at `now`.
    pub fn left_at(&self, now: Instant) -> Duration {
        match self.since {
            Some(since) => (self.left).saturating_sub(now.saturating_duration_since(since)),
            None => self.left,
        }
    }

    /// The share of its time left at `now`, 0 to 1.
    pub fn fraction(&self, now: Instant) -> f64 {
        match self.total.is_zero() {
            true => 0.0,
            false => (self.left_at(now).as_secs_f64() / self.total.as_secs_f64()).clamp(0.0, 1.0),
        }
    }

    pub fn running(&self) -> bool {
        self.since.is_some()
    }

    /// Stopped where it is at `now`.
    pub fn stopped(self, now: Instant) -> Timer {
        Timer {
            left: self.left_at(now),
            since: None,
            ..self
        }
    }
}

/// Why a banner went without its plugin closing it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Why {
    Timeout,
    Dismissed,
    Replaced,
}

impl Why {
    pub fn name(self) -> &'static str {
        match self {
            Why::Timeout => "timeout",
            Why::Dismissed => "dismissed",
            Why::Replaced => "replaced",
        }
    }
}

/// The banners plugins show.
#[derive(Debug)]
pub struct Stack {
    held: Vec<Held>,
    max: usize,
}

impl Default for Stack {
    fn default() -> Self {
        Stack::new(3)
    }
}

impl Stack {
    pub fn new(max: usize) -> Self {
        Stack {
            held: Vec::new(),
            max: max.max(1),
        }
    }

    pub fn set_max(&mut self, max: usize, now: Instant) {
        self.max = max.max(1);
        self.sync(now);
    }

    #[cfg(test)]
    pub fn is_empty(&self) -> bool {
        self.held.is_empty()
    }

    fn find(&self, instance: &str, key: &str) -> Option<usize> {
        (self.held.iter()).position(|h| h.instance == instance && h.banner.key == key)
    }

    /// Show `banner` of `instance` (or update it, keeping its tree until
    /// a new one comes). The banners that go to make room for it.
    pub fn show(&mut self, instance: &str, banner: Banner, now: Instant) -> Vec<BannerId> {
        let trees = self
            .find(instance, &banner.key)
            .map(|i| self.held.remove(i).trees)
            .unwrap_or_default();
        let critical = banner.priority == BannerPriority::Critical;
        let left = banner.timeout.filter(|_| !critical);
        self.held.push(Held {
            instance: instance.to_string(),
            left,
            total: left,
            banner,
            trees,
            running: None,
            hovered: false,
        });
        self.sync(now);
        // Too many waiting: the oldest of the least that wait go.
        let mut gone = Vec::new();
        while self.held.iter().filter(|h| !h.is_osd()).count() > self.max + MAX_WAITING {
            let Some(i) = (0..self.held.len())
                .filter(|&i| !self.held[i].is_osd())
                .max_by_key(|&i| self.held[i].rank())
            else {
                break;
            };
            gone.push(self.held.remove(i).id());
        }
        gone
    }

    pub fn ids(&self) -> Vec<BannerId> {
        self.held.iter().map(Held::id).collect()
    }

    #[cfg(test)]
    fn set_tree(
        &mut self,
        instance: &str,
        key: &str,
        tree: Option<Arc<Node>>,
        now: Instant,
    ) -> Vec<BannerId> {
        self.set_tree_at(instance, key, Position::Bottom, tree, now)
    }

    /// Its tree came (or went). An OSD's tree replaces the other OSDs:
    /// those that go.
    pub fn set_tree_at(
        &mut self,
        instance: &str,
        key: &str,
        position: Position,
        tree: Option<Arc<Node>>,
        now: Instant,
    ) -> Vec<BannerId> {
        let Some(i) = self.find(instance, key) else {
            return Vec::new();
        };
        let osd = self.held[i].is_osd() && tree.is_some();
        self.held[i].trees[position as usize] = tree;
        let mut gone = Vec::new();
        if osd {
            self.held.retain(|h| {
                let other = h.is_osd() && !(h.instance == instance && h.banner.key == key);
                if other {
                    gone.push(h.id());
                }
                !other
            });
        }
        self.sync(now);
        gone
    }

    /// Close it; false if there is no such banner.
    pub fn close(&mut self, instance: &str, key: &str, now: Instant) -> bool {
        let Some(i) = self.find(instance, key) else {
            return false;
        };
        self.held.remove(i);
        self.sync(now);
        true
    }

    /// The banners that show in the stack, nearest the dock first.
    pub fn shown(&self) -> Vec<&Held> {
        let mut with: Vec<&Held> = (self.held.iter())
            .filter(|h| h.ready() && !h.is_osd())
            .collect();
        with.sort_by_key(|h| h.rank());
        with.truncate(self.max);
        with
    }

    /// How many wait to show in the stack.
    pub fn waiting(&self) -> usize {
        let trees = (self.held.iter())
            .filter(|h| h.ready() && !h.is_osd())
            .count();
        trees.saturating_sub(self.max)
    }

    /// The OSD that shows, if any: the newest with a tree.
    pub fn osd(&self) -> Option<&Held> {
        (self.held.iter())
            .filter(|h| h.ready() && h.is_osd())
            .max_by_key(|h| h.banner.serial)
    }

    /// Start the clocks of the banners that show (unless hovered), stop
    /// the others'.
    fn sync(&mut self, now: Instant) {
        let mut shown: Vec<BannerId> = self.shown().iter().map(|h| h.id()).collect();
        shown.extend(self.osd().map(Held::id));
        for h in &mut self.held {
            let runs = !h.hovered
                && shown
                    .iter()
                    .any(|(i, k)| *i == h.instance && *k == h.banner.key);
            match (runs, h.running) {
                (true, None) => h.running = Some(now),
                (false, Some(_)) => {
                    h.left = h.left_at(now);
                    h.running = None;
                }
                _ => {}
            }
        }
    }

    /// The pointer is on banner `id` (or none): its time stops meanwhile.
    pub fn hover(&mut self, id: Option<&BannerId>, now: Instant) {
        for h in &mut self.held {
            h.hovered = id.is_some_and(|(i, k)| *i == h.instance && *k == h.banner.key);
        }
        self.sync(now);
    }

    /// Take out the banners whose time is up at `now`.
    pub fn expire(&mut self, now: Instant) -> Vec<BannerId> {
        let mut gone = Vec::new();
        self.held.retain(|h| {
            let up = h.running.is_some() && h.left_at(now) == Some(Duration::ZERO);
            if up {
                gone.push(h.id());
            }
            !up
        });
        if !gone.is_empty() {
            self.sync(now);
        }
        gone
    }

    /// When the next banner's time is up, from `now`.
    pub fn next_due(&self, now: Instant) -> Option<Duration> {
        (self.held.iter())
            .filter(|h| h.running.is_some())
            .filter_map(|h| h.left_at(now))
            .min()
    }

    /// The banners by instance, for asking their trees again.
    pub fn keys_of(&self, instance: &str) -> Vec<String> {
        (self.held.iter())
            .filter(|h| h.instance == instance)
            .map(|h| h.banner.key.clone())
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn banner(key: &str, ms: u64, priority: BannerPriority, serial: u64) -> Banner {
        Banner {
            key: key.into(),
            kind: BannerKind::Card,
            timeout: (ms > 0).then(|| Duration::from_millis(ms)),
            priority,
            countdown: None,
            serial,
        }
    }

    fn osd(key: &str, ms: u64, serial: u64) -> Banner {
        Banner {
            kind: BannerKind::Osd,
            ..banner(key, ms, BannerPriority::Normal, serial)
        }
    }

    fn osd_key(s: &Stack) -> Option<BannerId> {
        s.osd().map(Held::id)
    }

    fn tree() -> Option<Arc<Node>> {
        Some(Arc::new(Node::text("x")))
    }

    fn keys(s: &Stack) -> Vec<String> {
        s.shown().iter().map(|h| h.banner.key.clone()).collect()
    }

    #[test]
    fn stacking() {
        let t = Instant::now();
        let mut s = Stack::new(2);
        for (i, key) in ["a", "b", "c"].into_iter().enumerate() {
            s.show("p", banner(key, 1000, BannerPriority::Normal, i as u64), t);
        }
        // Without trees, nothing shows.
        assert!(s.shown().is_empty());
        for key in ["a", "b", "c"] {
            s.set_tree("p", key, tree(), t);
        }
        // The newest nearest the dock; the oldest waits.
        assert_eq!(keys(&s), ["c", "b"]);
        assert_eq!(s.waiting(), 1);
        // Critical goes first, low last.
        s.show("p", banner("crit", 1000, BannerPriority::Critical, 10), t);
        s.show("p", banner("low", 1000, BannerPriority::Low, 11), t);
        s.set_tree("p", "crit", tree(), t);
        s.set_tree("p", "low", tree(), t);
        assert_eq!(keys(&s), ["crit", "c"]);
        assert_eq!(s.waiting(), 3);
        // Closing one lets the next show.
        assert!(s.close("p", "crit", t));
        assert!(!s.close("p", "crit", t));
        assert_eq!(keys(&s), ["c", "b"]);
        // Shown again: the newest, its tree kept.
        s.show("p", banner("a", 1000, BannerPriority::Normal, 20), t);
        assert_eq!(keys(&s), ["a", "c"]);
    }

    #[test]
    fn time_runs_while_shown_and_not_hovered() {
        let t = Instant::now();
        let ms = Duration::from_millis;
        let mut s = Stack::new(1);
        s.show("p", banner("a", 1000, BannerPriority::Normal, 1), t);
        s.set_tree("p", "a", tree(), t);
        s.show("p", banner("crit", 1000, BannerPriority::Critical, 2), t);
        s.show("p", banner("sticky", 0, BannerPriority::Normal, 3), t);
        // Only the shown one runs (`sticky` has no tree yet).
        assert_eq!(s.next_due(t), Some(ms(1000)));
        assert!(s.expire(t + ms(500)).is_empty());
        // Hovered, it stops.
        s.hover(Some(&("p".into(), "a".into())), t + ms(500));
        assert_eq!(s.next_due(t + ms(5000)), None);
        s.hover(None, t + ms(5000));
        assert_eq!(s.next_due(t + ms(5000)), Some(ms(500)));
        // A critical one shows instead: `a` waits, its time kept.
        s.set_tree("p", "crit", tree(), t + ms(5100));
        assert_eq!(keys(&s), ["crit"]);
        assert_eq!(s.next_due(t + ms(9000)), None);
        s.close("p", "crit", t + ms(9000));
        assert_eq!(s.next_due(t + ms(9000)), Some(ms(400)));
        assert_eq!(s.expire(t + ms(9400)), [("p".into(), "a".into())]);
        // One without a timeout stays.
        s.set_tree("p", "sticky", tree(), t + ms(9400));
        assert_eq!(keys(&s), ["sticky"]);
        assert_eq!(s.next_due(t + ms(9400)), None);
    }

    #[test]
    fn timers() {
        let t = Instant::now();
        let ms = Duration::from_millis;
        let mut s = Stack::new(2);
        s.show("p", banner("a", 1000, BannerPriority::Normal, 1), t);
        s.show("p", banner("crit", 1000, BannerPriority::Critical, 2), t);
        let timer = |s: &Stack, key: &str| {
            (s.held.iter())
                .find(|h| h.banner.key == key)
                .and_then(Held::timer)
        };
        // Not shown yet: full, and stopped.
        let a = timer(&s, "a").unwrap();
        assert!(!a.running());
        assert_eq!(a.fraction(t + ms(5000)), 1.0);
        // Shown: it runs down.
        s.set_tree("p", "a", tree(), t);
        let a = timer(&s, "a").unwrap();
        assert!(a.running());
        assert_eq!(a.fraction(t + ms(250)), 0.75);
        assert_eq!(a.fraction(t + ms(2000)), 0.0);
        // Hovered, it stops where it is.
        s.hover(Some(&("p".into(), "a".into())), t + ms(500));
        let a = timer(&s, "a").unwrap();
        assert!(!a.running());
        assert_eq!(a.fraction(t + ms(5000)), 0.5);
        let stopped = timer(&s, "a").unwrap().stopped(t + ms(9000));
        assert_eq!(stopped.left, ms(500));
        // A critical one has none.
        assert_eq!(timer(&s, "crit"), None);
    }

    #[test]
    fn too_many_waiting() {
        let t = Instant::now();
        let mut s = Stack::new(1);
        let mut gone = Vec::new();
        for i in 0..(MAX_WAITING + 3) as u64 {
            gone.extend(s.show("p", banner(&i.to_string(), 0, BannerPriority::Normal, i), t));
        }
        assert_eq!(gone.len(), 2);
        assert_eq!(gone[0], ("p".to_string(), "0".to_string()));
        for i in 0..(MAX_WAITING + 3) as u64 {
            s.close("p", &i.to_string(), t);
        }
        assert!(s.is_empty());
    }

    #[test]
    fn osd_has_its_own_slot() {
        let t = Instant::now();
        let mut s = Stack::new(1);
        s.show("p", banner("a", 1000, BannerPriority::Normal, 1), t);
        s.show("p", banner("b", 1000, BannerPriority::Normal, 2), t);
        s.show("p", osd("light", 1500, 3), t);
        assert_eq!(osd_key(&s), None);
        for key in ["a", "b", "light"] {
            assert!(s.set_tree("p", key, tree(), t).is_empty());
        }
        // It takes no stack slot, doesn't wait, isn't in the `+N`.
        assert_eq!(keys(&s), ["b"]);
        assert_eq!(s.waiting(), 1);
        assert_eq!(osd_key(&s), Some(("p".into(), "light".into())));
        // Shown again: still in its slot, and the stack as it was.
        s.show("p", osd("light", 1500, 4), t);
        assert_eq!(osd_key(&s), Some(("p".into(), "light".into())));
        assert_eq!(keys(&s), ["b"]);
    }

    #[test]
    fn osd_replaced_once_its_tree_comes() {
        let t = Instant::now();
        let mut s = Stack::new(3);
        s.show("p", osd("light", 1500, 1), t);
        s.set_tree("p", "light", tree(), t);
        // Another plugin's: the first shows until its tree comes.
        s.show("q", osd("volume", 1500, 2), t);
        assert_eq!(osd_key(&s), Some(("p".into(), "light".into())));
        let gone = s.set_tree("q", "volume", tree(), t);
        assert_eq!(gone, [("p".to_string(), "light".to_string())]);
        assert_eq!(osd_key(&s), Some(("q".into(), "volume".into())));
        // Its tree going doesn't replace anything.
        s.show("p", osd("light", 1500, 3), t);
        assert!(s.set_tree("p", "light", None, t).is_empty());
        assert_eq!(osd_key(&s), Some(("q".into(), "volume".into())));
        // Never among those that go for too many waiting.
        for i in 0..(MAX_WAITING + 5) as u64 {
            let gone = s.show(
                "r",
                banner(&i.to_string(), 0, BannerPriority::Normal, 10 + i),
                t,
            );
            assert!(gone.iter().all(|(i, _)| i == "r"));
        }
        assert_eq!(osd_key(&s), Some(("q".into(), "volume".into())));
    }

    #[test]
    fn osd_clock() {
        let t = Instant::now();
        let ms = Duration::from_millis;
        let mut s = Stack::new(1);
        s.show("p", osd("light", 1500, 1), t);
        // Not shown yet: no clock.
        assert_eq!(s.next_due(t), None);
        s.set_tree("p", "light", tree(), t);
        assert_eq!(s.next_due(t + ms(1000)), Some(ms(500)));
        // Shown again: its time starts over.
        s.show("p", osd("light", 1500, 2), t + ms(1000));
        assert_eq!(s.next_due(t + ms(1000)), Some(ms(1500)));
        // Hovered, it pauses.
        let id = ("p".to_string(), "light".to_string());
        s.hover(Some(&id), t + ms(1500));
        assert_eq!(s.next_due(t + ms(9000)), None);
        s.hover(None, t + ms(9000));
        assert!(s.expire(t + ms(9500)).is_empty());
        assert_eq!(s.expire(t + ms(10000)), [id]);
        assert_eq!(osd_key(&s), None);
    }
}
