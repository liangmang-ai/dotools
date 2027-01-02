use super::*;
use notify::{Config, Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use std::{
    io,
    path::PathBuf,
    sync::mpsc::{self, RecvTimeoutError},
    time::{Duration, Instant},
};

const APP_REFRESH: Duration = Duration::from_secs(60);
const FILE_REFRESH: Duration = Duration::from_secs(300);
const DEBOUNCE: Duration = Duration::from_millis(200);

fn roots(paths: Vec<PathBuf>) -> Vec<PathBuf> {
    let mut paths: Vec<_> = paths
        .into_iter()
        .filter(|path| !path.as_os_str().is_empty())
        .filter_map(|path| std::path::absolute(path).ok())
        .filter(|path| {
            !path
                .components()
                .any(|part| part == std::path::Component::ParentDir)
        })
        .collect();
    let preferred = paths.first().cloned();
    paths.sort();
    let mut roots = Vec::new();
    for path in paths {
        if !roots.last().is_some_and(|p: &PathBuf| path.starts_with(p)) {
            roots.push(path);
        }
    }
    // Sorting is only for pruning duplicate/descendant watches. Give
    // the default desktop the first slot even when Code sorts before it.
    if let Some(preferred) = preferred
        && let Some(index) = roots.iter().position(|root| preferred.starts_with(root))
    {
        roots[..=index].rotate_right(1);
    }
    roots
}

fn watch_files(
    roots: &[PathBuf],
    tx: mpsc::SyncSender<notify::Result<Event>>,
    overflow: Arc<AtomicBool>,
) -> notify::Result<RecommendedWatcher> {
    let mut watcher = RecommendedWatcher::new(
        move |change: notify::Result<Event>| {
            if change.as_ref().is_ok_and(|event| {
                !event.need_rescan()
                    && matches!(
                        event.kind,
                        EventKind::Access(_)
                            | EventKind::Modify(notify::event::ModifyKind::Data(_))
                    )
            }) {
                return;
            }
            if tx.try_send(change).is_err() {
                overflow.store(true, Ordering::Release);
            }
        },
        Config::default().with_follow_symlinks(false),
    )?;
    for root in roots {
        if let Err(err) = watcher.watch(root, RecursiveMode::Recursive) {
            tracing::warn!("directory watch unavailable, using periodic scan: {err}");
        }
    }
    Ok(watcher)
}

impl AppService {
    // Only scans serialize with each other. Queries, history and plugin updates
    // continue to use the live index throughout filesystem I/O.
    fn update_files<T>(
        &self,
        update: impl FnOnce(&mut SearchIndex) -> io::Result<T>,
    ) -> DomainResult<T> {
        let poisoned = || DomainError::new(ErrorCode::Internal, "search index lock poisoned");
        let _scanning = self.file_scanner.lock().map_err(|_| poisoned())?;
        let mut snapshot = self
            .search_index
            .read()
            .map_err(|_| poisoned())?
            .file_snapshot();
        let result = update(&mut snapshot).map_err(|err| {
            DomainError::new(
                ErrorCode::StorageError,
                format!("directory scan failed: {err}"),
            )
        })?;
        self.search_index
            .write()
            .map_err(|_| poisoned())?
            .swap_files(&mut snapshot);
        Ok(result)
    }

    /// Scans the selected directory synchronously and returns the number of files indexed.
    pub fn scan_user_directory(&self, dir: &Path) -> DomainResult<usize> {
        // Publish even an empty replacement so previously indexed paths vanish
        // when a directory is replaced by a link. The monitor logs this error.
        let report = self.update_files(|index| index.scan_directory(dir))?;
        if report.root_skipped {
            return Err(DomainError::new(
                ErrorCode::PermissionDenied,
                "index root skipped. Check for a missing, hidden, excluded or linked directory.",
            ));
        }
        Ok(report.indexed)
    }

    /// Local-only directory counts. Keep absolute paths out of remote diagnostics.
    pub fn file_index_roots_ui(&self) -> Vec<(PathBuf, usize, bool)> {
        self.search_index
            .read()
            .map(|index| index.file_index_roots())
            .unwrap_or_default()
    }

    /// Run on the host's blocking pool. Re-register periodically to recover
    /// roots that were unavailable, deleted or replaced during a prior scan.
    pub fn monitor_indexes(&self, paths: Vec<PathBuf>, shutdown: watch::Receiver<bool>) {
        self.monitor(roots(paths), shutdown, || self.scan_os_apps())
    }

    fn monitor(
        &self,
        roots: Vec<PathBuf>,
        shutdown: watch::Receiver<bool>,
        scan_apps: impl Fn() -> DomainResult<usize>,
    ) {
        let (tx, rx) = mpsc::sync_channel(128);
        let overflow = Arc::new(AtomicBool::new(false));
        let mut _watcher = None;
        let mut next_apps = Instant::now();
        let mut next_files = next_apps;
        while !*shutdown.borrow() && !shutdown.has_changed().unwrap_or(true) {
            if Instant::now() >= next_apps {
                if let Err(err) = scan_apps() {
                    tracing::warn!("OS app scan failed: {err}");
                }
                next_apps = Instant::now() + APP_REFRESH;
            }
            if Instant::now() >= next_files {
                _watcher = watch_files(&roots, tx.clone(), overflow.clone())
                    .map_err(|err| {
                        tracing::warn!("file watcher unavailable, using periodic scan: {err}");
                    })
                    .ok();
                if let Err(err) = self.update_files(|index| index.scan_directories(&roots)) {
                    tracing::warn!("directory scan failed: {err}");
                }
                next_files = Instant::now() + FILE_REFRESH;
            }
            let Ok(mut change) = rx.recv_timeout(DEBOUNCE) else {
                continue;
            };
            let mut batch = Event::new(EventKind::Any);
            let mut rescan = false;
            let start = Instant::now();
            loop {
                match change {
                    Ok(event) if !event.need_rescan() && !event.paths.is_empty() => {
                        batch.paths.extend(event.paths);
                    }
                    _ => rescan = true,
                }
                if batch.paths.len() >= 256 || start.elapsed() >= Duration::from_secs(1) {
                    break;
                }
                match rx.recv_timeout(DEBOUNCE) {
                    Ok(next) => change = next,
                    Err(RecvTimeoutError::Timeout) => break,
                    Err(RecvTimeoutError::Disconnected) => return,
                }
            }
            rescan |= overflow.swap(false, Ordering::AcqRel);
            // Some backends report canonical paths for aliased watch roots.
            rescan |= batch
                .paths
                .iter()
                .any(|path| !roots.iter().any(|root| path.starts_with(root)));
            if rescan {
                if let Err(err) = self.update_files(|index| index.scan_directories(&roots)) {
                    tracing::warn!("file index refresh failed: {err}");
                }
                continue;
            }
            for root in &roots {
                let result = if batch.paths.iter().any(|path| path.starts_with(root)) {
                    self.update_files(|index| index.compensate(root, &batch).map(|_| ()))
                } else {
                    continue;
                };
                if let Err(err) = result {
                    tracing::warn!("file index refresh failed: {err}");
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, thread};

    #[test]
    fn desktop_keeps_first_share_after_root_deduplication() {
        let base = std::env::temp_dir();
        let desktop = base.join("Desktop");
        let code = base.join("Code");
        assert_eq!(
            roots(vec![
                desktop.clone(),
                code.clone(),
                code.join("src"),
                desktop.clone()
            ]),
            [desktop, code]
        );
    }

    #[test]
    fn skipped_scan_root_is_reported_separately_from_an_empty_directory() {
        let dir = std::env::temp_dir().join(format!("dotools-skipped-{}", Uuid::new_v4()));
        let service = AppService::open_default(dir.join("data"), true).unwrap();
        let empty = dir.join("empty");
        let hidden = dir.join(".hidden");
        fs::create_dir(&empty).unwrap();
        fs::create_dir(&hidden).unwrap();
        fs::write(hidden.join("private.txt"), []).unwrap();
        let indexed = service.scan_user_directory(&empty).unwrap();
        let skipped = service.scan_user_directory(&hidden);
        drop(service);
        fs::remove_dir_all(dir).unwrap();
        assert_eq!(indexed, 0);
        assert!(skipped.unwrap_err().message.contains("root skipped"));
    }

    #[test]
    fn detached_scan_publishes_files_without_blocking_or_reverting_the_catalog() {
        let dir = std::env::temp_dir().join(format!("dotools-detached-{}", Uuid::new_v4()));
        let service = AppService::open_default(dir.join("data"), true).unwrap();
        let root = dir.join("docs");
        fs::create_dir(&root).unwrap();
        fs::write(root.join("Budget.txt"), []).unwrap();
        service
            .update_files(|snapshot| {
                snapshot.scan_directory(&root)?;
                let mut live = service
                    .search_index
                    .try_write()
                    .expect("scan held the search lock");
                assert!(live.search("Budget", 10).is_empty());
                live.index_app(&DiscoveredApp {
                    app_id: "app:notes".into(),
                    name: "Notes".into(),
                    localized_name: None,
                    path: "/apps/Notes.app".into(),
                    icon: None,
                });
                Ok(())
            })
            .unwrap();
        for query in ["Notes", "Budget"] {
            assert_eq!(service.search_local(query, 10).unwrap().len(), 1);
        }
        drop(service);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn native_watcher_tracks_create_rename_and_delete_in_extra_root() {
        let dir = std::env::temp_dir().join(format!("dotools-watcher-{}", Uuid::new_v4()));
        let service = AppService::open_default(dir.join("data"), true).unwrap();
        let primary = dir.join("desktop");
        let extra = dir.join("docs");
        fs::create_dir(&primary).unwrap();
        fs::create_dir(&extra).unwrap();
        fs::write(extra.join("Initial.txt"), []).unwrap();
        let paths = roots(vec![
            extra.join("nested"),
            extra.clone(),
            primary,
            extra.clone(),
        ]);
        assert_eq!(paths.len(), 2);
        let (stop, rx) = watch::channel(false);
        let worker = service.clone();
        let task = thread::spawn(move || worker.monitor(paths, rx, || Ok(0)));
        let wait_for = |name: &str, present: bool| {
            let start = Instant::now();
            while service.search_local(name, 1).unwrap().is_empty() == present {
                assert!(
                    start.elapsed() < Duration::from_secs(8),
                    "{name} present={present}"
                );
                thread::sleep(Duration::from_millis(20));
            }
        };
        wait_for("Initial", true);
        fs::write(extra.join("Draft.txt"), []).unwrap();
        wait_for("Draft", true);
        fs::rename(extra.join("Draft.txt"), extra.join("Final.txt")).unwrap();
        wait_for("Final", true);
        wait_for("Draft", false);
        fs::remove_file(extra.join("Final.txt")).unwrap();
        wait_for("Final", false);
        stop.send(true).unwrap();
        task.join().unwrap();
        drop(service);
        fs::remove_dir_all(dir).unwrap();
    }
}
