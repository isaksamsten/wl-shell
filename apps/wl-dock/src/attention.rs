//! Attention: plugins drawing the eye to themselves (`dock.attention{…}`),
//! as the docks show it. Pure but for the clock it is given; unit tested.
//!
//! - `pulse`: a shown dock's panel border and shadow take the color and
//!   breathe (`PULSE` seconds a pulse), `pulses` times (0: for ever),
//!   then stay lit until cleared.
//! - `bounce`: the plugin's items hop `pulses` times (0: until cleared),
//!   as a launching app's do.
//! - `badge`: a dot in the color at the plugin's items' corners.
//! - `glow`: nothing on a shown dock; only the halo below.
//! - Over a hidden dock, any attention it hasn't been shown with (of
//!   any style) lights a halo: a glow rising over the screen edge from
//!   where the panel hides, breathing as the pulse does (swelling to
//!   `halo-size` at full strength, sinking to a third of the way at low
//!   strength), `pulses` times, then dimly lit. Once the dock has been
//!   shown with it, it doesn't.
//!
//! With several, the latest one's color shows. `reveal` brings a hidden
//! dock back and holds it while the attention is set (with `glow`,
//! nothing then shows on it: allowed, as the plugin asked for it). The
//! light fades in as it is set and out over `FADE` once it is cleared.
//! With `reduce-motion`, nothing breathes (the light is just on) and
//! bounces are badges; a glow stays a glow.

use wl_shell_lua::AttentionStyle as Style;
use wl_shell_render::ui;
use wl_shell_ui::lerp;

use crate::config::AttentionConfig;

/// One pulse, seconds.
pub const PULSE: f64 = 1.2;
/// Fading in, and out once cleared, seconds.
pub const FADE: f64 = 0.3;
/// The most frames a second while the light changes.
pub const FPS: f64 = 60.0;
/// What a pulse sinks back to: the border's light, and the halo's
/// strength and reach.
const GLOW_LOW: f64 = 0.45;
const HALO_LOW: f64 = 0.35;
const REACH_LOW: f64 = 1.0 / 3.0;

/// `[attention]`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Settings {
    /// How far the halo reaches over the edge, logical pixels.
    pub halo_size: f64,
    /// Its peak opacity.
    pub halo_strength: f64,
    pub reduce_motion: bool,
}

impl Settings {
    pub fn new(c: &AttentionConfig) -> Self {
        Settings {
            halo_size: c.halo_size as f64,
            halo_strength: c.halo_strength,
            reduce_motion: c.reduce_motion,
        }
    }
}

/// An attention as the docks get it.
#[derive(Clone, Debug, PartialEq)]
pub struct Attention {
    /// Unique: a new one (even with the same key) is another.
    pub id: u64,
    pub style: Style,
    pub color: ui::Color,
    /// Pulses or hops; 0: for ever.
    pub pulses: u32,
    pub reveal: bool,
    /// The keys of the plugin's items (its standalone widgets, or the
    /// app it is the widget of).
    pub items: Vec<String>,
    /// When it was set, seconds (`anim::now`).
    pub since: f64,
}

impl Attention {
    /// How it shows: without motion, a bounce is a badge.
    pub fn style(&self, s: &Settings) -> Style {
        match (self.style, s.reduce_motion) {
            (Style::Bounce, true) => Style::Badge,
            (style, _) => style,
        }
    }

    /// Whether a shown dock's panel glows with it.
    pub fn glows_panel(&self, s: &Settings) -> bool {
        self.style(s) == Style::Pulse
    }

    /// Whether its items hop.
    pub fn hops(&self, s: &Settings) -> bool {
        self.style(s) == Style::Bounce
    }

    /// Whether its items get a dot.
    pub fn marks(&self, s: &Settings) -> bool {
        self.style(s) == Style::Badge
    }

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

    /// The panel's border and glow at `now`, 0 to 1.
    pub fn glow(&self, now: f64, s: &Settings) -> f64 {
        lerp(GLOW_LOW, 1.0, self.attention.pulse(now, s)) * self.envelope(now)
    }

    /// The halo at `now`: its opacity, and how much of `halo-size` it
    /// reaches over the edge.
    pub fn halo(&self, now: f64, s: &Settings) -> (f64, f64) {
        let p = self.attention.pulse(now, s);
        let alpha = s.halo_strength * lerp(HALO_LOW, 1.0, p) * self.envelope(now);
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

/// The latest of `lit` that `pick` takes: the latest still set, else the
/// latest fading out.
pub fn latest(lit: &[Lit], pick: impl Fn(&Lit) -> bool) -> Option<&Lit> {
    (lit.iter())
        .filter(|l| pick(l))
        .max_by_key(|l| (l.gone.is_none(), l.attention.id))
}

/// What a shown dock's panel glows with: the latest that does.
pub fn panel_light<'a>(lit: &'a [Lit], s: &Settings) -> Option<&'a Lit> {
    latest(lit, |l| l.attention.glows_panel(s))
}

/// What a hidden dock's halo shows: the latest it hasn't been shown
/// with (`seen`), whatever its style.
pub fn halo_light(lit: &[Lit], seen: impl Fn(u64) -> bool) -> Option<&Lit> {
    latest(lit, |l| !seen(l.attention.id))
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
            halo_size: 32.0,
            halo_strength: 0.6,
            reduce_motion: false,
        }
    }

    fn attention(id: u64, style: Style, pulses: u32, since: f64) -> Attention {
        Attention {
            id,
            style,
            color: ui::Color::Rgba(0xff0000ff),
            pulses,
            reveal: false,
            items: Vec::new(),
            since,
        }
    }

    fn close(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-9
    }

    #[test]
    fn pulses_then_stays_lit() {
        let s = settings();
        let a = attention(1, Style::Pulse, 3, 10.0);
        // Low, peak, low again, three times; then steady.
        assert!(close(a.pulse(10.0, &s), 0.0));
        assert!(close(a.pulse(10.0 + PULSE / 2.0, &s), 1.0));
        assert!(close(a.pulse(10.0 + PULSE, &s), 0.0));
        assert!(close(a.pulse(10.0 + 2.5 * PULSE, &s), 1.0));
        assert!(a.pulsing(10.0 + 2.9 * PULSE, &s));
        assert!(!a.pulsing(10.0 + 3.0 * PULSE, &s));
        assert_eq!(a.pulse(10.0 + 3.5 * PULSE, &s), 0.0);
        // For ever.
        let ever = attention(2, Style::Pulse, 0, 0.0);
        assert!(ever.pulsing(1000.0, &s));
        // Without motion: just on.
        let calm = Settings {
            reduce_motion: true,
            ..s
        };
        assert!(!ever.pulsing(0.1, &calm));
        assert_eq!(ever.pulse(0.6, &calm), 1.0);
        let bounce = attention(3, Style::Bounce, 3, 0.0);
        assert_eq!(bounce.style(&s), Style::Bounce);
        assert_eq!(bounce.style(&calm), Style::Badge);
        let glow = attention(4, Style::Glow, 1, 0.0);
        assert_eq!(
            (glow.style(&s), glow.style(&calm)),
            (Style::Glow, Style::Glow)
        );
    }

    #[test]
    fn the_light_fades_in_and_out() {
        let s = settings();
        let mut lit = Vec::new();
        let a = attention(1, Style::Pulse, 1, 0.0);
        sync(&mut lit, std::slice::from_ref(&a), 0.0);
        assert_eq!(lit[0].envelope(0.0), 0.0);
        assert!(close(lit[0].envelope(FADE / 2.0), 0.5));
        // Steady: the border lit low, the halo dim and a third of the way.
        let steady = 2.0 * PULSE;
        assert!(close(lit[0].glow(steady, &s), GLOW_LOW));
        let (alpha, reach) = lit[0].halo(steady, &s);
        assert!(close(alpha, 0.6 * HALO_LOW) && close(reach, REACH_LOW));
        // At a peak: full.
        let (alpha, reach) = lit[0].halo(PULSE / 2.0, &s);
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
        let a = attention(1, Style::Pulse, 1, 0.0);
        sync(&mut lit, std::slice::from_ref(&a), 0.0);
        sync(&mut lit, &[], 1.0);
        sync(&mut lit, std::slice::from_ref(&a), 1.1);
        assert_eq!(lit.len(), 1);
        assert_eq!(lit[0].gone, None);
    }

    #[test]
    fn the_latest_shows() {
        let mut lit = Vec::new();
        let a = attention(1, Style::Pulse, 1, 0.0);
        let b = attention(2, Style::Badge, 1, 1.0);
        let c = attention(3, Style::Pulse, 1, 2.0);
        sync(&mut lit, &[a.clone(), b.clone(), c.clone()], 2.0);
        let id = |l: Option<&Lit>| l.map(|l| l.attention.id);
        assert_eq!(id(latest(&lit, |_| true)), Some(3));
        let pulse = |l: &Lit| l.attention.style == Style::Pulse;
        // The latest pulse fading out gives way to one still set.
        sync(&mut lit, &[a.clone(), b.clone()], 3.0);
        assert_eq!(id(latest(&lit, pulse)), Some(1));
        sync(&mut lit, std::slice::from_ref(&b), 3.0);
        assert_eq!(id(latest(&lit, pulse)), Some(3));
        assert_eq!(id(latest(&lit, |_| true)), Some(2));
    }

    /// A glow lights the halo over a hidden dock, and nothing on a shown
    /// one: no panel glow, hop or dot.
    #[test]
    fn a_glow_is_only_the_halo() {
        for s in [
            settings(),
            Settings {
                reduce_motion: true,
                ..settings()
            },
        ] {
            let mut lit = Vec::new();
            let g = attention(1, Style::Glow, 1, 0.0);
            sync(&mut lit, std::slice::from_ref(&g), 0.0);
            let id = |l: Option<&Lit>| l.map(|l| l.attention.id);
            assert_eq!(id(halo_light(&lit, |_| false)), Some(1));
            assert_eq!(id(halo_light(&lit, |id| id == 1)), None, "shown with it");
            assert_eq!(id(panel_light(&lit, &s)), None);
            assert!(!g.hops(&s) && !g.marks(&s) && !g.glows_panel(&s));
            // It breathes its pulses as the others do.
            assert!(
                lit[0].halo(PULSE / 2.0, &s).0 > lit[0].halo(3.0 * PULSE, &s).0 || s.reduce_motion
            );
            // A pulse beside it still lights the panel.
            let p = attention(2, Style::Pulse, 1, 0.0);
            sync(&mut lit, &[g.clone(), p], 0.0);
            assert_eq!(id(panel_light(&lit, &s)), Some(2));
        }
    }
}
