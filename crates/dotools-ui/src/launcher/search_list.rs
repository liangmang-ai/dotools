//! Search results and the fixed UI surrounding the scroll viewport.
use super::layout::{RESULT_GAP, RESULT_HEIGHT, RESULT_PADDING};
use super::search::{kind_badge, search_subtitle, search_title};
use super::{LauncherView, LauncherWindow, MAX_VISIBLE_SEARCH_ITEMS, single_line};
use dotools_core::builtins::CalculationError;
use dotools_protocol::{ItemKind, SearchItem};
use gpui::prelude::FluentBuilder;
use gpui::{
    AnyElement, Context, InteractiveElement, IntoElement, ParentElement,
    StatefulInteractiveElement, Styled, div, px, rgb,
};

impl LauncherWindow {
    pub(super) fn render_search_body(
        &self,
        window: &gpui::Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let scroll_content = if self.content.is_open() {
            self.catalog_panel(cx)
        } else if self.content.unsupported_paste() {
            div().flex_1().into_any_element()
        } else if self.is_home_grid_active(cx) {
            self.render_home_grid(cx)
        } else {
            let numbers = super::keyboard::quick_launch_modifier(window.modifiers())
                && !self.showing_previous_query(cx)
                && !self.is_composing(cx);
            self.render_result_list(numbers, cx)
        };
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .child(scroll_content)
            .children(self.file_tools(cx))
            .children(self.content_bar(cx))
            .children(self.state.status_message.as_ref().map(|message| {
                let success = self.feedback_is_success();
                div()
                    .id("search-feedback")
                    .role(if success {
                        gpui::Role::Status
                    } else {
                        gpui::Role::Alert
                    })
                    .aria_label(message.clone())
                    .debug_selector(|| "search-feedback".into())
                    .flex()
                    .items_start()
                    .gap(px(8.0))
                    .flex_shrink_0()
                    .px(px(14.0))
                    .py(px(4.0))
                    .text_xs()
                    .text_color(rgb(self.theme.primary))
                    .child(
                        div()
                            .id("feedback-scroll")
                            .min_w_0()
                            .flex_1()
                            .max_h(px(120.0))
                            .overflow_y_scroll()
                            .whitespace_normal()
                            .child(message.clone()),
                    )
                    .children((!success).then(|| {
                        div()
                            .id("dismiss-feedback")
                            .debug_selector(|| "dismiss-feedback".into())
                            .role(gpui::Role::Button)
                            .aria_label(crate::messages::dismiss())
                            .cursor_pointer()
                            .flex_shrink_0()
                            .text_color(rgb(self.theme.accent))
                            .child(crate::messages::dismiss())
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.state.status_message = None;
                                this.search_success = None;
                                cx.notify();
                            }))
                    }))
            }))
    }

    fn render_result_list(&self, numbers: bool, cx: &mut Context<Self>) -> AnyElement {
        let mut scroll = div()
            .id("search-scroll")
            .role(gpui::Role::ListBox)
            .aria_label(crate::messages::results())
            .debug_selector(|| "search-scroll".into())
            .track_scroll(&self.search_scroll)
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .px(px(12.0))
            .py(px(RESULT_PADDING))
            .gap(px(RESULT_GAP));

        if self.state.items.is_empty() {
            let hint = if self.queries.pending {
                crate::messages::searching()
            } else if self.content.path_paste() {
                crate::messages::content_file()
            } else if let Some(hint) = self.queries.direct_hint {
                use dotools_core::builtins::DirectHint;
                match hint {
                    DirectHint::Https => crate::messages::direct_https_hint(),
                    DirectHint::LocalDirectory => crate::messages::direct_folder_hint(),
                    DirectHint::Denied => crate::messages::folder_denied(),
                    DirectHint::Missing => crate::messages::folder_missing(),
                    DirectHint::Unsupported => crate::messages::settings_unavailable(),
                }
            } else if let Some(Err(issue)) = &self.queries.calculation {
                match issue {
                    CalculationError::Incomplete => crate::messages::calc_incomplete(),
                    CalculationError::Parentheses => crate::messages::calc_parentheses(),
                    CalculationError::DivisionByZero => crate::messages::calc_zero(),
                    CalculationError::Unsupported => crate::messages::calc_unsupported(),
                    CalculationError::Limit => crate::messages::calc_limit(),
                }
            } else {
                crate::messages::no_matches()
            };
            scroll = scroll.child(
                div()
                    .id("search-hint")
                    .role(gpui::Role::Status)
                    .aria_label(hint)
                    .p(px(20.0))
                    .text_sm()
                    .text_color(rgb(self.theme.secondary))
                    .child(hint),
            );
        } else {
            let visible = &self.state.items[..self.state.items.len().min(MAX_VISIBLE_SEARCH_ITEMS)];
            for (idx, item) in visible.iter().enumerate() {
                scroll = scroll.child(self.result_row(idx, item, visible.len(), numbers, cx));
            }
        }
        scroll.into_any_element()
    }

    fn result_text(&self, item: &SearchItem, subtitle: &str) -> gpui::Div {
        let mut text_col = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .overflow_hidden()
            .gap(px(1.0))
            .child(
                div()
                    .truncate()
                    .when(item.kind == ItemKind::File, |title| {
                        title.text_ellipsis_middle()
                    })
                    .text_size(px(16.))
                    .line_height(px(21.))
                    .text_color(rgb(if item.stale {
                        self.theme.secondary
                    } else {
                        self.theme.primary
                    }))
                    .child(single_line(&search_title(item))),
            );
        if !subtitle.is_empty() {
            text_col = text_col.child(
                div()
                    .truncate()
                    .when(
                        item.shortcut_label.as_ref().is_some_and(|l| l.sends_query),
                        |row| row.text_ellipsis_middle(),
                    )
                    .text_size(px(13.))
                    .line_height(px(18.))
                    .text_color(rgb(self.theme.secondary))
                    .child(subtitle.to_owned()),
            );
        }

        text_col
    }

    fn result_row(
        &self,
        idx: usize,
        item: &SearchItem,
        visible_total: usize,
        numbers: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let selected = idx == self.state.selected_index;
        let badge = kind_badge(item.kind);
        let item_clone = item.clone();
        let subtitle = single_line(&search_subtitle(item));
        let subtitle = if item.kind == dotools_protocol::ItemKind::Calculator
            && let Some(Ok(expr)) = &self.queries.calculation
        {
            format!("{} · {subtitle}", single_line(expr))
        } else {
            subtitle
        };

        let right_col = div()
            .flex_shrink_0()
            .text_size(px(13.))
            .text_color(rgb(self.theme.secondary))
            .flex()
            .items_center()
            .gap(px(8.))
            .when(numbers && idx < 9, |col| {
                col.child(
                    div()
                        .debug_selector(move || format!("result-number-{}", idx + 1))
                        .text_color(rgb(self.theme.accent))
                        .child((idx + 1).to_string()),
                )
            })
            .child(badge);

        let row_selector = format!("search-row-{idx}");
        let epoch = self.queries.ready_epoch();
        let hover_bg = rgb(if selected {
            self.theme.selected
        } else {
            self.theme.card
        });
        div()
            .id(gpui::SharedString::from(format!(
                "search-row:{}",
                item.id.0
            )))
            .role(gpui::Role::ListBoxOption)
            .aria_label(format!("{} · {badge}", single_line(&search_title(item))))
            .aria_description(subtitle.clone())
            .aria_selected(selected)
            .aria_position_in_set(idx + 1)
            .aria_size_of_set(visible_total)
            .debug_selector(move || row_selector.clone())
            .flex()
            .flex_shrink_0()
            .items_center()
            .justify_between()
            .gap(px(10.0))
            .pl(px(10.0))
            .pr(px(14.0))
            .h(px(RESULT_HEIGHT))
            .rounded(px(11.0))
            .cursor_pointer()
            .bg(rgb(if selected {
                self.theme.selected
            } else {
                self.theme.canvas
            }))
            .hover(move |s| s.bg(hover_bg))
            .on_click(
                cx.listener(move |this, event: &gpui::ClickEvent, _window, cx| {
                    if event.click_count() == 1 && this.queries.accepts_click(epoch) {
                        if super::search::requires_enter(&item_clone) {
                            this.state.quick_select(idx + 1);
                            this.state.status_message =
                                Some(crate::messages::check_destination().into());
                            cx.notify();
                        } else {
                            this.activate_item(item_clone.clone(), cx);
                        }
                    }
                }),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .flex_1()
                    .min_w_0()
                    .gap(px(13.0))
                    .child(self.render_item_icon(item, 38.0, 9.0))
                    .child(self.result_text(item, &subtitle)),
            )
            .child(right_col)
    }

    pub(super) fn feedback_is_success(&self) -> bool {
        self.search_success
            .as_ref()
            .is_some_and(|(shown, _)| self.state.status_message.as_ref() == Some(shown))
    }

    /// Only positive confirmations expire. A new query, dismissal or newer
    /// result must not let an old confirmation timer remove a handover.
    pub(super) fn show_success(&mut self, message: String, cx: &mut Context<Self>) {
        self.state.status_message = Some(message.clone());
        if !self.is_visible() || self.state.view != LauncherView::Search {
            return;
        }
        let timer = cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_secs(4))
                .await;
            let _ = this.update(cx, |this, cx| {
                if let Some((shown, _)) = this.search_success.take()
                    && this.state.status_message.as_ref() == Some(&shown)
                {
                    this.state.status_message = None;
                    cx.notify();
                }
            });
        });
        self.search_success = Some((message, timer));
    }
}
