//! Render only host-verified manifests. Every untrusted value stays inside a single
//! quoted field so it cannot insert a new heading or reorder the surrounding text.
use dotools_protocol::{
    ActionSpec, ConcurrencyPolicy, IfRunningPolicy, MAX_STEP_TIMEOUT_MS, MAX_WORKFLOW_DURATION_MS,
    Permission, PlatformTarget, PluginKind, PluginManifest, PluginRuntime, StepCondition,
    StepErrorPolicy, TriggerSpec, WorkflowStep,
};

pub(super) fn quote(value: &str) -> String {
    let (open, close) = if crate::i18n::english() {
        ('"', '"')
    } else {
        ('「', '」')
    };
    let mut text = String::from(open);
    for c in value.chars() {
        match c {
            c if c == open || c == close || c == '\\' => {
                text.push('\\');
                text.push(c);
            }
            c if dotools_protocol::is_unsafe_display_char(c) => text.extend(c.escape_unicode()),
            _ => text.push(c),
        }
    }
    text.push(close);
    text
}

fn list(values: &[String]) -> String {
    values
        .iter()
        .map(|v| quote(v))
        .collect::<Vec<_>>()
        .join(crate::messages::list_separator())
}

pub(super) fn permissions(m: &PluginManifest) -> String {
    if m.permissions.is_empty() {
        return crate::messages::no_permissions().into();
    }
    m.permissions
        .iter()
        .map(|permission| match permission {
            Permission::OpenUrl { schemes } => crate::messages::open_links(list(schemes)),
            Permission::OpenPath { allowed_roots } => {
                crate::messages::local_paths(list(allowed_roots))
            }
            Permission::LaunchApp {
                allowed_apps,
                allowed_args,
            } => {
                let args = if allowed_args.is_empty() {
                    crate::messages::none().into()
                } else {
                    crate::messages::argument_note(list(allowed_args))
                };
                crate::messages::allow_launch(args, list(allowed_apps))
            }
            Permission::Notify => crate::messages::notify().into(),
            Permission::ClipboardRead => crate::messages::read_clipboard().into(),
            Permission::ClipboardWrite => crate::messages::write_clipboard().into(),
            Permission::Http { allowed_domains } => crate::messages::network(list(allowed_domains)),
            Permission::FsRead { allowed_roots } => {
                crate::messages::read_files(list(allowed_roots))
            }
            Permission::FsWrite { allowed_roots } => {
                crate::messages::write_files(list(allowed_roots))
            }
            Permission::WindowInspect => crate::messages::inspect().into(),
            Permission::GuiAutomation { target_ids } => crate::messages::automate(list(target_ids)),
            Permission::ShellExec => crate::messages::shell().into(),
            Permission::LocalProgram => crate::messages::external().into(),
        })
        .collect::<Vec<_>>()
        .join(crate::messages::clause_separator())
}

fn action(action: &ActionSpec) -> String {
    match action {
        ActionSpec::OpenUrl { url } => crate::messages::open_url(quote(url)),
        ActionSpec::OpenPath { path } => crate::messages::open_path(quote(path)),
        ActionSpec::LaunchApp {
            app_id,
            args,
            if_running,
        } => {
            let policy = match if_running {
                IfRunningPolicy::Focus => crate::messages::focus(),
                IfRunningPolicy::Skip => crate::messages::skip(),
                IfRunningPolicy::LaunchNew => crate::messages::new_instance(),
            };
            let arguments = if args.is_empty() {
                crate::messages::none().into()
            } else {
                list(args)
            };
            crate::messages::launch_app(arguments, policy, quote(app_id))
        }
        ActionSpec::SearchTemplate {
            url_template,
            encode_query,
        } => {
            let encoding = if encode_query.unwrap_or(true) {
                crate::messages::encoded()
            } else {
                crate::messages::raw_query()
            };
            crate::messages::search_template(encoding, quote(url_template))
        }
        ActionSpec::Delay { duration_ms } => crate::messages::wait(duration_ms),
        ActionSpec::WaitWindow {
            app_or_title,
            timeout_ms,
        } => crate::messages::wait_window(timeout_ms, quote(app_or_title)),
        ActionSpec::Notify { title, body } => {
            crate::messages::send_notification(quote(title), quote(body))
        }
        ActionSpec::ClipboardSet { text } => crate::messages::clipboard_set(quote(text)),
        ActionSpec::PromptHandover { message } => crate::messages::handover(quote(message)),
        ActionSpec::RunPlugin { plugin_id, input } => crate::messages::run_plugin(
            quote(plugin_id),
            quote(input.as_deref().unwrap_or_default()),
        ),
        ActionSpec::InvokeTarget { target_id, action } => {
            crate::messages::invoke_target(quote(target_id), quote(action))
        }
    }
}

fn platform(p: PlatformTarget) -> &'static str {
    match p {
        PlatformTarget::Windows => "Windows",
        PlatformTarget::Macos => "macOS",
    }
}

fn step(step: &WorkflowStep) -> String {
    let condition = match &step.when {
        None => crate::messages::always().to_owned(),
        Some(StepCondition::Platform { platform: p }) => {
            crate::messages::platform_only(platform(*p))
        }
        Some(StepCondition::StepSucceeded { step_id }) => {
            crate::messages::on_success(quote(step_id))
        }
        Some(StepCondition::StepFailed { step_id }) => crate::messages::on_failure(quote(step_id)),
        Some(StepCondition::StepSkipped { step_id }) => crate::messages::on_skip(quote(step_id)),
    };
    let on_error = match step.on_error {
        StepErrorPolicy::Stop => crate::messages::stop().into(),
        StepErrorPolicy::Skip => crate::messages::skip().into(),
        StepErrorPolicy::Retry { max_attempts } => crate::messages::retry(max_attempts),
        StepErrorPolicy::Handover => crate::messages::manual_step().into(),
    };
    let name = step.name.as_deref().map(quote).unwrap_or_default();
    let irreversible = if step.is_effective_irreversible() {
        crate::messages::no_retry()
    } else {
        ""
    };
    crate::messages::step(
        name,
        condition,
        on_error,
        irreversible,
        quote(&step.id),
        action(&step.action),
        step.timeout_ms.unwrap_or(MAX_STEP_TIMEOUT_MS),
    )
}

fn actions(m: &PluginManifest) -> String {
    if let Some(single) = &m.action {
        return action(single);
    }
    if let Some(workflow) = &m.workflow {
        let concurrency = match workflow.concurrency {
            ConcurrencyPolicy::Reject => crate::messages::exclusive(),
            ConcurrencyPolicy::Queue => crate::messages::queue(),
        };
        let steps = workflow
            .steps
            .iter()
            .enumerate()
            .map(|(i, s)| format!("{}. {}", i + 1, step(s)))
            .collect::<Vec<_>>()
            .join("\n");
        return crate::messages::workflow_steps(
            concurrency,
            steps,
            workflow.max_duration_ms.unwrap_or(MAX_WORKFLOW_DURATION_MS),
        );
    }
    crate::messages::entry(quote(m.entry.as_deref().unwrap_or_default()))
}

fn triggers(m: &PluginManifest) -> String {
    let mut items = m
        .triggers
        .iter()
        .map(|trigger| match trigger {
            TriggerSpec::Keyword { keywords } => crate::messages::keywords(list(keywords)),
            TriggerSpec::Prefix {
                keywords,
                placeholder,
            } => crate::messages::prefix(
                list(keywords),
                placeholder.as_deref().map(quote).unwrap_or_default(),
            ),
            TriggerSpec::Regex { pattern } => crate::messages::regex(quote(pattern)),
            TriggerSpec::Clipboard { content_types } => {
                crate::messages::clipboard_trigger(list(content_types))
            }
            TriggerSpec::Hotkey { accelerator } => {
                crate::messages::hotkey_trigger(quote(accelerator))
            }
        })
        .collect::<Vec<_>>();
    for name in ["alias", "aliases"] {
        if let Some(value) = m.metadata.get(name) {
            items.push(crate::messages::alias(quote(value)));
        }
    }
    items.join(crate::messages::clause_separator())
}

pub(super) fn field(
    label: &str,
    before: Option<&PluginManifest>,
    after: &PluginManifest,
    display: impl Fn(&PluginManifest) -> String,
) -> String {
    let current = display(after);
    if let Some(previous) = before.map(display)
        && previous != current
    {
        return crate::messages::field_change(label, previous, current);
    }
    format!("{label}  {current}")
}

pub(super) fn preflight_summary(m: &PluginManifest) -> String {
    use crate::messages as msg;
    use dotools_protocol::PreflightReason;
    let check = m.preflight();
    let activation = if check.activatable {
        msg::preflight_supported()
    } else {
        msg::preflight_blocked()
    };
    let mut summary = vec![activation.to_owned(), msg::preflight_static().to_owned()];
    let mut unsupported = false;
    for trigger in check.triggers {
        let status = if trigger.available {
            msg::trigger_available()
        } else {
            msg::unavailable()
        };
        summary.push(format!("{} {}", trigger.kind, status));
        unsupported |= !trigger.supported;
    }
    if !check.activatable {
        let hint = if check.reason_codes.contains(&PreflightReason::JsDisabled) {
            msg::preflight_js()
        } else {
            msg::preflight_action()
        };
        summary.push(hint.to_owned());
    }
    if unsupported {
        summary.push(msg::preflight_trigger().into());
    }
    summary.join(" · ")
}

pub(super) fn describe(before: Option<&PluginManifest>, after: &PluginManifest) -> String {
    let mut details = vec![
        field(crate::messages::action(), before, after, actions),
        field(crate::messages::triggers(), before, after, triggers),
        preflight_summary(after),
        field(crate::messages::name(), before, after, |m| quote(&m.name)),
        field(crate::messages::version(), before, after, |m| {
            quote(&m.version)
        }),
        field(crate::messages::kind(), before, after, |m| {
            let kind = match m.kind {
                PluginKind::Shortcut => crate::messages::shortcuts(),
                PluginKind::Workflow => crate::messages::workflow(),
                PluginKind::Plugin => crate::messages::plugin(),
            };
            let runtime = match m.runtime {
                PluginRuntime::Declarative => crate::messages::declarative(),
                PluginRuntime::Js => "JavaScript",
                PluginRuntime::Stdio => crate::messages::process(),
            };
            format!("{kind} · {runtime}")
        }),
        field(crate::messages::platforms(), before, after, |m| {
            m.platforms
                .iter()
                .copied()
                .map(platform)
                .collect::<Vec<_>>()
                .join(crate::messages::list_separator())
        }),
    ];
    for (label, old, new) in [
        (
            crate::messages::description(),
            before.and_then(|m| m.description.as_deref()),
            after.description.as_deref(),
        ),
        (
            crate::messages::author(),
            before.and_then(|m| m.author.as_deref()),
            after.author.as_deref(),
        ),
        (
            crate::messages::icon(),
            before.and_then(|m| m.icon.as_deref()),
            after.icon.as_deref(),
        ),
    ] {
        if old.is_some() || new.is_some() {
            let value = |v: Option<&str>| {
                v.map(quote)
                    .unwrap_or_else(|| crate::messages::none().into())
            };
            if before.is_some() && old != new {
                details.push(crate::messages::changed(label, value(old), value(new)));
            } else {
                details.push(format!("{label}  {}", value(new)));
            }
        }
    }
    // Preference defaults and arbitrary metadata may hold secrets. Flag these
    // changes without copying their values into the preview.
    for (label, changed) in [
        (
            crate::messages::preferences(),
            before.map_or(!after.preferences.is_empty(), |m| {
                m.preferences != after.preferences
            }),
        ),
        (
            crate::messages::targets(),
            before.map_or(!after.targets.is_empty(), |m| m.targets != after.targets),
        ),
        (
            crate::messages::metadata(),
            before.map_or(!after.metadata.is_empty(), |m| m.metadata != after.metadata),
        ),
    ] {
        if changed {
            details.push(crate::messages::hidden_change(label));
        }
    }
    details.join("\n")
}
