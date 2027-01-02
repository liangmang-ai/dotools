use serde::{Deserialize, Serialize};
use std::sync::Arc;
use thiserror::Error;

/// Structured error codes shared across Core, Storage, Plugin, IPC, MCP, CLI, and UI.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    ValidationFailed,
    DuplicateKey,
    PayloadTooLarge,
    DepthExceeded,
    InvalidUtf8,
    RevisionConflict,
    IdempotencyConflict,
    PermissionDenied,
    CredentialUnavailable,
    ApprovalRequired,
    DraftExpired,
    DraftRevoked,
    DraftTakenOver,
    KeywordConflict,
    PluginLocked,
    BuiltinProtected,
    NotFound,
    HostNotRunning,
    ProtocolMismatch,
    OperationCancelled,
    Timeout,
    OutcomeUnknown,
    PlatformUnsupported,
    QuotaExceeded,
    StorageError,
    Internal,
}

// IPC carries a DomainError in error.data, but the worker sends only the
// numeric code and message. Keep both directions on one exhaustive mapping.
macro_rules! jsonrpc_codes {
    ($($variant:ident => $code:literal,)+) => {
        impl ErrorCode {
            pub const fn to_jsonrpc_code(self) -> i32 {
                match self {
                    $(Self::$variant => $code,)+
                }
            }

            pub const fn from_jsonrpc_code(code: i32) -> Option<Self> {
                match code {
                    $($code => Some(Self::$variant),)+
                    _ => None,
                }
            }
        }
    };
}

jsonrpc_codes! {
    ValidationFailed => -32602,
    DuplicateKey => -32001,
    PayloadTooLarge => -32002,
    DepthExceeded => -32003,
    InvalidUtf8 => -32004,
    RevisionConflict => -32010,
    IdempotencyConflict => -32011,
    PermissionDenied => -32020,
    CredentialUnavailable => -32028,
    ApprovalRequired => -32021,
    DraftExpired => -32022,
    DraftRevoked => -32023,
    DraftTakenOver => -32024,
    KeywordConflict => -32025,
    PluginLocked => -32026,
    BuiltinProtected => -32027,
    NotFound => -32030,
    HostNotRunning => -32040,
    ProtocolMismatch => -32041,
    OperationCancelled => -32050,
    Timeout => -32051,
    OutcomeUnknown => -32052,
    PlatformUnsupported => -32060,
    QuotaExceeded => -32061,
    StorageError => -32070,
    Internal => -32603,
}

/// Structured validation issue with JSON Path, reason, and actionable remediation hint.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ValidationIssue {
    pub path: String,
    pub code: String,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suggestion: Option<String>,
}

impl ValidationIssue {
    pub fn new(
        path: impl Into<String>,
        code: impl Into<String>,
        message: impl Into<String>,
        suggestion: Option<String>,
    ) -> Self {
        Self {
            path: path.into(),
            code: code.into(),
            message: message.into(),
            suggestion,
        }
    }
}

/// Stable public categories. Only lock contention permits an automatic retry
/// of an otherwise safe/idempotent operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StorageErrorKind {
    Busy,
    DiskFull,
    Corrupt,
    ReadOnly,
    Io,
    Other,
}

impl StorageErrorKind {
    pub fn message(self) -> &'static str {
        match self {
            Self::Busy => "Local storage is busy. Retry later.",
            Self::DiskFull => "Local storage is full. Free disk space before retrying.",
            Self::Corrupt => "Stored data is invalid. Check local diagnostics and backups.",
            Self::ReadOnly => "Local storage is read-only or access was denied.",
            Self::Io => "Local storage I/O failed. Check local diagnostics.",
            Self::Other => "Local storage operation failed. Check local diagnostics.",
        }
    }
}

/// The original typed error is available only inside the process. It may
/// contain private file names, SQL or values and must never cross IPC.
#[derive(Clone, Serialize, Deserialize)]
pub struct StorageDiagnostic {
    pub storage_kind: StorageErrorKind,
    pub retryable: bool,
    pub error_id: String,
    #[serde(skip)]
    pub cause: Option<Arc<dyn std::error::Error + Send + Sync>>,
}

impl std::fmt::Display for StorageDiagnostic {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:?} ({})", self.storage_kind, self.error_id)
    }
}

impl std::fmt::Debug for StorageDiagnostic {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(self, f)
    }
}

impl std::error::Error for StorageDiagnostic {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        // Expose the original type for downcasting, rather than its Arc wrapper.
        self.cause
            .as_deref()
            .map(|e| e as &(dyn std::error::Error + 'static))
    }
}

impl StorageDiagnostic {
    pub fn new(storage_kind: StorageErrorKind, error_id: String) -> Self {
        Self {
            storage_kind,
            retryable: storage_kind == StorageErrorKind::Busy,
            error_id,
            cause: None,
        }
    }
}

// Equality compares only the data preserved in operation records and on the wire.
impl PartialEq for StorageDiagnostic {
    fn eq(&self, other: &Self) -> bool {
        self.storage_kind == other.storage_kind
            && self.retryable == other.retryable
            && self.error_id == other.error_id
    }
}
impl Eq for StorageDiagnostic {}

/// Canonical domain error serializable over IPC and MCP boundaries.
#[derive(Debug, Clone, PartialEq, Eq, Error, Serialize, Deserialize)]
#[error("[{code:?}] {message}")]
pub struct DomainError {
    pub code: ErrorCode,
    pub message: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub issues: Vec<ValidationIssue>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operation_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_revision: Option<u64>,
    #[source]
    #[serde(default, flatten)]
    pub storage: Option<Box<StorageDiagnostic>>,
}

impl DomainError {
    /// Safe recovery guidance for MCP and CLI clients. Never echo untrusted input.
    pub fn recovery_hint(&self) -> &'static str {
        use ErrorCode::*;
        match self.code {
            KeywordConflict => {
                "List plugins and choose a distinct name and keyword. Check local app names too."
            }
            RevisionConflict => {
                "Read get_plugin again and use its current active_revision as expected_revision."
            }
            IdempotencyConflict => {
                "Use the original request unchanged or a fresh key for a new intent."
            }
            ValidationFailed | DuplicateKey | InvalidUtf8 | DepthExceeded | PayloadTooLarge => {
                "Check issues against get_plugin_schema, fix the indicated fields or paths and run test_plugin."
            }
            CredentialUnavailable => {
                "Unlock macOS Keychain or Windows Credential Manager. Verify DoTools before allowing access, then restart the AI client. No host action ran."
            }
            PermissionDenied | PluginLocked | BuiltinProtected | ApprovalRequired => {
                "Check read-only mode, client permissions and the plugin lock in Settings."
            }
            NotFound => "Refresh the list and verify the ID and local target still exist.",
            HostNotRunning | ProtocolMismatch => {
                "Start the matching DoTools host and reconnect this client."
            }
            Timeout | OutcomeUnknown | OperationCancelled => {
                "Check get_operation or get_activity before retrying. The action may have taken effect."
            }
            DraftExpired | DraftRevoked | DraftTakenOver => {
                "Refresh the current plugin and start a new draft."
            }
            PlatformUnsupported => {
                "Check the host OS and supported action types before editing the manifest."
            }
            QuotaExceeded if self.message.starts_with("This profile has reached") => {
                "Delete an unused AI-created shortcut or workflow before adding another one."
            }
            StorageError | QuotaExceeded => {
                "Check available space and profile permissions. Inspect the storage error ID if present."
            }
            Internal => "Check get_diagnostics and the recent run status in get_activity.",
        }
    }

    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            issues: Vec::new(),
            operation_id: None,
            current_revision: None,
            storage: None,
        }
    }

    pub fn validation(message: impl Into<String>, issues: Vec<ValidationIssue>) -> Self {
        Self {
            code: ErrorCode::ValidationFailed,
            message: message.into(),
            issues,
            operation_id: None,
            current_revision: None,
            storage: None,
        }
    }

    pub fn revision_conflict(expected: u64, current: u64) -> Self {
        Self {
            code: ErrorCode::RevisionConflict,
            message: format!(
                "revision conflict: expected revision {expected}, but current revision is {current}"
            ),
            issues: Vec::new(),
            operation_id: None,
            current_revision: Some(current),
            storage: None,
        }
    }

    pub fn approval_required(operation_id: impl Into<String>, reason: impl Into<String>) -> Self {
        Self {
            code: ErrorCode::ApprovalRequired,
            message: reason.into(),
            issues: Vec::new(),
            operation_id: Some(operation_id.into()),
            current_revision: None,
            storage: None,
        }
    }
}

pub type DomainResult<T> = Result<T, DomainError>;
