use crate::{
    IndexConfig, SearchIndex,
    files::DiskIndex,
    index::{Ranked, dedup, file_item, file_target, sort_rows},
    matching::{Query, Terms},
};
use dotools_platform::PlatformSearch;
use dotools_protocol::{ItemId, QueryId, SearchBatch, SearchItem};
use std::{
    future::Future,
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tokio::sync::oneshot;

#[derive(Default)]
pub struct SearchMerger {
    id: u64,
    query: String,
    rows: Vec<Ranked>,
    limit: usize,
    selected: Option<ItemId>,
    finished: bool,
}

impl SearchMerger {
    pub fn begin(&mut self, index: &SearchIndex, query: &str, limit: usize) -> SearchBatch {
        self.id = self.id.checked_add(1).expect("query counter exhausted");
        self.query = query.trim().to_owned();
        self.limit = limit;
        self.selected = None;
        self.finished = self.query.is_empty() || limit == 0;
        self.rows = index.ranked(&self.query, limit);
        self.snapshot()
    }

    pub fn snapshot(&self) -> SearchBatch {
        SearchBatch {
            query_id: QueryId(self.id),
            items: self.rows.iter().map(|(_, item)| item.clone()).collect(),
            is_final: self.finished,
            pagination: None,
        }
    }

    pub fn selected_item_id(&self) -> Option<&ItemId> {
        self.selected.as_ref()
    }

    pub fn select(&mut self, id: Option<ItemId>) -> bool {
        if let Some(key) = &id
            && !self.rows.iter().any(|(_, item)| &item.id == key)
        {
            return false;
        }
        self.selected = id;
        true
    }

    /// New candidates are additive. Even a duplicate carrying a different
    /// primary action cannot overwrite an already displayed target.
    pub fn merge(&mut self, batch: SearchBatch) -> Option<SearchBatch> {
        if self.id == 0 || batch.query_id != QueryId(self.id) || self.finished {
            return None;
        }
        let frozen = self
            .selected
            .as_ref()
            .and_then(|key| self.rows.iter().position(|(_, item)| item.id == *key))
            .map_or(0, |pos| pos + 1);
        let mut query = Query::new(&self.query);
        for item in batch.items {
            if self.rows.iter().any(|(_, old)| same(old, &item)) {
                continue;
            }
            // OS metadata can match a non-title field. Keep such hits below title matches.
            let score = query.score(&Terms::new(&item.title)).unwrap_or(0);
            self.rows.push(((1, score), item));
        }
        sort_rows(&mut self.rows[frozen..]);
        dedup(&mut self.rows);
        self.rows.truncate(self.limit);
        self.finished = batch.is_final;
        Some(self.snapshot())
    }
}

fn same(a: &SearchItem, b: &SearchItem) -> bool {
    if a.id == b.id || a.target == b.target {
        return true;
    }
    match (file_target(a), file_target(b)) {
        (Some(a), Some(b)) => {
            if cfg!(windows) {
                a.to_string_lossy().to_lowercase() == b.to_string_lossy().to_lowercase()
            } else {
                a == b
            }
        }
        _ => false,
    }
}

type Extension = Pin<Box<dyn Future<Output = SearchBatch> + Send>>;

/// One session per launcher, retaining its query counter across hide/show cycles.
pub struct SearchSession {
    platform: Arc<dyn PlatformSearch>,
    merger: SearchMerger,
    pending: Option<Extension>,
    cancellation: Option<(oneshot::Sender<()>, Arc<AtomicBool>)>,
}

impl SearchSession {
    pub fn new(platform: Arc<dyn PlatformSearch>) -> Self {
        Self {
            platform,
            merger: SearchMerger::default(),
            pending: None,
            cancellation: None,
        }
    }

    pub fn begin(&mut self, index: &SearchIndex, query: &str, limit: usize) -> SearchBatch {
        self.cancel();
        let batch = self.merger.begin(index, query, limit);
        if !batch.is_final {
            let (tx, rx) = oneshot::channel();
            let cancelled = Arc::new(AtomicBool::new(false));
            self.cancellation = Some((tx, cancelled.clone()));
            let query = self.merger.query.clone();
            let platform = self.platform.clone();
            let cold = index.files.cold.clone();
            let config = index.files.config.clone();
            let query_id = batch.query_id;
            self.pending = Some(Box::pin(async move {
                let items = tokio::select! {
                    biased;
                    _ = rx => Vec::new(),
                    items = extend(platform, cold, config, query, limit, cancelled) => items,
                };
                SearchBatch {
                    query_id,
                    items,
                    is_final: true,
                    pagination: None,
                }
            }));
        }
        batch
    }

    /// Owned and Send, so the UI can change selection or start another query
    /// while this future runs on the host runtime.
    pub fn take_extension(&mut self) -> Option<Extension> {
        self.pending.take()
    }
    pub fn select(&mut self, id: Option<ItemId>) -> bool {
        self.merger.select(id)
    }
    pub fn selected_item_id(&self) -> Option<&ItemId> {
        self.merger.selected_item_id()
    }
    pub fn merge(&mut self, batch: SearchBatch) -> Option<SearchBatch> {
        self.merger.merge(batch)
    }
    pub fn snapshot(&self) -> SearchBatch {
        self.merger.snapshot()
    }

    pub fn cancel(&mut self) {
        if let Some((signal, flag)) = self.cancellation.take() {
            flag.store(true, Ordering::Relaxed);
            let _ = signal.send(());
        }
        self.pending = None;
        self.merger.finished = true;
    }
}

impl Drop for SearchSession {
    fn drop(&mut self) {
        self.cancel();
    }
}

async fn extend(
    platform: Arc<dyn PlatformSearch>,
    cold: Option<Arc<DiskIndex>>,
    config: IndexConfig,
    query: String,
    limit: usize,
    cancelled: Arc<AtomicBool>,
) -> Vec<SearchItem> {
    let disk_query = query.clone();
    let disk = async move {
        let Some(index) = cold else { return Vec::new() };
        tokio::task::spawn_blocking(move || index.search(&disk_query, limit, &cancelled))
            .await
            .ok()
            .and_then(Result::ok)
            .unwrap_or_default()
    };
    let os = tokio::time::timeout(Duration::from_secs(3), platform.search_files(&query, limit));
    let (mut items, hits) = tokio::join!(disk, os);
    if let Ok(Ok(hits)) = hits {
        for hit in hits.into_iter().take(limit) {
            if hit.path.to_str().is_none()
                || hit.path.ancestors().any(crate::files::dotfile)
                || hit.path.ancestors().skip(1).any(crate::files::package)
                || hit
                    .path
                    .ancestors()
                    .skip(usize::from(!hit.is_dir))
                    .any(|p| config.excluded(p))
            {
                continue;
            }
            let mut item = file_item(&hit.path, hit.is_dir);
            if !hit.name.is_empty() {
                item.title = hit.name;
            }
            items.push(item);
        }
    } else {
        tracing::debug!("platform search unavailable; retaining local results");
    }
    items
}
