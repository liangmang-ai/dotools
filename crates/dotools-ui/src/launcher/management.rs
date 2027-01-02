//! Local shortcut management, kept separate from the new-shortcut draft.
use super::{
    LauncherView, LauncherWindow,
    approval_details::{describe, field, permissions, quote},
};
use dotools_core::ShortcutChange;
use dotools_protocol::{
    ActionSpec, DomainError, DomainResult, ErrorCode, PluginManifest, PluginOrigin, PluginRecord,
    PluginRevisionRecord, PluginStatus, TriggerSpec,
};
use gpui::{
    ClickEvent, Context, InteractiveElement, ParentElement, StatefulInteractiveElement, Styled,
    div, px, rgb,
};

const PAGE_SIZE: u64 = 10;

#[derive(Default)]
pub(super) struct ShortcutManager {
    rows: Vec<PluginRecord>,
    trash: bool,
    editor: Option<Editor>,
    history: Option<History>,
    review: Option<Review>,
    pub(super) busy: bool,
}

struct History {
    row: PluginRecord,
    entries: Vec<PluginRevisionRecord>,
    newest: u64,
}

struct Editor {
    row: PluginRecord,
    original: PluginManifest,
    fields: Vec<(&'static str, String)>,
    active: usize,
}

impl Editor {
    fn new(row: PluginRecord, original: PluginManifest) -> Self {
        let mut fields = vec![("名称", original.name.clone())];
        match original.triggers.as_slice() {
            [TriggerSpec::Keyword { keywords } | TriggerSpec::Prefix { keywords, .. }]
                if keywords.len() == 1 =>
            {
                fields.push(("关键词", keywords[0].clone()));
            }
            _ => fields.push((
                "触发条件 JSON",
                serde_json::to_string(&original.triggers).unwrap_or_default(),
            )),
        }
        match &original.action {
            Some(ActionSpec::OpenUrl { url }) => fields.push(("网址", url.clone())),
            Some(ActionSpec::SearchTemplate { url_template, .. }) => {
                fields.push(("网址模板", url_template.clone()))
            }
            Some(ActionSpec::OpenPath { path }) => fields.push(("路径", path.clone())),
            Some(action) => fields.push((
                "动作 JSON",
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

struct Review {
    row: PluginRecord,
    change: ShortcutChange,
    title: String,
    details: String,
}

impl ShortcutManager {
    pub(super) fn step_field(&mut self, backward: bool) -> bool {
        if self.review.is_some() {
            return false;
        }
        let Some(editor) = &mut self.editor else {
            return false;
        };
        editor.active = super::navigation::next_index(editor.active, editor.fields.len(), backward);
        true
    }

    pub(super) fn input_value(&self) -> Option<String> {
        if self.review.is_some() || self.history.is_some() {
            return Some(String::new());
        }
        self.editor
            .as_ref()
            .map(|editor| editor.fields[editor.active].1.clone())
    }

    pub(super) fn set_field(&mut self, value: &str) -> bool {
        if self.review.is_some() || self.history.is_some() {
            return true;
        }
        if let Some(editor) = &mut self.editor {
            editor.fields[editor.active].1 = value.to_owned();
            return true;
        }
        false
    }
}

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
        .bg(rgb(if label == "删除" || label == "确认删除" {
            0x912c2c
        } else {
            0x27486c
        }))
        .text_color(rgb(0xffffff))
        .text_xs()
        .cursor_pointer()
        .on_click(cx.listener(move |view, event: &ClickEvent, _, cx| {
            if event.click_count() == 1 && !view.shortcuts.busy {
                on_click(view, cx);
            }
        }))
        .child(label)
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
        .text_color(rgb(0xf3f4f6))
        .child(text.into())
}

fn scroll(id: &'static str) -> gpui::Stateful<gpui::Div> {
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

impl LauncherWindow {
    pub(super) fn refresh_shortcuts(&mut self) {
        match self.service.list_shortcuts_ui(self.shortcuts.trash) {
            Ok(records) => self.shortcuts.rows = records,
            Err(e) => {
                self.shortcuts.rows.clear();
                self.state.status_message = Some(format!("加载指令失败 ({})", e.message));
            }
        }
    }

    fn update_manager(&self, cx: &mut Context<Self>) {
        if self.state.view == LauncherView::Shortcuts {
            self.restore_tab_input(cx);
        }
        cx.notify();
    }

    pub(super) fn exit_shortcut_detail(&mut self, cx: &mut Context<Self>) -> bool {
        if self.shortcuts.busy {
            return true;
        }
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
        let entries = (newest.saturating_sub(PAGE_SIZE - 1).max(1)..=newest)
            .rev()
            .map(|rev| self.service.shortcut_revision_ui(&row.id, rev))
            .collect::<DomainResult<Vec<_>>>();
        match entries {
            Ok(entries) => {
                self.shortcuts.history = Some(History {
                    row,
                    entries,
                    newest,
                })
            }
            Err(e) => self.state.status_message = Some(format!("无法核验历史版本 ({})", e.message)),
        }
        self.update_manager(cx);
    }

    fn review_change(&mut self, row: PluginRecord, change: ShortcutChange, cx: &mut Context<Self>) {
        match self.prepare_review(row, change) {
            Ok(review) => self.shortcuts.review = Some(review),
            Err(e) => self.state.status_message = Some(format!("无法核验变更 ({})", e.message)),
        }
        self.update_manager(cx);
    }

    fn prepare_review(&self, row: PluginRecord, change: ShortcutChange) -> DomainResult<Review> {
        let before = self.service.current_manifest_ui(&row)?;
        let mut after = None;
        let title = match &change {
            ShortcutChange::Edit(m) => {
                after = Some(m.as_ref().clone());
                "保存指令修改".into()
            }
            ShortcutChange::Lock(true) => "锁定后需先解锁才能更改或删除".into(),
            ShortcutChange::Lock(false) => "解锁后允许再次修改指令".into(),
            ShortcutChange::Delete => "删除后指令停止生效，可从回收站恢复".into(),
            ShortcutChange::Toggle(true) => "启用后可运行该指令".into(),
            ShortcutChange::Toggle(false) => "停用后指令将退出搜索".into(),
            ShortcutChange::Restore { revision, .. } => {
                after = Some(
                    self.service
                        .shortcut_revision_ui(&row.id, *revision)?
                        .manifest,
                );
                let status = if row.status == PluginStatus::Active {
                    "启用"
                } else {
                    "停用"
                };
                format!("恢复修订 {revision} 为新版本，恢复后{status}")
            }
        };
        let candidate = after.as_ref().unwrap_or(&before);
        let details = format!(
            "{} · {} · 修订 {}\n{}\n{}",
            quote(&row.name),
            quote(&row.id),
            row.active_revision,
            field("权限", Some(&before), candidate, permissions),
            describe(Some(&before), candidate)
        );
        Ok(Review {
            row,
            change,
            title,
            details,
        })
    }

    fn confirm_change(&mut self, cx: &mut Context<Self>) {
        let Some(review) = &self.shortcuts.review else {
            return;
        };
        let row = review.row.clone();
        let change = review.change.clone();
        self.shortcuts.busy = true;
        cx.notify();
        let svc = self.service.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.tokio.spawn(async move {
            let task = tokio::task::spawn_blocking(move || svc.manage_shortcut_ui(&row, change));
            if let Ok(result) = task.await {
                let _ = tx.send(result);
            }
        });
        cx.spawn(async move |this, cx| {
            let result = rx.await;
            let _ = this.update(cx, |this, cx| {
                this.shortcuts.busy = false;
                this.shortcuts.review = None;
                match result {
                    Ok(Ok(record)) => {
                        this.shortcuts.editor = None;
                        this.shortcuts.history = None;
                        this.state.status_message = Some(format!(
                            "已更新 {} · 修订 {}",
                            quote(&record.name),
                            record.active_revision
                        ));
                        if this.state.view == LauncherView::Search {
                            this.reload_tab_data(cx);
                        }
                    }
                    Ok(Err(e)) => {
                        this.state.status_message = Some(format!("变更失败 ({})", e.message))
                    }
                    Err(_) => this.state.status_message = Some("指令变更已中断".into()),
                }
                this.refresh_shortcuts();
                this.update_manager(cx);
            });
        })
        .detach();
    }

    pub(super) fn render_shortcuts(&self, cx: &mut Context<Self>) -> gpui::Div {
        let view = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .gap(px(10.))
            .p(px(12.));
        let back = |cx: &mut Context<Self>| {
            button("manage-back", "返回", cx, |this, cx| {
                this.exit_shortcut_detail(cx);
            })
        };
        if let Some(review) = &self.shortcuts.review {
            let action = match review.change {
                ShortcutChange::Delete => "确认删除",
                _ => "确认变更",
            };
            let controls = if self.shortcuts.busy {
                bar().child(label("正在更新…"))
            } else {
                bar().child(back(cx)).child(button(
                    "confirm-change",
                    action,
                    cx,
                    Self::confirm_change,
                ))
            };
            return view
                .child(bar().child(label(review.title.clone())))
                .child(
                    scroll("review-body").child(
                        div()
                            .flex_shrink_0()
                            .text_xs()
                            .text_color(rgb(0xd1d5db))
                            .child(review.details.clone()),
                    ),
                )
                .child(controls);
        }
        if let Some(editor) = &self.shortcuts.editor {
            let mut form = view.child(
                bar()
                    .child(label(format!(
                        "编辑 {} · 点击字段后在顶部修改",
                        quote(&editor.row.id)
                    )))
                    .child(back(cx)),
            );
            for (idx, (name, value)) in editor.fields.iter().enumerate() {
                form = form.child(
                    bar()
                        .id(("manage-field", idx))
                        .role(gpui::Role::Button)
                        .aria_label(format!("编辑{name}"))
                        .debug_selector(|| format!("manage-field-{idx}"))
                        .px(px(10.))
                        .py(px(8.))
                        .rounded(px(5.))
                        .cursor_pointer()
                        .bg(rgb(if idx == editor.active {
                            0x27486c
                        } else {
                            0x252c39
                        }))
                        .child(div().text_xs().text_color(rgb(0x93c5fd)).child(*name))
                        .child(label(quote(value)))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if let Some(editor) = &mut this.shortcuts.editor {
                                editor.active = idx;
                                this.update_manager(cx);
                            }
                        })),
                );
            }
            return form.child(button("preview-edit", "检查修改", cx, |this, cx| {
                if this.search_input.read(cx).is_composing() {
                    return;
                }
                if let Some(editor) = &this.shortcuts.editor {
                    match editor.candidate() {
                        Ok(candidate) => this.review_change(
                            editor.row.clone(),
                            ShortcutChange::Edit(Box::new(candidate)),
                            cx,
                        ),
                        Err(e) => {
                            this.state.status_message = Some(format!("检查输入 ({})", e.message));
                            cx.notify();
                        }
                    }
                }
            }));
        }
        if let Some(history) = &self.shortcuts.history {
            let mut controls = bar()
                .child(label(format!("历史版本 · {}", quote(&history.row.name))))
                .child(back(cx));
            for (label, newest) in [
                (
                    "较新",
                    (history.newest + PAGE_SIZE).min(history.row.active_revision),
                ),
                ("较早", history.newest.saturating_sub(PAGE_SIZE)),
            ] {
                if newest > 0 && newest != history.newest {
                    let record = history.row.clone();
                    controls = controls.child(button(label, label, cx, move |this, cx| {
                        this.show_history(record.clone(), newest, cx)
                    }));
                }
            }
            let mut list = scroll("shortcut-history");
            for entry in &history.entries {
                let rev = entry.revision;
                let mut row = bar().child(label(format!(
                    "修订 {rev} · {} · {}",
                    entry
                        .created_at
                        .with_timezone(&chrono::Local)
                        .format("%Y-%m-%d %H:%M"),
                    quote(&entry.manifest.name)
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
                        "预览恢复",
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
                let details = format!(
                    "权限 {}\n{}",
                    permissions(&entry.manifest),
                    describe(None, &entry.manifest)
                );
                list = list.child(
                    div()
                        .flex_shrink_0()
                        .flex()
                        .flex_col()
                        .p(px(8.))
                        .gap(px(5.))
                        .rounded(px(5.))
                        .bg(rgb(0x252c39))
                        .child(row)
                        .child(div().text_xs().text_color(rgb(0xd1d5db)).child(details)),
                );
            }
            return view.child(controls).child(list);
        }

        let filter = self.search_input.read(cx).text().trim().to_lowercase();
        let mut list = scroll("shortcut-list");
        let mut count = 0;
        for record in &self.shortcuts.rows {
            if !record.name.to_lowercase().contains(&filter)
                && !record.id.to_lowercase().contains(&filter)
            {
                continue;
            }
            list = list.child(self.shortcut_row(record, count, cx));
            count += 1;
        }
        let title = if self.shortcuts.trash {
            "回收站"
        } else {
            "管理指令"
        };
        let toggle = if self.shortcuts.trash {
            "全部指令"
        } else {
            "回收站"
        };
        view.child(
            bar()
                .child(label(format!("{title} · {count} 项 · 顶部可搜索名称或 ID")))
                .child(button("manage-trash", toggle, cx, |this, cx| {
                    this.shortcuts.trash = !this.shortcuts.trash;
                    this.refresh_shortcuts();
                    cx.notify();
                }))
                .child(button("manage-new", "新建指令", cx, |this, cx| {
                    this.switch_view(LauncherView::QuickShortcutForm, cx);
                })),
        )
        .child(list)
    }

    fn shortcut_row(&self, record: &PluginRecord, idx: usize, cx: &mut Context<Self>) -> gpui::Div {
        let source = match record.origin {
            PluginOrigin::Builtin => "内置",
            PluginOrigin::AiCreated => "AI 创建",
            PluginOrigin::UserManual => "手动创建",
            PluginOrigin::Community => "社区",
        };
        let status = match record.status {
            PluginStatus::Active => "启用",
            PluginStatus::Disabled => "停用",
            PluginStatus::Deleted => "已删除",
            PluginStatus::PendingApproval => "待审批",
            PluginStatus::Quarantined => "已隔离",
        };
        let mut controls = bar().child(label(format!(
            "{source} · {status} · 修订 {}",
            record.active_revision
        )));
        let change = |id: &str, label, change: ShortcutChange, cx: &mut Context<Self>| {
            let record = record.clone();
            button(format!("{id}-{idx}"), label, cx, move |this, cx| {
                this.review_change(record.clone(), change.clone(), cx);
            })
        };
        if record.origin != PluginOrigin::Builtin {
            controls = controls.child(change(
                "lock",
                if record.locked { "解锁" } else { "锁定" },
                ShortcutChange::Lock(!record.locked),
                cx,
            ));
            if !record.locked
                && matches!(record.status, PluginStatus::Active | PluginStatus::Disabled)
            {
                let r = record.clone();
                controls = controls.child(button(
                    format!("edit-{idx}"),
                    "编辑",
                    cx,
                    move |this, cx| {
                        match this.service.current_manifest_ui(&r) {
                            Ok(manifest) => {
                                this.shortcuts.editor = Some(Editor::new(r.clone(), manifest))
                            }
                            Err(e) => {
                                this.state.status_message =
                                    Some(format!("读取指令失败 ({})", e.message))
                            }
                        }
                        this.update_manager(cx);
                    },
                ));
                let enabled = record.status == PluginStatus::Active;
                controls = controls.child(change(
                    "toggle",
                    if enabled { "停用" } else { "启用" },
                    ShortcutChange::Toggle(!enabled),
                    cx,
                ));
            }
            if !record.locked && record.status != PluginStatus::Deleted {
                controls = controls.child(change("delete", "删除", ShortcutChange::Delete, cx));
            }
        }
        let r = record.clone();
        controls = controls.child(button(
            format!("history-{idx}"),
            "历史版本",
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
            .bg(rgb(0x252c39))
            .child(bar().child(label(format!(
                "{} · {}",
                quote(&record.name),
                quote(&record.id)
            ))))
            .child(controls)
    }
}
