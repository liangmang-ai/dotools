use super::*;
use crate::messages as msg;
use dotools_protocol::OccurrenceStatus;
use std::cmp::Reverse;

pub(super) struct ReminderPage {
    pub(super) busy: bool,
    pub(super) info: HashMap<String, String>,
    pub(super) editor: Option<reminder_details::Editor>,
    pub(super) refresh: u64,
    pub(super) perm: NotificationPermissionStatus,
    pub(super) items: Vec<ReminderDefinition>,
    pub(super) focus: keyboard::ButtonRows,
    pub(super) next: HashMap<String, chrono::DateTime<chrono::Utc>>,
    recent_edits: bool,
    show_help: bool,
    testing: bool,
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
            focus: keyboard::ButtonRows::default(),
            next: HashMap::new(),
            recent_edits: false,
            show_help: false,
            testing: false,
        }
    }

    fn sort(&mut self) {
        self.items.sort_by_key(|r| {
            let next = self.next.get(&r.id).copied();
            let group = match r.status {
                ReminderDefinitionStatus::Enabled => 0,
                ReminderDefinitionStatus::Paused => 1,
                ReminderDefinitionStatus::Failed => 2,
                _ => 3,
            };
            (
                group,
                self.recent_edits.then_some(Reverse(r.updated_at)),
                next.is_none(),
                next,
            )
        });
    }
}

impl LauncherWindow {
    pub(super) fn reminder_footer(&self) -> &'static str {
        if self.reminder_page.editor.is_some() {
            msg::reminder_save_keys()
        } else if let Some(item) = self
            .reminder_page
            .items
            .iter()
            .find(|r| self.navigation.is_selected(&r.id))
        {
            if matches!(
                item.status,
                ReminderDefinitionStatus::Enabled | ReminderDefinitionStatus::Paused
            ) {
                msg::reminder_edit_keys()
            } else {
                msg::reminder_detail_keys()
            }
        } else if self
            .tab_inputs
            .get(&LauncherView::Reminders)
            .is_some_and(|s| !s.trim().is_empty())
        {
            msg::reminder_quick_keys()
        } else {
            msg::reminder_keys()
        }
    }

    fn test_notification(&mut self, cx: &mut Context<Self>) {
        if self.reminder_page.testing {
            return;
        }
        self.reminder_page.testing = true;
        let req_gen = self.view_generation;
        self.state.status_message = Some(msg::rem_test_pending().into());
        cx.notify();
        let svc = self.service.clone();
        let task = self
            .tokio
            .spawn(async move { svc.test_notification_ui(msg::rem_test_body()).await });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                this.reminder_page.testing = false;
                if this.state.view != LauncherView::Reminders || this.view_generation != req_gen {
                    return;
                }
                let status = match result {
                    Ok(Ok(receipt)) => {
                        this.reminder_page.perm = receipt.permission_status;
                        match receipt.status {
                            OccurrenceStatus::Submitted => msg::submitted(),
                            OccurrenceStatus::Delivered => msg::delivered(),
                            OccurrenceStatus::OutcomeUnknown => msg::outcome_unknown(),
                            _ => msg::delivery_failed(),
                        }
                    }
                    _ => msg::delivery_failed(),
                };
                if this.state.status_message.as_deref() == Some(msg::rem_test_pending()) {
                    this.state.status_message = Some(status.into());
                }
                cx.notify();
            });
        })
        .detach();
    }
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
                    let (info, next) = reminder_details::descriptions(&defs, &events);
                    (defs, info, next, perm)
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
                        Ok((defs, info, next, perm)) => {
                            this.reminder_page.info = info;
                            this.reminder_page.items = defs;
                            this.reminder_page.next = next;
                            this.reminder_page.sort();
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
        let submitted = self.tab_inputs.get(&LauncherView::Reminders).cloned();
        let title = submitted.as_deref().unwrap_or_default().trim().to_owned();
        if title.is_empty() {
            self.state.status_message = Some(msg::title_required().into());
            self.focus_field(0, cx);
            return;
        }
        self.reminder_page.busy = true;
        let req_gen = self.view_generation;
        cx.notify();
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
        let header = msg::reminder_count(
            self.reminder_page.items.len(),
            labels::notification_permission(self.reminder_page.perm),
        );
        let mut toolbar = div()
            .flex()
            .items_center()
            .flex_shrink_0()
            .gap(px(5.))
            .p(px(6.))
            .rounded(px(8.))
            .bg(rgb(self.theme.panel))
            .child(
                div()
                    .id("rem-count")
                    .role(gpui::Role::Status)
                    .aria_label(header.clone())
                    .flex_1()
                    .text_xs()
                    .text_color(rgb(self.theme.secondary))
                    .child(header),
            );
        for (id, label, edited) in [
            ("rem-sort-next", msg::sort_by_next(), false),
            ("rem-sort-edited", msg::sort_by_edit(), true),
        ] {
            toolbar = toolbar.child(
                controls::button(id, label, cx, move |this, cx| {
                    this.reminder_page.recent_edits = edited;
                    this.reminder_page.sort();
                    this.navigation.clear();
                    this.reminder_page.focus.scroll.scroll_to_item(0);
                    cx.notify();
                })
                .when(self.reminder_page.recent_edits == edited, |b| {
                    b.bg(rgb(crate::theme::BLUE)).aria_selected(true)
                }),
            );
        }
        container = container.child(
            toolbar
                .child(controls::button(
                    "rem-refresh",
                    msg::refresh(),
                    cx,
                    Self::refresh_reminders_async,
                ))
                .child(controls::button(
                    "rem-more",
                    msg::rem_more(),
                    cx,
                    |this, cx| {
                        this.reminder_page.show_help = !this.reminder_page.show_help;
                        cx.notify();
                    },
                )),
        );
        if self.reminder_page.show_help {
            container = container.child(
                div()
                    .debug_selector(|| "rem-troubleshooting".into())
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .flex_shrink_0()
                    .child(
                        div()
                            .flex_1()
                            .text_xs()
                            .text_color(rgb(self.theme.secondary))
                            .child(msg::rem_help()),
                    )
                    .child(controls::button(
                        "rem-test-notification",
                        msg::rem_test(),
                        cx,
                        Self::test_notification,
                    )),
            );
        }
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
                    controls::button(
                        "rem-quick-add",
                        msg::quick_reminder(),
                        cx,
                        Self::create_quick_reminder,
                    )
                    .aria_label(msg::quick_reminder_time())
                    .bg(rgb(crate::theme::BLUE))
                    .when(self.reminder_page.busy, |b| b.opacity(0.5)),
                ),
        );
        if self.state.status_message.as_deref() == Some(msg::title_required()) {
            container = container.child(
                div()
                    .id("rem-quick-error")
                    .role(gpui::Role::Alert)
                    .aria_label(msg::title_required())
                    .debug_selector(|| "rem-quick-error".into())
                    .text_xs()
                    .text_color(rgb(self.theme.warning))
                    .child(msg::title_required()),
            );
        }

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
                .track_scroll(&self.reminder_page.focus.scroll);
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
                let mut group = div().flex().flex_col().flex_shrink_0();
                if idx == 0 || self.reminder_page.items[idx - 1].status != rem.status {
                    let heading = match rem.status {
                        ReminderDefinitionStatus::Enabled => msg::rem_upcoming(),
                        ReminderDefinitionStatus::Paused => msg::rem_paused(),
                        ReminderDefinitionStatus::Failed => msg::delivery_failed(),
                        _ => msg::rem_finished(),
                    };
                    group = group.child(
                        div()
                            .text_xs()
                            .text_color(rgb(self.theme.secondary))
                            .child(heading),
                    );
                }
                list = list.child(
                    group.child(
                        div()
                            .track_focus(&self.reminder_page.focus.row(idx, cx))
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
                                    controls::button(
                                        format!("reminder-delete-{idx}"),
                                        msg::cancel(),
                                        cx,
                                        move |this, cx| {
                                            this.request_removal(
                                                Removal::Reminder {
                                                    id: rid.clone(),
                                                    title: title.clone(),
                                                    revision: rev,
                                                },
                                                cx,
                                            );
                                        },
                                    )
                                    .aria_label(msg::cancel_item(&rem.title))
                                    .bg(rgb(crate::theme::DANGER_BUTTON))
                                    .text_color(rgb(crate::theme::DANGER_TEXT)),
                                )
                            }),
                    ),
                );
            }
            container = container.child(list);
        }
        container
    }
}
