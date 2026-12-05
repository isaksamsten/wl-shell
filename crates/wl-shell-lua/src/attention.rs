//! Attention: a plugin asks the host to draw the user's eye to it. The
//! runtime only checks and carries what was asked for; how it shows (a
//! pulsing panel, a bouncing or badged item, a glow over a hidden dock's
//! edge) is the host's business.
//!
//! | Function                 | Does                                                                     |
//! | ------------------------ | ------------------------------------------------------------------------ |
//! | `attention{…}`           | Sets the attention `key` (one per key: a new one replaces it).           |
//! | `attention.clear(key)`   | Clears it; without a key, all of the plugin's.                           |
//!
//! `attention{ style = 'pulse', color = 'accent', pulses = 3, reveal =
//! false, key = 'default' }`: `style` is `'pulse'`, `'bounce'`, `'badge'`
//! or `'glow'` (only the glow over a hidden host surface's edge, nothing
//! on a shown one); `color` a theme color's name or a CSS color; `pulses`
//! how many times it pulses (or bounces) before it stays lit, 0 for ever;
//! `reveal` also brings a hidden host surface back. A state's attentions
//! are cleared when it goes (it fails, reloads or stops).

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
/// The key of an attention that names none.
pub const DEFAULT_KEY: &str = "default";

/// How an attention shows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum AttentionStyle {
    /// The panel (or the glow over a hidden one's edge) breathes.
    #[default]
    Pulse,
    /// The plugin's item bounces.
    Bounce,
    /// A dot on the plugin's item.
    Badge,
    /// Only the glow over a hidden host surface's edge; nothing while it
    /// shows.
    Glow,
}

impl AttentionStyle {
    pub const ALL: [AttentionStyle; 4] = [
        AttentionStyle::Pulse,
        AttentionStyle::Bounce,
        AttentionStyle::Badge,
        AttentionStyle::Glow,
    ];

    /// Its name in Lua.
    pub fn name(self) -> &'static str {
        match self {
            AttentionStyle::Pulse => "pulse",
            AttentionStyle::Bounce => "bounce",
            AttentionStyle::Badge => "badge",
            AttentionStyle::Glow => "glow",
        }
    }

    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|s| s.name() == name)
    }
}

/// An attention a plugin set (`attention{…}`).
#[derive(Clone, Debug, PartialEq)]
pub struct Attention {
    /// One per key and plugin.
    pub key: String,
    pub style: AttentionStyle,
    pub color: Color,
    /// Pulses (or bounces) before it stays lit; 0: for ever.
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
    let style = match string("style")? {
        None => AttentionStyle::default(),
        Some(s) => AttentionStyle::from_name(&s).ok_or_else(|| {
            err(format!(
                "style: expected 'pulse', 'bounce', 'badge' or 'glow', got {s:?}"
            ))
        })?,
    };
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
        style,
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
        assert_eq!(a.style, AttentionStyle::Pulse);
        assert_eq!(a.color, Color::Theme(crate::ui::ThemeColor::Accent));
        assert_eq!((a.pulses, a.reveal), (3, false));
        // Each one is another.
        assert_ne!(read_code("return {}").unwrap().serial, a.serial);
    }

    #[test]
    fn reading() {
        let a = read_code(
            "return { style = 'badge', color = '#e5a50a', pulses = 0, reveal = true, key = 'agent' }",
        )
        .unwrap();
        assert_eq!(a.style, AttentionStyle::Badge);
        assert_eq!(a.color, Color::Rgba(0xe5a50aff));
        assert_eq!((a.pulses, a.reveal, a.key.as_str()), (0, true, "agent"));
        assert_eq!(read_code("return { pulses = 2.0 }").unwrap().pulses, 2);
        let glow = read_code("return { style = 'glow' }").unwrap();
        assert_eq!(glow.style, AttentionStyle::Glow);
        let e = |code: &str| read_code(code).unwrap_err().to_string();
        assert!(e("return { style = 'shake' }").contains("style"));
        assert!(e("return { color = 'nope' }").contains("color"));
        assert!(e("return { pulses = -1 }").contains("pulses"));
        assert!(e("return { pulses = 1.5 }").contains("pulses"));
        assert!(e("return { reveal = 1 }").contains("reveal"));
        assert!(e("return { key = '' }").contains("key"));
        assert!(e("return { key = 3 }").contains("key"));
    }
}
