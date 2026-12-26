//! wl-depth: makes depth maps of wallpapers, which wl-wallpaper reads to
//! put widgets behind what is near. The model takes a lot of memory, so it
//! runs here, in a process that exits. See wl-wallpaper's PLAN-depth.md.

mod model;
mod refine;

use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Instant;

use clap::{Parser, Subcommand};
use image::imageops::{self, FilterType};
use image::{DynamicImage, GrayImage, ImageDecoder, ImageReader, RgbImage};
use wl_shell_depth::{KEEP, Key, Map, cache_dir, prune};
use wl_shell_log::{info, warn};

use crate::model::Model;

/// As the other programs' (wl-shell-core's, which needs Wayland).
const VERSION: &str = match option_env!("WL_SHELL_VERSION") {
    Some(v) => v,
    None => env!("CARGO_PKG_VERSION"),
};

/// The longest side of a map.
const MAX_SIDE: u32 = 2048;

// Exit codes: 0 done, 1 an image failed or another error, 2 no model.
const NO_MODEL: u8 = 2;

/// Make depth maps of wallpapers, for wl-wallpaper's widgets.
///
/// Maps are kept in $XDG_CACHE_HOME/wl-shell/depth, and made again when the
/// image changes. Run `wl-depth fetch-model` once first.
#[derive(Parser, Debug)]
#[command(
    version = VERSION,
    arg_required_else_help = true,
    args_conflicts_with_subcommands = true
)]
struct Options {
    /// Save the map of the image as a picture to look at: near is white
    #[arg(long, value_name = "OUT.png")]
    view: Option<PathBuf>,

    /// Images to make the missing maps of
    #[arg(value_name = "IMAGE", required = true)]
    images: Vec<PathBuf>,

    #[command(subcommand)]
    command: Option<Cmd>,
}

#[derive(Subcommand, Debug, PartialEq, Eq)]
enum Cmd {
    /// Download the model (100 MB) and check its SHA-256
    FetchModel,
}

impl Options {
    fn check(self) -> Result<Self, clap::Error> {
        use clap::CommandFactory;
        if self.view.is_some() && self.images.len() != 1 {
            return Err(Self::command().error(
                clap::error::ErrorKind::TooManyValues,
                "--view takes one image",
            ));
        }
        Ok(self)
    }
}

fn main() -> ExitCode {
    wl_shell_log::set_name("wl-depth");
    let opts = match Options::try_parse().and_then(Options::check) {
        Ok(opts) => opts,
        Err(e) => {
            let _ = e.print();
            return if e.use_stderr() {
                ExitCode::FAILURE
            } else {
                ExitCode::SUCCESS
            };
        }
    };
    let done = match opts.command {
        Some(Cmd::FetchModel) => model::path()
            .and_then(|p| model::fetch(&p))
            .map_err(Failure::Other),
        None => make_all(&opts),
    };
    match done {
        Ok(()) => ExitCode::SUCCESS,
        Err(Failure::NoModel(e)) => {
            warn!("{e}");
            NO_MODEL.into()
        }
        Err(Failure::Other(e)) => {
            warn!("{e}");
            ExitCode::FAILURE
        }
        Err(Failure::Reported) => ExitCode::FAILURE,
    }
}

enum Failure {
    NoModel(String),
    Other(String),
    /// Images failed, each with a message of its own.
    Reported,
}

/// Make the maps that are missing. An image that fails doesn't stop the
/// others.
fn make_all(opts: &Options) -> Result<(), Failure> {
    let dir = cache_dir().ok_or_else(|| {
        Failure::Other("neither XDG_CACHE_HOME nor HOME is set: nowhere to keep maps".into())
    })?;
    // Loaded for the first map that is missing.
    let mut model = None;
    let mut failed = false;
    for path in &opts.images {
        let key = match Key::of(path) {
            Ok(key) => key,
            Err(e) => {
                warn!("{}: {e}", path.display());
                failed = true;
                continue;
            }
        };
        let file = key.file(&dir);
        // Reading it marks it as used, and finds a broken one.
        let map = match Map::read(&file) {
            Ok(map) => {
                info!("{}: already has a map", path.display());
                Ok(map)
            }
            Err(_) => {
                if model.is_none() {
                    let at = model::path().map_err(Failure::Other)?;
                    model::check(&at).map_err(Failure::NoModel)?;
                    model = Some(Model::load(&at).map_err(Failure::Other)?);
                }
                make(model.as_ref().expect("loaded"), path)
                    .and_then(|map| map.save(&file).map(|()| map))
            }
        };
        let done = map.and_then(|map| match &opts.view {
            Some(out) => view(map, out),
            None => Ok(()),
        });
        if let Err(e) = done {
            warn!("{e}");
            failed = true;
        }
    }
    if model.is_some()
        && let Err(e) = prune(&dir, KEEP)
    {
        warn!("{}: {e}", dir.display());
    }
    if failed {
        Err(Failure::Reported)
    } else {
        Ok(())
    }
}

/// The map of the image at `path`.
fn make(model: &Model, path: &Path) -> Result<Map, String> {
    let start = Instant::now();
    let img = decode(path)?;
    let raw = model
        .run(&img)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    let (w, h) = map_size(img.dimensions());
    let guide = if (w, h) == img.dimensions() {
        img
    } else {
        imageops::resize(&img, w, h, FilterType::Lanczos3)
    };
    let map = refine::refine(raw, &guide);
    info!(
        "{}: a {w}x{h} map, made in {:.1} s",
        path.display(),
        start.elapsed().as_secs_f32()
    );
    Ok(map)
}

/// The size of the map for an image of size `(w, h)`: its own, or at most
/// `MAX_SIDE` on the long side.
fn map_size((w, h): (u32, u32)) -> (u32, u32) {
    let scale = (MAX_SIDE as f64 / w.max(h) as f64).min(1.0);
    let scaled = |s: u32| ((s as f64 * scale).round() as u32).max(1);
    (scaled(w), scaled(h))
}

/// Decode the image at `path`, turned as its EXIF orientation says, as
/// wl-wallpaper does.
fn decode(path: &Path) -> Result<RgbImage, String> {
    let err = |e: &dyn std::fmt::Display| format!("{}: {e}", path.display());
    let mut decoder = ImageReader::open(path)
        .map_err(|e| err(&e))?
        .with_guessed_format()
        .map_err(|e| err(&e))?
        .into_decoder()
        .map_err(|e| err(&e))?;
    let orientation = decoder.orientation().ok();
    let mut img = DynamicImage::from_decoder(decoder).map_err(|e| err(&e))?;
    if let Some(orientation) = orientation {
        img.apply_orientation(orientation);
    }
    let rgb = img.into_rgb8();
    if rgb.width() == 0 || rgb.height() == 0 {
        return Err(err(&"empty image"));
    }
    Ok(rgb)
}

/// Save `map` as an 8-bit PNG at `out`.
fn view(map: Map, out: &Path) -> Result<(), String> {
    let gray = map.depth.iter().map(|d| (d >> 8) as u8).collect();
    GrayImage::from_raw(map.width, map.height, gray)
        .expect("sized")
        .save_with_format(out, image::ImageFormat::Png)
        .map_err(|e| format!("{}: {e}", out.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory;

    #[test]
    fn cli() {
        Options::command().debug_assert();
        let parse = |args: &[&str]| {
            Options::try_parse_from([&["wl-depth"], args].concat()).and_then(Options::check)
        };
        let o = parse(&["a.png", "b.png"]).unwrap();
        assert_eq!((o.images.len(), o.command), (2, None));
        let o = parse(&["--view", "o.png", "a.png"]).unwrap();
        assert_eq!(o.view.as_deref(), Some(Path::new("o.png")));
        let o = parse(&["fetch-model"]).unwrap();
        assert_eq!(o.command, Some(Cmd::FetchModel));
        assert!(parse(&[]).is_err());
        assert!(parse(&["--view", "o.png"]).is_err());
        assert!(parse(&["--view", "o.png", "a.png", "b.png"]).is_err());
    }

    #[test]
    fn maps_keep_the_aspect() {
        assert_eq!(map_size((800, 600)), (800, 600));
        assert_eq!(map_size((4480, 3088)), (2048, 1412));
        assert_eq!(map_size((3000, 6000)), (1024, 2048));
        assert_eq!(map_size((10000, 1)), (2048, 1));
    }
}
