use crate::input::{InputChanged, SearchInputView};
use crate::labels;
use crate::login::LoginState;
use crate::state::{EscOutcome, LauncherState, LauncherView, LifecycleTier};
use dotools_core::{
    AppService, ClientGrantField, ClipboardPreview, McpClientAccess, McpClientInstallState,
    McpClientStatus, McpClientTarget, McpWriteGuardStatus,
};
use dotools_protocol::{
    ApprovalRecord, DiagnosticReport, ItemKind, NotificationPermissionStatus, OperationStatus,
    ReminderDefinition, ReminderDefinitionStatus, ScheduleSpec, SearchItem,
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
mod approvals;
mod clipboard;
mod controls;
mod diagnostics;
mod management;
mod mcp;
mod navigation;
mod pairing;
mod queries;
mod quick_shortcut;
mod reminder_details;
mod reminders;
mod removals;
mod search;
use approval_details::ApprovalDisplayItem;
use removals::Removal;

pub struct LauncherWindow {
    theme: crate::theme::Palette,
    reminder_page: reminders::ReminderPage,
    clipboard_page: clipboard::ClipboardPage,
    mcp: mcp::McpPage,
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
    shortcut_busy: bool,
    shortcuts: management::ShortcutManager,
    search_scroll: gpui::ScrollHandle,
    trim_task: Option<gpui::Task<()>>,
    navigation: navigation::ListNavigation,
    pending_removal: Option<Removal>,
    queries: queries::Queries,
    approvals: Vec<ApprovalDisplayItem>,
    new_shortcut: Option<dotools_protocol::PluginRecord>,
    approval_cooldown: bool,
    _approval_watcher: gpui::Task<()>,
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
        let clipboard_enabled = service.clipboard_policy().enabled;
        let mut this = Self {
            reminder_page: reminders::ReminderPage::new(),
            clipboard_page: clipboard::ClipboardPage::new(clipboard_enabled),
            mcp: mcp::McpPage::new(mcp_guard),
            theme: crate::theme::Palette::for_appearance(window.appearance()),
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
            shortcut_busy: false,
            shortcuts: Default::default(),
            search_scroll: gpui::ScrollHandle::new(),
            trim_task: None,
            navigation: Default::default(),
            pending_removal: None,
            queries: Default::default(),
            approvals: Vec::new(),
            approval_cooldown: false,
            _approval_watcher: approval_watcher,
            login_state: LoginState::Unavailable("登录项不可用"),
            login_prompt: false,
            diagnostics: None,
            recent_runs: Vec::new(),
            audit_entries: Vec::new(),
        };
        this.refresh_search(cx);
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
        self.mcp.guard = self.service.mcp_write_guard();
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
        self.queries.cancel();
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
            self.clipboard_page.items.clear();
            self.reminder_page.items.clear();
            self.reminder_page.info.clear();
            self.reminder_page.refresh = self.reminder_page.refresh.wrapping_add(1);
            self.mcp.clients.clear();
            self.mcp.grants.clear();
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
            && let Some(editor) = self.reminder_page.editor.as_mut()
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
            LauncherView::Search | LauncherView::Clipboard => {
                self.request_results(query.to_owned(), 0, true, cx)
            }
            LauncherView::QuickShortcutForm => match self.state.shortcut_form.active_field {
                0 => self.state.shortcut_form.name = query.to_string(),
                1 => self.state.shortcut_form.keyword = query.to_string(),
                _ => self.state.shortcut_form.url = query.to_string(),
            },
            _ => {}
        }
        cx.notify();
    }

    fn restore_tab_input(&self, cx: &mut Context<Self>) {
        let form = &self.state.shortcut_form;
        let value = if self.state.view == LauncherView::Reminders
            && let Some(editor) = &self.reminder_page.editor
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
                    .reminder_page
                    .editor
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
        self.queries.cancel();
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
                self.refresh_search(cx);
            }
            LauncherView::Clipboard => self.refresh_clipboard(cx),
            LauncherView::Reminders => self.refresh_reminders_async(cx),
            LauncherView::Mcp => self.refresh_mcp_state_async(cx),
            LauncherView::Diagnostics => self.refresh_diagnostics_async(cx),
            LauncherView::Shortcuts => self.refresh_shortcuts(),
            LauncherView::QuickShortcutForm | LauncherView::Approvals => {}
        }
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
            if self.state.view == LauncherView::Reminders && self.reminder_page.editor.is_some() {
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
                .bg(if active {
                    rgb(self.theme.tab)
                } else {
                    rgb(self.theme.canvas)
                })
                .text_color(if active {
                    rgb(self.theme.accent)
                } else {
                    rgb(self.theme.secondary)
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
            .border_color(rgb(self.theme.border))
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
                if self.mcp.guard.read_only {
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
}

impl Focusable for LauncherWindow {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.search_input.focus_handle(cx)
    }
}

impl Render for LauncherWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.theme = crate::theme::Palette::for_appearance(window.appearance());
        let safe_badge = self.service.safe_mode().then(|| {
            div()
                .px(px(8.0))
                .py(px(2.0))
                .rounded(px(4.0))
                .bg(rgb(crate::theme::SAFE_MODE))
                .text_xs()
                .text_color(rgb(crate::theme::ON_WARNING))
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
            .bg(rgb(self.theme.canvas))
            .border_1()
            .border_color(rgb(self.theme.border))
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
                    .border_color(rgb(self.theme.border))
                    .child(
                        div()
                            .px(px(7.0))
                            .py(px(3.0))
                            .rounded(px(6.0))
                            .bg(rgb(crate::theme::BLUE))
                            .text_xs()
                            .text_color(rgb(crate::theme::ON_BUTTON))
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
                                rgb(self.theme.accent)
                            } else {
                                rgb(self.theme.secondary)
                            })
                            .bg(if self.window_pinned {
                                rgb(self.theme.selected)
                            } else {
                                rgb(self.theme.card)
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
                    .bg(rgb(self.theme.selected))
                    .text_sm()
                    .text_color(rgb(self.theme.primary))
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
                                    view.refresh_search(cx);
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
                    .border_color(rgb(self.theme.border))
                    .bg(rgb(self.theme.footer))
                    .when(self.state.view == LauncherView::Search, |footer| {
                        footer.child(
                            div()
                                .flex_shrink_0()
                                .mr(px(8.0))
                                .text_xs()
                                .text_color(rgb(self.theme.accent))
                                .child(format!("本页 {} 条", self.state.items.len())),
                        )
                    })
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_xs()
                            .text_color(rgb(self.theme.secondary))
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
                            .text_color(rgb(self.theme.secondary))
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

#[cfg(test)]
mod window_tests;
