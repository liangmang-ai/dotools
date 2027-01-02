//! Global keys can run an explicitly reviewed app or shortcut, never the current search.
use super::*;
use crate::{ShellGlobal, messages as msg};
use dotools_core::service::ItemHotkey;
use dotools_protocol::{ErrorCode, ExecutionOutcome};
#[cfg(all(test, debug_assertions))]
mod tests;

#[derive(Default)]
pub(super) struct Editor {
    pub(super) open: bool,
    pub(super) draft: Option<ItemHotkey>,
    pub(super) rows: keyboard::ButtonRows,
    pub(super) query: String,
    pub(super) candidates: Vec<SearchItem>,
    lookup: Option<gpui::Task<()>>,
    preview: Option<String>,
}

impl LauncherWindow {
    pub(super) fn find_key_target(&mut self, value: &str, cx: &mut Context<Self>) {
        let editor = &mut self.settings_ui.item_keys;
        editor.lookup = None;
        editor.candidates.clear();
        editor.query = value.to_owned();
        editor.rows.scroll.scroll_to_top_of_item(0);
        if value.trim().is_empty() {
            return;
        }
        let query = value.to_owned();
        let service = self.service.clone();
        editor.lookup = Some(cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { service.item_hotkey_candidates_ui(&query) })
                .await;
            let _ = this.update(cx, |this, cx| {
                let editor = &mut this.settings_ui.item_keys;
                editor.lookup = None;
                match result {
                    Ok(items) => {
                        editor.candidates = items
                            .into_iter()
                            .filter(|item| ItemHotkey::for_item(item).is_some())
                            .collect()
                    }
                    Err(error) => this.state.status_message = Some(labels::error(&error).into()),
                }
                cx.notify();
            });
        }));
    }

    pub(super) fn fill_setting_key(&mut self, chord: String, cx: &mut Context<Self>) {
        if let Some(draft) = self.settings_ui.item_keys.draft.as_mut() {
            draft.key = chord;
        } else {
            self.tab_inputs.insert(LauncherView::Settings, chord);
        }
        self.settings_ui.recording = false;
        self.state.status_message = None;
        self.restore_tab_input(cx);
        cx.notify();
    }

    pub(super) fn begin_item_hotkey(&mut self, item: &SearchItem, cx: &mut Context<Self>) {
        let Some(draft) = ItemHotkey::for_item(item) else {
            return;
        };
        if self.is_composing(cx) {
            return;
        }
        self.switch_view(LauncherView::Settings, cx);
        self.settings_ui.item_keys = Editor {
            open: true,
            draft: Some(draft),
            preview: item
                .launch_preview
                .clone()
                .or_else(|| item.shortcut_label.as_ref()?.destination.clone())
                .or_else(|| item.source_hint.clone()),
            ..Default::default()
        };
        self.settings_ui.recording = true;
        self.settings_ui.testing = false;
        self.state.status_message = Some(msg::recording_key().into());
        self.restore_tab_input(cx);
        cx.notify();
    }

    pub(super) fn show_item_keys(&mut self, cx: &mut Context<Self>) {
        self.settings_ui.item_keys = Editor {
            open: true,
            ..Default::default()
        };
        self.settings_ui.recording = false;
        self.settings_ui.testing = false;
        self.state.status_message = None;
        self.restore_tab_input(cx);
        cx.notify();
    }

    pub(super) fn exit_item_keys(&mut self, cx: &mut Context<Self>) {
        if self.settings_ui.item_keys.draft.is_some() {
            self.show_item_keys(cx);
        } else {
            self.settings_ui = Default::default();
            self.state.status_message = None;
            self.restore_tab_input(cx);
            cx.notify();
        }
    }

    pub(super) fn save_item_key(&mut self, item: ItemHotkey, undo: bool, cx: &mut Context<Self>) {
        if self.is_composing(cx) {
            return;
        }
        let removing = item.key.is_empty();
        if !removing && self.service.resolve_item_hotkey_ui(&item).is_err() {
            self.state.status_message = Some(msg::item_key_stale().into());
        } else if cx.try_global::<ShellGlobal>().is_none() {
            self.state.status_message = Some(msg::hotkey_service().into());
        } else {
            let result = cx
                .global_mut::<ShellGlobal>()
                .0
                .change_item_hotkey(item, undo, |items| {
                    self.service.set_item_hotkeys_ui(items).is_ok()
                });
            match result {
                Ok(()) => {
                    self.show_item_keys(cx);
                    let message = if undo {
                        msg::item_key_undone()
                    } else if removing {
                        msg::item_key_removed()
                    } else {
                        msg::item_key_bound()
                    };
                    self.state.status_message = Some(message.into());
                }
                Err(error) => self.state.status_message = Some(error),
            }
        }
        cx.notify();
    }

    pub(crate) fn dispatch_item_hotkey(
        &mut self,
        id: u32,
        generation: u64,
        cx: &mut Context<Self>,
    ) {
        let Some(binding) = cx
            .try_global::<ShellGlobal>()
            .and_then(|s| s.0.registered_item(id, generation))
            .cloned()
        else {
            return;
        };
        if self.is_visible()
            && self.state.view == LauncherView::Settings
            && (self.settings_ui.recording
                || self.settings_ui.testing
                || self.settings_ui.item_keys.draft.is_some())
        {
            // An already registered chord can be intercepted by the OS before
            // GPUI receives its physical key-down. Never launch during recording.
            if !self.settings_ui.testing && !self.is_composing(cx) {
                self.fill_setting_key(binding.key, cx);
            }
            return;
        }
        if !self.activating.insert(binding.id.clone()) {
            return;
        }
        let service = self.service.clone();
        let item_id = binding.id.clone();
        let task = self.tokio.spawn(async move {
            let item = service.resolve_item_hotkey_ui(&binding)?;
            service.activate_ui_item(&item, "", false).await
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.activating.remove(&item_id);
                let error = match result {
                    Ok(Ok(r)) if r.outcome == ExecutionOutcome::Succeeded => {
                        this.refresh_search(cx);
                        return;
                    }
                    Ok(Ok(r)) => msg::run_error(r.message),
                    Ok(Err(e))
                        if matches!(e.code, ErrorCode::RevisionConflict | ErrorCode::NotFound) =>
                    {
                        msg::item_key_stale().into()
                    }
                    Ok(Err(e)) => msg::run_error(labels::error(&e)),
                    Err(_) => msg::run_interrupted().into(),
                };
                if !this.is_visible() {
                    crate::show_launcher_window(this, window, cx);
                    this.switch_view(LauncherView::Settings, cx);
                    this.show_item_keys(cx);
                }
                this.state.status_message = Some(error);
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn render_item_keys(&self, cx: &mut Context<Self>) -> gpui::Stateful<gpui::Div> {
        let editor = &self.settings_ui.item_keys;
        let shell = cx.try_global::<ShellGlobal>().map(|g| &g.0);
        let mut body = controls::scroll("item-hotkeys")
            .track_scroll(&editor.rows.scroll)
            .p(px(12.))
            .gap(px(8.))
            .text_sm()
            .text_color(rgb(self.theme.primary));
        let mut header = div()
            .flex()
            .items_center()
            .gap(px(8.))
            .flex_shrink_0()
            .child(controls::button(
                "item-key-back",
                msg::back(),
                cx,
                Self::exit_item_keys,
            ))
            .child(msg::item_hotkeys());
        if let Some(draft) = &editor.draft {
            let old = shell.and_then(|s| s.item_bindings().iter().find(|b| b.id == draft.id));
            if let Some(old) = old {
                header = header.child(old.key.clone());
            }
            let mut row = div()
                .flex()
                .items_center()
                .gap(px(6.))
                .child(controls::button(
                    "item-key-record",
                    msg::capture_key(),
                    cx,
                    |this, cx| {
                        this.fill_setting_key(String::new(), cx);
                        this.settings_ui.recording = true;
                        this.state.status_message = Some(msg::recording_key().into());
                    },
                ))
                .child(
                    self.render_field("item-key-input", 0, cx)
                        .flex_1()
                        .min_w_0(),
                )
                .child(controls::button(
                    "item-key-save",
                    msg::save_key(),
                    cx,
                    Self::submit_hotkey,
                ));
            if let Some(suggestion) = shell.and_then(|s| s.suggest_key(&draft.key)) {
                row = row.child(controls::button(
                    "item-key-alternative",
                    msg::try_item_key(&suggestion),
                    cx,
                    move |this, cx| this.fill_setting_key(suggestion.clone(), cx),
                ));
            }
            return body
                .child(header)
                .child(plugin_details::quote(&draft.title))
                .children(editor.preview.as_deref().map(|s| {
                    div()
                        .text_xs()
                        .whitespace_normal()
                        .child(plugin_details::quote(s))
                }))
                .child(msg::item_key_direct())
                .child(row);
        }
        if let Some(undo) = shell.and_then(|s| s.item_undo()) {
            let undo_label = format!(
                "{} · {}",
                msg::undo_key(),
                plugin_details::quote(&undo.title)
            );
            header = header.child(
                controls::button("item-key-undo", msg::undo_key(), cx, move |this, cx| {
                    this.save_item_key(undo.clone(), true, cx)
                })
                .aria_label(undo_label),
            );
        }
        body = body
            .child(header)
            .child(self.render_field("item-key-find", 0, cx))
            .child(div().text_xs().child(msg::item_key_hint()));
        if !editor.query.trim().is_empty() {
            if editor.candidates.is_empty() {
                return body.child(if editor.lookup.is_some() {
                    msg::searching()
                } else {
                    msg::no_matches()
                });
            }
            for (idx, item) in editor.candidates.iter().enumerate() {
                let target = item.clone();
                let detail = item
                    .launch_preview
                    .as_ref()
                    .or(item.source_hint.as_ref())
                    .map_or(String::new(), |s| plugin_details::quote(s));
                let title = plugin_details::quote(&item.title);
                body = body.child(
                    div()
                        .track_focus(&editor.rows.row(idx + 3, cx))
                        .flex()
                        .flex_shrink_0()
                        .items_center()
                        .gap(px(6.))
                        .p(px(6.))
                        .bg(rgb(self.theme.card))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_xs()
                                .child(format!("{title} · {detail}")),
                        )
                        .child(
                            controls::button(
                                format!("item-key-select-{idx}"),
                                msg::bind_item_key(),
                                cx,
                                move |this, cx| this.begin_item_hotkey(&target, cx),
                            )
                            .aria_label(format!("{} · {title} · {detail}", msg::bind_item_key())),
                        ),
                );
            }
            return body;
        }
        if let Some(shell) = shell {
            for (idx, binding) in shell.item_bindings().iter().enumerate() {
                let mut remove = binding.clone();
                remove.key.clear();
                let current = self.service.resolve_item_hotkey_ui(binding).ok();
                let state = if current.is_none() {
                    msg::item_key_stale()
                } else if shell.item_registered(binding) {
                    msg::registered()
                } else {
                    msg::item_key_unregistered()
                };
                let mut row = div()
                    .track_focus(&editor.rows.row(idx + 3, cx))
                    .flex()
                    .items_center()
                    .flex_shrink_0()
                    .p(px(8.))
                    .gap(px(6.))
                    .bg(rgb(self.theme.card))
                    .child(div().flex_1().min_w_0().text_xs().child(format!(
                        "{} · {} · {state}",
                        plugin_details::quote(&binding.title),
                        binding.key
                    )));
                if let Some(item) = current {
                    row = row.child(
                        controls::button(
                            format!("item-key-edit-{idx}"),
                            msg::capture_key(),
                            cx,
                            move |this, cx| this.begin_item_hotkey(&item, cx),
                        )
                        .aria_label(format!(
                            "{} · {}",
                            msg::capture_key(),
                            plugin_details::quote(&binding.title)
                        )),
                    );
                }
                body = body.child(
                    row.child(
                        controls::button(
                            format!("item-key-remove-{idx}"),
                            msg::unbind_key(),
                            cx,
                            move |this, cx| this.save_item_key(remove.clone(), false, cx),
                        )
                        .aria_label(format!(
                            "{} · {}",
                            msg::unbind_key(),
                            plugin_details::quote(&binding.title)
                        )),
                    ),
                );
            }
        }
        body
    }
}
