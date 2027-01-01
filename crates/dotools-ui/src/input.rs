use crate::state::ImeBuffer;
use gpui::{
    App, Bounds, Context, ElementInputHandler, Entity, EntityInputHandler, FocusHandle, Focusable,
    IntoElement, ParentElement, Pixels, Point, Render, Styled, UTF16Selection, Window, canvas, div,
    px, rgb,
};
use std::ops::Range;

type OnChangeCallback = Box<dyn Fn(String, &mut Window, &mut App) + 'static>;

/// Native GPUI 0.3 text input with full `EntityInputHandler` support for CJK IME (PRD §3.2).
pub struct SearchInputView {
    pub buffer: ImeBuffer,
    focus_handle: FocusHandle,
    placeholder: String,
    on_change: OnChangeCallback,
}

impl SearchInputView {
    pub fn new(
        placeholder: impl Into<String>,
        cx: &mut Context<Self>,
        on_change: impl Fn(String, &mut Window, &mut App) + 'static,
    ) -> Self {
        Self {
            buffer: ImeBuffer::default(),
            focus_handle: cx.focus_handle(),
            placeholder: placeholder.into(),
            on_change: Box::new(on_change),
        }
    }

    pub fn text(&self) -> &str {
        self.buffer.text()
    }

    pub fn is_composing(&self) -> bool {
        self.buffer.is_composing()
    }

    pub fn clear(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.buffer.clear();
        (self.on_change)(String::new(), window, cx);
        cx.notify();
    }

    pub fn backspace(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.buffer.backspace();
        let next = self.buffer.text().to_string();
        (self.on_change)(next, window, cx);
        cx.notify();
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
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.buffer.replace_text_in_utf16_range(range_utf16, text);
        let current = self.buffer.text().to_string();
        (self.on_change)(current, window, cx);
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
        _range_utf16: Range<usize>,
        element_bounds: Bounds<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        Some(element_bounds)
    }

    fn character_index_for_point(
        &mut self,
        _point: Point<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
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

impl Render for SearchInputView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let entity: Entity<Self> = cx.entity().clone();
        let focus = self.focus_handle.clone();
        let text = self.buffer.text().to_string();
        let composing = self.buffer.is_composing();
        let placeholder = self.placeholder.clone();

        let display = if text.is_empty() {
            div().text_color(rgb(0x6b7280)).child(placeholder)
        } else if composing {
            div()
                .flex()
                .items_center()
                .text_color(rgb(0xf3f4f6))
                .child(text)
                .child(
                    div()
                        .ml(px(4.0))
                        .px(px(4.0))
                        .rounded(px(3.0))
                        .bg(rgb(0x374151))
                        .text_xs()
                        .text_color(rgb(0x93c5fd))
                        .child("IME"),
                )
        } else {
            div()
                .flex()
                .items_center()
                .text_color(rgb(0xf9fafb))
                .child(text)
                .child(div().w(px(2.0)).h(px(18.0)).ml(px(1.0)).bg(rgb(0x4f8cff)))
        };

        div()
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
