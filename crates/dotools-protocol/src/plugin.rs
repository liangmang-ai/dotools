use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub const CURRENT_SCHEMA_VERSION: u32 = 1;
pub const CURRENT_API_VERSION: u32 = 1;
pub const MAX_RETRY_ATTEMPTS: u8 = 3;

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
        #[serde(default, skip_serializing_if = "Option::is_none")]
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
        schemes: Vec<String>,
    },
    OpenPath {
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        allowed_roots: Vec<String>,
    },
    LaunchApp {
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        allowed_apps: Vec<String>,
        /// Exact ordered argv for this grant. Legacy grants authorize no arguments.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        allowed_args: Vec<String>,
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
    /// MCP `run_plugin` rejects the whole manifest if any permission is
    /// high-risk. Notifications and URLs restricted to HTTPS are low-risk.
    /// Installing a shortcut does not grant permission to execute it.
    pub fn is_high_risk(&self) -> bool {
        match self {
            Self::OpenUrl { schemes } => {
                schemes.is_empty() || schemes.iter().any(|s| !s.eq_ignore_ascii_case("https"))
            }
            Self::Notify => false,
            Self::OpenPath { .. }
            | Self::LaunchApp { .. }
            | Self::ClipboardRead
            | Self::ClipboardWrite
            | Self::Http { .. }
            | Self::FsRead { .. }
            | Self::FsWrite { .. }
            | Self::WindowInspect
            | Self::GuiAutomation { .. }
            | Self::ShellExec
            | Self::LocalProgram => true,
        }
    }
}

/// Pure path check shared by offline validation and the native document opener.
/// The host also rechecks the resolved path, file type and permission root.
pub fn supported_document_type(path: &str) -> bool {
    let name = path.rsplit(['/', '\\']).next().unwrap_or_default();
    if crate::strict_json::windows_absolute(path) && name.contains(':') {
        return false;
    }
    let Some((stem, extension)) = name.rsplit_once('.') else {
        return false;
    };
    !stem.is_empty()
        && matches!(
            extension.to_ascii_lowercase().as_str(),
            "txt"
                | "md"
                | "csv"
                | "tsv"
                | "pdf"
                | "rtf"
                | "docx"
                | "xlsx"
                | "pptx"
                | "odt"
                | "ods"
                | "odp"
                | "png"
                | "jpg"
                | "jpeg"
                | "gif"
                | "webp"
                | "bmp"
                | "heic"
                | "tiff"
                | "avif"
                | "mp3"
                | "wav"
                | "m4a"
                | "flac"
                | "ogg"
                | "aac"
                | "mp4"
                | "m4v"
                | "mov"
                | "mkv"
                | "webm"
                | "avi"
        )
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
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        args: Vec<String>,
        #[serde(default)]
        if_running: IfRunningPolicy,
    },
    SearchTemplate {
        url_template: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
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
    /// Invoke another registered plugin/workflow by ID (used by launcher items & secondary actions).
    RunPlugin {
        plugin_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        input: Option<String>,
    },
    /// Reserved for M2/M3 bound target interactions (cannot carry raw coordinates).
    InvokeTarget {
        target_id: String,
        action: String,
    },
}

impl ActionSpec {
    /// Host-enforced idempotency classification.
    /// Plugins cannot bypass this by omitting `irreversible: true`.
    pub fn is_idempotent_for_retry(&self) -> bool {
        matches!(self, Self::Delay { .. } | Self::WaitWindow { .. })
    }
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
    Retry {
        max_attempts: u8,
    },
    Handover,
}

/// Finite declarative step conditions for B-tier workflows (no arbitrary scripting).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum StepCondition {
    Platform { platform: PlatformTarget },
    StepSucceeded { step_id: String },
    StepFailed { step_id: String },
    StepSkipped { step_id: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkflowStep {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub action: ActionSpec,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
    #[serde(default)]
    pub on_error: StepErrorPolicy,
    /// Optional author hint; host also enforces inherent non-idempotency via `ActionSpec`.
    #[serde(default)]
    pub irreversible: bool,
    /// Optional finite condition controlling whether this step runs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub when: Option<StepCondition>,
}

impl WorkflowStep {
    pub fn is_effective_irreversible(&self) -> bool {
        self.irreversible || !self.action.is_idempotent_for_retry()
    }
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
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
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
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
/// All `Option` fields skip `None` during serialization so canonical snapshots always re-validate.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PluginManifest {
    pub schema_version: u32,
    pub api_version: u32,
    pub id: String,
    pub name: String,
    pub version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    #[serde(default = "default_kind")]
    pub kind: PluginKind,
    pub runtime: PluginRuntime,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entry: Option<String>,
    #[serde(default = "default_platforms")]
    pub platforms: Vec<PlatformTarget>,
    pub triggers: Vec<TriggerSpec>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub permissions: Vec<Permission>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub preferences: Vec<PreferenceSpec>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub targets: Vec<TargetSpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action: Option<ActionSpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workflow: Option<WorkflowSpec>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub metadata: BTreeMap<String, String>,
}

/// A compact display hint, separate from the executable URL and launch checks.
/// Never render user information, query arguments, or fragments in a list.
pub fn https_destination(raw: &str) -> Option<String> {
    if !raw.starts_with("https://") || raw.contains(['\\', '\r', '\n', '\t', ' ']) {
        return None;
    }
    let url = url::Url::parse(raw).ok()?;
    if !url.username().is_empty() || url.password().is_some() {
        return None;
    }
    let host = url.host_str()?;
    let port = url.port().map(|p| format!(":{p}")).unwrap_or_default();
    let path = url.path();
    let path = if path.len() > 50 {
        // URL serialisation is ASCII, including percent-encoded path segments.
        format!("{}…{}", &path[..22], &path[path.len() - 25..])
    } else {
        path.to_owned()
    };
    Some(format!("{host}{port}{path}"))
}

/// A native preview needs a fixed destination. Parsing a substituted sample
/// alone could show a fictitious host for "https://{query}/". Never include
/// paths, query parameters, fragments, or the actual input in the preview.
pub fn template_destination(raw: &str) -> Option<String> {
    let (scheme, rest) = raw.split_once(':')?;
    if scheme.contains("{query}") || raw.contains(['\\', '\r', '\n', '\t']) {
        return None;
    }
    let url = url::Url::parse(raw).ok()?;
    if url.cannot_be_a_base() {
        // Opaque application URLs route to the protocol handler.
        return (!rest.starts_with("{query}")).then(|| format!("{}:", url.scheme()));
    }
    let authority = rest.strip_prefix("//")?.split(['/', '?', '#']).next()?;
    if authority.is_empty()
        || authority.contains("{query}")
        || authority.contains('@')
        || !url.has_host()
    {
        return None;
    }
    Some(url[..url::Position::AfterPort].to_owned())
}

/// Local-only labels. These are never a substitute for a launch preview.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShortcutLabel {
    pub keywords: String,
    pub destination: Option<String>,
    /// For templates a missing destination means the host cannot be previewed.
    pub sends_query: bool,
}

impl PluginManifest {
    pub fn search_templates(&self) -> impl Iterator<Item = &str> {
        self.action
            .iter()
            .chain(
                self.workflow
                    .iter()
                    .flat_map(|w| w.steps.iter().map(|s| &s.action)),
            )
            .filter_map(|action| match action {
                ActionSpec::SearchTemplate { url_template, .. } => Some(url_template.as_str()),
                _ => None,
            })
    }

    pub fn keyword_triggers(&self) -> impl Iterator<Item = &str> {
        self.triggers
            .iter()
            .flat_map(|trigger| match trigger {
                TriggerSpec::Keyword { keywords } | TriggerSpec::Prefix { keywords, .. } => {
                    keywords.as_slice()
                }
                _ => &[],
            })
            .map(|key| key.as_str())
    }

    pub fn shortcut_label(&self) -> ShortcutLabel {
        let mut templates = self.search_templates().peekable();
        let sends_query = templates.peek().is_some();
        let destination = if sends_query {
            templates
                .map(template_destination)
                .collect::<Option<Vec<_>>>()
                .map(|targets| targets.join(" → "))
        } else if let Some(ActionSpec::OpenUrl { url }) = &self.action {
            https_destination(url)
        } else {
            None
        };
        ShortcutLabel {
            keywords: self.keyword_triggers().collect::<Vec<_>>().join(", "),
            destination,
            sends_query,
        }
    }

    /// Offline validation remains portable. The host checks its own target
    /// before accepting a candidate, activating a revision or indexing it.
    pub fn require_current_platform(&self) -> crate::DomainResult<()> {
        if PlatformTarget::current().is_some_and(|target| !self.platforms.contains(&target)) {
            return Err(crate::DomainError::new(
                crate::ErrorCode::PlatformUnsupported,
                "plugin platforms do not include this host",
            ));
        }
        Ok(())
    }

    /// Stable, non-sensitive diagnostics shared by CLI validation and IPC responses.
    pub fn runtime_warnings(&self) -> Vec<String> {
        let mut warnings = Vec::new();
        if self.runtime == PluginRuntime::Js {
            warnings.push("Only the manifest was checked. L2 JS activation and execution are disabled in v0.1.0.".into());
        }
        for trigger in &self.triggers {
            let warning = match trigger {
                TriggerSpec::Keyword { .. } | TriggerSpec::Prefix { .. } => continue,
                TriggerSpec::Hotkey { .. } => {
                    "hotkey is unsupported. No shortcut will be registered."
                }
                TriggerSpec::Regex { .. } => "regex is unsupported. No pattern will be matched.",
                TriggerSpec::Clipboard { .. } => {
                    "clipboard triggers are unsupported. No clipboard events will be monitored."
                }
            };
            if !warnings.iter().any(|msg| msg == warning) {
                warnings.push(warning.to_owned());
            }
        }
        // Offline validation accepts both supported path syntaxes. A dry run
        // must still flag actions that cannot use this host's filesystem.
        let actions = self.action.iter().chain(
            self.workflow
                .iter()
                .flat_map(|workflow| workflow.steps.iter().map(|step| &step.action)),
        );
        for action in actions {
            let warning = match action {
                ActionSpec::OpenPath { path } if !supported_document_type(path) => Some(
                    "open_path uses a file type the host will refuse. Use a supported document, image, audio or video file.",
                ),
                ActionSpec::LaunchApp { args, .. } if !args.is_empty() => Some(
                    "launch_app arguments are not permitted by the host. Remove args and allowed_args.",
                ),
                _ => None,
            };
            if let Some(warning) = warning
                && !warnings.iter().any(|msg| msg == warning)
            {
                warnings.push(warning.to_owned());
            }
            let ActionSpec::OpenPath { path } = action else {
                continue;
            };
            let warning = if !cfg!(windows) && crate::strict_json::windows_absolute(path) {
                "open_path uses a Windows absolute path. This action can only run on Windows."
            } else if cfg!(windows) && path.starts_with('/') && !path.starts_with("//") {
                "open_path uses a macOS absolute path. This action can only run on macOS."
            } else {
                continue;
            };
            if !warnings.iter().any(|msg| msg == warning) {
                warnings.push(warning.into());
            }
        }
        if !self.preferences.is_empty() {
            warnings.push("preferences are unsupported. No settings UI or runtime values are available. Do not store secrets in manifests.".into());
        }
        warnings
    }

    pub fn has_high_risk_permissions(&self) -> bool {
        self.permissions.iter().any(Permission::is_high_risk)
            || self.runtime != PluginRuntime::Declarative
    }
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_by_client: Option<String>,
    /// Last revision writer, separate from ownership and source visibility.
    #[serde(default)]
    pub modified_by_ai: bool,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

/// Immutable activated revision metadata stored in SQLite.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginRevisionRecord {
    /// Pre-upgrade historical revisions may not have a recorded status.
    #[serde(default)]
    pub status: Option<PluginStatus>,
    pub plugin_id: String,
    pub revision: u64,
    pub content_hash: String,
    pub snapshot_path: String,
    pub manifest: PluginManifest,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DraftStatus {
    Draft,
    Committed,
    Revoked,
    Expired,
}

impl PluginRevisionRecord {
    /// Older snapshots without a known state must not silently enable an item.
    pub fn restore_status(&self) -> PluginStatus {
        match self.status {
            Some(PluginStatus::Active) => PluginStatus::Active,
            _ => PluginStatus::Disabled,
        }
    }
}

/// Host-managed draft state for stateless MCP iterative refinement (PRD §11.4 D1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DraftRecord {
    pub draft_id: String,
    pub plugin_id: String,
    pub status: DraftStatus,
    pub origin: PluginOrigin,
    pub locked: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_revision: Option<u64>,
    pub draft_revision: u64,
    pub client_id: String,
    pub content_hash: String,
    pub manifest_json: String,
    pub user_taken_over: bool,
    pub expires_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revoked_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalAction {
    CreatePlugin,
    UpdatePlugin,
    CommitDraft,
    TogglePlugin,
    DeletePlugin,
    RestorePlugin,
    ExecuteHighRiskWorkflow,
    AuthorizeUrlRun,
}

/// Legacy approval record for reading pre-upgrade requests. Bound to client, revisions,
/// candidate snapshot, content hash, and requested permissions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovalRecord {
    pub operation_id: String,
    pub plugin_id: String,
    pub client_id: String,
    pub action: ApprovalAction,
    pub action_summary: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_revision: Option<u64>,
    pub target_revision: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub candidate_snapshot_path: Option<String>,
    pub content_hash: String,
    pub requested_permissions: Vec<Permission>,
    pub diff_summary: String,
    pub status: ApprovalStatus,
    pub expires_at: DateTime<Utc>,
    pub created_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decided_at: Option<DateTime<Utc>>,
}
