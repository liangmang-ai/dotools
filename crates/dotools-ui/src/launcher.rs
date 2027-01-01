use crate::input::SearchInputView;
use crate::state::{EnterOutcome, EscOutcome, LauncherState, LauncherView};
use dotools_core::AppService;
use dotools_protocol::{
    ApprovalRecord, ClipboardEntry, DiagnosticReport, ItemKind, NotificationPermissionStatus,
    ReminderDefinition, ScheduleSpec, SearchItem,
};
use gpui::{
    App, AppContext, Context, Entity, FocusHandle, Focusable, InteractiveElement, IntoElement,
    KeyDownEvent, ParentElement, Render, StatefulInteractiveElement, Styled, Window, div, px, rgb,
};
use std::sync::Arc;
use tokio::runtime::Handle as TokioHandle;

pub struct LauncherWindow {
    service: Arc<AppService>,
    tokio: TokioHandle,
    focus_handle: FocusHandle,
    search_input: Entity<SearchInputView>,
    state: LauncherState,
    clipboard_items: Vec<ClipboardEntry>,
    reminders: Vec<ReminderDefinition>,
    reminder_perm: NotificationPermissionStatus,
    approvals: Vec<ApprovalRecord>,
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
        let weak_self = cx.entity().downgrade();
        let search_input = cx.new(|input_cx| {
            SearchInputView::new(
                "搜索应用、文件、快捷指令、算式 (=1+1) 或输入指令…",
                input_cx,
                move |query, _window, app| {
                    if let Some(view) = weak_self.upgrade() {
                        view.update(app, |this, cx| {
                            this.on_query_updated(&query, cx);
                        });
                    }
                },
            )
        });
        let input_focus = search_input.read(cx).focus_handle(cx);
        window.focus(&input_focus, cx);

        let mut this = Self {
            service,
            tokio,
            focus_handle,
            search_input,
            state: LauncherState::default(),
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

    fn on_query_updated(&mut self, query: &str, cx: &mut Context<Self>) {
        self.state.on_query_changed();
        if self.state.view == LauncherView::Search {
            self.refresh_search(query);
        } else if self.state.view == LauncherView::Clipboard {
            self.refresh_clipboard(Some(query));
        }
        cx.notify();
    }

    fn refresh_search(&mut self, query: &str) {
        match self.service.search_local(query, 18) {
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

    fn refresh_reminders(&mut self) {
        let svc = self.service.clone();
        match self.tokio.block_on(svc.reminders.list_reminders(false)) {
            Ok((defs, _, perm)) => {
                self.reminders = defs;
                self.reminder_perm = perm;
            }
            Err(e) => self.state.status_message = Some(format!("读取提醒失败: {}", e.message)),
        }
    }

    fn refresh_approvals(&mut self) {
        match self.service.list_pending_approvals_ui() {
            Ok(list) => self.approvals = list,
            Err(e) => self.state.status_message = Some(format!("读取审批列表失败: {}", e.message)),
        }
    }

    fn refresh_diagnostics(&mut self) {
        let svc = self.service.clone();
        match self.tokio.block_on(svc.diagnostics_report()) {
            Ok(rep) => self.diagnostics = Some(rep),
            Err(e) => self.state.status_message = Some(format!("读取诊断失败: {}", e.message)),
        }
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
            LauncherView::Reminders => self.refresh_reminders(),
            LauncherView::Approvals => self.refresh_approvals(),
            LauncherView::Diagnostics => self.refresh_diagnostics(),
            LauncherView::QuickShortcutForm => {}
        }
        cx.notify();
    }

    fn activate_item(&mut self, item: SearchItem, cx: &mut Context<Self>) {
        let input = self.search_input.read(cx).text().to_string();
        let svc = self.service.clone();
        match self
            .tokio
            .block_on(svc.activate_ui_item(&item, &input, false))
        {
            Ok(res) => {
                self.state.status_message = Some(res.message);
                self.refresh_search(&input);
            }
            Err(e) => {
                self.state.status_message = Some(format!("执行失败: {}", e.message));
            }
        }
        cx.notify();
    }

    fn decide_approval(&mut self, operation_id: String, approve: bool, cx: &mut Context<Self>) {
        match self.service.decide_approval_ui(&operation_id, approve) {
            Ok(rec) => {
                self.state.status_message = Some(if approve {
                    format!("已批准操作 {} ({:?})", rec.operation_id, rec.status)
                } else {
                    format!("已拒绝操作 {} ({:?})", rec.operation_id, rec.status)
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
                    "剪贴板历史已启用（本地存储，自动过滤敏感密码）".into()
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
        match self.tokio.block_on(svc.reminders.create_reminder(
            None,
            title.clone(),
            None,
            ScheduleSpec::RelativeSeconds { delay_seconds: 600 },
            None,
        )) {
            Ok((def, _, _)) => {
                self.state.status_message = Some(format!("已创建 10 分钟后提醒: {}", def.title));
                self.refresh_reminders();
            }
            Err(e) => {
                self.state.status_message = Some(format!("创建提醒失败: {}", e.message));
            }
        }
        cx.notify();
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let composing = self.search_input.read(cx).is_composing();
        if composing {
            // PRD §3.2: Never let Enter / arrows / shortcuts hijack an active CJK IME composition
            return;
        }
        let key = event.keystroke.key.as_str();
        let mods = event.keystroke.modifiers;

        if key == "escape" {
            if !self.search_input.read(cx).text().is_empty()
                && self.state.view == LauncherView::Search
                && !self.state.actions_panel_open
            {
                self.search_input
                    .update(cx, |inp, icx| inp.clear(window, icx));
                return;
            }
            match self.state.handle_esc() {
                EscOutcome::Consumed => cx.notify(),
                EscOutcome::HideWindow => {
                    self.state.on_hide(std::time::Instant::now());
                    cx.hide();
                }
            }
            return;
        }

        if key == "backspace" {
            self.search_input
                .update(cx, |inp, icx| inp.backspace(window, icx));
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
            && self.state.handle_enter() == EnterOutcome::ActivateSelected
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
            for (idx, item) in self.state.items.iter().take(9).enumerate() {
                let selected = idx == self.state.selected_index;
                let badge = kind_badge(item.kind);
                let item_clone = item.clone();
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
                                        .child(item.title.clone()),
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
        list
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
                            "剪贴板历史已启用（本地加密边界，自动忽略密码管理器标记）"
                        } else {
                            "剪贴板历史默认关闭（保护隐私），点击右侧按钮显式开启"
                        }),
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
        );

        for (idx, entry) in self.clipboard_items.iter().take(8).enumerate() {
            let preview = entry
                .text_content
                .as_deref()
                .unwrap_or("[图片条目]")
                .chars()
                .take(72)
                .collect::<String>();
            let text_to_copy = entry.text_content.clone();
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
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _, _window, cx| {
                        if let Some(ref txt) = text_to_copy {
                            let _ = this.service.clipboard.write_text(txt);
                            this.state.status_message = Some("已安全复制到剪贴板".into());
                            cx.notify();
                        }
                    }))
                    .child(div().text_sm().text_color(rgb(0xe5e7eb)).child(preview))
                    .child(
                        div()
                            .text_xs()
                            .text_color(if entry.pinned {
                                rgb(0xf59e0b)
                            } else {
                                rgb(0x6b7280)
                            })
                            .child(if entry.pinned {
                                "已置顶"
                            } else {
                                "点击复制"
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
                                    this.refresh_reminders();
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
            for (idx, app) in self.approvals.iter().take(5).enumerate() {
                let op_approve = app.operation_id.clone();
                let op_reject = app.operation_id.clone();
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
                                .child(
                                    div()
                                        .text_sm()
                                        .text_color(rgb(0xfef3c7))
                                        .child(format!("{} · {:?}", app.plugin_id, app.action)),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(rgb(0x9ca3af))
                                        .child(app.diff_summary.clone()),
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
                LauncherView::Search | LauncherView::QuickShortcutForm => {
                    self.render_search_body(cx).into_any_element()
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
                            .child("⏎ 执行  ·  ↑↓ 切换  ·  ⌘1-9 快选  ·  Esc 返回/隐藏"),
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
