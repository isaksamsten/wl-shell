//! Lua plugins for wl-shell programs: one runtime for the dock's widgets
//! now and the launcher's actions and sources later. It knows nothing
//! about docks or launchers: a plugin declares what it provides
//! ([`caps`]), and the host asks for it over one request channel
//! ([`channel`]).
//!
//! - [`Runtime`]: Lua 5.4 states (one per [`InstanceSpec`]) on a small
//!   thread pool, with a timer thread. Each state runs on one thread at a
//!   time, its jobs in order: loading, the host's requests, timers, and
//!   lines from its processes. The host reads [`Event`]s from a sink it
//!   gives; it never waits on Lua.
//! - Lifecycle: a state loads its file and runs `setup(opts)`. Every hook
//!   call has an instruction budget; a state that overruns it (or runs
//!   out of memory, or fails in `setup`) is dropped and restarted with
//!   backoff. A file that doesn't compile waits for [`Runtime::reload`],
//!   which the host calls when the file changes.
//! - Sandbox: the base library without `dofile` and `loadfile`, `load`
//!   for text chunks only, `string`, `table`, `math`, `utf8`,
//!   `coroutine`, and `os` with `clock`, `date`, `difftime`, `getenv` and
//!   `time`. No `io`, `debug` or `package`; `require` loads modules as
//!   Lua does with `?.lua;?/init.lua` (see [`modules`]) along the host's
//!   search path ([`Settings::dirs`], [`Runtime::set_dirs`]); nothing is
//!   built in. `print` goes to the host's log.
//! - Host functions, in one table under the global `shell`, with
//!   `host` saying which host it is ([`Settings::host`]):
//!   `redraw()`, `invalidate()`, `timer(ms, fn)`, `every(ms, fn)`,
//!   `spawn(argv, {on_line, on_exit})`, `run(argv)`, `json.decode`,
//!   `json.encode`, `read(path)`, `write(path, text)`, `list(path,
//!   opts)`, `md5(s)`, `clipboard(text)`, `raise(app, title)`, `span(s)` and
//!   `now()` (see `host.rs`), `watch(path, fn, opts)` (see `watch.rs`),
//!   `app` (the app a widget backs, by its names, nil for a standalone
//!   one; see [`AppInfo`]), the `dbus` client and services (see `dbus.rs`
//!   and `service.rs`), time
//!   zones as `tz.find`, `tz.system`, `tz.time`, `tz.date` and
//!   `tz.vtimezone` (see
//!   `tz.rs`), the `ui`
//!   constructors and the `theme`'s color names (see [`ui`]).
//! - Widgets answer `label()` and `icon(tile)`: an icon is a [`ui::Node`]
//!   tree, built from what the hook returned on the plugin's thread. A
//!   standalone widget's item also hears its clicks (`on_click(button)`)
//!   and the wheel (`on_scroll(dir, output)`), and an app's widget hears
//!   `on_app()` when `shell.app` changes. A desktop widget (wl-wallpaper's)
//!   answers `desktop(frame)` with its tree ([`Frame`]: its box, scale,
//!   output, and the contrast of the wallpaper under it), or with
//!   `ui.items{ ... }`: trees with keys and places of their own
//!   ([`DesktopItem`], [`Reply::DesktopItems`]), which the user may move
//!   (`on_move(key, x, y, output)`, [`RequestKind::DesktopMove`]) and the
//!   host moves on springs between lists (`animate`, `from`, `parent`,
//!   `grow`, [`Leaving`]), some of them drop targets (`target`); its
//!   nodes hear their events ([`RequestKind::DesktopInteraction`]), and
//!   the widget clicks and the wheel outside them (`on_click(button,
//!   output, item)`, [`RequestKind::DesktopClick`]; `on_scroll(dir,
//!   output, item)`, [`RequestKind::DesktopScroll`]), and when it is seen
//!   or hidden (`on_visible(on, output)`, [`RequestKind::DesktopVisible`]).
//! - Launcher actions: the host looks up the ones whose `when` holds for
//!   a [`Subject`] in the [`Registry`] (in Rust), asks for an action's
//!   `choices(s)` and runs its `run(s, choice)` (see `subject.rs`).
//! - Launcher sources: the host asks a source for its `items()` (a list
//!   it caches and ranks itself; `invalidate()` says it changed), or
//!   calls its `search(query, emit)` per query with a generation, which
//!   each [`Event::Emit`] carries back so the host drops what an older
//!   query emits; Enter runs `run(item)`. Items are [`Item`]s.
//! - Messages: a plugin declares `topics`, and the host sends it each
//!   [`Message`] on one as a [`RequestKind::Message`]; `on_message(msg,
//!   reply)` runs. An ask's reply (or that there is none) comes back as
//!   [`Event::Reply`] with the request's id; a host whose asker goes away
//!   sends [`RequestKind::Cancel`]. Plugins send messages with
//!   `emit(topic, payload)` and `ask(topic, payload, fn)`, which the host
//!   hears as [`Event::Message`] and routes (see `messages.rs`).
//! - D-Bus services: a plugin owns bus names (`bus:own`) and exports
//!   objects (`bus:export`); the bus thread serves them and hands each
//!   call to the plugin's thread. Over a reload its names and objects
//!   wait a few seconds for the new state, holding the calls to them.
//! - Attention: `attention{…}` and `attention.clear(key)` come to the
//!   host as [`Event::Attention`], keyed per plugin; a state that goes
//!   clears its own (see `attention.rs`).
//! - Banners and areas: `banner.show{…}` and `area.open{…}` (and their
//!   `close`) come to the host as [`Event::Banner`] and [`Event::Area`],
//!   keyed per plugin; the host asks for their trees
//!   ([`RequestKind::Tree`]), tells of their nodes' events
//!   ([`RequestKind::ViewInteraction`]) and of their closing by
//!   themselves ([`RequestKind::Closed`]). A state that goes closes its
//!   own (see `views.rs`).
//! - Screenshots: `screenshot(opts, fn)` comes to the host as
//!   [`Event::Screenshot`] (checked: a [`Screenshot`]); the host takes it
//!   and answers `fn` as it answers an ask, with
//!   [`RequestKind::Replied`] (see `screenshot.rs`).
//! - A `[plugin.<name>]` table ([`Role::Plugin`]) is set up and kept if
//!   it has launcher actions or sources, takes messages, or declares bus
//!   names (`services`); a shared widget placement
//!   ([`InstanceSpec::shared`]) of a plugin that takes messages or owns
//!   names uses that state instead of starting its own.

mod attention;
mod caps;
pub mod channel;
mod dbus;
mod host;
mod md5;
mod messages;
pub mod modules;
mod runtime;
mod screenshot;
mod service;
mod spec;
mod state;
mod subject;
mod tz;
pub mod ui;
mod views;
mod watch;
mod windows_zones;

pub use attention::{Attention, MAX_ATTENTIONS, MAX_TARGETS};
pub use caps::{
    API, ActionDecl, Capabilities, PopupOn, Registry, SourceDecl, Span, Spans, WidgetCaps,
};
pub use channel::{
    Answer, Axis, Backdrop, DesktopItem, Frame, InstanceId, ItemFrame, Leaving, MAX_DESKTOP_ITEMS,
    MAX_HOPS, MAX_ITEM_DELAY, Message, MessageReply, Pending, Reply, Request, RequestId,
    RequestKind, Ticket, Tile, Topic, Toward, topic_ok,
};
pub use runtime::{Event, Runtime, Settings};
pub use screenshot::{CANCELLED as SHOT_CANCELLED, Screenshot, ShotMode, shot_json};
pub use spec::{AppInfo, InstanceSpec, Role, Source};
pub use subject::{
    Choice, Item, ItemKind, MAX_CHOICES, MAX_ITEMS, MAX_RESULTS, Subject, SubjectKind,
    SubjectWindow, When, glob,
};
pub use views::{Area, AreaKind, Banner, BannerKind, BannerPriority, MAX_AREAS, MAX_BANNERS, View};
