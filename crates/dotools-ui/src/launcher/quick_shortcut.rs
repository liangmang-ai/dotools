use super::*;

impl LauncherWindow {
    pub(super) fn submit_quick_shortcut(&mut self, cx: &mut Context<Self>) {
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

    pub(super) fn render_quick_shortcut_body(&self, cx: &mut Context<Self>) -> impl IntoElement {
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
                    .border_color(if active {
                        rgb(crate::theme::FOCUS_BORDER)
                    } else {
                        rgb(self.theme.border)
                    })
                    .bg(rgb(self.theme.card))
                    .on_click(cx.listener(move |this, _, _window, cx| {
                        this.state.shortcut_form.active_field = idx;
                        this.restore_tab_input(cx);
                        cx.notify();
                    }))
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(self.theme.secondary))
                            .child(label),
                    )
                    .child(
                        div()
                            .text_sm()
                            .text_color(if val.is_empty() {
                                rgb(self.theme.secondary)
                            } else {
                                rgb(self.theme.primary)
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
                            .text_color(rgb(self.theme.accent))
                            .child("创建 HTTPS 快捷指令 · 点击字段后在顶部编辑"),
                    )
                    .child(controls::button(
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
                    .bg(rgb(crate::theme::BLUE))
                    .text_sm()
                    .text_color(rgb(crate::theme::ON_BUTTON))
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
}
