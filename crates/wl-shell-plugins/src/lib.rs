//! Finding plugins and their options, the same way in every host of
//! wl-shell-lua plugins (wl-dock, and wl-wallpaper's desktop widgets).
//!
//! A plugin `name` is looked up as `[plugin.<name>] path` if the config
//! sets one (`~/` expands; relative to the config's folder), else as
//! `plugins/<name>.lua` next to the config file (`plugin_dir`), else
//! among the host's bundled plugins. A placement's options are its
//! plugin table's, with its own over them (`Plugins::options`).
//!
//! Each host bundles only its own plugins (wl-dock's in
//! `apps/wl-dock/plugins/`), but the modules plugins `require` are
//! shared: every host gives the runtime `MODULES`. They reach the host
//! through `shell`, never a host's own name.
//!
//! The `[widgets]` table differs per host; what its hosts share of it is
//! the instruction budget's bounds (`budget`).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::{Deserialize, Deserializer};
use wl_shell_lua::Source;

/// Lua instructions per hook call, unless `[widgets] budget` says.
pub const DEFAULT_BUDGET: u32 = 1_000_000;

/// Modules built into every host that plugins `require`, by name
/// (`Settings::modules`).
pub const MODULES: &[(&str, &str)] = &[
    ("anim", include_str!("../modules/anim.lua")),
    ("mpris", include_str!("../modules/mpris.lua")),
];

/// A `[plugin.<name>]` table.
#[derive(Deserialize, Debug, Clone, PartialEq, Default)]
#[serde(default)]
pub struct PluginConfig {
    /// The plugin's file; default: `plugins/<name>.lua` next to the
    /// config, else a bundled plugin of that name.
    pub path: Option<String>,
    /// The rest: options for `setup(opts)`.
    #[serde(flatten)]
    pub options: toml::Table,
}

/// Whether `name` can name a plugin (and its file).
pub fn name_ok(name: &str) -> bool {
    !name.is_empty() && (name.chars()).all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// `[widgets] budget`: Lua instructions per hook call, within bounds.
pub fn budget<'de, D: Deserializer<'de>>(d: D) -> Result<u32, D::Error> {
    wl_shell_config::de::bounded(d, 10_000, 1_000_000_000)
}

/// Where plugins live: `plugins` next to the config file.
pub fn plugin_dir(config_path: Option<&Path>) -> Option<PathBuf> {
    Some(config_path?.parent()?.join("plugins"))
}

/// `t` as JSON, for `setup(opts)`.
pub fn json(t: &toml::Table) -> serde_json::Value {
    serde_json::to_value(t).unwrap_or_else(|_| serde_json::Value::Object(Default::default()))
}

/// Where a host's plugins come from.
#[derive(Clone, Copy, Debug)]
pub struct Plugins<'a> {
    /// The config's `[plugin.<name>]` tables.
    pub tables: &'a BTreeMap<String, PluginConfig>,
    /// Its `plugins` folder (`plugin_dir`).
    pub dir: Option<&'a Path>,
    /// The host's bundled plugins: (name, code).
    pub bundled: &'a [(&'a str, &'a str)],
}

impl Plugins<'_> {
    /// The file plugin `name` is looked for in first: `[plugin.<name>]
    /// path` (`~/` expands; relative to the config's folder), else
    /// `<dir>/<name>.lua`.
    pub fn user_path(&self, name: &str) -> Option<PathBuf> {
        let explicit = self.tables.get(name).and_then(|p| p.path.as_deref());
        match explicit {
            Some(path) => {
                let base = self.dir.and_then(Path::parent);
                let home = std::env::var_os("HOME");
                Some(wl_shell_config::file::resolve(
                    Path::new(path.trim()),
                    base,
                    home.as_deref(),
                ))
            }
            None => Some(self.dir?.join(format!("{name}.lua"))),
        }
    }

    /// Where plugin `name`'s code comes from: its file if there is one
    /// (or `path` names it), else the bundled plugin, else the file it
    /// would be (which fails to load until it exists).
    pub fn source(&self, name: &str) -> Option<Source> {
        let user = self.user_path(name);
        let explicit = (self.tables.get(name)).is_some_and(|p| p.path.is_some());
        if let Some(path) = &user
            && (explicit || path.exists())
        {
            return Some(Source::File(path.clone()));
        }
        match self.bundled.iter().find(|(n, _)| *n == name) {
            Some((n, code)) => Some(Source::Code {
                name: n.to_string(),
                code: Arc::from(*code),
            }),
            None => user.map(Source::File),
        }
    }

    /// The files to watch for the plugins `names`: each one's own file,
    /// whether or not it exists yet (one appearing replaces the bundled
    /// plugin). Bad names are left out.
    pub fn watched<'n>(&self, names: impl IntoIterator<Item = &'n str>) -> Vec<PathBuf> {
        let mut paths: Vec<PathBuf> = (names.into_iter())
            .filter(|n| name_ok(n))
            .filter_map(|name| self.user_path(name))
            .collect();
        paths.sort();
        paths.dedup();
        paths
    }

    /// `[plugin.<plugin>]`'s options, with a placement's `own` over
    /// them, for `setup(opts)`.
    pub fn options(&self, plugin: &str, own: &toml::Table) -> serde_json::Value {
        let mut options = (self.tables.get(plugin))
            .map(|p| p.options.clone())
            .unwrap_or_default();
        options.extend(own.clone());
        json(&options)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tables(s: &str) -> BTreeMap<String, PluginConfig> {
        #[derive(Deserialize)]
        struct Config {
            #[serde(default)]
            plugin: BTreeMap<String, PluginConfig>,
        }
        toml::from_str::<Config>(s).unwrap().plugin
    }

    const BUNDLED: &[(&str, &str)] = &[("clock", "return {}")];

    #[test]
    fn lookup() {
        let dir = std::env::temp_dir().join(format!("wl-shell-plugins-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let t = tables(
            r#"
            [plugin.mine]
            path = "elsewhere/mine.lua"
            "#,
        );
        let p = Plugins {
            tables: &t,
            dir: Some(&dir),
            bundled: BUNDLED,
        };
        // A user file replaces the bundled one.
        assert!(matches!(p.source("clock"), Some(Source::Code { .. })));
        std::fs::write(dir.join("clock.lua"), "return {}").unwrap();
        assert_eq!(p.source("clock"), Some(Source::File(dir.join("clock.lua"))));
        // `path` is relative to the config's folder, even if missing.
        let base = dir.parent().unwrap();
        assert_eq!(
            p.source("mine"),
            Some(Source::File(base.join("elsewhere/mine.lua")))
        );
        // Unknown: the file it would be.
        assert_eq!(p.source("other"), Some(Source::File(dir.join("other.lua"))));
        let nowhere = Plugins { dir: None, ..p };
        assert_eq!(nowhere.source("other"), None);
        assert_eq!(
            p.watched(["mine", "clock", "../bad", "clock"]),
            [base.join("elsewhere/mine.lua"), dir.join("clock.lua")]
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_placements_options_go_over_its_plugin_tables() {
        let t = tables(
            r#"
            [plugin.clock]
            path = "x.lua"
            format = "%H"
            zone = "UTC"
            "#,
        );
        let p = Plugins {
            tables: &t,
            dir: None,
            bundled: &[],
        };
        let own: toml::Table = toml::from_str("format = '%M'").unwrap();
        let o = p.options("clock", &own);
        assert_eq!(o, serde_json::json!({"format": "%M", "zone": "UTC"}));
        assert_eq!(
            p.options("other", &own),
            serde_json::json!({"format": "%M"})
        );
    }

    /// Shared modules work in every host: they never name one.
    #[test]
    fn modules_go_through_shell() {
        for (name, code) in MODULES {
            assert!(name_ok(name));
            for host in ["dock", "wallpaper"] {
                let used = code.match_indices(host).any(|(i, _)| {
                    let before = code[..i].chars().next_back();
                    let after = code[i + host.len()..].chars().next();
                    !before.is_some_and(|c| c.is_alphanumeric() || c == '_' || c == '.')
                        && matches!(after, Some('.' | '[' | ':'))
                });
                assert!(!used, "module {name} uses `{host}`; use `shell`");
            }
        }
    }

    #[test]
    fn names() {
        assert!(name_ok("clock") && name_ok("my-clock_2"));
        assert!(!name_ok("") && !name_ok("../x") && !name_ok("a.b") && !name_ok("a b"));
        assert_eq!(
            plugin_dir(Some(Path::new("/c/wl-dock/config.toml"))),
            Some(PathBuf::from("/c/wl-dock/plugins"))
        );
    }
}
