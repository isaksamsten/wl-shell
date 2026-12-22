//! Where windows minimize to: tells the compositor the rect of each
//! window's icon (`zwlr_foreign_toplevel_handle_v1.set_rectangle`), which
//! compositors animate minimizing windows toward.
//!
//! This is the wlr toplevel protocol, used for nothing else: the windows
//! themselves come from the ext one (shell.rs), and nothing links a wlr
//! handle to an ext one. A program names targets by app ID and output.

use smithay_client_toolkit::dispatch2::Dispatch2;
use wayland_client::{
    Connection, Proxy, QueueHandle,
    globals::GlobalList,
    protocol::{wl_output::WlOutput, wl_surface::WlSurface},
};
use wayland_protocols_wlr::foreign_toplevel::v1::client::{
    zwlr_foreign_toplevel_handle_v1::{self as handle, ZwlrForeignToplevelHandleV1},
    zwlr_foreign_toplevel_manager_v1::{self as manager, ZwlrForeignToplevelManagerV1},
};

use crate::shell::{Program, Shell};

/// User data of the protocol's objects.
pub struct Wlr;

/// A rect on a surface, in its logical pixels.
#[derive(Clone, Debug, PartialEq)]
pub struct Target {
    pub surface: WlSurface,
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

struct Window {
    handle: ZwlrForeignToplevelHandleV1,
    app_id: String,
    outputs: Vec<WlOutput>,
    /// What the compositor was told last.
    sent: Option<Target>,
}

/// The open windows, as far as setting their targets needs. Empty unless
/// the program asks for them (`Program::MINIMIZE_TARGETS`) and the
/// compositor has the protocol.
#[derive(Default)]
pub struct MinimizeTargets {
    windows: Vec<Window>,
}

impl MinimizeTargets {
    pub(crate) fn bind<P: Program>(globals: &GlobalList, qh: &QueueHandle<Shell<P>>) -> Self {
        if P::MINIMIZE_TARGETS {
            // Optional. The object lives on without its proxy.
            let _ = globals.bind::<ZwlrForeignToplevelManagerV1, _, _>(qh, 1..=3, Wlr);
        }
        Self::default()
    }

    /// Bring the targets up to date: `target` says where a window of an
    /// app on an output goes. Cheap when nothing changed.
    pub fn sync(&mut self, target: impl Fn(&str, &WlOutput) -> Option<Target>) {
        for w in &mut self.windows {
            let new = w.outputs.iter().find_map(|o| target(&w.app_id, o));
            if new == w.sent {
                continue;
            }
            match (&new, &w.sent) {
                (Some(t), _) => w.handle.set_rectangle(&t.surface, t.x, t.y, t.w, t.h),
                // An empty rect takes it back; a surface that is gone took
                // its rect with it.
                (None, Some(old)) if old.surface.is_alive() => {
                    w.handle.set_rectangle(&old.surface, 0, 0, 0, 0)
                }
                _ => {}
            }
            w.sent = new;
        }
    }

    fn window(&mut self, handle: &ZwlrForeignToplevelHandleV1) -> Option<&mut Window> {
        self.windows.iter_mut().find(|w| w.handle == *handle)
    }
}

impl<P: Program> Dispatch2<ZwlrForeignToplevelManagerV1, Shell<P>> for Wlr {
    fn event(
        &self,
        shell: &mut Shell<P>,
        _: &ZwlrForeignToplevelManagerV1,
        event: manager::Event,
        _: &Connection,
        _: &QueueHandle<Shell<P>>,
    ) {
        if let manager::Event::Toplevel { toplevel } = event {
            shell.core.minimize.windows.push(Window {
                handle: toplevel,
                app_id: String::new(),
                outputs: Vec::new(),
                sent: None,
            });
        }
    }

    wayland_client::event_created_child!(Shell<P>, ZwlrForeignToplevelManagerV1, [
        manager::EVT_TOPLEVEL_OPCODE => (ZwlrForeignToplevelHandleV1, Wlr)
    ]);
}

impl<P: Program> Dispatch2<ZwlrForeignToplevelHandleV1, Shell<P>> for Wlr {
    fn event(
        &self,
        shell: &mut Shell<P>,
        proxy: &ZwlrForeignToplevelHandleV1,
        event: handle::Event,
        _: &Connection,
        _: &QueueHandle<Shell<P>>,
    ) {
        let targets = &mut shell.core.minimize;
        if let handle::Event::Closed = event {
            targets.windows.retain(|w| w.handle != *proxy);
            proxy.destroy();
            return;
        }
        let Some(window) = targets.window(proxy) else {
            return;
        };
        match event {
            handle::Event::AppId { app_id } => window.app_id = app_id,
            handle::Event::OutputEnter { output } => {
                if !window.outputs.contains(&output) {
                    window.outputs.push(output);
                }
            }
            handle::Event::OutputLeave { output } => window.outputs.retain(|o| *o != output),
            _ => {}
        }
    }
}
