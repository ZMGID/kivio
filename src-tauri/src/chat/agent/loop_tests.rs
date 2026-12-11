use crate::chat::agent::content::{AgentToolCall, ContentBlock, InputKind};
use crate::chat::agent::context::AgentContext;
use crate::chat::agent::control::{AgentRunControl, AgentRunHandle, InputAdmission, StopAdmission};
use crate::chat::agent::events::{
    AgentEvent, AgentEventKind, AgentEventSink, AgentRunIdentity, EventDelivery,
};
use crate::chat::agent::history::{export_history, import_history, RuntimeMessage};
use crate::chat::model::{FinishKind, MessagePart, ModelMessage};
use crate::chat::recovery_policy::{
    empty_synthesis_fallback_response, synthesis_failed_fallback_response,
    tool_planning_failed_fallback_response,
};
use crate::chat::session_policy::{ApplicationRunConfig, ApplicationRunResult as AgentRunResult};
use crate::chat::tool_runtime::{
    ApplicationHost, ApplicationToolExecutor, RunToolSnapshot, ToolDispatcher as ToolExecutor,
    ToolExecutionContext,
};
use crate::chat::types::{
    ChatMessageSegment, ChatMessageSegmentKind, ChatMessageSegmentPhase, ToolCallRecord,
};
use crate::mcp::ChatToolDefinition;
use serde_json::Value;
use std::io::{Read as _, Write as _};
use std::net::{TcpListener, TcpStream};
use std::sync::{
    atomic::{AtomicBool, AtomicUsize, Ordering},
    Arc, Mutex,
};

use tokio::time::{sleep, Duration};

use crate::chat::agent::AgentHost;
use crate::chat::agent::SteeringMessage;
use crate::chat::context_policy as compaction;
use crate::chat::model::{PendingToolCall, StreamPart};
use crate::chat::types::ToolCallStatus;
use crate::mcp::types::{native_read_file_tool, native_run_command_tool, native_web_fetch_tool};
use crate::settings::{ChatToolsConfig, ModelProvider, Settings};
use crate::state::AppState;

#[path = "compaction_live_tests.rs"]
mod compaction_live_tests;

#[path = "on_demand_tests.rs"]
mod on_demand_tests;

#[path = "tool_contract_tests.rs"]
mod tool_contract_tests;

#[derive(Clone, Debug)]
struct RecordedDelta {
    delta: String,
    reasoning_delta: Option<String>,
    segment: Option<ChatMessageSegment>,
    context_input_tokens: Option<u64>,
}

#[derive(Default)]
pub(crate) struct TestHost {
    records: Mutex<Vec<ToolCallRecord>>,
    deltas: Mutex<Vec<RecordedDelta>>,
    /// Per-call snapshot sizes from `persist_partial_assistant`:
    /// `(message_id, tool_records_len, segments_len, api_messages_len)`.
    persists: Mutex<Vec<(String, usize, usize, usize)>>,
    persisted_drafts: Mutex<Vec<(Vec<ToolCallRecord>, Vec<Value>)>>,
    /// 生成过程中推给前端的上下文占用活数：`(分子, 分母)`，每轮一条。
    context_ticks: parking_lot::Mutex<Vec<(u64, Option<u64>)>>,
    cache_ticks: parking_lot::Mutex<Vec<(u64, u64)>>,
    cancel_after: Option<Duration>,
    cancel_flag: Arc<AtomicBool>,
    cancel_on_first_text_delta: bool,
    /// Flip `cancel_flag` from inside `persist_partial_assistant`, so a tool
    /// round completes uncancelled (its records preserved) and the NEXT
    /// round's loop-top generation check observes the cancellation. Used to
    /// exercise the planning/loop-top cancellation path deterministically.
    cancel_on_persist: bool,
    /// 待注入的用户插话（steering），按「批」排队：`take_steering_messages` 每调一次弹出
    /// 一批——模拟真实信箱「取一次清一次、之后新到的下次才取到」的时序。
    steering: Mutex<std::collections::VecDeque<Vec<SteeringMessage>>>,
    /// 原生 follow-up 信箱，同样按批。只在终答边界被 `take_follow_up_messages` 取走。
    follow_up: Mutex<std::collections::VecDeque<Vec<SteeringMessage>>>,
    /// Conversation-level automatic compaction failure count (circuit breaker).
    auto_compact_failures: Mutex<u32>,
    /// Compaction phases emitted, in order.
    compaction_phases: Mutex<Vec<String>>,
    capture_compaction: bool,
    fail_compaction_checkpoint: bool,
    fail_finishing_checkpoint: bool,
    compaction_checkpoints: Mutex<Vec<Vec<Value>>>,
    compaction_incoming: Mutex<Option<Value>>,
    finishing_inputs: Mutex<std::collections::VecDeque<Vec<Value>>>,
    retry_notes: Mutex<Vec<Option<String>>>,
    retry_statuses: Mutex<Vec<crate::chat::protocol::ChatRetryStatusPayload>>,
    discarded_attempts: Mutex<Vec<(u32, u32, Vec<String>, Vec<String>)>>,
}

impl TestHost {
    fn cancelling_after(delay: Duration) -> Self {
        Self {
            cancel_after: Some(delay),
            ..Self::default()
        }
    }

    fn with_cancel_flag(cancel_flag: Arc<AtomicBool>) -> Self {
        Self {
            cancel_flag,
            ..Self::default()
        }
    }

    fn cancelling_on_first_text_delta() -> Self {
        Self {
            cancel_on_first_text_delta: true,
            ..Self::default()
        }
    }

    fn cancelling_on_persist() -> Self {
        Self {
            cancel_on_persist: true,
            ..Self::default()
        }
    }

    /// 起手就有一条待注入的插话（模拟用户在第一轮工具跑着时点了「立刻引导」）。
    fn with_steering(id: &str, text: &str) -> Self {
        Self::with_steering_batches(vec![vec![
            SteeringMessage::new(id.to_string(), text).expect("non-blank steering text")
        ]])
    }

    /// 按批排队的插话：第 N 次 take 弹出第 N 批（用空批表示「那个时刻信箱是空的」）。
    fn with_steering_batches(batches: Vec<Vec<SteeringMessage>>) -> Self {
        Self {
            steering: Mutex::new(batches.into()),
            ..Self::default()
        }
    }

    fn with_follow_up_batches(batches: Vec<Vec<SteeringMessage>>) -> Self {
        Self {
            follow_up: Mutex::new(batches.into()),
            ..Self::default()
        }
    }

    fn recorded_deltas(&self) -> Vec<RecordedDelta> {
        self.deltas
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .clone()
    }

    fn recorded_tool_records(&self) -> Vec<ToolCallRecord> {
        self.records
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .clone()
    }

    fn recorded_persists(&self) -> Vec<(String, usize, usize, usize)> {
        self.persists
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .clone()
    }

    fn recorded_context_ticks(&self) -> Vec<(u64, Option<u64>)> {
        self.context_ticks.lock().clone()
    }
}

impl AgentHost for TestHost {
    fn checkpoint_runtime<'a>(
        &'a self,
        _: &'a str,
        _: &'a str,
        history: &'a kivio_agent_sdk::agent::SessionHistory,
        _: bool,
    ) -> crate::chat::agent::host::AgentHostFuture<'a, Result<(), String>> {
        Box::pin(async move {
            if self.capture_compaction
                && self
                    .compaction_phases
                    .lock()
                    .unwrap()
                    .last()
                    .is_some_and(|phase| phase == "started")
            {
                self.compaction_checkpoints
                    .lock()
                    .unwrap()
                    .push(export_history(history.context()));
                if self.fail_compaction_checkpoint
                    && history.active_path().last().is_some_and(|entry| {
                        matches!(
                            entry.kind,
                            kivio_agent_sdk::agent::SessionEntryKind::Compaction { .. }
                        )
                    })
                {
                    return Err("checkpoint persistence failed".into());
                }
            }
            Ok(())
        })
    }

    fn persist_partial_assistant<'a>(
        &'a self,
        _conversation_id: &'a str,
        message_id: &'a str,
        tool_records: &'a [AgentToolCall],
        segments: &'a [ContentBlock],
        api_messages: &'a [RuntimeMessage],
        _history: &'a kivio_agent_sdk::agent::SessionHistory,
    ) -> super::super::host::AgentHostFuture<'a, ()> {
        let (tool_records, segments) =
            crate::chat::agent_presentation::project_snapshot(tool_records, segments, Some("run"));
        if self.cancel_on_persist {
            self.cancel_flag.store(true, Ordering::SeqCst);
        }
        self.persists
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .push((
                message_id.to_string(),
                tool_records.len(),
                segments.len(),
                api_messages.len(),
            ));
        self.persisted_drafts
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .push((tool_records.to_vec(), export_history(api_messages)));
        Box::pin(async {})
    }

    fn checkpoint_tool_dispatch<'a>(
        &'a self,
        draft: kivio_agent_sdk::agent::host::ToolDispatchCheckpoint<'a>,
    ) -> super::super::host::AgentHostFuture<'a, Result<(), String>> {
        Box::pin(async move {
            self.persist_partial_assistant(
                draft.conversation_id,
                draft.message_id,
                draft.tool_records,
                draft.segments,
                draft.completed_messages,
                draft.history,
            )
            .await;
            Ok(())
        })
    }
}

impl crate::chat::tool_runtime::ApplicationHost for TestHost {
    fn collect_runtime_inputs<'a>(
        &'a self,
        context: kivio_agent_sdk::agent::InjectionContext<'a>,
        admission: &'a mut kivio_agent_sdk::agent::InjectionAdmission,
    ) -> kivio_agent_sdk::agent::InjectionFuture<
        'a,
        Result<(), kivio_agent_sdk::agent::InjectionError>,
    > {
        Box::pin(async move {
            use kivio_agent_sdk::agent::{InjectionBoundary, InjectionError, PreparedInjection};
            let mut messages = Vec::new();
            if self.capture_compaction && !self.compaction_checkpoints.lock().unwrap().is_empty() {
                messages.extend(self.compaction_incoming.lock().unwrap().take());
            }
            if context.boundary == InjectionBoundary::BeforeFinish {
                if self.fail_finishing_checkpoint {
                    return Err(InjectionError::Persistence(
                        "final checkpoint persistence failed".into(),
                    ));
                }
                messages.extend(
                    self.finishing_inputs
                        .lock()
                        .unwrap()
                        .pop_front()
                        .unwrap_or_default(),
                );
            }
            admission.committed(PreparedInjection::new(
                import_history(messages)
                    .into_iter()
                    .map(crate::chat::sub_agent::session_input)
                    .collect(),
            )?);
            Ok(())
        })
    }

    fn auto_compact_failures(&self, _conversation_id: &str) -> u32 {
        *self.auto_compact_failures.lock().unwrap()
    }

    fn set_auto_compact_failures(&self, _conversation_id: &str, failures: u32) {
        *self.auto_compact_failures.lock().unwrap() = failures;
    }

    fn request_tool_approval<'a>(
        &'a self,
        _ctx: &'a crate::chat::tool_runtime::ToolExecutionContext<'a>,
        _record: &'a AgentToolCall,
    ) -> super::super::host::AgentHostFuture<'a, bool> {
        Box::pin(async { true })
    }

    fn request_session_consent<'a>(
        &'a self,
        _ctx: &'a crate::chat::tool_runtime::ToolExecutionContext<'a>,
    ) -> super::super::host::AgentHostFuture<'a, bool> {
        Box::pin(async { true })
    }

    fn request_user_response<'a>(
        &'a self,
        _ctx: &'a crate::chat::tool_runtime::ToolExecutionContext<'a>,
        _record: &'a AgentToolCall,
        _prompt: crate::chat::ask_user::AskUserPromptPayload,
    ) -> super::super::host::AgentHostFuture<'a, crate::chat::ask_user::AskUserResponseResult> {
        Box::pin(async { crate::chat::ask_user::skipped_response() })
    }
}

impl TestHost {
    fn emit_compaction_status(
        &self,
        _conversation_id: &str,
        phase: &str,
        _trigger: Option<&str>,
        _boundary: Option<&crate::chat::types::CompactionBoundaryRecord>,
    ) {
        self.compaction_phases
            .lock()
            .unwrap()
            .push(phase.to_string());
    }

    fn emit_stream_delta(
        &self,
        _conversation_id: &str,
        _run_id: &str,
        _message_id: &str,
        delta: &str,
        reasoning_delta: Option<&str>,
        segment: Option<&ChatMessageSegment>,
    ) {
        if self.cancel_on_first_text_delta && !delta.is_empty() {
            self.cancel_flag.store(true, Ordering::SeqCst);
        }
        self.deltas
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .push(RecordedDelta {
                delta: delta.to_string(),
                reasoning_delta: reasoning_delta.map(str::to_string),
                segment: segment.cloned(),
                context_input_tokens: self.context_ticks.lock().last().map(|tick| tick.0),
            });
    }

    fn discard_stream_attempt(
        &self,
        _run_id: &str,
        text: u32,
        reasoning: u32,
        segments: Vec<String>,
        tools: Vec<String>,
    ) {
        self.discarded_attempts
            .lock()
            .unwrap()
            .push((text, reasoning, segments, tools));
    }

    fn emit_status_note(&self, _run_id: &str, note: Option<String>) {
        self.retry_notes.lock().unwrap().push(note);
    }

    fn emit_retry_status(
        &self,
        run_id: &str,
        retry: crate::chat::protocol::ChatRetryStatusPayload,
    ) {
        self.emit_status_note(
            run_id,
            Some(format!(
                "{} · retry {}/{}",
                retry.reason, retry.attempt, retry.max_retries
            )),
        );
        self.retry_statuses.lock().unwrap().push(retry);
    }

    fn emit_tool_record(
        &self,
        _conversation_id: &str,
        _run_id: &str,
        _message_id: &str,
        record: &ToolCallRecord,
    ) {
        self.records
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .push(record.clone());
    }

    fn emit_context_usage_live(
        &self,
        _conversation_id: &str,
        used_tokens: u64,
        _token_count_source: Option<&str>,
        context_window_tokens: Option<u64>,
        cache_usage: Option<(u64, u64)>,
    ) {
        self.context_ticks
            .lock()
            .push((used_tokens, context_window_tokens));
        if let Some(cache) = cache_usage {
            self.cache_ticks.lock().push(cache);
        }
    }

    fn is_generation_active(&self, _conversation_id: &str, _generation: u64) -> bool {
        !self.cancel_flag.load(Ordering::SeqCst)
    }

    fn take_steering_messages(&self, _conversation_id: &str) -> Vec<SteeringMessage> {
        self.steering
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .pop_front()
            .unwrap_or_default()
    }

    fn take_follow_up_messages(&self, _conversation_id: &str) -> Vec<SteeringMessage> {
        self.follow_up
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .pop_front()
            .unwrap_or_default()
    }

    fn wait_for_generation_inactive<'a>(
        &'a self,
        _conversation_id: &'a str,
        _generation: u64,
    ) -> super::super::host::AgentHostFuture<'a, ()> {
        let cancel_after = self.cancel_after;
        let cancel_flag = self.cancel_flag.clone();
        Box::pin(async move {
            let started = tokio::time::Instant::now();
            loop {
                if cancel_flag.load(Ordering::SeqCst) {
                    return;
                }
                if let Some(delay) = cancel_after {
                    if started.elapsed() >= delay {
                        return;
                    }
                }
                sleep(Duration::from_millis(2)).await;
            }
        })
    }
}

#[derive(Default)]
pub(crate) struct RecordingExecutor {
    active: AtomicUsize,
    max_active: AtomicUsize,
    events: Arc<Mutex<Vec<String>>>,
    image_after_read: bool,
}

impl RecordingExecutor {
    fn max_active(&self) -> usize {
        self.max_active.load(Ordering::SeqCst)
    }

    pub(crate) fn events(&self) -> Vec<String> {
        self.events
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .clone()
    }
}

impl ToolExecutor for RecordingExecutor {
    fn call<'a>(
        &'a self,
        _progress: &'a crate::chat::agent::execute::ToolProgress,
        _ctx: &'a ToolExecutionContext<'a>,
        tool: &'a ChatToolDefinition,
        _arguments: Value,
    ) -> super::super::execute::ToolExecutorFuture<'a> {
        let name = tool.name.clone();
        let events = self.events.clone();
        Box::pin(async move {
            let active = self.active.fetch_add(1, Ordering::SeqCst) + 1;
            self.max_active.fetch_max(active, Ordering::SeqCst);
            events
                .lock()
                .unwrap_or_else(|err| err.into_inner())
                .push(format!("start:{name}"));
            sleep(Duration::from_millis(25)).await;
            events
                .lock()
                .unwrap_or_else(|err| err.into_inner())
                .push(format!("finish:{name}"));
            self.active.fetch_sub(1, Ordering::SeqCst);
            crate::chat::tool_output::from_mcp(
                tool,
                crate::mcp::types::McpToolCallResult {
                    content: format!("result:{name}"),
                    is_error: false,
                    raw: Value::Null,
                    artifacts: Vec::new(),
                    structured_content: None,
                    follow_up_user_messages: if self.image_after_read && name == "read" {
                        vec![serde_json::json!({
                            "role": "user",
                            "content": [{"type": "image_url", "image_url": {
                                "url": "data:image/png;base64,aGVsbG8="
                            }}]
                        })
                        .into()]
                    } else {
                        Vec::new()
                    },
                },
            )
        })
    }
}

struct PreviewFeedbackExecutor {
    state: Arc<AppState>,
    settings: Settings,
    conversation: crate::chat::Conversation,
    png_base64: String,
}

impl ToolExecutor for PreviewFeedbackExecutor {
    fn call<'a>(
        &'a self,
        progress: &'a crate::chat::agent::execute::ToolProgress,
        ctx: &'a ToolExecutionContext<'a>,
        tool: &'a ChatToolDefinition,
        _arguments: Value,
    ) -> super::super::execute::ToolExecutorFuture<'a> {
        Box::pin(async move {
            let native_ctx = crate::mcp::registry::NativeToolContext::from_execution(ctx, progress);
            let mut result = crate::mcp::result::parse_tool_result(serde_json::json!({
                "content": [
                    {"type": "text", "text": "Preview captured."},
                    {"type": "image", "mimeType": "image/png", "data": self.png_base64.as_str()}
                ]
            }));
            crate::chat::vision::attach_image_artifacts_for_model_with_context(
                &self.state,
                &self.settings,
                &native_ctx.conversation_id,
                &native_ctx.message_id,
                native_ctx.provider,
                native_ctx.model,
                &mut result,
                || Ok(self.conversation.clone()),
            )
            .await;
            crate::chat::tool_output::from_mcp(tool, result)
        })
    }
}

/// Scripted HTTP mock for the OpenAI-compatible chat completions endpoint.
/// Responses are served in connection-accept order; each response closes (or
/// deliberately breaks) its connection so reqwest opens a fresh one per request.
pub(crate) enum MockResponse {
    /// Evaluate the actual HTTP request instead of assuming a request sequence.
    ForRequest(Box<dyn FnOnce(&str) -> MockResponse + Send>),
    /// SSE stream; each entry becomes one `data: <entry>` event.
    ///
    /// 没有「完整 JSON 响应」这个变体：所有模型调用都走流式线（见
    /// `sse_from_completion_json`）。写着更好读的非流式固件用那个函数转过来。
    Sse(Vec<String>),
    /// Plain HTTP error status with a JSON body.
    Status(u16, String),
    /// Chunked SSE that drops the connection without the chunked terminator,
    /// producing a reqwest decode error (StreamReadInterrupted).
    SseInterrupt(Vec<String>),
    /// Connection closes after receiving the request, before response headers.
    DropBeforeHeaders,
    /// Chunked SSE that writes the given events then keeps the connection open,
    /// simulating a hung provider so cancellation paths can win the select.
    SseThenHang(Vec<String>),
}

pub(crate) struct MockModelServer {
    pub(crate) base_url: String,
    captured_bodies: Arc<Mutex<Vec<String>>>,
}

impl MockModelServer {
    pub(crate) fn start(responses: Vec<MockResponse>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock model server");
        let addr = listener.local_addr().expect("mock model server addr");
        let captured_bodies = Arc::new(Mutex::new(Vec::new()));
        let captured_for_thread = Arc::clone(&captured_bodies);
        std::thread::spawn(move || {
            for response in responses {
                let Ok((mut stream, _)) = listener.accept() else {
                    return;
                };
                stream
                    .set_read_timeout(Some(std::time::Duration::from_secs(5)))
                    .ok();
                let response = match read_http_request(&mut stream) {
                    Ok(body) => {
                        captured_for_thread
                            .lock()
                            .unwrap_or_else(|err| err.into_inner())
                            .push(body.clone());
                        match response {
                            MockResponse::ForRequest(respond) => respond(&body),
                            response => response,
                        }
                    }
                    Err(_) => continue,
                };
                serve_mock_response(stream, response);
            }
        });
        Self {
            base_url: format!("http://{addr}/v1"),
            captured_bodies,
        }
    }

    fn summary_after_rejection(first: MockResponse, summary: &str) -> Self {
        let mut responses = vec![first];
        responses.extend(
            (0..16).map(|_| {
                MockResponse::Sse(vec![long_summary_sse_tagged(summary), "[DONE]".into()])
            }),
        );
        Self::start(responses)
    }

    pub(crate) fn captured_bodies(&self) -> Vec<String> {
        self.captured_bodies
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .clone()
    }
}

/// 读完整 HTTP 请求并返回 body 文本（供测试断言请求内容）。
fn read_http_request(stream: &mut TcpStream) -> std::io::Result<String> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 1024];
    let header_end = loop {
        let n = stream.read(&mut chunk)?;
        if n == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "client closed before request end",
            ));
        }
        buf.extend_from_slice(&chunk[..n]);
        if let Some(pos) = buf.windows(4).position(|window| window == b"\r\n\r\n") {
            break pos + 4;
        }
    };
    let headers = String::from_utf8_lossy(&buf[..header_end]).to_ascii_lowercase();
    let content_length = headers
        .lines()
        .find_map(|line| line.strip_prefix("content-length:"))
        .and_then(|value| value.trim().parse::<usize>().ok())
        .unwrap_or(0);
    while buf.len() < header_end + content_length {
        let n = stream.read(&mut chunk)?;
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..n]);
    }
    Ok(String::from_utf8_lossy(&buf[header_end..]).into_owned())
}

fn sse_body(events: &[String]) -> String {
    events
        .iter()
        .map(|event| format!("data: {event}\n\n"))
        .collect()
}

fn serve_mock_response(mut stream: TcpStream, response: MockResponse) {
    match response {
        MockResponse::ForRequest(_) => unreachable!("request handler resolved before serving"),
        MockResponse::DropBeforeHeaders => {
            let _ = stream.shutdown(std::net::Shutdown::Both);
        }
        MockResponse::Status(code, body) => {
            let _ = write!(
                    stream,
                    "HTTP/1.1 {code} Mock Error\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
        }
        MockResponse::Sse(events) => {
            let body = sse_body(&events);
            let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
        }
        MockResponse::SseInterrupt(events) => {
            let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\n\r\n"
                );
            for event in events {
                let payload = format!("data: {event}\n\n");
                let _ = write!(stream, "{:x}\r\n{}\r\n", payload.len(), payload);
            }
            let _ = stream.flush();
            let _ = stream.shutdown(std::net::Shutdown::Both);
            return;
        }
        MockResponse::SseThenHang(events) => {
            let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\n\r\n"
                );
            for event in events {
                let payload = format!("data: {event}\n\n");
                let _ = write!(stream, "{:x}\r\n{}\r\n", payload.len(), payload);
            }
            let _ = stream.flush();
            std::thread::sleep(std::time::Duration::from_secs(5));
            return;
        }
    }
    let _ = stream.flush();
}

/// Minimal in-memory AppState for run_agent_loop tests. Settings live only in
/// memory and usage records go to a unique temp dir, so user settings/providers
/// are never touched.
pub(crate) fn test_app_state() -> AppState {
    let offline_models =
        crate::offline_models::OfflineModelManager::headless(reqwest::Client::new());
    AppState::base(
        Settings::default(),
        std::env::temp_dir().join(format!(
            "kivio-agent-loop-test-usage-{}",
            uuid::Uuid::new_v4()
        )),
        reqwest::Client::new(),
        #[cfg(target_os = "macos")]
        crate::macos_ocr::MacOcrClient::disabled(),
        offline_models.clone(),
        crate::rapidocr::RapidOcrClient::new(offline_models),
    )
}

pub(crate) fn test_provider(base_url: &str) -> ModelProvider {
    ModelProvider {
        id: "test-provider".to_string(),
        name: "Test Provider".to_string(),
        api_keys: vec!["test-key".to_string()],
        api_key_legacy: None,
        base_url: base_url.to_string(),
        available_models: Vec::new(),
        enabled_models: Vec::new(),
        enabled: true,
        api_format: "openai_chat".to_string(),
        model_overrides: std::collections::HashMap::new(),
        compress_request_body: false,
        request: Default::default(),
        active_key_index: 0,
        disabled_key_indices: Vec::new(),
    }
}

#[derive(Clone)]
pub(crate) struct AgentRunConfig<'a> {
    config: ApplicationRunConfig<'a>,
    pub runtime_messages: Vec<Value>,
}

impl<'a> AgentRunConfig<'a> {
    pub(crate) fn into_application(mut self) -> ApplicationRunConfig<'a> {
        self.config.history = import_history(self.runtime_messages).into();
        self.config
    }
}

impl<'a> std::ops::Deref for AgentRunConfig<'a> {
    type Target = ApplicationRunConfig<'a>;
    fn deref(&self) -> &Self::Target {
        &self.config
    }
}

impl std::ops::DerefMut for AgentRunConfig<'_> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.config
    }
}

pub(crate) fn test_run_config<'a>(state: &'a AppState, base_url: &str) -> AgentRunConfig<'a> {
    AgentRunConfig {
        runtime_messages: vec![
            serde_json::json!({ "role": "system", "content": "system prompt" }),
            serde_json::json!({ "role": "user", "content": "请读取文件" }),
        ],
        config: ApplicationRunConfig {
            state,
            provider_runtime: None,
            todo_state: Default::default(),
            conversation_id: "conversation".to_string(),
            tool_conversation_id: "conversation".to_string(),
            depth: 0,
            interactive_host: false,
            run_id: "run".to_string(),
            message_id: "message".to_string(),
            generation: 1,
            provider: test_provider(base_url),
            model: "test-model".to_string(),
            history: Default::default(),
            tools: vec![native_read_file_tool()],
            blocked_tool_calls: Vec::new(),
            plan_state: Default::default(),
            mcp_tool_ids: Vec::new(),
            mcp_server_ids: Vec::new(),
            settings: Settings::default(),
            effective_chat_tools: ChatToolsConfig::default(),
            bot_tools: None,
            language: "zh-CN".to_string(),
            thinking_enabled: false,
            thinking_level: None,
            web_search_mode: crate::chat::types::WebSearchMode::Off,
            max_output_tokens: 1024,
            retry_attempts: 1,
            runtime_context: None,
            bot_turn_context: None,
            request_projection: None,
            provider_tools_fallback_prompt: Default::default(),
            initial_cache_usage: None,
            initial_anchor_total_tokens: None,
            initial_anchor_trailing_estimate: 0,
        },
    }
}

/// 构造一条 SSE delta，其 content 为 `prefix + 240 个填充字符`（总 ≥200 chars），
/// 满足 compaction 质量兜底 `MIN_SUMMARY_CHARS`。L2 摘要 mock 用它返回达标摘要。
fn long_summary_sse(prefix: &str) -> String {
    let pad = "细节填充".repeat(60);
    format!(r#"{{"choices":[{{"delta":{{"content":"{prefix}{pad}"}},"finish_reason":"stop"}}]}}"#)
}

/// 同上，但 content 包在 `<summary>...</summary>` 内（验证 extract_summary_text 抽签）。
fn long_summary_sse_tagged(prefix: &str) -> String {
    let pad = "细节填充".repeat(60);
    format!(
        r#"{{"choices":[{{"delta":{{"content":"<summary>\n{prefix}{pad}\n</summary>"}},"finish_reason":"stop"}}]}}"#
    )
}

/// A complete archived group exceeding the recent-history budget.
fn archived_work(label: &str) -> String {
    format!("{label}\n{}", "archived diagnostic ".repeat(5_000))
}

/// Streaming planning step: one `read` tool call, then `[DONE]`.
fn planning_tool_call_sse_events() -> Vec<String> {
    vec![
            r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call_read","function":{"name":"read","arguments":"{\"path\":\"/tmp/kivio-test.txt\"}"}}]}}]}"#
                .to_string(),
            r#"{"choices":[{"delta":{},"finish_reason":"tool_calls"}]}"#.to_string(),
            "[DONE]".to_string(),
        ]
}

/// 把一份非流式 chat-completion JSON 固件转成等价的 SSE 事件序列。
pub(crate) fn sse_from_completion_json(body: &str) -> Vec<String> {
    let parsed: Value = serde_json::from_str(body).expect("mock body must be valid JSON");
    let message = &parsed["choices"][0]["message"];
    let mut events = Vec::new();
    if let Some(reasoning) = message["reasoning_content"]
        .as_str()
        .filter(|text| !text.is_empty())
    {
        events.push(
            serde_json::json!({"choices":[{"delta":{"reasoning_content": reasoning}}]}).to_string(),
        );
    }
    if let Some(content) = message["content"].as_str().filter(|text| !text.is_empty()) {
        events.push(serde_json::json!({"choices":[{"delta":{"content": content}}]}).to_string());
    }
    if let Some(tool_calls) = message["tool_calls"].as_array() {
        // 流式约定要 index；参数不切片（测试不关心分片，只关心最终 draft）。
        let deltas = tool_calls
            .iter()
            .enumerate()
            .map(|(index, call)| {
                let mut call = call.clone();
                call["index"] = serde_json::json!(index);
                call
            })
            .collect::<Vec<_>>();
        events.push(serde_json::json!({"choices":[{"delta":{"tool_calls": deltas}}]}).to_string());
    }
    if let Some(finish) = parsed["choices"][0]["finish_reason"].as_str() {
        events.push(
            serde_json::json!({"choices":[{"delta":{},"finish_reason": finish}]}).to_string(),
        );
    }
    // usage 必须带过来：静默超窗的判定就靠 provider 实报的 prompt_tokens（空正文 + 顶窗
    // ⇒ 改判 ContextOverflow）。流式里 usage 走末尾那个 choices 为空的块。
    if let Some(usage) = parsed.get("usage").filter(|usage| !usage.is_null()) {
        events.push(serde_json::json!({"choices":[],"usage": usage}).to_string());
    }
    events.push("[DONE]".to_string());
    events
}

struct ToolRoundContext<'a> {
    pub(crate) conversation_id: &'a str,
    pub(crate) run_id: &'a str,
    pub(crate) message_id: &'a str,
    pub(crate) provider: &'a crate::settings::ModelProvider,
    pub(crate) model: &'a str,
    pub(crate) generation: u64,
    pub(crate) round: u32,
    pub(crate) depth: u8,
    pub(crate) tool_conversation_id: &'a str,
    pub(crate) plan_state: &'a crate::chat::types::AgentPlanState,
    pub(crate) mcp_tool_ids: &'a [(String, String)],
    pub(crate) mcp_server_ids: &'a [String],
    pub(crate) approval_policy: &'a str,
    pub(crate) interactive_host: bool,
    /// finish_reason of the generation that produced these tool calls. When
    /// `"length"`, the model hit max_output_tokens and any tool-call JSON is
    /// truncated — so we explain *that* instead of "invalid JSON, retry".
    pub(crate) finish_reason: Option<FinishKind>,
}

fn test_round_context() -> ToolRoundContext<'static> {
    ToolRoundContext {
        conversation_id: "conversation",
        run_id: "run",
        message_id: "message",
        provider: {
            static PROVIDER: std::sync::LazyLock<ModelProvider> =
                std::sync::LazyLock::new(|| test_provider("http://127.0.0.1:9/v1"));
            &PROVIDER
        },
        model: "test-model",
        generation: 1,
        round: 1,
        depth: 0,
        tool_conversation_id: "conversation",
        plan_state: {
            static PLAN_STATE: std::sync::LazyLock<crate::chat::types::AgentPlanState> =
                std::sync::LazyLock::new(crate::chat::types::AgentPlanState::default);
            &PLAN_STATE
        },
        mcp_tool_ids: &[],
        mcp_server_ids: &[],
        approval_policy: "auto",
        interactive_host: false,
        finish_reason: None,
    }
}

fn pending_tool_call(id: &str, function_name: &str) -> PendingToolCall {
    let arguments = test_tool_arguments(function_name);
    PendingToolCall {
        id: id.to_string(),
        function_name: function_name.to_string(),
        arguments_raw: serde_json::to_string(&arguments).expect("serialize test arguments"),
        arguments,
        arguments_parse_error: None,
        signature: None,
    }
}

fn test_tool_arguments(function_name: &str) -> Value {
    match function_name.to_ascii_lowercase().as_str() {
        "read" => serde_json::json!({ "path": "/tmp/kivio-test.txt" }),
        "web_fetch" => serde_json::json!({ "url": "https://example.com" }),
        "bash" | "run_command" => serde_json::json!({ "command": "echo 1" }),
        "ask_user" => serde_json::json!({
            "questions": [
                {
                    "id": "scope",
                    "prompt": "Which scope should I use?",
                    "options": [
                        { "id": "mvp", "label": "MVP" },
                        { "id": "full", "label": "Full" }
                    ]
                }
            ]
        }),
        _ => serde_json::json!({}),
    }
}

#[test]
fn visible_tool_segment_calls_skip_hidden_disabled_builtin_feedback() {
    let tools = vec![native_read_file_tool()];
    let blocked = vec![native_run_command_tool()];
    let calls = vec![
        pending_tool_call("call_read", "read"),
        pending_tool_call("call_blocked", "bash"),
        pending_tool_call("call_hidden_disabled", "web_search"),
        pending_tool_call("call_unknown", "mcp__server__tool"),
    ];

    let visible = visible_tool_segment_calls(&tools, &blocked, &calls);

    assert_eq!(
        visible
            .iter()
            .map(|call| call.id.as_str())
            .collect::<Vec<_>>(),
        vec!["call_read", "call_blocked", "call_unknown"]
    );
}

#[tokio::test]
async fn disabled_tool_feedback_lists_remaining_tools_without_disabling_file_access() {
    let host = Arc::new(TestHost::default());
    let executor = Arc::new(RecordingExecutor::default());
    let mut settings = Settings::default();
    settings.chat_tools.approval_policy = "auto".into();
    let result = execute_tool_round(
        &host,
        &executor,
        &settings,
        test_round_context(),
        &[native_read_file_tool()],
        &[],
        vec![
            pending_tool_call("disabled_bash", "bash"),
            pending_tool_call("available_read", "read"),
        ],
    )
    .await;
    let feedback = result.response_messages[0].text_content();
    assert!(feedback.contains("Available tools: read"), "{feedback}");
    assert!(feedback.contains("this tool only"), "{feedback}");
    assert_eq!(executor.events(), vec!["start:read", "finish:read"]);
    assert_eq!(result.tool_records.len(), 1);
    assert_eq!(result.tool_records[0].status, ToolCallStatus::Success);
}

#[tokio::test]
async fn tool_round_passes_parent_plan_and_mcp_authority_to_native_dispatch() {
    struct InspectContext;
    impl ToolExecutor for InspectContext {
        fn call<'a>(
            &'a self,
            progress: &'a crate::chat::agent::execute::ToolProgress,
            ctx: &'a ToolExecutionContext<'a>,
            _: &'a ChatToolDefinition,
            _: Value,
        ) -> super::super::execute::ToolExecutorFuture<'a> {
            Box::pin(async move {
                let native = crate::mcp::registry::NativeToolContext::from_execution(ctx, progress);
                assert_eq!(
                    native.plan_state.mode,
                    crate::chat::types::AgentPlanMode::Plan
                );
                assert_eq!(native.plan_state.plan.as_deref(), Some("approved snapshot"));
                assert_eq!(native.mcp_tool_ids.len(), 1);
                assert_eq!(native.mcp_tool_ids[0].0, "allowed");
                assert_eq!(native.mcp_tool_ids[0].1, "mcp__allowed__read");
                assert_eq!(native.mcp_server_ids.len(), 1);
                assert_eq!(native.mcp_server_ids[0], "allowed");
                assert_eq!(native.approval_policy, "readonly_auto_sensitive_confirm");
                assert!(native.interactive_host);
                assert_eq!(
                    native.control.as_ref().unwrap().invocation_id(),
                    progress.control.invocation_id()
                );
                Ok(super::super::execute::AgentToolOutput::default())
            })
        }
    }
    let plan = crate::chat::types::AgentPlanState {
        mode: crate::chat::types::AgentPlanMode::Plan,
        plan: Some("approved snapshot".into()),
        ..Default::default()
    };
    let tool_ids = vec![("allowed".to_string(), "mcp__allowed__read".to_string())];
    let server_ids = vec!["allowed".to_string()];
    let context = ToolRoundContext {
        plan_state: &plan,
        mcp_tool_ids: &tool_ids,
        mcp_server_ids: &server_ids,
        approval_policy: "readonly_auto_sensitive_confirm",
        interactive_host: true,
        ..test_round_context()
    };
    let mut settings = Settings::default();
    settings.chat_tools.approval_policy = "auto".into();
    let result = execute_tool_round(
        &Arc::new(TestHost::default()),
        &Arc::new(InspectContext),
        &settings,
        context,
        &[native_read_file_tool()],
        &[],
        vec![pending_tool_call("call", "read")],
    )
    .await;
    assert_eq!(result.tool_records.len(), 1);
    assert_eq!(result.tool_records[0].status, ToolCallStatus::Success);
}

fn test_mcp_tool(name: &str, annotations: Value) -> ChatToolDefinition {
    ChatToolDefinition {
        id: format!("mcp__demo__{name}"),
        name: name.to_string(),
        description: "MCP test tool".to_string(),
        source: "mcp".to_string(),
        server_id: Some("demo".to_string()),
        server_name: Some("Demo".to_string()),
        input_schema: serde_json::json!({ "type": "object", "properties": {} }),
        sensitive: false,
        annotations: Some(annotations),
        output_schema: None,
    }
}

fn tool_call_ids(messages: &[ModelMessage]) -> Vec<&str> {
    messages
        .iter()
        .flat_map(|message| &message.content)
        .filter_map(|part| match part {
            MessagePart::ToolResult { tool_call_id, .. } => Some(tool_call_id.as_str()),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn tool_image_follow_up_waits_for_all_results_across_batches_and_errors() {
    // Regression: read(image) + bash produced tool/read, user/image, tool/bash.
    // Strict providers reject the image turn with "No tool output found" for bash.
    for trailing in ["web_fetch", "bash", "missing_tool"] {
        let host = Arc::new(TestHost::default());
        let executor = Arc::new(RecordingExecutor {
            image_after_read: true,
            ..Default::default()
        });
        let mut settings = Settings::default();
        settings.chat_tools.approval_policy = "auto".into();
        let tools = vec![
            native_read_file_tool(),
            native_web_fetch_tool(),
            native_run_command_tool(),
        ];
        let result = execute_tool_round(
            &host,
            &executor,
            &settings,
            test_round_context(),
            &tools,
            &[],
            vec![
                pending_tool_call("call_read", "read"),
                pending_tool_call("call_next", trailing),
            ],
        )
        .await;
        assert!(!result.cancelled);
        assert_eq!(result.response_messages.len(), 3);
        assert_eq!(tool_call_ids(&result.response_messages)[0], "call_read");
        assert_eq!(
            tool_call_ids(&result.response_messages)[1],
            "call_next",
            "No tool output found for call_next before image turn ({trailing})"
        );
        assert!(matches!(
            result.response_messages[2].content[0],
            MessagePart::Image { .. }
        ));
    }
}

#[tokio::test]
async fn tool_round_runs_parallel_eligible_tools_concurrently_and_keeps_result_order() {
    let host = Arc::new(TestHost::default());
    let executor = Arc::new(RecordingExecutor::default());
    let mut settings = Settings::default();
    // This regression exercises scheduling after explicit authorization, not approval prompts.
    settings.chat_tools.approval_policy = "auto".into();
    let tools = vec![native_read_file_tool(), native_web_fetch_tool()];

    let result = execute_tool_round(
        &host,
        &executor,
        &settings,
        test_round_context(),
        &tools,
        &[],
        vec![
            pending_tool_call("call_read", "read"),
            pending_tool_call("call_fetch", "web_fetch"),
        ],
    )
    .await;

    assert_eq!(executor.max_active(), 2);
    let events = executor.events();
    let first_finish = events
        .iter()
        .position(|event| event.starts_with("finish:"))
        .expect("finish event");
    assert_eq!(
        first_finish, 2,
        "both calls should start before either finishes"
    );
    assert_eq!(result.response_messages.len(), 2);
    assert_eq!(
        tool_call_ids(&result.response_messages).get(0).copied(),
        Some("call_read")
    );
    assert_eq!(
        tool_call_ids(&result.response_messages).get(1).copied(),
        Some("call_fetch")
    );
    assert_eq!(result.tool_records.len(), 2);
    assert!(result
        .tool_records
        .iter()
        .all(|record| matches!(record.status, ToolCallStatus::Success)));
}

#[test]
fn write_tools_stay_outside_parallel_whitelist() {
    let mut settings = Settings::default();
    settings.chat_tools.approval_policy = "auto".to_string();
    for tool in [
        crate::mcp::types::native_write_file_tool(),
        crate::mcp::types::native_edit_file_tool(),
    ] {
        assert!(
            !tool_call_parallel_eligible(&settings, &tool),
            "{} must stay serial even when approval is auto",
            tool.name
        );
    }
    assert!(
        tool_call_parallel_eligible(&settings, &native_read_file_tool()),
        "read-only tools remain parallel-eligible"
    );
}

#[tokio::test]
async fn tool_round_runs_read_only_mcp_tools_concurrently() {
    let host = Arc::new(TestHost::default());
    let executor = Arc::new(RecordingExecutor::default());
    let mut settings = Settings::default();
    // This regression exercises scheduling after explicit authorization, not approval prompts.
    settings.chat_tools.approval_policy = "auto".into();
    let tools = vec![
        test_mcp_tool("search_a", serde_json::json!({ "readOnlyHint": true })),
        test_mcp_tool("search_b", serde_json::json!({ "readOnlyHint": true })),
    ];

    let result = execute_tool_round(
        &host,
        &executor,
        &settings,
        test_round_context(),
        &tools,
        &[],
        vec![
            pending_tool_call("call_mcp_a", "search_a"),
            pending_tool_call("call_mcp_b", "search_b"),
        ],
    )
    .await;

    assert_eq!(executor.max_active(), 2);
    assert_eq!(
        tool_call_ids(&result.response_messages),
        vec!["call_mcp_a", "call_mcp_b"]
    );
    assert!(result
        .tool_records
        .iter()
        .all(|record| matches!(record.status, ToolCallStatus::Success)));
}

#[tokio::test]
async fn tool_round_keeps_ask_user_serial_between_parallel_safe_tools() {
    let host = Arc::new(TestHost::default());
    let executor = Arc::new(RecordingExecutor::default());
    let settings = Settings::default();
    let mut tools = vec![native_read_file_tool(), native_web_fetch_tool()];
    crate::chat::ask_user::append_tool_definitions(&mut tools);

    let result = execute_tool_round(
        &host,
        &executor,
        &settings,
        test_round_context(),
        &tools,
        &[],
        vec![
            pending_tool_call("call_read", "read"),
            pending_tool_call("call_ask", "ask_user"),
            pending_tool_call("call_fetch", "web_fetch"),
        ],
    )
    .await;

    assert_eq!(executor.max_active(), 1);
    assert_eq!(
        executor.events(),
        vec![
            "start:read",
            "finish:read",
            "start:web_fetch",
            "finish:web_fetch"
        ]
    );
    assert_eq!(
        tool_call_ids(&result.response_messages),
        vec!["call_read", "call_ask", "call_fetch"]
    );
    let ask_user_record = result
        .tool_records
        .iter()
        .find(|record| record.id == "call_ask")
        .expect("ask_user record");
    assert!(matches!(ask_user_record.status, ToolCallStatus::Skipped));
    assert_eq!(
        ask_user_record.name,
        crate::chat::ask_user::ASK_USER_TOOL_NAME
    );
    assert_eq!(ask_user_record.trace_id.as_deref(), Some("run"));
    assert_eq!(
        ask_user_record.span_id.as_deref(),
        Some("tool_round_1_call_ask")
    );
}

#[tokio::test]
async fn tool_round_keeps_destructive_mcp_tools_serial() {
    let host = Arc::new(TestHost::default());
    let executor = Arc::new(RecordingExecutor::default());
    let mut settings = Settings::default();
    settings.chat_tools.approval_policy = "auto".to_string();
    let tools = vec![test_mcp_tool(
        "write_remote",
        serde_json::json!({ "destructiveHint": true }),
    )];

    let result = execute_tool_round(
        &host,
        &executor,
        &settings,
        test_round_context(),
        &tools,
        &[],
        vec![
            pending_tool_call("call_mcp_write_1", "write_remote"),
            pending_tool_call("call_mcp_write_2", "write_remote"),
        ],
    )
    .await;

    assert_eq!(executor.max_active(), 1);
    assert_eq!(
        tool_call_ids(&result.response_messages),
        vec!["call_mcp_write_1", "call_mcp_write_2"]
    );
}

#[tokio::test]
async fn tool_round_keeps_open_world_mcp_tools_serial_even_when_read_only() {
    let host = Arc::new(TestHost::default());
    let executor = Arc::new(RecordingExecutor::default());
    let mut settings = Settings::default();
    settings.chat_tools.approval_policy = "auto".to_string();
    let tools = vec![test_mcp_tool(
        "remote_search",
        serde_json::json!({ "readOnlyHint": true, "openWorldHint": true }),
    )];

    let result = execute_tool_round(
        &host,
        &executor,
        &settings,
        test_round_context(),
        &tools,
        &[],
        vec![
            pending_tool_call("call_mcp_remote_1", "remote_search"),
            pending_tool_call("call_mcp_remote_2", "remote_search"),
        ],
    )
    .await;

    assert_eq!(executor.max_active(), 1);
    assert_eq!(
        tool_call_ids(&result.response_messages),
        vec!["call_mcp_remote_1", "call_mcp_remote_2"]
    );
}

#[tokio::test]
async fn tool_round_preserves_unknown_and_invalid_call_order() {
    let host = Arc::new(TestHost::default());
    let executor = Arc::new(RecordingExecutor::default());
    let mut settings = Settings::default();
    // This regression exercises scheduling after explicit authorization, not approval prompts.
    settings.chat_tools.approval_policy = "auto".into();
    let tools = vec![native_read_file_tool(), native_web_fetch_tool()];
    let mut invalid_fetch = pending_tool_call("call_bad_args", "web_fetch");
    invalid_fetch.arguments_parse_error = Some("expected compact object".to_string());

    let result = execute_tool_round(
        &host,
        &executor,
        &settings,
        test_round_context(),
        &tools,
        &[],
        vec![
            pending_tool_call("call_read", "read"),
            pending_tool_call("call_fetch", "web_fetch"),
            pending_tool_call("call_missing", "missing_tool"),
            pending_tool_call("call_read_after_unknown", "read"),
            invalid_fetch,
            pending_tool_call("call_final", "read"),
        ],
    )
    .await;

    let error_records = result
        .tool_records
        .iter()
        .filter(|record| matches!(record.status, ToolCallStatus::Error))
        .collect::<Vec<_>>();

    assert_eq!(executor.max_active(), 2);
    assert_eq!(
        tool_call_ids(&result.response_messages),
        vec![
            "call_read",
            "call_fetch",
            "call_missing",
            "call_read_after_unknown",
            "call_bad_args",
            "call_final"
        ]
    );
    assert_eq!(
        result
            .tool_records
            .iter()
            .map(|record| record.id.as_str())
            .collect::<Vec<_>>(),
        vec![
            "call_read",
            "call_fetch",
            "call_missing",
            "call_read_after_unknown",
            "call_bad_args",
            "call_final"
        ]
    );
    assert_eq!(
        error_records
            .iter()
            .map(|record| record.id.as_str())
            .collect::<Vec<_>>(),
        vec!["call_missing", "call_bad_args"]
    );
    assert!(error_records
        .iter()
        .all(|record| record.trace_id.as_deref() == Some("run")));
    assert_eq!(
        error_records
            .iter()
            .map(|record| record.span_id.as_deref())
            .collect::<Vec<_>>(),
        vec![
            Some("tool_round_1_call_missing"),
            Some("tool_round_1_call_bad_args")
        ]
    );
    let start_events = executor
        .events()
        .into_iter()
        .filter(|event| event.starts_with("start:"))
        .collect::<Vec<_>>();
    assert_eq!(start_events.len(), 4, "only executable tools should run");

    // 喂回自愈（对齐 opencode）：未知工具的 tool result 必须列出已声明工具，
    // 让模型下一轮自我纠正，而不是只丢一句 Unknown。
    let unknown_message = result
        .response_messages
        .iter()
        .find(|message| matches!(&message.content[0], MessagePart::ToolResult { tool_call_id, .. } if tool_call_id == "call_missing"))
        .expect("unknown tool response present");
    let content = unknown_message.text_content();
    assert!(content.contains("Unknown tool: missing_tool"), "{content}");
    assert!(content.contains("Available tools:"), "{content}");
    assert!(content.contains("read"), "{content}");
    assert!(content.contains("web_fetch"), "{content}");
}

#[tokio::test]
async fn tool_round_matches_capitalized_tool_names_case_insensitively() {
    // Cursor 系模型（grok-composer 等）会按训练时的大写工具名出牌（Read/Grep）。
    // 唯一命中时按声明工具执行，不走未知工具路径。
    let host = Arc::new(TestHost::default());
    let executor = Arc::new(RecordingExecutor::default());
    let settings = Settings::default();
    let tools = vec![native_read_file_tool(), native_web_fetch_tool()];

    let result = execute_tool_round(
        &host,
        &executor,
        &settings,
        test_round_context(),
        &tools,
        &[],
        vec![pending_tool_call("call_cap_read", "Read")],
    )
    .await;

    assert!(
        result
            .tool_records
            .iter()
            .all(|record| !matches!(record.status, ToolCallStatus::Error)),
        "capitalized Read must execute, not error: {:?}",
        result.tool_records
    );
    let start_events = executor
        .events()
        .into_iter()
        .filter(|event| event.starts_with("start:"))
        .collect::<Vec<_>>();
    assert_eq!(start_events.len(), 1, "the case-variant call executes");
}

#[tokio::test]
async fn tool_round_records_plan_blocked_tool_as_skipped() {
    let host = Arc::new(TestHost::default());
    let executor = Arc::new(RecordingExecutor::default());
    let settings = Settings::default();
    let tools = vec![native_read_file_tool()];
    let blocked = vec![native_run_command_tool()];

    let result = execute_tool_round(
        &host,
        &executor,
        &settings,
        test_round_context(),
        &tools,
        &blocked,
        vec![pending_tool_call("call_bash", "bash")],
    )
    .await;

    assert_eq!(executor.max_active(), 0);
    assert_eq!(result.response_messages.len(), 1);
    assert!(result.response_messages[0]
        .text_content()
        .contains("blocked in Plan mode"));
    assert_eq!(result.tool_records.len(), 1);
    let record = &result.tool_records[0];
    assert_eq!(record.id, "call_bash");
    assert_eq!(record.name, "bash");
    assert!(matches!(record.status, ToolCallStatus::Skipped));
    assert!(record
        .error
        .as_deref()
        .unwrap_or_default()
        .contains("blocked in Plan mode"));
    assert_eq!(record.trace_id.as_deref(), Some("run"));
    assert_eq!(record.span_id.as_deref(), Some("tool_round_1_call_bash"));
}

#[tokio::test]
async fn tool_round_cancels_unstarted_calls_after_running_tool_is_cancelled() {
    let host = Arc::new(TestHost::cancelling_after(Duration::from_millis(5)));
    let executor = Arc::new(RecordingExecutor::default());
    let settings = Settings::default();
    let tools = vec![native_read_file_tool(), native_run_command_tool()];

    let result = execute_tool_round(
        &host,
        &executor,
        &settings,
        test_round_context(),
        &tools,
        &[],
        vec![
            pending_tool_call("call_read", "read"),
            pending_tool_call("call_bash", "bash"),
        ],
    )
    .await;

    assert!(result.cancelled);
    assert_eq!(
        tool_call_ids(&result.response_messages),
        vec!["call_read", "call_bash"]
    );
    assert_eq!(
        result
            .tool_records
            .iter()
            .map(|record| record.id.as_str())
            .collect::<Vec<_>>(),
        vec!["call_read", "call_bash"]
    );
    assert!(result
        .tool_records
        .iter()
        .all(|record| matches!(record.status, ToolCallStatus::Cancelled)));
    let start_events = executor
        .events()
        .into_iter()
        .filter(|event| event.starts_with("start:"))
        .collect::<Vec<_>>();
    assert_eq!(
        start_events,
        vec!["start:read"],
        "remaining serial tools must not start after cancellation"
    );
}

#[tokio::test]
async fn tool_round_keeps_serial_only_tools_non_overlapping() {
    let host = Arc::new(TestHost::default());
    let executor = Arc::new(RecordingExecutor::default());
    let settings = Settings::default();
    let tools = vec![native_run_command_tool()];

    let result = execute_tool_round(
        &host,
        &executor,
        &settings,
        test_round_context(),
        &tools,
        &[],
        vec![
            pending_tool_call("call_bash_1", "bash"),
            pending_tool_call("call_bash_2", "bash"),
        ],
    )
    .await;

    assert_eq!(executor.max_active(), 1);
    assert_eq!(
        executor.events(),
        vec!["start:bash", "finish:bash", "start:bash", "finish:bash"]
    );
    assert_eq!(result.response_messages.len(), 2);
    assert_eq!(
        tool_call_ids(&result.response_messages).get(0).copied(),
        Some("call_bash_1")
    );
    assert_eq!(
        tool_call_ids(&result.response_messages).get(1).copied(),
        Some("call_bash_2")
    );
}

// ===== Fallback scenarios (6 synthesis/planning fallbacks in run_agent_loop) =====

#[test]
fn fallback_responses_are_bilingual() {
    assert_eq!(
            empty_synthesis_fallback_response("zh-CN"),
            "工具调用已经完成，但模型没有返回最终总结。上方工具结果已保存在本轮回复中，你可以继续追问，或让我重新生成总结。"
        );
    assert_eq!(
            empty_synthesis_fallback_response("en-US"),
            "The tool calls completed, but the model did not return a final summary. The tool results above were saved with this reply; you can continue from them or regenerate the summary."
        );
    assert_eq!(
            synthesis_failed_fallback_response("zh-CN"),
            "最终总结生成失败(可能是模型供应商内容审核拦截)。上方工具结果已保存在本轮回复中,你可以继续追问、让我重新生成,或更换聊天模型再试。"
        );
    assert_eq!(
            synthesis_failed_fallback_response("en-US"),
            "Final summary generation failed (possibly provider content moderation). The tool results above were saved with this reply; you can continue from them, regenerate, or switch the chat model and retry."
        );
    assert_eq!(
            tool_planning_failed_fallback_response("zh-CN"),
            "工具调用参数生成失败，这一步还没有真正执行写入。主对话已保留，你可以让我缩小范围、改用补丁，或重新生成。"
        );
    assert_eq!(
            tool_planning_failed_fallback_response("en-US"),
            "Tool-call argument generation failed before the write actually ran. This conversation was preserved; you can ask me to narrow the scope, use a patch, or regenerate."
        );
}

/// Fallback A (integration): the provider stream breaks mid-connection after a
/// tool-call draft has started; run_agent_loop must return Ok with
/// stream_outcome "error" instead of bubbling an invoke error.
#[tokio::test]
async fn run_loop_stream_planning_interrupt_after_tool_draft_returns_error_result() {
    let server = MockModelServer::start(vec![MockResponse::SseInterrupt(vec![
            r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call_read","function":{"name":"read","arguments":"{\"path\":\"/tmp/"}}]}}]}"#
                .to_string(),
        ])]);
    let state = test_app_state();
    let config = test_run_config(&state, &server.base_url);
    let host = Arc::new(TestHost::default());
    let executor = Arc::new(RecordingExecutor::default());

    let result = run_agent_loop(config, &host, &executor)
        .await
        .expect("planning interruption with tool draft must not bubble Err");

    let fallback = tool_planning_failed_fallback_response("zh-CN");
    assert_eq!(result.stream_outcome, "error");
    assert_eq!(result.content, fallback);
    assert_eq!(result.degraded.as_ref().unwrap().text, fallback);
    assert_eq!(result.tool_records.len(), 1);
    assert_eq!(result.tool_records[0].id, "call_read");
    assert!(matches!(
        result.tool_records[0].status,
        ToolCallStatus::Error
    ));
    assert!(
        executor.events().is_empty(),
        "interrupted tool drafts must never execute"
    );
    assert_eq!(result.api_messages.len(), 1);
    assert_eq!(
        result.api_messages[0]
            .get("content")
            .and_then(Value::as_str),
        Some(fallback.as_str())
    );
}

#[derive(Default)]
struct ProviderTestSink {
    retries: Vec<crate::chat::agent::events::RetryStatus>,
    resets: usize,
}

impl crate::chat::model::StreamSink for ProviderTestSink {
    fn emit(&mut self, _: StreamPart) -> Result<(), crate::chat::model::ModelError> {
        Ok(())
    }
}

impl crate::chat::agent::provider_runtime::ModelOutputSink for ProviderTestSink {
    fn request_started(&mut self, _: &crate::chat::agent::provider_runtime::ModelCall) {}
    fn retry(&mut self, status: crate::chat::agent::events::RetryStatus) {
        self.retries.push(status);
    }
    fn reset_attempt(&mut self) {
        self.resets += 1;
    }
    fn draft_snapshot(&self) -> Vec<(String, String)> {
        Vec::new()
    }
}

#[tokio::test]
async fn stream_request_none_reaches_provider_wire() {
    use crate::chat::agent::provider_runtime::{ModelCall, ModelDelivery, ModelRuntime};
    use crate::chat::model::{GenerateOptions, ModelTool, RequestMetadata, ToolChoice};
    let server = MockModelServer::start(vec![MockResponse::Sse(vec![
        r#"{"choices":[{"delta":{"content":"finished"},"finish_reason":"stop"}]}"#.into(),
        "[DONE]".into(),
    ])]);
    let state = test_app_state();
    let provider = test_provider(&server.base_url);
    let runtime = crate::chat::model::agent_runtime::AppAgentModel::new(&state, &provider, 1);
    let output = runtime
        .generate(
            ModelCall {
                capabilities: None,
                provider_id: provider.id.clone(),
                model: "test-model".into(),
                history: vec![RuntimeMessage::text(
                    crate::chat::model::ModelRole::User,
                    "hello",
                )],
                tools: vec![ModelTool {
                    name: "read".into(),
                    description: String::new(),
                    input_schema: serde_json::json!({"type":"object"}),
                }],
                options: GenerateOptions {
                    tool_choice: ToolChoice::None,
                    thinking_enabled: false,
                    max_tokens: 100,
                    ..Default::default()
                },
                metadata: RequestMetadata {
                    label: "forced finalization".into(),
                    conversation_id: Some("conversation".into()),
                    message_id: Some("message".into()),
                    ..Default::default()
                },
                delivery: ModelDelivery::Streamed,
            },
            &mut ProviderTestSink::default(),
        )
        .await
        .unwrap();
    assert_eq!(
        output.finish_reason.as_ref().map(|reason| reason.kind),
        Some(crate::chat::model::FinishKind::Stop)
    );
    let body: Value = serde_json::from_str(&server.captured_bodies()[0]).unwrap();
    assert_eq!(body["tool_choice"], "none");
    assert!(body.get("tools").is_none());
}

#[tokio::test]
async fn model_request_shares_retry_budget_across_http_and_stream_failures() {
    use crate::chat::agent::provider_runtime::{ModelCall, ModelDelivery, ModelRuntime};
    use crate::chat::model::{GenerateOptions, RequestMetadata};
    let overload = r#"{"type":"error","code":"server_is_overloaded","message":"Try again later","headers":{"retry-after-ms":"2100"}}"#;
    for (format, recover) in [
        ("openai_chat", true),
        ("openai_chat", false),
        ("openai_responses", true),
        ("openai_responses", false),
    ] {
        let (interrupted, success, failure) = if format == "openai_responses" {
            (
                MockResponse::Sse(vec![
                    r#"{"type":"response.output_text.delta","delta":"partial"}"#.into(),
                    overload.into(),
                ]),
                MockResponse::Sse(vec![
                    r#"{"type":"response.output_text.delta","delta":"recovered"}"#.into(),
                    r#"{"type":"response.completed","response":{"status":"completed"}}"#.into(),
                ]),
                MockResponse::Sse(vec![overload.into()]),
            )
        } else {
            (
                MockResponse::SseInterrupt(vec![
                    serde_json::json!({"choices":[{"delta":{"content":"partial 🌱", "reasoning_content":"discarded thought"}}]}).to_string(),
                ]),
                MockResponse::Sse(sse_from_completion_json(
                    r#"{"choices":[{"message":{"role":"assistant","content":"recovered"},"finish_reason":"stop"}]}"#,
                )),
                MockResponse::Status(503, "unavailable".into()),
            )
        };
        let server = MockModelServer::start(vec![
            MockResponse::Status(503, "unavailable".into()),
            interrupted,
            if recover { success } else { failure },
        ]);
        let state = test_app_state();
        let mut provider = test_provider(&server.base_url);
        provider.api_format = format.into();
        let runtime = crate::chat::model::agent_runtime::AppAgentModel::new(&state, &provider, 3);
        let mut sink = ProviderTestSink::default();
        let result = runtime
            .generate(
                ModelCall {
                    capabilities: None,
                    provider_id: provider.id.clone(),
                    model: "test-model".into(),
                    history: vec![RuntimeMessage::text(
                        crate::chat::model::ModelRole::User,
                        "hello",
                    )],
                    tools: Vec::new(),
                    options: GenerateOptions {
                        thinking_enabled: false,
                        max_tokens: 100,
                        ..Default::default()
                    },
                    metadata: RequestMetadata {
                        label: "Budget test".into(),
                        conversation_id: Some("conversation".into()),
                        message_id: Some("message".into()),
                        ..Default::default()
                    },
                    delivery: ModelDelivery::Streamed,
                },
                &mut sink,
            )
            .await;
        assert_eq!(result.is_ok(), recover);
        if format == "openai_responses" {
            assert_eq!(sink.retries.last().unwrap().reason, "Server overloaded");
            if let Err(error) = &result {
                assert_eq!(error.provider_code.as_deref(), Some("server_is_overloaded"));
                assert_eq!(error.retry_after, Some(Duration::from_millis(2100)));
            }
        }
        if let Ok(output) = result {
            assert_eq!(output.text, "recovered");
            assert!(output.reasoning.is_none());
        }
        assert_eq!(server.captured_bodies().len(), 3);
        let progress = &sink.retries;
        assert_eq!(
            progress
                .iter()
                .map(|retry| (retry.attempt, retry.max_retries))
                .collect::<Vec<_>>(),
            vec![(1, 2), (2, 2)]
        );
        assert_eq!(sink.resets, 1);
    }
}

/// A transient disconnect retries only the current model request, keeping completed
/// tool results and never executing an incomplete tool draft.
#[tokio::test]
async fn run_loop_reconnects_current_request_without_replaying_tools() {
    for (interrupt_planning, clean_eof, upstream_error) in [
        (true, false, None),
        (false, false, None),
        (true, true, None),
        (false, true, None),
        (false, false, Some("server_error")),
        (false, false, Some("The service is temporarily unavailable")),
        (false, false, Some("unable to forward upstream")),
        (true, false, Some("upstream_stream_read_error")),
        (false, false, Some("model is at capacity")),
    ] {
        let mut broken = if interrupt_planning {
            planning_tool_call_sse_events()[..1].to_vec()
        } else {
            vec![serde_json::json!({"choices":[{"delta":{"content":"discarded partial 🌱", "reasoning_content":"partial thought"}}]}).to_string()]
        };
        let failed = if let Some(message) = upstream_error {
            broken.push(serde_json::json!({"error":{"message":message}}).to_string());
            MockResponse::Sse(broken)
        } else if clean_eof {
            MockResponse::Sse(broken)
        } else {
            MockResponse::SseInterrupt(broken)
        };
        let answer = sse_from_completion_json(
            r#"{"choices":[{"message":{"role":"assistant","content":"recovered answer"},"finish_reason":"stop"}]}"#,
        );
        let responses = if interrupt_planning {
            vec![
                failed,
                MockResponse::Sse(planning_tool_call_sse_events()),
                MockResponse::Sse(answer),
            ]
        } else {
            vec![
                MockResponse::Sse(planning_tool_call_sse_events()),
                failed,
                MockResponse::Sse(answer),
            ]
        };
        let server = MockModelServer::start(responses);
        let state = test_app_state();
        let mut config = test_run_config(&state, &server.base_url);
        config.retry_attempts = 3;
        let host = Arc::new(TestHost::default());
        let executor = Arc::new(RecordingExecutor::default());
        let result = run_agent_loop(config, &host, &executor)
            .await
            .expect("reconnect must recover");
        assert_eq!(
            result.content, "recovered answer",
            "planning={interrupt_planning}"
        );
        assert_eq!(result.stream_outcome, "completed");
        assert_eq!(result.tool_records.len(), 1);
        assert_eq!(
            executor.events(),
            vec!["start:read", "finish:read"],
            "completed tools must not replay"
        );
        let discarded = host.discarded_attempts.lock().unwrap();
        assert_eq!(discarded.len(), 1);
        if interrupt_planning {
            assert_eq!(discarded[0].3, vec!["call_read"]);
        } else {
            assert_eq!(
                discarded[0].0,
                "discarded partial 🌱".chars().count() as u32
            );
            assert_eq!(discarded[0].1, "partial thought".chars().count() as u32);
            assert!(discarded[0].3.is_empty(), "prior tools must remain");
        }
        let notes = host.retry_notes.lock().unwrap();
        assert!(notes
            .iter()
            .flatten()
            .any(|note| note.contains("retry 1/2")));
        assert_eq!(notes.last(), Some(&None));
        let bodies = server.captured_bodies();
        assert_eq!(bodies.len(), 3);
        let retry_index = if interrupt_planning { 0 } else { 1 };
        assert_eq!(
            bodies[retry_index],
            bodies[retry_index + 1],
            "retry must keep current context"
        );
    }
}

#[tokio::test]
async fn stream_reconnect_is_bounded_and_cancelable_during_backoff() {
    for cancel in [false, true] {
        let server = MockModelServer::start(
            (0..if cancel { 1 } else { 3 })
                .map(|_| MockResponse::SseInterrupt(planning_tool_call_sse_events()[..1].to_vec()))
                .collect(),
        );
        let state = test_app_state();
        let mut config = test_run_config(&state, &server.base_url);
        config.retry_attempts = 3;
        let host = Arc::new(if cancel {
            TestHost::cancelling_after(Duration::from_millis(100))
        } else {
            TestHost::default()
        });
        let started = std::time::Instant::now();
        let executor = Arc::new(RecordingExecutor::default());
        let result = run_agent_loop(config, &host, &executor)
            .await
            .expect("terminal result");
        assert!(executor.events().is_empty());
        assert_eq!(server.captured_bodies().len(), if cancel { 1 } else { 3 });
        assert_eq!(
            result.stream_outcome,
            if cancel { "cancelled" } else { "error" }
        );
        if cancel {
            assert!(started.elapsed() < Duration::from_secs(1));
        }
    }
}

#[tokio::test]
async fn http_backoff_reports_progress_without_restarting_the_run() {
    for drop_before_headers in [false, true] {
        let answer = sse_from_completion_json(
            r#"{"choices":[{"message":{"role":"assistant","content":"recovered"},"finish_reason":"stop"}]}"#,
        );
        let server = MockModelServer::start(vec![
            if drop_before_headers {
                MockResponse::DropBeforeHeaders
            } else {
                MockResponse::Status(503, "temporarily unavailable".into())
            },
            MockResponse::Sse(answer),
        ]);
        let state = test_app_state();
        let mut config = test_run_config(&state, &server.base_url);
        config.tools.clear();
        config.retry_attempts = 2;
        let host = Arc::new(TestHost::default());
        let result = run_agent_loop(config, &host, &Arc::new(RecordingExecutor::default()))
            .await
            .expect("HTTP backoff recovers");
        assert_eq!(result.content, "recovered");
        let bodies = server.captured_bodies();
        assert_eq!(bodies.len(), 2);
        assert_eq!(bodies[0], bodies[1]);
        assert!(host.discarded_attempts.lock().unwrap().is_empty());
        let notes = host.retry_notes.lock().unwrap();
        assert!(notes
            .iter()
            .flatten()
            .any(|note| note.contains("retry 1/1")));
        assert_eq!(notes.last(), Some(&None));
    }
}

/// Once the provider has declared completion, a proxy dropping the transport
/// must not turn a complete answer into a failed/replayed request.
#[tokio::test]
async fn completed_stream_survives_proxy_disconnect_without_replay() {
    for (format, events) in [
        ("openai_chat", vec![serde_json::json!({"error":null,"choices":[{"delta":{"content":"complete"},"finish_reason":"stop"}]}).to_string()]),
        ("openai_responses", vec![
            serde_json::json!({"type":"response.output_text.delta","delta":"complete"}).to_string(),
            serde_json::json!({"type":"response.completed","response":{"status":"completed","output":[]}}).to_string(),
        ]),
        ("gemini", vec![serde_json::json!({"candidates":[{"content":{"parts":[{"text":"complete"}]},"finishReason":"STOP"}]}).to_string()]),
        ("anthropic_messages", vec![
            serde_json::json!({"type":"content_block_delta","delta":{"type":"text_delta","text":"complete"}}).to_string(),
            serde_json::json!({"type":"message_delta","delta":{"stop_reason":"end_turn"}}).to_string(),
        ]),
    ] {
        for hang_after_terminal in [false, true] {
        if hang_after_terminal && !matches!(format, "openai_responses" | "gemini") { continue; }
        let response = if hang_after_terminal { MockResponse::SseThenHang(events.clone()) } else { MockResponse::SseInterrupt(events.clone()) };
        let server = MockModelServer::start(vec![response]);
        let state = test_app_state();
        let mut config = test_run_config(&state, &server.base_url);
        config.tools.clear();
        config.provider.api_format = format.into();
        let host = Arc::new(TestHost::default());
        let executor = Arc::new(RecordingExecutor::default());
        let result = tokio::time::timeout(Duration::from_secs(1), run_agent_loop(config, &host, &executor)).await.expect("completed stream must not wait for HTTP close")
            .unwrap_or_else(|err| panic!("{format}: completed response failed: {err}"));
        assert_eq!(result.content, "complete", "{format}");
        assert_eq!(result.stream_outcome, "completed", "{format}");
        assert_eq!(server.captured_bodies().len(), 1, "{format}");
        assert!(host.discarded_attempts.lock().unwrap().is_empty(), "{format}");
        }
    }
}

#[tokio::test]
async fn preview_feedback_uses_each_answer_arms_provider_and_model() {
    use crate::settings::{ModelCapabilities, ModelInfo};
    use base64::{engine::general_purpose, Engine as _};

    let mut png = std::io::Cursor::new(Vec::new());
    image::DynamicImage::new_rgb8(2, 2)
        .write_to(&mut png, image::ImageFormat::Png)
        .unwrap();
    let png_base64 = general_purpose::STANDARD.encode(png.into_inner());

    for saved_is_vision in [false, true] {
        let arm_server = || {
            MockModelServer::start(vec![
                MockResponse::Sse(vec![
                    serde_json::json!({"choices":[{"delta":{"tool_calls":[{
                        "index":0, "id":"call_preview", "function":{
                            "name":"html_preview", "arguments":"{\"html\":\"<p>Preview</p>\"}"
                        }
                    }]}}]})
                    .to_string(),
                    r#"{"choices":[{"delta":{},"finish_reason":"tool_calls"}]}"#.into(),
                    "[DONE]".into(),
                ]),
                MockResponse::Sse(vec![
                    r#"{"choices":[{"delta":{"content":"done"},"finish_reason":"stop"}]}"#.into(),
                    "[DONE]".into(),
                ]),
            ])
        };
        let vision_server = arm_server();
        let text_server = arm_server();
        let aux_server = MockModelServer::start(vec![MockResponse::Sse(vec![
            r#"{"choices":[{"delta":{"content":"auxiliary preview analysis"},"finish_reason":"stop"}]}"#.into(),
            "[DONE]".into(),
        ])]);

        let model_info = |vision| ModelInfo {
            capabilities: Some(ModelCapabilities {
                vision: Some(vision),
                ..ModelCapabilities::default()
            }),
            ..ModelInfo::default()
        };
        let mut vision_provider = test_provider(&vision_server.base_url);
        vision_provider.id = "vision-provider".into();
        vision_provider
            .model_overrides
            .insert("vision-model".into(), model_info(true));
        vision_provider
            .model_overrides
            .insert("text-model".into(), model_info(saved_is_vision));
        let mut text_provider = test_provider(&text_server.base_url);
        text_provider.id = "text-provider".into();
        text_provider
            .model_overrides
            .insert("text-model".into(), model_info(false));
        text_provider
            .model_overrides
            .insert("vision-model".into(), model_info(saved_is_vision));
        let mut auxiliary = test_provider(&aux_server.base_url);
        auxiliary.id = "aux-provider".into();

        let mut settings = Settings::default();
        settings.retry_enabled = false;
        settings.providers = vec![vision_provider.clone(), text_provider.clone(), auxiliary];
        settings.default_models.vision.provider_id = "aux-provider".into();
        settings.default_models.vision.model = "aux-model".into();
        let (saved_provider, saved_model) = if saved_is_vision {
            ("vision-provider", "vision-model")
        } else {
            ("text-provider", "text-model")
        };
        let conversation: crate::chat::Conversation = serde_json::from_value(serde_json::json!({
            "id": "conv_multi", "title": "Multi-answer", "provider_id": saved_provider,
            "model": saved_model, "messages": [], "created_at": 1, "updated_at": 1,
            "reply_models": [
                {"provider_id": "vision-provider", "model": "vision-model"},
                {"provider_id": "text-provider", "model": "text-model"}
            ]
        }))
        .unwrap();
        let state = Arc::new(test_app_state());
        let executor = Arc::new(PreviewFeedbackExecutor {
            state: state.clone(),
            settings: settings.clone(),
            conversation,
            png_base64: png_base64.clone(),
        });
        let mut vision = test_run_config(&state, &vision_server.base_url);
        vision.conversation_id = "conv_multi".into();
        vision.tool_conversation_id = "conv_multi".into();
        vision.run_id = "vision-arm".into();
        vision.message_id = "vision-answer".into();
        vision.provider = vision_provider;
        vision.model = "vision-model".into();
        vision.settings = settings.clone();
        vision.tools = vec![crate::mcp::types::native_html_preview_tool()];
        let mut text = test_run_config(&state, &text_server.base_url);
        text.conversation_id = "conv_multi".into();
        text.tool_conversation_id = "conv_multi".into();
        text.run_id = "text-arm".into();
        text.message_id = "text-answer".into();
        text.provider = text_provider;
        text.model = "text-model".into();
        text.settings = settings.clone();
        text.tools = vec![crate::mcp::types::native_html_preview_tool()];
        let vision_host = Arc::new(TestHost::default());
        let text_host = Arc::new(TestHost::default());
        let (vision_result, text_result) = tokio::join!(
            run_agent_loop(vision, &vision_host, &executor),
            run_agent_loop(text, &text_host, &executor),
        );
        let vision_result = vision_result.unwrap();
        let text_result = text_result.unwrap();
        assert_eq!(
            vision_result.tool_records[0].status,
            ToolCallStatus::Success
        );
        assert_eq!(text_result.tool_records[0].status, ToolCallStatus::Success);
        let has_image = |messages: &[Value]| {
            messages.iter().any(|message| {
                message["role"] == "user" && message["content"].to_string().contains("data:image/")
            })
        };
        assert!(
            has_image(&vision_result.api_messages),
            "saved_is_vision={saved_is_vision}"
        );
        assert!(
            !has_image(&text_result.api_messages),
            "saved_is_vision={saved_is_vision}"
        );
        assert!(text_result.api_messages.iter().any(|message| {
            message["role"] == "tool"
                && message["content"]
                    .as_str()
                    .is_some_and(|text| text.contains("auxiliary preview analysis"))
        }));
        let requests = aux_server.captured_bodies();
        assert_eq!(requests.len(), 1);
        assert!(requests[0].contains("data:image/"));
    }
}

/// Fallback B: streamed synthesis request fails (HTTP 400) after a successful
/// tool round; the tool records must survive with the bilingual fallback text.
#[tokio::test]
async fn tool_image_follow_up_recovery_keeps_question_and_language() {
    let server = MockModelServer::start(vec![
        MockResponse::Sse(planning_tool_call_sse_events()),
        MockResponse::Status(
            400,
            r#"{"error":"content moderation rejected tool output"}"#.into(),
        ),
        MockResponse::Sse(vec![
            r#"{"choices":[{"delta":{"content":"恢复回答"},"finish_reason":"stop"}]}"#.into(),
            "[DONE]".into(),
        ]),
    ]);
    let state = test_app_state();
    let mut config = test_run_config(&state, &server.base_url);
    // Real user messages can also have mixed text/image parts.
    config.runtime_messages[1] = serde_json::json!({"role":"user", "content":[
        {"type":"text", "text":"有GLM的官方群吗？"}
    ]});
    let executor = Arc::new(RecordingExecutor {
        image_after_read: true,
        ..Default::default()
    });
    let result = run_agent_loop(config, &Arc::new(TestHost::default()), &executor)
        .await
        .unwrap();
    assert_eq!(result.stream_outcome, "recovered");
    let bodies = server.captured_bodies();
    assert_eq!(bodies.len(), 3);
    let recovery: Value = serde_json::from_str(&bodies[2]).unwrap();
    assert!(
        recovery["messages"][1]["content"]
            .as_str()
            .unwrap()
            .contains("有GLM的官方群吗？"),
        "Recovery lost the actual question after a tool-generated image: {recovery}"
    );
    assert!(recovery["messages"][0]["content"]
        .as_str()
        .unwrap()
        .contains("zh-CN"));
}

#[tokio::test]
async fn run_loop_stream_synthesis_failure_preserves_tool_records_with_fallback() {
    let server = MockModelServer::start(vec![
        MockResponse::Sse(planning_tool_call_sse_events()),
        MockResponse::Status(400, r#"{"error":"mock synthesis failure"}"#.to_string()),
    ]);
    let state = test_app_state();
    let config = test_run_config(&state, &server.base_url);
    let host = Arc::new(TestHost::default());
    let executor = Arc::new(RecordingExecutor::default());

    let result = run_agent_loop(config, &host, &executor)
        .await
        .expect("synthesis failure after tool records must not bubble Err");

    // 框架恢复:合成被拒(400)后不再吐静态"失败"文案,而是用已收集的工具结果兜底。
    let card = result.degraded.as_ref().expect("terminal failure card");
    assert_eq!(card.kind, "invalid_request");
    let recovered = card.text.clone();
    assert!(!recovered.contains("result:read"));
    assert_eq!(result.stream_outcome, "recovered");
    assert_eq!(result.content, recovered);
    assert_eq!(result.tool_records.len(), 1);
    assert_eq!(result.tool_records[0].id, "call_read");
    assert!(matches!(
        result.tool_records[0].status,
        ToolCallStatus::Success
    ));

    // assistant tool_calls message + tool result + final recovered message.
    assert_eq!(result.api_messages.len(), 3);
    assert_eq!(
        result.api_messages[2]
            .get("content")
            .and_then(Value::as_str),
        Some(recovered.as_str())
    );

    assert!(!host
        .recorded_deltas()
        .iter()
        .any(|delta| delta.delta == recovered));

    // 错误卡片要拿到**供应商的原话**，而不是只有"模型调用失败"这句分类话术。
    let degraded = result
        .degraded
        .expect("degrade path must attach a card payload");
    assert_eq!(degraded.kind, "invalid_request");
    assert_eq!(
        degraded.detail.as_deref(),
        Some("400 Bad Request - mock synthesis failure (attempt 1/1)"),
        "raw provider error must survive into the card"
    );
}

/// Fallback C: streamed synthesis is cancelled after tool results exist; the run
/// returns Ok("cancelled") without a synthetic assistant response.
#[tokio::test]
async fn run_loop_stream_synthesis_cancelled_returns_cancelled_without_placeholder() {
    let cancel_flag = Arc::new(AtomicBool::new(false));
    let cancel_on_request = cancel_flag.clone();
    let server = MockModelServer::start(vec![
        MockResponse::Sse(planning_tool_call_sse_events()),
        MockResponse::ForRequest(Box::new(move |_| {
            cancel_on_request.store(true, Ordering::SeqCst);
            MockResponse::SseThenHang(Vec::new())
        })),
    ]);
    let state = test_app_state();
    let config = test_run_config(&state, &server.base_url);
    let host = Arc::new(TestHost::with_cancel_flag(cancel_flag));
    let executor = Arc::new(RecordingExecutor::default());

    let result = run_agent_loop(config, &host, &executor)
        .await
        .expect("cancelled synthesis with tool records must not bubble Err");

    assert_eq!(result.stream_outcome, "cancelled");
    assert!(result.content.is_empty());
    assert_eq!(result.tool_records.len(), 1);
    assert!(matches!(
        result.tool_records[0].status,
        ToolCallStatus::Success
    ));

    assert_eq!(
        result
            .api_messages
            .last()
            .and_then(|m| m.get("role"))
            .and_then(Value::as_str),
        Some("tool")
    );
    assert!(!result
        .segments
        .iter()
        .any(|segment| segment.text.as_deref() == Some("已停止生成。")));
}

/// Fallback C variant: synthesis streamed some text before cancellation; the
/// partial text must be kept.
#[tokio::test]
async fn run_loop_stream_synthesis_cancelled_keeps_partial_content() {
    let server = MockModelServer::start(vec![
        MockResponse::Sse(planning_tool_call_sse_events()),
        // Exercise the surviving no-tools fallback after provider capability rejection.
        MockResponse::Status(400, r#"{"error":"tools not supported"}"#.into()),
        MockResponse::SseThenHang(vec![
            r#"{"choices":[{"delta":{"content":"部分回答"}}]}"#.to_string()
        ]),
    ]);
    let state = test_app_state();
    let config = test_run_config(&state, &server.base_url);
    let host = Arc::new(TestHost::cancelling_on_first_text_delta());
    let executor = Arc::new(RecordingExecutor::default());

    let result = run_agent_loop(config, &host, &executor)
        .await
        .expect("cancelled synthesis with partial content must not bubble Err");

    assert_eq!(result.stream_outcome, "cancelled");
    assert_eq!(result.content, "部分回答");
    assert_eq!(result.tool_records.len(), 1);
    assert_eq!(
        result
            .api_messages
            .last()
            .and_then(|message| message.get("content"))
            .and_then(Value::as_str),
        Some("部分回答")
    );
}

/// Bug fix regression (Fix 2): cancellation observed at the loop top of a
/// later round (after an earlier tool round already completed) must end with
/// Ok(cancelled_result) carrying the tool records gathered so far — not a bare
/// Err("cancelled") that drops the whole turn. The host flips the cancel flag
/// from `persist_partial_assistant` (end of round 1), so round 2's loop-top
/// generation check fires while round 1's record is fully preserved.
#[tokio::test]
async fn run_loop_planning_top_cancelled_preserves_gathered_tool_records() {
    let server = MockModelServer::start(vec![
        // Round 1 planning: one read tool call. The tool executes, the round
        // completes, then persist flips cancel → round 2 loop-top cancels.
        MockResponse::Sse(planning_tool_call_sse_events()),
    ]);
    let state = test_app_state();
    let config = test_run_config(&state, &server.base_url);
    // Cancellation is observed at the next loop boundary.
    let host = Arc::new(TestHost::cancelling_on_persist());
    let executor = Arc::new(RecordingExecutor::default());

    let result = run_agent_loop(config, &host, &executor)
        .await
        .expect("loop-top cancellation must return Ok, not bubble Err");

    assert_eq!(result.stream_outcome, "cancelled");
    assert!(result.content.is_empty());
    // Round 1's tool record is preserved (the bug dropped it entirely).
    assert_eq!(result.tool_records.len(), 1);
    assert_eq!(result.tool_records[0].name, "read");
    assert!(matches!(
        result.tool_records[0].status,
        ToolCallStatus::Success
    ));
    // The tool actually executed in round 1 before cancellation.
    assert_eq!(
        executor.events(),
        vec!["start:read".to_string(), "finish:read".to_string()]
    );

    // Preserve tool history without inventing an assistant answer.
    assert!(!result.segments.iter().any(|segment| {
        segment.kind == ChatMessageSegmentKind::Text
            && segment.text.as_deref() == Some("已停止生成。")
    }));
}

/// Bug fix regression: a plain-text planning stream (no tool calls started)
/// cancelled after partial text must keep the generated text as an
/// Ok("cancelled") run result instead of bubbling Err and dropping the turn.
#[tokio::test]
async fn run_loop_stream_planning_cancelled_keeps_partial_text() {
    let server = MockModelServer::start(vec![MockResponse::SseThenHang(vec![
        r#"{"choices":[{"delta":{"content":"这是已经生成的部分回答内容"}}]}"#.to_string(),
    ])]);
    let state = test_app_state();
    let config = test_run_config(&state, &server.base_url);
    let host = Arc::new(TestHost::cancelling_on_first_text_delta());
    let executor = Arc::new(RecordingExecutor::default());

    let result = run_agent_loop(config, &host, &executor)
        .await
        .expect("cancelled plain-text planning with partial content must not bubble Err");

    assert_eq!(result.stream_outcome, "cancelled");
    assert_eq!(result.content, "这是已经生成的部分回答内容");
    assert!(result.tool_records.is_empty());
    assert!(
        executor.events().is_empty(),
        "no tools may execute in a cancelled plain-text turn"
    );

    assert!(result.segments.iter().any(|segment| {
        segment.kind == ChatMessageSegmentKind::Text
            && segment.phase == ChatMessageSegmentPhase::Plain
            && segment.text.as_deref() == Some("这是已经生成的部分回答内容")
    }));
}

/// Regression: a cancelled plain-text reply that streamed reasoning before the
/// answer must persist the reasoning segment ahead of the text segment, so the
/// reloaded timeline keeps "Thinking" above the answer instead of below it.
#[tokio::test]
async fn run_loop_stream_planning_cancelled_orders_reasoning_before_text() {
    let server = MockModelServer::start(vec![MockResponse::SseThenHang(vec![
            r#"{"choices":[{"delta":{"reasoning_content":"先构思一下整体结构","content":"这是已经生成的部分回答内容"}}]}"#.to_string(),
        ])]);
    let state = test_app_state();
    let config = test_run_config(&state, &server.base_url);
    let host = Arc::new(TestHost::cancelling_on_first_text_delta());
    let executor = Arc::new(RecordingExecutor::default());

    let result = run_agent_loop(config, &host, &executor)
        .await
        .expect("cancelled plain-text planning with reasoning must not bubble Err");

    assert_eq!(result.stream_outcome, "cancelled");

    let reasoning = result
        .segments
        .iter()
        .find(|segment| segment.kind == ChatMessageSegmentKind::Reasoning)
        .expect("a reasoning segment must be persisted");
    let text = result
        .segments
        .iter()
        .find(|segment| segment.kind == ChatMessageSegmentKind::Text)
        .expect("a text segment must be persisted");
    assert!(
            reasoning.order < text.order,
            "reasoning segment (order {}) must precede the text segment (order {}) so Thinking renders above the answer",
            reasoning.order,
            text.order,
        );
}

/// Bug fix regression (Fix 2): a plain-text stream cancelled before any text
/// or tool draft was generated must now end with Ok(cancelled_result) carrying
/// the accumulated history — not a bare Err("cancelled") that
/// skipped persistence. With no prior rounds there are no tool records to
/// preserve, but the turn is still persistable.
#[tokio::test]
async fn run_loop_stream_planning_cancelled_with_no_text_returns_cancelled() {
    let server = MockModelServer::start(vec![MockResponse::SseThenHang(Vec::new())]);
    let state = test_app_state();
    let config = test_run_config(&state, &server.base_url);
    let host = Arc::new(TestHost::cancelling_after(Duration::from_millis(20)));
    let executor = Arc::new(RecordingExecutor::default());

    let result = run_agent_loop(config, &host, &executor)
        .await
        .expect("cancelled stream with zero generated text must return Ok, not Err");

    assert_eq!(result.stream_outcome, "cancelled");
    assert!(result.content.is_empty());
    assert!(result.tool_records.is_empty());
}

/// Bug fix regression: when no tools are configured, the plain synthesis path
/// cancelled after partial text must also preserve the generated text.
#[tokio::test]
async fn run_loop_stream_plain_synthesis_cancelled_keeps_partial_text() {
    let server = MockModelServer::start(vec![MockResponse::SseThenHang(vec![
        r#"{"choices":[{"delta":{"content":"部分回答"}}]}"#.to_string(),
    ])]);
    let state = test_app_state();
    let mut config = test_run_config(&state, &server.base_url);
    config.tools = Vec::new();
    let host = Arc::new(TestHost::cancelling_on_first_text_delta());
    let executor = Arc::new(RecordingExecutor::default());

    let result = run_agent_loop(config, &host, &executor)
        .await
        .expect("cancelled plain synthesis with partial content must not bubble Err");

    assert_eq!(result.stream_outcome, "cancelled");
    assert_eq!(result.content, "部分回答");
    assert!(result.tool_records.is_empty());

    assert!(result.segments.iter().any(|segment| {
        segment.kind == ChatMessageSegmentKind::Text
            && segment.phase == ChatMessageSegmentPhase::Plain
            && segment.text.as_deref() == Some("部分回答")
    }));
}

/// Tool executor returning a huge text result, to push the loop over a tiny
/// context window and exercise in-loop compaction.
struct HugeResultExecutor {
    chars: usize,
}

impl ToolExecutor for HugeResultExecutor {
    fn call<'a>(
        &'a self,
        _progress: &'a crate::chat::agent::execute::ToolProgress,
        _ctx: &'a ToolExecutionContext<'a>,
        tool: &'a ChatToolDefinition,
        _arguments: Value,
    ) -> super::super::execute::ToolExecutorFuture<'a> {
        Box::pin(async move {
            crate::chat::tool_output::from_mcp(
                tool,
                crate::mcp::types::McpToolCallResult {
                    content: "A".repeat(self.chars),
                    is_error: false,
                    raw: Value::Null,
                    artifacts: Vec::new(),
                    structured_content: None,
                    follow_up_user_messages: Vec::new(),
                },
            )
        })
    }
}

/// In-loop compaction is L2-only (snip removed): an oversized EARLIER-round
/// tool output (outside the keep-recent tail) triggers a summary that replaces
/// the old segment in the send view, while THIS round's own tool result is
/// persisted raw in api_messages. The compacted full history is returned via
/// `compacted_history` so the cross-turn caller can adopt it (R3).
#[tokio::test]
async fn run_loop_l2_compacts_old_history_keeps_current_round_raw() {
    let server = MockModelServer::start(vec![
        // 1) L2 摘要请求（**流式 SSE**）——压缩摘要调用现在走流式路径。
        MockResponse::Sse(vec![
            long_summary_sse("SUMMARY_MARKER: 早前轮次摘要。"),
            "[DONE]".to_string(),
        ]),
        // 2) 压缩后的规划请求 → 发起一次 read 工具调用。
        MockResponse::Sse(planning_tool_call_sse_events()),
        // 3) 合成请求 → 最终回答。
        final_answer_sse("总结完成，工具输出已分析。"),
    ]);
    let state = test_app_state();
    let mut config = test_run_config(&state, &server.base_url);
    use_large_summary_model(&mut config);
    // Old history exceeds the proportional budget; the retained tail fits.
    config.provider.model_overrides.insert(
        "test-model".to_string(),
        crate::settings::ModelInfo {
            context_window: Some(17_000),
            ..Default::default()
        },
    );
    // 预填早前轮次历史：大段普通对话不受 tool-result microcompact 影响；超大 tool 输出
    // 仍保留，用来验证 L2 会替换旧段且不动本轮新工具结果。
    let large_non_tool = "D".repeat(80_000);
    config.runtime_messages.push(serde_json::json!({
        "role": "user", "content": large_non_tool
    }));
    let huge = "A".repeat(80_000);
    config.runtime_messages.push(serde_json::json!({
        "role": "assistant", "content": "", "tool_calls": [
            {"id": "old_call", "type": "function", "function": {"name": "read", "arguments": "{}"}}
        ]
    }));
    config.runtime_messages.push(serde_json::json!({
        "role": "tool", "tool_call_id": "old_call", "content": huge
    }));
    for i in 0..8 {
        config.runtime_messages.push(serde_json::json!({
            "role": if i % 2 == 0 { "user" } else { "assistant" },
            "content": format!("history {i}")
        }));
    }
    let host = Arc::new(TestHost::default());
    let executor = Arc::new(RecordingExecutor::default());

    let result = run_agent_loop(config, &host, &executor)
        .await
        .expect("compacted run completes");

    assert_eq!(result.stream_outcome, "completed");
    assert_eq!(result.content, "总结完成，工具输出已分析。");

    // 三次请求：L2 摘要 + 规划 + 合成。摘要后的请求不再携带旧原文。
    let bodies = server.captured_bodies();
    assert_eq!(bodies.len(), 3, "summary + planning + synthesis requests");
    assert!(bodies[0].contains("context summarization assistant"));
    for body in &bodies[1..] {
        assert!(
            !body.contains(&"A".repeat(1_000)),
            "post-compaction request must not carry the full old tool output"
        );
        assert!(
            !body.contains(&"D".repeat(1_000)),
            "post-compaction request must not carry the full old conversation"
        );
    }

    // 持久化：本轮 api_messages 不含摘要标记（摘要只作用于发送视图/工作副本）。
    assert!(result
        .api_messages
        .iter()
        .all(|message| !message.to_string().contains("SUMMARY_MARKER")));
    // 本轮工具结果原文留存（压缩只动旧段，不动当前轮）。
    let persisted_tool = result
        .api_messages
        .iter()
        .find(|message| message.get("role").and_then(Value::as_str) == Some("tool"))
        .expect("persisted tool message from this round");
    assert_eq!(persisted_tool["content"], "result:read");

    // R3：压缩发生 → 回传压缩后的完整历史，且末条为本轮最终 assistant 回答。
    let compacted = result
        .compacted_history
        .as_ref()
        .expect("compacted_history present when L2 ran");
    assert!(compacted
        .iter()
        .any(|m| m.to_string().contains("SUMMARY_MARKER")));
    assert!(!compacted
        .iter()
        .any(|m| m.to_string().contains(&"A".repeat(1_000))));
    assert!(!compacted
        .iter()
        .any(|m| m.to_string().contains(&"D".repeat(1_000))));
    let last = compacted.last().expect("non-empty compacted history");
    assert_eq!(last["role"], "assistant");
    assert_eq!(last["content"], "总结完成，工具输出已分析。");
}

/// Compacted replay must retain tool results without persisting runtime system prompts.
#[tokio::test]
async fn run_loop_compaction_snapshot_excludes_system_prompt() {
    let server = MockModelServer::start(vec![
        MockResponse::Sse(vec![
            long_summary_sse("SUMMARY_MARKER: 早前轮次摘要。"),
            "[DONE]".to_string(),
        ]),
        MockResponse::Sse(planning_tool_call_sse_events()),
        final_answer_sse("读取文件后的回答。"),
    ]);
    let state = test_app_state();
    let mut config = test_run_config(&state, &server.base_url);
    use_large_summary_model(&mut config);
    config.provider.model_overrides.insert(
        "test-model".to_string(),
        crate::settings::ModelInfo {
            context_window: Some(17_000),
            ..Default::default()
        },
    );
    config.runtime_messages = vec![
        serde_json::json!({ "role": "system", "content": "system prompt" }),
        serde_json::json!({ "role": "user", "content": "D".repeat(80_000), "_ui_message_id": "old_user" }),
        serde_json::json!({ "role": "assistant", "content": "older answer", "_ui_message_id": "older_reply" }),
        serde_json::json!({ "role": "user", "content": "follow-up", "_ui_message_id": "follow_up" }),
        serde_json::json!({ "role": "assistant", "content": "old answer", "_ui_message_id": "old_reply" }),
        serde_json::json!({ "role": "user", "content": "请读取文件", "_ui_message_id": "current_user" }),
    ];

    let result = run_agent_loop(
        config,
        &Arc::new(TestHost::default()),
        &Arc::new(RecordingExecutor::default()),
    )
    .await
    .expect("compacted run completes");
    assert_eq!(result.content, "读取文件后的回答。");

    let replay = result
        .compaction_summary
        .as_ref()
        .and_then(|summary| summary.replay.as_ref())
        .expect("auto compaction saves a replay snapshot");
    assert!(replay.messages.iter().all(|m| m["role"] != "system"));
    assert!(replay
        .messages
        .iter()
        .any(|m| m["role"] == "tool" && m["content"] == "result:read"));
    assert_eq!(
        replay.messages.last().unwrap()["content"],
        "读取文件后的回答。"
    );
}

/// 真实用量锚点：即便**字符估算**远低于压缩阈值，只要上一轮 provider 实报 usage（config
/// 锚点）超过预算，run 首次规划前就应触发压缩。构造 window=40k（预算 ~34976）、history
/// 字符估算 ~25k（< 预算，纯估算不会压），但 initial_anchor_total_tokens=40k（> 预算）→
/// 首个请求必须是摘要（"context summarization assistant"）。
#[tokio::test]
async fn run_loop_usage_anchor_triggers_compaction_when_estimate_below_budget() {
    let server = MockModelServer::start(vec![
        // 1) 因锚点触发的 L2 摘要请求（流式）。
        MockResponse::Sse(vec![
            long_summary_sse("SUMMARY_MARKER: 早前轮次摘要。"),
            "[DONE]".to_string(),
        ]),
        // 2) 压缩后的规划请求直接给最终答案（无工具）结束循环。
        final_answer_sse("已按锚点压缩后作答。"),
    ]);
    let state = test_app_state();
    let mut config = test_run_config(&state, &server.base_url);
    config.provider.model_overrides.insert(
        "test-model".to_string(),
        crate::settings::ModelInfo {
            context_window: Some(50_000),
            ..Default::default()
        },
    );
    // 5 条各 5000 token（20000 ASCII 字符）→ 估算 ~25000 < 预算 34976（纯估算不触发压缩），
    // 但 keep 20000 只护住尾部 4 条，留 1 条旧段可摘要。
    config.runtime_messages =
        vec![serde_json::json!({ "role": "system", "content": "system prompt" })];
    for i in 0..5 {
        config.runtime_messages.push(serde_json::json!({
            "role": if i % 2 == 0 { "user" } else { "assistant" },
            "content": "a".repeat(20_000),
        }));
    }
    // config 锚点：上一轮 provider 实报 prompt=40000（> 预算 34976）→ 触发压缩。
    config.initial_anchor_total_tokens = Some(40_000);
    config.initial_anchor_trailing_estimate = 0;
    let host = Arc::new(TestHost::default());
    let executor = Arc::new(RecordingExecutor::default());

    let result = run_agent_loop(config, &host, &executor)
        .await
        .expect("anchor-triggered compaction run completes");

    assert_eq!(result.content, "已按锚点压缩后作答。");
    let bodies = server.captured_bodies();
    assert!(
        bodies[0].contains("context summarization assistant"),
        "usage anchor over budget must trigger compaction as the first request"
    );
}

/// 对照组：同样的 ~25k 估算 history，但**没有** config 锚点 → 纯字符估算 < 预算 →
/// 首个请求应是普通规划（携带原始 history），而非摘要。证明锚点是触发压缩的必要条件。
#[tokio::test]
async fn run_loop_no_anchor_skips_compaction_when_estimate_below_budget() {
    let server = MockModelServer::start(vec![
        // 无压缩：首个请求即规划，直接给最终答案。
        final_answer_sse("无需压缩直接作答。"),
    ]);
    let state = test_app_state();
    let mut config = test_run_config(&state, &server.base_url);
    config.provider.model_overrides.insert(
        "test-model".to_string(),
        crate::settings::ModelInfo {
            context_window: Some(50_000),
            ..Default::default()
        },
    );
    config.runtime_messages =
        vec![serde_json::json!({ "role": "system", "content": "system prompt" })];
    for i in 0..5 {
        config.runtime_messages.push(serde_json::json!({
            "role": if i % 2 == 0 { "user" } else { "assistant" },
            "content": "a".repeat(20_000),
        }));
    }
    // 无锚点（默认 None）。
    let host = Arc::new(TestHost::default());
    let executor = Arc::new(RecordingExecutor::default());

    let result = run_agent_loop(config, &host, &executor)
        .await
        .expect("no-anchor run completes without compaction");

    assert_eq!(result.content, "无需压缩直接作答。");
    let bodies = server.captured_bodies();
    assert!(
        !bodies[0].contains("context summarization assistant"),
        "without an anchor, an under-budget estimate must NOT trigger compaction"
    );
}

/// Internal safety estimates must never be emitted as API reports.
#[tokio::test]
async fn run_loop_without_usage_does_not_publish_local_estimates() {
    let server = MockModelServer::start(vec![
        MockResponse::Sse(planning_tool_call_sse_events()),
        final_answer_sse("done"),
    ]);
    let state = test_app_state();
    let mut config = test_run_config(&state, &server.base_url);
    config.initial_anchor_total_tokens = Some(10);
    config.initial_anchor_trailing_estimate = 0;
    let host = Arc::new(TestHost::default());
    let result = run_agent_loop(config, &host, &Arc::new(RecordingExecutor::default()))
        .await
        .expect("run completes");
    assert!(host.recorded_context_ticks().is_empty());
    assert!(result.last_step_usage.is_none());
}

#[tokio::test]
async fn run_loop_reports_last_request_occupancy_and_weighted_cache_without_accumulating_occupancy()
{
    let server = MockModelServer::start(vec![
        // 第 1 轮：调一次工具。
        MockResponse::Sse(vec![
            r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call_1","type":"function","function":{"name":"read_file","arguments":"{\"path\":\"a.txt\"}"}}]},"finish_reason":"tool_calls"}]}"#.to_string(),
            r#"{"choices":[],"usage":{"prompt_tokens":30000,"completion_tokens":1000,"total_tokens":31000,"prompt_tokens_details":{"cached_tokens":27000}}}"#.into(),
            "[DONE]".to_string(),
        ]),
        // 第 2 轮：给最终答案收尾。
        MockResponse::Sse(vec![
            r#"{"choices":[{"delta":{"content":"读完了。"},"finish_reason":"stop"}]}"#.to_string(),
            r#"{"choices":[],"usage":{"prompt_tokens":29000,"completion_tokens":3000,"total_tokens":32000,"prompt_tokens_details":{"cached_tokens":26000}}}"#.into(),
            "[DONE]".to_string(),
        ]),
    ]);
    let state = test_app_state();
    let mut config = test_run_config(&state, &server.base_url);
    config.initial_cache_usage = Some((1000, 500));
    config.provider.model_overrides.insert(
        "test-model".to_string(),
        crate::settings::ModelInfo {
            context_window: Some(200_000),
            ..Default::default()
        },
    );
    config.tools = vec![native_read_file_tool()];
    config.runtime_messages = vec![
        serde_json::json!({ "role": "system", "content": "system prompt" }),
        serde_json::json!({ "role": "user", "content": "a".repeat(4_000) }),
    ];
    let host = Arc::new(TestHost::default());
    let executor = Arc::new(RecordingExecutor::default());

    let result = run_agent_loop(config, &host, &executor)
        .await
        .expect("run completes");
    assert_eq!(result.content, "读完了。");

    let mut ticks: Vec<_> = host
        .recorded_context_ticks()
        .into_iter()
        .map(|tick| tick.0)
        .collect();
    ticks.dedup();
    assert_eq!(ticks, vec![31000, 32000]);
    assert_eq!(
        host.cache_ticks.lock().last().copied(),
        Some((60000, 53500))
    );
    assert_eq!(result.last_step_usage.unwrap().input_tokens, Some(29000));
}

/// Crash-safety: after a tool round that returns `Continue` (more rounds
/// allowed), the loop must checkpoint a partial-assistant snapshot carrying
/// the round's tool work, so a mid-run crash before the final write keeps the
/// turn recoverable instead of discarding it.
#[tokio::test]
async fn run_loop_persists_partial_assistant_after_completed_tool_round() {
    let server = MockModelServer::start(vec![
        // Round 1 planning: one read tool call.
        // this round returns Continue, so the checkpoint fires.
        MockResponse::Sse(planning_tool_call_sse_events()),
        // Round 2 planning: a natural final answer (no tools) ends the loop.
        final_answer_sse("完成。"),
    ]);
    let state = test_app_state();
    let config = test_run_config(&state, &server.base_url);
    let host = Arc::new(TestHost::default());
    let executor = Arc::new(RecordingExecutor::default());

    let result = run_agent_loop(config, &host, &executor)
        .await
        .expect("multi-round run completes");

    // The checkpoint fired after round 1's completed tool round, snapshotting
    // the work done so far under the run's message id.
    let persists = host.recorded_persists();
    let snapshot = persists
        .iter()
        .find(|(_, tool_records_len, _, _)| *tool_records_len >= 1)
        .expect("a checkpoint snapshot includes the completed round's tool record");
    assert_eq!(snapshot.0, "message", "snapshot keyed by run message id");
    assert!(
        snapshot.1 >= 1,
        "snapshot carries the round's tool record(s)"
    );
    // The draft also carries the loop's accumulated provider messages
    // (assistant tool_call + tool result) so an `interrupted` draft stays
    // replayable on a later "continue" instead of losing all tool context.
    assert!(
        snapshot.3 >= 1,
        "snapshot carries accumulated api_messages for replay, not an empty Vec"
    );

    // The run still completed normally end-to-end.
    assert_eq!(result.stream_outcome, "completed");
    assert!(result.tool_records.iter().any(|r| r.id == "call_read"));
}

#[tokio::test]
async fn task_call_is_checkpointed_before_execution_without_an_unanswered_provider_call() {
    struct CheckpointExecutor {
        host: Arc<TestHost>,
        arguments: String,
    }
    impl ToolExecutor for CheckpointExecutor {
        fn call<'a>(
            &'a self,
            _progress: &'a crate::chat::agent::execute::ToolProgress,
            _ctx: &'a ToolExecutionContext<'a>,
            tool: &'a ChatToolDefinition,
            _arguments: Value,
        ) -> super::super::execute::ToolExecutorFuture<'a> {
            Box::pin(async move {
                if tool.name != "task" {
                    return crate::chat::tool_output::from_mcp(
                        tool,
                        crate::mcp::types::McpToolCallResult {
                            content: "Read result".into(),
                            ..Default::default()
                        },
                    );
                }
                let drafts = self.host.persisted_drafts.lock().unwrap();
                let (records, messages) =
                    drafts.last().expect("checkpoint precedes task execution");
                let task = records
                    .iter()
                    .find(|record| record.id == "call_task")
                    .unwrap();
                assert_eq!(task.name, "task");
                assert_eq!(task.source, "native");
                assert_eq!(task.status, ToolCallStatus::Pending);
                assert_eq!(task.arguments, self.arguments);
                assert!(
                    messages.len() >= 2,
                    "completed prior tool work remains replayable"
                );
                assert!(
                    !serde_json::to_string(messages)
                        .unwrap()
                        .contains("call_task"),
                    "the incomplete tool-call message must not enter replay"
                );
                crate::chat::tool_output::from_mcp(
                    tool,
                    crate::mcp::types::McpToolCallResult {
                        content: "Task result".into(),
                        ..Default::default()
                    },
                )
            })
        }
    }

    let arguments = serde_json::json!({
        "context":"shared", "tasks":[{"name":"Worker","task":"x".repeat(2048),"solutionSpace":"read only"}]
    }).to_string();
    let call = serde_json::json!({"choices":[{"delta":{"tool_calls":[
        {"index":0,"id":"call_task","function":{"name":"task","arguments":arguments}}
    ]}}]})
    .to_string();
    let server = MockModelServer::start(vec![
        MockResponse::Sse(planning_tool_call_sse_events()),
        MockResponse::Sse(vec![
            call,
            r#"{"choices":[{"delta":{},"finish_reason":"tool_calls"}]}"#.into(),
            "[DONE]".into(),
        ]),
        final_answer_sse("Finished"),
    ]);
    let state = test_app_state();
    let mut config = test_run_config(&state, &server.base_url);
    config.tools = vec![
        native_read_file_tool(),
        crate::chat::sub_agent::task::tool_definition(&[], &Settings::default()),
    ];
    let host = Arc::new(TestHost::default());
    let executor = Arc::new(CheckpointExecutor {
        host: host.clone(),
        arguments,
    });
    let result = run_agent_loop(config, &host, &executor)
        .await
        .expect("run completes");
    assert_eq!(result.stream_outcome, "completed");
}

/// 运行中「立刻引导」：轮首注入的用户插话必须①进下一次模型请求，②在时间线上留一张
/// `user_steer` 卡（否则用户说过的话在历史里查无此人），③随 api_messages 落盘让下一轮回放不丢。
#[tokio::test]
async fn run_loop_steering_injects_user_message_and_emits_card() {
    let server = MockModelServer::start(vec![
        // Round 1：一次 read 工具调用（跑完 → Continue，进第二轮）。
        MockResponse::Sse(planning_tool_call_sse_events()),
        // Round 2：终答。这一次的请求体里应当已经带上插话。
        final_answer_sse("改用 rg 重跑了。"),
    ]);
    let state = test_app_state();
    let config = test_run_config(&state, &server.base_url);
    let host = Arc::new(TestHost::with_steering("steer-1", "别用 grep，改用 rg"));
    let executor = Arc::new(RecordingExecutor::default());

    let result = run_agent_loop(config, &host, &executor)
        .await
        .expect("run with steering completes");

    // ① 第二轮的请求带上了插话（第一轮请求发出时信箱还没被取，所以只可能在第 2 次之后）。
    let bodies = server.captured_bodies();
    assert!(bodies.len() >= 2, "expected at least two provider requests");
    assert!(
        bodies[1].contains("改用 rg"),
        "the steered user message must reach the next model call: {}",
        bodies[1]
    );

    // ② 卡片：实时发过一条，且留在 run 结果里（→ 落盘到 assistant 消息的 tool_calls）。
    let steer_card = |records: &[ToolCallRecord]| {
        records.iter().any(|record| {
            record.name == crate::chat::agent_presentation::STEER_TOOL_NAME
                && record.source == "native"
                && record
                    .structured_content
                    .as_ref()
                    .and_then(|value| value.get("steer_id"))
                    .and_then(|value| value.as_str())
                    == Some("steer-1")
        })
    };
    assert!(
        steer_card(&host.recorded_tool_records()),
        "a user_steer card is emitted live"
    );
    assert!(
        steer_card(&result.tool_records),
        "the user_steer card is part of the run result (persisted with the message)"
    );

    // 卡片有对应的 Tool 段，否则时间线上没有它的位置（只会挂到 orphan 兜底区）。
    let card_id = result
        .tool_records
        .iter()
        .find(|record| record.name == crate::chat::agent_presentation::STEER_TOOL_NAME)
        .map(|record| record.id.clone())
        .expect("steer record present");
    assert!(
        result
            .segments
            .iter()
            .any(|segment| segment.tool_call_id.as_deref() == Some(card_id.as_str())),
        "the steer card owns a timeline segment"
    );

    // ③ 落盘的 api_messages 里有这条 user 消息，下一轮回放才不丢。
    assert!(
        result.api_messages.iter().any(|message| {
            message.get("role").and_then(|role| role.as_str()) == Some("user")
                && message
                    .get("content")
                    .and_then(|content| content.as_str())
                    .map(|content| content.contains("改用 rg"))
                    .unwrap_or(false)
        }),
        "the steered message is stored for replay: {:?}",
        result.api_messages
    );

    assert_eq!(result.stream_outcome, "completed");
}

/// one-at-a-time（对齐 pi PendingMessageQueue 默认模式）：同一批到达的两条插话不一次
/// 灌进同一轮——每个轮次边界只注入一条，剩余的下一个边界送达。
#[tokio::test]
async fn run_loop_steering_delivers_one_message_per_round() {
    let server = MockModelServer::start(vec![
        // Round 1：工具调用（此前注入了第 1 条插话）。
        MockResponse::Sse(planning_tool_call_sse_events()),
        // Round 2：终答（此前注入了第 2 条插话）。
        final_answer_sse("两条都照办。"),
    ]);
    let state = test_app_state();
    let config = test_run_config(&state, &server.base_url);
    let host = Arc::new(TestHost::with_steering_batches(vec![vec![
        SteeringMessage::new("steer-a".into(), "第一条：先跑测试").expect("non-blank"),
        SteeringMessage::new("steer-b".into(), "第二条：再改文档").expect("non-blank"),
    ]]));
    let executor = Arc::new(RecordingExecutor::default());

    let result = run_agent_loop(config, &host, &executor)
        .await
        .expect("run with queued steering completes");

    let bodies = server.captured_bodies();
    assert_eq!(bodies.len(), 2);
    // 第一轮只带第一条；第二条要等下一个轮次边界。
    assert!(bodies[0].contains("先跑测试"), "round 1 carries message #1");
    assert!(
        !bodies[0].contains("再改文档"),
        "message #2 must NOT be flushed into the same round: {}",
        bodies[0]
    );
    assert!(bodies[1].contains("再改文档"), "round 2 carries message #2");
    // 两条各有自己的卡。
    let steer_ids: Vec<_> = result
        .tool_records
        .iter()
        .filter(|record| record.name == crate::chat::agent_presentation::STEER_TOOL_NAME)
        .filter_map(|record| {
            record
                .structured_content
                .as_ref()
                .and_then(|value| value.get("steer_id"))
                .and_then(|value| value.as_str())
                .map(str::to_string)
        })
        .collect();
    assert_eq!(steer_ids, vec!["steer-a", "steer-b"]);
    assert_eq!(result.stream_outcome, "completed");
}

/// pi 外层 while 的 followUp 语义：模型给出终答时信箱里还有插话 ⇒ 终答落成中间
/// assistant 消息、run 继续跑下一轮送达插话，而不是收束后靠前端把话重发成新消息。
#[tokio::test]
async fn run_loop_final_answer_with_pending_steering_continues() {
    let host = Arc::new(TestHost::default());
    let host_during_request = host.clone();
    let server = MockModelServer::start(vec![
        MockResponse::ForRequest(Box::new(move |body| {
            assert!(!body.contains("README"));
            host_during_request
                .steering
                .lock()
                .unwrap()
                .push_back(vec![SteeringMessage::new(
                    "steer-late".into(),
                    "顺便把 README 也更新",
                )
                .expect("non-blank")]);
            final_answer_sse("先答一版。")
        })),
        // Round 2：带着插话续答。
        final_answer_sse("补充完毕。"),
    ]);
    let state = test_app_state();
    let config = test_run_config(&state, &server.base_url);
    let executor = Arc::new(RecordingExecutor::default());

    let result = run_agent_loop(config, &host, &executor)
        .await
        .expect("run continues past the pending-steering final answer");

    let bodies = server.captured_bodies();
    assert_eq!(bodies.len(), 2, "final answer + one continuation round");
    // 续答请求带着：被吸收成中间消息的第一版终答 + 插话。
    assert!(
        bodies[1].contains("先答一版"),
        "absorbed assistant answer replays"
    );
    assert!(
        bodies[1].contains("README"),
        "the late steering message reaches the model"
    );
    // run 的最终正文是第二版；第一版存在于段与 api_messages 里（时间线完整）。
    assert_eq!(result.content, "补充完毕。");
    assert!(result.api_messages.iter().any(|message| {
        message.get("role").and_then(|role| role.as_str()) == Some("assistant")
            && message
                .get("content")
                .and_then(|content| content.as_str())
                .map(|content| content.contains("先答一版"))
                .unwrap_or(false)
    }));
    assert!(result.api_messages.iter().any(|message| {
        message.get("role").and_then(|role| role.as_str()) == Some("user")
            && message
                .get("content")
                .and_then(|content| content.as_str())
                .map(|content| content.contains("README"))
                .unwrap_or(false)
    }));
    // 插话卡照常出。
    assert!(result
        .tool_records
        .iter()
        .any(|record| record.name == crate::chat::agent_presentation::STEER_TOOL_NAME));
    assert_eq!(result.stream_outcome, "completed");
}

#[tokio::test]
async fn run_loop_final_injections_continue_and_preserve_delivery_ownership() {
    let server = MockModelServer::start(vec![
        MockResponse::Sse(planning_tool_call_sse_events()),
        MockResponse::Sse(vec![
            serde_json::json!({"choices":[{"delta":{"content":"intermediate answer"},"finish_reason":"stop"}]})
                .to_string(),
            "[DONE]".into(),
        ]),
        MockResponse::Sse(vec![
            serde_json::json!({"choices":[{"delta":{"content":"another candidate"},"finish_reason":"stop"}]}).to_string(),
            "[DONE]".into(),
        ]),
        final_answer_sse("final answer"),
    ]);
    let ordinary = serde_json::json!({"role":"user", "content":"new checkpoint input"});
    let persisted = serde_json::json!({
        "role":"user", "content":"already saved child result", "subagent_parent_persisted":true,
    });
    let tail = serde_json::json!({"role":"user", "content":"tail checkpoint input"});
    let host = Arc::new(TestHost {
        finishing_inputs: Mutex::new(
            vec![
                vec![ordinary.clone(), persisted.clone()],
                vec![tail.clone()],
            ]
            .into(),
        ),
        ..TestHost::default()
    });
    let state = test_app_state();
    let config = test_run_config(&state, &server.base_url);
    let executor = Arc::new(RecordingExecutor::default());

    let result = run_agent_loop(config, &host, &executor).await.unwrap();

    assert_eq!(result.content, "final answer");
    assert_eq!(result.stream_outcome, "completed");
    assert_eq!(executor.events(), vec!["start:read", "finish:read"]);
    assert_eq!(
        result
            .tool_records
            .iter()
            .filter(|record| record.id == "call_read")
            .count(),
        1
    );
    assert_eq!(host.recorded_persists().len(), 1);
    let bodies = server.captured_bodies();
    assert_eq!(bodies.len(), 4);
    let continued: Value = serde_json::from_str(&bodies[2]).unwrap();
    let messages = continued["messages"].as_array().unwrap();
    let contents: Vec<_> = messages
        .iter()
        .filter_map(|message| message["content"].as_str())
        .collect();
    let expected = [
        "intermediate answer",
        "new checkpoint input",
        "already saved child result",
    ];
    let mut positions = Vec::new();
    for content in expected {
        assert_eq!(contents.iter().filter(|text| **text == content).count(), 1);
        positions.push(contents.iter().position(|text| *text == content).unwrap());
    }
    assert!(positions.windows(2).all(|pair| pair[0] < pair[1]));
    assert!(!contents.contains(&"tail checkpoint input"));
    assert!(bodies[3].contains("tail checkpoint input"));
    for content in [
        "intermediate answer",
        "another candidate",
        "final answer",
        "new checkpoint input",
        "tail checkpoint input",
    ] {
        assert_eq!(
            result
                .api_messages
                .iter()
                .filter(|message| message["content"] == content)
                .count(),
            1
        );
    }
    assert!(!result
        .api_messages
        .iter()
        .any(|message| message["content"] == persisted["content"]));
    assert_eq!(result.api_messages[result.api_messages.len() - 2], tail);
    assert_eq!(
        result.api_messages.last().unwrap()["content"],
        "final answer"
    );
    let streamed: String = host
        .recorded_deltas()
        .iter()
        .map(|delta| delta.delta.as_str())
        .collect();
    assert_eq!(streamed, "intermediate answeranother candidatefinal answer");
}

#[tokio::test]
async fn recovery_followed_by_success_drops_stale_degraded_card() {
    let server = MockModelServer::start(vec![
        MockResponse::Sse(planning_tool_call_sse_events()),
        MockResponse::Status(400, r#"{"error":"temporary failure"}"#.into()),
        final_answer_sse("final answer"),
    ]);
    let state = test_app_state();
    let config = test_run_config(&state, &server.base_url);
    let host = Arc::new(TestHost::with_follow_up_batches(vec![vec![
        SteeringMessage::new("continue".into(), "Continue working").unwrap(),
    ]]));
    let executor = Arc::new(RecordingExecutor::default());
    let result = run_agent_loop(config, &host, &executor).await.unwrap();
    assert_eq!(result.stream_outcome, "completed");
    assert_eq!(result.content, "final answer");
    assert!(result.degraded.is_none());
    assert_eq!(server.captured_bodies().len(), 3);
    let recovery_note = result
        .api_messages
        .iter()
        .filter(|message| message["role"] == "assistant")
        .filter_map(crate::chat::model::openai_message_text_content)
        .find(|text| text.contains("请求被拒绝"))
        .expect("recovery reason is available to the next model step");
    assert!(!recovery_note.contains("result:read"));
    assert!(!result
        .segments
        .iter()
        .any(|segment| segment.text.as_deref() == Some(recovery_note.as_str())));
    assert!(!host
        .recorded_deltas()
        .iter()
        .any(|delta| delta.delta == recovery_note));
    assert!(result.tool_records.iter().any(|r| r.id == "call_read"));
}

#[tokio::test]
async fn run_loop_empty_planning_response_fails_without_executing_tools() {
    let server = MockModelServer::start(vec![final_answer_sse(""), final_answer_sse("")]);
    let state = test_app_state();
    let config = test_run_config(&state, &server.base_url);
    let host = Arc::new(TestHost::default());
    let executor = Arc::new(RecordingExecutor::default());

    let error = run_agent_loop(config, &host, &executor).await.unwrap_err();

    assert!(error.contains("empty assistant response"));
    assert_eq!(server.captured_bodies().len(), 2);
    assert!(executor.events().is_empty());
    assert!(host.recorded_persists().is_empty());
}

#[tokio::test]
async fn run_loop_thought_only_empty_planning_recovers_via_tool_free_synthesis() {
    let thought_only_empty = || {
        MockResponse::Sse(vec![
            serde_json::json!({
                "choices": [{"delta": {}, "finish_reason": "stop"}],
                "usage": {"prompt_tokens": 135, "completion_tokens": 155, "total_tokens": 290}
            })
            .to_string(),
            "[DONE]".into(),
        ])
    };
    let server = MockModelServer::start(vec![
        MockResponse::Sse(planning_tool_call_sse_events()),
        thought_only_empty(),
        thought_only_empty(),
        final_answer_sse("基于已读取的文件内容，入口结构正常。"),
    ]);
    let state = test_app_state();
    let config = test_run_config(&state, &server.base_url);
    let host = Arc::new(TestHost::default());
    let executor = Arc::new(RecordingExecutor::default());

    let result = run_agent_loop(config, &host, &executor).await.expect(
        "thought-only empty planning after tool calls should recover via tool-free synthesis",
    );

    assert_eq!(result.content, "基于已读取的文件内容，入口结构正常。");
    assert!(
        result.degraded.is_none(),
        "successful tool-free synthesis recovery must not show an empty_response error card"
    );
    assert_eq!(result.tool_records.len(), 1);
    let bodies = server.captured_bodies();
    assert_eq!(bodies.len(), 4);
    let synthesis_body: Value = serde_json::from_str(&bodies[3]).unwrap();
    assert_eq!(synthesis_body["tool_choice"], "none");
    assert!(synthesis_body.get("tools").is_none());
}

/// 内置循环的原生 follow-up：终答时信箱有下一轮消息 ⇒ 吸收终答、注入 `user_follow_up`
/// 卡、同一 run 续跑。不是 `user_steer`（那会在轮首打断工具循环）。
#[tokio::test]
async fn run_loop_final_answer_with_pending_follow_up_continues() {
    let server = MockModelServer::start(vec![
        final_answer_sse("先答一版。"),
        final_answer_sse("补充完毕。"),
    ]);
    let state = test_app_state();
    let config = test_run_config(&state, &server.base_url);
    let host = Arc::new(TestHost::with_follow_up_batches(vec![vec![
        SteeringMessage::new("follow-late".into(), "顺便把 README 也更新").expect("non-blank"),
    ]]));
    let executor = Arc::new(RecordingExecutor::default());

    let result = run_agent_loop(config, &host, &executor)
        .await
        .expect("run continues past the pending follow-up final answer");

    let bodies = server.captured_bodies();
    assert_eq!(bodies.len(), 2, "final answer + one continuation round");
    assert!(
        bodies[1].contains("先答一版"),
        "absorbed assistant answer replays"
    );
    assert!(
        bodies[1].contains("README"),
        "the follow-up message reaches the model"
    );
    assert_eq!(result.content, "补充完毕。");
    assert!(result
        .tool_records
        .iter()
        .any(|record| record.name == crate::chat::agent_presentation::FOLLOW_UP_TOOL_NAME));
    assert!(result
        .tool_records
        .iter()
        .all(|record| record.name != crate::chat::agent_presentation::STEER_TOOL_NAME));
    assert_eq!(result.stream_outcome, "completed");
}

/// follow-up 不能在工具循环的轮首注入：工具轮的请求里没有它，终答之后才进下一轮。
#[tokio::test]
async fn run_loop_follow_up_waits_until_final_answer() {
    let server = MockModelServer::start(vec![
        MockResponse::Sse(planning_tool_call_sse_events()),
        final_answer_sse("文件看过了。"),
        final_answer_sse("README 也改了。"),
    ]);
    let state = test_app_state();
    let config = test_run_config(&state, &server.base_url);
    let host = Arc::new(TestHost::with_follow_up_batches(vec![vec![
        SteeringMessage::new("follow-after-tools".into(), "再改 README").expect("non-blank"),
    ]]));
    let executor = Arc::new(RecordingExecutor::default());

    let result = run_agent_loop(config, &host, &executor)
        .await
        .expect("follow-up after tools completes");

    let bodies = server.captured_bodies();
    assert_eq!(
        bodies.len(),
        3,
        "tool round + final answer + follow-up round"
    );
    assert!(
        !bodies[0].contains("README"),
        "follow-up must not enter the tool-call round: {}",
        bodies[0]
    );
    assert!(
        !bodies[1].contains("README"),
        "follow-up must not enter the pre-final tool-result round: {}",
        bodies[1]
    );
    assert!(
        bodies[2].contains("README"),
        "follow-up reaches the continuation round"
    );
    assert!(result
        .tool_records
        .iter()
        .any(|record| record.name == crate::chat::agent_presentation::FOLLOW_UP_TOOL_NAME));
    assert_eq!(result.stream_outcome, "completed");
}

#[tokio::test]
async fn run_loop_dsml_calls_keep_ids_and_reject_truncated_batches() {
    for finish in ["stop", "length"] {
        let text = concat!(
            "Reading the file.\n",
            "<|DSML|tool_calls><|DSML|invoke name=\"read\">",
            "<|DSML|parameter name=\"path\" string=\"true\">fixture.txt</|DSML|parameter>",
            "</|DSML|invoke></|DSML|tool_calls>",
        );
        let server = MockModelServer::start(vec![
            MockResponse::Sse(vec![
                serde_json::json!({"choices":[{"delta":{"content":text}}]}).to_string(),
                serde_json::json!({
                    "choices":[{"delta":{},"finish_reason":finish}],
                    "usage":{"prompt_tokens":10,"completion_tokens":3,"total_tokens":13},
                })
                .to_string(),
                "[DONE]".into(),
            ]),
            final_answer_sse("finished"),
        ]);
        let state = test_app_state();
        let config = test_run_config(&state, &server.base_url);
        let host = Arc::new(TestHost::default());
        let executor = Arc::new(RecordingExecutor::default());

        let result = run_agent_loop(config, &host, &executor).await.unwrap();

        assert_eq!(result.content, "finished");
        let bodies = server.captured_bodies();
        assert_eq!(bodies.len(), 2);
        let next: Value = serde_json::from_str(&bodies[1]).unwrap();
        let messages = next["messages"].as_array().unwrap();
        let assistant = messages
            .iter()
            .find(|message| message["tool_calls"].is_array())
            .unwrap();
        let calls = assistant["tool_calls"].as_array().unwrap();
        assert_eq!(calls.len(), 1);
        let id = calls[0]["id"].as_str().unwrap();
        assert!(!id.is_empty());
        assert_eq!(calls[0]["function"]["name"], "read");
        assert_eq!(
            messages
                .iter()
                .filter(|message| message["tool_call_id"] == id)
                .count(),
            1
        );
        assert_eq!(
            result
                .tool_records
                .iter()
                .filter(|record| record.id == id)
                .count(),
            1
        );
        assert!(!assistant["content"]
            .as_str()
            .unwrap_or_default()
            .contains("DSML"));
        assert_eq!(assistant["content"], "Reading the file.");
        if finish == "length" {
            assert!(executor.events().is_empty());
            assert!(result
                .tool_records
                .iter()
                .any(|record| record.id == id && matches!(record.status, ToolCallStatus::Error)));
        } else {
            assert_eq!(executor.events(), vec!["start:read", "finish:read"]);
        }
    }
}

/// 对齐 pi failToolCallsFromTruncatedMessage：finish_reason=="length" 时整批工具调用作废
/// ——salvage 收尾可能产出「JSON 合法但语义残缺」的参数，一个都不执行，让模型重发。
#[tokio::test]
async fn run_loop_length_truncated_tool_calls_fail_whole_batch() {
    let server = MockModelServer::start(vec![
        // Round 1：两个 read 调用（参数 JSON 完整可解析），但 finish_reason=length。
        MockResponse::Sse(vec![
            r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call_a","function":{"name":"read","arguments":"{\"path\":\"/tmp/a.txt\"}"}},{"index":1,"id":"call_b","function":{"name":"read","arguments":"{\"path\":\"/tmp/b.txt\"}"}}]}}]}"#
                .to_string(),
            r#"{"choices":[{"delta":{},"finish_reason":"length"}]}"#.to_string(),
            "[DONE]".to_string(),
        ]),
        // Round 2：模型收到整批错误后正常收尾。
        final_answer_sse("重发完成。"),
    ]);
    let state = test_app_state();
    let config = test_run_config(&state, &server.base_url);
    let host = Arc::new(TestHost::default());
    let executor = Arc::new(RecordingExecutor::default());

    let result = run_agent_loop(config, &host, &executor)
        .await
        .expect("run recovers after the truncated batch");

    // 一个工具都没真正执行（参数可解析也不行——可能是被截断的半成品）。
    assert!(
        executor.events().is_empty(),
        "no tool may execute from a length-truncated message: {:?}",
        executor.events()
    );
    // 两个调用都留了错误记录，注明截断原因。
    let truncated_records: Vec<_> = result
        .tool_records
        .iter()
        .filter(|record| {
            matches!(record.status, ToolCallStatus::Error)
                && record
                    .error
                    .as_deref()
                    .is_some_and(|error| error.contains("finish_reason=length"))
        })
        .collect();
    assert_eq!(truncated_records.len(), 2, "{:?}", result.tool_records);
    // 两个 tool_call_id 在下一轮请求里都有应答（缺一条严格 provider 会 400）。
    let bodies = server.captured_bodies();
    assert!(bodies.len() >= 2);
    assert!(bodies[1].contains("call_a") && bodies[1].contains("call_b"));
    assert!(bodies[1].contains("may be truncated"));
    assert_eq!(result.content, "重发完成。");
    assert_eq!(result.stream_outcome, "completed");
}

/// Layer2 compaction: when the history is over budget, a summary request fires
/// first and the next provider request carries the summary instead of the old
/// history; the summary itself stays out of persisted api_messages, and the
/// compacted full history is returned via `compacted_history` (R3).
#[tokio::test]
async fn run_loop_rejects_compaction_when_retained_images_exceed_request_budget() {
    let server = MockModelServer::start(vec![
        MockResponse::Sse(vec![long_summary_sse("SUMMARY_MARKER"), "[DONE]".into()]),
        final_answer_sse("继续处理保留图片。"),
    ]);
    let state = test_app_state();
    let mut config = test_run_config(&state, &server.base_url);
    use_large_summary_model(&mut config);
    config.provider.model_overrides.insert(
        "test-model".into(),
        crate::settings::ModelInfo {
            context_window: Some(8_000),
            ..Default::default()
        },
    );
    config
        .runtime_messages
        .push(serde_json::json!({"role":"user","content":"OLD_HISTORY".repeat(8_000)}));
    for index in 0..8 {
        config.runtime_messages.push(serde_json::json!({
            "role": if index % 2 == 0 { "assistant" } else { "user" },
            "content": format!("recent history {index}")
        }));
    }
    // Each low-detail image costs 85 tokens on this OpenAI tile model: the
    // immutable latest group alone exceeds its 8k window, even after a summary.
    let images: Vec<Value> = (0..100).map(|index| serde_json::json!({
        "type":"image_url", "image_url":{"url":format!("https://example.org/image-{index}.png"),"detail":"low"}
    })).collect();
    config
        .runtime_messages
        .push(serde_json::json!({"role":"user","content":images}));
    let host = Arc::new(TestHost::default());
    let result = run_agent_loop(config, &host, &Arc::new(RecordingExecutor::default()))
        .await
        .unwrap();
    assert!(
        result.compacted_history.is_none(),
        "over-budget retained images must not be recorded as a successful compaction"
    );
    assert_eq!(
        *host.compaction_phases.lock().unwrap(),
        vec!["started", "failed"]
    );
    let bodies = server.captured_bodies();
    assert_eq!(
        bodies.len(),
        1,
        "unsafe original history must not reach planning"
    );
    assert!(bodies[0].contains("context summarization assistant"));
    assert!(result.compaction_summary.is_none());
    assert_eq!(result.stream_outcome, "compaction_blocked");
}

#[tokio::test]
async fn run_loop_layer2_replaces_old_history_with_summary() {
    let server = MockModelServer::start(vec![
        // 1) Layer2 摘要请求（**流式 SSE**）——压缩摘要调用现在走流式路径。
        MockResponse::Sse(vec![
            long_summary_sse("SUMMARY_MARKER: 早前轮次已读取大文件。"),
            "[DONE]".to_string(),
        ]),
        // 2) 压缩后的规划请求 → 直接给出最终回答（无工具调用）。
        final_answer_sse("基于摘要继续完成任务。"),
    ]);
    let state = test_app_state();
    let mut config = test_run_config(&state, &server.base_url);
    use_large_summary_model(&mut config);
    // Original history exceeds the budget; the summary and recent groups fit.
    config.provider.model_overrides.insert(
        "test-model".to_string(),
        crate::settings::ModelInfo {
            context_window: Some(17_000),
            ..Default::default()
        },
    );
    let large_non_tool = "E".repeat(80_000);
    config.runtime_messages.push(serde_json::json!({
        "role": "user", "content": large_non_tool
    }));
    let huge = "B".repeat(80_000);
    config.runtime_messages.push(serde_json::json!({
        "role": "assistant", "content": "",
        "tool_calls": [{"id": "old_call", "type": "function",
            "function": {"name": "read_file", "arguments": "{}"}}]
    }));
    config.runtime_messages.push(serde_json::json!({
        "role": "tool", "tool_call_id": "old_call", "content": huge
    }));
    for i in 0..8 {
        config.runtime_messages.push(serde_json::json!({
            "role": if i % 2 == 0 { "user" } else { "assistant" },
            "content": format!("recent history {i}")
        }));
    }
    let host = Arc::new(TestHost::default());
    let executor = Arc::new(RecordingExecutor::default());

    let result = run_agent_loop(config, &host, &executor)
        .await
        .expect("layer2-compacted run completes");
    assert_eq!(result.stream_outcome, "completed");
    assert_eq!(result.content, "基于摘要继续完成任务。");

    let bodies = server.captured_bodies();
    assert_eq!(bodies.len(), 2, "summary request + planning request");
    // 摘要请求带着 Claude Code 结构化 prompt 与旧段样本。
    assert!(bodies[0].contains("context summarization assistant"));
    // L2 摘要调用现在走**流式**路径——摘要请求体携带 `"stream":true`（这是它能在仅支持
    // 流式的 provider 上成功摘要的关键：mock 摘要响应以 SSE 提供而非非流式 JSON）。
    assert!(
        bodies[0].contains("\"stream\":true"),
        "compaction summary call must use the streaming path"
    );
    // 压缩后的规划请求：携带摘要，不再携带旧原文，保留最近历史。
    assert!(bodies[1].contains("SUMMARY_MARKER"));
    assert!(!bodies[1].contains(&"B".repeat(1_000)));
    assert!(!bodies[1].contains(&"E".repeat(1_000)));
    assert!(bodies[1].contains("recent history 7"));
    // 摘要只存在于发送视图/工作副本，不进持久化 api_messages。
    assert!(result
        .api_messages
        .iter()
        .all(|message| !message.to_string().contains("SUMMARY_MARKER")));
    // R3：压缩发生 → compacted_history 携带摘要、剔除旧原文。
    let compacted = result
        .compacted_history
        .as_ref()
        .expect("compacted_history present when L2 ran");
    assert!(compacted
        .iter()
        .any(|m| m.to_string().contains("SUMMARY_MARKER")));
    assert!(!compacted
        .iter()
        .any(|m| m.to_string().contains(&"B".repeat(1_000))));
    assert!(!compacted
        .iter()
        .any(|m| m.to_string().contains(&"E".repeat(1_000))));
}

/// Streaming-only provider: the compaction summary call MUST stream. This is the
/// "real path" L2 test the prior mock tests lacked — the user's provider (xb1520.com
/// `gpt-5.3-codex-spark`, openai_responses) only reliably serves STREAMING, so the
/// lone non-stream summary call failed and compaction could never compress on it.
///
/// We model a streaming-only provider by serving the summary as an SSE stream while
/// FAILING any non-stream call shape: the summary mock is the FIRST request; if the
/// agent issued a non-stream `generate` for it, the captured body would lack
/// `"stream":true`. We assert the summary request streamed AND that compaction
/// SUCCEEDED (old history replaced by the summary, `compacted_history` produced).
#[tokio::test]
async fn run_loop_compaction_summary_streams_on_streaming_only_provider() {
    let server = MockModelServer::start(vec![
        // 1) 摘要请求：仅以 SSE 提供（模拟仅支持流式的 provider）。
        MockResponse::Sse(vec![
            long_summary_sse_tagged("SUMMARY_MARKER: streamed summary. "),
            "[DONE]".to_string(),
        ]),
        // 2) 压缩后的规划请求 → 直接给出最终回答（无工具调用）。
        final_answer_sse("流式摘要后继续完成任务。"),
    ]);
    let state = test_app_state();
    let mut config = test_run_config(&state, &server.base_url);
    use_large_summary_model(&mut config);
    config.provider.model_overrides.insert(
        "test-model".to_string(),
        crate::settings::ModelInfo {
            context_window: Some(17_000),
            ..Default::default()
        },
    );
    let large_non_tool = "F".repeat(80_000);
    config.runtime_messages.push(serde_json::json!({
        "role": "user", "content": large_non_tool
    }));
    let huge = "C".repeat(80_000);
    config.runtime_messages.push(serde_json::json!({
        "role": "assistant", "content": "",
        "tool_calls": [{"id": "old_call", "type": "function",
            "function": {"name": "read_file", "arguments": "{}"}}]
    }));
    config.runtime_messages.push(serde_json::json!({
        "role": "tool", "tool_call_id": "old_call", "content": huge
    }));
    for i in 0..8 {
        config.runtime_messages.push(serde_json::json!({
            "role": if i % 2 == 0 { "user" } else { "assistant" },
            "content": format!("recent history {i}")
        }));
    }
    let host = Arc::new(TestHost::default());
    let executor = Arc::new(RecordingExecutor::default());

    let result = run_agent_loop(config, &host, &executor)
        .await
        .expect("streaming-only compacted run completes");
    assert_eq!(result.stream_outcome, "completed");
    assert_eq!(result.content, "流式摘要后继续完成任务。");

    let bodies = server.captured_bodies();
    assert_eq!(
        bodies.len(),
        2,
        "streamed summary request + planning request"
    );
    // 关键：摘要请求走流式（仅流式 provider 上能成功的根本原因）。
    assert!(
        bodies[0].contains("context summarization assistant"),
        "first request is the summary call"
    );
    assert!(
        bodies[0].contains("\"stream\":true"),
        "summary call must stream on a streaming-only provider"
    );
    // 压缩成功：旧原文被摘要取代，compacted_history 产出。
    assert!(bodies[1].contains("SUMMARY_MARKER"));
    assert!(!bodies[1].contains(&"C".repeat(1_000)));
    assert!(!bodies[1].contains(&"F".repeat(1_000)));
    let compacted = result
        .compacted_history
        .as_ref()
        .expect("compacted_history present when streamed L2 compaction succeeds");
    assert!(compacted
        .iter()
        .any(|m| m.to_string().contains("SUMMARY_MARKER")));
    assert!(!compacted
        .iter()
        .any(|m| m.to_string().contains(&"C".repeat(1_000))));
    assert!(!compacted
        .iter()
        .any(|m| m.to_string().contains(&"F".repeat(1_000))));
}

fn summary_auth_failure() -> MockResponse {
    MockResponse::Status(
        401,
        r#"{"error":{"message":"summary provider authentication failed"}}"#.to_string(),
    )
}

fn final_answer_sse(text: &str) -> MockResponse {
    MockResponse::Sse(vec![
        serde_json::json!({"choices":[{"delta":{"content":text},"finish_reason":"stop"}]})
            .to_string(),
        "[DONE]".to_string(),
    ])
}

/// Fixtures testing replay/streaming/failure policy use a summary model that can
/// admit their historical request. Oversized-summary behavior has request-aware
/// issue #62 coverage below, rather than a scripted successful oversized response.
fn use_large_summary_model(config: &mut AgentRunConfig<'_>) {
    config.settings.default_models.compression.provider_id = config.provider.id.clone();
    config.settings.default_models.compression.model = "summary-model".into();
    config.provider.model_overrides.insert(
        "summary-model".into(),
        crate::settings::ModelInfo {
            context_window: Some(200_000),
            max_output: Some(16_384),
            ..Default::default()
        },
    );
}

/// Old history exceeds the auto threshold, but fits the model hard input limit.
fn over_budget_config<'a>(state: &'a AppState, base_url: &str) -> AgentRunConfig<'a> {
    let mut config = test_run_config(state, base_url);
    config.provider.model_overrides.insert(
        "test-model".to_string(),
        crate::settings::ModelInfo {
            context_window: Some(32_000),
            ..Default::default()
        },
    );
    config.runtime_messages = vec![
        serde_json::json!({ "role": "system", "content": "system prompt" }),
        serde_json::json!({ "role": "user", "content": "G".repeat(80_000) }),
        serde_json::json!({ "role": "assistant", "content": "older answer" }),
        serde_json::json!({ "role": "user", "content": "follow-up" }),
        serde_json::json!({ "role": "assistant", "content": "previous answer" }),
        serde_json::json!({ "role": "user", "content": "请读取文件" }),
    ];
    use_large_summary_model(&mut config);
    config
}

#[tokio::test]
async fn compaction_checkpoints_old_history_and_keeps_concurrent_input() {
    for fail in [false, true] {
        let mut responses = vec![MockResponse::Sse(vec![
            long_summary_sse_tagged("CHECKPOINT_SUMMARY"),
            "[DONE]".into(),
        ])];
        if !fail {
            responses.push(final_answer_sse("candidate"));
            responses.push(final_answer_sse("completed"));
        }
        let server = MockModelServer::start(responses);
        let state = test_app_state();
        let config = over_budget_config(&state, &server.base_url);
        let old = config.runtime_messages.clone();
        let incoming = serde_json::json!({"role":"user", "content":"arrived during compaction"});
        let host = Arc::new(TestHost {
            capture_compaction: true,
            fail_compaction_checkpoint: fail,
            compaction_incoming: Mutex::new(Some(incoming.clone())),
            ..Default::default()
        });
        let result = run_agent_loop(config, &host, &Arc::new(RecordingExecutor::default())).await;
        let checkpoints = host.compaction_checkpoints.lock().unwrap();
        assert_eq!(checkpoints.len(), 2);
        assert_eq!(checkpoints[0], old);
        assert!(checkpoints[1]
            .iter()
            .any(|m| m.to_string().contains("CHECKPOINT_SUMMARY")));
        if fail {
            assert!(result
                .err()
                .unwrap()
                .contains("checkpoint persistence failed"));
            assert_eq!(server.captured_bodies().len(), 1);
            assert!(!host
                .compaction_phases
                .lock()
                .unwrap()
                .iter()
                .any(|phase| phase == "completed"));
        } else {
            let result = result.unwrap();
            assert!(!server.captured_bodies()[1].contains("arrived during compaction"));
            assert!(server.captured_bodies()[2].contains("arrived during compaction"));
            assert!(result.api_messages.contains(&incoming));
            assert!(result.compacted_history.unwrap().contains(&incoming));
        }
    }
}

/// ZCode policy: a failed automatic compaction does not end the turn. The request goes
/// out uncompacted (the budget keeps a safety margin below the window) and the failure
/// only feeds the conversation-level circuit breaker.
#[tokio::test]
async fn run_loop_failed_auto_compaction_still_answers() {
    // Two rounds, each preceded by a failed compaction. The old policy ended the
    // turn after the second failure without asking the model.
    let server = MockModelServer::start(vec![
        summary_auth_failure(),
        MockResponse::Sse(planning_tool_call_sse_events()),
        summary_auth_failure(),
        final_answer_sse("未压缩也照常回答。"),
    ]);
    let state = test_app_state();
    let host = Arc::new(TestHost::default());
    let config = over_budget_config(&state, &server.base_url);
    let result = run_agent_loop(config, &host, &Arc::new(RecordingExecutor::default()))
        .await
        .expect("a failed compaction must not fail the run");

    assert_eq!(result.stream_outcome, "completed");
    assert_eq!(result.content, "未压缩也照常回答。");
    let bodies = server.captured_bodies();
    assert_eq!(
        bodies.len(),
        4,
        "each round: one summary attempt, then the real request"
    );
    assert!(
        bodies[3].contains(&"G".repeat(1_000)),
        "request is sent uncompacted"
    );
    assert_eq!(*host.auto_compact_failures.lock().unwrap(), 2);
    assert_eq!(
        *host.compaction_phases.lock().unwrap(),
        vec!["started", "failed", "started", "failed"]
    );
}

/// After three consecutive failures, remembered across runs, automatic compaction pauses;
/// a later success resets the count.
#[tokio::test]
async fn run_loop_auto_compaction_circuit_breaker_pauses_and_resets() {
    let server = MockModelServer::start(vec![final_answer_sse("熔断中直接回答。")]);
    let state = test_app_state();
    let host = Arc::new(TestHost::default());
    *host.auto_compact_failures.lock().unwrap() = 3;
    let result = run_agent_loop(
        over_budget_config(&state, &server.base_url),
        &host,
        &Arc::new(RecordingExecutor::default()),
    )
    .await
    .unwrap();
    assert_eq!(result.content, "熔断中直接回答。");
    let bodies = server.captured_bodies();
    assert_eq!(
        bodies.len(),
        1,
        "no summary request while the breaker is open"
    );
    assert!(!bodies[0].contains("context summarization assistant"));
    assert!(host.compaction_phases.lock().unwrap().is_empty());

    let server = MockModelServer::start(vec![
        MockResponse::Sse(vec![
            long_summary_sse_tagged("SUMMARY_MARKER"),
            "[DONE]".to_string(),
        ]),
        final_answer_sse("压缩后回答。"),
    ]);
    let host = Arc::new(TestHost::default());
    *host.auto_compact_failures.lock().unwrap() = 2;
    run_agent_loop(
        over_budget_config(&state, &server.base_url),
        &host,
        &Arc::new(RecordingExecutor::default()),
    )
    .await
    .unwrap();
    assert_eq!(
        *host.auto_compact_failures.lock().unwrap(),
        0,
        "success resets the breaker"
    );
}

/// Too little history to summarize is a healthy no-op: no summary request, no
/// started/failed events, and no failure counted.
#[tokio::test]
async fn run_loop_skips_compaction_without_enough_history() {
    let server = MockModelServer::start(vec![final_answer_sse("直接回答。")]);
    let state = test_app_state();
    let mut config = over_budget_config(&state, &server.base_url);
    // Only one user group exists; it cannot be removed from the recent tail.
    config.runtime_messages.truncate(2);
    let host = Arc::new(TestHost::default());
    let result = run_agent_loop(config, &host, &Arc::new(RecordingExecutor::default()))
        .await
        .unwrap();
    assert_eq!(result.content, "直接回答。");
    assert_eq!(server.captured_bodies().len(), 1);
    assert!(host.compaction_phases.lock().unwrap().is_empty());
    assert_eq!(*host.auto_compact_failures.lock().unwrap(), 0);
}

/// Under-budget runs must not be touched by compaction: the request body
/// carries the tool output verbatim.
#[tokio::test]
async fn run_loop_under_budget_sends_messages_untouched() {
    let server = MockModelServer::start(vec![
        MockResponse::Sse(planning_tool_call_sse_events()),
        final_answer_sse("done"),
    ]);
    let state = test_app_state();
    let config = test_run_config(&state, &server.base_url);
    let host = Arc::new(TestHost::default());
    // 默认窗口（test-model 无覆盖 → 200k fallback），小输出远不达 0.85。
    let executor = Arc::new(HugeResultExecutor { chars: 600 });

    let result = run_agent_loop(config, &host, &executor)
        .await
        .expect("run completes");
    assert_eq!(result.stream_outcome, "completed");

    let bodies = server.captured_bodies();
    assert_eq!(bodies.len(), 2);
    assert!(
        !bodies[1].contains("chars snipped"),
        "under-budget send view must be untouched"
    );
    assert!(bodies[1].contains(&"A".repeat(600)));
}

/// Fallback D: streamed synthesis returns an empty answer after tool results;
/// the loop substitutes the bilingual fallback and completes normally
/// (stream_outcome "completed", not "error").
#[tokio::test]
async fn run_loop_stream_synthesis_empty_output_uses_fallback_and_completes() {
    let server = MockModelServer::start(vec![
        MockResponse::Sse(planning_tool_call_sse_events()),
        // Exercise the surviving no-tools fallback after provider capability rejection.
        MockResponse::Status(400, r#"{"error":"tools not supported"}"#.into()),
        final_answer_sse(""),
    ]);
    let state = test_app_state();
    let config = test_run_config(&state, &server.base_url);
    let host = Arc::new(TestHost::default());
    let executor = Arc::new(RecordingExecutor::default());

    let result = run_agent_loop(config, &host, &executor)
        .await
        .expect("empty synthesis with tool records must not bubble Err");

    let card = result.degraded.as_ref().expect("terminal failure card");
    assert_eq!(card.kind, "empty_response");
    let recovered = card.text.clone();
    assert!(!recovered.contains("result:read"));
    assert_eq!(result.stream_outcome, "recovered");
    assert_eq!(result.content, recovered);
    assert_eq!(result.tool_records.len(), 1);
    assert!(matches!(
        result.tool_records[0].status,
        ToolCallStatus::Success
    ));

    assert!(result.segments.iter().any(|segment| {
        segment.kind == ChatMessageSegmentKind::Text
            && segment.phase == ChatMessageSegmentPhase::Synthesis
            && segment.text.as_deref() == Some(recovered.as_str())
    }));
    assert_eq!(
        result
            .api_messages
            .last()
            .and_then(|message| message.get("content"))
            .and_then(Value::as_str),
        Some(recovered.as_str())
    );
}

/// Fallback E: non-streamed synthesis request fails (HTTP 400) after a
/// successful tool round; tool records survive with the failure fallback.
#[tokio::test]
async fn run_loop_nonstream_synthesis_failure_preserves_tool_records_with_fallback() {
    let server = MockModelServer::start(vec![
        MockResponse::Sse(planning_tool_call_sse_events()),
        MockResponse::Status(400, r#"{"error":"mock synthesis failure"}"#.to_string()),
    ]);
    let state = test_app_state();
    let config = test_run_config(&state, &server.base_url);
    let host = Arc::new(TestHost::default());
    let executor = Arc::new(RecordingExecutor::default());

    let result = run_agent_loop(config, &host, &executor)
        .await
        .expect("non-stream synthesis failure after tool records must not bubble Err");

    let card = result.degraded.as_ref().expect("terminal failure card");
    assert_eq!(card.kind, "invalid_request");
    let recovered = card.text.clone();
    assert!(!recovered.contains("result:read"));
    assert_eq!(result.stream_outcome, "recovered");
    assert_eq!(result.content, recovered);
    assert_eq!(result.tool_records.len(), 1);
    assert!(matches!(
        result.tool_records[0].status,
        ToolCallStatus::Success
    ));
    assert!(!host
        .recorded_deltas()
        .iter()
        .any(|delta| delta.delta == recovered));
    assert_eq!(
        result
            .api_messages
            .last()
            .and_then(|message| message.get("content"))
            .and_then(Value::as_str),
        Some(recovered.as_str())
    );
}

/// Overflow recovery (success): non-stream synthesis fails with a 400 that
/// classifies as ContextOverflow; recovery compacts once and re-sends the
/// synthesis call, which succeeds. The retried answer (not the gathered
/// fallback) is used, and the loop completes via the "recovered" outcome.
#[tokio::test]
async fn run_loop_overflow_recovery_compacts_and_retries_success() {
    let retry_answer = serde_json::json!({
        "choices": [{
            "finish_reason": "stop",
            "message": {
                "role": "assistant",
                "content": "summary after compaction"
            }
        }]
    })
    .to_string();
    let server = MockModelServer::start(vec![
        MockResponse::Sse(planning_tool_call_sse_events()),
        // Exercise the surviving no-tools fallback after provider capability rejection.
        MockResponse::Status(400, r#"{"error":"tools not supported"}"#.into()),
        // Synthesis call #1 fails with an overflow-shaped 400.
        MockResponse::Status(
            400,
            r#"{"error":{"message":"This model's maximum context length is 8192 tokens"}}"#
                .to_string(),
        ),
        // Reactive compaction must run even below the automatic threshold.
        MockResponse::Sse(vec![
            long_summary_sse("Earlier task context"),
            "[DONE]".to_string(),
        ]),
        // CompactAndRetry re-sends synthesis; this one succeeds.
        MockResponse::Sse(sse_from_completion_json(&retry_answer)),
    ]);
    let state = test_app_state();
    let mut config = test_run_config(&state, &server.base_url);
    // An earlier exchange gives compaction something to summarize besides the kept round.
    config.runtime_messages.splice(
        1..1,
        [
            serde_json::json!({ "role": "user", "content": "earlier request" }),
            serde_json::json!({ "role": "assistant", "content": archived_work("earlier answer") }),
        ],
    );
    let host = Arc::new(TestHost {
        capture_compaction: true,
        ..Default::default()
    });
    let executor = Arc::new(RecordingExecutor::default());

    let result = run_agent_loop(config, &host, &executor)
        .await
        .expect("overflow recovery must not bubble Err");

    // The retried summary is used — NOT the gathered fallback.
    assert_eq!(result.content, "summary after compaction");
    assert_eq!(result.stream_outcome, "recovered");
    assert_eq!(result.tool_records.len(), 1);
    assert!(matches!(
        result.tool_records[0].status,
        ToolCallStatus::Success
    ));
    // Planning, capability rejection, failed synthesis, compaction summary, retry.
    assert_eq!(server.captured_bodies().len(), 5);
    let checkpoints = host.compaction_checkpoints.lock().unwrap();
    assert_eq!(checkpoints.len(), 2);
    assert!(checkpoints[0].iter().any(|message| message["content"]
        .as_str()
        .is_some_and(|text| text.contains("earlier answer"))));
    assert!(checkpoints[0]
        .iter()
        .any(|message| message["role"] == "tool" && message["content"] == "result:read"));
}

/// 静默超窗（pi `isContextOverflow` case 2/3）：synthesis 调用 **HTTP 200 成功**，
/// 但正文为空、且 provider 实报的 prompt token 已经顶到窗口。没有任何错误文案可以
/// 匹配，`classify("")` 只会给 `Empty` → 直接拿工具结果降级；用量证据必须把它改判成
/// `ContextOverflow`，走「压缩一次再重发」。断言最终用的是重发的答案，不是兜底摘要。
#[tokio::test]
async fn run_loop_empty_response_at_context_window_recovers_as_silent_overflow() {
    // 200 + 空正文 + prompt 顶满 40k 窗口 = 被静默吞掉的超窗请求。
    let empty_at_window = serde_json::json!({
        "choices": [{
            "finish_reason": "stop",
            "message": { "role": "assistant", "content": "" }
        }],
        "usage": { "prompt_tokens": 50_000, "completion_tokens": 0, "total_tokens": 50_000 }
    })
    .to_string();
    let retry_answer = serde_json::json!({
        "choices": [{
            "finish_reason": "stop",
            "message": { "role": "assistant", "content": "压缩后重发拿到的答案" }
        }]
    })
    .to_string();
    let server = MockModelServer::start(vec![
        MockResponse::Sse(planning_tool_call_sse_events()),
        // Exercise the surviving no-tools fallback after provider capability rejection.
        MockResponse::Status(400, r#"{"error":"tools not supported"}"#.into()),
        MockResponse::Sse(sse_from_completion_json(&empty_at_window)),
        // 改判成 overflow 后先压缩：摘要调用恒为流式，与 run 的 stream 设置无关。
        MockResponse::Sse(vec![
            long_summary_sse("SUMMARY_MARKER: 早前轮次摘要。"),
            "[DONE]".to_string(),
        ]),
        MockResponse::Sse(sse_from_completion_json(&retry_answer)),
    ]);
    let state = test_app_state();
    let mut config = test_run_config(&state, &server.base_url);
    config.provider.model_overrides.insert(
        "test-model".to_string(),
        crate::settings::ModelInfo {
            context_window: Some(50_000),
            ..Default::default()
        },
    );
    // 25k token 的纯文本历史：规划/合成前的估算（<36k 预算）不触发压缩，所以前两次
    // 调用是干净的；但它超过 20k 的保护尾窗，改判后压缩有旧段可摘要（且旧段里没有
    // 工具结果 → microcompact 无从降级 → 必定走 LLM 摘要，调用次数确定）。
    config.runtime_messages =
        vec![serde_json::json!({ "role": "system", "content": "system prompt" })];
    for i in 0..5 {
        config.runtime_messages.push(serde_json::json!({
            "role": if i % 2 == 0 { "user" } else { "assistant" },
            "content": "a".repeat(20_000),
        }));
    }
    let host = Arc::new(TestHost::default());
    let executor = Arc::new(RecordingExecutor::default());

    let result = run_agent_loop(config, &host, &executor)
        .await
        .expect("silent overflow recovery must not bubble Err");

    assert_eq!(
        result.content, "压缩后重发拿到的答案",
        "空响应 + 用量顶窗必须走压缩重发，而不是当成 Empty 直接降级"
    );
    // 「成功但空正文」这条路走的是 synthesis 的正常收尾（既有行为），outcome 仍是
    // completed；只有**报错**的那条路才标 recovered。恢复是否发生看 content。
    assert_eq!(result.stream_outcome, "completed");
    assert!(
        result.degraded.is_none(),
        "重发成功就没有降级卡片，got: {:?}",
        result.degraded
    );
    let bodies = server.captured_bodies();
    assert_eq!(
        bodies.len(),
        5,
        "规划 / 工具不支持 / 空响应合成 / 摘要 / 重发"
    );
    assert!(
        bodies[3].contains("context summarization assistant"),
        "第 4 次调用必须是压缩摘要"
    );
}

/// Overflow recovery (single-attempt guard): both the synthesis call and the
/// compact-and-retry call fail with overflow 400. Recovery must NOT loop —
/// it degrades to the gathered-results fallback after exactly one retry.
#[tokio::test]
async fn run_loop_overflow_recovery_retries_once_then_degrades() {
    let overflow_400 = MockResponse::Status(
        400,
        r#"{"error":{"message":"prompt is too long: exceeds the maximum context length"}}"#
            .to_string(),
    );
    let server = MockModelServer::start(vec![
        MockResponse::Sse(planning_tool_call_sse_events()),
        // Synthesis call #1: overflow.
        MockResponse::Status(
            400,
            r#"{"error":{"message":"prompt is too long: exceeds the maximum context length"}}"#
                .to_string(),
        ),
        // CompactAndRetry re-send: still overflow → degrade, no further retry.
        overflow_400,
    ]);
    let state = test_app_state();
    let config = test_run_config(&state, &server.base_url);
    let host = Arc::new(TestHost::default());
    let executor = Arc::new(RecordingExecutor::default());

    let result = run_agent_loop(config, &host, &executor)
        .await
        .expect("overflow recovery exhaustion must not bubble Err");

    let card = result.degraded.as_ref().expect("terminal failure card");
    assert_eq!(card.kind, "context_overflow");
    let recovered = card.text.clone();
    assert!(!recovered.contains("result:read"));
    assert_eq!(result.content, recovered);
    assert_eq!(result.stream_outcome, "recovered");
    // Single-attempt guard: planning + failed synthesis + ONE retry = 3 calls,
    // not an unbounded compact→retry loop.
    assert_eq!(server.captured_bodies().len(), 3);
}

/// Fallback F: non-streamed synthesis returns empty content after tool results;
/// the bilingual fallback replaces it and reasoning is still passed through.
#[tokio::test]
async fn run_loop_nonstream_synthesis_empty_output_uses_fallback() {
    let empty_synthesis = serde_json::json!({
        "choices": [{
            "finish_reason": "stop",
            "message": {
                "role": "assistant",
                "content": "",
                "reasoning_content": "synthesis reasoning"
            }
        }]
    })
    .to_string();
    let server = MockModelServer::start(vec![
        MockResponse::Sse(planning_tool_call_sse_events()),
        // Exercise the surviving no-tools fallback after provider capability rejection.
        MockResponse::Status(400, r#"{"error":"tools not supported"}"#.into()),
        MockResponse::Sse(sse_from_completion_json(&empty_synthesis)),
    ]);
    let state = test_app_state();
    let config = test_run_config(&state, &server.base_url);
    let host = Arc::new(TestHost::default());
    let executor = Arc::new(RecordingExecutor::default());

    let result = run_agent_loop(config, &host, &executor)
        .await
        .expect("non-stream empty synthesis with tool records must not bubble Err");

    let card = result.degraded.as_ref().expect("terminal failure card");
    assert_eq!(card.kind, "empty_response");
    let recovered = card.text.clone();
    assert!(!recovered.contains("result:read"));
    assert_eq!(result.stream_outcome, "recovered");
    assert_eq!(result.content, recovered);
    assert_eq!(result.reasoning.as_deref(), Some("synthesis reasoning"));
    assert_eq!(result.tool_records.len(), 1);

    let final_message = result.api_messages.last().expect("final api message");
    assert_eq!(
        final_message.get("content").and_then(Value::as_str),
        Some(recovered.as_str())
    );
    assert_eq!(
        final_message
            .get("reasoning_content")
            .and_then(Value::as_str),
        Some("synthesis reasoning")
    );
}

fn responses_text(text: &str, reasoning: Option<Value>) -> MockResponse {
    let mut output = Vec::new();
    if let Some(reasoning) = reasoning {
        output.push(reasoning);
    }
    output.push(
        serde_json::json!({"type":"message", "role":"assistant", "content":[
            {"type":"output_text", "text": text}
        ]}),
    );
    MockResponse::Sse(vec![
        serde_json::json!({"type":"response.output_text.delta", "delta":text}).to_string(),
        serde_json::json!({"type":"response.completed", "response":{
            "status":"completed", "output":output
        }})
        .to_string(),
    ])
}

async fn resumed_responses_input(
    state: &AppState,
    server: &MockModelServer,
    messages: &[ModelMessage],
    model: &str,
) -> Vec<Value> {
    let mut config = test_run_config(state, &server.base_url);
    config.provider.api_format = "openai_responses".into();
    config.model = model.into();
    config.tools.clear();
    config.runtime_messages = crate::chat::model::openai_messages_from_model_messages(messages);
    config
        .runtime_messages
        .push(serde_json::json!({"role": "user", "content": "Continue."}));
    let result = run_agent_loop(
        config,
        &Arc::new(TestHost::default()),
        &Arc::new(RecordingExecutor::default()),
    )
    .await
    .unwrap();
    assert_eq!(result.content, "continued");
    let body: Value = serde_json::from_str(server.captured_bodies().last().unwrap()).unwrap();
    body["input"].as_array().unwrap().clone()
}

#[tokio::test]
async fn run_loop_responses_reasoning_survives_plain_final_and_reload() {
    for tools_enabled in [true, false] {
        let reasoning = serde_json::json!({
            "type": "reasoning", "id": "rs_saved", "encrypted_content": "opaque-replay",
        });
        let server = MockModelServer::start(vec![
            responses_text("answer with replay", Some(reasoning.clone())),
            responses_text("continued", None),
            responses_text("continued", None),
        ]);
        let state = test_app_state();
        let mut config = test_run_config(&state, &server.base_url);
        config.provider.api_format = "openai_responses".into();
        if !tools_enabled {
            config.tools.clear();
        }
        let host = Arc::new(TestHost::default());
        let executor = Arc::new(RecordingExecutor::default());

        let result = run_agent_loop(config, &host, &executor).await.unwrap();

        assert_eq!(result.content, "answer with replay");
        assert_eq!(server.captured_bodies().len(), 1);
        assert!(executor.events().is_empty());
        let saved = crate::chat::model::model_messages_from_openai_messages(result.api_messages);
        let reloaded = serde_json::from_str::<Vec<crate::chat::model::ModelMessage>>(
            &serde_json::to_string(&saved).unwrap(),
        )
        .unwrap();
        let replay = resumed_responses_input(&state, &server, &reloaded, "test-model").await;
        assert_eq!(
            replay
                .iter()
                .filter(|item| item["type"] == "reasoning")
                .count(),
            1
        );
        assert_eq!(replay.first(), Some(&reasoning));
        assert!(
            resumed_responses_input(&state, &server, &reloaded, "another-model")
                .await
                .iter()
                .all(|item| item["type"] != "reasoning")
        );
    }
}

/// Responses 格式的一段内置搜索 SSE（web_search_call 查询 + 正文 + url_citation 来源），
/// 供内置搜索实时卡端到端集成测试用（任务 07-23）。无 function_call → planning 直接终答。
fn responses_web_search_sse_events() -> Vec<String> {
    vec![
        r#"{"type":"response.output_item.added","item":{"id":"ws_1","type":"web_search_call","status":"in_progress"}}"#.to_string(),
        r#"{"type":"response.output_item.done","item":{"id":"ws_1","type":"web_search_call","status":"completed","action":{"type":"search","query":"kivio latest release"}}}"#.to_string(),
        r#"{"type":"response.output_text.delta","delta":"Kivio 最新版本信息。"}"#.to_string(),
        r#"{"type":"response.output_text.annotation.added","annotation":{"type":"url_citation","title":"Kivio Release","url":"https://kivio.dev/releases"}}"#.to_string(),
        r#"{"type":"response.completed","response":{"status":"completed","output":[{"type":"message","content":[{"type":"output_text","text":"Kivio 最新版本信息。"}]}]}}"#.to_string(),
        "[DONE]".to_string(),
    ]
}

/// 收集本条 assistant 消息里的内置搜索卡段（tool_call_id 以 `websearch_` 打头）。
fn web_search_card_segments(result: &PresentedRunResult) -> Vec<&ChatMessageSegment> {
    result
        .segments
        .iter()
        .filter(|segment| {
            segment.kind == ChatMessageSegmentKind::Tool
                && segment
                    .tool_call_id
                    .as_deref()
                    .is_some_and(|id| id.starts_with("websearch_"))
        })
        .collect()
}

/// 集成（流式）：内置模式 + 支持内置搜索的 Responses provider，模型执行 hosted web_search。
/// 期望——**单张** web_search 卡，落在答案文本**之前**（预留槽 order < 正文段 order），
/// 终态 Success；不双卡；FinalAnswer 路径不丢卡（任务 07-23）。
#[tokio::test]
async fn run_loop_stream_builtin_web_search_card_precedes_answer_single_card() {
    let server = MockModelServer::start(vec![MockResponse::Sse(responses_web_search_sse_events())]);
    let state = test_app_state();
    let mut config = test_run_config(&state, &server.base_url);
    // Responses provider（支持内置搜索）+ 会话内置模式。
    config.provider.api_format = "openai_responses".to_string();
    config.web_search_mode = crate::chat::types::WebSearchMode::Builtin;
    let host = Arc::new(TestHost::default());
    let executor = Arc::new(RecordingExecutor::default());

    let result = run_agent_loop(config, &host, &executor)
        .await
        .expect("builtin web search run completes");

    assert_eq!(result.stream_outcome, "completed");
    assert_eq!(result.content, "Kivio 最新版本信息。");

    // 落盘工具记录：恰好一条 web_search，终态 Success。
    let web_records: Vec<_> = result
        .tool_records
        .iter()
        .filter(|record| record.name == "web_search")
        .collect();
    assert_eq!(
        web_records.len(),
        1,
        "exactly one persisted web_search card"
    );
    assert!(matches!(web_records[0].status, ToolCallStatus::Success));

    // 卡段唯一（不双卡），且 order 落在答案文本段之前。
    let cards = web_search_card_segments(&result);
    assert_eq!(cards.len(), 1, "no double card");
    let answer = result
        .segments
        .iter()
        .find(|segment| {
            segment.kind == ChatMessageSegmentKind::Text
                && segment.text.as_deref() == Some("Kivio 最新版本信息。")
        })
        .expect("answer text segment persisted");
    assert!(
        cards[0].order < answer.order,
        "web search card (order {}) must precede the answer text (order {})",
        cards[0].order,
        answer.order,
    );
}

/// Gemini 原生出图（任务 07-24）：模型在流式答案里返回 inlineData 图片 →
/// `GenerateOutput.images` → 循环跨阶段累积进 `RunState.generated_images` →
/// `attach_usage` 挂到 `AgentRunResult.images`。reply 侧据此落成 assistant 消息级
/// artifacts（data_url + size_bytes 断言见 commands::reply 的转换单测）。
#[tokio::test]
async fn run_loop_gemini_native_image_lands_in_run_result_images() {
    let server = MockModelServer::start(vec![MockResponse::Sse(vec![
        r#"{"candidates":[{"content":{"parts":[{"text":"这是为你生成的图片。"},{"inlineData":{"mimeType":"image/png","data":"aGVsbG8="}}]}}]}"#
            .to_string(),
        r#"{"candidates":[{"finishReason":"STOP"}]}"#.to_string(),
    ])]);
    let state = test_app_state();
    let mut config = test_run_config(&state, &server.base_url);
    config.provider.api_format = "gemini".to_string();
    // 出图模型不调工具：给纯文本任务，模型直接以「文本 + 图片」作答（无 tool call）→ FinalAnswer。
    config.tools = Vec::new();
    config.runtime_messages = vec![
        serde_json::json!({ "role": "system", "content": "system prompt" }),
        serde_json::json!({ "role": "user", "content": "画一只猫" }),
    ];
    let host = Arc::new(TestHost::default());
    let executor = Arc::new(RecordingExecutor::default());

    let result = run_agent_loop(config, &host, &executor)
        .await
        .expect("gemini image-gen answer must not bubble Err");

    assert_eq!(
        result.images.len(),
        1,
        "the single native image reaches the run result"
    );
    assert_eq!(result.images[0].mime_type, "image/png");
    assert_eq!(result.images[0].data, "aGVsbG8=");
    assert!(result.content.contains("这是为你生成的图片。"));
}

// ===== 生命周期 Hooks 的事件配对（任务 07-28-hooks）=====
//
// 手点 GUI 只能验一条路径，而 loop 有 8 条 return。这里用「只记流水、不真执行」的
// 调度器，把每条路径的派发序列钉死：每个 turn_start 必配一个 turn_end，
// 每个 message_start 必配一个 message_end，agent_end 恰好一次且永远收尾。

/// 挂了 recording 调度器的 TestHost。
struct HookedHost {
    inner: TestHost,
    hooks: crate::chat::hooks::HookDispatcher,
}

impl HookedHost {
    fn new(inner: TestHost) -> Self {
        Self {
            inner,
            hooks: crate::chat::hooks::HookDispatcher::recording(),
        }
    }

    fn events(&self) -> Vec<&'static str> {
        self.hooks
            .recorded()
            .into_iter()
            .map(|(event, _)| event)
            .collect()
    }
}

/// 事件流水的自洽断言：首尾是 agent_start/agent_end 且各恰好一次；
/// turn/message 严格配对且不嵌套；tool 的 start/end 数量相等。
fn assert_hook_events_well_formed(events: &[&str]) {
    assert_eq!(events.first(), Some(&"agent_start"), "{events:?}");
    assert_eq!(events.last(), Some(&"agent_end"), "{events:?}");
    for name in ["agent_start", "agent_end"] {
        assert_eq!(
            events.iter().filter(|event| **event == name).count(),
            1,
            "{name} must fire exactly once: {events:?}"
        );
    }
    let (mut turn_open, mut message_open) = (false, false);
    let (mut tool_start, mut tool_end) = (0, 0);
    for event in events {
        match *event {
            "turn_start" => {
                assert!(!turn_open, "nested turn_start: {events:?}");
                turn_open = true;
            }
            "turn_end" => {
                assert!(turn_open, "turn_end without turn_start: {events:?}");
                assert!(!message_open, "turn_end before message_end: {events:?}");
                turn_open = false;
            }
            "message_start" => {
                assert!(!message_open, "nested message_start: {events:?}");
                assert!(turn_open, "message_start outside a turn: {events:?}");
                message_open = true;
            }
            "message_end" => {
                assert!(
                    message_open,
                    "message_end without message_start: {events:?}"
                );
                message_open = false;
            }
            "tool_execution_start" => tool_start += 1,
            "tool_execution_end" => tool_end += 1,
            _ => {}
        }
    }
    assert!(!turn_open, "turn never closed: {events:?}");
    assert!(!message_open, "message never closed: {events:?}");
    assert_eq!(tool_start, tool_end, "unpaired tool events: {events:?}");
}

impl AgentHost for HookedHost {
    fn persist_partial_assistant<'a>(
        &'a self,
        conversation_id: &'a str,
        message_id: &'a str,
        tool_records: &'a [AgentToolCall],
        segments: &'a [ContentBlock],
        api_messages: &'a [RuntimeMessage],
        history: &'a kivio_agent_sdk::agent::SessionHistory,
    ) -> super::super::host::AgentHostFuture<'a, ()> {
        self.inner.persist_partial_assistant(
            conversation_id,
            message_id,
            tool_records,
            segments,
            api_messages,
            history,
        )
    }

    fn hooks(&self) -> Option<&dyn crate::chat::agent::events::AgentEventSink> {
        Some(&self.hooks)
    }
}

impl crate::chat::tool_runtime::ApplicationHost for HookedHost {
    fn request_tool_approval<'a>(
        &'a self,
        ctx: &'a crate::chat::tool_runtime::ToolExecutionContext<'a>,
        record: &'a AgentToolCall,
    ) -> super::super::host::AgentHostFuture<'a, bool> {
        self.inner.request_tool_approval(ctx, record)
    }

    fn request_session_consent<'a>(
        &'a self,
        ctx: &'a crate::chat::tool_runtime::ToolExecutionContext<'a>,
    ) -> super::super::host::AgentHostFuture<'a, bool> {
        self.inner.request_session_consent(ctx)
    }

    fn request_user_response<'a>(
        &'a self,
        ctx: &'a crate::chat::tool_runtime::ToolExecutionContext<'a>,
        record: &'a AgentToolCall,
        prompt: crate::chat::ask_user::AskUserPromptPayload,
    ) -> super::super::host::AgentHostFuture<'a, crate::chat::ask_user::AskUserResponseResult> {
        self.inner.request_user_response(ctx, record, prompt)
    }
}

/// 正常路径：一轮工具调用 + 合成。
#[tokio::test]
async fn hook_events_pair_up_on_the_tool_round_path() {
    let server = MockModelServer::start(vec![
        MockResponse::Sse(planning_tool_call_sse_events()),
        final_answer_sse("好了"),
    ]);
    let state = test_app_state();
    let config = test_run_config(&state, &server.base_url);
    let host = Arc::new(HookedHost::new(TestHost::default()));
    let executor = Arc::new(RecordingExecutor::default());

    run_agent_loop(config, &host, &executor)
        .await
        .expect("loop must succeed");

    let events = host.events();
    assert_hook_events_well_formed(&events);
    assert!(
        events.contains(&"tool_execution_start"),
        "tool round must emit tool events: {events:?}"
    );
}

/// 无工具会话：整段跳过工具循环，此前一个 turn/message 事件都不发（回归守卫）。
#[tokio::test]
async fn hook_events_pair_up_on_the_no_tools_path() {
    let server = MockModelServer::start(vec![final_answer_sse("直接回答")]);
    let state = test_app_state();
    let mut config = test_run_config(&state, &server.base_url);
    config.tools = Vec::new();
    let host = Arc::new(HookedHost::new(TestHost::default()));
    let executor = Arc::new(RecordingExecutor::default());

    run_agent_loop(config, &host, &executor)
        .await
        .expect("loop must succeed");

    let events = host.events();
    assert_hook_events_well_formed(&events);
    assert!(
        events.contains(&"turn_start") && events.contains(&"message_end"),
        "a tool-less conversation is still one turn: {events:?}"
    );
}

/// 取消路径：用户在工具轮后停止，收尾事件仍须闭合。
#[tokio::test]
async fn hook_events_pair_up_when_cancelled() {
    let server = MockModelServer::start(vec![
        MockResponse::Sse(planning_tool_call_sse_events()),
        MockResponse::Sse(planning_tool_call_sse_events()),
    ]);
    let state = test_app_state();
    let config = test_run_config(&state, &server.base_url);
    let host = Arc::new(HookedHost::new(TestHost::cancelling_on_persist()));
    let executor = Arc::new(RecordingExecutor::default());

    let result = run_agent_loop(config, &host, &executor)
        .await
        .expect("cancellation must not bubble Err");
    assert_eq!(
        result.stream_outcome, "cancelled",
        "this test is only meaningful if the run really was cancelled"
    );

    assert_hook_events_well_formed(&host.events());
    // 事件流水看不出取消（取消路径与正常路径同形），得直接查世代。
    assert!(
        host.hooks.cancel_epoch() > 0,
        "the loop must tell the dispatcher it was cancelled"
    );
}

/// 回归：**synthesis 阶段**的取消也必须传到调度器。loop 里显式 `cancel()` 的三处
/// 全在工具轮分支上，而用户点「停止」最常落在流式最长的 synthesis 阶段——那条路
/// 走的是 `SynthesisFlow::Early(outcome=cancelled)`，一处 `cancel()` 都不经过。
/// 漏掉的后果不是少发个事件，而是「停止」之后排队的 Hook 照跑、在跑的脚本没人杀。
#[tokio::test]
async fn cancelling_during_synthesis_still_cancels_hooks() {
    let server = MockModelServer::start(vec![
        MockResponse::Sse(planning_tool_call_sse_events()),
        // Exercise the surviving no-tools fallback after provider capability rejection.
        MockResponse::Status(400, r#"{"error":"tools not supported"}"#.into()),
        MockResponse::SseThenHang(vec![
            r#"{"choices":[{"delta":{"content":"部分回答"}}]}"#.to_string()
        ]),
    ]);
    let state = test_app_state();
    let config = test_run_config(&state, &server.base_url);
    let host = Arc::new(HookedHost::new(TestHost::cancelling_on_first_text_delta()));
    let executor = Arc::new(RecordingExecutor::default());

    let result = run_agent_loop(config, &host, &executor)
        .await
        .expect("cancelled synthesis must not bubble Err");
    assert_eq!(result.stream_outcome, "cancelled");

    assert_hook_events_well_formed(&host.events());
    assert!(
        host.hooks.cancel_epoch() > 0,
        "a stop during synthesis must cancel queued/running hooks, not just emit agent_end"
    );
}

/// 正常完成的 run **不能**取消 Hook —— 兜底判的是 generation 而非「有没有出错」，
/// 判错了就会把成功路径上排队的 `agent_end` 之前的 Hook 静默丢掉。
#[tokio::test]
async fn a_successful_run_never_cancels_hooks() {
    let server = MockModelServer::start(vec![
        MockResponse::Sse(planning_tool_call_sse_events()),
        final_answer_sse("好了"),
    ]);
    let state = test_app_state();
    let config = test_run_config(&state, &server.base_url);
    let host = Arc::new(HookedHost::new(TestHost::default()));
    let executor = Arc::new(RecordingExecutor::default());

    run_agent_loop(config, &host, &executor)
        .await
        .expect("loop must succeed");

    assert_eq!(
        host.hooks.cancel_epoch(),
        0,
        "a clean run must not cancel hooks"
    );
}

// ---------------------------------------------------------------------------
// Coarse smoke gates — the happy paths a regression would break first.
// Keep these few and fat; edge-case coverage lives in the tests above.
// ---------------------------------------------------------------------------

/// Smoke: plain chat with no tools returns a completed answer.
#[tokio::test]
async fn video_analysis_runs_only_when_the_main_model_calls_the_tool() {
    for calls_video in [false, true] {
        let final_answer = final_answer_sse("Answer from the available context.");
        let mut responses = Vec::new();
        if calls_video {
            responses.push(MockResponse::Sse(vec![
                r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call_video","type":"function","function":{"name":"mixer_video_analysis","arguments":"{\"question\":\"What happens in the clip?\"}"}}]},"finish_reason":"tool_calls"}]}"#.into(),
                "[DONE]".into(),
            ]));
        }
        responses.push(final_answer);
        let server = MockModelServer::start(responses);
        let state = test_app_state();
        let mut config = test_run_config(&state, &server.base_url);
        config.tools = vec![crate::chat::video_analysis::tool_definition()];
        config.runtime_messages = vec![serde_json::json!({
            "role": "user", "content": "Tell me about the attached video."
        })];
        let host = Arc::new(TestHost::default());
        let executor = Arc::new(RecordingExecutor::default());
        let result = run_agent_loop(config, &host, &executor).await.unwrap();
        assert_eq!(result.stream_outcome, "completed");
        if calls_video {
            assert_eq!(
                executor.events(),
                vec!["start:mixer_video_analysis", "finish:mixer_video_analysis"]
            );
            assert_eq!(result.tool_records[0].status, ToolCallStatus::Success);
            assert!(server.captured_bodies()[1].contains("result:mixer_video_analysis"));
        } else {
            assert!(executor.events().is_empty());
            assert!(result.tool_records.is_empty());
        }
    }
}

#[tokio::test]
async fn run_loop_smoke_plain_answer_completes() {
    let server = MockModelServer::start(vec![final_answer_sse("你好，我是 Kivio。")]);
    let state = test_app_state();
    let mut config = test_run_config(&state, &server.base_url);
    config.tools = Vec::new();
    let host = Arc::new(TestHost::default());
    let executor = Arc::new(RecordingExecutor::default());

    let result = run_agent_loop(config, &host, &executor)
        .await
        .expect("plain answer must not error");

    assert_eq!(result.stream_outcome, "completed");
    assert_eq!(result.content, "你好，我是 Kivio。");
    assert!(result.tool_records.is_empty());
    assert!(executor.events().is_empty(), "no tools configured");
}

/// Smoke: tool call → executor runs → tool result is fed back → final answer.
#[tokio::test]
async fn run_loop_smoke_tool_then_final_answer_round_trips() {
    let server = MockModelServer::start(vec![
        MockResponse::Sse(planning_tool_call_sse_events()),
        final_answer_sse("文件内容已读完。"),
    ]);
    let state = test_app_state();
    let config = test_run_config(&state, &server.base_url);
    let host = Arc::new(TestHost::default());
    let executor = Arc::new(RecordingExecutor::default());

    let result = run_agent_loop(config, &host, &executor)
        .await
        .expect("tool round-trip must complete");

    assert_eq!(result.stream_outcome, "completed");
    assert_eq!(result.content, "文件内容已读完。");
    assert!(
        result.tool_records.iter().any(|r| r.id == "call_read"),
        "tool record must land on the run result: {:?}",
        result.tool_records
    );
    assert_eq!(
        executor.events(),
        vec!["start:read".to_string(), "finish:read".to_string()],
        "the native tool must actually execute"
    );

    let bodies = server.captured_bodies();
    assert_eq!(bodies.len(), 2, "planning + synthesis");
    // Second request must carry the tool result so the model can answer from it.
    assert!(
        bodies[1].contains("result:read") || bodies[1].contains("tool"),
        "synthesis request must include the tool result; body={}",
        bodies[1]
    );
    assert!(
        bodies[1].contains("call_read") || bodies[1].contains("\"role\":\"tool\""),
        "synthesis request must include the tool call id / tool role; body={}",
        bodies[1]
    );
}

#[tokio::test]
async fn collaboration_preserves_parent_answer_without_text_grading() {
    let server = MockModelServer::start(vec![
        final_answer_sse("两边的报告都回来了。我先核一下最关键的几行，再给你结论。"),
        final_answer_sse("综合结论：聊天流程与权限控制均缺少取消后的清理确认。"),
    ]);
    let state = test_app_state();
    let mut config = test_run_config(&state, &server.base_url);
    config.tools.clear();
    config
        .runtime_messages
        .push(crate::chat::sub_agent::delivery::report_input(
            "[Sub-agent: A · Completed]\n聊天流程缺少取消清理",
        ));
    let host = Arc::new(TestHost::default());
    let result = run_agent_loop(config, &host, &Arc::new(RecordingExecutor::default()))
        .await
        .unwrap();
    assert_eq!(
        result.content,
        "两边的报告都回来了。我先核一下最关键的几行，再给你结论。"
    );
    assert_eq!(server.captured_bodies().len(), 1);
}

#[tokio::test]
async fn collaboration_returns_each_parent_answer_directly() {
    for (answer, expected_calls, succeeds) in [
        ("结论：未发现取消处理。", 1, true),
        ("我先核对，再给你结论。", 1, true),
    ] {
        let events = vec![
            serde_json::json!({"choices":[{"delta":{"content":answer},"finish_reason":"stop"}]})
                .to_string(),
            "[DONE]".into(),
        ];
        let server = MockModelServer::start(vec![
            MockResponse::Sse(events.clone()),
            MockResponse::Sse(events),
        ]);
        let state = test_app_state();
        let mut config = test_run_config(&state, &server.base_url);
        config.tools.clear();
        config
            .runtime_messages
            .push(crate::chat::sub_agent::delivery::report_input(
                "[Sub-agent: A · Completed]\n未发现取消处理",
            ));
        let result = run_agent_loop(
            config,
            &Arc::new(TestHost::default()),
            &Arc::new(RecordingExecutor::default()),
        )
        .await;
        assert_eq!(result.is_ok(), succeeds);
        assert_eq!(server.captured_bodies().len(), expected_calls);
    }
}

/// Opt-in smoke for the production provider adapter and shared agent loop.
/// The caller supplies credentials through the process environment; nothing is
/// read from or written to the user's conversation store.
#[tokio::test]
#[ignore = "requires KIVIO_LIVE_DS_KEY"]
async fn live_deepseek_subagent_scenarios() {
    let key = std::env::var("KIVIO_LIVE_DS_KEY").expect("KIVIO_LIVE_DS_KEY");
    let base_url =
        std::env::var("KIVIO_LIVE_DS_URL").unwrap_or_else(|_| "https://api.deepseek.com/v1".into());
    let model = std::env::var("KIVIO_LIVE_DS_MODEL").unwrap_or_else(|_| "deepseek-flash".into());
    let state = test_app_state();
    let live_config = |suffix: &str| {
        let mut config = test_run_config(&state, &base_url);
        config.conversation_id = format!("live-ds-{suffix}");
        config.run_id = format!("run-{suffix}");
        config.message_id = format!("message-{suffix}");
        config.provider.api_keys = vec![key.clone()];
        config.provider.api_format =
            std::env::var("KIVIO_LIVE_DS_FORMAT").unwrap_or_else(|_| "openai_responses".into());
        config.provider.name = "Live provider smoke".into();
        config.provider.base_url = base_url.clone();
        config.model = model.clone();
        config.max_output_tokens = 2048;
        config
    };

    // Flexible prose through the production provider adapter and shared loop.
    let mut config = live_config("prose");
    config.tools.clear();
    config.runtime_messages = vec![
        serde_json::json!({"role":"system","content":"You are a read-only sub-agent. Answer naturally in the user's language. Useful partial findings with limitations are acceptable."}),
        serde_json::json!({"role":"user","content":"用自然中文简短说明：你完成了一次真实 API 测试，并给出一个观察。不要使用固定模板。"}),
    ];
    let result = run_agent_loop(
        config,
        &Arc::new(TestHost::default()),
        &Arc::new(RecordingExecutor::default()),
    )
    .await
    .expect("live DeepSeek loop should return a usable answer");
    assert_eq!(result.stream_outcome, "completed");
    assert!(result.content.chars().count() >= 12, "answer was too short");
    assert!(
        result.usage.is_some(),
        "live provider usage should be retained"
    );

    // Planning -> tool contract -> executor -> final synthesis.
    let mut config = live_config("tool");
    config.tools = vec![native_read_file_tool()];
    config.runtime_messages = vec![
        serde_json::json!({"role":"system","content":"You are a read-only sub-agent. You must use the provided read tool once before answering."}),
        serde_json::json!({"role":"user","content":"Call read for README.md. Then briefly summarize the returned tool result in Chinese."}),
    ];
    let executor = Arc::new(RecordingExecutor::default());
    let result = run_agent_loop(config, &Arc::new(TestHost::default()), &executor)
        .await
        .expect("live DeepSeek tool round should complete");
    assert_eq!(result.stream_outcome, "completed");
    assert!(result
        .tool_records
        .iter()
        .any(|record| record.name == "read"));
    assert_eq!(executor.events(), vec!["start:read", "finish:read"]);
    assert!(!result.content.trim().is_empty());

    // Parent synthesis over two delivered child reports, without a rigid schema.
    let mut config = live_config("collect");
    config.tools.clear();
    config.runtime_messages = vec![
        serde_json::json!({"role":"system","content":"Answer the user using the collected child results."}),
        serde_json::json!({"role":"user","content":"结合两个子代理结果给出自然、简短的中文结论。"}),
        crate::chat::sub_agent::delivery::report_input(
            "[Sub-agent: A · Completed]\n发现等待只应由终态唤醒。",
        ),
        crate::chat::sub_agent::delivery::report_input(
            "[Sub-agent: B · Completed]\n发现恢复后的完整答复应该保留。",
        ),
    ];
    let result = run_agent_loop(
        config,
        &Arc::new(TestHost::default()),
        &Arc::new(RecordingExecutor::default()),
    )
    .await
    .expect("live DeepSeek collection synthesis should complete");
    assert_eq!(result.stream_outcome, "completed");
    assert!(result.content.chars().count() >= 12);
}

#[tokio::test]
async fn summary_overflow_folds_history_and_preserves_recent_tool_round() {
    let server = MockModelServer::summary_after_rejection(
        MockResponse::Status(400, "maximum context length exceeded".into()),
        "historical task state",
    );
    let state = test_app_state();
    let config = test_run_config(&state, &server.base_url);
    let messages = vec![
        serde_json::json!({"role":"system","content":"project rules"}),
        serde_json::json!({"role":"user","content":"original request"}),
        serde_json::json!({"role":"user","content":"<kivio_runtime_context>\ncurrent project permissions\n</kivio_runtime_context>"}),
        serde_json::json!({"role":"assistant","content":archived_work("first completed work")}),
        serde_json::json!({"role":"user","content":"follow-up request"}),
        serde_json::json!({"role":"assistant","content":archived_work("older completed work")}),
        serde_json::json!({"role":"user","content":"new request"}),
        serde_json::json!({"role":"assistant","tool_calls":[{"id":"kept_call","type":"function","function":{"name":"read","arguments":"{\"path\":\"a.txt\"}"}}]}),
        serde_json::json!({"role":"tool","tool_call_id":"kept_call","content":"full tool result"}),
    ];
    let result = crate::chat::context_policy::summarize_history(
        &state,
        &config.provider,
        &config.model,
        &messages,
        true,
        &[],
        32_000,
        "test",
        "reply",
        None,
        None,
    )
    .await;
    let crate::chat::context_policy::CompactOutcome::Compacted(history, _) = result else {
        panic!("summary must succeed");
    };
    let text = serde_json::to_string(&history).unwrap();
    assert!(
        !text.contains("older completed work"),
        "overflow must not grow the retained tail"
    );
    assert!(text.contains("full tool result"));
    assert_eq!(
        crate::chat::agent_preparation::latest_runtime_context(&history),
        crate::chat::agent_preparation::latest_runtime_context(&messages)
    );
    assert_eq!(
        text.matches("kept_call").count(),
        2,
        "call and result remain paired"
    );
    let bodies = server.captured_bodies();
    assert!((3..=17).contains(&bodies.len()));
    assert!(bodies[0].contains("older completed work"));
    assert!(bodies[1..]
        .iter()
        .any(|body| body.contains("older completed work")));
    assert!(!bodies[0].contains("full tool result"));
}

#[tokio::test]
async fn manual_summary_preserves_recent_context_verbatim() {
    let server = MockModelServer::start(vec![MockResponse::Sse(vec![
        long_summary_sse_tagged("manual summary"),
        "[DONE]".into(),
    ])]);
    let state = test_app_state();
    let config = test_run_config(&state, &server.base_url);
    let messages = vec![
        serde_json::json!({"role":"system","content":"rules"}),
        serde_json::json!({"role":"user","content":"task"}),
        serde_json::json!({"role":"assistant","content":archived_work("old answer")}),
        serde_json::json!({"role":"user","content":"follow-up"}),
        serde_json::json!({"role":"assistant","content":"latest original answer"}),
        serde_json::json!({"role":"user","content":"latest correction: do not modify files"}),
    ];
    let result = crate::chat::context_policy::summarize_history(
        &state,
        &config.provider,
        &config.model,
        &messages,
        false,
        &[],
        32_000,
        "test",
        "reply",
        None,
        None,
    )
    .await;
    let crate::chat::context_policy::CompactOutcome::Compacted(history, _) = result else {
        panic!("summary must succeed");
    };
    assert!(history
        .iter()
        .any(|m| m["content"] == "latest original answer"));
    assert!(history
        .iter()
        .any(|m| m["content"] == "latest correction: do not modify files"));
    let bodies = server.captured_bodies();
    assert!(bodies[0].contains("old answer"));
    assert!(!bodies[0].contains("latest original answer"));
}

#[tokio::test]
async fn zcode_summary_cancel_keeps_original_messages() {
    let state = test_app_state();
    let config = test_run_config(&state, "http://127.0.0.1:1");
    let messages = vec![
        serde_json::json!({"role":"user","content":"task"}),
        serde_json::json!({"role":"assistant","content":archived_work("work")}),
        serde_json::json!({"role":"user","content":"more"}),
        serde_json::json!({"role":"assistant","content":"more work"}),
    ];
    let before = messages.clone();
    let result = crate::chat::context_policy::summarize_history(
        &state,
        &config.provider,
        &config.model,
        &messages,
        true,
        &[],
        32_000,
        "test",
        "reply",
        Some(Box::pin(async {})),
        None,
    )
    .await;
    assert!(matches!(
        result,
        crate::chat::context_policy::CompactOutcome::Cancelled
    ));
    assert_eq!(messages, before);
}

#[tokio::test]
async fn zcode_planning_overflow_forces_compaction_below_threshold() {
    let server = MockModelServer::start(vec![
        MockResponse::Status(
            400,
            r#"{"error":{"message":"maximum context length exceeded"}}"#.into(),
        ),
        MockResponse::Sse(vec![
            long_summary_sse_tagged("task handoff"),
            "[DONE]".into(),
        ]),
        final_answer_sse("resumed successfully"),
    ]);
    let state = test_app_state();
    let mut config = test_run_config(&state, &server.base_url);
    config.runtime_messages.extend([
        serde_json::json!({"role":"assistant","content":archived_work("earlier answer")}),
        serde_json::json!({"role":"user","content":"follow-up"}),
        serde_json::json!({"role":"assistant","content":"previous answer"}),
        serde_json::json!({"role":"user","content":"latest request"}),
    ]);
    let result = run_agent_loop(
        config,
        &Arc::new(TestHost::default()),
        &Arc::new(RecordingExecutor::default()),
    )
    .await
    .unwrap();
    assert_eq!(result.content, "resumed successfully");
    let bodies = server.captured_bodies();
    assert_eq!(bodies.len(), 3);
    assert!(bodies[1].contains("context summarization assistant"));
    assert!(bodies[2].contains("latest request"));
    assert!(result.compacted_history.is_some());
}

#[tokio::test]
async fn zcode_summary_rejects_truncated_output_without_replacing_history() {
    let server = MockModelServer::start(vec![MockResponse::Sse(vec![
        r#"{"choices":[{"delta":{"content":"apparently useful but incomplete summary"},"finish_reason":"length"}]}"#.into(),
        "[DONE]".into(),
    ])]);
    let state = test_app_state();
    let config = test_run_config(&state, &server.base_url);
    let messages = vec![
        serde_json::json!({"role":"user","content":"task"}),
        serde_json::json!({"role":"assistant","content":archived_work("work")}),
        serde_json::json!({"role":"user","content":"follow-up"}),
        serde_json::json!({"role":"assistant","content":"latest work"}),
    ];
    let original = messages.clone();
    let result = crate::chat::context_policy::summarize_history(
        &state,
        &config.provider,
        &config.model,
        &messages,
        false,
        &[],
        32_000,
        "test",
        "reply",
        None,
        None,
    )
    .await;
    assert!(matches!(
        result,
        crate::chat::context_policy::CompactOutcome::Failed
    ));
    assert_eq!(messages, original);
    assert_eq!(server.captured_bodies().len(), 1);
}

fn tool_round_history() -> Vec<Value> {
    vec![
        serde_json::json!({"role":"system","content":"rules"}),
        serde_json::json!({"role":"user","content":"oldest request","_ui_message_id":"u1"}),
        serde_json::json!({"role":"assistant","content":null,"tool_calls":[{"id":"old_call","type":"function","function":{"name":"read","arguments":"{\"path\":\"a.txt\"}"}}],"_ui_message_id":"a1"}),
        serde_json::json!({"role":"tool","tool_call_id":"old_call","content":archived_work("old tool output"),"_ui_message_id":"a1"}),
        serde_json::json!({"role":"user","content":"next request","_ui_message_id":"u2"}),
        serde_json::json!({"role":"assistant","content":archived_work("middle work"),"_ui_message_id":"a2"}),
        serde_json::json!({"role":"user","content":"new request","_ui_message_id":"u3"}),
        serde_json::json!({"role":"assistant","content":"latest work","_ui_message_id":"a3"}),
    ]
}

/// ZCode sends the run's tools with the summary request, so providers accept the
/// tool-call history (Anthropic requires definitions for tool_use blocks) and the
/// prompt cache can be reused. Without definitions the history travels as text.
#[tokio::test]
async fn zcode_summary_request_carries_run_tools_or_text_history() {
    for with_tools in [true, false] {
        let server = MockModelServer::start(vec![MockResponse::Sse(vec![
            long_summary_sse_tagged("handoff"),
            "[DONE]".into(),
        ])]);
        let state = test_app_state();
        let config = test_run_config(&state, &server.base_url);
        let tools = if with_tools {
            config
                .tools
                .iter()
                .map(crate::chat::model::ModelTool::from)
                .collect()
        } else {
            Vec::new()
        };
        let outcome = crate::chat::context_policy::summarize_history(
            &state,
            &config.provider,
            &config.model,
            &tool_round_history(),
            true,
            &tools,
            32_000,
            "test",
            "reply",
            None,
            None,
        )
        .await;
        assert!(matches!(
            outcome,
            crate::chat::context_policy::CompactOutcome::Compacted(..)
        ));
        let body: Value = serde_json::from_str(&server.captured_bodies()[0]).unwrap();
        if with_tools {
            assert!(body["tools"]
                .as_array()
                .is_some_and(|tools| !tools.is_empty()));
            assert!(
                body.to_string().contains("old_call"),
                "structured tool history kept"
            );
        } else {
            assert!(body.get("tools").is_none());
            let text = body.to_string();
            assert!(
                !text.contains("old_call"),
                "no tool_call ids without definitions"
            );
            assert!(text.contains("[Tool call] read"));
            assert!(text.contains("[Tool result]\\nold tool output"));
        }
    }
}

/// A provider without tool support rejects the definitions. The summary retries once
/// with the history as text instead of failing (and feeding the circuit breaker).
#[tokio::test]
async fn zcode_summary_retries_without_tools_when_provider_rejects_them() {
    let server = MockModelServer::start(vec![
        MockResponse::Status(400, r#"{"error":{"message":"tools not supported"}}"#.into()),
        MockResponse::Sse(vec![long_summary_sse_tagged("handoff"), "[DONE]".into()]),
    ]);
    let state = test_app_state();
    let config = test_run_config(&state, &server.base_url);
    let outcome = crate::chat::context_policy::summarize_history(
        &state,
        &config.provider,
        &config.model,
        &tool_round_history(),
        true,
        &config
            .tools
            .iter()
            .map(crate::chat::model::ModelTool::from)
            .collect::<Vec<_>>(),
        32_000,
        "test",
        "reply",
        None,
        None,
    )
    .await;
    assert!(matches!(
        outcome,
        crate::chat::context_policy::CompactOutcome::Compacted(..)
    ));
    let bodies = server.captured_bodies();
    assert_eq!(bodies.len(), 2);
    let retry: Value = serde_json::from_str(&bodies[1]).unwrap();
    assert!(retry.get("tools").is_none());
    assert!(retry.to_string().contains("[Tool call] read"));
}

/// Both manual and automatic overflow retries retain the oldest facts in the
/// accepted summary batches, without shifting oversized groups into the tail.
#[tokio::test]
async fn manual_overflow_never_discards_oldest_history() {
    let server = MockModelServer::summary_after_rejection(
        MockResponse::Status(400, "maximum context length exceeded".into()),
        "handoff",
    );
    let state = test_app_state();
    let config = test_run_config(&state, &server.base_url);
    let outcome = crate::chat::context_policy::summarize_history(
        &state,
        &config.provider,
        &config.model,
        &tool_round_history(),
        false,
        &[],
        32_000,
        "test",
        "reply",
        None,
        None,
    )
    .await;
    let crate::chat::context_policy::CompactOutcome::Compacted(history, _) = outcome else {
        panic!("summary retry must succeed");
    };
    let bodies = server.captured_bodies();
    assert!(bodies[1..]
        .iter()
        .any(|body| body.contains("oldest request")));
    assert!(bodies[0].contains("middle work"));
    assert!(bodies[1..].iter().any(|body| body.contains("middle work")));
    assert!(!history.iter().any(|m| m["content"]
        .as_str()
        .is_some_and(|s| s.starts_with("middle work"))));
}

/// GLM-style providers end an overlong summary request with an empty `length` finish;
/// that is overflow pressure, retried through bounded history folding.
#[tokio::test]
async fn zcode_empty_length_summary_is_treated_as_overflow() {
    let server = MockModelServer::summary_after_rejection(
        MockResponse::Sse(vec![
            r#"{"choices":[{"delta":{"content":""},"finish_reason":"length"}]}"#.into(),
            "[DONE]".into(),
        ]),
        "handoff",
    );
    let state = test_app_state();
    let config = test_run_config(&state, &server.base_url);
    let mut history = tool_round_history();
    history.extend([
        serde_json::json!({"role":"user","content":"even newer request"}),
        serde_json::json!({"role":"assistant","content":"newest work"}),
    ]);
    let outcome = crate::chat::context_policy::summarize_history(
        &state,
        &config.provider,
        &config.model,
        &history,
        true,
        &[],
        32_000,
        "test",
        "reply",
        None,
        None,
    )
    .await;
    let crate::chat::context_policy::CompactOutcome::Compacted(compacted, _) = outcome else {
        panic!("empty length finish should fold and retry");
    };
    assert!(serde_json::to_string(&compacted)
        .unwrap()
        .contains("latest work"));
    assert!((3..=17).contains(&server.captured_bodies().len()));
}

#[tokio::test]
async fn compaction_fix_overflow_finish_retries_with_smaller_input() {
    for reason in [
        "context_exceeded",
        "context_length_exceeded",
        "context_window_exceeded",
        "model_context_window_exceeded",
        "model_context_exceeded",
        "prompt_too_long",
        " CONTEXT_EXCEEDED ",
    ] {
        for preserve_recent in [true, false] {
            let server = MockModelServer::summary_after_rejection(
                MockResponse::Sse(vec![serde_json::json!({"choices":[{"delta":{"content":"<summary>UNSAFE_PARTIAL</summary>"},"finish_reason":reason}]}).to_string(), "[DONE]".into()]),
                "SAFE_RETRY_SUMMARY",
            );
            let state = test_app_state();
            let config = test_run_config(&state, &server.base_url);
            let messages = vec![
                serde_json::json!({"role":"system","content":"rules"}),
                serde_json::json!({"role":"user","content":format!("oldest request {}", "detail ".repeat(40))}),
                serde_json::json!({"role":"assistant","content":archived_work("ancient work")}),
                serde_json::json!({"role":"user","content":"older request"}),
                serde_json::json!({"role":"assistant","content":archived_work("middle work")}),
                serde_json::json!({"role":"user","content":"new request"}),
                serde_json::json!({"role":"assistant","content":"latest work"}),
            ];
            let original = messages.clone();
            let outcome = crate::chat::context_policy::summarize_history(
                &state,
                &config.provider,
                &config.model,
                &messages,
                preserve_recent,
                &[],
                32_000,
                "test",
                "reply",
                None,
                None,
            )
            .await;
            let crate::chat::context_policy::CompactOutcome::Compacted(history, summary) = outcome
            else {
                panic!("{reason}: retry should succeed");
            };
            assert!(
                summary.contains("SAFE_RETRY_SUMMARY"),
                "{reason}: partial output was adopted"
            );
            assert!(!serde_json::to_string(&history)
                .unwrap()
                .contains("UNSAFE_PARTIAL"));
            assert_eq!(messages, original);
            let bodies = server.captured_bodies();
            assert!((3..=17).contains(&bodies.len()));
            assert!(bodies[1].len() < bodies[0].len());
            assert!(bodies[1..].iter().any(|body| body.contains("middle work")));
            assert!(bodies[1].contains("oldest request"));
        }
    }
}

#[tokio::test]
async fn compaction_fix_overflow_finish_exhaustion_preserves_original_history() {
    for preserve_recent in [true, false] {
        let response = || {
            MockResponse::Sse(vec![serde_json::json!({"choices":[{"delta":{"content":"<summary>UNSAFE_PARTIAL</summary>"},"finish_reason":"context_exceeded"}]}).to_string(), "[DONE]".into()])
        };
        let server = MockModelServer::start(vec![response(), response()]);
        let state = test_app_state();
        let config = test_run_config(&state, &server.base_url);
        let messages = vec![
            serde_json::json!({"role":"user","content":"task"}),
            serde_json::json!({"role":"assistant","content":archived_work("work")}),
            serde_json::json!({"role":"user","content":"more"}),
            serde_json::json!({"role":"assistant","content":"more work"}),
        ];
        let original = messages.clone();
        let outcome = crate::chat::context_policy::summarize_history(
            &state,
            &config.provider,
            &config.model,
            &messages,
            preserve_recent,
            &[],
            32_000,
            "test",
            "reply",
            None,
            None,
        )
        .await;
        assert!(matches!(
            outcome,
            crate::chat::context_policy::CompactOutcome::Failed
        ));
        assert_eq!(messages, original);
        assert_eq!(server.captured_bodies().len(), 2);
    }
}

/// The todo list lives outside the system prompt. When none of its `todo_write`
/// calls are in the history (compaction, context clear), the loop restates it as a
/// reminder at the end of the request, persists that reminder with the turn, and
/// does not repeat it on later steps.
#[tokio::test]
async fn todo_list_missing_from_history_is_restated_once_at_the_end() {
    let response = || final_answer_sse("继续推进。");
    let server = MockModelServer::start(vec![response(), response()]);
    let state = test_app_state();
    let mut config = test_run_config(&state, &server.base_url);
    config.tools.push(crate::chat::todo::todo_write_tool());
    let initial_todo = crate::chat::types::AgentTodoState {
        items: vec![crate::chat::types::AgentTodoItem {
            id: "1".to_string(),
            content: "接好协议事件".to_string(),
            status: crate::chat::types::AgentTodoStatus::InProgress,
            ..Default::default()
        }],
        updated_at: 1,
    };
    let host = Arc::new(TestHost::default());
    let executor = Arc::new(RecordingExecutor::default());

    config.todo_state = initial_todo;
    let mut reopened = config.clone();
    let result = run_agent_loop(config, &host, &executor)
        .await
        .expect("run completes");

    let bodies = server.captured_bodies();
    assert_eq!(bodies.len(), 1);
    let body: serde_json::Value = serde_json::from_str(&bodies[0]).expect("json body");
    let messages = body["messages"].as_array().expect("messages");
    assert_eq!(
        messages[0]["content"], "system prompt",
        "system prompt carries no todo state"
    );
    let last = messages.last().expect("last message");
    let reminder = last["content"].as_str().unwrap_or_default();
    assert_eq!(last["role"], "user");
    assert!(reminder.starts_with("<todo-reminder>"), "{reminder}");
    assert!(
        reminder.contains("1. [in_progress] 接好协议事件"),
        "{reminder}"
    );
    assert_eq!(
        result
            .api_messages
            .iter()
            .filter(|m| m["content"]
                .as_str()
                .is_some_and(|c| c.starts_with("<todo-reminder>")))
            .count(),
        1,
        "the reminder is persisted with the turn so later turns see it was sent"
    );
    reopened.runtime_messages.extend(result.api_messages);
    reopened
        .runtime_messages
        .push(serde_json::json!({"role":"user","content":"继续"}));
    let result = run_agent_loop(reopened, &host, &executor)
        .await
        .expect("reopened run completes");
    assert!(!result.api_messages.iter().any(|message| message["content"]
        .as_str()
        .is_some_and(|text| text.starts_with("<todo-reminder>"))));
    let bodies = server.captured_bodies();
    assert_eq!(bodies.len(), 2);
    let body: serde_json::Value = serde_json::from_str(&bodies[1]).expect("reopened request");
    assert_eq!(
        body["messages"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|message| message["content"]
                .as_str()
                .is_some_and(|text| text.starts_with("<todo-reminder>")))
            .count(),
        1
    );
}

#[tokio::test]
async fn queued_follow_ups_without_tool_calls_keep_periodic_todo_reminders() {
    let server = MockModelServer::start((0..12).map(|_| final_answer_sse("answer")).collect());
    let state = test_app_state();
    let mut config = test_run_config(&state, &server.base_url);
    config.tools.push(crate::chat::todo::todo_write_tool());
    let host = Arc::new(TestHost::with_follow_up_batches(vec![(0..11)
        .map(|index| SteeringMessage::new(format!("follow-{index}"), "continue").unwrap())
        .collect()]));
    let executor = Arc::new(RecordingExecutor::default());
    let result = run_agent_loop(config, &host, &executor)
        .await
        .expect("queued run completes");
    let bodies: Vec<serde_json::Value> = server
        .captured_bodies()
        .iter()
        .map(|body| serde_json::from_str(body).unwrap())
        .collect();
    assert_eq!(bodies.len(), 12);
    assert!(!serde_json::to_string(&bodies[9])
        .unwrap()
        .contains("<todo-reminder>"));
    let reminder = bodies[10]["messages"].as_array().unwrap().last().unwrap()["content"]
        .as_str()
        .unwrap();
    assert!(reminder.starts_with("<todo-reminder>"));
    assert!(reminder.contains("hasn't been used recently"));
    assert_eq!(
        result
            .api_messages
            .iter()
            .filter(|message| message["content"]
                .as_str()
                .is_some_and(|text| text.starts_with("<todo-reminder>")))
            .count(),
        1
    );
    assert!(executor.events().is_empty());
}

/// A run that did work and is about to end with todo items still open gets one
/// end-of-turn reminder: the first answer is absorbed, the reminder goes last in the
/// next request, and the check does not repeat when the model still leaves items open.
#[tokio::test]
async fn open_todos_at_the_final_answer_get_one_closing_reminder() {
    let server = MockModelServer::start(vec![
        MockResponse::Sse(planning_tool_call_sse_events()),
        final_answer_sse("改好了。"),
        final_answer_sse("还剩测试没跑。"),
    ]);
    let state = test_app_state();
    let mut config = test_run_config(&state, &server.base_url);
    config.tools.push(crate::chat::todo::todo_write_tool());
    let initial_todo = crate::chat::types::AgentTodoState {
        items: vec![crate::chat::types::AgentTodoItem {
            id: "1".to_string(),
            content: "跑测试".to_string(),
            status: crate::chat::types::AgentTodoStatus::InProgress,
            ..Default::default()
        }],
        updated_at: 1,
    };
    let host = Arc::new(TestHost::default());
    let executor = Arc::new(RecordingExecutor::default());

    config.todo_state = initial_todo;
    let result = run_agent_loop(config, &host, &executor)
        .await
        .expect("run completes");

    let bodies = server.captured_bodies();
    assert_eq!(
        bodies.len(),
        3,
        "tool step + absorbed answer + one closing step"
    );
    let body: serde_json::Value = serde_json::from_str(&bodies[2]).expect("json body");
    let messages = body["messages"].as_array().expect("messages");
    let last = messages.last().expect("last message");
    let reminder = last["content"].as_str().unwrap_or_default();
    assert_eq!(last["role"], "user");
    assert!(reminder.contains("about to end your turn"), "{reminder}");
    assert!(reminder.contains("1. [in_progress] 跑测试"), "{reminder}");
    assert!(bodies[2].contains("改好了"), "the absorbed answer replays");
    assert_eq!(result.content, "还剩测试没跑。");
    assert_eq!(result.stream_outcome, "completed");
}

#[tokio::test]
async fn anthropic_reports_cached_prompt_before_text_and_merges_partial_usage() {
    let server = MockModelServer::start(vec![MockResponse::Sse(vec![
        serde_json::json!({"type":"message_start","message":{"usage":{"input_tokens":5000,"cache_read_input_tokens":20000,"cache_creation_input_tokens":5000,"output_tokens":0}}}).to_string(),
        serde_json::json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}).to_string(),
        serde_json::json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"first "}}).to_string(),
        serde_json::json!({"type":"message_delta","delta":{},"usage":{"output_tokens":15}}).to_string(),
        serde_json::json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"answer"}}).to_string(),
        serde_json::json!({"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":24}}).to_string(),
        serde_json::json!({"type":"message_stop"}).to_string(),
    ])]);
    let state = test_app_state();
    let mut config = test_run_config(&state, &server.base_url);
    config.provider.api_format = "anthropic_messages".into();
    config.tools.clear();
    let host = Arc::new(TestHost::default());
    let result = run_agent_loop(config, &host, &Arc::new(RecordingExecutor::default()))
        .await
        .unwrap();
    assert_eq!(result.content, "first answer");
    let usage = result.last_step_usage.unwrap();
    assert_eq!(usage.input_tokens, Some(5000));
    assert_eq!(usage.cached_input_tokens, Some(20000));
    assert_eq!(usage.cache_creation_input_tokens, Some(5000));
    assert_eq!(usage.output_tokens, Some(24));
    let text_context: Vec<_> = host
        .recorded_deltas()
        .iter()
        .filter(|delta| !delta.delta.is_empty())
        .map(|delta| delta.context_input_tokens)
        .collect();
    assert_eq!(text_context.first(), Some(&Some(30000)));
    assert_eq!(host.recorded_context_ticks().last(), Some(&(30024, None)));
    assert_eq!(
        host.cache_ticks.lock().last().copied(),
        Some((30000, 20000))
    );
}

#[tokio::test]
async fn automatic_compaction_uses_configured_summary_model_and_resumes_chat_model() {
    let summary_server = MockModelServer::start(vec![MockResponse::Sse(vec![
        long_summary_sse_tagged("CONFIGURED_SUMMARY"),
        "[DONE]".into(),
    ])]);
    let chat_server = MockModelServer::start(vec![final_answer_sse("resumed")]);
    let state = test_app_state();
    let mut config = test_run_config(&state, &chat_server.base_url);
    let mut summary_provider = test_provider(&summary_server.base_url);
    summary_provider.id = "summary-provider".into();
    config.settings.default_models.compression.provider_id = summary_provider.id.clone();
    config.settings.default_models.compression.model = "summary-model".into();
    config.settings.providers.push(summary_provider);
    config.initial_anchor_total_tokens = Some(200_000);
    config.runtime_messages = tool_round_history();
    config.tools.clear();
    let result = run_agent_loop(
        config,
        &Arc::new(TestHost::default()),
        &Arc::new(RecordingExecutor::default()),
    )
    .await
    .unwrap();
    assert_eq!(result.content, "resumed");
    let saved = result.compaction_summary.unwrap();
    assert!(saved.content.contains("CONFIGURED_SUMMARY"));
    assert_eq!(saved.provider_id, "summary-provider");
    assert_eq!(saved.model, "summary-model");
    let summary: Value = serde_json::from_str(&summary_server.captured_bodies()[0]).unwrap();
    let chat: Value = serde_json::from_str(&chat_server.captured_bodies()[0]).unwrap();
    assert_eq!(summary["model"], "summary-model");
    assert_eq!(chat["model"], "test-model");
    assert!(chat.to_string().contains("CONFIGURED_SUMMARY"));
}

#[tokio::test]
async fn manual_compaction_skips_expansion_without_replacing_history() {
    let server = MockModelServer::start(vec![MockResponse::Sse(vec![
        serde_json::json!({"choices":[{"delta":{"content":format!("<summary>{}</summary>", "x".repeat(250_000))},"finish_reason":"stop"}]}).to_string(),
        "[DONE]".into(),
    ])]);
    let state = test_app_state();
    let config = test_run_config(&state, &server.base_url);
    let messages = tool_round_history();
    let outcome = compaction::summarize_history(
        &state,
        &config.provider,
        &config.model,
        &messages,
        false,
        &[],
        16384,
        "test",
        "reply",
        None,
        None,
    )
    .await;
    assert!(matches!(outcome, compaction::CompactOutcome::Skipped));
    assert_eq!(server.captured_bodies().len(), 1);
}

#[tokio::test]
async fn automatic_compaction_rejects_insufficient_headroom() {
    let server = MockModelServer::start(vec![
        MockResponse::Sse(vec![
            long_summary_sse_tagged("REJECTED_SUMMARY"),
            "[DONE]".into(),
        ]),
        final_answer_sse("original history retained"),
    ]);
    let state = test_app_state();
    let mut config = test_run_config(&state, &server.base_url);
    use_large_summary_model(&mut config);
    let model = config.model.clone();
    config
        .provider
        .model_overrides
        .entry(model)
        .or_default()
        .context_window = Some(40_000);
    config.runtime_messages = tool_round_history();
    config.runtime_messages.last_mut().unwrap()["content"] =
        Value::String(archived_work("latest work"));
    config.tools.clear();
    let host = Arc::new(TestHost::default());
    let result = run_agent_loop(config, &host, &Arc::new(RecordingExecutor::default()))
        .await
        .unwrap();
    assert_eq!(result.stream_outcome, "compaction_blocked");
    assert!(result.compaction_summary.is_none());
    assert!(result.compacted_history.is_none());
    assert_eq!(
        server.captured_bodies().len(),
        1,
        "rejected compaction must not dispatch the oversized original history"
    );
    assert_eq!(host.auto_compact_failures("conversation"), 1);
}

#[tokio::test]
async fn local_safety_floor_triggers_compaction_despite_small_reported_anchor() {
    let server = MockModelServer::start(vec![
        MockResponse::Sse(vec![
            long_summary_sse_tagged("SAFETY_FLOOR_SUMMARY"),
            "[DONE]".into(),
        ]),
        final_answer_sse("continued after safe compaction"),
    ]);
    let state = test_app_state();
    let mut config = over_budget_config(&state, &server.base_url);
    config.initial_anchor_total_tokens = Some(1);
    let result = run_agent_loop(
        config,
        &Arc::new(TestHost::default()),
        &Arc::new(RecordingExecutor::default()),
    )
    .await
    .unwrap();
    assert_eq!(result.content, "continued after safe compaction");
    assert!(result.compacted_history.is_some());
    assert!(server.captured_bodies()[1].contains("SAFETY_FLOOR_SUMMARY"));
}

#[tokio::test]
async fn compaction_preserves_skill_reload_notice_in_replay_without_old_body() {
    let server = MockModelServer::start(vec![MockResponse::Sse(vec![
        long_summary_sse_tagged("skill handoff"),
        "[DONE]".into(),
    ])]);
    let state = test_app_state();
    let config = test_run_config(&state, &server.base_url);
    let mut messages = tool_round_history();
    messages[2]["tool_calls"][0]["function"] = serde_json::json!({
        "name":"Skill", "arguments":"{\"name\":\"pdf\"}"});
    messages[3]["content"] = serde_json::json!(format!(
        "<skill_content name=\"pdf\">{}</skill_content>",
        archived_work("OLD_SKILL_INSTRUCTIONS")
    ));
    let outcome = compaction::summarize_history(
        &state,
        &config.provider,
        &config.model,
        &messages,
        false,
        &[],
        16_384,
        "test",
        "reply",
        None,
        None,
    )
    .await;
    let compaction::CompactOutcome::Compacted(history, _) = outcome else {
        panic!("skill history should compact");
    };
    let replay = compaction::replacement_body(&history);
    let notices: Vec<_> = replay
        .iter()
        .filter(|m| m["_skill_reload"] == "pdf")
        .collect();
    assert_eq!(notices.len(), 1);
    assert!(notices[0]["content"]
        .as_str()
        .unwrap()
        .contains("load it again"));
    assert!(!serde_json::to_string(&history)
        .unwrap()
        .contains("OLD_SKILL_INSTRUCTIONS"));
    assert!(server.captured_bodies()[0].contains("OLD_SKILL_INSTRUCTIONS"));
}

#[tokio::test]
async fn text_only_summary_model_does_not_strip_retained_recent_images() {
    let server = MockModelServer::start(vec![MockResponse::Sse(vec![
        long_summary_sse_tagged("media handoff"),
        "[DONE]".into(),
    ])]);
    let state = test_app_state();
    let mut config = test_run_config(&state, &server.base_url);
    let model = config.model.clone();
    config
        .provider
        .model_overrides
        .entry(model)
        .or_default()
        .capabilities = Some(crate::settings::ModelCapabilities {
        vision: Some(false),
        ..Default::default()
    });
    let mut messages = tool_round_history();
    messages[1]["content"] = serde_json::json!([
        {"type":"text","text":"old image observation"},
        {"type":"image_url","image_url":{"url":"data:image/png;base64,T0xEX0lNQUdF"}}
    ]);
    let recent = serde_json::json!({"role":"user","content":[
        {"type":"text","text":"keep this image available"},
        {"type":"image_url","image_url":{"url":"data:image/png;base64,UkVDRU5UX0lNQUdF"}}
    ]});
    messages.push(recent.clone());
    let outcome = compaction::summarize_history(
        &state,
        &config.provider,
        &config.model,
        &messages,
        false,
        &[],
        16384,
        "test",
        "reply",
        None,
        None,
    )
    .await;
    let compaction::CompactOutcome::Compacted(history, _) = outcome else {
        panic!("text-only summarization should preserve the recent image");
    };
    assert!(history.contains(&recent));
    let request = &server.captured_bodies()[0];
    assert!(request.contains("old image observation"));
    assert!(!request.contains("T0xEX0lNQUdF"));
}

/// The gateway rejects actual oversized inputs, including summary calls. This
/// catches the issue #62 dead end hidden by sequence-only successful summaries.
async fn assert_oversized_history_recovers(
    gateway_error: &'static str,
    oversized_tool: bool,
    underestimated_window: bool,
) {
    const MAX_REQUEST_BYTES: usize = 50_000;
    const MAX_REQUESTS: usize = 32;
    let server = MockModelServer::start(
        (0..MAX_REQUESTS)
            .map(|_| {
                MockResponse::ForRequest(Box::new(move |body| {
                    if body.len() > MAX_REQUEST_BYTES {
                        MockResponse::Status(
                            400,
                            serde_json::json!({
                                "error": { "message": gateway_error }
                            })
                            .to_string(),
                        )
                    } else {
                        let request: Value = serde_json::from_str(body).unwrap();
                        if request["model"] == "summary-model" {
                            MockResponse::Sse(vec![
                                long_summary_sse_tagged("RECOVERED_HISTORY"),
                                "[DONE]".into(),
                            ])
                        } else {
                            final_answer_sse("continued current question")
                        }
                    }
                }))
            })
            .collect(),
    );
    let state = test_app_state();
    let mut config = test_run_config(&state, &server.base_url);
    for model in ["test-model", "summary-model"] {
        config.provider.model_overrides.insert(
            model.into(),
            crate::settings::ModelInfo {
                context_window: Some(if oversized_tool && model == "test-model" {
                    64_000
                } else {
                    32_000
                }),
                max_output: Some(1_024),
                ..Default::default()
            },
        );
    }
    config.settings.default_models.compression.provider_id = config.provider.id.clone();
    config.settings.default_models.compression.model = "summary-model".into();
    config.tools.clear();
    config.runtime_messages = vec![serde_json::json!({"role":"system", "content":"system prompt"})];
    for index in 0..10 {
        config.runtime_messages.push(serde_json::json!({
            "role":"user", "content":format!("archived question {index}")
        }));
        config.runtime_messages.push(serde_json::json!({
            "role":"assistant", "content":"diagnostic observation ".repeat(1_000)
        }));
    }
    if underestimated_window {
        config
            .provider
            .model_overrides
            .get_mut("summary-model")
            .unwrap()
            .context_window = Some(200_000);
        config.runtime_messages = vec![
            serde_json::json!({"role":"system", "content":"system prompt"}),
            serde_json::json!({"role":"user", "content":"oldest request"}),
            serde_json::json!({"role":"assistant", "content":"old observation ".repeat(6_000)}),
            serde_json::json!({"role":"user", "content":"next request"}),
            serde_json::json!({"role":"assistant", "content":"more observation ".repeat(6_000)}),
            serde_json::json!({"role":"assistant", "content":"latest short answer"}),
        ];
    }
    if oversized_tool {
        config.runtime_messages.truncate(1);
        config.runtime_messages.extend([
            serde_json::json!({"role":"user", "content":"inspect historical file"}),
            serde_json::json!({"role":"assistant", "content":null, "tool_calls":[{
                "id":"large_tool", "type":"function", "function":{"name":"read", "arguments":
                    serde_json::json!({"path":"𐐷".repeat(20_000)}).to_string()}
            }]}),
            serde_json::json!({"role":"tool", "tool_call_id":"large_tool", "content":"界".repeat(40_000)}),
            serde_json::json!({"role":"assistant", "content":null, "tool_calls":[{
                "id":"retained_tool", "type":"function", "function":{"name":"read", "arguments":"{}"}
            }]}),
            serde_json::json!({"role":"tool", "tool_call_id":"retained_tool", "content":"retained result"}),
        ]);
    }
    config
        .runtime_messages
        .push(serde_json::json!({"role":"user", "content":"current question"}));
    for (index, message) in config.runtime_messages.iter_mut().enumerate().skip(1) {
        message["_ui_message_id"] = Value::String(format!("history-{index}"));
    }
    let original_runtime = config.runtime_messages.clone();
    let host = Arc::new(TestHost::default());
    let result = run_agent_loop(config, &host, &Arc::new(RecordingExecutor::default())).await;
    let bodies = server.captured_bodies();
    let sizes: Vec<_> = bodies.iter().map(String::len).collect();
    let oversized_summaries = bodies
        .iter()
        .filter(|body| body.len() > MAX_REQUEST_BYTES && body.contains("summary-model"))
        .count();
    eprintln!("issue #62 gateway={gateway_error}; request bytes={sizes:?}; oversized summaries={oversized_summaries}; phases={:?}", host.compaction_phases.lock().unwrap());
    let result = result.expect("bounded compaction must recover the current question");
    assert_eq!(
        result.content, "continued current question",
        "oversized history must recover; request sizes={sizes:?}; outcome={}",
        result.stream_outcome
    );
    assert_eq!(result.stream_outcome, "completed");
    assert!(
        result.compacted_history.is_some(),
        "recovery must return the context for subsequent turns"
    );
    let saved = result
        .compaction_summary
        .as_ref()
        .expect("UI-mapped history must produce a real checkpoint");
    assert_eq!(
        saved.source_until_message_id,
        format!("history-{}", original_runtime.len() - 1)
    );
    let replay = saved
        .replay
        .as_ref()
        .expect("checkpoint must carry its exact retained tail");
    assert_eq!(replay.through_message_id, "message");
    assert_eq!(
        replay.messages,
        compaction::replacement_body(result.compacted_history.as_ref().unwrap())
    );
    if !oversized_tool {
        // Use the actual run-produced checkpoint with original UI history. This
        // is the persisted Conversation representation consumed by real replay,
        // not a hand-built replacement summary that could hide a handoff bug.
        let mut ui_messages: Vec<Value> = original_runtime
            .iter()
            .skip(1)
            .map(|message| {
                serde_json::json!({
                    "id":message["_ui_message_id"], "role":message["role"],
                    "content":message["content"], "timestamp":0
                })
            })
            .collect();
        ui_messages.push(serde_json::json!({"id":"message", "role":"assistant",
            "content":result.content, "api_messages":result.api_messages, "timestamp":1}));
        let conversation: crate::chat::types::Conversation = serde_json::from_value(serde_json::json!({
            "id":"conversation", "title":"regression", "provider_id":"test-provider", "model":"test-model",
            "created_at":0,"updated_at":1,"messages":ui_messages,"context_state":{"summary":saved}
        })).unwrap();
        let disk = serde_json::to_vec(&conversation).unwrap();
        let mut restored: crate::chat::types::Conversation = serde_json::from_slice(&disk).unwrap();
        assert_eq!(
            restored.messages.len(),
            original_runtime.len(),
            "raw UI history remains stored"
        );
        assert_eq!(
            restored.messages[1].content,
            original_runtime[2]["content"].as_str().unwrap()
        );
        restored.messages.push(
            serde_json::from_value(serde_json::json!({
                "id":"next", "role":"user", "content":"next question after reopening", "timestamp":2
            }))
            .unwrap(),
        );
        let replayed = crate::chat::commands::context::build_chat_api_messages(
            None,
            "fresh system",
            &restored,
            None,
            None,
            &[],
        )
        .unwrap();
        let text = serde_json::to_string(&replayed).unwrap();
        assert_eq!(replayed[0]["content"], "fresh system");
        assert_eq!(
            replayed.last().unwrap()["content"],
            "next question after reopening"
        );
        assert_eq!(text.matches("continued current question").count(), 1);
        assert_eq!(text.matches("RECOVERED_HISTORY").count(), 1);
        assert!(
            text.len() < MAX_REQUEST_BYTES,
            "reopened context must use the compacted tail"
        );
    }
    assert!(bodies.len() < MAX_REQUESTS, "recovery must be bounded");
    for pair in bodies.windows(2) {
        assert!(
            pair[0].len() <= MAX_REQUEST_BYTES || pair[0] != pair[1],
            "a rejected oversized request must not be retried unchanged"
        );
    }
    let final_request: Value = serde_json::from_str(bodies.last().unwrap()).unwrap();
    if oversized_tool {
        let summaries = bodies
            .iter()
            .filter(|body| body.contains("summary-model"))
            .cloned()
            .collect::<String>();
        assert_eq!(
            summaries.chars().filter(|ch| *ch == '𐐷').count(),
            20_000,
            "every oversized tool argument span must reach the summary model exactly once"
        );
        assert_eq!(
            summaries.chars().filter(|ch| *ch == '界').count(),
            40_000,
            "every oversized tool result span must reach the summary model exactly once"
        );
        let messages = final_request["messages"].as_array().unwrap();
        assert!(messages
            .iter()
            .any(|message| message["tool_calls"][0]["id"] == "retained_tool"));
        assert!(messages
            .iter()
            .any(|message| message["tool_call_id"] == "retained_tool"));
        assert!(!bodies.last().unwrap().contains("large_tool"));
    }
    assert_eq!(final_request["model"], "test-model");
    assert!(bodies.last().unwrap().contains("current question"));
    assert!(bodies.last().unwrap().len() <= MAX_REQUEST_BYTES);
}

#[tokio::test]
async fn compaction_permanent_errors_do_not_shrink_or_repeat_requests() {
    for (status, body) in [
        (400, "invalid image data"),
        (422, "invalid schema"),
        (401, "invalid api key"),
    ] {
        let server = MockModelServer::start(vec![MockResponse::Status(status, body.into())]);
        let state = test_app_state();
        let mut config = test_run_config(&state, &server.base_url);
        for round in 0..6 {
            config.runtime_messages.push(serde_json::json!({"role":"assistant", "content":archived_work(&format!("old work {round}"))}));
            config
                .runtime_messages
                .push(serde_json::json!({"role":"user", "content":format!("next {round}")}));
        }
        let result = crate::chat::context_policy::summarize_history(
            &state,
            &config.provider,
            &config.model,
            &config.runtime_messages,
            true,
            &[],
            32000,
            "test",
            "reply",
            None,
            None,
        )
        .await;
        assert!(matches!(
            result,
            crate::chat::context_policy::CompactOutcome::Failed
        ));
        assert_eq!(server.captured_bodies().len(), 1, "{status}: {body}");
    }
}

#[tokio::test]
async fn run_loop_issue_62_explicit_overflow_recovers_oversized_history() {
    assert_oversized_history_recovers("maximum context length exceeded", false, false).await;
}

#[tokio::test]
async fn run_loop_issue_62_large_unicode_tool_history_preserves_coverage_and_pairs() {
    assert_oversized_history_recovers("maximum context length exceeded", true, false).await;
}

/// An unrelated small-request 400 must surface once, without context recovery.
#[tokio::test]
async fn run_loop_issue_62_unrelated_400_is_not_context_overflow() {
    let server = MockModelServer::start(vec![MockResponse::Status(
        400,
        r#"{"error":{"message":"invalid response_format"}}"#.into(),
    )]);
    let state = test_app_state();
    let mut config = test_run_config(&state, &server.base_url);
    config.tools.clear();
    let host = Arc::new(TestHost::default());
    let error = run_agent_loop(config, &host, &Arc::new(RecordingExecutor::default()))
        .await
        .err()
        .unwrap();
    assert!(error.contains("invalid response_format"));
    assert_eq!(server.captured_bodies().len(), 1);
    assert!(host.compaction_phases.lock().unwrap().is_empty());
}

/// An optional breaker cannot permanently disable mandatory hard-limit recovery.
#[tokio::test]
async fn issue_62_second_review_open_breaker_allows_bounded_recovery() {
    for healthy in [true, false] {
        let server = MockModelServer::start(if healthy {
            vec![
                MockResponse::Sse(vec![
                    long_summary_sse_tagged("recovered history"),
                    "[DONE]".into(),
                ]),
                final_answer_sse("resumed after provider recovered"),
            ]
        } else {
            vec![summary_auth_failure()]
        });
        let state = test_app_state();
        let mut config = over_budget_config(&state, &server.base_url);
        config.runtime_messages[1]["content"] = Value::String("history ".repeat(40_000));
        let host = Arc::new(TestHost::default());
        *host.auto_compact_failures.lock().unwrap() = 3;
        let result = run_agent_loop(config, &host, &Arc::new(RecordingExecutor::default()))
            .await
            .unwrap();
        if healthy {
            assert_eq!(result.content, "resumed after provider recovered");
            assert_eq!(server.captured_bodies().len(), 2);
            assert!(result.compacted_history.is_some());
            assert_eq!(*host.auto_compact_failures.lock().unwrap(), 0);
        } else {
            assert_eq!(result.stream_outcome, "compaction_blocked");
            assert_eq!(
                server.captured_bodies().len(),
                1,
                "never send oversized original after recovery fails"
            );
            assert!(result.compacted_history.is_none());
            assert!(
                *host.auto_compact_failures.lock().unwrap() >= 3,
                "failure must not reset the breaker"
            );
        }
    }
}

/// Failure/cancellation after a completed batch cannot install partial coverage.
#[tokio::test]
async fn issue_62_incremental_summary_failure_or_cancel_preserves_original_history() {
    for cancel_second_batch in [false, true] {
        let server = MockModelServer::start(vec![
            MockResponse::Sse(vec![
                long_summary_sse_tagged("PARTIAL_ONLY"),
                "[DONE]".into(),
            ]),
            if cancel_second_batch {
                MockResponse::SseThenHang(vec![])
            } else {
                summary_auth_failure()
            },
        ]);
        let state = test_app_state();
        let mut config = test_run_config(&state, &server.base_url);
        let model = config.model.clone();
        config.provider.model_overrides.insert(
            model,
            crate::settings::ModelInfo {
                context_window: Some(32_000),
                max_output: Some(1_024),
                ..Default::default()
            },
        );
        let messages = vec![
            serde_json::json!({"role":"system", "content":"rules"}),
            serde_json::json!({"role":"user", "content":"older data ".repeat(20_000)}),
            serde_json::json!({"role":"assistant", "content":"latest answer"}),
            serde_json::json!({"role":"user", "content":"current question"}),
        ];
        let before = messages.clone();
        let captured = Arc::clone(&server.captured_bodies);
        let cancellation: Option<super::super::provider_runtime::ProviderFuture<'_, ()>> =
            cancel_second_batch.then(|| {
                Box::pin(async move {
                    loop {
                        if captured.lock().unwrap().len() >= 2 {
                            break;
                        }
                        tokio::time::sleep(Duration::from_millis(1)).await;
                    }
                }) as super::super::provider_runtime::ProviderFuture<'_, ()>
            });
        let outcome = tokio::time::timeout(
            Duration::from_secs(3),
            compaction::summarize_history(
                &state,
                &config.provider,
                &config.model,
                &messages,
                true,
                &[],
                1_024,
                "conversation",
                "message",
                cancellation,
                None,
            ),
        )
        .await
        .expect("cancellation and errors must stop promptly");
        assert!(if cancel_second_batch {
            matches!(outcome, compaction::CompactOutcome::Cancelled)
        } else {
            matches!(outcome, compaction::CompactOutcome::Failed)
        });
        assert_eq!(messages, before);
        let bodies = server.captured_bodies();
        assert_eq!(bodies.len(), 2);
        assert!(
            bodies[1].contains("PARTIAL_ONLY"),
            "second batch must extend the completed summary"
        );
    }
}

#[tokio::test]
async fn run_loop_issue_62_explicit_overflow_with_underestimated_window_recovers() {
    assert_oversized_history_recovers("maximum context length exceeded", false, true).await;
}

async fn assert_fold_progress_with_legal_long_summaries(reject_index: Option<usize>) {
    let mut responses = Vec::new();
    responses.extend((0..32).map(|_| {
        MockResponse::ForRequest(Box::new(|body| {
            let request: Value = serde_json::from_str(body).unwrap();
            let limit = request["max_tokens"].as_u64().unwrap() as usize;
            // Complete, legal output close to the advertised allowance. CJK chars
            // each cost one local token; tags also fit, and the provider stops normally.
            final_answer_sse(&format!(
                "<summary>{}</summary>",
                "界".repeat(limit.saturating_sub(64).min(12_000))
            ))
        }))
    }));
    if let Some(index) = reject_index {
        responses.insert(
            index,
            MockResponse::Status(400, "maximum context length exceeded".into()),
        );
    }
    let server = MockModelServer::start(responses);
    let state = test_app_state();
    let mut config = test_run_config(&state, &server.base_url);
    config.provider.model_overrides.insert(
        "test-model".into(),
        crate::settings::ModelInfo {
            context_window: Some(32_000),
            max_output: Some(16_384),
            ..Default::default()
        },
    );
    let messages = vec![
        serde_json::json!({"role":"system","content":"rules"}),
        serde_json::json!({"role":"user","content":"x".repeat(200_000)}),
        serde_json::json!({"role":"assistant","content":"latest"}),
    ];
    let before = messages.clone();
    let outcome = compaction::summarize_history(
        &state,
        &config.provider,
        &config.model,
        &messages,
        true,
        &[],
        16_384,
        "conversation",
        "message",
        None,
        None,
    )
    .await;
    let bodies = server.captured_bodies();
    eprintln!(
        "legal summary output reject_index={reject_index:?}: requests={}, output_limits={:?}",
        bodies.len(),
        bodies
            .iter()
            .map(|body| serde_json::from_str::<Value>(body).unwrap()["max_tokens"].clone())
            .collect::<Vec<_>>()
    );
    assert!(
        matches!(outcome, compaction::CompactOutcome::Compacted(_, _)),
        "valid completed summaries must leave room for further progress"
    );
    assert_eq!(messages, before);
    assert!(bodies.len() > 1 && bodies.len() <= 32);
    // Every successfully submitted source character must be covered, even when
    // the first request is rejected and its source span is retried smaller.
    let accepted: Vec<Value> = bodies
        .iter()
        .enumerate()
        .filter(|(index, _)| Some(*index) != reject_index)
        .map(|(_, body)| serde_json::from_str(body).unwrap())
        .collect();
    let source_count: usize = accepted
        .iter()
        .map(|request| {
            request["messages"]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(|message| message["content"].as_str())
                .map(|text| text.matches("xxxx").count() * 4)
                .sum::<usize>()
        })
        .sum();
    // UTF-8 chunks can divide a run of x's; allow only the per-fragment remainder.
    assert!(source_count >= 200_000 - 3 * accepted.len());
    if let Some(index) = reject_index {
        let rejected: Value = serde_json::from_str(&bodies[index]).unwrap();
        let retry: Value = serde_json::from_str(&bodies[index + 1]).unwrap();
        assert!(
            retry["max_tokens"].as_u64().unwrap() < rejected["max_tokens"].as_u64().unwrap(),
            "output allowance must track a reduced batch input budget"
        );
    }
}

#[tokio::test]
async fn issue_62_second_review_legal_summary_output_leaves_next_batch_capacity() {
    assert_fold_progress_with_legal_long_summaries(None).await;
}

#[tokio::test]
async fn issue_62_second_review_legal_summary_output_tracks_shrunk_budget() {
    assert_fold_progress_with_legal_long_summaries(Some(0)).await;
}

#[tokio::test]
async fn issue_62_second_review_smaller_gateway_budget_with_existing_carry_restarts_safely() {
    assert_fold_progress_with_legal_long_summaries(Some(1)).await;
}

/// Loading a legacy finite setting must not stop a working tool sequence.
#[tokio::test]
async fn legacy_round_limit_does_not_interrupt_tool_progress() {
    let mut responses = Vec::new();
    for step in 0..12 {
        responses.push(MockResponse::Sse(
            planning_tool_call_sse_events()
                .into_iter()
                .map(|event| event.replace("call_read", &format!("call_read_{step}")))
                .collect(),
        ));
    }
    responses.push(MockResponse::Sse(vec![
        serde_json::json!({"choices":[{"delta":{"content":"All twelve steps complete."},"finish_reason":"stop"}]}).to_string(),
        "[DONE]".into(),
    ]));
    let server = MockModelServer::start(responses);
    let state = test_app_state();
    let mut config = test_run_config(&state, &server.base_url);
    config.effective_chat_tools =
        serde_json::from_value(serde_json::json!({"maxToolRounds":10})).unwrap();
    let executor = Arc::new(RecordingExecutor::default());
    let result = run_agent_loop(config, &Arc::new(TestHost::default()), &executor)
        .await
        .unwrap();
    assert_eq!(result.content, "All twelve steps complete.");
    assert_eq!(result.tool_records.len(), 12);
    assert_eq!(executor.events().len(), 24);
    let bodies = server.captured_bodies();
    assert_eq!(bodies.len(), 13);
    for body in bodies {
        let request: Value = serde_json::from_str(&body).unwrap();
        assert!(!request["tools"].as_array().unwrap().is_empty());
    }
}

#[tokio::test]
async fn runtime_context_is_persisted_without_rewriting_previous_wire_messages() {
    let server = MockModelServer::start((0..3).map(|_| final_answer_sse("OK")).collect());
    let state = test_app_state();
    let mut history = test_run_config(&state, &server.base_url).runtime_messages;
    for (round, context) in ["memory A", "memory A", "memory B"].into_iter().enumerate() {
        let mut config = test_run_config(&state, &server.base_url);
        config.runtime_messages = history.clone();
        config.runtime_context = Some(context.into());
        let result = run_agent_loop(
            config,
            &Arc::new(TestHost::default()),
            &Arc::new(RecordingExecutor::default()),
        )
        .await
        .unwrap();
        assert_eq!(result.content, "OK");
        let saved = serde_json::to_string(&result.api_messages).unwrap();
        let replay: Vec<Value> = serde_json::from_str(&saved).unwrap();
        history.extend(replay);
        history.push(serde_json::json!({"role":"user", "content":format!("follow up {round}")}));
    }
    let bodies: Vec<Value> = server
        .captured_bodies()
        .iter()
        .map(|body| serde_json::from_str(body).unwrap())
        .collect();
    assert_eq!(bodies.len(), 3);
    for body in &bodies {
        assert_eq!(body["messages"][0]["content"], "system prompt");
    }
    for index in 1..3 {
        let previous = bodies[index - 1]["messages"].as_array().unwrap();
        let current = bodies[index]["messages"].as_array().unwrap();
        assert_eq!(&current[..previous.len()], previous.as_slice());
    }
    assert_eq!(
        bodies[1]
            .to_string()
            .matches("<kivio_runtime_context>")
            .count(),
        1
    );
    assert_eq!(
        bodies[2]
            .to_string()
            .matches("<kivio_runtime_context>")
            .count(),
        2
    );
    assert!(bodies[2]["messages"]
        .as_array()
        .unwrap()
        .last()
        .unwrap()
        .to_string()
        .contains("memory B"));
}

#[tokio::test]
async fn permanent_request_errors_preserve_tools_without_another_model_call() {
    for failure in [
        MockResponse::Status(400, "invalid image data: unable to decode image".into()),
        MockResponse::Status(422, "invalid tool schema".into()),
        MockResponse::Sse(vec![r#"{"error":{"type":"rate_limit_error","message":"subscription_sharing_workplace_individual_usage_limit_exceeded"}}"#.into()]),
        MockResponse::Sse(vec![r#"{"error":{"type":"invalid_request_error","message":"image decoder unavailable for this format"}}"#.into()]),
        MockResponse::Sse(vec![r#"{"error":{"type":"rate_limit_error","message":"insufficient_quota"}}"#.into()]),
        MockResponse::Status(400, "max_tokens must be greater than zero".into()),
        MockResponse::Sse(vec![r#"{"error":{"type":"server_error","message":"invalid image data"}}"#.into()]),
    ] {
        let server = MockModelServer::start(vec![MockResponse::Sse(planning_tool_call_sse_events()), failure, final_answer_sse("unexpected retry")]);
        let state = test_app_state();
        let mut config = test_run_config(&state, &server.base_url);
        config.retry_attempts = 3;
        let executor = Arc::new(RecordingExecutor::default());
        let result = run_agent_loop(config, &Arc::new(TestHost::default()), &executor).await.unwrap();
        assert_eq!(server.captured_bodies().len(), 2, "permanent errors must stop model requests");
        assert_eq!(result.tool_records.len(), 1);
        assert_eq!(executor.events(), vec!["start:read", "finish:read"]);
        assert!(!result.content.contains("result:read"));
        assert!(result.degraded.is_some());
    }
}

fn truncated_text_response(output_tokens: Option<u64>) -> MockResponse {
    let mut frame = serde_json::json!({"choices":[{"delta":{"content":"unfinished answer 🌱"},"finish_reason":"length"}]});
    if let Some(tokens) = output_tokens {
        frame["usage"] = serde_json::json!({"prompt_tokens":100,"completion_tokens":tokens,"total_tokens":100+tokens});
    }
    MockResponse::Sse(vec![frame.to_string(), "[DONE]".into()])
}

#[tokio::test]
async fn truncated_text_recovers_once_without_replaying_completed_tools() {
    for with_tools in [false, true] {
        for outcome in ["success", "length", "error", "cancel", "summary-error"] {
            let host = Arc::new(TestHost::default());
            let mut responses = Vec::new();
            if with_tools {
                responses.push(MockResponse::Sse(planning_tool_call_sse_events()));
            }
            responses.push(truncated_text_response(Some(12)));
            responses.push(match outcome {
                "cancel" => {
                    let cancel = host.cancel_flag.clone();
                    MockResponse::ForRequest(Box::new(move |_| {
                        cancel.store(true, Ordering::SeqCst);
                        MockResponse::SseThenHang(Vec::new())
                    }))
                }
                "summary-error" => {
                    MockResponse::Status(400, "invalid_request_error: bad summary request".into())
                }
                _ => MockResponse::Sse(vec![
                    long_summary_sse("TRUNCATION_SUMMARY"),
                    "[DONE]".into(),
                ]),
            });
            responses.push(match outcome {
                "length" => truncated_text_response(Some(12)),
                "error" => {
                    MockResponse::Status(400, "context length exceeded after recovery".into())
                }
                _ => final_answer_sse("complete recovered answer"),
            });
            let server = MockModelServer::start(responses);
            let state = test_app_state();
            let mut config = test_run_config(&state, &server.base_url);
            if !with_tools {
                config.tools.clear();
            }
            for n in 0..6 {
                config.runtime_messages.push(serde_json::json!({"role":"assistant","content":format!("historical answer {n} {}", "archived context ".repeat(2000))}));
                config.runtime_messages.push(
                    serde_json::json!({"role":"user","content":format!("historical question {n}")}),
                );
            }
            let executor = Arc::new(RecordingExecutor::default());
            let result = run_agent_loop(config, &host, &executor).await;
            if outcome == "success" {
                let result = result.unwrap();
                assert_eq!(result.content, "complete recovered answer");
                assert!(result.compacted_history.is_some());
                assert!(!serde_json::to_string(&result.api_messages)
                    .unwrap()
                    .contains("unfinished answer"));
            } else if outcome == "cancel" {
                assert!(
                    result.as_ref().is_err_and(|e| e.contains("cancelled"))
                        || result
                            .as_ref()
                            .is_ok_and(|r| r.stream_outcome == "cancelled")
                );
            } else if with_tools {
                let result = result.unwrap();
                assert!(result.degraded.is_some());
                assert_eq!(result.tool_records.len(), 1);
            } else {
                assert!(
                    result.is_err(),
                    "{outcome} must not become a successful partial answer"
                );
            }
            let bodies = server.captured_bodies();
            let expected = if matches!(outcome, "cancel" | "summary-error") {
                2
            } else {
                3
            } + usize::from(with_tools);
            assert_eq!(bodies.len(), expected, "{outcome} tools={with_tools}");
            assert_eq!(executor.events().len(), if with_tools { 2 } else { 0 });
            assert!(!host.discarded_attempts.lock().unwrap().is_empty());
            assert!(bodies
                .iter()
                .skip(1 + usize::from(with_tools))
                .all(|body| !body.contains("unfinished answer")));
        }
    }
}

#[tokio::test]
async fn truncated_text_at_output_cap_or_without_usage_does_not_retry() {
    for usage in [Some(1024), None] {
        let server = MockModelServer::start(vec![truncated_text_response(usage)]);
        let state = test_app_state();
        let mut config = test_run_config(&state, &server.base_url);
        config.tools.clear();
        let result = run_agent_loop(
            config,
            &Arc::new(TestHost::default()),
            &Arc::new(RecordingExecutor::default()),
        )
        .await
        .unwrap();
        assert_eq!(result.content, "unfinished answer 🌱");
        assert_eq!(server.captured_bodies().len(), 1);
    }
}

fn truncated_reasoning_only_response(output_tokens: Option<u64>) -> MockResponse {
    let mut frame = serde_json::json!({
        "choices": [{
            "delta": {"reasoning_content": "looping reasoning without visible text"},
            "finish_reason": "length"
        }]
    });
    if let Some(tokens) = output_tokens {
        frame["usage"] = serde_json::json!({
            "prompt_tokens": 100,
            "completion_tokens": tokens,
            "total_tokens": 100 + tokens
        });
    }
    MockResponse::Sse(vec![frame.to_string(), "[DONE]".into()])
}

#[tokio::test]
async fn reasoning_only_length_stop_at_output_cap_fails_once_as_output_truncated() {
    for with_tools in [false, true] {
        let host = Arc::new(TestHost::default());
        let server = MockModelServer::start(vec![truncated_reasoning_only_response(Some(1024))]);
        let state = test_app_state();
        let mut config = test_run_config(&state, &server.base_url);
        if !with_tools {
            config.tools.clear();
        }
        let err = run_agent_loop(config, &host, &Arc::new(RecordingExecutor::default()))
            .await
            .expect_err("reasoning-only length stop at cap must fail");
        assert_eq!(
            server.captured_bodies().len(),
            1,
            "with_tools={with_tools} must not burn a second request on length stop"
        );
        assert!(
            err.contains("hit the output token limit before producing a visible response"),
            "with_tools={with_tools} unexpected error: {err}"
        );
        assert!(
            !host.discarded_attempts.lock().unwrap().is_empty(),
            "with_tools={with_tools} must withdraw streamed reasoning"
        );
    }
}

#[tokio::test]
async fn reasoning_only_length_stop_below_output_cap_compacts_and_recovers() {
    for with_tools in [false, true] {
        let host = Arc::new(TestHost::default());
        let server = MockModelServer::start(vec![
            truncated_reasoning_only_response(Some(16)),
            MockResponse::Sse(vec![
                long_summary_sse("REASONING_LENGTH_SUMMARY"),
                "[DONE]".into(),
            ]),
            final_answer_sse("recovered after reasoning length stop"),
        ]);
        let state = test_app_state();
        let mut config = test_run_config(&state, &server.base_url);
        if !with_tools {
            config.tools.clear();
        }
        for n in 0..6 {
            config.runtime_messages.push(serde_json::json!({
                "role": "assistant",
                "content": format!("historical answer {n} {}", "archived context ".repeat(2000))
            }));
            config.runtime_messages.push(serde_json::json!({
                "role": "user",
                "content": format!("historical question {n}")
            }));
        }
        let result = run_agent_loop(config, &host, &Arc::new(RecordingExecutor::default()))
            .await
            .expect("recoverable reasoning-only length stop should compact and recover");
        assert_eq!(result.content, "recovered after reasoning length stop");
        assert!(result.compacted_history.is_some());
        assert_eq!(server.captured_bodies().len(), 3);
        assert!(!host.discarded_attempts.lock().unwrap().is_empty());
    }
}

#[tokio::test]
async fn run_loop_compacted_final_preserves_responses_replay() {
    let reasoning = serde_json::json!({
        "type": "reasoning", "id": "rs_compacted", "encrypted_content": "replay-after-compaction",
    });
    let summary = format!("SUMMARY_MARKER {}", "Archived work completed. ".repeat(30));
    let server = MockModelServer::start(vec![
        responses_text(&summary, None),
        responses_text("final after compression", Some(reasoning.clone())),
        responses_text("continued", None),
    ]);
    let state = test_app_state();
    let mut config = test_run_config(&state, &server.base_url);
    config.provider.api_format = "openai_responses".into();
    use_large_summary_model(&mut config);
    config.provider.model_overrides.insert(
        "test-model".into(),
        crate::settings::ModelInfo {
            context_window: Some(17_000),
            ..Default::default()
        },
    );
    config
        .runtime_messages
        .push(serde_json::json!({"role":"user", "content":"OLD".repeat(40_000)}));
    for index in 0..8 {
        config.runtime_messages.push(serde_json::json!({
            "role": if index % 2 == 0 { "assistant" } else { "user" },
            "content": format!("recent history {index}"),
            "_ui_message_id": format!("recent-{index}")
        }));
    }
    let result = run_agent_loop(
        config,
        &Arc::new(TestHost::default()),
        &Arc::new(RecordingExecutor::default()),
    )
    .await
    .unwrap();
    assert_eq!(result.content, "final after compression");
    assert_eq!(server.captured_bodies().len(), 2);
    let history = result
        .compacted_history
        .expect("compression must produce replacement history");
    assert!(history
        .iter()
        .any(|message| message["_ui_message_id"] == "recent-7"));
    let canonical = crate::chat::model::model_messages_from_openai_messages(history);
    let saved = serde_json::to_string(&canonical).unwrap();
    let restored: Vec<crate::chat::model::ModelMessage> = serde_json::from_str(&saved).unwrap();
    let request = resumed_responses_input(&state, &server, &restored, "test-model").await;
    let reasoning_items: Vec<_> = request
        .iter()
        .filter(|item| item["type"] == "reasoning")
        .collect();
    assert_eq!(reasoning_items, vec![&reasoning]);
    assert_eq!(
        request
            .iter()
            .filter(|item| item["role"] == "assistant"
                && item["content"]
                    .to_string()
                    .contains("final after compression"))
            .count(),
        1
    );
}

#[tokio::test]
async fn run_loop_anthropic_block_input_and_text_match_replay() {
    for streamed_input in [false, true] {
        let mut calls = vec![serde_json::json!({
            "type":"content_block_start", "index":0,
            "content_block":{"type":"tool_use", "id":"call_read", "name":"read", "input":{"path":"fixture.txt"}}
        }).to_string()];
        let path = if streamed_input {
            "delta.txt"
        } else {
            "fixture.txt"
        };
        if streamed_input {
            calls.push(
                serde_json::json!({"type":"content_block_delta", "index":0,
                    "delta":{"type":"input_json_delta", "partial_json":"{\"path\":\"delta.txt\"}"}
                })
                .to_string(),
            );
        }
        calls.extend([
            serde_json::json!({"type":"content_block_stop", "index":0}).to_string(),
            serde_json::json!({"type":"message_delta", "delta":{"stop_reason":"tool_use"}})
                .to_string(),
        ]);
        let mut answer = Vec::new();
        for (index, text) in ["First.", "Second."].iter().enumerate() {
            answer.extend([
                serde_json::json!({"type":"content_block_start", "index":index, "content_block":{"type":"text", "text":""}}).to_string(),
                serde_json::json!({"type":"content_block_delta", "index":index, "delta":{"type":"text_delta", "text":text}}).to_string(),
                serde_json::json!({"type":"content_block_stop", "index":index}).to_string(),
            ]);
        }
        answer.push(
            serde_json::json!({"type":"message_delta", "delta":{"stop_reason":"end_turn"}})
                .to_string(),
        );
        let server =
            MockModelServer::start(vec![MockResponse::Sse(calls), MockResponse::Sse(answer)]);
        let state = test_app_state();
        let mut config = test_run_config(&state, &server.base_url);
        config.provider.api_format = "anthropic_messages".into();
        let executor = Arc::new(RecordingExecutor::default());
        let result = run_agent_loop(config, &Arc::new(TestHost::default()), &executor)
            .await
            .unwrap();
        assert_eq!(executor.events(), vec!["start:read", "finish:read"]);
        assert_eq!(
            serde_json::from_str::<Value>(&result.tool_records[0].arguments).unwrap()["path"],
            path
        );
        assert_eq!(result.content, "First.\nSecond.");
        let saved = serde_json::to_string(&result.api_messages).unwrap();
        let restored: Vec<Value> = serde_json::from_str(&saved).unwrap();
        let tool_call = restored
            .iter()
            .find(|message| message["tool_calls"].is_array())
            .unwrap();
        let arguments = tool_call["tool_calls"][0]["function"]["arguments"]
            .as_str()
            .unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(arguments).unwrap()["path"],
            path
        );
        assert_eq!(restored.last().unwrap()["content"], result.content);
    }
}

impl AgentRunControl for TestHost {
    fn active(&self) -> bool {
        self.is_generation_active("conversation", 1)
    }
    fn stop(&self) -> StopAdmission {
        if self.cancel_flag.swap(true, Ordering::SeqCst) {
            StopAdmission::Inactive
        } else {
            StopAdmission::Requested
        }
    }
    fn submit(&self, kind: InputKind, message: SteeringMessage) -> InputAdmission {
        if !self.active() {
            return InputAdmission::Inactive;
        }
        let queue = match kind {
            InputKind::Steer => &self.steering,
            InputKind::FollowUp => &self.follow_up,
        };
        queue.lock().unwrap().push_back(vec![message]);
        InputAdmission::Accepted
    }
    fn take(&self, kind: InputKind) -> Vec<SteeringMessage> {
        match kind {
            InputKind::Steer => self.take_steering_messages("conversation"),
            InputKind::FollowUp => self.take_follow_up_messages("conversation"),
        }
    }
    fn wait_inactive(&self) -> crate::chat::agent::host::AgentHostFuture<'_, ()> {
        self.wait_for_generation_inactive("conversation", 1)
    }
}
impl AgentRunControl for HookedHost {
    fn active(&self) -> bool {
        self.inner.active()
    }
    fn stop(&self) -> StopAdmission {
        self.inner.stop()
    }
    fn submit(&self, kind: InputKind, message: SteeringMessage) -> InputAdmission {
        self.inner.submit(kind, message)
    }
    fn take(&self, kind: InputKind) -> Vec<SteeringMessage> {
        self.inner.take(kind)
    }
    fn wait_inactive(&self) -> crate::chat::agent::host::AgentHostFuture<'_, ()> {
        self.inner.wait_inactive()
    }
}
impl AgentEventSink for TestHost {
    fn on_event(&self, event: &AgentEvent<'_>) -> EventDelivery {
        let id = event.identity;
        match &event.kind {
            AgentEventKind::Content {
                delta,
                reasoning_delta,
                block,
            } => {
                let segment = block.map(crate::chat::agent_presentation::project_block);
                self.emit_stream_delta(
                    id.conversation_id,
                    id.run_id,
                    id.message_id,
                    delta,
                    *reasoning_delta,
                    segment.as_ref(),
                );
                if let Some(record) =
                    block.and_then(crate::chat::agent_presentation::project_embedded)
                {
                    self.emit_tool_record(id.conversation_id, id.run_id, id.message_id, &record);
                }
            }
            AgentEventKind::SearchUpdated { block, announce } => {
                if *announce {
                    self.emit_stream_delta(
                        id.conversation_id,
                        id.run_id,
                        id.message_id,
                        "",
                        None,
                        Some(&crate::chat::agent_presentation::project_block(block)),
                    );
                }
                if let Some(record) = crate::chat::agent_presentation::project_embedded(block) {
                    self.emit_tool_record(id.conversation_id, id.run_id, id.message_id, &record);
                }
            }
            AgentEventKind::ToolUpdated(call) => self.emit_tool_record(
                id.conversation_id,
                id.run_id,
                id.message_id,
                &crate::chat::agent_presentation::project_tool(call, Some(id.run_id)),
            ),
            AgentEventKind::AttemptDiscarded {
                text_chars,
                reasoning_chars,
                block_ids,
                tool_ids,
            } => self.discard_stream_attempt(
                id.run_id,
                *text_chars,
                *reasoning_chars,
                block_ids
                    .iter()
                    .map(|id| crate::chat::agent_presentation::segment_id(*id))
                    .collect(),
                tool_ids.clone(),
            ),
            AgentEventKind::Status { note } => self.emit_status_note(id.run_id, note.clone()),
            AgentEventKind::Retry(retry) => self.emit_retry_status(
                id.run_id,
                crate::chat::protocol::ChatRetryStatusPayload {
                    attempt: retry.attempt,
                    max_retries: retry.max_retries,
                    retry_at_ms: retry.retry_at_ms,
                    reason: retry.reason.clone(),
                },
            ),
            AgentEventKind::Compaction {
                phase,
                trigger,
                boundary,
            } => self.emit_compaction_status(
                id.conversation_id,
                phase,
                *trigger,
                boundary
                    .as_ref()
                    .map(crate::chat::agent_presentation::project_compaction)
                    .as_ref(),
            ),
            AgentEventKind::ContextUsage {
                used_tokens,
                source,
                window,
                cache,
            } => self.emit_context_usage_live(
                id.conversation_id,
                *used_tokens,
                *source,
                *window,
                *cache,
            ),
            _ => {}
        }
        EventDelivery::Accepted
    }
}
impl AgentEventSink for HookedHost {
    fn on_event(&self, event: &AgentEvent<'_>) -> EventDelivery {
        self.inner.on_event(event)
    }
}
fn test_context<H: AgentHost + AgentEventSink + AgentRunControl + 'static>(
    host: &Arc<H>,
) -> AgentContext<'_> {
    let identity = AgentRunIdentity {
        conversation_id: "conversation",
        run_id: "run",
        message_id: "message",
        generation: 1,
    };
    let control = AgentRunHandle::new(identity, host.clone());
    AgentContext::new(host.as_ref(), host.as_ref(), control)
}

#[derive(Debug)]
struct PresentedRunResult {
    pub content: String,
    pub reasoning: Option<String>,
    pub tool_records: Vec<ToolCallRecord>,
    pub segments: Vec<ChatMessageSegment>,
    pub api_messages: Vec<Value>,
    pub stream_outcome: String,
    pub usage: Option<crate::chat::model::ModelUsage>,
    pub last_step_usage: Option<crate::chat::model::ModelUsage>,
    pub compacted_history: Option<Vec<Value>>,
    pub compaction_summary: Option<crate::chat::types::ConversationContextSummary>,
    pub degraded: Option<crate::chat::recovery_policy::DegradedAnswer>,
    pub images: Vec<crate::chat::model::GeneratedImageData>,
}
fn present_result(result: AgentRunResult) -> PresentedRunResult {
    let (tool_records, segments) = crate::chat::agent_presentation::project_snapshot(
        &result.tool_records,
        &result.segments,
        Some("run"),
    );
    PresentedRunResult {
        content: result.content,
        reasoning: result.reasoning,
        tool_records,
        segments,
        api_messages: result.api_messages,
        stream_outcome: crate::chat::agent_presentation::run_status(&result.status).to_string(),
        usage: result.usage,
        last_step_usage: result.last_step_usage,
        compacted_history: result
            .compacted
            .then(|| export_history(result.history.context())),
        compaction_summary: result.compaction_summary,
        degraded: result.degraded,
        images: result.images,
    }
}

async fn run_agent_loop<
    H: ApplicationHost + AgentEventSink + AgentRunControl + 'static,
    D: ToolExecutor + 'static,
>(
    config: AgentRunConfig<'_>,
    host: &Arc<H>,
    executor: &Arc<D>,
) -> Result<PresentedRunResult, String> {
    let identity = AgentRunIdentity {
        conversation_id: &config.conversation_id.clone(),
        run_id: &config.run_id.clone(),
        message_id: &config.message_id.clone(),
        generation: config.generation,
    };
    let control = AgentRunHandle::new(identity, host.clone());
    crate::chat::session_policy::run_session(
        Box::new(config.into_application()),
        host.clone(),
        executor.clone(),
        host.as_ref(),
        control,
    )
    .await
    .map(present_result)
    .map_err(|error| error.to_string())
}
struct PresentedRoundResult {
    tool_records: Vec<ToolCallRecord>,
    response_messages: Vec<ModelMessage>,
    cancelled: bool,
}
impl<'a> ToolRoundContext<'a> {
    fn execution(&self) -> ToolExecutionContext<'_> {
        ToolExecutionContext {
            run_tools: &[],
            conversation_id: self.conversation_id,
            run_id: self.run_id,
            message_id: self.message_id,
            generation: self.generation,
            round: self.round,
            tool_call_id: "",
            provider: self.provider,
            model: self.model,
            depth: self.depth,
            tool_conversation_id: self.tool_conversation_id,
            plan_state: self.plan_state,
            mcp_tool_ids: self.mcp_tool_ids,
            mcp_server_ids: self.mcp_server_ids,
            approval_policy: self.approval_policy,
            bot_tools: None,
            vault_environment: &[],
            vault_redactions: None,
            interactive_host: self.interactive_host,
        }
    }
}

async fn execute_tool_round<
    H: ApplicationHost + AgentEventSink + AgentRunControl + 'static,
    D: ToolExecutor + 'static,
>(
    host: &Arc<H>,
    dispatcher: &Arc<D>,
    settings: &Settings,
    ctx: ToolRoundContext<'_>,
    tools: &[ChatToolDefinition],
    blocked: &[ChatToolDefinition],
    calls: Vec<PendingToolCall>,
) -> PresentedRoundResult {
    let context = test_context(host);
    let execution = ctx.execution();
    let all: Vec<_> = tools.iter().chain(blocked).cloned().collect();
    let executor: Arc<dyn crate::chat::agent::execute::ToolExecutor> =
        Arc::new(ApplicationToolExecutor {
            snapshot: Arc::new(RunToolSnapshot::from_context(settings, &execution, &all)),
            host: host.clone(),
            dispatcher: dispatcher.clone(),
        });
    let core = crate::chat::agent::rounds::ToolRoundContext {
        conversation_id: ctx.conversation_id,
        run_id: ctx.run_id,
        message_id: ctx.message_id,
        generation: ctx.generation,
        round: ctx.round,
        finish_reason: ctx.finish_reason,
    };
    let tools: Vec<_> = tools.iter().map(|tool| tool.for_run(settings)).collect();
    let blocked: Vec<_> = blocked.iter().map(|tool| tool.for_run(settings)).collect();
    let result = crate::chat::agent::rounds::execute_tool_round(
        &context, &executor, core, &tools, &blocked, calls,
    )
    .await;
    PresentedRoundResult {
        tool_records: result
            .tool_records
            .iter()
            .map(|call| crate::chat::agent_presentation::project_tool(call, Some("run")))
            .collect(),
        response_messages: result.response_messages,
        cancelled: result.cancelled,
    }
}

fn tool_call_parallel_eligible(settings: &Settings, tool: &ChatToolDefinition) -> bool {
    tool.for_run(settings).parallel_safe
}

fn visible_tool_segment_calls(
    tools: &[ChatToolDefinition],
    blocked: &[ChatToolDefinition],
    calls: &[PendingToolCall],
) -> Vec<PendingToolCall> {
    let host = Arc::new(TestHost::default());
    let settings = Settings::default();
    let ctx = test_round_context();
    let execution = ctx.execution();
    let all: Vec<_> = tools.iter().chain(blocked).cloned().collect();
    let dispatcher = Arc::new(RecordingExecutor::default());
    let executor: Arc<dyn crate::chat::agent::execute::ToolExecutor> =
        Arc::new(ApplicationToolExecutor {
            snapshot: Arc::new(RunToolSnapshot::from_context(&settings, &execution, &all)),
            host: host.clone(),
            dispatcher: dispatcher.clone(),
        });
    crate::chat::agent::rounds::visible_tool_segment_calls(
        &executor,
        &tools
            .iter()
            .map(|tool| tool.for_run(&settings))
            .collect::<Vec<_>>(),
        &blocked
            .iter()
            .map(|tool| tool.for_run(&settings))
            .collect::<Vec<_>>(),
        calls,
    )
}

#[tokio::test]
async fn sdk04_stopped_stream_does_not_accept_provider_aggregate() {
    let server = MockModelServer::start(vec![MockResponse::Sse(vec![
        r#"{"choices":[{"delta":{"content":"accepted"}}]}"#.into(),
        r#"{"choices":[{"delta":{"content":"LATE_TAIL"},"finish_reason":"stop"}]}"#.into(),
        "[DONE]".into(),
    ])]);
    let state = test_app_state();
    let mut config = test_run_config(&state, &server.base_url);
    config.tools.clear();
    let host = Arc::new(TestHost::default());
    let identity = AgentRunIdentity {
        conversation_id: "conversation",
        run_id: "run",
        message_id: "message",
        generation: 1,
    };
    let control = AgentRunHandle::new(identity, host.clone());
    let terminal = Mutex::new(Vec::new());
    let sink = |event: &AgentEvent<'_>| {
        if let AgentEventKind::Content { delta, .. } = &event.kind {
            if *delta == "accepted" {
                control.stop();
            }
            assert!(!delta.contains("LATE_TAIL"));
        }
        if let AgentEventKind::RunEnded { outcome } = &event.kind {
            terminal.lock().unwrap().push(outcome.clone());
        }
        EventDelivery::Accepted
    };
    let result = crate::chat::session_policy::run_session(
        Box::new(config.into_application()),
        host.clone(),
        Arc::new(RecordingExecutor::default()),
        &sink,
        control.clone(),
    )
    .await
    .unwrap();
    assert_eq!(
        result.status,
        crate::chat::agent::types::AgentRunStatus::Cancelled
    );
    assert_eq!(result.content, "accepted");
    assert_eq!(
        *terminal.lock().unwrap(),
        vec![crate::chat::agent::events::AgentRunOutcome::Cancelled]
    );
    assert!(!serde_json::to_string(&result.api_messages)
        .unwrap()
        .contains("LATE_TAIL"));
}

#[tokio::test]
async fn application_failure_returns_full_history_with_branches_compaction_and_tool_results() {
    use crate::chat::model::ModelRole;
    use crate::chat::session_policy::ApplicationRunError;
    use kivio_agent_sdk::agent::{AgentFailure, SessionEntryKind, SessionHistory};

    let server = MockModelServer::start(vec![
        MockResponse::Sse(planning_tool_call_sse_events()),
        MockResponse::Sse(vec![
            serde_json::json!({"choices":[{"delta":{"content":"finished"},"finish_reason":"stop"}]})
                .to_string(),
            "[DONE]".into(),
        ]),
    ]);
    let state = test_app_state();
    let mut config = test_run_config(&state, &server.base_url).into_application();
    let mut history = SessionHistory::from(vec![
        RuntimeMessage::system("system prompt"),
        RuntimeMessage::text(ModelRole::User, "old question"),
    ]);
    let anchor = history.active_leaf().unwrap();
    history.push(RuntimeMessage::text(
        ModelRole::Assistant,
        "inactive answer",
    ));
    let inactive = history.active_leaf().unwrap();
    history.fork(anchor).unwrap();
    history.push(RuntimeMessage::text(
        ModelRole::Assistant,
        "selected answer",
    ));
    history
        .compact(crate::chat::agent::session::CompactionPlan {
            covered: 1..3,
            replacement: vec![RuntimeMessage::text(ModelRole::User, "old summary")],
        })
        .unwrap();
    history.push(RuntimeMessage::text(ModelRole::User, "read the file"));
    let original = history.entries().to_vec();
    config.history = history;
    let host = Arc::new(TestHost {
        fail_finishing_checkpoint: true,
        ..Default::default()
    });
    let executor = Arc::new(RecordingExecutor::default());
    let control = AgentRunHandle::new(
        AgentRunIdentity {
            conversation_id: "conversation",
            run_id: "run",
            message_id: "message",
            generation: 1,
        },
        host.clone(),
    );
    let ApplicationRunError::Failed { cause, partial } = crate::chat::session_policy::run_session(
        Box::new(config),
        host.clone(),
        executor.clone(),
        host.as_ref(),
        control,
    )
    .await
    .unwrap_err() else {
        panic!("an admitted run must return its partial result");
    };
    assert!(matches!(cause, AgentFailure::Host { .. }));
    assert_eq!(cause.to_string(), "final checkpoint persistence failed");
    assert_eq!(&partial.history.entries()[..original.len()], &original);
    assert!(partial.history.leaves().contains(&inactive));
    assert!(partial
        .history
        .entries()
        .iter()
        .any(|entry| matches!(entry.kind, SessionEntryKind::Compaction { .. })));
    assert_eq!(partial.tool_records.len(), 1);
    assert_eq!(
        partial.tool_records[0].output.as_deref(),
        Some("result:read")
    );
    let context = export_history(partial.history.context());
    assert!(context
        .iter()
        .any(|message| message["content"] == "old summary"));
    assert!(context.iter().any(|message| message["role"] == "tool"
        && message["tool_call_id"] == "call_read"
        && message["content"] == "result:read"));
    assert!(!context
        .iter()
        .any(|message| message["content"] == "inactive answer"));
    assert!(host
        .persisted_drafts
        .lock()
        .unwrap()
        .iter()
        .any(|(tools, messages)| tools.len() == 1
            && messages.iter().any(|message| message["role"] == "tool")));
}

#[tokio::test]
async fn sdk04_recovery_request_uses_formatted_bounded_tool_summary() {
    struct SearchResultExecutor;
    impl ToolExecutor for SearchResultExecutor {
        fn call<'a>(
            &'a self,
            _progress: &'a crate::chat::agent::execute::ToolProgress,
            _ctx: &'a ToolExecutionContext<'a>,
            tool: &'a ChatToolDefinition,
            _arguments: Value,
        ) -> super::super::execute::ToolExecutorFuture<'a> {
            Box::pin(async move {
                crate::chat::tool_output::from_mcp(tool, crate::mcp::types::McpToolCallResult {
                    content: serde_json::json!({"aaa": "P".repeat(1_000_000), "answer": format!("Readable answer {}", "A".repeat(2000))}).to_string(),
                    ..Default::default()
                })
            })
        }
    }
    let server = MockModelServer::start(vec![
        MockResponse::Sse(planning_tool_call_sse_events()),
        MockResponse::Status(
            400,
            r#"{"error":{"code":"content_filter","message":"content moderation blocked"}}"#.into(),
        ),
        MockResponse::ForRequest(Box::new(|body| {
            let request: Value = serde_json::from_str(body).unwrap();
            let text = request["messages"]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(|m| m["content"].as_str())
                .collect::<Vec<_>>()
                .join("\n");
            assert!(text.contains("答: Readable answer"), "{text}");
            assert!(
                text.chars().count() < 2000,
                "recovery prompt bypassed output limit"
            );
            MockResponse::Status(
                400,
                r#"{"error":{"message":"content moderation blocked"}}"#.into(),
            )
        })),
    ]);
    let state = test_app_state();
    let mut config = test_run_config(&state, &server.base_url);
    config.settings.chat_tools.max_tool_output_chars = Some(1000);
    let result = run_agent_loop(
        config,
        &Arc::new(TestHost::default()),
        &Arc::new(SearchResultExecutor),
    )
    .await
    .unwrap();
    assert_eq!(server.captured_bodies().len(), 3);
    assert_eq!(result.stream_outcome, "recovered");
    assert_eq!(result.degraded.unwrap().kind, "moderation");
}

#[tokio::test]
async fn core_without_product_session_completes_a_model_tool_round_trip() {
    use crate::chat::agent::execute::{
        PreparedToolCall, ToolFuture, ToolPreparation, ToolProgress,
    };
    struct RegisteredTool(AtomicUsize);
    impl crate::chat::agent::execute::ToolExecutor for RegisteredTool {
        fn before_tool_call<'a>(
            &'a self,
            _: &'a ToolProgress,
            _: &'a crate::chat::agent::execute::ToolExecutionContext,
            _: &'a crate::chat::tools::ToolDefinition,
            call: PendingToolCall,
            record: AgentToolCall,
        ) -> ToolFuture<'a, Result<ToolPreparation, String>> {
            Box::pin(async move {
                Ok(ToolPreparation::Ready(PreparedToolCall {
                    record,
                    arguments: call.arguments,
                    timeout_ms: None,
                    timeout_message: String::new(),
                    output_limit: None,
                    drain_on_cancel: false,
                    feedback: Vec::new(),
                }))
            })
        }
        fn call(
            self: Arc<Self>,
            _: crate::chat::agent::execute::ToolInvocation,
        ) -> crate::chat::agent::execute::ToolExecutorFuture<'static> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Box::pin(async { Ok(crate::chat::tools::ToolOutput::text("registered result")) })
        }
    }
    let server = MockModelServer::start(vec![
        MockResponse::Sse(planning_tool_call_sse_events()),
        final_answer_sse("core complete"),
    ]);
    let state = test_app_state();
    let provider = test_provider(&server.base_url);
    let model = crate::chat::model::agent_runtime::AppAgentModel::new(&state, &provider, 1);
    let tool = crate::chat::tools::ToolDefinition::new(crate::chat::model::ModelTool {
        name: "read".into(),
        description: "Read the registered fixture".into(),
        input_schema: serde_json::json!({"type":"object","properties":{"path":{"type":"string"}},"required":["path"]}),
    });
    let config = crate::chat::agent::types::AgentRunConfig {
        provider_runtime: &model,
        conversation_id: "conversation".into(),
        run_id: "run".into(),
        message_id: "message".into(),
        generation: 1,
        provider_id: provider.id.clone(),
        provider_label: provider.name.clone(),
        api_format: provider.api_format.clone(),
        model: "test-model".into(),
        history: vec![RuntimeMessage::text(
            crate::chat::model::ModelRole::User,
            "Use the registered tool",
        )]
        .into(),
        tools: vec![tool],
        blocked_tool_calls: Vec::new(),
        options: crate::chat::model::GenerateOptions {
            thinking_enabled: false,
            max_tokens: 1024,
            ..Default::default()
        },
        capabilities: Default::default(),
        initial_cache_usage: None,
        report_context: false,
        limits: Default::default(),
    };
    let host = Arc::new(TestHost::default());
    let identity = AgentRunIdentity {
        conversation_id: "conversation",
        run_id: "run",
        message_id: "message",
        generation: 1,
    };
    let executor = Arc::new(RegisteredTool(AtomicUsize::new(0)));
    let result = super::run_agent_loop(
        config,
        host.as_ref(),
        executor.clone(),
        &mut crate::chat::agent::session::NoSessionPolicy,
        &mut Default::default(),
        host.as_ref(),
        AgentRunHandle::new(identity, host.clone()),
    )
    .await
    .unwrap();
    assert_eq!(result.content, "core complete");
    assert_eq!(
        result.status,
        crate::chat::agent::types::AgentRunStatus::Completed
    );
    assert_eq!(executor.0.load(Ordering::SeqCst), 1);
    let bodies = server.captured_bodies();
    assert_eq!(bodies.len(), 2);
    let request: Value = serde_json::from_str(&bodies[1]).unwrap();
    let results: Vec<_> = request["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|message| message["role"] == "tool")
        .collect();
    assert_eq!(results.len(), 1);
    assert_eq!(results[0]["tool_call_id"], "call_read");
    assert_eq!(results[0]["content"], "registered result");
}

#[test]
fn task_speculation_is_enabled_only_for_the_registered_native_tool() {
    let settings = Settings::default();
    let mut tool = crate::chat::sub_agent::task::tool_definition(&[], &settings);
    assert!(tool.for_run(&settings).speculative);
    tool.source = "mcp".into();
    assert!(!tool.for_run(&settings).speculative);
}

#[tokio::test]
async fn core_completion_closes_handle_before_application_releases_capacity() {
    let server = MockModelServer::start(vec![MockResponse::Sse(vec![
        serde_json::json!({"choices":[{"delta":{"content":"done"},"finish_reason":"stop"}]})
            .to_string(),
        "[DONE]".into(),
    ])]);
    let state = test_app_state();
    let runtime = state.chat_runtime();
    let generation = runtime.begin_generation("conversation");
    assert!(runtime.try_begin_reply("conversation", "run"));
    let control = Arc::new(crate::chat::runtime_state::ChatRunControl::new(
        runtime,
        "conversation",
        generation,
    ));
    let handle = AgentRunHandle::new(
        AgentRunIdentity {
            conversation_id: "conversation",
            run_id: "run",
            message_id: "message",
            generation,
        },
        control.clone(),
    );
    let clone = handle.clone();
    let waiting = clone.wait_inactive();
    tokio::pin!(waiting);
    assert!(futures::poll!(waiting.as_mut()).is_pending());
    let host = Arc::new(TestHost::default());
    crate::chat::session_policy::run_session(
        Box::new(test_run_config(&state, &server.base_url).into_application()),
        host.clone(),
        Arc::new(RecordingExecutor::default()),
        host.as_ref(),
        handle,
    )
    .await
    .unwrap();
    assert!(futures::poll!(waiting.as_mut()).is_ready());
    assert!(!clone.active());
    assert_eq!(
        clone.steer(SteeringMessage::new("late".into(), "late").unwrap()),
        InputAdmission::Inactive
    );
    assert_eq!(
        clone.follow_up(SteeringMessage::new("late".into(), "late").unwrap()),
        InputAdmission::Inactive
    );
    assert_eq!(clone.stop(), StopAdmission::Inactive);
    assert!(clone.take_steering().is_empty());
    assert!(runtime.is_generation_active("conversation", generation));
    assert!(!runtime.try_reserve_send("conversation", "next"));
    runtime.finish_reply_generation("conversation", "run", generation);
    assert!(runtime.try_reserve_send("conversation", "next"));
}

#[tokio::test]
async fn failed_chat_stream_retains_only_the_final_attempt_as_partial_text() {
    use crate::chat::session_policy::ApplicationRunError;

    let server = MockModelServer::start(vec![
        MockResponse::Sse(vec![serde_json::json!({"choices":[{"delta":{"content":"first draft"},"finish_reason":"network_error"}]}).to_string()]),
        MockResponse::Sse(vec![serde_json::json!({"choices":[{"delta":{"content":"unfinished reply","tool_calls":[{"index":0,"id":"uncertain","function":{"name":"read","arguments":"{}"}}]},"finish_reason":"content_filter"}]}).to_string()]),
    ]);
    let state = test_app_state();
    let mut config = test_run_config(&state, &server.base_url).into_application();
    config.retry_attempts = 2;
    let host = Arc::new(TestHost::default());
    let executor = Arc::new(RecordingExecutor::default());
    let control = AgentRunHandle::new(
        AgentRunIdentity {
            conversation_id: "conversation",
            run_id: "run",
            message_id: "message",
            generation: 1,
        },
        host.clone(),
    );
    let ApplicationRunError::Failed { cause, partial } = crate::chat::session_policy::run_session(
        Box::new(config),
        host.clone(),
        executor.clone(),
        host.as_ref(),
        control,
    )
    .await
    .unwrap_err() else {
        panic!("expected typed failure")
    };
    assert!(
        matches!(cause, kivio_agent_sdk::agent::AgentFailure::Model { ref source, .. } if source.provider_code.as_deref() == Some("content_filter"))
    );
    assert_eq!(partial.content, "unfinished reply");
    assert_eq!(
        partial
            .segments
            .iter()
            .filter_map(|part| part.text.as_deref())
            .collect::<Vec<_>>(),
        vec!["unfinished reply"]
    );
    assert!(partial.api_messages.is_empty());
    assert!(executor.events().is_empty());
    assert_eq!(server.captured_bodies().len(), 2);
}
