//! Reminder presentation and schedule input, independent of delivery logic.
use super::{
    LauncherView, LauncherWindow, ReminderDefinition, ReminderDefinitionStatus, ScheduleSpec,
    controls::button, labels,
};
use chrono::{DateTime, Timelike, Utc};
use dotools_protocol::{OccurrenceStatus, ReminderOccurrence};
use gpui::{Context, ParentElement, Styled, div, px, rgb};
use jiff::{Timestamp, tz::TimeZone};
use std::collections::HashMap;

fn zone(name: &str) -> Result<TimeZone, &'static str> {
    match name {
        "Local" => Ok(TimeZone::system()),
        "UTC" => Ok(TimeZone::UTC),
        _ => TimeZone::get(name).map_err(|_| crate::messages::invalid_zone()),
    }
}

fn at(when: DateTime<Utc>, name: &str) -> String {
    if let (Ok(zone), Ok(ts)) = (zone(name), Timestamp::new(when.timestamp(), 0)) {
        return format!(
            "{} {} (UTC{})",
            zone.to_datetime(ts).strftime("%Y-%m-%d %H:%M:%S"),
            if name == "Local" {
                crate::messages::local()
            } else {
                name
            },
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
    pending_retry: bool,
    failed_daily_at: Option<DateTime<Utc>>,
    denied: bool,
}

fn is_today(when: DateTime<Utc>, zone_name: &str) -> bool {
    let (Ok(zone), Ok(ts)) = (zone(zone_name), Timestamp::new(when.timestamp(), 0)) else {
        return false;
    };
    zone.to_datetime(ts).date() == zone.to_datetime(Timestamp::now()).date()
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
                if occ.definition_revision == *revision && occ.daily_retry > 0 {
                    events.pending_retry = true;
                }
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
                events.denied =
                    occ.permission_status == dotools_protocol::NotificationPermissionStatus::Denied;
                events.failed_daily_at = (occ.definition_revision == *revision
                    && occ.status == OccurrenceStatus::Failed)
                    .then_some(occ.scheduled_for);
            }
            _ => {}
        }
    }
    defs.iter()
        .map(|def| {
            let events = &events[def.id.as_str()].1;
            let cycle = match &def.schedule {
                ScheduleSpec::Daily { hour, minute, .. } => crate::messages::daily(hour, minute),
                _ => crate::messages::once().into(),
            };
            if def.status == ReminderDefinitionStatus::Paused {
                return (def.id.clone(), crate::messages::invalid_schedule(cycle));
            }
            let last_time = || {
                events
                    .last
                    .map(|(time, _)| format!(" · {}", at(time, timezone(&def.schedule))))
                    .unwrap_or_default()
            };
            let next = match def.status {
                ReminderDefinitionStatus::Failed => crate::messages::retries_stopped(last_time()),
                ReminderDefinitionStatus::Completed => crate::messages::ended(last_time()),
                _ => events.next.map_or_else(
                    || crate::messages::no_next().to_owned(),
                    |next| crate::messages::next_run(at(next, timezone(&def.schedule))),
                ),
            };
            let last = match events.last.map(|(_, status)| status) {
                Some(OccurrenceStatus::Submitted) => crate::messages::submitted(),
                Some(OccurrenceStatus::Delivered) => crate::messages::delivered(),
                Some(OccurrenceStatus::Failed) => crate::messages::delivery_failed(),
                Some(OccurrenceStatus::Missed) if events.denied => crate::messages::missed_denied(),
                Some(OccurrenceStatus::Missed) => crate::messages::missed(),
                Some(OccurrenceStatus::OutcomeUnknown)
                    if def.status == ReminderDefinitionStatus::Completed =>
                {
                    crate::messages::check_delivery()
                }
                Some(OccurrenceStatus::OutcomeUnknown) => crate::messages::outcome_unknown(),
                _ => crate::messages::no_entries(),
            };
            let outcome = if events.pending_retry {
                crate::messages::retry_due().to_string()
            } else if matches!(def.schedule, ScheduleSpec::Daily { .. })
                && events
                    .failed_daily_at
                    .is_some_and(|when| is_today(when, timezone(&def.schedule)))
            {
                crate::messages::missed_day().to_string()
            } else {
                crate::messages::last_attempt(last)
            };
            (def.id.clone(), format!("{cycle} · {next} · {outcome}"))
        })
        .collect()
}

pub(super) fn fields() -> [&'static str; 3] {
    [
        crate::messages::reminder_title(),
        crate::messages::reminder_time(),
        crate::messages::timezone(),
    ]
}

#[derive(Clone, PartialEq)]
pub(super) struct Editor {
    existing: Option<(String, u64)>,
    original: Option<[String; 2]>,
    pub(super) fields: [String; 3],
    pub(super) active: usize,
}

impl Editor {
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
                    .ok_or(crate::messages::relative_error())?,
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
                .map_err(|_| crate::messages::schedule_error())?;
            let timestamp = zone
                .to_ambiguous_timestamp(wall)
                .unambiguous()
                .map_err(|_| crate::messages::dst_error())?;
            let fire_at = DateTime::from_timestamp(timestamp.as_second(), 0)
                .ok_or(crate::messages::range_error())?;
            ScheduleSpec::Absolute {
                fire_at,
                timezone: name.into(),
            }
        };
        schedule
            .validate(Utc::now())
            .map_err(|_| crate::messages::future_error())?;
        Ok(Some(schedule))
    }
}

impl LauncherWindow {
    pub(super) fn open_reminder_editor(
        &mut self,
        def: Option<&ReminderDefinition>,
        cx: &mut Context<Self>,
    ) {
        if self.is_composing(cx) {
            return;
        }
        let mut editor = Editor {
            existing: None,
            original: None,
            fields: [
                self.tab_inputs
                    .get(&LauncherView::Reminders)
                    .cloned()
                    .unwrap_or_default(),
                "30m".into(),
                "Local".into(),
            ],
            active: 0,
        };
        if let Some(def) = def {
            if !matches!(
                def.status,
                ReminderDefinitionStatus::Enabled | ReminderDefinitionStatus::Paused
            ) {
                return;
            }
            let name = timezone(&def.schedule);
            let time = match &def.schedule {
                ScheduleSpec::Daily { hour, minute, .. } => format!("{hour:02}:{minute:02}"),
                ScheduleSpec::RelativeSeconds { delay_seconds } if delay_seconds % 60 == 0 => {
                    format!("{}m", delay_seconds / 60)
                }
                ScheduleSpec::RelativeSeconds { delay_seconds } => {
                    crate::messages::original_delay(delay_seconds)
                }
                ScheduleSpec::Absolute { fire_at, .. } => {
                    at(*fire_at, name).chars().take(19).collect()
                }
            };
            editor.existing = Some((def.id.clone(), def.revision));
            if def.status == ReminderDefinitionStatus::Paused {
                editor.fields = [def.title.clone(), String::new(), name.into()];
            } else {
                editor.original = Some([time.clone(), name.into()]);
                editor.fields = [def.title.clone(), time, name.into()];
            }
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
        if self.reminder_page.busy || self.is_composing(cx) {
            return;
        }
        let title = editor.fields[0].trim().to_owned();
        let schedule = if title.is_empty() {
            Err(crate::messages::title_required())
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
                            && !(this.state.view == LauncherView::Reminders
                                && this.is_composing(cx))
                        {
                            if editor.existing.is_none() {
                                this.tab_inputs.remove(&LauncherView::Reminders);
                            }
                            this.cancel_reminder_editor(cx);
                        }
                        if show_status {
                            this.state.status_message =
                                Some(crate::messages::saved_reminder(def.title));
                        }
                    }
                    Ok(Err(error)) => {
                        if show_status {
                            this.state.status_message =
                                Some(crate::messages::save_error(labels::error(&error)));
                        }
                    }
                    Err(_) => {
                        if show_status {
                            this.state.status_message =
                                Some(crate::messages::save_interrupted().into());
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
            .child(if editor.existing.is_some() && editor.original.is_none() {
                crate::messages::edit_paused()
            } else if editor.existing.is_some() {
                crate::messages::edit_reminder()
            } else {
                crate::messages::new_reminder()
            })
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(self.theme.secondary))
                    .child(crate::messages::time_help()),
            );
        for idx in 0..fields().len() {
            body = body.child(self.render_field(format!("rem-field-{idx}"), idx, cx));
        }
        let mut row = div().flex().gap(px(7.));
        for (label, time) in [
            (crate::messages::in_thirty(), "30m"),
            (crate::messages::in_hour(), "60m"),
            (crate::messages::at_nine(), "09:00"),
        ] {
            row = row.child(button(
                format!("rem-preset-{time}"),
                label,
                cx,
                move |this, cx| {
                    if !this.is_composing(cx)
                        && let Some(editor) = this.reminder_page.editor.as_mut()
                    {
                        editor.active = 1;
                        editor.fields[1] = time.into();
                        this.inline_fields[1]
                            .input
                            .update(cx, |input, cx| input.restore_draft(time.into(), cx));
                        cx.notify();
                    }
                },
            ));
        }
        body.child(
            row.child(button(
                "rem-cancel",
                crate::messages::discard(),
                cx,
                Self::cancel_reminder_editor,
            ))
            .child(button(
                "rem-save",
                if self.reminder_page.busy {
                    crate::messages::saving()
                } else {
                    crate::messages::save_reminder()
                },
                cx,
                Self::save_reminder,
            )),
        )
    }
}
