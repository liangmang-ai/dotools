use super::{Cycle, Editor, LauncherWindow, button, fields, schedule};
use crate::messages as msg;
use gpui::StatefulInteractiveElement;
use gpui::{
    Context, Div, InteractiveElement, ParentElement, Styled, div, prelude::FluentBuilder, px, rgb,
};
use jiff::ToSpan;

impl LauncherWindow {
    fn fill_schedule(
        &mut self,
        index: usize,
        value: &str,
        cycle: Option<Cycle>,
        cx: &mut Context<Self>,
    ) {
        if self.is_composing(cx) || self.reminder_page.editor.is_none() {
            return;
        }
        if let Some(mode) = cycle
            && let Some(editor) = self.reminder_page.editor.as_mut()
        {
            editor.cycle = mode;
        }
        self.inline_fields[index]
            .input
            .update(cx, |input, cx| input.restore_draft(value.to_owned(), cx));
        self.on_field_changed(index, value, cx);
        self.focus_field(index, cx);
    }

    fn select_cycle(&mut self, cycle: Cycle, cx: &mut Context<Self>) {
        let Some(editor) = self.reminder_page.editor.as_ref() else {
            return;
        };
        if editor.cycle == cycle {
            return;
        }
        let mut value = editor.clock_label();
        if cycle == Cycle::Once {
            let Ok(zone) = schedule::zone(&editor.fields[2]) else {
                self.state.status_message = Some(msg::invalid_zone().into());
                self.reminder_page.editor.as_mut().unwrap().error_field = Some(2);
                self.focus_field(2, cx);
                return;
            };
            let now = zone.to_datetime(jiff::Timestamp::now());
            let mut date = now.date();
            if value <= now.strftime("%H:%M").to_string()
                && let Ok(next) = date.tomorrow()
            {
                date = next;
            }
            value = format!("{date} {value}");
        }
        self.fill_schedule(1, &value, Some(cycle), cx);
    }

    fn date_picker(&self, editor: &Editor, cx: &Context<Self>) -> Div {
        let mut row = div().flex().items_center().gap(px(4.));
        let Some(today) = editor.today() else {
            return row;
        };
        row = row.child(
            button("rem-prev-week", msg::prev_week(), cx, |this, cx| {
                if let Some(e) = this.reminder_page.editor.as_mut() {
                    e.week_offset = e.week_offset.saturating_sub(1);
                    cx.notify();
                }
            })
            .when(editor.week_offset == 0, |b| b.opacity(0.5)),
        );
        for i in 0..7 {
            let Ok(date) = today.checked_add((i32::from(editor.week_offset) * 7 + i).days()) else {
                break;
            };
            let value = format!("{date} {}", editor.clock_label());
            row = row.child(
                button(
                    format!("rem-date-{i}"),
                    date.strftime("%m-%d").to_string(),
                    cx,
                    move |this, cx| {
                        this.fill_schedule(1, &value, Some(Cycle::Once), cx);
                    },
                )
                .px(px(6.))
                .aria_label(date.to_string())
                .when(editor.fields[1].starts_with(&date.to_string()), |b| {
                    b.bg(rgb(crate::theme::BLUE)).aria_selected(true)
                }),
            );
        }
        row.child(button("rem-next-week", msg::next_week(), cx, |this, cx| {
            if let Some(e) = this.reminder_page.editor.as_mut() {
                e.week_offset = e.week_offset.saturating_add(1);
                cx.notify();
            }
        }))
    }

    fn zone_picker(&self, editor: &Editor, cx: &Context<Self>) -> Div {
        let mut row = div().flex().items_center().gap(px(5.));
        let zones = schedule::suggestions(&editor.fields[2]);
        let offset = editor.zone_offset;
        let mut shown = 0;
        let mut length = 0;
        for name in zones.iter().copied().skip(offset) {
            if shown >= 4 || (length + name.len() > 50 && shown > 0) {
                break;
            }
            length += name.len();
            shown += 1;
            row = row.child(
                button(format!("rem-zone-{name}"), name, cx, move |this, cx| {
                    this.fill_schedule(2, name, None, cx);
                })
                .when(editor.fields[2] == name, |b| {
                    b.bg(rgb(crate::theme::BLUE)).aria_selected(true)
                }),
            );
        }
        if offset > 0 || zones.len() > shown {
            let next = if offset + shown >= zones.len() {
                0
            } else {
                offset + shown
            };
            row = row.child(button(
                "rem-zone-more",
                msg::rem_more(),
                cx,
                move |this, cx| {
                    if let Some(e) = this.reminder_page.editor.as_mut() {
                        e.zone_offset = next;
                        cx.notify();
                    }
                },
            ));
        }
        row
    }

    pub(in crate::launcher) fn render_editor(
        &self,
        editor: &Editor,
        cx: &mut Context<Self>,
    ) -> Div {
        let mut body = div()
            .flex()
            .flex_col()
            .gap(px(5.))
            .px(px(12.))
            .py(px(6.))
            .text_sm()
            .text_color(rgb(self.theme.primary))
            .child(if editor.existing.is_some() && editor.original.is_none() {
                msg::edit_paused()
            } else if editor.existing.is_some() {
                msg::edit_reminder()
            } else {
                msg::new_reminder()
            })
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(self.theme.secondary))
                    .child(msg::time_help()),
            );
        for idx in 0..fields().len() {
            body = body.child(
                self.render_field(format!("rem-field-{idx}"), idx, cx)
                    .when(editor.error_field == Some(idx), |field| {
                        field.border_color(rgb(self.theme.warning))
                    }),
            );
        }
        let mut row = div().flex().gap(px(4.));
        for (id, mode, label) in [
            ("rem-once", Cycle::Once, msg::once()),
            ("rem-daily", Cycle::Daily, msg::repeat_daily()),
            ("rem-weekdays", Cycle::Weekdays, msg::repeat_weekdays()),
        ] {
            row = row.child(
                button(id, label, cx, move |this, cx| this.select_cycle(mode, cx))
                    .aria_selected(editor.cycle == mode)
                    .when(editor.cycle == mode, |b| b.bg(rgb(crate::theme::BLUE))),
            );
        }
        for (label, time, mode) in [
            (msg::in_thirty(), "30m", Cycle::Once),
            (msg::in_hour(), "60m", Cycle::Once),
            (msg::at_nine(), "09:00", Cycle::Daily),
        ] {
            row = row.child(button(
                format!("rem-preset-{time}"),
                label,
                cx,
                move |this, cx| this.fill_schedule(1, time, Some(mode), cx),
            ));
        }
        let current = editor
            .existing
            .as_ref()
            .and_then(|(id, _)| self.reminder_page.next.get(id).copied());
        let (preview, color) = match editor.preview(current) {
            Ok(s) => (s, self.theme.primary),
            Err(e) => (e.into(), self.theme.warning),
        };
        body.child(row)
            .child(self.date_picker(editor, cx))
            .child(self.zone_picker(editor, cx))
            .child(
                div()
                    .id("rem-preview")
                    .role(gpui::Role::Status)
                    .aria_label(preview.clone())
                    .debug_selector(|| "rem-preview".into())
                    .text_xs()
                    .text_color(rgb(color))
                    .child(preview),
            )
            .child(
                div()
                    .flex()
                    .gap(px(7.))
                    .child(button(
                        "rem-cancel",
                        msg::discard(),
                        cx,
                        Self::cancel_reminder_editor,
                    ))
                    .child(
                        button(
                            "rem-save",
                            if self.reminder_page.busy {
                                msg::saving()
                            } else {
                                msg::save_reminder()
                            },
                            cx,
                            Self::save_reminder,
                        )
                        .bg(rgb(crate::theme::BLUE)),
                    ),
            )
    }
}
