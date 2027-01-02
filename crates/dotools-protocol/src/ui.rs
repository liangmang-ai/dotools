use crate::plugin::ActionSpec;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Stable identifier for any item shown in launcher results (prevents list jump on async updates).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ItemId(pub String);

impl ItemId {
    pub fn new(id: impl Into<String>) -> Self {
        Self(id.into())
    }
}

/// Monotonically increasing query identifier used to discard stale async search results.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct QueryId(pub u64);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ItemKind {
    Application,
    File,
    Directory,
    Shortcut,
    Workflow,
    Plugin,
    Clipboard,
    Reminder,
    Calculator,
    BuiltinCommand,
}

/// Structured target reference shared across search results, recent history, and pinned items.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "target_kind", rename_all = "snake_case")]
pub enum ItemTarget {
    Application { app_id: String, path: String },
    File { path: String },
    Directory { path: String },
    Plugin { plugin_id: String },
    Url { url: String },
    Builtin { command_id: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SecondaryAction {
    pub id: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shortcut_hint: Option<String>,
    pub action: ActionSpec,
    #[serde(default)]
    pub destructive: bool,
}

/// Unified search/list item rendered natively by GPUI.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchItem {
    pub id: ItemId,
    pub kind: ItemKind,
    pub target: ItemTarget,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subtitle: Option<String>,
    /// Local-only label for native search, never exported to IPC.
    #[serde(skip)]
    pub shortcut_label: Option<crate::ShortcutLabel>,
    /// Local-only target shown before launching an AI shortcut. Never send
    /// paths, arguments or protocol payloads to clients in a search response.
    #[serde(skip)]
    pub launch_preview: Option<String>,
    /// Content hash of the indexed manifest. Bound locally to the displayed row,
    /// never accepted from a client or restored from serialized history.
    #[serde(skip)]
    pub launch_manifest_digest: Option<String>,
    /// Disambiguation hint for same-name apps/files (e.g., parent path).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_hint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub badge: Option<String>,
    #[serde(default)]
    pub pinned: bool,
    #[serde(default)]
    pub stale: bool,
    pub primary_action: ActionSpec,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub secondary_actions: Vec<SecondaryAction>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pagination {
    pub query_id: QueryId,
    pub offset: usize,
    pub limit: usize,
    pub total: usize,
    pub has_more: bool,
}

/// Incremental async search batch emitted to the UI; stale `query_id` batches are discarded.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchBatch {
    pub query_id: QueryId,
    pub items: Vec<SearchItem>,
    pub is_final: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pagination: Option<Pagination>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum ViewState {
    Loading {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        message: Option<String>,
    },
    Ready,
    Empty {
        title: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        subtitle: Option<String>,
    },
    Error {
        code: String,
        message: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FormField {
    pub key: String,
    pub label: String,
    pub field_type: String,
    pub value: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub placeholder: Option<String>,
    #[serde(default)]
    pub required: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FormValidationError {
    pub field_key: String,
    pub message: String,
}

/// Host-rendered declarative UI view specs (M1 subset: ListView, FormView, DetailView, ActionsPanel).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "view", rename_all = "snake_case")]
pub enum ViewSpec {
    List {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        title: Option<String>,
        state: ViewState,
        items: Vec<SearchItem>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pagination: Option<Pagination>,
    },
    Detail {
        title: String,
        body: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        metadata: Vec<(String, String)>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        actions: Vec<SecondaryAction>,
    },
    Form {
        title: String,
        submit_label: String,
        fields: Vec<FormField>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        errors: Vec<FormValidationError>,
    },
    ActionsPanel {
        target_item_id: ItemId,
        actions: Vec<SecondaryAction>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum UiEvent {
    QueryChanged {
        query_id: QueryId,
        text: String,
    },
    QueryCancelled {
        query_id: QueryId,
    },
    ItemActivated {
        item_id: ItemId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        action_id: Option<String>,
    },
    PluginInvoked {
        plugin_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        input: Option<String>,
    },
    FormSubmitted {
        plugin_id: String,
        values: BTreeMap<String, String>,
    },
    LoadMore {
        query_id: QueryId,
        offset: usize,
        limit: usize,
    },
}

/// Distinct execution outcome including explicit `OutcomeUnknown` (never blindly retry irreversible steps).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExecutionOutcome {
    Succeeded,
    Failed,
    Cancelled,
    HandoverRequired,
    OutcomeUnknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActionExecutionResult {
    pub outcome: ExecutionOutcome,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operation_id: Option<String>,
}
