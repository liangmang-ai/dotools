use super::AppService;
use dotools_platform::ClipboardBackend;
use dotools_protocol::{
    ClipboardEntry, ClipboardPolicy, DomainError, DomainResult, ErrorCode, sha256_hex,
};
use dotools_storage::Storage;
use std::sync::{Arc, MutexGuard};

const POLICY_KEY: &str = "clipboard_policy";

#[derive(Default)]
pub(super) struct Capture {
    policy: ClipboardPolicy,
    epoch: u64,
    seen: Option<Stamp>,
    retry: Option<Retry>,
}

// Never keep failed clipboard contents in memory between polls.
struct Retry {
    stamp: Stamp,
    reason: (ErrorCode, Option<dotools_protocol::StorageErrorKind>),
    wait: Wait,
}

enum Wait {
    Quota(u64),
    Backoff {
        until: tokio::time::Instant,
        seconds: u64,
    },
}

impl Retry {
    fn waiting(&self, count: Option<u64>, quota_epoch: u64) -> bool {
        if let Stamp::Generation(n) = self.stamp
            && count != Some(n)
        {
            return false;
        }
        match self.wait {
            Wait::Quota(epoch) => epoch == quota_epoch,
            Wait::Backoff { until, .. } => tokio::time::Instant::now() < until,
        }
    }
}

#[derive(PartialEq, Eq)]
enum Stamp {
    Generation(u64),
    Empty,
    Text(String),
}

impl Stamp {
    fn current(clipboard: &dyn ClipboardBackend) -> DomainResult<Self> {
        if let Some(n) = clipboard.change_count()? {
            return Ok(Self::Generation(n));
        }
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
                    max_storage_bytes: u64::MAX,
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
        self.retry = None;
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

    /// Returns a snapshot of the active capture and retention policy.
    pub fn clipboard_policy(&self) -> ClipboardPolicy {
        self.capture()
            .map(|state| state.policy.clone())
            .unwrap_or_default()
    }

    /// Persists and audits the policy before publishing the change to clipboard capture.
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
        let was_active = state.active();
        state.update(policy, self.clipboard.as_ref());
        if state.active() != was_active {
            self.clipboard_changes.send_replace(());
        }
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

    /// Run OS reads and SQLite work sequentially on the blocking pool, away
    /// from the reminder scheduler. A delayed poll must not create a backlog.
    pub(super) async fn run_clipboard(
        self: Arc<Self>,
        mut shutdown: tokio::sync::watch::Receiver<bool>,
    ) {
        use tokio::time::{Duration, Instant, MissedTickBehavior, interval_at, sleep_until};

        let period = Duration::from_secs(300);
        let mut prune = interval_at(Instant::now() + period, period);
        // AppKit checks changeCount without reading pasteboard contents.
        let poll_period = Duration::from_millis(if cfg!(target_os = "macos") { 300 } else { 1500 });
        let mut changes = self.clipboard_changes.subscribe();
        let mut next_poll = Instant::now();
        prune.set_missed_tick_behavior(MissedTickBehavior::Skip);
        while !*shutdown.borrow() {
            let active = self.capture().is_ok_and(|state| state.active());
            let sweep = tokio::select! {
                biased;
                _ = shutdown.changed() => break,
                _ = changes.changed() => {
                    // Enabling capture already established a consent baseline.
                    // Check for a new copy immediately when capture resumes.
                    next_poll = Instant::now();
                    continue;
                }
                _ = prune.tick() => true,
                _ = sleep_until(next_poll), if active => false,
            };
            let svc = self.clone();
            let result = tokio::task::spawn_blocking(move || {
                if sweep {
                    svc.prune_expired_clipboard_now().map(|_| ())
                } else {
                    svc.poll_clipboard_once().map(|_| ())
                }
            })
            .await;
            match result {
                Ok(Ok(())) => {}
                Ok(Err(err)) => tracing::warn!("clipboard monitor failed: {err}"),
                // Let the supervisor report the interruption and apply backoff.
                Err(_) => return,
            }
            if !sweep {
                next_poll = Instant::now() + poll_period;
            }
        }
    }

    /// Checks for new allowed text and stores it if eligible. OS and storage calls block.
    pub fn poll_clipboard_once(&self) -> DomainResult<Option<ClipboardEntry>> {
        let (epoch, last_count) = {
            let state = self.capture()?;
            if !state.active() {
                return Ok(None);
            }
            let count = match state.seen {
                Some(Stamp::Generation(n)) => Some(n),
                _ => None,
            };
            (state.epoch, count)
        };
        let count = self.clipboard.change_count()?;
        if count.is_some() && count == last_count {
            return Ok(None);
        }
        let quota_epoch = self.storage.clipboard_quota_epoch();
        if self
            .capture()?
            .retry
            .as_ref()
            .is_some_and(|r| r.waiting(count, quota_epoch))
        {
            return Ok(None);
        }
        let (source_app, text, switched) = if self.clipboard.has_sensitive_exclusion_marker() {
            (None, None, false)
        } else {
            let app = self.clipboard.capture_foreground_window();
            let text = self.clipboard.read_text()?;
            let switched = app != self.clipboard.capture_foreground_window();
            (app, text, switched)
        };
        let stamp = if let Some(n) = count {
            if self.clipboard.change_count()? != Some(n) {
                return Ok(None);
            }
            Stamp::Generation(n)
        } else {
            Stamp::from_text(text.as_deref())
        };

        // Discard a read that overlapped a policy change, even if capture has
        // already resumed. Freeze the policy through the database commit.
        let mut state = self.capture()?;
        if state.epoch != epoch || state.seen.as_ref() == Some(&stamp) {
            return Ok(None);
        }
        let retry = state.retry.take().filter(|r| r.stamp == stamp);
        let previous = state.seen.replace(stamp);
        // Consume an ambiguous generation without storing it. Retrying it
        // later would incorrectly attribute it to the newly focused app.
        if previous.is_none() || switched {
            return Ok(None);
        }
        let Some(text) = text else {
            return Ok(None);
        };
        if let Some(app) = &source_app
            && (state.policy.excludes_app(&app.app_name)
                || app
                    .bundle_id
                    .as_deref()
                    .is_some_and(|id| state.policy.excludes_app(id)))
        {
            return Ok(None);
        }
        let result = self.storage.record_text_clipboard(
            &state.policy,
            &text,
            source_app.map(|app| app.app_name),
        );
        // A single-item limit is permanent for this copy. Other failures keep
        // the generation eligible without rereading it at polling frequency.
        if let Err(error) = &result
            && text.len() as u64 <= state.policy.max_single_item_bytes
        {
            let reason = (error.code, error.storage.as_ref().map(|d| d.storage_kind));
            let retry = retry.filter(|old| old.reason == reason);
            let blocked = error.code == ErrorCode::QuotaExceeded
                && self
                    .storage
                    .clipboard_stats(&state.policy)
                    .is_ok_and(|stats| {
                        stats.pinned_bytes.saturating_add(text.len() as u64)
                            > state.policy.max_storage_bytes
                    });
            let wait = if blocked {
                Wait::Quota(quota_epoch)
            } else {
                let seconds = match retry.as_ref().map(|r| &r.wait) {
                    Some(Wait::Backoff { seconds, .. }) => (seconds * 2).min(60),
                    _ => 1,
                };
                Wait::Backoff {
                    until: tokio::time::Instant::now() + std::time::Duration::from_secs(seconds),
                    seconds,
                }
            };
            let stamp = state.seen.take().expect("installed clipboard stamp");
            state.retry = Some(Retry {
                stamp,
                reason,
                wait,
            });
            state.seen = previous;
            // The monitor already logged this failure for the same copy.
            if retry.is_some() {
                return Ok(None);
            }
        }
        result
    }
}
