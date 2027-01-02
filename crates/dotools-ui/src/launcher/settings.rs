use super::*;

impl LauncherWindow {
    /// Non-blocking diagnostics collection.
    pub(super) fn refresh_diagnostics_async(&self, cx: &mut Context<Self>) {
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
                ))
            });
            let _ = tx.send(res);
        });
        cx.spawn(async move |this, cx| {
            if let Ok(result) = rx.await {
                let _ = this.update(cx, |this, cx| {
                    if this.view_generation != req_gen {
                        return;
                    }
                    match result {
                        Ok((rep, runs, entries, roots)) => {
                            this.file_index_roots = roots;
                            this.diagnostics = Some(rep);
                            this.recent_runs = runs;
                            this.audit_entries = entries;
                        }
                        Err(e) => {
                            if this.state.view == LauncherView::Settings {
                                this.state.status_message =
                                    Some(format!("读取诊断失败: {}", labels::error(&e)));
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
            self.state.status_message = Some("无法保存提示偏好".into());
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
                    LoginState::Registered => "已登记登录启动".into(),
                    #[cfg(windows)]
                    LoginState::Previous(_) => "登录项已变化，请确认后重试".into(),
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
            #[cfg(windows)]
            LoginState::Previous(_) => ("其他路径或数据目录", Some(("改为当前程序", true))),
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
                    .child(format!("登录时启动 DoTools · {state}")),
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
                "移除",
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
                        .child(format!("原登录项 · {command}")),
                );
        }
        row
    }

    pub(super) fn submit_hotkey(&mut self, cx: &mut Context<Self>) {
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
                    self.tab_inputs.remove(&LauncherView::Settings);
                    self.restore_tab_input(cx);
                    format!("已保存启动热键 {name}")
                }
                Err(message) => message.into(),
            });
            self.refresh_diagnostics_async(cx);
        }
        cx.notify();
    }

    pub(super) fn render_settings_body(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let key = cx
            .try_global::<crate::ShellGlobal>()
            .and_then(|shell| shell.0.active_name());
        let status = key
            .as_ref()
            .map(|name| format!("启动热键 {name}"))
            .unwrap_or_else(|| "启动热键未注册 · 请换键".into());
        let mut container = controls::scroll("settings-scroll")
            .p(px(12.0))
            .gap(px(8.))
            .child(
                div()
                    .flex()
                    .flex_shrink_0()
                    .items_center()
                    .gap(px(8.))
                    .px(px(10.))
                    .py(px(6.))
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
                    .child(self.render_field("hotkey-input", 0, cx).flex_1().min_w_0())
                    .child(controls::button(
                        "hotkey-save",
                        "保存热键",
                        cx,
                        Self::submit_hotkey,
                    ))
                    .child(controls::button(
                        "hotkey-reset",
                        "恢复默认",
                        cx,
                        |this, cx| this.save_hotkey(crate::tray::DEFAULT_HOTKEY, cx),
                    )),
            );
        container = container
            .child(self.login_controls(cx))
            .child(self.appearance_controls(cx))
            .child(self.render_mcp_body(cx))
            .child(
                controls::button(
                    "toggle-status",
                    if self.status_expanded {
                        "收起高级状态"
                    } else {
                        "高级 / 状态"
                    },
                    cx,
                    |this, cx| {
                        this.status_expanded = !this.status_expanded;
                        if this.status_expanded {
                            this.refresh_diagnostics_async(cx);
                        }
                        cx.notify();
                    },
                )
                .aria_expanded(self.status_expanded),
            );
        if self.status_expanded {
            container = container.child(self.render_status());
        }
        container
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
                    .child("外观主题"),
            )
            .child(
                controls::button(
                    "theme-toggle",
                    self.theme_mode.label(),
                    cx,
                    Self::cycle_theme_mode,
                )
                .aria_label(format!("切换外观主题 · {}", self.theme_mode.label())),
            )
    }

    fn render_status(&self) -> impl IntoElement {
        let mut container = div()
            .debug_selector(|| "settings-status".into())
            .flex()
            .flex_col()
            .flex_shrink_0()
            .gap(px(6.))
            .text_color(rgb(self.theme.primary));
        if let Some(ref d) = self.diagnostics {
            if d.storage_degraded {
                container = container.child(
                    div()
                        .text_xs()
                        .text_color(rgb(self.theme.warning))
                        .child("部分本地数据无法读取，显示结果可能不完整。请检查存储日志。"),
                );
            }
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
                    "插件 / 提醒",
                    format!(
                        "{} 活跃插件 · {} 活跃提醒",
                        d.active_plugins, d.active_reminders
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
                    " · 索引已截断"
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
                        .child(div().flex_shrink_0().child(format!("{count} 项{suffix}"))),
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
                    .text_color(rgb(self.theme.secondary))
                    .child("正在采集本地宿主诊断信息…"),
            );
        }
        container
    }
}
