//! Background icon loading and rendering for home cards and search results.
use super::LauncherWindow;
use super::icons::{fallback_glyph_color, fallback_icon_tile};
use dotools_protocol::{ItemTarget, SearchItem};
use gpui::{
    AnyElement, Context, Image, ImageSource, IntoElement, ParentElement, Styled, StyledImage, div,
    img, px, rgb,
};
use std::sync::Arc;
use std::time::Instant;

impl LauncherWindow {
    /// Evicts any removed `Arc<Image>` assets from GPUI's decoded image cache (PRD §4.3).
    pub(super) fn evict_gpui_icon_assets(images: Vec<Arc<Image>>, cx: &mut Context<Self>) {
        for image in images {
            ImageSource::Image(image).remove_asset(cx);
        }
    }

    fn apply_loaded_icons(
        &mut self,
        load_gen: u64,
        icons: impl IntoIterator<Item = (String, Option<Arc<Image>>)>,
        cx: &mut Context<Self>,
    ) {
        let now = Instant::now();
        let mut changed = false;
        let mut evicted = Vec::new();
        for (path, icon) in icons {
            if self.pending_icon_paths.get(&path).copied() == Some(load_gen) {
                self.pending_icon_paths.remove(&path);
            }
            // Discard stale worker results without invalidating the active
            // view's decoded asset if the two happen to have the same bytes.
            if self.view_generation != load_gen {
                continue;
            }
            changed |= self.icon_cache.peek_image(&path).map(|img| img.id())
                != icon.as_ref().map(|img| img.id());
            evicted.extend(self.icon_cache.insert(path, icon, now));
        }
        evicted.retain(|img| !self.icon_cache.contains_image(img));
        Self::evict_gpui_icon_assets(evicted, cx);
        if changed {
            cx.notify();
        }
    }

    /// Enqueues off-UI-thread icon extraction ONLY for currently visible items (`state.items`),
    /// performing zero synchronous filesystem metadata calls on the GPUI UI thread.
    pub(super) fn schedule_icon_loads_for_visible_items(&mut self, cx: &mut Context<Self>) {
        let now = Instant::now();
        let load_gen = self.view_generation;
        let mut to_load: Vec<String> = Vec::new();
        for item in &self.state.items {
            if let ItemTarget::Application { path, .. } = &item.target
                && !path.is_empty()
                && self.icon_cache.needs_load(path, now)
                && self.pending_icon_paths.get(path).copied() != Some(load_gen)
            {
                self.pending_icon_paths.insert(path.clone(), load_gen);
                to_load.push(path.clone());
            }
        }
        if to_load.is_empty() {
            return;
        }

        #[cfg(test)]
        if let Some(loader) = self.test_icon_loader.clone() {
            let cache_root = self.service.cache_dir_ui();
            let loaded = to_load.into_iter().map(|path| {
                let icon = loader(&cache_root, std::path::Path::new(&path));
                (path, icon)
            });
            self.apply_loaded_icons(load_gen, loaded, cx);
            return;
        }

        let cache_root = self.service.cache_dir_ui();
        #[cfg(target_os = "macos")]
        let cache_dir_fd = self.icon_cache_fd.clone();
        cx.spawn(async move |this, cx| {
            let loaded: Vec<(String, Option<Arc<Image>>)> = cx
                .background_executor()
                .spawn(async move {
                    to_load
                        .into_iter()
                        .map(|p| {
                            #[cfg(target_os = "macos")]
                            let icon = super::icons::extract_app_icon_image_macos_fd(
                                cache_dir_fd.as_deref(),
                                &cache_root,
                                std::path::Path::new(&p),
                            );
                            #[cfg(not(target_os = "macos"))]
                            let icon = super::icons::extract_app_icon_image(
                                &cache_root,
                                std::path::Path::new(&p),
                            );
                            (p, icon)
                        })
                        .collect()
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.apply_loaded_icons(load_gen, loaded, cx);
            });
        })
        .detach();
    }

    fn build_fallback_tile(
        glyph: String,
        color_hex: u32,
        size_px: f32,
        radius_px: f32,
    ) -> AnyElement {
        // macOS app artwork includes transparent margins. Match the visible
        // size while keeping the outer box stable as native icons load.
        let scale = if cfg!(target_os = "macos") { 0.82 } else { 1.0 };
        div()
            .size(px(size_px))
            .flex_shrink_0()
            .flex()
            .items_center()
            .justify_center()
            .child(
                div()
                    .size(px((size_px * scale).round()))
                    .rounded(px(radius_px * scale))
                    .bg(rgb(color_hex))
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_color(rgb(fallback_glyph_color(color_hex)))
                    .text_size(px((size_px * 0.42).max(12.0)))
                    .child(glyph),
            )
            .into_any_element()
    }

    /// Renders an already-validated in-memory `Arc<Image>` (with GPUI decode fallback) or tile.
    pub(super) fn render_item_icon(
        &self,
        item: &SearchItem,
        size_px: f32,
        radius_px: f32,
    ) -> AnyElement {
        let (glyph, color_hex) = fallback_icon_tile(item);
        if let ItemTarget::Application { path, .. } = &item.target
            && let Some(image) = self.icon_cache.peek_image(path)
        {
            let fb_glyph = glyph.clone();
            return div()
                .w(px(size_px))
                .h(px(size_px))
                .flex_shrink_0()
                .flex()
                .items_center()
                .justify_center()
                .child(
                    img(image.clone())
                        .w(px(size_px))
                        .h(px(size_px))
                        .rounded(px(radius_px))
                        .with_fallback(move || {
                            Self::build_fallback_tile(
                                fb_glyph.clone(),
                                color_hex,
                                size_px,
                                radius_px,
                            )
                        }),
                )
                .into_any_element();
        }
        Self::build_fallback_tile(glyph, color_hex, size_px, radius_px)
    }
}
