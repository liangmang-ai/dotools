use crate::state::ImeBuffer;
use gpui::{
    App, Bounds, ClipboardItem, Context, CursorStyle, ElementInputHandler, Entity,
    EntityInputHandler, EventEmitter, FocusHandle, Focusable, InteractiveElement, IntoElement,
    KeyDownEvent, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, ParentElement, Pixels,
    Point, Render, ShapedLine, StatefulInteractiveElement, Styled, TextAlign, TextRun,
    UTF16Selection, Window, canvas, div, fill, point, px, rgb, size,
};
use std::ops::Range;

/// Emitted asynchronously by `SearchInputView` whenever committed text changes.
/// Using GPUI `EventEmitter` completely avoids synchronous parent-child double-lease reentrancy.
#[derive(Debug, Clone)]
pub struct InputChanged(pub String);

/// Native GPUI 0.3 text input with full `EntityInputHandler` support for CJK IME (PRD §3.2).
pub struct SearchInputView {
    pub buffer: ImeBuffer,
    focus_handle: FocusHandle,
    pub(crate) accessible_label: &'static str,
    pub(crate) accessible_role: gpui::Role,
    pub(crate) placeholder: String,
    pub(crate) selector: String,
    last_bounds: Bounds<Pixels>,
    last_layout: Option<ShapedLine>,
    scroll_x: Pixels,
    dragging: bool,
    before_composition: Option<String>,
    theme_mode: crate::theme::LauncherThemeMode,
}

impl EventEmitter<InputChanged> for SearchInputView {}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum PasteKind {
    Text,
    File,
    Image,
    Multiple,
}
impl EventEmitter<PasteKind> for SearchInputView {}
pub(crate) struct PastedPath(pub String);
impl EventEmitter<PastedPath> for SearchInputView {}

impl SearchInputView {
    pub fn new(placeholder: impl Into<String>, cx: &mut Context<Self>) -> Self {
        Self {
            buffer: ImeBuffer::default(),
            focus_handle: cx.focus_handle().tab_stop(true),
            accessible_label: crate::messages::search(),
            accessible_role: gpui::Role::SearchInput,
            placeholder: placeholder.into(),
            selector: "launcher-input".into(),
            last_bounds: Bounds::default(),
            last_layout: None,
            scroll_x: px(0.),
            dragging: false,
            before_composition: None,
            theme_mode: crate::theme::LauncherThemeMode::System,
        }
    }

    pub fn theme_mode(&self) -> crate::theme::LauncherThemeMode {
        self.theme_mode
    }

    pub fn set_theme_mode(&mut self, mode: crate::theme::LauncherThemeMode) {
        self.theme_mode = mode;
    }

    pub fn text(&self) -> &str {
        self.buffer.text()
    }

    /// Returns the last committed text, ignoring uncommitted IME preedit characters while
    /// composition is active so background refreshes never search preedit text.
    pub fn committed_text(&self) -> &str {
        if self.buffer.is_composing() {
            self.before_composition.as_deref().unwrap_or("")
        } else {
            self.buffer.text()
        }
    }

    pub fn is_composing(&self) -> bool {
        self.buffer.is_composing()
    }

    /// A real window deactivation can end preedit without a final IME callback.
    /// Roll back silently so a late unmark cannot publish uncommitted text.
    pub(crate) fn cancel_composition(&mut self, cx: &mut Context<Self>) {
        if self.is_composing() {
            let committed = self.before_composition.take().unwrap_or_default();
            self.restore_draft(committed, cx);
        }
    }

    pub fn unmark(&mut self, cx: &mut Context<Self>) {
        let was_marked = self.buffer.is_composing();
        self.buffer.unmark_text();
        // Some IMEs end composition without a final replace_text callback.
        let changed = self
            .before_composition
            .take()
            .map_or(was_marked, |previous| previous != self.text());
        if changed {
            cx.emit(InputChanged(self.text().to_owned()));
        }
        cx.notify();
    }

    pub(crate) fn restore_draft(&mut self, draft: String, cx: &mut Context<Self>) {
        self.before_composition = None;
        self.buffer.set_text(draft);
        cx.notify();
    }

    /// Clears buffer and returns the new empty string without synchronously re-entering parent.
    pub fn clear_direct(&mut self, cx: &mut Context<Self>) -> String {
        self.before_composition = None;
        self.buffer.clear();
        cx.notify();
        String::new()
    }
}

impl Focusable for SearchInputView {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl EntityInputHandler for SearchInputView {
    fn text_for_range(
        &mut self,
        range_utf16: Range<usize>,
        adjusted_range: &mut Option<Range<usize>>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<String> {
        let (text, adjusted) = self.buffer.text_for_utf16_range(range_utf16);
        *adjusted_range = Some(adjusted);
        Some(text)
    }

    fn selected_text_range(
        &mut self,
        _ignore_disabled_input: bool,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        Some(UTF16Selection {
            range: self.buffer.selected_range_utf16(),
            reversed: self.buffer.selection_reversed(),
        })
    }

    fn marked_text_range(
        &self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Range<usize>> {
        self.buffer.marked_range_utf16()
    }

    fn unmark_text(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        self.unmark(cx);
    }

    fn replace_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        text: &str,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.before_composition = None;
        self.buffer
            .replace_text_in_utf16_range(range_utf16, &text.replace(['\n', '\r'], " "));
        let current = self.buffer.text().to_string();
        cx.emit(InputChanged(current));
        cx.notify();
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
        new_selected_range_utf16: Option<Range<usize>>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.buffer.is_composing() {
            self.before_composition = Some(self.text().to_owned());
        }
        self.buffer.replace_and_mark_text_in_utf16_range(
            range_utf16,
            &new_text.replace(['\n', '\r'], " "),
            new_selected_range_utf16,
        );
        if self.buffer.is_composing() {
            cx.notify();
        } else {
            self.unmark(cx);
        }
    }

    fn bounds_for_range(
        &mut self,
        range_utf16: Range<usize>,
        element_bounds: Bounds<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let line = self.last_layout.as_ref()?;
        if !self.text().is_empty() && line.text.as_ref() != self.text() {
            return None;
        }
        let range = self.buffer.range_from_utf16(&range_utf16);
        let x = |offset| element_bounds.left() + line.x_for_index(offset) - self.scroll_x;
        let start = x(range.start);
        Some(Bounds::new(
            point(start, element_bounds.top()),
            size(
                (x(range.end) - start).max(px(1.)),
                element_bounds.size.height,
            ),
        ))
    }

    fn character_index_for_point(
        &mut self,
        point: Point<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        self.offset_at(point)
            .map(|idx| self.buffer.offset_to_utf16(idx))
    }

    fn set_selected_text_range(
        &mut self,
        range_utf16: Range<usize>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.buffer.set_selected_utf16_range(range_utf16);
        cx.notify();
    }

    fn text_length_utf16(
        &mut self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        Some(self.buffer.text_length_utf16())
    }
}

impl SearchInputView {
    fn on_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_composing() {
            return;
        }
        let key = event.keystroke.key.as_str();
        let mods = event.keystroke.modifiers;
        // Let bare Left/Right arrows propagate to the launcher when the input is empty
        // so 4-way keyboard navigation works across the empty-state Home icon grid.
        if self.text().is_empty()
            && matches!(key, "left" | "right")
            && !mods.shift
            && !mods.platform
            && !mods.control
            && !mods.alt
        {
            return;
        }
        let command = (mods.platform || mods.control) && !mods.alt;
        match key {
            "home" => self.buffer.move_to(0, mods.shift),
            "end" => self.buffer.move_to(self.text().len(), mods.shift),
            "left" if mods.platform => self.buffer.move_to(0, mods.shift),
            "right" if mods.platform => self.buffer.move_to(self.text().len(), mods.shift),
            "left" | "right" => self.buffer.move_horizontal(key == "right", mods.shift),
            "backspace" => {
                self.buffer.backspace();
                cx.emit(InputChanged(self.text().to_owned()));
            }
            "delete" => {
                self.buffer.delete_forward();
                cx.emit(InputChanged(self.text().to_owned()));
            }
            "a" if command => {
                self.buffer.move_to(0, false);
                self.buffer.move_to(self.text().len(), true);
            }
            "c" | "x" if command => {
                let range = self.buffer.selected_range_utf8();
                if !range.is_empty() {
                    cx.write_to_clipboard(ClipboardItem::new_string(self.text()[range].to_owned()));
                    if key == "x" {
                        self.replace_text_in_range(None, "", window, cx);
                    }
                }
            }
            "v" if command => {
                if let Some(item) = cx.read_from_clipboard() {
                    // ClipboardItem::text concatenates file names. Never turn
                    // multiple file entries into a single command or query.
                    let mut paths = item
                        .entries()
                        .iter()
                        .filter_map(|entry| match entry {
                            gpui::ClipboardEntry::ExternalPaths(paths) => Some(paths.paths()),
                            _ => None,
                        })
                        .flatten();
                    if let Some(path) = paths.next() {
                        if paths.next().is_none()
                            && let Some(text) = path.to_str()
                        {
                            cx.emit(PastedPath(text.to_owned()));
                        } else {
                            cx.emit(PasteKind::Multiple);
                        }
                    } else if let Some(text) = item.text() {
                        self.replace_text_in_range(None, &text, window, cx);
                        cx.emit(PasteKind::Text);
                    } else if item
                        .entries()
                        .iter()
                        .any(|entry| matches!(entry, gpui::ClipboardEntry::Image(_)))
                    {
                        cx.emit(PasteKind::Image);
                    }
                }
            }
            _ => return,
        }
        cx.stop_propagation();
        if matches!(key, "delete" | "backspace" | "v" | "x") {
            window.notify_text_input_changed(&self.focus_handle);
        } else {
            window.notify_text_selection_changed(&self.focus_handle);
        }
        cx.notify();
    }

    fn offset_at(&self, point: Point<Pixels>) -> Option<usize> {
        if self.text().is_empty() || point.x <= self.last_bounds.left() && self.scroll_x == px(0.) {
            return Some(0);
        }
        let line = self.last_layout.as_ref()?;
        if line.text.as_ref() != self.text() {
            return None;
        }
        Some(line.closest_index_for_x(point.x - self.last_bounds.left() + self.scroll_x))
    }

    fn on_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        window.focus(&self.focus_handle, cx);
        if !self.is_composing()
            && let Some(offset) = self.offset_at(event.position)
        {
            self.dragging = true;
            self.buffer.move_to(offset, event.modifiers.shift);
            window.notify_text_selection_changed(&self.focus_handle);
            cx.notify();
        }
    }

    fn on_mouse_move(
        &mut self,
        event: &MouseMoveEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.dragging
            && event.pressed_button == Some(MouseButton::Left)
            && let Some(offset) = self.offset_at(event.position)
        {
            self.buffer.move_to(offset, true);
            window.notify_text_selection_changed(&self.focus_handle);
            cx.notify();
        }
    }

    fn on_mouse_up(&mut self, _: &MouseUpEvent, _: &mut Window, _: &mut Context<Self>) {
        self.dragging = false;
    }

    // One shaped line supplies glyph positions for paint, hit-testing and the IME.
    fn paint_line(&mut self, bounds: Bounds<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        let theme = crate::theme::Palette::for_mode(self.theme_mode, window.appearance());
        let empty = self.text().is_empty();
        let text = if empty {
            &self.placeholder
        } else {
            self.text()
        };
        let run = TextRun {
            len: text.len(),
            font: window.text_style().font(),
            color: if empty {
                rgb(theme.secondary)
            } else {
                rgb(theme.primary)
            }
            .into(),
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let search = self.accessible_role == gpui::Role::SearchInput;
        let line = window.text_system().shape_line(
            text.to_owned().into(),
            px(if search { 22. } else { 16. }),
            &[run],
            None,
        );
        let caret = line.x_for_index(self.buffer.caret());
        let width = (bounds.size.width - px(2.)).max(px(0.));
        self.scroll_x = self
            .scroll_x
            .min(caret)
            .min(line.width - width)
            .max(caret - width)
            .max(px(0.));
        let origin = point(bounds.left() - self.scroll_x, bounds.top());
        let x = |idx| origin.x + line.x_for_index(idx);
        let rect = |range: Range<usize>, top: Pixels, height: Pixels| {
            Bounds::new(
                point(x(range.start), top),
                size(x(range.end) - x(range.start), height),
            )
        };
        let selection = self.buffer.selected_range_utf8();
        if !selection.is_empty() {
            window.paint_quad(fill(
                rect(
                    selection.clone(),
                    bounds.top() + px(5.),
                    bounds.size.height - px(10.),
                ),
                rgb(theme.selection),
            ));
        }
        if let Some(marked) = self.buffer.marked_range_utf8() {
            window.paint_quad(fill(
                rect(marked, bounds.bottom() - px(5.), px(2.)),
                rgb(theme.caret),
            ));
        }
        // Keep the placeholder clear of the caret without moving committed text or IME bounds.
        let text_origin = if empty && self.focus_handle.is_focused(window) {
            point(origin.x + px(5.), origin.y)
        } else {
            origin
        };
        if let Err(e) = line.paint(
            text_origin,
            bounds.size.height,
            TextAlign::Left,
            None,
            window,
            cx,
        ) {
            tracing::warn!("failed to paint input line: {e}");
        }
        if selection.is_empty() && self.focus_handle.is_focused(window) {
            window.paint_quad(fill(
                Bounds::new(
                    point(origin.x + caret, bounds.top() + px(6.)),
                    size(px(2.), bounds.size.height - px(12.)),
                ),
                rgb(theme.caret),
            ));
        }
        self.last_layout = Some(line);
        self.last_bounds = bounds;
    }
}

impl Render for SearchInputView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let entity: Entity<Self> = cx.entity().clone();
        let focus = self.focus_handle.clone();
        div()
            .id(self.selector.clone())
            .role(self.accessible_role)
            .aria_label(self.accessible_label)
            .aria_value(self.text().to_owned())
            .aria_placeholder(self.placeholder.clone())
            .track_focus(&self.focus_handle)
            .debug_selector(|| self.selector.clone())
            .flex_1()
            .min_w_0()
            .overflow_hidden()
            .h(px(if self.accessible_role == gpui::Role::SearchInput {
                42.
            } else {
                34.
            }))
            .px(px(8.))
            .cursor(CursorStyle::IBeam)
            .on_key_down(cx.listener(Self::on_key_down))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_mouse_down))
            .on_mouse_move(cx.listener(Self::on_mouse_move))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .child(
                canvas(
                    |_bounds, _window, _cx| (),
                    move |bounds, _state, window, cx| {
                        window.handle_input(
                            &focus,
                            ElementInputHandler::new(bounds, entity.clone()),
                            cx,
                        );
                        entity.update(cx, |input, cx| input.paint_line(bounds, window, cx));
                    },
                )
                .size_full(),
            )
    }
}
