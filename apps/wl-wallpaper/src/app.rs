//! The daemon: a surface per output, kept showing what `resolve` says, and
//! everything that changes that: outputs, the desktop's scheme, the
//! config and state files, the image files, and requests on the socket.
//!
//! Every change only marks the app dirty; after each dispatch, a dirty app
//! resolves every output again and loads what changed (`sync`).
//!
//! Desktop widgets (`[desktop.*]`) are trees from Lua plugins (widgets.rs)
//! painted on subsurfaces of each output's wallpaper root (a `TreeView`
//! each), placed by desktop.rs. The plugin runtime and the painting
//! worker only run while there are placements. Each widget's theme
//! follows the wallpaper under it (contrast.rs), measured from what the
//! output shows; a new wallpaper waits (`Staged`) until the widgets are
//! drawn for it, at most `widgets::TREE_TIMEOUT`, so they change colors
//! with the first frame of its fade. Dims are painted into the
//! wallpaper's buffer by the loader.
//!
//! Glass boxes are painted from a blurred copy of the wallpaper buffer
//! (`Buffer::glass`), made by the loader with it while a widget on the
//! output has had glass in its tree (so a widget that hides and comes
//! back doesn't make the wallpaper again). It is the staged wallpaper's,
//! if any, so glass changes with the fade; a widget with glass waits
//! while its wallpaper's glass is on its way, and isn't moved before it
//! is painted where it goes.
//!
//! The pointer: the root takes it only at the widgets that do (a node
//! that takes the pointer or hovers, or `on_click` or `on_scroll`), as
//! shown, so a click beside them isn't the wallpaper's. Events go to the
//! widget under the pointer, or the one a button is held on
//! (pointer.rs), in its tree's coordinates: its `TreeView` keeps hover,
//! presses, drags and scroll areas, and what its nodes' handlers are to
//! hear goes to the plugin (`Widgets::interact`), with an activation
//! token for clicks. A click or the wheel outside its nodes goes to its
//! `on_click(button, output)` or `on_scroll(dir, output)`.
//!
//! What moves on a widget (live layers, animated canvases, `ui.time`) is
//! ticked by its `TreeView`'s timer, paced by the widget's own frame
//! callbacks (on its tree's subsurface, not the root), and only
//! presented, without syncing everything. Those callbacks also say
//! whether it is seen (seen.rs): stopped for 2 s, its plugin hears
//! `on_visible(false)`, and it ticks no more until they come again.
//!
//! The dashboard (dashboard.rs) is a layer surface per output above the
//! windows, made when asked for (`wl-wallpaper dashboard`) and dropped
//! once it has gone out. While it is there, the widgets that show on it
//! (`show = "dashboard"` or `"both"`) are on its root instead of the
//! wallpaper's (`Desk::parent`), presented zoomed and faded as it comes
//! and goes; those only on it are on no surface while it is closed, and
//! not seen. Its veil is the wallpaper's glass picture, so the wallpaper
//! has one while there is a dashboard. Escape, or a click beside its
//! widgets, sends it away.
//!
//! Items: a placement whose plugin returns `ui.items{ ... }` is an area
//! (its box, laid out by desktop.rs but taking no room where widgets
//! stack), with no tree of its own; each of its items is a `Desk` of its
//! own (`Desk::item`), with its own subsurface, view, contrast, glass,
//! frame callbacks and input rect, placed in the area by items.rs (from
//! its fractions, or by the host's flow around the widgets). Items are
//! below every widget (`restack`), in config order, then list order,
//! then the order they were moved in. A left press on a movable item,
//! where none of its nodes keeps presses, moves it once the pointer goes
//! `pointer::MOVE_START`: its click is off, and each step only puts its
//! subsurface somewhere else, kept in its area, paced by its frame
//! callbacks (no Lua, no painting). On release it stays where it was
//! dropped until the next list says otherwise, is measured there, and
//! its plugin hears `on_move`. The pointer leaving without a release,
//! the plugin reloading, or the item going from the list end the move
//! where it is, without `on_move`.
//!
//! Motion: from one list to the next, items move on springs
//! (motion.rs), never asking the plugin or painting: each step only
//! places, scales (a viewport per subsurface) and fades (an alpha per
//! subsurface) the buffers each item has for where it ends, and commits
//! the root, paced by the root's frame callbacks (and the dashboard's)
//! and moved on by the time since the last step (`fly`). An item that
//! `animate`s springs to a new place or size; one shown the first time
//! comes in from its `from` (another item's rect, or an offset); one on
//! a `parent` is placed `at` from its corner and rides along wherever
//! that shows (its motion is in its parent's space); one that went from
//! the list leaves as the list's `leaving` says (back to its `from` by
//! default), fading, and goes once it is out. Each waits its `delay`
//! first. Items in flight take no pointer, and the input region is set
//! again once all are at rest. `[widgets] animations = false` makes
//! every change a jump. The frame tells the plugin where its items rest
//! (`frame.items[key].rect`, `area`) and where the anchored widgets are
//! (`frame.widgets`), from the area's corner.
//!
//! Growing: an item that `grow`s (out of its `from`, an item) has its
//! root box alone painted on every step it moves, on a layer of its own
//! under its tree (`GrowLayer`, `grow_layers`), at the size it shows at,
//! with the glass where it is; its tree, painted once at its own size,
//! is hidden meanwhile and fades in over the box once it rests
//! (`Growth`), and the layer goes. Leaving, its tree fades out first and
//! the box shrinks. This is the only motion that paints.
//!
//! Drop targets: while an item is moved, the item that is a `target`
//! under its center (of its placement, not on it) is held hovered
//! (`hold_target`, `TreeView::hold_hover`), without the plugin. An item
//! on a parent that the user moves leaves it until the next list: it is
//! where it was dropped, and in nobody's way.
//!
//! Depth (`[depth] enabled`): the wallpapers' depth maps are loaded with
//! them (`want_maps`; `Mapper` makes those missing), and a widget (or an
//! item that asks for it) whose placement has `behind` goes behind what
//! is near under it, if that looks right (`choose_depths`). It is then
//! lowest, the farthest first, with the cutout of the wallpaper right
//! above it (cutout.rs), remade with what the root shows in the same
//! commits (`cut_out`). One with glass, in motion, on a parent or on the
//! dashboard is in front. A staged wallpaper waits for its map if that
//! is being read, never for one being made.
//!
//! Places per scheme (`[desktop.<name>.dark]`, `.light`): the widgets are
//! laid out for the scheme of the wallpaper shown (`Out::places`), which
//! changes once the other one is staged, so they move as its fade
//! starts. A wallpaper's dims are where the widgets are with it.

use std::collections::{HashMap, HashSet};
use std::os::fd::AsFd;
use std::path::PathBuf;
use std::rc::{Rc, Weak};
use std::sync::Arc;
use std::time::{Duration, Instant};

use calloop::timer::{TimeoutAction, Timer};
use calloop::{RegistrationToken, channel};
use smithay_client_toolkit::seat::keyboard::{KeyEvent, Keysym};
use smithay_client_toolkit::seat::pointer::{PointerEvent, PointerEventKind};
use smithay_client_toolkit::shell::wlr_layer::{LayerSurface, LayerSurfaceConfigure};
use wayland_client::protocol::{wl_output::WlOutput, wl_surface::WlSurface};
use wl_shell_config::desktop::DesktopScheme;
use wl_shell_config::output::{Ident, Pattern};
use wl_shell_config::{ConfigFile, Scheme, reload::mtime};
use wl_shell_core::{Core, Program, Shell};
use wl_shell_daemon::{Incoming, Listener, Reply, SharedImage};
use wl_shell_log::{info, warn};
use wl_shell_lua::Frame;
use wl_shell_lua::channel::{Activation, PopupEvent};
use wl_shell_render::Image;
use wl_shell_render::ui::{self, BoxVariant, Kind as NodeKind};
use wl_shell_render::worker::{Assets, Done};
use wl_shell_ui::IRect;
use wl_shell_ui::Rect as UiRect;
use wl_shell_ui::cache::{color_buffer, shm_buffer, shm_buffer_kept};
use wl_shell_ui::tree::{TreeOutput, TreeStyle, TreeView, next_tag};

use crate::config::{self, Config};
use crate::contrast::{self, Backdrop, Dim};
use crate::cutout::{self, Behind, MapState, Maps, Place};
use crate::dashboard::{self, Dashboard, Veil};
use crate::depth::{self, DepthMap, Painted, Split};
use crate::desktop::{self, Align, Anchor, Laid, Placement, Show};
use crate::ipc::WallpaperRequest;
use crate::items;
use crate::loader::{self, Blur, Key, Loaded, Loader, MapKey};
use crate::mapper::{self, Mapper};
use crate::motion::{self, Motion};
use crate::pointer::{self, DeskId, Pointer};
use crate::resolve::{Source, Wallpaper, resolve};
use crate::seen::Seen;
use crate::snapshot::{self, Layer};
use crate::state::{self, State, Value};
use crate::surface::{Buffer, Content, Kind, OutputSurface, Shown, Staged};
use crate::widgets::{self, Widgets};

/// Dims cover their widget's box rounded out to this grid (logical
/// pixels), so a tree that changes its size a little keeps its dim (and
/// the wallpaper its buffer).
const DIM_GRID: f64 = 16.0;
/// How far outside its box a dim fades out, logical pixels.
const DIM_FEATHER: f64 = 48.0;

/// A desktop widget on an output, an area for items, or an item.
struct Desk {
    /// Its placement's name, and its plugin instance.
    name: String,
    instance: String,
    anchor: Anchor,
    margin: [u32; 4],
    dim: f64,
    /// Its placement may go behind what is near, and whether it does.
    may_hide: bool,
    behind: Behind,
    /// On the desktop, the dashboard, or both.
    show: Show,
    /// Its plugin returns items: it is their area, with no tree.
    area: bool,
    /// One of its placement's items.
    item: Option<Item>,
    /// The root its tree is on: the wallpaper's, the dashboard's, or
    /// none (only on the dashboard, and that is closed).
    parent: Option<WlSurface>,
    laid: Laid,
    /// The scheme of the wallpaper under it (with hysteresis), and that
    /// wallpaper.
    scheme: Option<Scheme>,
    backdrop: Option<Backdrop>,
    /// Its tree has had a glass box (since its last tree without one).
    glass: bool,
    /// It has glass, and the wallpaper's is on its way: not shown yet.
    glass_wait: bool,
    /// Its tree, once the plugin drew one.
    view: Option<TreeView<WlWallpaper>>,
    /// Tells its view's timers from an earlier view's.
    view_id: u64,
    /// Painted since it was last presented.
    dirty: bool,
    /// Where its tree was last presented.
    at: Option<(f64, f64)>,
    /// An item: where it shows now (on its output, with its opacity),
    /// as its motion has it; and whether that isn't where it rests
    /// (`flight`), and wasn't when it was last presented.
    drawn: Option<(desktop::Rect, f64)>,
    flight: Option<(desktop::Rect, f64)>,
    was_flying: bool,
    /// A growing item (`Item::growth`): how opaque its tree is over its
    /// box (None: as its motion says), and its box alone, painted where
    /// it shows on every step (`grow_layers`).
    veil: Option<f64>,
    layer: Option<GrowLayer>,
    /// Whether it is seen, from its frame callbacks; kept from one view
    /// to the next, as its plugin was told.
    seen: Seen,
    /// Tells its timers from an earlier desk's of the same name.
    id: u64,
}

/// An item in its placement's area.
struct Item {
    key: String,
    tree: Arc<ui::Node>,
    movable: bool,
    /// The area it is in (logical pixels on its output).
    area: desktop::Rect,
    /// Its place in the list (fractions); None: the host's, or on its
    /// parent.
    at: Option<(f64, f64)>,
    /// The generation of the list it is from.
    generation: u64,
    /// Where the user dropped it (fractions), until a newer list.
    dropped: Option<(f64, f64)>,
    /// While it is moved: its top left corner when the move started,
    /// and now.
    moving: Option<((f64, f64), (f64, f64))>,
    /// Raised over its placement's other items by a move (the later the
    /// higher), until a newer list.
    lift: u64,
    /// How it moves (motion.rs): it springs to new places, where it comes
    /// in from, how long it waits (seconds), the item it is on (and
    /// where).
    animate: bool,
    from: Option<wl_shell_lua::Toward>,
    delay: f64,
    parent: Option<(String, (f64, f64))>,
    /// Its root box grows out of its `from` (`grow`), and it is a drop
    /// target (`target`).
    grow: bool,
    target: bool,
    /// It goes behind what is near, if its placement may.
    behind: bool,
    /// Its motion, once it was shown: in its parent's space (from the
    /// parent's top left corner) if it has one, else on the output.
    motion: Option<Motion>,
    /// It went from its list and is on its way out: no input, not in
    /// `frame.items`, gone once its motion ends.
    leaving: bool,
    /// A growing item, while its box moves or its tree fades over it.
    growth: Option<Growth>,
}

/// How long a growing item's tree takes to fade in over its box once
/// that is there, and out before it shrinks, seconds.
const GROW_FADE: f64 = 0.15;

/// Where a growing item (`grow`) is: its box alone moves (on its layer,
/// painted on every step), its tree hidden; at rest, its tree fades in
/// over the box; leaving, it fades out before the box shrinks.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Growth {
    Flying,
    In(Instant),
    Out(Instant),
}

impl Growth {
    /// How opaque the tree is at `now`.
    fn veil(self, now: Instant) -> f64 {
        let t =
            |at: Instant| (now.saturating_duration_since(at).as_secs_f64() / GROW_FADE).min(1.0);
        match self {
            Growth::Flying => 0.0,
            Growth::In(at) => t(at),
            Growth::Out(at) => 1.0 - t(at),
        }
    }

    /// Fading in from as opaque as `veil` is now.
    fn fade_in(veil: f64, now: Instant) -> Growth {
        Growth::In(before(now, veil.clamp(0.0, 1.0) * GROW_FADE))
    }

    /// Fading out from as opaque as `veil` is now.
    fn fade_out(veil: f64, now: Instant) -> Growth {
        Growth::Out(before(now, (1.0 - veil.clamp(0.0, 1.0)) * GROW_FADE))
    }

    /// The next step of an item that grows: whether it leaves, and
    /// whether its motion is at rest (after this step). None: it shows
    /// as any item.
    fn step(was: Option<Growth>, leaving: bool, settled: bool, now: Instant) -> Option<Growth> {
        let done = |at: Instant| now.saturating_duration_since(at).as_secs_f64() >= GROW_FADE;
        match (was, leaving) {
            (Some(Growth::Out(at)), true) if done(at) => Some(Growth::Flying),
            (Some(g @ Growth::Out(_)), true) => Some(g),
            (_, true) => Some(Growth::Flying),
            (_, false) if !settled => Some(Growth::Flying),
            (None, false) => None,
            (Some(Growth::Flying), false) => Some(Growth::In(now)),
            // Back before it went: in again from where it is.
            (Some(g @ Growth::Out(_)), false) => Some(Growth::fade_in(g.veil(now), now)),
            (Some(Growth::In(at)), false) if done(at) => None,
            (Some(g @ Growth::In(_)), false) => Some(g),
        }
    }
}

/// `seconds` before `now`.
fn before(now: Instant, seconds: f64) -> Instant {
    now.checked_sub(Duration::from_secs_f64(seconds.max(0.0)))
        .unwrap_or(now)
}

/// A growing item's box alone (`ui::Node::alone`), on a subsurface of
/// its own under the item's tree: painted (on the worker) at the size
/// it shows at, with the glass where it is, so the glass never swims.
struct GrowLayer {
    view: TreeView<WlWallpaper>,
    /// The root it is on.
    parent: WlSurface,
    /// What it was last painted for: its size, and where it was.
    painted: Option<desktop::Rect>,
}

/// An output with a wallpaper: its surface, and its backdrop's.
struct Out {
    output: WlOutput,
    /// The output's key (its connector name, mostly), and what config
    /// patterns are matched against.
    key: String,
    ident: Ident,
    scale: i32,
    wallpaper: Wallpaper,
    /// With `preload`, what the other scheme shows.
    other: Option<Wallpaper>,
    /// Before the surfaces, so their subsurfaces go first: the areas,
    /// their items, then the widgets.
    desks: Vec<Desk>,
    /// The dashboard, while it is there; before the surfaces, after the
    /// widgets that may be on it.
    dash: Option<Dashboard>,
    surfaces: Vec<OutputSurface>,
    /// A view went on a root, or items were raised or reordered: its
    /// subsurfaces are to be stacked again (`restack`).
    restack: bool,
    /// The scheme the widgets are placed for.
    places: Scheme,
    /// The desks behind something (by `Desk::id`), as stacked last.
    hidden: Vec<u64>,
    /// Items move (`fly`): when they were last stepped. Each step comes
    /// with a frame callback of the root.
    last_step: Option<Instant>,
}

pub struct WlWallpaper {
    /// `--config`, if given.
    explicit: Option<PathBuf>,
    config: Config,
    desktop: DesktopScheme,
    scheme: Scheme,
    state: State,
    /// The state file, if there is a state directory.
    state_path: Option<PathBuf>,
    outs: Vec<Out>,
    /// Surfaces the compositor closed: not made again until their output
    /// changes.
    closed: Vec<(WlOutput, Kind)>,
    loader: Option<Loader>,
    /// The depth maps of the wallpapers in use, and what makes them.
    maps: Maps,
    mapper: Option<Mapper>,
    /// Buffers shown somewhere, to share between outputs.
    buffers: HashMap<Content, Weak<Buffer>>,
    /// Asked of the loader, not back yet.
    in_flight: HashSet<Key>,
    /// Failed to load: not asked again until the file changes.
    failed: HashSet<Key>,
    /// The image files in use, watched.
    watches: HashMap<PathBuf, RegistrationToken>,
    listener: Option<Listener<WallpaperRequest>>,
    config_touched: bool,
    state_touched: bool,
    dirty: bool,
    /// Desktop widgets: the plugin runtime, and the worker painting
    /// their trees (both only while there are placements).
    widgets: Widgets,
    assets: Option<Rc<Assets>>,
    /// Their event sources in the loop, and the plugin files' watches.
    widget_sources: Vec<RegistrationToken>,
    plugin_watches: Vec<RegistrationToken>,
    /// The size each tree was last painted on each output, by desk
    /// (output key, placement, item): kept while it is hidden, so its
    /// box (and dim) doesn't move.
    sizes: HashMap<DeskId, (f64, f64)>,
    /// The areas warned about their `dim`, which items don't have.
    dim_warned: HashSet<String>,
    /// The config's placements changed (or their files): run them again.
    reconfigure: bool,
    /// The pointer over the widgets.
    pointer: Pointer,
    /// Widgets were painted (a live layer, a frame sheet) or ticked:
    /// present them, without syncing everything.
    redraw: bool,
}

impl WlWallpaper {
    pub fn new(explicit: Option<PathBuf>) -> Self {
        Self {
            explicit,
            config: Config::default(),
            desktop: DesktopScheme::default(),
            scheme: Scheme::Dark,
            state: State::default(),
            state_path: None,
            outs: Vec::new(),
            closed: Vec::new(),
            loader: None,
            maps: Maps::new(),
            mapper: None,
            buffers: HashMap::new(),
            in_flight: HashSet::new(),
            failed: HashSet::new(),
            watches: HashMap::new(),
            listener: None,
            config_touched: false,
            state_touched: false,
            dirty: true,
            widgets: Widgets::default(),
            assets: None,
            widget_sources: Vec::new(),
            plugin_watches: Vec::new(),
            sizes: HashMap::new(),
            dim_warned: HashSet::new(),
            reconfigure: true,
            pointer: Pointer::default(),
            redraw: false,
        }
    }

    /// Connected, with the outputs known: read and watch the config and
    /// the state, start the loader, listen, and show.
    pub fn started(&mut self, core: &mut Core<Self>) -> Result<(), String> {
        let listener = Listener::bind(core).map_err(|e| e.to_string())?;
        info!("listening on {}", listener.path().display());
        self.listener = Some(listener);
        self.reload_config(&mut |m| warn!("{m}"));
        self.watch_config(core);
        self.open_state(core);
        let (loader, results) =
            Loader::spawn().map_err(|e| format!("failed to start the loader: {e}"))?;
        core.loop_handle
            .insert_source(results, |event, _, shell: &mut Shell<Self>| match event {
                channel::Event::Msg(loader::Done::Image(loaded)) => {
                    shell.program.loaded(&shell.core, *loaded);
                }
                channel::Event::Msg(loader::Done::Map(key, map)) => {
                    shell.program.map_read(key, map);
                }
                channel::Event::Closed => {}
            })
            .map_err(|e| format!("failed to watch the loader: {e}"))?;
        self.loader = Some(loader);
        let (mapper, results) = Mapper::new();
        core.loop_handle
            .insert_source(results, |event, _, shell: &mut Shell<Self>| {
                if let channel::Event::Msg((file, outcome)) = event {
                    shell.program.map_made(file, outcome);
                }
            })
            .map_err(|e| format!("failed to watch the depth maps: {e}"))?;
        self.mapper = Some(mapper);
        self.after_dispatch(core);
        Ok(())
    }

    // -- files -------------------------------------------------------------

    fn watch_config(&mut self, core: &Core<Self>) {
        let Some(path) = Config::path(self.explicit.as_deref()) else {
            return;
        };
        let watched =
            wl_shell_config::watch_file(&core.loop_handle, &path, |shell: &mut Shell<Self>| {
                shell.program.config_touched = true;
            });
        if let Err(e) = watched
            && e.kind() != std::io::ErrorKind::NotFound
        {
            warn!("not watching {}: {e}", path.display());
        }
    }

    /// Read the config again. Errors keep the previous one.
    fn reload_config(&mut self, warn: &mut dyn FnMut(String)) {
        match Config::read(self.explicit.as_deref()) {
            Ok(config) => {
                if config != self.config {
                    self.config = config;
                    self.retry_maps();
                    self.dirty = true;
                    self.reconfigure = true;
                }
            }
            Err(e) => warn(format!("config: {e} (keeping the previous config)")),
        }
    }

    /// Find the state directory (created if missing), watch the state
    /// file, and read it.
    fn open_state(&mut self, core: &Core<Self>) {
        let Some(dir) = state::dir() else {
            return warn!("neither XDG_STATE_HOME nor HOME is set: `set` isn't kept");
        };
        if let Err(e) = std::fs::create_dir_all(&dir) {
            warn!("{}: {e}", dir.display());
        }
        let path = dir.join(state::FILE);
        let watched =
            wl_shell_config::watch_file(&core.loop_handle, &path, |shell: &mut Shell<Self>| {
                shell.program.state_touched = true;
            });
        if let Err(e) = watched {
            warn!("not watching {}: {e}", path.display());
        }
        self.state_path = Some(path);
        self.reload_state(&mut |m| warn!("{m}"));
    }

    fn reload_state(&mut self, warn: &mut dyn FnMut(String)) {
        let Some(path) = &self.state_path else {
            return;
        };
        let (state, warnings) = State::load(path);
        for w in warnings {
            warn(w);
        }
        if state != self.state {
            self.state = state;
            self.dirty = true;
        }
    }

    fn save_state(&self) -> Result<(), String> {
        let path = (self.state_path.as_ref())
            .ok_or("neither XDG_STATE_HOME nor HOME is set: nowhere to keep it")?;
        (self.state.save(path)).map_err(|e| format!("{}: {e}", path.display()))
    }

    /// Watch the image files in use, and only those.
    fn watch_images(&mut self, core: &Core<Self>) {
        let used: HashSet<PathBuf> = (self.outs.iter())
            .filter_map(|o| match &o.wallpaper.source {
                Source::Image(path) => Some(path.clone()),
                Source::Color(_) => None,
            })
            .collect();
        self.watches.retain(|path, token| {
            let keep = used.contains(path);
            if !keep {
                core.loop_handle.remove(*token);
            }
            keep
        });
        for path in used {
            if self.watches.contains_key(&path) {
                continue;
            }
            let watched =
                wl_shell_config::watch_file(&core.loop_handle, &path, |shell: &mut Shell<Self>| {
                    shell.program.dirty = true;
                });
            // Without its directory, loading it fails and says so.
            if let Ok(token) = watched {
                self.watches.insert(path, token);
            }
        }
    }

    // -- showing -----------------------------------------------------------

    /// After every dispatch: follow what changed, answer requests, and
    /// show what every output should, once for however many events came.
    pub fn after_dispatch(&mut self, core: &mut Core<Self>) {
        if std::mem::take(&mut self.config_touched) {
            self.reload_config(&mut |m| warn!("{m}"));
        }
        if std::mem::take(&mut self.state_touched) {
            self.reload_state(&mut |m| warn!("{m}"));
        }
        if self.desktop.take_changed() {
            self.dirty = true;
        }
        let plugins = std::mem::take(&mut self.widgets.touched);
        if !plugins.is_empty() {
            // A file appearing (or going) may replace one in a folder
            // further along the search path.
            self.configure_widgets(core);
            for path in &plugins {
                self.widgets.reload(path);
            }
        }
        self.serve(core);
        let redraw = std::mem::take(&mut self.redraw);
        if std::mem::take(&mut self.dirty) {
            self.sync(core);
        } else if redraw {
            // Only what was painted or ticked: no resolving, no layout.
            for i in 0..self.outs.len() {
                self.present_out(core, i, false);
            }
        }
        self.schedule_ticks(core);
    }

    /// The scheme in use: the config's mode, or the desktop's.
    fn update_scheme(&mut self, core: &Core<Self>) {
        let desktop = &mut self.desktop;
        let handle = &core.loop_handle;
        let scheme = self
            .config
            .scheme(|| desktop.get(handle, &mut |m| warn!("{m}")));
        if scheme != self.scheme {
            info!("{} scheme", state::scheme_name(scheme));
            self.scheme = scheme;
        }
    }

    /// Resolve every output, make or drop surfaces, and load what changed.
    fn sync(&mut self, core: &Core<Self>) {
        self.update_scheme(core);
        let wanted: Vec<_> = (core.outputs().into_iter())
            .filter_map(|o| {
                let ident = config::ident(&o.ident);
                let wallpaper = resolve(&self.config, &self.state, &ident, self.scheme)?;
                let other = (self.config.preload)
                    .then(|| resolve(&self.config, &self.state, &ident, other(self.scheme)))
                    .flatten();
                Some((o, wallpaper, other))
            })
            .collect();
        self.outs
            .retain(|out| wanted.iter().any(|(o, ..)| o.wl == out.output));
        let mut kinds = vec![Kind::Wallpaper];
        if self.config.backdrop.is_some() {
            kinds.push(Kind::Backdrop);
        }
        for (output, wallpaper, other) in wanted {
            let i = match (self.outs.iter()).position(|out| out.output == output.wl) {
                Some(i) => i,
                None => {
                    self.outs.push(Out {
                        output: output.wl.clone(),
                        key: output.key.clone(),
                        ident: config::ident(&output.ident),
                        scale: 1,
                        wallpaper: wallpaper.clone(),
                        other: None,
                        desks: Vec::new(),
                        dash: None,
                        surfaces: Vec::new(),
                        restack: false,
                        places: self.scheme,
                        hidden: Vec::new(),
                        last_step: None,
                    });
                    self.outs.len() - 1
                }
            };
            let closed = &self.closed;
            let out = &mut self.outs[i];
            out.key = output.key.clone();
            out.ident = config::ident(&output.ident);
            out.scale = output.scale.max(1);
            out.wallpaper = wallpaper;
            out.other = other;
            let wants =
                |kind: Kind| kinds.contains(&kind) && !closed.contains(&(output.wl.clone(), kind));
            if !wants(Kind::Wallpaper) {
                out.desks.clear();
                out.dash = None;
            }
            out.surfaces.retain(|s| wants(s.kind));
            for &kind in &kinds {
                if !wants(kind) || out.surfaces.iter().any(|s| s.kind == kind) {
                    continue;
                }
                match OutputSurface::new(core.g.clone(), &output.wl, kind, &core.qh) {
                    Ok(surface) => out.surfaces.push(surface),
                    Err(e) => warn!("output {}: {e}", output.key),
                }
            }
            for surface in &mut out.surfaces {
                surface.scale = output.scale.max(1);
                surface.mode_size =
                    (output.mode_size).map(|(w, h)| (w.max(0) as u32, h.max(0) as u32));
            }
        }
        if std::mem::take(&mut self.reconfigure) {
            self.configure_widgets(core);
        }
        // The dashboards follow the config, or go with it.
        match self.config.dashboard() {
            Some(settings) => {
                for d in self.outs.iter_mut().filter_map(|o| o.dash.as_mut()) {
                    d.settle(&settings);
                }
            }
            None => {
                for i in 0..self.outs.len() {
                    self.drop_dashboard(i);
                }
            }
        }
        // Before the wallpapers, whose dims are the widgets' boxes.
        self.lay_out_desks();
        for at in self.all() {
            self.update(core, at);
        }
        self.switch_places();
        let maps = self.want_maps();
        let pending: HashSet<Key> = (self.outs.iter())
            .flat_map(|o| &o.surfaces)
            .flat_map(|s| [&s.pending, &s.preload])
            .filter_map(|c| match c {
                Some(Content::Image(key)) => Some(key.clone()),
                _ => None,
            })
            .collect();
        self.in_flight.retain(|k| pending.contains(k));
        if let Some(loader) = &mut self.loader {
            loader.flush(pending, maps);
        }
        self.buffers.retain(|_, b| b.strong_count() > 0);
        self.watch_images(core);
        self.make_maps(core);
        self.sync_desks(core);
    }

    /// Place the widgets for the scheme in use where its wallpaper is
    /// staged or shown (or won't come); till then they stay.
    fn switch_places(&mut self) {
        let mut switched = false;
        for out in &mut self.outs {
            let waits = (out.surfaces.iter())
                .find(|s| s.kind == Kind::Wallpaper)
                .is_some_and(|s| s.pending.is_some() && s.staged.is_none());
            if out.places != self.scheme && !waits {
                out.places = self.scheme;
                switched = true;
            }
        }
        if switched {
            self.lay_out_desks();
        }
    }

    // -- depth -------------------------------------------------------------

    /// Whether any widget on the output `ident` may go behind something
    /// with the wallpaper of `scheme`.
    fn hides(&self, ident: &Ident, scheme: Scheme) -> bool {
        self.config.depth.enabled
            && (self.config.placements_on(ident).iter())
                .any(|(_, _, p)| p.show.on_desktop() && p.with(scheme).behind)
    }

    /// The depth maps of the wallpapers shown, staged, kept and on their
    /// way, where widgets may go behind something: those not here yet are
    /// asked of the loader (once), those of no use anymore go.
    fn want_maps(&mut self) -> HashSet<MapKey> {
        let mut wanted = HashSet::new();
        for out in &self.outs {
            if ![Scheme::Dark, Scheme::Light]
                .map(|s| self.hides(&out.ident, s))
                .contains(&true)
            {
                continue;
            }
            for s in (out.surfaces.iter()).filter(|s| s.kind == Kind::Wallpaper) {
                let contents = live_contents(s)
                    .chain(&s.pending)
                    .chain(&s.preload)
                    .chain(s.held.as_ref().map(|(c, _)| c));
                wanted.extend(contents.filter_map(cutout::map_key));
            }
        }
        self.maps.retain(|k, _| wanted.contains(k));
        if let Some(loader) = &mut self.loader {
            for key in &wanted {
                if !self.maps.contains_key(key) {
                    self.maps.insert(key.clone(), MapState::Loading);
                    loader.request_map(key.clone());
                }
            }
        }
        wanted
    }

    /// Have the missing maps made: of the wallpapers shown, then of the
    /// other scheme's.
    fn make_maps(&mut self, core: &Core<Self>) {
        if !self.config.depth.enabled {
            return;
        }
        let mut schemes = vec![self.scheme];
        if self.config.appearance.mode == wl_shell_config::Mode::Auto {
            schemes.push(other(self.scheme));
        }
        let mut images = Vec::new();
        for scheme in schemes {
            for o in core.outputs() {
                let ident = config::ident(&o.ident);
                if !self.hides(&ident, scheme) {
                    continue;
                }
                let Some(w) = resolve(&self.config, &self.state, &ident, scheme) else {
                    continue;
                };
                let Source::Image(path) = w.source else {
                    continue;
                };
                if w.fit == config::Fit::Tile {
                    continue;
                }
                let Some(mtime) = mtime(&path) else { continue };
                let missing = (self.maps.iter())
                    .any(|(k, s)| k.path == path && matches!(s, MapState::Missing));
                images.push(((path, mtime), missing));
            }
        }
        if let Some(mapper) = &mut self.mapper {
            mapper.make(images);
        }
    }

    /// The loader read the map for `key`, or there is none.
    fn map_read(&mut self, key: MapKey, map: Option<Arc<DepthMap>>) {
        if let Some(state) = self.maps.get_mut(&key) {
            *state = map.map_or(MapState::Missing, MapState::Ready);
            self.dirty = true;
        }
    }

    /// A run of `wl-depth` ended: the loader looks again.
    fn map_made(&mut self, file: mapper::File, outcome: mapper::Outcome) {
        if outcome == mapper::Outcome::Made {
            self.maps
                .retain(|k, s| k.path != file.0 || !matches!(s, MapState::Missing));
        }
        if let Some(mapper) = &mut self.mapper {
            mapper.ended(file, &outcome);
        }
        self.dirty = true;
    }

    /// Look for the missing maps again, and try to make them.
    fn retry_maps(&mut self) {
        self.maps.retain(|_, s| !matches!(s, MapState::Missing));
        if let Some(mapper) = &mut self.mapper {
            mapper.retry();
        }
    }

    /// Choose the depth of output `i`'s widgets on the wallpaper they are
    /// drawn for (the staged one, else the one shown), where that isn't
    /// done and its map is here.
    fn choose_depths(&mut self, i: usize) {
        let enabled = self.config.depth.enabled;
        let out = &mut self.outs[i];
        let Some(s) = out.surfaces.iter().find(|s| s.kind == Kind::Wallpaper) else {
            return;
        };
        let target = (s.staged.as_ref().map(|st| &st.shown)).or(s.shown());
        // Shown already, but for dims: a widget going behind something
        // now fades there.
        let late = match (&s.staged, s.shown()) {
            (Some(st), Some(shown)) => same_but_dims(&st.shown.content, &shown.content),
            (staged, _) => staged.is_none(),
        };
        let wall = target.and_then(|t| Some((cutout::map_key(&t.content)?, t.made_for)));
        let lw = s.size.map_or(1, |(w, _)| w.max(1)) as f64;
        for d in &mut out.desks {
            if !(enabled && d.hideable()) {
                d.behind.forget();
                continue;
            }
            let Some((key, size)) = &wall else { continue };
            let Some(map) = cutout::ready(&self.maps, key) else {
                continue;
            };
            let (place, rect) = (d.place(), d.laid.rect);
            if !d.laid.known || !d.behind.undecided(key, place, rect) {
                continue;
            }
            let Some(view) = &d.view else { continue };
            let Some(own) = view.size() else { continue };
            let f = size.0 as f64 / lw;
            let (x, y) = match d.item {
                Some(_) => (rect.x, rect.y),
                None => desktop::tree_origin(rect, d.anchor, own),
            };
            let shots: Vec<_> = (view.shots().into_iter())
                .map(|s| {
                    let r = s.rect;
                    let at = ((x + r.x) * f, (y + r.y) * f, r.w * f, r.h * f);
                    let pixels = s.pixels.with_data(<[u8]>::to_vec);
                    (pixels, s.pixels.width, s.pixels.height, at)
                })
                .collect();
            if shots.is_empty() {
                continue;
            }
            let painted: Vec<Painted> = (shots.iter())
                .map(|(pixels, width, height, rect)| Painted {
                    pixels,
                    width: *width,
                    height: *height,
                    rect: *rect,
                })
                .collect();
            let found = depth::find(map, (rect.x * f, rect.y * f, rect.w * f, rect.h * f))
                .and_then(|s| match depth::hides_too_much(map, s, &painted) {
                    true => Err(depth::Front::Hidden),
                    false => Ok(s),
                });
            let name = match &d.item {
                Some(i) => format!("{} ({})", d.name, i.key),
                None => d.name.clone(),
            };
            match &found {
                Ok(s) => info!("{name} on {}: behind, at {:.2}", out.key, s.threshold),
                Err(why) => info!("{name} on {}: in front, as {why}", out.key),
            }
            let late = late && d.at.is_some();
            d.behind.choose(key.clone(), place, rect, found, late);
        }
    }

    /// Every surface, as (output, surface) indices.
    fn all(&self) -> Vec<(usize, usize)> {
        (self.outs.iter().enumerate())
            .flat_map(|(i, o)| (0..o.surfaces.len()).map(move |j| (i, j)))
            .collect()
    }

    fn surface(&mut self, (i, j): (usize, usize)) -> &mut OutputSurface {
        &mut self.outs[i].surfaces[j]
    }

    /// What a surface should show now; None until it has a size.
    fn want(&self, (i, j): (usize, usize)) -> Option<Content> {
        let surface = &self.outs[i].surfaces[j];
        self.content(
            surface,
            &self.outs[i].wallpaper,
            self.desks_on(i, surface, self.scheme),
        )
    }

    /// What the widgets on output `i` ask of `surface`'s wallpaper: their
    /// dims, and glass (its blur radius, buffer pixels), which the
    /// dashboard's veil is too; with the widgets where they are with the
    /// wallpaper of `scheme`.
    fn desks_on(
        &self,
        i: usize,
        surface: &OutputSurface,
        scheme: Scheme,
    ) -> (Vec<Dim>, Option<u32>) {
        let wanted =
            self.outs[i].desks.iter().any(|d| d.glass) || self.config.dashboard().is_some();
        let glass = wanted
            .then(|| factor(surface))
            .flatten()
            .map(|f| ((self.config.widgets.glass_blur as f64 * f).round() as u32).max(1));
        (self.dims(i, surface, scheme), glass)
    }

    /// What `surface` shows for `w`, with the widgets' dims and glass
    /// (`desks_on`, if it is a wallpaper); None until it has a size.
    fn content(
        &self,
        surface: &OutputSurface,
        w: &Wallpaper,
        (dims, glass): (Vec<Dim>, Option<u32>),
    ) -> Option<Content> {
        let size = surface.buffer_size()?;
        let (backdrop, dims, glass) = match surface.kind {
            Kind::Wallpaper => (None, dims, glass),
            Kind::Backdrop => {
                let b = self.config.backdrop.as_ref()?;
                // In buffer pixels.
                let (lw, _) = surface.size?;
                let radius = (b.blur as f64 * size.0 as f64 / lw.max(1) as f64).round() as u32;
                let blur = Blur {
                    radius,
                    tint: b.tint,
                };
                (Some(blur), Vec::new(), None)
            }
        };
        Some(match &w.source {
            Source::Color(c) if dims.is_empty() => Content::Color(match backdrop {
                Some(b) => tint_over(*c, b.tint),
                None => *c,
            }),
            // A color with dims is a buffer.
            Source::Color(c) => Content::Image(Key {
                path: None,
                mtime: None,
                size,
                fit: w.fit,
                color: *c,
                backdrop: None,
                dims,
                glass,
            }),
            Source::Image(path) => Content::Image(Key {
                path: Some(path.clone()),
                mtime: mtime(path),
                size,
                fit: w.fit,
                color: w.color,
                backdrop,
                dims,
                glass,
            }),
        })
    }

    /// The dims of the widgets on output `i`'s desktop with the wallpaper
    /// of `scheme`, in `surface`'s buffer pixels: their boxes (once they are known), rounded out to
    /// `DIM_GRID`. Not of areas and items, which move.
    fn dims(&self, i: usize, surface: &OutputSurface, scheme: Scheme) -> Vec<Dim> {
        let Some(f) = factor(surface) else {
            return Vec::new();
        };
        if !self.widgets.running() {
            return Vec::new();
        }
        let boxes = boxes(
            &self.config,
            &self.widgets,
            &self.sizes,
            &self.outs[i],
            scheme,
        );
        (boxes.iter())
            .filter(|b| b.p.dim > 0.0 && b.laid.known && b.p.show.on_desktop() && !b.area)
            .map(|b| {
                let r = b.laid.rect;
                let out = |v: f64| (v / DIM_GRID).ceil() * DIM_GRID;
                let x0 = (r.x / DIM_GRID).floor() * DIM_GRID;
                let y0 = (r.y / DIM_GRID).floor() * DIM_GRID;
                let (x1, y1) = (out(r.x + r.w), out(r.y + r.h));
                Dim {
                    x: (x0 * f).round() as i32,
                    y: (y0 * f).round() as i32,
                    w: ((x1 - x0) * f).round() as i32,
                    h: ((y1 - y0) * f).round() as i32,
                    amount: (b.p.dim * 1000.0).round() as u16,
                    feather: (DIM_FEATHER * f).round() as u32,
                }
            })
            .collect()
    }

    /// Bring a surface up to date: what it shows, and what it preloads.
    fn update(&mut self, core: &Core<Self>, at: (usize, usize)) {
        self.show(core, at);
        // After, so that a preloaded buffer is used before it is let go.
        self.preload(core, at);
    }

    /// Show what a surface should, from a buffer at hand, or ask the
    /// loader for it. What is shown stays until then.
    fn show(&mut self, core: &Core<Self>, at: (usize, usize)) {
        let color = self.outs[at.0].wallpaper.color;
        self.surface(at).set_root_color(color, &core.qh);
        let Some(want) = self.want(at) else {
            return;
        };
        let surface = self.surface(at);
        // A staged wallpaper that isn't wanted anymore goes.
        if surface
            .staged
            .as_ref()
            .is_some_and(|s| s.shown.content != want)
        {
            surface.staged = None;
        }
        if surface.shown().map(|s| &s.content) == Some(&want) {
            surface.pending = None;
            return;
        }
        if surface.pending.as_ref() == Some(&want) {
            return;
        }
        if let Content::Image(key) = &want
            && self.failed.contains(key)
        {
            return;
        }
        self.surface(at).pending = Some(want.clone());
        if let Some(buffer) = self.buffer(core, &want) {
            self.present(core, at, want, buffer);
            return;
        }
        if let Content::Image(key) = want
            && self.in_flight.insert(key.clone())
            && let Some(loader) = &mut self.loader
        {
            loader.request(key);
        }
    }

    /// With `preload`, keep the other scheme's buffer for a surface, or ask
    /// the loader for it.
    fn preload(&mut self, core: &Core<Self>, (i, j): (usize, usize)) {
        let out = &self.outs[i];
        let surface = &out.surfaces[j];
        let want = (out.other.as_ref())
            .and_then(|w| self.content(surface, w, self.desks_on(i, surface, other(self.scheme))));
        let surface = self.surface((i, j));
        if surface.held.as_ref().map(|(c, _)| c) == want.as_ref() {
            surface.preload = None;
            return;
        }
        surface.held = None;
        surface.preload = want.clone();
        let Some(want) = want else {
            return;
        };
        if let Content::Image(key) = &want
            && self.failed.contains(key)
        {
            self.surface((i, j)).preload = None;
            return;
        }
        if let Some(buffer) = self.buffer(core, &want) {
            let surface = self.surface((i, j));
            surface.preload = None;
            surface.held = Some((want, buffer));
            return;
        }
        if let Content::Image(key) = want
            && self.in_flight.insert(key.clone())
            && let Some(loader) = &mut self.loader
        {
            loader.request(key);
        }
    }

    /// A buffer for `content` that is at hand: shown on another output,
    /// or a color.
    fn buffer(&mut self, core: &Core<Self>, content: &Content) -> Option<Rc<Buffer>> {
        if let Some(buffer) = self.buffers.get(content).and_then(Weak::upgrade) {
            return Some(buffer);
        }
        let Content::Color(c) = content else {
            return None;
        };
        match color_buffer(&core.g, *c, &core.qh) {
            Ok(buffer) => {
                // Glass over a color is the color.
                let [r, g, b, _] = c.to_be_bytes();
                let glass = Image {
                    width: 1,
                    height: 1,
                    data: vec![b, g, r, 255],
                };
                let buffer = Rc::new(Buffer {
                    wl: buffer,
                    serial: next_tag(),
                    thumb: None,
                    glass: Some(Arc::new(glass)),
                    pixels: None,
                    clean: None,
                });
                self.buffers.insert(content.clone(), Rc::downgrade(&buffer));
                Some(buffer)
            }
            Err(e) => {
                warn!("color buffer: {e}");
                None
            }
        }
    }

    fn present(
        &mut self,
        core: &Core<Self>,
        (i, j): (usize, usize),
        content: Content,
        buffer: Rc<Buffer>,
    ) {
        let running = self.widgets.running();
        let out = &mut self.outs[i];
        let surface = &mut out.surfaces[j];
        let Some(size) = surface.buffer_size() else {
            return;
        };
        // Only the dims changed: no fade.
        let transition = match surface.shown() {
            Some(s) if same_but_dims(&s.content, &content) => Duration::ZERO,
            _ => out.wallpaper.transition,
        };
        let shown = Shown {
            content,
            buffer,
            made_for: size,
        };
        // The widgets are drawn for it first (`sync_desks`).
        if running && surface.kind == Kind::Wallpaper && !out.desks.is_empty() {
            surface.staged = Some(Staged {
                shown,
                transition,
                until: Instant::now() + widgets::TREE_TIMEOUT,
            });
            let timer = Timer::from_duration(widgets::TREE_TIMEOUT + Duration::from_millis(5));
            let armed = core
                .loop_handle
                .insert_source(timer, |_, _, shell: &mut Shell<Self>| {
                    shell.program.dirty = true;
                    TimeoutAction::Drop
                });
            if let Err(e) = armed {
                warn!("no timer: {e}");
            }
            self.dirty = true;
            return;
        }
        surface.present(shown, transition, &core.qh);
    }

    /// The loader is done with `loaded.key`.
    fn loaded(&mut self, core: &Core<Self>, loaded: Loaded) {
        self.in_flight.remove(&loaded.key);
        let content = Content::Image(loaded.key.clone());
        let waiting: Vec<(usize, usize)> = (self.all().into_iter())
            .filter(|&(i, j)| self.outs[i].surfaces[j].pending.as_ref() == Some(&content))
            .collect();
        let preloading: Vec<(usize, usize)> = (self.all().into_iter())
            .filter(|&(i, j)| self.outs[i].surfaces[j].preload.as_ref() == Some(&content))
            .collect();
        if waiting.is_empty() && preloading.is_empty() {
            return; // superseded
        }
        let buffer = match loaded.result {
            Ok(img) => shm_buffer_kept(&core.g, &img, &core.qh).map_err(|e| e.to_string()),
            Err(e) => Err(e),
        };
        // Without it, the root shows the dimmed one.
        let clean =
            (loaded.clean.as_ref()).and_then(|img| match shm_buffer(&core.g, img, &core.qh) {
                Ok(b) => Some(b),
                Err(e) => {
                    warn!("undimmed buffer: {e}");
                    None
                }
            });
        let buffer = match buffer {
            Ok((buffer, pixels)) => Rc::new(Buffer {
                wl: buffer,
                serial: next_tag(),
                thumb: loaded.thumb,
                glass: loaded.glass,
                pixels: Some(pixels),
                clean,
            }),
            Err(e) => {
                // What is shown stays.
                warn!("{e}");
                self.failed.insert(loaded.key);
                for at in waiting {
                    self.surface(at).pending = None;
                }
                for at in preloading {
                    self.surface(at).preload = None;
                }
                return;
            }
        };
        self.failed.retain(|k| k.path != loaded.key.path);
        self.buffers.insert(content.clone(), Rc::downgrade(&buffer));
        for at in preloading {
            let surface = self.surface(at);
            surface.preload = None;
            surface.held = Some((content.clone(), buffer.clone()));
        }
        for at in waiting {
            self.present(core, at, content.clone(), buffer.clone());
        }
        self.dirty = true;
    }

    // -- outputs -----------------------------------------------------------

    fn find(&mut self, f: impl Fn(&OutputSurface) -> bool) -> Option<&mut OutputSurface> {
        (self.outs.iter_mut())
            .flat_map(|o| &mut o.surfaces)
            .find(|s| f(s))
    }

    // -- desktop widgets ---------------------------------------------------

    /// Run the placements the config asks for (starting the runtime and
    /// the worker if there are any, stopping them if not), and watch
    /// their files.
    fn configure_widgets(&mut self, core: &Core<Self>) {
        let wanted = self.config.widgets.enabled && !self.config.desktop.0.is_empty();
        if !wanted {
            if self.widgets.running() || self.assets.is_some() {
                self.stop_widgets(core);
            }
            return;
        }
        if !self.widgets.running() && !self.start_widgets(core) {
            return;
        }
        let config_path = Config::path(self.explicit.as_deref());
        let dirs = wl_shell_plugins::Dirs::new(config_path.as_deref());
        self.widgets.set_dirs(&dirs);
        self.widgets.configure(widgets::specs(&self.config, &dirs));
        let paths = wl_shell_plugins::watch_set(widgets::watched(&self.config, &dirs));
        if paths == self.widgets.watching {
            return;
        }
        for token in self.plugin_watches.drain(..) {
            core.loop_handle.remove(token);
        }
        for (path, _) in &paths {
            let p = path.clone();
            let watched = wl_shell_config::watch_file(
                &core.loop_handle,
                path,
                move |shell: &mut Shell<Self>| shell.program.widgets.touched.push(p.clone()),
            );
            match watched {
                Ok(token) => self.plugin_watches.push(token),
                // No plugin folder: nothing to watch until it exists.
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => warn!("not watching {}: {e}", path.display()),
            }
        }
        self.widgets.watching = paths;
    }

    /// Start the plugin runtime and the painting worker; their results
    /// come through the loop.
    fn start_widgets(&mut self, core: &Core<Self>) -> bool {
        let (send, events) = channel::channel();
        let send = std::sync::Mutex::new(send);
        let started = self.widgets.start(move |e| {
            if let Ok(s) = send.lock() {
                let _ = s.send(e);
            }
        });
        if let Err(e) = started {
            warn!("no desktop widgets: {e}");
            return false;
        }
        let events = core
            .loop_handle
            .insert_source(events, |event, _, shell: &mut Shell<Self>| {
                if let channel::Event::Msg(event) = event {
                    shell.program.plugin_event(event);
                }
            });
        let worker = Assets::spawn()
            .map_err(|e| e.to_string())
            .and_then(|(assets, done)| {
                let token = core
                    .loop_handle
                    .insert_source(done, |event, _, shell: &mut Shell<Self>| {
                        if let channel::Event::Msg(done) = event {
                            shell.program.worker_done(done);
                        }
                    })
                    .map_err(|e| e.to_string())?;
                Ok((assets, token))
            });
        match (events, worker) {
            (Ok(events), Ok((assets, done))) => {
                self.widget_sources = vec![events, done];
                self.assets = Some(Rc::new(assets));
                info!("desktop widgets started");
                true
            }
            (events, worker) => {
                if let Err(e) = &events {
                    warn!("no desktop widgets: {e}");
                }
                if let Err(e) = &worker {
                    warn!("no desktop widgets: {e}");
                }
                self.widget_sources.extend(events.ok());
                self.widget_sources.extend(worker.ok().map(|(_, t)| t));
                self.stop_widgets(core);
                false
            }
        }
    }

    /// Stop the runtime and the worker (their threads end), and take the
    /// widgets off the outputs.
    fn stop_widgets(&mut self, core: &Core<Self>) {
        for out in &mut self.outs {
            let shown = out.desks.iter().any(|d| d.view.is_some());
            out.desks.clear();
            if let Some(s) = (out.surfaces.iter_mut()).find(|s| s.kind == Kind::Wallpaper)
                && (s.set_input(Vec::new()) || shown)
            {
                s.commit_root();
            }
        }
        self.pointer = Pointer::default();
        for token in self
            .widget_sources
            .drain(..)
            .chain(self.plugin_watches.drain(..))
        {
            core.loop_handle.remove(token);
        }
        self.assets = None;
        self.widgets.stop();
        self.sizes.clear();
        self.dirty = true;
        info!("desktop widgets stopped");
    }

    /// Something from the plugin runtime.
    fn plugin_event(&mut self, event: wl_shell_lua::Event) {
        // A plugin that (re)loads, or fails, ends a move of its items.
        if let wl_shell_lua::Event::Loaded { instance, .. }
        | wl_shell_lua::Event::Failed { instance, .. } = &event
        {
            let moving = self.pointer.moving().cloned();
            if let Some(desk) = moving
                && widgets::instance(&desk.1) == *instance
            {
                self.pointer.stop_move();
                self.end_move(&desk, false);
            }
        }
        // Answers may let a staged wallpaper go, too.
        self.widgets.event(event);
        self.dirty = true;
    }

    /// A tree (or a part of one) painted by the worker. A whole tree
    /// may have another size: everything is synced; a live layer or a
    /// frame sheet is only presented.
    fn worker_done(&mut self, done: Done) {
        let Some(assets) = &self.assets else {
            return;
        };
        assets.received(&done);
        let views = (self.outs.iter_mut()).flat_map(|o| {
            let key = o.key.clone();
            o.desks.iter_mut().map(move |d| (key.clone(), d))
        });
        match done {
            Done::Ui {
                tag,
                request,
                rendered,
            } => {
                for (key, d) in views {
                    // A growing item's box: only presented, on its way.
                    if let Some(layer) = &mut d.layer
                        && layer.view.ui_ready(tag, &request, &rendered).is_some()
                    {
                        self.redraw = true;
                        break;
                    }
                    let Some(view) = &mut d.view else { continue };
                    let Some(whole) = view.ui_ready(tag, &request, &rendered) else {
                        continue;
                    };
                    d.dirty = true;
                    match whole {
                        true => {
                            if let Some(size) = view.size() {
                                let item = d.item.as_ref().map(|i| i.key.clone());
                                self.sizes.insert((key, d.name.clone(), item), size);
                            }
                            self.dirty = true;
                        }
                        false => self.redraw = true,
                    }
                    break;
                }
            }
            Done::Sheet { tag, sheet, .. } => {
                for (_, d) in views {
                    if d.view.as_mut().is_some_and(|v| v.sheet_ready(tag, &sheet)) {
                        d.dirty = true;
                        self.redraw = true;
                        break;
                    }
                }
            }
            Done::ImageFetched { src } => {
                // Painted again if shown: that comes as a tree.
                for (_, d) in views {
                    if let Some(v) = &mut d.view {
                        v.image_arrived(&src);
                    }
                }
            }
            _ => {}
        }
    }

    /// Lay the widgets out on every output (their boxes, which the dims
    /// and the contrast are of): the placements on it, with their trees'
    /// sizes. Those only on the dashboard stack after the desktop's at
    /// their anchor, so the desktop's are where they would be without
    /// them, and a widget on both is in the same place on both. The
    /// placements with items are areas: their items go in them (`items`),
    /// and before the widgets in `Out::desks`, so they are below them.
    fn lay_out_desks(&mut self) {
        let gap = self.config.widgets.gap as f64;
        let config = &self.config;
        let running = self.widgets.running();
        let animations = self.config.widgets.animations;
        for out in &mut self.outs {
            if !running || wall_size(out).is_none() {
                out.desks.clear();
                continue;
            }
            let boxes = boxes(config, &self.widgets, &self.sizes, out, out.places);
            let mut old = std::mem::take(&mut out.desks);
            let order_before: Vec<DeskId> = old.iter().map(|d| desk_id(&out.key, d)).collect();
            let (mut on_top, mut below) = (Vec::new(), Vec::new());
            for Boxed {
                name,
                p,
                laid,
                area,
            } in boxes
            {
                if area && p.dim > 0.0 && self.dim_warned.insert(name.to_string()) {
                    warn!("[desktop.{name}]: dim is ignored for items, which move");
                }
                let mut d = match old.iter().position(|d| d.name == name && d.item.is_none()) {
                    Some(k) => old.remove(k),
                    None => new_desk(name, laid),
                };
                d.anchor = p.anchor;
                d.margin = p.margin;
                d.dim = p.dim;
                d.may_hide = p.behind;
                d.show = p.show;
                d.laid = laid;
                d.area = area;
                match area {
                    true => below.push(d),
                    false => on_top.push(d),
                }
            }
            // The items, in their areas, around the widgets they show
            // with.
            let widgets: Vec<(Show, desktop::Rect)> = (on_top.iter())
                .filter(|d| d.laid.known)
                .map(|d| (d.show, d.laid.rect))
                .collect();
            let mut placed_items = Vec::new();
            for a in &below {
                let Some(listed) = self.widgets.items(&a.instance, &out.key) else {
                    continue;
                };
                let generation = listed.generation;
                let area = a.laid.rect;
                // Where its items show now, for those that come from or
                // leave to one, and those put on another parent.
                let drawn: HashMap<String, desktop::Rect> = (old.iter())
                    .filter(|d| d.name == a.name)
                    .filter_map(|d| Some((d.item.as_ref()?.key.clone(), d.drawn?.0)))
                    .collect();
                let origin = |parent: Option<&String>| -> Option<(f64, f64)> {
                    match parent {
                        None => Some((0.0, 0.0)),
                        Some(p) => drawn.get(p).map(|r| (r.x, r.y)),
                    }
                };
                let mut mine = Vec::new();
                for placed in listed.items {
                    let same = |d: &Desk| {
                        d.name == a.name && d.item.as_ref().is_some_and(|i| i.key == placed.key)
                    };
                    let mut d = match old.iter().position(same) {
                        Some(k) => old.remove(k),
                        None => new_desk(&a.name, a.laid),
                    };
                    d.anchor = a.anchor;
                    d.margin = a.margin;
                    d.may_hide = a.may_hide;
                    d.show = a.show;
                    let item = d.item.get_or_insert_with(|| Item {
                        key: placed.key.clone(),
                        tree: placed.tree.clone(),
                        movable: placed.movable,
                        area,
                        at: placed.at,
                        generation,
                        dropped: None,
                        moving: None,
                        lift: 0,
                        animate: placed.animate,
                        from: placed.from.clone(),
                        delay: placed.delay,
                        parent: placed.parent.clone(),
                        grow: placed.grow,
                        target: placed.target,
                        behind: placed.behind,
                        motion: None,
                        leaving: false,
                        growth: None,
                    });
                    // A newer list says where it is now.
                    if item.generation != generation {
                        item.generation = generation;
                        item.dropped = None;
                        item.lift = 0;
                    }
                    // On another parent (or none): the same motion, in
                    // that one's space; from where it comes in again if
                    // that parent isn't shown yet.
                    let (was, now) = (
                        item.parent.as_ref().map(|p| &p.0),
                        placed.parent.as_ref().map(|p| &p.0),
                    );
                    if was != now {
                        match (origin(was), origin(now), &mut item.motion) {
                            (Some(o), Some(n), Some(m)) => m.shift(o.0 - n.0, o.1 - n.1),
                            (_, _, m) => *m = None,
                        }
                    }
                    item.tree = placed.tree;
                    item.movable = placed.movable;
                    item.area = area;
                    item.at = placed.at;
                    item.animate = placed.animate;
                    item.from = placed.from;
                    item.delay = placed.delay;
                    item.parent = placed.parent;
                    item.grow = placed.grow;
                    item.target = placed.target;
                    item.behind = placed.behind;
                    item.leaving = false;
                    mine.push(d);
                }
                // Raised by a move: over the others, the latest on top.
                mine.sort_by_key(|d| d.item.as_ref().map_or(0, |i| i.lift));
                fn item(d: &Desk) -> &Item {
                    d.item.as_ref().expect("an item")
                }
                let sizes: Vec<Option<(f64, f64)>> = (mine.iter())
                    .map(|d| {
                        let id = (out.key.clone(), d.name.clone(), Some(item(d).key.clone()));
                        self.sizes.get(&id).copied()
                    })
                    .collect();
                // Those on a parent (unless the user moves them, or
                // dropped them till a newer list) are put there after
                // the others are placed, and aren't in their way.
                let parents: Vec<Option<(usize, (f64, f64))>> = (mine.iter())
                    .map(|d| {
                        let i = item(d);
                        let free = i.moving.is_some() || i.dropped.is_some();
                        let (key, at) = i.parent.as_ref().filter(|_| !free)?;
                        let k = mine.iter().position(|o| item(o).key == *key)?;
                        Some((k, *at))
                    })
                    .collect();
                // One on a parent that the user moves (or dropped) is
                // where the pointer has it, and in nobody's way either.
                let mut loose = Vec::new();
                let wants: Vec<items::Want> = (mine.iter().zip(&sizes).zip(&parents).enumerate())
                    .map(|(k, ((d, &size), parent))| {
                        let i = item(d);
                        let at = match (i.moving, size) {
                            (Some((_, now)), Some((w, h))) => Some(items::fractions(
                                area,
                                desktop::Rect::new(now.0, now.1, w, h),
                            )),
                            _ => i.dropped.or(i.at),
                        };
                        let unplaced = items::Want {
                            size: None,
                            at: None,
                        };
                        match (parent, &i.parent, size, at) {
                            (Some(_), ..) => unplaced,
                            (None, Some(_), Some(size), Some(at)) => {
                                loose.push((k, items::rect_at(area, size, at)));
                                unplaced
                            }
                            _ => items::Want { size, at },
                        }
                    })
                    .collect();
                let around: Vec<desktop::Rect> = (widgets.iter())
                    .filter(|(s, _)| {
                        (s.on_desktop() && a.show.on_desktop())
                            || (s.on_dashboard() && a.show.on_dashboard())
                    })
                    .map(|(_, r)| *r)
                    .collect();
                let mut rects = items::place(area, a.anchor, gap, &wants, &around);
                for (k, r) in loose {
                    rects[k] = Some(r);
                }
                items::place_children(area, &mut rects, &parents, &sizes);
                // Where those in this list rest, for those that leave to
                // one.
                let rests: HashMap<String, desktop::Rect> = (mine.iter().zip(&rects))
                    .filter_map(|(d, r)| Some((item(d).key.clone(), (*r)?)))
                    .collect();
                for (mut d, rect) in mine.into_iter().zip(rects) {
                    // While it moves, exactly where the pointer has it.
                    let moving = d.item.as_ref().and_then(|i| i.moving);
                    let rect = match (moving, rect) {
                        (Some((_, (x, y))), Some(r)) => Some(desktop::Rect { x, y, ..r }),
                        (_, r) => r,
                    };
                    d.laid = Laid {
                        bound: (area.w, area.h),
                        rect: rect.unwrap_or(desktop::Rect::new(area.x, area.y, 0.0, 0.0)),
                        known: rect.is_some(),
                    };
                    placed_items.push(d);
                }
                // Those of the last list that aren't in this one leave
                // (over the others), or go at once.
                let rect_of = |key: &str| rests.get(key).or(drawn.get(key)).copied();
                let mut k = 0;
                while k < old.len() {
                    let d = &mut old[k];
                    if d.name != a.name || d.item.is_none() {
                        k += 1;
                        continue;
                    }
                    let parent = d.item.as_ref().and_then(|i| i.parent.as_ref());
                    let parent_at = origin(parent.map(|p| &p.0));
                    match leave(d, &listed.leaving, animations, parent_at, rect_of) {
                        true => placed_items.push(old.remove(k)),
                        false => k += 1,
                    }
                }
            }
            out.desks = below
                .into_iter()
                .chain(placed_items)
                .chain(on_top)
                .collect();
            // Reordered (or raised): stacked again.
            let order: Vec<DeskId> = out.desks.iter().map(|d| desk_id(&out.key, d)).collect();
            let kept: Vec<&DeskId> = order_before
                .iter()
                .filter(|id| order.contains(id))
                .collect();
            let still: Vec<&DeskId> = order
                .iter()
                .filter(|id| order_before.contains(id))
                .collect();
            if kept != still {
                out.restack = true;
            }
            // Whether they have glass: as their trees say, or said last
            // (a widget that hides keeps its wallpaper's glass).
            for d in &mut out.desks {
                let tree = match &d.item {
                    Some(i) => Some(i.tree.clone()),
                    None => self.widgets.tree(&d.instance, &out.key),
                };
                if let Some(tree) = tree {
                    d.glass = has_glass(&tree);
                }
            }
            // Those gone: their subsurfaces go with the next commit.
            if old.iter().any(|d| d.view.is_some()) {
                drop(old);
                if let Some(s) = out.surfaces.iter().find(|s| s.kind == Kind::Wallpaper) {
                    s.commit_root();
                }
                if let Some(d) = &mut out.dash {
                    d.dirty = true;
                }
            }
        }
        // The sizes of items gone go with them.
        let live: HashSet<DeskId> = (self.outs.iter())
            .flat_map(|o| o.desks.iter().map(|d| desk_id(&o.key, d)))
            .collect();
        (self.sizes).retain(|id, _| id.2.is_none() || live.contains(id));
        // An item moved that went from its list: the move ends.
        if let Some(desk) = self.pointer.moving().cloned()
            && (self.desk(&desk)).is_none_or(|d| d.item.as_ref().is_some_and(|i| i.leaving))
        {
            self.pointer.stop_move();
            self.hold_target(None);
        }
    }

    /// The desk `id` is.
    fn desk(&mut self, id: &DeskId) -> Option<&mut Desk> {
        find_desk(&mut self.outs, id)
    }

    /// The wallpaper under `rect` (logical pixels) on output `i`: the one
    /// staged there, else the one shown (or fading in), else its color.
    /// Only what `behind` leaves in sight of a widget at `place`.
    fn backdrop_under(
        &self,
        i: usize,
        rect: desktop::Rect,
        behind: &Behind,
        place: Place,
    ) -> Backdrop {
        let out = &self.outs[i];
        let fallback = contrast::of_color(out.wallpaper.color);
        let Some(s) = out.surfaces.iter().find(|s| s.kind == Kind::Wallpaper) else {
            return fallback;
        };
        let Some(shown) = (s.staged.as_ref().map(|st| &st.shown)).or(s.shown()) else {
            return fallback;
        };
        match &shown.content {
            Content::Color(c) => contrast::of_color(*c),
            Content::Image(key) => {
                let lw = s.size.map_or(1, |(w, _)| w.max(1)) as f64;
                let f = shown.made_for.0 as f64 / lw;
                let r = (rect.x * f, rect.y * f, rect.w * f, rect.h * f);
                let cut: Option<(&DepthMap, Split)> = MapKey::of(key).and_then(|k| {
                    Some((&**cutout::ready(&self.maps, &k)?, behind.split(&k, place)?))
                });
                let in_sight =
                    |x, y| cut.map_or(1.0, |(map, split)| depth::in_sight(map, split, x, y));
                (shown.buffer.thumb.as_ref())
                    .and_then(|t| t.measure_in_sight(r, in_sight))
                    .unwrap_or_else(|| contrast::of_color(key.color))
            }
        }
    }

    /// Bring the widgets up to date: the contrast under each, what their
    /// plugins are asked to draw, their trees on screen (on the root they
    /// show on: `route`); and show the wallpapers staged for them once
    /// they are drawn (or waited for long enough).
    fn sync_desks(&mut self, core: &Core<Self>) {
        if !self.widgets.running() {
            // The dashboards still come and go.
            for i in 0..self.outs.len() {
                self.present_out(core, i, false);
            }
            return;
        }
        // The contrast, and the frames to draw for: an area's with what
        // is under each of its items shown.
        let mut frames: HashMap<String, Vec<(String, Frame)>> = HashMap::new();
        let mut measured: Vec<(String, String, String, wl_shell_lua::ItemFrame)> = Vec::new();
        for i in 0..self.outs.len() {
            // Before the contrast, which is of what isn't covered.
            self.choose_depths(i);
            // The anchored widgets, for the areas' `frame.widgets`.
            let anchored: Vec<(Show, desktop::Rect)> = (self.outs[i].desks.iter())
                .filter(|d| d.item.is_none() && !d.area && d.laid.known)
                .map(|d| (d.show, d.laid.rect))
                .collect();
            for k in 0..self.outs[i].desks.len() {
                let d = &self.outs[i].desks[k];
                // Moving, it keeps what it was measured under.
                let moving = d.item.as_ref().is_some_and(|i| i.moving.is_some());
                let b = match (moving, d.backdrop) {
                    (true, Some(b)) => b,
                    _ => self.backdrop_under(i, d.laid.rect, &d.behind, d.place()),
                };
                let out = &mut self.outs[i];
                let d = &mut out.desks[k];
                let scheme = match (moving, d.scheme) {
                    (true, Some(s)) => s,
                    _ => contrast::scheme(b.luminance, d.scheme),
                };
                d.scheme = Some(scheme);
                d.backdrop = Some(b);
                // Rounded, so a box that moves a little isn't drawn
                // again.
                let backdrop = Some(wl_shell_lua::Backdrop {
                    luminance: (b.luminance * 100.0).round() / 100.0,
                    color: b.color,
                });
                if let Some(item) = &d.item {
                    let shown = d.laid.known && d.view.as_ref().is_some_and(|v| v.size().is_some());
                    if shown && !item.leaving {
                        // Where it rests (where a move started, while it
                        // is moved), from its area's corner.
                        let r = d.laid.rect;
                        let (x, y) = item.moving.map_or((r.x, r.y), |(from, _)| from);
                        let a = item.area;
                        let frame = wl_shell_lua::ItemFrame {
                            output: out.key.clone(),
                            scheme: scheme_name(scheme).into(),
                            backdrop,
                            rect: [x - a.x, y - a.y, r.w, r.h],
                            area: [a.w, a.h],
                        };
                        measured.push((
                            d.instance.clone(),
                            out.key.clone(),
                            item.key.clone(),
                            frame,
                        ));
                    }
                    continue;
                }
                let mut widgets = std::collections::BTreeMap::new();
                if d.area {
                    let a = d.laid.rect;
                    let near = (anchored.iter())
                        .filter(|(s, _)| {
                            (s.on_desktop() && d.show.on_desktop())
                                || (s.on_dashboard() && d.show.on_dashboard())
                        })
                        .map(|(_, r)| [r.x - a.x, r.y - a.y, r.w, r.h]);
                    widgets.insert(out.key.clone(), near.collect());
                }
                frames.entry(d.instance.clone()).or_default().push((
                    out.key.clone(),
                    Frame {
                        w: d.laid.bound.0,
                        h: d.laid.bound.1,
                        scale: out.scale,
                        output: None,
                        anchor: d.anchor.name().into(),
                        scheme: scheme_name(scheme).into(),
                        backdrop,
                        outputs: Vec::new(),
                        items: Default::default(),
                        widgets,
                    },
                ));
            }
        }
        for (instance, key, item, frame) in measured {
            let mine = (frames.get_mut(&instance).into_iter().flatten()).find(|(k, _)| *k == key);
            if let Some((_, f)) = mine {
                f.items.insert(item, frame);
            }
        }
        for (name, _) in &self.config.desktop.0 {
            let instance = widgets::instance(name);
            let mut f = frames.remove(&instance).unwrap_or_default();
            let outputs: Vec<String> = f.iter().map(|(k, _)| k.clone()).collect();
            for (_, frame) in &mut f {
                frame.outputs = outputs.clone();
            }
            self.widgets.want(&instance, f);
        }
        // Their trees.
        let Some(assets) = self.assets.clone() else {
            return;
        };
        let themes = [
            self.config.ui_theme(Scheme::Dark),
            self.config.ui_theme(Scheme::Light),
        ];
        let animations = self.config.widgets.animations;
        for i in 0..self.outs.len() {
            let out = &mut self.outs[i];
            let Some(j) = out.surfaces.iter().position(|s| s.kind == Kind::Wallpaper) else {
                continue;
            };
            let root = out.surfaces[j].surface().clone();
            let dash_root = out.dash.as_ref().and_then(|d| d.root()).cloned();
            // The glass of the wallpaper the widgets are drawn for: the
            // staged one, else the one shown.
            let wall = &out.surfaces[j];
            let picture = (wall.staged.as_ref().map(|st| &st.shown))
                .or(wall.shown())
                .and_then(|s| s.buffer.glass.clone());
            let loading = wall.pending.is_some();
            let size = wall.size.map(|(w, h)| (w as f32, h as f32));
            let mut gone = false;
            let mut hidden = Vec::new();
            for d in &mut out.desks {
                let theme = match d.scheme {
                    Some(Scheme::Light) => themes[1].clone(),
                    _ => themes[0].clone(),
                };
                let max = (d.laid.bound.0 as f32, d.laid.bound.1 as f32);
                // An item's box is its tree's: from its top left corner.
                let anchor = match d.item {
                    Some(_) => Anchor::TopLeft,
                    None => d.anchor,
                };
                let glass = match (d.glass, &picture, size) {
                    (true, Some(image), Some(size)) => {
                        let (at, align) = glass_place(d.laid.rect, anchor);
                        Some(ui::Glass {
                            image: image.clone(),
                            size,
                            at,
                            align,
                        })
                    }
                    _ => None,
                };
                // Without a picture, glass is a card: shown only if none
                // is coming.
                d.glass_wait = d.glass && glass.is_none() && loading;
                // While it moves, nothing is painted: its glass stays as
                // it was until it is dropped.
                let moving = d.item.as_ref().is_some_and(|i| i.moving.is_some());
                let tree = match &d.item {
                    Some(i) => Some(i.tree.clone()),
                    None if d.area => None,
                    None => self.widgets.tree(&d.instance, &out.key),
                };
                match (tree, &mut d.view) {
                    (Some(_), Some(_)) if moving => {}
                    (Some(tree), Some(view)) => {
                        view.set_theme(theme);
                        view.set_max(max);
                        view.set_scale(out.scale);
                        view.set_glass(glass);
                        view.set_animations(animations);
                        view.set_tree(tree);
                    }
                    (Some(tree), None) => {
                        let style = TreeStyle {
                            theme,
                            app: None,
                            radius: 0.0,
                            max,
                            animations,
                            initially_armed: true,
                            glass,
                            drag_threshold: crate::pointer::MOVE_START as f32,
                        };
                        let g = core.g.clone();
                        match TreeView::new(g, assets.clone(), &core.qh, tree, style, out.scale) {
                            Ok(mut view) => {
                                // Its own callbacks, which stop when it
                                // is covered (seen.rs).
                                view.set_own_frames(true);
                                // For pictures of the desktop.
                                view.set_keep_pixels(true);
                                d.view = Some(view);
                                d.view_id = next_tag();
                                d.parent = None;
                                d.at = None;
                            }
                            Err(e) => warn!("{}: {e}", d.instance),
                        }
                    }
                    (None, Some(_)) => {
                        d.view = None;
                        d.parent = None;
                        d.seen.forget();
                        gone = true;
                    }
                    (None, None) => {}
                }
                let before = d.parent.is_some();
                if route(d, &root, dash_root.as_ref()) {
                    hidden.push(d.instance.clone());
                }
                if d.parent.is_some() && (!before || d.at.is_none()) {
                    out.restack = true;
                }
            }
            let key = out.key.clone();
            hidden.dedup();
            for instance in hidden.drain(..) {
                self.tell_seen(&key, &instance);
            }
            self.present_out(core, i, gone);
        }
    }

    /// The boxes of output `i`'s growing items (`Growth`): made when one
    /// starts to grow (on its root, under its tree), painted on the
    /// worker at the size it shows at now with the glass where it is
    /// (so the glass never swims), and dropped once its tree is in. True
    /// if one went: its subsurface goes with the next commit.
    fn grow_layers(&mut self, core: &Core<Self>, i: usize) -> bool {
        let Some(assets) = self.assets.clone() else {
            return false;
        };
        let config = &self.config;
        let out = &mut self.outs[i];
        if !(out.desks.iter()).any(|d| d.veil.is_some() || d.layer.is_some()) {
            return false;
        }
        let wall = out.surfaces.iter().find(|s| s.kind == Kind::Wallpaper);
        let picture = (wall.and_then(|w| w.staged.as_ref().map(|st| &st.shown).or(w.shown())))
            .and_then(|s| s.buffer.glass.clone());
        let size = wall.and_then(|w| w.size).map(|(w, h)| (w as f32, h as f32));
        let animations = config.widgets.animations;
        let mut gone = false;
        for d in &mut out.desks {
            let shows = match (&d.item, &d.parent, d.drawn, d.veil) {
                (Some(item), Some(parent), Some((r, _)), Some(_)) => Some((item, parent, r)),
                _ => None,
            };
            let Some((item, parent, r)) = shows else {
                gone |= d.layer.take().is_some();
                continue;
            };
            // In whole pixels, so a box that moves less than one isn't
            // painted again.
            let rect = desktop::Rect::new(
                r.x.round(),
                r.y.round(),
                r.w.round().max(1.0),
                r.h.round().max(1.0),
            );
            if d.layer
                .as_ref()
                .is_some_and(|l| l.painted == Some(rect) && l.parent == *parent)
            {
                continue;
            }
            let theme = config.ui_theme(d.scheme.unwrap_or(Scheme::Dark));
            let tree = Arc::new(item.tree.alone(rect.w as f32, rect.h as f32));
            let glass = match (d.glass, &picture, size) {
                (true, Some(image), Some(size)) => Some(ui::Glass {
                    image: image.clone(),
                    size,
                    at: (rect.x as f32, rect.y as f32),
                    align: (0.0, 0.0),
                }),
                _ => None,
            };
            let max = (
                rect.w.max(d.laid.bound.0) as f32,
                rect.h.max(d.laid.bound.1) as f32,
            );
            match &mut d.layer {
                Some(l) => {
                    if l.parent != *parent {
                        l.view.attach(parent);
                        l.parent = parent.clone();
                        out.restack = true;
                    }
                    l.view.set_theme(theme);
                    l.view.set_max(max);
                    l.view.set_scale(out.scale);
                    l.view.set_glass(glass);
                    l.view.set_tree(tree);
                    l.painted = Some(rect);
                }
                None => {
                    let style = TreeStyle {
                        theme,
                        app: None,
                        radius: 0.0,
                        max,
                        animations,
                        initially_armed: true,
                        glass,
                        drag_threshold: crate::pointer::MOVE_START as f32,
                    };
                    let g = core.g.clone();
                    match TreeView::new(g, assets.clone(), &core.qh, tree, style, out.scale) {
                        Ok(mut view) => {
                            view.attach(parent);
                            d.layer = Some(GrowLayer {
                                view,
                                parent: parent.clone(),
                                painted: Some(rect),
                            });
                            out.restack = true;
                        }
                        Err(e) => warn!("{}: {e}", d.instance),
                    }
                }
            }
        }
        gone
    }

    /// Show output `i`'s widgets as painted (and `gone`: one went), in
    /// one commit of its root with where they take the pointer; with
    /// the wallpaper staged for them once they are drawn for it (until
    /// then, they wait too, but those on the dashboard). The dashboard
    /// with its widgets, as far as it has come in, and its veil from the
    /// wallpaper shown. Then watch whether they are seen.
    fn present_out(&mut self, core: &Core<Self>, i: usize, gone: bool) {
        let animations = self.config.widgets.animations;
        if !(self.outs[i].surfaces.iter()).any(|s| s.kind == Kind::Wallpaper) {
            return;
        }
        // Items in flight: where they are now. The pointer finds them
        // only at rest, and the input region waits till all are. Growing
        // ones' boxes are painted where they are.
        let flew = self.outs[i].last_step.is_some();
        let (flying, flown) = fly(&mut self.outs[i], animations, Instant::now());
        if flew && !flying && self.config.depth.enabled {
            // At rest, items may go behind something again.
            let _ = core.timer(Duration::ZERO, |s: &mut Self, _| s.dirty = true);
        }
        let layered = self.grow_layers(core, i);
        let out = &mut self.outs[i];
        let Some(j) = out.surfaces.iter().position(|s| s.kind == Kind::Wallpaper) else {
            return;
        };
        let gone = gone || flown || layered;
        let surface = &mut out.surfaces[j];
        let root = surface.surface().clone();
        // The dashboard's root, how its widgets show now, and whether
        // they all move.
        let dash = (out.dash.as_ref()).and_then(|d| {
            let progress = d.fade.widgets();
            let shows = DashShows {
                root: d.root()?.clone(),
                alpha: progress,
                scale: dashboard::scale(d.zoom, progress),
                moving: d.dirty,
            };
            Some(shows)
        });
        let color = out.wallpaper.color;
        // Views that went on a root, or an item raised: every view in
        // its place, items below widgets.
        let restacked = std::mem::take(&mut out.restack);
        if restacked {
            let bottom = surface.top_slot().clone();
            restack(&out.desks, &root, &bottom, out.dash.as_ref());
        }
        let gone = gone || restacked;
        let maps = &self.maps;
        let enabled = self.config.depth.enabled;
        let staged_ready = surface.staged.as_ref().map(|staged| {
            let widgets = &self.widgets;
            let key = &out.key;
            // Its map is being read.
            let reading = enabled
                && cutout::map_key(&staged.shown.content)
                    .is_some_and(|k| matches!(maps.get(&k), Some(MapState::Loading)));
            Instant::now() >= staged.until
                || (out.desks.iter()).all(|d| {
                    !widgets.waiting(&d.instance, key)
                        && d.view.as_ref().is_none_or(|v| v.ready())
                        && !(reading && d.hideable())
                })
        });
        match staged_ready {
            Some(false) => {
                // Only the dashboard moves on meanwhile.
                let only = dash.as_ref().map(|d| &d.root);
                let (_, on_dash) = match only {
                    Some(only) => present_desks(&mut out.desks, false, dash.as_ref(), Some(only)),
                    None => (false, false),
                };
                if commit_dash(&mut out.dash, surface, color, on_dash, &core.qh) {
                    flush_desks(&mut out.desks);
                }
            }
            Some(true) => {
                present_desks(&mut out.desks, true, dash.as_ref(), None);
                let staged = surface.staged.take().expect("staged");
                if !flying {
                    surface.set_input(input_rects(&out.desks, &self.widgets, &root));
                } else {
                    surface.want_frame(&core.qh);
                }
                surface.swap(staged.shown, staged.transition);
                cut_out(out, j, maps, core, true);
                let surface = &mut out.surfaces[j];
                surface.render(&core.qh);
                commit_dash(&mut out.dash, surface, color, true, &core.qh);
                flush_desks(&mut out.desks);
            }
            None => {
                let (on_wall, on_dash) = present_desks(&mut out.desks, false, dash.as_ref(), None);
                let cut = cut_out(out, j, maps, core, true);
                let surface = &mut out.surfaces[j];
                let presented = on_wall || gone || flying || cut;
                // Where they take the pointer, with where they are, once
                // all are at rest; the next step with the next frame.
                let input =
                    !flying && surface.set_input(input_rects(&out.desks, &self.widgets, &root));
                if flying {
                    surface.want_frame(&core.qh);
                    // And of the dashboard, which may cover it.
                    if let Some(d) = &mut out.dash {
                        d.want_frame();
                    }
                }
                if presented || input {
                    surface.commit_root();
                }
                let dashed = commit_dash(&mut out.dash, surface, color, on_dash || gone, &core.qh);
                if presented || dashed {
                    flush_desks(&mut out.desks);
                }
            }
        }
        self.watch_seen(core, i);
    }

    // -- the dashboard -----------------------------------------------------

    /// Bring the dashboard on output `i` in (made if there is none), or
    /// send it away (at once if it never came: it isn't configured yet).
    fn set_dashboard(
        &mut self,
        core: &Core<Self>,
        i: usize,
        open: bool,
        settings: &config::Dashboard,
    ) -> Result<(), String> {
        let out = &mut self.outs[i];
        match &mut out.dash {
            Some(d) if !open && d.root().is_none() => self.drop_dashboard(i),
            Some(d) => {
                if d.set_open(open) {
                    self.redraw = true;
                }
            }
            None if open => {
                // Comes in once configured.
                let d = Dashboard::new(core.g.clone(), &out.output, settings, &core.qh)
                    .map_err(|e| format!("dashboard on {}: {e}", out.key))?;
                out.dash = Some(d);
            }
            None => {}
        }
        Ok(())
    }

    /// Whether a dashboard is open (or coming in) on output `i`.
    fn dashboard_open(&self, i: usize) -> bool {
        self.outs[i].dash.as_ref().is_some_and(|d| d.fade.open())
    }

    /// Send every dashboard away.
    fn close_dashboards(&mut self) {
        for i in 0..self.outs.len() {
            match &mut self.outs[i].dash {
                Some(d) if d.root().is_none() => self.drop_dashboard(i),
                Some(d) => {
                    if d.set_open(false) {
                        self.redraw = true;
                    }
                }
                None => {}
            }
        }
    }

    /// Drop the dashboard on output `i` (gone out, or not wanted): its
    /// widgets come off it first, and go back where they show with the
    /// next sync; those only on it aren't seen anymore.
    fn drop_dashboard(&mut self, i: usize) {
        let out = &mut self.outs[i];
        let Some(dash) = out.dash.take() else {
            return;
        };
        let mut hidden = Vec::new();
        for d in &mut out.desks {
            if d.parent.as_ref() != Some(dash.surface()) {
                continue;
            }
            if let Some(view) = &mut d.view {
                view.detach();
            }
            d.parent = None;
            d.at = None;
            d.seen.forget();
            if !d.show.on_desktop() && d.seen.hide() {
                hidden.push(d.instance.clone());
            }
        }
        let key = out.key.clone();
        drop(dash);
        hidden.dedup();
        for instance in hidden {
            self.tell_seen(&key, &instance);
        }
        // It had the pointer, if anything did: no Leave comes now.
        self.pointer_left();
        self.dirty = true;
    }

    /// Tell the plugin of `instance` on output `key` whether it is seen
    /// there: a widget while it is, an area while any of its items is.
    fn tell_seen(&mut self, key: &str, instance: &str) {
        let mut desks = (self.outs.iter())
            .filter(|o| o.key == key)
            .flat_map(|o| &o.desks)
            .filter(|d| d.instance == instance && !d.area && (d.view.is_some() || d.item.is_none()))
            .peekable();
        if desks.peek().is_none() {
            return;
        }
        let seen = desks.any(|d| !d.seen.hidden());
        self.widgets.set_seen(instance, key, seen);
    }

    /// The widgets on output `i` that wait for a frame callback: check
    /// that it comes (seen.rs).
    fn watch_seen(&mut self, core: &Core<Self>, i: usize) {
        let now = Instant::now();
        let out = &mut self.outs[i];
        for d in &mut out.desks {
            if !d.view.as_ref().is_some_and(|v| v.frame_pending()) {
                continue;
            }
            if let Some(after) = d.seen.asked(now) {
                let id = (out.key.clone(), d.id);
                let _ = core.timer(after, move |s: &mut Self, core| s.check_seen(core, id));
            }
        }
    }

    /// The check of whether widget `id` is seen (`watch_seen`).
    fn check_seen(&mut self, core: &mut Core<Self>, id: (String, u64)) {
        let (key, desk) = &id;
        let Some(d) = (self.outs.iter_mut())
            .filter(|o| o.key == *key)
            .flat_map(|o| &mut o.desks)
            .find(|d| d.id == *desk)
        else {
            return;
        };
        let (hidden, again) = d.seen.check(Instant::now());
        if hidden {
            let instance = d.instance.clone();
            self.tell_seen(key, &instance);
        }
        if let Some(after) = again {
            let _ = core.timer(after, move |s: &mut Self, core| s.check_seen(core, id));
        }
    }

    /// Set the timers of the widgets' live layers and animations: each
    /// once per tick, and only once its last frame is on screen (so not
    /// while it isn't seen).
    fn schedule_ticks(&mut self, core: &Core<Self>) {
        for out in &mut self.outs {
            for d in &mut out.desks {
                let Some(due) = d.view.as_mut().and_then(|v| v.tick_due()) else {
                    continue;
                };
                let id = (out.key.clone(), d.view_id);
                let _ = core.timer(due, move |s: &mut Self, _| s.desk_tick(id));
            }
        }
    }

    /// Widget `id`'s timer: its moving layers are painted for now, its
    /// canvases show their frames of now; what its inputs tell the
    /// plugin goes.
    fn desk_tick(&mut self, (key, view): (String, u64)) {
        let Some(d) = (self.outs.iter_mut())
            .filter(|o| o.key == key)
            .flat_map(|o| &mut o.desks)
            .find(|d| d.view.is_some() && d.view_id == view)
        else {
            return;
        };
        let Some(v) = &mut d.view else { return };
        v.tick();
        let events = v.take_events();
        d.dirty = true;
        let instance = d.instance.clone();
        let item = d.item.as_ref().map(|i| i.key.clone());
        for (node, ev) in events {
            (self.widgets).interact(&instance, &key, item.clone(), node, ev, None);
        }
        self.redraw = true;
    }

    // -- the pointer -------------------------------------------------------

    /// A pointer event on a wallpaper's root or a dashboard's: to the
    /// widget or item it is for (see `pointer.rs`), in its tree's
    /// coordinates. A press on a dashboard beside its widgets sends the
    /// dashboards away.
    fn pointer_event(&mut self, core: &Core<Self>, event: &PointerEvent) {
        let on = |o: &Out| {
            (o.surfaces.iter()).any(|s| s.kind == Kind::Wallpaper && *s.surface() == event.surface)
                || (o.dash.as_ref()).is_some_and(|d| *d.surface() == event.surface)
        };
        let Some(i) = self.outs.iter().position(on) else {
            return;
        };
        let on_dash = (self.outs[i].dash.as_ref()).is_some_and(|d| *d.surface() == event.surface);
        if let PointerEventKind::Leave { .. } = event.kind {
            self.pointer_left();
            return;
        }
        let (x, y) = event.position;
        let out = &self.outs[i];
        let under: Option<DeskId> = (desk_at(&out.desks, &self.widgets, &event.surface, x, y))
            .map(|k| desk_id(&out.key, &out.desks[k]));
        let (target, left) = self.pointer.moved(under.clone());
        if let Some(desk) = left {
            self.leave_desk(&desk, false);
        }
        if on_dash && target.is_none() && matches!(event.kind, PointerEventKind::Press { .. }) {
            self.close_dashboards();
            return;
        }
        let released = match event.kind {
            PointerEventKind::Release { button, .. } => Some(button),
            _ => None,
        };
        self.pointer_on(core, event, i, target.as_ref(), under.as_ref());
        // Released off the widget it was pressed on: the one under the
        // pointer has it now.
        if let Some(button) = released {
            self.pointer.release(button, None);
            if let (_, Some(desk)) = self.pointer.moved(under) {
                self.leave_desk(&desk, false);
            }
        }
    }

    /// The pointer left the wallpaper (or the dashboard it was on went):
    /// the hover of what it was over ends, and a press on it; a move
    /// ends where it is, without `on_move`.
    fn pointer_left(&mut self) {
        if let Some((desk, grabbed, moving)) = self.pointer.left() {
            if moving {
                self.end_move(&desk, false);
            }
            self.leave_desk(&desk, grabbed);
        }
    }

    /// `event` on output `i`, for the widget `target` (with `under` the
    /// one under the pointer): to its tree, and what that makes of it to
    /// its plugin; or a move of the item it is.
    fn pointer_on(
        &mut self,
        core: &Core<Self>,
        event: &PointerEvent,
        i: usize,
        target: Option<&DeskId>,
        under: Option<&DeskId>,
    ) {
        let Some(target) = target.filter(|t| t.0 == self.outs[i].key) else {
            return;
        };
        let output = self.outs[i].key.clone();
        let (x, y) = event.position;
        if let PointerEventKind::Motion { .. } = event.kind
            && let Some(drag) = self.pointer.drag((x, y))
        {
            self.drag(target, drag);
            return;
        }
        let moving = self.pointer.moving().is_some();
        let Some(d) = find_desk(&mut self.outs, target) else {
            return;
        };
        let instance = d.instance.clone();
        let item = d.item.as_ref().map(|i| i.key.clone());
        let movable = d.item.as_ref().is_some_and(|i| i.movable);
        let hooks = self.widgets.hooks(&instance).unwrap_or_default();
        let (Some(view), Some((ax, ay))) = (d.view.as_mut(), d.at) else {
            return;
        };
        let (lx, ly) = ((x - ax) as f32, (y - ay) as f32);
        let mut told = None;
        let mut click = None;
        let mut moved = false;
        let mut steps = Vec::new();
        match &event.kind {
            PointerEventKind::Press { button, .. } => {
                // A left press on a node's, a right press on a flip's
                // (which turns it), is no click on the widget.
                let node = match *button {
                    pointer::BTN_LEFT => view.takes_press(lx, ly),
                    pointer::BTN_RIGHT => view.turns_at(lx, ly),
                    _ => false,
                };
                let moves = movable && view.lets_move(lx, ly);
                (self.pointer).press(target.clone(), *button, !node, (x, y), moves);
                told = view.pointer(&event.kind, lx, ly);
            }
            PointerEventKind::Release { button, .. } => {
                told = view.pointer(&event.kind, lx, ly);
                let released = self.pointer.release(*button, under);
                click = released.click.filter(|_| hooks.on_click);
                moved = released.moved;
            }
            PointerEventKind::Axis {
                horizontal,
                vertical,
                ..
            } if !view.takes_wheel(lx, ly) => {
                if hooks.on_scroll {
                    steps = self.pointer.wheel(target, horizontal, vertical);
                }
            }
            // While it moves, hover stays as it was.
            PointerEventKind::Motion { .. } if moving => {}
            _ => told = view.pointer(&event.kind, lx, ly),
        }
        // What it tells from its own state (a flip it turned, a page it
        // goes to) goes now too, not at its next tick.
        let later = view.take_events();
        if let Some((key, ev)) = told.and_then(TreeOutput::event) {
            let activation = match ev {
                PopupEvent::Click | PopupEvent::Link(_) | PopupEvent::Toggle(_) => {
                    activation(core, &event.surface)
                }
                _ => None,
            };
            (self.widgets).interact(&instance, &output, item.clone(), key, ev, activation);
        }
        for (key, ev) in later {
            (self.widgets).interact(&instance, &output, item.clone(), key, ev, None);
        }
        if let Some(button) = click {
            let activation = activation(core, &event.surface);
            (self.widgets).click(&instance, &output, item.clone(), button, activation);
        }
        for dir in steps {
            self.widgets.scroll(&instance, &output, item.clone(), dir);
        }
        if moved {
            self.end_move(target, true);
        }
    }

    /// The item `id` is moved by the pointer (`drag`): it starts (its
    /// press is off, and it goes over its placement's other items), or
    /// goes on, kept in its area. Only presented, paced by its frame
    /// callbacks (`present_desks`).
    fn drag(&mut self, id: &DeskId, drag: pointer::Drag) {
        let Some(d) = self.desk(id) else {
            self.pointer.stop_move();
            self.hold_target(None);
            return;
        };
        let rect = d.laid.rect;
        let Some(item) = &mut d.item else {
            return;
        };
        let (dx, dy) = match drag {
            pointer::Drag::Start(dx, dy) => {
                item.moving = Some(((rect.x, rect.y), (rect.x, rect.y)));
                item.lift = next_tag();
                if let Some(view) = &mut d.view {
                    view.cancel_press();
                }
                (dx, dy)
            }
            pointer::Drag::Step(dx, dy) => (dx, dy),
        };
        let Some(item) = &mut d.item else {
            return;
        };
        let Some((from, _)) = item.moving else {
            return;
        };
        let to = items::clamp(item.area, (rect.w, rect.h), (from.0 + dx, from.1 + dy));
        let to = (to.0.round(), to.1.round());
        item.moving = Some((from, to));
        d.laid.rect.x = to.0;
        d.laid.rect.y = to.1;
        // What is on it goes with it (and up with it).
        let (sx, sy) = (to.0 - rect.x, to.1 - rect.y);
        let start = matches!(drag, pointer::Drag::Start(..));
        if let Some(out) = self.outs.iter_mut().find(|o| o.key == id.0)
            && let Some(k) = (out.desks.iter()).position(|d| desk_id(&out.key, d) == *id)
        {
            for c in descendants(&out.desks, k) {
                let d = &mut out.desks[c];
                d.laid.rect.x += sx;
                d.laid.rect.y += sy;
                if let Some(i) = d.item.as_mut().filter(|_| start) {
                    i.lift = next_tag();
                }
            }
            // Raised: the order of the desks, and of their subsurfaces.
            if start {
                out.restack = true;
            }
        }
        if start {
            self.dirty = true;
        }
        self.hold_target(Some(id));
        self.redraw = true;
    }

    /// The drop target under the center of item `moving` as it is now
    /// (None: no move), among its placement's other items that are
    /// targets (not those on it), is held hovered; the one it left is
    /// let go. Nothing asks the plugin.
    fn hold_target(&mut self, moving: Option<&DeskId>) {
        let target = moving.and_then(|id| {
            let out = self.outs.iter().find(|o| o.key == id.0)?;
            let k = (out.desks.iter()).position(|d| desk_id(&out.key, d) == *id)?;
            let r = out.desks[k].laid.rect;
            let center = (r.x + r.w / 2.0, r.y + r.h / 2.0);
            let on_it = descendants(&out.desks, k);
            let targets: Vec<(usize, desktop::Rect)> = (out.desks.iter().enumerate())
                .filter(|&(j, d)| j != k && !on_it.contains(&j) && d.name == out.desks[k].name)
                .filter(|(_, d)| d.item.as_ref().is_some_and(|i| i.target) && d.still())
                .filter_map(|(j, d)| Some((j, d.shown()?)))
                .collect();
            let rects: Vec<desktop::Rect> = targets.iter().map(|(_, r)| *r).collect();
            let n = pointer::target_at(&rects, center)?;
            Some(desk_id(&out.key, &out.desks[targets[n].0]))
        });
        let (hold, gone) = self.pointer.hold(target);
        for (id, on) in [(gone, false), (hold, true)] {
            if let Some(view) = id
                .and_then(|id| self.desk(&id))
                .and_then(|d| d.view.as_mut())
            {
                view.hold_hover(on);
                self.redraw = true;
            }
        }
    }

    /// The move of item `id` ends: it stays where it is (until the next
    /// list says otherwise), measured there; with `tell`, its plugin
    /// hears `on_move`.
    fn end_move(&mut self, id: &DeskId, tell: bool) {
        // What it was over is let go.
        self.hold_target(None);
        let Some(d) = self.desk(id) else {
            return;
        };
        let rect = d.laid.rect;
        let instance = d.instance.clone();
        let Some(item) = &mut d.item else {
            return;
        };
        if item.moving.take().is_none() {
            return;
        }
        let at = items::fractions(item.area, rect);
        item.dropped = Some(at);
        let key = item.key.clone();
        if tell {
            self.widgets.moved(&instance, &id.0, &key, at);
        }
        self.dirty = true;
    }

    /// The pointer left widget `desk`: its hover ends, and with
    /// `grabbed`, the press on it.
    fn leave_desk(&mut self, desk: &DeskId, grabbed: bool) {
        let Some(view) = self.desk(desk).and_then(|d| d.view.as_mut()) else {
            return;
        };
        if grabbed {
            view.cancel_press();
        }
        view.pointer(&PointerEventKind::Leave { serial: 0 }, -1.0, -1.0);
    }

    // -- requests ----------------------------------------------------------

    fn serve(&mut self, core: &mut Core<Self>) {
        let Some(listener) = &self.listener else {
            return;
        };
        for incoming in listener.take() {
            let Incoming::Request { client, req } = incoming else {
                continue;
            };
            if let WallpaperRequest::Snapshot { output, have } = &req {
                match self.snapshot(output.as_deref(), have.as_deref()) {
                    Ok(Some((token, img))) => {
                        let what = format!("{token} {} {}", img.width, img.height);
                        client.answer_with_fd(Reply::Shared(what), img.as_fd());
                    }
                    Ok(None) => client.answer(Reply::Done),
                    Err(e) => client.answer(Reply::Error(e)),
                }
                continue;
            }
            let reply = {
                let mut warn = |m: String| client.send(&Reply::Warn(m));
                self.handle(core, req, &mut warn)
            };
            client.answer(reply.unwrap_or_else(Reply::Error));
        }
    }

    /// A picture of output `key`'s desktop (None: the only output), as it
    /// shows now: its wallpaper with its widgets, at the wallpaper's
    /// buffer size (snapshot.rs); with its token. None if `have` is its
    /// token: the client's is still good.
    fn snapshot(
        &self,
        key: Option<&str>,
        have: Option<&str>,
    ) -> Result<Option<(String, SharedImage)>, String> {
        let out = match key {
            Some(k) => (self.outs.iter())
                .find(|o| o.key == k)
                .or_else(|| (self.outs.iter()).find(|o| o.ident.name.as_deref() == Some(k)))
                .ok_or_else(|| format!("no wallpaper on output {k:?}"))?,
            None => match &self.outs[..] {
                [out] => out,
                _ => return Err("which output? (there are several)".into()),
            },
        };
        let surface = (out.surfaces.iter())
            .find(|s| s.kind == Kind::Wallpaper)
            .ok_or_else(|| format!("no wallpaper on output {:?}", out.key))?;
        let (Some(shown), Some((lw, _))) = (surface.shown(), surface.size) else {
            return Err(format!("output {:?} shows nothing yet", out.key));
        };
        let (bw, bh) = shown.made_for;
        // Buffer pixels per logical pixel.
        let f = bw as f64 / lw.max(1) as f64;
        // Those on the desktop, also while they are on the dashboard; the
        // ones behind something first, each with its cutout.
        let map = cutout::map_key(&shown.content).and_then(|k| cutout::ready(&self.maps, &k));
        let logical = surface.size.unwrap_or((1, 1));
        let mut desks: Vec<_> = (out.desks.iter())
            .filter(|d| d.show.on_desktop())
            .filter_map(|d| {
                let cut = map.and_then(|m| Some((m, d.behind.picture(shown, logical)?)));
                Some((d.view.as_ref()?, d.at?, cut))
            })
            .collect();
        desks.sort_by(|a, b| {
            let depth = |c: &Option<(_, (Split, _))>| c.as_ref().map(|(_, (s, _))| s.threshold);
            by_depth(depth(&a.2), depth(&b.2))
        });
        let mut shots = Vec::new();
        for (view, (x, y), cut) in desks {
            shots.extend(view.shots().into_iter().map(|s| {
                let r = s.rect;
                let rect = ((x + r.x) * f, (y + r.y) * f, r.w * f, r.h * f);
                (Picture::Shot(s), rect)
            }));
            if let Some((map, (split, px))) = cut {
                let rect = (px.x as f64, px.y as f64, px.w as f64, px.h as f64);
                shots.push((Picture::Cutout(map, split, px), rect));
            }
        }
        let made_of: Vec<_> = (shots.iter())
            .map(|(p, r)| match p {
                Picture::Shot(s) => (s.serial, *r),
                Picture::Cutout(_, split, _) => (split.threshold.to_bits(), *r),
            })
            .collect();
        let token = snapshot::token(shown.buffer.serial, (bw, bh), &made_of);
        if have == Some(token.as_str()) {
            return Ok(None);
        }
        let start = Instant::now();
        let mut img = match (&shown.content, &shown.buffer.pixels) {
            (_, Some(px)) if (px.width, px.height) == (bw, bh) => px.with_data(|data| Image {
                width: bw,
                height: bh,
                data: data.to_vec(),
            }),
            (Content::Color(c), _) => snapshot::filled(bw, bh, *c),
            (Content::Image(key), _) => snapshot::filled(bw, bh, key.color),
        };
        for (picture, rect) in &shots {
            let mut draw = |pixels: &[u8], width, height| {
                let layer = Layer {
                    pixels,
                    width,
                    height,
                    rect: *rect,
                };
                snapshot::draw(&mut img, &layer);
            };
            match picture {
                Picture::Shot(s) => {
                    (s.pixels).with_data(|p| draw(p, s.pixels.width, s.pixels.height));
                }
                Picture::Cutout(map, split, px) => {
                    if let Some(wall) = &shown.buffer.pixels {
                        let cut = wall.with_data(|p| depth::layer(p, map, *split, *px));
                        draw(&cut, px.w, px.h);
                    }
                }
            }
        }
        let shared = SharedImage::new(img.width, img.height, &img.data)
            .map_err(|e| format!("picture of {:?}: {e}", out.key))?;
        info!(
            "picture of {}: {}x{}, {} layers, in {} ms",
            out.key,
            bw,
            bh,
            shots.len(),
            start.elapsed().as_millis()
        );
        Ok(Some((token, shared)))
    }

    fn handle(
        &mut self,
        core: &mut Core<Self>,
        req: WallpaperRequest,
        warn: &mut dyn FnMut(String),
    ) -> Result<Reply, String> {
        let pattern = |o: Option<&String>| o.map(|o| Pattern::new(o)).transpose();
        match req {
            WallpaperRequest::Nothing => Err("empty request".into()),
            WallpaperRequest::Set {
                output,
                scheme,
                value,
            } => {
                let value = value.ok_or("nothing to set")?;
                let pattern = pattern(output.as_ref())?;
                if let Value::Image(path) = &value {
                    crate::loader::probe(path)?;
                }
                if let Some(p) = &pattern
                    && !core
                        .outputs()
                        .iter()
                        .any(|o| p.matches(&config::ident(&o.ident)))
                {
                    warn(format!(
                        "no output matches {:?} now; kept for when one does",
                        p.as_str()
                    ));
                }
                self.update_scheme(core);
                let schemes = match scheme {
                    Some(s) => vec![s],
                    None if self.config.follows_scheme() => vec![self.scheme],
                    None => vec![Scheme::Dark, Scheme::Light],
                };
                for s in schemes {
                    self.state.set(s, pattern.clone(), value.clone());
                }
                self.save_state()?;
                self.dirty = true;
                Ok(Reply::Done)
            }
            WallpaperRequest::Reset { output, scheme } => {
                let pattern = pattern(output.as_ref())?;
                let schemes = match scheme {
                    Some(s) => vec![s],
                    None => vec![Scheme::Dark, Scheme::Light],
                };
                let mut any = false;
                for s in schemes {
                    any |= self.state.reset(s, pattern.as_ref());
                }
                if !any {
                    warn("there was nothing to reset".into());
                    return Ok(Reply::Done);
                }
                self.save_state()?;
                self.dirty = true;
                Ok(Reply::Done)
            }
            WallpaperRequest::Get { output } => {
                let pattern = pattern(output.as_ref())?;
                let mut lines = Vec::new();
                for o in core.outputs() {
                    let ident = config::ident(&o.ident);
                    if let Some(p) = &pattern
                        && !p.matches(&ident)
                        && p.as_str() != o.key
                    {
                        continue;
                    }
                    if let Some(w) = resolve(&self.config, &self.state, &ident, self.scheme) {
                        lines.push(format!("{}\t{}", o.key, w.source));
                    }
                }
                match (lines.is_empty(), &pattern) {
                    (true, Some(p)) => Err(format!(
                        "no output with a wallpaper matches {:?}",
                        p.as_str()
                    )),
                    (true, None) => Ok(Reply::Done),
                    (false, _) => Ok(Reply::Picked(lines.join("\n"))),
                }
            }
            WallpaperRequest::Snapshot { .. } => Err("snapshot: answered with a picture".into()),
            WallpaperRequest::Reload => {
                self.reload_config(warn);
                self.reload_state(warn);
                self.failed.clear();
                self.retry_maps();
                self.dirty = true;
                Ok(Reply::Done)
            }
            WallpaperRequest::Dashboard { output, show } => {
                let settings = self.config.dashboard().ok_or(
                    "no dashboard: add [dashboard] to the config, or `show = \"dashboard\"` \
                     (or \"both\") to a [desktop.*] widget",
                )?;
                let pattern = pattern(output.as_ref())?;
                let matched: Vec<usize> = (0..self.outs.len())
                    .filter(|&i| {
                        let out = &self.outs[i];
                        pattern
                            .as_ref()
                            .is_none_or(|p| p.matches(&out.ident) || p.as_str() == out.key)
                    })
                    .collect();
                if matched.is_empty() {
                    return Err(match &pattern {
                        Some(p) => format!("no output with a wallpaper matches {:?}", p.as_str()),
                        None => "no output has a wallpaper".into(),
                    });
                }
                // Toggled: away if it is open on any of them.
                let open = show.unwrap_or_else(|| !matched.iter().any(|&i| self.dashboard_open(i)));
                for i in matched {
                    self.set_dashboard(core, i, open, &settings)?;
                }
                Ok(Reply::Done)
            }
        }
    }
}

impl Program for WlWallpaper {
    fn output_new(&mut self, _: &mut Core<Self>, _: &WlOutput) {
        self.dirty = true;
    }

    fn output_update(&mut self, _: &mut Core<Self>, output: &WlOutput) {
        self.closed.retain(|(o, _)| o != output);
        self.dirty = true;
    }

    fn output_removed(&mut self, _: &mut Core<Self>, output: &WlOutput) {
        self.outs.retain(|o| &o.output != output);
        self.closed.retain(|(o, _)| o != output);
        self.dirty = true;
    }

    fn layer_closed(&mut self, _: &mut Core<Self>, layer: &LayerSurface) {
        if let Some(i) =
            (self.outs.iter()).position(|o| o.dash.as_ref().is_some_and(|d| d.is(layer)))
        {
            self.drop_dashboard(i);
            return;
        }
        for out in &mut self.outs {
            if let Some(j) = out.surfaces.iter().position(|s| s.is(layer)) {
                // The widgets' subsurfaces go before their parent.
                if out.surfaces[j].kind == Kind::Wallpaper {
                    out.desks.clear();
                }
                let surface = out.surfaces.remove(j);
                self.closed.push((out.output.clone(), surface.kind));
            }
        }
    }

    fn layer_configure(
        &mut self,
        core: &mut Core<Self>,
        layer: &LayerSurface,
        configure: LayerSurfaceConfigure,
    ) {
        if let Some(i) =
            (self.outs.iter()).position(|o| o.dash.as_ref().is_some_and(|d| d.is(layer)))
        {
            let size = match configure.new_size {
                (0, _) | (_, 0) => core
                    .output(&self.outs[i].output)
                    .and_then(|o| o.logical_size)
                    .map(|(w, h)| (w.max(1) as u32, h.max(1) as u32))
                    .unwrap_or((1, 1)),
                size => size,
            };
            if let Some(d) = &mut self.outs[i].dash {
                d.configure(size, &core.qh);
            }
            self.dirty = true;
            return;
        }
        let Some(surface) = self.find(|s| s.is(layer)) else {
            return;
        };
        let size = match configure.new_size {
            (0, _) | (_, 0) => core
                .output(&surface.output)
                .and_then(|o| o.logical_size)
                .map(|(w, h)| (w.max(1) as u32, h.max(1) as u32))
                .unwrap_or((1, 1)),
            size => size,
        };
        surface.configure(size, &core.qh);
        self.dirty = true;
    }

    /// A root's frame callback moves its crossfade on, a dashboard's its
    /// fade (dropped once gone); a widget's says its last frame is on
    /// screen, and that it is seen.
    fn frame(&mut self, core: &mut Core<Self>, wl: &WlSurface, time: u32) {
        let qh = core.qh.clone();
        if let Some(i) =
            (self.outs.iter()).position(|o| o.dash.as_ref().is_some_and(|d| d.surface() == wl))
        {
            let d = self.outs[i].dash.as_mut().expect("dashboard");
            d.frame(time);
            match d.fade.gone() {
                true => self.drop_dashboard(i),
                false => self.redraw = true,
            }
            return;
        }
        let mut seen = None;
        'outs: for out in &mut self.outs {
            if let Some(j) = out.surfaces.iter().position(|s| s.surface() == wl) {
                let faded = out.surfaces[j].frame(time);
                // The cutouts follow the fade, in the same commit.
                let cut = out.surfaces[j].kind == Kind::Wallpaper
                    && cut_out(out, j, &self.maps, core, false);
                match faded {
                    true => out.surfaces[j].render(&qh),
                    false if cut => out.surfaces[j].commit_root(),
                    false => {}
                }
                for d in &mut out.desks {
                    d.behind.flush();
                }
                // Items in flight take their next step.
                if out.last_step.is_some() {
                    self.redraw = true;
                }
                return;
            }
            for d in &mut out.desks {
                let Some(view) = (d.view.as_mut()).filter(|v| v.frame_surface() == Some(wl)) else {
                    continue;
                };
                view.frame_done();
                // A move waits for this to show its next step.
                if d.item.as_ref().is_some_and(|i| i.moving.is_some()) {
                    self.redraw = true;
                }
                if d.seen.shown() {
                    seen = Some((out.key.clone(), d.instance.clone()));
                }
                break 'outs;
            }
        }
        if let Some((key, instance)) = seen {
            self.tell_seen(&key, &instance);
        }
    }

    fn pointer(&mut self, core: &mut Core<Self>, event: &PointerEvent) {
        self.pointer_event(core, event);
    }

    /// Escape sends the dashboards away (they have the keyboard while
    /// they are open).
    fn key(&mut self, _: &mut Core<Self>, event: &KeyEvent, _repeat: bool) {
        if event.keysym == Keysym::Escape {
            self.close_dashboards();
        }
    }
}

/// An activation token for the last press on `surface`, for a handler
/// that starts or raises something.
fn activation(core: &Core<WlWallpaper>, surface: &WlSurface) -> Option<Activation> {
    wl_shell_core::activation::requester(core, surface).map(Activation::new)
}

impl Desk {
    /// Where the config puts it.
    fn place(&self) -> Place {
        (self.anchor, self.margin)
    }

    /// Whether it may go behind what is near in the wallpaper: its
    /// placement (and for an item, itself) says so, and it has no glass;
    /// an item also not on a parent, or while it moves.
    fn hideable(&self) -> bool {
        self.may_hide
            && !self.area
            && !self.glass
            && self.show.on_desktop()
            && self.item.as_ref().is_none_or(|i| {
                i.behind && i.parent.is_none() && i.moving.is_none() && i.growth.is_none()
            })
            && self.still()
    }

    /// Where its tree shows on its output, once it does.
    fn shown(&self) -> Option<desktop::Rect> {
        let (x, y) = self.at?;
        let (w, h) = self.view.as_ref()?.size()?;
        Some(desktop::Rect::new(x, y, w, h))
    }

    /// Whether it takes the pointer: an item does, as does a widget a
    /// node of whose tree does (or hovers), or whose plugin hears clicks
    /// or the wheel.
    fn takes_pointer(&self, widgets: &Widgets) -> bool {
        match &self.item {
            Some(i) => !i.leaving,
            None => {
                self.view.as_ref().is_some_and(|v| v.has_hits())
                    || (widgets.hooks(&self.instance)).is_some_and(|h| h.on_click || h.on_scroll)
            }
        }
    }

    /// Whether it is at rest: not an item in flight (or leaving).
    fn still(&self) -> bool {
        (self.item.as_ref())
            .is_none_or(|i| !i.leaving && i.motion.as_ref().is_none_or(Motion::settled))
    }
}

/// A new desk for placement `name`, laid out at `laid`.
fn new_desk(name: &str, laid: Laid) -> Desk {
    Desk {
        name: name.to_string(),
        instance: widgets::instance(name),
        anchor: Anchor::default(),
        margin: [0; 4],
        dim: 0.0,
        may_hide: false,
        behind: Behind::default(),
        show: Show::default(),
        area: false,
        item: None,
        parent: None,
        laid,
        scheme: None,
        backdrop: None,
        glass: false,
        glass_wait: false,
        view: None,
        view_id: 0,
        dirty: false,
        at: None,
        drawn: None,
        flight: None,
        was_flying: false,
        veil: None,
        layer: None,
        seen: Seen::default(),
        id: next_tag(),
    }
}

/// `d`, an item that went from its list, leaves (or goes on leaving):
/// to where `leaving` says (`rect_of`: where the items are), fading, on
/// its output: off its parent, which shows at `parent_at`. False if it
/// goes at once (without animations, with `leaving = false`, or if it
/// never showed).
fn leave(
    d: &mut Desk,
    leaving: &wl_shell_lua::Leaving,
    animations: bool,
    parent_at: Option<(f64, f64)>,
    rect_of: impl Fn(&str) -> Option<desktop::Rect>,
) -> bool {
    let Desk {
        item: Some(item),
        drawn,
        view: Some(_),
        ..
    } = d
    else {
        return false;
    };
    if !animations {
        return false;
    }
    if item.leaving {
        return true;
    }
    let (Some(m), Some((own, _))) = (&mut item.motion, *drawn) else {
        return false;
    };
    let Some(to) = motion::leave_to(leaving, item.from.as_ref(), own, rect_of) else {
        return false;
    };
    if item.parent.take().is_some() {
        let Some((x, y)) = parent_at else {
            return false;
        };
        m.shift(x, y);
    }
    // A growing item's tree fades out over its box first, which then
    // shrinks.
    let mut delay = item.delay;
    if item.grow && item.growth != Some(Growth::Flying) {
        let now = Instant::now();
        let veil = item.growth.map_or(1.0, |g| g.veil(now));
        item.growth = Some(Growth::fade_out(veil, now));
        delay += veil * GROW_FADE;
    }
    m.retarget(to, 0.0, delay);
    item.leaving = true;
    item.moving = None;
    true
}

/// Bring the motions of output `out`'s items up to `now`: those shown
/// for the first time start (from their `from`), those whose place
/// changed head there (springing if they `animate` or are on their way
/// somewhere, else at once), and all move on by the time since the last
/// step. Each item learns where it shows (`Desk::drawn`, on its
/// parent's place now), and where that isn't where it rests
/// (`Desk::flight`). Leaving items that have faded out go. Whether any
/// still moves, and whether a view went.
fn fly(out: &mut Out, animations: bool, now: Instant) -> (bool, bool) {
    let dt = (out.last_step).map_or(0.0, |t| now.saturating_duration_since(t).as_secs_f64());
    let n = out.desks.len();
    let parents = parent_indices(&out.desks);
    // Parents before their children, so a child coming in starts from
    // where its parent shows at this step.
    let depth = |mut k: usize| {
        let mut depth = 0;
        while let Some(p) = parents[k].filter(|_| depth < n) {
            (k, depth) = (p, depth + 1);
        }
        depth
    };
    let mut order: Vec<usize> = (0..n).collect();
    order.sort_by_key(|&k| depth(k));
    let corner = |r: desktop::Rect| (r.x, r.y);
    let mut shown: Vec<Option<(desktop::Rect, f64)>> = vec![None; n];
    let mut veils: Vec<Option<f64>> = vec![None; n];
    let mut moving = false;
    for k in order {
        // Where it rests (in its space), and where it starts if it
        // comes in now.
        let aim = {
            let desks = &out.desks;
            let d = &desks[k];
            let ready = d.laid.known && d.view.as_ref().is_some_and(|v| v.size().is_some());
            match d.item.as_ref().filter(|i| !i.leaving && ready) {
                None => None,
                Some(i) => {
                    let origin = parents[k].map_or((0.0, 0.0), |p| corner(desks[p].laid.rect));
                    let rest = motion::moved(d.laid.rect, (-origin.0, -origin.1));
                    let start = match (&i.motion, &i.from) {
                        (None, Some(from)) if animations && i.moving.is_none() => {
                            let rect_of = |key: &str| {
                                let j = (desks.iter()).position(|o| {
                                    o.name == d.name
                                        && o.item.as_ref().is_some_and(|i| i.key == key)
                                })?;
                                let o = &desks[j];
                                (shown[j].or(o.drawn).map(|(r, _)| r))
                                    .or(o.laid.known.then_some(o.laid.rect))
                            };
                            let start = motion::enter_from(from, d.laid.rect, rect_of);
                            // From where its parent shows now.
                            let at = parents[k].map_or((0.0, 0.0), |p| {
                                corner(shown[p].map_or(desks[p].laid.rect, |(r, _)| r))
                            });
                            Some(motion::moved(start, (-at.0, -at.1)))
                        }
                        _ => None,
                    };
                    Some((rest, start))
                }
            }
        };
        let Some(i) = &mut out.desks[k].item else {
            continue;
        };
        if let Some((rest, start)) = aim {
            match &mut i.motion {
                None => {
                    i.motion = Some(match start {
                        Some(from) => Motion::enter(from, rest, i.delay),
                        None => Motion::rest(rest),
                    })
                }
                Some(m) => match animations && i.moving.is_none() && (i.animate || !m.settled()) {
                    true => m.retarget(rest, 1.0, i.delay),
                    false => m.jump(rest, 1.0),
                },
            }
        }
        let Some(m) = &mut i.motion else {
            continue;
        };
        if !m.settled() {
            m.advance(dt);
            moving |= !m.settled();
        }
        // A growing item's box moves, its tree over it once it rests.
        i.growth = match i.grow && animations {
            true => Growth::step(i.growth, i.leaving, m.settled(), now),
            false => None,
        };
        veils[k] = i.growth.map(|g| g.veil(now));
        moving |= i.growth.is_some();
        // Where it shows: on its parent, where that shows.
        let (r, alpha) = m.now();
        shown[k] = match parents[k] {
            None => Some((r, alpha)),
            Some(p) => shown[p].map(|(pr, _)| (motion::moved(r, corner(pr)), alpha)),
        };
    }
    for ((d, shown), veil) in out.desks.iter_mut().zip(shown).zip(veils) {
        if d.item.is_some() {
            d.drawn = shown;
            d.flight = shown.filter(|&(r, a)| !(motion::same(r, d.laid.rect) && a >= 1.0));
            d.veil = veil;
        }
    }
    // Faded out: gone.
    let before = out.desks.len();
    out.desks.retain(|d| {
        (d.item.as_ref())
            .is_none_or(|i| !i.leaving || i.motion.as_ref().is_some_and(|m| !m.settled()))
    });
    out.last_step = moving.then_some(now);
    (moving, out.desks.len() != before)
}

/// The index in `desks` of the item each is on, if any.
fn parent_indices(desks: &[Desk]) -> Vec<Option<usize>> {
    (desks.iter())
        .map(|d| {
            let (key, _) = d.item.as_ref()?.parent.as_ref()?;
            (desks.iter())
                .position(|o| o.name == d.name && o.item.as_ref().is_some_and(|i| i.key == *key))
        })
        .collect()
}

/// The items on item `k` of `desks`, and on those, and so on.
fn descendants(desks: &[Desk], k: usize) -> Vec<usize> {
    let parents = parent_indices(desks);
    let mut found = vec![k];
    let mut at = 0;
    while at < found.len() {
        let p = found[at];
        let more: Vec<usize> = (0..desks.len())
            .filter(|&c| parents[c] == Some(p) && !found.contains(&c))
            .collect();
        found.extend(more);
        at += 1;
    }
    found.remove(0);
    found
}

/// The desk `id` is, among `outs`'.
fn find_desk<'a>(outs: &'a mut [Out], (key, name, item): &DeskId) -> Option<&'a mut Desk> {
    (outs.iter_mut())
        .filter(|o| o.key == *key)
        .flat_map(|o| &mut o.desks)
        .find(|d| d.name == *name && d.item.as_ref().map(|i| &i.key) == item.as_ref())
}

/// What the pointer knows `d` on output `key` by.
fn desk_id(key: &str, d: &Desk) -> DeskId {
    let item = d.item.as_ref().map(|i| i.key.clone());
    (key.to_string(), d.name.clone(), item)
}

/// A placement's box on an output (`boxes`).
struct Boxed<'a> {
    name: &'a str,
    /// With what its scheme overrides.
    p: std::borrow::Cow<'a, Placement>,
    laid: Laid,
    area: bool,
}

/// The size of `out`'s wallpaper surface, once it has one.
fn wall_size(out: &Out) -> Option<(u32, u32)> {
    let wall = out.surfaces.iter().find(|s| s.kind == Kind::Wallpaper)?;
    wall.size
}

/// The boxes of the placements on `out` with the wallpaper of `scheme`,
/// those only on the dashboard last.
fn boxes<'a>(
    config: &'a Config,
    widgets: &Widgets,
    sizes: &HashMap<DeskId, (f64, f64)>,
    out: &Out,
    scheme: Scheme,
) -> Vec<Boxed<'a>> {
    let Some((w, h)) = wall_size(out) else {
        return Vec::new();
    };
    let mut placements: Vec<_> = (config.placements_on(&out.ident).into_iter())
        .map(|(_, name, p)| (name, p.with(scheme)))
        .collect();
    placements.sort_by_key(|(_, p)| !p.show.on_desktop());
    let ps: Vec<&Placement> = placements.iter().map(|(_, p)| &**p).collect();
    let areas: Vec<bool> = (placements.iter())
        .map(|(name, _)| widgets.has_items(&widgets::instance(name)))
        .collect();
    let laid = desktop::layout(
        &ps,
        (w as f64, h as f64),
        config.widgets.gap as f64,
        |k| {
            let id = (out.key.clone(), placements[k].0.to_string(), None);
            sizes.get(&id).copied()
        },
        |k| areas[k],
    );
    (placements.into_iter().zip(laid).zip(areas))
        .map(|(((name, p), laid), area)| Boxed {
            name,
            p,
            laid,
            area,
        })
        .collect()
}

/// What a picture of the desktop is drawn from, over the wallpaper.
enum Picture<'a> {
    Shot(wl_shell_ui::tree::Shot<'a>),
    Cutout(&'a DepthMap, Split, depth::Px),
}

/// What `surface` shows (both, while it fades), and what is staged.
fn live_contents(surface: &OutputSurface) -> impl Iterator<Item = &Content> {
    let (shown, incoming) = surface.showing();
    let staged = surface.staged.as_ref().map(|s| &s.shown);
    let all = shown.into_iter().chain(incoming.map(|(s, _)| s));
    all.chain(staged).map(|s| &s.content)
}

/// Bring the cutouts over `out`'s widgets up to date with what its
/// wallpaper (surface `j`) shows from the next commit of its root on, and
/// stack them again if that changes which are behind something; with
/// `settle`, the widgets were presented where they are laid out now.
/// Whether the root is to be committed.
fn cut_out(out: &mut Out, j: usize, maps: &Maps, core: &Core<WlWallpaper>, settle: bool) -> bool {
    if !out.desks.iter().any(|d| d.behind.active()) && out.hidden.is_empty() {
        return false;
    }
    let surface = &mut out.surfaces[j];
    let root = surface.surface().clone();
    let live: Vec<MapKey> = live_contents(surface).filter_map(cutout::map_key).collect();
    let fade = out.wallpaper.transition;
    let (mut changed, mut moving) = (false, false);
    for d in &mut out.desks {
        if settle {
            d.behind.settle((d.anchor, d.margin), d.laid.rect, &live);
        }
        let shows = d.parent.as_ref() == Some(&root)
            && d.at.is_some()
            && d.view.as_ref().is_some_and(|v| v.size().is_some())
            && d.hideable();
        let on = shows.then_some(&root);
        let step = d.behind.cut(&core.g, on, surface, maps, fade, &core.qh);
        changed |= step.changed;
        moving |= step.moving;
    }
    if moving {
        surface.want_frame(&core.qh);
    }
    let hidden: Vec<u64> = (stacked(&out.desks, &root).into_iter())
        .filter(|&k| out.desks[k].behind.depth().is_some())
        .map(|k| out.desks[k].id)
        .collect();
    if hidden != out.hidden {
        out.hidden = hidden;
        restack(&out.desks, &root, surface.top_slot(), out.dash.as_ref());
        changed = true;
    }
    // Its frame callback comes with a commit.
    changed || moving
}

/// What is behind something first, the farthest first; the rest is equal.
fn by_depth(a: Option<f64>, b: Option<f64>) -> std::cmp::Ordering {
    match (a, b) {
        (Some(a), Some(b)) => a.total_cmp(&b),
        (a, b) => b.is_some().cmp(&a.is_some()),
    }
}

/// The desks on `root`, from the bottom up: those behind something, then
/// in the order of `desks` (items below widgets).
fn stacked(desks: &[Desk], root: &WlSurface) -> Vec<usize> {
    let mut on: Vec<usize> = (0..desks.len())
        .filter(|&k| desks[k].parent.as_ref() == Some(root))
        .collect();
    on.sort_by(|&a, &b| by_depth(desks[a].behind.depth(), desks[b].behind.depth()));
    on
}

/// The rects where the widgets shown on `root` take the pointer: its
/// input region.
fn input_rects(desks: &[Desk], widgets: &Widgets, root: &WlSurface) -> Vec<IRect> {
    (desks.iter())
        .filter(|d| d.parent.as_ref() == Some(root) && d.takes_pointer(widgets))
        .filter_map(Desk::shown)
        .map(|r| {
            let (x, y) = (r.x.floor() as i32, r.y.floor() as i32);
            IRect {
                x,
                y,
                w: (r.x + r.w).ceil() as i32 - x,
                h: (r.y + r.h).ceil() as i32 - y,
            }
        })
        .collect()
}

/// The widget or item on `root` at (`x`, `y`) that takes the pointer:
/// widgets over items, the one on top (the last) if they overlap, those
/// behind something last. Items in flight take none.
fn desk_at(desks: &[Desk], widgets: &Widgets, root: &WlSurface, x: f64, y: f64) -> Option<usize> {
    let on: Vec<(usize, (bool, desktop::Rect))> = (stacked(desks, root).into_iter())
        .map(|k| (k, &desks[k]))
        .filter(|(_, d)| d.takes_pointer(widgets) && d.still())
        .filter_map(|(k, d)| {
            let over_items = d.item.is_none() && d.behind.depth().is_none();
            Some((k, (over_items, d.shown()?)))
        })
        .collect();
    let targets: Vec<(bool, desktop::Rect)> = on.iter().map(|(_, t)| *t).collect();
    pointer::pick(&targets, x, y).map(|n| on[n].0)
}

/// Stack the views on the wallpaper's root (`wall`) above `bottom` (its
/// top slot), and those on the dashboard's above its veil: those behind
/// something with their cutouts right above them, then items, then the
/// other widgets (`stacked`).
fn restack(desks: &[Desk], wall: &WlSurface, bottom: &WlSurface, dash: Option<&Dashboard>) {
    let mut roots = vec![(wall.clone(), bottom.clone())];
    if let Some(d) = dash
        && let Some(root) = d.root()
    {
        roots.push((root.clone(), d.veil_surface().clone()));
    }
    for (root, mut below) in roots {
        for d in stacked(desks, &root).into_iter().map(|k| &desks[k]) {
            // A growing item's box under its tree.
            let layer = (d.layer.as_ref()).filter(|l| l.parent == root);
            if let Some(top) = layer.and_then(|l| l.view.stack_above(&below)) {
                below = top;
            }
            if let Some(top) = d.view.as_ref().and_then(|v| v.stack_above(&below)) {
                below = top;
            }
            if let Some(top) = d.behind.stack_above(&root, &below) {
                below = top;
            }
        }
    }
}

/// How the dashboard's widgets show now: on its `root`, at `alpha`,
/// zoomed by `scale`; all presented while it is `moving`.
struct DashShows {
    root: WlSurface,
    alpha: f64,
    scale: f64,
    moving: bool,
}

/// Put the widgets' trees where they go on their root (all of them with
/// `all`, else those painted anew or moved, and those on the dashboard
/// while it moves; only those on `only`, if given); whether any was, on
/// the wallpaper's root and on the dashboard's. Each asks for a frame
/// callback, moving or not, to learn whether it is seen. The owner
/// commits the roots, then flushes. A tree with glass isn't put anywhere
/// before it is painted for it.
fn present_desks(
    desks: &mut [Desk],
    all: bool,
    dash: Option<&DashShows>,
    only: Option<&WlSurface>,
) -> (bool, bool) {
    let (mut on_wall, mut on_dash) = (false, false);
    for d in desks {
        let Some(parent) = &d.parent else { continue };
        if only.is_some_and(|o| o != parent) {
            continue;
        }
        let dashed = dash.filter(|s| s.root == *parent);
        // A growing item's box, where it shows now, under its tree: its
        // last paint scaled there till the next is in.
        if let (Some(layer), Some((r, alpha))) = (&mut d.layer, d.drawn)
            && let Some(size) = layer.view.size()
        {
            let at = (r.x, r.y);
            let (sx, sy) = (r.w / size.0, r.h / size.1);
            let scaled = |q: UiRect| {
                UiRect::new(
                    at.0 + (q.x - at.0) * sx,
                    at.1 + (q.y - at.1) * sy,
                    q.w * sx,
                    q.h * sy,
                )
            };
            match dashed {
                Some(s) => {
                    let center = (at.0 + r.w / 2.0, at.1 + r.h / 2.0);
                    let zoom = |q| dashboard::zoom(scaled(q), center, s.scale);
                    layer.view.present(at, &zoom, s.alpha * alpha.max(1e-3));
                    on_dash = true;
                }
                None => {
                    layer.view.present(at, &scaled, alpha.max(1e-3));
                    on_wall = true;
                }
            }
        }
        let Some(view) = &mut d.view else { continue };
        let Some(size) = view.size() else { continue };
        if d.glass && (d.glass_wait || !view.ready()) {
            continue;
        }
        // An item is where its box is (or where it flies); a widget at
        // its box's anchored side.
        let at = match &d.item {
            Some(_) if !d.laid.known => continue,
            Some(_) => d
                .flight
                .map_or((d.laid.rect.x, d.laid.rect.y), |(r, _)| (r.x, r.y)),
            None => desktop::tree_origin(d.laid.rect, d.anchor, size),
        };
        // A move steps once its last step is on screen.
        let pacing = d.item.as_ref().is_some_and(|i| i.moving.is_some()) && view.frame_pending();
        if pacing && !all {
            continue;
        }
        let moving = dashed.is_some_and(|s| s.moving);
        let flying = d.flight.is_some() || d.veil.is_some();
        if all || moving || d.dirty || d.at != Some(at) || flying || d.was_flying {
            view.want_frame();
            // In flight: its buffer scaled to where it is now, and faded
            // (never quite out, so its frame callbacks still come); over
            // a growing box, as far as it has faded in.
            let (sx, sy, alpha) = match d.flight {
                Some((r, alpha)) => (r.w / size.0, r.h / size.1, alpha),
                None => (1.0, 1.0, 1.0),
            };
            let fade = (alpha * d.veil.unwrap_or(1.0)).max(1e-3);
            let scaled = |r: UiRect| {
                UiRect::new(
                    at.0 + (r.x - at.0) * sx,
                    at.1 + (r.y - at.1) * sy,
                    r.w * sx,
                    r.h * sy,
                )
            };
            match dashed {
                Some(s) => {
                    let center = (at.0 + size.0 * sx / 2.0, at.1 + size.1 * sy / 2.0);
                    let scale = s.scale;
                    view.present(
                        at,
                        &|r| dashboard::zoom(scaled(r), center, scale),
                        s.alpha * fade,
                    );
                    on_dash = true;
                }
                None => {
                    view.present(at, &scaled, fade);
                    on_wall = true;
                }
            }
            d.at = Some(at);
            d.dirty = false;
            d.was_flying = flying;
        }
    }
    (on_wall, on_dash)
}

/// Put `d`'s tree on the root it shows on: the dashboard's while there is
/// one (`dash`, once configured) if it shows there, else the wallpaper's
/// (`wall`) if it shows on the desktop, else none. True if it is off the
/// screen now (or was never on it), and wasn't till now: it isn't seen.
fn route(d: &mut Desk, wall: &WlSurface, dash: Option<&WlSurface>) -> bool {
    let Some(view) = &mut d.view else {
        d.parent = None;
        return false;
    };
    let want = match dash {
        Some(dash) if d.show.on_dashboard() => Some(dash),
        _ if d.show.on_desktop() => Some(wall),
        _ => None,
    };
    if d.parent.as_ref() == want {
        return want.is_none() && d.seen.hide();
    }
    d.parent = want.cloned();
    d.at = None;
    d.dirty = true;
    match want {
        Some(parent) => {
            view.attach(parent);
            false
        }
        None => {
            view.detach();
            d.seen.hide()
        }
    }
}

/// Bring the dashboard (if there is one, configured) up to date after
/// the wallpaper's `surface` changed: its veil, the glass picture of the
/// wallpaper shown (or `color`), and a commit if anything changed or its
/// widgets were presented (`presented`). Whether it was committed.
fn commit_dash(
    dash: &mut Option<Dashboard>,
    surface: &OutputSurface,
    color: u32,
    presented: bool,
    qh: &wayland_client::QueueHandle<Shell<WlWallpaper>>,
) -> bool {
    let Some(d) = dash.as_mut().filter(|d| d.root().is_some()) else {
        return false;
    };
    let veil = match surface.shown() {
        Some(s) => match (&s.buffer.glass, &s.content) {
            (Some(picture), _) => Veil::Picture(picture.clone()),
            (None, Content::Color(c)) => Veil::Color(*c),
            (None, Content::Image(key)) => Veil::Color(key.color),
        },
        None => Veil::Color(color),
    };
    d.set_veil(veil, qh);
    if !presented && !d.dirty {
        return false;
    }
    d.render(qh);
    true
}

/// The root was committed: the widgets' replaced buffers go (and those
/// of growing items' boxes).
fn flush_desks(desks: &mut [Desk]) {
    for d in desks {
        let layer = d.layer.as_mut().map(|l| &mut l.view);
        for view in d.view.as_mut().into_iter().chain(layer) {
            view.flush();
        }
        d.behind.flush();
    }
}

/// Whether `tree` has a glass box.
fn has_glass(tree: &ui::Node) -> bool {
    (tree.walk().into_iter()).any(|n| {
        matches!(
            n.kind,
            NodeKind::Box {
                variant: Some(BoxVariant::Glass)
            }
        )
    })
}

/// Where a tree is on its output, for its glass: the point of its box at
/// its anchor, and how the tree is aligned on it (`ui::Glass::at`,
/// `align`). As `desktop::tree_origin` puts it, whatever size it is: an
/// `"auto"` box grows from that point too.
fn glass_place(rect: desktop::Rect, anchor: Anchor) -> ((f32, f32), (f32, f32)) {
    let f = |a: Align| match a {
        Align::Start => 0.0,
        Align::Middle => 0.5,
        Align::End => 1.0,
    };
    let (ha, va) = anchor.aligns();
    let (fx, fy) = (f(ha), f(va));
    (
        ((rect.x + rect.w * fx) as f32, (rect.y + rect.h * fy) as f32),
        (fx as f32, fy as f32),
    )
}

/// The scheme's name for plugins (`frame.scheme`).
fn scheme_name(scheme: Scheme) -> &'static str {
    match scheme {
        Scheme::Dark => "dark",
        Scheme::Light => "light",
    }
}

/// Buffer pixels per logical pixel of `surface`, once it has a size.
fn factor(surface: &OutputSurface) -> Option<f64> {
    let (lw, _) = surface.size?;
    let (bw, _) = surface.buffer_size()?;
    Some(bw as f64 / lw.max(1) as f64)
}

/// Whether `a` and `b` are the same wallpaper but for the widgets' dims
/// and glass.
fn same_but_dims(a: &Content, b: &Content) -> bool {
    let undimmed = |k: &Key| Key {
        dims: Vec::new(),
        glass: None,
        ..k.clone()
    };
    match (a, b) {
        (Content::Image(a), Content::Image(b)) => undimmed(a) == undimmed(b),
        (Content::Color(c), Content::Image(k)) | (Content::Image(k), Content::Color(c)) => {
            k.path.is_none() && k.backdrop.is_none() && k.color == *c
        }
        _ => false,
    }
}

fn other(scheme: Scheme) -> Scheme {
    match scheme {
        Scheme::Dark => Scheme::Light,
        Scheme::Light => Scheme::Dark,
    }
}

/// The premultiplied 0xRRGGBBAA `tint` over the opaque `color`.
pub fn tint_over(color: u32, tint: u32) -> u32 {
    let [r, g, b, _] = color.to_be_bytes();
    let [tr, tg, tb, ta] = tint.to_be_bytes();
    let a = ta as u32;
    let mix = |c: u8, t: u8| ((t as u32 * a + c as u32 * (255 - a) + 127) / 255) as u8;
    u32::from_be_bytes([mix(r, tr), mix(g, tg), mix(b, tb), 255])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn glass_is_placed_as_the_tree() {
        use Anchor::*;
        let image = Arc::new(Image {
            width: 1,
            height: 1,
            data: vec![0; 4],
        });
        let rect = desktop::Rect::new(100.0, 40.0, 301.0, 120.0);
        for anchor in [
            TopLeft,
            Top,
            TopRight,
            Left,
            Center,
            Right,
            BottomLeft,
            Bottom,
            BottomRight,
        ] {
            let (at, align) = glass_place(rect, anchor);
            let glass = ui::Glass {
                image: image.clone(),
                size: (1920.0, 1080.0),
                at,
                align,
            };
            for size in [(301.0f64, 120.0f64), (200.0, 80.0), (99.4, 33.2)] {
                let (x, y) = desktop::tree_origin(rect, anchor, (size.0.ceil(), size.1.ceil()));
                let want = (x as f32, y as f32);
                let size = (size.0 as f32, size.1 as f32);
                assert_eq!(glass.origin(size), want, "{anchor:?} {size:?}");
            }
        }
    }

    #[test]
    fn glass_and_dims_change_no_wallpaper() {
        let key = Key {
            path: Some("/a.png".into()),
            mtime: None,
            size: (10, 10),
            fit: crate::config::Fit::Cover,
            color: 0x000000ff,
            backdrop: None,
            dims: Vec::new(),
            glass: None,
        };
        let glassy = Key {
            glass: Some(24),
            ..key.clone()
        };
        assert!(same_but_dims(
            &Content::Image(key.clone()),
            &Content::Image(glassy)
        ));
        let other = Key {
            path: Some("/b.png".into()),
            ..key.clone()
        };
        assert!(!same_but_dims(&Content::Image(key), &Content::Image(other)));
    }

    #[test]
    fn what_is_behind_is_lowest_far_to_near() {
        let mut order = [(0, None), (1, Some(0.6)), (2, None), (3, Some(0.1))];
        order.sort_by(|a, b| by_depth(a.1, b.1));
        assert_eq!(order.iter().map(|o| o.0).collect::<Vec<_>>(), [3, 1, 0, 2]);
    }

    #[test]
    fn finds_glass() {
        let glass = ui::Node::new(NodeKind::Box {
            variant: Some(BoxVariant::Glass),
        });
        let card = ui::Node::new(NodeKind::Box {
            variant: Some(BoxVariant::Card),
        });
        assert!(!has_glass(&card));
        assert!(has_glass(
            &ui::Node::new(NodeKind::Col).with_children(vec![card, glass])
        ));
    }

    /// A growing item: its box flies with its tree hidden, then the tree
    /// fades in over it; leaving, it fades out first, then the box
    /// flies; brought back mid-way, it turns around from where it is.
    #[test]
    fn growing() {
        let t0 = Instant::now();
        let at = |ms: u64| t0 + Duration::from_millis(ms);
        let step = Growth::step;
        // At rest without growing: nothing.
        assert_eq!(step(None, false, true, at(0)), None);
        // Coming in: its box flies.
        let g = step(None, false, false, at(0));
        assert_eq!(g, Some(Growth::Flying));
        assert_eq!(g.unwrap().veil(at(0)), 0.0);
        // There: the tree fades in, then it is an item like any other.
        let g = step(g, false, true, at(300));
        assert_eq!(g, Some(Growth::In(at(300))));
        assert!((g.unwrap().veil(at(375)) - 0.5).abs() < 1e-9);
        assert_eq!(step(g, false, true, at(375)), g);
        assert_eq!(step(g, false, true, at(450)), None);
        // Springing somewhere else (a new size): the box again.
        assert_eq!(step(None, false, false, at(500)), Some(Growth::Flying));
        // Leaving half faded in: out from there, then the box flies.
        let out = Growth::fade_out(0.5, at(600));
        assert!((out.veil(at(600)) - 0.5).abs() < 1e-9);
        assert_eq!(step(Some(out), true, false, at(650)), Some(out));
        assert_eq!(step(Some(out), true, false, at(700)), Some(Growth::Flying));
        // Brought back while fading out: in again from where it is.
        let back = step(Some(out), false, true, at(625)).unwrap();
        assert!(matches!(back, Growth::In(_)));
        assert!((back.veil(at(625)) - out.veil(at(625))).abs() < 1e-6);
        // Leaving mid-flight: it flies on.
        assert_eq!(
            step(Some(Growth::Flying), true, false, at(0)),
            Some(Growth::Flying)
        );
    }

    #[test]
    fn tints() {
        assert_eq!(tint_over(0x102030ff, 0x00000000), 0x102030ff);
        assert_eq!(tint_over(0xffffffff, 0x000000ff), 0x000000ff);
        assert_eq!(tint_over(0xffffffff, 0x00000080), 0x7f7f7fff);
    }
}
