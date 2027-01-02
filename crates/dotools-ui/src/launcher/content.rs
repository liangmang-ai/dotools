//! Explicit pastes expose local tools. Catalog previews only use literal samples.
//! Neither the content nor a catalog request is sent to a remote service.
use super::{
    AppService, LauncherView, LauncherWindow,
    controls::{button, scroll},
};
use crate::{input::PasteKind, messages as m};
use dotools_core::ShortcutChange;
use dotools_protocol::{
    CURRENT_API_VERSION, CURRENT_SCHEMA_VERSION, DomainResult, ErrorCode, PluginManifest,
    PluginOrigin, PluginRecord, PluginStatus, parse_strict_plugin_bytes,
};
use gpui::{AnyElement, Context, IntoElement, ParentElement, Styled, div, px, rgb};

#[derive(Clone, Copy)]
struct Template {
    id: &'static str,
    name: &'static str,
    prefix: &'static str,
    targets: &'static [&'static str],
}
const TOOLS: [Template; 2] = [
    Template {
        id: "catalog-github",
        name: "GitHub",
        prefix: "ghfind",
        targets: &[
            "https://github.com/search?q={query}",
            "https://github.com/search?type=repositories&q={query}",
        ],
    },
    Template {
        id: "catalog-docsrs",
        name: "docs.rs",
        prefix: "rsfind",
        targets: &["https://docs.rs/releases/search?query={query}"],
    },
];
impl Template {
    fn manifest(self, index: usize) -> DomainResult<PluginManifest> {
        let manifest = serde_json::json!({
            "schema_version":CURRENT_SCHEMA_VERSION, "api_version":CURRENT_API_VERSION,
            "id":self.id,"name":self.name,"version":format!("1.{}.0",index),
            "kind":"shortcut","runtime":"declarative",
            "permissions":[{"kind":"open_url","schemes":["https"]}],
            "triggers":[{"type":"prefix","keywords":[self.prefix]}],
            "action":{"type":"search_template","url_template":self.targets[index],"encode_query":true}
        });
        parse_strict_plugin_bytes(manifest.to_string().as_bytes())
    }
    fn activatable(manifest: &PluginManifest, service: &AppService) -> bool {
        let check = manifest.preflight();
        check.activatable
            && check
                .triggers
                .iter()
                .any(|trigger| trigger.kind == "prefix" && trigger.available)
            && matches!(service.conflicting_app_ui(manifest), Ok(None))
    }
    fn available_for_install(self, service: &AppService) -> bool {
        let Ok(candidate) = self.manifest(0) else {
            return false;
        };
        if !Self::activatable(&candidate, service) {
            return false;
        }
        // Consult the local index with the literal catalog prefix only. The
        // writer repeats the complete binding check against its live inventory.
        let Ok((matches, disabled)) = service.search_launcher_ui(self.prefix, 10) else {
            return false;
        };
        !disabled
            && !matches.items.iter().any(|item| {
                item.shortcut_label.as_ref().is_some_and(|label| {
                    label
                        .keywords
                        .split(',')
                        .any(|key| key.trim().eq_ignore_ascii_case(self.prefix))
                })
            })
    }
    fn inspect(self, service: &AppService) -> Installed {
        if service.safe_mode() {
            return Installed::Unavailable;
        }
        let row = match service.plugin_record_ui(self.id) {
            Ok(row) => row,
            Err(e) if e.code == ErrorCode::NotFound && self.available_for_install(service) => {
                return Installed::Absent;
            }
            Err(_) => return Installed::Unavailable,
        };
        if row.status == PluginStatus::Deleted {
            return Installed::Removed;
        }
        // A matching name or ID never establishes provenance. Only update an
        // exact shipped manifest with its original capability set and origin.
        if row.origin != PluginOrigin::UserManual
            || row.modified_by_ai
            || row.locked
            || !matches!(row.status, PluginStatus::Active | PluginStatus::Disabled)
        {
            return Installed::Unavailable;
        }
        let Ok(manifest) = service.current_manifest_ui(&row) else {
            return Installed::Unavailable;
        };
        if manifest.permissions != row.approved_permissions
            || !Self::activatable(&manifest, service)
        {
            return Installed::Unavailable;
        }
        let Some(index) =
            (0..self.targets.len()).find(|&i| self.manifest(i).as_ref().ok() == Some(&manifest))
        else {
            return Installed::Unavailable;
        };
        Installed::Known(Box::new(row), index)
    }
}
enum Installed {
    Absent,
    Removed,
    Unavailable,
    Known(Box<PluginRecord>, usize),
}
#[derive(Default)]
pub(super) struct ContentTools {
    pasted: Option<PasteKind>,
    // Scope the result to the template the user selected, including across
    // refreshes and temporary tab changes. Never retain a copy of the paste.
    reviewed_template: Option<(&'static str, String, String)>,
    catalog: Option<Vec<Installed>>,
    preview: Option<usize>,
    epoch: u64,
    pub(super) busy: bool,
}
impl ContentTools {
    pub(super) fn clear_template(&mut self) {
        self.reviewed_template = None;
    }
    pub(super) fn restrict_template(
        &mut self,
        query: &str,
        items: &mut Vec<dotools_protocol::SearchItem>,
    ) -> bool {
        let Some((prefix, id, digest)) = &self.reviewed_template else {
            return false;
        };
        if !query
            .strip_prefix(prefix)
            .is_some_and(|suffix| suffix.starts_with(' '))
        {
            self.reviewed_template = None;
            return false;
        }
        items.retain(|item| {
            matches!(&item.target, dotools_protocol::ItemTarget::Plugin { plugin_id } if plugin_id == id)
                && item.launch_manifest_digest.as_ref() == Some(digest)
        });
        true
    }
    pub(super) fn unsupported_paste(&self) -> bool {
        matches!(self.pasted, Some(PasteKind::Multiple | PasteKind::Image))
    }
    pub(super) fn blocks_results(&self) -> bool {
        self.is_open() || self.unsupported_paste()
    }
    pub(super) fn path_paste(&self) -> bool {
        self.pasted == Some(PasteKind::File)
    }
    pub(super) fn is_open(&self) -> bool {
        self.catalog.is_some()
    }
    pub(super) fn reset(&mut self) {
        self.epoch = self.epoch.wrapping_add(1);
        self.catalog = None;
        self.preview = None;
        self.pasted = None;
        self.busy = false;
    }
}

impl LauncherWindow {
    pub(super) fn fill_search(&mut self, text: &str, cx: &mut Context<Self>) {
        self.search_input
            .update(cx, |input, cx| input.restore_draft(text.to_owned(), cx));
        self.on_query_updated(text, cx);
    }
    pub(super) fn receive_paste(&mut self, kind: PasteKind, cx: &mut Context<Self>) {
        if matches!(kind, PasteKind::Multiple | PasteKind::Image) {
            self.fill_search("", cx);
        }
        self.queries.cancel_activation();
        self.content.pasted = Some(kind);
        cx.notify();
    }
    pub(super) fn has_content_bar(&self) -> bool {
        !self.content.is_open()
            && !self.queries.pending
            && (self.content.pasted.is_some()
                || (!self.queries.displayed_query.is_empty()
                    && self.state.items.is_empty()
                    && self.queries.calculation.is_none()))
    }
    pub(super) fn content_bar(&self, cx: &Context<Self>) -> Option<AnyElement> {
        if !self.has_content_bar() {
            return None;
        }
        let mut bar = div()
            .flex()
            .items_center()
            .gap(px(6.))
            .px(px(12.))
            .py(px(5.))
            .flex_shrink_0()
            .text_xs()
            .text_color(rgb(self.theme.secondary));
        match self.content.pasted {
            Some(PasteKind::Text) => {
                bar = bar.child(m::content_local());
                for (key, label, transform) in [
                    (
                        "content-upper",
                        m::content_upper(),
                        str::to_uppercase as fn(&str) -> String,
                    ),
                    ("content-trim", m::content_trim(), |s: &str| {
                        s.trim().to_owned()
                    }),
                ] {
                    bar = bar.child(button(key, label, cx, move |v, cx| {
                        if v.content.pasted != Some(PasteKind::Text) || v.is_composing(cx) {
                            return;
                        }
                        let converted = transform(v.search_input.read(cx).text());
                        cx.write_to_clipboard(gpui::ClipboardItem::new_string(converted));
                        v.state.status_message = Some(m::copied().into());
                        cx.notify();
                    }));
                }
            }
            Some(PasteKind::Image) => bar = bar.child(m::content_image()),
            Some(PasteKind::Multiple) => bar = bar.child(m::content_single()),
            Some(PasteKind::File) => {
                if let Some(item) = self
                    .service
                    .pasted_file_ui(self.search_input.read(cx).text())
                {
                    for (id, label, action) in [
                        (
                            "content-path",
                            m::copy_path(),
                            dotools_core::FileAction::CopyPath,
                        ),
                        (
                            "content-reveal",
                            m::reveal_file(),
                            dotools_core::FileAction::Reveal,
                        ),
                    ] {
                        let item = item.clone();
                        bar = bar.child(button(id, label, cx, move |v, cx| {
                            if v.content.path_paste()
                                && !v.is_composing(cx)
                                && item.subtitle.as_deref() == Some(v.search_input.read(cx).text())
                            {
                                v.run_file_action(item.clone(), action, cx);
                            }
                        }));
                    }
                } else {
                    bar = bar.child(m::content_single());
                }
            }
            None => {}
        }
        Some(
            bar.child(button(
                "content-catalog",
                m::content_catalog(),
                cx,
                |v, cx| v.open_catalog(cx),
            ))
            .into_any_element(),
        )
    }
    pub(super) fn open_catalog(&mut self, cx: &mut Context<Self>) {
        self.queries.cancel_activation();
        self.state.status_message = None;
        self.content.preview = None;
        self.content.catalog = Some(TOOLS.iter().map(|t| t.inspect(&self.service)).collect());
        cx.notify();
    }
    pub(super) fn close_catalog(&mut self, cx: &mut Context<Self>) {
        let pasted = self.content.pasted;
        self.content.reset();
        self.content.pasted = pasted;
        self.state.status_message = None;
        self.button_focus = None;
        cx.notify();
    }
    fn install_template(&mut self, idx: usize, cx: &mut Context<Self>) {
        if self.content.busy || self.service.safe_mode() {
            return;
        }
        let tool = TOOLS[idx];
        let update = match self.content.catalog.as_ref().and_then(|rows| rows.get(idx)) {
            Some(Installed::Absent) => None,
            Some(Installed::Known(row, ver)) if ver + 1 < tool.targets.len() => {
                Some((row.clone(), ver + 1))
            }
            _ => return,
        };
        self.content.busy = true;
        let epoch = self.content.epoch;
        let service = self.service.clone();
        let (send, write) = tokio::sync::oneshot::channel();
        self.tokio.spawn(async move {
            let result = tokio::task::spawn_blocking(move || {
                if let Some((reviewed, index)) = update {
                    service.manage_shortcut_ui(
                        &reviewed,
                        ShortcutChange::Edit(Box::new(tool.manifest(index)?)),
                    )
                } else {
                    let manifest = tool.manifest(0)?;
                    service.create_local_shortcut_ui(&serde_json::json!(manifest).to_string())
                }
            })
            .await;
            if let Ok(result) = result {
                let _ = send.send(result);
            }
        });
        cx.spawn(async move |this, cx| {
            let result = write.await;
            let _ = this.update(cx, |v, cx| {
                if v.content.epoch != epoch || !v.content.is_open() {
                    return;
                }
                v.content.busy = false;
                v.open_catalog(cx);
                v.state.status_message = Some(
                    match result {
                        Ok(Ok(_)) => m::content_installed(),
                        Ok(Err(e)) if e.code == ErrorCode::RevisionConflict => m::content_changed(),
                        _ => m::content_conflict(),
                    }
                    .into(),
                );
                v.refresh_search(cx);
                cx.notify();
            });
        })
        .detach();
    }
    pub(super) fn catalog_panel(&self, cx: &Context<Self>) -> AnyElement {
        let mut list = scroll("content-tools")
            .px(px(14.))
            .py(px(8.))
            .text_sm()
            .text_color(rgb(self.theme.primary))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .child(m::content_catalog())
                    .child(button("catalog-back", m::back(), cx, |v, cx| {
                        v.close_catalog(cx)
                    }))
                    .child(button(
                        "catalog-manage",
                        m::content_manage(),
                        cx,
                        |v, cx| v.switch_view(LauncherView::Shortcuts, cx),
                    )),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(self.theme.secondary))
                    .child(m::content_source()),
            );
        for (idx, (tool, status)) in TOOLS
            .iter()
            .zip(self.content.catalog.iter().flatten())
            .enumerate()
        {
            let (version, state, action) = match status {
                Installed::Absent => (0, m::content_available(), Some(m::content_install())),
                Installed::Removed => (0, m::content_removed(), None),
                Installed::Unavailable => (0, m::content_unavailable(), None),
                Installed::Known(row, ver) => (
                    *ver,
                    if row.status == PluginStatus::Active {
                        m::shortcut_enabled_status()
                    } else {
                        m::shortcut_disabled_status()
                    },
                    (*ver + 1 < tool.targets.len()).then_some(m::content_upgrade()),
                ),
            };
            let mut bar = div()
                .flex()
                .items_center()
                .gap(px(8.))
                .child(format!("{}  1.{}.0 · {}", tool.name, version, state))
                .child(button(
                    format!("catalog-try-{idx}"),
                    m::content_try(),
                    cx,
                    move |v, cx| {
                        v.content.preview = Some(idx);
                        cx.notify();
                    },
                ));
            if !self.content.busy
                && let Some(action) = action
            {
                bar = bar.child(button(
                    format!("catalog-install-{idx}"),
                    action,
                    cx,
                    move |v, cx| v.install_template(idx, cx),
                ));
            }
            if let Installed::Known(row, _) = status
                && row.status == PluginStatus::Active
                && self.content.pasted == Some(PasteKind::Text)
                && !self.content.busy
            {
                let reviewed = row.clone();
                bar = bar.child(button(
                    format!("catalog-fill-{idx}"),
                    m::content_fill(),
                    cx,
                    move |v, cx| {
                        if !v.content.is_open()
                            || v.content.busy
                            || v.content.pasted != Some(PasteKind::Text)
                        {
                            return;
                        }
                        // Verify the exact row that rendered this button, including
                        // status, origin, revision and hash, before reading the paste.
                        if !matches!(TOOLS[idx].inspect(&v.service),
                            Installed::Known(current, current_version)
                                if current_version == version && current == reviewed)
                        {
                            v.open_catalog(cx);
                            v.state.status_message = Some(m::content_changed().into());
                            return;
                        }
                        let query =
                            format!("{} {}", TOOLS[idx].prefix, v.search_input.read(cx).text());
                        v.close_catalog(cx);
                        v.fill_search(&query, cx);
                        v.content.reviewed_template = Some((
                            TOOLS[idx].prefix,
                            reviewed.id.clone(),
                            reviewed.content_hash.clone(),
                        ));
                    },
                ));
            }
            let mut card = div()
                .flex()
                .flex_col()
                .gap(px(5.))
                .flex_shrink_0()
                .py(px(8.))
                .border_t_1()
                .border_color(rgb(self.theme.secondary))
                .child(bar)
                .child(div().text_xs().child(format!(
                    "{} rust  →  {}",
                    tool.prefix, tool.targets[version]
                )));
            if version + 1 < tool.targets.len() && matches!(status, Installed::Known(..)) {
                card = card.child(div().text_xs().child(format!(
                    "1.1.0 · {} · {}",
                    m::content_unchanged(),
                    tool.targets[version + 1]
                )));
            }
            if self.content.preview == Some(idx) {
                card = card.child(div().text_xs().text_color(rgb(self.theme.accent)).child(
                    format!(
                        "{}  {}",
                        m::content_dry(),
                        tool.targets[version].replace("{query}", "rust")
                    ),
                ));
            }
            list = list.child(card);
        }
        list.into_any_element()
    }
}
