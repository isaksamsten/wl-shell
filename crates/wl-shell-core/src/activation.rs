//! Activation tokens (xdg-activation) for the input that called a
//! plugin handler, so what it starts or raises may take focus. Only the
//! caller waits, and only if it asks for a token.

use std::sync::mpsc::{SyncSender, sync_channel};
use std::time::Duration;

use smithay_client_toolkit::dispatch2::Dispatch2;
use wayland_client::{Connection, Proxy, QueueHandle, protocol::wl_surface::WlSurface};
use wayland_protocols::xdg::activation::v1::client::xdg_activation_token_v1 as token;

use crate::{Core, Program, Shell};

struct Reply(SyncSender<String>);

impl<P: Program> Dispatch2<token::XdgActivationTokenV1, Shell<P>> for Reply {
    fn event(
        &self,
        _: &mut Shell<P>,
        _: &token::XdgActivationTokenV1,
        event: token::Event,
        _: &Connection,
        _: &QueueHandle<Shell<P>>,
    ) {
        if let token::Event::Done { token } = event {
            let _ = self.0.try_send(token);
        }
    }
}

/// A token request for the last input on `surface` (the last press's
/// serial): called with an app id (or None), from any thread, it asks
/// the compositor and waits for the token, at most 200 ms. None without
/// xdg-activation, a seat or an input.
pub fn requester<P: Program>(
    core: &Core<P>,
    surface: &WlSurface,
) -> Option<impl FnOnce(Option<String>) -> Option<String> + Send + 'static> {
    let global = core.g.activation.clone()?;
    let seat = core.input.seat()?.clone();
    let serial = core.input.serial()?;
    let (conn, qh, surface) = (core.conn.clone(), core.qh.clone(), surface.clone());
    Some(move |app: Option<String>| {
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
    })
}
