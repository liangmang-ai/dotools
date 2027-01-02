//! Dispatch local searches immediately, keeping only the latest waiter.
//! Only typed clipboard filters pause before querying SQLite.
use super::{CLIPBOARD_PAGE_SIZE, LauncherView, LauncherWindow, MAX_VISIBLE_SEARCH_ITEMS, labels};
use crate::state::HOME_RECENT_LIMIT;
use dotools_core::ClipboardWindow;
use dotools_core::builtins::{CalculationError, LauncherSearch};
use dotools_protocol::{DomainResult, ItemId, SearchItem};
use gpui::{Context, Task};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Mutex;

const CLIPBOARD_PAUSE: Duration = Duration::from_millis(40);

struct PendingActivation {
    query: String,
    // A background refresh may reorder the results. Never substitute a
    // different item for the row selected with Enter or a number shortcut.
    selected: Option<ItemId>,
    // The same plugin ID can acquire a different target while a lookup runs.
    launch_preview: Option<String>,
    launch_manifest_digest: Option<String>,
}

#[derive(Default)]
pub(super) struct Queries {
    epoch: u64,
    request: Option<Task<()>>,
    // Search itself is synchronous. Keep the permit in the actual worker,
    // even if a newer edit drops the task that was awaiting its result.
    search_slot: Arc<Mutex<()>>,
    pub(super) displayed_query: String,
    pub(super) calculation: Option<Result<String, CalculationError>>,
    pub(super) direct_hint: Option<dotools_core::builtins::DirectHint>,
    copy: Option<Task<()>>,
    pub(super) pending: bool,
    activation: Option<PendingActivation>,
    pub(super) missing_file: Option<String>,
}

impl Queries {
    // Dropping the tasks cancels pending timers. The epoch also guards against
    // completions queued before the tab or the query changed.
    pub(super) fn cancel(&mut self) {
        self.epoch = self.epoch.wrapping_add(1);
        self.request = None;
        self.copy = None;
        self.missing_file = None;
        self.pending = false;
        self.cancel_activation();
    }

    #[cfg(test)]
    pub(super) fn hold_search(&self) -> tokio::sync::OwnedMutexGuard<()> {
        self.search_slot.clone().try_lock_owned().unwrap()
    }

    pub(super) fn ready_epoch(&self) -> Option<u64> {
        (!self.pending).then_some(self.epoch)
    }

    pub(super) fn accepts_click(&self, epoch: Option<u64>) -> bool {
        epoch.is_some() && epoch == self.ready_epoch()
    }

    pub(super) fn cancel_activation(&mut self) {
        self.activation = None;
    }
}

enum Results {
    HomeGrid(Vec<SearchItem>),
    Search((LauncherSearch, bool)),
    Clipboard {
        page: ClipboardWindow,
        enabled: bool,
        offset: usize,
        paused: bool,
    },
}

impl LauncherWindow {
    pub(super) fn showing_previous_query(&self, cx: &Context<Self>) -> bool {
        self.queries.pending
            && self.search_input.read(cx).committed_text() != self.queries.displayed_query
    }

    pub(super) fn enter_search(&mut self, cx: &mut Context<Self>) {
        if self.content.blocks_results() {
            return;
        }
        if self.queries.pending {
            // There is only one activation intent per request, even for key repeats.
            let shown = self
                .state
                .selected_item()
                .filter(|_| !self.showing_previous_query(cx));
            self.queries.activation = Some(PendingActivation {
                query: self.search_input.read(cx).committed_text().to_owned(),
                selected: shown.map(|item| item.id.clone()),
                launch_preview: shown
                    .filter(|_| !self.unseen_launch_target(self.state.selected_index, cx))
                    .and_then(|item| item.launch_preview.clone()),
                launch_manifest_digest: shown.and_then(|item| item.launch_manifest_digest.clone()),
            });
        } else {
            self.activate_visible_selection(cx);
        }
    }

    pub(super) fn refresh_search(&mut self, cx: &mut Context<Self>) {
        if self.state.view == LauncherView::Search {
            let query = self.search_input.read(cx).committed_text().to_owned();
            self.request_results(query, 0, false, cx);
        }
    }

    pub(super) fn refresh_clipboard(&mut self, cx: &mut Context<Self>) {
        self.load_clipboard_page(self.clipboard_page.offset, cx);
    }

    pub(super) fn load_clipboard_page(&mut self, offset: usize, cx: &mut Context<Self>) {
        if self.state.view == LauncherView::Clipboard {
            let query = self.search_input.read(cx).committed_text().to_owned();
            self.request_results(query, offset, false, cx);
        }
    }

    pub(super) fn request_results(
        &mut self,
        query: String,
        offset: usize,
        typed: bool,
        cx: &mut Context<Self>,
    ) {
        if !self.is_visible() {
            self.queries.cancel();
            return;
        }
        let tab = self.state.view;
        let clipboard = tab == LauncherView::Clipboard;
        let is_home_query = !clipboard && query.is_empty();
        // A same-query index refresh can supersede the in-flight search.
        // Explicit edits, even back to the same text, always cancel activation.
        let keep_selection =
            !typed && !clipboard && !is_home_query && query == self.queries.displayed_query;
        let missing = self
            .queries
            .missing_file
            .take()
            .filter(|_| !typed && !clipboard);
        let activation = self
            .queries
            .activation
            .take()
            .filter(|intent| !typed && !clipboard && intent.query == query);
        self.queries.cancel();
        self.queries.activation = activation;
        self.queries.missing_file = missing.clone();
        let retrying = missing.is_some();
        let epoch = self.queries.epoch;
        self.queries.pending = true;
        // Keep a settled page only during edits within the visible clipboard
        // tab. Paging, mutations, errors, hiding and switching tabs discard it.
        if clipboard {
            if typed {
                self.clipboard_page.pin = None;
                self.state.status_message = None;
            } else {
                self.clipboard_page.clear_rows();
            }
        }
        let pin = self.clipboard_page.pin.as_ref().map(|p| p.id.clone());
        let service = self.service.clone();
        let slot = self.queries.search_slot.clone();
        self.queries.request = Some(cx.spawn(async move |this, cx| {
            let permit = if clipboard {
                if typed {
                    cx.background_executor().timer(CLIPBOARD_PAUSE).await;
                }
                None
            } else {
                Some(slot.lock_owned().await)
            };
            let result: DomainResult<Results> = cx
                .background_executor()
                .spawn(async move {
                    let _permit = permit;
                    if !clipboard {
                        if let Some(path) = &missing {
                            service.refresh_indexed_file_ui(std::path::Path::new(path))?;
                        }
                        if query.is_empty() {
                            // Allow for filtered targets, but only retain the two visible rows.
                            let mut recent =
                                service.home_grid_snapshot_ui(HOME_RECENT_LIMIT * 3)?;
                            recent.truncate(HOME_RECENT_LIMIT);
                            return Ok(Results::HomeGrid(recent));
                        }
                        return service
                            .search_launcher_ui(&query, MAX_VISIBLE_SEARCH_ITEMS)
                            .map(Results::Search);
                    }
                    let load = |start| {
                        service.clipboard_window_ui(
                            &query,
                            start,
                            CLIPBOARD_PAGE_SIZE,
                            pin.as_deref(),
                        )
                    };
                    let mut page = load(offset)?;
                    let mut offset = offset;
                    if offset > 0 && offset >= page.total {
                        page = load(0)?;
                        offset = 0;
                    }
                    let policy = service.clipboard_policy();
                    Ok(Results::Clipboard {
                        enabled: policy.enabled,
                        paused: policy.paused,
                        page,
                        offset,
                    })
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                if view.queries.epoch != epoch || view.state.view != tab || !view.is_visible() {
                    return;
                }
                view.queries.pending = false;
                view.queries.calculation = None;
                view.queries.direct_hint = None;
                if !clipboard {
                    view.queries.displayed_query =
                        view.search_input.read(cx).committed_text().to_owned();
                }
                let activation = view.queries.activation.take();
                let succeeded = result.is_ok();
                if succeeded && retrying && view.queries.missing_file.take().is_some() {
                    view.state.status_message = None;
                }
                match result {
                    Ok(Results::HomeGrid(recent)) => {
                        view.home_recent = recent;
                        if view.is_home_grid_active(cx) {
                            view.sync_home_grid_items();
                            view.schedule_icon_loads_for_visible_items(cx);
                            view.reveal_selected_item(cx);
                        }
                    }
                    Ok(Results::Search((
                        LauncherSearch {
                            mut items,
                            calculation,
                            direct_hint,
                        },
                        guard,
                    ))) => {
                        if view.is_home_grid_active(cx) {
                            view.sync_home_grid_items();
                        } else {
                            view.queries.calculation = calculation;
                            view.queries.direct_hint = direct_hint;
                            if view.content.restrict_template(&view.queries.displayed_query, &mut items) {
                                if items.is_empty() || guard {
                                    items.clear();
                                    view.state.status_message = Some(crate::messages::content_changed().into());
                                }
                                view.state.locked_item_id = None;
                                view.state.selected_index = 0;
                            } else if view.content.path_paste() {
                                // Never target a fuzzy neighbour for a pasted path.
                                items.retain(|item| matches!(&item.target,
                                    dotools_protocol::ItemTarget::Directory{path} | dotools_protocol::ItemTarget::File{path}
                                    if *path==view.queries.displayed_query));
                            } else if guard {
                                items.insert(0, super::search::disabled_notice());
                                items.truncate(MAX_VISIBLE_SEARCH_ITEMS);
                                view.state.locked_item_id = None;
                                view.state.selected_index = 0;
                            } else if keep_selection {
                                view.state.locked_item_id =
                                    view.state.selected_item().map(|item| item.id.clone());
                            }
                            view.state.set_results(items);
                            view.schedule_icon_loads_for_visible_items(cx);
                            view.search_scroll.scroll_to_item(view.state.selected_index);
                        }
                    }
                    Ok(Results::Clipboard {
                        page,
                        enabled,
                        paused,
                        offset,
                    }) => {
                        view.clipboard_page.enabled = enabled;
                        view.clipboard_page.paused = paused;
                        view.clipboard_page.offset = offset;
                        view.clipboard_page.total = page.total;
                        view.clipboard_page.has_unpinned = page.has_unpinned;
                        if let (Some(pin), Some(pos)) =
                            (&mut view.clipboard_page.pin, page.pinned_position)
                        {
                            pin.destination = pos / CLIPBOARD_PAGE_SIZE * CLIPBOARD_PAGE_SIZE;
                        } else {
                            view.clipboard_page.pin = None;
                        }
                        if page.total == 1
                            && let Some(item) = page.items.first()
                        {
                            view.navigation.select_clipboard(&item.id);
                        }
                        let selected = page
                            .items
                            .iter()
                            .position(|item| view.navigation.is_selected(&item.id));
                        if selected.is_none() {
                            view.navigation.clear();
                        }
                        view.clipboard_page.items = page.items;
                        view.clipboard_page
                            .scroll
                            .scroll_to_top_of_item(selected.unwrap_or(0));
                    }
                    Err(error) => {
                        if clipboard {
                            view.clipboard_page.clear_rows();
                            view.clipboard_page.pin = None;
                            view.navigation.clear();
                        } else if is_home_query {
                            view.home_recent.clear();
                            view.sync_home_grid_items();
                        } else {
                            view.state.set_results(Vec::new());
                        }
                        let action = if clipboard {
                            crate::messages::read_clipboard()
                        } else {
                            crate::messages::search()
                        };
                        view.state.status_message = Some(crate::messages::action_failed(
                            action,
                            labels::error(&error),
                        ));
                    }
                }
                // New results have not been laid out yet. Resolve directly from
                // this request, never from a previous frame's scroll bounds.
                if succeeded
                    && !view.content.blocks_results()
                    && let Some(intent) = activation
                    && !view.search_input.read(cx).is_composing()
                    && view.search_input.read(cx).committed_text() == intent.query
                {
                    let unseen = intent.selected.is_none();
                    let target = match intent.selected {
                        Some(id) => view.state.items.iter().position(|item| item.id == id),
                        None => Some(0),
                    };
                    if let Some(index) = target
                        && let Some(item) = view.state.items.get(index)
                    {
                        // A fast Enter can also arrive before the very first
                        // preview. Show the result before accepting that launch.
                        if unseen && super::search::requires_enter(item) {
                            view.state.status_message =
                                Some(crate::messages::check_destination().into());
                            view.reveal_selected_item(cx);
                        } else if item.launch_preview != intent.launch_preview
                            || (item.launch_preview.is_some()
                                && item.launch_manifest_digest != intent.launch_manifest_digest)
                        {
                            view.state.quick_select(index + 1);
                            view.state.status_message =
                                Some(crate::messages::review_launch().into());
                            view.reveal_selected_item(cx);
                        } else {
                            view.activate_item(item.clone(), cx);
                        }
                    }
                }
                cx.notify();
            });
        }));
    }

    pub(super) fn copy_history_item(&mut self, id: &str, cx: &mut Context<Self>) {
        if self.queries.pending
            || self.state.view != LauncherView::Clipboard
            || !self.clipboard_page.items.iter().any(|item| item.id == id)
        {
            return;
        }
        let service = self.service.clone();
        let selected_id = id.to_owned();
        let id = selected_id.clone();
        let epoch = self.queries.epoch;
        self.queries.copy = Some(cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { service.clipboard_text_ui(&id) })
                .await;
            let _ = this.update(cx, |view, cx| {
                if view.queries.epoch != epoch
                    || view.state.view != LauncherView::Clipboard
                    || !view
                        .clipboard_page
                        .items
                        .iter()
                        .any(|item| item.id == selected_id)
                    || !view.is_visible()
                {
                    return;
                }
                view.state.status_message = Some(match result {
                    Ok(Some(text)) => match view.service.copy_text_to_clipboard_ui(&text) {
                        Ok(()) => crate::messages::paste_hint().into(),
                        Err(e) => crate::messages::copy_error(labels::error(&e)),
                    },
                    Ok(None) => crate::messages::image_error().into(),
                    Err(e) => crate::messages::copy_error(labels::error(&e)),
                });
                cx.notify();
            });
        }));
    }
}

#[cfg(test)]
#[gpui::test]
async fn pending_shortcuts_wait_for_a_new_or_replaced_launch_preview(
    cx: &mut gpui::TestAppContext,
) {
    use super::window_tests::{Fixture, settle_query, setup, wait_for};
    use dotools_protocol::{IpcCommand, RequestMeta};
    let (launcher, cx) = setup(cx);
    let service = launcher.read_with(cx, |v, _| v.service.clone());
    let apps = ["Alpha", "Beta"].map(|name| dotools_platform::DiscoveredApp {
        app_id: format!("app:{name}"),
        name: name.into(),
        localized_name: None,
        path: format!("/Applications/{name}.app"),
        icon: None,
    });
    service.index_discovered_apps(&apps).unwrap();
    let meta = || RequestMeta {
        request_id: uuid::Uuid::new_v4().to_string(),
        timeout_ms: None,
        idempotency_key: None,
    };
    let manifest = |id: &str| {
        serde_json::json!({
            "schema_version":1,"api_version":1,"id":"preview-check","name":"My notebook",
            "version":"1","kind":"shortcut","runtime":"declarative",
            "triggers":[{"type":"keyword","keywords":["notebook"]}],
            "permissions":[{"kind":"launch_app","allowed_apps":[id]}],
            "action":{"type":"launch_app","app_id":id}
        })
        .to_string()
    };
    service
        .dispatch_ipc_command(
            "test-ai-client",
            &meta(),
            IpcCommand::CreatePlugin {
                manifest_json: manifest(&apps[0].app_id),
                as_draft: false,
            },
        )
        .await
        .unwrap();
    settle_query(cx);
    for (index, app) in apps.iter().enumerate() {
        let pending = launcher.read_with(cx, |v, _| v.queries.hold_search());
        if index == 0 {
            // Enter before the first result has been drawn.
            cx.simulate_input("notebook");
            cx.simulate_keystrokes("enter");
        } else {
            // Same ID and query, but a different launch target.
            launcher.update(cx, |v, cx| v.refresh_search(cx));
            cx.simulate_keystrokes(if cfg!(target_os = "macos") {
                "cmd-1"
            } else {
                "ctrl-1"
            });
            service
                .dispatch_ipc_command(
                    "test-ai-client",
                    &meta(),
                    IpcCommand::UpdatePlugin {
                        plugin_id: "preview-check".into(),
                        manifest_json: manifest(&app.app_id),
                        expected_revision: 1,
                        draft_id: None,
                    },
                )
                .await
                .unwrap();
        }
        drop(pending);
        settle_query(cx);
        wait_for(&launcher, cx, |v| {
            !v.queries.pending && v.activating.is_empty()
        });
        launcher.read_with(cx, |v, _| {
            assert!(v.is_visible(), "an unseen target must not launch");
            assert!(
                v.state.items[0]
                    .launch_preview
                    .as_deref()
                    .unwrap()
                    .contains(&app.path)
            );
        });
        cx.read(|app| assert!(app.global::<Fixture>().launches.try_recv().is_err()));
    }
    // The second home card has not yet had a full target preview. A
    // digit can select and reveal it without launching the hidden target.
    let second = launcher.read_with(cx, |v, _| v.state.items[0].clone());
    cx.simulate_keystrokes("escape");
    settle_query(cx);
    launcher.update(cx, |v, cx| {
        let mut first = second.clone();
        first.id = ItemId::new("other");
        first.launch_preview = None;
        v.home_recent = vec![first, second];
        v.sync_home_grid_items();
        cx.notify();
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("home-launch-target-1").is_none());
    cx.simulate_keystrokes(if cfg!(target_os = "macos") {
        "cmd-2"
    } else {
        "ctrl-2"
    });
    wait_for(&launcher, cx, |v| v.activating.is_empty());
    assert!(cx.debug_bounds("home-launch-target-1").is_some());
    cx.read(|app| assert!(app.global::<Fixture>().launches.try_recv().is_err()));
    cx.simulate_input("notebook");
    settle_query(cx);
    // An unchanged, already displayed preview still accepts Enter on refresh.
    let pending = launcher.read_with(cx, |v, _| v.queries.hold_search());
    launcher.update(cx, |v, cx| v.refresh_search(cx));
    cx.simulate_keystrokes("enter");
    drop(pending);
    settle_query(cx);
    wait_for(&launcher, cx, |v| !v.is_visible());
    cx.read(|app| {
        assert_eq!(
            app.global::<Fixture>().launches.try_recv().unwrap(),
            apps[1].path
        )
    });
}

#[cfg(test)]
#[gpui::test]
async fn template_destination_preview_survives_pending_enter_only_for_the_same_manifest(
    cx: &mut gpui::TestAppContext,
) {
    use super::window_tests::{settle_query, setup, wait_for};
    let (launcher, cx) = setup(cx);
    let service = launcher.read_with(cx, |v, _| v.service.clone());
    let manifest = serde_json::json!({
        "schema_version":1,"api_version":1,"id":"catalog-test","name":"Example",
        "version":"1","kind":"shortcut","runtime":"declarative",
        "triggers":[{"type":"prefix","keywords":["webex"]}],
        "permissions":[{"kind":"open_url","schemes":["https"]}],
        "action":{"type":"search_template","url_template":"https://docs.example/search?token=secret&q={query}"}
    });
    let record = service
        .create_local_shortcut_ui(&manifest.to_string())
        .unwrap();
    settle_query(cx);
    let first = launcher.read_with(cx, |v, _| v.queries.hold_search());
    cx.simulate_input("webex private text");
    cx.simulate_keystrokes("enter");
    drop(first);
    settle_query(cx);
    let item = launcher.read_with(cx, |v, _| {
        assert!(v.is_visible());
        assert_eq!(
            v.state.status_message.as_deref(),
            Some(crate::messages::review_launch())
        );
        v.state.items[0].clone()
    });
    let subtitle = super::search::search_subtitle(&item);
    assert!(subtitle.contains("docs.example"), "{subtitle}");
    assert!(
        subtitle.contains(crate::messages::template_suffix()),
        "{subtitle}"
    );
    for private in ["token", "secret", "private text", "{query}"] {
        assert!(!subtitle.contains(private), "{subtitle}");
    }
    let mut full = item.clone();
    if let dotools_protocol::ActionSpec::RunPlugin { input, .. } = &mut full.primary_action {
        *input = None;
    }
    assert!(
        super::search::search_subtitle(&full).contains(crate::messages::template_entire_input())
    );
    let pending = launcher.read_with(cx, |v, _| v.queries.hold_search());
    launcher.update(cx, |v, cx| v.refresh_search(cx));
    cx.simulate_keystrokes("enter");
    // The host is unchanged but the URL path and parameters are different.
    let mut changed = service.current_manifest_ui(&record).unwrap();
    changed.action = Some(dotools_protocol::ActionSpec::SearchTemplate {
        url_template: "https://docs.example/other?q={query}".into(),
        encode_query: Some(true),
    });
    service
        .manage_shortcut_ui(
            &record,
            dotools_core::ShortcutChange::Edit(Box::new(changed)),
        )
        .unwrap();
    drop(pending);
    settle_query(cx);
    wait_for(&launcher, cx, |v| {
        !v.queries.pending && v.activating.is_empty()
    });
    launcher.read_with(cx, |v, _| {
        assert!(v.is_visible());
        assert_eq!(v.state.items[0].launch_preview, item.launch_preview);
        assert_ne!(
            v.state.items[0].launch_manifest_digest,
            item.launch_manifest_digest
        );
        assert_eq!(
            v.state.status_message.as_deref(),
            Some(crate::messages::review_launch())
        );
    });
}
