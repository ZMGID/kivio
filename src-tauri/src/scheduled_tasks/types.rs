use serde::{Deserialize, Serialize};

/// Operator for a pre-wake webhook filter evaluated before any LLM turn or rate-limit window.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum WebhookFilterOp {
    Equals,
    NotEquals,
    Contains,
    StartsWith,
    Exists,
}

/// Declarative filter evaluated against an inbound webhook request before waking the model.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WebhookFilter {
    /// `"body"`, `"body.<json.path>"`, `"headers.<name>"`, or `"query.<name>"`.
    pub source: String,
    pub op: WebhookFilterOp,
    #[serde(default)]
    pub value: String,
}

pub const DEFAULT_FILE_WATCH_DEBOUNCE_SECS: u32 = 3;
pub const MAX_FILE_WATCH_DEBOUNCE_SECS: u32 = 300;
pub const MAX_FILE_WATCH_PATTERNS: usize = 24;
pub const MAX_WEBHOOK_FILTERS: usize = 16;

fn default_file_watch_debounce_secs() -> u32 {
    DEFAULT_FILE_WATCH_DEBOUNCE_SECS
}

fn default_true() -> bool {
    true
}

/// When a task fires. Times are interpreted in the machine's local time zone.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum ScheduleRule {
    #[serde(rename_all = "camelCase")]
    Webhook {
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        filters: Vec<WebhookFilter>,
    },
    /// OS-native filesystem event trigger (zero-polling direct wakeup).
    #[serde(rename_all = "camelCase")]
    FileWatch {
        path: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        patterns: Vec<String>,
        #[serde(default = "default_file_watch_debounce_secs")]
        debounce_seconds: u32,
        #[serde(default = "default_true")]
        recursive: bool,
    },
    /// Fire once at a unix timestamp (seconds).
    Once {
        at: i64,
    },
    /// Every `minutes`, counted from `anchor_at` so late dispatches never drift.
    #[serde(rename_all = "camelCase")]
    Interval {
        minutes: u32,
        #[serde(default)]
        anchor_at: Option<i64>,
    },
    Daily {
        hour: u8,
        minute: u8,
    },
    /// `weekdays`: 0 = Sunday … 6 = Saturday.
    Weekly {
        weekdays: Vec<u8>,
        hour: u8,
        minute: u8,
    },
    /// `days`: day-of-month 1…31; months without that day are skipped.
    Monthly {
        days: Vec<u8>,
        hour: u8,
        minute: u8,
    },
    /// Feb 29 fires only in leap years.
    Yearly {
        month: u8,
        day: u8,
        hour: u8,
        minute: u8,
    },
    /// Five-field cron expression.
    Cron {
        expr: String,
    },
}

impl ScheduleRule {
    pub fn is_event_driven(&self) -> bool {
        matches!(self, Self::Webhook { .. } | Self::FileWatch { .. })
    }

    pub fn webhook() -> Self {
        Self::Webhook {
            filters: Vec::new(),
        }
    }
}

/// Where a task's prompts go, as requested by the editor. A saved task always
/// stores one concrete conversation: `NewConversation` is resolved at save
/// time by creating that conversation (named after the task) and binding it.
#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum TaskTarget {
    /// With no explicit runtime, a provider/model pair selects the built-in agent.
    #[serde(rename_all = "camelCase")]
    NewConversation {
        #[serde(default)]
        agent_runtime: Option<crate::chat::types::AgentRuntimeConfig>,
        #[serde(default)]
        provider_id: Option<String>,
        #[serde(default)]
        model: Option<String>,
        #[serde(default)]
        project_id: Option<String>,
        /// 思考等级 (`off|low|medium|high`); None follows global.
        #[serde(default)]
        thinking_level: Option<String>,
    },
    /// Bind an existing conversation; it keeps its own runtime/model.
    #[serde(rename_all = "camelCase")]
    Conversation { conversation_id: String },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum TaskStatus {
    Active,
    /// A one-shot task that already fired. It has no next run.
    Completed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum TaskSource {
    User,
    /// Created by the model through a chat tool; bound to that conversation.
    Chat,
}

pub const DEFAULT_NEW_GRACE_MINUTES: u32 = 30;
pub const LEGACY_GRACE_MINUTES: u32 = 5;
pub const MAX_GRACE_MINUTES: u32 = 48 * 60;
pub const DEFAULT_PRECHECK_TIMEOUT_SECS: u32 = 60;
pub const MAX_PRECHECK_TIMEOUT_SECS: u32 = 600;

fn default_legacy_grace_minutes() -> u32 {
    LEGACY_GRACE_MINUTES
}

fn default_precheck_timeout_secs() -> u32 {
    DEFAULT_PRECHECK_TIMEOUT_SECS
}

fn default_occurrence_count() -> u32 {
    1
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskPrecheck {
    pub command: String,
    #[serde(default = "default_precheck_timeout_secs")]
    pub timeout_seconds: u32,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskUsageSummary {
    #[serde(default)]
    pub total_tokens: u64,
    #[serde(default)]
    pub cost_usd: f64,
    #[serde(default)]
    pub known_runs: u32,
    #[serde(default)]
    pub priced_runs: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScheduledTask {
    pub id: String,
    pub name: String,
    pub prompt: String,
    pub schedule: ScheduleRule,
    /// Every run is sent into this conversation.
    pub conversation_id: String,
    pub enabled: bool,
    pub status: TaskStatus,
    pub next_run_at: Option<i64>,
    pub last_run_at: Option<i64>,
    #[serde(default)]
    pub last_run_status: Option<RunStatus>,
    pub run_count: u32,
    pub last_error: Option<String>,
    #[serde(default = "default_legacy_grace_minutes")]
    pub missed_run_grace_minutes: u32,
    #[serde(default)]
    pub precheck: Option<TaskPrecheck>,
    #[serde(default)]
    pub provider_id_override: Option<String>,
    #[serde(default)]
    pub model_override: Option<String>,
    #[serde(default, deserialize_with = "deserialize_thinking_override")]
    pub thinking_level_override: Option<String>,
    #[serde(default)]
    pub silent_on_no_change: bool,
    #[serde(default)]
    pub usage_summary: TaskUsageSummary,
    pub source: TaskSource,
    pub created_at: i64,
    pub updated_at: i64,
    /// Definition revision, unchanged by scheduler/counter updates.
    #[serde(default)]
    pub revision: u64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ScheduledTasksSnapshot {
    pub tasks: Vec<ScheduledTask>,
    pub live_runs: Vec<TaskRun>,
}

/// Create (no id) or full update (id) request.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScheduledTaskInput {
    #[serde(default)]
    pub id: Option<String>,
    pub name: String,
    pub prompt: String,
    pub schedule: ScheduleRule,
    pub target: TaskTarget,
    #[serde(default)]
    pub enabled: Option<bool>,
    #[serde(default)]
    pub missed_run_grace_minutes: Option<u32>,
    #[serde(default)]
    pub precheck: Option<TaskPrecheck>,
    #[serde(default)]
    pub provider_id_override: Option<String>,
    #[serde(default)]
    pub model_override: Option<String>,
    #[serde(default, deserialize_with = "deserialize_thinking_override")]
    pub thinking_level_override: Option<String>,
    #[serde(default)]
    pub silent_on_no_change: Option<bool>,
}

pub(super) fn normalize_thinking_override(value: &str) -> Option<String> {
    match value.trim() {
        level @ ("off" | "low" | "medium" | "high") => Some(level.to_owned()),
        _ => None,
    }
}

fn deserialize_thinking_override<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<String>, D::Error> {
    Ok(Option::<String>::deserialize(deserializer)?
        .as_deref()
        .and_then(normalize_thinking_override))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum RunTrigger {
    Schedule,
    Manual,
    Webhook,
    FileWatch,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum RunStatus {
    /// Waiting for the target conversation to finish its current reply.
    Queued,
    Running,
    Succeeded,
    Failed,
    /// Delivery was skipped or a completed silent check reported no change.
    Skipped,
    /// The app exited or the reply was interrupted after delivery.
    Interrupted,
}

impl RunStatus {
    pub fn is_terminal(self) -> bool {
        !matches!(self, RunStatus::Queued | RunStatus::Running)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum TaskSkipKind {
    Missed,
    Precheck,
    Filter,
    NoChange,
    DuplicateQueued,
    Cancelled,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PrecheckResult {
    pub command: String,
    #[serde(default)]
    pub exit_code: Option<i32>,
    #[serde(default)]
    pub timed_out: bool,
    #[serde(default)]
    pub duration_ms: u64,
    #[serde(default)]
    pub stdout: String,
    #[serde(default)]
    pub stderr: String,
    #[serde(default)]
    pub stdout_truncated: bool,
    #[serde(default)]
    pub stderr_truncated: bool,
    #[serde(default)]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskRunUsage {
    #[serde(default)]
    pub input_tokens: Option<u64>,
    #[serde(default)]
    pub output_tokens: Option<u64>,
    #[serde(default)]
    pub total_tokens: Option<u64>,
    #[serde(default)]
    pub cost_usd: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskRun {
    pub id: String,
    pub task_id: String,
    pub trigger: RunTrigger,
    pub scheduled_at: Option<i64>,
    pub status: RunStatus,
    #[serde(default)]
    pub skip_kind: Option<TaskSkipKind>,
    pub conversation_id: Option<String>,
    #[serde(default)]
    pub user_message_id: Option<String>,
    #[serde(default)]
    pub assistant_message_id: Option<String>,
    #[serde(default)]
    pub output_snapshot: Option<String>,
    #[serde(default)]
    pub output_truncated: bool,
    #[serde(default)]
    pub precheck_result: Option<PrecheckResult>,
    #[serde(default)]
    pub usage: Option<TaskRunUsage>,
    #[serde(default = "default_occurrence_count")]
    pub occurrence_count: u32,
    #[serde(default)]
    pub last_occurrence_at: Option<i64>,
    pub error: Option<String>,
    pub created_at: i64,
    pub started_at: Option<i64>,
    pub finished_at: Option<i64>,
}

impl TaskRun {
    pub fn listed_at(&self) -> i64 {
        let base = self
            .started_at
            .or(self.scheduled_at)
            .unwrap_or(self.created_at);
        if self.occurrence_count > 1 {
            self.last_occurrence_at
                .filter(|ts| *ts > base)
                .unwrap_or(base)
        } else {
            base
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DashboardRunEntry {
    #[serde(flatten)]
    pub run: TaskRun,
    pub task_name: String,
    pub task_enabled: bool,
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RunsDashboardCounts {
    pub successful_24h: u32,
    pub failed_24h: u32,
    pub skipped_24h: u32,
    pub successful_7d: u32,
    pub failed_7d: u32,
    pub skipped_7d: u32,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ScheduledTasksRunsDashboard {
    pub counts: RunsDashboardCounts,
    pub runs: Vec<DashboardRunEntry>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WebhookStatusInfo {
    pub active: bool,
    pub url: Option<String>,
    pub method: &'static str,
}
