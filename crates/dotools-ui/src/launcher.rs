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
mod home_tests;
#[cfg(all(test, debug_assertions))]
mod list_tests;

mod approval_details;
mod approvals;
mod clipboard;
mod controls;
mod diagnostics;
mod home_grid;
mod icons;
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
    theme_mode: crate::theme::LauncherThemeMode,
    window_appearance: gpui::WindowAppearance,
    _appearance_sub: Subscription,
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
    view_generation: u64,
    activating: HashSet<dotools_protocol::ItemId>,
    state: LauncherState,
    home_recent: Vec<SearchItem>,
    home_pinned: Vec<SearchItem>,
    home_scroll: gpui::ScrollHandle,
    nav_menu_open: bool,
    recent_expanded: bool,
    show_recent_on_home: bool,
    icon_cache: icons::IconMemoryCache,
    #[cfg(target_os = "macos")]
    icon_cache_fd: Option<Arc<std::os::fd::OwnedFd>>,
    pending_icon_paths: HashMap<String, u64>,
    pin_busy_ids: HashSet<dotools_protocol::ItemId>,
    recent_pref_writing: bool,
    theme_pref_writing: bool,
    #[allow(dead_code)]
    last_applied_height: f32,
    #[cfg(test)]
    test_icon_loader: Option<icons::TestIconLoader>,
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
    _index_watcher: gpui::Task<()>,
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
        // Subscribe asynchronously via GPUI EventEmitter instead of synchronous parent re-entry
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
        let window_appearance = window.appearance();
        let appearance_sub = cx.observe_window_appearance(window, |view, window, cx| {
            view.window_appearance = window.appearance();
            cx.notify();
        });
        let theme_mode = service
            .launcher_theme_mode_ui()
            .ok()
            .flatten()
            .map(|raw| crate::theme::LauncherThemeMode::parse(&raw))
            .unwrap_or_default();
        let show_recent_on_home = service.show_recent_on_home_ui().unwrap_or(true);
        #[cfg(target_os = "macos")]
        let icon_cache_fd = icons::open_icon_cache_dir_fd(&service.cache_dir_ui()).map(Arc::new);
        search_input.update(cx, |inp, _| inp.set_theme_mode(theme_mode));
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
        let mut index_changes = service.subscribe_index_changes_ui();
        let index_watcher = cx.spawn(async move |this, cx| {
            while index_changes.changed().await.is_ok() {
                if this
                    .update(cx, |view, cx| {
                        if view.is_visible() && view.state.view == LauncherView::Search {
                            view.refresh_search(cx);
                        }
                    })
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
            theme: crate::theme::Palette::for_mode(theme_mode, window_appearance),
            theme_mode,
            window_appearance,
            _appearance_sub: appearance_sub,
            new_shortcut: service.take_new_shortcut_ui(),
            service,
            tokio,
            search_input,
            _input_sub: input_sub,
            _activation_sub: activation_sub,
            window_pinned: false,
            activation_epoch: 0,
            view_generation: 0,
            activating: HashSet::new(),
            state: LauncherState::default(),
            home_recent: Vec::new(),
            home_pinned: Vec::new(),
            home_scroll: gpui::ScrollHandle::new(),
            nav_menu_open: false,
            recent_expanded: false,
            show_recent_on_home,
            icon_cache: icons::IconMemoryCache::default(),
            #[cfg(target_os = "macos")]
            icon_cache_fd,
            pending_icon_paths: HashMap::new(),
            pin_busy_ids: HashSet::new(),
            recent_pref_writing: false,
            theme_pref_writing: false,
            last_applied_height: 480.0,
            #[cfg(test)]
            test_icon_loader: Some(Arc::new(|_, _| None)),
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
            _index_watcher: index_watcher,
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
        let was_visible = self.is_visible();
        self.trim_task = None;
        self.window_appearance = window.appearance();
        let input_focus = self.search_input.read(cx).focus_handle(cx);
        window.focus(&input_focus, cx);
        self.refresh_approvals();
        self.update_approval_badge(cx);
        self.mcp.guard = self.service.mcp_write_guard();

        if !was_visible && !self.window_pinned {
            // Issue #134: Clean reopen reset — land on a fresh Search home screen without stale
            // query text, leftover `Launched ...` status, or an unsubmitted shortcut form.
            self.queries.cancel();
            self.navigation.clear();
            self.pending_removal = None;
            self.nav_menu_open = false;
            self.recent_expanded = false;
            self.reminder_page.editor = None;
            self.activation_epoch = self.activation_epoch.wrapping_add(1);
            self.view_generation = self.view_generation.wrapping_add(1);
            self.state.reset_for_reopen();
            self.sync_home_grid_items();
            self.tab_inputs.remove(&LauncherView::Search);
            self.search_input.update(cx, |inp, icx| {
                inp.accessible_role = gpui::Role::SearchInput;
                inp.accessible_label = "搜索";
                inp.clear_direct(icx);
            });
            self.reset_scroll_positions();
            self.refresh_search(cx);
        } else {
            self.state.on_show();
            self.reload_tab_data(cx);
        }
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
        self.nav_menu_open = false;
        self.activation_epoch = self.activation_epoch.wrapping_add(1);
        self.view_generation = self.view_generation.wrapping_add(1);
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

    /// Drops cached lists and icon assets after 30s hidden (PRD §4.3).
    pub fn tick_lifecycle(&mut self, cx: &mut Context<Self>) {
        if self.state.tick_lifecycle(Instant::now()) {
            self.home_recent.clear();
            self.home_pinned.clear();
            Self::evict_gpui_icon_assets(self.icon_cache.clear(), cx);
            self.pending_icon_paths.clear();
            self.view_generation = self.view_generation.wrapping_add(1);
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
        self.nav_menu_open = false;
        self.activation_epoch = self.activation_epoch.wrapping_add(1);
        self.view_generation = self.view_generation.wrapping_add(1);
        if self.state.view != view {
            // Never carry private reminder titles in the shared footer when leaving Reminders.
            if self.state.view == LauncherView::Reminders {
                self.state.status_message = None;
            }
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
            _ => {
                self.reload_tab_data(cx);
                if view == LauncherView::Search {
                    self.reveal_selected_item(cx);
                }
            }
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
            if self.nav_menu_open {
                self.nav_menu_open = false;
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

        // Scope Search navigation & quick-select strictly to Search view so other tabs never
        // accidentally execute invisible search results.
        if self.state.view != LauncherView::Search {
            self.on_tab_key(event, cx);
            return;
        }

        if self.is_home_grid_active(cx) {
            let recent_count = self.visible_recent_count();
            if key == "right" {
                cx.stop_propagation();
                self.state
                    .move_grid_selection(1, 0, recent_count, crate::state::HOME_GRID_COLS);
                self.reveal_selected_item(cx);
                cx.notify();
                return;
            }
            if key == "left" {
                cx.stop_propagation();
                self.state
                    .move_grid_selection(-1, 0, recent_count, crate::state::HOME_GRID_COLS);
                self.reveal_selected_item(cx);
                cx.notify();
                return;
            }
            if key == "down" || (mods.control && key == "n") {
                self.state
                    .move_grid_selection(0, 1, recent_count, crate::state::HOME_GRID_COLS);
                self.reveal_selected_item(cx);
                cx.notify();
                return;
            }
            if key == "up" || (mods.control && key == "p") {
                self.state
                    .move_grid_selection(0, -1, recent_count, crate::state::HOME_GRID_COLS);
                self.reveal_selected_item(cx);
                cx.notify();
                return;
            }
        } else {
            if key == "down" || (mods.control && key == "n") {
                self.state.move_selection(1);
                self.reveal_selected_item(cx);
                cx.notify();
                return;
            }
            if key == "up" || (mods.control && key == "p") {
                self.state.move_selection(-1);
                self.reveal_selected_item(cx);
                cx.notify();
                return;
            }
        }
        if key == "tab" || ((mods.platform || mods.control) && key == "k") {
            if self
                .state
                .selected_item()
                .is_some_and(|item| !item.pinned && !AppService::can_pin_item(item.kind))
            {
                self.state.actions_panel_open = false;
                self.state.status_message = Some("即时结果可按回车复制，无法置顶".into());
            } else {
                self.state.toggle_actions_panel();
            }
            self.reveal_selected_item(cx);
            cx.notify();
            return;
        }
        let quick_launch_mods = if cfg!(target_os = "macos") {
            gpui::Modifiers {
                platform: true,
                ..Default::default()
            }
        } else {
            gpui::Modifiers {
                control: true,
                ..Default::default()
            }
        };
        if mods == quick_launch_mods
            && !event.is_held
            && !event.prefer_character_input
            && key.len() == 1
            && let Some(digit) = key
                .chars()
                .next()
                .filter(|c| c.is_ascii_digit() && *c != '0')
        {
            cx.stop_propagation();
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
}

impl Focusable for LauncherWindow {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.search_input.focus_handle(cx)
    }
}

impl Render for LauncherWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.window_appearance = window.appearance();
        self.theme = crate::theme::Palette::for_mode(self.theme_mode, self.window_appearance);
        if self.search_input.read(cx).theme_mode() != self.theme_mode {
            let mode = self.theme_mode;
            self.search_input
                .update(cx, |inp, _| inp.set_theme_mode(mode));
        }
        let is_home_grid = self.is_home_grid_active(cx);
        #[cfg(not(test))]
        {
            let desired = self.desired_window_height(is_home_grid);
            if (desired - self.last_applied_height).abs() >= 1.0 {
                self.last_applied_height = desired;
                window.resize(gpui::size(px(720.0), px(desired)));
            }
        }

        let status_text = self
            .state
            .status_message
            .clone()
            .unwrap_or_else(|| "DoTools · 纯本地 Rust 原生引擎".into());
        let show_nav_drawer = self.nav_menu_open || self.state.view != LauncherView::Search;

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
            .child(self.render_top_bar(cx))
            .when(show_nav_drawer, |root| {
                root.child(self.render_nav_drawer(cx))
            })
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
                    LauncherView::Search => {
                        self.render_search_body_redesigned(cx).into_any_element()
                    }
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
                    .gap(px(8.0))
                    .px(px(14.0))
                    .py(px(6.0))
                    .border_t_1()
                    .border_color(rgb(self.theme.border))
                    .bg(rgb(self.theme.footer))
                    .when(self.state.view == LauncherView::Search, |footer| {
                        footer.child(
                            div()
                                .flex_shrink_0()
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
                            } else if self.state.view == LauncherView::Search {
                                home_grid::footer_shortcut_hint(is_home_grid)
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
