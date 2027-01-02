//! Search field, navigation drawer and launcher preferences.
use super::layout::{NAV_HEIGHT, TOP_BAR_HEIGHT};
use super::{LauncherView, LauncherWindow};
use crate::labels;
use gpui::prelude::FluentBuilder;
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

    fn safe_badge(&self) -> Option<gpui::Div> {
        self.service.safe_mode().then(|| {
            div()
                .flex_shrink_0()
                .px(px(7.0))
                .py(px(2.0))
                .rounded(px(4.0))
                .bg(rgb(crate::theme::SAFE_MODE))
                .text_xs()
                .text_color(rgb(crate::theme::ON_WARNING))
                .child(crate::messages::safe_mode())
        })
    }

    fn menu_button(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let tile = || div().size(px(8.)).rounded(px(2.5));
        let outline = || tile().border_1().border_color(rgb(self.theme.secondary));
        let row = || div().flex().gap(px(3.));
        let hover = rgb(self.theme.tab);
        div()
            .id("nav-menu-toggle")
            .role(gpui::Role::Button)
            .aria_label(crate::messages::nav_menu())
            .aria_description(format!("{} · Ctrl+Tab", crate::messages::functions()))
            .aria_expanded(self.nav_menu_open)
            .debug_selector(|| "nav-menu-toggle".into())
            .flex_shrink_0()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(3.))
            .size(px(36.))
            .rounded(px(10.))
            .cursor_pointer()
            .bg(rgb(if self.nav_menu_open {
                self.theme.selected
            } else {
                self.theme.card
            }))
            .hover(move |s| s.bg(hover))
            .on_click(cx.listener(|this, _, _, cx| {
                this.nav_menu_open = !this.nav_menu_open;
                cx.notify();
            }))
            .child(
                row()
                    .child(outline())
                    .child(tile().bg(rgb(self.theme.caret))),
            )
            .child(row().child(outline()).child(outline()))
    }

    pub(super) fn render_top_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .flex()
            .flex_shrink_0()
            .items_center()
            .gap(px(10.0))
            .pl(px(14.0))
            .pr(px(16.0))
            .h(px(TOP_BAR_HEIGHT))
            .border_b_1()
            .border_color(rgb(self.theme.border))
            .child(self.search_input.clone())
            .children(self.safe_badge())
            .children((self.state.view == LauncherView::Search).then(|| self.menu_button(cx)))
    }

    /// The grid button expands this strip on Search. Other pages always show it.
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
                .rounded(px(8.0))
                .text_sm()
                .cursor_pointer()
                .when(active, |tab| tab.bg(rgb(self.theme.tab)))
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
            .min_h(px(NAV_HEIGHT))
            .border_b_1()
            .border_color(rgb(self.theme.border))
            .bg(rgb(self.theme.panel))
            .when(!self.shows_search_input(), |row| row.rounded_t(px(15.)))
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
                        self.shortcuts.last_tab(),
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
            .children(if self.shows_search_input() {
                None
            } else {
                self.safe_badge()
            })
    }
}
