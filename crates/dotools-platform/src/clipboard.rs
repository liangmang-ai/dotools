use dotools_protocol::{DomainError, DomainResult, ErrorCode};

/// Snapshot of the foreground window captured before DoTools takes focus (PRD §3.1, §5.1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForegroundWindowIdentity {
    pub pid: u32,
    pub app_name: String,
}

/// Result of attempting safe clipboard paste into the previously active application.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PasteOutcome {
    PastedToVerifiedTarget,
    CopiedOnlyTargetChangedOrUnavailable,
}

pub trait ClipboardBackend: Send + Sync {
    fn read_text(&self) -> DomainResult<Option<String>>;
    fn write_text(&self, text: &str) -> DomainResult<()>;
    /// Returns true if OS clipboard contains sensitive/excluded metadata markers
    /// (e.g., Windows `CanIncludeInClipboardHistory` = 0 or `ExcludeClipboardContentFromMonitorProcessing`).
    fn has_sensitive_exclusion_marker(&self) -> bool;
    fn capture_foreground_window(&self) -> Option<ForegroundWindowIdentity>;
    fn verify_and_paste(
        &self,
        text: &str,
        expected_target: Option<&ForegroundWindowIdentity>,
    ) -> DomainResult<PasteOutcome>;
}

#[derive(Debug, Default, Clone)]
pub struct OsClipboardBackend;

impl ClipboardBackend for OsClipboardBackend {
    fn read_text(&self) -> DomainResult<Option<String>> {
        let mut cb = arboard::Clipboard::new().map_err(|e| {
            DomainError::new(ErrorCode::Internal, format!("clipboard open failed: {e}"))
        })?;
        match cb.get_text() {
            Ok(text) => Ok(Some(text)),
            Err(arboard::Error::ContentNotAvailable) => Ok(None),
            Err(e) => Err(DomainError::new(
                ErrorCode::Internal,
                format!("clipboard read failed: {e}"),
            )),
        }
    }

    fn write_text(&self, text: &str) -> DomainResult<()> {
        let mut cb = arboard::Clipboard::new().map_err(|e| {
            DomainError::new(ErrorCode::Internal, format!("clipboard open failed: {e}"))
        })?;
        cb.set_text(text.to_string()).map_err(|e| {
            DomainError::new(ErrorCode::Internal, format!("clipboard write failed: {e}"))
        })
    }

    fn has_sensitive_exclusion_marker(&self) -> bool {
        // Platform-specific clipboard exclusion format checks live here:
        // Windows: CanIncludeInClipboardHistory / ExcludeClipboardContentFromMonitorProcessing
        // macOS: org.nspasteboard.ConcealedType / org.nspasteboard.TransientType
        false
    }

    fn capture_foreground_window(&self) -> Option<ForegroundWindowIdentity> {
        None
    }

    fn verify_and_paste(
        &self,
        text: &str,
        expected_target: Option<&ForegroundWindowIdentity>,
    ) -> DomainResult<PasteOutcome> {
        // Always copy first; only send synthetic paste when target identity is verified (PRD §5.1 / C03).
        self.write_text(text)?;
        let Some(expected) = expected_target else {
            return Ok(PasteOutcome::CopiedOnlyTargetChangedOrUnavailable);
        };
        let current = self.capture_foreground_window();
        if current.as_ref() != Some(expected) {
            return Ok(PasteOutcome::CopiedOnlyTargetChangedOrUnavailable);
        }
        Ok(PasteOutcome::CopiedOnlyTargetChangedOrUnavailable)
    }
}
