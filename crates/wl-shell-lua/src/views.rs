//! Banners and areas: trees a plugin shows outside its widget's popup.
//! The runtime only checks and carries what was asked for; where and how
//! they show (cards rising out of a dock, its panel growing into a
//! surface) is the host's business.
//!
//! | Function                 | Does                                                                    |
//! | ------------------------ | ----------------------------------------------------------------------- |
//! | `banner.show{…}`         | Shows (or updates) the banner `key`.                                     |
//! | `banner.close(key)`      | Closes it; without a key, all of the plugin's.                           |
//! | `area.open{…}`           | Opens (or updates) the area `key`; returns a handle with `close()`.      |
//! | `area.close(key)`        | Closes it; without a key, all of the plugin's.                           |
//!
//! `banner.show{ key = 'default', kind = 'card', timeout = 5000,
//! priority = 'normal', countdown = true }`: `kind` `'card'` or `'osd'`
//! (an on-screen display: one slot of its own by the dock, the newest
//! wins it), `timeout` in ms (0: until closed; an OSD's is 1500 by
//! default), `priority` `'low'`, `'normal'` or `'critical'`, `countdown`
//! whether it shows the time it has left (nil: as the host says). An OSD
//! takes neither `priority` nor `countdown`. `area.open{ key = 'default',
//! kind = 'panel', priority = 'normal', attention = {…} }`: `kind`
//! `'prompt'` or `'panel'`, `priority` `'normal'` or `'high'` (prompts),
//! `attention` what `attention{…}` takes, shown while the area waits.
//!
//! The host asks the plugin for their trees with `banner(key)` and
//! `area(key)` ([`RequestKind::Tree`](crate::RequestKind::Tree)), again
//! after `redraw()`; their nodes' handlers are kept per banner and area.
//! It tells it when one closed by itself with `on_banner_closed(key,
//! why)` and `on_area_closed(key, why)` ([`RequestKind::Closed`](crate::RequestKind::Closed)).
//! A state's banners and areas close with it (it fails, reloads or
//! stops), without a word.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use mlua::{Lua, Table, UserData, UserDataFields, UserDataMethods, Value};

use crate::attention::{self, Attention};
use crate::runtime::{Event, lock};
use crate::state::host;

/// The most banners and areas a state has open at once.
pub const MAX_BANNERS: usize = 32;
pub const MAX_AREAS: usize = 16;
/// The longest key.
const MAX_KEY: usize = 128;
/// The key of one that names none.
pub const DEFAULT_KEY: &str = "default";
/// A banner's timeout when none is given, and the longest.
const TIMEOUT: Duration = Duration::from_millis(5000);
const MAX_TIMEOUT: Duration = Duration::from_secs(24 * 3600);
/// An OSD's timeout when none is given.
const OSD_TIMEOUT: Duration = Duration::from_millis(1500);

/// Where a tree shows besides the widget's popup: a banner or an area,
/// by key.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum View {
    Banner(String),
    LeftBanner(String),
    RightBanner(String),
    Area(String),
}

impl View {
    pub fn key(&self) -> &str {
        match self {
            View::Banner(k) | View::LeftBanner(k) | View::RightBanner(k) | View::Area(k) => k,
        }
    }

    /// Its hook (`banner`, `area`), and its kind's name.
    pub fn kind(&self) -> &'static str {
        match self {
            View::Banner(_) | View::LeftBanner(_) | View::RightBanner(_) => "banner",
            View::Area(_) => "area",
        }
    }

    /// Where its handlers are kept.
    pub(crate) fn handlers(&self) -> String {
        let scope = match self {
            View::LeftBanner(_) => "left-banner",
            View::RightBanner(_) => "right-banner",
            _ => self.kind(),
        };
        format!("{scope}:{}", self.key())
    }

    /// The hook that hears it closed.
    pub(crate) fn closed_hook(&self) -> &'static str {
        match self {
            View::Banner(_) | View::LeftBanner(_) | View::RightBanner(_) => "on_banner_closed",
            View::Area(_) => "on_area_closed",
        }
    }
}

/// How much a banner matters.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum BannerPriority {
    Low,
    #[default]
    Normal,
    /// Goes first, and never times out.
    Critical,
}

impl BannerPriority {
    pub const ALL: [BannerPriority; 3] = [
        BannerPriority::Low,
        BannerPriority::Normal,
        BannerPriority::Critical,
    ];

    pub fn name(self) -> &'static str {
        match self {
            BannerPriority::Low => "low",
            BannerPriority::Normal => "normal",
            BannerPriority::Critical => "critical",
        }
    }
}

/// What a banner is.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum BannerKind {
    /// A card in the stack.
    #[default]
    Card,
    /// An on-screen display: a slot of its own nearest the dock; the
    /// newest wins it.
    Osd,
}

impl BannerKind {
    pub fn name(self) -> &'static str {
        match self {
            BannerKind::Card => "card",
            BannerKind::Osd => "osd",
        }
    }
}

/// A banner a plugin showed (`banner.show{…}`).
#[derive(Clone, Debug, PartialEq)]
pub struct Banner {
    pub key: String,
    pub kind: BannerKind,
    /// None: until it is closed.
    pub timeout: Option<Duration>,
    pub priority: BannerPriority,
    /// Whether it shows the time it has left; None: as the host says.
    pub countdown: Option<bool>,
    /// Unique in the process: shown again, it is another.
    pub serial: u64,
}

/// What an area is for.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum AreaKind {
    /// Opened by something outside (an agent waiting): never grabs the
    /// keyboard, waits in a queue.
    Prompt,
    /// Opened by the user: takes the keyboard, closes on a click outside.
    #[default]
    Panel,
}

impl AreaKind {
    pub fn name(self) -> &'static str {
        match self {
            AreaKind::Prompt => "prompt",
            AreaKind::Panel => "panel",
        }
    }
}

/// An area a plugin opened (`area.open{…}`).
#[derive(Clone, Debug, PartialEq)]
pub struct Area {
    pub key: String,
    pub kind: AreaKind,
    /// A prompt's: high ones go before the others in the queue.
    pub high: bool,
    /// Shown while it waits in the queue.
    pub attention: Option<Attention>,
    /// Unique in the process.
    pub serial: u64,
}

/// Add `banner` and `area` to `ns`.
pub(crate) fn install(lua: &Lua, ns: &Table) -> mlua::Result<()> {
    let banner = lua.create_table()?;
    banner.set(
        "show",
        lua.create_function(|lua, opts: Option<Table>| show(lua, opts.as_ref()))?,
    )?;
    banner.set(
        "close",
        lua.create_function(|lua, key: Option<String>| close(lua, false, key))?,
    )?;
    ns.set("banner", banner)?;
    let area = lua.create_table()?;
    area.set(
        "open",
        lua.create_function(|lua, opts: Option<Table>| open(lua, opts.as_ref()))?,
    )?;
    area.set(
        "close",
        lua.create_function(|lua, key: Option<String>| close(lua, true, key))?,
    )?;
    ns.set("area", area)?;
    Ok(())
}

fn err(what: &str, e: impl std::fmt::Display) -> mlua::Error {
    mlua::Error::runtime(format!("{what}: {e}"))
}

fn serial() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// A string option of `opts`.
fn string(what: &str, opts: Option<&Table>, k: &str) -> mlua::Result<Option<String>> {
    let v = match opts {
        Some(t) => t.get::<Value>(k)?,
        None => Value::Nil,
    };
    match v {
        Value::Nil => Ok(None),
        Value::String(s) => Ok(Some(s.to_string_lossy())),
        v => Err(err(
            what,
            format!("{k}: expected a string, got {}", v.type_name()),
        )),
    }
}

fn key(what: &str, opts: Option<&Table>) -> mlua::Result<String> {
    let key = string(what, opts, "key")?.unwrap_or_else(|| DEFAULT_KEY.to_string());
    check_key(what, &key)?;
    Ok(key)
}

fn check_key(what: &str, key: &str) -> mlua::Result<()> {
    match key.is_empty() || key.len() > MAX_KEY {
        true => Err(err(what, format!("key: expected 1 to {MAX_KEY} bytes"))),
        false => Ok(()),
    }
}

/// Read `banner.show{…}`'s table.
pub(crate) fn read_banner(opts: Option<&Table>) -> mlua::Result<Banner> {
    const W: &str = "banner.show";
    let key = key(W, opts)?;
    let kind = match string(W, opts, "kind")?.as_deref() {
        None | Some("card") => BannerKind::Card,
        Some("osd") => BannerKind::Osd,
        Some(k) => {
            return Err(err(W, format!("kind: expected 'card' or 'osd', got {k:?}")));
        }
    };
    let osd = kind == BannerKind::Osd;
    if osd && let Some(t) = opts {
        for k in ["priority", "countdown"] {
            if t.contains_key(k)? {
                return Err(err(W, format!("{k}: an OSD takes none")));
            }
        }
    }
    let timeout = match opts.map(|t| t.get::<Value>("timeout")).transpose()? {
        None | Some(Value::Nil) => Some(if osd { OSD_TIMEOUT } else { TIMEOUT }),
        Some(v) => {
            let ms = match v {
                Value::Integer(n) => n as f64,
                Value::Number(n) => n,
                v => {
                    return Err(err(
                        W,
                        format!("timeout: expected ms, got {}", v.type_name()),
                    ));
                }
            };
            if !ms.is_finite() || ms < 0.0 || ms > MAX_TIMEOUT.as_millis() as f64 {
                return Err(err(
                    W,
                    format!("timeout: expected 0 to 86400000 ms, got {ms}"),
                ));
            }
            (ms > 0.0).then(|| Duration::from_millis(ms as u64))
        }
    };
    let priority = match string(W, opts, "priority")? {
        None => BannerPriority::default(),
        Some(p) => (BannerPriority::ALL.into_iter())
            .find(|b| b.name() == p)
            .ok_or_else(|| {
                err(
                    W,
                    format!("priority: expected 'low', 'normal' or 'critical', got {p:?}"),
                )
            })?,
    };
    let countdown = match opts.map(|t| t.get::<Value>("countdown")).transpose()? {
        None | Some(Value::Nil) => None,
        Some(Value::Boolean(b)) => Some(b),
        Some(v) => {
            return Err(err(
                W,
                format!("countdown: expected a boolean, got {}", v.type_name()),
            ));
        }
    };
    Ok(Banner {
        key,
        kind,
        timeout,
        priority,
        countdown,
        serial: serial(),
    })
}

/// Read `area.open{…}`'s table.
pub(crate) fn read_area(opts: Option<&Table>) -> mlua::Result<Area> {
    const W: &str = "area.open";
    let key = key(W, opts)?;
    let kind = match string(W, opts, "kind")?.as_deref() {
        None => AreaKind::default(),
        Some("prompt") => AreaKind::Prompt,
        Some("panel") => AreaKind::Panel,
        Some(k) => {
            return Err(err(
                W,
                format!("kind: expected 'prompt' or 'panel', got {k:?}"),
            ));
        }
    };
    let high = match string(W, opts, "priority")?.as_deref() {
        None | Some("normal") => false,
        Some("high") => true,
        Some(p) => {
            return Err(err(
                W,
                format!("priority: expected 'normal' or 'high', got {p:?}"),
            ));
        }
    };
    let attention = match opts.map(|t| t.get::<Value>("attention")).transpose()? {
        None | Some(Value::Nil) => None,
        Some(Value::Table(t)) => {
            let mut a = attention::read(Some(&t)).map_err(|e| err(W, e))?;
            a.key = format!("area:{key}");
            Some(a)
        }
        Some(v) => {
            return Err(err(
                W,
                format!("attention: expected a table, got {}", v.type_name()),
            ));
        }
    };
    Ok(Area {
        key,
        kind,
        high,
        attention,
        serial: serial(),
    })
}

fn show(lua: &Lua, opts: Option<&Table>) -> mlua::Result<()> {
    let banner = read_banner(opts)?;
    let host = host(lua)?;
    {
        let mut keys = lock(&host.banners);
        if !keys.contains(&banner.key) && keys.len() >= MAX_BANNERS {
            return Err(err(
                "banner.show",
                format!("more than {MAX_BANNERS} at once"),
            ));
        }
        keys.insert(banner.key.clone());
    }
    host.link.emit(Event::Banner {
        instance: host.instance.clone(),
        key: banner.key.clone(),
        banner: Some(banner),
    });
    Ok(())
}

fn open(lua: &Lua, opts: Option<&Table>) -> mlua::Result<AreaHandle> {
    let area = read_area(opts)?;
    let host = host(lua)?;
    {
        let mut keys = lock(&host.areas);
        if !keys.contains(&area.key) && keys.len() >= MAX_AREAS {
            return Err(err("area.open", format!("more than {MAX_AREAS} at once")));
        }
        keys.insert(area.key.clone());
    }
    let handle = AreaHandle(area.key.clone());
    host.link.emit(Event::Area {
        instance: host.instance.clone(),
        key: area.key.clone(),
        area: Some(area),
    });
    Ok(handle)
}

/// Close the plugin's area (`area`) or banner `key`, or all of them.
fn close(lua: &Lua, area: bool, key: Option<String>) -> mlua::Result<()> {
    let host = host(lua)?;
    let set = if area { &host.areas } else { &host.banners };
    let keys: Vec<String> = {
        let mut keys = lock(set);
        match key {
            Some(k) => keys.take(&k).into_iter().collect(),
            None => std::mem::take(&mut *keys).into_iter().collect(),
        }
    };
    for key in keys {
        host.link.emit(match area {
            true => Event::Area {
                instance: host.instance.clone(),
                key,
                area: None,
            },
            false => Event::Banner {
                instance: host.instance.clone(),
                key,
                banner: None,
            },
        });
    }
    Ok(())
}

/// What `area.open` returns: `a.key`, `a:close()`.
struct AreaHandle(String);

impl UserData for AreaHandle {
    fn add_fields<F: UserDataFields<Self>>(fields: &mut F) {
        fields.add_field_method_get("key", |_, this| Ok(this.0.clone()));
    }

    fn add_methods<M: UserDataMethods<Self>>(methods: &mut M) {
        methods.add_method("close", |lua, this, ()| {
            close(lua, true, Some(this.0.clone()))
        });
        methods.add_meta_method(mlua::MetaMethod::ToString, |_, this, ()| {
            Ok(format!("area {}", this.0))
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn banner(code: &str) -> mlua::Result<Banner> {
        let lua = Lua::new();
        let t: Option<Table> = lua.load(code).eval()?;
        read_banner(t.as_ref())
    }

    fn area(code: &str) -> mlua::Result<Area> {
        let lua = Lua::new();
        let t: Option<Table> = lua.load(code).eval()?;
        read_area(t.as_ref())
    }

    #[test]
    fn banners() {
        let b = banner("return nil").unwrap();
        assert_eq!((b.key.as_str(), b.kind), (DEFAULT_KEY, BannerKind::Card));
        assert_eq!(
            (b.timeout, b.priority),
            (Some(TIMEOUT), BannerPriority::Normal)
        );
        let b = banner("return { key = 'n-17', timeout = 0, priority = 'critical' }").unwrap();
        assert_eq!((b.key.as_str(), b.timeout), ("n-17", None));
        assert_eq!(b.priority, BannerPriority::Critical);
        assert_eq!(b.countdown, None);
        assert_eq!(
            banner("return { countdown = false }").unwrap().countdown,
            Some(false)
        );
        assert_eq!(
            banner("return { timeout = 1500.0 }").unwrap().timeout,
            Some(Duration::from_millis(1500))
        );
        let e = |code: &str| banner(code).unwrap_err().to_string();
        assert!(e("return { timeout = -1 }").contains("timeout"));
        assert!(e("return { timeout = 'x' }").contains("timeout"));
        assert!(e("return { priority = 'urgent' }").contains("priority"));
        assert!(e("return { countdown = 'yes' }").contains("countdown"));
        assert!(e("return { key = '' }").contains("key"));
        assert!(e("return { key = 3 }").contains("key"));
        // An OSD: its own default timeout, no priority or countdown.
        let b = banner("return { key = 'brightness', kind = 'osd' }").unwrap();
        assert_eq!((b.kind, b.timeout), (BannerKind::Osd, Some(OSD_TIMEOUT)));
        assert_eq!(
            banner("return { kind = 'osd', timeout = 0 }")
                .unwrap()
                .timeout,
            None
        );
        assert_eq!(
            banner("return { kind = 'card' }").unwrap().kind,
            BannerKind::Card
        );
        assert!(e("return { kind = 'osd', priority = 'low' }").contains("priority"));
        assert!(e("return { kind = 'osd', countdown = true }").contains("countdown"));
        let k = e("return { kind = 'toast' }");
        assert!(k.contains("kind") && k.contains("'card' or 'osd'"));
    }

    #[test]
    fn areas() {
        let a = area("return nil").unwrap();
        assert_eq!(
            (a.kind, a.high, a.attention.is_none()),
            (AreaKind::Panel, false, true)
        );
        let a = area(
            "return { key = 'perm-42', kind = 'prompt', priority = 'high',
                      attention = { color = '#e5a50a', key = 'ignored', app = 'foot' } }",
        )
        .unwrap();
        assert_eq!(
            (a.key.as_str(), a.kind, a.high),
            ("perm-42", AreaKind::Prompt, true)
        );
        let att = a.attention.unwrap();
        assert_eq!(att.key, "area:perm-42");
        assert_eq!(att.color, crate::ui::Color::Rgba(0xe5a50aff));
        assert_eq!(att.apps, ["foot"]);
        let e = |code: &str| area(code).unwrap_err().to_string();
        assert!(e("return { kind = 'popup' }").contains("kind"));
        assert!(e("return { priority = 'low' }").contains("priority"));
        assert!(e("return { attention = 1 }").contains("attention"));
        assert!(e("return { attention = { app = 3 } }").contains("app"));
    }

    #[test]
    fn views() {
        let v = View::Banner("n-1".into());
        assert_eq!(
            (v.key(), v.kind(), v.handlers()),
            ("n-1", "banner", "banner:n-1".into())
        );
        assert_eq!(View::Area("a".into()).closed_hook(), "on_area_closed");
    }
}
