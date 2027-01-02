//! A global shortcut binds a reviewed catalog identity, never a serialized action.
use super::*;
use dotools_protocol::{ItemId, sha256_hex};
use serde::{Deserialize, Serialize};

const ITEM_HOTKEYS: &str = "launcher.item-hotkeys";

/// Local settings metadata. Execution always resolves a new catalog snapshot.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ItemHotkey {
    /// Stable catalog key.
    pub id: ItemId,
    /// Human-readable label, for conflict messages only.
    pub title: String,
    /// Native keyboard combination.
    pub key: String,
    fingerprint: String,
}

impl ItemHotkey {
    /// Capture the exact target shown to the user, without persisting plugin actions.
    pub fn for_item(item: &SearchItem) -> Option<Self> {
        // Dynamic destinations cannot be previewed by the native launcher.
        // A key binding must not claim success for a target it cannot run.
        if item.stale
            || item
                .shortcut_label
                .as_ref()
                .is_some_and(|label| label.sends_query && label.destination.is_none())
        {
            return None;
        }
        let id = match (&item.kind, &item.target) {
            (ItemKind::Application, ItemTarget::Application { app_id, path }) => {
                format!("app:{app_id}:{path}")
            }
            (ItemKind::Shortcut, ItemTarget::Plugin { plugin_id })
                if item.launch_manifest_digest.is_some() =>
            {
                format!("plugin:{plugin_id}")
            }
            _ => return None,
        };
        let bytes = serde_json::to_vec(&(
            &item.target,
            &item.launch_manifest_digest,
            &item.launch_preview,
        ))
        .ok()?;
        Some(Self {
            id: ItemId::new(id),
            title: item.title.clone(),
            key: String::new(),
            fingerprint: sha256_hex(&bytes),
        })
    }
}

impl AppService {
    /// Settings uses the live catalog. Files, dynamic results and retired pins are excluded.
    pub fn item_hotkey_candidates_ui(&self, query: &str) -> DomainResult<Vec<SearchItem>> {
        self.search_filtered(query, 12, false, |kind| {
            matches!(kind, ItemKind::Application | ItemKind::Shortcut)
        })
    }

    /// Read local global key bindings. No registrations are created here.
    pub fn item_hotkeys_ui(&self) -> DomainResult<Vec<ItemHotkey>> {
        let Some(raw) = self.storage.get_host_setting(ITEM_HOTKEYS)? else {
            return Ok(Vec::new());
        };
        serde_json::from_str(&raw)
            .map_err(|_| DomainError::new(ErrorCode::StorageError, "invalid item hotkey settings"))
    }

    /// Replace the registered hotkey list in one host setting write.
    pub fn set_item_hotkeys_ui(&self, keys: &[ItemHotkey]) -> DomainResult<()> {
        let raw = serde_json::to_string(keys)
            .map_err(|_| DomainError::new(ErrorCode::Internal, "cannot encode hotkey settings"))?;
        self.storage.set_host_setting(ITEM_HOTKEYS, &raw)
    }

    /// Reject files, stale pins, disabled shortcuts, and new actions under old IDs.
    pub fn resolve_item_hotkey_ui(&self, binding: &ItemHotkey) -> DomainResult<SearchItem> {
        self.search_index
            .read()
            .map_err(|_| DomainError::new(ErrorCode::Internal, "search index unavailable"))?
            .registered_item(&binding.id)
            .filter(|item| {
                ItemHotkey::for_item(item).is_some_and(|current| {
                    current.id == binding.id && current.fingerprint == binding.fingerprint
                })
            })
            .ok_or_else(|| {
                DomainError::new(
                    ErrorCode::RevisionConflict,
                    "Hotkey target missing or changed. Review it before rebinding.",
                )
            })
    }
}
