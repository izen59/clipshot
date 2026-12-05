use std::fs;
use std::sync::{Mutex, OnceLock};

use anyhow::{anyhow, bail, Context, Result};
use image::{imageops::FilterType, RgbImage};
use ort::session::Session;
use ort::value::Tensor;

use crate::paths::Paths;

/// Measured defaults for the target machine. See docs/PLATFORM.md.
/// Small regions use 800; large windows/screens use more detector resolution.
const DET_LONG_SIDE_SMALL: f32 = 800.0;
const DET_LONG_SIDE_MEDIUM: f32 = 1280.0;
const DET_LONG_SIDE_LARGE: f32 = 1600.0;
pub const REC_HEIGHT: u32 = 48;
pub const REC_MIN_WIDTH: u32 = 320;
/// PP-OCRv6's deployment config allows dynamic widths up to 3200. A long line
/// compressed to 960 px loses whole characters; 3200 keeps small UI text legible.
pub const REC_MAX_WIDTH: u32 = 3200;
pub const REC_CLASSES: usize = 18_710; // 18,708 dictionary entries + blank + space

const DET_THRESHOLD: f32 = 0.2;
const BOX_MEAN_THRESHOLD: f32 = 0.3;
const UNCLIP_RATIO: f32 = 1.4;
const MIN_COMPONENT_AREA: usize = 8;
const MIN_BOX_WIDTH: u32 = 6;
const MIN_BOX_HEIGHT: u32 = 6;
const MIN_REC_CONFIDENCE: f32 = 0.5;
const MAX_BOXES: usize = 128;

static OCR: OnceLock<Mutex<Option<Ocr>>> = OnceLock::new();

#[derive(Debug, Clone)]
pub struct OcrStatus {
    pub det: std::path::PathBuf,
    pub rec: std::path::PathBuf,
    pub dict: std::path::PathBuf,
    pub ready: bool,
}

pub fn status(paths: &Paths) -> OcrStatus {
    let det = paths.ocr_det();
    let rec = paths.ocr_rec();
    let dict = paths.ocr_dict();
    let ready = det.is_file() && rec.is_file() && dict.is_file();

    OcrStatus {
        det,
        rec,
        dict,
        ready,
    }
}

/// Recognize text in a PNG/JPEG/WebP image. Models are loaded once per process.
pub fn recognize(paths: &Paths, bytes: &[u8]) -> Result<String> {
    let image = image::load_from_memory(bytes)
        .context("decoding capture")?
        .to_rgb8();
    recognize_image(paths, image)
}

/// Recognize text in an already decoded RGB image. Callers that also need a
/// thumbnail can decode once and reuse the pixels.
pub fn recognize_image(paths: &Paths, image: RgbImage) -> Result<String> {
    let model_paths = paths.clone();
    let cell = OCR.get_or_init(|| {
        let loaded = Ocr::load(&model_paths)
            .map_err(|error| eprintln!("clipshot: OCR models unavailable: {error}"))
            .ok();
        Mutex::new(loaded)
    });

    let mut guard = cell
        .lock()
        .map_err(|_| anyhow::anyhow!("OCR mutex poisoned"))?;
    let Some(ocr) = guard.as_mut() else {
        bail!("OCR models unavailable");
    };

    ocr.recognize_rgb(image)
}

struct Ocr {
    _environment: ort::environment::Environment,
    det: Session,
    rec: Session,
    dict: Vec<String>,
}

impl Ocr {
    fn load(paths: &Paths) -> Result<Self> {
        ensure_ort_dylib_path();
        let environment = ort::init()
            .build()
            .context("initializing ONNX Runtime (is ORT_DYLIB_PATH correct?)")?;

        let mut det_builder = Session::builder(&environment)
            .map_err(|error| anyhow!("creating detector session: {error}"))?;
        det_builder = det_builder
            .with_intra_threads(4)
            .map_err(|error| anyhow!("configuring detector threads: {error}"))?;
        let det = det_builder
            .commit_from_file(paths.ocr_det())
            .map_err(|error| anyhow!("loading {}: {error}", paths.ocr_det().display()))?;

        let mut rec_builder = Session::builder(&environment)
            .map_err(|error| anyhow!("creating recognizer session: {error}"))?;
        rec_builder = rec_builder
            .with_intra_threads(4)
            .map_err(|error| anyhow!("configuring recognizer threads: {error}"))?;
        let rec = rec_builder
            .commit_from_file(paths.ocr_rec())
            .map_err(|error| anyhow!("loading {}: {error}", paths.ocr_rec().display()))?;

        let raw = fs::read_to_string(paths.ocr_dict())
            .with_context(|| format!("reading {}", paths.ocr_dict().display()))?;
        let dict: Vec<String> = raw.lines().map(str::to_owned).collect();
        if dict.len() < 1000 {
            bail!("OCR dictionary looks wrong ({} entries)", dict.len());
        }

        Ok(Self {
            _environment: environment,
            det,
            rec,
            dict,
        })
    }

    fn recognize_rgb(&mut self, image: RgbImage) -> Result<String> {
        let (input, resized_w, resized_h, scale_x, scale_y) = det_input(&image);
        let boxes = {
            let tensor =
                Tensor::from_array(([1usize, 3, resized_h, resized_w], input.into_boxed_slice()))
                    .map_err(|error| anyhow!("detector input: {error}"))?;
            let outputs = self
                .det
                .run(ort::inputs![tensor])
                .map_err(|error| anyhow!("detector inference: {error}"))?;
            let (shape, probability) = outputs[0]
                .try_extract_tensor::<f32>()
                .map_err(|error| anyhow!("detector output: {error}"))?;

            if shape.len() != 4 {
                bail!("unexpected detector output rank {}", shape.len());
            }
            let out_h = shape[2] as usize;
            let out_w = shape[3] as usize;
            let plane = out_w
                .checked_mul(out_h)
                .context("detector output size overflow")?;
            if plane == 0 || probability.len() < plane {
                bail!(
                    "detector output has {} values for a {out_w}x{out_h} map",
                    probability.len()
                );
            }
            find_boxes(
                probability,
                out_w,
                out_h,
                image.width(),
                image.height(),
                scale_x,
                scale_y,
            )
        };

        let mut lines = Vec::new();
        for rect in boxes {
            let crop = image::imageops::crop_imm(&image, rect.x, rect.y, rect.width, rect.height)
                .to_image();
            if let Some(line) = self.recognize_line(crop)? {
                lines.push(line);
            }
        }

        Ok(lines.join("\n"))
    }

    fn recognize_line(&mut self, crop: RgbImage) -> Result<Option<String>> {
        let (width, height) = crop.dimensions();
        if height == 0 || width == 0 {
            return Ok(None);
        }

        let target_w = rec_target_width(width, height);
        let resized = image::imageops::resize(&crop, target_w, REC_HEIGHT, FilterType::Triangle);
        let input = rec_input(&resized, target_w);

        let tensor = Tensor::from_array((
            [1usize, 3, REC_HEIGHT as usize, target_w as usize],
            input.into_boxed_slice(),
        ))
        .map_err(|error| anyhow!("recognizer input: {error}"))?;
        let outputs = self
            .rec
            .run(ort::inputs![tensor])
            .map_err(|error| anyhow!("recognizer inference: {error}"))?;
        let (shape, logits) = outputs[0]
            .try_extract_tensor::<f32>()
            .map_err(|error| anyhow!("recognizer output: {error}"))?;

        if shape.len() != 3 {
            bail!("unexpected recognizer output rank {}", shape.len());
        }
        let steps = shape[1] as usize;
        let classes = shape[2] as usize;
        if classes != self.dict.len() + 2 {
            bail!(
                "recognizer classes {classes} do not match dictionary {}",
                self.dict.len()
            );
        }
        let total = steps
            .checked_mul(classes)
            .context("recognizer output size overflow")?;
        if steps == 0 || logits.len() < total {
            bail!(
                "recognizer output has {} values for {steps} steps of {classes}",
                logits.len()
            );
        }

        let mut text = String::new();
        let mut previous = 0usize;
        let mut confidence_sum = 0.0f32;
        let mut confidence_count = 0usize;

        for step in 0..steps {
            let row = &logits[step * classes..(step + 1) * classes];
            let mut best = 0usize;
            let mut best_score = f32::NEG_INFINITY;
            for (index, score) in row.iter().enumerate() {
                if *score > best_score {
                    best_score = *score;
                    best = index;
                }
            }

            if best != previous && best != 0 {
                if best <= self.dict.len() {
                    text.push_str(&self.dict[best - 1]);
                } else {
                    text.push(' ');
                }

                // PaddleOCR exports can be softmax probabilities or raw logits.
                // Use the row sum to tell them apart; only apply softmax to logits.
                let row_sum: f32 = row.iter().sum();
                let probability = if (row_sum - 1.0).abs() < 0.25 {
                    best_score
                } else {
                    let exp_sum: f32 = row.iter().map(|score| (score - best_score).exp()).sum();
                    if exp_sum.is_finite() && exp_sum > 0.0 {
                        1.0 / exp_sum
                    } else {
                        0.0
                    }
                };
                confidence_sum += probability;
                confidence_count += 1;
            }
            previous = best;
        }

        let trimmed = text.trim().to_owned();
        if trimmed.is_empty() || confidence_count == 0 {
            return Ok(None);
        }
        // Single glyphs are almost always UI chrome/icons, not useful text.
        if trimmed.chars().filter(|ch| ch.is_alphanumeric()).count() < 2 {
            return Ok(None);
        }
        if confidence_sum / (confidence_count as f32) < MIN_REC_CONFIDENCE {
            return Ok(None);
        }
        Ok(Some(trimmed))
    }
}

/// Width the recognizer crop is resized to. Preserve the aspect ratio but never
/// let a long line fall below the model's usable resolution: 960 px squashed a
/// 1024 px line enough to drop characters.
fn rec_target_width(width: u32, height: u32) -> u32 {
    if width == 0 || height == 0 {
        return REC_MIN_WIDTH;
    }
    let natural = (REC_HEIGHT as f32 * width as f32 / height as f32).round() as u32;
    natural.clamp(REC_MIN_WIDTH, REC_MAX_WIDTH)
}

#[derive(Debug, Clone, Copy)]
struct Rect {
    x: u32,
    y: u32,
    width: u32,
    height: u32,
}

pub fn ensure_ort_dylib_path() {
    if std::env::var_os("ORT_DYLIB_PATH").is_some() {
        return;
    }

    for candidate in [
        "/usr/lib/x86_64-linux-gnu/libonnxruntime.so.1.23",
        "/usr/lib/libonnxruntime.so",
    ] {
        if std::path::Path::new(candidate).is_file() {
            std::env::set_var("ORT_DYLIB_PATH", candidate);
            return;
        }
    }
}

fn det_input(image: &RgbImage) -> (Vec<f32>, usize, usize, f32, f32) {
    let (width, height) = image.dimensions();
    let long_side = width.max(height).max(1) as f32;
    let target = if long_side >= 2000.0 {
        DET_LONG_SIDE_LARGE
    } else if long_side >= 1200.0 {
        DET_LONG_SIDE_MEDIUM
    } else {
        DET_LONG_SIDE_SMALL
    };
    let scale = (target / long_side).max(0.01);
    let resized_w = ((width as f32 * scale).round() as u32).div_ceil(32).max(1) * 32;
    let resized_h = ((height as f32 * scale).round() as u32).div_ceil(32).max(1) * 32;

    let resized = image::imageops::resize(image, resized_w, resized_h, FilterType::Triangle);
    let plane = resized_w as usize * resized_h as usize;
    let mut data = vec![0.0f32; plane * 3];

    for y in 0..resized_h as usize {
        for x in 0..resized_w as usize {
            let pixel = resized.get_pixel(x as u32, y as u32);
            let index = y * resized_w as usize + x;
            data[index] = (pixel[0] as f32 / 255.0 - 0.485) / 0.229;
            data[plane + index] = (pixel[1] as f32 / 255.0 - 0.456) / 0.224;
            data[plane * 2 + index] = (pixel[2] as f32 / 255.0 - 0.406) / 0.225;
        }
    }

    let scale_x = width as f32 / resized_w as f32;
    let scale_y = height as f32 / resized_h as f32;
    (
        data,
        resized_w as usize,
        resized_h as usize,
        scale_x,
        scale_y,
    )
}

fn rec_input(image: &RgbImage, width: u32) -> Vec<f32> {
    let plane = width as usize * REC_HEIGHT as usize;
    let mut data = vec![0.0f32; plane * 3];

    for y in 0..REC_HEIGHT as usize {
        for x in 0..width as usize {
            let pixel = image.get_pixel(x as u32, y as u32);
            let index = y * width as usize + x;
            data[index] = pixel[0] as f32 / 127.5 - 1.0;
            data[plane + index] = pixel[1] as f32 / 127.5 - 1.0;
            data[plane * 2 + index] = pixel[2] as f32 / 127.5 - 1.0;
        }
    }

    data
}

fn find_boxes(
    probability: &[f32],
    out_w: usize,
    out_h: usize,
    origin_w: u32,
    origin_h: u32,
    scale_x: f32,
    scale_y: f32,
) -> Vec<Rect> {
    let mut visited = vec![false; out_w * out_h];
    let mut boxes = Vec::new();
    let mut stack = Vec::new();

    for start in 0..out_w * out_h {
        if visited[start] || probability[start] <= DET_THRESHOLD {
            continue;
        }

        visited[start] = true;
        stack.clear();
        stack.push(start);

        let mut min_x = out_w;
        let mut min_y = out_h;
        let mut max_x = 0usize;
        let mut max_y = 0usize;
        let mut sum = 0.0f32;
        let mut count = 0usize;

        while let Some(index) = stack.pop() {
            let x = index % out_w;
            let y = index / out_w;
            min_x = min_x.min(x);
            min_y = min_y.min(y);
            max_x = max_x.max(x);
            max_y = max_y.max(y);
            sum += probability[index];
            count += 1;

            for dy in -1i32..=1 {
                for dx in -1i32..=1 {
                    if dx == 0 && dy == 0 {
                        continue;
                    }
                    let nx = x as i32 + dx;
                    let ny = y as i32 + dy;
                    if nx < 0 || ny < 0 || nx >= out_w as i32 || ny >= out_h as i32 {
                        continue;
                    }
                    let neighbour = ny as usize * out_w + nx as usize;
                    if !visited[neighbour] && probability[neighbour] > DET_THRESHOLD {
                        visited[neighbour] = true;
                        stack.push(neighbour);
                    }
                }
            }
        }

        if count < MIN_COMPONENT_AREA {
            continue;
        }
        let mean = sum / count as f32;
        if mean < BOX_MEAN_THRESHOLD {
            continue;
        }

        let box_w = (max_x - min_x + 1) as f32;
        let box_h = (max_y - min_y + 1) as f32;
        if box_w < 3.0 || box_h < 3.0 {
            continue;
        }

        let center_x = min_x as f32 + box_w / 2.0;
        let center_y = min_y as f32 + box_h / 2.0;
        let expanded_w = box_w * UNCLIP_RATIO;
        let expanded_h = box_h * UNCLIP_RATIO;

        let x = ((center_x - expanded_w / 2.0) * scale_x).floor().max(0.0);
        let y = ((center_y - expanded_h / 2.0) * scale_y).floor().max(0.0);
        let width = (expanded_w * scale_x).ceil();
        let height = (expanded_h * scale_y).ceil();

        let x = x as u32;
        let y = y as u32;
        let width = width as u32;
        let height = height as u32;
        let width = width.min(origin_w.saturating_sub(x));
        let height = height.min(origin_h.saturating_sub(y));

        if width < MIN_BOX_WIDTH || height < MIN_BOX_HEIGHT {
            continue;
        }

        boxes.push(Rect {
            x,
            y,
            width,
            height,
        });
    }

    boxes.sort_by(|a, b| a.y.cmp(&b.y).then_with(|| a.x.cmp(&b.x)));
    boxes.truncate(MAX_BOXES);
    boxes
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wide_small_text_keeps_recognition_resolution() {
        // A 1024 px line of 13 px text has a ~12 px detector crop. The old
        // 960 px cap compressed it 4x and lost characters.
        assert_eq!(rec_target_width(1024, 12), REC_MAX_WIDTH);
        assert_eq!(rec_target_width(1024, 32), 1536);
        assert_eq!(rec_target_width(100, 20), 320);
        assert_eq!(rec_target_width(0, 12), REC_MIN_WIDTH);
        assert_eq!(rec_target_width(1024, 0), REC_MIN_WIDTH);
    }
}
