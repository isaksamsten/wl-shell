//! What a plugin provides, read from the table its file returns, and the
//! host's registry of it.
//!
//! A plugin file returns one table. Widget hooks (`icon`, `label`,
//! `popup`, `on_open`, `on_close`, `on_click`, `on_scroll`, and
//! `desktop` for a desktop widget) sit at its top level or under
//! `widget`, next to `span`, `popup_on` and `per_output`; `setup` at the
//! top level (or under `widget`).
//! `actions` and `sources` are lists of tables for the launcher. An
//! action has an `id`, a `name`, an `icon`, a `when` filter (see
//! `subject.rs`), a `run(s, choice)` function and, optionally,
//! `choices(s)`. A source has an `id`, a `name`, an `icon`, a `trigger`
//! (one character), either `items()` (a fixed list the host ranks) or
//! `search(query, emit)` (live results per query), and optionally
//! `run(item)`. `topics` is a list of the message topics the plugin takes
//! (`on_message(msg, reply)`, see `messages.rs`), and `services` a list of
//! the bus names it owns (`bus:own`, see `service.rs`). `api`, if given,
//! must be 1.

use std::collections::HashMap;

use mlua::{Table, Value};

use crate::channel::InstanceId;
use crate::subject::{Subject, When};

/// The API version plugins are written against.
pub const API: i64 = 1;

/// The widget hooks a plugin has.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct WidgetCaps {
    pub icon: bool,
    pub label: bool,
    pub popup: bool,
    pub on_open: bool,
    pub on_close: bool,
    pub on_click: bool,
    /// `on_scroll(dir, output)`: the wheel over a standalone widget's
    /// item is its own.
    pub on_scroll: bool,
    /// `desktop(frame)`: a desktop widget's tree, in a host that has
    /// them (wl-wallpaper).
    pub desktop: bool,
    /// The tile's length along the dock, per axis.
    pub span: Spans,
    /// What opens the popup of a standalone widget (an app's always
    /// opens on hover, since a click is the app's).
    pub popup_on: PopupOn,
    /// `per_output = true`: `icon(tile)` is asked once per dock, with
    /// `tile.output`, and each dock shows its own tree.
    pub per_output: bool,
}

/// What opens a widget's popup: `popup_on = 'hover' | 'click'`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PopupOn {
    /// Hovering the item for its popup delay; the label doesn't show.
    #[default]
    Hover,
    /// A left click; hovering shows the label.
    Click,
}

/// A tile's length along the dock: `'normal'` (an icon, square),
/// `'wide'` (1.5 icons) or `'extra-wide'` (2 icons).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Span {
    #[default]
    Normal,
    Wide,
    ExtraWide,
}

impl Span {
    pub const ALL: [Span; 3] = [Span::Normal, Span::Wide, Span::ExtraWide];

    /// Its name in Lua and in the config.
    pub fn name(self) -> &'static str {
        match self {
            Span::Normal => "normal",
            Span::Wide => "wide",
            Span::ExtraWide => "extra-wide",
        }
    }

    pub fn from_name(name: &str) -> Option<Span> {
        Span::ALL.into_iter().find(|s| s.name() == name)
    }

    /// Its length in icons.
    pub fn icons(self) -> f64 {
        match self {
            Span::Normal => 1.0,
            Span::Wide => 1.5,
            Span::ExtraWide => 2.0,
        }
    }
}

/// A tile's span on a dock along each axis.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Spans {
    pub horizontal: Span,
    pub vertical: Span,
}

impl Spans {
    /// The same on both axes.
    pub fn both(span: Span) -> Self {
        Spans {
            horizontal: span,
            vertical: span,
        }
    }
}

/// A launcher action a plugin declares.
#[derive(Clone, Debug, PartialEq)]
pub struct ActionDecl {
    pub id: String,
    pub name: String,
    pub icon: Option<String>,
    /// Which subjects it applies to.
    pub when: When,
    /// It has `choices(s)`: choosing it is a level of choices, which
    /// `run(s, choice)` then gets one of.
    pub choices: bool,
}

/// A launcher source a plugin declares: a scope of its own, entered by
/// typing its trigger first.
#[derive(Clone, Debug, PartialEq)]
pub struct SourceDecl {
    pub id: String,
    pub name: String,
    pub icon: Option<String>,
    /// Typed first, it enters the source.
    pub trigger: char,
    /// It answers `search(query, emit)` per query; else `items()` gives
    /// a fixed list the host ranks.
    pub search: bool,
    /// It has `run(item)` for Enter.
    pub run: bool,
}

/// Everything a loaded plugin declared.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Capabilities {
    /// Has a `setup` hook.
    pub setup: bool,
    /// None: no widget hooks.
    pub widget: Option<WidgetCaps>,
    pub actions: Vec<ActionDecl>,
    pub sources: Vec<SourceDecl>,
    /// The message topics it takes, in the order it declares them.
    pub topics: Vec<String>,
    /// The D-Bus names it owns, in the order it declares them.
    pub services: Vec<String>,
}

impl Capabilities {
    /// Whether the launcher has anything to take from it.
    pub fn launcher(&self) -> bool {
        !self.actions.is_empty() || !self.sources.is_empty()
    }

    /// Whether it serves something besides its widget and the launcher:
    /// it takes messages, or owns bus names. A shared widget placement
    /// uses its plugin table's state then.
    pub fn service(&self) -> bool {
        !self.topics.is_empty() || !self.services.is_empty()
    }

    /// Whether it runs in the background: a `setup` and no widget hooks,
    /// so a plugin table is all it needs (watching something, setting
    /// attentions).
    pub fn background(&self) -> bool {
        self.setup && self.widget.is_none()
    }

    /// Whether a plugin table's state is set up and kept: it has
    /// something for the launcher, is a service, or runs in the
    /// background.
    pub fn kept(&self) -> bool {
        self.launcher() || self.service() || self.background()
    }

    /// Read what `plugin` (the table a plugin file returned) provides.
    pub fn read(plugin: &Table) -> Result<Self, String> {
        let e = |e: mlua::Error| e.to_string();
        match plugin.get::<Value>("api").map_err(e)? {
            Value::Nil => {}
            Value::Integer(API) => {}
            Value::Number(n) if n == API as f64 => {}
            v => {
                return Err(format!(
                    "api {} is not supported (expected {API})",
                    show(&v)
                ));
            }
        }
        let widget = widget_table(plugin).map_err(e)?;
        let is_fn = |t: &Table, k: &str| matches!(t.get::<Value>(k), Ok(Value::Function(_)));
        let setup = is_fn(plugin, "setup") || is_fn(&widget, "setup");
        let caps = WidgetCaps {
            icon: is_fn(&widget, "icon"),
            label: is_fn(&widget, "label"),
            popup: is_fn(&widget, "popup"),
            on_open: is_fn(&widget, "on_open"),
            on_close: is_fn(&widget, "on_close"),
            on_click: is_fn(&widget, "on_click"),
            on_scroll: is_fn(&widget, "on_scroll"),
            desktop: is_fn(&widget, "desktop"),
            span: span(&widget.get::<Value>("span").map_err(e)?)?,
            popup_on: popup_on(&widget.get::<Value>("popup_on").map_err(e)?)?,
            per_output: match widget.get::<Value>("per_output").map_err(e)? {
                Value::Nil => false,
                Value::Boolean(b) => b,
                v => return Err(format!("per_output: expected a boolean, got {}", show(&v))),
            },
        };
        let any = caps.icon || caps.label || caps.popup || caps.on_click || caps.desktop;
        let actions = list(plugin, "actions", |t| {
            let id = required(t, "id")?;
            if !is_fn(t, "run") {
                return Err("run: expected a function".into());
            }
            let choices = match t.get::<Value>("choices").map_err(e)? {
                Value::Nil => false,
                Value::Function(_) => true,
                _ => return Err("choices: expected a function".into()),
            };
            Ok(ActionDecl {
                name: optional(t, "name")?.unwrap_or_else(|| id.clone()),
                icon: optional(t, "icon")?,
                when: When::read(&t.get::<Value>("when").map_err(e)?)?,
                choices,
                id,
            })
        })?;
        for (i, a) in actions.iter().enumerate() {
            if actions[..i].iter().any(|b| b.id == a.id) {
                return Err(format!("actions[{}]: the id {:?} is taken", i + 1, a.id));
            }
        }
        let sources = list(plugin, "sources", |t| {
            let id = required(t, "id")?;
            let f = |k: &str| match t.get::<Value>(k).map_err(e)? {
                Value::Nil => Ok(false),
                Value::Function(_) => Ok(true),
                _ => Err(format!("{k}: expected a function")),
            };
            let search = match (f("items")?, f("search")?) {
                (true, false) => false,
                (false, true) => true,
                (true, true) => return Err("give items or search, not both".into()),
                (false, false) => return Err("items or search is missing".into()),
            };
            Ok(SourceDecl {
                name: optional(t, "name")?.unwrap_or_else(|| id.clone()),
                icon: optional(t, "icon")?,
                trigger: trigger(&required(t, "trigger")?)?,
                search,
                run: f("run")?,
                id,
            })
        })?;
        for (i, s) in sources.iter().enumerate() {
            if sources[..i].iter().any(|o| o.id == s.id) {
                return Err(format!("sources[{}]: the id {:?} is taken", i + 1, s.id));
            }
        }
        let topics = topics(&plugin.get::<Value>("topics").map_err(e)?)?;
        let services = services(&plugin.get::<Value>("services").map_err(e)?)?;
        Ok(Capabilities {
            setup,
            widget: any.then_some(caps),
            actions,
            sources,
            topics,
            services,
        })
    }
}

/// The most topics a plugin takes.
const MAX_TOPICS: usize = 64;

/// `topics = { 'agent.permission', 'agent.notify' }`: each once.
fn topics(v: &Value) -> Result<Vec<String>, String> {
    let list = match v {
        Value::Nil => return Ok(Vec::new()),
        Value::Table(t) => t,
        _ => return Err("topics: expected a list of strings".into()),
    };
    let mut topics: Vec<String> = Vec::new();
    for (i, v) in list.sequence_values::<Value>().enumerate() {
        let topic = match v.map_err(|e| e.to_string())? {
            Value::String(s) => s.to_string_lossy(),
            v => {
                return Err(format!(
                    "topics[{}]: expected a string, got {}",
                    i + 1,
                    show(&v)
                ));
            }
        };
        if !crate::channel::topic_ok(&topic) {
            return Err(format!(
                "topics[{}]: bad topic {topic:?} (letters, digits, ., - and _)",
                i + 1
            ));
        }
        if !topics.contains(&topic) {
            topics.push(topic);
        }
    }
    if topics.len() > MAX_TOPICS {
        return Err(format!("topics: more than {MAX_TOPICS}"));
    }
    Ok(topics)
}

/// `services = { 'org.freedesktop.Notifications' }`: well-known bus
/// names, each once.
fn services(v: &Value) -> Result<Vec<String>, String> {
    let list = match v {
        Value::Nil => return Ok(Vec::new()),
        Value::Table(t) => t,
        _ => return Err("services: expected a list of bus names".into()),
    };
    let mut names: Vec<String> = Vec::new();
    for (i, v) in list.sequence_values::<Value>().enumerate() {
        let name = match v.map_err(|e| e.to_string())? {
            Value::String(s) => s.to_string_lossy(),
            v => {
                return Err(format!(
                    "services[{}]: expected a string, got {}",
                    i + 1,
                    show(&v)
                ));
            }
        };
        if let Err(e) = zbus::names::WellKnownName::try_from(name.as_str()) {
            return Err(format!("services[{}]: {name:?}: {e}", i + 1));
        }
        if !names.contains(&name) {
            names.push(name);
        }
    }
    if names.len() > crate::service::MAX_NAMES {
        return Err(format!("services: more than {}", crate::service::MAX_NAMES));
    }
    Ok(names)
}

/// A source's `trigger`: one character, not a space.
fn trigger(s: &str) -> Result<char, String> {
    let mut chars = s.chars();
    match (chars.next(), chars.next()) {
        (Some(c), None) if !c.is_whitespace() && !c.is_control() => Ok(c),
        _ => Err(format!("trigger: expected one character, got {s:?}")),
    }
}

/// The table holding the widget hooks: `widget` if it is one, else the
/// plugin's own.
pub(crate) fn widget_table(plugin: &Table) -> mlua::Result<Table> {
    Ok(match plugin.get::<Value>("widget")? {
        Value::Table(t) => t,
        _ => plugin.clone(),
    })
}

/// `popup_on = 'hover'` (the default) or `'click'`.
pub(crate) fn popup_on(v: &Value) -> Result<PopupOn, String> {
    match v {
        Value::Nil => Ok(PopupOn::Hover),
        Value::String(s) if s.as_bytes() == b"hover" => Ok(PopupOn::Hover),
        Value::String(s) if s.as_bytes() == b"click" => Ok(PopupOn::Click),
        v => Err(format!(
            "popup_on: expected 'hover' or 'click', got {}",
            show(v)
        )),
    }
}

/// `span = 'wide'`, or `span = { horizontal = 'wide', vertical = 'normal' }`.
pub(crate) fn span(v: &Value) -> Result<Spans, String> {
    let one = |v: &Value, key: &str| {
        match v {
            Value::String(s) => Span::from_name(&s.to_string_lossy()),
            _ => None,
        }
        .ok_or_else(|| {
            format!(
                "{key}: expected 'normal', 'wide' or 'extra-wide', got {}",
                show(v)
            )
        })
    };
    match v {
        Value::Nil => Ok(Spans::default()),
        Value::Table(t) => {
            let axis = |k: &str| -> Result<Span, String> {
                match t.get::<Value>(k).map_err(|e| e.to_string())? {
                    Value::Nil => Ok(Span::Normal),
                    v => one(&v, &format!("span.{k}")),
                }
            };
            Ok(Spans {
                horizontal: axis("horizontal")?,
                vertical: axis("vertical")?,
            })
        }
        v => one(v, "span").map(Spans::both),
    }
}

fn list<T>(
    plugin: &Table,
    key: &str,
    item: impl Fn(&Table) -> Result<T, String>,
) -> Result<Vec<T>, String> {
    match plugin.get::<Value>(key).map_err(|e| e.to_string())? {
        Value::Nil => Ok(Vec::new()),
        Value::Table(t) => (t.sequence_values::<Value>())
            .enumerate()
            .map(|(i, v)| match v {
                Ok(Value::Table(t)) => item(&t).map_err(|e| format!("{key}[{}]: {e}", i + 1)),
                Ok(_) => Err(format!("{key}[{}]: expected a table", i + 1)),
                Err(e) => Err(e.to_string()),
            })
            .collect(),
        _ => Err(format!("{key}: expected a list of tables")),
    }
}

fn optional(t: &Table, key: &str) -> Result<Option<String>, String> {
    match t.get::<Value>(key).map_err(|e| e.to_string())? {
        Value::Nil => Ok(None),
        Value::String(s) => Ok(Some(s.to_string_lossy())),
        _ => Err(format!("{key}: expected a string")),
    }
}

fn required(t: &Table, key: &str) -> Result<String, String> {
    optional(t, key)?.ok_or_else(|| format!("{key} is missing"))
}

fn show(v: &Value) -> String {
    match v {
        Value::String(s) => format!("{:?}", s.to_string_lossy()),
        Value::Integer(i) => i.to_string(),
        Value::Number(n) => n.to_string(),
        v => v.type_name().to_string(),
    }
}

/// The host's view of what its instances provide: filled as they load,
/// emptied as they fail or go. Widgets, launcher actions and launcher
/// sources are looked up here.
#[derive(Debug, Default)]
pub struct Registry {
    loaded: HashMap<InstanceId, Capabilities>,
}

impl Registry {
    pub fn insert(&mut self, instance: &str, caps: Capabilities) {
        self.loaded.insert(instance.to_string(), caps);
    }

    pub fn remove(&mut self, instance: &str) -> Option<Capabilities> {
        self.loaded.remove(instance)
    }

    pub fn retain(&mut self, mut keep: impl FnMut(&str) -> bool) {
        self.loaded.retain(|i, _| keep(i));
    }

    pub fn get(&self, instance: &str) -> Option<&Capabilities> {
        self.loaded.get(instance)
    }

    /// The widget hooks of `instance`, if it is loaded and has any.
    pub fn widget(&self, instance: &str) -> Option<&WidgetCaps> {
        self.loaded.get(instance)?.widget.as_ref()
    }

    /// The loaded instances with widget hooks.
    pub fn widgets(&self) -> impl Iterator<Item = (&str, &WidgetCaps)> {
        (self.loaded.iter()).filter_map(|(i, c)| Some((i.as_str(), c.widget.as_ref()?)))
    }

    /// The launcher actions declared, with their instances.
    pub fn actions(&self) -> impl Iterator<Item = (&str, &ActionDecl)> {
        (self.loaded.iter()).flat_map(|(i, c)| c.actions.iter().map(move |a| (i.as_str(), a)))
    }

    /// The actions of the instances `keep` takes whose `when` holds for
    /// `subject`: by instance, each's in the order it declared them.
    pub fn actions_for(
        &self,
        subject: &Subject,
        mut keep: impl FnMut(&str) -> bool,
    ) -> Vec<(&str, &ActionDecl)> {
        let mut instances: Vec<&InstanceId> = (self.loaded.keys()).filter(|i| keep(i)).collect();
        instances.sort();
        (instances.into_iter())
            .flat_map(|i| self.loaded[i].actions.iter().map(move |a| (i.as_str(), a)))
            .filter(|(_, a)| a.when.matches(subject))
            .collect()
    }

    /// The instances `keep` takes that take messages on `topic`, by
    /// instance.
    pub fn takers(&self, topic: &str, mut keep: impl FnMut(&str) -> bool) -> Vec<&str> {
        let mut instances: Vec<&str> = (self.loaded.iter())
            .filter(|(i, c)| keep(i) && c.topics.iter().any(|t| t == topic))
            .map(|(i, _)| i.as_str())
            .collect();
        instances.sort();
        instances
    }

    /// The launcher sources declared, with their instances.
    pub fn sources(&self) -> impl Iterator<Item = (&str, &SourceDecl)> {
        (self.loaded.iter()).flat_map(|(i, c)| c.sources.iter().map(move |s| (i.as_str(), s)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mlua::Lua;

    fn caps(code: &str) -> Result<Capabilities, String> {
        let lua = Lua::new();
        let t: Table = lua.load(code).eval().map_err(|e| e.to_string())?;
        Capabilities::read(&t)
    }

    #[test]
    fn top_level_and_nested_hooks() {
        let c = caps("return { setup = function() end, label = function() end }").unwrap();
        assert!(c.setup);
        let w = c.widget.unwrap();
        assert!(w.label && !w.icon && !w.popup);
        let c = caps("return { widget = { icon = function() end, span = 'extra-wide' } }").unwrap();
        let w = c.widget.clone().unwrap();
        assert!(w.icon && !w.label);
        assert_eq!(w.span, Spans::both(Span::ExtraWide));
        assert!(!c.setup && !c.launcher());
        // No hooks: no widget.
        assert_eq!(caps("return {}").unwrap(), Capabilities::default());
    }

    #[test]
    fn spans() {
        let c = caps("return { label = function() end, span = { horizontal = 'wide' } }").unwrap();
        let s = c.widget.unwrap().span;
        assert_eq!((s.horizontal, s.vertical), (Span::Wide, Span::Normal));
        for bad in ["2", "'huge'", "{ vertical = 1 }"] {
            let e = caps(&format!("return {{ label = print, span = {bad} }}")).unwrap_err();
            assert!(e.contains("span"), "{e}");
        }
        assert_eq!(Span::from_name("extra-wide"), Some(Span::ExtraWide));
        assert_eq!(Span::Wide.icons(), 1.5);
    }

    #[test]
    fn popup_on() {
        let c = caps("return { popup = function() end }").unwrap();
        assert_eq!(c.widget.unwrap().popup_on, PopupOn::Hover);
        let c = caps("return { widget = { popup = function() end, popup_on = 'click' } }").unwrap();
        assert_eq!(c.widget.unwrap().popup_on, PopupOn::Click);
        let e = caps("return { popup = function() end, popup_on = 'press' }").unwrap_err();
        assert!(e.contains("popup_on"), "{e}");
    }

    #[test]
    fn per_output() {
        let c = caps("return { icon = function() end }").unwrap();
        assert!(!c.widget.unwrap().per_output);
        let c = caps("return { widget = { icon = function() end, per_output = true } }").unwrap();
        assert!(c.widget.unwrap().per_output);
        let e = caps("return { icon = function() end, per_output = 'yes' }").unwrap_err();
        assert!(e.contains("per_output"), "{e}");
    }

    #[test]
    fn desktop_widgets() {
        // A desktop hook alone makes a widget, which a plugin table
        // doesn't keep for it.
        let c = caps("return { setup = function() end, desktop = function() end }").unwrap();
        let w = c.widget.clone().unwrap();
        assert!(w.desktop && !w.icon && !w.label);
        assert!(!c.background() && !c.kept());
        let c = caps("return { icon = function() end }").unwrap();
        assert!(!c.widget.unwrap().desktop);
    }

    #[test]
    fn launcher_actions_and_sources() {
        let c = caps(
            "return { actions = { { id = 'shrink', name = 'Shrink', icon = 'image-x-generic',
                                    when = { kind = 'file', mime = 'image/*' },
                                    choices = function() end, run = function() end },
                                  { id = 'logs', run = function() end } },
                      sources = { { id = 'ssh', trigger = '>', items = print } } }",
        )
        .unwrap();
        assert!(c.launcher() && c.widget.is_none());
        let shrink = &c.actions[0];
        assert_eq!(shrink.name, "Shrink");
        assert_eq!(shrink.icon.as_deref(), Some("image-x-generic"));
        assert!(shrink.choices && !c.actions[1].choices);
        assert_eq!(shrink.when.mime.as_deref(), Some("image/*"));
        assert_eq!(c.actions[1].name, "logs");
        assert_eq!(c.actions[1].when, When::default());
        assert_eq!(c.sources[0].name, "ssh");
        assert_eq!(c.sources[0].trigger, '>');
        assert!(!c.sources[0].search && !c.sources[0].run);
        let err = |code: &str| caps(code).unwrap_err();
        assert!(err("return { actions = { 1 } }").contains("actions[1]"));
        assert!(err("return { actions = { { name = 'x', run = print } } }").contains("id"));
        assert!(err("return { actions = { { id = 'x' } } }").contains("run"));
        let e = err("return { actions = { { id = 'x', run = print, choices = {} } } }");
        assert!(e.contains("choices"), "{e}");
        let e = err("return { actions = { { id = 'x', run = print, when = { kind = 'dir' } } } }");
        assert!(e.contains("when.kind"), "{e}");
        let e =
            err("return { actions = { { id = 'x', run = print }, { id = 'x', run = print } } }");
        assert!(e.contains("taken"), "{e}");
    }

    #[test]
    fn launcher_sources() {
        let c = caps(
            "return { sources = {
               { id = 'calc', name = 'Calculator', icon = 'accessories-calculator',
                 trigger = '=', search = print, run = print },
               { id = 'ssh', trigger = '>', items = print } } }",
        )
        .unwrap();
        assert!(c.launcher() && c.actions.is_empty());
        let calc = &c.sources[0];
        assert_eq!((calc.name.as_str(), calc.trigger), ("Calculator", '='));
        assert_eq!(calc.icon.as_deref(), Some("accessories-calculator"));
        assert!(calc.search && calc.run);
        let err = |code: &str| caps(code).unwrap_err();
        let e = err("return { sources = { { id = 'x', trigger = '>' } } }");
        assert!(e.contains("items or search"), "{e}");
        let e = err(
            "return { sources = { { id = 'x', trigger = '>', items = print, search = print } } }",
        );
        assert!(e.contains("not both"), "{e}");
        let e = err("return { sources = { { id = 'x', items = print } } }");
        assert!(e.contains("trigger"), "{e}");
        for bad in ["''", "'>>'", "' '"] {
            let e = err(&format!(
                "return {{ sources = {{ {{ id = 'x', trigger = {bad}, items = print }} }} }}"
            ));
            assert!(e.contains("one character"), "{e}");
        }
        let e = err("return { sources = { { id = 'x', trigger = '>', items = {} } } }");
        assert!(e.contains("items: expected a function"), "{e}");
        let e = err(
            "return { sources = { { id = 'x', trigger = '>', items = print },
                                  { id = 'x', trigger = '<', items = print } } }",
        );
        assert!(e.contains("taken"), "{e}");
    }

    #[test]
    fn background_plugins_are_kept() {
        let c = caps("return { setup = function() end }").unwrap();
        assert!(c.background() && c.kept() && !c.service());
        // A widget's setup runs in its placements, not in its table's state.
        let c = caps("return { setup = function() end, label = print }").unwrap();
        assert!(!c.background() && !c.kept());
        let c = caps("return { widget = { setup = function() end, icon = print } }").unwrap();
        assert!(!c.kept());
    }

    #[test]
    fn message_topics() {
        let c = caps("return { topics = { 'agent.permission', 'agent.notify', 'agent.notify' } }")
            .unwrap();
        assert_eq!(c.topics, ["agent.permission", "agent.notify"]);
        assert!(c.service() && c.kept() && !c.launcher() && c.widget.is_none());
        assert!(!caps("return {}").unwrap().kept());
        let err = |code: &str| caps(code).unwrap_err();
        assert!(err("return { topics = 'a' }").contains("list of strings"));
        assert!(err("return { topics = { 1 } }").contains("topics[1]"));
        assert!(err("return { topics = { 'a b' } }").contains("bad topic"));
        let mut r = Registry::default();
        r.insert("plugin:b", c.clone());
        r.insert("plugin:a", c);
        r.insert("plugin:c", caps("return { topics = { 'x' } }").unwrap());
        assert_eq!(r.takers("agent.notify", |_| true), ["plugin:a", "plugin:b"]);
        assert_eq!(r.takers("agent.notify", |i| i != "plugin:a"), ["plugin:b"]);
        assert!(r.takers("nope", |_| true).is_empty());
    }

    #[test]
    fn bus_services() {
        let c = caps("return { services = { 'org.example.A', 'org.example.A' } }").unwrap();
        assert_eq!(c.services, ["org.example.A"]);
        assert!(c.service() && c.kept() && c.topics.is_empty());
        let err = |code: &str| caps(code).unwrap_err();
        assert!(err("return { services = 'a' }").contains("list of bus names"));
        assert!(err("return { services = { 1 } }").contains("services[1]"));
        assert!(err("return { services = { 'nodots' } }").contains("services[1]"));
        assert!(err("return { services = { ':1.5' } }").contains("services[1]"));
    }

    #[test]
    fn api_version() {
        assert!(caps("return { api = 1 }").is_ok());
        assert!(caps("return { api = 2 }").unwrap_err().contains("api 2"));
    }

    #[test]
    fn registry() {
        let mut r = Registry::default();
        r.insert("app:a", caps("return { label = function() end }").unwrap());
        r.insert(
            "plugin:b",
            caps(
                "return { actions = { { id = 'x', run = print },
                                      { id = 'y', run = print, when = { kind = 'app' } } } }",
            )
            .unwrap(),
        );
        r.insert(
            "plugin:a",
            caps("return { actions = { { id = 'z', run = print } } }").unwrap(),
        );
        assert!(r.widget("app:a").is_some_and(|w| w.label));
        assert!(r.widget("plugin:b").is_none());
        assert_eq!(r.widgets().count(), 1);
        assert_eq!(r.actions().count(), 3);
        // By instance, in order, filtered.
        let file = Subject::File {
            path: "/a".into(),
            name: "a".into(),
            dir: false,
            mime: Vec::new(),
        };
        let found = |keep: &dyn Fn(&str) -> bool| {
            (r.actions_for(&file, keep).into_iter())
                .map(|(i, a)| format!("{i}/{}", a.id))
                .collect::<Vec<_>>()
        };
        assert_eq!(found(&|_| true), ["plugin:a/z", "plugin:b/x"]);
        assert_eq!(found(&|i| i != "plugin:a"), ["plugin:b/x"]);
        r.retain(|i| i != "app:a");
        assert!(r.get("app:a").is_none());
    }
}
