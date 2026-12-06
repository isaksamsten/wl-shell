//! Attention: a plugin asks the host to draw the user's eye to some of
//! its items, an app's or another plugin's. The runtime only checks and
//! carries what was asked for; how it shows (a light rising from the
//! screen edge where the items sit) is the host's business.
//!
//! | Function                 | Does                                                                     |
//! | ------------------------ | ------------------------------------------------------------------------ |
//! | `attention{…}`           | Sets the attention `key` (one per key: a new one replaces it).           |
//! | `attention.clear(key)`   | Clears it; without a key, all of the plugin's.                           |
//!
//! `attention{ color = 'accent', app = 'foot', plugin = 'agent', pulses =
//! 3, reveal = false, key = 'default' }`: `color` a theme color's name or
//! a CSS color; `app` the app IDs whose items light up, and `plugin` the
//! plugins' names whose items do (each a string or a list of up to
//! `MAX_TARGETS`; with neither, the plugin's own items); `pulses` how
//! many times it pulses before it stays lit, 0 for ever; `reveal` also
//! brings a hidden host surface back. Unknown keys (`style`, from before)
//! are ignored. A state's attentions are cleared when it goes (it fails,
//! reloads or stops).

use std::sync::atomic::{AtomicU64, Ordering};

use mlua::{Lua, MetaMethod, Table, Value};

use crate::runtime::{Event, lock};
use crate::state::host;
use crate::ui::Color;

/// The most attentions a state has at once.
pub const MAX_ATTENTIONS: usize = 16;
/// The most pulses asked for.
pub const MAX_PULSES: u32 = 100;
/// The longest key.
const MAX_KEY: usize = 128;
/// The most apps (or plugins) an attention names.
pub const MAX_TARGETS: usize = 16;
/// The longest app ID or plugin name it names.
const MAX_TARGET: usize = 128;
/// The key of an attention that names none.
pub const DEFAULT_KEY: &str = "default";

/// An attention a plugin set (`attention{…}`).
#[derive(Clone, Debug, PartialEq)]
pub struct Attention {
    /// One per key and plugin.
    pub key: String,
    /// The app IDs whose items light up.
    pub apps: Vec<String>,
    /// The plugins' names whose items light up. With no apps and no
    /// plugins, the setting plugin's own items do.
    pub plugins: Vec<String>,
    pub color: Color,
    /// Pulses before it stays lit; 0: for ever.
    pub pulses: u32,
    /// A hidden host surface comes back (and stays) while it is set.
    pub reveal: bool,
    /// Unique in the process: a new one, even with the same key, is
    /// another.
    pub serial: u64,
}

/// Add `attention` (and `attention.clear`) to `ns`.
pub(crate) fn install(lua: &Lua, ns: &Table) -> mlua::Result<()> {
    let attention = lua.create_table()?;
    attention.set(
        "clear",
        lua.create_function(|lua, key: Option<String>| clear(lua, key))?,
    )?;
    let meta = lua.create_table()?;
    meta.set(
        MetaMethod::Call.name(),
        lua.create_function(|lua, (_, opts): (Value, Option<Table>)| set(lua, opts))?,
    )?;
    attention.set_metatable(Some(meta))?;
    ns.set("attention", attention)?;
    Ok(())
}

fn err(what: impl std::fmt::Display) -> mlua::Error {
    mlua::Error::runtime(format!("attention: {what}"))
}

/// Read `attention{…}`'s table.
pub(crate) fn read(opts: Option<&Table>) -> mlua::Result<Attention> {
    let get = |k: &str| match opts {
        Some(t) => t.get::<Value>(k),
        None => Ok(Value::Nil),
    };
    let string = |k: &str| -> mlua::Result<Option<String>> {
        match get(k)? {
            Value::Nil => Ok(None),
            Value::String(s) => Ok(Some(s.to_string_lossy())),
            v => Err(err(format!(
                "{k}: expected a string, got {}",
                v.type_name()
            ))),
        }
    };
    let key = string("key")?.unwrap_or_else(|| DEFAULT_KEY.to_string());
    if key.is_empty() || key.len() > MAX_KEY {
        return Err(err(format!("key: expected 1 to {MAX_KEY} bytes")));
    }
    let targets = |k: &str| -> mlua::Result<Vec<String>> {
        let one = |v: Value| -> mlua::Result<String> {
            match v {
                Value::String(s) => {
                    let s = s.to_string_lossy();
                    match (1..=MAX_TARGET).contains(&s.len()) {
                        true => Ok(s),
                        false => Err(err(format!("{k}: expected 1 to {MAX_TARGET} bytes"))),
                    }
                }
                v => Err(err(format!(
                    "{k}: expected a string or a list of strings, got {}",
                    v.type_name()
                ))),
            }
        };
        match get(k)? {
            Value::Nil => Ok(Vec::new()),
            Value::Table(t) => {
                let n = t.raw_len();
                if n > MAX_TARGETS {
                    return Err(err(format!("{k}: at most {MAX_TARGETS}")));
                }
                let mut out = Vec::with_capacity(n);
                for v in t.sequence_values::<Value>() {
                    let s = one(v?)?;
                    if !out.contains(&s) {
                        out.push(s);
                    }
                }
                Ok(out)
            }
            v => Ok(vec![one(v)?]),
        }
    };
    let apps = targets("app")?;
    let plugins = targets("plugin")?;
    let color = match string("color")? {
        None => Color::Theme(crate::ui::ThemeColor::Accent),
        Some(s) => Color::parse(&s).map_err(|e| err(format!("color: {e}")))?,
    };
    let pulses = match get("pulses")? {
        Value::Nil => 3,
        Value::Integer(n) if (0..=MAX_PULSES as i64).contains(&n) => n as u32,
        Value::Number(n) if n.fract() == 0.0 && (0.0..=MAX_PULSES as f64).contains(&n) => n as u32,
        v => {
            return Err(err(format!(
                "pulses: expected 0 to {MAX_PULSES}, got {}",
                match v {
                    Value::Integer(n) => n.to_string(),
                    Value::Number(n) => n.to_string(),
                    v => v.type_name().to_string(),
                }
            )));
        }
    };
    let reveal = match get("reveal")? {
        Value::Nil => false,
        Value::Boolean(b) => b,
        v => {
            return Err(err(format!(
                "reveal: expected a boolean, got {}",
                v.type_name()
            )));
        }
    };
    static NEXT: AtomicU64 = AtomicU64::new(1);
    Ok(Attention {
        key,
        apps,
        plugins,
        color,
        pulses,
        reveal,
        serial: NEXT.fetch_add(1, Ordering::Relaxed),
    })
}

fn set(lua: &Lua, opts: Option<Table>) -> mlua::Result<()> {
    let attention = read(opts.as_ref())?;
    let host = host(lua)?;
    {
        let mut keys = lock(&host.attention);
        if !keys.contains(&attention.key) && keys.len() >= MAX_ATTENTIONS {
            return Err(err(format!("more than {MAX_ATTENTIONS} at once")));
        }
        keys.insert(attention.key.clone());
    }
    host.link.emit(Event::Attention {
        instance: host.instance.clone(),
        key: attention.key.clone(),
        attention: Some(attention),
    });
    Ok(())
}

fn clear(lua: &Lua, key: Option<String>) -> mlua::Result<()> {
    let host = host(lua)?;
    let keys: Vec<String> = {
        let mut keys = lock(&host.attention);
        match key {
            Some(k) => keys.take(&k).into_iter().collect(),
            None => std::mem::take(&mut *keys).into_iter().collect(),
        }
    };
    for key in keys {
        host.link.emit(Event::Attention {
            instance: host.instance.clone(),
            key,
            attention: None,
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read_code(code: &str) -> mlua::Result<Attention> {
        let lua = Lua::new();
        let t: Option<Table> = lua.load(code).eval()?;
        read(t.as_ref())
    }

    #[test]
    fn defaults() {
        let a = read_code("return nil").unwrap();
        assert_eq!(a.key, DEFAULT_KEY);
        assert!(a.apps.is_empty() && a.plugins.is_empty());
        assert_eq!(a.color, Color::Theme(crate::ui::ThemeColor::Accent));
        assert_eq!((a.pulses, a.reveal), (3, false));
        // Each one is another.
        assert_ne!(read_code("return {}").unwrap().serial, a.serial);
    }

    #[test]
    fn reading() {
        let a = read_code("return { color = '#e5a50a', pulses = 0, reveal = true, key = 'agent' }")
            .unwrap();
        assert_eq!(a.color, Color::Rgba(0xe5a50aff));
        assert_eq!((a.pulses, a.reveal, a.key.as_str()), (0, true, "agent"));
        assert_eq!(read_code("return { pulses = 2.0 }").unwrap().pulses, 2);
        let a = read_code("return { app = 'foot' }").unwrap();
        assert_eq!((a.apps, a.plugins), (vec!["foot".to_string()], vec![]));
        let a = read_code("return { app = { 'foot', 'kitty' } }").unwrap();
        assert_eq!(a.apps, ["foot", "kitty"]);
        let a = read_code("return { plugin = 'agent' }").unwrap();
        assert_eq!((a.apps, a.plugins), (vec![], vec!["agent".to_string()]));
        // `style` is from before: ignored, as other unknown keys are.
        assert!(read_code("return { style = 'x' }").is_ok());
        let e = |code: &str| read_code(code).unwrap_err().to_string();
        assert!(e("return { app = 3 }").contains("app"));
        assert!(e("return { app = '' }").contains("app"));
        assert!(e("return { plugin = { 'agent', 3 } }").contains("plugin"));
        assert!(e("return { color = 'nope' }").contains("color"));
        assert!(e("return { pulses = -1 }").contains("pulses"));
        assert!(e("return { pulses = 1.5 }").contains("pulses"));
        assert!(e("return { reveal = 1 }").contains("reveal"));
        assert!(e("return { key = '' }").contains("key"));
        assert!(e("return { key = 3 }").contains("key"));
    }
}
