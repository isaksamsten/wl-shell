//! Request an activation token for the input that invoked a plugin handler.
//! Only the Lua worker waits, and only if the handler asks for a token.

use wayland_client::protocol::wl_surface::WlSurface;

use wl_shell_core::Core;
use wl_shell_lua::channel::{Activation, PopupEvent};

use crate::app::WlDock;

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
    wl_shell_core::activation::requester(core, surface).map(Activation::new)
}
