//! Local shortcut management, kept separate from the new-shortcut draft.
use super::{
    LauncherView, LauncherWindow,
    controls::scroll,
    plugin_details::{describe, field, permissions, quote},
};
use dotools_core::ShortcutChange;
use dotools_protocol::{
    ActionSpec, DomainError, DomainResult, ErrorCode, PluginKind, PluginManifest, PluginOrigin,
    PluginRecord, PluginRevisionRecord, PluginStatus, TriggerSpec,
};
use gpui::{
    Context, InteractiveElement, ParentElement, StatefulInteractiveElement, Styled, div, px, rgb,
};

const PAGE_SIZE: u64 = 10;

#[derive(Default)]
pub(super) struct ShortcutManager {
    rows: Vec<PluginRecord>,
    unreadable: Vec<String>,
    issues: std::collections::HashMap<String, String>,
    app_conflicts: std::collections::HashMap<String, String>,
    labels: std::collections::HashMap<String, dotools_protocol::ShortcutLabel>,
    last_management: bool,
    trash: bool,
    pub(super) editor: Option<Editor>,
    history: Option<History>,
    review: Option<Review>,
    pub(super) busy: bool,
}

struct History {
    row: PluginRecord,
    entries: Vec<(u64, DomainResult<PluginRevisionRecord>)>,
    newest: u64,
    expanded: Option<u64>,
}

pub(super) struct Editor {
    row: PluginRecord,
    original: PluginManifest,
    pub(super) fields: Vec<(&'static str, String)>,
    pub(super) active: usize,
}

impl Editor {
    fn new(row: PluginRecord, original: PluginManifest) -> Self {
        let mut fields = vec![(crate::messages::name(), original.name.clone())];
        match original.triggers.as_slice() {
            [TriggerSpec::Keyword { keywords } | TriggerSpec::Prefix { keywords, .. }]
                if keywords.len() == 1 =>
            {
                fields.push((crate::messages::keyword(), keywords[0].clone()));
            }
            _ => fields.push((
                crate::messages::trigger_json(),
                serde_json::to_string(&original.triggers).unwrap_or_default(),
            )),
        }
        match &original.action {
            Some(ActionSpec::OpenUrl { url }) => fields.push((crate::messages::url(), url.clone())),
            Some(ActionSpec::SearchTemplate { url_template, .. }) => {
                fields.push((crate::messages::url_template(), url_template.clone()))
            }
            Some(ActionSpec::OpenPath { path }) => {
                fields.push((crate::messages::path(), path.clone()))
            }
            Some(action) => fields.push((
                crate::messages::action_json(),
                serde_json::to_string(action).unwrap_or_default(),
            )),
            None => {}
        }
        Self {
            row,
            original,
            fields,
            active: 0,
        }
    }

    fn candidate(&self) -> DomainResult<PluginManifest> {
        let mut m = self.original.clone();
        m.name = self.fields[0].1.trim().to_owned();
        let trigger = self.fields[1].1.trim();
        match m.triggers.as_mut_slice() {
            [TriggerSpec::Keyword { keywords } | TriggerSpec::Prefix { keywords, .. }]
                if keywords.len() == 1 =>
            {
                keywords[0] = trigger.to_owned();
            }
            _ => {
                m.triggers = serde_json::from_str(trigger)
                    .map_err(|e| DomainError::new(ErrorCode::ValidationFailed, e.to_string()))?
            }
        }
        if let Some(action) = &mut m.action {
            let target = self.fields[2].1.trim();
            match action {
                ActionSpec::OpenUrl { url } => *url = target.to_owned(),
                ActionSpec::SearchTemplate { url_template, .. } => {
                    *url_template = target.to_owned()
                }
                ActionSpec::OpenPath { path } => *path = target.to_owned(),
                _ => {
                    *action = serde_json::from_str(target)
                        .map_err(|e| DomainError::new(ErrorCode::ValidationFailed, e.to_string()))?
                }
            }
        }
        let json = serde_json::to_string(&m)
            .map_err(|e| DomainError::new(ErrorCode::ValidationFailed, e.to_string()))?;
        dotools_protocol::parse_strict_plugin_str(&json)
    }
}

#[derive(Clone)]
enum LocalChange {
    Shortcut(Box<(PluginRecord, ShortcutChange)>),
    Discard(String),
}

struct Review {
    change: LocalChange,
    title: String,
    details: String,
    summary: Option<String>,
    expanded: bool,
}

impl ShortcutManager {
    pub(super) fn remember(&mut self, view: LauncherView) {
        match view {
            LauncherView::Shortcuts => self.last_management = true,
            LauncherView::QuickShortcutForm => self.last_management = false,
            _ => {}
        }
    }

    pub(super) fn last_tab(&self) -> LauncherView {
        if self.last_management {
            LauncherView::Shortcuts
        } else {
            LauncherView::QuickShortcutForm
        }
    }

    pub(super) fn open_list(&mut self) {
        if !self.busy {
            self.trash = false;
            self.review = None;
            self.history = None;
            // Never discard unsaved editor text to reveal a disabled row.
        }
    }

    pub(super) fn relabel(&mut self) {
        if let Some(editor) = &mut self.editor {
            let original = Editor::new(editor.row.clone(), editor.original.clone());
            for (field, (label, _)) in editor.fields.iter_mut().zip(original.fields) {
                field.0 = label;
            }
        }
        self.review = None;
    }

    pub(super) fn showing_list(&self) -> bool {
        self.editor.is_none() && self.review.is_none() && self.history.is_none()
    }

    pub(super) fn editing(&self) -> bool {
        self.editor.is_some() && self.review.is_none()
    }

    pub(super) fn reviewing(&self) -> bool {
        self.review.is_some()
    }
}

fn changes(
    old: &PluginManifest,
    new: &PluginManifest,
    old_status: PluginStatus,
    new_status: PluginStatus,
) -> String {
    let mut fields = Vec::new();
    if old.name != new.name {
        fields.push(field(crate::messages::name(), Some(old), new, |m| {
            quote(&m.name)
        }));
    }
    if old.triggers != new.triggers {
        fields.push(field(crate::messages::triggers(), Some(old), new, |m| {
            quote(&m.shortcut_label().keywords)
        }));
    }
    if old.action != new.action || old.workflow != new.workflow || old.entry != new.entry {
        let target = |m: &PluginManifest| m.shortcut_label().destination;
        if let (Some(from), Some(to)) = (target(old), target(new))
            && from != to
        {
            fields.push(crate::messages::field_change(
                crate::messages::action(),
                from,
                to,
            ));
        } else {
            fields.push(crate::messages::action().into());
        }
    }
    if old.permissions != new.permissions {
        fields.push(crate::messages::permissions().into());
    }
    if old_status != new_status {
        let display = |status| {
            if status == PluginStatus::Active {
                crate::messages::shortcut_enabled_status()
            } else {
                crate::messages::shortcut_disabled_status()
            }
        };
        fields.push(format!("{} → {}", display(old_status), display(new_status)));
    }
    if fields.is_empty() {
        if old == new {
            crate::messages::no_manifest_change().into()
        } else {
            crate::messages::other_changes().into()
        }
    } else {
        fields.join(" · ")
    }
}

fn button(
    id: impl Into<String>,
    label: &'static str,
    cx: &Context<LauncherWindow>,
    on_click: impl Fn(&mut LauncherWindow, &mut Context<LauncherWindow>) + 'static,
) -> gpui::Stateful<gpui::Div> {
    super::controls::button(id, label, cx, move |view, cx| {
        if !view.shortcuts.busy {
            on_click(view, cx);
        }
    })
}

fn bar() -> gpui::Div {
    div().flex().flex_shrink_0().items_center().gap(px(7.))
}

fn label(text: impl Into<String>) -> gpui::Div {
    div()
        .flex_1()
        .min_w_0()
        .truncate()
        .text_sm()
        .child(text.into())
}

impl LauncherWindow {
    pub(super) fn refresh_shortcuts(&mut self) {
        self.shortcuts.labels.clear();
        self.shortcuts.issues.clear();
        self.shortcuts.app_conflicts.clear();
        self.shortcuts.unreadable.clear();
        match self.service.list_shortcuts_ui(self.shortcuts.trash) {
            Ok(records) => {
                for record in &records {
                    let checked = self.service.current_manifest_ui(record);
                    if let Ok(manifest) = &checked {
                        self.shortcuts
                            .labels
                            .insert(record.id.clone(), manifest.shortcut_label());
                    }
                    if record.origin == PluginOrigin::AiCreated
                        && let Ok(manifest) = &checked
                        && let Ok(Some(app)) = self.service.conflicting_app_ui(manifest)
                    {
                        self.shortcuts.app_conflicts.insert(record.id.clone(), app);
                    }
                    if let Err(error) = checked {
                        let reason = match error.issues.first() {
                            Some(issue) => crate::messages::incompatible(
                                quote(&issue.path),
                                quote(&issue.message),
                            ),
                            None => crate::messages::invalid_version(super::labels::error(&error)),
                        };
                        self.shortcuts.issues.insert(record.id.clone(), reason);
                    }
                }
                self.shortcuts.rows = records;
                if !self.shortcuts.trash {
                    match self.service.unreadable_shortcuts_ui() {
                        Ok(ids) => self.shortcuts.unreadable = ids,
                        Err(err) => {
                            self.state.status_message =
                                Some(crate::messages::load_error(crate::labels::error(&err)))
                        }
                    }
                }
            }
            Err(e) => {
                self.shortcuts.rows.clear();
                self.state.status_message =
                    Some(crate::messages::load_error(crate::labels::error(&e)));
            }
        }
    }

    fn update_manager(&mut self, cx: &mut Context<Self>) {
        if self.state.view == LauncherView::Shortcuts {
            self.restore_tab_input(cx);
        }
        cx.notify();
    }

    pub(super) fn exit_shortcut_detail(&mut self, cx: &mut Context<Self>) -> bool {
        if self.shortcuts.busy {
            return true;
        }
        self.state.status_message = None;
        if self.shortcuts.review.take().is_none() {
            if self.shortcuts.editor.take().is_none() && self.shortcuts.history.take().is_none() {
                return false;
            }
            self.refresh_shortcuts();
        }
        self.update_manager(cx);
        true
    }

    fn show_history(&mut self, row: PluginRecord, newest: u64, cx: &mut Context<Self>) {
        self.state.status_message = None;
        // Keep the preceding snapshot across page boundaries for comparison.
        let entries = (newest.saturating_sub(PAGE_SIZE).max(1)..=newest)
            .rev()
            .map(|rev| (rev, self.service.shortcut_revision_ui(&row.id, rev)))
            .collect();
        self.shortcuts.history = Some(History {
            row,
            entries,
            newest,
            expanded: None,
        });
        self.update_manager(cx);
    }

    fn review_change(&mut self, row: PluginRecord, change: ShortcutChange, cx: &mut Context<Self>) {
        self.state.status_message = None;
        match self.prepare_review(row, change) {
            Ok(review) => self.shortcuts.review = Some(review),
            Err(e) => {
                self.state.status_message =
                    Some(crate::messages::verify_error(crate::labels::error(&e)))
            }
        }
        self.update_manager(cx);
    }

    fn prepare_review(&self, row: PluginRecord, change: ShortcutChange) -> DomainResult<Review> {
        let before = self.service.inspect_manifest_ui(&row)?;
        let mut after = None;
        let mut restoration = None;
        let title = match &change {
            ShortcutChange::Edit(m) => {
                after = Some(m.as_ref().clone());
                crate::messages::save_changes().into()
            }
            ShortcutChange::Lock(true) => crate::messages::lock_hint().into(),
            ShortcutChange::Lock(false) => crate::messages::unlock_hint().into(),
            ShortcutChange::Delete => crate::messages::delete_hint().into(),
            ShortcutChange::Toggle(true) => crate::messages::enable_hint().into(),
            ShortcutChange::Toggle(false) => crate::messages::disable_hint().into(),
            ShortcutChange::Restore { revision, .. } => {
                let snapshot = self.service.shortcut_revision_ui(&row.id, *revision)?;
                let enabled = snapshot.restore_status() == PluginStatus::Active;
                // Expanded details stay visible by default if restoring a
                // different action, platform or grant changes launch behavior.
                restoration = Some(format!(
                    "{} · {}",
                    snapshot
                        .created_at
                        .with_timezone(&chrono::Local)
                        .format("%Y-%m-%d %H:%M"),
                    changes(
                        &before,
                        &snapshot.manifest,
                        row.status,
                        snapshot.restore_status()
                    )
                ));
                after = Some(snapshot.manifest);
                let status = if enabled {
                    crate::messages::shortcut_enabled_status()
                } else {
                    crate::messages::shortcut_disabled_status()
                };
                crate::messages::restore_hint(revision, status)
            }
        };
        let candidate = after.as_ref().unwrap_or(&before);
        let details = crate::messages::review_details(
            quote(&row.name),
            quote(&row.id),
            row.active_revision,
            field(
                crate::messages::permissions(),
                Some(&before),
                candidate,
                permissions,
            ),
            describe(Some(&before), candidate),
        );
        Ok(Review {
            title,
            details,
            expanded: restoration.is_some()
                && (before.action != candidate.action
                    || before.workflow != candidate.workflow
                    || before.permissions != candidate.permissions
                    || before.platforms != candidate.platforms
                    || before.entry != candidate.entry
                    || before.targets != candidate.targets),
            summary: restoration,
            change: LocalChange::Shortcut(Box::new((row, change))),
        })
    }

    pub(super) fn confirm_change(&mut self, cx: &mut Context<Self>) {
        if self.shortcuts.busy || self.is_composing(cx) {
            return;
        }
        let Some(review) = &self.shortcuts.review else {
            return;
        };
        self.button_focus = None;
        let change = review.change.clone();
        self.shortcuts.busy = true;
        let generation = self.view_generation;
        cx.notify();
        let svc = self.service.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.tokio.spawn(async move {
            let task = tokio::task::spawn_blocking(move || match change {
                LocalChange::Shortcut(data) => {
                    let (row, change) = *data;
                    svc.manage_shortcut_ui(&row, change).map(Some)
                }
                LocalChange::Discard(id) => svc.discard_shortcut_ui(&id).map(|_| None),
            });
            if let Ok(result) = task.await {
                let _ = tx.send(result);
            }
        });
        cx.spawn(async move |this, cx| {
            let result = rx.await;
            let _ = this.update(cx, |this, cx| {
                this.shortcuts.busy = false;
                this.shortcuts.review = None;
                let same_view = this.state.view == LauncherView::Shortcuts
                    && generation == this.view_generation;
                let previous = this.state.status_message.clone();
                match result {
                    Ok(Ok(Some(record))) => {
                        this.shortcuts.editor = None;
                        this.shortcuts.history = None;
                        this.state.status_message = Some(crate::messages::updated(
                            quote(&record.name),
                            record.active_revision,
                        ));
                        if this.state.view == LauncherView::Search {
                            this.reload_tab_data(cx);
                        }
                    }
                    Ok(Ok(None)) => {
                        this.state.status_message = Some(crate::messages::deleted().into());
                    }
                    Ok(Err(e)) => {
                        this.state.status_message =
                            Some(crate::messages::change_error(crate::labels::error(&e)))
                    }
                    Err(_) => {
                        this.state.status_message = Some(crate::messages::interrupted().into())
                    }
                }
                this.refresh_shortcuts();
                if !same_view {
                    this.state.status_message = previous;
                }
                this.update_manager(cx);
            });
        })
        .detach();
    }

    pub(super) fn preview_edit(&mut self, cx: &mut Context<Self>) {
        if self.shortcuts.busy || !self.shortcuts.editing() || self.is_composing(cx) {
            return;
        }
        if let Some(editor) = &self.shortcuts.editor {
            match editor.candidate() {
                Ok(candidate) => self.review_change(
                    editor.row.clone(),
                    ShortcutChange::Edit(Box::new(candidate)),
                    cx,
                ),
                Err(e) => {
                    self.state.status_message =
                        Some(crate::messages::check_input(crate::labels::error(&e)));
                    cx.notify();
                }
            }
        }
    }

    pub(super) fn render_shortcuts(&self, cx: &mut Context<Self>) -> gpui::Div {
        let view = div()
            .text_color(rgb(self.theme.primary))
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .gap(px(10.))
            .p(px(12.));
        let back = |cx: &mut Context<Self>| {
            button("manage-back", crate::messages::back(), cx, |this, cx| {
                this.exit_shortcut_detail(cx);
            })
        };
        if let Some(review) = &self.shortcuts.review {
            let action = match &review.change {
                LocalChange::Discard(_) => crate::messages::confirm_delete(),
                LocalChange::Shortcut(data) if matches!(data.1, ShortcutChange::Delete) => {
                    crate::messages::confirm_delete()
                }
                _ => crate::messages::confirm(),
            };
            let display = match &review.summary {
                Some(summary) if !review.expanded => summary.clone(),
                Some(summary) => format!("{summary}\n{}", review.details),
                None => review.details.clone(),
            };
            let controls = if self.shortcuts.busy {
                bar().child(label(crate::messages::updating()))
            } else {
                bar()
                    .child(back(cx).tab_index(1))
                    .children(review.summary.as_ref().map(|_| {
                        button(
                            "review-more",
                            if review.expanded {
                                crate::messages::hide_revision_details()
                            } else {
                                crate::messages::revision_details()
                            },
                            cx,
                            |this, cx| {
                                if let Some(review) = &mut this.shortcuts.review {
                                    review.expanded = !review.expanded;
                                    cx.notify();
                                }
                            },
                        )
                    }))
                    .child(
                        button("confirm-change", action, cx, Self::confirm_change)
                            .aria_keyshortcuts(super::keyboard::CONFIRM_KEYS),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(self.theme.secondary))
                            .child(super::keyboard::CONFIRM_KEYS),
                    )
            };
            return view
                .child(
                    bar().child(
                        label(review.title.clone())
                            .id("review-title")
                            .role(gpui::Role::Label)
                            .aria_label(review.title.clone()),
                    ),
                )
                .child(
                    scroll("review-body").child(
                        div()
                            .id("review-details")
                            .role(gpui::Role::Label)
                            .aria_label(display.clone())
                            .flex_shrink_0()
                            .text_xs()
                            .text_color(rgb(self.theme.secondary))
                            .child(display),
                    ),
                )
                .child(controls);
        }
        if let Some(editor) = &self.shortcuts.editor {
            let mut form = view.child(
                bar()
                    .child(label(crate::messages::edit_shortcut(quote(&editor.row.id))))
                    .child(back(cx)),
            );
            for idx in 0..editor.fields.len() {
                form = form.child(self.render_field(format!("manage-field-{idx}"), idx, cx));
            }
            return form.child(button(
                "preview-edit",
                crate::messages::preview_changes(),
                cx,
                Self::preview_edit,
            ));
        }
        if let Some(history) = &self.shortcuts.history {
            let id = history.row.id.clone();
            let mut controls = bar()
                .child(label(crate::messages::history_title(quote(
                    &history.row.name,
                ))))
                .child(button(
                    "copy-shortcut-id",
                    crate::messages::copy_shortcut_id(),
                    cx,
                    move |this, cx| {
                        this.state.status_message =
                            Some(match this.service.copy_text_to_clipboard_ui(&id) {
                                Ok(()) => crate::messages::copied().into(),
                                Err(error) => {
                                    crate::messages::copy_error(crate::labels::error(&error))
                                }
                            });
                        cx.notify();
                    },
                ))
                .child(back(cx));
            for (label, newest) in [
                (
                    crate::messages::newer(),
                    (history.newest + PAGE_SIZE).min(history.row.active_revision),
                ),
                (
                    crate::messages::older(),
                    history.newest.saturating_sub(PAGE_SIZE),
                ),
            ] {
                if newest > 0 && newest != history.newest {
                    let record = history.row.clone();
                    controls = controls.child(button(label, label, cx, move |this, cx| {
                        this.show_history(record.clone(), newest, cx)
                    }));
                }
            }
            let mut list = scroll("shortcut-history").track_scroll(&self.shortcut_focus.scroll);
            list = list.child(
                div()
                    .text_xs()
                    .child(format!("ID · {}", quote(&history.row.id))),
            );
            for (index, (rev, result)) in
                history.entries.iter().take(PAGE_SIZE as usize).enumerate()
            {
                let rev = *rev;
                let entry = match result {
                    Ok(entry) => entry,
                    Err(err) => {
                        list = list.child(
                            div()
                                .track_focus(&self.shortcut_focus.row(index, cx))
                                .debug_selector(|| format!("incompatible-revision-{rev}"))
                                .p(px(8.))
                                .child(crate::messages::history_error(
                                    rev,
                                    crate::labels::error(err),
                                )),
                        );
                        continue;
                    }
                };
                let mut row = bar().child(label(crate::messages::revision(
                    rev,
                    entry
                        .created_at
                        .with_timezone(&chrono::Local)
                        .format("%Y-%m-%d %H:%M"),
                    quote(&entry.manifest.name),
                )));
                if !history.row.locked
                    && history.row.origin != PluginOrigin::Builtin
                    && (rev != history.row.active_revision
                        || history.row.status == PluginStatus::Deleted)
                {
                    let record = history.row.clone();
                    let hash = entry.content_hash.clone();
                    row = row.child(button(
                        format!("restore-{rev}"),
                        crate::messages::preview_restore(),
                        cx,
                        move |this, cx| {
                            this.review_change(
                                record.clone(),
                                ShortcutChange::Restore {
                                    revision: rev,
                                    content_hash: hash.clone(),
                                },
                                cx,
                            );
                        },
                    ));
                }
                let expanded = history.expanded == Some(rev);
                row = row.child(button(
                    format!("revision-detail-{rev}"),
                    if expanded {
                        crate::messages::hide_revision_details()
                    } else {
                        crate::messages::revision_details()
                    },
                    cx,
                    move |this, cx| {
                        if let Some(history) = &mut this.shortcuts.history {
                            history.expanded = (!expanded).then_some(rev);
                            cx.notify();
                        }
                    },
                ));
                let previous = history
                    .entries
                    .get(index + 1)
                    .and_then(|(_, r)| r.as_ref().ok());
                let mut details = match previous {
                    Some(old) => changes(
                        &old.manifest,
                        &entry.manifest,
                        old.restore_status(),
                        entry.restore_status(),
                    ),
                    None if rev == 1 => crate::messages::initial_revision().into(),
                    None => crate::messages::revision_unavailable().into(),
                };
                if expanded {
                    details.push('\n');
                    details.push_str(&crate::messages::permission_preview(
                        permissions(&entry.manifest),
                        describe(None, &entry.manifest),
                    ));
                }
                list = list.child(
                    div()
                        .track_focus(&self.shortcut_focus.row(index, cx))
                        .flex_shrink_0()
                        .flex()
                        .flex_col()
                        .p(px(8.))
                        .gap(px(5.))
                        .rounded(px(5.))
                        .bg(rgb(self.theme.field))
                        .child(row)
                        .child(
                            div()
                                .text_xs()
                                .text_color(rgb(self.theme.secondary))
                                .child(details),
                        ),
                );
            }
            return view.child(controls).child(list);
        }

        let filter = self.search_input.read(cx).text().trim().to_lowercase();
        let mut list = scroll("shortcut-list").track_scroll(&self.shortcut_focus.scroll);
        let mut count = 0;
        for id in &self.shortcuts.unreadable {
            if !id.to_lowercase().contains(&filter) {
                continue;
            }
            let id = id.clone();
            list = list.child(
                bar()
                    .track_focus(&self.shortcut_focus.row(count, cx))
                    .child(label(crate::messages::unreadable_shortcut(quote(&id))))
                    .child(button(
                        format!("discard-{count}"),
                        crate::messages::delete(),
                        cx,
                        move |this, cx| {
                            this.state.status_message = None;
                            this.shortcuts.review = Some(Review {
                                title: crate::messages::unreadable_shortcut(quote(&id)),
                                details: crate::messages::discard_hint().into(),
                                summary: None,
                                expanded: false,
                                change: LocalChange::Discard(id.clone()),
                            });
                            this.update_manager(cx);
                        },
                    )),
            );
            count += 1;
        }
        for record in &self.shortcuts.rows {
            if !record.name.to_lowercase().contains(&filter)
                && !record.id.to_lowercase().contains(&filter)
                && !self
                    .shortcuts
                    .labels
                    .get(&record.id)
                    .is_some_and(|label| label.keywords.to_lowercase().contains(&filter))
            {
                continue;
            }
            list = list.child(
                self.shortcut_row(record, count, cx)
                    .track_focus(&self.shortcut_focus.row(count, cx)),
            );
            count += 1;
        }
        let title = if self.shortcuts.trash {
            crate::messages::trash()
        } else {
            crate::messages::manage()
        };
        let toggle = if self.shortcuts.trash {
            crate::messages::all_shortcuts()
        } else {
            crate::messages::trash()
        };
        view.child(
            bar()
                .child(label(crate::messages::manage_filter(title, count)))
                .child(button("manage-trash", toggle, cx, |this, cx| {
                    this.state.status_message = None;
                    this.shortcuts.trash = !this.shortcuts.trash;
                    this.refresh_shortcuts();
                    cx.notify();
                }))
                .child(button(
                    "manage-new",
                    crate::messages::new_shortcut(),
                    cx,
                    |this, cx| {
                        this.switch_view(LauncherView::QuickShortcutForm, cx);
                    },
                )),
        )
        .child(list)
    }

    fn shortcut_row(&self, record: &PluginRecord, idx: usize, cx: &mut Context<Self>) -> gpui::Div {
        let kind = match record.kind {
            PluginKind::Shortcut => crate::messages::shortcuts(),
            PluginKind::Workflow => crate::messages::workflow(),
            PluginKind::Plugin => crate::messages::plugin(),
        };
        let source = match record.origin {
            PluginOrigin::Builtin => crate::messages::built_in(),
            PluginOrigin::AiCreated => crate::messages::ai_created(),
            PluginOrigin::UserManual if record.modified_by_ai => crate::messages::ai_edited(),
            PluginOrigin::UserManual => crate::messages::manual_creation(),
            PluginOrigin::Community => crate::messages::community(),
        };
        let hint = self.shortcuts.labels.get(&record.id);
        let title = match hint {
            Some(hint) if !hint.keywords.is_empty() => {
                format!("{} · {}", quote(&record.name), quote(&hint.keywords))
            }
            _ => quote(&record.name),
        };
        let issue = self.shortcuts.issues.get(&record.id);
        let status = match record.status {
            PluginStatus::Active if issue.is_some() => crate::messages::cannot_run(),
            PluginStatus::Active => crate::messages::shortcut_enabled_status(),
            PluginStatus::Disabled => crate::messages::shortcut_disabled_status(),
            PluginStatus::Deleted => crate::messages::deleted(),
            PluginStatus::PendingApproval => crate::messages::inactive_legacy(),
            PluginStatus::Quarantined => crate::messages::quarantined(),
        };
        let summary = crate::messages::plugin_summary(kind, source, status, record.active_revision);
        let mut controls = bar().child(
            label(summary.clone())
                .id(("shortcut-summary", idx))
                .role(gpui::Role::Label)
                .aria_label(summary),
        );
        let change = |id: &str, label, change: ShortcutChange, cx: &mut Context<Self>| {
            let record = record.clone();
            button(format!("{id}-{idx}"), label, cx, move |this, cx| {
                this.review_change(record.clone(), change.clone(), cx);
            })
        };
        if record.origin != PluginOrigin::Builtin {
            controls = controls.child(change(
                "lock",
                if record.locked {
                    crate::messages::unlock()
                } else {
                    crate::messages::lock()
                },
                ShortcutChange::Lock(!record.locked),
                cx,
            ));
            if !record.locked
                && matches!(record.status, PluginStatus::Active | PluginStatus::Disabled)
            {
                let r = record.clone();
                controls = controls.child(button(
                    format!("edit-{idx}"),
                    crate::messages::edit(),
                    cx,
                    move |this, cx| {
                        this.state.status_message = None;
                        match this.service.inspect_manifest_ui(&r) {
                            Ok(manifest) => {
                                this.shortcuts.editor = Some(Editor::new(r.clone(), manifest))
                            }
                            Err(e) => {
                                this.state.status_message =
                                    Some(crate::messages::shortcut_error(crate::labels::error(&e)))
                            }
                        }
                        this.update_manager(cx);
                    },
                ));
                let enabled = record.status == PluginStatus::Active;
                if enabled || issue.is_none() {
                    controls = controls.child(change(
                        "toggle",
                        if enabled {
                            crate::messages::disable()
                        } else {
                            crate::messages::enable()
                        },
                        ShortcutChange::Toggle(!enabled),
                        cx,
                    ));
                }
            }
            if !record.locked && record.status != PluginStatus::Deleted {
                controls = controls.child(change(
                    "delete",
                    crate::messages::delete(),
                    ShortcutChange::Delete,
                    cx,
                ));
            }
        }
        let r = record.clone();
        controls = controls.child(button(
            format!("history-{idx}"),
            crate::messages::history(),
            cx,
            move |this, cx| {
                this.show_history(r.clone(), r.active_revision, cx);
            },
        ));
        div()
            .flex()
            .flex_col()
            .flex_shrink_0()
            .p(px(8.))
            .gap(px(5.))
            .rounded(px(6.))
            .bg(rgb(self.theme.field))
            .child(bar().child(label(title)))
            .children(
                hint.and_then(|hint| hint.destination.as_ref())
                    .map(|target| {
                        div()
                            .text_xs()
                            .truncate()
                            .text_color(rgb(self.theme.secondary))
                            .child(target.clone())
                    }),
            )
            .children(
                record
                    .created_by_client
                    .as_ref()
                    .filter(|_| record.origin == PluginOrigin::AiCreated)
                    .map(|client| {
                        div()
                            .text_xs()
                            .text_color(rgb(self.theme.secondary))
                            .child(crate::messages::source_client(quote(client)))
                    }),
            )
            .children(self.shortcuts.app_conflicts.get(&record.id).map(|app| {
                div()
                    .debug_selector(|| format!("app-conflict-{idx}"))
                    .text_xs()
                    .text_color(rgb(self.theme.warning))
                    .child(crate::messages::app_first(quote(app)))
            }))
            .children(issue.map(|reason| {
                div()
                    .debug_selector(|| format!("incompatible-{idx}"))
                    .text_xs()
                    .text_color(rgb(self.theme.warning))
                    .child(reason.clone())
            }))
            .child(controls)
    }
}
