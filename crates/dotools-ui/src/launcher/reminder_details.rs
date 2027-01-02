//! Reminder presentation and schedule input, independent of delivery logic.
use super::{
    LauncherView, LauncherWindow, ReminderDefinition, ReminderDefinitionStatus, ScheduleSpec,
    controls::button, labels,
};
use chrono::{DateTime, Timelike, Utc};
use dotools_protocol::{OccurrenceStatus, ReminderOccurrence};
use gpui::{
    Context, InteractiveElement, ParentElement, StatefulInteractiveElement, Styled, div, px, rgb,
};
use jiff::{Timestamp, tz::TimeZone};
use std::collections::HashMap;

fn zone(name: &str) -> Result<TimeZone, &'static str> {
    match name {
        "Local" => Ok(TimeZone::system()),
        "UTC" => Ok(TimeZone::UTC),
        _ => TimeZone::get(name).map_err(|_| "请输入有效的 IANA 时区名称、UTC 或 Local"),
    }
}

fn at(when: DateTime<Utc>, name: &str) -> String {
    if let (Ok(zone), Ok(ts)) = (zone(name), Timestamp::new(when.timestamp(), 0)) {
        return format!(
            "{} {} (UTC{})",
            zone.to_datetime(ts).strftime("%Y-%m-%d %H:%M:%S"),
            if name == "Local" { "本地" } else { name },
            zone.to_offset(ts)
        );
    }
    format!("{} UTC", when.format("%Y-%m-%d %H:%M:%S"))
}

fn timezone(schedule: &ScheduleSpec) -> &str {
    match schedule {
        ScheduleSpec::Daily {
            follow_current_timezone: true,
            ..
        }
        | ScheduleSpec::RelativeSeconds { .. } => "Local",
        ScheduleSpec::Absolute { timezone, .. } | ScheduleSpec::Daily { timezone, .. } => {
            timezone.trim()
        }
    }
}

#[derive(Default)]
struct Events {
    next: Option<DateTime<Utc>>,
    last: Option<(DateTime<Utc>, OccurrenceStatus)>,
}

pub(super) fn descriptions(
    defs: &[ReminderDefinition],
    occurrences: &[ReminderOccurrence],
) -> HashMap<String, String> {
    let mut events: HashMap<&str, (u64, Events)> = defs
        .iter()
        .map(|d| (d.id.as_str(), (d.revision, Events::default())))
        .collect();
    for occ in occurrences {
        let Some((revision, events)) = events.get_mut(occ.reminder_id.as_str()) else {
            continue;
        };
        match occ.status {
            OccurrenceStatus::PendingSchedule | OccurrenceStatus::Scheduled => {
                if occ.definition_revision == *revision
                    && events.next.is_none_or(|next| occ.scheduled_for < next)
                {
                    events.next = Some(occ.scheduled_for);
                }
            }
            // Editing a schedule retires old pending rows as missed. Those are
            // not real attempts to deliver a notification.
            OccurrenceStatus::Missed if occ.definition_revision != *revision => {}
            _ if events.last.is_none_or(|(prev, _)| occ.updated_at > prev) => {
                events.last = Some((occ.updated_at, occ.status));
            }
            _ => {}
        }
    }
    defs.iter()
        .map(|def| {
            let events = &events[def.id.as_str()].1;
            let cycle = match &def.schedule {
                ScheduleSpec::Daily { hour, minute, .. } => format!("每天 {hour:02}:{minute:02}"),
                _ => "一次".into(),
            };
            let last_time = || {
                events
                    .last
                    .map(|(time, _)| format!(" · {}", at(time, timezone(&def.schedule))))
                    .unwrap_or_default()
            };
            let next = match def.status {
                ReminderDefinitionStatus::Failed => format!("发送失败，已停止重试{}", last_time()),
                ReminderDefinitionStatus::Completed => format!("已结束{}", last_time()),
                _ => events.next.map_or_else(
                    || "尚无下次触发时间".to_owned(),
                    |next| format!("下次 {}", at(next, timezone(&def.schedule))),
                ),
            };
            let last = match events.last.map(|(_, status)| status) {
                Some(OccurrenceStatus::Submitted) => "已提交系统，未确认送达",
                Some(OccurrenceStatus::Delivered) => "已送达",
                Some(OccurrenceStatus::Failed) => "发送失败",
                Some(OccurrenceStatus::Missed) => "已错过",
                Some(OccurrenceStatus::OutcomeUnknown) => "结果未知",
                _ => "暂无记录",
            };
            (def.id.clone(), format!("{cycle} · {next} · 上次{last}"))
        })
        .collect()
}

const FIELDS: [&str; 3] = ["提醒标题", "触发时间", "时区"];

#[derive(Clone, PartialEq)]
pub(super) struct Editor {
    existing: Option<(String, u64)>,
    original: Option<[String; 2]>,
    fields: [String; 3],
    active: usize,
}

impl Editor {
    pub(super) fn input(&self) -> (&'static str, &str) {
        (FIELDS[self.active], &self.fields[self.active])
    }
    pub(super) fn change(&mut self, query: &str) {
        self.fields[self.active] = query.into();
    }
    pub(super) fn step(&mut self, backward: bool) {
        self.active = super::navigation::next_index(self.active, FIELDS.len(), backward);
    }
    fn schedule(&self) -> Result<Option<ScheduleSpec>, &'static str> {
        let [_, time, name] = &self.fields;
        if self
            .original
            .as_ref()
            .is_some_and(|old| old[0] == *time && old[1] == *name)
        {
            return Ok(None);
        }
        let time = time.trim();
        let name = name.trim();
        let zone = zone(name)?;
        let schedule = if let Some(minutes) = time.strip_suffix('m') {
            ScheduleSpec::RelativeSeconds {
                delay_seconds: minutes
                    .parse::<u64>()
                    .ok()
                    .and_then(|n| n.checked_mul(60))
                    .ok_or("相对时间请填写分钟数，例如 30m")?,
            }
        } else if let Ok(time) = chrono::NaiveTime::parse_from_str(time, "%H:%M") {
            ScheduleSpec::Daily {
                hour: time.hour() as u8,
                minute: time.minute() as u8,
                timezone: name.into(),
                follow_current_timezone: name == "Local",
            }
        } else {
            let wall = jiff::civil::DateTime::strptime("%Y-%m-%d %H:%M", time)
                .or_else(|_| jiff::civil::DateTime::strptime("%Y-%m-%d %H:%M:%S", time))
                .map_err(|_| "请填写 YYYY-MM-DD HH:MM、每天的 HH:MM 或相对分钟数")?;
            let timestamp = zone
                .to_ambiguous_timestamp(wall)
                .unambiguous()
                .map_err(|_| "此时刻因夏令时不存在或重复，请选择其他时间")?;
            let fire_at =
                DateTime::from_timestamp(timestamp.as_second(), 0).ok_or("时间超出范围")?;
            ScheduleSpec::Absolute {
                fire_at,
                timezone: name.into(),
            }
        };
        schedule
            .validate(Utc::now())
            .map_err(|_| "请检查时区、时间范围，并选择未来的时刻")?;
        Ok(Some(schedule))
    }
}

impl LauncherWindow {
    pub(super) fn open_reminder_editor(
        &mut self,
        def: Option<&ReminderDefinition>,
        cx: &mut Context<Self>,
    ) {
        if self.search_input.read(cx).is_composing() {
            return;
        }
        let mut editor = Editor {
            existing: None,
            original: None,
            fields: [
                self.search_input.read(cx).text().to_owned(),
                "30m".into(),
                "Local".into(),
            ],
            active: 0,
        };
        if let Some(def) = def {
            if def.status != ReminderDefinitionStatus::Enabled {
                return;
            }
            let name = timezone(&def.schedule);
            let time = match &def.schedule {
                ScheduleSpec::Daily { hour, minute, .. } => format!("{hour:02}:{minute:02}"),
                ScheduleSpec::RelativeSeconds { delay_seconds } if delay_seconds % 60 == 0 => {
                    format!("{}m", delay_seconds / 60)
                }
                ScheduleSpec::RelativeSeconds { delay_seconds } => {
                    format!("原定 {delay_seconds} 秒后")
                }
                ScheduleSpec::Absolute { fire_at, .. } => {
                    at(*fire_at, name).chars().take(19).collect()
                }
            };
            editor.existing = Some((def.id.clone(), def.revision));
            editor.original = Some([time.clone(), name.into()]);
            editor.fields = [def.title.clone(), time, name.into()];
        }
        self.reminder_page.editor = Some(editor);
        self.restore_tab_input(cx);
        cx.notify();
    }

    pub(super) fn cancel_reminder_editor(&mut self, cx: &mut Context<Self>) {
        self.reminder_page.editor = None;
        if self.state.view == LauncherView::Reminders {
            self.restore_tab_input(cx);
        }
        cx.notify();
    }

    pub(super) fn save_reminder(&mut self, cx: &mut Context<Self>) {
        let Some(editor) = self.reminder_page.editor.clone() else {
            return;
        };
        if self.reminder_page.busy || self.search_input.read(cx).is_composing() {
            return;
        }
        let title = editor.fields[0].trim().to_owned();
        let schedule = if title.is_empty() {
            Err("请填写提醒标题")
        } else {
            editor.schedule()
        };
        let schedule = match schedule {
            Ok(schedule) => schedule,
            Err(msg) => {
                self.state.status_message = Some(msg.into());
                cx.notify();
                return;
            }
        };
        self.reminder_page.busy = true;
        let req_gen = self.view_generation;
        let svc = self.service.clone();
        let existing = editor.existing.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.tokio.spawn(async move {
            let res = if let Some((id, revision)) = existing {
                svc.update_reminder_ui(&id, revision, title, schedule).await
            } else {
                svc.create_reminder_ui(title, schedule.expect("new reminder requires a schedule"))
                    .await
            };
            let _ = tx.send(res);
        });
        cx.spawn(async move |this, cx| {
            let result = rx.await;
            let _ = this.update(cx, |this, cx| {
                this.reminder_page.busy = false;
                let show_status =
                    this.state.view == LauncherView::Reminders && this.view_generation == req_gen;
                match result {
                    Ok(Ok(def)) => {
                        if this.reminder_page.editor.as_ref() == Some(&editor)
                            && !this.search_input.read(cx).is_composing()
                        {
                            if editor.existing.is_none() {
                                this.tab_inputs.remove(&LauncherView::Reminders);
                            }
                            this.cancel_reminder_editor(cx);
                        }
                        if show_status {
                            this.state.status_message = Some(format!("已保存提醒 · {}", def.title));
                        }
                    }
                    Ok(Err(error)) => {
                        if show_status {
                            this.state.status_message =
                                Some(format!("保存失败 · {}", labels::error(&error)));
                        }
                    }
                    Err(_) => {
                        if show_status {
                            this.state.status_message = Some("保存任务已中断".into());
                        }
                    }
                }
                this.refresh_reminders_async(cx);
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn render_editor(&self, editor: &Editor, cx: &mut Context<Self>) -> gpui::Div {
        let mut body = div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .p(px(14.))
            .text_sm()
            .text_color(rgb(self.theme.primary))
            .child(if editor.existing.is_some() {
                "编辑提醒 · 时间不变时保留原计划"
            } else {
                "新建提醒 · 点击字段后在顶部输入"
            })
            .child(div().text_xs().text_color(rgb(self.theme.secondary)).child(
                "一次 YYYY-MM-DD HH:MM　每天 HH:MM　相对分钟 30m　时区 Local、UTC 或 Asia/Shanghai",
            ));
        for (idx, label) in FIELDS.into_iter().enumerate() {
            body = body.child(
                div()
                    .id(("rem-field", idx))
                    .debug_selector(|| format!("rem-field-{idx}"))
                    .role(gpui::Role::Button)
                    .aria_label(format!("编辑{label} {}", editor.fields[idx]))
                    .flex()
                    .gap(px(12.))
                    .p(px(8.))
                    .rounded(px(5.))
                    .cursor_pointer()
                    .bg(rgb(if editor.active == idx {
                        self.theme.highlight
                    } else {
                        self.theme.field
                    }))
                    .child(label)
                    .child(
                        div()
                            .truncate()
                            .min_w_0()
                            .flex_1()
                            .child(editor.fields[idx].clone()),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(editor) = this.reminder_page.editor.as_mut() {
                            editor.active = idx;
                            this.restore_tab_input(cx);
                            cx.notify();
                        }
                    })),
            );
        }
        let mut row = div().flex().gap(px(7.));
        for (label, time) in [
            ("30 分钟后", "30m"),
            ("1 小时后", "60m"),
            ("每天 9 点", "09:00"),
        ] {
            row = row.child(button(
                format!("rem-preset-{time}"),
                label,
                cx,
                move |this, cx| {
                    if let Some(editor) = this.reminder_page.editor.as_mut() {
                        editor.active = 1;
                        editor.change(time);
                        this.restore_tab_input(cx);
                        cx.notify();
                    }
                },
            ));
        }
        body.child(
            row.child(button(
                "rem-cancel",
                "放弃修改",
                cx,
                Self::cancel_reminder_editor,
            ))
            .child(button(
                "rem-save",
                if self.reminder_page.busy {
                    "保存中…"
                } else {
                    "保存提醒"
                },
                cx,
                Self::save_reminder,
            )),
        )
    }
}
