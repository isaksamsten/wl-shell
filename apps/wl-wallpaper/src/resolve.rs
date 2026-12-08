//! The whole policy in one pure function: what an output shows, from the
//! config, the overrides and the scheme in use.

use std::path::PathBuf;
use std::time::Duration;

use wl_shell_config::Scheme;
use wl_shell_config::output::Ident;

use crate::config::{Config, Fit};
use crate::state::{State, Value};

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Source {
    Image(PathBuf),
    /// 0xRRGGBBff.
    Color(u32),
}

/// What an output shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Wallpaper {
    pub source: Source,
    /// Around and behind the image, and before it loads; with a color
    /// source, that color.
    pub color: u32,
    pub fit: Fit,
    /// The crossfade to it.
    pub transition: Duration,
}

impl std::fmt::Display for Source {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Source::Image(path) => write!(f, "{}", path.display()),
            Source::Color(c) => write!(f, "#{:06x}", c >> 8),
        }
    }
}

/// What the output `ident` shows in `scheme`; None if it is disabled.
/// The overrides in `state` win over the config.
pub fn resolve(config: &Config, state: &State, ident: &Ident, scheme: Scheme) -> Option<Wallpaper> {
    let keys = config.output_keys(ident)?;
    let theme = config.theme(scheme);
    let mut color = keys.color(scheme).unwrap_or(theme.color);
    let image = keys.image(scheme).or(theme.image.as_ref());
    let source = match state.lookup(scheme, ident) {
        Some(Value::Image(path)) => Source::Image(path.clone()),
        Some(Value::Color(c)) => {
            color = *c;
            Source::Color(*c)
        }
        None => match image {
            Some(path) => Source::Image(path.clone()),
            None => Source::Color(color),
        },
    };
    Some(Wallpaper {
        source,
        color,
        fit: keys.fit.unwrap_or(theme.fit),
        transition: Duration::from_millis(theme.transition.into()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use wl_shell_config::ConfigFile;
    use wl_shell_config::output::Pattern;

    fn config(s: &str) -> Config {
        <Config as ConfigFile>::parse(s).unwrap()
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

    fn image(p: &str) -> Source {
        Source::Image(p.into())
    }

    fn source(c: &Config, s: &State, ident: &Ident, scheme: Scheme) -> Option<Source> {
        resolve(c, s, ident, scheme).map(|w| w.source)
    }

    const EXAMPLE: &str = r#"
        [appearance]
        image = "/dark.jpg"
        color = "000000"
        transition = 250

        [appearance.light]
        image = "/light.jpg"
        color = "f0f0f0"
        fit = "contain"

        [outputs."Dell*"]
        image = "/wide-dark.jpg"
        light-image = "/wide-light.jpg"

        [outputs.DP-1]
        color = "102030"

        [outputs.eDP-1]
        enabled = false
    "#;

    #[test]
    fn defaults_are_black() {
        let w = resolve(&Config::default(), &State::default(), &boe(), Scheme::Dark).unwrap();
        assert_eq!(
            w,
            Wallpaper {
                source: Source::Color(0x000000ff),
                color: 0x000000ff,
                fit: Fit::Cover,
                transition: Duration::from_millis(400),
            }
        );
    }

    #[test]
    fn schemes_and_outputs() {
        let c = config(EXAMPLE);
        let s = State::default();
        let w = resolve(&c, &s, &dell(), Scheme::Dark).unwrap();
        assert_eq!(w.source, image("/wide-dark.jpg"));
        assert_eq!(w.color, 0x102030ff);
        assert_eq!(w.fit, Fit::Cover);
        assert_eq!(w.transition, Duration::from_millis(250));
        let w = resolve(&c, &s, &dell(), Scheme::Light).unwrap();
        assert_eq!(w.source, image("/wide-light.jpg"));
        // No light-color: the dark one.
        assert_eq!(w.color, 0x102030ff);
        assert_eq!(w.fit, Fit::Contain);
        // Disabled.
        assert_eq!(resolve(&c, &s, &boe(), Scheme::Dark), None);
        // An output no table matches.
        let other = Ident {
            name: Some("HDMI-A-1".into()),
            ..Ident::default()
        };
        assert_eq!(
            source(&c, &s, &other, Scheme::Light),
            Some(image("/light.jpg"))
        );
    }

    #[test]
    fn dark_only_output_keys_apply_to_both_schemes() {
        let c = config(
            "[appearance.light]\nimage = \"/light.jpg\"\n[outputs.DP-1]\nimage = \"/mine.jpg\"\n",
        );
        let s = State::default();
        assert_eq!(
            source(&c, &s, &dell(), Scheme::Light),
            Some(image("/mine.jpg"))
        );
        assert_eq!(
            source(&c, &s, &boe(), Scheme::Light),
            Some(image("/light.jpg"))
        );
        assert_eq!(
            source(&c, &s, &boe(), Scheme::Dark),
            Some(Source::Color(0x000000ff))
        );
    }

    #[test]
    fn a_pattern_as_output() {
        let c = config("output = \"DP-1\"\n[appearance]\nimage = \"/a.jpg\"\n");
        let s = State::default();
        assert_eq!(source(&c, &s, &dell(), Scheme::Dark), Some(image("/a.jpg")));
        assert_eq!(source(&c, &s, &boe(), Scheme::Dark), None);
    }

    #[test]
    fn overrides_win_and_reset_restores() {
        let c = config(EXAMPLE);
        let mut s = State::default();
        s.set(Scheme::Dark, None, Value::Image("/picked.jpg".into()));
        s.set(
            Scheme::Light,
            Some(Pattern::new("DP-1").unwrap()),
            Value::Color(0xffffffff),
        );
        assert_eq!(
            source(&c, &s, &dell(), Scheme::Dark),
            Some(image("/picked.jpg"))
        );
        let w = resolve(&c, &s, &dell(), Scheme::Light).unwrap();
        assert_eq!((w.source, w.color), (Source::Color(0xffffffff), 0xffffffff));
        // Disabled stays disabled.
        assert_eq!(resolve(&c, &s, &boe(), Scheme::Dark), None);

        s.reset(Scheme::Dark, None);
        assert_eq!(
            source(&c, &s, &dell(), Scheme::Dark),
            Some(image("/wide-dark.jpg"))
        );
        s.reset(Scheme::Light, Some(&Pattern::new("DP-1").unwrap()));
        assert_eq!(
            source(&c, &s, &dell(), Scheme::Light),
            Some(image("/wide-light.jpg"))
        );
    }

    #[test]
    fn display() {
        assert_eq!(image("/a b.jpg").to_string(), "/a b.jpg");
        assert_eq!(Source::Color(0x00ff00ff).to_string(), "#00ff00");
    }
}
