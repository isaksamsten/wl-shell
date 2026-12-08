//! Overrides: what `wl-wallpaper set` chose, kept in
//! `$XDG_STATE_HOME/wl-wallpaper/state.toml` so it survives a restart.
//! They win over the config; `reset` removes them.
//!
//! ```toml
//! [dark]
//! "*" = "/home/me/Pictures/night.jpg"
//! DP-1 = "#202020"
//!
//! [light]
//! "*" = "/home/me/Pictures/day.jpg"
//! ```
//!
//! One table per scheme, mapping output patterns to an image path or a
//! `#RRGGBB` color. `"*"` is every output; of the patterns that match an
//! output, the most specific wins, as with `[outputs.<pattern>]`.

use std::fmt;
use std::path::{Path, PathBuf};

use wl_shell_config::Scheme;
use wl_shell_config::de::parse_color;
use wl_shell_config::file::resolve;
use wl_shell_config::output::{Ident, Pattern};

pub const FILE: &str = "state.toml";

/// The pattern `set` and `reset` use without `--output`.
pub const EVERY_OUTPUT: &str = "*";

/// What an override shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Value {
    Image(PathBuf),
    /// 0xRRGGBBff.
    Color(u32),
}

impl Value {
    /// `#RRGGBB` is a color; anything else a path, `~/` expanded and
    /// relative to `dir`.
    pub fn parse(s: &str, dir: Option<&Path>) -> Result<Self, String> {
        if s.starts_with('#') {
            return parse_color(s).map(|c| Value::Color(c | 0xff));
        }
        if s.trim().is_empty() {
            return Err("empty path".into());
        }
        let home = std::env::var_os("HOME");
        Ok(Value::Image(resolve(Path::new(s), dir, home.as_deref())))
    }
}

impl fmt::Display for Value {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Value::Image(path) => write!(f, "{}", path.display()),
            Value::Color(c) => write!(f, "#{:06x}", c >> 8),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct State {
    pub dark: Vec<(Pattern, Value)>,
    pub light: Vec<(Pattern, Value)>,
}

/// `$XDG_STATE_HOME/wl-wallpaper`, falling back to `~/.local/state`.
pub fn dir() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|h| Path::new(&h).join(".local/state")))?;
    Some(base.join("wl-wallpaper"))
}

pub fn scheme_name(scheme: Scheme) -> &'static str {
    match scheme {
        Scheme::Dark => "dark",
        Scheme::Light => "light",
    }
}

impl State {
    fn list(&self, scheme: Scheme) -> &Vec<(Pattern, Value)> {
        match scheme {
            Scheme::Dark => &self.dark,
            Scheme::Light => &self.light,
        }
    }

    fn list_mut(&mut self, scheme: Scheme) -> &mut Vec<(Pattern, Value)> {
        match scheme {
            Scheme::Dark => &mut self.dark,
            Scheme::Light => &mut self.light,
        }
    }

    /// Parse the file's text; what doesn't parse is skipped, with a
    /// warning. Relative paths are relative to `dir`.
    pub fn parse(text: &str, dir: Option<&Path>) -> (Self, Vec<String>) {
        let mut state = State::default();
        let mut warnings = Vec::new();
        let table: toml::Table = match toml::from_str(text) {
            Ok(table) => table,
            Err(e) => {
                warnings.push(e.to_string().trim_end().to_string());
                return (state, warnings);
            }
        };
        for (key, value) in table {
            let scheme = match key.as_str() {
                "dark" => Scheme::Dark,
                "light" => Scheme::Light,
                _ => {
                    warnings.push(format!("unknown key {key:?}"));
                    continue;
                }
            };
            let toml::Value::Table(entries) = value else {
                warnings.push(format!("{key}: expected a table"));
                continue;
            };
            for (pattern, value) in entries {
                let at = |e: &dyn fmt::Display| format!("[{key}] {pattern:?}: {e}");
                let parsed = Pattern::new(&pattern).and_then(|p| match &value {
                    toml::Value::String(s) => Ok((p, Value::parse(s, dir)?)),
                    _ => Err("expected a path or a #RRGGBB color".into()),
                });
                match parsed {
                    Ok(entry) => state.list_mut(scheme).push(entry),
                    Err(e) => warnings.push(at(&e)),
                }
            }
        }
        (state, warnings)
    }

    /// Read the state file at `path`; a missing file is no overrides.
    pub fn load(path: &Path) -> (Self, Vec<String>) {
        match std::fs::read_to_string(path) {
            Ok(text) => {
                let (state, warnings) = State::parse(&text, path.parent());
                let warnings = (warnings.into_iter())
                    .map(|w| format!("{}: {w}", path.display()))
                    .collect();
                (state, warnings)
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (State::default(), Vec::new()),
            Err(e) => (State::default(), vec![format!("{}: {e}", path.display())]),
        }
    }

    pub fn to_toml(&self) -> String {
        let mut root = toml::Table::new();
        for scheme in [Scheme::Dark, Scheme::Light] {
            let list = self.list(scheme);
            if list.is_empty() {
                continue;
            }
            let table: toml::Table = (list.iter())
                .map(|(p, v)| (p.as_str().to_string(), toml::Value::String(v.to_string())))
                .collect();
            root.insert(scheme_name(scheme).into(), toml::Value::Table(table));
        }
        toml::to_string(&root).unwrap_or_default()
    }

    /// Write the file at `path` atomically, creating its directory.
    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let tmp = path.with_extension("toml.tmp");
        std::fs::write(&tmp, self.to_toml())?;
        std::fs::rename(&tmp, path)
    }

    /// The override for `ident` in `scheme`: of the patterns that match,
    /// the most specific; of equal ones, the later.
    pub fn lookup(&self, scheme: Scheme, ident: &Ident) -> Option<&Value> {
        let mut best = None;
        for (pattern, value) in self.list(scheme) {
            if let Some(rank) = pattern.rank(ident)
                && best.is_none_or(|(r, _)| rank >= r)
            {
                best = Some((rank, value));
            }
        }
        best.map(|(_, v)| v)
    }

    /// Show `value` in `scheme` on the outputs `pattern` matches; None:
    /// on every output, replacing the overrides of single outputs.
    pub fn set(&mut self, scheme: Scheme, pattern: Option<Pattern>, value: Value) {
        let list = self.list_mut(scheme);
        let pattern = match pattern {
            Some(p) => p,
            None => {
                list.clear();
                Pattern::new(EVERY_OUTPUT).expect("valid")
            }
        };
        match list.iter_mut().find(|(p, _)| *p == pattern) {
            Some((_, v)) => *v = value,
            None => list.push((pattern, value)),
        }
    }

    /// Remove the override of `pattern` in `scheme`; None: all of the
    /// scheme's. Whether there was any.
    pub fn reset(&mut self, scheme: Scheme, pattern: Option<&Pattern>) -> bool {
        let list = self.list_mut(scheme);
        let before = list.len();
        match pattern {
            Some(pattern) => list.retain(|(p, _)| p != pattern),
            None => list.clear(),
        }
        list.len() != before
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pat(s: &str) -> Pattern {
        Pattern::new(s).unwrap()
    }

    fn ident(name: &str) -> Ident {
        Ident {
            name: Some(name.into()),
            description: Some(format!("Dell Inc. DELL U2720Q 8XYZ ({name})")),
            make: "Dell Inc.".into(),
            model: "DELL U2720Q".into(),
        }
    }

    fn image(p: &str) -> Value {
        Value::Image(p.into())
    }

    #[test]
    fn round_trip() {
        let mut state = State::default();
        state.set(Scheme::Dark, None, image("/a b/night.jpg"));
        state.set(Scheme::Dark, Some(pat("DP-1")), Value::Color(0x202020ff));
        state.set(Scheme::Light, Some(pat("Dell*")), image("/day.jpg"));
        let text = state.to_toml();
        let (back, warnings) = State::parse(&text, None);
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(back, state, "{text}");
        assert!(text.contains("\"#202020\""), "{text}");
        assert_eq!(State::default().to_toml(), "");
    }

    #[test]
    fn values() {
        assert_eq!(Value::parse("#102030", None), Ok(Value::Color(0x102030ff)));
        assert_eq!(
            Value::parse("#10203040", None),
            Ok(Value::Color(0x102030ff))
        );
        assert!(Value::parse("#xyz", None).is_err());
        assert!(Value::parse("", None).is_err());
        assert_eq!(
            Value::parse("a.png", Some(Path::new("/s"))),
            Ok(image("/s/a.png"))
        );
        assert_eq!(Value::Color(0x0a0b0cff).to_string(), "#0a0b0c");
    }

    #[test]
    fn unknown_and_broken() {
        let (state, warnings) = State::parse(
            "colour = 1\nlight = 3\n[dark]\n\"[\" = \"/a.png\"\nDP-1 = 5\nDP-2 = \"#zz\"\nDP-3 = \"/ok.png\"\n",
            None,
        );
        assert_eq!(warnings.len(), 5, "{warnings:?}");
        assert_eq!(state.dark, [(pat("DP-3"), image("/ok.png"))]);
        assert!(state.light.is_empty());

        let (state, warnings) = State::parse("not toml [", None);
        assert_eq!(state, State::default());
        assert_eq!(warnings.len(), 1);
    }

    #[test]
    fn missing_file_is_no_overrides() {
        let (state, warnings) = State::load(Path::new("/nonexistent/wl-wallpaper/state.toml"));
        assert_eq!(state, State::default());
        assert!(warnings.is_empty());
    }

    #[test]
    fn save_and_load() {
        let dir = std::env::temp_dir().join(format!("wl-wallpaper-state-{}", std::process::id()));
        let path = dir.join("sub").join(FILE);
        let mut state = State::default();
        state.set(Scheme::Light, None, Value::Color(0xffffffff));
        state.save(&path).unwrap();
        assert_eq!(State::load(&path), (state, Vec::new()));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn most_specific_wins() {
        let mut state = State::default();
        state.set(Scheme::Dark, None, image("/all.jpg"));
        state.set(Scheme::Dark, Some(pat("Dell*")), image("/dell.jpg"));
        state.set(Scheme::Dark, Some(pat("DP-1")), image("/dp1.jpg"));
        assert_eq!(
            state.lookup(Scheme::Dark, &ident("DP-1")),
            Some(&image("/dp1.jpg"))
        );
        assert_eq!(
            state.lookup(Scheme::Dark, &ident("DP-2")),
            Some(&image("/dell.jpg"))
        );
        assert_eq!(state.lookup(Scheme::Light, &ident("DP-1")), None);
        let other = Ident {
            name: Some("eDP-1".into()),
            ..Ident::default()
        };
        assert_eq!(state.lookup(Scheme::Dark, &other), Some(&image("/all.jpg")));
    }

    #[test]
    fn set_everywhere_replaces_single_outputs() {
        let mut state = State::default();
        state.set(Scheme::Dark, Some(pat("DP-1")), image("/dp1.jpg"));
        state.set(Scheme::Light, Some(pat("DP-1")), image("/dp1-light.jpg"));
        state.set(Scheme::Dark, None, image("/all.jpg"));
        assert_eq!(state.dark, [(pat("*"), image("/all.jpg"))]);
        assert_eq!(state.light.len(), 1);
        // The same pattern again replaces it in place.
        state.set(Scheme::Dark, Some(pat("DP-1")), image("/a.jpg"));
        state.set(Scheme::Dark, Some(pat("DP-1")), image("/b.jpg"));
        assert_eq!(state.dark.len(), 2);
        assert_eq!(
            state.lookup(Scheme::Dark, &ident("DP-1")),
            Some(&image("/b.jpg"))
        );
    }

    #[test]
    fn reset() {
        let mut state = State::default();
        state.set(Scheme::Dark, None, image("/all.jpg"));
        state.set(Scheme::Dark, Some(pat("DP-1")), image("/dp1.jpg"));
        assert!(!state.reset(Scheme::Dark, Some(&pat("DP-2"))));
        assert!(state.reset(Scheme::Dark, Some(&pat("DP-1"))));
        assert_eq!(
            state.lookup(Scheme::Dark, &ident("DP-1")),
            Some(&image("/all.jpg"))
        );
        assert!(state.reset(Scheme::Dark, None));
        assert!(!state.reset(Scheme::Dark, None));
        assert_eq!(state, State::default());
    }
}
