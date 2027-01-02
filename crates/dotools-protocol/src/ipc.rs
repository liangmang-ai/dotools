use crate::clipboard::{ClipboardEntry, ClipboardStats};
use crate::error::{DomainError, DomainResult, ErrorCode, ValidationIssue};
use crate::history::{HistoryEntry, PinnedItem};
use crate::plugin::{
    ApprovalRecord, DraftRecord, Permission, PluginManifest, PluginRecord, PluginRuntime,
    PluginStatus,
};
use crate::reminder::{
    NotificationPermissionStatus, ReminderDefinition, ReminderOccurrence, ScheduleSpec,
};
use crate::ui::{ExecutionOutcome, SearchItem, ViewSpec};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

pub const JSONRPC_VERSION: &str = "2.0";
pub const IPC_PROTOCOL_VERSION: u32 = 2;
pub const SUPPORTED_IPC_VERSIONS: IpcVersions = IpcVersions {
    min: 2,
    max: IPC_PROTOCOL_VERSION,
};

/// An inclusive range. A legacy hello without this field supports only its
/// explicitly supplied protocol_version.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct IpcVersions {
    pub min: u32,
    pub max: u32,
}

impl IpcVersions {
    pub fn exact(version: u32) -> Self {
        Self {
            min: version,
            max: version,
        }
    }

    pub fn highest_common(self, other: Self) -> Option<u32> {
        let min = self.min.max(other.min);
        let max = self.max.min(other.max);
        (self.min > 0 && other.min > 0 && min <= max).then_some(max)
    }

    pub fn mismatch(self, host: Self) -> DomainError {
        DomainError::new(
            ErrorCode::ProtocolMismatch,
            format!(
                "IPC 协议协商失败。客户端支持 {}..={}，宿主支持 {}..={}。请更新并重启 DoTools，然后重启 AI 客户端。",
                self.min, self.max, host.min, host.max
            ),
        )
    }
}

pub const MAX_IPC_FRAME_BYTES: usize = 4 * 1024 * 1024;
pub const DEFAULT_IPC_TIMEOUT_MS: u64 = 15_000;

/// Proxy capability. Persistent installations use the OS credential store.
/// Only sent over verified local IPC. The public client ID is not a credential.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct SessionCredential(pub [u8; 32]);

impl std::fmt::Debug for SessionCredential {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("[redacted]")
    }
}

/// Handshake initiated on every local IPC connection (UDS / Named Pipe).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HelloRequest {
    pub protocol_version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supported_versions: Option<IpcVersions>,
    pub client_name: String,
    pub client_version: String,
    pub pid: u32,
    // Accept legacy frames for a structured rejection; never grant access without a credential.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential: Option<SessionCredential>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HelloReply {
    pub protocol_version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supported_versions: Option<IpcVersions>,
    pub host_version: String,
    /// Host-assigned authenticated client ID (never blindly trusted from client self-report).
    pub assigned_client_id: String,
    pub safe_mode: bool,
}

/// Metadata attached to every IPC command for tracing, idempotency, and timeout control.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RequestMeta {
    pub request_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idempotency_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
}

impl RequestMeta {
    /// Shared host deadline. With no explicit deadline the workflow executor
    /// enforces the active revision's max_duration_ms. The IPC watchdog must
    /// allow even the longest valid workflow time to commit its final status.
    pub fn command_budget(&self, command: &IpcCommand) -> DomainResult<std::time::Duration> {
        if self.request_id.trim().is_empty()
            || self
                .idempotency_key
                .as_ref()
                .is_some_and(|key| key.trim().is_empty())
            || self
                .timeout_ms
                .is_some_and(|ms| !(1..=crate::MAX_WORKFLOW_DURATION_MS).contains(&ms))
        {
            return Err(DomainError::new(
                ErrorCode::ValidationFailed,
                "invalid IPC request metadata",
            ));
        }
        let default = match command {
            IpcCommand::RunPlugin { .. } => crate::MAX_WORKFLOW_DURATION_MS + 1_000,
            _ => DEFAULT_IPC_TIMEOUT_MS,
        };
        Ok(std::time::Duration::from_millis(
            self.timeout_ms.unwrap_or(default),
        ))
    }
}

/// Standard JSON-RPC 2.0 request frame over newline-delimited local IPC.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JsonRpcRequest {
    pub jsonrpc: String,
    pub id: String,
    pub method: String,
    pub params: IpcParams,
}

impl JsonRpcRequest {
    /// One-shot native control message, never advertised as an MCP tool.
    pub fn show_launcher(id: impl Into<String>) -> Self {
        Self {
            jsonrpc: JSONRPC_VERSION.to_string(),
            id: id.into(),
            method: "show_launcher".into(),
            params: IpcParams::ShowLauncher {
                pid: std::process::id(),
            },
        }
    }

    pub fn hello(id: impl Into<String>, req: HelloRequest) -> Self {
        Self {
            jsonrpc: JSONRPC_VERSION.to_string(),
            id: id.into(),
            method: "hello".to_string(),
            params: IpcParams::Hello(req),
        }
    }

    pub fn command(meta: RequestMeta, command: IpcCommand) -> Self {
        let id = meta.request_id.clone();
        Self {
            jsonrpc: JSONRPC_VERSION.to_string(),
            id,
            method: command.method_name().to_string(),
            params: IpcParams::Command { meta, command },
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum IpcParams {
    Hello(HelloRequest),
    ShowLauncher {
        pid: u32,
    },
    Command {
        meta: RequestMeta,
        command: IpcCommand,
    },
}

/// Standard JSON-RPC 2.0 error object carrying structured `DomainError` in `data`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JsonRpcErrorObject {
    pub code: i32,
    pub message: String,
    pub data: DomainError,
}

/// Standard JSON-RPC 2.0 response frame guaranteeing mutually exclusive `result` vs `error`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum JsonRpcResponse {
    Ok {
        jsonrpc: String,
        id: String,
        result: Box<IpcResult>,
    },
    Err {
        jsonrpc: String,
        id: String,
        error: JsonRpcErrorObject,
    },
}

impl JsonRpcResponse {
    pub fn ok(id: impl Into<String>, result: IpcResult) -> Self {
        Self::Ok {
            jsonrpc: JSONRPC_VERSION.to_string(),
            id: id.into(),
            result: Box::new(result),
        }
    }

    pub fn err(id: impl Into<String>, error: DomainError) -> Self {
        Self::Err {
            jsonrpc: JSONRPC_VERSION.to_string(),
            id: id.into(),
            error: JsonRpcErrorObject {
                code: error.code.to_jsonrpc_code(),
                message: error.message.clone(),
                data: error,
            },
        }
    }
}

/// Strict parser for incoming JSON-RPC 2.0 request frames.
/// Validates frame size, `jsonrpc == "2.0"`, `method` matching `params`, and `id == meta.request_id`.
pub fn parse_jsonrpc_request(bytes: &[u8]) -> DomainResult<JsonRpcRequest> {
    if bytes.len() > MAX_IPC_FRAME_BYTES {
        return Err(DomainError::new(
            ErrorCode::PayloadTooLarge,
            format!(
                "IPC request frame size {} exceeds limit {}",
                bytes.len(),
                MAX_IPC_FRAME_BYTES
            ),
        ));
    }
    let val: serde_json::Value = serde_json::from_slice(bytes).map_err(|e| {
        DomainError::new(
            ErrorCode::ValidationFailed,
            format!("invalid JSON-RPC request JSON: {e}"),
        )
    })?;
    let obj = val.as_object().ok_or_else(|| {
        DomainError::new(
            ErrorCode::ValidationFailed,
            "JSON-RPC request must be a JSON object",
        )
    })?;
    if obj.get("jsonrpc").and_then(|v| v.as_str()) != Some(JSONRPC_VERSION) {
        return Err(DomainError::new(
            ErrorCode::ProtocolMismatch,
            "JSON-RPC request must set `jsonrpc` to \"2.0\"",
        ));
    }
    let req: JsonRpcRequest = serde_json::from_value(val).map_err(|e| {
        DomainError::new(
            ErrorCode::ValidationFailed,
            format!("invalid JSON-RPC request structure: {e}"),
        )
    })?;
    match &req.params {
        IpcParams::ShowLauncher { pid } => {
            if req.method != "show_launcher" || req.id.trim().is_empty() || *pid == 0 {
                return Err(DomainError::new(
                    ErrorCode::ValidationFailed,
                    "invalid native launcher request",
                ));
            }
        }
        IpcParams::Hello(_) => {
            if req.method != "hello" {
                return Err(DomainError::new(
                    ErrorCode::ValidationFailed,
                    format!("hello params require method `hello`, got `{}`", req.method),
                ));
            }
        }
        IpcParams::Command { meta, command } => {
            if req.id != meta.request_id {
                return Err(DomainError::new(
                    ErrorCode::ValidationFailed,
                    format!(
                        "JSON-RPC id `{}` does not match meta.request_id `{}`",
                        req.id, meta.request_id
                    ),
                ));
            }
            if req.method != command.method_name() {
                return Err(DomainError::new(
                    ErrorCode::ValidationFailed,
                    format!(
                        "JSON-RPC method `{}` does not match command op `{}`",
                        req.method,
                        command.method_name()
                    ),
                ));
            }
        }
    }
    Ok(req)
}

/// Strict parser for JSON-RPC 2.0 response frames.
/// Enforces frame size, `jsonrpc == "2.0"`, and strict mutual exclusion between `result` and `error`.
pub fn parse_jsonrpc_response(bytes: &[u8]) -> DomainResult<JsonRpcResponse> {
    if bytes.len() > MAX_IPC_FRAME_BYTES {
        return Err(DomainError::new(
            ErrorCode::PayloadTooLarge,
            format!(
                "IPC response frame size {} exceeds limit {}",
                bytes.len(),
                MAX_IPC_FRAME_BYTES
            ),
        ));
    }
    let val: serde_json::Value = serde_json::from_slice(bytes).map_err(|e| {
        DomainError::new(
            ErrorCode::ValidationFailed,
            format!("invalid JSON-RPC response JSON: {e}"),
        )
    })?;
    let obj = val.as_object().ok_or_else(|| {
        DomainError::new(
            ErrorCode::ValidationFailed,
            "JSON-RPC response must be a JSON object",
        )
    })?;
    if obj.get("jsonrpc").and_then(|v| v.as_str()) != Some(JSONRPC_VERSION) {
        return Err(DomainError::new(
            ErrorCode::ProtocolMismatch,
            "JSON-RPC response must set `jsonrpc` to \"2.0\"",
        ));
    }
    let has_result = obj.contains_key("result");
    let has_error = obj.contains_key("error");
    if has_result == has_error {
        return Err(DomainError::new(
            ErrorCode::ValidationFailed,
            "JSON-RPC 2.0 response must contain exactly one of `result` or `error`",
        ));
    }
    serde_json::from_value(val).map_err(|e| {
        DomainError::new(
            ErrorCode::ValidationFailed,
            format!("invalid JSON-RPC response structure: {e}"),
        )
    })
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "frame", rename_all = "snake_case")]
pub enum IpcResult {
    Hello(HelloReply),
    LauncherRequested,
    Payload(Box<IpcPayload>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OperationStatus {
    PendingApproval,
    Running,
    /// Cancellation was requested, but an external action may already be in flight.
    Cancelling,
    Succeeded,
    /// Execution stopped and further action is required from the user.
    HandoverRequired,
    Failed,
    Rejected,
    Cancelled,
    Expired,
    OutcomeUnknown,
}

impl OperationStatus {
    /// The same allowlist controls transitions and retention of old operations.
    /// Unknown or newly added statuses must survive maintenance until reviewed.
    pub const TERMINAL: &[Self] = &[
        Self::Succeeded,
        Self::HandoverRequired,
        Self::Failed,
        Self::Rejected,
        Self::Cancelled,
        Self::Expired,
        Self::OutcomeUnknown,
    ];

    /// A terminal operation cannot be cancelled, restarted or approved again.
    pub fn is_terminal(self) -> bool {
        Self::TERMINAL.contains(&self)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkflowStepResult {
    pub step_id: String,
    pub attempts: u8,
    /// None denotes a skipped step.
    pub outcome: Option<ExecutionOutcome>,
    pub error_code: Option<ErrorCode>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OperationRecord {
    pub operation_id: String,
    pub client_id: String,
    pub kind: String,
    pub status: OperationStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result_json: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub steps: Vec<WorkflowStepResult>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<DomainError>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

/// Per-client privacy grants enforced globally across tools, resources, logs, and errors.
/// Conservative defaults deny sensitive data (history, clipboard, reminder bodies, plugin source).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClientPrivacyGrants {
    pub client_id: String,
    pub allow_search_apps: bool,
    pub allow_search_files: bool,
    pub allow_history_read: bool,
    pub allow_clipboard_read: bool,
    pub allow_clipboard_write: bool,
    pub allow_reminders_summary_read: bool,
    pub allow_reminders_body_read: bool,
    pub allow_reminders_write: bool,
    pub allow_plugin_source_read: bool,
    /// Independent of access to source. Older client profiles default to deny.
    #[serde(default)]
    pub allow_manual_plugin_write: bool,
}

impl ClientPrivacyGrants {
    pub fn conservative_default(client_id: impl Into<String>) -> Self {
        Self {
            client_id: client_id.into(),
            allow_search_apps: true,
            allow_search_files: false,
            allow_history_read: false,
            allow_clipboard_read: false,
            allow_clipboard_write: false,
            allow_reminders_summary_read: true,
            allow_reminders_body_read: false,
            allow_reminders_write: true,
            allow_plugin_source_read: false,
            allow_manual_plugin_write: false,
        }
    }
}

/// Zero-side-effect test request supporting existing plugin, draft, or unsaved candidate JSON.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "target", rename_all = "snake_case")]
pub enum TestPluginTarget {
    ActivePlugin { plugin_id: String },
    Draft { draft_id: String },
    CandidateJson { manifest_json: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MockStepTrace {
    pub step_id: String,
    pub action_type: String,
    pub simulated_effect: String,
    pub required_permissions: Vec<Permission>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TestPluginResult {
    pub valid: bool,
    pub dry_run: bool,
    #[serde(default)]
    pub preflight: crate::PluginPreflight,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub issues: Vec<ValidationIssue>,
    pub detected_permissions: Vec<Permission>,
    pub requires_approval: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub keyword_conflicts: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub step_traces: Vec<MockStepTrace>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview_view: Option<ViewSpec>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

/// Count-only information about a terminal workflow handover. No step IDs,
/// prompts, arguments or other author-supplied text are included.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct HandoverProgress {
    /// One-based position. None if no step was started (e.g. queue timeout).
    pub step: Option<usize>,
    pub remaining_steps: usize,
    pub can_resume: bool,
}

impl HandoverProgress {
    pub fn guidance(self) -> String {
        let place = self.step.map_or_else(
            || "before the first step".to_string(),
            |step| format!("at step {step}"),
        );
        format!(
            "Manual handover {place}. {} later steps did not run. This run cannot resume. Review the workflow in DoTools → Shortcuts → History and complete the task manually. Starting again repeats earlier steps.",
            self.remaining_steps
        )
    }
}

/// Host task health, independent of whether the feature is enabled by policy.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackgroundTaskStatus {
    pub running: bool,
    pub interruptions: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiagnosticReport {
    #[serde(default)]
    pub reminder_worker: BackgroundTaskStatus,
    #[serde(default)]
    pub clipboard_worker: BackgroundTaskStatus,
    /// A local query failed or corrupt rows were skipped since startup.
    #[serde(default)]
    pub storage_degraded: bool,
    pub version: String,
    pub os: String,
    pub arch: String,
    pub safe_mode: bool,
    pub hotkey_registered: bool,
    #[serde(default)]
    pub ipc_online: bool,
    pub notification_permission: NotificationPermissionStatus,
    pub indexed_apps: usize,
    pub indexed_files: usize,
    #[serde(default)]
    pub file_index_truncated: bool,
    pub active_plugins: usize,
    pub pending_approvals: usize,
    pub active_reminders: usize,
    pub clipboard_stats: ClipboardStats,
    pub data_dir_bytes: u64,
    pub connected_mcp_clients: Vec<String>,
}

/// No manifests, arguments, result snapshots, file paths or raw audit details
/// cross the diagnostics boundary. Runs and events belong to the requesting client.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClientActivity {
    pub runs: Vec<RunSummary>,
    pub audit: Vec<AuditSummary>,
    pub revisions: Vec<RevisionSummary>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunSummary {
    pub operation_id: String,
    pub plugin_id: String,
    pub status: OperationStatus,
    pub updated_at: DateTime<Utc>,
    pub error_code: Option<ErrorCode>,
    pub suggestion: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuditSummary {
    pub action: String,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RevisionSummary {
    pub revision: u64,
    pub active: bool,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginVersion {
    pub revision: u64,
    pub status: PluginStatus,
}

impl From<&PluginRecord> for PluginVersion {
    fn from(record: &PluginRecord) -> Self {
        Self {
            revision: record.active_revision,
            status: record.status,
        }
    }
}

/// Public IPC commands exposed to MCP proxies and CLI.
/// Manifest payloads travel as raw UTF-8 JSON strings to preserve duplicate-key detection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum IpcCommand {
    Ping,
    GetPluginSchema,

    // Plugin & Draft CRUD + Dry-Run Test + Execution
    ListPlugins {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        runtime: Option<PluginRuntime>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        status: Option<PluginStatus>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        keyword: Option<String>,
    },
    GetPlugin {
        plugin_id: String,
    },
    CreatePlugin {
        /// Raw UTF-8 JSON string parsed via `parse_strict_plugin_bytes`.
        manifest_json: String,
        #[serde(default)]
        as_draft: bool,
    },
    UpdatePlugin {
        plugin_id: String,
        manifest_json: String,
        expected_revision: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        draft_id: Option<String>,
    },
    CommitDraft {
        draft_id: String,
        expected_draft_revision: u64,
    },
    TogglePlugin {
        plugin_id: String,
        enabled: bool,
        expected_revision: u64,
    },
    DeletePlugin {
        plugin_id: String,
        expected_revision: u64,
    },
    RestorePlugin {
        plugin_id: String,
        expected_revision: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target_revision: Option<u64>,
    },
    TestPlugin {
        target: TestPluginTarget,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        mock_input: Option<String>,
    },
    RunPlugin {
        plugin_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        input: Option<String>,
    },
    GetPluginLogs {
        plugin_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        limit: Option<usize>,
    },

    // Operations (read & cancel only)
    GetOperation {
        operation_id: String,
    },
    ListPendingOperations,
    CancelOperation {
        operation_id: String,
    },

    // Reminders & System Notifications
    ListReminders {
        #[serde(default)]
        include_inactive: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        limit: Option<usize>,
        #[serde(default)]
        offset: usize,
    },
    CreateReminder {
        title: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        body: Option<String>,
        schedule: ScheduleSpec,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        on_click_url: Option<String>,
    },
    UpdateReminder {
        reminder_id: String,
        expected_revision: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        title: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        body: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        schedule: Option<ScheduleSpec>,
    },
    DeleteReminder {
        reminder_id: String,
        expected_revision: u64,
    },
    SendNotification {
        title: String,
        body: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        on_click_url: Option<String>,
    },

    // Search, History & Clipboard (privacy-gated)
    SearchItems {
        query: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        limit: Option<usize>,
    },
    ListRecentHistory {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        limit: Option<usize>,
    },
    ListPinnedItems,
    ClipboardRead {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        limit: Option<usize>,
    },
    ClipboardWrite {
        text: String,
    },

    // Diagnostics
    GetDiagnostics,
    GetActivity {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        plugin_id: Option<String>,
    },
}

impl IpcCommand {
    /// Exhaustive classification shared by the host write guard and both IPC deadlines.
    pub fn is_read_only(&self) -> bool {
        match self {
            Self::Ping
            | Self::GetPluginSchema
            | Self::GetPlugin { .. }
            | Self::ListPlugins { .. }
            | Self::TestPlugin { .. }
            | Self::GetPluginLogs { .. }
            | Self::GetOperation { .. }
            | Self::ListPendingOperations
            | Self::ListReminders { .. }
            | Self::SearchItems { .. }
            | Self::ListRecentHistory { .. }
            | Self::ListPinnedItems
            | Self::ClipboardRead { .. }
            | Self::GetDiagnostics
            | Self::GetActivity { .. } => true,
            Self::CreatePlugin { .. }
            | Self::UpdatePlugin { .. }
            | Self::CommitDraft { .. }
            | Self::TogglePlugin { .. }
            | Self::DeletePlugin { .. }
            | Self::RestorePlugin { .. }
            | Self::RunPlugin { .. }
            | Self::CancelOperation { .. }
            | Self::CreateReminder { .. }
            | Self::UpdateReminder { .. }
            | Self::DeleteReminder { .. }
            | Self::SendNotification { .. }
            | Self::ClipboardWrite { .. } => false,
        }
    }
    pub fn method_name(&self) -> &'static str {
        match self {
            Self::Ping => "ping",
            Self::GetPluginSchema => "get_plugin_schema",
            Self::ListPlugins { .. } => "list_plugins",
            Self::GetPlugin { .. } => "get_plugin",
            Self::CreatePlugin { .. } => "create_plugin",
            Self::UpdatePlugin { .. } => "update_plugin",
            Self::CommitDraft { .. } => "commit_draft",
            Self::TogglePlugin { .. } => "toggle_plugin",
            Self::DeletePlugin { .. } => "delete_plugin",
            Self::RestorePlugin { .. } => "restore_plugin",
            Self::TestPlugin { .. } => "test_plugin",
            Self::RunPlugin { .. } => "run_plugin",
            Self::GetPluginLogs { .. } => "get_plugin_logs",
            Self::GetOperation { .. } => "get_operation",
            Self::ListPendingOperations => "list_pending_operations",
            Self::CancelOperation { .. } => "cancel_operation",
            Self::ListReminders { .. } => "list_reminders",
            Self::CreateReminder { .. } => "create_reminder",
            Self::UpdateReminder { .. } => "update_reminder",
            Self::DeleteReminder { .. } => "delete_reminder",
            Self::SendNotification { .. } => "send_notification",
            Self::SearchItems { .. } => "search_items",
            Self::ListRecentHistory { .. } => "list_recent_history",
            Self::ListPinnedItems => "list_pinned_items",
            Self::ClipboardRead { .. } => "clipboard_read",
            Self::ClipboardWrite { .. } => "clipboard_write",
            Self::GetDiagnostics => "get_diagnostics",
            Self::GetActivity { .. } => "get_activity",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum IpcPayload {
    Pong {
        host_version: String,
    },
    Schema {
        json_schema: String,
    },
    Plugins {
        plugins: Vec<PluginRecord>,
    },
    PluginDetail {
        record: PluginRecord,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        manifest: Option<PluginManifest>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        raw_manifest_json: Option<String>,
        /// A source reader can still use the revision to repair a legacy manifest.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        compatibility_error: Option<ErrorCode>,
    },
    DraftCreated {
        draft: DraftRecord,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        warnings: Vec<String>,
    },
    PluginMutated {
        record: PluginRecord,
        /// State before the write. Missing on creation or replay of a legacy result.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        previous: Option<PluginVersion>,
        /// When set the saved state cannot be restored by this client right now.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        rollback_error: Option<ErrorCode>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        warnings: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        operation_id: Option<String>,
    },
    ApprovalPending {
        operation: OperationRecord,
        approval: ApprovalRecord,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        warnings: Vec<String>,
    },
    TestResult {
        result: TestPluginResult,
    },
    RunResult {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        handover: Option<HandoverProgress>,
        operation_id: String,
        outcome: ExecutionOutcome,
        message: String,
    },
    Logs {
        lines: Vec<String>,
    },
    Operation {
        operation: OperationRecord,
    },
    Operations {
        operations: Vec<OperationRecord>,
    },
    Reminders {
        reminders: Vec<ReminderDefinition>,
        occurrences: Vec<ReminderOccurrence>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        next_offset: Option<usize>,
        permission_status: NotificationPermissionStatus,
    },
    ReminderMutated {
        reminder: ReminderDefinition,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        occurrence: Option<ReminderOccurrence>,
        permission_status: NotificationPermissionStatus,
    },
    ReminderDeleted {
        reminder_id: String,
    },
    NotificationSent {
        status: crate::reminder::OccurrenceStatus,
        permission_status: NotificationPermissionStatus,
    },
    SearchResults {
        items: Vec<SearchItem>,
    },
    History {
        entries: Vec<HistoryEntry>,
    },
    Pinned {
        items: Vec<PinnedItem>,
    },
    ClipboardEntries {
        entries: Vec<ClipboardEntry>,
    },
    ClipboardWritten,
    Diagnostics {
        report: DiagnosticReport,
    },
    Activity {
        activity: ClientActivity,
    },
}
