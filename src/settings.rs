use std::path::{Path, PathBuf};

use anyhow::Result;

use crate::db::{Db, DbStats};
use crate::infer::{self, ServerStatus};
use crate::paths::Paths;
use crate::secrets::{Config, FilterKind};

#[derive(Debug, Clone)]
pub struct DbSnapshot {
    pub stats: DbStats,
    pub path: String,
    pub db_bytes: u64,
    pub image_files: usize,
    pub image_bytes: u64,
    pub missing_image_files: usize,
}

#[derive(Debug, Clone)]
pub struct LlamaSnapshot {
    pub binary: Option<String>,
    pub embedder: String,
    pub embedder_ready: bool,
    pub mmproj: String,
    pub mmproj_ready: bool,
    pub log_path: String,
    pub server: ServerStatus,
}

#[derive(Debug, Clone)]
pub struct VlmSnapshot {
    pub binary: Option<String>,
    pub model: String,
    pub model_ready: bool,
    pub mmproj: String,
    pub mmproj_ready: bool,
    pub log_path: String,
    pub server: ServerStatus,
    pub idle_minutes: u64,
    pub actions: bool,
    pub captions: bool,
    pub caption_all: bool,
    pub caption_count: i64,
    pub image_count: i64,
}

#[derive(Debug, Clone)]
pub struct PrivacySnapshot {
    pub excluded_apps: Vec<String>,
    pub excluded_apps_enabled: bool,
    pub api_keys_enabled: bool,
    pub pem_keys_enabled: bool,
    pub jwts_enabled: bool,
    pub password_assignments_enabled: bool,
    pub card_numbers_enabled: bool,
}

impl PrivacySnapshot {
    pub fn from_config(config: &Config) -> Self {
        Self {
            excluded_apps: config.excluded_apps.clone(),
            excluded_apps_enabled: config.filter_excluded_apps,
            api_keys_enabled: config.filter_api_keys,
            pem_keys_enabled: config.filter_pem_keys,
            jwts_enabled: config.filter_jwts,
            password_assignments_enabled: config.filter_password_assignments,
            card_numbers_enabled: config.filter_card_numbers,
        }
    }

    pub fn is_enabled(&self, kind: FilterKind) -> bool {
        match kind {
            FilterKind::ExcludedApps => self.excluded_apps_enabled,
            FilterKind::ApiKeys => self.api_keys_enabled,
            FilterKind::PemKeys => self.pem_keys_enabled,
            FilterKind::Jwts => self.jwts_enabled,
            FilterKind::PasswordAssignments => self.password_assignments_enabled,
            FilterKind::CardNumbers => self.card_numbers_enabled,
        }
    }
}

#[derive(Debug, Clone)]
pub struct SettingsSnapshot {
    pub db: DbSnapshot,
    pub llama: LlamaSnapshot,
    pub vlm: VlmSnapshot,
    pub privacy: PrivacySnapshot,
    pub idle_minutes: u64,
}

#[derive(Debug, Clone)]
pub struct HealthReport {
    pub ok: bool,
    pub summary: String,
}

#[derive(Debug, Clone)]
pub struct HotkeyBinding {
    pub name: String,
    pub accelerators: Vec<String>,
}

pub fn snapshot(
    db: &Db,
    paths: &Paths,
    server: ServerStatus,
    idle_minutes: u64,
    vlm: VlmSnapshot,
) -> Result<SettingsSnapshot> {
    let stats = db.stats()?;
    let (image_files, image_bytes, missing_image_files) = image_store_stats(db, paths)?;
    let llama_status = infer::status(paths);
    let config = crate::secrets::load_config(&paths.config_path)?;

    Ok(SettingsSnapshot {
        db: DbSnapshot {
            stats,
            path: paths.db_path.display().to_string(),
            db_bytes: file_len(&paths.db_path)
                + file_len(&sidecar(&paths.db_path, "-wal"))
                + file_len(&sidecar(&paths.db_path, "-shm")),
            image_files,
            image_bytes,
            missing_image_files,
        },
        llama: LlamaSnapshot {
            binary: llama_status.binary.map(|path| path.display().to_string()),
            embedder: llama_status.embedder.display().to_string(),
            embedder_ready: llama_status.ready,
            mmproj: llama_status.mmproj.display().to_string(),
            mmproj_ready: llama_status.image_ready,
            log_path: paths.data_dir.join("llama-embed.log").display().to_string(),
            server,
        },
        vlm,
        privacy: PrivacySnapshot::from_config(&config),
        idle_minutes,
    })
}

pub fn check(db: &Db, paths: &Paths) -> Result<HealthReport> {
    let quick = db.quick_check()?;
    let quick_ok = quick.iter().all(|line| line == "ok");
    let foreign_keys = db.foreign_key_issue_count()?;
    let bad_vectors = db.bad_vector_count()?;
    let (_, _, missing_images) = image_store_stats(db, paths)?;

    let mut issues = Vec::new();
    if !quick_ok {
        issues.push(format!("quick_check: {}", quick.join("; ")));
    }
    if foreign_keys > 0 {
        issues.push(format!("{foreign_keys} foreign-key issue(s)"));
    }
    if bad_vectors > 0 {
        issues.push(format!("{bad_vectors} malformed vector(s)"));
    }
    if missing_images > 0 {
        issues.push(format!("{missing_images} missing image file(s)"));
    }

    let ok = issues.is_empty();
    let summary = if ok {
        "Healthy · quick_check ok · 0 foreign-key issues · 0 malformed vectors · 0 missing image files"
            .to_owned()
    } else {
        format!("Issues: {}", issues.join(" · "))
    };

    Ok(HealthReport { ok, summary })
}

fn image_store_stats(db: &Db, paths: &Paths) -> Result<(usize, u64, usize)> {
    let mut files = 0usize;
    let mut bytes = 0u64;
    if let Ok(entries) = std::fs::read_dir(paths.images_dir()) {
        for entry in entries.flatten() {
            let Ok(metadata) = entry.metadata() else {
                continue;
            };
            if metadata.is_file() {
                files += 1;
                bytes = bytes.saturating_add(metadata.len());
            }
        }
    }

    let missing = db
        .image_rows()?
        .iter()
        .filter(|row| {
            row.path
                .as_deref()
                .map(|path| !Path::new(path).is_file())
                .unwrap_or(true)
        })
        .count();

    Ok((files, bytes, missing))
}

fn file_len(path: &Path) -> u64 {
    std::fs::metadata(path)
        .map(|metadata| metadata.len())
        .unwrap_or(0)
}

fn sidecar(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(suffix);
    PathBuf::from(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn health_reports_ok_for_empty_database() {
        let db = Db::open_in_memory().unwrap();
        let paths = test_paths();
        let report = check(&db, &paths).unwrap();
        assert!(report.ok, "{}", report.summary);
        assert!(report.summary.contains("quick_check ok"));
    }

    #[test]
    fn health_reports_missing_image_files() {
        let db = Db::open_in_memory().unwrap();
        let paths = test_paths();
        db.insert_image(
            "missing",
            Some(b"thumb"),
            None,
            None,
            Some("/definitely/missing/clipshot.png"),
        )
        .unwrap();
        let report = check(&db, &paths).unwrap();
        assert!(!report.ok);
        assert!(report.summary.contains("missing image file"));
    }

    fn test_paths() -> Paths {
        let root = std::env::temp_dir().join(format!(
            "clipshot-settings-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        Paths {
            data_dir: root.join("data"),
            config_dir: root.join("config"),
            cache_dir: root.join("cache"),
            runtime_dir: root.join("runtime"),
            model_dir: root.join("models"),
            db_path: root.join("data/clip.db"),
            config_path: root.join("config/config.json"),
        }
    }
}
