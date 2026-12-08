//! Widgets' animated canvases over dock tiles (view.rs). The frame
//! sheets and the pacing are wl-shell-ui's (`tree::anim`), shared with
//! the trees in popups, banners and areas; these are the tiles' limits.

pub use wl_shell_ui::tree::anim::{Pacer, Sheets, now};

/// The most frames a second on dock tiles.
pub const TILE_FPS: f64 = 30.0;
/// The most layers a tile plays: its animated canvases, and the still
/// leaves over them.
pub const MAX_PER_TILE: usize = 8;
