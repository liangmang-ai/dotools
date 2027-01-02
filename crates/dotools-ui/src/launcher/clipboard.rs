use super::*;

pub(super) struct ClipboardPage {
    pub(super) scroll: gpui::ScrollHandle,
    pub(super) items: Vec<ClipboardPreview>,
    pub(super) enabled: bool,
    pub(super) offset: usize,
    pub(super) total: usize,
}

impl ClipboardPage {
    pub(super) fn new(enabled: bool) -> Self {
        Self {
            scroll: gpui::ScrollHandle::new(),
            items: Vec::new(),
            enabled,
            offset: 0,
            total: 0,
        }
    }
}

impl LauncherWindow {
    fn toggle_clipboard_enabled(&mut self, cx: &mut Context<Self>) {
        let mut policy = self.service.clipboard_policy();
        policy.enabled = !policy.enabled;
        match self.service.set_clipboard_policy(policy.clone()) {
            Ok(()) => {
                self.clipboard_page.enabled = policy.enabled;
                self.state.status_message = Some(if policy.enabled {
                    "剪贴板历史已启用（本地存储，OS 账号隔离，自动跳过敏感密码标记）".into()
                } else {
                    "剪贴板历史已暂停采集".into()
                });
            }
            Err(e) => {
                self.state.status_message =
                    Some(format!("更新剪贴板策略失败: {}", labels::error(&e)));
            }
        }
        self.refresh_clipboard(cx);
        cx.notify();
    }

    pub(super) fn render_clipboard_body(&self, cx: &mut Context<Self>) -> impl IntoElement {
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
                .child(
                    div()
                        .text_xs()
                        .text_color(rgb(self.theme.secondary))
                        .flex_1()
                        .min_w_0()
                        .child(if self.clipboard_page.enabled {
                            "剪贴板历史已启用。点击记录复制，再到目标应用手动粘贴。"
                        } else {
                            "剪贴板历史默认关闭（保护隐私），点击右侧按钮显式开启"
                        }),
                )
                .child(
                    div()
                        .flex()
                        .gap(px(6.0))
                        .flex_shrink_0()
                        .child(
                            div()
                                .id("cb-clear")
                                .role(gpui::Role::Button)
                                .aria_label("清空非置顶")
                                .debug_selector(|| "cb-clear".into())
                                .px(px(8.0))
                                .py(px(4.0))
                                .rounded(px(6.0))
                                .cursor_pointer()
                                .bg(rgb(crate::theme::DANGER_BUTTON))
                                .text_xs()
                                .text_color(rgb(crate::theme::DANGER_TEXT))
                                .on_click(cx.listener(|this, _, _window, cx| {
                                    this.request_removal(Removal::UnpinnedClipboard, cx);
                                }))
                                .child("清空非置顶"),
                        )
                        .child(
                            div()
                                .id("cb-toggle")
                                .role(gpui::Role::Button)
                                .aria_label(if self.clipboard_page.enabled {
                                    "暂停采集"
                                } else {
                                    "启用剪贴板历史"
                                })
                                .debug_selector(|| "cb-toggle".into())
                                .px(px(10.0))
                                .py(px(4.0))
                                .rounded(px(6.0))
                                .cursor_pointer()
                                .bg(if self.clipboard_page.enabled {
                                    rgb(crate::theme::NEUTRAL_BUTTON)
                                } else {
                                    rgb(crate::theme::BLUE)
                                })
                                .text_xs()
                                .text_color(rgb(crate::theme::ON_BUTTON))
                                .on_click(cx.listener(|this, _, _window, cx| {
                                    this.toggle_clipboard_enabled(cx);
                                }))
                                .child(if self.clipboard_page.enabled {
                                    "暂停采集"
                                } else {
                                    "启用剪贴板历史"
                                }),
                        ),
                ),
        );

        let start = self.clipboard_page.offset;
        let end = start + self.clipboard_page.items.len();
        let mut pager = div()
            .flex()
            .items_center()
            .flex_shrink_0()
            .gap(px(12.0))
            .text_xs()
            .text_color(rgb(self.theme.secondary))
            .child(if self.queries.pending {
                "正在筛选…".to_owned()
            } else if self.clipboard_page.total == 0 {
                "暂无记录".to_owned()
            } else {
                format!(
                    "第 {}–{} 条，共 {} 条",
                    start + 1,
                    end,
                    self.clipboard_page.total
                )
            });
        for (id, label, offset, enabled) in [
            (
                "clipboard-prev",
                "上一页",
                start.saturating_sub(CLIPBOARD_PAGE_SIZE),
                start > 0 && !self.queries.pending,
            ),
            (
                "clipboard-next",
                "下一页",
                end,
                end < self.clipboard_page.total,
            ),
        ] {
            if enabled {
                pager = pager.child(
                    div()
                        .id(id)
                        .role(gpui::Role::Button)
                        .aria_label(label)
                        .debug_selector(|| id.into())
                        .cursor_pointer()
                        .text_color(rgb(self.theme.accent))
                        .child(label)
                        .on_click(cx.listener(move |view, _, _, cx| {
                            view.load_clipboard_page(offset, cx);
                            cx.notify();
                        })),
                );
            }
        }
        container = container.child(pager);
        let mut list =
            controls::scroll("clipboard-scroll").track_scroll(&self.clipboard_page.scroll);
        for (idx, entry) in self.clipboard_page.items.iter().enumerate() {
            let preview = entry
                .preview
                .as_deref()
                .unwrap_or("[图片条目]")
                .chars()
                .take(128)
                .map(|c| if c.is_whitespace() { ' ' } else { c })
                .collect::<String>();
            let deletion_id = entry.id.clone();
            let deletion_preview = preview.clone();
            let copy_id = entry.id.clone();
            let entry_id = entry.id.clone();
            let next_pinned = !entry.pinned;
            list = list.child(
                div()
                    .id(("cb-item", idx))
                    .flex_shrink_0()
                    .debug_selector(|| format!("clipboard-row-{idx}"))
                    .flex()
                    .items_center()
                    .justify_between()
                    .px(px(10.0))
                    .py(px(7.0))
                    .rounded(px(6.0))
                    .bg(rgb(self.navigation.color(&entry.id, self.theme)))
                    .child(
                        div()
                            .id(("cb-copy", idx))
                            .role(gpui::Role::Button)
                            .aria_label(format!("复制第 {} 条 {preview}", idx + 1))
                            .min_w_0()
                            .truncate()
                            .debug_selector(|| format!("cb-copy-{idx}"))
                            .flex_1()
                            .cursor_pointer()
                            .text_sm()
                            .text_color(rgb(self.theme.primary))
                            .on_click(cx.listener(move |this, _, _window, cx| {
                                this.copy_history_item(&copy_id, cx);
                            }))
                            .child(preview),
                    )
                    .child(
                        div()
                            .id(("cb-pin", idx))
                            .role(gpui::Role::Button)
                            .aria_label(format!(
                                "{}第 {} 条",
                                if entry.pinned {
                                    "取消置顶"
                                } else {
                                    "置顶"
                                },
                                idx + 1
                            ))
                            .debug_selector(|| format!("cb-pin-{idx}"))
                            .flex_shrink_0()
                            .px(px(6.0))
                            .py(px(2.0))
                            .rounded(px(4.0))
                            .cursor_pointer()
                            .bg(rgb(self.theme.chip))
                            .text_xs()
                            .text_color(if entry.pinned {
                                rgb(self.theme.warning)
                            } else {
                                rgb(self.theme.secondary)
                            })
                            .on_click(cx.listener(move |this, _, _window, cx| {
                                if let Err(error) =
                                    this.service.set_clipboard_pinned_ui(&entry_id, next_pinned)
                                {
                                    this.state.status_message =
                                        Some(removals::failure("置顶操作", error));
                                }
                                this.refresh_clipboard(cx);
                                cx.notify();
                            }))
                            .child(if entry.pinned {
                                "★ 已置顶"
                            } else {
                                "置顶"
                            }),
                    )
                    .child(controls::button(
                        format!("cb-delete-{idx}"),
                        "删除",
                        cx,
                        move |this, cx| {
                            this.request_removal(
                                Removal::Clipboard {
                                    id: deletion_id.clone(),
                                    preview: deletion_preview.clone(),
                                },
                                cx,
                            );
                        },
                    )),
            );
        }
        container.child(list)
    }
}
