//! Actions shared by the keyboard panel and the pointer menu.
use super::{LauncherView, LauncherWindow, single_line};
use crate::{labels, state::is_pinnable_item};
use dotools_protocol::SearchItem;
use gpui::prelude::FluentBuilder;
use gpui::{
    Context, InteractiveElement, IntoElement, ParentElement, Point, StatefulInteractiveElement,
    Styled, div, px, rgb,
};

#[derive(Default, Clone, Copy, PartialEq, Eq)]
pub(super) enum ItemAction {
    #[default]
    TogglePin,
    RemoveRecent,
}

impl LauncherWindow {
    /// Toggles pin/unpin for an explicit item off the GPUI UI thread so SQLite busy waits
    /// and Tier-1 index rebuilds never stall keyboard/mouse input.
    /// Always permits unpinning legacy pinned items, while rejecting new pins of dynamic items (#95).
    pub(super) fn toggle_pin_item(&mut self, item: SearchItem, cx: &mut Context<Self>) {
        if !item.pinned && !is_pinnable_item(&item) {
            self.state.status_message = Some(crate::messages::cannot_pin().into());
            cx.notify();
            return;
        }
        if !self.pin_busy_ids.insert(item.id.clone()) {
            return;
        }
        let next_pinned = !item.pinned;
        let item_id = item.id.clone();
        let title = single_line(&item.title);
        let req_gen = self.view_generation;
        let svc = self.service.clone();
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move { svc.set_item_pinned_ui(&item, next_pinned) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.pin_busy_ids.remove(&item_id);
                if this.view_generation != req_gen || this.state.view != LauncherView::Search {
                    return;
                }
                match res {
                    Ok(()) => {
                        this.refresh_search(cx);
                        this.show_success(
                            if next_pinned {
                                crate::messages::pinned_home(title)
                            } else {
                                crate::messages::unpinned(title)
                            },
                            cx,
                        );
                    }
                    Err(e) => {
                        this.state.status_message =
                            Some(crate::messages::pin_error(labels::error(&e)));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn open_item_menu(
        &mut self,
        index: usize,
        position: Point<gpui::Pixels>,
        cx: &mut Context<Self>,
    ) {
        let Some(item) = self.state.items.get(index) else {
            return;
        };
        if self.queries.pending || (!item.pinned && !is_pinnable_item(item)) {
            return;
        }
        self.state.actions_panel_open = false;
        self.state.selected_index = index;
        self.state.locked_item_id = Some(item.id.clone());
        self.state.locked_home_pinned = self
            .is_home_grid_active(cx)
            .then(|| index >= self.visible_recent_count());
        self.item_action = ItemAction::default();
        self.item_menu = Some(position);
        cx.notify();
    }

    // A same-query refresh can reorder rows or change their pin state. Use
    // the current snapshot of the locked target. If it disappears, keep the
    // menu open until dismissed so Enter cannot launch its replacement.
    fn action_target(&self) -> Option<&SearchItem> {
        self.state.selected_item().filter(|item| {
            self.state.locked_item_id.as_ref() == Some(&item.id)
                && (item.pinned || is_pinnable_item(item))
        })
    }

    fn dismiss_actions(&mut self, cx: &mut Context<Self>) {
        self.item_menu = None;
        self.state.actions_panel_open = false;
        cx.notify();
    }

    /// Capture arrow keys before the search editor can move its caret.
    pub(super) fn on_item_action_key(
        &mut self,
        event: &gpui::KeyDownEvent,
        _: &mut gpui::Window,
        cx: &mut Context<Self>,
    ) {
        if self.search_input.read(cx).is_composing()
            || (event.keystroke.key == "tab" && event.keystroke.modifiers.control)
        {
            return;
        }
        match event.keystroke.key.as_str() {
            "tab" | "left" | "right" | "up" | "down" => {
                self.item_action = match self.item_action {
                    ItemAction::TogglePin => ItemAction::RemoveRecent,
                    ItemAction::RemoveRecent => ItemAction::TogglePin,
                };
            }
            "enter" => {
                if !event.is_held && !self.queries.pending {
                    self.perform_item_action(self.item_action, cx);
                }
            }
            _ => return,
        }
        cx.stop_propagation();
        cx.notify();
    }

    fn perform_item_action(&mut self, action: ItemAction, cx: &mut Context<Self>) {
        let target = self.action_target().cloned();
        self.dismiss_actions(cx);
        if let Some(item) = target {
            match action {
                ItemAction::TogglePin => self.toggle_pin_item(item, cx),
                ItemAction::RemoveRecent => self.remove_history_item(item, cx),
            }
        }
    }

    /// Keyboard actions and the pointer menu use identical targets and rules.
    fn item_actions(&self, vertical: bool, cx: &mut Context<Self>) -> gpui::AnyElement {
        let Some(item) = self.action_target() else {
            return div()
                .flex()
                .items_center()
                .gap(px(8.))
                .text_xs()
                .text_color(rgb(self.theme.primary))
                .child(crate::messages::stale())
                .child(super::controls::button(
                    "dismiss-unavailable-action",
                    crate::messages::dismiss(),
                    cx,
                    Self::dismiss_actions,
                ))
                .into_any_element();
        };
        let pin_label = if item.pinned {
            crate::messages::unpin()
        } else {
            crate::messages::pin()
        };
        let epoch = self.queries.ready_epoch();
        let action = |name: &'static str, label: &'static str, kind: ItemAction| {
            let target = item.id.clone();
            let selected = kind == self.item_action;
            div()
                .id(gpui::SharedString::from(format!("{name}:{}", item.id.0)))
                .role(gpui::Role::Button)
                .aria_label(label)
                .aria_selected(selected)
                .debug_selector(move || name.into())
                .border_2()
                .border_color(rgb(if selected {
                    self.theme.primary
                } else {
                    self.theme.panel
                }))
                .on_click(cx.listener(move |this, _, _, cx| {
                    if this.queries.accepts_click(epoch)
                        && (this.item_menu.is_some() || this.state.actions_panel_open)
                        && this.state.locked_item_id.as_ref() == Some(&target)
                    {
                        this.perform_item_action(kind, cx);
                    }
                }))
                .px(px(8.0))
                .py(px(3.0))
                .rounded(px(5.0))
                .cursor_pointer()
                .text_xs()
                .child(label)
        };
        div()
            .flex()
            .when(vertical, |buttons| buttons.flex_col())
            .flex_shrink_0()
            .gap(px(6.0))
            .child(
                action("act-pin", pin_label, ItemAction::TogglePin)
                    .bg(rgb(crate::theme::BLUE))
                    .text_color(rgb(crate::theme::ON_BUTTON)),
            )
            .child(
                action(
                    "act-rm-hist",
                    crate::messages::remove_recent(),
                    ItemAction::RemoveRecent,
                )
                .bg(rgb(crate::theme::DANGER_BUTTON))
                .text_color(rgb(crate::theme::DANGER_TEXT)),
            )
            .into_any_element()
    }

    pub(super) fn action_panel(&self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        self.state.actions_panel_open.then(|| {
            let title = self
                .action_target()
                .map(|item| crate::messages::actions(single_line(&item.title)))
                .unwrap_or_default();
            div()
                .id("search-actions")
                .debug_selector(|| "search-actions".into())
                .flex_shrink_0()
                .mx(px(10.0))
                .mb(px(6.0))
                .mt(px(4.0))
                .p(px(8.0))
                .rounded(px(8.0))
                .border_1()
                .border_color(rgb(crate::theme::FOCUS_BORDER))
                .bg(rgb(self.theme.panel))
                .flex()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_xs()
                        .text_color(rgb(self.theme.accent))
                        .child(title),
                )
                .child(self.item_actions(false, cx))
        })
    }

    pub(super) fn context_menu(&self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        self.item_menu.map(|position| {
            gpui::anchored()
                .position(position)
                .snap_to_window_with_margin(px(4.0))
                .child(
                    div()
                        .debug_selector(|| "item-context-menu".into())
                        .occlude()
                        .p(px(6.0))
                        .rounded(px(8.0))
                        .border_1()
                        .border_color(rgb(self.theme.border))
                        .bg(rgb(self.theme.panel))
                        .shadow_md()
                        .on_mouse_down_out(cx.listener(
                            |this, event: &gpui::MouseDownEvent, _, cx| {
                                this.item_menu = None;
                                if event.button == gpui::MouseButton::Left {
                                    cx.stop_propagation();
                                }
                                cx.notify();
                            },
                        ))
                        .child(self.item_actions(true, cx)),
                )
        })
    }
}
