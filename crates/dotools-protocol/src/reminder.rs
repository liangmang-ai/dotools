use crate::error::{DomainError, DomainResult, ValidationIssue};
use crate::plugin::ActionSpec;
use chrono::{DateTime, Datelike, Months, Utc};
use serde::{Deserialize, Serialize};

pub const MAX_RELATIVE_REMINDER_SECONDS: u64 = 365 * 24 * 3600;
pub const MAX_ABSOLUTE_REMINDER_YEARS: u32 = 10;

/// Dimension 1: Reminder definition lifecycle status (PRD §8.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReminderDefinitionStatus {
    Enabled,
    Paused,
    Completed,
    /// A one-shot reminder exhausted its bounded notification retries.
    Failed,
    Cancelled,
}

/// Dimension 2: Individual occurrence delivery status.
/// Strictly distinguishes `Submitted` (handed to OS) from `Delivered` (confirmed by OS).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OccurrenceStatus {
    PendingSchedule,
    Scheduled,
    Submitted,
    Delivered,
    Missed,
    Failed,
    OutcomeUnknown,
}

/// Dimension 3: System notification authorization status.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NotificationPermissionStatus {
    NotDetermined,
    Granted,
    Denied,
    Unavailable,
}

/// Behavior when a reminder was missed during device sleep or shutdown.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MissedPolicy {
    #[default]
    DeliverOnWake,
    SummarizeOnWake,
    MarkMissedOnly,
}

/// Explicit schedule semantics separating relative durations from zoned wall-clock times.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ScheduleSpec {
    /// Relative duration from creation/activation time (e.g. "in 20 minutes").
    RelativeSeconds { delay_seconds: u64 },
    /// Absolute wall-clock timestamp with explicit IANA timezone name (e.g. "Asia/Shanghai").
    Absolute {
        fire_at: DateTime<Utc>,
        timezone: String,
    },
    /// Recurring daily time (HH:MM in specified or current timezone).
    Daily {
        hour: u8,
        minute: u8,
        timezone: String,
        /// Use the system time zone instead of the named zone only when requested.
        #[serde(default)]
        follow_current_timezone: bool,
    },
    /// Monday through Friday in the selected time zone, without holiday adjustments.
    Weekdays {
        hour: u8,
        minute: u8,
        timezone: String,
        #[serde(default)]
        follow_current_timezone: bool,
    },
}

impl ScheduleSpec {
    pub fn is_recurring(&self) -> bool {
        matches!(self, Self::Daily { .. } | Self::Weekdays { .. })
    }

    pub fn validate(&self, now: DateTime<Utc>) -> DomainResult<()> {
        let mut issues = Vec::new();
        match self {
            Self::RelativeSeconds { delay_seconds } => {
                if *delay_seconds == 0 || *delay_seconds > MAX_RELATIVE_REMINDER_SECONDS {
                    issues.push(ValidationIssue::new(
                        "/schedule/delay_seconds",
                        "invalid_delay_seconds",
                        format!(
                            "delay_seconds must be between 1 and {MAX_RELATIVE_REMINDER_SECONDS}"
                        ),
                        Some("Provide a positive duration up to 1 year.".into()),
                    ));
                }
            }
            Self::Absolute { fire_at, timezone } => {
                if *fire_at <= now {
                    issues.push(ValidationIssue::new(
                        "/schedule/fire_at",
                        "fire_at_in_past",
                        "absolute reminder `fire_at` must be in the future",
                        Some(format!(
                            "Use a future UTC timestamp, e.g. {}.",
                            now.checked_add_signed(chrono::Duration::hours(1))
                                .unwrap_or(now)
                                .to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
                        )),
                    ));
                } else if fire_at.year() > 9999
                    || now
                        .checked_add_months(Months::new(12 * MAX_ABSOLUTE_REMINDER_YEARS))
                        .is_none_or(|limit| *fire_at > limit)
                {
                    issues.push(ValidationIssue::new(
                        "/schedule/fire_at",
                        "fire_at_out_of_range",
                        format!(
                            "absolute reminders must be within {MAX_ABSOLUTE_REMINDER_YEARS} years"
                        ),
                        Some("Use a four-digit year within the supported range.".into()),
                    ));
                }
                validate_timezone("/schedule/timezone", timezone, &mut issues);
            }
            Self::Daily {
                hour,
                minute,
                timezone,
                ..
            }
            | Self::Weekdays {
                hour,
                minute,
                timezone,
                ..
            } => {
                if *hour > 23 {
                    issues.push(ValidationIssue::new(
                        "/schedule/hour",
                        "invalid_hour",
                        "hour must be 0..=23",
                        Some("Provide a valid 24-hour value between 0 and 23, e.g. 9.".into()),
                    ));
                }
                if *minute > 59 {
                    issues.push(ValidationIssue::new(
                        "/schedule/minute",
                        "invalid_minute",
                        "minute must be 0..=59",
                        Some("Provide a valid minute between 0 and 59, e.g. 30.".into()),
                    ));
                }
                validate_timezone("/schedule/timezone", timezone, &mut issues);
            }
        }
        if let Some(issue) = issues.first() {
            let field = issue.path.trim_start_matches('/').replace('/', ".");
            let summary = format!(
                "{field} · {}. {}",
                issue.message,
                issue.suggestion.as_deref().unwrap_or_default()
            );
            return Err(DomainError::validation(summary, issues));
        }
        Ok(())
    }
}

fn validate_timezone(path: &str, tz: &str, issues: &mut Vec<ValidationIssue>) {
    let trimmed = tz.trim();
    let valid = !trimmed.is_empty()
        && trimmed.len() <= 64
        && (trimmed == "UTC"
            || trimmed == "Local"
            || (trimmed.contains('/')
                && trimmed
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '/' | '_' | '-' | '+'))));
    if !valid {
        issues.push(ValidationIssue::new(
            path,
            "invalid_timezone",
            "invalid timezone identifier",
            Some(
                "Use an IANA timezone such as `Asia/Shanghai`, `America/Los_Angeles`, or `UTC`."
                    .into(),
            ),
        ));
    }
}

/// Persisted reminder definition.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReminderDefinition {
    pub id: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    pub schedule: ScheduleSpec,
    pub status: ReminderDefinitionStatus,
    #[serde(default)]
    pub missed_policy: MissedPolicy,
    /// Optional authorized action executed when the user clicks the notification.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_click_action: Option<ActionSpec>,
    pub revision: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_by_client: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

/// Persisted individual trigger occurrence for reconciliation, cancellation, and deduplication.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReminderOccurrence {
    pub occurrence_id: String,
    pub reminder_id: String,
    /// Revision of `ReminderDefinition` when this occurrence was scheduled (detects stale schedules).
    pub definition_revision: u64,
    /// Zero for a regular occurrence, one or two for a daily delivery retry.
    #[serde(default)]
    pub daily_retry: u8,
    pub scheduled_for: DateTime<Utc>,
    pub status: OccurrenceStatus,
    pub permission_status: NotificationPermissionStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub os_notification_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_message: Option<String>,
    pub updated_at: DateTime<Utc>,
}
