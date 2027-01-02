use super::*;

impl LauncherWindow {
    pub(super) fn update_approval_badge(&self, cx: &App) {
        if let Some(shell) = cx.try_global::<crate::ShellGlobal>() {
            shell.0.update_approval_count(self.approvals.len());
        }
        if self.approvals.is_empty()
            || (self.is_visible() && self.state.view == LauncherView::Approvals)
        {
            cx.dismiss_system_notification(APPROVAL_NOTIFICATION_TAG)
                .detach();
        }
    }

    pub(super) fn on_approval_change(&mut self, cx: &mut Context<Self>) {
        if self.new_shortcut.is_none() {
            self.new_shortcut = self.service.take_new_shortcut_ui();
        }
        if self.new_shortcut.is_some() && self.state.view == LauncherView::Search {
            self.refresh_search(cx);
        }
        let previous: HashMap<_, _> = self
            .approvals
            .iter()
            .enumerate()
            .map(|(i, item)| (item.record.operation_id.clone(), i))
            .collect();
        self.refresh_approvals();
        self.update_approval_badge(cx);
        if self.is_visible() && self.state.view == LauncherView::Approvals {
            // New arrivals must not replace an existing item under the pointer.
            self.approvals.sort_by_key(|item| {
                previous
                    .get(&item.record.operation_id)
                    .copied()
                    .unwrap_or(usize::MAX)
            });
        } else if self
            .approvals
            .iter()
            .any(|item| !previous.contains_key(&item.record.operation_id))
        {
            cx.show_system_notification(gpui::SystemNotification {
                tag: APPROVAL_NOTIFICATION_TAG.into(),
                title: "DoTools · 新的审批申请".into(),
                body: "有操作等待审批，点击查看变更。".into(),
                actions: Vec::new(),
            });
        }
        cx.notify();
    }

    pub(super) fn refresh_approvals(&mut self) {
        match self.service.list_pending_approvals_ui() {
            Ok(list) => {
                self.approvals = list
                    .into_iter()
                    .map(|record| ApprovalDisplayItem::load(&self.service, record))
                    .collect();
            }
            Err(e) => {
                self.approvals.clear();
                self.state.status_message =
                    Some(format!("读取审批列表失败: {}", labels::error(&e)));
            }
        }
        if self.navigation.review.as_ref().is_some_and(|id| {
            !self
                .approvals
                .iter()
                .any(|item| &item.record.operation_id == id)
        }) {
            self.navigation.clear();
        }
    }

    pub(super) fn decide_approval(
        &mut self,
        operation_id: String,
        approve: bool,
        cx: &mut Context<Self>,
    ) {
        if self.approval_cooldown
            || !self
                .approvals
                .iter()
                .any(|item| item.record.operation_id == operation_id && (!approve || item.verified))
        {
            return;
        }
        match self.service.decide_approval_ui(&operation_id, approve) {
            Ok(rec) => {
                // A different operation can move under the pointer after refresh.
                // Some devices send separate single clicks for a double click.
                self.approval_cooldown = true;
                cx.spawn(async move |this, cx| {
                    cx.background_executor()
                        .timer(std::time::Duration::from_millis(500))
                        .await;
                    let _ = this.update(cx, |view, cx| {
                        view.approval_cooldown = false;
                        cx.notify();
                    });
                })
                .detach();
                // P0-06: Always report the authoritative returned OperationStatus (never claim Approved on Expired!)
                self.state.status_message = Some(match rec.status {
                    OperationStatus::Succeeded => format!("已批准并生效: {}", rec.operation_id),
                    OperationStatus::Rejected => format!("已拒绝变更: {}", rec.operation_id),
                    OperationStatus::Expired => {
                        format!("审批已过期，未能生效: {}", rec.operation_id)
                    }
                    OperationStatus::Cancelled => format!("审批已被取消: {}", rec.operation_id),
                    OperationStatus::PendingApproval => "等待审批".into(),
                    OperationStatus::Running => "正在执行".into(),
                    OperationStatus::Cancelling => "正在取消，等待执行结果".into(),
                    OperationStatus::HandoverRequired => "需要手动完成操作".into(),
                    OperationStatus::Failed => "操作失败，请查看诊断信息".into(),
                    OperationStatus::OutcomeUnknown => "结果未确认，请先检查执行状态再重试".into(),
                });
                self.refresh_approvals();
                self.refresh_search(cx);
            }
            Err(e) => {
                self.state.status_message = Some(format!("审批操作失败: {}", labels::error(&e)));
            }
        }
        cx.notify();
    }

    fn approval_button(
        &self,
        item: &ApprovalDisplayItem,
        idx: usize,
        approve: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let (kind, label, color) = if approve {
            ("accept", "批准", crate::theme::APPROVE)
        } else {
            ("reject", "拒绝", crate::theme::REJECT)
        };
        let operation_id = item.record.operation_id.clone();
        let button = div()
            .id(kind)
            .role(gpui::Role::Button)
            .aria_label(format!(
                "{label}第 {} 项 {}",
                idx + 1,
                single_line(&item.headline)
            ))
            .when(
                self.approval_cooldown || (approve && !item.verified),
                |btn| btn.aria_description("暂不可用"),
            )
            .debug_selector(|| format!("approval-{kind}-{idx}"))
            .px(px(10.0))
            .py(px(4.0))
            .rounded(px(6.0))
            .bg(rgb(color))
            .text_xs()
            .text_color(rgb(crate::theme::ON_BUTTON))
            .child(label);
        if self.approval_cooldown || (approve && !item.verified) {
            return button.opacity(0.45);
        }
        button.cursor_pointer().on_click(cx.listener(
            move |this, event: &gpui::ClickEvent, _window, cx| {
                if event.click_count() == 1 {
                    this.decide_approval(operation_id.clone(), approve, cx);
                }
            },
        ))
    }

    pub(super) fn render_approvals_body(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let mut container = controls::scroll("approval-scroll")
            .role(gpui::Role::List)
            .aria_label("待审批请求")
            .track_scroll(&self.navigation.approvals)
            .p(px(12.0))
            .gap(px(8.0));
        if self.approvals.is_empty() {
            container = container.child(
                div()
                    .p(px(20.0))
                    .text_sm()
                    .text_color(rgb(self.theme.secondary))
                    .child(
                        "暂无待审批的高危插件/删除变更（所有 AI 高危操作必须在此由用户本人确认）。",
                    ),
            );
        } else {
            for (idx, item) in self.approvals.iter().enumerate() {
                if self
                    .navigation
                    .review
                    .as_ref()
                    .is_some_and(|id| id != &item.record.operation_id)
                {
                    continue;
                }
                container = container.child(
                    div()
                        .id(format!("approval-{}", item.record.operation_id))
                        .role(gpui::Role::ListItem)
                        .aria_label(item.headline.clone())
                        .aria_description(format!(
                            "{} {}",
                            item.permissions_label, item.preview_summary
                        ))
                        .flex()
                        .flex_shrink_0()
                        .items_start()
                        .gap(px(10.0))
                        .p(px(10.0))
                        .rounded(px(8.0))
                        .bg(rgb(self
                            .navigation
                            .color(&item.record.operation_id, self.theme)))
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .flex_1()
                                .min_w_0()
                                .whitespace_normal()
                                .gap(px(2.0))
                                .child(
                                    div()
                                        .text_sm()
                                        .text_color(rgb(self.theme.warning))
                                        .child(item.headline.clone()),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(rgb(self.theme.danger))
                                        .child(item.permissions_label.clone()),
                                )
                                .child(
                                    div()
                                        .debug_selector(|| format!("approval-preview-{idx}"))
                                        .text_xs()
                                        .text_color(rgb(self.theme.secondary))
                                        .child(item.preview_summary.clone()),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_shrink_0()
                                .whitespace_nowrap()
                                .gap(px(6.0))
                                .child(self.approval_button(item, idx, true, cx))
                                .child(self.approval_button(item, idx, false, cx)),
                        ),
                );
            }
        }
        container
    }
}
