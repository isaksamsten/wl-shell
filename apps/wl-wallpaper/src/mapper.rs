//! Making the wallpapers' depth maps: runs `wl-depth`, which has the
//! model, for one image at a time and at the lowest priority. The maps
//! end up in its cache, where the loader finds them.
//!
//! An image that failed isn't tried again until it changes. Without the
//! program or its model, nothing is, until the config is read again
//! (`Mapper::retry`). Each is said once.

use std::collections::HashSet;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::SystemTime;

use calloop::channel;
use wl_shell_log::{info, warn};

const PROGRAM: &str = "wl-depth";
/// Its exit code without a model.
const NO_MODEL: i32 = 2;

/// An image file as it is now.
pub type File = (PathBuf, SystemTime);

/// How a run ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    Made,
    Failed,
    /// No program, or no model: none can be made.
    Unavailable(String),
}

pub struct Mapper {
    results: channel::Sender<(File, Outcome)>,
    running: Option<File>,
    /// Ran for, made or not: not again.
    tried: HashSet<File>,
    unavailable: bool,
}

impl Mapper {
    /// With what its runs send when they end.
    pub fn new() -> (Self, channel::Channel<(File, Outcome)>) {
        let (results, channel) = channel::channel();
        let mapper = Self {
            results,
            running: None,
            tried: HashSet::new(),
            unavailable: false,
        };
        (mapper, channel)
    }

    /// Try again what failed.
    pub fn retry(&mut self) {
        self.unavailable = false;
        self.tried.clear();
    }

    /// Make the map of the first of `images` (each with whether its map
    /// is missing for sure) that has none, if nothing runs.
    pub fn make(&mut self, images: impl IntoIterator<Item = (File, bool)>) {
        let Some(file) = self.next(images, has_map) else {
            return;
        };
        self.running = Some(file.clone());
        info!("{}: making its depth map", file.0.display());
        let results = self.results.clone();
        let started = std::thread::Builder::new()
            .name("wl-wallpaper-depth".into())
            .spawn(move || {
                let outcome = run(&program(), &file.0);
                let _ = results.send((file, outcome));
            });
        if let Err(e) = started {
            warn!("no thread to run {PROGRAM}: {e}");
            self.running = None;
            self.unavailable = true;
        }
    }

    fn next(
        &mut self,
        images: impl IntoIterator<Item = (File, bool)>,
        has_map: impl Fn(&Path) -> bool,
    ) -> Option<File> {
        if self.running.is_some() || self.unavailable {
            return None;
        }
        for (file, missing) in images {
            if self.tried.contains(&file) {
                continue;
            }
            if missing || !has_map(&file.0) {
                return Some(file);
            }
            self.tried.insert(file);
        }
        None
    }

    /// The run for `file` ended.
    pub fn ended(&mut self, file: File, outcome: &Outcome) {
        self.running = None;
        match outcome {
            Outcome::Unavailable(why) => {
                warn!("no depth maps, so widgets stay in front: {why}");
                self.unavailable = true;
            }
            // It said why it failed.
            Outcome::Made | Outcome::Failed => {
                self.tried.insert(file);
            }
        }
    }
}

/// Whether the image at `path` has a map in the cache.
fn has_map(path: &Path) -> bool {
    let file = wl_shell_depth::cache_dir()
        .and_then(|dir| Some(wl_shell_depth::Key::of(path).ok()?.file(&dir)));
    file.is_some_and(|f| f.exists())
}

/// The program next to this one, or along `$PATH`.
fn program() -> PathBuf {
    (std::env::current_exe().ok())
        .map(|exe| exe.with_file_name(PROGRAM))
        .filter(|p| p.is_file())
        .unwrap_or_else(|| PROGRAM.into())
}

fn run(program: &Path, image: &Path) -> Outcome {
    let mut cmd = Command::new(program);
    // Not taken for an option.
    cmd.arg("--").arg(image).stdin(Stdio::null());
    // SAFETY: setpriority is a plain system call: it neither allocates
    // nor takes locks.
    unsafe {
        cmd.pre_exec(|| {
            // Slower for others otherwise, but no reason not to run.
            libc::setpriority(libc::PRIO_PROCESS, 0, 19);
            Ok(())
        });
    }
    match cmd.status() {
        Ok(status) if status.success() => Outcome::Made,
        Ok(status) if status.code() == Some(NO_MODEL) => {
            Outcome::Unavailable(format!("run `{PROGRAM} fetch-model`, then reload"))
        }
        Ok(_) => Outcome::Failed,
        Err(e) => Outcome::Unavailable(format!("{}: {e}", program.display())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(name: &str) -> File {
        (name.into(), SystemTime::UNIX_EPOCH)
    }

    #[test]
    fn one_at_a_time_and_each_once() {
        let (mut m, _results) = Mapper::new();
        let images = || [(file("a"), false), (file("b"), false), (file("c"), true)];
        let has = |p: &Path| p == Path::new("a") || p == Path::new("c");
        assert_eq!(m.next(images(), has), Some(file("b")));
        m.running = Some(file("b"));
        assert_eq!(m.next(images(), has), None);
        // Failed: the next. A map the loader can't read is made again.
        m.ended(file("b"), &Outcome::Failed);
        assert_eq!(m.next(images(), has), Some(file("c")));
        m.ended(file("c"), &Outcome::Made);
        assert_eq!(m.next(images(), has), None);
        // Changed since: another file.
        let changed = (PathBuf::from("b"), SystemTime::now());
        let next = m.next([(changed.clone(), false)], has);
        assert_eq!(next, Some(changed));
        // Without a model, none, until asked to try again.
        m.ended(file("d"), &Outcome::Unavailable("no".into()));
        assert_eq!(m.next([(file("e"), true)], has), None);
        m.retry();
        assert_eq!(m.next(images(), has), Some(file("b")));
    }

    #[test]
    fn how_runs_end() {
        let sh = |code: &str| {
            use std::os::unix::fs::PermissionsExt;
            let path = std::env::temp_dir()
                .join(format!("wl-wallpaper-mapper-{}-{code}", std::process::id()));
            std::fs::write(&path, format!("#!/bin/sh\nexit {code}\n")).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
            let outcome = run(&path, Path::new("a.png"));
            std::fs::remove_file(&path).unwrap();
            outcome
        };
        assert_eq!(sh("0"), Outcome::Made);
        assert_eq!(sh("1"), Outcome::Failed);
        assert!(matches!(sh("2"), Outcome::Unavailable(_)));
        let missing = run(Path::new("/nonexistent/wl-depth"), Path::new("a.png"));
        assert!(matches!(missing, Outcome::Unavailable(_)));
    }
}
