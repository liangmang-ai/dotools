use crate::{SearchIndex, matching::Terms};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    fs, io,
    path::{Component, Path, PathBuf},
    sync::Arc,
};

#[derive(Clone)]
pub struct IndexConfig {
    pub max_indexed_files: usize,
    pub excluded_dirs: HashSet<String>,
    pub allow_network: bool,
    pub allow_removable: bool,
    pub allow_cloud: bool,
}

impl Default for IndexConfig {
    fn default() -> Self {
        Self {
            max_indexed_files: 10_000,
            excluded_dirs: [
                ".git",
                "node_modules",
                "venv",
                "pods",
                "target",
                "dist",
                "build",
                ".cache",
                "cache",
                "caches",
                "temp",
                "temporary internet files",
                "deriveddata",
                ".trash",
                "$recycle.bin",
                "system volume information",
            ]
            .into_iter()
            .map(str::to_owned)
            .collect(),
            allow_network: false,
            allow_removable: false,
            allow_cloud: false,
        }
    }
}

/// The host classifies mounted volumes. Scans only enumerate names and metadata.
#[derive(Clone, Copy)]
pub enum VolumeKind {
    Local,
    Network,
    Removable,
    Cloud,
}

#[derive(Default, Debug)]
pub struct ScanReport {
    pub indexed: usize,
    pub skipped: usize,
    /// Distinguish an explicitly filtered root from an empty directory.
    pub root_skipped: bool,
    pub truncated: bool,
}

#[derive(Clone, Default)]
pub(crate) struct FileIndex {
    config: IndexConfig,
    #[cfg(debug_assertions)]
    scanned: usize,
    roots: Vec<PathBuf>,
    desktop: Option<PathBuf>,
    truncated_roots: HashSet<PathBuf>,
    pub hot: Arc<HashMap<PathBuf, (Terms, bool)>>,
}

/// Drain the current level before descending. Rotate after each entry so
/// siblings share slots without reserving unused capacity for small folders.
/// Keep only a bounded number of directory handles open at a time.
#[derive(Default)]
struct BreadthFirst {
    pending: VecDeque<PathBuf>,
    children: VecDeque<PathBuf>,
    readers: VecDeque<fs::ReadDir>,
}

impl BreadthFirst {
    fn next(&mut self, report: &mut ScanReport) -> Option<PathBuf> {
        loop {
            if self.pending.is_empty() && self.readers.is_empty() {
                std::mem::swap(&mut self.pending, &mut self.children);
            }
            while self.readers.len() < 32 {
                let Some(dir) = self.pending.pop_front() else {
                    break;
                };
                // A queued folder may have been replaced by a link.
                if fs::symlink_metadata(&dir).is_ok_and(|m| m.is_dir() && !ignored(&dir, &m))
                    && let Ok(entries) = fs::read_dir(&dir)
                {
                    self.readers.push_back(entries);
                } else {
                    report.skipped += 1;
                }
            }
            let Some(mut entries) = self.readers.pop_front() else {
                if self.children.is_empty() {
                    return None;
                }
                continue;
            };
            if let Some(entry) = entries.next() {
                self.readers.push_back(entries);
                match entry {
                    Ok(entry) => return Some(entry.path()),
                    Err(_) => report.skipped += 1,
                }
            }
        }
    }
}

impl FileIndex {
    pub(crate) fn new(config: IndexConfig) -> Self {
        Self {
            config,
            ..Self::default()
        }
    }

    fn excluded(&self, path: &Path) -> bool {
        path.file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| self.config.excluded_dirs.contains(&name.to_lowercase()))
    }

    // Give the desktop the same capacity it would have without extra roots.
    // Other directories share the remainder, passing spare slots forward and
    // revisiting truncated roots when a later directory leaves room.
    fn rebalance(
        &mut self,
        roots: Vec<PathBuf>,
        desktop: Option<PathBuf>,
        requested: Option<&Path>,
    ) -> io::Result<ScanReport> {
        let mut next = Self::new(self.config.clone());
        next.desktop = desktop;
        #[cfg(debug_assertions)]
        {
            next.scanned = self.scanned;
        }
        let mut remaining = self.config.max_indexed_files;
        let mut reports = HashMap::<&Path, ScanReport>::new();
        let mut active: Vec<_> = roots.iter().map(PathBuf::as_path).collect();
        while !active.is_empty() {
            let mut pending = Vec::new();
            for (index, root) in active.iter().copied().enumerate() {
                let previous = reports.get(root).map_or(0, |r| r.indexed);
                let share = if next.desktop.as_deref() == Some(root) {
                    remaining
                } else {
                    remaining.div_ceil(active.len() - index)
                };
                let report = match next.scan_limited(root, root, previous + share) {
                    Ok(report) => report,
                    // Missing or inaccessible optional roots must not prevent
                    // publishing the desktop and other available directories.
                    Err(err)
                        if Some(root) != requested
                            && matches!(
                                err.kind(),
                                io::ErrorKind::PermissionDenied
                                    | io::ErrorKind::NotFound
                                    | io::ErrorKind::NotADirectory
                            ) =>
                    {
                        tracing::warn!("index root unavailable: {err}");
                        continue;
                    }
                    Err(err) => return Err(err),
                };
                remaining = remaining + previous - report.indexed;
                if report.truncated {
                    pending.push(root);
                }
                reports.insert(root, report);
            }
            if remaining == 0 {
                break;
            }
            // Compensate roots that lost a slot to rounding in the last pass.
            pending.sort_by_key(|root| reports[*root].indexed);
            active = pending;
        }
        let report = requested
            .and_then(|path| reports.remove(path))
            .unwrap_or_default();
        next.roots = roots;
        *self = next;
        Ok(report)
    }

    fn scan(&mut self, root: &Path, subtree: &Path) -> io::Result<ScanReport> {
        let mut roots = self.roots.clone();
        if !roots.iter().any(|dir| dir == root) {
            roots.push(root.to_owned());
        }
        let includes_desktop = self
            .desktop
            .as_deref()
            .is_some_and(|desktop| root != desktop && desktop.starts_with(subtree));
        if roots.len() > 1 && (includes_desktop || !self.truncated_roots.is_empty()) {
            return self.rebalance(roots, self.desktop.clone(), Some(root));
        }
        let report = self.scan_limited(root, subtree, self.config.max_indexed_files)?;
        if roots.len() > 1 && report.truncated {
            return self.rebalance(roots, self.desktop.clone(), Some(root));
        }
        self.roots = roots;
        Ok(report)
    }

    fn scan_limited(
        &mut self,
        root: &Path,
        subtree: &Path,
        limit: usize,
    ) -> io::Result<ScanReport> {
        let relative = subtree
            .strip_prefix(root)
            .map_err(|_| io::ErrorKind::InvalidInput)?;
        if relative
            .components()
            .any(|c| !matches!(c, Component::Normal(_)))
        {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        // Examine every traversed component again, including replaced parents
        // after dropped watcher events. Never descend into links or junctions.
        let mut cursor = root.to_owned();
        let mut skip = false;
        for part in relative.components() {
            match fs::symlink_metadata(&cursor) {
                Ok(meta)
                    if !ignored(&cursor, &meta) && !self.excluded(&cursor) && !package(&cursor) => {
                }
                Ok(_) => {
                    skip = true;
                    break;
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound => {
                    skip = true;
                    break;
                }
                Err(e) => return Err(e),
            }
            cursor.push(part);
        }
        let mut report = ScanReport::default();
        // A recursive watch on an ancestor also covers the desktop. Its
        // separate allocation must survive parent rescans and count only once.
        let separate = self
            .desktop
            .as_deref()
            .filter(|dir| *dir != root && dir.starts_with(root));
        let keep = |path: &Path| {
            !path.starts_with(subtree) || separate.is_some_and(|desktop| path.starts_with(desktop))
        };
        let retained = self.hot.keys().filter(|p| keep(p)).count();
        let slots = self
            .config
            .max_indexed_files
            .saturating_sub(retained)
            .min(limit);
        let mut fresh = HashMap::new();
        if skip {
            report.skipped += 1;
        } else {
            // Include the subtree itself on watcher refreshes. Otherwise
            // updating a child would remove its parent from the index.
            let mut first = Some(subtree.to_owned());
            let mut queue = BreadthFirst::default();
            let max_depth = root.components().count() + 96;
            while let Some(path) = first.take().or_else(|| queue.next(&mut report)) {
                if separate == Some(path.as_path()) {
                    continue;
                }
                #[cfg(debug_assertions)]
                {
                    self.scanned += 1;
                }
                let meta = match fs::symlink_metadata(&path) {
                    Ok(meta) => meta,
                    Err(e) if path == subtree && e.kind() != io::ErrorKind::NotFound => {
                        return Err(e);
                    }
                    Err(_) => {
                        report.skipped += 1;
                        report.root_skipped |= path == root;
                        continue;
                    }
                };
                if ignored(&path, &meta)
                    || path.to_str().is_none()
                    || (!meta.is_file() && !meta.is_dir())
                {
                    report.skipped += 1;
                    report.root_skipped |= path == root;
                    continue;
                }
                let bundle = meta.is_dir() && package(&path);
                if meta.is_dir() {
                    if self.excluded(&path) || path.components().count() >= max_depth {
                        report.skipped += 1;
                        report.root_skipped |= path == root;
                        continue;
                    }
                    if !bundle {
                        if path == subtree {
                            queue.readers.push_back(fs::read_dir(&path)?);
                        } else {
                            queue.children.push_back(path.clone());
                        }
                    }
                } else if path == root {
                    return Err(io::ErrorKind::NotADirectory.into());
                }
                if path != root || bundle {
                    if fresh.len() < slots {
                        let terms =
                            Terms::new(&path.file_name().unwrap_or_default().to_string_lossy());
                        fresh.insert(path, (terms, meta.is_dir()));
                    } else {
                        report.truncated = true;
                        break;
                    }
                }
            }
        }
        report.indexed = fresh.len();
        if retained == 0 {
            self.hot = Arc::new(fresh);
        } else {
            let hot = Arc::make_mut(&mut self.hot);
            hot.retain(|p, _| keep(p));
            hot.extend(fresh);
        }
        if report.truncated {
            self.truncated_roots.insert(root.to_owned());
        } else if root == subtree {
            self.truncated_roots.remove(root);
        }
        tracing::debug!(
            indexed = report.indexed,
            skipped = report.skipped,
            "file scan finished"
        );
        Ok(report)
    }
}

fn package(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| {
            [
                "app",
                "photoslibrary",
                "bundle",
                "framework",
                "plugin",
                "rtfd",
                "pages",
                "numbers",
                "key",
                "xcodeproj",
                "xcworkspace",
            ]
            .iter()
            .any(|p| ext.eq_ignore_ascii_case(p))
        })
}

fn dotfile(path: &Path) -> bool {
    path.file_name()
        .is_some_and(|name| name.as_encoded_bytes().starts_with(b"."))
}

fn ignored(path: &Path, metadata: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        let attrs = metadata.file_attributes();
        if attrs & 0x2 != 0
            || (attrs & 0x400 != 0 && !dotools_platform::search::is_cloud_placeholder(path))
        {
            return true;
        }
    }
    #[cfg(target_os = "macos")]
    {
        use std::os::macos::fs::MetadataExt;
        if metadata.st_flags() & 0x8000 != 0 {
            // UF_HIDDEN
            return true;
        }
    }
    metadata.is_symlink() || dotfile(path)
}

impl SearchIndex {
    /// Cheap file-only snapshot for a background scan. The first partial update
    /// copies the shared entries outside the host's search lock.
    pub fn file_snapshot(&self) -> Self {
        let mut snapshot = Self::default();
        snapshot.files = self.files.clone();
        #[cfg(debug_assertions)]
        {
            snapshot.files.scanned = 0;
        }
        snapshot
    }

    /// Publish file updates without reverting newer pins, history, apps or plugins.
    pub fn swap_files(&mut self, snapshot: &mut Self) {
        std::mem::swap(&mut self.files, &mut snapshot.files);
    }

    /// Search rows depend only on the indexed paths and file/directory kind.
    /// A content-only edit or a rescan in a different order needs no UI work.
    pub fn file_rows_changed(&self, previous: &Self) -> bool {
        let next = &self.files.hot;
        let before = &previous.files.hot;
        next.len() != before.len()
            || (!Arc::ptr_eq(next, before)
                && next.iter().any(|(path, (_, dir))| {
                    before.get(path).map(|(_, was_dir)| was_dir) != Some(dir)
                }))
    }

    /// Repair a missed rename/deletion without extending the configured roots.
    /// Unknown paths (e.g. old history) are never used to initiate a scan.
    pub fn refresh_indexed_parent(&mut self, path: &Path) -> io::Result<()> {
        if self.files.hot.contains_key(path)
            && let Some(parent) = path.parent()
        {
            self.rescan_subtree(parent)?;
        }
        Ok(())
    }

    /// Counts visited paths and changed resident file or folder entries since
    /// this update's snapshot was taken. Does not read file contents.
    #[cfg(debug_assertions)]
    pub fn file_refresh_counts(&self, previous: &Self) -> (usize, usize) {
        let next = &self.files.hot;
        let before = &previous.files.hot;
        let changed = next
            .iter()
            .filter(|(path, (_, dir))| before.get(*path).map(|(_, was_dir)| was_dir) != Some(dir))
            .count()
            + before
                .keys()
                .filter(|path| !next.contains_key(*path))
                .count();
        (self.files.scanned, changed)
    }

    pub fn indexed_files(&self) -> usize {
        self.files.hot.len()
    }

    pub fn file_index_truncated(&self) -> bool {
        !self.files.truncated_roots.is_empty()
    }

    /// Share the available capacity across ordinary local roots.
    pub fn scan_directories(&mut self, roots: &[PathBuf]) -> io::Result<()> {
        self.scan_directories_with_desktop(roots, None)
    }

    /// Watch roots may subsume the desktop. Keep the actual system desktop
    /// separate from ordinary roots regardless of its name or localization.
    pub fn scan_directories_with_desktop(
        &mut self,
        roots: &[PathBuf],
        desktop: Option<&Path>,
    ) -> io::Result<()> {
        if roots
            .iter()
            .map(PathBuf::as_path)
            .chain(desktop)
            .any(|root| !root.is_absolute() || root.components().any(|c| c == Component::ParentDir))
        {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let mut ordered: Vec<_> = desktop.into_iter().map(Path::to_owned).collect();
        ordered.extend(
            roots
                .iter()
                .filter(|root| !desktop.is_some_and(|dir| root.starts_with(dir)))
                .cloned(),
        );
        self.files
            .rebalance(ordered, desktop.map(Path::to_owned), None)?;
        Ok(())
    }

    /// Memory-resident entries and truncation per root for local diagnostics.
    pub fn file_index_roots(&self) -> Vec<(PathBuf, usize, bool)> {
        self.files
            .roots
            .iter()
            .map(|root| {
                let separate = self
                    .files
                    .desktop
                    .as_ref()
                    .filter(|dir| *dir != root && dir.starts_with(root));
                let count = self
                    .files
                    .hot
                    .keys()
                    .filter(|path| {
                        path.starts_with(root) && !separate.is_some_and(|dir| path.starts_with(dir))
                    })
                    .count();
                (
                    root.clone(),
                    count,
                    self.files.truncated_roots.contains(root),
                )
            })
            .collect()
    }

    pub fn scan_directory(&mut self, root: impl AsRef<Path>) -> io::Result<ScanReport> {
        self.scan_volume(root, VolumeKind::Local)
    }

    pub fn scan_volume(
        &mut self,
        root: impl AsRef<Path>,
        kind: VolumeKind,
    ) -> io::Result<ScanReport> {
        let config = &self.files.config;
        let allowed = match kind {
            VolumeKind::Local => true,
            VolumeKind::Network => config.allow_network,
            VolumeKind::Removable => config.allow_removable,
            VolumeKind::Cloud => config.allow_cloud,
        };
        if !allowed {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        let root = std::path::absolute(root)?;
        if root.components().any(|c| c == Component::ParentDir) {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        self.files.scan(&root, &root)
    }

    /// Replace just this subtree, removing disappeared files and preserving
    /// unrelated roots. Passing a missing directory removes its cached rows.
    pub fn rescan_subtree(&mut self, directory: impl AsRef<Path>) -> io::Result<ScanReport> {
        let directory = std::path::absolute(directory)?;
        let root = self
            .files
            .roots
            .iter()
            .filter(|root| directory.starts_with(root))
            .max_by_key(|root| root.components().count())
            .cloned()
            .ok_or(io::ErrorKind::PermissionDenied)?;
        // Reallocate freed slots fairly when a truncated root changes.
        if self.files.truncated_roots.contains(&root) {
            self.files.scan(&root, &root)
        } else {
            self.files.scan(&root, &directory)
        }
    }

    /// Feed debounced watcher events from a background task, including both
    /// sides of renames. On overflow without paths, rescan only the watched root.
    pub fn compensate(
        &mut self,
        root: &Path,
        event: &notify::Event,
    ) -> io::Result<Vec<ScanReport>> {
        let root = std::path::absolute(root)?;
        if !self.files.roots.contains(&root) {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        let mut dirs = HashSet::new();
        for path in &event.paths {
            let p = std::path::absolute(path)?;
            if p.starts_with(&root) {
                let affected = if p == root {
                    &root
                } else {
                    p.parent().unwrap_or(&root)
                };
                dirs.insert(affected.to_owned());
            }
        }
        if event.need_rescan() || (!dirs.is_empty() && !self.files.truncated_roots.is_empty()) {
            return Ok(vec![self.files.scan(&root, &root)?]);
        }
        let mut dirs: Vec<_> = dirs.into_iter().collect();
        dirs.sort();
        let mut reports = Vec::new();
        let mut previous = None;
        for dir in dirs {
            if previous
                .as_ref()
                .is_some_and(|p: &PathBuf| dir.starts_with(p))
            {
                continue;
            }
            reports.push(self.rescan_subtree(&dir)?);
            previous = Some(dir);
        }
        Ok(reports)
    }
}
