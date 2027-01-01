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

impl Default for ClipboardPolicy {
    fn default() -> Self {
        Self {
            enabled: false,
            paused: false,
            retention_days: Some(30),
            max_storage_bytes: 1024 * 1024 * 1024,
            max_single_item_bytes: 32 * 1024 * 1024,
            min_free_disk_bytes: 512 * 1024 * 1024,
            excluded_apps: vec![
                "1Password".into(),
                "Bitwarden".into(),
                "KeePassXC".into(),
                "Passwords".into(),
                "Keychain Access".into(),
            ],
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
