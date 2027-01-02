use super::{LauncherView, LauncherWindow, Removal, plugin_details};
use gpui::{Context, KeyDownEvent, ScrollHandle};

const TABS: [LauncherView; 5] = [
    LauncherView::Search,
    LauncherView::Clipboard,
    LauncherView::Reminders,
    LauncherView::QuickShortcutForm,
    LauncherView::Settings,
];

#[derive(Default)]
pub(super) struct ListNavigation {
    selected: Option<String>,
    pub(super) reminders: ScrollHandle,
}

impl ListNavigation {
    pub(super) fn clear(&mut self) {
        self.selected = None;
    }

    pub(super) fn select_clipboard(&mut self, id: &str) {
        self.selected = Some(id.to_owned());
    }

    pub(super) fn is_selected(&self, id: &str) -> bool {
        self.selected.as_deref() == Some(id)
    }

    pub(super) fn color(&self, id: &str, theme: crate::theme::Palette) -> u32 {
        if self.is_selected(id) {
            theme.highlight
        } else {
            theme.card
        }
    }
}

pub(super) fn next_index(index: usize, count: usize, backward: bool) -> usize {
    if backward {
        (index + count - 1) % count
    } else {
        (index + 1) % count
    }
}

impl LauncherWindow {
    pub(super) fn move_tab(&mut self, backward: bool, cx: &mut Context<Self>) {
        let view = if self.state.view == LauncherView::Shortcuts {
            LauncherView::QuickShortcutForm
        } else {
            self.state.view
        };
        let index = TABS.iter().position(|v| *v == view).unwrap_or_default();
        self.switch_view(TABS[next_index(index, TABS.len(), backward)], cx);
    }

    /// Keep selection by ID across refreshes. No action is inferred from a row
    /// index if an update removes the selected request.
    pub(super) fn on_tab_key(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) {
        let key = event.keystroke.key.as_str();
        let mods = event.keystroke.modifiers;
        let view = self.state.view;
        if key == "tab" {
            self.step_field(mods.shift, cx);
            return;
        }
        if view == LauncherView::Reminders && self.reminder_page.editor.is_some() {
            if key == "enter" {
                self.save_reminder(cx);
            }
            return;
        }
        if key == "enter" {
            match view {
                LauncherView::QuickShortcutForm => return self.submit_quick_shortcut(cx),
                LauncherView::Shortcuts => return self.preview_edit(cx),
                LauncherView::Settings => return self.submit_hotkey(cx),
                _ => {}
            }
        }
        // Previous rows are visual placeholders until this query settles.
        if view == LauncherView::Clipboard && self.queries.pending {
            return;
        }
        if view == LauncherView::Clipboard && matches!(key, "pageup" | "pagedown") {
            let offset = if key == "pageup" {
                self.clipboard_page
                    .offset
                    .saturating_sub(super::CLIPBOARD_PAGE_SIZE)
            } else {
                self.clipboard_page.offset + self.clipboard_page.items.len()
            };
            if offset != self.clipboard_page.offset && offset < self.clipboard_page.total {
                self.navigation.clear();
                self.load_clipboard_page(offset, cx);
                cx.notify();
            }
            return;
        }
        if !matches!(key, "up" | "down" | "enter") {
            return;
        }
        if view == LauncherView::Reminders
            && key == "enter"
            && self.navigation.selected.is_none()
            && self
                .tab_inputs
                .get(&view)
                .is_some_and(|draft| !draft.trim().is_empty())
        {
            self.create_quick_reminder(cx);
            return;
        }
        let (ids, scroll): (Vec<&str>, _) = match view {
            LauncherView::Clipboard => (
                self.clipboard_page
                    .items
                    .iter()
                    .map(|r| r.id.as_str())
                    .collect(),
                &self.clipboard_page.scroll,
            ),
            LauncherView::Reminders => (
                self.reminder_page
                    .items
                    .iter()
                    .map(|r| r.id.as_str())
                    .collect(),
                &self.navigation.reminders,
            ),
            _ => return,
        };
        if ids.is_empty() {
            return;
        }
        let current = ids.iter().position(|id| self.navigation.is_selected(id));
        let index = match (key, current) {
            ("enter", Some(i)) => i,
            ("up" | "down", Some(i)) => next_index(i, ids.len(), key == "up"),
            ("up", None) => ids.len() - 1,
            _ => 0,
        };
        let id = ids[index].to_owned();
        self.navigation.selected = Some(id.clone());
        scroll.scroll_to_item(index);
        if key == "enter" && current.is_some() {
            match view {
                LauncherView::Clipboard => self.copy_history_item(&id, cx),
                LauncherView::Reminders => {
                    let rem = &self.reminder_page.items[index];
                    if rem.status == super::ReminderDefinitionStatus::Completed {
                        return;
                    }
                    if mods.control {
                        self.open_reminder_editor(Some(&rem.clone()), cx);
                        return;
                    }
                    self.request_removal(
                        Removal::Reminder {
                            id,
                            title: plugin_details::quote(&rem.title),
                            revision: rem.revision,
                        },
                        cx,
                    );
                }
                _ => {}
            }
        }
        cx.notify();
    }
}
