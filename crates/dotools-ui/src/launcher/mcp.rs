use super::*;

pub(super) struct McpPage {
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
                        Ok(list) => this.mcp.clients = list,
                        Err(e) => {
                            this.state.status_message =
                                Some(format!("检测 AI 客户端失败: {}", labels::error(&e)));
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

    pub(super) fn toggle_mcp_read_only(&mut self, cx: &mut Context<Self>) {
        if self.mcp.guard_in_flight > 0 {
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

    pub(super) fn install_mcp_client(&mut self, target: McpClientTarget, cx: &mut Context<Self>) {
        if !self.mcp.busy_targets.insert(target) {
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
                    this.mcp.busy_targets.remove(&target);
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

    pub(super) fn uninstall_mcp_client(&mut self, target: McpClientTarget, cx: &mut Context<Self>) {
        if !self.mcp.busy_targets.insert(target) {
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
                    this.mcp.busy_targets.remove(&target);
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

    pub(super) fn render_mcp_body(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let guard = self.mcp.guard;
        let guard_desc = if guard.enforced_by_env {
            "全局只读已由环境变量强制锁定（DOTOOLS_MCP_READ_ONLY / DOTOOLS_MCP_ALLOW_WRITES）"
        } else if guard.read_only {
            "全局只读保护已开启：阻止所有 AI 写入/创建/修改/执行，仅保留只读查询与试运行"
        } else {
            "MCP 写入通道已开放：低风险快捷指令可创建，高危权限与修改仍须人工审批"
        };

        let mut container = controls::scroll("mcp-scroll").p(px(12.0)).gap(px(8.0));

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
                                    "全局 MCP 只读保护（写入已暂停）"
                                } else {
                                    "全局 MCP 写保护总开关"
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
                            rgb(crate::theme::NEUTRAL_BUTTON)
                        } else if guard.read_only {
                            rgb(crate::theme::APPROVE)
                        } else {
                            rgb(crate::theme::WARNING_BUTTON)
                        })
                        .text_xs()
                        .text_color(rgb(crate::theme::ON_BUTTON))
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
                .text_color(rgb(self.theme.accent))
                .child("一键接入 AI 客户端（自动识别本机可执行路径并原子写入，原配置自动生成 .dotools.bak 备份）"),
        );

        if self.mcp.clients.is_empty() {
            container = container.child(
                div()
                    .px(px(10.0))
                    .py(px(6.0))
                    .text_xs()
                    .text_color(rgb(self.theme.secondary))
                    .child("正在检测本机 AI 客户端配置…"),
            );
        } else {
            for (idx, client) in self.mcp.clients.iter().enumerate() {
                let target = client.target;
                let (badge_text, badge_color) = match client.state {
                    McpClientInstallState::Configured => ("已配置", rgb(self.theme.success)),
                    McpClientInstallState::NeedsUpdate => ("需要更新", rgb(self.theme.warning)),
                    McpClientInstallState::InstalledNotConfigured => {
                        ("已检测到", rgb(self.theme.warning))
                    }
                    McpClientInstallState::NotDetected => ("未检测到", rgb(self.theme.secondary)),
                };
                let install_label = match client.state {
                    McpClientInstallState::Configured | McpClientInstallState::NeedsUpdate => {
                        "更新配置"
                    }
                    _ => "一键接入",
                };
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
                            .bg(rgb(crate::theme::BLUE))
                            .text_xs()
                            .text_color(rgb(crate::theme::ON_BUTTON))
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
                            .bg(rgb(crate::theme::NEUTRAL_BUTTON))
                            .text_xs()
                            .text_color(rgb(crate::theme::ON_BUTTON))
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
                            .bg(rgb(crate::theme::DANGER_BUTTON))
                            .text_xs()
                            .text_color(rgb(crate::theme::DANGER_TEXT))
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
                                        ),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .debug_selector(|| format!("mcp-path-{idx}"))
                                        .truncate()
                                        .text_ellipsis_middle()
                                        .text_color(rgb(self.theme.secondary))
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
                        .text_color(rgb(self.theme.accent))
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
                        .bg(rgb(self.theme.chip))
                        .text_xs()
                        .text_color(rgb(self.theme.secondary))
                        .on_click(cx.listener(|this, _, _window, cx| {
                            this.refresh_mcp_state_async(cx);
                        }))
                        .child("刷新"),
                ),
        );

        container = container.child(div().text_xs().text_color(rgb(self.theme.secondary))
            .child("授权前请在目标 AI 调用 get_diagnostics，核对 connected_mcp_clients 中的 ID。重启后可在新会话上关联旧身份。"));
        if self.mcp.grants.is_empty() {
            container = container.child(
                div()
                    .px(px(10.0))
                    .py(px(6.0))
                    .rounded(px(6.0))
                    .bg(rgb(self.theme.card))
                    .text_xs()
                    .text_color(rgb(self.theme.secondary))
                    .child("尚无已连接的 MCP 客户端记录。点击上方「一键接入」并在 AI 助手发起一次请求后，点击右侧「刷新」即可查看与授权。"),
            );
        } else {
            for (idx, client) in self.mcp.grants.iter().enumerate() {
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
