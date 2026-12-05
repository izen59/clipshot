use std::env;
use std::fs;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

/// All filesystem locations used by clipshot. Kept in one place so tests and
/// the doctor command can reason about them without duplicating XDG logic.
#[derive(Debug, Clone)]
pub struct Paths {
    pub data_dir: PathBuf,
    pub config_dir: PathBuf,
    pub cache_dir: PathBuf,
    pub runtime_dir: PathBuf,
    pub model_dir: PathBuf,
    pub db_path: PathBuf,
    pub config_path: PathBuf,
}

impl Paths {
    pub fn from_env() -> Result<Self> {
        let home = env::var_os("HOME").context("HOME is not set")?;
        let home = PathBuf::from(home);

        let data_dir = xdg("XDG_DATA_HOME", &home, ".local/share").join("clipshot");
        let config_dir = xdg("XDG_CONFIG_HOME", &home, ".config").join("clipshot");
        let cache_dir = xdg("XDG_CACHE_HOME", &home, ".cache").join("clipshot");
        let runtime_dir = env::var_os("XDG_RUNTIME_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| data_dir.clone())
            .join("clipshot");

        let model_dir = env::var_os("CLIPSHOT_MODEL_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| data_dir.join("models"));

        let db_path = data_dir.join("clip.db");
        let config_path = config_dir.join("config.json");

        Ok(Self {
            data_dir,
            config_dir,
            cache_dir,
            runtime_dir,
            model_dir,
            db_path,
            config_path,
        })
    }

    /// Create private directories. Safe to call repeatedly.
    pub fn ensure(&self) -> Result<()> {
        let images_dir = self.images_dir();
        for dir in [
            &self.data_dir,
            &self.config_dir,
            &self.cache_dir,
            &self.runtime_dir,
            &images_dir,
        ] {
            fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(dir)
                .with_context(|| format!("creating {}", dir.display()))?;
            // Enforce privacy even if the directory already existed.
            fs::set_permissions(dir, fs::Permissions::from_mode(0o700))
                .with_context(|| format!("securing {}", dir.display()))?;
        }

        // Models may live in a shared, read-only override; create the directory
        // but only tighten permissions when it is inside our private data dir.
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&self.model_dir)
            .with_context(|| format!("creating {}", self.model_dir.display()))?;
        if self.model_dir.starts_with(&self.data_dir) {
            fs::set_permissions(&self.model_dir, fs::Permissions::from_mode(0o700))
                .with_context(|| format!("securing {}", self.model_dir.display()))?;
        }

        // A crash during an image write can leave a partial temporary file
        // that is not referenced by any row. Remove only clipshot's own
        // `<64 hex>.<ext>.tmp` names; leave unrelated user files alone.
        if let Ok(entries) = fs::read_dir(self.images_dir()) {
            for entry in entries.flatten() {
                let path = entry.path();
                if managed_temp_image(&path) {
                    let _ = fs::remove_file(path);
                }
            }
        }
        Ok(())
    }

    pub fn ocr_det(&self) -> PathBuf {
        self.model_dir.join("ocr/det.onnx")
    }

    pub fn ocr_rec(&self) -> PathBuf {
        self.model_dir.join("ocr/rec.onnx")
    }

    pub fn ocr_dict(&self) -> PathBuf {
        self.model_dir.join("ocr/ppocrv6_dict.txt")
    }

    pub fn embedder(&self) -> PathBuf {
        self.model_dir.join("embed/embeddinggemma-2-Q8_0.gguf")
    }

    pub fn embedder_mmproj(&self) -> PathBuf {
        self.model_dir
            .join("embed/mmproj-embeddinggemma-2-Q8_0.gguf")
    }

    pub fn vlm(&self) -> PathBuf {
        self.model_dir.join("vlm/VisionPsy2-850M-q5_k_m-imat.gguf")
    }

    pub fn vlm_mmproj(&self) -> PathBuf {
        self.model_dir.join("vlm/mmproj-VisionPsy2-850M-q8.gguf")
    }

    pub fn llama_wrapper(&self) -> PathBuf {
        self.data_dir.join("bin/llama-server")
    }

    /// Manager-owned copies of clipboard images. The database never holds the
    /// bytes; this directory is the canonical full-resolution store.
    pub fn images_dir(&self) -> PathBuf {
        self.data_dir.join("images")
    }

    pub fn screenshots_dir(&self) -> PathBuf {
        let pictures = env::var_os("XDG_PICTURES_DIR")
            .map(PathBuf::from)
            .or_else(|| env::var_os("HOME").map(|home| PathBuf::from(home).join("Pictures")))
            .unwrap_or_else(|| self.data_dir.join("screenshots"));
        pictures.join("clipshot")
    }
}

fn xdg(variable: &str, home: &Path, fallback: &str) -> PathBuf {
    env::var_os(variable)
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(fallback))
}

fn managed_temp_image(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
        return false;
    };
    let Some(base) = name.strip_suffix(".tmp") else {
        return false;
    };
    let base = Path::new(base);
    let Some(stem) = base.file_stem().and_then(|stem| stem.to_str()) else {
        return false;
    };
    stem.len() == 64
        && stem.bytes().all(|byte| byte.is_ascii_hexdigit())
        && matches!(
            base.extension().and_then(|extension| extension.to_str()),
            Some("png" | "jpg" | "jpeg" | "webp" | "bmp")
        )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn ensure_creates_private_dirs_and_cleans_temp_images() {
        let root = env::temp_dir().join(format!(
            "clipshot-paths-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let paths = Paths {
            data_dir: root.join("data"),
            config_dir: root.join("config"),
            cache_dir: root.join("cache"),
            runtime_dir: root.join("runtime"),
            model_dir: root.join("models"),
            db_path: root.join("data/clip.db"),
            config_path: root.join("config/config.json"),
        };

        let images = paths.images_dir();
        fs::create_dir_all(&images).unwrap();
        let managed_temp = format!("{}.png.tmp", "a".repeat(64));
        fs::write(images.join(&managed_temp), b"partial").unwrap();
        fs::write(images.join("user-notes.tmp"), b"keep").unwrap();

        paths.ensure().unwrap();
        assert!(!images.join(&managed_temp).exists());
        assert!(images.join("user-notes.tmp").exists());
        let _ = fs::remove_file(images.join("user-notes.tmp"));
        for dir in [
            &paths.data_dir,
            &paths.config_dir,
            &paths.cache_dir,
            &paths.runtime_dir,
            &paths.model_dir,
            &images,
        ] {
            let mode = fs::metadata(dir).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o700, "{}", dir.display());
        }

        let _ = fs::remove_dir_all(root);
    }
}
