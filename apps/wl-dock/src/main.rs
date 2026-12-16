//! wl-dock: a macOS-style dock for Wayland. See PLAN.md for the design.

mod actions;
mod activate;
mod activateview;
mod activation_token;
mod anim;
mod app;
mod areas;
mod areaview;
mod attention;
mod autohide;
mod banners;
mod bannerview;
mod config;
mod dock;
mod drag;
mod drum;
mod engines;
mod filesearch;
mod folder;
mod history;
mod ipc;
mod launch;
mod launcher;
mod launcherview;
mod layout;
mod menu;
mod menuview;
mod messages;
mod options;
mod outputs;
mod pins;
mod row;
mod screenshot;
mod search;
mod sources;
mod stack;
mod strip;
mod stripview;
mod trash;
mod view;
mod websuggest;
mod widgets;
mod widgetview;
mod windowsearch;
mod zoom;

use std::process::ExitCode;

use wl_shell_core::{Error, Shell};
use wl_shell_log::warn;

use crate::app::WlDock;
use crate::ipc::DockRequest;
use crate::options::{Cmd, Options};

fn main() -> ExitCode {
    wl_shell_log::set_name("wl-dock");
    let opts = match Options::parse_args() {
        Ok(opts) => opts,
        Err(code) => return code,
    };
    if let Some(cmd) = &opts.command {
        return match cmd {
            Cmd::Emit(message) => messages::client(message, false, messages::EMIT_TIMEOUT),
            Cmd::Ask { message, timeout } => {
                messages::client(message, true, std::time::Duration::from_secs(*timeout))
            }
            Cmd::Area { focus, .. } => {
                let command = match focus {
                    true => ipc::AreaCommand::Focus,
                    false => ipc::AreaCommand::Dismiss,
                };
                let missing = "wl-dock isn't running (start it with the compositor)";
                wl_shell_daemon::client_to(&DockRequest::Area(command), missing)
            }
            cmd => pins_command(cmd),
        };
    }
    let missing = "wl-dock isn't running (start it with the compositor)";
    if opts.launcher {
        return wl_shell_daemon::client_to(&DockRequest::Launcher, missing);
    }
    if let Some(n) = opts.activate() {
        return wl_shell_daemon::client_to(&DockRequest::Activate(n), missing);
    }
    match run(&opts) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            warn!("{e}");
            ExitCode::FAILURE
        }
    }
}

/// `pin`, `unpin` and `pins` only edit the pins file; a running dock
/// notices the change by itself. `outputs` lists the outputs.
fn pins_command(cmd: &Cmd) -> ExitCode {
    let result = match cmd {
        Cmd::Pin { item } => pins::cli::add(item),
        Cmd::Unpin { item } => pins::cli::remove(item),
        Cmd::Pins => pins::cli::list().map(|list| {
            print!("{list}");
            None
        }),
        Cmd::Outputs { config } => outputs::run(config.as_deref()).map(|list| {
            print!("{list}");
            None
        }),
        Cmd::Emit(_) | Cmd::Ask { .. } | Cmd::Area { .. } => Ok(None),
    };
    match result {
        Ok(note) => {
            if let Some(note) = note {
                warn!("{note}");
            }
            ExitCode::SUCCESS
        }
        Err(e) => {
            warn!("{e}");
            ExitCode::FAILURE
        }
    }
}

/// The dock is always shown, so unlike wl-switcher it has no client/show
/// cycle: it runs its own loop until the connection fails, and listens
/// on its socket for `--launcher`, `--activate`, `emit` and `ask`.
fn run(opts: &Options) -> Result<(), Error> {
    let dock = WlDock::new(opts.config.clone())?;
    let (mut shell, mut event_loop) = Shell::connect(dock)?;
    shell.program.started(&mut shell.core)?;
    loop {
        event_loop
            .dispatch(None, &mut shell)
            .map_err(|e| format!("wayland connection error: {e}"))?;
        let Shell { core, program } = &mut shell;
        program.after_dispatch(core);
    }
}
