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
use wl_shell_ui::cache::{color_buffer, shm_buffer_kept};
use wl_shell_ui::tree::{TreeStyle, TreeView, next_tag};

use crate::config::{self, Config};
use crate::contrast::{self, Backdrop, Dim};
use crate::dashboard::{self, Dashboard, Veil};
use crate::desktop::{self, Align, Anchor, Laid, Show};
use crate::ipc::WallpaperRequest;
use crate::loader::{Blur, Key, Loaded, Loader};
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

/// A desktop widget on an output.
struct Desk {
    /// Its placement's name, and its plugin instance.
    name: String,
    instance: String,
    anchor: Anchor,
    dim: f64,
    /// On the desktop, the dashboard, or both.
    show: Show,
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
    /// Whether it is seen, from its frame callbacks; kept from one view
    /// to the next, as its plugin was told.
    seen: Seen,
    /// Tells its timers from an earlier desk's of the same name.
    id: u64,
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
    /// Before the surfaces, so their subsurfaces go first.
    desks: Vec<Desk>,
    /// The dashboard, while it is there; before the surfaces, after the
    /// widgets that may be on it.
    dash: Option<Dashboard>,
    surfaces: Vec<OutputSurface>,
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
    /// The size each placement's tree was last painted on each output,
    /// by (placement, output key): kept while it is hidden, so its box
    /// (and dim) doesn't move.
    sizes: HashMap<(String, String), (f64, f64)>,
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
            .insert_source(results, |event, _, shell: &mut Shell<Self>| {
                if let channel::Event::Msg(loaded) = event {
                    shell.program.loaded(&shell.core, loaded);
                }
            })
            .map_err(|e| format!("failed to watch the loader: {e}"))?;
        self.loader = Some(loader);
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
            loader.flush(pending);
        }
        self.buffers.retain(|_, b| b.strong_count() > 0);
        self.watch_images(core);
        self.sync_desks(core);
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
        self.content(surface, &self.outs[i].wallpaper, self.desks_on(i, surface))
    }

    /// What the widgets on output `i` ask of `surface`'s wallpaper: their
    /// dims, and glass (its blur radius, buffer pixels), which the
    /// dashboard's veil is too.
    fn desks_on(&self, i: usize, surface: &OutputSurface) -> (Vec<Dim>, Option<u32>) {
        let wanted =
            self.outs[i].desks.iter().any(|d| d.glass) || self.config.dashboard().is_some();
        let glass = wanted
            .then(|| factor(surface))
            .flatten()
            .map(|f| ((self.config.widgets.glass_blur as f64 * f).round() as u32).max(1));
        (self.dims(i, surface), glass)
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

    /// The dims of the widgets on output `i`'s desktop, in `surface`'s
    /// buffer pixels: their boxes (once they are known), rounded out to
    /// `DIM_GRID`.
    fn dims(&self, i: usize, surface: &OutputSurface) -> Vec<Dim> {
        let Some(f) = factor(surface) else {
            return Vec::new();
        };
        (self.outs[i].desks.iter())
            .filter(|d| d.dim > 0.0 && d.laid.known && d.show.on_desktop())
            .map(|d| {
                let r = d.laid.rect;
                let out = |v: f64| (v / DIM_GRID).ceil() * DIM_GRID;
                let x0 = (r.x / DIM_GRID).floor() * DIM_GRID;
                let y0 = (r.y / DIM_GRID).floor() * DIM_GRID;
                let (x1, y1) = (out(r.x + r.w), out(r.y + r.h));
                Dim {
                    x: (x0 * f).round() as i32,
                    y: (y0 * f).round() as i32,
                    w: ((x1 - x0) * f).round() as i32,
                    h: ((y1 - y0) * f).round() as i32,
                    amount: (d.dim * 1000.0).round() as u16,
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
        let want =
            (out.other.as_ref()).and_then(|w| self.content(surface, w, self.desks_on(i, surface)));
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
        let buffer = match buffer {
            Ok((buffer, pixels)) => Rc::new(Buffer {
                wl: buffer,
                serial: next_tag(),
                thumb: loaded.thumb,
                glass: loaded.glass,
                pixels: Some(pixels),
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
                    let Some(view) = &mut d.view else { continue };
                    let Some(whole) = view.ui_ready(tag, &request, &rendered) else {
                        continue;
                    };
                    d.dirty = true;
                    match whole {
                        true => {
                            if let Some(size) = view.size() {
                                self.sizes.insert((d.name.clone(), key), size);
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
    /// them, and a widget on both is in the same place on both.
    fn lay_out_desks(&mut self) {
        let gap = self.config.widgets.gap as f64;
        let running = self.widgets.running();
        for out in &mut self.outs {
            let size = (out.surfaces.iter())
                .find(|s| s.kind == Kind::Wallpaper)
                .and_then(|s| s.size);
            let (Some((w, h)), true) = (size, running) else {
                out.desks.clear();
                continue;
            };
            let mut placements = self.config.placements_on(&out.ident);
            placements.sort_by_key(|(_, _, p)| !p.show.on_desktop());
            let ps: Vec<_> = placements.iter().map(|(_, _, p)| *p).collect();
            let sizes = &self.sizes;
            let key = &out.key;
            let laid = desktop::layout(&ps, (w as f64, h as f64), gap, |k| {
                sizes
                    .get(&(placements[k].1.to_string(), key.clone()))
                    .copied()
            });
            let mut old = std::mem::take(&mut out.desks);
            for ((_, name, p), laid) in placements.iter().zip(laid) {
                let desk = match old.iter().position(|d| d.name == *name) {
                    Some(k) => {
                        let mut d = old.remove(k);
                        d.anchor = p.anchor;
                        d.dim = p.dim;
                        d.show = p.show;
                        d.laid = laid;
                        d
                    }
                    None => Desk {
                        name: name.to_string(),
                        instance: widgets::instance(name),
                        anchor: p.anchor,
                        dim: p.dim,
                        show: p.show,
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
                        seen: Seen::default(),
                        id: next_tag(),
                    },
                };
                out.desks.push(desk);
            }
            // Whether they have glass: as their trees say, or said last
            // (a widget that hides keeps its wallpaper's glass).
            for d in &mut out.desks {
                if let Some(tree) = self.widgets.tree(&d.instance, &out.key) {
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
    }

    /// The wallpaper under `rect` (logical pixels) on output `i`: the one
    /// staged there, else the one shown (or fading in), else its color.
    fn backdrop_under(&self, i: usize, rect: desktop::Rect) -> Backdrop {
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
                (shown.buffer.thumb.as_ref())
                    .and_then(|t| t.measure(r))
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
        // The contrast, and the frames to draw for.
        let mut frames: HashMap<String, Vec<(String, Frame)>> = HashMap::new();
        for i in 0..self.outs.len() {
            for k in 0..self.outs[i].desks.len() {
                let b = self.backdrop_under(i, self.outs[i].desks[k].laid.rect);
                let out = &mut self.outs[i];
                let d = &mut out.desks[k];
                let scheme = contrast::scheme(b.luminance, d.scheme);
                d.scheme = Some(scheme);
                d.backdrop = Some(b);
                frames.entry(d.instance.clone()).or_default().push((
                    out.key.clone(),
                    Frame {
                        w: d.laid.bound.0,
                        h: d.laid.bound.1,
                        scale: out.scale,
                        output: None,
                        anchor: d.anchor.name().into(),
                        scheme: scheme_name(scheme).into(),
                        // Rounded, so a box that moves a little isn't
                        // drawn again.
                        backdrop: Some(wl_shell_lua::Backdrop {
                            luminance: (b.luminance * 100.0).round() / 100.0,
                            color: b.color,
                        }),
                    },
                ));
            }
        }
        for (name, _) in &self.config.desktop.0 {
            let instance = widgets::instance(name);
            let f = frames.remove(&instance).unwrap_or_default();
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
                let glass = match (d.glass, &picture, size) {
                    (true, Some(image), Some(size)) => {
                        let (at, align) = glass_place(d.laid.rect, d.anchor);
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
                match (self.widgets.tree(&d.instance, &out.key), &mut d.view) {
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
                if route(d, &root, dash_root.as_ref()) {
                    hidden.push((d.instance.clone(), out.key.clone()));
                }
            }
            for (instance, key) in hidden.drain(..) {
                self.widgets.set_seen(&instance, &key, false);
            }
            self.present_out(core, i, gone);
        }
    }

    /// Show output `i`'s widgets as painted (and `gone`: one went), in
    /// one commit of its root with where they take the pointer; with
    /// the wallpaper staged for them once they are drawn for it (until
    /// then, they wait too, but those on the dashboard). The dashboard
    /// with its widgets, as far as it has come in, and its veil from the
    /// wallpaper shown. Then watch whether they are seen.
    fn present_out(&mut self, core: &Core<Self>, i: usize, gone: bool) {
        let out = &mut self.outs[i];
        let Some(j) = out.surfaces.iter().position(|s| s.kind == Kind::Wallpaper) else {
            return;
        };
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
        let staged_ready = surface.staged.as_ref().map(|staged| {
            let widgets = &self.widgets;
            let key = &out.key;
            Instant::now() >= staged.until
                || (out.desks.iter()).all(|d| {
                    !widgets.waiting(&d.instance, key) && d.view.as_ref().is_none_or(|v| v.ready())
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
                surface.set_input(input_rects(&out.desks, &self.widgets, &root));
                surface.present(staged.shown, staged.transition, &core.qh);
                commit_dash(&mut out.dash, surface, color, true, &core.qh);
                flush_desks(&mut out.desks);
            }
            None => {
                let (on_wall, on_dash) = present_desks(&mut out.desks, false, dash.as_ref(), None);
                let presented = on_wall || gone;
                // Where they take the pointer, with where they are.
                let input = surface.set_input(input_rects(&out.desks, &self.widgets, &root));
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
        for instance in hidden {
            self.widgets.set_seen(&instance, &key, false);
        }
        // It had the pointer, if anything did: no Leave comes now.
        if let Some((desk, grabbed)) = self.pointer.left() {
            self.leave_desk(&desk, grabbed);
        }
        self.dirty = true;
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
                let id = (out.key.clone(), d.name.clone(), d.id);
                let _ = core.timer(after, move |s: &mut Self, core| s.check_seen(core, id));
            }
        }
    }

    /// The check of whether widget `id` is seen (`watch_seen`).
    fn check_seen(&mut self, core: &mut Core<Self>, id: (String, String, u64)) {
        let (key, name, desk) = &id;
        let Some(d) = (self.outs.iter_mut())
            .filter(|o| o.key == *key)
            .flat_map(|o| &mut o.desks)
            .find(|d| d.name == *name && d.id == *desk)
        else {
            return;
        };
        let (hidden, again) = d.seen.check(Instant::now());
        if hidden {
            let instance = d.instance.clone();
            self.widgets.set_seen(&instance, key, false);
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
                let id = (out.key.clone(), d.name.clone(), d.view_id);
                let _ = core.timer(due, move |s: &mut Self, _| s.desk_tick(id));
            }
        }
    }

    /// Widget `id`'s timer: its moving layers are painted for now, its
    /// canvases show their frames of now; what its inputs tell the
    /// plugin goes.
    fn desk_tick(&mut self, (key, name, view): (String, String, u64)) {
        let Some(d) = (self.outs.iter_mut())
            .filter(|o| o.key == key)
            .flat_map(|o| &mut o.desks)
            .find(|d| d.name == name && d.view_id == view)
        else {
            return;
        };
        let Some(v) = &mut d.view else { return };
        v.tick();
        let events = v.take_events();
        d.dirty = true;
        let instance = d.instance.clone();
        for (node, ev) in events {
            (self.widgets).interact(&instance, &key, node, ev, None);
        }
        self.redraw = true;
    }

    // -- the pointer -------------------------------------------------------

    /// A pointer event on a wallpaper's root or a dashboard's: to the
    /// widget it is for (see `pointer.rs`), in its tree's coordinates. A
    /// press on a dashboard beside its widgets sends the dashboards away.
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
            if let Some((desk, grabbed)) = self.pointer.left() {
                self.leave_desk(&desk, grabbed);
            }
            return;
        }
        let (x, y) = event.position;
        let out = &self.outs[i];
        let under: Option<DeskId> = (desk_at(&out.desks, &self.widgets, &event.surface, x, y))
            .map(|k| (out.key.clone(), out.desks[k].name.clone()));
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

    /// `event` on output `i`, for the widget `target` (with `under` the
    /// one under the pointer): to its tree, and what that makes of it to
    /// its plugin.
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
        let Some(d) = (self.outs[i].desks.iter_mut()).find(|d| d.name == target.1) else {
            return;
        };
        let instance = d.instance.clone();
        let hooks = self.widgets.hooks(&instance).unwrap_or_default();
        let (Some(view), Some((ax, ay))) = (d.view.as_mut(), d.at) else {
            return;
        };
        let (x, y) = event.position;
        let (lx, ly) = ((x - ax) as f32, (y - ay) as f32);
        let mut told = None;
        let mut click = None;
        let mut steps = Vec::new();
        match &event.kind {
            PointerEventKind::Press { button, .. } => {
                let node = *button == pointer::BTN_LEFT && view.takes_press(lx, ly);
                self.pointer.press(target.clone(), *button, !node);
                told = view.pointer(&event.kind, lx, ly);
            }
            PointerEventKind::Release { button, .. } => {
                told = view.pointer(&event.kind, lx, ly);
                click = (self.pointer.release(*button, under)).filter(|_| hooks.on_click);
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
            _ => told = view.pointer(&event.kind, lx, ly),
        }
        if let Some((key, ev)) = told {
            let activation = match ev {
                PopupEvent::Click | PopupEvent::Link(_) | PopupEvent::Toggle(_) => {
                    activation(core, &event.surface)
                }
                _ => None,
            };
            (self.widgets).interact(&instance, &output, key, ev, activation);
        }
        if let Some(button) = click {
            let activation = activation(core, &event.surface);
            self.widgets.click(&instance, &output, button, activation);
        }
        for dir in steps {
            self.widgets.scroll(&instance, &output, dir);
        }
    }

    /// The pointer left widget `desk`: its hover ends, and with
    /// `grabbed`, the press on it.
    fn leave_desk(&mut self, (key, name): &DeskId, grabbed: bool) {
        let view = (self.outs.iter_mut())
            .filter(|o| o.key == *key)
            .flat_map(|o| &mut o.desks)
            .find(|d| d.name == *name)
            .and_then(|d| d.view.as_mut());
        let Some(view) = view else { return };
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
        // Those on the desktop, also while they are on the dashboard.
        let shots: Vec<_> = (out.desks.iter())
            .filter(|d| d.show.on_desktop())
            .filter_map(|d| Some((d.view.as_ref()?, d.at?)))
            .flat_map(|(view, (x, y))| {
                view.shots().into_iter().map(move |s| {
                    let r = s.rect;
                    let rect = ((x + r.x) * f, (y + r.y) * f, r.w * f, r.h * f);
                    (s, rect)
                })
            })
            .collect();
        let made_of: Vec<_> = shots.iter().map(|(s, r)| (s.serial, *r)).collect();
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
        for (s, rect) in &shots {
            s.pixels.with_data(|pixels| {
                let layer = Layer {
                    pixels,
                    width: s.pixels.width,
                    height: s.pixels.height,
                    rect: *rect,
                };
                snapshot::draw(&mut img, &layer);
            });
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
        for out in &mut self.outs {
            if let Some(surface) = out.surfaces.iter_mut().find(|s| s.surface() == wl) {
                surface.frame(time, &qh);
                return;
            }
            for d in &mut out.desks {
                let Some(view) = (d.view.as_mut()).filter(|v| v.frame_surface() == Some(wl)) else {
                    continue;
                };
                view.frame_done();
                if d.seen.shown() {
                    self.widgets.set_seen(&d.instance, &out.key, true);
                }
                return;
            }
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
    /// Where its tree shows on its output, once it does.
    fn shown(&self) -> Option<desktop::Rect> {
        let (x, y) = self.at?;
        let (w, h) = self.view.as_ref()?.size()?;
        Some(desktop::Rect::new(x, y, w, h))
    }

    /// Whether it takes the pointer: a node of its tree does (or
    /// hovers), or its plugin hears clicks or the wheel.
    fn takes_pointer(&self, widgets: &Widgets) -> bool {
        self.view.as_ref().is_some_and(|v| v.has_hits())
            || (widgets.hooks(&self.instance)).is_some_and(|h| h.on_click || h.on_scroll)
    }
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

/// The widget on `root` at (`x`, `y`) that takes the pointer: the one on
/// top (the last), if they overlap.
fn desk_at(desks: &[Desk], widgets: &Widgets, root: &WlSurface, x: f64, y: f64) -> Option<usize> {
    (0..desks.len()).rev().find(|&k| {
        let d = &desks[k];
        d.parent.as_ref() == Some(root)
            && d.takes_pointer(widgets)
            && d.shown()
                .is_some_and(|r| x >= r.x && x < r.x + r.w && y >= r.y && y < r.y + r.h)
    })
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
        let Some(view) = &mut d.view else { continue };
        let Some(size) = view.size() else { continue };
        if d.glass && (d.glass_wait || !view.ready()) {
            continue;
        }
        let dashed = dash.filter(|s| s.root == *parent);
        let at = desktop::tree_origin(d.laid.rect, d.anchor, size);
        let moving = dashed.is_some_and(|s| s.moving);
        if all || moving || d.dirty || d.at != Some(at) {
            view.want_frame();
            match dashed {
                Some(s) => {
                    let center = (at.0 + size.0 / 2.0, at.1 + size.1 / 2.0);
                    let scale = s.scale;
                    view.present(at, &|r| dashboard::zoom(r, center, scale), s.alpha);
                    on_dash = true;
                }
                None => {
                    view.present(at, &|r| r, 1.0);
                    on_wall = true;
                }
            }
            d.at = Some(at);
            d.dirty = false;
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

/// The root was committed: the widgets' replaced buffers go.
fn flush_desks(desks: &mut [Desk]) {
    for view in desks.iter_mut().filter_map(|d| d.view.as_mut()) {
        view.flush();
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

    #[test]
    fn tints() {
        assert_eq!(tint_over(0x102030ff, 0x00000000), 0x102030ff);
        assert_eq!(tint_over(0xffffffff, 0x000000ff), 0x000000ff);
        assert_eq!(tint_over(0xffffffff, 0x00000080), 0x7f7f7fff);
    }
}
