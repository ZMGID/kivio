use crate::external_agents::session::live::TurnDelivery;
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
use std::time::Duration;

use crate::external_agents::diagnostics::{AgentStdin, AgentStdout};
use crate::external_agents::spawn::AgentChild as Child;
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::sync::{mpsc, oneshot, Mutex};
use tokio::time::timeout;

use crate::external_agents::context::parse_context_window_label;
use crate::external_agents::session::live::MessageInjectionKind;
use crate::external_agents::stream::{usage_from_parts, CliUsageParts};
use crate::external_agents::types::{
    default_model_option, ExternalCliSlashCommand, RuntimeModelOption, UnifiedAgentEvent,
};
use crate::proc::NoConsoleWindow;

type SharedPiWriter<W> = Arc<Mutex<W>>;

pub struct PiModelsProbe {
    pub models: Vec<RuntimeModelOption>,
    pub reasoning_by_model: HashMap<String, Vec<RuntimeModelOption>>,
    pub current_model: Option<String>,
    pub current_reasoning: Option<String>,
}

/// Same capability semantics as Pi's getSupportedThinkingLevels (0.84.4–0.85.1).
/// Null disables a level; xhigh/max require an explicit non-null mapping.
fn pi_model_reasoning(model: &Value) -> Vec<RuntimeModelOption> {
    if model.get("reasoning").and_then(Value::as_bool) != Some(true) {
        return Vec::new();
    }
    let map = model.get("thinkingLevelMap");
    let mut options = vec![default_model_option()];
    for level in ["off", "minimal", "low", "medium", "high", "xhigh", "max"] {
        let mapped = map.and_then(|map| map.get(level));
        if mapped.is_some_and(Value::is_null)
            || (matches!(level, "xhigh" | "max") && mapped.is_none())
        {
            continue;
        }
        options.push(RuntimeModelOption {
            capabilities: None,
            id: level.to_string(),
            label: level.to_string(),
            context_window_tokens: None,
        });
    }
    options
}

/// Read-only RPC discovery. No set_model (which persists settings), no prompt or session file.
pub async fn detect_pi_models(bin: &Path, cwd: &Path, timeout_secs: u64) -> Option<PiModelsProbe> {
    let def = &crate::external_agents::providers::pi::PI_AGENT_DEF;
    let mut child = crate::external_agents::spawn::AgentChild::spawn(
        crate::external_agents::spawn::agent_probe_command(def, bin)
            .args(["--mode", "rpc", "--no-session", "--offline"])
            .current_dir(cwd)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .no_console_window()
            .kill_on_drop(true),
    )
    .ok()?;
    let result = timeout(Duration::from_secs(timeout_secs), async {
        let mut stdin = child.stdin.take()?;
        let mut reader = BufReader::new(child.stdout.take()?).lines();
        stdin.write_all(b"{\"id\":\"models\",\"type\":\"get_available_models\"}\n{\"id\":\"state\",\"type\":\"get_state\"}\n").await.ok()?;
        let mut models = None;
        let mut state = None;
        while let Some(line) = reader.next_line().await.ok()? {
            let Ok(value) = serde_json::from_str::<Value>(&line) else { continue; };
            if value.get("type").and_then(Value::as_str) != Some("response") { continue; }
            match value.get("id").and_then(Value::as_str) {
                Some("models") => {
                    if value.get("success").and_then(Value::as_bool) != Some(true) { return None; }
                    models = value.pointer("/data/models").and_then(Value::as_array).cloned();
                    if models.is_none() { return None; }
                }
                Some("state") => state = Some(value.get("data").cloned().unwrap_or(Value::Null)),
                _ => {}
            }
            if models.is_some() && state.is_some() { break; }
        }
        let mut out = PiModelsProbe {
            models: vec![default_model_option()], reasoning_by_model: HashMap::new(),
            current_model: None, current_reasoning: None,
        };
        for model in models? {
            let provider = model.get("provider")?.as_str()?;
            let id = model.get("id")?.as_str()?;
            let full_id = format!("{provider}/{id}");
            out.reasoning_by_model.insert(full_id.clone(), pi_model_reasoning(&model));
            out.models.push(RuntimeModelOption {
                capabilities: Some(crate::external_agents::types::ModelCapabilities {
                    input_modalities: model.get("input").and_then(Value::as_array)
                        .map(|types| types.iter().filter_map(Value::as_str).map(str::to_string).collect()),
                    ..Default::default()
                }),
id: full_id, label: format!("{id} · {provider}"),
                context_window_tokens: model.get("contextWindow").and_then(Value::as_u64)
                    .and_then(|tokens| u32::try_from(tokens).ok()),
            });
        }
        if let Some(state) = state {
            if let Some(model) = state.get("model").filter(|model| model.is_object()) {
                out.reasoning_by_model.insert("default".to_string(), pi_model_reasoning(model));
                out.models[0].context_window_tokens = model.get("contextWindow").and_then(Value::as_u64)
                    .and_then(|tokens| u32::try_from(tokens).ok());
                out.models[0].capabilities = Some(crate::external_agents::types::ModelCapabilities {
                    input_modalities: model.get("input").and_then(Value::as_array)
                        .map(|types| types.iter().filter_map(Value::as_str).map(str::to_string).collect()),
                    ..Default::default()
                });
                out.current_model = model.get("provider").and_then(Value::as_str).zip(model.get("id").and_then(Value::as_str))
                    .map(|(provider, id)| format!("{provider}/{id}"));
            }
            out.current_reasoning = state.get("thinkingLevel").and_then(Value::as_str).map(str::to_string);
        }
        (out.models.len() > 1).then_some(out)
    }).await.ok().flatten();
    let _ = child.start_kill();
    let _ = child.wait().await;
    result
}
struct PiControlWaiter {
    completion: oneshot::Sender<Result<(), String>>,
    injection: Option<(MessageInjectionKind, String, String)>,
}

type PiControlWaiters = Arc<Mutex<HashMap<String, PiControlWaiter>>>;

fn pi_rpc_images(images: &[crate::external_agents::attachments::ImageBlock]) -> Vec<Value> {
    images
        .iter()
        .map(|image| {
            json!({
                "type": "image",
                "data": image.data_base64,
                "mimeType": image.mime,
            })
        })
        .collect()
}

async fn write_rpc_value<W>(stdin: &SharedPiWriter<W>, payload: &Value) -> Result<(), String>
where
    W: AsyncWrite + Unpin,
{
    let mut line = serde_json::to_string(payload).map_err(|error| error.to_string())?;
    line.push('\n');
    stdin
        .lock()
        .await
        .write_all(line.as_bytes())
        .await
        .map_err(|error| error.to_string())
}

async fn shutdown_rpc_writer<W>(stdin: &SharedPiWriter<W>)
where
    W: AsyncWrite + Unpin,
{
    let _ = stdin.lock().await.shutdown().await;
}

async fn issue_control_command<W>(
    stdin: &SharedPiWriter<W>,
    waiters: &PiControlWaiters,
    id: String,
    injection: Option<(MessageInjectionKind, String, String)>,
    mut payload: Value,
) -> Result<oneshot::Receiver<Result<(), String>>, String>
where
    W: AsyncWrite + Unpin,
{
    payload["id"] = Value::String(id.clone());
    let (tx, rx) = oneshot::channel();
    waiters.lock().await.insert(
        id.clone(),
        PiControlWaiter {
            completion: tx,
            injection,
        },
    );
    if let Err(error) = write_rpc_value(stdin, &payload).await {
        waiters.lock().await.remove(&id);
        return Err(error);
    }
    Ok(rx)
}

fn pi_string_list(data: &Value, key: &str) -> Vec<String> {
    data.get(key)
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| {
                    item.as_str()
                        .map(str::trim)
                        .filter(|text| !text.is_empty())
                        .map(str::to_string)
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Pi `clear_queue` 成功响应：`data.steering` + `data.followUp`（偶发 `follow_up`）。
fn pi_cleared_queue_texts(value: &Value) -> Vec<String> {
    let data = value.get("data").unwrap_or(value);
    let mut texts = pi_string_list(data, "steering");
    let follow_up = pi_string_list(data, "followUp");
    texts.extend(if follow_up.is_empty() {
        pi_string_list(data, "follow_up")
    } else {
        follow_up
    });
    texts
}

async fn abort_pi_turn<W>(
    stdin: &SharedPiWriter<W>,
    waiters: &PiControlWaiters,
    next_control_id: &mut u64,
) -> Result<(), String>
where
    W: AsyncWrite + Unpin,
{
    // Pi 0.84.4：匹配 Esc 必须先 `clear_queue` 再 `abort`，否则已受理的立刻引导 /
    // follow-up 会留在 Pi 队列里、下一轮 prompt 被悄悄注入。退回的原文由 drain
    // 读 `clear_queue` 响应后发 `QueuedTextsRestored`，前端写回输入框。
    let clear_id = format!("kivio-control-{next_control_id}");
    *next_control_id = next_control_id.saturating_add(1);
    let _ = issue_control_command(
        stdin,
        waiters,
        clear_id,
        None,
        json!({ "type": "clear_queue" }),
    )
    .await;
    let abort_id = format!("kivio-control-{next_control_id}");
    *next_control_id = next_control_id.saturating_add(1);
    issue_control_command(stdin, waiters, abort_id, None, json!({ "type": "abort" })).await?;
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PiRpcOutcome {
    Continue,
    AgentEnd,
    AgentSettled,
}

/// Discover Pi slash commands via the RPC `get_commands` request.
/// Response shape: `{type:"response", command:"get_commands", data:{commands:[{name, description}]}}`.
pub async fn detect_pi_commands(
    bin: &Path,
    args: &[&str],
    cwd: &Path,
    timeout_secs: u64,
) -> Option<Vec<ExternalCliSlashCommand>> {
    let mut child = crate::external_agents::spawn::AgentChild::spawn(
        crate::external_agents::spawn::cli_command(bin)
            .arg("--offline")
            .args(args)
            .current_dir(cwd)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .no_console_window()
            .kill_on_drop(true),
    )
    .ok()?;
    let mut stdin = child.stdin.take()?;
    let stdout = child.stdout.take()?;
    let mut reader = BufReader::new(stdout).lines();

    let req = json!({ "id": 1, "type": "get_commands" }).to_string();
    stdin.write_all(format!("{req}\n").as_bytes()).await.ok()?;

    let started = std::time::Instant::now();
    let mut commands: Option<Vec<ExternalCliSlashCommand>> = None;
    loop {
        if started.elapsed() > Duration::from_secs(timeout_secs) {
            break;
        }
        let line = match timeout(Duration::from_millis(200), reader.next_line()).await {
            Ok(Ok(Some(l))) => l,
            Ok(Ok(None)) => break,
            Ok(Err(_)) => break,
            Err(_) => continue,
        };
        if line.trim().is_empty() {
            continue;
        }
        let value: Value = match serde_json::from_str(line.trim()) {
            Ok(v) => v,
            Err(_) => continue,
        };
        let is_get_commands = value.get("type").and_then(|v| v.as_str()) == Some("response")
            && value.get("command").and_then(|v| v.as_str()) == Some("get_commands");
        if !is_get_commands {
            continue;
        }
        let list = value
            .get("data")
            .and_then(|d| d.get("commands"))
            .and_then(|v| v.as_array());
        if let Some(list) = list {
            let mut out = Vec::new();
            let mut seen = std::collections::HashSet::new();
            // pi 内建命令不经 get_commands 上报（rpc.md 明说 built-in TUI commands 不含
            // 在内，也无法探测），与 codex 的 CODEX_BUILTIN_COMMANDS 同策略：只列 Kivio
            // 适配层真正会执行的那几个，先播种再合并动态结果（同名以内建为准）。
            for (name, description) in PI_BUILTIN_COMMANDS {
                seen.insert((*name).to_string());
                out.push(ExternalCliSlashCommand {
                    is_skill: false,
                    slash: format!("/{name}"),
                    name: (*name).to_string(),
                    description: Some((*description).to_string()),
                    argument_hint: None,
                });
            }
            for raw in list {
                let Some(name) = raw
                    .get("name")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                else {
                    continue;
                };
                if seen.insert(name.to_string()) {
                    out.push(ExternalCliSlashCommand {
                        is_skill: raw.get("source").and_then(Value::as_str) == Some("skill"),
                        slash: format!("/{name}"),
                        name: name.to_string(),
                        description: raw
                            .get("description")
                            .and_then(|v| v.as_str())
                            .map(|d| d.trim().to_string())
                            .filter(|d| !d.is_empty()),
                        argument_hint: None,
                    });
                }
            }
            out.sort_by(|a, b| a.name.cmp(&b.name));
            commands = Some(out);
        }
        break;
    }
    let _ = child.start_kill();
    let _ = child.wait().await;
    commands.filter(|c| !c.is_empty())
}

const FIRE_AND_FORGET: &[&str] = &[
    "setStatus",
    "setWidget",
    "notify",
    "setTitle",
    "set_editor_text",
];

/// pi 内建命令白名单（get_commands 不上报内建，rpc.md：built-in TUI commands 走
/// prompt 不会执行）。只列 Kivio 适配层拦截并转成真 RPC 的命令——列而不适配等于
/// 骗用户。`/compact` → `{"type":"compact"}`（见 `run_pi_rpc_session`）。
const PI_BUILTIN_COMMANDS: &[(&str, &str)] = &[("compact", "压缩对话历史")];

/// `/compact` → `Some(None)`；`/compact <说明>` → `Some(Some(说明))`；其余（含 `/compactx`）→ `None`。
fn parse_pi_compact(prompt: &str) -> Option<Option<&str>> {
    let rest = prompt.trim().strip_prefix("/compact")?;
    if !rest.is_empty() && !rest.starts_with(char::is_whitespace) {
        return None;
    }
    let rest = rest.trim();
    Some((!rest.is_empty()).then_some(rest))
}

const BTW_COMMANDS: &[&str] = &[
    "btw",
    "btw:tangent",
    "btw:new",
    "btw:clear",
    "btw:inject",
    "btw:summarize",
    "btw:model",
    "btw:thinking",
];
const BTW_ENTRY_TYPE: &str = "btw-thread-entry";
const BTW_ENTRIES_REQUEST_ID: &str = "kivio-btw-entries";

#[derive(Debug, Clone, PartialEq, Eq)]
struct PiBtwCommand {
    name: String,
    question: Option<String>,
}

fn normalize_space(value: &str) -> String {
    value.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn parse_pi_btw_command(prompt: &str) -> Option<PiBtwCommand> {
    let command = prompt.trim().strip_prefix('/')?;
    let mut parts = command.splitn(2, char::is_whitespace);
    let name = parts.next()?.trim();
    if !BTW_COMMANDS.contains(&name) {
        return None;
    }

    let args = parts.next().unwrap_or_default();
    let question = matches!(name, "btw" | "btw:tangent" | "btw:new")
        .then(|| {
            args.split_whitespace()
                .filter(|part| !matches!(*part, "--save" | "-s"))
                .collect::<Vec<_>>()
                .join(" ")
        })
        .filter(|value| !value.is_empty());

    Some(PiBtwCommand {
        name: name.to_string(),
        question,
    })
}

fn flatten_pi_tool_content(content: &Value) -> String {
    match content {
        Value::String(text) => text.clone(),
        Value::Array(blocks) => blocks
            .iter()
            .filter_map(pi_tool_content_block_text)
            .collect::<Vec<_>>()
            .join("\n"),
        other => other
            .as_str()
            .map(str::to_string)
            .unwrap_or_else(|| other.to_string()),
    }
}

fn pi_tool_content_block_text(block: &Value) -> Option<String> {
    if let Some(text) = block.as_str() {
        return Some(text.to_string());
    }
    match block.get("type").and_then(Value::as_str).unwrap_or("text") {
        "image" => {
            let mime = block
                .get("mimeType")
                .and_then(Value::as_str)
                .unwrap_or("image");
            Some(format!("[image: {mime}]"))
        }
        _ => block
            .get("text")
            .and_then(Value::as_str)
            .map(str::to_string),
    }
}

async fn fail_pending_controls(waiters: &PiControlWaiters, error: &str) {
    let leftover: Vec<PiControlWaiter> = waiters
        .lock()
        .await
        .drain()
        .map(|(_, waiter)| waiter)
        .collect();
    for waiter in leftover {
        let _ = waiter.completion.send(Err(error.to_string()));
    }
}

fn pi_btw_entry_events_from_response(
    response: &Value,
    command: &PiBtwCommand,
) -> Option<(UnifiedAgentEvent, UnifiedAgentEvent)> {
    let expected_question = command.question.as_deref()?;
    let entries = response
        .get("data")
        .and_then(|data| data.get("entries"))
        .and_then(Value::as_array)?;
    let entry = entries.iter().rev().find(|entry| {
        entry.get("type").and_then(Value::as_str) == Some("custom")
            && entry.get("customType").and_then(Value::as_str) == Some(BTW_ENTRY_TYPE)
            && entry
                .get("data")
                .and_then(|data| data.get("question"))
                .and_then(Value::as_str)
                .is_some_and(|question| {
                    normalize_space(question) == normalize_space(expected_question)
                })
    })?;
    pi_btw_entry_events(entry, expected_question)
}

fn pi_btw_entry_events(
    entry: &Value,
    expected_question: &str,
) -> Option<(UnifiedAgentEvent, UnifiedAgentEvent)> {
    if entry.get("type").and_then(Value::as_str) != Some("custom")
        || entry.get("customType").and_then(Value::as_str) != Some(BTW_ENTRY_TYPE)
    {
        return None;
    }
    let data = entry.get("data")?;
    let question = data.get("question").and_then(Value::as_str)?.trim();
    let answer = data.get("answer").and_then(Value::as_str)?.trim();
    if question.is_empty()
        || answer.is_empty()
        || normalize_space(question) != normalize_space(expected_question)
    {
        return None;
    }

    let entry_id = entry
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or("completed");
    let tool_id = format!("pi_btw_{entry_id}");
    let provider = data
        .get("provider")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let model_id = data
        .get("model")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let model = match (provider.is_empty(), model_id.is_empty()) {
        (false, false) => Some(format!("{provider}/{model_id}")),
        (true, false) => Some(model_id.to_string()),
        _ => None,
    };
    let usage = data.get("usage").and_then(Value::as_object).map(|usage| {
        let number = |key: &str| usage.get(key).and_then(Value::as_u64);
        let input_tokens = number("input")
            .unwrap_or(0)
            .saturating_add(number("cacheRead").unwrap_or(0))
            .saturating_add(number("cacheWrite").unwrap_or(0));
        json!({
            "inputTokens": input_tokens,
            "outputTokens": number("output"),
            "totalTokens": number("totalTokens"),
        })
    });
    let structured = json!({
        "type": "subagent",
        "agentType": "btw",
        "name": "BTW",
        "model": model,
        "depth": 1,
        "status": "completed",
        "prompt": question,
        "result": answer,
        "usage": usage,
    });

    Some((
        UnifiedAgentEvent::ToolUse {
            id: tool_id.clone(),
            name: "Agent".to_string(),
            input: structured,
        },
        UnifiedAgentEvent::ToolResult {
            tool_use_id: tool_id,
            content: answer.to_string(),
            structured_content: None,
            is_error: false,
        },
    ))
}

pub fn parse_pi_models(stderr: &str) -> Option<Vec<RuntimeModelOption>> {
    let lines: Vec<&str> = stderr
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .collect();
    if lines.len() <= 1 {
        return None;
    }
    let mut out = vec![default_model_option()];
    let mut seen = std::collections::HashSet::from(["default".to_string()]);
    for line in lines.iter().skip(1) {
        let parts: Vec<&str> = line.split_whitespace().collect();
        if parts.len() < 2 {
            continue;
        }
        let full_id = format!("{}/{}", parts[0], parts[1]);
        if seen.insert(full_id.clone()) {
            let context_window_tokens = parts
                .get(2)
                .and_then(|label| parse_context_window_label(label));
            // 下拉框标签用「模型 · 供应商」：供应商 id 现在已是短名（relay），
            // 比 `kivio-p-xxx/model` 整串塞进一行可读得多；id 仍保留完整 provider/model。
            out.push(RuntimeModelOption {
                capabilities: None,
                id: full_id,
                label: format!("{} · {}", parts[1], parts[0]),
                context_window_tokens,
            });
        }
    }
    if out.len() > 1 {
        Some(out)
    } else {
        None
    }
}

/// 从 `pi --list-models` 表格解析每个模型的 thinking 支持（`thinking` 列 yes/no）。
/// 按表头定位列号（列序可能随版本变化）；无表头/无该列 → 空表（调用方视为未知，
/// 不隐藏任何档位）。id 形态与 `parse_pi_models` 一致（`provider/model`）。
pub fn parse_pi_model_thinking(text: &str) -> std::collections::HashMap<String, bool> {
    let mut out = std::collections::HashMap::new();
    let lines: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .collect();
    let Some(header) = lines.first() else {
        return out;
    };
    let Some(col) = header
        .split_whitespace()
        .position(|c| c.eq_ignore_ascii_case("thinking"))
    else {
        return out;
    };
    for line in lines.iter().skip(1) {
        let parts: Vec<&str> = line.split_whitespace().collect();
        if parts.len() < 2 {
            continue;
        }
        let Some(flag) = parts.get(col) else {
            continue;
        };
        out.insert(
            format!("{}/{}", parts[0], parts[1]),
            flag.eq_ignore_ascii_case("yes"),
        );
    }
    out
}

const PI_SUBAGENT_ASYNC_PREFIX: &str = "PI_SUBAGENT_ASYNC_JSON:";

fn pi_subagent_item_output(item: &Value) -> String {
    if let Some(err) = item
        .get("errorMessage")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return err.to_string();
    }
    if let Some(messages) = item.get("messages").and_then(Value::as_array) {
        for msg in messages.iter().rev() {
            if msg.get("role").and_then(Value::as_str) == Some("assistant") {
                let text = msg
                    .get("content")
                    .map(flatten_pi_tool_content)
                    .unwrap_or_default();
                if !text.trim().is_empty() {
                    return text;
                }
            }
        }
    }
    String::new()
}

fn pi_subagent_steps_and_preview(details: &Value) -> (Vec<String>, String) {
    let mut steps = Vec::new();
    let mut previews = Vec::new();
    if let Some(results) = details.get("results").and_then(Value::as_array) {
        for item in results {
            let agent = item
                .get("agent")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());
            if let Some(messages) = item.get("messages").and_then(Value::as_array) {
                for msg in messages {
                    if let Some(blocks) = msg.get("content").and_then(Value::as_array) {
                        for block in blocks {
                            if block.get("type").and_then(Value::as_str) == Some("toolCall") {
                                if let Some(tool_name) = block
                                    .get("name")
                                    .and_then(Value::as_str)
                                    .map(str::trim)
                                    .filter(|s| !s.is_empty())
                                {
                                    let label = match agent {
                                        Some(a) if results.len() > 1 => format!("{a}: {tool_name}"),
                                        _ => tool_name.to_string(),
                                    };
                                    if steps.last() != Some(&label) && steps.len() < 20 {
                                        steps.push(label);
                                    }
                                }
                            }
                        }
                    }
                }
            } else if let Some(a) = agent {
                let task = item
                    .get("task")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .unwrap_or_default();
                let label = if task.is_empty() {
                    a.to_string()
                } else {
                    format!("{a}: {}", task.chars().take(80).collect::<String>())
                };
                if steps.last() != Some(&label) && steps.len() < 20 {
                    steps.push(label);
                }
            }
            let out = pi_subagent_item_output(item);
            if !out.is_empty() {
                previews.push(match agent {
                    Some(a) if results.len() > 1 => format!("[{a}] {out}"),
                    _ => out,
                });
            }
        }
    }
    (steps, previews.join("\n\n"))
}

fn compact_pi_subagent_details(details: &Value) -> Value {
    let mut out = serde_json::Map::new();
    for key in ["mode", "asyncId"] {
        if let Some(val) = details
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            out.insert(key.to_string(), Value::String(val.to_string()));
        }
    }
    if let Some(results) = details.get("results").and_then(Value::as_array) {
        let compact_results: Vec<Value> = results
            .iter()
            .filter_map(|item| {
                let obj = item.as_object()?;
                let mut entry = serde_json::Map::new();
                for key in ["agent", "task", "model", "stopReason", "errorMessage"] {
                    if let Some(v) = obj.get(key).and_then(Value::as_str) {
                        entry.insert(key.to_string(), Value::String(v.to_string()));
                    }
                }
                if let Some(code) = obj.get("exitCode").and_then(Value::as_i64) {
                    entry.insert("exitCode".to_string(), json!(code));
                }
                if let Some(done) = obj.get("finished").and_then(Value::as_bool) {
                    entry.insert("finished".to_string(), json!(done));
                }
                let output = pi_subagent_item_output(item);
                if !output.is_empty() {
                    entry.insert(
                        "output".to_string(),
                        Value::String(output.chars().take(4000).collect()),
                    );
                }
                Some(Value::Object(entry))
            })
            .collect();
        if !compact_results.is_empty() {
            out.insert("results".to_string(), Value::Array(compact_results));
        }
    }
    Value::Object(out)
}

fn enrich_pi_subagent_input(args: Option<&Value>, details: &Value) -> Option<Value> {
    if !details.is_object() {
        return None;
    }
    let mut base = args.and_then(Value::as_object).cloned().unwrap_or_default();
    if !base.contains_key("model") {
        if let Some(results) = details.get("results").and_then(Value::as_array) {
            if results.len() == 1 {
                if let Some(model) = results[0]
                    .get("model")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    base.insert("model".to_string(), Value::String(model.to_string()));
                }
            }
        }
    }
    let compact = compact_pi_subagent_details(details);
    if compact.as_object().is_some_and(|m| !m.is_empty()) {
        base.insert("details".to_string(), compact);
    }
    Some(Value::Object(base))
}

fn pi_subagent_details_failed(details: &Value) -> bool {
    let Some(results) = details.get("results").and_then(Value::as_array) else {
        return false;
    };
    !results.is_empty()
        && results.iter().any(|item| {
            item.get("exitCode")
                .and_then(Value::as_i64)
                .is_some_and(|code| code != 0)
                || matches!(
                    item.get("stopReason").and_then(Value::as_str),
                    Some("error" | "aborted")
                )
        })
}

fn pi_async_subagent_status(state: Option<&str>) -> Option<&'static str> {
    match state.unwrap_or_default() {
        "running" | "pending" | "queued" | "in_progress" => Some("running"),
        "complete" | "completed" | "done" | "ok" | "succeeded" | "success" => Some("completed"),
        "failed" | "error" | "errored" => Some("failed"),
        "cancelled" | "canceled" | "aborted" | "stopped" | "interrupted" => Some("cancelled"),
        _ => None,
    }
}

fn emit_pi_async_subagent_widget(
    lines: &[Value],
    sink: &mut impl FnMut(UnifiedAgentEvent),
) -> bool {
    let mut handled = false;
    for line in lines {
        let Some(raw) = line
            .as_str()
            .and_then(|s| s.strip_prefix(PI_SUBAGENT_ASYNC_PREFIX))
        else {
            continue;
        };
        handled = true;
        let Ok(snapshot) = serde_json::from_str::<Value>(raw) else {
            continue;
        };
        let Some(runs) = snapshot.get("runs").and_then(Value::as_array) else {
            continue;
        };
        for run in runs {
            let Some(run_id) = run
                .get("id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            let mut steps = Vec::new();
            let mut children_settled = true;
            if let Some(children) = run.get("children").and_then(Value::as_array) {
                for child in children {
                    if child.get("kind").and_then(Value::as_str) != Some("step") {
                        continue;
                    }
                    let Some(agent) = child
                        .get("agent")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    else {
                        continue;
                    };
                    let step_status =
                        pi_async_subagent_status(child.get("state").and_then(Value::as_str));
                    if step_status == Some("running") {
                        children_settled = false;
                    }
                    if steps.len() < 20 {
                        steps.push(agent.to_string());
                    }
                }
            }
            let Some(mut status) =
                pi_async_subagent_status(run.get("state").and_then(Value::as_str))
            else {
                continue;
            };
            if status != "running" && !children_settled {
                status = "running";
            }
            let preview = ["summary", "output", "result", "error"]
                .into_iter()
                .find_map(|key| {
                    run.get(key)
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                })
                .unwrap_or_default()
                .to_string();
            sink(UnifiedAgentEvent::SubagentProgress {
                task_id: run_id.to_string(),
                status: status.to_string(),
                preview,
                steps,
            });
        }
    }
    handled
}

pub fn map_pi_rpc_event(value: &Value, sink: &mut dyn FnMut(UnifiedAgentEvent)) -> PiRpcOutcome {
    let obj = match value.as_object() {
        Some(o) => o,
        None => return PiRpcOutcome::Continue,
    };
    let kind = obj.get("type").and_then(|v| v.as_str()).unwrap_or("");

    match kind {
        "agent_start" => {}
        "agent_end" => return PiRpcOutcome::AgentEnd,
        "agent_settled" => return PiRpcOutcome::AgentSettled,
        "turn_start" => {}
        "turn_end" => {
            if let Some(message) = obj.get("message").and_then(|v| v.as_object()) {
                if let Some(usage) = message.get("usage").and_then(|v| v.as_object()) {
                    let field = |key: &str| usage.get(key).and_then(|v| v.as_u64()).unwrap_or(0);
                    // 实测 pi 的 usage 形状：
                    //   {"input":6571,"output":1578,"cacheRead":4096,"cacheWrite":0,
                    //    "reasoning":26,"totalTokens":12245}
                    // 对账 6571 + 1578 + 4096 = 12245 = totalTokens，说明：
                    //   * cacheRead/cacheWrite 与 input 并列，**必须**计入（实测 cacheRead 占 62%）
                    //   * `reasoning` 已含在 output 内，刻意**不读**，否则重复计数
                    let parts = CliUsageParts {
                        input: field("input"),
                        output: field("output"),
                        cache_read: field("cacheRead"),
                        cache_creation: field("cacheWrite"),
                        // cacheRead/cacheWrite 与 input **不相交**（上面的对账已证明：
                        // 三者相加恰等于 pi 自报的 totalTokens）。codex 相反，别照抄。
                        cache_included_in_input: false,
                        ..Default::default()
                    };
                    if parts.input > 0
                        || parts.output > 0
                        || parts.cache_read > 0
                        || parts.cache_creation > 0
                    {
                        sink(UnifiedAgentEvent::Usage {
                            usage: usage_from_parts(parts),
                        });
                    }
                }
                if message.get("stopReason").and_then(|v| v.as_str()) == Some("error") {
                    let message_text = message
                        .get("errorMessage")
                        .and_then(|v| v.as_str())
                        .unwrap_or("Pi agent error");
                    sink(UnifiedAgentEvent::Error {
                        message: message_text.to_string(),
                    });
                }
            }
        }
        "message_update" => {
            if let Some(tokens) = value
                .pointer("/usage/totalTokens")
                .and_then(Value::as_u64)
                .filter(|n| *n > 0)
            {
                // The stream repeats a cumulative request footprint. Billing arrives at turn_end.
                sink(UnifiedAgentEvent::Usage {
                    usage: crate::chat::model::ModelUsage {
                        context_tokens: Some(tokens),
                        ..Default::default()
                    },
                });
            }
            if let Some(ev) = obj.get("assistantMessageEvent").and_then(|v| v.as_object()) {
                let ev_type = ev.get("type").and_then(|v| v.as_str()).unwrap_or("");
                match ev_type {
                    "text_delta" => {
                        if let Some(delta) = ev.get("delta").and_then(|v| v.as_str()) {
                            sink(UnifiedAgentEvent::TextDelta {
                                delta: delta.to_string(),
                            });
                        }
                    }
                    "thinking_delta" => {
                        if let Some(delta) = ev.get("delta").and_then(|v| v.as_str()) {
                            sink(UnifiedAgentEvent::ThinkingDelta {
                                delta: delta.to_string(),
                            });
                        }
                    }
                    "error" if ev.get("reason").and_then(Value::as_str) != Some("aborted") => {
                        let message = ev
                            .get("error")
                            .and_then(|error| error.get("errorMessage"))
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|message| {
                                !message.is_empty() && !matches!(*message, "aborted" | "error")
                            });
                        if let Some(message) = message {
                            sink(UnifiedAgentEvent::Error {
                                message: message.to_owned(),
                            });
                        }
                    }
                    _ => {}
                }
            }
        }
        "message_end"
            if value["message"]["role"] == "assistant"
                && value["message"]["stopReason"] == "error" =>
        {
            let message = value["message"]["errorMessage"]
                .as_str()
                .map(str::trim)
                .filter(|text| !text.is_empty())
                .unwrap_or("Pi reported a model error.");
            sink(UnifiedAgentEvent::Error {
                message: message.to_owned(),
            });
        }
        "message_end"
            if value.pointer("/message/role").and_then(Value::as_str) == Some("custom")
                && value.pointer("/message/display").and_then(Value::as_bool) == Some(true) =>
        {
            if let Some(content) = value.pointer("/message/content") {
                let text = flatten_pi_tool_content(content);
                if !text.trim().is_empty() {
                    sink(UnifiedAgentEvent::StatusNote { text });
                }
            }
        }
        "tool_execution_start" => {
            let id = obj
                .get("toolCallId")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let name = obj
                .get("toolName")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let input = obj.get("args").cloned().unwrap_or(Value::Null);
            if !id.is_empty() && !name.is_empty() {
                sink(UnifiedAgentEvent::ToolUse { id, name, input });
            }
        }
        "tool_execution_update" => {
            let tool_use_id = obj.get("toolCallId").and_then(Value::as_str).unwrap_or("");
            let tool_name = obj.get("toolName").and_then(Value::as_str).unwrap_or("");
            let partial = obj.get("partialResult").unwrap_or(&Value::Null);
            let output = partial
                .get("content")
                .filter(|content| !content.is_null())
                .map(flatten_pi_tool_content)
                .unwrap_or_default();
            if !tool_use_id.is_empty() && tool_name == "subagent" {
                if let Some(details) = partial.get("details").filter(|v| v.is_object()) {
                    if let Some(input) = enrich_pi_subagent_input(obj.get("args"), details) {
                        sink(UnifiedAgentEvent::ToolInputUpdated {
                            tool_use_id: tool_use_id.to_string(),
                            input,
                        });
                    }
                    let (steps, details_preview) = pi_subagent_steps_and_preview(details);
                    let preview = if !output.is_empty() {
                        output.clone()
                    } else {
                        details_preview
                    };
                    if !steps.is_empty() || !preview.is_empty() {
                        sink(UnifiedAgentEvent::SubagentProgress {
                            task_id: tool_use_id.to_string(),
                            status: "running".to_string(),
                            preview,
                            steps,
                        });
                    }
                }
            }
            if !tool_use_id.is_empty() && !output.is_empty() {
                sink(UnifiedAgentEvent::ToolPartialOutput {
                    tool_use_id: tool_use_id.to_string(),
                    output,
                });
            }
        }
        "tool_execution_end" => {
            let tool_use_id = obj
                .get("toolCallId")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let tool_name = obj.get("toolName").and_then(Value::as_str).unwrap_or("");
            let result = &obj["result"];
            let mut content = result
                .get("content")
                .map(flatten_pi_tool_content)
                .unwrap_or_default();
            let structured_content = match tool_name {
                "bash" | "powershell" => result
                    .pointer("/details/exitCode")
                    .and_then(Value::as_i64)
                    .or_else(|| {
                        result
                            .pointer("/structuredContent/exit_code")
                            .and_then(Value::as_i64)
                    })
                    .map(|code| json!({"exitCode": code})),
                "edit" | "write" => result
                    .pointer("/details/patch")
                    .and_then(Value::as_str)
                    .map(|patch| json!({"diff": patch})),
                _ => None,
            }
            .or_else(|| {
                result
                    .get("structuredContent")
                    .filter(|value| value.is_object())
                    .cloned()
            });
            let mut is_error = obj
                .get("isError")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            if !tool_use_id.is_empty() && tool_name == "subagent" {
                if let Some(details) = result.get("details").filter(|v| v.is_object()) {
                    if let Some(input) = enrich_pi_subagent_input(obj.get("args"), details) {
                        sink(UnifiedAgentEvent::ToolInputUpdated {
                            tool_use_id: tool_use_id.clone(),
                            input,
                        });
                    }
                    let results_empty = details
                        .get("results")
                        .and_then(Value::as_array)
                        .is_none_or(Vec::is_empty);
                    if !is_error && results_empty {
                        if let Some(async_id) = details
                            .get("asyncId")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                        {
                            content = format!("started subagent {async_id}");
                        }
                    } else {
                        if !is_error && pi_subagent_details_failed(details) {
                            is_error = true;
                        }
                        if content.trim().is_empty() {
                            let (_, details_preview) = pi_subagent_steps_and_preview(details);
                            if !details_preview.is_empty() {
                                content = details_preview;
                            }
                        }
                    }
                }
            }
            if matches!(tool_name, "bash" | "powershell") {
                is_error |= structured_content
                    .as_ref()
                    .and_then(|data| data["exitCode"].as_i64())
                    .is_some_and(|code| code != 0);
            }
            if !tool_use_id.is_empty() {
                sink(UnifiedAgentEvent::ToolResult {
                    tool_use_id,
                    content,
                    structured_content,
                    is_error,
                });
            }
        }
        // start 只发状态行；CliCompacted 必须等 end，否则会插一条假分隔线。
        "compaction_start" => {
            sink(UnifiedAgentEvent::StatusNote {
                text: "Pi 正在压缩上下文…".to_string(),
            });
        }
        "compaction_end" => {
            if obj.get("aborted").and_then(Value::as_bool) == Some(true) {
                sink(UnifiedAgentEvent::StatusNote {
                    text: String::new(),
                });
            } else if let Some(result) = obj.get("result").and_then(|v| v.as_object()) {
                let reason = obj.get("reason").and_then(|v| v.as_str()).unwrap_or("");
                sink(UnifiedAgentEvent::CliCompacted {
                    trigger: if reason == "manual" {
                        "manual".to_string()
                    } else {
                        "auto".to_string()
                    },
                    pre_tokens: result.get("tokensBefore").and_then(|v| v.as_u64()),
                    post_tokens: result.get("estimatedTokensAfter").and_then(|v| v.as_u64()),
                    dropped_tokens: None,
                    duration_ms: None,
                });
            } else if let Some(err) = obj
                .get("errorMessage")
                .and_then(|v| v.as_str())
                .filter(|s| !s.trim().is_empty())
            {
                // 压缩失败不终止轮次（overflow 场景 pi 自己决定重试与否），只报状态行。
                sink(UnifiedAgentEvent::StatusNote {
                    text: format!("上下文压缩失败：{err}"),
                });
            } else {
                sink(UnifiedAgentEvent::StatusNote {
                    text: String::new(),
                });
            }
        }
        "extension_error" => {
            let message = obj
                .get("error")
                .and_then(|v| v.as_str())
                .unwrap_or("Extension error");
            let path = obj
                .get("extensionPath")
                .and_then(Value::as_str)
                .unwrap_or("Pi extension");
            let event = obj
                .get("event")
                .and_then(Value::as_str)
                .unwrap_or("unknown event");
            sink(UnifiedAgentEvent::StatusNote {
                text: format!("{path} · {event} · {message}"),
            });
        }
        // 结构化重试倒计时（与 claude `api_retry` 同一出口）：Pi 给了 `delayMs`，前端状态行据
        // `retryAtMs` 倒数，而不是一句静态的 `retry 2/3`。T3 同样展示 attempt / delay / 原因。
        "auto_retry_start" => {
            let attempt = obj
                .get("attempt")
                .and_then(|v| v.as_u64())
                .unwrap_or(1)
                .max(1);
            let max_attempts = obj
                .get("maxAttempts")
                .and_then(|v| v.as_u64())
                .unwrap_or(attempt)
                .max(attempt);
            let delay = obj.get("delayMs").and_then(Value::as_u64).unwrap_or(0);
            let reason = obj
                .get("errorMessage")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("Request failed");
            sink(UnifiedAgentEvent::RetryStatus {
                retry: crate::chat::protocol::ChatRetryStatusPayload {
                    attempt: attempt.min(u32::MAX as u64) as u32,
                    max_retries: max_attempts.min(u32::MAX as u64) as u32,
                    retry_at_ms: (chrono::Utc::now().timestamp_millis().max(0) as u64)
                        .saturating_add(delay),
                    reason: reason.chars().take(120).collect(),
                },
            });
        }
        "auto_retry_end" if obj.get("success").and_then(|v| v.as_bool()) == Some(false) => {
            let message = obj
                .get("finalError")
                .and_then(|v| v.as_str())
                .unwrap_or("Auto-retry exhausted");
            sink(UnifiedAgentEvent::Error {
                message: message.to_string(),
            });
        }
        "queue_update" => {}
        _ => {}
    }
    PiRpcOutcome::Continue
}

/// Pi extension dialog `timeout`（毫秒）：缺省或 0 = 不限时；负数 = 立即过期。
fn pi_dialog_deadline(timeout_ms: Option<i64>) -> Option<tokio::time::Instant> {
    match timeout_ms {
        None | Some(0) => None,
        Some(ms) => Some(tokio::time::Instant::now() + Duration::from_millis(ms.max(0) as u64)),
    }
}

fn extension_ui_tool_name(method: &str) -> Option<&'static str> {
    match method {
        "confirm" => Some("PiExtensionConfirm"),
        "select" => Some("PiExtensionSelect"),
        "input" => Some("PiExtensionInput"),
        "editor" => Some("PiExtensionEditor"),
        _ => None,
    }
}

async fn write_extension_ui_response<W>(
    stdin: &SharedPiWriter<W>,
    id: Value,
    result: Value,
) -> Result<(), String>
where
    W: AsyncWrite + Unpin,
{
    let mut payload = json!({ "type": "extension_ui_response", "id": id });
    if let (Some(payload), Some(result)) = (payload.as_object_mut(), result.as_object()) {
        for (key, value) in result {
            payload.insert(key.clone(), value.clone());
        }
    }
    write_rpc_value(stdin, &payload).await
}

async fn reject_extension_ui<W>(stdin: &SharedPiWriter<W>, raw: &Value) -> Result<(), String>
where
    W: AsyncWrite + Unpin,
{
    let Some(id) = raw.get("id").cloned() else {
        return Ok(());
    };
    if raw
        .get("method")
        .and_then(Value::as_str)
        .is_some_and(|method| FIRE_AND_FORGET.contains(&method))
    {
        return Ok(());
    }
    write_extension_ui_response(stdin, id, json!({ "cancelled": true })).await
}

async fn bridge_extension_ui<W>(
    stdin: &SharedPiWriter<W>,
    raw: &Value,
    approvals: Option<&mut crate::external_agents::session::live::ApprovalBridge>,
    cancel_check: &impl Fn() -> bool,
) -> Result<(), String>
where
    W: AsyncWrite + Unpin,
{
    let Some(id) = raw.get("id").cloned() else {
        return Ok(());
    };
    let Some(request_id) = id.as_str().map(str::to_string) else {
        return reject_extension_ui(stdin, raw).await;
    };
    let Some(method) = raw.get("method").and_then(Value::as_str) else {
        return reject_extension_ui(stdin, raw).await;
    };
    let Some(tool_name) = extension_ui_tool_name(method) else {
        return reject_extension_ui(stdin, raw).await;
    };
    let Some(bridge) = approvals else {
        return reject_extension_ui(stdin, raw).await;
    };

    let interaction_id = uuid::Uuid::new_v4().to_string();
    let ask = crate::external_agents::session::live::ApprovalAsk {
        interaction_id: interaction_id.clone(),
        tool_call_id: format!("pi-extension-ui-{request_id}"),
        tool_name: tool_name.to_string(),
        input: raw.clone(),
        requires_user_interaction: true,
        requires_manual_approval: false,
        permission_suggestions: None,
    };
    if bridge.requests.send(ask).await.is_err() {
        return reject_extension_ui(stdin, raw).await;
    }

    // Pi: missing / 0 = no timeout, negative = already expired (T3 adapter 同款)。之前缺省按
    // 300s 截断，用户慢一点作答就被静默取消。
    let deadline = pi_dialog_deadline(raw.get("timeout").and_then(Value::as_i64));
    let result = loop {
        if cancel_check() || deadline.is_some_and(|d| tokio::time::Instant::now() >= d) {
            break json!({ "cancelled": true });
        }
        match timeout(Duration::from_millis(200), bridge.decisions.recv()).await {
            Ok(Some(decision)) if decision.interaction_id == interaction_id => {
                break if decision.approved {
                    decision
                        .updated_input
                        .filter(Value::is_object)
                        .unwrap_or_else(|| json!({ "cancelled": true }))
                } else {
                    json!({ "cancelled": true })
                };
            }
            Ok(Some(_)) | Err(_) => continue,
            Ok(None) => break json!({ "cancelled": true }),
        }
    };
    write_extension_ui_response(stdin, id, result).await
}

async fn handle_pi_auxiliary_event<W>(
    value: &Value,
    stdin: &SharedPiWriter<W>,
    sink: &mut impl FnMut(UnifiedAgentEvent),
    approvals: Option<&mut crate::external_agents::session::live::ApprovalBridge>,
    pending_controls: Option<&PiControlWaiters>,
    cancel_check: &impl Fn() -> bool,
) -> Result<bool, String>
where
    W: AsyncWrite + Unpin,
{
    if value.get("type").and_then(Value::as_str) == Some("extension_ui_request") {
        let method = value
            .get("method")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if method == "notify" {
            if let Some(message) = value
                .get("message")
                .and_then(Value::as_str)
                .filter(|message| !message.trim().is_empty())
            {
                let level = value
                    .get("notifyType")
                    .and_then(Value::as_str)
                    .filter(|level| *level != "info")
                    .map(|level| format!("[{level}] "))
                    .unwrap_or_default();
                sink(UnifiedAgentEvent::StatusNote {
                    text: format!("{level}{message}"),
                });
            }
        } else if method == "setStatus" {
            static ANSI: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
                regex::Regex::new(
                    r"\x1b(?:\[[0-?]*[ -/]*[@-~]|\][^\x07\x1b]*(?:\x07|\x1b\\)|[ -/]*[@-_])",
                )
                .expect("ANSI escape pattern")
            });
            let text = value["statusText"].as_str().unwrap_or_default();
            sink(UnifiedAgentEvent::StatusNote {
                text: ANSI.replace_all(text, "").trim().to_owned(),
            });
        } else if method == "setWidget" {
            if let Some(lines) = value.get("widgetLines").and_then(Value::as_array) {
                let is_async_widget = emit_pi_async_subagent_widget(lines, sink)
                    || value.get("widgetKey").and_then(Value::as_str) == Some("subagent-async");
                if !is_async_widget {
                    if let Some(last) = lines
                        .iter()
                        .rev()
                        .find_map(Value::as_str)
                        .filter(|line| !line.starts_with(PI_SUBAGENT_ASYNC_PREFIX))
                    {
                        sink(UnifiedAgentEvent::StatusNote {
                            text: last.to_string(),
                        });
                    }
                }
            }
        }
        bridge_extension_ui(stdin, value, approvals, cancel_check).await?;
        return Ok(true);
    }
    if value.get("type").and_then(Value::as_str) != Some("response") {
        return Ok(false);
    }
    if let (Some(waiters), Some(id)) = (pending_controls, value.get("id").and_then(Value::as_str)) {
        if let Some(waiter) = waiters.lock().await.remove(id) {
            let succeeded = value.get("success").and_then(Value::as_bool) == Some(true);
            if succeeded {
                if value.get("command").and_then(Value::as_str) == Some("clear_queue") {
                    let texts = pi_cleared_queue_texts(value);
                    if !texts.is_empty() {
                        sink(UnifiedAgentEvent::QueuedTextsRestored { texts });
                    }
                }
                if let Some((kind, id, text)) = waiter.injection {
                    // A handled input is still accepted and must not be sent a second time.
                    if value.pointer("/data/disposition").and_then(Value::as_str) == Some("handled")
                    {
                        sink(UnifiedAgentEvent::StatusNote {
                            text: "Pi 扩展已处理这条消息，未加入模型消息队列。".to_string(),
                        });
                    }
                    match kind {
                        MessageInjectionKind::Steer => {
                            sink(UnifiedAgentEvent::UserSteer { id, text })
                        }
                        MessageInjectionKind::FollowUp => {
                            sink(UnifiedAgentEvent::UserFollowUp { id, text })
                        }
                    }
                }
            }
            let result = if succeeded {
                Ok(())
            } else {
                Err(value
                    .get("error")
                    .and_then(Value::as_str)
                    .unwrap_or("Pi rejected the control command")
                    .to_string())
            };
            let _ = waiter.completion.send(result);
            return Ok(true);
        }
    }
    Ok(false)
}

#[derive(Clone, Default)]
struct PiSelection {
    model: Option<String>,
    reasoning: Option<String>,
}

fn pi_selection_from_state(state: &Value) -> PiSelection {
    PiSelection {
        model: state
            .pointer("/model/provider")
            .and_then(Value::as_str)
            .zip(state.pointer("/model/id").and_then(Value::as_str))
            .map(|(provider, model)| format!("{provider}/{model}")),
        reasoning: state["thinkingLevel"].as_str().map(str::to_owned),
    }
}

fn normalize_pi_selection(value: Option<&str>) -> Option<&str> {
    value
        .map(str::trim)
        .filter(|value| !value.is_empty() && *value != "default")
}

fn pi_launch_selection(args: &[String]) -> PiSelection {
    let flag = |name: &str| {
        args.windows(2)
            .rev()
            .find(|pair| pair[0] == name)
            .and_then(|pair| normalize_pi_selection(Some(&pair[1])).map(str::to_string))
    };
    PiSelection {
        model: flag("--model"),
        reasoning: flag("--thinking"),
    }
}

fn pi_selection_commands(
    current: &PiSelection,
    defaults: &PiSelection,
    model: Option<&str>,
    reasoning: Option<&str>,
) -> Result<Vec<Value>, String> {
    let mut commands = Vec::new();
    let mut model_changed = false;
    let desired_model = normalize_pi_selection(model).or(defaults.model.as_deref());
    if let Some(model) = desired_model {
        if current.model.as_deref() != Some(model) {
            let (provider, model_id) = model.split_once('/').ok_or("Invalid Pi model id")?;
            if provider.trim().is_empty() || model_id.trim().is_empty() {
                return Err("Invalid Pi model id".to_string());
            }
            commands.push(json!({"type": "set_model", "provider": provider, "modelId": model_id}));
            model_changed = true;
        }
    }
    let desired_reasoning = normalize_pi_selection(reasoning)
        .or(defaults.reasoning.as_deref())
        .or_else(|| {
            model_changed
                .then_some(current.reasoning.as_deref())
                .flatten()
        });
    if let Some(reasoning) = desired_reasoning {
        // Pi RPC resets thinking level when switching models; re-apply the active level after `set_model`.
        if current.reasoning.as_deref() != Some(reasoning) || model_changed {
            commands.push(json!({"type": "set_thinking_level", "level": reasoning}));
        }
    }
    Ok(commands)
}

// A negative ack is authoritative and leaves the transport usable.
#[derive(Debug, PartialEq, Eq)]
enum PiSettingError {
    Rejected(String),
    Transport(String),
}

async fn wait_pi_setting_response<R, W>(
    reader: &mut tokio::io::Lines<BufReader<R>>,
    stdin: &SharedPiWriter<W>,
    payload: &Value,
    sink: &mut impl FnMut(UnifiedAgentEvent),
    mut approvals: Option<&mut crate::external_agents::session::live::ApprovalBridge>,
    pending_controls: &PiControlWaiters,
    cancel_check: &impl Fn() -> bool,
) -> Result<(), PiSettingError>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    use crate::external_agents::session::live::CANCELLED_SESSION_LOST;
    let reconnect = || {
        PiSettingError::Transport(crate::external_agents::session::acp::NEEDS_RECONNECT.to_string())
    };
    let cancelled = || PiSettingError::Transport(CANCELLED_SESSION_LOST.to_string());
    if cancel_check() {
        return Err(cancelled());
    }
    let wait = async {
        write_rpc_value(stdin, payload)
            .await
            .map_err(|_| reconnect())?;
        loop {
            if cancel_check() {
                return Err(cancelled());
            }
            let line = match timeout(Duration::from_millis(200), reader.next_line()).await {
                Ok(Ok(Some(line))) => line,
                Ok(_) => return Err(reconnect()),
                Err(_) => continue,
            };
            if line.trim().is_empty() {
                continue;
            }
            let Some(value) = decode_pi_frame(line.trim()).map_err(PiSettingError::Transport)?
            else {
                continue;
            };
            if value.get("type").and_then(Value::as_str) == Some("response")
                && value.get("id") == payload.get("id")
            {
                return if value.get("success").and_then(Value::as_bool) == Some(true) {
                    Ok(())
                } else {
                    let command = payload["type"].as_str().unwrap_or("setting");
                    let error = value["error"].as_str().unwrap_or("Pi rejected the setting");
                    Err(PiSettingError::Rejected(format!("Pi {command}: {error}")))
                };
            }
            if handle_pi_auxiliary_event(
                &value,
                stdin,
                sink,
                approvals.as_deref_mut(),
                Some(pending_controls),
                cancel_check,
            )
            .await
            .map_err(|_| reconnect())?
            {
                continue;
            }
            if value.get("type").and_then(Value::as_str) != Some("response") {
                map_pi_rpc_event(&value, &mut |event| {
                    // 设置发生在本次 prompt 之前，迟到的旧轮次用量不能记入本轮。
                    if !matches!(&event, UnifiedAgentEvent::Usage { .. }) {
                        sink(event);
                    }
                });
            }
        }
    };
    match timeout(Duration::from_secs(30), wait).await {
        Ok(Ok(())) => Ok(()),
        _ if cancel_check() => Err(cancelled()),
        Ok(Err(error)) => Err(error),
        Err(_) => Err(reconnect()),
    }
}

fn pi_context_usage_from_stats(response: &Value) -> Option<crate::chat::model::ModelUsage> {
    if response.get("success").and_then(Value::as_bool) != Some(true) {
        return None;
    }
    let context = response.pointer("/data/contextUsage")?;
    let context_tokens = context.get("tokens").and_then(Value::as_u64);
    let context_window_tokens = context
        .get("contextWindow")
        .and_then(Value::as_u64)
        .filter(|window| *window > 0);
    (context_tokens.is_some() || context_window_tokens.is_some()).then_some(
        crate::chat::model::ModelUsage {
            context_tokens,
            context_window_tokens,
            ..Default::default()
        },
    )
}

async fn collect_pi_context_stats<R, W>(
    reader: &mut tokio::io::Lines<BufReader<R>>,
    stdin: &SharedPiWriter<W>,
    sink: &mut impl FnMut(UnifiedAgentEvent),
    mut approvals: Option<&mut crate::external_agents::session::live::ApprovalBridge>,
    pending_controls: &PiControlWaiters,
    cancel_check: &impl Fn() -> bool,
) -> bool
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    // Unique ids prevent a timed-out response being mistaken for a later turn's snapshot.
    let id = format!("kivio-stats-{}", uuid::Uuid::new_v4());
    let request = json!({"id": id, "type": "get_session_stats"});
    let wait = async {
        write_rpc_value(stdin, &request).await.ok()?;
        loop {
            if cancel_check() {
                return None;
            }
            let line = match timeout(Duration::from_millis(200), reader.next_line()).await {
                Ok(Ok(Some(line))) => line,
                Ok(_) => return None,
                Err(_) => continue,
            };
            let Ok(value) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            if value.get("type").and_then(Value::as_str) == Some("response")
                && value.get("id") == request.get("id")
            {
                return Some((pi_context_usage_from_stats(&value), false));
            }
            if handle_pi_auxiliary_event(
                &value,
                stdin,
                sink,
                approvals.as_deref_mut(),
                Some(pending_controls),
                cancel_check,
            )
            .await
            .ok()?
            {
                continue;
            }
            if matches!(
                value.get("type").and_then(Value::as_str),
                Some(
                    "agent_start"
                        | "turn_start"
                        | "message_start"
                        | "auto_retry_start"
                        | "compaction_start"
                        | "auto_compaction_start"
                )
            ) {
                map_pi_rpc_event(&value, sink);
                return Some((None, true));
            }
            if value.get("type").and_then(Value::as_str) != Some("response") {
                map_pi_rpc_event(&value, sink);
            }
        }
    };
    if let Ok(Some((usage, resumed))) = timeout(Duration::from_secs(3), wait).await {
        if let Some(usage) = usage {
            sink(UnifiedAgentEvent::Usage { usage });
        }
        resumed
    } else {
        false
    }
}

fn decode_pi_frame(line: &str) -> Result<Option<Value>, String> {
    let Ok(value) = serde_json::from_str::<Value>(line) else {
        // Extensions may write ordinary console output to stdout.
        return Ok(None);
    };
    let Some(kind) = value
        .get("type")
        .and_then(Value::as_str)
        .filter(|kind| !kind.is_empty())
    else {
        return Ok(None);
    };
    if kind == "response"
        && (value
            .get("command")
            .and_then(Value::as_str)
            .is_none_or(str::is_empty)
            || value.get("success").and_then(Value::as_bool).is_none())
    {
        return Err("invalid Pi response envelope".into());
    }
    if kind == "agent_settled" && value.get("aborted").is_some_and(|flag| !flag.is_boolean()) {
        return Err("invalid Pi terminal event".into());
    }
    Ok(Some(value))
}

async fn run_pi_rpc_io<R, W>(
    delivery: &TurnDelivery,
    reader: &mut tokio::io::Lines<BufReader<R>>,
    stdin: &SharedPiWriter<W>,
    prompt: &str,
    images: &[crate::external_agents::attachments::ImageBlock],
    sink: &mut impl FnMut(UnifiedAgentEvent),
    approvals: Option<&mut crate::external_agents::session::live::ApprovalBridge>,
    pending_controls: Option<&PiControlWaiters>,
    cancel_check: impl Fn() -> bool,
    persistent: bool,
) -> Result<(), String>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    // 内建 /compact 必须发 type:compact，走 prompt 不会执行。`/compact <说明>` 带
    // `customInstructions`（T3 `parsePiCompactCommand` 同款）。
    let compact = parse_pi_compact(prompt);
    let manual_compact = compact.is_some();

    // pi-btw owns its sub-session and persists completed exchanges as custom session entries.
    // Official RPC says extension commands go out as an ordinary `prompt`; enable the card
    // adapter from the slash shape and only paint a card if a `btw-thread-entry` actually
    // arrives. Do not probe `get_commands` first — that stalls the prompt up to 3s and can
    // swallow leftover stdout from the resident session.
    let btw_command = if manual_compact {
        None
    } else {
        parse_pi_btw_command(prompt)
    };

    let payload = if let Some(instructions) = compact {
        let mut payload = json!({ "id": 1, "type": "compact" });
        if let Some(text) = instructions {
            payload["customInstructions"] = json!(text);
        }
        payload
    } else {
        let rpc_images = pi_rpc_images(images);
        let mut payload = json!({ "id": 1, "type": "prompt", "message": prompt });
        if !rpc_images.is_empty() {
            payload["images"] = Value::Array(rpc_images);
        }
        payload
    };
    delivery.mark_possibly_sent();
    write_rpc_value(stdin, &payload).await?;

    drain_pi_rpc_lines(
        reader,
        stdin,
        sink,
        approvals,
        pending_controls,
        cancel_check,
        btw_command.as_ref(),
        manual_compact,
        persistent,
    )
    .await
}

pub async fn run_pi_rpc_session(
    child: &mut Child,
    prompt: &str,
    _model: Option<&str>,
    mut sink: impl FnMut(UnifiedAgentEvent),
    cancel_check: impl Fn() -> bool,
) -> Result<(), String> {
    let stdin = Arc::new(Mutex::new(
        child
            .stdin
            .take()
            .ok_or_else(|| "stdin unavailable".to_string())?,
    ));
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| "stdout unavailable".to_string())?;
    let mut reader = BufReader::new(stdout).lines();
    let result = run_pi_rpc_io(
        &TurnDelivery::default(),
        &mut reader,
        &stdin,
        prompt,
        &[],
        &mut sink,
        None,
        None,
        cancel_check,
        false,
    )
    .await;
    if result.is_ok() || matches!(result.as_ref(), Err(err) if err == "cancelled") {
        let _ = child.start_kill();
    }
    result
}

#[cfg(test)]
async fn drain_pi_rpc_output<R, W>(
    stdout: R,
    stdin: &mut W,
    sink: &mut impl FnMut(UnifiedAgentEvent),
    cancel_check: impl Fn() -> bool,
) -> Result<(), String>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let mut reader = BufReader::new(stdout).lines();
    let stdin = Arc::new(Mutex::new(stdin));
    drain_pi_rpc_lines(
        &mut reader,
        &stdin,
        sink,
        None,
        None,
        cancel_check,
        None,
        false,
        false,
    )
    .await
}

#[derive(Default)]
struct PiMessageBlocks {
    thinking: std::collections::BTreeMap<u64, String>,
    // The item ID survives duplicate starts so Kivio can replace the preview in place.
    text: std::collections::BTreeMap<u64, (String, String)>,
    next_text_id: u64,
}

impl PiMessageBlocks {
    fn handle(&mut self, value: &Value, sink: &mut dyn FnMut(UnifiedAgentEvent)) -> bool {
        let event = &value["assistantMessageEvent"];
        let Some(index) = event["contentIndex"].as_u64() else {
            return false;
        };
        match event["type"].as_str() {
            Some("thinking_start") => {
                self.thinking.insert(index, String::new());
            }
            Some("thinking_delta") => {
                let Some(text) = self.thinking.get_mut(&index) else {
                    return false;
                };
                text.push_str(event["delta"].as_str().unwrap_or_default());
            }
            Some("thinking_end") => {
                if let Some(text) = self.thinking.remove(&index) {
                    Self::emit_thinking(
                        event["content"].as_str().map(str::to_owned).unwrap_or(text),
                        sink,
                    );
                }
                if self.thinking.is_empty() {
                    for (id, deferred) in self.text.values_mut() {
                        Self::emit_text(id, std::mem::take(deferred), sink);
                    }
                }
            }
            Some("text_start") => {
                if let Some((id, deferred)) = self.text.get_mut(&index) {
                    deferred.clear();
                    sink(UnifiedAgentEvent::TextItemCompleted {
                        id: id.clone(),
                        text: String::new(),
                        phase: None,
                    });
                } else {
                    self.next_text_id += 1;
                    self.text.insert(
                        index,
                        (format!("pi-text-{}", self.next_text_id), String::new()),
                    );
                }
            }
            Some("text_delta") => {
                let Some((id, deferred)) = self.text.get_mut(&index) else {
                    return false;
                };
                let delta = event["delta"].as_str().unwrap_or_default();
                if self.thinking.is_empty() {
                    Self::emit_text(id, delta.to_owned(), sink);
                } else {
                    deferred.push_str(delta);
                }
            }
            Some("text_end") => {
                if let Some((id, deferred)) = self.text.remove(&index) {
                    if let Some(text) = event["content"].as_str() {
                        self.flush_thinking(sink);
                        sink(UnifiedAgentEvent::TextItemCompleted {
                            id,
                            text: text.to_owned(),
                            phase: None,
                        });
                    } else {
                        Self::emit_text(&id, deferred, sink);
                    }
                }
            }
            _ => return false,
        }
        true
    }

    fn emit_text(id: &str, delta: String, sink: &mut dyn FnMut(UnifiedAgentEvent)) {
        if !delta.is_empty() {
            sink(UnifiedAgentEvent::TextItemDelta {
                id: id.to_owned(),
                delta,
                phase: None,
            });
        }
    }

    fn emit_thinking(delta: String, sink: &mut dyn FnMut(UnifiedAgentEvent)) {
        if !delta.is_empty() {
            sink(UnifiedAgentEvent::ThinkingDelta { delta });
        }
    }

    fn flush_thinking(&mut self, sink: &mut dyn FnMut(UnifiedAgentEvent)) {
        for text in std::mem::take(&mut self.thinking).into_values() {
            Self::emit_thinking(text, sink);
        }
    }

    fn flush(&mut self, sink: &mut dyn FnMut(UnifiedAgentEvent)) {
        self.flush_thinking(sink);
        for (id, deferred) in std::mem::take(&mut self.text).into_values() {
            Self::emit_text(&id, deferred, sink);
        }
    }
}

async fn drain_pi_rpc_lines<R, W>(
    reader: &mut tokio::io::Lines<BufReader<R>>,
    stdin: &SharedPiWriter<W>,
    sink: &mut impl FnMut(UnifiedAgentEvent),
    mut approvals: Option<&mut crate::external_agents::session::live::ApprovalBridge>,
    pending_controls: Option<&PiControlWaiters>,
    cancel_check: impl Fn() -> bool,
    btw_command: Option<&PiBtwCommand>,
    // 本次发出的是 `{"type":"compact"}` 而非 prompt：compact RPC 不产生 agent_end，
    // 以它的 response 作为轮次终点。
    manual_compact: bool,
    // Persistent actors keep stdin/stdout open across turns and finish on `agent_settled`.
    persistent: bool,
) -> Result<(), String>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    // 每次 drain 对应一次 Kivio prompt；Pi 的 turn_end 则对应单次模型请求。
    let mut turn_usage = crate::chat::model::ModelUsage::default();
    let mut last_live_tokens = None;
    let mut sink = |event| match event {
        UnifiedAgentEvent::Usage { usage } if usage.total_tokens.is_some() => {
            for (total, request) in [
                (&mut turn_usage.input_tokens, usage.input_tokens),
                (&mut turn_usage.output_tokens, usage.output_tokens),
                (&mut turn_usage.total_tokens, usage.total_tokens),
                (
                    &mut turn_usage.cached_input_tokens,
                    usage.cached_input_tokens,
                ),
                (
                    &mut turn_usage.cache_creation_input_tokens,
                    usage.cache_creation_input_tokens,
                ),
                (&mut turn_usage.reasoning_tokens, usage.reasoning_tokens),
            ] {
                if let Some(request) = request {
                    *total = Some(total.unwrap_or(0).saturating_add(request));
                }
            }
            turn_usage.context_tokens = usage.total_tokens;
            last_live_tokens = turn_usage.context_tokens;
            sink(UnifiedAgentEvent::Usage {
                usage: turn_usage.clone(),
            });
        }
        UnifiedAgentEvent::Usage { usage } => {
            if usage.context_window_tokens.is_some() || usage.context_tokens != last_live_tokens {
                last_live_tokens = usage.context_tokens;
                sink(UnifiedAgentEvent::Usage { usage });
            }
        }
        event @ UnifiedAgentEvent::CliCompacted { post_tokens, .. } => {
            last_live_tokens = post_tokens;
            sink(event);
        }
        event => sink(event),
    };
    let mut agent_ended = false;
    let mut btw_entries_requested = false;
    let mut btw_entry_emitted = false;
    let mut settled_with_pending_entries = false;
    // 本轮是否已从 compaction_end 事件发出 CliCompacted（事件是首选的唯一来源）。
    // 手动 compact 时若 response 先于/代替事件到达，由 response 兜底合成，靠这个
    // 标志保证两个来源不重复发（重复 = 前端两条分隔线 + 边界计数翻倍）。
    let mut compaction_emitted = false;
    let mut manual_compact_abort_deadline = None;
    let mut message_blocks = PiMessageBlocks::default();
    // Pi emits the failed turn before it announces whether an automatic retry will follow.
    // Defer fatal errors until the final agent_end; otherwise a recovered retry still leaves
    // Kivio's turn permanently marked as failed.
    let mut pending_error: Option<String> = None;
    // Special RPC commands can finish on their response while Pi still flushes a late
    // `agent_settled`. A reused reader must not let that stale boundary finish the next prompt.
    let mut current_turn_seen = false;
    // A handled input starts no run. Keep waiting only if the extension already started
    // independent work, or /btw still needs its persisted entry for display.
    let mut prompt_handled = false;
    let mut run_started = false;
    let mut run_aborted = false;
    // agent_end 后等待 pi flush + 自行退出的宽限期。带 --session-id 时 pi 收尾要落盘会话，
    // 可能不再因 stdin EOF 立即退出——宽限期一到就主动 break，不再无限等 EOF（否则 UI 转圈不止）。
    let mut ended_at: Option<std::time::Instant> = None;
    const AGENT_END_GRACE: Duration = Duration::from_secs(3);
    const MANUAL_COMPACT_ABORT_GRACE: Duration = Duration::from_secs(5);

    loop {
        if cancel_check() {
            if manual_compact {
                manual_compact_abort_deadline.get_or_insert_with(|| {
                    tokio::time::Instant::now() + MANUAL_COMPACT_ABORT_GRACE
                });
            } else if !persistent {
                return Err("cancelled".to_owned());
            }
        }
        if manual_compact_abort_deadline
            .is_some_and(|deadline| tokio::time::Instant::now() >= deadline)
        {
            sink(UnifiedAgentEvent::StatusNote {
                text: String::new(),
            });
            if compaction_emitted {
                break;
            }
            return Err(crate::external_agents::session::live::CANCELLED_SESSION_LOST.into());
        }
        if !persistent {
            if let Some(since) = ended_at {
                if since.elapsed() > AGENT_END_GRACE {
                    break;
                }
            }
        }

        let line = match timeout(Duration::from_millis(200), reader.next_line()).await {
            Ok(Ok(Some(line))) => line,
            Ok(Ok(None)) if persistent => {
                if manual_compact && compaction_emitted {
                    break;
                }
                if let Some(message) = pending_error.take() {
                    return Err(message);
                }
                let error = if manual_compact
                    && (cancel_check() || manual_compact_abort_deadline.is_some())
                {
                    crate::external_agents::session::live::CANCELLED_SESSION_LOST
                } else {
                    "Pi RPC process exited before agent_settled"
                };
                return Err(error.to_owned());
            }
            Ok(Ok(None)) => break,
            Ok(Err(e)) => return Err(e.to_string()),
            Err(_) => continue,
        };
        if line.trim().is_empty() {
            continue;
        }
        let Some(value) = decode_pi_frame(line.trim())? else {
            continue;
        };

        // One-shot callers only drain shutdown events after `agent_end`, but Pi 1.1's
        // final settlement still carries the authoritative cancellation result.
        // Persistent actors also consume retry/compaction/queued continuations.
        if agent_ended && !persistent {
            if value.get("type").and_then(Value::as_str) == Some("agent_settled") {
                run_aborted = value.get("aborted").and_then(Value::as_bool) == Some(true);
                break;
            }
            continue;
        }

        if matches!(
            value.get("type").and_then(Value::as_str),
            Some(
                "agent_start"
                    | "turn_start"
                    | "message_start"
                    | "compaction_start"
                    | "auto_retry_start"
            )
        ) {
            run_started = true;
        }

        if !current_turn_seen {
            let kind = value
                .get("type")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let response_is_pending_control = if kind == "response" {
                match (pending_controls, value.get("id").and_then(Value::as_str)) {
                    (Some(waiters), Some(id)) => waiters.lock().await.contains_key(id),
                    _ => false,
                }
            } else {
                false
            };
            current_turn_seen = matches!(
                kind,
                "agent_start" | "turn_start" | "message_start" | "compaction_start"
            ) || response_is_pending_control
                || (kind == "response"
                    && value.get("command").and_then(Value::as_str) == Some("prompt")
                    && value.get("id").and_then(Value::as_i64) == Some(1));
        }
        if persistent && agent_ended {
            let kind = value
                .get("type")
                .and_then(Value::as_str)
                .unwrap_or_default();
            if matches!(
                kind,
                "agent_start"
                    | "turn_start"
                    | "message_start"
                    | "auto_retry_start"
                    | "compaction_start"
                    | "auto_compaction_start"
            ) {
                agent_ended = false;
                ended_at = None;
            }
        }
        if value.get("type").and_then(Value::as_str) == Some("entry_appended") {
            if let (Some(command), Some(entry)) = (btw_command, value.get("entry")) {
                if let Some(question) = command.question.as_deref() {
                    if let Some((started, completed)) = pi_btw_entry_events(entry, question) {
                        sink(started);
                        sink(completed);
                        btw_entry_emitted = true;
                    }
                }
            }
            continue;
        }

        if handle_pi_auxiliary_event(
            &value,
            stdin,
            &mut sink,
            approvals.as_deref_mut(),
            pending_controls,
            &cancel_check,
        )
        .await?
        {
            continue;
        }

        if value.get("type").and_then(Value::as_str) == Some("response") {
            if value.get("id").and_then(Value::as_str).is_some_and(|id| {
                id.starts_with("kivio-control-") || id.starts_with("kivio-stats-")
            }) {
                continue;
            }
            if value.get("id").and_then(Value::as_str) == Some(BTW_ENTRIES_REQUEST_ID) {
                if !btw_entries_requested {
                    continue;
                }
                let mut painted = false;
                if value.get("success").and_then(Value::as_bool) == Some(true) {
                    if let Some(command) = btw_command {
                        if let Some((started, completed)) =
                            pi_btw_entry_events_from_response(&value, command)
                        {
                            sink(started);
                            sink(completed);
                            btw_entry_emitted = true;
                            painted = true;
                        }
                    }
                }
                btw_entries_requested = false;
                if settled_with_pending_entries && !run_started && !cancel_check() {
                    if let Some(waiters) = pending_controls {
                        if collect_pi_context_stats(
                            reader,
                            stdin,
                            &mut sink,
                            approvals.as_deref_mut(),
                            waiters,
                            &cancel_check,
                        )
                        .await
                        {
                            settled_with_pending_entries = false;
                            agent_ended = false;
                            run_started = true;
                            continue;
                        }
                    }
                    settled_with_pending_entries = false;
                }
                if painted {
                    if persistent {
                        break;
                    }
                    agent_ended = true;
                    ended_at = Some(std::time::Instant::now());
                    shutdown_rpc_writer(stdin).await;
                }
                if prompt_handled && !run_started {
                    break;
                }
                continue;
            }
            if value.get("id").is_some_and(|id| id != &json!(1))
                || !matches!(
                    value.get("command").and_then(Value::as_str),
                    Some("prompt" | "compact")
                )
            {
                continue;
            }
            let compact_response = manual_compact && value["command"] == "compact";
            let success = value["success"].as_bool();
            if compact_response
                && success != Some(true)
                && !compaction_emitted
                && (manual_compact_abort_deadline.is_some() || cancel_check())
            {
                sink(UnifiedAgentEvent::StatusNote {
                    text: String::new(),
                });
                return Err("cancelled".into());
            }
            if success == Some(false) && !(compact_response && compaction_emitted) {
                let err = value["error"]
                    .as_str()
                    .unwrap_or("Pi rejected the request")
                    .to_owned();
                return Err(err);
            }
            // compact RPC 没有 agent_end；事件缺席时从 response 兜底，且只发一条。
            if compact_response {
                if !compaction_emitted {
                    let data = value.get("data").and_then(|v| v.as_object());
                    let field = |key: &str| data.and_then(|d| d.get(key)).and_then(|v| v.as_u64());
                    sink(UnifiedAgentEvent::CliCompacted {
                        trigger: "manual".to_string(),
                        pre_tokens: field("tokensBefore"),
                        post_tokens: field("estimatedTokensAfter"),
                        dropped_tokens: None,
                        duration_ms: None,
                    });
                    compaction_emitted = true;
                }
                if persistent {
                    if let Some(waiters) = pending_controls {
                        // Pi may send a late copy of the compact boundary while stats
                        // are in flight. Keep its updated count without a second divider.
                        let resumed = collect_pi_context_stats(
                            reader,
                            stdin,
                            &mut |event| match event {
                                UnifiedAgentEvent::CliCompacted { post_tokens, .. } => {
                                    if let Some(tokens) = post_tokens {
                                        sink(UnifiedAgentEvent::Usage {
                                            usage: crate::chat::model::ModelUsage {
                                                context_tokens: Some(tokens),
                                                ..Default::default()
                                            },
                                        });
                                    }
                                }
                                other => sink(other),
                            },
                            approvals.as_deref_mut(),
                            waiters,
                            &cancel_check,
                        )
                        .await;
                        if resumed {
                            run_started = true;
                            agent_ended = false;
                            continue;
                        }
                    }
                    break;
                }
                agent_ended = true;
                ended_at = Some(std::time::Instant::now());
                shutdown_rpc_writer(stdin).await;
                continue;
            }
            if !btw_entries_requested
                && value.get("command").and_then(Value::as_str) == Some("prompt")
            {
                prompt_handled = value.get("id").and_then(Value::as_i64) == Some(1)
                    && value.pointer("/data/disposition").and_then(Value::as_str)
                        == Some("handled");
                if let Some(command) = btw_command {
                    if command.question.is_some() && !btw_entry_emitted {
                        let request = json!({
                            "id": BTW_ENTRIES_REQUEST_ID,
                            "type": "get_entries",
                        });
                        write_rpc_value(stdin, &request).await?;
                        btw_entries_requested = true;
                    }
                }
            }
            if prompt_handled && !run_started && !btw_entries_requested {
                break;
            }
            continue;
        }

        let kind = value["type"].as_str().unwrap_or_default();
        if (kind == "auto_retry_end" && value["success"] == true)
            || (kind == "compaction_end" && value["willRetry"] == true)
        {
            pending_error = None;
        }
        if manual_compact && kind == "compaction_end" && value["aborted"] == true {
            manual_compact_abort_deadline
                .get_or_insert_with(|| tokio::time::Instant::now() + MANUAL_COMPACT_ABORT_GRACE);
        }
        if kind == "message_update" && message_blocks.handle(&value, &mut sink) {
            if let Some(tokens) = value
                .pointer("/usage/totalTokens")
                .and_then(Value::as_u64)
                .filter(|tokens| *tokens > 0)
            {
                sink(UnifiedAgentEvent::Usage {
                    usage: crate::chat::model::ModelUsage {
                        context_tokens: Some(tokens),
                        ..Default::default()
                    },
                });
            }
            continue;
        }
        if matches!(
            kind,
            "message_end" | "turn_end" | "tool_execution_start" | "agent_end" | "agent_settled"
        ) {
            message_blocks.flush(&mut sink);
        }

        // 旧轮次的迟到事件可能留在复用的 stdout 中，不能计入尚未开始的 prompt。
        if persistent
            && !run_started
            && value.get("type").and_then(Value::as_str) == Some("turn_end")
        {
            continue;
        }

        let outcome = map_pi_rpc_event(&value, &mut |event| match event {
            UnifiedAgentEvent::Error { message } => {
                if pending_error.is_none() || kind == "turn_end" && message != "Pi agent error" {
                    pending_error = Some(message);
                }
            }
            event @ UnifiedAgentEvent::CliCompacted { .. } => {
                compaction_emitted = true;
                sink(event);
            }
            other => sink(other),
        });
        match outcome {
            PiRpcOutcome::AgentSettled => {
                if persistent && !current_turn_seen {
                    continue;
                }
                run_aborted = value.get("aborted").and_then(Value::as_bool) == Some(true);
                run_started = false;
                if run_aborted {
                    pending_error = None;
                }
                if btw_entries_requested {
                    settled_with_pending_entries = persistent && !run_aborted;
                    continue;
                }
                if let Some(message) = pending_error.take() {
                    sink(UnifiedAgentEvent::Error { message });
                }
                if persistent && !run_aborted && !cancel_check() {
                    if let Some(waiters) = pending_controls {
                        if collect_pi_context_stats(
                            reader,
                            stdin,
                            &mut sink,
                            approvals.as_deref_mut(),
                            waiters,
                            &cancel_check,
                        )
                        .await
                        {
                            agent_ended = false;
                            run_started = true;
                            continue;
                        }
                    }
                }
                break;
            }
            PiRpcOutcome::AgentEnd => {
                // AgentSession emits agent_end for each failed attempt. `willRetry: true` means its
                // backoff/continuation state machine is still active, so keep both pipes open.
                if value.get("willRetry").and_then(|v| v.as_bool()) == Some(true) {
                    continue;
                }
                agent_ended = true;
                ended_at = Some(std::time::Instant::now());
                if !persistent {
                    if let Some(message) = pending_error.take() {
                        sink(UnifiedAgentEvent::Error { message });
                    }
                    // One-shot mode closes stdin so Pi can flush and exit. Persistent mode keeps
                    // both pipes alive and waits for the higher-level `agent_settled` boundary.
                    shutdown_rpc_writer(stdin).await;
                }
            }
            PiRpcOutcome::Continue => {}
        }
    }

    if let Some(message) = pending_error {
        sink(UnifiedAgentEvent::Error { message });
    }

    if !(manual_compact && compaction_emitted) && (run_aborted || (persistent && cancel_check())) {
        Err("cancelled".to_string())
    } else {
        Ok(())
    }
}

fn persistent_session_args(
    args: &[String],
    resume_native: Option<&str>,
) -> Result<(Vec<String>, String, bool), String> {
    let mut effective_args = args.to_vec();
    let resume_native = resume_native.map(str::trim).filter(|id| !id.is_empty());
    if let Some(id) = resume_native {
        if let Some(index) = effective_args.iter().position(|arg| arg == "--session-id") {
            if index + 1 < effective_args.len() {
                effective_args[index + 1] = id.to_string();
            } else {
                effective_args.push(id.to_string());
            }
        } else {
            effective_args.push("--session-id".to_string());
            effective_args.push(id.to_string());
        }
    }
    let session_id = effective_args
        .windows(2)
        .find(|pair| pair[0] == "--session-id")
        .map(|pair| pair[1].clone())
        .ok_or_else(|| "Pi persistent session requires --session-id".to_string())?;
    Ok((effective_args, session_id, resume_native.is_some()))
}

/// Pi `--session-id` is create-or-resume. Claiming `resumed` from the id alone would send only
/// the latest user message into a blank native session after the JSONL was deleted.
pub fn is_missing_pi_session_error(err: &str) -> bool {
    let lower = err.to_ascii_lowercase();
    (lower.contains("pi session")
        || lower.contains("pi rpc")
        || lower.contains("--session-id")
        || lower.contains("native session"))
        && (lower.contains("not found")
            || lower.contains("no such session")
            || lower.contains("unknown session")
            || lower.contains("is gone"))
}

/// Pi 自己的查找顺序（T3 `resolvePiSessionsDir` 同款）：`PI_CODING_AGENT_SESSION_DIR` →
/// `PI_CODING_AGENT_DIR/sessions` → `~/.pi/agent/sessions`。Kivio 注入给子进程的 env
/// （供应商 / 手填）优先于宿主进程 env。写死 `~/.pi` 会把真实续接误判成新会话。
fn pi_sessions_root() -> Option<PathBuf> {
    let injected = crate::external_agents::overrides::env_for("pi");
    let env = |key: &str| {
        injected
            .get(key)
            .cloned()
            .or_else(|| std::env::var(key).ok())
    };
    let home = directories::BaseDirs::new()?.home_dir().to_path_buf();
    Some(resolve_pi_sessions_root(env, &home))
}

fn resolve_pi_sessions_root(env: impl Fn(&str) -> Option<String>, home: &Path) -> PathBuf {
    let nonempty = |key: &str| {
        env(key)
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
    };
    if let Some(dir) = nonempty("PI_CODING_AGENT_SESSION_DIR") {
        return PathBuf::from(dir);
    }
    nonempty("PI_CODING_AGENT_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".pi").join("agent"))
        .join("sessions")
}

/// Pi CLI encodes cwd as `--${resolved.replace(/^[/\\]/, "").replace(/[/\\:]/g, "-")}--`.
pub(in crate::external_agents) fn encode_pi_session_cwd(cwd: &Path) -> String {
    let text = cwd.to_string_lossy();
    let text = text.strip_prefix(r"\\?\").unwrap_or(text.as_ref());
    let stripped = text.trim_start_matches(['/', '\\']);
    format!("--{}--", stripped.replace(['/', '\\', ':'], "-"))
}

fn pi_jsonl_matches_session(path: &Path, session_id: &str) -> bool {
    let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
        return false;
    };
    if name == format!("{session_id}.jsonl") || name.ends_with(&format!("_{session_id}.jsonl")) {
        return true;
    }
    name == "session.jsonl"
        && path
            .parent()
            .and_then(|parent| parent.file_name())
            .and_then(|name| name.to_str())
            == Some(session_id)
}

fn pi_native_session_present_in(
    sessions_root: &Path,
    session_id: &str,
    cwd: Option<&Path>,
) -> bool {
    let session_id = session_id.trim();
    if session_id.is_empty() {
        return false;
    }
    let mut dirs = Vec::new();
    if let Some(cwd) = cwd {
        dirs.push(sessions_root.join(encode_pi_session_cwd(cwd)));
        if let Ok(canon) = cwd.canonicalize() {
            let encoded = sessions_root.join(encode_pi_session_cwd(&canon));
            if !dirs.iter().any(|dir| dir == &encoded) {
                dirs.push(encoded);
            }
        }
    }
    dirs.push(sessions_root.to_path_buf());
    dirs.push(sessions_root.join(session_id));
    dirs.dedup();
    for dir in dirs {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        if entries.flatten().any(|entry| {
            let path = entry.path();
            path.is_file() && pi_jsonl_matches_session(&path, session_id)
        }) {
            return true;
        }
    }
    false
}

fn pi_native_session_present(session_id: &str, cwd: &Path) -> bool {
    pi_sessions_root()
        .is_some_and(|root| pi_native_session_present_in(&root, session_id, Some(cwd)))
}

fn pi_resume_is_live(bin: &Path, session_id: &str, cwd: &Path) -> bool {
    // WSL Pi 把 JSONL 写在 Linux `$HOME/.pi`；Windows 的 `~/.pi` 探测看不见它。
    // 此时信任落盘的 native id，避免每次重连都被当成空白会话、把整段历史再灌进已续上的 JSONL。
    crate::external_agents::wsl::is_wsl_target(bin) || pi_native_session_present(session_id, cwd)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PiRegenerateUserMessage {
    pub content: String,
    pub timestamp: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PiRegenerateFork {
    pub session_id: String,
    pub session_path: Option<String>,
    pub forked: bool,
    pub needs_root_prompt: bool,
}

fn pi_entry_parent_id(entry: &Value) -> Option<&str> {
    entry
        .get("parentId")
        .or_else(|| entry.get("parent_id"))
        .and_then(Value::as_str)
        .filter(|id| !id.trim().is_empty())
}

fn pi_entry_timestamp(entry: &Value) -> Option<i64> {
    entry
        .get("timestamp")
        .and_then(Value::as_str)
        .and_then(|value| chrono::DateTime::parse_from_rfc3339(value).ok())
        .map(|value| value.timestamp())
}

fn pi_user_entry_text(entry: &Value) -> Option<String> {
    let message = entry.get("message")?;
    (entry.get("type").and_then(Value::as_str) == Some("message")
        && message.get("role").and_then(Value::as_str) == Some("user"))
    .then(|| flatten_pi_tool_content(message.get("content").unwrap_or(&Value::Null)))
}

fn pi_prompt_matches(entry_text: &str, visible_text: &str) -> bool {
    super::native_prompt_matches(entry_text, visible_text)
}

pub(in crate::external_agents) fn active_pi_branch<'a>(
    entries: &'a [Value],
    leaf_id: &str,
) -> Result<Vec<&'a Value>, String> {
    let by_id: HashMap<&str, &Value> = entries
        .iter()
        .filter_map(|entry| {
            entry
                .get("id")
                .and_then(Value::as_str)
                .map(|id| (id, entry))
        })
        .collect();
    let mut branch = Vec::new();
    let mut cursor = Some(leaf_id);
    let mut seen = std::collections::HashSet::new();
    while let Some(id) = cursor {
        if !seen.insert(id) {
            return Err("Pi 原生会话树包含循环".to_string());
        }
        let entry = by_id
            .get(id)
            .copied()
            .ok_or_else(|| format!("Pi 原生会话活动分支缺少 entry {id}"))?;
        branch.push(entry);
        cursor = pi_entry_parent_id(entry);
    }
    branch.reverse();
    Ok(branch)
}

fn select_pi_regenerate_entry<'a>(
    entries: &'a [Value],
    leaf_id: Option<&str>,
    visible_users: &[PiRegenerateUserMessage],
) -> Result<Option<&'a Value>, String> {
    let target = visible_users
        .last()
        .ok_or_else(|| "Kivio 中没有可重新生成的用户消息".to_string())?;
    let active_users: Vec<&Value> = match leaf_id {
        Some(leaf_id) => active_pi_branch(entries, leaf_id)?
            .into_iter()
            .filter(|entry| pi_user_entry_text(entry).is_some())
            .collect(),
        None => Vec::new(),
    };

    // A failed send can leave the Kivio user bubble on screen before Pi accepted that prompt.
    // In that case Pi is already positioned immediately before the visible target: submitting it
    // directly is the correct retry, while forking would either fail or rewind one turn too far.
    let visible_prefix = &visible_users[..visible_users.len() - 1];
    let prefix_matches = active_users.len() == visible_prefix.len()
        && active_users
            .iter()
            .zip(visible_prefix)
            .all(|(entry, visible)| {
                visible.content.trim().is_empty()
                    || pi_user_entry_text(entry)
                        .as_deref()
                        .is_some_and(|text| pi_prompt_matches(text, &visible.content))
            });
    if prefix_matches {
        return Ok(None);
    }

    // Normal conversations share the same user-message prefix. Select by ordinal so editing the
    // visible target before regenerating still rewinds the original native turn. This also handles
    // old buggy builds that appended duplicate regenerate prompts after the target.
    let target_index = visible_users.len() - 1;
    let shared_prefix_matches = active_users.len() >= visible_users.len()
        && active_users[..target_index]
            .iter()
            .zip(visible_prefix)
            .all(|(entry, visible)| {
                visible.content.trim().is_empty()
                    || pi_user_entry_text(entry)
                        .as_deref()
                        .is_some_and(|text| pi_prompt_matches(text, &visible.content))
            });
    if shared_prefix_matches {
        return Ok(Some(active_users[target_index]));
    }

    // Older Kivio builds could append a regenerate prompt without moving Pi's leaf, leaving
    // extra native user entries that are absent from the visible timeline. Match the target text
    // on the active branch and use its original timestamp to prefer the real visible turn over
    // those later duplicate prompts.
    let mut matches: Vec<&Value> = active_users
        .iter()
        .copied()
        .filter(|entry| {
            pi_user_entry_text(entry)
                .as_deref()
                .is_some_and(|text| pi_prompt_matches(text, &target.content))
        })
        .collect();
    if !matches.is_empty() {
        matches.sort_by_key(|entry| {
            pi_entry_timestamp(entry)
                .map(|timestamp| timestamp.abs_diff(target.timestamp))
                .unwrap_or(u64::MAX)
        });
        return Ok(Some(matches[0]));
    }

    // Image-only prompts can have an empty visible body while Pi stores only the generated
    // attachment note, so text recovery is impossible. Positional fallback is limited to that
    // case; a non-empty mismatch fails closed instead of rewinding an unrelated native turn.
    if target.content.trim().is_empty() {
        if let Some(entry) = active_users.get(target_index) {
            return Ok(Some(*entry));
        }
    }
    Err("无法把 Kivio 消息对应到 Pi 原生会话；未执行重新生成".to_string())
}

async fn pi_session_request<R, W>(
    reader: &mut tokio::io::Lines<BufReader<R>>,
    stdin: &SharedPiWriter<W>,
    id: &str,
    mut payload: Value,
) -> Result<Value, String>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    payload["id"] = Value::String(id.to_string());
    write_rpc_value(stdin, &payload).await?;
    loop {
        let line = timeout(Duration::from_secs(15), reader.next_line())
            .await
            .map_err(|_| format!("Pi {id} 请求超时"))?
            .map_err(|error| error.to_string())?
            .ok_or_else(|| format!("Pi 在 {id} 响应前退出"))?;
        let Some(value) = decode_pi_frame(line.trim())? else {
            continue;
        };
        if value.get("type").and_then(Value::as_str) == Some("extension_ui_request") {
            if matches!(
                value["method"].as_str(),
                Some("select" | "confirm" | "input" | "editor")
            ) {
                reject_extension_ui(stdin, &value).await?;
                return Err("Pi 扩展要求交互，Kivio 暂时无法代答".to_string());
            }
            continue;
        }
        if value.get("type").and_then(Value::as_str) != Some("response")
            || value.get("id").and_then(Value::as_str) != Some(id)
        {
            continue;
        }
        if value.get("success").and_then(Value::as_bool) != Some(true) {
            return Err(value
                .get("error")
                .and_then(Value::as_str)
                .unwrap_or("Pi 拒绝了会话请求")
                .to_string());
        }
        return Ok(value);
    }
}

async fn confirm_pi_import_resume<R, W>(
    reader: &mut tokio::io::Lines<BufReader<R>>,
    stdin: &SharedPiWriter<W>,
    session_id: &str,
    path: &Path,
) -> Result<PiSelection, String>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let response = timeout(
        Duration::from_secs(15),
        pi_session_request(
            reader,
            stdin,
            "kivio-import-state",
            json!({"type":"get_state"}),
        ),
    )
    .await
    .map_err(|_| "Pi 导入会话校验超时".to_string())?
    .map_err(|_| "Pi 无法确认已打开导入的会话".to_string())?;
    let actual_id = response.pointer("/data/sessionId").and_then(Value::as_str);
    let actual_path = response
        .pointer("/data/sessionFile")
        .and_then(Value::as_str);
    let has_messages = response
        .pointer("/data/messageCount")
        .and_then(Value::as_u64)
        .is_some_and(|count| count > 0);
    if actual_id == Some(session_id)
        && has_messages
        && actual_path.is_some_and(|actual| {
            crate::external_agents::import::paths_match(actual, &path.to_string_lossy())
        })
    {
        return Ok(pi_selection_from_state(&response["data"]));
    }
    Err("Pi 未打开原生会话文件中的历史，无法继续导入的会话".into())
}

async fn fork_pi_for_regenerate_io<R, W>(
    reader: &mut tokio::io::Lines<BufReader<R>>,
    stdin: &SharedPiWriter<W>,
    visible_users: &[PiRegenerateUserMessage],
) -> Result<(PiRegenerateFork, PiSelection), String>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let entries_response = pi_session_request(
        reader,
        stdin,
        "kivio-regenerate-entries",
        json!({"type":"get_entries"}),
    )
    .await?;
    let data = entries_response
        .get("data")
        .ok_or_else(|| "Pi get_entries 响应缺少 data".to_string())?;
    let entries = data
        .get("entries")
        .and_then(Value::as_array)
        .ok_or_else(|| "Pi get_entries 响应缺少 entries".to_string())?;
    let leaf_id = data
        .get("leafId")
        .or_else(|| data.get("leaf_id"))
        .and_then(Value::as_str);
    let selected = select_pi_regenerate_entry(entries, leaf_id, visible_users)?;
    let forked = selected.is_some();
    let needs_root_prompt = selected
        .map(|entry| pi_entry_parent_id(entry).is_none())
        .unwrap_or_else(|| visible_users.len() == 1);

    if let Some(entry) = selected {
        let entry_id = entry
            .get("id")
            .and_then(Value::as_str)
            .ok_or_else(|| "Pi 用户消息缺少 entry id".to_string())?;
        let fork_response = pi_session_request(
            reader,
            stdin,
            "kivio-regenerate-fork",
            json!({"type":"fork", "entryId":entry_id}),
        )
        .await?;
        if fork_response
            .get("data")
            .and_then(|data| data.get("cancelled"))
            .and_then(Value::as_bool)
            == Some(true)
        {
            return Err("Pi 扩展取消了重新生成分支".to_string());
        }
    }

    let state_response = pi_session_request(
        reader,
        stdin,
        "kivio-regenerate-state",
        json!({"type":"get_state"}),
    )
    .await?;
    let state = state_response
        .get("data")
        .ok_or_else(|| "Pi get_state 响应缺少 data".to_string())?;
    let session_id = state
        .get("sessionId")
        .or_else(|| state.get("session_id"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .ok_or_else(|| "Pi 分支后没有返回新的原生会话 id".to_string())?
        .to_string();
    let session_path = state
        .get("sessionFile")
        .or_else(|| state.get("session_file"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|path| !path.is_empty())
        .map(str::to_string);
    Ok((
        PiRegenerateFork {
            session_id,
            session_path,
            forked,
            needs_root_prompt,
        },
        pi_selection_from_state(state),
    ))
}

/// A live Pi RPC connection. The actor owns the child process while stdin/stdout are shared with
/// the in-flight turn task so control commands can still be received during generation.
pub struct PiRpcSession {
    child: Child,
    stdin: Arc<Mutex<AgentStdin>>,
    reader: Arc<Mutex<tokio::io::Lines<BufReader<AgentStdout>>>>,
    session_id: String,
    resumed: bool,
    selection: PiSelection,
    default_selection: PiSelection,
    stderr_tail: Arc<Mutex<String>>,
    _stderr_task: tokio::task::JoinHandle<()>,
    _mcp_extension: Option<tempfile::NamedTempFile>,
}

impl Drop for PiRpcSession {
    fn drop(&mut self) {
        self._stderr_task.abort();
    }
}

impl PiRpcSession {
    pub async fn connect(
        bin: &Path,
        args: &[String],
        cwd: &Path,
        resume_native: Option<&str>,
        imported_source: Option<&Path>,
        mcp: Option<(&str, &str)>,
    ) -> Result<Self, String> {
        // The persisted live handle is the authoritative binding for this Kivio conversation.
        // It can exist even when the regular binding was not flushed before a crash.
        let (mut effective_args, session_id, claimed_resume) =
            persistent_session_args(args, resume_native)?;
        let resumed = if let Some(path) = imported_source {
            if !crate::external_agents::import::pi_source_matches(path, &session_id, cwd) {
                return Err("导入的 Pi 会话文件已移动、损坏或不属于当前项目".into());
            }
            let index = effective_args
                .iter()
                .position(|arg| arg == "--session-id")
                .ok_or_else(|| "Pi 会话缺少原生 ID".to_string())?;
            effective_args[index] = "--session".to_string();
            effective_args[index + 1] = path.to_string_lossy().into_owned();
            true
        } else {
            claimed_resume && pi_resume_is_live(bin, &session_id, cwd)
        };

        let mut command = crate::external_agents::spawn::cli_command(bin);
        command
            .args(&effective_args)
            .current_dir(cwd)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .no_console_window()
            .kill_on_drop(true);
        command
            .env_remove("KIVIO_MCP_URL")
            .env_remove("KIVIO_MCP_AUTHORIZATION");
        let mcp_extension = mcp
            .map(|(url, authorization)| {
                let file = crate::external_agents::providers::pi::chat_mcp_extension()?;
                command
                    .arg("--extension")
                    .arg(file.path())
                    .env("KIVIO_MCP_URL", url)
                    .env("KIVIO_MCP_AUTHORIZATION", authorization);
                Ok::<_, String>(file)
            })
            .transpose()?;
        let mut child = crate::external_agents::spawn::AgentChild::spawn(&mut command)
            .map_err(|error| format!("start Pi RPC: {error}"))?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| "Pi RPC stdin unavailable".to_string())?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| "Pi RPC stdout unavailable".to_string())?;
        let stderr = child
            .stderr
            .take()
            .ok_or_else(|| "Pi RPC stderr unavailable".to_string())?;
        let stderr_tail = Arc::new(Mutex::new(String::new()));
        let stderr_capture = stderr_tail.clone();
        let stderr_task = tokio::spawn(async move {
            let mut lines = BufReader::new(stderr).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                if !line.trim().is_empty() {
                    let mut tail = stderr_capture.lock().await;
                    if !tail.is_empty() {
                        tail.push('\n');
                    }
                    tail.push_str(&line);
                    if tail.chars().count() > 8000 {
                        *tail = crate::external_agents::spawn::tail_chars(&tail, 8000);
                    }
                }
            }
        });

        let launch_selection = pi_launch_selection(&effective_args);
        let (cfg_model, cfg_reasoning) =
            crate::external_agents::detection::read_pi_current_config();
        let default_selection = PiSelection {
            model: cfg_model,
            reasoning: cfg_reasoning,
        };
        let initial_selection = PiSelection {
            model: launch_selection
                .model
                .or_else(|| default_selection.model.clone()),
            reasoning: launch_selection
                .reasoning
                .or_else(|| default_selection.reasoning.clone()),
        };
        let mut session = Self {
            child,
            stdin: Arc::new(Mutex::new(stdin)),
            reader: Arc::new(Mutex::new(BufReader::new(stdout).lines())),
            session_id,
            resumed,
            selection: initial_selection,
            default_selection,
            stderr_tail,
            _stderr_task: stderr_task,
            _mcp_extension: mcp_extension,
        };
        if let Some(path) = imported_source {
            let result = {
                let mut reader = session.reader.lock().await;
                confirm_pi_import_resume(&mut reader, &session.stdin, &session.session_id, path)
                    .await
            };
            match result {
                Ok(selection) => session.selection = selection,
                Err(error) => {
                    session.close().await;
                    return Err(error);
                }
            }
        }
        Ok(session)
    }

    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    pub fn resumed(&self) -> bool {
        self.resumed
    }

    pub fn child_pid(&self) -> Option<u32> {
        self.child.id()
    }

    pub async fn fork_for_regenerate(
        &mut self,
        visible_users: &[PiRegenerateUserMessage],
    ) -> Result<PiRegenerateFork, String> {
        let mut reader = self.reader.lock().await;
        // The CLI may switch sessions before the status RPC can be read successfully.
        self.selection = PiSelection::default();
        let (forked, selection) =
            fork_pi_for_regenerate_io(&mut reader, &self.stdin, visible_users).await?;
        drop(reader);
        self.selection = selection;
        self.session_id = forked.session_id.clone();
        self.resumed = true;
        Ok(forked)
    }

    pub(crate) async fn close(&mut self) {
        crate::external_agents::spawn::kill_agent_process_tree(&mut self.child);
        let _ = self.child.wait().await;
    }
}

/// Spawn the actor that serializes Pi turns while keeping one RPC process alive across turns.
pub fn spawn_pi_rpc_session_actor(
    mut session: PiRpcSession,
) -> crate::external_agents::session::live::SessionControl {
    use crate::external_agents::session::live::SessionCommand;

    let (tx, mut rx) = mpsc::channel::<SessionCommand>(8);
    crate::external_agents::session::live::SessionControl::spawn(tx, async move {
        let mut next_control_id = 2_u64;
        loop {
            let command = tokio::select! {
                command = rx.recv() => match command { Some(command) => command, None => break },
                _ = session.child.wait() => break,
            };
            match command {
                SessionCommand::RunTurn {
                    delivery,
                    cancelled,
                    prompt,
                    images,
                    events,
                    done,
                    approvals,
                    model,
                    reasoning,
                    sandbox: _,
                    extra_writable_roots: _,
                } => {
                    if done.is_closed()
                        || cancelled.as_ref().is_some_and(|token| token.is_cancelled())
                    {
                        let _ = done.send(Err("cancelled".into()));
                        continue;
                    }
                    let commands = pi_selection_commands(
                        &session.selection,
                        &session.default_selection,
                        model.as_deref(),
                        reasoning.as_deref(),
                    )
                    .map_err(|_| crate::external_agents::session::acp::NEEDS_RECONNECT.to_string())
                    .map(|mut commands| {
                        for command in &mut commands {
                            command["id"] = json!(format!("kivio-control-{next_control_id}"));
                            next_control_id = next_control_id.saturating_add(1);
                        }
                        commands
                    });
                    let default_selection = session.default_selection.clone();
                    let mut selection = std::mem::take(&mut session.selection);
                    let generation_cancelled = cancelled;
                    let cancelled = Arc::new(AtomicBool::new(false));
                    let turn_cancelled = cancelled.clone();
                    let reader = session.reader.clone();
                    let stdin = session.stdin.clone();
                    let stderr_tail = session.stderr_tail.clone();
                    let pending_controls: PiControlWaiters = Arc::new(Mutex::new(HashMap::new()));
                    let turn_pending_controls = pending_controls.clone();
                    let (event_tx, mut event_rx) = mpsc::unbounded_channel();
                    let forward = tokio::spawn(async move {
                        while let Some(event) = event_rx.recv().await {
                            if events.send(event).await.is_err() {
                                break;
                            }
                        }
                    });
                    let _forward_owner =
                        crate::external_agents::session::live::AbortOnDrop(forward.abort_handle());
                    let mut approvals = approvals;
                    let mut turn = tokio::spawn(async move {
                        let mut reader = reader.lock().await;
                        let mut sink = |event| {
                            let _ = event_tx.send(event);
                        };
                        let result = async {
                            for command in commands? {
                                let setting_result = wait_pi_setting_response(
                                    &mut reader,
                                    &stdin,
                                    &command,
                                    &mut sink,
                                    approvals.as_mut(),
                                    &turn_pending_controls,
                                    &|| {
                                        turn_cancelled.load(Ordering::Acquire)
                                            || generation_cancelled
                                                .as_ref()
                                                .is_some_and(|token| token.is_cancelled())
                                    },
                                )
                                .await;
                                match setting_result {
                                    Ok(()) => {}
                                    Err(PiSettingError::Rejected(error)) => {
                                        // Reporting through the stream makes the host fail this run
                                        // without classifying a protocol rejection as a lost connection.
                                        sink(UnifiedAgentEvent::Error { message: error });
                                        return Ok(());
                                    }
                                    Err(PiSettingError::Transport(error)) => return Err(error),
                                }
                                match command.get("type").and_then(Value::as_str) {
                                    Some("set_model") => {
                                        selection.model = normalize_pi_selection(model.as_deref())
                                            .map(str::to_string)
                                            .or_else(|| default_selection.model.clone());
                                        // A model switch can reset the effective thinking level.
                                        selection.reasoning = None;
                                    }
                                    Some("set_thinking_level") => {
                                        selection.reasoning =
                                            normalize_pi_selection(reasoning.as_deref())
                                                .map(str::to_string)
                                                .or_else(|| default_selection.reasoning.clone())
                                    }
                                    _ => {}
                                }
                            }
                            // An abort may already be in flight even though no prompt was sent.
                            if turn_cancelled.load(Ordering::Acquire)
                                || generation_cancelled
                                    .as_ref()
                                    .is_some_and(|token| token.is_cancelled())
                            {
                                return Err(
                                    crate::external_agents::session::live::CANCELLED_SESSION_LOST
                                        .to_string(),
                                );
                            }
                            run_pi_rpc_io(
                                &delivery,
                                &mut reader,
                                &stdin,
                                &prompt,
                                &images,
                                &mut sink,
                                approvals.as_mut(),
                                Some(&turn_pending_controls),
                                || {
                                    turn_cancelled.load(Ordering::Acquire)
                                        || generation_cancelled
                                            .as_ref()
                                            .is_some_and(|token| token.is_cancelled())
                                },
                                true,
                            )
                            .await
                        }
                        .await;
                        let result = match result {
                            Err(error) if error != "cancelled"
                                && error != crate::external_agents::session::live::CANCELLED_SESSION_LOST
                                && error != crate::external_agents::session::acp::NEEDS_RECONNECT => {
                                let tail = stderr_tail.lock().await.clone();
                                if tail.trim().is_empty() {
                                    Err(error)
                                } else {
                                    Err(format!("{error}\n\nPi stderr:\n{tail}"))
                                }
                            }
                            other => other,
                        };
                        drop(event_tx);
                        let _ = forward.await;
                        let _ = done.send(result.clone());
                        (result, selection)
                    });

                    let _turn_owner =
                        crate::external_agents::session::live::AbortOnDrop(turn.abort_handle());
                    let mut close_after_turn = false;
                    let (turn_result, updated_selection) = loop {
                        tokio::select! {
                            joined = &mut turn => {
                                break joined.unwrap_or_else(|error| (
                                    Err(format!("Pi session actor task failed: {error}")),
                                    PiSelection::default(),
                                ));
                            }
                            next = rx.recv() => {
                                match next {
                                    Some(SessionCommand::Cancel) => {
                                        cancelled.store(true, Ordering::Release);
                                        if abort_pi_turn(
                                            &session.stdin,
                                            &pending_controls,
                                            &mut next_control_id,
                                        )
                                        .await
                                        .is_err()
                                        {
                                            crate::external_agents::spawn::kill_agent_process_tree(&mut session.child);
                                            close_after_turn = true;
                                        }
                                    }
                                    Some(SessionCommand::Close) | None => {
                                        cancelled.store(true, Ordering::Release);
                                        crate::external_agents::spawn::kill_agent_process_tree(&mut session.child);
                                        close_after_turn = true;
                                    }
                                    Some(SessionCommand::Steer { id, text, images, kind, accepted }) => {
                                        let request_id = format!("kivio-control-{}", next_control_id);
                                        next_control_id = next_control_id.saturating_add(1);
                                        let command_type = match kind {
                                            MessageInjectionKind::Steer => "steer",
                                            MessageInjectionKind::FollowUp => "follow_up",
                                        };
                                        let display_text = if text.trim().is_empty() && !images.is_empty() {
                                            format!("附带图片（{}）", images.len())
                                        } else {
                                            text.clone()
                                        };
                                        let mut payload = json!({ "type": command_type, "message": text });
                                        let rpc_images = pi_rpc_images(&images);
                                        if !rpc_images.is_empty() {
                                            payload["images"] = Value::Array(rpc_images);
                                        }
                                        match issue_control_command(
                                            &session.stdin,
                                            &pending_controls,
                                            request_id,
                                            Some((kind, id, display_text)),
                                            payload,
                                        )
                                        .await
                                        {
                                            Ok(response) => {
                                                // Do not time out and drop the waiter. Drain may be
                                                // blocked on extension UI, so the ack can legally
                                                // arrive later; dropping it would ignore a success
                                                // and let the frontend resend the same text as a
                                                // new prompt. If the turn ends first,
                                                // fail_pending_controls unblocks this wait as false.
                                                tokio::spawn(async move {
                                                    let ok = matches!(response.await, Ok(Ok(())));
                                                    let _ = accepted.send(ok);
                                                });
                                            }
                                            Err(_) => {
                                                let _ = accepted.send(false);
                                            }
                                        }
                                    }
                                    Some(SessionCommand::RunTurn { done, .. }) => {
                                        let _ = done.send(Err("Pi RPC session is busy".to_string()));
                                    }
                                    Some(
                                        SessionCommand::StopTask { .. }
                                        | SessionCommand::StageCodexTurnOptions { .. },
                                    ) => {}
                                }
                            }
                        }
                    };
                    session.selection = updated_selection;
                    fail_pending_controls(
                        &pending_controls,
                        "Pi turn ended before the control command was acknowledged",
                    )
                    .await;
                    let session_lost = close_after_turn
                        || matches!(turn_result.as_ref(), Err(error) if error != "cancelled");
                    if session_lost {
                        session.close().await;
                        return;
                    }
                }
                SessionCommand::Steer { accepted, .. } => {
                    let _ = accepted.send(false);
                }
                SessionCommand::Cancel => {}
                SessionCommand::StopTask { .. } | SessionCommand::StageCodexTurnOptions { .. } => {}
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
    #[test]
    fn pi_tool_results_expose_exit_codes_and_edit_patches() {
        for (tool, result, expected, failed) in [
            (
                "bash",
                json!({"details":{"exitCode":9}}),
                json!({"exitCode":9}),
                true,
            ),
            (
                "powershell",
                json!({"structuredContent":{"exit_code":0}}),
                json!({"exitCode":0}),
                false,
            ),
            (
                "edit",
                json!({"details":{"patch":"-old\n+new"}}),
                json!({"diff":"-old\n+new"}),
                false,
            ),
        ] {
            let mut events = Vec::new();
            map_pi_rpc_event(
                &json!({"type":"tool_execution_end","toolCallId":"tool","toolName":tool,"result":result}),
                &mut |event| events.push(event),
            );
            assert!(matches!(events.as_slice(), [UnifiedAgentEvent::ToolResult {
                structured_content: Some(data), is_error, ..
            }] if data == &expected && *is_error == failed));
        }
    }

    #[test]
    fn stream_boundary_ignores_console_output_and_rejects_invalid_protocol_frames() {
        for line in ["extension loading…", "{", "null", "[]", "{}"] {
            assert_eq!(decode_pi_frame(line), Ok(None), "{line}");
        }
        for line in [
            r#"{"type":"response","command":"compact"}"#,
            r#"{"type":"response","command":"compact","success":"true"}"#,
            r#"{"type":"agent_settled","aborted":"false"}"#,
        ] {
            assert!(decode_pi_frame(line).is_err(), "{line}");
        }
        assert!(decode_pi_frame(r#"{"type":"future_optional_event"}"#).is_ok());
        assert!(decode_pi_frame(r#"{"type":"agent_settled"}"#).is_ok());
    }

    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;

    use super::*;
    use tokio::io::{duplex, sink, AsyncReadExt};

    #[tokio::test]
    async fn imported_resume_requires_the_original_file_id_and_loaded_history() {
        let path = std::env::temp_dir().join("kivio-pi-import.jsonl");
        let alien = std::env::temp_dir().join("kivio-pi-other.jsonl");
        for (id, source, count, expected) in [
            ("pi-native", &path, 2, true),
            ("fresh-id", &path, 2, false),
            ("pi-native", &alien, 2, false),
            ("pi-native", &path, 0, false),
        ] {
            let (stdin, server_stdin) = duplex(1024);
            let (stdout, mut server_stdout) = duplex(1024);
            let response = json!({
                "type": "response", "id": "kivio-import-state", "command": "get_state", "success": true,
                "data": { "sessionId": id, "sessionFile": source, "messageCount": count }
            });
            let peer = tokio::spawn(async move {
                let request = BufReader::new(server_stdin)
                    .lines()
                    .next_line()
                    .await
                    .unwrap()
                    .unwrap();
                let request: Value = serde_json::from_str(&request).unwrap();
                assert_eq!(request["type"], "get_state");
                let notice = json!({"type":"extension_ui_request","method":"setStatus","statusText":"loaded"});
                server_stdout
                    .write_all(format!("{notice}\n{response}\n").as_bytes())
                    .await
                    .unwrap();
            });
            let result = confirm_pi_import_resume(
                &mut BufReader::new(stdout).lines(),
                &Arc::new(Mutex::new(stdin)),
                "pi-native",
                &path,
            )
            .await;
            peer.await.unwrap();
            assert_eq!(result.is_ok(), expected);
        }
    }

    #[test]
    fn partial_tool_updates_flatten_snapshots_and_ignore_empty_content() {
        let mut events = Vec::new();
        map_pi_rpc_event(
            &json!({
                "type": "tool_execution_update",
                "toolCallId": "call-1",
                "partialResult": {"content": [
                    {"type": "text", "text": "running"},
                    {"type": "image", "mimeType": "image/png"}
                ]}
            }),
            &mut |event| events.push(event),
        );
        assert!(
            matches!(&events[..], [UnifiedAgentEvent::ToolPartialOutput {
            tool_use_id, output
        }] if tool_use_id == "call-1" && output == "running\n[image: image/png]")
        );
        map_pi_rpc_event(
            &json!({
                "type": "tool_execution_update", "toolCallId": "call-1",
                "partialResult": {"content": []}
            }),
            &mut |event| events.push(event),
        );
        map_pi_rpc_event(
            &json!({
                "type": "tool_execution_update", "toolCallId": "call-1",
                "partialResult": {"content": null}
            }),
            &mut |event| events.push(event),
        );
        assert_eq!(events.len(), 1);
    }

    #[test]
    fn retry_attempts_are_clamped() {
        for (attempt, max_attempts, expected) in [(0, 0, (1, 1)), (4, 2, (4, 4))] {
            let mut events = Vec::new();
            map_pi_rpc_event(
                &json!({
                    "type": "auto_retry_start", "attempt": attempt, "maxAttempts": max_attempts
                }),
                &mut |event| events.push(event),
            );
            assert!(
                matches!(&events[..], [UnifiedAgentEvent::RetryStatus { retry }]
                if (retry.attempt, retry.max_retries) == expected)
            );
        }
    }

    #[test]
    fn queue_updates_do_not_emit_or_end_the_turn() {
        let mut events = Vec::new();
        let outcome = map_pi_rpc_event(
            &json!({
                "type":"queue_update", "steering":["change direction"], "followUp":[]
            }),
            &mut |event| events.push(event),
        );
        assert_eq!(outcome, PiRpcOutcome::Continue);
        assert!(events.is_empty());
    }

    #[test]
    fn pi_selection_changes_build_only_changed_frames() {
        let current = pi_launch_selection(&[
            "--mode".into(),
            "rpc".into(),
            "--model".into(),
            "old/model".into(),
            "--thinking".into(),
            "low".into(),
        ]);
        let defaults = PiSelection {
            model: Some("cfg/default-model".into()),
            reasoning: Some("medium".into()),
        };
        assert_eq!(
            pi_selection_commands(&current, &defaults, Some("new/model/variant"), Some("high"))
                .unwrap(),
            vec![
                json!({"type":"set_model", "provider":"new", "modelId":"model/variant"}),
                json!({"type":"set_thinking_level", "level":"high"}),
            ]
        );
        assert!(
            pi_selection_commands(&current, &defaults, Some(" old/model "), Some("low"))
                .unwrap()
                .is_empty()
        );
        // Switching models invalidates Pi's active thinking level; re-apply even when the level matches `current`.
        assert_eq!(
            pi_selection_commands(&current, &defaults, Some("new/model"), Some("low")).unwrap(),
            vec![
                json!({"type":"set_model", "provider":"new", "modelId":"model"}),
                json!({"type":"set_thinking_level", "level":"low"}),
            ]
        );
        // Resetting to "default" restores baseline settings when current differs, and sends
        // zero redundant RPCs when Turn-2 catalog backfill matches the baseline settings.
        assert_eq!(
            pi_selection_commands(&current, &defaults, Some("default"), Some("default")).unwrap(),
            vec![
                json!({"type":"set_model", "provider":"cfg", "modelId":"default-model"}),
                json!({"type":"set_thinking_level", "level":"medium"}),
            ]
        );
        assert!(pi_selection_commands(
            &defaults,
            &defaults,
            Some("cfg/default-model"),
            Some("medium")
        )
        .unwrap()
        .is_empty());
        assert!(pi_selection_commands(
            &current,
            &PiSelection::default(),
            Some("default"),
            Some(" ")
        )
        .unwrap()
        .is_empty());
        for invalid in ["invalid", "/missing", "missing/"] {
            assert!(pi_selection_commands(&current, &defaults, Some(invalid), None).is_err());
        }
    }

    #[tokio::test]
    async fn setting_response_processes_interleaved_control_events() {
        let (client_stdin, server_stdin) = duplex(4096);
        let (client_stdout, mut server_stdout) = duplex(4096);
        let stdin = Arc::new(Mutex::new(client_stdin));
        let waiters: PiControlWaiters = Arc::new(Mutex::new(HashMap::new()));
        let accepted = issue_control_command(
            &stdin,
            &waiters,
            "kivio-control-2".into(),
            Some((
                MessageInjectionKind::Steer,
                "steer-id".into(),
                "hello".into(),
            )),
            json!({"type":"steer", "message":"hello"}),
        )
        .await
        .unwrap();
        let server = tokio::spawn(async move {
            let mut commands = BufReader::new(server_stdin).lines();
            let _steer = commands.next_line().await.unwrap().unwrap();
            let setting: Value =
                serde_json::from_str(&commands.next_line().await.unwrap().unwrap()).unwrap();
            for response in [
                json!({"type":"response","id":"kivio-control-2","command":"steer","success":true}),
                json!({"type":"message_update","assistantMessageEvent":{"type":"text_delta","delta":"notice"}}),
                json!({"type":"turn_end","message":{"usage":{"input":999,"output":1}}}),
                json!({"type":"response","id":setting["id"],"command":setting["type"],"success":true}),
            ] {
                server_stdout
                    .write_all(format!("{response}\n").as_bytes())
                    .await
                    .unwrap();
            }
        });
        let mut reader = BufReader::new(client_stdout).lines();
        let mut events = Vec::new();
        wait_pi_setting_response(
            &mut reader,
            &stdin,
            &json!({"id":"kivio-control-3","type":"set_thinking_level","level":"high"}),
            &mut |event| events.push(event),
            None,
            &waiters,
            &|| false,
        )
        .await
        .unwrap();
        assert!(matches!(accepted.await, Ok(Ok(()))));
        assert!(events.iter().any(
            |event| matches!(event, UnifiedAgentEvent::UserSteer { id, .. } if id == "steer-id")
        ));
        assert!(events.iter().any(
            |event| matches!(event, UnifiedAgentEvent::TextDelta { delta } if delta == "notice")
        ));
        assert!(!events
            .iter()
            .any(|event| matches!(event, UnifiedAgentEvent::Usage { .. })));
        server.await.unwrap();
    }

    #[tokio::test]
    async fn rejected_setting_reports_rpc_error() {
        let (client_stdin, server_stdin) = duplex(1024);
        let (client_stdout, mut server_stdout) = duplex(1024);
        let server = tokio::spawn(async move {
            let mut commands = BufReader::new(server_stdin).lines();
            let setting: Value =
                serde_json::from_str(&commands.next_line().await.unwrap().unwrap()).unwrap();
            let response = json!({"type":"response","id":setting["id"],"command":setting["type"],"success":false,"error":"Unknown model"});
            server_stdout
                .write_all(format!("{response}\n").as_bytes())
                .await
                .unwrap();
        });
        let stdin = Arc::new(Mutex::new(client_stdin));
        let waiters: PiControlWaiters = Arc::new(Mutex::new(HashMap::new()));
        let result = wait_pi_setting_response(
            &mut BufReader::new(client_stdout).lines(),
            &stdin,
            &json!({"id":"kivio-control-2","type":"set_model","provider":"p","modelId":"m"}),
            &mut |_| {},
            None,
            &waiters,
            &|| false,
        )
        .await;
        assert_eq!(
            result,
            Err(PiSettingError::Rejected(
                "Pi set_model: Unknown model".into()
            ))
        );
        server.await.unwrap();
    }

    #[tokio::test]
    async fn cancellation_during_setting_retires_the_uncertain_session() {
        let (client_stdin, server_stdin) = duplex(1024);
        let (client_stdout, server_stdout) = duplex(1024);
        let cancelled = Arc::new(AtomicBool::new(false));
        let server_cancelled = cancelled.clone();
        let server = tokio::spawn(async move {
            let mut commands = BufReader::new(server_stdin).lines();
            commands.next_line().await.unwrap().unwrap();
            server_cancelled.store(true, Ordering::Release);
            drop(server_stdout);
        });
        let stdin = Arc::new(Mutex::new(client_stdin));
        let waiters: PiControlWaiters = Arc::new(Mutex::new(HashMap::new()));
        let result = wait_pi_setting_response(
            &mut BufReader::new(client_stdout).lines(),
            &stdin,
            &json!({"id":"kivio-control-2","type":"set_thinking_level","level":"high"}),
            &mut |_| {},
            None,
            &waiters,
            &|| cancelled.load(Ordering::Acquire),
        )
        .await;
        assert_eq!(
            result,
            Err(PiSettingError::Transport(
                crate::external_agents::session::live::CANCELLED_SESSION_LOST.to_string()
            ))
        );
        server.await.unwrap();
    }

    #[tokio::test]
    async fn persistent_settlement_requests_context_without_billing_tokens() {
        let (client_stdin, server_stdin) = duplex(4096);
        let (client_stdout, mut server_stdout) = duplex(4096);
        let server = tokio::spawn(async move {
            let mut commands = BufReader::new(server_stdin).lines();
            let prompt: Value =
                serde_json::from_str(&commands.next_line().await.unwrap().unwrap()).unwrap();
            for event in [
                json!({"type":"response","id":prompt["id"],"command":"prompt","success":true}),
                json!({"type":"agent_settled","aborted":false}),
            ] {
                server_stdout
                    .write_all(format!("{event}\n").as_bytes())
                    .await
                    .unwrap();
            }
            let stats: Value =
                serde_json::from_str(&commands.next_line().await.unwrap().unwrap()).unwrap();
            assert_eq!(stats["type"], "get_session_stats");
            assert!(stats["id"].as_str().unwrap().starts_with("kivio-stats-"));
            let response = json!({
                "type":"response","id":stats["id"],"command":stats["type"],"success":true,
                "data":{"contextUsage":{"tokens":321,"contextWindow":1000},
                        "tokens":{"input":999,"output":888}}
            });
            server_stdout
                .write_all(format!("{response}\n").as_bytes())
                .await
                .unwrap();
        });
        let stdin = Arc::new(Mutex::new(client_stdin));
        let waiters: PiControlWaiters = Arc::new(Mutex::new(HashMap::new()));
        let mut events = Vec::new();
        run_pi_rpc_io(
            &TurnDelivery::default(),
            &mut BufReader::new(client_stdout).lines(),
            &stdin,
            "hi",
            &[],
            &mut |event| events.push(event),
            None,
            Some(&waiters),
            || false,
            true,
        )
        .await
        .unwrap();
        assert!(matches!(&events[..], [UnifiedAgentEvent::Usage { usage }]
            if usage.context_tokens == Some(321) && usage.context_window_tokens == Some(1000)
                && usage.input_tokens.is_none() && usage.output_tokens.is_none()
                && usage.total_tokens.is_none()));
        server.await.unwrap();
        assert!(pi_context_usage_from_stats(&json!({"success":false})).is_none());
    }

    #[tokio::test]
    async fn queued_continuation_during_stats_keeps_draining_the_turn() {
        let (client_stdin, server_stdin) = duplex(4096);
        let (client_stdout, mut server_stdout) = duplex(4096);
        let server = tokio::spawn(async move {
            let mut commands = BufReader::new(server_stdin).lines();
            let prompt: Value =
                serde_json::from_str(&commands.next_line().await.unwrap().unwrap()).unwrap();
            for event in [
                json!({"type":"response","id":prompt["id"],"command":"prompt","success":true}),
                json!({"type":"agent_start"}),
                json!({"type":"turn_start"}),
                json!({"type":"turn_end","message":{"usage":{"input":10,"output":1}}}),
                json!({"type":"agent_end"}),
                json!({"type":"agent_settled","aborted":false}),
            ] {
                server_stdout
                    .write_all(format!("{event}\n").as_bytes())
                    .await
                    .unwrap();
            }
            let first: Value =
                serde_json::from_str(&commands.next_line().await.unwrap().unwrap()).unwrap();
            for event in [
                json!({"type":"agent_start"}),
                json!({"type":"response","id":first["id"],"command":first["type"],"success":false}),
                json!({"type":"message_update","assistantMessageEvent":{"type":"text_delta","delta":"continued"}}),
                json!({"type":"turn_start"}),
                json!({"type":"turn_end","message":{"usage":{"input":20,"output":2}}}),
                json!({"type":"agent_end"}),
                json!({"type":"agent_settled","aborted":false}),
            ] {
                server_stdout
                    .write_all(format!("{event}\n").as_bytes())
                    .await
                    .unwrap();
            }
            let second: Value =
                serde_json::from_str(&commands.next_line().await.unwrap().unwrap()).unwrap();
            assert_ne!(first["id"], second["id"]);
            let response = json!({"type":"response","id":second["id"],"command":second["type"],"success":true,
                "data":{"contextUsage":{"tokens":55,"contextWindow":1000}}});
            server_stdout
                .write_all(format!("{response}\n").as_bytes())
                .await
                .unwrap();
        });
        let stdin = Arc::new(Mutex::new(client_stdin));
        let waiters: PiControlWaiters = Arc::new(Mutex::new(HashMap::new()));
        let mut events = Vec::new();
        run_pi_rpc_io(
            &TurnDelivery::default(),
            &mut BufReader::new(client_stdout).lines(),
            &stdin,
            "hi",
            &[],
            &mut |event| events.push(event),
            None,
            Some(&waiters),
            || false,
            true,
        )
        .await
        .unwrap();
        assert!(events.iter().any(
            |event| matches!(event, UnifiedAgentEvent::TextDelta { delta } if delta == "continued")
        ));
        assert!(events
            .iter()
            .any(|event| matches!(event, UnifiedAgentEvent::Usage { usage }
            if usage.input_tokens == Some(30) && usage.output_tokens == Some(3)
                && usage.total_tokens == Some(33) && usage.context_tokens == Some(22))));
        assert!(events.iter().any(|event| matches!(event, UnifiedAgentEvent::Usage { usage } if usage.context_tokens == Some(55))));
        server.await.unwrap();
    }

    #[tokio::test]
    async fn settled_btw_waits_for_entries_before_requesting_stats() {
        let (client_stdin, server_stdin) = duplex(4096);
        let (client_stdout, mut server_stdout) = duplex(4096);
        let server = tokio::spawn(async move {
            let mut commands = BufReader::new(server_stdin).lines();
            let prompt: Value =
                serde_json::from_str(&commands.next_line().await.unwrap().unwrap()).unwrap();
            let response = json!({"type":"response","id":prompt["id"],"command":"prompt",
                "success":true,"data":{"disposition":"handled"}});
            server_stdout
                .write_all(format!("{response}\n").as_bytes())
                .await
                .unwrap();
            let entries: Value =
                serde_json::from_str(&commands.next_line().await.unwrap().unwrap()).unwrap();
            assert_eq!(entries["type"], "get_entries");
            for event in [
                json!({"type":"agent_settled","aborted":false}),
                json!({"type":"response","id":entries["id"],"command":entries["type"],"success":true,
                    "data":{"entries":[{"type":"custom","id":"e1","customType":BTW_ENTRY_TYPE,
                        "data":{"question":"side question","answer":"answer"}}]}}),
            ] {
                server_stdout
                    .write_all(format!("{event}\n").as_bytes())
                    .await
                    .unwrap();
            }
            let stats: Value =
                serde_json::from_str(&commands.next_line().await.unwrap().unwrap()).unwrap();
            assert_eq!(stats["type"], "get_session_stats");
            let response = json!({"type":"response","id":stats["id"],"command":stats["type"],"success":true,
                "data":{"contextUsage":{"tokens":123,"contextWindow":1000}}});
            server_stdout
                .write_all(format!("{response}\n").as_bytes())
                .await
                .unwrap();
        });
        let stdin = Arc::new(Mutex::new(client_stdin));
        let waiters: PiControlWaiters = Arc::new(Mutex::new(HashMap::new()));
        let mut events = Vec::new();
        run_pi_rpc_io(
            &TurnDelivery::default(),
            &mut BufReader::new(client_stdout).lines(),
            &stdin,
            "/btw side question",
            &[],
            &mut |event| events.push(event),
            None,
            Some(&waiters),
            || false,
            true,
        )
        .await
        .unwrap();
        assert!(events.iter().any(|event| matches!(event, UnifiedAgentEvent::ToolResult { content, .. } if content == "answer")));
        assert!(events.iter().any(|event| matches!(event, UnifiedAgentEvent::Usage { usage } if usage.context_tokens == Some(123))));
        server.await.unwrap();
    }

    #[test]
    fn model_thinking_map_preserves_holes_and_explicit_extended_levels() {
        let levels = |model: Value| {
            pi_model_reasoning(&model)
                .into_iter()
                .map(|option| option.id)
                .collect::<Vec<_>>()
        };
        assert!(levels(json!({"reasoning": false})).is_empty());
        assert_eq!(
            levels(json!({"reasoning": true})),
            ["default", "off", "minimal", "low", "medium", "high"]
        );
        assert_eq!(
            levels(json!({"reasoning": true, "thinkingLevelMap": {
                "off": null, "minimal": null, "medium": null, "xhigh": "xhigh", "max": "max"
            }})),
            ["default", "low", "high", "xhigh", "max"]
        );
        assert!(
            !levels(json!({"reasoning": true, "thinkingLevelMap": {"max": null}}))
                .contains(&"max".to_string())
        );
    }

    #[tokio::test]
    #[ignore = "requires live pi CLI on PATH"]
    async fn live_detect_pi_commands() {
        let bin = std::process::Command::new("which")
            .arg("pi")
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
            .filter(|p| !p.is_empty())
            .map(std::path::PathBuf::from)
            .expect("pi on PATH");
        let cmds = detect_pi_commands(&bin, &["--mode", "rpc"], &std::env::temp_dir(), 10)
            .await
            .expect("pi get_commands");
        eprintln!("pi commands: {}", cmds.len());
        for c in cmds.iter().take(8) {
            eprintln!("  {}", c.slash);
        }
        assert!(!cmds.is_empty());
    }

    /// Live proof that L5 counts pi's cache tokens.
    ///
    /// 单测证明「给定这样的 JSON 会算上 cacheRead」；这条证明真实 pi 确实**发** cacheRead，
    /// 且它计入了 total。实测 pi 的 cacheRead 可占 input 的 62% —— 旧代码只读 input/output，
    /// 这部分被整段丢弃。
    #[tokio::test]
    #[ignore = "requires live pi CLI on PATH + login"]
    async fn pi_usage_counts_cache_tokens() {
        use tokio::time::{timeout, Duration};

        let cwd = std::env::temp_dir();
        let mut child = crate::external_agents::spawn::AgentChild::spawn(
            crate::external_agents::spawn::cli_command("pi")
                .args(["--mode", "rpc"])
                .current_dir(&cwd)
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .kill_on_drop(true),
        )
        .expect("spawn pi --mode rpc");

        let events = std::cell::RefCell::new(Vec::<UnifiedAgentEvent>::new());
        let result = timeout(
            Duration::from_secs(120),
            run_pi_rpc_session(
                &mut child,
                "Reply with exactly the token USAGE_OK and nothing else.",
                None,
                |event| events.borrow_mut().push(event),
                || false,
            ),
        )
        .await;
        let _ = child.start_kill();
        assert!(result.is_ok(), "pi rpc session HUNG past 120s guard");

        let usages: Vec<crate::chat::model::ModelUsage> = events
            .into_inner()
            .into_iter()
            .filter_map(|e| match e {
                UnifiedAgentEvent::Usage { usage } => Some(usage),
                _ => None,
            })
            .collect();
        for u in &usages {
            eprintln!(
                "pi usage: input={:?} output={:?} cache_read={:?} cache_write={:?} total={:?}",
                u.input_tokens,
                u.output_tokens,
                u.cached_input_tokens,
                u.cache_creation_input_tokens,
                u.total_tokens
            );
        }
        assert!(
            !usages.is_empty(),
            "pi reported no usage — turn_end usage parsing regressed"
        );
        // total 必须 >= input+output；有 cache 时必须严格大于（否则就是旧的丢弃口径）。
        for u in &usages {
            let plain = u.input_tokens.unwrap_or(0) + u.output_tokens.unwrap_or(0);
            let cache =
                u.cached_input_tokens.unwrap_or(0) + u.cache_creation_input_tokens.unwrap_or(0);
            assert!(
                u.total_tokens.unwrap_or(0) >= plain,
                "total must not be below input+output: {u:?}"
            );
            if cache > 0 {
                assert!(
                    u.total_tokens.unwrap_or(0) > plain,
                    "cache tokens were reported but not counted into total: {u:?}"
                );
            }
        }
    }

    #[test]
    fn parse_pi_models_from_tsv() {
        let stderr = "provider model context\nanthropic claude-sonnet-4-5 200K\nopenai gpt-5 128K";
        let models = parse_pi_models(stderr).unwrap();
        assert!(models.iter().any(|m| m.id == "anthropic/claude-sonnet-4-5"));
        assert!(models.iter().any(|m| m.id == "openai/gpt-5"));
        let claude = models
            .iter()
            .find(|m| m.id == "anthropic/claude-sonnet-4-5")
            .unwrap();
        assert_eq!(claude.context_window_tokens, Some(200_000));
    }

    #[test]
    fn map_pi_tool_execution_end_flattens_content_blocks() {
        let raw = r#"{"type":"tool_execution_end","toolCallId":"call_1","toolName":"bash","result":{"content":[{"type":"text","text":"total 48\nfile.txt"}]},"isError":false}"#;
        let value: Value = serde_json::from_str(raw).unwrap();
        let mut events = Vec::new();
        map_pi_rpc_event(&value, &mut |e| events.push(e));
        assert!(matches!(
            events.as_slice(),
            [UnifiedAgentEvent::ToolResult {
                tool_use_id,
                content,
                structured_content: None,
                is_error
            }] if tool_use_id == "call_1" && content == "total 48\nfile.txt" && !*is_error
        ));
    }

    #[test]
    fn map_pi_tool_execution_end_keeps_legacy_string_content() {
        let raw = r#"{"type":"tool_execution_end","toolCallId":"call_2","result":{"content":"plain"},"isError":true}"#;
        let value: Value = serde_json::from_str(raw).unwrap();
        let mut events = Vec::new();
        map_pi_rpc_event(&value, &mut |e| events.push(e));
        assert!(matches!(
            events.as_slice(),
            [UnifiedAgentEvent::ToolResult {
                tool_use_id,
                content,
                structured_content: None,
                is_error
            }] if tool_use_id == "call_2" && content == "plain" && *is_error
        ));
    }

    #[test]
    fn flatten_pi_tool_content_joins_text_blocks() {
        assert_eq!(
            flatten_pi_tool_content(&json!([
                {"type": "text", "text": "one"},
                {"type": "text", "text": "two"},
                {"type": "image", "mimeType": "image/png"}
            ])),
            "one\ntwo\n[image: image/png]"
        );
        assert_eq!(
            flatten_pi_tool_content(&json!([{"type": "text", "text": "total 48"}])),
            "total 48"
        );
        assert_ne!(
            flatten_pi_tool_content(&json!([{"type": "text", "text": "total 48"}])),
            json!([{"type": "text", "text": "total 48"}]).to_string()
        );
    }

    #[test]
    fn map_pi_text_delta() {
        let raw = r#"{"type":"message_update","assistantMessageEvent":{"type":"text_delta","delta":"hi"}}"#;
        let value: Value = serde_json::from_str(raw).unwrap();
        let mut events = Vec::new();
        map_pi_rpc_event(&value, &mut |e| events.push(e));
        assert!(matches!(
            events.first(),
            Some(UnifiedAgentEvent::TextDelta { delta }) if delta == "hi"
        ));
    }

    #[test]
    fn map_pi_agent_end() {
        let raw = r#"{"type":"agent_end"}"#;
        let value: Value = serde_json::from_str(raw).unwrap();
        assert_eq!(
            map_pi_rpc_event(&value, &mut |_| {}),
            PiRpcOutcome::AgentEnd
        );
    }

    #[test]
    fn map_pi_compaction_end_emits_cli_compacted_with_tokens() {
        let raw = r#"{"type":"compaction_end","reason":"threshold","result":{"summary":"s","tokensBefore":150000,"estimatedTokensAfter":32000},"aborted":false,"willRetry":false}"#;
        let value: Value = serde_json::from_str(raw).unwrap();
        let mut events = Vec::new();
        assert_eq!(
            map_pi_rpc_event(&value, &mut |e| events.push(e)),
            PiRpcOutcome::Continue
        );
        assert!(matches!(
            events.as_slice(),
            [UnifiedAgentEvent::CliCompacted {
                trigger,
                pre_tokens: Some(150000),
                post_tokens: Some(32000),
                ..
            }] if trigger == "auto"
        ));
    }

    #[test]
    fn map_pi_compaction_end_manual_reason_and_failure() {
        let manual = r#"{"type":"compaction_end","reason":"manual","result":{"tokensBefore":10,"estimatedTokensAfter":5}}"#;
        let value: Value = serde_json::from_str(manual).unwrap();
        let mut events = Vec::new();
        map_pi_rpc_event(&value, &mut |e| events.push(e));
        assert!(matches!(
            events.as_slice(),
            [UnifiedAgentEvent::CliCompacted { trigger, .. }] if trigger == "manual"
        ));

        // 失败（result:null + errorMessage）不发分隔线，只发状态行。
        let failed = r#"{"type":"compaction_end","reason":"overflow","result":null,"aborted":false,"errorMessage":"quota exceeded"}"#;
        let value: Value = serde_json::from_str(failed).unwrap();
        let mut events = Vec::new();
        map_pi_rpc_event(&value, &mut |e| events.push(e));
        assert!(matches!(
            events.as_slice(),
            [UnifiedAgentEvent::StatusNote { text }] if text.contains("quota exceeded")
        ));

        // Cancellation clears the status without emitting a compaction boundary.
        let aborted = r#"{"type":"compaction_end","reason":"manual","result":null,"aborted":true}"#;
        let value: Value = serde_json::from_str(aborted).unwrap();
        let mut events = Vec::new();
        map_pi_rpc_event(&value, &mut |e| events.push(e));
        assert!(
            matches!(events.as_slice(), [UnifiedAgentEvent::StatusNote { text }] if text.is_empty())
        );
    }

    #[test]
    fn parses_only_supported_btw_extension_commands() {
        assert_eq!(
            parse_pi_btw_command("/btw --save  为什么失败？"),
            Some(PiBtwCommand {
                name: "btw".to_string(),
                question: Some("为什么失败？".to_string()),
            })
        );
        assert_eq!(
            parse_pi_btw_command("/btw:tangent -s compare A and B"),
            Some(PiBtwCommand {
                name: "btw:tangent".to_string(),
                question: Some("compare A and B".to_string()),
            })
        );
        assert_eq!(
            parse_pi_btw_command("/btw:clear"),
            Some(PiBtwCommand {
                name: "btw:clear".to_string(),
                question: None,
            })
        );
        assert_eq!(parse_pi_btw_command("/btw-unknown question"), None);
        assert_eq!(parse_pi_btw_command("explain /btw"), None);
    }

    #[test]
    fn maps_completed_btw_entry_to_the_existing_subagent_tool_shape() {
        let response = json!({
            "id": BTW_ENTRIES_REQUEST_ID,
            "type": "response",
            "command": "get_entries",
            "success": true,
            "data": { "entries": [
                {
                    "type": "custom",
                    "id": "entry-7",
                    "customType": BTW_ENTRY_TYPE,
                    "data": {
                        "question": "compare A and B",
                        "answer": "A is safer; B is faster.",
                        "provider": "openai",
                        "model": "gpt-5-mini",
                        "thinkingLevel": "low",
                        "usage": {
                            "input": 100,
                            "output": 20,
                            "cacheRead": 30,
                            "cacheWrite": 5,
                            "totalTokens": 155
                        }
                    }
                }
            ] }
        });
        let command = PiBtwCommand {
            name: "btw".to_string(),
            question: Some("compare   A and B".to_string()),
        };
        let (started, completed) =
            pi_btw_entry_events_from_response(&response, &command).expect("matching BTW entry");

        match started {
            UnifiedAgentEvent::ToolUse { id, name, input } => {
                assert_eq!(id, "pi_btw_entry-7");
                assert_eq!(name, "Agent");
                assert_eq!(input["type"], "subagent");
                assert_eq!(input["agentType"], "btw");
                assert_eq!(input["prompt"], "compare A and B");
                assert_eq!(input["result"], "A is safer; B is faster.");
                assert_eq!(input["model"], "openai/gpt-5-mini");
                assert_eq!(input["usage"]["inputTokens"], 135);
                assert_eq!(input["usage"]["totalTokens"], 155);
            }
            other => panic!("expected ToolUse, got {other:?}"),
        }
        assert!(matches!(
            completed,
            UnifiedAgentEvent::ToolResult {
                tool_use_id,
                content,
                is_error: false,
                ..
            } if tool_use_id == "pi_btw_entry-7" && content == "A is safer; B is faster."
        ));
    }

    #[tokio::test]
    async fn btw_command_completion_fetches_entries_and_finishes_without_agent_end() {
        let (stdout_reader, mut stdout_writer) = duplex(8192);
        let writer = tokio::spawn(async move {
            for line in [
                r#"{"id":1,"type":"response","command":"prompt","success":true,"data":{"disposition":"handled"}}"#,
                r#"{"id":"kivio-btw-entries","type":"response","command":"get_entries","success":true,"data":{"entries":[{"type":"custom","id":"e9","customType":"btw-thread-entry","data":{"question":"side question","answer":"side answer","provider":"p","model":"m"}}]}}"#,
            ] {
                stdout_writer.write_all(line.as_bytes()).await?;
                stdout_writer.write_all(b"\n").await?;
            }
            stdout_writer.shutdown().await
        });
        let (mut stdin_reader, stdin_writer) = duplex(4096);
        let stdin_writer = Arc::new(Mutex::new(stdin_writer));
        let command = PiBtwCommand {
            name: "btw".to_string(),
            question: Some("side question".to_string()),
        };
        let mut events = Vec::new();

        let result = drain_pi_rpc_lines(
            &mut BufReader::new(stdout_reader).lines(),
            &stdin_writer,
            &mut |event| events.push(event),
            None,
            None,
            || false,
            Some(&command),
            false,
            false,
        )
        .await;

        assert_eq!(result, Ok(()));
        assert!(writer.await.unwrap().is_ok());
        let mut requests = String::new();
        stdin_reader.read_to_string(&mut requests).await.unwrap();
        assert!(requests.contains(r#""type":"get_entries""#));
        assert!(events
            .iter()
            .any(|event| matches!(event, UnifiedAgentEvent::ToolUse { .. })));
        assert!(events
            .iter()
            .any(|event| matches!(event, UnifiedAgentEvent::ToolResult { .. })));
    }

    #[tokio::test]
    async fn btw_entry_event_uses_the_fast_path_without_reading_full_history() {
        let (stdout_reader, mut stdout_writer) = duplex(8192);
        let writer = tokio::spawn(async move {
            for line in [
                r#"{"type":"entry_appended","entry":{"type":"custom","id":"e10","customType":"btw-thread-entry","data":{"question":"quick aside","answer":"quick answer","provider":"p","model":"m"}}}"#,
                r#"{"id":1,"type":"response","command":"prompt","success":true}"#,
                r#"{"type":"agent_end"}"#,
            ] {
                stdout_writer.write_all(line.as_bytes()).await?;
                stdout_writer.write_all(b"\n").await?;
            }
            stdout_writer.shutdown().await
        });
        let (mut stdin_reader, stdin_writer) = duplex(4096);
        let stdin_writer = Arc::new(Mutex::new(stdin_writer));
        let command = PiBtwCommand {
            name: "btw".to_string(),
            question: Some("quick aside".to_string()),
        };
        let mut events = Vec::new();

        let result = drain_pi_rpc_lines(
            &mut BufReader::new(stdout_reader).lines(),
            &stdin_writer,
            &mut |event| events.push(event),
            None,
            None,
            || false,
            Some(&command),
            false,
            false,
        )
        .await;

        assert_eq!(result, Ok(()));
        assert!(writer.await.unwrap().is_ok());
        let mut requests = String::new();
        stdin_reader.read_to_string(&mut requests).await.unwrap();
        assert!(!requests.contains(r#""type":"get_entries""#));
        assert!(events.iter().any(|event| matches!(
            event,
            UnifiedAgentEvent::ToolUse { id, .. } if id == "pi_btw_e10"
        )));
    }

    #[tokio::test]
    async fn btw_slash_sends_prompt_without_get_commands_probe() {
        let (stdout_reader, mut stdout_writer) = duplex(8192);
        let writer = tokio::spawn(async move {
            for line in [
                r#"{"id":1,"type":"response","command":"prompt","success":true}"#,
                r#"{"id":"kivio-btw-entries","type":"response","command":"get_entries","success":true,"data":{"entries":[]}}"#,
                r#"{"type":"agent_settled"}"#,
            ] {
                stdout_writer.write_all(line.as_bytes()).await?;
                stdout_writer.write_all(b"\n").await?;
            }
            stdout_writer.shutdown().await
        });
        let (mut stdin_reader, stdin_writer) = duplex(4096);
        let stdin_writer = Arc::new(Mutex::new(stdin_writer));
        let mut events = Vec::new();

        let result = run_pi_rpc_io(
            &TurnDelivery::default(),
            &mut BufReader::new(stdout_reader).lines(),
            &stdin_writer,
            "/btw side question",
            &[],
            &mut |event| events.push(event),
            None,
            None,
            || false,
            true,
        )
        .await;

        assert_eq!(result, Ok(()));
        assert!(writer.await.unwrap().is_ok());
        drop(stdin_writer);
        let mut requests = String::new();
        stdin_reader.read_to_string(&mut requests).await.unwrap();
        assert!(
            !requests.contains("get_commands"),
            "btw must not stall on a command probe: {requests}"
        );
        assert!(requests.contains(r#""type":"prompt""#));
        assert!(requests.contains("/btw side question"));
    }

    /// 手动 /compact：compaction_end 事件发分隔线，compact response 收尾轮次，
    /// response 兜底不得重复发（compaction_emitted 去重）。
    #[tokio::test]
    async fn manual_compact_ends_on_response_and_emits_single_divider() {
        let (stdout_reader, mut stdout_writer) = duplex(8192);
        let writer = tokio::spawn(async move {
            for line in [
                r#"{"type":"compaction_start","reason":"manual"}"#,
                r#"{"type":"compaction_end","reason":"manual","result":{"summary":"s","tokensBefore":90000,"estimatedTokensAfter":20000},"aborted":false}"#,
                r#"{"id":1,"type":"response","command":"compact","success":true,"data":{"summary":"s","tokensBefore":90000,"estimatedTokensAfter":20000}}"#,
            ] {
                stdout_writer.write_all(line.as_bytes()).await?;
                stdout_writer.write_all(b"\n").await?;
            }
            stdout_writer.shutdown().await
        });
        let (_stdin_reader, stdin_writer) = duplex(4096);
        let stdin_writer = Arc::new(Mutex::new(stdin_writer));
        let mut events = Vec::new();

        let result = drain_pi_rpc_lines(
            &mut BufReader::new(stdout_reader).lines(),
            &stdin_writer,
            &mut |event| events.push(event),
            None,
            None,
            || false,
            None,
            true,
            false,
        )
        .await;

        assert_eq!(result, Ok(()));
        assert!(writer.await.unwrap().is_ok());
        let dividers = events
            .iter()
            .filter(|event| matches!(event, UnifiedAgentEvent::CliCompacted { .. }))
            .count();
        assert_eq!(dividers, 1, "恰好一条压缩分隔线：{events:?}");
        assert!(matches!(
            events
                .iter()
                .find(|e| matches!(e, UnifiedAgentEvent::CliCompacted { .. })),
            Some(UnifiedAgentEvent::CliCompacted {
                trigger,
                pre_tokens: Some(90000),
                post_tokens: Some(20000),
                ..
            }) if trigger == "manual"
        ));
    }

    /// compaction_end 事件缺席（或晚于 response 被丢弃）时，从 response 的 data 兜底
    /// 合成分隔线，保证手动压缩至少有一条可见记录。
    #[tokio::test(start_paused = true)]
    async fn successful_manual_compact_survives_cancellation_before_its_response() {
        let (stdout_reader, mut stdout_writer) = duplex(8192);
        let writer = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(3)).await;
            let line = r#"{"id":1,"type":"response","command":"compact","success":true,"data":{"summary":"s","tokensBefore":50000,"estimatedTokensAfter":12000}}"#;
            stdout_writer.write_all(line.as_bytes()).await?;
            stdout_writer.write_all(b"\n").await?;
            stdout_writer.shutdown().await
        });
        let (_stdin_reader, stdin_writer) = duplex(4096);
        let stdin_writer = Arc::new(Mutex::new(stdin_writer));
        let mut events = Vec::new();

        let result = drain_pi_rpc_lines(
            &mut BufReader::new(stdout_reader).lines(),
            &stdin_writer,
            &mut |event| events.push(event),
            None,
            None,
            || true,
            None,
            true,
            true,
        )
        .await;

        assert_eq!(result, Ok(()));
        assert!(writer.await.unwrap().is_ok());
        assert!(matches!(
            events.as_slice(),
            [UnifiedAgentEvent::CliCompacted {
                trigger,
                pre_tokens: Some(50000),
                post_tokens: Some(12000),
                ..
            }] if trigger == "manual"
        ));
    }

    #[tokio::test]
    async fn pi_assistant_message_end_preserves_provider_errors_without_turn_end() {
        let mut reader = BufReader::new(
            b"{\"type\":\"message_end\",\"message\":{\"role\":\"assistant\",\"stopReason\":\"error\",\"errorMessage\":\"provider rejected this model\"}}\n".as_slice()
        ).lines();
        let stdin = Arc::new(Mutex::new(sink()));
        let result = drain_pi_rpc_lines(
            &mut reader,
            &stdin,
            &mut |_| {},
            None,
            None,
            || false,
            None,
            false,
            true,
        )
        .await;
        assert_eq!(result, Err("provider rejected this model".into()));
    }

    #[test]
    fn map_pi_auto_retry_start_as_countdown() {
        let value = serde_json::json!({
            "type": "auto_retry_start",
            "attempt": 2,
            "maxAttempts": 3,
            "delayMs": 4000,
            "errorMessage": "overloaded_error"
        });
        let before = chrono::Utc::now().timestamp_millis() as u64;
        let mut events = Vec::new();
        map_pi_rpc_event(&value, &mut |event| events.push(event));
        let [UnifiedAgentEvent::RetryStatus { retry }] = events.as_slice() else {
            panic!("expected one RetryStatus");
        };
        assert_eq!((retry.attempt, retry.max_retries), (2, 3));
        assert!(retry.retry_at_ms >= before + 4000);
        assert_eq!(retry.reason, "overloaded_error");
    }

    #[test]
    fn pi_compact_parses_optional_instructions() {
        assert_eq!(parse_pi_compact("/compact"), Some(None));
        assert_eq!(parse_pi_compact("  /compact  "), Some(None));
        assert_eq!(
            parse_pi_compact("/compact keep the API notes"),
            Some(Some("keep the API notes"))
        );
        assert_eq!(parse_pi_compact("/compactx"), None);
        assert_eq!(parse_pi_compact("please /compact"), None);
    }

    #[test]
    fn pi_sessions_root_follows_pi_env_lookup() {
        let home = Path::new("/home/u");
        let env = |pairs: &'static [(&'static str, &'static str)]| {
            move |key: &str| {
                pairs
                    .iter()
                    .find(|(k, _)| *k == key)
                    .map(|(_, v)| v.to_string())
            }
        };
        assert_eq!(
            resolve_pi_sessions_root(env(&[]), home),
            home.join(".pi").join("agent").join("sessions")
        );
        assert_eq!(
            resolve_pi_sessions_root(env(&[("PI_CODING_AGENT_DIR", "/data/pi")]), home),
            Path::new("/data/pi").join("sessions")
        );
        assert_eq!(
            resolve_pi_sessions_root(
                env(&[
                    ("PI_CODING_AGENT_DIR", "/data/pi"),
                    ("PI_CODING_AGENT_SESSION_DIR", "/sess")
                ]),
                home
            ),
            PathBuf::from("/sess")
        );
        assert_eq!(
            resolve_pi_sessions_root(env(&[("PI_CODING_AGENT_DIR", "  ")]), home),
            home.join(".pi").join("agent").join("sessions")
        );
    }

    #[test]
    fn pi_dialog_timeout_zero_or_missing_never_expires() {
        assert!(pi_dialog_deadline(None).is_none());
        assert!(pi_dialog_deadline(Some(0)).is_none());
        let expired = pi_dialog_deadline(Some(-5)).unwrap();
        assert!(tokio::time::Instant::now() >= expired);
        assert!(pi_dialog_deadline(Some(60_000)).unwrap() > tokio::time::Instant::now());
    }

    fn pi_usage(raw: &str) -> crate::chat::model::ModelUsage {
        let value: Value = serde_json::from_str(raw).unwrap();
        let mut events = Vec::new();
        map_pi_rpc_event(&value, &mut |e| events.push(e));
        events
            .into_iter()
            .find_map(|e| match e {
                UnifiedAgentEvent::Usage { usage } => Some(usage),
                _ => None,
            })
            .expect("turn_end 应产出 Usage")
    }

    #[test]
    fn turn_end_usage_counts_cache_and_skips_reasoning() {
        // 本机实测的真实数字：6571 + 1578 + 4096 = 12245 = pi 自报的 totalTokens。
        let usage = pi_usage(
            r#"{"type":"turn_end","message":{"usage":{"input":6571,"output":1578,
                "cacheRead":4096,"cacheWrite":0,"reasoning":26,"totalTokens":12245}}}"#,
        );
        assert_eq!(usage.input_tokens, Some(6571));
        assert_eq!(usage.output_tokens, Some(1578));
        assert_eq!(usage.cached_input_tokens, Some(4096));
        // 漏掉 cacheRead 只会得到 8149（低估 33%，cacheRead 占 input 侧的 62%）；
        // 若再把 reasoning 加进去会变成 12271（重复计数）。
        assert_eq!(usage.total_tokens, Some(12_245));
    }

    #[test]
    fn turn_end_usage_counts_cache_write() {
        let usage = pi_usage(
            r#"{"type":"turn_end","message":{"usage":{"input":10,"output":5,
                "cacheRead":0,"cacheWrite":2048}}}"#,
        );
        assert_eq!(usage.cache_creation_input_tokens, Some(2048));
        assert_eq!(usage.total_tokens, Some(2063));
    }

    #[test]
    fn turn_end_usage_emits_when_only_cache_is_nonzero() {
        // 全缓存命中的一轮：input/output 都是 0 但上下文实占 4096，不能静默丢弃。
        let usage = pi_usage(
            r#"{"type":"turn_end","message":{"usage":{"input":0,"output":0,"cacheRead":4096}}}"#,
        );
        assert_eq!(usage.total_tokens, Some(4096));
    }

    #[tokio::test]
    async fn pi_turn_usage_sums_requests_and_resets_for_the_next_prompt() {
        let (client_stdin, server_stdin) = duplex(4096);
        let (client_stdout, mut server_stdout) = duplex(4096);
        let server = tokio::spawn(async move {
            let mut commands = BufReader::new(server_stdin).lines();
            for turn in 0..2 {
                let prompt: Value =
                    serde_json::from_str(&commands.next_line().await.unwrap().unwrap()).unwrap();
                assert_eq!(prompt["type"], "prompt");
                let mut events = Vec::new();
                if turn == 1 {
                    events.push(json!({"type":"agent_settled","aborted":false}));
                }
                events.push(
                    json!({"type":"response","id":prompt["id"],"command":"prompt","success":true}),
                );
                if turn == 1 {
                    events.push(json!({"type":"turn_end","message":{"usage":{
                        "input":100,"output":20,"cacheRead":30,"cacheWrite":5
                    }}}));
                }
                events.extend([json!({"type":"agent_start"}), json!({"type":"turn_start"})]);
                if turn == 0 {
                    events.extend([
                        json!({"type":"message_update","usage":{"totalTokens":0}}),
                        json!({"type":"message_update","usage":{"totalTokens":94},"assistantMessageEvent":{"type":"text_delta","delta":"hi"}}),
                        json!({"type":"message_update","usage":{"totalTokens":94},"assistantMessageEvent":{"type":"text_end"}}),
                        json!({"type":"turn_end","message":{"usage":{
                            "input":100,"output":20,"cacheRead":30,"cacheWrite":5,
                            "reasoning":4,"totalTokens":155
                        }}}),
                        json!({"type":"turn_start"}),
                        json!({"type":"turn_end","message":{"usage":{
                            "input":200,"output":40,"cacheRead":60,"cacheWrite":0,
                            "reasoning":8,"totalTokens":300
                        }}}),
                    ]);
                } else {
                    events.push(json!({"type":"turn_end","message":{"usage":{
                        "input":5,"output":6,"cacheRead":0,"cacheWrite":7
                    }}}));
                }
                events.extend([
                    json!({"type":"agent_end"}),
                    json!({"type":"agent_settled","aborted":false}),
                ]);
                for event in events {
                    server_stdout
                        .write_all(format!("{event}\n").as_bytes())
                        .await
                        .unwrap();
                }
                let stats: Value =
                    serde_json::from_str(&commands.next_line().await.unwrap().unwrap()).unwrap();
                assert_eq!(stats["type"], "get_session_stats");
                let context = if turn == 0 { 302 } else { 17 };
                let response = json!({
                    "type":"response","id":stats["id"],"command":stats["type"],"success":true,
                    "data":{"contextUsage":{"tokens":context,"contextWindow":1000},
                            "tokens":{"input":9999,"output":8888}}
                });
                server_stdout
                    .write_all(format!("{response}\n").as_bytes())
                    .await
                    .unwrap();
            }
        });
        let stdin = Arc::new(Mutex::new(client_stdin));
        let waiters: PiControlWaiters = Arc::new(Mutex::new(HashMap::new()));
        let mut reader = BufReader::new(client_stdout).lines();
        for turn in 0..2 {
            let mut usages = Vec::new();
            timeout(
                Duration::from_secs(5),
                run_pi_rpc_io(
                    &TurnDelivery::default(),
                    &mut reader,
                    &stdin,
                    "prompt",
                    &[],
                    &mut |event| {
                        if let UnifiedAgentEvent::Usage { usage } = event {
                            usages.push(usage);
                        }
                    },
                    None,
                    Some(&waiters),
                    || false,
                    true,
                ),
            )
            .await
            .expect("prompt must settle")
            .expect("prompt succeeded");
            if turn == 0 {
                let live = usages.remove(0);
                assert_eq!(live.context_tokens, Some(94));
                assert_eq!(live.total_tokens, None);
                assert_eq!(usages.len(), 3);
                assert_eq!(usages[0].total_tokens, Some(155));
                assert_eq!(usages[0].context_tokens, Some(155));
                assert_eq!(usages[1].input_tokens, Some(300));
                assert_eq!(usages[1].output_tokens, Some(60));
                assert_eq!(usages[1].cached_input_tokens, Some(90));
                assert_eq!(usages[1].cache_creation_input_tokens, Some(5));
                assert_eq!(usages[1].reasoning_tokens, None);
                assert_eq!(usages[1].total_tokens, Some(455));
                assert_eq!(usages[1].context_tokens, Some(300));
            } else {
                assert_eq!(usages.len(), 2);
                assert_eq!(usages[0].input_tokens, Some(5));
                assert_eq!(usages[0].output_tokens, Some(6));
                assert_eq!(usages[0].cached_input_tokens, None);
                assert_eq!(usages[0].cache_creation_input_tokens, Some(7));
                assert_eq!(usages[0].total_tokens, Some(18));
                assert_eq!(usages[0].context_tokens, Some(18));
            }
            let stats = usages.last().unwrap();
            assert_eq!(stats.context_tokens, Some(if turn == 0 { 302 } else { 17 }));
            assert_eq!(stats.context_window_tokens, Some(1000));
            assert_eq!(stats.input_tokens, None);
            assert_eq!(stats.output_tokens, None);
            assert_eq!(stats.total_tokens, None);
        }
        server.await.unwrap();
    }

    #[tokio::test]
    async fn drains_stdout_after_agent_end_until_writer_closes() {
        let (stdout_reader, mut stdout_writer) = duplex(1024);
        let writer = tokio::spawn(async move {
            stdout_writer
                .write_all(b"{\"type\":\"agent_end\"}\n")
                .await?;
            tokio::time::sleep(Duration::from_millis(20)).await;
            stdout_writer
                .write_all(b"{\"type\":\"response\",\"command\":\"prompt\",\"success\":true}\n")
                .await?;
            stdout_writer.shutdown().await
        });
        let mut stdin = sink();
        let mut events = Vec::new();

        let result = drain_pi_rpc_output(
            stdout_reader,
            &mut stdin,
            &mut |event| events.push(event),
            || false,
        )
        .await;

        assert_eq!(result, Ok(()));
        assert!(
            writer.await.unwrap().is_ok(),
            "trailing write must not hit EPIPE"
        );
        assert!(events.is_empty());
    }

    #[tokio::test]
    async fn keeps_pi_open_for_auto_retry_and_discards_recovered_error() {
        let (stdout_reader, mut stdout_writer) = duplex(4096);
        let writer = tokio::spawn(async move {
            for line in [
                r#"{"type":"turn_end","message":{"stopReason":"error","errorMessage":"network error"}}"#,
                r#"{"type":"agent_end","willRetry":true}"#,
                r#"{"type":"auto_retry_start","attempt":1,"maxAttempts":3,"delayMs":1}"#,
                r#"{"type":"auto_retry_end","success":true,"attempt":1}"#,
                r#"{"type":"turn_end","message":{"stopReason":"end_turn"}}"#,
                r#"{"type":"agent_end","willRetry":false}"#,
            ] {
                stdout_writer.write_all(line.as_bytes()).await?;
                stdout_writer.write_all(b"\n").await?;
            }
            stdout_writer.shutdown().await
        });
        let mut stdin = sink();
        let mut events = Vec::new();

        let result = drain_pi_rpc_output(
            stdout_reader,
            &mut stdin,
            &mut |event| events.push(event),
            || false,
        )
        .await;

        assert_eq!(result, Ok(()));
        assert!(writer.await.unwrap().is_ok());
        assert!(events
            .iter()
            .any(|event| matches!(event, UnifiedAgentEvent::RetryStatus { .. })));
        assert!(!events
            .iter()
            .any(|event| matches!(event, UnifiedAgentEvent::Error { .. })));
    }

    #[tokio::test]
    async fn emits_deferred_pi_error_on_final_agent_end() {
        let (stdout_reader, mut stdout_writer) = duplex(2048);
        let writer = tokio::spawn(async move {
            stdout_writer
                .write_all(
                    b"{\"type\":\"turn_end\",\"message\":{\"stopReason\":\"error\",\"errorMessage\":\"stream_read_error\"}}\n",
                )
                .await?;
            stdout_writer
                .write_all(b"{\"type\":\"agent_end\",\"willRetry\":false}\n")
                .await?;
            stdout_writer.shutdown().await
        });
        let mut stdin = sink();
        let mut events = Vec::new();

        let result = drain_pi_rpc_output(
            stdout_reader,
            &mut stdin,
            &mut |event| events.push(event),
            || false,
        )
        .await;

        assert_eq!(result, Ok(()));
        assert!(writer.await.unwrap().is_ok());
        assert!(events.iter().any(|event| matches!(
            event,
            UnifiedAgentEvent::Error { message } if message == "stream_read_error"
        )));
    }

    #[tokio::test]
    async fn cancellation_still_interrupts_post_agent_end_drain() {
        let (stdout_reader, mut stdout_writer) = duplex(1024);
        stdout_writer
            .write_all(b"{\"type\":\"agent_end\"}\n")
            .await
            .unwrap();
        let cancelled = Arc::new(AtomicBool::new(false));
        let cancel_signal = Arc::clone(&cancelled);
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(20)).await;
            cancel_signal.store(true, Ordering::SeqCst);
        });
        let mut stdin = sink();

        let result = drain_pi_rpc_output(stdout_reader, &mut stdin, &mut |_| {}, || {
            cancelled.load(Ordering::SeqCst)
        })
        .await;

        assert_eq!(result, Err("cancelled".to_string()));
        drop(stdout_writer);
    }

    #[tokio::test]
    async fn extension_ui_confirm_bridges_user_decision_and_fails_closed_without_host() {
        let raw = json!({
            "type": "extension_ui_request",
            "id": "ui-1",
            "method": "confirm",
            "title": "Delete?",
            "message": "Cannot be undone",
        });
        let (mut output_reader, output_writer) = duplex(2048);
        let output_writer = Arc::new(Mutex::new(output_writer));
        let (ask_tx, mut ask_rx) = mpsc::channel(1);
        let (decision_tx, decision_rx) = mpsc::channel(1);
        let mut bridge = crate::external_agents::session::live::ApprovalBridge {
            requests: ask_tx,
            decisions: decision_rx,
        };
        let host = async move {
            let ask = ask_rx.recv().await.expect("extension ask");
            assert!(uuid::Uuid::parse_str(&ask.interaction_id).is_ok());
            assert_eq!(ask.tool_name, "PiExtensionConfirm");
            decision_tx
                .send(crate::external_agents::session::live::ApprovalDecision {
                    interaction_id: ask.interaction_id,
                    approved: true,
                    updated_input: Some(json!({ "confirmed": false })),
                    set_permission_mode: None,
                    updated_permissions: None,
                    always: false,
                })
                .await
                .expect("decision");
        };
        let (result, ()) = tokio::join!(
            bridge_extension_ui(&output_writer, &raw, Some(&mut bridge), &|| false),
            host
        );
        result.expect("bridged response");
        let line = BufReader::new(&mut output_reader)
            .lines()
            .next_line()
            .await
            .expect("read")
            .expect("response");
        let response: Value = serde_json::from_str(&line).expect("json");
        assert_eq!(response["id"], "ui-1");
        assert_eq!(response["confirmed"], false);

        let (mut rejected_reader, rejected_writer) = duplex(1024);
        let rejected_writer = Arc::new(Mutex::new(rejected_writer));
        bridge_extension_ui(&rejected_writer, &raw, None, &|| false)
            .await
            .expect("fail closed response");
        let line = BufReader::new(&mut rejected_reader)
            .lines()
            .next_line()
            .await
            .expect("read")
            .expect("response");
        let response: Value = serde_json::from_str(&line).expect("json");
        assert_eq!(response["cancelled"], true);
        assert!(response.get("confirmed").is_none());
    }

    #[tokio::test]
    async fn control_response_is_correlated_before_settlement() {
        let (stdout_reader, mut stdout_writer) = duplex(2048);
        let stdin = Arc::new(Mutex::new(sink()));
        let waiters: PiControlWaiters = Arc::new(Mutex::new(HashMap::new()));
        let response = issue_control_command(
            &stdin,
            &waiters,
            "steer-1".to_string(),
            Some((
                MessageInjectionKind::Steer,
                "frontend-1".to_string(),
                "new direction".to_string(),
            )),
            json!({ "type": "steer", "message": "new direction" }),
        )
        .await
        .expect("issue steer");
        stdout_writer
            .write_all(
                b"{\"id\":\"steer-1\",\"type\":\"response\",\"command\":\"steer\",\"success\":true}\n{\"type\":\"agent_settled\"}\n",
            )
            .await
            .expect("events");
        drop(stdout_writer);
        let mut events = Vec::new();
        let result = drain_pi_rpc_lines(
            &mut BufReader::new(stdout_reader).lines(),
            &stdin,
            &mut |event| events.push(event),
            None,
            Some(&waiters),
            || false,
            None,
            false,
            true,
        )
        .await;
        assert_eq!(result, Ok(()));
        assert!(matches!(response.await, Ok(Ok(()))));
        assert!(matches!(
            events.as_slice(),
            [UnifiedAgentEvent::UserSteer { id, text }]
                if id == "frontend-1" && text == "new direction"
        ));
    }

    #[tokio::test]
    async fn leftover_control_waiters_are_failed_when_the_turn_ends() {
        let stdin = Arc::new(Mutex::new(sink()));
        let waiters: PiControlWaiters = Arc::new(Mutex::new(HashMap::new()));
        let response = issue_control_command(
            &stdin,
            &waiters,
            "steer-late".to_string(),
            Some((
                MessageInjectionKind::Steer,
                "frontend-1".to_string(),
                "hello".to_string(),
            )),
            json!({ "type": "steer", "message": "hello" }),
        )
        .await
        .expect("issue steer");
        assert!(waiters.lock().await.contains_key("steer-late"));
        fail_pending_controls(
            &waiters,
            "Pi turn ended before the control command was acknowledged",
        )
        .await;
        assert!(waiters.lock().await.is_empty());
        assert!(matches!(
            response.await,
            Ok(Err(error)) if error.contains("turn ended")
        ));
    }

    #[tokio::test]
    async fn follow_up_command_serializes_images_and_emits_distinct_event() {
        let (stdout_reader, mut stdout_writer) = duplex(2048);
        let (command_reader, command_writer) = duplex(2048);
        let stdin = Arc::new(Mutex::new(command_writer));
        let waiters: PiControlWaiters = Arc::new(Mutex::new(HashMap::new()));
        let response = issue_control_command(
            &stdin,
            &waiters,
            "follow-up-1".to_string(),
            Some((
                MessageInjectionKind::FollowUp,
                "frontend-follow-up".to_string(),
                "附带图片（1）".to_string(),
            )),
            json!({
                "type": "follow_up",
                "message": "",
                "images": [{ "type": "image", "data": "abc", "mimeType": "image/png" }]
            }),
        )
        .await
        .expect("issue follow-up");
        let mut command_lines = BufReader::new(command_reader).lines();
        let command: Value = serde_json::from_str(
            &command_lines
                .next_line()
                .await
                .expect("command line")
                .expect("command"),
        )
        .expect("json command");
        assert_eq!(command["type"], "follow_up");
        assert_eq!(command["images"][0]["mimeType"], "image/png");

        stdout_writer
            .write_all(
                b"{\"id\":\"follow-up-1\",\"type\":\"response\",\"command\":\"follow_up\",\"success\":true}\n{\"type\":\"agent_settled\"}\n",
            )
            .await
            .expect("events");
        drop(stdout_writer);
        let mut events = Vec::new();
        let result = drain_pi_rpc_lines(
            &mut BufReader::new(stdout_reader).lines(),
            &stdin,
            &mut |event| events.push(event),
            None,
            Some(&waiters),
            || false,
            None,
            false,
            true,
        )
        .await;
        assert_eq!(result, Ok(()));
        assert!(matches!(response.await, Ok(Ok(()))));
        assert!(matches!(
            events.as_slice(),
            [UnifiedAgentEvent::UserFollowUp { id, text }]
                if id == "frontend-follow-up" && text == "附带图片（1）"
        ));
    }

    #[tokio::test]
    async fn persistent_abort_drains_to_settled_and_returns_cancelled() {
        let (stdout_reader, mut stdout_writer) = duplex(2048);
        let stdin = Arc::new(Mutex::new(sink()));
        let waiters: PiControlWaiters = Arc::new(Mutex::new(HashMap::new()));
        let response = issue_control_command(
            &stdin,
            &waiters,
            "abort-1".to_string(),
            None,
            json!({ "type": "abort" }),
        )
        .await
        .expect("issue abort");
        stdout_writer
            .write_all(
                b"{\"id\":\"abort-1\",\"type\":\"response\",\"command\":\"abort\",\"success\":true}\n{\"type\":\"agent_end\"}\n{\"type\":\"agent_settled\"}\n",
            )
            .await
            .expect("events");
        let result = drain_pi_rpc_lines(
            &mut BufReader::new(stdout_reader).lines(),
            &stdin,
            &mut |_| {},
            None,
            Some(&waiters),
            || true,
            None,
            false,
            true,
        )
        .await;
        assert_eq!(result, Err("cancelled".to_string()));
        assert!(matches!(response.await, Ok(Ok(()))));
    }

    #[tokio::test]
    async fn abort_sends_clear_queue_before_abort() {
        let (mut output_reader, output_writer) = duplex(2048);
        let stdin = Arc::new(Mutex::new(output_writer));
        let waiters: PiControlWaiters = Arc::new(Mutex::new(HashMap::new()));
        let mut next_control_id = 2_u64;
        abort_pi_turn(&stdin, &waiters, &mut next_control_id)
            .await
            .expect("abort");
        let mut lines = BufReader::new(&mut output_reader).lines();
        let first: Value =
            serde_json::from_str(&lines.next_line().await.expect("read").expect("clear_queue"))
                .expect("json");
        let second: Value =
            serde_json::from_str(&lines.next_line().await.expect("read").expect("abort"))
                .expect("json");
        assert_eq!(first["type"], "clear_queue");
        assert_eq!(second["type"], "abort");
        assert_eq!(first["id"], "kivio-control-2");
        assert_eq!(second["id"], "kivio-control-3");
    }

    #[test]
    fn clear_queue_response_collects_steering_and_follow_up() {
        let value = json!({
            "type": "response",
            "command": "clear_queue",
            "success": true,
            "data": {
                "steering": ["Change direction", "  "],
                "followUp": ["Summarize when finished"]
            }
        });
        assert_eq!(
            pi_cleared_queue_texts(&value),
            vec![
                "Change direction".to_string(),
                "Summarize when finished".to_string()
            ]
        );
    }

    #[tokio::test]
    async fn clear_queue_response_emits_restored_texts() {
        let (stdout_reader, mut stdout_writer) = duplex(2048);
        let stdin = Arc::new(Mutex::new(sink()));
        let waiters: PiControlWaiters = Arc::new(Mutex::new(HashMap::new()));
        let response = issue_control_command(
            &stdin,
            &waiters,
            "clear-1".to_string(),
            None,
            json!({ "type": "clear_queue" }),
        )
        .await
        .expect("issue clear_queue");
        stdout_writer
            .write_all(
                b"{\"id\":\"clear-1\",\"type\":\"response\",\"command\":\"clear_queue\",\"success\":true,\"data\":{\"steering\":[\"Change direction\"],\"followUp\":[\"Summarize\"]}}\n{\"type\":\"agent_settled\"}\n",
            )
            .await
            .expect("events");
        drop(stdout_writer);
        let mut events = Vec::new();
        let result = drain_pi_rpc_lines(
            &mut BufReader::new(stdout_reader).lines(),
            &stdin,
            &mut |event| events.push(event),
            None,
            Some(&waiters),
            || false,
            None,
            false,
            true,
        )
        .await;
        assert_eq!(result, Ok(()));
        assert!(matches!(response.await, Ok(Ok(()))));
        assert!(matches!(
            events.as_slice(),
            [UnifiedAgentEvent::QueuedTextsRestored { texts }]
                if texts == &["Change direction".to_string(), "Summarize".to_string()]
        ));
    }

    #[tokio::test]
    #[ignore = "requires live Pi >=0.99 on PATH; no model or persisted session"]
    async fn live_handled_inputs_finish_and_reuse_the_same_rpc_process() {
        let dir = tempfile::tempdir().unwrap();
        let extension = dir.path().join("handled.ts");
        fs::write(
            &extension,
            r#"export default function(pi) {
            pi.on("input", async (event, ctx) => {
                ctx.ui.notify("handled: " + event.text, "info");
                return { action: "handled" };
            });
        }"#,
        )
        .unwrap();
        let mut child = crate::external_agents::spawn::AgentChild::spawn(
            crate::external_agents::spawn::cli_command("pi")
                .args([
                    "--mode",
                    "rpc",
                    "--no-session",
                    "--no-context-files",
                    "--no-skills",
                    "--no-extensions",
                    "-e",
                ])
                .arg(&extension)
                .env("PI_OFFLINE", "1")
                .env("PI_TELEMETRY", "0")
                .current_dir(dir.path())
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .kill_on_drop(true),
        )
        .expect("spawn Pi RPC");
        let stdin = Arc::new(Mutex::new(child.stdin.take().unwrap()));
        let mut reader = BufReader::new(child.stdout.take().unwrap()).lines();
        for prompt in ["first handled input", "second handled input"] {
            let mut notes = Vec::new();
            timeout(
                Duration::from_secs(20),
                run_pi_rpc_io(
                    &TurnDelivery::default(),
                    &mut reader,
                    &stdin,
                    prompt,
                    &[],
                    &mut |event| {
                        if let UnifiedAgentEvent::StatusNote { text } = event {
                            notes.push(text);
                        }
                    },
                    None,
                    None,
                    || false,
                    true,
                ),
            )
            .await
            .expect("handled input must finish")
            .expect("handled input succeeded");
            assert!(
                notes.contains(&format!("handled: {prompt}")),
                "real extension did not handle input: {notes:?}"
            );
            assert!(
                child.try_wait().unwrap().is_none(),
                "RPC process must remain reusable"
            );
        }
        shutdown_rpc_writer(&stdin).await;
        drop(stdin); // AgentStdin must be dropped to actually close its pipe.
        let status = timeout(Duration::from_secs(5), child.wait())
            .await
            .unwrap()
            .unwrap();
        assert!(status.success());
    }

    #[tokio::test]
    async fn prompt_disposition_preserves_session_for_the_next_turn() {
        // A handled prompt has no lifecycle; started/queued prompts still need settlement.
        // An extension may also start independent work before acknowledging handled input.
        for (disposition, independent_run) in [
            ("handled", false),
            ("handled", true),
            ("started", false),
            ("queued", false),
        ] {
            let (client_stdin, server_stdin) = duplex(4096);
            let (client_stdout, mut server_stdout) = duplex(4096);
            let server = tokio::spawn(async move {
                let mut requests = BufReader::new(server_stdin).lines();
                for turn in 0..2 {
                    let request: Value =
                        serde_json::from_str(&requests.next_line().await.unwrap().unwrap())
                            .unwrap();
                    assert_eq!(request["message"], format!("prompt {turn}"));
                    if turn == 0 && independent_run {
                        server_stdout
                            .write_all(b"{\"type\":\"agent_start\"}\n")
                            .await
                            .unwrap();
                    }
                    let current = if turn == 0 { disposition } else { "started" };
                    let response = json!({"type":"response","id":request["id"],"command":"prompt","success":true,"data":{"disposition":current}});
                    server_stdout
                        .write_all(format!("{response}\n").as_bytes())
                        .await
                        .unwrap();
                    if current != "handled" || independent_run {
                        for event in [
                            json!({"type":"message_update","assistantMessageEvent":{"type":"text_delta","delta":format!("answer {turn}")}}),
                            json!({"type":"agent_end"}),
                            json!({"type":"agent_settled","aborted":false}),
                        ] {
                            server_stdout
                                .write_all(format!("{event}\n").as_bytes())
                                .await
                                .unwrap();
                        }
                    }
                }
            });
            let stdin = Arc::new(Mutex::new(client_stdin));
            let mut reader = BufReader::new(client_stdout).lines();
            let mut text = String::new();
            for turn in 0..2 {
                timeout(
                    Duration::from_secs(1),
                    run_pi_rpc_io(
                        &TurnDelivery::default(),
                        &mut reader,
                        &stdin,
                        &format!("prompt {turn}"),
                        &[],
                        &mut |event| {
                            if let UnifiedAgentEvent::TextDelta { delta } = event {
                                text.push_str(&delta);
                            }
                        },
                        None,
                        None,
                        || false,
                        true,
                    ),
                )
                .await
                .expect("prompt must finish without closing the session")
                .expect("prompt succeeded");
            }
            server.await.unwrap();
            assert_eq!(
                text,
                if disposition == "handled" && !independent_run {
                    "answer 1"
                } else {
                    "answer 0answer 1"
                }
            );
        }
    }

    #[tokio::test]
    async fn pi_side_abort_returns_cancelled_and_keeps_next_turn_usable() {
        for persistent in [true, false] {
            let (client_stdin, server_stdin) = duplex(4096);
            let (client_stdout, mut server_stdout) = duplex(4096);
            let server = tokio::spawn(async move {
                let mut requests = BufReader::new(server_stdin).lines();
                let outcomes: &[bool] = if persistent { &[true, false] } else { &[true] };
                for aborted in outcomes {
                    if persistent {
                        server_stdout
                            .write_all(b"{\"type\":\"agent_settled\",\"aborted\":true}\n")
                            .await
                            .unwrap();
                    }
                    let request: Value =
                        serde_json::from_str(&requests.next_line().await.unwrap().unwrap())
                            .unwrap();
                    for event in [
                        json!({"type":"response","id":request["id"],"command":"prompt","success":true,"data":{"disposition":"started"}}),
                        json!({"type":"agent_end"}),
                        json!({"type":"agent_settled","aborted":aborted}),
                    ] {
                        server_stdout
                            .write_all(format!("{event}\n").as_bytes())
                            .await
                            .unwrap();
                    }
                }
            });
            let stdin = Arc::new(Mutex::new(client_stdin));
            let mut reader = BufReader::new(client_stdout).lines();
            let outcomes = if persistent {
                vec![Err("cancelled".to_string()), Ok(())]
            } else {
                vec![Err("cancelled".to_string())]
            };
            for expected in outcomes {
                let result = run_pi_rpc_io(
                    &TurnDelivery::default(),
                    &mut reader,
                    &stdin,
                    "prompt",
                    &[],
                    &mut |_| {},
                    None,
                    None,
                    || false,
                    persistent,
                )
                .await;
                assert_eq!(result, expected);
            }
            server.await.unwrap();
        }
    }

    #[tokio::test]
    async fn handled_injection_is_acknowledged_without_being_resent() {
        for kind in [MessageInjectionKind::Steer, MessageInjectionKind::FollowUp] {
            let (stdout_reader, mut stdout_writer) = duplex(2048);
            let stdin = Arc::new(Mutex::new(sink()));
            let waiters: PiControlWaiters = Arc::new(Mutex::new(HashMap::new()));
            let command = match kind {
                MessageInjectionKind::Steer => "steer",
                MessageInjectionKind::FollowUp => "follow_up",
            };
            let response = issue_control_command(
                &stdin,
                &waiters,
                "injection".into(),
                Some((kind, "frontend-id".into(), "input".into())),
                json!({"type":command,"message":"input"}),
            )
            .await
            .unwrap();
            for event in [
                json!({"type":"response","id":"injection","command":command,"success":true,"data":{"disposition":"handled"}}),
                json!({"type":"agent_settled","aborted":false}),
            ] {
                stdout_writer
                    .write_all(format!("{event}\n").as_bytes())
                    .await
                    .unwrap();
            }
            drop(stdout_writer);
            let mut events = Vec::new();
            drain_pi_rpc_lines(
                &mut BufReader::new(stdout_reader).lines(),
                &stdin,
                &mut |event| events.push(event),
                None,
                Some(&waiters),
                || false,
                None,
                false,
                true,
            )
            .await
            .unwrap();
            assert!(
                matches!(response.await, Ok(Ok(()))),
                "consumed inputs must not be retried"
            );
            assert!(events.iter().any(|event| matches!(event, UnifiedAgentEvent::StatusNote { text } if text.contains("扩展已处理"))));
            assert!(
                events.iter().any(|event| match (kind, event) {
                    (MessageInjectionKind::Steer, UnifiedAgentEvent::UserSteer { id, text })
                    | (
                        MessageInjectionKind::FollowUp,
                        UnifiedAgentEvent::UserFollowUp { id, text },
                    ) => id == "frontend-id" && text == "input",
                    _ => false,
                }),
                "the original queue ID must be acknowledged"
            );
        }
    }

    #[tokio::test]
    async fn pi_prompt_serializes_native_images() {
        let (client_stdin, server_stdin) = duplex(4096);
        let stdin = Arc::new(Mutex::new(client_stdin));
        let (client_stdout, mut server_stdout) = duplex(4096);
        let server = tokio::spawn(async move {
            let request = BufReader::new(server_stdin)
                .lines()
                .next_line()
                .await
                .expect("read")
                .expect("request");
            let request: Value = serde_json::from_str(&request).expect("json");
            assert_eq!(request["images"][0]["type"], "image");
            assert_eq!(request["images"][0]["data"], "aGVsbG8=");
            assert_eq!(request["images"][0]["mimeType"], "image/png");
            server_stdout
                .write_all(
                    b"{\"id\":1,\"type\":\"response\",\"command\":\"prompt\",\"success\":true}\n{\"type\":\"agent_settled\"}\n",
                )
                .await
                .expect("settled");
        });
        let mut reader = BufReader::new(client_stdout).lines();
        let image = crate::external_agents::attachments::ImageBlock {
            data_base64: "aGVsbG8=".to_string(),
            mime: "image/png".to_string(),
            path: std::path::PathBuf::from("image.png"),
        };
        run_pi_rpc_io(
            &TurnDelivery::default(),
            &mut reader,
            &stdin,
            "inspect",
            &[image],
            &mut |_| {},
            None,
            None,
            || false,
            true,
        )
        .await
        .expect("image turn");
        server.await.expect("server");
    }

    #[tokio::test]
    async fn persistent_eof_before_settled_is_an_error() {
        let (stdout_reader, stdout_writer) = duplex(256);
        drop(stdout_writer);
        let mut reader = BufReader::new(stdout_reader).lines();
        let stdin = Arc::new(Mutex::new(sink()));
        let result = drain_pi_rpc_lines(
            &mut reader,
            &stdin,
            &mut |_| {},
            None,
            None,
            || false,
            None,
            false,
            true,
        )
        .await;
        assert_eq!(
            result,
            Err("Pi RPC process exited before agent_settled".to_string())
        );
    }

    #[test]
    fn persisted_live_session_id_overrides_a_fresh_argv_id() {
        let args = vec![
            "--mode".to_string(),
            "rpc".to_string(),
            "--session-id".to_string(),
            "fresh-id".to_string(),
        ];
        let (effective, session_id, resumed) =
            persistent_session_args(&args, Some("persisted-id")).expect("session args");
        assert_eq!(session_id, "persisted-id");
        assert!(resumed);
        assert_eq!(
            effective.windows(2).find(|pair| pair[0] == "--session-id"),
            Some(&["--session-id".to_string(), "persisted-id".to_string()][..])
        );
    }

    #[tokio::test]
    async fn persistent_io_serves_two_turns_on_the_same_streams() {
        let (client_stdin, server_stdin) = duplex(4096);
        let (client_stdout, mut server_stdout) = duplex(4096);
        let server = tokio::spawn(async move {
            let mut requests = BufReader::new(server_stdin).lines();
            for expected in ["first", "second"] {
                let request = requests
                    .next_line()
                    .await
                    .expect("read request")
                    .expect("request line");
                let request: Value = serde_json::from_str(&request).expect("request json");
                assert_eq!(request["type"], "prompt");
                assert_eq!(request["message"], expected);
                let delta = json!({
                    "type": "message_update",
                    "assistantMessageEvent": {"type": "text_delta", "delta": expected},
                });
                for event in [
                    json!({"id": 1, "type": "response", "command": "prompt", "success": true}),
                    delta,
                    json!({"type": "agent_end"}),
                    json!({"type": "agent_settled"}),
                ] {
                    server_stdout
                        .write_all(format!("{event}\n").as_bytes())
                        .await
                        .expect("write event");
                }
            }
        });

        let mut reader = BufReader::new(client_stdout).lines();
        let stdin = Arc::new(Mutex::new(client_stdin));
        let mut deltas = Vec::new();
        for prompt in ["first", "second"] {
            run_pi_rpc_io(
                &TurnDelivery::default(),
                &mut reader,
                &stdin,
                prompt,
                &[],
                &mut |event| {
                    if let UnifiedAgentEvent::TextDelta { delta } = event {
                        deltas.push(delta);
                    }
                },
                None,
                None,
                || false,
                true,
            )
            .await
            .expect("persistent turn");
        }

        server.await.expect("mock server");
        assert_eq!(deltas, ["first", "second"]);
    }

    #[test]
    fn regenerate_retry_does_not_rewind_when_pi_never_accepted_the_target() {
        let entries = vec![
            json!({"type":"message","id":"u1","parentId":null,"timestamp":"2026-09-14T10:00:00.000Z","message":{"role":"user","content":"first"}}),
            json!({"type":"message","id":"a1","parentId":"u1","timestamp":"2026-09-14T10:00:01.000Z","message":{"role":"assistant","content":"answer"}}),
        ];
        let visible = vec![
            PiRegenerateUserMessage {
                content: "first".into(),
                timestamp: 1_757_844_000,
            },
            PiRegenerateUserMessage {
                content: "second".into(),
                timestamp: 1_757_844_002,
            },
        ];

        assert_eq!(
            select_pi_regenerate_entry(&entries, Some("a1"), &visible).unwrap(),
            None
        );
    }

    #[test]
    fn regenerate_edited_target_still_selects_the_original_native_turn() {
        let entries = vec![
            json!({"type":"message","id":"u1","parentId":null,"timestamp":"2026-09-14T10:00:00.000Z","message":{"role":"user","content":"first"}}),
            json!({"type":"message","id":"a1","parentId":"u1","timestamp":"2026-09-14T10:00:01.000Z","message":{"role":"assistant","content":"answer"}}),
            json!({"type":"message","id":"u2","parentId":"a1","timestamp":"2026-09-14T10:00:02.000Z","message":{"role":"user","content":"original second"}}),
            json!({"type":"message","id":"a2","parentId":"u2","timestamp":"2026-09-14T10:00:03.000Z","message":{"role":"assistant","content":"old answer"}}),
        ];
        let visible = vec![
            PiRegenerateUserMessage {
                content: "first".into(),
                timestamp: 1_757_844_000,
            },
            PiRegenerateUserMessage {
                content: "edited second".into(),
                timestamp: 1_757_844_002,
            },
        ];

        let selected = select_pi_regenerate_entry(&entries, Some("a2"), &visible)
            .unwrap()
            .expect("edited target");
        assert_eq!(selected["id"], "u2");
    }

    #[test]
    fn regenerate_prefers_the_original_visible_turn_over_a_later_duplicate() {
        let entries = vec![
            json!({"type":"message","id":"u1","parentId":null,"timestamp":"2026-09-14T10:00:00.000Z","message":{"role":"user","content":"first"}}),
            json!({"type":"message","id":"a1","parentId":"u1","timestamp":"2026-09-14T10:00:01.000Z","message":{"role":"assistant","content":"answer"}}),
            json!({"type":"message","id":"u2","parentId":"a1","timestamp":"2026-09-14T10:00:02.000Z","message":{"role":"user","content":"second"}}),
            json!({"type":"message","id":"a2","parentId":"u2","timestamp":"2026-09-14T10:00:03.000Z","message":{"role":"assistant","content":"old answer"}}),
            json!({"type":"message","id":"u2-duplicate","parentId":"a2","timestamp":"2026-09-14T10:05:00.000Z","message":{"role":"user","content":"second"}}),
            json!({"type":"message","id":"a2-duplicate","parentId":"u2-duplicate","timestamp":"2026-09-14T10:05:01.000Z","message":{"role":"assistant","content":"newer answer"}}),
        ];
        let visible = vec![
            PiRegenerateUserMessage {
                content: "first".into(),
                timestamp: chrono::DateTime::parse_from_rfc3339("2026-09-14T10:00:00.000Z")
                    .unwrap()
                    .timestamp(),
            },
            PiRegenerateUserMessage {
                content: "second".into(),
                timestamp: chrono::DateTime::parse_from_rfc3339("2026-09-14T10:00:02.000Z")
                    .unwrap()
                    .timestamp(),
            },
        ];

        let selected = select_pi_regenerate_entry(&entries, Some("a2-duplicate"), &visible)
            .unwrap()
            .expect("visible target");
        assert_eq!(selected["id"], "u2");
    }

    fn pi_numbered_turns(count: usize) -> Vec<Value> {
        let mut entries = Vec::new();
        let mut parent: Option<String> = None;
        for n in 1..=count {
            let user = format!("u{n}");
            let answer = format!("a{n}");
            entries.push(json!({"type":"message","id":user,"parentId":parent,"timestamp":format!("2026-09-25T10:00:{:02}.000Z", n * 2),"message":{"role":"user","content":n.to_string()}}));
            entries.push(json!({"type":"message","id":answer,"parentId":user,"timestamp":format!("2026-09-25T10:00:{:02}.000Z", n * 2 + 1),"message":{"role":"assistant","content":"ok"}}));
            parent = Some(answer);
        }
        entries
    }

    fn visible_turns(contents: &[&str]) -> Vec<PiRegenerateUserMessage> {
        contents
            .iter()
            .map(|content| PiRegenerateUserMessage {
                content: (*content).into(),
                timestamp: 1_758_794_400,
            })
            .collect()
    }

    #[test]
    fn send_after_rewind_forks_before_the_first_removed_turn() {
        // Pi holds 1..7; Kivio was rewound to the third prompt, leaving 1, 2.
        let entries = pi_numbered_turns(7);
        for next in ["3", "something else"] {
            let selected =
                select_pi_regenerate_entry(&entries, Some("a7"), &visible_turns(&["1", "2", next]))
                    .unwrap()
                    .expect("rewound turn");
            assert_eq!(selected["id"], "u3", "next prompt {next:?}");
        }
    }

    #[test]
    fn send_after_rewinding_the_first_prompt_forks_from_the_root() {
        let entries = pi_numbered_turns(3);
        let selected = select_pi_regenerate_entry(&entries, Some("a3"), &visible_turns(&["new"]))
            .unwrap()
            .expect("root turn");
        assert_eq!(selected["id"], "u1");
        assert!(pi_entry_parent_id(selected).is_none());
    }

    #[test]
    fn send_after_a_rewind_that_removed_nothing_native_does_not_fork() {
        // Rewinding a prompt Pi never accepted leaves both histories aligned.
        let entries = pi_numbered_turns(2);
        assert_eq!(
            select_pi_regenerate_entry(&entries, Some("a2"), &visible_turns(&["1", "2", "3"]))
                .unwrap(),
            None
        );
    }

    #[test]
    fn regenerate_can_select_the_root_user_turn() {
        let entries = vec![
            json!({"type":"message","id":"u1","parentId":null,"timestamp":"2026-09-14T10:00:00.000Z","message":{"role":"user","content":"first"}}),
            json!({"type":"message","id":"a1","parentId":"u1","timestamp":"2026-09-14T10:00:01.000Z","message":{"role":"assistant","content":"answer"}}),
        ];
        let visible = vec![PiRegenerateUserMessage {
            content: "first".into(),
            timestamp: 1_757_844_000,
        }];

        let selected = select_pi_regenerate_entry(&entries, Some("a1"), &visible)
            .unwrap()
            .expect("root target");
        assert_eq!(selected["id"], "u1");
        assert_eq!(pi_entry_parent_id(selected), None);
    }

    #[tokio::test]
    async fn regenerate_forks_pi_before_resubmitting_the_visible_user_message() {
        let (client_stdin, server_stdin) = duplex(8192);
        let stdin = Arc::new(Mutex::new(client_stdin));
        let (client_stdout, mut server_stdout) = duplex(8192);
        let server = tokio::spawn(async move {
            let mut requests = BufReader::new(server_stdin).lines();

            let entries: Value = serde_json::from_str(
                &requests
                    .next_line()
                    .await
                    .expect("entries request")
                    .expect("entries line"),
            )
            .expect("entries json");
            assert_eq!(entries["type"], "get_entries");
            let entries_id = entries["id"].as_str().expect("entries id");
            server_stdout
                .write_all(
                    format!(
                        "{}\n",
                        json!({
                            "id": entries_id,
                            "type": "response",
                            "command": "get_entries",
                            "success": true,
                            "data": {
                                "entries": [
                                    {"type":"message","id":"u1","parentId":null,"timestamp":"2026-09-14T10:00:00.000Z","message":{"role":"user","content":"first"}},
                                    {"type":"message","id":"a1","parentId":"u1","timestamp":"2026-09-14T10:00:01.000Z","message":{"role":"assistant","content":[{"type":"text","text":"old answer"}]}},
                                    {"type":"message","id":"u2","parentId":"a1","timestamp":"2026-09-14T10:00:02.000Z","message":{"role":"user","content":"second"}},
                                    {"type":"message","id":"a2","parentId":"u2","timestamp":"2026-09-14T10:00:03.000Z","message":{"role":"assistant","content":[{"type":"text","text":"later answer"}]}}
                                ],
                                "leafId": "a2"
                            }
                        })
                    )
                    .as_bytes(),
                )
                .await
                .expect("entries response");

            let fork: Value = serde_json::from_str(
                &requests
                    .next_line()
                    .await
                    .expect("fork request")
                    .expect("fork line"),
            )
            .expect("fork json");
            assert_eq!(fork["type"], "fork");
            assert_eq!(fork["entryId"], "u2");
            let fork_id = fork["id"].as_str().expect("fork id");
            server_stdout
                .write_all(
                    format!(
                        "{}\n",
                        json!({"id":fork_id,"type":"response","command":"fork","success":true,"data":{"text":"second","cancelled":false}})
                    )
                    .as_bytes(),
                )
                .await
                .expect("fork response");

            let state: Value = serde_json::from_str(
                &requests
                    .next_line()
                    .await
                    .expect("state request")
                    .expect("state line"),
            )
            .expect("state json");
            assert_eq!(state["type"], "get_state");
            let state_id = state["id"].as_str().expect("state id");
            server_stdout
                .write_all(
                    format!(
                        "{}\n",
                        json!({"id":state_id,"type":"response","command":"get_state","success":true,"data":{"sessionId":"forked-session","sessionFile":"C:/tmp/forked.jsonl"}})
                    )
                    .as_bytes(),
                )
                .await
                .expect("state response");
        });

        let mut reader = BufReader::new(client_stdout).lines();
        let (forked, _) = fork_pi_for_regenerate_io(
            &mut reader,
            &stdin,
            &[
                PiRegenerateUserMessage {
                    content: "first".into(),
                    timestamp: 1_757_844_000,
                },
                PiRegenerateUserMessage {
                    content: "second".into(),
                    timestamp: 1_757_844_002,
                },
            ],
        )
        .await
        .expect("fork regenerate");
        server.await.expect("server");
        assert_eq!(forked.session_id, "forked-session");
        assert_eq!(forked.session_path.as_deref(), Some("C:/tmp/forked.jsonl"));
        assert!(forked.forked);
        assert!(!forked.needs_root_prompt);
    }

    #[tokio::test]
    async fn stale_compact_settlement_does_not_hide_next_compact_rejection() {
        for compaction_started in [true, false] {
            let (client_stdin, server_stdin) = duplex(4096);
            let (client_stdout, mut server_stdout) = duplex(4096);
            let server = tokio::spawn(async move {
                let mut requests = BufReader::new(server_stdin).lines();
                for turn in 0..2 {
                    let request: Value =
                        serde_json::from_str(&requests.next_line().await.unwrap().unwrap())
                            .unwrap();
                    assert_eq!(request["type"], "compact");
                    if turn == 1 && compaction_started {
                        server_stdout
                            .write_all(b"{\"type\":\"compaction_start\"}\n")
                            .await
                            .unwrap();
                    }
                    let response = if turn == 0 {
                        json!({"id":1,"type":"response","command":"compact","success":true,"data":{}})
                    } else {
                        json!({"id":1,"type":"response","command":"compact","success":false,"error":"second compact rejected"})
                    };
                    server_stdout
                        .write_all(format!("{response}\n").as_bytes())
                        .await
                        .unwrap();
                    if turn == 0 {
                        server_stdout
                            .write_all(b"{\"type\":\"agent_settled\"}\n")
                            .await
                            .unwrap();
                        let stats: Value =
                            serde_json::from_str(&requests.next_line().await.unwrap().unwrap())
                                .unwrap();
                        assert_eq!(stats["type"], "get_session_stats");
                        let response = json!({"id":stats["id"],"type":"response","command":"get_session_stats",
                            "success":true,"data":{"contextUsage":{"tokens":123,"contextWindow":1000}}});
                        server_stdout
                            .write_all(format!("{response}\n").as_bytes())
                            .await
                            .unwrap();
                    }
                }
            });
            let mut reader = BufReader::new(client_stdout).lines();
            let stdin = Arc::new(Mutex::new(client_stdin));
            let waiters: PiControlWaiters = Arc::new(Mutex::new(HashMap::new()));
            let mut context = None;
            run_pi_rpc_io(
                &TurnDelivery::default(),
                &mut reader,
                &stdin,
                "/compact",
                &[],
                &mut |event| {
                    if let UnifiedAgentEvent::Usage { usage } = event {
                        context = usage.context_tokens;
                    }
                },
                None,
                Some(&waiters),
                || false,
                true,
            )
            .await
            .unwrap();
            assert_eq!(context, Some(123));
            let result = run_pi_rpc_io(
                &TurnDelivery::default(),
                &mut reader,
                &stdin,
                "/compact",
                &[],
                &mut |_| {},
                None,
                Some(&waiters),
                || false,
                true,
            )
            .await;
            server.await.unwrap();
            assert!(result.as_ref().is_err_and(|error| error.contains("second compact rejected")),
            "second compact rejection was lost (compaction_started={compaction_started}): {result:?}");
        }
    }
    #[tokio::test]
    async fn stale_settlement_after_compact_cannot_finish_the_next_prompt() {
        let (client_stdin, server_stdin) = duplex(4096);
        let (client_stdout, mut server_stdout) = duplex(4096);
        let server = tokio::spawn(async move {
            let mut requests = BufReader::new(server_stdin).lines();
            let compact = requests
                .next_line()
                .await
                .expect("compact read")
                .expect("compact request");
            let compact: Value = serde_json::from_str(&compact).expect("compact json");
            assert_eq!(compact["type"], "compact");
            for event in [
                json!({
                    "type": "compaction_end",
                    "reason": "manual",
                    "aborted": false,
                    "result": {"tokensBefore": 100, "estimatedTokensAfter": 10},
                }),
                json!({
                    "id": 1,
                    "type": "response",
                    "command": "compact",
                    "success": true,
                    "data": {"tokensBefore": 100, "estimatedTokensAfter": 10},
                }),
                json!({"type": "agent_settled"}),
            ] {
                server_stdout
                    .write_all(format!("{event}\n").as_bytes())
                    .await
                    .expect("compact event");
            }

            let prompt = requests
                .next_line()
                .await
                .expect("prompt read")
                .expect("prompt request");
            let prompt: Value = serde_json::from_str(&prompt).expect("prompt json");
            assert_eq!(prompt["message"], "after compact");
            for event in [
                json!({"id": 1, "type": "response", "command": "prompt", "success": true}),
                json!({
                    "type": "message_update",
                    "assistantMessageEvent": {"type": "text_delta", "delta": "real answer"},
                }),
                json!({"type": "agent_end"}),
                json!({"type": "agent_settled"}),
            ] {
                server_stdout
                    .write_all(format!("{event}\n").as_bytes())
                    .await
                    .expect("prompt event");
            }
        });

        let mut reader = BufReader::new(client_stdout).lines();
        let stdin = Arc::new(Mutex::new(client_stdin));
        run_pi_rpc_io(
            &TurnDelivery::default(),
            &mut reader,
            &stdin,
            "/compact",
            &[],
            &mut |_| {},
            None,
            None,
            || false,
            true,
        )
        .await
        .expect("compact turn");
        let mut text = String::new();
        run_pi_rpc_io(
            &TurnDelivery::default(),
            &mut reader,
            &stdin,
            "after compact",
            &[],
            &mut |event| {
                if let UnifiedAgentEvent::TextDelta { delta } = event {
                    text.push_str(&delta);
                }
            },
            None,
            None,
            || false,
            true,
        )
        .await
        .expect("prompt turn");
        server.await.expect("server");
        assert_eq!(text, "real answer");
    }

    #[tokio::test]
    async fn leftover_btw_entries_cannot_finish_the_next_prompt() {
        let (client_stdin, server_stdin) = duplex(4096);
        let (client_stdout, mut server_stdout) = duplex(4096);
        let server = tokio::spawn(async move {
            let mut requests = BufReader::new(server_stdin).lines();
            let _first = requests
                .next_line()
                .await
                .expect("first prompt")
                .expect("first line");
            for event in [
                json!({"id": 1, "type": "response", "command": "prompt", "success": true}),
                json!({"id": "kivio-btw-entries", "type": "response", "command": "get_entries", "success": true, "data": {"entries": []}}),
                json!({"type": "agent_settled"}),
                json!({"id": "kivio-btw-entries", "type": "response", "command": "get_entries", "success": true, "data": {"entries": []}}),
            ] {
                server_stdout
                    .write_all(format!("{event}\n").as_bytes())
                    .await
                    .expect("write first turn");
            }

            let prompt = loop {
                let line = requests
                    .next_line()
                    .await
                    .expect("follow-up request")
                    .expect("request line");
                let value: Value = serde_json::from_str(&line).expect("request json");
                // /btw with a question also writes get_entries on the same stdin; skip it.
                if value.get("type").and_then(Value::as_str) == Some("get_entries") {
                    continue;
                }
                break value;
            };
            assert_eq!(prompt["type"], "prompt");
            assert_eq!(prompt["message"], "follow up");
            for event in [
                json!({"id": 1, "type": "response", "command": "prompt", "success": true}),
                json!({
                    "type": "message_update",
                    "assistantMessageEvent": {"type": "text_delta", "delta": "still here"},
                }),
                json!({"type": "agent_end"}),
                json!({"type": "agent_settled"}),
            ] {
                server_stdout
                    .write_all(format!("{event}\n").as_bytes())
                    .await
                    .expect("write second turn");
            }
        });

        let mut reader = BufReader::new(client_stdout).lines();
        let stdin = Arc::new(Mutex::new(client_stdin));
        run_pi_rpc_io(
            &TurnDelivery::default(),
            &mut reader,
            &stdin,
            "/btw leftover",
            &[],
            &mut |_| {},
            None,
            None,
            || false,
            true,
        )
        .await
        .expect("btw turn");
        let mut text = String::new();
        run_pi_rpc_io(
            &TurnDelivery::default(),
            &mut reader,
            &stdin,
            "follow up",
            &[],
            &mut |event| {
                if let UnifiedAgentEvent::TextDelta { delta } = event {
                    text.push_str(&delta);
                }
            },
            None,
            None,
            || false,
            true,
        )
        .await
        .expect("follow-up turn");
        server.await.expect("server");
        assert_eq!(text, "still here");
    }

    #[test]
    fn missing_pi_session_file_is_not_a_successful_resume() {
        assert!(!pi_native_session_present(
            "kivio-missing-session-id-for-test",
            Path::new(r"E:\ZM database\kivioC"),
        ));
        assert!(!pi_resume_is_live(
            Path::new(r"C:\npm\pi.cmd"),
            "kivio-missing-session-id-for-test",
            Path::new(r"E:\ZM database\kivioC"),
        ));
        assert!(pi_resume_is_live(
            Path::new(r"\\wsl$\Ubuntu\usr\bin\pi"),
            "kivio-missing-session-id-for-test",
            Path::new(r"E:\ZM database\kivioC"),
        ));
        assert!(is_missing_pi_session_error("Pi session \"abc\" not found"));
        assert!(!is_missing_pi_session_error("Pi RPC timed out"));
    }

    #[test]
    fn encode_pi_session_cwd_matches_pi_cli() {
        assert_eq!(
            encode_pi_session_cwd(Path::new(r"E:\ZM database\kivioC")),
            "--E--ZM database-kivioC--"
        );
        assert_eq!(
            encode_pi_session_cwd(Path::new(
                r"C:\Users\11028\AppData\Roaming\com.zmair.kivio\chat-workspaces\conv_7a684c05-38f0-484e-9b5c-3a38c2c38289"
            )),
            "--C--Users-11028-AppData-Roaming-com.zmair.kivio-chat-workspaces-conv_7a684c05-38f0-484e-9b5c-3a38c2c38289--"
        );
    }

    #[test]
    fn pi_native_session_present_finds_cwd_encoded_timestamp_jsonl() {
        let root = std::env::temp_dir().join(format!(
            "kivio-pi-sess-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("time")
                .as_nanos()
        ));
        let cwd = Path::new(r"E:\ZM database\kivioC");
        let dir = root.join(encode_pi_session_cwd(cwd));
        std::fs::create_dir_all(&dir).expect("session dir");
        let id = "01a032ac-ca3e-74c1-86c8-97a023960553";
        std::fs::write(
            dir.join(format!("2026-08-24T07-29-39-902Z_{id}.jsonl")),
            "{}\n",
        )
        .expect("jsonl");
        assert!(pi_native_session_present_in(&root, id, Some(cwd)));
        assert!(!pi_native_session_present_in(
            &root,
            id,
            Some(Path::new(r"E:\other-project"))
        ));
        assert!(!pi_native_session_present_in(&root, "other-id", Some(cwd)));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn parse_pi_models_real_aligned_table() {
        // Real `pi --list-models` output: header + 6 space-aligned columns.
        let out = "provider          model          context  max-out  thinking  images\n\
                   zmfooogreencloud  mimo-v2.5-pro  128K     8.2K     no        no\n\
                   zmfooogreencloud  minimax-m2.7   128K     8.2K     no        no";
        let models = parse_pi_models(out).unwrap();
        assert!(models
            .iter()
            .any(|m| m.id == "zmfooogreencloud/mimo-v2.5-pro"));
        assert!(models
            .iter()
            .any(|m| m.id == "zmfooogreencloud/minimax-m2.7"));
        // Generic provider models must NOT appear (those were the bogus fallback).
        assert!(!models.iter().any(|m| m.id.starts_with("anthropic/")));
    }

    #[test]
    fn parse_pi_model_thinking_reads_column_by_header() {
        let out = "provider          model          context  max-out  thinking  images\n\
                   edgefn            DeepSeek-Flash 128K     8.2K     no        no\n\
                   kivio-p           claude-son-5   1M       128K     yes       yes";
        let thinking = parse_pi_model_thinking(out);
        assert_eq!(thinking.get("edgefn/DeepSeek-Flash"), Some(&false));
        assert_eq!(thinking.get("kivio-p/claude-son-5"), Some(&true));
        // 表头缺 thinking 列 → 空表（未知，不隐藏档位）。
        assert!(parse_pi_model_thinking("provider model context\na b 1K").is_empty());
        assert!(parse_pi_model_thinking("").is_empty());
    }

    #[tokio::test]
    async fn pi_subagent_tool_and_async_widget_emit_enriched_input_and_progress() {
        let mut events = Vec::new();
        map_pi_rpc_event(
            &json!({
                "type": "tool_execution_start",
                "toolCallId": "pi_sub_fg",
                "toolName": "subagent",
                "args": { "agent": "scout", "task": "Inspect router" }
            }),
            &mut |event| events.push(event),
        );
        map_pi_rpc_event(
            &json!({
                "type": "tool_execution_end",
                "toolCallId": "pi_sub_fg",
                "toolName": "subagent",
                "args": { "agent": "scout", "task": "Inspect router" },
                "isError": false,
                "result": {
                    "content": [],
                    "details": {
                        "mode": "single",
                        "results": [{
                            "agent": "scout",
                            "task": "Inspect router",
                            "model": "anthropic/claude-haiku-4-5",
                            "exitCode": 1,
                            "stopReason": "error",
                            "errorMessage": "subagent crashed"
                        }]
                    }
                }
            }),
            &mut |event| events.push(event),
        );
        assert!(events.iter().any(|event| matches!(
            event,
            UnifiedAgentEvent::ToolInputUpdated { tool_use_id, input }
                if tool_use_id == "pi_sub_fg" && input["model"] == "anthropic/claude-haiku-4-5"
        )));
        assert!(events.iter().any(|event| matches!(
            event,
            UnifiedAgentEvent::ToolResult { tool_use_id, content, is_error: true, .. }
                if tool_use_id == "pi_sub_fg" && content == "subagent crashed"
        )));

        // Async launch + subagent-async widget must emit receipt + SubagentProgress, never StatusNote JSON.
        events.clear();
        map_pi_rpc_event(
            &json!({
                "type": "tool_execution_end",
                "toolCallId": "pi_sub_bg",
                "toolName": "subagent",
                "args": { "agent": "worker", "task": "Background check", "async": true },
                "isError": false,
                "result": {
                    "content": [{ "type": "text", "text": "Queued async subagent" }],
                    "details": { "asyncId": "async_42", "results": [] }
                }
            }),
            &mut |event| events.push(event),
        );
        assert!(events.iter().any(|event| matches!(
            event,
            UnifiedAgentEvent::ToolResult { tool_use_id, content, is_error: false, .. }
                if tool_use_id == "pi_sub_bg" && content == "started subagent async_42"
        )));

        let sink_writer: SharedPiWriter<Vec<u8>> = Arc::new(Mutex::new(Vec::new()));
        let mut widget_events = Vec::new();
        handle_pi_auxiliary_event(
            &json!({
                "type": "extension_ui_request",
                "id": "w1",
                "method": "setWidget",
                "widgetKey": "subagent-async",
                "widgetLines": [
                    r#"PI_SUBAGENT_ASYNC_JSON:{"runs":[{"id":"async_42","state":"complete","summary":"Async worker finished","children":[{"kind":"step","id":"s1","agent":"worker","state":"complete"}]}]}"#
                ]
            }),
            &sink_writer,
            &mut |event| widget_events.push(event),
            None,
            None,
            &|| false,
        )
        .await
        .expect("handle widget");
        assert!(widget_events.iter().any(|event| matches!(
            event,
            UnifiedAgentEvent::SubagentProgress { task_id, status, preview, steps }
                if task_id == "async_42" && status == "completed" && preview == "Async worker finished" && steps == &vec!["worker".to_string()]
        )));
        assert!(!widget_events
            .iter()
            .any(|event| matches!(event, UnifiedAgentEvent::StatusNote { .. })));
    }
}

#[cfg(test)]
#[path = "pi_rpc_replay_tests.rs"]
mod replay_tests;
