//! Standalone local file commands, with no context menu or pin state.
use super::{LauncherView, LauncherWindow, SearchItem, controls::button, labels};
use crate::messages as m;
use dotools_core::FileAction;
use dotools_protocol::ItemKind;
use gpui::{
    AnyElement, Context, FocusHandle, Focusable, InteractiveElement, IntoElement, KeyDownEvent,
    ParentElement, Styled, Window, div, px, rgb,
};

pub(super) struct FileControls {
    buttons: [FocusHandle; 3],
    target: Option<dotools_protocol::ItemId>,
    pub(super) collapsed: bool,
}

impl FileControls {
    pub(super) fn new(cx: &gpui::App) -> Self {
        Self {
            buttons: std::array::from_fn(|_| cx.focus_handle()),
            target: None,
            collapsed: false,
        }
    }
}

fn actions(kind: ItemKind) -> impl Iterator<Item = (FileAction, &'static str, &'static str)> {
    let _ = kind;
    [
        Some((FileAction::CopyPath, "c", m::copy_path())),
        Some((FileAction::Reveal, "r", m::reveal_file())),
        #[cfg(windows)]
        (kind == ItemKind::File).then(|| (FileAction::OpenWith, "o", m::choose_application())),
    ]
    .into_iter()
    .flatten()
}
impl LauncherWindow {
    pub(super) fn reconcile_file_focus(&mut self, window: &Window) {
        if self.file_controls.target.is_some() {
            if self.selected_file().map(|item| &item.id) != self.file_controls.target.as_ref() {
                self.button_focus = None;
            }
            if self.button_focus.is_none()
                || !self
                    .file_controls
                    .buttons
                    .iter()
                    .any(|f| f.is_focused(window))
            {
                self.file_controls.target = None;
            }
        }
    }

    pub(super) fn navigate_file_tools(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.is_home_grid_active(cx) {
            return false;
        }
        let Some(item) = self.selected_file() else {
            return false;
        };
        let key = event.keystroke.key.as_str();
        let mods = event.keystroke.modifiers;
        let count = actions(item.kind).count();
        let current = self.file_controls.buttons[..count]
            .iter()
            .position(|f| f.is_focused(window));
        if key == "escape" && current.is_some() {
            self.button_focus = None;
            self.file_controls.target = None;
            window.focus(&self.search_input.focus_handle(cx), cx);
            cx.notify();
            return true;
        }
        if !(key == "tab" && !mods.platform && !mods.control && !mods.alt
            || key == "k"
                && (mods == gpui::Modifiers::control()
                    || super::keyboard::quick_launch_modifier(mods))
                && !event.prefer_character_input)
        {
            return false;
        }
        let index = current
            .map(|idx| super::navigation::next_index(idx, count, mods.shift))
            .unwrap_or(if mods.shift { count - 1 } else { 0 });
        self.file_controls.target = Some(item.id.clone());
        let handle = &self.file_controls.buttons[index];
        self.button_focus = Some(handle.downgrade());
        window.focus(handle, cx);
        cx.notify();
        true
    }
    pub(super) fn selected_file(&self) -> Option<&SearchItem> {
        if self.state.view != LauncherView::Search
            || self.queries.pending
            || self.content.blocks_results()
            || self.content.path_paste()
        {
            return None;
        }
        self.state
            .selected_item()
            .filter(|i| matches!(i.kind, ItemKind::File | ItemKind::Directory))
    }
    pub(super) fn handle_file_key(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) -> bool {
        let mods = event.keystroke.modifiers;
        if !mods.alt
            || mods.control
            || mods.platform
            || mods.shift
            || event.prefer_character_input
            || event.is_held
        {
            return false;
        }
        let Some(item) = self.selected_file() else {
            return false;
        };
        let Some((action, _, _)) =
            actions(item.kind).find(|(_, key, _)| *key == event.keystroke.key)
        else {
            return false;
        };
        self.run_file_action(item.clone(), action, cx);
        true
    }
    pub(super) fn file_tools(&self, cx: &Context<Self>) -> Option<AnyElement> {
        let item = self.selected_file()?;
        let mut bar = div()
            .flex()
            .items_center()
            .flex_shrink_0()
            .gap(px(6.))
            .px(px(12.))
            .py(px(5.))
            .text_xs()
            .text_color(rgb(self.theme.secondary));
        let epoch = self.queries.ready_epoch();
        for (index, (action, key, label)) in actions(item.kind).enumerate() {
            let selected = item.id.clone();
            let text = format!("{} · Alt+{}", label, key.to_ascii_uppercase());
            bar = bar.child(
                button(format!("file-action-{key}"), text, cx, move |v, cx| {
                    if v.queries.accepts_click(epoch)
                        && let Some(row) = v.selected_file()
                        && selected == row.id
                    {
                        v.run_file_action(row.clone(), action, cx);
                    }
                })
                .track_focus(&self.file_controls.buttons[index]),
            );
        }
        let bar = bar.child(m::file_history_hint());
        if self.is_home_grid_active(cx) {
            return Some(bar.into_any_element());
        }
        let collapsed = self.file_controls.collapsed;
        let toggle = button(
            "toggle-file-hints",
            if collapsed {
                m::show_file_keys()
            } else {
                m::hide_file_keys()
            },
            cx,
            |this, cx| {
                this.file_controls.collapsed = !this.file_controls.collapsed;
                cx.notify();
            },
        );
        let hints = if self.file_controls.target.is_some() {
            m::file_tool_keys().to_owned()
        } else {
            m::file_input_keys(if cfg!(target_os = "macos") {
                "⌘"
            } else {
                "Ctrl"
            })
        };
        Some(
            div()
                .flex()
                .flex_col()
                .flex_shrink_0()
                .child(bar.child(toggle))
                .children((!collapsed).then(|| {
                    div()
                        .debug_selector(|| "file-key-hints".into())
                        .px(px(12.))
                        .h(px(24.))
                        .text_xs()
                        .text_color(rgb(self.theme.secondary))
                        .child(hints)
                }))
                .into_any_element(),
        )
    }
    pub(super) fn run_file_action(
        &mut self,
        item: SearchItem,
        action: FileAction,
        cx: &mut Context<Self>,
    ) {
        let service = self.service.clone();
        let epoch = self.activation_epoch;
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { service.file_action_ui(&item, action) })
                .await;
            let _ = this.update(cx, |view, cx| {
                if view.activation_epoch != epoch
                    || !view.is_visible()
                    || view.state.view != LauncherView::Search
                {
                    return;
                }
                match result {
                    Ok(()) => {
                        let message = if action == FileAction::CopyPath {
                            crate::messages::copied()
                        } else {
                            crate::messages::file_action_requested()
                        };
                        view.show_success(message.into(), cx);
                    }
                    Err(err) => {
                        view.state.status_message =
                            Some(crate::messages::run_error(labels::error(&err)));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }
}
