use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tauri::{AppHandle, Emitter, Manager, WebviewWindow};
use ts_rs::TS;

use crate::state::AppState;

pub const CHAT_PROTOCOL_VERSION: u32 = 1;
/// 旧全局事件名。debug probe 改为进程内 sink，不再 `app.emit` 到每个 WebView。
#[allow(dead_code)]
pub const CHAT_PROTOCOL_EVENT: &str = "chat-protocol";
/// Channel 投递失败但窗口还在时，请该 WebView 重建通道并 `chat_sync_state`。
pub const CHAT_PROTOCOL_CHANNEL_RESET_EVENT: &str = "chat-protocol-channel-reset";
pub(super) const MAX_REPLAY_EVENTS: usize = 512;
pub(super) const MAX_REPLAY_BYTES: usize = 2 * 1024 * 1024;
/// 运行中快照的正文/推理字段字节上限。replay 有 2MB 裁剪，但 fold_snapshot 持续
/// 追加的快照本体没有——超长流式（多工具轮 + 长 reasoning）会让 popout 打开或
/// sync 补缺口时一次性 clone + 序列化数 MB JSON 跨 IPC。留尾裁头：live 视图只要
/// 最近内容；终态后前端整段 reload 会话，落库数据不受影响。
const SNAPSHOT_TEXT_MAX_BYTES: usize = 512 * 1024;
/// 单个段的文本上限（段数本身受轮次约束）。
const SNAPSHOT_SEGMENT_MAX_BYTES: usize = 256 * 1024;
// The persisted message owns long answers. Short terminal text can still
// correct an in-progress snapshot or fill one when no chunks were emitted.
const TERMINAL_TEXT_MAX_BYTES: usize = 512;

pub(crate) fn terminal_content(full: &str) -> &str {
    if full.len() <= TERMINAL_TEXT_MAX_BYTES {
        full
    } else {
        ""
    }
}

fn bounded_tail(text: &str, max_bytes: usize) -> &str {
    let mut cut = text.len().saturating_sub(max_bytes);
    while !text.is_char_boundary(cut) {
        cut += 1;
    }
    &text[cut..]
}

/// 超限时从头部裁掉多余字节，保住最新的尾部（对齐到字符边界）。
fn cap_text_tail(text: &mut String, max_bytes: usize) {
    if text.len() <= max_bytes {
        return;
    }
    let cut = text.len() - bounded_tail(text, max_bytes).len();
    text.replace_range(..cut, "");
}

fn append_bounded_tail(text: &mut String, delta: &str, max_bytes: usize) {
    if delta.len() >= max_bytes {
        *text = bounded_tail(delta, max_bytes).to_owned();
    } else {
        cap_text_tail(text, max_bytes - delta.len());
        text.push_str(delta);
    }
}
const COMPLETED_RUN_TTL: Duration = Duration::from_secs(5 * 60);
const MAX_COMPLETED_RUNS: usize = 32;
/// Text/Reasoning delta 的合帧窗口。多对话并发时「每 token 一条 IPC 事件」是压垮
/// WebView 主线程和协议锁的主因；窗口内的同段 delta 合并成一条再入库+emit。
/// 前端渲染本身按 50–220ms 合帧，25ms 的后端窗口对观感不可见。
const DELTA_COALESCE_WINDOW: Duration = Duration::from_millis(25);
/// 单条合帧缓冲的尺寸上限：SSE 偶发的大块（整段贴文）不该在缓冲里再攒一份。
const DELTA_COALESCE_MAX_BYTES: usize = 8 * 1024;

#[cfg(debug_assertions)]
type ProtocolDebugSink = std::sync::Arc<dyn Fn(&ChatProtocolEvent) + Send + Sync>;

#[cfg(debug_assertions)]
static PROTOCOL_DEBUG_SINK: std::sync::OnceLock<std::sync::Mutex<Option<ProtocolDebugSink>>> =
    std::sync::OnceLock::new();

/// Probe 注册进程内回调，避免 `app.emit` 把每条 token 广播进所有 WebView。
#[cfg(debug_assertions)]
pub fn set_protocol_debug_sink(sink: Option<ProtocolDebugSink>) {
    *PROTOCOL_DEBUG_SINK
        .get_or_init(|| std::sync::Mutex::new(None))
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = sink;
}

#[cfg(debug_assertions)]
fn notify_protocol_debug_sink(event: &ChatProtocolEvent) {
    let Some(slot) = PROTOCOL_DEBUG_SINK.get() else {
        return;
    };
    let sink = slot.lock().unwrap_or_else(|e| e.into_inner()).clone();
    if let Some(sink) = sink {
        sink(event);
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema, TS, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
#[ts(rename_all = "snake_case")]
pub enum ChatProtocolScope {
    Run,
    Conversation,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, TS, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
#[ts(rename_all = "snake_case")]
pub enum ChatSegmentKind {
    Text,
    Reasoning,
    Tool,
    Subagent(SubagentTimelineEntry),
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema, TS, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SubagentTimelineStatus {
    Started,
    Completed,
    Failed,
    Interrupted,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, TS, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
#[ts(rename_all = "camelCase")]
pub struct SubagentTimelineEntry {
    pub agent_id: String,
    pub name: String,
    pub status: SubagentTimelineStatus,
    pub parent_tool_call_id: String,
    pub after_segment_id: Option<String>,
    pub after_order: Option<u32>,
    pub text_chars: Option<u32>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema, TS, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
#[ts(rename_all = "snake_case")]
pub enum ChatSegmentPhase {
    Auxiliary,
    Plain,
    ToolLoop,
    Synthesis,
    /// Final provider answer. Older records also used this for partial answers.
    Answer,
    PartialAnswer,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, TS, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[ts(rename_all = "camelCase")]
pub struct ChatSegmentPayload {
    pub id: String,
    pub kind: ChatSegmentKind,
    pub phase: ChatSegmentPhase,
    pub order: u32,
    pub step_number: Option<u32>,
    pub round: Option<u32>,
    pub text: Option<String>,
    pub tool_call_id: Option<String>,
}

impl From<&crate::chat::ChatMessageSegment> for ChatSegmentPayload {
    fn from(segment: &crate::chat::ChatMessageSegment) -> Self {
        let mut payload = Self::for_delta(segment);
        payload.text = segment.text.clone();
        payload
    }
}

impl ChatSegmentPayload {
    pub(crate) fn for_delta(segment: &crate::chat::ChatMessageSegment) -> Self {
        Self {
            id: segment.id.clone(),
            kind: match &segment.kind {
                crate::chat::ChatMessageSegmentKind::Text => ChatSegmentKind::Text,
                crate::chat::ChatMessageSegmentKind::Reasoning => ChatSegmentKind::Reasoning,
                crate::chat::ChatMessageSegmentKind::Tool => ChatSegmentKind::Tool,
                crate::chat::ChatMessageSegmentKind::Subagent(entry) => {
                    ChatSegmentKind::Subagent(entry.clone())
                }
            },
            phase: match segment.phase {
                crate::chat::ChatMessageSegmentPhase::Auxiliary => ChatSegmentPhase::Auxiliary,
                crate::chat::ChatMessageSegmentPhase::Plain => ChatSegmentPhase::Plain,
                crate::chat::ChatMessageSegmentPhase::ToolLoop => ChatSegmentPhase::ToolLoop,
                crate::chat::ChatMessageSegmentPhase::Synthesis => ChatSegmentPhase::Synthesis,
                crate::chat::ChatMessageSegmentPhase::Answer => ChatSegmentPhase::Answer,
                crate::chat::ChatMessageSegmentPhase::PartialAnswer => {
                    ChatSegmentPhase::PartialAnswer
                }
            },
            order: segment.order,
            step_number: segment.step_number,
            round: segment.round,
            text: None,
            tool_call_id: segment.tool_call_id.clone(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, TS, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[ts(rename_all = "camelCase")]
pub struct ChatToolArtifactPayload {
    pub id: Option<String>,
    pub name: String,
    pub mime_type: String,
    pub data_url: String,
    pub size_bytes: Option<u64>,
    pub path: Option<String>,
}

impl From<&crate::mcp::types::ChatToolArtifact> for ChatToolArtifactPayload {
    fn from(artifact: &crate::mcp::types::ChatToolArtifact) -> Self {
        Self {
            id: artifact.id.clone(),
            name: artifact.name.clone(),
            mime_type: artifact.mime_type.clone(),
            data_url: artifact.data_url.clone(),
            size_bytes: artifact.size_bytes,
            path: artifact.path.clone(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, TS, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[ts(rename_all = "camelCase")]
pub struct ChatToolPayload {
    pub id: String,
    pub name: String,
    pub source: String,
    pub server_id: Option<String>,
    pub status: String,
    pub arguments_preview: String,
    pub result_preview: Option<String>,
    pub error: Option<String>,
    pub started_at: Option<i64>,
    pub completed_at: Option<i64>,
    pub duration_ms: Option<u64>,
    pub round: u32,
    pub sensitive: bool,
    pub artifacts: Vec<ChatToolArtifactPayload>,
    pub trace_id: Option<String>,
    pub span_id: Option<String>,
    #[ts(type = "unknown")]
    pub structured_content: Option<Value>,
}

impl ChatToolPayload {
    pub fn from_record(record: &crate::chat::ToolCallRecord, arguments_preview: String) -> Self {
        let status = serde_json::to_value(&record.status)
            .ok()
            .and_then(|value| value.as_str().map(str::to_owned))
            .unwrap_or_else(|| "pending".to_string());
        Self {
            id: record.id.clone(),
            name: record.name.clone(),
            source: record.source.clone(),
            server_id: record.server_id.clone(),
            status,
            arguments_preview,
            result_preview: record.result_preview.clone(),
            error: record.error.clone(),
            started_at: record.started_at,
            completed_at: record.completed_at,
            duration_ms: record.duration_ms,
            round: record.round,
            sensitive: record.sensitive,
            artifacts: record.artifacts.iter().map(Into::into).collect(),
            trace_id: record.trace_id.clone(),
            span_id: record.span_id.clone(),
            structured_content: record.structured_content.clone(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, TS, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[ts(rename_all = "camelCase")]
pub struct ChatContextUsagePayload {
    pub used_tokens: u64,
    pub context_window_tokens: Option<u64>,
    #[serde(default)]
    pub token_count_source: Option<String>,
    #[serde(default)]
    pub cache_input_tokens: Option<u64>,
    #[serde(default)]
    pub cache_read_tokens: Option<u64>,
    /// Monotonic per conversation. A lower value must not replace a newer meter.
    #[serde(default)]
    pub measurement_seq: u64,
    /// Bumped on model change, compaction, and context clear.
    #[serde(default)]
    pub lifecycle_id: u64,
    /// Request-bound categories. Null leaves the previous categories; an empty array clears them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub segments: Option<Vec<ChatContextUsageSegmentPayload>>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, TS, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[ts(rename_all = "camelCase")]
pub struct ChatRunRecoveryMetadata {
    pub group_id: String,
    pub group_size: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub active_arm_count: Option<u32>,
    pub arm_index: u32,
    pub provider_id: String,
    pub model: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, TS, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
#[ts(rename_all = "snake_case")]
pub enum ChatTodoStatus {
    Pending,
    InProgress,
    Completed,
    Cancelled,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, TS, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[ts(rename_all = "camelCase")]
pub struct ChatTodoItemPayload {
    pub id: String,
    pub content: String,
    pub description: Option<String>,
    pub status: ChatTodoStatus,
    pub blocks: Vec<String>,
    pub blocked_by: Vec<String>,
    pub owner: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, TS, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[ts(rename_all = "camelCase")]
pub struct ChatTodoStatePayload {
    pub items: Vec<ChatTodoItemPayload>,
    pub updated_at: i64,
}

impl From<&crate::chat::AgentTodoState> for ChatTodoStatePayload {
    fn from(state: &crate::chat::AgentTodoState) -> Self {
        Self {
            items: state
                .items
                .iter()
                .map(|item| ChatTodoItemPayload {
                    id: item.id.clone(),
                    content: item.content.clone(),
                    description: item.description.clone(),
                    status: match item.status {
                        crate::chat::AgentTodoStatus::Pending => ChatTodoStatus::Pending,
                        crate::chat::AgentTodoStatus::InProgress => ChatTodoStatus::InProgress,
                        crate::chat::AgentTodoStatus::Completed => ChatTodoStatus::Completed,
                        crate::chat::AgentTodoStatus::Cancelled => ChatTodoStatus::Cancelled,
                    },
                    blocks: item.blocks.clone(),
                    blocked_by: item.blocked_by.clone(),
                    owner: item.owner.clone(),
                })
                .collect(),
            updated_at: state.updated_at,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, TS, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
#[ts(rename_all = "snake_case")]
pub enum ChatPlanMode {
    #[serde(alias = "orchestrate")]
    Act,
    Plan,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, TS, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
#[ts(rename_all = "snake_case")]
pub enum ChatPlanStatus {
    Empty,
    Draft,
    Approved,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, TS, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[ts(rename_all = "camelCase")]
pub struct ChatPlanStatePayload {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional, inline)]
    pub document: Option<crate::chat::plan_document::PlanDocument>,
    pub mode: ChatPlanMode,
    pub status: ChatPlanStatus,
    pub plan: Option<String>,
    pub updated_at: i64,
}

impl From<&crate::chat::AgentPlanState> for ChatPlanStatePayload {
    fn from(state: &crate::chat::AgentPlanState) -> Self {
        Self {
            mode: match state.mode {
                crate::chat::AgentPlanMode::Act => ChatPlanMode::Act,
                crate::chat::AgentPlanMode::Plan => ChatPlanMode::Plan,
            },
            status: match state.status {
                crate::chat::AgentPlanStatus::Empty => ChatPlanStatus::Empty,
                crate::chat::AgentPlanStatus::Draft => ChatPlanStatus::Draft,
                crate::chat::AgentPlanStatus::Approved => ChatPlanStatus::Approved,
            },
            document: state.document.clone(),
            plan: state.plan.clone(),
            updated_at: state.updated_at,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, TS, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
#[ts(rename_all = "snake_case")]
pub enum ChatGoalStatus {
    Active,
    Verifying,
    Waiting,
    Paused,
    Blocked,
    Completed,
    Cancelled,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, TS, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[ts(rename_all = "camelCase")]
pub struct ChatGoalCriterionPayload {
    pub id: String,
    pub text: String,
    pub verified: bool,
    pub evidence: Option<String>,
    pub evidence_kind: Option<String>,
    pub evidence_ref: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, TS, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[ts(rename_all = "camelCase")]
pub struct ChatGoalStatePayload {
    pub id: String,
    pub version: u64,
    pub objective: String,
    pub status: ChatGoalStatus,
    pub criteria: Vec<ChatGoalCriterionPayload>,
    pub status_reason: Option<String>,
    pub progress_summary: Option<String>,
    pub progress_revision: u64,
    pub active_run_id: Option<String>,
    pub automatic_runs: u64,
    pub no_progress_runs: u32,
    pub last_response_fingerprint: Option<String>,
    pub input_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
    pub total_tokens: Option<u64>,
    pub created_at: i64,
    pub updated_at: i64,
    #[serde(default)]
    pub completed_at: Option<i64>,
    #[serde(default)]
    pub completed_message_id: Option<String>,
}

impl From<&crate::chat::GoalState> for ChatGoalStatePayload {
    fn from(g: &crate::chat::GoalState) -> Self {
        Self {
            id: g.id.clone(),
            version: g.version,
            objective: g.objective.clone(),
            status: match g.status {
                crate::chat::GoalStatus::Active => ChatGoalStatus::Active,
                crate::chat::GoalStatus::Verifying => ChatGoalStatus::Verifying,
                crate::chat::GoalStatus::Waiting => ChatGoalStatus::Waiting,
                crate::chat::GoalStatus::Paused => ChatGoalStatus::Paused,
                crate::chat::GoalStatus::Blocked => ChatGoalStatus::Blocked,
                crate::chat::GoalStatus::Completed => ChatGoalStatus::Completed,
                crate::chat::GoalStatus::Cancelled => ChatGoalStatus::Cancelled,
            },
            criteria: g
                .criteria
                .iter()
                .map(|c| ChatGoalCriterionPayload {
                    id: c.id.clone(),
                    text: c.text.clone(),
                    verified: c.verified,
                    evidence: c.evidence.clone(),
                    evidence_kind: c.evidence_kind.clone(),
                    evidence_ref: c.evidence_ref.clone(),
                })
                .collect(),
            status_reason: g.status_reason.clone(),
            progress_summary: g.progress_summary.clone(),
            progress_revision: g.progress_revision,
            active_run_id: g.active_run_id.clone(),
            automatic_runs: g.automatic_runs,
            no_progress_runs: g.no_progress_runs,
            last_response_fingerprint: g.last_response_fingerprint.clone(),
            input_tokens: g.input_tokens,
            output_tokens: g.output_tokens,
            total_tokens: g.total_tokens,
            created_at: g.created_at,
            updated_at: g.updated_at,
            completed_at: g.completed_at,
            completed_message_id: g.completed_message_id.clone(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, TS, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[ts(rename_all = "camelCase")]
pub struct ChatCompactionBoundaryPayload {
    pub id: String,
    pub source_until_message_id: String,
    pub display_after_message_id: Option<String>,
    pub token_estimate_before: u64,
    pub token_estimate_after: u64,
    pub summary_content: String,
    pub trigger: String,
    pub created_at: i64,
}

impl From<&crate::chat::CompactionBoundaryRecord> for ChatCompactionBoundaryPayload {
    fn from(value: &crate::chat::CompactionBoundaryRecord) -> Self {
        Self {
            id: value.id.clone(),
            source_until_message_id: value.source_until_message_id.clone(),
            display_after_message_id: value.display_after_message_id.clone(),
            token_estimate_before: value.token_estimate_before as u64,
            token_estimate_after: value.token_estimate_after as u64,
            summary_content: value.summary_content.clone(),
            trigger: value.trigger.clone(),
            created_at: value.created_at,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, TS, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[ts(rename_all = "camelCase")]
pub struct ChatContextClearBoundaryPayload {
    pub id: String,
    pub source_until_message_id: String,
    pub created_at: i64,
}

impl From<&crate::chat::ContextClearBoundaryRecord> for ChatContextClearBoundaryPayload {
    fn from(value: &crate::chat::ContextClearBoundaryRecord) -> Self {
        Self {
            id: value.id.clone(),
            source_until_message_id: value.source_until_message_id.clone(),
            created_at: value.created_at,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, TS, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[ts(rename_all = "camelCase")]
pub struct ChatContextUsageSegmentPayload {
    pub id: String,
    pub label: String,
    pub estimated_tokens: u64,
    pub chars: u64,
    pub color: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, TS, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[ts(rename_all = "camelCase")]
pub struct ChatFileLedgerPayload {
    pub read_files: Vec<String>,
    pub modified_files: Vec<String>,
    pub omitted_count: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, TS, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[ts(rename_all = "camelCase")]
pub struct ChatContextSummaryPayload {
    pub id: String,
    pub content: String,
    pub source_message_ids: Vec<String>,
    pub source_until_message_id: String,
    pub token_estimate_before: u64,
    pub token_estimate_after: u64,
    pub created_at: i64,
    pub provider_id: String,
    pub model: String,
    pub stale: bool,
    pub file_ledger: Option<ChatFileLedgerPayload>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, TS, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[ts(rename_all = "camelCase")]
pub struct ChatContextStatePayload {
    pub auto_compact_threshold_tokens: Option<u64>,
    pub estimated_input_tokens: u64,
    pub context_window_tokens: Option<u64>,
    pub context_window_estimated: bool,
    pub usage_ratio: Option<f32>,
    pub status: String,
    pub segments: Vec<ChatContextUsageSegmentPayload>,
    pub reported_context_tokens: Option<u64>,
    pub cache_hit_rate: Option<f64>,
    pub last_measured_at: i64,
    pub last_compressed_at: Option<i64>,
    pub compressed_message_count: u64,
    pub compression_count: u64,
    pub summary: Option<ChatContextSummaryPayload>,
    pub compaction_boundaries: Vec<ChatCompactionBoundaryPayload>,
    pub clear_boundaries: Vec<ChatContextClearBoundaryPayload>,
    pub warning: Option<String>,
    pub context_source: Option<String>,
    pub token_count_source: Option<String>,
    pub session_input_tokens: Option<u64>,
    pub session_output_tokens: Option<u64>,
    pub external_agent_id: Option<String>,
    pub external_model: Option<String>,
    #[serde(default)]
    pub measurement_seq: u64,
    #[serde(default)]
    pub lifecycle_id: u64,
}

impl From<&crate::chat::ConversationContextState> for ChatContextStatePayload {
    fn from(state: &crate::chat::ConversationContextState) -> Self {
        Self {
            estimated_input_tokens: state.estimated_input_tokens as u64,
            auto_compact_threshold_tokens: state.auto_compact_threshold_tokens.map(|v| v as u64),
            context_window_tokens: state.context_window_tokens.map(|value| value as u64),
            context_window_estimated: state.context_window_estimated,
            usage_ratio: state.usage_ratio,
            status: state.status.clone(),
            reported_context_tokens: state.reported_context_tokens,
            cache_hit_rate: state.cache_hit_rate,
            segments: state
                .segments
                .iter()
                .map(|segment| ChatContextUsageSegmentPayload {
                    id: segment.id.clone(),
                    label: segment.label.clone(),
                    estimated_tokens: segment.estimated_tokens as u64,
                    chars: segment.chars as u64,
                    color: segment.color.clone(),
                })
                .collect(),
            last_measured_at: state.last_measured_at,
            last_compressed_at: state.last_compressed_at,
            compressed_message_count: state.compressed_message_count as u64,
            compression_count: state.compression_count as u64,
            summary: state
                .summary
                .as_ref()
                .map(|summary| ChatContextSummaryPayload {
                    id: summary.id.clone(),
                    content: summary.content.clone(),
                    source_message_ids: summary.source_message_ids.clone(),
                    source_until_message_id: summary.source_until_message_id.clone(),
                    token_estimate_before: summary.token_estimate_before as u64,
                    token_estimate_after: summary.token_estimate_after as u64,
                    created_at: summary.created_at,
                    provider_id: summary.provider_id.clone(),
                    model: summary.model.clone(),
                    stale: summary.stale,
                    file_ledger: summary
                        .file_ledger
                        .as_ref()
                        .map(|ledger| ChatFileLedgerPayload {
                            read_files: ledger.read_files.clone(),
                            modified_files: ledger.modified_files.clone(),
                            omitted_count: ledger.omitted_count as u64,
                        }),
                }),
            compaction_boundaries: state.compaction_boundaries.iter().map(Into::into).collect(),
            clear_boundaries: state.clear_boundaries.iter().map(Into::into).collect(),
            warning: state.warning.clone(),
            context_source: state.context_source.clone(),
            token_count_source: state.token_count_source.clone(),
            session_input_tokens: state.session_input_tokens.map(|value| value as u64),
            session_output_tokens: state.session_output_tokens.map(|value| value as u64),
            external_agent_id: state.external_agent_id.clone(),
            external_model: state.external_model.clone(),
            measurement_seq: state.measurement_seq,
            lifecycle_id: state.lifecycle_id,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, TS, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[ts(rename_all = "camelCase")]
pub struct ChatAskUserOptionPayload {
    pub id: String,
    pub label: String,
    pub description: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, TS, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[ts(rename_all = "camelCase")]
pub struct ChatAskUserQuestionPayload {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub is_secret: Option<bool>,
    pub id: String,
    pub prompt: String,
    pub options: Vec<ChatAskUserOptionPayload>,
    pub allow_multiple: bool,
    pub allow_custom: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub default_value: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub required: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional, type = "Record<string, unknown>")]
    pub value_schema: Option<Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, TS, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[ts(rename_all = "camelCase")]
pub struct ChatAskUserPromptPayload {
    pub title: Option<String>,
    pub questions: Vec<ChatAskUserQuestionPayload>,
}

impl From<&crate::chat::ask_user::AskUserPromptPayload> for ChatAskUserPromptPayload {
    fn from(prompt: &crate::chat::ask_user::AskUserPromptPayload) -> Self {
        Self {
            title: prompt.title.clone(),
            questions: prompt
                .questions
                .iter()
                .map(|question| ChatAskUserQuestionPayload {
                    is_secret: question.is_secret.then_some(true),
                    id: question.id.clone(),
                    prompt: question.prompt.clone(),
                    options: question
                        .options
                        .iter()
                        .map(|option| ChatAskUserOptionPayload {
                            id: option.id.clone(),
                            label: option.label.clone(),
                            description: option.description.clone(),
                        })
                        .collect(),
                    allow_multiple: question.allow_multiple,
                    allow_custom: question.allow_custom,
                    default_value: question.default_value.clone(),
                    required: Some(question.required),
                    value_schema: question.value_schema.clone(),
                })
                .collect(),
        }
    }
}

/// Retry state is transient and run-scoped. An absolute deadline keeps countdowns
/// correct when a window is reopened or receives a replayed snapshot.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, TS, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[ts(rename_all = "camelCase")]
pub struct ChatRetryStatusPayload {
    pub attempt: u32,
    pub max_retries: u32,
    pub retry_at_ms: u64,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, TS, PartialEq)]
#[serde(
    tag = "type",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
#[ts(tag = "type", rename_all = "snake_case")]
pub enum ChatRunEvent {
    RunStarted {
        recovery: Option<ChatRunRecoveryMetadata>,
    },
    TextDelta {
        delta: String,
        segment: Option<ChatSegmentPayload>,
    },
    /// A provider's completed message can revise previously streamed text.
    TextSegmentReplaced {
        segment_id: String,
        text: String,
        content: String,
    },
    ReasoningDelta {
        delta: String,
        segment: Option<ChatSegmentPayload>,
    },
    /// Remove only uncommitted output from the model request being retried.
    /// Counts are Unicode scalar values, not UTF-8 bytes or UTF-16 code units.
    StreamAttemptDiscarded {
        text_chars: u32,
        reasoning_chars: u32,
        segment_ids: Vec<String>,
        tool_ids: Vec<String>,
    },
    ToolUpdated {
        tool: ChatToolPayload,
    },
    SubagentUpdated {
        parent_tool_call_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        external_session_id: Option<String>,
        task_id: String,
        name: String,
        model: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        generation: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        child_run_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        progress: Option<Value>,
        depth: u8,
        status: String,
        preview: Option<String>,
        steps: Vec<String>,
    },
    ContextUsageUpdated {
        usage: ChatContextUsagePayload,
    },
    CompactionUpdated {
        phase: String,
        trigger: Option<String>,
        boundary: Option<ChatCompactionBoundaryPayload>,
    },
    TodoUpdated {
        todo_state: ChatTodoStatePayload,
    },
    PlanUpdated {
        plan_state: ChatPlanStatePayload,
    },
    SessionConsentRequested,
    ToolApprovalRequested {
        interaction_id: String,
        tool_call_id: String,
        name: String,
        source: String,
        server_id: Option<String>,
        target: Option<String>,
        arguments_preview: String,
        sensitivity: String,
    },
    ToolApprovalWithdrawn {
        interaction_id: String,
    },
    UserPromptResolved {
        interaction_id: String,
    },
    UserPromptRequested {
        interaction_id: String,
        tool_call_id: String,
        name: String,
        source: String,
        prompt: ChatAskUserPromptPayload,
        #[ts(type = "unknown")]
        structured_content: Option<Value>,
    },
    HookFailed {
        hook_name: String,
        event: String,
        message: String,
    },
    /// 生成过程的**瞬态状态一行字**（claude `api_retry`、codex 重连进度等）。
    /// 挂在流状态行（StreamStatusLine）上而不是消息正文——正文一恢复流动前端就清掉。
    /// `note: None` = 显式清除。
    StatusNoteUpdated {
        note: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        retry: Option<ChatRetryStatusPayload>,
    },
    CliConnectionUpdated {
        agent: Option<String>,
    },
    /// Pi `clear_queue` 在取消时退回的立刻引导 / follow-up 原文，前端写回输入框。
    /// 只在直播路径消费；快照回放忽略（避免打开旧对话时污染输入框）。
    QueuedTextsRestored {
        texts: Vec<String>,
    },
    RunCompleted {
        full: String,
        conversation_revision: u64,
    },
    RunFailed {
        error: String,
        full: String,
        conversation_revision: u64,
    },
    RunCancelled {
        full: String,
        conversation_revision: u64,
    },
}

impl ChatRunEvent {
    fn is_terminal(&self) -> bool {
        matches!(
            self,
            Self::RunCompleted { .. } | Self::RunFailed { .. } | Self::RunCancelled { .. }
        )
    }

    fn is_hook_failed(&self) -> bool {
        matches!(self, Self::HookFailed { .. })
    }

    /// Token / 工具卡 / 子代理进度：弹出窗独占该对话时主窗 `All` 订阅者不应再收。
    /// 生命周期边沿（started/completed/failed/cancelled）和审批询问仍给主窗，侧栏生成中指示才准。
    fn is_high_frequency(&self) -> bool {
        matches!(
            self,
            Self::TextDelta { .. }
                | Self::TextSegmentReplaced { .. }
                | Self::ReasoningDelta { .. }
                | Self::StreamAttemptDiscarded { .. }
                | Self::ToolUpdated { .. }
                | Self::SubagentUpdated { .. }
                | Self::ContextUsageUpdated { .. }
                | Self::CompactionUpdated { .. }
                | Self::TodoUpdated { .. }
                | Self::PlanUpdated { .. }
                | Self::StatusNoteUpdated { .. }
                | Self::CliConnectionUpdated { .. }
                | Self::QueuedTextsRestored { .. }
                | Self::HookFailed { .. }
        )
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, TS, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[ts(rename_all = "camelCase")]
pub struct ChatRunEventEnvelope {
    #[ts(type = "typeof CHAT_PROTOCOL_VERSION")]
    pub protocol_version: u32,
    #[ts(type = "\"run\"")]
    pub scope: ChatProtocolScope,
    pub conversation_id: String,
    pub run_id: String,
    pub message_id: String,
    pub seq: u64,
    pub base_revision: u64,
    #[serde(flatten)]
    #[ts(flatten)]
    pub event: ChatRunEvent,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, TS, PartialEq)]
#[serde(
    tag = "type",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
#[ts(tag = "type", rename_all = "snake_case")]
pub enum ChatConversationEvent {
    TurnModelUpdated {
        message_id: String,
        turn_model: crate::chat::types::TurnModel,
    },
    SubagentActivityAdded,
    TitleUpdated {
        title: String,
    },
    ContextUpdated {
        context_state: ChatContextStatePayload,
    },
    TodoUpdated {
        todo_state: ChatTodoStatePayload,
    },
    PlanUpdated {
        plan_state: ChatPlanStatePayload,
    },
    GoalUpdated {
        goal_state: Option<ChatGoalStatePayload>,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, TS, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[ts(rename_all = "camelCase")]
pub struct ChatConversationEventEnvelope {
    #[ts(type = "typeof CHAT_PROTOCOL_VERSION")]
    pub protocol_version: u32,
    #[ts(type = "\"conversation\"")]
    pub scope: ChatProtocolScope,
    pub conversation_id: String,
    pub revision: u64,
    #[serde(flatten)]
    #[ts(flatten)]
    pub event: ChatConversationEvent,
}

#[derive(Debug, Clone, Serialize, JsonSchema, TS, PartialEq)]
#[serde(untagged)]
#[ts(untagged)]
pub enum ChatProtocolEvent {
    Run(ChatRunEventEnvelope),
    Conversation(ChatConversationEventEnvelope),
}

impl ChatProtocolEvent {
    fn conversation_id(&self) -> &str {
        match self {
            Self::Run(event) => &event.conversation_id,
            Self::Conversation(event) => &event.conversation_id,
        }
    }

    fn is_high_frequency(&self) -> bool {
        match self {
            Self::Run(event) => event.event.is_high_frequency(),
            Self::Conversation(_) => true,
        }
    }
}

/// 协议通道过滤：主聊天窗订全部；弹出窗只订自己那条对话。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChatProtocolFilter {
    All,
    Conversation(String),
}

impl ChatProtocolFilter {
    /// `exclusive_live`：此刻已有窗口以 `Conversation(id)` 订了这条对话。
    /// 不能用「弹出窗是否存在」代替——窗口已建但通道订成 `All`、或 Channel 已死时，
    /// 再按窗口集合跳过 All 会把 token 投进黑洞，弹出窗表现为生成直接断。
    pub fn accepts(
        &self,
        conversation_id: &str,
        high_frequency: bool,
        exclusive_live: bool,
    ) -> bool {
        match self {
            Self::Conversation(id) => id == conversation_id,
            Self::All => !(high_frequency && exclusive_live),
        }
    }
}

pub struct ChatProtocolSubscriber {
    pub filter: ChatProtocolFilter,
    pub channel: tauri::ipc::Channel<ChatProtocolEvent>,
}

/// Owns replay state and live window subscriptions. No protocol map or lock is
/// exposed through the application composition root.
#[derive(Default)]
pub(crate) struct ChatProtocolState {
    hub: Mutex<ChatProtocolHub>,
    wait_changed: tokio::sync::Notify,
    subscribers: Mutex<HashMap<String, ChatProtocolSubscriber>>,
}

impl ChatProtocolState {
    fn hub(&self) -> std::sync::MutexGuard<'_, ChatProtocolHub> {
        self.hub.lock().unwrap_or_else(|error| error.into_inner())
    }

    fn sync(&self, request: &ChatSyncRequest) -> Result<ChatSyncResult, String> {
        let mut hub = self.hub();
        let mut result = hub.sync(request);
        let mut readers = Vec::new();
        for run in &mut result.runs {
            if let ChatRunSync::Snapshot { snapshot } = run {
                if let Some(journal) = hub
                    .runs
                    .get(&snapshot.run_id)
                    .and_then(|run| run.journal.as_ref())
                {
                    readers.push((journal.text_reader()?, snapshot));
                }
            }
        }
        drop(hub);
        for (reader, snapshot) in readers {
            reader.restore(snapshot)?;
        }
        Ok(result)
    }

    fn subscribers(&self) -> std::sync::MutexGuard<'_, HashMap<String, ChatProtocolSubscriber>> {
        self.subscribers
            .lock()
            .unwrap_or_else(|error| error.into_inner())
    }

    pub(crate) fn single_running_id(&self, conversation_id: &str) -> Option<String> {
        self.single_running(conversation_id, |run| run.run_id.clone())
    }

    pub(crate) fn single_running<T>(
        &self,
        conversation_id: &str,
        read: impl FnOnce(&ChatRunSnapshot) -> T,
    ) -> Option<T> {
        let hub = self.hub();
        let mut runs = hub.runs.values().filter(|run| {
            run.snapshot.conversation_id == conversation_id
                && run.snapshot.status == ChatRunStatus::Running
        });
        let run = &runs.next()?.snapshot;
        runs.next().is_none().then(|| read(run))
    }

    pub(super) fn checkpoint_compaction(
        &self,
        conversation: &str,
        run_id: &str,
        checkpoint: &super::stream_journal::CompactionCheckpoint,
    ) -> Result<(), String> {
        self.hub()
            .runs
            .get_mut(run_id)
            .filter(|run| {
                run.snapshot.conversation_id == conversation
                    && run.snapshot.status == ChatRunStatus::Running
            })
            .and_then(|run| run.journal.as_mut())
            .ok_or("Compaction requires the active reply journal")?
            .record_compaction(checkpoint)
    }

    /// Images from the shared MCP server are delivered with the owning CLI reply,
    /// including when the CLI omits tool results from its event stream.
    pub(crate) fn publish_cli_artifacts(
        &self,
        conversation: &str,
        run_id: &str,
        publish: impl FnOnce() -> Result<Vec<crate::mcp::types::ChatToolArtifact>, String>,
    ) -> Result<Vec<crate::mcp::types::ChatToolArtifact>, String> {
        let mut hub = self.hub();
        let run = hub
            .runs
            .get_mut(run_id)
            .filter(|run| {
                run.snapshot.conversation_id == conversation
                    && run.snapshot.status == ChatRunStatus::Running
            })
            .filter(|run| run.cli_artifacts.is_some())
            .ok_or("The Kivio turn ended before image delivery")?;
        let files = publish()?;
        if let Some(journal) = run.journal.as_mut() {
            journal.record_artifacts(&files)?;
        }
        run.cli_artifacts
            .as_mut()
            .expect("artifacts still attached")
            .extend(files.iter().cloned());
        Ok(files)
    }

    pub(crate) fn take_cli_artifacts(
        &self,
        run_id: &str,
    ) -> Vec<crate::mcp::types::ChatToolArtifact> {
        self.hub()
            .runs
            .get_mut(run_id)
            .and_then(|run| run.cli_artifacts.take())
            .unwrap_or_default()
    }

    pub(crate) fn stage_cli_message(
        &self,
        conversation: &str,
        run_id: &str,
        record: super::ToolCallRecord,
    ) -> Result<(), String> {
        let mut hub = self.hub();
        let run = hub
            .runs
            .get_mut(run_id)
            .filter(|run| {
                run.snapshot.conversation_id == conversation
                    && run.snapshot.status == ChatRunStatus::Running
                    && run.cli_messages.is_some()
            })
            .ok_or("The Kivio turn ended before message delivery")?;
        if let Some(journal) = run.journal.as_mut() {
            journal.record_host_message(&record)?;
        }
        run.cli_messages
            .as_mut()
            .expect("messages still attached")
            .push(record);
        Ok(())
    }

    pub(crate) fn take_cli_messages(&self, run_id: &str) -> Vec<super::ToolCallRecord> {
        self.hub()
            .runs
            .get_mut(run_id)
            .and_then(|run| run.cli_messages.take())
            .unwrap_or_default()
    }

    pub(crate) fn run_status(
        &self,
        conversation_id: &str,
        run_id: &str,
    ) -> Option<(ChatRunStatus, String)> {
        let hub = self.hub();
        let snapshot = &hub.runs.get(run_id)?.snapshot;
        (snapshot.conversation_id == conversation_id)
            .then(|| (snapshot.status.clone(), snapshot.message_id.clone()))
    }

    pub(crate) fn has_pending_input(&self, thread: &str) -> bool {
        self.hub().runs.values().any(|r| {
            r.snapshot.conversation_id == thread
                && r.snapshot.status == ChatRunStatus::Running
                && !r.snapshot.pending_interactions.is_empty()
        })
    }

    pub(crate) fn running_ids(&self) -> Vec<(String, String)> {
        self.hub()
            .runs
            .values()
            .filter(|run| run.snapshot.status == ChatRunStatus::Running)
            .map(|run| {
                (
                    run.snapshot.conversation_id.clone(),
                    run.snapshot.run_id.clone(),
                )
            })
            .collect()
    }

    pub(crate) fn has_pending_interaction(
        &self,
        conversation_id: &str,
        matches: impl Fn(&ChatPendingInteractionSnapshot) -> bool,
    ) -> bool {
        self.hub().runs.values().any(|run| {
            let snapshot = &run.snapshot;
            snapshot.conversation_id == conversation_id
                && snapshot.status == ChatRunStatus::Running
                && snapshot.pending_interactions.iter().any(&matches)
        })
    }

    pub(crate) async fn wait_for_human_input(&self, thread: &str) {
        loop {
            let changed = self.wait_changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            if self.has_pending_input(thread) {
                return;
            }
            changed.await;
        }
    }

    pub(crate) fn run_has_tool(&self, conversation_id: &str, run_id: &str, tool_id: &str) -> bool {
        let hub = self.hub();
        hub.runs
            .get(run_id)
            .filter(|run| run.snapshot.conversation_id == conversation_id)
            .is_some_and(|run| run.snapshot.tools.iter().any(|tool| tool.id == tool_id))
    }

    pub(crate) async fn wait_for_steer_or_run_end(
        &self,
        conversation_id: &str,
        run_id: &str,
        steer_tool_id: &str,
    ) -> bool {
        loop {
            let changed = self.wait_changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            let (has_tool, still_running) = {
                let hub = self.hub();
                match hub
                    .runs
                    .get(run_id)
                    .filter(|r| r.snapshot.conversation_id == conversation_id)
                {
                    Some(run) => (
                        run.snapshot.tools.iter().any(|t| t.id == steer_tool_id),
                        run.snapshot.status == ChatRunStatus::Running,
                    ),
                    None => (false, false),
                }
            };
            if has_tool {
                return true;
            }
            if !still_running {
                return false;
            }
            changed.await;
        }
    }

    pub(crate) async fn wait_run(
        &self,
        conversation_id: &str,
        run_id: &str,
    ) -> Result<(ChatRunStatus, String), String> {
        loop {
            let done = self.wait_changed.notified();
            tokio::pin!(done);
            done.as_mut().enable();
            let result = self
                .run_status(conversation_id, run_id)
                .ok_or("The run is not retained in this thread")?;
            if result.0 != ChatRunStatus::Running {
                return Ok(result);
            }
            done.await;
        }
    }

    pub(crate) fn running_snapshot(
        &self,
        conversation_id: &str,
        run_id: &str,
        message_id: &str,
    ) -> Option<ChatRunSnapshot> {
        self.hub()
            .running_snapshot(conversation_id, run_id, message_id)
            .cloned()
    }
}

pub fn matching_subscriber_labels(
    subscribers: &HashMap<String, ChatProtocolSubscriber>,
    conversation_id: &str,
    high_frequency: bool,
) -> Vec<String> {
    labels_matching_filters(
        subscribers
            .iter()
            .map(|(label, subscriber)| (label.as_str(), &subscriber.filter)),
        conversation_id,
        high_frequency,
    )
}

fn labels_matching_filters<'a>(
    entries: impl IntoIterator<Item = (&'a str, &'a ChatProtocolFilter)>,
    conversation_id: &str,
    high_frequency: bool,
) -> Vec<String> {
    let entries: Vec<_> = entries.into_iter().collect();
    let exclusive_live = entries.iter().any(|(_, filter)| {
        matches!(filter, ChatProtocolFilter::Conversation(id) if id == conversation_id)
    });
    entries
        .into_iter()
        .filter(|(_, filter)| filter.accepts(conversation_id, high_frequency, exclusive_live))
        .map(|(label, _)| label.to_string())
        .collect()
}

pub fn unsubscribe_label(state: &AppState, label: &str) {
    state.chat_protocol().subscribers().remove(label);
}

impl<'de> Deserialize<'de> for ChatProtocolEvent {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct RawRunEnvelope {
            protocol_version: u32,
            scope: ChatProtocolScope,
            conversation_id: String,
            run_id: String,
            message_id: String,
            seq: u64,
            base_revision: u64,
            #[serde(flatten)]
            event: ChatRunEvent,
        }

        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct RawConversationEnvelope {
            protocol_version: u32,
            scope: ChatProtocolScope,
            conversation_id: String,
            revision: u64,
            #[serde(flatten)]
            event: ChatConversationEvent,
        }

        let value = Value::deserialize(deserializer)?;
        let scope = value
            .get("scope")
            .and_then(Value::as_str)
            .ok_or_else(|| serde::de::Error::custom("chat protocol scope is missing"))?;
        let event = match scope {
            "run" => {
                let raw: RawRunEnvelope =
                    serde_json::from_value(value.clone()).map_err(serde::de::Error::custom)?;
                if raw.protocol_version != CHAT_PROTOCOL_VERSION {
                    return Err(serde::de::Error::custom(format!(
                        "chat protocol version mismatch: expected {}, received {}",
                        CHAT_PROTOCOL_VERSION, raw.protocol_version
                    )));
                }
                if raw.scope != ChatProtocolScope::Run {
                    return Err(serde::de::Error::custom("invalid run scope"));
                }
                Self::Run(ChatRunEventEnvelope {
                    protocol_version: raw.protocol_version,
                    scope: raw.scope,
                    conversation_id: raw.conversation_id,
                    run_id: raw.run_id,
                    message_id: raw.message_id,
                    seq: raw.seq,
                    base_revision: raw.base_revision,
                    event: raw.event,
                })
            }
            "conversation" => {
                let raw: RawConversationEnvelope =
                    serde_json::from_value(value.clone()).map_err(serde::de::Error::custom)?;
                if raw.protocol_version != CHAT_PROTOCOL_VERSION {
                    return Err(serde::de::Error::custom(format!(
                        "chat protocol version mismatch: expected {}, received {}",
                        CHAT_PROTOCOL_VERSION, raw.protocol_version
                    )));
                }
                if raw.scope != ChatProtocolScope::Conversation {
                    return Err(serde::de::Error::custom("invalid conversation scope"));
                }
                Self::Conversation(ChatConversationEventEnvelope {
                    protocol_version: raw.protocol_version,
                    scope: raw.scope,
                    conversation_id: raw.conversation_id,
                    revision: raw.revision,
                    event: raw.event,
                })
            }
            _ => return Err(serde::de::Error::custom("unknown chat protocol scope")),
        };
        let canonical = serde_json::to_value(&event).map_err(serde::de::Error::custom)?;
        if canonical != value {
            return Err(serde::de::Error::custom(
                "chat protocol event contains unknown or non-canonical fields",
            ));
        }
        Ok(event)
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema, TS, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
#[ts(rename_all = "snake_case")]
pub enum ChatRunStatus {
    Running,
    Completed,
    Failed,
    Cancelled,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, TS, PartialEq)]
#[serde(
    tag = "type",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
#[ts(tag = "type", rename_all = "snake_case")]
pub enum ChatSubagentSnapshot {
    SubagentUpdated {
        parent_tool_call_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        external_session_id: Option<String>,
        task_id: String,
        name: String,
        model: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        generation: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        child_run_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        progress: Option<Value>,
        depth: u8,
        status: String,
        preview: Option<String>,
        steps: Vec<String>,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, TS, PartialEq)]
#[serde(
    tag = "type",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
#[ts(tag = "type", rename_all = "snake_case")]
pub enum ChatCompactionSnapshot {
    CompactionUpdated {
        phase: String,
        trigger: Option<String>,
        boundary: Option<ChatCompactionBoundaryPayload>,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, TS, PartialEq)]
#[serde(
    tag = "type",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
#[ts(tag = "type", rename_all = "snake_case")]
pub enum ChatPendingInteractionSnapshot {
    SessionConsentRequested,
    ToolApprovalRequested {
        interaction_id: String,
        tool_call_id: String,
        name: String,
        source: String,
        server_id: Option<String>,
        target: Option<String>,
        arguments_preview: String,
        sensitivity: String,
    },
    UserPromptRequested {
        interaction_id: String,
        tool_call_id: String,
        name: String,
        source: String,
        prompt: ChatAskUserPromptPayload,
        #[ts(type = "unknown")]
        structured_content: Option<Value>,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, TS, PartialEq, Eq)]
#[serde(
    tag = "type",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
#[ts(tag = "type", rename_all = "snake_case")]
pub enum ChatWarningSnapshot {
    HookFailed {
        hook_name: String,
        event: String,
        message: String,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, TS, PartialEq, Eq)]
#[serde(
    tag = "type",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
#[ts(tag = "type", rename_all = "snake_case")]
pub enum ChatTerminalSnapshot {
    RunCompleted {
        full: String,
        conversation_revision: u64,
    },
    RunFailed {
        error: String,
        full: String,
        conversation_revision: u64,
    },
    RunCancelled {
        full: String,
        conversation_revision: u64,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, TS, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[ts(rename_all = "camelCase")]
pub struct ChatRunSnapshot {
    #[ts(type = "typeof CHAT_PROTOCOL_VERSION")]
    pub protocol_version: u32,
    pub conversation_id: String,
    pub run_id: String,
    pub message_id: String,
    pub last_seq: u64,
    pub base_revision: u64,
    pub recovery: Option<ChatRunRecoveryMetadata>,
    pub status: ChatRunStatus,
    pub content: String,
    pub reasoning: String,
    pub segments: Vec<ChatSegmentPayload>,
    pub tools: Vec<ChatToolPayload>,
    pub context_usage: Option<ChatContextUsagePayload>,
    pub subagents: Vec<ChatSubagentSnapshot>,
    pub compaction: Option<ChatCompactionSnapshot>,
    pub todo_state: Option<ChatTodoStatePayload>,
    pub plan_state: Option<ChatPlanStatePayload>,
    pub pending_interactions: Vec<ChatPendingInteractionSnapshot>,
    pub warnings: Vec<ChatWarningSnapshot>,
    /// 流状态行上的瞬态一行字（上游重试等）。见 `ChatRunEvent::StatusNoteUpdated`。
    pub status_note: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub retry_status: Option<ChatRetryStatusPayload>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub cli_connecting_agent: Option<String>,
    pub terminal: Option<ChatTerminalSnapshot>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, TS, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[ts(rename_all = "camelCase")]
pub struct ChatRunCursor {
    pub run_id: String,
    pub last_seq: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, TS, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[ts(rename_all = "camelCase")]
pub struct ChatHistoryCursor {
    pub revision: u64,
    pub source: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, TS, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[ts(rename_all = "camelCase")]
pub struct ChatRevisionPatch {
    pub revision: u64,
    pub updated_at: i64,
    pub events: Vec<ChatConversationEvent>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, TS, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[ts(rename_all = "camelCase")]
pub struct ChatHistoryReplay {
    pub after: ChatHistoryCursor,
    pub through: ChatHistoryCursor,
    pub patches: Vec<ChatRevisionPatch>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, TS, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[ts(rename_all = "camelCase")]
pub struct ChatSyncRequest {
    #[ts(type = "typeof CHAT_PROTOCOL_VERSION")]
    pub protocol_version: u32,
    pub conversation_id: String,
    pub cursors: Vec<ChatRunCursor>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub after: Option<ChatHistoryCursor>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, TS, PartialEq)]
#[serde(
    tag = "kind",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
#[ts(tag = "kind", rename_all = "snake_case")]
pub enum ChatRunSync {
    Events {
        run_id: String,
        from_seq: u64,
        through_seq: u64,
        events: Vec<ChatRunEventEnvelope>,
    },
    Snapshot {
        snapshot: ChatRunSnapshot,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, TS, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[ts(rename_all = "camelCase")]
pub struct ChatSyncResult {
    #[ts(type = "typeof CHAT_PROTOCOL_VERSION")]
    pub protocol_version: u32,
    pub conversation_revision: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub history_replay: Option<ChatHistoryReplay>,
    pub missing_run_ids: Vec<String>,
    pub runs: Vec<ChatRunSync>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PendingDeltaKind {
    Text,
    Reasoning,
}

/// 合帧缓冲：还没入库（没有 seq、不在 replay/snapshot 里）的流式增量。
/// 只有「同 kind + 段 payload 完全相等」的连续 delta 会并进来，所以冲刷时
/// 折叠结果与逐条入库逐字节一致。
#[derive(Debug)]
struct PendingDelta {
    kind: PendingDeltaKind,
    delta: String,
    segment: Option<ChatSegmentPayload>,
    buffered_at: Instant,
}

impl PendingDelta {
    fn into_event(self) -> ChatRunEvent {
        match self.kind {
            PendingDeltaKind::Text => ChatRunEvent::TextDelta {
                delta: self.delta,
                segment: self.segment,
            },
            PendingDeltaKind::Reasoning => ChatRunEvent::ReasoningDelta {
                delta: self.delta,
                segment: self.segment,
            },
        }
    }
}

struct RunState {
    journal: Option<super::stream_journal::StreamJournal>,
    journal_failed: bool,
    cli_artifacts: Option<Vec<crate::mcp::types::ChatToolArtifact>>,
    cli_messages: Option<Vec<super::ToolCallRecord>>,
    snapshot: ChatRunSnapshot,
    replay: VecDeque<(usize, ChatRunEventEnvelope)>,
    replay_bytes: usize,
    terminal_at: Option<Instant>,
    pending_delta: Option<PendingDelta>,
    /// 已有一个延迟冲刷任务在飞，别再叠加计时器。
    flush_scheduled: bool,
}

#[derive(Default)]
pub struct ChatProtocolHub {
    runs: HashMap<String, RunState>,
}

impl ChatProtocolHub {
    /// The live run that dispatched a sub-agent: its own run, or the live run whose
    /// message holds the dispatching `task` call. Lifecycle events never move into a
    /// later, unrelated run; once the dispatching turn ended there is no live owner.
    fn dispatching_run(
        &self,
        conversation_id: &str,
        origin_run_id: &str,
        dispatch_call: &str,
    ) -> Option<String> {
        self.runs
            .values()
            .filter(|run| {
                run.snapshot.conversation_id == conversation_id && run.terminal_at.is_none()
            })
            .find(|run| {
                run.snapshot.run_id == origin_run_id
                    || run
                        .snapshot
                        .tools
                        .iter()
                        .any(|tool| tool.id == dispatch_call)
                    || run
                        .snapshot
                        .segments
                        .iter()
                        .any(|item| item.tool_call_id.as_deref() == Some(dispatch_call))
            })
            .map(|run| run.snapshot.run_id.clone())
    }

    /// Read the authoritative, already folded tool records of this exact live run.
    /// Goal validation must not wait for the assistant's final message to be saved.
    pub(crate) fn running_snapshot(
        &self,
        conversation_id: &str,
        run_id: &str,
        message_id: &str,
    ) -> Option<&ChatRunSnapshot> {
        let snapshot = &self.runs.get(run_id)?.snapshot;
        (snapshot.status == ChatRunStatus::Running
            && snapshot.conversation_id == conversation_id
            && snapshot.message_id == message_id)
            .then_some(snapshot)
    }

    fn running_group_keys(&self) -> std::collections::HashSet<(&str, &str)> {
        self.runs
            .values()
            .filter(|run| run.terminal_at.is_none())
            .filter_map(|run| Self::group_recovery_key(&run.snapshot))
            .collect()
    }

    fn group_recovery_key(snapshot: &ChatRunSnapshot) -> Option<(&str, &str)> {
        snapshot
            .recovery
            .as_ref()
            .filter(|group| group.active_arm_count.unwrap_or(group.group_size) > 1)
            .map(|group| (snapshot.conversation_id.as_str(), group.group_id.as_str()))
    }

    fn prune(&mut self) {
        let now = Instant::now();
        let mut completed: Vec<_> = self
            .runs
            .iter()
            .filter_map(|(id, run)| run.terminal_at.map(|at| (id, run, at)))
            .collect();
        let expired = |at| now.duration_since(at) > COMPLETED_RUN_TTL;
        if completed.len() <= MAX_COMPLETED_RUNS && !completed.iter().any(|(_, _, at)| expired(*at))
        {
            return;
        }

        // A settled arm remains part of the recoverable state while a sibling runs.
        let live_groups = self.running_group_keys();
        completed.retain(|(_, run, _)| {
            !Self::group_recovery_key(&run.snapshot).is_some_and(|key| live_groups.contains(&key))
        });
        completed.sort_by_key(|(_, _, at)| *at);
        let overflow = completed.len().saturating_sub(MAX_COMPLETED_RUNS);
        let remove: Vec<_> = completed
            .into_iter()
            .enumerate()
            .take_while(|(index, (_, _, at))| *index < overflow || expired(*at))
            .map(|(_, (id, _, _))| id.clone())
            .collect();
        for id in remove {
            self.runs.remove(&id);
        }
    }

    #[cfg(test)]
    pub(crate) fn register(
        &mut self,
        conversation_id: &str,
        run_id: &str,
        message_id: &str,
        base_revision: u64,
    ) -> Option<ChatRunEventEnvelope> {
        self.register_with_recovery(conversation_id, run_id, message_id, base_revision, None)
    }

    fn register_with_recovery(
        &mut self,
        conversation_id: &str,
        run_id: &str,
        message_id: &str,
        base_revision: u64,
        recovery: Option<ChatRunRecoveryMetadata>,
    ) -> Option<ChatRunEventEnvelope> {
        self.prune();
        if self.runs.contains_key(run_id) {
            return None;
        }
        let snapshot = empty_run_snapshot(
            conversation_id,
            run_id,
            message_id,
            base_revision,
            recovery.clone(),
        );
        self.runs.insert(
            run_id.to_string(),
            RunState {
                journal: None,
                journal_failed: false,
                cli_artifacts: Some(Vec::new()),
                cli_messages: Some(Vec::new()),
                snapshot,
                replay: VecDeque::new(),
                replay_bytes: 0,
                terminal_at: None,
                pending_delta: None,
                flush_scheduled: false,
            },
        );
        self.push(run_id, ChatRunEvent::RunStarted { recovery })
            .ok()
    }

    pub(crate) fn push(
        &mut self,
        run_id: &str,
        event: ChatRunEvent,
    ) -> Result<ChatRunEventEnvelope, String> {
        let run = self
            .runs
            .get_mut(run_id)
            .ok_or_else(|| format!("chat protocol run is not registered: {run_id}"))?;
        // HookFailed 是旁路警告（对齐 Pi 的 extension_error），不该被 run 封口绑死。
        // agent_end 脚本常常在 finish_run 之后才跑完；其它内容事件仍拒绝。
        if run.terminal_at.is_some() && !event.is_hook_failed() {
            return Err(format!("chat protocol run is already terminal: {run_id}"));
        }
        // Explicit host messages were committed when the host accepted delivery.
        let staged = matches!(&event, ChatRunEvent::ToolUpdated { tool }
            if run.cli_messages.as_ref().is_some_and(|items| items.iter().any(|item| item.id == tool.id)));
        let first_journal_failure = !run.journal_failed
            && run.journal.as_mut().is_some_and(|journal| {
                journal.has_failed() || (!staged && journal.record_event(&event).is_err())
            });
        if first_journal_failure {
            run.journal_failed = true;
            run.pending_delta = None;
        }
        let event = if run.journal_failed {
            match event {
                // A committed complete reply can still win a race with cancellation.
                ChatRunEvent::RunCompleted { .. } if run.journal.is_none() => event,
                _ if event.is_terminal() => journal_failure_event(run),
                _ if first_journal_failure => journal_failure_note(),
                _ => return Err("Run history journal is unavailable".into()),
            }
        } else {
            event
        };
        let seq = run.snapshot.last_seq.saturating_add(1);
        let envelope = ChatRunEventEnvelope {
            protocol_version: CHAT_PROTOCOL_VERSION,
            scope: ChatProtocolScope::Run,
            conversation_id: run.snapshot.conversation_id.clone(),
            run_id: run.snapshot.run_id.clone(),
            message_id: run.snapshot.message_id.clone(),
            seq,
            base_revision: run.snapshot.base_revision,
            event,
        };
        fold_snapshot(&mut run.snapshot, &envelope.event, false);
        run.snapshot.last_seq = seq;
        if envelope.event.is_terminal() {
            run.terminal_at = Some(Instant::now());
            run.journal = None;
        }
        let bytes = replay_bytes_estimate(&envelope);
        if bytes > MAX_REPLAY_BYTES {
            // This sequence can only be recovered from a snapshot. Skip
            // cloning a payload that would evict itself and all older events.
            run.replay.clear();
            run.replay_bytes = 0;
        } else {
            run.replay.push_back((bytes, envelope.clone()));
            run.replay_bytes = run.replay_bytes.saturating_add(bytes);
        }
        while run.replay.len() > MAX_REPLAY_EVENTS || run.replay_bytes > MAX_REPLAY_BYTES {
            if let Some((removed, _)) = run.replay.pop_front() {
                run.replay_bytes = run.replay_bytes.saturating_sub(removed);
            } else {
                break;
            }
        }
        if envelope.event.is_terminal() {
            self.prune();
        }
        Ok(envelope)
    }

    /// 把该 run 的合帧缓冲作为一条正式事件入库（拿 seq、进 replay/snapshot），
    /// 返回待 emit 的 envelope。没有缓冲或 run 已不在时是 no-op。
    fn flush_pending_delta(&mut self, run_id: &str) -> Option<ChatRunEventEnvelope> {
        let pending = self.runs.get_mut(run_id)?.pending_delta.take()?;
        self.push(run_id, pending.into_event()).ok()
    }

    /// 尝试把一条流式 delta 并入合帧缓冲。`Err` 把 delta 原样退回，让调用方走常规
    /// `push`——run 不存在 / 已终态的错误信息是 push 的对外契约，不在这里复刻。
    /// `Ok` 返回（需要立即 emit 的已入库事件, 是否要调度一次延迟冲刷）。
    fn buffer_delta(
        &mut self,
        run_id: &str,
        pending: PendingDelta,
    ) -> Result<(Vec<ChatRunEventEnvelope>, bool), PendingDelta> {
        let now = pending.buffered_at;
        let (previous, flush_now, schedule_flush) = {
            let Some(run) = self.runs.get_mut(run_id) else {
                return Err(pending);
            };
            if run.terminal_at.is_some() {
                return Err(pending);
            }
            let previous = match run.pending_delta.as_mut() {
                Some(current)
                    if current.kind == pending.kind && current.segment == pending.segment =>
                {
                    current.delta.push_str(&pending.delta);
                    None
                }
                // 段位或种类切换：旧缓冲先按原顺序入库，再另起新缓冲。
                _ => {
                    let previous = run.pending_delta.take();
                    run.pending_delta = Some(pending);
                    previous
                }
            };
            let current = run
                .pending_delta
                .as_ref()
                .expect("pending delta was just set");
            let flush_now = current.delta.len() >= DELTA_COALESCE_MAX_BYTES
                || now.duration_since(current.buffered_at) >= DELTA_COALESCE_WINDOW;
            let schedule_flush = !flush_now && !run.flush_scheduled;
            if schedule_flush {
                run.flush_scheduled = true;
            }
            (previous, flush_now, schedule_flush)
        };
        let mut envelopes = Vec::new();
        if let Some(previous) = previous {
            if let Ok(envelope) = self.push(run_id, previous.into_event()) {
                envelopes.push(envelope);
            }
        }
        if flush_now {
            if let Some(envelope) = self.flush_pending_delta(run_id) {
                envelopes.push(envelope);
            }
        }
        Ok((envelopes, schedule_flush))
    }

    fn sync(&mut self, request: &ChatSyncRequest) -> ChatSyncResult {
        self.prune();
        let cursors: HashMap<_, _> = request
            .cursors
            .iter()
            .map(|cursor| (cursor.run_id.as_str(), cursor.last_seq))
            .collect();
        let known_run_ids: std::collections::HashSet<_> = self
            .runs
            .values()
            .filter(|run| run.snapshot.conversation_id == request.conversation_id)
            .map(|run| run.snapshot.run_id.as_str())
            .collect();
        let missing_run_ids = request
            .cursors
            .iter()
            .filter(|cursor| !known_run_ids.contains(cursor.run_id.as_str()))
            .map(|cursor| cursor.run_id.clone())
            .collect();
        // A window can subscribe between two terminals of the same fan-out.
        // Recover the settled siblings of a still-running group alongside its live arms.
        let running_groups = self.running_group_keys();
        let mut runs = Vec::new();
        for run in self
            .runs
            .values()
            .filter(|run| run.snapshot.conversation_id == request.conversation_id)
        {
            let Some(last_seq) = cursors.get(run.snapshot.run_id.as_str()).copied() else {
                if run.terminal_at.is_none()
                    || Self::group_recovery_key(&run.snapshot)
                        .is_some_and(|key| running_groups.contains(&key))
                {
                    runs.push(ChatRunSync::Snapshot {
                        snapshot: run.snapshot.clone(),
                    });
                }
                continue;
            };
            let cursor_has_gap = last_seq > run.snapshot.last_seq
                || match run.replay.front() {
                    Some((_, first_available)) => last_seq.saturating_add(1) < first_available.seq,
                    None => last_seq < run.snapshot.last_seq,
                };
            if cursor_has_gap {
                runs.push(ChatRunSync::Snapshot {
                    snapshot: run.snapshot.clone(),
                });
                continue;
            }
            let events: Vec<_> = run
                .replay
                .iter()
                .filter(|(_, event)| event.seq > last_seq)
                .map(|(_, event)| event.clone())
                .collect();
            runs.push(ChatRunSync::Events {
                run_id: run.snapshot.run_id.clone(),
                from_seq: last_seq.saturating_add(1),
                through_seq: run.snapshot.last_seq,
                events,
            });
        }
        ChatSyncResult {
            protocol_version: CHAT_PROTOCOL_VERSION,
            conversation_revision: None,
            history_replay: None,
            missing_run_ids,
            runs,
        }
    }

    fn withdraw_tool_approval(&mut self, interaction_id: &str) -> Option<ChatRunEventEnvelope> {
        let run_id = self.runs.iter().find_map(|(run_id, run)| {
            run.snapshot
                .pending_interactions
                .iter()
                .any(|event| {
                    matches!(
                        event,
                        ChatPendingInteractionSnapshot::ToolApprovalRequested {
                            interaction_id: pending_id,
                            ..
                        } if pending_id == interaction_id
                    )
                })
                .then(|| run_id.clone())
        })?;
        self.push(
            &run_id,
            ChatRunEvent::ToolApprovalWithdrawn {
                interaction_id: interaction_id.to_string(),
            },
        )
        .ok()
    }

    fn resolve_session_consent(&mut self, run_id: &str) {
        let Some(run) = self.runs.get_mut(run_id) else {
            return;
        };
        run.snapshot.pending_interactions.retain(|pending| {
            !matches!(
                pending,
                ChatPendingInteractionSnapshot::SessionConsentRequested
            )
        });
    }

    fn resolve_user_prompt(
        &mut self,
        run_id: &str,
        interaction_id: &str,
    ) -> Option<ChatRunEventEnvelope> {
        let pending = self
            .runs
            .get(run_id)?
            .snapshot
            .pending_interactions
            .iter()
            .any(|pending| {
                matches!(pending, ChatPendingInteractionSnapshot::UserPromptRequested {
                interaction_id: pending_id, ..
            } if pending_id == interaction_id)
            });
        if !pending {
            return None;
        }
        self.push(
            run_id,
            ChatRunEvent::UserPromptResolved {
                interaction_id: interaction_id.to_string(),
            },
        )
        .ok()
    }
}

pub(crate) fn truncate_stream_tail(text: &mut String, chars: u32) {
    let keep = text.chars().count().saturating_sub(chars as usize);
    let end = text
        .char_indices()
        .nth(keep)
        .map_or(text.len(), |(index, _)| index);
    text.truncate(end);
}

pub(super) fn empty_run_snapshot(
    conversation_id: &str,
    run_id: &str,
    message_id: &str,
    base_revision: u64,
    recovery: Option<ChatRunRecoveryMetadata>,
) -> ChatRunSnapshot {
    ChatRunSnapshot {
        protocol_version: CHAT_PROTOCOL_VERSION,
        conversation_id: conversation_id.to_string(),
        run_id: run_id.to_string(),
        message_id: message_id.to_string(),
        last_seq: 0,
        base_revision,
        recovery,
        status: ChatRunStatus::Running,
        content: String::new(),
        reasoning: String::new(),
        segments: Vec::new(),
        tools: Vec::new(),
        context_usage: None,
        subagents: Vec::new(),
        compaction: None,
        todo_state: None,
        plan_state: None,
        pending_interactions: Vec::new(),
        warnings: Vec::new(),
        status_note: None,
        retry_status: None,
        cli_connecting_agent: None,
        terminal: None,
    }
}

pub(super) fn fold_snapshot(
    snapshot: &mut ChatRunSnapshot,
    event: &ChatRunEvent,
    recover_full: bool,
) {
    let text_limit = if recover_full {
        usize::MAX
    } else {
        SNAPSHOT_TEXT_MAX_BYTES
    };
    let segment_limit = if recover_full {
        usize::MAX
    } else {
        SNAPSHOT_SEGMENT_MAX_BYTES
    };
    match event {
        ChatRunEvent::TextDelta { delta, segment } => {
            if !delta.is_empty() {
                snapshot.status_note = None;
                snapshot.retry_status = None;
            }
            append_bounded_tail(&mut snapshot.content, delta, text_limit);
            upsert_segment(&mut snapshot.segments, segment, delta, segment_limit);
        }
        ChatRunEvent::TextSegmentReplaced {
            segment_id,
            text,
            content,
        } => {
            if let Some(segment) = snapshot
                .segments
                .iter_mut()
                .find(|segment| segment.id == *segment_id)
            {
                segment.text = Some(bounded_tail(text, segment_limit).to_owned());
                snapshot.content = bounded_tail(content, text_limit).to_owned();
            }
        }
        ChatRunEvent::ReasoningDelta { delta, segment } => {
            if !delta.is_empty() {
                snapshot.status_note = None;
                snapshot.retry_status = None;
            }
            append_bounded_tail(&mut snapshot.reasoning, delta, text_limit);
            upsert_segment(&mut snapshot.segments, segment, delta, segment_limit);
        }
        ChatRunEvent::StreamAttemptDiscarded {
            text_chars,
            reasoning_chars,
            segment_ids,
            tool_ids,
        } => {
            truncate_stream_tail(&mut snapshot.content, *text_chars);
            truncate_stream_tail(&mut snapshot.reasoning, *reasoning_chars);
            snapshot
                .segments
                .retain(|segment| !segment_ids.contains(&segment.id));
            snapshot.tools.retain(|tool| !tool_ids.contains(&tool.id));
        }
        ChatRunEvent::ToolUpdated { tool } => {
            if let Some(existing) = snapshot.tools.iter_mut().find(|item| item.id == tool.id) {
                *existing = tool.clone();
            } else {
                snapshot.tools.push(tool.clone());
            }
        }
        ChatRunEvent::SubagentUpdated {
            parent_tool_call_id,
            external_session_id,
            task_id,
            name,
            model,
            generation,
            child_run_id,
            progress,
            depth,
            status,
            preview,
            steps,
        } => {
            let update = ChatSubagentSnapshot::SubagentUpdated {
                parent_tool_call_id: parent_tool_call_id.clone(),
                external_session_id: external_session_id.clone(),
                task_id: task_id.clone(),
                name: name.clone(),
                model: model.clone(),
                generation: *generation,
                child_run_id: child_run_id.clone(),
                progress: progress.clone(),
                depth: *depth,
                status: status.clone(),
                preview: preview.clone(),
                steps: steps.clone(),
            };
            let native_task = snapshot.tools.iter().any(|tool| {
                tool.id == *parent_tool_call_id
                    && tool.source == "native"
                    && matches!(tool.name.as_str(), "task" | "native__task")
            });
            if let Some(existing) = snapshot.subagents.iter_mut().find(|pending| {
                matches!(
                    pending,
                    ChatSubagentSnapshot::SubagentUpdated {
                        parent_tool_call_id: pending_tool_id,
                        external_session_id: pending_session_id,
                        task_id: pending_id,
                        ..
                    } if pending_id == task_id && pending_tool_id == parent_tool_call_id
                        && pending_session_id == external_session_id
                )
            }) {
                let ChatSubagentSnapshot::SubagentUpdated {
                    status: previous, ..
                } = &*existing;
                if !native_task
                    || !matches!(
                        previous.as_str(),
                        "completed" | "failed" | "aborted" | "cancelled"
                    )
                {
                    *existing = update;
                }
            } else {
                snapshot.subagents.push(update);
            }
        }
        ChatRunEvent::ContextUsageUpdated { usage } => snapshot.context_usage = Some(usage.clone()),
        ChatRunEvent::CompactionUpdated {
            phase,
            trigger,
            boundary,
        } => {
            snapshot.compaction = Some(ChatCompactionSnapshot::CompactionUpdated {
                phase: phase.clone(),
                trigger: trigger.clone(),
                boundary: boundary.clone(),
            })
        }
        ChatRunEvent::TodoUpdated { todo_state } => snapshot.todo_state = Some(todo_state.clone()),
        ChatRunEvent::PlanUpdated { plan_state } => snapshot.plan_state = Some(plan_state.clone()),
        ChatRunEvent::SessionConsentRequested => snapshot
            .pending_interactions
            .push(ChatPendingInteractionSnapshot::SessionConsentRequested),
        ChatRunEvent::ToolApprovalRequested {
            interaction_id,
            tool_call_id,
            name,
            source,
            server_id,
            target,
            arguments_preview,
            sensitivity,
        } => {
            snapshot.pending_interactions.push(
                ChatPendingInteractionSnapshot::ToolApprovalRequested {
                    interaction_id: interaction_id.clone(),
                    tool_call_id: tool_call_id.clone(),
                    name: name.clone(),
                    source: source.clone(),
                    server_id: server_id.clone(),
                    target: target.clone(),
                    arguments_preview: arguments_preview.clone(),
                    sensitivity: sensitivity.clone(),
                },
            );
        }
        ChatRunEvent::UserPromptRequested {
            interaction_id,
            tool_call_id,
            name,
            source,
            prompt,
            structured_content,
        } => {
            snapshot.pending_interactions.push(
                ChatPendingInteractionSnapshot::UserPromptRequested {
                    interaction_id: interaction_id.clone(),
                    tool_call_id: tool_call_id.clone(),
                    name: name.clone(),
                    source: source.clone(),
                    prompt: prompt.clone(),
                    structured_content: structured_content.clone(),
                },
            );
        }
        ChatRunEvent::UserPromptResolved { interaction_id } => {
            snapshot.pending_interactions.retain(|pending| !matches!(pending,
                ChatPendingInteractionSnapshot::UserPromptRequested { interaction_id: pending_id, .. }
                if pending_id == interaction_id
            ));
        }
        ChatRunEvent::ToolApprovalWithdrawn { interaction_id } => {
            snapshot
                .pending_interactions
                .retain(|pending| match pending {
                    ChatPendingInteractionSnapshot::ToolApprovalRequested {
                        interaction_id: pending_id,
                        ..
                    } => pending_id != interaction_id,
                    _ => true,
                });
        }
        ChatRunEvent::HookFailed {
            hook_name,
            event,
            message,
        } => {
            snapshot.warnings.push(ChatWarningSnapshot::HookFailed {
                hook_name: hook_name.clone(),
                event: event.clone(),
                message: message.clone(),
            });
            if snapshot.warnings.len() > 20 {
                snapshot.warnings.remove(0);
            }
        }
        ChatRunEvent::StatusNoteUpdated { note, retry } => {
            snapshot.status_note = note.clone();
            snapshot.retry_status = retry.clone();
        }
        ChatRunEvent::CliConnectionUpdated { agent } => {
            snapshot.cli_connecting_agent.clone_from(agent);
        }
        ChatRunEvent::RunCompleted {
            full,
            conversation_revision,
        } => {
            snapshot.status = ChatRunStatus::Completed;
            apply_terminal_preview(&mut snapshot.content, full);
            snapshot.terminal = Some(ChatTerminalSnapshot::RunCompleted {
                full: full.clone(),
                conversation_revision: *conversation_revision,
            });
            snapshot.pending_interactions.clear();
            snapshot.status_note = None;
            snapshot.retry_status = None;
            snapshot.cli_connecting_agent = None;
        }
        ChatRunEvent::RunFailed {
            error,
            full,
            conversation_revision,
        } => {
            snapshot.status = ChatRunStatus::Failed;
            apply_terminal_preview(&mut snapshot.content, full);
            snapshot.terminal = Some(ChatTerminalSnapshot::RunFailed {
                error: error.clone(),
                full: full.clone(),
                conversation_revision: *conversation_revision,
            });
            snapshot.pending_interactions.clear();
            snapshot.status_note = None;
            snapshot.retry_status = None;
            snapshot.cli_connecting_agent = None;
        }
        ChatRunEvent::RunCancelled {
            full,
            conversation_revision,
        } => {
            snapshot.status = ChatRunStatus::Cancelled;
            apply_terminal_preview(&mut snapshot.content, full);
            snapshot.terminal = Some(ChatTerminalSnapshot::RunCancelled {
                full: full.clone(),
                conversation_revision: *conversation_revision,
            });
            snapshot.pending_interactions.clear();
            snapshot.status_note = None;
            snapshot.retry_status = None;
            snapshot.cli_connecting_agent = None;
        }
        _ => {}
    }
}

fn apply_terminal_preview(content: &mut String, preview: &str) {
    if !preview.is_empty() {
        *content = bounded_tail(preview, SNAPSHOT_TEXT_MAX_BYTES).to_owned();
    }
}

fn upsert_segment(
    segments: &mut Vec<ChatSegmentPayload>,
    segment: &Option<ChatSegmentPayload>,
    delta: &str,
    segment_limit: usize,
) {
    let Some(segment) = segment else { return };
    let existing = if segments.last().is_some_and(|tail| tail.id == segment.id) {
        Some(segments.len() - 1)
    } else {
        segments.iter().position(|item| item.id == segment.id)
    };
    let text = if let Some(index) = existing {
        let mut accumulated = segments[index].text.take().unwrap_or_default();
        append_bounded_tail(&mut accumulated, delta, segment_limit);
        accumulated
    } else {
        let base = segment.text.as_deref().unwrap_or_default();
        if base.ends_with(delta) {
            bounded_tail(base, segment_limit).to_owned()
        } else if delta.len() >= segment_limit {
            bounded_tail(delta, segment_limit).to_owned()
        } else {
            let mut text = bounded_tail(base, segment_limit - delta.len()).to_owned();
            text.push_str(delta);
            text
        }
    };
    let segment = ChatSegmentPayload {
        id: segment.id.clone(),
        kind: segment.kind.clone(),
        phase: segment.phase,
        order: segment.order,
        step_number: segment.step_number,
        round: segment.round,
        text: Some(text),
        tool_call_id: segment.tool_call_id.clone(),
    };
    let order_changed = if let Some(index) = existing {
        let order_changed = segments[index].order != segment.order;
        segments[index] = segment;
        order_changed
    } else {
        let out_of_order = segments
            .last()
            .is_some_and(|tail| tail.order > segment.order);
        segments.push(segment);
        out_of_order
    };
    if order_changed {
        segments.sort_by_key(|item| item.order);
    }
}

/// 实时协议的唯一出口。生产路径走 Tauri ipc `Channel`(点对点、保序、绕过全局事件总线,
/// 不再向每个 WebView 广播+反序列化);无人订阅时事件直接丢弃——协议本就为此设计了
/// sync/replay,前端挂载时 `chat_sync_state` 全量对账补齐。
/// 多窗口：按 label 分槽，弹出窗只收自己那条对话；仅当该对话已有活着的 `Conversation`
/// 订阅者时，才跳过主窗 All 的高频事件。按「窗口已打开」跳过会在通道未订上/已死时黑洞。
/// debug 构建额外广播到全局事件总线,喂 chat probe(probe.rs 靠 `app.listen` 收实时载荷)。
fn emit_protocol<R: tauri::Runtime>(app: &AppHandle<R>, event: ChatProtocolEvent) {
    crate::desktop_pet::observe_protocol(app, &event);
    crate::chat::turn_diff::observe_protocol(&event);
    crate::im::observe_protocol(app, &event);
    crate::remote_web::observe_protocol(app, &event);
    crate::peer_handoff::observe_protocol(app, &event);
    #[cfg(debug_assertions)]
    notify_protocol_debug_sink(&event);
    let conversation_id = event.conversation_id().to_string();
    let high_frequency = event.is_high_frequency();
    let state = app.state::<AppState>();
    let targets: Vec<(String, tauri::ipc::Channel<ChatProtocolEvent>)> = {
        let slots = state.chat_protocol().subscribers();
        matching_subscriber_labels(&slots, &conversation_id, high_frequency)
            .into_iter()
            .filter_map(|label| {
                slots
                    .get(&label)
                    .map(|subscriber| (label, subscriber.channel.clone()))
            })
            .collect()
    };
    if targets.is_empty() {
        return;
    }
    let mut dead = Vec::new();
    let mut payload = Some(event);
    let last = targets.len();
    for (index, (label, channel)) in targets.iter().enumerate() {
        let next = if index + 1 == last {
            payload.take().expect("protocol event still owned")
        } else {
            payload
                .as_ref()
                .expect("protocol event still owned")
                .clone()
        };
        if channel.send(next).is_err() {
            dead.push((label.clone(), channel.id()));
        }
    }
    if dead.is_empty() {
        return;
    }
    let mut reset = Vec::new();
    {
        let mut slots = state.chat_protocol().subscribers();
        for (label, channel_id) in dead {
            let still_dead = slots
                .get(&label)
                .is_some_and(|subscriber| subscriber.channel.id() == channel_id);
            if still_dead {
                slots.remove(&label);
                reset.push(label);
            }
        }
    }
    for label in reset {
        if let Some(window) = app.get_webview_window(&label) {
            let _ = window.emit(CHAT_PROTOCOL_CHANNEL_RESET_EVENT, ());
        }
    }
}

/// Chat / 弹出窗挂载时调用。同一窗口 label 再订阅会替换旧槽（WebView 重载）。
/// 弹出窗以窗口 label 为准订自己那条对话（不信任前端漏传 `conversation_id`）。
/// 其它窗口：`conversation_id` 有值 = 只收该对话；缺省 = 主聊天窗订全部。
/// 订阅后前端立即对打开的会话跑 `chat_sync_state`,补齐订阅空窗期的事件。
#[tauri::command]
pub fn chat_protocol_subscribe(
    window: WebviewWindow,
    state: tauri::State<'_, AppState>,
    channel: tauri::ipc::Channel<ChatProtocolEvent>,
    conversation_id: Option<String>,
) {
    let filter = crate::chat::popout::protocol_filter_for_window(window.label(), conversation_id);
    state.chat_protocol().subscribers().insert(
        window.label().to_string(),
        ChatProtocolSubscriber { filter, channel },
    );
}

pub fn register_run<R: tauri::Runtime>(
    app: &AppHandle<R>,
    conversation_id: &str,
    run_id: &str,
    message_id: &str,
    base_revision: u64,
) {
    let state = app.state::<AppState>();
    let event = state.chat_protocol().hub().register_with_recovery(
        conversation_id,
        run_id,
        message_id,
        base_revision,
        None,
    );
    if let Some(event) = event {
        emit_protocol(app, ChatProtocolEvent::Run(event));
    }
}

/// Register a generation only after its recovery projection exists. Other run
/// registrations announce work whose message was already committed by its owner.
pub(crate) fn register_reply_run<R: tauri::Runtime>(
    app: &AppHandle<R>,
    conversation: &super::Conversation,
    run_id: &str,
    message_id: &str,
    recovery: Option<ChatRunRecoveryMetadata>,
) -> Result<(), String> {
    let snapshot = empty_run_snapshot(
        &conversation.id,
        run_id,
        message_id,
        conversation.revision,
        recovery.clone(),
    );
    let journal = super::stream_journal::StreamJournal::new(app, conversation, snapshot, {
        let app = app.clone();
        let run_id = run_id.to_owned();
        move |error| {
            tauri::async_runtime::spawn(async move {
                fail_journalled_run(&app, &run_id, &error);
            });
        }
    })?;
    let state = app.state::<AppState>();
    let mut hub = state.chat_protocol().hub();
    let Some(event) = hub.register_with_recovery(
        &conversation.id,
        run_id,
        message_id,
        conversation.revision,
        recovery,
    ) else {
        // This message never acquired the run. Only retire its own unadvertised draft.
        drop(journal);
        super::stream_journal::clear(app, &conversation.id, message_id);
        return Err("Chat run is already registered".into());
    };
    hub.runs.get_mut(run_id).expect("just registered").journal = Some(journal);
    emit_protocol(app, ChatProtocolEvent::Run(event));
    Ok(())
}

pub(crate) fn close_committed_run_journal(
    app: &AppHandle,
    conversation_id: &str,
    message_id: &str,
) {
    let mut hub = app.state::<AppState>().inner().chat_protocol().hub();
    if let Some(run) = hub.runs.values_mut().find(|run| {
        run.snapshot.conversation_id == conversation_id && run.snapshot.message_id == message_id
    }) {
        // The whole message is now durable, including unflushed stream deltas.
        run.pending_delta = None;
        run.journal = None;
    }
    drop(hub);
    super::stream_journal::clear(app, conversation_id, message_id);
}

fn journal_failure_note() -> ChatRunEvent {
    ChatRunEvent::StatusNoteUpdated {
        note: Some("无法保存回复进度，正在停止生成。".into()),
        retry: None,
    }
}

fn journal_failure_event(run: &RunState) -> ChatRunEvent {
    terminal_run_event(
        "无法保存回复进度，已停止生成。请检查磁盘空间和数据目录的写入权限，已有记录仍可恢复。",
        &run.snapshot.content,
        run.snapshot.base_revision,
    )
}

fn fail_journalled_run<R: tauri::Runtime>(app: &AppHandle<R>, run_id: &str, error: &str) {
    eprintln!("Chat run {run_id}: {error}");
    let state = app.state::<AppState>();
    let conversation_id = {
        let mut hub = state.chat_protocol().hub();
        let Some(run) = hub.runs.get(run_id) else {
            return;
        };
        if run.terminal_at.is_some() || run.journal.is_none() {
            return;
        }
        let conversation_id = run.snapshot.conversation_id.clone();
        if !run.journal_failed {
            // Host-tool delivery can be the first journal writer to fail.
            if let Ok(envelope) = hub.push(run_id, journal_failure_note()) {
                emit_protocol(app, ChatProtocolEvent::Run(envelope));
            }
        }
        conversation_id
    };
    state.chat_runtime().cancel_run(&conversation_id, run_id);
    state.chat_protocol().wait_changed.notify_waiters();
}

/// 父轮已经终态之后仍要刷子代理进度。协议 hub 拒收终态 run 的后续事件，
/// 所以这条只走直播，不进 replay。前端靠 `onChatSubagent` 补到已落库的工具卡上。
pub fn emit_live_run_event(app: &AppHandle, conversation_id: &str, event: ChatRunEvent) {
    emit_protocol(
        app,
        ChatProtocolEvent::Run(ChatRunEventEnvelope {
            protocol_version: CHAT_PROTOCOL_VERSION,
            scope: ChatProtocolScope::Run,
            conversation_id: conversation_id.to_string(),
            run_id: String::new(),
            message_id: String::new(),
            seq: 0,
            base_revision: 0,
            event,
        }),
    );
}

/// replay 预算用的字节估算。delta 事件每秒成百上千条，为算长度整包 `serde_json::to_vec`
/// 一遍纯属浪费——delta 和终态按字段长度估；其它低频事件实序列化拿准数。
fn replay_bytes_estimate(envelope: &ChatRunEventEnvelope) -> usize {
    const ENVELOPE_OVERHEAD: usize = 128;
    const SEGMENT_OVERHEAD: usize = 160;
    let base = ENVELOPE_OVERHEAD
        + envelope.conversation_id.len()
        + envelope.run_id.len()
        + envelope.message_id.len();
    match &envelope.event {
        ChatRunEvent::TextDelta { delta, segment }
        | ChatRunEvent::ReasoningDelta { delta, segment } => {
            let segment_bytes = segment.as_ref().map_or(0, |segment| {
                SEGMENT_OVERHEAD
                    + segment.id.len()
                    + segment.text.as_ref().map_or(0, |text| text.len())
            });
            base + delta.len() + segment_bytes
        }
        ChatRunEvent::RunCompleted { full, .. } | ChatRunEvent::RunCancelled { full, .. } => {
            base + full.len() * 6
        }
        ChatRunEvent::RunFailed { full, error, .. } => base + (full.len() + error.len()) * 6,
        _ => serde_json::to_vec(envelope)
            .map(|value| value.len())
            .unwrap_or(0)
            .max(base),
    }
}

/// 能进合帧缓冲的 delta 拆出来；其余事件原样退回。段 payload 自带 `text` 的 delta 不合
/// 帧——fold 的 `ends_with` 去重语义对「合并后的 delta」不再成立，宁可单发。
fn split_coalescible_delta(event: ChatRunEvent) -> Result<PendingDelta, ChatRunEvent> {
    let has_inline_text = |segment: &Option<ChatSegmentPayload>| {
        segment
            .as_ref()
            .is_some_and(|segment| segment.text.is_some())
    };
    match event {
        ChatRunEvent::TextDelta { delta, segment } if !has_inline_text(&segment) => {
            Ok(PendingDelta {
                kind: PendingDeltaKind::Text,
                delta,
                segment,
                buffered_at: Instant::now(),
            })
        }
        ChatRunEvent::ReasoningDelta { delta, segment } if !has_inline_text(&segment) => {
            Ok(PendingDelta {
                kind: PendingDeltaKind::Reasoning,
                delta,
                segment,
                buffered_at: Instant::now(),
            })
        }
        other => Err(other),
    }
}

/// 合帧窗口到点后的兜底冲刷：没有后续事件（模型停顿、流已结束但终态还没到）时，
/// 缓冲里的尾巴也必须在 ~25ms 内上屏。
fn schedule_delta_flush<R: tauri::Runtime>(app: &AppHandle<R>, run_id: &str) {
    let app = app.clone();
    let run_id = run_id.to_string();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(DELTA_COALESCE_WINDOW).await;
        let _ = tauri::async_runtime::spawn_blocking(move || {
            let state = app.state::<AppState>();
            // emit 必须在锁内：本任务与 emit_run_event 并发时，锁外 emit 会把已按 seq
            // 入库的事件乱序发出（前端会误判丢事件、白触发一次 sync）。
            let mut hub = state.chat_protocol().hub();
            if let Some(run) = hub.runs.get_mut(&run_id) {
                run.flush_scheduled = false;
            }
            if let Some(envelope) = hub.flush_pending_delta(&run_id) {
                emit_protocol(&app, ChatProtocolEvent::Run(envelope));
            }
        })
        .await;
    });
}

pub fn emit_run_event<R: tauri::Runtime>(app: &AppHandle<R>, run_id: &str, event: ChatRunEvent) {
    let state = app.state::<AppState>();
    let wait_changed = event.is_terminal()
        || matches!(
            event,
            ChatRunEvent::SessionConsentRequested
                | ChatRunEvent::ToolApprovalRequested { .. }
                | ChatRunEvent::UserPromptRequested { .. }
        )
        || matches!(
            &event,
            ChatRunEvent::ToolUpdated { tool }
                if tool.name == crate::chat::agent_presentation::STEER_TOOL_NAME
        );
    let mut schedule = false;
    {
        // emit 留在锁内：入库（拿 seq）与发出必须是同一个临界区，否则与
        // 延迟冲刷任务并发时事件会乱序到达前端。合帧后事件频率已经很低，
        // 锁内一次 payload 序列化不构成争用点。
        let mut hub = state.chat_protocol().hub();
        let passthrough = match split_coalescible_delta(event) {
            Ok(pending) => match hub.buffer_delta(run_id, pending) {
                Ok((envelopes, schedule_flush)) => {
                    for envelope in envelopes {
                        emit_protocol(app, ChatProtocolEvent::Run(envelope));
                    }
                    schedule = schedule_flush;
                    None
                }
                Err(pending) => Some(pending.into_event()),
            },
            Err(event) => {
                // 非 delta 事件必须先把缓冲按原顺序入库，seq 才与到达顺序一致。
                if let Some(envelope) = hub.flush_pending_delta(run_id) {
                    emit_protocol(app, ChatProtocolEvent::Run(envelope));
                }
                Some(event)
            }
        };
        if let Some(event) = passthrough {
            match hub.push(run_id, event) {
                Ok(envelope) => emit_protocol(app, ChatProtocolEvent::Run(envelope)),
                Err(error) => eprintln!("Failed to record chat protocol event: {error}"),
            }
        }
    }
    if schedule {
        schedule_delta_flush(app, run_id);
    }
    if wait_changed {
        state.chat_protocol().wait_changed.notify_waiters();
    }
}

/// Non-delta event for a run that may already be terminal or never registered
/// (subagent progress outliving its spawning turn): record it when the hub still
/// accepts the run, otherwise emit it live only. One lock, so never sent twice.
pub fn emit_run_event_or_live(
    app: &AppHandle,
    conversation_id: &str,
    run_id: &str,
    event: ChatRunEvent,
) {
    if let ChatRunEvent::SubagentUpdated {
        task_id, status, ..
    } = &event
    {
        if app
            .state::<AppState>()
            .sub_agents
            .registry
            .get(conversation_id, task_id)
            .is_some_and(|record| !record.published)
        {
            return;
        }
        if matches!(
            status.as_str(),
            "completed" | "failed" | "aborted" | "cancelled"
        ) {
            let app = app.clone();
            let conversation_id = conversation_id.to_string();
            let run_id = run_id.to_string();
            tauri::async_runtime::spawn(async move {
                if let Err(error) =
                    emit_run_event_or_live_durable(&app, &conversation_id, &run_id, event).await
                {
                    eprintln!("Cannot persist subagent progress for {conversation_id}: {error}");
                }
            });
            return;
        }
    }
    emit_run_event_or_live_now(app, conversation_id, run_id, event);
}

fn place_subagent_activity(
    app: &AppHandle,
    conversation_id: &str,
    origin_run_id: &str,
    segment: &mut crate::chat::ChatMessageSegment,
) -> Option<String> {
    use crate::chat::ChatMessageSegmentKind;
    let state = app.state::<AppState>();
    let mut hub = state.chat_protocol().hub();
    for run in hub
        .runs
        .values()
        .filter(|run| run.snapshot.conversation_id == conversation_id)
    {
        if let Some(existing) = run
            .snapshot
            .segments
            .iter()
            .find(|item| item.id == segment.id)
        {
            if let ChatSegmentKind::Subagent(entry) = &existing.kind {
                segment.kind = ChatMessageSegmentKind::Subagent(entry.clone());
                segment.order = existing.order;
                return Some(run.snapshot.message_id.clone());
            }
        }
    }
    let ChatMessageSegmentKind::Subagent(entry) = &segment.kind else {
        return None;
    };
    let run_id = hub.dispatching_run(conversation_id, origin_run_id, &entry.parent_tool_call_id)?;
    if let Some(envelope) = hub.flush_pending_delta(&run_id) {
        emit_protocol(app, ChatProtocolEvent::Run(envelope));
    }
    let snapshot = &hub.runs.get(&run_id)?.snapshot;
    let message_id = snapshot.message_id.clone();
    let ChatMessageSegmentKind::Subagent(entry) = &mut segment.kind else {
        return None;
    };
    if let Some(anchor) = snapshot
        .segments
        .iter()
        .rev()
        .find(|item| !matches!(item.kind, ChatSegmentKind::Subagent(_)))
    {
        entry.after_segment_id = Some(anchor.id.clone());
        entry.after_order = Some(anchor.order);
        if anchor.kind == ChatSegmentKind::Text {
            entry.text_chars = anchor
                .text
                .as_deref()
                .filter(|text| text.len() < SNAPSHOT_SEGMENT_MAX_BYTES - 3)
                .map(|text| text.chars().count() as u32);
        }
    }
    segment.order = snapshot
        .last_seq
        .saturating_add(1)
        .min(u64::from(u32::MAX - 1)) as u32;
    let envelope = hub
        .push(
            &run_id,
            ChatRunEvent::TextDelta {
                delta: String::new(),
                segment: Some(ChatSegmentPayload::from(&*segment)),
            },
        )
        .ok()?;
    emit_protocol(app, ChatProtocolEvent::Run(envelope));
    Some(message_id)
}

pub(crate) struct SubagentActivityPlacement {
    message_id: Option<String>,
    segment: crate::chat::ChatMessageSegment,
}

pub(crate) fn capture_subagent_activity(
    app: &AppHandle,
    conversation_id: &str,
    run_id: &str,
    event: &ChatRunEvent,
    status: SubagentTimelineStatus,
) -> Option<SubagentActivityPlacement> {
    use crate::chat::{ChatMessageSegment, ChatMessageSegmentKind, ChatMessageSegmentPhase};
    let ChatRunEvent::SubagentUpdated {
        parent_tool_call_id,
        task_id,
        child_run_id,
        name,
        ..
    } = event
    else {
        return None;
    };
    if parent_tool_call_id.is_empty() {
        return None;
    }
    let record = app
        .state::<AppState>()
        .sub_agents
        .registry
        .get(conversation_id, task_id)?;
    if !record.published || record.parent_id != crate::chat::sub_agent::MAIN_AGENT_ID {
        return None;
    }
    let mut segment = ChatMessageSegment {
        id: format!(
            "subagent-{}-{}-{}-{}",
            parent_tool_call_id,
            task_id,
            child_run_id.as_deref().unwrap_or(run_id),
            if status == SubagentTimelineStatus::Started {
                "start"
            } else {
                "finish"
            }
        ),
        kind: ChatMessageSegmentKind::Subagent(SubagentTimelineEntry {
            agent_id: task_id.clone(),
            name: name.clone(),
            status,
            parent_tool_call_id: parent_tool_call_id.clone(),
            after_segment_id: None,
            after_order: None,
            text_chars: None,
        }),
        phase: ChatMessageSegmentPhase::Auxiliary,
        order: 0,
        step_number: None,
        round: None,
        text: None,
        tool_call_id: None,
    };
    let message_id = place_subagent_activity(app, conversation_id, run_id, &mut segment);
    Some(SubagentActivityPlacement {
        message_id,
        segment,
    })
}

/// Stored message that owns the dispatching `task` call; the latest visible message
/// only when that call is not stored yet.
fn dispatching_message_id(
    messages: &[crate::chat::ChatMessage],
    dispatch_call: &str,
) -> Option<String> {
    messages
        .iter()
        .rev()
        .find(|message| {
            message
                .tool_calls
                .iter()
                .any(|call| call.id == dispatch_call)
        })
        .or_else(|| {
            messages
                .iter()
                .rev()
                .find(|message| !message.id.starts_with("subagent-result-"))
        })
        .map(|message| message.id.clone())
}

async fn save_subagent_activity(
    app: &AppHandle,
    conversation_id: &str,
    mut progress: crate::chat::sub_agent::progress::TaskProgressRecord,
    placement: Option<SubagentActivityPlacement>,
) -> Result<(), String> {
    use crate::chat::ChatMessageSegmentKind;
    let mut target_message = None;
    let saved = crate::chat::repository::repository(app)
        .mutate(app, conversation_id, |conversation| {
            if let Some(SubagentActivityPlacement {
                message_id,
                mut segment,
            }) = placement
            {
                let existing = conversation
                    .messages
                    .iter()
                    .find(|message| message.segments.iter().any(|entry| entry.id == segment.id));
                let message_id = existing
                    .map(|message| message.id.clone())
                    .or(message_id)
                    .or_else(|| {
                        let ChatMessageSegmentKind::Subagent(entry) = &mut segment.kind else {
                            return None;
                        };
                        entry.after_order = Some(u32::MAX);
                        dispatching_message_id(&conversation.messages, &entry.parent_tool_call_id)
                    });
                if let Some(message_id) = message_id {
                    target_message = Some(message_id.clone());
                    progress.timeline = Some((message_id, segment));
                }
            }
            crate::chat::sub_agent::progress::append(app, conversation_id, &progress)
        })
        .await
        .map_err(|error| error.to_string())?;
    if target_message.is_some_and(|id| saved.messages.iter().any(|message| message.id == id)) {
        emit_conversation_event(
            app,
            conversation_id,
            saved.revision,
            ChatConversationEvent::SubagentActivityAdded,
        );
    }
    Ok(())
}

pub(crate) async fn record_subagent_started(
    app: &AppHandle,
    record: &crate::chat::sub_agent::registry::AgentRecord,
    run_id: &str,
    tool_call_id: &str,
) {
    let event = ChatRunEvent::SubagentUpdated {
        external_session_id: None,
        parent_tool_call_id: tool_call_id.into(),
        task_id: record.id.clone(),
        name: record.display_name.clone(),
        generation: Some(record.generation),
        child_run_id: record.run_id.clone(),
        depth: record.depth,
        model: None,
        progress: None,
        status: "running".into(),
        preview: None,
        steps: Vec::new(),
    };
    let Some(placement) = capture_subagent_activity(
        app,
        &record.root,
        run_id,
        &event,
        SubagentTimelineStatus::Started,
    ) else {
        return;
    };
    let progress = crate::chat::sub_agent::progress::TaskProgressRecord {
        message_id: None,
        tool_call_id: tool_call_id.into(),
        task_id: record.id.clone(),
        name: record.display_name.clone(),
        generation: Some(record.generation),
        run_id: record.run_id.clone(),
        depth: record.depth,
        status: "running".into(),
        model: None,
        progress: None,
        preview: None,
        steps: Vec::new(),
        timeline: None,
    };
    if let Err(error) = save_subagent_activity(app, &record.root, progress, Some(placement)).await {
        eprintln!("Cannot persist subagent start: {error}");
    }
}

pub async fn emit_run_event_or_live_durable(
    app: &AppHandle,
    conversation_id: &str,
    run_id: &str,
    event: ChatRunEvent,
) -> Result<(), String> {
    emit_run_event_or_live_durable_at(app, conversation_id, run_id, event, None).await
}

pub(crate) async fn emit_run_event_or_live_durable_at(
    app: &AppHandle,
    conversation_id: &str,
    run_id: &str,
    event: ChatRunEvent,
    placement: Option<SubagentActivityPlacement>,
) -> Result<(), String> {
    let progress = if let ChatRunEvent::SubagentUpdated {
        parent_tool_call_id,
        task_id,
        name,
        model,
        generation,
        child_run_id,
        progress: detail,
        depth,
        status,
        preview,
        steps,
        ..
    } = &event
    {
        let state = app.state::<AppState>();
        match state.sub_agents.registry.get(conversation_id, task_id) {
            Some(record) if !record.published => return Ok(()),
            Some(record)
                if record.parent_id == crate::chat::sub_agent::MAIN_AGENT_ID
                    && matches!(
                        status.as_str(),
                        "completed" | "failed" | "aborted" | "cancelled"
                    ) =>
            {
                let message_id = state
                    .chat_protocol()
                    .hub()
                    .runs
                    .get(run_id)
                    .filter(|run| run.snapshot.conversation_id == conversation_id)
                    .map(|run| run.snapshot.message_id.clone());
                Some(crate::chat::sub_agent::progress::TaskProgressRecord {
                    message_id,
                    tool_call_id: parent_tool_call_id.clone(),
                    task_id: task_id.clone(),
                    name: name.clone(),
                    model: model.clone(),
                    generation: *generation,
                    run_id: child_run_id.clone(),
                    progress: detail.clone(),
                    depth: *depth,
                    status: status.clone(),
                    preview: preview.clone(),
                    steps: steps.clone(),
                    timeline: None,
                })
            }
            _ => None,
        }
    } else {
        None
    };
    let result = if let Some(progress) = progress {
        if progress.tool_call_id.is_empty() {
            Err("missing parent task tool-call identity".to_string())
        } else {
            let status = match progress.status.as_str() {
                "completed" => SubagentTimelineStatus::Completed,
                "failed" => SubagentTimelineStatus::Failed,
                _ => SubagentTimelineStatus::Interrupted,
            };
            let placement = placement.or_else(|| {
                capture_subagent_activity(app, conversation_id, run_id, &event, status)
            });
            save_subagent_activity(app, conversation_id, progress, placement).await
        }
    } else {
        Ok(())
    };
    result?;
    emit_run_event_or_live_now(app, conversation_id, run_id, event);
    Ok(())
}

fn emit_run_event_or_live_now(
    app: &AppHandle,
    conversation_id: &str,
    run_id: &str,
    event: ChatRunEvent,
) {
    let state = app.state::<AppState>();
    let mut hub = state.chat_protocol().hub();
    if hub
        .runs
        .get(run_id)
        .is_some_and(|run| run.terminal_at.is_none())
    {
        if let Some(envelope) = hub.flush_pending_delta(run_id) {
            emit_protocol(app, ChatProtocolEvent::Run(envelope));
        }
        match hub.push(run_id, event) {
            Ok(envelope) => emit_protocol(app, ChatProtocolEvent::Run(envelope)),
            Err(error) => eprintln!("Failed to record chat protocol event: {error}"),
        }
    } else {
        drop(hub);
        emit_live_run_event(app, conversation_id, event);
    }
}

/// Hook 失败警告。run 还在 hub 里就入 replay；已被 prune 则只走直播（黄条仍能出）。
pub fn emit_hook_failed(
    app: &AppHandle,
    conversation_id: &str,
    run_id: &str,
    hook_name: String,
    event: String,
    message: String,
) {
    let event = ChatRunEvent::HookFailed {
        hook_name,
        event,
        message,
    };
    let result = app
        .state::<AppState>()
        .chat_protocol()
        .hub()
        .push(run_id, event.clone());
    match result {
        Ok(envelope) => emit_protocol(app, ChatProtocolEvent::Run(envelope)),
        Err(_) => emit_protocol(
            app,
            ChatProtocolEvent::Run(ChatRunEventEnvelope {
                protocol_version: CHAT_PROTOCOL_VERSION,
                scope: ChatProtocolScope::Run,
                conversation_id: conversation_id.to_string(),
                run_id: run_id.to_string(),
                message_id: String::new(),
                seq: 0,
                base_revision: 0,
                event,
            }),
        ),
    }
}

pub fn finish_run<R: tauri::Runtime>(
    app: &AppHandle<R>,
    run_id: &str,
    reason: &str,
    full: &str,
    conversation_revision: u64,
) {
    emit_run_event(
        app,
        run_id,
        terminal_run_event(reason, full, conversation_revision),
    );
}

fn terminal_run_event(reason: &str, full: &str, conversation_revision: u64) -> ChatRunEvent {
    let full = terminal_content(full).to_owned();
    match reason {
        "done" | "completed" | "recovered" => ChatRunEvent::RunCompleted {
            full,
            conversation_revision,
        },
        "cancelled" => ChatRunEvent::RunCancelled {
            full,
            conversation_revision,
        },
        error => ChatRunEvent::RunFailed {
            error: bounded_tail(error, TERMINAL_TEXT_MAX_BYTES).to_owned(),
            full,
            conversation_revision,
        },
    }
}

pub struct RegisteredRunGuard<R: tauri::Runtime = tauri::Wry> {
    app: AppHandle<R>,
    run_id: String,
    base_revision: u64,
    deferred: bool,
}

impl<R: tauri::Runtime> RegisteredRunGuard<R> {
    pub fn new(app: &AppHandle<R>, run_id: &str, base_revision: u64) -> Self {
        Self {
            app: app.clone(),
            run_id: run_id.to_string(),
            base_revision,
            deferred: false,
        }
    }

    pub fn defer_terminal(&mut self) {
        self.deferred = true;
    }
}

impl<R: tauri::Runtime> Drop for RegisteredRunGuard<R> {
    fn drop(&mut self) {
        let already_terminal = self
            .app
            .state::<AppState>()
            .chat_protocol()
            .hub()
            .runs
            .get(&self.run_id)
            .is_some_and(|run| run.terminal_at.is_some());
        if !self.deferred && !already_terminal {
            finish_run(
                &self.app,
                &self.run_id,
                "run exited before persistence completed",
                "",
                self.base_revision,
            );
        }
    }
}

pub fn withdraw_tool_approval<R: tauri::Runtime>(app: &AppHandle<R>, interaction_id: &str) {
    let state = app.state::<AppState>();
    let mut hub = state.chat_protocol().hub();
    let event = hub.withdraw_tool_approval(interaction_id);
    if let Some(event) = event {
        emit_protocol(app, ChatProtocolEvent::Run(event));
    }
}

pub fn resolve_session_consent(app: &AppHandle, run_id: &str) {
    app.state::<AppState>()
        .chat_protocol()
        .hub()
        .resolve_session_consent(run_id);
    crate::desktop_pet::resolve_interaction(app, run_id, None);
}

pub fn resolve_user_prompt(app: &AppHandle, run_id: &str, interaction_id: &str) {
    let state = app.state::<AppState>();
    {
        let mut hub = state.chat_protocol().hub();
        if let Some(event) = hub.resolve_user_prompt(run_id, interaction_id) {
            emit_protocol(app, ChatProtocolEvent::Run(event));
        }
    }
    state.chat_protocol().wait_changed.notify_waiters();
    if let Some(queue) = app.try_state::<crate::chat::orchestration_queue::OrchestrationQueue>() {
        queue.on_child_question_resolved(app, interaction_id);
    }
    crate::desktop_pet::resolve_interaction(app, run_id, Some(interaction_id));
}

pub fn emit_conversation_event(
    app: &AppHandle,
    conversation_id: &str,
    revision: u64,
    event: ChatConversationEvent,
) {
    emit_protocol(
        app,
        ChatProtocolEvent::Conversation(ChatConversationEventEnvelope {
            protocol_version: CHAT_PROTOCOL_VERSION,
            scope: ChatProtocolScope::Conversation,
            conversation_id: conversation_id.to_string(),
            revision,
            event,
        }),
    );
}

#[tauri::command]
pub async fn chat_sync_state(
    app: AppHandle,
    request: ChatSyncRequest,
) -> Result<ChatSyncResult, String> {
    if request.protocol_version != CHAT_PROTOCOL_VERSION {
        return Err(format!(
            "chat protocol version mismatch: expected {}, received {}",
            CHAT_PROTOCOL_VERSION, request.protocol_version
        ));
    }
    let sync_app = app.clone();
    let (mut result, request) = tauri::async_runtime::spawn_blocking(move || {
        let result = sync_app.state::<AppState>().chat_protocol().sync(&request);
        result.map(|result| (result, request))
    })
    .await
    .map_err(|e| e.to_string())??;
    let repository = crate::chat::repository::repository(&app);
    if let Some(after) = request.after {
        let app = app.clone();
        let id = request.conversation_id.clone();
        let (revision, replay) = repository
            .with_conversation_storage(
                &request.conversation_id,
                move || {
                    let path = super::storage::conversation_file_path(&app, &id)?;
                    match std::fs::metadata(path) {
                        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                            Ok((None, None))
                        }
                        Err(error) => Err(error.to_string()),
                        Ok(_) => super::history_projection::read(&app, &id, |view| {
                            Ok((Some(view.revision), view.replay(&after)?))
                        }),
                    }
                },
                "resume conversation history",
            )
            .await
            .map_err(crate::chat::repository::repository_error)?;
        result.conversation_revision = revision;
        result.history_replay = replay;
    } else {
        result.conversation_revision = repository
            .revision(&app, &request.conversation_id)
            .await
            .map_err(crate::chat::repository::repository_error)?;
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subagent_lifecycle_stays_with_the_dispatching_turn() {
        let tool = |id: &str| -> ChatRunEvent {
            serde_json::from_value(serde_json::json!({
                "type":"tool_updated",
                "tool":{"id":id,"name":"task","source":"native","serverId":null,"status":"running",
                    "argumentsPreview":"{}","resultPreview":null,"error":null,"startedAt":null,
                    "completedAt":null,"durationMs":null,"round":1,"sensitive":false,"artifacts":[],
                    "traceId":null,"spanId":null,"structuredContent":null}
            }))
            .unwrap()
        };
        let mut hub = ChatProtocolHub::default();
        hub.register("conv", "first", "first-message", 0).unwrap();
        hub.push("first", tool("dispatch")).unwrap();
        assert_eq!(
            hub.dispatching_run("conv", "first", "dispatch").as_deref(),
            Some("first")
        );
        // A continuation under a new run id still owns the message with the task call.
        assert_eq!(
            hub.dispatching_run("conv", "retired", "dispatch")
                .as_deref(),
            Some("first")
        );
        hub.runs.get_mut("first").unwrap().terminal_at = Some(Instant::now());
        hub.register("conv", "second", "second-message", 0).unwrap();
        assert_eq!(
            hub.dispatching_run("conv", "first", "dispatch"),
            None,
            "an unrelated later turn must not adopt the finish event"
        );

        let messages: Vec<crate::chat::ChatMessage> = serde_json::from_value(serde_json::json!([
            {"id":"user-1","role":"user","content":"start","timestamp":1},
            {"id":"first-message","role":"assistant","content":"started","timestamp":2,
             "tool_calls":[{"id":"dispatch","name":"task","arguments":"{}","status":"success"}]},
            {"id":"user-2","role":"user","content":"next","timestamp":3},
            {"id":"second-message","role":"assistant","content":"later","timestamp":4},
            {"id":"subagent-result-x","role":"assistant","content":"report","timestamp":5}
        ]))
        .unwrap();
        assert_eq!(
            dispatching_message_id(&messages, "dispatch").as_deref(),
            Some("first-message")
        );
        assert_eq!(
            dispatching_message_id(&messages, "unknown").as_deref(),
            Some("second-message")
        );
    }

    #[test]
    fn protocol_owner_exposes_only_matching_live_run_snapshot() {
        let protocol = ChatProtocolState::default();
        protocol.hub().register("conversation", "run", "message", 1);
        let snapshot = protocol
            .running_snapshot("conversation", "run", "message")
            .expect("registered run");
        assert_eq!(snapshot.run_id, "run");
        assert!(protocol
            .running_snapshot("another", "run", "message")
            .is_none());
        assert!(protocol
            .running_snapshot("conversation", "run", "wrong-message")
            .is_none());
    }

    #[test]
    fn sync_snapshot_keeps_terminal_task_progress_when_a_stale_event_arrives() {
        let mut hub = ChatProtocolHub::default();
        hub.register("conv", "run", "message", 0).unwrap();
        let tool: ChatRunEvent = serde_json::from_value(serde_json::json!({
            "type":"tool_updated",
            "tool":{"id":"call","name":"task","source":"native","serverId":null,"status":"running",
                "argumentsPreview":"{}","resultPreview":null,"error":null,"startedAt":null,
                "completedAt":null,"durationMs":null,"round":1,"sensitive":false,"artifacts":[],
                "traceId":null,"spanId":null,"structuredContent":null}
        }))
        .unwrap();
        hub.push("run", tool).unwrap();
        let update = |id: &str, status: &str, preview: &str| -> ChatRunEvent {
            serde_json::from_value(serde_json::json!({
                "type":"subagent_updated", "parentToolCallId":"call", "taskId":id,
                "name":id, "model":null, "depth":1, "status":status, "preview":preview, "steps":[]
            }))
            .unwrap()
        };
        hub.push("run", update("a", "completed", "A final"))
            .unwrap();
        hub.push("run", update("b", "running", "B working"))
            .unwrap();
        hub.push("run", update("a", "running", "A stale")).unwrap();
        let snapshot = &hub.runs.get("run").unwrap().snapshot;
        let progress = serde_json::to_value(&snapshot.subagents).unwrap();
        assert_eq!(progress[0]["status"], "completed");
        assert_eq!(progress[0]["preview"], "A final");
        assert_eq!(progress[1]["status"], "running");
        assert_eq!(progress[1]["preview"], "B working");
    }

    #[test]
    fn serializes_exact_camel_case_wire_shape() {
        let mut hub = ChatProtocolHub::default();
        let event = hub.register("conv", "run", "message", 7).unwrap();
        assert_eq!(
            serde_json::to_value(ChatProtocolEvent::Run(event)).unwrap(),
            serde_json::json!({
                "protocolVersion": 1,
                "scope": "run",
                "conversationId": "conv",
                "runId": "run",
                "messageId": "message",
                "seq": 1,
                "baseRevision": 7,
                "type": "run_started",
                "recovery": null
            })
        );
    }

    #[test]
    fn all_protocol_events_have_exact_wire_shapes() {
        let run_events = vec![
            serde_json::json!({"type": "run_started", "recovery": null}),
            serde_json::json!({"type": "text_delta", "delta": "text", "segment": null}),
            serde_json::json!({"type": "reasoning_delta", "delta": "thought", "segment": null}),
            serde_json::json!({
                "type": "tool_updated",
                "tool": {
                    "id": "tool", "name": "read_file", "source": "native", "serverId": null,
                    "status": "running", "argumentsPreview": "{}", "resultPreview": null,
                    "error": null, "startedAt": 1, "completedAt": null, "durationMs": null,
                    "round": 1, "sensitive": false, "artifacts": [], "traceId": null,
                    "spanId": null, "structuredContent": null
                }
            }),
            serde_json::json!({
                "type": "subagent_updated", "parentToolCallId": "tool", "taskId": "task",
                "name": "reviewer", "model": null, "depth": 1, "status": "running",
                "preview": null, "steps": []
            }),
            serde_json::json!({
                "type": "context_usage_updated",
                "usage": {
                    "usedTokens": 10, "contextWindowTokens": 100,
                    "tokenCountSource": "provider_context_reported",
                    "cacheInputTokens": 100, "cacheReadTokens": 88,
                    "measurementSeq": 0, "lifecycleId": 0
                }
            }),
            serde_json::json!({
                "type": "compaction_updated", "phase": "started", "trigger": null,
                "boundary": null
            }),
            serde_json::json!({
                "type": "todo_updated", "todoState": {"items": [], "updatedAt": 1}
            }),
            serde_json::json!({
                "type": "plan_updated",
                "planState": {"mode": "plan", "status": "draft", "plan": "step", "updatedAt": 1}
            }),
            serde_json::json!({"type": "session_consent_requested"}),
            serde_json::json!({
                "type": "tool_approval_requested", "interactionId": "approve-1", "toolCallId": "tool", "name": "shell",
                "source": "native", "serverId": null, "target": "repo",
                "argumentsPreview": "cmd", "sensitivity": "sensitive"
            }),
            serde_json::json!({"type": "tool_approval_withdrawn", "interactionId": "approve-1"}),
            serde_json::json!({
                "type": "user_prompt_requested", "interactionId": "ask-1", "toolCallId": "ask", "name": "ask_user",
                "source": "native", "prompt": {"title": null, "questions": []},
                "structuredContent": null
            }),
            serde_json::json!({
                "type": "hook_failed", "hookName": "after", "event": "stop", "message": "failed"
            }),
            serde_json::json!({"type": "status_note_updated", "note": "retry 2/10"}),
            serde_json::json!({"type": "status_note_updated", "note": null}),
            serde_json::json!({
                "type": "queued_texts_restored", "texts": ["Change direction"]
            }),
            serde_json::json!({
                "type": "run_completed", "full": "answer", "conversationRevision": 2
            }),
            serde_json::json!({
                "type": "run_failed", "error": "failed", "full": "partial",
                "conversationRevision": 2
            }),
            serde_json::json!({
                "type": "run_cancelled", "full": "partial", "conversationRevision": 2
            }),
        ];
        for (index, expected_event) in run_events.into_iter().enumerate() {
            let event: ChatRunEvent = serde_json::from_value(expected_event.clone()).unwrap();
            let envelope = ChatRunEventEnvelope {
                protocol_version: CHAT_PROTOCOL_VERSION,
                scope: ChatProtocolScope::Run,
                conversation_id: "conv".to_string(),
                run_id: "run".to_string(),
                message_id: "message".to_string(),
                seq: index as u64 + 1,
                base_revision: 7,
                event,
            };
            let mut expected = serde_json::json!({
                "protocolVersion": 1, "scope": "run", "conversationId": "conv",
                "runId": "run", "messageId": "message", "seq": index as u64 + 1,
                "baseRevision": 7
            });
            expected
                .as_object_mut()
                .unwrap()
                .extend(expected_event.as_object().unwrap().clone());
            assert_eq!(serde_json::to_value(envelope).unwrap(), expected);
        }

        let conversation_events = vec![
            serde_json::json!({"type": "title_updated", "title": "Weather"}),
            serde_json::json!({
                "type": "context_updated",
                "contextState": {
                    "estimatedInputTokens": 0, "contextWindowTokens": null,
                    "contextWindowEstimated": false, "autoCompactThresholdTokens": null, "usageRatio": null, "status": "idle",
                    "segments": [], "lastMeasuredAt": 1, "lastCompressedAt": null,
                    "reportedContextTokens": null, "cacheHitRate": null,
                    "measurementSeq": 0, "lifecycleId": 0,
                    "compressedMessageCount": 0, "compressionCount": 0, "summary": null,
                    "compactionBoundaries": [], "clearBoundaries": [], "warning": null, "contextSource": null,
                    "tokenCountSource": null, "sessionInputTokens": null,
                    "sessionOutputTokens": null, "externalAgentId": null, "externalModel": null
                }
            }),
            serde_json::json!({
                "type": "todo_updated", "todoState": {"items": [], "updatedAt": 1}
            }),
            serde_json::json!({
                "type": "plan_updated",
                "planState": {"mode": "act", "status": "empty", "plan": null, "updatedAt": 1}
            }),
        ];
        for (index, expected_event) in conversation_events.into_iter().enumerate() {
            let event: ChatConversationEvent =
                serde_json::from_value(expected_event.clone()).unwrap();
            let envelope = ChatConversationEventEnvelope {
                protocol_version: CHAT_PROTOCOL_VERSION,
                scope: ChatProtocolScope::Conversation,
                conversation_id: "conv".to_string(),
                revision: index as u64 + 1,
                event,
            };
            let mut expected = serde_json::json!({
                "protocolVersion": 1, "scope": "conversation", "conversationId": "conv",
                "revision": index as u64 + 1
            });
            expected
                .as_object_mut()
                .unwrap()
                .extend(expected_event.as_object().unwrap().clone());
            assert_eq!(serde_json::to_value(envelope).unwrap(), expected);
        }
    }

    #[test]
    fn rejects_unknown_wire_fields() {
        let value = serde_json::json!({
            "protocolVersion": 1,
            "scope": "run",
            "conversationId": "conv",
            "runId": "run",
            "messageId": "message",
            "seq": 1,
            "baseRevision": 0,
            "type": "run_started",
            "recovery": null,
            "unexpected": true
        });
        assert!(serde_json::from_value::<ChatProtocolEvent>(value).is_err());
    }

    #[test]
    fn rejects_wrong_protocol_version_during_rust_decode() {
        let value = serde_json::json!({
            "protocolVersion": CHAT_PROTOCOL_VERSION + 1,
            "scope": "run",
            "conversationId": "conv",
            "runId": "run",
            "messageId": "message",
            "seq": 1,
            "baseRevision": 0,
            "type": "run_started",
            "recovery": null
        });
        assert!(serde_json::from_value::<ChatProtocolEvent>(value).is_err());
    }

    #[test]
    fn assigns_sequence_and_replays_after_cursor() {
        let mut hub = ChatProtocolHub::default();
        let started = hub.register("conv", "run", "message", 7).unwrap();
        assert_eq!(started.seq, 1);
        hub.push(
            "run",
            ChatRunEvent::TextDelta {
                delta: "a".into(),
                segment: None,
            },
        )
        .unwrap();
        let result = hub.sync(&ChatSyncRequest {
            after: None,
            protocol_version: CHAT_PROTOCOL_VERSION,
            conversation_id: "conv".into(),
            cursors: vec![ChatRunCursor {
                run_id: "run".into(),
                last_seq: 1,
            }],
        });
        let ChatRunSync::Events { events, .. } = &result.runs[0] else {
            panic!("expected replay");
        };
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].seq, 2);
    }

    #[test]
    fn rejects_events_after_terminal() {
        let mut hub = ChatProtocolHub::default();
        hub.register("conv", "run", "message", 0).unwrap();
        hub.push(
            "run",
            ChatRunEvent::RunCompleted {
                full: "done".into(),
                conversation_revision: 3,
            },
        )
        .unwrap();
        assert!(hub
            .push(
                "run",
                ChatRunEvent::TextDelta {
                    delta: "late".into(),
                    segment: None,
                },
            )
            .is_err());
    }

    #[test]
    fn accepts_hook_failed_after_terminal() {
        let mut hub = ChatProtocolHub::default();
        hub.register("conv", "run", "message", 0).unwrap();
        hub.push(
            "run",
            ChatRunEvent::RunCompleted {
                full: "done".into(),
                conversation_revision: 3,
            },
        )
        .unwrap();
        let envelope = hub
            .push(
                "run",
                ChatRunEvent::HookFailed {
                    hook_name: "after".into(),
                    event: "agent_end".into(),
                    message: "boom".into(),
                },
            )
            .expect("hook_failed must land after the run is terminal");
        assert!(matches!(
            envelope.event,
            ChatRunEvent::HookFailed { ref hook_name, .. } if hook_name == "after"
        ));
        assert_eq!(
            hub.runs.get("run").unwrap().snapshot.warnings.len(),
            1,
            "post-terminal hook_failed still folds into the snapshot"
        );
        assert!(
            hub.push(
                "run",
                ChatRunEvent::TextDelta {
                    delta: "late".into(),
                    segment: None,
                },
            )
            .is_err(),
            "content events stay rejected after terminal"
        );
    }

    #[test]
    fn hook_failed_on_unknown_run_is_not_recorded() {
        let mut hub = ChatProtocolHub::default();
        assert!(hub
            .push(
                "missing",
                ChatRunEvent::HookFailed {
                    hook_name: "after".into(),
                    event: "agent_end".into(),
                    message: "boom".into(),
                },
            )
            .is_err());
    }

    #[test]
    fn falls_back_to_snapshot_when_cursor_is_evicted() {
        let mut hub = ChatProtocolHub::default();
        hub.register("conv", "run", "message", 0).unwrap();
        for _ in 0..MAX_REPLAY_EVENTS + 10 {
            hub.push(
                "run",
                ChatRunEvent::TextDelta {
                    delta: "x".into(),
                    segment: None,
                },
            )
            .unwrap();
        }
        let result = hub.sync(&ChatSyncRequest {
            after: None,
            protocol_version: CHAT_PROTOCOL_VERSION,
            conversation_id: "conv".into(),
            cursors: vec![ChatRunCursor {
                run_id: "run".into(),
                last_seq: 1,
            }],
        });
        assert!(matches!(result.runs[0], ChatRunSync::Snapshot { .. }));
    }

    #[test]
    fn journalled_sync_restores_long_answers_and_replays_only_later_commits() {
        use super::super::stream_journal::StreamJournal;
        let dir = tempfile::tempdir().unwrap();
        let mut context = tauri::test::mock_context(tauri::test::noop_assets());
        context.config_mut().app.app_directories_override = Some(
            tauri::utils::config::AppDirectoriesOverride::Root(dir.path().into()),
        );
        let app = tauri::test::mock_builder().build(context).unwrap();
        let conversation = serde_json::from_value(serde_json::json!({
            "id":"conv_sync","title":"sync","model":"test","provider_id":"test",
            "messages":[],"created_at":1,"updated_at":1
        }))
        .unwrap();
        let state = ChatProtocolState::default();
        let mut hub = state.hub();
        hub.register("conv_sync", "run", "msg_text", 1).unwrap();
        let run = hub.runs.get_mut("run").unwrap();
        let journal =
            StreamJournal::new(app.handle(), &conversation, run.snapshot.clone(), |_| {}).unwrap();
        run.journal = Some(journal);
        let text = format!("开头{}结尾", "中文".repeat(100_000));
        let segment = Some(text_segment("answer"));
        hub.push(
            "run",
            ChatRunEvent::TextDelta {
                delta: text.clone(),
                segment: segment.clone(),
            },
        )
        .unwrap();
        let pinned = hub.runs["run"]
            .journal
            .as_ref()
            .unwrap()
            .text_reader()
            .unwrap();
        let mut earlier = hub.runs["run"].snapshot.clone();
        assert!(earlier.content.len() < text.len());
        let next = hub
            .push(
                "run",
                ChatRunEvent::TextDelta {
                    delta: "追加".into(),
                    segment,
                },
            )
            .unwrap();
        drop(hub);
        pinned.restore(&mut earlier).unwrap();
        assert_eq!(earlier.content, text);
        assert_eq!(earlier.segments[0].text.as_ref(), Some(&text));

        let mut request = ChatSyncRequest {
            conversation_id: "conv_sync".into(),
            protocol_version: CHAT_PROTOCOL_VERSION,
            cursors: vec![],
            after: None,
        };
        for cursors in [
            vec![],
            vec![ChatRunCursor {
                run_id: "run".into(),
                last_seq: next.seq + 7,
            }],
        ] {
            request.cursors = cursors;
            let sync = state.sync(&request).unwrap();
            let ChatRunSync::Snapshot { snapshot } = &sync.runs[0] else {
                panic!("missing full snapshot")
            };
            assert_eq!(snapshot.content, format!("{text}追加"));
            assert_eq!(snapshot.segments[0].text.as_ref(), Some(&snapshot.content));
            assert_eq!(snapshot.last_seq, next.seq);
        }

        request.cursors = vec![ChatRunCursor {
            run_id: "run".into(),
            last_seq: earlier.last_seq,
        }];
        let sync = state.sync(&request).unwrap();
        let ChatRunSync::Events { events, .. } = &sync.runs[0] else {
            panic!("missing delta")
        };
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].seq, next.seq);

        let path = app
            .path()
            .app_data_dir()
            .unwrap()
            .join("conversations/.stream-drafts/conv_sync.msg_text.stream.sqlite3");
        let db = rusqlite::Connection::open(path).unwrap();
        db.execute_batch("CREATE TRIGGER reject_text BEFORE INSERT ON text_parts BEGIN SELECT RAISE(ABORT,'disk fault'); END").unwrap();
        let notice = state
            .hub()
            .push(
                "run",
                ChatRunEvent::TextDelta {
                    delta: "未提交".into(),
                    segment: None,
                },
            )
            .unwrap();
        assert!(matches!(
            notice.event,
            ChatRunEvent::StatusNoteUpdated { .. }
        ));
        request.cursors.clear();
        let sync = state.sync(&request).unwrap();
        let ChatRunSync::Snapshot { snapshot } = &sync.runs[0] else {
            panic!("missing committed snapshot")
        };
        assert_eq!(snapshot.content, format!("{text}追加"));
    }

    #[test]
    fn running_snapshot_text_is_capped_keeping_tail() {
        let mut hub = ChatProtocolHub::default();
        hub.register("conv", "run", "message", 0).unwrap();
        let chunk = "中x".repeat(SNAPSHOT_TEXT_MAX_BYTES / 8);
        for _ in 0..3 {
            hub.push(
                "run",
                ChatRunEvent::TextDelta {
                    delta: chunk.clone(),
                    segment: None,
                },
            )
            .unwrap();
        }
        let snapshot = &hub.runs["run"].snapshot;
        assert!(snapshot.content.len() <= SNAPSHOT_TEXT_MAX_BYTES);
        assert!(snapshot.content.ends_with('x'));
        // 裁切必须落在字符边界上，不能产出半个 UTF-8 字符。
        assert!(snapshot.content.is_char_boundary(0));
    }

    #[test]
    fn first_mount_returns_aggregate_snapshot() {
        let mut hub = ChatProtocolHub::default();
        hub.register("conv", "run", "message", 0).unwrap();
        hub.push(
            "run",
            ChatRunEvent::TextDelta {
                delta: "complete state".into(),
                segment: None,
            },
        )
        .unwrap();
        let result = hub.sync(&ChatSyncRequest {
            after: None,
            protocol_version: CHAT_PROTOCOL_VERSION,
            conversation_id: "conv".into(),
            cursors: Vec::new(),
        });
        let ChatRunSync::Snapshot { snapshot } = &result.runs[0] else {
            panic!("expected snapshot");
        };
        assert_eq!(snapshot.content, "complete state");
        assert_eq!(snapshot.last_seq, 2);
    }

    #[test]
    fn recovery_metadata_is_preserved_in_run_started_and_snapshot() {
        let mut hub = ChatProtocolHub::default();
        let recovery = ChatRunRecoveryMetadata {
            active_arm_count: None,
            group_id: "group".to_string(),
            group_size: 2,
            arm_index: 1,
            provider_id: "provider".to_string(),
            model: "model".to_string(),
        };
        let started = hub
            .register_with_recovery("conv", "run", "message", 4, Some(recovery.clone()))
            .unwrap();
        assert_eq!(
            started.event,
            ChatRunEvent::RunStarted {
                recovery: Some(recovery.clone())
            }
        );

        let sync = hub.sync(&ChatSyncRequest {
            after: None,
            protocol_version: CHAT_PROTOCOL_VERSION,
            conversation_id: "conv".to_string(),
            cursors: Vec::new(),
        });
        let ChatRunSync::Snapshot { snapshot } = &sync.runs[0] else {
            panic!("first mount should receive an active run snapshot");
        };
        assert_eq!(snapshot.recovery.as_ref(), Some(&recovery));
    }

    #[test]
    fn between_group_terminals_a_new_window_recovers_the_settled_sibling_too() {
        let mut hub = ChatProtocolHub::default();
        for (index, run_id) in ["settled", "running"].into_iter().enumerate() {
            hub.register_with_recovery(
                "conv",
                run_id,
                run_id,
                0,
                Some(ChatRunRecoveryMetadata {
                    group_id: "group".into(),
                    group_size: 2,
                    active_arm_count: Some(2),
                    arm_index: index as u32,
                    provider_id: "provider".into(),
                    model: "model".into(),
                }),
            )
            .unwrap();
        }
        hub.push(
            "settled",
            ChatRunEvent::RunFailed {
                error: "failed before model execution".into(),
                full: String::new(),
                conversation_revision: 1,
            },
        )
        .unwrap();
        for index in 0..=MAX_COMPLETED_RUNS {
            let run_id = format!("other-run-{index}");
            hub.register("other", &run_id, "message", 0).unwrap();
            hub.push(
                &run_id,
                ChatRunEvent::RunCompleted {
                    full: String::new(),
                    conversation_revision: 1,
                },
            )
            .unwrap();
        }
        let sync = hub.sync(&ChatSyncRequest {
            after: None,
            protocol_version: CHAT_PROTOCOL_VERSION,
            conversation_id: "conv".into(),
            cursors: vec![],
        });
        assert_eq!(sync.runs.len(), 2);
        assert!(sync.runs.iter().any(|run| matches!(run,
            ChatRunSync::Snapshot { snapshot } if snapshot.run_id == "settled" && snapshot.terminal.is_some()
        )));
    }

    #[test]
    fn first_mount_does_not_restore_retained_completed_runs() {
        let mut hub = ChatProtocolHub::default();
        hub.register("conv", "run", "message", 0).unwrap();
        hub.push(
            "run",
            ChatRunEvent::RunCompleted {
                full: "done".into(),
                conversation_revision: 1,
            },
        )
        .unwrap();
        let result = hub.sync(&ChatSyncRequest {
            after: None,
            protocol_version: CHAT_PROTOCOL_VERSION,
            conversation_id: "conv".into(),
            cursors: Vec::new(),
        });
        assert!(result.runs.is_empty());
    }

    #[test]
    fn cursor_ahead_of_server_falls_back_to_snapshot() {
        let mut hub = ChatProtocolHub::default();
        hub.register("conv", "run", "message", 0).unwrap();
        let result = hub.sync(&ChatSyncRequest {
            after: None,
            protocol_version: CHAT_PROTOCOL_VERSION,
            conversation_id: "conv".into(),
            cursors: vec![ChatRunCursor {
                run_id: "run".into(),
                last_seq: 9,
            }],
        });
        assert!(matches!(result.runs[0], ChatRunSync::Snapshot { .. }));
    }

    #[test]
    fn snapshot_accumulates_delta_text_into_segment_timeline() {
        let mut hub = ChatProtocolHub::default();
        hub.register("conv", "run", "message", 0).unwrap();
        let segment = ChatSegmentPayload {
            id: "segment".into(),
            kind: ChatSegmentKind::Text,
            phase: ChatSegmentPhase::ToolLoop,
            order: 1,
            step_number: Some(1),
            round: Some(1),
            text: None,
            tool_call_id: None,
        };
        for delta in ["hel", "lo"] {
            hub.push(
                "run",
                ChatRunEvent::TextDelta {
                    delta: delta.into(),
                    segment: Some(segment.clone()),
                },
            )
            .unwrap();
        }
        assert_eq!(
            hub.runs["run"].snapshot.segments[0].text.as_deref(),
            Some("hello")
        );
        hub.push(
            "run",
            ChatRunEvent::TextSegmentReplaced {
                segment_id: "segment".into(),
                text: "最终🌱".into(),
                content: "最终🌱".into(),
            },
        )
        .unwrap();
        assert_eq!(hub.runs["run"].snapshot.content, "最终🌱");
        assert_eq!(
            hub.runs["run"].snapshot.segments[0].text.as_deref(),
            Some("最终🌱")
        );
        let sync = hub.sync(&ChatSyncRequest {
            after: None,
            protocol_version: CHAT_PROTOCOL_VERSION,
            conversation_id: "conv".into(),
            cursors: vec![],
        });
        let ChatRunSync::Snapshot { snapshot } = &sync.runs[0] else {
            panic!("snapshot missing")
        };
        assert_eq!(snapshot.content, "最终🌱");
    }

    #[test]
    fn empty_delta_with_segment_reserves_its_timeline_slot() {
        // 工具卡 / 内置搜索卡的占位事件：delta 是空的，段本身才是信息（order 决定它插在
        // 时间线哪一格）。快照必须收下它，否则前端流式期间没有卡可渲染。
        let mut hub = ChatProtocolHub::default();
        hub.register("conv", "run", "message", 0).unwrap();
        let tool_slot = ChatSegmentPayload {
            id: "tool-slot".into(),
            kind: ChatSegmentKind::Tool,
            phase: ChatSegmentPhase::ToolLoop,
            order: 1,
            step_number: Some(1),
            round: Some(1),
            text: None,
            tool_call_id: Some("call-1".into()),
        };
        hub.push(
            "run",
            ChatRunEvent::TextDelta {
                delta: String::new(),
                segment: Some(tool_slot),
            },
        )
        .unwrap();
        hub.push(
            "run",
            ChatRunEvent::TextDelta {
                delta: "answer".into(),
                segment: Some(ChatSegmentPayload {
                    id: "text".into(),
                    kind: ChatSegmentKind::Text,
                    phase: ChatSegmentPhase::Plain,
                    order: 2,
                    step_number: None,
                    round: None,
                    text: None,
                    tool_call_id: None,
                }),
            },
        )
        .unwrap();
        let segments = &hub.runs["run"].snapshot.segments;
        assert_eq!(segments.len(), 2);
        assert_eq!(segments[0].id, "tool-slot");
        assert_eq!(segments[0].order, 1);
        assert_eq!(segments[0].tool_call_id.as_deref(), Some("call-1"));
        assert_eq!(segments[1].id, "text");
        assert_eq!(hub.runs["run"].snapshot.content, "answer");
    }

    #[test]
    fn retry_rollback_preserves_prior_output_in_replay_snapshot() {
        let mut hub = ChatProtocolHub::default();
        hub.register("conv", "run", "message", 0).unwrap();
        hub.push(
            "run",
            ChatRunEvent::TextDelta {
                delta: "prior🌱失败".into(),
                segment: None,
            },
        )
        .unwrap();
        hub.push(
            "run",
            ChatRunEvent::ReasoningDelta {
                delta: "thought🌱".into(),
                segment: None,
            },
        )
        .unwrap();
        hub.push(
            "run",
            ChatRunEvent::StreamAttemptDiscarded {
                text_chars: 2,
                reasoning_chars: 1,
                segment_ids: vec![],
                tool_ids: vec![],
            },
        )
        .unwrap();
        hub.push(
            "run",
            ChatRunEvent::StatusNoteUpdated {
                note: Some("重连 1/4".into()),
                retry: None,
            },
        )
        .unwrap();
        let snapshot = &hub.runs["run"].snapshot;
        assert_eq!(snapshot.content, "prior🌱");
        assert_eq!(snapshot.reasoning, "thought");
        assert_eq!(snapshot.status_note.as_deref(), Some("重连 1/4"));
        hub.push(
            "run",
            ChatRunEvent::TextDelta {
                delta: "recovered".into(),
                segment: None,
            },
        )
        .unwrap();
        let snapshot = &hub.runs["run"].snapshot;
        assert_eq!(snapshot.content, "prior🌱recovered");
        assert!(snapshot.status_note.is_none());
    }

    #[test]
    fn empty_failure_terminal_preserves_accumulated_snapshot_content() {
        let mut hub = ChatProtocolHub::default();
        hub.register("conv", "run", "message", 0).unwrap();
        hub.push(
            "run",
            ChatRunEvent::TextDelta {
                delta: "partial".into(),
                segment: None,
            },
        )
        .unwrap();
        hub.push(
            "run",
            ChatRunEvent::RunFailed {
                error: "disconnected".into(),
                full: String::new(),
                conversation_revision: 1,
            },
        )
        .unwrap();
        assert_eq!(hub.runs["run"].snapshot.content, "partial");
    }

    #[test]
    fn sequence_allocation_is_monotonic_under_concurrent_callers() {
        let hub = std::sync::Arc::new(std::sync::Mutex::new(ChatProtocolHub::default()));
        hub.lock()
            .unwrap()
            .register("conv", "run", "message", 0)
            .unwrap();
        let workers: Vec<_> = (0..16)
            .map(|_| {
                let hub = hub.clone();
                std::thread::spawn(move || {
                    hub.lock()
                        .unwrap()
                        .push(
                            "run",
                            ChatRunEvent::TextDelta {
                                delta: "x".into(),
                                segment: None,
                            },
                        )
                        .unwrap()
                        .seq
                })
            })
            .collect();
        let mut sequences: Vec<_> = workers
            .into_iter()
            .map(|worker| worker.join().unwrap())
            .collect();
        sequences.sort_unstable();
        assert_eq!(sequences, (2..=17).collect::<Vec<_>>());
    }

    fn pending_text(delta: &str, segment: Option<ChatSegmentPayload>) -> PendingDelta {
        PendingDelta {
            kind: PendingDeltaKind::Text,
            delta: delta.to_string(),
            segment,
            buffered_at: Instant::now(),
        }
    }

    fn text_segment(id: &str) -> ChatSegmentPayload {
        ChatSegmentPayload {
            id: id.to_string(),
            kind: ChatSegmentKind::Text,
            phase: ChatSegmentPhase::Plain,
            order: 0,
            step_number: None,
            round: None,
            text: None,
            tool_call_id: None,
        }
    }

    #[test]
    fn recovered_segments_keep_order_when_a_delta_moves_an_earlier_segment() {
        let mut hub = ChatProtocolHub::default();
        hub.register("conv", "run", "message", 0).unwrap();
        for (id, order, delta) in [
            ("first", 1, "a"),
            ("last", 3, "c"),
            ("last", 3, "d"),
            ("next", 2, "b"),
            ("first", 4, "e"),
        ] {
            let segment = ChatSegmentPayload {
                order,
                ..text_segment(id)
            };
            hub.push(
                "run",
                ChatRunEvent::TextDelta {
                    delta: delta.into(),
                    segment: Some(segment),
                },
            )
            .unwrap();
        }

        let result = hub.sync(&ChatSyncRequest {
            after: None,
            protocol_version: CHAT_PROTOCOL_VERSION,
            conversation_id: "conv".into(),
            cursors: vec![],
        });
        let ChatRunSync::Snapshot { snapshot } = &result.runs[0] else {
            panic!("new window should recover the current segments");
        };
        let segments: Vec<_> = snapshot
            .segments
            .iter()
            .map(|segment| (segment.id.as_str(), segment.order, segment.text.as_deref()))
            .collect();
        assert_eq!(
            segments,
            [
                ("next", 2, Some("b")),
                ("last", 3, Some("cd")),
                ("first", 4, Some("ae")),
            ]
        );
    }

    #[test]
    fn buffered_deltas_merge_into_single_event_with_identical_fold() {
        let mut hub = ChatProtocolHub::default();
        hub.register("conv", "run", "message", 0).unwrap();
        let (envelopes, schedule) = hub.buffer_delta("run", pending_text("你好", None)).unwrap();
        assert!(envelopes.is_empty());
        assert!(schedule);
        let (envelopes, schedule) = hub
            .buffer_delta("run", pending_text("，世界", None))
            .unwrap();
        assert!(envelopes.is_empty());
        // 已有一个在飞的延迟冲刷，不重复调度。
        assert!(!schedule);
        // 缓冲期间不占 seq、不进快照。
        assert_eq!(hub.runs["run"].snapshot.last_seq, 1);
        assert_eq!(hub.runs["run"].snapshot.content, "");
        let flushed = hub.flush_pending_delta("run").unwrap();
        assert_eq!(flushed.seq, 2);
        assert!(matches!(
            &flushed.event,
            ChatRunEvent::TextDelta { delta, .. } if delta == "你好，世界"
        ));
        assert_eq!(hub.runs["run"].snapshot.content, "你好，世界");
        assert!(hub.flush_pending_delta("run").is_none());
    }

    #[test]
    fn segment_switch_flushes_previous_buffer_in_arrival_order() {
        let mut hub = ChatProtocolHub::default();
        hub.register("conv", "run", "message", 0).unwrap();
        hub.buffer_delta("run", pending_text("a", Some(text_segment("seg_1"))))
            .unwrap();
        let (envelopes, _) = hub
            .buffer_delta("run", pending_text("b", Some(text_segment("seg_2"))))
            .unwrap();
        // 段位切换：旧缓冲立即入库，seq 在新缓冲之前。
        assert_eq!(envelopes.len(), 1);
        assert!(matches!(
            &envelopes[0].event,
            ChatRunEvent::TextDelta { delta, segment: Some(segment) }
                if delta == "a" && segment.id == "seg_1"
        ));
        let flushed = hub.flush_pending_delta("run").unwrap();
        assert!(flushed.seq > envelopes[0].seq);
        assert!(matches!(
            &flushed.event,
            ChatRunEvent::TextDelta { delta, segment: Some(segment) }
                if delta == "b" && segment.id == "seg_2"
        ));
    }

    #[test]
    fn oversized_buffer_flushes_immediately() {
        let mut hub = ChatProtocolHub::default();
        hub.register("conv", "run", "message", 0).unwrap();
        let (envelopes, schedule) = hub
            .buffer_delta(
                "run",
                pending_text(&"x".repeat(DELTA_COALESCE_MAX_BYTES), None),
            )
            .unwrap();
        assert_eq!(envelopes.len(), 1);
        assert!(!schedule);
        assert!(hub.runs["run"].pending_delta.is_none());
    }

    #[test]
    fn buffer_delta_refuses_unknown_and_terminal_runs() {
        let mut hub = ChatProtocolHub::default();
        assert!(hub
            .buffer_delta("missing", pending_text("x", None))
            .is_err());
        hub.register("conv", "run", "message", 0).unwrap();
        hub.push(
            "run",
            ChatRunEvent::RunCompleted {
                full: String::new(),
                conversation_revision: 1,
            },
        )
        .unwrap();
        assert!(hub.buffer_delta("run", pending_text("x", None)).is_err());
    }

    #[test]
    fn oversized_event_falls_back_to_snapshot_when_replay_is_empty() {
        let mut hub = ChatProtocolHub::default();
        hub.register("conv", "run", "message", 0).unwrap();
        hub.push(
            "run",
            ChatRunEvent::TextDelta {
                delta: "x".repeat(MAX_REPLAY_BYTES + 1),
                segment: Some(text_segment("first")),
            },
        )
        .unwrap();
        assert!(hub.runs["run"].replay.is_empty());
        let result = hub.sync(&ChatSyncRequest {
            after: None,
            protocol_version: CHAT_PROTOCOL_VERSION,
            conversation_id: "conv".into(),
            cursors: vec![ChatRunCursor {
                run_id: "run".into(),
                last_seq: 1,
            }],
        });
        let ChatRunSync::Snapshot { snapshot } = &result.runs[0] else {
            panic!("oversized first delta must restore from a bounded snapshot");
        };
        assert_eq!(snapshot.content.len(), SNAPSHOT_TEXT_MAX_BYTES);
        assert_eq!(
            snapshot.segments[0].text.as_ref().unwrap().len(),
            SNAPSHOT_SEGMENT_MAX_BYTES
        );
    }

    #[test]
    fn long_terminal_text_uses_persisted_content_and_keeps_streamed_snapshot_text() {
        let mut hub = ChatProtocolHub::default();
        hub.register("conv", "run", "message", 0).unwrap();
        let streamed = "streamed content\n".repeat(500);
        hub.push(
            "run",
            ChatRunEvent::TextDelta {
                delta: streamed.clone(),
                segment: None,
            },
        )
        .unwrap();
        let full = "\0🌱".repeat(10_000);
        let envelope = hub
            .push("run", terminal_run_event(&full, &full, 1))
            .unwrap();
        let ChatRunEvent::RunFailed {
            full,
            error,
            conversation_revision,
        } = &envelope.event
        else {
            panic!("expected failure acknowledgement");
        };
        assert_eq!(*conversation_revision, 1);
        assert!(full.is_empty());
        assert!(error.len() <= TERMINAL_TEXT_MAX_BYTES);
        assert!(error.ends_with('🌱'));
        assert!(serde_json::to_vec(&envelope).unwrap().len() < 8192);
        assert_eq!(hub.runs["run"].snapshot.content, streamed);
    }

    #[test]
    fn recovered_snapshot_preserves_short_terminal_text_that_corrects_streamed_draft() {
        let mut hub = ChatProtocolHub::default();
        hub.register("conv", "run", "message", 0).unwrap();
        hub.push(
            "run",
            ChatRunEvent::TextDelta {
                delta: "draft".repeat(MAX_REPLAY_BYTES / 5 + 1),
                segment: None,
            },
        )
        .unwrap();
        hub.push("run", terminal_run_event("done", "corrected", 2))
            .unwrap();

        let result = hub.sync(&ChatSyncRequest {
            after: None,
            protocol_version: CHAT_PROTOCOL_VERSION,
            conversation_id: "conv".into(),
            cursors: vec![ChatRunCursor {
                run_id: "run".into(),
                last_seq: 1,
            }],
        });
        let ChatRunSync::Snapshot { snapshot } = &result.runs[0] else {
            panic!("the oversized draft requires snapshot recovery");
        };
        assert_eq!(snapshot.content, "corrected");
    }

    #[test]
    fn resolved_consent_and_user_prompt_are_removed_from_snapshot() {
        let mut hub = ChatProtocolHub::default();
        hub.register("conv", "run", "message", 0).unwrap();
        hub.push("run", ChatRunEvent::SessionConsentRequested)
            .unwrap();
        for id in ["interaction-1", "interaction-2"] {
            hub.push(
                "run",
                ChatRunEvent::UserPromptRequested {
                    interaction_id: id.into(),
                    tool_call_id: "same-tool".into(),
                    name: "ask_user".into(),
                    source: "native".into(),
                    prompt: ChatAskUserPromptPayload {
                        title: None,
                        questions: Vec::new(),
                    },
                    structured_content: None,
                },
            )
            .unwrap();
        }

        hub.resolve_session_consent("run");
        let resolved = hub
            .resolve_user_prompt("run", "interaction-1")
            .expect("resolution must reach live clients");
        assert!(matches!(
            resolved.event,
            ChatRunEvent::UserPromptResolved { .. }
        ));
        assert!(hub.resolve_user_prompt("run", "interaction-1").is_none());
        assert_eq!(hub.runs["run"].snapshot.pending_interactions.len(), 1);
        assert!(hub.resolve_user_prompt("run", "interaction-2").is_some());
        assert!(hub.runs["run"].snapshot.pending_interactions.is_empty());
    }

    #[test]
    fn parallel_tool_completion_keeps_other_pending_session_consent() {
        // 工具 A 弹会话授权、同轮工具 B 完成：B 的 tool_updated 不能把 A 的授权卡清掉。
        let mut hub = ChatProtocolHub::default();
        hub.register("conv", "run", "message", 0).unwrap();
        hub.push("run", ChatRunEvent::SessionConsentRequested)
            .unwrap();
        let record: crate::chat::ToolCallRecord = serde_json::from_value(serde_json::json!({
            "id": "tool-b",
            "name": "read_file",
            "status": "success"
        }))
        .unwrap();
        hub.push(
            "run",
            ChatRunEvent::ToolUpdated {
                tool: ChatToolPayload::from_record(&record, String::new()),
            },
        )
        .unwrap();

        assert_eq!(
            hub.runs["run"].snapshot.pending_interactions,
            vec![ChatPendingInteractionSnapshot::SessionConsentRequested]
        );

        hub.resolve_session_consent("run");
        assert!(hub.runs["run"].snapshot.pending_interactions.is_empty());
    }

    #[test]
    fn sync_marks_evicted_cursor_for_persisted_conversation_fallback() {
        let mut hub = ChatProtocolHub::default();
        let result = hub.sync(&ChatSyncRequest {
            after: None,
            protocol_version: CHAT_PROTOCOL_VERSION,
            conversation_id: "conv".into(),
            cursors: vec![ChatRunCursor {
                run_id: "evicted-run".into(),
                last_seq: 9,
            }],
        });
        assert_eq!(result.missing_run_ids, vec!["evicted-run"]);
        assert!(result.runs.is_empty());
    }

    #[test]
    fn completed_run_cleanup_enforces_ttl_and_global_limit() {
        let mut hub = ChatProtocolHub::default();
        for index in 0..MAX_COMPLETED_RUNS + 3 {
            let run_id = format!("run-{index}");
            hub.register("conv", &run_id, "message", 0).unwrap();
            hub.push(
                &run_id,
                ChatRunEvent::RunCompleted {
                    full: String::new(),
                    conversation_revision: 1,
                },
            )
            .unwrap();
        }
        hub.prune();
        assert_eq!(hub.runs.len(), MAX_COMPLETED_RUNS);

        let expired = hub.runs.keys().next().unwrap().clone();
        hub.runs.get_mut(&expired).unwrap().terminal_at =
            Some(Instant::now() - COMPLETED_RUN_TTL - Duration::from_secs(1));
        hub.prune();
        assert!(!hub.runs.contains_key(&expired));
    }

    #[test]
    fn all_filter_accepts_every_conversation_until_exclusive_high_frequency() {
        let all = ChatProtocolFilter::All;
        let popout = ChatProtocolFilter::Conversation("conv-a".into());

        assert!(all.accepts("conv-a", false, false));
        assert!(all.accepts("conv-b", true, false));
        assert!(popout.accepts("conv-a", true, true));
        assert!(!popout.accepts("conv-b", true, true));

        assert!(
            all.accepts("conv-a", false, true),
            "lifecycle edges still reach the main window"
        );
        assert!(
            !all.accepts("conv-a", true, true),
            "token stream of a popped conversation stays off the main window"
        );
        assert!(all.accepts("conv-b", true, false));
        assert!(
            all.accepts("conv-a", true, false),
            "no live Conversation subscriber → do not black-hole tokens"
        );
    }

    #[test]
    fn popped_conversation_does_not_black_hole_when_popout_subscribed_as_all() {
        let all = ChatProtocolFilter::All;
        let popout = ChatProtocolFilter::Conversation("conv-a".into());
        let both_all = labels_matching_filters(
            [("chat", &all), ("chat-popout-conv-a", &all)],
            "conv-a",
            true,
        );
        assert_eq!(
            both_all,
            vec!["chat".to_string(), "chat-popout-conv-a".to_string()],
            "a popout that subscribed as All must still receive tokens"
        );

        let exclusive = labels_matching_filters(
            [("chat", &all), ("chat-popout-conv-a", &popout)],
            "conv-a",
            true,
        );
        assert_eq!(exclusive, vec!["chat-popout-conv-a".to_string()]);

        let lifecycle = labels_matching_filters(
            [("chat", &all), ("chat-popout-conv-a", &popout)],
            "conv-a",
            false,
        );
        assert_eq!(
            lifecycle,
            vec!["chat".to_string(), "chat-popout-conv-a".to_string()]
        );
    }

    #[test]
    fn run_delta_is_high_frequency_but_run_started_is_not() {
        let delta = ChatProtocolEvent::Run(ChatRunEventEnvelope {
            protocol_version: CHAT_PROTOCOL_VERSION,
            scope: ChatProtocolScope::Run,
            conversation_id: "conv-a".into(),
            run_id: "run".into(),
            message_id: "msg".into(),
            seq: 2,
            base_revision: 0,
            event: ChatRunEvent::TextDelta {
                delta: "x".into(),
                segment: None,
            },
        });
        let started = ChatProtocolEvent::Run(ChatRunEventEnvelope {
            protocol_version: CHAT_PROTOCOL_VERSION,
            scope: ChatProtocolScope::Run,
            conversation_id: "conv-a".into(),
            run_id: "run".into(),
            message_id: "msg".into(),
            seq: 1,
            base_revision: 0,
            event: ChatRunEvent::RunStarted { recovery: None },
        });
        assert!(delta.is_high_frequency());
        assert!(!started.is_high_frequency());
        assert_eq!(delta.conversation_id(), "conv-a");
    }
}
