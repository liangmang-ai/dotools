use super::icons::fallback_icon_tile;
use super::search::{kind_badge, search_subtitle};
use super::{LauncherView, LauncherWindow, single_line};
use crate::labels;
use crate::state::{HOME_GRID_COLS, HOME_RECENT_LIMIT, is_pinnable_item};
use dotools_protocol::{ItemTarget, SearchItem};
use gpui::prelude::FluentBuilder;
use gpui::{
    AnyElement, Context, Image, ImageSource, InteractiveElement, IntoElement, ParentElement, Point,
    StatefulInteractiveElement, Styled, StyledImage, div, img, px, rgb,
};
use std::sync::Arc;
use std::time::Instant;

// Keep rendering and adaptive sizing in lockstep, including rows with subtitles.
const RESULT_HEIGHT: f32 = 40.0;
const RESULT_GAP: f32 = 2.0;
const RESULT_PADDING: f32 = 6.0;

impl LauncherWindow {
    /// Returns true when the launcher is displaying the empty-state home grid.
    /// Uses `committed_text()` so uncommitted IME preedit never splits Home cards from `state.items`.
    pub(super) fn is_home_grid_active(&self, cx: &Context<Self>) -> bool {
        self.state.view == LauncherView::Search
            && self.search_input.read(cx).committed_text().is_empty()
    }

    /// Number of currently visible items in the "最近使用" grid section.
    pub(super) fn visible_recent_count(&self) -> usize {
        self.home_recent.len().min(HOME_RECENT_LIMIT)
    }

    /// Populates `self.state.items` with the exact visible home grid items (`recent` + `pinned`)
    /// while preserving both section and item ID on selection lock.
    pub(super) fn sync_home_grid_items(&mut self) {
        let mut combined = Vec::new();
        let recent_take = self.visible_recent_count();
        combined.extend(self.home_recent.iter().take(recent_take).cloned());
        combined.extend(self.home_pinned.iter().cloned());
        self.state
            .set_results_with_home_split(combined, Some(recent_take));
    }

    /// Computes the direct-child index inside `home-scroll` for the grid row containing `index`.
    pub(super) fn home_scroll_row_for_index(&self, index: usize) -> usize {
        let recent_count = self.visible_recent_count();
        let recent_rows = if recent_count > 0 {
            recent_count.div_ceil(HOME_GRID_COLS)
        } else {
            0
        };
        if recent_count > 0 && index < recent_count {
            1 + (index / HOME_GRID_COLS)
        } else {
            let pinned_offset = index.saturating_sub(recent_count);
            let recent_children = if recent_count > 0 { 1 + recent_rows } else { 0 };
            recent_children + 1 + (pinned_offset / HOME_GRID_COLS)
        }
    }

    /// Scrolls the active list or home grid so the keyboard-selected item stays visible.
    pub(super) fn reveal_selected_item(&self, cx: &Context<Self>) {
        if self.state.items.is_empty() {
            return;
        }
        let sel = self.state.selected_index.min(self.state.items.len() - 1);
        if self.is_home_grid_active(cx) {
            let child_ix = self.home_scroll_row_for_index(sel);
            self.home_scroll.scroll_to_item(child_ix);
        } else {
            self.search_scroll.scroll_to_item(sel);
        }
    }

    pub(super) fn reset_scroll_positions(&self) {
        self.home_scroll.set_offset(Point::default());
        self.search_scroll.set_offset(Point::default());
    }

    /// Evicts any removed `Arc<Image>` assets from GPUI's decoded image cache (PRD §4.3).
    pub(super) fn evict_gpui_icon_assets(images: Vec<Arc<Image>>, cx: &mut Context<Self>) {
        for image in images {
            ImageSource::Image(image).remove_asset(cx);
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
            let mut changed = false;
            let mut evicted = Vec::new();
            for path in to_load {
                if self.pending_icon_paths.get(&path).copied() == Some(load_gen) {
                    self.pending_icon_paths.remove(&path);
                }
                let loaded = loader(&cache_root, std::path::Path::new(&path));
                if loaded.is_some() {
                    changed = true;
                }
                evicted.extend(self.icon_cache.insert(path, loaded, Instant::now()));
            }
            Self::evict_gpui_icon_assets(evicted, cx);
            if changed {
                cx.notify();
            }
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
                let now = Instant::now();
                let mut changed = false;
                let mut evicted = Vec::new();
                for (path, icon) in loaded {
                    if this.pending_icon_paths.get(&path).copied() == Some(load_gen) {
                        this.pending_icon_paths.remove(&path);
                    }
                    if this.view_generation != load_gen {
                        if let Some(img) = icon {
                            evicted.push(img);
                        }
                        continue;
                    }
                    if icon.is_some() {
                        changed = true;
                    }
                    evicted.extend(this.icon_cache.insert(path, icon, now));
                }
                Self::evict_gpui_icon_assets(evicted, cx);
                if changed {
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Toggles pin/unpin for an explicit item off the GPUI UI thread so SQLite busy waits
    /// and Tier-1 index rebuilds never stall keyboard/mouse input.
    /// Always permits unpinning legacy pinned items, while rejecting new pins of dynamic items (#95).
    pub(super) fn toggle_pin_item(&mut self, item: SearchItem, cx: &mut Context<Self>) {
        if !item.pinned && !is_pinnable_item(&item) {
            self.state.status_message = Some("即时结果可按回车复制，无法固定".into());
            cx.notify();
            return;
        }
        if !self.pin_busy_ids.insert(item.id.clone()) {
            return;
        }
        let next_pinned = !item.pinned;
        let item_id = item.id.clone();
        let title = single_line(&item.title);
        let req_gen = self.view_generation;
        let svc = self.service.clone();
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move { svc.set_item_pinned_ui(&item, next_pinned) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.pin_busy_ids.remove(&item_id);
                if this.view_generation != req_gen || this.state.view != LauncherView::Search {
                    return;
                }
                match res {
                    Ok(()) => {
                        this.refresh_search(cx);
                        this.state.actions_panel_open = false;
                        this.state.status_message = Some(if next_pinned {
                            format!("已固定到首页: {title}")
                        } else {
                            format!("已取消固定: {title}")
                        });
                    }
                    Err(e) => {
                        this.state.status_message =
                            Some(format!("固定操作失败: {}", labels::error(&e)));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn cycle_theme_mode(&mut self, cx: &mut Context<Self>) {
        self.theme_mode = self.theme_mode.next();
        self.flush_theme_pref(cx);
        cx.notify();
    }

    /// Serializes and coalesces `theme_mode` SQLite writes so rapid cycling can never commit out
    /// of order; at most one write is in flight and always converges to latest state.
    fn flush_theme_pref(&mut self, cx: &mut Context<Self>) {
        if self.theme_pref_writing {
            return;
        }
        self.theme_pref_writing = true;
        let mode = self.theme_mode;
        let mode_str = mode.as_str();
        let req_gen = self.view_generation;
        let svc = self.service.clone();
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move { svc.set_launcher_theme_mode_ui(mode_str) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.theme_pref_writing = false;
                if this.theme_mode != mode {
                    this.flush_theme_pref(cx);
                } else if let Err(e) = res
                    && this.view_generation == req_gen
                {
                    this.state.status_message =
                        Some(format!("保存主题设置失败: {}", labels::error(&e)));
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Computes adaptive window height based on the active view and visible content.
    /// Capped at 480px so the floating launcher stays compact and fits cleanly on small displays.
    pub(super) fn desired_window_height(&self, query_empty: bool) -> f32 {
        if self.state.view != LauncherView::Search || self.pending_removal.is_some() {
            return 480.0;
        }
        // The previous query is cleared immediately to prevent stale actions.
        // Retain its geometry until the matching results or error arrive.
        if self.queries.pending {
            return self.last_applied_height;
        }
        let chrome: f32 = 58.0
            + if self.nav_menu_open { 40.0 } else { 0.0 }
            + if self.new_shortcut.is_some() {
                34.0
            } else {
                0.0
            }
            + if self.state.actions_panel_open {
                46.0
            } else {
                0.0
            }
            + if self.search_feedback.is_some() {
                26.0
            } else {
                0.0
            };

        if query_empty {
            let recent_count = self.visible_recent_count();
            let pinned_count = self.home_pinned.len();
            if recent_count == 0 && pinned_count == 0 {
                return (chrome + 58.0).clamp(148.0, 480.0);
            }
            let mut body = 16.0;
            if recent_count > 0 {
                let rows = recent_count.div_ceil(HOME_GRID_COLS).max(1) as f32;
                body += 24.0 + rows * 92.0;
            }
            if pinned_count > 0 {
                let rows = pinned_count.div_ceil(HOME_GRID_COLS).max(1) as f32;
                body += 24.0 + rows * 92.0;
            }
            if recent_count > 0 && pinned_count > 0 {
                body += 10.0;
            }
            (chrome + body).clamp(180.0, 480.0)
        } else {
            let rows = self.state.items.len().min(super::MAX_VISIBLE_SEARCH_ITEMS);
            let body = if rows == 0 {
                68.0
            } else {
                2.0 * RESULT_PADDING + rows as f32 * RESULT_HEIGHT + (rows - 1) as f32 * RESULT_GAP
            };
            (chrome + body).clamp(160.0, 480.0)
        }
    }

    fn build_fallback_tile(
        glyph: String,
        color_hex: u32,
        size_px: f32,
        radius_px: f32,
    ) -> AnyElement {
        div()
            .w(px(size_px))
            .h(px(size_px))
            .flex_shrink_0()
            .rounded(px(radius_px))
            .bg(rgb(color_hex))
            .flex()
            .items_center()
            .justify_center()
            .text_color(rgb(0xffffff))
            .text_size(px((size_px * 0.44).max(12.0)))
            .child(glyph)
            .into_any_element()
    }

    /// Renders an already-validated in-memory `Arc<Image>` (with GPUI decode fallback) or tile.
    fn render_item_icon(&self, item: &SearchItem, size_px: f32, radius_px: f32) -> AnyElement {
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

    /// Minimalist top search bar inspired by uTools / ZTools.
    pub(super) fn render_top_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let approval_count = self.approvals.len();
        let is_light = self.theme_mode.is_light(self.window_appearance);
        let safe_badge = self.service.safe_mode().then(|| {
            div()
                .px(px(7.0))
                .py(px(2.0))
                .rounded(px(4.0))
                .bg(rgb(crate::theme::SAFE_MODE))
                .text_xs()
                .text_color(rgb(crate::theme::ON_WARNING))
                .child("SAFE")
        });

        let drag_grip = div()
            .px(px(4.0))
            .py(px(4.0))
            .flex_shrink_0()
            .rounded(px(4.0))
            .text_xs()
            .text_color(rgb(self.theme.secondary))
            .window_control_area(gpui::WindowControlArea::Drag)
            .cursor(gpui::CursorStyle::OpenHand)
            .on_mouse_down(gpui::MouseButton::Left, |_, window, _| {
                window.start_window_move()
            })
            .child("⋮⋮");

        let menu_badge = (approval_count > 0).then(|| {
            div()
                .px(px(5.0))
                .py(px(1.0))
                .rounded(px(8.0))
                .bg(rgb(crate::theme::REJECT))
                .text_size(px(10.0))
                .text_color(rgb(crate::theme::ON_BUTTON))
                .child(approval_count.to_string())
        });

        let menu_btn = div()
            .id("nav-menu-toggle")
            .role(gpui::Role::Button)
            .aria_label("功能菜单与外观设置")
            .debug_selector(|| "nav-menu-toggle".into())
            .flex_shrink_0()
            .flex()
            .items_center()
            .gap(px(5.0))
            .px(px(8.0))
            .py(px(5.0))
            .rounded(px(16.0))
            .cursor_pointer()
            .bg(rgb(if self.nav_menu_open {
                crate::theme::BLUE
            } else if is_light {
                0x111827
            } else {
                crate::theme::BLUE
            }))
            .text_xs()
            .text_color(rgb(crate::theme::ON_BUTTON))
            .on_click(cx.listener(|this, _, _, cx| {
                this.nav_menu_open = !this.nav_menu_open;
                cx.notify();
            }))
            .child("DT")
            .children(menu_badge);

        div()
            .flex()
            .items_center()
            .gap(px(6.0))
            .px(px(12.0))
            .py(px(9.0))
            .border_b_1()
            .border_color(rgb(self.theme.border))
            .child(drag_grip)
            .child(if self.shows_search_input() {
                self.search_input.clone().into_any_element()
            } else {
                div().flex_1().h(px(34.)).into_any_element()
            })
            .children(safe_badge)
            .child(menu_btn)
    }

    /// Compact collapsible navigation & preference strip (hidden on default clean Search home,
    /// opened via top-right `DT` menu button or automatically shown inside sub-views).
    pub(super) fn render_nav_drawer(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let approval_count = self.approvals.len();
        let tab = |id: &'static str, label: String, view: LauncherView, active: bool| {
            div()
                .id(id)
                .role(gpui::Role::Tab)
                .aria_label(label.clone())
                .aria_selected(active)
                .debug_selector(|| id.into())
                .px(px(9.0))
                .py(px(4.0))
                .rounded(px(6.0))
                .text_xs()
                .cursor_pointer()
                .bg(rgb(if active {
                    self.theme.tab
                } else {
                    self.theme.canvas
                }))
                .text_color(rgb(if active {
                    self.theme.accent
                } else {
                    self.theme.secondary
                }))
                .on_click(cx.listener(move |this, _, _window, cx| {
                    this.nav_menu_open = false;
                    this.switch_view(view, cx);
                }))
                .child(label)
        };

        let theme_label = format!("主题: {}", self.theme_mode.label());

        div()
            .id("launcher-tabs")
            .role(gpui::Role::TabList)
            .aria_label("功能页签")
            .flex()
            .flex_shrink_0()
            .items_center()
            .justify_between()
            .gap(px(6.0))
            .px(px(12.0))
            .py(px(6.0))
            .border_b_1()
            .border_color(rgb(self.theme.border))
            .bg(rgb(self.theme.panel))
            .child(
                div()
                    .flex()
                    .items_center()
                    .flex_wrap()
                    .gap(px(4.0))
                    .child(tab(
                        "tab-search",
                        "搜索".into(),
                        LauncherView::Search,
                        self.state.view == LauncherView::Search,
                    ))
                    .child(tab(
                        "tab-clipboard",
                        "剪贴板".into(),
                        LauncherView::Clipboard,
                        self.state.view == LauncherView::Clipboard,
                    ))
                    .child(tab(
                        "tab-reminders",
                        "提醒".into(),
                        LauncherView::Reminders,
                        self.state.view == LauncherView::Reminders,
                    ))
                    .child(tab(
                        "tab-approvals",
                        if approval_count > 0 {
                            format!("审批 ({approval_count})")
                        } else {
                            "审批".into()
                        },
                        LauncherView::Approvals,
                        self.state.view == LauncherView::Approvals,
                    ))
                    .child(tab(
                        "tab-mcp",
                        if self.mcp.guard.read_only {
                            "MCP (只读)".into()
                        } else {
                            "MCP".into()
                        },
                        LauncherView::Mcp,
                        self.state.view == LauncherView::Mcp,
                    ))
                    .child(tab(
                        "tab-shortcut",
                        "快捷指令".into(),
                        LauncherView::QuickShortcutForm,
                        matches!(
                            self.state.view,
                            LauncherView::QuickShortcutForm | LauncherView::Shortcuts
                        ),
                    ))
                    .child(tab(
                        "tab-diag",
                        "诊断".into(),
                        LauncherView::Diagnostics,
                        self.state.view == LauncherView::Diagnostics,
                    )),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .flex_shrink_0()
                    .gap(px(4.0))
                    .child(
                        div()
                            .id("theme-toggle")
                            .role(gpui::Role::Button)
                            .aria_label("切换外观主题")
                            .debug_selector(|| "theme-toggle".into())
                            .px(px(7.0))
                            .py(px(3.0))
                            .rounded(px(5.0))
                            .cursor_pointer()
                            .bg(rgb(self.theme.chip))
                            .text_xs()
                            .text_color(rgb(self.theme.secondary))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.cycle_theme_mode(cx);
                            }))
                            .child(theme_label),
                    ),
            )
    }

    /// Renders either the uTools/ZTools-style empty-state icon grid OR the active search list,
    /// with tracked scroll containers (so keyboard navigation reveals rows) and a fixed Actions
    /// Panel outside the scroll viewport so it is never pushed out of sight.
    pub(super) fn render_search_body_redesigned(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let is_home = self.is_home_grid_active(cx);

        let scroll_content = if is_home {
            let mut scroll = div()
                .id("home-scroll")
                .role(gpui::Role::ListBox)
                .aria_label("启动器首页")
                .debug_selector(|| "home-scroll".into())
                .track_scroll(&self.home_scroll)
                .flex()
                .flex_col()
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .px(px(14.0))
                .py(px(10.0))
                .gap(px(6.0));

            let recent_count = self.visible_recent_count();
            let has_recent = recent_count > 0;
            let has_pinned = !self.home_pinned.is_empty();

            if has_recent {
                scroll = scroll.child(
                    div()
                        .flex_shrink_0()
                        .px(px(4.0))
                        .text_xs()
                        .text_color(rgb(self.theme.secondary))
                        .child("最近使用"),
                );

                // Direct scroll children 1..=recent_rows: each 8-column row is addressable by `scroll_to_item`
                let visible_slice = &self.home_recent[..recent_count];
                for (row_idx, row_items) in visible_slice.chunks(HOME_GRID_COLS).enumerate() {
                    let mut row_el = div().flex().flex_shrink_0().items_start().gap(px(6.0));
                    for (col_idx, item) in row_items.iter().enumerate() {
                        let global_idx = row_idx * HOME_GRID_COLS + col_idx;
                        row_el = row_el.child(self.render_grid_card(
                            item,
                            global_idx,
                            "home-recent-card",
                            cx,
                        ));
                    }
                    scroll = scroll.child(row_el);
                }
            }

            if has_pinned {
                scroll = scroll.child(
                    div()
                        .mt(if has_recent { px(6.0) } else { px(0.0) })
                        .flex()
                        .flex_shrink_0()
                        .items_center()
                        .justify_between()
                        .px(px(4.0))
                        .child(
                            div()
                                .text_xs()
                                .text_color(rgb(self.theme.secondary))
                                .child("已固定"),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(rgb(self.theme.secondary))
                                .child(format!("{}", self.home_pinned.len())),
                        ),
                );

                for (row_idx, row_items) in self.home_pinned.chunks(HOME_GRID_COLS).enumerate() {
                    let mut row_el = div().flex().flex_shrink_0().items_start().gap(px(6.0));
                    for (col_idx, item) in row_items.iter().enumerate() {
                        let pinned_idx = row_idx * HOME_GRID_COLS + col_idx;
                        let global_idx = recent_count + pinned_idx;
                        row_el = row_el.child(self.render_grid_card(
                            item,
                            global_idx,
                            "home-pinned-card",
                            cx,
                        ));
                    }
                    scroll = scroll.child(row_el);
                }
            }

            if !has_recent && !has_pinned {
                let hint = if self.queries.pending {
                    "正在加载首页…"
                } else {
                    "打开过的应用会出现在这里"
                };
                scroll = scroll.child(
                    div()
                        .px(px(8.0))
                        .py(px(14.0))
                        .text_xs()
                        .text_color(rgb(self.theme.secondary))
                        .child(hint),
                );
            }
            scroll.into_any_element()
        } else {
            let mut scroll = div()
                .id("search-scroll")
                .role(gpui::Role::ListBox)
                .aria_label("搜索结果")
                .debug_selector(|| "search-scroll".into())
                .track_scroll(&self.search_scroll)
                .flex()
                .flex_col()
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .px(px(10.0))
                .py(px(RESULT_PADDING))
                .gap(px(RESULT_GAP));

            if self.state.items.is_empty() {
                scroll = scroll.child(
                    div()
                        .p(px(20.0))
                        .text_sm()
                        .text_color(rgb(self.theme.secondary))
                        .child(if self.queries.pending {
                            "正在搜索…"
                        } else {
                            "暂无匹配结果"
                        }),
                );
            } else {
                let visible_total = self.state.items.len().min(super::MAX_VISIBLE_SEARCH_ITEMS);
                for (idx, item) in self
                    .state
                    .items
                    .iter()
                    .take(super::MAX_VISIBLE_SEARCH_ITEMS)
                    .enumerate()
                {
                    let selected = idx == self.state.selected_index;
                    let badge = kind_badge(item.kind);
                    let item_clone = item.clone();
                    let subtitle = single_line(&search_subtitle(item));

                    let mut text_col = div()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_w_0()
                        .overflow_hidden()
                        .gap(px(1.0))
                        .child(
                            div()
                                .truncate()
                                .text_sm()
                                .line_height(px(18.0))
                                .text_color(rgb(if item.stale {
                                    self.theme.secondary
                                } else {
                                    self.theme.primary
                                }))
                                .child(single_line(&item.title)),
                        );
                    if !subtitle.is_empty() {
                        text_col = text_col.child(
                            div()
                                .truncate()
                                .text_xs()
                                .line_height(px(16.0))
                                .text_color(rgb(self.theme.secondary))
                                .child(subtitle.clone()),
                        );
                    }

                    let right_col = div()
                        .flex_shrink_0()
                        .px(px(6.0))
                        .py(px(2.0))
                        .rounded(px(4.0))
                        .bg(rgb(self.theme.chip))
                        .text_xs()
                        .text_color(rgb(if item.stale {
                            self.theme.secondary
                        } else {
                            self.theme.accent
                        }))
                        .child(badge);

                    let row_selector = format!("search-row-{idx}");
                    let hover_bg = rgb(self.theme.card);
                    scroll = scroll.child(
                        div()
                            .id(gpui::SharedString::from(format!(
                                "search-row:{}",
                                item.id.0
                            )))
                            .role(gpui::Role::ListBoxOption)
                            .aria_label(format!(
                                "{}{} · {badge}",
                                if item.pinned { "已固定 " } else { "" },
                                single_line(&item.title)
                            ))
                            .aria_description(subtitle)
                            .aria_selected(selected)
                            .aria_position_in_set(idx + 1)
                            .aria_size_of_set(visible_total)
                            .debug_selector(move || row_selector.clone())
                            .flex()
                            .flex_shrink_0()
                            .items_center()
                            .justify_between()
                            .gap(px(10.0))
                            .px(px(10.0))
                            .h(px(RESULT_HEIGHT))
                            .rounded(px(8.0))
                            .cursor_pointer()
                            .bg(rgb(if selected {
                                self.theme.selected
                            } else {
                                self.theme.canvas
                            }))
                            .hover(move |s| s.bg(hover_bg))
                            .on_mouse_down(
                                gpui::MouseButton::Right,
                                cx.listener(move |this, event: &gpui::MouseDownEvent, _, cx| {
                                    this.open_item_menu(idx, event.position, cx);
                                }),
                            )
                            .on_click(cx.listener(
                                move |this, event: &gpui::ClickEvent, _window, cx| {
                                    if event.click_count() == 1 {
                                        this.activate_item(item_clone.clone(), cx);
                                    }
                                },
                            ))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .flex_1()
                                    .min_w_0()
                                    .gap(px(10.0))
                                    .child(self.render_item_icon(item, 28.0, 7.0))
                                    .child(text_col),
                            )
                            .child(right_col),
                    );
                }
            }
            scroll.into_any_element()
        };

        // Fixed Actions Panel rendered OUTSIDE the scroll viewport so it is always reachable.
        let actions_panel = (self.state.actions_panel_open)
            .then(|| self.state.selected_item().cloned())
            .flatten()
            .filter(|selected| selected.pinned || is_pinnable_item(selected))
            .map(|selected| {
                div()
                    .id(gpui::SharedString::from(format!(
                        "search-actions:{}",
                        selected.id.0
                    )))
                    .debug_selector(|| "search-actions".into())
                    .flex_shrink_0()
                    .mx(px(10.0))
                    .mb(px(6.0))
                    .mt(px(4.0))
                    .p(px(8.0))
                    .rounded(px(8.0))
                    .border_1()
                    .border_color(rgb(crate::theme::FOCUS_BORDER))
                    .bg(rgb(self.theme.panel))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_xs()
                            .text_color(rgb(self.theme.accent))
                            .child(format!("操作面板 · {}", single_line(&selected.title))),
                    )
                    .child(self.item_actions(&selected, false, cx))
            });

        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .child(scroll_content)
            .children(actions_panel)
            .children(self.search_feedback.as_ref().map(|(message, _)| {
                div()
                    .debug_selector(|| "search-feedback".into())
                    .flex_shrink_0()
                    .px(px(14.0))
                    .py(px(4.0))
                    .truncate()
                    .text_xs()
                    .text_color(rgb(self.theme.secondary))
                    .child(single_line(message))
            }))
            .children(self.item_menu.as_ref().map(|(position, item)| {
                gpui::anchored()
                    .position(*position)
                    .snap_to_window_with_margin(px(4.0))
                    .child(
                        div()
                            .debug_selector(|| "item-context-menu".into())
                            .occlude()
                            .p(px(6.0))
                            .rounded(px(8.0))
                            .border_1()
                            .border_color(rgb(self.theme.border))
                            .bg(rgb(self.theme.panel))
                            .shadow_md()
                            .on_mouse_down_out(cx.listener(
                                |this, event: &gpui::MouseDownEvent, _, cx| {
                                    this.item_menu = None;
                                    if event.button == gpui::MouseButton::Left {
                                        cx.stop_propagation();
                                    }
                                    cx.notify();
                                },
                            ))
                            .child(self.item_actions(item, true, cx)),
                    )
            }))
    }

    fn open_item_menu(
        &mut self,
        index: usize,
        position: Point<gpui::Pixels>,
        cx: &mut Context<Self>,
    ) {
        let Some(item) = self.state.items.get(index) else {
            return;
        };
        if self.queries.pending || (!item.pinned && !is_pinnable_item(item)) {
            return;
        }
        self.state.actions_panel_open = false;
        self.state.selected_index = index;
        self.state.locked_item_id = Some(item.id.clone());
        self.state.locked_home_pinned = self
            .is_home_grid_active(cx)
            .then(|| index >= self.visible_recent_count());
        self.item_menu = Some((position, item.clone()));
        cx.notify();
    }

    /// Keyboard actions and the pointer menu use identical targets and rules.
    fn item_actions(
        &self,
        item: &SearchItem,
        vertical: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let pin_label = if item.pinned {
            "取消固定"
        } else {
            "固定到「已固定」"
        };
        let pin_item = item.clone();
        let remove_item = item.clone();
        let action = |name: &'static str, label: &'static str| {
            div()
                .id(gpui::SharedString::from(format!("{name}:{}", item.id.0)))
                .role(gpui::Role::Button)
                .aria_label(label)
                .debug_selector(move || name.into())
                .px(px(8.0))
                .py(px(3.0))
                .rounded(px(5.0))
                .cursor_pointer()
                .text_xs()
                .child(label)
        };
        div()
            .flex()
            .when(vertical, |buttons| buttons.flex_col())
            .flex_shrink_0()
            .gap(px(6.0))
            .child(
                action("act-pin", pin_label)
                    .bg(rgb(crate::theme::BLUE))
                    .text_color(rgb(crate::theme::ON_BUTTON))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.item_menu = None;
                        this.toggle_pin_item(pin_item.clone(), cx);
                        cx.notify();
                    })),
            )
            .child(
                action("act-rm-hist", "移出最近使用")
                    .bg(rgb(crate::theme::DANGER_BUTTON))
                    .text_color(rgb(crate::theme::DANGER_TEXT))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.item_menu = None;
                        this.remove_history_item(remove_item.clone(), cx);
                        cx.notify();
                    })),
            )
    }

    /// Start one timer per distinct search message, not per frame or icon refresh.
    pub(super) fn update_search_feedback(&mut self, cx: &mut Context<Self>) {
        let Some(message) = self
            .state
            .status_message
            .as_ref()
            .filter(|_| self.is_visible() && self.state.view == LauncherView::Search)
        else {
            self.search_feedback = None;
            return;
        };
        if self
            .search_feedback
            .as_ref()
            .is_some_and(|(shown, _)| shown == message)
        {
            return;
        }
        let timer = cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_secs(4))
                .await;
            let _ = this.update(cx, |this, cx| {
                if let Some((shown, _)) = this.search_feedback.take()
                    && this.state.status_message.as_ref() == Some(&shown)
                {
                    this.state.status_message = None;
                    cx.notify();
                }
            });
        });
        self.search_feedback = Some((message.clone(), timer));
    }

    fn render_grid_card(
        &self,
        item: &SearchItem,
        global_idx: usize,
        card_prefix: &'static str,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let selected = global_idx == self.state.selected_index;
        let item_activate = item.clone();
        let card_selector = format!("{card_prefix}-{global_idx}");

        let hover_bg = rgb(self.theme.card);
        div()
            .id(gpui::SharedString::from(format!(
                "{card_prefix}:{}",
                item.id.0
            )))
            .role(gpui::Role::ListBoxOption)
            .aria_label(single_line(&item.title))
            .aria_selected(selected)
            .debug_selector(move || card_selector.clone())
            .w(px(80.0))
            .h(px(86.0))
            .flex_shrink_0()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(6.0))
            .p(px(5.0))
            .rounded(px(10.0))
            .cursor_pointer()
            .bg(rgb(if selected {
                self.theme.selected
            } else {
                self.theme.canvas
            }))
            .hover(move |s| s.bg(hover_bg))
            .on_mouse_down(
                gpui::MouseButton::Right,
                cx.listener(move |this, event: &gpui::MouseDownEvent, _, cx| {
                    this.open_item_menu(global_idx, event.position, cx);
                }),
            )
            .on_click(
                cx.listener(move |this, event: &gpui::ClickEvent, _window, cx| {
                    if event.click_count() == 1 {
                        this.activate_item(item_activate.clone(), cx);
                    }
                }),
            )
            .child(self.render_item_icon(item, 40.0, 10.0))
            .child(
                div()
                    .max_w(px(72.0))
                    .truncate()
                    .text_size(px(11.0))
                    .text_color(rgb(if item.stale {
                        self.theme.secondary
                    } else {
                        self.theme.primary
                    }))
                    .child(single_line(&item.title)),
            )
    }
}
