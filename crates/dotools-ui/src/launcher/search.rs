use super::*;

const DISABLED_NOTICE: &str = "builtin:disabled-shortcut";

pub(super) fn disabled_notice() -> SearchItem {
    use dotools_protocol::{ActionSpec, ItemId, ItemTarget};
    SearchItem {
        id: ItemId::new(DISABLED_NOTICE),
        kind: ItemKind::BuiltinCommand,
        target: ItemTarget::Builtin {
            command_id: DISABLED_NOTICE.into(),
        },
        title: crate::messages::disabled_trigger().into(),
        subtitle: Some(crate::messages::manage_trigger().into()),
        launch_preview: None,
        launch_manifest_digest: None,
        shortcut_label: None,
        icon: None,
        badge: None,
        source_hint: None,
        stale: false,
        primary_action: ActionSpec::PromptHandover {
            message: crate::messages::manage().into(),
        },
        secondary_actions: Vec::new(),
    }
}

pub(super) fn requires_enter(item: &SearchItem) -> bool {
    item.id.0.starts_with("builtin:direct:") || item.badge.as_deref() == Some("direct-directory")
}

pub(super) fn search_title(item: &SearchItem) -> String {
    use crate::messages as m;
    match item.id.0.as_str() {
        "builtin:direct:https" => return m::open_website().into(),
        "builtin:direct:bluetooth" => return m::bluetooth_settings().into(),
        "builtin:direct:nightlight" => return m::night_settings().into(),
        "builtin:direct:sound" => return m::sound_settings().into(),
        _ if item.badge.as_deref() == Some("direct-directory") => {
            return m::open_directory().into();
        }
        _ => {}
    }
    if let Some(label) = &item.shortcut_label
        && !label.keywords.is_empty()
    {
        return format!("{} · {}", item.title, label.keywords);
    }
    item.title.clone()
}

fn unavailable_template(item: &SearchItem) -> bool {
    item.shortcut_label
        .as_ref()
        .is_some_and(|label| label.sends_query && label.destination.is_none())
}

// A result row can elide a long domain or an entire workflow step. The
// expanded view uses only fixed, protocol-verified template destinations.
pub(super) fn template_targets(item: &SearchItem) -> Option<&str> {
    let label = item.shortcut_label.as_ref()?;
    label.destination.as_deref().filter(|_| label.sends_query)
}

pub(super) fn launch_description(item: &SearchItem, target: &str) -> String {
    if !item
        .shortcut_label
        .as_ref()
        .is_some_and(|label| label.sends_query)
    {
        return target.to_owned();
    }
    if unavailable_template(item) {
        return crate::messages::template_unavailable().into();
    }
    let scope = if matches!(
        &item.primary_action,
        dotools_protocol::ActionSpec::RunPlugin { input: Some(_), .. }
    ) {
        crate::messages::template_suffix()
    } else {
        crate::messages::template_entire_input()
    };
    format!("{target} · {scope}")
}

pub(super) fn search_subtitle(item: &SearchItem) -> String {
    if item.kind == ItemKind::Calculator {
        return if item.badge.as_deref() == Some("≈") {
            crate::messages::approximate_result()
        } else {
            crate::messages::copy_result()
        }
        .into();
    }
    if item.id.0 == "builtin:ts-now"
        && let Ok(seconds) = item.title.parse()
        && let Some(time) = chrono::DateTime::from_timestamp(seconds, 0)
    {
        return crate::messages::clock_reading(
            time.format("%Y-%m-%d %H:%M:%S"),
            time.with_timezone(&chrono::Local)
                .format("%Y-%m-%d %H:%M:%S"),
        );
    }
    if item.id.0 == "builtin:uuid" {
        return crate::messages::copy_uuid().into();
    }
    let subtitle = item
        .launch_preview
        .as_deref()
        .or_else(|| item.shortcut_label.as_ref()?.destination.as_deref())
        .or(item.subtitle.as_deref())
        .filter(|s| !s.trim().is_empty())
        .map(|target| launch_description(item, target))
        .unwrap_or_else(|| {
            let path = item.source_hint.as_deref().unwrap_or_default();
            if path.chars().count() <= 44 {
                return path.to_owned();
            }
            // A long file name is already shown on the first line. Preserve
            // space for the parent folder that distinguishes identical names.
            let path = path
                .strip_suffix(&item.title)
                .filter(|p| p.ends_with(['/', '\\']))
                .unwrap_or(path);
            let len = path.chars().count();
            if len <= 44 {
                return path.to_owned();
            }
            let head = path.chars().take(12).collect::<String>();
            let tail = path.chars().skip(len - 31).collect::<String>();
            format!("{head}…{tail}")
        });
    if item.stale {
        if subtitle.is_empty() {
            crate::messages::stale().into()
        } else {
            crate::messages::stale_item(subtitle)
        }
    } else {
        subtitle
    }
}

pub(super) fn kind_badge(kind: ItemKind) -> &'static str {
    match kind {
        ItemKind::Application => crate::messages::app(),
        ItemKind::File => crate::messages::file(),
        ItemKind::Directory => crate::messages::folder(),
        ItemKind::Shortcut => crate::messages::shortcut(),
        ItemKind::Workflow => crate::messages::flow(),
        ItemKind::Plugin => crate::messages::plugin(),
        ItemKind::Calculator => crate::messages::calculation(),
        ItemKind::BuiltinCommand => crate::messages::command(),
        ItemKind::Clipboard => crate::messages::clipboard(),
        ItemKind::Reminder => crate::messages::reminders(),
    }
}

impl LauncherWindow {
    /// Non-blocking item activation off GPUI UI thread.
    pub(super) fn activate_item(&mut self, item: SearchItem, cx: &mut Context<Self>) {
        let id = item.id.clone();
        if !self.is_visible() || self.state.view != LauncherView::Search || self.queries.pending {
            return;
        }
        if id.0 == DISABLED_NOTICE && item.kind == ItemKind::BuiltinCommand {
            self.shortcuts.open_list();
            self.tab_inputs.insert(
                LauncherView::Shortcuts,
                self.search_input
                    .read(cx)
                    .committed_text()
                    .trim()
                    .to_owned(),
            );
            self.switch_view(LauncherView::Shortcuts, cx);
            return;
        }
        if unavailable_template(&item) {
            self.state.status_message = Some(crate::messages::template_unavailable().into());
            cx.notify();
            return;
        }
        if !self.activating.insert(id.clone()) {
            return;
        }
        // A late completion must not dismiss a new query or a reopened window.
        self.activation_epoch = self.activation_epoch.wrapping_add(1);
        let epoch = self.activation_epoch;
        let input = self.search_input.read(cx).text().to_string();
        let svc = self.service.clone();
        let direct = requires_enter(&item);
        let setting = matches!(
            item.id.0.as_str(),
            "builtin:direct:bluetooth" | "builtin:direct:nightlight" | "builtin:direct:sound"
        );
        let title = search_title(&item);
        let kind = item.kind;
        let file_path = match &item.primary_action {
            dotools_protocol::ActionSpec::OpenPath { path }
                if matches!(kind, ItemKind::File | ItemKind::Directory) =>
            {
                Some(path.clone())
            }
            _ => None,
        };
        self.queries.missing_file = None;
        self.state.status_message = Some(crate::messages::starting(&title));
        cx.notify();

        let (tx, rx) = tokio::sync::oneshot::channel();
        self.tokio.spawn(async move {
            let res = svc.activate_ui_item(&item, &input, false).await;
            let _ = tx.send(res);
        });
        cx.spawn(async move |this, cx| {
            let result = rx.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.activating.remove(&id);
                if this.activation_epoch != epoch {
                    return;
                }
                match result {
                    Ok(Ok(res)) => {
                        let message = if direct
                            && res.outcome == dotools_protocol::ExecutionOutcome::Succeeded
                        {
                            crate::messages::file_action_requested().into()
                        } else {
                            labels::activation(kind, &title, res.outcome, &res.message)
                        };
                        if res.outcome == dotools_protocol::ExecutionOutcome::Succeeded {
                            this.show_success(message, cx);
                        } else {
                            this.state.status_message = Some(message);
                        }
                        this.refresh_search(cx);
                        // Finishing a launch is not itself a blur. Never cancel
                        // a fresh preedit if the user is still typing here.
                        if res.outcome == dotools_protocol::ExecutionOutcome::Succeeded
                            && !this.search_input.read(cx).is_composing()
                        {
                            this.auto_hide(window, cx);
                        }
                    }
                    Err(_) => {
                        this.state.status_message = Some(crate::messages::run_interrupted().into())
                    }
                    Ok(Err(_)) if setting => {
                        this.state.status_message =
                            Some(crate::messages::settings_unavailable().into());
                    }
                    Ok(Err(e))
                        if e.code == dotools_protocol::ErrorCode::NotFound
                            && file_path.is_some() =>
                    {
                        this.queries.missing_file = file_path;
                        this.state.status_message = Some(crate::messages::missing_file().into());
                    }
                    Ok(Err(e)) if e.code == dotools_protocol::ErrorCode::RevisionConflict => {
                        this.refresh_search(cx);
                        this.state.status_message = Some(crate::messages::review_launch().into());
                    }
                    Ok(Err(e)) => {
                        this.state.status_message =
                            Some(crate::messages::run_error(labels::error(&e)));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn row_is_visible(&self, index: usize, cx: &Context<Self>) -> bool {
        let (scroll_handle, child_ix) = if self.is_home_grid_active(cx) {
            (&self.home_scroll, Self::home_scroll_row_for_index(index))
        } else {
            (&self.search_scroll, index)
        };
        let viewport = scroll_handle.bounds();
        scroll_handle
            .bounds_for_item(child_ix)
            .is_some_and(|mut row| {
                row.origin += scroll_handle.offset();
                row.top() >= viewport.top() && row.bottom() <= viewport.bottom()
            })
    }

    pub(super) fn unseen_launch_target(&self, index: usize, cx: &Context<Self>) -> bool {
        let Some(preview) = self
            .state
            .items
            .get(index)
            .and_then(|item| item.launch_preview.as_deref())
        else {
            return false;
        };
        if self.is_home_grid_active(cx) {
            !self
                .home_launch_targets()
                .any(|(_, shown)| shown == preview)
        } else {
            // A number shortcut can point at a visible row whose full
            // destination list has not yet been selected for review.
            (index != self.state.selected_index
                && template_targets(&self.state.items[index]).is_some())
                || !self.row_is_visible(index, cx)
        }
    }

    pub(super) fn activate_visible_selection(&mut self, cx: &mut Context<Self>) {
        let Some(item) = self.state.selected_item().cloned() else {
            return;
        };
        // A manual scroll or a number shortcut may target a hidden row.
        // Reveal the whole selection before accepting an activation.
        let index = self.state.selected_index;
        let visible = self.row_is_visible(index, cx);
        self.reveal_selected_item(cx);
        if visible {
            self.activate_item(item, cx);
        } else {
            cx.notify();
        }
    }
}
