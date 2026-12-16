//! Declarative UI for plugins: a tree of rows, columns, grids, stacks
//! and components (`tree`), laid out with taffy (`layout`) and painted
//! with tiny-skia and cosmic-text (`paint`), canvases included
//! (`canvas`). It runs on the worker (`Assets::ui`, `Assets::ui_icon`):
//! a plugin's tree goes in, an image and the rects of the nodes the
//! host tracks come out.
//!
//! The tree is plain data and knows nothing of Lua; wl-shell-lua builds
//! it from a plugin's `shell.ui` constructors. Colors are the theme's by
//! default (`Theme`, from the host's appearance), so a tree looks native
//! without styling anything.

pub mod anim;
pub mod canvas;
pub mod event;
pub mod images;
pub mod layout;
mod markup;
pub mod paint;
mod time;
pub mod tree;

pub use anim::{Player, Sheet, render_sheet};
pub use canvas::{Cap, Cmd, ImageSource, Ink, Seg};
pub use event::{PopupEvent, Swipe};
pub use layout::{Bounds, Laid, Rect};
pub use paint::{
    Caret, FieldInfo, Glass, Hit, LivePart, NoResources, Rendered, Request, Resources, State,
    render,
};
pub use time::unix_now;
pub use tree::{
    Align, Border, BoxVariant, ButtonVariant, Color, DragSpec, Drive, Easing, Edges, Fit, Frames,
    Handlers, IconShadow, Justify, Kind, Layout, Length, Live, Look, Node, Place, Shown, TextAlign,
    TextStyle, Theme, ThemeColor, Track,
};
