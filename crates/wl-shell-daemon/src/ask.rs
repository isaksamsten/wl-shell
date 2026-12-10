//! Asking another program's daemon from the event loop, without waiting
//! for its answer: wl-expose asks wl-wallpaper for a picture of an output
//! as it opens. The request goes at once (it is tiny); the answer is read
//! as it comes, with any file descriptors that come with it (see
//! `Reply::Shared`), and handed to a callback once the final line is in.

use std::io::{self, ErrorKind, IoSliceMut, Write};
use std::mem::MaybeUninit;
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;

use rustix::net::{RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags};
use wl_shell_core::reexports::calloop::{Interest, Mode, PostAction, generic::Generic};
use wl_shell_core::{Core, Program, Shell};
use wl_shell_log::warn;

use crate::ipc::{self, Reply, Request};

/// The final reply, with the descriptors that came with the answer; or
/// why there is none.
pub type Answer = Result<(Reply, Vec<OwnedFd>), String>;

/// Answers are tiny; anything bigger is not a daemon.
const MAX_ANSWER: usize = 1 << 20;

/// Send `req` to `program`'s daemon, and give `done` its final reply
/// once it is in (its warnings are logged). An error if no daemon of
/// `program` listens: then `done` is never called.
pub fn ask<P, R, F>(core: &Core<P>, program: &str, req: &R, done: F) -> Result<(), String>
where
    P: Program,
    R: Request,
    F: FnOnce(&mut P, &mut Core<P>, Answer) + 'static,
{
    let path = ipc::socket_path(program).ok_or("XDG_RUNTIME_DIR is not set (or not absolute)")?;
    let mut stream = UnixStream::connect(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    stream
        .write_all(req.encode().as_bytes())
        .map_err(|e| format!("{program}: {e}"))?;
    stream
        .set_nonblocking(true)
        .map_err(|e| format!("{program}: {e}"))?;
    let name = program.to_string();
    let mut reader = Reader::default();
    let mut done = Some(done);
    let source = Generic::new(stream, Interest::READ, Mode::Level);
    core.loop_handle
        .insert_source(source, move |_, stream, shell: &mut Shell<P>| {
            let answer = match reader.read(stream) {
                Ok(None) => return Ok(PostAction::Continue),
                Ok(Some(answer)) => answer,
                Err(e) => Err(e.to_string()),
            };
            for m in reader.warnings.drain(..) {
                warn!("{name}: {m}");
            }
            if let Some(done) = done.take() {
                let answer = answer.map_err(|e| format!("{name}: {e}"));
                done(&mut shell.program, &mut shell.core, answer);
            }
            Ok(PostAction::Remove)
        })
        .map_err(|e| format!("failed to watch the answer: {e}"))?;
    Ok(())
}

/// An answer as it comes in.
#[derive(Default)]
struct Reader {
    buf: Vec<u8>,
    fds: Vec<OwnedFd>,
    warnings: Vec<String>,
}

impl Reader {
    /// Read what there is from `stream`: Some once the final reply (or
    /// the end of the stream) is in, None if more is to come.
    fn read(&mut self, stream: &UnixStream) -> io::Result<Option<Answer>> {
        loop {
            let mut chunk = [0u8; 4096];
            let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(4))];
            let mut control = RecvAncillaryBuffer::new(&mut space);
            let mut iov = [IoSliceMut::new(&mut chunk)];
            let got = rustix::net::recvmsg(stream, &mut iov, &mut control, RecvFlags::CMSG_CLOEXEC);
            for msg in control.drain() {
                if let RecvAncillaryMessage::ScmRights(fds) = msg {
                    self.fds.extend(fds);
                }
            }
            match got {
                Ok(r) if r.bytes == 0 => {
                    return Ok(Some(self.lines().unwrap_or_else(|| {
                        Err("the connection closed without an answer".into())
                    })));
                }
                Ok(r) => self.buf.extend_from_slice(&chunk[..r.bytes]),
                Err(e) if e.kind() == ErrorKind::WouldBlock => return Ok(self.lines()),
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(e) => return Err(e.into()),
            }
            if self.buf.len() > MAX_ANSWER {
                return Ok(Some(Err("answer too large".into())));
            }
            if let Some(answer) = self.lines() {
                return Ok(Some(answer));
            }
        }
    }

    /// Take the complete lines: the final reply, if it is in.
    fn lines(&mut self) -> Option<Answer> {
        while let Some(nl) = self.buf.iter().position(|&b| b == b'\n') {
            let line: Vec<u8> = self.buf.drain(..=nl).collect();
            let text = String::from_utf8_lossy(&line[..nl]);
            match Reply::decode(&text) {
                Ok(Reply::Warn(m)) => self.warnings.push(m),
                Ok(reply) => return Some(Ok((reply, std::mem::take(&mut self.fds)))),
                Err(e) => return Some(Err(e)),
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::listen::Client;
    use crate::shared::SharedImage;
    use std::os::fd::AsFd;

    /// Read `b` to the end of the answer, blocking.
    fn answer(b: &UnixStream) -> (Answer, Vec<String>) {
        let mut reader = Reader::default();
        loop {
            if let Some(a) = reader.read(b).unwrap() {
                return (a, reader.warnings);
            }
        }
    }

    #[test]
    fn replies_with_descriptors() {
        let (a, b) = UnixStream::pair().unwrap();
        let client = Client::for_test(a);
        client.send(&Reply::Warn("hm".into()));
        let img = SharedImage::new(2, 1, &[1, 2, 3, 4, 5, 6, 7, 8]).unwrap();
        client.answer_with_fd(Reply::Shared("t 2 1".into()), img.as_fd());
        let (got, warnings) = answer(&b);
        let (reply, mut fds) = got.unwrap();
        assert_eq!(reply, Reply::Shared("t 2 1".into()));
        assert_eq!(warnings, ["hm"]);
        assert_eq!(fds.len(), 1);
        let back = SharedImage::from_fd(fds.remove(0), 2, 1).unwrap();
        assert_eq!(back.data(), img.data());
    }

    #[test]
    fn plain_replies_and_hangups() {
        let (a, b) = UnixStream::pair().unwrap();
        Client::for_test(a).answer(Reply::Done);
        let (got, _) = answer(&b);
        let (reply, fds) = got.unwrap();
        assert_eq!((reply, fds.len()), (Reply::Done, 0));

        let (a, b) = UnixStream::pair().unwrap();
        drop(a);
        assert!(answer(&b).0.is_err());
    }
}
