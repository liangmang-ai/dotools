use super::AppService;
use dotools_platform::ClipboardBackend;
use dotools_protocol::{
    ClipboardEntry, ClipboardPolicy, DomainError, DomainResult, ErrorCode, sha256_hex,
};
use dotools_storage::Storage;
use std::sync::MutexGuard;

const POLICY_KEY: &str = "clipboard_policy";

#[derive(Default)]
pub(super) struct Capture {
    policy: ClipboardPolicy,
    epoch: u64,
    seen: Option<Stamp>,
}

#[derive(PartialEq, Eq)]
enum Stamp {
    Empty,
    Text(String),
}

impl Stamp {
    fn current(clipboard: &dyn ClipboardBackend) -> DomainResult<Self> {
        if clipboard.has_sensitive_exclusion_marker() {
            return Ok(Self::Empty);
        }
        Ok(Self::from_text(clipboard.read_text()?.as_deref()))
    }

    fn from_text(text: Option<&str>) -> Self {
        match text {
            Some(text) => Self::Text(sha256_hex(text.as_bytes())),
            None => Self::Empty,
        }
    }
}

impl Capture {
    pub(super) fn restore(
        storage: &Storage,
        clipboard: &dyn ClipboardBackend,
    ) -> DomainResult<Self> {
        let policy = match storage.get_host_setting(POLICY_KEY)? {
            None => ClipboardPolicy::default(),
            Some(raw) => serde_json::from_str(&raw).unwrap_or_else(|_| {
                // A damaged preference must neither opt the user in nor erase their history.
                tracing::warn!("invalid clipboard policy, suspending capture and retention");
                ClipboardPolicy {
                    retention_days: None,
                    ..ClipboardPolicy::default()
                }
            }),
        };
        if let Err(err) = storage.prune_expired_clipboard(&policy) {
            tracing::warn!("startup clipboard retention sweep failed: {err}");
        }
        let mut capture = Self::default();
        capture.update(policy, clipboard);
        Ok(capture)
    }

    fn active(&self) -> bool {
        self.policy.enabled && !self.policy.paused
    }

    fn update(&mut self, policy: ClipboardPolicy, clipboard: &dyn ClipboardBackend) {
        let was_active = self.active();
        self.policy = policy;
        self.epoch = self.epoch.wrapping_add(1);
        if !self.active() {
            self.seen = None;
        } else if !was_active {
            // Never persist the pre-consent contents. If the OS is busy, the
            // first successful read must establish the baseline instead.
            self.seen = Stamp::current(clipboard).ok();
        }
    }
}

impl AppService {
    fn capture(&self) -> DomainResult<MutexGuard<'_, Capture>> {
        self.clipboard_capture
            .lock()
            .map_err(|_| DomainError::new(ErrorCode::Internal, "clipboard capture lock poisoned"))
    }

    pub fn clipboard_policy(&self) -> ClipboardPolicy {
        self.capture()
            .map(|state| state.policy.clone())
            .unwrap_or_default()
    }

    pub fn set_clipboard_policy(&self, policy: ClipboardPolicy) -> DomainResult<()> {
        let mut state = self.capture()?;
        let value = serde_json::to_string(&policy).map_err(|err| {
            DomainError::new(
                ErrorCode::Internal,
                format!("cannot encode clipboard policy: {err}"),
            )
        })?;
        // Publish only after the durable setting and its content-free audit record commit.
        self.storage.set_host_setting_with_audit(
            POLICY_KEY,
            &value,
            "host_ui",
            "set_clipboard_policy",
            &serde_json::json!({ "enabled": policy.enabled, "paused": policy.paused }),
        )?;
        state.update(policy, self.clipboard.as_ref());
        if let Err(err) = self.storage.prune_expired_clipboard(&state.policy) {
            tracing::warn!("clipboard retention sweep on policy change failed: {err}");
        }
        Ok(())
    }

    /// Runs clipboard expiration sweep independent of new captures.
    pub fn prune_expired_clipboard_now(&self) -> DomainResult<usize> {
        let state = self.capture()?;
        self.storage.prune_expired_clipboard(&state.policy)
    }

    pub fn poll_clipboard_once(&self) -> DomainResult<Option<ClipboardEntry>> {
        let epoch = {
            let state = self.capture()?;
            if !state.active() {
                return Ok(None);
            }
            state.epoch
        };
        if self.clipboard.has_sensitive_exclusion_marker() {
            return Ok(None);
        }
        let source_app = self
            .clipboard
            .capture_foreground_window()
            .map(|f| f.app_name);
        let text = self.clipboard.read_text()?;
        let stamp = Stamp::from_text(text.as_deref());

        // Discard a read that overlapped a policy change, even if capture has
        // already resumed. Freeze the policy through the database commit.
        let mut state = self.capture()?;
        if state.epoch != epoch || state.seen.as_ref() == Some(&stamp) {
            return Ok(None);
        }
        if state.seen.replace(stamp).is_none() {
            return Ok(None);
        }
        let Some(text) = text else {
            return Ok(None);
        };
        self.storage
            .record_text_clipboard(&state.policy, &text, source_app)
    }
}
