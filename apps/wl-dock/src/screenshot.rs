//! Screenshots plugins ask for (`shell.screenshot{…}`), taken with
//! wl-shell-ui's screenshot (the one wl-note's notes get theirs from):
//! app.rs closes the dock's popups, captures the outputs once they are
//! gone, and then takes one output whole (`'screen'`) or puts up the
//! overlays to draw an area on (`'area'`). The PNG is encoded and
//! written on a thread of its own (`save`); the plugin hears where it
//! went, or why there is none, as the reply to an ask.

use std::io::Write;
use std::path::Path;
use std::time::Duration;

use wl_shell_ui::screenshot::{self, Options, Taken};

use crate::app::WlDock;

/// How long the dock's popups get to go before the outputs are
/// captured.
pub const HIDE_WAIT: Duration = Duration::from_millis(200);
/// How long the outputs' frames may take.
pub const CAPTURE_WAIT: Duration = Duration::from_secs(3);

/// Who asked for a screenshot, and what for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Asked {
    pub instance: String,
    pub ask: u64,
    pub request: wl_shell_lua::Screenshot,
}

pub type Shot = screenshot::Screenshot<WlDock, Asked>;

pub fn options() -> Options {
    Options {
        namespace: "wl-dock-screenshot".into(),
        ok: "✓ Save".into(),
    }
}

/// The output (by key) a whole-screen shot takes: the one `named`,
/// else the `focused` window's, else the first of `outputs`.
pub fn pick_output(
    named: Option<&str>,
    focused: Option<&str>,
    outputs: &[String],
) -> Option<String> {
    if let Some(named) = named {
        return Some(named.to_string());
    }
    (focused.filter(|f| outputs.iter().any(|o| o == f)))
        .or(outputs.first().map(String::as_str))
        .map(str::to_string)
}

/// `taken` as a PNG, written to `path` (its folder made, the file
/// replaced through a temporary one beside it): the PNG.
pub fn save(taken: &Taken, path: &Path) -> Result<Vec<u8>, String> {
    let png = screenshot::png(&taken.rgb, taken.width, taken.height)
        .map_err(|e| format!("encoding: {e}"))?;
    let shown = path.display();
    let dir = path
        .parent()
        .ok_or_else(|| format!("{shown}: not a file"))?;
    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let name = path
        .file_name()
        .ok_or_else(|| format!("{shown}: not a file"))?;
    let tmp = dir.join(format!(
        ".{}.{}.tmp",
        name.to_string_lossy(),
        std::process::id()
    ));
    let written = std::fs::File::create(&tmp)
        .and_then(|mut f| f.write_all(&png).and_then(|()| f.sync_all()))
        .and_then(|()| std::fs::rename(&tmp, path));
    if let Err(e) = written {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("{shown}: {e}"));
    }
    Ok(png)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_output_a_screen_takes() {
        let outputs = ["eDP-1".to_string(), "DP-1".to_string()];
        assert_eq!(
            pick_output(Some("HDMI-A-1"), Some("DP-1"), &outputs).as_deref(),
            Some("HDMI-A-1")
        );
        assert_eq!(
            pick_output(None, Some("DP-1"), &outputs).as_deref(),
            Some("DP-1")
        );
        // A focused window on an output that is gone: the first.
        assert_eq!(
            pick_output(None, Some("DP-9"), &outputs).as_deref(),
            Some("eDP-1")
        );
        assert_eq!(pick_output(None, None, &outputs).as_deref(), Some("eDP-1"));
        assert_eq!(pick_output(None, None, &[]), None);
    }

    #[test]
    fn saving_makes_the_folder() {
        let dir = std::env::temp_dir().join(format!("wl-dock-shot-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("Screenshots/a b.png");
        let taken = Taken {
            rgb: vec![255, 0, 0, 0, 0, 255],
            width: 2,
            height: 1,
            output: "DP-1".into(),
        };
        let png = save(&taken, &path).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), png);
        assert!(png.starts_with(b"\x89PNG"));
        // Nothing else is left beside it.
        let names: Vec<_> = std::fs::read_dir(dir.join("Screenshots"))
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, ["a b.png"]);
        // A folder that can't be made.
        std::fs::write(dir.join("file"), "").unwrap();
        assert!(save(&taken, &dir.join("file/x.png")).is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
