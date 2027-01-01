use crate::ui::{ItemId, ItemKind};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

/// Recorded only for actions explicitly and successfully launched via DoTools (PRD §7.2).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryEntry {
    pub item_id: ItemId,
    pub kind: ItemKind,
    pub title: String,
    #[serde(default)]
    pub subtitle: Option<String>,
    pub target: String,
    pub use_count: u64,
    pub last_used_at: DateTime<Utc>,
    pub stale: bool,
}

/// Pinned items are stored independently from Recent History.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PinnedItem {
    pub item_id: ItemId,
    pub kind: ItemKind,
    pub title: String,
    #[serde(default)]
    pub subtitle: Option<String>,
    pub target: String,
    pub sort_order: i64,
    pub pinned_at: DateTime<Utc>,
}
