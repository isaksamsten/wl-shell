//! Watching files and directories with inotify, for programs that are
//! always running and pick up changes to their config (or state) files
//! without being asked.
//!
//! For a file, its directory is watched rather than the file, so editors
//! that save by writing a new file and renaming it over the old one, files
//! that don't exist yet, and files that are removed all work. Every watch
//! shares the process's one inotify instance (`hub`).

use std::ffi::OsString;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

use calloop::channel::Event;
use calloop::{LoopHandle, RegistrationToken};
use rustix::fs::inotify::{ReadFlags, WatchFlags};

use crate::hub;

/// Call `f` whenever the file at `path` may have changed: written,
/// created, renamed over or removed. Its directory must exist. Remove the
/// returned token from the loop to stop watching.
pub fn watch_file<D: 'static>(
    handle: &LoopHandle<'static, D>,
    path: &Path,
    f: impl FnMut(&mut D) + 'static,
) -> io::Result<RegistrationToken> {
    let dir = (path.parent())
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let name: OsString = (path.file_name())
        .ok_or_else(|| io::Error::other(format!("{}: not a file", path.display())))?
        .to_owned();
    watch(handle, dir, Some(name), f)
}

/// Call `f` whenever anything in the directory `dir` may have changed: a
/// file in it written, created, renamed or removed. `dir` must exist.
/// Remove the returned token from the loop to stop watching.
pub fn watch_dir<D: 'static>(
    handle: &LoopHandle<'static, D>,
    dir: &Path,
    f: impl FnMut(&mut D) + 'static,
) -> io::Result<RegistrationToken> {
    watch(handle, dir, None, f)
}

/// Watch `dir`, for the file `name` only or for anything.
fn watch<D: 'static>(
    handle: &LoopHandle<'static, D>,
    dir: &Path,
    name: Option<OsString>,
    mut f: impl FnMut(&mut D) + 'static,
) -> io::Result<RegistrationToken> {
    let (sub, events) = hub::subscribe()?;
    sub.add(dir, WatchFlags::empty())?;
    handle
        .insert_source(events, move |event, _, data| {
            // Owned here: removing the source releases the folder.
            let _ = &sub;
            let Event::Msg(batch) = event else {
                return;
            };
            let hit = batch.iter().any(|e| {
                // Events were lost: any of them may have been ours.
                e.mask.contains(ReadFlags::QUEUE_OVERFLOW)
                    || name.as_ref().is_none_or(|name| e.name.as_deref() == Some(name.as_bytes()))
            });
            if hit {
                f(data);
            }
        })
        .map_err(|e| io::Error::other(e.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use std::rc::Rc;
    use std::time::Duration;

    #[test]
    fn sees_writes_and_renames_of_its_file_only() {
        let dir = std::env::temp_dir().join(format!("wl-shell-watch-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("config.toml");
        let mut event_loop: calloop::EventLoop<()> = calloop::EventLoop::try_new().unwrap();
        let hits = Rc::new(Cell::new(0));
        let h = hits.clone();
        watch_file(&event_loop.handle(), &file, move |_| h.set(h.get() + 1)).unwrap();
        let mut dispatch = || {
            event_loop
                .dispatch(Some(Duration::from_millis(50)), &mut ())
                .unwrap()
        };

        std::fs::write(dir.join("other"), "x").unwrap();
        dispatch();
        assert_eq!(hits.get(), 0);

        std::fs::write(&file, "a = 1").unwrap();
        dispatch();
        assert!(hits.get() > 0);

        let before = hits.get();
        std::fs::write(dir.join("tmp"), "a = 2").unwrap();
        std::fs::rename(dir.join("tmp"), &file).unwrap();
        dispatch();
        assert!(hits.get() > before);

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn sees_anything_in_a_directory() {
        let dir = std::env::temp_dir().join(format!("wl-shell-watch-dir-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut event_loop: calloop::EventLoop<()> = calloop::EventLoop::try_new().unwrap();
        let hits = Rc::new(Cell::new(0));
        let h = hits.clone();
        watch_dir(&event_loop.handle(), &dir, move |_| h.set(h.get() + 1)).unwrap();
        let mut dispatch = || {
            event_loop
                .dispatch(Some(Duration::from_millis(50)), &mut ())
                .unwrap()
        };

        std::fs::write(dir.join("a"), "x").unwrap();
        dispatch();
        assert!(hits.get() > 0);
        let before = hits.get();
        std::fs::remove_file(dir.join("a")).unwrap();
        dispatch();
        assert!(hits.get() > before);

        std::fs::remove_dir_all(&dir).unwrap();
    }
}
