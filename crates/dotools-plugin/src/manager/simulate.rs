use super::*;
use crate::{MockActionSink, StepResult, WorkflowExecutor};

impl PluginManager {
    /// All simulation uses a fresh, backend-free executor. No stored operation,
    /// usage counter, JS execution or grant mutation.
    pub async fn test_plugin(
        &self,
        client_id: &str,
        target: TestPluginTarget,
        mock_input: Option<&str>,
    ) -> DomainResult<TestPluginResult> {
        let mut result = TestPluginResult {
            valid: true,
            dry_run: true,
            preflight: PluginPreflight {
                host_checked: true,
                ..PluginPreflight::default()
            },
            issues: Vec::new(),
            detected_permissions: Vec::new(),
            requires_approval: false,
            keyword_conflicts: Vec::new(),
            step_traces: Vec::new(),
            preview_view: None,
            warnings: Vec::new(),
        };
        let stored = matches!(target, TestPluginTarget::ActivePlugin { .. });
        let mut previous = None;
        let mut needs_slot = false;
        let m = match target {
            TestPluginTarget::ActivePlugin { plugin_id } => {
                self.current_manifest(&self.get_plugin(&plugin_id)?)?
            }
            TestPluginTarget::Draft { draft_id } => {
                needs_slot = true;
                self.draft(&draft_id, client_id, None)?.1
            }
            TestPluginTarget::CandidateJson { manifest_json } => {
                match parse_strict_plugin_str(&manifest_json) {
                    Ok(m) => {
                        let existing = self.store.get_plugin(&m.id)?;
                        needs_slot = existing
                            .as_ref()
                            .is_none_or(|r| r.status == PluginStatus::Deleted);
                        if let Some(record) = existing {
                            if let Err(err) = protect(&record).and_then(|_| {
                                self.check_manual_change(client_id, &record, Some(&m))
                            }) {
                                issue(&mut result, err);
                            } else if record.origin == PluginOrigin::UserManual
                                && record.status == PluginStatus::Deleted
                            {
                                issue(
                                    &mut result,
                                    invalid("use restore_plugin to preserve manual ownership"),
                                );
                            } else if !needs_slot {
                                previous = Some(self.inspect_manifest_internal(&record)?);
                            }
                        }
                        m
                    }
                    Err(error) => {
                        // Recover minimum grants for a structurally valid but
                        // under-declared action. Never execute a rejected manifest.
                        if error
                            .issues
                            .iter()
                            .any(|i| i.code == "undeclared_permission")
                            && let Ok(mut value) =
                                serde_json::from_str::<serde_json::Value>(&manifest_json)
                            && let Some(object) = value.as_object_mut()
                        {
                            object.remove("$schema");
                            if let Ok(m) = serde_json::from_value::<PluginManifest>(value) {
                                detect(&mut result, &m);
                            }
                        }
                        issue(&mut result, error);
                        return Ok(result);
                    }
                }
            }
        };
        let inventory = self.store.plugin_inventory()?;
        result.preflight = m.preflight();
        result.preflight.host_checked = true;
        if !result.valid {
            result.preflight.block(PreflightReason::ActivationBlocked);
        }
        if needs_slot && let Err(error) = Self::check_ai_capacity(&inventory) {
            issue(&mut result, error);
        }
        detect(&mut result, &m);
        if let Err(error) = self.apps.validate(&m) {
            issue(&mut result, error);
        }
        if let Err(error) =
            allowed(&m).and_then(|_| canonical_manifest_json_and_hash(&m).map(|_| ()))
        {
            issue(&mut result, error);
        }
        let baseline = if stored { Some(&m) } else { previous.as_ref() };
        result.keyword_conflicts =
            self.conflicts(&m, baseline, &mut result.warnings, &inventory)?;
        if !result.keyword_conflicts.is_empty() {
            let error = conflict(&result.keyword_conflicts);
            issue(&mut result, error);
        }
        if m.runtime != PluginRuntime::Declarative {
            return Ok(result);
        }
        if result.detected_permissions.contains(&Permission::Notify) {
            result.warnings.push(
                "Dry run only. OS notification permission and delivery were not checked.".into(),
            );
        }
        let platform = PlatformTarget::current().unwrap_or(m.platforms[0]);
        let failure_branch = |index: usize| {
            m.workflow
                .as_ref()
                .and_then(|wf| wf.steps.get(index))
                .is_some_and(|step| matches!(step.when, Some(StepCondition::StepFailed { .. })))
        };
        const UNSIMULATED: &str = "step_failed branches are not simulated. Mock actions do not reproduce runtime failures.";
        if m.workflow
            .as_ref()
            .is_some_and(|wf| (0..wf.steps.len()).any(failure_branch))
        {
            result.warnings.push(UNSIMULATED.into());
        }
        let executor = WorkflowExecutor::new(Arc::new(MockActionSink), platform);
        let (_sender, cancel) = tokio::sync::watch::channel(false);
        match executor
            .execute(&m, &m.permissions, mock_input.unwrap_or("test"), cancel)
            .await
        {
            Err(e) => issue(&mut result, e),
            Ok(report) => {
                result.preflight.simulated = true;
                if report.outcome == ExecutionOutcome::HandoverRequired {
                    let n = report.steps.len();
                    let total = m.workflow.as_ref().map_or(1, |flow| flow.steps.len());
                    result.warnings.push(
                        dotools_protocol::HandoverProgress {
                            step: (n > 0).then_some(n),
                            remaining_steps: total.saturating_sub(n),
                            can_resume: false,
                        }
                        .guidance(),
                    );
                }
                for (idx, (step, action)) in report.steps.into_iter().zip(actions(&m)).enumerate() {
                    let required_permissions = derive_action_permissions(action);
                    let mut warnings = Vec::new();
                    if required_permissions.iter().any(Permission::is_high_risk) {
                        warnings.push("Run high-risk actions from the local launcher.".into());
                    }
                    let simulated_effect = match step.result {
                        StepResult::Skipped if failure_branch(idx) => {
                            warnings.push(UNSIMULATED.into());
                            "failure branch not simulated"
                        }
                        StepResult::Skipped => "skipped by condition",
                        StepResult::Finished(ExecutionOutcome::HandoverRequired) => {
                            "would request manual handover"
                        }
                        _ => "simulated without dispatch",
                    };
                    result.step_traces.push(MockStepTrace {
                        step_id: step.step_id,
                        action_type: step.action_type.into(),
                        simulated_effect: simulated_effect.into(),
                        required_permissions,
                        warnings,
                    });
                }
                result.preview_view = Some(ViewSpec::Detail {
                    title: "Dry run".into(),
                    body: format!("{} simulated steps", result.step_traces.len()),
                    metadata: result
                        .step_traces
                        .iter()
                        .map(|s| (s.step_id.clone(), s.action_type.clone()))
                        .collect(),
                    actions: Vec::new(),
                });
            }
        }
        Ok(result)
    }
}

fn detect(result: &mut TestPluginResult, m: &PluginManifest) {
    result.warnings.extend(m.runtime_warnings());
    let mut permissions = actions(m)
        .flat_map(derive_action_permissions)
        .collect::<Vec<_>>();
    if m.triggers
        .iter()
        .any(|t| matches!(t, TriggerSpec::Clipboard { .. }))
    {
        permissions.push(Permission::ClipboardRead);
    }
    if m.runtime != PluginRuntime::Declarative {
        permissions.extend(m.permissions.iter().cloned());
    }
    for p in permissions {
        if !result.detected_permissions.contains(&p) {
            result.detected_permissions.push(p);
        }
    }
    if m.has_high_risk_permissions()
        || result
            .detected_permissions
            .iter()
            .any(Permission::is_high_risk)
    {
        result
            .warnings
            .push("Run high-risk actions from the local launcher.".into());
    }
}

fn issue(result: &mut TestPluginResult, e: DomainError) {
    result.valid = false;
    result.preflight.block(match e.code {
        ErrorCode::KeywordConflict => PreflightReason::KeywordConflict,
        ErrorCode::PlatformUnsupported => PreflightReason::PlatformUnsupported,
        _ if result.preflight.triggers.is_empty() => PreflightReason::ManifestInvalid,
        _ => PreflightReason::ActivationBlocked,
    });
    if e.issues.is_empty() {
        result.issues.push(ValidationIssue::new(
            "$",
            format!("{:?}", e.code),
            e.message,
            None,
        ));
    } else {
        result.issues.extend(e.issues);
    }
}
