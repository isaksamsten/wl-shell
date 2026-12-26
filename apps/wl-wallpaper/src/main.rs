//! wl-wallpaper: a wallpaper daemon that follows the desktop's dark and
//! light scheme with a crossfade. See PLAN.md for the design.

mod app;
mod config;
mod contrast;
mod cutout;
mod dashboard;
mod depth;
mod desktop;
mod fit;
mod ipc;
mod items;
mod loader;
mod mapper;
mod motion;
mod options;
mod outputs;
mod pointer;
mod resolve;
mod seen;
mod snapshot;
mod state;
mod surface;
mod widgets;

use std::process::ExitCode;

use wl_shell_core::{Error, Shell};
use wl_shell_log::warn;

use crate::app::WlWallpaper;
use crate::options::{Cmd, Options};

// Exit codes: 0 done, 1 no daemon or an error.

fn main() -> ExitCode {
    wl_shell_log::set_name("wl-wallpaper");
    let opts = match Options::parse_args() {
        Ok(opts) => opts,
        Err(code) => return code,
    };
    if let Some(cmd) = &opts.command {
        return command(&opts, cmd);
    }
    if !opts.daemon {
        warn!("nothing to do: start the daemon with --daemon, or see --help");
        return ExitCode::FAILURE;
    }
    match daemon(&opts) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            warn!("{e}");
            ExitCode::FAILURE
        }
    }
}

fn command(opts: &Options, cmd: &Cmd) -> ExitCode {
    if let Cmd::Outputs = cmd {
        return match outputs::run(opts.config.as_deref()) {
            Ok(list) => {
                print!("{list}");
                ExitCode::SUCCESS
            }
            Err(e) => {
                warn!("{e}");
                ExitCode::FAILURE
            }
        };
    }
    let cwd = match std::env::current_dir() {
        Ok(cwd) => cwd,
        Err(e) => {
            warn!("current directory: {e}");
            return ExitCode::FAILURE;
        }
    };
    match options::request(cmd, &cwd, |p| p.is_file()) {
        Some(Ok(req)) => wl_shell_daemon::client(&req),
        Some(Err(e)) => {
            warn!("{e}");
            ExitCode::FAILURE
        }
        None => ExitCode::SUCCESS,
    }
}

/// Run until the compositor disconnects or the session asks us to quit.
fn daemon(opts: &Options) -> Result<(), Error> {
    use calloop::signals::{Signal, Signals};

    // Block these signals before starting the loader thread.
    let signals = Signals::new(&[Signal::SIGINT, Signal::SIGTERM, Signal::SIGHUP])?;
    let (mut shell, mut event_loop) = Shell::connect(WlWallpaper::new(opts.config.clone()))?;
    let signal = event_loop.get_signal();
    event_loop
        .handle()
        .insert_source(signals, move |_, _, _| signal.stop())?;
    shell.program.started(&mut shell.core)?;
    event_loop
        .run(None, &mut shell, |shell| {
            shell.program.after_dispatch(&mut shell.core);
        })
        .map_err(|e| format!("wayland connection error: {e}").into())
}
