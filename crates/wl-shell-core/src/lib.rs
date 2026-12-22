//! The Wayland runtime shared by wl-shell programs. See [`shell`] for how a
//! program plugs in.

pub mod activation;
pub mod capture;
pub mod dmabuf;
pub mod dnd;
pub mod focus;
pub mod frame_clock;
pub mod globals;
pub mod input;
pub mod list;
pub mod minimize;
pub mod mru;
pub mod output;
pub mod popup;
pub mod shell;
pub mod spawn;
pub mod stream;
pub mod toplevel;
pub mod windows;

pub use frame_clock::FrameClock;
pub use shell::{Core, Error, Program, Shell};

/// The version programs report (`--version`): `$WL_SHELL_VERSION` when
/// built, as packaging/build-debs.sh sets it from git (`0.1.0+3.gabc1234`),
/// else the workspace's version.
pub const VERSION: &str = match option_env!("WL_SHELL_VERSION") {
    Some(v) => v,
    None => env!("CARGO_PKG_VERSION"),
};

/// The crates programs build on, so they use the same versions.
pub mod reexports {
    pub use calloop;
    pub use smithay_client_toolkit;
    pub use wayland_client;
    pub use wayland_protocols;
}
