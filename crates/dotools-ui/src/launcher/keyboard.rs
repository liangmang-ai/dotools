//! Keep native Tab focus on buttons across redraws without taking Tab away
//! from the search action panel or the dedicated inline editor field cycle.
use super::{LauncherView, LauncherWindow};
use gpui::{App, Context, FocusHandle, Focusable, KeyDownEvent, Modifiers, ScrollHandle, Window};
use std::cell::RefCell;

/// Track a non-tabbable parent for each row, so a button reached by Tab
/// also becomes visible even when the list was scrolled with the mouse.
#[derive(Default)]
pub(super) struct ButtonRows {
    pub(super) scroll: ScrollHandle,
    rows: RefCell<Vec<FocusHandle>>,
}

impl ButtonRows {
    pub(super) fn row(&self, index: usize, cx: &App) -> FocusHandle {
        let mut rows = self.rows.borrow_mut();
        if rows.len() <= index {
            rows.resize_with(index + 1, || cx.focus_handle());
        }
        rows[index].clone()
    }

    fn reveal(&self, window: &Window, cx: &App) {
        if let Some(index) = self
            .rows
            .borrow()
            .iter()
            .position(|row| row.contains_focused(window, cx))
        {
            if self
                .scroll
                .bounds_for_item(index)
                .is_some_and(|row| row.size.height > self.scroll.bounds().size.height)
            {
                self.scroll.scroll_to_top_of_item(index);
            } else {
                self.scroll.scroll_to_item(index);
            }
        }
    }
}

pub(super) const CONFIRM_KEYS: &str = if cfg!(target_os = "macos") {
    "⌘+Enter"
} else {
    "Ctrl+Enter"
};

pub(super) fn confirm_modifier(mods: Modifiers) -> bool {
    !mods.alt && !mods.shift && (mods.control || (cfg!(target_os = "macos") && mods.platform))
}

impl LauncherWindow {
    pub(super) fn reconcile_control_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self
            .button_focus
            .as_ref()
            .and_then(|focus| focus.upgrade())
            .is_some_and(|focus| focus.is_focused(window))
        {
            return;
        }
        self.button_focus = None;
        window.focus(&self.focus_handle(cx), cx);
    }

    pub(super) fn handle_control_navigation(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let key = event.keystroke.key.as_str();
        let mods = event.keystroke.modifiers;
        let view = self.state.view;
        if key == "enter"
            && confirm_modifier(mods)
            && self.pending_removal.is_none()
            && view == LauncherView::Shortcuts
            && self.shortcuts.reviewing()
        {
            self.confirm_change(cx);
            return true;
        }
        if key != "tab" || mods.control || mods.platform || mods.alt {
            return false;
        }
        if self.pending_removal.is_none()
            && !matches!(
                view,
                LauncherView::QuickShortcutForm | LauncherView::Settings | LauncherView::Reminders
            )
            && !(view == LauncherView::Shortcuts && !self.shortcuts.editing())
        {
            return false;
        }
        if mods.shift {
            window.focus_prev(cx);
        } else {
            window.focus_next(cx);
        }
        if let Some(index) = self
            .inline_fields
            .iter()
            .position(|field| field.input.focus_handle(cx).is_focused(window))
        {
            self.focus_field(index, cx);
        } else if self.search_input.focus_handle(cx).is_focused(window) {
            self.button_focus = None;
        } else {
            self.button_focus = window.focused(cx).map(|handle| handle.downgrade());
            if view == LauncherView::Shortcuts {
                self.shortcut_focus.reveal(window, cx);
            } else if view == LauncherView::Reminders {
                self.reminder_page.focus.reveal(window, cx);
            }
        }
        cx.notify();
        true
    }
}
