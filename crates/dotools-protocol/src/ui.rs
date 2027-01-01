use crate::plugin::ActionSpec;
use serde::{Deserialize, Serialize};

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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SecondaryAction {
    pub id: String,
    pub title: String,
    #[serde(default)]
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
    pub title: String,
    #[serde(default)]
    pub subtitle: Option<String>,
    /// Disambiguation hint for same-name apps/files (e.g., parent path).
    #[serde(default)]
    pub source_hint: Option<String>,
    #[serde(default)]
    pub icon: Option<String>,
    #[serde(default)]
    pub badge: Option<String>,
    #[serde(default)]
    pub pinned: bool,
    #[serde(default)]
    pub stale: bool,
    pub primary_action: ActionSpec,
    #[serde(default)]
    pub secondary_actions: Vec<SecondaryAction>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pagination {
    pub offset: usize,
    pub limit: usize,
    pub total: usize,
    pub has_more: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum ViewState {
    Loading { message: Option<String> },
    Ready,
    Empty { title: String, subtitle: Option<String> },
    Error { code: String, message: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FormField {
    pub key: String,
    pub label: String,
    pub field_type: String,
    pub value: String,
    #[serde(default)]
    pub placeholder: Option<String>,
    #[serde(default)]
    pub required: bool,
    #[serde(default)]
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
        title: Option<String>,
        state: ViewState,
        items: Vec<SearchItem>,
        pagination: Option<Pagination>,
    },
    Detail {
        title: String,
        body: String,
        metadata: Vec<(String, String)>,
        actions: Vec<SecondaryAction>,
    },
    Form {
        title: String,
        submit_label: String,
        fields: Vec<FormField>,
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
        action_id: Option<String>,
    },
    FormSubmitted {
        plugin_id: String,
        values: std::collections::BTreeMap<String, String>,
    },
    LoadMore {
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
    #[serde(default)]
    pub operation_id: Option<String>,
}
