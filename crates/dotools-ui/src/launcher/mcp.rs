use super::*;

#[derive(Clone, Copy, PartialEq, Eq)]
enum VaultState {
    Checking,
    Available,
    Missing,
    Unavailable,
}

impl VaultState {
    fn label(self) -> &'static str {
        match self {
            Self::Checking => crate::messages::vault_pending(),
            Self::Available => crate::messages::vault_available(),
            Self::Missing => crate::messages::vault_missing(),
            Self::Unavailable => crate::messages::vault_unavailable(),
        }
    }
}

pub(super) struct McpPage {
    vault_checks: HashMap<McpClientTarget, VaultState>,
    manual: bool,
    pub(super) clients: Vec<McpClientStatus>,
    pub(super) grants: Vec<McpClientAccess>,
    pub(super) pairing: Option<String>,
    pub(super) pairing_busy: bool,
    pub(super) guard: McpWriteGuardStatus,
    pub(super) refresh_epoch: u64,
    pub(super) guard_epoch: u64,
    pub(super) guard_in_flight: usize,
    pub(super) grant_mutation_epoch: u64,
    pub(super) grant_in_flight: usize,
    pub(super) field_epochs: HashMap<(String, ClientGrantField), u64>,
    pub(super) busy_grant_fields: HashSet<(String, ClientGrantField)>,
    pub(super) busy_targets: HashSet<McpClientTarget>,
}

impl McpPage {
    pub(super) fn new(guard: McpWriteGuardStatus) -> Self {
        Self {
            clients: Vec::new(),
            vault_checks: HashMap::new(),
            manual: false,
            grants: Vec::new(),
            pairing: None,
            pairing_busy: false,
            guard,
            refresh_epoch: 0,
            guard_epoch: 0,
            guard_in_flight: 0,
            grant_mutation_epoch: 0,
            grant_in_flight: 0,
            field_epochs: HashMap::new(),
            busy_grant_fields: HashSet::new(),
            busy_targets: HashSet::new(),
        }
    }
}

// The self-reported label can be arbitrarily long. Keep the host-issued ID
// and time in a separate element so truncation never hides either one.
pub(super) fn mcp_client_heading(client: &McpClientAccess) -> (String, String) {
    let label = match client.display_label.as_deref() {
        Some(name) => {
            let display = McpClientTarget::ALL
                .into_iter()
                .find(|target| target.client_name() == name)
                .map_or(name, |target| target.display_name());
            crate::messages::reported_name(plugin_details::quote(display))
        }
        None => crate::messages::unknown_client().into(),
    };
    let last_seen = client
        .last_seen_at
        .map(|at| {
            at.with_timezone(&chrono::Local)
                .format("%Y-%m-%d %H:%M:%S")
                .to_string()
        })
        .unwrap_or_else(|| crate::messages::unknown().into());
    (
        label,
        crate::messages::last_seen(last_seen, &client.grants.client_id),
    )
}

fn preflight_label(client: &McpClientStatus) -> String {
    use dotools_core::McpConfigPreflight::*;
    let directory = if client.directory_present {
        crate::messages::mcp_folder_found()
    } else {
        crate::messages::mcp_folder_absent()
    };
    let app = if client.client_found {
        crate::messages::mcp_app_found()
    } else {
        crate::messages::mcp_app_uncertain()
    };
    let config = match client.preflight {
        Ready => crate::messages::mcp_ready(),
        UnsafePath => crate::messages::mcp_unsafe(),
        MoveApplication => crate::messages::mcp_move_application(),
        ReadOnly => crate::messages::mcp_readonly(),
        InvalidConfig => crate::messages::mcp_invalid(),
        Unavailable => crate::messages::mcp_unavailable(),
    };
    format!("{directory} · {app} · {config}")
}

fn can_install(client: &McpClientStatus) -> bool {
    client.preflight == dotools_core::McpConfigPreflight::Ready
        && (client.client_found
            || matches!(
                client.state,
                McpClientInstallState::Configured | McpClientInstallState::NeedsUpdate
            ))
}

impl LauncherWindow {
    /// Non-blocking MCP client detection + per-client privacy grants refresh.
    /// Uses independent epochs and in-flight mutation counters so a refresh started before or
    /// during any pending mutation can never clobber the mutation's newer state.
    pub(super) fn refresh_mcp_state_async(&mut self, cx: &mut Context<Self>) {
        self.mcp.refresh_epoch = self.mcp.refresh_epoch.wrapping_add(1);
        let req_refresh_epoch = self.mcp.refresh_epoch;
        let req_guard_epoch = self.mcp.guard_epoch;
        let req_grant_mutation_epoch = self.mcp.grant_mutation_epoch;
        let guard_was_idle = self.mcp.guard_in_flight == 0;
        let grants_were_idle = self.mcp.grant_in_flight == 0;
        if guard_was_idle {
            self.mcp.guard = self.service.mcp_write_guard();
        }
        let svc = self.service.clone();
        cx.spawn(async move |this, cx| {
            let (clients, grants, guard) = cx
                .background_executor()
                .spawn(async move {
                    (
                        svc.detect_mcp_clients_ui(),
                        svc.list_mcp_client_access_ui(),
                        svc.mcp_write_guard(),
                    )
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.mcp.refresh_epoch != req_refresh_epoch {
                    return;
                }
                if guard_was_idle
                    && this.mcp.guard_in_flight == 0
                    && this.mcp.guard_epoch == req_guard_epoch
                {
                    this.mcp.guard = guard;
                }
                match clients {
                    Ok(list) => {
                        this.mcp.vault_checks.retain(|target, _| {
                            list.iter().any(|client| {
                                client.target == *target
                                    && client.state == McpClientInstallState::Configured
                            })
                        });
                        this.mcp.clients = list;
                    }
                    Err(e) => {
                        this.state.status_message =
                            Some(crate::messages::detection_error(labels::error(&e)));
                    }
                }
                if grants_were_idle
                    && this.mcp.grant_in_flight == 0
                    && this.mcp.grant_mutation_epoch == req_grant_mutation_epoch
                {
                    match grants {
                        Ok(list) => this.mcp.grants = list,
                        Err(e) => {
                            this.state.status_message =
                                Some(crate::messages::grants_error(labels::error(&e)));
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn toggle_mcp_read_only(&mut self, cx: &mut Context<Self>) {
        if self.mcp.guard_in_flight > 0 {
            return;
        }
        let current = self.service.mcp_write_guard();
        if current.enforced_by_env {
            self.state.status_message = Some(crate::messages::enforced().into());
            cx.notify();
            return;
        }
        let next = !current.read_only;
        self.mcp.guard_in_flight += 1;
        self.mcp.guard_epoch = self.mcp.guard_epoch.wrapping_add(1);
        let req_guard_epoch = self.mcp.guard_epoch;
        let svc = self.service.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.tokio.spawn_blocking(move || {
            let res = svc.set_mcp_read_only_ui(next);
            let _ = tx.send(res);
        });
        cx.spawn(async move |this, cx| {
            if let Ok(result) = rx.await {
                let _ = this.update(cx, |this, cx| {
                    this.mcp.guard_in_flight = this.mcp.guard_in_flight.saturating_sub(1);
                    if this.mcp.guard_epoch != req_guard_epoch {
                        return;
                    }
                    match result {
                        Ok(guard) => {
                            this.mcp.guard = guard;
                            this.state.status_message = Some(if guard.read_only {
                                crate::messages::guard_enabled().into()
                            } else {
                                crate::messages::writes_enabled().into()
                            });
                        }
                        Err(e) => {
                            this.state.status_message =
                                Some(crate::messages::guard_error(labels::error(&e)));
                        }
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    // Never prompt from background client discovery. Keep the last check
    // visible if a native authorization dialog temporarily hides the launcher.
    pub(super) fn check_mcp_credential(
        &mut self,
        target: McpClientTarget,
        probe: impl Future<Output = dotools_protocol::DomainResult<bool>> + Send + 'static,
        cx: &mut Context<Self>,
    ) {
        if !self.mcp.busy_targets.insert(target) {
            return;
        }
        self.mcp.vault_checks.insert(target, VaultState::Checking);
        cx.notify();
        let task = self.tokio.spawn(probe);
        cx.spawn(async move |this, cx| {
            let result = match task.await {
                Ok(Ok(true)) => VaultState::Available,
                Ok(Ok(false)) => VaultState::Missing,
                _ => VaultState::Unavailable,
            };
            let _ = this.update(cx, |view, cx| {
                view.mcp.busy_targets.remove(&target);
                if let Some(status) = view.mcp.vault_checks.get_mut(&target) {
                    *status = result;
                    if view.state.view == LauncherView::Settings {
                        view.state.status_message = Some(
                            if result == VaultState::Unavailable {
                                crate::messages::vault_error()
                            } else {
                                result.label()
                            }
                            .into(),
                        );
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn install_mcp_client(&mut self, target: McpClientTarget, cx: &mut Context<Self>) {
        if !self
            .mcp
            .clients
            .iter()
            .any(|c| c.target == target && can_install(c))
            || !self.mcp.busy_targets.insert(target)
        {
            return;
        }
        self.mcp.vault_checks.remove(&target);
        let svc = self.service.clone();
        self.state.status_message = Some(crate::messages::installing(target.display_name()));
        cx.notify();

        let (tx, rx) = tokio::sync::oneshot::channel();
        self.tokio.spawn_blocking(move || {
            let res = svc.install_mcp_client_ui(target);
            let _ = tx.send(res);
        });
        cx.spawn(async move |this, cx| {
            if let Ok(result) = rx.await {
                let _ = this.update(cx, |this, cx| {
                    this.mcp.busy_targets.remove(&target);
                    match result {
                        Ok(out) => {
                            let backup_note = out
                                .backup_path
                                .as_deref()
                                .map(|_| crate::messages::backup())
                                .unwrap_or("");
                            this.state.status_message = Some(crate::messages::installed(
                                target.display_name(),
                                backup_note,
                            ));
                            this.refresh_mcp_state_async(cx);
                        }
                        Err(e) => {
                            this.state.status_message = Some(crate::messages::install_error(
                                target.display_name(),
                                labels::error(&e),
                            ));
                        }
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    pub(super) fn uninstall_mcp_client(
        &mut self,
        target: McpClientTarget,
        options: dotools_core::McpRemovalOptions,
        cx: &mut Context<Self>,
    ) {
        if !self.mcp.busy_targets.insert(target) {
            return;
        }
        self.mcp.vault_checks.remove(&target);
        let svc = self.service.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.tokio.spawn_blocking(move || {
            let res = svc.uninstall_mcp_client_ui(target, options);
            let _ = tx.send(res);
        });
        cx.spawn(async move |this, cx| {
            if let Ok(result) = rx.await {
                let _ = this.update(cx, |this, cx| {
                    this.mcp.busy_targets.remove(&target);
                    match result {
                        Ok(out) => {
                            this.state.status_message = Some(if out.changed {
                                crate::messages::removed(target.display_name())
                            } else {
                                crate::messages::no_config(target.display_name())
                            });
                            this.refresh_mcp_state_async(cx);
                        }
                        Err(e) => {
                            this.state.status_message = Some(crate::messages::remove_error(
                                target.display_name(),
                                labels::error(&e),
                            ));
                        }
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    pub(super) fn copy_mcp_snippet(
        &mut self,
        display_name: String,
        snippet: String,
        cx: &mut Context<Self>,
    ) {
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
                                Some(crate::messages::snippet_copied(display_name));
                        }
                        Err(e) => {
                            this.state.status_message =
                                Some(crate::messages::snippet_error(labels::error(&e)));
                        }
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    pub(super) fn update_client_grant(
        &mut self,
        client_id: String,
        field: ClientGrantField,
        next_enabled: bool,
        cx: &mut Context<Self>,
    ) {
        if self.mcp.pairing_busy {
            return;
        }
        let key = (client_id.clone(), field);
        // Serialize overlapping clicks on the exact same (client_id, field) so two SQLite writes
        // to the same boolean cannot commit out of order, while sibling fields remain concurrent.
        if !self.mcp.busy_grant_fields.insert(key.clone()) {
            return;
        }
        self.mcp.grant_in_flight += 1;
        self.mcp.grant_mutation_epoch = self.mcp.grant_mutation_epoch.wrapping_add(1);
        let req_field_epoch = *self
            .mcp
            .field_epochs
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
                    this.mcp.busy_grant_fields.remove(&key);
                    this.mcp.grant_in_flight = this.mcp.grant_in_flight.saturating_sub(1);
                    this.mcp.grant_mutation_epoch = this.mcp.grant_mutation_epoch.wrapping_add(1);
                    if this.mcp.field_epochs.get(&key).copied() != Some(req_field_epoch) {
                        return;
                    }
                    match result {
                        Ok(_updated) => {
                            // Update ONLY the mutated field on the cached row so concurrent
                            // toggles of sibling fields on the same client never clobber each other.
                            if let Some(slot) = this
                                .mcp
                                .grants
                                .iter_mut()
                                .find(|row| row.grants.client_id == client_id)
                            {
                                field.set(&mut slot.grants, next_enabled);
                            }
                            this.state.status_message = Some(crate::messages::grant_changed(
                                client_id,
                                if next_enabled {
                                    crate::messages::enabled()
                                } else {
                                    crate::messages::disabled()
                                },
                                match field {
                                    ClientGrantField::HistoryRead => {
                                        crate::messages::grant_history()
                                    }
                                    ClientGrantField::ClipboardRead => {
                                        crate::messages::grant_read()
                                    }
                                    ClientGrantField::ClipboardWrite => {
                                        crate::messages::grant_write()
                                    }
                                    ClientGrantField::RemindersBodyRead => {
                                        crate::messages::grant_body()
                                    }
                                    ClientGrantField::RemindersWrite => {
                                        crate::messages::grant_reminder()
                                    }
                                    ClientGrantField::SearchFiles => crate::messages::grant_files(),
                                    ClientGrantField::ManualPluginWrite => {
                                        crate::messages::grant_manual_write()
                                    }
                                },
                            ));
                        }
                        Err(e) => {
                            this.state.status_message =
                                Some(crate::messages::grant_error(labels::error(&e)));
                        }
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    pub(super) fn render_mcp_body(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let guard = self.mcp.guard;
        let guard_desc = if guard.enforced_by_env {
            crate::messages::forced_guard()
        } else if guard.read_only {
            crate::messages::guard_hint()
        } else {
            crate::messages::direct_access()
        };

        let mut container = div().flex().flex_col().flex_shrink_0().gap(px(8.0));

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
                    rgb(crate::theme::WARNING_BUTTON)
                } else {
                    rgb(self.theme.border)
                })
                .bg(rgb(self.theme.panel))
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
                                    rgb(self.theme.warning)
                                } else {
                                    rgb(self.theme.accent)
                                })
                                .child(if guard.read_only {
                                    crate::messages::read_only_guard()
                                } else {
                                    crate::messages::write_guard()
                                }),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(rgb(self.theme.secondary))
                                .child(guard_desc),
                        ),
                )
                .child(
                    div()
                        .id("mcp-ro-toggle")
                        .role(gpui::Role::Button)
                        .aria_label(if guard.enforced_by_env {
                            crate::messages::env_lock()
                        } else if guard.read_only {
                            crate::messages::allow_writes()
                        } else {
                            crate::messages::read_only()
                        })
                        .flex_shrink_0()
                        .debug_selector(|| "mcp-ro-toggle".into())
                        .px(px(10.0))
                        .py(px(4.0))
                        .rounded(px(6.0))
                        .cursor_pointer()
                        .bg(if guard.enforced_by_env {
                            rgb(crate::theme::NEUTRAL_BUTTON)
                        } else if guard.read_only {
                            rgb(crate::theme::ENABLE_BUTTON)
                        } else {
                            rgb(crate::theme::WARNING_BUTTON)
                        })
                        .text_xs()
                        .text_color(rgb(crate::theme::ON_BUTTON))
                        .on_click(cx.listener(|this, _, _window, cx| {
                            this.toggle_mcp_read_only(cx);
                        }))
                        .child(if guard.enforced_by_env {
                            crate::messages::env_lock()
                        } else if guard.read_only {
                            crate::messages::allow_writes()
                        } else {
                            crate::messages::read_only()
                        }),
                ),
        );

        // 2. One-click AI client installer
        container = container.child(
            div()
                .text_xs()
                .text_color(rgb(self.theme.accent))
                .flex()
                .gap(px(6.))
                .items_center()
                .child(div().flex_1().child(crate::messages::connect_hint()))
                .child(controls::button(
                    "mcp-manual",
                    crate::messages::mcp_manual(),
                    cx,
                    |this, cx| {
                        this.mcp.manual = !this.mcp.manual;
                        cx.notify();
                    },
                )),
        );
        if self.mcp.manual {
            container = container.child(
                div()
                    .text_xs()
                    .text_color(rgb(self.theme.secondary))
                    .child(crate::messages::mcp_manual_hint()),
            );
        }

        if self.mcp.clients.is_empty() {
            container = container.child(
                div()
                    .px(px(10.0))
                    .py(px(6.0))
                    .text_xs()
                    .text_color(rgb(self.theme.secondary))
                    .child(crate::messages::detecting()),
            );
        } else {
            for (idx, client) in self.mcp.clients.iter().enumerate() {
                let target = client.target;
                let (badge_text, badge_color) = match client.state {
                    McpClientInstallState::Configured => {
                        (crate::messages::configured(), rgb(self.theme.success))
                    }
                    McpClientInstallState::NeedsUpdate => {
                        (crate::messages::needs_update(), rgb(self.theme.warning))
                    }
                    McpClientInstallState::InstalledNotConfigured
                    | McpClientInstallState::NotDetected => (
                        crate::messages::mcp_not_configured(),
                        rgb(self.theme.secondary),
                    ),
                };
                let install_label = match client.state {
                    McpClientInstallState::Configured | McpClientInstallState::NeedsUpdate => {
                        crate::messages::update_config()
                    }
                    _ => crate::messages::connect(),
                };
                let credential = (client.state == McpClientInstallState::Configured).then(|| {
                    let label = self
                        .mcp
                        .vault_checks
                        .get(&target)
                        .map_or_else(crate::messages::vault_check, |state| state.label());
                    controls::button(
                        format!("mcp-credential-{idx}"),
                        label,
                        cx,
                        move |view, cx| {
                            view.check_mcp_credential(
                                target,
                                dotools_core::check_mcp_identity_ui(target),
                                cx,
                            )
                        },
                    )
                    .aria_label(format!("{label} {}", client.display_name))
                    .aria_description(crate::messages::vault_hint())
                });
                let display_name = client.display_name.clone();
                let snippet = client.snippet.clone();
                let is_configured = matches!(
                    client.state,
                    McpClientInstallState::Configured | McpClientInstallState::NeedsUpdate
                );

                let mut actions_row = div()
                    .flex()
                    .flex_shrink_0()
                    .items_center()
                    .gap(px(5.0))
                    .children(can_install(client).then(|| {
                        div()
                            .id(("mcp-install", idx))
                            .role(gpui::Role::Button)
                            .aria_label(format!("{install_label} {}", client.display_name))
                            .aria_description(if client.needs_identity_slot {
                                format!(
                                    "{badge_text} · {}",
                                    crate::messages::identity_update_hint()
                                )
                            } else {
                                badge_text.to_owned()
                            })
                            .debug_selector(|| format!("mcp-install-{idx}"))
                            .px(px(8.0))
                            .py(px(3.0))
                            .rounded(px(5.0))
                            .cursor_pointer()
                            .bg(rgb(crate::theme::BLUE))
                            .text_xs()
                            .text_color(rgb(crate::theme::ON_BUTTON))
                            .on_click(cx.listener(move |this, _, _window, cx| {
                                this.install_mcp_client(target, cx);
                            }))
                            .child(install_label)
                    }))
                    .child(
                        div()
                            .id(("mcp-copy", idx))
                            .role(gpui::Role::Button)
                            .aria_label(crate::messages::copy_client(&client.display_name))
                            .debug_selector(|| format!("mcp-copy-{idx}"))
                            .px(px(8.0))
                            .py(px(3.0))
                            .rounded(px(5.0))
                            .cursor_pointer()
                            .bg(rgb(crate::theme::NEUTRAL_BUTTON))
                            .text_xs()
                            .text_color(rgb(crate::theme::ON_BUTTON))
                            .on_click(cx.listener(move |this, _, _window, cx| {
                                this.copy_mcp_snippet(display_name.clone(), snippet.clone(), cx);
                            }))
                            .child(crate::messages::copy_snippet()),
                    );

                if is_configured {
                    actions_row = actions_row.child(
                        div()
                            .id(("mcp-remove", idx))
                            .role(gpui::Role::Button)
                            .aria_label(crate::messages::remove_client(&client.display_name))
                            .debug_selector(|| format!("mcp-remove-{idx}"))
                            .px(px(7.0))
                            .py(px(3.0))
                            .rounded(px(5.0))
                            .cursor_pointer()
                            .bg(rgb(crate::theme::DANGER_BUTTON))
                            .text_xs()
                            .text_color(rgb(crate::theme::DANGER_TEXT))
                            .on_click(cx.listener(move |this, _, _window, cx| {
                                this.request_removal(
                                    Removal::Mcp {
                                        target,
                                        options: Default::default(),
                                    },
                                    cx,
                                );
                            }))
                            .child(crate::messages::remove()),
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
                        .bg(rgb(self.theme.card))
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
                                        .flex_wrap()
                                        .child(
                                            div()
                                                .text_xs()
                                                .text_color(rgb(self.theme.primary))
                                                .child(client.display_name.clone()),
                                        )
                                        .child(
                                            div()
                                                .text_xs()
                                                .text_color(badge_color)
                                                .child(badge_text),
                                        )
                                        .children(credential)
                                        .when(client.needs_identity_slot, |row| {
                                            row.child(
                                                div()
                                                    .debug_selector(|| {
                                                        format!("mcp-identity-update-{idx}")
                                                    })
                                                    .text_xs()
                                                    .text_color(rgb(self.theme.warning))
                                                    .child(crate::messages::identity_update_hint()),
                                            )
                                        }),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .debug_selector(|| format!("mcp-path-{idx}"))
                                        .truncate()
                                        .text_ellipsis_middle()
                                        .text_color(rgb(self.theme.secondary))
                                        .child(client.config_path.clone()),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .debug_selector(|| format!("mcp-preflight-{idx}"))
                                        .text_color(rgb(
                                            if client.preflight
                                                == dotools_core::McpConfigPreflight::Ready
                                            {
                                                self.theme.secondary
                                            } else {
                                                self.theme.warning
                                            },
                                        ))
                                        .child(preflight_label(client)),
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
                        .text_color(rgb(self.theme.accent))
                        .child(crate::messages::grants()),
                )
                .child(
                    div()
                        .id("mcp-refresh")
                        .role(gpui::Role::Button)
                        .aria_label(crate::messages::refresh_mcp())
                        .flex_shrink_0()
                        .debug_selector(|| "mcp-refresh".into())
                        .px(px(7.0))
                        .py(px(2.0))
                        .rounded(px(4.0))
                        .cursor_pointer()
                        .bg(rgb(self.theme.chip))
                        .text_xs()
                        .text_color(rgb(self.theme.secondary))
                        .on_click(cx.listener(|this, _, _window, cx| {
                            this.refresh_mcp_state_async(cx);
                        }))
                        .child(crate::messages::refresh()),
                ),
        );

        container = container.child(div().text_xs().text_color(rgb(self.theme.secondary)).child(
            format!(
                "{} {}",
                crate::messages::mcp_temporary(),
                crate::messages::verify_client()
            ),
        ));
        if self.mcp.grants.is_empty() {
            container = container.child(
                div()
                    .px(px(10.0))
                    .py(px(6.0))
                    .rounded(px(6.0))
                    .bg(rgb(self.theme.card))
                    .text_xs()
                    .text_color(rgb(self.theme.secondary))
                    .child(crate::messages::no_clients()),
            );
        } else {
            for (idx, client) in self.mcp.grants.iter().enumerate() {
                let grant = &client.grants;
                let (label, connection) = mcp_client_heading(client);
                let pills: [(ClientGrantField, &'static str, bool); 7] = [
                    (
                        ClientGrantField::HistoryRead,
                        crate::messages::recent_access(),
                        grant.allow_history_read,
                    ),
                    (
                        ClientGrantField::ClipboardRead,
                        crate::messages::clipboard_read(),
                        grant.allow_clipboard_read,
                    ),
                    (
                        ClientGrantField::ClipboardWrite,
                        crate::messages::clipboard_write(),
                        grant.allow_clipboard_write,
                    ),
                    (
                        ClientGrantField::RemindersBodyRead,
                        crate::messages::reminder_read(),
                        grant.allow_reminders_body_read,
                    ),
                    (
                        ClientGrantField::RemindersWrite,
                        crate::messages::reminder_write(),
                        grant.allow_reminders_write,
                    ),
                    (
                        ClientGrantField::SearchFiles,
                        crate::messages::file_search(),
                        grant.allow_search_files,
                    ),
                    (
                        ClientGrantField::ManualPluginWrite,
                        crate::messages::grant_manual_write(),
                        grant.allow_manual_plugin_write,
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
                            .bg(if on {
                                rgb(crate::theme::POSITIVE_BUTTON)
                            } else {
                                rgb(self.theme.chip)
                            })
                            .text_xs()
                            .text_color(if on {
                                rgb(crate::theme::ON_POSITIVE)
                            } else {
                                rgb(self.theme.secondary)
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
                        .bg(rgb(self.theme.card))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(8.0))
                                .text_xs()
                                .text_color(rgb(self.theme.primary))
                                .child(div().flex_1().min_w_0().truncate().child(label))
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .text_color(rgb(self.theme.secondary))
                                        .child(connection),
                                ),
                        )
                        .when(client.paired_with.is_none(), |row| row.child(pill_row))
                        .child(self.render_mcp_pairing(idx, client, cx)),
                );
            }
        }

        container
    }
}
