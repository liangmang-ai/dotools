//! Shared launcher controls with a stable accessibility role and test identifier.
use super::LauncherWindow;
use gpui::{
    ClickEvent, Context, InteractiveElement, KeyDownEvent, ParentElement,
    StatefulInteractiveElement, Styled, div, px, rgb,
};

pub(super) fn button(
    id: impl Into<String>,
    label: impl Into<gpui::SharedString>,
    cx: &Context<LauncherWindow>,
    on_click: impl Fn(&mut LauncherWindow, &mut Context<LauncherWindow>) + 'static,
) -> gpui::Stateful<gpui::Div> {
    let id = id.into();
    let label = label.into();
    let on_click = std::rc::Rc::new(on_click);
    let keyboard = on_click.clone();
    div()
        .id(id.clone())
        .tab_index(0)
        .focus_visible(|s| s.bg(rgb(0xffdc69)).text_color(rgb(0x142038)))
        .role(gpui::Role::Button)
        .aria_label(label.clone())
        .debug_selector(|| id)
        .flex_shrink_0()
        .rounded(px(5.))
        .px(px(9.))
        .py(px(5.))
        .bg(rgb(
            if label.as_ref() == crate::messages::delete()
                || label.as_ref() == crate::messages::confirm_delete()
            {
                crate::theme::DANGER_BUTTON
            } else {
                crate::theme::BUTTON
            },
        ))
        .text_color(rgb(crate::theme::ON_BUTTON))
        .text_xs()
        .cursor_pointer()
        .capture_key_down(cx.listener(move |view, event: &KeyDownEvent, window, cx| {
            if matches!(event.keystroke.key.as_str(), "enter" | "space")
                && !event.keystroke.modifiers.modified()
            {
                // Consume the key before GPUI queues a second click on key-up.
                window.prevent_default();
                cx.stop_propagation();
                if !event.is_held && !view.is_composing(cx) {
                    keyboard(view, cx);
                }
            }
        }))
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
