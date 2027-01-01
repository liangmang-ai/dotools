use crate::{
    SearchIndex,
    index::file_item,
    matching::{Query, Terms},
};
use dotools_protocol::SearchItem;
use std::{
    cmp::Reverse,
    collections::{BinaryHeap, HashMap, HashSet},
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
    pub truncated: bool,
}

#[derive(Default)]
pub(crate) struct FileIndex {
    pub config: IndexConfig,
    roots: HashSet<PathBuf>,
    pub hot: HashMap<PathBuf, Terms>,
    pub cold: Option<Arc<DiskIndex>>,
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

    fn scan(&mut self, root: &Path, subtree: &Path) -> io::Result<ScanReport> {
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
        for part in std::iter::once(None).chain(relative.components().map(Some)) {
            if let Some(part) = part {
                cursor.push(part);
            }
            match fs::symlink_metadata(&cursor) {
                Ok(meta) if !linked(&meta) && !self.excluded(&cursor) => {}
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
                let path = path?;
                if !path.starts_with(subtree) {
                    write_path(output, &path)?;
                }
            }
        }
        let retained = self.hot.keys().filter(|p| !p.starts_with(subtree)).count();
        let slots = self.config.max_indexed_files.saturating_sub(retained);
        let mut fresh = HashMap::new();
        if skip {
            report.skipped += 1;
        } else {
            let mut stack = vec![fs::read_dir(subtree)?];
            while let Some(dir) = stack.last_mut() {
                let Some(entry) = dir.next() else {
                    stack.pop();
                    continue;
                };
                let Ok(entry) = entry else {
                    report.skipped += 1;
                    continue;
                };
                let path = entry.path();
                let Ok(meta) = fs::symlink_metadata(&path) else {
                    report.skipped += 1;
                    continue;
                };
                if linked(&meta) || path.to_str().is_none() {
                    report.skipped += 1;
                    continue;
                }
                if meta.is_dir() {
                    if self.excluded(&path) || stack.len() >= 96 {
                        report.skipped += 1;
                        continue;
                    }
                    match fs::read_dir(path) {
                        Ok(children) => stack.push(children),
                        Err(_) => report.skipped += 1,
                    }
                } else if meta.is_file() {
                    if fresh.len() < slots {
                        let terms = Terms::new(&entry.file_name().to_string_lossy());
                        fresh.insert(path, terms);
                    } else {
                        report.truncated = true;
                        let Some((_, output)) = &mut disk else { break };
                        write_path(output, &path)?;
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
        self.hot.retain(|p, _| !p.starts_with(subtree));
        self.hot.extend(fresh);
        self.cold = cold;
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

fn linked(metadata: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        // Reparse points include directory junctions and cloud placeholders.
        if metadata.file_attributes() & 0x400 != 0 {
            return true;
        }
    }
    metadata.is_symlink()
}

impl SearchIndex {
    pub fn indexed_files(&self) -> usize {
        self.files.hot.len()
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
        let report = self.files.scan(&root, &root)?;
        self.files.roots.insert(root);
        Ok(report)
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
        self.files.scan(&root, &directory)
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
        if dirs.is_empty() && event.need_rescan() {
            dirs.insert(root);
        }
        dirs.into_iter().map(|d| self.rescan_subtree(d)).collect()
    }
}

// Each generation is immutable while an async query holds an Arc. The cache
// contains only UTF-8 paths separated by NUL (a byte forbidden in filenames).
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

    fn paths(&self) -> io::Result<impl Iterator<Item = io::Result<PathBuf>>> {
        Ok(BufReader::new(File::open(&self.0)?).split(0).map(|bytes| {
            let path = String::from_utf8(bytes?).map_err(|_| io::ErrorKind::InvalidData)?;
            Ok(PathBuf::from(path))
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
            let path = path?;
            let terms = Terms::new(&path.file_name().unwrap_or_default().to_string_lossy());
            if let Some(score) = query.score(&terms) {
                best.push((Reverse(score), path));
                if best.len() > limit {
                    best.pop();
                }
            }
        }
        Ok(best
            .into_sorted_vec()
            .into_iter()
            .map(|(_, p)| file_item(&p, false))
            .collect())
    }
}

fn write_path(output: &mut BufWriter<File>, path: &Path) -> io::Result<()> {
    output.write_all(path.as_os_str().as_encoded_bytes())?;
    output.write_all(&[0])
}
