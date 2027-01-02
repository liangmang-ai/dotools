use super::*;

impl LauncherWindow {
    pub(super) fn submit_quick_shortcut(&mut self, cx: &mut Context<Self>) {
        if self.shortcut_busy || self.is_composing(cx) {
            return;
        }
        let submitted = self.state.shortcut_form.clone();
        let manifest_json = match submitted.build_manifest_json() {
            Ok(j) => j,
            Err(e) => {
                self.state.status_message =
                    Some(crate::messages::shortcut_validation(labels::error(&e)));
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
                        this.state.status_message =
                            Some(crate::messages::shortcut_created().into());
                        if this.state.shortcut_form == submitted
                            && !(this.state.view == LauncherView::QuickShortcutForm
                                && this.is_composing(cx))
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
                                crate::messages::keyword_taken().into()
                            } else {
                                crate::messages::create_error(labels::error(&e))
                            },
                        )
                    }
                    Err(_) => {
                        this.state.status_message =
                            Some(crate::messages::create_interrupted().into())
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn render_quick_shortcut_body(&self, cx: &mut Context<Self>) -> impl IntoElement {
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
                            .child(crate::messages::new_https()),
                    )
                    .child(controls::button(
                        "manage-shortcuts",
                        crate::messages::manage(),
                        cx,
                        |this, cx| {
                            this.switch_view(LauncherView::Shortcuts, cx);
                        },
                    )),
            )
            .child(self.render_field("sc-name", 0, cx))
            .child(self.render_field("sc-kw", 1, cx))
            .child(self.render_field("sc-url", 2, cx))
            .child(
                div()
                    .id("sc-submit")
                    .role(gpui::Role::Button)
                    .aria_label(crate::messages::create_shortcut())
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
                        crate::messages::creating()
                    } else {
                        crate::messages::create_shortcut()
                    }),
            )
    }
}
