//! Render only host-verified manifests. Every untrusted value stays inside a single
//! quoted field so it cannot insert a new heading or reorder the surrounding text.
use dotools_protocol::{
    ActionSpec, ConcurrencyPolicy, IfRunningPolicy, MAX_STEP_TIMEOUT_MS, MAX_WORKFLOW_DURATION_MS,
    Permission, PlatformTarget, PluginKind, PluginManifest, PluginRuntime, StepCondition,
    StepErrorPolicy, TriggerSpec, WorkflowStep,
};

pub(super) fn quote(value: &str) -> String {
    let mut text = String::from("「");
    for c in value.chars() {
        match c {
            '「' | '」' | '\\' => {
                text.push('\\');
                text.push(c);
            }
            c if dotools_protocol::is_unsafe_display_char(c) => text.extend(c.escape_unicode()),
            _ => text.push(c),
        }
    }
    text.push('」');
    text
}

fn list(values: &[String]) -> String {
    values
        .iter()
        .map(|v| quote(v))
        .collect::<Vec<_>>()
        .join("、")
}

pub(super) fn permissions(m: &PluginManifest) -> String {
    if m.permissions.is_empty() {
        return "无额外权限".into();
    }
    m.permissions
        .iter()
        .map(|permission| match permission {
            Permission::OpenUrl { schemes } => format!("打开链接，协议 {}", list(schemes)),
            Permission::OpenPath { allowed_roots } => {
                format!("打开本地路径 {}", list(allowed_roots))
            }
            Permission::LaunchApp {
                allowed_apps,
                allowed_args,
            } => {
                let args = if allowed_args.is_empty() {
                    "无".into()
                } else {
                    format!(
                        "{}。启动参数可能改变应用行为，请核对每项内容",
                        list(allowed_args)
                    )
                };
                format!(
                    "启动应用 {}，仅允许以下启动参数：{args}",
                    list(allowed_apps)
                )
            }
            Permission::Notify => "发送通知".into(),
            Permission::ClipboardRead => "读取剪贴板".into(),
            Permission::ClipboardWrite => "写入剪贴板".into(),
            Permission::Http { allowed_domains } => format!("访问网络 {}", list(allowed_domains)),
            Permission::FsRead { allowed_roots } => format!("读取文件 {}", list(allowed_roots)),
            Permission::FsWrite { allowed_roots } => format!("写入文件 {}", list(allowed_roots)),
            Permission::WindowInspect => "查看窗口".into(),
            Permission::GuiAutomation { target_ids } => {
                format!("自动操作界面 {}", list(target_ids))
            }
            Permission::ShellExec => "执行命令".into(),
            Permission::LocalProgram => "运行外部程序".into(),
        })
        .collect::<Vec<_>>()
        .join("；")
}

fn action(action: &ActionSpec) -> String {
    match action {
        ActionSpec::OpenUrl { url } => format!("打开网址 {}", quote(url)),
        ActionSpec::OpenPath { path } => format!("打开路径 {}", quote(path)),
        ActionSpec::LaunchApp {
            app_id,
            args,
            if_running,
        } => {
            let policy = match if_running {
                IfRunningPolicy::Focus => "切换到应用",
                IfRunningPolicy::Skip => "跳过",
                IfRunningPolicy::LaunchNew => "另开实例",
            };
            let arguments = if args.is_empty() {
                "无".into()
            } else {
                list(args)
            };
            format!(
                "启动应用 {}，启动参数 {arguments}，运行中则{policy}",
                quote(app_id)
            )
        }
        ActionSpec::SearchTemplate {
            url_template,
            encode_query,
        } => {
            let encoding = if encode_query.unwrap_or(true) {
                "编码查询内容"
            } else {
                "原样插入查询内容"
            };
            format!("搜索模板 {}，{encoding}", quote(url_template))
        }
        ActionSpec::Delay { duration_ms } => format!("等待 {duration_ms} 毫秒"),
        ActionSpec::WaitWindow {
            app_or_title,
            timeout_ms,
        } => format!("等待窗口 {}，限时 {timeout_ms} 毫秒", quote(app_or_title)),
        ActionSpec::Notify { title, body } => format!("发送通知 {} {}", quote(title), quote(body)),
        ActionSpec::ClipboardSet { text } => format!("写入剪贴板 {}", quote(text)),
        ActionSpec::PromptHandover { message } => format!("请用户接管 {}", quote(message)),
        ActionSpec::RunPlugin { plugin_id, input } => format!(
            "运行插件 {}，输入 {}",
            quote(plugin_id),
            quote(input.as_deref().unwrap_or_default())
        ),
        ActionSpec::InvokeTarget { target_id, action } => {
            format!("对目标 {} 执行 {}", quote(target_id), quote(action))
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
        None => "无条件".to_owned(),
        Some(StepCondition::Platform { platform: p }) => format!("仅 {}", platform(*p)),
        Some(StepCondition::StepSucceeded { step_id }) => format!("{} 成功时", quote(step_id)),
        Some(StepCondition::StepFailed { step_id }) => format!("{} 失败时", quote(step_id)),
        Some(StepCondition::StepSkipped { step_id }) => format!("{} 跳过时", quote(step_id)),
    };
    let on_error = match step.on_error {
        StepErrorPolicy::Stop => "停止".into(),
        StepErrorPolicy::Skip => "跳过".into(),
        StepErrorPolicy::Retry { max_attempts } => format!("最多尝试 {max_attempts} 次"),
        StepErrorPolicy::Handover => "转人工接管".into(),
    };
    let name = step.name.as_deref().map(quote).unwrap_or_default();
    let irreversible = if step.is_effective_irreversible() {
        "，不可自动重试"
    } else {
        ""
    };
    format!(
        "{} {name} · {condition} · {} · 超时 {} 毫秒，失败则{on_error}{irreversible}",
        quote(&step.id),
        action(&step.action),
        step.timeout_ms.unwrap_or(MAX_STEP_TIMEOUT_MS)
    )
}

fn actions(m: &PluginManifest) -> String {
    if let Some(single) = &m.action {
        return action(single);
    }
    if let Some(workflow) = &m.workflow {
        let concurrency = match workflow.concurrency {
            ConcurrencyPolicy::Reject => "拒绝并发",
            ConcurrencyPolicy::Queue => "排队运行",
        };
        let steps = workflow
            .steps
            .iter()
            .enumerate()
            .map(|(i, s)| format!("{}. {}", i + 1, step(s)))
            .collect::<Vec<_>>()
            .join("\n");
        return format!(
            "工作流，最长 {} 毫秒，{concurrency}\n{steps}",
            workflow.max_duration_ms.unwrap_or(MAX_WORKFLOW_DURATION_MS)
        );
    }
    format!("入口 {}", quote(m.entry.as_deref().unwrap_or_default()))
}

fn triggers(m: &PluginManifest) -> String {
    let mut items = m
        .triggers
        .iter()
        .map(|trigger| match trigger {
            TriggerSpec::Keyword { keywords } => format!("关键词 {}", list(keywords)),
            TriggerSpec::Prefix {
                keywords,
                placeholder,
            } => format!(
                "前缀 {} {}",
                list(keywords),
                placeholder.as_deref().map(quote).unwrap_or_default()
            ),
            TriggerSpec::Regex { pattern } => format!("正则表达式（暂不生效） {}", quote(pattern)),
            TriggerSpec::Clipboard { content_types } => {
                format!("剪贴板（暂不触发） {}", list(content_types))
            }
            TriggerSpec::Hotkey { accelerator } => {
                format!("快捷键（暂不注册） {}", quote(accelerator))
            }
        })
        .collect::<Vec<_>>();
    for name in ["alias", "aliases"] {
        if let Some(value) = m.metadata.get(name) {
            items.push(format!("别名 {}", quote(value)));
        }
    }
    items.join("；")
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
        return format!("原{label}  {previous}\n新{label}  {current}");
    }
    format!("{label}  {current}")
}

pub(super) fn describe(before: Option<&PluginManifest>, after: &PluginManifest) -> String {
    let mut details = vec![
        field("动作", before, after, actions),
        field("触发方式", before, after, triggers),
        field("名称", before, after, |m| quote(&m.name)),
        field("版本", before, after, |m| quote(&m.version)),
        field("类型", before, after, |m| {
            let kind = match m.kind {
                PluginKind::Shortcut => "快捷指令",
                PluginKind::Workflow => "工作流",
                PluginKind::Plugin => "插件",
            };
            let runtime = match m.runtime {
                PluginRuntime::Declarative => "声明式",
                PluginRuntime::Js => "JavaScript",
                PluginRuntime::Stdio => "外部进程",
            };
            format!("{kind} · {runtime}")
        }),
        field("支持平台", before, after, |m| {
            m.platforms
                .iter()
                .copied()
                .map(platform)
                .collect::<Vec<_>>()
                .join("、")
        }),
    ];
    for (label, old, new) in [
        (
            "描述",
            before.and_then(|m| m.description.as_deref()),
            after.description.as_deref(),
        ),
        (
            "作者",
            before.and_then(|m| m.author.as_deref()),
            after.author.as_deref(),
        ),
        (
            "图标",
            before.and_then(|m| m.icon.as_deref()),
            after.icon.as_deref(),
        ),
    ] {
        if old.is_some() || new.is_some() {
            let value = |v: Option<&str>| v.map(quote).unwrap_or_else(|| "无".into());
            if before.is_some() && old != new {
                details.push(format!(
                    "原{label}  {}\n新{label}  {}",
                    value(old),
                    value(new)
                ));
            } else {
                details.push(format!("{label}  {}", value(new)));
            }
        }
    }
    // Preference defaults and arbitrary metadata may hold secrets. Flag these
    // changes without copying their values into the preview.
    for (label, changed) in [
        (
            "偏好设置（暂不生效）",
            before.map_or(!after.preferences.is_empty(), |m| {
                m.preferences != after.preferences
            }),
        ),
        (
            "自动化目标",
            before.map_or(!after.targets.is_empty(), |m| m.targets != after.targets),
        ),
        (
            "元数据",
            before.map_or(!after.metadata.is_empty(), |m| m.metadata != after.metadata),
        ),
    ] {
        if changed {
            details.push(format!("{label}有变更，内容已隐藏"));
        }
    }
    details.join("\n")
}
