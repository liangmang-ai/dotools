use crate::{ActionSink, actions::action_name};
use dotools_protocol::*;
use std::{
    collections::HashMap,
    sync::{Arc, Mutex, Weak},
    time::Duration,
};
use tokio::{
    sync::{Semaphore, watch},
    time::{Instant, sleep_until},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StepResult {
    Skipped,
    Finished(ExecutionOutcome),
}

#[derive(Debug, Clone)]
pub struct StepTrace {
    pub step_id: String,
    pub action_type: &'static str,
    pub result: StepResult,
    pub attempts: u8,
    pub error_code: Option<ErrorCode>,
}

#[derive(Debug, Clone)]
pub struct ExecutionReport {
    pub outcome: ExecutionOutcome,
    pub steps: Vec<StepTrace>,
    /// Host UI only. Never log the input, URLs, clipboard text, or the prompt.
    pub handover_message: Option<String>,
}

/// Share one executor across host invocations. Independent plugin IDs may run in parallel.
pub struct WorkflowExecutor {
    sink: Arc<dyn ActionSink>,
    platform: PlatformTarget,
    gates: Mutex<HashMap<String, Weak<Semaphore>>>,
}

impl WorkflowExecutor {
    pub fn new(sink: Arc<dyn ActionSink>, platform: PlatformTarget) -> Self {
        Self {
            sink,
            platform,
            gates: Mutex::default(),
        }
    }

    fn gate(&self, id: &str) -> Arc<Semaphore> {
        let mut gates = self.gates.lock().unwrap_or_else(|e| e.into_inner());
        gates.retain(|_, entry| entry.strong_count() != 0);
        if let Some(gate) = gates.get(id).and_then(Weak::upgrade) {
            return gate;
        }
        let gate = Arc::new(Semaphore::new(1));
        gates.insert(id.into(), Arc::downgrade(&gate));
        gate
    }

    /// Only pass a host-authorized manifest and its exact revision-bound grant set.
    /// Use PluginManager::execution_manifest to load an active version.
    pub async fn execute(
        &self,
        manifest: &PluginManifest,
        grants: &[Permission],
        input: &str,
        cancel: watch::Receiver<bool>,
    ) -> DomainResult<ExecutionReport> {
        self.execute_with_notifier(manifest, grants, input, cancel, None)
            .await
    }

    /// Keep concurrency gates shared while binding notification permissions
    /// and auditing to the requesting client for this invocation alone.
    pub async fn execute_with_notifier(
        &self,
        manifest: &PluginManifest,
        grants: &[Permission],
        input: &str,
        mut cancel: watch::Receiver<bool>,
        notifier: Option<&dyn dotools_platform::NotificationBackend>,
    ) -> DomainResult<ExecutionReport> {
        let start = Instant::now();
        validate_manifest(manifest)?;
        if manifest.runtime != PluginRuntime::Declarative
            || !manifest.platforms.contains(&self.platform)
        {
            return Err(DomainError::new(
                ErrorCode::PlatformUnsupported,
                "runtime or target platform is incompatible",
            ));
        }
        if manifest.permissions != grants {
            return Err(DomainError::new(
                ErrorCode::PermissionDenied,
                "grants do not match this revision",
            ));
        }
        let single;
        let (steps, limit_ms, concurrency) = if let Some(wf) = &manifest.workflow {
            (
                wf.steps.as_slice(),
                wf.max_duration_ms.unwrap_or(MAX_WORKFLOW_DURATION_MS),
                wf.concurrency,
            )
        } else {
            single = [WorkflowStep {
                id: "action".into(),
                name: None,
                action: manifest.action.clone().expect("validated single action"),
                when: None,
                timeout_ms: None,
                on_error: StepErrorPolicy::Stop,
                irreversible: false,
            }];
            (&single[..], MAX_STEP_TIMEOUT_MS, ConcurrencyPolicy::Reject)
        };
        // Preflight every branch before dispatching even the first irreversible action.
        let concrete = steps
            .iter()
            .map(|s| expand(&s.action, input, grants))
            .collect::<DomainResult<Vec<_>>>()?;
        let deadline = start + Duration::from_millis(limit_ms);
        let mut report = ExecutionReport {
            outcome: ExecutionOutcome::Succeeded,
            steps: Vec::new(),
            handover_message: None,
        };
        let gate = self.gate(&manifest.id);
        let _permit = match concurrency {
            ConcurrencyPolicy::Reject => gate.try_acquire().map_err(|_| {
                DomainError::new(ErrorCode::OperationCancelled, "plugin already running")
            })?,
            ConcurrencyPolicy::Queue => tokio::select! {
                biased;
                _ = cancelled(&mut cancel) => {report.outcome = ExecutionOutcome::Cancelled; return Ok(report);}
                _ = sleep_until(deadline) => return Ok(handover(report, "queue deadline exceeded")),
                permit = gate.acquire() => permit.expect("private semaphore is never closed"),
            },
        };

        'steps: for (step, action) in steps.iter().zip(concrete) {
            if *cancel.borrow() {
                report.outcome = ExecutionOutcome::Cancelled;
                break;
            }
            if Instant::now() >= deadline {
                return Ok(handover(report, "workflow deadline exceeded"));
            }
            let mut trace = StepTrace {
                step_id: step.id.clone(),
                action_type: action_name(&step.action),
                result: StepResult::Skipped,
                attempts: 0,
                error_code: None,
            };
            if !matches_condition(step.when.as_ref(), self.platform, &report.steps) {
                report.steps.push(trace);
                continue;
            }
            let attempts = match step.on_error {
                StepErrorPolicy::Retry { max_attempts } if !step.is_effective_irreversible() => {
                    max_attempts.min(MAX_RETRY_ATTEMPTS)
                }
                _ => 1,
            };
            let timeout = step.timeout_ms.unwrap_or(MAX_STEP_TIMEOUT_MS);
            let step_deadline = deadline.min(Instant::now() + Duration::from_millis(timeout));
            let outcome = loop {
                if *cancel.borrow() {
                    break ExecutionOutcome::Cancelled;
                }
                if Instant::now() >= step_deadline {
                    trace.error_code = Some(ErrorCode::Timeout);
                    break ExecutionOutcome::Failed;
                }
                trace.attempts += 1;
                // A wait has its own per-attempt timeout. Retries must share
                // the original step budget as well as the workflow deadline.
                let attempt_deadline = match &action {
                    ActionSpec::WaitWindow { timeout_ms, .. } => {
                        step_deadline.min(Instant::now() + Duration::from_millis(*timeout_ms))
                    }
                    _ => step_deadline,
                };
                let uncertain = !action.is_idempotent_for_retry()
                    && !matches!(action, ActionSpec::PromptHandover { .. });
                let result = tokio::select! {
                    biased;
                    _ = cancelled(&mut cancel) => Err(DomainError::new(ErrorCode::OperationCancelled, "cancelled")),
                    _ = sleep_until(attempt_deadline) => Err(DomainError::new(ErrorCode::Timeout, "step deadline exceeded")),
                    result = self.sink.perform_with_notifier(&action, grants, notifier) => result,
                };
                trace.error_code = result.as_ref().err().map(|e| e.code);
                let outcome = match result {
                    Ok(StepResult::Finished(outcome)) => outcome,
                    Ok(StepResult::Skipped) => {
                        report.steps.push(trace);
                        continue 'steps;
                    }
                    Err(e) => match e.code {
                        ErrorCode::OutcomeUnknown => ExecutionOutcome::OutcomeUnknown,
                        ErrorCode::OperationCancelled | ErrorCode::Timeout if uncertain => {
                            ExecutionOutcome::OutcomeUnknown
                        }
                        ErrorCode::OperationCancelled => ExecutionOutcome::Cancelled,
                        _ => ExecutionOutcome::Failed,
                    },
                };
                if outcome != ExecutionOutcome::Failed || trace.attempts >= attempts {
                    break outcome;
                }
            };
            trace.result = StepResult::Finished(outcome);
            let timed_out = trace.error_code == Some(ErrorCode::Timeout);
            report.steps.push(trace);
            match outcome {
                ExecutionOutcome::Succeeded => {}
                ExecutionOutcome::Failed if Instant::now() >= deadline => {
                    return Ok(handover(report, "workflow deadline exceeded"));
                }
                ExecutionOutcome::Failed if step.on_error == StepErrorPolicy::Skip => {}
                ExecutionOutcome::Failed
                    if timed_out || step.on_error == StepErrorPolicy::Handover =>
                {
                    return Ok(handover(report, "step failed or timed out"));
                }
                ExecutionOutcome::HandoverRequired => {
                    let message = match &action {
                        ActionSpec::PromptHandover { message } => message.as_str(),
                        _ => "manual intervention required",
                    };
                    return Ok(handover(report, message));
                }
                // In particular, never skip or retry an unconfirmed effect.
                terminal => {
                    report.outcome = terminal;
                    break;
                }
            }
        }
        Ok(report)
    }
}

fn handover(mut report: ExecutionReport, message: &str) -> ExecutionReport {
    report.outcome = ExecutionOutcome::HandoverRequired;
    report.handover_message = Some(message.into());
    report
}

async fn cancelled(rx: &mut watch::Receiver<bool>) {
    // Dropping a sender with the last value false is not a cancellation.
    if rx.wait_for(|v| *v).await.is_err() {
        std::future::pending::<()>().await;
    }
}

fn matches_condition(
    condition: Option<&StepCondition>,
    platform: PlatformTarget,
    previous: &[StepTrace],
) -> bool {
    let lookup = |id: &str| previous.iter().find(|s| s.step_id == id).map(|s| s.result);
    match condition {
        None => true,
        Some(StepCondition::Platform { platform: target }) => *target == platform,
        Some(StepCondition::StepSkipped { step_id }) => {
            lookup(step_id) == Some(StepResult::Skipped)
        }
        Some(StepCondition::StepSucceeded { step_id }) => {
            lookup(step_id) == Some(StepResult::Finished(ExecutionOutcome::Succeeded))
        }
        Some(StepCondition::StepFailed { step_id }) => {
            lookup(step_id) == Some(StepResult::Finished(ExecutionOutcome::Failed))
        }
    }
}

pub(crate) fn expand(
    action: &ActionSpec,
    input: &str,
    grants: &[Permission],
) -> DomainResult<ActionSpec> {
    permissions_cover_action(grants, action).map_err(|_| {
        DomainError::new(ErrorCode::PermissionDenied, "missing permission for action")
    })?;
    match action {
        ActionSpec::SearchTemplate {
            url_template,
            encode_query,
        } => {
            if input.len() > MAX_STRING_LEN {
                return Err(DomainError::new(
                    ErrorCode::PayloadTooLarge,
                    "search input too long",
                ));
            }
            let query = if encode_query.unwrap_or(true) {
                // Templates can insert a component into a path or custom URL,
                // where '+' is literal. Input plus signs are already %2B.
                url::form_urlencoded::byte_serialize(input.as_bytes())
                    .collect::<String>()
                    .replace('+', "%20")
            } else {
                input.to_owned()
            };
            if url_template
                .matches("{query}")
                .count()
                .saturating_mul(query.len())
                + url_template.len()
                > MAX_PLUGIN_JSON_BYTES
            {
                return Err(DomainError::new(
                    ErrorCode::PayloadTooLarge,
                    "expanded URL too long",
                ));
            }
            let url = validate_expanded_url(&url_template.replace("{query}", &query), grants)?;
            Ok(ActionSpec::OpenUrl { url: url.into() })
        }
        ActionSpec::OpenUrl { url } => {
            validate_expanded_url(url, grants)?;
            Ok(action.clone())
        }
        ActionSpec::RunPlugin { .. } | ActionSpec::InvokeTarget { .. } => Err(DomainError::new(
            ErrorCode::PermissionDenied,
            "recursive and target actions are unavailable in L1",
        )),
        _ => Ok(action.clone()),
    }
}
