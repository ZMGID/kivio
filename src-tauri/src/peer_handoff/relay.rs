//! Read-only cross-machine SSE thread streaming (`PeerThreadRelay`), history paging,
//! item detail inspection, and event-driven delegated task completion watching.
//!
//! Receiving peer endpoints:
//! - `GET /peer/v1/thread-stream?thread=<id>` (SSE with 20s heartbeat & 30s link recheck)
//! - `GET /peer/v1/thread-history?thread=<id>&cursor=<cursor>&limit=<n>`
//! - `GET /peer/v1/thread-item?thread=<id>&item=<item_id>`
//!
//! Relay client:
//! - Streams live updates over an existing `PeerLink` without requiring the watching client
//!   to pair directly with the remote machine.
//! - Enforces a 75s silent-stream timeout when heartbeats stop arriving.

use std::collections::HashMap;
use std::convert::Infallible;
use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use axum::{
    body::Body,
    http::{header, HeaderMap, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use chrono::Utc;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::sync::{broadcast, mpsc, oneshot};
use uuid::Uuid;

use super::store::{
    peer_http_client, probe_timeout_for_url, AuthenticatedIncomingLink, PeerLinkErrorReason,
    PeerLinkStore, LINK_EXPIRES_AT_HEADER, LINK_LABEL_HEADER, MODE_LIMIT_HEADER,
    SENDER_THREAD_HEADER,
};

pub const THREAD_STREAM_PATH: &str = "/peer/v1/thread-stream";
pub const THREAD_HISTORY_PATH: &str = "/peer/v1/thread-history";
pub const THREAD_ITEM_PATH: &str = "/peer/v1/thread-item";

/// Receiving peer sends an SSE heartbeat every 20 seconds.
pub const DEFAULT_SSE_HEARTBEAT_INTERVAL: Duration = Duration::from_secs(20);
/// Receiving peer re-verifies link session validity every 30 seconds (in addition to instant watch revocation).
pub const DEFAULT_ACCESS_RECHECK_INTERVAL: Duration = Duration::from_secs(30);
/// Relay client aborts a quiet SSE stream after 75 seconds with no bytes or heartbeats.
pub const DEFAULT_SILENT_STREAM_TIMEOUT: Duration = Duration::from_secs(75);

const INITIAL_SNAPSHOT_MESSAGE_LIMIT: usize = 40;
const INITIAL_SNAPSHOT_MAX_BYTES: usize = 512 * 1024;
const DEFAULT_HISTORY_PAGE_LIMIT: usize = 25;
const MAX_HISTORY_PAGE_LIMIT: usize = 100;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PeerThreadMessageSummary {
    pub id: String,
    pub role: String,
    pub content: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stream_outcome: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tool_call_ids: Vec<String>,
    pub timestamp: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PeerThreadSnapshot {
    pub thread_id: String,
    pub title: String,
    /// `"idle" | "running" | "queued" | "completed" | "failed" | "cancelled" | "interrupted" | "declined" | "awaiting_approval"`
    pub status: String,
    pub revision: u64,
    pub updated_at: i64,
    pub messages: Vec<PeerThreadMessageSummary>,
    pub has_more_history: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub history_cursor: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_run: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub response: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "kind", rename_all = "snake_case", rename_all_fields = "camelCase")]
pub enum PeerThreadStreamItem {
    Snapshot {
        snapshot: PeerThreadSnapshot,
    },
    Delta {
        thread_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        run_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        message_id: Option<String>,
        /// `"text" | "reasoning"`
        channel: String,
        delta: String,
        seq: u64,
    },
    ToolUpdate {
        thread_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        message_id: Option<String>,
        tool: Value,
        seq: u64,
    },
    StatusChanged {
        thread_id: String,
        status: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        response: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        output: Option<Value>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
        seq: u64,
    },
    ProtocolEvent {
        thread_id: String,
        event: Value,
        seq: u64,
    },
}

impl PeerThreadStreamItem {
    pub fn terminal_status(&self) -> Option<&str> {
        let status = match self {
            Self::Snapshot { snapshot } => snapshot.status.as_str(),
            Self::StatusChanged { status, .. } => status.as_str(),
            Self::ProtocolEvent { event, .. } => {
                match event.get("type").and_then(Value::as_str) {
                    Some("run_completed") => "completed",
                    Some("run_failed") => "failed",
                    Some("run_cancelled") => "cancelled",
                    _ => return None,
                }
            }
            _ => return None,
        };
        is_terminal_status(status).then_some(status)
    }
}

pub fn is_terminal_status(status: &str) -> bool {
    matches!(
        status,
        "completed" | "failed" | "cancelled" | "interrupted" | "declined"
    )
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PeerThreadHistoryPage {
    pub thread_id: String,
    pub messages: Vec<PeerThreadMessageSummary>,
    pub next_cursor: Option<String>,
    pub has_more: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PeerThreadItemDetail {
    pub thread_id: String,
    pub item_id: String,
    /// `"message" | "tool_call"`
    pub kind: String,
    pub item: Value,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PeerThreadReadErrorReason {
    Disabled,
    UnknownLink,
    Expired,
    Incompatible,
    Rejected,
    ThreadNotFound,
    ItemNotFound,
    Unreachable,
}

impl PeerThreadReadErrorReason {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Disabled => "disabled",
            Self::UnknownLink => "unknown_link",
            Self::Expired => "expired",
            Self::Incompatible => "incompatible",
            Self::Rejected => "rejected",
            Self::ThreadNotFound => "thread_not_found",
            Self::ItemNotFound => "item_not_found",
            Self::Unreachable => "unreachable",
        }
    }
}

#[derive(Debug, Clone)]
pub struct PeerThreadReadError {
    pub reason: PeerThreadReadErrorReason,
    pub label: Option<String>,
    pub message: String,
}

impl PeerThreadReadError {
    pub fn new(
        reason: PeerThreadReadErrorReason,
        label: Option<String>,
        message: impl Into<String>,
    ) -> Self {
        Self {
            reason,
            label,
            message: message.into(),
        }
    }
}

impl fmt::Display for PeerThreadReadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for PeerThreadReadError {}

/// Abstraction over local thread storage & live run state so both Tauri `AppHandle` hosts
/// and standalone multi-instance TCP tests share the exact same SSE streaming implementation.
pub trait ThreadReadBackend: Send + Sync + 'static {
    fn read_snapshot(
        &self,
        link: &AuthenticatedIncomingLink,
        requested_thread: &str,
    ) -> Result<Option<PeerThreadSnapshot>, String>;

    fn read_history_page(
        &self,
        link: &AuthenticatedIncomingLink,
        requested_thread: &str,
        cursor: Option<&str>,
        limit: usize,
    ) -> Result<Option<PeerThreadHistoryPage>, String>;

    fn read_item_detail(
        &self,
        link: &AuthenticatedIncomingLink,
        requested_thread: &str,
        item_id: &str,
    ) -> Result<Option<PeerThreadItemDetail>, String>;
}

#[derive(Debug, Clone)]
struct BroadcastEnvelope {
    thread_id: String,
    aliases: Vec<String>,
    item: PeerThreadStreamItem,
}

#[derive(Clone)]
pub struct RelayTimingConfig {
    pub heartbeat_interval: Duration,
    pub access_recheck_interval: Duration,
    pub silent_stream_timeout: Duration,
}

impl Default for RelayTimingConfig {
    fn default() -> Self {
        Self {
            heartbeat_interval: DEFAULT_SSE_HEARTBEAT_INTERVAL,
            access_recheck_interval: DEFAULT_ACCESS_RECHECK_INTERVAL,
            silent_stream_timeout: DEFAULT_SILENT_STREAM_TIMEOUT,
        }
    }
}

/// Broadcasts live thread stream items to connected peer SSE subscribers.
#[derive(Clone)]
pub struct PeerThreadEventHub {
    sender: broadcast::Sender<BroadcastEnvelope>,
    seq: Arc< std::sync::atomic::AtomicU64 >,
    pub timing: RelayTimingConfig,
}

impl Default for PeerThreadEventHub {
    fn default() -> Self {
        Self::new(RelayTimingConfig::default())
    }
}

impl PeerThreadEventHub {
    pub fn new(timing: RelayTimingConfig) -> Self {
        let (sender, _) = broadcast::channel(512);
        Self {
            sender,
            seq: Arc::new(std::sync::atomic::AtomicU64::new(1)),
            timing,
        }
    }

    pub fn next_seq(&self) -> u64 {
        self.seq.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    }

    pub fn publish(
        &self,
        thread_id: impl Into<String>,
        aliases: Vec<String>,
        item: PeerThreadStreamItem,
    ) {
        let _ = self.sender.send(BroadcastEnvelope {
            thread_id: thread_id.into(),
            aliases,
            item,
        });
    }

    pub fn publish_delta(
        &self,
        thread_id: &str,
        run_id: Option<String>,
        message_id: Option<String>,
        channel: &str,
        delta: impl Into<String>,
    ) {
        let seq = self.next_seq();
        self.publish(
            thread_id.to_owned(),
            Vec::new(),
            PeerThreadStreamItem::Delta {
                thread_id: thread_id.to_owned(),
                run_id,
                message_id,
                channel: channel.to_owned(),
                delta: delta.into(),
                seq,
            },
        );
    }

    pub fn publish_status(
        &self,
        thread_id: &str,
        aliases: Vec<String>,
        status: &str,
        response: Option<String>,
        output: Option<Value>,
        error: Option<String>,
    ) {
        let seq = self.next_seq();
        self.publish(
            thread_id.to_owned(),
            aliases,
            PeerThreadStreamItem::StatusChanged {
                thread_id: thread_id.to_owned(),
                status: status.to_owned(),
                response,
                output,
                error,
                seq,
            },
        );
    }

    pub fn publish_chat_protocol_event(
        &self,
        event: &crate::chat::protocol::ChatProtocolEvent,
    ) {
        let Ok(value) = serde_json::to_value(event) else {
            return;
        };
        let Some(conv_id) = value.get("conversationId").and_then(Value::as_str) else {
            return;
        };
        let seq = self.next_seq();
        self.publish(
            conv_id.to_owned(),
            Vec::new(),
            PeerThreadStreamItem::ProtocolEvent {
                thread_id: conv_id.to_owned(),
                event: value,
                seq,
            },
        );
    }
}

/// Real `AppHandle`-backed thread reader reading `ConversationRepository`, `ChatProtocolState`,
/// and `OrchestrationQueue`.
pub struct AppThreadReadBackend {
    app: tauri::AppHandle,
    /// Optional lookup of delegated peer-host task UUID -> `(conversation_id, phase_status)`.
    task_resolver: Option<Arc<dyn Fn(Uuid, Uuid) -> Option<(Option<String>, String)> + Send + Sync>>,
}

impl AppThreadReadBackend {
    pub fn new(
        app: tauri::AppHandle,
        task_resolver: Option<
            Arc<dyn Fn(Uuid, Uuid) -> Option<(Option<String>, String)> + Send + Sync>,
        >,
    ) -> Self {
        Self { app, task_resolver }
    }

    fn resolve_target_conversation(
        &self,
        link: &AuthenticatedIncomingLink,
        requested: &str,
    ) -> Option<(Option<String>, Option<String>)> {
        if requested.starts_with("conv_") {
            return Some((Some(requested.to_owned()), None));
        }
        if let (Some(resolver), Ok(job_id)) = (&self.task_resolver, Uuid::parse_str(requested)) {
            if let Some((thread_opt, phase_status)) = resolver(link.link_id, job_id) {
                return Some((thread_opt, Some(phase_status)));
            }
        }
        Some((Some(requested.to_owned()), None))
    }
}

impl ThreadReadBackend for AppThreadReadBackend {
    fn read_snapshot(
        &self,
        link: &AuthenticatedIncomingLink,
        requested_thread: &str,
    ) -> Result<Option<PeerThreadSnapshot>, String> {
        use tauri::Manager as _;
        let Some((conv_id_opt, pending_status)) =
            self.resolve_target_conversation(link, requested_thread)
        else {
            return Ok(None);
        };

        let Some(conv_id) = conv_id_opt else {
            // Task is still awaiting approval / declined / cancelled before child conversation creation.
            return Ok(Some(PeerThreadSnapshot {
                thread_id: requested_thread.to_owned(),
                title: "Delegated task".into(),
                status: pending_status.unwrap_or_else(|| "awaiting_approval".into()),
                revision: 0,
                updated_at: Utc::now().timestamp_millis(),
                messages: Vec::new(),
                has_more_history: false,
                history_cursor: None,
                active_run: None,
                output: None,
                response: None,
                error: None,
            }));
        };

        let Ok(conv) = crate::chat::storage::load_conversation(&self.app, &conv_id) else {
            return Ok(None);
        };

        let active_run = self
            .app
            .try_state::<crate::state::AppState>()
            .and_then(|st| {
                st.chat_protocol()
                    .single_running(&conv_id, |run| serde_json::to_value(run).ok())
                    .flatten()
                    .or_else(|| {
                        st.chat_runtime()
                            .has_active_reply(&conv_id)
                            .then(|| json!({ "active": true }))
                    })
            });

        let status = if active_run.is_some() {
            "running".to_owned()
        } else if let Some(phase) = pending_status {
            if phase == "submitted" {
                infer_conversation_status(&conv)
            } else {
                phase
            }
        } else {
            infer_conversation_status(&conv)
        };

        let total = conv.messages.len();
        let mut window = Vec::new();
        let mut approx_bytes = 0usize;
        let mut oldest_idx = total;
        for (idx, msg) in conv.messages.iter().enumerate().rev() {
            if window.len() >= INITIAL_SNAPSHOT_MESSAGE_LIMIT {
                break;
            }
            let summary = summarize_chat_message(msg);
            let entry_bytes = summary.content.len() + 256;
            if !window.is_empty() && approx_bytes + entry_bytes > INITIAL_SNAPSHOT_MAX_BYTES {
                break;
            }
            approx_bytes += entry_bytes;
            oldest_idx = idx;
            window.push(summary);
        }
        window.reverse();

        let has_more_history = oldest_idx > 0;
        let history_cursor = has_more_history
            .then(|| window.first().map(|m| m.id.clone()))
            .flatten();
        let response = conv
            .messages
            .iter()
            .rev()
            .find(|m| m.role == "assistant" && !m.content.trim().is_empty())
            .map(|m| truncate_str(&m.content, 16_384));

        Ok(Some(PeerThreadSnapshot {
            thread_id: conv.id,
            title: conv.title,
            status,
            revision: conv.revision,
            updated_at: conv.updated_at,
            messages: window,
            has_more_history,
            history_cursor,
            active_run,
            output: None,
            response,
            error: None,
        }))
    }

    fn read_history_page(
        &self,
        link: &AuthenticatedIncomingLink,
        requested_thread: &str,
        cursor: Option<&str>,
        limit: usize,
    ) -> Result<Option<PeerThreadHistoryPage>, String> {
        let Some(( Some(conv_id), _ )) =
            self.resolve_target_conversation(link, requested_thread)
        else {
            return Ok(None);
        };
        let Ok(conv) = crate::chat::storage::load_conversation(&self.app, &conv_id) else {
            return Ok(None);
        };
        Ok(Some(slice_history_page(
            &conv.id,
            &conv.messages.iter().map(summarize_chat_message).collect::<Vec<_>>(),
            cursor,
            limit,
        )))
    }

    fn read_item_detail(
        &self,
        link: &AuthenticatedIncomingLink,
        requested_thread: &str,
        item_id: &str,
    ) -> Result<Option<PeerThreadItemDetail>, String> {
        let Some(( Some(conv_id), _ )) =
            self.resolve_target_conversation(link, requested_thread)
        else {
            return Ok(None);
        };
        let Ok(conv) = crate::chat::storage::load_conversation(&self.app, &conv_id) else {
            return Ok(None);
        };
        for msg in &conv.messages {
            if msg.id == item_id {
                return Ok(Some(PeerThreadItemDetail {
                    thread_id: conv.id,
                    item_id: item_id.to_owned(),
                    kind: "message".into(),
                    item: json!({
                        "id": msg.id,
                        "role": msg.role,
                        "content": msg.content,
                        "reasoning": msg.reasoning,
                        "model": msg.model,
                        "providerId": msg.provider_id,
                        "streamOutcome": msg.stream_outcome,
                        "timestamp": msg.timestamp,
                        "toolCalls": msg.tool_calls,
                        "artifacts": msg.artifacts,
                    }),
                }));
            }
            for tc in &msg.tool_calls {
                if tc.id == item_id {
                    return Ok(Some(PeerThreadItemDetail {
                        thread_id: conv.id,
                        item_id: item_id.to_owned(),
                        kind: "tool_call".into(),
                        item: serde_json::to_value(tc).unwrap_or(Value::Null),
                    }));
                }
            }
        }
        Ok(Some(PeerThreadItemDetail {
            thread_id: conv.id,
            item_id: item_id.to_owned(),
            kind: "not_found".into(),
            item: Value::Null,
        }))
    }
}

/// In-memory thread backend for multi-instance TCP integration tests and headless fixtures.
#[derive(Default, Clone)]
pub struct InMemoryThreadBackend {
    threads: Arc<Mutex<HashMap<String, PeerThreadSnapshot>>>,
    items: Arc<Mutex<HashMap<(String, String), PeerThreadItemDetail>>>,
}

impl InMemoryThreadBackend {
    pub fn upsert_thread(&self, snapshot: PeerThreadSnapshot) {
        self.threads
            .lock()
            .insert(snapshot.thread_id.clone(), snapshot);
    }

    pub fn upsert_item(&self, detail: PeerThreadItemDetail) {
        self.items
            .lock()
            .insert((detail.thread_id.clone(), detail.item_id.clone()), detail);
    }
}

impl ThreadReadBackend for InMemoryThreadBackend {
    fn read_snapshot(
        &self,
        _link: &AuthenticatedIncomingLink,
        requested_thread: &str,
    ) -> Result<Option<PeerThreadSnapshot>, String> {
        let guard = self.threads.lock();
        let Some(full) = guard.get(requested_thread) else {
            return Ok(None);
        };
        let mut snap = full.clone();
        if snap.messages.len() > INITIAL_SNAPSHOT_MESSAGE_LIMIT {
            let start = snap.messages.len() - INITIAL_SNAPSHOT_MESSAGE_LIMIT;
            snap.messages = snap.messages[start..].to_vec();
            snap.has_more_history = true;
            snap.history_cursor = snap.messages.first().map(|m| m.id.clone());
        }
        Ok(Some(snap))
    }

    fn read_history_page(
        &self,
        _link: &AuthenticatedIncomingLink,
        requested_thread: &str,
        cursor: Option<&str>,
        limit: usize,
    ) -> Result<Option<PeerThreadHistoryPage>, String> {
        let guard = self.threads.lock();
        let Some(full) = guard.get(requested_thread) else {
            return Ok(None);
        };
        Ok(Some(slice_history_page(
            &full.thread_id,
            &full.messages,
            cursor,
            limit,
        )))
    }

    fn read_item_detail(
        &self,
        _link: &AuthenticatedIncomingLink,
        requested_thread: &str,
        item_id: &str,
    ) -> Result<Option<PeerThreadItemDetail>, String> {
        if let Some(detail) = self
            .items
            .lock()
            .get(&(requested_thread.to_owned(), item_id.to_owned()))
            .cloned()
        {
            return Ok(Some(detail));
        }
        let guard = self.threads.lock();
        let Some(full) = guard.get(requested_thread) else {
            return Ok(None);
        };
        if let Some(msg) = full.messages.iter().find(|m| m.id == item_id) {
            return Ok(Some(PeerThreadItemDetail {
                thread_id: full.thread_id.clone(),
                item_id: item_id.to_owned(),
                kind: "message".into(),
                item: serde_json::to_value(msg).unwrap_or(Value::Null),
            }));
        }
        Ok(Some(PeerThreadItemDetail {
            thread_id: full.thread_id.clone(),
            item_id: item_id.to_owned(),
            kind: "not_found".into(),
            item: Value::Null,
        }))
    }
}

fn slice_history_page(
    thread_id: &str,
    all_messages: &[PeerThreadMessageSummary],
    cursor: Option<&str>,
    limit: usize,
) -> PeerThreadHistoryPage {
    let limit = limit.clamp(1, MAX_HISTORY_PAGE_LIMIT);
    let end_idx = match cursor {
        Some(c) if !c.trim().is_empty() => all_messages
            .iter()
            .position(|m| m.id == c)
            .or_else(|| c.parse::<usize>().ok().filter(|&i| i <= all_messages.len()))
            .unwrap_or(all_messages.len()),
        _ => all_messages.len(),
    };
    let start_idx = end_idx.saturating_sub(limit);
    let page = all_messages[start_idx..end_idx].to_vec();
    let has_more = start_idx > 0;
    let next_cursor = has_more.then(|| page.first().map(|m| m.id.clone())).flatten();
    PeerThreadHistoryPage {
        thread_id: thread_id.to_owned(),
        messages: page,
        next_cursor,
        has_more,
    }
}

fn summarize_chat_message(msg: &crate::chat::ChatMessage) -> PeerThreadMessageSummary {
    PeerThreadMessageSummary {
        id: msg.id.clone(),
        role: msg.role.clone(),
        content: truncate_str(&msg.content, 32_768),
        reasoning: msg.reasoning.as_deref().map(|r| truncate_str(r, 8_192)),
        model: msg.model.clone(),
        provider_id: msg.provider_id.clone(),
        stream_outcome: msg.stream_outcome.clone(),
        tool_call_ids: msg.tool_calls.iter().map(|tc| tc.id.clone()).collect(),
        timestamp: msg.timestamp,
    }
}

fn infer_conversation_status(conv: &crate::chat::Conversation) -> String {
    if let Some(last_assistant) = conv.messages.iter().rev().find(|m| m.role == "assistant") {
        match last_assistant.stream_outcome.as_deref() {
            Some("cancelled") => return "cancelled".into(),
            Some("error") => return "failed".into(),
            Some("completed") => return "completed".into(),
            _ => {}
        }
    }
    if conv.messages.is_empty() {
        "idle".into()
    } else {
        "completed".into()
    }
}

fn truncate_str(s: &str, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s.to_owned();
    }
    let mut end = max_bytes;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    s[..end].to_owned()
}

fn json_refusal(status: StatusCode, error_code: &str, message: &str) -> Response {
    let mut resp = (
        status,
        Json(json!({ "error": error_code, "message": message })),
    )
        .into_response();
    resp.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    resp
}

fn attach_expiry_and_no_store(headers: &mut HeaderMap, expires_at_rfc3339: &str) {
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    if let Ok(val) = HeaderValue::from_str(expires_at_rfc3339) {
        headers.insert(
            axum::http::HeaderName::from_static(LINK_EXPIRES_AT_HEADER),
            val,
        );
    }
}

fn admit_peer_read(
    store: &PeerLinkStore,
    headers: &HeaderMap,
    query_params: &HashMap<String, String>,
) -> Result<(AuthenticatedIncomingLink, String), Response> {
    if headers.contains_key(header::ORIGIN) {
        return Err(json_refusal(
            StatusCode::FORBIDDEN,
            "origin_not_allowed",
            "Peer routes do not accept browser requests.",
        ));
    }
    let auth = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok());
    let mode_limit = headers.get(MODE_LIMIT_HEADER).and_then(|v| v.to_str().ok());
    let link_label = headers.get(LINK_LABEL_HEADER).and_then(|v| v.to_str().ok());
    let sender_thread = headers
        .get(SENDER_THREAD_HEADER)
        .and_then(|v| v.to_str().ok());

    let admitted = store
        .authenticate_incoming(auth, mode_limit, link_label, sender_thread)
        .map_err(|err| {
            let status = if err.reason == PeerLinkErrorReason::PermissionDenied {
                StatusCode::UNAUTHORIZED
            } else {
                StatusCode::FORBIDDEN
            };
            json_refusal(status, err.reason.as_str(), &err.message)
        })?;

    let thread_id = query_params
        .get("thread")
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            json_refusal(
                StatusCode::BAD_REQUEST,
                "invalid_request",
                "Missing required `thread` query parameter.",
            )
        })?;

    Ok((admitted, thread_id))
}

/// Handles `GET /peer/v1/thread-stream?thread=<id>` for a `PeerLinkStore`-authenticated link.
pub async fn handle_thread_stream_http(
    store: PeerLinkStore,
    hub: PeerThreadEventHub,
    backend: Arc<dyn ThreadReadBackend>,
    headers: HeaderMap,
    query_params: HashMap<String, String>,
) -> Response {
    let (admitted, requested_thread) = match admit_peer_read(&store, &headers, &query_params) {
        Ok(ok) => ok,
        Err(resp) => return resp,
    };
    let link_id = admitted.link_id;
    let active_check: Arc<dyn Fn() -> bool + Send + Sync> =
        Arc::new(move || store.is_incoming_active(link_id));
    stream_admitted_thread_http(admitted, active_check, hub, backend, requested_thread).await
}

/// Streams SSE thread events for an already-authenticated incoming peer link.
pub async fn stream_admitted_thread_http(
    mut admitted: AuthenticatedIncomingLink,
    is_active: Arc<dyn Fn() -> bool + Send + Sync>,
    hub: PeerThreadEventHub,
    backend: Arc<dyn ThreadReadBackend>,
    requested_thread: String,
) -> Response {
    // Subscribe to live broadcast BEFORE reading the snapshot so no delta is lost in between.
    let mut rx = hub.sender.subscribe();
    let initial_snapshot = match backend.read_snapshot(&admitted, &requested_thread) {
        Ok(Some(snap)) => snap,
        Ok(None) => {
            let mut resp = json_refusal(
                StatusCode::NOT_FOUND,
                "thread_not_found",
                "That thread does not exist on this environment.",
            );
            attach_expiry_and_no_store(resp.headers_mut(), &admitted.expires_at_rfc3339);
            return resp;
        }
        Err(err) => {
            return json_refusal(
                StatusCode::INTERNAL_SERVER_ERROR,
                "thread_read_failed",
                &err,
            );
        }
    };

    let mut canonical_thread_id = initial_snapshot.thread_id.clone();
    let expires_header = admitted.expires_at_rfc3339.clone();
    let heartbeat_every = hub.timing.heartbeat_interval;
    let recheck_every = hub.timing.access_recheck_interval;

    let (tx, stream_rx) = mpsc::channel::<Result<axum::body::Bytes, Infallible>>(64);

    tokio::spawn(async move {
        let initial_item = PeerThreadStreamItem::Snapshot {
            snapshot: initial_snapshot,
        };
        if send_sse_frame(&tx, "thread", &initial_item).await.is_err() {
            return;
        }

        let mut heartbeat = tokio::time::interval(heartbeat_every);
        heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        // First tick fires immediately; consume it.
        heartbeat.tick().await;

        let mut recheck = tokio::time::interval(recheck_every);
        recheck.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        recheck.tick().await;

        loop {
            tokio::select! {
                biased;
                changed = admitted.revocation_rx.changed() => {
                    if changed.is_err() || *admitted.revocation_rx.borrow() {
                        break;
                    }
                }
                _ = recheck.tick() => {
                    if !is_active() {
                        break;
                    }
                }
                _ = heartbeat.tick() => {
                    let hb = json!({ "serverTimeMs": Utc::now().timestamp_millis() });
                    if send_sse_frame(&tx, "heartbeat", &hb).await.is_err() {
                        break;
                    }
                }
                msg = rx.recv() => match msg {
                    Ok(env) => {
                        if env
                            .aliases
                            .iter()
                            .any(|a| a == &requested_thread || a == &canonical_thread_id)
                            && env.thread_id != canonical_thread_id
                        {
                            canonical_thread_id = env.thread_id.clone();
                        }
                        let matches_thread = env.thread_id == canonical_thread_id
                            || env.thread_id == requested_thread
                            || env.aliases.iter().any(|a| a == &requested_thread || a == &canonical_thread_id);
                        if matches_thread
                            && send_sse_frame(&tx, "thread", &env.item).await.is_err()
                        {
                            break;
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => {
                        if let Ok(Some(resync)) = backend.read_snapshot(&admitted, &requested_thread) {
                            canonical_thread_id = resync.thread_id.clone();
                            let item = PeerThreadStreamItem::Snapshot { snapshot: resync };
                            if send_sse_frame(&tx, "thread", &item).await.is_err() {
                                break;
                            }
                        } else {
                            break;
                        }
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
        }
    });

    let body = Body::from_stream(futures::stream::unfold(stream_rx, |mut rx| async move {
        rx.recv().await.map(|item| (item, rx))
    }));
    let mut response = Response::new(body);
    let headers_mut = response.headers_mut();
    headers_mut.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/event-stream; charset=utf-8"),
    );
    headers_mut.insert(
        axum::http::HeaderName::from_static("x-accel-buffering"),
        HeaderValue::from_static("no"),
    );
    attach_expiry_and_no_store(headers_mut, &expires_header);
    response
}

async fn send_sse_frame<T: Serialize>(
    tx: &mpsc::Sender<Result<axum::body::Bytes, Infallible>>,
    event_name: &str,
    payload: &T,
) -> Result<(), ()> {
    let json_str = serde_json::to_string(payload).map_err(|_| ())?;
    let frame = format!("event: {event_name}\ndata: {json_str}\n\n");
    tx.send(Ok(axum::body::Bytes::from(frame)))
        .await
        .map_err(|_| ())
}

/// Handles `GET /peer/v1/thread-history?thread=<id>&cursor=<cursor>&limit=<n>`.
pub async fn handle_thread_history_http(
    store: PeerLinkStore,
    backend: Arc<dyn ThreadReadBackend>,
    headers: HeaderMap,
    query_params: HashMap<String, String>,
) -> Response {
    let (admitted, requested_thread) = match admit_peer_read(&store, &headers, &query_params) {
        Ok(ok) => ok,
        Err(resp) => return resp,
    };
    history_admitted_thread_http(admitted, backend, requested_thread, &query_params)
}

pub fn history_admitted_thread_http(
    admitted: AuthenticatedIncomingLink,
    backend: Arc<dyn ThreadReadBackend>,
    requested_thread: String,
    query_params: &HashMap<String, String>,
) -> Response {
    let cursor = query_params.get("cursor").map(String::as_str);
    let limit = query_params
        .get("limit")
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(DEFAULT_HISTORY_PAGE_LIMIT)
        .clamp(1, MAX_HISTORY_PAGE_LIMIT);

    match backend.read_history_page(&admitted, &requested_thread, cursor, limit) {
        Ok(Some(page)) => {
            let mut resp = Json(page).into_response();
            attach_expiry_and_no_store(resp.headers_mut(), &admitted.expires_at_rfc3339);
            resp
        }
        Ok(None) => {
            let mut resp = json_refusal(
                StatusCode::NOT_FOUND,
                "thread_not_found",
                "That thread does not exist on this environment.",
            );
            attach_expiry_and_no_store(resp.headers_mut(), &admitted.expires_at_rfc3339);
            resp
        }
        Err(err) => json_refusal(
            StatusCode::INTERNAL_SERVER_ERROR,
            "thread_read_failed",
            &err,
        ),
    }
}

/// Handles `GET /peer/v1/thread-item?thread=<id>&item=<item_id>`.
pub async fn handle_thread_item_http(
    store: PeerLinkStore,
    backend: Arc<dyn ThreadReadBackend>,
    headers: HeaderMap,
    query_params: HashMap<String, String>,
) -> Response {
    let (admitted, requested_thread) = match admit_peer_read(&store, &headers, &query_params) {
        Ok(ok) => ok,
        Err(resp) => return resp,
    };
    item_admitted_thread_http(admitted, backend, requested_thread, &query_params)
}

pub fn item_admitted_thread_http(
    admitted: AuthenticatedIncomingLink,
    backend: Arc<dyn ThreadReadBackend>,
    requested_thread: String,
    query_params: &HashMap<String, String>,
) -> Response {
    let Some(item_id) = query_params
        .get("item")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
    else {
        return json_refusal(
            StatusCode::BAD_REQUEST,
            "invalid_request",
            "Missing required `item` query parameter.",
        );
    };

    match backend.read_item_detail(&admitted, &requested_thread, item_id) {
        Ok(Some(detail)) if detail.kind == "not_found" => {
            let mut resp = json_refusal(
                StatusCode::NOT_FOUND,
                "item_not_found",
                "Requested item does not exist in that thread.",
            );
            attach_expiry_and_no_store(resp.headers_mut(), &admitted.expires_at_rfc3339);
            resp
        }
        Ok(Some(detail)) => {
            let mut resp = Json(detail).into_response();
            attach_expiry_and_no_store(resp.headers_mut(), &admitted.expires_at_rfc3339);
            resp
        }
        Ok(None) => {
            let mut resp = json_refusal(
                StatusCode::NOT_FOUND,
                "thread_not_found",
                "That thread does not exist on this environment.",
            );
            attach_expiry_and_no_store(resp.headers_mut(), &admitted.expires_at_rfc3339);
            resp
        }
        Err(err) => json_refusal(
            StatusCode::INTERNAL_SERVER_ERROR,
            "thread_read_failed",
            &err,
        ),
    }
}

// ============================================================================
// Relay Client: Live SSE Subscription, 75s Silent Timeout & Task Completion Watcher
// ============================================================================

#[derive(Clone)]
pub struct PeerThreadRelayClient {
    store: PeerLinkStore,
    silent_timeout: Duration,
    subscriptions: Arc<Mutex<HashMap<String, oneshot::Sender<()>>>>,
}

impl PeerThreadRelayClient {
    pub fn new(store: PeerLinkStore, silent_timeout: Duration) -> Self {
        Self {
            store,
            silent_timeout,
            subscriptions: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    pub fn with_default_timeout(store: PeerLinkStore) -> Self {
        Self::new(store, DEFAULT_SILENT_STREAM_TIMEOUT)
    }

    /// Opens a live SSE stream to a linked environment's thread, yielding the initial
    /// `Snapshot` followed by real-time `PeerThreadStreamItem`s. Enforces `silent_timeout` (75s).
    pub async fn subscribe_stream(
        &self,
        environment_id: Uuid,
        thread_id: &str,
    ) -> Result<
        (
            String,
            mpsc::Receiver<Result<PeerThreadStreamItem, PeerThreadReadError>>,
        ),
        PeerThreadReadError,
    > {
        let link_opt = self.store.get_outgoing(environment_id);
        let known_label = link_opt.as_ref().map(|l| l.label.clone());
        if link_opt.is_none() {
            return Err(PeerThreadReadError::new(
                PeerThreadReadErrorReason::UnknownLink,
                None,
                "This environment is not linked to the target machine.",
            ));
        }

        let resolved = self.store.resolve(environment_id).await.map_err(|err| {
            let reason = match err.reason {
                PeerLinkErrorReason::UnknownLink => PeerThreadReadErrorReason::UnknownLink,
                PeerLinkErrorReason::Expired => PeerThreadReadErrorReason::Expired,
                PeerLinkErrorReason::Incompatible => PeerThreadReadErrorReason::Incompatible,
                _ => PeerThreadReadErrorReason::Unreachable,
            };
            PeerThreadReadError::new(reason, known_label.clone(), err.message)
        })?;

        let label = resolved.link.label.clone();
        if !resolved.capabilities.link_thread_stream {
            return Err(PeerThreadReadError::new(
                PeerThreadReadErrorReason::Incompatible,
                Some(label.clone()),
                format!("{label} does not support live peer thread streaming."),
            ));
        }

        let connect_timeout = probe_timeout_for_url(&resolved.url);
        let encoded_thread =
            percent_encoding::utf8_percent_encode(thread_id, percent_encoding::NON_ALPHANUMERIC);
        let url = format!("{}{THREAD_STREAM_PATH}?thread={encoded_thread}", resolved.url);
        let self_label_enc = percent_encoding::utf8_percent_encode(
            &self.store.label(),
            percent_encoding::NON_ALPHANUMERIC,
        )
        .to_string();

        let client = peer_http_client(&resolved.url);
        let mut response = tokio::time::timeout(
            connect_timeout,
            client
                .get(&url)
                .bearer_auth(&resolved.token)
                .header(header::ACCEPT, "text/event-stream")
                .header(LINK_LABEL_HEADER, self_label_enc)
                .send(),
        )
        .await
        .map_err(|_| {
            PeerThreadReadError::new(
                PeerThreadReadErrorReason::Unreachable,
                Some(label.clone()),
                format!("{label} did not answer within {}s.", connect_timeout.as_secs()),
            )
        })?
        .map_err(|err| {
            PeerThreadReadError::new(
                PeerThreadReadErrorReason::Unreachable,
                Some(label.clone()),
                format!("{label} did not answer ({err})."),
            )
        })?;

        let status = response.status();
        if status != StatusCode::OK {
            let err_code = tokio::time::timeout(connect_timeout, response.json::<Value>())
                .await
                .ok()
                .and_then(Result::ok)
                .and_then(|v| v["error"].as_str().map(str::to_owned));
            let failure = map_http_refusal(status, err_code.as_deref(), &label);
            self.store.record_outgoing_outcome(
                environment_id,
                if failure.reason == PeerThreadReadErrorReason::ThreadNotFound {
                    None
                } else {
                    Some(failure.message.clone())
                },
            );
            return Err(failure);
        }

        self.store.record_outgoing_outcome(environment_id, None);
        self.store.record_outgoing_expiry_header(
            environment_id,
            response
                .headers()
                .get(LINK_EXPIRES_AT_HEADER)
                .and_then(|v| v.to_str().ok()),
        );

        let silent_timeout = self.silent_timeout;
        let stream_label = label.clone();
        let (tx, rx) = mpsc::channel(64);

        tokio::spawn(async move {
            let mut parser = SseStreamParser::default();
            loop {
                match tokio::time::timeout(silent_timeout, response.chunk()).await {
                    Err(_) => {
                        let _ = tx
                            .send(Err(PeerThreadReadError::new(
                                PeerThreadReadErrorReason::Unreachable,
                                Some(stream_label.clone()),
                                format!(
                                    "{stream_label} stream went silent for {}s.",
                                    silent_timeout.as_secs()
                                ),
                            )))
                            .await;
                        break;
                    }
                    Ok(Err(err)) => {
                        let _ = tx
                            .send(Err(PeerThreadReadError::new(
                                PeerThreadReadErrorReason::Unreachable,
                                Some(stream_label.clone()),
                                format!("{stream_label} stream disconnected ({err})."),
                            )))
                            .await;
                        break;
                    }
                    Ok(Ok(None)) => {
                        // Clean EOF from peer (e.g. link revoked or server closed stream).
                        let _ = tx
                            .send(Err(PeerThreadReadError::new(
                                PeerThreadReadErrorReason::Unreachable,
                                Some(stream_label.clone()),
                                format!("{stream_label} closed the thread stream."),
                            )))
                            .await;
                        break;
                    }
                    Ok(Ok(Some(chunk))) => {
                        for (event_name, data) in parser.push(&chunk) {
                            if event_name == "heartbeat" {
                                continue;
                            }
                            if event_name == "thread" || event_name.is_empty() {
                                if let Ok(item) = serde_json::from_str::<PeerThreadStreamItem>(&data)
                                {
                                    if tx.send(Ok(item)).await.is_err() {
                                        return;
                                    }
                                }
                            }
                        }
                    }
                }
            }
        });

        Ok((label, rx))
    }

    pub async fn fetch_history_page(
        &self,
        environment_id: Uuid,
        thread_id: &str,
        cursor: Option<&str>,
        limit: Option<usize>,
    ) -> Result<PeerThreadHistoryPage, PeerThreadReadError> {
        let mut params = vec![("thread", thread_id.to_owned())];
        if let Some(c) = cursor.filter(|s| !s.is_empty()) {
            params.push(("cursor", c.to_owned()));
        }
        if let Some(lim) = limit {
            params.push(("limit", lim.to_string()));
        }
        self.get_json(environment_id, THREAD_HISTORY_PATH, &params)
            .await
    }

    pub async fn fetch_item_detail(
        &self,
        environment_id: Uuid,
        thread_id: &str,
        item_id: &str,
    ) -> Result<PeerThreadItemDetail, PeerThreadReadError> {
        let params = [
            ("thread", thread_id.to_owned()),
            ("item", item_id.to_owned()),
        ];
        self.get_json(environment_id, THREAD_ITEM_PATH, &params)
            .await
    }

    async fn get_json<T: serde::de::DeserializeOwned>(
        &self,
        environment_id: Uuid,
        route: &str,
        query: &[(&str, String)],
    ) -> Result<T, PeerThreadReadError> {
        let known_label = self
            .store
            .get_outgoing(environment_id)
            .map(|l| l.label.clone());
        let resolved = self.store.resolve(environment_id).await.map_err(|err| {
            let reason = match err.reason {
                PeerLinkErrorReason::UnknownLink => PeerThreadReadErrorReason::UnknownLink,
                PeerLinkErrorReason::Expired => PeerThreadReadErrorReason::Expired,
                PeerLinkErrorReason::Incompatible => PeerThreadReadErrorReason::Incompatible,
                _ => PeerThreadReadErrorReason::Unreachable,
            };
            PeerThreadReadError::new(reason, known_label, err.message)
        })?;
        let label = resolved.link.label.clone();
        let timeout = probe_timeout_for_url(&resolved.url);
        let qs = query
            .iter()
            .map(|(k, v)| {
                format!(
                    "{k}={}",
                    percent_encoding::utf8_percent_encode(v, percent_encoding::NON_ALPHANUMERIC)
                )
            })
            .collect::<Vec<_>>()
            .join("&");
        let url = format!("{}{route}?{qs}", resolved.url);
        let client = peer_http_client(&resolved.url);
        let response = tokio::time::timeout(
            timeout,
            client.get(&url).bearer_auth(&resolved.token).send(),
        )
        .await
        .map_err(|_| {
            PeerThreadReadError::new(
                PeerThreadReadErrorReason::Unreachable,
                Some(label.clone()),
                format!("{label} did not answer."),
            )
        })?
        .map_err(|err| {
            PeerThreadReadError::new(
                PeerThreadReadErrorReason::Unreachable,
                Some(label.clone()),
                format!("{label} did not answer ({err})."),
            )
        })?;

        if response.status() != StatusCode::OK {
            let status = response.status();
            let err_code = tokio::time::timeout(timeout, response.json::<Value>())
                .await
                .ok()
                .and_then(Result::ok)
                .and_then(|v| v["error"].as_str().map(str::to_owned));
            let failure = map_http_refusal(status, err_code.as_deref(), &label);
            self.store.record_outgoing_outcome(
                environment_id,
                if failure.reason == PeerThreadReadErrorReason::ThreadNotFound
                    || failure.reason == PeerThreadReadErrorReason::ItemNotFound
                {
                    None
                } else {
                    Some(failure.message.clone())
                },
            );
            return Err(failure);
        }

        self.store.record_outgoing_outcome(environment_id, None);
        self.store.record_outgoing_expiry_header(
            environment_id,
            response
                .headers()
                .get(LINK_EXPIRES_AT_HEADER)
                .and_then(|v| v.to_str().ok()),
        );

        tokio::time::timeout(timeout, response.json::<T>())
            .await
            .map_err(|_| {
                PeerThreadReadError::new(
                    PeerThreadReadErrorReason::Unreachable,
                    Some(label.clone()),
                    format!("{label} stalled while reading response."),
                )
            })?
            .map_err(|_| {
                PeerThreadReadError::new(
                    PeerThreadReadErrorReason::Incompatible,
                    Some(label.clone()),
                    format!("{label} returned an unreadable response."),
                )
            })
    }

    /// Subscribes a UI/RPC client of this machine to a remote peer's thread stream, returning
    /// the initial snapshot immediately and forwarding subsequent items via `on_item`.
    pub async fn subscribe_for_client(
        &self,
        subscription_id: String,
        environment_id: Uuid,
        thread_id: String,
        on_item: Arc<dyn Fn(Value) + Send + Sync>,
    ) -> Result<(String, String, PeerThreadSnapshot), PeerThreadReadError> {
        let (label, mut rx) = self.subscribe_stream(environment_id, &thread_id).await?;
        let first = rx.recv().await.ok_or_else(|| {
            PeerThreadReadError::new(
                PeerThreadReadErrorReason::Unreachable,
                Some(label.clone()),
                format!("{label} closed the stream before sending a snapshot."),
            )
        })??;

        let PeerThreadStreamItem::Snapshot { snapshot } = first else {
            return Err(PeerThreadReadError::new(
                PeerThreadReadErrorReason::Incompatible,
                Some(label.clone()),
                format!("{label} did not start the stream with a thread snapshot."),
            ));
        };

        let (stop_tx, mut stop_rx) = oneshot::channel::<()>();
        if let Some(prev) = self
            .subscriptions
            .lock()
            .insert(subscription_id.clone(), stop_tx)
        {
            let _ = prev.send(());
        }

        let sub_id_clone = subscription_id.clone();
        let thread_id_clone = thread_id.clone();
        let subs_map = Arc::clone(&self.subscriptions);
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    biased;
                    _ = &mut stop_rx => break,
                    next = rx.recv() => match next {
                        Some(Ok(item)) => {
                            on_item(json!({
                                "subscriptionId": sub_id_clone,
                                "environmentId": environment_id,
                                "threadId": thread_id_clone,
                                "item": item,
                            }));
                        }
                        Some(Err(err)) => {
                            on_item(json!({
                                "subscriptionId": sub_id_clone,
                                "environmentId": environment_id,
                                "threadId": thread_id_clone,
                                "error": {
                                    "reason": err.reason.as_str(),
                                    "message": err.message,
                                },
                            }));
                            break;
                        }
                        None => break,
                    }
                }
            }
            subs_map.lock().remove(&sub_id_clone);
        });

        Ok((subscription_id, label, snapshot))
    }

    pub fn unsubscribe_client(&self, subscription_id: &str) -> bool {
        if let Some(stop_tx) = self.subscriptions.lock().remove(subscription_id) {
            let _ = stop_tx.send(());
            true
        } else {
            false
        }
    }
}

/// Event-driven delegated task completion watcher: subscribes to the remote peer's
/// SSE `/peer/v1/thread-stream` for sub-millisecond completion wakeup, with clean
/// bounded fallback to status checks if the peer does not support SSE or disconnects.
pub fn spawn_event_driven_task_watcher<F, Fut, S, SFut>(
    relay: PeerThreadRelayClient,
    environment_id: Uuid,
    remote_watch_id: String,
    fallback_status: S,
    on_terminal: F,
) -> tokio::task::JoinHandle<()>
where
    S: Fn() -> SFut + Send + Sync + 'static,
    SFut: std::future::Future<Output = Result<Option<String>, bool>> + Send,
    F: FnOnce(String) -> Fut + Send + 'static,
    Fut: std::future::Future<Output = ()> + Send,
{
    tokio::spawn(async move {
        let mut backoff = Duration::from_millis(500);
        loop {
            match relay.subscribe_stream(environment_id, &remote_watch_id).await {
                Ok((_label, mut rx)) => {
                    backoff = Duration::from_millis(500);
                    while let Some(item_res) = rx.recv().await {
                        match item_res {
                            Ok(item) => {
                                if let Some(term) = item.terminal_status() {
                                    on_terminal(term.to_owned()).await;
                                    return;
                                }
                            }
                            Err(_) => break,
                        }
                    }
                }
                Err(err) => {
                    if matches!(
                        err.reason,
                        PeerThreadReadErrorReason::UnknownLink
                            | PeerThreadReadErrorReason::Expired
                            | PeerThreadReadErrorReason::Rejected
                            | PeerThreadReadErrorReason::ThreadNotFound
                    ) {
                        return;
                    }
                }
            }

            // Fallback check in case the task finished during a brief stream drop or on an older peer.
            match fallback_status().await {
                Ok(Some(status)) if is_terminal_status(&status) => {
                    on_terminal(status).await;
                    return;
                }
                Err(true) => {
                    // Permanent auth/revocation failure.
                    return;
                }
                _ => {}
            }

            tokio::time::sleep(backoff).await;
            backoff = (backoff * 2).min(Duration::from_secs(5));
        }
    })
}

fn map_http_refusal(
    status: StatusCode,
    code: Option<&str>,
    label: &str,
) -> PeerThreadReadError {
    if status == StatusCode::NOT_FOUND && code == Some("thread_not_found") {
        return PeerThreadReadError::new(
            PeerThreadReadErrorReason::ThreadNotFound,
            Some(label.to_owned()),
            format!("That thread is no longer on {label}."),
        );
    }
    if status == StatusCode::NOT_FOUND && code == Some("item_not_found") {
        return PeerThreadReadError::new(
            PeerThreadReadErrorReason::ItemNotFound,
            Some(label.to_owned()),
            format!("That item was not found on {label}."),
        );
    }
    if status == StatusCode::NOT_FOUND {
        return PeerThreadReadError::new(
            PeerThreadReadErrorReason::Incompatible,
            Some(label.to_owned()),
            format!("{label} does not expose live peer thread routes. Update it first."),
        );
    }
    if status == StatusCode::UNAUTHORIZED || status == StatusCode::FORBIDDEN {
        return PeerThreadReadError::new(
            PeerThreadReadErrorReason::Rejected,
            Some(label.to_owned()),
            format!("{label} refused the thread read; the peer link may have been revoked."),
        );
    }
    PeerThreadReadError::new(
        PeerThreadReadErrorReason::Unreachable,
        Some(label.to_owned()),
        format!("{label} returned HTTP {}.", status.as_u16()),
    )
}

/// Chunk-safe incremental SSE frame parser supporting arbitrary TCP chunk splits.
#[derive(Default)]
struct SseStreamParser {
    buffer: Vec<u8>,
}

impl SseStreamParser {
    fn push(&mut self, bytes: &[u8]) -> Vec<(String, String)> {
        self.buffer.extend_from_slice(bytes);
        let mut out = Vec::new();

        loop {
            let Some((sep_pos, sep_len)) = find_sse_block_boundary(&self.buffer) else {
                break;
            };
            let block_bytes: Vec<u8> = self.buffer.drain(..sep_pos + sep_len).collect();
            let block = String::from_utf8_lossy(&block_bytes[..sep_pos]);
            let mut event_name = String::new();
            let mut data_lines = Vec::new();
            for raw_line in block.lines() {
                let line = raw_line.trim_end_matches('\r');
                if line.is_empty() || line.starts_with(':') {
                    continue;
                }
                if let Some(rest) = line.strip_prefix("event:") {
                    event_name = rest.trim().to_owned();
                } else if let Some(rest) = line.strip_prefix("data:") {
                    data_lines.push(rest.strip_prefix(' ').unwrap_or(rest).to_owned());
                }
            }
            if !event_name.is_empty() || !data_lines.is_empty() {
                out.push((event_name, data_lines.join("\n")));
            }
        }
        out
    }
}

fn find_sse_block_boundary(buf: &[u8]) -> Option<(usize, usize)> {
    let mut i = 0;
    while i + 1 < buf.len() {
        if buf[i] == b'\n' && buf[i + 1] == b'\n' {
            return Some((i, 2));
        }
        if i + 3 < buf.len()
            && buf[i] == b'\r'
            && buf[i + 1] == b'\n'
            && buf[i + 2] == b'\r'
            && buf[i + 3] == b'\n'
        {
            return Some((i, 4));
        }
        i += 1;
    }
    None
}
