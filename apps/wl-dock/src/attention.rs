//! Attention: plugins drawing the eye to items (`shell.attention{…}`), as
//! the docks show it. Pure but for the clock it is given; unit tested.
//!
//! There is one way: a light rising from the screen edge where the dock
//! sits, the same whether the dock is hidden or shown (a shown dock lies
//! in front of it, so it shows around and above the panel). It comes
//! from each item an attention is on (`width` along the edge, centered
//! on it), or, when none of them is in the dock, from the whole dock.
//! It reaches `height` out from the edge.
//!
//! It breathes (`PULSE` seconds a pulse): swelling to `height` at full
//! strength and sinking back to `REACH_LOW` of it at `LOW` strength,
//! `pulses` times (0: for ever), then steady at the low until cleared.
//! The low still reaches past a shown panel. The light fades in as it is
//! set and out over `FADE` once it is cleared. With `reduce-motion`, it
//! is just on.
//!
//! Several at once (`lights`): each item gets the latest attention on
//! it; the whole dock the latest none of whose items is in it, at
//! `WHOLE_DIM` of its strength while item lights show. `reveal` brings a
//! hidden dock back and holds it while the attention is set.

use wl_shell_render::ui;
use wl_shell_ui::lerp;

use crate::config::AttentionConfig;

/// One pulse, seconds.
pub const PULSE: f64 = 1.2;
/// Fading in, and out once cleared, seconds.
pub const FADE: f64 = 0.3;
/// The most frames a second while the light changes.
pub const FPS: f64 = 60.0;
/// What a pulse sinks back to: the light's strength, and how much of
/// `height` it reaches.
const LOW: f64 = 0.35;
const REACH_LOW: f64 = 0.75;
/// A whole-dock light's strength while item lights show.
pub const WHOLE_DIM: f64 = 0.5;

/// `[attention]`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Settings {
    /// The light from one item along the edge, logical pixels.
    pub width: f64,
    /// How far it reaches out from the screen edge, logical pixels.
    pub height: f64,
    /// Its peak opacity.
    pub strength: f64,
    pub reduce_motion: bool,
}

impl Settings {
    pub fn new(c: &AttentionConfig) -> Self {
        Settings {
            width: c.width as f64,
            height: c.height as f64,
            strength: c.strength,
            reduce_motion: c.reduce_motion,
        }
    }
}

/// An attention as the docks get it.
#[derive(Clone, Debug, PartialEq)]
pub struct Attention {
    /// Unique: a new one (even with the same key) is another.
    pub id: u64,
    pub color: ui::Color,
    /// Pulses; 0: for ever.
    pub pulses: u32,
    pub reveal: bool,
    /// The keys of the items it lights (apps' IDs, standalone widgets'
    /// keys).
    pub items: Vec<String>,
    /// When it was set, seconds (`anim::now`).
    pub since: f64,
}

impl Attention {
    /// Whether it still breathes at `now`.
    pub fn pulsing(&self, now: f64, s: &Settings) -> bool {
        !s.reduce_motion && (self.pulses == 0 || now - self.since < self.pulses as f64 * PULSE)
    }

    /// Where in a pulse it is at `now`: 0 (low) to 1 (its peak), and 0
    /// once done; always 1 without motion.
    pub fn pulse(&self, now: f64, s: &Settings) -> f64 {
        if s.reduce_motion {
            return 1.0;
        }
        match self.pulsing(now, s) {
            true => {
                let phase = (now - self.since).max(0.0) / PULSE;
                0.5 - 0.5 * (std::f64::consts::TAU * phase).cos()
            }
            false => 0.0,
        }
    }
}

/// An attention on a dock: while it is set, and fading out after.
#[derive(Clone, Debug, PartialEq)]
pub struct Lit {
    pub attention: Attention,
    /// When it was cleared.
    pub gone: Option<f64>,
}

impl Lit {
    /// How much of its light shows at `now`, 0 to 1: fading in as it is
    /// set, and out once cleared.
    pub fn envelope(&self, now: f64) -> f64 {
        let fade_in = ((now - self.attention.since) / FADE).clamp(0.0, 1.0);
        let fade_out = self
            .gone
            .map_or(1.0, |g| (1.0 - (now - g) / FADE).clamp(0.0, 1.0));
        fade_in * fade_out
    }

    /// Whether its light changes after `now`.
    pub fn moving(&self, now: f64, s: &Settings) -> bool {
        self.attention.pulsing(now, s) || now - self.attention.since < FADE || self.gone.is_some()
    }

    /// Its light at `now`: its opacity, and how much of `height` it
    /// reaches out from the edge.
    pub fn light(&self, now: f64, s: &Settings) -> (f64, f64) {
        let p = self.attention.pulse(now, s);
        let alpha = s.strength * lerp(LOW, 1.0, p) * self.envelope(now);
        (alpha, lerp(REACH_LOW, 1.0, p))
    }
}

/// Follow `set` (the attentions set now) at `now`: new ones light up,
/// cleared ones fade out, and those that faded out go.
pub fn sync(lit: &mut Vec<Lit>, set: &[Attention], now: f64) {
    for l in lit.iter_mut() {
        match set.iter().find(|a| a.id == l.attention.id) {
            Some(a) => {
                l.attention = a.clone();
                l.gone = None;
            }
            None => {
                l.gone.get_or_insert(now);
            }
        }
    }
    for a in set {
        if !lit.iter().any(|l| l.attention.id == a.id) {
            lit.push(Lit {
                attention: a.clone(),
                gone: None,
            });
        }
    }
    prune(lit, now);
}

/// Drop the ones that faded out by `now`; true if any did.
pub fn prune(lit: &mut Vec<Lit>, now: f64) -> bool {
    let before = lit.len();
    lit.retain(|l| l.gone.is_none_or(|g| now - g < FADE));
    lit.len() != before
}

/// How new `l` counts as: one still set is newer than any fading out.
fn rank(l: &Lit) -> (bool, u64) {
    (l.gone.is_none(), l.attention.id)
}

/// The latest of `lit` that `pick` takes: the latest still set, else the
/// latest fading out.
pub fn latest(lit: &[Lit], pick: impl Fn(&Lit) -> bool) -> Option<&Lit> {
    lit.iter().filter(|l| pick(l)).max_by_key(|l| rank(l))
}

/// Where a light comes from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Origin {
    /// The item with this key.
    Item(String),
    /// The whole dock.
    Whole,
}

/// A light on a dock.
#[derive(Clone, Debug, PartialEq)]
pub struct Light<'a> {
    pub from: Origin,
    pub lit: &'a Lit,
    /// How much of its strength shows: `WHOLE_DIM` for the whole dock's
    /// while item lights show, else 1.
    pub dim: f64,
}

/// The lights a dock whose items are `keys` (in order) shows: per item,
/// the latest attention on it; and the latest none of whose items is in
/// the dock, from the whole dock (dimmed if items are lit too). Oldest
/// first, so the latest are last.
pub fn lights<'a>(lit: &'a [Lit], keys: &[&str]) -> Vec<Light<'a>> {
    let mut out: Vec<Light<'a>> = Vec::new();
    for key in keys {
        if out.iter().any(|l| l.from == Origin::Item(key.to_string())) {
            continue;
        }
        if let Some(l) = latest(lit, |l| l.attention.items.iter().any(|k| k == key)) {
            out.push(Light {
                from: Origin::Item(key.to_string()),
                lit: l,
                dim: 1.0,
            });
        }
    }
    let whole = latest(lit, |l| {
        !(l.attention.items.iter()).any(|k| keys.contains(&k.as_str()))
    });
    if let Some(l) = whole {
        let dim = match out.is_empty() {
            true => 1.0,
            false => WHOLE_DIM,
        };
        out.push(Light {
            from: Origin::Whole,
            lit: l,
            dim,
        });
    }
    out.sort_by_key(|l| rank(l.lit));
    out
}

/// How soon the light shows something else, at most `FPS` a second;
/// None while it is steady.
pub fn due(lit: &[Lit], now: f64, s: &Settings) -> Option<f64> {
    lit.iter().any(|l| l.moving(now, s)).then_some(1.0 / FPS)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings() -> Settings {
        Settings {
            width: 120.0,
            height: 120.0,
            strength: 0.6,
            reduce_motion: false,
        }
    }

    fn attention(id: u64, pulses: u32, since: f64) -> Attention {
        Attention {
            id,
            color: ui::Color::Rgba(0xff0000ff),
            pulses,
            reveal: false,
            items: Vec::new(),
            since,
        }
    }

    fn on(id: u64, items: &[&str]) -> Attention {
        Attention {
            items: items.iter().map(|s| s.to_string()).collect(),
            ..attention(id, 1, 0.0)
        }
    }

    fn close(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-9
    }

    #[test]
    fn pulses_then_stays_lit() {
        let s = settings();
        let a = attention(1, 3, 10.0);
        // Low, peak, low again, three times; then steady.
        assert!(close(a.pulse(10.0, &s), 0.0));
        assert!(close(a.pulse(10.0 + PULSE / 2.0, &s), 1.0));
        assert!(close(a.pulse(10.0 + PULSE, &s), 0.0));
        assert!(close(a.pulse(10.0 + 2.5 * PULSE, &s), 1.0));
        assert!(a.pulsing(10.0 + 2.9 * PULSE, &s));
        assert!(!a.pulsing(10.0 + 3.0 * PULSE, &s));
        assert_eq!(a.pulse(10.0 + 3.5 * PULSE, &s), 0.0);
        // For ever.
        let ever = attention(2, 0, 0.0);
        assert!(ever.pulsing(1000.0, &s));
        // Without motion: just on.
        let calm = Settings {
            reduce_motion: true,
            ..s
        };
        assert!(!ever.pulsing(0.1, &calm));
        assert_eq!(ever.pulse(0.6, &calm), 1.0);
        let mut lit = Vec::new();
        sync(&mut lit, &[ever], 0.0);
        let (alpha, reach) = lit[0].light(FADE, &calm);
        assert!(close(alpha, 0.6) && close(reach, 1.0));
    }

    #[test]
    fn the_light_fades_in_and_out() {
        let s = settings();
        let mut lit = Vec::new();
        let a = attention(1, 1, 0.0);
        sync(&mut lit, std::slice::from_ref(&a), 0.0);
        assert_eq!(lit[0].envelope(0.0), 0.0);
        assert!(close(lit[0].envelope(FADE / 2.0), 0.5));
        // Steady: dim, and most of the way out (past a shown panel).
        let steady = 2.0 * PULSE;
        let (alpha, reach) = lit[0].light(steady, &s);
        assert!(close(alpha, 0.6 * LOW) && close(reach, REACH_LOW));
        // At a peak: full.
        let (alpha, reach) = lit[0].light(PULSE / 2.0, &s);
        assert!(close(alpha, 0.6) && close(reach, 1.0));
        assert_eq!(due(&lit, PULSE / 2.0, &s), Some(1.0 / FPS));
        // Nothing moves once it is steady: no frames.
        assert_eq!(due(&lit, steady, &s), None);
        // Cleared: it fades out, then goes.
        sync(&mut lit, &[], 10.0);
        assert_eq!(lit.len(), 1);
        assert!(close(lit[0].envelope(10.0 + FADE / 2.0), 0.5));
        assert!(due(&lit, 10.1, &s).is_some());
        assert!(!prune(&mut lit, 10.0 + FADE / 2.0));
        assert!(prune(&mut lit, 10.0 + FADE));
        assert!(lit.is_empty());
    }

    #[test]
    fn set_again_it_comes_back() {
        let mut lit = Vec::new();
        let a = attention(1, 1, 0.0);
        sync(&mut lit, std::slice::from_ref(&a), 0.0);
        sync(&mut lit, &[], 1.0);
        sync(&mut lit, std::slice::from_ref(&a), 1.1);
        assert_eq!(lit.len(), 1);
        assert_eq!(lit[0].gone, None);
    }

    #[test]
    fn the_latest_shows() {
        let mut lit = Vec::new();
        let a = attention(1, 1, 0.0);
        let b = attention(2, 1, 1.0);
        let c = attention(3, 1, 2.0);
        sync(&mut lit, &[a.clone(), b.clone(), c.clone()], 2.0);
        let id = |l: Option<&Lit>| l.map(|l| l.attention.id);
        assert_eq!(id(latest(&lit, |_| true)), Some(3));
        // The latest fading out gives way to one still set.
        sync(&mut lit, &[a.clone(), b.clone()], 3.0);
        assert_eq!(id(latest(&lit, |_| true)), Some(2));
        let odd = |l: &Lit| l.attention.id % 2 == 1;
        assert_eq!(id(latest(&lit, odd)), Some(1));
        sync(&mut lit, std::slice::from_ref(&b), 3.0);
        assert_eq!(id(latest(&lit, odd)), Some(3));
    }

    /// What `lights` gives, as (from, id, dim).
    fn shown(lit: &[Lit], keys: &[&str]) -> Vec<(Origin, u64, f64)> {
        (lights(lit, keys).into_iter())
            .map(|l| (l.from, l.lit.attention.id, l.dim))
            .collect()
    }

    fn item(key: &str) -> Origin {
        Origin::Item(key.to_string())
    }

    #[test]
    fn one_light_per_item() {
        let mut lit = Vec::new();
        sync(
            &mut lit,
            &[on(1, &["foot"]), on(2, &["kitty", "@bell"])],
            0.0,
        );
        let keys = ["firefox", "foot", "kitty", "@bell"];
        assert_eq!(
            shown(&lit, &keys),
            [
                (item("foot"), 1, 1.0),
                (item("kitty"), 2, 1.0),
                (item("@bell"), 2, 1.0),
            ]
        );
        // On a dock without kitty, the rest of the second still shows.
        assert_eq!(
            shown(&lit, &["foot", "@bell"]),
            [(item("foot"), 1, 1.0), (item("@bell"), 2, 1.0)]
        );
    }

    #[test]
    fn the_latest_on_an_item_wins() {
        let mut lit = Vec::new();
        sync(&mut lit, &[on(1, &["foot"]), on(2, &["foot"])], 0.0);
        assert_eq!(shown(&lit, &["foot"]), [(item("foot"), 2, 1.0)]);
        // The latest cleared: the one still set shows.
        sync(&mut lit, &[on(1, &["foot"])], 1.0);
        assert_eq!(shown(&lit, &["foot"]), [(item("foot"), 1, 1.0)]);
    }

    #[test]
    fn the_whole_dock_when_no_item_is_in_it() {
        let mut lit = Vec::new();
        sync(
            &mut lit,
            &[on(1, &["foot"]), on(2, &[]), on(3, &["kitty"])],
            0.0,
        );
        // No item of either is here: the latest lights the whole dock.
        assert_eq!(shown(&lit, &["firefox"]), [(Origin::Whole, 3, 1.0)]);
        assert!(shown(&[], &["firefox"]).is_empty());
    }

    #[test]
    fn the_whole_dock_dims_beside_items() {
        let mut lit = Vec::new();
        sync(&mut lit, &[on(1, &[]), on(2, &["foot"])], 0.0);
        assert_eq!(
            shown(&lit, &["foot"]),
            [(Origin::Whole, 1, WHOLE_DIM), (item("foot"), 2, 1.0)]
        );
        // Oldest first: the latest come last.
        sync(
            &mut lit,
            &[on(1, &[]), on(2, &["foot"]), on(3, &["kitty"])],
            0.0,
        );
        let ids: Vec<u64> = shown(&lit, &["kitty", "foot"])
            .iter()
            .map(|l| l.1)
            .collect();
        assert_eq!(ids, [1, 2, 3]);
    }
}
