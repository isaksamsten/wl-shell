//! `shell.ui`: the constructors a plugin builds trees with, and turning
//! what a hook returns into a [`Node`] (wl-shell-render's UI tree).
//!
//! A constructor takes a table of props with the children (or a text's
//! string) at its positions, and marks it with its kind; nothing is
//! checked until the hook returns. Then the tree is read into plain data:
//! props are validated (an error names the node, `col[2].text: ...`),
//! `nil` children are skipped (`cond and ui.x{} or nil`), a canvas's
//! `draw(c)` is run to record its commands, and handlers (`on_click`,
//! `on_change`, `on_commit`, `on_submit`) are kept in the state's
//! registry by the node's key (given, or its path), so only keys leave
//! the thread.
//!
//! `shell.theme` holds the theme's color names (`shell.theme.accent ==
//! 'accent'`): colors are resolved when the tree is painted, so a theme
//! change needs no new tree.

use std::sync::Arc;

use mlua::{AnyUserData, Function, Lua, Table, UserData, UserDataMethods, Value};
use wl_shell_render::image::Image;
use wl_shell_render::ui::canvas::MAX_COMMANDS;
/// The tree and everything in it, from wl-shell-render.
pub use wl_shell_render::ui::*;

/// The constructors, by kind.
pub const KINDS: [&str; 21] = [
    "col", "row", "grid", "stack", "box", "scroll", "spacer", "divider", "text", "icon",
    "app_icon", "image", "canvas", "button", "slider", "toggle", "progress", "code", "time",
    "input", "flip",
];

/// The most nodes a tree may have, and how deep it may be.
const MAX_NODES: usize = 5000;
const MAX_DEPTH: usize = 64;
/// The longest text kept.
const MAX_TEXT: usize = 10_000;
/// The most commands an animated canvas's frames have in all.
const MAX_FRAME_COMMANDS: usize = 4 * MAX_COMMANDS;

/// A decoded D-Bus image, shared by every tree that shows it.
pub(crate) struct Pixels(pub Arc<Image>);
impl UserData for Pixels {}

/// The largest side `ui.argb` takes.
const MAX_ARGB_SIDE: i64 = 1024;

/// `ui.argb(pixmaps, size)`: a StatusNotifierItem's `IconPixmap` (a list
/// of `{ w, h, bytes }`, ARGB32 in network byte order, or one of them)
/// as an image handle, of the smallest that is at least `size` pixels on
/// its longer side, else the biggest. `nil` if no entry is a sound image:
/// what comes from the bus never raises, only a bad argument does.
fn argb(lua: &Lua, (list, size): (Table, Option<f64>)) -> mlua::Result<Option<AnyUserData>> {
    let entry = |t: &Table| -> Option<(i64, i64, mlua::LuaString)> {
        let w = match t.raw_get::<Value>(1).ok()? {
            Value::Integer(w) => w,
            Value::Number(n) if n.fract() == 0.0 => n as i64,
            _ => return None,
        };
        let h = match t.raw_get::<Value>(2).ok()? {
            Value::Integer(h) => h,
            Value::Number(n) if n.fract() == 0.0 => n as i64,
            _ => return None,
        };
        let Value::String(bytes) = t.raw_get::<Value>(3).ok()? else {
            return None;
        };
        let sides = 1..=MAX_ARGB_SIDE;
        (sides.contains(&w) && sides.contains(&h) && bytes.as_bytes().len() as i64 == w * h * 4)
            .then_some((w, h, bytes))
    };
    // One pixmap, or a list of them.
    let mut found = Vec::new();
    if matches!(list.raw_get::<Value>(1)?, Value::Table(_)) {
        for v in list.sequence_values::<Value>() {
            if let Ok(Value::Table(t)) = v
                && let Some(e) = entry(&t)
            {
                found.push(e);
            }
        }
    } else if let Some(e) = entry(&list) {
        found.push(e);
    }
    let side = |e: &(i64, i64, mlua::LuaString)| e.0.max(e.1);
    let want = size.filter(|s| s.is_finite()).unwrap_or(f64::INFINITY);
    let best = (found.iter())
        .filter(|e| side(e) as f64 >= want)
        .min_by_key(|e| side(e))
        .or_else(|| found.iter().max_by_key(|e| side(e)));
    let Some((w, h, bytes)) = best else {
        return Ok(None);
    };
    // A R G B to R G B A.
    let rgba = (bytes.as_bytes().as_chunks::<4>().0.iter())
        .flat_map(|[a, r, g, b]| [*r, *g, *b, *a])
        .collect::<Vec<u8>>();
    let (w, h) = (*w as i32, *h as i32);
    match Image::from_pixels((w, h, w * 4, true, 8, 4), rgba.into_iter()) {
        Some(img) => lua.create_userdata(Pixels(Arc::new(img))).map(Some),
        None => Ok(None),
    }
}

/// Add `ns.ui` and `ns.theme`.
pub(crate) fn install(lua: &Lua, ns: &Table) -> mlua::Result<()> {
    let ui = lua.create_table()?;
    let kinds = lua.create_sequence_from(KINDS)?;
    lua.load(
        r#"
        local ui, kinds = ...
        local setmetatable, type = setmetatable, type
        for _, k in ipairs(kinds) do
          local mt = { __ui = k }
          ui[k] = function(t)
            if t == nil then t = {}
            elseif type(t) ~= 'table' then t = { t } end
            return setmetatable(t, mt)
          end
        end
        -- A desktop widget's items: a marked list, with its options.
        local items = { __ui_items = true }
        ui.items = function(t, opts)
          if t == nil then t = {}
          elseif type(t) ~= 'table' then error('ui.items: expected a list of items', 2) end
          if opts == nil then return setmetatable(t, items) end
          if type(opts) ~= 'table' then error('ui.items: expected a table of options', 2) end
          return setmetatable(t, { __ui_items = true, __ui_opts = opts })
        end
        "#,
    )
    .set_name("=ui")
    .call::<()>((ui.clone(), kinds))?;
    ns.set("ui", ui.clone())?;
    ui.set("argb", lua.create_function(argb)?)?;
    let theme = lua.create_table()?;
    for (name, _) in ThemeColor::ALL {
        theme.set(name, name)?;
    }
    ns.set("theme", theme)?;
    Ok(())
}

/// Reads a tree, keeping its handlers.
pub(crate) struct Builder<'a> {
    lua: &'a Lua,
    /// Handlers by node key: `{ on_click = fn, ... }`.
    handlers: Table,
    nodes: usize,
    /// How many tracked nodes (`Node::tracked`) and flips the node being
    /// read is in.
    tracked: usize,
    flips: usize,
}

type R<T> = Result<T, String>;

fn num(v: &Value) -> Option<f64> {
    match v {
        Value::Integer(i) => Some(*i as f64),
        Value::Number(n) if n.is_finite() => Some(*n),
        _ => None,
    }
}

/// Reading props off one node's table, with errors naming them.
struct Props<'t> {
    t: &'t Table,
    path: &'t str,
}

impl Props<'_> {
    fn err(&self, key: &str, what: &str) -> String {
        format!("{}.{key}: {what}", self.path)
    }

    fn get(&self, key: &str) -> R<Value> {
        self.t
            .raw_get(key)
            .map_err(|e| self.err(key, &e.to_string()))
    }

    fn num(&self, key: &str) -> R<Option<f64>> {
        match self.get(key)? {
            Value::Nil => Ok(None),
            v => num(&v)
                .map(Some)
                .ok_or_else(|| self.err(key, &format!("expected a number, got {}", v.type_name()))),
        }
    }

    fn f32(&self, key: &str) -> R<Option<f32>> {
        Ok(self.num(key)?.map(|v| v as f32))
    }

    fn bool(&self, key: &str) -> R<Option<bool>> {
        match self.get(key)? {
            Value::Nil => Ok(None),
            Value::Boolean(b) => Ok(Some(b)),
            v => Err(self.err(key, &format!("expected a boolean, got {}", v.type_name()))),
        }
    }

    fn string(&self, key: &str) -> R<Option<String>> {
        string(&self.get(key)?).map_err(|e| self.err(key, &e))
    }

    fn color(&self, key: &str) -> R<Option<Color>> {
        match self.string(key)? {
            None => Ok(None),
            Some(s) => Color::parse(&s).map(Some).map_err(|e| self.err(key, &e)),
        }
    }

    /// `shadow = true` (a soft dark one), or `{ color = "#rrggbbaa",
    /// blur = px, offset = { x, y } }`, any of them left out for the
    /// default's.
    fn shadow(&self, key: &str) -> R<Option<IconShadow>> {
        const DEFAULT: IconShadow = IconShadow {
            color: 0x00000066,
            softness: 3,
            offset: (0, 1),
        };
        match self.get(key)? {
            Value::Nil | Value::Boolean(false) => Ok(None),
            Value::Boolean(true) => Ok(Some(DEFAULT)),
            Value::Table(t) => {
                let path = format!("{}.{key}", self.path);
                let p = Props { t: &t, path: &path };
                let color = match p.color("color")? {
                    None => DEFAULT.color,
                    Some(Color::Rgba(c)) => c,
                    Some(Color::Theme(_)) => {
                        return Err(p.err("color", "expected a color, not a theme's"));
                    }
                };
                let offset = match p.get("offset")? {
                    Value::Nil => DEFAULT.offset,
                    Value::Table(o) => {
                        let at = |i: usize| -> R<i32> {
                            let v: Value =
                                o.raw_get(i).map_err(|e| p.err("offset", &e.to_string()))?;
                            num(&v)
                                .map(|n| n.round().clamp(-50.0, 50.0) as i32)
                                .ok_or_else(|| p.err("offset", "expected { x, y }"))
                        };
                        (at(1)?, at(2)?)
                    }
                    _ => return Err(p.err("offset", "expected { x, y }")),
                };
                Ok(Some(IconShadow {
                    color,
                    softness: p
                        .num("blur")?
                        .map_or(DEFAULT.softness, |b| b.clamp(0.0, 50.0).round() as u32),
                    offset,
                }))
            }
            _ => Err(self.err(key, "expected true or a table")),
        }
    }

    /// One of `names`, by name.
    fn pick<T: Copy>(&self, key: &str, names: &[(&str, T)]) -> R<Option<T>> {
        match self.string(key)? {
            None => Ok(None),
            Some(s) => (names.iter())
                .find(|(n, _)| *n == s)
                .map(|(_, v)| Some(*v))
                .ok_or_else(|| {
                    let all: Vec<&str> = names.iter().map(|(n, _)| *n).collect();
                    self.err(key, &format!("{s:?} is not one of {}", all.join(", ")))
                }),
        }
    }

    /// A number (pixels) or a string like `"50%"`.
    fn length(&self, key: &str) -> R<Option<Length>> {
        match self.get(key)? {
            Value::Nil => Ok(None),
            Value::String(s) => {
                let s = s.to_string_lossy();
                (s.trim().strip_suffix('%'))
                    .and_then(|p| p.trim().parse::<f32>().ok())
                    .filter(|p| p.is_finite())
                    .map(|p| Some(Length::Percent(p)))
                    .ok_or_else(|| self.err(key, &format!("{s:?} is not a size")))
            }
            v => num(&v)
                .map(|v| Some(Length::Px(v.max(0.0) as f32)))
                .ok_or_else(|| self.err(key, "expected a number or a percentage")),
        }
    }

    /// `8`, `{ 4, 8 }` (vertical, horizontal), `{ 1, 2, 3, 4 }` (top,
    /// right, bottom, left), or `{ top = 1, ... }`.
    fn edges(&self, key: &str) -> R<Option<Edges>> {
        match self.get(key)? {
            Value::Nil => Ok(None),
            Value::Table(t) => {
                let at = |v: mlua::Result<Value>| -> R<f32> {
                    match v.map_err(|e| e.to_string())? {
                        Value::Nil => Ok(0.0),
                        v => num(&v)
                            .map(|v| v as f32)
                            .ok_or_else(|| self.err(key, "expected numbers")),
                    }
                };
                let i = |n: i64| at(t.raw_get::<Value>(n));
                let s = |n: &str| at(t.raw_get::<Value>(n));
                Ok(Some(match t.raw_len() {
                    0 => Edges {
                        top: s("top")?,
                        right: s("right")?,
                        bottom: s("bottom")?,
                        left: s("left")?,
                    },
                    1 => Edges::all(i(1)?),
                    2 | 3 => Edges::sym(i(1)?, i(2)?),
                    _ => Edges {
                        top: i(1)?,
                        right: i(2)?,
                        bottom: i(3)?,
                        left: i(4)?,
                    },
                }))
            }
            v => num(&v)
                .map(|v| Some(Edges::all(v as f32)))
                .ok_or_else(|| self.err(key, "expected a number or a table")),
        }
    }
}

fn string(v: &Value) -> Result<Option<String>, String> {
    match v {
        Value::Nil => Ok(None),
        Value::String(s) => Ok(Some(s.to_string_lossy())),
        Value::Integer(i) => Ok(Some(i.to_string())),
        Value::Number(n) => Ok(Some(n.to_string())),
        v => Err(format!("expected a string, got {}", v.type_name())),
    }
}

const ALIGNS: [(&str, Align); 4] = [
    ("start", Align::Start),
    ("center", Align::Center),
    ("end", Align::End),
    ("stretch", Align::Stretch),
];

const JUSTIFIES: [(&str, Justify); 6] = [
    ("start", Justify::Start),
    ("center", Justify::Center),
    ("end", Justify::End),
    ("between", Justify::Between),
    ("around", Justify::Around),
    ("evenly", Justify::Evenly),
];

const PLACES: [(&str, (Align, Align)); 10] = [
    ("center", (Align::Center, Align::Center)),
    ("stretch", (Align::Stretch, Align::Stretch)),
    ("top", (Align::Center, Align::Start)),
    ("bottom", (Align::Center, Align::End)),
    ("left", (Align::Start, Align::Center)),
    ("right", (Align::End, Align::Center)),
    ("top-left", (Align::Start, Align::Start)),
    ("top-right", (Align::End, Align::Start)),
    ("bottom-left", (Align::Start, Align::End)),
    ("bottom-right", (Align::End, Align::End)),
];

const TEXT_ALIGNS: [(&str, TextAlign); 5] = [
    ("start", TextAlign::Start),
    ("left", TextAlign::Start),
    ("center", TextAlign::Center),
    ("end", TextAlign::End),
    ("right", TextAlign::End),
];

const CAPS: [(&str, Cap); 3] = [
    ("butt", Cap::Butt),
    ("round", Cap::Round),
    ("square", Cap::Square),
];

/// The look props of `p`.
fn look(p: &Props) -> R<Look> {
    let border = match p.get("border")? {
        Value::Nil => None,
        Value::Table(t) => {
            let b = Props {
                t: &t,
                path: p.path,
            };
            Some(Border {
                width: b.f32("width")?.unwrap_or(1.0),
                color: b
                    .color("color")?
                    .unwrap_or(Color::Theme(ThemeColor::Border)),
            })
        }
        v => match num(&v) {
            Some(w) => Some(Border {
                width: w as f32,
                color: Color::Theme(ThemeColor::Border),
            }),
            None => Some(Border {
                width: 1.0,
                color: p
                    .color("border")?
                    .unwrap_or(Color::Theme(ThemeColor::Border)),
            }),
        },
    };
    Ok(Look {
        background: p.color("background")?,
        radius: p.f32("radius")?,
        border,
        opacity: p.f32("opacity")?.map(|o| o.clamp(0.0, 1.0)),
    })
}

/// `live = { rate = 1, at = t }`.
fn live(p: &Props) -> R<Option<Live>> {
    match p.get("live")? {
        Value::Nil | Value::Boolean(false) => Ok(None),
        Value::Table(t) => {
            let l = Props {
                t: &t,
                path: p.path,
            };
            Ok(Some(Live {
                rate: l.num("rate")?.unwrap_or(1.0),
                at: l.num("at")?.unwrap_or(0.0),
            }))
        }
        _ => Err(p.err("live", "expected a table with `rate` and `at`")),
    }
}

impl<'a> Builder<'a> {
    pub fn new(lua: &'a Lua) -> mlua::Result<Self> {
        Ok(Builder {
            lua,
            handlers: lua.create_table()?,
            nodes: 0,
            tracked: 0,
            flips: 0,
        })
    }

    /// The handlers kept while building.
    pub fn handlers(self) -> Table {
        self.handlers
    }

    /// The tree `v` (None for `nil`).
    pub fn root(&mut self, v: Value) -> R<Option<Node>> {
        match v {
            Value::Nil | Value::Boolean(false) => Ok(None),
            v => self.node(v, "root", "1", 0).map(Some),
        }
    }

    /// The tree `v`, its errors under `name` (`items[3].tree`).
    pub fn named(&mut self, v: Value, name: &str) -> R<Node> {
        self.node(v, name, "1", 0)
    }

    fn node(&mut self, v: Value, name: &str, at: &str, depth: usize) -> R<Node> {
        let Value::Table(t) = v else {
            return Err(format!(
                "{name}: expected a node (from shell.ui), got {}",
                v.type_name()
            ));
        };
        let kind: Option<String> = t
            .metatable()
            .and_then(|m| m.raw_get::<Option<String>>("__ui").ok().flatten());
        let Some(kind) = kind else {
            return Err(format!(
                "{name}: expected a node (from shell.ui), got a table"
            ));
        };
        self.nodes += 1;
        if self.nodes > MAX_NODES {
            return Err(format!("the tree has more than {MAX_NODES} nodes"));
        }
        if depth > MAX_DEPTH {
            return Err(format!("the tree is deeper than {MAX_DEPTH}"));
        }
        let path = match name {
            "root" => kind.clone(),
            _ => format!("{name}.{kind}"),
        };
        let p = Props { t: &t, path: &path };
        // Leaves take their string at [1]; the others their children.
        let positional_text = matches!(kind.as_str(), "text" | "icon" | "code" | "time");
        let mut node = Node::new(self.kind(&kind, &p)?);
        let l = &mut node.layout;
        l.width = p.length("width")?;
        l.height = p.length("height")?;
        l.min_width = p.length("min_width")?;
        l.min_height = p.length("min_height")?;
        l.max_width = p.length("max_width")?;
        l.max_height = p.length("max_height")?;
        l.grow = match p.get("grow")? {
            Value::Boolean(true) => 1.0,
            _ => p.f32("grow").unwrap_or(None).unwrap_or(0.0).max(0.0),
        };
        l.gap = p.f32("gap")?;
        l.row_gap = p.f32("row_gap")?;
        l.padding = p.edges("padding")?;
        if !matches!(kind.as_str(), "stack" | "text") {
            l.align = p.pick("align", &ALIGNS)?;
        }
        l.justify = p.pick("justify", &JUSTIFIES)?;
        node.look = look(&p)?;
        node.hover = match p.get("hover")? {
            Value::Nil => None,
            Value::Table(h) => Some(look(&Props {
                t: &h,
                path: &format!("{path}.hover"),
            })?),
            // A canvas's `hover = v`: where its value goes while hovered.
            v if kind == "canvas" && num(&v).is_some() => None,
            _ => return Err(p.err("hover", "expected a table of props")),
        };
        node.key = match p.get("key")? {
            Value::Nil => None,
            v => Some(
                string(&v)
                    .map_err(|e| p.err("key", &e))?
                    .unwrap_or_default(),
            ),
        };
        node.reveal = p.bool("reveal")?.unwrap_or(false);
        node.shown = (p.pick(
            "shown",
            &[("always", Shown::Always), ("hover", Shown::Hover)],
        )?)
        .unwrap_or_default();
        if node.shown == Shown::Hover && self.tracked == 0 {
            return Err(p.err(
                "shown",
                "'hover' needs a keyed ancestor with a handler or hover",
            ));
        }
        node.flip = p.bool("flip")?;
        if node.flip.is_some() {
            if kind != "button" {
                return Err(p.err("flip", "only a button has it"));
            }
            if self.flips == 0 {
                return Err(p.err("flip", "needs a ui.flip around the button"));
            }
        }
        // A sideways snapping scroll area's pages: `dots` (true, or a
        // color) and `on_page`.
        let pages = matches!(
            node.kind,
            Kind::Scroll {
                snap: true,
                horizontal: true
            }
        );
        node.dots = match p.get("dots")? {
            Value::Nil | Value::Boolean(false) => None,
            _ if !pages => {
                return Err(p.err(
                    "dots",
                    "only a ui.scroll with horizontal = true and snap = true has it",
                ));
            }
            Value::Boolean(true) => Some(None),
            Value::String(_) => Some(p.color("dots")?),
            v => {
                return Err(p.err(
                    "dots",
                    &format!("expected true or a color, got {}", v.type_name()),
                ));
            }
        };
        // A scroll area's offset to show: where it starts, and goes again
        // when asked for another.
        node.offset = p.f32("offset")?.filter(|v| v.is_finite());
        if node.offset.is_some() && !matches!(node.kind, Kind::Scroll { .. }) {
            return Err(p.err("offset", "only a ui.scroll has it"));
        }
        // Handlers, kept by key.
        let mut found = Vec::new();
        for field in [
            "on_click",
            "on_change",
            "on_commit",
            "on_link",
            "swipe",
            "on_submit",
            "on_scroll",
            "on_flip",
            "on_page",
        ] {
            match p.get(field)? {
                Value::Nil => {}
                Value::Function(f) => {
                    if field == "on_link" && !matches!(node.kind, Kind::Text { markup: true, .. }) {
                        return Err(p.err(field, "requires text with markup = true"));
                    }
                    if field == "on_submit" && !matches!(node.kind, Kind::Input { .. }) {
                        return Err(p.err(field, "only an input has it"));
                    }
                    if field == "on_flip" && kind != "flip" {
                        return Err(p.err(field, "only a ui.flip has it"));
                    }
                    if field == "on_page" && !pages {
                        return Err(p.err(
                            field,
                            "only a ui.scroll with horizontal = true and snap = true has it",
                        ));
                    }
                    found.push((field, f));
                }
                v => {
                    return Err(p.err(
                        field,
                        &format!("expected a function, got {}", v.type_name()),
                    ));
                }
            }
        }
        // Dragging out: `drag = { path = ..., on_done = fn }`.
        if let Some((spec, done)) = drag(&p)? {
            if found.iter().any(|(f, _)| *f == "swipe") {
                return Err(p.err("drag", "a node can't have both `drag` and `swipe`"));
            }
            node.drag = Some(spec);
            node.handlers.drag = true;
            found.extend(done.map(|f| ("on_drag_done", f)));
        }
        let tracked = node.kind.interactive() || node.kind.animated();
        let given_key = node.key.is_some();
        if node.key.is_none()
            && (tracked || node.reveal || node.drag.is_some() || !found.is_empty())
        {
            node.key = Some(format!("#{at}"));
        }
        if !found.is_empty() {
            let key = node.key.clone().unwrap_or_default();
            let entry = self.lua.create_table().map_err(|e| e.to_string())?;
            for (field, f) in found {
                entry.raw_set(field, f).map_err(|e| e.to_string())?;
                match field {
                    "on_click" => node.handlers.click = true,
                    "on_change" => node.handlers.change = true,
                    "on_commit" => node.handlers.commit = true,
                    "on_link" => node.handlers.link = true,
                    "swipe" => node.handlers.swipe = true,
                    "on_submit" => node.handlers.submit = true,
                    "on_scroll" => node.handlers.scroll = true,
                    "on_flip" => node.handlers.flip = true,
                    "on_page" => node.handlers.page = true,
                    "on_drag_done" => {}
                    _ => unreachable!(),
                }
            }
            (self.handlers.raw_set(key, entry)).map_err(|e| e.to_string())?;
        }
        // Children: the values at 1, 2, ... (nil and false skipped).
        let mut children = Vec::new();
        if !positional_text {
            let last = (t.pairs::<Value, Value>())
                .filter_map(|kv| match kv {
                    Ok((Value::Integer(i), _)) if i >= 1 => Some(i),
                    _ => None,
                })
                .max()
                .unwrap_or(0);
            // What the children are in, for `shown` and `flip`.
            let (tracked, flip) = (node.tracked() as usize, (kind == "flip") as usize);
            self.tracked += tracked;
            self.flips += flip;
            let mut read = || -> R<()> {
                for i in 1..=last {
                    let v: Value = t.raw_get(i).map_err(|e| e.to_string())?;
                    if matches!(v, Value::Nil | Value::Boolean(false)) {
                        continue;
                    }
                    let name = format!("{path}[{i}]");
                    let at = format!("{at}.{i}");
                    children.push(self.node(v, &name, &at, depth + 1)?);
                }
                Ok(())
            };
            let read = read();
            self.tracked -= tracked;
            self.flips -= flip;
            read?;
        }
        if kind == "flip" && (!given_key || children.len() != 2) {
            return Err(format!(
                "{path}: ui.flip needs a key and two children: its front and its back"
            ));
        }
        if kind == "code" {
            children = self.code(&p)?;
        }
        // A button's `icon` and `label` come first.
        if kind == "button" {
            let mut own = Vec::new();
            if let Some(name) = p.string("icon")? {
                own.push(Node::new(Kind::Icon {
                    name,
                    size: None,
                    color: None,
                    shadow: None,
                }));
            }
            if let Some(label) = p.string("label")? {
                own.push(Node::text(label));
            }
            own.extend(children);
            children = own;
        }
        node.children = children;
        Ok(node)
    }

    fn kind(&mut self, kind: &str, p: &Props) -> R<Kind> {
        Ok(match kind {
            "col" => Kind::Col,
            "row" => Kind::Row,
            "grid" => Kind::Grid {
                columns: self.columns(p)?,
            },
            "stack" => {
                let (x, y) = p
                    .pick("align", &PLACES)?
                    .unwrap_or((Align::Center, Align::Center));
                Kind::Stack {
                    place: Place { x, y },
                }
            }
            "box" => Kind::Box {
                variant: p.pick(
                    "variant",
                    &[
                        ("card", BoxVariant::Card),
                        ("inset", BoxVariant::Inset),
                        ("badge", BoxVariant::Badge),
                        ("glass", BoxVariant::Glass),
                    ],
                )?,
            },
            "scroll" => Kind::Scroll {
                snap: p.bool("snap")?.unwrap_or(false),
                horizontal: p.bool("horizontal")?.unwrap_or(false),
            },
            "spacer" => Kind::Spacer {
                size: p.f32("size")?,
            },
            "divider" => Kind::Divider,
            "text" => {
                let text = match p.get("text")? {
                    Value::Nil => string(&p.t.raw_get::<Value>(1).map_err(|e| e.to_string())?),
                    v => string(&v),
                }
                .map_err(|e| p.err("text", &e))?
                .unwrap_or_default();
                Kind::Text {
                    text: text.chars().take(MAX_TEXT).collect(),
                    style: p
                        .pick(
                            "style",
                            &[
                                ("title", TextStyle::Title),
                                ("body", TextStyle::Body),
                                ("muted", TextStyle::Muted),
                                ("caption", TextStyle::Caption),
                                ("code", TextStyle::Code),
                            ],
                        )?
                        .unwrap_or_default(),
                    weight: match p.get("weight")? {
                        Value::Nil => None,
                        Value::String(s) => match &*s.to_string_lossy() {
                            "bold" => Some(700),
                            "normal" | "regular" => Some(400),
                            "light" => Some(300),
                            "medium" => Some(500),
                            s => return Err(p.err("weight", &format!("{s:?} is not a weight"))),
                        },
                        v => Some(
                            num(&v)
                                .ok_or_else(|| p.err("weight", "expected a name or a number"))?
                                .clamp(100.0, 900.0) as u16,
                        ),
                    },
                    color: p.color("color")?,
                    size: p.f32("size")?.filter(|s| *s > 0.0),
                    align: p.pick("align", &TEXT_ALIGNS)?.unwrap_or_default(),
                    max_lines: p.num("max_lines")?.map(|n| n.max(0.0) as u32),
                    markup: p.bool("markup")?.unwrap_or(false),
                }
            }
            "code" => Kind::Col,
            "time" => Kind::Time {
                at: p
                    .num("at")?
                    .ok_or_else(|| p.err("at", "expected Unix seconds"))?
                    as i64,
            },
            "icon" => {
                let name = match p.get("name")? {
                    Value::Nil => string(&p.t.raw_get::<Value>(1).map_err(|e| e.to_string())?),
                    v => string(&v),
                }
                .map_err(|e| p.err("name", &e))?
                .unwrap_or_default();
                Kind::Icon {
                    name,
                    size: p.f32("size")?,
                    color: p.color("color")?,
                    shadow: p.shadow("shadow")?,
                }
            }
            "app_icon" => Kind::AppIcon {
                app: p.string("app")?,
                size: p.f32("size")?,
                shadow: p.shadow("shadow")?,
            },
            "image" => Kind::Image {
                src: p.string("src")?.unwrap_or_default(),
                pixels: pixels(p)?,
                fit: p
                    .pick(
                        "fit",
                        &[
                            ("cover", Fit::Cover),
                            ("contain", Fit::Contain),
                            ("fill", Fit::Fill),
                        ],
                    )?
                    .unwrap_or_default(),
                radius: p.f32("radius")?.unwrap_or(0.0).max(0.0),
                blur: p.f32("blur")?.unwrap_or(0.0).clamp(0.0, 100.0),
                opacity: p.f32("opacity")?.unwrap_or(1.0).clamp(0.0, 1.0),
                shadow: p.shadow("shadow")?,
            },
            "canvas" => self.canvas(p)?,
            "button" => Kind::Button {
                variant: p
                    .pick(
                        "variant",
                        &[
                            ("plain", ButtonVariant::Plain),
                            ("filled", ButtonVariant::Filled),
                            ("ghost", ButtonVariant::Ghost),
                            ("overlay", ButtonVariant::Overlay),
                        ],
                    )?
                    .unwrap_or_default(),
                enabled: p.bool("enabled")?.unwrap_or(true),
                selected: p.bool("selected")?.unwrap_or(false),
                tooltip: p.string("tooltip")?,
                armed: p.bool("armed")?.unwrap_or(true),
                shortcut: p.string("shortcut")?.filter(|s| !s.is_empty()),
            },
            "slider" => Kind::Slider {
                value: p.num("value")?.unwrap_or(0.0),
                min: p.num("min")?.unwrap_or(0.0),
                max: p.num("max")?.unwrap_or(1.0),
                enabled: p.bool("enabled")?.unwrap_or(true),
                live: live(p)?,
                transition: transition(p)?,
            },
            "toggle" => Kind::Toggle {
                value: p.bool("value")?.unwrap_or(false),
                enabled: p.bool("enabled")?.unwrap_or(true),
            },
            "progress" => Kind::Progress {
                vertical: p
                    .pick("orientation", &[("horizontal", false), ("vertical", true)])?
                    .unwrap_or(false),
                value: p.num("value")?.unwrap_or(0.0),
                max: p.num("max")?.unwrap_or(1.0),
                live: live(p)?,
                indeterminate: p.bool("indeterminate")?.unwrap_or(false),
                transition: transition(p)?,
            },
            "flip" => Kind::Flip {
                flipped: p.bool("flipped")?,
            },
            "input" => {
                // One line: control characters (line breaks) as spaces.
                let line = |s: String| -> String {
                    (s.chars().take(MAX_TEXT))
                        .map(|c| if c.is_control() { ' ' } else { c })
                        .collect()
                };
                Kind::Input {
                    value: p.string("value")?.map(line).unwrap_or_default(),
                    placeholder: p.string("placeholder")?.map(line),
                    secret: p.bool("secret")?.unwrap_or(false),
                    enabled: p.bool("enabled")?.unwrap_or(true),
                    autofocus: p.bool("autofocus")?.unwrap_or(false),
                }
            }
            k => return Err(format!("{}: no such node {k:?}", p.path)),
        })
    }

    fn code(&mut self, p: &Props) -> R<Vec<Node>> {
        let Value::Table(lines) = p.get("lines")? else {
            return Err(p.err("lines", "expected a list of strings or line tables"));
        };
        let numbers = p.bool("line_numbers")?.unwrap_or(false);
        let count = lines.raw_len();
        if count > MAX_NODES - self.nodes {
            return Err(format!("the tree has more than {MAX_NODES} nodes"));
        }
        self.nodes += count;
        let digits = count.to_string().len();
        let mut left = MAX_TEXT;
        let mut out = Vec::new();
        for i in 1..=count {
            let path = format!("{}.lines[{i}]", p.path);
            let (text, color, background) = match lines.raw_get(i).map_err(|e| e.to_string())? {
                Value::Table(t) => {
                    let line = Props { t: &t, path: &path };
                    let text = line
                        .string("text")?
                        .or(string(&t.raw_get(1).map_err(|e| e.to_string())?)
                            .map_err(|e| line.err("text", &e))?);
                    (text, line.color("color")?, line.color("background")?)
                }
                v => (string(&v).map_err(|e| format!("{path}: {e}"))?, None, None),
            };
            let text = text.unwrap_or_default();
            let mut text: String = text
                .chars()
                .take(left)
                .map(|c| if matches!(c, '\n' | '\r') { ' ' } else { c })
                .collect();
            left -= text.chars().count();
            if numbers {
                text = format!("{i:>digits$}  {text}");
            }
            let mut node = Node::new(Kind::Text {
                text,
                color,
                style: TextStyle::Code,
                size: None,
                weight: None,
                align: TextAlign::Start,
                max_lines: Some(1),
                markup: false,
            });
            node.look.background = background;
            out.push(node);
        }
        Ok(out)
    }

    /// `columns = 7`, or a list of sizes: numbers (pixels), `"1fr"`,
    /// `"auto"`.
    fn columns(&self, p: &Props) -> R<Vec<Track>> {
        match p.get("columns")? {
            Value::Nil => Ok(vec![Track::Fr(1.0)]),
            Value::Table(t) => {
                let mut out = Vec::new();
                for v in t.sequence_values::<Value>() {
                    let v = v.map_err(|e| e.to_string())?;
                    out.push(match &v {
                        Value::String(s) => {
                            let s = s.to_string_lossy();
                            let s = s.trim();
                            match s {
                                "auto" => Track::Auto,
                                s => (s.strip_suffix("fr"))
                                    .and_then(|f| f.trim().parse::<f32>().ok())
                                    .filter(|f| f.is_finite() && *f > 0.0)
                                    .map(Track::Fr)
                                    .ok_or_else(|| {
                                        p.err("columns", &format!("{s:?} is not a size"))
                                    })?,
                            }
                        }
                        v => Track::Px(
                            num(v)
                                .ok_or_else(|| p.err("columns", "expected sizes"))?
                                .max(0.0) as f32,
                        ),
                    });
                }
                match out.is_empty() {
                    true => Err(p.err("columns", "no columns")),
                    false => Ok(out),
                }
            }
            v => match num(&v) {
                Some(n) if (1.0..=64.0).contains(&n) => Ok(vec![Track::Fr(1.0); n as usize]),
                _ => Err(p.err("columns", "expected 1 to 64, or a list of sizes")),
            },
        }
    }

    /// A canvas: its `draw(c)` runs now, recording; with `frames = n`,
    /// `n` times, as `draw(c, t)`.
    fn canvas(&self, p: &Props) -> R<Kind> {
        let viewbox = match p.get("viewbox")? {
            Value::Nil => (100.0, 100.0),
            Value::Table(t) => {
                let w = num(&t.raw_get(1).map_err(|e| e.to_string())?);
                let h = num(&t.raw_get(2).map_err(|e| e.to_string())?);
                match (w, h) {
                    (Some(w), Some(h)) if w > 0.0 && h > 0.0 => (w as f32, h as f32),
                    _ => return Err(p.err("viewbox", "expected { width, height }")),
                }
            }
            _ => return Err(p.err("viewbox", "expected { width, height }")),
        };
        let draw = match p.get("draw")? {
            Value::Nil => None,
            Value::Function(f) => Some(f),
            _ => return Err(p.err("draw", "expected a function")),
        };
        let record = |t: Option<f64>, room: usize| match &draw {
            Some(f) => record(self.lua, f, t, room).map_err(|e| p.err("draw", &e)),
            None => Ok(Vec::new()),
        };
        let looped = p.num("loop")?;
        let value = p.num("value")?;
        let mirror = p.bool("mirror")?;
        let transition = p.num("transition")?;
        let lv = live(p)?;
        let from = p.num("from")?;
        let hover = match p.get("hover")? {
            Value::Table(_) => None,
            _ => p.num("hover")?,
        };
        let easing = p.pick("easing", &Easing::ALL)?;
        let Some(n) = p.num("frames")? else {
            if looped.is_some()
                || value.is_some()
                || mirror.is_some()
                || transition.is_some()
                || lv.is_some()
                || from.is_some()
                || hover.is_some()
                || easing.is_some()
            {
                return Err(p.err(
                    "frames",
                    "`loop`, `value`, `transition`, `live`, `mirror`, `from`, `hover` and \
                     `easing` need `frames`",
                ));
            }
            return Ok(Kind::Canvas {
                viewbox,
                commands: record(None, MAX_COMMANDS)?,
                anim: None,
            });
        };
        let (lo, hi) = (anim::MIN_FRAMES, anim::MAX_FRAMES);
        if n.fract() != 0.0 || !(lo as f64..=hi as f64).contains(&n) {
            return Err(p.err("frames", &format!("expected a whole number, {lo} to {hi}")));
        }
        let n = n as usize;
        let drive = match (looped, value) {
            (Some(period), None) => {
                if period < anim::MIN_LOOP as f64 {
                    return Err(p.err("loop", &format!("at least {} seconds", anim::MIN_LOOP)));
                }
                if transition.is_some() || lv.is_some() || easing.is_some() {
                    return Err(p.err("loop", "a loop takes no `transition`, `easing` or `live`"));
                }
                if from.is_some() || hover.is_some() {
                    return Err(p.err("loop", "a loop takes no `from` or `hover`"));
                }
                Drive::Loop {
                    period: period as f32,
                    mirror: mirror.unwrap_or(false),
                }
            }
            (None, Some(value)) => {
                if mirror.is_some() {
                    return Err(p.err("mirror", "only a `loop` mirrors"));
                }
                if lv.is_some() && (from.is_some() || hover.is_some()) {
                    return Err(p.err("live", "a live value takes no `from` or `hover`"));
                }
                Drive::Value {
                    value: match lv {
                        Some(_) => value,
                        None => value.clamp(0.0, 1.0),
                    },
                    transition: transition.unwrap_or(0.0).max(0.0) as f32,
                    live: lv,
                    from: from.map(|v| v.clamp(0.0, 1.0)),
                    hover: hover.map(|v| v.clamp(0.0, 1.0)),
                    easing: easing.unwrap_or_default(),
                }
            }
            _ => return Err(p.err("frames", "needs exactly one of `loop` and `value`")),
        };
        let wraps = drive.wraps();
        let mut frames = Vec::with_capacity(n);
        let mut left = MAX_FRAME_COMMANDS;
        for i in 0..n {
            let cmds = record(Some(tree::sample(i, n, wraps)), left.min(MAX_COMMANDS))?;
            left -= cmds.len();
            frames.push(cmds);
        }
        let still = match drive {
            Drive::Loop { .. } => 0,
            Drive::Value { value, .. } => tree::frame_at(value, n, wraps),
        };
        Ok(Kind::Canvas {
            viewbox,
            commands: frames[still].clone(),
            anim: Some(Box::new(Frames { frames, drive })),
        })
    }
}

fn pixels(p: &Props) -> R<Option<Arc<Image>>> {
    match p.get("pixels")? {
        Value::Nil => Ok(None),
        Value::UserData(u) => u
            .borrow::<Pixels>()
            .map(|p| Some(p.0.clone()))
            .map_err(|_| p.err("pixels", "expected an image handle")),
        Value::Table(t) => {
            let bad = |e: mlua::Error| p.err("pixels", &e.to_string());
            let (w, h, stride, alpha, bits, channels): (i32, i32, i32, bool, i32, i32) = (
                t.raw_get(1).map_err(bad)?,
                t.raw_get(2).map_err(bad)?,
                t.raw_get(3).map_err(bad)?,
                t.raw_get(4).map_err(bad)?,
                t.raw_get(5).map_err(bad)?,
                t.raw_get(6).map_err(bad)?,
            );
            let bytes: mlua::LuaString = t.raw_get(7).map_err(bad)?;
            Image::from_pixels(
                (w, h, stride, alpha, bits, channels),
                bytes.as_bytes().iter().copied(),
            )
            .map(|img| Some(Arc::new(img)))
            .ok_or_else(|| p.err("pixels", "invalid RGB(A)8 image data"))
        }
        _ => Err(p.err("pixels", "expected an image handle or a pixel tuple")),
    }
}

/// `drag = { path = '/a/file' or '~/a/file', on_done = function(action) }`:
/// what dragging the node out offers, and its `on_done`.
fn drag(p: &Props) -> R<Option<(DragSpec, Option<Function>)>> {
    let t = match p.get("drag")? {
        Value::Nil | Value::Boolean(false) => return Ok(None),
        Value::Table(t) => t,
        v => {
            return Err(p.err(
                "drag",
                &format!("expected a table with `path`, got {}", v.type_name()),
            ));
        }
    };
    let path = format!("{}.drag", p.path);
    let d = Props { t: &t, path: &path };
    let file = match d.get("path")? {
        Value::String(s) => s.to_string_lossy(),
        v => {
            return Err(d.err("path", &format!("expected a string, got {}", v.type_name())));
        }
    };
    let file = expand_home(&file);
    if !file.is_absolute() {
        return Err(d.err("path", "expected an absolute path or ~/…"));
    }
    let done = match d.get("on_done")? {
        Value::Nil => None,
        Value::Function(f) => Some(f),
        v => {
            return Err(d.err(
                "on_done",
                &format!("expected a function, got {}", v.type_name()),
            ));
        }
    };
    let spec = DragSpec {
        path: file,
        notify: done.is_some(),
    };
    Ok(Some((spec, done)))
}

/// `path` with a leading `~` as the home folder.
fn expand_home(path: &str) -> std::path::PathBuf {
    let home = || std::env::var_os("HOME").map(std::path::PathBuf::from);
    match path.strip_prefix('~') {
        Some("") => home().unwrap_or_else(|| path.into()),
        Some(rest) if rest.starts_with('/') => match home() {
            Some(h) => h.join(rest.trim_start_matches('/')),
            None => path.into(),
        },
        _ => path.into(),
    }
}

/// `transition = ms`.
fn transition(p: &Props) -> R<f32> {
    Ok(p.f32("transition")?.unwrap_or(0.0).clamp(0.0, 10_000.0))
}

/// Run `draw(c)` (or `draw(c, t)`) with a recorder keeping at most
/// `room` commands, and take them.
fn record(lua: &Lua, draw: &Function, t: Option<f64>, room: usize) -> R<Vec<Cmd>> {
    let c: AnyUserData = lua
        .create_userdata(Recorder {
            room,
            ..Recorder::default()
        })
        .map_err(|e| e.to_string())?;
    match t {
        Some(t) => draw.call::<()>((c.clone(), t)),
        None => draw.call::<()>(c.clone()),
    }
    .map_err(|e| e.to_string())?;
    let r: Recorder = c.take().map_err(|e| e.to_string())?;
    match r.error {
        Some(e) => Err(e),
        None => Ok(r.cmds),
    }
}

/// The `c` a canvas's `draw` gets.
#[derive(Default)]
struct Recorder {
    cmds: Vec<Cmd>,
    /// The most it keeps.
    room: usize,
    error: Option<String>,
}

impl Recorder {
    fn push(&mut self, cmd: Cmd) -> mlua::Result<()> {
        if self.cmds.len() >= self.room {
            return Err(mlua::Error::runtime(format!(
                "a canvas draws at most {MAX_COMMANDS} commands a frame, {MAX_FRAME_COMMANDS} in all"
            )));
        }
        self.cmds.push(cmd);
        Ok(())
    }
}

/// A canvas method's props, as numbers and an ink.
fn shape(t: &Table, what: &str) -> mlua::Result<(impl Fn(&str) -> mlua::Result<f32>, Ink)> {
    let p = Props { t, path: what };
    let e = mlua::Error::runtime;
    let ink = Ink {
        fill: p.color("fill").map_err(e)?,
        stroke: p.color("stroke").map_err(e)?,
        width: p.f32("width").map_err(e)?.unwrap_or(1.0),
        cap: p.pick("cap", &CAPS).map_err(e)?.unwrap_or_default(),
    };
    let t = t.clone();
    let what = what.to_string();
    let get = move |k: &str| -> mlua::Result<f32> {
        let p = Props { t: &t, path: &what };
        Ok(p.f32(k).map_err(e)?.unwrap_or(0.0))
    };
    Ok((get, ink))
}

impl UserData for Recorder {
    fn add_methods<M: UserDataMethods<Self>>(m: &mut M) {
        m.add_method_mut("save", |_, r, ()| r.push(Cmd::Save));
        m.add_method_mut("restore", |_, r, ()| r.push(Cmd::Restore));
        m.add_method_mut("translate", |_, r, (x, y): (f32, f32)| {
            r.push(Cmd::Translate(x, y))
        });
        m.add_method_mut("rotate", |_, r, a: f32| r.push(Cmd::Rotate(a)));
        m.add_method_mut("scale", |_, r, (x, y): (f32, Option<f32>)| {
            r.push(Cmd::Scale(x, y.unwrap_or(x)))
        });
        m.add_method_mut("line", |_, r, t: Table| {
            let (n, ink) = shape(&t, "line")?;
            r.push(Cmd::Line {
                from: (n("x1")?, n("y1")?),
                to: (n("x2")?, n("y2")?),
                ink,
            })
        });
        m.add_method_mut("rect", |_, r, t: Table| {
            let (n, ink) = shape(&t, "rect")?;
            r.push(Cmd::Rect {
                x: n("x")?,
                y: n("y")?,
                w: n("w")?,
                h: n("h")?,
                radius: n("radius")?,
                ink,
            })
        });
        m.add_method_mut("circle", |_, r, t: Table| {
            let (n, ink) = shape(&t, "circle")?;
            r.push(Cmd::Circle {
                x: n("x")?,
                y: n("y")?,
                r: n("r")?,
                ink,
            })
        });
        m.add_method_mut("arc", |_, r, t: Table| {
            let (n, ink) = shape(&t, "arc")?;
            let pie = matches!(t.raw_get::<Value>("pie")?, Value::Boolean(true));
            r.push(Cmd::Arc {
                x: n("x")?,
                y: n("y")?,
                r: n("r")?,
                start: n("from")?,
                end: n("to")?,
                pie,
                ink,
            })
        });
        m.add_method_mut("path", |_, r, t: Table| {
            let (_, ink) = shape(&t, "path")?;
            let d: Value = match t.raw_get::<Value>("d")? {
                Value::Nil => t.raw_get(1)?,
                v => v,
            };
            let d = string(&d)
                .map_err(mlua::Error::runtime)?
                .unwrap_or_default();
            let segs = canvas::parse_path(&d).map_err(mlua::Error::runtime)?;
            r.push(Cmd::Path { segs, ink })
        });
        m.add_method_mut("text", |_, r, t: Table| {
            let p = Props {
                t: &t,
                path: "text",
            };
            let e = mlua::Error::runtime;
            let text = match t.raw_get::<Value>("text")? {
                Value::Nil => t.raw_get(1)?,
                v => v,
            };
            r.push(Cmd::Text {
                x: p.f32("x").map_err(e)?.unwrap_or(0.0),
                y: p.f32("y").map_err(e)?.unwrap_or(0.0),
                text: string(&text).map_err(e)?.unwrap_or_default(),
                size: p.f32("size").map_err(e)?.unwrap_or(12.0),
                color: p.color("color").map_err(e)?,
                bold: p.bool("bold").map_err(e)?.unwrap_or(false),
                align: p
                    .pick("align", &TEXT_ALIGNS)
                    .map_err(e)?
                    .unwrap_or_default(),
            })
        });
        m.add_method_mut("image", |_, r, t: Table| {
            let p = Props {
                t: &t,
                path: "image",
            };
            let e = mlua::Error::runtime;
            let source = image_source(&p).map_err(e)?;
            r.push(Cmd::Image {
                source,
                x: p.f32("x").map_err(e)?.unwrap_or(0.0),
                y: p.f32("y").map_err(e)?.unwrap_or(0.0),
                w: p.f32("w").map_err(e)?.unwrap_or(0.0).max(0.0),
                h: p.f32("h").map_err(e)?.unwrap_or(0.0).max(0.0),
                radius: p.f32("radius").map_err(e)?.unwrap_or(0.0).max(0.0),
                opacity: p.f32("opacity").map_err(e)?.unwrap_or(1.0).clamp(0.0, 1.0),
                color: p.color("color").map_err(e)?,
            })
        });
    }
}

/// `c:image{}`'s source: exactly one of `app`, `icon`, `src` (a local
/// file) and `pixels`.
fn image_source(p: &Props) -> R<canvas::ImageSource> {
    use canvas::ImageSource as S;
    let mut found = Vec::new();
    if let Some(app) = p.string("app")? {
        found.push(S::App(app));
    }
    if let Some(icon) = p.string("icon")? {
        found.push(S::Icon(icon));
    }
    if let Some(src) = p.string("src")? {
        // A canvas's frames are painted once: an image that would
        // arrive later would never show.
        if images::remote(&src) {
            return Err(p.err("src", "only local files (a canvas paints once)"));
        }
        found.push(S::File(src));
    }
    if let Some(px) = pixels(p)? {
        found.push(S::Pixels(px));
    }
    match found.len() {
        1 => Ok(found.remove(0)),
        _ => Err(format!(
            "{}: needs exactly one of `app`, `icon`, `src` and `pixels`",
            p.path
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn build(code: &str) -> (Lua, R<Option<Node>>, Table) {
        let lua = Lua::new();
        let ns = lua.create_table().unwrap();
        install(&lua, &ns).unwrap();
        lua.globals().set("shell", ns).unwrap();
        let v: Value = lua.load(code).eval().unwrap();
        let mut b = Builder::new(&lua).unwrap();
        let tree = b.root(v);
        let handlers = b.handlers();
        (lua, tree, handlers)
    }

    #[test]
    fn a_tree_with_handlers() {
        let (_lua, tree, handlers) = build(
            "local ui = shell.ui
             return ui.col{ gap = 4, padding = {2, 6}, align = 'center',
               ui.text{'Hi', style = 'title', max_lines = 1},
               false,
               ui.row{ justify = 'between',
                 ui.button{icon = 'go-next', label = 'Next', on_click = function() end},
                 ui.slider{key = 'seek', value = 3, max = 10, on_commit = function(v) end},
               },
               ui.box{variant = 'badge', reveal = true, hover = {background = shell.theme.hover}, ui.text{7}},
             }",
        );
        let tree = tree.unwrap().unwrap();
        assert_eq!(tree.kind, Kind::Col);
        assert_eq!(tree.layout.gap, Some(4.0));
        assert_eq!(tree.layout.padding, Some(Edges::sym(2.0, 6.0)));
        // `false` is skipped.
        assert_eq!(tree.children.len(), 3);
        let row = &tree.children[1];
        assert_eq!(row.layout.justify, Some(Justify::Between));
        let button = &row.children[0];
        // Its icon and label became children; its key is its path.
        let kinds: Vec<&str> = button.children.iter().map(|c| c.kind.name()).collect();
        assert_eq!(kinds, ["icon", "text"]);
        assert_eq!(button.key.as_deref(), Some("#1.3.1"));
        assert!(button.handlers.click);
        let slider = &row.children[1];
        assert_eq!(slider.key.as_deref(), Some("seek"));
        assert!(slider.handlers.commit && !slider.handlers.click);
        assert!(handlers.raw_get::<Table>("seek").is_ok());
        assert!(handlers.raw_get::<Table>("#1.3.1").is_ok());
        let badge = &tree.children[2];
        assert_eq!(
            badge.hover.unwrap().background,
            Some(Color::Theme(ThemeColor::Hover))
        );
        assert!(matches!(&badge.children[0].kind, Kind::Text { text, .. } if text == "7"));
        // Revealing needs a key: it got its path.
        assert!(badge.reveal && !row.reveal);
        assert_eq!(badge.key.as_deref(), Some("#1.4"));
    }

    #[test]
    fn canvases_record() {
        let (_lua, tree, _) = build(
            "return shell.ui.canvas{ viewbox = {100, 50}, draw = function(c)
               c:save(); c:translate(50, 25); c:rotate(1)
               c:line{x1 = 0, y1 = 0, x2 = 0, y2 = -20, stroke = 'accent', width = 2, cap = 'round'}
               c:restore()
               c:circle{x = 50, y = 25, r = 3, fill = '#ff0000'}
               c:arc{x = 1, y = 2, r = 3, from = 0, to = 1, pie = true, fill = 'text'}
               c:path{d = 'M 0 0 L 10 10 Z', stroke = 'muted'}
               c:text{'12', x = 50, y = 10, size = 8, align = 'center'}
               c:scale(2)
             end }",
        );
        let tree = tree.unwrap().unwrap();
        let Kind::Canvas {
            viewbox,
            commands,
            anim: None,
        } = tree.kind
        else {
            panic!()
        };
        assert_eq!(viewbox, (100.0, 50.0));
        assert_eq!(commands.len(), 10);
        assert_eq!(commands[2], Cmd::Rotate(1.0));
        assert!(matches!(
            commands[3],
            Cmd::Line {
                ink: Ink {
                    cap: Cap::Round,
                    width: 2.0,
                    ..
                },
                ..
            }
        ));
        assert_eq!(commands[9], Cmd::Scale(2.0, 2.0));
    }

    #[test]
    fn canvases_record_images() {
        let (lua, _, _) = build("return nil");
        let record_one = |code: &str| -> R<Vec<Cmd>> {
            let v: Value = lua
                .load(format!(
                    "return shell.ui.canvas{{ draw = function(c) {code} end }}"
                ))
                .eval()
                .unwrap();
            let mut b = Builder::new(&lua).unwrap();
            match b.root(v)?.unwrap().kind {
                Kind::Canvas { commands, .. } => Ok(commands),
                k => panic!("{k:?}"),
            }
        };
        let cmds = record_one(
            "c:image{ app = 'firefox', x = 30, y = 40, w = 26, h = 26 }
             c:image{ icon = 'mail-unread-symbolic', w = 10, h = 10, radius = 2, opacity = 0.5, color = '#ffffff' }
             c:image{ src = '~/a.png', w = 10, h = 10 }
             c:image{ pixels = { 1, 1, 4, true, 8, 4, '\\1\\2\\3\\4' }, w = 10, h = 10 }",
        )
        .unwrap();
        assert_eq!(
            cmds[0],
            Cmd::Image {
                source: canvas::ImageSource::App("firefox".into()),
                x: 30.0,
                y: 40.0,
                w: 26.0,
                h: 26.0,
                radius: 0.0,
                opacity: 1.0,
                color: None,
            }
        );
        assert!(matches!(
            &cmds[1],
            Cmd::Image { source: canvas::ImageSource::Icon(n), radius: 2.0, opacity: 0.5, color: Some(c), .. }
                if n == "mail-unread-symbolic" && *c == Color::parse("#ffffff").unwrap()
        ));
        assert!(matches!(
            &cmds[2],
            Cmd::Image { source: canvas::ImageSource::File(s), .. } if s == "~/a.png"
        ));
        assert!(matches!(
            &cmds[3],
            Cmd::Image { source: canvas::ImageSource::Pixels(p), .. } if p.width == 1
        ));
        // Exactly one source, and no remote ones.
        let err = |code: &str| record_one(code).unwrap_err();
        assert!(err("c:image{ w = 1, h = 1 }").contains("exactly one"));
        assert!(err("c:image{ app = 'a', icon = 'b' }").contains("exactly one"));
        assert!(err("c:image{ src = 'https://example.com/a.png' }").contains("local"));
        assert!(err("c:image{ pixels = 3 }").contains("pixels"));
    }

    #[test]
    fn argb_pixmaps_become_image_handles() {
        let (lua, _, _) = build("return nil");
        // The image a handle holds, or None for nil.
        let image = |code: &str| -> Option<Arc<Image>> {
            match lua.load(code).eval::<Value>().unwrap() {
                Value::Nil => None,
                Value::UserData(u) => Some(u.borrow::<Pixels>().unwrap().0.clone()),
                v => panic!("{v:?}"),
            }
        };
        // Opaque red, then half-transparent blue: premultiplied B G R A.
        let two =
            image("return shell.ui.argb({ { 2, 1, '\\255\\255\\0\\0\\128\\0\\0\\255' } }, 22)")
                .unwrap();
        assert_eq!((two.width, two.height), (2, 1));
        assert_eq!(two.data, [0, 0, 255, 255, 128, 0, 0, 128]);
        // One pixmap alone is a list of one.
        let one = image("return shell.ui.argb({ 1, 1, '\\255\\0\\255\\0' })").unwrap();
        assert_eq!(one.data, [0, 255, 0, 255]);
        // The smallest at least as big as asked, else the biggest.
        lua.load(
            "function sizes(...)
               local out = {}
               for _, n in ipairs({ ... }) do out[#out + 1] = { n, n, string.rep('\\255', n * n * 4) } end
               return out
             end",
        )
        .exec()
        .unwrap();
        let width = |code: &str| image(code).map(|i| i.width);
        assert_eq!(
            width("return shell.ui.argb(sizes(16, 64, 32), 24)"),
            Some(32)
        );
        assert_eq!(
            width("return shell.ui.argb(sizes(16, 64, 32), 32)"),
            Some(32)
        );
        assert_eq!(width("return shell.ui.argb(sizes(16, 22), 48)"), Some(22));
        assert_eq!(width("return shell.ui.argb(sizes(16, 22))"), Some(22));
        // Bad data from the bus: nil, or left out.
        assert_eq!(width("return shell.ui.argb({}, 16)"), None);
        assert_eq!(
            width("return shell.ui.argb({ { 2, 2, 'short' } }, 16)"),
            None
        );
        assert_eq!(width("return shell.ui.argb({ { 0, 0, '' } }, 16)"), None);
        assert_eq!(
            width("return shell.ui.argb({ { 2000, 1, string.rep('x', 8000) } }, 16)"),
            None
        );
        assert_eq!(
            width(
                "local s = sizes(8) s[2] = { 'x' } s[3] = { 4, 4, 'bad' } return shell.ui.argb(s, 16)"
            ),
            Some(8)
        );
        // A bad argument is an error.
        assert!(lua.load("return shell.ui.argb('nope', 16)").exec().is_err());
        assert!(lua.load("return shell.ui.argb({}, {})").exec().is_err());
        // Trees and canvases take the handle.
        let (_lua, tree, _) = build(
            "local px = shell.ui.argb({ 1, 1, '\\255\\0\\0\\255' }, 16)
             return shell.ui.col{
               shell.ui.image{ pixels = px, width = 22, height = 22 },
               shell.ui.canvas{ draw = function(c) c:image{ pixels = px, x = 30, y = 30, w = 40, h = 40 } end },
             }",
        );
        let tree = tree.unwrap().unwrap();
        assert!(
            matches!(&tree.children[0].kind, Kind::Image { pixels: Some(p), .. } if p.width == 1)
        );
        assert!(matches!(
            &tree.children[1].kind,
            Kind::Canvas { commands, .. }
                if matches!(&commands[0], Cmd::Image { source: canvas::ImageSource::Pixels(_), .. })
        ));
    }

    #[test]
    fn value_canvases_from_hover_and_easing() {
        let (_lua, tree, _) = build(
            "return shell.ui.canvas{ frames = 4, value = 0.5, from = 0, hover = 1,
               transition = 700, easing = 'linear', draw = function(c, t) end }",
        );
        let node = tree.unwrap().unwrap();
        let Kind::Canvas { anim: Some(a), .. } = &node.kind else {
            panic!()
        };
        assert_eq!(
            a.drive,
            Drive::Value {
                value: 0.5,
                transition: 700.0,
                live: None,
                from: Some(0.0),
                hover: Some(1.0),
                easing: Easing::Linear,
            }
        );
        // A number is the canvas's, not a hover look.
        assert_eq!(node.hover, None);
        assert!(node.kind.hovers());
        let (_lua, tree, _) = build(
            "return shell.ui.canvas{ frames = 2, value = 0, easing = 'in-out',
               hover = { opacity = 0.5 } }",
        );
        let node = tree.unwrap().unwrap();
        assert!(node.hover.is_some() && !node.kind.hovers());
    }

    #[test]
    fn animated_canvases_sample_their_frames() {
        let frames = |code: &str| {
            let (_lua, tree, _) = build(code);
            match tree.unwrap().unwrap().kind {
                Kind::Canvas {
                    commands,
                    anim: Some(a),
                    ..
                } => (commands, *a),
                k => panic!("{k:?}"),
            }
        };
        // A loop: t = 0, 1/4, 2/4, 3/4; still, its first frame.
        let (still, a) = frames(
            "return shell.ui.canvas{ frames = 4, loop = 1.2, draw = function(c, t)
               c:rotate(t)
             end }",
        );
        assert_eq!(
            a.drive,
            Drive::Loop {
                period: 1.2,
                mirror: false
            }
        );
        let ts: Vec<Cmd> = a.frames.iter().map(|f| f[0].clone()).collect();
        assert_eq!(
            ts,
            [0.0, 0.25, 0.5, 0.75].map(Cmd::Rotate),
            "sampled at i / n"
        );
        assert_eq!(still, [Cmd::Rotate(0.0)]);
        // A value: t = 0, 1/2, 1; still, the frame of its value.
        let (still, a) = frames(
            "return shell.ui.canvas{ frames = 3, value = 0.9, transition = 300,
               draw = function(c, t) c:rotate(t) end }",
        );
        assert_eq!(a.drive, Drive::value(0.9, 300.0));
        assert_eq!(a.frames[2], [Cmd::Rotate(1.0)]);
        assert_eq!(still, [Cmd::Rotate(1.0)]);
        // A mirrored loop has both ends.
        let (_, a) = frames(
            "return shell.ui.canvas{ frames = 3, loop = 1, mirror = true,
               draw = function(c, t) c:rotate(t) end }",
        );
        assert_eq!(a.frames[2], [Cmd::Rotate(1.0)]);
        // Without `frames`, `t` is nil.
        let (_lua, tree, _) = build(
            "return shell.ui.canvas{ draw = function(c, t) c:rotate(t == nil and 7 or 0) end }",
        );
        assert!(matches!(
            tree.unwrap().unwrap().kind,
            Kind::Canvas { commands, anim: None, .. } if commands == [Cmd::Rotate(7.0)]
        ));
    }

    #[test]
    fn animated_nodes_get_keys() {
        let (_lua, tree, _) = build(
            "local ui = shell.ui
             return ui.col{
               ui.canvas{ frames = 2, loop = 1, draw = function(c, t) end },
               ui.progress{ indeterminate = true },
               ui.progress{ value = 0.5, transition = 300 },
               ui.progress{ value = 0.5 },
               ui.canvas{ key = 'mine', frames = 2, value = 1 },
             }",
        );
        let tree = tree.unwrap().unwrap();
        let keys: Vec<Option<&str>> = tree.children.iter().map(|c| c.key.as_deref()).collect();
        assert_eq!(
            keys,
            [Some("#1.1"), Some("#1.2"), Some("#1.3"), None, Some("mine")]
        );
        assert!(matches!(
            tree.children[1].kind,
            Kind::Progress {
                indeterminate: true,
                ..
            }
        ));
        assert!(matches!(
            tree.children[2].kind,
            Kind::Progress {
                transition: 300.0,
                ..
            }
        ));
    }

    #[test]
    fn animation_errors() {
        let err = |code: &str| build(code).1.unwrap_err();
        let canvas = |props: &str| err(&format!("return shell.ui.canvas{{ {props} }}"));
        assert!(canvas("loop = 1").contains("need `frames`"));
        assert!(canvas("frames = 1, loop = 1").contains("2 to 60"));
        assert!(canvas("frames = 61, loop = 1").contains("2 to 60"));
        assert!(canvas("frames = 2.5, loop = 1").contains("whole number"));
        assert!(canvas("frames = 4").contains("exactly one"));
        assert!(canvas("frames = 4, loop = 1, value = 0").contains("exactly one"));
        assert!(canvas("frames = 4, loop = 0.1").contains("at least"));
        assert!(canvas("frames = 4, loop = 1, transition = 3").contains("loop"));
        assert!(canvas("frames = 4, value = 1, mirror = true").contains("mirror"));
        assert!(canvas("hover = 1").contains("need `frames`"));
        assert!(canvas("from = 0").contains("need `frames`"));
        assert!(canvas("easing = 'linear'").contains("need `frames`"));
        assert!(canvas("frames = 4, loop = 1, hover = 1").contains("loop"));
        assert!(canvas("frames = 4, loop = 1, from = 0").contains("loop"));
        assert!(canvas("frames = 4, loop = 1, easing = 'linear'").contains("loop"));
        assert!(canvas("frames = 4, value = 0, live = {}, hover = 1").contains("live"));
        assert!(canvas("frames = 4, value = 0, easing = 'bouncy'").contains("not one of"));
        assert!(canvas("frames = 4, value = 0, hover = 'x'").contains("hover"));
        // Every frame's commands count.
        assert!(
            canvas(
                "frames = 60, loop = 1, draw = function(c)
                   for i = 1, 2000 do c:save() end end"
            )
            .contains("in all")
        );
    }

    #[test]
    fn inputs() {
        let (_lua, tree, handlers) = build(
            "local ui = shell.ui
             return ui.col{
               ui.input{ key = 'todo', value = 'a\\nb', placeholder = 'Add a task…',
                 autofocus = true, on_change = function(s) end, on_submit = function(s) end },
               ui.input{ secret = true, enabled = false },
             }",
        );
        let tree = tree.unwrap().unwrap();
        let todo = &tree.children[0];
        assert_eq!(
            todo.kind,
            Kind::Input {
                value: "a b".into(),
                placeholder: Some("Add a task…".into()),
                secret: false,
                enabled: true,
                autofocus: true,
            }
        );
        assert!(todo.handlers.change && todo.handlers.submit);
        assert!(handlers.raw_get::<Table>("todo").is_ok());
        // Interactive: it gets a key without one.
        let secret = &tree.children[1];
        assert_eq!(secret.key.as_deref(), Some("#1.2"));
        assert!(matches!(
            secret.kind,
            Kind::Input {
                secret: true,
                enabled: false,
                ..
            }
        ));
        let err = build("return shell.ui.button{ on_submit = function() end }").1;
        assert!(err.unwrap_err().contains("only an input"));
    }

    #[test]
    fn errors_name_the_node() {
        let err = |code: &str| build(code).1.unwrap_err();
        assert!(err("return {}").contains("expected a node"));
        assert!(
            err("return shell.ui.col{ shell.ui.text{'a', color = 'nope'} }")
                .contains("col[1].text.color")
        );
        assert!(err("return shell.ui.row{ gap = 'x' }").contains("row.gap: expected a number"));
        assert!(err("return shell.ui.stack{ align = 'diagonal' }").contains("not one of"));
        assert!(
            err("return shell.ui.canvas{ draw = function(c) c:path{d = 'M 1'} end }")
                .contains("canvas.draw")
        );
        assert!(err("return shell.ui.grid{ columns = 0 }").contains("columns"));
        assert!(
            err(
                "local t = shell.ui.col{} for i = 1, 6000 do t[i] = shell.ui.spacer{} end return t"
            )
            .contains("nodes")
        );
        // nil: no tree.
        assert_eq!(build("return nil").1, Ok(None));
    }

    #[test]
    fn sizes_and_grids() {
        let (_lua, tree, _) = build(
            "return shell.ui.grid{ columns = {40, '2fr', 'auto'}, width = '50%', height = 20,
               shell.ui.image{src = '~/a.png', fit = 'contain', radius = 4},
               shell.ui.stack{ align = 'top-right' } }",
        );
        let tree = tree.unwrap().unwrap();
        assert_eq!(
            tree.kind,
            Kind::Grid {
                columns: vec![Track::Px(40.0), Track::Fr(2.0), Track::Auto]
            }
        );
        assert_eq!(tree.layout.width, Some(Length::Percent(50.0)));
        assert_eq!(tree.layout.height, Some(Length::Px(20.0)));
        assert!(matches!(
            tree.children[1].kind,
            Kind::Stack {
                place: Place {
                    x: Align::End,
                    y: Align::Start
                }
            }
        ));
    }

    #[test]
    fn flips_hover_reveals_and_drags() {
        let (_lua, tree, handlers) = build(
            "local ui = shell.ui
             return ui.flip{ key = 'shot', flipped = true, on_flip = function(back) end,
               ui.col{ key = 'front', on_click = function() end,
                 drag = { path = '/tmp/a.png', on_done = function(a) end },
                 ui.button{ key = 'more', icon = 'view-more', shown = 'hover', flip = true },
               },
               ui.col{ ui.button{ key = 'copy', flip = false, on_click = function() end },
                       ui.button{ flip = true, drag = { path = '/tmp/b' } } },
             }",
        );
        let tree = tree.unwrap().unwrap();
        assert_eq!(
            tree.kind,
            Kind::Flip {
                flipped: Some(true)
            }
        );
        assert!(tree.handlers.flip);
        let front = &tree.children[0];
        assert_eq!(
            front.drag,
            Some(DragSpec {
                path: "/tmp/a.png".into(),
                notify: true
            })
        );
        assert!(front.handlers.drag && front.handlers.click);
        let more = &front.children[0];
        assert_eq!((more.shown, more.flip), (Shown::Hover, Some(true)));
        let back = &tree.children[1];
        assert_eq!(back.children[0].flip, Some(false));
        // A drag without `on_done` still gets a key, and doesn't notify.
        let b = &back.children[1];
        assert_eq!(b.key.as_deref(), Some("#1.2.2"));
        assert_eq!(b.drag.as_ref().map(|d| d.notify), Some(false));
        let entry = |k: &str| handlers.raw_get::<Table>(k).unwrap();
        assert!(entry("shot").raw_get::<Function>("on_flip").is_ok());
        assert!(entry("front").raw_get::<Function>("on_drag_done").is_ok());
        // `~` is the home folder.
        let (_lua, tree, _) =
            build("return shell.ui.col{ key = 'a', drag = { path = '~/Pictures/x.png' } }");
        let home = std::env::var("HOME").unwrap();
        assert_eq!(
            tree.unwrap().unwrap().drag.unwrap().path,
            std::path::Path::new(&home).join("Pictures/x.png")
        );
    }

    #[test]
    fn gesture_errors() {
        let err = |code: &str| {
            build(&format!("local ui = shell.ui return {code}"))
                .1
                .unwrap_err()
        };
        let needs = "needs a key and two children";
        assert!(err("ui.flip{ ui.col{}, ui.col{} }").contains(needs));
        assert!(err("ui.flip{ key = 'f', ui.col{} }").contains(needs));
        assert!(err("ui.flip{ key = 'f', ui.col{}, ui.col{}, ui.col{} }").contains(needs));
        assert!(err("ui.col{ ui.button{ flip = true } }").contains("ui.flip around"));
        assert!(
            err("ui.flip{ key = 'f', ui.col{ flip = true }, ui.col{} }").contains("only a button")
        );
        assert!(err("ui.col{ on_flip = function() end }").contains("only a ui.flip"));
        assert!(err("ui.col{ ui.icon{ 'x', shown = 'hover' } }").contains("keyed ancestor"));
        assert!(err("ui.col{ key = 'k', ui.icon{ 'x', shown = 'hover' } }").contains("keyed"));
        assert!(err("ui.col{ shown = 'sometimes' }").contains("not one of"));
        assert!(err("ui.col{ drag = { path = '/a' }, swipe = function() end }").contains("both"));
        assert!(err("ui.col{ drag = { path = 3 } }").contains("col.drag.path: expected a string"));
        assert!(err("ui.col{ drag = { path = 'rel/a' } }").contains("absolute"));
        assert!(err("ui.col{ drag = '/a' }").contains("col.drag"));
        // A tracked ancestor: a handler, a hover look, or interactive.
        for ok in [
            "ui.col{ on_click = function() end, ui.icon{ 'x', shown = 'hover' } }",
            "ui.col{ key = 'k', hover = { opacity = 1 }, ui.icon{ 'x', shown = 'hover' } }",
            "ui.flip{ key = 'f', ui.icon{ 'x', shown = 'hover' }, ui.col{} }",
        ] {
            assert!(
                build(&format!("local ui = shell.ui return {ok}")).1.is_ok(),
                "{ok}"
            );
        }
    }

    #[test]
    fn pages_have_dots_and_on_page() {
        let (_lua, tree, handlers) = build(
            "local ui = shell.ui
             return ui.scroll{ key = 'cards', horizontal = true, snap = true, dots = '#ffffff',
               on_page = function(n) end, ui.col{}, ui.col{} }",
        );
        let tree = tree.unwrap().unwrap();
        assert_eq!(tree.dots, Some(Some(Color::parse("#ffffff").unwrap())));
        assert!(tree.handlers.page);
        let entry = handlers.raw_get::<Table>("cards").unwrap();
        assert!(entry.raw_get::<Function>("on_page").is_ok());
        let (_lua, tree, _) =
            build("return shell.ui.scroll{ horizontal = true, snap = true, dots = true }");
        assert_eq!(tree.unwrap().unwrap().dots, Some(None));
        let err = |code: &str| {
            build(&format!("local ui = shell.ui return {code}"))
                .1
                .unwrap_err()
        };
        let only = "horizontal = true and snap = true";
        assert!(err("ui.scroll{ horizontal = true, dots = true }").contains(only));
        assert!(err("ui.col{ on_page = function() end }").contains(only));
        assert!(err("ui.scroll{ horizontal = true, snap = true, dots = 3 }").contains("a color"));
    }

    #[test]
    fn a_scroll_area_has_an_offset() {
        let (_lua, tree, _) =
            build("return shell.ui.scroll{ horizontal = true, width = 100, offset = 40 }");
        let tree = tree.unwrap().unwrap();
        assert_eq!(tree.offset, Some(40.0));
        // It needs a key to be kept by: one is made.
        assert!(tree.key.is_some());
        let (_lua, tree, _) = build("return shell.ui.col{ offset = 4 }");
        assert!(tree.unwrap_err().contains("only a ui.scroll"));
    }
}
