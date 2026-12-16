//! Screenshots: a plugin asks the host to take one, and hears where it
//! went. The runtime only checks and carries the request; how it is
//! taken (an overlay to draw an area on, the output's frame) and saved
//! is the host's business.
//!
//! | Function              | Does                                                         |
//! | --------------------- | ------------------------------------------------------------ |
//! | `screenshot(opts, fn)` | Asks for a screenshot; `fn(shot, nil)` gets it, `fn(nil, why)` that there is none. |
//!
//! `screenshot{ mode = 'area', output = 'DP-1', path = '~/Pictures/a.png',
//! copy = false }`: `mode` `'area'` (the user draws the area, on any
//! output; the default) or `'screen'` (one output whole, at once);
//! `output` the connector of the output a `'screen'` takes (default:
//! the host's pick, such as the focused one); `path` where the PNG goes
//! (`~/` expands; required, absolute, folders are made); `copy` to put
//! it on the clipboard too. The host answers through the callback, as
//! it answers an ask ([`Event::Screenshot`] carries the id;
//! [`RequestKind::Replied`](crate::RequestKind::Replied) the result):
//! `shot` is `{ path =, width =, height =, output = }`, and `why` says
//! `'cancelled'` when the user cancelled, else what went wrong (one is
//! being taken already, the compositor can't capture, the file couldn't
//! be written).

use std::path::PathBuf;

use mlua::{Function, Lua, Table, Value};

use crate::host::expand;
use crate::messages::{ASKS, next_ask};
use crate::runtime::Event;
use crate::state::host;

/// What a screenshot takes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ShotMode {
    /// The user draws an area, on any output (or clicks one whole).
    #[default]
    Area,
    /// One output whole, at once.
    Screen,
}

/// A screenshot a plugin asked for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Screenshot {
    pub mode: ShotMode,
    /// The connector of the output a `Screen` takes; None: the host's
    /// pick.
    pub output: Option<String>,
    /// Where the PNG goes: absolute.
    pub path: PathBuf,
    /// Put it on the clipboard too.
    pub copy: bool,
}

/// What came of a screenshot, as the host replies it (`shot` in the
/// callback).
pub fn shot_json(
    path: &std::path::Path,
    width: u32,
    height: u32,
    output: &str,
) -> serde_json::Value {
    serde_json::json!({
        "path": path.to_string_lossy(),
        "width": width,
        "height": height,
        "output": output,
    })
}

/// The reason a screenshot the user cancelled has none.
pub const CANCELLED: &str = "cancelled";

/// Add `screenshot` to `ns`.
pub(crate) fn install(lua: &Lua, ns: &Table) -> mlua::Result<()> {
    ns.set(
        "screenshot",
        lua.create_function(|lua, (opts, f): (Table, Function)| {
            let request =
                parse(&opts).map_err(|e| mlua::Error::runtime(format!("screenshot: {e}")))?;
            let id = next_ask();
            let asks: Table = lua.named_registry_value(ASKS)?;
            asks.set(id, f)?;
            let host = host(lua)?;
            host.link.emit(Event::Screenshot {
                instance: host.instance.clone(),
                ask: id,
                request,
            });
            Ok(())
        })?,
    )
}

fn string(opts: &Table, key: &str) -> Result<Option<String>, String> {
    match opts.get::<Value>(key).map_err(|e| e.to_string())? {
        Value::Nil => Ok(None),
        Value::String(s) => Ok(Some(s.to_string_lossy())),
        v => Err(format!("{key}: expected a string, got {}", v.type_name())),
    }
}

fn parse(opts: &Table) -> Result<Screenshot, String> {
    let mode = match string(opts, "mode")?.as_deref() {
        None | Some("area") => ShotMode::Area,
        Some("screen") => ShotMode::Screen,
        Some(m) => return Err(format!("mode: expected 'area' or 'screen', got {m:?}")),
    };
    let output = string(opts, "output")?
        .filter(|o| !o.is_empty())
        .map(|o| match o.len() <= 255 && !o.contains('\0') {
            true => Ok(o),
            false => Err("output: not an output's name".to_string()),
        })
        .transpose()?;
    let Some(path) = string(opts, "path")? else {
        return Err("path: required".into());
    };
    if path.contains('\0') {
        return Err("path: not a path".into());
    }
    let path = expand(&path);
    if !path.is_absolute() || path.file_name().is_none() {
        return Err(format!(
            "path: expected an absolute file path, got {path:?}"
        ));
    }
    let copy = match opts.get::<Value>("copy").map_err(|e| e.to_string())? {
        Value::Nil => false,
        Value::Boolean(b) => b,
        v => return Err(format!("copy: expected a boolean, got {}", v.type_name())),
    };
    Ok(Screenshot {
        mode,
        output,
        path,
        copy,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parsed(code: &str) -> Result<Screenshot, String> {
        let lua = Lua::new();
        let t: Table = lua.load(code).eval().unwrap();
        parse(&t)
    }

    #[test]
    fn requests() {
        assert_eq!(
            parsed("return { path = '/tmp/a.png' }"),
            Ok(Screenshot {
                mode: ShotMode::Area,
                output: None,
                path: "/tmp/a.png".into(),
                copy: false,
            })
        );
        assert_eq!(
            parsed("return { mode = 'screen', output = 'DP-1', path = '/tmp/b.png', copy = true }"),
            Ok(Screenshot {
                mode: ShotMode::Screen,
                output: Some("DP-1".into()),
                path: "/tmp/b.png".into(),
                copy: true,
            })
        );
        if let Some(home) = std::env::var_os("HOME") {
            let s = parsed("return { path = '~/Pictures/c.png' }").unwrap();
            assert_eq!(s.path, PathBuf::from(home).join("Pictures/c.png"));
        }
        assert!(parsed("return {}").unwrap_err().contains("path"));
        assert!(
            parsed("return { path = 'rel.png' }")
                .unwrap_err()
                .contains("absolute")
        );
        assert!(
            parsed("return { path = '/' }")
                .unwrap_err()
                .contains("absolute")
        );
        assert!(
            parsed("return { path = '/a', mode = 'window' }")
                .unwrap_err()
                .contains("mode")
        );
        assert!(
            parsed("return { path = '/a', copy = 1 }")
                .unwrap_err()
                .contains("copy")
        );
    }
}
