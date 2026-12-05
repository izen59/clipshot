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

pub struct ClipboardImage {
    pub bytes: Vec<u8>,
    pub mime: &'static str,
}

/// Bytes and MIME to put on the clipboard for a full image or crop. A full
/// supported image is passed through unchanged so its SHA-256 matches the
/// stored row and the manager dedupes it; crops are encoded as PNG.
pub fn clipboard_image(path: &Path, crop: Option<CropRect>) -> Result<ClipboardImage, String> {
    if crop.is_some() {
        return Ok(ClipboardImage {
            bytes: encode_png(path, crop)?,
            mime: "image/png",
        });
    }
    let bytes = std::fs::read(path).map_err(|error| error.to_string())?;
    let (bytes, mime) = match image::guess_format(&bytes) {
        Ok(image::ImageFormat::Png) => (bytes, "image/png"),
        Ok(image::ImageFormat::Jpeg) => (bytes, "image/jpeg"),
        Ok(image::ImageFormat::WebP) => (bytes, "image/webp"),
        Ok(image::ImageFormat::Bmp) => (bytes, "image/bmp"),
        _ => (encode_png(path, None)?, "image/png"),
    };
    Ok(ClipboardImage { bytes, mime })
}

/// Convert encoded image bytes to PNG (used as a fallback for an older
/// extension that only accepts `SetClipboardImage` as PNG).
pub fn png_from_memory(bytes: &[u8]) -> Result<Vec<u8>, String> {
    let image = image::load_from_memory(bytes).map_err(|error| error.to_string())?;
    let mut output = Vec::new();
    image
        .write_to(
            &mut std::io::Cursor::new(&mut output),
            image::ImageFormat::Png,
        )
        .map_err(|error| error.to_string())?;
    Ok(output)
}

pub fn encode_png(path: &Path, crop: Option<CropRect>) -> Result<Vec<u8>, String> {
    let bytes = std::fs::read(path).map_err(|error| error.to_string())?;
    // A full PNG copy can go straight to the clipboard without a decode/encode
    // round trip. Crops and other formats still take the lossless PNG path.
    if crop.is_none() && image::guess_format(&bytes).ok() == Some(image::ImageFormat::Png) {
        return Ok(bytes);
    }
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

/// Read the image dimensions without decoding the full pixel buffer.
pub fn dimensions_from_memory(bytes: &[u8]) -> Option<(u32, u32)> {
    image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .ok()?
        .into_dimensions()
        .ok()
}

/// Keep Save As on a format clipshot can actually encode. A missing or unknown
/// extension becomes `.png` instead of writing PNG bytes into, say, `x.txt`.
pub fn normalize_save_path(path: &Path) -> std::path::PathBuf {
    let supported = matches!(
        image::ImageFormat::from_path(path).ok(),
        Some(
            image::ImageFormat::Png
                | image::ImageFormat::Jpeg
                | image::ImageFormat::WebP
                | image::ImageFormat::Bmp
        )
    );
    if supported {
        path.to_path_buf()
    } else {
        path.with_extension("png")
    }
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
    fn save_paths_get_a_supported_extension() {
        use std::path::Path;

        assert_eq!(
            normalize_save_path(Path::new("/tmp/shot.png")),
            Path::new("/tmp/shot.png")
        );
        assert_eq!(
            normalize_save_path(Path::new("/tmp/shot.JPG")),
            Path::new("/tmp/shot.JPG")
        );
        assert_eq!(
            normalize_save_path(Path::new("/tmp/shot")),
            Path::new("/tmp/shot.png")
        );
        assert_eq!(
            normalize_save_path(Path::new("/tmp/shot.txt")),
            Path::new("/tmp/shot.png")
        );
        assert_eq!(
            normalize_save_path(Path::new("/tmp/shot.gif")),
            Path::new("/tmp/shot.png")
        );
    }

    #[test]
    fn full_copy_preserves_original_bytes() {
        let dir = temp_dir("clipboard-bytes");
        let source = dir.join("photo.jpg");
        image::RgbImage::from_pixel(24, 12, image::Rgb([20, 90, 180]))
            .save_with_format(&source, image::ImageFormat::Jpeg)
            .unwrap();
        let original = std::fs::read(&source).unwrap();

        let copied = clipboard_image(&source, None).unwrap();
        assert_eq!(copied.mime, "image/jpeg");
        assert_eq!(
            copied.bytes, original,
            "a full JPEG copy must keep the exact bytes for SHA dedupe"
        );

        let cropped = clipboard_image(
            &source,
            Some(CropRect {
                x: 2,
                y: 2,
                width: 8,
                height: 6,
            }),
        )
        .unwrap();
        assert_eq!(cropped.mime, "image/png");
        let decoded = image::load_from_memory(&cropped.bytes).unwrap();
        assert_eq!((decoded.width(), decoded.height()), (8, 6));

        let png = png_from_memory(&original).unwrap();
        let decoded = image::load_from_memory(&png).unwrap();
        assert_eq!((decoded.width(), decoded.height()), (24, 12));

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn encodes_a_cropped_png_and_saves_it() {
        let dir = temp_dir("encode");
        let source = dir.join("source.png");
        let output = dir.join("crop.png");
        image::RgbImage::from_pixel(20, 10, image::Rgb([200, 40, 40]))
            .save(&source)
            .unwrap();
        assert_eq!(
            dimensions_from_memory(&std::fs::read(&source).unwrap()),
            Some((20, 10))
        );
        assert_eq!(dimensions_from_memory(b"not an image"), None);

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
        assert_eq!(full, std::fs::read(&source).unwrap());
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
