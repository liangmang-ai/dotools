//! User-facing text for launcher actions. Keep IPC and service messages intact.
use crate::state::LauncherView;
use dotools_protocol::{
    DomainError, ErrorCode, ExecutionOutcome, ItemKind, NotificationPermissionStatus,
};

pub(crate) const MISSING_FIELDS: &str = "form.missing_fields";
pub(crate) const HTTPS_ONLY: &str = "form.https_only";

pub(crate) fn footer(view: LauncherView) -> String {
    match view {
        LauncherView::Search => String::new(),
        LauncherView::QuickShortcutForm => crate::messages::create_keys().into(),
        LauncherView::Clipboard => crate::messages::clipboard_keys().into(),
        LauncherView::Reminders => crate::messages::reminder_keys().into(),
        _ => crate::messages::page_keys().into(),
    }
}

pub(crate) fn notification_permission(status: NotificationPermissionStatus) -> &'static str {
    match status {
        NotificationPermissionStatus::NotDetermined => crate::messages::undecided(),
        NotificationPermissionStatus::Granted => crate::messages::granted(),
        NotificationPermissionStatus::Denied => crate::messages::denied(),
        NotificationPermissionStatus::Unavailable => crate::messages::unavailable(),
    }
}

pub(crate) fn activation(
    kind: ItemKind,
    title: &str,
    outcome: ExecutionOutcome,
    detail: &str,
) -> String {
    match outcome {
        ExecutionOutcome::Succeeded => match kind {
            ItemKind::Calculator | ItemKind::BuiltinCommand | ItemKind::Clipboard => {
                crate::messages::copied().into()
            }
            ItemKind::Application => crate::messages::launched(title),
            ItemKind::File | ItemKind::Directory => crate::messages::opened(title),
            _ => crate::messages::executed(title),
        },
        ExecutionOutcome::HandoverRequired => crate::messages::manual(detail),
        ExecutionOutcome::Cancelled => crate::messages::cancelled().into(),
        ExecutionOutcome::OutcomeUnknown => crate::messages::uncertain().into(),
        ExecutionOutcome::Failed => crate::messages::failed(title),
    }
}

pub(crate) fn error(error: &DomainError) -> &str {
    if error.message == dotools_core::MCP_MOVE_TO_APPLICATIONS {
        return crate::messages::move_to_apps();
    }
    match error.message.as_str() {
        MISSING_FIELDS => return crate::messages::missing_fields(),
        HTTPS_ONLY => return crate::messages::https_only(),
        _ => {}
    }
    error_code(error.code)
}

pub(crate) fn error_code(code: ErrorCode) -> &'static str {
    use ErrorCode::*;
    match code {
        ValidationFailed | InvalidUtf8 | DuplicateKey => crate::messages::invalid_input(),
        PayloadTooLarge | DepthExceeded => crate::messages::too_large(),
        RevisionConflict | IdempotencyConflict => crate::messages::conflict(),
        PermissionDenied => crate::messages::denied_hint(),
        CredentialUnavailable => crate::messages::vault_error(),
        ApprovalRequired => crate::messages::expired_action(),
        DraftExpired | DraftRevoked | DraftTakenOver => crate::messages::invalid_draft(),
        KeywordConflict => crate::messages::duplicate_keyword(),
        PluginLocked => crate::messages::locked(),
        BuiltinProtected => crate::messages::protected(),
        NotFound => crate::messages::not_found(),
        HostNotRunning => crate::messages::offline(),
        ProtocolMismatch => crate::messages::mismatch(),
        OperationCancelled => crate::messages::cancelled(),
        Timeout => crate::messages::timeout(),
        OutcomeUnknown => crate::messages::uncertain(),
        PlatformUnsupported => crate::messages::unsupported(),
        QuotaExceeded => crate::messages::quota(),
        StorageError => crate::messages::storage(),
        Internal => crate::messages::internal_error(),
    }
}
