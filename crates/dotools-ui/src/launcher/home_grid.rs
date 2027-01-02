//! Home sections. Each heading and row is a direct scroll child so keyboard
//! navigation can scroll to the same row as the highlighted card.
use super::{LauncherView, LauncherWindow};
use crate::state::{HOME_GRID_COLS, HOME_RECENT_LIMIT};
use dotools_protocol::SearchItem;
use gpui::{
    AnyElement, Context, InteractiveElement, IntoElement, ParentElement,
    StatefulInteractiveElement, Styled, div, px, rgb,
};
use std::collections::HashSet;

impl LauncherWindow {
    /// Returns true when the launcher is displaying the empty-state home grid.
    /// Uses `committed_text()` so uncommitted IME preedit never splits Home cards from `state.items`.
    pub(super) fn is_home_grid_active(&self, cx: &Context<Self>) -> bool {
        if self.state.view != LauncherView::Search {
            return false;
        }
        if self.queries.pending {
            return self.queries.displayed_query.is_empty();
        }
        self.search_input.read(cx).committed_text().is_empty()
    }

    /// Number of currently visible items in the "最近使用" grid section.
    pub(super) fn visible_recent_count(&self) -> usize {
        self.home_recent.len().min(HOME_RECENT_LIMIT)
    }

    /// Populates `self.state.items` with the exact visible home grid items (`recent` + `pinned`)
    /// while preserving both section and item ID on selection lock.
    pub(super) fn sync_home_grid_items(&mut self) {
        let mut combined = Vec::new();
        let recent_take = self.visible_recent_count();
        combined.extend(self.home_recent.iter().take(recent_take).cloned());
        combined.extend(self.home_pinned.iter().cloned());
        self.state
            .set_results_with_home_split(combined, Some(recent_take));
    }

    fn home_rows(
        &self,
        items: &[SearchItem],
        offset: usize,
        duplicates: &HashSet<&str>,
        selector: &'static str,
        cx: &mut Context<Self>,
    ) -> Vec<gpui::Div> {
        items
            .chunks(HOME_GRID_COLS)
            .enumerate()
            .map(|(row, items)| {
                let mut cells = div().flex().flex_shrink_0().items_start().gap(px(6.0));
                for (column, item) in items.iter().enumerate() {
                    cells = cells.child(self.render_grid_card(
                        item,
                        offset + row * HOME_GRID_COLS + column,
                        duplicates.contains(item.title.as_str()),
                        selector,
                        cx,
                    ));
                }
                cells
            })
            .collect()
    }

    pub(super) fn render_home_grid(&self, cx: &mut Context<Self>) -> AnyElement {
        let mut scroll = div()
            .id("home-scroll")
            .role(gpui::Role::ListBox)
            .aria_label(crate::messages::home())
            .debug_selector(|| "home-scroll".into())
            .track_scroll(&self.home_scroll)
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .px(px(14.0))
            .py(px(10.0))
            .gap(px(6.0));

        let recent_count = self.visible_recent_count();
        let duplicates = super::home_card::duplicate_titles(&self.state.items);
        let has_recent = recent_count > 0;
        let has_pinned = !self.home_pinned.is_empty();

        if has_recent {
            scroll = scroll.child(
                div()
                    .flex_shrink_0()
                    .px(px(4.0))
                    .text_xs()
                    .text_color(rgb(self.theme.secondary))
                    .child(crate::messages::recent()),
            );

            scroll = scroll.children(self.home_rows(
                &self.home_recent[..recent_count],
                0,
                &duplicates,
                "home-recent-card",
                cx,
            ));
        }

        if has_pinned {
            scroll = scroll.child(
                div()
                    .mt(if has_recent { px(6.0) } else { px(0.0) })
                    .flex()
                    .flex_shrink_0()
                    .items_center()
                    .justify_between()
                    .px(px(4.0))
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(self.theme.secondary))
                            .child(crate::messages::pinned()),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(self.theme.secondary))
                            .child(format!("{}", self.home_pinned.len())),
                    ),
            );

            scroll = scroll.children(self.home_rows(
                &self.home_pinned,
                recent_count,
                &duplicates,
                "home-pinned-card",
                cx,
            ));
        }

        if !has_recent && !has_pinned {
            let hint = if self.queries.pending {
                crate::messages::loading_home()
            } else {
                crate::messages::empty_recent()
            };
            scroll = scroll.child(
                div()
                    .px(px(8.0))
                    .py(px(6.0))
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .text_xs()
                    .text_color(rgb(self.theme.secondary))
                    .child(hint)
                    .child(
                        super::controls::button(
                            "toggle-examples",
                            if self.examples_expanded {
                                crate::messages::hide_examples()
                            } else {
                                crate::messages::examples()
                            },
                            cx,
                            |this, cx| {
                                this.examples_expanded = !this.examples_expanded;
                                cx.notify();
                            },
                        )
                        .aria_expanded(self.examples_expanded),
                    ),
            );
            if self.examples_expanded {
                scroll = scroll.child(
                    div()
                        .debug_selector(|| "home-examples".into())
                        .text_xs()
                        .px(px(8.))
                        .child(crate::messages::home_tips()),
                );
            }
        }
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .child(scroll)
            .children(
                self.home_launch_targets()
                    .map(|(index, preview)| self.render_home_target(index, preview)),
            )
            .into_any_element()
    }
}
