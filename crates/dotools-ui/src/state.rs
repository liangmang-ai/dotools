use dotools_protocol::{
    CURRENT_API_VERSION, CURRENT_SCHEMA_VERSION, DomainError, DomainResult, ErrorCode, ItemId,
    SearchItem, parse_strict_plugin_bytes,
};
use std::ops::Range;
use std::time::{Duration, Instant};
use unicode_segmentation::UnicodeSegmentation;

/// Active top-level view inside the DoTools floating launcher.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum LauncherView {
    #[default]
    Search,
    Clipboard,
    Reminders,
    Approvals,
    Mcp,
    Diagnostics,
    QuickShortcutForm,
    Shortcuts,
}

/// 3-tier UI resource lifecycle (PRD §4.3):
/// Visible -> ShortHidden (< 30s) -> LongHidden (>= 30s, trims cached lists/thumbnails).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LifecycleTier {
    Visible,
    ShortHidden { hidden_since: Instant },
    LongHidden,
}

impl LifecycleTier {
    pub const LONG_HIDE_THRESHOLD: Duration = Duration::from_secs(30);

    pub fn transition_on_hide(now: Instant) -> Self {
        Self::ShortHidden { hidden_since: now }
    }

    pub fn tick(&mut self, now: Instant) -> bool {
        if let Self::ShortHidden { hidden_since } = *self
            && now.saturating_duration_since(hidden_since) >= Self::LONG_HIDE_THRESHOLD
        {
            *self = Self::LongHidden;
            return true;
        }
        false
    }
}

/// Result of pressing `Esc` following PRD §3.2 layered dismiss semantics.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EscOutcome {
    Consumed,
    HideWindow,
}

/// Result of pressing `Enter` respecting IME composition lock (PRD §3.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EnterOutcome {
    IgnoredWhileComposing,
    ActivateSelected,
    SubmitForm,
}

/// UTF-8 / UTF-16 text buffer with full IME preedit (`marked_range`) support.
/// Designed so both GPUI `EntityInputHandler` and headless unit tests share identical logic.
#[derive(Debug, Clone, Default)]
pub struct ImeBuffer {
    text: String,
    /// Selected byte range in `text` (cursor when start == end).
    selected_range: Range<usize>,
    reversed: bool,
    /// Active IME composition byte range in `text` (preedit underlined text).
    marked_range: Option<Range<usize>>,
}

impl ImeBuffer {
    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn is_composing(&self) -> bool {
        self.marked_range.is_some()
    }

    pub fn selected_range_utf8(&self) -> Range<usize> {
        self.selected_range.clone()
    }

    pub fn selection_reversed(&self) -> bool {
        self.reversed && !self.selected_range.is_empty()
    }

    pub fn caret(&self) -> usize {
        if self.selection_reversed() {
            self.selected_range.start
        } else {
            self.selected_range.end
        }
    }

    pub fn move_to(&mut self, offset: usize, extend: bool) {
        let offset = self.clamp_char_boundary(offset);
        let anchor = if !extend {
            offset
        } else if self.selection_reversed() {
            self.selected_range.end
        } else {
            self.selected_range.start
        };
        self.reversed = offset < anchor;
        self.selected_range = offset.min(anchor)..offset.max(anchor);
    }

    pub fn move_horizontal(&mut self, right: bool, extend: bool) {
        let next = if !extend && !self.selected_range.is_empty() {
            if right {
                self.selected_range.end
            } else {
                self.selected_range.start
            }
        } else if right {
            let caret = self.caret();
            caret
                + self.text[caret..]
                    .graphemes(true)
                    .next()
                    .map_or(0, str::len)
        } else {
            self.prev_char_boundary(self.caret())
        };
        self.move_to(next, extend);
    }

    pub fn delete_forward(&mut self) {
        if self.selected_range.is_empty() {
            self.move_horizontal(true, true);
        }
        self.replace_text_in_utf16_range(None, "");
    }

    pub fn marked_range_utf8(&self) -> Option<Range<usize>> {
        self.marked_range.clone()
    }

    pub fn clear(&mut self) {
        self.text.clear();
        self.selected_range = 0..0;
        self.marked_range = None;
    }

    pub fn set_text(&mut self, value: impl Into<String>) {
        self.text = value.into();
        let len = self.text.len();
        self.selected_range = len..len;
        self.marked_range = None;
    }

    pub fn unmark_text(&mut self) {
        self.marked_range = None;
    }

    pub fn offset_to_utf16(&self, offset: usize) -> usize {
        let clamped = self.clamp_char_boundary(offset);
        self.text[..clamped].encode_utf16().count()
    }

    pub fn offset_from_utf16(&self, utf16_offset: usize) -> usize {
        let mut units = 0usize;
        for (byte_idx, ch) in self.text.char_indices() {
            if units >= utf16_offset {
                return byte_idx;
            }
            units += ch.len_utf16();
        }
        self.text.len()
    }

    pub fn range_to_utf16(&self, range: &Range<usize>) -> Range<usize> {
        self.offset_to_utf16(range.start)..self.offset_to_utf16(range.end)
    }

    pub fn range_from_utf16(&self, range: &Range<usize>) -> Range<usize> {
        self.offset_from_utf16(range.start)..self.offset_from_utf16(range.end)
    }

    pub fn selected_range_utf16(&self) -> Range<usize> {
        self.range_to_utf16(&self.selected_range)
    }

    pub fn marked_range_utf16(&self) -> Option<Range<usize>> {
        self.marked_range.as_ref().map(|r| self.range_to_utf16(r))
    }

    pub fn text_length_utf16(&self) -> usize {
        self.text.encode_utf16().count()
    }

    pub fn text_for_utf16_range(&self, range_utf16: Range<usize>) -> (String, Range<usize>) {
        let r = self.range_from_utf16(&range_utf16);
        let adjusted = self.range_to_utf16(&r);
        (self.text[r].to_string(), adjusted)
    }

    /// Commits text into `range_utf16` (or active marked_range / selected_range) and clears composition.
    pub fn replace_text_in_utf16_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
    ) {
        let range = range_utf16
            .as_ref()
            .map(|r| self.range_from_utf16(r))
            .or_else(|| self.marked_range.clone())
            .unwrap_or_else(|| self.selected_range.clone());

        self.text.replace_range(range.clone(), new_text);
        let cursor = range.start + new_text.len();
        self.selected_range = cursor..cursor;
        self.marked_range = None;
    }

    /// Updates IME preedit text and marks it as active composition (`marked_range`).
    pub fn replace_and_mark_text_in_utf16_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
        new_selected_range_utf16: Option<Range<usize>>,
    ) {
        let range = range_utf16
            .as_ref()
            .map(|r| self.range_from_utf16(r))
            .or_else(|| self.marked_range.clone())
            .unwrap_or_else(|| self.selected_range.clone());

        self.text.replace_range(range.clone(), new_text);
        let marked_end = range.start + new_text.len();
        if new_text.is_empty() {
            self.marked_range = None;
        } else {
            self.marked_range = Some(range.start..marked_end);
        }

        self.reversed = false;
        if let Some(rel_sel) = new_selected_range_utf16 {
            let base_utf16 = self.offset_to_utf16(range.start);
            let abs_sel = (base_utf16 + rel_sel.start)..(base_utf16 + rel_sel.end);
            self.selected_range = self.range_from_utf16(&abs_sel);
        } else {
            self.selected_range = marked_end..marked_end;
        }
    }

    pub fn set_selected_utf16_range(&mut self, range_utf16: Range<usize>) {
        self.reversed = false;
        self.selected_range = self.range_from_utf16(&range_utf16);
    }

    pub fn backspace(&mut self) {
        if self.selected_range.start != self.selected_range.end {
            let r = self.selected_range.clone();
            self.text.replace_range(r.clone(), "");
            self.selected_range = r.start..r.start;
            self.marked_range = None;
            return;
        }
        if self.selected_range.start == 0 {
            return;
        }
        let prev = self.prev_char_boundary(self.selected_range.start);
        self.text.replace_range(prev..self.selected_range.start, "");
        self.selected_range = prev..prev;
        if let Some(ref mut mr) = self.marked_range {
            if prev <= mr.start {
                self.marked_range = None;
            } else {
                mr.end = mr.end.min(self.text.len());
                if mr.start >= mr.end {
                    self.marked_range = None;
                }
            }
        }
    }

    fn clamp_char_boundary(&self, mut offset: usize) -> usize {
        offset = offset.min(self.text.len());
        while offset > 0 && !self.text.is_char_boundary(offset) {
            offset -= 1;
        }
        offset
    }

    fn prev_char_boundary(&self, offset: usize) -> usize {
        self.text[..offset]
            .grapheme_indices(true)
            .next_back()
            .map_or(0, |(index, _)| index)
    }
}

/// Form state for creating a quick HTTPS shortcut directly from the native UI.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ShortcutFormState {
    pub name: String,
    pub keyword: String,
    pub url: String,
    pub active_field: usize,
}

impl ShortcutFormState {
    pub fn build_manifest_json(&self) -> DomainResult<String> {
        let name = self.name.trim();
        let keyword = self.keyword.trim().to_lowercase();
        let url = self.url.trim();
        if name.is_empty() || keyword.is_empty() || url.is_empty() {
            return Err(DomainError::new(
                ErrorCode::ValidationFailed,
                "name, keyword, and url are all required",
            ));
        }
        if !url.starts_with("https://") {
            return Err(DomainError::new(
                ErrorCode::PermissionDenied,
                "quick shortcuts only allow https:// URLs",
            ));
        }
        // Keep the complete normalized keyword in the digest, including CJK,
        // punctuation and anything beyond the readable prefix. IDs are capped at 64 bytes.
        let slug: String = keyword
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '-')
            .take(38)
            .collect();
        let slug = if slug.is_empty() { "kw" } else { &slug };
        let hash = dotools_protocol::sha256_hex(keyword.as_bytes());
        let id = format!("shortcut-{slug}-{}", &hash[..16]);
        let manifest = serde_json::json!({
            "schema_version": CURRENT_SCHEMA_VERSION,
            "api_version": CURRENT_API_VERSION,
            "id": id,
            "name": name,
            "version": "1.0.0",
            "kind": "shortcut",
            "runtime": "declarative",
            "triggers": [{ "type": "keyword", "keywords": [keyword] }],
            "permissions": [{ "kind": "open_url", "schemes": ["https"] }],
            "action": { "type": "open_url", "url": url }
        })
        .to_string();
        let _ = parse_strict_plugin_bytes(manifest.as_bytes())?;
        Ok(manifest)
    }
}

/// Core launcher UI state machine tested independently of GPU window creation.
#[derive(Debug, Clone)]
pub struct LauncherState {
    pub view: LauncherView,
    pub ime: ImeBuffer,
    pub items: Vec<SearchItem>,
    pub selected_index: usize,
    /// Anti-jump selection lock: once user moves cursor, async batch merges keep this item selected.
    pub locked_item_id: Option<ItemId>,
    pub actions_panel_open: bool,
    pub lifecycle: LifecycleTier,
    pub status_message: Option<String>,
    pub shortcut_form: ShortcutFormState,
}

impl Default for LauncherState {
    fn default() -> Self {
        Self {
            view: LauncherView::Search,
            ime: ImeBuffer::default(),
            items: Vec::new(),
            selected_index: 0,
            locked_item_id: None,
            actions_panel_open: false,
            lifecycle: LifecycleTier::Visible,
            status_message: None,
            shortcut_form: ShortcutFormState::default(),
        }
    }
}

impl LauncherState {
    /// Applies a new batch of search results while respecting anti-jump selection lock (PRD §7.3).
    pub fn set_results(&mut self, items: Vec<SearchItem>) {
        self.items = items;
        if let Some(ref locked_id) = self.locked_item_id
            && let Some(pos) = self.items.iter().position(|it| &it.id == locked_id)
        {
            self.selected_index = pos;
            return;
        }
        if self.items.is_empty() {
            self.selected_index = 0;
            self.locked_item_id = None;
        } else {
            self.selected_index = self.selected_index.min(self.items.len() - 1);
        }
    }

    pub fn move_selection(&mut self, delta: isize) {
        if self.ime.is_composing() || self.items.is_empty() {
            return;
        }
        let len = self.items.len() as isize;
        let next = (self.selected_index as isize + delta).rem_euclid(len) as usize;
        self.selected_index = next;
        self.locked_item_id = Some(self.items[next].id.clone());
    }

    pub fn quick_select(&mut self, one_based: usize) -> Option<&SearchItem> {
        if self.ime.is_composing() || one_based == 0 {
            return None;
        }
        let idx = one_based - 1;
        if idx < self.items.len() {
            self.selected_index = idx;
            self.locked_item_id = Some(self.items[idx].id.clone());
            self.items.get(idx)
        } else {
            None
        }
    }

    pub fn selected_item(&self) -> Option<&SearchItem> {
        self.items.get(self.selected_index)
    }

    pub fn handle_enter(&self) -> EnterOutcome {
        if self.ime.is_composing() {
            return EnterOutcome::IgnoredWhileComposing;
        }
        match self.view {
            LauncherView::QuickShortcutForm => EnterOutcome::SubmitForm,
            _ => EnterOutcome::ActivateSelected,
        }
    }

    /// 5-layer Esc dismiss behavior (PRD §3.2).
    pub fn handle_esc(&mut self) -> EscOutcome {
        if self.ime.is_composing() {
            self.ime.unmark_text();
            return EscOutcome::Consumed;
        }
        if self.actions_panel_open {
            self.actions_panel_open = false;
            return EscOutcome::Consumed;
        }
        if self.view != LauncherView::Search {
            self.view = LauncherView::Search;
            return EscOutcome::Consumed;
        }
        if !self.ime.text().is_empty() {
            self.ime.clear();
            self.locked_item_id = None;
            self.selected_index = 0;
            return EscOutcome::Consumed;
        }
        EscOutcome::HideWindow
    }

    pub fn toggle_actions_panel(&mut self) {
        if !self.ime.is_composing() && self.view == LauncherView::Search && !self.items.is_empty() {
            self.actions_panel_open = !self.actions_panel_open;
        }
    }

    pub fn on_query_changed(&mut self) {
        self.locked_item_id = None;
        self.selected_index = 0;
        self.actions_panel_open = false;
    }

    pub fn on_hide(&mut self, now: Instant) {
        self.lifecycle = LifecycleTier::transition_on_hide(now);
        self.actions_panel_open = false;
    }

    pub fn on_show(&mut self) {
        self.lifecycle = LifecycleTier::Visible;
    }

    pub fn tick_lifecycle(&mut self, now: Instant) -> bool {
        if self.lifecycle.tick(now) {
            // Long-hide memory trim: drop cached UI lists while keeping Tier-1 hot index
            self.items.clear();
            self.selected_index = 0;
            self.locked_item_id = None;
            return true;
        }
        false
    }
}
