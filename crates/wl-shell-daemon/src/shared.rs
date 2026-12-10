//! Images handed from one program to another: premultiplied ARGB8888
//! pixels (4 bytes each, rows without padding) in a sealed memfd, passed
//! with a reply line (`Client::answer_with_fd`, `ask`).
//!
//! The sender writes the pixels and seals the file against shrinking and
//! growing, so the receiver can map it without it being cut short under
//! it (reading past its end would kill the reader). Not against writing:
//! the compositor maps wl_shm pools read-write, which a write seal
//! refuses; the sender just never writes it again.

use std::ffi::c_void;
use std::fs::File;
use std::io::{self, Write};
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::ptr::NonNull;

use rustix::fs::{MemfdFlags, SealFlags};
use rustix::mm::{MapFlags, ProtFlags};

/// An image in a sealed memfd, mapped read-only.
pub struct SharedImage {
    fd: OwnedFd,
    map: NonNull<c_void>,
    len: usize,
    pub width: u32,
    pub height: u32,
}

impl SharedImage {
    /// A new sealed memfd holding `data`: `width`x`height` pixels.
    pub fn new(width: u32, height: u32, data: &[u8]) -> io::Result<Self> {
        let len = byte_len(width, height)?;
        if data.len() != len {
            return Err(io::Error::other("image data of the wrong size"));
        }
        let flags = MemfdFlags::CLOEXEC | MemfdFlags::ALLOW_SEALING;
        let mut file = File::from(rustix::fs::memfd_create("wl-shell-image", flags)?);
        file.write_all(data)?;
        let fd = OwnedFd::from(file);
        let seals = SealFlags::SHRINK | SealFlags::GROW | SealFlags::SEAL;
        rustix::fs::fcntl_add_seals(&fd, seals)?;
        Self::map(fd, width, height, len)
    }

    /// The image in `fd`, as received: `width`x`height` pixels, in a file
    /// sealed against shrinking (reading past its end would kill us).
    pub fn from_fd(fd: OwnedFd, width: u32, height: u32) -> io::Result<Self> {
        let len = byte_len(width, height)?;
        let seals = rustix::fs::fcntl_get_seals(&fd)?;
        if !seals.contains(SealFlags::SHRINK) {
            return Err(io::Error::other("the image's file isn't sealed"));
        }
        let size = rustix::fs::fstat(&fd)?.st_size;
        if u64::try_from(size).unwrap_or(0) < len as u64 {
            return Err(io::Error::other("the image's file is too small"));
        }
        Self::map(fd, width, height, len)
    }

    fn map(fd: OwnedFd, width: u32, height: u32, len: usize) -> io::Result<Self> {
        // SAFETY: a new shared read-only mapping of `len` bytes of a file
        // at least that long and sealed against shrinking; unmapped on
        // drop, and only read through `data`.
        let ptr = unsafe {
            rustix::mm::mmap(
                std::ptr::null_mut(),
                len,
                ProtFlags::READ,
                MapFlags::SHARED,
                &fd,
                0,
            )?
        };
        let map = NonNull::new(ptr).ok_or_else(|| io::Error::other("mmap returned null"))?;
        Ok(Self {
            fd,
            map,
            len,
            width,
            height,
        })
    }

    /// The pixels.
    pub fn data(&self) -> &[u8] {
        // SAFETY: the mapping is `len` bytes, readable, and lives as long
        // as `self`; the file is sealed against shrinking, so reads never
        // fault. The sender never writes it after sending.
        unsafe { std::slice::from_raw_parts(self.map.as_ptr().cast::<u8>(), self.len) }
    }

    /// Bytes in all.
    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Bytes per row.
    pub fn stride(&self) -> u32 {
        self.width * 4
    }
}

impl AsFd for SharedImage {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.fd.as_fd()
    }
}

impl Drop for SharedImage {
    fn drop(&mut self) {
        // SAFETY: the mapping made in `map`, unmapped once; `data`'s
        // borrows end with `self`.
        unsafe {
            let _ = rustix::mm::munmap(self.map.as_ptr(), self.len);
        }
    }
}

impl std::fmt::Debug for SharedImage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "SharedImage({}x{})", self.width, self.height)
    }
}

/// The bytes of a `width`x`height` image; an error if it is empty or
/// larger than a wl_shm pool can be.
fn byte_len(width: u32, height: u32) -> io::Result<usize> {
    let len = width as u64 * height as u64 * 4;
    if len == 0 || len > i32::MAX as u64 {
        return Err(io::Error::other(format!("bad image size {width}x{height}")));
    }
    Ok(len as usize)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_through_a_new_fd() {
        let data: Vec<u8> = (0..2 * 3 * 4).map(|i| i as u8).collect();
        let img = SharedImage::new(2, 3, &data).unwrap();
        assert_eq!((img.data(), img.stride()), (&data[..], 8));
        // As the receiver sees it, from a duplicate of the descriptor.
        let fd = img.as_fd().try_clone_to_owned().unwrap();
        let got = SharedImage::from_fd(fd, 2, 3).unwrap();
        assert_eq!(got.data(), &data[..]);
        // Larger than the file: refused.
        let fd = img.as_fd().try_clone_to_owned().unwrap();
        assert!(SharedImage::from_fd(fd, 4, 4).is_err());
    }

    #[test]
    fn compositors_can_map_it_but_not_resize_it() {
        let img = SharedImage::new(1, 1, &[1, 2, 3, 4]).unwrap();
        // As a compositor maps a wl_shm pool: read-write and shared. A
        // write seal would refuse this.
        // SAFETY: a fresh mapping of 4 bytes of a 4-byte file, unmapped
        // right away.
        unsafe {
            let rw = ProtFlags::READ | ProtFlags::WRITE;
            let p = rustix::mm::mmap(std::ptr::null_mut(), 4, rw, MapFlags::SHARED, &img, 0)
                .expect("read-write mapping");
            rustix::mm::munmap(p, 4).unwrap();
        }
        let file = File::from(img.as_fd().try_clone_to_owned().unwrap());
        assert!(file.set_len(0).is_err());
        assert!(file.set_len(8).is_err());
    }

    #[test]
    fn unsealed_files_are_refused() {
        let fd = rustix::fs::memfd_create("t", MemfdFlags::CLOEXEC).unwrap();
        let mut file = File::from(fd);
        file.write_all(&[0; 4]).unwrap();
        assert!(SharedImage::from_fd(file.into(), 1, 1).is_err());
    }

    #[test]
    fn sizes() {
        assert!(SharedImage::new(0, 1, &[]).is_err());
        assert!(SharedImage::new(1, 1, &[0; 3]).is_err());
        assert!(byte_len(1 << 16, 1 << 16).is_err());
    }
}
