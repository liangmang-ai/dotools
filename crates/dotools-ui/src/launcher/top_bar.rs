//! Search field, navigation drawer and launcher preferences.
use super::{LauncherView, LauncherWindow};
use crate::labels;
use gpui::{
    Context, InteractiveElement, IntoElement, ParentElement, StatefulInteractiveElement, Styled,
    div, px, rgb,
};

impl LauncherWindow {
    #[cfg(test)]
    pub(super) fn cycle_theme_mode(&mut self, cx: &mut Context<Self>) {
        self.theme_mode = self.theme_mode.next();
        self.flush_theme_pref(cx);
        cx.notify();
    }

    /// Serializes and coalesces `theme_mode` SQLite writes so rapid cycling can never commit out
    /// of order; at most one write is in flight and always converges to latest state.
    pub(super) fn flush_theme_pref(&mut self, cx: &mut Context<Self>) {
        if self.theme_pref_writing {
            return;
        }
        self.theme_pref_writing = true;
        let mode = self.theme_mode;
        let mode_str = mode.as_str();
        let req_gen = self.view_generation;
        let svc = self.service.clone();
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move { svc.set_launcher_theme_mode_ui(mode_str) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.theme_pref_writing = false;
                if this.theme_mode != mode {
                    this.flush_theme_pref(cx);
                } else if let Err(e) = res
                    && this.view_generation == req_gen
                {
                    this.state.status_message =
                        Some(crate::messages::theme_error(labels::error(&e)));
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub(super) fn render_top_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let is_light = self.theme_mode.is_light(self.window_appearance);
        let safe_badge = self.service.safe_mode().then(|| {
            div()
                .px(px(7.0))
                .py(px(2.0))
                .rounded(px(4.0))
                .bg(rgb(crate::theme::SAFE_MODE))
                .text_xs()
                .text_color(rgb(crate::theme::ON_WARNING))
                .child(crate::messages::safe_mode())
        });

        let drag_grip = div()
            .px(px(4.0))
            .py(px(4.0))
            .flex_shrink_0()
            .rounded(px(4.0))
            .text_xs()
            .text_color(rgb(self.theme.secondary))
            .window_control_area(gpui::WindowControlArea::Drag)
            .cursor(gpui::CursorStyle::OpenHand)
            .on_mouse_down(gpui::MouseButton::Left, |_, window, _| {
                window.start_window_move()
            })
            .child("⋮⋮");

        let menu_btn = div()
            .id("nav-menu-toggle")
            .role(gpui::Role::Button)
            .aria_label(crate::messages::nav_menu())
            .debug_selector(|| "nav-menu-toggle".into())
            .flex_shrink_0()
            .flex()
            .items_center()
            .gap(px(5.0))
            .px(px(8.0))
            .py(px(5.0))
            .rounded(px(16.0))
            .cursor_pointer()
            .bg(rgb(if self.nav_menu_open {
                crate::theme::BLUE
            } else if is_light {
                0x111827
            } else {
                crate::theme::BLUE
            }))
            .text_xs()
            .text_color(rgb(crate::theme::ON_BUTTON))
            .on_click(cx.listener(|this, _, _, cx| {
                this.nav_menu_open = !this.nav_menu_open;
                cx.notify();
            }))
            .child(format!("{} · Ctrl+Tab", crate::messages::functions()));

        div()
            .flex()
            .items_center()
            .gap(px(6.0))
            .px(px(12.0))
            .py(px(9.0))
            .border_b_1()
            .border_color(rgb(self.theme.border))
            .child(drag_grip)
            .child(if self.shows_search_input() {
                self.search_input.clone().into_any_element()
            } else {
                div().flex_1().h(px(34.)).into_any_element()
            })
            .children(safe_badge)
            .child(menu_btn)
    }

    /// Compact collapsible navigation & preference strip (hidden on default clean Search home,
    /// opened via top-right `DT` menu button or automatically shown inside sub-views).
    pub(super) fn render_nav_drawer(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let tab = |id: &'static str, label: String, view: LauncherView, active: bool| {
            div()
                .id(id)
                .role(gpui::Role::Tab)
                .aria_label(label.clone())
                .aria_selected(active)
                .debug_selector(|| id.into())
                .px(px(9.0))
                .py(px(4.0))
                .rounded(px(6.0))
                .text_xs()
                .cursor_pointer()
                .bg(rgb(if active {
                    self.theme.tab
                } else {
                    self.theme.canvas
                }))
                .text_color(rgb(if active {
                    self.theme.accent
                } else {
                    self.theme.secondary
                }))
                .on_click(cx.listener(move |this, _, _window, cx| {
                    this.nav_menu_open = false;
                    this.switch_view(view, cx);
                }))
                .child(label)
        };

        div()
            .id("launcher-tabs")
            .role(gpui::Role::TabList)
            .aria_label(crate::messages::tabs())
            .flex()
            .flex_shrink_0()
            .items_center()
            .justify_between()
            .gap(px(6.0))
            .px(px(12.0))
            .py(px(6.0))
            .border_b_1()
            .border_color(rgb(self.theme.border))
            .bg(rgb(self.theme.panel))
            .child(
                div()
                    .flex()
                    .items_center()
                    .flex_wrap()
                    .gap(px(4.0))
                    .child(tab(
                        "tab-search",
                        crate::messages::search().into(),
                        LauncherView::Search,
                        self.state.view == LauncherView::Search,
                    ))
                    .child(tab(
                        "tab-clipboard",
                        crate::messages::clipboard().into(),
                        LauncherView::Clipboard,
                        self.state.view == LauncherView::Clipboard,
                    ))
                    .child(tab(
                        "tab-reminders",
                        crate::messages::reminders().into(),
                        LauncherView::Reminders,
                        self.state.view == LauncherView::Reminders,
                    ))
                    .child(tab(
                        "tab-shortcut",
                        crate::messages::shortcuts().into(),
                        LauncherView::QuickShortcutForm,
                        matches!(
                            self.state.view,
                            LauncherView::QuickShortcutForm | LauncherView::Shortcuts
                        ),
                    ))
                    .child(tab(
                        "tab-settings",
                        crate::messages::settings().into(),
                        LauncherView::Settings,
                        self.state.view == LauncherView::Settings,
                    )),
            )
    }
}
