//! Debounce edits before dispatching expensive work. Paging and explicit
//! refreshes use the same background path without waiting for a typing pause.
use super::{CLIPBOARD_PAGE_SIZE, LauncherView, LauncherWindow, MAX_VISIBLE_SEARCH_ITEMS, labels};
use dotools_core::ClipboardPreview;
use dotools_protocol::{DomainResult, SearchItem};
use gpui::{Context, Task};
use std::time::Duration;

const INPUT_PAUSE: Duration = Duration::from_millis(40);

#[derive(Default)]
pub(super) struct Queries {
    epoch: u64,
    request: Option<Task<()>>,
    copy: Option<Task<()>>,
    pub(super) pending: bool,
}

impl Queries {
    // Dropping the tasks cancels pending timers. The epoch also guards against
    // completions queued before the tab or the query changed.
    pub(super) fn cancel(&mut self) {
        self.epoch = self.epoch.wrapping_add(1);
        self.request = None;
        self.copy = None;
        self.pending = false;
    }
}

enum Results {
    Search(Vec<SearchItem>),
    Clipboard {
        items: Vec<ClipboardPreview>,
        enabled: bool,
        offset: usize,
        total: usize,
    },
}

impl LauncherWindow {
    pub(super) fn refresh_search(&mut self, cx: &mut Context<Self>) {
        if self.state.view == LauncherView::Search {
            let query = self.search_input.read(cx).text().to_owned();
            self.request_results(query, 0, false, cx);
        }
    }

    pub(super) fn refresh_clipboard(&mut self, cx: &mut Context<Self>) {
        self.load_clipboard_page(self.clipboard_page.offset, cx);
    }

    pub(super) fn load_clipboard_page(&mut self, offset: usize, cx: &mut Context<Self>) {
        if self.state.view == LauncherView::Clipboard {
            let query = self.search_input.read(cx).text().to_owned();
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
        self.queries.cancel();
        let epoch = self.queries.epoch;
        self.queries.pending = true;
        // Never allow a key or delayed click to activate the previous query.
        if clipboard {
            self.clipboard_page.offset = offset;
            self.clipboard_page.total = 0;
            self.clipboard_page.items.clear();
        } else if typed {
            self.state.set_results(Vec::new());
        }
        let service = self.service.clone();
        self.queries.request = Some(cx.spawn(async move |this, cx| {
            if typed {
                cx.background_executor().timer(INPUT_PAUSE).await;
            }
            let result: DomainResult<Results> = cx
                .background_executor()
                .spawn(async move {
                    if !clipboard {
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
                match result {
                    Ok(Results::Search(items)) => {
                        view.state.set_results(items);
                        view.search_scroll.scroll_to_item(view.state.selected_index);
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
                        let action = if clipboard {
                            "读取剪贴板"
                        } else {
                            "搜索"
                        };
                        view.state.status_message =
                            Some(format!("{action}失败 · {}", labels::error(&error)));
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
                        Ok(()) => "已复制，请在目标应用手动粘贴".into(),
                        Err(e) => format!("复制失败 · {}", labels::error(&e)),
                    },
                    Ok(None) => "暂不支持复制图片".into(),
                    Err(e) => format!("复制失败 · {}", labels::error(&e)),
                });
                cx.notify();
            });
        }));
    }
}
