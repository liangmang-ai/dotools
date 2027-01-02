use crate::input::{InputChanged, SearchInputView};
use crate::labels;
use crate::login::LoginState;
use crate::state::{EscOutcome, LauncherState, LauncherView, LifecycleTier};
use dotools_core::{
    AppService, ClientGrantField, ClipboardPreview, McpClientAccess, McpClientInstallState,
    McpClientStatus, McpClientTarget, McpWriteGuardStatus,
};
use dotools_protocol::{
    DiagnosticReport, ItemKind, NotificationPermissionStatus, ReminderDefinition,
    ReminderDefinitionStatus, ScheduleSpec, SearchItem,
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
mod content_tests;
#[cfg(all(test, debug_assertions))]
mod editor_tests;
#[cfg(all(test, debug_assertions))]
mod management_tests;
#[cfg(all(test, debug_assertions))]
mod mcp_tests;

const MAX_VISIBLE_SEARCH_ITEMS: usize = 9;
const CLIPBOARD_PAGE_SIZE: usize = 30;

const HOTKEY_NOTIFICATION_TAG: &str = "hotkey-conflict";

#[cfg(all(test, debug_assertions))]
mod home_tests;
#[cfg(all(test, debug_assertions))]
mod keyboard_tests;
#[cfg(all(test, debug_assertions))]
mod list_tests;
#[cfg(all(test, debug_assertions))]
mod settings_tests;

mod blur;
mod clipboard;
mod content;
mod controls;
mod file_actions;
mod file_settings;
mod home_card;
mod home_grid;
mod icons;
mod inline_fields;
mod item_hotkeys;
mod item_icons;
mod keyboard;
mod layout;
mod management;
mod mcp;
mod navigation;
mod pairing;
mod plugin_details;
mod queries;
mod quick_shortcut;
mod reminder_details;
#[cfg(all(test, debug_assertions))]
mod reminder_tests;
mod reminders;
mod removals;
mod search;
mod search_list;
mod settings;
mod top_bar;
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
    _pastes: [Subscription; 2],
    content: content::ContentTools,
    page_focus: FocusHandle,
    button_focus: Option<gpui::WeakFocusHandle>,
    file_controls: file_actions::FileControls,
    shortcut_focus: keyboard::ButtonRows,
    inline_fields: Vec<inline_fields::Field>,
    _activation_sub: Subscription,
    native_blur: blur::NativeBlur,
    activation_epoch: u64,
    show_seq: u64,
    pending_native_shows: usize,
    discard_stale_activation: bool,
    view_generation: u64,
    activating: HashSet<dotools_protocol::ItemId>,
    state: LauncherState,
    home_recent: Vec<SearchItem>,
    home_scroll: gpui::ScrollHandle,
    home_target_scroll: gpui::ScrollHandle,
    hovered_home: Option<usize>,
    nav_menu_open: bool,
    search_success: Option<(String, gpui::Task<()>)>,
    icon_cache: icons::IconMemoryCache,
    #[cfg(target_os = "macos")]
    icon_cache_fd: Option<Arc<std::os::fd::OwnedFd>>,
    pending_icon_paths: HashMap<String, u64>,
    theme_pref_writing: bool,
    last_applied_height: f32,
    #[cfg(test)]
    test_icon_loader: Option<icons::TestIconLoader>,
    #[cfg(test)]
    test_native_active: Option<bool>,
    tab_inputs: HashMap<LauncherView, String>,
    shortcut_busy: bool,
    shortcut_edit_epoch: u64,
    shortcut_failure: Option<quick_shortcut::Failure>,
    shortcuts: management::ShortcutManager,
    search_scroll: gpui::ScrollHandle,
    trim_task: Option<gpui::Task<()>>,
    navigation: navigation::ListNavigation,
    pending_removal: Option<Removal>,
    queries: queries::Queries,
    new_shortcut: Option<dotools_protocol::PluginRecord>,
    status_expanded: bool,
    settings_ui: settings::SettingsUi,
    examples_expanded: bool,
    _plugin_watcher: gpui::Task<()>,
    _index_watcher: gpui::Task<()>,
    login_state: LoginState,
    login_prompt: bool,
    diagnostics: Option<DiagnosticReport>,
    file_index_roots: Vec<(std::path::PathBuf, usize, bool)>,
    recent_runs: Vec<dotools_protocol::OperationRecord>,
    language: crate::i18n::Language,
    audit_entries: Vec<String>,
}

impl LauncherWindow {
    pub fn new(
        service: Arc<AppService>,
        tokio: TokioHandle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let language = crate::i18n::saved(&service);
        let search_input =
            cx.new(|input_cx| SearchInputView::new(crate::messages::search_hint(), input_cx));
        // Subscribe asynchronously via GPUI EventEmitter instead of synchronous parent re-entry
        let input_sub = cx.subscribe(&search_input, |this, _input, ev: &InputChanged, cx| {
            this.on_query_updated(&ev.0, cx);
        });
        let pastes = [
            cx.subscribe(
                &search_input,
                |this, _, kind: &crate::input::PasteKind, cx| {
                    if this.state.view == LauncherView::Search {
                        this.receive_paste(*kind, cx);
                    }
                },
            ),
            cx.subscribe(
                &search_input,
                |this, _, path: &crate::input::PastedPath, cx| {
                    if this.state.view == LauncherView::Search {
                        this.fill_search(&path.0, cx);
                        this.receive_paste(crate::input::PasteKind::File, cx);
                    }
                },
            ),
        ];
        let input_focus = search_input.read(cx).focus_handle(cx);
        window.focus(&input_focus, cx);

        let activation_sub = cx.observe_window_activation(window, |view, window, cx| {
            view.reconcile_activation(window.is_window_active(), window, cx);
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
        #[cfg(target_os = "macos")]
        let icon_cache_fd = icons::open_icon_cache_dir_fd(&service.cache_dir_ui()).map(Arc::new);
        search_input.update(cx, |inp, _| inp.set_theme_mode(theme_mode));
        let mut changes = service.subscribe_plugin_changes_ui();
        let plugin_watcher = cx.spawn(async move |this, cx| {
            while changes.changed().await.is_ok() {
                if this
                    .update(cx, |view, cx| view.on_plugin_change(cx))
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
                if response.tag != HOTKEY_NOTIFICATION_TAG {
                    return;
                }
                let _ = handle.update(cx, |view, window, cx| {
                    crate::show_launcher_window(view, window, cx);
                    view.switch_view(LauncherView::Settings, cx);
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
            _pastes: pastes,
            content: Default::default(),
            page_focus: cx.focus_handle(),
            button_focus: None,
            file_controls: file_actions::FileControls::new(cx),
            shortcut_focus: keyboard::ButtonRows::default(),
            inline_fields: Vec::new(),
            _activation_sub: activation_sub,
            native_blur: blur::NativeBlur::new(window, cx),
            activation_epoch: 0,
            show_seq: 0,
            pending_native_shows: 0,
            discard_stale_activation: false,
            view_generation: 0,
            activating: HashSet::new(),
            state: LauncherState::default(),
            home_recent: Vec::new(),
            home_scroll: gpui::ScrollHandle::new(),
            home_target_scroll: gpui::ScrollHandle::new(),
            hovered_home: None,
            nav_menu_open: false,
            search_success: None,
            icon_cache: icons::IconMemoryCache::default(),
            #[cfg(target_os = "macos")]
            icon_cache_fd,
            pending_icon_paths: HashMap::new(),
            theme_pref_writing: false,
            last_applied_height: crate::PANEL_HEIGHT,
            #[cfg(test)]
            test_icon_loader: Some(Arc::new(|_, _| None)),
            #[cfg(test)]
            test_native_active: None,
            tab_inputs: HashMap::new(),
            shortcut_busy: false,
            shortcut_edit_epoch: 0,
            shortcut_failure: None,
            shortcuts: Default::default(),
            search_scroll: gpui::ScrollHandle::new(),
            trim_task: None,
            navigation: Default::default(),
            pending_removal: None,
            queries: Default::default(),
            status_expanded: false,
            settings_ui: Default::default(),
            examples_expanded: false,
            _plugin_watcher: plugin_watcher,
            _index_watcher: index_watcher,
            login_state: LoginState::Unavailable(crate::messages::login_unavailable()),
            login_prompt: false,
            diagnostics: None,
            file_index_roots: Vec::new(),
            recent_runs: Vec::new(),
            language,
            audit_entries: Vec::new(),
        };
        this.refresh_search(cx);
        if cx
            .try_global::<crate::ShellGlobal>()
            .is_some_and(|shell| shell.0.active_name().is_none())
        {
            this.switch_view(LauncherView::Settings, cx);
            this.state.status_message = Some(crate::messages::hotkey_unavailable().into());
            cx.show_system_notification(gpui::SystemNotification {
                tag: HOTKEY_NOTIFICATION_TAG.into(),
                title: crate::messages::key_notification().into(),
                body: crate::messages::key_help().into(),
                actions: Vec::new(),
            });
        }
        this
    }

    fn on_plugin_change(&mut self, cx: &mut Context<Self>) {
        if self.new_shortcut.as_ref().is_none_or(|notice| {
            self.service
                .plugin_record_ui(&notice.id)
                .is_ok_and(|current| current.active_revision != notice.active_revision)
        }) {
            self.new_shortcut = self.service.take_new_shortcut_ui();
        }
        if self.is_visible() && self.state.view == LauncherView::Search {
            self.refresh_search(cx);
        }
        cx.notify();
    }

    pub fn is_visible(&self) -> bool {
        self.state.lifecycle == LifecycleTier::Visible
    }

    // Preserve committed form drafts in memory. Never reopen a confirmation
    // prompt, a selected list row, or a quick reminder already being submitted.
    fn has_active_draft(&self) -> bool {
        match self.state.view {
            LauncherView::QuickShortcutForm => {
                let form = &self.state.shortcut_form;
                !form.name.is_empty() || !form.keyword.is_empty() || !form.url.is_empty()
            }
            LauncherView::Shortcuts => self.shortcuts.editing(),
            LauncherView::Reminders if self.reminder_page.editor.is_some() => true,
            LauncherView::Reminders if self.reminder_page.busy => false,
            LauncherView::Reminders | LauncherView::Settings => self
                .tab_inputs
                .get(&self.state.view)
                .is_some_and(|value| !value.is_empty()),
            _ => false,
        }
    }

    #[cfg(any(windows, test))]
    pub(crate) fn is_latest_show(&self, seq: u64) -> bool {
        self.show_seq == seq
    }

    pub(crate) fn begin_native_show(&mut self) -> u64 {
        self.show_seq = self.show_seq.wrapping_add(1);
        self.pending_native_shows = self.pending_native_shows.saturating_add(1);
        self.discard_stale_activation = false;
        self.show_seq
    }

    pub(crate) fn finish_native_show(
        &mut self,
        seq: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.pending_native_shows = self.pending_native_shows.saturating_sub(1);
        if self.show_seq != seq {
            return;
        }
        if self.is_visible() {
            if self.pending_native_shows == 0 {
                self.discard_stale_activation = false;
            }
            // macOS already placed the panel before ordering it in. Do not
            // chase pointer motion or move the top edge after it appears.
            #[cfg(not(target_os = "macos"))]
            crate::center_launcher(window, cx);
        } else {
            crate::hide_native_window(window, cx);
            // GPUI's macOS backend queues `activate_callback(true)` from inside
            // its deferred `makeKeyAndOrderFront` task (one hop behind this task).
            // Keep suppressing stale activations until one more foreground turn
            // drains that callback.
            cx.spawn(async move |this, cx| {
                let _ = this.update(cx, |view, _| {
                    if view.show_seq == seq && view.pending_native_shows == 0 {
                        view.discard_stale_activation = false;
                    }
                });
            })
            .detach();
        }
    }

    pub(crate) fn live_native_active(&self, window: &Window) -> Option<bool> {
        #[cfg(test)]
        if let Some(active) = self.test_native_active {
            return Some(active);
        }
        crate::native_window_is_active(window)
    }

    /// Reconciles GPUI's asynchronously delivered window activation callbacks
    /// against live OS state, in-flight show/hide transitions, and pending
    /// native blur / Space-switch events.
    pub(super) fn reconcile_activation(
        &mut self,
        gpui_active: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let live_active = self.live_native_active(window).unwrap_or(gpui_active);
        if live_active {
            if !self.is_visible() {
                if self.discard_stale_activation || self.native_blur.is_pending() {
                    crate::hide_native_window(window, cx);
                } else {
                    self.show_state_on_activation(window, cx, false);
                }
            }
        } else if self.is_visible() {
            // A previous hide's `orderOut` / `ShowWindow(SW_HIDE)` delivers its
            // deactivation callback asynchronously; ignore it while a newer
            // show is still completing its native activation.
            if self.pending_native_shows > 0 {
                return;
            }
            self.auto_hide(window, cx);
        }
    }

    pub fn on_window_shown(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.show_state_on_activation(window, cx, true);
    }

    fn show_state_on_activation(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        clear_native_blur: bool,
    ) {
        self.service.recheck_missing_app_roots_ui();
        if clear_native_blur {
            self.native_blur.reset();
        }
        self.discard_stale_activation = false;
        let was_visible = self.is_visible();
        self.trim_task = None;
        self.window_appearance = window.appearance();
        self.mcp.guard = self.service.mcp_write_guard();

        if !was_visible {
            let resume = self.has_active_draft().then_some(self.state.view);
            self.queries.cancel();
            self.navigation.clear();
            self.pending_removal = None;
            self.nav_menu_open = false;
            self.activation_epoch = self.activation_epoch.wrapping_add(1);
            self.view_generation = self.view_generation.wrapping_add(1);
            self.state.reset_for_reopen();
            self.sync_home_grid_items();
            self.tab_inputs.remove(&LauncherView::Search);
            self.restore_tab_input(cx);
            self.reset_scroll_positions();
            if let Some(view) = resume {
                self.switch_view(view, cx);
            } else {
                self.refresh_search(cx);
            }
        } else {
            self.state.on_show();
            self.reload_tab_data(cx);
        }
        window.focus(&self.focus_handle(cx), cx);
        cx.notify();
    }

    fn auto_hide(&mut self, window: &Window, cx: &mut Context<Self>) {
        if self.is_visible() {
            self.on_window_hidden(cx);
            crate::hide_native_window(window, cx);
        }
    }

    pub fn on_window_hidden(&mut self, cx: &mut Context<Self>) {
        let item_keys = self.settings_ui.item_keys.open;
        self.content.reset();
        self.settings_ui = Default::default();
        if item_keys {
            // Never let an item draft become the launcher key after a quick reopen.
            self.restore_tab_input(cx);
            self.state.status_message = None;
        }
        self.button_focus = None;
        if self.pending_native_shows > 0 {
            self.discard_stale_activation = true;
        }
        if let Some(input) = self.active_input() {
            input.update(cx, |input, cx| input.cancel_composition(cx));
        }
        self.queries.cancel();
        self.navigation.clear();
        self.clipboard_page.clear_rows();
        self.clipboard_page.pin = None;
        self.pending_removal = None;
        self.nav_menu_open = false;
        self.hovered_home = None;
        self.search_success = None;
        self.activation_epoch = self.activation_epoch.wrapping_add(1);
        self.view_generation = self.view_generation.wrapping_add(1);
        self.queries.displayed_query.clear();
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
            self.file_index_roots.clear();
            self.recent_runs.clear();
            self.audit_entries.clear();
            cx.notify();
        }
    }

    fn on_query_updated(&mut self, query: &str, cx: &mut Context<Self>) {
        if self.state.view == LauncherView::Search && query.is_empty() {
            self.content.clear_template();
        }
        self.content.reset();
        if !self.shows_search_input() {
            return;
        }
        self.navigation.clear();
        self.activation_epoch = self.activation_epoch.wrapping_add(1);
        self.state.on_query_changed();
        if self.state.view == LauncherView::Search {
            self.state.status_message = None;
            self.search_success = None;
        }
        self.tab_inputs.insert(self.state.view, query.to_owned());
        if matches!(
            self.state.view,
            LauncherView::Search | LauncherView::Clipboard
        ) {
            self.request_results(query.to_owned(), 0, true, cx);
        }
        cx.notify();
    }

    pub fn switch_view(&mut self, view: LauncherView, cx: &mut Context<Self>) {
        self.content.reset();
        self.queries.cancel();
        self.navigation.clear();
        self.clipboard_page.clear_rows();
        self.clipboard_page.pin = None;
        self.pending_removal = None;
        self.nav_menu_open = false;
        self.hovered_home = None;
        self.search_success = None;
        self.activation_epoch = self.activation_epoch.wrapping_add(1);
        self.view_generation = self.view_generation.wrapping_add(1);
        if self.state.view != view {
            self.shortcuts.remember(self.state.view);
            // Reminder titles and shortcut form errors belong to their own page.
            if matches!(
                self.state.view,
                LauncherView::Reminders | LauncherView::QuickShortcutForm | LauncherView::Shortcuts
            ) || view == LauncherView::Shortcuts
            {
                self.state.status_message = None;
            }
            self.status_expanded = false;
            self.settings_ui = Default::default();
            self.state.view = view;
            self.restore_tab_input(cx);
        }
        match view {
            LauncherView::QuickShortcutForm => self.restore_shortcut_failure(cx),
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
            LauncherView::Settings | LauncherView::Reminders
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
            LauncherView::Settings => {
                self.refresh_mcp_state_async(cx);
                self.refresh_diagnostics_async(cx);
            }
            LauncherView::Shortcuts => self.refresh_shortcuts(),
            LauncherView::QuickShortcutForm => {}
        }
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_composing(cx) {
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
        // A held digit must neither repeat nor cancel its initial press.
        if key != "enter" {
            self.hovered_home = None;
            self.queries.cancel_activation();
        }

        // The editor is single-line. Don't also insert a newline or tab after
        // dispatching one of these keys to the launcher.
        if matches!(
            key,
            "enter" | "tab" | "backspace" | "escape" | "up" | "down"
        ) {
            cx.stop_propagation();
        }

        if self.state.view == LauncherView::Search
            && key == "e"
            && mods.control
            && mods.shift
            && !mods.platform
            && !mods.alt
        {
            cx.stop_propagation();
            if !event.is_held {
                self.open_catalog(cx);
            }
            return;
        }
        if self.content.is_open() && key == "escape" {
            self.close_catalog(cx);
            return;
        }
        if self.content.unsupported_paste() && key == "escape" {
            self.content.reset();
            cx.notify();
            return;
        }
        if self.handle_control_navigation(event, window, cx) {
            return;
        }
        if self.pending_removal.is_some() {
            if key == "enter" && keyboard::confirm_modifier(mods) {
                self.confirm_removal(cx);
            } else if key == "escape" {
                self.button_focus = None;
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
            if self.nav_menu_open {
                self.nav_menu_open = false;
                cx.notify();
                return;
            }
            if self.state.view == LauncherView::Shortcuts && self.exit_shortcut_detail(cx) {
                return;
            }
            if self.state.view == LauncherView::QuickShortcutForm {
                self.state.shortcut_form = Default::default();
                self.shortcut_draft_changed();
                self.state.status_message = None;
            }
            if matches!(
                self.state.view,
                LauncherView::Settings | LauncherView::Reminders
            ) {
                self.tab_inputs.remove(&self.state.view);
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

        // Scope Search navigation & quick-select strictly to Search view so other tabs never
        // accidentally execute invisible search results.
        if self.state.view != LauncherView::Search {
            self.on_tab_key(event, cx);
            return;
        }

        if self.content.blocks_results() {
            return;
        }
        if key == "f5" && mods == gpui::Modifiers::default() {
            cx.stop_propagation();
            if !event.is_held {
                self.refresh_search(cx);
                cx.notify();
            }
            return;
        }

        // Do not navigate stale rows while the next query is in flight.
        if self.showing_previous_query(cx) {
            if key == "enter" {
                self.enter_search(cx);
            }
            return;
        }

        if self.is_home_grid_active(cx) {
            if matches!(key, "pageup" | "pagedown")
                && self
                    .state
                    .selected_item()
                    .is_some_and(|item| item.launch_preview.is_some())
            {
                self.scroll_home_target(key == "pagedown");
                cx.stop_propagation();
                cx.notify();
                return;
            }
            if key == "right" {
                cx.stop_propagation();
                self.state.move_selection(1);
                self.reveal_selected_item(cx);
                cx.notify();
                return;
            }
            if key == "left" {
                cx.stop_propagation();
                self.state.move_selection(-1);
                self.reveal_selected_item(cx);
                cx.notify();
                return;
            }
            if key == "down" || (mods.control && key == "n") {
                self.state.move_grid_row(1);
                self.reveal_selected_item(cx);
                cx.notify();
                return;
            }
            if key == "up" || (mods.control && key == "p") {
                self.state.move_grid_row(-1);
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
        if self.handle_file_key(event, cx) {
            cx.stop_propagation();
            return;
        }
        if keyboard::quick_launch_modifier(mods)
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
            // Check before changing selection, since the selection itself
            // determines which target is shown below the Home cards.
            let needs_preview = self.unseen_launch_target(idx - 1, cx);
            if let Some(item) = self.state.quick_select(idx).cloned() {
                if search::requires_enter(&item) {
                    self.reveal_selected_item(cx);
                    self.state.status_message = Some(crate::messages::check_destination().into());
                    cx.notify();
                    return;
                }
                // The digit explicitly identifies the target even if an open
                // drawer has reduced the available viewport.
                self.reveal_selected_item(cx);
                if needs_preview {
                    self.queries.cancel_activation();
                    self.state.status_message = Some(crate::messages::review_launch().into());
                    cx.notify();
                } else if self.queries.pending {
                    // The previous-query guard above excludes stale rows.
                    // Keep the visible ID across a same-query index refresh.
                    self.enter_search(cx);
                    cx.notify();
                } else {
                    self.activate_item(item, cx);
                }
            }
            return;
        }
        if key == "enter" {
            self.enter_search(cx);
        }
    }
}

impl Focusable for LauncherWindow {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.active_input()
            .map_or_else(|| self.page_focus.clone(), |input| input.focus_handle(cx))
    }
}

impl Render for LauncherWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.window_appearance = window.appearance();
        self.theme = crate::theme::Palette::for_mode(self.theme_mode, self.window_appearance);
        for input in std::iter::once(&self.search_input)
            .chain(self.inline_fields.iter().map(|field| &field.input))
        {
            if input.read(cx).theme_mode() != self.theme_mode {
                input.update(cx, |inp, _| inp.set_theme_mode(self.theme_mode));
            }
        }
        self.reconcile_control_focus(window, cx);
        let desired = self.desired_window_height(self.is_home_grid_active(cx));
        if (desired - self.last_applied_height).abs() >= 1.0 {
            self.last_applied_height = desired;
            #[cfg(target_os = "macos")]
            crate::position::resize_window(window, desired, cx);
            #[cfg(not(target_os = "macos"))]
            {
                let mut size = gpui::size(px(crate::LAUNCHER_WIDTH), px(desired));
                if let Some(display) = window.display(cx) {
                    let work = display.visible_bounds().size;
                    size.height = size.height.min(work.height);
                    size.width = size.width.min(work.width);
                }
                window.resize(size);
            }
        }

        let show_nav_drawer = self.nav_menu_open || self.state.view != LauncherView::Search;

        // Non-editable pages still need a keyboard target. On editable pages the
        // field owns focus, including when the user clicks a blank margin.
        div()
            .when(self.active_input().is_none(), |root| {
                root.track_focus(&self.page_focus)
            })
            .when(self.state.view == LauncherView::Settings, |root| {
                root.capture_key_down(cx.listener(Self::capture_setting_key))
            })
            .on_key_down(cx.listener(Self::on_key_down))
            .on_modifiers_changed(cx.listener(|view, _, _, cx| {
                if view.state.view == LauncherView::Search && !view.is_home_grid_active(cx) {
                    cx.notify();
                }
            }))
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(self.theme.canvas))
            .border_1()
            .border_color(rgb(self.theme.border))
            .rounded(px(16.0))
            .when(self.shows_search_input(), |root| {
                root.child(self.render_top_bar(cx))
            })
            .when(show_nav_drawer, |root| {
                root.child(self.render_nav_drawer(cx))
            })
            .children(self.new_shortcut.as_ref().map(|record| {
                let id = record.id.clone();
                let revision = record.active_revision;
                let manual = record.origin == dotools_protocol::PluginOrigin::UserManual;
                let notice = if !manual {
                    crate::messages::added_by_ai(&record.name)
                } else if record.status == dotools_protocol::PluginStatus::Deleted {
                    crate::messages::deleted_by_ai(&record.name)
                } else {
                    crate::messages::changed_by_ai(&record.name)
                };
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
                    .child(div().flex_1().min_w_0().truncate().child(notice))
                    .child(
                        div()
                            .id("undo-shortcut")
                            .role(gpui::Role::Button)
                            .aria_label(if manual {
                                crate::messages::undo_ai_change()
                            } else {
                                crate::messages::undo_and_disable()
                            })
                            .debug_selector(|| "undo-shortcut".into())
                            .cursor_pointer()
                            .child(crate::messages::undo())
                            .on_click(cx.listener(move |view, _, _, cx| {
                                match view.service.undo_auto_shortcut_ui(&id, revision) {
                                    Ok(()) => view.show_success(
                                        if manual {
                                            crate::messages::change_undone()
                                        } else {
                                            crate::messages::shortcut_disabled()
                                        }
                                        .into(),
                                        cx,
                                    ),
                                    Err(error) => {
                                        view.state.status_message =
                                            Some(crate::messages::undo_error(labels::error(&error)))
                                    }
                                };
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
                            .aria_label(crate::messages::dismiss())
                            .cursor_pointer()
                            .child(crate::messages::dismiss())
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
                    LauncherView::Search => self.render_search_body(window, cx).into_any_element(),
                    LauncherView::QuickShortcutForm => {
                        self.render_quick_shortcut_body(cx).into_any_element()
                    }
                    LauncherView::Shortcuts => self.render_shortcuts(cx).into_any_element(),
                    LauncherView::Clipboard => self.render_clipboard_body(cx).into_any_element(),
                    LauncherView::Reminders => self.render_reminders_body(cx).into_any_element(),
                    LauncherView::Settings => self.render_settings_body(cx).into_any_element(),
                }
            })
            .when(self.state.view != LauncherView::Search, |root| {
                root.child(
                    div()
                        .debug_selector(|| "status-bar".into())
                        .flex_shrink_0()
                        .flex()
                        .flex_col()
                        .items_end()
                        .gap(px(2.0))
                        .px(px(14.0))
                        .py(px(6.0))
                        .border_t_1()
                        .border_color(rgb(self.theme.border))
                        .bg(rgb(self.theme.footer))
                        .rounded_b(px(15.))
                        // Long messages need the entire row. Keep untrusted item
                        // names from displacing all of the controls above it.
                        .when_some(self.state.status_message.as_deref(), |bar, message| {
                            bar.child(
                                div()
                                    .w_full()
                                    .whitespace_normal()
                                    .line_clamp(3)
                                    .text_xs()
                                    .text_color(rgb(self.theme.secondary))
                                    .debug_selector(|| "footer-message".into())
                                    .child(single_line(message)),
                            )
                        })
                        .child(
                            div()
                                .debug_selector(|| "footer-keys".into())
                                .flex_shrink_0()
                                .max_w_full()
                                .whitespace_normal()
                                .text_xs()
                                .text_color(rgb(self.theme.secondary))
                                .child(if self.pending_removal.is_some() {
                                    crate::messages::confirm_keys().into()
                                } else if self.state.view == LauncherView::Reminders {
                                    self.reminder_footer().into()
                                } else {
                                    labels::footer(self.state.view)
                                }),
                        ),
                )
            })
    }
}

pub(crate) fn single_line(text: &str) -> String {
    text.replace(['\r', '\n'], " ")
}

#[cfg(test)]
mod window_tests;
