use crate::input::{InputChanged, SearchInputView};
use crate::labels;
use crate::login::LoginState;
use crate::state::{EscOutcome, LauncherState, LauncherView, LifecycleTier};
use dotools_core::{
    AppService, ClientGrantField, McpClientAccess, McpClientInstallState, McpClientStatus,
    McpClientTarget, McpWriteGuardStatus,
};
use dotools_protocol::{
    ApprovalRecord, ClipboardEntry, DiagnosticReport, ItemKind, NotificationPermissionStatus,
    OperationStatus, ReminderDefinition, ReminderDefinitionStatus, ScheduleSpec, SearchItem,
};
use gpui::prelude::FluentBuilder;
use gpui::{
    App, AppContext, Context, Entity, FocusHandle, Focusable, InteractiveElement, IntoElement,
    KeyDownEvent, ParentElement, Render, StatefulInteractiveElement, Styled, Subscription, Window,
    div, px, rgb,
};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Instant;
use tokio::runtime::Handle as TokioHandle;

#[cfg(all(test, debug_assertions))]
mod click_tests;
#[cfg(all(test, debug_assertions))]
mod editor_tests;
#[cfg(all(test, debug_assertions))]
mod management_tests;
#[cfg(all(test, debug_assertions))]
mod mcp_tests;

const MAX_VISIBLE_SEARCH_ITEMS: usize = 9;
const CLIPBOARD_PAGE_SIZE: usize = 30;
const HOTKEY_NOTIFICATION_TAG: &str = "hotkey-conflict";
const APPROVAL_NOTIFICATION_TAG: &str = "approvals";

#[cfg(all(test, debug_assertions))]
mod approval_tests;
#[cfg(all(test, debug_assertions))]
mod list_tests;

mod approval_details;
mod management;
mod navigation;
mod reminder_details;
mod removals;
use approval_details::ApprovalDisplayItem;
use removals::Removal;

// The self-reported label can be arbitrarily long. Keep the host-issued ID
// and time in a separate element so truncation never hides either one.
fn mcp_client_heading(client: &McpClientAccess) -> (String, String) {
    let label = match client.display_label.as_deref() {
        Some(name) => {
            let display = McpClientTarget::ALL
                .into_iter()
                .find(|target| target.client_name() == name)
                .map_or(name, |target| target.display_name());
            format!("客户端自报名称 {}", approval_details::quote(display))
        }
        None => "客户端名称未知（等待重新连接）".into(),
    };
    let last_seen = client
        .last_seen_at
        .map(|at| {
            at.with_timezone(&chrono::Local)
                .format("%Y-%m-%d %H:%M:%S")
                .to_string()
        })
        .unwrap_or_else(|| "未知".into());
    (
        label,
        format!("{} · 最近连接 {last_seen}", client.grants.client_id),
    )
}

pub struct LauncherWindow {
    service: Arc<AppService>,
    tokio: TokioHandle,
    search_input: Entity<SearchInputView>,
    _input_sub: Subscription,
    _activation_sub: Subscription,
    window_pinned: bool,
    activation_epoch: u64,
    activating: HashSet<dotools_protocol::ItemId>,
    state: LauncherState,
    tab_inputs: HashMap<LauncherView, String>,
    reminder_busy: bool,
    shortcut_busy: bool,
    shortcuts: management::ShortcutManager,
    search_scroll: gpui::ScrollHandle,
    clipboard_scroll: gpui::ScrollHandle,
    trim_task: Option<gpui::Task<()>>,
    navigation: navigation::ListNavigation,
    pending_removal: Option<Removal>,
    clipboard_items: Vec<ClipboardEntry>,
    clipboard_offset: usize,
    clipboard_total: usize,
    reminders: Vec<ReminderDefinition>,
    reminder_info: HashMap<String, String>,
    reminder_editor: Option<reminder_details::Editor>,
    reminder_refresh: u64,
    reminder_perm: NotificationPermissionStatus,
    approvals: Vec<ApprovalDisplayItem>,
    new_shortcut: Option<dotools_protocol::PluginRecord>,
    approval_cooldown: bool,
    _approval_watcher: gpui::Task<()>,
    mcp_clients: Vec<McpClientStatus>,
    mcp_grants: Vec<McpClientAccess>,
    mcp_guard: McpWriteGuardStatus,
    mcp_refresh_epoch: u64,
    mcp_guard_epoch: u64,
    mcp_guard_in_flight: usize,
    mcp_grant_mutation_epoch: u64,
    mcp_grant_in_flight: usize,
    mcp_field_epochs: HashMap<(String, ClientGrantField), u64>,
    mcp_busy_grant_fields: HashSet<(String, ClientGrantField)>,
    mcp_busy_targets: HashSet<McpClientTarget>,
    login_state: LoginState,
    login_prompt: bool,
    diagnostics: Option<DiagnosticReport>,
    recent_runs: Vec<String>,
    audit_entries: Vec<String>,
}

impl LauncherWindow {
    pub fn new(
        service: Arc<AppService>,
        tokio: TokioHandle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let search_input = cx.new(|input_cx| {
            SearchInputView::new(
                "搜索应用、文件、快捷指令、算式 (=1+1) 或输入指令…",
                input_cx,
            )
        });
        // P0-05: Subscribe asynchronously via GPUI EventEmitter instead of synchronous parent re-entry
        let input_sub = cx.subscribe(&search_input, |this, _input, ev: &InputChanged, cx| {
            this.on_query_updated(&ev.0, cx);
        });
        let input_focus = search_input.read(cx).focus_handle(cx);
        window.focus(&input_focus, cx);

        let activation_sub = cx.observe_window_activation(window, |view, window, cx| {
            if !window.is_window_active() {
                view.auto_hide(window, cx);
            }
        });
        let mut changes = service.subscribe_approval_changes_ui();
        let approval_watcher = cx.spawn(async move |this, cx| {
            while changes.changed().await.is_ok() {
                if this
                    .update(cx, |view, cx| view.on_approval_change(cx))
                    .is_err()
                {
                    break;
                }
            }
        });
        cx.set_app_identity("ai.liangmang.dotools", "DoTools");
        if let Some(handle) = window.window_handle().downcast::<Self>() {
            cx.on_system_notification_response(move |response, cx| {
                let target = if response.tag == APPROVAL_NOTIFICATION_TAG {
                    LauncherView::Approvals
                } else if response.tag == HOTKEY_NOTIFICATION_TAG {
                    LauncherView::Diagnostics
                } else {
                    return;
                };
                let _ = handle.update(cx, |view, window, cx| {
                    crate::show_native_window(window, cx);
                    view.on_window_shown(window, cx);
                    view.switch_view(target, cx);
                });
            });
        }
        let mcp_guard = service.mcp_write_guard();
        let mut this = Self {
            new_shortcut: service.take_new_shortcut_ui(),
            service,
            tokio,
            search_input,
            _input_sub: input_sub,
            _activation_sub: activation_sub,
            window_pinned: false,
            activation_epoch: 0,
            activating: HashSet::new(),
            state: LauncherState::default(),
            tab_inputs: HashMap::new(),
            reminder_busy: false,
            shortcut_busy: false,
            shortcuts: Default::default(),
            search_scroll: gpui::ScrollHandle::new(),
            clipboard_scroll: gpui::ScrollHandle::new(),
            trim_task: None,
            navigation: Default::default(),
            pending_removal: None,
            clipboard_items: Vec::new(),
            clipboard_offset: 0,
            clipboard_total: 0,
            reminders: Vec::new(),
            reminder_info: HashMap::new(),
            reminder_editor: None,
            reminder_refresh: 0,
            reminder_perm: NotificationPermissionStatus::NotDetermined,
            approvals: Vec::new(),
            approval_cooldown: false,
            _approval_watcher: approval_watcher,
            mcp_clients: Vec::new(),
            mcp_grants: Vec::new(),
            mcp_guard,
            mcp_refresh_epoch: 0,
            mcp_guard_epoch: 0,
            mcp_guard_in_flight: 0,
            mcp_grant_mutation_epoch: 0,
            mcp_grant_in_flight: 0,
            mcp_field_epochs: HashMap::new(),
            mcp_busy_grant_fields: HashSet::new(),
            mcp_busy_targets: HashSet::new(),
            login_state: LoginState::Unavailable("登录项不可用"),
            login_prompt: false,
            diagnostics: None,
            recent_runs: Vec::new(),
            audit_entries: Vec::new(),
        };
        this.refresh_search("");
        this.refresh_approvals();
        this.update_approval_badge(cx);
        if cx
            .try_global::<crate::ShellGlobal>()
            .is_some_and(|shell| shell.0.active_name().is_none())
        {
            this.switch_view(LauncherView::Diagnostics, cx);
            this.state.status_message = Some("热键不可用，请在诊断页更换组合键".into());
            cx.show_system_notification(gpui::SystemNotification {
                tag: HOTKEY_NOTIFICATION_TAG.into(),
                title: "DoTools · 启动热键未注册".into(),
                body: "组合键可能被占用。点击通知或通过托盘打开诊断页更换。".into(),
                actions: Vec::new(),
            });
        }
        this
    }

    pub fn is_visible(&self) -> bool {
        self.state.lifecycle == LifecycleTier::Visible
    }

    pub fn on_window_shown(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.trim_task = None;
        self.state.on_show();
        let input_focus = self.search_input.read(cx).focus_handle(cx);
        window.focus(&input_focus, cx);
        self.refresh_approvals();
        self.update_approval_badge(cx);
        self.mcp_guard = self.service.mcp_write_guard();
        // Long-hidden windows retain the active tab but release cached lists.
        // Keep any draft or clipboard filter while fetching fresh data.
        self.reload_tab_data(cx);
        cx.notify();
    }

    fn auto_hide(&mut self, window: &Window, cx: &mut Context<Self>) {
        if self.is_visible() && !self.window_pinned && !self.search_input.read(cx).is_composing() {
            self.on_window_hidden(cx);
            crate::hide_native_window(window, cx);
        }
    }

    pub fn on_window_hidden(&mut self, cx: &mut Context<Self>) {
        self.navigation.clear();
        self.pending_removal = None;
        self.activation_epoch = self.activation_epoch.wrapping_add(1);
        self.state.on_hide(Instant::now());
        // Arm one timer per hide, including Escape. Showing the window drops
        // the task and cancels it. Long-hidden windows need no periodic wakeup.
        self.trim_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(LifecycleTier::LONG_HIDE_THRESHOLD)
                .await;
            let _ = this.update(cx, |view, cx| view.tick_lifecycle(cx));
        }));
        cx.notify();
    }

    /// Drops cached lists after 30s hidden (PRD §4.3).
    pub fn tick_lifecycle(&mut self, cx: &mut Context<Self>) {
        if self.state.tick_lifecycle(Instant::now()) {
            self.clipboard_items.clear();
            self.reminders.clear();
            self.reminder_info.clear();
            self.reminder_refresh = self.reminder_refresh.wrapping_add(1);
            self.mcp_clients.clear();
            self.mcp_grants.clear();
            self.diagnostics = None;
            self.recent_runs.clear();
            self.audit_entries.clear();
            cx.notify();
        }
    }

    fn on_query_updated(&mut self, query: &str, cx: &mut Context<Self>) {
        self.navigation.clear();
        self.pending_removal = None;
        self.activation_epoch = self.activation_epoch.wrapping_add(1);
        self.state.on_query_changed();
        if self.state.view == LauncherView::Reminders
            && let Some(editor) = self.reminder_editor.as_mut()
        {
            editor.change(query);
            cx.notify();
            return;
        }
        if self.state.view == LauncherView::Shortcuts && self.shortcuts.set_field(query) {
            cx.notify();
            return;
        }
        if self.state.view != LauncherView::QuickShortcutForm {
            self.tab_inputs.insert(self.state.view, query.to_owned());
        }
        match self.state.view {
            LauncherView::Search => self.refresh_search(query),
            LauncherView::Clipboard => self.load_clipboard_page(Some(query), 0),
            LauncherView::QuickShortcutForm => match self.state.shortcut_form.active_field {
                0 => self.state.shortcut_form.name = query.to_string(),
                1 => self.state.shortcut_form.keyword = query.to_string(),
                _ => self.state.shortcut_form.url = query.to_string(),
            },
            _ => {}
        }
        cx.notify();
    }

    fn refresh_search(&mut self, query: &str) {
        match self.service.search_local(query, MAX_VISIBLE_SEARCH_ITEMS) {
            Ok(items) => {
                self.state.set_results(items);
                self.search_scroll.scroll_to_item(self.state.selected_index);
            }
            Err(e) => self.state.status_message = Some(format!("搜索失败: {}", labels::error(&e))),
        }
    }

    fn refresh_clipboard(&mut self, cx: &App) {
        let query = self.search_input.read(cx).text().to_owned();
        self.load_clipboard_page(Some(&query), self.clipboard_offset);
    }

    fn load_clipboard_page(&mut self, query: Option<&str>, offset: usize) {
        match self
            .service
            .clipboard_page_ui(query, offset, CLIPBOARD_PAGE_SIZE)
        {
            Ok((items, total)) => {
                if offset > 0 && offset >= total {
                    self.load_clipboard_page(query, 0);
                    return;
                }
                self.clipboard_items = items;
                self.clipboard_offset = offset;
                self.clipboard_total = total;
                self.clipboard_scroll.scroll_to_top_of_item(0);
            }
            Err(e) => {
                self.state.status_message = Some(format!("读取剪贴板失败: {}", labels::error(&e)))
            }
        }
    }

    /// Non-blocking async refresh via Tokio + GPUI `cx.spawn` (fixes P1-04).
    fn refresh_reminders_async(&mut self, cx: &mut Context<Self>) {
        self.reminder_refresh = self.reminder_refresh.wrapping_add(1);
        let generation = self.reminder_refresh;
        let svc = self.service.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.tokio.spawn(async move {
            let res = svc
                .list_reminders_ui()
                .await
                .map(|(mut defs, events, perm)| {
                    defs.retain(|def| {
                        matches!(
                            def.status,
                            ReminderDefinitionStatus::Enabled
                                | ReminderDefinitionStatus::Failed
                                | ReminderDefinitionStatus::Completed
                        )
                    });
                    defs.sort_by_key(|def| def.status == ReminderDefinitionStatus::Completed);
                    let info = reminder_details::descriptions(&defs, &events);
                    (defs, info, perm)
                });
            let _ = tx.send(res);
        });
        cx.spawn(async move |this, cx| {
            if let Ok(result) = rx.await {
                let _ = this.update(cx, |this, cx| {
                    if generation != this.reminder_refresh {
                        return;
                    }
                    match result {
                        Ok((defs, info, perm)) => {
                            this.reminder_info = info;
                            this.reminders = defs;
                            this.reminder_perm = perm;
                            this.login_prompt = this
                                .reminders
                                .iter()
                                .any(|def| def.status == ReminderDefinitionStatus::Enabled)
                                && this.login_state == LoginState::Disabled
                                && matches!(this.service.login_prompt_dismissed_ui(), Ok(false));
                        }
                        Err(e) => {
                            this.state.status_message =
                                Some(format!("读取提醒失败: {}", labels::error(&e)))
                        }
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn update_approval_badge(&self, cx: &App) {
        if let Some(shell) = cx.try_global::<crate::ShellGlobal>() {
            shell.0.update_approval_count(self.approvals.len());
        }
        if self.approvals.is_empty()
            || (self.is_visible() && self.state.view == LauncherView::Approvals)
        {
            cx.dismiss_system_notification(APPROVAL_NOTIFICATION_TAG)
                .detach();
        }
    }

    fn on_approval_change(&mut self, cx: &mut Context<Self>) {
        if self.new_shortcut.is_none() {
            self.new_shortcut = self.service.take_new_shortcut_ui();
        }
        if self.new_shortcut.is_some() && self.state.view == LauncherView::Search {
            let query = self.search_input.read(cx).text().to_owned();
            self.refresh_search(&query);
        }
        let previous: HashMap<_, _> = self
            .approvals
            .iter()
            .enumerate()
            .map(|(i, item)| (item.record.operation_id.clone(), i))
            .collect();
        self.refresh_approvals();
        self.update_approval_badge(cx);
        if self.is_visible() && self.state.view == LauncherView::Approvals {
            // New arrivals must not replace an existing item under the pointer.
            self.approvals.sort_by_key(|item| {
                previous
                    .get(&item.record.operation_id)
                    .copied()
                    .unwrap_or(usize::MAX)
            });
        } else if self
            .approvals
            .iter()
            .any(|item| !previous.contains_key(&item.record.operation_id))
        {
            cx.show_system_notification(gpui::SystemNotification {
                tag: APPROVAL_NOTIFICATION_TAG.into(),
                title: "DoTools · 新的审批申请".into(),
                body: "有操作等待审批，点击查看变更。".into(),
                actions: Vec::new(),
            });
        }
        cx.notify();
    }

    fn refresh_approvals(&mut self) {
        match self.service.list_pending_approvals_ui() {
            Ok(list) => {
                self.approvals = list
                    .into_iter()
                    .map(|record| ApprovalDisplayItem::load(&self.service, record))
                    .collect();
            }
            Err(e) => {
                self.approvals.clear();
                self.state.status_message =
                    Some(format!("读取审批列表失败: {}", labels::error(&e)));
            }
        }
        if self.navigation.review.as_ref().is_some_and(|id| {
            !self
                .approvals
                .iter()
                .any(|item| &item.record.operation_id == id)
        }) {
            self.navigation.clear();
        }
    }

    /// Non-blocking diagnostics collection (fixes P1-04).
    fn refresh_diagnostics_async(&self, cx: &mut Context<Self>) {
        let svc = self.service.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.tokio.spawn(async move {
            let res = svc.diagnostics_report().await.and_then(|d| {
                Ok((
                    d,
                    svc.recent_plugin_runs_ui()?,
                    svc.recent_audit_entries_ui()?,
                ))
            });
            let _ = tx.send(res);
        });
        cx.spawn(async move |this, cx| {
            if let Ok(result) = rx.await {
                let _ = this.update(cx, |this, cx| {
                    match result {
                        Ok((rep, runs, entries)) => {
                            this.diagnostics = Some(rep);
                            this.recent_runs = runs;
                            this.audit_entries = entries;
                        }
                        Err(e) => {
                            this.state.status_message =
                                Some(format!("读取诊断失败: {}", labels::error(&e)))
                        }
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Non-blocking MCP client detection + per-client privacy grants refresh.
    /// Uses independent epochs and in-flight mutation counters so a refresh started before or
    /// during any pending mutation can never clobber the mutation's newer state.
    fn refresh_mcp_state_async(&mut self, cx: &mut Context<Self>) {
        self.mcp_refresh_epoch = self.mcp_refresh_epoch.wrapping_add(1);
        let req_refresh_epoch = self.mcp_refresh_epoch;
        let req_guard_epoch = self.mcp_guard_epoch;
        let req_grant_mutation_epoch = self.mcp_grant_mutation_epoch;
        let guard_was_idle = self.mcp_guard_in_flight == 0;
        let grants_were_idle = self.mcp_grant_in_flight == 0;
        if guard_was_idle {
            self.mcp_guard = self.service.mcp_write_guard();
        }
        let svc = self.service.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.tokio.spawn_blocking(move || {
            let clients = svc.detect_mcp_clients_ui();
            let grants = svc.list_mcp_client_access_ui();
            let guard = svc.mcp_write_guard();
            let _ = tx.send((clients, grants, guard));
        });
        cx.spawn(async move |this, cx| {
            if let Ok((clients, grants, guard)) = rx.await {
                let _ = this.update(cx, |this, cx| {
                    if this.mcp_refresh_epoch != req_refresh_epoch {
                        return;
                    }
                    if guard_was_idle
                        && this.mcp_guard_in_flight == 0
                        && this.mcp_guard_epoch == req_guard_epoch
                    {
                        this.mcp_guard = guard;
                    }
                    match clients {
                        Ok(list) => this.mcp_clients = list,
                        Err(e) => {
                            this.state.status_message =
                                Some(format!("检测 AI 客户端失败: {}", labels::error(&e)));
                        }
                    }
                    if grants_were_idle
                        && this.mcp_grant_in_flight == 0
                        && this.mcp_grant_mutation_epoch == req_grant_mutation_epoch
                    {
                        match grants {
                            Ok(list) => this.mcp_grants = list,
                            Err(e) => {
                                this.state.status_message =
                                    Some(format!("读取 MCP 权限失败: {}", labels::error(&e)));
                            }
                        }
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn toggle_mcp_read_only(&mut self, cx: &mut Context<Self>) {
        if self.mcp_guard_in_flight > 0 {
            return;
        }
        let current = self.service.mcp_write_guard();
        if current.enforced_by_env {
            self.state.status_message = Some(
                "当前由环境变量 DOTOOLS_MCP_READ_ONLY / DOTOOLS_MCP_ALLOW_WRITES 强制锁定只读"
                    .into(),
            );
            cx.notify();
            return;
        }
        let next = !current.read_only;
        self.mcp_guard_in_flight += 1;
        self.mcp_guard_epoch = self.mcp_guard_epoch.wrapping_add(1);
        let req_guard_epoch = self.mcp_guard_epoch;
        let svc = self.service.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.tokio.spawn_blocking(move || {
            let res = svc.set_mcp_read_only_ui(next);
            let _ = tx.send(res);
        });
        cx.spawn(async move |this, cx| {
            if let Ok(result) = rx.await {
                let _ = this.update(cx, |this, cx| {
                    this.mcp_guard_in_flight = this.mcp_guard_in_flight.saturating_sub(1);
                    if this.mcp_guard_epoch != req_guard_epoch {
                        return;
                    }
                    match result {
                        Ok(guard) => {
                            this.mcp_guard = guard;
                            this.state.status_message = Some(if guard.read_only {
                                "已开启 MCP 全局只读保护：暂停所有 AI 写入/执行工具，仅允许只读查询与试运行"
                                    .into()
                            } else {
                                "已恢复 MCP 写入通道（高危操作仍需在原生审批中心逐一确认）".into()
                            });
                        }
                        Err(e) => {
                            this.state.status_message =
                                Some(format!("切换 MCP 只读保护失败: {}", labels::error(&e)));
                        }
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn install_mcp_client(&mut self, target: McpClientTarget, cx: &mut Context<Self>) {
        if !self.mcp_busy_targets.insert(target) {
            return;
        }
        let svc = self.service.clone();
        self.state.status_message =
            Some(format!("正在为 {} 写入 MCP 配置…", target.display_name()));
        cx.notify();

        let (tx, rx) = tokio::sync::oneshot::channel();
        self.tokio.spawn_blocking(move || {
            let res = svc.install_mcp_client_ui(target);
            let _ = tx.send(res);
        });
        cx.spawn(async move |this, cx| {
            if let Ok(result) = rx.await {
                let _ = this.update(cx, |this, cx| {
                    this.mcp_busy_targets.remove(&target);
                    match result {
                        Ok(out) => {
                            let backup_note = out
                                .backup_path
                                .as_deref()
                                .map(|_| "（已自动备份原配置）")
                                .unwrap_or("");
                            this.state.status_message = Some(format!(
                                "已为 {} 写入配置{}，重启该客户端后即可生效",
                                target.display_name(),
                                backup_note
                            ));
                            this.refresh_mcp_state_async(cx);
                        }
                        Err(e) => {
                            this.state.status_message = Some(format!(
                                "写入 {} 配置失败: {}",
                                target.display_name(),
                                labels::error(&e)
                            ));
                        }
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn uninstall_mcp_client(&mut self, target: McpClientTarget, cx: &mut Context<Self>) {
        if !self.mcp_busy_targets.insert(target) {
            return;
        }
        let svc = self.service.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.tokio.spawn_blocking(move || {
            let res = svc.uninstall_mcp_client_ui(target);
            let _ = tx.send(res);
        });
        cx.spawn(async move |this, cx| {
            if let Ok(result) = rx.await {
                let _ = this.update(cx, |this, cx| {
                    this.mcp_busy_targets.remove(&target);
                    match result {
                        Ok(out) => {
                            this.state.status_message = Some(if out.changed {
                                format!("已从 {} 移除 DoTools MCP 配置", target.display_name())
                            } else {
                                format!("{} 中未发现 DoTools 配置项", target.display_name())
                            });
                            this.refresh_mcp_state_async(cx);
                        }
                        Err(e) => {
                            this.state.status_message = Some(format!(
                                "移除 {} 配置失败: {}",
                                target.display_name(),
                                labels::error(&e)
                            ));
                        }
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn copy_mcp_snippet(&mut self, display_name: String, snippet: String, cx: &mut Context<Self>) {
        let svc = self.service.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.tokio.spawn_blocking(move || {
            let res = svc.copy_text_to_clipboard_ui(&snippet);
            let _ = tx.send(res);
        });
        cx.spawn(async move |this, cx| {
            if let Ok(result) = rx.await {
                let _ = this.update(cx, |this, cx| {
                    match result {
                        Ok(()) => {
                            this.state.status_message =
                                Some(format!("已复制 {display_name} 的 MCP 配置片段"));
                        }
                        Err(e) => {
                            this.state.status_message =
                                Some(format!("复制配置失败: {}", labels::error(&e)));
                        }
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn update_client_grant(
        &mut self,
        client_id: String,
        field: ClientGrantField,
        next_enabled: bool,
        cx: &mut Context<Self>,
    ) {
        let key = (client_id.clone(), field);
        // Serialize overlapping clicks on the exact same (client_id, field) so two SQLite writes
        // to the same boolean cannot commit out of order, while sibling fields remain concurrent.
        if !self.mcp_busy_grant_fields.insert(key.clone()) {
            return;
        }
        self.mcp_grant_in_flight += 1;
        self.mcp_grant_mutation_epoch = self.mcp_grant_mutation_epoch.wrapping_add(1);
        let req_field_epoch = *self
            .mcp_field_epochs
            .entry(key.clone())
            .and_modify(|e| *e = e.wrapping_add(1))
            .or_insert(1);

        let svc = self.service.clone();
        let cid_for_worker = client_id.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.tokio.spawn_blocking(move || {
            let res = svc.update_client_grant_field_ui(&cid_for_worker, field, next_enabled);
            let _ = tx.send(res);
        });
        cx.spawn(async move |this, cx| {
            if let Ok(result) = rx.await {
                let _ = this.update(cx, |this, cx| {
                    this.mcp_busy_grant_fields.remove(&key);
                    this.mcp_grant_in_flight = this.mcp_grant_in_flight.saturating_sub(1);
                    this.mcp_grant_mutation_epoch = this.mcp_grant_mutation_epoch.wrapping_add(1);
                    if this.mcp_field_epochs.get(&key).copied() != Some(req_field_epoch) {
                        return;
                    }
                    match result {
                        Ok(_updated) => {
                            // Update ONLY the mutated field on the cached row so concurrent
                            // toggles of sibling fields on the same client never clobber each other.
                            if let Some(slot) = this
                                .mcp_grants
                                .iter_mut()
                                .find(|row| row.grants.client_id == client_id)
                            {
                                field.set(&mut slot.grants, next_enabled);
                            }
                            this.state.status_message = Some(format!(
                                "已{} `{client_id}` 的{}权限",
                                if next_enabled { "开启" } else { "关闭" },
                                field.display_label()
                            ));
                        }
                        Err(e) => {
                            this.state.status_message =
                                Some(format!("保存客户端权限失败: {}", labels::error(&e)));
                        }
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn restore_tab_input(&self, cx: &mut Context<Self>) {
        let form = &self.state.shortcut_form;
        let value = if self.state.view == LauncherView::Reminders
            && let Some(editor) = &self.reminder_editor
        {
            editor.input().1.to_owned()
        } else if self.state.view == LauncherView::Shortcuts
            && let Some(text) = self.shortcuts.input_value()
        {
            text
        } else if self.state.view == LauncherView::QuickShortcutForm {
            match form.active_field {
                0 => form.name.clone(),
                1 => form.keyword.clone(),
                _ => form.url.clone(),
            }
        } else {
            self.tab_inputs
                .get(&self.state.view)
                .cloned()
                .unwrap_or_default()
        };
        self.search_input.update(cx, |input, cx| {
            input.accessible_role = if matches!(
                self.state.view,
                LauncherView::Search | LauncherView::Clipboard
            ) {
                gpui::Role::SearchInput
            } else {
                gpui::Role::TextInput
            };
            input.accessible_label = match self.state.view {
                LauncherView::Search => "搜索",
                LauncherView::Clipboard => "筛选剪贴板",
                LauncherView::Reminders => self
                    .reminder_editor
                    .as_ref()
                    .map_or("提醒标题", |editor| editor.input().0),
                LauncherView::QuickShortcutForm => {
                    ["指令名称", "触发关键词", "目标网址"][form.active_field.min(2)]
                }
                LauncherView::Shortcuts => "快捷指令",
                LauncherView::Diagnostics => "快捷键",
                _ => "输入",
            };
            input.restore_draft(value.replace(['\r', '\n'], " "), cx);
        });
    }

    pub fn switch_view(&mut self, view: LauncherView, cx: &mut Context<Self>) {
        self.navigation.clear();
        self.pending_removal = None;
        self.activation_epoch = self.activation_epoch.wrapping_add(1);
        if self.state.view != view {
            self.state.view = view;
            self.restore_tab_input(cx);
        }
        self.state.actions_panel_open = false;
        match view {
            LauncherView::Approvals => {
                self.refresh_approvals();
                self.update_approval_badge(cx);
            }
            LauncherView::QuickShortcutForm => {
                self.state.status_message =
                    Some("点击下方字段并在顶部输入框填写名称、关键词与 https:// 网址".into());
            }
            _ => self.reload_tab_data(cx),
        }
        cx.notify();
    }

    fn reload_tab_data(&mut self, cx: &mut Context<Self>) {
        if matches!(
            self.state.view,
            LauncherView::Diagnostics | LauncherView::Reminders
        ) && let Some(login) = cx.try_global::<crate::LoginGlobal>()
        {
            self.login_state = login.0.state();
            self.login_prompt = false;
        }
        match self.state.view {
            LauncherView::Search => {
                let q = self.search_input.read(cx).text().to_string();
                self.refresh_search(&q);
            }
            LauncherView::Clipboard => self.refresh_clipboard(cx),
            LauncherView::Reminders => self.refresh_reminders_async(cx),
            LauncherView::Mcp => self.refresh_mcp_state_async(cx),
            LauncherView::Diagnostics => self.refresh_diagnostics_async(cx),
            LauncherView::Shortcuts => self.refresh_shortcuts(),
            LauncherView::QuickShortcutForm | LauncherView::Approvals => {}
        }
    }

    /// Non-blocking item activation off GPUI UI thread (fixes P1-04).
    fn activate_item(&mut self, item: SearchItem, cx: &mut Context<Self>) {
        let id = item.id.clone();
        if !self.is_visible() || !self.activating.insert(id.clone()) {
            return;
        }
        // A late completion must not dismiss a new query or a reopened window.
        self.activation_epoch = self.activation_epoch.wrapping_add(1);
        let epoch = self.activation_epoch;
        let input = self.search_input.read(cx).text().to_string();
        let svc = self.service.clone();
        let title = item.title.clone();
        let kind = item.kind;
        self.state.status_message = Some(format!("正在执行 {title}…"));
        cx.notify();

        let (tx, rx) = tokio::sync::oneshot::channel();
        self.tokio.spawn(async move {
            let res = svc.activate_ui_item(&item, &input, false).await;
            let _ = tx.send(res);
        });
        cx.spawn(async move |this, cx| {
            let result = rx.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.activating.remove(&id);
                if this.activation_epoch != epoch {
                    return;
                }
                match result {
                    Ok(Ok(res)) => {
                        this.state.status_message =
                            Some(labels::activation(kind, &title, res.outcome, &res.message));
                        let q = this.search_input.read(cx).text().to_string();
                        this.refresh_search(&q);
                        if res.outcome == dotools_protocol::ExecutionOutcome::Succeeded {
                            this.auto_hide(window, cx);
                        }
                    }
                    Err(_) => this.state.status_message = Some("执行任务已中断".into()),
                    Ok(Err(e)) => {
                        this.state.status_message =
                            Some(format!("执行失败: {}", labels::error(&e)));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn toggle_pin_selected(&mut self, cx: &mut Context<Self>) {
        let Some(item) = self.state.selected_item().cloned() else {
            return;
        };
        match self.service.set_item_pinned_ui(&item, !item.pinned) {
            Ok(()) => {
                let q = self.search_input.read(cx).text().to_string();
                self.refresh_search(&q);
                self.state.actions_panel_open = false;
                self.state.status_message = Some(if item.pinned {
                    format!("已取消置顶: {}", item.title)
                } else {
                    format!("已置顶: {}", item.title)
                });
            }
            Err(e) => {
                self.state.status_message = Some(format!("置顶操作失败: {}", labels::error(&e)))
            }
        }
        cx.notify();
    }

    fn remove_selected_history(&mut self, cx: &mut Context<Self>) {
        let Some(item) = self.state.selected_item().cloned() else {
            return;
        };
        match self.service.remove_history_ui(&item.id.0) {
            Ok(_) => {
                let q = self.search_input.read(cx).text().to_string();
                self.refresh_search(&q);
                self.state.actions_panel_open = false;
                self.state.status_message = Some(format!("已从最近历史移除: {}", item.title));
            }
            Err(e) => {
                self.state.status_message = Some(format!("移除历史失败: {}", labels::error(&e)))
            }
        }
        cx.notify();
    }

    fn decide_approval(&mut self, operation_id: String, approve: bool, cx: &mut Context<Self>) {
        if self.approval_cooldown
            || !self
                .approvals
                .iter()
                .any(|item| item.record.operation_id == operation_id && (!approve || item.verified))
        {
            return;
        }
        match self.service.decide_approval_ui(&operation_id, approve) {
            Ok(rec) => {
                // A different operation can move under the pointer after refresh.
                // Some devices send separate single clicks for a double click.
                self.approval_cooldown = true;
                cx.spawn(async move |this, cx| {
                    cx.background_executor()
                        .timer(std::time::Duration::from_millis(500))
                        .await;
                    let _ = this.update(cx, |view, cx| {
                        view.approval_cooldown = false;
                        cx.notify();
                    });
                })
                .detach();
                // P0-06: Always report the authoritative returned OperationStatus (never claim Approved on Expired!)
                self.state.status_message = Some(match rec.status {
                    OperationStatus::Succeeded => format!("已批准并生效: {}", rec.operation_id),
                    OperationStatus::Rejected => format!("已拒绝变更: {}", rec.operation_id),
                    OperationStatus::Expired => {
                        format!("审批已过期，未能生效: {}", rec.operation_id)
                    }
                    OperationStatus::Cancelled => format!("审批已被取消: {}", rec.operation_id),
                    OperationStatus::PendingApproval => "等待审批".into(),
                    OperationStatus::Running => "正在执行".into(),
                    OperationStatus::Cancelling => "正在取消，等待执行结果".into(),
                    OperationStatus::HandoverRequired => "需要手动完成操作".into(),
                    OperationStatus::Failed => "操作失败，请查看诊断信息".into(),
                    OperationStatus::OutcomeUnknown => "结果未确认，请先检查执行状态再重试".into(),
                });
                self.refresh_approvals();
                let q = self.search_input.read(cx).text().to_string();
                self.refresh_search(&q);
            }
            Err(e) => {
                self.state.status_message = Some(format!("审批操作失败: {}", labels::error(&e)));
            }
        }
        cx.notify();
    }

    fn toggle_clipboard_enabled(&mut self, cx: &mut Context<Self>) {
        let mut policy = self.service.clipboard_policy();
        policy.enabled = !policy.enabled;
        match self.service.set_clipboard_policy(policy.clone()) {
            Ok(()) => {
                self.state.status_message = Some(if policy.enabled {
                    "剪贴板历史已启用（本地存储，OS 账号隔离，自动跳过敏感密码标记）".into()
                } else {
                    "剪贴板历史已暂停采集".into()
                });
            }
            Err(e) => {
                self.state.status_message =
                    Some(format!("更新剪贴板策略失败: {}", labels::error(&e)));
            }
        }
        self.refresh_clipboard(cx);
        cx.notify();
    }

    fn create_quick_reminder(&mut self, cx: &mut Context<Self>) {
        if self.reminder_busy || self.search_input.read(cx).is_composing() {
            return;
        }
        self.reminder_busy = true;
        cx.notify();
        let submitted = self.tab_inputs.get(&LauncherView::Reminders).cloned();
        let raw = self.search_input.read(cx).text().trim().to_string();
        let title = if raw.is_empty() {
            "站起来喝水休息".to_string()
        } else {
            raw
        };
        let svc = self.service.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.tokio.spawn(async move {
            let res = svc
                .create_reminder_ui(title, ScheduleSpec::RelativeSeconds { delay_seconds: 600 })
                .await;
            let _ = tx.send(res);
        });
        cx.spawn(async move |this, cx| {
            let result = rx.await;
            let created = matches!(result, Ok(Ok(_)));
            let _ = this.update(cx, |this, cx| {
                match result {
                    Ok(Ok(def)) => {
                        this.state.status_message =
                            Some(format!("已创建 10 分钟后提醒: {}", def.title));
                        // Only clear the submitted draft, never a newly typed title.
                        if this.tab_inputs.get(&LauncherView::Reminders) == submitted.as_ref() {
                            this.tab_inputs.remove(&LauncherView::Reminders);
                            if this.state.view == LauncherView::Reminders
                                && !this.search_input.read(cx).is_composing()
                            {
                                this.restore_tab_input(cx);
                            }
                        }
                        this.refresh_reminders_async(cx);
                    }
                    Ok(Err(e)) => {
                        this.state.status_message =
                            Some(format!("创建提醒失败: {}", labels::error(&e)))
                    }
                    Err(_) => this.state.status_message = Some("创建提醒任务已中断".into()),
                }
                cx.notify();
            });
            if created {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(500))
                    .await;
            }
            let _ = this.update(cx, |this, cx| {
                this.reminder_busy = false;
                cx.notify();
            });
        })
        .detach();
    }

    fn submit_quick_shortcut(&mut self, cx: &mut Context<Self>) {
        if self.shortcut_busy || self.search_input.read(cx).is_composing() {
            return;
        }
        let submitted = self.state.shortcut_form.clone();
        let manifest_json = match submitted.build_manifest_json() {
            Ok(j) => j,
            Err(e) => {
                self.state.status_message =
                    Some(format!("快捷指令校验失败: {}", labels::error(&e)));
                cx.notify();
                return;
            }
        };
        self.shortcut_busy = true;
        cx.notify();
        let svc = self.service.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.tokio.spawn(async move {
            let res =
                tokio::task::spawn_blocking(move || svc.create_local_shortcut_ui(&manifest_json))
                    .await;
            if let Ok(res) = res {
                let _ = tx.send(res);
            }
        });
        cx.spawn(async move |this, cx| {
            let result = rx.await;
            let _ = this.update(cx, |this, cx| {
                this.shortcut_busy = false;
                match result {
                    Ok(Ok(_)) => {
                        this.state.status_message = Some("快捷指令已创建并立即生效！".into());
                        if this.state.shortcut_form == submitted
                            && !this.search_input.read(cx).is_composing()
                        {
                            this.state.shortcut_form = Default::default();
                            if this.state.view == LauncherView::QuickShortcutForm {
                                this.tab_inputs.remove(&LauncherView::Search);
                                this.switch_view(LauncherView::Search, cx);
                            }
                        }
                    }
                    Ok(Err(e)) => {
                        use dotools_protocol::ErrorCode;
                        this.state.status_message = Some(
                            if matches!(
                                e.code,
                                ErrorCode::RevisionConflict | ErrorCode::KeywordConflict
                            ) || e.message.starts_with("trigger keyword conflict:")
                            {
                                "关键词或指令已存在，请更换关键词或查看管理指令".into()
                            } else {
                                format!("创建快捷指令失败: {}", labels::error(&e))
                            },
                        )
                    }
                    Err(_) => this.state.status_message = Some("创建快捷指令任务已中断".into()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.search_input.read(cx).is_composing() {
            // PRD §3.2: Never let Enter / arrows / shortcuts hijack an active CJK IME composition
            return;
        }
        let key = event.keystroke.key.as_str();
        let mods = event.keystroke.modifiers;
        if event.is_held
            && (key == "enter"
                || ((mods.control || mods.platform) && matches!(key.as_bytes(), [b'1'..=b'9'])))
        {
            cx.stop_propagation();
            return;
        }

        // The editor is single-line. Don't also insert a newline or tab after
        // dispatching one of these keys to the launcher.
        if matches!(
            key,
            "enter" | "tab" | "backspace" | "escape" | "up" | "down"
        ) {
            cx.stop_propagation();
        }

        if self.pending_removal.is_some() {
            if key == "enter" && mods.control {
                self.confirm_removal(cx);
            } else if key == "escape" {
                self.pending_removal = None;
                cx.notify();
            }
            return;
        }

        if key == "tab" && mods.control {
            self.move_tab(mods.shift, cx);
            return;
        }
        if key == "escape" {
            if self.state.view == LauncherView::Reminders && self.reminder_editor.is_some() {
                self.cancel_reminder_editor(cx);
                return;
            }
            if self.navigation.review.take().is_some() {
                cx.notify();
                return;
            }
            if self.state.actions_panel_open {
                self.state.actions_panel_open = false;
                cx.notify();
                return;
            }
            if self.state.view == LauncherView::Shortcuts && self.exit_shortcut_detail(cx) {
                return;
            }
            if self.state.view != LauncherView::Search {
                self.switch_view(LauncherView::Search, cx);
                return;
            }
            if !self.search_input.read(cx).text().is_empty() {
                let next = self
                    .search_input
                    .update(cx, |inp, icx| inp.clear_direct(icx));
                self.on_query_updated(&next, cx);
                return;
            }
            if self.state.handle_esc() == EscOutcome::HideWindow {
                self.on_window_hidden(cx);
                crate::hide_native_window(window, cx);
            }
            return;
        }

        if key == "backspace" {
            let next = self
                .search_input
                .update(cx, |inp, icx| inp.backspace_direct(icx));
            window.notify_text_input_changed(&self.search_input.focus_handle(cx));
            self.on_query_updated(&next, cx);
            return;
        }

        // P0-05: Scope Search navigation & quick-select strictly to Search view so other tabs never
        // accidentally execute invisible search results.
        if self.state.view != LauncherView::Search {
            self.on_tab_key(event, cx);
            return;
        }

        if key == "down" || (mods.control && key == "n") {
            self.state.move_selection(1);
            self.search_scroll.scroll_to_item(self.state.selected_index);
            cx.notify();
            return;
        }
        if key == "up" || (mods.control && key == "p") {
            self.state.move_selection(-1);
            self.search_scroll.scroll_to_item(self.state.selected_index);
            cx.notify();
            return;
        }
        if key == "tab" || ((mods.platform || mods.control) && key == "k") {
            if self
                .state
                .selected_item()
                .is_some_and(|item| !AppService::can_pin_item(item.kind))
            {
                self.state.actions_panel_open = false;
                self.state.status_message = Some("即时结果可按回车复制，无法置顶".into());
            } else {
                self.state.toggle_actions_panel();
            }
            self.search_scroll.scroll_to_item(self.state.selected_index);
            cx.notify();
            return;
        }
        if (mods.platform || mods.control)
            && let Some(digit) = key.chars().next().filter(|c| ('1'..='9').contains(c))
        {
            let idx = (digit as u8 - b'0') as usize;
            if self.state.quick_select(idx).is_some() {
                self.activate_visible_selection(cx);
            }
            return;
        }
        if key == "enter" {
            self.activate_visible_selection(cx);
        }
    }

    fn activate_visible_selection(&mut self, cx: &mut Context<Self>) {
        let Some(item) = self.state.selected_item().cloned() else {
            return;
        };
        // A manual scroll or a number shortcut may target a hidden row.
        // Reveal the whole selection before accepting an activation.
        let index = self.state.selected_index;
        let viewport = self.search_scroll.bounds();
        let visible = self
            .search_scroll
            .bounds_for_item(index)
            .is_some_and(|mut row| {
                row.origin += self.search_scroll.offset();
                row.top() >= viewport.top() && row.bottom() <= viewport.bottom()
            });
        self.search_scroll.scroll_to_item(index);
        if visible {
            self.activate_item(item, cx);
        } else {
            cx.notify();
        }
    }

    fn render_nav_tabs(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let approval_count = self.approvals.len();
        let tab = |id: &'static str, label: String, view: LauncherView, active: bool| {
            div()
                .id(id)
                .role(gpui::Role::Tab)
                .aria_label(label.clone())
                .aria_selected(active)
                .debug_selector(|| id.into())
                .px(px(10.0))
                .py(px(4.0))
                .rounded(px(6.0))
                .text_xs()
                .cursor_pointer()
                .bg(if active { rgb(0x2d3748) } else { rgb(0x16181d) })
                .text_color(if active {
                    rgb(0x93c5fd)
                } else {
                    rgb(labels::SECONDARY)
                })
                .on_click(cx.listener(move |this, _, _window, cx| {
                    this.switch_view(view, cx);
                }))
                .child(label)
        };

        div()
            .id("launcher-tabs")
            .role(gpui::Role::TabList)
            .aria_label("功能页签")
            .flex()
            .items_center()
            .gap(px(6.0))
            .px(px(14.0))
            .py(px(6.0))
            .border_b_1()
            .border_color(rgb(0x262b36))
            .child(tab(
                "tab-search",
                "搜索".into(),
                LauncherView::Search,
                self.state.view == LauncherView::Search,
            ))
            .child(tab(
                "tab-clipboard",
                "剪贴板".into(),
                LauncherView::Clipboard,
                self.state.view == LauncherView::Clipboard,
            ))
            .child(tab(
                "tab-reminders",
                "提醒".into(),
                LauncherView::Reminders,
                self.state.view == LauncherView::Reminders,
            ))
            .child(tab(
                "tab-approvals",
                if approval_count > 0 {
                    format!("审批 ({approval_count})")
                } else {
                    "审批".into()
                },
                LauncherView::Approvals,
                self.state.view == LauncherView::Approvals,
            ))
            .child(tab(
                "tab-mcp",
                if self.mcp_guard.read_only {
                    "MCP (只读)".into()
                } else {
                    "MCP".into()
                },
                LauncherView::Mcp,
                self.state.view == LauncherView::Mcp,
            ))
            .child(tab(
                "tab-shortcut",
                "快捷指令".into(),
                LauncherView::QuickShortcutForm,
                matches!(
                    self.state.view,
                    LauncherView::QuickShortcutForm | LauncherView::Shortcuts
                ),
            ))
            .child(tab(
                "tab-diag",
                "诊断".into(),
                LauncherView::Diagnostics,
                self.state.view == LauncherView::Diagnostics,
            ))
    }

    fn render_search_body(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let mut list = div()
            .id("search-scroll")
            .role(gpui::Role::ListBox)
            .aria_label("搜索结果")
            .debug_selector(|| "search-scroll".into())
            .track_scroll(&self.search_scroll)
            .min_h_0()
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .flex_1()
            .p(px(8.0))
            .gap(px(4.0));

        if self.state.items.is_empty() {
            list = list.child(
                div()
                    .p(px(24.0))
                    .text_sm()
                    .text_color(rgb(labels::SECONDARY))
                    .child("暂无匹配结果 — 试试输入应用名/拼音首字母、=1+2*3、uuid 或让 AI 通过 MCP 创建快捷指令。"),
            );
        } else {
            for (idx, item) in self
                .state
                .items
                .iter()
                .take(MAX_VISIBLE_SEARCH_ITEMS)
                .enumerate()
            {
                let selected = idx == self.state.selected_index;
                let badge = kind_badge(item.kind);
                let item_clone = item.clone();
                let title_prefix = if item.pinned { "★ " } else { "" };
                list = list.child(
                    div()
                        .id(("search-row", idx))
                        .role(gpui::Role::ListBoxOption)
                        .aria_label(format!(
                            "{}{} · {badge}",
                            if item.pinned { "已置顶 " } else { "" },
                            single_line(&item.title)
                        ))
                        .aria_description(single_line(&search_subtitle(item)))
                        .aria_selected(selected)
                        .aria_position_in_set(idx + 1)
                        .aria_size_of_set(self.state.items.len().min(MAX_VISIBLE_SEARCH_ITEMS))
                        .debug_selector(|| format!("search-row-{idx}"))
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .justify_between()
                        .px(px(12.0))
                        .py(px(8.0))
                        .rounded(px(8.0))
                        .cursor_pointer()
                        .bg(if selected {
                            rgb(0x263145)
                        } else {
                            rgb(0x16181d)
                        })
                        .on_click(cx.listener(
                            move |this, event: &gpui::ClickEvent, _window, cx| {
                                if event.click_count() == 1 {
                                    this.activate_item(item_clone.clone(), cx);
                                }
                            },
                        ))
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .flex_1()
                                .min_w(px(0.))
                                .overflow_hidden()
                                .gap(px(2.0))
                                .child(
                                    div()
                                        .text_sm()
                                        .truncate()
                                        .text_color(rgb(if item.stale {
                                            labels::SECONDARY
                                        } else {
                                            0xf9fafb
                                        }))
                                        .child(format!(
                                            "{title_prefix}{}",
                                            single_line(&item.title)
                                        )),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .truncate()
                                        .text_color(rgb(labels::SECONDARY))
                                        .child(single_line(&search_subtitle(item))),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_shrink_0()
                                .items_center()
                                .flex_shrink_0()
                                .gap(px(6.0))
                                .child(
                                    div()
                                        .px(px(6.0))
                                        .py(px(2.0))
                                        .rounded(px(4.0))
                                        .bg(rgb(0x1f2937))
                                        .text_xs()
                                        .text_color(rgb(if item.stale {
                                            labels::SECONDARY
                                        } else {
                                            0x93c5fd
                                        }))
                                        .child(badge),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(rgb(labels::SECONDARY))
                                        .child(labels::quick_key(&(idx + 1).to_string())),
                                ),
                        ),
                );
            }
        }

        let mut body = div().flex().flex_col().flex_1().min_h_0().child(list);
        // Keep the panel outside the scrolling region so it cannot cover the selection.
        if self.state.actions_panel_open
            && let Some(selected) = self.state.selected_item().cloned()
            && AppService::can_pin_item(selected.kind)
        {
            let pin_label = if selected.pinned {
                "取消置顶"
            } else {
                "置顶到顶部"
            };
            body = body.child(
                div()
                    .debug_selector(|| "search-actions".into())
                    .flex_shrink_0()
                    .mx(px(8.0))
                    .mb(px(4.0))
                    .mt(px(4.0))
                    .p(px(8.0))
                    .rounded(px(8.0))
                    .border_1()
                    .border_color(rgb(0x3b82f6))
                    .bg(rgb(0x1b2230))
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(0x93c5fd))
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .child(format!("操作面板 · {}", single_line(&selected.title))),
                    )
                    .child(
                        div()
                            .flex()
                            .gap(px(6.0))
                            .child(
                                div()
                                    .id("act-pin")
                                    .role(gpui::Role::Button)
                                    .aria_label(pin_label)
                                    .debug_selector(|| "act-pin".into())
                                    .px(px(8.0))
                                    .py(px(3.0))
                                    .rounded(px(4.0))
                                    .cursor_pointer()
                                    .bg(rgb(0x2563eb))
                                    .text_xs()
                                    .text_color(rgb(0xffffff))
                                    .on_click(cx.listener(|this, _, _window, cx| {
                                        this.toggle_pin_selected(cx);
                                    }))
                                    .child(pin_label),
                            )
                            .child(
                                div()
                                    .id("act-rm-hist")
                                    .role(gpui::Role::Button)
                                    .aria_label("移出历史")
                                    .px(px(8.0))
                                    .py(px(3.0))
                                    .rounded(px(4.0))
                                    .cursor_pointer()
                                    .bg(rgb(0x7f1d1d))
                                    .text_xs()
                                    .text_color(rgb(0xfecaca))
                                    .on_click(cx.listener(|this, _, _window, cx| {
                                        this.remove_selected_history(cx);
                                    }))
                                    .child("移出历史"),
                            ),
                    ),
            );
        }

        body
    }

    fn render_quick_shortcut_body(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let f = &self.state.shortcut_form;
        let field_row =
            |id: &'static str, idx: usize, label: &'static str, val: &str, hint: &'static str| {
                let active = f.active_field == idx;
                div()
                    .id(id)
                    .role(gpui::Role::Button)
                    .aria_label(format!("编辑{label}"))
                    .debug_selector(|| id.into())
                    .flex()
                    .items_center()
                    .justify_between()
                    .px(px(12.0))
                    .py(px(8.0))
                    .rounded(px(6.0))
                    .cursor_pointer()
                    .border_1()
                    .border_color(if active { rgb(0x3b82f6) } else { rgb(0x262b36) })
                    .bg(rgb(0x1c2028))
                    .on_click(cx.listener(move |this, _, _window, cx| {
                        this.state.shortcut_form.active_field = idx;
                        this.restore_tab_input(cx);
                        cx.notify();
                    }))
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(labels::SECONDARY))
                            .child(label),
                    )
                    .child(
                        div()
                            .text_sm()
                            .text_color(if val.is_empty() {
                                rgb(labels::SECONDARY)
                            } else {
                                rgb(0xf9fafb)
                            })
                            .child(if val.is_empty() {
                                hint.to_string()
                            } else {
                                val.to_string()
                            }),
                    )
            };

        div()
            .flex()
            .flex_col()
            .flex_1()
            .p(px(14.0))
            .gap(px(8.0))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(0x93c5fd))
                            .child("创建 HTTPS 快捷指令 · 点击字段后在顶部编辑"),
                    )
                    .child(management::button(
                        "manage-shortcuts",
                        "管理指令",
                        cx,
                        |this, cx| {
                            this.switch_view(LauncherView::Shortcuts, cx);
                        },
                    )),
            )
            .child(field_row(
                "sc-name",
                0,
                "指令名称",
                &f.name,
                "例如：DoTools GitHub 仓库",
            ))
            .child(field_row("sc-kw", 1, "触发关键词", &f.keyword, "例如：dt"))
            .child(field_row(
                "sc-url",
                2,
                "目标网址",
                &f.url,
                "https://github.com/liangmang-ai/dotools",
            ))
            .child(
                div()
                    .id("sc-submit")
                    .role(gpui::Role::Button)
                    .aria_label("创建快捷指令")
                    .debug_selector(|| "sc-submit".into())
                    .mt(px(6.0))
                    .px(px(12.0))
                    .py(px(7.0))
                    .rounded(px(6.0))
                    .cursor_pointer()
                    .bg(rgb(0x2563eb))
                    .text_sm()
                    .text_color(rgb(0xffffff))
                    .on_click(cx.listener(|this, _, _window, cx| {
                        this.submit_quick_shortcut(cx);
                    }))
                    .child(if self.shortcut_busy {
                        "正在创建…"
                    } else {
                        "创建快捷指令"
                    }),
            )
    }

    fn render_clipboard_body(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let policy = self.service.clipboard_policy();
        let mut container = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .p(px(12.0))
            .gap(px(8.0));
        container = container.child(
            div()
                .flex()
                .items_center()
                .flex_shrink_0()
                .justify_between()
                .p(px(8.0))
                .rounded(px(8.0))
                .bg(rgb(0x1e222a))
                .child(
                    div()
                        .text_xs()
                        .text_color(rgb(0xd1d5db))
                        .flex_1()
                        .min_w_0()
                        .child(if policy.enabled {
                            "剪贴板历史已启用。点击记录复制，再到目标应用手动粘贴。"
                        } else {
                            "剪贴板历史默认关闭（保护隐私），点击右侧按钮显式开启"
                        }),
                )
                .child(
                    div()
                        .flex()
                        .gap(px(6.0))
                        .flex_shrink_0()
                        .child(
                            div()
                                .id("cb-clear")
                                .role(gpui::Role::Button)
                                .aria_label("清空非置顶")
                                .debug_selector(|| "cb-clear".into())
                                .px(px(8.0))
                                .py(px(4.0))
                                .rounded(px(6.0))
                                .cursor_pointer()
                                .bg(rgb(0x7f1d1d))
                                .text_xs()
                                .text_color(rgb(0xfecaca))
                                .on_click(cx.listener(|this, _, _window, cx| {
                                    this.request_removal(Removal::UnpinnedClipboard, cx);
                                }))
                                .child("清空非置顶"),
                        )
                        .child(
                            div()
                                .id("cb-toggle")
                                .role(gpui::Role::Button)
                                .aria_label(if policy.enabled {
                                    "暂停采集"
                                } else {
                                    "启用剪贴板历史"
                                })
                                .debug_selector(|| "cb-toggle".into())
                                .px(px(10.0))
                                .py(px(4.0))
                                .rounded(px(6.0))
                                .cursor_pointer()
                                .bg(if policy.enabled {
                                    rgb(0x374151)
                                } else {
                                    rgb(0x2563eb)
                                })
                                .text_xs()
                                .text_color(rgb(0xffffff))
                                .on_click(cx.listener(|this, _, _window, cx| {
                                    this.toggle_clipboard_enabled(cx);
                                }))
                                .child(if policy.enabled {
                                    "暂停采集"
                                } else {
                                    "启用剪贴板历史"
                                }),
                        ),
                ),
        );

        let start = self.clipboard_offset;
        let end = start + self.clipboard_items.len();
        let mut pager = div()
            .flex()
            .items_center()
            .flex_shrink_0()
            .gap(px(12.0))
            .text_xs()
            .text_color(rgb(labels::SECONDARY))
            .child(if self.clipboard_total == 0 {
                "暂无记录".to_owned()
            } else {
                format!(
                    "第 {}–{} 条，共 {} 条",
                    start + 1,
                    end,
                    self.clipboard_total
                )
            });
        for (id, label, offset, enabled) in [
            (
                "clipboard-prev",
                "上一页",
                start.saturating_sub(CLIPBOARD_PAGE_SIZE),
                start > 0,
            ),
            ("clipboard-next", "下一页", end, end < self.clipboard_total),
        ] {
            if enabled {
                pager = pager.child(
                    div()
                        .id(id)
                        .role(gpui::Role::Button)
                        .aria_label(label)
                        .debug_selector(|| id.into())
                        .cursor_pointer()
                        .text_color(rgb(0x93c5fd))
                        .child(label)
                        .on_click(cx.listener(move |view, _, _, cx| {
                            let query = view.search_input.read(cx).text().to_owned();
                            view.load_clipboard_page(Some(&query), offset);
                            cx.notify();
                        })),
                );
            }
        }
        container = container.child(pager);
        let mut list = div()
            .id("clipboard-scroll")
            .debug_selector(|| "clipboard-scroll".into())
            .track_scroll(&self.clipboard_scroll)
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .gap(px(6.0))
            .overflow_y_scroll();
        for (idx, entry) in self.clipboard_items.iter().enumerate() {
            let preview = entry
                .text_content
                .as_deref()
                .unwrap_or("[图片条目]")
                .chars()
                .take(128)
                .map(|c| if c.is_whitespace() { ' ' } else { c })
                .collect::<String>();
            let deletion_id = entry.id.clone();
            let deletion_preview = preview.clone();
            let copy_id = entry.id.clone();
            let entry_id = entry.id.clone();
            let next_pinned = !entry.pinned;
            list = list.child(
                div()
                    .id(("cb-item", idx))
                    .flex_shrink_0()
                    .debug_selector(|| format!("clipboard-row-{idx}"))
                    .flex()
                    .items_center()
                    .justify_between()
                    .px(px(10.0))
                    .py(px(7.0))
                    .rounded(px(6.0))
                    .bg(rgb(self.navigation.color(&entry.id, 0x1c2028)))
                    .child(
                        div()
                            .id(("cb-copy", idx))
                            .role(gpui::Role::Button)
                            .aria_label(format!("复制第 {} 条 {preview}", idx + 1))
                            .min_w_0()
                            .truncate()
                            .debug_selector(|| format!("cb-copy-{idx}"))
                            .flex_1()
                            .cursor_pointer()
                            .text_sm()
                            .text_color(rgb(0xe5e7eb))
                            .on_click(cx.listener(move |this, _, _window, cx| {
                                this.copy_history_item(&copy_id, cx);
                            }))
                            .child(preview),
                    )
                    .child(
                        div()
                            .id(("cb-pin", idx))
                            .role(gpui::Role::Button)
                            .aria_label(format!(
                                "{}第 {} 条",
                                if entry.pinned {
                                    "取消置顶"
                                } else {
                                    "置顶"
                                },
                                idx + 1
                            ))
                            .debug_selector(|| format!("cb-pin-{idx}"))
                            .flex_shrink_0()
                            .px(px(6.0))
                            .py(px(2.0))
                            .rounded(px(4.0))
                            .cursor_pointer()
                            .bg(rgb(0x272d38))
                            .text_xs()
                            .text_color(if entry.pinned {
                                rgb(0xf59e0b)
                            } else {
                                rgb(labels::SECONDARY)
                            })
                            .on_click(cx.listener(move |this, _, _window, cx| {
                                if let Err(error) =
                                    this.service.set_clipboard_pinned_ui(&entry_id, next_pinned)
                                {
                                    this.state.status_message =
                                        Some(removals::failure("置顶操作", error));
                                }
                                this.refresh_clipboard(cx);
                                cx.notify();
                            }))
                            .child(if entry.pinned {
                                "★ 已置顶"
                            } else {
                                "置顶"
                            }),
                    )
                    .child(management::button(
                        format!("cb-delete-{idx}"),
                        "删除",
                        cx,
                        move |this, cx| {
                            this.request_removal(
                                Removal::Clipboard {
                                    id: deletion_id.clone(),
                                    preview: deletion_preview.clone(),
                                },
                                cx,
                            );
                        },
                    )),
            );
        }
        container.child(list)
    }

    fn render_reminders_body(&self, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some(editor) = self.reminder_editor.as_ref() {
            return self.render_editor(editor, cx);
        }
        let mut container = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .p(px(12.0))
            .gap(px(8.0));
        container = container.child(
            div()
                .flex()
                .items_center()
                .flex_shrink_0()
                .justify_between()
                .p(px(8.0))
                .rounded(px(8.0))
                .bg(rgb(0x1e222a))
                .child(div().text_xs().text_color(rgb(0xd1d5db)).child(format!(
                    "共 {} 项提醒 · 系统通知权限 {}",
                    self.reminders.len(),
                    labels::notification_permission(self.reminder_perm)
                )))
                .child(management::button(
                    "rem-refresh",
                    "刷新",
                    cx,
                    |this, cx| this.refresh_reminders_async(cx),
                ))
                .child(management::button(
                    "rem-new",
                    "指定时间或周期",
                    cx,
                    |this, cx| this.open_reminder_editor(None, cx),
                ))
                .child(
                    div()
                        .id("rem-quick-add")
                        .role(gpui::Role::Button)
                        .aria_label("创建 10 分钟后的提醒")
                        .debug_selector(|| "rem-quick-add".into())
                        .px(px(10.0))
                        .py(px(4.0))
                        .rounded(px(6.0))
                        .cursor_pointer()
                        .bg(rgb(0x2563eb))
                        .text_xs()
                        .text_color(rgb(0xffffff))
                        .when(self.reminder_busy, |button| button.opacity(0.5))
                        .on_click(cx.listener(|this, event: &gpui::ClickEvent, _window, cx| {
                            if event.click_count() == 1 {
                                this.create_quick_reminder(cx);
                            }
                        }))
                        .child("+ 10分钟后提醒"),
                ),
        );

        if self.login_prompt {
            container = container.child(
                div()
                    .flex()
                    .flex_shrink_0()
                    .items_center()
                    .gap(px(8.))
                    .p(px(8.))
                    .rounded(px(6.))
                    .bg(rgb(0x1b3347))
                    .child(
                        div()
                            .flex_1()
                            .text_xs()
                            .text_color(rgb(0xf3f4f6))
                            .child("提醒需要 DoTools 在后台运行。是否在登录时自动启动？"),
                    )
                    .child(management::button(
                        "login-enable",
                        "开启登录启动",
                        cx,
                        |this, cx| this.set_login_item(true, cx),
                    ))
                    .child(management::button(
                        "login-later",
                        "暂不开启",
                        cx,
                        Self::dismiss_login_prompt,
                    )),
            );
        }

        if self.reminders.is_empty() {
            container = container.child(
                div()
                    .p(px(16.0))
                    .text_sm()
                    .text_color(rgb(labels::SECONDARY))
                    .child("暂无活跃提醒 — 可在顶部输入标题点「+ 10分钟后提醒」，或直接对话 AI 通过 MCP 创建。"),
            );
        } else {
            let mut list = div()
                .id("reminder-scroll")
                .role(gpui::Role::List)
                .aria_label("提醒列表")
                .track_scroll(&self.navigation.reminders)
                .debug_selector(|| "reminder-scroll".into())
                .flex()
                .flex_col()
                .flex_1()
                .min_h_0()
                .gap(px(6.0))
                .overflow_y_scroll();
            for (idx, rem) in self.reminders.iter().enumerate() {
                let rid = rem.id.clone();
                let title = approval_details::quote(&rem.title);
                let rev = rem.revision;
                let edit = rem.clone();
                let info = self.reminder_info.get(&rem.id).cloned().unwrap_or_default();
                list = list.child(
                    div()
                        .id(("rem-row", idx))
                        .role(gpui::Role::ListItem)
                        .aria_label(single_line(&rem.title))
                        .aria_description(info.clone())
                        .gap(px(6.))
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .justify_between()
                        .px(px(10.0))
                        .py(px(7.0))
                        .rounded(px(6.0))
                        .bg(rgb(self.navigation.color(&rem.id, 0x1c2028)))
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .flex_1()
                                .min_w_0()
                                .child(
                                    div()
                                        .truncate()
                                        .text_sm()
                                        .text_color(rgb(0xf3f4f6))
                                        .child(single_line(&rem.title)),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(rgb(labels::SECONDARY))
                                        .whitespace_normal()
                                        .child(info),
                                ),
                        )
                        .when(rem.status == ReminderDefinitionStatus::Enabled, |row| {
                            row.child(management::button(
                                format!("reminder-edit-{idx}"),
                                "编辑",
                                cx,
                                move |this, cx| this.open_reminder_editor(Some(&edit), cx),
                            ))
                        })
                        .when(rem.status != ReminderDefinitionStatus::Completed, |row| {
                            row.child(
                                div()
                                    .id(("rem-del", idx))
                                    .role(gpui::Role::Button)
                                    .aria_label(format!("取消提醒 {}", rem.title))
                                    .flex_shrink_0()
                                    .debug_selector(|| format!("reminder-delete-{idx}"))
                                    .px(px(8.0))
                                    .py(px(3.0))
                                    .rounded(px(4.0))
                                    .cursor_pointer()
                                    .bg(rgb(0x7f1d1d))
                                    .text_xs()
                                    .text_color(rgb(0xfecaca))
                                    .on_click(cx.listener(move |this, _, _window, cx| {
                                        this.request_removal(
                                            Removal::Reminder {
                                                id: rid.clone(),
                                                title: title.clone(),
                                                revision: rev,
                                            },
                                            cx,
                                        );
                                    }))
                                    .child("取消"),
                            )
                        }),
                );
            }
            container = container.child(list);
        }
        container
    }

    fn approval_button(
        &self,
        item: &ApprovalDisplayItem,
        idx: usize,
        approve: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let (kind, label, color) = if approve {
            ("accept", "批准", labels::APPROVE)
        } else {
            ("reject", "拒绝", labels::REJECT)
        };
        let operation_id = item.record.operation_id.clone();
        let button = div()
            .id(kind)
            .role(gpui::Role::Button)
            .aria_label(format!(
                "{label}第 {} 项 {}",
                idx + 1,
                single_line(&item.headline)
            ))
            .when(
                self.approval_cooldown || (approve && !item.verified),
                |btn| btn.aria_description("暂不可用"),
            )
            .debug_selector(|| format!("approval-{kind}-{idx}"))
            .px(px(10.0))
            .py(px(4.0))
            .rounded(px(6.0))
            .bg(rgb(color))
            .text_xs()
            .text_color(rgb(0xffffff))
            .child(label);
        if self.approval_cooldown || (approve && !item.verified) {
            return button.opacity(0.45);
        }
        button.cursor_pointer().on_click(cx.listener(
            move |this, event: &gpui::ClickEvent, _window, cx| {
                if event.click_count() == 1 {
                    this.decide_approval(operation_id.clone(), approve, cx);
                }
            },
        ))
    }

    fn render_approvals_body(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let mut container = div()
            .id("approval-scroll")
            .role(gpui::Role::List)
            .aria_label("待审批请求")
            .track_scroll(&self.navigation.approvals)
            .debug_selector(|| "approval-scroll".into())
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .p(px(12.0))
            .gap(px(8.0));
        if self.approvals.is_empty() {
            container = container.child(
                div()
                    .p(px(20.0))
                    .text_sm()
                    .text_color(rgb(labels::SECONDARY))
                    .child(
                        "暂无待审批的高危插件/删除变更（所有 AI 高危操作必须在此由用户本人确认）。",
                    ),
            );
        } else {
            for (idx, item) in self.approvals.iter().enumerate() {
                if self
                    .navigation
                    .review
                    .as_ref()
                    .is_some_and(|id| id != &item.record.operation_id)
                {
                    continue;
                }
                container = container.child(
                    div()
                        .id(format!("approval-{}", item.record.operation_id))
                        .role(gpui::Role::ListItem)
                        .aria_label(item.headline.clone())
                        .aria_description(format!(
                            "{} {}",
                            item.permissions_label, item.preview_summary
                        ))
                        .flex()
                        .flex_shrink_0()
                        .items_start()
                        .gap(px(10.0))
                        .p(px(10.0))
                        .rounded(px(8.0))
                        .bg(rgb(self
                            .navigation
                            .color(&item.record.operation_id, 0x1f2430)))
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .flex_1()
                                .min_w_0()
                                .whitespace_normal()
                                .gap(px(2.0))
                                .child(
                                    div()
                                        .text_sm()
                                        .text_color(rgb(0xfef3c7))
                                        .child(item.headline.clone()),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(rgb(0xfca5a5))
                                        .child(item.permissions_label.clone()),
                                )
                                .child(
                                    div()
                                        .debug_selector(|| format!("approval-preview-{idx}"))
                                        .text_xs()
                                        .text_color(rgb(labels::SECONDARY))
                                        .child(item.preview_summary.clone()),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_shrink_0()
                                .whitespace_nowrap()
                                .gap(px(6.0))
                                .child(self.approval_button(item, idx, true, cx))
                                .child(self.approval_button(item, idx, false, cx)),
                        ),
                );
            }
        }
        container
    }

    fn render_mcp_body(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let guard = self.mcp_guard;
        let guard_desc = if guard.enforced_by_env {
            "全局只读已由环境变量强制锁定（DOTOOLS_MCP_READ_ONLY / DOTOOLS_MCP_ALLOW_WRITES）"
        } else if guard.read_only {
            "全局只读保护已开启：阻止所有 AI 写入/创建/修改/执行，仅保留只读查询与试运行"
        } else {
            "MCP 写入通道已开放：低风险快捷指令可创建，高危权限与修改仍须人工审批"
        };

        let mut container = div()
            .id("mcp-scroll")
            .debug_selector(|| "mcp-scroll".into())
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .p(px(12.0))
            .gap(px(8.0));

        // 1. Global MCP read-only master switch
        container = container.child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .p(px(8.0))
                .rounded(px(8.0))
                .border_1()
                .border_color(if guard.read_only {
                    rgb(0xd97706)
                } else {
                    rgb(0x262b36)
                })
                .bg(rgb(0x1e222a))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_w_0()
                        .gap(px(2.0))
                        .child(
                            div()
                                .text_xs()
                                .text_color(if guard.read_only {
                                    rgb(0xfcd34d)
                                } else {
                                    rgb(0x93c5fd)
                                })
                                .child(if guard.read_only {
                                    "全局 MCP 只读保护（写入已暂停）"
                                } else {
                                    "全局 MCP 写保护总开关"
                                }),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(rgb(labels::SECONDARY))
                                .child(guard_desc),
                        ),
                )
                .child(
                    div()
                        .id("mcp-ro-toggle")
                        .role(gpui::Role::Button)
                        .aria_label(if guard.enforced_by_env {
                            "环境锁定"
                        } else if guard.read_only {
                            "恢复写入"
                        } else {
                            "开启只读"
                        })
                        .flex_shrink_0()
                        .debug_selector(|| "mcp-ro-toggle".into())
                        .px(px(10.0))
                        .py(px(4.0))
                        .rounded(px(6.0))
                        .cursor_pointer()
                        .bg(if guard.enforced_by_env {
                            rgb(0x374151)
                        } else if guard.read_only {
                            rgb(labels::APPROVE)
                        } else {
                            rgb(0xb45309)
                        })
                        .text_xs()
                        .text_color(rgb(0xffffff))
                        .on_click(cx.listener(|this, _, _window, cx| {
                            this.toggle_mcp_read_only(cx);
                        }))
                        .child(if guard.enforced_by_env {
                            "环境锁定"
                        } else if guard.read_only {
                            "恢复写入"
                        } else {
                            "开启只读"
                        }),
                ),
        );

        // 2. One-click AI client installer
        container = container.child(
            div()
                .text_xs()
                .text_color(rgb(0x93c5fd))
                .child("一键接入 AI 客户端（自动识别本机可执行路径并原子写入，原配置自动生成 .dotools.bak 备份）"),
        );

        if self.mcp_clients.is_empty() {
            container = container.child(
                div()
                    .px(px(10.0))
                    .py(px(6.0))
                    .text_xs()
                    .text_color(rgb(labels::SECONDARY))
                    .child("正在检测本机 AI 客户端配置…"),
            );
        } else {
            for (idx, client) in self.mcp_clients.iter().enumerate() {
                let target = client.target;
                let (badge_text, badge_color) = match client.state {
                    McpClientInstallState::Configured => ("已配置", rgb(0x4ade80)),
                    McpClientInstallState::InstalledNotConfigured => ("已检测到", rgb(0xfbbf24)),
                    McpClientInstallState::NotDetected => ("未检测到", rgb(labels::SECONDARY)),
                };
                let install_label = match client.state {
                    McpClientInstallState::Configured => "更新配置",
                    _ => "一键接入",
                };
                let display_name = client.display_name.clone();
                let snippet = client.snippet.clone();
                let is_configured = client.state == McpClientInstallState::Configured;

                let mut actions_row = div()
                    .flex()
                    .flex_shrink_0()
                    .items_center()
                    .gap(px(5.0))
                    .child(
                        div()
                            .id(("mcp-install", idx))
                            .role(gpui::Role::Button)
                            .aria_label(format!("{install_label} {}", client.display_name))
                            .debug_selector(|| format!("mcp-install-{idx}"))
                            .px(px(8.0))
                            .py(px(3.0))
                            .rounded(px(5.0))
                            .cursor_pointer()
                            .bg(rgb(0x2563eb))
                            .text_xs()
                            .text_color(rgb(0xffffff))
                            .on_click(cx.listener(move |this, _, _window, cx| {
                                this.install_mcp_client(target, cx);
                            }))
                            .child(install_label),
                    )
                    .child(
                        div()
                            .id(("mcp-copy", idx))
                            .role(gpui::Role::Button)
                            .aria_label(format!("复制 {} 配置片段", client.display_name))
                            .debug_selector(|| format!("mcp-copy-{idx}"))
                            .px(px(8.0))
                            .py(px(3.0))
                            .rounded(px(5.0))
                            .cursor_pointer()
                            .bg(rgb(0x374151))
                            .text_xs()
                            .text_color(rgb(0xe5e7eb))
                            .on_click(cx.listener(move |this, _, _window, cx| {
                                this.copy_mcp_snippet(display_name.clone(), snippet.clone(), cx);
                            }))
                            .child("复制片段"),
                    );

                if is_configured {
                    actions_row = actions_row.child(
                        div()
                            .id(("mcp-remove", idx))
                            .role(gpui::Role::Button)
                            .aria_label(format!("移除 {} 配置", client.display_name))
                            .debug_selector(|| format!("mcp-remove-{idx}"))
                            .px(px(7.0))
                            .py(px(3.0))
                            .rounded(px(5.0))
                            .cursor_pointer()
                            .bg(rgb(0x7f1d1d))
                            .text_xs()
                            .text_color(rgb(0xfecaca))
                            .on_click(cx.listener(move |this, _, _window, cx| {
                                this.uninstall_mcp_client(target, cx);
                            }))
                            .child("移除"),
                    );
                }

                container = container.child(
                    div()
                        .id(("mcp-client-row", idx))
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(8.0))
                        .px(px(10.0))
                        .py(px(6.0))
                        .rounded(px(6.0))
                        .bg(rgb(0x1c2028))
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .flex_1()
                                .min_w_0()
                                .gap(px(2.0))
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(px(6.0))
                                        .child(
                                            div()
                                                .text_xs()
                                                .text_color(rgb(0xf3f4f6))
                                                .child(client.display_name.clone()),
                                        )
                                        .child(
                                            div()
                                                .text_xs()
                                                .text_color(badge_color)
                                                .child(badge_text),
                                        ),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .debug_selector(|| format!("mcp-path-{idx}"))
                                        .truncate()
                                        .text_ellipsis_middle()
                                        .text_color(rgb(labels::SECONDARY))
                                        .child(client.config_path.clone()),
                                ),
                        )
                        .child(actions_row),
                );
            }
        }

        // 3. Per-client privacy grants management
        container = container.child(
            div()
                .mt(px(4.0))
                .flex()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_xs()
                        .text_color(rgb(0x93c5fd))
                        .child(
                            "已接入客户端隐私权限（默认最小披露，点击标签按字段原子切换并审计）",
                        ),
                )
                .child(
                    div()
                        .id("mcp-refresh")
                        .role(gpui::Role::Button)
                        .aria_label("刷新 MCP 状态")
                        .flex_shrink_0()
                        .debug_selector(|| "mcp-refresh".into())
                        .px(px(7.0))
                        .py(px(2.0))
                        .rounded(px(4.0))
                        .cursor_pointer()
                        .bg(rgb(0x272d38))
                        .text_xs()
                        .text_color(rgb(0xd1d5db))
                        .on_click(cx.listener(|this, _, _window, cx| {
                            this.refresh_mcp_state_async(cx);
                        }))
                        .child("刷新"),
                ),
        );

        if self.mcp_grants.is_empty() {
            container = container.child(
                div()
                    .px(px(10.0))
                    .py(px(6.0))
                    .rounded(px(6.0))
                    .bg(rgb(0x1c2028))
                    .text_xs()
                    .text_color(rgb(labels::SECONDARY))
                    .child("尚无已连接的 MCP 客户端记录。点击上方「一键接入」并在 AI 助手发起一次请求后，点击右侧「刷新」即可查看与授权。"),
            );
        } else {
            for (idx, client) in self.mcp_grants.iter().enumerate() {
                let grant = &client.grants;
                let (label, connection) = mcp_client_heading(client);
                let pills: [(ClientGrantField, &'static str, bool); 6] = [
                    (
                        ClientGrantField::HistoryRead,
                        "历史",
                        grant.allow_history_read,
                    ),
                    (
                        ClientGrantField::ClipboardRead,
                        "剪贴板读",
                        grant.allow_clipboard_read,
                    ),
                    (
                        ClientGrantField::ClipboardWrite,
                        "剪贴板写",
                        grant.allow_clipboard_write,
                    ),
                    (
                        ClientGrantField::RemindersBodyRead,
                        "提醒正文",
                        grant.allow_reminders_body_read,
                    ),
                    (
                        ClientGrantField::RemindersWrite,
                        "提醒写",
                        grant.allow_reminders_write,
                    ),
                    (
                        ClientGrantField::SearchFiles,
                        "搜文件",
                        grant.allow_search_files,
                    ),
                ];
                let mut pill_row = div().flex().flex_wrap().gap(px(5.0));
                for (p_idx, (field, label, on)) in pills.into_iter().enumerate() {
                    let cid = grant.client_id.clone();
                    let next_on = !on;
                    pill_row = pill_row.child(
                        div()
                            .id(("mcp-grant", idx * 10 + p_idx))
                            .role(gpui::Role::CheckBox)
                            .aria_label(format!("{} {label}", grant.client_id))
                            .aria_toggled(gpui::Toggled::from(on))
                            .debug_selector(|| format!("mcp-grant-{}-{field:?}", grant.client_id))
                            .px(px(7.0))
                            .py(px(2.0))
                            .rounded(px(4.0))
                            .cursor_pointer()
                            .bg(if on { rgb(0x14532d) } else { rgb(0x272d38) })
                            .text_xs()
                            .text_color(if on {
                                rgb(0x86efac)
                            } else {
                                rgb(labels::SECONDARY)
                            })
                            .on_click(cx.listener(move |this, _, _window, cx| {
                                this.update_client_grant(cid.clone(), field, next_on, cx);
                            }))
                            .child(format!("{} {}", if on { "✓" } else { "○" }, label)),
                    );
                }
                container = container.child(
                    div()
                        .id(("mcp-grant-row", idx))
                        .flex_shrink_0()
                        .flex()
                        .flex_col()
                        .gap(px(5.0))
                        .px(px(10.0))
                        .py(px(7.0))
                        .rounded(px(6.0))
                        .bg(rgb(0x1c2028))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(8.0))
                                .text_xs()
                                .text_color(rgb(0xf3f4f6))
                                .child(div().flex_1().min_w_0().truncate().child(label))
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .text_color(rgb(0xa5afbd))
                                        .child(connection),
                                ),
                        )
                        .child(pill_row),
                );
            }
        }

        container
    }

    fn dismiss_login_prompt(&mut self, cx: &mut Context<Self>) {
        self.login_prompt = false;
        if self.service.dismiss_login_prompt_ui().is_err() {
            self.state.status_message = Some("无法保存提示偏好".into());
        }
        cx.notify();
    }

    fn set_login_item(&mut self, enabled: bool, cx: &mut Context<Self>) {
        let Some(login) = cx.try_global::<crate::LoginGlobal>() else {
            return;
        };
        let result = login.0.set_enabled(enabled);
        self.login_state = login.0.state();
        self.state.status_message = Some(match result {
            Ok(()) => {
                self.dismiss_login_prompt(cx);
                match self.login_state {
                    LoginState::Registered => "已登记登录启动".into(),
                    LoginState::Disabled => "登录启动已关闭".into(),
                    #[cfg(target_os = "macos")]
                    LoginState::RequiresApproval => "请在系统设置的登录项中允许 DoTools".into(),
                    LoginState::Unavailable(reason) => reason.into(),
                }
            }
            Err(message) => message.into(),
        });
        cx.notify();
    }

    fn login_controls(&self, cx: &mut Context<Self>) -> gpui::Div {
        let (state, action) = match self.login_state {
            LoginState::Registered => ("已登记", Some(("关闭", false))),
            LoginState::Disabled => ("未开启", Some(("开启", true))),
            #[cfg(target_os = "macos")]
            LoginState::RequiresApproval => (
                "等待系统批准，请在系统设置的登录项中允许 DoTools",
                Some(("取消登记", false)),
            ),
            LoginState::Unavailable(reason) => (reason, None),
        };
        let mut row = div()
            .flex()
            .items_center()
            .flex_shrink_0()
            .px(px(10.))
            .py(px(6.))
            .rounded(px(6.))
            .bg(rgb(0x1c2028))
            .child(
                div()
                    .flex_1()
                    .text_xs()
                    .text_color(rgb(0xd1d5db))
                    .child(format!("登录时启动 DoTools · {state}")),
            );
        if let Some((label, next)) = action {
            row = row.child(management::button(
                "toggle-login",
                label,
                cx,
                move |this, cx| this.set_login_item(next, cx),
            ));
        }
        row
    }

    fn save_hotkey(&mut self, key: &str, cx: &mut Context<Self>) {
        if cx.try_global::<crate::ShellGlobal>().is_none() {
            self.state.status_message = Some("系统热键服务不可用".into());
        } else {
            let shell = &mut cx.global_mut::<crate::ShellGlobal>().0;
            let result = shell.change_hotkey(key, |name| {
                self.service.set_launcher_hotkey_ui(name).is_ok()
            });
            self.service
                .set_hotkey_registered(shell.active_name().is_some());
            self.state.status_message = Some(match result {
                Ok(name) => {
                    cx.dismiss_system_notification(HOTKEY_NOTIFICATION_TAG)
                        .detach();
                    self.tab_inputs.remove(&LauncherView::Diagnostics);
                    self.restore_tab_input(cx);
                    format!("已保存启动热键 {name}")
                }
                Err(message) => message.into(),
            });
            self.refresh_diagnostics_async(cx);
        }
        cx.notify();
    }

    fn render_diagnostics_body(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let key = cx
            .try_global::<crate::ShellGlobal>()
            .and_then(|shell| shell.0.active_name());
        let status = key
            .as_ref()
            .map(|name| format!("启动热键 {name}"))
            .unwrap_or_else(|| "启动热键未注册 · 请换键".into());
        let mut container = div()
            .id("diagnostics-scroll")
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .p(px(14.0))
            .gap(px(6.0))
            .child(
                div()
                    .flex()
                    .flex_shrink_0()
                    .items_center()
                    .gap(px(8.))
                    .px(px(10.))
                    .py(px(6.))
                    .rounded(px(6.))
                    .bg(rgb(0x1c2028))
                    .child(
                        div()
                            .text_xs()
                            .text_color(if key.is_some() {
                                rgb(0x93c5fd)
                            } else {
                                rgb(0xfbbf24)
                            })
                            .child(status),
                    )
                    .child(
                        div()
                            .flex_1()
                            .text_xs()
                            .text_color(rgb(0xd1d5db))
                            .child("在顶部输入组合键，如 Ctrl+Shift+K"),
                    )
                    .child(management::button(
                        "hotkey-save",
                        "保存热键",
                        cx,
                        |this, cx| {
                            let key = this.search_input.read(cx).text().to_owned();
                            this.save_hotkey(&key, cx);
                        },
                    ))
                    .child(management::button(
                        "hotkey-reset",
                        "恢复默认",
                        cx,
                        |this, cx| this.save_hotkey(crate::tray::DEFAULT_HOTKEY, cx),
                    )),
            );
        container = container.child(self.login_controls(cx));
        if let Some(ref d) = self.diagnostics {
            let rows = [
                (
                    "版本 / 平台",
                    format!("v{} ({}/{})", d.version, d.os, d.arch),
                ),
                (
                    "MCP 本地连接",
                    if d.ipc_online {
                        "监听正常"
                    } else {
                        "连接异常，正在重试"
                    }
                    .into(),
                ),
                (
                    "安全模式",
                    if d.safe_mode {
                        "已开启"
                    } else {
                        "已关闭"
                    }
                    .into(),
                ),
                (
                    "通知权限",
                    labels::notification_permission(d.notification_permission).into(),
                ),
                (
                    "索引规模",
                    format!(
                        "{} 个应用 · {} 个文件及目录{}",
                        d.indexed_apps,
                        d.indexed_files,
                        if d.file_index_truncated {
                            " · 索引已截断"
                        } else {
                            ""
                        }
                    ),
                ),
                (
                    "插件 / 审批 / 提醒",
                    format!(
                        "{} 活跃插件 · {} 待审批 · {} 活跃提醒",
                        d.active_plugins, d.pending_approvals, d.active_reminders
                    ),
                ),
                (
                    "本地数据目录体积",
                    format!("{:.1} KiB", d.data_dir_bytes as f64 / 1024.0),
                ),
            ];
            for (k, v) in rows {
                container = container.child(
                    div()
                        .flex()
                        .flex_shrink_0()
                        .justify_between()
                        .px(px(10.0))
                        .py(px(6.0))
                        .rounded(px(6.0))
                        .bg(rgb(0x1c2028))
                        .child(div().text_xs().text_color(rgb(labels::SECONDARY)).child(k))
                        .child(div().text_xs().text_color(rgb(0xf3f4f6)).child(v)),
                );
            }
            container = container.child(div().text_sm().child("最近 20 次指令运行"));
            if self.recent_runs.is_empty() {
                container = container.child(div().text_xs().child("暂无运行记录"));
            }
            for run in &self.recent_runs {
                container =
                    container.child(div().flex_shrink_0().p_2().text_xs().child(run.clone()));
            }
            container = container.child(div().text_sm().child("最近 50 条审计记录"));
            if self.audit_entries.is_empty() {
                container = container.child(div().text_xs().child("暂无审计记录"));
            }
            for entry in &self.audit_entries {
                container =
                    container.child(div().flex_shrink_0().p_2().text_xs().child(entry.clone()));
            }
        } else {
            container = container.child(
                div()
                    .text_sm()
                    .text_color(rgb(labels::SECONDARY))
                    .child("正在采集本地宿主诊断信息…"),
            );
        }
        container
    }
}

impl Focusable for LauncherWindow {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.search_input.focus_handle(cx)
    }
}

impl Render for LauncherWindow {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let safe_badge = self.service.safe_mode().then(|| {
            div()
                .px(px(8.0))
                .py(px(2.0))
                .rounded(px(4.0))
                .bg(rgb(0x92400e))
                .text_xs()
                .text_color(rgb(0xfef3c7))
                .child("SAFE MODE")
        });

        let status_text = self
            .state
            .status_message
            .clone()
            .unwrap_or_else(|| "DoTools · 纯本地 Rust 原生引擎 · 零云端服务".into());

        // Only the editor tracks focus. A focusable wrapper would take it on
        // every mouse-down outside the editor, unregistering text input.
        div()
            .on_key_down(cx.listener(Self::on_key_down))
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(0x16181d))
            .border_1()
            .border_color(rgb(0x2d3340))
            .rounded(px(12.0))
            .child(
                // Top search bar
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .px(px(14.0))
                    .py(px(10.0))
                    .border_b_1()
                    .border_color(rgb(0x262b36))
                    .child(
                        div()
                            .px(px(7.0))
                            .py(px(3.0))
                            .rounded(px(6.0))
                            .bg(rgb(0x2563eb))
                            .text_xs()
                            .text_color(rgb(0xffffff))
                            .window_control_area(gpui::WindowControlArea::Drag)
                            .cursor(gpui::CursorStyle::OpenHand)
                            .on_mouse_down(gpui::MouseButton::Left, |_, window, _| {
                                window.start_window_move()
                            })
                            .child("DT"),
                    )
                    .child(self.search_input.clone())
                    .children(safe_badge)
                    .child(
                        div()
                            .id("pin-window")
                            .role(gpui::Role::Button)
                            .aria_label(if self.window_pinned {
                                "取消固定"
                            } else {
                                "固定窗口"
                            })
                            .debug_selector(|| "pin-window".into())
                            .flex_shrink_0()
                            .px(px(8.0))
                            .py(px(4.0))
                            .rounded(px(5.0))
                            .cursor_pointer()
                            .text_xs()
                            .text_color(if self.window_pinned {
                                rgb(0x93c5fd)
                            } else {
                                rgb(labels::SECONDARY)
                            })
                            .bg(if self.window_pinned {
                                rgb(0x263145)
                            } else {
                                rgb(0x1f2430)
                            })
                            .child(if self.window_pinned {
                                "取消固定"
                            } else {
                                "固定窗口"
                            })
                            .on_click(cx.listener(|view, _, _, cx| {
                                view.window_pinned = !view.window_pinned;
                                cx.notify();
                            })),
                    ),
            )
            .child(self.render_nav_tabs(cx))
            .children(self.new_shortcut.as_ref().map(|record| {
                let id = record.id.clone();
                let revision = record.active_revision;
                div()
                    .flex()
                    .flex_shrink_0()
                    .items_center()
                    .gap(px(12.0))
                    .px(px(14.0))
                    .py(px(6.0))
                    .bg(rgb(0x223452))
                    .text_sm()
                    .text_color(rgb(0xdbeafe))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .child(format!("AI 已添加「{}」", record.name)),
                    )
                    .child(
                        div()
                            .id("undo-shortcut")
                            .role(gpui::Role::Button)
                            .aria_label("撤销并停用快捷指令")
                            .debug_selector(|| "undo-shortcut".into())
                            .cursor_pointer()
                            .child("撤销（停用）")
                            .on_click(cx.listener(move |view, _, _, cx| {
                                view.state.status_message =
                                    Some(match view.service.undo_auto_shortcut_ui(&id, revision) {
                                        Ok(()) => "已停用指令".into(),
                                        Err(error) => {
                                            format!("撤销失败，{}", labels::error(&error))
                                        }
                                    });
                                view.new_shortcut = view.service.take_new_shortcut_ui();
                                if view.state.view == LauncherView::Search {
                                    let query = view.search_input.read(cx).text().to_owned();
                                    view.refresh_search(&query);
                                }
                                cx.notify();
                            })),
                    )
                    .child(
                        div()
                            .id("dismiss-shortcut")
                            .role(gpui::Role::Button)
                            .aria_label("知道了")
                            .cursor_pointer()
                            .child("知道了")
                            .on_click(cx.listener(|view, _, _, cx| {
                                view.new_shortcut = view.service.take_new_shortcut_ui();
                                cx.notify();
                            })),
                    )
            }))
            .child(if let Some(target) = &self.pending_removal {
                self.render_removal(target, cx).into_any_element()
            } else {
                match self.state.view {
                    LauncherView::Search => self.render_search_body(cx).into_any_element(),
                    LauncherView::QuickShortcutForm => {
                        self.render_quick_shortcut_body(cx).into_any_element()
                    }
                    LauncherView::Shortcuts => self.render_shortcuts(cx).into_any_element(),
                    LauncherView::Clipboard => self.render_clipboard_body(cx).into_any_element(),
                    LauncherView::Reminders => self.render_reminders_body(cx).into_any_element(),
                    LauncherView::Approvals => self.render_approvals_body(cx).into_any_element(),
                    LauncherView::Mcp => self.render_mcp_body(cx).into_any_element(),
                    LauncherView::Diagnostics => {
                        self.render_diagnostics_body(cx).into_any_element()
                    }
                }
            })
            .child(
                // Footer status bar
                div()
                    .debug_selector(|| "status-bar".into())
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .justify_between()
                    .px(px(14.0))
                    .py(px(7.0))
                    .border_t_1()
                    .border_color(rgb(0x262b36))
                    .bg(rgb(0x121419))
                    .when(self.state.view == LauncherView::Search, |footer| {
                        footer.child(
                            div()
                                .flex_shrink_0()
                                .mr(px(8.0))
                                .text_xs()
                                .text_color(rgb(0x93c5fd))
                                .child(format!("本页 {} 条", self.state.items.len())),
                        )
                    })
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_xs()
                            .text_color(rgb(labels::SECONDARY))
                            .debug_selector(|| "footer-message".into())
                            .child(single_line(&status_text)),
                    )
                    .child(
                        div()
                            .debug_selector(|| "footer-keys".into())
                            .flex_shrink_0()
                            .max_w(gpui::relative(0.68))
                            .truncate()
                            .text_xs()
                            .text_color(rgb(0xa8b0bd))
                            .child(if self.pending_removal.is_some() {
                                "Ctrl+回车 确认 · Esc 返回".into()
                            } else if self.navigation.review.is_some() {
                                "Ctrl+回车 批准 · Ctrl+Shift+回车 拒绝 · Esc 返回".into()
                            } else {
                                labels::footer(self.state.view)
                            }),
                    ),
            )
    }
}

fn single_line(text: &str) -> String {
    text.replace(['\r', '\n'], " ")
}

fn search_subtitle(item: &SearchItem) -> String {
    if item.kind == ItemKind::Calculator {
        return "按回车复制计算结果".into();
    }
    if item.id.0 == "builtin:uuid" {
        return "生成 UUID · 按回车复制".into();
    }
    let subtitle = item
        .subtitle
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| {
            let path = item.source_hint.as_deref().unwrap_or_default();
            if path.chars().count() <= 44 {
                return path.to_owned();
            }
            // A long file name is already shown on the first line. Preserve
            // space for the parent folder that distinguishes identical names.
            let path = path
                .strip_suffix(&item.title)
                .filter(|p| p.ends_with(['/', '\\']))
                .unwrap_or(path);
            let len = path.chars().count();
            if len <= 44 {
                return path.to_owned();
            }
            let head = path.chars().take(12).collect::<String>();
            let tail = path.chars().skip(len - 31).collect::<String>();
            format!("{head}…{tail}")
        });
    if item.stale {
        if subtitle.is_empty() {
            "已失效".into()
        } else {
            format!("已失效 · {subtitle}")
        }
    } else {
        subtitle
    }
}

fn kind_badge(kind: ItemKind) -> &'static str {
    match kind {
        ItemKind::Application => "应用",
        ItemKind::File => "文件",
        ItemKind::Directory => "目录",
        ItemKind::Shortcut => "快捷",
        ItemKind::Workflow => "流程",
        ItemKind::Plugin => "插件",
        ItemKind::Calculator => "计算",
        ItemKind::BuiltinCommand => "命令",
        ItemKind::Clipboard => "剪贴板",
        ItemKind::Reminder => "提醒",
    }
}

#[cfg(test)]
mod window_tests;
