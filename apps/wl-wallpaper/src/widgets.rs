//! Desktop widgets: Lua plugins (wl-shell-lua) drawn on the wallpaper.
//!
//! Each `[desktop.<name>]` placement runs a state of its own
//! (`desktop:<name>`). Plugins are looked up and their options merged as
//! in every host (wl-shell-plugins): the module `[plugin.<name>]
//! plugin` (default: `<name>`), `<module>.lua` or `<module>/init.lua`
//! along the search path (`$WL_SHELL_PLUGIN_PATH`, `plugins/` next to
//! the config file, the folder every host shares, the data folders
//! packages install to); nothing is built in. `require` looks along the
//! same path (`set_dirs`). A placement's options are its plugin table's, with
//! its own over them. The runtime only exists while there are placements
//! (the app starts and stops it): without widgets, no threads and no Lua.
//!
//! `Widgets` is the wallpaper's side of the runtime, without Wayland:
//! the app says what each placement is to be drawn for (`want`: a
//! `Frame` per output it shows on), and it asks the plugin's
//! `desktop(frame)` when that changes, when the plugin loads and when it
//! calls `redraw()`. A plugin drawn per output (`per_output = true`) is
//! asked once per output, with `frame.output`; another once, with the
//! first output's frame and the largest scale, and its tree is laid out
//! again for each output. Requests have deadlines: a late answer, or one
//! a newer request superseded, is dropped. A hook that fails keeps the
//! last tree; a plugin that fails shows nothing until it loads again,
//! and one that never answered shows nothing. A plugin without a
//! `desktop` hook (one meant for the dock, in the shared folder) is
//! skipped quietly: it shows nothing.
//!
//! The app tells a plugin what the pointer did (`interact`: a node's
//! event, to the handlers of the tree it happened on; `click` and
//! `scroll`: outside them, to `on_click(button, output, item)` and
//! `on_scroll(dir, output, item)`), and whether its widgets are seen
//! (`set_seen`, from their frame callbacks: seen.rs): a tree drawn per
//! output hears `on_visible(on, output)` for its output, another
//! `on_visible(on, nil)`, seen while it is seen on any output. A plugin
//! that (re)loads takes its widgets to be seen, and hears it if not.
//! Nothing waits for those answers.
//!
//! A hook may return items (`ui.items{ ... }`) instead of a tree: the
//! placement is then an area they are shown in, each on its own
//! (`items`). A list drawn per output is that output's; another's items
//! go to their `output` if the placement shows there, else to the first
//! output it shows on (placed by the host there, if they named another
//! output). Each answer is a new generation of the list, so the app
//! knows when to let go of where the user dropped an item: the plugin
//! hears where with `on_move(key, x, y, output)` (`moved`), and the next
//! list says where it is from then on. Items also say how the app moves
//! them from one list to the next (`Placed`: `animate`, `from`, `delay`,
//! `parent`, `grow`) and whether they are drop targets (`target`), and
//! each list where those that went from it go
//! (`Listed::leaving`); an item on a parent goes to its parent's output.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use wl_shell_log::warn;
use wl_shell_lua::channel::{Activation, PopupEvent};
use wl_shell_lua::ui::Node;
use wl_shell_lua::{
    DesktopItem, Event, Frame, InstanceSpec, Leaving, Reply, RequestId, RequestKind, Role, Runtime,
    Settings, Ticket, Toward,
};
use wl_shell_plugins::{Dirs, Plugins};

use crate::config::Config;

/// How long a tree may take; a crossfade waits for widgets this long at
/// most.
pub const TREE_TIMEOUT: Duration = Duration::from_millis(1000);

/// Host functions only the dock has: tiles, banners, areas, and what the
/// wallpaper has no use for (the clipboard, raising windows, lighting
/// the dock, screenshots), so a shared plugin can tell (`if
/// shell.banner then`).
const WITHOUT: &[&str] = &[
    "span",
    "banner",
    "area",
    "clipboard",
    "raise",
    "attention",
    "screenshot",
];

/// The instance of the placement `name`.
pub fn instance(name: &str) -> String {
    format!("desktop:{name}")
}

/// Where the config's plugins come from, with plugin files in `dirs`.
fn plugins<'a>(config: &'a Config, dirs: &'a Dirs) -> Plugins<'a> {
    Plugins {
        tables: &config.plugin,
        dirs,
    }
}

/// The instances the config asks for; plugin files in `dirs`.
pub fn specs(config: &Config, dirs: &Dirs) -> Vec<InstanceSpec> {
    if !config.widgets.enabled {
        return Vec::new();
    }
    let plugins = plugins(config, dirs);
    let mut specs = Vec::new();
    for (name, p) in &config.desktop.0 {
        let Some(source) = plugins.source(&p.plugin) else {
            warn!("[desktop.{name}]: no plugin {:?}", p.plugin);
            continue;
        };
        specs.push(InstanceSpec {
            id: instance(name),
            plugin: p.plugin.clone(),
            source,
            role: Role::Widget,
            app: None,
            options: plugins.options(&p.plugin, &p.options),
            budget: config.widgets.budget as u64,
            shared: false,
        });
    }
    specs
}

/// The plugin files to watch, whether or not they exist yet (one
/// appearing replaces one further along the path).
pub fn watched(config: &Config, dirs: &Dirs) -> Vec<PathBuf> {
    if !config.widgets.enabled {
        return Vec::new();
    }
    let names = config.desktop.0.iter().map(|(_, p)| p.plugin.as_str());
    plugins(config, dirs).watched(names)
}

/// A tree's place: a placement on one output (drawn per output), or on
/// every output (None).
type Slot = (String, Option<String>);

/// What a slot shows: a tree, or items (with the generation of the
/// list: one per answer, and where the items that went from it go).
#[derive(Clone, Debug, PartialEq)]
enum Drawn {
    Tree(Arc<Node>),
    Items(u64, Arc<[DesktopItem]>, Leaving),
}

/// An item for one output: from the list, and where it is (fractions)
/// if it has a place there (None: placed by the host, or on its
/// parent).
#[derive(Clone, Debug, PartialEq)]
pub struct Placed {
    pub key: String,
    pub at: Option<(f64, f64)>,
    pub movable: bool,
    pub tree: Arc<Node>,
    pub animate: bool,
    pub from: Option<Toward>,
    /// Seconds.
    pub delay: f64,
    /// The item it is on, and where on it.
    pub parent: Option<(String, (f64, f64))>,
    /// Its root box grows out of its `from` (and shrinks back into it).
    pub grow: bool,
    /// A drop target: held hovered while a moved item is over it.
    pub target: bool,
    /// Behind what is near in the wallpaper, if its placement is.
    pub behind: bool,
}

/// The items a placement shows on an output (`Widgets::items`).
#[derive(Clone, Debug, PartialEq)]
pub struct Listed {
    pub generation: u64,
    pub items: Vec<Placed>,
    /// Where the items of the last list that aren't in this one go.
    pub leaving: Leaving,
}

/// What a loaded plugin has besides `desktop`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Hooks {
    /// One tree per output.
    pub per_output: bool,
    /// `on_click(button, output)`: clicks outside its nodes' handlers.
    pub on_click: bool,
    /// `on_scroll(dir, output)`: the wheel outside them.
    pub on_scroll: bool,
}

/// The wallpaper's side of the plugin runtime.
#[derive(Default)]
pub struct Widgets {
    runtime: Option<Runtime>,
    /// The placements loaded with a `desktop` hook, and their hooks.
    loaded: HashMap<String, Hooks>,
    /// What each placement is to be drawn for: (output key, frame), in
    /// output order.
    wanted: HashMap<String, Vec<(String, Frame)>>,
    /// The frame each slot was last asked with.
    asked: HashMap<Slot, Frame>,
    /// The open request of each slot, and which slot each is for.
    tickets: HashMap<Slot, Ticket>,
    asks: HashMap<RequestId, Slot>,
    /// What shows.
    trees: HashMap<Slot, Drawn>,
    /// The generation of the last list of items.
    generation: u64,
    /// Placements whose plugin has no `desktop` hook.
    hookless: HashSet<String>,
    /// The widgets not seen, by (instance, output key).
    unseen: HashSet<(String, String)>,
    /// The slots whose plugin was told they aren't seen.
    told_unseen: HashSet<Slot>,
    /// Plugin files changed since they were last reloaded.
    pub touched: Vec<PathBuf>,
    /// The files watched now, and whether their folders were there
    /// (`wl_shell_plugins::watch_set`).
    pub watching: Vec<(PathBuf, bool)>,
}

impl Widgets {
    pub fn running(&self) -> bool {
        self.runtime.is_some()
    }

    /// Start the runtime; its events go to `sink`.
    pub fn start(&mut self, sink: impl Fn(Event) + Send + Sync + 'static) -> std::io::Result<()> {
        let settings = Settings {
            threads: 2,
            host: "wallpaper",
            without: WITHOUT,
            ..Settings::default()
        };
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

    /// Stop the runtime (its threads end) and forget everything.
    pub fn stop(&mut self) {
        *self = Widgets::default();
    }

    /// Run `specs`; the trees of the placements that go, go.
    pub fn configure(&mut self, specs: Vec<InstanceSpec>) {
        let Some(runtime) = &self.runtime else {
            return;
        };
        let ids: HashSet<String> = specs.iter().map(|s| s.id.clone()).collect();
        runtime.configure(specs);
        self.loaded.retain(|i, _| ids.contains(i));
        self.wanted.retain(|i, _| ids.contains(i));
        self.hookless.retain(|i| ids.contains(i));
        self.unseen.retain(|(i, _)| ids.contains(i));
        self.told_unseen.retain(|(i, _)| ids.contains(i));
        self.forget(|i| !ids.contains(i));
    }

    /// Drop the slots of the instances `gone` says yes to.
    fn forget(&mut self, gone: impl Fn(&str) -> bool) {
        self.asked.retain(|(i, _), _| !gone(i));
        self.trees.retain(|(i, _), _| !gone(i));
        self.tickets.retain(|(i, _), t| {
            if gone(i) {
                t.cancel();
            }
            !gone(i)
        });
        self.asks.retain(|_, (i, _)| !gone(i));
        self.told_unseen.retain(|(i, _)| !gone(i));
    }

    /// The file at `path` changed.
    pub fn reload(&self, path: &Path) {
        if let Some(runtime) = &self.runtime {
            runtime.reload(path);
        }
    }

    /// `instance` is to be drawn for `frames` (by output key, in output
    /// order; `frame.output` is set here): it is asked again where they
    /// changed. True if trees went (from outputs it no longer shows on).
    pub fn want(&mut self, instance: &str, frames: Vec<(String, Frame)>) -> bool {
        if self.wanted.get(instance) == Some(&frames) {
            return false;
        }
        // The outputs it no longer shows on aren't hidden.
        (self.unseen).retain(|(i, o)| i != instance || frames.iter().any(|(k, _)| k == o));
        self.wanted.insert(instance.to_string(), frames);
        let gone = self.ask(instance, false);
        self.tell_seen(instance);
        gone
    }

    /// The widget of `instance` on `output` (its key) is seen, or not.
    pub fn set_seen(&mut self, instance: &str, output: &str, seen: bool) {
        let key = (instance.to_string(), output.to_string());
        let changed = match seen {
            true => self.unseen.remove(&key),
            false => self.unseen.insert(key),
        };
        if changed {
            self.tell_seen(instance);
        }
    }

    /// Tell `instance`'s slots whether they are seen, where that changed
    /// since they were told: a slot is, while it is on any output that
    /// is seen.
    fn tell_seen(&mut self, instance: &str) {
        let Some(frames) = self.wanted.get(instance) else {
            return;
        };
        let mut news = Vec::new();
        for (slot, _) in self.slots(instance) {
            let mut on = (frames.iter())
                .filter(|(k, _)| slot.1.as_ref().is_none_or(|o| o == k))
                .map(|(k, _)| !self.unseen.contains(&(instance.to_string(), k.clone())));
            let seen = on.any(|s| s);
            let told = !self.told_unseen.contains(&slot);
            if seen != told {
                news.push((slot, seen));
            }
        }
        for (slot, seen) in news {
            match seen {
                true => self.told_unseen.remove(&slot),
                false => self.told_unseen.insert(slot.clone()),
            };
            let kind = RequestKind::DesktopVisible {
                on: seen,
                output: slot.1,
            };
            self.tell(instance, kind, None);
        }
    }

    /// The slots of `instance` and their frames, once it is loaded.
    fn slots(&self, instance: &str) -> Vec<(Slot, Frame)> {
        let (Some(&Hooks { per_output, .. }), Some(frames)) =
            (self.loaded.get(instance), self.wanted.get(instance))
        else {
            return Vec::new();
        };
        if per_output {
            return (frames.iter())
                .map(|(out, f)| {
                    let frame = Frame {
                        output: Some(out.clone()),
                        ..f.clone()
                    };
                    ((instance.to_string(), Some(out.clone())), frame)
                })
                .collect();
        }
        let Some((_, first)) = frames.first() else {
            return Vec::new();
        };
        // Every output's items, each measured on its own output, and
        // every output's widgets.
        let items = (frames.iter())
            .flat_map(|(_, f)| f.items.iter().map(|(k, v)| (k.clone(), v.clone())))
            .collect();
        let widgets = (frames.iter())
            .flat_map(|(_, f)| f.widgets.iter().map(|(k, v)| (k.clone(), v.clone())))
            .collect();
        let frame = Frame {
            output: None,
            scale: frames.iter().map(|(_, f)| f.scale).max().unwrap_or(1),
            items,
            widgets,
            ..first.clone()
        };
        vec![((instance.to_string(), None), frame)]
    }

    /// Ask `instance` for the trees whose frames changed (all, with
    /// `force`), and drop the slots it no longer has; true if trees went.
    fn ask(&mut self, instance: &str, force: bool) -> bool {
        let slots = self.slots(instance);
        let keep: HashSet<&Slot> = slots.iter().map(|(s, _)| s).collect();
        let before = self.trees.len();
        let stale = |s: &Slot| s.0 == instance && !keep.contains(s);
        self.asked.retain(|s, _| !stale(s));
        self.trees.retain(|s, _| !stale(s));
        self.tickets.retain(|s, t| {
            if stale(s) {
                t.cancel();
            }
            !stale(s)
        });
        self.asks.retain(|_, s| !stale(s));
        let gone = self.trees.len() != before;
        let Some(runtime) = &self.runtime else {
            return gone;
        };
        for (slot, frame) in slots {
            if !force && self.asked.get(&slot) == Some(&frame) {
                continue;
            }
            let kind = RequestKind::Desktop(frame.clone());
            let Some(ticket) = runtime.request(instance, kind, TREE_TIMEOUT) else {
                continue;
            };
            self.asked.insert(slot.clone(), frame);
            self.asks.insert(ticket.id, slot.clone());
            if let Some(old) = self.tickets.insert(slot, ticket) {
                old.cancel();
                self.asks.remove(&old.id);
            }
        }
        gone
    }

    fn slot(&self, instance: &str, output: &str) -> Slot {
        let per_output = self.loaded.get(instance).is_some_and(|h| h.per_output);
        (instance.to_string(), per_output.then(|| output.to_string()))
    }

    /// The tree `instance` shows on the output `output` (its key); None
    /// if it shows items.
    pub fn tree(&self, instance: &str, output: &str) -> Option<Arc<Node>> {
        match self.trees.get(&self.slot(instance, output))? {
            Drawn::Tree(tree) => Some(tree.clone()),
            Drawn::Items(..) => None,
        }
    }

    /// Whether `instance` shows items (on any output).
    pub fn has_items(&self, instance: &str) -> bool {
        (self.trees.iter()).any(|((i, _), d)| i == instance && matches!(d, Drawn::Items(..)))
    }

    /// The items `instance` shows on the output `output` (its key), in
    /// order, with the generation of their list; None if it shows a
    /// tree, or nothing.
    pub fn items(&self, instance: &str, output: &str) -> Option<Listed> {
        let slot = self.slot(instance, output);
        let Some(Drawn::Items(generation, items, leaving)) = self.trees.get(&slot) else {
            return None;
        };
        let placed = |i: &DesktopItem, at| Placed {
            key: i.key.clone(),
            at,
            movable: i.movable,
            tree: i.tree.clone(),
            animate: i.animate,
            from: i.from.clone(),
            delay: i.delay as f64 / 1000.0,
            parent: (i.parent.clone()).map(|p| (p, i.offset)),
            grow: i.grow,
            target: i.target,
            behind: i.behind,
        };
        let listed = |items: Vec<Placed>| Listed {
            generation: *generation,
            items,
            leaving: leaving.clone(),
        };
        if slot.1.is_some() {
            return Some(listed(items.iter().map(|i| placed(i, i.at)).collect()));
        }
        // One list for every output: each item on its own output, if the
        // placement is there, else on the first, placed by the host if
        // it named another. An item on a parent goes where the parent
        // (at the bottom of the chain) goes.
        let outputs: Vec<&str> = (self.wanted.get(instance).into_iter())
            .flatten()
            .map(|(k, _)| k.as_str())
            .collect();
        let first = outputs.first().copied();
        // The output the bottom of an item's chain of parents names.
        let root = |i: &DesktopItem| -> Option<String> {
            let mut at = i;
            for _ in 0..items.len() {
                match (at.parent.as_ref()).and_then(|p| items.iter().find(|o| o.key == *p)) {
                    Some(up) => at = up,
                    None => break,
                }
            }
            at.output.clone()
        };
        let mine = (items.iter()).filter_map(|i| {
            let at = match i.parent {
                Some(_) => None,
                None => i.at,
            };
            match root(i).as_deref() {
                Some(o) if outputs.contains(&o) => (o == output).then(|| placed(i, at)),
                None => (first == Some(output)).then(|| placed(i, at)),
                Some(_) => (first == Some(output)).then(|| placed(i, None)),
            }
        });
        Some(listed(mine.collect()))
    }

    /// Whether a tree for `instance` on `output` is on its way, in time.
    pub fn waiting(&self, instance: &str, output: &str) -> bool {
        (self.tickets.get(&self.slot(instance, output)))
            .is_some_and(|t| Instant::now() <= t.deadline)
    }

    /// The hooks of `instance`, once it is loaded with a `desktop` hook.
    pub fn hooks(&self, instance: &str) -> Option<Hooks> {
        self.loaded.get(instance).copied()
    }

    /// Node `key` of the tree `instance` shows on `output` (its key), or
    /// of its item `item`'s, heard `event`.
    pub fn interact(
        &self,
        instance: &str,
        output: &str,
        item: Option<String>,
        key: String,
        event: PopupEvent,
        activation: Option<Activation>,
    ) {
        let (_, output) = self.slot(instance, output);
        let kind = RequestKind::DesktopInteraction {
            output,
            item,
            key,
            event,
        };
        self.tell(instance, kind, activation);
    }

    /// `instance` (its item `item`) was clicked on `output` outside its
    /// nodes' handlers, with `button` (`"left"`, `"middle"`, `"right"`).
    pub fn click(
        &self,
        instance: &str,
        output: &str,
        item: Option<String>,
        button: &str,
        activation: Option<Activation>,
    ) {
        let kind = RequestKind::DesktopClick {
            button: button.into(),
            output: Some(output.into()),
            item,
        };
        self.tell(instance, kind, activation);
    }

    /// The wheel turned a step in `dir` over `instance` (its item
    /// `item`) on `output`, outside its nodes'.
    pub fn scroll(&self, instance: &str, output: &str, item: Option<String>, dir: &str) {
        let kind = RequestKind::DesktopScroll {
            dir: dir.into(),
            output: Some(output.into()),
            item,
        };
        self.tell(instance, kind, None);
    }

    /// The user moved `instance`'s item `key` to (`x`, `y`) on `output`.
    pub fn moved(&self, instance: &str, output: &str, key: &str, (x, y): (f64, f64)) {
        let kind = RequestKind::DesktopMove {
            key: key.into(),
            x,
            y,
            output: output.into(),
        };
        self.tell(instance, kind, None);
    }

    /// Tell `instance` something; nothing waits for its answer.
    fn tell(&self, instance: &str, kind: RequestKind, activation: Option<Activation>) {
        if self.loaded.contains_key(instance)
            && let Some(runtime) = &self.runtime
        {
            runtime.request_with_activation(instance, kind, TREE_TIMEOUT, activation);
        }
    }

    /// Take in a runtime event; true if trees changed.
    pub fn event(&mut self, event: Event) -> bool {
        match event {
            Event::Loaded { instance, caps } => {
                let Some(w) = caps.widget.filter(|w| w.desktop) else {
                    // Skipped quietly: a shared plugin may be the dock's.
                    self.hookless.insert(instance.clone());
                    self.loaded.remove(&instance);
                    let before = self.trees.len();
                    self.forget(|i| i == instance);
                    return self.trees.len() != before;
                };
                self.hookless.remove(&instance);
                let hooks = Hooks {
                    per_output: w.per_output,
                    on_click: w.on_click,
                    on_scroll: w.on_scroll,
                };
                self.loaded.insert(instance.clone(), hooks);
                // Drawn per output or not since it reloaded: the other
                // kind's trees go; all are asked for again. A new state
                // takes its widgets to be seen.
                self.told_unseen.retain(|(i, _)| *i != instance);
                let gone = self.ask(&instance, true);
                self.tell_seen(&instance);
                gone
            }
            Event::Failed { instance, .. } => {
                self.loaded.remove(&instance);
                let before = self.trees.len();
                self.forget(|i| i == instance);
                self.trees.len() != before
            }
            Event::Redraw(instance) => self.ask(&instance, true),
            Event::Answer(answer) => {
                let Some(slot) = self.asks.remove(&answer.id) else {
                    return false;
                };
                let current = (self.tickets.get(&slot))
                    .is_some_and(|t| t.id == answer.id && Instant::now() <= t.deadline);
                if !current {
                    return false;
                }
                self.tickets.remove(&slot);
                match answer.result {
                    Ok(Reply::Desktop(Some(tree))) => {
                        let tree = Drawn::Tree(tree);
                        let changed = self.trees.get(&slot) != Some(&tree);
                        self.trees.insert(slot, tree);
                        changed
                    }
                    Ok(Reply::DesktopItems(items, leaving)) => {
                        // Always a new generation: the same list again
                        // still says where the items are.
                        self.generation += 1;
                        let drawn = Drawn::Items(self.generation, items, leaving);
                        self.trees.insert(slot, drawn);
                        true
                    }
                    Ok(Reply::Desktop(None)) => self.trees.remove(&slot).is_some(),
                    // The last tree stays while the hook fails.
                    _ => false,
                }
            }
            _ => false,
        }
    }
}

/// The clock in `plugins/` on the desktop.
#[cfg(test)]
mod clock {
    use super::tests::{frame, start, until};
    use super::*;
    use wl_shell_lua::Source;
    use wl_shell_lua::ui::{Align, Kind};

    const CLOCK: &str = include_str!("../../../plugins/clock/init.lua");

    fn clock(name: &str, options: serde_json::Value) -> InstanceSpec {
        InstanceSpec {
            id: instance(name),
            plugin: "clock".into(),
            source: Source::Code {
                name: "clock".into(),
                code: Arc::from(CLOCK),
            },
            role: Role::Widget,
            app: None,
            options,
            budget: 1_000_000,
            shared: false,
        }
    }

    fn texts(tree: &Node) -> Vec<String> {
        (tree.walk().into_iter())
            .filter_map(|n| match &n.kind {
                Kind::Text { text, .. } => Some(text.clone()),
                _ => None,
            })
            .collect()
    }

    /// Digits in a zone with a title, lined up with the side it is on;
    /// a face with a seconds hand that ticks without Lua. Neither takes
    /// the pointer, and nothing the wallpaper lacks is called.
    #[test]
    fn digits_and_a_face() {
        let (mut w, recv) = start();
        let year = std::process::Command::new("date")
            .args(["-u", "+%Y"])
            .output()
            .unwrap();
        let year = String::from_utf8(year.stdout).unwrap().trim().to_string();
        w.configure(vec![
            clock(
                "utc",
                serde_json::json!({ "zone": "UTC", "title": "UTC", "format": "%Y", "date": false }),
            ),
            clock("face", serde_json::json!({ "face": true, "seconds": true })),
        ]);
        let (utc, face) = (instance("utc"), instance("face"));
        let mut left = frame("dark", 1);
        left.anchor = "bottom-left".into();
        w.want(&utc, vec![("DP-1".into(), left)]);
        w.want(&face, vec![("DP-1".into(), frame("dark", 1))]);
        until(&mut w, &recv, |w| {
            w.tree(&utc, "DP-1").is_some() && w.tree(&face, "DP-1").is_some()
        });
        let tree = w.tree(&utc, "DP-1").unwrap();
        assert_eq!(texts(&tree), ["UTC", year.as_str()]);
        assert_eq!(tree.layout.align, Some(Align::Start), "lined up left");
        assert_eq!(w.hooks(&utc), Some(Hooks::default()));
        let tree = w.tree(&face, "DP-1").unwrap();
        let canvases: Vec<_> = (tree.walk().into_iter())
            .filter_map(|n| match &n.kind {
                Kind::Canvas { anim, .. } => Some(anim.as_ref().map(|a| a.frames.len())),
                _ => None,
            })
            .collect();
        // The hours and minutes, still; the seconds, a frame a second.
        assert_eq!(canvases, [None, Some(60)]);
        // The date under it.
        assert_eq!(texts(&tree).len(), 1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;
    use std::sync::mpsc::{Receiver, channel};
    use wl_shell_lua::{Answer, Source};

    const WAIT: Duration = Duration::from_secs(5);

    pub(super) fn start() -> (Widgets, Receiver<Event>) {
        let (send, recv) = channel();
        let send = Mutex::new(send);
        let mut w = Widgets::default();
        w.start(move |e| {
            let _ = send.lock().unwrap().send(e);
        })
        .unwrap();
        (w, recv)
    }

    fn spec(name: &str, code: &str) -> InstanceSpec {
        InstanceSpec {
            id: instance(name),
            plugin: name.into(),
            source: Source::Code {
                name: name.into(),
                code: Arc::from(code),
            },
            role: Role::Widget,
            app: None,
            options: serde_json::json!({}),
            budget: 1_000_000,
            shared: false,
        }
    }

    pub(super) fn frame(scheme: &str, scale: i32) -> Frame {
        Frame {
            w: 300.0,
            h: 100.0,
            scale,
            output: None,
            anchor: "top-right".into(),
            scheme: scheme.into(),
            backdrop: None,
            ..Default::default()
        }
    }

    /// Feed events to `w` until `done` holds.
    pub(super) fn until(
        w: &mut Widgets,
        recv: &Receiver<Event>,
        mut done: impl FnMut(&Widgets) -> bool,
    ) {
        let end = Instant::now() + WAIT;
        while !done(w) {
            let left = end.saturating_duration_since(Instant::now());
            let e = recv.recv_timeout(left).expect("not in time");
            w.event(e);
        }
    }

    fn text(tree: Option<Arc<Node>>) -> String {
        format!("{tree:?}")
    }

    /// Records how often `desktop` ran, and with what.
    const COUNTING: &str = "
        local n = 0
        return { desktop = function(f)
          n = n + 1
          return shell.ui.text { string.format('#%d %s %s %d', n, f.scheme, tostring(f.output), f.scale) }
        end }";

    #[test]
    fn a_desktop_hook_answered_and_a_scheme_flip_asks_again() {
        let (mut w, recv) = start();
        w.configure(vec![spec("clock", COUNTING)]);
        let id = instance("clock");
        w.want(&id, vec![("DP-1".into(), frame("dark", 1))]);
        until(&mut w, &recv, |w| w.tree(&id, "DP-1").is_some());
        assert!(text(w.tree(&id, "DP-1")).contains("#1 dark nil 1"));
        assert!(!w.waiting(&id, "DP-1"));
        // The same frame: not asked again.
        assert!(!w.want(&id, vec![("DP-1".into(), frame("dark", 1))]));
        assert!(!w.waiting(&id, "DP-1"));
        // The wallpaper under it turned light.
        w.want(&id, vec![("DP-1".into(), frame("light", 1))]);
        assert!(w.waiting(&id, "DP-1"));
        until(&mut w, &recv, |w| {
            text(w.tree(&id, "DP-1")).contains("#2 light")
        });
        // One tree for every output, at the largest scale.
        w.want(
            &id,
            vec![
                ("DP-1".into(), frame("light", 1)),
                ("eDP-1".into(), frame("dark", 2)),
            ],
        );
        until(&mut w, &recv, |w| {
            text(w.tree(&id, "eDP-1")).contains("#3 light nil 2")
        });
        assert_eq!(w.tree(&id, "DP-1"), w.tree(&id, "eDP-1"));
    }

    #[test]
    fn per_output_asks_once_per_output() {
        let (mut w, recv) = start();
        let code = COUNTING.replace("return { desktop", "return { per_output = true, desktop");
        w.configure(vec![spec("p", &code)]);
        let id = instance("p");
        w.want(
            &id,
            vec![
                ("DP-1".into(), frame("dark", 1)),
                ("eDP-1".into(), frame("light", 2)),
            ],
        );
        until(&mut w, &recv, |w| {
            w.tree(&id, "DP-1").is_some() && w.tree(&id, "eDP-1").is_some()
        });
        assert!(text(w.tree(&id, "DP-1")).contains("dark DP-1 1"));
        assert!(text(w.tree(&id, "eDP-1")).contains("light eDP-1 2"));
        // An output gone: its tree too.
        assert!(w.want(&id, vec![("DP-1".into(), frame("dark", 1))]));
        assert!(w.tree(&id, "eDP-1").is_none());
    }

    #[test]
    fn a_failing_plugin_is_hidden_and_a_hook_error_keeps_the_tree() {
        let (mut w, recv) = start();
        let code = "
            local n = 0
            return { desktop = function()
              n = n + 1
              if n == 2 then error('oops') end
              if n == 3 then while true do end end
              return shell.ui.text { 'n' .. n }
            end }";
        let mut s = spec("f", code);
        s.budget = 100_000;
        w.configure(vec![s]);
        let id = instance("f");
        w.want(&id, vec![("DP-1".into(), frame("dark", 1))]);
        until(&mut w, &recv, |w| w.tree(&id, "DP-1").is_some());
        // An error: the last tree stays.
        w.event(Event::Redraw(id.clone()));
        until(&mut w, &recv, |w| !w.waiting(&id, "DP-1"));
        assert!(text(w.tree(&id, "DP-1")).contains("n1"));
        // Over its budget: the state is dropped, and the widget hidden.
        w.event(Event::Redraw(id.clone()));
        until(&mut w, &recv, |w| w.tree(&id, "DP-1").is_none());
    }

    /// The README's example draws.
    #[test]
    fn readme_clock() {
        let readme = include_str!("../README.md");
        let from = readme.find("```lua\n").unwrap() + "```lua\n".len();
        let len = readme[from..].find("```").unwrap();
        let (mut w, recv) = start();
        w.configure(vec![spec("clock", &readme[from..from + len])]);
        let id = instance("clock");
        w.want(&id, vec![("DP-1".into(), frame("dark", 1))]);
        until(&mut w, &recv, |w| w.tree(&id, "DP-1").is_some());
    }

    /// The README's glass example draws a glass box.
    #[test]
    fn readme_glass() {
        let readme = include_str!("../README.md");
        let at = readme.find("**Glass.**").unwrap();
        let from = at + readme[at..].find("```lua\n").unwrap() + "```lua\n".len();
        let len = readme[from..].find("```").unwrap();
        let code = format!(
            "local ui = shell.ui\nlocal C = {{}}\n{}return C",
            &readme[from..from + len]
        );
        let (mut w, recv) = start();
        w.configure(vec![spec("glass", &code)]);
        let id = instance("glass");
        w.want(&id, vec![("DP-1".into(), frame("dark", 1))]);
        until(&mut w, &recv, |w| w.tree(&id, "DP-1").is_some());
        assert!(text(w.tree(&id, "DP-1")).contains("Glass"));
    }

    /// The README's interaction example draws buttons and hears the
    /// wheel.
    #[test]
    fn readme_interaction() {
        let readme = include_str!("../README.md");
        let at = readme.find("**Interaction.**").unwrap();
        let from = at + readme[at..].find("```lua\n").unwrap() + "```lua\n".len();
        let len = readme[from..].find("```").unwrap();
        let code = format!(
            "local ui = shell.ui\nlocal C = {{}}\n{}return C",
            &readme[from..from + len]
        );
        let (mut w, recv) = start();
        w.configure(vec![spec("player", &code)]);
        let id = instance("player");
        w.want(&id, vec![("DP-1".into(), frame("dark", 1))]);
        until(&mut w, &recv, |w| w.tree(&id, "DP-1").is_some());
        assert!(w.hooks(&id).is_some_and(|h| h.on_scroll && !h.on_click));
        let tree = w.tree(&id, "DP-1").unwrap();
        let clickable = (tree.walk().into_iter()).filter(|n| n.handlers.click);
        assert_eq!(clickable.count(), 3);
    }

    /// A node's handler hears its event on the tree it happened on;
    /// clicks and the wheel outside go to `on_click` and `on_scroll`.
    #[test]
    fn interaction_reaches_the_tree_it_happened_on() {
        let (mut w, recv) = start();
        let code = "
            local log = {}
            return {
              per_output = true,
              desktop = function(f)
                return shell.ui.col {
                  shell.ui.text { table.concat(log, ',') },
                  shell.ui.button { key = 'play', label = 'Play', on_click = function()
                    log[#log + 1] = 'play@' .. f.output
                    shell.redraw()
                  end },
                }
              end,
              on_click = function(btn, out) log[#log + 1] = btn .. '@' .. out; shell.redraw() end,
              on_scroll = function(dir, out) log[#log + 1] = dir .. '@' .. out; shell.redraw() end,
            }";
        w.configure(vec![spec("p", code)]);
        let id = instance("p");
        w.want(
            &id,
            vec![
                ("DP-1".into(), frame("dark", 1)),
                ("eDP-1".into(), frame("dark", 2)),
            ],
        );
        until(&mut w, &recv, |w| {
            w.tree(&id, "DP-1").is_some() && w.tree(&id, "eDP-1").is_some()
        });
        assert_eq!(
            w.hooks(&id),
            Some(Hooks {
                per_output: true,
                on_click: true,
                on_scroll: true
            })
        );
        w.interact(&id, "eDP-1", None, "play".into(), PopupEvent::Click, None);
        until(&mut w, &recv, |w| {
            text(w.tree(&id, "DP-1")).contains("play@eDP-1")
        });
        w.click(&id, "DP-1", None, "right", None);
        w.scroll(&id, "DP-1", None, "up");
        until(&mut w, &recv, |w| {
            text(w.tree(&id, "eDP-1")).contains("play@eDP-1,right@DP-1,up@DP-1")
        });
    }

    /// Records what `on_visible` heard.
    const VISIBLE: &str = "
        local log = {}
        return {
          desktop = function(f) return shell.ui.text { table.concat(log, ',') } end,
          on_visible = function(on, out)
            log[#log + 1] = tostring(on) .. '@' .. tostring(out)
            shell.redraw()
          end,
        }";

    /// One tree for two outputs: hidden once hidden on both, seen once
    /// seen on one; per output, each output's tree hears its own.
    #[test]
    fn on_visible_follows_the_outputs_it_is_seen_on() {
        let (mut w, recv) = start();
        let per_output = VISIBLE.replace("return {", "return { per_output = true,");
        w.configure(vec![spec("a", VISIBLE), spec("p", &per_output)]);
        let (a, p) = (instance("a"), instance("p"));
        let two = vec![
            ("DP-1".into(), frame("dark", 1)),
            ("eDP-1".into(), frame("dark", 1)),
        ];
        w.want(&a, two.clone());
        w.want(&p, two);
        until(&mut w, &recv, |w| {
            w.tree(&a, "DP-1").is_some() && w.tree(&p, "eDP-1").is_some()
        });
        // Seen at first: nothing is said.
        w.set_seen(&a, "DP-1", true);
        w.set_seen(&a, "DP-1", false);
        w.set_seen(&p, "eDP-1", false);
        until(&mut w, &recv, |w| {
            text(w.tree(&p, "eDP-1")).contains("false@eDP-1")
        });
        assert!(!text(w.tree(&p, "DP-1")).contains("@DP-1"));
        assert!(!text(w.tree(&a, "DP-1")).contains("false@"));
        // Hidden on both, then seen on one.
        w.set_seen(&a, "eDP-1", false);
        w.set_seen(&a, "eDP-1", true);
        w.set_seen(&a, "DP-1", true);
        until(&mut w, &recv, |w| {
            text(w.tree(&a, "DP-1")).contains("false@nil,true@nil")
        });
        // A reload while hidden: the new state hears it.
        w.set_seen(&a, "eDP-1", false);
        w.set_seen(&a, "DP-1", false);
        w.configure(vec![spec(
            "a",
            &VISIBLE.replace("log = {}", "log = {'new'}"),
        )]);
        until(&mut w, &recv, |w| {
            text(w.tree(&a, "DP-1")).contains("new,false@nil")
        });
    }

    #[test]
    fn late_and_superseded_answers_are_dropped() {
        let (mut w, recv) = start();
        w.configure(vec![spec("l", COUNTING)]);
        let id = instance("l");
        w.want(&id, vec![("DP-1".into(), frame("dark", 1))]);
        until(&mut w, &recv, |w| w.tree(&id, "DP-1").is_some());
        let shown = w.tree(&id, "DP-1");
        // An answer to no open request.
        let stray = Answer {
            instance: id.clone(),
            id: RequestId(u64::MAX),
            result: Ok(Reply::Desktop(None)),
        };
        assert!(!w.event(Event::Answer(stray)));
        assert_eq!(w.tree(&id, "DP-1"), shown);
        // Asked twice: only the second answer counts.
        w.want(&id, vec![("DP-1".into(), frame("light", 1))]);
        let first = *w.asks.keys().next().unwrap();
        w.want(&id, vec![("DP-1".into(), frame("dark", 3))]);
        assert!(!w.asks.contains_key(&first));
        until(&mut w, &recv, |w| !w.waiting(&id, "DP-1"));
        assert!(text(w.tree(&id, "DP-1")).contains("dark nil 3"));
    }

    fn keys(items: Option<Listed>) -> Vec<(String, Option<(f64, f64)>)> {
        (items.map(|l| l.items).unwrap_or_default().into_iter())
            .map(|p| (p.key, p.at))
            .collect()
    }

    /// A hook returning items: one list for every output, each item on
    /// its own output, or on the first, placed by the host if its own
    /// isn't shown.
    #[test]
    fn a_hook_returning_items() {
        let (mut w, recv) = start();
        let code = "
            local ui = shell.ui
            return { desktop = function()
              return ui.items {
                { key = 'a', output = 'DP-1', x = 0.5, y = 1, tree = ui.text { 'a' } },
                { key = 'b', output = 'eDP-1', x = 0, y = 0, movable = true, tree = ui.text { 'b' } },
                { key = 'c', x = 1, y = 1, tree = ui.text { 'c' } },
                { key = 'd', output = 'HDMI-9', x = 0, y = 0, tree = ui.text { 'd' } },
                { key = 'e', tree = ui.text { 'e' } },
              }
            end }";
        w.configure(vec![spec("n", code)]);
        let id = instance("n");
        let two = vec![
            ("DP-1".into(), frame("dark", 1)),
            ("eDP-1".into(), frame("dark", 1)),
        ];
        w.want(&id, two);
        until(&mut w, &recv, |w| w.items(&id, "DP-1").is_some());
        assert!(w.tree(&id, "DP-1").is_none() && w.has_items(&id));
        let on_dp = keys(w.items(&id, "DP-1"));
        let s = |k: &str| k.to_string();
        assert_eq!(
            on_dp,
            [
                (s("a"), Some((0.5, 1.0))),
                (s("c"), Some((1.0, 1.0))),
                (s("d"), None),
                (s("e"), None)
            ]
        );
        assert_eq!(keys(w.items(&id, "eDP-1")), [(s("b"), Some((0.0, 0.0)))]);
        assert!(w.items(&id, "eDP-1").unwrap().items[0].movable);
        // eDP-1 alone: a goes there, placed by the host; b keeps its place.
        w.want(&id, vec![("eDP-1".into(), frame("dark", 1))]);
        let on_edp = keys(w.items(&id, "eDP-1"));
        assert_eq!(on_edp[0], (s("a"), None));
        assert_eq!(on_edp[1], (s("b"), Some((0.0, 0.0))));
    }

    /// Items on a parent go to its output, how they move comes along,
    /// and the frame says where items and widgets are; items that leave
    /// aren't counted towards the most a list has.
    #[test]
    fn moving_items_and_where_they_are() {
        let (mut w, recv) = start();
        let code = "
            local ui = shell.ui
            local n = 0
            return { desktop = function(f)
              n = n + 1
              local p, wd = f.items.panel, f.widgets['eDP-1']
              local l = {
                { key = 'panel', output = 'eDP-1', animate = true, from = 'pin', delay = 30,
                  tree = ui.text { p and string.format('%g,%g/%g', p.rect.x, p.rect.w, p.area.w) or 'none' } },
                { key = 'tile', parent = 'panel', at = { 8, 4 }, from = { 0, 12 }, tree = ui.text { wd and #wd .. '' or '-' } },
              }
              -- A full list each time: those that went aren't counted.
              for i = #l + 1, 64 do l[i] = { key = n .. ':' .. i, tree = ui.text { 'x' } } end
              return ui.items(l, { leaving = { 48, 0 } })
            end }";
        w.configure(vec![spec("f", code)]);
        let id = instance("f");
        let mut dp = frame("dark", 1);
        dp.widgets
            .insert("DP-1".into(), vec![[0.0, 0.0, 10.0, 10.0]]);
        let mut edp = frame("dark", 1);
        edp.items.insert(
            "panel".into(),
            wl_shell_lua::ItemFrame {
                output: "eDP-1".into(),
                scheme: "dark".into(),
                backdrop: None,
                rect: [40.0, 50.0, 300.0, 200.0],
                area: [1000.0, 800.0],
            },
        );
        edp.widgets.insert("eDP-1".into(), vec![[0.0; 4]; 2]);
        w.want(&id, vec![("DP-1".into(), dp), ("eDP-1".into(), edp)]);
        until(&mut w, &recv, |w| {
            (w.items(&id, "eDP-1"))
                .is_some_and(|l| format!("{:?}", l.items).contains("40,300/1000"))
        });
        let on = w.items(&id, "eDP-1").unwrap();
        assert_eq!(on.leaving, Leaving::To(Toward::Offset(48.0, 0.0)));
        let keys: Vec<&str> = on.items.iter().map(|p| p.key.as_str()).collect();
        assert_eq!(keys, ["panel", "tile"]);
        let (panel, tile) = (&on.items[0], &on.items[1]);
        assert!(panel.animate && !tile.animate);
        assert_eq!(
            (panel.from.clone(), panel.delay),
            (Some(Toward::Item("pin".into())), 0.03)
        );
        assert_eq!(
            (tile.parent.clone(), tile.at),
            (Some(("panel".into(), (8.0, 4.0))), None)
        );
        assert!(
            format!("{:?}", tile.tree).contains("\"2\""),
            "both outputs' widgets"
        );
        assert_eq!(w.items(&id, "DP-1").unwrap().items.len(), 62);
    }

    /// `on_move` reaches the plugin, which keeps the place; the frame
    /// says what is under each item shown, and a scheme that changes
    /// under one asks again. An item the plugin drops is gone.
    #[test]
    fn moved_items_and_their_frames() {
        let (mut w, recv) = start();
        let code = "
            local ui = shell.ui
            local at, gone = {}, false
            return {
              per_output = true,
              desktop = function(f)
                if gone then return ui.items {} end
                local i = f.items.a
                local p = at.a or {}
                return ui.items {
                  { key = 'a', x = p[1], y = p[2], movable = true,
                    tree = ui.text { (i and i.scheme or 'none') .. '@' .. tostring(p[3]) } },
                }
              end,
              on_move = function(key, x, y, output)
                at[key] = { x, y, output }
                if x == 1 then gone = true end
              end,
            }";
        w.configure(vec![spec("m", code)]);
        let id = instance("m");
        let tree_text = |w: &Widgets| {
            (w.items(&id, "DP-1"))
                .and_then(|l| l.items.first().map(|p| (format!("{:?}", p.tree), p.at)))
        };
        w.want(&id, vec![("DP-1".into(), frame("dark", 1))]);
        until(&mut w, &recv, |w| {
            tree_text(w).is_some_and(|(t, _)| t.contains("none@nil"))
        });
        let generation = w.items(&id, "DP-1").unwrap().generation;
        // Moved, then measured where it was dropped: asked again.
        w.moved(&id, "DP-1", "a", (0.5, 0.25));
        let mut f = frame("dark", 1);
        let item = |scheme: &str| wl_shell_lua::ItemFrame {
            output: "DP-1".into(),
            scheme: scheme.into(),
            ..Default::default()
        };
        f.items.insert("a".into(), item("light"));
        w.want(&id, vec![("DP-1".into(), f.clone())]);
        until(&mut w, &recv, |w| {
            tree_text(w).is_some_and(|(t, _)| t.contains("light@DP-1"))
        });
        assert_eq!(tree_text(&w).unwrap().1, Some((0.5, 0.25)));
        assert!(w.items(&id, "DP-1").unwrap().generation > generation);
        // The scheme under it flips: asked again.
        f.items.insert("a".into(), item("dark"));
        w.want(&id, vec![("DP-1".into(), f)]);
        until(&mut w, &recv, |w| {
            tree_text(w).is_some_and(|(t, _)| t.contains("dark@DP-1"))
        });
        // Gone from the list.
        w.moved(&id, "DP-1", "a", (1.0, 1.0));
        w.event(Event::Redraw(id.clone()));
        until(&mut w, &recv, |w| keys(w.items(&id, "DP-1")).is_empty());
    }

    /// The motion example (examples/shuffle.lua): thirty tiles on a
    /// card, which a click on the box sends into it, and another brings
    /// out again.
    #[test]
    fn the_shuffle_example() {
        let (mut w, recv) = start();
        let code = include_str!("../examples/shuffle.lua");
        w.configure(vec![spec("shuffle", code)]);
        let id = instance("shuffle");
        w.want(&id, vec![("DP-1".into(), frame("dark", 1))]);
        until(&mut w, &recv, |w| w.items(&id, "DP-1").is_some());
        let on = w.items(&id, "DP-1").unwrap();
        assert_eq!(on.items.len(), 32);
        let tile = &on.items[2];
        assert_eq!(tile.parent, Some(("card".into(), (20.0, 20.0))));
        assert_eq!(tile.from, Some(Toward::Item("home".into())));
        assert_eq!(on.leaving, Leaving::To(Toward::Item("home".into())));
        w.click(&id, "DP-1", Some("home".into()), "left", None);
        until(&mut w, &recv, |w| {
            (w.items(&id, "DP-1")).is_some_and(|l| l.items.len() == 1)
        });
        w.click(&id, "DP-1", Some("home".into()), "left", None);
        until(&mut w, &recv, |w| {
            (w.items(&id, "DP-1")).is_some_and(|l| l.items.len() == 32)
        });
        // A shuffle: the same tiles, in another order.
        let keys = |w: &Widgets| -> Vec<String> {
            (w.items(&id, "DP-1").unwrap().items.into_iter())
                .map(|p| p.key)
                .collect()
        };
        let before = keys(&w);
        let generation = w.items(&id, "DP-1").unwrap().generation;
        w.click(&id, "DP-1", Some("tile:1".into()), "left", None);
        until(&mut w, &recv, |w| {
            w.items(&id, "DP-1").unwrap().generation > generation
        });
        let mut after = keys(&w);
        assert_ne!(after, before);
        after.sort();
        let mut sorted = before.clone();
        sorted.sort();
        assert_eq!(after, sorted);
    }

    #[test]
    fn a_plugin_without_a_desktop_hook_shows_nothing() {
        let (mut w, recv) = start();
        w.configure(vec![spec("i", "return { icon = function() end }")]);
        let id = instance("i");
        w.want(&id, vec![("DP-1".into(), frame("dark", 1))]);
        until(&mut w, &recv, |w| w.hookless.contains(&id));
        assert!(w.tree(&id, "DP-1").is_none() && !w.waiting(&id, "DP-1"));
    }

    #[test]
    fn specs_and_lookup() {
        let c = <Config as wl_shell_config::ConfigFile>::parse(
            "[desktop.clock]\nformat = '%H'\n[desktop.agenda]\nplugin = 'calendar'\n\
             [plugin.calendar]\nplugin = 'cal'\ndays = 3\n",
        )
        .unwrap();
        let dirs = Dirs::with(
            Some(Path::new("/c/config.toml")),
            &[],
            &["/s/plugins".into()],
        );
        let specs = specs(&c, &dirs);
        let ids: Vec<&str> = specs.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(ids, ["desktop:clock", "desktop:agenda"]);
        assert_eq!(specs[0].options, serde_json::json!({"format": "%H"}));
        assert_eq!(specs[1].options, serde_json::json!({"days": 3}));
        assert_eq!(specs[1].source, Source::File("/c/plugins/cal.lua".into()));
        let p = PathBuf::from;
        assert_eq!(
            watched(&c, &dirs),
            [
                p("/c/plugins/cal"),
                p("/c/plugins/cal/init.lua"),
                p("/c/plugins/cal.lua"),
                p("/c/plugins/clock"),
                p("/c/plugins/clock/init.lua"),
                p("/c/plugins/clock.lua"),
                p("/s/plugins/cal"),
                p("/s/plugins/cal/init.lua"),
                p("/s/plugins/cal.lua"),
                p("/s/plugins/clock"),
                p("/s/plugins/clock/init.lua"),
                p("/s/plugins/clock.lua"),
            ]
        );
    }
}
