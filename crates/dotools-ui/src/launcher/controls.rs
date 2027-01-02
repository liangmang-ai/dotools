//! Shared launcher controls with a stable accessibility role and test identifier.
use super::LauncherWindow;
use gpui::{
    ClickEvent, Context, InteractiveElement, ParentElement, StatefulInteractiveElement, Styled,
    div, px, rgb,
};

pub(super) fn button(
    id: impl Into<String>,
    label: &'static str,
    cx: &Context<LauncherWindow>,
    on_click: impl Fn(&mut LauncherWindow, &mut Context<LauncherWindow>) + 'static,
) -> gpui::Stateful<gpui::Div> {
    let id = id.into();
    div()
        .id(id.clone())
        .role(gpui::Role::Button)
        .aria_label(label)
        .debug_selector(|| id)
        .flex_shrink_0()
        .rounded(px(5.))
        .px(px(9.))
        .py(px(5.))
        .bg(rgb(
            if label == crate::messages::delete() || label == crate::messages::confirm_delete() {
                crate::theme::DANGER_BUTTON
            } else {
                crate::theme::BUTTON
            },
        ))
        .text_color(rgb(crate::theme::ON_BUTTON))
        .text_xs()
        .cursor_pointer()
        .on_click(cx.listener(move |view, event: &ClickEvent, _, cx| {
            if event.click_count() == 1 {
                on_click(view, cx);
            }
        }))
        .child(label)
}

pub(super) fn scroll(id: &'static str) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .debug_selector(|| id.into())
        .flex()
        .flex_col()
        .gap(px(6.))
        .flex_1()
        .min_h_0()
        .overflow_y_scroll()
}
