use super::*;

pub(super) struct ReminderPage {
    pub(super) busy: bool,
    pub(super) info: HashMap<String, String>,
    pub(super) editor: Option<reminder_details::Editor>,
    pub(super) refresh: u64,
    pub(super) perm: NotificationPermissionStatus,
    pub(super) items: Vec<ReminderDefinition>,
}

impl ReminderPage {
    pub(super) fn new() -> Self {
        Self {
            busy: false,
            info: HashMap::new(),
            editor: None,
            refresh: 0,
            perm: NotificationPermissionStatus::NotDetermined,
            items: Vec::new(),
        }
    }
}

impl LauncherWindow {
    /// Non-blocking async refresh via Tokio + GPUI `cx.spawn`.
    pub(super) fn refresh_reminders_async(&mut self, cx: &mut Context<Self>) {
        self.reminder_page.refresh = self.reminder_page.refresh.wrapping_add(1);
        let generation = self.reminder_page.refresh;
        let req_gen = self.view_generation;
        let svc = self.service.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.tokio.spawn(async move {
            let res = svc
                .list_reminders_ui()
                .await
                .map(|(mut defs, events, perm)| {
                    defs.retain(|def| {
                        matches!(
                            def.status,
                            ReminderDefinitionStatus::Enabled
                                | ReminderDefinitionStatus::Paused
                                | ReminderDefinitionStatus::Failed
                                | ReminderDefinitionStatus::Completed
                        )
                    });
                    defs.sort_by_key(|def| def.status == ReminderDefinitionStatus::Completed);
                    let info = reminder_details::descriptions(&defs, &events);
                    (defs, info, perm)
                });
            let _ = tx.send(res);
        });
        cx.spawn(async move |this, cx| {
            if let Ok(result) = rx.await {
                let _ = this.update(cx, |this, cx| {
                    if generation != this.reminder_page.refresh {
                        return;
                    }
                    match result {
                        Ok((defs, info, perm)) => {
                            this.reminder_page.info = info;
                            this.reminder_page.items = defs;
                            this.reminder_page.perm = perm;
                            this.login_prompt = this
                                .reminder_page
                                .items
                                .iter()
                                .any(|def| def.status == ReminderDefinitionStatus::Enabled)
                                && this.login_state == LoginState::Disabled
                                && matches!(this.service.login_prompt_dismissed_ui(), Ok(false));
                        }
                        Err(e) => {
                            if this.state.view == LauncherView::Reminders
                                && this.view_generation == req_gen
                            {
                                this.state.status_message =
                                    Some(crate::messages::reminders_error(labels::error(&e)));
                            }
                        }
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    pub(super) fn create_quick_reminder(&mut self, cx: &mut Context<Self>) {
        if self.reminder_page.busy || self.is_composing(cx) {
            return;
        }
        self.reminder_page.busy = true;
        let req_gen = self.view_generation;
        cx.notify();
        let submitted = self.tab_inputs.get(&LauncherView::Reminders).cloned();
        let raw = submitted.as_deref().unwrap_or_default().trim().to_owned();
        let title = if raw.is_empty() {
            crate::messages::break_title().to_string()
        } else {
            raw
        };
        let svc = self.service.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.tokio.spawn(async move {
            let res = svc
                .create_reminder_ui(title, ScheduleSpec::RelativeSeconds { delay_seconds: 600 })
                .await;
            let _ = tx.send(res);
        });
        cx.spawn(async move |this, cx| {
            let result = rx.await;
            let created = matches!(result, Ok(Ok(_)));
            let _ = this.update(cx, |this, cx| {
                let show_status =
                    this.state.view == LauncherView::Reminders && this.view_generation == req_gen;
                match result {
                    Ok(Ok(def)) => {
                        if show_status {
                            this.state.status_message =
                                Some(crate::messages::quick_created(def.title));
                        }
                        // Only clear the submitted draft, never a newly typed title.
                        if this.tab_inputs.get(&LauncherView::Reminders) == submitted.as_ref() {
                            this.tab_inputs.remove(&LauncherView::Reminders);
                            if this.state.view == LauncherView::Reminders
                                && this.reminder_page.editor.is_none()
                                && !this.is_composing(cx)
                            {
                                this.restore_tab_input(cx);
                            }
                        }
                        this.refresh_reminders_async(cx);
                    }
                    Ok(Err(e)) => {
                        if show_status {
                            this.state.status_message =
                                Some(crate::messages::reminder_error(labels::error(&e)));
                        }
                    }
                    Err(_) => {
                        if show_status {
                            this.state.status_message =
                                Some(crate::messages::reminder_interrupted().into());
                        }
                    }
                }
                cx.notify();
            });
            if created {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(500))
                    .await;
            }
            let _ = this.update(cx, |this, cx| {
                this.reminder_page.busy = false;
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn render_reminders_body(&self, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some(editor) = self.reminder_page.editor.as_ref() {
            return self.render_editor(editor, cx);
        }
        let mut container = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .p(px(12.0))
            .gap(px(8.0));
        container = container.child(
            div()
                .flex()
                .items_center()
                .flex_shrink_0()
                .justify_between()
                .p(px(8.0))
                .rounded(px(8.0))
                .bg(rgb(self.theme.panel))
                .child(div().text_xs().text_color(rgb(self.theme.secondary)).child(
                    crate::messages::reminder_count(
                        self.reminder_page.items.len(),
                        labels::notification_permission(self.reminder_page.perm),
                    ),
                ))
                .child(controls::button(
                    "rem-refresh",
                    crate::messages::refresh(),
                    cx,
                    |this, cx| this.refresh_reminders_async(cx),
                )),
        );
        container = container.child(
            div()
                .flex()
                .flex_shrink_0()
                .items_center()
                .gap(px(8.))
                .child(
                    self.render_field("rem-quick-title", 0, cx)
                        .flex_1()
                        .min_w_0(),
                )
                .child(controls::button(
                    "rem-new",
                    crate::messages::schedule(),
                    cx,
                    |this, cx| this.open_reminder_editor(None, cx),
                ))
                .child(
                    div()
                        .id("rem-quick-add")
                        .role(gpui::Role::Button)
                        .aria_label(crate::messages::quick_reminder_time())
                        .debug_selector(|| "rem-quick-add".into())
                        .px(px(10.0))
                        .py(px(4.0))
                        .rounded(px(6.0))
                        .cursor_pointer()
                        .bg(rgb(crate::theme::BLUE))
                        .text_xs()
                        .text_color(rgb(crate::theme::ON_BUTTON))
                        .when(self.reminder_page.busy, |button| button.opacity(0.5))
                        .on_click(cx.listener(|this, event: &gpui::ClickEvent, _window, cx| {
                            if event.click_count() == 1 {
                                this.create_quick_reminder(cx);
                            }
                        }))
                        .child(crate::messages::quick_reminder()),
                ),
        );

        if self.reminder_page.perm == NotificationPermissionStatus::Denied {
            container = container.child(
                div()
                    .debug_selector(|| "rem-permission-denied".into())
                    .flex_shrink_0()
                    .text_xs()
                    .text_color(rgb(self.theme.warning))
                    .child(crate::messages::enable_notifications()),
            );
        }

        if self.login_prompt {
            container = container.child(
                div()
                    .flex()
                    .flex_shrink_0()
                    .items_center()
                    .gap(px(8.))
                    .p(px(8.))
                    .rounded(px(6.))
                    .bg(rgb(self.theme.selected))
                    .child(
                        div()
                            .flex_1()
                            .text_xs()
                            .text_color(rgb(self.theme.primary))
                            .child(crate::messages::login_hint()),
                    )
                    .child(controls::button(
                        "login-enable",
                        crate::messages::enable_login(),
                        cx,
                        |this, cx| this.set_login_item(true, cx),
                    ))
                    .child(controls::button(
                        "login-later",
                        crate::messages::later(),
                        cx,
                        Self::dismiss_login_prompt,
                    )),
            );
        }

        if self.service.skipped_reminders_ui() {
            container = container.child(
                div()
                    .debug_selector(|| "reminder-degraded".to_string())
                    .flex_shrink_0()
                    .text_xs()
                    .child(crate::messages::reminder_degraded()),
            );
        }
        if self.reminder_page.items.is_empty() {
            container = container.child(
                div()
                    .p(px(16.0))
                    .text_sm()
                    .text_color(rgb(self.theme.secondary))
                    .child(crate::messages::no_reminders()),
            );
        } else {
            let mut list = controls::scroll("reminder-scroll")
                .role(gpui::Role::List)
                .aria_label(crate::messages::reminder_list())
                .track_scroll(&self.navigation.reminders);
            for (idx, rem) in self.reminder_page.items.iter().enumerate() {
                let rid = rem.id.clone();
                let title = plugin_details::quote(&rem.title);
                let rev = rem.revision;
                let edit = rem.clone();
                let info = self
                    .reminder_page
                    .info
                    .get(&rem.id)
                    .cloned()
                    .unwrap_or_default();
                list = list.child(
                    div()
                        .id(("rem-row", idx))
                        .role(gpui::Role::ListItem)
                        .aria_label(single_line(&rem.title))
                        .aria_description(info.clone())
                        .gap(px(6.))
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .justify_between()
                        .px(px(10.0))
                        .py(px(7.0))
                        .rounded(px(6.0))
                        .bg(rgb(self.navigation.color(&rem.id, self.theme)))
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .flex_1()
                                .min_w_0()
                                .child(
                                    div()
                                        .truncate()
                                        .text_sm()
                                        .text_color(rgb(self.theme.primary))
                                        .child(single_line(&rem.title)),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(rgb(self.theme.secondary))
                                        .whitespace_normal()
                                        .child(info),
                                ),
                        )
                        .when(
                            matches!(
                                rem.status,
                                ReminderDefinitionStatus::Enabled
                                    | ReminderDefinitionStatus::Paused
                            ),
                            |row| {
                                row.child(controls::button(
                                    format!("reminder-edit-{idx}"),
                                    crate::messages::edit(),
                                    cx,
                                    move |this, cx| this.open_reminder_editor(Some(&edit), cx),
                                ))
                            },
                        )
                        .when(rem.status != ReminderDefinitionStatus::Completed, |row| {
                            row.child(
                                div()
                                    .id(("rem-del", idx))
                                    .role(gpui::Role::Button)
                                    .aria_label(crate::messages::cancel_item(&rem.title))
                                    .flex_shrink_0()
                                    .debug_selector(|| format!("reminder-delete-{idx}"))
                                    .px(px(8.0))
                                    .py(px(3.0))
                                    .rounded(px(4.0))
                                    .cursor_pointer()
                                    .bg(rgb(crate::theme::DANGER_BUTTON))
                                    .text_xs()
                                    .text_color(rgb(crate::theme::DANGER_TEXT))
                                    .on_click(cx.listener(move |this, _, _window, cx| {
                                        this.request_removal(
                                            Removal::Reminder {
                                                id: rid.clone(),
                                                title: title.clone(),
                                                revision: rev,
                                            },
                                            cx,
                                        );
                                    }))
                                    .child(crate::messages::cancel()),
                            )
                        }),
                );
            }
            container = container.child(list);
        }
        container
    }
}
