use super::ForegroundWindowIdentity;
use dotools_protocol::{DomainError, DomainResult, ErrorCode};
use objc2::{
    ClassType, msg_send,
    rc::{Retained, autoreleasepool},
};
use objc2_app_kit::{NSPasteboard, NSPasteboardTypeString, NSWorkspace};

fn pasteboard() -> DomainResult<Retained<NSPasteboard>> {
    // SAFETY: +generalPasteboard takes no arguments and returns an autoreleased
    // NSPasteboard. A headless launch may return nil despite AppKit's annotation.
    let board: Option<Retained<NSPasteboard>> =
        unsafe { msg_send![NSPasteboard::class(), generalPasteboard] };
    board.ok_or_else(|| DomainError::new(ErrorCode::Internal, "pasteboard unavailable"))
}

pub(super) fn change_count() -> DomainResult<u64> {
    autoreleasepool(|_| {
        u64::try_from(pasteboard()?.changeCount())
            .map_err(|_| DomainError::new(ErrorCode::Internal, "invalid pasteboard change count"))
    })
}

fn blocked(board: &NSPasteboard) -> bool {
    let Some(types) = board.types() else {
        return true;
    };
    types.is_empty()
        || types
            .to_vec()
            .iter()
            .any(|name| super::sensitive_pasteboard_type(&name.to_string()))
}

pub(super) fn has_sensitive_marker() -> bool {
    autoreleasepool(|_| pasteboard().map_or(true, |board| blocked(&board)))
}

pub(super) fn read_text() -> DomainResult<Option<String>> {
    autoreleasepool(|_| {
        let board = pasteboard()?;
        let before = board.changeCount();
        if blocked(&board) {
            return Ok(None);
        }
        // SAFETY: NSPasteboardTypeString is an immutable AppKit constant
        // available on all supported macOS versions.
        let text = board.stringForType(unsafe { NSPasteboardTypeString });
        if board.changeCount() != before {
            return Ok(None);
        }
        Ok(text.map(|value| value.to_string()))
    })
}

pub(super) fn frontmost_app() -> Option<ForegroundWindowIdentity> {
    autoreleasepool(|_| {
        let app = NSWorkspace::sharedWorkspace().frontmostApplication()?;
        let bundle_id = app.bundleIdentifier().map(|id| id.to_string());
        let app_name = app
            .localizedName()
            .map(|name| name.to_string())
            .or_else(|| bundle_id.clone())?;
        Some(ForegroundWindowIdentity {
            pid: app.processIdentifier().try_into().ok()?,
            app_name,
            bundle_id,
        })
    })
}
