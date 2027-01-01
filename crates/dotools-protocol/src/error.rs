use serde::{Deserialize, Serialize};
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
}

impl DomainError {
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            issues: Vec::new(),
            operation_id: None,
            current_revision: None,
        }
    }

    pub fn validation(message: impl Into<String>, issues: Vec<ValidationIssue>) -> Self {
        Self {
            code: ErrorCode::ValidationFailed,
            message: message.into(),
            issues,
            operation_id: None,
            current_revision: None,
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
        }
    }

    pub fn approval_required(operation_id: impl Into<String>, reason: impl Into<String>) -> Self {
        Self {
            code: ErrorCode::ApprovalRequired,
            message: reason.into(),
            issues: Vec::new(),
            operation_id: Some(operation_id.into()),
            current_revision: None,
        }
    }
}

pub type DomainResult<T> = Result<T, DomainError>;
