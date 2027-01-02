use super::{LauncherView, LauncherWindow, Removal, approval_details, labels};
use gpui::{Context, KeyDownEvent, ScrollHandle, px};

const TABS: [LauncherView; 7] = [
    LauncherView::Search,
    LauncherView::Clipboard,
    LauncherView::Reminders,
    LauncherView::Approvals,
    LauncherView::Mcp,
    LauncherView::QuickShortcutForm,
    LauncherView::Diagnostics,
];

#[derive(Default)]
pub(super) struct ListNavigation {
    selected: Option<String>,
    pub(super) review: Option<String>,
    pub(super) reminders: ScrollHandle,
    pub(super) approvals: ScrollHandle,
}

impl ListNavigation {
    pub(super) fn clear(&mut self) {
        self.selected = None;
        self.review = None;
    }

    pub(super) fn is_selected(&self, id: &str) -> bool {
        self.selected.as_deref() == Some(id)
    }

    pub(super) fn color(&self, id: &str, normal: u32) -> u32 {
        if self.is_selected(id) {
            0x294a74
        } else {
            normal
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

    pub(super) fn copy_history_item(&mut self, id: &str, cx: &mut Context<Self>) {
        let Some(item) = self.clipboard_items.iter().find(|item| item.id == id) else {
            return;
        };
        self.state.status_message = Some(match &item.text_content {
            Some(text) => match self.service.copy_text_to_clipboard_ui(text) {
                Ok(()) => "已复制，请在目标应用手动粘贴".into(),
                Err(e) => format!("复制失败 · {}", labels::error(&e)),
            },
            None => "暂不支持复制图片".into(),
        });
        cx.notify();
    }

    /// Keep selection by ID across refreshes. No action is inferred from a row
    /// index if an update removes the selected request.
    pub(super) fn on_tab_key(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) {
        let key = event.keystroke.key.as_str();
        let mods = event.keystroke.modifiers;
        let view = self.state.view;
        if view == LauncherView::Reminders
            && let Some(editor) = self.reminder_editor.as_mut()
        {
            if key == "tab" {
                editor.step(mods.shift);
                self.restore_tab_input(cx);
                cx.notify();
            } else if key == "enter" && mods.control {
                self.save_reminder(cx);
            }
            return;
        }
        if key == "tab" {
            match view {
                LauncherView::QuickShortcutForm => {
                    let field = &mut self.state.shortcut_form.active_field;
                    *field = next_index(*field, 3, mods.shift);
                }
                LauncherView::Shortcuts if self.shortcuts.step_field(mods.shift) => {}
                _ => return,
            }
            self.restore_tab_input(cx);
            cx.notify();
            return;
        }
        if view == LauncherView::QuickShortcutForm && key == "enter" {
            self.submit_quick_shortcut(cx);
            return;
        }
        if view == LauncherView::Approvals
            && let Some(id) = self.navigation.review.clone()
        {
            if key == "enter" && mods.control {
                let approve = !mods.shift;
                if self
                    .approvals
                    .iter()
                    .any(|item| item.record.operation_id == id && (!approve || item.verified))
                {
                    self.decide_approval(id, approve, cx);
                }
            } else if matches!(key, "up" | "down" | "pageup" | "pagedown") {
                let handle = &self.navigation.approvals;
                let mut offset = handle.offset();
                let step = if key.starts_with("page") {
                    handle.bounds().size.height * 0.8
                } else {
                    px(40.)
                };
                offset.y += if matches!(key, "up" | "pageup") {
                    step
                } else {
                    -step
                };
                handle.set_offset(offset);
                cx.notify();
            }
            return;
        }
        if view == LauncherView::Clipboard && matches!(key, "pageup" | "pagedown") {
            let offset = if key == "pageup" {
                self.clipboard_offset
                    .saturating_sub(super::CLIPBOARD_PAGE_SIZE)
            } else {
                self.clipboard_offset + self.clipboard_items.len()
            };
            if offset != self.clipboard_offset && offset < self.clipboard_total {
                self.navigation.clear();
                let query = self.search_input.read(cx).text().to_owned();
                self.load_clipboard_page(Some(&query), offset);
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
            && !self.search_input.read(cx).text().trim().is_empty()
        {
            self.create_quick_reminder(cx);
            return;
        }
        let (ids, scroll): (Vec<&str>, _) = match view {
            LauncherView::Clipboard => (
                self.clipboard_items.iter().map(|r| r.id.as_str()).collect(),
                &self.clipboard_scroll,
            ),
            LauncherView::Reminders => (
                self.reminders.iter().map(|r| r.id.as_str()).collect(),
                &self.navigation.reminders,
            ),
            LauncherView::Approvals => (
                self.approvals
                    .iter()
                    .map(|r| r.record.operation_id.as_str())
                    .collect(),
                &self.navigation.approvals,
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
        if view == LauncherView::Approvals {
            scroll.scroll_to_top_of_item(index);
        } else {
            scroll.scroll_to_item(index);
        }
        if key == "enter" && current.is_some() {
            match view {
                LauncherView::Clipboard => self.copy_history_item(&id, cx),
                LauncherView::Reminders => {
                    let rem = &self.reminders[index];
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
                            title: approval_details::quote(&rem.title),
                            revision: rem.revision,
                        },
                        cx,
                    );
                }
                LauncherView::Approvals => {
                    self.navigation.review = Some(id);
                    self.navigation.approvals.scroll_to_top_of_item(0);
                }
                _ => {}
            }
        }
        cx.notify();
    }
}
