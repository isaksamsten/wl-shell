//! One plugin's Lua state: loading it into the sandbox, the instruction
//! budget, and calling its hooks and callbacks.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::process::Child;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use mlua::chunk::ChunkMode;
use mlua::{Function, HookTriggers, Lua, LuaOptions, StdLib, Table, Value, VmState};

use crate::caps::{self, Capabilities};
use crate::channel::{
    DesktopItem, Frame, InstanceId, Leaving, MAX_DESKTOP_ITEMS, MAX_ITEM_DELAY, Message,
    MessageReply, RequestId, Tile, Toward,
};
use crate::host;
use crate::runtime::{Event, Job, Link, Settings, lock};
use crate::spec::{AppInfo, InstanceSpec, Role};
use crate::subject::{Choice, Item, MAX_CHOICES, MAX_ITEMS, MAX_RESULTS, Subject};
use crate::ui::{Builder, Node};
use crate::views::View;

/// The budget is counted in steps of this many instructions.
const STEP: u32 = 1000;
/// The longest label, in characters.
const MAX_LABEL: usize = 200;

/// Named registry tables: armed timers by id, spawned processes'
/// callbacks by id, and modules `require` loaded.
pub(crate) const TIMERS: &str = "wl_shell_timers";
pub(crate) const PROCS: &str = "wl_shell_procs";
pub(crate) const LOADED: &str = "wl_shell_loaded";
/// Handlers of the trees shown, by topic (`icon`), then by node key.
pub(crate) const HANDLERS: &str = "wl_shell_handlers";
/// D-Bus callbacks by id: calls waiting for replies, and watches.
pub(crate) const BUS: &str = "wl_shell_bus";
/// File watch callbacks by id.
pub(crate) const WATCHES: &str = "wl_shell_watches";

/// What a call into a state came to.
pub(crate) enum Outcome<T> {
    Ok(T),
    /// The hook failed; the state goes on.
    Error(String),
    /// The state can't go on (budget, memory): it is restarted.
    Fatal(String),
}

pub(crate) struct LoadError {
    pub message: String,
    /// Worth starting again later (else it waits for the file to change).
    pub retry: bool,
}

impl LoadError {
    fn fixed(message: impl ToString) -> Self {
        LoadError {
            message: message.to_string(),
            retry: false,
        }
    }
}

/// Instructions left for the hook call running.
pub(crate) struct Budget {
    limit: u64,
    used: AtomicU64,
    exceeded: AtomicBool,
}

impl Budget {
    /// Count a fresh hook call on `lua` (and stop the escalated hook of
    /// the last one).
    fn reset(self: &Arc<Self>, lua: &Lua) -> mlua::Result<()> {
        self.used.store(0, Ordering::Relaxed);
        if self.exceeded.swap(false, Ordering::Relaxed) {
            self.watch(lua)?;
        }
        Ok(())
    }

    /// Count `lua`'s instructions, `STEP` at a time.
    fn watch(self: &Arc<Self>, lua: &Lua) -> mlua::Result<()> {
        let b = self.clone();
        let triggers = HookTriggers::new().every_nth_instruction(STEP);
        lua.set_global_hook(triggers, move |lua, _| b.step(lua))
    }

    /// Every `STEP` instructions. Once over, the hook fails on every
    /// instruction and call, so the error escapes any `pcall` (a count
    /// hook alone may keep landing inside the protected function).
    fn step(&self, lua: &Lua) -> mlua::Result<VmState> {
        let used = self.used.fetch_add(STEP as u64, Ordering::Relaxed) + STEP as u64;
        if used > self.limit {
            self.exceeded.store(true, Ordering::Relaxed);
            let every = HookTriggers::new().every_nth_instruction(1).on_calls();
            lua.set_global_hook(every, |_, _| Err(over()))?;
            return Err(over());
        }
        Ok(VmState::Continue)
    }
}

fn over() -> mlua::Error {
    mlua::Error::runtime("instruction budget exceeded")
}

/// Where the handlers of a desktop tree are kept: one per output for a
/// plugin drawn per output, so a click on one output's tree finds its
/// own nodes.
fn desktop_handlers(output: Option<&str>) -> String {
    match output {
        Some(output) => format!("desktop:{output}"),
        None => "desktop".into(),
    }
}

/// What `desktop(frame)` drew: a tree (None: nothing), or items and
/// where those that went go.
pub(crate) enum Drawn {
    Tree(Option<Box<Node>>),
    Items(Vec<DesktopItem>, Leaving),
}

/// Whether `t` is a list `ui.items{ ... }` made.
fn is_items(t: &Table) -> bool {
    (t.metatable()).is_some_and(|m| m.raw_get::<bool>("__ui_items").unwrap_or(false))
}

/// A pair of numbers (`{dx, dy}`, `{x, y}`), for `what`.
fn pair(v: &Table, what: &str) -> mlua::Result<(f64, f64)> {
    let num = |i: usize| -> mlua::Result<f64> {
        match v.raw_get::<Value>(i)? {
            Value::Integer(n) => Ok(n as f64),
            Value::Number(n) if n.is_finite() => Ok(n),
            _ => Err(mlua::Error::runtime(format!(
                "{what}: expected two numbers ({{x, y}})"
            ))),
        }
    };
    Ok((num(1)?, num(2)?))
}

/// `from = key` or `{dx, dy}` (`leaving` too), for `what`.
fn toward(v: Value, what: &str) -> mlua::Result<Toward> {
    match v {
        Value::String(s) if !s.as_bytes().is_empty() => Ok(Toward::Item(s.to_string_lossy())),
        Value::Integer(k) => Ok(Toward::Item(k.to_string())),
        Value::Table(t) => pair(&t, what).map(|(x, y)| Toward::Offset(x, y)),
        v => Err(mlua::Error::runtime(format!(
            "{what}: expected an item's key or {{dx, dy}}, got {}",
            v.type_name()
        ))),
    }
}

/// The options of a `ui.items(list, opts)` list: where the items that
/// went go.
fn leaving(list: &Table) -> mlua::Result<Leaving> {
    let Some(m) = list.metatable() else {
        return Ok(Leaving::Back);
    };
    let Value::Table(opts) = m.raw_get::<Value>("__ui_opts")? else {
        return Ok(Leaving::Back);
    };
    match opts.raw_get::<Value>("leaving")? {
        Value::Nil => Ok(Leaving::Back),
        Value::Boolean(false) => Ok(Leaving::Gone),
        v => toward(v, "ui.items: leaving").map(Leaving::To),
    }
}

/// Every item's `parent` is another item of the list, and none is its
/// own ancestor; else the error, naming the item.
fn check_parents(items: &[DesktopItem]) -> Result<(), String> {
    let index = |key: &str| items.iter().position(|i| i.key == key);
    for (k, item) in items.iter().enumerate() {
        let n = k + 1;
        let Some(parent) = &item.parent else {
            continue;
        };
        if index(parent).is_none() {
            return Err(format!("items[{n}].parent: no item {parent:?} in the list"));
        }
        // Up the chain: back at the item within as many steps as there
        // are items, or never.
        let mut at = k;
        for _ in 0..items.len() {
            let Some(up) = items[at].parent.as_deref().and_then(index) else {
                break;
            };
            if up == k {
                return Err(format!(
                    "items[{n}].parent: {:?} is placed on itself (a cycle)",
                    item.key
                ));
            }
            at = up;
        }
    }
    Ok(())
}

/// What the host functions of a state reach, kept in its app data.
pub(crate) struct Host {
    pub instance: InstanceId,
    pub plugin: String,
    pub epoch: u64,
    pub link: Link,
    pub redraw: AtomicBool,
    next: AtomicU64,
    /// Running processes, killed with the state.
    pub procs: Mutex<HashMap<u64, Arc<Mutex<Child>>>>,
    /// The search path `require` looks along (`Runtime::set_dirs`).
    pub dirs: Arc<[std::path::PathBuf]>,
    /// What `span(s)` set.
    pub span: Mutex<Option<crate::caps::Spans>>,
    /// Loaded and set up: `span(s)` is news now.
    pub loaded: AtomicBool,
    /// D-Bus watches, cancelled with the state.
    pub subs: Mutex<Vec<(crate::dbus::BusKind, u64)>>,
    /// File watches, cancelled with the state.
    pub watches: Mutex<Vec<u64>>,
    /// The asks it was sent and hasn't answered, by their requests' ids:
    /// answered "no answer" when the state goes.
    pub asks: Mutex<HashSet<u64>>,
    /// While `on_message` runs: the message's hops and one, which the
    /// messages it sends carry. 0 otherwise.
    pub hops: AtomicU8,
    /// Bus names it owns and objects it exports (`service.rs`): released
    /// with the state, or kept for the next one over a reload.
    pub held: Mutex<Vec<crate::service::Held>>,
    /// Dropped for a reload: what it holds on the bus lingers.
    pub linger: AtomicBool,
    /// The keys of the attentions it set (`attention.rs`): cleared with
    /// the state.
    pub attention: Mutex<BTreeSet<String>>,
    /// The keys of its open banners and areas (`views.rs`): closed with
    /// the state.
    pub banners: Mutex<BTreeSet<String>>,
    pub areas: Mutex<BTreeSet<String>>,
}

impl Host {
    pub fn next_id(&self) -> u64 {
        self.next.fetch_add(1, Ordering::Relaxed)
    }

    /// Answer the ask `id`, if it is open: with `reply`, or (None) that
    /// there is none. False if it was answered already.
    pub fn answer(&self, id: u64, reply: Option<MessageReply>) -> bool {
        if !lock(&self.asks).remove(&id) {
            return false;
        }
        self.unanswered(id, reply);
        true
    }

    /// Tell the host the ask `id`'s reply (None: there is none), open or
    /// not.
    fn unanswered(&self, id: u64, reply: Option<MessageReply>) {
        self.link.emit(Event::Reply {
            instance: self.instance.clone(),
            ask: RequestId(id),
            reply,
        });
    }
}

/// The host of the state `lua` belongs to.
pub(crate) fn host(lua: &Lua) -> mlua::Result<Arc<Host>> {
    (lua.app_data_ref::<Arc<Host>>())
        .map(|h| h.clone())
        .ok_or_else(|| mlua::Error::runtime("no host"))
}

/// `shell.app`: the names the dock knows the app by; nil without one.
fn app_table(lua: &Lua, app: Option<&AppInfo>) -> mlua::Result<Value> {
    let Some(app) = app else {
        return Ok(Value::Nil);
    };
    let t = lua.create_table()?;
    t.set("id", app.id.as_str())?;
    t.set("desktop", app.desktop.as_deref())?;
    t.set("wm_class", app.wm_class.as_deref())?;
    t.set("name", app.name.as_deref().unwrap_or(&app.id))?;
    Ok(Value::Table(t))
}

pub(crate) struct State {
    lua: Lua,
    plugin: Table,
    widget: Table,
    host: Arc<Host>,
    budget: Arc<Budget>,
}

impl Drop for State {
    fn drop(&mut self) {
        for (_, child) in lock(&self.host.procs).drain() {
            let _ = lock(&child).kill();
        }
        for (kind, id) in lock(&self.host.subs).drain(..) {
            crate::dbus::cancel(kind, id);
        }
        for id in lock(&self.host.watches).drain(..) {
            crate::watch::cancel(id);
        }
        // Nobody will answer them now.
        let asks: Vec<u64> = lock(&self.host.asks).drain().collect();
        for id in asks {
            self.host.unanswered(id, None);
        }
        let held: Vec<_> = lock(&self.host.held).drain(..).collect();
        crate::service::detach(held, self.host.linger.load(Ordering::Relaxed));
        // What it drew the eye to goes with it.
        let keys = std::mem::take(&mut *lock(&self.host.attention));
        for key in keys {
            self.host.link.emit(Event::Attention {
                instance: self.host.instance.clone(),
                key,
                attention: None,
            });
        }
        // So do its banners and areas.
        let banners = std::mem::take(&mut *lock(&self.host.banners));
        for key in banners {
            self.host.link.emit(Event::Banner {
                instance: self.host.instance.clone(),
                key,
                banner: None,
            });
        }
        let areas = std::mem::take(&mut *lock(&self.host.areas));
        for key in areas {
            self.host.link.emit(Event::Area {
                instance: self.host.instance.clone(),
                key,
                area: None,
            });
        }
    }
}

impl State {
    /// Load `spec`'s plugin (backing `app`) and set it up (as generation
    /// `epoch`), with `dirs` as the search path for `require`.
    pub fn load(
        spec: &InstanceSpec,
        app: Option<&AppInfo>,
        epoch: u64,
        link: Link,
        settings: &Settings,
        dirs: Arc<[std::path::PathBuf]>,
    ) -> Result<(State, Capabilities), LoadError> {
        let code = match &spec.source {
            crate::Source::File(path) => std::fs::read_to_string(path)
                .map_err(|e| LoadError::fixed(format!("{}: {e}", path.display())))?,
            crate::Source::Code { code, .. } => code.to_string(),
        };
        let libs = StdLib::COROUTINE
            | StdLib::TABLE
            | StdLib::STRING
            | StdLib::UTF8
            | StdLib::MATH
            | StdLib::OS;
        let lua = Lua::new_with(libs, LuaOptions::new()).map_err(LoadError::fixed)?;
        lua.set_memory_limit(settings.memory)
            .map_err(LoadError::fixed)?;
        let budget = Arc::new(Budget {
            limit: spec.budget.max(STEP as u64),
            used: AtomicU64::new(0),
            exceeded: AtomicBool::new(false),
        });
        budget.watch(&lua).map_err(LoadError::fixed)?;
        let host = Arc::new(Host {
            instance: spec.id.clone(),
            plugin: spec.plugin.clone(),
            epoch,
            link,
            redraw: AtomicBool::new(false),
            next: AtomicU64::new(1),
            procs: Mutex::default(),
            dirs,
            span: Mutex::default(),
            loaded: AtomicBool::new(false),
            subs: Mutex::default(),
            watches: Mutex::default(),
            asks: Mutex::default(),
            hops: AtomicU8::new(0),
            held: Mutex::default(),
            linger: AtomicBool::new(false),
            attention: Mutex::default(),
            banners: Mutex::default(),
            areas: Mutex::default(),
        });
        lua.set_app_data(host.clone());
        host::install(&lua, settings).map_err(LoadError::fixed)?;
        // The app the widget backs, nil for a standalone one.
        (host::namespace(&lua))
            .and_then(|ns| ns.set("app", app_table(&lua, app)?))
            .map_err(LoadError::fixed)?;

        budget.reset(&lua).map_err(LoadError::fixed)?;
        let chunk = (lua.load(code))
            .set_name(spec.source.chunk_name())
            .set_mode(ChunkMode::Text);
        let plugin = match chunk.eval::<Value>() {
            Ok(Value::Table(t)) => t,
            Ok(v) => {
                return Err(LoadError::fixed(format!(
                    "the file must return a table, not {}",
                    v.type_name()
                )));
            }
            Err(_) if budget.exceeded.load(Ordering::Relaxed) => {
                return Err(LoadError::fixed("loading: instruction budget exceeded"));
            }
            Err(e) => return Err(LoadError::fixed(e)),
        };
        let caps = Capabilities::read(&plugin).map_err(LoadError::fixed)?;
        let widget = caps::widget_table(&plugin).map_err(LoadError::fixed)?;
        let state = State {
            lua,
            plugin,
            widget,
            host,
            budget,
        };
        if spec.role == Role::Widget || caps.kept() {
            match state.setup(&spec.options) {
                Outcome::Ok(()) => {}
                Outcome::Error(message) | Outcome::Fatal(message) => {
                    return Err(LoadError {
                        message,
                        retry: true,
                    });
                }
            }
        }
        state.host.loaded.store(true, Ordering::Relaxed);
        Ok((state, caps))
    }

    /// Run `f` with a fresh budget; `what` names it in errors.
    fn enter<R>(&self, what: &str, f: impl FnOnce() -> mlua::Result<R>) -> Outcome<R> {
        if let Err(e) = self.budget.reset(&self.lua) {
            return Outcome::Fatal(format!("{what}: {e}"));
        }
        let r = f();
        if self.budget.exceeded.load(Ordering::Relaxed) {
            return Outcome::Fatal(format!(
                "{what}: instruction budget of {} exceeded",
                self.budget.limit
            ));
        }
        match r {
            Ok(v) => Outcome::Ok(v),
            Err(mlua::Error::MemoryError(m)) => Outcome::Fatal(format!("{what}: {m}")),
            Err(e) => Outcome::Error(format!("{what}: {e}")),
        }
    }

    /// The hook `name`, from the widget table or the plugin's.
    fn hook(&self, name: &str) -> Option<Function> {
        [&self.widget, &self.plugin]
            .into_iter()
            .find_map(|t| match t.get::<Value>(name) {
                Ok(Value::Function(f)) => Some(f),
                _ => None,
            })
    }

    fn setup(&self, options: &serde_json::Value) -> Outcome<()> {
        let Some(setup) = self.hook("setup") else {
            return Outcome::Ok(());
        };
        self.enter("setup", || {
            let opts = host::to_lua(&self.lua, options)?;
            setup.call::<()>(opts)
        })
    }

    /// Whether `redraw()` was called since the last time.
    pub fn take_redraw(&self) -> bool {
        self.host.redraw.swap(false, Ordering::Relaxed)
    }

    /// It is being replaced by a new state of its plugin (a reload): its
    /// bus names and objects wait for that one, when it is dropped.
    pub fn linger(&self) {
        self.host.linger.store(true, Ordering::Relaxed);
    }

    /// `label()`: the text, or None for the default.
    pub fn label(&self) -> Outcome<Option<String>> {
        let Some(label) = self.hook("label") else {
            return Outcome::Ok(None);
        };
        self.enter("label", || {
            let text = match label.call::<Value>(())? {
                Value::Nil | Value::Boolean(false) => return Ok(None),
                Value::String(s) => s.to_string_lossy(),
                Value::Integer(i) => i.to_string(),
                Value::Number(n) => n.to_string(),
                v => {
                    return Err(mlua::Error::runtime(format!(
                        "expected a string or nil, got {}",
                        v.type_name()
                    )));
                }
            };
            let text = text.trim();
            Ok((!text.is_empty()).then(|| text.chars().take(MAX_LABEL).collect()))
        })
    }

    /// What `span(s)` set, if it was called.
    pub fn span(&self) -> Option<crate::caps::Spans> {
        *lock(&self.host.span)
    }

    /// `icon(tile)`: the tree, or None for the app's own icon. Its
    /// handlers replace the last icon's.
    pub fn icon(&self, tile: &Tile) -> Outcome<Option<Node>> {
        let Some(icon) = self.hook("icon") else {
            return Outcome::Ok(None);
        };
        self.enter("icon", || {
            let t = self.lua.create_table()?;
            t.set("w", tile.w)?;
            t.set("h", tile.h)?;
            t.set("span", tile.span.name())?;
            t.set("axis", tile.axis.name())?;
            t.set("scale", tile.scale)?;
            t.set("output", tile.output.as_deref())?;
            let v = icon.call::<Value>(t)?;
            let mut builder = Builder::new(&self.lua)?;
            let tree = builder.root(v).map_err(mlua::Error::runtime)?;
            let handlers: Table = self.lua.named_registry_value(HANDLERS)?;
            handlers.set("icon", builder.handlers())?;
            Ok(tree)
        })
    }

    pub fn popup(&self) -> Outcome<Option<Node>> {
        let Some(popup) = self.hook("popup") else {
            return Outcome::Ok(None);
        };
        self.enter("popup", || {
            let mut builder = Builder::new(&self.lua)?;
            let tree = builder
                .root(popup.call::<Value>(())?)
                .map_err(mlua::Error::runtime)?;
            let handlers: Table = self.lua.named_registry_value(HANDLERS)?;
            handlers.set("popup", builder.handlers())?;
            Ok(tree)
        })
    }

    /// `desktop(frame)`: a desktop widget's tree, or None for nothing,
    /// or its items (`ui.items{ ... }`). Its handlers replace the last
    /// tree's or list's for the same output (see `desktop_handlers`);
    /// an item's are kept by its key.
    pub fn desktop(&self, frame: &Frame) -> Outcome<Drawn> {
        let Some(desktop) = self.hook("desktop") else {
            return Outcome::Ok(Drawn::Tree(None));
        };
        self.enter("desktop", || {
            let t = self.frame_table(frame)?;
            let v = desktop.call::<Value>(t)?;
            let handlers: Table = self.lua.named_registry_value(HANDLERS)?;
            let at = desktop_handlers(frame.output.as_deref());
            let listed = format!("{at}#items");
            if let Value::Table(list) = &v
                && is_items(list)
            {
                let (items, kept) = self.desktop_items(list)?;
                let leaving = leaving(list)?;
                handlers.set(at, Value::Nil)?;
                handlers.set(listed, kept)?;
                return Ok(Drawn::Items(items, leaving));
            }
            let mut builder = Builder::new(&self.lua)?;
            let tree = builder.root(v).map_err(mlua::Error::runtime)?;
            handlers.set(at, builder.handlers())?;
            handlers.set(listed, Value::Nil)?;
            Ok(Drawn::Tree(tree.map(Box::new)))
        })
    }

    /// `frame` as the table `desktop(frame)` gets.
    fn frame_table(&self, frame: &Frame) -> mlua::Result<Table> {
        let lua = &self.lua;
        let backdrop = |b: &Option<crate::channel::Backdrop>| -> mlua::Result<Value> {
            let Some(b) = b else {
                return Ok(Value::Nil);
            };
            let t = lua.create_table()?;
            t.set("luminance", b.luminance)?;
            t.set("color", format!("#{:06x}", b.color & 0xffffff))?;
            Ok(Value::Table(t))
        };
        let t = lua.create_table()?;
        t.set("w", frame.w)?;
        t.set("h", frame.h)?;
        t.set("scale", frame.scale)?;
        t.set("output", frame.output.as_deref())?;
        t.set("anchor", frame.anchor.as_str())?;
        t.set("scheme", frame.scheme.as_str())?;
        t.set("backdrop", backdrop(&frame.backdrop)?)?;
        t.set(
            "outputs",
            lua.create_sequence_from(frame.outputs.iter().map(String::as_str))?,
        )?;
        let rect = |r: &[f64]| -> mlua::Result<Table> {
            let t = lua.create_table()?;
            for (name, v) in ["x", "y", "w", "h"].iter().zip(r) {
                t.set(*name, *v)?;
            }
            Ok(t)
        };
        let items = lua.create_table()?;
        for (key, item) in &frame.items {
            let i = lua.create_table()?;
            i.set("output", item.output.as_str())?;
            i.set("scheme", item.scheme.as_str())?;
            i.set("backdrop", backdrop(&item.backdrop)?)?;
            i.set("rect", rect(&item.rect)?)?;
            let [w, h] = item.area;
            let area = lua.create_table()?;
            area.set("w", w)?;
            area.set("h", h)?;
            i.set("area", area)?;
            items.set(key.as_str(), i)?;
        }
        t.set("items", items)?;
        let widgets = lua.create_table()?;
        for (output, rects) in &frame.widgets {
            let list = lua.create_table()?;
            for r in rects {
                list.push(rect(r)?)?;
            }
            widgets.set(output.as_str(), list)?;
        }
        t.set("widgets", widgets)?;
        Ok(t)
    }

    /// The items of a `ui.items{ ... }` list, and their handlers by key.
    /// Errors name the item (`items[3].tree.col[2]...`); past
    /// `MAX_DESKTOP_ITEMS`, the rest are left out with a warning.
    fn desktop_items(&self, list: &Table) -> mlua::Result<(Vec<DesktopItem>, Table)> {
        let e = |s: String| mlua::Error::runtime(s);
        let kept = self.lua.create_table()?;
        let mut items: Vec<DesktopItem> = Vec::new();
        for (i, v) in list.sequence_values::<Value>().enumerate() {
            let n = i + 1;
            let Value::Table(t) = v? else {
                return Err(e(format!("items[{n}]: expected a table")));
            };
            if items.len() == MAX_DESKTOP_ITEMS {
                wl_shell_log::warn!(
                    "plugin {}: more than {MAX_DESKTOP_ITEMS} items; the rest are left out",
                    self.host.plugin
                );
                break;
            }
            let key = match t.raw_get::<Value>("key")? {
                Value::String(s) if !s.as_bytes().is_empty() => s.to_string_lossy(),
                Value::Integer(k) => k.to_string(),
                Value::Nil => return Err(e(format!("items[{n}].key: required"))),
                v => {
                    return Err(e(format!(
                        "items[{n}].key: expected a string, got {}",
                        v.type_name()
                    )));
                }
            };
            if items.iter().any(|o| o.key == key) {
                return Err(e(format!("items[{n}].key: {key:?} is in the list twice")));
            }
            let output = match t.raw_get::<Value>("output")? {
                Value::Nil => None,
                Value::String(s) => Some(s.to_string_lossy()),
                v => {
                    return Err(e(format!(
                        "items[{n}].output: expected a string, got {}",
                        v.type_name()
                    )));
                }
            };
            let fraction = |name: &str| -> mlua::Result<Option<f64>> {
                match t.raw_get::<Value>(name)? {
                    Value::Nil => Ok(None),
                    Value::Integer(v) => Ok(Some((v as f64).clamp(0.0, 1.0))),
                    Value::Number(v) if v.is_finite() => Ok(Some(v.clamp(0.0, 1.0))),
                    v => Err(e(format!(
                        "items[{n}].{name}: expected a number from 0 to 1, got {}",
                        v.type_name()
                    ))),
                }
            };
            let at = match (fraction("x")?, fraction("y")?) {
                (Some(x), Some(y)) => Some((x, y)),
                _ => None,
            };
            let movable = match t.raw_get::<Value>("movable")? {
                Value::Nil => false,
                Value::Boolean(b) => b,
                v => {
                    return Err(e(format!(
                        "items[{n}].movable: expected a boolean, got {}",
                        v.type_name()
                    )));
                }
            };
            let flag = |name: &str| -> mlua::Result<bool> {
                match t.raw_get::<Value>(name)? {
                    Value::Nil => Ok(false),
                    Value::Boolean(b) => Ok(b),
                    v => Err(e(format!(
                        "items[{n}].{name}: expected a boolean, got {}",
                        v.type_name()
                    ))),
                }
            };
            let animate = flag("animate")?;
            let from = match t.raw_get::<Value>("from")? {
                Value::Nil => None,
                v => Some(toward(v, &format!("items[{n}].from"))?),
            };
            let delay = match t.raw_get::<Value>("delay")? {
                Value::Nil => 0,
                Value::Integer(v) => v.clamp(0, MAX_ITEM_DELAY as i64) as u32,
                Value::Number(v) if v.is_finite() => {
                    v.round().clamp(0.0, MAX_ITEM_DELAY as f64) as u32
                }
                v => {
                    return Err(e(format!(
                        "items[{n}].delay: expected milliseconds, got {}",
                        v.type_name()
                    )));
                }
            };
            let parent = match t.raw_get::<Value>("parent")? {
                Value::Nil => None,
                Value::String(s) if !s.as_bytes().is_empty() => Some(s.to_string_lossy()),
                Value::Integer(k) => Some(k.to_string()),
                v => {
                    return Err(e(format!(
                        "items[{n}].parent: expected an item's key, got {}",
                        v.type_name()
                    )));
                }
            };
            let offset = match (t.raw_get::<Value>("at")?, &parent) {
                (Value::Nil, _) => (0.0, 0.0),
                (Value::Table(at), Some(_)) => pair(&at, &format!("items[{n}].at"))?,
                (Value::Table(_), None) => {
                    return Err(e(format!(
                        "items[{n}].at: only with a parent (x and y place an item of its own)"
                    )));
                }
                (v, _) => {
                    return Err(e(format!(
                        "items[{n}].at: expected {{x, y}}, got {}",
                        v.type_name()
                    )));
                }
            };
            let grow = flag("grow")?;
            let target = flag("target")?;
            let behind = flag("behind")?;
            let tree = match t.raw_get::<Value>("tree")? {
                Value::Nil | Value::Boolean(false) => {
                    return Err(e(format!("items[{n}].tree: required")));
                }
                v => {
                    let mut builder = Builder::new(&self.lua)?;
                    let tree = (builder.named(v, &format!("items[{n}].tree"))).map_err(e)?;
                    kept.set(key.as_str(), builder.handlers())?;
                    tree
                }
            };
            if grow {
                if !matches!(from, Some(Toward::Item(_))) {
                    return Err(e(format!(
                        "items[{n}].grow: needs `from` to be an item's key (what it grows from)"
                    )));
                }
                if !matches!(tree.kind, crate::ui::Kind::Box { .. }) {
                    return Err(e(format!(
                        "items[{n}].grow: its tree's root must be a ui.box (got {})",
                        tree.kind.name()
                    )));
                }
            }
            items.push(DesktopItem {
                key,
                output,
                at,
                movable,
                tree: Arc::new(tree),
                animate,
                from,
                delay,
                parent,
                offset,
                grow,
                target,
                behind,
            });
        }
        check_parents(&items).map_err(e)?;
        Ok((items, kept))
    }

    /// The popup opened on the dock on `output` (`on_open(output)`), or
    /// closed (`on_close()`).
    pub fn visibility(&self, open: bool, output: Option<&str>) -> Outcome<()> {
        let name = if open { "on_open" } else { "on_close" };
        let Some(f) = self.hook(name) else {
            return Outcome::Ok(());
        };
        match open {
            true => self.enter(name, || f.call::<()>(output)),
            false => self.enter(name, || f.call::<()>(())),
        }
    }

    /// A standalone widget's item was clicked, or a desktop widget on
    /// `output` outside its nodes' handlers (on its item `item`, if it
    /// has items): `on_click(button, output, item)`.
    pub fn click(&self, button: &str, output: Option<&str>, item: Option<&str>) -> Outcome<()> {
        let Some(f) = self.hook("on_click") else {
            return Outcome::Ok(());
        };
        self.enter("on_click", || f.call::<()>((button, output, item)))
    }

    /// The wheel turned (or a touchpad scrolled) one step over a
    /// standalone widget's item on the dock on `output`, or over a
    /// desktop widget outside its nodes' (on its item `item`):
    /// `on_scroll(dir, output, item)`.
    pub fn scroll(&self, dir: &str, output: Option<&str>, item: Option<&str>) -> Outcome<()> {
        let Some(f) = self.hook("on_scroll") else {
            return Outcome::Ok(());
        };
        self.enter("on_scroll", || f.call::<()>((dir, output, item)))
    }

    /// The user moved the desktop item `key` to (`x`, `y`) on `output`:
    /// `on_move(key, x, y, output)`.
    pub fn moved(&self, key: &str, x: f64, y: f64, output: &str) -> Outcome<()> {
        let Some(f) = self.hook("on_move") else {
            return Outcome::Ok(());
        };
        self.enter("on_move", || f.call::<()>((key, x, y, output)))
    }

    /// A desktop widget became visible or hidden (for the tree drawn for
    /// `output`; None: for every output): `on_visible(on, output)`.
    pub fn visible(&self, on: bool, output: Option<&str>) -> Outcome<()> {
        let Some(f) = self.hook("on_visible") else {
            return Outcome::Ok(());
        };
        self.enter("on_visible", || f.call::<()>((on, output)))
    }

    /// The launcher action `id`'s table.
    fn action(&self, id: &str) -> mlua::Result<Table> {
        let actions: Table = self.plugin.get("actions")?;
        for t in actions.sequence_values::<Table>() {
            let t = t?;
            if t.get::<Option<String>>("id")?.as_deref() == Some(id) {
                return Ok(t);
            }
        }
        Err(mlua::Error::runtime(format!("no action {id:?}")))
    }

    /// The launcher action `action`'s `choices(subject)`: a list of
    /// tables with an `id`, a `name` and an `icon` (nil: none).
    pub fn choices(&self, action: &str, subject: &Subject) -> Outcome<Vec<Choice>> {
        self.enter("choices", || {
            let f: Function = self.action(action)?.get("choices")?;
            let list = match f.call::<Value>(subject.to_lua(&self.lua)?)? {
                Value::Nil => return Ok(Vec::new()),
                Value::Table(t) => t,
                v => {
                    return Err(mlua::Error::runtime(format!(
                        "expected a list of choices, got {}",
                        v.type_name()
                    )));
                }
            };
            let mut choices: Vec<Choice> = Vec::new();
            for (i, v) in list.sequence_values::<Value>().enumerate() {
                let Value::Table(t) = v? else {
                    return Err(mlua::Error::runtime(format!(
                        "choice {}: expected a table",
                        i + 1
                    )));
                };
                let c = Choice::read(&self.lua, &t)
                    .map_err(|e| mlua::Error::runtime(format!("choice {}: {e}", i + 1)))?;
                // The first of an id counts.
                if !choices.iter().any(|o| o.id == c.id) {
                    choices.push(c);
                }
                if choices.len() == MAX_CHOICES {
                    break;
                }
            }
            Ok(choices)
        })
    }

    /// The launcher action `action`'s `run(subject, choice)`.
    pub fn run(&self, action: &str, subject: &Subject, choice: Option<&Choice>) -> Outcome<()> {
        self.enter("run", || {
            let f: Function = self.action(action)?.get("run")?;
            let choice = match choice {
                Some(c) => c.to_lua(&self.lua)?,
                None => Value::Nil,
            };
            f.call::<()>((subject.to_lua(&self.lua)?, choice))
        })
    }

    /// The launcher source `id`'s table.
    fn source(&self, id: &str) -> mlua::Result<Table> {
        let sources: Table = self.plugin.get("sources")?;
        for t in sources.sequence_values::<Table>() {
            let t = t?;
            if t.get::<Option<String>>("id")?.as_deref() == Some(id) {
                return Ok(t);
            }
        }
        Err(mlua::Error::runtime(format!("no source {id:?}")))
    }

    /// The source `source`'s `items()`: the list of its items.
    pub fn items(&self, source: &str) -> Outcome<Vec<Item>> {
        self.enter("items", || {
            let f: Function = self.source(source)?.get("items")?;
            let v = f.call::<Value>(())?;
            Item::list(&self.lua, v, MAX_ITEMS).map_err(mlua::Error::runtime)
        })
    }

    /// The source `source`'s `search(query, emit)` for the query of
    /// `generation`. Each `emit(items)` (during the call or later, from a
    /// timer or a process) is an [`Event::Emit`](crate::Event::Emit); a
    /// list `search` returns is emitted too.
    pub fn search(&self, source: &str, query: &str, generation: u64) -> Outcome<()> {
        self.enter("search", || {
            let f: Function = self.source(source)?.get("search")?;
            let id = source.to_string();
            let emit = self.lua.create_function(move |lua, v: Value| {
                let items = Item::list(lua, v, MAX_RESULTS)
                    .map_err(|e| mlua::Error::runtime(format!("emit: {e}")))?;
                let host = host(lua)?;
                host.link.emit(crate::Event::Emit {
                    instance: host.instance.clone(),
                    source: id.clone(),
                    generation,
                    items,
                });
                Ok(())
            })?;
            match f.call::<Value>((query, emit.clone()))? {
                v @ Value::Table(_) => emit.call::<()>(v),
                _ => Ok(()),
            }
        })
    }

    /// The source `source`'s `run(item)`.
    pub fn open(&self, source: &str, item: &Item) -> Outcome<()> {
        self.enter("run", || {
            let f: Function = self.source(source)?.get("run")?;
            f.call::<()>(item.to_lua(&self.lua)?)
        })
    }

    pub fn interaction(
        &self,
        key: &str,
        event: crate::channel::PopupEvent,
        activation: Option<crate::channel::Activation>,
    ) -> Outcome<()> {
        self.handle("popup", None, key, event, activation)
    }

    /// Node `key` of the desktop tree drawn for `output` (None: the one
    /// for every output), or of its item `item`'s tree, heard `event`.
    pub fn desktop_interaction(
        &self,
        output: Option<&str>,
        item: Option<&str>,
        key: &str,
        event: crate::channel::PopupEvent,
        activation: Option<crate::channel::Activation>,
    ) -> Outcome<()> {
        match item {
            Some(item) => {
                let listed = format!("{}#items", desktop_handlers(output));
                self.handle(&listed, Some(item), key, event, activation)
            }
            None => self.handle(&desktop_handlers(output), None, key, event, activation),
        }
    }

    /// Node `key` of the tree last shown at `handlers` (`popup`, or a
    /// banner's or an area's; with `item`, that item's in the list
    /// there) heard `event`: its handler.
    fn handle(
        &self,
        handlers: &str,
        item: Option<&str>,
        key: &str,
        event: crate::channel::PopupEvent,
        activation: Option<crate::channel::Activation>,
    ) -> Outcome<()> {
        use crate::channel::PopupEvent::*;
        let name = match event {
            Click => "on_click",
            Commit(_) => "on_commit",
            Link(_) => "on_link",
            Swipe(_) => "swipe",
            Scroll(_) => "on_scroll",
            Submit(_) => "on_submit",
            Toggle(_) | Change(_) | Text(_) => "on_change",
            Flip(_) => "on_flip",
            DragDone(_) => "on_drag_done",
            Page(_) => "on_page",
        };
        self.enter(name, || {
            let all: Table = self.lua.named_registry_value(HANDLERS)?;
            let Some(mut tree) = all.get::<Option<Table>>(handlers)? else {
                return Ok(());
            };
            if let Some(item) = item {
                let Some(own) = tree.get::<Option<Table>>(item)? else {
                    return Ok(());
                };
                tree = own;
            }
            let Some(node) = tree.get::<Option<Table>>(key)? else {
                return Ok(());
            };
            let Some(f) = node.get::<Option<Function>>(name)? else {
                return Ok(());
            };
            if let Some(activation) = activation {
                self.lua.set_app_data(activation);
            }
            let result = match event {
                Click => f.call::<()>(()),
                Toggle(v) => f.call::<()>(v),
                Change(v) | Commit(v) => f.call::<()>(v),
                Link(url) => f.call::<()>(url.as_ref()),
                Swipe(dir) | Scroll(dir) => f.call::<()>(dir.name()),
                Text(s) | Submit(s) => f.call::<()>(s.as_ref()),
                Flip(back) => f.call::<()>(back),
                DragDone(action) => f.call::<()>(action),
                Page(n) => f.call::<()>(n),
            };
            self.lua.remove_app_data::<crate::channel::Activation>();
            result
        })
    }

    /// The set of the open banners' or areas' keys.
    fn open_views(&self, view: &View) -> &Mutex<BTreeSet<String>> {
        match view {
            View::Banner(_) | View::LeftBanner(_) | View::RightBanner(_) => &self.host.banners,
            View::Area(_) => &self.host.areas,
        }
    }

    /// A banner's or an area's tree: `banner(key, ctx)` or `area(key)`; None
    /// without the hook, or once it is closed. Its handlers replace the
    /// last tree's of the same.
    pub fn tree(&self, view: &View) -> Outcome<Option<Node>> {
        let Some(f) = self.hook(view.kind()) else {
            return Outcome::Ok(None);
        };
        if !lock(self.open_views(view)).contains(view.key()) {
            return Outcome::Ok(None);
        }
        self.enter(view.kind(), || {
            let mut builder = Builder::new(&self.lua)?;
            let value = match view {
                View::Area(key) => f.call::<Value>(key.as_str())?,
                _ => {
                    let position = match view {
                        View::LeftBanner(_) => "left",
                        View::RightBanner(_) => "right",
                        _ => "bottom",
                    };
                    let ctx = self.lua.create_table()?;
                    ctx.set("position", position)?;
                    ctx.set("vertical", position != "bottom")?;
                    f.call::<Value>((view.key(), ctx))?
                }
            };
            let tree = builder.root(value).map_err(mlua::Error::runtime)?;
            let handlers: Table = self.lua.named_registry_value(HANDLERS)?;
            handlers.set(view.handlers(), builder.handlers())?;
            Ok(tree)
        })
    }

    /// Node `key` of a banner's or an area's tree heard `event`.
    pub fn view_interaction(
        &self,
        view: &View,
        key: &str,
        event: crate::channel::PopupEvent,
        activation: Option<crate::channel::Activation>,
    ) -> Outcome<()> {
        self.handle(&view.handlers(), None, key, event, activation)
    }

    /// A banner or an area closed by itself: it is no longer open, and
    /// its `on_banner_closed(key, why)` or `on_area_closed(key, why)`
    /// hears it. Nothing if the plugin closed it first.
    pub fn closed(&self, view: &View, why: &str) -> Outcome<()> {
        if !lock(self.open_views(view)).remove(view.key()) {
            return Outcome::Ok(());
        }
        let forget = (|| -> mlua::Result<()> {
            let handlers: Table = self.lua.named_registry_value(HANDLERS)?;
            if let View::Area(_) = view {
                handlers.set(view.handlers(), Value::Nil)
            } else {
                for banner in [View::Banner, View::LeftBanner, View::RightBanner] {
                    handlers.set(banner(view.key().into()).handlers(), Value::Nil)?;
                }
                Ok(())
            }
        })();
        if let Err(e) = forget {
            return Outcome::Error(format!("{}: {e}", view.closed_hook()));
        }
        match self.hook(view.closed_hook()) {
            Some(f) => self.enter(view.closed_hook(), || f.call::<()>((view.key(), why))),
            None => Outcome::Ok(()),
        }
    }

    /// Timer `id`, due at `due`, fired.
    pub fn timer(&self, id: u64, due: Instant) -> Outcome<()> {
        let found = (|| -> mlua::Result<Option<Function>> {
            let timers: Table = self.lua.named_registry_value(TIMERS)?;
            let Some(entry) = timers.get::<Option<Table>>(id)? else {
                return Ok(None);
            };
            match entry.get::<Option<u64>>("every")? {
                Some(ms) => {
                    let next = (due + Duration::from_millis(ms)).max(Instant::now());
                    let epoch = self.host.epoch;
                    (self.host.link).at(
                        next,
                        Job::Timer {
                            epoch,
                            id,
                            due: next,
                        },
                    );
                }
                None => timers.set(id, Value::Nil)?,
            }
            entry.get("fn")
        })();
        match found {
            Ok(Some(f)) => self.enter("timer", || f.call::<()>(())),
            Ok(None) => Outcome::Ok(()),
            Err(e) => Outcome::Error(format!("timer: {e}")),
        }
    }

    /// The callbacks of process `proc`.
    fn proc_entry(&self, proc: u64) -> mlua::Result<Option<Table>> {
        let procs: Table = self.lua.named_registry_value(PROCS)?;
        procs.get(proc)
    }

    /// A line from process `proc`'s output.
    pub fn line(&self, proc: u64, line: String) -> Outcome<()> {
        match self.proc_entry(proc).and_then(|e| match e {
            Some(e) => e.get::<Option<Function>>("on_line"),
            None => Ok(None),
        }) {
            Ok(Some(f)) => self.enter("on_line", || f.call::<()>(line)),
            Ok(None) => Outcome::Ok(()),
            Err(e) => Outcome::Error(format!("on_line: {e}")),
        }
    }

    /// Process `proc` exited (None: by a signal).
    pub fn exit(&self, proc: u64, code: Option<i32>) -> Outcome<()> {
        lock(&self.host.procs).remove(&proc);
        let found = (|| -> mlua::Result<Option<Function>> {
            let procs: Table = self.lua.named_registry_value(PROCS)?;
            let Some(entry) = procs.get::<Option<Table>>(proc)? else {
                return Ok(None);
            };
            procs.set(proc, Value::Nil)?;
            entry.get("on_exit")
        })();
        match found {
            Ok(Some(f)) => self.enter("on_exit", || f.call::<()>(code)),
            Ok(None) => Outcome::Ok(()),
            Err(e) => Outcome::Error(format!("on_exit: {e}")),
        }
    }

    /// The dock knows the app by other names now: `shell.app` changes (in
    /// place, so tables kept from it see the change), `on_app()` hears
    /// of it, and the plugin redraws.
    pub fn set_app(&self, app: &AppInfo) -> Outcome<()> {
        let set = (|| {
            let ns = host::namespace(&self.lua)?;
            let Value::Table(new) = app_table(&self.lua, Some(app))? else {
                return Ok(());
            };
            match ns.get::<Value>("app")? {
                Value::Table(old) => {
                    for key in ["id", "desktop", "wm_class", "name"] {
                        old.set(key, new.get::<Value>(key)?)?;
                    }
                    Ok(())
                }
                _ => ns.set("app", new),
            }
        })();
        if let Err(e) = set {
            return Outcome::Error(format!("app: {e}"));
        }
        self.host.redraw.store(true, Ordering::Relaxed);
        match self.hook("on_app") {
            Some(f) => self.enter("on_app", || f.call::<()>(())),
            None => Outcome::Ok(()),
        }
    }

    /// Something from D-Bus for callback `id`.
    pub fn bus(&self, id: u64, event: crate::dbus::BusEvent) -> Outcome<()> {
        let found = (|| -> mlua::Result<Option<Table>> {
            let callbacks: Table = self.lua.named_registry_value(BUS)?;
            let entry = callbacks.get::<Option<Table>>(id)?;
            // A call is answered once.
            if matches!(event, crate::dbus::BusEvent::Reply(_)) {
                callbacks.set(id, Value::Nil)?;
            }
            Ok(entry)
        })();
        match found {
            Ok(Some(entry)) => {
                self.enter("dbus", || crate::dbus::deliver(&self.lua, &entry, event))
            }
            Ok(None) => Outcome::Ok(()),
            Err(e) => Outcome::Error(format!("dbus: {e}")),
        }
    }

    /// Watch `id` saw `paths` change.
    pub fn watch(&self, id: u64, paths: Vec<String>) -> Outcome<()> {
        let found = (|| -> mlua::Result<Option<Function>> {
            let callbacks: Table = self.lua.named_registry_value(WATCHES)?;
            callbacks.get(id)
        })();
        match found {
            Ok(Some(f)) => self.enter("watch", || {
                let paths = self.lua.create_sequence_from(paths)?;
                f.call::<()>(paths)
            }),
            Ok(None) => Outcome::Ok(()),
            Err(e) => Outcome::Error(format!("watch: {e}")),
        }
    }

    /// The message `msg`, which came with the request `id`: its
    /// `on_message(msg, reply)`, with a `reply` for an ask. An ask the
    /// plugin can't take (no hook, or the hook failed) is answered "no
    /// answer"; else it stays open until the plugin replies.
    pub fn message(&self, id: RequestId, msg: &Message) -> Outcome<()> {
        let Some(f) = self.hook("on_message") else {
            if msg.ask {
                self.host.unanswered(id.0, None);
            }
            return Outcome::Ok(());
        };
        if msg.ask {
            lock(&self.host.asks).insert(id.0);
        }
        let hops = msg.hops.saturating_add(1);
        self.host.hops.store(hops, Ordering::Relaxed);
        let outcome = self.enter("on_message", || {
            let table = crate::messages::table(&self.lua, msg)?;
            let reply = match msg.ask {
                true => crate::messages::reply(&self.lua, id.0)?,
                false => Value::Nil,
            };
            f.call::<()>((table, reply))
        });
        self.host.hops.store(0, Ordering::Relaxed);
        if msg.ask && !matches!(outcome, Outcome::Ok(())) {
            self.host.answer(id.0, None);
        }
        outcome
    }

    /// The asker of the ask `id` went away: `on_cancel(id)`, unless the
    /// plugin answered it.
    pub fn cancel(&self, id: RequestId) -> Outcome<()> {
        if !lock(&self.host.asks).remove(&id.0) {
            return Outcome::Ok(());
        }
        match self.hook("on_cancel") {
            Some(f) => self.enter("on_cancel", || f.call::<()>(id.0)),
            None => Outcome::Ok(()),
        }
    }

    /// The plugin's own ask `ask` has its reply (Err: none, and why):
    /// its callback gets `(out, nil)` or `(nil, why)`.
    pub fn replied(&self, ask: u64, reply: Result<MessageReply, String>) -> Outcome<()> {
        let found = (|| -> mlua::Result<Option<Function>> {
            let asks: Table = self.lua.named_registry_value(crate::messages::ASKS)?;
            let f = asks.get::<Option<Function>>(ask)?;
            asks.set(ask, Value::Nil)?;
            Ok(f)
        })();
        match found {
            Ok(Some(f)) => self.enter("ask", || match reply {
                Ok(r) => f.call::<()>((host::to_lua(&self.lua, &r.out)?, Value::Nil)),
                Err(why) => f.call::<()>((Value::Nil, why)),
            }),
            Ok(None) => Outcome::Ok(()),
            Err(e) => Outcome::Error(format!("ask: {e}")),
        }
    }
}
