use super::*;

pub(super) fn search_subtitle(item: &SearchItem) -> String {
    if item.kind == ItemKind::Calculator {
        return "按回车复制计算结果".into();
    }
    if item.id.0 == "builtin:uuid" {
        return "生成 UUID · 按回车复制".into();
    }
    let subtitle = item
        .subtitle
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| {
            let path = item.source_hint.as_deref().unwrap_or_default();
            if path.chars().count() <= 44 {
                return path.to_owned();
            }
            // A long file name is already shown on the first line. Preserve
            // space for the parent folder that distinguishes identical names.
            let path = path
                .strip_suffix(&item.title)
                .filter(|p| p.ends_with(['/', '\\']))
                .unwrap_or(path);
            let len = path.chars().count();
            if len <= 44 {
                return path.to_owned();
            }
            let head = path.chars().take(12).collect::<String>();
            let tail = path.chars().skip(len - 31).collect::<String>();
            format!("{head}…{tail}")
        });
    if item.stale {
        if subtitle.is_empty() {
            "已失效".into()
        } else {
            format!("已失效 · {subtitle}")
        }
    } else {
        subtitle
    }
}

fn kind_badge(kind: ItemKind) -> &'static str {
    match kind {
        ItemKind::Application => "应用",
        ItemKind::File => "文件",
        ItemKind::Directory => "目录",
        ItemKind::Shortcut => "快捷",
        ItemKind::Workflow => "流程",
        ItemKind::Plugin => "插件",
        ItemKind::Calculator => "计算",
        ItemKind::BuiltinCommand => "命令",
        ItemKind::Clipboard => "剪贴板",
        ItemKind::Reminder => "提醒",
    }
}

impl LauncherWindow {
    /// Non-blocking item activation off GPUI UI thread (fixes P1-04).
    fn activate_item(&mut self, item: SearchItem, cx: &mut Context<Self>) {
        let id = item.id.clone();
        if !self.is_visible()
            || self.state.view != LauncherView::Search
            || self.queries.pending
            || !self.activating.insert(id.clone())
        {
            return;
        }
        // A late completion must not dismiss a new query or a reopened window.
        self.activation_epoch = self.activation_epoch.wrapping_add(1);
        let epoch = self.activation_epoch;
        let input = self.search_input.read(cx).text().to_string();
        let svc = self.service.clone();
        let title = item.title.clone();
        let kind = item.kind;
        self.state.status_message = Some(format!("正在执行 {title}…"));
        cx.notify();

        let (tx, rx) = tokio::sync::oneshot::channel();
        self.tokio.spawn(async move {
            let res = svc.activate_ui_item(&item, &input, false).await;
            let _ = tx.send(res);
        });
        cx.spawn(async move |this, cx| {
            let result = rx.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.activating.remove(&id);
                if this.activation_epoch != epoch {
                    return;
                }
                match result {
                    Ok(Ok(res)) => {
                        this.state.status_message =
                            Some(labels::activation(kind, &title, res.outcome, &res.message));
                        this.refresh_search(cx);
                        if res.outcome == dotools_protocol::ExecutionOutcome::Succeeded {
                            this.auto_hide(window, cx);
                        }
                    }
                    Err(_) => this.state.status_message = Some("执行任务已中断".into()),
                    Ok(Err(e)) => {
                        this.state.status_message =
                            Some(format!("执行失败: {}", labels::error(&e)));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn toggle_pin_selected(&mut self, cx: &mut Context<Self>) {
        let Some(item) = self.state.selected_item().cloned() else {
            return;
        };
        match self.service.set_item_pinned_ui(&item, !item.pinned) {
            Ok(()) => {
                self.refresh_search(cx);
                self.state.actions_panel_open = false;
                self.state.status_message = Some(if item.pinned {
                    format!("已取消置顶: {}", item.title)
                } else {
                    format!("已置顶: {}", item.title)
                });
            }
            Err(e) => {
                self.state.status_message = Some(format!("置顶操作失败: {}", labels::error(&e)))
            }
        }
        cx.notify();
    }

    fn remove_selected_history(&mut self, cx: &mut Context<Self>) {
        let Some(item) = self.state.selected_item().cloned() else {
            return;
        };
        match self.service.remove_history_ui(&item.id.0) {
            Ok(_) => {
                self.refresh_search(cx);
                self.state.actions_panel_open = false;
                self.state.status_message = Some(format!("已从最近历史移除: {}", item.title));
            }
            Err(e) => {
                self.state.status_message = Some(format!("移除历史失败: {}", labels::error(&e)))
            }
        }
        cx.notify();
    }

    pub(super) fn activate_visible_selection(&mut self, cx: &mut Context<Self>) {
        let Some(item) = self.state.selected_item().cloned() else {
            return;
        };
        // A manual scroll or a number shortcut may target a hidden row.
        // Reveal the whole selection before accepting an activation.
        let index = self.state.selected_index;
        let viewport = self.search_scroll.bounds();
        let visible = self
            .search_scroll
            .bounds_for_item(index)
            .is_some_and(|mut row| {
                row.origin += self.search_scroll.offset();
                row.top() >= viewport.top() && row.bottom() <= viewport.bottom()
            });
        self.search_scroll.scroll_to_item(index);
        if visible {
            self.activate_item(item, cx);
        } else {
            cx.notify();
        }
    }

    pub(super) fn render_search_body(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let mut list = controls::scroll("search-scroll")
            .role(gpui::Role::ListBox)
            .aria_label("搜索结果")
            .track_scroll(&self.search_scroll)
            .p(px(8.0))
            .gap(px(4.0));

        if self.state.items.is_empty() {
            list = list.child(
                div()
                    .p(px(24.0))
                    .text_sm()
                    .text_color(rgb(self.theme.secondary))
                    .child(if self.queries.pending {"正在搜索…"}else{"暂无匹配结果 — 试试输入应用名/拼音首字母、=1+2*3、uuid 或让 AI 通过 MCP 创建快捷指令。"}),
            );
        } else {
            for (idx, item) in self
                .state
                .items
                .iter()
                .take(MAX_VISIBLE_SEARCH_ITEMS)
                .enumerate()
            {
                let selected = idx == self.state.selected_index;
                let badge = kind_badge(item.kind);
                let item_clone = item.clone();
                let title_prefix = if item.pinned { "★ " } else { "" };
                list = list.child(
                    div()
                        .id(("search-row", idx))
                        .role(gpui::Role::ListBoxOption)
                        .aria_label(format!(
                            "{}{} · {badge}",
                            if item.pinned { "已置顶 " } else { "" },
                            single_line(&item.title)
                        ))
                        .aria_description(single_line(&search_subtitle(item)))
                        .aria_selected(selected)
                        .aria_position_in_set(idx + 1)
                        .aria_size_of_set(self.state.items.len().min(MAX_VISIBLE_SEARCH_ITEMS))
                        .debug_selector(|| format!("search-row-{idx}"))
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .justify_between()
                        .px(px(12.0))
                        .py(px(8.0))
                        .rounded(px(8.0))
                        .cursor_pointer()
                        .bg(if selected {
                            rgb(self.theme.selected)
                        } else {
                            rgb(self.theme.canvas)
                        })
                        .on_click(cx.listener(
                            move |this, event: &gpui::ClickEvent, _window, cx| {
                                if event.click_count() == 1 {
                                    this.activate_item(item_clone.clone(), cx);
                                }
                            },
                        ))
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .flex_1()
                                .min_w(px(0.))
                                .overflow_hidden()
                                .gap(px(2.0))
                                .child(
                                    div()
                                        .text_sm()
                                        .truncate()
                                        .text_color(rgb(if item.stale {
                                            self.theme.secondary
                                        } else {
                                            self.theme.primary
                                        }))
                                        .child(format!(
                                            "{title_prefix}{}",
                                            single_line(&item.title)
                                        )),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .truncate()
                                        .text_color(rgb(self.theme.secondary))
                                        .child(single_line(&search_subtitle(item))),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_shrink_0()
                                .items_center()
                                .flex_shrink_0()
                                .gap(px(6.0))
                                .child(
                                    div()
                                        .px(px(6.0))
                                        .py(px(2.0))
                                        .rounded(px(4.0))
                                        .bg(rgb(self.theme.chip))
                                        .text_xs()
                                        .text_color(rgb(if item.stale {
                                            self.theme.secondary
                                        } else {
                                            self.theme.accent
                                        }))
                                        .child(badge),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(rgb(self.theme.secondary))
                                        .child(labels::quick_key(&(idx + 1).to_string())),
                                ),
                        ),
                );
            }
        }

        let mut body = div().flex().flex_col().flex_1().min_h_0().child(list);
        // Keep the panel outside the scrolling region so it cannot cover the selection.
        if self.state.actions_panel_open
            && let Some(selected) = self.state.selected_item().cloned()
            && AppService::can_pin_item(selected.kind)
        {
            let pin_label = if selected.pinned {
                "取消置顶"
            } else {
                "置顶到顶部"
            };
            body = body.child(
                div()
                    .debug_selector(|| "search-actions".into())
                    .flex_shrink_0()
                    .mx(px(8.0))
                    .mb(px(4.0))
                    .mt(px(4.0))
                    .p(px(8.0))
                    .rounded(px(8.0))
                    .border_1()
                    .border_color(rgb(crate::theme::FOCUS_BORDER))
                    .bg(rgb(self.theme.panel))
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(self.theme.accent))
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .child(format!("操作面板 · {}", single_line(&selected.title))),
                    )
                    .child(
                        div()
                            .flex()
                            .gap(px(6.0))
                            .child(
                                div()
                                    .id("act-pin")
                                    .role(gpui::Role::Button)
                                    .aria_label(pin_label)
                                    .debug_selector(|| "act-pin".into())
                                    .px(px(8.0))
                                    .py(px(3.0))
                                    .rounded(px(4.0))
                                    .cursor_pointer()
                                    .bg(rgb(crate::theme::BLUE))
                                    .text_xs()
                                    .text_color(rgb(crate::theme::ON_BUTTON))
                                    .on_click(cx.listener(|this, _, _window, cx| {
                                        this.toggle_pin_selected(cx);
                                    }))
                                    .child(pin_label),
                            )
                            .child(
                                div()
                                    .id("act-rm-hist")
                                    .role(gpui::Role::Button)
                                    .aria_label("移出历史")
                                    .px(px(8.0))
                                    .py(px(3.0))
                                    .rounded(px(4.0))
                                    .cursor_pointer()
                                    .bg(rgb(crate::theme::DANGER_BUTTON))
                                    .text_xs()
                                    .text_color(rgb(crate::theme::DANGER_TEXT))
                                    .on_click(cx.listener(|this, _, _window, cx| {
                                        this.remove_selected_history(cx);
                                    }))
                                    .child("移出历史"),
                            ),
                    ),
            );
        }

        body
    }
}
