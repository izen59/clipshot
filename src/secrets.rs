use std::fs;
use std::path::Path;

use anyhow::{Context, Result};
use regex::Regex;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub excluded_apps: Vec<String>,
    pub patterns: Vec<String>,
    pub max_text_bytes: usize,
    pub max_image_bytes: usize,
    pub llama_idle_minutes: u64,
    pub vlm_actions: bool,
    pub vlm_captions: bool,
    pub vlm_caption_all: bool,
    pub vlm_idle_minutes: u64,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            excluded_apps: vec![
                "keepassxc".into(),
                "1password".into(),
                "bitwarden".into(),
                "seahorse".into(),
            ],
            patterns: vec![
                r"(?i)\b(sk-[A-Za-z0-9_-]{16,}|ghp_[A-Za-z0-9]{20,}|AKIA[0-9A-Z]{16})\b".into(),
                r"-----BEGIN [A-Z ]*PRIVATE KEY-----".into(),
                r"eyJ[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}".into(),
                r"(?i)(api[_-]?key|access[_-]?token|secret|password)\s*[:=]\s*\S{8,}".into(),
            ],
            max_text_bytes: 1_048_576,
            max_image_bytes: 33_554_432,
            llama_idle_minutes: 10,
            vlm_actions: true,
            vlm_captions: false,
            vlm_caption_all: false,
            vlm_idle_minutes: 3,
        }
    }
}

pub fn load_config(path: &Path) -> Result<Config> {
    if !path.exists() {
        return Ok(Config::default());
    }
    let raw = fs::read_to_string(path)
        .with_context(|| format!("reading secrets config {}", path.display()))?;
    let config: Config = serde_json::from_str(&raw)
        .with_context(|| format!("parsing secrets config {}", path.display()))?;
    Ok(config)
}

/// Persist runtime settings while preserving the filter configuration. Writes a
/// private temporary file and renames it so a crash cannot leave a partial
/// config.
pub fn save_config(path: &Path, config: &Config) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;

    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("creating config directory {}", parent.display()))?;
        fs::set_permissions(parent, fs::Permissions::from_mode(0o700))
            .with_context(|| format!("securing config directory {}", parent.display()))?;
    }

    let raw = serde_json::to_string_pretty(config).context("serializing config")?;
    let temporary = path.with_extension("json.tmp");
    fs::write(&temporary, raw)
        .with_context(|| format!("writing config {}", temporary.display()))?;
    fs::set_permissions(&temporary, fs::Permissions::from_mode(0o600))
        .with_context(|| format!("securing config {}", temporary.display()))?;
    fs::rename(&temporary, path)
        .with_context(|| format!("installing config {}", path.display()))?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))
        .with_context(|| format!("securing config {}", path.display()))?;
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DropReason {
    ExcludedApp,
    TooLarge,
    Pattern,
    CardNumber,
}

#[derive(Debug)]
pub struct SecretFilter {
    excluded_apps: Vec<String>,
    patterns: Vec<Regex>,
    max_text_bytes: usize,
    max_image_bytes: usize,
}

impl SecretFilter {
    pub fn new(config: &Config) -> Result<Self> {
        let patterns = config
            .patterns
            .iter()
            .map(|pattern| {
                Regex::new(pattern).with_context(|| format!("invalid secret pattern: {pattern}"))
            })
            .collect::<Result<Vec<_>>>()?;

        Ok(Self {
            excluded_apps: config
                .excluded_apps
                .iter()
                .map(|app| app.to_ascii_lowercase())
                .collect(),
            patterns,
            max_text_bytes: config.max_text_bytes,
            max_image_bytes: config.max_image_bytes,
        })
    }

    pub fn max_image_bytes(&self) -> usize {
        self.max_image_bytes
    }

    /// Returns the reason an entry must be dropped, or None if it may be stored.
    /// Callers must never log the text itself.
    pub fn should_drop(&self, text: &str, source_app: Option<&str>) -> Option<DropReason> {
        if let Some(app) = source_app {
            let app = app.to_ascii_lowercase();
            if self
                .excluded_apps
                .iter()
                .any(|excluded| app.contains(excluded))
            {
                return Some(DropReason::ExcludedApp);
            }
        }

        if text.len() > self.max_text_bytes {
            return Some(DropReason::TooLarge);
        }

        if self.patterns.iter().any(|pattern| pattern.is_match(text)) {
            return Some(DropReason::Pattern);
        }

        if contains_card_number(text) {
            return Some(DropReason::CardNumber);
        }

        None
    }
}

fn contains_card_number(text: &str) -> bool {
    let mut digits = String::new();

    // The sentinel forces validation of a number that ends the string.
    for ch in text.chars().chain(std::iter::once('\n')) {
        match ch {
            '0'..='9' => digits.push(ch),
            ' ' | '-' => {}
            _ => {
                if (13..=19).contains(&digits.len()) && luhn(&digits) {
                    return true;
                }
                digits.clear();
            }
        }
    }

    false
}

fn luhn(digits: &str) -> bool {
    let mut sum = 0u32;
    let mut double = false;

    for ch in digits.chars().rev() {
        let Some(mut value) = ch.to_digit(10) else {
            return false;
        };
        if double {
            value *= 2;
            if value > 9 {
                value -= 9;
            }
        }
        sum += value;
        double = !double;
    }

    sum % 10 == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn filter() -> SecretFilter {
        SecretFilter::new(&Config::default()).expect("default patterns compile")
    }

    #[test]
    fn allows_normal_text() {
        assert_eq!(
            filter().should_drop("cargo build --release", Some("org.gnome.Terminal")),
            None
        );
    }

    #[test]
    fn drops_excluded_app_case_insensitively() {
        assert_eq!(
            filter().should_drop("hello", Some("KeePassXC")),
            Some(DropReason::ExcludedApp)
        );
    }

    #[test]
    fn drops_api_keys() {
        assert_eq!(
            filter().should_drop("token sk-abcdefghijklmnop1234", None),
            Some(DropReason::Pattern)
        );
        assert_eq!(
            filter().should_drop("AKIAABCDEFGHIJKLMNOP", None),
            Some(DropReason::Pattern)
        );
    }

    #[test]
    fn drops_pem_and_jwt() {
        assert_eq!(
            filter().should_drop("-----BEGIN OPENSSH PRIVATE KEY-----", None),
            Some(DropReason::Pattern)
        );
        assert_eq!(
            filter().should_drop(
                "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0In0.signature123",
                None
            ),
            Some(DropReason::Pattern)
        );
    }

    #[test]
    fn drops_assignments() {
        assert_eq!(
            filter().should_drop("password: hunter2hunter2", None),
            Some(DropReason::Pattern)
        );
    }

    #[test]
    fn drops_luhn_valid_card() {
        assert_eq!(
            filter().should_drop("4111 1111 1111 1111", None),
            Some(DropReason::CardNumber)
        );
    }

    #[test]
    fn allows_non_luhn_digits() {
        assert_eq!(
            filter().should_drop("order 1234 5678 9012 3456", None),
            None
        );
    }

    #[test]
    fn drops_oversized_text() {
        let config = Config {
            max_text_bytes: 4,
            ..Config::default()
        };
        let filter = SecretFilter::new(&config).unwrap();
        assert_eq!(
            filter.should_drop("12345", None),
            Some(DropReason::TooLarge)
        );
    }

    #[test]
    fn exposes_configured_image_limit() {
        let config = Config {
            max_image_bytes: 1234,
            ..Config::default()
        };
        let filter = SecretFilter::new(&config).unwrap();
        assert_eq!(filter.max_image_bytes(), 1234);
    }

    #[test]
    fn saves_and_loads_idle_minutes_privately() {
        use std::os::unix::fs::PermissionsExt;

        let dir = std::env::temp_dir().join(format!(
            "clipshot-config-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let path = dir.join("config.json");
        let config = Config {
            llama_idle_minutes: 25,
            ..Config::default()
        };

        save_config(&path, &config).unwrap();
        let loaded = load_config(&path).unwrap();
        assert_eq!(loaded.llama_idle_minutes, 25);
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn saves_and_loads_vlm_settings() {
        let dir = std::env::temp_dir().join(format!(
            "clipshot-vlm-config-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let path = dir.join("config.json");
        let config = Config {
            vlm_actions: false,
            vlm_captions: true,
            vlm_caption_all: true,
            vlm_idle_minutes: 4,
            ..Config::default()
        };

        save_config(&path, &config).unwrap();
        let loaded = load_config(&path).unwrap();
        assert!(!loaded.vlm_actions);
        assert!(loaded.vlm_captions);
        assert!(loaded.vlm_caption_all);
        assert_eq!(loaded.vlm_idle_minutes, 4);

        let _ = std::fs::remove_dir_all(dir);
    }
}
