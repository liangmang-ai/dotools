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

/// Structured validation issue with JSON Path, reason, and actionable remediation hint.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ValidationIssue {
    pub path: String,
    pub code: String,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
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
    #[serde(skip_serializing_if = "Option::is_none")]
    pub operation_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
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
