use super::*;
use notify::{Config, Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use std::{
    io,
    path::PathBuf,
    time::{Duration, Instant},
};

use tokio::{
    sync::mpsc,
    time::{Instant as Deadline, sleep_until},
};

// Recover from dropped events and missing roots. Packaged applications do
// not reliably produce Start menu events, so periodically reconcile those too.
const APP_REFRESH: Duration = Duration::from_secs(10 * 60);
const FILE_REFRESH: Duration = Duration::from_secs(300);
const APP_QUIET: Duration = Duration::from_secs(1);
const APP_MIN_INTERVAL: Duration = Duration::from_secs(5);
// A long-running installer must not indefinitely postpone unrelated bundles.
const APP_MAX_BATCH: Duration = Duration::from_secs(15);
const DEBOUNCE: Duration = Duration::from_millis(200);

// Watch registration and discovery use synchronous OS calls. Do not start
// the next batch of I/O if the host asked us to stop during the last one.
fn stopping(shutdown: &watch::Receiver<bool>) -> bool {
    *shutdown.borrow() || shutdown.has_changed().unwrap_or(true)
}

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
    tx: mpsc::Sender<notify::Result<Event>>,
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

// Application discovery stops at the outer .app. Package binaries, frameworks
// and nested helper apps cannot change its name. Keep bundle replacement and
// the metadata that supplies the display name, including atomic directory swaps.
fn changed_application(path: &Path) -> Option<&Path> {
    let Some(bundle) = path
        .ancestors()
        .filter(|p| {
            p.extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("app"))
        })
        .last()
    else {
        // Also preserves Windows shortcut and sibling desktop.ini changes.
        return Some(path);
    };
    let inner = path.strip_prefix(bundle).ok()?;
    if inner.as_os_str().is_empty()
        || inner == Path::new("Contents")
        || inner == Path::new("Contents/Info.plist")
    {
        return Some(bundle);
    }
    let resource = inner.strip_prefix("Contents/Resources").ok()?;
    (resource.as_os_str().is_empty()
        || resource.extension().is_some_and(|ext| {
            ext.eq_ignore_ascii_case("lproj")
                || ext.eq_ignore_ascii_case("strings")
                || ext.eq_ignore_ascii_case("stringsdict")
        }))
    .then_some(bundle)
}

#[derive(Default)]
struct ApplicationChanges {
    paths: Vec<PathBuf>,
    incomplete: bool,
    first_event: Option<Deadline>,
    last_event: Option<Deadline>,
}

impl ApplicationChanges {
    // Wake the monitor only once per batch. Further relevant events move the
    // quiet deadline, which is rechecked under the same lock before scanning.
    fn record(&mut self, change: notify::Result<Event>) -> bool {
        match change {
            Ok(event) if !event.need_rescan() && !event.paths.is_empty() => {
                let mut relevant = false;
                for path in event.paths.iter().filter_map(|p| changed_application(p)) {
                    relevant = true;
                    if self.incomplete || self.paths.iter().any(|known| known == path) {
                        continue;
                    }
                    if self.paths.len() == 128 {
                        self.incomplete = true;
                        break;
                    }
                    self.paths.push(path.to_owned());
                }
                if !relevant {
                    return false;
                }
            }
            _ => self.incomplete = true,
        }
        let now = Deadline::now();
        self.first_event.get_or_insert(now);
        self.last_event.replace(now).is_none()
    }

    fn deadline(&self, earliest: Deadline) -> Option<Deadline> {
        let latest = self.first_event? + APP_MAX_BATCH;
        Some((self.last_event? + APP_QUIET).min(latest).max(earliest))
    }

    fn take(&mut self) -> Vec<PathBuf> {
        let batch = std::mem::take(self);
        if batch.incomplete {
            Vec::new()
        } else {
            batch.paths
        }
    }
}

fn watch_applications(
    missing: &mut Vec<PathBuf>,
    tx: mpsc::Sender<()>,
    changes: Arc<Mutex<ApplicationChanges>>,
) -> notify::Result<RecommendedWatcher> {
    let mut watcher = RecommendedWatcher::new(
        move |event: notify::Result<Event>| {
            if event
                .as_ref()
                .is_ok_and(|e| !e.need_rescan() && matches!(e.kind, EventKind::Access(_)))
            {
                return;
            }
            // Publish the wakeup and its paths together. The monitor drains
            // both under the same lock and releases it before discovery.
            let mut batch = changes.lock().unwrap_or_else(|err| err.into_inner());
            if batch.record(event) {
                let _ = tx.try_send(());
            }
        },
        Config::default().with_follow_symlinks(false),
    )?;
    watch_available_app_roots(&mut watcher, missing);
    Ok(watcher)
}

// Only retry roots that were absent or failed registration. Register before
// scanning so a concurrent installation cannot fall between discovery and watch.
fn watch_available_app_roots(
    watcher: &mut RecommendedWatcher,
    missing: &mut Vec<PathBuf>,
) -> Vec<PathBuf> {
    let mut added = Vec::new();
    missing.retain(|root| {
        if !root.is_dir() {
            return true;
        }
        if watcher.watch(root, RecursiveMode::Recursive).is_err() {
            tracing::warn!("application watcher unavailable, using periodic discovery");
            return true;
        }
        added.push(root.clone());
        false
    });
    added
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
        #[cfg(debug_assertions)]
        let started = Instant::now();
        let mut snapshot = self
            .search_index
            .read()
            .map_err(|_| poisoned())?
            .file_snapshot();
        let previous = snapshot.file_snapshot();
        let result = update(&mut snapshot).map_err(|err| {
            DomainError::new(
                ErrorCode::StorageError,
                format!("directory scan failed: {err}"),
            )
        })?;
        #[cfg(not(debug_assertions))]
        let rows_changed = snapshot.file_rows_changed(&previous);
        #[cfg(debug_assertions)]
        let rows_changed = {
            let (scanned, changed) = snapshot.file_refresh_counts(&previous);
            tracing::debug!(
                target: "dotools_index",
                scanned,
                changed,
                elapsed_us = started.elapsed().as_micros() as u64,
                "files"
            );
            changed > 0
        };
        self.search_index
            .write()
            .map_err(|_| poisoned())?
            .swap_files(&mut snapshot);
        if rows_changed {
            self.index_changes.send_modify(|n| *n = n.wrapping_add(1));
        }
        Ok(result)
    }

    /// Called on a worker when the user retries a missing indexed file.
    pub fn refresh_indexed_file_ui(&self, path: &Path) -> DomainResult<()> {
        self.update_files(|index| index.refresh_indexed_parent(path))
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

    /// Schedule a check on the index monitor, never on the launcher UI thread.
    pub fn recheck_missing_app_roots_ui(&self) {
        self.app_roots_check.notify_one();
    }

    /// Run on the host's blocking pool. Re-register periodically to recover
    /// roots that were unavailable, deleted or replaced during a prior scan.
    pub fn monitor_indexes(
        &self,
        desktop: Option<PathBuf>,
        mut paths: Vec<PathBuf>,
        shutdown: watch::Receiver<bool>,
    ) {
        // Deduplicate physical watches but retain the desktop as a separate
        // allocation even when a configured root includes it.
        let desktop = desktop.and_then(|path| roots(vec![path]).pop());
        if let Some(path) = &desktop {
            paths.insert(0, path.clone());
        }
        let mut discovery = dotools_platform::apps::AppDiscovery::default();
        let apps = roots(dotools_platform::apps::application_directories());
        let future = self.monitor(desktop, roots(paths), apps, shutdown, |full, changes| {
            if !full {
                discovery.invalidate_display_names(changes);
            }
            self.refresh_os_apps(|| discovery.scan(full))
        });
        // This method runs on a blocking worker. Use the host's existing
        // timer driver, or a local driver for standalone callers.
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.block_on(future);
        } else if let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
        {
            runtime.block_on(future);
        } else {
            tracing::error!("could not start index monitor");
        }
    }

    async fn monitor(
        &self,
        desktop: Option<PathBuf>,
        roots: Vec<PathBuf>,
        app_roots: Vec<PathBuf>,
        mut shutdown: watch::Receiver<bool>,
        mut scan_apps: impl FnMut(bool, &[PathBuf]) -> DomainResult<usize>,
    ) {
        let (tx, mut rx) = mpsc::channel(128);
        let (app_tx, mut app_rx) = mpsc::channel(1);
        let app_changes = Arc::new(Mutex::new(ApplicationChanges::default()));
        let overflow = Arc::new(AtomicBool::new(false));
        let mut _watcher = None;
        let mut app_watcher = None;
        let mut missing_apps = Vec::new();
        let mut next_apps = Deadline::now();
        let mut next_files = next_apps;
        let mut app_change = None;
        let mut earliest_apps = next_apps;
        while !stopping(&shutdown) {
            let full = Deadline::now() >= next_apps;
            if full || app_change.is_some_and(|deadline| Deadline::now() >= deadline) {
                if full && !app_roots.is_empty() {
                    missing_apps.clone_from(&app_roots);
                    app_watcher =
                        watch_applications(&mut missing_apps, app_tx.clone(), app_changes.clone())
                            .map_err(|_| {
                                tracing::warn!(
                                    "application watcher unavailable, using periodic discovery"
                                )
                            })
                            .ok();
                }
                if stopping(&shutdown) {
                    return;
                }
                let changed = {
                    let mut batch = app_changes.lock().unwrap_or_else(|err| err.into_inner());
                    if !full
                        && let Some(later) = batch.deadline(earliest_apps)
                        && later > Deadline::now()
                    {
                        app_change = Some(later);
                        continue;
                    }
                    app_change = None;
                    let _ = app_rx.try_recv();
                    batch.take()
                };
                if let Err(err) = scan_apps(full, &changed) {
                    tracing::warn!("OS app scan failed: {err}");
                }
                earliest_apps = Deadline::now() + APP_MIN_INTERVAL;
                if full {
                    next_apps = Deadline::now() + APP_REFRESH;
                } else {
                    // Keep the periodic reconciliation independent of bursts.
                    next_apps = next_apps.max(earliest_apps);
                }
            }
            if Deadline::now() >= next_files {
                if stopping(&shutdown) {
                    return;
                }
                _watcher = watch_files(&roots, tx.clone(), overflow.clone())
                    .map_err(|err| {
                        tracing::warn!("file watcher unavailable, using periodic scan: {err}");
                    })
                    .ok();
                if stopping(&shutdown) {
                    return;
                }
                if let Err(err) = self.update_files(|index| {
                    index.scan_directories_with_desktop(&roots, desktop.as_deref())
                }) {
                    tracing::warn!("directory scan failed: {err}");
                }
                next_files = Deadline::now() + FILE_REFRESH;
            }
            let next = next_apps
                .min(next_files)
                .min(app_change.unwrap_or(next_apps));
            let mut change = tokio::select! {
                biased;
                _ = shutdown.changed() => return,
                _ = sleep_until(next) => continue,
                _ = self.app_roots_check.notified(), if !missing_apps.is_empty() => {
                    if let Some(watcher) = &mut app_watcher {
                        let added = watch_available_app_roots(watcher, &mut missing_apps);
                        if !added.is_empty() {
                            let mut batch = app_changes.lock().unwrap_or_else(|err| err.into_inner());
                            batch.record(Ok(Event { paths: added, ..Event::new(EventKind::Any) }));
                            app_change = batch.deadline(earliest_apps);
                        }
                    }
                    continue;
                }
                Some(()) = app_rx.recv(), if app_change.is_none() => {
                    app_change = app_changes.lock().unwrap_or_else(|err| err.into_inner())
                        .deadline(earliest_apps);
                    continue;
                }
                Some(change) = rx.recv() => change,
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
                change = tokio::select! {
                    biased;
                    _ = shutdown.changed() => return,
                    _ = tokio::time::sleep(DEBOUNCE) => break,
                    Some(next) = rx.recv() => next,
                };
            }
            rescan |= overflow.swap(false, Ordering::AcqRel);
            // Some backends report canonical paths for aliased watch roots.
            rescan |= batch
                .paths
                .iter()
                .any(|path| !roots.iter().any(|root| path.starts_with(root)));
            if rescan {
                if stopping(&shutdown) {
                    return;
                }
                if let Err(err) = self.update_files(|index| {
                    index.scan_directories_with_desktop(&roots, desktop.as_deref())
                }) {
                    tracing::warn!("file index refresh failed: {err}");
                }
                continue;
            }
            // One debounced event can include both sides of a cross-root
            // rename. Publish the coherent snapshot and notify observers once.
            if let Err(err) = self.update_files(|index| {
                for root in &roots {
                    if stopping(&shutdown) {
                        break;
                    }
                    if batch.paths.iter().any(|path| path.starts_with(root))
                        && let Err(err) = index.compensate(root, &batch)
                    {
                        tracing::warn!("file index refresh failed: {err}");
                    }
                }
                Ok(())
            }) {
                tracing::warn!("file index refresh failed: {err}");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, thread};

    #[test]
    fn unchanged_app_refresh_ignores_order_and_preserves_history_and_aliases() {
        let dir = tempfile::tempdir().unwrap();
        let service = AppService::open_default(dir.path(), true).unwrap();
        let app = |name: &str| DiscoveredApp {
            app_id: format!("app:{name}"),
            name: name.to_owned(),
            path: format!("/apps/{name}"),
            localized_name: None,
            icon: None,
        };
        let mut notes = app("Notes");
        let mail = app("Mail");
        let mut changes = service.subscribe_index_changes_ui();
        assert_eq!(
            service
                .publish_apps(&[notes.clone(), mail.clone()])
                .unwrap(),
            2
        );
        let first = *changes.borrow_and_update();
        let item = service.search_local("mail", 1).unwrap().remove(0);
        service
            .storage
            .record_history_launch(&item.id, item.kind, &item.title, None, &item.target)
            .unwrap();
        service.refresh_index_from_storage().unwrap();
        assert_eq!(
            service
                .publish_apps(&[mail.clone(), notes.clone()])
                .unwrap(),
            0
        );
        assert_eq!(*changes.borrow_and_update(), first);
        assert_eq!(service.search_local("", 1).unwrap()[0].id, item.id);
        notes.localized_name = Some("Journal".into());
        assert_eq!(
            service
                .publish_apps(&[mail.clone(), notes.clone()])
                .unwrap(),
            1
        );
        assert_eq!(
            service.search_local("journal", 1).unwrap()[0].title,
            "Journal"
        );
        notes.icon = Some("updated-icon".into());
        assert_eq!(
            service
                .publish_apps(&[mail.clone(), notes.clone()])
                .unwrap(),
            1
        );
        let indexed = service.search_local("journal", 1).unwrap().remove(0);
        assert_eq!(indexed.icon, notes.icon);
        notes.path = "/new/Notes".into();
        assert_eq!(
            service
                .publish_apps(&[mail.clone(), notes.clone()])
                .unwrap(),
            1
        );
        assert_eq!(service.search_local("", 1).unwrap()[0].id, item.id);
        notes.name = "Notebook".into();
        assert_eq!(service.publish_apps(&[notes.clone()]).unwrap(), 2);
        assert_eq!(service.publish_apps(&[]).unwrap(), 1);
        assert_eq!(service.publish_apps(&[]).unwrap(), 0);
        assert!(service.publish_apps(&[mail.clone(), mail]).is_err());
    }

    #[cfg(debug_assertions)]
    #[test]
    fn file_refresh_counts_track_replacements_without_recording_file_contents() {
        let root = tempfile::Builder::new()
            .prefix("dotools-refresh-")
            .tempdir()
            .unwrap();
        let path = root.path().join("first.txt");
        fs::write(&path, "old").unwrap();
        let previous = SearchIndex::default();
        let mut next = previous.file_snapshot();
        next.scan_directories(&[root.path().to_owned()]).unwrap();
        assert_eq!(next.file_refresh_counts(&previous), (2, 1));
        let mut previous = next;
        fs::write(&path, "new").unwrap();
        let mut next = previous.file_snapshot();
        next.scan_directories(&[root.path().to_owned()]).unwrap();
        assert_eq!(next.file_refresh_counts(&previous), (2, 0));
        fs::rename(&path, root.path().join("renamed.txt")).unwrap();
        previous = next;
        let mut next = previous.file_snapshot();
        next.scan_directories(&[root.path().to_owned()]).unwrap();
        assert_eq!(next.file_refresh_counts(&previous), (2, 2));
    }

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
    fn native_watcher_ignores_package_payload_writes() {
        let dir = tempfile::tempdir().unwrap();
        let service = AppService::open_default(dir.path().join("profile"), true).unwrap();
        let apps = dir.path().join("applications");
        let binary_dir = apps.join("Big.app/Contents/MacOS");
        fs::create_dir_all(&binary_dir).unwrap();
        let data = binary_dir.join("payload.bin");
        fs::write(&data, b"initial").unwrap();
        let (stop, rx) = watch::channel(false);
        let (tx, scans) = std::sync::mpsc::channel();
        let worker = thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_time()
                .build()
                .unwrap();
            rt.block_on(
                service.monitor(None, Vec::new(), vec![apps], rx, |full, paths| {
                    tx.send((full, paths.len())).unwrap();
                    Ok(0)
                }),
            );
        });
        assert_eq!(
            scans.recv_timeout(Duration::from_secs(8)).unwrap(),
            (true, 0)
        );
        // Establish a positive control and drain delayed directory creation
        // events (notably FSEvents). The initial scan only acknowledges watcher
        // registration, not delivery of the filesystem's first event batch.
        fs::write(binary_dir.parent().unwrap().join("Info.plist"), b"metadata").unwrap();
        let (full, _) = scans.recv_timeout(Duration::from_secs(15)).unwrap();
        assert!(
            !full,
            "an application metadata update should schedule a scan"
        );
        // Cover a burst spanning the minimum interval and the quiet period.
        for n in 0..60 {
            fs::write(&data, format!("payload {n}")).unwrap();
            thread::sleep(Duration::from_millis(100));
        }
        thread::sleep(APP_QUIET + Duration::from_millis(400));
        stop.send(true).unwrap();
        worker.join().unwrap();
        assert_eq!(scans.try_iter().count(), 0);
    }

    #[test]
    fn application_event_batches_preserve_paths_or_request_a_name_reset() {
        let mut changes = ApplicationChanges::default();
        let event = |path: &str| Ok(Event::new(EventKind::Any).add_path(path.into()));
        changes.record(event("Editor.app/Contents/Info.plist"));
        changes.record(event("desktop.ini"));
        assert_eq!(
            changes.take(),
            [PathBuf::from("Editor.app"), PathBuf::from("desktop.ini")]
        );
        for i in 0..129 {
            changes.record(event(&format!("Editor{i}.app")));
        }
        assert!(changes.take().is_empty());
        changes.record(event("New.app"));
        assert_eq!(changes.take(), [PathBuf::from("New.app")]);
        changes.record(event("Other.app"));
        changes.record(Ok(Event::new(EventKind::Any)));
        assert!(changes.take().is_empty());
    }

    #[test]
    fn package_updates_are_coalesced_by_bundle_before_counting_paths() {
        let mut changes = ApplicationChanges::default();
        for n in 0..512 {
            changes.record(Ok(Event::new(EventKind::Any)
                .add_path(format!("Big.app/Contents/Frameworks/{n}").into())));
            changes.record(Ok(Event::new(EventKind::Any).add_path(
                format!("Big.app/Contents/Resources/{n}.lproj/InfoPlist.strings").into(),
            )));
        }
        assert_eq!(changes.take(), [PathBuf::from("Big.app")]);
    }

    #[tokio::test(start_paused = true)]
    async fn continuous_metadata_writes_cannot_starve_other_app_updates() {
        let start = Deadline::now();
        let mut changes = ApplicationChanges::default();
        let event = |path: &str| Ok(Event::new(EventKind::Any).add_path(path.into()));
        assert!(changes.record(event("Other.app")));
        for _ in 0..30 {
            tokio::time::advance(Duration::from_millis(500)).await;
            assert!(!changes.record(event("Big.app/Contents/Info.plist")));
        }
        assert!(changes.deadline(start).unwrap() <= Deadline::now());
        assert_eq!(changes.take().len(), 2);
        assert!(changes.record(event("Another.app")));
        assert_eq!(changes.deadline(start), Some(Deadline::now() + APP_QUIET));
    }

    #[tokio::test(start_paused = true)]
    async fn application_batches_wait_for_both_quiet_and_minimum_interval() {
        let mut changes = ApplicationChanges::default();
        let event = |path: &str| Ok(Event::new(EventKind::Any).add_path(path.into()));
        let earliest = Deadline::now() + APP_MIN_INTERVAL;
        assert!(!changes.record(event("Big.app/Contents/MacOS/payload.bin")));
        assert!(changes.deadline(earliest).is_none());
        assert!(changes.record(event("Big.app/Contents/Info.plist")));
        assert_eq!(changes.deadline(earliest), Some(earliest));
        for _ in 0..12 {
            tokio::time::advance(Duration::from_millis(500)).await;
            assert!(!changes.record(event("Big.app/Contents/Info.plist")));
            assert!(changes.deadline(earliest).unwrap() > Deadline::now());
        }
        let due = Deadline::now() + APP_QUIET;
        tokio::time::advance(Duration::from_millis(500)).await;
        assert!(!changes.record(event(
            "Big.app/Contents/Frameworks/Helper.app/Contents/Info.plist"
        )));
        assert_eq!(changes.deadline(earliest), Some(due));
        assert_eq!(changes.take(), [PathBuf::from("Big.app")]);
        assert!(changes.deadline(earliest).is_none());
        assert!(changes.record(event("Installer.lnk")));
    }

    #[tokio::test]
    async fn shutdown_during_app_discovery_skips_the_pending_file_scan() {
        let dir = tempfile::tempdir().unwrap();
        let service = AppService::open_default(dir.path().join("profile"), true).unwrap();
        let documents = dir.path().join("documents");
        fs::create_dir(&documents).unwrap();
        fs::write(documents.join("Budget.txt"), []).unwrap();
        let (stop, rx) = watch::channel(false);

        // Both scans are due at startup. Simulate a quit while the first one
        // is blocked on application discovery, before it can check shutdown.
        service
            .monitor(None, vec![documents], Vec::new(), rx, |full, _| {
                assert!(full);
                stop.send(true).unwrap();
                Ok(0)
            })
            .await;
        assert!(service.file_index_roots_ui().is_empty());
        assert!(service.search_local("Budget", 1).unwrap().is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn idle_monitor_waits_for_deadlines_and_shutdown_wakes_it_immediately() {
        use std::cell::Cell;
        let dir = tempfile::tempdir().unwrap();
        let service = AppService::open_default(dir.path(), true).unwrap();
        let (stop, rx) = watch::channel(false);
        let scans = Cell::new(0);
        let monitor = service.monitor(None, Vec::new(), Vec::new(), rx, |full, _| {
            assert!(full);
            scans.set(scans.get() + 1);
            Ok(0)
        });
        let check = async {
            tokio::time::sleep(Duration::from_secs(301)).await;
            assert_eq!(
                scans.get(),
                1,
                "a quiet desktop should not re-enumerate every minute"
            );
            tokio::time::sleep(Duration::from_secs(300)).await;
            assert_eq!(scans.get(), 2, "reconcile missed events and Store apps");
            stop.send(true).unwrap();
            Deadline::now()
        };
        let (_, sent) = tokio::join!(monitor, check);
        assert_eq!(sent.elapsed(), Duration::ZERO);
    }

    #[tokio::test(start_paused = true)]
    async fn showing_the_launcher_picks_up_late_app_roots_without_periodic_polling() {
        use std::cell::Cell;
        let dir = tempfile::tempdir().unwrap();
        let service = AppService::open_default(dir.path().join("profile"), true).unwrap();
        let apps = dir.path().join("applications");
        let (stop, rx) = watch::channel(false);
        let scans = Cell::new(0);
        let monitor = service.monitor(None, Vec::new(), vec![apps.clone()], rx, |full, paths| {
            if scans.get() > 0 {
                assert!(!full);
                assert!(paths.contains(&apps));
            }
            scans.set(scans.get() + 1);
            Ok(0)
        });
        let check = async {
            tokio::time::sleep(Duration::from_secs(10)).await;
            service.recheck_missing_app_roots_ui();
            tokio::time::sleep(Duration::from_secs(10)).await;
            assert_eq!(scans.get(), 1);
            fs::create_dir_all(apps.join("First.app")).unwrap();
            service.recheck_missing_app_roots_ui();
            tokio::time::sleep(Duration::from_secs(2)).await;
            assert_eq!(scans.get(), 2);
            service.recheck_missing_app_roots_ui();
            tokio::time::sleep(Duration::from_secs(30)).await;
            assert_eq!(scans.get(), 2);
            stop.send(true).unwrap();
        };
        tokio::join!(monitor, check);
    }

    #[test]
    fn application_directory_events_refresh_search_without_polling_or_store_enumeration() {
        verify_app_watcher(false);
    }

    #[test]
    fn late_app_roots_keep_receiving_events_after_launcher_check() {
        verify_app_watcher(true);
    }

    fn verify_app_watcher(late: bool) {
        let dir = tempfile::tempdir().unwrap();
        let service = AppService::open_default(dir.path().join("profile"), true).unwrap();
        let apps = dir.path().join("applications");
        if !late {
            fs::create_dir(&apps).unwrap();
        }
        let item = apps.join("WatchSample.app");
        let (stop, rx) = watch::channel(false);
        let (reported, events) = std::sync::mpsc::channel();
        let worker = service.clone();
        let target = item.clone();
        let task = thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_time()
                .build()
                .unwrap();
            runtime.block_on(worker.monitor(None, Vec::new(), vec![apps], rx, |full, _| {
                let snapshot = if target.is_dir() {
                    vec![DiscoveredApp {
                        app_id: "app:watch-sample".into(),
                        name: "WatchSample".into(),
                        localized_name: None,
                        path: target.to_string_lossy().into_owned(),
                        icon: None,
                    }]
                } else {
                    Vec::new()
                };
                worker.publish_apps(&snapshot)?;
                reported.send((full, snapshot.len())).unwrap();
                Ok(snapshot.len())
            }));
        });
        assert_eq!(
            events.recv_timeout(Duration::from_secs(8)).unwrap(),
            (true, 0)
        );
        fs::create_dir_all(&item).unwrap();
        if late {
            service.recheck_missing_app_roots_ui();
        }
        let wait_for = |expected| {
            let start = Instant::now();
            loop {
                let remaining = Duration::from_secs(12).saturating_sub(start.elapsed());
                let (full, count) = events.recv_timeout(remaining).unwrap();
                assert!(!full, "directory events should not enumerate Store apps");
                if count == expected {
                    break;
                }
            }
            assert_eq!(
                service.search_local("WatchSample", 1).unwrap().len(),
                expected
            );
        };
        wait_for(1);
        fs::remove_dir(&item).unwrap();
        wait_for(0);
        stop.send(true).unwrap();
        task.join().unwrap();
    }

    #[test]
    fn file_refresh_publishes_one_change_per_batch_and_skips_unchanged_scans() {
        let data = tempfile::tempdir().unwrap();
        let files = tempfile::Builder::new()
            .prefix("dotools-fixture-")
            .tempdir()
            .unwrap();
        let service = AppService::open_default(data.path(), true).unwrap();
        let mut changes = service.subscribe_index_changes_ui();
        let before = *changes.borrow_and_update();
        for i in 0..32 {
            fs::write(files.path().join(format!("Budget-{i}.txt")), []).unwrap();
        }
        service.scan_user_directory(files.path()).unwrap();
        assert_eq!(*changes.borrow_and_update(), before + 1);
        fs::write(files.path().join("Budget-0.txt"), b"new contents").unwrap();
        service.scan_user_directory(files.path()).unwrap();
        assert!(!changes.has_changed().unwrap());
        let path = files.path().join("Budget-1.txt");
        fs::remove_file(&path).unwrap();
        fs::create_dir(&path).unwrap();
        service.scan_user_directory(files.path()).unwrap();
        assert!(changes.has_changed().unwrap());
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
        let mut changes = service.subscribe_index_changes_ui();
        let worker = service.clone();
        let task = thread::spawn(move || {
            tokio::runtime::Builder::new_current_thread()
                .enable_time()
                .build()
                .unwrap()
                .block_on(worker.monitor(None, paths, Vec::new(), rx, |_, _| Ok(0)))
        });
        let mut wait_for = |name: &str, present: bool| {
            let start = Instant::now();
            while !changes.has_changed().unwrap()
                || service.search_local(name, 1).unwrap().is_empty() == present
            {
                assert!(
                    start.elapsed() < Duration::from_secs(8),
                    "{name} present={present}"
                );
                thread::sleep(Duration::from_millis(20));
            }
            changes.borrow_and_update();
        };
        wait_for("Initial", true);
        fs::write(extra.join("Draft.txt"), []).unwrap();
        wait_for("Draft", true);
        fs::rename(extra.join("Draft.txt"), extra.join("Final.txt")).unwrap();
        wait_for("Final", true);
        assert!(service.search_local("Draft", 1).unwrap().is_empty());
        fs::remove_file(extra.join("Final.txt")).unwrap();
        wait_for("Final", false);
        stop.send(true).unwrap();
        task.join().unwrap();
        drop(service);
        fs::remove_dir_all(dir).unwrap();
    }
}
