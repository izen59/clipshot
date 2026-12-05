use std::collections::HashSet;
use std::fs;
use std::path::Path;

use anyhow::{Context, Result};
use regex::Regex;
use serde::{Deserialize, Serialize};

const API_KEYS_PATTERN: &str =
    r"(?i)\b(sk-[A-Za-z0-9_-]{16,}|ghp_[A-Za-z0-9]{20,}|AKIA[0-9A-Z]{16})\b";
const PEM_KEYS_PATTERN: &str = r"-----BEGIN [A-Z ]*PRIVATE KEY-----";
const JWTS_PATTERN: &str = r"eyJ[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}";
const PASSWORD_ASSIGNMENTS_PATTERN: &str =
    r"(?i)(api[_-]?key|access[_-]?token|secret|password)\s*[:=]\s*\S{8,}";

/// Built-in patterns from 1.6.x configs. Older files listed these in
/// `patterns`; they are now compiled from the independent switches instead.
const LEGACY_DEFAULT_PATTERNS: [&str; 4] = [
    API_KEYS_PATTERN,
    PEM_KEYS_PATTERN,
    JWTS_PATTERN,
    PASSWORD_ASSIGNMENTS_PATTERN,
];

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub excluded_apps: Vec<String>,
    /// Extra user-supplied regexes. Built-in categories use the flags below.
    pub patterns: Vec<String>,
    pub filter_excluded_apps: bool,
    pub filter_api_keys: bool,
    pub filter_pem_keys: bool,
    pub filter_jwts: bool,
    pub filter_password_assignments: bool,
    pub filter_card_numbers: bool,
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
            patterns: Vec::new(),
            filter_excluded_apps: true,
            filter_api_keys: true,
            filter_pem_keys: true,
            filter_jwts: true,
            filter_password_assignments: true,
            filter_card_numbers: true,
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

/// One independently switchable secret-filter group.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FilterKind {
    ExcludedApps,
    ApiKeys,
    PemKeys,
    Jwts,
    PasswordAssignments,
    CardNumbers,
}

impl FilterKind {
    pub fn is_enabled(self, config: &Config) -> bool {
        match self {
            Self::ExcludedApps => config.filter_excluded_apps,
            Self::ApiKeys => config.filter_api_keys,
            Self::PemKeys => config.filter_pem_keys,
            Self::Jwts => config.filter_jwts,
            Self::PasswordAssignments => config.filter_password_assignments,
            Self::CardNumbers => config.filter_card_numbers,
        }
    }

    pub fn set_enabled(self, config: &mut Config, enabled: bool) {
        match self {
            Self::ExcludedApps => config.filter_excluded_apps = enabled,
            Self::ApiKeys => config.filter_api_keys = enabled,
            Self::PemKeys => config.filter_pem_keys = enabled,
            Self::Jwts => config.filter_jwts = enabled,
            Self::PasswordAssignments => config.filter_password_assignments = enabled,
            Self::CardNumbers => config.filter_card_numbers = enabled,
        }
    }
}

/// Trim, drop empty entries, and deduplicate excluded application names by
/// their case-insensitive form while preserving the first spelling.
pub fn normalize_excluded_apps(apps: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut seen = HashSet::new();
    apps.into_iter()
        .map(|app| app.trim().to_owned())
        .filter(|app| !app.is_empty())
        .filter(|app| seen.insert(app.to_ascii_lowercase()))
        .collect()
}

pub fn load_config(path: &Path) -> Result<Config> {
    if !path.exists() {
        return Ok(Config::default());
    }
    let raw = fs::read_to_string(path)
        .with_context(|| format!("reading secrets config {}", path.display()))?;
    let mut config: Config = serde_json::from_str(&raw)
        .with_context(|| format!("parsing secrets config {}", path.display()))?;
    // Older configs carried the built-in regexes in `patterns`. Drop those
    // entries; the built-ins now follow the independent switches.
    config
        .patterns
        .retain(|pattern| !LEGACY_DEFAULT_PATTERNS.contains(&pattern.as_str()));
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
    excluded_apps_enabled: bool,
    excluded_apps: Vec<String>,
    /// Extra user-supplied patterns; always applied.
    custom_patterns: Vec<Regex>,
    /// Enabled built-in category patterns.
    secret_patterns: Vec<Regex>,
    filter_card_numbers: bool,
    max_text_bytes: usize,
    max_image_bytes: usize,
}

impl SecretFilter {
    pub fn new(config: &Config) -> Result<Self> {
        let custom_patterns = config
            .patterns
            .iter()
            .map(|pattern| {
                Regex::new(pattern).with_context(|| format!("invalid secret pattern: {pattern}"))
            })
            .collect::<Result<Vec<_>>>()?;

        let mut secret_patterns = Vec::new();
        for (enabled, pattern, label) in [
            (config.filter_api_keys, API_KEYS_PATTERN, "API keys"),
            (config.filter_pem_keys, PEM_KEYS_PATTERN, "PEM keys"),
            (config.filter_jwts, JWTS_PATTERN, "JWTs"),
            (
                config.filter_password_assignments,
                PASSWORD_ASSIGNMENTS_PATTERN,
                "password assignments",
            ),
        ] {
            if enabled {
                secret_patterns.push(
                    Regex::new(pattern)
                        .with_context(|| format!("compiling built-in {label} pattern"))?,
                );
            }
        }

        Ok(Self {
            excluded_apps_enabled: config.filter_excluded_apps,
            excluded_apps: config
                .excluded_apps
                .iter()
                .map(|app| app.to_ascii_lowercase())
                .collect(),
            custom_patterns,
            secret_patterns,
            filter_card_numbers: config.filter_card_numbers,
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
        if self.excluded_apps_enabled {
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
        }

        if text.len() > self.max_text_bytes {
            return Some(DropReason::TooLarge);
        }

        if self
            .custom_patterns
            .iter()
            .chain(&self.secret_patterns)
            .any(|pattern| pattern.is_match(text))
        {
            return Some(DropReason::Pattern);
        }

        if self.filter_card_numbers && contains_card_number(text) {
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
    fn filters_can_be_disabled_independently() {
        let config = Config {
            filter_api_keys: false,
            filter_card_numbers: true,
            ..Config::default()
        };
        let filter = SecretFilter::new(&config).unwrap();
        assert_eq!(
            filter.should_drop("token sk-abcdefghijklmnop1234", None),
            None
        );
        assert_eq!(
            filter.should_drop("4111 1111 1111 1111", None),
            Some(DropReason::CardNumber)
        );

        let config = Config {
            filter_card_numbers: false,
            filter_api_keys: true,
            ..Config::default()
        };
        let filter = SecretFilter::new(&config).unwrap();
        assert_eq!(filter.should_drop("4111 1111 1111 1111", None), None);
        assert_eq!(
            filter.should_drop("token sk-abcdefghijklmnop1234", None),
            Some(DropReason::Pattern)
        );
    }

    #[test]
    fn excluded_apps_can_be_disabled() {
        let config = Config {
            filter_excluded_apps: false,
            ..Config::default()
        };
        let filter = SecretFilter::new(&config).unwrap();
        assert_eq!(filter.should_drop("hello", Some("KeePassXC")), None);
    }

    #[test]
    fn filter_kind_updates_config() {
        let mut config = Config::default();
        assert!(FilterKind::Jwts.is_enabled(&config));
        FilterKind::Jwts.set_enabled(&mut config, false);
        assert!(!FilterKind::Jwts.is_enabled(&config));
        assert!(FilterKind::ApiKeys.is_enabled(&config));
    }

    #[test]
    fn legacy_default_patterns_are_removed_but_custom_ones_survive() {
        let dir = std::env::temp_dir().join(format!(
            "clipshot-config-migration-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.json");
        let raw = serde_json::json!({
            "patterns": [
                API_KEYS_PATTERN,
                PEM_KEYS_PATTERN,
                r"my-custom-secret",
            ],
            "filter_api_keys": false,
        });
        std::fs::write(&path, serde_json::to_string(&raw).unwrap()).unwrap();

        let config = load_config(&path).unwrap();
        assert_eq!(config.patterns, vec!["my-custom-secret".to_owned()]);
        assert!(!config.filter_api_keys);
        assert!(config.filter_card_numbers);

        let _ = std::fs::remove_dir_all(dir);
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
