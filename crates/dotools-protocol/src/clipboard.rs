use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClipboardKind {
    Text,
    Image,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClipboardEntry {
    pub id: String,
    pub kind: ClipboardKind,
    pub content_hash: String,
    /// Full text for Text entries; optional caption/dimensions for Image entries.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text_content: Option<String>,
    /// Relative path under protected clipboard data dir for Image entries.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_rel_path: Option<String>,
    pub size_bytes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_app: Option<String>,
    pub pinned: bool,
    pub created_at: DateTime<Utc>,
    pub last_used_at: DateTime<Utc>,
}

/// Configurable retention & quota policy (no membership item-count paywall).
/// Disabled by default until explicitly enabled by the user (PRD §7.3).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClipboardPolicy {
    pub enabled: bool,
    pub paused: bool,
    /// Default 30 days; `None` disables age-based eviction.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retention_days: Option<u32>,
    /// Default 1 GiB; pinned items count toward quota and are never auto-deleted.
    pub max_storage_bytes: u64,
    /// Single-item maximum size (default 32 MiB).
    pub max_single_item_bytes: u64,
    /// Minimum free disk bytes required before recording new entries (default 512 MiB).
    pub min_free_disk_bytes: u64,
    /// Excluded application names/bundle IDs (e.g. password managers).
    pub excluded_apps: Vec<String>,
}

// Keep the canonical names as policy entries so existing saved preferences
// gain localized name and bundle identifier matching without being overwritten.
const PASSWORD_MANAGERS: &[(&str, &[&str])] = &[
    (
        "1Password",
        &["com.1password.1password", "com.agilebits.onepassword7"],
    ),
    ("Bitwarden", &["com.bitwarden.desktop"]),
    ("KeePassXC", &["org.keepassxc.keepassxc"]),
    ("Passwords", &["com.apple.Passwords", "密码", "密碼"]),
    (
        "Keychain Access",
        &["com.apple.keychainaccess", "钥匙串访问", "鑰匙圈存取"],
    ),
];

impl ClipboardPolicy {
    /// Match a display name, executable basename or macOS bundle identifier.
    pub fn excludes_app(&self, app: &str) -> bool {
        let base = app
            .rsplit_once('.')
            .filter(|(_, ext)| ext.eq_ignore_ascii_case("exe"))
            .map_or(app, |(name, _)| name);
        let canonical = PASSWORD_MANAGERS
            .iter()
            .find_map(|(name, aliases)| {
                aliases
                    .iter()
                    .any(|alias| alias.eq_ignore_ascii_case(base))
                    .then_some(*name)
            })
            .unwrap_or(base);
        self.excluded_apps.iter().any(|entry| {
            entry.eq_ignore_ascii_case(app)
                || entry.eq_ignore_ascii_case(base)
                || entry.eq_ignore_ascii_case(canonical)
        })
    }
}

impl Default for ClipboardPolicy {
    fn default() -> Self {
        Self {
            enabled: false,
            paused: false,
            retention_days: Some(30),
            max_storage_bytes: 1024 * 1024 * 1024,
            max_single_item_bytes: 32 * 1024 * 1024,
            min_free_disk_bytes: 512 * 1024 * 1024,
            excluded_apps: PASSWORD_MANAGERS
                .iter()
                .map(|(name, _)| (*name).to_owned())
                .collect(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClipboardStats {
    pub total_entries: u64,
    pub pinned_entries: u64,
    pub total_bytes: u64,
    pub pinned_bytes: u64,
    pub quota_paused: bool,
}
