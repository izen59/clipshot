//! Pure image-preview geometry and encoding helpers.
//!
//! Kept out of `ui.rs` so the crop mapping and PNG/format handling can be
//! tested without GTK.

use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CropRect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

pub fn fit_zoom(viewport_w: f64, viewport_h: f64, image_w: u32, image_h: u32) -> f64 {
    if image_w == 0 || image_h == 0 || viewport_w <= 1.0 || viewport_h <= 1.0 {
        return 1.0;
    }
    let scale = (viewport_w / image_w as f64).min(viewport_h / image_h as f64);
    scale.clamp(0.02, 1.0)
}

/// Convert a selection in display coordinates (picture size = image × zoom)
/// back to source pixels.
pub fn source_crop_rect(
    display: (f64, f64, f64, f64),
    zoom: f64,
    image_w: u32,
    image_h: u32,
) -> Option<CropRect> {
    if zoom <= 0.0 || image_w == 0 || image_h == 0 {
        return None;
    }
    let x = (display.0 / zoom)
        .floor()
        .clamp(0.0, image_w.saturating_sub(1) as f64) as u32;
    let y = (display.1 / zoom)
        .floor()
        .clamp(0.0, image_h.saturating_sub(1) as f64) as u32;
    let width = (display.2 / zoom).round().max(1.0) as u32;
    let height = (display.3 / zoom).round().max(1.0) as u32;
    let width = width.min(image_w - x);
    let height = height.min(image_h - y);
    if width == 0 || height == 0 {
        None
    } else {
        Some(CropRect {
            x,
            y,
            width,
            height,
        })
    }
}

pub fn encode_png(path: &Path, crop: Option<CropRect>) -> Result<Vec<u8>, String> {
    let bytes = std::fs::read(path).map_err(|error| error.to_string())?;
    let image = image::load_from_memory(&bytes).map_err(|error| error.to_string())?;
    let image = match crop {
        Some(crop) => image.crop_imm(crop.x, crop.y, crop.width, crop.height),
        None => image,
    };
    let mut output = Vec::new();
    image
        .write_to(
            &mut std::io::Cursor::new(&mut output),
            image::ImageFormat::Png,
        )
        .map_err(|error| error.to_string())?;
    Ok(output)
}

pub fn save_image_file(
    path: &Path,
    crop: Option<CropRect>,
    destination: &Path,
) -> Result<(), String> {
    let bytes = std::fs::read(path).map_err(|error| error.to_string())?;
    let image = image::load_from_memory(&bytes).map_err(|error| error.to_string())?;
    let image = match crop {
        Some(crop) => image.crop_imm(crop.x, crop.y, crop.width, crop.height),
        None => image,
    };
    let format = image::ImageFormat::from_path(destination).unwrap_or(image::ImageFormat::Png);
    if format == image::ImageFormat::Jpeg {
        image
            .to_rgb8()
            .save_with_format(destination, format)
            .map_err(|error| error.to_string())
    } else {
        image
            .save_with_format(destination, format)
            .map_err(|error| error.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "clipshot-image-edit-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn fit_zoom_caps_and_handles_small_images() {
        assert!((fit_zoom(1000.0, 1000.0, 2000, 1000) - 0.5).abs() < 1e-6);
        assert!((fit_zoom(1000.0, 1000.0, 100, 100) - 1.0).abs() < 1e-6);
        assert!((fit_zoom(0.0, 0.0, 100, 100) - 1.0).abs() < 1e-6);
    }

    #[test]
    fn maps_display_selection_back_to_source_pixels() {
        let crop = source_crop_rect((100.0, 50.0, 200.0, 100.0), 2.0, 1000, 800).unwrap();
        assert_eq!(
            crop,
            CropRect {
                x: 50,
                y: 25,
                width: 100,
                height: 50
            }
        );
    }

    #[test]
    fn clamps_selection_to_image_edges() {
        let crop = source_crop_rect((90.0, 90.0, 100.0, 100.0), 1.0, 100, 100).unwrap();
        assert_eq!(
            crop,
            CropRect {
                x: 90,
                y: 90,
                width: 10,
                height: 10
            }
        );
        assert!(source_crop_rect((0.0, 0.0, 10.0, 10.0), 0.0, 100, 100).is_none());
    }

    #[test]
    fn encodes_a_cropped_png_and_saves_it() {
        let dir = temp_dir("encode");
        let source = dir.join("source.png");
        let output = dir.join("crop.png");
        image::RgbImage::from_pixel(20, 10, image::Rgb([200, 40, 40]))
            .save(&source)
            .unwrap();

        let png = encode_png(
            &source,
            Some(CropRect {
                x: 2,
                y: 3,
                width: 6,
                height: 4,
            }),
        )
        .unwrap();
        let decoded = image::load_from_memory(&png).unwrap();
        assert_eq!((decoded.width(), decoded.height()), (6, 4));

        let full = encode_png(&source, None).unwrap();
        let full = image::load_from_memory(&full).unwrap();
        assert_eq!((full.width(), full.height()), (20, 10));

        save_image_file(
            &source,
            Some(CropRect {
                x: 2,
                y: 3,
                width: 6,
                height: 4,
            }),
            &output,
        )
        .unwrap();
        let saved = image::open(&output).unwrap();
        assert_eq!((saved.width(), saved.height()), (6, 4));

        let _ = std::fs::remove_dir_all(dir);
    }
}
