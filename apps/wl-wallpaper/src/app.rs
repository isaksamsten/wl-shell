//! The daemon: a surface per output, kept showing what `resolve` says, and
//! everything that changes that: outputs, the desktop's scheme, the
//! config and state files, the image files, and requests on the socket.
//!
//! Every change only marks the app dirty; after each dispatch, a dirty app
//! resolves every output again and loads what changed (`sync`).

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::rc::{Rc, Weak};

use calloop::{RegistrationToken, channel};
use smithay_client_toolkit::shell::wlr_layer::{LayerSurface, LayerSurfaceConfigure};
use wayland_client::protocol::{wl_output::WlOutput, wl_surface::WlSurface};
use wl_shell_config::desktop::DesktopScheme;
use wl_shell_config::output::Pattern;
use wl_shell_config::{ConfigFile, Scheme, reload::mtime};
use wl_shell_core::{Core, Program, Shell};
use wl_shell_daemon::{Incoming, Listener, Reply};
use wl_shell_log::{info, warn};
use wl_shell_ui::cache::{color_buffer, shm_buffer};

use crate::config::{self, Config};
use crate::ipc::WallpaperRequest;
use crate::loader::{Blur, Key, Loaded, Loader};
use crate::resolve::{Source, Wallpaper, resolve};
use crate::state::{self, State, Value};
use crate::surface::{Buffer, Content, Kind, OutputSurface, Shown};

/// An output with a wallpaper: its surface, and its backdrop's.
struct Out {
    output: WlOutput,
    wallpaper: Wallpaper,
    /// With `preload`, what the other scheme shows.
    other: Option<Wallpaper>,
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
        self.serve(core);
        if std::mem::take(&mut self.dirty) {
            self.sync(core);
        }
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
                        wallpaper: wallpaper.clone(),
                        other: None,
                        surfaces: Vec::new(),
                    });
                    self.outs.len() - 1
                }
            };
            let closed = &self.closed;
            let out = &mut self.outs[i];
            out.wallpaper = wallpaper;
            out.other = other;
            let wants =
                |kind: Kind| kinds.contains(&kind) && !closed.contains(&(output.wl.clone(), kind));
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
        self.content(&self.outs[i].surfaces[j], &self.outs[i].wallpaper)
    }

    /// What `surface` shows for `w`; None until it has a size.
    fn content(&self, surface: &OutputSurface, w: &Wallpaper) -> Option<Content> {
        let size = surface.buffer_size()?;
        let backdrop = match surface.kind {
            Kind::Wallpaper => None,
            Kind::Backdrop => {
                let b = self.config.backdrop.as_ref()?;
                // In buffer pixels.
                let (lw, _) = surface.size?;
                let radius = (b.blur as f64 * size.0 as f64 / lw.max(1) as f64).round() as u32;
                Some(Blur {
                    radius,
                    tint: b.tint,
                })
            }
        };
        Some(match &w.source {
            Source::Color(c) => Content::Color(match backdrop {
                Some(b) => tint_over(*c, b.tint),
                None => *c,
            }),
            Source::Image(path) => Content::Image(Key {
                path: path.clone(),
                mtime: mtime(path),
                size,
                fit: w.fit,
                color: w.color,
                backdrop,
            }),
        })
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
        let want = (out.other.as_ref()).and_then(|w| self.content(&out.surfaces[j], w));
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
                let buffer = Rc::new(Buffer(buffer));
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
        let out = &mut self.outs[i];
        let surface = &mut out.surfaces[j];
        let Some(size) = surface.buffer_size() else {
            return;
        };
        let shown = Shown {
            content,
            buffer,
            made_for: size,
        };
        surface.present(shown, out.wallpaper.transition, &core.qh);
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
            Ok(img) => shm_buffer(&core.g, &img, &core.qh).map_err(|e| e.to_string()),
            Err(e) => Err(e),
        };
        let buffer = match buffer {
            Ok(buffer) => Rc::new(Buffer(buffer)),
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
    }

    fn find(&mut self, f: impl Fn(&OutputSurface) -> bool) -> Option<&mut OutputSurface> {
        (self.outs.iter_mut())
            .flat_map(|o| &mut o.surfaces)
            .find(|s| f(s))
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
            let reply = {
                let mut warn = |m: String| client.send(&Reply::Warn(m));
                self.handle(core, req, &mut warn)
            };
            client.answer(reply.unwrap_or_else(Reply::Error));
        }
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
            WallpaperRequest::Reload => {
                self.reload_config(warn);
                self.reload_state(warn);
                self.failed.clear();
                self.dirty = true;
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
        for out in &mut self.outs {
            if let Some(j) = out.surfaces.iter().position(|s| s.is(layer)) {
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

    fn frame(&mut self, core: &mut Core<Self>, wl: &WlSurface, time: u32) {
        let qh = core.qh.clone();
        if let Some(surface) = self.find(|s| s.surface() == wl) {
            surface.frame(time, &qh);
        }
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
    fn tints() {
        assert_eq!(tint_over(0x102030ff, 0x00000000), 0x102030ff);
        assert_eq!(tint_over(0xffffffff, 0x000000ff), 0x000000ff);
        assert_eq!(tint_over(0xffffffff, 0x00000080), 0x7f7f7fff);
    }
}
