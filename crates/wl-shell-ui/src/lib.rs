//! Scene building blocks shared by wl-shell programs that draw in software
//! onto subsurfaces (wl-switcher, wl-dock, wl-wallpaper):
//!
//! - [`anim`]: springs, for everything that moves.
//! - [`geom`]: rects in logical pixels, and their rounding for the protocol.
//! - [`sub`]: a sync subsurface with a viewport and an alpha multiplier.
//! - [`cache`]: ready shm buffers for icons, labels and shapes.
//! - [`shapes`]: panels, rounded rects, dots and card shadows, and how they
//!   are placed on subsurfaces.
//! - [`card`]: window preview cards: a capture's frames, and the card's
//!   subsurfaces with its shadow.
//! - [`field`]: a one-line text field's text, caret, selection and keys.
//! - [`tree`]: a plugin's UI tree on screen (`TreeView`): its painting,
//!   live layers, frame sheets ([`tree::anim`]) and interaction.
//! - [`screenshot`]: outputs captured once, taken whole or selected on
//!   overlays (wl-note's and wl-dock's screenshots).

pub mod anim;
pub mod cache;
pub mod card;
pub mod field;
pub mod geom;
pub mod screenshot;
pub mod shapes;
pub mod sub;
pub mod tree;

pub use anim::{Spring, lerp};
pub use cache::Cache;
pub use geom::{IRect, Rect};
pub use shapes::{Shape, ShapeKey};
pub use sub::Sub;
