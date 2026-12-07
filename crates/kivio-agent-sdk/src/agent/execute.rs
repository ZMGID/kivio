use super::{
    content::{AgentToolCall, AgentToolStatus},
    control::AgentRunHandle,
    events::AgentEvents,
};
use crate::{
    model::{ModelArtifact, ModelMessage, PendingToolCall},
    tools::{ToolDefinition, ToolOutput},
};
use futures::FutureExt;
use serde_json::Value;
use std::{
    future::Future,
    panic::AssertUnwindSafe,
    pin::Pin,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::time::timeout;

pub type AgentToolOutput = ToolOutput<Vec<ModelArtifact>>;
pub type ToolExecutorFuture<'a> =
    Pin<Box<dyn Future<Output = Result<AgentToolOutput, String>> + Send + 'a>>;
pub type ToolFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

#[derive(Clone)]
pub struct ToolExecutionContext {
    pub conversation_id: Arc<str>,
    pub run_id: Arc<str>,
    pub message_id: Arc<str>,
    pub generation: u64,
    pub round: u32,
    pub tool_call_id: Arc<str>,
}

#[derive(Clone)]
pub struct ToolProgress {
    pub control: AgentRunHandle,
    updates: tokio::sync::mpsc::Sender<ToolUpdate>,
}
impl ToolProgress {
    /// Publish a transient preview without blocking protocol deadlines on a slow tool card.
    pub fn report_output(&self, output: String) {
        let _ = self.updates.try_send(ToolUpdate::Output(output));
    }

    /// Applies bounded backpressure; updates stop when the owning call is dropped.
    pub async fn updated(&self, record: &AgentToolCall) {
        let _ = self.updates.send(ToolUpdate::Record(record.clone())).await;
    }
}

enum ToolUpdate {
    Record(AgentToolCall),
    Output(String),
}

pub struct ToolInvocation {
    pub progress: ToolProgress,
    pub context: ToolExecutionContext,
    pub tool: ToolDefinition,
    pub arguments: Value,
}

async fn forward_progress<T>(
    events: &AgentEvents<'_>,
    record: &AgentToolCall,
    updates: &mut tokio::sync::mpsc::Receiver<ToolUpdate>,
    future: impl Future<Output = T>,
) -> T {
    let emit = |update| {
        let current = match update {
            ToolUpdate::Record(current) => current,
            ToolUpdate::Output(output) => {
                let mut current = record.clone();
                current.output = Some(output);
                current
            }
        };
        events.emit(super::events::AgentEventKind::ToolUpdated(&current));
    };
    tokio::pin!(future);
    let output = loop {
        tokio::select! {
            output = &mut future => break output,
            Some(update) = updates.recv() => emit(update),
        }
    };
    while let Ok(update) = updates.try_recv() {
        emit(update);
    }
    output
}

pub struct PreparedToolCall {
    pub record: AgentToolCall,
    pub arguments: Value,
    pub timeout_ms: Option<u64>,
    pub timeout_message: String,
    pub output_limit: Option<usize>,
    pub drain_on_cancel: bool,
    pub feedback: Vec<String>,
}

pub enum ToolPreparation {
    Ready(PreparedToolCall),
    Complete(AgentToolCall, String, Vec<ModelMessage>),
}

/// Explicit replacements for model-facing output. Execution records remain raw facts.
#[derive(Default)]
pub struct ToolResultUpdate {
    /// `None` keeps the original model text, including any output limit.
    pub content: Option<String>,
    /// `Some` replaces the whole list; an empty list explicitly clears it.
    pub follow_up_messages: Option<Vec<ModelMessage>>,
}

pub struct ToolCallResult {
    pub record: AgentToolCall,
    pub content: String,
    pub follow_up_messages: Vec<ModelMessage>,
    pub failure: Option<super::error::AgentFailure>,
}

impl ToolCallResult {
    fn new(record: AgentToolCall, content: String, follow_up_messages: Vec<ModelMessage>) -> Self {
        Self {
            record,
            content,
            follow_up_messages,
            failure: None,
        }
    }
}

pub trait ToolExecutor: Send + Sync {
    /// Resolve host transports before records, validation, authorization and execution.
    /// Scheduling remains conservative according to the original transport definition.
    fn resolve_tool_call(
        &self,
        tool: &ToolDefinition,
        call: PendingToolCall,
    ) -> Result<(ToolDefinition, PendingToolCall), String> {
        Ok((tool.clone(), call))
    }
    /// Trusted host preparation: normalize and validate, apply policy, then authorize final values.
    /// Rejection returns `Complete`; a hook error fails the run. The core publishes terminal records.
    fn before_tool_call<'a>(
        &'a self,
        progress: &'a ToolProgress,
        ctx: &'a ToolExecutionContext,
        tool: &'a ToolDefinition,
        call: PendingToolCall,
        record: AgentToolCall,
    ) -> ToolFuture<'a, Result<ToolPreparation, String>>;
    /// Called and polled inside a task owned by the SDK until completion or joined cancellation.
    fn call(self: Arc<Self>, invocation: ToolInvocation) -> ToolExecutorFuture<'static>;
    /// Replace model-facing fields before the terminal event and history commit.
    /// Errors retain the original result and fail the run without retrying the tool.
    fn after_tool_call<'a>(
        &'a self,
        _progress: &'a ToolProgress,
        _ctx: &'a ToolExecutionContext,
        _tool: &'a ToolDefinition,
        _arguments: Value,
        _content: &'a str,
        _feedback: Vec<String>,
    ) -> ToolFuture<'a, Result<ToolResultUpdate, String>> {
        Box::pin(async { Ok(ToolResultUpdate::default()) })
    }
    fn start_speculation(
        &self,
        _ctx: &ToolExecutionContext,
        _tools: &[ToolDefinition],
    ) -> Option<Box<dyn super::host::SpeculativeTaskScope>> {
        None
    }
    fn unknown_feedback(&self, _name: &str) -> Option<String> {
        None
    }
    fn blocked_feedback(&self, tool: &ToolDefinition) -> String {
        format!("Tool `{}` is unavailable for this run.", tool.model.name)
    }
}

pub fn match_tool_call<'a>(
    tools: &'a [ToolDefinition],
    function_name: &str,
) -> Option<&'a ToolDefinition> {
    if let Some(tool) = tools
        .iter()
        .find(|tool| tool.model.name == function_name || tool.label.name == function_name)
    {
        return Some(tool);
    }
    if let Some(tool) = tools
        .iter()
        .find(|tool| tool.aliases.iter().any(|alias| alias == function_name))
    {
        return Some(tool);
    }
    let mut matches = tools.iter().filter(|tool| {
        tool.model.name.eq_ignore_ascii_case(function_name)
            || tool.label.name.eq_ignore_ascii_case(function_name)
    });
    let matched = matches.next()?;
    matches.next().is_none().then_some(matched)
}

pub fn unknown_tool_record(call: &PendingToolCall, round: u32, error: String) -> AgentToolCall {
    let now = chrono::Local::now().timestamp();
    AgentToolCall {
        id: call.id.clone(),
        name: call.function_name.clone(),
        source: "unknown".to_string(),
        server_id: None,
        arguments: call.arguments_raw.clone(),
        status: AgentToolStatus::Error,
        output: None,
        error: Some(error),
        duration_ms: Some(0),
        started_at: Some(now),
        completed_at: Some(now),
        round,
        sensitive: false,
        artifacts: Vec::new(),
        output_limit: None,
        draft: None,
        structured_content: None,
    }
}

pub fn invalid_tool_arguments_record(
    call: &PendingToolCall,
    tool: &ToolDefinition,
    round: u32,
    error: String,
) -> AgentToolCall {
    let now = chrono::Local::now().timestamp();
    AgentToolCall {
        id: call.id.clone(),
        name: tool.label.name.clone(),
        source: tool.label.source.clone(),
        server_id: tool.label.server_id.clone(),
        arguments: call.arguments_raw.clone(),
        status: AgentToolStatus::Error,
        output: None,
        error: Some(error),
        duration_ms: Some(0),
        started_at: Some(now),
        completed_at: Some(now),
        round,
        sensitive: tool.label.sensitive,
        artifacts: Vec::new(),
        output_limit: None,
        draft: None,
        structured_content: None,
    }
}

pub(crate) fn pending_tool_record(
    tool: &ToolDefinition,
    call: &PendingToolCall,
    round: u32,
) -> AgentToolCall {
    AgentToolCall {
        id: call.id.clone(),
        name: tool.label.name.clone(),
        source: tool.label.source.clone(),
        server_id: tool.label.server_id.clone(),
        arguments: call.arguments_raw.clone(),
        status: AgentToolStatus::Pending,
        output: None,
        error: None,
        duration_ms: None,
        started_at: Some(chrono::Local::now().timestamp()),
        completed_at: None,
        round,
        sensitive: tool.label.sensitive,
        artifacts: Vec::new(),
        output_limit: None,
        draft: None,
        structured_content: None,
    }
}

pub async fn execute_tool_call(
    host: &super::context::AgentContext<'_>,
    executor: &Arc<dyn ToolExecutor>,
    ctx: &ToolExecutionContext,
    tool: &ToolDefinition,
    call: PendingToolCall,
) -> ToolCallResult {
    let resolved = executor.resolve_tool_call(tool, call.clone());
    let name = resolved
        .as_ref()
        .map_or(tool.label.name.as_str(), |(tool, _)| {
            tool.label.name.as_str()
        });
    let mut lifecycle =
        super::events::ToolEventGuard::new(&host.events, ctx.round, &ctx.tool_call_id, name);
    let result = match &resolved {
        Ok((tool, call)) => {
            execute_resolved_tool_call(host, executor, ctx, tool, call.clone()).await
        }
        Err(error) => {
            let record = invalid_tool_arguments_record(&call, tool, ctx.round, error.clone());
            host.tool_updated(&record);
            ToolCallResult::new(record, error.clone(), Vec::new())
        }
    };
    lifecycle.cancelled = matches!(result.record.status, AgentToolStatus::Cancelled);
    result
}

async fn execute_resolved_tool_call(
    host: &super::context::AgentContext<'_>,
    executor: &Arc<dyn ToolExecutor>,
    ctx: &ToolExecutionContext,
    tool: &ToolDefinition,
    call: PendingToolCall,
) -> ToolCallResult {
    let record = pending_tool_record(tool, &call, ctx.round);
    host.tool_updated(&record);
    let (updates, mut receiver) = tokio::sync::mpsc::channel(32);
    let progress = ToolProgress {
        control: host.control.clone(),
        updates,
    };
    if !host.control.active() {
        return interrupted_tool_call(host, record, None);
    }
    let pending_record = record.clone();
    let before = AssertUnwindSafe(async {
        executor
            .before_tool_call(&progress, ctx, tool, call, pending_record)
            .await
    })
    .catch_unwind();
    let prepared = forward_progress(&host.events, &record, &mut receiver, async { tokio::select! {
        biased;
        _ = host.control.wait_inactive() => Err("Tool call cancelled".into()),
        prepared = before => prepared.unwrap_or_else(|_| Err("before_tool_call hook panicked".into())),
    }}).await;
    if !host.control.active() {
        return interrupted_tool_call(host, record, None);
    }
    let prepared = match prepared {
        Ok(prepared) => prepared,
        Err(message) => return interrupted_tool_call(host, record, Some(message)),
    };
    let mut prepared = match prepared {
        ToolPreparation::Complete(record, content, follow_ups) => {
            host.tool_updated(&record);
            return ToolCallResult::new(record, content, follow_ups);
        }
        ToolPreparation::Ready(prepared) => prepared,
    };
    let mut record = prepared.record;
    if !host.control.active() {
        record.status = AgentToolStatus::Cancelled;
        record.duration_ms = Some(0);
        record.completed_at = Some(chrono::Local::now().timestamp());
        record.error = Some("Tool call cancelled".into());
        host.tool_updated(&record);
        return ToolCallResult::new(record, "Tool call cancelled".into(), Vec::new());
    }
    record.status = AgentToolStatus::Running;
    host.tool_updated(&record);
    if !host.control.active() {
        return interrupted_tool_call(host, record, None);
    }
    let started = Instant::now();
    // JoinSet aborts on future drop; cooperative stop below additionally awaits cleanup.
    let mut tasks = tokio::task::JoinSet::new();
    let invocation = ToolInvocation {
        progress: progress.clone(),
        context: ctx.clone(),
        tool: tool.clone(),
        arguments: prepared.arguments.clone(),
    };
    let executor_task = executor.clone();
    tasks.spawn(async move { executor_task.call(invocation).await });
    let result = if prepared.drain_on_cancel {
        Ok(
            forward_progress(&host.events, &record, &mut receiver, tasks.join_next())
                .await
                .unwrap(),
        )
    } else {
        let joined = forward_progress(&host.events, &record, &mut receiver, async {
            tokio::select! {
                biased;
                result = async {
                    if let Some(timeout_ms) = prepared.timeout_ms {
                        timeout(Duration::from_millis(timeout_ms), tasks.join_next()).await
                    } else { Ok(tasks.join_next().await) }
                } => Some(result),
                _ = host.control.wait_inactive() => None,
            }
        })
        .await;
        match joined {
            Some(Ok(result)) => Ok(result.unwrap()),
            interrupted => {
                tasks.abort_all();
                forward_progress(&host.events, &record, &mut receiver, tasks.join_next()).await;
                match interrupted {
                    Some(Err(error)) => Err(error),
                    None => {
                        record.status = AgentToolStatus::Cancelled;
                        record.duration_ms = Some(started.elapsed().as_millis() as u64);
                        record.completed_at = Some(chrono::Local::now().timestamp());
                        record.error = Some("Tool call cancelled".into());
                        host.tool_updated(&record);
                        return ToolCallResult::new(
                            record,
                            "Tool call cancelled".into(),
                            Vec::new(),
                        );
                    }
                    Some(Ok(_)) => unreachable!(),
                }
            }
        }
    };
    if !prepared.drain_on_cancel && !host.control.active() {
        record.status = AgentToolStatus::Cancelled;
        record.duration_ms = Some(started.elapsed().as_millis() as u64);
        record.completed_at = Some(chrono::Local::now().timestamp());
        record.error = Some("Tool call cancelled".into());
        host.tool_updated(&record);
        return ToolCallResult::new(record, "Tool call cancelled".into(), Vec::new());
    }
    record.duration_ms = Some(started.elapsed().as_millis() as u64);
    record.completed_at = Some(chrono::Local::now().timestamp());
    let mut follow_ups = Vec::new();
    let mut failure = None;
    let mut content = match result {
        Ok(Ok(Ok(output))) => {
            record.artifacts = output.host_data;
            record.structured_content = output.structured_content;
            follow_ups = output.follow_up_messages;
            if output.is_error {
                record.status = AgentToolStatus::Error;
                record.error = Some(truncate_chars(&output.content, 1000));
            } else {
                record.status = AgentToolStatus::Success;
                record.output = Some(output.content.clone());
                record.output_limit = prepared.output_limit;
            }
            limit_tool_text_for_model(&output.content, prepared.output_limit)
        }
        Ok(Ok(Err(error))) => {
            record.status = AgentToolStatus::Error;
            record.error = Some(error.clone());
            limit_tool_text_for_model(&error, prepared.output_limit)
        }
        Ok(Err(_)) => {
            let message = "Tool call panicked".to_string();
            record.status = AgentToolStatus::Error;
            record.error = Some(message.clone());
            failure = Some(super::error::AgentFailure::Host {
                operation: "tool.call",
                message: message.clone(),
            });
            message
        }
        Err(_) => {
            record.status = AgentToolStatus::Error;
            record.error = Some(prepared.timeout_message.clone());
            prepared.timeout_message
        }
    };
    // Managed tools retain their real completion even when cancellation arrived in-flight.
    if failure.is_none() && host.control.active() {
        let after = AssertUnwindSafe(async {
            executor
                .after_tool_call(
                    &progress,
                    ctx,
                    tool,
                    prepared.arguments,
                    &content,
                    std::mem::take(&mut prepared.feedback),
                )
                .await
        })
        .catch_unwind();
        let update = forward_progress(&host.events, &record, &mut receiver, async { tokio::select! {
            biased;
            _ = host.control.wait_inactive() => None,
            update = after => Some(update.unwrap_or_else(|_| Err("after_tool_call hook panicked".into()))),
        }}).await;
        if host.control.active() {
            match update {
                Some(Ok(update)) => {
                    if let Some(updated) = update.content {
                        content = updated;
                    }
                    if let Some(updated) = update.follow_up_messages {
                        follow_ups = updated;
                    }
                }
                Some(Err(message)) => {
                    failure = Some(super::error::AgentFailure::Hook {
                        hook: "after_tool_call",
                        message,
                    })
                }
                None => {}
            }
        }
    }
    host.tool_updated(&record);
    ToolCallResult {
        record,
        content,
        follow_up_messages: follow_ups,
        failure,
    }
}

fn interrupted_tool_call(
    host: &super::context::AgentContext<'_>,
    mut record: AgentToolCall,
    failure: Option<String>,
) -> ToolCallResult {
    record.status = if failure.is_some() {
        AgentToolStatus::Skipped
    } else {
        AgentToolStatus::Cancelled
    };
    let content = failure
        .clone()
        .unwrap_or_else(|| "Tool call cancelled".into());
    record.duration_ms = Some(0);
    record.completed_at = Some(chrono::Local::now().timestamp());
    record.error = Some(content.clone());
    host.tool_updated(&record);
    ToolCallResult {
        record,
        content,
        follow_up_messages: Vec::new(),
        failure: failure.map(|message| super::error::AgentFailure::Hook {
            hook: "before_tool_call",
            message,
        }),
    }
}

pub fn truncate_chars(value: &str, max_chars: usize) -> String {
    let mut out = value.chars().take(max_chars).collect::<String>();
    if value.chars().count() > max_chars {
        out.push_str("...");
    }
    out
}

pub fn limit_tool_text_for_model(value: &str, max_chars: Option<usize>) -> String {
    match max_chars {
        Some(max_chars) => truncate_tool_content_for_model(value, max_chars),
        None => value.to_string(),
    }
}

/// 头+尾保留式截断：前 1/2 预算 + 后 1/4 预算，中间替换为截断说明。
/// 尾部保留是关键——编译错误、测试失败摘要通常在长输出的末尾。
fn truncate_tool_content_for_model(value: &str, max_chars: usize) -> String {
    let char_count = value.chars().count();
    if char_count <= max_chars {
        return value.to_string();
    }
    let head_chars = max_chars / 2;
    let tail_chars = max_chars / 4;
    let head: String = value.chars().take(head_chars).collect();
    let tail: String = value
        .chars()
        .skip(char_count.saturating_sub(tail_chars))
        .collect();
    let omitted = char_count - head_chars - tail_chars;
    format!(
        "{head}\n\n[Tool output truncated: original {char_count} chars, showing first {head_chars} and last {tail_chars}; {omitted} chars omitted.]\n\n{tail}"
    )
}
