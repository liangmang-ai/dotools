use crate::StepResult;
use async_trait::async_trait;
use dotools_platform::{ClipboardBackend, NotificationBackend, PlatformActions};
use dotools_protocol::*;
use std::{path::Path, sync::Arc, time::Duration};

/// Receives a validated, concrete action (templates are expanded by the executor).
/// Implementations must yield during waits, and report ambiguous dispatch as OutcomeUnknown.
#[async_trait]
pub trait ActionSink: Send + Sync {
    async fn perform(&self, action: &ActionSpec, grants: &[Permission])
    -> DomainResult<StepResult>;

    /// A host may bind a caller-specific notifier for one run. Simulation sinks
    /// continue to perform only their own simulated actions.
    async fn perform_with_notifier(
        &self,
        action: &ActionSpec,
        grants: &[Permission],
        _notifier: Option<&dyn NotificationBackend>,
    ) -> DomainResult<StepResult> {
        self.perform(action, grants).await
    }
}

/// No backend handles, filesystem access, timers, network, or user interaction.
#[derive(Default)]
pub struct MockActionSink;

#[async_trait]
impl ActionSink for MockActionSink {
    async fn perform(&self, action: &ActionSpec, _: &[Permission]) -> DomainResult<StepResult> {
        Ok(StepResult::Finished(match action {
            ActionSpec::PromptHandover { .. } => ExecutionOutcome::HandoverRequired,
            ActionSpec::RunPlugin { .. }
            | ActionSpec::InvokeTarget { .. }
            | ActionSpec::SearchTemplate { .. } => return Err(unsupported()),
            _ => ExecutionOutcome::Succeeded,
        }))
    }
}

pub use dotools_platform::RunningAppControl;

pub struct PlatformActionSink {
    apps: crate::AppCatalog,
    actions: Arc<dyn PlatformActions>,
    notifications: Arc<dyn NotificationBackend>,
    clipboard: Arc<dyn ClipboardBackend>,
    running: Option<Arc<dyn RunningAppControl>>,
}

impl PlatformActionSink {
    pub fn new(
        actions: Arc<dyn PlatformActions>,
        notifications: Arc<dyn NotificationBackend>,
        clipboard: Arc<dyn ClipboardBackend>,
    ) -> Self {
        Self {
            apps: crate::AppCatalog::default(),
            actions,
            notifications,
            clipboard,
            running: None,
        }
    }

    pub fn with_app_catalog(mut self, apps: crate::AppCatalog) -> Self {
        self.apps = apps;
        self
    }

    pub fn with_running_app_control(mut self, running: Arc<dyn RunningAppControl>) -> Self {
        self.running = Some(running);
        self
    }
}

fn unsupported() -> DomainError {
    DomainError::new(
        ErrorCode::PlatformUnsupported,
        "action is not a concrete L1 operation",
    )
}

// The OS may accept a request even when it cannot report authorization.
fn can_attempt_notification(status: NotificationPermissionStatus) -> bool {
    matches!(
        status,
        NotificationPermissionStatus::Granted | NotificationPermissionStatus::NotDetermined
    )
}

async fn blocking<T: Send + 'static>(
    job: impl FnOnce() -> DomainResult<T> + Send + 'static,
) -> DomainResult<T> {
    tokio::task::spawn_blocking(job)
        .await
        .map_err(|_| DomainError::new(ErrorCode::OutcomeUnknown, "platform task interrupted"))?
}

fn scoped_path(path: &str, grants: &[Permission]) -> DomainResult<String> {
    let denied = || {
        DomainError::new(
            ErrorCode::PermissionDenied,
            "path is outside approved roots",
        )
    };
    if !Path::new(path).is_absolute() {
        return Err(denied());
    }
    let resolved = std::fs::canonicalize(path)
        .map_err(|_| DomainError::new(ErrorCode::NotFound, "path unavailable"))?;
    dotools_platform::apps::validate_document_path(path)?;
    dotools_platform::apps::validate_document_path(&resolved.to_string_lossy())?;
    let permitted = grants.iter().any(|p| match p {
        Permission::OpenPath { allowed_roots } => allowed_roots.iter().any(|root| {
            Path::new(root).is_absolute()
                && std::fs::canonicalize(root).is_ok_and(|base| resolved.starts_with(base))
        }),
        _ => false,
    });
    if !permitted {
        return Err(denied());
    }
    resolved
        .into_os_string()
        .into_string()
        .map_err(|_| denied())
}

#[async_trait]
impl ActionSink for PlatformActionSink {
    async fn perform(
        &self,
        action: &ActionSpec,
        grants: &[Permission],
    ) -> DomainResult<StepResult> {
        self.perform_with_notifier(action, grants, None).await
    }

    async fn perform_with_notifier(
        &self,
        action: &ActionSpec,
        grants: &[Permission],
        notifier: Option<&dyn NotificationBackend>,
    ) -> DomainResult<StepResult> {
        permissions_cover_action(grants, action).map_err(|_| {
            DomainError::new(ErrorCode::PermissionDenied, "action outside approved scope")
        })?;
        let platform = self.actions.clone();
        tracing::debug!(action = action_name(action), "dispatching platform action");
        match action {
            ActionSpec::OpenUrl { url } => {
                let url = validate_expanded_url(url, grants)?;
                blocking(move || platform.open_url(url.as_str())).await?;
            }
            ActionSpec::OpenPath { path } => {
                let path = path.clone();
                let grants = grants.to_vec();
                blocking(move || platform.open_path(&scoped_path(&path, &grants)?)).await?;
            }
            ActionSpec::LaunchApp {
                app_id,
                args,
                if_running,
            } => {
                let app = self.apps.lookup_for_launch(app_id, args)?;
                let (id, args, policy) = (app.path.clone(), args.clone(), *if_running);
                let probe = platform.clone();
                if !blocking(move || probe.is_app_running(&app)).await? {
                    blocking(move || platform.launch_app(&id, &args)).await?;
                } else if policy == IfRunningPolicy::Skip {
                    return Ok(StepResult::Skipped);
                } else if let Some(control) = self.running.clone() {
                    let result = blocking(move || match policy {
                        IfRunningPolicy::Focus => control.focus(&id),
                        IfRunningPolicy::LaunchNew => control.launch_new(&id, &args),
                        IfRunningPolicy::Skip => unreachable!(),
                    })
                    .await;
                    if matches!(&result, Err(e) if e.code == ErrorCode::PlatformUnsupported) {
                        return Ok(StepResult::Finished(ExecutionOutcome::HandoverRequired));
                    }
                    result?;
                } else {
                    return Ok(StepResult::Finished(ExecutionOutcome::HandoverRequired));
                }
            }
            ActionSpec::Delay { duration_ms } => {
                tokio::time::sleep(Duration::from_millis(*duration_ms)).await
            }
            ActionSpec::WaitWindow {
                app_or_title,
                timeout_ms,
            } => {
                let wait = async {
                    loop {
                        let (probe, key) = (platform.clone(), app_or_title.clone());
                        if blocking(move || probe.is_window_running(&key)).await? {
                            break Ok(());
                        }
                        tokio::time::sleep(Duration::from_millis(100)).await;
                    }
                };
                tokio::time::timeout(Duration::from_millis(*timeout_ms), wait)
                    .await
                    .map_err(|_| {
                        DomainError::new(ErrorCode::Timeout, "window did not become ready")
                    })??;
            }
            ActionSpec::Notify { title, body } => {
                let notifier = notifier.unwrap_or(self.notifications.as_ref());
                if !can_attempt_notification(notifier.permission_status().await) {
                    return Err(DomainError::new(
                        ErrorCode::PermissionDenied,
                        "notification permission unavailable",
                    ));
                }
                let receipt = notifier.send_now(title, body, None).await?;
                // Native backends can return a negative receipt without a transport error.
                // Preserve a stable step code without exposing OS-provided details.
                return match receipt.status {
                    OccurrenceStatus::OutcomeUnknown => Err(DomainError::new(
                        ErrorCode::OutcomeUnknown,
                        "notification submission could not be confirmed",
                    )),
                    _ if !can_attempt_notification(receipt.permission_status) => {
                        Err(DomainError::new(
                            ErrorCode::PermissionDenied,
                            "notification permission unavailable",
                        ))
                    }
                    OccurrenceStatus::Submitted | OccurrenceStatus::Delivered => {
                        Ok(StepResult::Finished(ExecutionOutcome::Succeeded))
                    }
                    _ => Err(DomainError::new(
                        ErrorCode::Internal,
                        "notification submission failed",
                    )),
                };
            }
            ActionSpec::ClipboardSet { text } => {
                let (clipboard, text) = (self.clipboard.clone(), text.clone());
                blocking(move || clipboard.write_text(&text)).await?;
            }
            ActionSpec::PromptHandover { .. } => {
                return Ok(StepResult::Finished(ExecutionOutcome::HandoverRequired));
            }
            _ => return Err(unsupported()),
        }
        Ok(StepResult::Finished(ExecutionOutcome::Succeeded))
    }
}

pub(crate) fn action_name(action: &ActionSpec) -> &'static str {
    match action {
        ActionSpec::OpenUrl { .. } => "open_url",
        ActionSpec::OpenPath { .. } => "open_path",
        ActionSpec::LaunchApp { .. } => "launch_app",
        ActionSpec::SearchTemplate { .. } => "search_template",
        ActionSpec::Delay { .. } => "delay",
        ActionSpec::WaitWindow { .. } => "wait_window",
        ActionSpec::Notify { .. } => "notify",
        ActionSpec::ClipboardSet { .. } => "clipboard_set",
        ActionSpec::PromptHandover { .. } => "prompt_handover",
        ActionSpec::RunPlugin { .. } => "run_plugin",
        ActionSpec::InvokeTarget { .. } => "invoke_target",
    }
}
