//! Settings from the config file (TOML).
//!
//! Looked up at `$XDG_CONFIG_HOME/wl-wallpaper/config.toml` (default
//! `~/.config/wl-wallpaper/config.toml`) unless `--config` names a file. A
//! missing default file means the defaults: black on every output.
//!
//! The wallpaper lives in `[appearance]`; `[appearance.dark]` and
//! `[appearance.light]` override its keys in the desktop's dark or light
//! mode (or the one `mode` forces). `[outputs.<pattern>]` tables are flat:
//! `image` and `color` for the dark scheme, `light-image` and
//! `light-color` for the light one (falling back to the dark ones), and
//! `fit` for both.
//!
//! Desktop widgets: `[desktop.<name>]` places a plugin (desktop.rs),
//! `[plugin.<name>]` gives a plugin's file and default options, and
//! `[widgets]` turns them off or sets their budget, the gap between
//! them and how much glass blurs the wallpaper. Their theme
//! (`font`, `text`, `accent`, …) is in `[appearance]` too, and follows
//! the wallpaper under each widget: `[appearance.dark]` over a dark one,
//! `[appearance.light]` over a light one.
//!
//! `[dashboard]` sets up the dashboard (dashboard.rs): the layer it goes
//! on, how long it takes to come in, how far its widgets zoom and the
//! tint over its blurred wallpaper.
//!
//! `[depth] enabled = true` lets placements with `behind = true` go
//! behind what is near in the wallpaper (depth.rs).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::{Deserialize, Deserializer};
use wl_shell_config::output::{self, Ident, Overlay, Tables, overlay_option};
use wl_shell_config::{ConfigFile, Mode, Scheme, de, file::resolve};
use wl_shell_plugins::PluginConfig;
use wl_shell_render::ui;

use crate::desktop::{Desktop, Placement};

pub type Appearance = wl_shell_config::Appearance<Theme>;

#[derive(Deserialize, Debug, Clone, PartialEq)]
#[serde(default, deny_unknown_fields, rename_all = "kebab-case")]
pub struct Config {
    /// Which outputs get a wallpaper: `"all"` or an output pattern.
    #[serde(deserialize_with = "output::mode::<_, { output::ALL | output::ONLY }>")]
    pub output: output::Mode,
    /// `[outputs.<pattern>]`: enabling and the wallpaper, per output.
    pub outputs: Tables<OutputKeys>,
    /// A blurred copy of the wallpaper on a second surface per output, in
    /// the namespace `wl-wallpaper-backdrop`, for niri's overview.
    pub backdrop: Option<Backdrop>,
    /// Keep the other scheme's wallpapers loaded, for an instant switch,
    /// at twice the memory.
    pub preload: bool,
    pub appearance: Appearance,
    /// `[desktop.<name>]`: desktop widgets, in the order of the file.
    pub desktop: Desktop,
    /// `[plugin.<name>]`: plugins' files and default options.
    pub plugin: BTreeMap<String, PluginConfig>,
    pub widgets: Widgets,
    /// `[dashboard]`; also available without it if a placement shows on
    /// it (see `Config::dashboard`).
    pub dashboard: Option<Dashboard>,
    pub depth: Depth,
}

/// `[depth]`.
#[derive(Deserialize, Debug, Clone, Copy, PartialEq, Eq, Default)]
#[serde(default, deny_unknown_fields, rename_all = "kebab-case")]
pub struct Depth {
    /// Wallpapers get depth maps (made by `wl-depth`), and placements
    /// with `behind` go behind what is near.
    pub enabled: bool,
}

/// `[dashboard]`.
#[derive(Deserialize, Debug, Clone, Copy, PartialEq)]
#[serde(default, deny_unknown_fields, rename_all = "kebab-case")]
pub struct Dashboard {
    pub layer: DashLayer,
    /// How long it takes to come in (and go), milliseconds.
    #[serde(deserialize_with = "de::duration")]
    pub transition: u32,
    /// How much larger its widgets start as they come in.
    #[serde(deserialize_with = "zoom")]
    pub zoom: f64,
    /// 0xRRGGBBAA over the blurred wallpaper.
    #[serde(deserialize_with = "de::color")]
    pub tint: u32,
}

impl Default for Dashboard {
    fn default() -> Self {
        Self {
            layer: DashLayer::Overlay,
            transition: 300,
            zoom: 1.08,
            tint: 0x00000040,
        }
    }
}

/// The layer the dashboard goes on: above everything (the dock too), or
/// below fullscreen windows and overlays.
#[derive(Deserialize, Debug, Clone, Copy, PartialEq, Eq, Default)]
#[serde(rename_all = "kebab-case")]
pub enum DashLayer {
    #[default]
    Overlay,
    Top,
}

fn zoom<'de, D: Deserializer<'de>>(d: D) -> Result<f64, D::Error> {
    use serde::de::Error;
    let z = f64::deserialize(d)?;
    if (0.5..=2.0).contains(&z) {
        Ok(z)
    } else {
        Err(D::Error::custom(format!("expected 0.5-2, got {z}")))
    }
}

/// `[widgets]`.
#[derive(Deserialize, Debug, Clone, PartialEq)]
#[serde(default, deny_unknown_fields, rename_all = "kebab-case")]
pub struct Widgets {
    pub enabled: bool,
    /// Lua instructions per hook call.
    #[serde(deserialize_with = "wl_shell_plugins::budget")]
    pub budget: u32,
    /// Animated nodes play.
    pub animations: bool,
    /// Between widgets stacked at one anchor, logical pixels.
    #[serde(deserialize_with = "de::px")]
    pub gap: u32,
    /// How much the wallpaper behind a glass box is blurred, logical
    /// pixels.
    #[serde(deserialize_with = "de::px")]
    pub glass_blur: u32,
}

impl Default for Widgets {
    fn default() -> Self {
        Self {
            enabled: true,
            budget: wl_shell_plugins::DEFAULT_BUDGET,
            animations: true,
            gap: 16,
            glass_blur: 24,
        }
    }
}

/// `backdrop = { blur, tint }`.
#[derive(Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub struct Backdrop {
    /// Logical pixels.
    #[serde(default = "default_blur", deserialize_with = "de::px")]
    pub blur: u32,
    /// 0xRRGGBBAA over the blurred image.
    #[serde(default, deserialize_with = "de::color")]
    pub tint: u32,
}

fn default_blur() -> u32 {
    24
}

impl Default for Config {
    fn default() -> Self {
        Self {
            output: output::Mode::All,
            outputs: Tables::default(),
            backdrop: None,
            preload: false,
            appearance: Appearance::default(),
            desktop: Desktop::default(),
            plugin: BTreeMap::new(),
            widgets: Widgets::default(),
            dashboard: None,
            depth: Depth::default(),
        }
    }
}

/// How an image fills its output.
#[derive(Deserialize, Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[serde(rename_all = "kebab-case")]
pub enum Fit {
    /// Fill the output, cropping the overflowing axis, centered.
    #[default]
    Cover,
    /// Fit inside, centered, `color` around it.
    Contain,
    /// Stretch to the output, ignoring the aspect ratio.
    Fill,
    /// One image pixel per buffer pixel, centered.
    Center,
    /// Repeat from the top left, one image pixel per buffer pixel.
    Tile,
}

impl Fit {
    pub fn name(self) -> &'static str {
        match self {
            Fit::Cover => "cover",
            Fit::Contain => "contain",
            Fit::Fill => "fill",
            Fit::Center => "center",
            Fit::Tile => "tile",
        }
    }
}

/// The keys of `[appearance]`, and of its `dark` and `light` tables.
#[derive(Deserialize, Debug, Clone, PartialEq)]
#[serde(default, deny_unknown_fields, rename_all = "kebab-case")]
pub struct Theme {
    /// The image file; without it, the output shows `color`. `~/` is
    /// expanded; relative paths are relative to the config file.
    pub image: Option<PathBuf>,
    /// Behind and around the image, and before it loads. Always opaque.
    #[serde(deserialize_with = "opaque_color")]
    pub color: u32,
    pub fit: Fit,
    /// Crossfade in milliseconds; 0: none.
    #[serde(deserialize_with = "de::duration")]
    pub transition: u32,
    /// Desktop widgets' font, and the size of their body text.
    pub font: Option<String>,
    #[serde(deserialize_with = "some_font_size")]
    pub font_size: Option<u32>,
    /// The icon theme of their icons (default: the desktop's).
    pub icon_theme: Option<String>,
    /// Their theme colors, RRGGBBAA (default: white on dark, black on
    /// light).
    #[serde(deserialize_with = "some_color")]
    pub text: Option<u32>,
    #[serde(deserialize_with = "some_color")]
    pub muted: Option<u32>,
    #[serde(deserialize_with = "some_color")]
    pub accent: Option<u32>,
    #[serde(deserialize_with = "some_color")]
    pub accent_text: Option<u32>,
    #[serde(deserialize_with = "some_color")]
    pub surface: Option<u32>,
    #[serde(deserialize_with = "some_color")]
    pub border: Option<u32>,
    #[serde(deserialize_with = "some_color")]
    pub hover: Option<u32>,
    #[serde(deserialize_with = "some_color")]
    pub pressed: Option<u32>,
    #[serde(deserialize_with = "some_color")]
    pub track: Option<u32>,
    #[serde(deserialize_with = "some_color")]
    pub divider: Option<u32>,
    #[serde(deserialize_with = "some_color")]
    pub card: Option<u32>,
    #[serde(deserialize_with = "some_color")]
    pub inset: Option<u32>,
    #[serde(deserialize_with = "some_color")]
    pub badge: Option<u32>,
    #[serde(deserialize_with = "some_color")]
    pub badge_text: Option<u32>,
}

impl Default for Theme {
    fn default() -> Self {
        Self {
            image: None,
            color: 0x000000ff,
            fit: Fit::Cover,
            transition: 400,
            font: None,
            font_size: None,
            icon_theme: None,
            text: None,
            muted: None,
            accent: None,
            accent_text: None,
            surface: None,
            border: None,
            hover: None,
            pressed: None,
            track: None,
            divider: None,
            card: None,
            inset: None,
            badge: None,
            badge_text: None,
        }
    }
}

impl Theme {
    /// The keys that make the wallpaper (not the widgets' theme).
    fn wallpaper(&self) -> (&Option<PathBuf>, u32, Fit, u32) {
        (&self.image, self.color, self.fit, self.transition)
    }

    /// The widgets' theme colors set, by their names in `ui`.
    fn colors(&self) -> [(ui::ThemeColor, Option<u32>); 14] {
        use ui::ThemeColor as C;
        [
            (C::Text, self.text),
            (C::Muted, self.muted),
            (C::Accent, self.accent),
            (C::AccentText, self.accent_text),
            (C::Surface, self.surface),
            (C::Border, self.border),
            (C::Hover, self.hover),
            (C::Pressed, self.pressed),
            (C::Track, self.track),
            (C::Divider, self.divider),
            (C::Card, self.card),
            (C::Inset, self.inset),
            (C::Badge, self.badge),
            (C::BadgeText, self.badge_text),
        ]
    }
}

/// The widgets' look over a dark wallpaper (the dock's) or a light one.
pub fn default_ui_theme(scheme: Scheme) -> ui::Theme {
    use ui::ThemeColor as C;
    let mut t = ui::Theme::default();
    if scheme == Scheme::Light {
        for (c, rgba) in [
            (C::Text, 0x1f1f1fff),
            (C::Muted, 0x1f1f1f99),
            (C::Accent, 0x0a64c8ff),
            (C::AccentText, 0xffffffff),
            (C::Surface, 0xf5f5f5eb),
            (C::Border, 0x0000001f),
            (C::Hover, 0x0000001a),
            (C::Pressed, 0x0000002e),
            (C::Track, 0x00000026),
            (C::Divider, 0x0000001f),
            (C::Card, 0x00000012),
            (C::Inset, 0x0000000d),
        ] {
            t.set(c, rgba);
        }
    }
    t
}

/// The keys an `[outputs.<pattern>]` table takes besides `enabled`.
#[derive(Deserialize, Debug, Clone, PartialEq, Default)]
#[serde(default, deny_unknown_fields, rename_all = "kebab-case")]
pub struct OutputKeys {
    /// The image in the dark scheme, and in the light one without
    /// `light-image`.
    pub image: Option<PathBuf>,
    pub light_image: Option<PathBuf>,
    #[serde(deserialize_with = "some_opaque_color")]
    pub color: Option<u32>,
    #[serde(deserialize_with = "some_opaque_color")]
    pub light_color: Option<u32>,
    pub fit: Option<Fit>,
}

impl Overlay for OutputKeys {
    fn overlay(&mut self, over: &Self) {
        overlay_option(&mut self.image, &over.image);
        overlay_option(&mut self.light_image, &over.light_image);
        overlay_option(&mut self.color, &over.color);
        overlay_option(&mut self.light_color, &over.light_color);
        overlay_option(&mut self.fit, &over.fit);
    }
}

impl OutputKeys {
    /// The image for `scheme`: light falls back to dark.
    pub fn image(&self, scheme: Scheme) -> Option<&PathBuf> {
        match scheme {
            Scheme::Dark => self.image.as_ref(),
            Scheme::Light => self.light_image.as_ref().or(self.image.as_ref()),
        }
    }

    /// The color for `scheme`: light falls back to dark.
    pub fn color(&self, scheme: Scheme) -> Option<u32> {
        match scheme {
            Scheme::Dark => self.color,
            Scheme::Light => self.light_color.or(self.color),
        }
    }
}

impl Config {
    /// The theme of `scheme`.
    pub fn theme(&self, scheme: Scheme) -> &Theme {
        match scheme {
            Scheme::Dark => &self.appearance.dark,
            Scheme::Light => &self.appearance.light,
        }
    }

    /// The scheme to use: `mode`, or with `auto`, the desktop's.
    pub fn scheme(&self, desktop: impl FnOnce() -> Scheme) -> Scheme {
        match self.appearance.mode {
            Mode::Dark => Scheme::Dark,
            Mode::Light => Scheme::Light,
            Mode::Auto => desktop(),
        }
    }

    /// Whether the config shows anything different in the dark and the
    /// light scheme. If not, `set` without `--scheme` sets both.
    pub fn follows_scheme(&self) -> bool {
        self.appearance.mode == Mode::Auto
            && (self.appearance.dark.wallpaper() != self.appearance.light.wallpaper()
                || (self.outputs.iter())
                    .any(|(_, t)| t.rest.light_image.is_some() || t.rest.light_color.is_some()))
    }

    /// How desktop widgets look over a wallpaper of `scheme`.
    pub fn ui_theme(&self, scheme: Scheme) -> Arc<ui::Theme> {
        let theme = self.theme(scheme);
        let mut t = default_ui_theme(scheme);
        if let Some(font) = &theme.font {
            t.font = font.clone();
        }
        if let Some(size) = theme.font_size {
            t.font_size = size as f32;
        }
        t.icon_theme = theme.icon_theme.clone();
        for (c, rgba) in theme.colors() {
            if let Some(rgba) = rgba {
                t.set(c, rgba);
            }
        }
        Arc::new(t)
    }

    /// The desktop widgets that show on the output `ident`: those whose
    /// `output` matches it, if it has a wallpaper and widgets are on; by
    /// their index in `desktop`.
    pub fn placements_on(&self, ident: &Ident) -> Vec<(usize, &str, &Placement)> {
        if !self.widgets.enabled || self.output_keys(ident).is_none() {
            return Vec::new();
        }
        (self.desktop.0.iter().enumerate())
            .filter(|(_, (_, p))| p.output.matches(ident))
            .map(|(i, (name, p))| (i, name.as_str(), p))
            .collect()
    }

    /// The `[outputs.…]` keys for `ident`, folded; None if the output is
    /// disabled.
    pub fn output_keys(&self, ident: &Ident) -> Option<OutputKeys> {
        self.outputs.resolve(&self.output, ident)
    }

    /// The dashboard's settings, if there is a dashboard: with a
    /// `[dashboard]` table, or a placement that shows on it.
    pub fn dashboard(&self) -> Option<Dashboard> {
        self.dashboard.or_else(|| {
            (self.widgets.enabled && self.desktop.0.iter().any(|(_, p)| p.show.on_dashboard()))
                .then(Dashboard::default)
        })
    }
}

impl ConfigFile for Config {
    const DIR: &'static str = "wl-wallpaper";

    fn apply_scheme(&mut self, desktop: &mut dyn FnMut() -> Scheme) {
        self.appearance.apply(desktop);
    }

    /// Images are relative to the config file.
    fn loaded(&mut self, path: &Path) {
        let home = std::env::var_os("HOME");
        let fix = |p: &mut Option<PathBuf>| {
            if let Some(image) = p {
                *image = resolve(image, path.parent(), home.as_deref());
            }
        };
        for theme in self.appearance.themes_mut() {
            fix(&mut theme.image);
        }
        for (_, table) in self.outputs.iter_mut() {
            fix(&mut table.rest.image);
            fix(&mut table.rest.light_image);
        }
    }
}

/// `wl_shell_core`'s identification of an output, as the config crate
/// matches patterns against it.
pub fn ident(ident: &wl_shell_core::output::Ident) -> Ident {
    Ident {
        name: ident.name.clone(),
        description: ident.description.clone(),
        make: ident.make.clone(),
        model: ident.model.clone(),
    }
}

/// A color, made opaque: nothing is behind a wallpaper.
fn opaque_color<'de, D: Deserializer<'de>>(d: D) -> Result<u32, D::Error> {
    de::color(d).map(|c| c | 0xff)
}

fn some_opaque_color<'de, D: Deserializer<'de>>(d: D) -> Result<Option<u32>, D::Error> {
    opaque_color(d).map(Some)
}

fn some_color<'de, D: Deserializer<'de>>(d: D) -> Result<Option<u32>, D::Error> {
    de::color(d).map(Some)
}

fn some_font_size<'de, D: Deserializer<'de>>(d: D) -> Result<Option<u32>, D::Error> {
    de::font_size(d).map(Some)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(s: &str) -> Result<Config, String> {
        <Config as ConfigFile>::parse(s)
    }

    fn dell() -> Ident {
        Ident {
            name: Some("DP-1".into()),
            description: Some("Dell Inc. DELL U3421WE 8XYZ (DP-1)".into()),
            make: "Dell Inc.".into(),
            model: "DELL U3421WE".into(),
        }
    }

    fn boe() -> Ident {
        Ident {
            name: Some("eDP-1".into()),
            description: Some("BOE 0x0BCA Unknown (eDP-1)".into()),
            make: "BOE".into(),
            model: "0x0BCA".into(),
        }
    }

    #[test]
    fn empty_is_default() {
        let c = parse("").unwrap();
        assert_eq!(c, Config::default());
        assert_eq!(c.appearance.dark, Theme::default());
        assert_eq!(c.output, output::Mode::All);
        assert!(!c.follows_scheme());
        assert_eq!(c.output_keys(&dell()), Some(OutputKeys::default()));
    }

    #[test]
    fn readme_example() {
        let readme = include_str!("../README.md");
        let start = readme.find("```toml\n").unwrap() + "```toml\n".len();
        let len = readme[start..].find("```").unwrap();
        let c = parse(&readme[start..start + len]).unwrap();
        assert!(c.follows_scheme());
        assert_eq!(c.appearance.light.color, 0xf0f0f0ff);
        assert!(c.output_keys(&boe()).is_none());
    }

    #[test]
    fn plan_example() {
        let c = parse(
            r#"
            output = "all"

            [appearance]
            image = "~/Pictures/wall-dark.jpg"
            color = "000000"
            fit = "cover"
            transition = 400

            [appearance.light]
            image = "~/Pictures/wall-light.jpg"
            color = "f0f0f0"

            [outputs."DP-1"]
            image = "~/Pictures/ultrawide-dark.jpg"
            light-image = "~/Pictures/ultrawide-light.jpg"

            [outputs.eDP-1]
            enabled = false
            "#,
        )
        .unwrap();
        let a = &c.appearance;
        assert_eq!(
            a.dark.image.as_deref(),
            Some(Path::new("~/Pictures/wall-dark.jpg"))
        );
        assert_eq!(
            a.light.image.as_deref(),
            Some(Path::new("~/Pictures/wall-light.jpg"))
        );
        assert_eq!((a.dark.color, a.light.color), (0x000000ff, 0xf0f0f0ff));
        assert_eq!((a.dark.transition, a.light.transition), (400, 400));
        let dp = c.output_keys(&dell()).unwrap();
        assert_eq!(
            dp.image(Scheme::Light),
            Some(&PathBuf::from("~/Pictures/ultrawide-light.jpg"))
        );
        assert!(c.output_keys(&boe()).is_none());
        assert!(c.follows_scheme());
    }

    #[test]
    fn light_keys_fall_back_to_dark() {
        let c = parse("[outputs.\"*\"]\nimage = \"a.png\"\ncolor = \"102030\"\n").unwrap();
        let k = c.output_keys(&dell()).unwrap();
        assert_eq!(k.image(Scheme::Light), Some(&PathBuf::from("a.png")));
        assert_eq!(k.color(Scheme::Light), Some(0x102030ff));
        // Only dark keys: the same in both schemes.
        assert!(!c.follows_scheme());
        let c = parse("[outputs.\"*\"]\nlight-color = \"ffffff\"\n").unwrap();
        assert!(c.follows_scheme());
        let k = c.output_keys(&dell()).unwrap();
        assert_eq!(k.color(Scheme::Dark), None);
        assert_eq!(k.color(Scheme::Light), Some(0xffffffff));
    }

    #[test]
    fn forced_mode_does_not_follow() {
        let c = parse("[appearance]\nmode = \"light\"\n[appearance.light]\ncolor = \"ffffff\"\n")
            .unwrap();
        assert!(!c.follows_scheme());
        assert_eq!(c.scheme(|| unreachable!()), Scheme::Light);
        let c = parse("[appearance.light]\ncolor = \"ffffff\"\n").unwrap();
        assert_eq!(c.scheme(|| Scheme::Dark), Scheme::Dark);
    }

    #[test]
    fn colors_are_opaque() {
        let c = parse("[appearance]\ncolor = \"10203000\"\n[outputs.x]\ncolor = \"#ff000080\"")
            .unwrap();
        assert_eq!(c.appearance.dark.color, 0x102030ff);
        assert_eq!(
            c.outputs.iter().next().unwrap().1.rest.color,
            Some(0xff0000ff)
        );
    }

    #[test]
    fn paths_resolve_relative_to_the_config() {
        let mut c = parse(
            "[appearance]\nimage = \"a.png\"\n[outputs.x]\nimage = \"/abs.png\"\nlight-image = \"b.png\"\n",
        )
        .unwrap();
        c.loaded(Path::new("/etc/wl/config.toml"));
        assert_eq!(
            c.appearance.dark.image.as_deref(),
            Some(Path::new("/etc/wl/a.png"))
        );
        let keys = &c.outputs.iter().next().unwrap().1.rest;
        assert_eq!(keys.image.as_deref(), Some(Path::new("/abs.png")));
        assert_eq!(
            keys.light_image.as_deref(),
            Some(Path::new("/etc/wl/b.png"))
        );
    }

    #[test]
    fn backdrop() {
        assert_eq!(parse("").unwrap().backdrop, None);
        let c = parse("backdrop = { blur = 40, tint = \"00000040\" }").unwrap();
        assert_eq!(
            c.backdrop,
            Some(Backdrop {
                blur: 40,
                tint: 0x00000040
            })
        );
        let c = parse("[backdrop]").unwrap();
        assert_eq!(c.backdrop, Some(Backdrop { blur: 24, tint: 0 }));
        assert!(parse("backdrop = { blur = -1 }").is_err());
        assert!(parse("backdrop = { radius = 3 }").is_err());
        assert!(parse("backdrop = true").is_err());
    }

    #[test]
    fn invalid() {
        let err = |s: &str| parse(s).is_err();
        assert!(err("output = \"focused\""));
        assert!(err("preload = 1"));
        assert!(err("image = \"a.png\""));
        assert!(err("unknown = 1"));
        assert!(err("[appearance]\nfit = \"stretch\""));
        assert!(err("[appearance]\ntransition = -1"));
        assert!(err("[appearance]\ntransition = 10001"));
        assert!(err("[appearance]\ncolor = \"red\""));
        assert!(err("[appearance.light]\nlight-image = \"a.png\""));
        assert!(err("[outputs.x]\ntransition = 3"));
        assert!(err("[outputs.x]\nlight-fit = \"cover\""));
        assert!(err("[outputs.x]\ncolor = 3"));
        assert!(!err("output = \"DP-1\"\n[outputs.\"*\"]\nfit = \"tile\""));
        assert!(err("[widgets]\nbudget = 1"));
        assert!(err("[widgets]\nunknown = 1"));
        assert!(err("[appearance]\ntext = \"white\""));
        assert!(err("[appearance]\nfont-size = 0"));
    }

    #[test]
    fn dashboard() {
        // None without a table or a placement on it.
        let c = parse("[desktop.clock]").unwrap();
        assert_eq!(c.dashboard(), None);
        // A placement on it brings it, with the defaults.
        let c = parse("[desktop.clock]\nshow = \"both\"").unwrap();
        assert_eq!(c.dashboard(), Some(Dashboard::default()));
        let c = parse("[widgets]\nenabled = false\n[desktop.clock]\nshow = \"both\"").unwrap();
        assert_eq!(c.dashboard(), None);
        // A table, alone.
        let c = parse(
            "[dashboard]\nlayer = \"top\"\ntransition = 500\nzoom = 1.2\ntint = \"10203080\"",
        )
        .unwrap();
        assert_eq!(
            c.dashboard(),
            Some(Dashboard {
                layer: DashLayer::Top,
                transition: 500,
                zoom: 1.2,
                tint: 0x10203080,
            })
        );
        assert_eq!(
            parse("[dashboard]").unwrap().dashboard(),
            Some(Dashboard::default())
        );
        let err = |s: &str| parse(s).is_err();
        assert!(err("[dashboard]\nlayer = \"bottom\""));
        assert!(err("[dashboard]\nzoom = 3"));
        assert!(err("[dashboard]\ntransition = -1"));
        assert!(err("[dashboard]\nblur = 3"));
    }

    #[test]
    fn depth_is_off_unless_asked_for() {
        assert!(!parse("").unwrap().depth.enabled);
        assert!(!parse("[depth]").unwrap().depth.enabled);
        assert!(parse("[depth]\nenabled = true").unwrap().depth.enabled);
        assert!(parse("[depth]\nthreshold = 0.3").is_err());
    }

    #[test]
    fn readme_depth() {
        let readme = include_str!("../README.md");
        let at = readme.find("## Depth").unwrap();
        let from = at + readme[at..].find("```toml\n").unwrap() + "```toml\n".len();
        let len = readme[from..].find("```").unwrap();
        let c = parse(&readme[from..from + len]).unwrap();
        assert!(c.depth.enabled);
        let clock = &c.desktop.0[0].1;
        let (dark, light) = (clock.with(Scheme::Dark), clock.with(Scheme::Light));
        assert!(dark.behind && light.behind && dark.anchor != light.anchor);
    }

    #[test]
    fn readme_dashboard() {
        let readme = include_str!("../README.md");
        let at = readme.find("## Dashboard").unwrap();
        let from = at + readme[at..].find("```toml\n").unwrap() + "```toml\n".len();
        let len = readme[from..].find("```").unwrap();
        let c = parse(&readme[from..from + len]).unwrap();
        assert_eq!(c.dashboard(), Some(Dashboard::default()));
    }

    #[test]
    fn desktop_widgets() {
        let c = parse(
            r#"
            [desktop.clock]
            output = "DP-1"
            [desktop.player]
            [plugin.clock]
            plugin = "my-clock"
            format = "%H"
            [widgets]
            gap = 8
            glass-blur = 40
            "#,
        )
        .unwrap();
        assert_eq!(c.widgets.gap, 8);
        assert_eq!(c.widgets.glass_blur, 40);
        assert_eq!(Widgets::default().glass_blur, 24);
        assert!(c.widgets.enabled);
        assert_eq!(c.plugin["clock"].plugin.as_deref(), Some("my-clock"));
        assert!(parse("[plugin.clock]\npath = '~/clock.lua'").is_err());
        let on = |i: &Ident| -> Vec<String> {
            c.placements_on(i)
                .iter()
                .map(|(_, n, _)| n.to_string())
                .collect()
        };
        assert_eq!(on(&dell()), ["clock", "player"]);
        assert_eq!(on(&boe()), ["player"]);
        // No wallpaper on an output, no widgets there either.
        let c = parse("[outputs.eDP-1]\nenabled = false\n[desktop.player]").unwrap();
        assert!(c.placements_on(&boe()).is_empty());
        assert_eq!(c.placements_on(&dell()).len(), 1);
        let c = parse("[widgets]\nenabled = false\n[desktop.player]").unwrap();
        assert!(c.placements_on(&dell()).is_empty());
    }

    #[test]
    fn widget_themes_follow_the_wallpapers_scheme() {
        use ui::ThemeColor as C;
        let c = parse("[appearance]\nfont = \"Inter\"\n[appearance.light]\ntext = \"102030\"\n")
            .unwrap();
        let (dark, light) = (c.ui_theme(Scheme::Dark), c.ui_theme(Scheme::Light));
        assert_eq!(dark.font, "Inter");
        assert_eq!(dark.get(C::Text), 0xffffffff);
        assert_eq!(light.get(C::Text), 0x102030ff);
        assert_eq!(
            light.get(C::Card),
            default_ui_theme(Scheme::Light).get(C::Card)
        );
        // Only the wallpaper's keys make `set` tell the schemes apart.
        assert!(!c.follows_scheme());
    }
}
