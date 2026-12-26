//! `[desktop.<name>]` placements of desktop widgets, and where they go on
//! an output. Pure, and tested.
//!
//! A placement puts a plugin on the outputs `output` matches, at an
//! `anchor` and a `margin` from the anchored edges. `width` and `height`
//! bound the tree (in pixels, or a percent of the output); `"auto"` takes
//! the tree's own size, up to the output's. The box is kept on the
//! output, so a large margin shrinks the widget instead of pushing it off
//! screen. Placements with the same anchor on one output stack away from
//! the edge in config order, `gap` apart; a placement whose plugin shows
//! items is an area (its whole box, taking no room in the stack). `show`
//! puts a widget on the desktop (the default), on the dashboard, or on
//! both; `behind` lets it go behind what is near in the wallpaper.
//! `[desktop.<name>.dark]` and `.light` override its `anchor`, `margin`
//! and `behind` with the dark or the light wallpaper. Every other key of
//! the table is an option for the plugin.

use std::borrow::Cow;
use std::collections::HashMap;

use serde::{Deserialize, Deserializer, de::Error as _};
use wl_shell_config::Scheme;
use wl_shell_config::output::{self, Mode, Modes};

/// Margin from the anchored edges when none is given, logical pixels.
pub const DEFAULT_MARGIN: u32 = 48;

/// Where on the output a widget goes.
#[derive(Deserialize, Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[serde(rename_all = "kebab-case")]
pub enum Anchor {
    TopLeft,
    Top,
    #[default]
    TopRight,
    Left,
    Center,
    Right,
    BottomLeft,
    Bottom,
    BottomRight,
}

/// Along one axis: at the start, the middle or the end.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Align {
    Start,
    Middle,
    End,
}

impl Anchor {
    /// As in the config (`frame.anchor`).
    pub fn name(self) -> &'static str {
        match self {
            Anchor::TopLeft => "top-left",
            Anchor::Top => "top",
            Anchor::TopRight => "top-right",
            Anchor::Left => "left",
            Anchor::Center => "center",
            Anchor::Right => "right",
            Anchor::BottomLeft => "bottom-left",
            Anchor::Bottom => "bottom",
            Anchor::BottomRight => "bottom-right",
        }
    }

    /// (horizontally, vertically)
    pub fn aligns(self) -> (Align, Align) {
        use Align::*;
        match self {
            Anchor::TopLeft => (Start, Start),
            Anchor::Top => (Middle, Start),
            Anchor::TopRight => (End, Start),
            Anchor::Left => (Start, Middle),
            Anchor::Center => (Middle, Middle),
            Anchor::Right => (End, Middle),
            Anchor::BottomLeft => (Start, End),
            Anchor::Bottom => (Middle, End),
            Anchor::BottomRight => (End, End),
        }
    }

    /// Which way widgets at this anchor stack: (dx, dy), away from the
    /// edge; down from the top and the middle, up from the bottom, and
    /// sideways from the middle of the left and right edges.
    fn stacks(self) -> (f64, f64) {
        match self {
            Anchor::Left => (1.0, 0.0),
            Anchor::Right => (-1.0, 0.0),
            Anchor::BottomLeft | Anchor::Bottom | Anchor::BottomRight => (0.0, -1.0),
            _ => (0.0, 1.0),
        }
    }
}

/// Where a widget shows: on the desktop, on the dashboard, or on both
/// (it moves onto the dashboard while that is open).
#[derive(Deserialize, Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[serde(rename_all = "kebab-case")]
pub enum Show {
    #[default]
    Desktop,
    Dashboard,
    Both,
}

impl Show {
    pub fn on_desktop(self) -> bool {
        self != Show::Dashboard
    }

    pub fn on_dashboard(self) -> bool {
        self != Show::Desktop
    }
}

/// A widget's width or height.
#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub enum Size {
    /// The tree's own, up to the output's.
    #[default]
    Auto,
    /// Logical pixels.
    Px(u32),
    /// Percent of the output's.
    Percent(f64),
}

impl<'de> Deserialize<'de> for Size {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Raw {
            Int(i64),
            Text(String),
        }
        match Raw::deserialize(d)? {
            Raw::Int(n) if (1..=100_000).contains(&n) => Ok(Size::Px(n as u32)),
            Raw::Text(s) if s.trim() == "auto" => Ok(Size::Auto),
            Raw::Text(s) => {
                let p = (s.trim().strip_suffix('%'))
                    .and_then(|p| p.trim().parse::<f64>().ok())
                    .filter(|p| *p > 0.0 && *p <= 100.0);
                p.map(Size::Percent).ok_or_else(|| {
                    D::Error::custom(format!(
                        "expected pixels, a percent (\"30%\") or \"auto\", got {s:?}"
                    ))
                })
            }
            Raw::Int(n) => Err(D::Error::custom(format!("expected 1-100000, got {n}"))),
        }
    }
}

impl Size {
    /// The bound on an output `out` long with `avail` left by the margins.
    fn bound(self, out: f64, avail: f64) -> f64 {
        match self {
            Size::Auto => avail,
            Size::Px(n) => n as f64,
            Size::Percent(p) => out * p / 100.0,
        }
        .min(avail)
    }
}

/// `margin = n`, `[v, h]` or `[t, r, b, l]`: as [t, r, b, l].
fn margin(v: toml::Value) -> Result<[u32; 4], String> {
    let px = |v: &toml::Value| match v.as_integer() {
        Some(n) if (0..=100_000).contains(&n) => Ok(n as u32),
        _ => Err(format!("expected pixels (0-100000), got {v}")),
    };
    match &v {
        toml::Value::Integer(_) => Ok([px(&v)?; 4]),
        toml::Value::Array(a) => match a.as_slice() {
            [v, h] => {
                let (v, h) = (px(v)?, px(h)?);
                Ok([v, h, v, h])
            }
            [t, r, b, l] => Ok([px(t)?, px(r)?, px(b)?, px(l)?]),
            _ => Err("expected n, [v, h] or [t, r, b, l]".into()),
        },
        _ => Err("expected n, [v, h] or [t, r, b, l]".into()),
    }
}

/// What a `[desktop.<name>.dark]` or `.light` table overrides.
#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub struct Override {
    pub anchor: Option<Anchor>,
    pub margin: Option<[u32; 4]>,
    pub behind: Option<bool>,
}

impl Override {
    fn read(mut t: toml::Table) -> Result<Self, String> {
        let over = Override {
            anchor: take(&mut t, "anchor")?,
            margin: take_margin(&mut t)?,
            behind: take(&mut t, "behind")?,
        };
        match t.keys().next() {
            None => Ok(over),
            Some(key) => Err(format!(
                "{key}: unknown key (expected anchor, margin or behind)"
            )),
        }
    }
}

/// `key` taken out of `t`.
fn take<T: serde::de::DeserializeOwned>(
    t: &mut toml::Table,
    key: &str,
) -> Result<Option<T>, String> {
    match t.remove(key) {
        None => Ok(None),
        Some(v) => (v.try_into()).map(Some).map_err(|e| format!("{key}: {e}")),
    }
}

fn take_margin(t: &mut toml::Table) -> Result<Option<[u32; 4]>, String> {
    (t.remove("margin").map(margin).transpose()).map_err(|e| format!("margin: {e}"))
}

/// A `[desktop.<name>]` table.
#[derive(Clone, Debug, PartialEq)]
pub struct Placement {
    /// The plugin it shows; default: the table's name.
    pub plugin: String,
    /// The outputs it is on: all, or those a pattern matches.
    pub output: Mode,
    pub anchor: Anchor,
    /// From the anchored edges: [top, right, bottom, left].
    pub margin: [u32; 4],
    pub width: Size,
    pub height: Size,
    /// How much the wallpaper behind it is darkened (or lightened), 0-1.
    pub dim: f64,
    /// On the desktop, the dashboard, or both.
    pub show: Show,
    /// Behind what is near in the wallpaper there, where that looks
    /// right (with `[depth] enabled`).
    pub behind: bool,
    /// What differs with the dark and the light wallpaper.
    pub dark: Override,
    pub light: Override,
    /// The rest: options for the plugin's `setup(opts)`.
    pub options: toml::Table,
}

impl Placement {
    /// The placement the table `name` describes.
    pub fn read(name: &str, mut t: toml::Table) -> Result<Self, String> {
        let plugin: Option<String> = take(&mut t, "plugin")?;
        let plugin = plugin.unwrap_or_else(|| name.to_string());
        if !wl_shell_plugins::name_ok(&plugin) {
            return Err(format!(
                "plugin: bad plugin name {plugin:?} (letters, digits, - and _)"
            ));
        }
        let output = match take::<String>(&mut t, "output")? {
            None => Mode::All,
            Some(s) => Mode::parse(&s, Modes::from_bits(output::ALL | output::ONLY))
                .map_err(|e| format!("output: {e}"))?,
        };
        let margin = take_margin(&mut t)?.unwrap_or([DEFAULT_MARGIN; 4]);
        let mut over = |scheme: &str| match t.remove(scheme) {
            None => Ok(Override::default()),
            Some(toml::Value::Table(o)) => Override::read(o).map_err(|e| format!("{scheme}.{e}")),
            Some(_) => Err(format!("{scheme}: expected a table")),
        };
        let (dark, light) = (over("dark")?, over("light")?);
        let dim = take::<f64>(&mut t, "dim")?.unwrap_or(0.0);
        if !(0.0..=1.0).contains(&dim) {
            return Err(format!("dim: expected 0-1, got {dim}"));
        }
        Ok(Placement {
            plugin,
            output,
            anchor: take(&mut t, "anchor")?.unwrap_or_default(),
            margin,
            width: take(&mut t, "width")?.unwrap_or_default(),
            height: take(&mut t, "height")?.unwrap_or_default(),
            dim,
            show: take(&mut t, "show")?.unwrap_or_default(),
            behind: take(&mut t, "behind")?.unwrap_or_default(),
            dark,
            light,
            options: t,
        })
    }

    /// The placement with the wallpaper of `scheme`: with that scheme's
    /// overrides (and then without options, which don't depend on it).
    pub fn with(&self, scheme: Scheme) -> Cow<'_, Placement> {
        let over = match scheme {
            Scheme::Dark => self.dark,
            Scheme::Light => self.light,
        };
        if over == Override::default() {
            return Cow::Borrowed(self);
        }
        Cow::Owned(Placement {
            plugin: self.plugin.clone(),
            output: self.output.clone(),
            anchor: over.anchor.unwrap_or(self.anchor),
            margin: over.margin.unwrap_or(self.margin),
            behind: over.behind.unwrap_or(self.behind),
            options: toml::Table::new(),
            ..*self
        })
    }
}

/// Every `[desktop.<name>]` table, in the order of the file.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct Desktop(pub Vec<(String, Placement)>);

impl<'de> Deserialize<'de> for Desktop {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let tables = toml::Table::deserialize(d)?;
        let mut out = Vec::new();
        for (name, v) in tables {
            if !wl_shell_plugins::name_ok(&name) {
                return Err(D::Error::custom(format!(
                    "[desktop.{name}]: bad name (letters, digits, - and _)"
                )));
            }
            let toml::Value::Table(t) = v else {
                return Err(D::Error::custom(format!("{name}: expected a table")));
            };
            let p = Placement::read(&name, t)
                .map_err(|e| D::Error::custom(format!("[desktop.{name}] {e}")))?;
            out.push((name, p));
        }
        Ok(Desktop(out))
    }
}

/// A rectangle in logical pixels.
#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

impl Rect {
    pub fn new(x: f64, y: f64, w: f64, h: f64) -> Self {
        Rect { x, y, w, h }
    }
}

/// Where a placement goes on an output.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Laid {
    /// The most the tree may take (`frame.w`, `frame.h`).
    pub bound: (f64, f64),
    /// Its box. With an `"auto"` size whose tree isn't painted yet, a
    /// guess (`known` is false).
    pub rect: Rect,
    pub known: bool,
}

/// Lay out `placements` (those on this output, in config order) on an
/// output `out` big (logical pixels), `gap` apart where they stack; the
/// painted size of each one's tree, by its index in `placements`, comes
/// from `tree`. Those `area` says yes to are areas for items: their
/// box is all they may take (`"auto"`: what the margins leave), and
/// they take no room where widgets stack.
pub fn layout(
    placements: &[&Placement],
    out: (f64, f64),
    gap: f64,
    tree: impl Fn(usize) -> Option<(f64, f64)>,
    area: impl Fn(usize) -> bool,
) -> Vec<Laid> {
    let (ow, oh) = (out.0.max(1.0), out.1.max(1.0));
    let mut stacked: HashMap<Anchor, f64> = HashMap::new();
    let mut laid = Vec::with_capacity(placements.len());
    for (i, p) in placements.iter().enumerate() {
        let [mt, mr, mb, ml] = p.margin.map(|m| m as f64);
        let avail = ((ow - ml - mr).max(1.0), (oh - mt - mb).max(1.0));
        let bound = (p.width.bound(ow, avail.0), p.height.bound(oh, avail.1));
        let is_area = area(i);
        let own = if is_area { Some(bound) } else { tree(i) };
        let pick = |size: Size, bound: f64, own: Option<f64>, guess: f64| match size {
            Size::Auto => own.map_or((bound.min(guess), false), |o| (o.min(bound), true)),
            _ => (bound, true),
        };
        let (w, kw) = pick(p.width, bound.0, own.map(|t| t.0), ow / 4.0);
        let (h, kh) = pick(p.height, bound.1, own.map(|t| t.1), oh / 4.0);
        let known = kw && kh;
        let (ha, va) = p.anchor.aligns();
        let place = |align: Align, len: f64, out: f64, start: f64, end: f64| match align {
            Align::Start => start,
            Align::Middle => (out - len) / 2.0 + (start - end) / 2.0,
            Align::End => out - end - len,
        };
        let mut x = place(ha, w, ow, ml, mr);
        let mut y = place(va, h, oh, mt, mb);
        // Only what shows takes room; an area neither takes any nor
        // moves for what does.
        if !is_area {
            let (dx, dy) = p.anchor.stacks();
            let offset = stacked.entry(p.anchor).or_default();
            x += dx * *offset;
            y += dy * *offset;
            if known {
                *offset += if dx != 0.0 { w } else { h } + gap;
            }
        }
        let x = x.clamp(0.0, (ow - w).max(0.0));
        let y = y.clamp(0.0, (oh - h).max(0.0));
        laid.push(Laid {
            bound,
            rect: Rect::new(x.round(), y.round(), w.round(), h.round()),
            known,
        });
    }
    laid
}

/// Where a tree `size` big goes in its box: at the box's side the anchor
/// is on.
pub fn tree_origin(rect: Rect, anchor: Anchor, size: (f64, f64)) -> (f64, f64) {
    let (ha, va) = anchor.aligns();
    let at = |align: Align, start: f64, len: f64, own: f64| match align {
        Align::Start => start,
        Align::Middle => start + ((len - own) / 2.0).round(),
        Align::End => start + len - own,
    };
    (
        at(ha, rect.x, rect.w, size.0),
        at(va, rect.y, rect.h, size.1),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(s: &str) -> Result<Desktop, String> {
        #[derive(Deserialize)]
        struct C {
            desktop: Desktop,
        }
        toml::from_str::<C>(s)
            .map(|c| c.desktop)
            .map_err(|e| e.to_string())
    }

    fn one(s: &str) -> Placement {
        read(&format!("[desktop.w]\n{s}")).unwrap().0.remove(0).1
    }

    #[test]
    fn reads_the_plan_example() {
        let d = read(
            r#"
            [desktop.clock]
            plugin = "clock"
            output = "DP-1"
            anchor = "top-right"
            margin = [48, 64]
            width = 360
            height = "auto"
            dim = 0.25
            format = "%H:%M"

            [desktop.agenda]
            width = "30%"
            "#,
        )
        .unwrap();
        let names: Vec<&str> = d.0.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(names, ["clock", "agenda"]);
        let c = &d.0[0].1;
        assert_eq!(c.margin, [48, 64, 48, 64]);
        assert_eq!((c.width, c.height), (Size::Px(360), Size::Auto));
        assert_eq!(c.dim, 0.25);
        assert!(matches!(c.output, Mode::Only(_)));
        assert_eq!(
            c.options.get("format").and_then(|v| v.as_str()),
            Some("%H:%M")
        );
        let a = &d.0[1].1;
        assert_eq!(a.plugin, "agenda");
        assert_eq!(a.width, Size::Percent(30.0));
        assert_eq!(a.output, Mode::All);
        assert_eq!(a.anchor, Anchor::TopRight);
        assert_eq!(a.margin, [DEFAULT_MARGIN; 4]);
    }

    #[test]
    fn margins_in_each_form() {
        assert_eq!(one("margin = 10").margin, [10; 4]);
        assert_eq!(one("margin = [1, 2]").margin, [1, 2, 1, 2]);
        assert_eq!(one("margin = [1, 2, 3, 4]").margin, [1, 2, 3, 4]);
        for bad in ["margin = [1, 2, 3]", "margin = -1", "margin = \"x\""] {
            assert!(read(&format!("[desktop.w]\n{bad}")).is_err(), "{bad}");
        }
    }

    #[test]
    fn where_it_shows() {
        assert_eq!(one("").show, Show::Desktop);
        let p = one("show = \"dashboard\"");
        assert_eq!(p.show, Show::Dashboard);
        assert!(!p.show.on_desktop() && p.show.on_dashboard());
        let p = one("show = \"both\"");
        assert!(p.show.on_desktop() && p.show.on_dashboard());
        // Not an option for the plugin.
        assert!(p.options.is_empty());
        assert!(
            read("[desktop.w]\nshow = \"never\"")
                .unwrap_err()
                .contains("show")
        );
    }

    #[test]
    fn places_per_scheme() {
        let p = one("anchor = \"bottom\"\nbehind = true\ndepth = 4\n\
             [desktop.w.light]\nanchor = \"top-right\"\nmargin = [1, 2]");
        // `depth` is an option (folders has one); the tables aren't.
        assert_eq!(p.options.keys().collect::<Vec<_>>(), ["depth"]);
        let dark = p.with(Scheme::Dark);
        assert_eq!((dark.anchor, dark.behind), (Anchor::Bottom, true));
        assert_eq!(dark.margin, [DEFAULT_MARGIN; 4]);
        let light = p.with(Scheme::Light);
        assert_eq!((light.anchor, light.behind), (Anchor::TopRight, true));
        assert_eq!(light.margin, [1, 2, 1, 2]);
        let p = one("behind = true\n[desktop.w.dark]\nbehind = false");
        assert!(!p.with(Scheme::Dark).behind && p.with(Scheme::Light).behind);
        // Without tables, both are the same.
        let p = one("anchor = \"left\"");
        assert!(!p.behind);
        assert_eq!(p.with(Scheme::Dark), p.with(Scheme::Light));
        let err = |s: &str| read(&format!("[desktop.w]\n{s}")).unwrap_err();
        assert!(err("[desktop.w.dark]\ndim = 0.2").contains("dark.dim"));
        assert!(err("[desktop.w.light]\nanchor = \"x\"").contains("light.anchor"));
        assert!(err("light = 3").contains("expected a table"));
        assert!(err("behind = 0.3").contains("behind"));
    }

    #[test]
    fn invalid() {
        let err = |s: &str| read(s).unwrap_err();
        assert!(err("[desktop.w]\nanchor = \"middle\"").contains("anchor"));
        assert!(err("[desktop.w]\nwidth = \"wide\"").contains("width"));
        assert!(err("[desktop.w]\nwidth = \"0%\"").contains("width"));
        assert!(err("[desktop.w]\ndim = 2").contains("dim"));
        assert!(err("[desktop.w]\noutput = \"focused\"").contains("output"));
        assert!(err("[desktop.w]\nplugin = \"../x\"").contains("plugin"));
        assert!(err("[desktop.\"a b\"]").contains("bad name"));
        assert!(err("[desktop]\nw = 1").contains("expected a table"));
    }

    fn at(anchor: Anchor) -> Placement {
        Placement {
            plugin: "p".into(),
            output: Mode::All,
            anchor,
            margin: [10, 20, 30, 40],
            width: Size::Px(100),
            height: Size::Px(50),
            dim: 0.0,
            show: Show::Desktop,
            behind: false,
            dark: Override::default(),
            light: Override::default(),
            options: toml::Table::new(),
        }
    }

    fn rect(p: &Placement) -> Rect {
        layout(&[p], (1000.0, 500.0), 16.0, |_| None, |_| false)[0].rect
    }

    #[test]
    fn every_anchor() {
        use Anchor::*;
        let cases = [
            (TopLeft, (40.0, 10.0)),
            (Top, (460.0, 10.0)),
            (TopRight, (880.0, 10.0)),
            (Left, (40.0, 215.0)),
            (Center, (460.0, 215.0)),
            (Right, (880.0, 215.0)),
            (BottomLeft, (40.0, 420.0)),
            (Bottom, (460.0, 420.0)),
            (BottomRight, (880.0, 420.0)),
        ];
        for (anchor, (x, y)) in cases {
            assert_eq!(
                rect(&at(anchor)),
                Rect::new(x, y, 100.0, 50.0),
                "{anchor:?}"
            );
        }
    }

    #[test]
    fn auto_and_percent_sizes() {
        let mut p = at(Anchor::TopLeft);
        p.width = Size::Percent(50.0);
        p.height = Size::Auto;
        let l = layout(
            &[&p],
            (1000.0, 500.0),
            0.0,
            |_| Some((300.0, 80.0)),
            |_| false,
        )[0];
        assert_eq!(l.rect, Rect::new(40.0, 10.0, 500.0, 80.0));
        // The bound of "auto" is what the margins leave.
        assert_eq!(l.bound, (500.0, 460.0));
        assert!(l.known);
        // Before the tree is painted: a guess, and not known.
        let l = layout(&[&p], (1000.0, 500.0), 0.0, |_| None, |_| false)[0];
        assert!(!l.known);
        assert_eq!(l.rect.h, 125.0);
        // A tree larger than the bound is cut to it.
        let l = layout(
            &[&p],
            (1000.0, 500.0),
            0.0,
            |_| Some((300.0, 900.0)),
            |_| false,
        )[0];
        assert_eq!(l.rect.h, 460.0);
    }

    #[test]
    fn stacking_at_one_anchor() {
        let a = at(Anchor::TopRight);
        let b = at(Anchor::TopRight);
        let c = at(Anchor::BottomLeft);
        let d = at(Anchor::Right);
        let l = layout(
            &[&a, &b, &c, &d, &at(Anchor::Right)],
            (1000.0, 500.0),
            16.0,
            |_| None,
            |_| false,
        );
        assert_eq!(l[0].rect.y, 10.0);
        assert_eq!(l[1].rect.y, 10.0 + 50.0 + 16.0);
        assert_eq!(l[2].rect.y, 420.0);
        // Sideways from the right edge's middle.
        assert_eq!(l[3].rect.x, 880.0);
        assert_eq!(l[4].rect.x, 880.0 - 116.0);
        assert_eq!(l[3].rect.y, l[4].rect.y);
        // Bottom ones stack upwards.
        let l = layout(&[&c, &c], (1000.0, 500.0), 16.0, |_| None, |_| false);
        assert_eq!(l[1].rect.y, 420.0 - 66.0);
        // An auto widget not painted yet takes no room.
        let mut e = at(Anchor::TopRight);
        e.height = Size::Auto;
        let l = layout(&[&e, &a], (1000.0, 500.0), 16.0, |_| None, |_| false);
        assert_eq!(l[1].rect.y, 10.0);
    }

    #[test]
    fn an_area_takes_no_room_where_widgets_stack() {
        let mut area = at(Anchor::TopRight);
        area.width = Size::Auto;
        area.height = Size::Percent(100.0);
        let clock = at(Anchor::TopRight);
        let l = layout(
            &[&area, &clock],
            (1000.0, 500.0),
            16.0,
            |_| None,
            |i| i == 0,
        );
        // All the margins leave, known before anything is painted.
        assert_eq!(l[0].rect, Rect::new(40.0, 10.0, 940.0, 460.0));
        assert!(l[0].known);
        // The clock after it, as if it weren't there.
        assert_eq!(l[1].rect, Rect::new(880.0, 10.0, 100.0, 50.0));
        // Nor does an area move for a widget before it.
        let l = layout(
            &[&clock, &area],
            (1000.0, 500.0),
            16.0,
            |_| None,
            |i| i == 1,
        );
        assert_eq!(l[1].rect.y, 10.0);
    }

    #[test]
    fn clamped_on_a_small_output() {
        let mut p = at(Anchor::TopRight);
        p.margin = [300, 300, 300, 300];
        p.width = Size::Px(400);
        let l = layout(&[&p], (500.0, 400.0), 0.0, |_| None, |_| false)[0];
        // The margins leave nothing: it shrinks, and stays on the output.
        assert!(l.rect.w <= 1.0);
        assert!(l.rect.x >= 0.0 && l.rect.x + l.rect.w <= 500.0);
        assert!(l.rect.y >= 0.0 && l.rect.y + l.rect.h <= 400.0);
        // A stack that runs off the bottom stays on it.
        let q = at(Anchor::TopLeft);
        let l = layout(&[&q; 12], (1000.0, 500.0), 16.0, |_| None, |_| false);
        assert!(l.iter().all(|l| l.rect.y + l.rect.h <= 500.0));
    }

    #[test]
    fn trees_sit_at_the_anchored_side_of_their_box() {
        let r = Rect::new(100.0, 100.0, 300.0, 100.0);
        assert_eq!(
            tree_origin(r, Anchor::TopRight, (100.0, 40.0)),
            (300.0, 100.0)
        );
        assert_eq!(
            tree_origin(r, Anchor::Center, (100.0, 40.0)),
            (200.0, 130.0)
        );
        assert_eq!(
            tree_origin(r, Anchor::BottomLeft, (100.0, 40.0)),
            (100.0, 160.0)
        );
    }
}
