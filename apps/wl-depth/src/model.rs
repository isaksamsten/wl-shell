//! The model: Depth Anything V2 Small, with its input size fixed
//! (`model/fold.py`). It is an asset of a GitHub release of its own, and
//! `fetch-model` saves it to `$XDG_DATA_HOME/wl-shell/models/`.

use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use image::{RgbImage, imageops, imageops::FilterType};
use sha2::{Digest, Sha256};
use tract_onnx::prelude::*;
use wl_shell_depth::{MODEL, base_dir, hex, write_whole};
use wl_shell_log::info;

use crate::refine::Raw;

/// The input's size, whatever the image's aspect.
const WIDTH: u32 = 826;
const HEIGHT: u32 = 518;

/// What the input's colors are scaled by.
const MEAN: [f32; 3] = [0.485, 0.456, 0.406];
const STD: [f32; 3] = [0.229, 0.224, 0.225];

const RELEASES: &str = "https://github.com/isaksamsten/wl-shell/releases/download";

/// What the model's file must be.
struct Asset {
    size: u64,
    sha256: &'static str,
}

const ASSET: Asset = Asset {
    size: 100_233_035,
    sha256: "e19e2679e21ddb70cdd69fbcbf071cb27c8627394327d622b0b04c81cdf64518",
};

/// Where the model is kept.
pub fn path() -> Result<PathBuf, String> {
    let data = base_dir("XDG_DATA_HOME", ".local/share")
        .ok_or("neither XDG_DATA_HOME nor HOME is set: nowhere to keep the model")?;
    Ok(data.join(format!("wl-shell/models/{MODEL}.onnx")))
}

/// Whether the model is at `path`. Only its size is checked: `fetch` has
/// checked the rest.
pub fn check(path: &Path) -> Result<(), String> {
    match path.metadata() {
        Ok(m) if m.len() == ASSET.size => Ok(()),
        Ok(_) => Err(format!(
            "{}: not the model: run `wl-depth fetch-model`",
            path.display()
        )),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Err(format!(
            "no model at {}: run `wl-depth fetch-model`",
            path.display()
        )),
        Err(e) => Err(format!("{}: {e}", path.display())),
    }
}

/// Download the model to `path`, unless it is there.
pub fn fetch(path: &Path) -> Result<(), String> {
    fetch_from(&format!("{RELEASES}/{MODEL}/{MODEL}.onnx"), path, &ASSET)
}

fn fetch_from(url: &str, path: &Path, asset: &Asset) -> Result<(), String> {
    if let Ok(mut file) = std::fs::File::open(path) {
        let mut hash = Sha256::new();
        if io::copy(&mut file, &mut hash).is_ok() && hex(&hash.finalize()) == asset.sha256 {
            info!("{}: already there", path.display());
            return Ok(());
        }
    }
    info!("downloading {url} ({} MB)", asset.size / 1_000_000);
    let agent = ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(20))
        .timeout_read(Duration::from_secs(30))
        .build();
    let response = agent.get(url).call().map_err(|e| e.to_string())?;
    // One byte more shows that it is too long.
    let mut body = response.into_reader().take(asset.size + 1);
    write_whole(path, |out| {
        let mut hash = Sha256::new();
        let mut size = 0;
        let mut buf = vec![0; 1 << 16];
        loop {
            let n = match body.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
            };
            hash.update(&buf[..n]);
            out.write_all(&buf[..n])?;
            size += n as u64;
        }
        if size != asset.size {
            return Err(io::Error::other("the download has the wrong size"));
        }
        if hex(&hash.finalize()) != asset.sha256 {
            return Err(io::Error::other("the download has the wrong SHA-256"));
        }
        Ok(())
    })?;
    info!("{}: saved", path.display());
    Ok(())
}

pub struct Model(Arc<TypedRunnableModel>);

impl Model {
    pub fn load(path: &Path) -> Result<Self, String> {
        check(path)?;
        let load = || {
            let shape = [1, 3, HEIGHT as usize, WIDTH as usize];
            tract_onnx::onnx()
                .model_for_path(path)?
                .with_input_fact(0, f32::fact(shape).into())?
                .into_optimized()?
                .into_runnable()
        };
        load()
            .map(Self)
            .map_err(|e: TractError| format!("{}: {e:#}", path.display()))
    }

    /// How near each part of `img` is.
    pub fn run(&self, img: &RgbImage) -> Result<Raw, String> {
        let depth = self.infer(img).map_err(|e| format!("the model: {e:#}"))?;
        Raw::from_raw(WIDTH, HEIGHT, depth).ok_or_else(|| "the model: too little output".into())
    }

    fn infer(&self, img: &RgbImage) -> TractResult<Vec<f32>> {
        let small = imageops::resize(img, WIDTH, HEIGHT, FilterType::CatmullRom);
        let shape = (1, 3, HEIGHT as usize, WIDTH as usize);
        let input: Tensor = tract_ndarray::Array4::from_shape_fn(shape, |(_, c, y, x)| {
            let v = small.get_pixel(x as u32, y as u32).0[c] as f32 / 255.0;
            (v - MEAN[c]) / STD[c]
        })
        .into();
        let out = self.0.run(tvec!(input.into()))?;
        Ok(out[0]
            .to_plain_array_view::<f32>()?
            .iter()
            .copied()
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    /// Serve `body` once, and say where.
    fn serve(status: &'static str, body: &'static [u8]) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/model", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let _ = stream.read(&mut [0; 4096]);
            let head = format!(
                "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            stream.write_all(head.as_bytes()).unwrap();
            stream.write_all(body).unwrap();
        });
        url
    }

    #[test]
    fn only_the_right_file_is_kept() {
        let dir = std::env::temp_dir().join(format!("wl-depth-fetch-{}", std::process::id()));
        let path = dir.join("models/m.onnx");
        let asset = Asset {
            size: 5,
            // Of "hello".
            sha256: "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824",
        };
        let fetch = |status, body| fetch_from(&serve(status, body), &path, &asset);
        assert!(fetch("404 Not Found", b"hello").is_err());
        assert!(fetch("200 OK", b"hell").unwrap_err().contains("size"));
        assert!(fetch("200 OK", b"hello!").unwrap_err().contains("size"));
        assert!(fetch("200 OK", b"jello").unwrap_err().contains("SHA-256"));
        assert_eq!(std::fs::read_dir(dir.join("models")).unwrap().count(), 0);
        fetch("200 OK", b"hello").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"hello");
        // There now: nothing is asked for.
        fetch_from("http://127.0.0.1:1/", &path, &asset).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_missing_model_says_what_to_run() {
        let e = check(Path::new("/nonexistent/m.onnx")).unwrap_err();
        assert!(e.contains("wl-depth fetch-model"), "{e}");
    }
}
