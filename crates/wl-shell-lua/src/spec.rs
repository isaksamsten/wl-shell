//! What the host asks the runtime to run.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::channel::InstanceId;

/// Where a plugin's code comes from.
#[derive(Clone, Debug, PartialEq)]
pub enum Source {
    /// A file, read on every (re)start.
    File(PathBuf),
    /// Code built into the host (a bundled plugin).
    Code { name: String, code: Arc<str> },
}

impl Source {
    /// The file, if it is one (to watch, and to reload).
    pub fn path(&self) -> Option<&Path> {
        match self {
            Source::File(p) => Some(p),
            Source::Code { .. } => None,
        }
    }

    /// The chunk name in Lua's messages.
    pub(crate) fn chunk_name(&self) -> String {
        match self {
            Source::File(p) => format!("@{}", p.display()),
            Source::Code { name, .. } => format!("@{name}.lua (bundled)"),
        }
    }

    /// The folder `require` loads modules from.
    pub(crate) fn dir(&self) -> Option<PathBuf> {
        self.path()?.parent().map(Path::to_path_buf)
    }
}

/// What an instance is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    /// A widget placement: always set up.
    Widget,
    /// A `[plugin.<name>]` table: holds the plugin's launcher
    /// capabilities, takes its messages, owns its bus names and runs a
    /// background plugin, so it is only set up (and kept) if it declares
    /// actions, sources, topics or services, or has a `setup` and no
    /// widget hooks ([`Capabilities::kept`](crate::Capabilities::kept)).
    Plugin,
}

/// The app a widget backs (`dock.app`), by every name the dock knows it
/// by: they differ between Wayland, desktop files and services.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AppInfo {
    /// The dock's app ID: the `[app.<id>]` key and the item's key.
    pub id: String,
    /// The ID of the desktop entry it matched, without `.desktop`.
    pub desktop: Option<String>,
    /// That entry's `StartupWMClass`.
    pub wm_class: Option<String>,
    /// The display name (else the ID).
    pub name: Option<String>,
}

impl AppInfo {
    /// An app known by its ID alone.
    pub fn new(id: impl Into<String>) -> Self {
        AppInfo {
            id: id.into(),
            ..Default::default()
        }
    }
}

/// One plugin state to run.
#[derive(Clone, Debug, PartialEq)]
pub struct InstanceSpec {
    pub id: InstanceId,
    /// The plugin's name, for messages.
    pub plugin: String,
    pub source: Source,
    pub role: Role,
    /// The app a widget backs (`dock.app`); None for a standalone widget
    /// or a plugin table. What [`Runtime::set_app`](crate::Runtime::set_app)
    /// learns later goes over it.
    pub app: Option<AppInfo>,
    /// Passed to `setup(opts)`.
    pub options: serde_json::Value,
    /// Lua instructions per hook call.
    pub budget: u64,
    /// A widget placement that uses the state of its plugin's
    /// [`Role::Plugin`] instance (instead of one of its own) if that
    /// plugin is a service
    /// ([`Capabilities::service`](crate::Capabilities::service)), so a
    /// plugin that is both a widget and a service runs once. Its own
    /// options don't count then. Until that instance has loaded, it
    /// waits; without one, or if the plugin isn't a service, it runs its
    /// own state as any placement does.
    pub shared: bool,
}
