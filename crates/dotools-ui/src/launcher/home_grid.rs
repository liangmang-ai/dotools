//! The heading and rows are direct scroll children so keyboard
//! navigation can scroll to the same row as the highlighted card.
use super::layout::{
    HOME_BOTTOM, HOME_COLUMN_GAP, HOME_HEADING, HOME_INSET, HOME_ROW_GAP, HOME_TOP,
};
use super::{LauncherView, LauncherWindow};
use crate::state::HOME_GRID_COLS;
use gpui::{
    AnyElement, Context, InteractiveElement, IntoElement, ParentElement,
    StatefulInteractiveElement, Styled, div, px, rgb,
};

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

    /// Reuse the last home snapshot when reopening before the next query completes.
    pub(super) fn sync_home_grid_items(&mut self) {
        self.state.set_results(self.home_recent.clone());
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
            .px(px(HOME_INSET))
            .pt(px(HOME_TOP))
            .pb(px(HOME_BOTTOM))
            .gap(px(HOME_ROW_GAP));

        if self.state.items.is_empty() {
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
                    .text_sm()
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
        } else {
            let duplicates = super::home_card::duplicate_titles(&self.state.items);
            scroll = scroll.child(
                div()
                    .flex_shrink_0()
                    .px(px(6.0))
                    .text_size(px(13.))
                    .line_height(px(HOME_HEADING))
                    .font_weight(gpui::FontWeight::MEDIUM)
                    .text_color(rgb(self.theme.secondary))
                    .child(crate::messages::recent()),
            );
            for (row, items) in self.state.items.chunks(HOME_GRID_COLS).enumerate() {
                let mut cells = div()
                    .flex()
                    .flex_shrink_0()
                    .items_start()
                    .gap(px(HOME_COLUMN_GAP));
                for (column, item) in items.iter().enumerate() {
                    cells = cells.child(self.render_grid_card(
                        item,
                        row * HOME_GRID_COLS + column,
                        duplicates.contains(item.title.as_str()),
                        cx,
                    ));
                }
                // Pad incomplete rows so the last few items keep the same column widths.
                for _ in items.len()..HOME_GRID_COLS {
                    cells = cells.child(div().flex_1().min_w_0().px(px(5.0)));
                }
                scroll = scroll.child(cells);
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
