//! Bounded memory cache for decoded launcher icon sources.
use gpui::Image;
use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::time::{Duration, Instant};

const MAX_MEMORY_CACHE_ENTRIES: usize = 64;
const POSITIVE_RECHECK_TTL: Duration = Duration::from_secs(60);
const NEGATIVE_CACHE_TTL: Duration = Duration::from_secs(30);

/// Bounded in-memory LRU cache mapping application paths to validated `Arc<gpui::Image>` assets.
/// Freshness checks happen purely in memory (zero UI-thread filesystem syscalls); mtime checks
/// run strictly on the background worker thread when refreshing an expired entry.
#[derive(Debug, Default)]
pub struct IconMemoryCache {
    entries: HashMap<String, CachedIconEntry>,
    lru: VecDeque<String>,
}

#[derive(Debug, Clone)]
struct CachedIconEntry {
    image: Option<Arc<Image>>,
    recorded_at: Instant,
}

impl IconMemoryCache {
    /// Returns true if `app_path` is absent or its positive/negative TTL has expired.
    pub fn needs_load(&mut self, app_path: &str, now: Instant) -> bool {
        let Some(entry) = self.entries.get(app_path) else {
            return true;
        };
        let ttl = if entry.image.is_some() {
            POSITIVE_RECHECK_TTL
        } else {
            NEGATIVE_CACHE_TTL
        };
        if now.saturating_duration_since(entry.recorded_at) >= ttl {
            return true;
        }
        self.touch(app_path);
        false
    }

    /// Reads the currently cached validated `Arc<Image>` without mutating LRU order.
    pub fn peek_image(&self, app_path: &str) -> Option<&Arc<Image>> {
        self.entries.get(app_path)?.image.as_ref()
    }

    /// Different applications can share the same decoded GPUI asset.
    pub fn contains_image(&self, image: &Image) -> bool {
        self.entries.values().any(|entry| {
            entry
                .image
                .as_ref()
                .is_some_and(|cached| cached.id() == image.id())
        })
    }

    /// Inserts or updates a cache entry and returns any evicted `Arc<Image>` assets so callers
    /// can drop their decoded GPUI textures immediately.
    pub fn insert(
        &mut self,
        app_path: String,
        image: Option<Arc<Image>>,
        now: Instant,
    ) -> Vec<Arc<Image>> {
        // GPUI caches decoded images by content. Refreshing an identical
        // PNG must retain the old Arc and its decoded texture.
        if let Some(entry) = self.entries.get_mut(&app_path)
            && entry.image == image
        {
            entry.recorded_at = now;
            self.touch(&app_path);
            return Vec::new();
        }
        let mut evicted = Vec::new();
        if let Some(prev) = self.entries.insert(
            app_path.clone(),
            CachedIconEntry {
                image,
                recorded_at: now,
            },
        ) && let Some(old_img) = prev.image
        {
            evicted.push(old_img);
        }
        self.touch(&app_path);
        while self.entries.len() > MAX_MEMORY_CACHE_ENTRIES {
            if let Some(oldest_key) = self.lru.pop_front()
                && let Some(removed) = self.entries.remove(&oldest_key)
                && let Some(img) = removed.image
            {
                evicted.push(img);
            }
        }
        evicted
    }

    /// Clears all entries and returns every cached `Arc<Image>` for GPUI asset eviction (PRD §4.3).
    pub fn clear(&mut self) -> Vec<Arc<Image>> {
        let images = self
            .entries
            .drain()
            .filter_map(|(_, entry)| entry.image)
            .collect();
        self.lru.clear();
        images
    }

    fn touch(&mut self, key: &str) {
        if let Some(pos) = self.lru.iter().position(|k| k == key) {
            self.lru.remove(pos);
        }
        self.lru.push_back(key.to_string());
    }
}

#[cfg(test)]
mod tests {
    use super::super::codec::encode_rgba32_png;
    use super::*;
    use gpui::ImageFormat;
    #[test]
    fn replacing_one_icon_keeps_assets_shared_by_other_paths() {
        let mut cache = IconMemoryCache::default();
        let now = Instant::now();
        let icon = |channel| {
            Arc::new(Image::from_bytes(
                ImageFormat::Png,
                encode_rgba32_png(2, 2, &[channel; 16]).unwrap(),
            ))
        };
        cache.insert("a".into(), Some(icon(255)), now);
        cache.insert("b".into(), Some(icon(255)), now);
        let old = cache.insert("a".into(), Some(icon(128)), now);
        assert_eq!(old.len(), 1);
        assert!(cache.contains_image(&old[0]));
        let last = cache.insert("b".into(), None, now);
        assert_eq!(last, old);
        assert!(!cache.contains_image(&old[0]));
    }

    #[test]
    fn memory_cache_enforces_lru_eviction_and_negative_ttl() {
        let mut cache = IconMemoryCache::default();
        let t0 = Instant::now();
        cache.insert("neg".into(), None, t0);
        assert!(!cache.needs_load("neg", t0 + Duration::from_secs(5)));
        assert!(cache.needs_load("neg", t0 + NEGATIVE_CACHE_TTL));

        let sample_png = encode_rgba32_png(2, 2, &[255u8; 16]).unwrap();
        let mut total_evicted = 0;
        for i in 0..(MAX_MEMORY_CACHE_ENTRIES + 5) {
            let img = Arc::new(Image::from_bytes(ImageFormat::Png, sample_png.clone()));
            let ev = cache.insert(format!("app-{i}"), Some(img), t0);
            total_evicted += ev.len();
        }
        assert!(total_evicted >= 4);
        assert!(!cache.clear().is_empty());
    }
}
