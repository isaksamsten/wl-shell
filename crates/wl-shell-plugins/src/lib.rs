//! Finding plugins and their options, the same way in every host of
//! wl-shell-lua plugins (wl-dock, and wl-wallpaper's desktop widgets).
//!
//! A plugin is a Lua module: plugin `name` runs the module `[plugin.
//! <name>] plugin` if there is such a table (default: its name), else the
//! module `name`. A module is found along the search path (`Dirs`), as
//! Lua finds it with `?.lua;?/init.lua` (`<name>.lua`, else
//! `<name>/init.lua`, in the first folder that has either;
//! `wl_shell_lua::modules`), else it is the host's bundled plugin.
//! `require` looks along the same path, so a plugin in a folder keeps its
//! helpers there (`require 'name.lib.colors'`), and shared libraries are
//! just modules. One module runs under two names with two tables:
//!
//! ```toml
//! [plugin.light]
//! plugin = "osd"
//! key = "light"
//!
//! [plugin.volume]
//! plugin = "osd"
//! key = "volume"
//! ```
//!
//! The search path, in order:
//! 1. `$WL_SHELL_PLUGIN_PATH`, folders separated by `:` (for
//!    development: a checkout's plugins over the installed ones);
//! 2. `plugins/` next to the host's config file, for that host alone;
//! 3. the folder every host shares (`shared_dir`:
//!    `~/.config/wl-shell/plugins`);
//! 4. `wl-shell/plugins` in `$XDG_DATA_HOME`, then in each of
//!    `$XDG_DATA_DIRS` (`data_dirs`): where packages install plugins
//!    (`/usr/share/wl-shell/plugins`).
//!
//! A placement's options are its plugin table's (by the name it gives),
//! with its own over them (`Plugins::options`).
//!
//! Each host bundles only its own plugins (wl-dock's in
//! `apps/wl-dock/plugins/`), but the modules plugins `require` are
//! shared: every host gives the runtime `MODULES`. They reach the host
//! through `shell`, never a host's own name.
//!
//! The `[widgets]` table differs per host; what its hosts share of it is
//! the instruction budget's bounds (`budget`).

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::{Deserialize, Deserializer};
use wl_shell_lua::{Source, modules};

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
#[serde(try_from = "toml::Table")]
pub struct PluginConfig {
    /// The module it runs; default: the table's name.
    pub plugin: Option<String>,
    /// The rest: options for `setup(opts)`.
    pub options: toml::Table,
}

impl TryFrom<toml::Table> for PluginConfig {
    type Error = String;

    fn try_from(mut options: toml::Table) -> Result<Self, String> {
        if options.contains_key("path") {
            return Err(
                "`path` is gone: put the plugin's folder on the search path \
                 ($WL_SHELL_PLUGIN_PATH, or plugins/ next to the config), and \
                 pick its module with `plugin`"
                    .into(),
            );
        }
        let plugin = match options.remove("plugin") {
            None => None,
            Some(toml::Value::String(p)) if name_ok(&p) => Some(p),
            Some(p) => {
                return Err(format!(
                    "plugin = {p}: not a plugin name (letters, digits, - and _)"
                ));
            }
        };
        Ok(PluginConfig { plugin, options })
    }
}

/// Whether `name` can name a plugin: a top-level module (no dots).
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

/// The variable folders of plugins are put first on the search path
/// with, separated by `:`.
pub const PATH_VAR: &str = "WL_SHELL_PLUGIN_PATH";

/// `$WL_SHELL_PLUGIN_PATH`'s folders (`path_list`).
pub fn env_path() -> Vec<PathBuf> {
    match std::env::var_os(PATH_VAR) {
        Some(value) => path_list(&value, std::env::current_dir().ok().as_deref()),
        None => Vec::new(),
    }
}

/// The folders of a `:`-separated list, relative ones from `cwd` (left
/// out without one), empty ones left out.
pub fn path_list(value: &OsStr, cwd: Option<&Path>) -> Vec<PathBuf> {
    (std::env::split_paths(value))
        .filter(|p| !p.as_os_str().is_empty())
        .filter_map(|p| match p.is_absolute() {
            true => Some(p),
            false => cwd.map(|cwd| cwd.join(p)),
        })
        .collect()
}

/// Where packages install plugins: `wl-shell/plugins` in
/// `$XDG_DATA_HOME` (default `~/.local/share`), then in each of
/// `$XDG_DATA_DIRS` (default `/usr/local/share:/usr/share`).
pub fn data_dirs() -> Vec<PathBuf> {
    let var = |name: &str| std::env::var_os(name).filter(|v| !v.is_empty());
    let home = (var("XDG_DATA_HOME").map(PathBuf::from))
        .filter(|p| p.is_absolute())
        .or_else(|| var("HOME").map(|h| Path::new(&h).join(".local/share")));
    let system = var("XDG_DATA_DIRS").unwrap_or_else(|| "/usr/local/share:/usr/share".into());
    (home.into_iter())
        .chain(std::env::split_paths(&system).filter(|p| p.is_absolute()))
        .map(|d| d.join("wl-shell/plugins"))
        .collect()
}

/// Files to watch (`Plugins::watched`), each with whether its folder
/// exists: a file can only be watched in a folder that does, so when one
/// appears (`<name>/`), the same files are watched again.
pub fn watch_set(paths: Vec<PathBuf>) -> Vec<(PathBuf, bool)> {
    (paths.into_iter())
        .map(|p| {
            let folder = p.parent().is_some_and(Path::is_dir);
            (p, folder)
        })
        .collect()
}

/// `t` as JSON, for `setup(opts)`.
pub fn json(t: &toml::Table) -> serde_json::Value {
    serde_json::to_value(t).unwrap_or_else(|_| serde_json::Value::Object(Default::default()))
}

/// Where a host looks for plugins and modules.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Dirs {
    /// The search path, in order: for plugins, and for `require`
    /// (`Runtime::set_dirs`).
    pub search: Vec<PathBuf>,
}

impl Dirs {
    /// A host's: `$WL_SHELL_PLUGIN_PATH`, `plugins` next to its config
    /// file, the shared folder (`shared_dir`), then the data folders
    /// (`data_dirs`).
    pub fn new(config_path: Option<&Path>) -> Self {
        let back: Vec<PathBuf> = shared_dir().into_iter().chain(data_dirs()).collect();
        Self::with(config_path, &env_path(), &back)
    }

    /// `front`, then `plugins` next to the config file at `config_path`,
    /// then `back`; each folder once, where it first comes.
    pub fn with(config_path: Option<&Path>, front: &[PathBuf], back: &[PathBuf]) -> Self {
        let own = (config_path.and_then(Path::parent)).map(|c| c.join("plugins"));
        let mut search: Vec<PathBuf> = Vec::new();
        for dir in (front.iter().cloned())
            .chain(own)
            .chain(back.iter().cloned())
        {
            if !search.contains(&dir) {
                search.push(dir);
            }
        }
        Dirs { search }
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

impl<'a> Plugins<'a> {
    /// The module plugin `name` runs: `[plugin.<name>] plugin`, else
    /// `name`.
    pub fn module<'n>(&self, name: &'n str) -> &'n str
    where
        'a: 'n,
    {
        match self.tables.get(name).and_then(|t| t.plugin.as_deref()) {
            Some(module) => module,
            None => name,
        }
    }

    /// The files plugin `name`'s module is looked for in, in order:
    /// `<module>.lua` and `<module>/init.lua` in each folder of the
    /// search path.
    pub fn user_paths(&self, name: &str) -> Vec<PathBuf> {
        modules::files(&self.dirs.search, self.module(name))
    }

    /// Where plugin `name`'s code comes from: the first of its module's
    /// files that exists, else the bundled plugin, else the file it would
    /// be in the first folder (which fails to load until it exists).
    pub fn source(&self, name: &str) -> Option<Source> {
        let module = self.module(name);
        if let Some(path) = modules::find(&self.dirs.search, module) {
            return Some(Source::File(path));
        }
        match self.bundled.iter().find(|(n, _)| *n == module) {
            Some((n, code)) => Some(Source::Code {
                name: n.to_string(),
                code: Arc::from(*code),
            }),
            None => (self.user_paths(name).into_iter().next()).map(Source::File),
        }
    }

    /// The files to watch for the plugins `names`: each one's module's
    /// files in every folder, whether or not they exist yet (one
    /// appearing replaces a bundled plugin, or one further along the
    /// path), and its folder in each (`<module>/`, which
    /// `<module>/init.lua` can't be watched in until it exists). Bad
    /// names are left out.
    pub fn watched<'n>(&self, names: impl IntoIterator<Item = &'n str>) -> Vec<PathBuf> {
        let mut paths: Vec<PathBuf> = (names.into_iter())
            .filter(|n| name_ok(n))
            .flat_map(|name| {
                let module = self.module(name);
                let folders = self.dirs.search.iter().map(move |d| d.join(module));
                self.user_paths(name).into_iter().chain(folders)
            })
            .collect();
        paths.sort();
        paths.dedup();
        paths
    }

    /// `[plugin.<name>]`'s options, with a placement's `own` over them,
    /// for `setup(opts)`.
    pub fn options(&self, name: &str, own: &toml::Table) -> serde_json::Value {
        let mut options = (self.tables.get(name))
            .map(|p| p.options.clone())
            .unwrap_or_default();
        options.extend(own.clone());
        json(&options)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Deserialize, Debug)]
    struct Config {
        #[serde(default)]
        plugin: BTreeMap<String, PluginConfig>,
    }

    fn tables(s: &str) -> BTreeMap<String, PluginConfig> {
        toml::from_str::<Config>(s).unwrap().plugin
    }

    const BUNDLED: &[(&str, &str)] = &[("clock", "return {}")];

    #[test]
    fn lookup() {
        let root = std::env::temp_dir().join(format!("wl-shell-plugins-{}", std::process::id()));
        let (host, shared, dev) = (root.join("host"), root.join("shared"), root.join("dev"));
        let dir = host.join("plugins");
        for d in [&dir, &shared, &dev] {
            std::fs::create_dir_all(d).unwrap();
        }
        let t = tables(
            r#"
            [plugin.mine]
            plugin = "other"
            [plugin.utc]
            plugin = "clock"
            "#,
        );
        let dirs = Dirs::with(
            Some(&host.join("config.toml")),
            std::slice::from_ref(&dev),
            std::slice::from_ref(&shared),
        );
        assert_eq!(dirs.search, [dev.clone(), dir.clone(), shared.clone()]);
        let p = Plugins {
            tables: &t,
            dirs: &dirs,
            bundled: BUNDLED,
        };
        // A shared file replaces the bundled one, the host's own replaces
        // that, and a folder in front replaces both.
        assert!(matches!(p.source("clock"), Some(Source::Code { .. })));
        std::fs::write(shared.join("clock.lua"), "return {}").unwrap();
        assert_eq!(
            p.source("clock"),
            Some(Source::File(shared.join("clock.lua")))
        );
        std::fs::create_dir_all(dir.join("clock")).unwrap();
        std::fs::write(dir.join("clock/init.lua"), "return {}").unwrap();
        assert_eq!(
            p.source("clock"),
            Some(Source::File(dir.join("clock/init.lua")))
        );
        std::fs::write(dev.join("clock.lua"), "return {}").unwrap();
        assert_eq!(p.source("clock"), Some(Source::File(dev.join("clock.lua"))));
        // A table runs its `plugin`, found the same way.
        assert_eq!(p.source("utc"), p.source("clock"));
        assert_eq!(p.source("mine"), Some(Source::File(dev.join("other.lua"))));
        // Unknown: the file it would be in the first folder.
        assert_eq!(p.source("other"), Some(Source::File(dev.join("other.lua"))));
        let nowhere = Dirs::default();
        let nowhere = Plugins {
            dirs: &nowhere,
            ..p
        };
        assert_eq!(nowhere.source("other"), None);
        let mut want = Vec::new();
        for d in [&dev, &dir, &shared] {
            want.extend([
                d.join("other.lua"),
                d.join("other/init.lua"),
                d.join("other"),
            ]);
        }
        for d in [&dev, &dir, &shared] {
            want.extend([
                d.join("clock.lua"),
                d.join("clock/init.lua"),
                d.join("clock"),
            ]);
        }
        want.sort();
        assert_eq!(p.watched(["mine", "clock", "../bad", "utc"]), want);
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn dirs() {
        let shared = PathBuf::from("/c/wl-shell/plugins");
        let data = PathBuf::from("/usr/share/wl-shell/plugins");
        let back = [shared.clone(), data.clone()];
        let d = Dirs::with(Some(Path::new("/c/wl-dock/config.toml")), &[], &back);
        assert_eq!(d.search[0], PathBuf::from("/c/wl-dock/plugins"));
        assert_eq!(
            d.search,
            [
                PathBuf::from("/c/wl-dock/plugins"),
                shared.clone(),
                data.clone()
            ]
        );
        // No config file: the others only, and each once.
        let dev = PathBuf::from("/src/plugins");
        assert_eq!(
            Dirs::with(None, &[dev.clone(), data.clone()], &back).search,
            [dev, data, shared.clone()]
        );
        let same = Dirs::with(Some(Path::new("/c/wl-shell/config.toml")), &[], &back);
        assert_eq!(same.search.len(), 2);
    }

    #[test]
    fn path_lists() {
        let cwd = Path::new("/src");
        assert_eq!(
            path_list(OsStr::new("/a::b:/c/"), Some(cwd)),
            [
                PathBuf::from("/a"),
                PathBuf::from("/src/b"),
                PathBuf::from("/c/")
            ]
        );
        assert_eq!(path_list(OsStr::new("b:/a"), None), [PathBuf::from("/a")]);
        assert!(path_list(OsStr::new(""), Some(cwd)).is_empty());
    }

    #[test]
    fn plugin_keys() {
        let t = tables("[plugin.light]\nplugin = 'osd'\nkey = 'light'\n[plugin.osd]");
        assert_eq!(t["light"].plugin.as_deref(), Some("osd"));
        assert_eq!(t["light"].options, toml::toml! { key = "light" });
        assert_eq!(t["osd"], PluginConfig::default());
        for bad in [
            "[plugin.x]\npath = 'x.lua'",
            "[plugin.x]\nplugin = '../x'",
            "[plugin.x]\nplugin = 1",
        ] {
            let e = toml::from_str::<Config>(bad).unwrap_err().to_string();
            assert!(e.contains("path") || e.contains("plugin ="), "{bad}: {e}");
        }
    }

    #[test]
    fn a_placements_options_go_over_its_plugin_tables() {
        let t = tables(
            r#"
            [plugin.clock]
            plugin = "x"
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
