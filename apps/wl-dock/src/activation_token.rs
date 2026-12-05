//! Request an activation token for the input that invoked a plugin handler.
//! Only the Lua worker waits, and only if the handler asks for a token.

use std::sync::mpsc::{SyncSender, sync_channel};
use std::time::Duration;

use smithay_client_toolkit::dispatch2::Dispatch2;
use wayland_client::{Connection, Proxy, QueueHandle, protocol::wl_surface::WlSurface};
use wayland_protocols::xdg::activation::v1::client::xdg_activation_token_v1 as token;

use wl_shell_core::{Core, Shell};
use wl_shell_lua::channel::{Activation, PopupEvent};

use crate::app::WlDock;

struct Reply(SyncSender<String>);

impl Dispatch2<token::XdgActivationTokenV1, Shell<WlDock>> for Reply {
    fn event(
        &self,
        _: &mut Shell<WlDock>,
        _: &token::XdgActivationTokenV1,
        event: token::Event,
        _: &Connection,
        _: &QueueHandle<Shell<WlDock>>,
    ) {
        if let token::Event::Done { token } = event {
            let _ = self.0.try_send(token);
        }
    }
}

pub fn for_event(
    core: &Core<WlDock>,
    surface: &WlSurface,
    event: &PopupEvent,
) -> Option<Activation> {
    if !matches!(
        event,
        PopupEvent::Click | PopupEvent::Link(_) | PopupEvent::Toggle(_)
    ) {
        return None;
    }
    let global = core.g.activation.clone()?;
    let seat = core.input.seat()?.clone();
    let serial = core.input.serial()?;
    let (conn, qh, surface) = (core.conn.clone(), core.qh.clone(), surface.clone());
    Some(Activation::new(move |app| {
        if !surface.is_alive() || !seat.is_alive() || !global.is_alive() {
            return None;
        }
        let (send, receive) = sync_channel(1);
        let request = global.get_activation_token(&qh, Reply(send));
        request.set_serial(serial, &seat);
        request.set_surface(&surface);
        if let Some(app) = app {
            request.set_app_id(app);
        }
        request.commit();
        let _ = conn.flush();
        let result = receive.recv_timeout(Duration::from_millis(200)).ok();
        request.destroy();
        let _ = conn.flush();
        result
    }))
}
