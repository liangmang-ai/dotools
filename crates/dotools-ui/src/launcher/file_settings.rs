//! File locations and local reference maintenance, independent of selection.
use super::*;
use dotools_core::service::{FileAlias, FileReference};

#[derive(Default)]
pub(super) struct FileSettings {
    pub(super) open: bool,
    pub(super) draft: Option<FileAlias>,
    pub(super) active: usize,
    original: Option<FileAlias>,
    aliases: Vec<FileAlias>,
    loading: bool,
    task: Option<gpui::Task<()>>,
    entries: Vec<FileReference>,
    roots: Vec<(std::path::PathBuf, usize, bool)>,
    error: Option<&'static str>,
}

impl LauncherWindow {
    pub(super) fn open_file_settings(&mut self, cx: &mut Context<Self>) {
        self.settings_ui.files.open = true;
        self.restore_tab_input(cx);
        self.load_file_settings(None, cx);
    }

    pub(super) fn close_file_settings(&mut self, cx: &mut Context<Self>) {
        if self.settings_ui.files.draft.take().is_some() {
            self.settings_ui.files.error = None;
            self.settings_ui.files.original = None;
        } else {
            self.settings_ui.files = Default::default();
        }
        self.restore_tab_input(cx);
        cx.notify();
    }

    fn edit_file_alias(&mut self, original: Option<FileAlias>, cx: &mut Context<Self>) {
        let settings = &mut self.settings_ui.files;
        settings.original = original.clone();
        settings.active = 0;
        settings.error = None;
        settings.draft = Some(original.unwrap_or(FileAlias {
            name: String::new(),
            path: String::new(),
        }));
        self.restore_tab_input(cx);
        cx.notify();
    }

    pub(super) fn save_file_alias(&mut self, cx: &mut Context<Self>) {
        let files = &self.settings_ui.files;
        if files.draft.is_some() {
            self.write_file_alias(files.original.clone(), files.draft.clone(), cx);
        }
    }

    fn write_file_alias(
        &mut self,
        old: Option<FileAlias>,
        next: Option<FileAlias>,
        cx: &mut Context<Self>,
    ) {
        if self.settings_ui.files.loading {
            return;
        }
        self.settings_ui.files.loading = true;
        let service = self.service.clone();
        self.settings_ui.files.task = Some(cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    service.change_file_alias_ui(old.as_ref(), next)?;
                    service.file_aliases_ui()
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                let files = &mut view.settings_ui.files;
                files.loading = false;
                match result {
                    Ok(aliases) => {
                        files.aliases = aliases;
                        files.draft = None;
                        files.original = None;
                        files.error = None;
                        view.restore_tab_input(cx);
                    }
                    Err(error) => {
                        files.error = Some(match error.code {
                            dotools_protocol::ErrorCode::RevisionConflict => {
                                crate::messages::alias_conflict()
                            }
                            dotools_protocol::ErrorCode::ValidationFailed => {
                                crate::messages::alias_invalid()
                            }
                            _ => labels::error_code(error.code),
                        });
                    }
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn load_file_settings(&mut self, remove: Option<FileReference>, cx: &mut Context<Self>) {
        if self.settings_ui.files.loading {
            return;
        }
        self.settings_ui.files.loading = true;
        let service = self.service.clone();
        self.settings_ui.files.task = Some(cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    if let Some(entry) = remove {
                        service.clean_file_reference_ui(&entry)?;
                    }
                    let aliases = service.file_aliases_ui();
                    service
                        .file_references_ui()
                        .map(|entries| (service.file_index_roots_ui(), entries, aliases))
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                let settings = &mut view.settings_ui.files;
                if !settings.open {
                    return;
                }
                settings.loading = false;
                match result {
                    Ok((roots, entries, aliases)) => {
                        settings.roots = roots;
                        settings.entries = entries;
                        settings.error = aliases
                            .as_ref()
                            .err()
                            .map(|error| labels::error_code(error.code));
                        settings.aliases = aliases.unwrap_or_default();
                    }
                    Err(error) => {
                        settings.error = Some(
                            if error.code == dotools_protocol::ErrorCode::RevisionConflict {
                                crate::messages::stale_reference_changed()
                            } else {
                                labels::error_code(error.code)
                            },
                        );
                    }
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    pub(super) fn render_file_settings(&self, cx: &mut Context<Self>) -> gpui::Stateful<gpui::Div> {
        use crate::messages as m;
        let files = &self.settings_ui.files;
        let note = |text: String| {
            div()
                .flex_shrink_0()
                .text_xs()
                .text_color(rgb(self.theme.secondary))
                .whitespace_normal()
                .child(text)
        };
        let mut body = controls::scroll("file-settings")
            .p(px(12.))
            .gap(px(8.))
            .child(
                div()
                    .flex()
                    .flex_shrink_0()
                    .items_center()
                    .gap(px(8.))
                    .child(controls::button(
                        "file-settings-back",
                        m::back(),
                        cx,
                        Self::close_file_settings,
                    ))
                    .child(div().flex_1().text_sm().child(m::manage_files()))
                    .children(files.draft.is_none().then(|| {
                        controls::button("file-settings-refresh", m::refresh(), cx, |view, cx| {
                            view.load_file_settings(None, cx)
                        })
                    })),
            )
            .children(
                files
                    .error
                    .map(|error| note(error.to_owned()).text_color(rgb(self.theme.warning))),
            );
        if files.loading {
            return body.child(note(m::searching().into()));
        }
        if files.draft.is_some() {
            return body
                .child(note(m::alias_hint().into()))
                .child(self.render_field("file-alias-name", 0, cx))
                .child(self.render_field("file-alias-path", 1, cx))
                .child(controls::button(
                    "save-file-alias",
                    m::save_alias(),
                    cx,
                    Self::save_file_alias,
                ));
        }
        body = body
            .child(controls::button(
                "add-file-alias",
                m::add_file_alias(),
                cx,
                |view, cx| view.edit_file_alias(None, cx),
            ))
            .child(note(m::alias_hint().into()));
        for (index, alias) in files.aliases.iter().enumerate() {
            let edit = alias.clone();
            let remove = alias.clone();
            body = body.child(
                div()
                    .flex()
                    .flex_shrink_0()
                    .gap(px(8.))
                    .items_center()
                    .child(
                        note(single_line(&format!("{} · {}", alias.name, alias.path)))
                            .min_w_0()
                            .flex_1(),
                    )
                    .child(controls::button(
                        format!("edit-file-alias-{index}"),
                        m::edit(),
                        cx,
                        move |view, cx| view.edit_file_alias(Some(edit.clone()), cx),
                    ))
                    .child(controls::button(
                        format!("remove-file-alias-{index}"),
                        m::remove(),
                        cx,
                        move |view, cx| view.write_file_alias(Some(remove.clone()), None, cx),
                    )),
            );
        }
        body = body.child(div().text_sm().child(m::index_locations()));
        if files.roots.is_empty() {
            body = body.child(note(m::no_index_locations().into()));
        }
        for (i, (root, count, truncated)) in files.roots.iter().enumerate() {
            let suffix = if *truncated { m::truncated() } else { "" };
            let path = single_line(&root.to_string_lossy());
            body = body.child(
                note(format!("{} · {}", path, m::root_count(count, suffix)))
                    .debug_selector(move || format!("file-index-root-{i}")),
            );
        }
        body = body.child(div().text_sm().child(m::stale_references()));
        if files.entries.is_empty() {
            body = body.child(note(m::no_stale_references().into()));
        }
        for (i, entry) in files.entries.iter().enumerate() {
            let entry = entry.clone();
            let action = m::remove_recent();
            body = body.child(
                div()
                    .flex()
                    .flex_shrink_0()
                    .gap(px(8.))
                    .items_center()
                    .child(note(single_line(&entry.path)).min_w_0().flex_1())
                    .child(controls::button(
                        format!("clean-reference-{i}"),
                        action,
                        cx,
                        move |view, cx| view.load_file_settings(Some(entry.clone()), cx),
                    )),
            );
        }
        body
    }
}
