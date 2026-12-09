//! Finding plugins and their options, the same way in every host of
//! wl-shell-lua plugins (wl-dock, and wl-wallpaper's desktop widgets).
//!
//! A plugin `name` is looked up as `[plugin.<name>] path` if the config
//! sets one (`~/` expands; relative to the config's folder), else as
//! `<name>.lua` in the first folder of the search path that has it
//! (`Dirs`): `plugins/` next to the host's config file, for that host
//! alone, then the folder every host shares (`shared_dir`:
//! `~/.config/wl-shell/plugins`), else among the host's bundled
//! plugins. A placement's options are its plugin table's, with its own
//! over them (`Plugins::options`).
//!
//! Each host bundles only its own plugins (wl-dock's in
//! `apps/wl-dock/plugins/`), but the modules plugins `require` are
//! shared: every host gives the runtime `MODULES`, and `shared_dir` as a
//! folder to `require` from. They reach the host through `shell`, never
//! a host's own name.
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

/// The folder of plugins every host looks in, after its own:
/// `$XDG_CONFIG_HOME/wl-shell/plugins` (default
/// `~/.config/wl-shell/plugins`).
pub fn shared_dir() -> Option<PathBuf> {
    let config = wl_shell_config::file::default_path("wl-shell")?;
    Some(config.parent()?.join("plugins"))
}

/// `t` as JSON, for `setup(opts)`.
pub fn json(t: &toml::Table) -> serde_json::Value {
    serde_json::to_value(t).unwrap_or_else(|_| serde_json::Value::Object(Default::default()))
}

/// Where a host looks for plugin files.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Dirs {
    /// The config file's folder: `[plugin.<name>] path` is relative to
    /// it.
    pub config: Option<PathBuf>,
    /// The folders `<name>.lua` is looked for in, in order.
    pub search: Vec<PathBuf>,
}

impl Dirs {
    /// A host's: `plugins` next to its config file, then the shared
    /// folder (`shared_dir`).
    pub fn new(config_path: Option<&Path>) -> Self {
        Self::with(config_path, shared_dir())
    }

    /// `plugins` next to the config file at `config_path`, then
    /// `shared` (if it is another folder).
    pub fn with(config_path: Option<&Path>, shared: Option<PathBuf>) -> Self {
        let config = config_path.and_then(Path::parent).map(Path::to_path_buf);
        let mut search: Vec<PathBuf> = config.iter().map(|c| c.join("plugins")).collect();
        search.extend(shared.filter(|s| !search.contains(s)));
        Dirs { config, search }
    }
}

/// Where a host's plugins come from.
#[derive(Clone, Copy, Debug)]
pub struct Plugins<'a> {
    /// The config's `[plugin.<name>]` tables.
    pub tables: &'a BTreeMap<String, PluginConfig>,
    /// Its folders (`Dirs`).
    pub dirs: &'a Dirs,
    /// The host's bundled plugins: (name, code).
    pub bundled: &'a [(&'a str, &'a str)],
}

impl Plugins<'_> {
    /// `[plugin.<name>] path`, if set (`~/` expands; relative to the
    /// config's folder).
    fn explicit(&self, name: &str) -> Option<PathBuf> {
        let path = self.tables.get(name)?.path.as_deref()?;
        let home = std::env::var_os("HOME");
        Some(wl_shell_config::file::resolve(
            Path::new(path.trim()),
            self.dirs.config.as_deref(),
            home.as_deref(),
        ))
    }

    /// The files plugin `name` is looked for in, in order: `[plugin.<name>]
    /// path` alone, else `<name>.lua` in each folder of the search path.
    pub fn user_paths(&self, name: &str) -> Vec<PathBuf> {
        match self.explicit(name) {
            Some(path) => vec![path],
            None => (self.dirs.search.iter())
                .map(|dir| dir.join(format!("{name}.lua")))
                .collect(),
        }
    }

    /// Where plugin `name`'s code comes from: `path` if set, else the
    /// first of its files that exists, else the bundled plugin, else the
    /// file it would be in the first folder (which fails to load until
    /// it exists).
    pub fn source(&self, name: &str) -> Option<Source> {
        if let Some(path) = self.explicit(name) {
            return Some(Source::File(path));
        }
        let paths = self.user_paths(name);
        if let Some(path) = paths.iter().find(|p| p.exists()) {
            return Some(Source::File(path.clone()));
        }
        match self.bundled.iter().find(|(n, _)| *n == name) {
            Some((n, code)) => Some(Source::Code {
                name: n.to_string(),
                code: Arc::from(*code),
            }),
            None => paths.into_iter().next().map(Source::File),
        }
    }

    /// The files to watch for the plugins `names`: each one's files in
    /// every folder, whether or not they exist yet (one appearing
    /// replaces a bundled plugin, or one further along the path). Bad
    /// names are left out.
    pub fn watched<'n>(&self, names: impl IntoIterator<Item = &'n str>) -> Vec<PathBuf> {
        let mut paths: Vec<PathBuf> = (names.into_iter())
            .filter(|n| name_ok(n))
            .flat_map(|name| self.user_paths(name))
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
        let root = std::env::temp_dir().join(format!("wl-shell-plugins-{}", std::process::id()));
        let (host, shared) = (root.join("host"), root.join("shared"));
        let dir = host.join("plugins");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::create_dir_all(&shared).unwrap();
        let t = tables(
            r#"
            [plugin.mine]
            path = "elsewhere/mine.lua"
            "#,
        );
        let dirs = Dirs::with(Some(&host.join("config.toml")), Some(shared.clone()));
        assert_eq!(dirs.search, [dir.clone(), shared.clone()]);
        let p = Plugins {
            tables: &t,
            dirs: &dirs,
            bundled: BUNDLED,
        };
        // A shared file replaces the bundled one, and the host's own
        // replaces that.
        assert!(matches!(p.source("clock"), Some(Source::Code { .. })));
        std::fs::write(shared.join("clock.lua"), "return {}").unwrap();
        assert_eq!(
            p.source("clock"),
            Some(Source::File(shared.join("clock.lua")))
        );
        std::fs::write(dir.join("clock.lua"), "return {}").unwrap();
        assert_eq!(p.source("clock"), Some(Source::File(dir.join("clock.lua"))));
        // `path` is relative to the config's folder, even if missing.
        assert_eq!(
            p.source("mine"),
            Some(Source::File(host.join("elsewhere/mine.lua")))
        );
        // Unknown: the file it would be in the host's folder.
        assert_eq!(p.source("other"), Some(Source::File(dir.join("other.lua"))));
        let nowhere = Dirs::default();
        let nowhere = Plugins {
            dirs: &nowhere,
            ..p
        };
        assert_eq!(nowhere.source("other"), None);
        assert_eq!(
            p.watched(["mine", "clock", "../bad", "clock"]),
            [
                host.join("elsewhere/mine.lua"),
                dir.join("clock.lua"),
                shared.join("clock.lua"),
            ]
        );
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn dirs() {
        let shared = PathBuf::from("/c/wl-shell/plugins");
        let d = Dirs::with(
            Some(Path::new("/c/wl-dock/config.toml")),
            Some(shared.clone()),
        );
        assert_eq!(d.config, Some(PathBuf::from("/c/wl-dock")));
        assert_eq!(
            d.search,
            [PathBuf::from("/c/wl-dock/plugins"), shared.clone()]
        );
        // No config file: the shared folder only, and once.
        assert_eq!(
            Dirs::with(None, Some(shared.clone())).search,
            std::slice::from_ref(&shared)
        );
        let same = Dirs::with(Some(Path::new("/c/wl-shell/config.toml")), Some(shared));
        assert_eq!(same.search.len(), 1);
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
        let dirs = Dirs::default();
        let p = Plugins {
            tables: &t,
            dirs: &dirs,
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
    }
}
