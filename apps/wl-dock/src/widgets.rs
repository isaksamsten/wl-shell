//! Widgets: Lua plugins (wl-shell-lua) behind the dock's items.
//!
//! Which plugins run comes from the config (`specs`): one state per
//! `[app.<id>]` table with a `widget`, one per standalone widget
//! (`[widget.<name>]`) placed in the pins file (`@name`), and one per
//! `[plugin.<name>]` table (kept only if the plugin has launcher
//! capabilities, takes messages or owns bus names). A standalone widget
//! of a plugin with a `[plugin.<name>]` table is shared: if the plugin
//! takes messages or owns bus names, it uses that table's state rather
//! than one of its own, so the plugin runs once. Plugins are looked up
//! and their options merged as in every host (wl-shell-plugins): plugin
//! `name` runs the module `[plugin.<name>] plugin` (default: `name`),
//! `<module>.lua` or `<module>/init.lua` along the search path
//! (`$WL_SHELL_PLUGIN_PATH`, `plugins/` next to the config file, the
//! folder every host shares, the data folders packages install to); a
//! placement's options are its plugin table's, with its own over them.
//! No plugin is built in: they are files, in the checkout's `plugins/`,
//! which packages install to the data folders.
//!
//! `Widgets` is the dock's side of the runtime: what each instance
//! provides (the registry), its open requests, and what the widgets show
//! now, by the key of their item (an app's ID, or a standalone widget's
//! `dock::widget_key`): a widget's `label()` replaces the item's name, its
//! `icon(tile)` tree the item's icon, and its span lengthens its tile.
//! Labels and icons are asked for once the plugin loads and whenever it
//! calls `redraw()` (icons also when the tile changes); an answer after
//! its deadline is dropped, and a plugin that fails gives the app its
//! own name, icon and span back (a standalone widget shows a placeholder).
//!
//! The tile `icon(tile)` gets is the first dock's, magnified, at the
//! largest scale of any dock: the tree is laid out again for each dock's
//! own size when it is painted, so one tree serves them all. A plugin
//! with `per_output = true` is asked once per dock instead, with that
//! dock's tile and its output's name (`tile.output`), and each dock
//! shows its own tree (`icons_on`).
//!
//! An app's widget knows the app by its names (`shell.app`): its ID and
//! configured name from the start, and the desktop entry it matched (and
//! that entry's `StartupWMClass` and name) once the worker has looked it
//! up (`set_app`). Plugins `require` modules along the same search path
//! (`set_dirs`), where the libraries every host's plugins share are
//! (`shell.anim`, `shell.mpris`).
//!
//! The launcher's Tab levels take the launcher actions of the
//! `[plugin.<name>]` instances (`launcher_actions`; actions.rs filters
//! them by subject), ask for an action's choices (`ask_choices`, answered
//! in `Effect::choices` or dropped after its deadline) and run them
//! (`run_action`).
//!
//! Their launcher sources (`launcher_sources`) are scopes of the
//! launcher: a source's `items()` is asked for once (`ask_items`) and
//! kept until the plugin invalidates it, reloads or fails, and its
//! `search(query, emit)` is asked per query (`begin_search`, then
//! `send_search` once the typing settles); sources.rs keeps both, and
//! drops what an older query emits. `Effect::results` says a source has
//! new items or results, `Effect::sources` that a plugin's changed.
//!
//! Messages (`emit`, `ask`) go to the `[plugin.<name>]` instances that
//! take their topic, by name: an emit to every one, an ask to the first.
//! A message doesn't come back to the state that sent it (an app's
//! placement may message its plugin's own state). The dock keeps who
//! waits for each open ask (`Asker`): a socket client (its reply comes
//! out as `Effect::reply`) or a plugin (it gets it as `Replied`). A
//! client that goes away cancels its ask (`cancel_ask`); a plugin that
//! fails, reloads or stops answers its open asks "no answer".
//!
//! Attention (`shell.attention{…}`) is kept by instance and key, in the
//! order it was set (`attentions`, which says which items each is on:
//! its `app`s' and the items of each running instance of its `plugin`s;
//! with neither, the setter's own, where a plugin table's are its shared
//! standalone widgets'); a state that goes clears its own, and so does an
//! instance that is no longer configured. `Effect::attention` says they
//! changed, also when an instance starts or stops (its items may be lit).
//!
//! Banners (`shell.banner.show{…}`) are kept in a stack (banners.rs) and
//! areas (`shell.area.open{…}`) in a queue (areas.rs), by instance and
//! key; their trees are asked for as they come and after every
//! `redraw()` (`RequestKind::Tree`, matched by request here, not in
//! `Pending`). One that goes by itself (a timeout, a swipe, Escape, a
//! prompt replacing a panel) is told to its plugin (`RequestKind::Closed`).
//! An area waiting in the queue shows its attention as the plugin's.
//! `Effect::banners` and `Effect::areas` say they changed.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use wl_shell_log::warn;
use wl_shell_lua::channel::{Activation, PopupEvent};
use wl_shell_lua::ui::Node;
use wl_shell_lua::{
    AppInfo, Attention, Axis, Choice, Event, InstanceSpec, Item, Message, MessageReply, Pending,
    PopupOn, Registry, Reply, RequestId, RequestKind, Role, Runtime, Settings, Source, SourceDecl,
    Span, Spans, Ticket, Tile, Topic, View,
};
use wl_shell_plugins::{Dirs, Plugins, json};
use wl_shell_render::icons::AppEntry;

use crate::actions::{self, PluginAction, PluginRun};
use crate::anim;
use crate::areas::{self, AreaId};
use crate::attention;
use crate::banners::{self, BannerId};
use crate::config::{Config, plugin_name_ok};
use crate::dock;
use crate::sources::{SourceEntry, SourceKey, Sources};

/// How long a label may take.
const LABEL_TIMEOUT: Duration = Duration::from_millis(500);
/// How long an icon may take.
const ICON_TIMEOUT: Duration = Duration::from_millis(1000);
/// How long a launcher action's `run` may wait for its plugin.
const RUN_TIMEOUT: Duration = Duration::from_secs(5);
/// How long a source's `items()` may take.
const ITEMS_TIMEOUT: Duration = Duration::from_secs(2);
/// How long a source's `search` may take to run (what it emits later
/// counts while its query is the latest).
const SEARCH_TIMEOUT: Duration = Duration::from_secs(2);
/// How long a message may wait for its plugin to take it (what it does
/// with it then takes as long as it takes).
const MESSAGE_TIMEOUT: Duration = Duration::from_secs(10);

/// The instance of the widget on the app `app_id`.
pub fn app_instance(app_id: &str) -> String {
    format!("app:{app_id}")
}

/// The instance of the standalone widget `name`.
fn widget_instance(name: &str) -> String {
    format!("widget:{name}")
}

/// The key of the item an instance is the widget of: its app's ID, or
/// the standalone widget's key. None for a plugin table's.
pub fn instance_key(instance: &str) -> Option<String> {
    match instance.split_once(':')? {
        ("app", app) => Some(app.to_string()),
        ("widget", name) => Some(dock::widget_key(name)),
        _ => None,
    }
}

/// The tile an icon `span` long is drawn for on `base`, on `output`.
fn tile_for(span: Span, base: &TileBase, output: Option<String>) -> Tile {
    let long = base.size * span.icons();
    let (w, h) = match base.axis {
        Axis::Horizontal => (long, base.size),
        Axis::Vertical => (base.size, long),
    };
    Tile {
        w,
        h,
        span,
        axis: base.axis,
        scale: base.scale,
        output,
    }
}

/// The instance behind the item with key `key`.
pub fn key_instance(key: &str) -> String {
    match dock::widget_name(key) {
        Some(name) => widget_instance(name),
        None => app_instance(key),
    }
}

fn plugin_instance(name: &str) -> String {
    format!("plugin:{name}")
}

/// Where the config's plugins come from, with plugin files in `dirs`.
fn plugins<'a>(config: &'a Config, dirs: &'a Dirs) -> Plugins<'a> {
    Plugins {
        tables: &config.plugin,
        dirs,
    }
}

/// Where plugin `name`'s code comes from (`Plugins::source`).
pub fn source(config: &Config, dirs: &Dirs, name: &str) -> Option<Source> {
    plugins(config, dirs).source(name)
}

/// The files to watch: each plugin's files in every folder, whether or
/// not they exist yet (one appearing replaces one further along the
/// path).
pub fn watched(config: &Config, dirs: &Dirs) -> Vec<PathBuf> {
    plugins(config, dirs).watched(names(config))
}

/// The plugins the config names.
fn names(config: &Config) -> impl Iterator<Item = &str> {
    let placed = (config.app.values()).filter_map(|a| Some(a.widget.as_ref()?.plugin.as_str()));
    let standalone = (config.widget.iter()).map(|(name, w)| w.plugin_for(name));
    (config.plugin.keys().map(String::as_str))
        .chain(placed)
        .chain(standalone)
}

/// Whether the standalone widget `name` is shown when it is pinned: it
/// has a table, and widgets are on.
pub fn standalone(config: &Config, name: &str) -> bool {
    config.widgets.enabled && plugin_name_ok(name) && config.widget.contains_key(name)
}

/// `[plugin.<name>]`'s options for plugin `plugin`, with `own` over them.
fn merged(config: &Config, plugin: &str, own: &toml::Table) -> serde_json::Value {
    plugins(config, &Dirs::default()).options(plugin, own)
}

/// The names app `app_id` goes by: its ID, its configured name, and
/// what its desktop `entry` says (if it is known).
pub fn app_info(config: &Config, app_id: &str, entry: Option<&AppEntry>) -> AppInfo {
    let own = (config.app(app_id)).and_then(|a| a.name.clone());
    let text = |s: &str| Some(s.trim().to_string()).filter(|s| !s.is_empty());
    AppInfo {
        desktop: entry.and_then(|e| text(e.desktop_id.trim_end_matches(".desktop"))),
        wm_class: entry.and_then(|e| e.wm_class.as_deref().and_then(text)),
        name: own
            .and_then(|n| text(&n))
            .or_else(|| entry.and_then(|e| text(&e.name))),
        ..AppInfo::new(app_id)
    }
}

/// The instances the config asks for, with the standalone widgets
/// `placed` (their names, as pinned); plugin files in `dirs`.
pub fn specs(config: &Config, dirs: &Dirs, placed: &[String]) -> Vec<InstanceSpec> {
    if !config.widgets.enabled {
        return Vec::new();
    }
    let budget = config.widgets.budget as u64;
    let mut specs = Vec::new();
    for (name, plugin) in &config.plugin {
        if !plugin_name_ok(name) {
            warn!("[plugin.{name}]: bad plugin name (letters, digits, - and _)");
            continue;
        }
        let Some(source) = source(config, dirs, name) else {
            continue;
        };
        specs.push(InstanceSpec {
            id: plugin_instance(name),
            plugin: name.clone(),
            source,
            role: Role::Plugin,
            app: None,
            options: json(&plugin.options),
            budget,
            shared: false,
        });
    }
    for (app_id, app) in &config.app {
        let Some(widget) = &app.widget else { continue };
        let Some(source) = source(config, dirs, &widget.plugin) else {
            warn!("[app.{app_id}]: no plugin {:?}", widget.plugin);
            continue;
        };
        specs.push(InstanceSpec {
            id: app_instance(app_id),
            plugin: widget.plugin.clone(),
            source,
            role: Role::Widget,
            // Its desktop entry's names come later (`set_app`).
            app: Some(app_info(config, app_id, None)),
            options: merged(config, &widget.plugin, &widget.options),
            budget,
            shared: false,
        });
    }
    for name in placed {
        let Some(widget) = config.widget.get(name) else {
            warn!("@{name} is pinned, but there is no [widget.{name}]: not shown");
            continue;
        };
        if !plugin_name_ok(name) {
            warn!("[widget.{name}]: bad widget name (letters, digits, - and _)");
            continue;
        }
        let plugin = widget.plugin_for(name);
        let Some(source) = source(config, dirs, plugin) else {
            warn!("[widget.{name}]: no plugin {plugin:?}");
            continue;
        };
        specs.push(InstanceSpec {
            id: widget_instance(name),
            plugin: plugin.to_string(),
            source,
            role: Role::Widget,
            app: None,
            options: merged(config, plugin, &widget.options),
            budget,
            shared: config.plugin.contains_key(plugin),
        });
    }
    specs
}

/// What the dock does about a runtime event.
#[derive(Debug, Default, PartialEq)]
pub struct Effect {
    /// The widgets' labels changed.
    pub labels: bool,
    /// Their icons changed.
    pub icons: bool,
    /// Their spans changed: the items do.
    pub spans: bool,
    pub clipboard: Option<String>,
    /// `shell.raise(app, title)`: the app's window to bring forward.
    pub raise: Option<(String, Option<String>)>,
    pub popup: Option<(String, Option<Arc<Node>>)>,
    /// A launcher action's choices, for the level that asked with this
    /// request (an error if the plugin failed).
    pub choices: Option<(RequestId, Result<Vec<Choice>, String>)>,
    /// A launcher source has new items or search results.
    pub results: Option<SourceKey>,
    /// This plugin instance's sources changed (it loaded, failed, or
    /// invalidated them): what they gave is asked for again.
    pub sources: Option<String>,
    /// The reply to a socket client's ask (by the client's ID), or None
    /// if there is none.
    pub reply: Option<(u64, Option<MessageReply>)>,
    /// The attentions plugins set changed.
    pub attention: bool,
    /// The banners changed: which show, or their trees.
    pub banners: bool,
    /// The areas changed: which shows, or its tree.
    pub areas: bool,
    /// A plugin asked for a screenshot (`shell.screenshot`).
    pub screenshot: Option<crate::screenshot::Asked>,
}

/// Who waits for an ask's reply.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Asker {
    /// The socket client with this ID.
    Socket(u64),
    /// The plugin instance whose `shell.ask` this is.
    Plugin { instance: String, ask: u64 },
}

/// An ask on its way to a plugin, or waiting for its reply.
#[derive(Debug)]
struct OpenAsk {
    /// The instance it went to.
    target: String,
    asker: Asker,
}

/// An item of a source to run (`run(item)`).
#[derive(Clone, Debug, PartialEq)]
pub struct ItemRun {
    pub instance: String,
    pub source: String,
    pub item: Item,
}

impl Effect {
    #[cfg(test)]
    pub fn any(&self) -> bool {
        self.labels || self.icons || self.spans || self.clipboard.is_some()
    }
}

/// What a widget's tile is, but its span: the icon's magnified size, the
/// dock's axis, and the scale.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TileBase {
    pub size: f64,
    pub axis: Axis,
    pub scale: i32,
}

/// A dock that per-output widgets draw an icon for: its name (unique
/// among the docks), the output name plugins get, and its tile.
#[derive(Clone, Debug, PartialEq)]
pub struct DockTile {
    pub dock: String,
    pub output: String,
    pub base: TileBase,
}

/// A widget's icon: its tree, and a version that changes with it.
#[derive(Clone, Debug, PartialEq)]
pub struct WidgetIcon {
    pub version: u64,
    pub tree: Arc<Node>,
}

/// An attention a plugin instance set, as kept.
#[derive(Debug)]
struct Held {
    instance: String,
    attention: Attention,
    /// When it was set (`anim::now`).
    since: f64,
}

/// The dock's side of the plugin runtime.
#[derive(Default)]
pub struct Widgets {
    runtime: Option<Runtime>,
    registry: Registry,
    pending: Pending,
    /// The item whose popup is open (or opening), by key.
    open: Option<String>,
    /// The widgets' labels, by their items' keys.
    labels: BTreeMap<String, String>,
    /// Their icons, by their items' keys.
    icons: BTreeMap<String, WidgetIcon>,
    /// The icons of per-output widgets, by dock name, then item key.
    icons_on: BTreeMap<String, BTreeMap<String, WidgetIcon>>,
    /// The docks per-output widgets draw for.
    docks: Vec<DockTile>,
    /// The open per-output icon requests, by (instance, dock), and
    /// which (instance, dock) each request is for.
    icon_tickets: HashMap<(String, String), Ticket>,
    icon_asks: HashMap<RequestId, (String, String)>,
    /// Their spans, by their items' keys (the ones that aren't normal).
    spans: BTreeMap<String, Spans>,
    versions: u64,
    /// The tile icons are drawn for; None until there is a dock.
    tile: Option<TileBase>,
    /// Plugin files changed since they were last reloaded.
    pub touched: Vec<PathBuf>,
    /// The files watched now, and whether their folders were there
    /// (`wl_shell_plugins::watch_set`).
    pub watching: Vec<(PathBuf, bool)>,
    /// The launcher sources' items and search.
    sources: Sources,
    /// The open asks, by the requests that took them to their plugins.
    asks: HashMap<RequestId, OpenAsk>,
    /// The attentions set, oldest first.
    attentions: Vec<Held>,
    /// The standalone widgets that share a plugin table's state, by
    /// plugin: (instance, plugin).
    shared: Vec<(String, String)>,
    /// Every instance configured, and its plugin: (instance, plugin).
    plugins: Vec<(String, String)>,
    /// The banners plugins show.
    banners: banners::Stack,
    banner_edges: Vec<crate::config::Position>,
    /// The areas plugins opened, and when each was (`anim::now`).
    areas: areas::Queue,
    area_since: HashMap<AreaId, f64>,
    /// The trees of banners and areas asked for: by request, whose and
    /// until when.
    trees: HashMap<RequestId, (String, View, Instant)>,
}

impl Widgets {
    /// Start the runtime; its events go to `sink`.
    pub fn start(&mut self, sink: impl Fn(Event) + Send + Sync + 'static) -> std::io::Result<()> {
        let settings = Settings::default();
        self.runtime = Some(Runtime::new(settings, sink)?);
        Ok(())
    }

    /// `require` looks along `dirs` (restarting every plugin if that
    /// changed); set before `configure`.
    pub fn set_dirs(&self, dirs: &Dirs) {
        if let Some(runtime) = &self.runtime {
            runtime.set_dirs(dirs.search.clone());
        }
    }

    /// Run `specs`; true if labels, icons or spans went (their widgets
    /// did). The attentions of the instances that go are cleared as
    /// their states go; which items the others' are on may change.
    pub fn configure(&mut self, specs: Vec<InstanceSpec>) -> bool {
        let Some(runtime) = &self.runtime else {
            return false;
        };
        let ids: Vec<String> = specs.iter().map(|s| s.id.clone()).collect();
        self.shared = (specs.iter())
            .filter(|s| s.shared && s.role == Role::Widget)
            .map(|s| (s.id.clone(), s.plugin.clone()))
            .collect();
        self.plugins = (specs.iter())
            .map(|s| (s.id.clone(), s.plugin.clone()))
            .collect();
        runtime.configure(specs);
        let kept = |i: &str| ids.iter().any(|id| id == i);
        self.registry.retain(kept);
        self.pending.retain(kept);
        let before = (
            self.labels.len(),
            self.icons.len(),
            self.spans.len(),
            self.on_count(),
        );
        self.labels.retain(|key, _| kept(&key_instance(key)));
        self.icons.retain(|key, _| kept(&key_instance(key)));
        self.spans.retain(|key, _| kept(&key_instance(key)));
        for icons in self.icons_on.values_mut() {
            icons.retain(|key, _| kept(&key_instance(key)));
        }
        self.icon_tickets.retain(|(instance, _), t| {
            let k = kept(instance);
            if !k {
                t.cancel();
            }
            k
        });
        self.icon_asks.retain(|_, (instance, _)| kept(instance));
        before
            != (
                self.labels.len(),
                self.icons.len(),
                self.spans.len(),
                self.on_count(),
            )
    }

    /// How many per-output icons there are, on every dock.
    fn on_count(&self) -> usize {
        self.icons_on.values().map(|i| i.len()).sum()
    }

    /// The file at `path` changed.
    pub fn reload(&self, path: &Path) {
        if let Some(runtime) = &self.runtime {
            runtime.reload(path);
        }
    }

    /// The widget on app `app.id` (if there is one) knows it by `app`'s
    /// names now.
    pub fn set_app(&self, app: AppInfo) {
        if let Some(runtime) = &self.runtime {
            let instance = app_instance(&app.id);
            runtime.set_app(&instance, app);
        }
    }

    /// The remote image `src` arrived: the icons that show it are new
    /// (with new versions, so they are painted again); true if any are.
    pub fn image_arrived(&mut self, src: &str) -> bool {
        let mut any = false;
        let on = self.icons_on.values_mut().flat_map(|i| i.values_mut());
        for icon in self.icons.values_mut().chain(on) {
            if icon.tree.shows_image(src) {
                self.versions += 1;
                icon.version = self.versions;
                any = true;
            }
        }
        any
    }

    /// The widgets' labels, by their items' keys.
    pub fn labels(&self) -> &BTreeMap<String, String> {
        &self.labels
    }

    /// The widgets' icons, by their items' keys (but per-output ones).
    #[cfg(test)]
    pub fn icons(&self) -> &BTreeMap<String, WidgetIcon> {
        &self.icons
    }

    /// The icons the dock `dock` shows, by their items' keys: every
    /// widget's, with per-output widgets' own trees for it.
    pub fn icons_on(&self, dock: &str) -> BTreeMap<String, WidgetIcon> {
        let mut icons = self.icons.clone();
        if let Some(own) = self.icons_on.get(dock) {
            icons.extend(own.iter().map(|(k, v)| (k.clone(), v.clone())));
        }
        icons
    }

    /// The span of the tile of the item `key` on a dock along `axis`.
    pub fn span(&self, key: &str, axis: Axis) -> Span {
        self.spans.get(key).map_or(Span::Normal, |s| match axis {
            Axis::Horizontal => s.horizontal,
            Axis::Vertical => s.vertical,
        })
    }

    /// The docks' tile changed: icons (but per-output ones) are asked for
    /// again.
    pub fn set_tile(&mut self, tile: Option<TileBase>) {
        if tile == self.tile {
            return;
        }
        self.tile = tile;
        let instances: Vec<String> = (self.registry.widgets())
            .filter(|(_, w)| w.icon && !w.per_output)
            .map(|(i, _)| i.to_string())
            .collect();
        for instance in instances {
            self.ask_icon(&instance);
        }
    }

    /// The docks per-output widgets draw for changed: those widgets'
    /// icons are asked for again, and gone docks' are dropped.
    pub fn set_docks(&mut self, docks: Vec<DockTile>) {
        if docks == self.docks {
            return;
        }
        self.docks = docks;
        let docks = &self.docks;
        let there = |dock: &str| docks.iter().any(|d| d.dock == dock);
        self.icons_on.retain(|dock, _| there(dock));
        self.icon_tickets.retain(|(_, dock), t| {
            let k = there(dock);
            if !k {
                t.cancel();
            }
            k
        });
        self.icon_asks.retain(|_, (_, dock)| there(dock));
        let instances: Vec<String> = (self.registry.widgets())
            .filter(|(_, w)| w.icon && w.per_output)
            .map(|(i, _)| i.to_string())
            .collect();
        for instance in instances {
            self.ask_icon(&instance);
        }
    }

    /// Ask `instance` for its icon, if it has one and there is a tile:
    /// once, or once per dock if it is drawn per output.
    fn ask_icon(&mut self, instance: &str) {
        let Some(w) = self.registry.widget(instance) else {
            return;
        };
        let per_output = w.per_output;
        let Some(key) = instance_key(instance).filter(|_| w.icon) else {
            return;
        };
        let Some(runtime) = &self.runtime else {
            return;
        };
        if !per_output {
            let Some(base) = &self.tile else {
                return;
            };
            let tile = tile_for(self.span(&key, base.axis), base, None);
            if let Some(ticket) = runtime.request(instance, RequestKind::Icon(tile), ICON_TIMEOUT) {
                self.pending.insert(instance, ticket);
            }
            return;
        }
        for d in &self.docks {
            let tile = tile_for(
                self.span(&key, d.base.axis),
                &d.base,
                Some(d.output.clone()),
            );
            let Some(ticket) = runtime.request(instance, RequestKind::Icon(tile), ICON_TIMEOUT)
            else {
                continue;
            };
            let at = (instance.to_string(), d.dock.clone());
            self.icon_asks.insert(ticket.id, at.clone());
            // A newer request supersedes the last.
            if let Some(old) = self.icon_tickets.insert(at, ticket) {
                old.cancel();
                self.icon_asks.remove(&old.id);
            }
        }
    }

    /// Set (or with None, drop) the icon of per-output `instance`'s item
    /// on the dock `dock`; true if it changed.
    fn set_icon_on(&mut self, instance: &str, dock: &str, tree: Option<Arc<Node>>) -> bool {
        let Some(key) = instance_key(instance) else {
            return false;
        };
        let icons = self.icons_on.entry(dock.to_string()).or_default();
        match tree {
            Some(t) if icons.get(&key).is_some_and(|i| i.tree == t) => false,
            Some(tree) => {
                self.versions += 1;
                let version = self.versions;
                icons.insert(key, WidgetIcon { version, tree });
                true
            }
            None => icons.remove(&key).is_some(),
        }
    }

    /// Drop the icons of `instance`'s item of the kind it no longer
    /// draws: per output (if `per_output` is false) or shared; true if
    /// any went.
    fn drop_other_icons(&mut self, instance: &str, per_output: bool) -> bool {
        let Some(key) = instance_key(instance) else {
            return false;
        };
        if per_output {
            return self.icons.remove(&key).is_some();
        }
        let mut any = false;
        for icons in self.icons_on.values_mut() {
            any |= icons.remove(&key).is_some();
        }
        any
    }

    /// Set (or with None, drop) the icon of `instance`'s item; true if it
    /// changed. None also drops its per-output icons.
    fn set_icon(&mut self, instance: &str, tree: Option<Arc<Node>>) -> bool {
        let Some(key) = instance_key(instance) else {
            return false;
        };
        match tree {
            Some(t) if self.icons.get(&key).is_some_and(|i| i.tree == t) => false,
            Some(tree) => {
                self.versions += 1;
                let version = self.versions;
                self.icons.insert(key, WidgetIcon { version, tree });
                true
            }
            None => {
                let mut any = self.icons.remove(&key).is_some();
                for icons in self.icons_on.values_mut() {
                    any |= icons.remove(&key).is_some();
                }
                any
            }
        }
    }

    /// Set the span of `instance`'s item; true if it changed.
    fn set_span(&mut self, instance: &str, span: Option<Spans>) -> bool {
        let Some(key) = instance_key(instance) else {
            return false;
        };
        let span = span.filter(|s| *s != Spans::default());
        let old = match span {
            Some(s) => self.spans.insert(key, s),
            None => self.spans.remove(&key),
        };
        old != span
    }

    /// Ask `instance` for its label, if it has one.
    fn ask_label(&mut self, instance: &str) {
        let wants = self.registry.widget(instance).is_some_and(|w| w.label);
        if let (true, Some(runtime)) = (wants && instance_key(instance).is_some(), &self.runtime)
            && let Some(ticket) = runtime.request(instance, RequestKind::Label, LABEL_TIMEOUT)
        {
            self.pending.insert(instance, ticket);
        }
    }

    /// Whether the widget behind the item `key` has a popup.
    pub fn supports_popup(&self, key: &str) -> bool {
        (self.registry.widget(&key_instance(key))).is_some_and(|w| w.popup)
    }

    /// What opens the popup of the item `key`, if it has one: an app's
    /// always opens on hover (a click is the app's), a standalone
    /// widget's as its plugin says (`popup_on`).
    pub fn popup_on(&self, key: &str) -> Option<PopupOn> {
        let w = self
            .registry
            .widget(&key_instance(key))
            .filter(|w| w.popup)?;
        match dock::widget_name(key) {
            Some(_) => Some(w.popup_on),
            None => Some(PopupOn::Hover),
        }
    }

    /// Whether the widget behind the item `key` takes its left clicks
    /// (`on_click`): it has the hook, and its popup doesn't open on
    /// click.
    pub fn takes_clicks(&self, key: &str) -> bool {
        self.takes_middle_clicks(key) && self.popup_on(key) != Some(PopupOn::Click)
    }

    /// Whether the widget behind the item `key` has `on_click`, which
    /// hears middle clicks whatever opens the popup.
    pub fn takes_middle_clicks(&self, key: &str) -> bool {
        (self.registry.widget(&key_instance(key))).is_some_and(|w| w.on_click)
    }

    /// Whether the widget behind the item `key` has `on_scroll`, which
    /// hears the wheel over its item.
    pub fn takes_scroll(&self, key: &str) -> bool {
        (self.registry.widget(&key_instance(key))).is_some_and(|w| w.on_scroll)
    }

    /// Tell the widget behind the item `key` about `kind`.
    pub fn notify(&self, key: &str, kind: RequestKind) {
        if let Some(rt) = &self.runtime {
            rt.request(&key_instance(key), kind, ICON_TIMEOUT);
        }
    }

    pub fn popup_event(
        &self,
        app: &str,
        key: String,
        event: PopupEvent,
        activation: Option<Activation>,
    ) {
        if let Some(rt) = &self.runtime {
            rt.request_with_activation(
                &key_instance(app),
                RequestKind::Interaction { key, event },
                ICON_TIMEOUT,
                activation,
            );
        }
    }

    /// The popup of the item `key` opens on the dock on `output` (its
    /// connector name; None: the open one closes).
    pub fn select_popup(&mut self, key: Option<&str>, output: Option<String>) {
        if let Some(old) = self.open.take() {
            let kind = RequestKind::Visibility {
                open: false,
                output: None,
            };
            self.notify(&old, kind);
        }
        self.open = key.map(str::to_owned);
        if let Some(key) = key {
            self.notify(key, RequestKind::Visibility { open: true, output });
            self.ask_popup(&key_instance(key));
        }
    }

    fn ask_popup(&mut self, instance: &str) {
        if self.open.is_some()
            && instance_key(instance) == self.open
            && let Some(rt) = &self.runtime
            && let Some(ticket) = rt.request(instance, RequestKind::Popup, ICON_TIMEOUT)
        {
            self.pending.insert(instance, ticket);
        }
    }

    /// The launcher actions of the plugins' own instances (`[plugin.
    /// <name>]` tables; a widget placement's are its plugin's too, but
    /// aren't offered once per placement): by instance, each's in the
    /// order it declares them.
    pub fn launcher_actions(&self) -> Vec<PluginAction> {
        let mut all: Vec<PluginAction> = (self.registry.actions())
            .filter(|(i, _)| i.starts_with("plugin:"))
            .map(|(i, a)| (i.to_string(), a.clone()))
            .collect();
        // Stable: each instance's stay in order.
        all.sort_by(|a, b| a.0.cmp(&b.0));
        all
    }

    /// Ask for the choices of `run`'s action, due in
    /// `actions::CHOICES_TIMEOUT` (a newer ask of the plugin's supersedes
    /// it); the request's ID, which the answer comes with (`Effect`).
    pub fn ask_choices(&mut self, run: &PluginRun) -> Option<RequestId> {
        let kind = RequestKind::Choices {
            action: run.action.clone(),
            subject: run.subject.clone(),
        };
        let ticket =
            (self.runtime.as_ref())?.request(&run.instance, kind, actions::CHOICES_TIMEOUT)?;
        let id = ticket.id;
        self.pending.insert(&run.instance, ticket);
        Some(id)
    }

    /// Run `run`'s action (with its choice); nobody waits for it.
    pub fn run_action(&self, run: PluginRun) {
        let Some(runtime) = &self.runtime else { return };
        let kind = RequestKind::Run {
            action: run.action,
            subject: run.subject,
            choice: run.choice,
        };
        if runtime.request(&run.instance, kind, RUN_TIMEOUT).is_none() {
            warn!("{}: not running", run.instance);
        }
    }

    /// The launcher sources of the plugins' own instances (as for
    /// actions), by instance, each's in the order it declares them.
    pub fn launcher_sources(&mut self) -> Vec<SourceEntry> {
        let mut all: Vec<(String, SourceDecl)> = (self.registry.sources())
            .filter(|(i, _)| i.starts_with("plugin:"))
            .map(|(i, s)| (i.to_string(), s.clone()))
            .collect();
        // Stable: each instance's stay in order.
        all.sort_by(|a, b| a.0.cmp(&b.0));
        (all.into_iter())
            .map(|(instance, decl)| SourceEntry {
                key: self.sources.key(&instance, &decl.id),
                instance,
                decl,
            })
            .collect()
    }

    /// The instance of the source `key`.
    pub fn source_instance(&self, key: SourceKey) -> Option<&str> {
        self.sources.lookup(key).map(|(i, _)| i)
    }

    /// The source `key`, if it is (still) declared.
    pub fn source(&self, key: SourceKey) -> Option<SourceEntry> {
        let (instance, id) = self.sources.lookup(key)?;
        let decl = (self.registry.get(instance)?.sources.iter()).find(|s| s.id == id)?;
        Some(SourceEntry {
            key,
            instance: instance.to_string(),
            decl: decl.clone(),
        })
    }

    /// Ask the source `key` for its items, unless it gave them (or they
    /// are on their way); answered in `Effect::results`.
    pub fn ask_items(&mut self, key: SourceKey) {
        if !self.sources.wants_items(key, Instant::now()) {
            return;
        }
        let Some((instance, id)) = self.sources.lookup(key) else {
            return;
        };
        let (instance, source) = (instance.to_string(), id.to_string());
        let kind = RequestKind::Items { source };
        if let Some(rt) = &self.runtime
            && let Some(ticket) = rt.request(&instance, kind, ITEMS_TIMEOUT)
        {
            self.sources.asked(key, ticket.id, ticket.deadline);
            self.pending.insert(&instance, ticket);
        }
    }

    /// The items the source `key` gave, once it did.
    pub fn source_items(&self, key: SourceKey) -> Option<&[Item]> {
        self.sources.items(key)
    }

    /// Whether the source `key`'s items are on their way.
    pub fn items_loading(&self, key: SourceKey) -> bool {
        self.sources.loading(key, Instant::now())
    }

    /// The query `query` for the source `key`'s search: its generation,
    /// for `send_search` once the typing settles. What the plugin emits
    /// for an older one is dropped from now on.
    pub fn begin_search(&mut self, key: SourceKey, query: &str) -> u64 {
        self.sources.begin(key, query)
    }

    /// Ask for the search of `generation`, if it is still the latest
    /// (a newer request of the plugin's supersedes an older one).
    pub fn send_search(&mut self, generation: u64) {
        let Some((key, query)) = self.sources.due(generation) else {
            return;
        };
        let query = query.to_string();
        let Some((instance, id)) = self.sources.lookup(key) else {
            return;
        };
        let (instance, source) = (instance.to_string(), id.to_string());
        let kind = RequestKind::Search {
            source,
            query,
            generation,
        };
        if let Some(rt) = &self.runtime
            && let Some(ticket) = rt.request(&instance, kind, SEARCH_TIMEOUT)
        {
            self.pending.insert(&instance, ticket);
        }
    }

    /// The search's results, if it is the source `key`'s.
    pub fn search_results(&self, key: SourceKey) -> Option<&[Item]> {
        self.sources.results(key)
    }

    /// The launcher's search is over.
    pub fn end_search(&mut self) {
        self.sources.end();
    }

    /// The source `key`'s item `id`, among what it shows.
    pub fn source_item(&self, key: SourceKey, id: &str) -> Option<Item> {
        self.sources.item(key, id).cloned()
    }

    /// Run `run`'s item (`run(item)`); nobody waits for it.
    pub fn open_item(&self, run: ItemRun) {
        let Some(runtime) = &self.runtime else { return };
        let kind = RequestKind::Open {
            source: run.source,
            item: run.item,
        };
        if runtime.request(&run.instance, kind, RUN_TIMEOUT).is_none() {
            warn!("{}: not running", run.instance);
        }
    }

    /// The `[plugin.<name>]` instances that take `topic`, by name, but
    /// `except`.
    fn takers(&self, topic: &str, except: Option<&str>) -> Vec<String> {
        (self.registry)
            .takers(topic, |i| i.starts_with("plugin:") && Some(i) != except)
            .into_iter()
            .map(str::to_string)
            .collect()
    }

    /// Send `message` to every plugin that takes its topic but `except`;
    /// how many do.
    pub fn emit(&self, message: Message, except: Option<&str>) -> usize {
        let Some(runtime) = &self.runtime else {
            return 0;
        };
        let takers = self.takers(&message.topic, except);
        for instance in &takers {
            let kind = RequestKind::Message(message.clone());
            runtime.request(instance, kind, MESSAGE_TIMEOUT);
        }
        takers.len()
    }

    /// Send the ask `message` to the first plugin that takes its topic
    /// but `except`, for `asker`; false if none does (nobody will
    /// answer).
    pub fn ask(&mut self, message: Message, asker: Asker, except: Option<&str>) -> bool {
        let message = Message {
            ask: true,
            ..message
        };
        let target = self.takers(&message.topic, except).into_iter().next();
        let (Some(target), Some(runtime)) = (target, &self.runtime) else {
            return false;
        };
        let kind = RequestKind::Message(message);
        let Some(ticket) = runtime.request(&target, kind, MESSAGE_TIMEOUT) else {
            return false;
        };
        self.asks.insert(ticket.id, OpenAsk { target, asker });
        true
    }

    /// The socket client `client` went away: its ask is cancelled (the
    /// plugin's `on_cancel`).
    pub fn cancel_ask(&mut self, client: u64) {
        let asker = Asker::Socket(client);
        let Some(id) = (self.asks.iter())
            .find(|(_, a)| a.asker == asker)
            .map(|(id, _)| *id)
        else {
            return;
        };
        if let (Some(open), Some(runtime)) = (self.asks.remove(&id), &self.runtime) {
            runtime.request(&open.target, RequestKind::Cancel(id), MESSAGE_TIMEOUT);
        }
    }

    /// Give the plugin `instance` the reply to its ask `ask`.
    fn replied(&self, instance: &str, ask: u64, reply: Result<MessageReply, String>) {
        if let Some(runtime) = &self.runtime {
            let kind = RequestKind::Replied { ask, reply };
            runtime.request(instance, kind, MESSAGE_TIMEOUT);
        }
    }

    /// Tell the plugin `instance` what came of its screenshot `ask`: the
    /// shot (`wl_shell_lua::shot_json`), or why there is none.
    pub fn reply_screenshot(
        &self,
        instance: &str,
        ask: u64,
        result: Result<serde_json::Value, String>,
    ) {
        let reply = result.map(|out| MessageReply {
            out,
            ..MessageReply::default()
        });
        self.replied(instance, ask, reply);
    }

    /// `instance`'s sources changed: what they gave goes.
    fn sources_changed(&mut self, instance: &str, fx: &mut Effect) {
        if instance.starts_with("plugin:") {
            self.sources.forget(instance);
            fx.sources = Some(instance.to_string());
        }
    }

    /// Set (or with None, drop) the label of `instance`'s item; true if
    /// it changed.
    fn set_label(&mut self, instance: &str, label: Option<String>) -> bool {
        let Some(key) = instance_key(instance) else {
            return false;
        };
        match label {
            Some(l) if self.labels.get(&key) != Some(&l) => {
                self.labels.insert(key, l);
                true
            }
            Some(_) => false,
            None => self.labels.remove(&key).is_some(),
        }
    }

    /// Take in a runtime event.
    pub fn event(&mut self, event: Event) -> Effect {
        let mut fx = Effect::default();
        match event {
            Event::Loaded { instance, caps } => {
                let widget = caps.widget.clone().unwrap_or_default();
                self.registry.insert(&instance, caps);
                // Attentions naming its plugin light its items now.
                fx.attention = self.attending();
                fx.spans = self.set_span(&instance, Some(widget.span));
                self.ask_label(&instance);
                self.ask_icon(&instance);
                self.ask_popup(&instance);
                // A reloaded plugin may have no label or icon anymore.
                fx.labels = !widget.label && self.set_label(&instance, None);
                fx.icons = !widget.icon && self.set_icon(&instance, None);
                // Drawn per output or not since it reloaded: the other
                // kind's icons go.
                fx.icons |= self.drop_other_icons(&instance, widget.per_output);
                self.sources_changed(&instance, &mut fx);
            }
            Event::Failed { instance, .. } => {
                self.registry.remove(&instance);
                fx.attention = self.attending();
                if let Some(key) = instance_key(&instance) {
                    fx.popup = Some((key, None));
                }
                fx.labels = self.set_label(&instance, None);
                fx.icons = self.set_icon(&instance, None);
                fx.spans = self.set_span(&instance, None);
                self.sources_changed(&instance, &mut fx);
            }
            Event::Redraw(instance) => {
                self.ask_label(&instance);
                self.ask_icon(&instance);
                self.ask_popup(&instance);
                for key in self.banners.keys_of(&instance) {
                    self.ask_banner(&instance, key);
                }
                for key in self.areas.keys_of(&instance) {
                    self.ask_tree(&instance, View::Area(key));
                }
            }
            Event::Span { instance, span } => {
                fx.spans = self.set_span(&instance, Some(span));
                // Drawn for the new length.
                if fx.spans {
                    self.ask_icon(&instance);
                }
            }
            Event::Answer(answer) => {
                let id = answer.id;
                // A per-output icon: for one dock, if it is still the
                // latest asked for there and on time.
                if let Some(at) = self.icon_asks.remove(&id) {
                    let current = (self.icon_tickets.get(&at))
                        .is_some_and(|t| t.id == id && Instant::now() <= t.deadline);
                    if current {
                        self.icon_tickets.remove(&at);
                        let tree = match answer.result {
                            Ok(Reply::Icon(tree)) => tree,
                            // The app's own icon, while it fails.
                            _ => None,
                        };
                        fx.icons = self.set_icon_on(&at.0, &at.1, tree);
                    }
                    return fx;
                }
                if let Some((instance, view, until)) = self.trees.remove(&id) {
                    if Instant::now() <= until {
                        self.tree_arrived(&instance, view, answer.result, &mut fx);
                    }
                    return fx;
                }
                let Some((topic, answer)) = self.pending.accept_topic(answer, Instant::now())
                else {
                    // Items too late: asked for again when needed.
                    fx.results = self.sources.dropped(id);
                    return fx;
                };
                let (instance, id) = (&answer.instance, answer.id);
                match (answer.result, topic) {
                    (result, Topic::Choices) => {
                        let choices = result.and_then(|r| match r {
                            Reply::Choices(c) => Ok(c),
                            r => Err(format!("not choices: {r:?}")),
                        });
                        fx.choices = Some((id, choices));
                    }
                    (result, Topic::Items) => {
                        let items = result.and_then(|r| match r {
                            Reply::Items(items) => Ok(items),
                            r => Err(format!("not items: {r:?}")),
                        });
                        fx.results = self.sources.answered(id, items);
                    }
                    (Ok(Reply::Label(label)), _) => fx.labels = self.set_label(instance, label),
                    (Ok(Reply::Icon(tree)), _) => fx.icons = self.set_icon(instance, tree),
                    (result, Topic::Popup) if instance_key(instance) == self.open => {
                        if let Some(app) = &self.open {
                            fx.popup = Some((
                                app.clone(),
                                match result {
                                    Ok(Reply::Popup(tree)) => tree,
                                    _ => None,
                                },
                            ));
                        }
                    }
                    // The app's own name or icon, while it fails.
                    (Err(_), Topic::Label) => fx.labels = self.set_label(instance, None),
                    (Err(_), Topic::Icon) => fx.icons = self.set_icon(instance, None),
                    _ => {}
                }
            }
            Event::Clipboard { text, .. } => fx.clipboard = Some(text),
            Event::Raise { app, title, .. } => fx.raise = Some((app, title)),
            Event::Invalidate(instance) => self.sources_changed(&instance, &mut fx),
            Event::Emit {
                instance,
                source,
                generation,
                items,
            } => {
                let key = self.sources.key(&instance, &source);
                if self.sources.emitted(key, generation, items) {
                    fx.results = Some(key);
                }
            }
            Event::Message {
                instance,
                message,
                ask,
            } => {
                // Not back to the state that sent it (an app's placement
                // of a plugin may message the plugin's own state).
                let own = instance.clone();
                match ask {
                    None => {
                        self.emit(message, Some(&own));
                    }
                    Some(ask) => {
                        let topic = message.topic.clone();
                        let asker = Asker::Plugin {
                            instance: instance.clone(),
                            ask,
                        };
                        if !self.ask(message, asker, Some(&own)) {
                            self.replied(&instance, ask, Err(format!("no plugin takes {topic}")));
                        }
                    }
                }
            }
            Event::Reply { ask, reply, .. } => {
                let Some(open) = self.asks.remove(&ask) else {
                    return fx;
                };
                match open.asker {
                    Asker::Socket(client) => fx.reply = Some((client, reply)),
                    Asker::Plugin { instance, ask } => {
                        let reply = reply.ok_or_else(|| format!("{}: no answer", open.target));
                        self.replied(&instance, ask, reply);
                    }
                }
            }
            Event::Attention {
                instance,
                key,
                attention,
            } => fx.attention = self.set_attention(&instance, &key, attention),
            Event::Banner {
                instance,
                key,
                banner,
            } => {
                let now = Instant::now();
                match banner {
                    Some(banner) => {
                        let gone = self.banners.show(&instance, banner, now);
                        for (i, k) in gone {
                            let why = banners::Why::Replaced.name();
                            self.tell_closed(&i, View::Banner(k), why);
                        }
                        self.ask_banner(&instance, key);
                    }
                    None => {
                        self.banners.close(&instance, &key, now);
                    }
                }
                fx.banners = true;
            }
            Event::Area {
                instance,
                key,
                area,
            } => {
                match area {
                    Some(area) => {
                        let gone = self.areas.open(&instance, area);
                        for id in gone {
                            self.area_since.remove(&id);
                            self.tell_closed(&id.0, View::Area(id.1), "replaced");
                        }
                        let id = (instance.clone(), key.clone());
                        self.area_since.entry(id).or_insert_with(anim::now);
                        self.ask_tree(&instance, View::Area(key));
                    }
                    None => {
                        self.areas.close(&instance, &key);
                        self.area_since.remove(&(instance, key));
                    }
                }
                fx.areas = true;
                fx.attention = true;
            }
            Event::Screenshot {
                instance,
                ask,
                request,
            } => {
                fx.screenshot = Some(crate::screenshot::Asked {
                    instance,
                    ask,
                    request,
                });
            }
        }
        fx
    }

    /// Set (or with None, clear) `instance`'s attention `key`; true if
    /// it changed. A new one is the latest.
    fn set_attention(&mut self, instance: &str, key: &str, attention: Option<Attention>) -> bool {
        let before = self.attentions.len();
        (self.attentions).retain(|h| !(h.instance == instance && h.attention.key == key));
        let Some(attention) = attention else {
            return self.attentions.len() != before;
        };
        self.attentions.push(Held {
            instance: instance.to_string(),
            attention,
            since: anim::now(),
        });
        true
    }

    /// The keys of the items `instance` is behind: its own (an app's, or
    /// a standalone widget's), or for a plugin table's, those of the
    /// standalone widgets that share it.
    pub fn items_of(&self, instance: &str) -> Vec<String> {
        if let Some(key) = instance_key(instance) {
            return vec![key];
        }
        let Some(plugin) = instance.strip_prefix("plugin:") else {
            return Vec::new();
        };
        (self.shared.iter())
            .filter(|(_, p)| p == plugin)
            .filter_map(|(i, _)| instance_key(i))
            .collect()
    }

    /// Whether any attention is set (or waits with an area): which items
    /// they light may change as instances come and go.
    fn attending(&self) -> bool {
        !self.attentions.is_empty() || self.areas.waiting().next().is_some()
    }

    /// The keys of the items an attention `instance` set lights: those
    /// of `a`'s apps, and the items of every running instance of its
    /// plugins; with neither, `instance`'s own.
    fn lit_items(&self, instance: &str, a: &Attention) -> Vec<String> {
        if a.apps.is_empty() && a.plugins.is_empty() {
            return self.items_of(instance);
        }
        let mut items: Vec<String> = a.apps.clone();
        for plugin in &a.plugins {
            let running = (self.plugins.iter())
                .filter(|(i, p)| p == plugin && self.registry.get(i).is_some())
                .flat_map(|(i, _)| self.items_of(i));
            for key in running {
                if !items.contains(&key) {
                    items.push(key);
                }
            }
        }
        items
    }

    /// The attentions set, oldest first, as the docks show them: the
    /// plugins' own, and those of the areas waiting in the queue.
    pub fn attentions(&self) -> Vec<attention::Attention> {
        let shown = |instance: &str, a: &Attention, since: f64| attention::Attention {
            id: a.serial,
            color: a.color,
            pulses: a.pulses,
            reveal: a.reveal,
            items: self.lit_items(instance, a),
            since,
        };
        let own = (self.attentions.iter()).map(|h| shown(&h.instance, &h.attention, h.since));
        let waiting = (self.areas.waiting()).filter_map(|h| {
            let since = self.area_since.get(&h.id()).copied().unwrap_or(0.0);
            Some(shown(&h.instance, h.area.attention.as_ref()?, since))
        });
        let mut all: Vec<attention::Attention> = own.chain(waiting).collect();
        all.sort_by(|a, b| a.since.total_cmp(&b.since));
        all
    }

    // -- banners and areas ---------------------------------------------------

    pub fn set_banner_edges(&mut self, edges: Vec<crate::config::Position>) {
        if self.banner_edges != edges {
            self.banner_edges = edges;
            for (instance, key) in self.banners.ids() {
                self.ask_banner(&instance, key);
            }
        }
    }

    fn ask_banner(&mut self, instance: &str, key: String) {
        if self.banner_edges.is_empty() {
            self.ask_tree(instance, View::Banner(key));
        } else {
            for edge in self.banner_edges.clone() {
                self.ask_tree(instance, edge.banner(key.clone()));
            }
        }
    }

    /// Ask `instance` for the tree of `view`.
    fn ask_tree(&mut self, instance: &str, view: View) {
        if let Some(rt) = &self.runtime
            && let Some(ticket) =
                rt.request(instance, RequestKind::Tree(view.clone()), ICON_TIMEOUT)
        {
            let now = Instant::now();
            self.trees.retain(|_, (_, _, until)| *until >= now);
            (self.trees).insert(ticket.id, (instance.to_string(), view, ticket.deadline));
        }
    }

    /// Tell `instance` its banner or area `view` went by itself.
    fn tell_closed(&self, instance: &str, view: View, why: &str) {
        if let Some(rt) = &self.runtime {
            let kind = RequestKind::Closed {
                view,
                why: why.to_string(),
            };
            rt.request(instance, kind, MESSAGE_TIMEOUT);
        }
    }

    /// A tree of a banner or an area arrived (`Err`: the hook failed,
    /// which keeps the one shown).
    fn tree_arrived(
        &mut self,
        instance: &str,
        view: View,
        result: Result<Reply, String>,
        fx: &mut Effect,
    ) {
        let tree = match result {
            Ok(Reply::Popup(tree)) => tree,
            _ => return,
        };
        match view {
            View::Banner(_) | View::LeftBanner(_) | View::RightBanner(_) => {
                use crate::config::Position;
                let edge = match view {
                    View::LeftBanner(_) => Position::Left,
                    View::RightBanner(_) => Position::Right,
                    _ => Position::Bottom,
                };
                let gone =
                    self.banners
                        .set_tree_at(instance, view.key(), edge, tree, Instant::now());
                for (i, k) in gone {
                    let why = banners::Why::Replaced.name();
                    self.tell_closed(&i, View::Banner(k), why);
                }
                fx.banners = true;
            }
            View::Area(key) => {
                self.areas.set_tree(instance, &key, tree);
                fx.areas = true;
                fx.attention = true;
            }
        }
    }

    /// The banners plugins show.
    pub fn banners(&self) -> &banners::Stack {
        &self.banners
    }

    /// At most `max` banners show.
    pub fn set_banner_max(&mut self, max: usize) {
        self.banners.set_max(max, Instant::now());
    }

    /// The pointer is on banner `id` (or none).
    pub fn hover_banner(&mut self, id: Option<&BannerId>) {
        self.banners.hover(id, Instant::now());
    }

    /// Close the banners whose time is up; true if any did.
    pub fn expire_banners(&mut self) -> bool {
        let gone = self.banners.expire(Instant::now());
        for (instance, key) in &gone {
            self.tell_closed(
                instance,
                View::Banner(key.clone()),
                banners::Why::Timeout.name(),
            );
        }
        !gone.is_empty()
    }

    /// When the next banner's time is up.
    pub fn banner_due(&self) -> Option<Duration> {
        self.banners.next_due(Instant::now())
    }

    /// The user dismissed banner `id`.
    pub fn dismiss_banner(&mut self, id: &BannerId) {
        let (instance, key) = id;
        if self.banners.close(instance, key, Instant::now()) {
            let why = banners::Why::Dismissed.name();
            self.tell_closed(instance, View::Banner(key.clone()), why);
        }
    }

    /// The areas plugins opened.
    pub fn areas(&self) -> &areas::Queue {
        &self.areas
    }

    /// Area `id` closed by itself (`why`: `dismissed`, `closed`).
    pub fn close_area(&mut self, id: &AreaId, why: &str) -> bool {
        let (instance, key) = id;
        if !self.areas.close(instance, key) {
            return false;
        }
        self.area_since.remove(id);
        self.tell_closed(instance, View::Area(key.clone()), why);
        true
    }

    /// Something happened to node `key` of banner or area `view` of
    /// `instance`.
    pub fn view_event(
        &self,
        instance: &str,
        view: View,
        key: String,
        event: PopupEvent,
        activation: Option<Activation>,
    ) {
        if let Some(rt) = &self.runtime {
            let kind = RequestKind::ViewInteraction { view, key, event };
            rt.request_with_activation(instance, kind, ICON_TIMEOUT, activation);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wl_shell_config::ConfigFile;

    fn parse(s: &str) -> Config {
        <Config as ConfigFile>::parse(s).unwrap()
    }

    /// Plugin files in `dir` alone.
    fn on_path(dir: &Path) -> Dirs {
        Dirs::with(None, &[dir.to_path_buf()], &[])
    }

    /// The test plugins (`tests/plugins/`) on the search path, then the
    /// checkout's (`shared`), for the libraries they `require`.
    fn test_plugins() -> Dirs {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"));
        Dirs::with(
            None,
            &[dir.join("tests/plugins")],
            &[dir.join("../../plugins")],
        )
    }

    /// The checkout's plugins (`plugins/`: the clock, the player, ...) on
    /// the search path, as a package installs them.
    fn shared() -> Dirs {
        on_path(&Path::new(env!("CARGO_MANIFEST_DIR")).join("../../plugins"))
    }

    #[test]
    fn optional_plugins_load() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../plugins");
        // On the search path, as `$WL_SHELL_PLUGIN_PATH` puts it: a
        // plugin is `<name>.lua` or `<name>/init.lua` (a folder without
        // one, like the libraries in `shell/`, is not a plugin).
        let dirs = Dirs::with(None, std::slice::from_ref(&root), &[]);
        let tables = BTreeMap::new();
        let found = Plugins {
            tables: &tables,
            dirs: &dirs,
        };
        let mut plugins: Vec<(String, PathBuf)> = std::fs::read_dir(&root)
            .unwrap_or_else(|err| panic!("{}: {err}", root.display()))
            .map(|entry| entry.unwrap().path())
            .filter_map(|path| {
                let name = path.file_stem()?.to_str()?.to_string();
                match found.source(&name)? {
                    Source::File(file) if file.is_file() => Some((name, file)),
                    _ => None,
                }
            })
            .collect();
        assert!(
            !plugins.is_empty(),
            "no plugins found in {}",
            root.display()
        );
        plugins.sort();
        plugins.dedup();
        // Plugins in folders are packages: `<name>/init.lua`; every one
        // the dock used to build in is among them.
        for name in ["workspaces", "calc", "clock", "notifications", "urgency"] {
            let init = format!("{name}/init.lua");
            assert!(
                (plugins.iter()).any(|(n, p)| n == name && p.ends_with(&init)),
                "{name}: {plugins:?}"
            );
        }
        assert!(!plugins.iter().any(|(n, _)| n == "shell"));

        for (name, path) in plugins {
            let (send, recv) = std::sync::mpsc::channel();
            let settings = Settings {
                dirs: dirs.search.clone(),
                ..Settings::default()
            };
            let rt = Runtime::new(settings, move |event| {
                let _ = send.send(event);
            })
            .unwrap();
            rt.configure(vec![InstanceSpec {
                id: plugin_instance(&name),
                plugin: name.clone(),
                source: Source::File(path.clone()),
                role: Role::Plugin,
                app: None,
                options: serde_json::json!({}),
                budget: 1_000_000,
                shared: false,
            }]);

            let deadline = Instant::now() + Duration::from_secs(10);
            loop {
                match recv.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                    Ok(Event::Loaded { .. }) => break,
                    Ok(Event::Failed { error, .. }) => panic!("{}: {error}", path.display()),
                    Ok(_) => continue,
                    Err(err) => panic!("{}: no load result: {err}", path.display()),
                }
            }
        }
    }

    #[test]
    fn placements_and_plugin_tables() {
        let c = parse(
            r#"
            [plugin.clock]
            format = "%H"
            zone = "UTC"

            [app.foot]
            widget = { plugin = "clock", format = "%M" }

            [app.firefox]
            widget = "clock"
            "#,
        );
        let dirs = Dirs::with(Some(Path::new("/nonexistent/config.toml")), &[], &[]);
        let dir = &dirs.search[0];
        let specs = specs(&c, &dirs, &[]);
        let ids: Vec<&str> = specs.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(ids, ["plugin:clock", "app:firefox", "app:foot"]);
        // The file it would be, since there is none: nothing is built in.
        assert_eq!(specs[0].source, Source::File(dir.join("clock.lua")));
        assert_eq!(specs[0].role, Role::Plugin);
        assert_eq!(specs[1].role, Role::Widget);
        // The placement's options over the plugin table's.
        assert_eq!(specs[1].options["format"], "%H");
        assert_eq!(specs[2].options["format"], "%M");
        assert_eq!(specs[2].options["zone"], "UTC");
        assert_eq!(specs[2].budget, 1_000_000);
        assert_eq!(
            watched(&c, &dirs),
            [
                dir.join("clock"),
                dir.join("clock/init.lua"),
                dir.join("clock.lua")
            ]
        );
        // Off: nothing runs.
        let off = parse("[widgets]\nenabled = false\n[app.foot]\nwidget = \"clock\"");
        assert!(super::specs(&off, &dirs, &[]).is_empty());
    }

    #[test]
    fn standalone_widgets_run_while_placed() {
        let c = parse(
            r#"
            [plugin.clock]
            format = "%H"

            [widget.clock]
            name = "Clock"
            popup-delay = 600
            format = "%M"

            [widget.utc]
            plugin = "clock"
            zone = "UTC"
            "#,
        );
        let dirs = Dirs::with(Some(Path::new("/nonexistent/config.toml")), &[], &[]);
        assert_eq!(c.widget["clock"].name.as_deref(), Some("Clock"));
        assert_eq!(c.widget["clock"].popup_delay, Some(600));
        assert_eq!(c.widget["utc"].plugin_for("utc"), "clock");
        // Only the placed ones, and only those with a table.
        let placed = ["utc".to_string(), "gone".to_string(), "clock".to_string()];
        let specs = specs(&c, &dirs, &placed);
        let ids: Vec<&str> = specs.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(ids, ["plugin:clock", "widget:utc", "widget:clock"]);
        assert_eq!((specs[1].role, specs[1].app.as_ref()), (Role::Widget, None));
        assert_eq!(specs[1].plugin, "clock");
        assert_eq!(specs[1].options["format"], "%H");
        assert_eq!(specs[1].options["zone"], "UTC");
        // Its own keys but `plugin`, `name` and `popup-delay` are options.
        assert_eq!(specs[2].options["format"], "%M");
        assert!(specs[2].options.get("name").is_none());
        assert!(specs[2].options.get("popup-delay").is_none());
        assert!(standalone(&c, "clock") && !standalone(&c, "gone"));
        // Instances and items' keys.
        let key = dock::widget_key("utc");
        assert_eq!(key_instance(&key), "widget:utc");
        assert_eq!(instance_key("widget:utc"), Some(key));
        assert_eq!(instance_key("app:a:b").as_deref(), Some("a:b"));
        assert_eq!(key_instance("a:b"), "app:a:b");
        assert_eq!(instance_key("plugin:clock"), None);
        // Bad tables are config errors.
        let err = |s: &str| <Config as ConfigFile>::parse(s).unwrap_err();
        assert!(err("[widget.a]\nplugin = 1").contains("plugin"));
        assert!(err("[widget.a]\nplugin = '../x'").contains("bad plugin name"));
        assert!(err("[widget.a]\npopup-delay = 'x'").contains("popup-delay"));
    }

    #[test]
    fn lookup() {
        let dir = std::env::temp_dir().join(format!("wl-dock-plugins-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let c = parse(
            r#"
            [plugin.mine]
            plugin = "other"
            "#,
        );
        let installed = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../plugins");
        let dirs = Dirs::with(None, std::slice::from_ref(&dir), &[installed]);
        // A user file replaces the installed one; nothing is built in.
        for name in ["calc", "clock", "player", "calendar"] {
            assert_eq!(source(&c, &Dirs::default(), name), None);
            assert!(matches!(
                source(&c, &dirs, name),
                Some(Source::File(f)) if f.ends_with(format!("{name}/init.lua"))
            ));
        }
        std::fs::write(dir.join("calc.lua"), "return {}").unwrap();
        assert_eq!(
            source(&c, &dirs, "calc"),
            Some(Source::File(dir.join("calc.lua")))
        );
        // A table runs its `plugin`, found along the path.
        assert_eq!(
            source(&c, &dirs, "mine"),
            Some(Source::File(dir.join("other.lua")))
        );
        // `path` is gone: an error, not an option.
        let err = <Config as ConfigFile>::parse("[plugin.mine]\npath = 'x.lua'").unwrap_err();
        assert!(err.contains("path"), "{err}");
        // Unknown: the file it would be.
        assert_eq!(
            source(&c, &dirs, "other"),
            Some(Source::File(dir.join("other.lua")))
        );
        assert_eq!(source(&c, &Dirs::default(), "other"), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_names_an_app_goes_by() {
        let c = parse(
            "[app.firefox]\nwidget = 'player'\n[app.foot]\nname = ' Terminal '\nwidget = 'player'",
        );
        // Before its entry is known: its ID (and configured name).
        let specs = specs(&c, &shared(), &[]);
        assert_eq!(specs[0].app, Some(AppInfo::new("firefox")));
        assert_eq!(
            specs[1].app.as_ref().unwrap().name.as_deref(),
            Some("Terminal")
        );
        let entry = AppEntry {
            desktop_id: "org.mozilla.firefox.desktop".into(),
            name: "Firefox".into(),
            wm_class: Some("firefox".into()),
            ..Default::default()
        };
        assert_eq!(
            app_info(&c, "firefox", Some(&entry)),
            AppInfo {
                id: "firefox".into(),
                desktop: Some("org.mozilla.firefox".into()),
                wm_class: Some("firefox".into()),
                name: Some("Firefox".into()),
            }
        );
        // The configured name goes over the entry's.
        assert_eq!(
            app_info(&c, "foot", Some(&entry)).name.as_deref(),
            Some("Terminal")
        );
    }

    #[test]
    fn arriving_images_repaint_the_icons_that_show_them() {
        let mut w = Widgets::default();
        let image = |src: &str| {
            let mut n = Node::new(wl_shell_render::ui::Kind::Col);
            n.children.push(Node::new(wl_shell_render::ui::Kind::Image {
                src: src.into(),
                pixels: None,
                fit: Default::default(),
                radius: 0.0,
                blur: 0.0,
                opacity: 1.0,
                shadow: None,
            }));
            Arc::new(n)
        };
        w.icons.insert(
            "a".into(),
            WidgetIcon {
                version: 1,
                tree: image("https://x/a.png"),
            },
        );
        w.icons.insert(
            "b".into(),
            WidgetIcon {
                version: 2,
                tree: image("https://x/b.png"),
            },
        );
        w.versions = 2;
        assert!(w.image_arrived("https://x/a.png"));
        assert!(w.icons["a"].version > 2 && w.icons["b"].version == 2);
        assert!(!w.image_arrived("https://x/c.png"));
    }

    /// Messages through the runtime: a socket client's ask is replied
    /// to, cancelled by the plugin, unanswered when the plugin fails, and
    /// cancelled when the client goes; an emit reaches every plugin that
    /// takes it; a plugin asks another (not itself) and hears back; and
    /// a standalone widget of a plugin that takes messages shares its
    /// plugin table's state.
    #[test]
    fn messages_between_the_socket_and_plugins() {
        let dir = std::env::temp_dir().join(format!("wl-dock-messages-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("agent.lua"),
            "local held
             return {
               topics = { 'agent.permission', 'agent.notify' },
               on_message = function(msg, reply)
                 if msg.topic == 'agent.notify' then
                   shell.ask('notifications.post', { summary = msg.payload.message }, function(id, err)
                     shell.emit('agent.logged', tostring(id) .. ':' .. tostring(err))
                   end)
                   shell.ask('agent.permission', 'to myself?', function(_, err)
                     shell.emit('agent.logged', err)
                   end)
                   return
                 end
                 local tool = msg.payload.tool
                 if tool == 'Bash' then
                   reply({ decision = 'allow', agent = msg.meta.agent }, { exit = 3, stderr = 'ok' })
                 elseif tool == 'Wait' then held = reply
                 elseif tool == 'Crash' then error('boom')
                 else reply.cancel() end
               end,
               on_cancel = function(id) shell.emit('agent.cancelled', tostring(id == held.id)) end,
             }",
        )
        .unwrap();
        std::fs::write(
            dir.join("notes.lua"),
            "local got = {}
             return {
               topics = { 'notifications.post', 'agent.logged', 'agent.cancelled', 'agent.notify' },
               label = function() return table.concat(got, ' ') end,
               on_message = function(msg, reply)
                 local p = msg.payload
                 if msg.topic == 'notifications.post' then
                   got[#got + 1] = 'post:' .. p.summary .. ':' .. msg.from
                   reply(7)
                 elseif msg.topic == 'agent.notify' then
                   got[#got + 1] = 'notify:' .. msg.from
                 else
                   got[#got + 1] = msg.topic .. ':' .. p
                 end
                 shell.redraw()
               end,
             }",
        )
        .unwrap();
        let c = parse("[plugin.agent]\n[plugin.notes]\n[widget.notes]\nname = 'Notes'");
        let (send, recv) = std::sync::mpsc::channel();
        let send = std::sync::Mutex::new(send);
        let mut w = Widgets::default();
        w.start(move |e| {
            let _ = send.lock().unwrap().send(e);
        })
        .unwrap();
        let specs = specs(&c, &on_path(&dir), &["notes".to_string()]);
        assert!(specs.iter().any(|s| s.id == "widget:notes" && s.shared));
        w.configure(specs);
        let end = Instant::now() + Duration::from_secs(10);
        type Recv = std::sync::mpsc::Receiver<Event>;
        /// Take events until `done` says so.
        fn pump(
            w: &mut Widgets,
            recv: &Recv,
            end: Instant,
            done: &mut dyn FnMut(&Widgets, Effect) -> bool,
        ) {
            loop {
                let e = recv.recv_timeout(end - Instant::now()).expect("in time");
                if let Event::Failed { instance, error } = &e
                    && !error.contains("boom")
                {
                    panic!("{instance}: {error}");
                }
                let fx = w.event(e);
                if done(w, fx) {
                    return;
                }
            }
        }
        /// The reply to the socket client `client`'s ask.
        fn reply_to(
            w: &mut Widgets,
            recv: &Recv,
            end: Instant,
            client: u64,
        ) -> Option<MessageReply> {
            let mut got = None;
            pump(w, recv, end, &mut |_, fx| match fx.reply {
                Some((c, reply)) if c == client => {
                    got = Some(reply);
                    true
                }
                _ => false,
            });
            got.unwrap()
        }
        /// Until the notes widget's label (its plugin table's state)
        /// holds `want`.
        fn wait_label(w: &mut Widgets, recv: &Recv, end: Instant, want: &dyn Fn(&str) -> bool) {
            let key = dock::widget_key("notes");
            let ok = |w: &Widgets| w.labels().get(&key).is_some_and(|l| want(l));
            if !ok(w) {
                pump(w, recv, end, &mut |w, _| ok(w));
            }
        }
        pump(&mut w, &recv, end, &mut |w, _| {
            ["plugin:agent", "plugin:notes", "widget:notes"]
                .iter()
                .all(|i| w.registry.get(i).is_some())
        });
        let mut client = 0;
        let mut ask = |w: &mut Widgets, payload: serde_json::Value| {
            client += 1;
            let mut m = Message::new("agent.permission", payload, "socket");
            m.meta.insert("agent".into(), "claude".into());
            assert!(w.ask(m, Asker::Socket(client), None));
            client
        };
        let c = ask(&mut w, serde_json::json!({ "tool": "Bash" }));
        let reply = reply_to(&mut w, &recv, end, c).expect("a reply");
        assert_eq!(
            reply.out,
            serde_json::json!({ "decision": "allow", "agent": "claude" })
        );
        assert_eq!((reply.exit, reply.stderr.as_deref()), (3, Some("ok")));
        let c = ask(&mut w, serde_json::json!({ "tool": "Read" }));
        assert_eq!(reply_to(&mut w, &recv, end, c), None);
        let c = ask(&mut w, serde_json::json!({ "tool": "Crash" }));
        assert_eq!(reply_to(&mut w, &recv, end, c), None);

        // Held, then its client goes away.
        let c = ask(&mut w, serde_json::json!({ "tool": "Wait" }));
        w.cancel_ask(c);
        wait_label(&mut w, &recv, end, &|l| l.contains("agent.cancelled:true"));

        // Both take it; the agent asks the notes, but not itself.
        let notify = Message::new(
            "agent.notify",
            serde_json::json!({ "message": "done" }),
            "socket",
        );
        assert_eq!(w.emit(notify, None), 2);
        wait_label(&mut w, &recv, end, &|l| {
            [
                "notify:socket",
                "post:done:agent",
                "agent.logged:7:nil",
                "agent.logged:no plugin takes agent.permission",
            ]
            .iter()
            .all(|s| l.contains(s))
        });
        // Nobody takes it.
        let none = Message::new("nobody.here", serde_json::Value::Null, "socket");
        assert!(!w.ask(none, Asker::Socket(99), None));
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Attention from a plugin table's state is on its shared standalone
    /// widget's item, from an app's widget on the app; `app` lights apps,
    /// `plugin` the items of each of its running instances, both together;
    /// a plugin that starts later is picked up. Set again by key it is a
    /// new one, the latest last; and it goes when cleared, or when its
    /// state goes.
    #[test]
    fn attentions_on_the_plugins_items() {
        let dir = std::env::temp_dir().join(format!("wl-dock-attention-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("bell.lua"),
            "return {
               topics = { 'bell.ring', 'bell.quiet' },
               label = function() return 'Bell' end,
               on_message = function(msg)
                 if msg.topic == 'bell.quiet' then shell.attention.clear('ring') return end
                 local t = msg.payload
                 t.key, t.color, t.pulses = 'ring', '#e5a50a', 2
                 shell.attention(t)
               end,
             }",
        )
        .unwrap();
        std::fs::write(
            dir.join("app.lua"),
            "return { setup = function() shell.attention{ style = 'bounce', pulses = 0 } end,
                      label = function() return 'x' end }",
        )
        .unwrap();
        std::fs::write(
            dir.join("late.lua"),
            "return { label = function() return 'late' end }",
        )
        .unwrap();
        let config = "[plugin.bell]\n[widget.bell]\n[plugin.app]\n[app.foot]\nwidget = 'app'\n\
                      [plugin.late]\n";
        let c = parse(config);
        let dirs = on_path(&dir);
        let (send, recv) = std::sync::mpsc::channel();
        let send = std::sync::Mutex::new(send);
        let mut w = Widgets::default();
        w.start(move |e| {
            let _ = send.lock().unwrap().send(e);
        })
        .unwrap();
        let specs = specs(&c, &dirs, &["bell".to_string()]);
        w.configure(specs.clone());
        let end = Instant::now() + Duration::from_secs(10);
        let until = |w: &mut Widgets, done: &dyn Fn(&Widgets) -> bool| {
            while !done(w) {
                let e = recv.recv_timeout(end - Instant::now()).expect("in time");
                if let Event::Failed { instance, error } = &e {
                    panic!("{instance}: {error}");
                }
                w.event(e);
            }
        };
        until(&mut w, &|w| {
            w.registry.get("plugin:bell").is_some() && w.attentions().len() == 1
        });
        // The app's widget (and the plugin table of the same plugin,
        // which isn't kept, so its setup's attention went with it). Its
        // `style` is from before: ignored.
        let app = w.attentions().remove(0);
        assert_eq!(app.pulses, 0);
        assert_eq!(app.items, ["foot"]);
        let ring = |w: &mut Widgets, payload: serde_json::Value| {
            let m = Message::new("bell.ring", payload, "socket");
            assert_eq!(w.emit(m, None), 1);
        };
        let last = |w: &Widgets| w.attentions().pop().unwrap();
        // Neither `app` nor `plugin`: its own.
        ring(&mut w, serde_json::json!({}));
        until(&mut w, &|w| w.attentions().len() == 2);
        let bell = last(&w);
        assert_eq!(bell.items, [dock::widget_key("bell")]);
        assert_eq!(bell.color, wl_shell_lua::ui::Color::Rgba(0xe5a50aff));
        // Again by key: a new one, the latest; on an app.
        ring(&mut w, serde_json::json!({ "app": "kitty" }));
        until(&mut w, &|w| last(w).items == ["kitty"]);
        assert_eq!(w.attentions().len(), 2);
        assert_ne!(last(&w).id, bell.id);
        // On a plugin: the items of each of its instances (the plugin
        // table's has none).
        ring(&mut w, serde_json::json!({ "plugin": "app" }));
        until(&mut w, &|w| last(w).items == ["foot"]);
        // Both.
        ring(
            &mut w,
            serde_json::json!({ "app": ["kitty"], "plugin": ["bell"] }),
        );
        let both = vec!["kitty".to_string(), dock::widget_key("bell")];
        until(&mut w, &|w| last(w).items == both);
        // A plugin not running yet: nothing (the whole dock), until it
        // starts.
        ring(&mut w, serde_json::json!({ "plugin": "late" }));
        until(&mut w, &|w| last(w).items.is_empty());
        let later = format!("{config}[app.kitty]\nwidget = 'late'\n");
        let more = super::specs(&parse(&later), &dirs, &["bell".to_string()]);
        w.configure(more);
        until(&mut w, &|w| last(w).items == ["kitty"]);
        w.configure(specs.clone());
        until(&mut w, &|w| last(w).items.is_empty());
        let quiet = Message::new("bell.quiet", serde_json::Value::Null, "socket");
        w.emit(quiet, None);
        until(&mut w, &|w| w.attentions().len() == 1);
        // Its state goes: so does its attention.
        ring(&mut w, serde_json::json!({}));
        until(&mut w, &|w| w.attentions().len() == 2);
        w.configure(specs.into_iter().filter(|s| s.plugin != "bell").collect());
        until(&mut w, &|w| w.attentions().len() == 1);
        assert_eq!(w.attentions()[0].items, ["foot"]);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Banners and areas from a plugin table: their trees come, a banner
    /// dismissed is told to its plugin, a prompt replaces a panel (told
    /// too) and its attention shows while another waits.
    #[test]
    fn banners_and_areas() {
        let dir = std::env::temp_dir().join(format!("wl-dock-views-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("bell.lua"),
            "local log = {}
             return {
               topics = { 'bell.post', 'bell.panel', 'bell.prompt' },
               on_message = function(msg)
                 if msg.topic == 'bell.post' then
                   shell.banner.show{ key = msg.payload, timeout = 0 }
                 elseif msg.topic == 'bell.panel' then
                   shell.area.open{ key = 'history' }
                 else
                   shell.area.open{ key = msg.payload, kind = 'prompt',
                                   attention = { color = '#e5a50a' } }
                 end
               end,
               banner = function(key) return shell.ui.text(key .. ' ' .. #log) end,
               area = function(key) return shell.ui.text(key) end,
               on_banner_closed = function(key, why)
                 log[#log + 1] = key .. ' ' .. why
                 shell.redraw()
               end,
               on_area_closed = function(key, why)
                 log[#log + 1] = key .. ' ' .. why
                 shell.redraw()
               end,
             }",
        )
        .unwrap();
        let c = parse("[plugin.bell]");
        let (send, recv) = std::sync::mpsc::channel();
        let send = std::sync::Mutex::new(send);
        let mut w = Widgets::default();
        w.start(move |e| {
            let _ = send.lock().unwrap().send(e);
        })
        .unwrap();
        w.configure(specs(&c, &on_path(&dir), &[]));
        let end = Instant::now() + Duration::from_secs(10);
        let until = |w: &mut Widgets, done: &dyn Fn(&Widgets) -> bool| {
            while !done(w) {
                let e = recv.recv_timeout(end - Instant::now()).expect("in time");
                if let Event::Failed { instance, error } = &e {
                    panic!("{instance}: {error}");
                }
                w.event(e);
            }
        };
        until(&mut w, &|w| w.registry.get("plugin:bell").is_some());
        let send = |w: &mut Widgets, topic: &str, payload: &str| {
            let m = Message::new(topic, serde_json::json!(payload), "socket");
            assert_eq!(w.emit(m, None), 1);
        };
        let texts = |w: &Widgets| -> Vec<String> {
            (w.banners().shown().into_iter())
                .filter_map(|h| match &h.tree(crate::config::Position::Bottom)?.kind {
                    wl_shell_lua::ui::Kind::Text { text, .. } => Some(text.clone()),
                    _ => None,
                })
                .collect()
        };
        send(&mut w, "bell.post", "a");
        send(&mut w, "bell.post", "b");
        until(&mut w, &|w| texts(w).len() == 2);
        // Newest nearest the dock; no timeout set.
        assert_eq!(texts(&w), ["b 0", "a 0"]);
        assert_eq!(w.banner_due(), None);
        // Dismissed: the plugin hears it (and redraws the other).
        w.dismiss_banner(&("plugin:bell".into(), "b".into()));
        until(&mut w, &|w| texts(w) == ["a 1"]);
        // A panel, then a prompt replaces it; a second prompt waits with
        // its attention.
        send(&mut w, "bell.panel", "");
        until(&mut w, &|w| w.areas().current().is_some());
        assert_eq!(w.areas().current().unwrap().area.key, "history");
        assert!(w.attentions().is_empty());
        send(&mut w, "bell.prompt", "p1");
        until(&mut w, &|w| {
            w.areas().current().is_some_and(|h| h.area.key == "p1")
        });
        send(&mut w, "bell.prompt", "p2");
        until(&mut w, &|w| w.attentions().len() == 1);
        // Its tree came: it waits, its attention on.
        until(&mut w, &|w| w.areas().all_drawn());
        assert_eq!(w.areas().position(), Some((1, 2)));
        assert_eq!(w.attentions().len(), 1);
        // The user closes the first: the second shows, nothing waits.
        assert!(w.close_area(&("plugin:bell".into(), "p1".into()), "dismissed"));
        assert!(w.attentions().is_empty());
        until(&mut w, &|w| texts(w) == ["a 3"]);
        // Its state goes: so do its banners and areas.
        w.configure(Vec::new());
        until(&mut w, &|w| {
            w.banners().shown().is_empty() && w.areas().is_empty()
        });
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// An OSD shows in its own slot beside the cards; shown again, the
    /// cards stay as they are; another plugin's OSD takes the slot once
    /// its tree comes, and the first hears `replaced`.
    #[test]
    fn osd_slot() {
        let c = parse(
            "[plugin.light]\nplugin = 'osd'\nkey = 'light'\n\
             [plugin.volume]\nplugin = 'osd'\nkey = 'volume'",
        );
        let (send, recv) = std::sync::mpsc::channel();
        let send = std::sync::Mutex::new(send);
        let mut w = Widgets::default();
        w.start(move |e| {
            let _ = send.lock().unwrap().send(e);
        })
        .unwrap();
        w.configure(specs(&c, &test_plugins(), &[]));
        let end = Instant::now() + Duration::from_secs(10);
        let until = |w: &mut Widgets, done: &dyn Fn(&Widgets) -> bool| {
            while !done(w) {
                let e = recv.recv_timeout(end - Instant::now()).expect("in time");
                if let Event::Failed { instance, error } = &e {
                    panic!("{instance}: {error}");
                }
                w.event(e);
            }
        };
        until(&mut w, &|w| {
            w.registry.get("plugin:light").is_some() && w.registry.get("plugin:volume").is_some()
        });
        let send = |w: &mut Widgets, topic: &str, payload: &str| {
            let m = Message::new(topic, serde_json::json!(payload), "socket");
            w.emit(m, None);
        };
        fn text(n: &Node) -> Option<String> {
            (n.walk().into_iter()).find_map(|n| match &n.kind {
                wl_shell_lua::ui::Kind::Text { text, .. } => Some(text.clone()),
                _ => None,
            })
        }
        let cards = |w: &Widgets| -> Vec<String> {
            (w.banners().shown().into_iter())
                .filter_map(|h| text(h.tree(crate::config::Position::Bottom)?))
                .collect()
        };
        let osd = |w: &Widgets| -> Option<(String, String)> {
            let h = w.banners().osd()?;
            Some((
                h.instance.clone(),
                text(h.tree(crate::config::Position::Bottom)?)?,
            ))
        };
        // Two cards and an OSD: the cards in the stack, the OSD in its
        // slot.
        send(&mut w, "osd.card", "light a");
        send(&mut w, "osd.card", "light b");
        send(&mut w, "osd.show", "light 40");
        until(&mut w, &|w| cards(w).len() == 2 && osd(w).is_some());
        assert_eq!(cards(&w), ["b", "a"]);
        assert_eq!(w.banners().waiting(), 0);
        assert_eq!(osd(&w), Some(("plugin:light".into(), "light 40".into())));
        // Shown again: updated in place, the cards as they were.
        send(&mut w, "osd.show", "light 45");
        until(&mut w, &|w| osd(w).is_some_and(|(_, t)| t == "light 45"));
        assert_eq!(cards(&w), ["b", "a"]);
        // Another plugin's: it takes the slot, and the first hears it.
        send(&mut w, "osd.show", "volume 70");
        until(&mut w, &|w| {
            osd(w).is_some_and(|(i, t)| i == "plugin:volume" && t == "volume 70")
        });
        until(&mut w, &|w| {
            cards(w).first().is_some_and(|t| t == "light replaced")
        });
        assert_eq!(cards(&w), ["light replaced", "b", "a"]);
        assert_eq!(w.banners().keys_of("plugin:light"), ["a", "b", "heard"]);
    }

    /// The player loads (whatever the session bus has), with its
    /// `mpris` module.
    #[test]
    fn the_player_loads() {
        let (send, recv) = std::sync::mpsc::channel();
        let send = std::sync::Mutex::new(send);
        let mut w = Widgets::default();
        w.start(move |e| {
            let _ = send.lock().unwrap().send(e);
        })
        .unwrap();
        let c = parse("[widget.nowplaying]\nplugin = 'player'\n[app.spotify]\nwidget = 'player'");
        w.set_dirs(&shared());
        w.configure(specs(&c, &shared(), &["nowplaying".to_string()]));
        let end = Instant::now() + Duration::from_secs(5);
        let mut loaded = 0;
        while loaded < 2 {
            match recv.recv_timeout(end - Instant::now()).expect("not loaded") {
                Event::Failed { error, .. } => panic!("{error}"),
                e @ Event::Loaded { .. } => {
                    loaded += 1;
                    w.event(e);
                }
                _ => {}
            }
        }
        let key = dock::widget_key("nowplaying");
        assert!(w.supports_popup(&key) && w.supports_popup("spotify"));
    }

    #[test]
    fn widget_keys() {
        let err = |s: &str| <Config as ConfigFile>::parse(s).unwrap_err();
        assert!(err("[app.a]\nwidget = 1").contains("widget"));
        assert!(err("[app.a]\nwidget = { format = 'x' }").contains("plugin"));
        assert!(err("[app.a]\nwidget = '../x'").contains("bad plugin name"));
        assert!(<Config as ConfigFile>::parse("[widgets]\nbudget = 5").is_err());
        let c = parse("[app.a]\nwidget = 'clock'\npopup-delay = 400\n[widgets]\npopup-delay = 0");
        let a = c.app("a").unwrap();
        assert_eq!(a.widget.as_ref().unwrap().plugin, "clock");
        assert_eq!((a.popup_delay, c.widgets.popup_delay), (Some(400), 0));
    }

    #[test]
    fn kitchen_sink_popup_loads() {
        use wl_shell_lua::channel::PopupEvent;
        use wl_shell_render::ui::{Drive, Kind};
        let (send, recv) = std::sync::mpsc::channel();
        let mut w = Widgets::default();
        w.start(move |e| {
            let _ = send.send(e);
        })
        .unwrap();
        w.set_tile(Some(TileBase {
            size: 96.0,
            axis: Axis::Horizontal,
            scale: 1,
        }));
        // A test plugin: loaded from its file under tests/.
        let c = parse("[plugin.kitchen-sink]\n[app.demo]\nwidget = 'kitchen-sink'");
        let specs = specs(&c, &test_plugins(), &[]);
        w.set_dirs(&test_plugins());
        w.configure(specs);
        let end = Instant::now() + Duration::from_secs(5);
        while !(w.supports_popup("demo") && w.icons().contains_key("demo")) {
            w.event(recv.recv_timeout(end - Instant::now()).unwrap());
        }
        let spinner = |tree: &Node| {
            (tree.walk().into_iter())
                .find(|n| n.key.as_deref() == Some("spin"))
                .cloned()
                .expect("a spinner")
        };
        // The tile's spinner: a loop of 24 frames.
        let icon = w.icons()["demo"].clone();
        let spin = spinner(&icon.tree);
        assert!(matches!(
            &spin.kind,
            Kind::Canvas { anim: Some(a), .. }
                if a.frames.len() == 24 && matches!(a.drive, Drive::Loop { .. })
        ));
        w.select_popup(Some("demo"), None);
        let popup = |w: &mut Widgets| loop {
            let e = recv.recv_timeout(end - Instant::now()).unwrap();
            if let Event::Answer(a) = &e {
                assert!(a.result.is_ok(), "{:?}", a.result);
            }
            if let Some((_, tree)) = w.event(e).popup {
                break tree.unwrap();
            }
        };
        let tree = popup(&mut w);
        let nodes = tree.walk();
        assert!(nodes.iter().any(|n| n.handlers.commit));
        // A live seek bar and progress bar, for their own layers.
        let live = (nodes.iter())
            .filter(|n| {
                matches!(
                    n.kind,
                    Kind::Slider { live: Some(_), .. } | Kind::Progress { live: Some(_), .. }
                )
            })
            .count();
        assert_eq!(live, 2);
        // A spinner, a pulse, a ring, a sweeping bar and an eased one.
        let animated: Vec<&str> = (nodes.iter())
            .filter(|n| n.kind.animated())
            .filter_map(|n| n.key.as_deref())
            .collect();
        assert_eq!(animated, ["spin", "pulse", "ring", "busy", "eased"]);
        // A click redraws: the label changes, the tile's spinner doesn't
        // (so it keeps turning where it was), and the ring's value moves.
        let step = |w: &mut Widgets, key: &str| {
            let kind = RequestKind::Interaction {
                key: key.into(),
                event: PopupEvent::Click,
            };
            w.notify("demo", kind);
        };
        step(&mut w, "count");
        let mut again = None;
        while again.is_none() || w.labels().get("demo").map(String::as_str) != Some("Clicked 1") {
            let fx = w.event(recv.recv_timeout(end - Instant::now()).unwrap());
            if let Some((_, tree)) = fx.popup {
                again = tree;
            }
        }
        let again = again.unwrap();
        assert_eq!(spinner(&w.icons()["demo"].tree), spin);
        assert_eq!(spinner(&again), spinner(&tree));
        step(&mut w, "step");
        let stepped = popup(&mut w);
        let ring = |t: &Node| {
            (t.walk().into_iter()).find_map(|n| match &n.kind {
                Kind::Canvas { anim: Some(a), .. } if n.key.as_deref() == Some("ring") => {
                    Some(a.drive)
                }
                _ => None,
            })
        };
        assert!(matches!(
            ring(&again),
            Some(Drive::Value { value: 0.25, .. })
        ));
        assert!(matches!(
            ring(&stepped),
            Some(Drive::Value {
                value: 0.5,
                transition: 300.0,
                ..
            })
        ));
        // Its input: typing tells `on_change` (no redraw), Enter
        // `on_submit`, which clears it and counts the note.
        let note = |t: &Node| {
            (t.walk().into_iter())
                .find(|n| n.key.as_deref() == Some("note"))
                .cloned()
                .expect("an input")
        };
        let input = note(&stepped);
        assert!(input.handlers.change && input.handlers.submit);
        assert!(matches!(&input.kind, Kind::Input { value, .. } if value.is_empty()));
        let tell = |w: &mut Widgets, event: PopupEvent| {
            let kind = RequestKind::Interaction {
                key: "note".into(),
                event,
            };
            w.notify("demo", kind);
        };
        tell(&mut w, PopupEvent::Text("Buy st".into()));
        tell(&mut w, PopupEvent::Submit("Buy stamps".into()));
        let added = loop {
            let tree = popup(&mut w);
            let counted = (tree.walk().into_iter())
                .any(|n| matches!(&n.kind, Kind::Text { text, .. } if text == "1 note"));
            if counted {
                break tree;
            }
        };
        assert!(matches!(&note(&added).kind, Kind::Input { value, .. } if value.is_empty()));
    }

    /// The clock, through the runtime and back into the labels.
    #[test]
    fn the_clock_labels_its_app() {
        let (send, recv) = std::sync::mpsc::channel();
        let send = std::sync::Mutex::new(send);
        let mut w = Widgets::default();
        w.start(move |e| {
            let _ = send.lock().unwrap().send(e);
        })
        .unwrap();
        let c = parse("[app.foot]\nwidget = { plugin = 'clock', format = 'at %Y' }");
        w.set_dirs(&shared());
        w.configure(specs(&c, &shared(), &[]));
        let year = std::process::Command::new("date")
            .arg("+%Y")
            .output()
            .unwrap();
        let want = format!("at {}", String::from_utf8_lossy(&year.stdout).trim());
        let end = Instant::now() + Duration::from_secs(5);
        while w.labels().get("foot") != Some(&want) {
            let e = recv.recv_timeout(end - Instant::now()).expect("no label");
            w.event(e);
        }
    }

    /// The image-shrink and follow-logs examples from Tab: found for
    /// their subjects, choices filled from the plugin, run with them; and
    /// choices that come too late leave a level with nothing to choose.
    #[test]
    fn launcher_actions_from_tab() {
        use crate::actions::{self, Context, Does, FileType, Level, Subject};
        let (send, recv) = std::sync::mpsc::channel();
        let send = std::sync::Mutex::new(send);
        let mut w = Widgets::default();
        w.start(move |e| {
            let _ = send.lock().unwrap().send(e);
        })
        .unwrap();
        let c = parse("[plugin.launcher-actions]\ndry = true\n[widgets]\nbudget = 1000000000");
        w.configure(specs(&c, &test_plugins(), &[]));
        let end = Instant::now() + Duration::from_secs(10);
        let next = || recv.recv_timeout(end - Instant::now()).expect("no event");
        while w.launcher_actions().is_empty() {
            w.event(next());
        }
        let plugins = w.launcher_actions();
        let level = |subject: &Subject, types: &[&str], plugins: &[PluginAction]| {
            let file_type = FileType {
                types: types.iter().map(|t| t.to_string()).collect(),
                assoc: Default::default(),
            };
            let history = |_: &str| 0.0;
            let cx = Context {
                apps: &[],
                file_type: Some(&file_type),
                history: &history,
                trash: false,
                pinned: false,
                terminal: false,
                clipboard: false,
                close: false,
                plugins,
            };
            actions::actions(subject, &cx)
        };
        // The plugin's level of a choice, as Tab enters it: asked for.
        let enter = |w: &mut Widgets, l: &Level, id: &str| {
            let choice = l.choices.iter().find(|c| c.id.ends_with(id)).unwrap();
            let Does::Choose(level) = &choice.does else {
                panic!("{id} has choices");
            };
            let mut level = level.clone();
            level.asking = w.ask_choices(level.ask.as_ref().unwrap());
            assert_eq!(level.placeholder, actions::LOADING);
            level
        };
        let clipboard = |w: &mut Widgets| loop {
            if let Some(text) = w.event(next()).clipboard {
                break text;
            }
        };

        let cat = Subject::File(actions::File {
            path: "/p/cat.png".into(),
            dir: false,
        });
        let l = level(&cat, &["image/png"], &plugins);
        let mut shrink = enter(&mut w, &l, ":shrink");
        let (id, answer) = loop {
            if let Some(choices) = w.event(next()).choices {
                break choices;
            }
        };
        assert!(shrink.waits_for(id));
        actions::fill(&mut shrink, answer);
        let names: Vec<&str> = shrink.choices.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["50%", "25%"]);
        let Does::Plugin(run) = shrink.choices[1].does.clone() else {
            panic!("runs");
        };
        w.run_action(run);
        assert_eq!(
            clipboard(&mut w),
            "magick /p/cat.png -resize 25% /p/cat.png.small.png"
        );

        // Follow logs runs at once, on a running app.
        let foot = |windows: Vec<actions::Window>| {
            Subject::App(actions::App {
                id: "foot".into(),
                name: "Foot".into(),
                desktop: Vec::new(),
                commands: Vec::new(),
                windows,
                launchable: true,
            })
        };
        let stopped = level(&foot(Vec::new()), &[], &plugins);
        assert!(stopped.choices.iter().all(|c| !c.id.ends_with(":logs")));
        let window = actions::Window {
            id: "w1".into(),
            title: "~".into(),
        };
        let l = level(&foot(vec![window]), &[], &plugins);
        let Some(Does::Plugin(run)) = l.choices.last().map(|c| c.does.clone()) else {
            panic!("Follow logs runs");
        };
        w.run_action(run);
        assert_eq!(clipboard(&mut w), "foot journalctl --user -f -t foot");

        // Too slow: the answer is dropped, and the level gives up.
        let stuck = Subject::File(actions::File {
            path: "/p/stuck".into(),
            dir: false,
        });
        let l = level(&stuck, &["text/plain"], &plugins);
        let mut slow = enter(&mut w, &l, ":stuck");
        let asked = Instant::now();
        while asked.elapsed() < Duration::from_millis(2500) {
            let Ok(e) = recv.recv_timeout(Duration::from_millis(100)) else {
                continue;
            };
            assert_eq!(w.event(e).choices, None, "a late answer is dropped");
        }
        assert!(slow.asking.is_some());
        actions::fill(&mut slow, Err("no answer in time".into()));
        assert!(slow.choices.is_empty() && slow.asking.is_none());
        assert_eq!(slow.placeholder, actions::NO_CHOICES);
    }

    /// The `convert` plugin: offered on images, not their own format,
    /// and writing the copy next to the original under a free name (with
    /// `cp` standing in for ImageMagick).
    #[test]
    fn the_converter() {
        use crate::actions::{self, Context, Does, FileType, Subject};
        let (send, recv) = std::sync::mpsc::channel();
        let send = std::sync::Mutex::new(send);
        let mut w = Widgets::default();
        w.start(move |e| {
            let _ = send.lock().unwrap().send(e);
        })
        .unwrap();
        let c = parse(
            "[plugin.convert]\ncommand = ['cp']\nnotify = false\nformats = ['png', '.JPEG', 'webp']",
        );
        w.set_dirs(&shared());
        w.configure(specs(&c, &shared(), &[]));
        let end = Instant::now() + Duration::from_secs(10);
        let next = || recv.recv_timeout(end - Instant::now()).expect("no event");
        while w.launcher_actions().is_empty() {
            w.event(next());
        }
        let plugins = w.launcher_actions();
        let dir = std::env::temp_dir().join(format!("wl-dock-convert-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let photo = dir.join("my photo.png");
        std::fs::write(&photo, b"not really a png").unwrap();
        let level = |path: &Path, types: &[&str]| {
            let file_type = FileType {
                types: types.iter().map(|t| t.to_string()).collect(),
                assoc: Default::default(),
            };
            let history = |_: &str| 0.0;
            let cx = Context {
                apps: &[],
                file_type: Some(&file_type),
                history: &history,
                trash: false,
                pinned: false,
                terminal: false,
                clipboard: false,
                close: false,
                plugins: &plugins,
            };
            let subject = Subject::File(actions::File {
                path: path.to_path_buf(),
                dir: false,
            });
            actions::actions(&subject, &cx)
        };
        // Not on other files.
        let text = level(&dir.join("a.txt"), &["text/plain"]);
        assert!(
            text.choices
                .iter()
                .all(|c| c.id != "plugin:convert:convert")
        );
        let l = level(&photo, &["image/png"]);
        let convert = l.choices.iter().find(|c| c.id == "plugin:convert:convert");
        let Some(Does::Choose(waiting)) = convert.map(|c| c.does.clone()) else {
            panic!("Convert image… has choices");
        };
        let mut formats = waiting.clone();
        formats.asking = w.ask_choices(formats.ask.as_ref().unwrap());
        let (_, answer) = loop {
            if let Some(choices) = w.event(next()).choices {
                break choices;
            }
        };
        actions::fill(&mut formats, answer);
        let names: Vec<&str> = formats.choices.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["JPG", "WEBP"]);
        let Does::Plugin(webp) = formats.choices[1].does.clone() else {
            panic!("runs");
        };
        let made = |name: &str| {
            let path = dir.join(name);
            while !path.exists() {
                assert!(Instant::now() < end, "no {name}");
                std::thread::sleep(Duration::from_millis(20));
            }
            std::fs::read(path).unwrap()
        };
        w.run_action(webp.clone());
        assert_eq!(made("my photo.webp"), b"not really a png");
        // Taken: the next free name.
        w.run_action(webp);
        made("my photo-2.webp");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The SSH and calculator examples as the launcher's sources: their
    /// triggers, the hosts asked for once and kept until invalidated,
    /// Enter running the item; a search typed fast showing only the
    /// latest query's results, however late the older ones come; and a
    /// file item, which Tab gives its file's actions (Open with…).
    #[test]
    fn launcher_sources_from_their_triggers() {
        use crate::actions::{self, Context, FileType, Subject};
        use crate::launcher::{Key, Query, Scope, Triggers};
        let (send, recv) = std::sync::mpsc::channel();
        let send = std::sync::Mutex::new(send);
        let mut w = Widgets::default();
        w.start(move |e| {
            let _ = send.lock().unwrap().send(e);
        })
        .unwrap();
        let dir = std::env::temp_dir().join(format!("wl-dock-sources-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let ssh = dir.join("ssh_config");
        std::fs::write(&ssh, "Host alpha\n  User me\nHost beta *.example.com\n").unwrap();
        let notes = dir.join("notes.pdf");
        std::fs::write(&notes, "%PDF").unwrap();
        let c = parse(&format!(
            "[plugin.launcher-sources]\ndry = true\nssh_config = '{}'\nnotes = '{}'",
            ssh.display(),
            notes.display()
        ));
        w.configure(specs(&c, &test_plugins(), &[]));
        let end = Instant::now() + Duration::from_secs(10);
        let next = || recv.recv_timeout(end - Instant::now()).expect("no event");
        while w.launcher_sources().is_empty() {
            w.event(next());
        }
        let sources = w.launcher_sources();
        let ids: Vec<&str> = sources.iter().map(|s| s.decl.id.as_str()).collect();
        assert_eq!(ids, ["ssh", "calc", "notes"]);
        // Their triggers enter their scopes.
        let mut triggers = Triggers::new(Some('\''), Some('@'));
        for s in &sources {
            assert!(triggers.add(s.decl.trigger, Scope::Source(s.key)));
        }
        let scope = |text: &str| {
            let mut q = Query::default();
            q.edit_with(&Key::Text(text.into()), &triggers);
            (q.scope(), q.text().to_string())
        };
        let (ssh_key, calc_key, notes_key) = (sources[0].key, sources[1].key, sources[2].key);
        assert_eq!(scope(">al"), (Scope::Source(ssh_key), "al".into()));
        assert_eq!(scope("=2*21"), (Scope::Source(calc_key), "2*21".into()));

        // The hosts, once.
        let results = |w: &mut Widgets, key| loop {
            if w.event(next()).results == Some(key) {
                break;
            }
        };
        w.ask_items(ssh_key);
        assert!(w.items_loading(ssh_key));
        results(&mut w, ssh_key);
        let hosts: Vec<&str> = (w.source_items(ssh_key).unwrap().iter())
            .map(|i| i.title.as_str())
            .collect();
        assert_eq!(hosts, ["alpha", "beta"]);
        let beta = w.source_item(ssh_key, "beta").unwrap();
        w.open_item(ItemRun {
            instance: sources[0].instance.clone(),
            source: "ssh".into(),
            item: beta,
        });
        let clipboard = |w: &mut Widgets| loop {
            if let Some(text) = w.event(next()).clipboard {
                break text;
            }
        };
        assert_eq!(clipboard(&mut w), "foot ssh beta");

        // Typed fast: `slow 1`, then `1+1` before the first answers. The
        // late answer for the older query is dropped.
        let g1 = w.begin_search(calc_key, "slow 1");
        w.send_search(g1);
        let g2 = w.begin_search(calc_key, "1+1");
        // Superseded before it was sent: not sent at all.
        let g3 = w.begin_search(calc_key, "1+1");
        w.send_search(g2);
        w.send_search(g3);
        results(&mut w, calc_key);
        let shown = |w: &Widgets| {
            (w.search_results(calc_key).unwrap().iter())
                .map(|i| i.title.clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(shown(&w), ["2"]);
        let asked = Instant::now();
        while asked.elapsed() < Duration::from_millis(600) {
            let Ok(e) = recv.recv_timeout(Duration::from_millis(50)) else {
                continue;
            };
            assert_eq!(w.event(e).results, None, "an older query's results");
        }
        assert_eq!(shown(&w), ["2"]);
        let result = w.source_item(calc_key, "result").unwrap();
        assert_eq!(result.subtitle.as_deref(), Some("1+1"));
        w.end_search();
        assert_eq!(w.search_results(calc_key), None);

        // A file item: a file match, whose Tab offers Open with….
        w.ask_items(notes_key);
        results(&mut w, notes_key);
        let item = &w.source_items(notes_key).unwrap()[0];
        let m = crate::app::item_match(item, Vec::new(), Vec::new(), None, &[], None);
        let file = m.file.expect("a file match");
        assert_eq!((file.path.as_path(), file.dir), (notes.as_path(), false));
        let mut evince = wl_shell_render::icons::IndexedApp {
            id: "evince".into(),
            name: "Evince".into(),
            generic_name: None,
            keywords: Vec::new(),
            categories: Vec::new(),
            wm_class: None,
            program: None,
            mime_types: vec!["application/pdf".into()],
            entry: AppEntry::default(),
        };
        evince.entry.desktop_id = "evince.desktop".into();
        let apps = [evince];
        let file_type = FileType {
            types: vec!["application/pdf".into()],
            assoc: Default::default(),
        };
        let history = |_: &str| 0.0;
        let cx = Context {
            apps: &apps,
            file_type: Some(&file_type),
            history: &history,
            trash: false,
            pinned: false,
            terminal: false,
            clipboard: false,
            close: false,
            plugins: &[],
        };
        let subject = Subject::File(actions::File {
            path: file.path,
            dir: file.dir,
        });
        let level = actions::actions(&subject, &cx);
        let ids: Vec<&str> = level.choices.iter().map(|c| c.id.as_str()).collect();
        assert!(ids.contains(&"open-with"), "{ids:?}");

        // Invalidated (here: reloaded), the hosts are asked for again.
        std::fs::write(&ssh, "Host alpha\nHost beta\nHost gamma\n").unwrap();
        w.reload(&test_plugins().search[0].join("launcher-sources.lua"));
        loop {
            if w.event(next()).sources.is_some() {
                break;
            }
        }
        assert!(w.source_items(ssh_key).is_none());
        w.ask_items(ssh_key);
        results(&mut w, ssh_key);
        assert_eq!(w.source_items(ssh_key).unwrap().len(), 3);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The calculator: arithmetic, functions, percentages, bases,
    /// units, variables and its history, through the runtime.
    #[test]
    fn the_calculator() {
        let (send, recv) = std::sync::mpsc::channel();
        let send = std::sync::Mutex::new(send);
        let mut w = Widgets::default();
        w.start(move |e| {
            let _ = send.lock().unwrap().send(e);
        })
        .unwrap();
        w.set_dirs(&shared());
        w.configure(specs(&parse("[plugin.calc]"), &shared(), &[]));
        let end = Instant::now() + Duration::from_secs(10);
        while w.launcher_sources().is_empty() {
            w.event(recv.recv_timeout(end - Instant::now()).expect("not loaded"));
        }
        let source = w.launcher_sources().remove(0);
        assert_eq!((source.decl.trigger, source.decl.search), ('=', true));
        let key = source.key;
        // The rows for `query` (title, copied value, subtitle); None if
        // the plugin emits nothing (a half-typed query). What it emits
        // comes before its answer, so the answer ends the wait.
        let ask = |w: &mut Widgets, query: &str| {
            let g = w.begin_search(key, query);
            w.send_search(g);
            let mut rows = None;
            loop {
                let e = recv
                    .recv_timeout(Duration::from_secs(5))
                    .expect("no answer");
                let answer = match &e {
                    Event::Answer(a) => Some(a.result.clone()),
                    _ => None,
                };
                if w.event(e).results == Some(key) {
                    rows = Some(
                        (w.search_results(key).unwrap().iter())
                            .map(|i| {
                                let value = i.data["value"].as_str().unwrap_or("").to_string();
                                (
                                    i.title.clone(),
                                    value,
                                    i.subtitle.clone().unwrap_or_default(),
                                )
                            })
                            .collect::<Vec<_>>(),
                    );
                }
                if let Some(result) = answer {
                    assert!(result.is_ok(), "{query}: {result:?}");
                    return rows;
                }
            }
        };
        let front = |w: &mut Widgets, query: &str| {
            let rows = ask(w, query).unwrap_or_else(|| panic!("{query}: nothing"));
            let first = rows.first().unwrap_or_else(|| panic!("{query}: no rows"));
            (first.0.clone(), first.1.clone())
        };
        let cases = [
            ("1 + 2 * 3", "7", "7"),
            ("0.1 + 0.2", "0.3", "0.3"),
            ("2^10", "1024", "1024"),
            ("2**3^2", "512", "512"),
            ("-2^2", "−4", "-4"),
            ("7 // 2", "3", "3"),
            ("7 mod 3", "1", "1"),
            ("7 % 3", "1", "1"),
            ("5!", "120", "120"),
            ("2(3 + 4)", "14", "14"),
            ("2pi", "6.28318530718", "6.28318530718"),
            ("sqrt 2", "1.41421356237", "1.41421356237"),
            ("√16 + 1", "5", "5"),
            ("sin(30°)", "0.5", "0.5"),
            ("sin 30 deg", "0.5", "0.5"),
            ("sin(pi)", "0", "0"),
            ("log(8, 2)", "3", "3"),
            ("ln e", "1", "1"),
            ("max(1, 5, 3)", "5", "5"),
            ("round(pi, 3)", "3.142", "3.142"),
            ("ncr(5, 2)", "10", "10"),
            ("15% of 80", "12", "12"),
            ("80 + 15%", "92", "92"),
            ("80 - 25%", "60", "60"),
            ("1_000_000 * 3", "3,000,000", "3000000"),
            ("1.5e3", "1500", "1500"),
            ("1e20", "1 × 10²⁰", "1e20"),
            ("1/0", "∞", "inf"),
            ("0xff", "255", "255"),
            ("0xf0 & 0x3c", "48", "48"),
            ("1 << 10", "1024", "1024"),
            ("5 xor 3", "6", "6"),
            ("255 in hex", "0xFF", "0xFF"),
            ("0xff in bin", "0b1111 1111", "0b11111111"),
            ("8 to oct", "0o10", "0o10"),
            ("0.75 in frac", "3/4", "3/4"),
            ("1999 in roman", "MCMXCIX", "MCMXCIX"),
            ("12345 in sci", "1.2345 × 10⁴", "1.2345e4"),
            ("10 km in mi", "6.21371192237 mi", "6.21371192237"),
            ("100°F in C", "37.7777777778 °C", "37.7777777778"),
            ("0 c to f", "32 °F", "32"),
            ("1 GiB in MB", "1073.741824 MB", "1073.741824"),
            ("90 min in h", "1.5 h", "1.5"),
            ("65 mph in km/h", "104.60736 km/h", "104.60736"),
            ("5 in in cm", "12.7 cm", "12.7"),
            ("10 cm to in", "3.93700787402 in", "3.93700787402"),
            ("2 m² in ft²", "21.5278208334 ft²", "21.5278208334"),
            ("3 cups in ml", "709.7647095 ml", "709.7647095"),
            ("8 Mb in kB", "1000 kB", "1000"),
            ("1e5 as sci", "1 × 10⁵", "1e5"),
            ("~0", "−1", "-1"),
            ("12 | 3", "15", "15"),
            ("0b1010 + 0o17", "25", "25"),
            ("atan(1, 1) * 4", "3.14159265359", "3.14159265359"),
            ("hypot(3, 4)", "5", "5"),
            ("gcd(12, 18)", "6", "6"),
        ];
        for (query, title, value) in cases {
            assert_eq!(
                front(&mut w, query),
                (title.to_string(), value.to_string()),
                "{query}"
            );
        }
        // Extras: a fraction, bases, and the usual conversions.
        let rows = ask(&mut w, "1/3").unwrap();
        assert_eq!(rows[1].0, "1/3");
        let rows = ask(&mut w, "0x1f + 1").unwrap();
        assert_eq!(
            (rows[1].0.as_str(), rows[2].0.as_str()),
            ("0x20", "0b10 0000")
        );
        let rows = ask(&mut w, "10 km").unwrap();
        assert_eq!(rows[0].0, "6.21371192237 mi");
        assert!(
            rows.len() > 1 && rows.iter().all(|r| r.2 == "10 km"),
            "{rows:?}"
        );
        let rows = ask(&mut w, "x² + 1").unwrap();
        assert!(rows.is_empty(), "x is unknown: {rows:?}");
        // Half-typed: the last results stay; mistakes clear them.
        assert_eq!(ask(&mut w, "2 * (3 +"), None);
        assert_eq!(ask(&mut w, "10 km in"), None);
        assert_eq!(ask(&mut w, "10 km in kg"), Some(Vec::new()));
        assert_eq!(ask(&mut w, "nope(2)"), Some(Vec::new()));

        // Enter copies, keeps a variable, sets `ans`, and remembers.
        let run = |w: &mut Widgets, query: &str| {
            ask(w, query).unwrap();
            let item = w.source_item(key, "result").unwrap();
            w.open_item(ItemRun {
                instance: source.instance.clone(),
                source: "calc".into(),
                item,
            });
            // Its copy, then its answer.
            let mut copied = None;
            loop {
                let e = recv
                    .recv_timeout(Duration::from_secs(5))
                    .expect("no answer");
                let answered = matches!(e, Event::Answer(_));
                if let Some(text) = w.event(e).clipboard {
                    copied = Some(text);
                }
                if answered {
                    break copied.expect("nothing copied");
                }
            }
        };
        assert_eq!(run(&mut w, "x = 6 * 7"), "42");
        assert_eq!(front(&mut w, "x / 2"), ("21".into(), "21".into()));
        assert_eq!(front(&mut w, "2x"), ("84".into(), "84".into()));
        assert_eq!(front(&mut w, "ans + 1"), ("43".into(), "43".into()));
        assert_eq!(run(&mut w, "10 km in mi"), "6.21371192237");
        let history = ask(&mut w, "").unwrap();
        let titles: Vec<&str> = history.iter().map(|r| r.0.as_str()).collect();
        assert_eq!(titles, ["6.21371192237 mi", "x = 42"]);
        assert_eq!(history[0].2, "10 km in mi");

        // In degrees, and with fewer digits: options.
        w.configure(specs(
            &parse("[plugin.calc]\nangle = 'deg'\nprecision = 4\ngrouping = false"),
            &shared(),
            &[],
        ));
        loop {
            let e = recv
                .recv_timeout(Duration::from_secs(5))
                .expect("not reloaded");
            if matches!(e, Event::Loaded { .. }) {
                w.event(e);
                break;
            }
            w.event(e);
        }
        assert_eq!(front(&mut w, "sin 30"), ("0.5".into(), "0.5".into()));
        assert_eq!(front(&mut w, "sin(30°)"), ("0.5".into(), "0.5".into()));
        assert_eq!(front(&mut w, "asin 1"), ("90".into(), "90".into()));
        assert_eq!(front(&mut w, "pi"), ("3.142".into(), "3.142".into()));
        assert_eq!(front(&mut w, "123456"), ("123456".into(), "123456".into()));
        // A new state: no history.
        assert_eq!(ask(&mut w, "").unwrap()[0].0, "Calculator");
    }

    /// The clock standalone: its face, its label and its popup,
    /// by its item's key; on an app, neither face nor popup.
    #[test]
    fn the_clock_stands_alone() {
        let (send, recv) = std::sync::mpsc::channel();
        let send = std::sync::Mutex::new(send);
        let mut w = Widgets::default();
        w.start(move |e| {
            let _ = send.lock().unwrap().send(e);
        })
        .unwrap();
        w.set_tile(Some(TileBase {
            size: 48.0,
            axis: Axis::Horizontal,
            scale: 1,
        }));
        let c = parse("[widget.clock]\n[app.foot]\nwidget = 'clock'");
        w.set_dirs(&shared());
        w.configure(specs(&c, &shared(), &["clock".to_string()]));
        let key = dock::widget_key("clock");
        let end = Instant::now() + Duration::from_secs(5);
        while !(w.icons().contains_key(&key) && w.labels().contains_key(&key)) {
            w.event(recv.recv_timeout(end - Instant::now()).expect("no icon"));
        }
        assert!(w.supports_popup(&key) && !w.takes_clicks(&key));
        // Its popup comes with a tree; the app's with none.
        for (item, some) in [(key.as_str(), true), ("foot", false)] {
            w.select_popup(Some(item), None);
            let tree = loop {
                let e = recv.recv_timeout(end - Instant::now()).expect("no popup");
                if let Some((k, tree)) = w.event(e).popup {
                    assert_eq!(k, item);
                    break tree;
                }
            };
            assert_eq!(tree.is_some(), some, "{item:?}");
        }
        assert!(!w.icons().contains_key("foot"));
    }

    #[test]
    fn labels_follow_answers_and_failures() {
        use wl_shell_lua::{Answer, Capabilities, Request, WidgetCaps};
        let mut w = Widgets::default();
        let caps = Capabilities {
            widget: Some(WidgetCaps {
                label: true,
                ..Default::default()
            }),
            ..Default::default()
        };
        // Without a runtime nothing is asked; answers to nothing are dropped.
        assert!(
            !w.event(Event::Loaded {
                instance: "app:a".into(),
                caps
            })
            .any()
        );
        let (req, ticket) = Request::new(RequestKind::Label, LABEL_TIMEOUT);
        w.pending.insert("app:a", ticket);
        let answer = |id| Answer {
            instance: "app:a".into(),
            id,
            result: Ok(Reply::Label(Some("12:00".into()))),
        };
        assert!(w.event(Event::Answer(answer(req.id))).labels);
        assert_eq!(w.labels().get("a").map(String::as_str), Some("12:00"));
        // Answered already: dropped.
        assert!(!w.event(Event::Answer(answer(req.id))).any());
        let failed = Event::Failed {
            instance: "app:a".into(),
            error: "x".into(),
        };
        assert!(w.event(failed).labels);
        assert!(w.labels().is_empty());
    }

    #[test]
    fn popups_open_on_hover_except_clicked_standalone_ones() {
        use wl_shell_lua::{Capabilities, WidgetCaps};
        let mut w = Widgets::default();
        let load = |w: &mut Widgets, instance: &str, popup, on_click, popup_on| {
            let widget = WidgetCaps {
                popup,
                on_click,
                popup_on,
                ..Default::default()
            };
            w.event(Event::Loaded {
                instance: instance.into(),
                caps: Capabilities {
                    widget: Some(widget),
                    ..Default::default()
                },
            });
        };
        load(&mut w, "app:a", true, false, PopupOn::Click);
        load(&mut w, "widget:cal", true, true, PopupOn::Click);
        load(&mut w, "widget:clock", true, true, PopupOn::Hover);
        load(&mut w, "widget:btn", false, true, PopupOn::Click);
        let cal = dock::widget_key("cal");
        let clock = dock::widget_key("clock");
        let btn = dock::widget_key("btn");
        // A click on an app is the app's: its popup opens on hover.
        assert_eq!(w.popup_on("a"), Some(PopupOn::Hover));
        // Opening on click takes left clicks from `on_click`, not middle.
        assert_eq!(w.popup_on(&cal), Some(PopupOn::Click));
        assert!(!w.takes_clicks(&cal) && w.takes_middle_clicks(&cal));
        assert_eq!(w.popup_on(&clock), Some(PopupOn::Hover));
        assert!(w.takes_clicks(&clock));
        // No popup: nothing opens, and `on_click` hears every click.
        assert_eq!(w.popup_on(&btn), None);
        assert!(w.takes_clicks(&btn));
        assert_eq!(w.popup_on("unknown"), None);
    }

    #[test]
    fn icons_and_spans_follow_answers_and_failures() {
        use wl_shell_lua::{Answer, Capabilities, Request, WidgetCaps};
        let mut w = Widgets::default();
        let caps = Capabilities {
            widget: Some(WidgetCaps {
                icon: true,
                span: Spans {
                    horizontal: Span::ExtraWide,
                    vertical: Span::Normal,
                },
                ..Default::default()
            }),
            ..Default::default()
        };
        let fx = w.event(Event::Loaded {
            instance: "app:a".into(),
            caps,
        });
        assert!(fx.spans);
        assert_eq!(w.span("a", Axis::Horizontal), Span::ExtraWide);
        assert_eq!(w.span("a", Axis::Vertical), Span::Normal);
        assert_eq!(w.span("b", Axis::Horizontal), Span::Normal);
        let tile = Tile {
            w: 192.0,
            h: 96.0,
            span: Span::ExtraWide,
            axis: Axis::Horizontal,
            scale: 1,
            output: None,
        };
        let tree = Arc::new(Node::text("x"));
        let answer = |w: &mut Widgets, tree: Option<Arc<Node>>| {
            let (req, ticket) = Request::new(RequestKind::Icon(tile.clone()), ICON_TIMEOUT);
            w.pending.insert("app:a", ticket);
            w.event(Event::Answer(Answer {
                instance: "app:a".into(),
                id: req.id,
                result: Ok(Reply::Icon(tree)),
            }))
        };
        assert!(answer(&mut w, Some(tree.clone())).icons);
        let v1 = w.icons()["a"].version;
        // The same tree again: nothing new.
        assert!(!answer(&mut w, Some(tree)).icons);
        assert!(answer(&mut w, Some(Arc::new(Node::text("y")))).icons);
        assert!(w.icons()["a"].version > v1);
        // nil: the app's own icon.
        assert!(answer(&mut w, None).icons);
        assert!(w.icons().is_empty());
        answer(&mut w, Some(Arc::new(Node::text("z"))));
        let span = Event::Span {
            instance: "app:a".into(),
            span: Spans::both(Span::Wide),
        };
        assert!(w.event(span).spans);
        assert_eq!(w.span("a", Axis::Vertical), Span::Wide);
        let fx = w.event(Event::Failed {
            instance: "app:a".into(),
            error: "x".into(),
        });
        assert!(fx.icons && fx.spans);
        assert!(w.icons().is_empty());
        assert_eq!(w.span("a", Axis::Horizontal), Span::Normal);
    }

    /// A plugin with `per_output = true` is asked for an icon per dock,
    /// with each one's output, and each dock shows its own.
    #[test]
    fn per_output_icons() {
        let dir = std::env::temp_dir().join(format!("wl-dock-per-output-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("ws.lua"),
            "return { per_output = true,
                      icon = function(tile) return shell.ui.text{ tile.output .. ' ' .. tile.w } end }",
        )
        .unwrap();
        std::fs::write(
            dir.join("one.lua"),
            "return { icon = function(tile) return shell.ui.text{ tostring(tile.output) } end }",
        )
        .unwrap();
        let c = parse(
            "[widget.ws]\nplugin = 'ws'\n[plugin.ws]\n[widget.one]\nplugin = 'one'\n[plugin.one]\n",
        );
        let (send, recv) = std::sync::mpsc::channel();
        let send = std::sync::Mutex::new(send);
        let mut w = Widgets::default();
        w.start(move |e| {
            let _ = send.lock().unwrap().send(e);
        })
        .unwrap();
        let base = |size| TileBase {
            size,
            axis: Axis::Horizontal,
            scale: 1,
        };
        w.set_tile(Some(base(48.0)));
        w.set_docks(vec![
            DockTile {
                dock: "a".into(),
                output: "DP-1".into(),
                base: base(48.0),
            },
            DockTile {
                dock: "b".into(),
                output: "HDMI-A-1".into(),
                base: base(64.0),
            },
        ]);
        w.configure(specs(
            &c,
            &on_path(&dir),
            &["ws".to_string(), "one".to_string()],
        ));
        let (ws, one) = (dock::widget_key("ws"), dock::widget_key("one"));
        let text = |w: &Widgets, dock: &str, key: &str| {
            (w.icons_on(dock).get(key)).and_then(|i| match &i.tree.kind {
                wl_shell_lua::ui::Kind::Text { text, .. } => Some(text.clone()),
                _ => None,
            })
        };
        let end = Instant::now() + Duration::from_secs(10);
        let until = |w: &mut Widgets, done: &dyn Fn(&Widgets) -> bool| {
            while !done(w) {
                let e = recv.recv_timeout(end - Instant::now()).expect("in time");
                if let Event::Failed { instance, error } = &e {
                    panic!("{instance}: {error}");
                }
                w.event(e);
            }
        };
        until(&mut w, &|w| {
            text(w, "a", &ws).is_some()
                && text(w, "b", &ws).is_some()
                && text(w, "a", &one).is_some()
        });
        assert_eq!(text(&w, "a", &ws).as_deref(), Some("DP-1 48.0"));
        assert_eq!(text(&w, "b", &ws).as_deref(), Some("HDMI-A-1 64.0"));
        // Not per output: one tree for every dock, with no output.
        assert_eq!(text(&w, "a", &one).as_deref(), Some("nil"));
        assert_eq!(text(&w, "b", &one), text(&w, "a", &one));
        assert!(!w.icons().contains_key(&ws));
        // A dock goes: its icons go with it.
        w.set_docks(vec![DockTile {
            dock: "b".into(),
            output: "HDMI-A-1".into(),
            base: base(64.0),
        }]);
        assert!(text(&w, "a", &ws).is_none());
        until(&mut w, &|w| w.icon_tickets.is_empty());
        assert_eq!(text(&w, "b", &ws).as_deref(), Some("HDMI-A-1 64.0"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The clock's face, through the runtime, painted as the
    /// worker would.
    #[test]
    fn the_clock_draws_its_face() {
        let (send, recv) = std::sync::mpsc::channel();
        let send = std::sync::Mutex::new(send);
        let mut w = Widgets::default();
        w.start(move |e| {
            let _ = send.lock().unwrap().send(e);
        })
        .unwrap();
        w.set_tile(Some(TileBase {
            size: 96.0,
            axis: Axis::Horizontal,
            scale: 2,
        }));
        let c = parse("[app.foot]\nwidget = { plugin = 'clock', face = true }");
        w.set_dirs(&shared());
        w.configure(specs(&c, &shared(), &[]));
        let end = Instant::now() + Duration::from_secs(5);
        while !w.icons().contains_key("foot") {
            let e = recv.recv_timeout(end - Instant::now()).expect("no icon");
            w.event(e);
        }
        let tree = w.icons()["foot"].tree.clone();
        let req = wl_shell_render::ui::Request {
            app: Some("foot".into()),
            ..wl_shell_render::ui::Request::new(
                tree,
                wl_shell_render::ui::Bounds::Exact(96.0, 96.0),
                2,
                Arc::new(c.ui_theme()),
            )
        };
        let mut text = wl_shell_render::text::Text::new();
        let r = wl_shell_render::ui::render(&req, &mut text, &mut wl_shell_render::ui::NoResources);
        assert_eq!((r.image.width, r.image.height), (192, 192));
        // Opaque in the middle, clear in the corners.
        let alpha = |x: u32, y: u32| r.image.data[((y * 192 + x) * 4 + 3) as usize];
        assert!(alpha(96, 96) > 200 && alpha(1, 1) == 0);
    }
}
