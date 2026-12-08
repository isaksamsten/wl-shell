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

use std::path::{Path, PathBuf};

use serde::{Deserialize, Deserializer};
use wl_shell_config::output::{self, Ident, Overlay, Tables, overlay_option};
use wl_shell_config::{ConfigFile, Mode, Scheme, de, file::resolve};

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
}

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
}

impl Default for Theme {
    fn default() -> Self {
        Self {
            image: None,
            color: 0x000000ff,
            fit: Fit::Cover,
            transition: 400,
        }
    }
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
            && (self.appearance.dark != self.appearance.light
                || (self.outputs.iter())
                    .any(|(_, t)| t.rest.light_image.is_some() || t.rest.light_color.is_some()))
    }

    /// The `[outputs.…]` keys for `ident`, folded; None if the output is
    /// disabled.
    pub fn output_keys(&self, ident: &Ident) -> Option<OutputKeys> {
        self.outputs.resolve(&self.output, ident)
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
    }
}
