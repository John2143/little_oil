//! OCR for market-watch frames, on the pure-Rust [ocrs] engine.
//!
//! The ocrs models (~12 MB) are downloaded on first use into
//! `$XDG_CACHE_HOME/little_oil/ocrs/` (`%LOCALAPPDATA%` on Windows) and
//! checked against pinned SHA-256 hashes. The upstream URLs come from ocrs'
//! `examples/download-models.sh`, which notes they are not guaranteed to stay
//! up: if a download fails, put the two files in that directory by hand.
//!
//! Each frame is read twice (see [`super::parse`] for why). The plain pass
//! reads the whole region, upscaled by `ocr_scale`. Its headings locate the
//! tooltip, and the second pass reads only that crop, upscaled one step more,
//! inverted and thresholded so the cream-on-brown text becomes black on white
//! (thresholding the whole panel turns the background art into noise). Word
//! boxes of both passes are mapped back to frame pixels.

use super::parse::{FrameText, Line, Word};
use crate::screenshot::ScreenshotData;
use anyhow::{Context, bail};
use ocrs::{ImageSource, OcrEngine, OcrEngineParams, TextItem};
use rten::Model;
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

/// Reads the text of a captured frame. The capture loop takes this trait so
/// tests can feed canned text without the OCR models.
pub(crate) trait Reader {
    fn read(&self, frame: &ScreenshotData) -> anyhow::Result<FrameText>;
}

const MODELS: [(&str, &str, &str); 2] = [
    (
        "text-detection.onnx",
        "https://ocrs-models.s3-accelerate.amazonaws.com/text-detection.onnx",
        "a917b23dbd9524b465df7e922641b3ff2981623df4ded5a0234004ef2fee7cfe",
    ),
    (
        "text-recognition.onnx",
        "https://ocrs-models.s3-accelerate.amazonaws.com/text-recognition.onnx",
        "86c145c2edb96c8caed5b1ebb8f44d706408922211451c309c625157dd6061c5",
    ),
];

/// Where the models are cached.
pub(crate) fn model_dir() -> anyhow::Result<PathBuf> {
    dirs::cache_dir()
        .map(|d| d.join("little_oil").join("ocrs"))
        .ok_or_else(|| anyhow::anyhow!("no cache directory — set XDG_CACHE_HOME or HOME"))
}

fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// Return the path of a verified model file, downloading it if missing or
/// corrupt.
fn ensure_model(dir: &Path, name: &str, url: &str, sha256: &str) -> anyhow::Result<PathBuf> {
    let path = dir.join(name);
    if let Ok(bytes) = std::fs::read(&path) {
        if sha256_hex(&bytes) == sha256 {
            return Ok(path);
        }
        tracing::warn!(path = %path.display(), "cached OCR model has the wrong hash, downloading again");
    }
    std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    tracing::info!(%url, "downloading OCR model");
    let bytes = ureq::get(url)
        .call()
        .and_then(|mut resp| resp.body_mut().with_config().limit(64 << 20).read_to_vec())
        .map_err(|e| {
            anyhow::anyhow!(
                "downloading the OCR model {name} failed: {e}. Download it from {url} \
                 and save it as {}",
                path.display()
            )
        })?;
    let got = sha256_hex(&bytes);
    if got != sha256 {
        bail!("downloaded {name} has SHA-256 {got}, expected {sha256}");
    }
    let tmp = path.with_extension("part");
    std::fs::write(&tmp, &bytes).with_context(|| format!("writing {}", tmp.display()))?;
    std::fs::rename(&tmp, &path).with_context(|| format!("saving {}", path.display()))?;
    Ok(path)
}

/// The OCR engine plus the preprocessing settings.
pub(crate) struct OcrReader {
    engine: OcrEngine,
    scale: u32,
    threshold: u8,
}

impl OcrReader {
    /// Load (downloading on first use) the models. `scale` is the upscale
    /// factor before OCR; `threshold` the cut-off of the inverted pass.
    pub(crate) fn load(scale: u32, threshold: u8) -> anyhow::Result<Self> {
        let dir = model_dir()?;
        let mut models = Vec::with_capacity(2);
        for (name, url, sha) in MODELS {
            let path = ensure_model(&dir, name, url, sha)?;
            models.push(
                Model::load_file(&path)
                    .with_context(|| format!("loading OCR model {}", path.display()))?,
            );
        }
        let recognition = models.pop();
        let detection = models.pop();
        let engine = OcrEngine::new(OcrEngineParams {
            detection_model: detection,
            recognition_model: recognition,
            ..Default::default()
        })
        .context("starting the OCR engine")?;
        Ok(Self {
            engine,
            scale: scale.clamp(1, 4),
            threshold,
        })
    }

    /// OCR `rgb`, which is a crop at `offset` of the frame upscaled by
    /// `scale`; boxes come back in frame pixels.
    fn ocr(
        &self,
        rgb: &image::RgbImage,
        scale: u32,
        offset: (i32, i32),
    ) -> anyhow::Result<Vec<Line>> {
        let input = self
            .engine
            .prepare_input(ImageSource::from_bytes(rgb.as_raw(), rgb.dimensions())?)?;
        let words = self.engine.detect_words(&input)?;
        let lines = self.engine.find_text_lines(&input, &words);
        let texts = self.engine.recognize_text(&input, &lines)?;
        let s = scale as f32;
        let to_frame = |v: f32| (v / s).round() as i32;
        Ok(texts
            .into_iter()
            .flatten()
            .map(|line| Line {
                text: line.to_string(),
                words: line
                    .words()
                    .map(|w| {
                        let r = w.bounding_rect();
                        Word {
                            text: w.to_string(),
                            x: to_frame(r.left() as f32) + offset.0,
                            y: to_frame(r.top() as f32) + offset.1,
                            w: to_frame(r.width() as f32).max(1),
                            h: to_frame(r.height() as f32).max(1),
                        }
                    })
                    .collect(),
            })
            .filter(|l| !l.words.is_empty())
            .collect())
    }
}

impl Reader for OcrReader {
    fn read(&self, frame: &ScreenshotData) -> anyhow::Result<FrameText> {
        let rgb = to_rgb(frame);
        let plain = self.ocr(&upscale(&rgb, self.scale), self.scale, (0, 0))?;
        let (x, y, w, h) = super::parse::tooltip_box(&plain)
            .and_then(|b| clamp_box(b, rgb.dimensions()))
            .unwrap_or((0, 0, rgb.width(), rgb.height()));
        let crop = image::imageops::crop_imm(&rgb, x, y, w, h).to_image();
        let crop_scale = (self.scale + 1).min(4);
        let binarized = binarize(&upscale(&crop, crop_scale), self.threshold);
        Ok(FrameText {
            plain,
            binarized: self.ocr(&binarized, crop_scale, (x as i32, y as i32))?,
        })
    }
}

/// Clip `(x, y, w, h)` to an image of `size`; `None` if nothing is left.
fn clamp_box((x, y, w, h): (i32, i32, i32, i32), size: (u32, u32)) -> Option<(u32, u32, u32, u32)> {
    let x0 = x.clamp(0, size.0 as i32);
    let y0 = y.clamp(0, size.1 as i32);
    let x1 = (x + w).clamp(0, size.0 as i32);
    let y1 = (y + h).clamp(0, size.1 as i32);
    (x1 > x0 && y1 > y0).then(|| (x0 as u32, y0 as u32, (x1 - x0) as u32, (y1 - y0) as u32))
}

fn to_rgb(frame: &ScreenshotData) -> image::RgbImage {
    image::RgbImage::from_fn(frame.width as u32, frame.height as u32, |x, y| {
        let i = (y as usize * frame.width + x as usize) * 4;
        image::Rgb([frame.pixels[i], frame.pixels[i + 1], frame.pixels[i + 2]])
    })
}

fn upscale(img: &image::RgbImage, scale: u32) -> image::RgbImage {
    if scale <= 1 {
        return img.clone();
    }
    image::imageops::resize(
        img,
        img.width() * scale,
        img.height() * scale,
        image::imageops::FilterType::CatmullRom,
    )
}

/// Luminance, contrast-stretched and inverted, then cut at `threshold`:
/// light tooltip text becomes black on white.
pub(crate) fn binarize(img: &image::RgbImage, threshold: u8) -> image::RgbImage {
    let mut out = img.clone();
    for p in out.pixels_mut() {
        let l = 0.299 * p[0] as f32 + 0.587 * p[1] as f32 + 0.114 * p[2] as f32;
        let inverted = 255.0 - ((l - 40.0) * 2.2).clamp(0.0, 255.0);
        let v = if inverted < threshold as f32 { 0 } else { 255 };
        *p = image::Rgb([v, v, v]);
    }
    out
}

/// Load a PNG/JPEG as a frame (for `market-watch read`).
pub(crate) fn load_frame(path: &Path) -> anyhow::Result<ScreenshotData> {
    let img = image::open(path)
        .with_context(|| format!("opening {}", path.display()))?
        .into_rgba8();
    Ok(ScreenshotData {
        width: img.width() as usize,
        height: img.height() as usize,
        pixels: img.into_raw(),
        origin: (0, 0),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn binarize_turns_light_text_black_and_dark_background_white() {
        let img = image::RgbImage::from_fn(2, 1, |x, _| {
            if x == 0 {
                image::Rgb([230, 215, 180]) // cream text
            } else {
                image::Rgb([40, 32, 25]) // brown background
            }
        });
        let out = binarize(&img, 140);
        assert_eq!(out.get_pixel(0, 0).0, [0, 0, 0]);
        assert_eq!(out.get_pixel(1, 0).0, [255, 255, 255]);
    }

    #[test]
    fn boxes_are_clipped_to_the_image() {
        assert_eq!(clamp_box((-4, -4, 20, 20), (10, 10)), Some((0, 0, 10, 10)));
        assert_eq!(clamp_box((5, 5, 2, 2), (10, 10)), Some((5, 5, 2, 2)));
        assert_eq!(clamp_box((20, 20, 5, 5), (10, 10)), None);
    }

    #[test]
    fn frames_convert_to_rgb_without_alpha() {
        let frame = ScreenshotData {
            width: 1,
            height: 1,
            pixels: vec![1, 2, 3, 255],
            origin: (0, 0),
        };
        assert_eq!(to_rgb(&frame).get_pixel(0, 0).0, [1, 2, 3]);
    }

    #[test]
    fn cached_models_with_the_right_hash_are_reused_without_downloading() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("m.onnx"), b"model").unwrap();
        let sha = sha256_hex(b"model");
        // The URL is unroutable: reaching the network would fail the test.
        let path = ensure_model(dir.path(), "m.onnx", "http://127.0.0.1:9/none", &sha).unwrap();
        assert_eq!(path, dir.path().join("m.onnx"));
    }
}
