//! Window sizing and scroll coordinates must match the rendered results.
use super::{LauncherView, LauncherWindow};
use crate::position::MAX_HEIGHT;
use crate::state::HOME_GRID_COLS;
use gpui::{Context, Point};

// Keep rendering and adaptive sizing in lockstep, including rows with subtitles.
pub(super) const TOP_BAR_HEIGHT: f32 = 68.0;
pub(super) const NAV_HEIGHT: f32 = 44.0;
pub(super) const HOME_INSET: f32 = 16.0;
pub(super) const HOME_TOP: f32 = 14.0;
pub(super) const HOME_BOTTOM: f32 = 16.0;
pub(super) const HOME_HEADING: f32 = 20.0;
pub(super) const HOME_CARD_HEIGHT: f32 = 98.0;
pub(super) const HOME_COLUMN_GAP: f32 = 4.0;
pub(super) const HOME_ROW_GAP: f32 = 8.0;
pub(super) const RESULT_HEIGHT: f32 = 56.0;
pub(super) const RESULT_GAP: f32 = 3.0;
pub(super) const RESULT_PADDING: f32 = 10.0;

impl LauncherWindow {
    /// The heading is the first direct child of the scroll view.
    pub(super) fn home_scroll_row_for_index(index: usize) -> usize {
        1 + index / HOME_GRID_COLS
    }

    /// Scrolls the active list or home grid so the keyboard-selected item stays visible.
    pub(super) fn reveal_selected_item(&self, cx: &Context<Self>) {
        self.home_target_scroll.set_offset(Point::default());
        if self.state.items.is_empty() {
            return;
        }
        let sel = self.state.selected_index.min(self.state.items.len() - 1);
        if self.is_home_grid_active(cx) {
            let child_ix = Self::home_scroll_row_for_index(sel);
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
    pub(super) fn desired_window_height(&self, query_empty: bool) -> f32 {
        if self.state.view == LauncherView::QuickShortcutForm
            && self.state.status_message.is_none()
            && self.new_shortcut.is_none()
        {
            return 460.;
        }
        if self.content.is_open()
            || self.state.view != LauncherView::Search
            || self.pending_removal.is_some()
        {
            return crate::PANEL_HEIGHT;
        }
        // Retain the previous frame's geometry while its results are still visible.
        if self.queries.pending {
            return self.last_applied_height;
        }
        let chrome = TOP_BAR_HEIGHT
            + if self.selected_file().is_some() {
                if query_empty || self.file_controls.collapsed {
                    42.
                } else {
                    66.
                }
            } else {
                0.
            }
            + if query_empty {
                0.
            } else {
                self.state
                    .selected_item()
                    .and_then(super::search::template_targets)
                    .map_or(0., super::search_list::template_height)
            }
            + if self.has_content_bar() { 42.0 } else { 0.0 }
            + 2.0
            + if self.nav_menu_open { NAV_HEIGHT } else { 0.0 }
            + if self.new_shortcut.is_some() {
                34.0
            } else {
                0.0
            }
            + match self.state.status_message.as_deref() {
                Some(text) if text.contains('\n') || text.chars().count() > 42 => 128.0,
                Some(_) => 28.0,
                None => 0.0,
            };

        let body = if self.content.unsupported_paste() {
            8.
        } else if query_empty {
            let rows = self.home_recent.len().div_ceil(HOME_GRID_COLS);
            if rows == 0 {
                if self.examples_expanded { 128.0 } else { 78.0 }
            } else {
                HOME_TOP
                    + HOME_BOTTOM
                    + HOME_HEADING
                    + rows as f32 * (HOME_CARD_HEIGHT + HOME_ROW_GAP)
                    + self.home_launch_targets().count() as f32 * super::home_card::TARGET_HEIGHT
            }
        } else {
            let rows = self.state.items.len().min(super::MAX_VISIBLE_SEARCH_ITEMS);
            if rows == 0 {
                68.0
            } else {
                2.0 * RESULT_PADDING + rows as f32 * RESULT_HEIGHT + (rows - 1) as f32 * RESULT_GAP
            }
        };
        (chrome + body).min(MAX_HEIGHT)
    }
}
