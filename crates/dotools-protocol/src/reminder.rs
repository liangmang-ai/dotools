use crate::plugin::ActionSpec;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

/// Dimension 1: Reminder definition lifecycle status (PRD §8.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReminderDefinitionStatus {
    Enabled,
    Paused,
    Completed,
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
    RelativeSeconds {
        delay_seconds: u64,
    },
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
        #[serde(default = "default_true")]
        follow_current_timezone: bool,
    },
}

fn default_true() -> bool {
    true
}

/// Persisted reminder definition.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReminderDefinition {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub body: Option<String>,
    pub schedule: ScheduleSpec,
    pub status: ReminderDefinitionStatus,
    #[serde(default)]
    pub missed_policy: MissedPolicy,
    /// Optional authorized action executed when the user clicks the notification.
    #[serde(default)]
    pub on_click_action: Option<ActionSpec>,
    pub revision: u64,
    pub created_by_client: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

/// Persisted individual trigger occurrence for reconciliation, cancellation, and deduplication.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReminderOccurrence {
    pub occurrence_id: String,
    pub reminder_id: String,
    pub scheduled_for: DateTime<Utc>,
    pub status: OccurrenceStatus,
    pub permission_status: NotificationPermissionStatus,
    #[serde(default)]
    pub os_notification_id: Option<String>,
    #[serde(default)]
    pub error_message: Option<String>,
    pub updated_at: DateTime<Utc>,
}
