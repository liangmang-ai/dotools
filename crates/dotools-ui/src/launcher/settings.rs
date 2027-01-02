use super::*;
mod processes;
use crate::i18n::{self, Language};

fn task_status(status: dotools_protocol::BackgroundTaskStatus) -> String {
    match (status.running, status.interruptions) {
        (true, 0) => crate::messages::running().into(),
        (false, 0) => crate::messages::worker_inactive().into(),
        (true, count) => crate::messages::resumed_task(count),
        (false, count) => crate::messages::retrying_task(count),
    }
}

fn history_status(
    policy: &dotools_protocol::ClipboardPolicy,
    worker: bool,
    quota_paused: bool,
) -> &'static str {
    if !policy.enabled {
        crate::messages::history_off()
    } else if !worker || policy.paused || quota_paused {
        crate::messages::history_paused()
    } else {
        crate::messages::history_active()
    }
}

pub(super) fn run_summary(op: &dotools_protocol::OperationRecord) -> String {
    use crate::messages;
    use dotools_protocol::{ExecutionOutcome, OperationStatus};
    let status = match op.status {
        OperationStatus::PendingApproval => messages::run_pending(),
        OperationStatus::Running => messages::run_running(),
        OperationStatus::Cancelling => messages::run_cancelling(),
        OperationStatus::Succeeded => messages::run_succeeded(),
        OperationStatus::HandoverRequired => messages::run_handover(),
        OperationStatus::Failed => messages::run_failed(),
        OperationStatus::Rejected => messages::run_rejected(),
        OperationStatus::Cancelled => messages::cancelled(),
        OperationStatus::Expired => messages::run_expired(),
        OperationStatus::OutcomeUnknown => messages::outcome_unknown(),
    };
    let mut line = format!(
        "{}  {}  {status}",
        op.updated_at
            .with_timezone(&chrono::Local)
            .format("%m-%d %H:%M:%S"),
        op.kind.trim_start_matches("run_plugin:"),
    );
    for step in &op.steps {
        let status = match (step.error_code, step.outcome) {
            (Some(code), _) => labels::error_code(code),
            (_, Some(ExecutionOutcome::Succeeded)) => messages::run_succeeded(),
            (_, Some(ExecutionOutcome::Failed)) => messages::run_failed(),
            (_, Some(ExecutionOutcome::Cancelled)) => messages::cancelled(),
            (_, Some(ExecutionOutcome::HandoverRequired)) => messages::run_handover(),
            (_, Some(ExecutionOutcome::OutcomeUnknown)) => messages::outcome_unknown(),
            (_, None) => messages::step_skipped(),
        };
        line.push_str(&crate::messages::step_attempts(
            status,
            &step.step_id,
            step.attempts,
        ));
    }
    if op.status == OperationStatus::HandoverRequired
        && op.client_id == "host_ui"
        && let Some(details) = op.result_json.as_deref()
        && let Ok(value) = serde_json::from_str::<serde_json::Value>(details)
        && let Some(message) = value["handover_message"].as_str()
    {
        line.push('\n');
        line.push_str(message);
    }
    line
}

impl LauncherWindow {
    /// Non-blocking diagnostics collection.
    pub(super) fn refresh_diagnostics_async(&mut self, cx: &mut Context<Self>) {
        self.settings_ui.diagnostic_epoch = self.settings_ui.diagnostic_epoch.wrapping_add(1);
        let epoch = self.settings_ui.diagnostic_epoch;
        let svc = self.service.clone();
        let req_gen = self.view_generation;
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.tokio.spawn(async move {
            let res = svc.diagnostics_report().await.and_then(|d| {
                Ok((
                    d,
                    svc.recent_plugin_runs_ui()?,
                    svc.recent_audit_entries_ui()?,
                    svc.file_index_roots_ui(),
                    svc.process_snapshot_ui(),
                ))
            });
            let _ = tx.send(res);
        });
        cx.spawn(async move |this, cx| {
            if let Ok(result) = rx.await {
                let _ = this.update(cx, |this, cx| {
                    if this.view_generation != req_gen || this.settings_ui.diagnostic_epoch != epoch
                    {
                        return;
                    }
                    match result {
                        Ok((rep, runs, entries, roots, processes)) => {
                            this.settings_ui.processes = Some(processes);
                            this.file_index_roots = roots;
                            this.diagnostics = Some(rep);
                            this.recent_runs = runs;
                            this.audit_entries = entries;
                        }
                        Err(e) => {
                            if this.state.view == LauncherView::Settings {
                                this.state.status_message =
                                    Some(crate::messages::diagnostics_error(labels::error(&e)));
                            }
                        }
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    pub(super) fn dismiss_login_prompt(&mut self, cx: &mut Context<Self>) {
        self.login_prompt = false;
        if self.service.dismiss_login_prompt_ui().is_err() {
            self.state.status_message = Some(crate::messages::prompt_error().into());
        }
        cx.notify();
    }

    pub(super) fn set_login_item(&mut self, enabled: bool, cx: &mut Context<Self>) {
        let Some(login) = cx.try_global::<crate::LoginGlobal>() else {
            return;
        };
        let result = login.0.set_enabled(enabled, &self.login_state);
        self.login_state = login.0.state();
        self.state.status_message = Some(match result {
            Ok(()) => {
                self.dismiss_login_prompt(cx);
                match self.login_state {
                    LoginState::Registered => crate::messages::login_registered().into(),
                    #[cfg(windows)]
                    LoginState::Previous(_) => crate::messages::login_changed().into(),
                    LoginState::Disabled => crate::messages::login_disabled().into(),
                    #[cfg(target_os = "macos")]
                    LoginState::RequiresApproval => crate::messages::login_allow().into(),
                    LoginState::Unavailable(reason) => reason.into(),
                }
            }
            Err(message) => message.into(),
        });
        cx.notify();
    }

    fn login_controls(&self, cx: &mut Context<Self>) -> gpui::Div {
        let (state, action) = match self.login_state {
            LoginState::Registered => (
                crate::messages::registered(),
                Some((crate::messages::off(), false)),
            ),
            LoginState::Disabled => (
                crate::messages::inactive(),
                Some((crate::messages::on(), true)),
            ),
            #[cfg(windows)]
            LoginState::Previous(_) => (
                crate::messages::other_login(),
                Some((crate::messages::use_current(), true)),
            ),
            #[cfg(target_os = "macos")]
            LoginState::RequiresApproval => (
                crate::messages::login_pending(),
                Some((crate::messages::unregister(), false)),
            ),
            LoginState::Unavailable(reason) => (reason, None),
        };
        let mut row = div()
            .flex()
            .items_center()
            .flex_shrink_0()
            .gap(px(6.))
            .px(px(10.))
            .py(px(6.))
            .rounded(px(6.))
            .bg(rgb(self.theme.card))
            .child(
                div()
                    .flex_1()
                    .text_xs()
                    .text_color(rgb(self.theme.secondary))
                    .child(crate::messages::start_login(state)),
            );
        if let Some((label, next)) = action {
            row = row.child(controls::button(
                "toggle-login",
                label,
                cx,
                move |this, cx| this.set_login_item(next, cx),
            ));
        }
        #[cfg(windows)]
        if let LoginState::Previous(command) = &self.login_state {
            row = row.child(controls::button(
                "remove-login",
                crate::messages::remove(),
                cx,
                |this, cx| this.set_login_item(false, cx),
            ));
            return div()
                .flex()
                .flex_col()
                .flex_shrink_0()
                .gap(px(4.))
                .child(row)
                .child(
                    div()
                        .whitespace_normal()
                        .text_xs()
                        .text_color(rgb(self.theme.secondary))
                        .child(crate::messages::old_login(command)),
                );
        }
        row
    }
}

#[derive(Default)]
pub(super) struct SettingsUi {
    processes: Option<dotools_core::ipc::ProcessSnapshot>,
    diagnostic_epoch: u64,
    pub(super) recording: bool,
    pub(super) testing: bool,
    pub(super) item_keys: item_hotkeys::Editor,
    pub(super) files: super::file_settings::FileSettings,
    scroll: gpui::ScrollHandle,
    previous: gpui::Point<gpui::Pixels>,
}

impl LauncherWindow {
    pub(crate) fn handle_hotkey_test(&mut self, cx: &mut Context<Self>) -> bool {
        if self.state.view != LauncherView::Settings
            || !(self.settings_ui.recording
                || self.settings_ui.testing
                || self.settings_ui.item_keys.draft.is_some())
        {
            return false;
        }
        if !self.settings_ui.testing
            && let Some(key) = cx
                .try_global::<crate::ShellGlobal>()
                .and_then(|s| s.0.active_name())
        {
            self.fill_setting_key(key, cx);
            return true;
        }
        self.settings_ui.testing = false;
        self.state.status_message = Some(crate::messages::tested_key().into());
        cx.notify();
        true
    }

    pub(super) fn capture_setting_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.settings_ui.files.open {
            if event.keystroke.key == "escape" && !self.is_composing(cx) {
                self.close_file_settings(cx);
                window.prevent_default();
                cx.stop_propagation();
            }
            return;
        }
        if self.pending_removal.is_some() || self.is_composing(cx) {
            return;
        }
        let key = event.keystroke.key.as_str();
        let mods = event.keystroke.modifiers;
        if key == "escape" && self.settings_ui.item_keys.open {
            self.exit_item_keys(cx);
            window.prevent_default();
            cx.stop_propagation();
            return;
        }
        if self.settings_ui.item_keys.open && self.settings_ui.item_keys.draft.is_none() {
            return;
        }
        if key == "escape"
            && (self.settings_ui.recording
                || self.settings_ui.testing
                || self
                    .tab_inputs
                    .get(&LauncherView::Settings)
                    .is_some_and(|s| !s.is_empty()))
        {
            self.settings_ui.recording = false;
            self.settings_ui.testing = false;
            self.tab_inputs.remove(&LauncherView::Settings);
            self.state.status_message = None;
            self.restore_tab_input(cx);
            window.prevent_default();
            cx.stop_propagation();
            cx.notify();
            return;
        }
        // Recording ends on the first key-down. Do not let repeats of the
        // same modified Tab/Enter navigate away or submit the new draft.
        if event.is_held
            && matches!(key, "tab" | "enter")
            && (mods.control || mods.platform || mods.alt)
            && self.button_focus.is_none()
        {
            window.prevent_default();
            cx.stop_propagation();
            return;
        }
        if self.settings_ui.testing
            || self.button_focus.is_some()
            || event.is_held
            || !self
                .active_input()
                .is_some_and(|input| input.focus_handle(cx).is_focused(window))
            || !(mods.control || mods.platform || mods.alt)
            // Normal Tab navigation and Enter submission resume outside
            // explicit recording. A modified Tab/Enter belongs to the chord.
            || (!self.settings_ui.recording && matches!(key, "tab" | "enter"))
            || event.prefer_character_input
            || (!self.settings_ui.recording
                && !mods.shift
                && !mods.alt
                && matches!(
                    key,
                    "a" | "c" | "v" | "x" | "z" | "y" | "left" | "right" | "backspace" | "delete"
                ))
        {
            return;
        }
        let mut chord = String::new();
        for (pressed, name) in [
            (mods.control, "Ctrl+"),
            (mods.alt, "Alt+"),
            (mods.shift, "Shift+"),
            (
                mods.platform,
                if cfg!(target_os = "macos") {
                    "Cmd+"
                } else {
                    "Super+"
                },
            ),
        ] {
            if pressed {
                chord.push_str(name);
            }
        }
        match key {
            "space" => chord.push_str("Space"),
            "tab" => chord.push_str("Tab"),
            "enter" => chord.push_str("Enter"),
            _ => chord.push_str(&key.to_ascii_uppercase()),
        }
        self.fill_setting_key(chord, cx);
        window.prevent_default();
        cx.stop_propagation();
        cx.notify();
    }

    pub(super) fn submit_hotkey(&mut self, cx: &mut Context<Self>) {
        if self.settings_ui.item_keys.open {
            if let Some(draft) = self.settings_ui.item_keys.draft.clone() {
                if draft.key.trim().is_empty() {
                    self.state.status_message = Some(crate::messages::invalid_key().into());
                    cx.notify();
                } else {
                    self.save_item_key(draft, false, cx);
                }
            } else if let Some(item) = self.settings_ui.item_keys.candidates.first().cloned() {
                self.begin_item_hotkey(&item, cx);
            }
            return;
        }
        let key = self
            .tab_inputs
            .get(&LauncherView::Settings)
            .cloned()
            .unwrap_or_default();
        self.save_hotkey(&key, cx);
    }

    fn save_hotkey(&mut self, key: &str, cx: &mut Context<Self>) {
        if self.is_composing(cx) {
            return;
        }
        if cx.try_global::<crate::ShellGlobal>().is_none() {
            self.state.status_message = Some(crate::messages::hotkey_service().into());
        } else {
            let shell = &mut cx.global_mut::<crate::ShellGlobal>().0;
            if let Some(owner) = shell.item_key_owner(key) {
                self.state.status_message =
                    Some(crate::messages::item_key_taken(single_line(&owner.title)));
                cx.notify();
                return;
            }
            let result = shell.change_hotkey(key, |name| {
                self.service.set_launcher_hotkey_ui(name).is_ok()
            });
            self.service
                .set_hotkey_registered(shell.active_name().is_some());
            self.state.status_message = Some(match result {
                Ok(_) => {
                    self.settings_ui.recording = false;
                    self.settings_ui.testing = false;
                    cx.dismiss_system_notification(HOTKEY_NOTIFICATION_TAG)
                        .detach();
                    self.tab_inputs.remove(&LauncherView::Settings);
                    self.restore_tab_input(cx);
                    crate::messages::hotkey_saved().into()
                }
                Err(message) => message.into(),
            });
            self.refresh_diagnostics_async(cx);
        }
        cx.notify();
    }

    pub(super) fn render_settings_body(&self, cx: &mut Context<Self>) -> impl IntoElement {
        if self.settings_ui.item_keys.open {
            return self.render_item_keys(cx);
        }
        if self.settings_ui.files.open {
            return self.render_file_settings(cx);
        }
        let key = cx
            .try_global::<crate::ShellGlobal>()
            .and_then(|shell| shell.0.active_name());
        let status = key
            .as_ref()
            .map(crate::messages::launcher_hotkey)
            .unwrap_or_else(|| crate::messages::no_hotkey().into());
        let mut container = controls::scroll("settings-scroll")
            .track_scroll(&self.settings_ui.scroll)
            .p(px(12.0))
            .gap(px(8.))
            .child(
                div()
                    .flex()
                    .flex_shrink_0()
                    .items_center()
                    .gap(px(6.))
                    .px(px(8.))
                    .py(px(5.))
                    .rounded(px(6.))
                    .bg(rgb(self.theme.card))
                    .child(
                        div()
                            .text_xs()
                            .text_color(if key.is_some() {
                                rgb(self.theme.accent)
                            } else {
                                rgb(self.theme.warning)
                            })
                            .child(status),
                    )
                    .child(controls::button(
                        "record-hotkey",
                        crate::messages::capture_key(),
                        cx,
                        |this, cx| {
                            this.settings_ui.recording = true;
                            this.settings_ui.testing = false;
                            this.state.status_message =
                                Some(crate::messages::recording_key().into());
                            this.tab_inputs.remove(&LauncherView::Settings);
                            this.restore_tab_input(cx);
                            cx.notify();
                        },
                    ))
                    .child(self.render_field("hotkey-input", 0, cx).flex_1().min_w_0())
                    .when(key.is_some(), |row| {
                        row.child(controls::button(
                            "test-hotkey",
                            crate::messages::test_key(),
                            cx,
                            |this, cx| {
                                this.settings_ui.recording = false;
                                this.settings_ui.testing = true;
                                this.state.status_message =
                                    Some(crate::messages::press_saved().into());
                                cx.notify();
                            },
                        ))
                    })
                    .child(controls::button(
                        "hotkey-save",
                        crate::messages::save_key(),
                        cx,
                        Self::submit_hotkey,
                    ))
                    .child(controls::button(
                        "hotkey-reset",
                        crate::messages::reset_key(),
                        cx,
                        |this, cx| this.save_hotkey(crate::tray::DEFAULT_HOTKEY, cx),
                    )),
            );
        container = container
            .child(
                div()
                    .flex()
                    .items_center()
                    .flex_shrink_0()
                    .gap(px(8.))
                    .child(self.login_controls(cx).flex_1().min_w_0())
                    .child(controls::button(
                        "manage-item-hotkeys",
                        crate::messages::item_hotkeys(),
                        cx,
                        Self::show_item_keys,
                    )),
            )
            .child(self.appearance_controls(cx))
            .child(self.render_mcp_body(cx))
            .child(
                controls::button(
                    "toggle-status",
                    if self.status_expanded {
                        crate::messages::collapse()
                    } else {
                        crate::messages::advanced()
                    },
                    cx,
                    |this, cx| {
                        this.status_expanded = !this.status_expanded;
                        if this.status_expanded {
                            this.settings_ui.previous = this.settings_ui.scroll.offset();
                            // The diagnostics follow hotkey, login, appearance, MCP and toggle.
                            this.settings_ui.scroll.scroll_to_top_of_item(5);
                            this.refresh_diagnostics_async(cx);
                        } else {
                            this.settings_ui
                                .scroll
                                .set_offset(this.settings_ui.previous);
                        }
                        cx.notify();
                    },
                )
                .aria_expanded(self.status_expanded),
            );
        if self.status_expanded {
            container = container.child(self.render_status(cx));
        }
        container.child(controls::button(
            "manage-files",
            crate::messages::manage_files(),
            cx,
            Self::open_file_settings,
        ))
    }

    fn change_language(&mut self, mode: Language, cx: &mut Context<Self>) {
        if self.service.set_launcher_language_ui(mode.code()).is_err() {
            self.state.status_message = Some(crate::messages::language_failure().into());
        } else {
            self.language = mode;
            i18n::apply(mode);
            // Descriptions are localized before delivery from the reminder task.
            // Drop both cached values and replies pending in the previous locale.
            self.reminder_page.info.clear();
            self.reminder_page.refresh = self.reminder_page.refresh.wrapping_add(1);
            // Login errors are localized by the platform when querying the state.
            self.login_state = cx
                .try_global::<crate::LoginGlobal>()
                .map(|login| login.0.state())
                .unwrap_or_else(|| LoginState::Unavailable(crate::messages::login_unavailable()));
            if let Some(shell) = cx.try_global::<crate::ShellGlobal>() {
                shell.0.refresh_labels();
            }
            self.shortcuts.relabel();
            self.state.status_message = None;
            self.restore_tab_input(cx);
            self.refresh_mcp_state_async(cx);
            if self.status_expanded {
                self.refresh_diagnostics_async(cx);
            }
        }
        cx.notify();
    }

    fn appearance_controls(&self, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .flex()
            .items_center()
            .flex_shrink_0()
            .gap(px(8.))
            .px(px(10.))
            .py(px(6.))
            .rounded(px(6.))
            .bg(rgb(self.theme.card))
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(self.theme.secondary))
                    .child(crate::messages::appearance()),
            )
            .children(
                [
                    ("theme-system", crate::theme::LauncherThemeMode::System),
                    ("theme-light", crate::theme::LauncherThemeMode::Light),
                    ("theme-dark", crate::theme::LauncherThemeMode::Dark),
                ]
                .into_iter()
                .map(|(id, mode)| {
                    controls::button(id, mode.label(), cx, move |this, cx| {
                        if this.theme_mode != mode {
                            this.theme_mode = mode;
                            this.flush_theme_pref(cx);
                            cx.notify();
                        }
                    })
                    .w(px(65.))
                    .flex()
                    .justify_center()
                    .aria_selected(self.theme_mode == mode)
                    .when(self.theme_mode == mode, |button| {
                        button.bg(rgb(crate::theme::BLUE))
                    })
                }),
            )
            .child(
                div()
                    .ml_3()
                    .text_xs()
                    .text_color(rgb(self.theme.secondary))
                    .child(crate::messages::language()),
            )
            .children(
                [
                    (
                        "language-system",
                        Language::System,
                        crate::messages::system(),
                    ),
                    ("language-zh", Language::Chinese, crate::messages::chinese()),
                    ("language-en", Language::English, "English"),
                ]
                .into_iter()
                .map(|(id, mode, label)| {
                    controls::button(id, label, cx, move |this, cx| {
                        this.change_language(mode, cx)
                    })
                    .w(px(68.))
                    .flex()
                    .justify_center()
                    .aria_selected(self.language == mode)
                    .when(self.language == mode, |button| {
                        button.bg(rgb(crate::theme::BLUE))
                    })
                }),
            )
    }

    fn render_status(&self, cx: &Context<Self>) -> impl IntoElement {
        let mut container = div()
            .debug_selector(|| "settings-status".into())
            .flex()
            .flex_col()
            .flex_shrink_0()
            .gap(px(6.))
            .text_color(rgb(self.theme.primary))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .text_xs()
                    .child(format!("DoTools {}", crate::BUILD_VERSION))
                    .child(controls::button(
                        "copy-build",
                        crate::messages::copy_build(),
                        cx,
                        |this, cx| {
                            cx.write_to_clipboard(gpui::ClipboardItem::new_string(format!(
                                "DoTools {} · {} {}",
                                crate::BUILD_VERSION,
                                std::env::consts::OS,
                                std::env::consts::ARCH
                            )));
                            this.state.status_message =
                                Some(crate::messages::build_copied().into());
                            cx.notify();
                        },
                    )),
            );
        if let Some(ref snapshot) = self.settings_ui.processes {
            container = container.child(self.process_panel(snapshot, cx));
        }
        if let Some(ref d) = self.diagnostics {
            if d.storage_degraded {
                container = container.child(
                    div()
                        .text_xs()
                        .text_color(rgb(self.theme.warning))
                        .child(crate::messages::storage_warning()),
                );
            }
            let rows = [
                (crate::messages::scheduler(), task_status(d.reminder_worker)),
                (
                    crate::messages::monitor(),
                    format!(
                        "{} · {}",
                        task_status(d.clipboard_worker),
                        history_status(
                            &self.service.clipboard_policy(),
                            d.clipboard_worker.running,
                            d.clipboard_stats.quota_paused
                        )
                    ),
                ),
                (
                    crate::messages::version_platform(),
                    format!("v{} ({}/{})", d.version, d.os, d.arch),
                ),
                (
                    crate::messages::local_connection(),
                    if d.ipc_online {
                        crate::messages::listening()
                    } else {
                        crate::messages::retrying()
                    }
                    .into(),
                ),
                (
                    crate::messages::safe_mode(),
                    if d.safe_mode {
                        crate::messages::enabled()
                    } else {
                        crate::messages::disabled()
                    }
                    .into(),
                ),
                (
                    crate::messages::notifications(),
                    labels::notification_permission(d.notification_permission).into(),
                ),
                (
                    crate::messages::index(),
                    crate::messages::index_counts(
                        d.indexed_apps,
                        d.indexed_files,
                        if d.file_index_truncated {
                            crate::messages::truncated()
                        } else {
                            ""
                        },
                    ),
                ),
                (
                    crate::messages::plugins_reminders(),
                    crate::messages::active_counts(d.active_plugins, d.active_reminders),
                ),
                (
                    crate::messages::disk_usage(),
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
                        .bg(rgb(self.theme.card))
                        .child(
                            div()
                                .text_xs()
                                .text_color(rgb(self.theme.secondary))
                                .child(k),
                        )
                        .child(div().text_xs().text_color(rgb(self.theme.primary)).child(v)),
                );
            }
            for (root, count, truncated) in &self.file_index_roots {
                let suffix = if *truncated {
                    crate::messages::truncated()
                } else {
                    ""
                };
                let path = single_line(&root.to_string_lossy());
                container = container.child(
                    div()
                        .flex()
                        .flex_shrink_0()
                        .items_center()
                        .gap(px(8.))
                        .px(px(10.))
                        .py(px(4.))
                        .text_xs()
                        .text_color(rgb(self.theme.secondary))
                        .child(div().flex_1().min_w_0().truncate().child(path))
                        .child(
                            div()
                                .flex_shrink_0()
                                .child(crate::messages::root_count(count, suffix)),
                        ),
                );
            }
            container = container.child(div().text_sm().child(crate::messages::latest_runs()));
            if self.recent_runs.is_empty() {
                container = container.child(div().text_xs().child(crate::messages::no_runs()));
            }
            for run in &self.recent_runs {
                container = container.child(
                    div()
                        .flex_shrink_0()
                        .whitespace_normal()
                        .p_2()
                        .text_xs()
                        .child(run_summary(run)),
                );
            }
            container = container.child(div().text_sm().child(crate::messages::audit()));
            if self.audit_entries.is_empty() {
                container = container.child(div().text_xs().child(crate::messages::no_audit()));
            }
            for entry in &self.audit_entries {
                container =
                    container.child(div().flex_shrink_0().p_2().text_xs().child(entry.clone()));
            }
        } else {
            container = container.child(
                div()
                    .text_sm()
                    .text_color(rgb(self.theme.secondary))
                    .child(crate::messages::collecting()),
            );
        }
        container
    }
}

#[test]
fn clipboard_history_and_worker_liveness_are_independent() {
    let mut policy = dotools_protocol::ClipboardPolicy::default();
    assert_eq!(
        history_status(&policy, true, false),
        crate::messages::history_off()
    );
    policy.enabled = true;
    assert_eq!(
        history_status(&policy, true, false),
        crate::messages::history_active()
    );
    for (running, quota) in [(false, false), (true, true)] {
        assert_eq!(
            history_status(&policy, running, quota),
            crate::messages::history_paused()
        );
    }
    policy.paused = true;
    assert_eq!(
        history_status(&policy, true, false),
        crate::messages::history_paused()
    );
}
