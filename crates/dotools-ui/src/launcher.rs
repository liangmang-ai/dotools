use crate::input::{InputChanged, SearchInputView};
use crate::state::{EscOutcome, LauncherState, LauncherView, LifecycleTier};
use dotools_core::AppService;
use dotools_protocol::{
    ApprovalRecord, ClipboardEntry, DiagnosticReport, ItemKind, NotificationPermissionStatus,
    OperationStatus, ReminderDefinition, ScheduleSpec, SearchItem,
};
use gpui::{
    App, AppContext, Context, Entity, FocusHandle, Focusable, InteractiveElement, IntoElement,
    KeyDownEvent, ParentElement, Render, StatefulInteractiveElement, Styled, Subscription, Window,
    div, px, rgb,
};
use std::sync::Arc;
use std::time::Instant;
use tokio::runtime::Handle as TokioHandle;

const MAX_VISIBLE_SEARCH_ITEMS: usize = 9;

struct ApprovalDisplayItem {
    record: ApprovalRecord,
    preview_summary: String,
    permissions_label: String,
}

pub struct LauncherWindow {
    service: Arc<AppService>,
    tokio: TokioHandle,
    focus_handle: FocusHandle,
    search_input: Entity<SearchInputView>,
    _input_sub: Subscription,
    state: LauncherState,
    trim_task: Option<gpui::Task<()>>,
    clipboard_items: Vec<ClipboardEntry>,
    reminders: Vec<ReminderDefinition>,
    reminder_perm: NotificationPermissionStatus,
    approvals: Vec<ApprovalDisplayItem>,
    diagnostics: Option<DiagnosticReport>,
}

impl LauncherWindow {
    pub fn new(
        service: Arc<AppService>,
        tokio: TokioHandle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus_handle = cx.focus_handle();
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

        let mut this = Self {
            service,
            tokio,
            focus_handle,
            search_input,
            _input_sub: input_sub,
            state: LauncherState::default(),
            trim_task: None,
            clipboard_items: Vec::new(),
            reminders: Vec::new(),
            reminder_perm: NotificationPermissionStatus::NotDetermined,
            approvals: Vec::new(),
            diagnostics: None,
        };
        this.refresh_search("");
        this.refresh_approvals();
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
        let q = self.search_input.read(cx).text().to_string();
        self.refresh_search(&q);
        self.refresh_approvals();
        cx.notify();
    }

    pub fn on_window_hidden(&mut self, cx: &mut Context<Self>) {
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
            self.diagnostics = None;
            cx.notify();
        }
    }

    fn on_query_updated(&mut self, query: &str, cx: &mut Context<Self>) {
        self.state.on_query_changed();
        match self.state.view {
            LauncherView::Search => self.refresh_search(query),
            LauncherView::Clipboard => self.refresh_clipboard(Some(query)),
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
            Ok(items) => self.state.set_results(items),
            Err(e) => self.state.status_message = Some(format!("搜索失败: {}", e.message)),
        }
    }

    fn refresh_clipboard(&mut self, query: Option<&str>) {
        match self.service.storage.list_clipboard(query, 30) {
            Ok(items) => self.clipboard_items = items,
            Err(e) => self.state.status_message = Some(format!("读取剪贴板失败: {}", e.message)),
        }
    }

    /// Non-blocking async refresh via Tokio + GPUI `cx.spawn` (fixes P1-04).
    fn refresh_reminders_async(&self, cx: &mut Context<Self>) {
        let svc = self.service.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.tokio.spawn(async move {
            let res = svc.reminders.list_reminders(false).await;
            let _ = tx.send(res);
        });
        cx.spawn(async move |this, cx| {
            if let Ok(result) = rx.await {
                let _ = this.update(cx, |this, cx| {
                    match result {
                        Ok((defs, _, perm)) => {
                            this.reminders = defs;
                            this.reminder_perm = perm;
                        }
                        Err(e) => {
                            this.state.status_message = Some(format!("读取提醒失败: {}", e.message))
                        }
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Loads pending approvals WITH full `ApprovalPreview` permissions & diff details (fixes P0-06).
    fn refresh_approvals(&mut self) {
        match self.service.list_pending_approvals_ui() {
            Ok(list) => {
                self.approvals = list
                    .into_iter()
                    .map(|record| {
                        let perms = if record.requested_permissions.is_empty() {
                            "无额外权限".to_string()
                        } else {
                            record
                                .requested_permissions
                                .iter()
                                .map(|p| format!("{p:?}"))
                                .collect::<Vec<_>>()
                                .join(", ")
                        };
                        let preview_summary = match self
                            .service
                            .preview_approval_ui(&record.operation_id)
                        {
                            Ok(preview) => {
                                let m = &preview.candidate;
                                let before_ver = preview
                                    .before
                                    .as_ref()
                                    .map(|b| format!("v{} -> ", b.version))
                                    .unwrap_or_default();
                                let action_detail = if let Some(ref act) = m.action {
                                    format!("动作: {act:?}")
                                } else if let Some(ref wf) = m.workflow {
                                    let steps = wf
                                        .steps
                                        .iter()
                                        .map(|s| format!("{}:{:?}", s.id, s.action))
                                        .collect::<Vec<_>>()
                                        .join(" -> ");
                                    format!("工作流({}步): {steps}", wf.steps.len())
                                } else if let Some(ref entry) = m.entry {
                                    format!("JS入口: {entry}")
                                } else {
                                    record.action_summary.clone()
                                };
                                format!("{} ({before_ver}v{}) · {action_detail}", m.name, m.version)
                            }
                            Err(_) => record.diff_summary.clone(),
                        };
                        ApprovalDisplayItem {
                            record,
                            preview_summary,
                            permissions_label: perms,
                        }
                    })
                    .collect();
            }
            Err(e) => self.state.status_message = Some(format!("读取审批列表失败: {}", e.message)),
        }
    }

    /// Non-blocking diagnostics collection (fixes P1-04).
    fn refresh_diagnostics_async(&self, cx: &mut Context<Self>) {
        let svc = self.service.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.tokio.spawn(async move {
            let res = svc.diagnostics_report().await;
            let _ = tx.send(res);
        });
        cx.spawn(async move |this, cx| {
            if let Ok(result) = rx.await {
                let _ = this.update(cx, |this, cx| {
                    match result {
                        Ok(rep) => this.diagnostics = Some(rep),
                        Err(e) => {
                            this.state.status_message = Some(format!("读取诊断失败: {}", e.message))
                        }
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    pub fn switch_view(&mut self, view: LauncherView, cx: &mut Context<Self>) {
        self.state.view = view;
        self.state.actions_panel_open = false;
        match view {
            LauncherView::Search => {
                let q = self.search_input.read(cx).text().to_string();
                self.refresh_search(&q);
            }
            LauncherView::Clipboard => self.refresh_clipboard(None),
            LauncherView::Reminders => self.refresh_reminders_async(cx),
            LauncherView::Approvals => self.refresh_approvals(),
            LauncherView::Diagnostics => self.refresh_diagnostics_async(cx),
            LauncherView::QuickShortcutForm => {
                self.state.status_message =
                    Some("点击下方字段并在顶部输入框填写名称、关键词与 https:// 网址".into());
            }
        }
        cx.notify();
    }

    /// Non-blocking item activation off GPUI UI thread (fixes P1-04).
    fn activate_item(&mut self, item: SearchItem, cx: &mut Context<Self>) {
        let input = self.search_input.read(cx).text().to_string();
        let svc = self.service.clone();
        self.state.status_message = Some(format!("正在执行 {}…", item.title));
        cx.notify();

        let (tx, rx) = tokio::sync::oneshot::channel();
        let input_clone = input.clone();
        self.tokio.spawn(async move {
            let res = svc.activate_ui_item(&item, &input_clone, false).await;
            let _ = tx.send(res);
        });
        cx.spawn(async move |this, cx| {
            if let Ok(result) = rx.await {
                let _ = this.update(cx, |this, cx| {
                    match result {
                        Ok(res) => {
                            this.state.status_message = Some(res.message);
                            let q = this.search_input.read(cx).text().to_string();
                            this.refresh_search(&q);
                        }
                        Err(e) => {
                            this.state.status_message = Some(format!("执行失败: {}", e.message));
                        }
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn toggle_pin_selected(&mut self, cx: &mut Context<Self>) {
        let Some(item) = self.state.selected_item().cloned() else {
            return;
        };
        let res = if item.pinned {
            self.service.storage.unpin_item(&item.id.0)
        } else {
            self.service
                .storage
                .pin_item(
                    &item.id,
                    item.kind,
                    &item.title,
                    item.subtitle.as_deref(),
                    &item.target,
                )
                .map(|_| ())
        };
        match res {
            Ok(()) => {
                let _ = self.service.refresh_index_from_storage();
                let q = self.search_input.read(cx).text().to_string();
                self.refresh_search(&q);
                self.state.actions_panel_open = false;
                self.state.status_message = Some(if item.pinned {
                    format!("已取消置顶: {}", item.title)
                } else {
                    format!("已置顶: {}", item.title)
                });
            }
            Err(e) => self.state.status_message = Some(format!("置顶操作失败: {}", e.message)),
        }
        cx.notify();
    }

    fn remove_selected_history(&mut self, cx: &mut Context<Self>) {
        let Some(item) = self.state.selected_item().cloned() else {
            return;
        };
        match self.service.storage.remove_history_entry(&item.id.0) {
            Ok(_) => {
                let _ = self.service.refresh_index_from_storage();
                let q = self.search_input.read(cx).text().to_string();
                self.refresh_search(&q);
                self.state.actions_panel_open = false;
                self.state.status_message = Some(format!("已从最近历史移除: {}", item.title));
            }
            Err(e) => self.state.status_message = Some(format!("移除历史失败: {}", e.message)),
        }
        cx.notify();
    }

    fn decide_approval(&mut self, operation_id: String, approve: bool, cx: &mut Context<Self>) {
        match self.service.decide_approval_ui(&operation_id, approve) {
            Ok(rec) => {
                // P0-06: Always report the authoritative returned OperationStatus (never claim Approved on Expired!)
                self.state.status_message = Some(match rec.status {
                    OperationStatus::Succeeded => format!("已批准并生效: {}", rec.operation_id),
                    OperationStatus::Rejected => format!("已拒绝变更: {}", rec.operation_id),
                    OperationStatus::Expired => {
                        format!("审批已过期，未能生效: {}", rec.operation_id)
                    }
                    OperationStatus::Cancelled => format!("审批已被取消: {}", rec.operation_id),
                    other => format!("操作 {} 状态: {:?}", rec.operation_id, other),
                });
                self.refresh_approvals();
                let q = self.search_input.read(cx).text().to_string();
                self.refresh_search(&q);
            }
            Err(e) => {
                self.state.status_message = Some(format!("审批操作失败: {}", e.message));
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
                self.state.status_message = Some(format!("更新剪贴板策略失败: {}", e.message));
            }
        }
        self.refresh_clipboard(None);
        cx.notify();
    }

    fn create_quick_reminder(&mut self, cx: &mut Context<Self>) {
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
                .reminders
                .create_reminder(
                    None,
                    title,
                    None,
                    ScheduleSpec::RelativeSeconds { delay_seconds: 600 },
                    None,
                )
                .await;
            let _ = tx.send(res);
        });
        cx.spawn(async move |this, cx| {
            if let Ok(result) = rx.await {
                let _ = this.update(cx, |this, cx| {
                    match result {
                        Ok((def, _, _)) => {
                            this.state.status_message =
                                Some(format!("已创建 10 分钟后提醒: {}", def.title));
                            this.refresh_reminders_async(cx);
                        }
                        Err(e) => {
                            this.state.status_message =
                                Some(format!("创建提醒失败: {}", e.message));
                        }
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn submit_quick_shortcut(&mut self, cx: &mut Context<Self>) {
        let manifest_json = match self.state.shortcut_form.build_manifest_json() {
            Ok(j) => j,
            Err(e) => {
                self.state.status_message = Some(format!("快捷指令校验失败: {}", e.message));
                cx.notify();
                return;
            }
        };
        let svc = self.service.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.tokio.spawn_blocking(move || {
            let res = svc.create_local_shortcut_ui(&manifest_json);
            let _ = tx.send(res);
        });
        cx.spawn(async move |this, cx| {
            if let Ok(result) = rx.await {
                let _ = this.update(cx, |this, cx| {
                    match result {
                        Ok(_) => {
                            this.state.shortcut_form = Default::default();
                            this.state.view = LauncherView::Search;
                            this.state.status_message = Some("快捷指令已创建并立即生效！".into());
                            this.refresh_search("");
                        }
                        Err(e) => {
                            this.state.status_message =
                                Some(format!("创建快捷指令失败: {}", e.message));
                        }
                    }
                    cx.notify();
                });
            }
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

        if key == "escape" {
            if self.state.actions_panel_open {
                self.state.actions_panel_open = false;
                cx.notify();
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
            self.on_query_updated(&next, cx);
            return;
        }

        // P0-05: Scope Search navigation & quick-select strictly to Search view so other tabs never
        // accidentally execute invisible search results.
        if self.state.view != LauncherView::Search {
            if key == "enter" && self.state.view == LauncherView::QuickShortcutForm {
                self.submit_quick_shortcut(cx);
            }
            return;
        }

        if key == "down" || (mods.control && key == "n") {
            self.state.move_selection(1);
            cx.notify();
            return;
        }
        if key == "up" || (mods.control && key == "p") {
            self.state.move_selection(-1);
            cx.notify();
            return;
        }
        if key == "tab" || ((mods.platform || mods.control) && key == "k") {
            self.state.toggle_actions_panel();
            cx.notify();
            return;
        }
        if (mods.platform || mods.control)
            && let Some(digit) = key.chars().next().filter(|c| ('1'..='9').contains(c))
        {
            let idx = (digit as u8 - b'0') as usize;
            if let Some(item) = self.state.quick_select(idx).cloned() {
                self.activate_item(item, cx);
            }
            return;
        }
        if key == "enter"
            && let Some(item) = self.state.selected_item().cloned()
        {
            self.activate_item(item, cx);
        }
    }

    fn render_nav_tabs(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let approval_count = self.approvals.len();
        let tab = |id: &'static str, label: String, view: LauncherView, active: bool| {
            div()
                .id(id)
                .px(px(10.0))
                .py(px(4.0))
                .rounded(px(6.0))
                .text_xs()
                .cursor_pointer()
                .bg(if active { rgb(0x2d3748) } else { rgb(0x16181d) })
                .text_color(if active { rgb(0x93c5fd) } else { rgb(0x9ca3af) })
                .on_click(cx.listener(move |this, _, _window, cx| {
                    this.switch_view(view, cx);
                }))
                .child(label)
        };

        div()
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
                "tab-shortcut",
                "+ 快捷指令".into(),
                LauncherView::QuickShortcutForm,
                self.state.view == LauncherView::QuickShortcutForm,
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
            .flex()
            .flex_col()
            .flex_1()
            .p(px(8.0))
            .gap(px(4.0))
            .overflow_hidden();

        if self.state.items.is_empty() {
            list = list.child(
                div()
                    .p(px(24.0))
                    .text_sm()
                    .text_color(rgb(0x6b7280))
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
                        .on_click(cx.listener(move |this, _, _window, cx| {
                            this.activate_item(item_clone.clone(), cx);
                        }))
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(2.0))
                                .child(
                                    div()
                                        .text_sm()
                                        .text_color(rgb(0xf9fafb))
                                        .child(format!("{title_prefix}{}", item.title)),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(rgb(0x9ca3af))
                                        .child(item.subtitle.clone().unwrap_or_default()),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(6.0))
                                .child(
                                    div()
                                        .px(px(6.0))
                                        .py(px(2.0))
                                        .rounded(px(4.0))
                                        .bg(rgb(0x1f2937))
                                        .text_xs()
                                        .text_color(rgb(0x93c5fd))
                                        .child(badge),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(rgb(0x6b7280))
                                        .child(format!("⌘{}", idx + 1)),
                                ),
                        ),
                );
            }
        }

        // P1-08: Render real Actions Panel when toggled via Tab / Cmd+K
        if self.state.actions_panel_open
            && let Some(selected) = self.state.selected_item().cloned()
        {
            let pin_label = if selected.pinned {
                "取消置顶"
            } else {
                "置顶到顶部"
            };
            list = list.child(
                div()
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
                            .child(format!("操作面板: {}", selected.title)),
                    )
                    .child(
                        div()
                            .flex()
                            .gap(px(6.0))
                            .child(
                                div()
                                    .id("act-pin")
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

        list
    }

    fn render_quick_shortcut_body(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let f = &self.state.shortcut_form;
        let field_row =
            |id: &'static str, idx: usize, label: &'static str, val: &str, hint: &'static str| {
                let active = f.active_field == idx;
                div()
                    .id(id)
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
                        let current_val = match idx {
                            0 => this.state.shortcut_form.name.clone(),
                            1 => this.state.shortcut_form.keyword.clone(),
                            _ => this.state.shortcut_form.url.clone(),
                        };
                        this.search_input.update(cx, |inp, icx| {
                            inp.buffer.set_text(current_val);
                            icx.notify();
                        });
                        cx.notify();
                    }))
                    .child(div().text_xs().text_color(rgb(0x9ca3af)).child(label))
                    .child(
                        div()
                            .text_sm()
                            .text_color(if val.is_empty() {
                                rgb(0x6b7280)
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
            .child(div().text_xs().text_color(rgb(0x93c5fd)).child(
                "快速创建本地 HTTPS 快捷指令（选中字段后在顶部输入框键入，按回车或点击创建）",
            ))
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
                    .child("创建快捷指令"),
            )
    }

    fn render_clipboard_body(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let policy = self.service.clipboard_policy();
        let mut container = div().flex().flex_col().flex_1().p(px(12.0)).gap(px(8.0));
        container = container.child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .p(px(8.0))
                .rounded(px(8.0))
                .bg(rgb(0x1e222a))
                .child(
                    div()
                        .text_xs()
                        .text_color(rgb(0xd1d5db))
                        .child(if policy.enabled {
                            "剪贴板历史已启用（本地 SQLite 存储，自动跳过敏感密码标记）"
                        } else {
                            "剪贴板历史默认关闭（保护隐私），点击右侧按钮显式开启"
                        }),
                )
                .child(
                    div()
                        .flex()
                        .gap(px(6.0))
                        .child(
                            div()
                                .id("cb-clear")
                                .px(px(8.0))
                                .py(px(4.0))
                                .rounded(px(6.0))
                                .cursor_pointer()
                                .bg(rgb(0x7f1d1d))
                                .text_xs()
                                .text_color(rgb(0xfecaca))
                                .on_click(cx.listener(|this, _, _window, cx| {
                                    match this.service.storage.clear_clipboard(false) {
                                        Ok(n) => {
                                            this.state.status_message =
                                                Some(format!("已清空 {n} 条非置顶剪贴板记录"));
                                            this.refresh_clipboard(None);
                                        }
                                        Err(e) => {
                                            this.state.status_message =
                                                Some(format!("清空失败: {}", e.message));
                                        }
                                    }
                                    cx.notify();
                                }))
                                .child("清空非置顶"),
                        )
                        .child(
                            div()
                                .id("cb-toggle")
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

        for (idx, entry) in self.clipboard_items.iter().take(7).enumerate() {
            let preview = entry
                .text_content
                .as_deref()
                .unwrap_or("[图片条目]")
                .chars()
                .take(64)
                .collect::<String>();
            let text_to_copy = entry.text_content.clone();
            let entry_id = entry.id.clone();
            let next_pinned = !entry.pinned;
            container = container.child(
                div()
                    .id(("cb-item", idx))
                    .flex()
                    .items_center()
                    .justify_between()
                    .px(px(10.0))
                    .py(px(7.0))
                    .rounded(px(6.0))
                    .bg(rgb(0x1c2028))
                    .child(
                        div()
                            .id(("cb-copy", idx))
                            .flex_1()
                            .cursor_pointer()
                            .text_sm()
                            .text_color(rgb(0xe5e7eb))
                            .on_click(cx.listener(move |this, _, _window, cx| {
                                if let Some(ref txt) = text_to_copy {
                                    match this.service.clipboard.write_text(txt) {
                                        Ok(()) => {
                                            this.state.status_message =
                                                Some("已安全复制到剪贴板".into());
                                        }
                                        Err(e) => {
                                            this.state.status_message =
                                                Some(format!("复制失败: {}", e.message));
                                        }
                                    }
                                    cx.notify();
                                }
                            }))
                            .child(preview),
                    )
                    .child(
                        div()
                            .id(("cb-pin", idx))
                            .px(px(6.0))
                            .py(px(2.0))
                            .rounded(px(4.0))
                            .cursor_pointer()
                            .bg(rgb(0x272d38))
                            .text_xs()
                            .text_color(if entry.pinned {
                                rgb(0xf59e0b)
                            } else {
                                rgb(0x9ca3af)
                            })
                            .on_click(cx.listener(move |this, _, _window, cx| {
                                let _ = this
                                    .service
                                    .storage
                                    .set_clipboard_pinned(&entry_id, next_pinned);
                                this.refresh_clipboard(None);
                                cx.notify();
                            }))
                            .child(if entry.pinned {
                                "★ 已置顶"
                            } else {
                                "置顶"
                            }),
                    ),
            );
        }
        container
    }

    fn render_reminders_body(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let mut container = div().flex().flex_col().flex_1().p(px(12.0)).gap(px(8.0));
        container = container.child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .p(px(8.0))
                .rounded(px(8.0))
                .bg(rgb(0x1e222a))
                .child(
                    div()
                        .text_xs()
                        .text_color(rgb(0xd1d5db))
                        .child(format!("系统通知权限状态: {:?}", self.reminder_perm)),
                )
                .child(
                    div()
                        .id("rem-quick-add")
                        .px(px(10.0))
                        .py(px(4.0))
                        .rounded(px(6.0))
                        .cursor_pointer()
                        .bg(rgb(0x2563eb))
                        .text_xs()
                        .text_color(rgb(0xffffff))
                        .on_click(cx.listener(|this, _, _window, cx| {
                            this.create_quick_reminder(cx);
                        }))
                        .child("+ 10分钟后提醒"),
                ),
        );

        if self.reminders.is_empty() {
            container = container.child(
                div()
                    .p(px(16.0))
                    .text_sm()
                    .text_color(rgb(0x6b7280))
                    .child("暂无活跃提醒 — 可在顶部输入标题点「+ 10分钟后提醒」，或直接对话 AI 通过 MCP 创建。"),
            );
        } else {
            for (idx, rem) in self.reminders.iter().take(7).enumerate() {
                let rid = rem.id.clone();
                let rev = rem.revision;
                container = container.child(
                    div()
                        .id(("rem-row", idx))
                        .flex()
                        .items_center()
                        .justify_between()
                        .px(px(10.0))
                        .py(px(7.0))
                        .rounded(px(6.0))
                        .bg(rgb(0x1c2028))
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .child(
                                    div()
                                        .text_sm()
                                        .text_color(rgb(0xf3f4f6))
                                        .child(rem.title.clone()),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(rgb(0x9ca3af))
                                        .child(format!("rev {} · {:?}", rem.revision, rem.status)),
                                ),
                        )
                        .child(
                            div()
                                .id(("rem-del", idx))
                                .px(px(8.0))
                                .py(px(3.0))
                                .rounded(px(4.0))
                                .cursor_pointer()
                                .bg(rgb(0x7f1d1d))
                                .text_xs()
                                .text_color(rgb(0xfecaca))
                                .on_click(cx.listener(move |this, _, _window, cx| {
                                    let _ = this.service.reminders.delete_reminder(&rid, rev);
                                    this.refresh_reminders_async(cx);
                                    cx.notify();
                                }))
                                .child("取消"),
                        ),
                );
            }
        }
        container
    }

    fn render_approvals_body(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let mut container = div().flex().flex_col().flex_1().p(px(12.0)).gap(px(8.0));
        if self.approvals.is_empty() {
            container =
                container.child(div().p(px(20.0)).text_sm().text_color(rgb(0x6b7280)).child(
                    "暂无待审批的高危插件/删除变更（所有 AI 高危操作必须在此由用户本人确认）。",
                ));
        } else {
            for (idx, item) in self.approvals.iter().take(4).enumerate() {
                let op_approve = item.record.operation_id.clone();
                let op_reject = item.record.operation_id.clone();
                container = container.child(
                    div()
                        .id(("app-row", idx))
                        .flex()
                        .items_center()
                        .justify_between()
                        .p(px(10.0))
                        .rounded(px(8.0))
                        .bg(rgb(0x1f2430))
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(2.0))
                                .child(div().text_sm().text_color(rgb(0xfef3c7)).child(format!(
                                    "{} · {:?} (rev {})",
                                    item.record.plugin_id,
                                    item.record.action,
                                    item.record.target_revision
                                )))
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(rgb(0xfca5a5))
                                        .child(format!("申请权限: {}", item.permissions_label)),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(rgb(0x9ca3af))
                                        .child(item.preview_summary.clone()),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .gap(px(6.0))
                                .child(
                                    div()
                                        .id(("app-ok", idx))
                                        .px(px(10.0))
                                        .py(px(4.0))
                                        .rounded(px(6.0))
                                        .cursor_pointer()
                                        .bg(rgb(0x15803d))
                                        .text_xs()
                                        .text_color(rgb(0xffffff))
                                        .on_click(cx.listener(move |this, _, _window, cx| {
                                            this.decide_approval(op_approve.clone(), true, cx);
                                        }))
                                        .child("批准"),
                                )
                                .child(
                                    div()
                                        .id(("app-no", idx))
                                        .px(px(10.0))
                                        .py(px(4.0))
                                        .rounded(px(6.0))
                                        .cursor_pointer()
                                        .bg(rgb(0x991b1b))
                                        .text_xs()
                                        .text_color(rgb(0xffffff))
                                        .on_click(cx.listener(move |this, _, _window, cx| {
                                            this.decide_approval(op_reject.clone(), false, cx);
                                        }))
                                        .child("拒绝"),
                                ),
                        ),
                );
            }
        }
        container
    }

    fn render_diagnostics_body(&self) -> impl IntoElement {
        let mut container = div().flex().flex_col().flex_1().p(px(14.0)).gap(px(6.0));
        if let Some(ref d) = self.diagnostics {
            let rows = [
                (
                    "版本 / 平台",
                    format!("v{} ({}/{})", d.version, d.os, d.arch),
                ),
                ("安全模式", format!("{}", d.safe_mode)),
                ("全局快捷键", format!("{}", d.hotkey_registered)),
                ("通知权限", format!("{:?}", d.notification_permission)),
                (
                    "索引规模",
                    format!("{} 个应用 · {} 个文件", d.indexed_apps, d.indexed_files),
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
                        .justify_between()
                        .px(px(10.0))
                        .py(px(6.0))
                        .rounded(px(6.0))
                        .bg(rgb(0x1c2028))
                        .child(div().text_xs().text_color(rgb(0x9ca3af)).child(k))
                        .child(div().text_xs().text_color(rgb(0xf3f4f6)).child(v)),
                );
            }
        } else {
            container = container.child(
                div()
                    .text_sm()
                    .text_color(rgb(0x9ca3af))
                    .child("正在采集本地宿主诊断信息…"),
            );
        }
        container
    }
}

impl Focusable for LauncherWindow {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for LauncherWindow {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let safe_badge = self.service.safe_mode.then(|| {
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

        div()
            .track_focus(&self.focus_handle)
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
                            .child("DT"),
                    )
                    .child(self.search_input.clone())
                    .children(safe_badge),
            )
            .child(self.render_nav_tabs(cx))
            .child(match self.state.view {
                LauncherView::Search => self.render_search_body(cx).into_any_element(),
                LauncherView::QuickShortcutForm => {
                    self.render_quick_shortcut_body(cx).into_any_element()
                }
                LauncherView::Clipboard => self.render_clipboard_body(cx).into_any_element(),
                LauncherView::Reminders => self.render_reminders_body(cx).into_any_element(),
                LauncherView::Approvals => self.render_approvals_body(cx).into_any_element(),
                LauncherView::Diagnostics => self.render_diagnostics_body().into_any_element(),
            })
            .child(
                // Footer status bar
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .px(px(14.0))
                    .py(px(7.0))
                    .border_t_1()
                    .border_color(rgb(0x262b36))
                    .bg(rgb(0x121419))
                    .child(div().text_xs().text_color(rgb(0x9ca3af)).child(status_text))
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(0x6b7280))
                            .child("⏎ 执行 · Tab 操作面板 · ⌘1-9 快选 · Esc 返回/隐藏"),
                    ),
            )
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
