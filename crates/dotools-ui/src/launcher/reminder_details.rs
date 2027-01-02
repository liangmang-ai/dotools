//! Reminder presentation and schedule input, independent of delivery logic.
use super::{
    LauncherView, LauncherWindow, ReminderDefinition, ReminderDefinitionStatus, ScheduleSpec,
    controls::button, labels,
};
use chrono::{DateTime, Utc};
use dotools_protocol::{OccurrenceStatus, ReminderOccurrence};
use gpui::Context;
use jiff::Timestamp;
mod picker;
mod schedule;
use schedule::{Cycle, zone};
use std::collections::HashMap;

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
        | ScheduleSpec::Weekdays {
            follow_current_timezone: true,
            ..
        }
        | ScheduleSpec::RelativeSeconds { .. } => "Local",
        ScheduleSpec::Absolute { timezone, .. }
        | ScheduleSpec::Daily { timezone, .. }
        | ScheduleSpec::Weekdays { timezone, .. } => timezone.trim(),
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
) -> (HashMap<String, String>, HashMap<String, DateTime<Utc>>) {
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
    let next = events
        .iter()
        .filter_map(|(id, (_, e))| e.next.map(|t| ((*id).to_owned(), t)))
        .collect();
    let info = defs
        .iter()
        .map(|def| {
            let events = &events[def.id.as_str()].1;
            let cycle = match &def.schedule {
                ScheduleSpec::Daily { hour, minute, .. } => crate::messages::daily(hour, minute),
                ScheduleSpec::Weekdays { hour, minute, .. } => {
                    format!("{} {hour:02}:{minute:02}", crate::messages::weekday_rule())
                }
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
            } else if def.schedule.is_recurring()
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
        .collect();
    (info, next)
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
    original: Option<([String; 2], Cycle)>,
    cycle: Cycle,
    week_offset: u16,
    zone_offset: usize,
    pub(super) error_field: Option<usize>,
    pub(super) fields: [String; 3],
    pub(super) active: usize,
}

impl Editor {
    pub(super) fn check_error(&mut self) -> Option<String> {
        if let Err((idx, msg)) = self.validate()
            && self.error_field == Some(idx)
        {
            Some(msg.into())
        } else {
            self.error_field = None;
            None
        }
    }
    fn validate(&self) -> Result<Option<ScheduleSpec>, (usize, &'static str)> {
        if self.fields[0].trim().is_empty() {
            Err((0, crate::messages::title_required()))
        } else {
            self.schedule(Utc::now())
        }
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
            cycle: Cycle::Once,
            week_offset: 0,
            zone_offset: 0,
            error_field: None,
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
                ScheduleSpec::Weekdays { hour, minute, .. }
                | ScheduleSpec::Daily { hour, minute, .. } => {
                    editor.cycle = if matches!(def.schedule, ScheduleSpec::Weekdays { .. }) {
                        Cycle::Weekdays
                    } else {
                        Cycle::Daily
                    };
                    format!("{hour:02}:{minute:02}")
                }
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
                editor.original = Some(([time.clone(), name.into()], editor.cycle));
                editor.fields = [def.title.clone(), time, name.into()];
            }
        }
        self.state.status_message = None;
        self.reminder_page.editor = Some(editor);
        self.restore_tab_input(cx);
        cx.notify();
    }

    pub(super) fn cancel_reminder_editor(&mut self, cx: &mut Context<Self>) {
        self.state.status_message = None;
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
        let schedule = match editor.validate() {
            Ok(schedule) => schedule,
            Err((idx, msg)) => {
                if let Some(active) = self.reminder_page.editor.as_mut() {
                    active.error_field = Some(idx);
                }
                self.state.status_message = Some(msg.into());
                self.focus_field(idx, cx);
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
}
