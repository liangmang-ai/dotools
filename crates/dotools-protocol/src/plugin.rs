use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub const CURRENT_SCHEMA_VERSION: u32 = 1;
pub const CURRENT_API_VERSION: u32 = 1;

/// Supported operating system platforms.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlatformTarget {
    Macos,
    Windows,
}

impl PlatformTarget {
    pub fn current() -> Option<Self> {
        #[cfg(target_os = "macos")]
        {
            Some(Self::Macos)
        }
        #[cfg(target_os = "windows")]
        {
            Some(Self::Windows)
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        {
            None
        }
    }
}

/// Three-tier plugin runtime semantics (never named after config carrier format).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PluginRuntime {
    /// L1: Restricted declarative actions & workflows (M1 primary runtime).
    Declarative,
    /// L2: Isolated out-of-process QuickJS-NG sandbox (M2).
    Js,
    /// L3: High-trust local executable via JSON-RPC stdio (M3, disabled by default).
    Stdio,
}

/// User-facing concept classification sharing the same underlying manifest contract.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PluginKind {
    Shortcut,
    Workflow,
    Plugin,
}

/// Trigger rules matching launcher queries, clipboard events, or hotkeys.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum TriggerSpec {
    Keyword {
        keywords: Vec<String>,
    },
    Prefix {
        keywords: Vec<String>,
        #[serde(default)]
        placeholder: Option<String>,
    },
    Regex {
        pattern: String,
    },
    Clipboard {
        content_types: Vec<String>,
    },
    Hotkey {
        accelerator: String,
    },
}

/// Fine-grained capability permission declarations.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Permission {
    OpenUrl {
        #[serde(default)]
        schemes: Vec<String>,
    },
    OpenPath {
        #[serde(default)]
        allowed_roots: Vec<String>,
    },
    LaunchApp {
        #[serde(default)]
        allowed_apps: Vec<String>,
    },
    Notify,
    ClipboardRead,
    ClipboardWrite,
    Http {
        allowed_domains: Vec<String>,
    },
    FsRead {
        allowed_roots: Vec<String>,
    },
    FsWrite {
        allowed_roots: Vec<String>,
    },
    WindowInspect,
    GuiAutomation {
        target_ids: Vec<String>,
    },
    ShellExec,
    LocalProgram,
}

impl Permission {
    /// Returns true if this permission requires explicit user approval before activation.
    pub fn is_high_risk(&self) -> bool {
        match self {
            Self::OpenUrl { schemes } => {
                if schemes.is_empty() {
                    false
                } else {
                    schemes
                        .iter()
                        .any(|s| !matches!(s.to_ascii_lowercase().as_str(), "https" | "http"))
                }
            }
            Self::Notify | Self::ClipboardWrite | Self::WindowInspect => false,
            Self::OpenPath { .. }
            | Self::LaunchApp { .. }
            | Self::ClipboardRead
            | Self::Http { .. }
            | Self::FsRead { .. }
            | Self::FsWrite { .. }
            | Self::GuiAutomation { .. }
            | Self::ShellExec
            | Self::LocalProgram => true,
        }
    }
}

/// Restricted L1 declarative action primitives.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum ActionSpec {
    OpenUrl {
        url: String,
    },
    OpenPath {
        path: String,
    },
    LaunchApp {
        app_id: String,
        #[serde(default)]
        args: Vec<String>,
        #[serde(default)]
        if_running: IfRunningPolicy,
    },
    SearchTemplate {
        url_template: String,
        #[serde(default)]
        encode_query: Option<bool>,
    },
    Delay {
        duration_ms: u64,
    },
    WaitWindow {
        app_or_title: String,
        timeout_ms: u64,
    },
    Notify {
        title: String,
        body: String,
    },
    ClipboardSet {
        text: String,
    },
    PromptHandover {
        message: String,
    },
    /// Reserved for M2/M3 bound target interactions (cannot carry raw coordinates).
    InvokeTarget {
        target_id: String,
        action: String,
    },
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IfRunningPolicy {
    #[default]
    Focus,
    Skip,
    LaunchNew,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StepErrorPolicy {
    #[default]
    Stop,
    Skip,
    Retry { max_attempts: u8 },
    Handover,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkflowStep {
    pub id: String,
    #[serde(default)]
    pub name: Option<String>,
    pub action: ActionSpec,
    #[serde(default)]
    pub timeout_ms: Option<u64>,
    #[serde(default)]
    pub on_error: StepErrorPolicy,
    /// Irreversible actions must never be blindly retried.
    #[serde(default)]
    pub irreversible: bool,
    /// Optional condition evaluating a simple named variable equality check.
    #[serde(default)]
    pub when_platform: Option<PlatformTarget>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConcurrencyPolicy {
    Reject,
    Queue,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkflowSpec {
    pub steps: Vec<WorkflowStep>,
    #[serde(default)]
    pub max_duration_ms: Option<u64>,
    #[serde(default = "default_concurrency")]
    pub concurrency: ConcurrencyPolicy,
}

fn default_concurrency() -> ConcurrencyPolicy {
    ConcurrencyPolicy::Reject
}

/// Declarative preference field rendered natively by the host.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PreferenceSpec {
    pub key: String,
    pub label: String,
    #[serde(rename = "type")]
    pub field_type: PreferenceType,
    #[serde(default)]
    pub required: bool,
    #[serde(default)]
    pub options: Vec<String>,
    #[serde(default)]
    pub default: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PreferenceType {
    Text,
    Secret,
    Select,
    Boolean,
    Path,
}

/// Shareable logical target declaration (M2/M3 Target Picker layer 1; device binding stays local).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TargetSpec {
    pub id: String,
    pub description: String,
    pub platforms: Vec<PlatformTarget>,
    pub expected_kind: TargetKind,
    pub allowed_actions: Vec<String>,
    #[serde(default = "default_true")]
    pub requires_binding: bool,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TargetKind {
    SemanticControl,
    VisualRegion,
}

/// Canonical `plugin.json` manifest (JSON Schema Draft 2020-12).
/// Strictly separates `schema_version`, `api_version`, and author `version`.
/// Host-managed `revision`, `origin`, `locked`, and approved permissions NEVER live here.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PluginManifest {
    pub schema_version: u32,
    pub api_version: u32,
    pub id: String,
    pub name: String,
    pub version: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub author: Option<String>,
    #[serde(default)]
    pub icon: Option<String>,
    #[serde(default = "default_kind")]
    pub kind: PluginKind,
    pub runtime: PluginRuntime,
    #[serde(default)]
    pub entry: Option<String>,
    #[serde(default = "default_platforms")]
    pub platforms: Vec<PlatformTarget>,
    pub triggers: Vec<TriggerSpec>,
    #[serde(default)]
    pub permissions: Vec<Permission>,
    #[serde(default)]
    pub preferences: Vec<PreferenceSpec>,
    #[serde(default)]
    pub targets: Vec<TargetSpec>,
    #[serde(default)]
    pub action: Option<ActionSpec>,
    #[serde(default)]
    pub workflow: Option<WorkflowSpec>,
    #[serde(default)]
    pub metadata: BTreeMap<String, String>,
}

fn default_kind() -> PluginKind {
    PluginKind::Plugin
}

fn default_platforms() -> Vec<PlatformTarget> {
    vec![PlatformTarget::Macos, PlatformTarget::Windows]
}

/// Host-managed ownership class (cannot be forged by `plugin.json`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PluginOrigin {
    Builtin,
    UserManual,
    AiCreated,
    Community,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PluginStatus {
    Active,
    Disabled,
    PendingApproval,
    Quarantined,
    Deleted,
}

/// Host-managed authoritative record stored in SQLite.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginRecord {
    pub id: String,
    pub name: String,
    pub kind: PluginKind,
    pub runtime: PluginRuntime,
    pub origin: PluginOrigin,
    pub status: PluginStatus,
    pub locked: bool,
    pub active_revision: u64,
    pub content_hash: String,
    pub approved_permissions: Vec<Permission>,
    pub created_by_client: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

/// Immutable activated revision metadata stored in SQLite.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginRevisionRecord {
    pub plugin_id: String,
    pub revision: u64,
    pub content_hash: String,
    pub snapshot_path: String,
    pub manifest: PluginManifest,
    pub created_at: DateTime<Utc>,
}

/// Host-managed draft state for stateless MCP iterative refinement (PRD §11.4 D1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DraftRecord {
    pub draft_id: String,
    pub plugin_id: String,
    pub base_revision: Option<u64>,
    pub draft_revision: u64,
    pub client_id: String,
    pub content_hash: String,
    pub manifest_json: String,
    pub user_taken_over: bool,
    pub expires_at: DateTime<Utc>,
    pub revoked_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

impl DraftRecord {
    pub fn is_editable_by(&self, client_id: &str, now: DateTime<Utc>) -> bool {
        self.client_id == client_id
            && self.revoked_at.is_none()
            && !self.user_taken_over
            && now < self.expires_at
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalStatus {
    Pending,
    Approved,
    Rejected,
    Expired,
    Cancelled,
}

/// Asynchronous approval record bound to exact client, revision, content hash, and permissions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovalRecord {
    pub operation_id: String,
    pub plugin_id: String,
    pub client_id: String,
    pub action_summary: String,
    pub target_revision: u64,
    pub content_hash: String,
    pub requested_permissions: Vec<Permission>,
    pub diff_summary: String,
    pub status: ApprovalStatus,
    pub expires_at: DateTime<Utc>,
    pub created_at: DateTime<Utc>,
    pub decided_at: Option<DateTime<Utc>>,
}
