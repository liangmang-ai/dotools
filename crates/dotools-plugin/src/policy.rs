use dotools_protocol::*;
use std::collections::BTreeSet;

/// Host bindings outside plugin manifests (e.g. launcher aliases and global hotkeys).
#[derive(Clone, Default)]
pub struct TriggerBindings {
    keywords: BTreeSet<String>,
    hotkeys: BTreeSet<String>,
}

impl TriggerBindings {
    pub(crate) fn contains(&self, name: &str) -> bool {
        self.keywords.contains(&name.trim().to_lowercase())
    }

    pub fn reserve_keyword(&mut self, keyword: &str) {
        let normalized = keyword.trim().to_lowercase();
        if !normalized.is_empty() {
            self.keywords.insert(normalized);
        }
    }

    pub fn reserve_hotkey(&mut self, hotkey: &str) {
        let mut tokens: Vec<_> = hotkey
            .split('+')
            .map(|key| {
                let lower = key.trim().to_ascii_lowercase();
                match lower.as_str() {
                    "control" | "ctrl" => "ctrl".into(),
                    "option" | "alt" => "alt".into(),
                    "command" | "cmd" | "super" | "win" | "meta" => "meta".into(),
                    "cmdorctrl" | "commandorcontrol" | "cmdorcontrol" => {
                        if cfg!(target_os = "macos") {
                            "meta".into()
                        } else {
                            "ctrl".into()
                        }
                    }
                    _ => lower,
                }
            })
            .collect();
        tokens.sort_unstable();
        tokens.dedup();
        self.hotkeys.insert(tokens.join("+"));
    }

    pub(crate) fn add(&mut self, manifest: &PluginManifest) {
        for trigger in &manifest.triggers {
            match trigger {
                TriggerSpec::Keyword { keywords } | TriggerSpec::Prefix { keywords, .. } => {
                    for key in keywords {
                        self.reserve_keyword(key);
                    }
                }
                TriggerSpec::Hotkey { accelerator } => self.reserve_hotkey(accelerator),
                _ => {}
            }
        }
        for key in ["alias", "aliases"] {
            if let Some(value) = manifest.metadata.get(key) {
                for alias in value.split(',') {
                    self.reserve_keyword(alias);
                }
            }
        }
    }

    pub(crate) fn conflicts(&self, manifest: &PluginManifest) -> Vec<String> {
        let mut requested = Self::default();
        requested.add(manifest);
        requested
            .keywords
            .intersection(&self.keywords)
            .cloned()
            .chain(
                requested
                    .hotkeys
                    .intersection(&self.hotkeys)
                    .map(|key| format!("hotkey:{key}")),
            )
            .collect()
    }
}

pub(crate) fn low_risk(m: &PluginManifest) -> bool {
    m.runtime == PluginRuntime::Declarative
        && !m.has_high_risk_permissions()
        && !m
            .triggers
            .iter()
            .any(|t| matches!(t, TriggerSpec::Clipboard { .. } | TriggerSpec::Regex { .. }))
}

/// Runtime guard for host activation, restoration, and execution.
/// L2 JS plugins require source-bound code approval (planned for M2), so v0.1.0 only
/// permits offline validation/packing (`dotools plugin validate|pack`) and direct worker testing.
pub(crate) fn runnable_runtime(m: &PluginManifest) -> DomainResult<()> {
    match m.runtime {
        PluginRuntime::Declarative => Ok(()),
        PluginRuntime::Js => Err(DomainError::new(
            ErrorCode::PlatformUnsupported,
            "L2 JS plugin activation and execution require source-bound code approval (planned for M2); use `dotools plugin validate/pack` and `dotools-plugin-worker` for offline development",
        )),
        PluginRuntime::Stdio => Err(DomainError::new(
            ErrorCode::PermissionDenied,
            "external programs and shell access cannot be enabled by AI",
        )),
    }
}

pub(crate) fn allowed(m: &PluginManifest) -> DomainResult<()> {
    for action in actions(m) {
        if let ActionSpec::OpenPath { path } = action {
            dotools_platform::apps::validate_document_path(path)?;
            if let Ok(resolved) = std::fs::canonicalize(path) {
                dotools_platform::apps::validate_document_path(&resolved.to_string_lossy())?;
            }
        }
    }
    if m.runtime == PluginRuntime::Stdio
        || m.permissions
            .iter()
            .any(|p| matches!(p, Permission::ShellExec | Permission::LocalProgram))
    {
        return Err(DomainError::new(
            ErrorCode::PermissionDenied,
            "external programs and shell access cannot be enabled by AI",
        ));
    }
    if m.runtime == PluginRuntime::Declarative
        && actions(m).any(|a| {
            matches!(
                a,
                ActionSpec::InvokeTarget { .. } | ActionSpec::RunPlugin { .. }
            )
        })
    {
        return Err(DomainError::new(
            ErrorCode::PermissionDenied,
            "action unavailable for L1 workflows",
        ));
    }
    if m.triggers
        .iter()
        .any(|t| matches!(t, TriggerSpec::Clipboard { .. }))
        && !m.permissions.contains(&Permission::ClipboardRead)
    {
        return Err(DomainError::validation(
            "clipboard trigger requires clipboard_read",
            vec![ValidationIssue::new(
                "/permissions",
                "missing_permission",
                "clipboard trigger requires clipboard_read",
                Some("Declare clipboard_read and request approval.".into()),
            )],
        ));
    }
    Ok(())
}

pub(crate) fn actions(m: &PluginManifest) -> impl Iterator<Item = &ActionSpec> {
    m.action.iter().chain(
        m.workflow
            .iter()
            .flat_map(|w| w.steps.iter().map(|s| &s.action)),
    )
}

pub(crate) fn protect(record: &PluginRecord) -> DomainResult<()> {
    if record.locked {
        return Err(DomainError::new(
            ErrorCode::PluginLocked,
            "plugin is locked",
        ));
    }
    if record.origin == PluginOrigin::Builtin {
        return Err(DomainError::new(
            ErrorCode::BuiltinProtected,
            "built-in plugins are protected",
        ));
    }
    Ok(())
}

pub(crate) fn check_draft(d: &DraftRecord, client: &str, revision: u64) -> DomainResult<()> {
    let now = chrono::Utc::now();
    if d.client_id != client || d.origin != PluginOrigin::AiCreated || d.base_revision.is_some() {
        return Err(DomainError::new(
            ErrorCode::PermissionDenied,
            "draft not authorized for this client",
        ));
    }
    if d.locked {
        return Err(DomainError::new(ErrorCode::PluginLocked, "draft is locked"));
    }
    if d.user_taken_over {
        return Err(DomainError::new(
            ErrorCode::DraftTakenOver,
            "draft is under user control",
        ));
    }
    if d.status == DraftStatus::Expired || now >= d.expires_at {
        return Err(DomainError::new(
            ErrorCode::DraftExpired,
            "draft grant expired",
        ));
    }
    if d.status != DraftStatus::Draft || d.revoked_at.is_some() {
        return Err(DomainError::new(
            ErrorCode::DraftRevoked,
            "draft grant revoked",
        ));
    }
    if d.draft_revision != revision {
        return Err(DomainError::revision_conflict(revision, d.draft_revision));
    }
    Ok(())
}
