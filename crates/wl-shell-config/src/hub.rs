//! One inotify instance per process, shared by every watch made here
//! (`watch_file`, `watch_dir`, `watch_tree`).
//!
//! inotify instances are limited per user (`fs.inotify.max_user_instances`,
//! 128 by default), and every program of the shell watching several files
//! with one each ran out of them. So there is one, read on a thread of its
//! own, which hands each watch its events through a calloop channel: a
//! watch is still a source of its loop, removed with its token.
//!
//! - Every folder is watched with the same mask (`FLAGS`), since watching
//!   one again on the same instance replaces its mask; a folder two watches
//!   want is one inotify watch, released when neither wants it.
//! - Events are handed on as read, a batch per watch per wakeup (so a
//!   rename's `MOVED_FROM` and `MOVED_TO` come together). `IN_Q_OVERFLOW`
//!   goes to every watch.
//! - The instance is made when first needed; failing (no instances left),
//!   the next watch tries again.

use std::collections::{HashMap, HashSet};
use std::io;
use std::mem::MaybeUninit;
use std::os::fd::OwnedFd;
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use calloop::channel::{Channel, Sender, channel};
use rustix::event::{PollFd, PollFlags, poll};
use rustix::fs::inotify::{self, CreateFlags, ReadFlags, WatchFlags};
use rustix::io::Errno;
use wl_shell_log::warn;

/// What every folder is watched for.
pub(crate) const FLAGS: WatchFlags = WatchFlags::CLOSE_WRITE
    .union(WatchFlags::CREATE)
    .union(WatchFlags::DELETE)
    .union(WatchFlags::MOVED_FROM)
    .union(WatchFlags::MOVED_TO);

/// An event as read.
#[derive(Clone, Debug)]
pub(crate) struct Raw {
    pub wd: i32,
    pub mask: ReadFlags,
    pub cookie: u32,
    pub name: Option<Vec<u8>>,
}

struct Hub {
    fd: OwnedFd,
    inner: Mutex<Inner>,
}

#[derive(Default)]
struct Inner {
    next: u64,
    /// Where each watch's events go.
    subs: HashMap<u64, Sender<Vec<Raw>>>,
    /// The watches each inotify watch serves.
    wds: HashMap<i32, HashSet<u64>>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

static HUB: Mutex<Option<Arc<Hub>>> = Mutex::new(None);

/// The hub, made (and its thread started) when first asked for.
fn hub() -> io::Result<Arc<Hub>> {
    let mut hub = lock(&HUB);
    if let Some(h) = &*hub {
        return Ok(h.clone());
    }
    let fd = inotify::init(CreateFlags::CLOEXEC | CreateFlags::NONBLOCK)?;
    let h = Arc::new(Hub {
        fd,
        inner: Mutex::default(),
    });
    let t = h.clone();
    std::thread::Builder::new()
        .name("inotify".into())
        .spawn(move || t.serve())?;
    *hub = Some(h.clone());
    Ok(h)
}

/// A watch: the folders it watches, released when it is dropped (with
/// the loop source owning it).
pub(crate) struct Sub {
    id: u64,
    hub: Arc<Hub>,
}

/// A new watch, and the channel its events come on (a batch at a time).
/// Insert the channel into the loop with a callback owning the `Sub`.
pub(crate) fn subscribe() -> io::Result<(Sub, Channel<Vec<Raw>>)> {
    let hub = hub()?;
    let (send, events) = channel();
    let mut inner = lock(&hub.inner);
    inner.next += 1;
    let id = inner.next;
    inner.subs.insert(id, send);
    drop(inner);
    Ok((Sub { id, hub }, events))
}

impl Sub {
    /// Watch the folder `dir` (with `extra`, as `ONLYDIR`, which only
    /// apply to this call); its watch descriptor.
    pub(crate) fn add(&self, dir: &Path, extra: WatchFlags) -> io::Result<i32> {
        let mut inner = lock(&self.hub.inner);
        let wd = inotify::add_watch(&self.hub.fd, dir, FLAGS | extra)?;
        inner.wds.entry(wd).or_default().insert(self.id);
        Ok(wd)
    }

    /// No longer watch `wd`.
    pub(crate) fn release(&self, wd: i32) {
        let mut inner = lock(&self.hub.inner);
        self.hub.release(&mut inner, wd, self.id);
    }
}

impl Drop for Sub {
    fn drop(&mut self) {
        let mut inner = lock(&self.hub.inner);
        inner.subs.remove(&self.id);
        let wds: Vec<i32> = (inner.wds.iter())
            .filter(|(_, ids)| ids.contains(&self.id))
            .map(|(wd, _)| *wd)
            .collect();
        for wd in wds {
            self.hub.release(&mut inner, wd, self.id);
        }
    }
}

impl Hub {
    fn release(&self, inner: &mut Inner, wd: i32, id: u64) {
        if let Some(ids) = inner.wds.get_mut(&wd) {
            ids.remove(&id);
            if ids.is_empty() {
                inner.wds.remove(&wd);
                let _ = inotify::remove_watch(&self.fd, wd);
            }
        }
    }

    /// The thread: wait for events, hand them on.
    fn serve(&self) {
        let mut buf = vec![MaybeUninit::<u8>::uninit(); 16 << 10];
        loop {
            let mut fds = [PollFd::new(&self.fd, PollFlags::IN)];
            match poll(&mut fds, None) {
                Ok(_) | Err(Errno::INTR) => {}
                Err(e) => {
                    warn!("inotify: {e}");
                    std::thread::sleep(Duration::from_secs(1));
                }
            }
            let raw = self.read(&mut buf);
            if !raw.is_empty() {
                self.dispatch(raw);
            }
        }
    }

    /// Every event queued.
    fn read(&self, buf: &mut [MaybeUninit<u8>]) -> Vec<Raw> {
        let mut reader = inotify::Reader::new(&self.fd, buf);
        let mut out = Vec::new();
        loop {
            match reader.next() {
                Ok(e) => out.push(Raw {
                    wd: e.wd(),
                    mask: e.events(),
                    cookie: e.cookie(),
                    name: (e.file_name())
                        .map(|n| n.to_bytes().to_vec())
                        .filter(|n| !n.is_empty()),
                }),
                Err(Errno::INTR) => continue,
                // WOULDBLOCK: all read. Anything else: try again on the
                // next wakeup.
                Err(_) => break,
            }
        }
        out
    }

    /// Hand each watch its events.
    fn dispatch(&self, raw: Vec<Raw>) {
        let mut inner = lock(&self.inner);
        let mut batches: HashMap<u64, Vec<Raw>> = HashMap::new();
        for e in raw {
            if e.mask.contains(ReadFlags::QUEUE_OVERFLOW) {
                for id in inner.subs.keys() {
                    batches.entry(*id).or_default().push(e.clone());
                }
                continue;
            }
            let ids: Vec<u64> = match inner.wds.get(&e.wd) {
                Some(ids) => ids.iter().copied().collect(),
                None => continue,
            };
            if e.mask.contains(ReadFlags::IGNORED) {
                // The folder is gone: its watch with it.
                inner.wds.remove(&e.wd);
            }
            for id in ids {
                batches.entry(id).or_default().push(e.clone());
            }
        }
        for (id, batch) in batches {
            let sent = inner.subs.get(&id).map(|s| s.send(batch));
            if let Some(Err(_)) = sent {
                // Its loop is gone; its `Sub` releases the rest.
                inner.subs.remove(&id);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn watched(wd: i32) -> usize {
        let hub = hub().unwrap();
        lock(&hub.inner).wds.get(&wd).map_or(0, |ids| ids.len())
    }

    #[test]
    fn a_folder_two_watches_want_is_released_by_the_last() {
        let dir = std::env::temp_dir().join(format!("wl-shell-hub-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (a, events_a) = subscribe().unwrap();
        let (b, events_b) = subscribe().unwrap();
        let wd = a.add(&dir, WatchFlags::empty()).unwrap();
        assert_eq!(b.add(&dir, WatchFlags::empty()).unwrap(), wd);
        assert_eq!(watched(wd), 2);

        type Seen = Vec<&'static str>;
        let mut event_loop: calloop::EventLoop<Seen> = calloop::EventLoop::try_new().unwrap();
        let handle = event_loop.handle();
        let ta = handle
            .insert_source(events_a, move |e, _, seen: &mut Seen| {
                let _ = &a;
                if let calloop::channel::Event::Msg(_) = e {
                    seen.push("a");
                }
            })
            .unwrap();
        handle
            .insert_source(events_b, move |e, _, seen: &mut Seen| {
                let _ = &b;
                if let calloop::channel::Event::Msg(_) = e {
                    seen.push("b");
                }
            })
            .unwrap();
        fn take(event_loop: &mut calloop::EventLoop<Seen>) -> Seen {
            let mut seen = Vec::new();
            for _ in 0..3 {
                (event_loop.dispatch(Some(Duration::from_millis(30)), &mut seen)).unwrap();
            }
            seen.sort();
            seen.dedup();
            seen
        }

        std::fs::write(dir.join("one"), "1").unwrap();
        assert_eq!(take(&mut event_loop), ["a", "b"]);
        // Removing a source drops its `Sub`: the other keeps the folder.
        handle.remove(ta);
        assert_eq!(watched(wd), 1);
        std::fs::write(dir.join("two"), "2").unwrap();
        assert_eq!(take(&mut event_loop), ["b"]);
        drop((handle, event_loop));
        assert_eq!(watched(wd), 0);

        std::fs::remove_dir_all(&dir).unwrap();
    }
}

