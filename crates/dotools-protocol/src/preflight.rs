//! Structured plugin capability information shared by the launcher, CLI and MCP.
//! No trigger payloads, file names, mock input or credentials belong in this report.
use crate::{
    ActionSpec, Permission, PluginManifest, PluginRuntime, TriggerSpec, supported_document_type,
};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PreflightReason {
    JsDisabled,
    ExternalRuntimeDisabled,
    PlatformUnsupported,
    ActionUnsupported,
    RegexUnsupported,
    HotkeyUnsupported,
    ClipboardUnsupported,
    ManifestInvalid,
    KeywordConflict,
    ActivationBlocked,
}

impl PreflightReason {
    pub fn next_step(self) -> &'static str {
        match self {
            Self::JsDisabled => {
                "Use a declarative action such as open_url, or test JavaScript offline with the render method of dotools-plugin-worker."
            }
            Self::ExternalRuntimeDisabled => {
                "Use a declarative action instead of an external program."
            }
            Self::PlatformUnsupported => {
                "Choose a supported host platform or change the platform-specific action."
            }
            Self::ActionUnsupported => {
                "Use a supported declarative action without launch arguments, shell commands or unsupported document types."
            }
            Self::RegexUnsupported | Self::HotkeyUnsupported | Self::ClipboardUnsupported => {
                "Use a keyword or prefix trigger."
            }
            Self::ManifestInvalid => "Correct the manifest issues and run test_plugin again.",
            Self::KeywordConflict => {
                "Choose a different keyword or alias, then run test_plugin again."
            }
            Self::ActivationBlocked => "Check the reported issues before activation.",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TriggerAvailability {
    /// Zero-based index into the submitted triggers array, including duplicates.
    pub index: usize,
    pub kind: String,
    /// The host implements this trigger kind, independent of the runtime.
    pub supported: bool,
    /// Trigger support and plugin activation checks both passed.
    pub available: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason_code: Option<PreflightReason>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_step: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginPreflight {
    /// Offline checks cover only host capabilities. Writes recheck the live profile and permissions.
    pub activatable: bool,
    pub host_checked: bool,
    /// The mock executor completed. Real effects are never dispatched during preflight.
    pub simulated: bool,
    pub triggers: Vec<TriggerAvailability>,
    pub reason_codes: Vec<PreflightReason>,
    pub next_steps: Vec<String>,
}

impl PluginPreflight {
    fn note(&mut self, reason: PreflightReason) {
        if !self.reason_codes.contains(&reason) {
            self.reason_codes.push(reason);
        }
        let step = reason.next_step();
        if !self.next_steps.iter().any(|s| s == step) {
            self.next_steps.push(step.into());
        }
    }

    pub fn block(&mut self, reason: PreflightReason) {
        self.activatable = false;
        for trigger in &mut self.triggers {
            if trigger.available {
                trigger.available = false;
                trigger.reason_code = Some(reason);
                trigger.next_step = Some(reason.next_step().into());
            }
        }
        self.note(reason);
    }
}

impl PluginManifest {
    /// Static capability checks for a validated manifest. Does not open any files,
    /// register triggers, query local inventory, or attempt to run the plugin.
    pub fn preflight(&self) -> PluginPreflight {
        use PreflightReason::*;
        let mut result = PluginPreflight {
            activatable: true,
            ..PluginPreflight::default()
        };
        for (index, trigger) in self.triggers.iter().enumerate() {
            let (kind, reason_code) = match trigger {
                TriggerSpec::Keyword { .. } => ("keyword", None),
                TriggerSpec::Prefix { .. } => ("prefix", None),
                TriggerSpec::Regex { .. } => ("regex", Some(RegexUnsupported)),
                TriggerSpec::Hotkey { .. } => ("hotkey", Some(HotkeyUnsupported)),
                TriggerSpec::Clipboard { .. } => ("clipboard", Some(ClipboardUnsupported)),
            };
            if let Some(reason) = reason_code {
                result.note(reason);
            }
            result.triggers.push(TriggerAvailability {
                index,
                kind: kind.into(),
                supported: reason_code.is_none(),
                available: reason_code.is_none(),
                reason_code,
                next_step: reason_code.map(|r| r.next_step().into()),
            });
        }
        match self.runtime {
            PluginRuntime::Js => result.block(JsDisabled),
            PluginRuntime::Stdio => result.block(ExternalRuntimeDisabled),
            PluginRuntime::Declarative => {}
        }
        if self.require_current_platform().is_err() {
            result.block(PlatformUnsupported);
        }
        if self.permissions.iter().any(|p| match p {
            Permission::LaunchApp { allowed_args, .. } => !allowed_args.is_empty(),
            Permission::ShellExec | Permission::LocalProgram => true,
            _ => false,
        }) {
            result.block(ActionUnsupported);
        }
        for action in self.action.iter().chain(
            self.workflow
                .iter()
                .flat_map(|wf| wf.steps.iter().map(|s| &s.action)),
        ) {
            match action {
                ActionSpec::LaunchApp { args, .. } if !args.is_empty() => {
                    result.block(ActionUnsupported)
                }
                ActionSpec::OpenPath { path } if !supported_document_type(path) => {
                    result.block(ActionUnsupported)
                }
                ActionSpec::OpenPath { path }
                    if (!cfg!(windows) && crate::strict_json::windows_absolute(path))
                        || (cfg!(windows) && path.starts_with('/') && !path.starts_with("//")) =>
                {
                    result.block(PlatformUnsupported)
                }
                ActionSpec::InvokeTarget { .. } | ActionSpec::RunPlugin { .. }
                    if self.runtime == PluginRuntime::Declarative =>
                {
                    result.block(ActionUnsupported)
                }
                _ => {}
            }
        }
        result
    }
}
