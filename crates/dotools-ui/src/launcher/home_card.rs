//! Home cards keep the visible source folder separate from the full accessible path.
use super::layout::HOME_CARD_HEIGHT;
use super::{LauncherWindow, single_line};
use dotools_protocol::{ItemTarget, SearchItem};
use gpui::prelude::FluentBuilder;
use gpui::{
    AnchoredPositionMode, Context, InteractiveElement, IntoElement, ParentElement,
    StatefulInteractiveElement, Styled, anchored, deferred, div, point, px, rgb,
};
use std::collections::{HashMap, HashSet};

pub(super) fn duplicate_titles(items: &[SearchItem]) -> HashSet<&str> {
    let mut seen = HashMap::new();
    let mut duplicates = HashSet::new();
    for item in items {
        let title = item.title.as_str();
        if seen
            .insert(title, &item.id)
            .is_some_and(|id| id != &item.id)
        {
            duplicates.insert(title);
        }
    }
    duplicates
}

fn item_path(item: &SearchItem) -> &str {
    match &item.target {
        ItemTarget::File { path }
        | ItemTarget::Directory { path }
        | ItemTarget::Application { path, .. } => path,
        _ => "",
    }
}

fn parent_folder(path: &str) -> Option<&str> {
    let (parent, _) = path
        .trim_end_matches(['/', '\\'])
        .rsplit_once(['/', '\\'])?;
    Some(
        parent
            .rsplit(['/', '\\'])
            .next()
            .filter(|s| !s.is_empty())
            .unwrap_or("/"),
    )
}

fn card_description(path: &str, stale: bool) -> String {
    let path = single_line(path);
    if !stale {
        path
    } else if path.is_empty() {
        crate::messages::stale().into()
    } else {
        crate::messages::stale_file(path)
    }
}

// Never let a path, protocol payload or argument reorder adjacent UI text.
fn target_text(preview: &str) -> String {
    let mut text = String::with_capacity(preview.len());
    for ch in preview.chars() {
        if dotools_protocol::is_unsafe_display_char(ch) {
            text.extend(ch.escape_unicode());
        } else {
            text.push(ch);
        }
    }
    text
}

pub(super) const TARGET_HEIGHT: f32 = 44.;

impl LauncherWindow {
    // Keep the default Enter target visible even before the first arrow
    // key. Hovering another shortcut must not conceal the keyboard target.
    pub(super) fn home_launch_targets(&self) -> impl Iterator<Item = (usize, &str)> {
        let target = |index: usize| {
            Some((
                index,
                self.state.items.get(index)?.launch_preview.as_deref()?,
            ))
        };
        let hovered = self.hovered_home.and_then(target);
        // Several shortcuts can share a launch target.
        let selected = target(self.state.selected_index)
            .filter(|&(_, preview)| hovered.is_none_or(|(_, other)| preview != other));
        [selected, hovered].into_iter().flatten()
    }

    pub(super) fn scroll_home_target(&self, down: bool) {
        let scroll = &self.home_target_scroll;
        let delta = px(if down { -34. } else { 34. });
        let y = (scroll.offset().y + delta).clamp(-scroll.max_offset().y, px(0.));
        scroll.set_offset(point(px(0.), y));
    }

    pub(super) fn render_home_target(&self, index: usize, preview: &str) -> impl IntoElement {
        let description = target_text(&super::search::launch_description(
            &self.state.items[index],
            preview,
        ));
        let text = if self.hovered_home == Some(index) {
            crate::messages::hover_target(description)
        } else if description.len() > 112 {
            crate::messages::selected_long_target(description)
        } else {
            crate::messages::selected_target(description)
        };
        let selected = self
            .state
            .selected_item()
            .and_then(|item| item.launch_preview.as_deref())
            == Some(preview);
        div()
            .id(("home-launch-target", index))
            .debug_selector(move || format!("home-launch-target-{index}"))
            .role(gpui::Role::Status)
            .aria_label(text.clone())
            .flex_shrink_0()
            .max_h(px(TARGET_HEIGHT))
            .overflow_y_scroll()
            .when(selected, |row| row.track_scroll(&self.home_target_scroll))
            .whitespace_normal()
            .px(px(14.))
            .py(px(4.))
            .text_xs()
            .line_height(px(17.))
            .bg(rgb(self.theme.panel))
            .text_color(rgb(self.theme.primary))
            .child(text)
    }

    pub(super) fn render_grid_card(
        &self,
        item: &SearchItem,
        global_idx: usize,
        duplicate: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let selected = global_idx == self.state.selected_index;
        let item_activate = item.clone();
        let path = item_path(item);
        let preview = item
            .launch_preview
            .as_deref()
            .map(|target| target_text(&super::search::launch_description(item, target)));
        let description = card_description(preview.as_deref().unwrap_or(path), item.stale);
        let folder = duplicate.then(|| parent_folder(path)).flatten();
        let show_path = !path.is_empty()
            && self.hovered_home.map_or(
                selected && self.state.locked_item_id.as_ref() == Some(&item.id),
                |hovered| hovered == global_idx,
            );
        let has_caption = preview.is_some() || folder.is_some() || item.stale;
        let card_selector = format!("home-recent-card-{global_idx}");

        let epoch = self.queries.ready_epoch();
        let hover_bg = rgb(if selected {
            self.theme.selected
        } else {
            self.theme.card
        });
        div()
            .id(gpui::SharedString::from(format!(
                "home-recent-card:{}",
                item.id.0
            )))
            .role(gpui::Role::ListBoxOption)
            .aria_label(single_line(&item.title))
            .aria_selected(selected)
            .aria_description(description.clone())
            .debug_selector(move || card_selector.clone())
            .flex_1()
            .min_w_0()
            .h(px(HOME_CARD_HEIGHT))
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(if has_caption { 2.0 } else { 6.0 }))
            .p(px(5.0))
            .rounded(px(13.0))
            .cursor_pointer()
            .bg(rgb(if selected {
                self.theme.selected
            } else {
                self.theme.canvas
            }))
            .hover(move |s| s.bg(hover_bg))
            .on_hover(cx.listener(move |view, hovered, _, cx| {
                if *hovered {
                    view.hovered_home = Some(global_idx);
                } else if view.hovered_home == Some(global_idx) {
                    view.hovered_home = None;
                }
                cx.notify();
            }))
            .on_click(
                cx.listener(move |this, event: &gpui::ClickEvent, _window, cx| {
                    if event.click_count() == 1 && this.queries.accepts_click(epoch) {
                        this.activate_item(item_activate.clone(), cx);
                    }
                }),
            )
            .child(self.render_item_icon(item, if has_caption { 44.0 } else { 52.0 }, 12.0))
            .child(
                div()
                    .max_w_full()
                    .truncate()
                    // Similar file names often differ only at the end, before the extension.
                    .when(matches!(item.target, ItemTarget::File { .. }), |title| {
                        title.text_ellipsis_start()
                    })
                    .text_size(px(14.0))
                    .line_height(px(20.0))
                    .text_color(rgb(if item.stale {
                        self.theme.secondary
                    } else {
                        self.theme.primary
                    }))
                    .child(single_line(&item.title)),
            )
            .when(has_caption, |card| {
                let (selector, caption) = if let Some(preview) = preview {
                    ("home-launch-summary", preview)
                } else {
                    (
                        "home-folder",
                        card_description(folder.unwrap_or_default(), item.stale),
                    )
                };
                card.child(
                    div()
                        .debug_selector(move || format!("{selector}-{global_idx}"))
                        .max_w_full()
                        .truncate()
                        .text_size(px(12.))
                        .line_height(px(16.))
                        .text_color(rgb(self.theme.secondary))
                        .child(caption),
                )
            })
            .when(show_path, |card| {
                card.child(deferred(
                    anchored()
                        .position_mode(AnchoredPositionMode::Local)
                        .position(point(px(0.), px(HOME_CARD_HEIGHT + 2.)))
                        .snap_to_window_with_margin(px(4.))
                        .child(
                            div()
                                .debug_selector(move || format!("home-path-{global_idx}"))
                                .max_w(px(660.))
                                .truncate()
                                .text_ellipsis_middle()
                                .px(px(8.))
                                .py(px(4.))
                                .rounded(px(5.))
                                .bg(rgb(self.theme.panel))
                                .shadow_md()
                                .text_xs()
                                .text_color(rgb(self.theme.primary))
                                .child(description),
                        ),
                ))
            })
    }
}
