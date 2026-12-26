//! Depth maps of wallpapers, which `wl-depth` makes and `wl-wallpaper`
//! reads: where a map is kept, and its file.
//!
//! Maps are in `$XDG_CACHE_HOME/wl-shell/depth/`, 16-bit gray PNGs named
//! by the image's path and mtime, the model and the format's version
//! ([`Key`]). Reading a map touches it, so that [`prune`] removes the
//! least recently used.

use std::fs::{self, File};
use std::io::{self, BufReader, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use image::{ExtendedColorType, ImageDecoder, ImageEncoder, codecs::png};
use sha2::{Digest, Sha256};

/// The model maps are made with. A changed model gets a new name.
pub const MODEL: &str = "depth-model-1";

/// How maps are made of the model's output. Raise it when that changes.
pub const VERSION: u32 = 1;

/// Maps kept in the cache.
pub const KEEP: usize = 64;

/// A temporary file this old was left by a run that died.
const STALE: Duration = Duration::from_secs(60 * 60);

/// `$XDG_CACHE_HOME/wl-shell/depth` (else in `~/.cache`).
pub fn cache_dir() -> Option<PathBuf> {
    Some(base_dir("XDG_CACHE_HOME", ".cache")?.join("wl-shell/depth"))
}

/// The directory in `var`, if absolute, else `default` in the home.
pub fn base_dir(var: &str, default: &str) -> Option<PathBuf> {
    std::env::var_os(var)
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| {
            let home = std::env::var_os("HOME").filter(|h| !h.is_empty())?;
            Some(Path::new(&home).join(default))
        })
}

/// An image as it is now: another map is made once it changes.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Key {
    /// Absolute, without symlinks.
    path: PathBuf,
    mtime: SystemTime,
}

impl Key {
    /// The key of the image at `path`, which must exist.
    pub fn of(path: &Path) -> io::Result<Self> {
        let path = path.canonicalize()?;
        let mtime = path.metadata()?.modified()?;
        Ok(Self { path, mtime })
    }

    /// The image's map in the cache `dir`.
    pub fn file(&self, dir: &Path) -> PathBuf {
        dir.join(self.name(MODEL, VERSION))
    }

    fn name(&self, model: &str, version: u32) -> String {
        let (sign, since) = match self.mtime.duration_since(UNIX_EPOCH) {
            Ok(d) => ("", d),
            Err(e) => ("-", e.duration()),
        };
        let mut hash = Sha256::new();
        hash.update(format!(
            "{version}\n{model}\n{sign}{}.{:09}\n",
            since.as_secs(),
            since.subsec_nanos()
        ));
        hash.update(self.path.as_os_str().as_encoded_bytes());
        format!("{}.png", &hex(&hash.finalize())[..32])
    }
}

/// `bytes` in lowercase hex.
pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// How near each pixel of an image is, from 0 (far) to 65535 (near). It
/// has the image's aspect (turned as its EXIF orientation says), not its
/// size.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Map {
    pub width: u32,
    pub height: u32,
    /// `width * height`, row by row.
    pub depth: Vec<u16>,
}

impl Map {
    /// Read the map in `file`, and mark it as used.
    pub fn read(file: &Path) -> Result<Self, String> {
        let err = |e: &dyn std::fmt::Display| format!("{}: {e}", file.display());
        let opened = File::open(file).map_err(|e| err(&e))?;
        let decoder = png::PngDecoder::new(BufReader::new(&opened)).map_err(|e| err(&e))?;
        if decoder.original_color_type() != ExtendedColorType::L16 {
            return Err(err(&"not a depth map"));
        }
        let (width, height) = decoder.dimensions();
        let mut bytes = vec![0; decoder.total_bytes() as usize];
        decoder.read_image(&mut bytes).map_err(|e| err(&e))?;
        let depth = (bytes.as_chunks::<2>().0.iter())
            .map(|b| u16::from_ne_bytes(*b))
            .collect();
        // Only the order of removal depends on it.
        let _ = opened.set_modified(SystemTime::now());
        Ok(Self {
            width,
            height,
            depth,
        })
    }

    /// Write the map to `file`, whole or not at all.
    pub fn save(&self, file: &Path) -> Result<(), String> {
        let bytes: Vec<u8> = self.depth.iter().flat_map(|d| d.to_ne_bytes()).collect();
        write_whole(file, |out| {
            png::PngEncoder::new(out)
                .write_image(&bytes, self.width, self.height, ExtendedColorType::L16)
                .map_err(io::Error::other)
        })
    }
}

/// Have `write` fill a temporary file next to `file`, which then becomes
/// `file`, so nobody sees half of it. Makes the directory.
pub fn write_whole(
    file: &Path,
    write: impl FnOnce(&mut BufWriter<File>) -> io::Result<()>,
) -> Result<(), String> {
    let err = |e: io::Error| format!("{}: {e}", file.display());
    let dir = file.parent().unwrap_or(Path::new("."));
    fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let part = file.with_extension(format!("part{}", std::process::id()));
    let written = File::create(&part)
        .map(BufWriter::new)
        .and_then(|mut out| {
            write(&mut out)?;
            out.flush()
        })
        .and_then(|()| fs::rename(&part, file));
    written.map_err(|e| {
        let _ = fs::remove_file(&part);
        err(e)
    })
}

/// Remove the least recently used maps in `dir` beyond `keep`, and what
/// runs that died left there.
pub fn prune(dir: &Path, keep: usize) -> io::Result<()> {
    let mut maps = Vec::new();
    for entry in fs::read_dir(dir)?.flatten() {
        let path = entry.path();
        let Ok(used) = entry.metadata().and_then(|m| m.modified()) else {
            continue;
        };
        let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
        if ext == "png" {
            maps.push((used, path));
        } else if ext.starts_with("part") && used.elapsed().is_ok_and(|age| age > STALE) {
            let _ = fs::remove_file(&path);
        }
    }
    maps.sort_by(|a, b| b.cmp(a));
    for (_, path) in maps.iter().skip(keep) {
        fs::remove_file(path)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A directory of its own for a test, removed when dropped.
    struct Dir(PathBuf);

    impl Dir {
        fn new(name: &str) -> Self {
            let dir =
                std::env::temp_dir().join(format!("wl-shell-depth-{name}-{}", std::process::id()));
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn set_age(file: &Path, secs: u64) {
        let at = SystemTime::now() - Duration::from_secs(secs);
        File::open(file).unwrap().set_modified(at).unwrap();
    }

    fn map() -> Map {
        Map {
            width: 40,
            height: 30,
            depth: (0..1200).map(|i| (i * 7919 % 65536) as u16).collect(),
        }
    }

    #[test]
    fn keys_change_with_the_image_the_model_and_the_version() {
        let dir = Dir::new("key");
        let (a, b) = (dir.0.join("a.png"), dir.0.join("b.png"));
        fs::write(&a, "a").unwrap();
        fs::write(&b, "b").unwrap();
        set_age(&a, 100);
        let key = Key::of(&a).unwrap();
        assert_eq!(key, Key::of(&a).unwrap());
        let name = key.name("m", 1);
        assert_ne!(name, key.name("n", 1));
        assert_ne!(name, key.name("m", 2));
        assert_ne!(name, Key::of(&b).unwrap().name("m", 1));
        set_age(&a, 50);
        assert_ne!(name, Key::of(&a).unwrap().name("m", 1));
        // The same image by another name.
        let link = dir.0.join("link.png");
        std::os::unix::fs::symlink(&a, &link).unwrap();
        assert_eq!(Key::of(&link).unwrap(), Key::of(&a).unwrap());
        assert!(Key::of(&dir.0.join("missing.png")).is_err());
    }

    #[test]
    fn maps_are_kept_exactly() {
        let dir = Dir::new("map");
        let file = dir.0.join("sub/a.png");
        map().save(&file).unwrap();
        assert_eq!(Map::read(&file).unwrap(), map());
        // Nothing else is left there.
        assert_eq!(fs::read_dir(dir.0.join("sub")).unwrap().count(), 1);
    }

    #[test]
    fn broken_maps_are_errors() {
        let dir = Dir::new("broken");
        let file = dir.0.join("a.png");
        assert!(Map::read(&file).is_err());
        map().save(&file).unwrap();
        let whole = fs::read(&file).unwrap();
        for len in [0, 20, whole.len() / 2] {
            fs::write(&file, &whole[..len]).unwrap();
            assert!(Map::read(&file).is_err(), "{len} bytes");
        }
        image::GrayImage::new(4, 4).save(&file).unwrap();
        assert!(Map::read(&file).unwrap_err().contains("not a depth map"));
    }

    #[test]
    fn a_failed_write_keeps_the_old_file() {
        let dir = Dir::new("whole");
        let file = dir.0.join("a");
        fs::write(&file, "old").unwrap();
        let failed = write_whole(&file, |out| {
            out.write_all(b"ne")?;
            Err(io::Error::other("no"))
        });
        assert!(failed.is_err());
        assert_eq!(fs::read(&file).unwrap(), b"old");
        assert_eq!(fs::read_dir(&dir.0).unwrap().count(), 1);
    }

    #[test]
    fn the_least_recently_used_goes_first() {
        let dir = Dir::new("prune");
        let file = |n: &str| dir.0.join(n);
        for (n, age) in [("a.png", 300), ("b.png", 200), ("c.png", 100)] {
            map().save(&file(n)).unwrap();
            set_age(&file(n), age);
        }
        for (n, age) in [("x.part1", 2 * 60 * 60), ("y.part2", 10)] {
            fs::write(file(n), "").unwrap();
            set_age(&file(n), age);
        }
        // The oldest, but used now.
        Map::read(&file("a.png")).unwrap();
        prune(&dir.0, 2).unwrap();
        let left = ["a.png", "b.png", "c.png", "x.part1", "y.part2"].map(|n| file(n).exists());
        assert_eq!(left, [true, false, true, false, true]);
    }
}
