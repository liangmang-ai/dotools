use crate::{
    SearchIndex,
    index::file_item,
    matching::{Query, Terms},
};
use dotools_protocol::SearchItem;
use std::{
    cmp::Reverse,
    collections::{BinaryHeap, HashMap, HashSet, VecDeque},
    fs::{self, File},
    io::{self, BufRead, BufReader, BufWriter, Write},
    path::{Component, Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};

#[derive(Clone)]
pub struct IndexConfig {
    pub max_indexed_files: usize,
    pub excluded_dirs: HashSet<String>,
    /// Host-private cache directory. Without it, stop at the memory budget
    /// and let platform search supply the long tail.
    pub disk_cache_dir: Option<PathBuf>,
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
            disk_cache_dir: None,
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
    pub spilled: usize,
    pub skipped: usize,
    /// Distinguish an explicitly filtered root from an empty directory.
    pub root_skipped: bool,
    pub truncated: bool,
}

#[derive(Clone, Default)]
pub(crate) struct FileIndex {
    pub config: IndexConfig,
    roots: Vec<PathBuf>,
    truncated_roots: HashSet<PathBuf>,
    pub hot: Arc<HashMap<PathBuf, (Terms, bool)>>,
    pub cold: Option<Arc<DiskIndex>>,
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
    pub fn new(config: IndexConfig) -> Self {
        Self {
            config,
            ..Self::default()
        }
    }

    fn excluded(&self, path: &Path) -> bool {
        self.config.excluded(path)
    }

    // Divide the budget in registration order (desktop first). A small
    // root passes spare slots to the next one. Revisit only truncated roots
    // when a later root leaves room, keeping the open-reader count bounded.
    fn rebalance(
        &mut self,
        roots: Vec<PathBuf>,
        requested: Option<&Path>,
    ) -> io::Result<ScanReport> {
        let mut next = Self::new(self.config.clone());
        let mut remaining = self.config.max_indexed_files;
        let mut reports = HashMap::<&Path, ScanReport>::new();
        let mut active: Vec<_> = roots.iter().map(PathBuf::as_path).collect();
        while !active.is_empty() {
            let mut pending = Vec::new();
            for (index, root) in active.iter().copied().enumerate() {
                let previous = reports.get(root).map_or(0, |r| r.indexed);
                let share = remaining.div_ceil(active.len() - index);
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
        if roots.len() > 1 && !self.truncated_roots.is_empty() {
            return self.rebalance(roots, Some(root));
        }
        let report = self.scan_limited(root, subtree, self.config.max_indexed_files)?;
        if roots.len() > 1 && report.truncated {
            return self.rebalance(roots, Some(root));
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
        let mut disk = self
            .config
            .disk_cache_dir
            .as_deref()
            .map(DiskIndex::create)
            .transpose()?;
        if let (Some(old), Some((_, output))) = (&self.cold, &mut disk) {
            for path in old.paths()? {
                let (path, is_dir) = path?;
                if !path.starts_with(subtree) {
                    write_path(output, &path, is_dir)?;
                }
            }
        }
        let retained = self.hot.keys().filter(|p| !p.starts_with(subtree)).count();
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
                        let Some((_, output)) = &mut disk else { break };
                        write_path(output, &path, meta.is_dir())?;
                        report.spilled += 1;
                    }
                }
            }
        }
        let cold = if let Some((index, mut output)) = disk {
            output.flush()?;
            Some(Arc::new(index))
        } else {
            None
        };
        report.indexed = fresh.len();
        if retained == 0 {
            self.hot = Arc::new(fresh);
        } else {
            let hot = Arc::make_mut(&mut self.hot);
            hot.retain(|p, _| !p.starts_with(subtree));
            hot.extend(fresh);
        }
        self.cold = cold;
        if report.truncated {
            self.truncated_roots.insert(root.to_owned());
        } else if root == subtree {
            self.truncated_roots.remove(root);
        }
        tracing::debug!(
            indexed = report.indexed,
            spilled = report.spilled,
            skipped = report.skipped,
            "file scan finished"
        );
        Ok(report)
    }
}

impl IndexConfig {
    pub(crate) fn excluded(&self, path: &Path) -> bool {
        self.disk_cache_dir
            .as_ref()
            .is_some_and(|p| path.starts_with(p))
            || path
                .file_name()
                .and_then(|s| s.to_str())
                .is_some_and(|name| self.excluded_dirs.contains(&name.to_lowercase()))
    }
}

pub(crate) fn package(path: &Path) -> bool {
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

pub(crate) fn dotfile(path: &Path) -> bool {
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
        snapshot
    }

    /// Publish file updates without reverting newer pins, history, apps or plugins.
    pub fn swap_files(&mut self, snapshot: &mut Self) {
        std::mem::swap(&mut self.files, &mut snapshot.files);
    }

    pub fn indexed_files(&self) -> usize {
        self.files.hot.len()
    }

    pub fn file_index_truncated(&self) -> bool {
        !self.files.truncated_roots.is_empty()
    }

    /// Replace the monitored local roots in priority order.
    pub fn scan_directories(&mut self, roots: &[PathBuf]) -> io::Result<()> {
        if roots
            .iter()
            .any(|root| !root.is_absolute() || root.components().any(|c| c == Component::ParentDir))
        {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        self.files.rebalance(roots.to_vec(), None)?;
        Ok(())
    }

    /// Memory-resident entries and truncation per root for local diagnostics.
    pub fn file_index_roots(&self) -> Vec<(PathBuf, usize, bool)> {
        self.files
            .roots
            .iter()
            .map(|root| {
                let count = self
                    .files
                    .hot
                    .keys()
                    .filter(|path| path.starts_with(root))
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
            .min_by_key(|root| root.components().count())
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

// Each generation is immutable while an async query holds an Arc. The cache
// contains NUL-separated UTF-8 paths prefixed by their kind (D/F).
pub(crate) struct DiskIndex(PathBuf);

impl Drop for DiskIndex {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

impl DiskIndex {
    fn create(dir: &Path) -> io::Result<(Self, BufWriter<File>)> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        fs::create_dir_all(dir)?;
        loop {
            let seq = NEXT.fetch_add(1, Ordering::Relaxed);
            let path = dir.join(format!("search-{}-{seq}.idx", std::process::id()));
            let mut options = File::options();
            options.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.mode(0o600);
            }
            match options.open(&path) {
                Ok(file) => return Ok((Self(path), BufWriter::new(file))),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e),
            }
        }
    }

    fn paths(&self) -> io::Result<impl Iterator<Item = io::Result<(PathBuf, bool)>>> {
        Ok(BufReader::new(File::open(&self.0)?).split(0).map(|bytes| {
            let path = String::from_utf8(bytes?).map_err(|_| io::ErrorKind::InvalidData)?;
            match path.as_bytes().first() {
                Some(kind @ (b'D' | b'F')) => Ok((PathBuf::from(&path[1..]), *kind == b'D')),
                _ => Err(io::ErrorKind::InvalidData.into()),
            }
        }))
    }

    pub fn search(
        &self,
        text: &str,
        limit: usize,
        cancelled: &std::sync::atomic::AtomicBool,
    ) -> io::Result<Vec<SearchItem>> {
        let mut query = Query::new(text);
        let mut best = BinaryHeap::new();
        for path in self.paths()? {
            if cancelled.load(Ordering::Relaxed) {
                break;
            }
            let (path, is_dir) = path?;
            let terms = Terms::new(&path.file_name().unwrap_or_default().to_string_lossy());
            if let Some(score) = query.score(&terms) {
                best.push((Reverse(score), path, is_dir));
                if best.len() > limit {
                    best.pop();
                }
            }
        }
        Ok(best
            .into_sorted_vec()
            .into_iter()
            .map(|(_, p, is_dir)| file_item(&p, is_dir))
            .collect())
    }
}

fn write_path(output: &mut BufWriter<File>, path: &Path, is_dir: bool) -> io::Result<()> {
    output.write_all(if is_dir { b"D" } else { b"F" })?;
    output.write_all(path.as_os_str().as_encoded_bytes())?;
    output.write_all(&[0])
}
