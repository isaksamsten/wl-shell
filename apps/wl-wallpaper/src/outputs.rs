//! `wl-wallpaper outputs`: the outputs, what a config can call them, and
//! what each shows in either scheme.

use std::path::Path;

use wayland_client::Proxy;
use wl_shell_config::output::Ident;
use wl_shell_config::{ConfigFile, Scheme};

use crate::config::{self, Config};
use crate::resolve::resolve;
use crate::state::{self, State};

/// One output, as listed.
pub struct Row {
    pub key: String,
    pub ident: Ident,
    pub scale: i32,
    pub size: Option<(i32, i32)>,
    /// The `wl_output` version.
    pub version: u32,
}

/// Connect, list the outputs and describe them against the config and
/// the overrides.
pub fn run(explicit: Option<&Path>) -> Result<String, String> {
    let config = Config::read(explicit).map_err(|e| format!("config: {e}"))?;
    let state = match state::dir() {
        Some(dir) => {
            let (state, warnings) = State::load(&dir.join(state::FILE));
            for w in warnings {
                wl_shell_log::warn!("{w}");
            }
            state
        }
        None => State::default(),
    };
    let outputs = wl_shell_core::output::list().map_err(|e| e.to_string())?;
    let rows: Vec<Row> = outputs
        .iter()
        .map(|o| Row {
            key: o.key.clone(),
            ident: config::ident(&o.ident),
            scale: o.scale,
            size: o.logical_size,
            version: o.wl.version(),
        })
        .collect();
    Ok(report(&config, &state, &rows))
}

/// What `ident` shows in `scheme`, and whether an override says so.
fn shows(config: &Config, state: &State, ident: &Ident, scheme: Scheme) -> Option<String> {
    let w = resolve(config, state, ident, scheme)?;
    let set = match state.lookup(scheme, ident) {
        Some(_) => ", set",
        None => "",
    };
    Some(format!("{} ({}{set})", w.source, w.fit.name()))
}

/// Two lines per output: what it is, then the `[outputs.…]` tables that
/// match it and its wallpapers.
pub fn report(config: &Config, state: &State, rows: &[Row]) -> String {
    if rows.is_empty() {
        return "no outputs\n".into();
    }
    let width = rows
        .iter()
        .map(|r| r.key.chars().count())
        .max()
        .unwrap_or(0);
    let mut out = String::new();
    for row in rows {
        let ident = &row.ident;
        let description = match &ident.description {
            Some(d) => format!("\"{d}\""),
            None => "-".into(),
        };
        let make_model = match ident.make_model() {
            m if m.is_empty() => "-".into(),
            m => m,
        };
        let size = match row.size {
            Some((w, h)) => format!("{w}x{h}"),
            None => "-".into(),
        };
        out.push_str(&format!(
            "{:<width$}  {description}  {make_model}  {size} @{}  v{}\n",
            row.key, row.scale, row.version
        ));
        out.push_str(&format!("{:<width$}  ", ""));
        for pattern in config.outputs.matched(ident) {
            out.push_str(&format!("[outputs.{:?}] ", pattern.as_str()));
        }
        let dark = shows(config, state, ident, Scheme::Dark);
        let light = shows(config, state, ident, Scheme::Light);
        let result = match (dark, light) {
            (Some(dark), Some(light)) if dark == light => dark,
            (Some(dark), Some(light)) => format!("dark: {dark}, light: {light}"),
            _ => "disabled".into(),
        };
        out.push_str(&format!("→ {result}\n"));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::Value;

    fn row(key: &str, description: &str, make: &str, model: &str) -> Row {
        Row {
            key: key.into(),
            ident: Ident {
                name: Some(key.into()),
                description: Some(description.into()),
                make: make.into(),
                model: model.into(),
            },
            scale: 2,
            size: Some((2560, 1440)),
            version: 4,
        }
    }

    fn rows() -> Vec<Row> {
        vec![
            row(
                "DP-2",
                "Dell Inc. DELL U2720Q 8XYZ123 (DP-2)",
                "Dell Inc.",
                "DELL U2720Q",
            ),
            row("eDP-1", "BOE 0x0BCA Unknown (eDP-1)", "BOE", "0x0BCA"),
        ]
    }

    #[test]
    fn lists_outputs_and_their_wallpapers() {
        let c = <Config as ConfigFile>::parse(
            r#"
            [appearance]
            image = "/dark.jpg"
            [appearance.light]
            image = "/light.jpg"
            fit = "contain"
            [outputs."Dell*"]
            fit = "fill"
            [outputs.eDP-1]
            enabled = false
            "#,
        )
        .unwrap();
        let mut s = State::default();
        s.set(Scheme::Dark, None, Value::Color(0x102030ff));
        let text = report(&c, &s, &rows());
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 4, "{text}");
        assert!(
            lines[0].starts_with("DP-2 ") && lines[0].ends_with("2560x1440 @2  v4"),
            "{text}"
        );
        assert!(
            lines[1].ends_with(
                "[outputs.\"Dell*\"] → dark: #102030 (fill, set), light: /light.jpg (fill)"
            ),
            "{text}"
        );
        assert!(
            lines[3].ends_with("[outputs.\"eDP-1\"] → disabled"),
            "{text}"
        );
    }

    #[test]
    fn same_in_both_schemes_once() {
        let text = report(&Config::default(), &State::default(), &rows());
        assert_eq!(text.lines().nth(1).unwrap().trim(), "→ #000000 (cover)");
        assert_eq!(
            report(&Config::default(), &State::default(), &[]),
            "no outputs\n"
        );
    }
}
