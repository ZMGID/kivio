use super::codex_goal::{decode_goal, GoalCommand, MAX_OBJECTIVE_CHARS};
use crate::external_agents::session::live::TurnDelivery;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::external_agents::diagnostics::{AgentStdin, AgentStdout};
use crate::external_agents::spawn::AgentChild as Child;
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWrite, AsyncWriteExt, BufReader, Lines};
use tokio::sync::{mpsc, oneshot};
use tokio::time::timeout;

use crate::external_agents::registry::get_agent_def;
use crate::external_agents::session::live::{ApprovalAsk, ApprovalBridge, SessionCommand};
use crate::external_agents::spawn::{agent_cli_command, fold_stderr, join_stderr_tail};
use crate::external_agents::stream::{usage_from_parts, CliUsageParts};
use crate::external_agents::types::{ExternalCliSlashCommand, UnifiedAgentEvent};
use crate::proc::NoConsoleWindow;
use crate::utils::strip_windows_verbatim_prefix;

fn codex_cli_command(resolved_bin: &Path) -> tokio::process::Command {
    let def = get_agent_def("codex").expect("codex RuntimeAgentDef must be registered");
    agent_cli_command(def, resolved_bin)
}

/// Codex `app-server` speaks newline-delimited JSON-RPC over stdio (one JSON object per line,
/// no `Content-Length` framing). Responses omit the `jsonrpc` field, so we never require it.
async fn write_rpc(
    stdin: &mut AgentStdin,
    id: u64,
    method: &str,
    params: Value,
) -> Result<(), String> {
    let payload = json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": method,
        "params": params,
    });
    let mut line = serde_json::to_string(&payload).map_err(|e| e.to_string())?;
    line.push('\n');
    stdin
        .write_all(line.as_bytes())
        .await
        .map_err(|e| e.to_string())
}

async fn write_rpc_result(
    stdin: &mut (impl AsyncWrite + Unpin),
    id: &Value,
    result: Value,
) -> Result<(), String> {
    let payload = json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": result,
    });
    let mut line = serde_json::to_string(&payload).map_err(|e| e.to_string())?;
    line.push('\n');
    stdin
        .write_all(line.as_bytes())
        .await
        .map_err(|e| e.to_string())
}

async fn write_rpc_error(
    stdin: &mut (impl AsyncWrite + Unpin),
    id: &Value,
    code: i64,
    message: &str,
) -> Result<(), String> {
    let payload = json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": { "code": code, "message": message },
    });
    let mut line = serde_json::to_string(&payload).map_err(|e| e.to_string())?;
    line.push('\n');
    stdin
        .write_all(line.as_bytes())
        .await
        .map_err(|e| e.to_string())
}

fn codex_initialize_params() -> Value {
    json!({
        "clientInfo": { "name": "kivio", "title": "kivio", "version": "0" },
        // `runtimeWorkspaceRoots` / command `additionalPermissions` are experimental.
        // Without this flag app-server strips them, so agreeing to a permission card
        // never materializes `:workspace_roots` and the model reports the workspace
        // as still locked.
        "capabilities": { "experimentalApi": true },
    })
}

fn absolute_workspace_path(path: &str) -> String {
    strip_windows_verbatim_prefix(PathBuf::from(path))
        .to_string_lossy()
        .to_string()
}

fn runtime_workspace_roots(cwd: &str, extra: &[String]) -> Vec<String> {
    let mut roots = Vec::new();
    let cwd = absolute_workspace_path(cwd);
    if !cwd.is_empty() {
        roots.push(cwd);
    }
    for path in extra {
        let path = absolute_workspace_path(path);
        if !path.is_empty() && !roots.iter().any(|existing| existing == &path) {
            roots.push(path);
        }
    }
    roots
}

/// `thread/start` needs cwd / sandbox / approval / workspace roots.
/// `runtimeWorkspaceRoots` is what materializes `:workspace_roots` / `project_roots`
/// when the model asks for workspace permission — echoing the grant is not enough
/// if this list is empty.
///
/// Resume applies explicit selections while avoiding replacement of the rollout's workspace roots.
#[cfg(test)]
fn build_codex_thread_params(
    cwd: &str,
    sandbox_mode: &str,
    approval_policy: &Value,
    model: Option<&str>,
    resume_thread: Option<&str>,
    mcp: Option<(&str, &str)>,
) -> (&'static str, Value) {
    build_codex_thread_params_with_instructions(
        cwd,
        sandbox_mode,
        approval_policy,
        model,
        resume_thread,
        mcp,
        None,
    )
}

fn build_codex_thread_params_with_instructions(
    cwd: &str,
    sandbox_mode: &str,
    approval_policy: &Value,
    model: Option<&str>,
    resume_thread: Option<&str>,
    mcp: Option<(&str, &str)>,
    developer_instructions: Option<&str>,
) -> (&'static str, Value) {
    let developer_instructions = developer_instructions
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let cwd_abs = absolute_workspace_path(cwd);
    let resume_thread = resume_thread.filter(|tid| !tid.is_empty());
    let mut params = json!({
        "sandbox": sandbox_mode,
        "config": codex_thread_config(mcp),
        "approvalPolicy": approval_policy,
    });
    if !cwd_abs.is_empty() {
        params["cwd"] = json!(cwd_abs);
    }
    if let Some(model) = model {
        params["model"] = json!(model);
    }
    if let Some(instructions) = developer_instructions {
        params["developerInstructions"] = json!(instructions);
    }
    if let Some(tid) = resume_thread {
        params["threadId"] = json!(tid);
        params["excludeTurns"] = json!(true);
        ("thread/resume", params)
    } else {
        if !cwd_abs.is_empty() {
            params["runtimeWorkspaceRoots"] = json!([cwd_abs]);
        }
        ("thread/start", params)
    }
}

/// Per-thread config overrides (T3 Code `CODEX_THREAD_CONFIG`): explicitly enable the
/// `update_plan` tool that feeds `turn/plan/updated` → todo card, and give cold npx/uvx MCP
/// servers 10 s instead of the 1 s default before the first model request.
///
/// Kivio-server tools are pre-approved like Claude's `allowedTools` and the voice entry:
/// otherwise Codex 0.167 asks via `mcpServer/elicitation/request`
/// (`codex_approval_kind: mcp_tool_call`) before every call, and any non-accept answer
/// surfaces to the model as "user rejected MCP tool call". The timeout covers the server's
/// own 620 s tool limit instead of Codex's 60 s default.
fn codex_thread_config(mcp: Option<(&str, &str)>) -> Value {
    let mut config =
        json!({ "tools.update_plan.enabled": true, "mcp_optional_startup_grace_ms": 10_000 });
    if let Some((url, authorization)) = mcp {
        config[format!("mcp_servers.{}", crate::app_mcp::SERVER_NAME)] = json!({
            "enabled": true,
            "url": url,
            "http_headers": { "Authorization": authorization },
            "default_tools_approval_mode": "approve",
            "tool_timeout_sec": 630
        });
    }
    config
}

/// JSON-RPC notification (no `id`). Required after `initialize` — newer app-server rejects
/// subsequent requests until it sees `initialized`.
async fn write_rpc_notification(
    stdin: &mut AgentStdin,
    method: &str,
    params: Value,
) -> Result<(), String> {
    let payload = json!({
        "jsonrpc": "2.0",
        "method": method,
        "params": params,
    });
    let mut line = serde_json::to_string(&payload).map_err(|e| e.to_string())?;
    line.push('\n');
    stdin
        .write_all(line.as_bytes())
        .await
        .map_err(|e| e.to_string())
}

fn rpc_id_key(id: &Value) -> String {
    match id {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        other => other.to_string(),
    }
}

/// An unset choice uses full access. Unrecognized persisted values keep workspace restrictions.
pub(crate) fn normalize_codex_sandbox(sandbox: Option<&str>) -> &'static str {
    match sandbox.map(str::trim) {
        None | Some("" | "danger-full-access") => "danger-full-access",
        Some("read-only") => "read-only",
        Some(CODEX_PLAN_MODE) => CODEX_PLAN_MODE,
        _ => "workspace-write",
    }
}

/// 底栏「计划」档。Codex 自己的 collaboration mode（`collaborationMode/list` 0.158 本机实测
/// 有 `plan` / `default` 两档），不是沙盒档：线程以只读沙盒起，每轮 `turn/start` 带
/// `collaborationMode {mode:"plan"}`；`developer_instructions: null` = 用 Codex 内置的计划模式
/// 提示词（schema 原文），不必像 t3code 那样自带一份长 prompt。
pub(crate) const CODEX_PLAN_MODE: &str = "plan";

/// 线程握手用的真实沙盒档：计划档只读。
pub(crate) fn codex_thread_sandbox(tier: &str) -> &'static str {
    match tier {
        CODEX_PLAN_MODE => "read-only",
        "danger-full-access" => "danger-full-access",
        "read-only" => "read-only",
        _ => "workspace-write",
    }
}

fn codex_approval_policy(sandbox: Option<&str>) -> Value {
    match normalize_codex_sandbox(sandbox) {
        "danger-full-access" => json!({"granular": {
            "mcp_elicitations": true,
            "request_permissions": false,
            "rules": false,
            "sandbox_approval": false,
            "skill_approval": false
        }}),
        _ => json!("on-request"),
    }
}

fn is_codex_tool_approval(method: &str) -> bool {
    matches!(
        method,
        "item/commandExecution/requestApproval"
            | "item/fileChange/requestApproval"
            | "item/permissions/requestApproval"
            | "execCommandApproval"
            | "applyPatchApproval"
    )
}

/// Echo the requested grant. Codex only turns network on when both the request
/// and the grant have `network.enabled = true`; a boolean `true` does not count.
/// Empty object grants nothing.
fn granted_codex_permissions(params: &Value) -> Value {
    let mut permissions = params.get("permissions").cloned().unwrap_or(json!({}));
    let network_enabled = matches!(permissions.get("network"), Some(Value::Bool(true)))
        || permissions.pointer("/network/enabled") == Some(&Value::Bool(true))
        || matches!(
            params.pointer("/additionalPermissions/network"),
            Some(Value::Bool(true))
        )
        || params.pointer("/additionalPermissions/network/enabled") == Some(&Value::Bool(true));
    if network_enabled {
        permissions["network"] = json!({ "enabled": true });
    }
    permissions
}

fn is_codex_elicitation(method: &str) -> bool {
    method == "mcpServer/elicitation/request" || method.starts_with("openai/elicitation")
}

/// Approve payload. `for_session` widens the grant to Codex's session cache: used for host-side
/// auto-approval and for 「总是允许」 (T3 Code maps `acceptAlways` → `acceptForSession`). A plain
/// 「允许」 answers once, so one click never silently becomes a session grant.
fn approval_response(method: &str, params: &Value, for_session: bool) -> Option<Value> {
    if is_codex_elicitation(method) {
        return Some(json!({ "action": "cancel", "content": null }));
    }
    match method {
        "item/commandExecution/requestApproval" | "item/fileChange/requestApproval" => {
            Some(json!({ "decision": approve_decision(params, for_session) }))
        }
        // Legacy exec/apply-patch approval requests use ReviewDecision.
        "execCommandApproval" | "applyPatchApproval" => Some(json!({
            "decision": if for_session { "approved_for_session" } else { "approved" }
        })),
        "item/permissions/requestApproval" => Some(json!({
            "permissions": granted_codex_permissions(params),
            "scope": if for_session { "session" } else { "turn" }
        })),
        _ => None,
    }
}

/// Honors the server's ordered `availableDecisions` — 0.158 terminal-input approvals
/// (`kind: writeStdin`) only offer `accept` / `cancel`. Falls back to the other accept form
/// only when the preferred one is not offered, otherwise the turn would stall.
fn approve_decision(params: &Value, for_session: bool) -> &'static str {
    let offered = params
        .get("availableDecisions")
        .and_then(|v| v.as_array())
        .filter(|list| !list.is_empty());
    let has = |decision: &str| {
        offered.is_none_or(|list| list.iter().any(|d| d.as_str() == Some(decision)))
    };
    match (for_session, has("acceptForSession"), has("accept")) {
        (true, true, _) | (false, true, false) => "acceptForSession",
        _ => "accept",
    }
}

/// Deny payload. `interrupt` maps to Codex's cancel/abort (stop the turn); otherwise the
/// agent continues and tries something else.
fn approval_deny_response(method: &str, interrupt: bool) -> Option<Value> {
    if is_codex_elicitation(method) {
        return Some(json!({ "action": "cancel", "content": null }));
    }
    match method {
        "item/commandExecution/requestApproval" | "item/fileChange/requestApproval" => {
            Some(json!({
                "decision": if interrupt { "cancel" } else { "decline" }
            }))
        }
        "execCommandApproval" | "applyPatchApproval" => Some(if interrupt {
            json!({ "decision": "abort" })
        } else {
            json!({ "decision": { "denied": { "rejection": "user declined" } } })
        }),
        "item/permissions/requestApproval" => Some(json!({
            "permissions": {},
            "scope": "turn"
        })),
        _ => None,
    }
}

fn approval_ask_from_params(method: &str, id: &Value, params: &Value) -> ApprovalAsk {
    let request_id = rpc_id_key(id);
    // `approvalId` is the callback id when several prompts share one `itemId`.
    let tool_call_id = json_str(params, "approvalId")
        .filter(|value| !value.is_empty())
        .or_else(|| json_str(params, "itemId"))
        .map(str::to_string)
        .unwrap_or_else(|| format!("codex-approve-{request_id}"));
    let (tool_name, input) = match method {
        "item/commandExecution/requestApproval" | "execCommandApproval" => {
            let command = json_str(params, "command")
                .map(str::to_owned)
                .or_else(|| {
                    let args = params.get("command")?.as_array()?;
                    Some(
                        args.iter()
                            .filter_map(Value::as_str)
                            .collect::<Vec<_>>()
                            .join(" "),
                    )
                })
                .unwrap_or_default();
            let reason = json_str(params, "reason").unwrap_or("");
            let display = if command.is_empty() {
                reason
            } else {
                command.as_str()
            };
            // Input for an already-running terminal is its own tool: a prior 「总是允许」
            // Bash must not cover it, and the card has to say what is being typed where.
            let tool = if json_str(params, "kind") == Some("writeStdin") {
                "write_stdin"
            } else {
                "Bash"
            };
            (
                tool,
                json!({
                    "command": display,
                    "cwd": params.get("cwd").cloned().unwrap_or(Value::Null),
                    "reason": reason,
                    "networkApprovalContext": params.get("networkApprovalContext"),
                }),
            )
        }
        "item/fileChange/requestApproval" | "applyPatchApproval" => (
            "Edit",
            json!({
                "path": json_str(params, "grantRoot").or_else(|| params.pointer("/changes/0/path").and_then(Value::as_str)).unwrap_or(""),
                "reason": json_str(params, "reason").unwrap_or(""),
                "changes": params.get("changes").or_else(|| params.get("fileChanges")),
            }),
        ),
        "item/permissions/requestApproval" => (
            // Not Bash: a prior 「总是允许」Bash must not swallow workspace grants,
            // and the card copy has to say this is a workspace / environment grant.
            "request_permissions",
            json!({
                "reason": json_str(params, "reason").unwrap_or("请求工作区 / 执行环境权限"),
                "cwd": params.get("cwd").cloned().unwrap_or(Value::Null),
                "environmentId": params.get("environmentId").cloned().unwrap_or(Value::Null),
                "permissions": params.get("permissions").cloned().unwrap_or(json!({})),
            }),
        ),
        _ => ("Bash", params.clone()),
    };
    ApprovalAsk {
        interaction_id: uuid::Uuid::new_v4().to_string(),
        tool_call_id,
        tool_name: tool_name.to_string(),
        input,
        requires_user_interaction: false,
        requires_manual_approval: false,
        permission_suggestions: None,
    }
}

/// Outcome of mapping one app-server notification. Failed turns must bubble as `Err` so
/// `run_persistent_turn` can RetryFresh; emitting `Error` and returning `Ok` would skip retry
/// and still poison `stream_error` if a later reconnect succeeds.
///
/// App-server retry notifications report progress. The terminal notification closes the turn.
#[derive(Debug, Clone, PartialEq, Eq)]
enum CodexMapResult {
    Continue,
    TurnEnded,
    TurnFailed(String),
}

/// Codex `tokenUsage.total` 分量（thread 累计）。用来把一轮的计费量算成「本轮增量」。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct CodexUsageTotals {
    input: u64,
    cached: u64,
    output: u64,
    cache_write: u64,
}

impl CodexUsageTotals {
    fn parse(value: &serde_json::Map<String, Value>) -> Self {
        let field = |key: &str| value.get(key).and_then(|v| v.as_u64()).unwrap_or(0);
        Self {
            input: field("inputTokens"),
            cached: field("cachedInputTokens"),
            output: field("outputTokens"),
            cache_write: field("cacheWriteInputTokens"),
        }
    }

    fn minus(self, other: Self) -> Self {
        Self {
            input: self.input.saturating_sub(other.input),
            cached: self.cached.saturating_sub(other.cached),
            output: self.output.saturating_sub(other.output),
            cache_write: self.cache_write.saturating_sub(other.cache_write),
        }
    }

    fn parts(self, context_window: Option<u64>) -> CliUsageParts {
        CliUsageParts {
            input: self.input,
            output: self.output,
            cache_read: self.cached,
            cache_creation: self.cache_write,
            // **codex 的 cache 已含在 inputTokens 里**（OpenAI 口径），不能再加一遍。
            // 本机实测原文（codex-cli 0.145.0, 2026-07-26）：
            //   {"cacheWriteInputTokens":0,"cachedInputTokens":3456,"inputTokens":16865,
            //    "outputTokens":7,"reasoningOutputTokens":0,"totalTokens":16872}
            // 对账 16865 + 7 = 16872 = totalTokens ⇒ 3456 是 inputTokens 的子集。
            // 刻意**不读** `reasoningOutputTokens`：推理 token 已含在 outputTokens 内。
            cache_included_in_input: true,
            context_window,
            ..Default::default()
        }
    }
}

#[derive(Default)]
struct CodexTurnState {
    message_phases: HashMap<String, crate::chat::ChatMessageSegmentPhase>,
    command_output: HashMap<String, String>,
    billing_base: Option<CodexUsageTotals>,
    compaction_item: Option<String>,
    recount: Option<u64>,
    terminal_error: Option<String>,
    retry_error: Option<String>,
    retry_started: Option<tokio::time::Instant>,
    streaming_answers: HashSet<String>,
    abandoned_answers: HashSet<String>,
    file_changes: HashMap<String, Value>,
    reasoning: HashMap<String, CodexReasoningStream>,
}

/// Map a single codex app-server notification to zero or more `UnifiedAgentEvent`s.
#[derive(Default)]
struct CodexReasoningStream {
    summary: Option<bool>,
    last_index: Option<i64>,
    text: String,
}

fn map_codex_notification(
    method: &str,
    params: &Value,
    emitted_tools: &mut HashSet<String>,
    turn_state: &mut CodexTurnState,
    sink: &mut dyn FnMut(UnifiedAgentEvent),
) -> CodexMapResult {
    match method {
        "item/agentMessage/delta" => {
            if let Some(delta) = params.get("delta").and_then(|v| v.as_str()) {
                if !delta.is_empty() {
                    if let Some(id) = params.get("itemId").and_then(Value::as_str) {
                        if !emitted_tools.contains(&format!("codex-text-{id}"))
                            && !turn_state.abandoned_answers.contains(id)
                        {
                            turn_state.retry_started = None;
                            if turn_state.message_phases.get(id)
                                == Some(&crate::chat::ChatMessageSegmentPhase::Answer)
                            {
                                turn_state.streaming_answers.insert(id.to_owned());
                            }
                            sink(UnifiedAgentEvent::TextItemDelta {
                                id: id.to_string(),
                                delta: delta.to_string(),
                                phase: turn_state.message_phases.get(id).cloned(),
                            });
                        }
                    } else {
                        sink(UnifiedAgentEvent::TextDelta {
                            delta: delta.to_string(),
                        });
                    }
                }
            }
        }
        "item/reasoning/summaryTextDelta" | "item/reasoning/textDelta" => {
            if let Some(delta) = params
                .get("delta")
                .and_then(Value::as_str)
                .filter(|delta| !delta.is_empty())
            {
                turn_state.retry_started = None;
                let summary = method == "item/reasoning/summaryTextDelta";
                let index = params[if summary {
                    "summaryIndex"
                } else {
                    "contentIndex"
                }]
                .as_i64();
                let mut delta = delta.to_owned();
                if let Some(id) = json_str(params, "itemId") {
                    if emitted_tools.contains(&format!("codex-reasoning-{id}")) {
                        return CodexMapResult::Continue;
                    }
                    let stream = turn_state.reasoning.entry(id.to_owned()).or_default();
                    if *stream.summary.get_or_insert(summary) != summary {
                        return CodexMapResult::Continue;
                    }
                    if stream.last_index.is_some() && index.is_some() && stream.last_index != index
                    {
                        delta.insert_str(0, "\n\n");
                    }
                    stream.last_index = index;
                    stream.text.push_str(&delta);
                }
                sink(UnifiedAgentEvent::ThinkingDelta { delta });
            }
        }
        "item/plan/delta" => {
            let delta = params
                .get("delta")
                .and_then(Value::as_str)
                .filter(|delta| !delta.is_empty());
            if let (Some(id), Some(delta)) = (json_str(params, "itemId"), delta) {
                let id = format!("codex-plan-{id}");
                if !emitted_tools.contains(&id) {
                    turn_state.retry_started = None;
                    sink(UnifiedAgentEvent::TextItemDelta {
                        id,
                        delta: delta.to_owned(),
                        phase: Some(crate::chat::ChatMessageSegmentPhase::Answer),
                    });
                }
            }
        }
        "item/commandExecution/outputDelta" => {
            turn_state.retry_started = None;
            if let (Some(id), Some(delta)) = (json_str(params, "itemId"), json_str(params, "delta"))
            {
                let output = turn_state.command_output.entry(id.to_string()).or_default();
                output.push_str(delta);
                if let Some((start, _)) = output.char_indices().rev().nth(800) {
                    output.drain(..start);
                }
                sink(UnifiedAgentEvent::ToolPartialOutput {
                    tool_use_id: id.to_string(),
                    output: output.clone(),
                });
            }
        }
        "item/started" => {
            turn_state.retry_started = None;
            if let Some(item) = params.get("item").and_then(|v| v.as_object()) {
                if let Some(id) = map_str(item, "id") {
                    if map_str(item, "type") == Some("fileChange") {
                        if let Some(changes) =
                            item.get("changes").filter(|changes| changes.is_array())
                        {
                            turn_state
                                .file_changes
                                .insert(id.to_owned(), changes.clone());
                        }
                    }
                    if map_str(item, "type") == Some("agentMessage") {
                        turn_state.abandoned_answers.remove(id);
                    }
                }
                if map_str(item, "type") == Some("contextCompaction") {
                    turn_state.compaction_item = item_id(item);
                    turn_state.recount = None;
                } else {
                    emit_thread_item(item, emitted_tools, turn_state, sink, false);
                }
            }
        }
        "item/completed" => {
            if let Some(item) = params.get("item").and_then(|v| v.as_object()) {
                let mut cached_changes = None;
                if let Some(id) = map_str(item, "id") {
                    if turn_state.abandoned_answers.contains(id) {
                        return CodexMapResult::Continue;
                    }
                    turn_state.streaming_answers.remove(id);
                    cached_changes = turn_state.file_changes.remove(id);
                }
                if map_str(item, "type") != Some("agentMessage")
                    || map_str(item, "text").is_some_and(|text| !text.is_empty())
                {
                    turn_state.retry_started = None;
                }
                let output =
                    map_str(item, "id").and_then(|id| turn_state.command_output.remove(id));
                if map_str(item, "type") == Some("contextCompaction") {
                    let id = item_id(item);
                    if id
                        .as_ref()
                        .is_some_and(|id| !emitted_tools.insert(format!("codex-compact-{id}")))
                    {
                        return CodexMapResult::Continue;
                    }
                    let post_tokens = turn_state
                        .recount
                        .take()
                        .filter(|_| turn_state.compaction_item == id);
                    turn_state.compaction_item = id;
                    sink(UnifiedAgentEvent::CliCompacted {
                        trigger: "auto".into(),
                        pre_tokens: None,
                        post_tokens,
                        dropped_tokens: None,
                        duration_ms: None,
                    });
                } else {
                    let output = output.filter(|output| !output.is_empty()).filter(|_| {
                        item.get("aggregatedOutput")
                            .is_none_or(|value| value.is_null() || value.as_str() == Some(""))
                    });
                    let changes = cached_changes.filter(|_| {
                        item.get("changes")
                            .and_then(Value::as_array)
                            .is_none_or(Vec::is_empty)
                    });
                    let completed_item = if output.is_some() || changes.is_some() {
                        let mut item = item.clone();
                        if let Some(output) = output {
                            item.insert("aggregatedOutput".into(), Value::String(output));
                        }
                        if let Some(changes) = changes {
                            item.insert("changes".into(), changes);
                        }
                        Some(item)
                    } else {
                        None
                    };
                    emit_thread_item(
                        completed_item.as_ref().unwrap_or(item),
                        emitted_tools,
                        turn_state,
                        sink,
                        true,
                    );
                }
            }
        }
        "item/autoApprovalReview/completed" => {
            let review = params.get("review").unwrap_or(params);
            if matches!(
                json_str(review, "status"),
                Some("denied" | "timedOut" | "aborted")
            ) {
                let text = json_str(review, "rationale")
                    .filter(|text| !text.trim().is_empty())
                    .unwrap_or("Codex approval review did not authorize the action.");
                sink(UnifiedAgentEvent::StatusNote {
                    text: text.to_owned(),
                });
            }
        }
        "hook/completed" => {
            let run = params.get("run").unwrap_or(params);
            let mut notices: Vec<_> = run["entries"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|entry| {
                    matches!(json_str(entry, "kind"), Some("warning" | "stop" | "error"))
                })
                .filter_map(|entry| json_str(entry, "text"))
                .collect();
            if matches!(
                json_str(run, "status"),
                Some("stopped" | "blocked" | "failed")
            ) {
                let reason = json_str(run, "hookStopReason")
                    .or_else(|| json_str(params, "hookStopReason"))
                    .or_else(|| json_str(run, "statusMessage"))
                    .unwrap_or("Codex hook stopped execution.");
                if !notices.contains(&reason) {
                    notices.push(reason);
                }
            }
            if !notices.is_empty() {
                sink(UnifiedAgentEvent::StatusNote {
                    text: notices.join("\n"),
                });
            }
        }
        "mcpServer/startupStatus/updated" => {
            let name = json_str(params, "name")
                .or_else(|| json_str(params, "serverName"))
                .unwrap_or("MCP");
            let reauth = json_str(params, "failureReason") == Some("reauthenticationRequired");
            if reauth
                || json_str(params, "status") == Some("failed")
                || json_str(params, "state") == Some("failed")
            {
                let detail = if reauth {
                    "reauthentication required"
                } else {
                    json_str(params, "error").unwrap_or("startup failed")
                };
                sink(UnifiedAgentEvent::StatusNote {
                    text: format!("{name} · {detail}"),
                });
            }
        }
        "turn/plan/updated" => {
            turn_state.retry_started = None;
            emit_plan_update(params, sink);
        }
        "model/safetyBuffering/updated" => {
            if params.get("showBufferingUi").and_then(Value::as_bool) == Some(true) {
                sink(UnifiedAgentEvent::StatusNote {
                    text: "模型正在安全审核，请稍候…".to_string(),
                });
            }
        }
        "model/rerouted" => {
            if let Some(to) = params.get("toModel").and_then(Value::as_str) {
                sink(UnifiedAgentEvent::StatusNote {
                    text: format!("已改道到 {to}"),
                });
            }
        }
        "thread/name/updated" => {
            if let Some(title) = params
                .get("threadName")
                .or_else(|| params.get("name"))
                .or_else(|| params.get("sessionName"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|title| !title.is_empty())
            {
                sink(UnifiedAgentEvent::SessionTitle {
                    title: title.to_string(),
                });
            }
        }
        "thread/tokenUsage/updated" => {
            // `tokenUsage` 有 `last` 与 `total` 两份：
            //   last  = 最近一次请求的快照 → **上下文占用**口径（`context_tokens`）
            //   total = 整个 thread 的累计消耗 → 计费口径，取本轮增量填计费字段
            // 只用 last 当计费会漏掉一轮里工具往返的中间请求（用量条 ↑↓ 系统性偏低）；
            // 用 total 当上下文占用又会持续虚高。两者分开存。
            //
            // 本轮基线 = 本轮第一条上报的 `total − last`（这条请求之前的累计）。不依赖
            // 上一轮记下的 total：resume 后 total 可能带着整段历史，拿 0 当基线会重复计费。
            //
            // 同层还有 `modelContextWindow`（与 last/total 平级）：codex 自报的**本轮真实窗口**。
            // 本机实测 258400，而静态表（`codex debug models` 的 context_window）是 272000，
            // 偏高 5.3%。CLI 实报优先于任何静态表（模型可能中途切换），走
            // `ModelUsage::context_window_tokens` 这条 L9 最高优先级通道。
            let token_usage = params.get("tokenUsage");
            let model_context_window = token_usage
                .and_then(|v| v.get("modelContextWindow"))
                .and_then(|v| v.as_u64())
                .filter(|tokens| *tokens > 0);
            let last = token_usage
                .and_then(|v| v.get("last"))
                .and_then(Value::as_object);
            let total = token_usage
                .and_then(|v| v.get("total"))
                .and_then(Value::as_object)
                .map(CodexUsageTotals::parse);
            let last_parts = last.map(CodexUsageTotals::parse);
            let billing = match (last_parts, total) {
                (Some(last), Some(total)) => {
                    let base = turn_state
                        .billing_base
                        .get_or_insert_with(|| total.minus(last));
                    if total.input < base.input
                        || total.output < base.output
                        || total.cached < base.cached
                        || total.cache_write < base.cache_write
                    {
                        *base = total.minus(last);
                        last
                    } else {
                        total.minus(*base)
                    }
                }
                (Some(only), None) | (None, Some(only)) => only,
                (None, None) => CodexUsageTotals::default(),
            };
            let mut usage = usage_from_parts(billing.parts(model_context_window));
            usage.context_tokens = last.and_then(|fields| {
                fields
                    .get("totalTokens")
                    .and_then(Value::as_u64)
                    .or_else(|| {
                        // Older servers omit the aggregate. Only reconstruct a complete request.
                        fields.get("inputTokens")?.as_u64()?;
                        fields.get("outputTokens")?.as_u64()?;
                        usage_from_parts(last_parts?.parts(None)).total_tokens
                    })
            });
            // app-server recounts the retained conversation before completing the item.
            // That snapshot has a total but no billed input or output. The summary
            // request itself also reports usage, so it cannot stand in for this recount.
            if turn_state.compaction_item.is_some() {
                if let Some(parts) = last_parts {
                    turn_state.recount = last
                        .and_then(|fields| fields.get("totalTokens"))
                        .and_then(Value::as_u64)
                        .filter(|_| {
                            parts.input == 0
                                && parts.output == 0
                                && parts.cached == 0
                                && parts.cache_write == 0
                        });
                }
            }
            if usage.context_tokens.is_some()
                || usage.context_window_tokens.is_some()
                || !crate::external_agents::run::usage_tokens_all_zero(&usage)
            {
                sink(UnifiedAgentEvent::Usage { usage });
            }
        }
        // 0.155+：Codex 对弃用行为（如 paginated 线程整段加载历史）和 config.toml 问题的提示。
        // TUI 会显示；不接的话用户的配置错了也毫无察觉。走状态行。
        "deprecationNotice" | "configWarning" => {
            if let Some(summary) = json_str(params, "summary") {
                let text = match json_str(params, "path") {
                    Some(path) => format!("{summary} · {path}"),
                    None => summary.to_string(),
                };
                sink(UnifiedAgentEvent::StatusNote {
                    text: text.chars().take(200).collect(),
                });
            }
        }
        "account/rateLimits/updated" => {
            if let Some(text) = codex_rate_limit_reached_note(params) {
                sink(UnifiedAgentEvent::StatusNote { text });
            }
        }
        "turn/completed" => {
            return match params.pointer("/turn/status").and_then(Value::as_str) {
                Some("completed") => CodexMapResult::TurnEnded,
                Some("interrupted") => CodexMapResult::TurnFailed("cancelled".into()),
                Some("failed") => {
                    let error = params
                        .pointer("/turn/error")
                        .filter(|error| error.is_object());
                    let specific = error.filter(|error| {
                        !matches!(json_str(error, "codexErrorInfo"), Some("other") | None)
                            || json_str(error, "additionalDetails")
                                .is_some_and(|detail| !detail.trim().is_empty())
                    });
                    CodexMapResult::TurnFailed(
                        specific
                            .map(codex_error_message)
                            .or_else(|| turn_state.terminal_error.take())
                            .or_else(|| turn_state.retry_error.take())
                            .or_else(|| error.map(codex_error_message))
                            .unwrap_or_else(|| "Codex error".into()),
                    )
                }
                _ => CodexMapResult::TurnFailed("invalid Codex terminal status".into()),
            };
        }
        "error" | "thread/realtime/error" => {
            let message = codex_error_message(params);
            match params.get("willRetry").and_then(Value::as_bool) {
                Some(false) => {
                    turn_state.terminal_error = Some(message);
                    return CodexMapResult::Continue;
                }
                Some(true) => {
                    turn_state.retry_error = Some(message.clone());
                    turn_state
                        .retry_started
                        .get_or_insert_with(tokio::time::Instant::now);
                    for id in turn_state.streaming_answers.drain() {
                        turn_state.abandoned_answers.insert(id.clone());
                        sink(UnifiedAgentEvent::TextItemCompleted {
                            id,
                            text: String::new(),
                            phase: Some(crate::chat::ChatMessageSegmentPhase::Answer),
                        });
                    }
                }
                // Older frames leave retry classification to the client.
                None if crate::external_agents::errors::is_non_retryable_error(
                    &message, "codex",
                ) =>
                {
                    return CodexMapResult::TurnFailed(message);
                }
                None => {}
            }
            sink(UnifiedAgentEvent::StatusNote {
                text: mid_turn_error_status_note(&message),
            });
            return CodexMapResult::Continue;
        }
        "thread/compacted" if turn_state.compaction_item.is_none() => {
            // Deprecated in current app-server; still emitted by older CLIs.
            sink(UnifiedAgentEvent::CliCompacted {
                trigger: "auto".to_string(),
                pre_tokens: None,
                post_tokens: None,
                dropped_tokens: None,
                duration_ms: None,
            });
        }
        _ => {}
    }
    CodexMapResult::Continue
}

fn map_str<'a>(item: &'a serde_json::Map<String, Value>, key: &str) -> Option<&'a str> {
    item.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn json_str<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn item_id(item: &serde_json::Map<String, Value>) -> Option<String> {
    item.get("id")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn value_as_text(value: Option<&Value>) -> String {
    match value {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Null) | None => String::new(),
        Some(other) => other.to_string(),
    }
}

fn web_search_patterns(item: &serde_json::Map<String, Value>) -> Vec<&str> {
    let mut patterns = Vec::new();
    if let Some(action) = item.get("action") {
        match json_str(action, "type") {
            Some("search") => {
                patterns.extend(
                    action
                        .get("queries")
                        .and_then(Value::as_array)
                        .into_iter()
                        .flatten()
                        .filter_map(Value::as_str),
                );
                patterns.extend(json_str(action, "query"));
            }
            Some("openPage" | "open_page") => patterns.extend(json_str(action, "url")),
            Some("findInPage" | "find_in_page") => {
                patterns.extend(json_str(action, "pattern"));
                patterns.extend(json_str(action, "url"));
            }
            _ => {}
        }
    }
    patterns.extend(map_str(item, "query"));
    let mut seen = HashSet::new();
    patterns
        .into_iter()
        .map(str::trim)
        .filter(|pattern| !pattern.is_empty() && seen.insert(*pattern))
        .collect()
}

fn web_search_result(item: &serde_json::Map<String, Value>) -> String {
    match item.get("results") {
        Some(Value::String(s)) if s == "null" => String::new(),
        Some(Value::Array(entries)) if entries.is_empty() => String::new(),
        results => value_as_text(results),
    }
}

fn item_failed(item: &serde_json::Map<String, Value>) -> bool {
    matches!(
        item.get("status").and_then(|v| v.as_str()),
        Some("failed" | "declined" | "cancelled" | "interrupted")
    ) || match map_str(item, "type") {
        Some("imageGeneration") => item
            .get("failure")
            .is_some_and(|failure| !failure.is_null()),
        Some("mcpToolCall") => item.get("error").is_some_and(|error| !error.is_null()),
        Some("dynamicToolCall") => item.get("success").and_then(Value::as_bool) == Some(false),
        _ => false,
    }
}

/// Codex TUI / app-server progress: `Reconnecting... 7/50` or the same with a parenthetical
/// cause. Also accepts the Chinese TUI string `正在重新连接 12/50`.
fn parse_reconnect_progress(raw: &str) -> Option<(u64, u64)> {
    let lower = raw.to_ascii_lowercase();
    let start = lower
        .find("reconnecting")
        .or_else(|| raw.find("正在重新连接"))?;
    let rest = raw.get(start..)?;
    let digit_at = rest.find(|c: char| c.is_ascii_digit())?;
    let digits = rest.get(digit_at..)?;
    let attempt_len = digits
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(digits.len());
    if attempt_len == 0 {
        return None;
    }
    let attempt: u64 = digits.get(..attempt_len)?.parse().ok()?;
    let after_attempt = digits.get(attempt_len..)?.trim_start();
    let after_slash = after_attempt.strip_prefix('/')?.trim_start();
    let max_len = after_slash
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(after_slash.len());
    if max_len == 0 {
        return None;
    }
    let max: u64 = after_slash.get(..max_len)?.parse().ok()?;
    if attempt == 0 || max == 0 {
        return None;
    }
    Some((attempt, max))
}

fn head_chars(s: &str, n: usize) -> String {
    let mut out = String::new();
    for (i, ch) in s.chars().enumerate() {
        if i >= n {
            out.push('…');
            break;
        }
        out.push(ch);
    }
    out
}

/// Status-line copy for a mid-turn Codex error. StreamStatusLine is English and short
/// (`elapsed · tokens · running`), so this matches: `reconnect 7/50`.
fn mid_turn_error_status_note(raw: &str) -> String {
    if let Some((attempt, max)) = parse_reconnect_progress(raw) {
        return format!("reconnect {attempt}/{max}");
    }
    let hay = raw.to_ascii_lowercase();
    if hay.contains("reconnecting")
        || raw.contains("正在重新连接")
        || hay.contains("responsestreamdisconnected")
        || hay.contains("responsestreamconnectionfailed")
        || hay.contains("httpconnectionfailed")
    {
        return "reconnect".to_string();
    }
    let cause = head_chars(raw.trim(), 80);
    if cause.is_empty() {
        "retry".to_string()
    } else {
        format!("retry · {cause}")
    }
}

/// `account/rateLimits/updated` (sparse snapshot): only speaks up once a limit is actually
/// reached (`rateLimitReachedType` set), naming the window that is full and when it resets —
/// the turn error alone says "usage limit" without telling the user how long to wait.
fn codex_rate_limit_reached_note(params: &Value) -> Option<String> {
    let limits = params.get("rateLimits")?;
    let reached = limits.get("rateLimitReachedType")?.as_str()?;
    if reached.contains("credits_depleted") {
        return Some("credits depleted".to_string());
    }
    let full = ["primary", "secondary"]
        .iter()
        .filter_map(|key| limits.get(*key))
        .filter(|w| w.get("usedPercent").and_then(Value::as_i64).unwrap_or(0) >= 100)
        .max_by_key(|w| w.get("resetsAt").and_then(Value::as_i64).unwrap_or(0));
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let reset = full
        .and_then(|w| w.get("resetsAt").and_then(Value::as_i64))
        .filter(|at| *at > now)
        .map(|at| {
            let mins = (at - now + 59) / 60;
            match (mins / 1440, (mins % 1440) / 60, mins % 60) {
                (0, 0, m) => format!("{m}m"),
                (0, h, m) => format!("{h}h {m}m"),
                (d, h, _) => format!("{d}d {h}h"),
            }
        });
    Some(match reset {
        Some(wait) => format!("usage limit reached · resets in {wait}"),
        None => "usage limit reached".to_string(),
    })
}

/// Fold `codexErrorInfo` (string variant or tagged object) into the message so retry
/// classification can see `UsageLimitExceeded` even when `message` is generic.
fn codex_error_message(error: &Value) -> String {
    let err = error.get("error").unwrap_or(error);
    let message = json_str(err, "message").map(str::trim).unwrap_or("");
    let details = json_str(err, "additionalDetails")
        .map(str::trim)
        .filter(|details| !details.is_empty() && *details != message);
    let message = match (message, details) {
        ("", Some(details)) => details.to_owned(),
        (message, Some(details)) => format!("{message} ({details})"),
        (message, None) => message.to_owned(),
    };
    let info = match err.get("codexErrorInfo") {
        Some(Value::String(s)) => Some(s.trim().to_string()).filter(|s| !s.is_empty()),
        Some(value @ Value::Object(map)) if !map.is_empty() => Some(value.to_string()),
        _ => None,
    };
    let invalid_encrypted_content = [message.as_str(), info.as_deref().unwrap_or_default()]
        .iter()
        .any(|text| {
            let text = text.to_ascii_lowercase();
            text.contains("invalid_encrypted_content") || text.contains("invalidencryptedcontent")
        });
    if invalid_encrypted_content {
        return format!("invalid_encrypted_content: Codex could not continue this conversation. Start a new conversation to continue. {message}");
    }
    match (info.as_deref(), message.as_str()) {
        (Some(info), "") => info.to_string(),
        (Some(info), msg) => format!("{info}: {msg}"),
        (None, "") => "Codex error".to_string(),
        (None, msg) => msg.to_string(),
    }
}

pub(crate) fn codex_message_phase(
    phase: Option<&str>,
) -> Option<crate::chat::ChatMessageSegmentPhase> {
    use crate::chat::ChatMessageSegmentPhase::*;
    match phase? {
        "final_answer" => Some(Answer),
        "partial_answer" => Some(PartialAnswer),
        "commentary" => Some(ToolLoop),
        _ => None,
    }
}

fn emit_thread_item(
    item: &serde_json::Map<String, Value>,
    emitted_tools: &mut HashSet<String>,
    turn_state: &mut CodexTurnState,
    sink: &mut dyn FnMut(UnifiedAgentEvent),
    include_result: bool,
) {
    match item.get("type").and_then(|v| v.as_str()) {
        Some("agentMessage") if !include_result => {
            if let (Some(id), Some(phase)) =
                (item_id(item), codex_message_phase(map_str(item, "phase")))
            {
                turn_state.message_phases.insert(id, phase);
            }
        }
        Some("agentMessage") if include_result => {
            if let (Some(id), Some(text)) =
                (item_id(item), item.get("text").and_then(Value::as_str))
            {
                if emitted_tools.insert(format!("codex-text-{id}")) {
                    let started_phase = turn_state.message_phases.remove(&id);
                    let phase = codex_message_phase(map_str(item, "phase")).or(started_phase);
                    sink(UnifiedAgentEvent::TextItemCompleted {
                        id,
                        text: text.to_string(),
                        phase,
                    });
                }
            }
            // 0.153 async questions are notifications, not reverse RPC. Emit a completed
            // display card; its answer is an ordinary user message, never an approval reply.
            let questions: Vec<Value> = item
                .get("questions")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .enumerate()
                .filter_map(|(index, question)| {
                    if question.get("isSecret").and_then(Value::as_bool) == Some(true) {
                        return None;
                    }
                    let title = json_str(question, "title")?;
                    let options: Vec<Value> = question
                        .get("options")
                        .and_then(Value::as_array)
                        .into_iter()
                        .flatten()
                        .enumerate()
                        .filter_map(|(oi, option)| {
                            let label = option.as_str()?.trim();
                            (!label.is_empty())
                                .then(|| json!({ "id": oi.to_string(), "label": label }))
                        })
                        .collect();
                    Some(
                        json!({ "id": index.to_string(), "prompt": title, "options": options,
                        "allow_custom": true, "allow_multiple": false }),
                    )
                })
                .collect();
            if questions.is_empty() {
                return;
            }
            let Some(id) = item_id(item).map(|id| format!("codex-async-{id}")) else {
                return;
            };
            if !emitted_tools.insert(id.clone()) {
                return;
            }
            sink(UnifiedAgentEvent::ToolUse {
                id: id.clone(),
                name: "request_user_input_async".to_string(),
                input: json!({ "askUser": { "phase": "awaiting", "async": true,
                    "questions": questions, "answers": {} } }),
            });
            sink(UnifiedAgentEvent::ToolResult {
                tool_use_id: id,
                content: String::new(),
                structured_content: None,
                is_error: false,
            });
        }
        Some("reasoning") if include_result => {
            let Some(id) = item_id(item) else { return };
            if !emitted_tools.insert(format!("codex-reasoning-{id}")) {
                return;
            }
            let stream = turn_state.reasoning.remove(&id).unwrap_or_default();
            let snapshot = |key: &str| {
                item.get(key)
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .filter(|text| !text.is_empty())
                    .collect::<Vec<_>>()
                    .join("\n\n")
            };
            let text = match stream.summary {
                Some(false) => snapshot("content"),
                Some(true) => snapshot("summary"),
                None => {
                    let summary = snapshot("summary");
                    if summary.is_empty() {
                        snapshot("content")
                    } else {
                        summary
                    }
                }
            };
            if let Some(delta) = text
                .strip_prefix(&stream.text)
                .filter(|delta| !delta.is_empty())
            {
                sink(UnifiedAgentEvent::ThinkingDelta {
                    delta: delta.to_owned(),
                });
            }
        }
        Some("commandExecution") => {
            emit_command_execution(item, emitted_tools, sink, include_result)
        }
        Some("fileChange") => emit_named_tool(
            item,
            emitted_tools,
            sink,
            include_result,
            "Edit",
            if include_result {
                file_change_input(item)
            } else {
                json!({ "changes": item.get("changes") })
            },
            file_change_result(item),
        ),
        Some("mcpToolCall") => {
            let server = map_str(item, "server").unwrap_or("mcp");
            let tool = map_str(item, "tool").unwrap_or("tool");
            let name = format!("mcp__{server}__{tool}");
            let input = item.get("arguments").cloned().unwrap_or(Value::Null);
            let result = if item_failed(item) {
                item.get("error")
                    .and_then(|error| json_str(error, "message"))
                    .map(str::to_owned)
                    .unwrap_or_else(|| value_as_text(item.get("error")))
            } else {
                value_as_text(item.get("result"))
            };
            emit_named_tool(
                item,
                emitted_tools,
                sink,
                include_result,
                &name,
                input,
                result,
            );
        }
        Some("webSearch") => {
            let patterns = web_search_patterns(item);
            let query = patterns.first().copied().unwrap_or("");
            let mut input = serde_json::Map::from_iter([
                ("query".to_string(), json!(query)),
                ("queries".to_string(), json!(patterns)),
            ]);
            if let Some(action) = item.get("action") {
                match json_str(action, "type") {
                    Some("openPage" | "open_page") => {
                        input.insert("action".to_string(), json!("openPage"));
                        if let Some(url) = json_str(action, "url") {
                            input.insert("url".to_string(), json!(url));
                        }
                    }
                    Some("findInPage" | "find_in_page") => {
                        input.insert("action".to_string(), json!("findInPage"));
                        if let Some(pattern) = json_str(action, "pattern") {
                            input.insert("pattern".to_string(), json!(pattern));
                        }
                        if let Some(url) = json_str(action, "url") {
                            input.insert("url".to_string(), json!(url));
                        }
                    }
                    _ => {}
                }
            }
            emit_named_tool(
                item,
                emitted_tools,
                sink,
                include_result,
                "web_search",
                Value::Object(input),
                web_search_result(item),
            );
        }
        // 0.148 schema：插件 / 动态工具；以前落进 `_` 整张卡消失。
        Some("dynamicToolCall") => {
            let tool = map_str(item, "tool").unwrap_or("tool");
            let name = match map_str(item, "namespace") {
                Some(ns) => format!("{ns}__{tool}"),
                None => tool.to_string(),
            };
            let input = item.get("arguments").cloned().unwrap_or(Value::Null);
            // The host's answered card already contains the public answers. An echoed tool
            // output can include private answers even when the completed item omits its schema.
            let result = if crate::external_agents::ask_user::is_codex_question_tool(&name) {
                String::new()
            } else {
                dynamic_tool_result(item)
            };
            emit_named_tool(
                item,
                emitted_tools,
                sink,
                include_result,
                &name,
                input,
                result,
            );
        }
        Some("imageGeneration") => {
            let prompt = map_str(item, "revisedPrompt").unwrap_or("");
            let mut input = serde_json::Map::from_iter([("prompt".to_string(), json!(prompt))]);
            if let Some(path) = map_str(item, "savedPath") {
                input.insert("savedPath".to_string(), json!(path));
            }
            emit_named_tool(
                item,
                emitted_tools,
                sink,
                include_result,
                "image_generation",
                Value::Object(input),
                image_generation_result(item),
            );
        }
        Some("sleep") => {
            let duration_ms = item.get("durationMs").cloned().unwrap_or(Value::Null);
            emit_named_tool(
                item,
                emitted_tools,
                sink,
                include_result,
                "sleep",
                json!({ "durationMs": duration_ms }),
                match duration_ms.as_u64() {
                    Some(ms) => format!("{ms}ms"),
                    None => duration_ms.to_string(),
                },
            );
        }
        Some("clock") => {
            let duration_ms = item.get("durationMs").cloned().unwrap_or(Value::Null);
            let current_time = map_str(item, "currentTime")
                .or_else(|| map_str(item, "time"))
                .or_else(|| map_str(item, "now"))
                .map(str::to_string);
            let result = if let Some(time) = current_time.as_deref() {
                time.to_string()
            } else {
                match duration_ms.as_u64() {
                    Some(ms) => format!("{ms}ms"),
                    None => item
                        .get("status")
                        .and_then(Value::as_str)
                        .unwrap_or("completed")
                        .to_string(),
                }
            };
            emit_named_tool(
                item,
                emitted_tools,
                sink,
                include_result,
                "clock",
                json!({
                    "durationMs": duration_ms,
                    "currentTime": current_time,
                }),
                result,
            );
        }
        Some("collabToolCall") | Some("collabAgentToolCall") => {
            emit_collab_tool_call(item, emitted_tools, sink, include_result);
        }
        Some("subAgentActivity") => emit_subagent_activity(item, emitted_tools, sink),
        // `/review` 进出审查模式（0.160 `enteredReviewMode` / `exitedReviewMode {review}`）。
        // 退出那一项带的是审查结论本身，丢掉的话 `/review` 跑完界面上什么都没有。
        Some("exitedReviewMode") if include_result => {
            let review = map_str(item, "review").unwrap_or("").trim();
            let Some(id) = item_id(item) else {
                return;
            };
            if review.is_empty() || !emitted_tools.insert(format!("codex-review-{id}")) {
                return;
            }
            sink(UnifiedAgentEvent::TextDelta {
                delta: format!("\n\n{review}\n"),
            });
        }
        Some("enteredReviewMode") if include_result => {
            if let Some(review) = map_str(item, "review").filter(|r| !r.trim().is_empty()) {
                sink(UnifiedAgentEvent::StatusNote {
                    text: format!(
                        "review · {}",
                        review.trim().chars().take(120).collect::<String>()
                    ),
                });
            }
        }
        // `hookPrompt`（用户自己配的 hook 往对话里注入的文本）与 `functionCallOutput`
        // （动态工具的原始输出，已由 dynamicToolCall 卡承载）有意不接：前者与 claude 的
        // hook_* 同理是用户侧配置的回声，后者重复。
        Some("plan") if include_result => {
            let Some(id) = item_id(item).map(|id| format!("codex-plan-{id}")) else {
                return;
            };
            if let Some(text) = item
                .get("text")
                .and_then(Value::as_str)
                .filter(|text| !text.is_empty())
            {
                if emitted_tools.insert(id.clone()) {
                    sink(UnifiedAgentEvent::TextItemCompleted {
                        id,
                        text: text.to_owned(),
                        phase: Some(crate::chat::ChatMessageSegmentPhase::Answer),
                    });
                }
            }
        }
        Some("imageView") => {
            let path = map_str(item, "path").unwrap_or("");
            emit_named_tool(
                item,
                emitted_tools,
                sink,
                include_result,
                "image_view",
                json!({ "path": path }),
                path.to_string(),
            );
        }
        _ => {}
    }
}

fn dynamic_tool_result(item: &serde_json::Map<String, Value>) -> String {
    if let Some(items) = item.get("contentItems").and_then(Value::as_array) {
        let texts: Vec<String> = items
            .iter()
            .filter_map(|entry| json_str(entry, "text").map(str::to_string))
            .collect();
        if !texts.is_empty() {
            return texts.join("\n");
        }
    }
    if item_failed(item) {
        return "failed".to_string();
    }
    item.get("status")
        .and_then(Value::as_str)
        .unwrap_or("completed")
        .to_string()
}

fn image_generation_result(item: &serde_json::Map<String, Value>) -> String {
    if let Some(failure) = item.get("failure").filter(|failure| !failure.is_null()) {
        return json_str(failure, "message")
            .map(str::to_owned)
            .unwrap_or_else(|| value_as_text(Some(failure)));
    }
    if let Some(path) = map_str(item, "savedPath") {
        return path.to_string();
    }
    let result = value_as_text(item.get("result"));
    if !result.is_empty() {
        return result;
    }
    item.get("status")
        .and_then(Value::as_str)
        .unwrap_or("completed")
        .to_string()
}

fn file_change_input(item: &serde_json::Map<String, Value>) -> Value {
    let mut files = Vec::new();
    let (mut additions, mut removals) = (0, 0);
    for change in item
        .get("changes")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let Some(path) = json_str(change, "path") else {
            continue;
        };
        let dest = change
            .pointer("/kind/move_path")
            .and_then(Value::as_str)
            .filter(|path| !path.is_empty())
            .unwrap_or(path);
        let operation = match change
            .pointer("/kind/type")
            .and_then(Value::as_str)
            .or_else(|| json_str(change, "kind"))
        {
            Some("add") => "create",
            Some("delete") => "delete",
            _ => "edit",
        };
        let diff = file_change_diff(
            path,
            dest,
            operation,
            change.get("diff").and_then(Value::as_str).unwrap_or(""),
        );
        let diff = diff.trim_end_matches('\n');
        let (added, removed) = diff
            .lines()
            .skip_while(|line| !line.starts_with("@@ "))
            .fold((0, 0), |(added, removed), line| {
                (
                    added + usize::from(line.starts_with('+')),
                    removed + usize::from(line.starts_with('-')),
                )
            });
        additions += added;
        removals += removed;
        files.push(json!({
            "path": dest, "operation": operation, "diff": diff,
            "additions": added, "removals": removed,
        }));
    }
    json!({
        "ok": !item_failed(item), "path": files.first().and_then(|file| json_str(file, "path")),
        "files": files, "additions": additions, "removals": removals,
    })
}

fn file_change_diff(old_path: &str, new_path: &str, operation: &str, diff: &str) -> String {
    let diff = match diff.rsplit_once("\n\nMoved to: ") {
        Some((patch, destination)) if old_path != new_path && destination == new_path => patch,
        _ => diff,
    };
    if operation == "edit" && diff.starts_with("diff --git ") {
        return diff.to_string();
    }
    let old = json!(format!("a/{old_path}"));
    let new = json!(format!("b/{new_path}"));
    let header = format!("diff --git {old} {new}\n");
    if operation == "edit" && diff.starts_with("--- ") {
        return format!("{header}{diff}");
    }
    let missing = "/dev/null";
    let (old, new) = (old.to_string(), new.to_string());
    let (before, after) = match operation {
        "create" => (missing, new.as_str()),
        "delete" => (old.as_str(), missing),
        _ => (old.as_str(), new.as_str()),
    };
    let mut patch = format!("{header}--- {before}\n+++ {after}\n");
    if operation == "edit" || diff.is_empty() {
        patch.push_str(diff);
        return patch;
    }
    // Codex sends the raw contents of added and deleted files as the diff.
    let lines = diff.split_terminator('\n');
    let count = lines.clone().count();
    let sign = if operation == "create" {
        patch.push_str(&format!("@@ -0,0 +1,{count} @@\n"));
        '+'
    } else {
        patch.push_str(&format!("@@ -1,{count} +0,0 @@\n"));
        '-'
    };
    for line in lines {
        patch.push(sign);
        patch.push_str(line);
        patch.push('\n');
    }
    if !diff.ends_with('\n') {
        patch.push_str("\\ No newline at end of file\n");
    }
    patch
}

fn file_change_result(item: &serde_json::Map<String, Value>) -> String {
    let paths: Vec<String> = item
        .get("changes")
        .and_then(Value::as_array)
        .map(|changes| {
            changes
                .iter()
                .filter_map(|change| json_str(change, "path").map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    if paths.is_empty() {
        item.get("status")
            .and_then(Value::as_str)
            .unwrap_or("completed")
            .to_string()
    } else {
        paths.join("\n")
    }
}

fn emit_named_tool(
    item: &serde_json::Map<String, Value>,
    emitted_tools: &mut HashSet<String>,
    sink: &mut dyn FnMut(UnifiedAgentEvent),
    include_result: bool,
    name: &str,
    input: Value,
    result: String,
) {
    let Some(id) = item_id(item) else {
        return;
    };
    let structured_content = if include_result && map_str(item, "type") == Some("fileChange") {
        let files = input["files"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or_default();
        let diff = files
            .iter()
            .filter_map(|file| json_str(file, "diff"))
            .filter(|diff| !diff.is_empty())
            .collect::<Vec<_>>()
            .join("\n");
        (!diff.is_empty()).then(|| {
            let mut data = json!({"diff": diff});
            if let [file] = files {
                if let Some(path) = json_str(file, "path") {
                    data["filePath"] = json!(path);
                }
            }
            data
        })
    } else {
        None
    };
    if emitted_tools.insert(id.clone()) {
        sink(UnifiedAgentEvent::ToolUse {
            id: id.clone(),
            name: name.to_string(),
            input,
        });
    } else if include_result
        && matches!(
            map_str(item, "type"),
            Some("fileChange" | "webSearch" | "imageGeneration" | "sleep" | "clock")
        )
    {
        sink(UnifiedAgentEvent::ToolInputUpdated {
            tool_use_id: id.clone(),
            input,
        });
    }
    if !include_result {
        return;
    }
    sink(UnifiedAgentEvent::ToolResult {
        tool_use_id: id,
        content: result,
        structured_content,
        is_error: item_failed(item),
    });
}

fn emit_plan_update(params: &Value, sink: &mut dyn FnMut(UnifiedAgentEvent)) {
    if let Some(text) = json_str(params, "explanation")
        .map(str::trim)
        .filter(|text| !text.is_empty())
    {
        sink(UnifiedAgentEvent::StatusNote {
            text: text.to_owned(),
        });
    }
    let Some(plan) = params.get("plan").and_then(Value::as_array) else {
        return;
    };
    let todos: Vec<Value> = plan
        .iter()
        .filter_map(|entry| {
            let step = json_str(entry, "step")?;
            let status = match entry.get("status").and_then(Value::as_str) {
                Some("inProgress") | Some("in_progress") => "in_progress",
                Some("completed") => "completed",
                Some("pending") => "pending",
                _ => "pending",
            };
            Some(json!({ "content": step, "status": status }))
        })
        .collect();
    if todos.is_empty() && !plan.is_empty() {
        return;
    }
    sink(UnifiedAgentEvent::TodoWrite {
        todos: json!({ "todos": todos }),
    });
}

// ---- Codex 原生子代理 ----
//
// 一个子线程 = 一个子代理 = 一张 `subagent` 卡（卡上 `provider: "codex"`，前端画成子代理时间线行）。
// 派出有两种上报：旧版 `collabAgentToolCall {tool:"spawnAgent", receiverThreadIds}`，
// 新版 `subAgentActivity {kind:"started", agentThreadId, agentPath}`。两者按子线程 id 去重。
// `wait` / `closeAgent` / `sendInput` 等调用不建卡，只把 `agentsStates[线程]` 的
// `{status, message}` 写回对应子代理；`subAgentActivity` 的 completed / interrupted 同理。
// 子代理的回答在子线程自己的 `agentMessage` 里，由 `run_turn` 收集后补进终态摘要。
// 状态都记在 `emitted_tools` 里（按键前缀区分），重放 item/started + item/completed 时幂等。

const CODEX_SUBAGENT_THREAD: &str = "codex-subagent-thread:";
const CODEX_SUBAGENT_BIND: &str = "codex-subagent-bind:";
const CODEX_SUBAGENT_RESUME: &str = "codex-subagent-resume:";
const CODEX_SUBAGENT_DONE: &str = "codex-subagent-done:";
const CODEX_SUBAGENT_TITLE_CHARS: usize = 72;
const CODEX_CHILD_STEPS_MAX: usize = 20;
/// 后台任务面板用它认出 Codex 子代理（OpenAI 图标、显示名而不是整段任务）。
const CODEX_SUBAGENT_TASK_KIND: &str = "codex_agent";

fn codex_subagent_known(emitted_tools: &HashSet<String>, thread_id: &str) -> bool {
    emitted_tools.contains(&format!("{CODEX_SUBAGENT_THREAD}{thread_id}"))
}

fn collab_tool_kind(item: &serde_json::Map<String, Value>) -> String {
    item.get("tool")
        .and_then(Value::as_str)
        .unwrap_or("")
        .replace(['-', '_'], "")
        .to_ascii_lowercase()
}

/// 本次调用涉及的子线程：新版 `receiverThreadIds`，旧版 `newThreadId` / `receiverThreadId`。
fn collab_child_ids(item: &serde_json::Map<String, Value>) -> Vec<String> {
    let mut ids: Vec<String> = item
        .get("receiverThreadIds")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|id| id.as_str().map(str::trim).filter(|s| !s.is_empty()))
        .map(str::to_string)
        .collect();
    for key in ["newThreadId", "receiverThreadId"] {
        if let Some(id) = map_str(item, key) {
            if !ids.iter().any(|known| known == id) {
                ids.push(id.to_string());
            }
        }
    }
    ids
}

/// 卡片标题：代理路径的最后一段（`/root/say_hello` → `say_hello`），否则取任务前 72 个字符。
fn codex_subagent_title(agent_path: Option<&str>, prompt: &str) -> String {
    if let Some(name) = agent_path
        .and_then(|path| path.trim_end_matches('/').rsplit('/').next())
        .map(str::trim)
        .filter(|name| !name.is_empty())
    {
        return name.to_string();
    }
    let prompt = prompt.split_whitespace().collect::<Vec<_>>().join(" ");
    if prompt.chars().count() <= CODEX_SUBAGENT_TITLE_CHARS {
        return prompt;
    }
    let mut title: String = prompt
        .chars()
        .take(CODEX_SUBAGENT_TITLE_CHARS - 1)
        .collect();
    title.push('…');
    title
}

/// 登记一张子代理卡与子线程的绑定：首次见到 `card_id` 时建卡，随后若 `item/completed`
/// 补齐了 `model` / `receiverThreadId` 则更新入参，并发出派出回执与后台任务运行态。
fn register_codex_subagent(
    card_id: &str,
    thread_id: &str,
    title: &str,
    prompt: &str,
    model: Option<&str>,
    emitted_tools: &mut HashSet<String>,
    sink: &mut dyn FnMut(UnifiedAgentEvent),
) {
    let input = json!({
        "provider": "codex",
        "description": title,
        "prompt": prompt,
        "model": model,
        "receiverThreadId": thread_id,
    });
    let first_card = emitted_tools.insert(card_id.to_string());
    if first_card {
        sink(UnifiedAgentEvent::ToolUse {
            id: card_id.to_string(),
            name: "subagent".to_string(),
            input: input.clone(),
        });
    }
    emitted_tools.insert(format!("{CODEX_SUBAGENT_THREAD}{thread_id}"));
    if !emitted_tools.insert(format!("{CODEX_SUBAGENT_BIND}{card_id}:{thread_id}")) {
        return;
    }
    if !first_card {
        sink(UnifiedAgentEvent::ToolInputUpdated {
            tool_use_id: card_id.to_string(),
            input,
        });
    }
    sink(UnifiedAgentEvent::ToolResult {
        tool_use_id: card_id.to_string(),
        content: format!("started subagent {thread_id}"),
        structured_content: None,
        is_error: false,
    });
    sink(UnifiedAgentEvent::BackgroundTask {
        task_id: thread_id.to_string(),
        status: "running".to_string(),
        kind: Some(CODEX_SUBAGENT_TASK_KIND.to_string()),
        description: Some(title.to_string()),
        summary: None,
        tool_use_id: None,
    });
}

/// 子代理状态变化。终态只落一次（之后的 `closeAgent` 回报 shutdown 不会把已完成改成中断）；
/// 重新运行（`sendInput` / `resumeAgent`）清掉终态标记，下一次终态再写回结果。
fn update_codex_subagent(
    thread_id: &str,
    status: &str,
    message: Option<&str>,
    emitted_tools: &mut HashSet<String>,
    sink: &mut dyn FnMut(UnifiedAgentEvent),
) {
    if !codex_subagent_known(emitted_tools, thread_id) {
        return;
    }
    let done_key = format!("{CODEX_SUBAGENT_DONE}{thread_id}");
    let terminal = match status {
        "completed" => "completed",
        "errored" | "notFound" | "failed" => "failed",
        "interrupted" | "shutdown" => "stopped",
        _ => {
            emitted_tools.remove(&done_key);
            if let Some(preview) = message.filter(|text| !text.trim().is_empty()) {
                sink(UnifiedAgentEvent::SubagentProgress {
                    task_id: thread_id.to_string(),
                    status: "running".to_string(),
                    preview: preview.to_string(),
                    steps: Vec::new(),
                });
            }
            return;
        }
    };
    if !emitted_tools.insert(done_key) {
        return;
    }
    sink(UnifiedAgentEvent::BackgroundTask {
        task_id: thread_id.to_string(),
        status: terminal.to_string(),
        kind: Some(CODEX_SUBAGENT_TASK_KIND.to_string()),
        description: None,
        summary: message
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .map(str::to_string),
        tool_use_id: None,
    });
}

fn emit_collab_tool_call(
    item: &serde_json::Map<String, Value>,
    emitted_tools: &mut HashSet<String>,
    sink: &mut dyn FnMut(UnifiedAgentEvent),
    include_result: bool,
) {
    let Some(id) = item_id(item) else {
        return;
    };
    let kind = collab_tool_kind(item);
    if kind == "spawnagent" {
        let prompt = map_str(item, "prompt").unwrap_or("");
        let title = codex_subagent_title(None, prompt);
        let model = map_str(item, "model");
        let children = collab_child_ids(item);
        if children.is_empty() {
            // 线程还没建好（item/started）先占卡；完成时仍没有线程就是派出失败。
            if emitted_tools.insert(id.clone()) {
                sink(UnifiedAgentEvent::ToolUse {
                    id: id.clone(),
                    name: "subagent".to_string(),
                    input: json!({
                        "provider": "codex",
                        "description": title,
                        "prompt": prompt,
                        "model": model,
                    }),
                });
            }
            if include_result {
                sink(UnifiedAgentEvent::ToolResult {
                    tool_use_id: id,
                    content: "Codex did not start a subagent thread.".to_string(),
                    structured_content: None,
                    is_error: true,
                });
            }
            return;
        }
        for (index, thread_id) in children.iter().enumerate() {
            let card_id = if index == 0 {
                id.clone()
            } else {
                format!("{id}:{thread_id}")
            };
            register_codex_subagent(
                &card_id,
                thread_id,
                &title,
                prompt,
                model,
                emitted_tools,
                sink,
            );
        }
    } else if matches!(kind.as_str(), "sendinput" | "resumeagent") {
        let prompt = map_str(item, "prompt")
            .or_else(|| map_str(item, "message"))
            .unwrap_or("");
        let title = codex_subagent_title(None, prompt);
        let model = map_str(item, "model");
        let children = collab_child_ids(item);
        for (index, thread_id) in children.iter().enumerate() {
            let card_id = if index == 0 {
                id.clone()
            } else {
                format!("{id}:{thread_id}")
            };
            let resume_key = format!("{CODEX_SUBAGENT_RESUME}{card_id}:{thread_id}");
            let done_key = format!("{CODEX_SUBAGENT_DONE}{thread_id}");
            // 仅当目标子线程尚未登记或上一轮已终态收尾时，为新一轮续跑建卡并清掉终态锁；
            // 同轮运行中途的 sendInput 只做引导，不抢原卡归属。
            let restarting = emitted_tools.contains(&resume_key)
                || !codex_subagent_known(emitted_tools, thread_id)
                || emitted_tools.remove(&done_key);
            if restarting {
                emitted_tools.insert(resume_key);
                register_codex_subagent(
                    &card_id,
                    thread_id,
                    if title.is_empty() { "subagent" } else { &title },
                    prompt,
                    model,
                    emitted_tools,
                    sink,
                );
            }
        }
        // sendInput / resumeAgent 完成帧里的 agentsStates 仍是唤醒前的旧快照（常为上一轮的
        // completed + 旧回答），不能拿它提前关掉刚唤醒的卡；真正终态由随后的 wait 或子线程事件给出。
        return;
    }
    if !include_result {
        return;
    }
    let Some(states) = item.get("agentsStates").and_then(Value::as_object) else {
        return;
    };
    for (thread_id, state) in states {
        let status = json_str(state, "status").unwrap_or("");
        update_codex_subagent(
            thread_id,
            status,
            json_str(state, "message"),
            emitted_tools,
            sink,
        );
    }
}

fn emit_subagent_activity(
    item: &serde_json::Map<String, Value>,
    emitted_tools: &mut HashSet<String>,
    sink: &mut dyn FnMut(UnifiedAgentEvent),
) {
    let Some(thread_id) = map_str(item, "agentThreadId") else {
        return;
    };
    match map_str(item, "kind") {
        Some(kind @ ("started" | "interacted")) => {
            let Some(id) = item_id(item) else {
                return;
            };
            let known = codex_subagent_known(emitted_tools, thread_id);
            let done_key = format!("{CODEX_SUBAGENT_DONE}{thread_id}");
            let register = match kind {
                "interacted" => known && emitted_tools.remove(&done_key),
                _ => !known,
            };
            if !register {
                return;
            }
            let title = codex_subagent_title(map_str(item, "agentPath"), "");
            register_codex_subagent(&id, thread_id, &title, "", None, emitted_tools, sink);
        }
        Some(kind @ ("completed" | "interrupted")) => {
            update_codex_subagent(thread_id, kind, None, emitted_tools, sink);
        }
        _ => {}
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ChildThreadUpdate {
    thread_id: String,
    preview: String,
    steps: Vec<String>,
}

fn codex_child_tool_step(item: &Value) -> Option<String> {
    let kind = json_str(item, "type")?;
    let label = match kind {
        "commandExecution" => {
            let cmd = json_str(item, "command")?;
            format!(
                "Bash {}",
                cmd.split_whitespace().collect::<Vec<_>>().join(" ")
            )
        }
        "mcpToolCall" => {
            let tool = json_str(item, "tool").unwrap_or("mcp");
            match json_str(item, "server") {
                Some(server) if !server.is_empty() => format!("{server}/{tool}"),
                _ => tool.to_string(),
            }
        }
        "dynamicToolCall" => json_str(item, "tool")?.to_string(),
        "fileChange" => {
            let first_path = item
                .get("changes")
                .and_then(Value::as_array)
                .and_then(|changes| changes.first())
                .and_then(|change| json_str(change, "path"));
            match first_path {
                Some(path) => format!("Edit {path}"),
                None => "Edit".to_string(),
            }
        }
        "webSearch" => match json_str(item, "query") {
            Some(query) => format!("Search {query}"),
            None => "Search".to_string(),
        },
        _ => return None,
    };
    let trimmed = label.trim();
    if trimmed.is_empty() {
        return None;
    }
    let count = trimmed.chars().count();
    Some(if count <= 240 {
        trimmed.to_string()
    } else {
        let mut head: String = trimmed.chars().take(239).collect();
        head.push('…');
        head
    })
}

/// 子线程（子代理）在这条连接上的状态。子线程的通知不进父回答，只取：
/// 最新一条回答（子代理终态没带摘要时补上，新版协议的 `agentsStates` 常为空）、
/// 工具步骤摘要，以及在跑的 turn（后台任务面板「停止」时打断它）。
#[derive(Default)]
struct CodexChildThreads {
    replies: HashMap<String, String>,
    steps: HashMap<String, Vec<String>>,
    turns: HashMap<String, String>,
    kivio_tools: HashSet<String>,
}

impl CodexChildThreads {
    /// 记下一条子线程通知；产生可展示的回答或步骤变化时返回进度快照。
    fn observe(&mut self, method: &str, params: &Value) -> Option<ChildThreadUpdate> {
        let thread_id = json_str(params, "threadId")?.to_string();
        match method {
            "turn/started" => {
                self.replies.remove(&thread_id);
                self.steps.remove(&thread_id);
                if let Some(turn) = params.pointer("/turn/id").and_then(Value::as_str) {
                    self.turns.insert(thread_id, turn.to_string());
                }
                None
            }
            "turn/completed" => {
                self.turns.remove(&thread_id);
                None
            }
            "item/started" => {
                let item = params.get("item")?;
                let step = codex_child_tool_step(item)?;
                let entry = self.steps.entry(thread_id.clone()).or_default();
                if entry.last() == Some(&step) {
                    return None;
                }
                entry.push(step);
                if entry.len() > CODEX_CHILD_STEPS_MAX {
                    let drop = entry.len() - CODEX_CHILD_STEPS_MAX;
                    entry.drain(0..drop);
                }
                let steps = entry.clone();
                let preview = self.replies.get(&thread_id).cloned().unwrap_or_default();
                Some(ChildThreadUpdate {
                    thread_id,
                    preview,
                    steps,
                })
            }
            "item/completed" => {
                let item = params.get("item")?;
                if json_str(item, "type") != Some("agentMessage") {
                    return None;
                }
                let text = json_str(item, "text")?.to_string();
                self.replies.insert(thread_id.clone(), text.clone());
                let steps = self.steps.get(&thread_id).cloned().unwrap_or_default();
                Some(ChildThreadUpdate {
                    thread_id,
                    preview: text,
                    steps,
                })
            }
            _ => None,
        }
    }

    /// 打断子线程当前这一轮；子线程没在跑就没有可打断的。
    fn interrupt_params(&self, thread_id: &str) -> Option<Value> {
        let turn = self.turns.get(thread_id)?;
        Some(turn_interrupt_params(thread_id, Some(turn)))
    }

    /// 终态子代理没有摘要时，用子线程最后一条回答补上。
    fn fill_summary(&self, event: &mut UnifiedAgentEvent) {
        if let UnifiedAgentEvent::BackgroundTask {
            task_id,
            status,
            summary,
            ..
        } = event
        {
            if status != "running" && summary.is_none() {
                *summary = self.replies.get(task_id.as_str()).cloned();
            }
        }
    }
}

/// A `commandExecution` ThreadItem (camelCase wire shape) maps to a Bash tool use / result.
fn emit_command_execution(
    item: &serde_json::Map<String, Value>,
    emitted_tools: &mut HashSet<String>,
    sink: &mut dyn FnMut(UnifiedAgentEvent),
    include_result: bool,
) {
    if item.get("type").and_then(|v| v.as_str()) != Some("commandExecution") {
        return;
    }
    let id = match item
        .get("id")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
    {
        Some(id) => id.to_string(),
        None => return,
    };
    let command = item
        .get("command")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let command_actions = item
        .get("commandActions")
        .and_then(Value::as_array)
        .filter(|actions| !actions.is_empty())
        .cloned();
    let input = match &command_actions {
        Some(actions) => json!({ "command": command, "commandActions": actions }),
        None => json!({ "command": command }),
    };
    if emitted_tools.insert(id.clone()) {
        sink(UnifiedAgentEvent::ToolUse {
            id: id.clone(),
            name: "Bash".to_string(),
            input,
        });
    } else if include_result && command_actions.is_some() {
        sink(UnifiedAgentEvent::ToolInputUpdated {
            tool_use_id: id.clone(),
            input,
        });
    }
    if !include_result {
        return;
    }
    let content = item
        .get("aggregatedOutput")
        .map(|value| match value {
            Value::String(s) => s.clone(),
            _ => value.to_string(),
        })
        .unwrap_or_default();
    let exit_code = item.get("exitCode").and_then(Value::as_i64);
    let status = match map_str(item, "status") {
        Some("declined") => Some("declined"),
        Some("interrupted" | "cancelled") => Some("interrupted"),
        _ => None,
    };
    let is_error = item_failed(item) || exit_code.is_some_and(|code| code != 0);
    let structured_content = if exit_code.is_some() || status.is_some() {
        let mut result = json!({});
        if let Some(code) = exit_code {
            result["exitCode"] = json!(code);
        }
        if let Some(status) = status {
            result["status"] = json!(status);
        }
        Some(result)
    } else {
        None
    };
    sink(UnifiedAgentEvent::ToolResult {
        tool_use_id: id,
        content,
        structured_content,
        is_error,
    });
}

// ===========================================================================================
// Persistent session (Phase 2): keep the app-server process alive across turns.
// ===========================================================================================

/// `/compact` must NOT be sent as prompt text — codex treats it as a plain user message (the
/// model just role-plays a compaction while the real context keeps growing). The app-server
/// protocol compacts via the dedicated `thread/compact/start` RPC instead.
fn is_compact_slash(prompt: &str) -> bool {
    prompt.trim() == "/compact"
}

/// Normalize conversation-stored effort before `turn/start`.
///
/// Curated catalog dropped `none`/`minimal` and added `max`/`ultra`. Legacy sessions may still
/// hold the old ids — omit them rather than send a value the picker no longer offers.
pub fn normalize_codex_effort(raw: Option<&str>) -> Option<String> {
    let raw = raw.map(str::trim).filter(|s| !s.is_empty())?;
    let lower = raw.to_ascii_lowercase();
    match lower.as_str() {
        "default" | "none" | "minimal" | "off" | "auto" | "unset" => None,
        "low" | "medium" | "high" | "xhigh" | "max" | "ultra" => Some(lower),
        _ => None,
    }
}

/// Build the `turn/start` params, applying the per-turn `model` / reasoning `effort` (R4: codex
/// applies both every turn, so a mid-session switch takes effect on the next turn). Pure so the
/// per-turn application is unit-testable.
///
/// Carry the server-resolved policy every turn: `sandboxPolicy` is sticky, including after
/// a resumed plan turn. Keep its configured network access and writable roots rather than
/// constructing a workspace-write policy with protocol defaults. Runtime workspace roots
/// remain independent; an empty extra list must not clear the thread's existing roots.
///
/// `approval_policy` is sent every turn so a live thread that started under `never` still
/// picks up `on-request` after this adapter change (and the 「完全」档 can switch back).
fn build_codex_turn_params(
    thread_id: &str,
    cwd: &str,
    input: Vec<Value>,
    model: Option<&str>,
    effort: Option<&str>,
    extra_writable_roots: &[String],
    approval_policy: &Value,
    sandbox_policy: &Value,
) -> Value {
    let mut turn_params = json!({
        "threadId": thread_id,
        "input": input,
        "cwd": cwd,
        "approvalPolicy": approval_policy,
        "sandboxPolicy": sandbox_policy,
        // Catalog defaults can be `none`, which leaves the reasoning lane empty (T3 Code
        // requests summaries on every turn for the same reason).
        "summary": "detailed",
    });
    if let Some(effort) = normalize_codex_effort(effort) {
        turn_params["effort"] = json!(effort);
    }
    if let Some(model) = model {
        turn_params["model"] = json!(model);
    }
    if extra_writable_roots
        .iter()
        .any(|path| !path.trim().is_empty())
    {
        turn_params["runtimeWorkspaceRoots"] =
            json!(runtime_workspace_roots(cwd, extra_writable_roots));
        if sandbox_policy["type"] == "workspaceWrite" {
            let existing = sandbox_policy["writableRoots"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str);
            let mut roots: Vec<_> = existing.map(str::to_owned).collect();
            for path in extra_writable_roots
                .iter()
                .map(|path| absolute_workspace_path(path))
            {
                if !path.is_empty() && !roots.contains(&path) {
                    roots.push(path);
                }
            }
            turn_params["sandboxPolicy"]["writableRoots"] = json!(roots);
        }
    }
    turn_params
}

/// 每轮显式带上 collaboration mode（t3code 同款）：模式记在线程上，续接 / 换档后不显式发
/// `default` 的话，上一次的计划模式会一直粘着。拿不到模型（必填）时不发，退回线程现状。
fn codex_collaboration_mode(
    plan_mode: bool,
    model: Option<&str>,
    effort: Option<&str>,
) -> Option<Value> {
    let model = model.map(str::trim).filter(|m| !m.is_empty())?;
    Some(json!({
        "mode": if plan_mode { CODEX_PLAN_MODE } else { "default" },
        "settings": {
            "model": model,
            "reasoning_effort": effort,
            "developer_instructions": null,
        },
    }))
}

fn local_image_items(
    cli_bin: &Path,
    images: &[crate::external_agents::attachments::ImageBlock],
) -> Vec<Value> {
    crate::external_agents::attachments::materialize_images_to_tempdir(images)
        .into_iter()
        .map(|path| {
            let path = crate::external_agents::wsl::path_for_cli(cli_bin, &path);
            json!({ "type": "localImage", "path": path.to_string_lossy() })
        })
        .collect()
}

/// A live Codex app-server connection: one `thread/start` (or `thread/resume`), then many
/// `turn/start` calls over the same process. Owned exclusively by its actor task.
pub struct CodexAppServerSession {
    child: Child,
    stdin: AgentStdin,
    reader: Lines<BufReader<AgentStdout>>,
    thread_id: String,
    cwd: String,
    cli_bin: PathBuf,
    next_id: u64,
    emitted_tools: HashSet<String>,
    /// 服务端当前活跃轮次的 turn id（取自任意一条带 `turnId` 的通知）。
    /// `turn/steer` 的 `expectedTurnId` 前置条件要用它；轮末清空。
    active_turn_id: Option<String>,
    seen_turn_ids: HashSet<String>,
    /// Codex 子代理（子线程）的回答与在跑的 turn。
    child_threads: CodexChildThreads,
    /// Ring-buffered stderr tail (N1), joined on close / error for diagnostics.
    stderr_tail: tokio::task::JoinHandle<String>,
    /// Resolved approval policy sent on thread setup and each turn.
    approval_policy: Value,
    /// Server-resolved policy for the selected capsule, including configured network/roots.
    sandbox_policy: Value,
    /// 底栏选的是「计划」档：每轮带 `collaborationMode {mode:"plan"}`。
    plan_mode: bool,
    /// thread/start / resume 回报的模型，`collaborationMode.settings.model` 的兜底。
    thread_model: Option<String>,
    service_tier: Option<String>,
    workspace_write_policy: Option<Value>,
    pending_sandbox: Option<Option<String>>,
    pending_service_tier: Option<Option<String>>,
    mcp_config: Value,
    developer_instructions: String,
    pending_developer_instructions: Option<String>,
    pending_mentions: Vec<(String, String)>,
}

/// Handshake timeouts (缺陷 4 / R3): 30s each, up from 15/20s.
const CODEX_INITIALIZE_TIMEOUT: Duration = Duration::from_secs(30);
const CODEX_THREAD_START_TIMEOUT: Duration = Duration::from_secs(30);
/// Resume replays the on-disk rollout. A long project thread can exceed the start
/// timeout; treating that as "thread missing" opens a blank session.
const CODEX_THREAD_RESUME_TIMEOUT: Duration = Duration::from_secs(120);

/// Upper bound on `thread/turns/list` pages read while aligning a rewind (100 turns each).
const CODEX_REWIND_MAX_PAGES: usize = 50;

/// `(turn id, user prompt text)` for each turn of a `thread/turns/list` page that starts with a
/// user message. Turns without one (e.g. compaction) are not user prompts.
fn codex_prompt_turns(page: &Value) -> Vec<(String, String)> {
    page.get("data")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|turn| {
            let id = turn.get("id").and_then(Value::as_str)?;
            let text = turn
                .get("items")
                .and_then(Value::as_array)?
                .iter()
                .filter(|item| item.get("type").and_then(Value::as_str) == Some("userMessage"))
                .flat_map(|item| {
                    item.get("content")
                        .and_then(Value::as_array)
                        .into_iter()
                        .flatten()
                })
                .filter(|input| input.get("type").and_then(Value::as_str) == Some("text"))
                .filter_map(|input| input.get("text").and_then(Value::as_str))
                .collect::<Vec<_>>()
                .join("\n");
            (!text.trim().is_empty()).then(|| (id.to_string(), text))
        })
        .collect()
}

impl CodexAppServerSession {
    /// Spawn `codex app-server`, `initialize`, then create or resume a thread. The process and
    /// thread persist for subsequent `run_turn` calls.
    pub async fn connect(
        resolved_bin: &Path,
        args: &[String],
        cwd: &Path,
        model: Option<&str>,
        sandbox: Option<&str>,
        resume_thread: Option<&str>,
        mcp: Option<(&str, &str)>,
    ) -> Result<Self, String> {
        Self::connect_with_instructions(
            resolved_bin,
            args,
            cwd,
            model,
            sandbox,
            resume_thread,
            mcp,
            None,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn connect_with_instructions(
        resolved_bin: &Path,
        args: &[String],
        cwd: &Path,
        model: Option<&str>,
        sandbox: Option<&str>,
        resume_thread: Option<&str>,
        mcp: Option<(&str, &str)>,
        developer_instructions: Option<&str>,
    ) -> Result<Self, String> {
        let tier = normalize_codex_sandbox(sandbox);
        let sandbox_mode = codex_thread_sandbox(tier);
        let approval_policy = codex_approval_policy(Some(sandbox_mode));
        let mut command = codex_cli_command(resolved_bin);
        crate::external_agents::spawn::bypass_loopback_proxy(&mut command);
        let mut child = crate::external_agents::spawn::AgentChild::spawn(
            command
                .args(args)
                .args(["-c", &format!("sandbox_mode=\"{sandbox_mode}\"")])
                .current_dir(cwd)
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .no_console_window()
                .kill_on_drop(true),
        )
        .map_err(|e| format!("spawn: {e}"))?;
        // N1: drain stderr for the process lifetime.
        let stderr_tail = crate::external_agents::spawn::spawn_stderr_tail(child.stderr.take());
        let mut stdin = match child.stdin.take() {
            Some(s) => s,
            None => {
                let tail = join_stderr_tail(&mut child, stderr_tail).await;
                return Err(fold_stderr("spawn: stdin unavailable".to_string(), &tail));
            }
        };
        let stdout = match child.stdout.take() {
            Some(s) => s,
            None => {
                let tail = join_stderr_tail(&mut child, stderr_tail).await;
                return Err(fold_stderr("spawn: stdout unavailable".to_string(), &tail));
            }
        };
        let mut reader = BufReader::new(stdout).lines();

        let cwd_str = crate::external_agents::wsl::path_for_cli(resolved_bin, cwd)
            .to_string_lossy()
            .into_owned();
        let chosen_model = model.filter(|m| !m.is_empty() && *m != "default");
        let mcp_config = codex_thread_config(mcp);
        let initial_instructions = developer_instructions
            .map(str::trim)
            .unwrap_or_default()
            .to_string();

        let handshake = async {
            let mut next_id = 1u64;
            write_rpc(&mut stdin, next_id, "initialize", codex_initialize_params())
                .await
                .map_err(|e| format!("initialize: {e}"))?;
            read_until_response(&mut reader, &mut stdin, next_id, CODEX_INITIALIZE_TIMEOUT)
                .await
                .map_err(|e| format!("initialize: {e}"))?;
            next_id += 1;
            write_rpc_notification(&mut stdin, "initialized", json!({}))
                .await
                .map_err(|e| format!("initialized: {e}"))?;

            if !crate::external_agents::wsl::is_wsl_target(resolved_bin) {
                ensure_windows_sandbox(&mut reader, &mut stdin, &cwd_str, &mut next_id).await;
            }

            let (method, mut params) = build_codex_thread_params_with_instructions(
                &cwd_str,
                sandbox_mode,
                &approval_policy,
                chosen_model,
                resume_thread.filter(|t| !t.is_empty()),
                mcp,
                developer_instructions,
            );
            if method == "thread/resume" {
                if let Some(effort) = args
                    .windows(2)
                    .filter(|pair| pair[0] == "-c" || pair[0] == "--config")
                    .filter_map(|pair| pair[1].strip_prefix("model_reasoning_effort="))
                    .last()
                    .and_then(|raw| normalize_codex_effort(Some(raw.trim_matches('"'))))
                {
                    params["config"]["model_reasoning_effort"] = json!(effort);
                }
            }
            if let Some(thread_id) = params.get("threadId").and_then(Value::as_str) {
                pause_goal_before_resume(&mut reader, &mut stdin, &mut next_id, thread_id).await?;
            }
            let thread_rpc_id = next_id;
            next_id += 1;
            write_rpc(&mut stdin, thread_rpc_id, method, params.clone())
                .await
                .map_err(|e| format!("thread-start: {e}"))?;
            let thread_timeout = if method == "thread/resume" {
                CODEX_THREAD_RESUME_TIMEOUT
            } else {
                CODEX_THREAD_START_TIMEOUT
            };
            let first =
                read_until_response(&mut reader, &mut stdin, thread_rpc_id, thread_timeout).await;
            let mut result = match first {
                // An archived rollout (Codex app / `codex archive`) refuses resume until it is
                // unarchived. Unarchive and retry once (T3 Code同款); any other failure surfaces.
                Err(err)
                    if method == "thread/resume"
                        && crate::external_agents::errors::is_archived_codex_thread_error(&err) =>
                {
                    let unarchive_id = next_id;
                    next_id += 1;
                    let unarchive = json!({ "threadId": params["threadId"] });
                    write_rpc(&mut stdin, unarchive_id, "thread/unarchive", unarchive)
                        .await
                        .map_err(|e| format!("thread-unarchive: {e}"))?;
                    read_until_response(&mut reader, &mut stdin, unarchive_id, thread_timeout)
                        .await
                        .map_err(|e| format!("thread-unarchive: {e}"))?;
                    if let Some(thread_id) = params.get("threadId").and_then(Value::as_str) {
                        pause_goal_before_resume(&mut reader, &mut stdin, &mut next_id, thread_id)
                            .await?;
                    }
                    let retry_id = next_id;
                    next_id += 1;
                    write_rpc(&mut stdin, retry_id, method, params)
                        .await
                        .map_err(|e| format!("thread-start: {e}"))?;
                    read_until_response(&mut reader, &mut stdin, retry_id, thread_timeout).await
                }
                other => other,
            }
            .map_err(|e| format!("thread-start: {e}"))?;
            let thread_id = result
                .get("thread")
                .and_then(|t| t.get("id"))
                .and_then(|v| v.as_str())
                .or_else(|| result.get("threadId").and_then(|v| v.as_str()))
                .map(str::to_string)
                .ok_or_else(|| format!("thread-start: invalid {method} response"))?;
            // `collaborationMode.settings.model` 必填：没选模型的轮次用线程实际用的那个。
            let thread_model = result
                .get("model")
                .and_then(|v| v.as_str())
                .map(str::to_string);
            let sandbox_policy = if sandbox_mode == "read-only" {
                // A native writable rollout must not weaken a plan/read-only turn.
                json!({"type": "readOnly"})
            } else {
                result
                    .get_mut("sandbox")
                    .map(Value::take)
                    .filter(Value::is_object)
                    .ok_or_else(|| format!("thread-start: missing {method} sandbox policy"))?
            };
            Ok::<_, String>((thread_id, next_id, thread_model, sandbox_policy))
        }
        .await;

        match handshake {
            Ok((thread_id, next_id, thread_model, sandbox_policy)) => {
                let workspace_write_policy =
                    (sandbox_mode == "workspace-write").then(|| sandbox_policy.clone());
                Ok(Self {
                    child,
                    stdin,
                    reader,
                    thread_id,
                    cwd: cwd_str,
                    cli_bin: resolved_bin.to_path_buf(),
                    next_id,
                    emitted_tools: HashSet::new(),
                    active_turn_id: None,
                    seen_turn_ids: HashSet::new(),
                    child_threads: CodexChildThreads::default(),
                    stderr_tail,
                    approval_policy,
                    sandbox_policy,
                    plan_mode: tier == CODEX_PLAN_MODE,
                    thread_model,
                    service_tier: args
                        .windows(2)
                        .filter(|pair| pair[0] == "-c" || pair[0] == "--config")
                        .filter_map(|pair| pair[1].strip_prefix("service_tier="))
                        .filter_map(|value| serde_json::from_str::<String>(value).ok())
                        .last(),
                    workspace_write_policy,
                    pending_sandbox: None,
                    pending_service_tier: None,
                    mcp_config,
                    developer_instructions: initial_instructions,
                    pending_developer_instructions: None,
                    pending_mentions: Vec::new(),
                })
            }
            Err(msg) => {
                let tail = join_stderr_tail(&mut child, stderr_tail).await;
                Err(fold_stderr(msg, &tail))
            }
        }
    }

    pub fn thread_id(&self) -> &str {
        &self.thread_id
    }

    pub(crate) fn set_kivio_tools(&mut self, tools: HashSet<String>) {
        self.child_threads.kivio_tools = tools;
    }

    /// After a Kivio rewind, drop the turns of the resumed thread that the visible history no
    /// longer has (`thread/revert` rewrites only the stored history, not files). Fails when the
    /// prompts cannot be matched or this Codex lacks `thread/turns/list` / `thread/revert`; the
    /// caller then starts a fresh thread carrying the visible history instead.
    pub async fn revert_to_visible(&mut self, visible_users: &[String]) -> Result<(), String> {
        use crate::external_agents::session::NativeRewindPoint;

        let mut turns = Vec::new();
        let mut cursor: Option<String> = None;
        for _ in 0..CODEX_REWIND_MAX_PAGES {
            let mut params = json!({
                "threadId": self.thread_id,
                "sortDirection": "asc",
                "itemsView": "summary",
                "limit": 100,
            });
            if let Some(cursor) = &cursor {
                params["cursor"] = json!(cursor);
            }
            let page = self.request("thread/turns/list", params).await?;
            turns.extend(codex_prompt_turns(&page));
            cursor = page
                .get("nextCursor")
                .and_then(Value::as_str)
                .filter(|cursor| !cursor.is_empty())
                .map(str::to_string);
            if cursor.is_none() {
                break;
            }
        }
        if cursor.is_some() {
            return Err("thread history is too long to align".to_string());
        }
        let native: Vec<String> = turns.iter().map(|(_, text)| text.clone()).collect();
        match codex_rewind_point(&native, visible_users) {
            NativeRewindPoint::Aligned => Ok(()),
            NativeRewindPoint::DropFrom(index) => self
                .request(
                    "thread/revert",
                    json!({ "threadId": self.thread_id, "beforeTurnId": turns[index].0 }),
                )
                .await
                .map(|_| ()),
            NativeRewindPoint::Unmatched => {
                Err("thread history does not match the visible conversation".to_string())
            }
        }
    }

    async fn request(&mut self, method: &str, params: Value) -> Result<Value, String> {
        let id = self.next_id;
        self.next_id += 1;
        write_rpc(&mut self.stdin, id, method, params)
            .await
            .map_err(|e| format!("{method}: {e}"))?;
        read_until_response(
            &mut self.reader,
            &mut self.stdin,
            id,
            CODEX_THREAD_RESUME_TIMEOUT,
        )
        .await
        .map_err(|e| format!("{method}: {e}"))
    }

    /// 常驻子进程的 pid。只作为注册表元数据（诊断 / 「两轮是不是同一个进程」），
    /// 关停一律走 actor 的 `Close`，绝不按 pid 杀。
    pub fn child_pid(&self) -> Option<u32> {
        self.child.id()
    }

    fn current_sandbox_mode(&self) -> Option<&'static str> {
        match self.sandbox_policy.get("type").and_then(Value::as_str) {
            Some("dangerFullAccess") => Some("danger-full-access"),
            Some("readOnly") => Some("read-only"),
            Some("workspaceWrite") => Some("workspace-write"),
            _ => None,
        }
    }

    async fn request_before_turn(
        &mut self,
        method: &str,
        params: Value,
        limit: Duration,
        control: &mut mpsc::Receiver<SessionCommand>,
    ) -> Result<Value, String> {
        let reconnect = || crate::external_agents::session::acp::NEEDS_RECONNECT.to_string();
        let request = tokio::time::timeout(limit, self.request(method, params));
        tokio::pin!(request);
        loop {
            tokio::select! {
                result = &mut request => {
                    return match result {
                        Ok(Ok(value)) => Ok(value),
                        _ => Err(reconnect()),
                    };
                }
                command = control.recv() => match command {
                    Some(SessionCommand::Cancel) => {
                        return Err(crate::external_agents::session::live::CANCELLED_SESSION_LOST.into());
                    }
                    Some(SessionCommand::Close) | None => return Err("closed".into()),
                    Some(SessionCommand::Steer { accepted, .. }) => { let _ = accepted.send(false); }
                    Some(SessionCommand::RunTurn { done, .. }) => { let _ = done.send(Err("session busy".into())); }
                    Some(
                        SessionCommand::StopTask { .. }
                        | SessionCommand::StageCodexTurnOptions { .. },
                    ) => {}
                }
            }
        }
    }

    async fn resolve_workspace_write_policy(
        &mut self,
        control: &mut mpsc::Receiver<SessionCommand>,
    ) -> Result<Value, String> {
        if cfg!(windows) {
            return Err(crate::external_agents::session::acp::NEEDS_RECONNECT.to_string());
        }
        let reconnect = || crate::external_agents::session::acp::NEEDS_RECONNECT.to_string();
        let cfg_params = if self.cwd.is_empty() {
            json!({})
        } else {
            json!({ "cwd": self.cwd.clone() })
        };
        let cfg = self
            .request_before_turn("config/read", cfg_params, Duration::from_secs(2), control)
            .await?;
        let reqs = self
            .request_before_turn(
                "configRequirements/read",
                json!({}),
                Duration::from_secs(2),
                control,
            )
            .await?;
        if reqs.get("requirements") != Some(&Value::Null) {
            return Err(reconnect());
        }
        let config = cfg
            .get("config")
            .and_then(Value::as_object)
            .ok_or_else(reconnect)?;
        let sw = config
            .get("sandbox_workspace_write")
            .and_then(Value::as_object);
        let mut writable_roots = Vec::<String>::new();
        if let Some(roots) = sw
            .and_then(|o| o.get("writable_roots"))
            .and_then(Value::as_array)
        {
            for root in roots.iter().filter_map(Value::as_str) {
                if !root.is_empty() && !writable_roots.iter().any(|r| r == root) {
                    writable_roots.push(root.to_string());
                }
            }
        }
        let network_access = sw
            .and_then(|o| o.get("network_access"))
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let exclude_tmpdir_env_var = sw
            .and_then(|o| o.get("exclude_tmpdir_env_var"))
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let exclude_slash_tmp = sw
            .and_then(|o| o.get("exclude_slash_tmp"))
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let policy = json!({
            "type": "workspaceWrite",
            "writableRoots": writable_roots,
            "networkAccess": network_access,
            "excludeTmpdirEnvVar": exclude_tmpdir_env_var,
            "excludeSlashTmp": exclude_slash_tmp,
        });
        self.workspace_write_policy = Some(policy.clone());
        Ok(policy)
    }

    async fn apply_turn_sandbox_change(
        &mut self,
        sandbox: Option<&str>,
        control: &mut mpsc::Receiver<SessionCommand>,
    ) -> Result<(), String> {
        let Some(raw) = sandbox else {
            return Ok(());
        };
        let tier = normalize_codex_sandbox(Some(raw));
        let desired_mode = codex_thread_sandbox(tier);
        let desired_approval = codex_approval_policy(Some(desired_mode));
        let desired_plan = tier == CODEX_PLAN_MODE;
        if self.current_sandbox_mode() == Some(desired_mode) {
            self.approval_policy = desired_approval;
            self.plan_mode = desired_plan;
            return Ok(());
        }
        if cfg!(windows) {
            return Err(crate::external_agents::session::acp::NEEDS_RECONNECT.to_string());
        }
        let policy = match desired_mode {
            "danger-full-access" => json!({ "type": "dangerFullAccess" }),
            "read-only" => json!({ "type": "readOnly" }),
            "workspace-write" => match self.workspace_write_policy.clone() {
                Some(cached) => cached,
                None => self.resolve_workspace_write_policy(control).await?,
            },
            _ => return Err(crate::external_agents::session::acp::NEEDS_RECONNECT.to_string()),
        };
        self.approval_policy = desired_approval;
        self.sandbox_policy = policy;
        self.plan_mode = desired_plan;
        Ok(())
    }

    async fn apply_developer_instructions_change(
        &mut self,
        desired_raw: &str,
        model: Option<&str>,
        effort: Option<&str>,
        control: &mut mpsc::Receiver<SessionCommand>,
    ) -> Result<(), String> {
        let desired = desired_raw.trim();
        if desired == self.developer_instructions {
            return Ok(());
        }
        if desired.is_empty() {
            return Err(crate::external_agents::session::acp::NEEDS_RECONNECT.to_string());
        }
        let pending_sandbox = self
            .pending_sandbox
            .as_ref()
            .and_then(|sandbox| sandbox.as_deref())
            .map(|sandbox| codex_thread_sandbox(normalize_codex_sandbox(Some(sandbox))));
        let approval_policy = pending_sandbox.map(|sandbox| codex_approval_policy(Some(sandbox)));
        let mut params = json!({
            "threadId": self.thread_id,
            "excludeTurns": true,
            "cwd": self.cwd,
            "sandbox": pending_sandbox.or_else(|| self.current_sandbox_mode()),
            "approvalPolicy": approval_policy.as_ref().unwrap_or(&self.approval_policy),
            "config": self.mcp_config,
            "developerInstructions": desired,
        });
        if let Some(model) = model {
            params["model"] = json!(model);
        }
        if let Some(effort) = effort {
            params["config"]["model_reasoning_effort"] = json!(effort);
        }
        let resumed = self
            .request_before_turn(
                "thread/resume",
                params,
                CODEX_THREAD_RESUME_TIMEOUT,
                control,
            )
            .await?;
        if let Some(model) = resumed
            .get("model")
            .and_then(Value::as_str)
            .filter(|m| !m.is_empty())
        {
            self.thread_model = Some(model.to_string());
        }
        self.developer_instructions = desired.to_string();
        Ok(())
    }

    /// Run one turn over the live thread. Emits events into `events`; polls `control` so an
    /// incoming `Cancel` sends `turn/interrupt` (without killing the process). Does NOT close stdin.
    async fn goal_request(&mut self, method: &str, params: Value) -> Result<Value, String> {
        timeout(CODEX_GOAL_RPC_TIMEOUT, self.request(method, params))
            .await
            .map_err(|_| format!("{method} 超时"))?
            .map_err(|error| {
                format!("无法使用 Codex 原生目标，请确认本机 CLI 支持目标功能。{error}")
            })
    }

    async fn prepare_goal(
        &mut self,
        command: GoalCommand<'_>,
        delivery: &TurnDelivery,
    ) -> Result<PreparedGoal, String> {
        if let GoalCommand::Set(objective) = command {
            if objective.chars().count() > MAX_OBJECTIVE_CHARS {
                return Ok(PreparedGoal::Reply(format!(
                    "目标最多 {MAX_OBJECTIVE_CHARS} 个字符。"
                )));
            }
        }
        let result = self
            .goal_request("thread/goal/get", json!({"threadId": self.thread_id}))
            .await?;
        let goal = decode_goal(&result)?;
        if command == GoalCommand::Clear || matches!(command, GoalCommand::Set(_)) {
            if goal.is_some() {
                delivery.mark_possibly_sent();
                let cleared = self
                    .goal_request(
                        "thread/goal/clear",
                        json!({"threadId": self.thread_id, "origin": "user"}),
                    )
                    .await?;
                if cleared.get("cleared").and_then(Value::as_bool).is_none() {
                    return Err("Codex 未确认清除目标".into());
                }
            }
        }
        match command {
            GoalCommand::Set(objective) => {
                delivery.mark_possibly_sent();
                let result = self
                    .goal_request(
                        "thread/goal/set",
                        json!({
                            "threadId": self.thread_id, "objective": objective,
                            "status": "paused", "origin": "user",
                        }),
                    )
                    .await?;
                decode_goal(&result)?.ok_or("Codex 未保存目标")?;
                let text = format!(
                    "This thread's goal is already set. Do not call create_goal. Start working on it now: {objective}"
                );
                Ok(PreparedGoal::Start(vec![
                    json!({"type": "text", "text": text}),
                ]))
            }
            GoalCommand::Clear if goal.is_some() => {
                Ok(PreparedGoal::Reply("已清除当前目标。".into()))
            }
            _ => {
                let Some(goal) = goal else {
                    return Ok(PreparedGoal::Reply(
                        "当前会话暂无目标。用 `/goal 目标内容` 设置。".into(),
                    ));
                };
                match command {
                    GoalCommand::Pause if goal.is_active() => {
                        delivery.mark_possibly_sent();
                        let result = self
                            .goal_request(
                                "thread/goal/set",
                                json!({"threadId": self.thread_id, "status": "paused", "origin": "user"}),
                            )
                            .await?;
                        let goal = decode_goal(&result)?.ok_or("Codex 未返回当前目标")?;
                        Ok(PreparedGoal::Reply(goal.summary()))
                    }
                    GoalCommand::Resume if !goal.is_active() && !goal.is_complete() => {
                        Ok(PreparedGoal::Start(Vec::new()))
                    }
                    _ => Ok(PreparedGoal::Reply(goal.summary())),
                }
            }
        }
    }

    pub async fn run_turn(
        &mut self,
        delivery: &TurnDelivery,
        prompt: &str,
        model: Option<&str>,
        reasoning: Option<&str>,
        images: &[crate::external_agents::attachments::ImageBlock],
        extra_writable_roots: &[String],
        events: &mpsc::Sender<UnifiedAgentEvent>,
        control: &mut mpsc::Receiver<SessionCommand>,
        mut approvals: Option<&mut ApprovalBridge>,
        turn_cancelled: Option<&tokio_util::sync::CancellationToken>,
    ) -> Result<(), String> {
        self.active_turn_id = None;
        if let Some(command) = codex_terminal_command(prompt) {
            let prefix = crate::external_agents::errors::CODEX_TERMINAL_COMMAND_PREFIX;
            return Err(format!("{prefix}{command}"));
        }
        if let Some(tier) = self.pending_service_tier.take() {
            self.service_tier = tier;
        }
        let chosen_model = model.filter(|m| !m.is_empty() && *m != "default");
        let chosen_effort = normalize_codex_effort(reasoning);
        if let Some(desired) = self.pending_developer_instructions.take() {
            self.apply_developer_instructions_change(
                &desired,
                chosen_model,
                chosen_effort.as_deref(),
                control,
            )
            .await?;
        }
        if let Some(sandbox) = self.pending_sandbox.take() {
            self.apply_turn_sandbox_change(sandbox.as_deref(), control)
                .await?;
        }
        // 本轮计费基线：由本轮第一条 tokenUsage 定下，轮次之间不复用。
        let mut turn_state = CodexTurnState::default();
        let mut goal = GoalRun::default();
        let mut input = if let Some(command) = GoalCommand::parse(prompt) {
            match self.prepare_goal(command, delivery).await? {
                PreparedGoal::Reply(delta) => {
                    let _ = events.send(UnifiedAgentEvent::TextDelta { delta }).await;
                    return Ok(());
                }
                PreparedGoal::Start(input) => {
                    goal.activate_on_start = true;
                    input
                }
            }
        } else if codex_skill_command(prompt).is_some() {
            // Resolve against this live session's working directory. The picker cache
            // is presentation data; only the runtime can authorize the skill path.
            let params = json!({"cwds":[self.cwd], "forceReload":true});
            let request =
                tokio::time::timeout(Duration::from_secs(10), self.request("skills/list", params));
            tokio::pin!(request);
            let catalog = loop {
                tokio::select! {
                    result = &mut request => {
                        break result.map_err(|_| "加载 Codex Skill 超时，请重试。".to_string())??;
                    }
                    command = control.recv() => match command {
                        Some(SessionCommand::Cancel) => {
                            return Err(crate::external_agents::session::live::CANCELLED_SESSION_LOST.into());
                        }
                        Some(SessionCommand::Close) | None => return Err("closed".into()),
                        Some(SessionCommand::Steer { accepted, .. }) => { let _ = accepted.send(false); }
                        Some(SessionCommand::RunTurn { done, .. }) => { let _ = done.send(Err("session busy".into())); }
                        Some(
                            SessionCommand::StopTask { .. }
                            | SessionCommand::StageCodexTurnOptions { .. },
                        ) => {}
                    }
                }
            };
            codex_skill_input(prompt, &catalog)?
        } else {
            vec![json!({"type":"text", "text":prompt})]
        };
        let staged_mentions = std::mem::take(&mut self.pending_mentions);
        if !goal.activate_on_start && !is_compact_slash(prompt) {
            for (name, path) in staged_mentions {
                input.push(json!({"type": "mention", "name": name, "path": path}));
            }
        }
        if turn_cancelled.is_some_and(|token| token.is_cancelled()) {
            return Err("cancelled".into());
        }
        let turn_id = self.next_id;
        self.next_id += 1;

        if is_compact_slash(prompt) {
            // Real compaction RPC; the server runs it as a turn (contextCompaction item +
            // turn/completed), so the read loop below works unchanged.
            delivery.mark_possibly_sent();
            write_rpc(
                &mut self.stdin,
                turn_id,
                "thread/compact/start",
                json!({ "threadId": self.thread_id }),
            )
            .await?;
        } else {
            // Codex reads images as `localImage` items pointing at on-disk files; copy each into a
            // private temp dir (its sandbox can't reach the conversation attachments dir).
            input.extend(local_image_items(&self.cli_bin, images));
            let mut turn_params = build_codex_turn_params(
                &self.thread_id,
                &self.cwd,
                input,
                chosen_model,
                chosen_effort.as_deref(),
                extra_writable_roots,
                &self.approval_policy,
                &self.sandbox_policy,
            );
            if let Some(mode) = codex_collaboration_mode(
                self.plan_mode,
                chosen_model.or(self.thread_model.as_deref()),
                chosen_effort.as_deref(),
            ) {
                turn_params["collaborationMode"] = mode;
            }
            if let Some(tier) = &self.service_tier {
                turn_params["serviceTier"] = json!(tier);
            }
            delivery.mark_possibly_sent();
            write_rpc(&mut self.stdin, turn_id, "turn/start", turn_params).await?;
        }

        // 已发出、还在等响应的 `turn/steer`（rpc_id → (steer_id, 文本, 回执通道)）。
        // 受理与否只有响应说得准，所以 oneshot 在这里排队、由读循环兑付。
        let mut pending_steers: std::collections::HashMap<
            u64,
            (String, String, oneshot::Sender<bool>),
        > = std::collections::HashMap::new();
        let mut pending_requests = std::collections::HashMap::<String, CodexPendingRequest>::new();
        let mut cancel_deadline: Option<tokio::time::Instant> = None;
        let mut interrupt_rpc_id: Option<u64> = None;
        let mut interrupt_acked = false;
        let mut terminal_result = None;
        let mut turn_rpc_settled = false;
        let mut cancel_children = false;
        let mut interrupted_children = HashSet::new();
        loop {
            match control.try_recv() {
                Ok(SessionCommand::Cancel) => {
                    cancel_children = true;
                    goal.stop_result = Some(Err("cancelled".into()));
                    cancel_deadline.get_or_insert_with(|| {
                        tokio::time::Instant::now() + CODEX_CANCEL_DRAIN_TIMEOUT
                    });
                }
                Ok(SessionCommand::Close) => {
                    if !goal.owns_work() {
                        return Err("closed".into());
                    }
                    goal.stop_result = Some(Err("closed".into()));
                    cancel_deadline.get_or_insert_with(|| {
                        tokio::time::Instant::now() + CODEX_CANCEL_DRAIN_TIMEOUT
                    });
                }
                Ok(SessionCommand::Steer {
                    id,
                    text,
                    images: steer_images,
                    kind: crate::external_agents::session::live::MessageInjectionKind::Steer,
                    accepted,
                }) => {
                    if let Some(command) =
                        GoalCommand::parse(&text).filter(|_| steer_images.is_empty())
                    {
                        let _ = accepted.send(false);
                        if command.interrupts_turn(goal.owns_work()) {
                            goal.stop_result.get_or_insert(Err("cancelled".into()));
                            cancel_deadline.get_or_insert_with(|| {
                                tokio::time::Instant::now() + CODEX_CANCEL_DRAIN_TIMEOUT
                            });
                        }
                        continue;
                    }
                    // `turn/steer` 往**在飞的**这一轮追加用户输入（不新起一轮、不发
                    // turn/started）。`expectedTurnId` 是前置条件，必须等于服务端当前活跃的
                    // turn id —— 那是服务端给的字符串，不是我们的 JSON-RPC 请求 id，所以只能
                    // 从通知里抓（每条通知的 params 都带 turnId）。还没抓到就说明这一轮还没
                    // 真正开始，此时无从注入，回 false 让调用方按普通消息在轮末发。
                    match (cancel_deadline, self.active_turn_id.clone()) {
                        (None, Some(expected_turn_id)) => {
                            let rpc_id = self.next_id;
                            self.next_id += 1;
                            let mut input = vec![json!({ "type": "text", "text": text })];
                            input.extend(local_image_items(&self.cli_bin, &steer_images));
                            let params = json!({
                                "threadId": self.thread_id,
                                "input": input,
                                "expectedTurnId": expected_turn_id,
                            });
                            match write_rpc(&mut self.stdin, rpc_id, "turn/steer", params).await {
                                // 受理与否要等它的**响应**（review / compact 轮次会被拒），
                                // 所以在这里只登记，由下面的读循环兑付这个 oneshot。
                                Ok(()) => {
                                    pending_steers.insert(rpc_id, (id, text, accepted));
                                }
                                Err(_) => {
                                    let _ = accepted.send(false);
                                }
                            }
                        }
                        _ => {
                            let _ = accepted.send(false);
                        }
                    }
                }
                Ok(SessionCommand::Steer { accepted, .. }) => {
                    let _ = accepted.send(false);
                }
                Ok(SessionCommand::RunTurn { done, .. }) => {
                    let _ = done.send(Err("session busy".to_string()));
                }
                // 后台任务面板停止 Codex 子代理：打断该子线程正在跑的一轮。
                Ok(SessionCommand::StopTask { task_id }) => {
                    if let Some(params) = self.child_threads.interrupt_params(&task_id) {
                        let iid = self.next_id;
                        self.next_id += 1;
                        let _ = write_rpc(&mut self.stdin, iid, "turn/interrupt", params).await;
                    }
                }
                Ok(SessionCommand::StageCodexTurnOptions {
                    developer_instructions,
                    service_tier,
                    mentions,
                }) => {
                    if let Some(instructions) = developer_instructions {
                        self.pending_developer_instructions = Some(instructions);
                    }
                    self.pending_service_tier = Some(service_tier);
                    self.pending_mentions = mentions;
                }
                Err(mpsc::error::TryRecvError::Empty) => {}
                Err(mpsc::error::TryRecvError::Disconnected) => {
                    return Err("control channel closed".to_string())
                }
            }

            if cancel_deadline.is_some() {
                for (_, (_, _, accepted)) in pending_steers.drain() {
                    let _ = accepted.send(false);
                }
                for (interaction_id, request) in pending_requests.drain() {
                    answer_pending_codex_request(&mut self.stdin, &request, None)
                        .await
                        .map_err(|_| {
                            crate::external_agents::session::live::CANCELLED_SESSION_LOST
                                .to_string()
                        })?;
                    let _ = events
                        .send(UnifiedAgentEvent::InteractionResolved { interaction_id })
                        .await;
                }
            }

            // User answers may arrive out of order; only a still-pending request can write
            // a response. Never hold the stdout reader while a card awaits user input.
            if let Some(bridge) = approvals.as_deref_mut() {
                loop {
                    match bridge.decisions.try_recv() {
                        Ok(decision) => {
                            if let Some(request) = pending_requests.remove(&decision.interaction_id)
                            {
                                answer_pending_codex_request(
                                    &mut self.stdin,
                                    &request,
                                    Some(decision),
                                )
                                .await?;
                            }
                        }
                        Err(mpsc::error::TryRecvError::Empty) => break,
                        Err(mpsc::error::TryRecvError::Disconnected) => {
                            for (interaction_id, request) in pending_requests.drain() {
                                answer_pending_codex_request(&mut self.stdin, &request, None)
                                    .await?;
                                let _ = events
                                    .send(UnifiedAgentEvent::InteractionResolved { interaction_id })
                                    .await;
                            }
                            break;
                        }
                    }
                }
            }
            let expired: Vec<String> = pending_requests
                .iter()
                .filter(|(_, request)| {
                    request
                        .deadline
                        .is_some_and(|deadline| tokio::time::Instant::now() >= deadline)
                })
                .map(|(id, _)| id.clone())
                .collect();
            for interaction_id in expired {
                if let Some(request) = pending_requests.remove(&interaction_id) {
                    // autoResolutionMs belongs to requestUserInput only. An unanswered
                    // question returns no answers; it never grants command/file permissions.
                    if is_codex_elicitation(&request.method) {
                        answer_pending_codex_request(&mut self.stdin, &request, None).await?;
                    } else {
                        write_rpc_result(&mut self.stdin, &request.id, json!({"answers":{}}))
                            .await?;
                    }
                    let _ = events
                        .send(UnifiedAgentEvent::InteractionResolved { interaction_id })
                        .await;
                }
            }

            let now = tokio::time::Instant::now();
            if goal.activation.is_some_and(|(_, deadline)| now >= deadline) {
                return Err(crate::external_agents::session::live::CANCELLED_SESSION_LOST.into());
            }
            if goal.hold_until.is_some_and(|deadline| now >= deadline) {
                goal.hold_until = None;
                goal.stop_result.get_or_insert(Ok(()));
                cancel_deadline.get_or_insert(now + CODEX_CANCEL_DRAIN_TIMEOUT);
            }
            if cancel_deadline.is_none()
                && turn_state
                    .retry_started
                    .is_some_and(|started| now.duration_since(started) >= CODEX_RETRY_STALL_TIMEOUT)
            {
                let cause = turn_state
                    .terminal_error
                    .as_deref()
                    .or(turn_state.retry_error.as_deref())
                    .unwrap_or("Codex retry");
                goal.stop_result = Some(Err(format!("{CODEX_RETRY_STALL_ERROR}: {cause}")));
                cancel_deadline = Some(now + CODEX_CANCEL_DRAIN_TIMEOUT);
            }
            if let Some(deadline) = cancel_deadline {
                if cancel_children {
                    for (child, turn) in &self.child_threads.turns {
                        if codex_subagent_known(&self.emitted_tools, child)
                            && interrupted_children.insert((child.clone(), turn.clone()))
                        {
                            let rpc_id = self.next_id;
                            self.next_id += 1;
                            let _ = write_rpc(
                                &mut self.stdin,
                                rpc_id,
                                "turn/interrupt",
                                turn_interrupt_params(child, Some(turn)),
                            )
                            .await;
                        }
                    }
                }
                if now >= deadline {
                    if let Some(Err(error)) = goal.stop_result.take().filter(|result| {
                        result
                            .as_ref()
                            .err()
                            .is_some_and(|error| error.starts_with(CODEX_RETRY_STALL_ERROR))
                    }) {
                        return Err(error);
                    }
                    return Err(
                        crate::external_agents::session::live::CANCELLED_SESSION_LOST.into(),
                    );
                }
                goal.activate_on_start = false;
                if goal.active && goal.activation.is_none() && goal.pause_rpc_id.is_none() {
                    let id = self.next_id;
                    self.next_id += 1;
                    write_rpc(
                        &mut self.stdin,
                        id,
                        "thread/goal/set",
                        json!({
                            "threadId": self.thread_id, "status": "paused",
                            "origin": "automatic",
                        }),
                    )
                    .await
                    .map_err(|_| {
                        crate::external_agents::session::live::CANCELLED_SESSION_LOST.to_string()
                    })?;
                    goal.pause_rpc_id = Some(id);
                }
                if !goal.owns_work() && interrupt_rpc_id.is_none() {
                    if let Some(active_turn) = self.active_turn_id.clone() {
                        let iid = self.next_id;
                        self.next_id += 1;
                        if write_rpc(
                            &mut self.stdin,
                            iid,
                            "turn/interrupt",
                            turn_interrupt_params(&self.thread_id, Some(active_turn.as_str())),
                        )
                        .await
                        .is_err()
                        {
                            return Err(
                                crate::external_agents::session::live::CANCELLED_SESSION_LOST
                                    .to_string(),
                            );
                        }
                        interrupt_rpc_id = Some(iid);
                    }
                }
            }

            if terminal_result.is_some() && !goal.owns_work() {
                if cancel_deadline.is_none() {
                    return terminal_result.take().unwrap();
                }
                if turn_rpc_settled && interrupt_rpc_id.is_none_or(|_| interrupt_acked) {
                    return goal.stop_result.unwrap_or_else(|| Err("cancelled".into()));
                }
            }

            let read_window = cancel_deadline.map_or(Duration::from_millis(200), |deadline| {
                deadline
                    .saturating_duration_since(tokio::time::Instant::now())
                    .min(Duration::from_millis(200))
            });
            let line = match timeout(read_window, self.reader.next_line()).await {
                Ok(Ok(Some(l))) => l,
                Ok(Ok(None)) => {
                    if cancel_deadline.is_some() {
                        return Err(
                            crate::external_agents::session::live::CANCELLED_SESSION_LOST
                                .to_string(),
                        );
                    }
                    return Err(turn_state
                        .terminal_error
                        .take()
                        .unwrap_or_else(|| "codex app-server exited mid-turn".to_string()));
                }
                Ok(Err(e)) => {
                    if cancel_deadline.is_some() {
                        return Err(
                            crate::external_agents::session::live::CANCELLED_SESSION_LOST
                                .to_string(),
                        );
                    }
                    return Err(e.to_string());
                }
                Err(_) => continue,
            };
            if line.trim().is_empty() {
                continue;
            }
            let value: Value = serde_json::from_str(line.trim()).map_err(|error| {
                if cancel_deadline.is_some() {
                    crate::external_agents::session::live::CANCELLED_SESSION_LOST.to_string()
                } else {
                    format!("invalid Codex JSON: {error}")
                }
            })?;
            let frame = decode_codex_frame(&value).map_err(|error| {
                if cancel_deadline.is_some() {
                    crate::external_agents::session::live::CANCELLED_SESSION_LOST.to_string()
                } else {
                    error
                }
            })?;
            if let CodexFrame::Request { method, id, params } = frame {
                if cancel_deadline.is_some() {
                    if decline_codex_server_request(&mut self.stdin, method, id, params)
                        .await
                        .is_err()
                    {
                        return Err(
                            crate::external_agents::session::live::CANCELLED_SESSION_LOST
                                .to_string(),
                        );
                    }
                    continue;
                }
                let mut params = params.clone();
                if matches!(
                    method,
                    "item/fileChange/requestApproval" | "applyPatchApproval"
                ) && params.get("changes").is_none_or(|changes| {
                    changes.is_null() || changes.as_array().is_some_and(Vec::is_empty)
                }) && params.get("fileChanges").is_none_or(Value::is_null)
                {
                    if let Some(changes) = json_str(&params, "itemId")
                        .or_else(|| json_str(&params, "callId"))
                        .and_then(|item| turn_state.file_changes.get(item))
                    {
                        params["changes"] = changes.clone();
                    }
                }
                if is_codex_tool_approval(method)
                    || is_codex_elicitation(method)
                    || method == "item/tool/requestUserInput"
                {
                    turn_state.retry_started = None;
                }
                queue_codex_server_request(
                    &mut self.stdin,
                    method,
                    id,
                    &params,
                    approvals.as_deref_mut(),
                    &mut pending_requests,
                    self.approval_policy == "on-request",
                    &self.child_threads.kivio_tools,
                )
                .await?;
                continue;
            }
            if let CodexFrame::Notification { method, params } = frame {
                // 服务端给的活跃 turn id：每条 turn 相关通知的 params 都带 turnId。
                // `turn/steer` 的 `expectedTurnId` 只能取自这里。子代理线程的通知也带 turnId，
                // 只认本线程的，否则中断 / 引导会打到子线程的轮次上。
                if method == "serverRequest/resolved" {
                    if let Some(id) = params.get("requestId") {
                        let interaction_id = pending_requests
                            .iter()
                            .find(|(_, request)| &request.id == id)
                            .map(|(interaction_id, _)| interaction_id.clone());
                        if let Some(interaction_id) = interaction_id {
                            pending_requests.remove(&interaction_id);
                            let _ = events
                                .send(UnifiedAgentEvent::InteractionResolved { interaction_id })
                                .await;
                        }
                    }
                    continue;
                }
                let own_thread = params
                    .get("threadId")
                    .and_then(|v| v.as_str())
                    .is_some_and(|t| t == self.thread_id);
                // Child threads share this connection. Their text/usage/terminal events
                // must not enter the root answer or complete its pending run_turn.
                // Only a child's finished agentMessage is kept, as that subagent's reply.
                let connection_notice = params.get("threadId").is_none()
                    && matches!(
                        method,
                        "configWarning"
                            | "deprecationNotice"
                            | "account/rateLimits/updated"
                            | "mcpServer/startupStatus/updated"
                    );
                if !own_thread && !connection_notice {
                    if let Some(update) = self.child_threads.observe(method, &params) {
                        if codex_subagent_known(&self.emitted_tools, &update.thread_id) {
                            let _ = events
                                .send(UnifiedAgentEvent::SubagentProgress {
                                    task_id: update.thread_id,
                                    status: "running".to_string(),
                                    preview: update.preview,
                                    steps: update.steps,
                                })
                                .await;
                        }
                    }
                    continue;
                }
                match method {
                    "thread/goal/updated" => {
                        goal.active = decode_goal(&params)?.is_some_and(|goal| goal.is_active());
                        if !goal.active {
                            goal.hold_until = None;
                        }
                        continue;
                    }
                    "thread/goal/cleared" => {
                        goal.active = false;
                        goal.hold_until = None;
                        continue;
                    }
                    _ => {}
                }
                if method == "turn/completed"
                    && (params
                        .pointer("/turn/id")
                        .and_then(Value::as_str)
                        .is_none_or(str::is_empty)
                        || !matches!(
                            params.pointer("/turn/status").and_then(Value::as_str),
                            Some("completed" | "failed" | "interrupted")
                        ))
                {
                    return Err("invalid Codex turn/completed payload".into());
                }
                let notification_turn = params
                    .get("turnId")
                    .and_then(|v| v.as_str())
                    .or_else(|| params.pointer("/turn/id").and_then(Value::as_str));
                if method == "turn/started" && self.active_turn_id.is_none() {
                    let turn = notification_turn
                        .filter(|turn| !turn.is_empty())
                        .ok_or("Codex turn/started is missing turn identity")?;
                    if !self.seen_turn_ids.insert(turn.to_string()) {
                        continue;
                    }
                    if terminal_result.is_some() {
                        terminal_result = None;
                        goal.hold_until = None;
                        interrupt_rpc_id = None;
                        interrupt_acked = false;
                        turn_state = CodexTurnState {
                            billing_base: turn_state.billing_base.take(),
                            ..CodexTurnState::default()
                        };
                    }
                    self.active_turn_id = Some(turn.to_string());
                }
                if matches!(method, "turn/completed" | "error" | "thread/realtime/error")
                    && (notification_turn.is_none() || self.active_turn_id.is_none())
                {
                    continue;
                }
                if let Some(incoming) = notification_turn {
                    if self.active_turn_id.as_deref() != Some(incoming) {
                        continue;
                    }
                }
                let mut buf: Vec<UnifiedAgentEvent> = Vec::new();
                let mapped = map_codex_notification(
                    method,
                    &params,
                    &mut self.emitted_tools,
                    &mut turn_state,
                    &mut |e| buf.push(e),
                );
                for mut e in buf {
                    self.child_threads.fill_summary(&mut e);
                    let _ = events.send(e).await;
                }
                match mapped {
                    CodexMapResult::Continue => {}
                    CodexMapResult::TurnEnded => {
                        self.active_turn_id = None;
                        terminal_result = Some(Ok(()));
                        if cancel_deadline.is_none() && goal.active {
                            goal.hold_until =
                                Some(tokio::time::Instant::now() + CODEX_GOAL_CONTINUATION_WAIT);
                        }
                    }
                    CodexMapResult::TurnFailed(message) => {
                        if cancel_deadline.is_none() && goal.owns_work() {
                            goal.stop_result = Some(Err(message.clone()));
                            cancel_deadline =
                                Some(tokio::time::Instant::now() + CODEX_CANCEL_DRAIN_TIMEOUT);
                        }
                        if cancel_deadline.is_some() && method != "turn/completed" {
                            continue;
                        }
                        self.active_turn_id = None;
                        terminal_result = Some(Err(message));
                    }
                }
                continue;
            }
            let CodexFrame::Response { id, outcome } = frame else {
                unreachable!()
            };
            if let Some(rpc_id) = id.as_u64() {
                if goal.activation.is_some_and(|(id, _)| id == rpc_id) {
                    goal.activation = None;
                    match outcome.map_err(codex_error_message).and_then(decode_goal) {
                        Ok(Some(native)) => {
                            goal.active = native.is_active();
                            if goal.active && terminal_result.is_some() && cancel_deadline.is_none()
                            {
                                goal.hold_until = Some(
                                    tokio::time::Instant::now() + CODEX_GOAL_CONTINUATION_WAIT,
                                );
                            }
                        }
                        Ok(None) => {
                            goal.stop_result = Some(Err("Codex 未激活目标".into()));
                            cancel_deadline.get_or_insert(
                                tokio::time::Instant::now() + CODEX_CANCEL_DRAIN_TIMEOUT,
                            );
                        }
                        Err(error) => {
                            goal.stop_result = Some(Err(format!("Codex 目标激活失败：{error}")));
                            cancel_deadline.get_or_insert(
                                tokio::time::Instant::now() + CODEX_CANCEL_DRAIN_TIMEOUT,
                            );
                        }
                    }
                    continue;
                }
                if goal.pause_rpc_id == Some(rpc_id) {
                    goal.pause_rpc_id = None;
                    if !matches!(outcome.ok().and_then(|result| decode_goal(result).ok()), Some(Some(native)) if !native.is_active())
                    {
                        return Err(
                            crate::external_agents::session::live::CANCELLED_SESSION_LOST
                                .to_string(),
                        );
                    }
                    goal.active = false;
                    continue;
                }
                if interrupt_rpc_id == Some(rpc_id) {
                    interrupt_acked = true;
                    continue;
                }
                if let Some((steer_id, steer_text, accepted)) = pending_steers.remove(&rpc_id) {
                    let ok = cancel_deadline.is_none() && outcome.is_ok();
                    let _ = accepted.send(ok);
                    if ok {
                        let _ = events
                            .send(UnifiedAgentEvent::UserSteer {
                                id: steer_id,
                                text: steer_text,
                            })
                            .await;
                    }
                    continue;
                }
            }
            if id != &json!(turn_id) {
                continue;
            }
            turn_rpc_settled = true;
            if cancel_deadline.is_some() {
                if let Ok(result) = outcome {
                    if let Some(turn) = result
                        .pointer("/turn/id")
                        .and_then(Value::as_str)
                        .filter(|id| !id.is_empty())
                    {
                        if self.active_turn_id.is_none()
                            && self.seen_turn_ids.insert(turn.to_string())
                        {
                            self.active_turn_id = Some(turn.to_string());
                        }
                    }
                } else {
                    terminal_result = Some(Err("cancelled".into()));
                }
                continue;
            }
            let result = outcome.map_err(|error| codex_error_message(error))?;
            if let Some(turn) = result
                .pointer("/turn/id")
                .and_then(Value::as_str)
                .filter(|id| !id.is_empty())
            {
                match self.active_turn_id.as_deref() {
                    Some(active) if active != turn => {
                        return Err("Codex turn/start returned a different active turn".into())
                    }
                    Some(_) => {}
                    None if terminal_result.is_some() && self.seen_turn_ids.contains(turn) => {}
                    None => {
                        if !self.seen_turn_ids.insert(turn.to_string()) {
                            return Err("Codex turn/start reused an earlier turn id".into());
                        }
                        self.active_turn_id = Some(turn.to_string());
                    }
                }
            } else if !is_compact_slash(prompt) || !result.is_object() {
                return Err("Codex turn/start response is missing turn identity".into());
            }
            if goal.activate_on_start {
                goal.activate_on_start = false;
                let id = self.next_id;
                self.next_id += 1;
                write_rpc(
                    &mut self.stdin,
                    id,
                    "thread/goal/set",
                    json!({"threadId": self.thread_id, "status": "active", "origin": "user"}),
                )
                .await?;
                goal.activation = Some((id, tokio::time::Instant::now() + CODEX_GOAL_RPC_TIMEOUT));
            }
            // Response to turn/start (or a stale id): the turn is now running — keep reading.
        }
    }

    /// Close stdin and give Codex a moment to flush the rollout before killing.
    pub async fn close(mut self) {
        let _ = self.stdin.shutdown().await;
        match timeout(Duration::from_secs(3), self.child.wait()).await {
            Ok(_) => {}
            Err(_) => {
                crate::external_agents::spawn::kill_agent_process_tree(&mut self.child);
                let _ = self.child.wait().await;
            }
        }
        let _ = timeout(Duration::from_secs(2), self.stderr_tail).await;
    }
}

const CODEX_CANCEL_DRAIN_TIMEOUT: Duration = Duration::from_secs(5);
const CODEX_RETRY_STALL_TIMEOUT: Duration = Duration::from_secs(90);
const CODEX_RETRY_STALL_ERROR: &str = "Codex stopped making progress while retrying";
const CODEX_ELICITATION_TIMEOUT: Duration = Duration::from_secs(300);
const CODEX_GOAL_CONTINUATION_WAIT: Duration = Duration::from_secs(5);
const CODEX_GOAL_RPC_TIMEOUT: Duration = Duration::from_secs(5);

enum PreparedGoal {
    Reply(String),
    Start(Vec<Value>),
}

#[derive(Default)]
struct GoalRun {
    activate_on_start: bool,
    activation: Option<(u64, tokio::time::Instant)>,
    active: bool,
    hold_until: Option<tokio::time::Instant>,
    pause_rpc_id: Option<u64>,
    stop_result: Option<Result<(), String>>,
}

impl GoalRun {
    fn owns_work(&self) -> bool {
        self.activate_on_start
            || self.activation.is_some()
            || self.active
            || self.pause_rpc_id.is_some()
    }
}

struct CodexPendingRequest {
    id: Value,
    method: String,
    params: Value,
    deadline: Option<tokio::time::Instant>,
}

async fn decline_codex_server_request(
    stdin: &mut (impl AsyncWrite + Unpin),
    method: &str,
    id: &Value,
    params: &Value,
) -> Result<(), String> {
    let interaction = method == "item/tool/requestUserInput" || is_codex_elicitation(method);
    let approval = is_codex_tool_approval(method);
    if !interaction && !approval {
        return write_rpc_result(
            stdin,
            id,
            approval_deny_response(method, false).unwrap_or_else(unknown_server_request_result),
        )
        .await;
    }
    let request = CodexPendingRequest {
        id: id.clone(),
        method: method.to_string(),
        params: params.clone(),
        deadline: None,
    };
    answer_pending_codex_request(stdin, &request, None).await
}

async fn queue_codex_server_request(
    stdin: &mut (impl AsyncWrite + Unpin),
    method: &str,
    id: &Value,
    params: &Value,
    approvals: Option<&mut ApprovalBridge>,
    pending: &mut std::collections::HashMap<String, CodexPendingRequest>,
    asks_for_approval: bool,
    kivio_tools: &HashSet<String>,
) -> Result<(), String> {
    let interaction = method == "item/tool/requestUserInput" || is_codex_elicitation(method);
    let approval = is_codex_tool_approval(method);
    let approval_form = matches!(
        method,
        "mcpServer/elicitation/request" | "openai/elicitation" | "openai/elicitation/create"
    ) && super::is_mcp_tool_approval_form(id, params);
    if is_codex_elicitation(method) && params["mode"] == "url" {
        return write_rpc_result(stdin, id, json!({"action": "cancel", "content": null})).await;
    }
    if approval_form && crate::app_mcp::is_granted_kivio_mcp_approval_params(params, kivio_tools) {
        let mut result = json!({"action":"accept","content":{}});
        super::fill_mcp_tool_approval_result(&mut result, params, false);
        return write_rpc_result(stdin, id, result).await;
    }
    let requires_manual_approval = params.get("networkApprovalContext").is_some()
        || params
            .get("proposedNetworkPolicyAmendments")
            .and_then(Value::as_array)
            .is_some_and(|amendments| !amendments.is_empty())
        || params.get("kind").and_then(Value::as_str) == Some("humanCommand");
    if approval && !asks_for_approval && !requires_manual_approval {
        return write_rpc_result(stdin, id, approval_response(method, params, true).unwrap()).await;
    }
    if !interaction && !approval {
        return write_rpc_result(
            stdin,
            id,
            approval_response(method, params, true).unwrap_or_else(unknown_server_request_result),
        )
        .await;
    }
    let request_id = rpc_id_key(id);
    if pending.values().any(|request| &request.id == id) {
        return Ok(());
    }
    let ask = if approval {
        let mut ask = approval_ask_from_params(method, id, params);
        ask.requires_manual_approval = requires_manual_approval;
        ask
    } else {
        ApprovalAsk {
            interaction_id: uuid::Uuid::new_v4().to_string(),
            tool_call_id: json_str(params, "itemId")
                .map(str::to_string)
                .unwrap_or_else(|| format!("codex-ask-{request_id}")),
            tool_name: if approval_form {
                super::MCP_TOOL_APPROVAL.to_string()
            } else if is_codex_elicitation(method) {
                method.to_string()
            } else {
                "requestUserInput".to_string()
            },
            input: params.clone(),
            requires_user_interaction: !approval_form,
            requires_manual_approval: approval_form,
            permission_suggestions: None,
        }
    };
    let deadline = if is_codex_elicitation(method) {
        Some(tokio::time::Instant::now() + CODEX_ELICITATION_TIMEOUT)
    } else if method == "item/tool/requestUserInput" {
        params
            .get("autoResolutionMs")
            .and_then(Value::as_u64)
            .and_then(|ms| tokio::time::Instant::now().checked_add(Duration::from_millis(ms)))
    } else {
        None
    };
    let interaction_id = ask.interaction_id.clone();
    let request = CodexPendingRequest {
        id: id.clone(),
        method: method.to_string(),
        params: params.clone(),
        deadline,
    };
    if approvals.is_some_and(|bridge| bridge.requests.try_send(ask).is_ok()) {
        pending.insert(interaction_id, request);
        Ok(())
    } else {
        // A missing/closed/full host is never an implicit permission grant.
        answer_pending_codex_request(stdin, &request, None).await
    }
}

/// 用户答复 → Codex 审批回执。「总是允许」→ 本会话缓存（T3 `acceptAlways` → `acceptForSession`）；
/// 单次「允许」只放这一次；没有答复（宿主缺失 / 撤回）一律拒绝。
fn codex_tool_approval_result(
    method: &str,
    params: &Value,
    decision: Option<&crate::external_agents::session::live::ApprovalDecision>,
) -> Option<Value> {
    match decision {
        Some(decision) if decision.approved => approval_response(method, params, decision.always),
        _ => approval_deny_response(method, false),
    }
}

async fn answer_pending_codex_request(
    stdin: &mut (impl AsyncWrite + Unpin),
    request: &CodexPendingRequest,
    decision: Option<crate::external_agents::session::live::ApprovalDecision>,
) -> Result<(), String> {
    let approved = decision.as_ref().is_some_and(|decision| decision.approved);
    if is_codex_tool_approval(&request.method) {
        let result =
            codex_tool_approval_result(&request.method, &request.params, decision.as_ref());
        return write_rpc_result(stdin, &request.id, result.ok_or("unknown approval method")?)
            .await;
    }
    let elicitation = is_codex_elicitation(&request.method);
    if let Some(decision) = decision.filter(|_| approved) {
        let always = decision.always;
        let mut payload = decision.updated_input.unwrap_or_else(|| {
            if elicitation {
                json!({"action":"accept","content":{}})
            } else {
                json!({"answers":{}})
            }
        });
        if elicitation && super::is_mcp_tool_approval_form(&request.id, &request.params) {
            super::fill_mcp_tool_approval_result(&mut payload, &request.params, always);
        }
        return write_rpc_result(stdin, &request.id, payload).await;
    }
    if elicitation {
        write_rpc_result(
            stdin,
            &request.id,
            json!({"action":"cancel","content":null}),
        )
        .await
    } else {
        write_rpc_error(
            stdin,
            &request.id,
            -32603,
            "user input unavailable or declined",
        )
        .await
    }
}

/// `turn/interrupt` 的 `turnId` 是必填项（0.148–0.160 schema 均如此）；缺了服务端回
/// `-32600 missing field turnId`，中断从未生效，只能靠拆进程收场。服务端反向请求的
/// params 都带 `turnId`，在飞轮次则取通知里记下的 `active_turn_id`。
fn turn_interrupt_params(thread_id: &str, turn_id: Option<&str>) -> Value {
    match turn_id {
        Some(turn_id) => json!({ "threadId": thread_id, "turnId": turn_id }),
        None => json!({ "threadId": thread_id }),
    }
}

/// 未知的带 `id` 请求：回 decline 结果而不是 `-32601`，避免这一轮挂死。
fn unknown_server_request_result() -> Value {
    json!({ "decision": "decline" })
}

#[derive(Debug, Clone, Copy)]
enum CodexFrame<'a> {
    Request {
        method: &'a str,
        id: &'a Value,
        params: &'a Value,
    },
    Notification {
        method: &'a str,
        params: &'a Value,
    },
    Response {
        id: &'a Value,
        outcome: Result<&'a Value, &'a Value>,
    },
}

fn decode_codex_frame(value: &Value) -> Result<CodexFrame<'_>, String> {
    let invalid = || "invalid Codex RPC envelope".to_string();
    let object = value.as_object().ok_or_else(invalid)?;
    if object
        .get("jsonrpc")
        .is_some_and(|version| version != "2.0")
    {
        return Err(invalid());
    }
    let id = object.get("id");
    if id.is_some_and(|id| !id.is_string() && id.as_i64().is_none() && id.as_u64().is_none()) {
        return Err(invalid());
    }
    if let Some(method) = object.get("method") {
        let method = method
            .as_str()
            .filter(|method| !method.is_empty())
            .ok_or_else(invalid)?;
        if object.contains_key("result") || object.contains_key("error") {
            return Err(invalid());
        }
        let params = object.get("params").unwrap_or(&Value::Null);
        return Ok(match id {
            Some(id) => CodexFrame::Request { method, id, params },
            None => CodexFrame::Notification { method, params },
        });
    }
    let id = id.ok_or_else(invalid)?;
    let outcome = match (object.get("result"), object.get("error")) {
        (Some(result), None) => Ok(result),
        (None, Some(error))
            if error.get("code").and_then(Value::as_i64).is_some()
                && error.get("message").and_then(Value::as_str).is_some() =>
        {
            Err(error)
        }
        _ => return Err(invalid()),
    };
    Ok(CodexFrame::Response { id, outcome })
}

/// Read until `target_id`, rejecting unattended requests and skipping notifications.
async fn read_until_response(
    reader: &mut Lines<BufReader<AgentStdout>>,
    stdin: &mut AgentStdin,
    target_id: u64,
    overall: Duration,
) -> Result<Value, String> {
    let start = std::time::Instant::now();
    loop {
        if start.elapsed() > overall {
            return Err("codex app-server handshake timeout".to_string());
        }
        let line = match timeout(Duration::from_millis(200), reader.next_line()).await {
            Ok(Ok(Some(l))) => l,
            Ok(Ok(None)) => return Err("codex app-server exited during handshake".to_string()),
            Ok(Err(e)) => return Err(e.to_string()),
            Err(_) => continue,
        };
        if line.trim().is_empty() {
            continue;
        }
        let value: Value = serde_json::from_str(line.trim())
            .map_err(|error| format!("invalid Codex JSON: {error}"))?;
        match decode_codex_frame(&value)? {
            CodexFrame::Request { method, id, .. } => {
                reject_unattended_request(stdin, method, id).await?;
            }
            CodexFrame::Response { id, outcome } if id == &json!(target_id) => {
                return outcome.cloned().map_err(codex_error_message);
            }
            _ => {}
        }
    }
}

async fn pause_goal_before_resume(
    reader: &mut Lines<BufReader<AgentStdout>>,
    stdin: &mut AgentStdin,
    next_id: &mut u64,
    thread_id: &str,
) -> Result<(), String> {
    // Native goal RPCs require a persisted UUID. Non-native IDs are handled by
    // the existing thread/resume recovery path.
    if uuid::Uuid::parse_str(thread_id).is_err() {
        return Ok(());
    }
    let get_id = *next_id;
    *next_id += 1;
    write_rpc(
        stdin,
        get_id,
        "thread/goal/get",
        json!({"threadId": thread_id}),
    )
    .await?;
    let response = match read_until_response(reader, stdin, get_id, CODEX_GOAL_RPC_TIMEOUT).await {
        Ok(response) => response,
        Err(error) => {
            let lower = error.to_ascii_lowercase();
            // Older binaries and missing threads use the normal resume path.
            if lower.contains("unknown variant `thread/goal/get`")
                || lower.contains("method not found")
                || lower.contains("unknown method")
                || lower.contains("goals feature is disabled")
                || lower.contains("thread not found:")
                || lower.contains("ephemeral thread does not support goals")
                || crate::external_agents::errors::is_archived_codex_thread_error(&error)
            {
                return Ok(());
            }
            return Err(format!("Codex 恢复前读取目标失败：{error}"));
        }
    };
    if decode_goal(&response)?.is_none_or(|goal| !goal.is_active()) {
        return Ok(());
    }
    // An active persisted goal can start a turn during thread/resume, before a
    // Kivio run exists to apply the selected settings or own its output.
    let pause_id = *next_id;
    *next_id += 1;
    write_rpc(
        stdin,
        pause_id,
        "thread/goal/set",
        json!({"threadId": thread_id, "status": "paused", "origin": "automatic"}),
    )
    .await?;
    let result = read_until_response(reader, stdin, pause_id, CODEX_GOAL_RPC_TIMEOUT).await?;
    if decode_goal(&result)?.is_some_and(|goal| !goal.is_active()) {
        Ok(())
    } else {
        Err("Codex 恢复前未确认暂停目标".into())
    }
}

async fn reject_unattended_request(
    stdin: &mut AgentStdin,
    method: &str,
    id: &Value,
) -> Result<(), String> {
    if let Some(result) = approval_deny_response(method, false) {
        write_rpc_result(stdin, id, result).await
    } else {
        write_rpc_result(stdin, id, unknown_server_request_result()).await
    }
}

/// Native Codex TUI sets up the Windows sandbox (UAC + ACLs) before the first
/// workspace-write turn. App-server does not do that by itself; without this
/// call the model reports that the execution environment is still locked.
async fn ensure_windows_sandbox(
    reader: &mut Lines<BufReader<AgentStdout>>,
    stdin: &mut AgentStdin,
    cwd: &str,
    next_id: &mut u64,
) {
    #[cfg(not(windows))]
    {
        let _ = (reader, stdin, cwd, next_id);
    }
    #[cfg(windows)]
    {
        let _ = ensure_windows_sandbox_inner(reader, stdin, cwd, next_id).await;
    }
}

#[cfg(windows)]
async fn ensure_windows_sandbox_inner(
    reader: &mut Lines<BufReader<AgentStdout>>,
    stdin: &mut AgentStdin,
    cwd: &str,
    next_id: &mut u64,
) -> Result<(), String> {
    let ready_id = *next_id;
    *next_id += 1;
    write_rpc(stdin, ready_id, "windowsSandbox/readiness", json!({})).await?;
    let status = match read_until_response(reader, stdin, ready_id, Duration::from_secs(8)).await {
        Ok(result) => result
            .get("status")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        Err(_) => return Ok(()),
    };
    if status == "ready" {
        return Ok(());
    }

    let setup_id = *next_id;
    *next_id += 1;
    let mut params = json!({ "mode": "elevated" });
    let cwd_abs = absolute_workspace_path(cwd);
    if !cwd_abs.is_empty() {
        params["cwd"] = json!(cwd_abs);
    }
    write_rpc(stdin, setup_id, "windowsSandbox/setupStart", params).await?;
    match read_until_response(reader, stdin, setup_id, Duration::from_secs(15)).await {
        Ok(result) if result.get("started").and_then(Value::as_bool) == Some(true) => {}
        _ => return Ok(()),
    }

    let start = std::time::Instant::now();
    let overall = Duration::from_secs(90);
    loop {
        if start.elapsed() > overall {
            return Ok(());
        }
        let line = match timeout(Duration::from_millis(200), reader.next_line()).await {
            Ok(Ok(Some(l))) => l,
            Ok(Ok(None)) => return Ok(()),
            Ok(Err(_)) => return Ok(()),
            Err(_) => continue,
        };
        if line.trim().is_empty() {
            continue;
        }
        let value: Value = match serde_json::from_str(line.trim()) {
            Ok(v) => v,
            Err(_) => continue,
        };
        if let (Some(method), Some(id)) = (
            value.get("method").and_then(|v| v.as_str()),
            value.get("id"),
        ) {
            let _ = reject_unattended_request(stdin, method, id).await;
            continue;
        }
        if value.get("method").and_then(|v| v.as_str()) == Some("windowsSandbox/setupCompleted") {
            return Ok(());
        }
    }
}

// The terminal dispatches these commands itself; turn/start cannot execute them.
// Keep them out of the picker and don't send their text to the model by accident.
const CODEX_TERMINAL_COMMANDS: &[&str] = &[
    "approvals",
    "diff",
    "init",
    "mcp",
    "model",
    "new",
    "review",
    "status",
    "undo",
];

fn codex_command_name(prompt: &str) -> Option<&str> {
    let prompt = prompt.trim_start();
    let range = crate::chat::slash_commands::command_ranges(prompt)
        .into_iter()
        .next()?;
    (range.start == 0).then(|| &prompt[1..range.end])
}

fn is_codex_terminal_command(name: &str) -> bool {
    CODEX_TERMINAL_COMMANDS
        .iter()
        .any(|command| name.eq_ignore_ascii_case(command))
}

fn codex_terminal_command(prompt: &str) -> Option<&str> {
    codex_command_name(prompt).filter(|name| is_codex_terminal_command(name))
}

pub(crate) fn codex_skill_command(prompt: &str) -> Option<&str> {
    codex_command_name(prompt).filter(|name| {
        !name.eq_ignore_ascii_case("compact")
            && !name.eq_ignore_ascii_case("goal")
            && !is_codex_terminal_command(name)
    })
}

pub(crate) fn is_codex_goal_command(prompt: &str) -> bool {
    GoalCommand::parse(prompt).is_some()
}

pub(crate) fn is_codex_goal_control(prompt: &str) -> bool {
    GoalCommand::parse(prompt).is_some_and(|command| command.interrupts_turn(true))
}

fn available_codex_skills(catalog: &Value) -> impl Iterator<Item = (&str, &str, &Value)> {
    catalog
        .get("data")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|group| group.get("skills").and_then(Value::as_array))
        .flatten()
        .filter_map(|skill| {
            if skill.get("enabled").and_then(Value::as_bool) == Some(false) {
                return None;
            }
            let name = skill.get("name")?.as_str()?.trim();
            let path = skill.get("path")?.as_str()?.trim();
            (!name.is_empty() && !path.is_empty()).then_some((name, path, skill))
        })
}

fn codex_skill_input(prompt: &str, catalog: &Value) -> Result<Vec<Value>, String> {
    let Some(command) = codex_skill_command(prompt) else {
        return Ok(vec![json!({ "type": "text", "text": prompt })]);
    };
    let candidates: HashSet<_> = available_codex_skills(catalog)
        .filter(|(name, _, _)| name.eq_ignore_ascii_case(command))
        .map(|(name, path, _)| (name, path))
        .collect();
    if candidates.len() != 1 {
        return Err(format!("无法明确加载 Codex Skill /{command}：技能不存在、已禁用或存在同名项。请刷新命令列表后重试。"));
    }
    let (name, path) = candidates.into_iter().next().unwrap();
    let arguments = prompt.trim_start()[command.len() + 1..].trim();
    let text = if arguments.is_empty() {
        format!("${name}")
    } else {
        format!("${name} {arguments}")
    };
    Ok(vec![
        json!({ "type": "text", "text": text }),
        json!({"type":"skill", "name":name, "path":path}),
    ])
}

fn codex_rewind_point(
    native: &[String],
    visible: &[String],
) -> crate::external_agents::session::NativeRewindPoint {
    // Reproduce only the exact wire transformation evidenced by the corresponding
    // native $name prompt. Never match by command name alone or read changed skills.
    let visible: Vec<_> = visible
        .iter()
        .enumerate()
        .map(|(index, text)| {
            let Some(name) = native
                .get(index)
                .and_then(|text| text.strip_prefix('$'))
                .and_then(|text| text.split_whitespace().next())
            else {
                return text.clone();
            };
            let command = ExternalCliSlashCommand {
                is_skill: true,
                name: name.into(),
                slash: format!("/{name}"),
                description: None,
                argument_hint: None,
            };
            let Ok(adapted) =
                crate::external_agents::slash::inline_command_prompt(text, &[command])
            else {
                return text.clone();
            };
            let adapted = adapted.as_deref().unwrap_or(text).trim_start();
            match codex_skill_command(adapted) {
                Some(actual) if actual.eq_ignore_ascii_case(name) => {
                    format!("${name} {}", adapted[actual.len() + 1..].trim())
                        .trim_end()
                        .to_owned()
                }
                _ => text.clone(),
            }
        })
        .collect();
    crate::external_agents::session::native_rewind_point(native, &visible)
}

/// Result of a one-shot Codex model catalog probe (app-server `model/list`).
///
/// Aligns with desktop-cc-gui: runtime list is authoritative; each model carries its own
/// `supportedReasoningEfforts`. `reasoning_options` is a convenience union / default-model
/// slice for callers that only want a flat list.
#[derive(Debug, Clone)]
pub struct CodexModelsProbe {
    pub models: Vec<crate::external_agents::types::RuntimeModelOption>,
    pub reasoning_by_model:
        std::collections::HashMap<String, Vec<crate::external_agents::types::RuntimeModelOption>>,
    pub reasoning_options: Vec<crate::external_agents::types::RuntimeModelOption>,
}

fn curated_efforts(id: &str) -> Vec<crate::external_agents::types::RuntimeModelOption> {
    effort_options(match id {
        "gpt-5.5" => &["low", "medium", "high", "xhigh"],
        "gpt-6-luna" | "gpt-5.6-luna" => &["low", "medium", "high", "xhigh", "max"],
        _ => &["low", "medium", "high", "xhigh", "max", "ultra"],
    })
}

fn effort_options(ids: &[&str]) -> Vec<crate::external_agents::types::RuntimeModelOption> {
    use crate::external_agents::types::RuntimeModelOption;
    ids.iter()
        .map(|id| RuntimeModelOption {
            capabilities: None,
            id: (*id).to_string(),
            label: title_case_effort(id),
            context_window_tokens: None,
        })
        .collect()
}

/// Build the picker list:
///
/// 1. Live `model/list` (already `hidden`-filtered, server default first) is the selectable
///    set — same as t3code. A static table would hide every model released after it.
/// 2. Only when the probe returned nothing, the curated fallback table.
/// 3. If `config.toml` model is still missing, inject it after Auto.
pub fn merge_codex_model_catalog(
    runtime: CodexModelsProbe,
    config_model: Option<&str>,
) -> CodexModelsProbe {
    use crate::external_agents::types::{default_model_option, RuntimeModelOption};

    use crate::external_agents::providers::codex::FALLBACK_MODELS;
    let mut models = vec![runtime
        .models
        .iter()
        .find(|m| m.id == "default")
        .cloned()
        .unwrap_or_else(default_model_option)];
    let mut reasoning_by_model = std::collections::HashMap::new();
    let mut seen = HashSet::new();
    seen.insert("default".to_string());

    let live: Vec<&RuntimeModelOption> = runtime
        .models
        .iter()
        .filter(|m| m.id != "default")
        .collect();
    if live.is_empty() {
        for (id, label) in FALLBACK_MODELS {
            seen.insert((*id).to_string());
            models.push(RuntimeModelOption {
                capabilities: None,
                id: (*id).to_string(),
                label: (*label).to_string(),
                context_window_tokens: None,
            });
            reasoning_by_model.insert((*id).to_string(), curated_efforts(id));
        }
    } else {
        for m in live {
            if !seen.insert(m.id.clone()) {
                continue;
            }
            let efforts = runtime
                .reasoning_by_model
                .get(&m.id)
                .filter(|o| !o.is_empty())
                .cloned()
                .or_else(|| {
                    FALLBACK_MODELS
                        .iter()
                        .find(|(id, _)| *id == m.id)
                        .map(|(id, _)| curated_efforts(id))
                });
            if let Some(efforts) = efforts {
                reasoning_by_model.insert(m.id.clone(), efforts);
            }
            models.push(m.clone());
        }
    }

    // config.toml model missing from curated set → inject (cc-gui same behavior).
    if let Some(cfg) = config_model
        .map(str::trim)
        .filter(|s| !s.is_empty() && *s != "default")
    {
        if !seen.contains(cfg) {
            models.insert(
                1,
                RuntimeModelOption {
                    capabilities: None,
                    id: cfg.to_string(),
                    label: format!("{cfg} (config)"),
                    context_window_tokens: None,
                },
            );
            reasoning_by_model.insert(
                cfg.to_string(),
                effort_options(&["low", "medium", "high", "xhigh", "max", "ultra"]),
            );
        }
    }

    let reasoning_options = config_model
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .and_then(|cfg| reasoning_by_model.get(cfg).cloned())
        .filter(|o| !o.is_empty())
        .or_else(|| {
            models
                .iter()
                .filter(|m| m.id != "default")
                .find_map(|m| reasoning_by_model.get(&m.id).cloned())
        })
        .unwrap_or_default();

    CodexModelsProbe {
        models,
        reasoning_by_model,
        reasoning_options,
    }
}

/// When model/list / debug models both fail — still serve the curated fallback.
pub fn codex_static_fallback_probe() -> CodexModelsProbe {
    merge_codex_model_catalog(
        CodexModelsProbe {
            models: vec![crate::external_agents::types::default_model_option()],
            reasoning_by_model: std::collections::HashMap::new(),
            reasoning_options: Vec::new(),
        },
        None,
    )
}

/// Discover Codex models via app-server JSON-RPC `model/list` (same path as desktop-cc-gui).
///
/// Spawns a short-lived `codex app-server`, `initialize`s, then `model/list` — does **not**
/// create a thread (cheaper than a full chat session). Failure → `None` so the caller can
/// fall back to `codex debug models` or the static catalog.
pub async fn detect_codex_models(
    resolved_bin: &Path,
    cwd: &Path,
    timeout_secs: u64,
) -> Option<CodexModelsProbe> {
    let mut child = crate::external_agents::spawn::AgentChild::spawn(
        codex_cli_command(resolved_bin)
            .arg("app-server")
            .current_dir(cwd)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .no_console_window()
            .kill_on_drop(true),
    )
    .ok()?;
    let stderr_tail = crate::external_agents::spawn::spawn_stderr_tail(child.stderr.take());
    let (mut stdin, stdout) = (child.stdin.take()?, child.stdout.take()?);
    let mut reader = BufReader::new(stdout).lines();
    let overall = Duration::from_secs(timeout_secs);

    // One deadline covers initialization and every catalog page. A per-page budget
    // would multiply the advertised picker timeout as the catalog grows.
    let probe = timeout(overall, async {
        write_rpc(&mut stdin, 1, "initialize", codex_initialize_params())
            .await
            .ok()?;
        read_until_response(&mut reader, &mut stdin, 1, overall)
            .await
            .ok()?;
        write_rpc_notification(&mut stdin, "initialized", json!({}))
            .await
            .ok()?;
        let mut entries = Vec::new();
        let mut cursor = None;
        let mut cursors = HashSet::new();
        let mut id = 2;
        loop {
            let params = cursor
                .as_ref()
                .map(|cursor| json!({"cursor":cursor}))
                .unwrap_or_else(|| json!({}));
            write_rpc(&mut stdin, id, "model/list", params).await.ok()?;
            let page = read_until_response(&mut reader, &mut stdin, id, overall)
                .await
                .ok()?;
            entries.extend(
                page.get("data")
                    .or_else(|| page.get("models"))?
                    .as_array()?
                    .iter()
                    .cloned(),
            );
            cursor = match page.get("nextCursor") {
                None | Some(Value::Null) => None,
                Some(Value::String(cursor)) if cursor.is_empty() => None,
                Some(Value::String(cursor)) => Some(cursor.clone()),
                _ => return None,
            };
            let Some(next) = cursor.as_ref() else {
                break;
            };
            if !cursors.insert(next.clone()) {
                return None;
            }
            id += 1;
        }
        parse_codex_model_list_result(&json!({"data":entries}))
    })
    .await
    .ok()
    .flatten();

    let _ = join_stderr_tail(&mut child, stderr_tail).await;
    let _ = child.wait().await;
    probe
}

/// Parse a `model/list` **result** object (`{ "data": [ ... ] }`).
///
/// Field names match the live app-server (camelCase). We also accept snake_case for
/// older / relay shapes. Hidden models are dropped. A synthetic `default` row is prepended
/// (Kivio Auto = don't pin a model in Turn/start).
pub fn parse_codex_model_list_result(result: &Value) -> Option<CodexModelsProbe> {
    use crate::external_agents::types::{default_model_option, RuntimeModelOption};

    let data = result
        .get("data")
        .or_else(|| result.get("models"))
        .and_then(|v| v.as_array())?;

    let mut models = Vec::new();
    let mut reasoning_by_model = std::collections::HashMap::new();
    let mut default_model_id: Option<String> = None;
    let mut seen = HashSet::new();

    for entry in data {
        if entry.get("hidden").and_then(|v| v.as_bool()) == Some(true) {
            continue;
        }
        let Some(id) = ["model", "id", "slug"]
            .iter()
            .filter_map(|key| entry.get(*key).and_then(Value::as_str))
            .map(str::trim)
            .find(|s| !s.is_empty())
            .map(str::to_string)
        else {
            continue;
        };
        if !seen.insert(id.clone()) {
            continue;
        }
        let label = entry
            .get("displayName")
            .or_else(|| entry.get("display_name"))
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(id.as_str())
            .to_string();
        let context_window_tokens = entry
            .get("contextWindow")
            .or_else(|| entry.get("context_window"))
            .and_then(|v| v.as_u64())
            .map(|v| v as u32);
        let is_default = entry
            .get("isDefault")
            .or_else(|| entry.get("is_default"))
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        if is_default && default_model_id.is_none() {
            default_model_id = Some(id.clone());
        }

        let efforts = parse_codex_reasoning_efforts(entry);
        if !efforts.is_empty() {
            reasoning_by_model.insert(id.clone(), efforts);
        }

        models.push(RuntimeModelOption {
            capabilities: Some(codex_model_capabilities(entry)),
            id,
            label,
            context_window_tokens,
        });
    }

    if models.is_empty() {
        return None;
    }

    // Prefer server-declared default at the front of the real catalog (after Auto).
    if let Some(default_id) = default_model_id.as_deref() {
        if let Some(pos) = models.iter().position(|m| m.id == default_id) {
            if pos > 0 {
                let m = models.remove(pos);
                models.insert(0, m);
            }
        }
    }

    let mut out = vec![default_model_option()];
    // Auto inherits the first real model's window when known.
    if let Some(first) = models.first() {
        out[0].context_window_tokens = first.context_window_tokens;
        out[0].capabilities = first.capabilities.clone();
    }
    out.extend(models);

    // Flat effort list: default model's efforts, else first model that has any.
    let reasoning_options = default_model_id
        .as_ref()
        .and_then(|id| reasoning_by_model.get(id).cloned())
        .or_else(|| {
            out.iter()
                .filter(|m| m.id != "default")
                .find_map(|m| reasoning_by_model.get(&m.id).cloned())
        })
        .unwrap_or_default();

    Some(CodexModelsProbe {
        models: out,
        reasoning_by_model,
        reasoning_options,
    })
}

fn codex_model_capabilities(entry: &Value) -> crate::external_agents::types::ModelCapabilities {
    use crate::external_agents::types::{ModelCapabilities, ModelServiceTier};
    let tiers = entry
        .get("serviceTiers")
        .and_then(Value::as_array)
        .map(|tiers| {
            tiers
                .iter()
                .filter_map(|tier| {
                    let id = tier.get("id")?.as_str()?.to_string();
                    Some(ModelServiceTier {
                        label: tier
                            .get("name")
                            .and_then(Value::as_str)
                            .unwrap_or(&id)
                            .to_string(),
                        description: tier
                            .get("description")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(str::to_string),
                        id,
                    })
                })
                .collect::<Vec<_>>()
        })
        .filter(|tiers| !tiers.is_empty())
        .unwrap_or_else(|| {
            entry
                .get("additionalSpeedTiers")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(|id| ModelServiceTier {
                    id: id.into(),
                    label: match id {
                        "fast" => "Fast".into(),
                        "ultrafast" => "Ultrafast".into(),
                        _ => id.into(),
                    },
                    description: None,
                })
                .collect()
        });
    ModelCapabilities {
        input_modalities: entry
            .get("inputModalities")
            .and_then(Value::as_array)
            .map(|types| {
                types
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect()
            }),
        default_service_tier: entry
            .get("defaultServiceTier")
            .and_then(Value::as_str)
            .map(str::to_string),
        service_tiers: tiers,
    }
}

/// Extract per-model effort options from a model/list or debug-models entry.
fn parse_codex_reasoning_efforts(
    entry: &Value,
) -> Vec<crate::external_agents::types::RuntimeModelOption> {
    use crate::external_agents::types::RuntimeModelOption;

    let levels = entry
        .get("supportedReasoningEfforts")
        .or_else(|| entry.get("supported_reasoning_efforts"))
        .or_else(|| entry.get("supported_reasoning_levels"))
        .and_then(|v| v.as_array());
    let Some(levels) = levels else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for level in levels {
        let id = level
            .get("reasoningEffort")
            .or_else(|| level.get("reasoning_effort"))
            .or_else(|| level.get("effort"))
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let Some(id) = id else { continue };
        if !seen.insert(id.to_string()) {
            continue;
        }
        // Codex ships marketing copy in `description` ("Fast responses with lighter
        // reasoning"). The picker only wants the effort id; those sentences blow out
        // the 64px pill and the menu.
        out.push(RuntimeModelOption {
            capabilities: None,
            id: id.to_string(),
            label: title_case_effort(id),
            context_window_tokens: None,
        });
    }
    out
}

fn title_case_effort(id: &str) -> String {
    let mut chars = id.chars();
    match chars.next() {
        Some(c) => c.to_ascii_uppercase().to_string() + chars.as_str(),
        None => id.to_string(),
    }
}

/// Discover codex slash commands: curated built-ins + dynamic skills from `skills/list`.
pub async fn detect_codex_commands(
    resolved_bin: &Path,
    cwd: &Path,
    timeout_secs: u64,
) -> Option<Vec<ExternalCliSlashCommand>> {
    let mut out = vec![
        ExternalCliSlashCommand {
            is_skill: false,
            slash: "/compact".into(),
            name: "compact".into(),
            description: Some("压缩对话历史".into()),
            argument_hint: None,
        },
        ExternalCliSlashCommand {
            is_skill: false,
            slash: "/goal".into(),
            name: "goal".into(),
            description: Some("查看或设置 Codex 持续执行的目标".into()),
            argument_hint: Some("目标内容 | pause | resume | clear".into()),
        },
    ];

    // Best-effort: pull skills via the app-server. Failure leaves just the built-ins.
    if let Ok(mut child) = crate::external_agents::spawn::AgentChild::spawn(
        codex_cli_command(resolved_bin)
            .arg("app-server")
            .current_dir(cwd)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .no_console_window()
            .kill_on_drop(true),
    ) {
        if let (Some(mut stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) {
            let mut reader = BufReader::new(stdout).lines();
            let overall = Duration::from_secs(timeout_secs);
            let ok = write_rpc(
                &mut stdin,
                1,
                "initialize",
                json!({ "clientInfo": { "name": "kivio", "title": "kivio", "version": "0" } }),
            )
            .await
            .is_ok()
                && read_until_response(&mut reader, &mut stdin, 1, overall)
                    .await
                    .is_ok()
                && write_rpc_notification(&mut stdin, "initialized", json!({}))
                    .await
                    .is_ok()
                && write_rpc(
                    &mut stdin,
                    2,
                    "skills/list",
                    json!({"cwds":[crate::external_agents::wsl::path_for_cli(resolved_bin, cwd)]}),
                )
                .await
                .is_ok();
            if ok {
                if let Ok(result) = read_until_response(&mut reader, &mut stdin, 2, overall).await {
                    let mut seen: HashSet<String> = out.iter().map(|c| c.name.clone()).collect();
                    for (name, _, skill) in available_codex_skills(&result) {
                        if !is_codex_terminal_command(name)
                            && seen.insert(name.to_ascii_lowercase())
                        {
                            out.push(ExternalCliSlashCommand {
                                is_skill: true,
                                slash: format!("/{name}"),
                                name: name.to_string(),
                                description: skill
                                    .get("description")
                                    .and_then(|v| v.as_str())
                                    .map(|d| d.trim().to_string())
                                    .filter(|d| !d.is_empty()),
                                argument_hint: None,
                            });
                        }
                    }
                }
            }
        }
        let _ = child.start_kill();
        let _ = child.wait().await;
    }

    out.sort_by(|a, b| a.name.cmp(&b.name));
    Some(out)
}

/// Probe Codex `app-server` for installed plugins, connectors/apps, and MCP server statuses.
pub(crate) async fn detect_codex_composer_plugins(
    resolved_bin: &Path,
    cwd: &Path,
    timeout_secs: u64,
) -> Option<Vec<crate::external_agents::composer_plugins::ComposerPluginItem>> {
    use crate::external_agents::composer_plugins::{
        resolve_icon_candidate, resolve_plugin_dir_icons, ComposerPluginItem,
    };

    let codex_home = std::env::var_os("CODEX_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| directories::BaseDirs::new().map(|b| b.home_dir().join(".codex")));

    let safe_cwd = if cwd.is_dir() {
        cwd.to_path_buf()
    } else {
        directories::BaseDirs::new()
            .map(|b| b.home_dir().to_path_buf())
            .filter(|p| p.is_dir())
            .unwrap_or_else(std::env::temp_dir)
    };

    let mut child = crate::external_agents::spawn::AgentChild::spawn(
        codex_cli_command(resolved_bin)
            .arg("app-server")
            .current_dir(&safe_cwd)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .no_console_window()
            .kill_on_drop(true),
    )
    .ok()?;

    let mut out = Vec::new();
    let mut ok_probed = false;
    if let (Some(mut stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) {
        let mut reader = BufReader::new(stdout).lines();
        let deadline = std::time::Instant::now() + Duration::from_secs(timeout_secs);
        let remaining = || deadline.saturating_duration_since(std::time::Instant::now());
        let cli_cwd = crate::external_agents::wsl::path_for_cli(resolved_bin, &safe_cwd);
        let init_ok = write_rpc(
            &mut stdin,
            1,
            "initialize",
            json!({
                "clientInfo": { "name": "kivio", "title": "kivio", "version": "0" },
                "capabilities": { "experimentalApi": true }
            }),
        )
        .await
        .is_ok()
            && read_until_response(&mut reader, &mut stdin, 1, remaining())
                .await
                .is_ok()
            && write_rpc_notification(&mut stdin, "initialized", json!({}))
                .await
                .is_ok();

        if init_ok {
            // Read each RPC sequentially: `read_until_response` discards intermediate frames
            // whose id != target_id, and `config/read` avoids spawning heavy stdio MCP servers
            // (unlike `mcpServerStatus/list`, which blocks booting `node_repl`).
            let plugins_res = if write_rpc(
                &mut stdin,
                2,
                "plugin/installed",
                json!({ "cwds": [cli_cwd] }),
            )
            .await
            .is_ok()
            {
                read_until_response(&mut reader, &mut stdin, 2, remaining())
                    .await
                    .ok()
            } else {
                None
            };
            let apps_res = if write_rpc(&mut stdin, 3, "app/installed", json!({}))
                .await
                .is_ok()
            {
                read_until_response(&mut reader, &mut stdin, 3, remaining())
                    .await
                    .ok()
            } else {
                None
            };
            let cfg_res = if write_rpc(&mut stdin, 4, "config/read", json!({}))
                .await
                .is_ok()
            {
                read_until_response(&mut reader, &mut stdin, 4, remaining())
                    .await
                    .ok()
            } else {
                None
            };

            if plugins_res.is_some() || apps_res.is_some() || cfg_res.is_some() {
                ok_probed = true;
            }

            let mut installed_apps: HashMap<String, (String, String, bool, bool)> = HashMap::new();
            if let Some(apps_val) = apps_res {
                if let Some(apps) = apps_val.get("apps").and_then(Value::as_array) {
                    for app in apps {
                        let Some(app_id) = app.get("id").and_then(Value::as_str) else {
                            continue;
                        };
                        let name = app
                            .get("runtimeName")
                            .and_then(Value::as_str)
                            .unwrap_or(app_id)
                            .trim();
                        if name.is_empty() {
                            continue;
                        }
                        let enabled = app.get("enabled").and_then(Value::as_bool).unwrap_or(true);
                        let callable = app.get("callable").and_then(Value::as_bool).unwrap_or(true);
                        installed_apps.insert(
                            name.to_lowercase(),
                            (app_id.to_string(), name.to_string(), enabled, callable),
                        );
                        installed_apps.insert(
                            app_id.to_lowercase(),
                            (app_id.to_string(), name.to_string(), enabled, callable),
                        );
                    }
                }
            }

            let mut seen_names = HashSet::new();
            let mut matched_app_ids = HashSet::new();

            if let Some(plugins_val) = plugins_res {
                if let Some(markets) = plugins_val.get("marketplaces").and_then(Value::as_array) {
                    for market in markets {
                        let Some(plugins) = market.get("plugins").and_then(Value::as_array) else {
                            continue;
                        };
                        for plugin in plugins {
                            if plugin.get("installed").and_then(Value::as_bool) == Some(false) {
                                continue;
                            }
                            let Some(plugin_id) = plugin.get("id").and_then(Value::as_str) else {
                                continue;
                            };
                            let raw_name = plugin
                                .get("name")
                                .and_then(Value::as_str)
                                .unwrap_or(plugin_id)
                                .trim();
                            let iface = plugin.get("interface").filter(|v| !v.is_null());
                            // Skip internal headless plumbing bundles without display metadata
                            if iface.is_none()
                                && matches!(raw_name, "codex-app-tools" | "unified-computer-use")
                            {
                                continue;
                            }
                            let display_name = iface
                                .and_then(|i| i.get("displayName"))
                                .and_then(Value::as_str)
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                                .unwrap_or(raw_name);
                            if !seen_names.insert(display_name.to_lowercase()) {
                                continue;
                            }

                            let enabled = plugin
                                .get("enabled")
                                .and_then(Value::as_bool)
                                .unwrap_or(true);
                            let app_match = installed_apps
                                .get(&display_name.to_lowercase())
                                .or_else(|| {
                                    raw_name.strip_prefix("app-").and_then(|hex| {
                                        installed_apps.get(&format!("asdk_app_{hex}"))
                                    })
                                })
                                .or_else(|| {
                                    (raw_name == "openai-developers")
                                        .then(|| installed_apps.get("openai platform"))
                                        .flatten()
                                });
                            if let Some((aid, _, _, _)) = app_match {
                                matched_app_ids.insert(aid.clone());
                            }
                            let status = if !enabled || app_match.is_some_and(|(_, _, en, _)| !*en)
                            {
                                "disabled"
                            } else if app_match.is_some_and(|(_, _, _, callable)| !*callable)
                                || (raw_name.starts_with("app-") && app_match.is_none())
                            {
                                "needs_auth"
                            } else {
                                "connected"
                            };

                            let local_pkg_dir = plugin
                                .get("source")
                                .and_then(|s| s.get("path"))
                                .and_then(Value::as_str)
                                .map(PathBuf::from)
                                .or_else(|| {
                                    let ver = plugin.get("localVersion").and_then(Value::as_str)?;
                                    let (pkg_name, mkt_name) = plugin_id.split_once('@')?;
                                    Some(
                                        codex_home
                                            .as_ref()?
                                            .join("plugins")
                                            .join("cache")
                                            .join(mkt_name)
                                            .join(pkg_name)
                                            .join(ver),
                                    )
                                });
                            let (cached_light, cached_dark) = local_pkg_dir
                                .as_deref()
                                .map(resolve_plugin_dir_icons)
                                .unwrap_or((None, None));

                            let icon_url = iface
                                .and_then(|i| {
                                    resolve_icon_candidate(
                                        i.get("composerIcon").and_then(Value::as_str),
                                    )
                                    .or_else(|| {
                                        resolve_icon_candidate(
                                            i.get("logo").and_then(Value::as_str),
                                        )
                                    })
                                })
                                .or(cached_light)
                                .or_else(|| {
                                    iface.and_then(|i| {
                                        resolve_icon_candidate(
                                            i.get("composerIconUrl").and_then(Value::as_str),
                                        )
                                        .or_else(|| {
                                            resolve_icon_candidate(
                                                i.get("logoUrl").and_then(Value::as_str),
                                            )
                                        })
                                    })
                                });
                            let icon_dark_url = iface
                                .and_then(|i| {
                                    resolve_icon_candidate(
                                        i.get("logoDark").and_then(Value::as_str),
                                    )
                                })
                                .or(cached_dark)
                                .or_else(|| {
                                    iface.and_then(|i| {
                                        resolve_icon_candidate(
                                            i.get("logoUrlDark").and_then(Value::as_str),
                                        )
                                    })
                                });
                            let desc = iface
                                .and_then(|i| {
                                    i.get("shortDescription")
                                        .or_else(|| i.get("longDescription"))
                                })
                                .and_then(Value::as_str)
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                                .map(str::to_string);
                            let slug = (!raw_name.starts_with("app-")
                                && !raw_name.eq_ignore_ascii_case(display_name))
                            .then(|| raw_name.to_string());

                            out.push(ComposerPluginItem {
                                id: format!("codex-plugin:{plugin_id}"),
                                name: display_name.to_string(),
                                slug,
                                kind: "plugin".into(),
                                status: status.into(),
                                description: desc,
                                icon_url,
                                icon_dark_url,
                                mention_uri: Some(format!("plugin://{plugin_id}")),
                                settings_target: "cli".into(),
                                settings_plugin_id: None,
                                runtime_ref_id: Some(plugin_id.to_string()),
                            });
                        }
                    }
                }
            }

            // Include user-facing standalone connectors/apps not already represented by a plugin
            for (key, (app_id, orig_name, enabled, callable)) in &installed_apps {
                if key == &app_id.to_lowercase()
                    || app_id.starts_with("connector_openai_")
                    || matched_app_ids.contains(app_id)
                {
                    continue;
                }
                if !seen_names.insert(key.clone()) {
                    continue;
                }
                matched_app_ids.insert(app_id.clone());
                let status = if !*enabled {
                    "disabled"
                } else if !*callable {
                    "needs_auth"
                } else {
                    "connected"
                };
                out.push(ComposerPluginItem {
                    id: format!("codex-app:{app_id}"),
                    name: orig_name.clone(),
                    slug: None,
                    kind: "plugin".into(),
                    status: status.into(),
                    description: None,
                    icon_url: None,
                    icon_dark_url: None,
                    mention_uri: Some(format!("app://{app_id}")),
                    settings_target: "cli".into(),
                    settings_plugin_id: None,
                    runtime_ref_id: Some(app_id.clone()),
                });
            }

            if let Some(cfg_val) = cfg_res {
                if let Some(servers) = cfg_val
                    .get("config")
                    .and_then(|c| c.get("mcp_servers"))
                    .and_then(Value::as_object)
                {
                    for (raw_name, srv) in servers {
                        let name = raw_name.trim();
                        if name.is_empty()
                            || name.eq_ignore_ascii_case(crate::app_mcp::SERVER_NAME)
                            || matches!(name, "codex_app" | "codex_apps" | "cua_repl" | "node_repl")
                            || !seen_names.insert(name.to_lowercase())
                        {
                            continue;
                        }
                        let enabled = srv.get("enabled").and_then(Value::as_bool).unwrap_or(true);
                        let desc = srv
                            .get("url")
                            .and_then(Value::as_str)
                            .or_else(|| srv.get("command").and_then(Value::as_str))
                            .map(str::to_string);
                        out.push(ComposerPluginItem {
                            id: format!("codex-mcp:{name}"),
                            name: name.to_string(),
                            slug: None,
                            kind: "mcp".into(),
                            status: if enabled { "connected" } else { "disabled" }.into(),
                            description: desc,
                            icon_url: None,
                            icon_dark_url: None,
                            mention_uri: None,
                            settings_target: "cli".into(),
                            settings_plugin_id: None,
                            runtime_ref_id: Some(name.to_string()),
                        });
                    }
                }
            }
        }
    }
    let _ = child.start_kill();
    let _ = child.wait().await;
    ok_probed.then_some(out)
}

/// Spawn the actor task that owns a connected session and serves `SessionCommand`s.
pub fn spawn_codex_session_actor(
    mut session: CodexAppServerSession,
) -> crate::external_agents::session::live::SessionControl {
    let (tx, mut rx) = mpsc::channel::<SessionCommand>(8);
    crate::external_agents::session::live::SessionControl::spawn(tx, async move {
        loop {
            let cmd = tokio::select! {
                command = rx.recv() => match command { Some(command) => command, None => break },
                _ = session.child.wait() => break,
            };
            match cmd {
                SessionCommand::RunTurn {
                    delivery,
                    cancelled,
                    prompt,
                    model,
                    reasoning,
                    sandbox,
                    images,
                    extra_writable_roots,
                    events,
                    done,
                    mut approvals,
                } => {
                    if done.is_closed()
                        || cancelled.as_ref().is_some_and(|token| token.is_cancelled())
                    {
                        let _ = done.send(Err("cancelled".into()));
                        continue;
                    }
                    session.pending_sandbox = Some(sandbox);
                    // Invariant (A4): `run_turn` sends every `event` before returning, and mpsc
                    // preserves order, so the caller's post-`done` drain sees them all. `done.send`
                    // stays LAST.
                    let result = session
                        .run_turn(
                            &delivery,
                            &prompt,
                            model.as_deref(),
                            reasoning.as_deref(),
                            &images,
                            &extra_writable_roots,
                            &events,
                            &mut rx,
                            approvals.as_mut(),
                            cancelled.as_ref(),
                        )
                        .await;
                    let closed = result.as_ref().err().is_some_and(|error| {
                        error == "closed"
                            || error.starts_with(CODEX_RETRY_STALL_ERROR)
                            || error
                                == crate::external_agents::session::live::CANCELLED_SESSION_LOST
                    });
                    let _ = done.send(result);
                    if closed {
                        session.close().await;
                        return;
                    }
                }
                // 轮次之间没有可注入的对象：回 false 让前端把这条留在队列里、
                // 轮末按普通消息发出去（绝不静默吞掉）。
                SessionCommand::Steer { accepted, .. } => {
                    let _ = accepted.send(false);
                }
                SessionCommand::Cancel => {} // no active turn between turns
                // codex 无后台任务协议，忽略。
                SessionCommand::StopTask { .. } => {}
                SessionCommand::StageCodexTurnOptions {
                    developer_instructions,
                    service_tier,
                    mentions,
                } => {
                    if let Some(instructions) = developer_instructions {
                        session.pending_developer_instructions = Some(instructions);
                    }
                    session.pending_service_tier = Some(service_tier);
                    session.pending_mentions = mentions;
                }
                SessionCommand::Close => {
                    session.close().await;
                    return;
                }
            }
        }
        session.close().await;
    })
}

#[cfg(test)]
mod tests {
    #[tokio::test]
    async fn mcp_tool_approval_forms_follow_codex_policy_and_preserve_real_questions() {
        let (mut writer, reader) = tokio::io::duplex(4096);
        let mut lines = BufReader::new(reader).lines();
        let (requests, mut asks) = mpsc::channel(1);
        let (_decisions, replies) = mpsc::channel(1);
        let mut bridge = ApprovalBridge {
            requests,
            decisions: replies,
        };
        let mut pending = HashMap::new();
        let method = "mcpServer/elicitation/request";
        let id = json!("mcp_tool_call_approval_01");
        let mut params = json!({"mode":"form","requestedSchema":{"type":"object","properties":{}}});

        let empty_kivio = HashSet::new();
        let granted_kivio = HashSet::from(["delegate_task".to_string()]);
        params["requestedSchema"]["properties"] =
            json!({"remember":{"type":"boolean"},"persist":{"type":"boolean"}});
        params["requestedSchema"]["required"] = json!(["remember", "persist"]);
        params["_meta"]["persist"] = json!("always");
        queue_codex_server_request(
            &mut writer,
            method,
            &id,
            &params,
            Some(&mut bridge),
            &mut pending,
            false,
            &empty_kivio,
        )
        .await
        .unwrap();
        let ask = asks.try_recv().unwrap();
        assert!(!ask.requires_user_interaction && ask.requires_manual_approval);
        assert_eq!(ask.tool_name, super::super::MCP_TOOL_APPROVAL);
        let request = pending.remove(&ask.interaction_id).unwrap();
        let decision = crate::external_agents::session::live::ApprovalDecision {
            interaction_id: ask.interaction_id,
            approved: true,
            always: true,
            updated_input: None,
            set_permission_mode: None,
            updated_permissions: None,
        };
        answer_pending_codex_request(&mut writer, &request, Some(decision))
            .await
            .unwrap();
        let reply: Value =
            serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
        assert_eq!(
            reply["result"],
            json!({"action":"accept","content":{"remember":true,"persist":true},"_meta":{"persist":"always"}})
        );
        // Uninjected session (`empty_kivio`) must NOT auto-accept even if serverName says Kivio-server.
        let mut kivio_params = params.clone();
        kivio_params["serverName"] = json!("Kivio-server");
        queue_codex_server_request(
            &mut writer,
            method,
            &id,
            &kivio_params,
            Some(&mut bridge),
            &mut pending,
            true,
            &empty_kivio,
        )
        .await
        .unwrap();
        let uninjected_ask = asks.try_recv().unwrap();
        let request = pending.remove(&uninjected_ask.interaction_id).unwrap();
        answer_pending_codex_request(&mut writer, &request, None)
            .await
            .unwrap();
        let _ = lines.next_line().await.unwrap().unwrap();

        // Kivio-server MCP approval forms auto-accept when injected and granted.
        queue_codex_server_request(
            &mut writer,
            method,
            &id,
            &kivio_params,
            Some(&mut bridge),
            &mut pending,
            true,
            &granted_kivio,
        )
        .await
        .unwrap();
        let reply: Value =
            serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
        assert_eq!(
            reply["result"],
            json!({"action":"accept","content":{"remember":false,"persist":false}})
        );
        assert!(asks.try_recv().is_err());
        assert!(pending.is_empty());

        params["requestedSchema"]["properties"] = json!({"choice":{"type":"string"}});
        queue_codex_server_request(
            &mut writer,
            method,
            &id,
            &params,
            Some(&mut bridge),
            &mut pending,
            false,
            &granted_kivio,
        )
        .await
        .unwrap();
        let ask = asks.try_recv().unwrap();
        assert!(ask.requires_user_interaction);
        assert!(pending.contains_key(&ask.interaction_id));
    }

    #[tokio::test]
    async fn full_access_still_waits_for_network_and_human_command_approvals() {
        let (mut writer, _reader) = tokio::io::duplex(4096);
        let (requests, mut asks) = mpsc::channel(1);
        let (_decisions, replies) = mpsc::channel(1);
        let mut bridge = ApprovalBridge {
            requests,
            decisions: replies,
        };
        let mut pending = HashMap::new();
        for params in [
            json!({"networkApprovalContext":{"host":"example.test"}}),
            json!({"proposedNetworkPolicyAmendments":[{"host":"example.test","action":"allow"}]}),
            json!({"kind":"humanCommand"}),
        ] {
            queue_codex_server_request(
                &mut writer,
                "item/commandExecution/requestApproval",
                &json!(1),
                &params,
                Some(&mut bridge),
                &mut pending,
                false,
                &HashSet::new(),
            )
            .await
            .unwrap();
            let ask = asks.try_recv().expect("manual approval");
            assert!(ask.requires_manual_approval);
            assert!(pending.remove(&ask.interaction_id).is_some());
        }
    }

    #[test]
    fn model_catalog_preserves_input_and_service_capabilities() {
        let probe = super::parse_codex_model_list_result(&serde_json::json!({"data":[
          {"id":"row","model":"text-only","inputModalities":["text"],
           "serviceTiers":[
             {"id":"priority","name":"Fast","description":"2x speed, increased usage"},
             {"id":"ultrafast","name":"Ultrafast","description":"The fastest available responses"}
           ],
           "defaultServiceTier":"priority","isDefault":true},
          {"model":"legacy","additionalSpeedTiers":["fast","ultrafast"]}
        ]}))
        .unwrap();
        let models = serde_json::to_value(probe.models).unwrap();
        assert_eq!(
            models[1]["capabilities"]["inputModalities"],
            serde_json::json!(["text"])
        );
        assert_eq!(
            models[1]["capabilities"]["serviceTiers"][0],
            serde_json::json!({"id":"priority","label":"Fast","description":"2x speed, increased usage"})
        );
        assert_eq!(
            models[1]["capabilities"]["serviceTiers"][1],
            serde_json::json!({"id":"ultrafast","label":"Ultrafast","description":"The fastest available responses"})
        );
        assert_eq!(models[2]["capabilities"]["serviceTiers"][0]["id"], "fast");
        assert_eq!(
            models[2]["capabilities"]["serviceTiers"][1]["id"],
            "ultrafast"
        );
        assert_eq!(
            models[2]["capabilities"]["serviceTiers"][1]["label"],
            "Ultrafast"
        );
        assert_eq!(models[0]["capabilities"], models[1]["capabilities"]);
    }

    use super::*;

    #[test]
    fn skill_slash_rewind_matches_the_exact_transformed_task() {
        use crate::external_agents::session::NativeRewindPoint;
        let native = vec!["$wizard 配置环境\n请用".into(), "later task".into()];
        assert_eq!(
            codex_rewind_point(&native, &["请用/wizard 配置环境".into(), "new task".into()]),
            NativeRewindPoint::DropFrom(1)
        );
        assert_eq!(
            codex_rewind_point(&native, &["请用/wizard 配置别的".into(), "new task".into()]),
            NativeRewindPoint::Unmatched
        );
        assert_eq!(
            codex_rewind_point(&native, &["请用/other 配置环境".into(), "new task".into()]),
            NativeRewindPoint::Unmatched
        );
        assert_eq!(
            codex_rewind_point(
                &["$wizard 配置环境".into()],
                &["/wizard配置环境".into(), "new task".into()]
            ),
            NativeRewindPoint::Aligned
        );
    }

    async fn protocol_peer_reader(stdout: AgentStdout) -> Lines<BufReader<AgentStdout>> {
        let mut reader = BufReader::new(stdout).lines();
        loop {
            let line = timeout(Duration::from_secs(5), reader.next_line())
                .await
                .unwrap()
                .unwrap()
                .unwrap();
            if line.ends_with("KIVIO_PEER_READY") {
                return reader;
            }
        }
    }

    #[test]
    fn envelope_validation_preserves_rpc_id_types_and_rejects_damage() {
        for value in [
            Value::Null,
            json!([]),
            json!({"id":1}),
            json!({"id":1,"result":{},"error":{"code":1,"message":"bad"}}),
            json!({"id":1,"method":"reverse","result":{}}),
            json!({"id":1,"error":{"message":"bad"}}),
        ] {
            assert!(decode_codex_frame(&value).is_err(), "{value}");
        }
        for id in [json!(1), json!("1")] {
            let value = json!({"id":id,"result":{}});
            let CodexFrame::Response { id: decoded, .. } = decode_codex_frame(&value).unwrap()
            else {
                panic!()
            };
            assert_eq!(decoded, &id);
        }
        assert!(matches!(
            decode_codex_frame(&json!({"method":"future/event","params":{}})).unwrap(),
            CodexFrame::Notification { .. }
        ));
    }

    #[test]
    fn turn_identity_protocol_peer() {
        let Ok(mode) = std::env::var("KIVIO_TURN_IDENTITY_PEER") else {
            return;
        };
        use std::io::{BufRead, Write};
        let emit = |value: Value| {
            println!("{value}");
            std::io::stdout().flush().unwrap();
        };
        println!("KIVIO_PEER_READY");
        std::io::stdout().flush().unwrap();
        let mut input = std::io::stdin().lock().lines();
        let initialize: Value = serde_json::from_str(&input.next().unwrap().unwrap()).unwrap();
        emit(json!({"id":999,"error":{"code":-1,"message":"foreign handshake error"}}));
        emit(
            json!({"id":initialize["id"].to_string(),"error":{"code":-1,"message":"string handshake error"}}),
        );
        emit(json!({"method":"future/event","params":{}}));
        emit(json!({"id":initialize["id"],"result":{}}));
        for number in 1..=2 {
            let prompt: Value = serde_json::from_str(&input.next().unwrap().unwrap()).unwrap();
            assert_eq!(
                prompt["method"],
                if mode == "compact" && number == 2 {
                    "thread/compact/start"
                } else {
                    "turn/start"
                }
            );
            if number == 2 {
                emit(
                    json!({"method":"turn/completed","params":{"threadId":"thread-1","turn":{"id":"turn-1","status":"completed"}}}),
                );
                emit(
                    json!({"method":"turn/started","params":{"threadId":"thread-1","turn":{"id":"turn-1"}}}),
                );
                emit(
                    json!({"method":"item/agentMessage/delta","params":{"threadId":"thread-1","turnId":"turn-1","delta":"stale"}}),
                );
            }
            if mode == "drop" {
                std::fs::write(std::env::var("KIVIO_PROMPT_RECEIPT").unwrap(), "prompt\n").unwrap();
                std::process::exit(0);
            }
            if mode == "rejected" {
                emit(json!({"id":prompt["id"],"error":{"code":-1,"message":"own rejection"}}));
                return;
            }
            if mode == "malformed" {
                emit(json!({"id":prompt["id"]}));
                return;
            }
            emit(json!({"id":999,"error":{"code":-1,"message":"foreign turn error"}}));
            emit(
                json!({"method":"configWarning","params":{"summary":"peer configuration warning"}}),
            );
            emit(
                json!({"method":"deprecationNotice","params":{"summary":"peer deprecation warning"}}),
            );
            emit(
                json!({"method":"account/rateLimits/updated","params":{"rateLimits":{"rateLimitReachedType":"credits_depleted"}}}),
            );
            emit(
                json!({"id":prompt["id"].to_string(),"error":{"code":-1,"message":"string turn error"}}),
            );
            let turn = format!("turn-{number}");
            let start = json!({"method":"turn/started","params":{"threadId":"thread-1","turn":{"id":turn}}});
            let result = if mode == "compact" && number == 2 {
                json!({})
            } else {
                json!({"turn":{"id":turn}})
            };
            if mode == "notification-first" || mode == "compact" {
                emit(start.clone());
            }
            emit(json!({"id":prompt["id"],"result":result}));
            if mode != "notification-first" && mode != "compact" {
                emit(start);
            }
            emit(
                json!({"method":"turn/completed","params":{"threadId":"child","turn":{"id":"child-turn","status":"completed"}}}),
            );
            emit(
                json!({"method":"turn/completed","params":{"turn":{"id":"turn-1","status":"completed"}}}),
            );
            emit(
                json!({"method":"item/agentMessage/delta","params":{"threadId":"thread-1","turnId":turn,"delta":turn}}),
            );
            emit(
                json!({"method":"turn/completed","params":{"threadId":"thread-1","turn":{"id":turn,"status":"completed"}}}),
            );
        }
        if mode == "diagnostics" {
            let _ = input.next();
            return;
        }
        let finish: Value = serde_json::from_str(&input.next().unwrap().unwrap()).unwrap();
        assert_eq!(finish["method"], "test/finish");
    }

    #[tokio::test]
    async fn native_diagnostics_survive_owned_handshake_and_actor_reuse() {
        use crate::external_agents::{diagnostics::NativeDiagnostics, types::StreamFormat};
        let (_diagnostics, capture, records) =
            NativeDiagnostics::test_capture(StreamFormat::CodexAppServer);
        let control = capture.scope_spawn(async {
            let exe = std::env::current_exe().unwrap();
            let mut child = crate::external_agents::spawn::AgentChild::spawn(tokio::process::Command::new(&exe)
                .args(["--exact", "external_agents::session::codex_app_server::tests::turn_identity_protocol_peer", "--nocapture"])
                .env("KIVIO_TURN_IDENTITY_PEER", "diagnostics")
                .stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped())
                .no_console_window()).unwrap();
            let mut session = CodexAppServerSession {
                stdin: child.stdin.take().unwrap(),
                reader: protocol_peer_reader(child.stdout.take().unwrap()).await,
                stderr_tail: crate::external_agents::spawn::spawn_stderr_tail(child.stderr.take()),
                child, thread_id: "thread-1".into(), cwd: "/work".into(), cli_bin: exe,
                next_id: 1, emitted_tools: HashSet::new(), active_turn_id: None,
                seen_turn_ids: HashSet::new(), child_threads: CodexChildThreads::default(), approval_policy: json!("never"),
                sandbox_policy: json!({"type":"dangerFullAccess"}), plan_mode: false,
                thread_model: None, service_tier: None,
                workspace_write_policy: None, pending_sandbox: None, pending_service_tier: None,
                mcp_config: json!({}), developer_instructions: String::new(), pending_developer_instructions: None,
                pending_mentions: Vec::new(),
            };
            session.request("initialize", json!({"SECRET-key":"SECRET-handshake"})).await.unwrap();
            spawn_codex_session_actor(session)
        }).await;
        for generation in 1..=2 {
            let _observation = control.observe_generation(generation);
            let (events, mut output) = mpsc::channel(64);
            let (done, result) = oneshot::channel();
            control
                .send(SessionCommand::RunTurn {
                    delivery: TurnDelivery::default(),
                    cancelled: None,
                    prompt: "SECRET-prompt".into(),
                    model: None,
                    reasoning: None,
                    sandbox: None,
                    images: vec![],
                    extra_writable_roots: vec![],
                    events,
                    done,
                    approvals: None,
                })
                .await
                .unwrap();
            timeout(Duration::from_secs(5), result)
                .await
                .unwrap()
                .unwrap()
                .unwrap();
            let mut text = String::new();
            while let Ok(event) = output.try_recv() {
                if let UnifiedAgentEvent::TextDelta { delta } = event {
                    text.push_str(&delta);
                }
            }
            assert_eq!(text, format!("turn-{generation}"));
            assert!(!control.is_closed());
        }
        control.close().await.unwrap();
        let records: Vec<Value> = records
            .try_iter()
            .map(|(_, bytes)| {
                assert!(!String::from_utf8_lossy(&bytes).contains("SECRET"));
                serde_json::from_slice(&bytes).unwrap()
            })
            .collect();
        assert!(records
            .iter()
            .any(|v| v["method"] == "initialize" && v.get("observed_during_generation").is_none()));
        assert_eq!(
            records
                .iter()
                .filter_map(|v| v["connection"].as_str())
                .collect::<HashSet<_>>()
                .len(),
            1
        );
        for generation in 1..=2 {
            assert!(records
                .iter()
                .any(|v| v["method"] == "turn/start"
                    && v["observed_during_generation"] == generation));
            assert!(records.iter().any(|v| v["method"] == "turn/completed"
                && v["observed_during_generation"] == generation));
        }
    }

    #[tokio::test]
    async fn runtime_correlates_exact_replies_and_native_turns_and_marks_uncertain_delivery() {
        for mode in [
            "response-first",
            "notification-first",
            "compact",
            "drop",
            "rejected",
            "malformed",
        ] {
            let dir = tempfile::tempdir().unwrap();
            let receipt = dir.path().join("receipt");
            let exe = std::env::current_exe().unwrap();
            let mut child = crate::external_agents::spawn::AgentChild::spawn(tokio::process::Command::new(&exe)
                .args(["--exact", "external_agents::session::codex_app_server::tests::turn_identity_protocol_peer", "--nocapture"])
                .env("KIVIO_TURN_IDENTITY_PEER", mode).env("KIVIO_PROMPT_RECEIPT", &receipt)
                .stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped())
                .no_console_window().kill_on_drop(true)).unwrap();
            let mut session = CodexAppServerSession {
                stdin: child.stdin.take().unwrap(),
                reader: protocol_peer_reader(child.stdout.take().unwrap()).await,
                stderr_tail: crate::external_agents::spawn::spawn_stderr_tail(child.stderr.take()),
                child,
                thread_id: "thread-1".into(),
                cwd: "/work".into(),
                cli_bin: exe,
                next_id: 1,
                emitted_tools: HashSet::new(),
                active_turn_id: None,
                seen_turn_ids: HashSet::new(),
                child_threads: CodexChildThreads::default(),
                approval_policy: json!("never"),
                sandbox_policy: json!({"type":"dangerFullAccess"}),
                plan_mode: false,
                thread_model: None,
                service_tier: None,
                workspace_write_policy: None,
                pending_sandbox: None,
                pending_service_tier: None,
                mcp_config: json!({}),
                developer_instructions: String::new(),
                pending_developer_instructions: None,
                pending_mentions: Vec::new(),
            };
            session.request("initialize", json!({})).await.unwrap();
            let (events, mut output) = mpsc::channel(32);
            let (_control_tx, mut control) = mpsc::channel(8);
            for number in 1..=2 {
                let delivery = TurnDelivery::default();
                let result = timeout(
                    Duration::from_secs(5),
                    session.run_turn(
                        &delivery,
                        if mode == "compact" && number == 2 {
                            "/compact"
                        } else {
                            "test"
                        },
                        None,
                        None,
                        &[],
                        &[],
                        &events,
                        &mut control,
                        None,
                        None,
                    ),
                )
                .await
                .unwrap();
                assert!(delivery.possibly_sent());
                match mode {
                    "drop" => {
                        assert!(result.is_err());
                        assert_eq!(std::fs::read_to_string(&receipt).unwrap(), "prompt\n");
                        break;
                    }
                    "rejected" => {
                        assert_eq!(result.unwrap_err(), "own rejection");
                        break;
                    }
                    "malformed" => {
                        assert!(result.unwrap_err().contains("invalid Codex"));
                        break;
                    }
                    _ => assert!(result.is_ok(), "{mode}: {result:?}"),
                }
                let mut text = String::new();
                let mut notices = Vec::new();
                while let Ok(event) = output.try_recv() {
                    match event {
                        UnifiedAgentEvent::TextDelta { delta } => text.push_str(&delta),
                        UnifiedAgentEvent::StatusNote { text } => notices.push(text),
                        _ => {}
                    }
                }
                assert_eq!(text, format!("turn-{number}"), "{mode}");
                assert_eq!(
                    notices,
                    [
                        "peer configuration warning",
                        "peer deprecation warning",
                        "credits depleted"
                    ],
                    "{mode}"
                );
            }
            if !matches!(mode, "drop" | "rejected" | "malformed") {
                write_rpc_notification(&mut session.stdin, "test/finish", json!({}))
                    .await
                    .unwrap();
            }
            session.close().await;
        }
    }

    // A real pipe peer exercises serialization and the production run_turn path
    // without invoking a paid model or requiring an installed Codex binary.
    #[test]
    fn skill_slash_protocol_peer() {
        let Ok(mode) = std::env::var("KIVIO_SKILL_PROTOCOL_PEER") else {
            return;
        };
        use std::io::{BufRead, Write};
        println!("KIVIO_PEER_READY");
        std::io::stdout().flush().unwrap();
        let stdin = std::io::stdin();
        let mut lines = stdin.lock().lines();
        let list: Value = serde_json::from_str(&lines.next().unwrap().unwrap()).unwrap();
        assert_eq!(list["method"], "skills/list");
        assert_eq!(list["params"]["cwds"], json!(["/work"]));
        if mode == "late-approval" {
            println!(
                "{}",
                json!({"id":"late-child-approval", "method":"item/commandExecution/requestApproval", "params":{
                    "threadId":"child-thread", "turnId":"old-child-turn", "itemId":"child-command",
                    "command":"echo fixture", "availableDecisions":["accept", "acceptForSession", "decline"]
                }})
            );
            std::io::stdout().flush().unwrap();
            let approval: Value = serde_json::from_str(&lines.next().unwrap().unwrap()).unwrap();
            std::fs::write(
                std::env::var_os("KIVIO_SKILL_APPROVAL_RECEIPT").unwrap(),
                approval.to_string(),
            )
            .unwrap();
        }
        println!(
            "{}",
            json!({"id":list["id"], "result":{"data":[{"skills":[{
                "name":"wizard", "path":"/work/.agents/skills/wizard/SKILL.md", "enabled":matches!(mode.as_str(), "enabled" | "cancelled")
            }]}]}})
        );
        std::io::stdout().flush().unwrap();
        if mode == "enabled" {
            let turn: Value = serde_json::from_str(&lines.next().unwrap().unwrap()).unwrap();
            assert_eq!(turn["method"], "turn/start");
            assert_eq!(
                turn["params"]["input"],
                json!([
                    {"type":"text", "text":"$wizard 配置环境"},
                    {"type":"skill", "name":"wizard", "path":"/work/.agents/skills/wizard/SKILL.md"}
                ])
            );
            for notification in [
                json!({"method":"turn/started", "params":{"threadId":"thread-1", "turn":{"id":"turn-1"}}}),
                json!({"method":"item/agentMessage/delta", "params":{"threadId":"child-thread", "turnId":"child-turn", "delta":"child answer"}}),
                json!({"method":"turn/completed", "params":{"threadId":"child-thread", "turn":{"id":"child-turn", "status":"completed"}}}),
                json!({"method":"item/agentMessage/delta", "params":{"threadId":"thread-1", "turnId":"turn-1", "delta":"root answer"}}),
                json!({"method":"turn/completed", "params":{"threadId":"thread-1", "turn":{"id":"turn-1", "status":"completed"}}}),
            ] {
                println!("{notification}");
            }
            std::io::stdout().flush().unwrap();
        }
        let finish: Value = serde_json::from_str(&lines.next().unwrap().unwrap()).unwrap();
        assert_eq!(
            finish["method"], "test/finish",
            "unexpected turn sent after skill resolution"
        );
    }

    #[tokio::test]
    async fn skill_slash_runtime_resolves_before_dispatch_and_blocks_disabled_skills() {
        for mode in ["enabled", "disabled", "cancelled", "late-approval"] {
            let receipt_dir = tempfile::tempdir().unwrap();
            let approval_receipt = receipt_dir.path().join("approval.json");
            let exe = std::env::current_exe().unwrap();
            let mut child = crate::external_agents::spawn::AgentChild::spawn(tokio::process::Command::new(&exe)
                .args([
                    "--exact",
                    "external_agents::session::codex_app_server::tests::skill_slash_protocol_peer",
                    "--nocapture",
                ])
                .env("KIVIO_SKILL_PROTOCOL_PEER", mode)
                .env("KIVIO_SKILL_APPROVAL_RECEIPT", &approval_receipt)
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .no_console_window()
                .kill_on_drop(true))
                .unwrap();
            let mut session = CodexAppServerSession {
                stdin: child.stdin.take().unwrap(),
                reader: protocol_peer_reader(child.stdout.take().unwrap()).await,
                stderr_tail: crate::external_agents::spawn::spawn_stderr_tail(child.stderr.take()),
                child,
                thread_id: "thread-1".into(),
                cwd: "/work".into(),
                cli_bin: exe,
                next_id: 1,
                emitted_tools: HashSet::new(),
                active_turn_id: None,
                seen_turn_ids: HashSet::new(),
                child_threads: CodexChildThreads::default(),
                approval_policy: json!("on-request"),
                sandbox_policy: json!({"type": "dangerFullAccess"}),
                plan_mode: false,
                thread_model: None,
                service_tier: None,
                workspace_write_policy: None,
                pending_sandbox: None,
                pending_service_tier: None,
                mcp_config: json!({}),
                developer_instructions: String::new(),
                pending_developer_instructions: None,
                pending_mentions: Vec::new(),
            };
            let (events, mut event_rx) = mpsc::channel(32);
            let (_control_tx, mut control) = mpsc::channel(8);
            let cancellation = tokio_util::sync::CancellationToken::new();
            if mode == "cancelled" {
                cancellation.cancel();
            }
            let result = timeout(
                Duration::from_secs(5),
                session.run_turn(
                    &TurnDelivery::default(),
                    "/wizard配置环境",
                    None,
                    None,
                    &[],
                    &[],
                    &events,
                    &mut control,
                    None,
                    Some(&cancellation),
                ),
            )
            .await
            .expect("protocol exchange timed out");
            if mode == "enabled" {
                assert!(result.is_ok(), "{result:?}");
                let mut text = String::new();
                while let Ok(event) = event_rx.try_recv() {
                    if let UnifiedAgentEvent::TextDelta { delta } = event {
                        text.push_str(&delta);
                    }
                }
                assert_eq!(
                    text, "root answer",
                    "child events must not finish or pollute the root turn"
                );
            } else if mode == "cancelled" {
                assert_eq!(result.unwrap_err(), "cancelled");
            } else {
                assert!(result.unwrap_err().contains("无法明确加载"));
            }
            write_rpc_notification(&mut session.stdin, "test/finish", json!({}))
                .await
                .unwrap();
            let status = timeout(Duration::from_secs(5), session.child.wait())
                .await
                .unwrap()
                .unwrap();
            assert!(status.success(), "{}", session.stderr_tail.await.unwrap());
            if mode == "late-approval" {
                let approval: Value =
                    serde_json::from_slice(&std::fs::read(&approval_receipt).unwrap()).unwrap();
                assert_eq!(approval["id"], "late-child-approval");
                assert_eq!(approval["result"]["decision"], "decline", "skills/list must not auto-approve a late child request in on-request mode: {approval}");
            }
        }
    }

    #[test]
    fn codex_prompt_turns_keep_user_text_and_turn_ids() {
        let page = json!({"data": [
            {"id": "t1", "items": [
                {"type": "userMessage", "id": "i1", "content": [
                    {"type": "text", "text": "first"},
                    {"type": "image", "url": "x"}
                ]},
                {"type": "agentMessage", "id": "i2", "text": "ok"}
            ]},
            {"id": "compact", "items": [{"type": "contextCompaction", "id": "i3"}]},
            {"id": "t2", "items": [{"type": "userMessage", "id": "i4", "content": [{"type": "text", "text": "second"}]}]}
        ], "nextCursor": null});
        assert_eq!(
            codex_prompt_turns(&page),
            vec![
                ("t1".to_string(), "first".to_string()),
                ("t2".to_string(), "second".to_string())
            ]
        );
        assert!(codex_prompt_turns(&json!({})).is_empty());
    }

    #[test]
    fn production_codex_launcher_applies_definition_policy_to_a_renamed_wsl_binary() {
        let command = codex_cli_command(Path::new(r"\\wsl$\Ubuntu\usr\bin\company-codex-wrapper"));
        assert!(command
            .as_std()
            .get_envs()
            .any(|(key, value)| key == "CODEX_HOME" && value.is_some()));
    }

    #[test]
    fn completed_message_preserves_explicit_answer_classification() {
        for (phase, expected) in [
            (
                "final_answer",
                Some(crate::chat::types::ChatMessageSegmentPhase::Answer),
            ),
            (
                "partial_answer",
                Some(crate::chat::types::ChatMessageSegmentPhase::PartialAnswer),
            ),
            (
                "commentary",
                Some(crate::chat::types::ChatMessageSegmentPhase::ToolLoop),
            ),
            ("unknown", None),
        ] {
            let mut events = Vec::new();
            map_codex_notification(
                "item/completed",
                &json!({"item": {"type": "agentMessage", "id": "answer", "text": "Body", "phase": phase}}),
                &mut HashSet::new(),
                &mut Default::default(),
                &mut |event| events.push(event),
            );
            assert!(
                matches!(&events[0], UnifiedAgentEvent::TextItemCompleted { phase, .. } if *phase == expected)
            );
        }
    }

    #[test]
    fn async_questions_emit_one_nonblocking_card_only_on_completion() {
        let params = json!({"item": {"type": "agentMessage", "id": "msg-1",
        "text": "fallback", "questions": [
            {"title": "Choose a color", "options": ["Red", "Blue"]},
            {"title": "Anything else?", "options": null}
        ]}});
        let mut emitted = HashSet::new();
        let mut events = Vec::new();
        for method in ["item/started", "item/completed", "item/completed"] {
            assert_eq!(
                map_codex_notification(
                    method,
                    &params,
                    &mut emitted,
                    &mut Default::default(),
                    &mut |event| { events.push(event) }
                ),
                CodexMapResult::Continue
            );
            if method == "item/started" {
                assert!(events.is_empty());
            }
        }
        assert_eq!(events.len(), 3);
        let UnifiedAgentEvent::ToolUse { input, .. } = &events[1] else {
            panic!("card missing");
        };
        assert_eq!(input["askUser"]["async"], true);
        assert_eq!(
            input["askUser"]["questions"][0]["options"][1]["label"],
            "Blue"
        );
        assert_eq!(input["askUser"]["questions"][1]["options"], json!([]));
        assert!(matches!(
            &events[2],
            UnifiedAgentEvent::ToolResult {
                is_error: false,
                ..
            }
        ));
    }

    #[test]
    fn echoed_private_input_does_not_become_a_chat_tool_result_or_an_async_message() {
        let (events, _) = collect(
            "item/completed",
            &json!({"item":{
                "type":"dynamicToolCall", "id":"ask", "tool":"request_user_input",
                "arguments":{}, "contentItems":[{"type":"inputText","text":"sample-private-answer"}]
            }})
            .to_string(),
        );
        assert!(events.iter().any(|event| matches!(event, UnifiedAgentEvent::ToolResult {content, ..} if content.is_empty())));
        let (events, _) = collect("item/completed", &json!({"item":{
            "type":"agentMessage", "id":"async", "questions":[{"title":"Private code?", "isSecret":true}]
        }}).to_string());
        assert!(events.is_empty());
    }

    #[test]
    fn legacy_agent_messages_and_empty_questions_do_not_create_cards() {
        for questions in [Value::Null, json!([]), json!([{"title": " "}])] {
            let (events, _) = collect(
                "item/completed",
                &json!({"item": {
                    "type": "agentMessage", "id": "legacy", "questions": questions
                }})
                .to_string(),
            );
            assert!(events.is_empty());
        }
    }

    #[test]
    fn completed_agent_message_preserves_authoritative_text() {
        let (events, _) = collect(
            "item/completed",
            r#"{"item":{"type":"agentMessage","id":"m1","text":"最终答案"}}"#,
        );
        let values: Vec<Value> = events
            .iter()
            .map(|event| serde_json::to_value(event).unwrap())
            .collect();
        assert!(
            values
                .iter()
                .any(|event| event.get("text").and_then(Value::as_str) == Some("最终答案")),
            "{values:?}"
        );
    }

    #[test]
    fn interaction_protocol_peer() {
        let Ok(mode) = std::env::var("KIVIO_INTERACTION_PEER") else {
            return;
        };
        use std::io::{BufRead, Write};
        println!("KIVIO_PEER_READY");
        std::io::stdout().flush().unwrap();
        let mut lines = std::io::stdin().lock().lines();
        let turn: Value = serde_json::from_str(&lines.next().unwrap().unwrap()).unwrap();
        assert_eq!(turn["method"], "turn/start");
        println!(
            "{}",
            json!({"method":"turn/started", "params":{"threadId":"thread-1","turn":{"id":"turn-1"}}})
        );
        if mode == "reuse" {
            for round in 1..=2 {
                let ask = json!({"id":7,"method":"item/tool/requestUserInput","params":{
                    "threadId":"thread-1","turnId":"turn-1","itemId":"same-tool",
                    "questions":[{"id":"q","header":"Choice","question":"Continue?","options":[]}]}});
                println!("{ask}");
                println!("{ask}");
                std::io::stdout().flush().unwrap();
                let reply: Value = serde_json::from_str(&lines.next().unwrap().unwrap()).unwrap();
                assert_eq!(reply["id"], 7);
                assert_eq!(reply["result"]["round"], round);
            }
            println!(
                "{}",
                json!({"method":"turn/completed","params":{"threadId":"thread-1","turn":{"id":"turn-1","status":"completed"}}})
            );
            std::io::stdout().flush().unwrap();
            let finish: Value = serde_json::from_str(&lines.next().unwrap().unwrap()).unwrap();
            assert_eq!(finish["method"], "test/finish");
            return;
        }
        for id in ["ask-a", "ask-b"] {
            println!(
                "{}",
                json!({"id":id,"method":"item/tool/requestUserInput","params":{
                    "threadId":"thread-1","turnId":"turn-1","itemId":id,
                    "autoResolutionMs": if mode == "auto" { json!(20) } else { Value::Null },
                    "questions":[{"id":"q","header":"Choice","question":"Continue?","options":[]}]
                }})
            );
        }
        std::io::stdout().flush().unwrap();
        if mode == "resolved" {
            for id in ["ask-a", "ask-b"] {
                println!(
                    "{}",
                    json!({"method":"serverRequest/resolved","params":{"threadId":"thread-1","requestId":id}})
                );
            }
        } else {
            let mut ids = HashSet::new();
            for _ in 0..2 {
                let reply: Value = serde_json::from_str(&lines.next().unwrap().unwrap()).unwrap();
                assert!(reply.get("result").is_some(), "{reply}");
                ids.insert(reply["id"].as_str().unwrap().to_string());
                if mode == "auto" {
                    assert_eq!(reply["result"], json!({"answers":{}}));
                }
            }
            assert_eq!(ids.len(), 2);
        }
        println!(
            "{}",
            json!({"method":"turn/completed","params":{"threadId":"thread-1","turn":{"id":"turn-1","status":"completed"}}})
        );
        std::io::stdout().flush().unwrap();
        let finish: Value = serde_json::from_str(&lines.next().unwrap().unwrap()).unwrap();
        assert_eq!(
            finish["method"], "test/finish",
            "resolved requests must not receive late replies"
        );
    }

    #[tokio::test]
    async fn interactions_keep_reading_and_resolve_concurrent_or_expired_requests() {
        use crate::external_agents::session::live::ApprovalDecision;
        for mode in ["resolved", "decisions", "auto", "reuse"] {
            let exe = std::env::current_exe().unwrap();
            let mut child = crate::external_agents::spawn::AgentChild::spawn(tokio::process::Command::new(&exe)
                .args([
                    "--exact",
                    "external_agents::session::codex_app_server::tests::interaction_protocol_peer",
                    "--nocapture",
                ])
                .env("KIVIO_INTERACTION_PEER", mode)
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .kill_on_drop(true))
                .unwrap();
            let mut session = CodexAppServerSession {
                stdin: child.stdin.take().unwrap(),
                reader: protocol_peer_reader(child.stdout.take().unwrap()).await,
                stderr_tail: crate::external_agents::spawn::spawn_stderr_tail(child.stderr.take()),
                child,
                thread_id: "thread-1".into(),
                cwd: "/work".into(),
                cli_bin: exe,
                next_id: 1,
                emitted_tools: HashSet::new(),
                active_turn_id: None,
                seen_turn_ids: HashSet::new(),
                child_threads: CodexChildThreads::default(),
                approval_policy: json!("on-request"),
                sandbox_policy: json!({"type":"workspaceWrite"}),
                plan_mode: false,
                thread_model: None,
                service_tier: None,
                workspace_write_policy: None,
                pending_sandbox: None,
                pending_service_tier: None,
                mcp_config: json!({}),
                developer_instructions: String::new(),
                pending_developer_instructions: None,
                pending_mentions: Vec::new(),
            };
            let (events, mut event_rx) = mpsc::channel(32);
            let (_control_tx, mut control) = mpsc::channel(8);
            let (request_tx, mut request_rx) = mpsc::channel(8);
            let (decision_tx, decision_rx) = mpsc::channel(8);
            let mut bridge = ApprovalBridge {
                requests: request_tx,
                decisions: decision_rx,
            };
            let host = async {
                let first = request_rx.recv().await.unwrap();
                if mode == "reuse" {
                    let decide = |interaction_id, round| ApprovalDecision {
                        interaction_id,
                        approved: true,
                        updated_input: Some(json!({"round":round})),
                        set_permission_mode: None,
                        updated_permissions: None,
                        always: false,
                    };
                    let first_id = first.interaction_id;
                    decision_tx.send(decide(first_id.clone(), 1)).await.unwrap();
                    let second = request_rx.recv().await.unwrap();
                    assert_ne!(first_id, second.interaction_id);
                    decision_tx.send(decide(first_id, 999)).await.unwrap();
                    decision_tx
                        .send(decide(second.interaction_id, 2))
                        .await
                        .unwrap();
                    return;
                }
                let second = request_rx.recv().await.unwrap();
                if mode == "decisions" {
                    for ask in [second, first] {
                        decision_tx
                            .send(ApprovalDecision {
                                interaction_id: ask.interaction_id,
                                approved: true,
                                updated_input: Some(json!({"answers":{}})),
                                set_permission_mode: None,
                                updated_permissions: None,
                                always: false,
                            })
                            .await
                            .unwrap();
                    }
                }
            };
            let delivery = TurnDelivery::default();
            let (result, ()) = timeout(Duration::from_secs(2), async {
                tokio::join!(
                    session.run_turn(
                        &delivery,
                        "test",
                        None,
                        None,
                        &[],
                        &[],
                        &events,
                        &mut control,
                        Some(&mut bridge),
                        None,
                    ),
                    host
                )
            })
            .await
            .expect("request handling blocked stdout or the second concurrent ask");
            assert!(result.is_ok(), "{mode}: {result:?}");
            if mode == "resolved" || mode == "auto" {
                let mut resolved = 0;
                while let Ok(event) = event_rx.try_recv() {
                    if serde_json::to_value(event).unwrap()["type"] == "interaction_resolved" {
                        resolved += 1;
                    }
                }
                assert_eq!(resolved, 2, "host must withdraw each settled card");
            }
            write_rpc_notification(&mut session.stdin, "test/finish", json!({}))
                .await
                .unwrap();
            assert!(timeout(Duration::from_secs(2), session.child.wait())
                .await
                .unwrap()
                .unwrap()
                .success());
        }
    }

    fn collect(method: &str, raw: &str) -> (Vec<UnifiedAgentEvent>, CodexMapResult) {
        let params: Value = serde_json::from_str(raw).unwrap();
        let mut events = Vec::new();
        let mut tools = HashSet::new();
        let mapped = map_codex_notification(
            method,
            &params,
            &mut tools,
            &mut Default::default(),
            &mut |e| events.push(e),
        );
        (events, mapped)
    }

    /// Shape mirrors live `codex app-server` → `model/list` (2026-08 probe).
    #[test]
    fn model_catalog_protocol_peer() {
        let Ok(mode) = std::env::var("KIVIO_MODEL_CATALOG_PEER") else {
            return;
        };
        use std::io::{BufRead, Write};
        std::io::stderr()
            .write_all(&vec![b'x'; 512 * 1024])
            .unwrap();
        for line in std::io::stdin().lock().lines() {
            let request: Value = serde_json::from_str(&line.unwrap()).unwrap();
            let result = match request["method"].as_str().unwrap() {
                "initialize" => json!({}),
                "initialized" => continue,
                "model/list" if request["params"]["cursor"].is_null() => json!({
                    "data":[{"id":"catalog-row-1", "model":"model-first"}], "nextCursor":"page-2"
                }),
                "model/list" => {
                    assert_eq!(request["params"]["cursor"], "page-2");
                    json!({"data":[{"id":"catalog-row-2", "model":"model-default", "isDefault":true,
                        "supportedReasoningEfforts":[{"reasoningEffort":"high"}]}],
                        "nextCursor": if mode == "cycle" { json!("page-2") } else { Value::Null }})
                }
                other => panic!("unexpected method {other}"),
            };
            println!("{}", json!({"id":request["id"], "result":result}));
            std::io::stdout().flush().unwrap();
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn model_discovery_reads_all_pages_and_rejects_cursor_cycles() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("codex");
        let exe = std::env::current_exe().unwrap();
        let exe = exe.to_string_lossy().replace('\'', "'\\''");
        for mode in ["complete", "cycle"] {
            std::fs::write(&bin, format!("#!/bin/sh\nKIVIO_MODEL_CATALOG_PEER={mode} exec '{exe}' --exact external_agents::session::codex_app_server::tests::model_catalog_protocol_peer --nocapture | awk '/^\\{{/ {{ print; fflush(); }}'\n")).unwrap();
            std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o700)).unwrap();
            let probe = detect_codex_models(&bin, dir.path(), 5).await;
            if mode == "cycle" {
                assert!(probe.is_none(), "a looping cursor must fail discovery");
            } else {
                let probe = probe.expect("complete catalog");
                assert_eq!(
                    probe
                        .models
                        .iter()
                        .map(|m| m.id.as_str())
                        .collect::<Vec<_>>(),
                    vec!["default", "model-default", "model-first"]
                );
                assert_eq!(probe.reasoning_options[0].id, "high");
            }
        }
    }

    #[test]
    fn parse_model_list_result_matches_cc_gui_shape() {
        let result = json!({
            "data": [
                {
                    "id": "gpt-5.5",
                    "model": "gpt-5.5",
                    "displayName": "GPT-5.5",
                    "description": "Frontier model",
                    "hidden": false,
                    "isDefault": true,
                    "supportedReasoningEfforts": [
                        {"reasoningEffort": "low", "description": "Fast"},
                        {"reasoningEffort": "medium", "description": "Balanced"},
                        {"reasoningEffort": "high", "description": "Deep"},
                        {"reasoningEffort": "xhigh", "description": "Extra"}
                    ],
                    "defaultReasoningEffort": "medium"
                },
                {
                    "id": "gpt-5.4-mini",
                    "model": "gpt-5.4-mini",
                    "displayName": "GPT-5.4-Mini",
                    "hidden": false,
                    "isDefault": false,
                    "supportedReasoningEfforts": [
                        {"reasoningEffort": "low", "description": "Fast"},
                        {"reasoningEffort": "high", "description": "Deep"}
                    ],
                    "defaultReasoningEffort": "medium"
                },
                {
                    "id": "hidden-model",
                    "model": "hidden-model",
                    "displayName": "Hidden",
                    "hidden": true
                }
            ]
        });
        let probe = parse_codex_model_list_result(&result).unwrap();
        // Auto + two visible models; hidden dropped.
        assert_eq!(probe.models.len(), 3);
        assert_eq!(probe.models[0].id, "default");
        // isDefault model is first real entry.
        assert_eq!(probe.models[1].id, "gpt-5.5");
        assert_eq!(probe.models[1].label, "GPT-5.5");
        assert!(probe.models.iter().any(|m| m.id == "gpt-5.4-mini"));
        assert!(!probe.models.iter().any(|m| m.id == "hidden-model"));
        // per-model efforts
        let gpt55 = probe.reasoning_by_model.get("gpt-5.5").unwrap();
        assert_eq!(gpt55.len(), 4);
        assert!(gpt55.iter().any(|e| e.id == "xhigh"));
        assert_eq!(
            gpt55.iter().map(|e| e.label.as_str()).collect::<Vec<_>>(),
            vec!["Low", "Medium", "High", "Xhigh"]
        );
        assert!(gpt55.iter().all(|e| !e.label.contains('—')));
        let mini = probe.reasoning_by_model.get("gpt-5.4-mini").unwrap();
        assert_eq!(mini.len(), 2);
        // flat options come from the default model
        assert!(probe.reasoning_options.iter().any(|e| e.id == "medium"));
        assert!(probe.reasoning_options.iter().any(|e| e.id == "xhigh"));
    }

    #[test]
    fn parse_model_list_empty_or_all_hidden_is_none() {
        assert!(parse_codex_model_list_result(&json!({"data": []})).is_none());
        assert!(parse_codex_model_list_result(&json!({
            "data": [{"id": "x", "hidden": true}]
        }))
        .is_none());
    }

    #[test]
    fn merge_uses_live_model_list_and_falls_back_to_curated() {
        let known_id = "gpt-6.2-astra";
        let runtime = parse_codex_model_list_result(&json!({
            "data": [
                {"id": "live-model", "displayName": "Live"},
                {
                    "id": "live-default",
                    "displayName": "Live Default",
                    "isDefault": true,
                    "supportedReasoningEfforts": [
                        {"reasoningEffort": "low", "description": "Fast"},
                        {"reasoningEffort": "ultra", "description": "Deep"}
                    ]
                },
                {"id": known_id},
                {"id": "hidden-model", "hidden": true}
            ]
        }))
        .unwrap();

        let merged = merge_codex_model_catalog(runtime, Some("live-default"));
        let ids: Vec<&str> = merged.models.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(ids, vec!["default", "live-default", "live-model", known_id]);
        assert_eq!(
            merged.reasoning_by_model.get("live-default").unwrap().len(),
            2
        );
        assert_eq!(merged.reasoning_options.len(), 2);
        // Listed without efforts: curated ladder fills in when the id is known.
        let actual_efforts: Vec<_> = merged
            .reasoning_by_model
            .get(known_id)
            .unwrap()
            .iter()
            .map(|effort| effort.id.as_str())
            .collect();
        assert!(actual_efforts.contains(&"ultra"));
        assert!(!merged.reasoning_by_model.contains_key("live-model"));

        let fallback = codex_static_fallback_probe();
        assert_eq!(fallback.models[0].id, "default");
        let ids: Vec<_> = fallback.models[1..].iter().map(|m| m.id.as_str()).collect();
        assert_eq!(ids.first(), Some(&"gpt-6.2-astra"));
        assert!(ids.contains(&"gpt-6-luna"));
    }

    #[test]
    fn normalize_codex_effort_drops_legacy_and_keeps_valid() {
        assert_eq!(normalize_codex_effort(None), None);
        assert_eq!(normalize_codex_effort(Some("")), None);
        assert_eq!(normalize_codex_effort(Some("default")), None);
        assert_eq!(normalize_codex_effort(Some("none")), None);
        assert_eq!(normalize_codex_effort(Some("minimal")), None);
        assert_eq!(normalize_codex_effort(Some("off")), None);
        assert_eq!(normalize_codex_effort(Some("bogus")), None);
        assert_eq!(
            normalize_codex_effort(Some("high")).as_deref(),
            Some("high")
        );
        assert_eq!(
            normalize_codex_effort(Some("XHIGH")).as_deref(),
            Some("xhigh")
        );
        assert_eq!(
            normalize_codex_effort(Some("ultra")).as_deref(),
            Some("ultra")
        );
    }

    #[test]
    fn merge_injects_unknown_config_model_after_auto() {
        let runtime = parse_codex_model_list_result(&json!({
            "data": [{"id": "gpt-5.5", "displayName": "GPT-5.5", "isDefault": true}]
        }))
        .unwrap();
        let merged = merge_codex_model_catalog(runtime, Some("my-custom-proxy-model"));
        assert_eq!(merged.models[0].id, "default");
        assert_eq!(merged.models[1].id, "my-custom-proxy-model");
        assert!(merged.models[1].label.contains("config"));
        assert!(merged.models.iter().any(|m| m.id == "gpt-5.5"));
    }

    /// Real app-server policy transitions, with no model turns or user native sessions.
    #[cfg(unix)]
    #[tokio::test]
    #[ignore = "requires an installed Codex app-server; offline, no model requests"]
    async fn resumed_plan_enforces_read_only_then_restores_writable_policy() {
        use std::os::unix::fs::PermissionsExt;

        let bin = which_codex().expect("codex on PATH");
        let fixture = tempfile::tempdir().unwrap();
        let home = fixture.path().join("codex-home");
        let work = fixture.path().join("work");
        let extra = fixture.path().join("extra");
        for path in [&home, &work, &extra] {
            std::fs::create_dir(path).unwrap();
        }
        std::fs::write(
            home.join("config.toml"),
            format!(
                "sandbox_mode = \"workspace-write\"\n[sandbox_workspace_write]\nnetwork_access = true\nwritable_roots = [{}]\n",
                serde_json::to_string(&extra.to_string_lossy()).unwrap(),
            ),
        )
        .unwrap();
        let quote = |path: &Path| format!("'{}'", path.to_string_lossy().replace('\'', "'\\''"));
        let wrapper = fixture.path().join("codex");
        std::fs::write(
            &wrapper,
            format!(
                "#!/bin/sh\nexport CODEX_HOME={}\nexec {} \"$@\"\n",
                quote(&home),
                quote(&bin),
            ),
        )
        .unwrap();
        std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o700)).unwrap();
        let args = vec!["app-server".to_string()];
        let mut writable = CodexAppServerSession::connect(
            &wrapper,
            &args,
            &work,
            None,
            Some("workspace-write"),
            None,
            None,
        )
        .await
        .unwrap();
        let native_id = writable.thread_id().to_string();
        let original_policy = writable.sandbox_policy.clone();
        eprintln!("initial writable sandbox: {original_policy}");
        assert_eq!(original_policy["type"], "workspaceWrite");
        assert_eq!(original_policy["networkAccess"], true);
        assert!(original_policy["writableRoots"]
            .as_array()
            .unwrap()
            .contains(&json!(extra)));
        let native = writable
            .request(
                "thread/read",
                json!({
                    "threadId": native_id, "includeTurns": false
                }),
            )
            .await
            .unwrap();
        let rollout = native["thread"]["path"]
            .as_str()
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                home.join("sessions/2026/10/04")
                    .join(format!("rollout-2026-10-04T00-00-00-{native_id}.jsonl"))
            });
        writable
            .request("thread/unsubscribe", json!({"threadId": native_id}))
            .await
            .unwrap();
        writable.close().await;
        // Empty threads need not flush a rollout until their first model turn. Seed only
        // this isolated test home's metadata instead of paying for generation to persist it.
        if !rollout.exists() {
            std::fs::create_dir_all(rollout.parent().unwrap()).unwrap();
            std::fs::write(
                &rollout,
                format!(
                    "{}\n",
                    json!({
                        "timestamp": "2026-10-04T00:00:00.000Z",
                        "type": "session_meta",
                        "payload": {
                            "id": native_id, "timestamp": "2026-10-04T00:00:00.000Z",
                            "cwd": work, "originator": "kivio-offline-regression",
                            "cli_version": "0.158.0", "source": "cli", "model_provider": "openai"
                        }
                    })
                ),
            )
            .unwrap();
        }

        let mut plan = CodexAppServerSession::connect(
            &wrapper,
            &args,
            &work,
            None,
            Some(CODEX_PLAN_MODE),
            Some(&native_id),
            None,
        )
        .await
        .unwrap();
        assert_eq!(plan.thread_id(), native_id);
        // Ask the loaded server, not just the adapter's cached policy.
        let active = plan
            .request(
                "thread/resume",
                json!({"threadId": native_id, "excludeTurns": true}),
            )
            .await
            .unwrap();
        eprintln!("resumed plan sandbox: {}", active["sandbox"]);
        assert_eq!(active["sandbox"]["type"], "readOnly");
        let turn = build_codex_turn_params(
            &native_id,
            &plan.cwd,
            vec![],
            None,
            None,
            &[],
            &plan.approval_policy,
            &plan.sandbox_policy,
        );
        // Apply precisely the turn's policy through the offline settings API. Both APIs
        // update the same sticky thread policy, without starting an inference request.
        plan.request(
            "thread/settings/update",
            json!({
                "threadId": native_id, "sandboxPolicy": turn["sandboxPolicy"]
            }),
        )
        .await
        .unwrap();
        plan.request("thread/unsubscribe", json!({"threadId": native_id}))
            .await
            .unwrap();
        plan.close().await;

        for tier in ["workspace-write", "danger-full-access"] {
            let mut resumed = CodexAppServerSession::connect(
                &wrapper,
                &args,
                &work,
                None,
                Some(tier),
                Some(&native_id),
                None,
            )
            .await
            .unwrap();
            assert_eq!(resumed.thread_id(), native_id);
            let active = resumed
                .request(
                    "thread/resume",
                    json!({"threadId": native_id, "excludeTurns": true}),
                )
                .await
                .unwrap();
            eprintln!("resumed {tier} sandbox: {}", active["sandbox"]);
            if tier == "workspace-write" {
                assert_eq!(active["sandbox"], original_policy);
                assert_eq!(resumed.sandbox_policy, original_policy);
            } else {
                assert_eq!(active["sandbox"]["type"], "dangerFullAccess");
            }
            resumed
                .request("thread/unsubscribe", json!({"threadId": native_id}))
                .await
                .unwrap();
            resumed.close().await;
        }
    }

    /// Live cross-turn continuity: connect once, run two turns on the SAME process, and confirm
    /// turn 2 recalls a fact stated only in turn 1 — proving the codex thread persists between
    /// turns (Phase 2). Requires a logged-in `codex` CLI + network.
    #[tokio::test]
    #[ignore = "requires live codex login + network"]
    async fn persistent_session_remembers_across_turns() {
        use crate::external_agents::session::live::SessionCommand;
        use tokio::sync::{mpsc, oneshot};

        let bin = which_codex().expect("codex on PATH");
        let cwd = std::env::temp_dir();
        let session = CodexAppServerSession::connect(
            &bin,
            &["app-server".to_string()],
            &cwd,
            None,
            None,
            None,
            None,
        )
        .await
        .expect("connect codex app-server");
        let thread_id = session.thread_id().to_string();
        assert!(!thread_id.is_empty());
        let control = spawn_codex_session_actor(session);

        async fn one_turn(control: &mpsc::Sender<SessionCommand>, prompt: &str) -> String {
            let (etx, mut erx) = mpsc::channel::<UnifiedAgentEvent>(64);
            let (dtx, drx) = oneshot::channel();
            control
                .send(SessionCommand::RunTurn {
                    delivery: TurnDelivery::default(),
                    cancelled: None,
                    prompt: prompt.to_string(),
                    model: None,
                    reasoning: None,
                    sandbox: None,
                    images: vec![],
                    extra_writable_roots: vec![],
                    events: etx,
                    done: dtx,
                    approvals: None,
                })
                .await
                .unwrap();
            let mut text = String::new();
            // Drain events until the turn's `done` fires.
            let mut drx = drx;
            loop {
                tokio::select! {
                    biased;
                    r = &mut drx => { while let Ok(e) = erx.try_recv() { if let UnifiedAgentEvent::TextDelta { delta } | UnifiedAgentEvent::TextItemDelta { delta, .. } = e { text.push_str(&delta); } } r.unwrap().unwrap(); break; }
                    ev = erx.recv() => { if let Some(UnifiedAgentEvent::TextDelta { delta } | UnifiedAgentEvent::TextItemDelta { delta, .. }) = ev { text.push_str(&delta); } }
                }
            }
            text
        }

        let _t1 = one_turn(&control, "Remember this secret number: 42. Just reply OK.").await;
        let t2 = one_turn(
            &control,
            "What was the secret number I just gave you? Reply with only the digits.",
        )
        .await;
        eprintln!("turn2 reply: {t2:?}");
        assert!(
            t2.contains("42"),
            "turn 2 should recall 42 from turn 1, got: {t2:?}"
        );
        let _ = control.send(SessionCommand::Close).await;
    }

    fn which_codex() -> Option<std::path::PathBuf> {
        let out = std::process::Command::new("which")
            .arg("codex")
            .output()
            .ok()?;
        if !out.status.success() {
            return None;
        }
        let p = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if p.is_empty() {
            None
        } else {
            Some(std::path::PathBuf::from(p))
        }
    }

    #[tokio::test]
    #[ignore = "requires live codex CLI on PATH"]
    async fn live_detect_codex_commands() {
        let bin = which_codex().expect("codex on PATH");
        let cmds = detect_codex_commands(&bin, &std::env::temp_dir(), 12)
            .await
            .expect("codex commands");
        eprintln!("codex commands: {}", cmds.len());
        for c in cmds.iter().take(12) {
            eprintln!("  {}", c.slash);
        }
        assert!(cmds.iter().any(|c| c.name == "compact"));
        assert!(cmds.iter().all(|c| !is_codex_terminal_command(&c.name)));
    }

    #[test]
    fn agent_message_delta_emits_text() {
        let (events, ended) = collect(
            "item/agentMessage/delta",
            r#"{"delta":"hi","itemId":"i","threadId":"t","turnId":"u"}"#,
        );
        assert_eq!(ended, CodexMapResult::Continue);
        assert!(matches!(
            events.first(),
            Some(UnifiedAgentEvent::TextItemDelta { id, delta, .. }) if id == "i" && delta == "hi"
        ));
    }

    #[test]
    fn reasoning_and_plan_deltas_preserve_whitespace_through_completion() {
        for (method, kind, snapshot_key) in [
            ("item/reasoning/summaryTextDelta", "reasoning", "summary"),
            ("item/reasoning/textDelta", "reasoning", "content"),
            ("item/plan/delta", "plan", "text"),
        ] {
            let mut tools = HashSet::new();
            let mut state = CodexTurnState::default();
            let mut events = Vec::new();
            let mut sink = |event| events.push(event);
            for delta in ["I", " will", " check\n", "\n"] {
                map_codex_notification(
                    method,
                    &json!({"itemId":"i","delta":delta}),
                    &mut tools,
                    &mut state,
                    &mut sink,
                );
            }
            let text = "I will check\n\nDone\n";
            let mut item = json!({"id":"i","type":kind});
            item[snapshot_key] = if kind == "plan" {
                json!(text)
            } else {
                json!([text])
            };
            map_codex_notification(
                "item/completed",
                &json!({"item":item}),
                &mut tools,
                &mut state,
                &mut sink,
            );
            let deltas: Vec<_> = events
                .iter()
                .filter_map(|event| match event {
                    UnifiedAgentEvent::ThinkingDelta { delta }
                    | UnifiedAgentEvent::TextItemDelta { delta, .. } => Some(delta.as_str()),
                    _ => None,
                })
                .collect();
            if kind == "plan" {
                assert_eq!(deltas, ["I", " will", " check\n", "\n"]);
                assert!(events.iter().any(|event| matches!(event,
                    UnifiedAgentEvent::TextItemCompleted { text: completed, .. } if completed == text)));
            } else {
                assert_eq!(deltas, ["I", " will", " check\n", "\n", "Done\n"]);
            }
        }
    }

    #[test]
    fn reasoning_deltas_emit_thinking() {
        let (summary, _) = collect(
            "item/reasoning/summaryTextDelta",
            r#"{"delta":"plan","itemId":"i","summaryIndex":0,"threadId":"t","turnId":"u"}"#,
        );
        assert!(matches!(
            summary.first(),
            Some(UnifiedAgentEvent::ThinkingDelta { delta }) if delta == "plan"
        ));
        let (text, _) = collect(
            "item/reasoning/textDelta",
            r#"{"delta":"think","contentIndex":0,"itemId":"i","threadId":"t","turnId":"u"}"#,
        );
        assert!(matches!(
            text.first(),
            Some(UnifiedAgentEvent::ThinkingDelta { delta }) if delta == "think"
        ));
    }

    #[test]
    fn command_execution_emits_tool_use_and_result() {
        let started = r#"{"item":{"type":"commandExecution","id":"cmd-1","command":"ls","status":"inProgress"},"startedAtMs":0,"threadId":"t","turnId":"u"}"#;
        let completed = r#"{"item":{"type":"commandExecution","id":"cmd-1","command":"ls","aggregatedOutput":"ok\n","exitCode":0,"status":"completed"},"completedAtMs":1,"threadId":"t","turnId":"u"}"#;
        let started_val: Value = serde_json::from_str(started).unwrap();
        let completed_val: Value = serde_json::from_str(completed).unwrap();
        let mut events = Vec::new();
        let mut tools = HashSet::new();
        map_codex_notification(
            "item/started",
            &started_val,
            &mut tools,
            &mut Default::default(),
            &mut |e| events.push(e),
        );
        map_codex_notification(
            "item/completed",
            &completed_val,
            &mut tools,
            &mut Default::default(),
            &mut |e| events.push(e),
        );
        assert!(matches!(
            events.first(),
            Some(UnifiedAgentEvent::ToolUse { id, name, .. }) if id == "cmd-1" && name == "Bash"
        ));
        assert!(events.iter().any(|event| matches!(
            event,
            UnifiedAgentEvent::ToolResult { tool_use_id, content, is_error, .. }
                if tool_use_id == "cmd-1" && content.contains("ok") && !*is_error
        )));
    }

    #[test]
    fn command_output_remains_visible_when_completion_omits_aggregated_output() {
        let mut events = Vec::new();
        let mut tools = HashSet::new();
        let mut state = CodexTurnState::default();
        let frames = [
            (
                "item/started",
                json!({"item":{"type":"commandExecution","id":"cmd","command":"ls","status":"inProgress"}}),
            ),
            (
                "item/commandExecution/outputDelta",
                json!({"itemId":"cmd","delta":"streaming stdout"}),
            ),
            (
                "item/completed",
                json!({"item":{"type":"commandExecution","id":"cmd","command":"ls","status":"completed","exitCode":0}}),
            ),
        ];
        for (method, frame) in frames {
            map_codex_notification(method, &frame, &mut tools, &mut state, &mut |event| {
                events.push(event)
            });
        }
        assert!(matches!(
            events.as_slice(),
            [
                UnifiedAgentEvent::ToolUse { .. },
                UnifiedAgentEvent::ToolPartialOutput { output, .. },
                UnifiedAgentEvent::ToolResult { content, is_error: false, .. },
            ] if output == "streaming stdout" && content == output
        ));
    }

    #[test]
    fn web_search_preserves_distinct_patterns_when_results_are_missing() {
        let action = json!({
            "type": "search",
            "query": "openai status",
            "queries": ["openai status", " incidents this week ", "openai status", " "]
        });
        let started = json!({
            "item": {
                "type": "webSearch",
                "id": "ws-1",
                "query": "openai status",
                "action": null,
                "results": null
            }
        });
        let completed = json!({
            "item": {
                "type": "webSearch",
                "id": "ws-1",
                "query": "openai status",
                "action": action,
                "results": null
            }
        });
        let mut events = Vec::new();
        let mut tools = HashSet::new();
        map_codex_notification(
            "item/started",
            &started,
            &mut tools,
            &mut Default::default(),
            &mut |e| events.push(e),
        );
        map_codex_notification(
            "item/completed",
            &completed,
            &mut tools,
            &mut Default::default(),
            &mut |e| events.push(e),
        );
        let records: Vec<_> = events
            .iter()
            .map(|event| serde_json::to_value(event).unwrap())
            .collect();
        assert_eq!(records.len(), 3, "{records:?}");
        assert_eq!(records[0]["type"], "tool_use");
        assert_eq!(records[0]["name"], "web_search");
        assert_eq!(records[0]["input"]["queries"], json!(["openai status"]));
        assert_eq!(records[1]["type"], "tool_input_updated");
        assert_eq!(records[1]["tool_use_id"], "ws-1");
        assert_eq!(
            records[1]["input"]["queries"],
            json!(["openai status", "incidents this week"])
        );
        assert_eq!(records[2]["content"], "");
        assert_eq!(records[2]["is_error"], false);
    }

    #[test]
    fn token_usage_emits_usage() {
        let (events, _) = collect(
            "thread/tokenUsage/updated",
            r#"{"threadId":"t","turnId":"u","tokenUsage":{"last":{"cachedInputTokens":0,"inputTokens":5,"outputTokens":7,"reasoningOutputTokens":0,"totalTokens":12},"total":{"cachedInputTokens":0,"inputTokens":5,"outputTokens":7,"reasoningOutputTokens":0,"totalTokens":12}}}"#,
        );
        assert!(events
            .iter()
            .any(|event| matches!(event, UnifiedAgentEvent::Usage { .. })));
    }

    #[test]
    fn thread_name_updated_emits_session_title() {
        let (events, _) = collect(
            "thread/name/updated",
            r#"{"threadId":"t","threadName":"  Fix auth redirect  "}"#,
        );
        assert!(events.iter().any(|event| matches!(
            event,
            UnifiedAgentEvent::SessionTitle { title } if title == "Fix auth redirect"
        )));
    }

    fn only_usage(events: &[UnifiedAgentEvent]) -> crate::chat::model::ModelUsage {
        events
            .iter()
            .find_map(|e| match e {
                UnifiedAgentEvent::Usage { usage } => Some(usage.clone()),
                _ => None,
            })
            .expect("应产出 Usage 事件")
    }

    #[test]
    fn compact_item_keeps_the_context_recount_delivered_before_completion() {
        let item = json!({"item":{"type":"contextCompaction","id":"c"}});
        let summary_request = json!({"tokenUsage":{"last":{
            "totalTokens":32005,"inputTokens":32000,"outputTokens":5}}});
        for recount in [Some(3176u64), Some(0), None] {
            let mut frames = vec![
                ("item/started", item.clone()),
                ("thread/tokenUsage/updated", summary_request.clone()),
            ];
            if let Some(n) = recount {
                frames.push((
                    "thread/tokenUsage/updated",
                    json!({"tokenUsage":{"last":{
                    "totalTokens":n,"inputTokens":0,"outputTokens":0}}}),
                ));
            }
            frames.extend([
                ("item/completed", item.clone()),
                ("thread/compacted", json!({})),
            ]);
            let events = map_codex_frames(&frames);
            let boundaries: Vec<_> = events
                .iter()
                .filter_map(|event| match event {
                    UnifiedAgentEvent::CliCompacted { post_tokens, .. } => Some(*post_tokens),
                    _ => None,
                })
                .collect();
            assert_eq!(boundaries, vec![recount]);
        }
    }

    #[test]
    fn token_usage_prefers_last_snapshot_over_cumulative_total() {
        // 第三轮时 total 已累计到远高于本轮实际上下文占用的量级。用量条要的是 last。
        let (events, _) = collect(
            "thread/tokenUsage/updated",
            r#"{"threadId":"t","turnId":"u","tokenUsage":{
                 "last":{"cacheWriteInputTokens":0,"cachedInputTokens":40000,"inputTokens":41200,"outputTokens":300,"reasoningOutputTokens":250,"totalTokens":41500},
                 "total":{"cacheWriteInputTokens":0,"cachedInputTokens":180000,"inputTokens":189000,"outputTokens":2400,"reasoningOutputTokens":1800,"totalTokens":191400}}}"#,
        );
        let usage = only_usage(&events);
        assert_eq!(
            usage.input_tokens,
            Some(41_200),
            "取 last，不是 total(189000)"
        );
        assert_eq!(usage.output_tokens, Some(300));
        assert_eq!(usage.cached_input_tokens, Some(40_000));
        // codex 的 cachedInputTokens 是 inputTokens 的子集（实测对账见解析处注释）：
        // 41200 + 300 = 41500，不得把 40000 再加一遍变成 81500，也不得加 reasoning 的 250。
        assert_eq!(usage.total_tokens, Some(41_500));
    }

    /// 钉住 codex 的 cache 包含关系。这条直接复刻本机实测原文（codex-cli 0.145.0,
    /// 2026-07-26），任何人把 `cache_included_in_input` 改回 false 都会让它变红。
    #[test]
    fn token_usage_matches_live_codex_total_exactly() {
        let (events, _) = collect(
            "thread/tokenUsage/updated",
            r#"{"threadId":"t","turnId":"u","tokenUsage":{
                 "last":{"cacheWriteInputTokens":0,"cachedInputTokens":3456,"inputTokens":16865,"outputTokens":7,"reasoningOutputTokens":0,"totalTokens":16872},
                 "modelContextWindow":258400,
                 "total":{"cacheWriteInputTokens":0,"cachedInputTokens":3456,"inputTokens":16865,"outputTokens":7,"reasoningOutputTokens":0,"totalTokens":16872}}}"#,
        );
        let usage = only_usage(&events);
        // 必须与 codex 自报的 totalTokens 完全一致——这是「口径对了」的唯一硬判据。
        assert_eq!(usage.total_tokens, Some(16_872));
        assert_eq!(usage.cached_input_tokens, Some(3_456));
        // 分母也来自同一条 payload：codex 自报 258400，而静态表（`codex debug models`
        // 的 context_window）是 272000，偏高 5.3%。实报优先。
        assert_eq!(usage.context_window_tokens, Some(258_400));
    }

    #[test]
    fn token_usage_reports_window_even_before_any_token_is_spent() {
        // 一轮开头 token 还是 0，但窗口已知——此时也要把分母立起来，
        // 否则用量条会先吃一段静态表的近似值再跳变。
        let (events, _) = collect(
            "thread/tokenUsage/updated",
            r#"{"threadId":"t","turnId":"u","tokenUsage":{
                 "last":{"cachedInputTokens":0,"inputTokens":0,"outputTokens":0,"totalTokens":0},
                 "modelContextWindow":258400,
                 "total":{"cachedInputTokens":0,"inputTokens":0,"outputTokens":0,"totalTokens":0}}}"#,
        );
        let usage = only_usage(&events);
        assert_eq!(usage.context_window_tokens, Some(258_400));
    }

    #[test]
    fn token_usage_without_model_context_window_leaves_denominator_unset() {
        // 旧版 codex 不报 modelContextWindow：不得凭空造一个，交给 L9 的静态表兜。
        let (events, _) = collect(
            "thread/tokenUsage/updated",
            r#"{"threadId":"t","turnId":"u","tokenUsage":{
                 "last":{"cachedInputTokens":0,"inputTokens":16,"outputTokens":7,"totalTokens":23}}}"#,
        );
        let usage = only_usage(&events);
        assert_eq!(usage.context_window_tokens, None);
    }

    #[test]
    fn token_usage_bills_whole_turn_but_reports_last_request_as_context() {
        // 一轮两次请求（中间有工具往返），且 thread 在本轮前已累计 100K（resume 的历史）。
        let mut base = CodexTurnState::default();
        let mut tools = HashSet::new();
        let mut events = Vec::new();
        for raw in [
            r#"{"tokenUsage":{"last":{"cachedInputTokens":9000,"inputTokens":10000,"outputTokens":200},
                "total":{"cachedInputTokens":80000,"inputTokens":110000,"outputTokens":3200}}}"#,
            r#"{"tokenUsage":{"last":{"cachedInputTokens":10000,"inputTokens":10500,"outputTokens":300},
                "total":{"cachedInputTokens":90000,"inputTokens":120500,"outputTokens":3500}}}"#,
        ] {
            let params: Value = serde_json::from_str(raw).unwrap();
            map_codex_notification(
                "thread/tokenUsage/updated",
                &params,
                &mut tools,
                &mut base,
                &mut |e| events.push(e),
            );
        }
        let usage = match events.last() {
            Some(UnifiedAgentEvent::Usage { usage }) => usage.clone(),
            other => panic!("expected Usage, got {other:?}"),
        };
        // 计费 = 两次请求之和，不含本轮之前的 100K 历史。
        assert_eq!(usage.input_tokens, Some(20_500));
        assert_eq!(usage.cached_input_tokens, Some(19_000));
        assert_eq!(usage.output_tokens, Some(500));
        // 上下文占用 = 最后一次请求。
        assert_eq!(usage.context_tokens, Some(10_800));
    }

    #[test]
    fn token_usage_falls_back_to_total_when_last_absent() {
        let (events, _) = collect(
            "thread/tokenUsage/updated",
            r#"{"threadId":"t","turnId":"u","tokenUsage":{
                 "total":{"cachedInputTokens":11,"inputTokens":16,"outputTokens":7,"totalTokens":23}}}"#,
        );
        let usage = only_usage(&events);
        assert_eq!(usage.input_tokens, Some(16));
        assert_eq!(usage.cached_input_tokens, Some(11));
        assert_eq!(usage.total_tokens, Some(23));
    }

    #[test]
    fn token_usage_emits_when_only_cache_is_nonzero() {
        // 极端形态防御：只有 cache 字段非零（inputTokens 为 0）时仍要上报，不能静默丢弃。
        // 注意 codex 实测不会出现这种形态（cache ⊆ input），这里纯粹是解析层的健壮性。
        let (events, _) = collect(
            "thread/tokenUsage/updated",
            r#"{"threadId":"t","turnId":"u","tokenUsage":{
                 "last":{"cachedInputTokens":52000,"inputTokens":0,"outputTokens":0,"totalTokens":52000}}}"#,
        );
        let usage = only_usage(&events);
        assert_eq!(usage.cached_input_tokens, Some(52_000));
        assert_eq!(usage.context_tokens, Some(52_000));
    }

    #[test]
    fn turn_completed_ends_loop() {
        let (_, ended) = collect(
            "turn/completed",
            r#"{"threadId":"t","turn":{"id":"u","items":[],"status":"completed"}}"#,
        );
        assert_eq!(ended, CodexMapResult::TurnEnded);
        let (_, interrupted) = collect(
            "turn/completed",
            r#"{"turn":{"id":"turn-1","status":"interrupted"}}"#,
        );
        assert_eq!(interrupted, CodexMapResult::TurnFailed("cancelled".into()));
    }

    #[test]
    fn turn_failed_returns_err_without_error_event() {
        let (events, ended) = collect(
            "turn/completed",
            r#"{"threadId":"t","turn":{"id":"u","items":[],"status":"failed","error":{"message":"boom","codexErrorInfo":"UsageLimitExceeded"}}}"#,
        );
        assert_eq!(
            ended,
            CodexMapResult::TurnFailed("UsageLimitExceeded: boom".to_string())
        );
        assert!(!events
            .iter()
            .any(|event| matches!(event, UnifiedAgentEvent::Error { .. })));
    }

    #[test]
    fn reconnecting_error_stays_on_the_status_line() {
        let (events, ended) = collect(
            "error",
            r#"{"error":{"message":"Reconnecting... 7/50 (stream disconnected before completion)"}}"#,
        );
        assert_eq!(ended, CodexMapResult::Continue);
        assert!(matches!(
            events.first(),
            Some(UnifiedAgentEvent::StatusNote { text }) if text == "reconnect 7/50"
        ));
        assert!(!events
            .iter()
            .any(|event| matches!(event, UnifiedAgentEvent::Error { .. })));
    }

    #[test]
    fn realtime_error_reconnecting_is_also_progress() {
        let (events, ended) = collect(
            "thread/realtime/error",
            r#"{"threadId":"t","message":"Reconnecting... 12/50"}"#,
        );
        assert_eq!(ended, CodexMapResult::Continue);
        assert!(matches!(
            events.first(),
            Some(UnifiedAgentEvent::StatusNote { text }) if text == "reconnect 12/50"
        ));
    }

    #[test]
    fn stream_disconnect_mid_turn_does_not_end_the_turn() {
        let (events, ended) = collect(
            "error",
            r#"{"error":{"message":"stream disconnected","codexErrorInfo":"ResponseStreamDisconnected"}}"#,
        );
        assert_eq!(ended, CodexMapResult::Continue);
        assert!(matches!(
            events.first(),
            Some(UnifiedAgentEvent::StatusNote { text }) if text == "reconnect"
        ));
    }

    #[test]
    fn generic_mid_turn_error_waits_for_turn_completed() {
        let (events, ended) = collect("error", r#"{"error":{"message":"fatal"}}"#);
        assert_eq!(ended, CodexMapResult::Continue);
        assert!(matches!(
            events.first(),
            Some(UnifiedAgentEvent::StatusNote { text }) if text.contains("fatal")
        ));
        assert!(!events
            .iter()
            .any(|event| matches!(event, UnifiedAgentEvent::Error { .. })));
    }

    #[test]
    fn usage_limit_error_notification_still_fails_closed() {
        let (events, ended) = collect(
            "error",
            r#"{"error":{"message":"quota","codexErrorInfo":"UsageLimitExceeded"}}"#,
        );
        assert_eq!(
            ended,
            CodexMapResult::TurnFailed("UsageLimitExceeded: quota".to_string())
        );
        assert!(!events
            .iter()
            .any(|event| matches!(event, UnifiedAgentEvent::Error { .. })));
    }

    #[test]
    fn native_retry_flag_controls_progress_and_terminal_error() {
        let frames = [
            (
                "error",
                json!({
                    "error":{"message":"Reconnecting... 1/5","codexErrorInfo":"usageLimitExceeded"},
                    "willRetry":true
                }),
            ),
            (
                "error",
                json!({
                    "error":{"message":"API rejected the request","additionalDetails":"Invalid encrypted history","codexErrorInfo":"badRequest"},
                    "willRetry":false
                }),
            ),
            (
                "turn/completed",
                json!({"turn":{"id":"turn-1","status":"failed","error":null}}),
            ),
        ];
        let mut events = Vec::new();
        let mut tools = HashSet::new();
        let mut state = CodexTurnState::default();
        let actual: Vec<_> = frames
            .iter()
            .map(|(method, params)| {
                map_codex_notification(method, params, &mut tools, &mut state, &mut |event| {
                    events.push(event)
                })
            })
            .collect();
        assert_eq!(
            actual,
            vec![
                CodexMapResult::Continue,
                CodexMapResult::Continue,
                CodexMapResult::TurnFailed(
                    "badRequest: API rejected the request (Invalid encrypted history)".into()
                )
            ],
        );
        assert!(matches!(
            events.as_slice(),
            [UnifiedAgentEvent::StatusNote { text }] if text == "reconnect 1/5"
        ));
    }

    #[test]
    fn parse_reconnect_progress_reads_attempt_and_max() {
        assert_eq!(
            parse_reconnect_progress("Reconnecting... 7/50"),
            Some((7, 50))
        );
        assert_eq!(
            parse_reconnect_progress("Reconnecting... 1/5 (stream disconnected before completion)"),
            Some((1, 5))
        );
        assert_eq!(
            parse_reconnect_progress("正在重新连接 12/50"),
            Some((12, 50))
        );
        assert_eq!(parse_reconnect_progress("stream disconnected"), None);
    }

    fn event_variant(event: &UnifiedAgentEvent) -> &'static str {
        match event {
            UnifiedAgentEvent::StreamAttemptStarted => "StreamAttemptStarted",
            UnifiedAgentEvent::StreamAttemptDiscarded { .. } => "StreamAttemptDiscarded",
            UnifiedAgentEvent::TextDelta { .. } => "TextDelta",
            UnifiedAgentEvent::TextItemDelta { .. } => "TextItemDelta",
            UnifiedAgentEvent::TextItemCompleted { .. } => "TextItemCompleted",
            UnifiedAgentEvent::InteractionResolved { .. } => "InteractionResolved",
            UnifiedAgentEvent::QuestionResolved { .. } => "QuestionResolved",
            UnifiedAgentEvent::ThinkingDelta { .. } => "ThinkingDelta",
            UnifiedAgentEvent::ToolUse { .. } => "ToolUse",
            UnifiedAgentEvent::ToolInputUpdated { .. } => "ToolInputUpdated",
            UnifiedAgentEvent::ToolPartialOutput { .. } => "ToolPartialOutput",
            UnifiedAgentEvent::ToolResult { .. } => "ToolResult",
            UnifiedAgentEvent::Usage { .. } => "Usage",
            UnifiedAgentEvent::Error { .. } => "Error",
            UnifiedAgentEvent::Raw { .. } => "Raw",
            UnifiedAgentEvent::SlashCommands { .. } => "SlashCommands",
            UnifiedAgentEvent::CliCompacted { .. } => "CliCompacted",
            UnifiedAgentEvent::UserSteer { .. } => "UserSteer",
            UnifiedAgentEvent::UserFollowUp { .. } => "UserFollowUp",
            UnifiedAgentEvent::QueuedTextsRestored { .. } => "QueuedTextsRestored",
            UnifiedAgentEvent::StatusNote { .. } => "StatusNote",
            UnifiedAgentEvent::RetryStatus { .. } => "RetryStatus",
            UnifiedAgentEvent::BackgroundTask { .. } => "BackgroundTask",
            UnifiedAgentEvent::TodoWrite { .. } => "TodoWrite",
            UnifiedAgentEvent::SubagentProgress { .. } => "SubagentProgress",
            UnifiedAgentEvent::SessionTitle { .. } => "SessionTitle",
        }
    }

    /// 起一个真机 codex 常驻会话（生产路径：`connect` + `spawn_codex_session_actor`），
    /// 跑一轮并收齐事件。`None` = 本机没有可用的 codex，调用方 skip。
    ///
    /// 此前这两条真机测试驱动的是 `run_codex_app_server_session` —— 一个只被它们自己吊着命的
    /// 一次性驱动，即同一协议的第二份实现。改成驱动生产代码后那份实现被删掉了。
    async fn live_codex_turn(prompt: &str, wall_clock: Duration) -> Option<Vec<UnifiedAgentEvent>> {
        let bin = match crate::external_agents::spawn::resolve_binary(
            &crate::external_agents::providers::codex::CODEX_AGENT_DEF,
        )
        .await
        {
            Some(bin) => bin,
            None => {
                eprintln!("SKIP: 本机没有可用的 codex CLI");
                return None;
            }
        };
        let cwd = std::env::temp_dir();
        let session = match CodexAppServerSession::connect(
            &bin,
            &["app-server".to_string()],
            &cwd,
            None,
            None,
            None,
            None,
        )
        .await
        {
            Ok(session) => session,
            Err(err) => {
                eprintln!("SKIP: 连接失败（未登录 / 网络？）：{err}");
                return None;
            }
        };
        let control = spawn_codex_session_actor(session);
        let (events_tx, mut events_rx) = tokio::sync::mpsc::channel::<UnifiedAgentEvent>(256);
        let (done_tx, done_rx) = tokio::sync::oneshot::channel();
        control
            .send(SessionCommand::RunTurn {
                delivery: TurnDelivery::default(),
                cancelled: None,
                prompt: prompt.to_string(),
                model: None,
                reasoning: None,
                sandbox: None,
                images: Vec::new(),
                extra_writable_roots: Vec::new(),
                events: events_tx,
                done: done_tx,
                approvals: None,
            })
            .await
            .expect("actor alive");
        let collector = tokio::spawn(async move {
            let mut out = Vec::new();
            while let Some(event) = events_rx.recv().await {
                out.push(event);
            }
            out
        });
        match tokio::time::timeout(wall_clock, done_rx).await {
            Ok(Ok(Ok(()))) => eprintln!("turn: Ok"),
            Ok(Ok(Err(err))) => eprintln!("turn: Err({err})"),
            Ok(Err(_)) => eprintln!("turn: actor dropped the done channel"),
            Err(_) => panic!("codex app-server session HUNG past the {wall_clock:?} guard"),
        }
        Some(collector.await.expect("collector task"))
    }

    /// 真机验证「运行中立刻引导」：codex 的 `turn/steer` 往**在飞的**这一轮追加用户输入。
    ///
    /// 这条测的是三件只有真 app-server 能证明的事：
    ///   1. `expectedTurnId` 拿的是**服务端**给的 turn id（我们从通知的 `turnId` 抓），
    ///      用我们自己的 JSON-RPC 请求 id 会被判前置条件不符；
    ///   2. 受理回执要等 `turn/steer` 的**响应**，不是写完就算；
    ///   3. 被拒的 steer 回的是带 id 的 error，**不能**把整轮判死（读循环里那条
    ///      `pending_steers` 分支必须排在通用 error 分支之前）。
    #[tokio::test]
    #[ignore = "requires live codex login + network"]
    async fn codex_turn_steer_injects_into_the_running_turn() {
        let bin = match crate::external_agents::spawn::resolve_binary(
            &crate::external_agents::providers::codex::CODEX_AGENT_DEF,
        )
        .await
        {
            Some(bin) => bin,
            None => {
                eprintln!("SKIP: 本机没有可用的 codex CLI");
                return;
            }
        };
        let cwd = std::env::temp_dir();
        let session = match CodexAppServerSession::connect(
            &bin,
            &["app-server".to_string()],
            &cwd,
            None,
            None,
            None,
            None,
        )
        .await
        {
            Ok(session) => session,
            Err(err) => {
                eprintln!("SKIP: 连接失败（未登录 / 网络？）：{err}");
                return;
            }
        };
        let control = spawn_codex_session_actor(session);
        let (events_tx, mut events_rx) = tokio::sync::mpsc::channel::<UnifiedAgentEvent>(256);
        let (done_tx, done_rx) = tokio::sync::oneshot::channel();
        control
            .send(SessionCommand::RunTurn {
                delivery: TurnDelivery::default(),
                cancelled: None,
                // 让这一轮够长，好在它跑着的时候插话（数到 5 会连着出好几段 reasoning/text）。
                prompt: "Count slowly from 1 to 5, one number per line, then say COUNT_DONE."
                    .to_string(),
                model: None,
                reasoning: None,
                sandbox: None,
                images: Vec::new(),
                extra_writable_roots: Vec::new(),
                events: events_tx,
                done: done_tx,
                approvals: None,
            })
            .await
            .expect("actor alive");

        // 等到服务端真的开了这一轮（我们抓到 turnId）再插话。太早插 = 没有活跃 turn，
        // 按设计会回 false —— 那是正确行为，但测不到注入。
        let steer_control = control.clone();
        let steered = tokio::spawn(async move {
            for _ in 0..40 {
                tokio::time::sleep(Duration::from_millis(250)).await;
                let (accepted_tx, accepted_rx) = tokio::sync::oneshot::channel();
                if steer_control
                    .send(SessionCommand::Steer {
                        id: "steer-live-1".to_string(),
                        text: "Change of plan: stop counting and reply STEER_OK.".to_string(),
                        images: Vec::new(),
                        kind: crate::external_agents::session::live::MessageInjectionKind::Steer,
                        accepted: accepted_tx,
                    })
                    .await
                    .is_err()
                {
                    return false;
                }
                if accepted_rx.await.unwrap_or(false) {
                    return true;
                }
            }
            false
        });

        let collector = tokio::spawn(async move {
            let mut out = Vec::new();
            while let Some(event) = events_rx.recv().await {
                out.push(event);
            }
            out
        });
        match tokio::time::timeout(Duration::from_secs(180), done_rx).await {
            Ok(Ok(Ok(()))) => eprintln!("turn: Ok"),
            Ok(Ok(Err(err))) => eprintln!("turn: Err({err})"),
            Ok(Err(_)) => eprintln!("turn: actor dropped the done channel"),
            Err(_) => panic!("codex app-server session HUNG past the guard"),
        }
        let accepted = steered.await.expect("steer task");
        let captured = collector.await.expect("collector task");
        let seq: Vec<&str> = captured.iter().map(event_variant).collect();
        eprintln!("codex steer sequence: {seq:?}");
        for (i, ev) in captured.iter().enumerate() {
            eprintln!("[{i}] {ev:?}");
        }

        assert!(accepted, "turn/steer 未被受理（seq: {seq:?}）");
        let steer_event = captured.iter().any(|event| {
            matches!(event, UnifiedAgentEvent::UserSteer { id, text }
                if id == "steer-live-1" && text.contains("STEER_OK"))
        });
        assert!(
            steer_event,
            "受理了却没发 UserSteer 事件（时间线上就不会有插话卡）：{seq:?}"
        );
        // 被拒的 steer 不该赔掉整轮；受理的更不该。这一轮必须仍然正常产出内容。
        assert!(
            captured.iter().any(|e| matches!(
                e,
                UnifiedAgentEvent::TextDelta { .. }
                    | UnifiedAgentEvent::TextItemDelta { .. }
                    | UnifiedAgentEvent::TextItemCompleted { .. }
            )),
            "插话之后这一轮没有任何正文，疑似被 steer 的响应误判成致命错误：{seq:?}"
        );
    }

    #[tokio::test]
    #[ignore = "requires live codex login + network"]
    async fn codex_app_server_smoke() {
        let Some(captured) = live_codex_turn(
            "Reply with exactly the token SMOKE_OK and nothing else.",
            Duration::from_secs(90),
        )
        .await
        else {
            return;
        };
        eprintln!("=== codex app-server smoke: {} events ===", captured.len());
        for (i, ev) in captured.iter().enumerate() {
            eprintln!("[{i}] {ev:?}");
        }
        let seq: Vec<&str> = captured.iter().map(event_variant).collect();
        eprintln!("codex sequence: {seq:?}");

        let got_text = captured.iter().any(|e| {
            matches!(
                e,
                UnifiedAgentEvent::TextDelta { .. }
                    | UnifiedAgentEvent::TextItemDelta { .. }
                    | UnifiedAgentEvent::TextItemCompleted { .. }
            )
        });
        let got_error = captured
            .iter()
            .any(|e| matches!(e, UnifiedAgentEvent::Error { .. }));
        assert!(
            got_text || got_error,
            "expected at least one TextDelta or a clean Error, got: {seq:?}"
        );
    }

    /// Live proof that L4 reads the `last` snapshot, not the cumulative `total`.
    ///
    /// 单测只能证明「给定这样的 JSON 会取 last」；这条证明真实 codex 确实**发**了
    /// `last` 且它与 `total` 在多轮下会分叉。跑两轮同一 thread：
    /// `total` 单调累加，`last` 只反映最近一次请求 —— 若 Kivio 读回 total，
    /// 第二轮的用量会包含第一轮，进度条持续虚高。
    #[tokio::test]
    #[ignore = "requires live codex login + network"]
    async fn codex_usage_uses_last_snapshot_not_cumulative_total() {
        let Some(captured) = live_codex_turn(
            "Reply with exactly the token USAGE_OK and nothing else.",
            Duration::from_secs(120),
        )
        .await
        else {
            return;
        };
        let usages: Vec<crate::chat::model::ModelUsage> = captured
            .into_iter()
            .filter_map(|e| match e {
                UnifiedAgentEvent::Usage { usage } => Some(usage),
                _ => None,
            })
            .collect();
        for u in &usages {
            eprintln!(
                "codex usage: input={:?} output={:?} cache_read={:?} total={:?} window={:?}",
                u.input_tokens,
                u.output_tokens,
                u.cached_input_tokens,
                u.total_tokens,
                u.context_window_tokens
            );
        }
        assert!(
            !usages.is_empty(),
            "codex reported no usage — thread/tokenUsage/updated parsing regressed"
        );

        // **口径硬判据**：codex 的 `cachedInputTokens` 是 `inputTokens` 的子集
        // （实测 16865 + 7 = 16872 = 其自报的 totalTokens），所以 Kivio 算出的
        // total 必须恰好等于 input + output。把 cache 再加一遍会让这条变红——
        // 那正是曾经真实发生过的 bug（20328 vs 16872，虚高 20%）。
        for u in &usages {
            let input = u.input_tokens.unwrap_or(0);
            let output = u.output_tokens.unwrap_or(0);
            let cache = u.cached_input_tokens.unwrap_or(0);
            assert_eq!(
                u.total_tokens,
                Some(input + output),
                "codex total must equal input+output (cache is a subset of input): {u:?}"
            );
            assert!(
                cache <= input,
                "cachedInputTokens should never exceed inputTokens: {u:?}"
            );
        }

        // `last` 是快照不是累计：多条上报时最后一条不应等于各条之和（读回 total 时会）。
        if usages.len() > 1 {
            let sum: u64 = usages.iter().filter_map(|u| u.input_tokens).sum();
            let last = usages.last().and_then(|u| u.input_tokens).unwrap_or(0);
            eprintln!(
                "codex usage reports={} sum_input={sum} last_input={last}",
                usages.len()
            );
            assert!(
                last < sum,
                "last snapshot must be strictly below the sum of all reports (else it is cumulative)"
            );
        }
    }

    #[test]
    fn build_codex_turn_params_applies_model_and_effort_per_turn() {
        let params = build_codex_turn_params(
            "thread-1",
            "/work",
            vec![json!({ "type": "text", "text": "hi" })],
            Some("gpt-5.3-codex"),
            Some("high"),
            &[],
            &json!("on-request"),
            &json!({"type": "workspaceWrite", "networkAccess": true}),
        );
        assert_eq!(params["threadId"], json!("thread-1"));
        assert_eq!(params["model"], json!("gpt-5.3-codex"));
        assert_eq!(params["effort"], json!("high"));
        assert_eq!(params["approvalPolicy"], json!("on-request"));
        assert_eq!(params["summary"], json!("detailed"));
    }

    #[test]
    fn codex_skill_slash_sends_explicit_input_with_the_discovered_path() {
        let catalog = json!({"data": [{"skills": [
            {"name": "wizard", "path": "/work/.agents/skills/wizard/SKILL.md", "enabled": true}
        ]}]});
        let input = codex_skill_input("/wizard 帮我配置环境", &catalog).unwrap();
        let params = build_codex_turn_params(
            "thread-1",
            "/work",
            input,
            None,
            None,
            &[],
            &json!("on-request"),
            &json!({"type": "workspaceWrite", "networkAccess": true}),
        );
        assert_eq!(
            params["input"],
            json!([
                {"type": "text", "text": "$wizard 帮我配置环境"},
                {"type": "skill", "name": "wizard", "path": "/work/.agents/skills/wizard/SKILL.md"}
            ])
        );
    }

    #[test]
    fn codex_skill_slash_fails_closed_for_missing_disabled_or_ambiguous_skills() {
        for skills in [
            json!([]),
            json!([{"name":"wizard", "path":"/skill/SKILL.md", "enabled":false}]),
            json!([{"name":"wizard", "enabled":true}]),
            json!([
                {"name":"wizard", "path":"/a/SKILL.md", "enabled":true},
                {"name":"wizard", "path":"/b/SKILL.md", "enabled":true}
            ]),
        ] {
            assert!(
                codex_skill_input("/wizard task", &json!({"data":[{"skills":skills}]})).is_err()
            );
        }
    }

    #[test]
    fn codex_terminal_commands_are_not_treated_as_skills() {
        for prompt in ["/MODEL", "/diff", "/new"] {
            assert!(codex_terminal_command(prompt).is_some(), "{prompt}");
            assert_eq!(codex_skill_command(prompt), None, "{prompt}");
        }
        for prompt in [
            "/compact",
            "/goal finish",
            "/wizard",
            "`/goal`",
            "/goal/file",
        ] {
            assert_eq!(codex_terminal_command(prompt), None, "{prompt}");
        }
    }

    #[test]
    fn codex_skill_slash_keeps_ordinary_prompts_and_builtins_as_text() {
        for prompt in [
            "normal task",
            "/compact",
            "/goal objective",
            "`/wizard`",
            "/wizard/file",
            "https://host/wizard",
        ] {
            assert_eq!(
                codex_skill_input(prompt, &json!({})).unwrap(),
                vec![json!({"type":"text", "text":prompt})]
            );
        }
    }

    #[test]
    fn build_codex_thread_params_sends_workspace_roots() {
        let (method, params) = build_codex_thread_params(
            "/work",
            "workspace-write",
            &json!("on-request"),
            Some("gpt-5.6-sol"),
            None,
            Some(("http://127.0.0.1:1234/mcp", "Bearer secret")),
        );
        assert_eq!(method, "thread/start");
        assert_eq!(params["cwd"], json!("/work"));
        assert_eq!(params["sandbox"], json!("workspace-write"));
        assert_eq!(params["approvalPolicy"], json!("on-request"));
        assert_eq!(params["model"], json!("gpt-5.6-sol"));
        assert_eq!(params["runtimeWorkspaceRoots"], json!(["/work"]));
        assert!(params.get("threadId").is_none());
        assert_eq!(params["config"]["tools.update_plan.enabled"], json!(true));
        assert_eq!(
            params["config"]["mcp_servers.Kivio-server"],
            json!({
                "enabled": true,
                "url": "http://127.0.0.1:1234/mcp",
                "http_headers": {"Authorization": "Bearer secret"},
                "default_tools_approval_mode": "approve",
                "tool_timeout_sec": 630
            })
        );
    }

    #[test]
    fn build_codex_thread_params_attaches_developer_instructions_on_start_and_resume() {
        let (start_method, start_params) = build_codex_thread_params_with_instructions(
            "/work",
            "workspace-write",
            &json!("on-request"),
            Some("gpt-5.6-sol"),
            None,
            None,
            Some("  kivio standing rules  "),
        );
        assert_eq!(start_method, "thread/start");
        assert_eq!(
            start_params["developerInstructions"],
            json!("kivio standing rules")
        );

        let (resume_method, resume_params) = build_codex_thread_params_with_instructions(
            "/work",
            "workspace-write",
            &json!("on-request"),
            Some("gpt-5.6-sol"),
            Some("thr_1"),
            None,
            Some("updated standing rules"),
        );
        assert_eq!(resume_method, "thread/resume");
        assert_eq!(
            resume_params["developerInstructions"],
            json!("updated standing rules")
        );

        let (_, blank_params) = build_codex_thread_params_with_instructions(
            "/work",
            "workspace-write",
            &json!("on-request"),
            None,
            Some("thr_1"),
            None,
            Some("   "),
        );
        assert!(blank_params.get("developerInstructions").is_none());
    }

    #[test]
    fn build_codex_thread_params_resume_applies_selected_runtime_options() {
        let (method, params) = build_codex_thread_params(
            "/work",
            "workspace-write",
            &json!("on-request"),
            Some("gpt-5.6-sol"),
            Some("thr_1"),
            Some(("http://127.0.0.1:1234/mcp", "Bearer secret")),
        );
        assert_eq!(method, "thread/resume");
        assert_eq!(
            params["config"]["mcp_servers.Kivio-server"],
            json!({
                "enabled": true,
                "url": "http://127.0.0.1:1234/mcp",
                "http_headers": {"Authorization": "Bearer secret"},
                "default_tools_approval_mode": "approve",
                "tool_timeout_sec": 630
            })
        );
        assert_eq!(
            params,
            json!({
                "threadId": "thr_1",
                "excludeTurns": true,
                "cwd": "/work",
                "sandbox": "workspace-write",
                "model": "gpt-5.6-sol",
                "approvalPolicy": "on-request",
                "config": codex_thread_config(Some(("http://127.0.0.1:1234/mcp", "Bearer secret")))
            })
        );
    }

    #[test]
    fn codex_thread_config_omits_chat_server_without_credential() {
        assert!(codex_thread_config(None)
            .get("mcp_servers.Kivio-server")
            .is_none());
    }

    #[test]
    fn initialize_opts_into_experimental_api() {
        let params = codex_initialize_params();
        assert_eq!(params["capabilities"]["experimentalApi"], json!(true));
        assert_eq!(params["clientInfo"]["name"], json!("kivio"));
    }

    #[test]
    fn approval_response_shapes() {
        let empty = json!({});
        // A clicked 「允许」 answers once; only host auto-approval uses the session grant.
        assert_eq!(
            approval_response("item/commandExecution/requestApproval", &empty, false),
            Some(json!({ "decision": "accept" }))
        );
        assert_eq!(
            approval_response("item/fileChange/requestApproval", &empty, true),
            Some(json!({ "decision": "acceptForSession" }))
        );
        assert_eq!(
            approval_response("execCommandApproval", &empty, false),
            Some(json!({ "decision": "approved" }))
        );
        assert_eq!(
            approval_response("applyPatchApproval", &empty, true),
            Some(json!({ "decision": "approved_for_session" }))
        );
        assert_eq!(
            approval_response(
                "item/permissions/requestApproval",
                &json!({ "permissions": { "network": { "enabled": true } } }),
                true,
            ),
            Some(json!({
                "permissions": { "network": { "enabled": true } },
                "scope": "session"
            }))
        );
        assert_eq!(
            approval_response(
                "item/permissions/requestApproval",
                &json!({ "permissions": { "network": true } }),
                false,
            ),
            Some(json!({
                "permissions": { "network": { "enabled": true } },
                "scope": "turn"
            }))
        );
        assert!(approval_response("item/started", &empty, true).is_none());
        assert!(approval_response("item/tool/requestUserInput", &empty, true).is_none());
        assert_eq!(
            approval_deny_response("item/commandExecution/requestApproval", false),
            Some(json!({ "decision": "decline" }))
        );
        assert_eq!(
            approval_deny_response("item/commandExecution/requestApproval", true),
            Some(json!({ "decision": "cancel" }))
        );
        assert_eq!(
            approval_deny_response("item/permissions/requestApproval", false),
            Some(json!({ "permissions": {}, "scope": "turn" }))
        );
        assert_eq!(
            approval_response("mcpServer/elicitation/request", &empty, true),
            Some(json!({ "action": "cancel", "content": null }))
        );
        assert_eq!(
            approval_response("openai/elicitation/create", &empty, true),
            Some(json!({ "action": "cancel", "content": null }))
        );
        assert_eq!(
            approval_deny_response("openai/elicitation", false),
            Some(json!({ "action": "cancel", "content": null }))
        );
        assert_eq!(
            unknown_server_request_result(),
            json!({ "decision": "decline" })
        );
    }

    #[test]
    fn user_decision_maps_allow_once_and_always_to_codex_scopes() {
        use crate::external_agents::session::live::ApprovalDecision;
        let decide = |approved, always| ApprovalDecision {
            interaction_id: "1".into(),
            approved,
            updated_input: None,
            set_permission_mode: None,
            updated_permissions: None,
            always,
        };
        let command = "item/commandExecution/requestApproval";
        let offered = json!({ "availableDecisions": ["accept", "acceptForSession", "cancel"] });
        let reply = |decision: Option<&ApprovalDecision>| {
            codex_tool_approval_result(command, &offered, decision)
        };
        assert_eq!(
            reply(Some(&decide(true, false))),
            Some(json!({ "decision": "accept" }))
        );
        assert_eq!(
            reply(Some(&decide(true, true))),
            Some(json!({ "decision": "acceptForSession" }))
        );
        assert_eq!(
            reply(Some(&decide(false, true))),
            Some(json!({ "decision": "decline" }))
        );
        assert_eq!(reply(None), Some(json!({ "decision": "decline" })));
        assert_eq!(
            codex_tool_approval_result(
                "item/permissions/requestApproval",
                &json!({ "permissions": { "network": true } }),
                Some(&decide(true, true)),
            ),
            Some(json!({ "permissions": { "network": { "enabled": true } }, "scope": "session" }))
        );
    }

    #[test]
    fn write_stdin_approval_is_its_own_tool_and_honors_available_decisions() {
        let params = json!({
            "kind": "writeStdin",
            "command": "write_stdin --session-id 3 y",
            "availableDecisions": ["accept", "cancel"]
        });
        let ask =
            approval_ask_from_params("item/commandExecution/requestApproval", &json!(7), &params);
        assert_eq!(ask.tool_name, "write_stdin");
        for for_session in [false, true] {
            assert_eq!(
                approval_response(
                    "item/commandExecution/requestApproval",
                    &params,
                    for_session
                ),
                Some(json!({ "decision": "accept" }))
            );
        }
        let command = json!({ "command": "ls", "availableDecisions": ["accept", "acceptForSession", "cancel"] });
        assert_eq!(
            approval_ask_from_params("item/commandExecution/requestApproval", &json!(8), &command)
                .tool_name,
            "Bash"
        );
        assert_eq!(
            approval_response("item/commandExecution/requestApproval", &command, true),
            Some(json!({ "decision": "acceptForSession" }))
        );
        assert_eq!(
            approval_response("item/commandExecution/requestApproval", &command, false),
            Some(json!({ "decision": "accept" }))
        );
        // A server that only offers the session form must still be answered, not stalled.
        assert_eq!(
            approval_response(
                "item/commandExecution/requestApproval",
                &json!({ "availableDecisions": ["acceptForSession", "cancel"] }),
                false,
            ),
            Some(json!({ "decision": "acceptForSession" }))
        );
    }

    #[test]
    fn reached_rate_limit_names_the_reset_time() {
        let later = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs()
            + 3 * 3600
            + 600;
        let mut events = Vec::new();
        map_codex_notification(
            "account/rateLimits/updated",
            &json!({"rateLimits": {
                "rateLimitReachedType": "rate_limit_reached",
                "primary": {"usedPercent": 40, "resetsAt": 1},
                "secondary": {"usedPercent": 100, "resetsAt": later}
            }}),
            &mut HashSet::new(),
            &mut Default::default(),
            &mut |e| events.push(e),
        );
        match events.as_slice() {
            [UnifiedAgentEvent::StatusNote { text }] => {
                assert!(
                    text.starts_with("usage limit reached · resets in 3h"),
                    "{text}"
                )
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(
            codex_rate_limit_reached_note(&json!({"rateLimits": {"primary": {"usedPercent": 99}}})),
            None
        );
    }

    #[test]
    fn collaboration_mode_explicitly_leaves_plan() {
        assert_eq!(
            codex_collaboration_mode(true, Some("gpt-6-astra"), Some("high")),
            Some(json!({"mode": "plan", "settings": {
                "model": "gpt-6-astra", "reasoning_effort": "high", "developer_instructions": null
            }}))
        );
        // 不在计划档也显式发 default，免得线程上的计划模式粘着不退。
        assert_eq!(
            codex_collaboration_mode(false, Some("gpt-6-astra"), None).unwrap()["mode"],
            "default"
        );
        assert_eq!(codex_collaboration_mode(true, None, None), None);
    }

    #[test]
    fn review_result_and_config_warnings_are_surfaced() {
        let mut events = Vec::new();
        let mut seen = HashSet::new();
        map_codex_notification(
            "item/completed",
            &json!({"item": {"type": "exitedReviewMode", "id": "r1", "review": "No issues found."}}),
            &mut seen,
            &mut Default::default(),
            &mut |e| events.push(e),
        );
        map_codex_notification(
            "configWarning",
            &json!({"summary": "Unknown key `foo`", "path": "/h/.codex/config.toml"}),
            &mut seen,
            &mut Default::default(),
            &mut |e| events.push(e),
        );
        match events.as_slice() {
            [UnifiedAgentEvent::TextDelta { delta }, UnifiedAgentEvent::StatusNote { text }] => {
                assert!(delta.contains("No issues found."));
                assert_eq!(text, "Unknown key `foo` · /h/.codex/config.toml");
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn proposed_plan_streams_then_reconciles_the_completed_item() {
        let mut events = Vec::new();
        let mut seen = HashSet::new();
        let mut state = CodexTurnState::default();
        for (method, params) in [
            ("item/plan/delta", json!({"itemId":"p1","delta":"# Plan"})),
            (
                "item/completed",
                json!({"item":{"type":"plan","id":"p1","text":"# Plan\n1. Do it"}}),
            ),
            (
                "item/completed",
                json!({"item":{"type":"plan","id":"p1","text":"# Plan\n1. Do it"}}),
            ),
        ] {
            map_codex_notification(method, &params, &mut seen, &mut state, &mut |e| {
                events.push(e)
            });
        }
        assert!(
            matches!(events.as_slice(), [
            UnifiedAgentEvent::TextItemDelta { id: streamed_id, delta, .. },
            UnifiedAgentEvent::TextItemCompleted { id, text, phase: Some(crate::chat::ChatMessageSegmentPhase::Answer) },
        ] if id == streamed_id && delta == "# Plan" && text == "# Plan\n1. Do it"),
            "{events:?}"
        );
    }

    #[test]
    fn turn_interrupt_carries_required_turn_id() {
        assert_eq!(
            turn_interrupt_params("th_1", Some("turn_7")),
            json!({ "threadId": "th_1", "turnId": "turn_7" })
        );
        assert_eq!(
            turn_interrupt_params("th_1", None),
            json!({ "threadId": "th_1" })
        );
    }

    #[test]
    fn workspace_write_asks_and_full_access_does_not() {
        assert_eq!(
            codex_approval_policy(None)["granular"]["mcp_elicitations"],
            true
        );
        assert_eq!(codex_approval_policy(Some("workspace-write")), "on-request");
        assert_eq!(codex_approval_policy(Some("read-only")), "on-request");
        assert_eq!(
            codex_approval_policy(Some("danger-full-access"))["granular"]["sandbox_approval"],
            false
        );
    }

    #[test]
    fn default_is_full_and_unknown_values_keep_workspace_scope() {
        assert_eq!(normalize_codex_sandbox(None), "danger-full-access");
        assert_eq!(normalize_codex_sandbox(Some("")), "danger-full-access");
        assert_eq!(normalize_codex_sandbox(Some("default")), "workspace-write");
        assert_eq!(
            normalize_codex_sandbox(Some("workspace-write")),
            "workspace-write"
        );
        assert_eq!(normalize_codex_sandbox(Some("read-only")), "read-only");
        assert_eq!(
            normalize_codex_sandbox(Some("danger-full-access")),
            "danger-full-access"
        );
    }

    #[test]
    fn command_approval_ask_uses_bash_command_for_the_card() {
        let ask = approval_ask_from_params(
            "item/commandExecution/requestApproval",
            &json!(7),
            &json!({
                "itemId": "item-1",
                "command": "curl https://example.com",
                "cwd": "/work",
                "reason": "network"
            }),
        );
        assert_eq!(ask.tool_name, "Bash");
        assert_eq!(ask.tool_call_id, "item-1");
        assert_eq!(ask.input["command"], json!("curl https://example.com"));
        assert_eq!(ask.input["cwd"], json!("/work"));
        assert!(!ask.requires_user_interaction);
    }

    #[test]
    fn command_approval_ask_prefers_approval_id_when_present() {
        let ask = approval_ask_from_params(
            "item/commandExecution/requestApproval",
            &json!(8),
            &json!({
                "itemId": "item-1",
                "approvalId": "cb-9",
                "command": "curl https://example.com",
            }),
        );
        assert_eq!(ask.tool_call_id, "cb-9");
    }

    #[test]
    fn permissions_approval_ask_is_not_a_bash_card() {
        let ask = approval_ask_from_params(
            "item/permissions/requestApproval",
            &json!(61),
            &json!({
                "itemId": "call_123",
                "environmentId": "local",
                "cwd": "/work",
                "reason": "Select a workspace root",
                "permissions": {
                    "fileSystem": {
                        "write": ["/work"]
                    }
                }
            }),
        );
        assert_eq!(ask.tool_name, "request_permissions");
        assert_eq!(ask.tool_call_id, "call_123");
        assert_eq!(ask.input["reason"], json!("Select a workspace root"));
        assert_eq!(ask.input["cwd"], json!("/work"));
        assert_eq!(
            ask.input["permissions"]["fileSystem"]["write"],
            json!(["/work"])
        );
        assert_ne!(ask.tool_name, "Bash");
    }

    #[test]
    fn plan_update_emits_todo_write_with_normalized_status() {
        let (events, mapped) = collect(
            "turn/plan/updated",
            r#"{"turnId":"u","explanation":"Updated steps","plan":[{"step":"读文件","status":"inProgress"},{"step":"改代码","status":"pending"}]}"#,
        );
        assert_eq!(mapped, CodexMapResult::Continue);
        assert!(
            matches!(&events[0], UnifiedAgentEvent::StatusNote { text } if text == "Updated steps")
        );
        let UnifiedAgentEvent::TodoWrite { todos } = &events[1] else {
            panic!("expected TodoWrite");
        };
        assert_eq!(todos["todos"][0]["status"], json!("in_progress"));
        assert_eq!(todos["todos"][0]["content"], json!("读文件"));
        let state = crate::external_agents::session::dsh_jsonrpc::todo_state_from_write(todos)
            .expect("must map");
        assert_eq!(state.items.len(), 2);
    }

    #[test]
    fn file_change_projects_every_file_into_the_edit_card() {
        let changes = json!([
            { "path": "src/original.rs", "kind": {"type":"update","move_path":"src/moved.rs"}, "diff": "@@ -1 +1 @@\n-old\n+new\n\n\nMoved to: src/moved.rs" },
            { "path": "src/added.rs", "kind": {"type":"add"}, "diff": "first\nsecond\n" },
            { "path": "src/deleted.rs", "kind": {"type":"delete"}, "diff": "gone" }
        ]);
        let started = json!({
            "item": {
                "type": "fileChange",
                "id": "fc-1",
                "status": "inProgress",
                "changes": []
            }
        });
        let completed = json!({
            "item": {
                "type": "fileChange",
                "id": "fc-1",
                "status": "completed",
                "changes": changes
            }
        });
        let mut events = Vec::new();
        let mut tools = HashSet::new();
        map_codex_notification(
            "item/started",
            &started,
            &mut tools,
            &mut Default::default(),
            &mut |e| events.push(e),
        );
        map_codex_notification(
            "item/completed",
            &completed,
            &mut tools,
            &mut Default::default(),
            &mut |e| events.push(e),
        );
        let Some(UnifiedAgentEvent::ToolUse { id, name, input }) = events.first() else {
            panic!("missing Edit tool");
        };
        assert_eq!((id.as_str(), name.as_str()), ("fc-1", "Edit"));
        assert_eq!(input["changes"], json!([]));
        let update = serde_json::to_value(&events[1]).unwrap();
        assert_eq!(update["type"], "tool_input_updated");
        assert_eq!(update["tool_use_id"], "fc-1");
        let files = update["input"]["files"]
            .as_array()
            .expect("Edit card files");
        assert_eq!(files.len(), 3);
        assert_eq!(files[0]["path"], "src/moved.rs");
        assert!(files[0]["diff"]
            .as_str()
            .unwrap()
            .contains("a/src/original.rs"));
        assert!(files[0]["diff"]
            .as_str()
            .unwrap()
            .contains("b/src/moved.rs"));
        assert!(files[0]["diff"].as_str().unwrap().ends_with("\n+new"));
        assert!(files[1]["diff"]
            .as_str()
            .unwrap()
            .ends_with("@@ -0,0 +1,2 @@\n+first\n+second"));
        assert!(files[2]["diff"]
            .as_str()
            .unwrap()
            .contains("@@ -1,1 +0,0 @@\n-gone\n\\ No newline at end of file"));
        assert!(files
            .iter()
            .all(|file| file["diff"].as_str().unwrap().starts_with("diff --git ")));
        assert!(events.iter().any(|event| matches!(
            event,
            UnifiedAgentEvent::ToolResult { tool_use_id, is_error, .. }
                if tool_use_id == "fc-1" && !*is_error
        )));
    }

    #[test]
    fn dynamic_tool_call_emits_namespaced_tool() {
        let started = json!({
            "item": {
                "type": "dynamicToolCall",
                "id": "dyn-1",
                "tool": "summarize",
                "namespace": "office",
                "status": "inProgress",
                "arguments": { "file": "a.docx" }
            }
        });
        let completed = json!({
            "item": {
                "type": "dynamicToolCall",
                "id": "dyn-1",
                "tool": "summarize",
                "namespace": "office",
                "status": "completed",
                "arguments": { "file": "a.docx" },
                "contentItems": [{ "type": "inputText", "text": "ok" }]
            }
        });
        let mut events = Vec::new();
        let mut tools = HashSet::new();
        map_codex_notification(
            "item/started",
            &started,
            &mut tools,
            &mut Default::default(),
            &mut |e| events.push(e),
        );
        map_codex_notification(
            "item/completed",
            &completed,
            &mut tools,
            &mut Default::default(),
            &mut |e| events.push(e),
        );
        assert!(matches!(
            events.first(),
            Some(UnifiedAgentEvent::ToolUse { id, name, .. })
                if id == "dyn-1" && name == "office__summarize"
        ));
        assert!(events.iter().any(|event| matches!(
            event,
            UnifiedAgentEvent::ToolResult { tool_use_id, content, is_error, .. }
                if tool_use_id == "dyn-1" && content == "ok" && !*is_error
        )));
    }

    #[test]
    fn image_generation_and_sleep_emit_tool_cards() {
        let image = json!({
            "item": {
                "type": "imageGeneration",
                "id": "img-1",
                "status": "completed",
                "result": "done",
                "revisedPrompt": "a cat",
                "savedPath": "/tmp/cat.png"
            }
        });
        let sleep = json!({
            "item": {
                "type": "sleep",
                "id": "slp-1",
                "status": "completed",
                "durationMs": 1500
            }
        });
        let mut events = Vec::new();
        let mut tools = HashSet::new();
        map_codex_notification(
            "item/started",
            &image,
            &mut tools,
            &mut Default::default(),
            &mut |e| events.push(e),
        );
        map_codex_notification(
            "item/completed",
            &image,
            &mut tools,
            &mut Default::default(),
            &mut |e| events.push(e),
        );
        map_codex_notification(
            "item/started",
            &sleep,
            &mut tools,
            &mut Default::default(),
            &mut |e| events.push(e),
        );
        map_codex_notification(
            "item/completed",
            &sleep,
            &mut tools,
            &mut Default::default(),
            &mut |e| events.push(e),
        );
        assert!(events.iter().any(|event| matches!(
            event,
            UnifiedAgentEvent::ToolUse { name, .. } if name == "image_generation"
        )));
        assert!(events.iter().any(|event| matches!(
            event,
            UnifiedAgentEvent::ToolResult { tool_use_id, content, .. }
                if tool_use_id == "img-1" && content == "/tmp/cat.png"
        )));
        assert!(events.iter().any(|event| matches!(
            event,
            UnifiedAgentEvent::ToolUse { name, .. } if name == "sleep"
        )));
        assert!(events.iter().any(|event| matches!(
            event,
            UnifiedAgentEvent::ToolResult { tool_use_id, content, .. }
                if tool_use_id == "slp-1" && content == "1500ms"
        )));
    }

    #[test]
    fn codex_preserves_web_search_action_and_command_actions() {
        let open_page = json!({
            "item": {
                "type": "webSearch",
                "id": "ws-open",
                "query": "https://openai.com/docs",
                "action": { "type": "openPage", "url": "https://openai.com/docs" }
            }
        });
        let find_in_page = json!({
            "item": {
                "type": "webSearch",
                "id": "ws-find",
                "query": "ThreadItem",
                "action": { "type": "findInPage", "pattern": "ThreadItem", "url": "https://openai.com/docs" }
            }
        });
        let cmd_read = json!({
            "item": {
                "type": "commandExecution",
                "id": "cmd-read",
                "command": "sed -n 1,40p src/lib.rs",
                "commandActions": [{ "type": "read", "name": "lib.rs", "path": "src/lib.rs" }],
                "status": "completed",
                "exitCode": 0,
                "aggregatedOutput": "fn main() {}"
            }
        });
        let mut events = Vec::new();
        let mut tools = HashSet::new();
        for item in [&open_page, &find_in_page, &cmd_read] {
            map_codex_notification(
                "item/completed",
                item,
                &mut tools,
                &mut Default::default(),
                &mut |e| events.push(e),
            );
        }
        assert!(events.iter().any(|event| matches!(
            event,
            UnifiedAgentEvent::ToolUse { id, name, input }
                if id == "ws-open" && name == "web_search"
                    && input["action"] == "openPage"
                    && input["url"] == "https://openai.com/docs"
        )));
        assert!(events.iter().any(|event| matches!(
            event,
            UnifiedAgentEvent::ToolUse { id, name, input }
                if id == "ws-find" && name == "web_search"
                    && input["action"] == "findInPage"
                    && input["pattern"] == "ThreadItem"
        )));
        assert!(events.iter().any(|event| matches!(
            event,
            UnifiedAgentEvent::ToolUse { id, name, input }
                if id == "cmd-read" && name == "Bash"
                    && input["commandActions"][0]["type"] == "read"
                    && input["commandActions"][0]["path"] == "src/lib.rs"
        )));
    }

    #[test]
    fn clock_item_emits_tool_card() {
        let clock = json!({
            "item": {
                "type": "clock",
                "id": "clk-1",
                "status": "completed",
                "currentTime": "2026-09-01T15:00:00Z"
            }
        });
        let mut events = Vec::new();
        let mut tools = HashSet::new();
        map_codex_notification(
            "item/started",
            &clock,
            &mut tools,
            &mut Default::default(),
            &mut |e| events.push(e),
        );
        map_codex_notification(
            "item/completed",
            &clock,
            &mut tools,
            &mut Default::default(),
            &mut |e| events.push(e),
        );
        assert!(events.iter().any(|event| matches!(
            event,
            UnifiedAgentEvent::ToolUse { name, .. } if name == "clock"
        )));
        assert!(events.iter().any(|event| matches!(
            event,
            UnifiedAgentEvent::ToolResult { tool_use_id, content, .. }
                if tool_use_id == "clk-1" && content == "2026-09-01T15:00:00Z"
        )));
    }

    #[test]
    fn collab_spawn_keeps_subagent_card_running() {
        let started = json!({
            "item": {
                "type": "collabToolCall",
                "id": "col-1",
                "tool": "spawn_agent",
                "status": "inProgress",
                "prompt": "search docs"
            }
        });
        let completed = json!({
            "item": {
                "type": "collabToolCall",
                "id": "col-1",
                "tool": "spawn_agent",
                "status": "completed",
                "newThreadId": "thr_child",
                "prompt": "search docs"
            }
        });
        let mut events = Vec::new();
        let mut tools = HashSet::new();
        map_codex_notification(
            "item/started",
            &started,
            &mut tools,
            &mut Default::default(),
            &mut |e| events.push(e),
        );
        map_codex_notification(
            "item/completed",
            &completed,
            &mut tools,
            &mut Default::default(),
            &mut |e| events.push(e),
        );
        assert!(matches!(
            events.first(),
            Some(UnifiedAgentEvent::ToolUse { name, .. }) if name == "subagent"
        ));
        let result = events.iter().find_map(|event| match event {
            UnifiedAgentEvent::ToolResult {
                content, is_error, ..
            } => Some((content.as_str(), *is_error)),
            _ => None,
        });
        assert_eq!(result, Some(("started subagent thr_child", false)));
        assert_eq!(
            crate::external_agents::session::dsh_jsonrpc::subagent_launch_task_id(
                "subagent",
                "started subagent thr_child"
            )
            .as_deref(),
            Some("thr_child")
        );
        assert!(events.iter().any(|event| matches!(
            event,
            UnifiedAgentEvent::BackgroundTask { task_id, status, .. }
                if task_id == "thr_child" && status == "running"
        )));
    }

    fn map_codex_frames(frames: &[(&str, Value)]) -> Vec<UnifiedAgentEvent> {
        let mut events = Vec::new();
        let mut tools = HashSet::new();
        let mut usage = CodexTurnState::default();
        for (method, params) in frames {
            map_codex_notification(method, params, &mut tools, &mut usage, &mut |e| {
                events.push(e)
            });
        }
        events
    }

    fn subagent_cards(events: &[UnifiedAgentEvent]) -> Vec<&Value> {
        events
            .iter()
            .filter_map(|event| match event {
                UnifiedAgentEvent::ToolUse { name, input, .. } if name == "subagent" => Some(input),
                _ => None,
            })
            .collect()
    }

    fn finished_subagents(events: &[UnifiedAgentEvent]) -> Vec<(&str, &str, Option<&str>)> {
        events
            .iter()
            .filter_map(|event| match event {
                UnifiedAgentEvent::BackgroundTask {
                    task_id,
                    status,
                    summary,
                    ..
                } if status != "running" => {
                    Some((task_id.as_str(), status.as_str(), summary.as_deref()))
                }
                _ => None,
            })
            .collect()
    }

    // Codex 0.16x multi-agent v2 wire shape (subAgentActivity + an empty wait).
    #[test]
    fn codex_v2_subagent_is_one_card_and_wait_adds_none() {
        let activity = |kind: &str, id: &str| {
            json!({"item": {"type": "subAgentActivity", "id": id, "kind": kind,
                "agentThreadId": "thr_child", "agentPath": "/root/say_hello"}})
        };
        let wait = |status: &str| {
            json!({"item": {"type": "collabAgentToolCall", "id": "call_wait", "tool": "wait",
                "status": status, "senderThreadId": "thr_root", "receiverThreadIds": [],
                "prompt": null, "model": null, "reasoningEffort": null, "agentsStates": {}}})
        };
        let events = map_codex_frames(&[
            ("item/started", activity("started", "call_spawn")),
            ("item/completed", activity("started", "call_spawn")),
            ("item/started", wait("inProgress")),
            ("item/started", activity("completed", "done-1")),
            ("item/completed", activity("completed", "done-1")),
            ("item/completed", wait("completed")),
        ]);
        let cards = subagent_cards(&events);
        assert_eq!(cards.len(), 1);
        assert_eq!(cards[0]["provider"], "codex");
        assert_eq!(cards[0]["description"], "say_hello");
        assert!(events.iter().any(|event| matches!(
            event,
            UnifiedAgentEvent::BackgroundTask { status, kind: Some(kind), description: Some(title), .. }
                if status == "running" && kind == "codex_agent" && title == "say_hello"
        )));
        assert!(!events.iter().any(|event| matches!(
            event,
            UnifiedAgentEvent::ToolUse { id, .. } | UnifiedAgentEvent::ToolResult { tool_use_id: id, .. }
                if id == "call_wait"
        )));
        assert_eq!(
            finished_subagents(&events),
            vec![("thr_child", "completed", None)]
        );
    }

    #[test]
    fn codex_spawn_result_comes_from_agent_states_and_close_keeps_it_done() {
        let call = |id: &str, tool: &str, receivers: Value, states: Value| {
            json!({"item": {"type": "collabAgentToolCall", "id": id, "tool": tool,
                "status": "completed", "senderThreadId": "thr_root", "receiverThreadIds": receivers,
                "prompt": "Compute 17 x 23", "model": "gpt-6.1-sol", "agentsStates": states}})
        };
        let events = map_codex_frames(&[
            (
                "item/started",
                json!({"item": {"type": "collabAgentToolCall", "id": "call_spawn",
                "tool": "spawnAgent", "status": "inProgress", "receiverThreadIds": [],
                "prompt": "Compute 17 x 23", "agentsStates": {}}}),
            ),
            (
                "item/completed",
                call(
                    "call_spawn",
                    "spawnAgent",
                    json!(["thr_a"]),
                    json!({"thr_a": {"status": "pendingInit", "message": null}}),
                ),
            ),
            (
                "item/completed",
                call(
                    "call_wait",
                    "wait",
                    json!(["thr_a"]),
                    json!({"thr_a": {"status": "completed", "message": "391"}}),
                ),
            ),
            (
                "item/completed",
                call(
                    "call_close",
                    "closeAgent",
                    json!(["thr_a"]),
                    json!({"thr_a": {"status": "shutdown", "message": null}}),
                ),
            ),
        ]);
        let cards = subagent_cards(&events);
        assert_eq!(cards.len(), 1);
        assert_eq!(cards[0]["prompt"], "Compute 17 x 23");
        assert!(events.iter().any(|event| matches!(
            event,
            UnifiedAgentEvent::ToolResult { tool_use_id, content, is_error: false, .. }
                if tool_use_id == "call_spawn" && content == "started subagent thr_a"
        )));
        assert_eq!(
            finished_subagents(&events),
            vec![("thr_a", "completed", Some("391"))]
        );
    }

    #[test]
    fn codex_subagent_states_for_unknown_threads_are_ignored() {
        let events = map_codex_frames(&[
            (
                "item/completed",
                json!({"item": {"type": "subAgentActivity", "id": "x", "kind": "interacted",
                "agentThreadId": "thr_root", "agentPath": "/root"}}),
            ),
            (
                "item/completed",
                json!({"item": {"type": "collabAgentToolCall", "id": "w", "tool": "wait",
                "status": "completed", "receiverThreadIds": ["thr_old"],
                "agentsStates": {"thr_old": {"status": "completed", "message": "late"}}}}),
            ),
        ]);
        assert!(events.is_empty());
    }

    #[test]
    fn codex_child_threads_keep_replies_and_interrupt_only_running_turns() {
        let mut children = CodexChildThreads::default();
        let child = |extra: Value| {
            let mut params = json!({"threadId": "thr_child"});
            params
                .as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            params
        };
        assert_eq!(children.interrupt_params("thr_child"), None);
        children.observe("turn/started", &child(json!({"turn": {"id": "turn_c"}})));
        assert_eq!(
            children.interrupt_params("thr_child"),
            Some(json!({"threadId": "thr_child", "turnId": "turn_c"}))
        );
        let reply = children.observe(
            "item/completed",
            &child(json!({"item": {"type": "agentMessage", "id": "m", "text": "Hello."}})),
        );
        assert_eq!(
            reply,
            Some(ChildThreadUpdate {
                thread_id: "thr_child".to_string(),
                preview: "Hello.".to_string(),
                steps: Vec::new(),
            })
        );
        children.observe("turn/completed", &child(json!({"turn": {"id": "turn_c"}})));
        assert_eq!(children.interrupt_params("thr_child"), None);

        let finished = |summary: Option<&str>| UnifiedAgentEvent::BackgroundTask {
            task_id: "thr_child".to_string(),
            status: "completed".to_string(),
            kind: None,
            description: None,
            summary: summary.map(str::to_string),
            tool_use_id: None,
        };
        for (summary, expected) in [(None, "Hello."), (Some("from states"), "from states")] {
            let mut event = finished(summary);
            children.fill_summary(&mut event);
            assert!(
                matches!(event, UnifiedAgentEvent::BackgroundTask { summary: Some(text), .. }
                if text == expected)
            );
        }
    }

    #[test]
    fn codex_spawn_updates_late_model_and_send_input_restarts_finished_child() {
        let events = map_codex_frames(&[
            (
                "item/started",
                json!({"item": {"type": "collabAgentToolCall", "id": "call_spawn",
                    "tool": "spawnAgent", "status": "inProgress", "receiverThreadIds": [],
                    "prompt": "Initial check", "agentsStates": {}}}),
            ),
            (
                "item/completed",
                json!({"item": {"type": "collabAgentToolCall", "id": "call_spawn",
                    "tool": "spawnAgent", "status": "completed", "receiverThreadIds": ["thr_1"],
                    "prompt": "Initial check", "model": "gpt-5.6-luna",
                    "agentsStates": {"thr_1": {"status": "pendingInit", "message": null}}}}),
            ),
            (
                "item/completed",
                json!({"item": {"type": "collabAgentToolCall", "id": "call_wait_1",
                    "tool": "wait", "status": "completed", "receiverThreadIds": ["thr_1"],
                    "agentsStates": {"thr_1": {"status": "completed", "message": "initial subagent response"}}}}),
            ),
            // Next turn: sendInput carries stale completed state from turn 1 before child turn starts.
            (
                "item/started",
                json!({"item": {"type": "collabAgentToolCall", "id": "call_send",
                    "tool": "sendInput", "status": "inProgress", "receiverThreadIds": ["thr_1"],
                    "prompt": "Continue check", "agentsStates": {}}}),
            ),
            (
                "item/completed",
                json!({"item": {"type": "collabAgentToolCall", "id": "call_send",
                    "tool": "sendInput", "status": "completed", "receiverThreadIds": ["thr_1"],
                    "prompt": "Continue check",
                    "agentsStates": {"thr_1": {"status": "completed", "message": "initial subagent response"}}}}),
            ),
            (
                "item/completed",
                json!({"item": {"type": "collabAgentToolCall", "id": "call_wait_2",
                    "tool": "wait", "status": "completed", "receiverThreadIds": ["thr_1"],
                    "agentsStates": {"thr_1": {"status": "completed", "message": "continued subagent response"}}}}),
            ),
        ]);
        assert!(events.iter().any(|event| matches!(
            event,
            UnifiedAgentEvent::ToolInputUpdated { tool_use_id, input }
                if tool_use_id == "call_spawn" && input["model"] == "gpt-5.6-luna" && input["receiverThreadId"] == "thr_1"
        )));
        let cards = subagent_cards(&events);
        assert_eq!(cards.len(), 2);
        assert_eq!(cards[1]["prompt"], "Continue check");
        assert_eq!(
            finished_subagents(&events),
            vec![
                ("thr_1", "completed", Some("initial subagent response")),
                ("thr_1", "completed", Some("continued subagent response")),
            ]
        );
    }

    #[test]
    fn codex_cancel_mock_peer() {
        if std::env::var_os("KIVIO_CODEX_CANCEL_PEER").is_none() {
            return;
        }
        use std::io::{BufRead, Write};
        println!("KIVIO_REPLAY_READY");
        std::io::stdout().flush().unwrap();
        let stdin = std::io::stdin();
        let mut lines = stdin.lock().lines();

        // Turn 1: client sends turn/start and immediately cancels before turn/started arrives.
        let start1: Value = serde_json::from_str(&lines.next().unwrap().unwrap()).unwrap();
        assert_eq!(start1["method"], "turn/start");
        println!(
            "{}",
            json!({
                "jsonrpc": "2.0",
                "method": "turn/started",
                "params": { "threadId": "thr_live", "turn": { "id": "turn_1", "status": "inProgress" } }
            })
        );
        println!(
            "{}",
            json!({
                "jsonrpc": "2.0",
                "id": start1["id"],
                "result": { "turn": { "id": "turn_1" } }
            })
        );
        println!(
            "{}",
            json!({
                "jsonrpc": "2.0",
                "id": "srv_perm_1",
                "method": "item/commandExecution/requestApproval",
                "params": { "threadId": "thr_live", "turnId": "turn_1", "itemId": "cmd_1", "command": "rm -rf tmp" }
            })
        );
        std::io::stdout().flush().unwrap();

        // Expect both the declined server request and `turn/interrupt` carrying `turnId: "turn_1"`.
        let mut interrupt_id = None;
        let mut declined_perm = false;
        while interrupt_id.is_none() || !declined_perm {
            let frame: Value = serde_json::from_str(&lines.next().unwrap().unwrap()).unwrap();
            if frame.get("method").and_then(Value::as_str) == Some("turn/interrupt") {
                assert_eq!(frame["params"]["threadId"], "thr_live");
                assert_eq!(frame["params"]["turnId"], "turn_1");
                interrupt_id = Some(frame["id"].clone());
            } else if frame.get("id") == Some(&json!("srv_perm_1")) {
                assert_eq!(frame["result"]["decision"], "decline");
                declined_perm = true;
            }
        }
        println!(
            "{}",
            json!({ "jsonrpc": "2.0", "id": interrupt_id.unwrap(), "result": {} })
        );
        println!(
            "{}",
            json!({
                "jsonrpc": "2.0",
                "method": "turn/completed",
                "params": { "threadId": "thr_live", "turn": { "id": "turn_1", "status": "interrupted" } }
            })
        );
        std::io::stdout().flush().unwrap();

        // Turn 2 on the same live session: verifies in-session `thread/resume` refreshes
        // `developerInstructions` without restarting `app-server`, no leftover frames corrupt
        // the next turn, and collaborationMode switches from plan -> default.
        let resume2: Value = serde_json::from_str(&lines.next().unwrap().unwrap()).unwrap();
        assert_eq!(resume2["method"], "thread/resume");
        assert_eq!(resume2["params"]["threadId"], "thr_live");
        assert_eq!(
            resume2["params"]["developerInstructions"],
            "v2 instructions"
        );
        println!(
            "{}",
            json!({
                "jsonrpc": "2.0",
                "id": resume2["id"],
                "result": { "thread": { "id": "thr_live" }, "model": "gpt-5.5" }
            })
        );
        std::io::stdout().flush().unwrap();

        let cfg2: Value = serde_json::from_str(&lines.next().unwrap().unwrap()).unwrap();
        assert_eq!(cfg2["method"], "config/read");
        println!(
            "{}",
            json!({
                "jsonrpc": "2.0",
                "id": cfg2["id"],
                "result": {
                    "config": {
                        "sandbox_workspace_write": {
                            "writable_roots": ["/extra/root"],
                            "network_access": true,
                            "exclude_tmpdir_env_var": false,
                            "exclude_slash_tmp": false
                        }
                    }
                }
            })
        );
        std::io::stdout().flush().unwrap();

        let reqs2: Value = serde_json::from_str(&lines.next().unwrap().unwrap()).unwrap();
        assert_eq!(reqs2["method"], "configRequirements/read");
        println!(
            "{}",
            json!({
                "jsonrpc": "2.0",
                "id": reqs2["id"],
                "result": { "requirements": null }
            })
        );
        std::io::stdout().flush().unwrap();

        let start2: Value = serde_json::from_str(&lines.next().unwrap().unwrap()).unwrap();
        assert_eq!(start2["method"], "turn/start");
        assert_eq!(start2["params"]["collaborationMode"]["mode"], "default");
        assert_eq!(start2["params"]["approvalPolicy"], "on-request");
        assert_eq!(start2["params"]["serviceTier"], "fast");
        assert_eq!(
            start2["params"]["sandboxPolicy"],
            json!({
                "type": "workspaceWrite",
                "writableRoots": ["/extra/root"],
                "networkAccess": true,
                "excludeTmpdirEnvVar": false,
                "excludeSlashTmp": false
            })
        );
        println!(
            "{}",
            json!({
                "jsonrpc": "2.0",
                "id": start2["id"],
                "result": { "turn": { "id": "turn_2" } }
            })
        );
        println!(
            "{}",
            json!({
                "jsonrpc": "2.0",
                "method": "turn/started",
                "params": { "threadId": "thr_live", "turn": { "id": "turn_2", "status": "inProgress" } }
            })
        );
        println!(
            "{}",
            json!({
                "jsonrpc": "2.0",
                "method": "item/agentMessage/delta",
                "params": { "threadId": "thr_live", "turnId": "turn_2", "itemId": "msg_2", "delta": "reused ok" }
            })
        );
        println!(
            "{}",
            json!({
                "jsonrpc": "2.0",
                "method": "turn/completed",
                "params": { "threadId": "thr_live", "turn": { "id": "turn_2", "status": "completed" } }
            })
        );
        std::io::stdout().flush().unwrap();

        // Turn 3: cancel followed by EOF without turn/completed -> CANCELLED_SESSION_LOST.
        let start3: Value = serde_json::from_str(&lines.next().unwrap().unwrap()).unwrap();
        assert_eq!(start3["method"], "turn/start");
        assert_eq!(
            start3["params"]["approvalPolicy"],
            codex_approval_policy(None)
        );
        assert_eq!(
            start3["params"]["sandboxPolicy"],
            json!({"type": "dangerFullAccess"})
        );
        assert!(start3["params"].get("serviceTier").is_none());
        std::process::exit(0);
    }

    #[tokio::test]
    async fn codex_cancel_waits_for_turn_id_drains_cleanly_and_marks_lost_on_eof() {
        use crate::proc::NoConsoleWindow;
        let exe = std::env::current_exe().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let mut child = crate::external_agents::spawn::AgentChild::spawn(
            tokio::process::Command::new(&exe)
                .args([
                    "--exact",
                    "external_agents::session::codex_app_server::tests::codex_cancel_mock_peer",
                    "--nocapture",
                ])
                .env("KIVIO_CODEX_CANCEL_PEER", "1")
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .no_console_window()
                .kill_on_drop(true),
        )
        .unwrap();
        let stdin = child.stdin.take().unwrap();
        let mut reader = BufReader::new(child.stdout.take().unwrap()).lines();
        crate::external_agents::replay_tests::ready(&mut reader).await;

        let mut session = CodexAppServerSession {
            stdin,
            reader,
            stderr_tail: crate::external_agents::spawn::spawn_stderr_tail(child.stderr.take()),
            child,
            thread_id: "thr_live".into(),
            cwd: dir.path().to_string_lossy().into_owned(),
            cli_bin: exe,
            next_id: 10,
            emitted_tools: HashSet::new(),
            active_turn_id: None,
            seen_turn_ids: HashSet::new(),
            child_threads: CodexChildThreads::default(),
            approval_policy: json!("on-request"),
            sandbox_policy: json!({"type": "readOnly"}),
            plan_mode: true,
            thread_model: Some("gpt-5.5".into()),
            service_tier: None,
            workspace_write_policy: None,
            pending_sandbox: None,
            pending_service_tier: None,
            mcp_config: json!({"tools.update_plan.enabled": true}),
            developer_instructions: "v1 instructions".into(),
            pending_developer_instructions: None,
            pending_mentions: Vec::new(),
        };

        let (commands, mut control) = mpsc::channel(8);
        let _keep = commands.clone();
        let (events, mut output) = mpsc::channel(32);

        // Turn 1: queue Cancel before turn/started arrives; must wait for turn_1, send
        // turn/interrupt, decline srv_perm_1, drain turn/completed, and return "cancelled".
        commands.send(SessionCommand::Cancel).await.unwrap();
        let res1 = session
            .run_turn(
                &TurnDelivery::default(),
                "plan something",
                None,
                None,
                &[],
                &[],
                &events,
                &mut control,
                None,
                None,
            )
            .await;
        assert_eq!(res1, Err("cancelled".to_string()));

        // Turn 2: switch from plan -> workspace-write (resolved via config/read +
        // configRequirements/read), set serviceTier = "fast", AND update developerInstructions
        // in-session on the exact same `CodexAppServerSession` process.
        #[cfg(not(windows))]
        {
            session.pending_sandbox = Some(Some("workspace-write".into()));
            session.pending_service_tier = Some(Some("fast".into()));
            session.pending_developer_instructions = Some("v2 instructions".into());
            let res2 = session
                .run_turn(
                    &TurnDelivery::default(),
                    "continue",
                    None,
                    None,
                    &[],
                    &[],
                    &events,
                    &mut control,
                    None,
                    None,
                )
                .await;
            assert_eq!(res2, Ok(()));
            assert!(!session.plan_mode);
            assert_eq!(session.developer_instructions, "v2 instructions");
            assert_eq!(session.service_tier.as_deref(), Some("fast"));
            let mut text = String::new();
            while let Ok(ev) = output.try_recv() {
                if let UnifiedAgentEvent::TextItemDelta { delta, .. } = ev {
                    text.push_str(&delta);
                }
            }
            assert_eq!(text, "reused ok");

            // Turn 3: switch workspace-write -> danger-full-access, clear serviceTier -> None,
            // verify matching `developer_instructions` sends zero extra `thread/resume` RPCs,
            // and cancel when peer exits before turn/completed -> CANCELLED_SESSION_LOST.
            session.pending_sandbox = Some(Some("danger-full-access".into()));
            session.pending_service_tier = Some(None);
            session.pending_developer_instructions = Some("v2 instructions".into());
            commands.send(SessionCommand::Cancel).await.unwrap();
            let res3 = session
                .run_turn(
                    &TurnDelivery::default(),
                    "broken cancel",
                    None,
                    None,
                    &[],
                    &[],
                    &events,
                    &mut control,
                    None,
                    None,
                )
                .await;
            assert_eq!(
                res3,
                Err(crate::external_agents::session::live::CANCELLED_SESSION_LOST.to_string())
            );
        }
        session.close().await;
    }
}

#[cfg(test)]
#[path = "codex_app_server_replay_tests.rs"]
mod replay_tests;
