//! Dispatch local searches immediately, keeping only the latest waiter.
//! Only typed clipboard filters pause before querying SQLite.
use super::{CLIPBOARD_PAGE_SIZE, LauncherView, LauncherWindow, MAX_VISIBLE_SEARCH_ITEMS, labels};
use dotools_core::ClipboardPreview;
use dotools_protocol::{DomainResult, ItemId, SearchItem};
use gpui::{Context, Task};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Mutex;

const CLIPBOARD_PAUSE: Duration = Duration::from_millis(40);

struct PendingEnter {
    query: String,
    // A background refresh may reorder the results. Never substitute a
    // different item for the row the user could see when pressing Enter.
    selected: Option<ItemId>,
}

#[derive(Default)]
pub(super) struct Queries {
    epoch: u64,
    request: Option<Task<()>>,
    // Search itself is synchronous. Keep the permit in the actual worker,
    // even if a newer edit drops the task that was awaiting its result.
    search_slot: Arc<Mutex<()>>,
    pub(super) displayed_query: String,
    copy: Option<Task<()>>,
    pub(super) pending: bool,
    enter: Option<PendingEnter>,
}

impl Queries {
    // Dropping the tasks cancels pending timers. The epoch also guards against
    // completions queued before the tab or the query changed.
    pub(super) fn cancel(&mut self) {
        self.epoch = self.epoch.wrapping_add(1);
        self.request = None;
        self.copy = None;
        self.pending = false;
        self.cancel_enter();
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

    pub(super) fn cancel_enter(&mut self) {
        self.enter = None;
    }
}

enum Results {
    HomeGrid {
        recent: Vec<SearchItem>,
        pinned: Vec<SearchItem>,
    },
    Search(Vec<SearchItem>),
    Clipboard {
        items: Vec<ClipboardPreview>,
        enabled: bool,
        offset: usize,
        total: usize,
    },
}

impl LauncherWindow {
    pub(super) fn showing_previous_query(&self, cx: &Context<Self>) -> bool {
        self.queries.pending
            && self.search_input.read(cx).committed_text() != self.queries.displayed_query
    }

    pub(super) fn enter_search(&mut self, cx: &mut Context<Self>) {
        if self.queries.pending {
            // There is only one activation intent per request, even for key repeats.
            self.queries.enter = Some(PendingEnter {
                query: self.search_input.read(cx).committed_text().to_owned(),
                selected: if self.showing_previous_query(cx) {
                    None
                } else {
                    self.state.selected_item().map(|item| item.id.clone())
                },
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
        let tab = self.state.view;
        let clipboard = tab == LauncherView::Clipboard;
        let is_home_query = !clipboard && query.is_empty();
        // A same-query index refresh can supersede the in-flight search.
        // Explicit edits, even back to the same text, always cancel Enter.
        let enter = self
            .queries
            .enter
            .take()
            .filter(|intent| !typed && !clipboard && intent.query == query);
        self.queries.cancel();
        self.queries.enter = enter;
        let epoch = self.queries.epoch;
        self.queries.pending = true;
        // Keep search rows in place until their replacement is ready. Clipboard
        // contents are private and disappear immediately when filters change.
        if clipboard {
            self.clipboard_page.offset = offset;
            self.clipboard_page.total = 0;
            self.clipboard_page.items.clear();
        }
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
                        if query.is_empty() {
                            let (recent, pinned) = service.home_grid_snapshot_ui(48)?;
                            return Ok(Results::HomeGrid { recent, pinned });
                        }
                        return service
                            .search_local(&query, MAX_VISIBLE_SEARCH_ITEMS)
                            .map(Results::Search);
                    }
                    let page =
                        |start| service.clipboard_page_ui(Some(&query), start, CLIPBOARD_PAGE_SIZE);
                    let (items, total) = page(offset)?;
                    let (items, total, offset) = if offset > 0 && offset >= total {
                        let (items, total) = page(0)?;
                        (items, total, 0)
                    } else {
                        (items, total, offset)
                    };
                    Ok(Results::Clipboard {
                        enabled: service.clipboard_policy().enabled,
                        items,
                        offset,
                        total,
                    })
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                if view.queries.epoch != epoch || view.state.view != tab || !view.is_visible() {
                    return;
                }
                view.queries.pending = false;
                if !clipboard {
                    view.queries.displayed_query =
                        view.search_input.read(cx).committed_text().to_owned();
                }
                let enter = view.queries.enter.take();
                let succeeded = result.is_ok();
                // Do not leave a menu open on a replaced or reordered result.
                view.item_menu = None;
                match result {
                    Ok(Results::HomeGrid { recent, pinned }) => {
                        view.home_recent = recent;
                        view.home_pinned = pinned;
                        if view.is_home_grid_active(cx) {
                            view.sync_home_grid_items();
                            view.schedule_icon_loads_for_visible_items(cx);
                            view.reveal_selected_item(cx);
                        }
                    }
                    Ok(Results::Search(items)) => {
                        if view.is_home_grid_active(cx) {
                            view.sync_home_grid_items();
                        } else {
                            view.state.set_results(items);
                            view.schedule_icon_loads_for_visible_items(cx);
                            view.search_scroll.scroll_to_item(view.state.selected_index);
                        }
                    }
                    Ok(Results::Clipboard {
                        enabled,
                        items,
                        offset,
                        total,
                    }) => {
                        view.clipboard_page.enabled = enabled;
                        view.clipboard_page.items = items;
                        view.clipboard_page.offset = offset;
                        view.clipboard_page.total = total;
                        view.clipboard_page.scroll.scroll_to_top_of_item(0);
                    }
                    Err(error) => {
                        if is_home_query {
                            view.home_recent.clear();
                            view.home_pinned.clear();
                            view.sync_home_grid_items();
                        } else if !clipboard {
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
                if view.state.actions_panel_open
                    && view
                        .state
                        .selected_item()
                        .is_none_or(|item| Some(&item.id) != view.state.locked_item_id.as_ref())
                {
                    view.state.actions_panel_open = false;
                }
                // New results have not been laid out yet. Resolve directly from
                // this request, never from a previous frame's scroll bounds.
                if succeeded
                    && let Some(intent) = enter
                    && !view.search_input.read(cx).is_composing()
                    && view.search_input.read(cx).committed_text() == intent.query
                {
                    let target = match intent.selected {
                        Some(id) => view.state.items.iter().find(|item| item.id == id),
                        None => view.state.items.first(),
                    };
                    if let Some(item) = target.cloned() {
                        view.activate_item(item, cx);
                    }
                }
                cx.notify();
            });
        }));
    }

    pub(super) fn copy_history_item(&mut self, id: &str, cx: &mut Context<Self>) {
        if !self.clipboard_page.items.iter().any(|item| item.id == id) {
            return;
        }
        let service = self.service.clone();
        let id = id.to_owned();
        let epoch = self.queries.epoch;
        self.queries.copy = Some(cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { service.clipboard_text_ui(&id) })
                .await;
            let _ = this.update(cx, |view, cx| {
                if view.queries.epoch != epoch
                    || view.state.view != LauncherView::Clipboard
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
