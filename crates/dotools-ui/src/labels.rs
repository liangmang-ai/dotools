//! User-facing text for launcher actions. Keep IPC and service messages intact.
use crate::state::LauncherView;
use dotools_protocol::{
    DomainError, ErrorCode, ExecutionOutcome, ItemKind, NotificationPermissionStatus,
};

pub(crate) const MISSING_FIELDS: &str = "请填写名称、关键词和网址";
pub(crate) const HTTPS_ONLY: &str = "网址必须以 https:// 开头";

pub(crate) fn quick_key(number: &str) -> String {
    if cfg!(target_os = "macos") {
        format!("⌘{number}")
    } else {
        format!("Ctrl+{number}")
    }
}

pub(crate) fn footer(view: LauncherView) -> String {
    match view {
        LauncherView::Search => {
            format!(
                "回车执行 · Tab 操作 · {} 快选 · Ctrl+Tab 切页",
                quick_key("1–9")
            )
        }
        LauncherView::QuickShortcutForm => "Tab 切换字段 · 回车创建 · Ctrl+Tab 切页".into(),
        LauncherView::Clipboard => "↑↓ 选择 · 回车复制 · PgUp/PgDn 翻页 · Ctrl+Tab 切页".into(),
        LauncherView::Reminders => "↑↓ 选择 · 回车操作 · Ctrl+Tab 切页".into(),
        LauncherView::Approvals => "↑↓ 选择 · 回车查看 · Ctrl+Tab 切页".into(),
        _ => "Ctrl+Tab 切页 · Esc 返回".into(),
    }
}

pub(crate) fn notification_permission(status: NotificationPermissionStatus) -> &'static str {
    match status {
        NotificationPermissionStatus::NotDetermined => "待确认",
        NotificationPermissionStatus::Granted => "已允许",
        NotificationPermissionStatus::Denied => "已拒绝",
        NotificationPermissionStatus::Unavailable => "不可用",
    }
}

pub(crate) fn activation(
    kind: ItemKind,
    title: &str,
    outcome: ExecutionOutcome,
    detail: &str,
) -> String {
    match outcome {
        ExecutionOutcome::Succeeded => match kind {
            ItemKind::Calculator | ItemKind::BuiltinCommand | ItemKind::Clipboard => {
                "已复制到剪贴板".into()
            }
            ItemKind::Application => format!("已启动 {title}"),
            ItemKind::File | ItemKind::Directory => format!("已打开 {title}"),
            _ => format!("执行成功 · {title}"),
        },
        ExecutionOutcome::HandoverRequired => format!("需要手动完成 · {detail}"),
        ExecutionOutcome::Cancelled => "操作已取消".into(),
        ExecutionOutcome::OutcomeUnknown => "结果未确认，请先检查执行状态再重试".into(),
        ExecutionOutcome::Failed => format!("执行失败 · {title}"),
    }
}

pub(crate) fn error(error: &DomainError) -> &str {
    use ErrorCode::*;
    if error.message == dotools_core::MCP_MOVE_TO_APPLICATIONS {
        return "请先将 DoTools.app 移至「应用程序」并重新打开，再配置 MCP";
    }
    if matches!(error.message.as_str(), MISSING_FIELDS | HTTPS_ONLY) {
        return &error.message;
    }
    match error.code {
        ValidationFailed | InvalidUtf8 | DuplicateKey => "输入格式不正确，请检查后重试",
        PayloadTooLarge | DepthExceeded => "输入内容过长或嵌套过深",
        RevisionConflict | IdempotencyConflict => "记录已更新，请刷新后重试",
        PermissionDenied => "权限不足，请检查授权设置",
        ApprovalRequired => "请前往审批页确认",
        DraftExpired | DraftRevoked | DraftTakenOver => "草稿已过期、被撤销或已接管",
        KeywordConflict => "关键词已存在，请更换关键词",
        PluginLocked => "指令已锁定，请先在管理页解锁",
        BuiltinProtected => "内置指令受保护",
        NotFound => "项目已不存在，请刷新后重试",
        HostNotRunning => "DoTools 尚未运行",
        ProtocolMismatch => "客户端与宿主版本不兼容",
        OperationCancelled => "操作已取消",
        Timeout => "操作超时，请检查执行状态",
        OutcomeUnknown => "结果未确认，请先检查执行状态再重试",
        PlatformUnsupported => "当前系统不支持此操作",
        QuotaExceeded => "存储空间不足，请清理后重试",
        StorageError => "本地数据读写失败，请检查磁盘和目录权限",
        Internal => "内部错误，请查看诊断信息",
    }
}
