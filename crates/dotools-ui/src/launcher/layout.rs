//! Window sizing and scroll coordinates must match the rendered results.
use super::{LauncherView, LauncherWindow};
use crate::position::MAX_HEIGHT;
use crate::state::HOME_GRID_COLS;
use gpui::{Context, Point};

// Keep rendering and adaptive sizing in lockstep, including rows with subtitles.
pub(super) const RESULT_HEIGHT: f32 = 40.0;
pub(super) const RESULT_GAP: f32 = 2.0;
pub(super) const RESULT_PADDING: f32 = 6.0;

impl LauncherWindow {
    /// Computes the direct-child index inside `home-scroll` for the grid row containing `index`.
    pub(super) fn home_scroll_row_for_index(&self, index: usize) -> usize {
        let recent_count = self.visible_recent_count();
        let recent_rows = if recent_count > 0 {
            recent_count.div_ceil(HOME_GRID_COLS)
        } else {
            0
        };
        if recent_count > 0 && index < recent_count {
            1 + (index / HOME_GRID_COLS)
        } else {
            let pinned_offset = index.saturating_sub(recent_count);
            let recent_children = if recent_count > 0 { 1 + recent_rows } else { 0 };
            recent_children + 1 + (pinned_offset / HOME_GRID_COLS)
        }
    }

    /// Scrolls the active list or home grid so the keyboard-selected item stays visible.
    pub(super) fn reveal_selected_item(&self, cx: &Context<Self>) {
        self.home_target_scroll.set_offset(Point::default());
        if self.state.items.is_empty() {
            return;
        }
        let sel = self.state.selected_index.min(self.state.items.len() - 1);
        if self.is_home_grid_active(cx) {
            let child_ix = self.home_scroll_row_for_index(sel);
            self.home_scroll.scroll_to_item(child_ix);
        } else {
            self.search_scroll.scroll_to_item(sel);
        }
    }

    pub(super) fn reset_scroll_positions(&self) {
        self.home_scroll.set_offset(Point::default());
        self.search_scroll.set_offset(Point::default());
    }

    /// Computes adaptive window height based on the active view and visible content.
    /// Capped at 480px so the floating launcher stays compact and fits cleanly on small displays.
    pub(super) fn desired_window_height(&self, query_empty: bool) -> f32 {
        if self.state.view != LauncherView::Search || self.pending_removal.is_some() {
            return MAX_HEIGHT;
        }
        // Retain the previous frame's geometry while its results are still visible.
        if self.queries.pending {
            return self.last_applied_height;
        }
        let chrome: f32 = 58.0
            + if self.nav_menu_open { 40.0 } else { 0.0 }
            + if self.new_shortcut.is_some() {
                34.0
            } else {
                0.0
            }
            + if self.state.actions_panel_open {
                46.0
            } else {
                0.0
            }
            + match self.state.status_message.as_deref() {
                Some(text) if text.contains('\n') || text.chars().count() > 42 => 128.0,
                Some(_) => 28.0,
                None => 0.0,
            };

        if query_empty {
            let recent_count = self.visible_recent_count();
            let pinned_count = self.home_pinned.len();
            if recent_count == 0 && pinned_count == 0 {
                return (chrome + if self.examples_expanded { 108.0 } else { 58.0 })
                    .clamp(148.0, MAX_HEIGHT);
            }
            let mut body =
                16.0 + self.home_launch_targets().count() as f32 * super::home_card::TARGET_HEIGHT;
            if recent_count > 0 {
                let rows = recent_count.div_ceil(HOME_GRID_COLS).max(1) as f32;
                body += 24.0 + rows * 92.0;
            }
            if pinned_count > 0 {
                let rows = pinned_count.div_ceil(HOME_GRID_COLS).max(1) as f32;
                body += 24.0 + rows * 92.0;
            }
            if recent_count > 0 && pinned_count > 0 {
                body += 10.0;
            }
            (chrome + body).clamp(180.0, MAX_HEIGHT)
        } else {
            let rows = self.state.items.len().min(super::MAX_VISIBLE_SEARCH_ITEMS);
            let body = if rows == 0 {
                68.0
            } else {
                2.0 * RESULT_PADDING + rows as f32 * RESULT_HEIGHT + (rows - 1) as f32 * RESULT_GAP
            };
            (chrome + body).clamp(160.0, MAX_HEIGHT)
        }
    }
}
