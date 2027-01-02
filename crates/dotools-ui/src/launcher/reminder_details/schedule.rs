use super::{Editor, ScheduleSpec, at, timezone};
use crate::messages as msg;
use chrono::{DateTime, NaiveTime, Timelike, Utc};
use jiff::{
    Timestamp,
    civil::{Date, DateTime as WallTime},
    tz::TimeZone,
};
use std::sync::LazyLock;

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Cycle {
    Once,
    Daily,
    Weekdays,
}

impl Cycle {
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Once => msg::once(),
            Self::Daily => msg::daily_rule(),
            Self::Weekdays => msg::weekday_rule(),
        }
    }
}

fn zone_name(input: &str) -> &str {
    let name = input.trim();
    match name.to_ascii_lowercase().as_str() {
        "local" | "本地" => "Local",
        "utc" => "UTC",
        "北京时间" | "北京" | "上海" | "beijing" | "shanghai" => "Asia/Shanghai",
        "东京" => "Asia/Tokyo",
        "香港" => "Asia/Hong_Kong",
        "台北" => "Asia/Taipei",
        "新加坡" => "Asia/Singapore",
        "纽约" => "America/New_York",
        "洛杉矶" => "America/Los_Angeles",
        "伦敦" => "Europe/London",
        "巴黎" => "Europe/Paris",
        "悉尼" => "Australia/Sydney",
        _ => name,
    }
}

pub(super) fn zone(name: &str) -> Result<TimeZone, &'static str> {
    match zone_name(name) {
        "Local" => Ok(TimeZone::system()),
        "UTC" => Ok(TimeZone::UTC),
        name => TimeZone::get(name).map_err(|_| msg::invalid_zone()),
    }
}

pub(super) fn suggestions(input: &str) -> Vec<&'static str> {
    // GPUI renders on every keystroke. Enumerate the IANA database only once.
    static NAMES: LazyLock<Vec<(String, String)>> = LazyLock::new(|| {
        let mut names: Vec<_> = jiff::tz::db()
            .available()
            .filter(|name| name.as_str().contains('/'))
            .map(|name| (name.as_str().to_owned(), name.as_str().to_ascii_lowercase()))
            .collect();
        names.sort();
        names
    });
    let search = zone_name(input).to_ascii_lowercase().replace(' ', "_");
    if matches!(search.as_str(), "" | "local" | "utc") {
        return vec!["Local", "UTC", "Asia/Shanghai", "America/New_York"];
    }
    NAMES
        .iter()
        .filter(|(_, key)| key.contains(&search))
        .map(|(name, _)| name.as_str())
        .collect()
}

fn clock(input: &str) -> Option<NaiveTime> {
    NaiveTime::parse_from_str(input.trim(), "%H:%M").ok()
}

fn wall_time(input: &str, today: Date) -> Result<WallTime, &'static str> {
    let lower = input.to_ascii_lowercase();
    for (prefix, next) in [
        ("明天", true),
        ("tomorrow ", true),
        ("今天", false),
        ("today ", false),
    ] {
        if let Some(raw) = lower.strip_prefix(prefix) {
            let time = clock(raw).ok_or(msg::schedule_error())?;
            let date = if next {
                today.tomorrow().map_err(|_| msg::range_error())?
            } else {
                today
            };
            return Ok(date.at(time.hour() as i8, time.minute() as i8, 0, 0));
        }
    }
    WallTime::strptime("%Y-%m-%d %H:%M", input)
        .or_else(|_| WallTime::strptime("%Y-%m-%d %H:%M:%S", input))
        .map_err(|_| msg::schedule_error())
}

impl Editor {
    pub(super) fn today(&self) -> Option<Date> {
        zone(&self.fields[2])
            .ok()
            .map(|z| z.to_datetime(Timestamp::now()).date())
    }

    pub(super) fn clock_label(&self) -> String {
        let time = self.fields[1]
            .split_whitespace()
            .next_back()
            .unwrap_or_default();
        clock(time)
            .or_else(|| NaiveTime::parse_from_str(time, "%H:%M:%S").ok())
            .map_or_else(|| "09:00".into(), |t| t.format("%H:%M").to_string())
    }

    pub(in crate::launcher) fn update(&mut self, idx: usize, value: &str) {
        value.clone_into(&mut self.fields[idx]);
        if idx == 2 {
            self.zone_offset = 0;
        }
        if idx == 1 {
            if clock(value).is_some() {
                if self.cycle == Cycle::Once {
                    self.cycle = Cycle::Daily;
                }
            } else if value.trim().ends_with('m')
                || value.contains(['-', ' '])
                || value.starts_with("明天")
                || value.starts_with("今天")
            {
                self.cycle = Cycle::Once;
            }
        }
    }

    pub(super) fn schedule(
        &self,
        now: DateTime<Utc>,
    ) -> Result<Option<ScheduleSpec>, (usize, &'static str)> {
        let [_, time, name] = &self.fields;
        if self
            .original
            .as_ref()
            .is_some_and(|(old, c)| old[0] == *time && old[1] == *name && *c == self.cycle)
        {
            return Ok(None);
        }
        let time = time.trim();
        let name = zone_name(name);
        let zone = zone(name).map_err(|msg| (2, msg))?;
        let schedule = if self.cycle != Cycle::Once {
            let time = clock(time).ok_or((1, msg::schedule_error()))?;
            let (hour, minute) = (time.hour() as u8, time.minute() as u8);
            let follow_current_timezone = name == "Local";
            let timezone = name.into();
            if self.cycle == Cycle::Weekdays {
                ScheduleSpec::Weekdays {
                    hour,
                    minute,
                    timezone,
                    follow_current_timezone,
                }
            } else {
                ScheduleSpec::Daily {
                    hour,
                    minute,
                    timezone,
                    follow_current_timezone,
                }
            }
        } else if let Some(minutes) = time.strip_suffix('m') {
            ScheduleSpec::RelativeSeconds {
                delay_seconds: minutes
                    .parse::<u64>()
                    .ok()
                    .and_then(|n| n.checked_mul(60))
                    .ok_or((1, msg::relative_error()))?,
            }
        } else {
            let ts = Timestamp::new(now.timestamp(), 0).map_err(|_| (1, msg::range_error()))?;
            let wall = wall_time(time, zone.to_datetime(ts).date()).map_err(|msg| (1, msg))?;
            let timestamp = zone
                .to_ambiguous_timestamp(wall)
                .unambiguous()
                .map_err(|_| (1, msg::dst_error()))?;
            let fire_at = DateTime::from_timestamp(timestamp.as_second(), 0)
                .ok_or((1, msg::range_error()))?;
            ScheduleSpec::Absolute {
                fire_at,
                timezone: name.into(),
            }
        };
        schedule
            .validate(now)
            .map_err(|_| (1, msg::future_error()))?;
        Ok(Some(schedule))
    }

    pub(super) fn preview(&self, current: Option<DateTime<Utc>>) -> Result<String, &'static str> {
        let now = Utc::now();
        let (next, name) = match self.schedule(now).map_err(|(_, msg)| msg)? {
            Some(schedule) => (
                dotools_core::compute_next_fire_time(&schedule, now)
                    .map_err(|_| msg::schedule_error())?,
                timezone(&schedule).to_owned(),
            ),
            None => (current.ok_or(msg::no_next())?, self.fields[2].clone()),
        };
        let local = if name == "Local" {
            String::new()
        } else {
            format!(" · {}", at(next, "Local"))
        };
        Ok(format!(
            "{} · {}{}",
            self.cycle.label(),
            msg::next_run(at(next, &name)),
            local
        ))
    }
}
