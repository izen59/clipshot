use std::path::PathBuf;

use crate::paths::Paths;

/// OCR tuning defaults, measured on the target machine (Ryzen 5 5600G, 4 threads):
/// det 800 long side ~76 ms; rec 320/640/960 width ~7/15/25 ms per line.
pub const DET_LONG_SIDE: u32 = 800;
pub const REC_HEIGHT: u32 = 48;
pub const REC_MIN_WIDTH: u32 = 320;
pub const REC_MAX_WIDTH: u32 = 960;
pub const REC_CLASSES: usize = 18_710; // 18,708 dictionary entries + blank + space

#[derive(Debug, Clone)]
pub struct OcrStatus {
    pub det: PathBuf,
    pub rec: PathBuf,
    pub dict: PathBuf,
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

pub fn missing(paths: &Paths) -> Vec<PathBuf> {
    [paths.ocr_det(), paths.ocr_rec(), paths.ocr_dict()]
        .into_iter()
        .filter(|path| !path.is_file())
        .collect()
}
