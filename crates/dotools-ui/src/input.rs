use crate::state::ImeBuffer;
use gpui::{
    App, Bounds, Context, ElementInputHandler, Entity, EntityInputHandler, EventEmitter,
    FocusHandle, Focusable, InteractiveElement, IntoElement, ParentElement, Pixels, Point, Render,
    Styled, UTF16Selection, Window, canvas, div, px, rgb,
};
use std::ops::Range;

/// Emitted asynchronously by `SearchInputView` whenever committed text changes.
/// Using GPUI `EventEmitter` completely avoids synchronous parent-child double-lease reentrancy (P0-05).
#[derive(Debug, Clone)]
pub struct InputChanged(pub String);

/// Native GPUI 0.3 text input with full `EntityInputHandler` support for CJK IME (PRD §3.2).
pub struct SearchInputView {
    pub buffer: ImeBuffer,
    focus_handle: FocusHandle,
    placeholder: String,
    last_bounds: Bounds<Pixels>,
}

impl EventEmitter<InputChanged> for SearchInputView {}

impl SearchInputView {
    pub fn new(placeholder: impl Into<String>, cx: &mut Context<Self>) -> Self {
        Self {
            buffer: ImeBuffer::default(),
            focus_handle: cx.focus_handle(),
            placeholder: placeholder.into(),
            last_bounds: Bounds::default(),
        }
    }

    pub fn text(&self) -> &str {
        self.buffer.text()
    }

    pub fn is_composing(&self) -> bool {
        self.buffer.is_composing()
    }

    pub fn unmark(&mut self, cx: &mut Context<Self>) {
        self.buffer.unmark_text();
        cx.notify();
    }

    /// Clears buffer and returns the new empty string without synchronously re-entering parent.
    pub fn clear_direct(&mut self, cx: &mut Context<Self>) -> String {
        self.buffer.clear();
        cx.notify();
        String::new()
    }

    /// Applies backspace and returns the updated text without synchronously re-entering parent.
    pub fn backspace_direct(&mut self, cx: &mut Context<Self>) -> String {
        self.buffer.backspace();
        cx.notify();
        self.buffer.text().to_string()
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
            reversed: false,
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
        self.buffer.unmark_text();
        cx.notify();
    }

    fn replace_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        text: &str,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.buffer.replace_text_in_utf16_range(range_utf16, text);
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
        self.buffer.replace_and_mark_text_in_utf16_range(
            range_utf16,
            new_text,
            new_selected_range_utf16,
        );
        cx.notify();
    }

    fn bounds_for_range(
        &mut self,
        range_utf16: Range<usize>,
        element_bounds: Bounds<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        // P0-05: Track caret x-position proportionally so CJK IME candidate popups follow cursor
        self.last_bounds = element_bounds;
        let byte_start = self.buffer.offset_from_utf16(range_utf16.start);
        let prefix = &self.buffer.text()[..byte_start];
        let approx_x = approx_text_width_px(prefix);
        let width_px = px(12.0);
        let origin_x = element_bounds.origin.x + px(8.0) + px(approx_x.min(520.0));
        Some(Bounds::new(
            Point::new(origin_x, element_bounds.origin.y + px(4.0)),
            gpui::size(width_px, px(24.0)),
        ))
    }

    fn character_index_for_point(
        &mut self,
        point: Point<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        let rel_x = f32::from(point.x - self.last_bounds.origin.x - px(8.0)).max(0.0);
        let mut acc = 0.0f32;
        let mut utf16_idx = 0usize;
        for ch in self.buffer.text().chars() {
            let w = approx_char_width_px(ch);
            if acc + w * 0.5 >= rel_x {
                return Some(utf16_idx);
            }
            acc += w;
            utf16_idx += ch.len_utf16();
        }
        Some(self.buffer.text_length_utf16())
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

fn approx_char_width_px(ch: char) -> f32 {
    if ch.is_ascii() { 9.0 } else { 16.0 }
}

fn approx_text_width_px(s: &str) -> f32 {
    s.chars().map(approx_char_width_px).sum()
}

impl Render for SearchInputView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let entity: Entity<Self> = cx.entity().clone();
        let focus = self.focus_handle.clone();
        let text = self.buffer.text();
        let sel = self.buffer.selected_range_utf8();
        let marked = self.buffer.marked_range_utf8();
        let placeholder = self.placeholder.clone();

        let display = if text.is_empty() {
            div().text_color(rgb(0x6b7280)).child(placeholder)
        } else if let Some(mr) = marked {
            let before = text[..mr.start.min(text.len())].to_string();
            let preedit = text[mr.start.min(text.len())..mr.end.min(text.len())].to_string();
            let after = text[mr.end.min(text.len())..].to_string();
            div()
                .flex()
                .items_center()
                .text_color(rgb(0xf3f4f6))
                .child(before)
                .child(
                    div()
                        .border_b_2()
                        .border_color(rgb(0x60a5fa))
                        .text_color(rgb(0xbfdbfe))
                        .child(preedit),
                )
                .child(after)
                .child(
                    div()
                        .ml(px(6.0))
                        .px(px(4.0))
                        .rounded(px(3.0))
                        .bg(rgb(0x374151))
                        .text_xs()
                        .text_color(rgb(0x93c5fd))
                        .child("IME"),
                )
        } else {
            let cursor = sel.end.min(text.len());
            let before = text[..cursor].to_string();
            let after = text[cursor..].to_string();
            div()
                .flex()
                .items_center()
                .text_color(rgb(0xf9fafb))
                .child(before)
                .child(div().w(px(2.0)).h(px(18.0)).mx(px(1.0)).bg(rgb(0x4f8cff)))
                .child(after)
        };

        div()
            .track_focus(&self.focus_handle)
            .relative()
            .flex_1()
            .h(px(34.0))
            .px(px(8.0))
            .flex()
            .items_center()
            .text_size(px(16.0))
            .child(display)
            .child(
                canvas(
                    |_bounds, _window, _cx| (),
                    move |bounds, _state, window, cx| {
                        window.handle_input(
                            &focus,
                            ElementInputHandler::new(bounds, entity.clone()),
                            cx,
                        );
                    },
                )
                .absolute()
                .inset_0(),
            )
    }
}
