use super::*;

pub(super) struct PinnedNotice {
    pub(super) id: String,
    original: usize,
    pub(super) destination: usize,
}

pub(super) struct ClipboardPage {
    pub(super) pin: Option<PinnedNotice>,
    pub(super) has_unpinned: bool,
    pub(super) paused: bool,
    pub(super) scroll: gpui::ScrollHandle,
    pub(super) items: Vec<ClipboardPreview>,
    pub(super) enabled: bool,
    pub(super) offset: usize,
    pub(super) total: usize,
}

impl ClipboardPage {
    pub(super) fn clear_rows(&mut self) {
        self.total = 0;
        self.has_unpinned = false;
        self.items.clear();
    }

    pub(super) fn new(enabled: bool) -> Self {
        Self {
            pin: None,
            has_unpinned: false,
            paused: false,
            scroll: gpui::ScrollHandle::new(),
            items: Vec::new(),
            enabled,
            offset: 0,
            total: 0,
        }
    }
}

// SQLite hit offsets are characters. Resolve byte ranges after flattening
// whitespace, so a multibyte character cannot split a GPUI text run.
fn preview_text(entry: &ClipboardPreview) -> (String, Option<std::ops::Range<usize>>) {
    let text = entry
        .preview
        .as_deref()
        .unwrap_or(crate::messages::image())
        .chars()
        .take(128)
        .map(|ch| {
            if ch.is_whitespace() || dotools_protocol::is_unsafe_display_char(ch) {
                ' '
            } else {
                ch
            }
        })
        .collect::<String>();
    let offset = |n| text.char_indices().nth(n).map_or(text.len(), |(i, _)| i);
    let range = entry
        .hit
        .as_ref()
        .map(|hit| offset(hit.start)..offset(hit.end))
        .filter(|hit| !hit.is_empty());
    (text, range)
}

impl LauncherWindow {
    fn change_clipboard_pin(&mut self, id: &str, pinned: bool, cx: &mut Context<Self>) {
        let original = self.clipboard_page.offset;
        self.clipboard_page.pin = None;
        match self.service.set_clipboard_pinned_ui(id, pinned) {
            Ok(()) => {
                self.navigation.select_clipboard(id);
                self.state.status_message = None;
                if pinned && original > 0 {
                    self.clipboard_page.pin = Some(PinnedNotice {
                        id: id.to_owned(),
                        original,
                        destination: 0,
                    });
                }
            }
            Err(error) => {
                self.state.status_message =
                    Some(removals::failure(crate::messages::pin_action(), error))
            }
        }
        self.refresh_clipboard(cx);
        cx.notify();
    }

    fn follow_clipboard_pin(&mut self, undo: bool, cx: &mut Context<Self>) {
        let Some(pin) = self.clipboard_page.pin.as_ref() else {
            return;
        };
        let id = pin.id.clone();
        let destination = if undo { pin.original } else { pin.destination };
        self.navigation.select_clipboard(&id);
        if undo {
            self.clipboard_page.offset = destination;
            self.change_clipboard_pin(&id, false, cx);
        } else {
            self.load_clipboard_page(destination, cx);
            cx.notify();
        }
    }

    fn toggle_clipboard_enabled(&mut self, cx: &mut Context<Self>) {
        let mut policy = self.service.clipboard_policy();
        policy.paused = policy.enabled && !policy.paused;
        policy.enabled = true;
        match self.service.set_clipboard_policy(policy.clone()) {
            Ok(()) => {
                self.clipboard_page.enabled = policy.enabled;
                self.clipboard_page.paused = policy.paused;
                self.state.status_message = Some(if !policy.paused {
                    crate::messages::clipboard_enabled().into()
                } else {
                    crate::messages::clipboard_paused().into()
                });
            }
            Err(e) => {
                self.state.status_message =
                    Some(crate::messages::clipboard_error(labels::error(&e)));
            }
        }
        self.refresh_clipboard(cx);
        cx.notify();
    }

    pub(super) fn render_clipboard_body(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let epoch = self.queries.ready_epoch();
        let active = self.clipboard_page.enabled && !self.clipboard_page.paused;
        let mut container = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .p(px(12.0))
            .gap(px(8.0));
        container = container.child(
            div()
                .flex()
                .items_center()
                .flex_shrink_0()
                .justify_between()
                .p(px(8.0))
                .rounded(px(8.0))
                .bg(rgb(self.theme.panel))
                .child(
                    div()
                        .text_xs()
                        .text_color(rgb(self.theme.secondary))
                        .flex_1()
                        .min_w_0()
                        .child(if active {
                            crate::messages::clipboard_hint()
                        } else if self.clipboard_page.paused {
                            crate::messages::clipboard_paused()
                        } else {
                            crate::messages::clipboard_private()
                        }),
                )
                .child(
                    div()
                        .flex()
                        .gap(px(6.0))
                        .flex_shrink_0()
                        .when(
                            self.clipboard_page.total > 0
                                && self.clipboard_page.has_unpinned
                                && epoch.is_some(),
                            |row| {
                                row.child(
                                    div()
                                        .id("cb-clear")
                                        .role(gpui::Role::Button)
                                        .aria_label(crate::messages::clear_unpinned())
                                        .debug_selector(|| "cb-clear".into())
                                        .px(px(8.0))
                                        .py(px(4.0))
                                        .rounded(px(6.0))
                                        .cursor_pointer()
                                        .bg(rgb(crate::theme::DANGER_BUTTON))
                                        .text_xs()
                                        .text_color(rgb(crate::theme::DANGER_TEXT))
                                        .on_click(cx.listener(move |this, _, _window, cx| {
                                            if this.queries.accepts_click(epoch)
                                                && this.clipboard_page.has_unpinned
                                            {
                                                this.request_removal(
                                                    Removal::UnpinnedClipboard,
                                                    cx,
                                                );
                                            }
                                        }))
                                        .child(crate::messages::clear_unpinned()),
                                )
                            },
                        )
                        .child(
                            div()
                                .id("cb-toggle")
                                .role(gpui::Role::Button)
                                .aria_label(if active {
                                    crate::messages::pause()
                                } else {
                                    crate::messages::enable_history()
                                })
                                .debug_selector(|| "cb-toggle".into())
                                .px(px(10.0))
                                .py(px(4.0))
                                .rounded(px(6.0))
                                .cursor_pointer()
                                .bg(if active {
                                    rgb(crate::theme::NEUTRAL_BUTTON)
                                } else {
                                    rgb(crate::theme::BLUE)
                                })
                                .text_xs()
                                .text_color(rgb(crate::theme::ON_BUTTON))
                                .on_click(cx.listener(|this, _, _window, cx| {
                                    this.toggle_clipboard_enabled(cx);
                                }))
                                .child(if active {
                                    crate::messages::pause()
                                } else {
                                    crate::messages::enable_history()
                                }),
                        ),
                ),
        );

        let start = self.clipboard_page.offset;
        let end = start + self.clipboard_page.items.len();
        let mut pager = div()
            .flex()
            .items_center()
            .flex_shrink_0()
            .gap(px(12.0))
            .text_xs()
            .text_color(rgb(self.theme.secondary))
            .child(if self.queries.pending {
                crate::messages::filtering().to_owned()
            } else if self.clipboard_page.total == 0 {
                crate::messages::no_entries().to_owned()
            } else {
                crate::messages::page_count(start + 1, end, self.clipboard_page.total)
            });
        for (id, label, offset, enabled) in [
            (
                "clipboard-prev",
                crate::messages::previous(),
                start.saturating_sub(CLIPBOARD_PAGE_SIZE),
                start > 0 && !self.queries.pending,
            ),
            (
                "clipboard-next",
                crate::messages::next(),
                end,
                end < self.clipboard_page.total && !self.queries.pending,
            ),
        ] {
            if enabled {
                pager = pager.child(
                    div()
                        .id(id)
                        .role(gpui::Role::Button)
                        .aria_label(label)
                        .debug_selector(|| id.into())
                        .cursor_pointer()
                        .text_color(rgb(self.theme.accent))
                        .child(label)
                        .on_click(cx.listener(move |view, _, _, cx| {
                            if !view.queries.accepts_click(epoch) {
                                return;
                            }
                            view.navigation.clear();
                            view.load_clipboard_page(offset, cx);
                            cx.notify();
                        })),
                );
            }
        }
        if let Some(pin) = &self.clipboard_page.pin
            && epoch.is_some()
        {
            let message = if pin.destination == 0 {
                crate::messages::pinned_to_first().to_owned()
            } else {
                crate::messages::pinned_to_page(pin.destination / CLIPBOARD_PAGE_SIZE + 1)
            };
            pager = pager.child(div().text_color(rgb(self.theme.primary)).child(message));
            for (id, label, undo) in [
                ("cb-view-pin", crate::messages::view_pin(), false),
                ("cb-undo-pin", crate::messages::undo_pin(), true),
            ] {
                pager = pager.child(
                    div()
                        .id(id)
                        .role(gpui::Role::Button)
                        .aria_label(label)
                        .debug_selector(|| id.into())
                        .cursor_pointer()
                        .text_color(rgb(self.theme.accent))
                        .on_click(cx.listener(move |view, _, window, cx| {
                            if view.queries.accepts_click(epoch) {
                                view.follow_clipboard_pin(undo, cx);
                                window.focus(&view.focus_handle(cx), cx);
                            }
                        }))
                        .child(label),
                );
            }
        }
        container = container.child(pager);
        let mut list =
            controls::scroll("clipboard-scroll").track_scroll(&self.clipboard_page.scroll);
        for (idx, entry) in self.clipboard_page.items.iter().enumerate() {
            let (preview, hit) = preview_text(entry);
            let highlight = gpui::HighlightStyle {
                color: Some(rgb(self.theme.accent).into()),
                font_weight: Some(gpui::FontWeight::BOLD),
                ..Default::default()
            };
            let deletion_id = entry.id.clone();
            let deletion_preview = preview.clone();
            let copy_id = entry.id.clone();
            let entry_id = entry.id.clone();
            let next_pinned = !entry.pinned;
            list = list.child(
                div()
                    .id(("cb-item", idx))
                    .flex_shrink_0()
                    .debug_selector(|| format!("clipboard-row-{idx}"))
                    .flex()
                    .items_center()
                    .justify_between()
                    .px(px(10.0))
                    .py(px(7.0))
                    .rounded(px(6.0))
                    .when(epoch.is_none(), |row| row.opacity(0.55))
                    .bg(rgb(self.navigation.color(&entry.id, self.theme)))
                    .child(
                        div()
                            .id(("cb-copy", idx))
                            .role(gpui::Role::Button)
                            .aria_label(crate::messages::copy_entry(&preview, idx + 1))
                            .min_w_0()
                            .truncate()
                            .debug_selector(|| format!("cb-copy-{idx}"))
                            .flex_1()
                            .cursor_pointer()
                            .text_sm()
                            .text_color(rgb(self.theme.primary))
                            .on_click(cx.listener(move |this, _, _window, cx| {
                                if this.queries.accepts_click(epoch) {
                                    this.copy_history_item(&copy_id, cx);
                                }
                            }))
                            .child(
                                gpui::StyledText::new(preview)
                                    .with_highlights(hit.map(|range| (range, highlight))),
                            ),
                    )
                    .child(
                        div()
                            .id(("cb-pin", idx))
                            .role(gpui::Role::Button)
                            .aria_label(crate::messages::pin_entry(
                                if entry.pinned {
                                    crate::messages::unpin_clipboard()
                                } else {
                                    crate::messages::pin_clipboard()
                                },
                                idx + 1,
                            ))
                            .debug_selector(|| format!("cb-pin-{idx}"))
                            .flex_shrink_0()
                            .px(px(6.0))
                            .py(px(2.0))
                            .rounded(px(4.0))
                            .cursor_pointer()
                            .bg(rgb(self.theme.chip))
                            .text_xs()
                            .text_color(if entry.pinned {
                                rgb(self.theme.warning)
                            } else {
                                rgb(self.theme.secondary)
                            })
                            .on_click(cx.listener(move |this, _, _window, cx| {
                                if this.queries.accepts_click(epoch) {
                                    this.change_clipboard_pin(&entry_id, next_pinned, cx);
                                }
                            }))
                            .child(if entry.pinned {
                                crate::messages::pinned_clipboard()
                            } else {
                                crate::messages::pin_clipboard()
                            }),
                    )
                    .child(
                        div()
                            .mx(px(12.))
                            .w(px(1.))
                            .h(px(16.))
                            .bg(rgb(self.theme.border)),
                    )
                    .child(controls::button(
                        format!("cb-delete-{idx}"),
                        crate::messages::delete(),
                        cx,
                        move |this, cx| {
                            if !this.queries.accepts_click(epoch) {
                                return;
                            }
                            this.request_removal(
                                Removal::Clipboard {
                                    id: deletion_id.clone(),
                                    preview: deletion_preview.clone(),
                                },
                                cx,
                            );
                        },
                    )),
            );
        }
        container.child(list)
    }
}

#[test]
fn clipboard_hit_range_follows_the_normalized_multibyte_snippet() {
    let (text, hit) = preview_text(&ClipboardPreview {
        id: "synthetic".into(),
        preview: Some("中🙂\u{2003}ZX9\n后".into()),
        hit: Some(3..6),
        pinned: false,
    });
    assert_eq!(text, "中🙂 ZX9 后");
    assert_eq!(&text[hit.unwrap()], "ZX9");
}
