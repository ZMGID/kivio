use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::external_agents::diagnostics::{AgentStdin, AgentStdout};
use crate::external_agents::spawn::AgentChild as Child;
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWrite, AsyncWriteExt, BufReader, Lines};
use tokio::sync::mpsc;
use tokio::time::timeout;

use super::acp_terminal::{AcpTerminalHost, TerminalReply};
use crate::external_agents::providers::antigravity::{
    antigravity_supports_prompt_steer, AntigravityOutcomeWatcher, AntigravityReplyText,
};
use crate::external_agents::session::live::{
    ApprovalAsk, ApprovalBridge, ApprovalDecision, SessionCommand, TurnDelivery,
};
use crate::external_agents::stream::{usage_from_parts, CliUsageParts};
use crate::external_agents::types::{
    default_model_option, ExternalCliSlashCommand, RuntimeModelOption, UnifiedAgentEvent,
};
use crate::proc::NoConsoleWindow;

const ACP_PROTOCOL_VERSION: i64 = 1;

#[path = "acp_grok_subagents.rs"]
mod grok_subagents;
#[path = "acp_hermes_questions.rs"]
mod hermes_questions;
use grok_subagents::GrokSubagents;
pub(crate) use grok_subagents::LateSubagentSink;

fn cli_protocol_cwd(bin: &Path, cwd: &Path) -> PathBuf {
    crate::external_agents::wsl::path_for_cli(bin, cwd)
}

/// ACP 模型探测结果：模型列表 + CLI 当前配置的模型/推理等级（用于胶囊回填，见 R "同步 CLI 当前配置"）。
pub struct AcpModelsProbe {
    pub models: Vec<RuntimeModelOption>,
    pub current_model: Option<String>,
    pub current_reasoning: Option<String>,
    /// CLI 在 `configOptions` 里自报的推理档位选项（如 kimi 的 `thinking`：low/high/max）。
    /// 空 = 该 CLI 不暴露档位，前端退回 `def.reasoning_options` 静态表。
    pub reasoning_options: Vec<RuntimeModelOption>,
    /// 按模型自报的推理档位（如 grok 的 `availableModels[]._meta.reasoningEfforts`）。
    pub reasoning_by_model: HashMap<String, Vec<RuntimeModelOption>>,
}

/// Handshake timeouts (缺陷 4 / R3): Paseo uses 60s; desktop starts at 30s. `initialize` and
/// `session/new` each get their own budget so a slow one doesn't starve the other.
const ACP_INITIALIZE_TIMEOUT: Duration = Duration::from_secs(30);
const ACP_SESSION_NEW_TIMEOUT: Duration = Duration::from_secs(30);
/// Long conversations replay history and start MCP servers during `session/load` /
/// `session/resume` and can exceed the 30s fresh-session timeout (matching Codex's 120s).
const ACP_SESSION_RESUME_TIMEOUT: Duration = Duration::from_secs(120);

use crate::external_agents::spawn::{fold_stderr, join_stderr_tail as join_tail};

fn kivio_mcp_servers(
    initialize_result: &Value,
    mcp: Option<(&str, &str)>,
) -> Result<Vec<Value>, String> {
    use crate::app_mcp::{stdio, SERVER_NAME};

    let Some((url, authorization)) = mcp else {
        return Ok(Vec::new());
    };
    if initialize_result
        .pointer("/agentCapabilities/mcpCapabilities/http")
        .and_then(Value::as_bool)
        == Some(true)
    {
        return Ok(vec![json!({
            "type": "http", "name": SERVER_NAME, "url": url,
            "headers": [{ "name": "Authorization", "value": authorization }],
        })]);
    }
    let executable = std::env::current_exe().map_err(|e| format!("Find MCP bridge: {e}"))?;
    #[cfg(test)]
    let executable = std::env::var_os("KIVIO_TEST_MCP_BRIDGE")
        .map(std::path::PathBuf::from)
        .unwrap_or(executable);
    let command = executable
        .to_str()
        .ok_or("MCP bridge executable path is not valid UTF-8")?;
    Ok(vec![json!({
        "name": SERVER_NAME, "command": command, "args": [stdio::STDIO_MCP_BRIDGE_ARG],
        "env": [
            { "name": stdio::URL_ENV, "value": url },
            { "name": stdio::AUTH_ENV, "value": authorization },
        ],
    })])
}

fn build_session_new_params(
    cwd: &Path,
    mcp_servers: &[Value],
    additional_directories: Option<&[String]>,
) -> Value {
    build_session_new_params_with_meta(cwd, mcp_servers, additional_directories, None)
}

fn build_session_new_params_with_meta(
    cwd: &Path,
    mcp_servers: &[Value],
    additional_directories: Option<&[String]>,
    meta: Option<Value>,
) -> Value {
    let mut params = json!({
        "cwd": cwd.to_string_lossy(),
        "mcpServers": mcp_servers,
    });
    if let Some(dirs) = additional_directories {
        params["additionalDirectories"] = json!(dirs);
    }
    if let Some(meta) = meta {
        params["_meta"] = meta;
    }
    params
}

/// Resolve native ACP `session/new` `_meta` system instructions vs. first-turn prompt fallback.
///
/// - `grok` accepts `_meta.rules` on `session/new` (persisted with the session across `session/load`).
/// - `antigravity` advertises `agentCapabilities._meta.antigravity.systemPrompt.append: true` at
///   `initialize` and accepts `_meta.antigravity.systemPrompt.append` on `session/new`; older
///   binaries without that capability fall back to prepending `<kivio_instructions>` on turn 1.
fn acp_session_new_instructions_meta(
    agent_id: &str,
    init_result: &Value,
    session_instructions: Option<&str>,
) -> (Option<Value>, Option<String>) {
    let Some(text) = session_instructions
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return (None, None);
    };
    match agent_id {
        "grok" => (Some(json!({ "rules": text })), None),
        "antigravity" => {
            if init_result
                .pointer("/agentCapabilities/_meta/antigravity/systemPrompt/append")
                .and_then(Value::as_bool)
                == Some(true)
            {
                (
                    Some(json!({ "antigravity": { "systemPrompt": { "append": text } } })),
                    None,
                )
            } else {
                (None, Some(text.to_string()))
            }
        }
        _ => (None, None),
    }
}

fn build_session_load_params(
    cwd: &Path,
    session_id: &str,
    mcp_servers: &[Value],
    additional_directories: Option<&[String]>,
) -> Value {
    let mut params = build_session_new_params(cwd, mcp_servers, additional_directories);
    params["sessionId"] = json!(session_id);
    params
}

/// `session/load` 的目标会话在 CLI 那边已经不存在。握手超时 / Method not found 不是这个。
pub fn is_missing_acp_session_error(err: &str) -> bool {
    let lower = err.to_ascii_lowercase();
    if lower.contains("timeout")
        || lower.contains("method not found")
        || lower.contains("-32601")
        || lower.contains("exited during handshake")
    {
        return false;
    }
    let mentions_session =
        lower.contains("session") || lower.contains("sessionid") || lower.contains("session/load");
    let gone = lower.contains("not found")
        || lower.contains("no such")
        || lower.contains("unknown session")
        || lower.contains("does not exist")
        || lower.contains("is gone");
    mentions_session && gone
}

async fn write_rpc(
    stdin: &mut (impl AsyncWrite + Unpin),
    id: u64,
    method: &str,
    params: Value,
) -> Result<(), String> {
    write_rpc_line(
        stdin,
        json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        }),
    )
    .await
}

async fn write_rpc_result(
    stdin: &mut (impl AsyncWrite + Unpin),
    id: &Value,
    result: Value,
) -> Result<(), String> {
    write_rpc_line(
        stdin,
        json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": result,
        }),
    )
    .await
}

async fn write_rpc_error(
    stdin: &mut (impl AsyncWrite + Unpin),
    id: &Value,
    code: i64,
    message: &str,
) -> Result<(), String> {
    write_rpc_line(
        stdin,
        json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": { "code": code, "message": message },
        }),
    )
    .await
}

async fn write_session_cancel(
    stdin: &mut (impl AsyncWrite + Unpin),
    session_id: &str,
) -> Result<(), String> {
    write_rpc_line(
        stdin,
        json!({
            "jsonrpc": "2.0",
            "method": "session/cancel",
            "params": { "sessionId": session_id },
        }),
    )
    .await
}

async fn write_rpc_line(
    stdin: &mut (impl AsyncWrite + Unpin),
    payload: Value,
) -> Result<(), String> {
    let mut line = serde_json::to_string(&payload).map_err(|e| e.to_string())?;
    line.push('\n');
    stdin
        .write_all(line.as_bytes())
        .await
        .map_err(|e| e.to_string())
}

fn agent_supports_additional_directories(initialize_result: &Value) -> bool {
    if initialize_result
        .pointer("/agentCapabilities/sessionCapabilities/additionalDirectories")
        .and_then(Value::as_bool)
        == Some(true)
    {
        return true;
    }
    initialize_result
        .pointer("/capabilities/session/additionalDirectories")
        .and_then(Value::as_bool)
        == Some(true)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum AcpClientMode {
    Probe,
    AgentTerminal,
    HostTerminal,
}

impl AcpClientMode {
    fn live(agent_id: &str) -> Self {
        if agent_id == "antigravity" {
            Self::AgentTerminal
        } else {
            Self::HostTerminal
        }
    }
}

fn acp_initialize_params(mode: AcpClientMode) -> Value {
    let mut client_capabilities = json!({ "terminal": mode == AcpClientMode::HostTerminal });
    if mode != AcpClientMode::Probe {
        client_capabilities["elicitation"] = json!({ "form": {} });
    }
    json!({
        "protocolVersion": ACP_PROTOCOL_VERSION,
        "clientCapabilities": client_capabilities,
        "clientInfo": {
            "name": "kivio",
            "title": "Kivio",
            "version": env!("CARGO_PKG_VERSION"),
        },
    })
}

fn format_rpc_error_message(error: &Value) -> Option<String> {
    let message = error.get("message").and_then(Value::as_str)?;
    let data = &error["data"];
    let mut parts = vec![message.to_owned()];
    let status = &data["statusCode"];
    if !status.is_null() {
        let status = status
            .as_str()
            .map(str::to_owned)
            .unwrap_or_else(|| status.to_string());
        parts.push(format!("statusCode: {status}"));
    }
    for value in std::iter::once(data)
        .filter(|data| data.is_string())
        .chain(
            [
                "message",
                "responseBody",
                "details",
                "detail",
                "error",
                "reason",
                "code",
            ]
            .into_iter()
            .filter_map(|key| data.get(key)),
        )
        .filter(|value| !value.is_null())
    {
        let part = value
            .as_str()
            .map(|text| text.trim().to_owned())
            .unwrap_or_else(|| value.to_string());
        if !part.is_empty() && !parts.contains(&part) {
            parts.push(part);
        }
    }
    Some(crate::external_agents::spawn::redact_stderr_secrets(
        &parts.join(": "),
    ))
}

fn rpc_error_message(value: &Value) -> Option<String> {
    let error = value.get("error")?;
    if let Some(message) = format_rpc_error_message(error) {
        return Some(message);
    }
    error.get("code").map(|c| c.to_string())
}

enum AcpFrame {
    Request {
        id: Value,
        method: String,
        params: Value,
    },
    Notification {
        method: String,
        params: Value,
    },
    Response {
        id: Value,
        result: Result<Value, String>,
    },
}

fn decode_acp_frame(line: &str) -> Result<AcpFrame, String> {
    let invalid = || "ACP protocol error: invalid JSON-RPC envelope".to_string();
    let Value::Object(mut fields) = serde_json::from_str(line)
        .map_err(|e| format!("ACP protocol error: invalid JSON-RPC line ({e})"))?
    else {
        return Err(invalid());
    };
    if fields.remove("jsonrpc").as_ref().and_then(Value::as_str) != Some("2.0") {
        return Err(invalid());
    }
    let id = fields.remove("id");
    let valid_id = |id: &Value| id.is_string() || id.is_number();
    let result = fields.remove("result");
    let error = fields.remove("error");
    let params = fields.remove("params");
    if let Some(method) = fields.remove("method") {
        if result.is_some()
            || error.is_some()
            || params
                .as_ref()
                .is_some_and(|p| !p.is_object() && !p.is_array())
        {
            return Err(invalid());
        }
        let Value::String(method) = method else {
            return Err(invalid());
        };
        let params = params.unwrap_or(Value::Null);
        return match id {
            Some(id) if valid_id(&id) => Ok(AcpFrame::Request { id, method, params }),
            None => Ok(AcpFrame::Notification { method, params }),
            _ => Err(invalid()),
        };
    }
    if params.is_some() {
        return Err(invalid());
    }
    let id = id.ok_or_else(invalid)?;
    let result = match (result, error) {
        (Some(result), None) if valid_id(&id) => Ok(result),
        (None, Some(error)) if valid_id(&id) || id.is_null() => {
            let code = error
                .get("code")
                .filter(|code| code.is_i64() || code.is_u64());
            match (code, format_rpc_error_message(&error)) {
                (Some(_), Some(message)) => Err(message),
                _ => return Err(invalid()),
            }
        }
        _ => return Err(invalid()),
    };
    Ok(AcpFrame::Response { id, result })
}

fn acp_session_update<'a>(
    params: &'a Value,
    session_id: &str,
) -> Option<&'a serde_json::Map<String, Value>> {
    if params.get("sessionId").and_then(Value::as_str) != Some(session_id) {
        return None;
    }
    params.get("update")?.as_object()
}

/// 从 ACP modelId 的方括号参数里抠出上下文窗口提示。
///
/// cursor 实测形态（`session/new` 的 `models.availableModels[]`）：
/// ```text
/// claude-opus-5[thinking=true,context=300k,effort=high,fast=false]
/// gpt-5.6-sol[context=272k,reasoning=medium,fast=false]
/// composer-2.5[fast=true]        <- 无 context，返回 None
/// ```
/// 32 个模型中 13 个带 `context=`，且**全部没有** `_meta.totalContextTokens`
/// （那是 grok 的形态）——不解析这里 cursor 的分母就永远没来源。
///
/// 复用 `context::parse_context_window_label`（"300k" → 300000，支持 K/M 后缀与浮点）。
/// 没有方括号、没有 `context=`、值解析不出来时一律 `None`——**不猜**。
fn context_window_from_model_id_params(model_id: &str) -> Option<u32> {
    let start = model_id.find('[')?;
    let end = model_id[start + 1..].find(']')? + start + 1;
    model_id[start + 1..end]
        .split(',')
        .filter_map(|param| param.split_once('='))
        .find(|(key, _)| key.trim().eq_ignore_ascii_case("context"))
        .and_then(|(_, value)| {
            crate::external_agents::context::parse_context_window_label(value.trim())
        })
}

fn reported_model_window(model: &Value) -> Option<u32> {
    let tokens = model.pointer("/_meta/totalContextTokens")?.as_u64()?;
    u32::try_from(tokens).ok().filter(|tokens| *tokens > 0)
}

fn flatten_config_select_options(option: &Value) -> Vec<&Value> {
    let mut out = Vec::new();
    let Some(options) = option.get("options").and_then(Value::as_array) else {
        return out;
    };
    for entry in options {
        if entry.get("value").is_some() || entry.get("id").is_some() {
            out.push(entry);
        } else if let Some(nested) = entry.get("options").and_then(Value::as_array) {
            out.extend(nested.iter());
        }
    }
    out
}

/// A session may send picker names, its selected id, and model metadata in separate frames.
#[derive(Default)]
struct AcpModelCatalog {
    grok: bool,
    slash_commands: super::live::SessionSlashCommands,
    models: Vec<RuntimeModelOption>,
    indices: HashMap<String, usize>,
    current_model: Option<String>,
    live_config: serde_json::Map<String, Value>,
}

impl AcpModelCatalog {
    fn from_initialize(agent_id: &str, initialize: &Value, resumed: bool) -> Self {
        let mut catalog = Self {
            grok: agent_id == "grok",
            ..Self::default()
        };
        if let Some(commands) = grok_initialize_commands(catalog.grok, initialize) {
            catalog.slash_commands.replace(commands);
        }
        if let Some(models) = initialize.pointer("/_meta/modelState") {
            catalog.merge_model_state(models, true, true);
            // Initialize describes the launch default. A loaded conversation may use another model.
            if resumed {
                catalog.current_model = None;
            }
        }
        catalog
    }

    fn merge(&mut self, value: &serde_json::Map<String, Value>) {
        let mut selector_had_current = false;
        let mut selector_had_options = false;
        if let Some(options) = value.get("configOptions").and_then(Value::as_array) {
            for selector in options.iter().filter(|option| {
                option.get("id").and_then(Value::as_str) == Some("model")
                    || option.get("category").and_then(Value::as_str) == Some("model")
            }) {
                if let Some(id) = selector
                    .get("currentValue")
                    .and_then(Value::as_str)
                    .and_then(|id| normalize_opt(Some(id)))
                {
                    self.current_model = Some(id);
                    selector_had_current = true;
                }
                for option in flatten_config_select_options(selector) {
                    let id = option.get("value").or_else(|| option.get("id"));
                    if self.merge_option(id, option, true, true) {
                        selector_had_options = true;
                    }
                }
            }
        }
        if let Some(models) = value.get("models") {
            // `configOptions` is the authoritative model selector when present (e.g. Antigravity
            // exposes separated base models in `configOptions` alongside legacy effort-suffixed
            // entries in `models.availableModels`). Only enrich matching entries in that case.
            self.merge_model_state(models, !selector_had_current, !selector_had_options);
        }
    }

    fn merge_model_state(&mut self, models: &Value, allow_current: bool, allow_insert: bool) {
        if allow_current {
            if let Some(id) = models.get("currentModelId").and_then(Value::as_str) {
                self.current_model = normalize_opt(Some(id));
            }
        }
        self.merge_available_models_mode(models, allow_insert);
    }

    fn merge_available_models(&mut self, models: &Value) {
        self.merge_available_models_mode(models, true);
    }

    fn merge_available_models_mode(&mut self, models: &Value, allow_insert: bool) {
        if let Some(available) = models.get("availableModels").and_then(Value::as_array) {
            for model in available {
                self.merge_option(model.get("modelId"), model, false, allow_insert);
            }
        }
    }

    fn merge_option(
        &mut self,
        id: Option<&Value>,
        option: &Value,
        picker: bool,
        allow_insert: bool,
    ) -> bool {
        let Some(id) = id
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty() && *id != "default")
        else {
            return false;
        };
        let index = match self.indices.get(id).copied() {
            Some(index) => index,
            None if allow_insert => {
                let index = self.models.len();
                self.models.push(RuntimeModelOption {
                    id: id.to_owned(),
                    label: id.to_owned(),
                    capabilities: None,
                    context_window_tokens: context_window_from_model_id_params(id),
                });
                self.indices.insert(id.to_owned(), index);
                index
            }
            None => return false,
        };
        let model = &mut self.models[index];
        if let Some(name) = option.get("name").and_then(Value::as_str) {
            if picker || model.label == id {
                model.label = name.to_owned();
            }
        }
        if let Some(window) = reported_model_window(option) {
            model.context_window_tokens = Some(window);
        }
        true
    }

    fn handshake<'a>(
        &'a mut self,
        session_id: Option<&'a str>,
        requested_model: Option<&'a str>,
    ) -> Option<AcpModelHandshake<'a>> {
        Some(AcpModelHandshake {
            catalog: self,
            session_id,
            requested_model,
        })
    }

    fn window(&self, receipt_model: Option<&str>) -> Option<u64> {
        receipt_model
            .or(self.current_model.as_deref())
            .and_then(|id| self.model(id))
            .and_then(|model| model.context_window_tokens)
            .map(u64::from)
    }

    fn model(&self, id: &str) -> Option<&RuntimeModelOption> {
        self.indices.get(id).map(|index| &self.models[*index])
    }

    fn into_options(self) -> Option<Vec<RuntimeModelOption>> {
        if self.models.is_empty() {
            return None;
        }
        let mut default = default_model_option();
        if let Some(current) = self.current_model.as_deref().and_then(|id| self.model(id)) {
            default.label = format!("Default ({})", current.label);
            default.context_window_tokens = current.context_window_tokens;
        }
        let mut out = Vec::with_capacity(self.models.len() + 1);
        out.push(default);
        out.extend(self.models.into_iter().map(|mut model| {
            if model.label != model.id {
                model.label = format!("{} ({})", model.label, model.id);
            }
            model
        }));
        Some(out)
    }

    /// Keep clean display names (e.g. `"Gemini 4 Neon"`, `"Orchestrator (Neon)"`) and only append
    /// ` (id)` when multiple distinct model IDs share the same display name.
    fn into_disambiguated_options(self) -> Option<Vec<RuntimeModelOption>> {
        if self.models.is_empty() {
            return None;
        }
        let mut default = default_model_option();
        if let Some(current) = self.current_model.as_deref().and_then(|id| self.model(id)) {
            default.label = format!("Default ({})", current.label);
            default.context_window_tokens = current.context_window_tokens;
        }
        let mut seen_names: HashSet<String> = HashSet::new();
        let mut out = Vec::with_capacity(self.models.len() + 1);
        out.push(default);
        for mut model in self.models {
            let trimmed = model.label.trim();
            let base = if trimmed.is_empty() {
                model.id.clone()
            } else {
                trimmed.to_string()
            };
            if seen_names.contains(&base) && base != model.id {
                model.label = format!("{base} ({})", model.id);
            } else {
                model.label = base.clone();
            }
            seen_names.insert(base);
            out.push(model);
        }
        Some(out)
    }
}

struct AcpModelHandshake<'a> {
    catalog: &'a mut AcpModelCatalog,
    session_id: Option<&'a str>,
    requested_model: Option<&'a str>,
}

enum AcpModelNotice<'a> {
    Commands(&'a str, &'a serde_json::Map<String, Value>),
    Available(&'a Value),
    Config(&'a str, &'a serde_json::Map<String, Value>),
    Mode(&'a str, &'a str),
    Selected(&'a str, &'a str),
}

impl<'a> AcpModelNotice<'a> {
    fn parse(method: &str, params: &'a Value) -> Option<Self> {
        if method == "_x.ai/models/update" {
            return params
                .get("availableModels")?
                .is_array()
                .then_some(Self::Available(params));
        }
        let session = params.get("sessionId")?.as_str()?;
        let update = params.get("update")?.as_object()?;
        if is_acp_child_update(update) {
            return None;
        }
        match method {
            "session/update"
                if update.get("sessionUpdate").and_then(Value::as_str)
                    == Some("available_commands_update")
                    && ["availableCommands", "available_commands"]
                        .iter()
                        .any(|key| update.get(*key).is_some_and(Value::is_array)) =>
            {
                Some(Self::Commands(session, update))
            }
            "session/update"
                if update.contains_key("models") || update.contains_key("configOptions") =>
            {
                Some(Self::Config(session, update))
            }
            "session/update" if update.get("sessionUpdate")?.as_str()? == "current_mode_update" => {
                Some(Self::Mode(session, update.get("currentModeId")?.as_str()?))
            }
            "_x.ai/session_notification"
                if update.get("sessionUpdate")?.as_str()? == "model_changed" =>
            {
                Some(Self::Selected(session, update.get("model_id")?.as_str()?))
            }
            _ => None,
        }
    }

    fn apply(self, catalog: &mut AcpModelCatalog, session_id: Option<&str>) {
        match self {
            // The unscoped catalog includes a launch default, distinct from a loaded session.
            Self::Commands(id, update) if Some(id) == session_id => {
                if let Some(commands) = parse_available_commands(update, catalog.grok) {
                    catalog.slash_commands.replace(commands);
                }
            }
            Self::Available(models) => catalog.merge_available_models(models),
            Self::Config(id, config) if Some(id) == session_id => {
                catalog.merge(config);
                if let Some(options) = config.get("configOptions") {
                    catalog
                        .live_config
                        .insert("configOptions".into(), options.clone());
                    if options.as_array().is_some_and(|options| {
                        options.iter().any(|option| {
                            option["category"] == "mode" && option["currentValue"].is_string()
                        })
                    }) {
                        catalog.live_config.remove("currentModeId");
                    }
                }
            }
            Self::Mode(id, mode) if Some(id) == session_id => {
                catalog
                    .live_config
                    .insert("currentModeId".into(), json!(mode));
            }
            Self::Selected(id, model) if Some(id) == session_id => {
                catalog.current_model = normalize_opt(Some(model))
            }
            _ => {}
        }
    }
}

/// 测试替身：复刻 `detect_acp_models` 读循环的行处理（跳空行 / 跳非 JSON banner / 合并
/// result 与异步 session/update 推送），不启子进程。生产循环与此共用 `AcpModelCatalog`。
#[cfg(test)]
fn collect_acp_models_from_lines(lines: &[&str]) -> Option<Vec<RuntimeModelOption>> {
    let mut catalog = AcpModelCatalog::default();
    for line in lines {
        if line.trim().is_empty() {
            continue;
        }
        let value: Value = match serde_json::from_str(line.trim()) {
            Ok(v) => v,
            Err(_) => continue,
        };
        if value.get("method").and_then(Value::as_str) == Some("_x.ai/models/update") {
            if let Some(models) = value.get("params") {
                catalog.merge_available_models(models);
            }
            continue;
        }
        if value.get("method").and_then(|v| v.as_str()) == Some("session/update") {
            if let Some(update) = value.pointer("/params/update").and_then(Value::as_object) {
                catalog.merge(update);
            }
            continue;
        }
        if let Some(result) = value.get("result").and_then(Value::as_object) {
            catalog.merge(result);
        }
    }
    catalog.into_options()
}

/// 从一个 ACP `result`/`update` 里抽取 CLI 当前配置：`models.currentModelId` 作为当前模型，
/// 当前模型条目的 `_meta.reasoningEfforts` 里 `default=true` 的 id 作为当前推理等级（grok 实测 high）。
/// 结构未知时保守返回 None（不破坏 default 富化路径）。
/// 从 ACP `configOptions` 里抽出**推理档位**那一项的选项列表 + 当前值。
///
/// kimi 实测形态（`session/new` 的 result）：
/// ```json
/// {"type":"select","id":"thinking","category":"thought_level","currentValue":"high",
///  "options":[{"value":"low","name":"Low"},{"value":"high","name":"High"},
///             {"value":"max","name":"Max"}]}
/// ```
/// 此前只有「设置」侧认这个（`acp_config_ids` 能发 set_config_option），
/// **发现侧完全没读** —— 于是胶囊上没有档位可选。
///
/// 识别口径与 `acp_config_ids` 保持一致（id 含 reasoning/thought/thinking/effort，
/// 或 category 为 reasoning/thought/thought_level），避免两处判据分叉。
/// 是否是无意义的开关型档位（kimi always_thinking 模型：options 只有 `On`）。
/// 这种不能当 effort 胶囊用——用户会看到莫名其妙的「On」。
fn is_boolean_toggle_efforts(options: &[RuntimeModelOption]) -> bool {
    if options.is_empty() {
        return false;
    }
    options.iter().all(|o| {
        matches!(
            o.id.to_lowercase().as_str(),
            "on" | "off" | "true" | "false" | "enabled" | "disabled" | "1" | "0" | "yes" | "no"
        )
    })
}

fn standard_effort_rank(id: &str) -> Option<u8> {
    match id.trim().to_ascii_lowercase().as_str() {
        "none" => Some(0),
        "off" => Some(1),
        "minimal" => Some(2),
        "low" => Some(3),
        "medium" => Some(4),
        "high" => Some(5),
        "xhigh" => Some(6),
        "max" => Some(7),
        "ultra" => Some(8),
        "ultracode" => Some(9),
        _ => None,
    }
}

/// 滑杆从左到右表示思考强度由低到高。部分 ACP CLI（如 grok）按降序上报
/// `[xhigh, high, medium, low]`；当所有档位都是标准档名时按升序排列，自定义档位保留原序。
fn sort_acp_reasoning_options(options: &mut [RuntimeModelOption]) {
    if options.len() > 1
        && options
            .iter()
            .all(|option| standard_effort_rank(&option.id).is_some())
    {
        options.sort_by_key(|option| standard_effort_rank(&option.id).unwrap_or(u8::MAX));
    }
}

fn is_reasoning_config(id: &str, category: &str) -> bool {
    let id = id.to_ascii_lowercase();
    ["reasoning", "thought", "thinking", "effort"]
        .iter()
        .any(|part| id.contains(part))
        || id == "variant"
        || matches!(
            category,
            "reasoning" | "thought" | "thought_level" | "variant"
        )
}

fn extract_acp_reasoning(value: &Value) -> (Vec<RuntimeModelOption>, Option<String>) {
    let Some(config_options) = value.get("configOptions").and_then(|v| v.as_array()) else {
        return (Vec::new(), None);
    };
    // 先收集所有候选，优先取多档 effort（low/high/max），跳过只有 On/Off 的开关。
    let mut best: Option<(Vec<RuntimeModelOption>, Option<String>)> = None;
    for raw in config_options {
        let Some(option) = raw.as_object() else {
            continue;
        };
        let id_l = option
            .get("id")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_lowercase();
        let category = option
            .get("category")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        if !is_reasoning_config(&id_l, category) {
            continue;
        }
        let mut out = Vec::new();
        let mut seen = HashSet::new();
        for raw_value in flatten_config_select_options(raw) {
            let Some(entry) = raw_value.as_object() else {
                continue;
            };
            let id = entry
                .get("value")
                .or_else(|| entry.get("id"))
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim();
            if id.is_empty() || !seen.insert(id.to_string()) {
                continue;
            }
            let name = entry.get("name").and_then(|v| v.as_str()).unwrap_or(id);
            out.push(RuntimeModelOption {
                capabilities: None,
                id: id.to_string(),
                label: name.to_string(),
                context_window_tokens: None,
            });
        }
        let current = option
            .get("currentValue")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        // 只有 On/Off 的开关：不当作 effort 档位（kimi K2.7 always_thinking）。
        if is_boolean_toggle_efforts(&out) {
            continue;
        }
        sort_acp_reasoning_options(&mut out);
        // 多档优先；同档数取先出现的。
        let take = match &best {
            None => true,
            Some((prev, _)) => out.len() > prev.len(),
        };
        if take {
            best = Some((out, current));
        }
    }
    best.unwrap_or((Vec::new(), None))
}

fn extract_acp_reasoning_by_model(
    value: &Value,
    target: &mut HashMap<String, Vec<RuntimeModelOption>>,
) {
    let available = value
        .get("models")
        .and_then(|m| m.get("availableModels"))
        .or_else(|| value.get("availableModels"))
        .and_then(Value::as_array);
    let Some(available) = available else {
        return;
    };
    for model in available {
        let Some(model_id) = model
            .get("modelId")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty() && *s != "default")
        else {
            continue;
        };
        let Some(efforts) = model
            .get("_meta")
            .and_then(|m| m.get("reasoningEfforts"))
            .and_then(Value::as_array)
        else {
            continue;
        };
        let mut out = Vec::new();
        let mut seen = HashSet::new();
        for effort in efforts {
            let Some(id) = effort
                .get("id")
                .or_else(|| effort.get("value"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            if !seen.insert(id.to_string()) {
                continue;
            }
            let label = effort
                .get("label")
                .or_else(|| effort.get("name"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(id);
            out.push(RuntimeModelOption {
                capabilities: None,
                id: id.to_string(),
                label: label.to_string(),
                context_window_tokens: None,
            });
        }
        if out.is_empty() || is_boolean_toggle_efforts(&out) {
            continue;
        }
        sort_acp_reasoning_options(&mut out);
        target.insert(model_id.to_string(), out);
    }
}

fn extract_acp_current(value: &Value) -> (Option<String>, Option<String>) {
    let models = value.get("models");
    let current_id = models
        .and_then(|m| m.get("currentModelId"))
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let mut current_reasoning = None;
    if let (Some(models_obj), Some(cur)) = (models, current_id.as_deref()) {
        if let Some(available) = models_obj.get("availableModels").and_then(|v| v.as_array()) {
            for model in available {
                if model.get("modelId").and_then(|v| v.as_str()) != Some(cur) {
                    continue;
                }
                let meta = model.get("_meta");
                // 首选 default=true 的 reasoningEfforts 条目；退而求其次读标量 reasoningEffort。
                if let Some(efforts) = meta
                    .and_then(|m| m.get("reasoningEfforts"))
                    .and_then(|v| v.as_array())
                {
                    for effort in efforts {
                        if effort.get("default").and_then(|v| v.as_bool()) == Some(true) {
                            current_reasoning = effort
                                .get("id")
                                .or_else(|| effort.get("value"))
                                .and_then(|v| v.as_str())
                                .filter(|s| !s.is_empty())
                                .map(str::to_string);
                            break;
                        }
                    }
                }
                if current_reasoning.is_none() {
                    current_reasoning = meta
                        .and_then(|m| {
                            m.get("reasoningEffort")
                                .or_else(|| m.get("defaultReasoningEffort"))
                        })
                        .and_then(|v| v.as_str())
                        .filter(|s| !s.is_empty())
                        .map(str::to_string);
                }
                break;
            }
        }
    }
    (current_id, current_reasoning)
}

pub async fn detect_acp_models(
    bin: &Path,
    args: &[&str],
    cwd: &Path,
    timeout_secs: u64,
) -> Option<AcpModelsProbe> {
    let mut child = crate::external_agents::spawn::AgentChild::spawn(
        crate::external_agents::spawn::cli_command(bin)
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

    let mut expected_id: u64 = 1;
    let mut next_id: u64 = 2;
    let mut catalog = AcpModelCatalog::default();
    let mut current_reasoning: Option<String> = None;
    let mut reasoning_options: Vec<RuntimeModelOption> = Vec::new();
    let mut reasoning_by_model: HashMap<String, Vec<RuntimeModelOption>> = HashMap::new();
    let deadline = Duration::from_secs(timeout_secs);

    write_rpc(
        &mut stdin,
        1,
        "initialize",
        acp_initialize_params(AcpClientMode::Probe),
    )
    .await
    .ok()?;

    let started = std::time::Instant::now();
    // 收到 session/new 结果后再留一个短窗口（1.5s）收异步 session/update 推送的模型（N4）——
    // 部分 CLI 在 session/new 之后才异步推模型列表（参照 detect_acp_commands 的通知处理）。
    let mut post_window: Option<std::time::Instant> = None;
    loop {
        if started.elapsed() > deadline {
            let _ = child.start_kill();
            break;
        }
        if let Some(since) = post_window {
            if since.elapsed() > Duration::from_millis(1500) {
                let _ = child.start_kill();
                break;
            }
        }
        let line = match timeout(Duration::from_millis(200), reader.next_line()).await {
            Ok(Ok(Some(line))) => line,
            Ok(Ok(None)) => break,
            Ok(Err(_)) => break,
            Err(_) => continue,
        };
        if line.trim().is_empty() {
            continue;
        }
        // banner / 日志等非 JSON 行跳过（对齐同文件其他 reader），别因一行噪声放弃整个探测（缺陷 3）。
        let value: Value = match serde_json::from_str(line.trim()) {
            Ok(v) => v,
            Err(_) => continue,
        };

        // 异步模型推送：session/update 通知里携带的模型（N4）。
        if value.get("method").and_then(Value::as_str) == Some("_x.ai/models/update") {
            if let Some(models) = value.get("params") {
                catalog.merge_available_models(models);
                extract_acp_reasoning_by_model(models, &mut reasoning_by_model);
            }
            continue;
        }
        if value.get("method").and_then(|v| v.as_str()) == Some("session/update") {
            if let Some(update) = value.get("params").and_then(|p| p.get("update")) {
                if let Some(update) = update.as_object() {
                    catalog.merge(update);
                }
                extract_acp_reasoning_by_model(update, &mut reasoning_by_model);
                let (_, cr) = extract_acp_current(update);
                current_reasoning = current_reasoning.or(cr);
            }
            continue;
        }

        if rpc_error_message(&value).is_some() {
            if value.get("id").and_then(|v| v.as_u64()) != Some(expected_id) {
                continue;
            }
            // 匹配 id 的错误：结束探测；已收到的部分模型仍返回，否则判失败。
            let _ = child.start_kill();
            break;
        }
        if value.get("id").and_then(|v| v.as_u64()) != Some(expected_id) {
            continue;
        }
        let result = match value.get("result") {
            Some(r) => r,
            None => continue,
        };
        if expected_id == 1 {
            expected_id = next_id;
            write_rpc(
                &mut stdin,
                next_id,
                "session/new",
                build_session_new_params(&cli_protocol_cwd(bin, cwd), &[], None),
            )
            .await
            .ok()?;
            next_id += 1;
            continue;
        }
        if expected_id == 2 {
            if let Some(result) = result.as_object() {
                catalog.merge(result);
            }
            extract_acp_reasoning_by_model(result, &mut reasoning_by_model);
            let (_, cr) = extract_acp_current(result);
            current_reasoning = current_reasoning.or(cr);
            // configOptions 里的推理档位（kimi 的 `thinking`）——与 models._meta 那条
            // 并列，两种形态各占一家 CLI，都要认。
            let (opts, cur) = extract_acp_reasoning(result);
            if !opts.is_empty() && reasoning_options.is_empty() {
                reasoning_options = opts;
            }
            current_reasoning = current_reasoning.or(cur);
            // 不立即退出：再留 1.5s 收异步推送的模型。若此后无推送则窗口到点结束。
            post_window = Some(std::time::Instant::now());
            continue;
        }
    }

    let current_model = catalog.current_model.clone();
    Some(AcpModelsProbe {
        models: catalog.into_options()?,
        current_model,
        current_reasoning,
        reasoning_options,
        reasoning_by_model,
    })
}

fn is_safe_antigravity_session_id(session_id: &str) -> bool {
    let bytes = session_id.as_bytes();
    bytes.len() == 36
        && bytes.iter().enumerate().all(|(idx, &b)| match idx {
            8 | 13 | 18 | 23 => b == b'-',
            _ => b.is_ascii_hexdigit(),
        })
}

fn cleanup_antigravity_probe_session_in(config_dir: &Path, session_id: &str) {
    if !is_safe_antigravity_session_id(session_id) {
        return;
    }
    let conversations = config_dir.join("conversations");
    for suffix in [".db", ".db-wal", ".db-shm", ".db-journal", ".meta"] {
        let _ = std::fs::remove_file(conversations.join(format!("{session_id}{suffix}")));
    }
    let _ = std::fs::remove_dir_all(config_dir.join("brain").join(session_id));
    let _ = std::fs::remove_file(
        config_dir
            .join("annotations")
            .join(format!("{session_id}.pbtxt")),
    );
}

fn cleanup_antigravity_probe_session(
    def: &crate::external_agents::types::RuntimeAgentDef,
    session_id: &str,
) {
    let Some(rel) = def.install.config_dir else {
        return;
    };
    let Some(base) = directories::BaseDirs::new() else {
        return;
    };
    cleanup_antigravity_probe_session_in(&base.home_dir().join(rel), session_id);
}

async fn read_rpc_response_for_id<R>(
    reader: &mut tokio::io::Lines<BufReader<R>>,
    expected_id: u64,
    started: std::time::Instant,
    deadline: Duration,
    catalog: &mut AcpModelCatalog,
    reasoning_by_model: &mut HashMap<String, Vec<RuntimeModelOption>>,
) -> Option<Result<Value, String>>
where
    R: tokio::io::AsyncRead + Unpin,
{
    loop {
        if started.elapsed() > deadline {
            return None;
        }
        let line = match timeout(Duration::from_millis(200), reader.next_line()).await {
            Ok(Ok(Some(line))) => line,
            Ok(Ok(None)) | Ok(Err(_)) => return None,
            Err(_) => continue,
        };
        if line.trim().is_empty() {
            continue;
        }
        let value: Value = match serde_json::from_str(line.trim()) {
            Ok(v) => v,
            Err(_) => continue,
        };
        if value.get("method").and_then(Value::as_str) == Some("session/update") {
            if let Some(update) = value.get("params").and_then(|p| p.get("update")) {
                if let Some(obj) = update.as_object() {
                    catalog.merge(obj);
                }
                extract_acp_reasoning_by_model(update, reasoning_by_model);
            }
            continue;
        }
        if value.get("id").and_then(Value::as_u64) != Some(expected_id) {
            continue;
        }
        if let Some(err) = rpc_error_message(&value) {
            return Some(Err(err));
        }
        if let Some(result) = value.get("result") {
            return Some(Ok(result.clone()));
        }
    }
}

async fn probe_antigravity_acp_stream<R, W>(
    mut reader: tokio::io::Lines<BufReader<R>>,
    mut stdin: W,
    protocol_cwd: &Path,
    deadline: Duration,
) -> (Option<AcpModelsProbe>, Option<String>)
where
    R: tokio::io::AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let started = std::time::Instant::now();
    let mut catalog = AcpModelCatalog::default();
    let mut reasoning_by_model: HashMap<String, Vec<RuntimeModelOption>> = HashMap::new();

    if write_rpc(
        &mut stdin,
        1,
        "initialize",
        acp_initialize_params(AcpClientMode::Probe),
    )
    .await
    .is_err()
    {
        return (None, None);
    }
    let Some(Ok(_init_result)) = read_rpc_response_for_id(
        &mut reader,
        1,
        started,
        deadline,
        &mut catalog,
        &mut reasoning_by_model,
    )
    .await
    else {
        return (None, None);
    };

    if write_rpc(
        &mut stdin,
        2,
        "session/new",
        build_session_new_params(protocol_cwd, &[], None),
    )
    .await
    .is_err()
    {
        return (None, None);
    }
    let Some(Ok(session_new)) = read_rpc_response_for_id(
        &mut reader,
        2,
        started,
        deadline,
        &mut catalog,
        &mut reasoning_by_model,
    )
    .await
    else {
        return (None, None);
    };

    let session_id = session_new
        .get("sessionId")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    if let Some(obj) = session_new.as_object() {
        catalog.merge(obj);
    }
    extract_acp_reasoning_by_model(&session_new, &mut reasoning_by_model);
    let (_, fallback_reasoning) = extract_acp_current(&session_new);
    let (initial_reasoning_options, initial_current_reasoning) =
        extract_acp_reasoning(&session_new);
    let current_model = catalog.current_model.clone();
    let current_reasoning = initial_current_reasoning.or(fallback_reasoning);
    let mut reasoning_options = initial_reasoning_options.clone();

    // Antigravity reports `thought_level` only for the currently selected model in
    // `configOptions`. When `configOptions` exposes a model selector, walk each model once so
    // every model gets its exact effort choices (or an explicit empty list for models without
    // thinking levels, such as Orchestrator).
    let (model_config_id, _) = find_config_ids(&session_new);
    if let (Some(sid), Some(model_cfg)) = (session_id.as_deref(), model_config_id.as_deref()) {
        if let Some(cur) = current_model.as_deref() {
            reasoning_by_model.insert(cur.to_string(), initial_reasoning_options);
        }
        let other_models: Vec<String> = catalog
            .models
            .iter()
            .map(|m| m.id.clone())
            .filter(|id| current_model.as_deref() != Some(id.as_str()))
            .collect();
        let mut next_id: u64 = 3;
        for model_id in &other_models {
            if started.elapsed() > deadline {
                break;
            }
            if write_rpc(
                &mut stdin,
                next_id,
                "session/set_config_option",
                json!({ "sessionId": sid, "configId": model_cfg, "value": model_id }),
            )
            .await
            .is_err()
            {
                break;
            }
            let reply = read_rpc_response_for_id(
                &mut reader,
                next_id,
                started,
                deadline,
                &mut catalog,
                &mut reasoning_by_model,
            )
            .await;
            next_id += 1;
            match reply {
                Some(Ok(selected)) => {
                    let (opts, _) = extract_acp_reasoning(&selected);
                    reasoning_by_model.insert(model_id.clone(), opts);
                }
                Some(Err(_)) => {}
                None => break,
            }
        }
        // Restore the session's initial model before closing so the probe does not leave a
        // side effect if the runtime persists the last selected model.
        if let Some(cur) = current_model.as_deref() {
            if !other_models.is_empty() && started.elapsed() <= deadline {
                let restore_id = next_id;
                next_id += 1;
                if write_rpc(
                    &mut stdin,
                    restore_id,
                    "session/set_config_option",
                    json!({ "sessionId": sid, "configId": model_cfg, "value": cur }),
                )
                .await
                .is_ok()
                {
                    let _ = read_rpc_response_for_id(
                        &mut reader,
                        restore_id,
                        started,
                        deadline,
                        &mut catalog,
                        &mut reasoning_by_model,
                    )
                    .await;
                }
            }
        }
        if started.elapsed() <= deadline {
            let close_id = next_id;
            if write_rpc(
                &mut stdin,
                close_id,
                "session/close",
                json!({ "sessionId": sid }),
            )
            .await
            .is_ok()
            {
                let close_deadline = (started.elapsed() + Duration::from_millis(500)).min(deadline);
                let _ = read_rpc_response_for_id(
                    &mut reader,
                    close_id,
                    started,
                    close_deadline,
                    &mut catalog,
                    &mut reasoning_by_model,
                )
                .await;
            }
        }
    } else if let Some(sid) = session_id.as_deref() {
        if started.elapsed() <= deadline
            && write_rpc(&mut stdin, 3, "session/close", json!({ "sessionId": sid }))
                .await
                .is_ok()
        {
            let close_deadline = (started.elapsed() + Duration::from_millis(500)).min(deadline);
            let _ = read_rpc_response_for_id(
                &mut reader,
                3,
                started,
                close_deadline,
                &mut catalog,
                &mut reasoning_by_model,
            )
            .await;
        }
    }

    if let Some(cur) = current_model.as_deref() {
        if let Some(opts) = reasoning_by_model.get(cur) {
            reasoning_options = opts.clone();
        }
    }
    catalog.current_model = current_model.clone();

    let Some(models) = catalog.into_disambiguated_options() else {
        return (None, session_id);
    };
    (
        Some(AcpModelsProbe {
            models,
            current_model,
            current_reasoning,
            reasoning_options,
            reasoning_by_model,
        }),
        session_id,
    )
}

/// Probe Antigravity models and per-model thinking levels via `agy acp` in a disposable
/// temporary directory, then close the session and remove the temporary native session files.
pub async fn detect_antigravity_acp_models(
    def: &crate::external_agents::types::RuntimeAgentDef,
    bin: &Path,
    args: &[&str],
    timeout_secs: u64,
) -> Option<AcpModelsProbe> {
    let probe_dir = tempfile::Builder::new()
        .prefix("kivio-antigravity-probe-")
        .tempdir()
        .ok()?;
    let mut cmd = crate::external_agents::spawn::agent_probe_command(def, bin);
    cmd.args(args)
        .env("AGY_CLI_DISABLE_AUTO_UPDATE", "true")
        .current_dir(probe_dir.path())
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .no_console_window()
        .kill_on_drop(true);
    let mut child = crate::external_agents::spawn::AgentChild::spawn(&mut cmd).ok()?;

    let stdin = child.stdin.take()?;
    let stdout = child.stdout.take()?;
    let _stderr = crate::external_agents::spawn::spawn_stderr_tail(child.stderr.take());
    let reader = BufReader::new(stdout).lines();
    let protocol_cwd = cli_protocol_cwd(bin, probe_dir.path());

    let (probe, session_id) = probe_antigravity_acp_stream(
        reader,
        stdin,
        &protocol_cwd,
        Duration::from_secs(timeout_secs),
    )
    .await;

    let _ = child.start_kill();
    let _ = timeout(Duration::from_secs(2), child.wait()).await;
    if let Some(sid) = session_id.as_deref() {
        cleanup_antigravity_probe_session(def, sid);
    }
    probe
}

fn grok_initialize_commands(
    grok: bool,
    initialize: &Value,
) -> Option<Vec<ExternalCliSlashCommand>> {
    if grok {
        parse_available_commands(initialize.get("_meta")?.as_object()?, true)
    } else {
        None
    }
}

fn parse_available_commands(
    update: &serde_json::Map<String, Value>,
    grok: bool,
) -> Option<Vec<ExternalCliSlashCommand>> {
    let list = update
        .get("availableCommands")
        .or_else(|| update.get("available_commands"))?
        .as_array()?;
    let mut seen = HashSet::new();
    let mut commands = Vec::new();
    for raw in list {
        let Some(name) = raw
            .get("name")
            .and_then(Value::as_str)
            .map(str::trim)
            .map(|name| name.trim_start_matches('/'))
            .filter(|name| !name.is_empty() && !name.contains(char::is_whitespace))
        else {
            continue;
        };
        // /always-approve changes permissions, and /context returns no output over Grok ACP.
        if grok
            && (name.eq_ignore_ascii_case("always-approve") || name.eq_ignore_ascii_case("context"))
        {
            continue;
        }
        let is_skill = name.starts_with('$');
        if name == "$" || !seen.insert(name.to_ascii_lowercase()) {
            continue;
        }
        commands.push(ExternalCliSlashCommand {
            name: name.into(),
            slash: if is_skill {
                name.into()
            } else {
                format!("/{name}")
            },
            description: raw
                .get("description")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned),
            argument_hint: raw
                .pointer("/input/hint")
                .and_then(Value::as_str)
                .map(str::to_owned),
            is_skill,
        });
    }
    commands.sort_by(|a, b| a.name.cmp(&b.name));
    Some(commands)
}

/// Read the workspace catalog without sending a prompt. An agent can announce it
/// before the session/new response, so match early notifications once its ID is known.
pub async fn detect_acp_commands(
    def: &crate::external_agents::types::RuntimeAgentDef,
    bin: &Path,
    args: &[&str],
    cwd: &Path,
    timeout_secs: u64,
) -> Option<Vec<ExternalCliSlashCommand>> {
    let mut child = crate::external_agents::spawn::AgentChild::spawn(
        crate::external_agents::spawn::agent_probe_command(def, bin)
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
    let mut reader = BufReader::new(child.stdout.take()?).lines();
    let _stderr = crate::external_agents::spawn::spawn_stderr_tail(child.stderr.take());
    let mut session_id = None;
    let commands = timeout(Duration::from_secs(timeout_secs), async {
        write_rpc(
            &mut stdin,
            1,
            "initialize",
            acp_initialize_params(AcpClientMode::Probe),
        )
        .await
        .ok()?;
        let mut expected_id = 1;
        let mut early = HashMap::new();
        while let Some(line) = reader.next_line().await.ok()? {
            let Ok(frame) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            if frame.get("method").and_then(Value::as_str) == Some("session/update") {
                let params = &frame["params"];
                let Some(update) = params["update"].as_object() else {
                    continue;
                };
                if is_acp_child_update(update) {
                    continue;
                }
                if let Some(commands) = parse_available_commands(update, def.id == "grok") {
                    let source = params["sessionId"].as_str().unwrap_or_default();
                    if let Some(id) = session_id.as_deref() {
                        if source == id || source.is_empty() {
                            return Some(commands);
                        }
                    } else {
                        early.insert(source.to_owned(), commands);
                    }
                }
            } else if frame["id"].as_u64() == Some(expected_id) {
                let result = frame.get("result")?.as_object()?;
                if expected_id == 1 {
                    if let Some(commands) =
                        grok_initialize_commands(def.id == "grok", &frame["result"])
                    {
                        return Some(commands);
                    }
                    write_rpc(
                        &mut stdin,
                        2,
                        "session/new",
                        build_session_new_params(&cli_protocol_cwd(bin, cwd), &[], None),
                    )
                    .await
                    .ok()?;
                    expected_id = 2;
                } else {
                    let id = result.get("sessionId")?.as_str()?;
                    session_id = Some(id.to_owned());
                    if let Some(commands) = parse_available_commands(result, def.id == "grok")
                        .or_else(|| early.remove(id))
                        .or_else(|| early.remove(""))
                    {
                        return Some(commands);
                    }
                }
            }
        }
        None
    })
    .await
    .ok()
    .flatten();
    let _ = child.start_kill();
    let _ = timeout(Duration::from_secs(2), child.wait()).await;
    if def.id == "antigravity" {
        if let Some(id) = session_id {
            cleanup_antigravity_probe_session(def, &id);
        }
    }
    commands
}

/// 选一个「批准」选项回给 ACP agent。
///
/// **优先挑 `allow_once`**：审批卡上的「允许一次」必须名副其实。以前优先挑
/// `approve_for_session` / `allow_always`，等于用户点「允许」就被静默升级成永久放行。
/// 「总是允许」由 Kivio 自己那张 `chat_tool_always_allow` 表兜住（后续同名工具不再弹卡，
/// 每次照样以 allow_once 回给 CLI），不需要把三态透传下来。
/// 只在 CLI 压根没给 once 选项时才退回 session/always（否则这一轮就卡死了）。
fn choose_permission_outcome(options: Option<&Value>) -> Option<String> {
    let list = options.and_then(|v| v.as_array())?;
    for item in list {
        if item.get("kind").and_then(|v| v.as_str()) == Some("allow_once") {
            if let Some(id) = item.get("optionId").and_then(|v| v.as_str()) {
                return Some(id.to_string());
            }
        }
    }
    for item in list {
        if item.get("optionId").and_then(|v| v.as_str()) == Some("approve_for_session") {
            return Some("approve_for_session".to_string());
        }
    }
    for item in list {
        if item.get("kind").and_then(|v| v.as_str()) == Some("allow_always") {
            if let Some(id) = item.get("optionId").and_then(|v| v.as_str()) {
                return Some(id.to_string());
            }
        }
    }
    None
}

/// 解析 ACP `PromptResponse.usage`（官方标记 UNSTABLE，字段缺失一律按 0，不报错）。
///
/// **CLI 自报了 `totalTokens`（>0）就信它**，与 grok `_meta` 路同一原则：各 CLI 的
/// cache 与 input 包含口径不同，客户端按分量猜口径必错一家。分量仍如实记录（成本面板用）。
///
/// `totalTokens` 缺失时才按「四项并列」分量累加兜底（opencode 旧实测口径：
/// `inputTokens 11685 + outputTokens 4 + thoughtTokens 11 + cachedReadTokens 1792 = 13492`
/// 恰等于其自报 totalTokens，两路一致；`thoughtTokens` 不含在 `outputTokens` 内，与
/// pi/codex 相反，见 `CliUsageParts::reasoning` 注释）。hermes 实测（openai-codex 代理）属 OpenAI 口径
/// `cachedReadTokens ⊆ inputTokens`，并列累加会把 cache 双算，见
/// `prompt_response_usage_trusts_cli_reported_total` 的对账样本。
///
/// 全零时返回 `None`（保留既有行为：没报就是没报，不要造出一个 0 用量覆盖真实值）。
fn format_acp_usage(usage: &Value) -> Option<crate::chat::model::ModelUsage> {
    let field = |key: &str| usage.get(key).and_then(|v| v.as_u64()).unwrap_or(0);
    let reported_total = field("totalTokens");
    let parts = CliUsageParts {
        input: field("inputTokens"),
        output: field("outputTokens"),
        cache_read: field("cachedReadTokens"),
        cache_creation: field("cachedWriteTokens"),
        reasoning: field("thoughtTokens"),
        // opencode 实测 `cachedReadTokens` 与 `inputTokens` 不相交；自报 total 优先。
        // 其他 CLI 如 hermes 的 cache 可能是 input 子集，不能一概按分量重算。
        cache_included_in_input: false,
        // PromptResponse.usage 不带窗口——窗口只在 `usage_update.size` 里给。
        // 这里留 None 由 run.rs 的窗口粘滞保住先到的 usage_update.size。
        context_window: None,
    };
    if parts.input == 0
        && parts.output == 0
        && parts.cache_read == 0
        && parts.cache_creation == 0
        && parts.reasoning == 0
        && reported_total == 0
    {
        None
    } else {
        let mut model_usage = usage_from_parts(parts);
        if reported_total > 0 {
            model_usage.total_tokens = Some(reported_total);
        }
        Some(model_usage)
    }
}

/// OpenCode v2 的 `result.usage` 按 prompt 累计；grok 的 `_meta` 顶层是末次上下文。
/// https://opencode.ai/v2/docs/cli/acp/#usage
/// shortcut: OpenCode 1.18.x 只报末次请求，升级 OpenCode v2 才能取得整轮计费。
fn usage_from_prompt_result(
    result: &Value,
    latest_context: Option<u64>,
) -> Option<crate::chat::model::ModelUsage> {
    if let Some(mut usage) = result.get("usage").and_then(format_acp_usage) {
        usage.context_tokens = latest_context;
        return Some(usage);
    }
    let meta = result.get("_meta")?;
    let totals = meta.get("usage");
    let field = |key: &str| totals.and_then(|v| v.get(key)).and_then(Value::as_u64);
    let usage = crate::chat::model::ModelUsage {
        input_tokens: field("inputTokens"),
        output_tokens: field("outputTokens"),
        total_tokens: field("totalTokens"),
        cached_input_tokens: field("cachedReadTokens").filter(|v| *v > 0),
        cache_creation_input_tokens: field("cacheCreationTokens")
            .or_else(|| field("cachedWriteTokens"))
            .filter(|v| *v > 0),
        reasoning_tokens: field("reasoningTokens").filter(|v| *v > 0),
        context_tokens: meta
            .get("totalTokens")
            .and_then(Value::as_u64)
            .filter(|v| *v > 0)
            .or(latest_context),
        ..Default::default()
    };
    // grok 的缓存是 input 的子集，total 信其自报值，不用并列分量重新计算。
    (usage.context_tokens.is_some() || !crate::external_agents::run::usage_tokens_all_zero(&usage))
        .then_some(usage)
}

/// 解析 ACP `session/update` 的 `usage_update` 变体（官方 RFD「Session Usage and Context
/// Status」）。字段**平铺在 `update` 下**，不嵌套在 `usage` 对象里：
///
/// ```json
/// {"sessionUpdate":"usage_update","used":13477,"size":200000,
///  "cost":{"amount":0,"currency":"USD"}}
/// ```
///
/// `used` 是当前上下文占用，不是计费输入；`size` 是上下文窗口总大小。
/// `cost` 暂不解析——Kivio 目前没有成本展示位。
///
/// `used`/`size` 都缺时返回 `None`（不是这个变体，或上游没给数据）。
fn parse_acp_usage_update(
    update: &serde_json::Map<String, Value>,
) -> Option<crate::chat::model::ModelUsage> {
    let used = update.get("used").and_then(|v| v.as_u64());
    let size = update
        .get("size")
        .and_then(|v| v.as_u64())
        .filter(|v| *v > 0);
    if used.is_none() && size.is_none() {
        return None;
    }
    Some(crate::chat::model::ModelUsage {
        context_tokens: used,
        context_window_tokens: size,
        ..Default::default()
    })
}

fn acp_update_status(update: &serde_json::Map<String, Value>) -> Option<String> {
    update
        .get("status")
        .and_then(|v| v.as_str())
        .map(|status| status.trim().to_lowercase().replace([' ', '-'], "_"))
}

fn acp_tool_call_id(update: &serde_json::Map<String, Value>) -> Option<String> {
    update
        .get("toolCallId")
        .or_else(|| update.get("tool_call_id"))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

fn acp_tool_name(update: &serde_json::Map<String, Value>) -> String {
    update
        .get("title")
        .or_else(|| update.get("toolName"))
        .or_else(|| update.get("name"))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or("tool")
        .to_string()
}

fn acp_is_terminal_success(status: &str) -> bool {
    matches!(status, "completed" | "complete" | "succeeded" | "success")
}

fn acp_is_terminal_failure(status: &str) -> bool {
    matches!(
        status,
        "failed" | "failure" | "error" | "cancelled" | "canceled" | "aborted" | "interrupted"
    )
}

pub(crate) fn acp_raw_exit_code(update: &serde_json::Map<String, Value>) -> Option<i64> {
    let raw = update.get("rawOutput")?;
    let metadata = &raw["metadata"];
    if !matches!(
        acp_update_status(update).as_deref(),
        Some("completed" | "failed")
    ) || metadata["interrupted"] == true
    {
        return None;
    }
    let mut codes = [
        &raw["exit_code"],
        &raw["exitCode"],
        &raw["exit"],
        &metadata["exit_code"],
        &metadata["exitCode"],
        &metadata["exit"],
    ]
    .into_iter()
    .filter_map(Value::as_i64);
    codes
        .clone()
        .find(|code| *code != 0)
        .or_else(|| codes.next())
}

pub(crate) fn acp_update_is_terminal(update: &serde_json::Map<String, Value>) -> bool {
    acp_update_status(update)
        .as_deref()
        .is_some_and(|status| acp_is_terminal_success(status) || acp_is_terminal_failure(status))
}

fn acp_result_interrupted(update: &serde_json::Map<String, Value>, content: Option<&str>) -> bool {
    update
        .get("rawOutput")
        .is_some_and(|raw| raw["metadata"]["interrupted"] == true)
        || content.is_some_and(|text| {
            text.lines().any(|line| {
                matches!(
                    line.trim()
                        .trim_end_matches('.')
                        .to_ascii_lowercase()
                        .as_str(),
                    "tool execution aborted" | "task cancelled" | "task canceled"
                )
            })
        })
}

pub(crate) fn acp_has_nonzero_exit(update: &serde_json::Map<String, Value>) -> bool {
    acp_raw_exit_code(update).is_some_and(|code| code != 0)
}

fn strip_ansi_escapes(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == 0x1b {
            if i + 1 < bytes.len() && bytes[i + 1] == b'[' {
                i += 2;
                while i < bytes.len() && !(0x40..=0x7e).contains(&bytes[i]) {
                    i += 1;
                }
                if i < bytes.len() {
                    i += 1;
                }
                continue;
            }
            if i + 1 < bytes.len() && bytes[i + 1] == b']' {
                i += 2;
                while i < bytes.len() {
                    if bytes[i] == 0x07 {
                        i += 1;
                        break;
                    }
                    if bytes[i] == 0x1b && i + 1 < bytes.len() && bytes[i + 1] == b'\\' {
                        i += 2;
                        break;
                    }
                    i += 1;
                }
                continue;
            }
            i += 1;
            if bytes.get(i).is_some_and(|byte| byte.is_ascii()) {
                i += 1;
            }
            continue;
        }
        let ch = text[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn is_braille_spinner_only(segment: &str) -> bool {
    let trimmed = segment.trim();
    !trimmed.is_empty()
        && trimmed
            .chars()
            .all(|ch| ch.is_whitespace() || ('\u{2800}'..='\u{28ff}').contains(&ch))
}

/// Normalize PTY control artifacts (ANSI escapes and `\r`-overwritten spinner frames like `gh`'s
/// Braille spinner) so live and imported tool previews preserve real command output.
pub(crate) fn sanitize_acp_terminal_output(text: String) -> String {
    if !text.contains('\r') && !text.contains('\x1b') {
        return text;
    }
    let cleaned = if text.contains('\x1b') {
        strip_ansi_escapes(&text)
    } else {
        text
    };
    let normalized = cleaned.replace("\r\n", "\n");
    if !normalized.contains('\r') {
        return normalized;
    }
    let trailing_newline = normalized.ends_with('\n');
    let body = normalized.strip_suffix('\n').unwrap_or(&normalized);
    let mut lines = Vec::new();
    for line in body.split('\n') {
        if !line.contains('\r') {
            lines.push(line);
            continue;
        }
        if let Some(final_segment) = line
            .split('\r')
            .rev()
            .find(|seg| !seg.trim().is_empty() && !is_braille_spinner_only(seg))
        {
            lines.push(final_segment);
        }
    }
    let mut out = lines.join("\n");
    if trailing_newline && !out.is_empty() {
        out.push('\n');
    }
    out
}

pub(crate) fn acp_result_content(
    update: &serde_json::Map<String, Value>,
    terminals: Option<&AcpTerminalHost>,
) -> Option<String> {
    if let Some(output) = update.get("rawOutput") {
        if output["type"] == "MCP" && output["server_name"] == crate::app_mcp::SERVER_NAME {
            if let Some(text) = output.pointer("/output/OkayOutput").and_then(Value::as_str) {
                return Some(text.to_string());
            }
        }
    }
    ["content", "output", "result"]
        .into_iter()
        .filter_map(|key| update.get(key))
        .map(|value| flatten_acp_tool_blocks(value, terminals))
        .find(|text| !text.is_empty())
        .or_else(|| acp_raw_output_text(update.get("rawOutput")?, terminals, 0))
        .map(sanitize_acp_terminal_output)
        .filter(|text| !text.is_empty())
        .map(explain_acp_agent_policy_error)
}

fn acp_raw_output_text(
    raw: &Value,
    terminals: Option<&AcpTerminalHost>,
    depth: usize,
) -> Option<String> {
    if depth > 4 {
        return None;
    }
    let text = flatten_acp_tool_blocks(raw, terminals);
    if !text.trim().is_empty() {
        return Some(text);
    }
    for key in [
        "output",
        "combinedOutput",
        "combined_output",
        "text",
        "content",
        "Content",
        "output_for_prompt",
        "Result",
        "result",
    ] {
        if let Some(text) = raw
            .get(key)
            .and_then(|value| acp_raw_output_text(value, terminals, depth + 1))
        {
            return Some(text);
        }
    }
    let streams: Vec<_> = ["stdout", "stderr"]
        .iter()
        .filter_map(|key| raw.get(*key))
        .map(|value| flatten_acp_tool_blocks(value, terminals))
        .filter(|text| !text.trim().is_empty())
        .collect();
    (!streams.is_empty()).then(|| streams.join("\n"))
}

fn flatten_acp_tool_blocks(content: &Value, terminals: Option<&AcpTerminalHost>) -> String {
    match content {
        Value::String(text) => text.clone(),
        Value::Array(items) => items
            .iter()
            .filter_map(|item| acp_tool_block_text(item, terminals))
            .collect::<Vec<_>>()
            .join("\n"),
        Value::Object(_) => acp_tool_block_text(content, terminals).unwrap_or_default(),
        _ => String::new(),
    }
}

fn acp_tool_block_text(block: &Value, terminals: Option<&AcpTerminalHost>) -> Option<String> {
    if let Some(text) = block.as_str() {
        return Some(text.to_string());
    }
    match block.get("type").and_then(Value::as_str).unwrap_or("") {
        "terminal" => {
            let id = block
                .get("terminalId")
                .or_else(|| block.get("terminal_id"))
                .and_then(Value::as_str)?;
            terminals
                .and_then(|host| host.preview_output(id))
                .filter(|output| !output.is_empty())
        }
        "content" => block
            .get("content")
            .map(|inner| flatten_acp_tool_blocks(inner, terminals))
            .filter(|text| !text.trim().is_empty()),
        "resource" | "resource_link" | "resourceLink" => {
            let resource = block.get("resource").unwrap_or(block);
            if let Some(text) = resource["text"].as_str().filter(|text| !text.is_empty()) {
                return Some(text.to_owned());
            }
            let uri = resource["uri"].as_str()?;
            let mime = resource["mimeType"].as_str().unwrap_or("unknown MIME");
            Some(format!("[ACP resource ({mime}): {uri}]"))
        }
        kind @ ("image" | "audio") => {
            let mime = block["mimeType"].as_str().unwrap_or("unknown MIME");
            Some(format!("[ACP {kind} ({mime})]"))
        }
        "diff" => None,
        _ => block
            .get("text")
            .and_then(Value::as_str)
            .map(str::to_string),
    }
}

/// Kimi 0.37 在广告 `terminal` 后把全部 spawn 换成宿主终端，又只放行 `bash -c`。
/// 原文看起来像 Kivio 没接好，其实是 agent 策略。
pub(crate) fn explain_acp_agent_policy_error<'a>(
    raw: impl Into<std::borrow::Cow<'a, str>>,
) -> String {
    let raw = raw.into();
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return raw.into_owned();
    }
    if trimmed.contains("Kimi 在 ACP 下") || trimmed.contains("Kimi 需要宿主提供 ACP 终端")
    {
        return raw.into_owned();
    }
    if trimmed.contains("ACP runtime only supports interactive Bash tool processes") {
        return format!(
            "Kimi 在 ACP 下只用 Bash 执行命令，不会把 Glob/Grep 交给宿主。可用 Bash 查找或搜索。\n\n{trimmed}"
        );
    }
    if trimmed.contains("ACP terminal capability is unavailable") {
        return format!(
            "Kimi 需要宿主提供 ACP 终端才能跑命令。当前会话没有广告该能力，Bash 也会失败。\n\n{trimmed}"
        );
    }
    raw.into_owned()
}

fn apply_acp_session_update(
    update: &serde_json::Map<String, Value>,
    emitted_tool_ids: &mut HashSet<String>,
    sink: &mut impl FnMut(UnifiedAgentEvent),
) -> bool {
    apply_acp_session_update_ex(update, emitted_tool_ids, None, sink)
}

fn apply_acp_session_update_ex(
    update: &serde_json::Map<String, Value>,
    emitted_tool_ids: &mut HashSet<String>,
    terminals: Option<&AcpTerminalHost>,
    sink: &mut impl FnMut(UnifiedAgentEvent),
) -> bool {
    let session_update = update
        .get("sessionUpdate")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    match session_update {
        "tool_call" | "tool_call_update" => {
            let Some(id) = acp_tool_call_id(update) else {
                return true;
            };
            let first = emitted_tool_ids.insert(id.clone());
            if !first && session_update == "tool_call" {
                return true;
            }
            if first
                || update.get("rawInput").is_some_and(|input| !input.is_null())
                || update.get("args").is_some_and(|input| !input.is_null())
                || update
                    .get("locations")
                    .and_then(Value::as_array)
                    .is_some_and(|locations| !locations.is_empty())
                || update
                    .get("_meta")
                    .and_then(Value::as_object)
                    .is_some_and(|meta| !meta.is_empty())
                || update
                    .get("title")
                    .and_then(Value::as_str)
                    .is_some_and(|title| !title.trim().is_empty())
                || update
                    .get("rawOutput")
                    .and_then(|output| {
                        output
                            .get("metadata")
                            .or_else(|| output.get("imagePath"))
                            .or_else(|| output.get("conversation_id"))
                            .or_else(|| output.get("model"))
                    })
                    .is_some()
                || update
                    .get("content")
                    .and_then(Value::as_array)
                    .is_some_and(|blocks| blocks.iter().any(|block| block["type"] == "diff"))
                || acp_raw_exit_code(update).is_some()
                || ["title", "toolName", "name"].iter().any(|key| {
                    update
                        .get(*key)
                        .and_then(Value::as_str)
                        .is_some_and(|name| name.contains("html_render"))
                })
            {
                sink(UnifiedAgentEvent::ToolUse {
                    id: id.clone(),
                    name: acp_tool_name(update),
                    input: Value::Object(update.clone()),
                });
            }
            let status = acp_update_status(update);
            let terminal_success = status.as_deref().is_some_and(acp_is_terminal_success);
            let content = acp_result_content(update, terminals);
            let interrupted = acp_result_interrupted(update, content.as_deref());
            let still_running = matches!(
                status.as_deref(),
                Some("pending" | "in_progress" | "running")
            );
            let is_error = status.as_deref().is_some_and(acp_is_terminal_failure)
                || (!still_running && interrupted)
                || (terminal_success && acp_has_nonzero_exit(update));
            if is_error || terminal_success {
                sink(UnifiedAgentEvent::ToolResult {
                    tool_use_id: id,
                    content: content.unwrap_or_else(|| {
                        if interrupted {
                            "Tool execution aborted".into()
                        } else {
                            acp_tool_name(update)
                        }
                    }),
                    structured_content: interrupted.then(|| json!({"interrupted": true})),
                    is_error,
                });
            } else if session_update == "tool_call_update" {
                if let Some(output) = content {
                    sink(UnifiedAgentEvent::ToolPartialOutput {
                        tool_use_id: id,
                        output,
                    });
                }
            }
            true
        }
        "notice" | "compaction_update" => {
            let note = ["message", "text", "title", "content"]
                .iter()
                .filter_map(|key| update.get(*key))
                .find_map(|value| value.as_str().or_else(|| value["text"].as_str()))
                .map(str::trim)
                .filter(|text| !text.is_empty());
            if let Some(note) = note.or_else(|| {
                (session_update == "compaction_update").then_some("CLI 正在更新上下文压缩状态。")
            }) {
                sink(UnifiedAgentEvent::StatusNote {
                    text: note.to_owned(),
                });
            }
            true
        }
        "usage_update" => {
            // 有状态的分发器会先匹配 usage_update，以便保留本轮最近的上下文。
            if let Some(usage) = parse_acp_usage_update(update) {
                sink(UnifiedAgentEvent::Usage { usage });
            }
            true
        }
        _ => false,
    }
}

/// 按消息边界维护助手正文/思考的累积游标,替代旧的全局 `emitted_text` 前缀裁剪(缺陷 2 / N7)。
///
/// 上游三种语义统一在一个分支里:
/// - 纯增量 delta(每条 chunk 是新片段)——`starts_with(current)` 除首条(current 为空)外不命中,
///   整段作为 delta 追加。
/// - 按消息累积快照(chunk 以本消息已发文本为前缀)——前缀裁剪出增量。
/// - 整轮累积快照(旧行为:快照以整轮全文为前缀)——边界事件后快照仍以旧前缀开头,`on_boundary`
///   置位的 `boundary_pending` 因 `starts_with` 命中而不触发重置,行为与旧全局前缀裁剪完全一致。
#[derive(Default)]
struct AcpTextAssembler {
    current: String,
    boundary_pending: bool,
}

impl AcpTextAssembler {
    /// 见到 tool_call / thought 等边界事件时置位。只置位,不立即清空——由下一条 chunk 的
    /// `starts_with` 检查决定是否真是新消息起点(保证整轮累积语义向后兼容)。
    fn on_boundary(&mut self) {
        self.boundary_pending = true;
    }

    /// 返回本条 chunk 应发出的增量;无新增内容时返回 `None`。
    fn push_chunk(&mut self, text: &str) -> Option<String> {
        // 边界后的第一条 chunk 若不再以当前消息累积文本为前缀,视为新消息:重置游标。
        if self.boundary_pending && !text.starts_with(self.current.as_str()) {
            self.current.clear();
        }
        self.boundary_pending = false;
        let delta = if text.starts_with(self.current.as_str()) {
            text[self.current.len()..].to_string()
        } else {
            text.to_string()
        };
        if delta.is_empty() {
            return None;
        }
        self.current.push_str(&delta);
        Some(delta)
    }
}

/// 一次 ACP turn 的文本游标、已发工具 id 和最近的上下文快照。
#[derive(Default)]
struct AcpUpdateState {
    text: AcpTextAssembler,
    antigravity_text: Option<AntigravityReplyText>,
    thought: AcpTextAssembler,
    emitted_tools: HashSet<String>,
    context_tokens: Option<u64>,
    context_window: Option<u64>,
    children: HashMap<String, AcpChildState>,
}

impl AcpUpdateState {
    fn finish_reply_text(&mut self) -> Option<UnifiedAgentEvent> {
        let delta = self.antigravity_text.as_mut()?.finish();
        (!delta.is_empty()).then_some(UnifiedAgentEvent::TextDelta { delta })
    }
}

#[derive(Default)]
struct AcpChildState {
    text: AcpTextAssembler,
    thought: AcpTextAssembler,
    steps: Vec<String>,
    tool_call_id: Option<String>,
    finished: bool,
}

impl AcpChildState {
    fn emit_progress(&self, sink: &mut dyn FnMut(UnifiedAgentEvent)) {
        if self.finished {
            return;
        }
        if let Some(task_id) = &self.tool_call_id {
            let preview = if self.text.current.is_empty() {
                &self.thought.current
            } else {
                &self.text.current
            };
            sink(UnifiedAgentEvent::SubagentProgress {
                task_id: task_id.clone(),
                status: "running".to_string(),
                preview: head_chars(preview, 4000),
                steps: self.steps.clone(),
            });
        }
    }
}

pub(crate) fn is_acp_child_update(update: &serde_json::Map<String, Value>) -> bool {
    update
        .get("_meta")
        .and_then(Value::as_object)
        .is_some_and(|meta| meta.contains_key("opencode/child-session"))
}

fn route_acp_child_update(
    update: &serde_json::Map<String, Value>,
    state: &mut AcpUpdateState,
    sink: &mut dyn FnMut(UnifiedAgentEvent),
) -> bool {
    if is_acp_child_update(update) {
        let Some(id) = update
            .get("_meta")
            .and_then(|meta| meta.get("opencode/child-session"))
            .and_then(|child| child.get("id"))
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty())
        else {
            return true;
        };
        let child = state.children.entry(id.to_string()).or_default();
        if child.finished {
            return true;
        }
        match update.get("sessionUpdate").and_then(Value::as_str) {
            Some("agent_message_chunk") => {
                child.thought.on_boundary();
                child.text.push_chunk(acp_update_text(update));
            }
            Some("agent_thought_chunk") => {
                child.text.on_boundary();
                child.thought.push_chunk(acp_update_text(update));
            }
            Some("tool_call") | Some("tool_call_update") => {
                child.text.on_boundary();
                child.thought.on_boundary();
                if let Some(title) = update
                    .get("title")
                    .and_then(Value::as_str)
                    .filter(|title| !title.is_empty())
                {
                    if child.steps.last().map(String::as_str) != Some(title) {
                        child.steps.push(head_chars(title, 240));
                        if child.steps.len() > 20 {
                            child.steps.remove(0);
                        }
                    }
                }
            }
            _ => return true,
        }
        child.emit_progress(sink);
        return true;
    }
    if !matches!(
        update.get("sessionUpdate").and_then(Value::as_str),
        Some("tool_call" | "tool_call_update")
    ) {
        return false;
    }
    let Some(tool_id) = update
        .get("toolCallId")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())
    else {
        return false;
    };
    let metadata = update
        .get("rawOutput")
        .and_then(|output| output.get("metadata"));
    if let Some(id) = metadata
        .and_then(|meta| meta.get("sessionID").or_else(|| meta.get("sessionId")))
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())
    {
        // 子会话可能先于派工回执到达；只用 sessionID 绑定，不能按标题或当前运行任务猜配。
        let child = state.children.entry(id.to_string()).or_default();
        child.tool_call_id = Some(tool_id.to_string());
        child.emit_progress(sink);
    }
    let child_status = metadata
        .and_then(|meta| meta.get("status"))
        .and_then(Value::as_str);
    let tool_status = update.get("status").and_then(Value::as_str);
    let finished = matches!(child_status, Some("completed" | "failed" | "cancelled"))
        || (child_status != Some("running")
            && matches!(tool_status, Some("completed" | "failed" | "cancelled")));
    if finished {
        for child in state
            .children
            .values_mut()
            .filter(|child| child.tool_call_id.as_deref() == Some(tool_id))
        {
            child.finished = true;
        }
    }
    false
}

fn acp_update_text(update: &serde_json::Map<String, Value>) -> &str {
    update
        .get("content")
        .and_then(|c| c.get("text"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
}

fn map_acp_plan_entries(raw: Option<&Value>) -> Vec<Value> {
    raw.and_then(Value::as_array)
        .map(|entries| {
            entries
                .iter()
                .enumerate()
                .filter_map(|(index, entry)| {
                    let content = entry.get("content")?.as_str()?.trim();
                    let content = if content.is_empty() {
                        format!("Step {}", index + 1)
                    } else {
                        content.to_string()
                    };
                    let status = match entry.get("status").and_then(Value::as_str) {
                        Some("in_progress") => "in_progress",
                        Some("completed") | Some("cancelled") => "completed",
                        _ => "pending",
                    };
                    Some(json!({
                        "id": format!("acp-plan-{}", index + 1),
                        "content": content,
                        "status": status,
                    }))
                })
                .collect()
        })
        .unwrap_or_default()
}

/// ACP 工具调用载荷 → Kivio 对话 Todo 快照。
///
/// 部分 ACP CLI 不发标准 `sessionUpdate: "plan"`，而是走普通 `tool_call` / `tool_call_update`：
/// - Antigravity：`name: "update_steps"`, `rawInput.steps`（`{ title, status: pending|in_progress|done|skipped|failed }`）
/// - OpenCode：`title: "todowrite"`, `rawInput.todos` / `rawOutput.metadata.todos`（`{ id?, content, status }`）
/// - Kimi / Hermes：`SetTodoList` / `TodoList` / `todo_list`，`rawInput.todos` / `rawInput.items`
/// - Grok / 通用 ACP：`name`/`toolName`/`title` 为 `todo_write` / `TodoWrite`，`rawInput.todos`
pub(crate) fn todo_state_from_acp_tool(
    input: &Value,
) -> Option<crate::chat::types::AgentTodoState> {
    let tool_name = input
        .get("name")
        .or_else(|| input.get("toolName"))
        .or_else(|| input.pointer("/_meta/x.ai/tool/name"))
        .or_else(|| input.get("title"))
        .and_then(Value::as_str)
        .map(str::trim)
        .map(str::to_ascii_lowercase);
    let args = input
        .get("rawInput")
        .filter(|value| !value.is_null())
        .or_else(|| input.get("args"));

    let (raw_items, id_prefix) = match tool_name.as_deref() {
        Some("update_steps") => (
            args.and_then(|value| value.get("steps"))
                .and_then(Value::as_array)?,
            "acp-step",
        ),
        Some(
            "todowrite" | "todo_write" | "settodolist" | "set_todo_list" | "todolist" | "todo_list",
        ) => (
            input
                .pointer("/rawOutput/metadata/todos")
                .and_then(Value::as_array)
                .or_else(|| {
                    args.and_then(|value| value.get("todos").or_else(|| value.get("items")))
                        .and_then(Value::as_array)
                })?,
            "acp-todo",
        ),
        _ => (
            input
                .pointer("/rawOutput/metadata/todos")
                .and_then(Value::as_array)?,
            "acp-todo",
        ),
    };

    let mut items = Vec::with_capacity(raw_items.len());
    let mut seen = HashSet::with_capacity(raw_items.len());
    for (index, entry) in raw_items.iter().enumerate() {
        let Some(text) = entry
            .get("title")
            .or_else(|| entry.get("content"))
            .and_then(Value::as_str)
            .map(str::trim)
        else {
            continue;
        };
        let content = if text.is_empty() {
            format!("Step {}", index + 1)
        } else {
            text.to_string()
        };
        let mut id = entry
            .get("id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| format!("{id_prefix}-{}", index + 1));
        let mut suffix = index + 1;
        while !seen.insert(id.clone()) {
            id = format!("{id_prefix}-{suffix}");
            suffix += 1;
        }
        let status = match entry.get("status").and_then(Value::as_str) {
            Some("in_progress") => crate::chat::types::AgentTodoStatus::InProgress,
            Some("done" | "completed") => crate::chat::types::AgentTodoStatus::Completed,
            Some("skipped" | "cancelled" | "canceled" | "failed") => {
                crate::chat::types::AgentTodoStatus::Cancelled
            }
            _ => crate::chat::types::AgentTodoStatus::Pending,
        };
        items.push(crate::chat::types::AgentTodoItem {
            id,
            content,
            status,
            ..Default::default()
        });
    }
    if items.is_empty() && !raw_items.is_empty() {
        return None;
    }
    Some(crate::chat::types::AgentTodoState {
        items,
        updated_at: chrono::Local::now().timestamp(),
    })
}

/// 把一条 ACP `session/update` 映射为事件并维护本轮去重与上下文状态。
fn acp_apply_session_update(
    update: &serde_json::Map<String, Value>,
    state: &mut AcpUpdateState,
    sink: &mut dyn FnMut(UnifiedAgentEvent),
) {
    acp_apply_session_update_ex(update, state, None, sink);
}

fn acp_apply_session_update_ex(
    update: &serde_json::Map<String, Value>,
    state: &mut AcpUpdateState,
    terminals: Option<&AcpTerminalHost>,
    sink: &mut dyn FnMut(UnifiedAgentEvent),
) {
    let mut child_progress = None;
    if route_acp_child_update(update, state, &mut |event| child_progress = Some(event)) {
        if let Some(event) = child_progress {
            sink(event);
        }
        return;
    }
    let session_update = update
        .get("sessionUpdate")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    if matches!(
        session_update,
        "agent_thought_chunk" | "tool_call" | "tool_call_update"
    ) {
        if let Some(event) = state.finish_reply_text() {
            sink(event);
        }
    }
    match session_update {
        "agent_thought_chunk" => {
            // 思考块开始意味着上一条正文消息结束——为正文游标标记边界。
            state.text.on_boundary();
            let text = acp_update_text(update);
            if !text.is_empty() {
                if let Some(delta) = state.thought.push_chunk(text) {
                    sink(UnifiedAgentEvent::ThinkingDelta { delta });
                }
            }
        }
        "agent_message_chunk" => {
            // 正文块开始意味着上一条思考消息结束——为思考游标标记边界。
            state.thought.on_boundary();
            let text = acp_update_text(update);
            if !text.is_empty() {
                if let Some(mut delta) = state.text.push_chunk(text) {
                    if let Some(filter) = &mut state.antigravity_text {
                        delta = filter.push(&delta);
                    }
                    if !delta.is_empty() {
                        sink(UnifiedAgentEvent::TextDelta { delta });
                    }
                }
            }
        }
        // Plan snapshots do not interrupt the current text or thought stream.
        "plan" => {
            let todos = map_acp_plan_entries(update.get("entries"));
            sink(UnifiedAgentEvent::TodoWrite {
                todos: json!({ "todos": todos }),
            });
        }
        "plan_update" => {
            if let Some(entries) = update
                .get("plan")
                .filter(|plan| plan.get("type").and_then(Value::as_str) == Some("items"))
                .and_then(|plan| plan.get("entries"))
                .filter(|entries| entries.is_array())
            {
                let todos = map_acp_plan_entries(Some(entries));
                sink(UnifiedAgentEvent::TodoWrite {
                    todos: json!({ "todos": todos }),
                });
            }
        }
        "plan_removed" => sink(UnifiedAgentEvent::TodoWrite {
            todos: json!({ "todos": [] }),
        }),
        "available_commands_update" | "config_option_update" | "current_mode_update" => {}
        "usage_update" => {
            // **必须在 `_` 分支之前单独匹配**：usage 通知不是消息边界。若落进 `_`，
            // `apply_acp_session_update` 返回 true 会触发 text/thought 的 `on_boundary()`，
            // 正在流式的正文游标被重置后，后续累积快照的 starts_with 判断失效
            // → 整段正文重复发一遍。两处分发共用 `parse_acp_usage_update`（不是两份拷贝）。
            if let Some(mut usage) = parse_acp_usage_update(update) {
                state.context_window = usage.context_window_tokens.or(state.context_window);
                if usage.context_tokens.is_some() {
                    state.context_tokens = usage.context_tokens;
                } else {
                    usage.context_tokens = state.context_tokens;
                }
                sink(UnifiedAgentEvent::Usage { usage });
            }
        }
        "session_info_update" => {
            // 与 `usage_update` 一样必须放在 `_` 之前：会话元数据通知不是正文/思考边界。
            if let Some(title) = update
                .get("title")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|title| !title.is_empty())
            {
                sink(UnifiedAgentEvent::SessionTitle {
                    title: title.to_string(),
                });
            }
        }
        _ => {
            // tool_call / tool_call_update 是消息边界:发出工具事件后,重置正文与思考游标,
            // 使其后到来的累积快照被识别为新消息起点。
            if apply_acp_session_update_ex(update, &mut state.emitted_tools, terminals, &mut |e| {
                // 首次看见派工的可能就是结果帧：先创建工具，再补子会话进度，最后写终态。
                if matches!(e, UnifiedAgentEvent::ToolResult { .. }) {
                    if let Some(event) = child_progress.take() {
                        sink(event);
                    }
                }
                sink(e)
            }) {
                state.text.on_boundary();
                state.thought.on_boundary();
            }
            if let Some(event) = child_progress {
                sink(event);
            }
        }
    }
}

/// grok 的 `retry_state` 通知 → 状态行上的一句短话（不进正文）。
///
/// **为什么必须接**：上游 503 / 429 时 grok 在**静默重试**（实测 `max_retries: 15`，退避到
/// 后面单次要等半分钟），界面上一个字都没有 —— 与 claude 的 `api_retry` 完全同一类问题，
/// 复用同一个 `StatusNote` 出口和同一套文案格式。这条通知走的是厂商私有方法
/// `_x.ai/session_notification`，不是标准 `session/update`。
///
/// 形状（grok 1.0.3 实测）：
/// `{sessionUpdate:"retry_state", type:"retrying", attempt:1, max_retries:15, reason:"API error …"}`
/// `type` 非 `retrying`（重试结束）时不发 —— 状态行是瞬态的，本轮继续流就自然被覆盖。
fn acp_retry_state_note(update: &serde_json::Map<String, Value>) -> Option<String> {
    if update.get("sessionUpdate").and_then(|v| v.as_str())? != "retry_state" {
        return None;
    }
    if update.get("type").and_then(|v| v.as_str()) != Some("retrying") {
        return None;
    }
    let attempt = update.get("attempt").and_then(|v| v.as_u64())?;
    let of_max = update
        .get("max_retries")
        .and_then(|v| v.as_u64())
        .map(|max| format!("/{max}"))
        .unwrap_or_default();
    let cause = update
        .get("reason")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        // reason 是一整句英文错误（含 body 片段），状态行放不下也没必要 —— 截到能认出
        // 「是什么故障」为止。
        .map(|s| head_chars(s, 80));
    Some(match cause {
        Some(text) => format!("retry {attempt}{of_max} · {text}"),
        None => format!("retry {attempt}{of_max}"),
    })
}

/// 取前 n 个字符（按字符而非字节，避免切裂多字节）。
fn head_chars(s: &str, n: usize) -> String {
    if s.chars().count() <= n {
        return s.to_string();
    }
    let head: String = s.chars().take(n).collect();
    format!("{head}…")
}

// ===========================================================================================
// Persistent ACP session: keep the agent process alive across turns.
// ===========================================================================================

/// A live ACP connection: one `session/new` (or `session/load`) + `set_model`, then many
/// `session/prompt` turns over the same process. Owned exclusively by its actor task.
pub struct AcpSession {
    child: Child,
    stdin: AgentStdin,
    reader: Lines<BufReader<AgentStdout>>,
    agent_id: String,
    session_id: String,
    prompt_tail: AcpPromptTail,
    grok_subagents: Option<GrokSubagents>,
    permission_fallback: Option<PermissionFallback>,
    kivio_tools: ManagedAcpTools,
    _opencode_mcp_config: Option<tempfile::NamedTempFile>,
    pub(crate) supports_load: bool,
    next_id: u64,
    /// Ring-buffered stderr tail (N1): drained for the process lifetime, joined on close / error
    /// so a silent handshake/turn failure surfaces the CLI's stderr.
    stderr_tail: Option<tokio::task::JoinHandle<String>>,
    live_stderr: std::sync::Arc<parking_lot::Mutex<String>>,
    /// The `configOptions` id for the model selector, if this agent exposes one (used by
    /// `session/set_config_option`); `None` → fall back to `session/set_model`.
    model_config_id: Option<String>,
    /// The `configOptions` id for reasoning/thinking level, if any. `None` (launch-flag-only CLIs)
    /// → a reasoning change forces a reconnect instead.
    reasoning_config_id: Option<String>,
    /// Whether the advertised reasoning `configOption` lists `"default"` as a selectable value.
    /// CLIs like Grok 1.0.92 and Antigravity only list concrete effort levels and reject
    /// `value: "default"` with `-32602 Invalid params`.
    reasoning_supports_default: bool,
    /// Agents whose reasoning is exclusively controlled via ACP `configOptions` (never via CLI
    /// launch flags, e.g. Antigravity). When the selected model does not advertise a reasoning
    /// selector (such as Orchestrator), omit the option rather than reconnecting in a loop.
    reasoning_via_config_only: bool,
    /// Normalized model/reasoning the live session currently reflects, for mid-turn change
    /// detection (N3). `None` = agent default when the CLI did not advertise an initial model id.
    current_model: Option<String>,
    /// Model id advertised by the CLI at handshake before any explicit override — used to avoid
    /// redundant `set_config_option` after catalog backfill and to restore CLI default on `"default"`.
    default_model: Option<String>,
    current_reasoning: Option<String>,
    /// Reasoning level advertised by the CLI at handshake or model switch, before any
    /// explicit override — used to restore CLI default when `"default"` is not offered.
    default_reasoning: Option<String>,
    mode_state: Value,
    current_mode: Option<String>,
    model_catalog: AcpModelCatalog,
    terminals: Option<AcpTerminalHost>,
    pending_fallback_instructions: Option<String>,
}

/// Sentinel returned by `run_turn` when a config change (reasoning without a config option) can
/// only take effect by relaunching the CLI with new args — `run_persistent_turn` reconnects fresh.
pub const NEEDS_RECONNECT: &str = "__needs_reconnect__";
/// Sentinel returned by `connect` when an ACP agent does not support resuming a prior session
/// (`loadSession` not advertised or `session/load` rejected with `-32601 Method not found`).
pub const UNSUPPORTED_ACP_RESUME: &str = "__acp_resume_unsupported__";

fn normalize_opt(value: Option<&str>) -> Option<String> {
    value
        .map(str::trim)
        .filter(|s| !s.is_empty() && *s != "default")
        .map(str::to_string)
}

/// Scan an ACP `session/new` result's `configOptions` for the model + reasoning selector ids.
fn find_config_ids(result: &Value) -> (Option<String>, Option<String>) {
    let mut model_id = None;
    let mut reasoning_id = None;
    if let Some(config_options) = result.get("configOptions").and_then(|v| v.as_array()) {
        for raw in config_options {
            let Some(option) = raw.as_object() else {
                continue;
            };
            let id = option.get("id").and_then(|v| v.as_str()).unwrap_or("");
            let category = option
                .get("category")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            if model_id.is_none() && (id == "model" || category == "model") {
                model_id = Some(id.to_string());
            } else if reasoning_id.is_none() && is_reasoning_config(id, category) {
                let choices: Vec<RuntimeModelOption> = flatten_config_select_options(raw)
                    .into_iter()
                    .filter_map(|entry| {
                        let value = entry
                            .get("value")
                            .or_else(|| entry.get("id"))
                            .and_then(|v| v.as_str())?
                            .trim();
                        (!value.is_empty()).then(|| RuntimeModelOption {
                            capabilities: None,
                            id: value.to_string(),
                            label: value.to_string(),
                            context_window_tokens: None,
                        })
                    })
                    .collect();
                if !is_boolean_toggle_efforts(&choices) {
                    reasoning_id = Some(id.to_string());
                }
            }
        }
    }
    (model_id, reasoning_id)
}

/// Build the ACP request to switch the session model: `set_config_option` when the agent exposes a
/// model config id, else `set_model`. Pure so the per-turn model-switch (N3) is unit-testable.
fn model_set_rpc(
    session_id: &str,
    model_config_id: Option<&str>,
    chosen: &str,
) -> (&'static str, Value) {
    match model_config_id {
        Some(cfg) => (
            "session/set_config_option",
            json!({ "sessionId": session_id, "configId": cfg, "value": chosen }),
        ),
        None => (
            "session/set_model",
            json!({ "sessionId": session_id, "modelId": chosen }),
        ),
    }
}

/// 会话模式（OpenCode 的 build / plan）。T3 `AcpSessionRuntime.setMode` 同款：优先
/// `category:"mode"` 的 select configOption（也兼容缺失 type），否则 ACP v1 的
/// `modes` → `session/set_mode`。只发 CLI 自报过的取值：其他 ACP CLI 的 sandbox 档
/// （grok 的 ask / strict）不会被误当成模式发出去；已是该模式也不发。
fn mode_set_rpc(
    session_id: &str,
    result: &Value,
    mode: Option<&str>,
) -> Result<Option<(&'static str, Value)>, String> {
    let Some(mode) = mode.map(str::trim).filter(|m| !m.is_empty()) else {
        return Ok(None);
    };
    let unsupported = || format!("ACP agent does not offer session mode {mode}");
    let offers = |list: Option<&Value>, key: &str| {
        list.and_then(Value::as_array).is_some_and(|items| {
            items
                .iter()
                .any(|item| item.get(key).and_then(Value::as_str) == Some(mode))
        })
    };
    let config = result
        .get("configOptions")
        .and_then(Value::as_array)
        .and_then(|options| {
            options.iter().find(|option| {
                option.get("category").and_then(Value::as_str) == Some("mode")
                    && option
                        .get("type")
                        .map_or(true, |kind| kind.as_str() == Some("select"))
            })
        });
    if let Some(option) = config {
        if option.get("currentValue").and_then(Value::as_str) == Some(mode) {
            return Ok(None);
        }
        let id = option
            .get("id")
            .and_then(Value::as_str)
            .ok_or_else(unsupported)?;
        if !offers(option.get("options"), "value") {
            return Err(unsupported());
        }
        return Ok(Some((
            "session/set_config_option",
            json!({ "sessionId": session_id, "configId": id, "value": mode }),
        )));
    }
    let modes = result.get("modes").ok_or_else(unsupported)?;
    if modes.get("currentModeId").and_then(Value::as_str) == Some(mode) {
        return Ok(None);
    }
    if !offers(modes.get("availableModes"), "id") {
        return Err(unsupported());
    }
    Ok(Some((
        "session/set_mode",
        json!({ "sessionId": session_id, "modeId": mode }),
    )))
}

fn acp_current_mode(result: &Value) -> Option<String> {
    if let Some(current) = result
        .get("configOptions")
        .and_then(Value::as_array)
        .and_then(|options| {
            options.iter().find(|option| {
                option.get("category").and_then(Value::as_str) == Some("mode")
                    && option
                        .get("type")
                        .map_or(true, |kind| kind.as_str() == Some("select"))
            })
        })
        .and_then(|option| option.get("currentValue"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|m| !m.is_empty())
    {
        return Some(current.to_string());
    }
    result
        .get("modes")
        .and_then(|modes| modes.get("currentModeId"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|m| !m.is_empty())
        .map(str::to_string)
}

fn refresh_acp_mode_state(state: &mut Value, response: &Value, applied_mode: Option<&str>) {
    if !state.is_object() {
        *state = json!({});
    }
    if let Some(options) = response.get("configOptions") {
        state["configOptions"] = options.clone();
    } else if let Some(mode) = applied_mode {
        if let Some(options) = state.get_mut("configOptions").and_then(Value::as_array_mut) {
            for option in options {
                if option.get("category").and_then(Value::as_str) == Some("mode") {
                    option["currentValue"] = json!(mode);
                }
            }
        }
    }
    if let Some(modes) = response.get("modes") {
        state["modes"] = modes.clone();
    } else if let Some(mode) = applied_mode {
        if !state["modes"].is_object() {
            state["modes"] = json!({});
        }
        state["modes"]["currentModeId"] = json!(mode);
    }
}

fn apply_acp_live_config(
    state: &mut Value,
    catalog: &mut AcpModelCatalog,
    response: &Value,
    applied_mode: Option<&str>,
) -> bool {
    let updates = Value::Object(std::mem::take(&mut catalog.live_config));
    refresh_acp_mode_state(state, &updates, None);
    let notified_mode = updates["currentModeId"].as_str();
    refresh_acp_mode_state(state, &Value::Null, notified_mode);
    refresh_acp_mode_state(state, response, None);
    // A notification or reply takes precedence over our requested mode.
    if notified_mode.is_none()
        && acp_current_mode(&updates).is_none()
        && acp_current_mode(response).is_none()
    {
        refresh_acp_mode_state(state, &Value::Null, applied_mode);
    }
    updates.get("configOptions").is_some() || response.get("configOptions").is_some()
}

fn config_accepts_value(state: &Value, config_id: &str, value: &str) -> bool {
    state["configOptions"]
        .as_array()
        .and_then(|options| options.iter().find(|option| option["id"] == config_id))
        .is_some_and(|option| {
            flatten_config_select_options(option)
                .into_iter()
                .any(|entry| {
                    entry
                        .get("value")
                        .or_else(|| entry.get("id"))
                        .and_then(Value::as_str)
                        .is_some_and(|option| option.trim().eq_ignore_ascii_case(value.trim()))
                })
        })
}

fn desired_acp_session_mode<'a>(agent_id: &str, mode: Option<&'a str>) -> Option<&'a str> {
    match agent_id {
        "opencode" => {
            mode.map(|m| crate::external_agents::providers::opencode::session_mode(Some(m)))
        }
        "antigravity" => mode
            .map(str::trim)
            .filter(|m| matches!(*m, "plan" | "accept-edits")),
        _ => None,
    }
}

fn acp_reasoning_state(value: &Value) -> (Option<String>, bool) {
    let (options, current) = extract_acp_reasoning(value);
    let supports_default = options
        .iter()
        .any(|option| option.id.eq_ignore_ascii_case("default"));
    (normalize_opt(current.as_deref()), supports_default)
}

/// What a mid-turn reasoning change needs (N3): nothing, an in-session `set_config_option`, or a
/// full relaunch (agents whose reasoning is a launch flag only).
#[derive(Debug, Clone, PartialEq, Eq)]
enum ReasoningAction {
    NoChange,
    SetConfig { config_id: String, value: String },
    Reconnect,
}

fn reasoning_action(
    current: &Option<String>,
    desired: &Option<String>,
    config_id: &Option<String>,
    supports_default: bool,
    default_reasoning: &Option<String>,
    via_config_only: bool,
) -> ReasoningAction {
    if current == desired {
        return ReasoningAction::NoChange;
    }
    match (config_id, desired) {
        (Some(cfg), Some(value)) => ReasoningAction::SetConfig {
            config_id: cfg.clone(),
            value: value.clone(),
        },
        (Some(cfg), None) if supports_default => ReasoningAction::SetConfig {
            config_id: cfg.clone(),
            value: "default".to_string(),
        },
        // When the CLI's selector has no "default" option (e.g. Grok 1.0.92, Antigravity),
        // an unset override keeps the CLI's advertised default instead of sending "default";
        // if the session was previously moved to an explicit level, switch back to that default.
        (Some(cfg), None) => match default_reasoning {
            Some(def) if current.as_deref() != Some(def.as_str()) => ReasoningAction::SetConfig {
                config_id: cfg.clone(),
                value: def.clone(),
            },
            _ => ReasoningAction::NoChange,
        },
        (None, _) if via_config_only => ReasoningAction::NoChange,
        (None, None) if current == default_reasoning => ReasoningAction::NoChange,
        (None, _) => ReasoningAction::Reconnect,
    }
}

impl AcpSession {
    #[allow(clippy::too_many_arguments)]
    pub async fn connect(
        agent_id: &str,
        resolved_bin: &Path,
        args: &[String],
        cwd: &Path,
        model: Option<&str>,
        reasoning: Option<&str>,
        // 会话模式（OpenCode build / plan），取自权限胶囊；CLI 没自报该值时忽略。
        mode: Option<&str>,
        mcp: Option<&crate::app_mcp::McpCredential>,
        resume_session: Option<&str>,
        additional_directories: &[String],
    ) -> Result<Self, String> {
        Self::connect_with_instructions(
            agent_id,
            resolved_bin,
            args,
            cwd,
            model,
            reasoning,
            mode,
            mcp,
            resume_session,
            additional_directories,
            None,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn connect_with_instructions(
        agent_id: &str,
        resolved_bin: &Path,
        args: &[String],
        cwd: &Path,
        model: Option<&str>,
        reasoning: Option<&str>,
        // 会话模式（OpenCode build / plan），取自权限胶囊；CLI 没自报该值时忽略。
        mode: Option<&str>,
        mcp: Option<&crate::app_mcp::McpCredential>,
        resume_session: Option<&str>,
        additional_directories: &[String],
        session_instructions: Option<&str>,
    ) -> Result<Self, String> {
        let mut command = crate::external_agents::spawn::cli_command(resolved_bin);
        let antigravity = agent_id == "antigravity";
        let kivio_tools = ManagedAcpTools {
            names: mcp
                .map(|credential| credential.tool_names())
                .unwrap_or_default(),
            grok: agent_id == "grok",
            antigravity,
        };
        let opencode_mcp_config = mcp
            .filter(|_| agent_id == "opencode")
            .and_then(|credential| {
                let tools = credential.tool_names();
                crate::external_agents::providers::opencode::configure_kivio_mcp(
                    &mut command,
                    &tools,
                )
            });
        if antigravity {
            command.env("AGY_CLI_DISABLE_AUTO_UPDATE", "true");
        }
        crate::external_agents::spawn::bypass_loopback_proxy(&mut command);
        let mut child = crate::external_agents::spawn::AgentChild::spawn(
            command
                .args(args)
                .current_dir(cwd)
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .no_console_window()
                .kill_on_drop(true),
        )
        .map_err(|e| format!("spawn: {e}"))?;
        let live_stderr = std::sync::Arc::new(parking_lot::Mutex::new(String::new()));
        let stderr_tail = crate::external_agents::spawn::spawn_live_stderr_tail(
            child.stderr.take(),
            live_stderr.clone(),
        );
        let mut stdin = match child.stdin.take() {
            Some(s) => s,
            None => {
                let tail = join_tail(&mut child, stderr_tail).await;
                return Err(fold_stderr("spawn: stdin unavailable".to_string(), &tail));
            }
        };
        let stdout = match child.stdout.take() {
            Some(s) => s,
            None => {
                let tail = join_tail(&mut child, stderr_tail).await;
                return Err(fold_stderr("spawn: stdout unavailable".to_string(), &tail));
            }
        };
        let mut reader = BufReader::new(stdout).lines();
        let client_mode = AcpClientMode::live(agent_id);
        let mut terminals = (client_mode == AcpClientMode::HostTerminal)
            .then(|| AcpTerminalHost::new(cwd.to_path_buf()));

        // Fallible handshake, isolated so an error path can kill the child and fold in stderr.
        let handshake = async {
            write_rpc(&mut stdin, 1, "initialize", acp_initialize_params(client_mode))
                .await
                .map_err(|e| format!("initialize: {e}"))?;
            let init_result = acp_read_until_id(
                &mut reader,
                &mut stdin,
                terminals.as_mut(),
                None,
                1,
                ACP_INITIALIZE_TIMEOUT,
            )
            .await
            .and_then(AcpHandshakeReply::into_result)
            .map_err(|e| format!("initialize: {e}"))?;
            validate_initialize_result(&init_result)?;
            let mcp_servers = kivio_mcp_servers(
                &init_result,
                mcp.map(|credential| (credential.url.as_str(), credential.authorization.as_str())),
            )?;
            let additional_directories = agent_supports_additional_directories(&init_result)
                .then_some(additional_directories);

            // session/new for a fresh session, session/load to resume a prior one.
            // One Kivio conversation ↔ one native session id: load failure must
            // surface (caller only starts fresh when the CLI says the id is gone).
            let resume_session = resume_session.filter(|id| !id.is_empty());
            let supports_resume = init_result
                .pointer("/agentCapabilities/sessionCapabilities/resume")
                .is_some_and(Value::is_object);
            let supports_load = init_result
                .pointer("/agentCapabilities/loadSession")
                .and_then(Value::as_bool)
                == Some(true);
            let mut model_catalog =
                AcpModelCatalog::from_initialize(agent_id, &init_result, resume_session.is_some());
            let mut next_id: u64 = 2;
            let (result, session_id, pending_fallback_instructions) = match resume_session {
                Some(sid) => {
                    if !antigravity && !supports_load && !supports_resume {
                        return Err(UNSUPPORTED_ACP_RESUME.to_string());
                    }
                    let mut attempts = Vec::new();
                    if supports_resume && (antigravity || !supports_load) {
                        attempts.push(("session/resume", cli_protocol_cwd(resolved_bin, cwd)));
                    }
                    if supports_load || antigravity {
                        attempts.extend(
                            crate::external_agents::wsl::cwd_spellings_for_cli(resolved_bin, cwd)
                                .into_iter()
                                .map(|path| ("session/load", path)),
                        );
                    }
                    if supports_resume && supports_load && !antigravity {
                        attempts.push(("session/resume", cli_protocol_cwd(resolved_bin, cwd)));
                    }
                    let mut checked_listing = false;
                    let mut last_err = None;
                    let mut loaded = None;
                    for (method, cwd_try) in attempts {
                        // agy 1.5.10 accepts an unknown ID in session/load and fails
                        // only after sending the prompt. Verify the ID before that fallback.
                        if antigravity && method == "session/load" && !checked_listing {
                            if !acp_session_is_listed(&mut reader, &mut stdin, sid, &mut next_id).await? {
                                return Err(crate::external_agents::providers::antigravity::MISSING_RESUME_TARGET.into());
                            }
                            checked_listing = true;
                        }
                        let params = build_session_load_params(
                            &cwd_try,
                            sid,
                            &mcp_servers,
                            additional_directories,
                        );
                        let id = next_id;
                        next_id += 1;
                        write_rpc(&mut stdin, id, method, params)
                            .await
                            .map_err(|e| format!("{method}: {e}"))?;
                        match acp_read_until_id(
                            &mut reader,
                            &mut stdin,
                            terminals.as_mut(),
                            model_catalog.handshake(Some(sid), None),
                            id,
                            ACP_SESSION_RESUME_TIMEOUT,
                        )
                        .await
                        .map_err(|err| format!("{method}: {err}"))?
                        .into_result()
                        {
                            Ok(result) => {
                                if !result.is_object()
                                    || result.get("sessionId")
                                        .is_some_and(|id| id.as_str() != Some(sid))
                                {
                                    return Err(format!("ACP protocol error: invalid {method} result"));
                                }
                                loaded = Some(result);
                                break;
                            }
                            Err(err)
                                if err.to_ascii_lowercase().contains("method not found")
                                    || err.contains("-32601") =>
                            {
                                last_err = Some(UNSUPPORTED_ACP_RESUME.to_string());
                            }
                            Err(err) if is_missing_acp_session_error(&err)
                                || (method == "session/resume" && err == format!("Failed to read session {sid}; retry, or load it with session/load")) =>
                            {
                                last_err = Some(format!("{method}: {err}"));
                            }
                            Err(err) => {
                                // OpenCode reports the same service error for a missing session
                                // and a backend failure. Only a complete listing proves absence.
                                if agent_id == "opencode"
                                    && err == "Internal error: OpenCode service failure"
                                    && init_result.pointer("/agentCapabilities/sessionCapabilities/list").is_some_and(Value::is_object)
                                    && matches!(acp_session_is_listed(&mut reader, &mut stdin, sid, &mut next_id).await, Ok(false))
                                {
                                    return Err(format!("{method}: session {sid} not found"));
                                }
                                return Err(format!("{method}: {err}"));
                            }
                        }
                    }
                    let result = loaded.ok_or_else(|| {
                        last_err.unwrap_or_else(|| format!("session/load: session {sid} not found"))
                    })?;
                    (result, sid.to_string(), None)
                }
                None => {
                    let (meta, fallback_instructions) = acp_session_new_instructions_meta(
                        agent_id,
                        &init_result,
                        session_instructions,
                    );
                    write_rpc(
                        &mut stdin,
                        next_id,
                        "session/new",
                        build_session_new_params_with_meta(
                            &cli_protocol_cwd(resolved_bin, cwd),
                            &mcp_servers,
                            additional_directories,
                            meta,
                        ),
                    )
                    .await
                    .map_err(|e| format!("session-new: {e}"))?;
                    let result = acp_read_until_id(
                        &mut reader,
                        &mut stdin,
                        terminals.as_mut(),
                        model_catalog.handshake(None, None),
                        next_id,
                        ACP_SESSION_NEW_TIMEOUT,
                    )
                    .await
                    .and_then(AcpHandshakeReply::into_result)
                    .map_err(|e| format!("session-new: {e}"))?;
                    next_id += 1;
                    let session_id = result
                        .get("sessionId")
                        .and_then(|v| v.as_str())
                        .filter(|id| !id.is_empty())
                        .map(str::to_string)
                        .ok_or_else(|| "session-new: invalid session/new response".to_string())?;
                    (result, session_id, fallback_instructions)
                }
            };

            if let Some(host) = &mut terminals {
                host.set_session_id(session_id.clone());
            }
            let mut mode_state = json!({});
            apply_acp_live_config(&mut mode_state, &mut model_catalog, &result, None);
            let mut current_mode = acp_current_mode(&mode_state);
            let mut advertised_model_reasoning =
                normalize_opt(extract_acp_current(&result).1.as_deref());
            let (model_config_id, _) = find_config_ids(&mode_state);

            // Optional model selection (set_config_option / set_model), mirroring run_acp_session.
            let default_model = model_catalog.current_model.clone();
            let chosen_model = normalize_opt(model);
            if let Some(chosen) = chosen_model.as_deref() {
                let (set_method, set_params) =
                    model_set_rpc(&session_id, model_config_id.as_deref(), chosen);
                write_rpc(&mut stdin, next_id, set_method, set_params)
                    .await
                    .map_err(|e| format!("session-new: {e}"))?;
                let selected = acp_read_until_id(
                    &mut reader,
                    &mut stdin,
                    terminals.as_mut(),
                    model_catalog.handshake(Some(&session_id), Some(chosen)),
                    next_id,
                    Duration::from_secs(10),
                )
                .await?
                .into_result()?;
                apply_acp_live_config(&mut mode_state, &mut model_catalog, &selected, None);
                current_mode = acp_current_mode(&mode_state).or(current_mode);
                if selected.get("models").is_some() {
                    advertised_model_reasoning =
                        normalize_opt(extract_acp_current(&selected).1.as_deref());
                }
                next_id += 1;
            }
            let opencode = agent_id == "opencode";
            let mode = if opencode {
                Some(crate::external_agents::providers::opencode::session_mode(mode))
            } else {
                mode
            };
            let required_mode = antigravity && matches!(mode, Some("plan" | "accept-edits"))
                || opencode && (mode == Some("plan") || resume_session.is_some());
            let selected = mode_set_rpc(&session_id, &mode_state, mode);
            let already_in_mode = matches!(selected, Ok(None)) && mode.is_some();
            let rpc = if required_mode {
                selected?
            } else {
                selected.unwrap_or(None)
            };
            if let Some((set_method, set_params)) = rpc {
                write_rpc(&mut stdin, next_id, set_method, set_params)
                    .await
                    .map_err(|e| format!("session-new: {e}"))?;
                let selected = acp_read_until_id(
                    &mut reader,
                    &mut stdin,
                    terminals.as_mut(),
                    model_catalog.handshake(Some(&session_id), None),
                    next_id,
                    Duration::from_secs(10),
                )
                .await?;
                if required_mode || opencode {
                    let applied = selected.into_result()?;
                    apply_acp_live_config(&mut mode_state, &mut model_catalog, &applied, mode);
                    current_mode = acp_current_mode(&mode_state).or_else(|| mode.map(str::to_string));
                } else if let Ok(applied) = selected.into_result() {
                    apply_acp_live_config(&mut mode_state, &mut model_catalog, &applied, mode);
                    current_mode = acp_current_mode(&mode_state).or_else(|| mode.map(str::to_string));
                }
                next_id += 1;
            } else if already_in_mode {
                current_mode = mode.map(str::to_string);
            }

            let (model_config_id, reasoning_config_id) = find_config_ids(&mode_state);
            let (current_reasoning, reasoning_supports_default) = acp_reasoning_state(&mode_state);
            Ok::<_, String>((
                session_id,
                init_result
                    .pointer("/agentInfo/name")
                    .and_then(Value::as_str)
                    == Some("Kimi Code CLI"),
                antigravity && antigravity_supports_prompt_steer(&init_result),
                agent_id == "hermes" || init_result.pointer("/agentInfo/name").and_then(Value::as_str)
                    .is_some_and(|name| name.eq_ignore_ascii_case("hermes-agent")),
                supports_load || supports_resume,
                next_id,
                model_config_id,
                reasoning_config_id,
                reasoning_supports_default,
                chosen_model.or_else(|| default_model.clone()),
                default_model,
                current_reasoning,
                advertised_model_reasoning,
                mode_state,
                current_mode,
                model_catalog,
                pending_fallback_instructions,
            ))
        }
        .await;

        match handshake {
            Ok((
                session_id,
                trailing_usage_update,
                antigravity_prompt_steer,
                hermes_wake,
                supports_load,
                next_id,
                model_config_id,
                reasoning_config_id,
                reasoning_supports_default,
                current_model,
                default_model,
                current_reasoning,
                advertised_model_reasoning,
                mode_state,
                current_mode,
                model_catalog,
                pending_fallback_instructions,
            )) => {
                // Only Grok passes reasoning effort via CLI launch flags when `configOptions` has
                // no reasoning selector; all other ACP agents configure reasoning solely via ACP.
                let reasoning_via_config_only = agent_id != "grok";
                let default_reasoning = if reasoning_config_id.is_some() {
                    current_reasoning.clone()
                } else {
                    advertised_model_reasoning.clone()
                };
                let current_reasoning = if reasoning_config_id.is_some() {
                    current_reasoning
                } else if reasoning_via_config_only {
                    None
                } else {
                    normalize_opt(reasoning).or(advertised_model_reasoning)
                };
                Ok(Self {
                    child,
                    stdin,
                    reader,
                    agent_id: agent_id.to_string(),
                    session_id,
                    prompt_tail: if antigravity {
                        if antigravity_prompt_steer {
                            AcpPromptTail::AntigravityWakeSteer
                        } else {
                            AcpPromptTail::AntigravityWake
                        }
                    } else if hermes_wake {
                        AcpPromptTail::HermesWake
                    } else if trailing_usage_update {
                        AcpPromptTail::KimiUsage
                    } else {
                        AcpPromptTail::None
                    },
                    permission_fallback: PermissionFallback::for_agent(agent_id),
                    grok_subagents: (agent_id == "grok").then(GrokSubagents::default),
                    kivio_tools,
                    _opencode_mcp_config: opencode_mcp_config,
                    supports_load,
                    next_id,
                    stderr_tail: Some(stderr_tail),
                    live_stderr,
                    model_config_id,
                    reasoning_config_id,
                    reasoning_supports_default,
                    reasoning_via_config_only,
                    current_model,
                    default_model,
                    current_reasoning,
                    default_reasoning,
                    mode_state,
                    current_mode,
                    model_catalog,
                    terminals,
                    pending_fallback_instructions,
                })
            }
            Err(msg) => {
                let tail = join_tail(&mut child, stderr_tail).await;
                if msg == UNSUPPORTED_ACP_RESUME
                    || (antigravity
                        && msg
                            == crate::external_agents::providers::antigravity::MISSING_RESUME_TARGET)
                {
                    return Err(msg);
                }
                Err(fold_stderr(msg, &tail))
            }
        }
    }

    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    /// 常驻子进程的 pid。只作为注册表元数据（诊断 / 「两轮是不是同一个进程」），
    /// 关停一律走 actor 的 `Close`，绝不按 pid 杀。
    pub fn child_pid(&self) -> Option<u32> {
        self.child.id()
    }

    /// Run one prompt turn over the live session. Emits events into `events`; an incoming
    /// `Cancel` on `control` sends `session/cancel` without killing the process.
    ///
    /// `model`/`reasoning` are re-applied per turn (N3): a model change goes through
    /// `session/set_config_option` / `session/set_model` in-session; a reasoning change with no
    /// config option (grok's launch-flag reasoning) returns `Err(NEEDS_RECONNECT)` so the caller
    /// relaunches the CLI with new args.
    pub async fn run_turn(
        &mut self,
        prompt: &str,
        model: Option<&str>,
        reasoning: Option<&str>,
        images: &[crate::external_agents::attachments::ImageBlock],
        extra_writable_roots: &[String],
        events: &mpsc::Sender<UnifiedAgentEvent>,
        control: &mut mpsc::Receiver<SessionCommand>,
        approvals: &mut Option<ApprovalBridge>,
        turn_cancelled: Option<&tokio_util::sync::CancellationToken>,
        delivery: &TurnDelivery,
    ) -> Result<(), String> {
        self.run_turn_with_mode(
            prompt,
            model,
            reasoning,
            None,
            images,
            extra_writable_roots,
            events,
            control,
            approvals,
            turn_cancelled,
            delivery,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn run_turn_with_mode(
        &mut self,
        prompt: &str,
        model: Option<&str>,
        reasoning: Option<&str>,
        mode: Option<&str>,
        images: &[crate::external_agents::attachments::ImageBlock],
        extra_writable_roots: &[String],
        events: &mpsc::Sender<UnifiedAgentEvent>,
        control: &mut mpsc::Receiver<SessionCommand>,
        approvals: &mut Option<ApprovalBridge>,
        turn_cancelled: Option<&tokio_util::sync::CancellationToken>,
        delivery: &TurnDelivery,
    ) -> Result<(), String> {
        self.live_stderr.lock().clear();
        let result = async {
            if let Some(host) = &mut self.terminals {
                host.set_extra_roots(extra_writable_roots);
            }
            self.sync_live_config(&Value::Null, None);
            // Apply mid-session config changes before sending the prompt (N3).
            let desired_model = normalize_opt(model).or_else(|| self.default_model.clone());
            if desired_model != self.current_model {
                if let Some(chosen) = desired_model.as_deref() {
                    let id = self.next_id;
                    self.next_id += 1;
                    let (method, params) =
                        model_set_rpc(&self.session_id, self.model_config_id.as_deref(), chosen);
                    write_rpc(&mut self.stdin, id, method, params).await?;
                    let selected = acp_read_until_id(
                        &mut self.reader,
                        &mut self.stdin,
                        self.terminals.as_mut(),
                        self.model_catalog
                            .handshake(Some(&self.session_id), Some(chosen)),
                        id,
                        Duration::from_secs(10),
                    )
                    .await?
                    .into_result()?;
                    if self.sync_live_config(&selected, None) {
                        self.default_reasoning = self.current_reasoning.clone();
                    }
                }
                self.current_model = desired_model;
            }

            if let Some(desired_mode) = desired_acp_session_mode(&self.agent_id, mode) {
                if self.current_mode.as_deref() != Some(desired_mode) {
                    match mode_set_rpc(&self.session_id, &self.mode_state, Some(desired_mode)) {
                        Ok(Some((method, params))) => {
                            let id = self.next_id;
                            self.next_id += 1;
                            if write_rpc(&mut self.stdin, id, method, params)
                                .await
                                .is_err()
                            {
                                return Err(NEEDS_RECONNECT.to_string());
                            }
                            let selected = acp_read_until_id(
                                &mut self.reader,
                                &mut self.stdin,
                                self.terminals.as_mut(),
                                self.model_catalog.handshake(Some(&self.session_id), None),
                                id,
                                Duration::from_secs(10),
                            )
                            .await
                            .and_then(AcpHandshakeReply::into_result)
                            .map_err(|_| NEEDS_RECONNECT.to_string())?;
                            self.sync_live_config(&selected, Some(desired_mode));
                            self.current_mode = acp_current_mode(&self.mode_state)
                                .or_else(|| Some(desired_mode.to_string()));
                        }
                        Ok(None) => {
                            self.current_mode = Some(desired_mode.to_string());
                        }
                        Err(_) => return Err(NEEDS_RECONNECT.to_string()),
                    }
                }
            }

            let desired_reasoning = normalize_opt(reasoning);
            match reasoning_action(
                &self.current_reasoning,
                &desired_reasoning,
                &self.reasoning_config_id,
                self.reasoning_supports_default,
                &self.default_reasoning,
                self.reasoning_via_config_only,
            ) {
                ReasoningAction::NoChange => {}
                ReasoningAction::SetConfig { config_id, value }
                    if config_accepts_value(&self.mode_state, &config_id, &value) =>
                {
                    let id = self.next_id;
                    self.next_id += 1;
                    write_rpc(
                    &mut self.stdin,
                    id,
                    "session/set_config_option",
                    json!({ "sessionId": self.session_id, "configId": config_id, "value": value }),
                )
                .await?;
                    let selected = acp_read_until_id(
                        &mut self.reader,
                        &mut self.stdin,
                        self.terminals.as_mut(),
                        self.model_catalog.handshake(Some(&self.session_id), None),
                        id,
                        Duration::from_secs(10),
                    )
                    .await?
                    .into_result()?;
                    self.current_reasoning = if value.eq_ignore_ascii_case("default") {
                        None
                    } else {
                        Some(value)
                    };
                    self.sync_live_config(&selected, None);
                }
                ReasoningAction::SetConfig { .. } => {}
                // Reasoning is a launch flag (grok) — only a relaunch with new args applies it.
                ReasoningAction::Reconnect => return Err(NEEDS_RECONNECT.to_string()),
            }

            if turn_cancelled.is_some_and(|token| token.is_cancelled()) {
                return Err("cancelled".into());
            }
            let advertised_compact = if prompt.trim().eq_ignore_ascii_case("/compact")
                && crate::external_agents::registry::get_agent_def(&self.agent_id)
                    .is_some_and(crate::external_agents::compact::requires_advertised_compact)
            {
                Some(
                    acp_wait_for_advertised_compact(
                        &mut self.reader,
                        &mut self.stdin,
                        self.terminals.as_mut(),
                        &mut self.model_catalog,
                        &self.session_id,
                        turn_cancelled,
                    )
                    .await?,
                )
            } else {
                None
            };
            let prompt = advertised_compact.as_deref().unwrap_or(prompt);
            let effective_prompt = match self.pending_fallback_instructions.take() {
                Some(instructions) => std::borrow::Cow::Owned(
                    crate::external_agents::prompt::prepend_fallback_instructions(
                        &instructions,
                        prompt,
                    ),
                ),
                None => std::borrow::Cow::Borrowed(prompt),
            };
            let outcome_watcher = self
                .prompt_tail
                .is_antigravity()
                .then(|| AntigravityOutcomeWatcher::start(&self.session_id));
            let prompt_id = self.next_id;
            self.next_id += 1;
            let params = json!({
                "sessionId": self.session_id,
                "prompt": acp_prompt_blocks(&effective_prompt, images),
            });
            delivery.mark_possibly_sent();
            write_rpc(&mut self.stdin, prompt_id, "session/prompt", params).await?;

            let result = acp_read_prompt_with_steer(
                &mut self.reader,
                &mut self.stdin,
                self.terminals.as_mut(),
                prompt_id,
                &mut self.next_id,
                &self.session_id,
                self.prompt_tail,
                self.permission_fallback,
                &self.kivio_tools,
                &mut self.model_catalog,
                self.grok_subagents.as_mut(),
                outcome_watcher,
                events,
                control,
                approvals.as_mut(),
            )
            .await;
            if let Some(subagents) = &mut self.grok_subagents {
                subagents.end_turn();
            }
            result
        }
        .await;
        if result.as_ref().err().is_some_and(|error| {
            let error = error.to_ascii_lowercase();
            error == "acp session exited mid-turn"
                || error.contains("exited during handshake")
                || error.contains("exited while waiting for commands")
                || error.contains("broken pipe")
                || error.contains("unexpected eof")
                || error.contains("connection reset")
        }) {
            // Stdout and stderr are drained by separate tasks. Give a closing pipe a
            // bounded opportunity to deliver the last diagnostic.
            if let Some(mut drain) = self.stderr_tail.take() {
                if timeout(Duration::from_millis(100), &mut drain)
                    .await
                    .is_err()
                {
                    self.stderr_tail = Some(drain);
                }
            }
        }
        result.map_err(|err| {
            if matches!(
                err.as_str(),
                "cancelled"
                    | "closed"
                    | NEEDS_RECONNECT
                    | crate::external_agents::session::live::CANCELLED_SESSION_LOST
            ) || super::super::errors::command_rejection(&err, &self.agent_id).is_some()
            {
                err
            } else {
                fold_stderr(err, &self.live_stderr.lock())
            }
        })
    }

    fn sync_live_config(&mut self, response: &Value, applied_mode: Option<&str>) -> bool {
        let notified_options = self.model_catalog.live_config.contains_key("configOptions");
        let options_changed = apply_acp_live_config(
            &mut self.mode_state,
            &mut self.model_catalog,
            response,
            applied_mode,
        );
        if options_changed {
            (self.model_config_id, self.reasoning_config_id) = find_config_ids(&self.mode_state);
            (self.current_reasoning, self.reasoning_supports_default) =
                acp_reasoning_state(&self.mode_state);
            if let Some(model) = self.model_catalog.current_model.as_ref() {
                if notified_options && self.current_model.as_ref() != Some(model) {
                    self.default_reasoning = self.current_reasoning.clone();
                }
                self.current_model = Some(model.clone());
            }
        }
        self.current_mode = acp_current_mode(&self.mode_state).or_else(|| self.current_mode.take());
        options_changed
    }

    pub(crate) fn set_late_subagent_sink(&mut self, sink: LateSubagentSink) {
        if let Some(subagents) = &mut self.grok_subagents {
            subagents.late = Some(sink);
        }
    }

    pub async fn close(mut self) {
        if let Some(host) = &mut self.terminals {
            host.close_all_and_wait().await;
            let _ = flush_terminal_side_effects(&mut self.stdin, host).await;
        }
        let _ = self.stdin.shutdown().await;
        let _ = self.child.start_kill();
        let _ = self.child.wait().await;
        // Child is dead → its stderr hit EOF → the drain task finishes; join it so the task ends.
        if let Some(mut drain) = self.stderr_tail.take() {
            if timeout(Duration::from_secs(2), &mut drain).await.is_err() {
                drain.abort();
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum AcpPromptTail {
    None,
    KimiUsage,
    HermesWake,
    AntigravityWake,
    AntigravityWakeSteer,
}

impl AcpPromptTail {
    fn is_antigravity(self) -> bool {
        matches!(self, Self::AntigravityWake | Self::AntigravityWakeSteer)
    }

    fn supports_prompt_steer(self) -> bool {
        matches!(self, Self::AntigravityWakeSteer)
    }
}

const ANTIGRAVITY_WAKE_QUIET_LIMIT: Duration = Duration::from_secs(120);
const ANTIGRAVITY_WAKE_SETTLE: Duration = Duration::from_secs(3);
const HERMES_WAKE_SETTLE: Duration = Duration::from_secs(15);
const ANTIGRAVITY_COMMAND_HOLD_TIMEOUT: Duration = Duration::from_secs(30 * 60);
const ACP_CANCEL_DRAIN_TIMEOUT: Duration = Duration::from_millis(1_200);

async fn drain_cancelled_acp_prompt(
    reader: &mut Lines<impl tokio::io::AsyncBufRead + Unpin>,
    stdin: &mut (impl AsyncWrite + Unpin),
    mut terminals: Option<&mut AcpTerminalHost>,
    prompt_id: u64,
) -> Result<(), String> {
    let deadline = tokio::time::Instant::now() + ACP_CANCEL_DRAIN_TIMEOUT;
    loop {
        if let Some(host) = terminals.as_deref_mut() {
            if flush_terminal_side_effects(stdin, host).await.is_err() {
                return Err(
                    crate::external_agents::session::live::CANCELLED_SESSION_LOST.to_string(),
                );
            }
        }
        match tokio::time::timeout_at(deadline, acp_next_message(reader)).await {
            Ok(Ok(AcpNext::Frame(AcpFrame::Response { id, .. })))
                if id.as_u64() == Some(prompt_id) =>
            {
                return Err("cancelled".to_string());
            }
            Ok(Ok(AcpNext::Frame(AcpFrame::Request { id, method, params }))) => {
                if method.starts_with("terminal/") {
                    if method == "terminal/create" {
                        let _ = write_rpc_error(stdin, &id, -32000, "Prompt cancelled").await;
                    } else if let Some(host) = terminals.as_deref_mut() {
                        match host.handle(&method, &params, &id).await {
                            TerminalReply::Result(result) => {
                                let _ = write_rpc_result(stdin, &id, result).await;
                            }
                            TerminalReply::Pending => {}
                            TerminalReply::Error { code, message } => {
                                let _ = write_rpc_error(stdin, &id, code, &message).await;
                            }
                        }
                        let _ = flush_terminal_side_effects(stdin, host).await;
                    } else {
                        let _ = write_rpc_error(stdin, &id, -32601, "Method not found").await;
                    }
                } else {
                    let _ =
                        write_rpc_result(stdin, &id, host_request_cancelled_result(&method)).await;
                }
            }
            Ok(Ok(AcpNext::Frame(_) | AcpNext::Idle)) => {}
            Ok(Ok(AcpNext::Eof) | Err(_)) | Err(_) => {
                return Err(
                    crate::external_agents::session::live::CANCELLED_SESSION_LOST.to_string(),
                );
            }
        }
    }
}

#[derive(Default)]
struct AntigravityWake {
    hermes: bool,
    timers: HashMap<String, (tokio::time::Instant, Option<Duration>)>,
    commands: HashMap<String, tokio::time::Instant>,
    settle_at: Option<tokio::time::Instant>,
    pending_subagents: Vec<String>,
}

impl AntigravityWake {
    fn is_subagent_launch(update: &serde_json::Map<String, Value>) -> bool {
        if is_acp_child_update(update)
            || update
                .get("_meta")
                .and_then(|meta| meta.get("is_mcp_tool_call"))
                == Some(&Value::Bool(true))
            || !update
                .get("kind")
                .and_then(Value::as_str)
                .is_none_or(|kind| kind == "other")
        {
            return false;
        }
        let name = update
            .get("name")
            .or_else(|| update.get("toolName"))
            .and_then(Value::as_str)
            .map(str::trim);
        let title = update.get("title").and_then(Value::as_str).map(str::trim);
        let action = update
            .get("rawInput")
            .or_else(|| update.get("args"))
            .and_then(|input| input.get("action"))
            .and_then(Value::as_str);
        matches!(
            name,
            Some(tool)
                if tool.eq_ignore_ascii_case("invoke_subagent")
                    || tool.eq_ignore_ascii_case("start_subagent")
                    || (tool.eq_ignore_ascii_case("swarm") && action == Some("add"))
        ) || matches!(
            title,
            Some(
                "Run invoke_subagent"
                    | "Running invoke_subagent"
                    | "Run invoke_subagent?"
                    | "Run start_subagent"
                    | "Running start_subagent"
                    | "Run start_subagent?"
            )
        ) || (matches!(title, Some("Run swarm" | "Running swarm" | "Run swarm?"))
            && action == Some("add"))
    }

    fn remember_subagent(&mut self, id: &str) {
        if !self.pending_subagents.iter().any(|existing| existing == id) {
            self.pending_subagents.push(id.to_owned());
        }
    }

    fn forget_subagent(&mut self, id: &str) {
        self.pending_subagents.retain(|existing| existing != id);
    }

    fn filter_subagent_events(
        &mut self,
        update: &serde_json::Map<String, Value>,
        terminals: Option<&AcpTerminalHost>,
        buffer: &mut Vec<UnifiedAgentEvent>,
    ) {
        if !matches!(
            update.get("sessionUpdate").and_then(Value::as_str),
            Some("tool_call" | "tool_call_update")
        ) || !Self::is_subagent_launch(update)
        {
            return;
        }
        let Some(id) = acp_tool_call_id(update) else {
            return;
        };
        let status = acp_update_status(update);
        if status.as_deref().is_some_and(acp_is_terminal_failure) {
            self.forget_subagent(&id);
            return;
        }
        if status.as_deref().is_some_and(acp_is_terminal_success) {
            // Antigravity marks `invoke_subagent` completed as soon as the child session
            // spawns, with no output, then holds `session/prompt` open until all spawned
            // subagents finish. Hold the card in `Running` until the turn settles unless
            // a real output payload was already reported.
            if acp_result_content(update, terminals).is_none() {
                buffer.retain(|event| {
                    !matches!(
                        event,
                        UnifiedAgentEvent::ToolResult {
                            tool_use_id,
                            is_error: false,
                            ..
                        } if tool_use_id == &id
                    )
                });
                self.remember_subagent(&id);
            } else {
                self.forget_subagent(&id);
            }
            return;
        }
        self.remember_subagent(&id);
    }

    fn finish_subagents(self, outcome: &Result<(), String>) -> Vec<UnifiedAgentEvent> {
        self.pending_subagents
            .into_iter()
            .map(|id| match outcome {
                Ok(()) => UnifiedAgentEvent::ToolResult {
                    tool_use_id: id,
                    content: String::new(),
                    structured_content: None,
                    is_error: false,
                },
                Err(err)
                    if err == "cancelled"
                        || err == crate::external_agents::session::live::CANCELLED_SESSION_LOST =>
                {
                    UnifiedAgentEvent::SubagentProgress {
                        task_id: id,
                        status: "cancelled".to_string(),
                        preview: String::new(),
                        steps: Vec::new(),
                    }
                }
                // 会话中途退出不等于子代理失败：它可能仍在后台跑，所以保持上游语义
                // （发一条 is_error:false 的「Started」，卡片留在“运行中”）。
                Err(_) => UnifiedAgentEvent::ToolResult {
                    tool_use_id: id,
                    content: "Started".to_string(),
                    structured_content: None,
                    is_error: false,
                },
            })
            .collect()
    }

    fn is_outliving_command(update: &serde_json::Map<String, Value>) -> bool {
        if is_acp_child_update(update)
            || matches!(
                acp_tool_name(update).as_str(),
                "Run schedule" | "Running schedule"
            )
            || update.get("kind").and_then(Value::as_str) != Some("execute")
        {
            return false;
        }
        !Self::is_daemon_command(update)
    }

    fn is_daemon_command(update: &serde_json::Map<String, Value>) -> bool {
        update
            .get("rawInput")
            .is_some_and(|input| input["IsDaemon"] == true || input["is_daemon"] == true)
    }

    fn observe(&mut self, update: &serde_json::Map<String, Value>) {
        if is_acp_child_update(update) {
            return;
        }
        let now = tokio::time::Instant::now();
        let kind = update.get("sessionUpdate").and_then(Value::as_str);
        let mut cancelled_timer = false;
        if matches!(kind, Some("tool_call" | "tool_call_update")) {
            if let Some(id) = acp_tool_call_id(update) {
                let status = acp_update_status(update);
                let terminal_success = status.as_deref().is_some_and(acp_is_terminal_success);
                let failed = status.as_deref().is_some_and(acp_is_terminal_failure)
                    || (terminal_success
                        && (acp_has_nonzero_exit(update) || acp_result_interrupted(update, None)));
                if failed || terminal_success {
                    cancelled_timer = self.timers.remove(&id).is_some() && failed;
                    self.commands.remove(&id);
                } else if !self.hermes
                    && (self.timers.contains_key(&id)
                        || matches!(
                            acp_tool_name(update).as_str(),
                            "Run schedule" | "Running schedule"
                        ))
                    && matches!(status.as_deref(), Some("in_progress" | "running") | None)
                {
                    let (_, duration) = self.timers.entry(id).or_insert((now, None));
                    *duration = duration.or_else(|| {
                        update
                            .get("rawInput")?
                            .get("DurationSeconds")?
                            .as_u64()
                            .map(Duration::from_secs)
                    });
                } else if (self.commands.contains_key(&id) || Self::is_outliving_command(update))
                    && matches!(
                        status.as_deref(),
                        Some("pending" | "in_progress" | "running") | None
                    )
                {
                    if Self::is_daemon_command(update) {
                        self.commands.remove(&id);
                    } else {
                        self.commands.entry(id).or_insert(now);
                    }
                }
            }
        }
        if self.settle_at.is_some() {
            let quiet_limit = match kind {
                Some("tool_call_update") if cancelled_timer => ANTIGRAVITY_WAKE_SETTLE,
                Some(
                    "tool_call"
                    | "tool_call_update"
                    | "agent_message_chunk"
                    | "agent_thought_chunk"
                    | "usage_update",
                ) if self.hermes && self.timers.is_empty() && self.commands.is_empty() => {
                    HERMES_WAKE_SETTLE
                }
                Some("usage_update") if self.timers.is_empty() && self.commands.is_empty() => {
                    ANTIGRAVITY_WAKE_SETTLE
                }
                Some(
                    "agent_message_chunk"
                    | "agent_thought_chunk"
                    | "tool_call"
                    | "tool_call_update",
                ) => ANTIGRAVITY_WAKE_QUIET_LIMIT,
                _ => return,
            };
            self.settle_at = Some(now + quiet_limit);
        }
    }

    fn begin_tail(&mut self) -> bool {
        if self.timers.is_empty() && self.commands.is_empty() {
            return false;
        }
        self.settle_at = Some(tokio::time::Instant::now() + ANTIGRAVITY_WAKE_QUIET_LIMIT);
        true
    }

    fn clear_tail(&mut self) {
        self.settle_at = None;
    }

    fn settled(&self) -> Result<bool, String> {
        let Some(settle_at) = self.settle_at else {
            return Ok(false);
        };
        let now = tokio::time::Instant::now();
        if self.timers.values().any(|(started, duration)| {
            let wait = duration.unwrap_or(ANTIGRAVITY_WAKE_QUIET_LIMIT);
            started
                .checked_add(wait.saturating_add(ANTIGRAVITY_WAKE_QUIET_LIMIT))
                .unwrap_or(*started + ANTIGRAVITY_WAKE_QUIET_LIMIT)
                <= now
        }) {
            return Err("Antigravity did not report completion of its scheduled wake".to_string());
        }
        if self.timers.is_empty() && !self.commands.is_empty() {
            let all_commands_timed_out = self.commands.values().all(|started| {
                started
                    .checked_add(ANTIGRAVITY_COMMAND_HOLD_TIMEOUT)
                    .unwrap_or(*started + ANTIGRAVITY_COMMAND_HOLD_TIMEOUT)
                    <= now
            });
            if all_commands_timed_out && now >= settle_at {
                return Ok(true);
            }
            return Ok(false);
        }
        Ok(self.timers.is_empty() && self.commands.is_empty() && now >= settle_at)
    }
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
async fn acp_read_prompt(
    reader: &mut Lines<impl tokio::io::AsyncBufRead + Unpin>,
    stdin: &mut (impl AsyncWrite + Unpin),
    terminals: Option<&mut AcpTerminalHost>,
    prompt_id: u64,
    session_id: &str,
    prompt_tail: AcpPromptTail,
    permission_fallback: Option<PermissionFallback>,
    kivio_tools: &ManagedAcpTools,
    model_catalog: &mut AcpModelCatalog,
    grok_subagents: Option<&mut GrokSubagents>,
    events: &mpsc::Sender<UnifiedAgentEvent>,
    control: &mut mpsc::Receiver<SessionCommand>,
    approvals: Option<&mut ApprovalBridge>,
) -> Result<(), String> {
    let mut next_id = prompt_id.saturating_add(1);
    acp_read_prompt_with_steer(
        reader,
        stdin,
        terminals,
        prompt_id,
        &mut next_id,
        session_id,
        prompt_tail,
        permission_fallback,
        kivio_tools,
        model_catalog,
        grok_subagents,
        None,
        events,
        control,
        approvals,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn acp_read_prompt_with_steer(
    reader: &mut Lines<impl tokio::io::AsyncBufRead + Unpin>,
    stdin: &mut (impl AsyncWrite + Unpin),
    mut terminals: Option<&mut AcpTerminalHost>,
    prompt_id: u64,
    next_id: &mut u64,
    session_id: &str,
    prompt_tail: AcpPromptTail,
    permission_fallback: Option<PermissionFallback>,
    kivio_tools: &ManagedAcpTools,
    model_catalog: &mut AcpModelCatalog,
    mut grok_subagents: Option<&mut GrokSubagents>,
    outcome_watcher: Option<AntigravityOutcomeWatcher>,
    events: &mpsc::Sender<UnifiedAgentEvent>,
    control: &mut mpsc::Receiver<SessionCommand>,
    mut approvals: Option<&mut ApprovalBridge>,
) -> Result<(), String> {
    let antigravity = prompt_tail.is_antigravity();
    let mut update_state = AcpUpdateState {
        antigravity_text: antigravity.then(AntigravityReplyText::default),
        ..Default::default()
    };
    let mut managed_calls = HashSet::new();
    let mut hermes_questions = matches!(permission_fallback, Some(PermissionFallback::Hermes))
        .then(hermes_questions::PendingClarifications::default);
    let mut usage_deadline = None;
    let mut scheduled_wake =
        (antigravity || prompt_tail == AcpPromptTail::HermesWake).then(|| AntigravityWake {
            hermes: prompt_tail == AcpPromptTail::HermesWake,
            ..Default::default()
        });
    let restart_on_cancel = model_catalog.grok || grok_subagents.is_some();
    let mut active_prompt_id = prompt_id;
    let mut active_prompt_settled = false;
    let mut retired_prompt_ids: HashSet<u64> = HashSet::new();
    let outcome: Result<(), String> = async {
        loop {
            match control.try_recv() {
                Ok(SessionCommand::Cancel) => {
                    let _ = write_session_cancel(stdin, session_id).await;
                    if !restart_on_cancel
                        && usage_deadline.is_none()
                        && scheduled_wake
                            .as_ref()
                            .is_none_or(|wake| wake.settle_at.is_none())
                    {
                        return drain_cancelled_acp_prompt(
                            reader,
                            stdin,
                            terminals.as_deref_mut(),
                            active_prompt_id,
                        )
                        .await;
                    }
                    return Err(
                        // 尾段（用量遥测 / Antigravity 唤醒结算）取消时已经没有待消费的 prompt 响应可
                        // 排空：若保留会话，迟到的 `session/update` 会被下一轮当成正文增量。
                        // 按「会话已失联」丢弃，保持“保留会话 ⇒ 流位置在轮次边界”这一不变式。
                        crate::external_agents::session::live::CANCELLED_SESSION_LOST.to_string(),
                    );
                }
                Ok(SessionCommand::Close) => return Err("closed".to_string()),
                Ok(SessionCommand::Steer {
                    id,
                    text,
                    images,
                    kind,
                    accepted,
                }) => {
                    let is_steer = matches!(
                        kind,
                        crate::external_agents::session::live::MessageInjectionKind::Steer
                    );
                    if is_steer && prompt_tail.supports_prompt_steer() && usage_deadline.is_none() {
                        let steer_id = *next_id;
                        *next_id = next_id.saturating_add(1);
                        let params = json!({
                            "sessionId": session_id,
                            "prompt": acp_prompt_blocks(&text, &images),
                        });
                        if write_rpc(stdin, steer_id, "session/prompt", params)
                            .await
                            .is_ok()
                        {
                            if !active_prompt_settled {
                                retired_prompt_ids.insert(active_prompt_id);
                            }
                            active_prompt_id = steer_id;
                            active_prompt_settled = false;
                            if let Some(wake) = &mut scheduled_wake {
                                wake.clear_tail();
                            }
                            if let Some(event) = update_state.finish_reply_text() {
                                let _ = events.send(event).await;
                            }
                            update_state.text.on_boundary();
                            update_state.thought.on_boundary();
                            let display_text = if text.trim().is_empty() && !images.is_empty() {
                                format!("[图片 ×{}]", images.len())
                            } else {
                                text
                            };
                            let _ = events
                                .send(UnifiedAgentEvent::UserSteer {
                                    id,
                                    text: display_text,
                                })
                                .await;
                            let _ = accepted.send(true);
                        } else {
                            let _ = accepted.send(false);
                        }
                    } else {
                        let _ = accepted.send(false);
                    }
                }
                Ok(SessionCommand::RunTurn { done, .. }) => {
                    let _ = done.send(Err("session busy".to_string()));
                }
                Ok(
                    SessionCommand::StopTask { .. } | SessionCommand::StageCodexTurnOptions { .. },
                )
                | Err(mpsc::error::TryRecvError::Empty) => {}
                Err(mpsc::error::TryRecvError::Disconnected) => {
                    return Err("control channel closed".to_string());
                }
            }
            if let Some(host) = terminals.as_deref_mut() {
                flush_terminal_side_effects(stdin, host).await?;
            }
            if let Some(wake) = &scheduled_wake {
                if wake.settled()? {
                    return Ok(());
                }
            }
            let next = if let Some(deadline) = usage_deadline {
                // The prompt already succeeded. Missing optional telemetry must not fail it.
                match tokio::time::timeout_at(deadline, acp_next_message(reader)).await {
                    Ok(Ok(AcpNext::Eof) | Err(_)) | Err(_) => return Ok(()),
                    Ok(Ok(frame)) => frame,
                }
            } else {
                acp_next_message(reader).await?
            };
            match next {
                AcpNext::Frame(AcpFrame::Request {
                    id,
                    method,
                    mut params,
                }) => {
                    if method == "session/request_permission"
                        && params["sessionId"].as_str() == Some(session_id)
                        && kivio_tools.allows(&params["toolCall"], &managed_calls)
                    {
                        let mut result = acp_permission_result(&params, true, false);
                        if result["outcome"]["outcome"] != "selected" {
                            result = acp_permission_result(&params, true, true);
                        }
                        if result["outcome"]["outcome"] == "selected" {
                            write_rpc_result(stdin, &id, result).await?;
                            continue;
                        }
                    }
                    if method == "elicitation/create"
                        && params["sessionId"].as_str() == Some(session_id)
                        && super::is_mcp_tool_approval_form(&id, &params)
                        && crate::app_mcp::is_granted_kivio_mcp_approval_params(
                            &params,
                            &kivio_tools.names,
                        )
                    {
                        write_rpc_result(stdin, &id, json!({ "action": "accept", "content": {} }))
                            .await?;
                        continue;
                    }
                    if method == "elicitation/create"
                        && params["sessionId"].as_str() == Some(session_id)
                    {
                        if let Some(pending) = &mut hermes_questions {
                            pending.bind(&mut params);
                        }
                    }
                    let question = if let Some(fallback) =
                        permission_fallback.filter(|_| method == "session/request_permission")
                    {
                        if params["sessionId"].as_str() != Some(session_id) {
                            write_rpc_result(stdin, &id, cursor_cancelled_result()).await?;
                            continue;
                        }
                        match fallback.question_form(&params) {
                            Ok(Some(form)) => Some(form),
                            Ok(None)
                                if fallback.auto_allow_ordinary()
                                    && acp_permission_security_warning(&params).is_none() =>
                            {
                                handle_agent_to_client_request(
                                    stdin,
                                    terminals.as_deref_mut(),
                                    &id,
                                    &method,
                                    &params,
                                )
                                .await?;
                                continue;
                            }
                            Ok(None) => None,
                            Err(()) => {
                                write_rpc_result(stdin, &id, cursor_cancelled_result()).await?;
                                continue;
                            }
                        }
                    } else {
                        None
                    };
                    if question.is_some()
                        || method.starts_with("cursor/")
                        || (approvals.is_some() && cursor_extension_is_blocking(&method))
                    {
                        if let Err(err) = handle_cursor_extension(
                            stdin,
                            &id,
                            &method,
                            &params,
                            events,
                            control,
                            approvals.as_deref_mut(),
                            session_id,
                            question,
                        )
                        .await
                        {
                            if err == "cancelled" && restart_on_cancel {
                                return Err(
                                    crate::external_agents::session::live::CANCELLED_SESSION_LOST
                                        .to_owned(),
                                );
                            }
                            if err == "cancelled"
                                && usage_deadline.is_none()
                                && scheduled_wake
                                    .as_ref()
                                    .is_none_or(|wake| wake.settle_at.is_none())
                            {
                                return drain_cancelled_acp_prompt(
                                    reader,
                                    stdin,
                                    terminals.as_deref_mut(),
                                    active_prompt_id,
                                )
                                .await;
                            }
                            return Err(err);
                        }
                    } else {
                        handle_agent_to_client_request(
                            stdin,
                            terminals.as_deref_mut(),
                            &id,
                            &method,
                            &params,
                        )
                        .await?;
                    }
                }
                AcpNext::Frame(AcpFrame::Notification { method, params }) => {
                    if let Some(notice) = AcpModelNotice::parse(&method, &params) {
                        notice.apply(model_catalog, Some(session_id));
                    }
                    if let Some(subagents) = grok_subagents.as_deref_mut() {
                        let mut buffer = Vec::new();
                        let consumed = subagents.apply(
                            &method,
                            &params,
                            session_id,
                            Some(&mut |event| buffer.push(event)),
                        );
                        if buffer
                            .iter()
                            .any(|event| matches!(event, UnifiedAgentEvent::ToolUse { .. }))
                        {
                            update_state.text.on_boundary();
                            update_state.thought.on_boundary();
                        }
                        for event in buffer {
                            let _ = events.send(event).await;
                        }
                        if consumed {
                            continue;
                        }
                    }
                    match method.as_str() {
                        "session/update" => {
                            if let Some(update) = acp_session_update(&params, session_id) {
                                if usage_deadline.is_some()
                                    && !matches!(
                                        update.get("sessionUpdate").and_then(Value::as_str),
                                        Some("usage_update" | "session_info_update")
                                    )
                                {
                                    continue;
                                }
                                if let Some(wake) = &mut scheduled_wake {
                                    wake.observe(update);
                                }
                                if !kivio_tools.names.is_empty() {
                                    remember_managed_call(update, kivio_tools, &mut managed_calls);
                                }
                                let mut buffer = Vec::new();
                                acp_apply_session_update_ex(
                                    update,
                                    &mut update_state,
                                    terminals.as_deref(),
                                    &mut |event| buffer.push(event),
                                );
                                if let Some(wake) = &mut scheduled_wake {
                                    if antigravity {
                                        wake.filter_subagent_events(
                                            update,
                                            terminals.as_deref(),
                                            &mut buffer,
                                        );
                                    }
                                }
                                for mut event in buffer {
                                    if let Some(pending) = &mut hermes_questions {
                                        pending.observe(&event);
                                    }
                                    if let UnifiedAgentEvent::Usage { usage } = &mut event {
                                        if antigravity && !retired_prompt_ids.is_empty() {
                                            update_state.text.on_boundary();
                                        }
                                        usage.context_window_tokens = update_state
                                            .context_window
                                            .or_else(|| model_catalog.window(None));
                                    }
                                    let _ = events.send(event).await;
                                }
                                if usage_deadline.is_some() && update_state.context_tokens.is_some()
                                {
                                    return Ok(());
                                }
                            }
                        }
                        "_x.ai/session_notification"
                        | "x.ai/session_notification"
                        | "_x.ai/session/update" => {
                            if let Some(update) = acp_session_update(&params, session_id) {
                                if let Some(text) = acp_retry_state_note(update) {
                                    let _ =
                                        events.send(UnifiedAgentEvent::StatusNote { text }).await;
                                }
                            }
                        }
                        method if method.starts_with("cursor/") => {
                            for event in cursor_extension_events(method, &params) {
                                let _ = events.send(event).await;
                            }
                        }
                        _ => {}
                    }
                }
                AcpNext::Frame(AcpFrame::Response { id, result })
                    if id
                        .as_u64()
                        .is_some_and(|resp_id| retired_prompt_ids.remove(&resp_id)) =>
                {
                    let _ = result;
                }
                AcpNext::Frame(AcpFrame::Response { id, result })
                    if id.as_u64() == Some(active_prompt_id) =>
                {
                    let result = result?;
                    let stop_reason = result.get("stopReason").and_then(Value::as_str);
                    let outcome = match stop_reason {
                        Some("cancelled") => Err("cancelled".to_string()),
                        Some("end_turn" | "max_tokens" | "max_turn_requests") => Ok(()),
                        Some("refusal") if update_state.text.current.trim().is_empty() => {
                            Err(format!(
                                "{}模型拒绝了本次请求",
                                super::super::errors::ACP_CONTENT_REFUSED_PREFIX
                            ))
                        }
                        Some("refusal") => Ok(()),
                        _ => {
                            return Err(
                                "ACP protocol error: invalid session/prompt stopReason".to_string()
                            )
                        }
                    };
                    let warning = match stop_reason {
                        Some("max_tokens") => Some("CLI 已达到本轮输出长度上限，回复可能不完整。"),
                        Some("max_turn_requests") => {
                            Some("CLI 已达到本轮请求次数上限，任务可能未完成。")
                        }
                        Some("refusal") => Some("模型拒绝了本次请求。"),
                        _ => None,
                    };
                    if let Some(text) = warning {
                        let _ = events
                            .send(UnifiedAgentEvent::StatusNote {
                                text: text.to_string(),
                            })
                            .await;
                    }
                    if let Some(mut usage) =
                        usage_from_prompt_result(&result, update_state.context_tokens)
                    {
                        // Grok identifies the model that produced this context sample in the prompt receipt.
                        if usage.context_tokens.is_some() {
                            let model = result.pointer("/_meta/modelId").and_then(Value::as_str);
                            usage.context_window_tokens = update_state
                                .context_window
                                .or_else(|| model_catalog.window(model));
                        }
                        let _ = events.send(UnifiedAgentEvent::Usage { usage }).await;
                    }
                    // Kimi computes usage asynchronously after sending PromptResponse.
                    if prompt_tail == AcpPromptTail::KimiUsage
                        && outcome.is_ok()
                        && usage_deadline.is_none()
                    {
                        update_state.context_tokens = None;
                        usage_deadline =
                            Some(tokio::time::Instant::now() + Duration::from_millis(500));
                        continue;
                    }
                    if stop_reason == Some("end_turn")
                        && scheduled_wake
                            .as_mut()
                            .is_some_and(AntigravityWake::begin_tail)
                    {
                        active_prompt_settled = true;
                        continue;
                    }
                    return outcome;
                }
                AcpNext::Frame(AcpFrame::Response { .. }) | AcpNext::Idle => {}
                AcpNext::Eof
                    if active_prompt_settled
                        && prompt_tail == AcpPromptTail::HermesWake
                        && scheduled_wake
                            .as_ref()
                            .is_some_and(|wake| wake.commands.is_empty()) =>
                {
                    return Ok(())
                }
                AcpNext::Eof => return Err("ACP session exited mid-turn".to_string()),
            }
        }
    }
    .await;
    if let Some(event) = update_state.finish_reply_text() {
        let _ = events.send(event).await;
    }
    let outcome = if outcome.is_ok() {
        if let Some(err) = outcome_watcher
            .as_ref()
            .and_then(AntigravityOutcomeWatcher::diagnose_terminal_error)
        {
            Err(err)
        } else {
            outcome
        }
    } else {
        outcome
    };
    if let Some(wake) = scheduled_wake.filter(|_| antigravity) {
        for event in wake.finish_subagents(&outcome) {
            let _ = events.send(event).await;
        }
    }
    outcome
}

enum AcpHandshakeReply {
    Response(Result<Value, String>),
    TimedOut,
}

impl AcpHandshakeReply {
    fn into_result(self) -> Result<Value, String> {
        match self {
            Self::Response(result) => result,
            Self::TimedOut => Err("ACP handshake timeout".to_string()),
        }
    }
}

fn validate_initialize_result(result: &Value) -> Result<(), String> {
    if result.get("protocolVersion").and_then(Value::as_i64) != Some(ACP_PROTOCOL_VERSION) {
        return Err("ACP protocol error: unsupported or missing protocolVersion".to_string());
    }
    Ok(())
}

async fn acp_read_until_id(
    reader: &mut Lines<impl tokio::io::AsyncBufRead + Unpin>,
    stdin: &mut (impl AsyncWrite + Unpin),
    mut terminals: Option<&mut AcpTerminalHost>,
    models: Option<AcpModelHandshake<'_>>,
    target_id: u64,
    overall: Duration,
) -> Result<AcpHandshakeReply, String> {
    // The id for session/new is known only once the reply arrives.
    let mut model_frames: Vec<(String, Value)> = Vec::new();
    let start = std::time::Instant::now();
    loop {
        if start.elapsed() > overall {
            return Ok(AcpHandshakeReply::TimedOut);
        }
        if let Some(terminals) = terminals.as_deref_mut() {
            flush_terminal_side_effects(stdin, terminals).await?;
        }
        match acp_next_message(reader).await? {
            AcpNext::Frame(AcpFrame::Request { id, method, params }) => {
                handle_agent_to_client_request(
                    stdin,
                    terminals.as_deref_mut(),
                    &id,
                    &method,
                    &params,
                )
                .await?;
            }
            AcpNext::Frame(AcpFrame::Notification { method, params }) if models.is_some() => {
                if AcpModelNotice::parse(&method, &params).is_some() {
                    model_frames.push((method, params));
                }
            }
            AcpNext::Frame(AcpFrame::Response { id, result }) if id.as_u64() == Some(target_id) => {
                if let (Some(models), Ok(reply)) = (models, &result) {
                    let session_id = models
                        .session_id
                        .or_else(|| reply.get("sessionId").and_then(Value::as_str));
                    if let Some(requested) = models.requested_model {
                        models.catalog.current_model = Some(requested.to_string());
                    }
                    for (method, params) in &model_frames {
                        if let Some(notice) = AcpModelNotice::parse(method, params) {
                            notice.apply(models.catalog, session_id);
                        }
                    }
                    if let Some(reply) = reply.as_object() {
                        if let Some(commands) = parse_available_commands(reply, models.catalog.grok)
                        {
                            models.catalog.slash_commands.replace(commands);
                        }
                        models.catalog.merge(reply);
                    }
                }
                return Ok(AcpHandshakeReply::Response(result));
            }
            AcpNext::Eof => return Err("ACP agent exited during handshake".to_string()),
            _ => {}
        }
    }
}

/// The session can publish its command catalog just after `session/new` or `session/load`.
async fn acp_wait_for_advertised_compact(
    reader: &mut Lines<impl tokio::io::AsyncBufRead + Unpin>,
    stdin: &mut (impl AsyncWrite + Unpin),
    mut terminals: Option<&mut AcpTerminalHost>,
    catalog: &mut AcpModelCatalog,
    session_id: &str,
    cancelled: Option<&tokio_util::sync::CancellationToken>,
) -> Result<String, String> {
    use crate::external_agents::errors::ACP_COMPACT_NOT_ADVERTISED;

    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    loop {
        if cancelled.is_some_and(|token| token.is_cancelled()) {
            return Err("cancelled".into());
        }
        if let Some(commands) = catalog.slash_commands.snapshot() {
            return commands
                .into_iter()
                .find(|command| command.slash.eq_ignore_ascii_case("/compact"))
                .map(|command| command.slash)
                .ok_or_else(|| ACP_COMPACT_NOT_ADVERTISED.into());
        }
        if tokio::time::Instant::now() >= deadline {
            return Err(ACP_COMPACT_NOT_ADVERTISED.into());
        }
        if let Some(terminals) = terminals.as_deref_mut() {
            flush_terminal_side_effects(stdin, terminals).await?;
        }
        match tokio::time::timeout_at(deadline, acp_next_message(reader)).await {
            Ok(Ok(AcpNext::Frame(AcpFrame::Notification { method, params }))) => {
                if let Some(notice) = AcpModelNotice::parse(&method, &params) {
                    notice.apply(catalog, Some(session_id));
                }
            }
            Ok(Ok(AcpNext::Frame(AcpFrame::Request { id, method, params }))) => {
                handle_agent_to_client_request(
                    stdin,
                    terminals.as_deref_mut(),
                    &id,
                    &method,
                    &params,
                )
                .await?;
            }
            Ok(Ok(AcpNext::Eof)) => {
                return Err("ACP agent exited while waiting for commands".into())
            }
            Ok(Err(error)) => return Err(error),
            Err(_) => return Err(ACP_COMPACT_NOT_ADVERTISED.into()),
            _ => {}
        }
    }
}

async fn acp_session_is_listed(
    reader: &mut Lines<impl tokio::io::AsyncBufRead + Unpin>,
    stdin: &mut (impl AsyncWrite + Unpin),
    session_id: &str,
    next_id: &mut u64,
) -> Result<bool, String> {
    let mut seen_cursors = HashSet::new();
    let mut params = json!({});
    let started = std::time::Instant::now();
    loop {
        let id = *next_id;
        *next_id += 1;
        write_rpc(stdin, id, "session/list", params.clone()).await?;
        let remaining = ACP_SESSION_NEW_TIMEOUT.saturating_sub(started.elapsed());
        let page = acp_read_until_id(reader, stdin, None, None, id, remaining)
            .await?
            .into_result()?;
        let sessions = page["sessions"]
            .as_array()
            .ok_or("Invalid ACP session/list result")?;
        for item in sessions {
            let listed = item["sessionId"]
                .as_str()
                .filter(|s| !s.is_empty())
                .ok_or("Invalid sessionId in ACP session/list")?;
            if listed == session_id {
                return Ok(true);
            }
        }
        if page["nextCursor"].is_null() {
            return Ok(false);
        }
        let cursor = page["nextCursor"]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or("Invalid cursor in ACP session/list")?;
        if !seen_cursors.insert(cursor.to_string()) {
            return Err("Repeated cursor in ACP session/list".into());
        }
        params["cursor"] = json!(cursor);
    }
}

enum AcpNext {
    Frame(AcpFrame),
    Idle,
    Eof,
}

async fn acp_next_message(
    reader: &mut Lines<impl tokio::io::AsyncBufRead + Unpin>,
) -> Result<AcpNext, String> {
    match timeout(Duration::from_millis(200), reader.next_line()).await {
        Ok(Ok(Some(line))) if line.trim().is_empty() => Ok(AcpNext::Idle),
        Ok(Ok(Some(line))) => decode_acp_frame(&line).map(AcpNext::Frame),
        Ok(Ok(None)) => Ok(AcpNext::Eof),
        Ok(Err(e)) => Err(e.to_string()),
        Err(_) => Ok(AcpNext::Idle),
    }
}

async fn flush_terminal_side_effects(
    stdin: &mut (impl AsyncWrite + Unpin),
    terminals: &mut AcpTerminalHost,
) -> Result<(), String> {
    while let Ok((id, exit)) = terminals.exit_rx().try_recv() {
        for (rpc_id, result) in terminals.on_exit(id, exit) {
            write_rpc_result(stdin, &rpc_id, result).await?;
        }
    }
    for (rpc_id, result) in terminals.take_completed_waits() {
        write_rpc_result(stdin, &rpc_id, result).await?;
    }
    for (rpc_id, code, message) in terminals.take_aborted_waits() {
        write_rpc_error(stdin, &rpc_id, code, &message).await?;
    }
    Ok(())
}

fn jsonrpc_id_key(id: &Value) -> String {
    match id {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        other => other.to_string(),
    }
}

fn acp_json_str<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn cursor_extension_is_blocking(method: &str) -> bool {
    method == "cursor/ask_question"
        || method == "cursor/create_plan"
        || method == "session/request_permission"
        || method == "elicitation/create"
}

fn cursor_cancelled_result() -> Value {
    json!({ "outcome": { "outcome": "cancelled" } })
}

fn host_request_declined_result(method: &str) -> Value {
    if method == "elicitation/create" {
        json!({ "action": "decline" })
    } else {
        cursor_cancelled_result()
    }
}

fn host_request_cancelled_result(method: &str) -> Value {
    if method == "elicitation/create" {
        json!({ "action": "cancel" })
    } else {
        cursor_cancelled_result()
    }
}

/// 未知的带 `id` 请求：回 cancelled 结果而不是 `-32601`。
/// 部分 CLI 把 Method not found 当协议失败，这一轮会挂死。
fn unknown_blocking_rpc_result() -> Value {
    cursor_cancelled_result()
}

fn cursor_handshake_result(method: &str, params: &Value) -> Value {
    if cursor_extension_is_blocking(method) {
        cursor_cancelled_result()
    } else {
        cursor_notification_ack(method, params)
    }
}

fn cursor_notification_ack(method: &str, params: &Value) -> Value {
    match method {
        "cursor/update_todos" => json!({
            "outcome": {
                "outcome": "accepted",
                "todos": params.get("todos").cloned().unwrap_or_else(|| json!([])),
            }
        }),
        "cursor/task" => json!({
            "outcome": {
                "outcome": "completed",
                "agentId": params.get("agentId").cloned(),
                "durationMs": params.get("durationMs").cloned(),
            }
        }),
        "cursor/generate_image" => match acp_json_str(params, "filePath") {
            Some(path) => json!({
                "outcome": { "outcome": "generated", "filePath": path }
            }),
            None => cursor_cancelled_result(),
        },
        _ => cursor_cancelled_result(),
    }
}

fn map_cursor_todos(raw: Option<&Value>) -> Vec<Value> {
    raw.and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| {
                    let content = acp_json_str(item, "content")?;
                    let id = acp_json_str(item, "id").unwrap_or(content);
                    let status = match item.get("status").and_then(Value::as_str) {
                        Some("in_progress") => "in_progress",
                        Some("completed") | Some("cancelled") => "completed",
                        _ => "pending",
                    };
                    Some(json!({ "id": id, "content": content, "status": status }))
                })
                .collect()
        })
        .unwrap_or_default()
}

fn cursor_extension_events(method: &str, params: &Value) -> Vec<UnifiedAgentEvent> {
    match method {
        "cursor/update_todos" => {
            let todos = map_cursor_todos(params.get("todos"));
            if todos.is_empty() {
                Vec::new()
            } else {
                vec![UnifiedAgentEvent::TodoWrite {
                    todos: json!({ "todos": todos }),
                }]
            }
        }
        "cursor/task" => {
            let task_id = acp_json_str(params, "agentId")
                .or_else(|| acp_json_str(params, "toolCallId"))
                .unwrap_or("cursor-task")
                .to_string();
            let preview = acp_json_str(params, "description")
                .or_else(|| acp_json_str(params, "prompt"))
                .unwrap_or("")
                .to_string();
            vec![UnifiedAgentEvent::SubagentProgress {
                task_id,
                status: "completed".to_string(),
                preview,
                steps: Vec::new(),
            }]
        }
        "cursor/generate_image" => {
            let id = acp_json_str(params, "toolCallId")
                .unwrap_or("cursor-image")
                .to_string();
            let path = acp_json_str(params, "filePath").unwrap_or("");
            let mut events = vec![UnifiedAgentEvent::ToolUse {
                id: id.clone(),
                name: "image_generation".to_string(),
                input: params.clone(),
            }];
            if !path.is_empty() {
                events.push(UnifiedAgentEvent::ToolResult {
                    tool_use_id: id,
                    content: path.to_string(),
                    structured_content: None,
                    is_error: false,
                });
            }
            events
        }
        _ => Vec::new(),
    }
}

fn cursor_decision_result(method: &str, decision: &ApprovalDecision) -> Value {
    if method == "elicitation/create" {
        return if decision.approved {
            decision
                .updated_input
                .clone()
                .filter(Value::is_object)
                .unwrap_or_else(|| host_request_declined_result(method))
        } else {
            host_request_declined_result(method)
        };
    }
    if method == "cursor/create_plan" {
        return if decision.approved {
            json!({ "outcome": { "outcome": "accepted" } })
        } else {
            json!({ "outcome": { "outcome": "rejected" } })
        };
    }
    if decision.approved {
        decision
            .updated_input
            .clone()
            .filter(Value::is_object)
            .unwrap_or_else(cursor_cancelled_result)
    } else {
        json!({ "outcome": { "outcome": "skipped" } })
    }
}

/// 用户批准 → ACP 选项。「允许」→ `allow_once`；「总是允许」→ `allow_always`（T3
/// `acceptForSession` → `allow_always` 同款），CLI 没给 always 时退回 once。绝不把一次
/// 「允许」升级成持久授权：没有 once 选项就取消。
fn acp_permission_result(params: &Value, approved: bool, always: bool) -> Value {
    let options = params.get("options").and_then(Value::as_array);
    let pick = |kind: &str| {
        options?
            .iter()
            .find(|option| option.get("kind").and_then(Value::as_str) == Some(kind))?
            .get("optionId")
            .and_then(Value::as_str)
    };
    let option = match (approved, always) {
        (false, _) => pick("reject_once"),
        (true, true) => pick("allow_always").or_else(|| pick("allow_once")),
        (true, false) => pick("allow_once"),
    };
    match option {
        Some(id) => json!({ "outcome": { "outcome": "selected", "optionId": id } }),
        None => cursor_cancelled_result(),
    }
}

fn antigravity_title_kind_allows_mcp(kind: Option<&str>) -> bool {
    match kind.map(str::trim).filter(|k| !k.is_empty()) {
        None => true,
        Some(k) => k.eq_ignore_ascii_case("other") || k.eq_ignore_ascii_case("mcp"),
    }
}

fn managed_tool_name(name: &str, tools: &HashSet<String>) -> bool {
    crate::app_mcp::kivio_server_tool_name(name).is_some_and(|tool| tools.contains(tool))
}

fn managed_gemini_call_id(id: &str, tools: &HashSet<String>) -> bool {
    let Some((left, right)) = id.split_once("__") else {
        return false;
    };
    if !managed_tool_name(left, tools) {
        return false;
    }
    let Some(rest) = right.strip_prefix(left).and_then(|s| s.strip_prefix('_')) else {
        return false;
    };
    let Some((ts, idx)) = rest.rsplit_once('_') else {
        return false;
    };
    !ts.is_empty()
        && !idx.is_empty()
        && ts.bytes().all(|b| b.is_ascii_digit())
        && idx.bytes().all(|b| b.is_ascii_digit())
}

fn remember_managed_call(
    update: &serde_json::Map<String, Value>,
    kivio_tools: &ManagedAcpTools,
    calls: &mut HashSet<String>,
) {
    let tools = &kivio_tools.names;
    let event = update.get("sessionUpdate").and_then(Value::as_str);
    if !matches!(event, Some("tool_call" | "tool_call_update")) {
        return;
    }
    let Some(id) = acp_tool_call_id(update) else {
        return;
    };
    let status = acp_update_status(update).unwrap_or_default();
    if acp_is_terminal_success(&status) || acp_is_terminal_failure(&status) {
        calls.remove(&id);
    } else if let Some(name) = update
        .get("toolName")
        .or_else(|| update.get("name"))
        .and_then(Value::as_str)
    {
        if managed_tool_name(name, tools) {
            calls.insert(id);
        } else {
            calls.remove(&id);
        }
    } else if (kivio_tools.antigravity
        && antigravity_title_kind_allows_mcp(update.get("kind").and_then(Value::as_str))
        && update
            .get("title")
            .and_then(Value::as_str)
            .is_some_and(|title| managed_tool_name(title, tools)))
        || managed_gemini_call_id(&id, tools)
    {
        calls.insert(id);
    } else if event == Some("tool_call") {
        calls.remove(&id);
    }
}

#[derive(Default)]
struct ManagedAcpTools {
    names: HashSet<String>,
    grok: bool,
    antigravity: bool,
}

impl ManagedAcpTools {
    fn allows(&self, tool: &Value, calls: &HashSet<String>) -> bool {
        if self.names.is_empty() {
            return false;
        }
        // Grok wraps every MCP call in its own use_tool. The native envelope identifies
        // the wrapper and carries the fully qualified inner tool in rawInput.
        if self.grok {
            let native = &tool["_meta"]["x.ai/tool"];
            if !native.is_null() {
                return native["namespace"] == "grok_build"
                    && native["name"] == "use_tool"
                    && tool["rawInput"]["variant"] == "UseTool"
                    && tool["rawInput"]["tool_name"]
                        .as_str()
                        .is_some_and(|name| managed_tool_name(name, &self.names));
            }
        }
        if self.antigravity
            && antigravity_title_kind_allows_mcp(tool.get("kind").and_then(Value::as_str))
            && tool.get("toolName").or_else(|| tool.get("name")).is_none()
            && tool
                .get("title")
                .and_then(Value::as_str)
                .is_some_and(|title| managed_tool_name(title, &self.names))
        {
            return true;
        }
        is_managed_permission(tool, &self.names, calls)
    }
}

fn is_managed_permission(tool: &Value, tools: &HashSet<String>, calls: &HashSet<String>) -> bool {
    if tools.is_empty() {
        return false;
    }
    if let Some(name) = tool
        .get("toolName")
        .or_else(|| tool.get("name"))
        .and_then(Value::as_str)
    {
        return managed_tool_name(name, tools);
    }
    if tool["toolCallId"]
        .as_str()
        .is_some_and(|id| calls.contains(id) || managed_gemini_call_id(id, tools))
    {
        return true;
    }
    false
}

#[derive(Clone, Copy)]
enum PermissionFallback {
    Gemini,
    Kimi,
    Hermes,
    Antigravity,
}

impl PermissionFallback {
    fn for_agent(id: &str) -> Option<Self> {
        match id {
            "gemini" => Some(Self::Gemini),
            "kimi" => Some(Self::Kimi),
            "hermes" => Some(Self::Hermes),
            "antigravity" => Some(Self::Antigravity),
            _ => None,
        }
    }

    fn auto_allow_ordinary(self) -> bool {
        matches!(self, Self::Gemini | Self::Kimi | Self::Hermes)
    }

    fn marks_question(self, tool: &Value) -> bool {
        match self {
            Self::Gemini => false,
            Self::Kimi => tool["title"] == "AskUserQuestion",
            Self::Hermes => tool["toolCallId"]
                .as_str()
                .is_some_and(|s| s.starts_with("clarify-")),
            Self::Antigravity => tool["toolCallId"]
                .as_str()
                .is_some_and(|s| s.starts_with("interaction_")),
        }
    }

    /// Some ACP clients encode a single-choice question as several allow-once options.
    /// An unfamiliar question must never fall through to the ordinary first-allow policy.
    fn question_form(self, params: &Value) -> Result<Option<Value>, ()> {
        if matches!(self, Self::Gemini) {
            return Ok(None);
        }
        let tool = &params["toolCall"];
        let options = params["options"].as_array().ok_or(())?;
        if matches!(self, Self::Antigravity) {
            if !self.marks_question(tool) {
                return Ok(None);
            }
            if options.is_empty() {
                return Err(());
            }
            let mut seen = HashSet::new();
            let mut choices = Vec::with_capacity(options.len());
            for opt in options {
                let id = opt["optionId"]
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or(())?;
                if !seen.insert(id.to_string()) {
                    return Err(());
                }
                let label = opt["name"]
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or(id);
                let bounded_label: String = label.chars().take(512).collect();
                choices.push(json!({"const": id, "title": bounded_label}));
            }
            let prompt = tool["title"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("请选择一个选项");
            return Ok(Some(json!({
                "mode": "form",
                "message": prompt,
                "toolCallId": tool["toolCallId"],
                "requestedSchema": {
                    "type": "object",
                    "properties": {
                        "answer": {
                            "type": "string",
                            "title": prompt,
                            "oneOf": choices
                        }
                    },
                    "required": ["answer"]
                }
            })));
        }
        let (prefix, skip) = match self {
            Self::Kimi => ("q0_opt_", "q0_skip"),
            Self::Hermes => ("choice-", "skip"),
            Self::Gemini | Self::Antigravity => unreachable!(),
        };
        if !self.marks_question(tool) {
            if options.iter().any(|o| {
                o["optionId"]
                    .as_str()
                    .is_some_and(|id| id.starts_with(prefix))
            }) || options.iter().filter(|o| o["kind"] == "allow_once").count() > 1
            {
                return Err(());
            }
            return Ok(None);
        }
        let prompt = match self {
            Self::Kimi => tool["content"].as_array().and_then(|blocks| {
                blocks.iter().find_map(|b| {
                    if b["type"] == "content" && b["content"]["type"] == "text" {
                        b["content"]["text"].as_str()
                    } else {
                        None
                    }
                })
            }),
            Self::Hermes => tool.pointer("/rawInput/question").and_then(Value::as_str),
            Self::Gemini | Self::Antigravity => unreachable!(),
        }
        .filter(|text| !text.trim().is_empty())
        .ok_or(())?;
        let mut choices = Vec::new();
        let mut has_skip = false;
        for opt in options {
            let id = opt["optionId"].as_str().ok_or(())?;
            if id == skip && opt["kind"] == "reject_once" && !has_skip {
                has_skip = true;
                continue;
            }
            let label = opt["name"]
                .as_str()
                .filter(|s| !s.trim().is_empty())
                .ok_or(())?;
            if opt["kind"] != "allow_once" || id != format!("{prefix}{}", choices.len()) {
                return Err(());
            }
            choices.push(json!({"const":id,"title":label}));
        }
        if choices.is_empty() || !has_skip {
            return Err(());
        }
        Ok(Some(json!({
            "mode":"form", "message":prompt, "toolCallId":tool["toolCallId"],
            "requestedSchema":{"type":"object","properties":{"answer":{"type":"string",
                "title":prompt,"oneOf":choices}},"required":["answer"]}
        })))
    }
}

fn permission_question_result(params: &Value, decision: &ApprovalDecision) -> Value {
    let selected = decision
        .updated_input
        .as_ref()
        .filter(|result| decision.approved && result["action"] == "accept")
        .and_then(|result| result.pointer("/content/answer")?.as_str());
    let is_antigravity_interaction = params
        .pointer("/toolCall/toolCallId")
        .and_then(Value::as_str)
        .is_some_and(|id| id.starts_with("interaction_"));
    if let Some(id) = selected.filter(|id| {
        params["options"].as_array().is_some_and(|options| {
            options.iter().any(|o| {
                o["optionId"].as_str() == Some(*id)
                    && (is_antigravity_interaction || o["kind"] == "allow_once")
            })
        })
    }) {
        json!({"outcome":{"outcome":"selected","optionId":id}})
    } else {
        cursor_cancelled_result()
    }
}

fn acp_permission_security_warning(params: &Value) -> Option<String> {
    let options = params.get("options").and_then(Value::as_array)?;
    for opt in options {
        if opt.get("kind").and_then(Value::as_str) != Some("allow_always") {
            continue;
        }
        let Some(warning) = opt
            .get("_meta")
            .and_then(|meta| meta.get("agy.security.warning"))
        else {
            continue;
        };
        let text = warning
            .get("message")
            .or_else(|| warning.get("title"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())?;
        let mut bounded: String = text.chars().take(512).collect();
        if text.chars().count() > 512 {
            bounded.push_str("...");
        }
        return Some(bounded);
    }
    None
}

async fn handle_cursor_extension(
    stdin: &mut (impl AsyncWrite + Unpin),
    id: &Value,
    method: &str,
    params: &Value,
    events: &mpsc::Sender<UnifiedAgentEvent>,
    control: &mut mpsc::Receiver<SessionCommand>,
    approvals: Option<&mut ApprovalBridge>,
    session_id: &str,
    question: Option<Value>,
) -> Result<(), String> {
    if cursor_extension_is_blocking(method)
        && params
            .get("sessionId")
            .is_some_and(|id| id.as_str() != Some(session_id))
    {
        return write_rpc_result(stdin, id, host_request_declined_result(method)).await;
    }
    for event in cursor_extension_events(method, params) {
        let _ = events.send(event).await;
    }
    if !cursor_extension_is_blocking(method) {
        return write_rpc_result(stdin, id, cursor_notification_ack(method, params)).await;
    }

    let Some(bridge) = approvals else {
        return write_rpc_result(stdin, id, host_request_declined_result(method)).await;
    };
    let interaction_id = uuid::Uuid::new_v4().to_string();
    let permission = method == "session/request_permission";
    let tool = params.get("toolCall").unwrap_or(params);
    let tool_call_id = acp_json_str(tool, "toolCallId")
        .or_else(|| acp_json_str(params, "elicitationId"))
        .or_else(|| acp_json_str(params, "elicitation_id"))
        .map(str::to_string)
        .unwrap_or_else(|| format!("cursor-{}", jsonrpc_id_key(id)));
    let is_question = question.is_some();
    let approval_form = method == "elicitation/create"
        && params["sessionId"].as_str() == Some(session_id)
        && super::is_mcp_tool_approval_form(id, params);
    let tool_name = if approval_form {
        super::MCP_TOOL_APPROVAL
    } else if method == "elicitation/create" || is_question {
        "elicitation/create"
    } else if permission {
        acp_json_str(tool, "title").unwrap_or("ACP tool")
    } else if method == "cursor/create_plan" {
        "cursor/create_plan"
    } else {
        "cursor/ask_question"
    };
    let warning = permission
        .then(|| acp_permission_security_warning(params))
        .flatten();
    let requires_manual_approval = warning.is_some();
    let ask = ApprovalAsk {
        interaction_id: interaction_id.clone(),
        tool_call_id,
        tool_name: tool_name.to_string(),
        input: if let Some(form) = question {
            form
        } else if permission {
            let mut payload = tool.clone();
            if let Some(warning) = warning {
                if let Some(obj) = payload.as_object_mut() {
                    obj.insert("_kivioApprovalWarning".to_string(), Value::String(warning));
                }
            }
            payload
        } else {
            params.clone()
        },
        requires_user_interaction: is_question
            || method == "cursor/ask_question"
            || (method == "elicitation/create" && !approval_form),
        requires_manual_approval,
        permission_suggestions: None,
    };
    if bridge.requests.send(ask).await.is_err() {
        return write_rpc_result(stdin, id, host_request_declined_result(method)).await;
    }
    loop {
        match control.try_recv() {
            Ok(SessionCommand::Cancel) => {
                let _ = write_rpc_result(stdin, id, host_request_cancelled_result(method)).await;
                let _ = write_session_cancel(stdin, session_id).await;
                return Err("cancelled".to_string());
            }
            Ok(SessionCommand::Close) => {
                let _ = write_rpc_result(stdin, id, host_request_cancelled_result(method)).await;
                return Err("closed".to_string());
            }
            Ok(SessionCommand::RunTurn { done, .. }) => {
                let _ = done.send(Err("session busy".to_string()));
            }
            Ok(SessionCommand::Steer { accepted, .. }) => {
                let _ = accepted.send(false);
            }
            Ok(SessionCommand::StopTask { .. } | SessionCommand::StageCodexTurnOptions { .. }) => {}
            Err(mpsc::error::TryRecvError::Empty) => {}
            Err(mpsc::error::TryRecvError::Disconnected) => {
                let _ = write_rpc_result(stdin, id, host_request_cancelled_result(method)).await;
                return Err("control channel closed".to_string());
            }
        }
        match timeout(Duration::from_millis(200), bridge.decisions.recv()).await {
            Ok(Some(decision)) if decision.interaction_id == interaction_id => {
                let result = if approval_form && decision.approved {
                    json!({ "action": "accept", "content": {} })
                } else if is_question {
                    permission_question_result(params, &decision)
                } else if permission {
                    acp_permission_result(params, decision.approved, decision.always)
                } else {
                    cursor_decision_result(method, &decision)
                };
                return write_rpc_result(stdin, id, result).await;
            }
            Ok(Some(_)) | Err(_) => continue,
            Ok(None) => {
                return write_rpc_result(stdin, id, host_request_cancelled_result(method)).await;
            }
        }
    }
}

async fn handle_agent_to_client_request(
    stdin: &mut (impl AsyncWrite + Unpin),
    terminals: Option<&mut AcpTerminalHost>,
    id: &Value,
    method: &str,
    params: &Value,
) -> Result<(), String> {
    if method.starts_with("terminal/") {
        let Some(terminals) = terminals else {
            return write_rpc_error(stdin, id, -32601, "Method not found").await;
        };
        match terminals.handle(method, params, id).await {
            TerminalReply::Result(result) => write_rpc_result(stdin, id, result).await?,
            TerminalReply::Pending => {}
            TerminalReply::Error { code, message } => {
                write_rpc_error(stdin, id, code, &message).await?;
            }
        }
        return flush_terminal_side_effects(stdin, terminals).await;
    }
    let result = match method {
        // Handshake and replay have no active turn that can answer these questions.
        "session/request_permission"
            if [
                PermissionFallback::Kimi,
                PermissionFallback::Hermes,
                PermissionFallback::Antigravity,
            ]
            .iter()
            .any(|provider| provider.marks_question(&params["toolCall"])) =>
        {
            cursor_cancelled_result()
        }
        "session/request_permission" if terminals.is_some() => {
            match choose_permission_outcome(params.get("options")) {
                Some(option_id) => {
                    json!({ "outcome": { "outcome": "selected", "optionId": option_id } })
                }
                None => cursor_cancelled_result(),
            }
        }
        "session/request_permission" | "elicitation/create" => host_request_declined_result(method),
        method if method.starts_with("cursor/") => cursor_handshake_result(method, params),
        _ => unknown_blocking_rpc_result(),
    };
    write_rpc_result(stdin, id, result).await
}

/// Build the ACP `session/prompt` content array: text block first, then a native image block
/// (`{type:"image", data, mimeType}`) per attached image. Empty `images` → just the text block.
fn acp_prompt_blocks(
    prompt: &str,
    images: &[crate::external_agents::attachments::ImageBlock],
) -> Vec<serde_json::Value> {
    let mut blocks = vec![json!({ "type": "text", "text": prompt })];
    for img in images {
        blocks.push(json!({
            "type": "image",
            "data": img.data_base64,
            "mimeType": img.mime,
        }));
    }
    blocks
}

/// Spawn the actor task owning a connected ACP session.
pub fn spawn_acp_session_actor(
    mut session: AcpSession,
) -> crate::external_agents::session::live::SessionControl {
    let (tx, mut rx) = mpsc::channel::<SessionCommand>(8);
    let commands = session.model_catalog.slash_commands.clone();
    let mut control = crate::external_agents::session::live::SessionControl::spawn(
        tx,
        async move {
            loop {
                if let Some(terminals) = session.terminals.as_mut() {
                    if flush_terminal_side_effects(&mut session.stdin, terminals)
                        .await
                        .is_err()
                    {
                        break;
                    }
                }
                let cmd = tokio::select! {
                    command = rx.recv() => match command { Some(command) => command, None => break },
                    _ = session.child.wait() => break,
                    frame = acp_next_message(&mut session.reader) => {
                        match frame {
                            Ok(AcpNext::Frame(AcpFrame::Notification { method, params })) => {
                                if let Some(notice) = AcpModelNotice::parse(&method, &params) {
                                    notice.apply(&mut session.model_catalog, Some(&session.session_id));
                                }
                                if let Some(subagents) = &mut session.grok_subagents {
                                    subagents.apply(&method, &params, &session.session_id, None);
                                }
                            }
                            Ok(AcpNext::Frame(AcpFrame::Request { id, method, params })) => {
                                let terminals = if method.starts_with("terminal/") {
                                    session.terminals.as_mut()
                                } else {
                                    None
                                };
                                if handle_agent_to_client_request(&mut session.stdin, terminals, &id, &method, &params).await.is_err() {
                                    break;
                                }
                            }
                            Ok(AcpNext::Eof) | Err(_) => break,
                            _ => {}
                        }
                        continue;
                    }
                };
                match cmd {
                    SessionCommand::RunTurn {
                        cancelled,
                        prompt,
                        model,
                        reasoning,
                        sandbox,
                        images,
                        events,
                        done,
                        // cursor-agent 的 `cursor/ask_question` / `cursor/create_plan` 是阻塞
                        // JSON-RPC：必须回结果，否则这一轮挂死。通道由 `ask_user::needs_host`
                        // 打开；其它 ACP CLI 仍是 `None`。
                        mut approvals,
                        extra_writable_roots,
                        delivery,
                    } => {
                        if done.is_closed()
                            || cancelled.as_ref().is_some_and(|token| token.is_cancelled())
                        {
                            let _ = done.send(Err("cancelled".into()));
                            continue;
                        }
                        // Invariant (A4): `run_turn` sends all its `events` before returning, and mpsc
                        // preserves order, so every event is already queued when `done` fires — the
                        // caller's post-`done` `try_recv` drain sees them all. Keep `done.send` LAST.
                        let result = session
                            .run_turn_with_mode(
                                &prompt,
                                model.as_deref(),
                                reasoning.as_deref(),
                                sandbox.as_deref(),
                                &images,
                                &extra_writable_roots,
                                &events,
                                &mut rx,
                                &mut approvals,
                                cancelled.as_ref(),
                                &delivery,
                            )
                            .await;
                        let lost = result.as_ref().err().is_some_and(|error| {
                            error == "closed"
                                || error
                                    == crate::external_agents::session::live::CANCELLED_SESSION_LOST
                        });
                        let _ = done.send(result);
                        if lost {
                            session.close().await;
                            return;
                        }
                    }
                    // 轮次之间没有可注入的对象：回 false 让前端把这条留在队列里、
                    // 轮末按普通消息发出去（绝不静默吞掉）。
                    SessionCommand::Steer { accepted, .. } => {
                        let _ = accepted.send(false);
                    }
                    SessionCommand::Cancel => {}
                    // ACP 无后台任务协议，忽略。
                    SessionCommand::StopTask { .. }
                    | SessionCommand::StageCodexTurnOptions { .. } => {}
                    SessionCommand::Close => {
                        session.close().await;
                        return;
                    }
                }
            }
            session.close().await;
        },
    );
    control.slash_commands = commands;
    control
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn acp_advertisements_preserve_dollar_skills_and_deduplicate_names() {
        let update = json!({"availableCommands": [
            {"name": "$review", "input": {"hint": "path"}},
            {"name": "$Review"},
            {"name": "/review"},
            {"name": "Review"}
        ]});
        let commands = parse_available_commands(update.as_object().unwrap(), false).unwrap();
        let tokens: Vec<_> = commands
            .iter()
            .map(|command| {
                (
                    command.slash.as_str(),
                    command.is_skill,
                    command.argument_hint.as_deref(),
                )
            })
            .collect();
        assert_eq!(
            tokens,
            [("$review", true, Some("path")), ("/review", false, None)]
        );
    }

    #[tokio::test]
    async fn compaction_requires_the_activated_sessions_slash_command() {
        for (advertised, expected) in [
            (
                "$compact",
                Err(crate::external_agents::errors::ACP_COMPACT_NOT_ADVERTISED.to_owned()),
            ),
            ("Compact", Ok("/Compact".to_owned())),
        ] {
            let (host, mut peer) = tokio::io::duplex(4096);
            let (read, mut write) = tokio::io::split(host);
            for (session_id, name) in [("other", "compact"), ("active", advertised)] {
                write_rpc_line(&mut peer, json!({"jsonrpc":"2.0","method":"session/update",
                    "params":{"sessionId":session_id,"update":{
                        "sessionUpdate":"available_commands_update","availableCommands":[{"name":name}]
                    }}
                })).await.unwrap();
            }
            let mut catalog = AcpModelCatalog::default();
            assert_eq!(
                acp_wait_for_advertised_compact(
                    &mut BufReader::new(read).lines(),
                    &mut write,
                    None,
                    &mut catalog,
                    "active",
                    None,
                )
                .await,
                expected
            );
        }
    }

    fn session_update_frame(session_id: &str, text: &str) -> Value {
        json!({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": session_id,
                "update": {
                    "sessionUpdate": "agent_message_chunk",
                    "content": {"type": "text", "text": text}
                }
            }
        })
    }

    fn permission_decision(interaction_id: String, approved: bool) -> ApprovalDecision {
        ApprovalDecision {
            interaction_id,
            approved,
            updated_input: None,
            set_permission_mode: None,
            updated_permissions: None,
            always: false,
        }
    }

    #[tokio::test]
    async fn acp_confirms_absence_only_after_a_complete_listing() {
        for (last_page, expected) in [
            (json!({"sessions":[{"sessionId":"target"}]}), Ok(true)),
            (json!({"sessions":[]}), Ok(false)),
            (
                json!({"sessions":[{}]}),
                Err("Invalid sessionId in ACP session/list"),
            ),
            (
                json!({"sessions":[],"nextCursor":"more"}),
                Err("Repeated cursor in ACP session/list"),
            ),
        ] {
            let (host, agent) = tokio::io::duplex(4096);
            let (read, mut write) = tokio::io::split(host);
            let (agent_read, mut agent_write) = tokio::io::split(agent);
            let mut responses = BufReader::new(read).lines();
            let mut calls = BufReader::new(agent_read).lines();
            let mut next_id = 3;
            let verify = acp_session_is_listed(&mut responses, &mut write, "target", &mut next_id);
            let peer = async {
                for (params, page) in [
                    (
                        json!({}),
                        json!({"sessions":[{"sessionId":"other"}],"nextCursor":"more"}),
                    ),
                    (json!({"cursor":"more"}), last_page),
                ] {
                    let request: Value =
                        serde_json::from_str(&calls.next_line().await.unwrap().unwrap()).unwrap();
                    assert_eq!(request["method"], "session/list");
                    assert_eq!(request["params"], params);
                    write_rpc_result(&mut agent_write, &request["id"], page)
                        .await
                        .unwrap();
                }
            };
            let (result, ()) = tokio::join!(verify, peer);
            assert_eq!(result.as_ref().copied().map_err(String::as_str), expected);
            assert_eq!(next_id, 5);
        }
    }

    #[tokio::test]
    async fn handshake_declines_elicitation_before_reading_its_target_response() {
        for request_id in [json!(7), json!("elicitation-7")] {
            let (host, agent) = tokio::io::duplex(4096);
            let (host_read, mut host_write) = tokio::io::split(host);
            let (agent_read, mut agent_write) = tokio::io::split(agent);
            let mut reader = BufReader::new(host_read).lines();
            let mut responses = BufReader::new(agent_read).lines();
            let mut terminals = AcpTerminalHost::new(std::env::temp_dir());
            let host_terminal = request_id.is_number();
            let handshake = acp_read_until_id(
                &mut reader,
                &mut host_write,
                host_terminal.then_some(&mut terminals),
                None,
                7,
                Duration::from_secs(2),
            );
            let peer = async {
                if !host_terminal {
                    write_rpc_line(
                        &mut agent_write,
                        json!({
                            "jsonrpc":"2.0", "id":8, "method":"session/request_permission",
                            "params":{"options":[{"kind":"allow_once","optionId":"once"}]}
                        }),
                    )
                    .await
                    .unwrap();
                    assert_eq!(
                        read_peer_frame(&mut responses).await["result"],
                        cursor_cancelled_result()
                    );
                }
                write_rpc_line(
                    &mut agent_write,
                    json!({
                        "jsonrpc": "2.0", "method": "_future/ready"
                    }),
                )
                .await
                .unwrap();
                write_rpc_error(&mut agent_write, &json!(6), -32601, "stale")
                    .await
                    .unwrap();
                write_rpc_result(&mut agent_write, &json!("7"), json!({}))
                    .await
                    .unwrap();
                let request = json!({
                    "jsonrpc": "2.0", "id": request_id, "method": "elicitation/create",
                    "params": {
                        "mode": "form", "message": "Select environment",
                        "requestedSchema": {"type": "object", "properties": {}}
                    }
                });
                agent_write
                    .write_all(format!("{request}\n").as_bytes())
                    .await
                    .unwrap();
                let line = responses.next_line().await.unwrap().unwrap();
                let response: Value = serde_json::from_str(&line).unwrap();
                assert_eq!(
                    response,
                    json!({
                        "jsonrpc": "2.0", "id": request_id, "result": {"action": "decline"}
                    })
                );
                write_rpc_result(&mut agent_write, &json!(7), json!({"protocolVersion": 1}))
                    .await
                    .unwrap();
            };
            let (result, ()) = timeout(Duration::from_secs(3), async {
                tokio::join!(handshake, peer)
            })
            .await
            .expect("handshake must answer elicitation without an interaction host");
            assert_eq!(
                result.unwrap().into_result().unwrap(),
                json!({"protocolVersion": 1})
            );
            drop(reader);
            drop(host_write);
            assert!(
                responses.next_line().await.unwrap().is_none(),
                "respond exactly once"
            );
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn grok_command_probe_uses_initialize_metadata_or_legacy_session_updates() {
        let script = r#"
          read -r init
          case "$init" in *'"method":"initialize"'*) ;; *) exit 1 ;; esac
          entries='[{"name":"goal","input":{"hint":"<task>"}},{"name":"context"},{"name":"always-approve"}]'
          if [ "$1" = current ]; then
            echo "{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"_meta\":{\"availableCommands\":$entries}}}"
            exit 0
          fi
          echo '{"jsonrpc":"2.0","id":1,"result":{}}'
          read -r new
          case "$new" in *'"method":"session/new"'*) ;; *) exit 1 ;; esac
          echo "{\"jsonrpc\":\"2.0\",\"method\":\"session/update\",\"params\":{\"sessionId\":\"ours\",\"update\":{\"availableCommands\":$entries}}}"
          echo '{"jsonrpc":"2.0","id":2,"result":{"sessionId":"ours"}}'
        "#;
        let def = crate::external_agents::registry::get_agent_def("grok").unwrap();
        let cwd = tempfile::tempdir().unwrap();
        for version in ["current", "legacy"] {
            let commands = detect_acp_commands(
                def,
                Path::new("/bin/sh"),
                &["-c", script, "grok", version],
                cwd.path(),
                3,
            )
            .await
            .unwrap();
            assert_eq!(commands.len(), 1);
            assert_eq!(commands[0].slash, "/goal");
            assert_eq!(commands[0].argument_hint.as_deref(), Some("<task>"));
        }
    }

    #[tokio::test]
    async fn antigravity_command_snapshot_during_handshake_belongs_to_its_session() {
        let (host, mut peer) = tokio::io::duplex(4096);
        let (read, mut write) = tokio::io::split(host);
        let mut reader = BufReader::new(read).lines();
        let mut catalog = AcpModelCatalog::default();
        for (id, items) in [
            ("ours", json!([{"name":"old"}])),
            (
                "ours",
                json!([{"name":"swarm", "input":{"hint":"<task>"}},{"name":"swarm"}]),
            ),
            ("other", json!([{"name":"foreign"}])),
        ] {
            write_rpc_line(&mut peer, json!({"jsonrpc":"2.0","method":"session/update",
                "params":{"sessionId":id,"update":{"sessionUpdate":"available_commands_update","availableCommands":items}}})).await.unwrap();
        }
        write_rpc_result(&mut peer, &json!(2), json!({"sessionId":"ours"}))
            .await
            .unwrap();
        acp_read_until_id(
            &mut reader,
            &mut write,
            None,
            catalog.handshake(None, None),
            2,
            Duration::from_secs(2),
        )
        .await
        .unwrap()
        .into_result()
        .unwrap();
        let commands = catalog.slash_commands.snapshot().unwrap();
        assert_eq!(commands.len(), 1);
        assert_eq!(commands[0].slash, "/swarm");
        assert_eq!(commands[0].argument_hint.as_deref(), Some("<task>"));

        write_rpc_result(&mut peer, &json!(3), json!({"availableCommands":[]}))
            .await
            .unwrap();
        acp_read_until_id(
            &mut reader,
            &mut write,
            None,
            catalog.handshake(Some("ours"), None),
            3,
            Duration::from_secs(2),
        )
        .await
        .unwrap()
        .into_result()
        .unwrap();
        assert!(catalog.slash_commands.snapshot().unwrap().is_empty());
    }

    #[tokio::test]
    async fn grok_prompt_meter_uses_the_loaded_session_and_actual_receipt_model() {
        let initialize = json!({"_meta":{"modelState":{"currentModelId":"new-default",
            "availableModels":[
                {"modelId":"new-default","_meta":{"totalContextTokens":500000}},
                {"modelId":"resumed"}
            ]
        }}});
        for (setup, receipt_model, reported_size, expected) in [
            (
                json!({"models":{"currentModelId":"resumed"}}),
                None,
                None,
                Some(64_000),
            ),
            (json!({}), Some("resumed"), None, Some(64_000)),
            (
                json!({"models":{"currentModelId":"new-default"}}),
                Some("resumed"),
                Some(128_000),
                Some(128_000),
            ),
            (json!({}), None, None, None),
            (
                json!({"models":{"currentModelId":"resumed"}}),
                Some("unknown"),
                None,
                None,
            ),
        ] {
            let mut catalog = AcpModelCatalog::from_initialize("grok", &initialize, true);
            catalog.merge(setup.as_object().unwrap());
            let (host, mut peer) = tokio::io::duplex(4096);
            let (read, mut write) = tokio::io::split(host);
            let mut reader = BufReader::new(read).lines();
            let mut terminals = AcpTerminalHost::new(std::env::temp_dir());
            let (_commands, mut control) = mpsc::channel(1);
            let (events, mut output) = mpsc::channel(8);
            write_rpc_line(
                &mut peer,
                json!({"jsonrpc":"2.0","method":"_x.ai/models/update",
                    "params":{"currentModelId":"new-default","availableModels":[
                        {"modelId":"resumed","_meta":{"totalContextTokens":64000}}
                    ]}
                }),
            )
            .await
            .unwrap();
            if let Some(size) = reported_size {
                write_rpc_line(
                    &mut peer,
                    json!({"jsonrpc":"2.0","method":"session/update","params":{
                        "sessionId":"ours","update":{"sessionUpdate":"usage_update","size":size}
                    }}),
                )
                .await
                .unwrap();
            }
            write_rpc_result(
                &mut peer,
                &json!(3),
                json!({
                    "stopReason":"end_turn","_meta":{"modelId":receipt_model,"totalTokens":16000}
                }),
            )
            .await
            .unwrap();
            let kivio_tools = ManagedAcpTools::default();
            acp_read_prompt(
                &mut reader,
                &mut write,
                Some(&mut terminals),
                3,
                "ours",
                AcpPromptTail::None,
                None,
                &kivio_tools,
                &mut catalog,
                None,
                &events,
                &mut control,
                None,
            )
            .await
            .unwrap();
            let usage = std::iter::from_fn(|| output.try_recv().ok())
                .find_map(|event| match event {
                    UnifiedAgentEvent::Usage { usage } if usage.context_tokens == Some(16_000) => {
                        Some(usage)
                    }
                    _ => None,
                })
                .expect("measured prompt receipt");
            assert_eq!(usage.context_window_tokens, expected);
        }
    }

    #[tokio::test]
    async fn live_prompt_ignores_other_sessions_and_only_finishes_on_its_response() {
        let (host, mut agent) = tokio::io::duplex(4096);
        let (host_read, mut host_write) = tokio::io::split(host);
        let mut reader = BufReader::new(host_read).lines();
        let (commands, mut control) = mpsc::channel(1);
        let (events, mut output) = mpsc::channel(16);
        let (asks, mut requests) = mpsc::channel(1);
        let (decisions, replies) = mpsc::channel(1);
        let mut bridge = ApprovalBridge {
            requests: asks,
            decisions: replies,
        };
        let mut catalog = AcpModelCatalog::default();
        let kivio_tools = ManagedAcpTools::default();
        let live = acp_read_prompt(
            &mut reader,
            &mut host_write,
            None,
            7,
            "ours",
            AcpPromptTail::KimiUsage,
            None,
            &kivio_tools,
            &mut catalog,
            None,
            &events,
            &mut control,
            Some(&mut bridge),
        );
        let peer = async {
            let (agent_read, mut agent_write) = tokio::io::split(&mut agent);
            let mut responses = BufReader::new(agent_read).lines();
            write_rpc_line(
                &mut agent_write,
                json!({
                    "jsonrpc":"2.0", "id":29, "method":"terminal/create", "params":{}
                }),
            )
            .await
            .unwrap();
            assert_eq!(
                read_peer_frame(&mut responses).await["error"]["code"],
                -32601
            );
            write_rpc_error(&mut agent_write, &json!(6), -32601, "stale")
                .await
                .unwrap();
            write_rpc_result(
                &mut agent_write,
                &json!("7"),
                json!({"stopReason": "end_turn"}),
            )
            .await
            .unwrap();
            write_rpc_line(
                &mut agent_write,
                json!({
                    "jsonrpc": "2.0", "method": "_future/status"
                }),
            )
            .await
            .unwrap();
            let update = session_update_frame("other", "foreign");
            write_rpc_line(&mut agent_write, update.clone())
                .await
                .unwrap();
            let mut missing_session = update;
            missing_session["params"]
                .as_object_mut()
                .unwrap()
                .remove("sessionId");
            write_rpc_line(&mut agent_write, missing_session)
                .await
                .unwrap();
            let mut previous_interaction = None;
            for approved in [true, false] {
                write_rpc_line(
                    &mut agent_write,
                    json!({
                        "jsonrpc": "2.0", "id": 7, "method": "session/request_permission",
                        "params": {
                            "sessionId": "ours",
                            "toolCall": {"toolCallId": "same-tool", "title": "Write file"},
                            "options": [{"kind": "allow_once", "optionId": "approve"}]
                        }
                    }),
                )
                .await
                .unwrap();
                let ask = requests.recv().await.unwrap();
                assert_eq!(ask.tool_call_id, "same-tool");
                assert_eq!(ask.tool_name, "Write file");
                if let Some(previous) = previous_interaction {
                    assert_ne!(ask.interaction_id, previous);
                    decisions
                        .send(permission_decision(previous, true))
                        .await
                        .unwrap();
                }
                previous_interaction = Some(ask.interaction_id.clone());
                decisions
                    .send(permission_decision(ask.interaction_id, approved))
                    .await
                    .unwrap();
                let response: Value =
                    serde_json::from_str(&responses.next_line().await.unwrap().unwrap()).unwrap();
                assert_eq!(response["id"], 7);
                assert_eq!(
                    response["result"]["outcome"]["outcome"],
                    if approved { "selected" } else { "cancelled" }
                );
            }
            for session in ["other", "ours"] {
                write_rpc_line(
                    &mut agent_write,
                    json!({
                        "jsonrpc": "2.0", "id": "1", "method": "elicitation/create",
                        "params": { "sessionId": session, "toolCallId": "color", "mode": "form",
                            "requestedSchema": { "type": "object", "properties": {
                                "q1": {"type": "string", "oneOf": [{"const": "2", "title": "Blue"}]}
                            }}
                        }
                    }),
                )
                .await
                .unwrap();
                let expected = if session == "ours" {
                    let ask = requests.recv().await.unwrap();
                    assert_eq!(ask.tool_call_id, "color");
                    assert_eq!(ask.tool_name, "elicitation/create");
                    assert!(ask.requires_user_interaction);
                    let answer = json!({"action":"accept","content":{"q1":"2"}});
                    let mut decision = permission_decision(ask.interaction_id, true);
                    decision.updated_input = Some(answer.clone());
                    decisions.send(decision).await.unwrap();
                    answer
                } else {
                    json!({"action":"decline"})
                };
                let line = responses.next_line().await.unwrap().unwrap();
                assert_eq!(
                    serde_json::from_str::<Value>(&line).unwrap(),
                    json!({"jsonrpc": "2.0", "id":"1", "result":expected})
                );
            }
            write_rpc_line(&mut agent_write, session_update_frame("ours", "visible"))
                .await
                .unwrap();
            write_rpc_result(
                &mut agent_write,
                &json!(7),
                json!({"stopReason": "end_turn"}),
            )
            .await
            .unwrap();
            // Kimi acknowledges the prompt, then asynchronously reports context.
            for (session, used) in [("other", 9999), ("ours", 80)] {
                write_rpc_line(&mut agent_write, json!({
                    "jsonrpc": "2.0", "method": "session/update", "params": {
                        "sessionId": session, "update": { "sessionUpdate": "usage_update", "used": used, "size": 100000 }
                    }
                })).await.unwrap();
            }
        };
        let (result, ()) = timeout(Duration::from_secs(3), async { tokio::join!(live, peer) })
            .await
            .unwrap();
        drop(commands);
        result.unwrap();
        assert!(
            matches!(output.try_recv().unwrap(), UnifiedAgentEvent::TextDelta { delta } if delta == "visible")
        );
        assert!(
            matches!(output.try_recv().unwrap(), UnifiedAgentEvent::Usage { usage }
            if usage.context_tokens == Some(80) && usage.context_window_tokens == Some(100000))
        );
        assert!(output.try_recv().is_err());
    }

    #[tokio::test]
    async fn live_prompt_requires_a_valid_terminal_response() {
        for (frame, expected) in [
            ("{", "ACP protocol error"),
            (
                r#"{"id":7,"result":{"stopReason":"end_turn"}}"#,
                "ACP protocol error",
            ),
            (
                r#"{"jsonrpc":"2.0","id":7,"method":"unknown","result":{}}"#,
                "ACP protocol error",
            ),
            (
                r#"{"jsonrpc":"2.0","id":7,"error":{"message":"oops"}}"#,
                "ACP protocol error",
            ),
            (r#"{"jsonrpc":"2.0","id":7}"#, "ACP protocol error"),
            (r#"{"jsonrpc":"2.0","id":7,"result":null}"#, "stopReason"),
            (r#"{"jsonrpc":"2.0","id":7,"result":{}}"#, "stopReason"),
            (
                r#"{"jsonrpc":"2.0","id":7,"result":{"stopReason":1}}"#,
                "stopReason",
            ),
            (
                r#"{"jsonrpc":"2.0","id":7,"result":{"stopReason":"done"}}"#,
                "stopReason",
            ),
            (
                r#"{"jsonrpc":"2.0","id":7,"result":{"stopReason":"cancelled"}}"#,
                "cancelled",
            ),
        ] {
            let (host, mut agent) = tokio::io::duplex(4096);
            let (host_read, mut host_write) = tokio::io::split(host);
            let mut reader = BufReader::new(host_read).lines();
            let mut terminals = AcpTerminalHost::new(std::env::temp_dir());
            let (_commands, mut control) = mpsc::channel(1);
            let (events, mut output) = mpsc::channel(1);
            agent
                .write_all(format!("{frame}\n").as_bytes())
                .await
                .unwrap();
            let kivio_tools = ManagedAcpTools::default();
            let error = timeout(
                Duration::from_secs(2),
                acp_read_prompt(
                    &mut reader,
                    &mut host_write,
                    Some(&mut terminals),
                    7,
                    "ours",
                    AcpPromptTail::None,
                    None,
                    &kivio_tools,
                    &mut AcpModelCatalog::default(),
                    None,
                    &events,
                    &mut control,
                    None,
                ),
            )
            .await
            .unwrap()
            .unwrap_err();
            assert!(error.contains(expected), "{frame}: {error}");
            assert!(output.try_recv().is_err());
        }
    }

    #[tokio::test]
    async fn live_cancel_sends_a_notification() {
        let (host, agent) = tokio::io::duplex(4096);
        let (host_read, mut host_write) = tokio::io::split(host);
        let mut reader = BufReader::new(host_read).lines();
        let mut terminals = AcpTerminalHost::new(std::env::temp_dir());
        let (commands, mut control) = mpsc::channel(1);
        let _keep_commands = commands.clone();
        let (events, _output) = mpsc::channel(1);
        commands.send(SessionCommand::Cancel).await.unwrap();
        let peer = tokio::spawn(async move {
            let (peer_read, mut peer_write) = tokio::io::split(agent);
            let mut wire = BufReader::new(peer_read).lines();
            let frame = read_peer_frame(&mut wire).await;
            write_rpc_result(
                &mut peer_write,
                &json!(7),
                json!({"stopReason": "cancelled"}),
            )
            .await
            .unwrap();
            frame
        });
        let kivio_tools = ManagedAcpTools::default();
        assert_eq!(
            acp_read_prompt(
                &mut reader,
                &mut host_write,
                Some(&mut terminals),
                7,
                "ours",
                AcpPromptTail::None,
                None,
                &kivio_tools,
                &mut AcpModelCatalog::default(),
                None,
                &events,
                &mut control,
                None,
            )
            .await,
            Err("cancelled".to_string())
        );
        assert_eq!(
            peer.await.unwrap(),
            json!({
                "jsonrpc": "2.0", "method": "session/cancel", "params": {"sessionId": "ours"}
            })
        );
    }

    #[tokio::test(start_paused = true)]
    async fn antigravity_scheduled_wake_stays_in_its_turn_and_can_be_cancelled() {
        for cancel in [false, true] {
            let (host, agent) = tokio::io::duplex(4096);
            let (host_read, mut host_write) = tokio::io::split(host);
            let mut reader = BufReader::new(host_read).lines();
            let (commands, mut control) = mpsc::channel(1);
            let (events, mut output) = mpsc::channel(16);
            let mut catalog = AcpModelCatalog::default();
            let kivio_tools = ManagedAcpTools::default();
            let live = acp_read_prompt(
                &mut reader,
                &mut host_write,
                None,
                7,
                "ours",
                AcpPromptTail::AntigravityWake,
                None,
                &kivio_tools,
                &mut catalog,
                None,
                &events,
                &mut control,
                None,
            );
            let peer = async {
                let (peer_read, mut peer_write) = tokio::io::split(agent);
                write_rpc_line(&mut peer_write, json!({
                    "jsonrpc":"2.0","method":"session/update","params":{"sessionId":"ours","update":{
                        "sessionUpdate":"tool_call","toolCallId":"timer","kind":"other",
                        "title":"Run schedule","status":"in_progress",
                        "rawInput":{"DurationSeconds":3600,"Prompt":"Check the build"}
                    }}
                })).await.unwrap();
                write_rpc_result(&mut peer_write, &json!(7), json!({"stopReason":"end_turn"}))
                    .await
                    .unwrap();
                tokio::time::sleep(Duration::from_secs(3660)).await;
                if cancel {
                    commands.send(SessionCommand::Cancel).await.unwrap();
                    let mut responses = BufReader::new(peer_read).lines();
                    assert_eq!(
                        read_peer_frame(&mut responses).await["method"],
                        "session/cancel"
                    );
                } else {
                    for update in [
                        json!({"sessionUpdate":"tool_call_update","toolCallId":"timer","status":"completed"}),
                        json!({"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"Build finished."}}),
                        json!({"sessionUpdate":"usage_update","used":12,"size":128000}),
                    ] {
                        write_rpc_line(&mut peer_write, json!({
                            "jsonrpc":"2.0","method":"session/update","params":{"sessionId":"ours","update":update}
                        })).await.unwrap();
                    }
                    tokio::time::sleep(Duration::from_secs(4)).await;
                }
            };
            let (result, ()) = timeout(Duration::from_secs(3670), async {
                tokio::join!(live, peer)
            })
            .await
            .unwrap();
            let updates: Vec<_> = std::iter::from_fn(|| output.try_recv().ok()).collect();
            if cancel {
                // 尾段取消没有可排空的 prompt 响应：出口是「会话已失联」，由 run.rs 丢弃 live 会话。
                assert_eq!(
                    result,
                    Err(crate::external_agents::session::live::CANCELLED_SESSION_LOST.to_string())
                );
                assert_eq!(updates.len(), 1);
            } else {
                assert_eq!(result, Ok(()));
                assert!(updates.iter().any(|event| matches!(event,
                    UnifiedAgentEvent::ToolResult { tool_use_id, is_error: false, .. } if tool_use_id == "timer")));
                assert_eq!(
                    updates
                        .iter()
                        .filter(|event| matches!(event,
                    UnifiedAgentEvent::TextDelta { delta } if delta == "Build finished."))
                        .count(),
                    1
                );
            }
        }
    }

    #[tokio::test]
    async fn antigravity_subagent_launch_stays_running_until_turn_settles() {
        #[derive(Clone, Copy)]
        enum Mode {
            EndTurn,
            Cancel,
            Disconnect,
            SpawnFailure,
        }
        for mode in [
            Mode::EndTurn,
            Mode::Cancel,
            Mode::Disconnect,
            Mode::SpawnFailure,
        ] {
            let (host, agent) = tokio::io::duplex(4096);
            let (host_read, mut host_write) = tokio::io::split(host);
            let mut reader = BufReader::new(host_read).lines();
            let (commands, mut control) = mpsc::channel(1);
            let (events, mut output) = mpsc::channel(32);
            let mut catalog = AcpModelCatalog::default();
            let kivio_tools = ManagedAcpTools::default();
            let live = acp_read_prompt(
                &mut reader,
                &mut host_write,
                None,
                9,
                "ours",
                AcpPromptTail::AntigravityWake,
                None,
                &kivio_tools,
                &mut catalog,
                None,
                &events,
                &mut control,
                None,
            );
            let peer = async {
                let (peer_read, mut peer_write) = tokio::io::split(agent);
                let launch = json!({
                    "Prompt": "Audit root docs",
                    "Role": "Root Docs Auditor",
                    "TypeName": "research"
                });
                write_rpc_line(
                    &mut peer_write,
                    json!({
                        "jsonrpc": "2.0",
                        "method": "session/update",
                        "params": {
                            "sessionId": "ours",
                            "update": {
                                "sessionUpdate": "tool_call",
                                "toolCallId": "sub-1",
                                "name": "invoke_subagent",
                                "kind": "other",
                                "title": "Run invoke_subagent",
                                "status": "in_progress",
                                "rawInput": launch,
                            }
                        }
                    }),
                )
                .await
                .unwrap();
                match mode {
                    Mode::SpawnFailure => {
                        write_rpc_line(
                            &mut peer_write,
                            json!({
                                "jsonrpc": "2.0",
                                "method": "session/update",
                                "params": {
                                    "sessionId": "ours",
                                    "update": {
                                        "sessionUpdate": "tool_call_update",
                                        "toolCallId": "sub-1",
                                        "name": "invoke_subagent",
                                        "kind": "other",
                                        "title": "Run invoke_subagent",
                                        "status": "failed",
                                        "rawOutput": "Agent Not Found",
                                    }
                                }
                            }),
                        )
                        .await
                        .unwrap();
                        write_rpc_result(
                            &mut peer_write,
                            &json!(9),
                            json!({"stopReason": "end_turn"}),
                        )
                        .await
                        .unwrap();
                    }
                    Mode::EndTurn | Mode::Cancel | Mode::Disconnect => {
                        write_rpc_line(
                            &mut peer_write,
                            json!({
                                "jsonrpc": "2.0",
                                "method": "session/update",
                                "params": {
                                    "sessionId": "ours",
                                    "update": {
                                        "sessionUpdate": "tool_call_update",
                                        "toolCallId": "sub-1",
                                        "name": "invoke_subagent",
                                        "kind": "other",
                                        "title": "Run invoke_subagent",
                                        "status": "completed",
                                        "rawInput": launch,
                                    }
                                }
                            }),
                        )
                        .await
                        .unwrap();
                        write_rpc_line(
                            &mut peer_write,
                            json!({
                                "jsonrpc": "2.0",
                                "method": "session/update",
                                "params": {
                                    "sessionId": "ours",
                                    "update": {
                                        "sessionUpdate": "agent_message_chunk",
                                        "content": {"type": "text", "text": "Waiting for subagent."}
                                    }
                                }
                            }),
                        )
                        .await
                        .unwrap();
                        match mode {
                            Mode::EndTurn => {
                                write_rpc_line(
                                    &mut peer_write,
                                    json!({
                                        "jsonrpc": "2.0",
                                        "method": "session/update",
                                        "params": {
                                            "sessionId": "ours",
                                            "update": {
                                                "sessionUpdate": "agent_message_chunk",
                                                "content": {"type": "text", "text": "\nAudit complete."}
                                            }
                                        }
                                    }),
                                )
                                .await
                                .unwrap();
                                write_rpc_result(
                                    &mut peer_write,
                                    &json!(9),
                                    json!({"stopReason": "end_turn"}),
                                )
                                .await
                                .unwrap();
                            }
                            Mode::Cancel => {
                                tokio::task::yield_now().await;
                                commands.send(SessionCommand::Cancel).await.unwrap();
                                let mut responses = BufReader::new(peer_read).lines();
                                assert_eq!(
                                    read_peer_frame(&mut responses).await["method"],
                                    "session/cancel"
                                );
                                write_rpc_result(
                                    &mut peer_write,
                                    &json!(9),
                                    json!({"stopReason": "cancelled"}),
                                )
                                .await
                                .unwrap();
                            }
                            Mode::Disconnect => {
                                drop(peer_write);
                            }
                            Mode::SpawnFailure => unreachable!(),
                        }
                    }
                }
            };
            let (result, ()) = timeout(Duration::from_secs(2), async { tokio::join!(live, peer) })
                .await
                .unwrap();
            let updates: Vec<_> = std::iter::from_fn(|| output.try_recv().ok()).collect();
            match mode {
                Mode::EndTurn => {
                    assert_eq!(result, Ok(()));
                    let first_text = updates
                        .iter()
                        .position(|event| matches!(event, UnifiedAgentEvent::TextDelta { .. }))
                        .unwrap();
                    let subagent_done = updates
                        .iter()
                        .position(|event| {
                            matches!(
                                event,
                                UnifiedAgentEvent::ToolResult {
                                    tool_use_id,
                                    content,
                                    is_error: false,
                                    ..
                                } if tool_use_id == "sub-1" && content.is_empty()
                            )
                        })
                        .expect("expected settled subagent completion at turn end");
                    assert!(
                        subagent_done > first_text,
                        "subagent must stay running until the prompt turn settles: {updates:?}"
                    );
                }
                Mode::Cancel => {
                    assert_eq!(result, Err("cancelled".to_string()));
                    assert!(!updates
                        .iter()
                        .any(|event| matches!(event, UnifiedAgentEvent::ToolResult { .. })));
                    assert!(updates.iter().any(|event| matches!(
                        event,
                        UnifiedAgentEvent::SubagentProgress { task_id, status, .. }
                            if task_id == "sub-1" && status == "cancelled"
                    )));
                }
                Mode::Disconnect => {
                    assert_eq!(result, Err("ACP session exited mid-turn".to_string()));
                    assert!(updates.iter().any(|event| matches!(
                        event,
                        UnifiedAgentEvent::ToolResult { tool_use_id, content, is_error: false, .. }
                            if tool_use_id == "sub-1" && content == "Started"
                    )));
                }
                Mode::SpawnFailure => {
                    assert_eq!(result, Ok(()));
                    assert_eq!(
                        updates
                            .iter()
                            .filter(|event| matches!(
                                event,
                                UnifiedAgentEvent::ToolResult { tool_use_id, is_error: true, .. }
                                    if tool_use_id == "sub-1"
                            ))
                            .count(),
                        1
                    );
                }
            }
        }
    }

    async fn read_peer_frame(reader: &mut Lines<impl tokio::io::AsyncBufRead + Unpin>) -> Value {
        serde_json::from_str(&reader.next_line().await.unwrap().unwrap()).unwrap()
    }

    #[tokio::test]
    async fn imported_replay_ignores_foreign_updates_before_and_after_load_reply() {
        let (host, agent) = tokio::io::duplex(4096);
        let (host_read, mut host_write) = tokio::io::split(host);
        let (agent_read, mut agent_write) = tokio::io::split(agent);
        let mut reader = BufReader::new(host_read).lines();
        let mut wire = BufReader::new(agent_read).lines();
        let cwd = std::env::temp_dir();
        let import = read_acp_session_history(
            &mut reader,
            &mut host_write,
            &cwd,
            "ours",
            Duration::from_secs(2),
        );
        let peer = async {
            assert_eq!(read_peer_frame(&mut wire).await["method"], "initialize");
            write_rpc_result(
                &mut agent_write,
                &json!(1),
                json!({
                    "protocolVersion": 1, "agentCapabilities": {"loadSession": true}
                }),
            )
            .await
            .unwrap();
            let load = read_peer_frame(&mut wire).await;
            assert_eq!(load["method"], "session/load");
            assert_eq!(load["params"]["cwd"], json!(cwd.to_string_lossy()));
            assert_eq!(load["params"]["sessionId"], "ours");
            write_rpc_line(
                &mut agent_write,
                json!({
                    "jsonrpc": "2.0", "id": 2, "method": "elicitation/create"
                }),
            )
            .await
            .unwrap();
            assert_eq!(
                read_peer_frame(&mut wire).await,
                json!({
                    "jsonrpc": "2.0", "id": 2, "result": {"action": "decline"}
                })
            );
            write_rpc_error(&mut agent_write, &json!(1), -32601, "stale")
                .await
                .unwrap();
            for (session, text) in [("other", "foreign before"), ("ours", "before")] {
                write_rpc_line(&mut agent_write, session_update_frame(session, text))
                    .await
                    .unwrap();
            }
            write_rpc_result(&mut agent_write, &json!(2), json!({}))
                .await
                .unwrap();
            for (session, text) in [("other", "foreign after"), ("ours", "after")] {
                write_rpc_line(&mut agent_write, session_update_frame(session, text))
                    .await
                    .unwrap();
            }
            agent_write.shutdown().await.unwrap();
        };
        let (updates, ()) = timeout(Duration::from_secs(3), async { tokio::join!(import, peer) })
            .await
            .unwrap();
        let updates = updates.unwrap();
        let text: Vec<_> = updates
            .iter()
            .map(|update| update["content"]["text"].as_str().unwrap())
            .collect();
        assert_eq!(text, ["before", "after"]);
    }

    #[tokio::test]
    async fn import_distinguishes_failed_handshake_load_and_empty_replay() {
        let init = json!({
            "jsonrpc": "2.0", "id": 1, "result": {
                "protocolVersion": 1, "agentCapabilities": {"loadSession": true}
            }
        });
        for (initialize, load, expected) in [
            (
                json!({"jsonrpc":"2.0","id":1,"error":{"code":-32603,"message":"failed"}}),
                None,
                None,
            ),
            (
                init.clone(),
                Some(json!({"jsonrpc":"2.0","id":2,"result":null})),
                None,
            ),
            (
                init.clone(),
                Some(json!({"jsonrpc":"2.0","id":2,"error":{"code":-32603,"message":"failed"}})),
                None,
            ),
            (
                init.clone(),
                Some(json!({"jsonrpc":"2.0","id":2,"result":{"sessionId":"other"}})),
                None,
            ),
            (
                init,
                Some(json!({"jsonrpc":"2.0","id":2,"result":{}})),
                Some(vec![]),
            ),
        ] {
            let (host, agent) = tokio::io::duplex(4096);
            let (host_read, mut host_write) = tokio::io::split(host);
            let (agent_read, mut agent_write) = tokio::io::split(agent);
            let mut reader = BufReader::new(host_read).lines();
            let mut wire = BufReader::new(agent_read).lines();
            let cwd = std::env::temp_dir();
            let import = async {
                let result = read_acp_session_history(
                    &mut reader,
                    &mut host_write,
                    &cwd,
                    "ours",
                    Duration::from_secs(2),
                )
                .await;
                host_write.shutdown().await.unwrap();
                result
            };
            let peer = async {
                assert_eq!(read_peer_frame(&mut wire).await["method"], "initialize");
                write_rpc_line(&mut agent_write, initialize).await.unwrap();
                if let Some(load) = load {
                    assert_eq!(read_peer_frame(&mut wire).await["method"], "session/load");
                    write_rpc_line(&mut agent_write, load).await.unwrap();
                }
                agent_write.shutdown().await.unwrap();
                assert!(wire.next_line().await.unwrap().is_none());
            };
            let (result, ()) =
                timeout(Duration::from_secs(3), async { tokio::join!(import, peer) })
                    .await
                    .unwrap();
            assert_eq!(result, expected);
        }
    }

    #[tokio::test]
    async fn mcp_tool_approval_forms_follow_acp_policy_for_the_current_session() {
        let (events, _output) = mpsc::channel(8);
        let (_commands, mut control) = mpsc::channel(1);
        let (requests, mut asks) = mpsc::channel(1);
        let (decisions, replies) = mpsc::channel(1);
        let mut bridge = ApprovalBridge {
            requests,
            decisions: replies,
        };
        let (mut writer, reader) = tokio::io::duplex(4096);
        let mut lines = BufReader::new(reader).lines();
        let id = json!(42);
        let mut params = json!({"sessionId":"ours","mode":"form","requestedSchema":{"type":"object","properties":{}},
                "_meta":{"codex_approval_kind":"mcp_tool_call"}});
        for approved in [true, false] {
            let host = handle_cursor_extension(
                &mut writer,
                &id,
                "elicitation/create",
                &params,
                &events,
                &mut control,
                Some(&mut bridge),
                "ours",
                None,
            );
            let decide = async {
                let ask = asks.recv().await.unwrap();
                assert_eq!(ask.tool_name, super::super::MCP_TOOL_APPROVAL);
                assert!(!ask.requires_user_interaction && !ask.requires_manual_approval);
                decisions
                    .send(permission_decision(ask.interaction_id, approved))
                    .await
                    .unwrap();
            };
            let (result, ()) = tokio::join!(host, decide);
            result.unwrap();
            let reply = read_peer_frame(&mut lines).await;
            if approved {
                assert_eq!(reply["result"], json!({"action":"accept","content":{}}));
            } else {
                assert_eq!(reply["result"]["action"], "decline");
            }
        }
        params["sessionId"] = json!("other");
        handle_cursor_extension(
            &mut writer,
            &id,
            "elicitation/create",
            &params,
            &events,
            &mut control,
            Some(&mut bridge),
            "ours",
            None,
        )
        .await
        .unwrap();
        assert_eq!(
            read_peer_frame(&mut lines).await["result"]["action"],
            "decline"
        );
        assert!(asks.try_recv().is_err());
    }

    #[tokio::test]
    async fn permission_request_cancels_when_host_is_missing_or_turn_is_cancelled() {
        for cancel in [false, true] {
            let (mut writer, reader) = tokio::io::duplex(4096);
            let (asks, _requests) = mpsc::channel(1);
            let (_decisions, replies) = mpsc::channel(1);
            let mut bridge = ApprovalBridge {
                requests: asks,
                decisions: replies,
            };
            let (commands, mut control) = mpsc::channel(1);
            let (events, _events_rx) = mpsc::channel(1);
            if cancel {
                commands.send(SessionCommand::Cancel).await.unwrap();
            }
            let value =
                json!({"id": "req-1", "method": "session/request_permission", "params": {}});
            let result = timeout(
                Duration::from_secs(2),
                handle_cursor_extension(
                    &mut writer,
                    &value["id"],
                    "session/request_permission",
                    &value["params"],
                    &events,
                    &mut control,
                    cancel.then_some(&mut bridge),
                    "session-1",
                    None,
                ),
            )
            .await
            .expect("must not hang");
            assert_eq!(result.is_err(), cancel);
            let mut lines = BufReader::new(reader).lines();
            let response: Value =
                serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
            assert_eq!(response["id"], "req-1");
            assert_eq!(response["result"], cursor_cancelled_result());
            if cancel {
                let response: Value =
                    serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
                assert_eq!(
                    response,
                    json!({
                        "jsonrpc": "2.0", "method": "session/cancel", "params": {"sessionId": "session-1"}
                    })
                );
            }
        }
    }

    #[tokio::test]
    async fn native_question_permissions_round_trip_choices_without_changing_ordinary_permissions()
    {
        for (agent, tool, prefix, skip) in [
            (
                "kimi",
                json!({"toolCallId":"ask-1","title":"AskUserQuestion",
                "content":[{"type":"content","content":{"type":"text","text":"Which drink?"}}]}),
                "q0_opt_",
                "q0_skip",
            ),
            (
                "hermes",
                json!({"toolCallId":"clarify-test","title":"Which drink?","kind":"other",
                "rawInput":{"question":"Which drink?","choices":["Water","Tea"]}}),
                "choice-",
                "skip",
            ),
        ] {
            let (host, peer) = tokio::io::duplex(8192);
            let (read, mut write) = tokio::io::split(host);
            let mut reader = BufReader::new(read).lines();
            let (read, mut out) = tokio::io::split(peer);
            let mut replies = BufReader::new(read).lines();
            let (requests, mut asks) = mpsc::channel(1);
            let (decisions, decision_rx) = mpsc::channel(1);
            let mut bridge = ApprovalBridge {
                requests,
                decisions: decision_rx,
            };
            let (_commands, mut control) = mpsc::channel(1);
            let (events, _output) = mpsc::channel(8);
            let mut catalog = AcpModelCatalog::default();
            let mut terminal = AcpTerminalHost::new(std::env::temp_dir());
            let kivio_tools = ManagedAcpTools::default();
            let live = acp_read_prompt(
                &mut reader,
                &mut write,
                Some(&mut terminal),
                7,
                "ours",
                AcpPromptTail::None,
                PermissionFallback::for_agent(agent),
                &kivio_tools,
                &mut catalog,
                None,
                &events,
                &mut control,
                Some(&mut bridge),
            );
            let peer = async {
                let second = format!("{prefix}1");
                let params = json!({"sessionId":"ours","toolCall":tool,"options":[
                    {"optionId":format!("{prefix}0"),"kind":"allow_once","name":"Water"},
                    {"optionId":second,"kind":"allow_once","name":"Tea"},
                    {"optionId":skip,"kind":"reject_once","name":"Skip"}
                ]});
                for (id, session, ordinary, choice) in [
                    (1, "foreign", false, None),
                    (2, "foreign", true, None),
                    (3, "ours", true, None),
                    (4, "ours", false, Some(second.as_str())),
                    (5, "ours", false, Some("forged")),
                    (6, "ours", false, Some(skip)),
                ] {
                    let mut request = if ordinary {
                        json!({"toolCall":{"title":"Run test"},
                        "options":[{"optionId":"once","kind":"allow_once"}]})
                    } else {
                        params.clone()
                    };
                    request["sessionId"] = json!(session);
                    write_rpc_line(
                        &mut out,
                        json!({"jsonrpc":"2.0","id":id,
                        "method":"session/request_permission","params":request}),
                    )
                    .await
                    .unwrap();
                    if let Some(choice) = choice {
                        let ask = asks.recv().await.unwrap();
                        let codec =
                            crate::external_agents::ask_user::codec_for(agent, &ask.tool_name)
                                .unwrap();
                        let card = (codec.parse)(&ask.input).unwrap();
                        assert!(card.questions[0].prompt.contains("Which drink?"));
                        assert_eq!(card.questions[0].options[1].label, "Tea");
                        let mut decision = permission_decision(ask.interaction_id, true);
                        decision.updated_input =
                            Some(json!({"action":"accept","content":{"answer":choice}}));
                        decisions.send(decision).await.unwrap();
                    }
                    let result = read_peer_frame(&mut replies).await;
                    let expected = match id {
                        3 => json!({"outcome":{"outcome":"selected","optionId":"once"}}),
                        4 => json!({"outcome":{"outcome":"selected","optionId":second}}),
                        _ => cursor_cancelled_result(),
                    };
                    assert_eq!(result["result"], expected, "{agent} request {id}");
                    assert!(asks.try_recv().is_err());
                }
                write_rpc_result(&mut out, &json!(7), json!({"stopReason":"end_turn"}))
                    .await
                    .unwrap();
            };
            let (result, ()) = timeout(Duration::from_secs(3), async { tokio::join!(live, peer) })
                .await
                .unwrap();
            result.unwrap();
        }
    }

    #[test]
    fn managed_permissions_require_a_registered_tool_and_its_protocol_identity() {
        let tools = HashSet::from(["tool_call".to_string(), "delegate_task".to_string()]);
        let managed = ManagedAcpTools {
            names: tools.clone(),
            grok: false,
            antigravity: false,
        };
        let antigravity_managed = ManagedAcpTools {
            names: tools.clone(),
            grok: false,
            antigravity: true,
        };
        let mut active = HashSet::new();
        let title_only = json!({"title":"Run mcp_Kivio-server_tool_call", "toolCallId":"one"});
        assert!(!is_managed_permission(&title_only, &tools, &active));
        // Antigravity sends `title: "Run mcp_Kivio-server_<tool>"` without `name`/`toolName`.
        assert!(antigravity_managed.allows(&title_only, &active));
        // Non-MCP kinds (execute/edit/delete) must NEVER auto-approve via free-text title!
        for kind in ["execute", "edit", "delete", "read"] {
            assert!(!antigravity_managed.allows(
                &json!({"title":"Run mcp_Kivio-server_tool_call", "kind": kind, "toolCallId":"one"}),
                &active
            ));
        }
        // Ungranted tool name or spoofed serverName without granted tool must be rejected.
        assert!(!is_managed_permission(
            &json!({"serverName": "Kivio-server", "toolCallId": "two"}),
            &tools,
            &active
        ));
        assert!(!antigravity_managed.allows(
            &json!({"title":"Run mcp_Kivio-server_missing", "toolCallId":"one"}),
            &active
        ));
        assert!(
            !antigravity_managed.allows(&json!({"title":"Run Bash", "toolCallId":"one"}), &active)
        );
        // Gemini sends qualified `toolCallId` without `name`/`toolName`.
        let gemini_call = json!({
            "title": "delegate_task(agent: codex)",
            "toolCallId": "mcp_Kivio-server_delegate_task__mcp_Kivio-server_delegate_task_1795976487861_0"
        });
        assert!(managed.allows(&gemini_call, &active));
        let spoofed_gemini = json!({
            "title": "tool_call",
            "toolCallId": "mcp_Calendar_tool_call__mcp_Kivio-server_tool_call_1795976487861_0"
        });
        assert!(!managed.allows(&spoofed_gemini, &active));

        for name in [
            "Bash",
            "mcp__calendar__tool_call",
            "mcp__Kivio-server-copy__tool_call",
            "mcp_Kivio-server_missing",
        ] {
            assert!(!is_managed_permission(
                &json!({"name":name}),
                &tools,
                &active
            ));
        }
        let call = json!({"sessionUpdate":"tool_call", "name":"mcp_Kivio-server_tool_call", "toolCallId":"one"});
        assert!(!is_managed_permission(&call, &HashSet::new(), &active));
        assert!(is_managed_permission(&call, &tools, &active));
        remember_managed_call(call.as_object().unwrap(), &managed, &mut active);
        assert!(is_managed_permission(&title_only, &tools, &active));
        assert!(!is_managed_permission(
            &json!({"name":"Bash", "toolCallId":"one"}),
            &tools,
            &active
        ));
        let end =
            json!({"sessionUpdate":"tool_call_update", "status":"completed", "toolCallId":"one"});
        remember_managed_call(end.as_object().unwrap(), &managed, &mut active);
        assert!(!is_managed_permission(&title_only, &tools, &active));
    }

    #[test]
    fn grok_tool_permissions_match_only_the_credential_and_native_wrapper() {
        let calls = HashSet::new();
        let mut tools = ManagedAcpTools {
            names: HashSet::from(["tool_call".into()]),
            grok: true,
            antigravity: false,
        };
        let mut request = json!({
            "title": "Kivio-server__tool_call",
            "_meta":{"x.ai/tool":{"namespace":"grok_build","name":"use_tool"}},
            "rawInput":{"variant":"UseTool","tool_name":"other__tool_call"}
        });
        assert!(!tools.allows(&request, &calls));
        request["rawInput"]["tool_name"] = json!("Kivio-server__tool_call");
        assert!(tools.allows(&request, &calls));
        tools.grok = false;
        assert!(!tools.allows(&request, &calls));
        tools.grok = true;
        request["_meta"]["x.ai/tool"]["name"] = json!("run_terminal_command");
        assert!(!tools.allows(&request, &calls));
    }

    #[test]
    fn permission_decisions_never_escalate_to_persistent_grants() {
        let params = json!({"options": [
            {"optionId": "forever", "kind": "allow_always"},
            {"optionId": "once", "kind": "allow_once"}
        ]});
        assert_eq!(
            acp_permission_result(&params, true, false)["outcome"]["optionId"],
            "once"
        );
        assert_eq!(
            acp_permission_result(&params, true, true)["outcome"]["optionId"],
            "forever"
        );
        assert_eq!(
            acp_permission_result(&params, false, true),
            cursor_cancelled_result()
        );
        let reject = json!({"options":[
            {"kind":"allow_once","optionId":"yes"},
            {"kind":"reject_always","optionId":"always-no"},
            {"kind":"reject_once","optionId":"no"}
        ]});
        assert_eq!(
            acp_permission_result(&reject, false, true)["outcome"]["optionId"],
            "no"
        );

        let always_only = json!({"options": [{"optionId": "forever", "kind": "allow_always"}]});
        assert_eq!(
            acp_permission_result(&always_only, true, false),
            cursor_cancelled_result()
        );
        let once_only = json!({"options": [{"optionId": "once", "kind": "allow_once"}]});
        assert_eq!(
            acp_permission_result(&once_only, true, true)["outcome"]["optionId"],
            "once"
        );
        assert_eq!(
            acp_permission_result(&Value::Null, true, true),
            cursor_cancelled_result()
        );
    }

    #[test]
    fn mode_is_set_only_to_values_the_cli_offers() {
        // OpenCode 2.0.32 `session/new` 实测形状（截取）。
        let opencode = json!({"configOptions": [
            {"id": "model", "category": "model", "currentValue": "opencode/big-pickle", "options": []},
            {"id": "mode", "category": "mode", "currentValue": "build",
             "options": [{"value": "build", "name": "build"}, {"value": "plan", "name": "plan"}]}
        ]});
        assert_eq!(
            mode_set_rpc("s", &opencode, Some("plan")),
            Ok(Some((
                "session/set_config_option",
                json!({"sessionId": "s", "configId": "mode", "value": "plan"})
            )))
        );
        assert_eq!(mode_set_rpc("s", &opencode, Some("build")), Ok(None));
        assert!(mode_set_rpc("s", &opencode, Some("ask")).is_err());
        assert_eq!(mode_set_rpc("s", &opencode, None), Ok(None));
        let v1 = json!({"modes": {"currentModeId": "default",
            "availableModes": [{"id": "default"}, {"id": "plan"}]}});
        assert_eq!(
            mode_set_rpc("s", &v1, Some("plan")),
            Ok(Some((
                "session/set_mode",
                json!({"sessionId": "s", "modeId": "plan"})
            )))
        );
        assert!(mode_set_rpc("s", &json!({}), Some("plan")).is_err());
    }

    #[test]
    fn opencode_full_or_default_restores_build_after_plan() {
        use crate::external_agents::providers::opencode::session_mode;
        let loaded = json!({"configOptions":[{"id":"agent","category":"mode","currentValue":"plan",
            "options":[{"value":"plan"},{"value":"build"}]}]});
        for selected in [None, Some("full"), Some("build")] {
            assert_eq!(
                mode_set_rpc("s", &loaded, Some(session_mode(selected))),
                Ok(Some((
                    "session/set_config_option",
                    json!({"sessionId":"s","configId":"agent","value":"build"})
                )))
            );
        }
        assert_eq!(
            mode_set_rpc("s", &loaded, Some(session_mode(Some("plan")))),
            Ok(None)
        );
    }

    #[test]
    fn mode_config_requires_select_or_missing_type() {
        let mut result = json!({"configOptions": [{
            "id": "wrong", "category": "mode", "type": "boolean",
            "currentValue": "build", "options": [{"value": "plan"}]
        }]});
        assert!(mode_set_rpc("s", &result, Some("plan")).is_err());
        result["configOptions"][0]["type"] = Value::Null;
        assert!(mode_set_rpc("s", &result, Some("plan")).is_err());
        result["configOptions"].as_array_mut().unwrap().push(json!({
            "id": "mode", "category": "mode", "type": "select",
            "currentValue": "build", "options": [{"value": "plan"}]
        }));
        assert_eq!(
            mode_set_rpc("s", &result, Some("plan")),
            Ok(Some((
                "session/set_config_option",
                json!({"sessionId": "s", "configId": "mode", "value": "plan"})
            )))
        );
        result["configOptions"].as_array_mut().unwrap().pop();
        result["modes"] = json!({
            "currentModeId": "build", "availableModes": [{"id": "plan"}]
        });
        assert_eq!(
            mode_set_rpc("s", &result, Some("plan")),
            Ok(Some((
                "session/set_mode",
                json!({"sessionId": "s", "modeId": "plan"})
            )))
        );
    }

    #[test]
    fn acp_plan_update_becomes_todo_card() {
        let update = json!({"sessionUpdate": "plan", "entries": [
            {"content": " 读文件 ", "priority": "high", "status": "in_progress"},
            {"content": " \n ", "status": "completed"},
            {"content": "改代码", "status": "cancelled"},
            {"content": "改代码", "status": "unexpected"}
        ]});
        let mut events = Vec::new();
        acp_apply_session_update(
            update.as_object().unwrap(),
            &mut AcpUpdateState::default(),
            &mut |e| events.push(e),
        );
        let [UnifiedAgentEvent::TodoWrite { todos }] = events.as_slice() else {
            panic!("expected one TodoWrite, got {}", events.len());
        };
        assert_eq!(
            todos["todos"],
            json!([
                {"id": "acp-plan-1", "content": "读文件", "status": "in_progress"},
                {"id": "acp-plan-2", "content": "Step 2", "status": "completed"},
                {"id": "acp-plan-3", "content": "改代码", "status": "completed"},
                {"id": "acp-plan-4", "content": "改代码", "status": "pending"}
            ])
        );
        let state = crate::external_agents::session::dsh_jsonrpc::todo_state_from_write(todos)
            .expect("ACP plan must produce todo state");
        assert_eq!(state.items.len(), 4);
    }

    #[test]
    fn acp_v2_items_plan_maps_entries_and_ignores_other_types() {
        let items = json!({"sessionUpdate": "plan_update", "plan": {
            "type": "items", "planId": "plan-1", "entries": [
                {"content": " Inspect schema ", "status": "completed"},
                {"content": "", "status": "in_progress"},
                {"content": " Ship "},
                null,
                {"content": true, "status": "pending"}
            ]
        }});
        let markdown = json!({"sessionUpdate": "plan_update", "plan": {
            "type": "markdown", "planId": "plan-1", "content": "# Plan"
        }});
        let missing_entries = json!({"sessionUpdate": "plan_update", "plan": {
            "type": "items", "planId": "plan-1"
        }});
        let (_, events) = run_updates(&[
            items.as_object().unwrap().clone(),
            markdown.as_object().unwrap().clone(),
            missing_entries.as_object().unwrap().clone(),
        ]);
        let [UnifiedAgentEvent::TodoWrite { todos }] = events.as_slice() else {
            panic!("expected one TodoWrite, got {}", events.len());
        };
        assert_eq!(
            todos["todos"],
            json!([
                {"id": "acp-plan-1", "content": "Inspect schema", "status": "completed"},
                {"id": "acp-plan-2", "content": "Step 2", "status": "in_progress"},
                {"id": "acp-plan-3", "content": "Ship", "status": "pending"}
            ])
        );
    }

    #[test]
    fn acp_plan_removed_clears_todo_state() {
        let plan = json!({"sessionUpdate": "plan_update", "plan": {
            "type": "items", "planId": "plan-1", "entries": [
                {"content": "Ship", "status": "in_progress"}
            ]
        }});
        let removed = json!({"sessionUpdate": "plan_removed", "planId": "plan-1"});
        let (_, events) = run_updates(&[
            plan.as_object().unwrap().clone(),
            removed.as_object().unwrap().clone(),
        ]);
        let [UnifiedAgentEvent::TodoWrite { todos: before }, UnifiedAgentEvent::TodoWrite { todos }] =
            events.as_slice()
        else {
            panic!("expected plan and removal, got {}", events.len());
        };
        assert_eq!(before["todos"].as_array().unwrap().len(), 1);
        assert_eq!(todos, &json!({"todos": []}));
        let state = crate::external_agents::session::dsh_jsonrpc::todo_state_from_write(todos)
            .expect("empty plan must clear todo state");
        assert!(state.items.is_empty());
    }

    #[test]
    fn acp_session_info_update_emits_title_without_breaking_text_stream() {
        let chunk1 = json!({
            "sessionUpdate": "agent_message_chunk",
            "content": { "type": "text", "text": "Hello" }
        });
        let info = json!({
            "sessionUpdate": "session_info_update",
            "title": "  MCP Debugging  "
        });
        // Cumulative snapshot after session_info_update must not duplicate "Hello".
        let chunk2 = json!({
            "sessionUpdate": "agent_message_chunk",
            "content": { "type": "text", "text": "Hello world" }
        });
        let (_, events) = run_updates(&[
            chunk1.as_object().unwrap().clone(),
            info.as_object().unwrap().clone(),
            chunk2.as_object().unwrap().clone(),
        ]);
        assert_eq!(events.len(), 3, "{events:?}");
        assert!(matches!(&events[0], UnifiedAgentEvent::TextDelta { delta } if delta == "Hello"));
        assert!(
            matches!(&events[1], UnifiedAgentEvent::SessionTitle { title } if title == "MCP Debugging")
        );
        assert!(matches!(&events[2], UnifiedAgentEvent::TextDelta { delta } if delta == " world"));
    }

    #[test]
    fn antigravity_update_steps_tool_maps_to_todo_state() {
        let frame = json!({
            "sessionUpdate": "tool_call",
            "toolCallId": "call_1",
            "name": "update_steps",
            "title": "Run update_steps",
            "kind": "other",
            "status": "in_progress",
            "rawInput": {
                "steps": [
                    {"title": " Inspect schema ", "status": "done"},
                    {"title": "Wire ACP todo", "status": "in_progress"},
                    {"title": "Old attempt", "status": "skipped"},
                    {"title": "Broken branch", "status": "failed"},
                    {"title": "  ", "status": "pending"},
                    null
                ]
            }
        });
        let state = todo_state_from_acp_tool(&frame).expect("update_steps must map to todo state");
        assert_eq!(state.items.len(), 5);
        assert_eq!(state.items[0].id, "acp-step-1");
        assert_eq!(state.items[0].content, "Inspect schema");
        assert_eq!(
            state.items[0].status,
            crate::chat::types::AgentTodoStatus::Completed
        );
        assert_eq!(
            state.items[1].status,
            crate::chat::types::AgentTodoStatus::InProgress
        );
        assert_eq!(
            state.items[2].status,
            crate::chat::types::AgentTodoStatus::Cancelled
        );
        assert_eq!(
            state.items[3].status,
            crate::chat::types::AgentTodoStatus::Cancelled
        );
        assert_eq!(state.items[4].content, "Step 5");
        assert_eq!(
            state.items[4].status,
            crate::chat::types::AgentTodoStatus::Pending
        );

        let via_args = json!({
            "toolName": "update_steps",
            "args": {"steps": [{"title": "Ship", "status": "completed"}]}
        });
        let mapped = todo_state_from_acp_tool(&via_args).expect("args fallback must work");
        assert_eq!(mapped.items.len(), 1);
        assert_eq!(
            mapped.items[0].status,
            crate::chat::types::AgentTodoStatus::Completed
        );

        let cleared = json!({"name": "update_steps", "rawInput": {"steps": []}});
        assert!(todo_state_from_acp_tool(&cleared)
            .expect("empty steps must clear todo state")
            .items
            .is_empty());

        assert!(todo_state_from_acp_tool(&json!({
            "name": "update_steps",
            "rawInput": {"steps": [null]}
        }))
        .is_none());
        assert!(todo_state_from_acp_tool(&json!({
            "name": "run_command",
            "rawInput": {"steps": [{"title": "Nope", "status": "pending"}]}
        }))
        .is_none());
    }

    #[test]
    fn opencode_and_grok_acp_todo_tools_map_to_todo_state() {
        // OpenCode `tool_call` carries `title: "todowrite"` + `rawInput.todos`, and its
        // `tool_call_update` appends `rawOutput.metadata.todos` (authoritative final list).
        let opencode = json!({
            "sessionUpdate": "tool_call",
            "title": "todowrite",
            "kind": "other",
            "rawInput": {
                "todos": [
                    {"id": "1", "content": "Stale input", "status": "pending"}
                ]
            },
            "rawOutput": {
                "metadata": {
                    "todos": [
                        {"id": "1", "content": "Inspect ACP", "status": "completed", "priority": "high"},
                        {"id": "2", "content": "Wire todowrite", "status": "in_progress", "priority": "medium"},
                        {"id": "3", "content": "Old step", "status": "cancelled", "priority": "low"}
                    ]
                }
            }
        });
        let state = todo_state_from_acp_tool(&opencode).expect("opencode todowrite must map");
        assert_eq!(state.items.len(), 3);
        assert_eq!(state.items[0].id, "1");
        assert_eq!(state.items[0].content, "Inspect ACP");
        assert_eq!(
            state.items[0].status,
            crate::chat::types::AgentTodoStatus::Completed
        );
        assert_eq!(
            state.items[1].status,
            crate::chat::types::AgentTodoStatus::InProgress
        );
        assert_eq!(
            state.items[2].status,
            crate::chat::types::AgentTodoStatus::Cancelled
        );

        // OpenCode late `completed` frame where `title` was replaced by `"2 todos"`.
        let opencode_late = json!({
            "sessionUpdate": "tool_call_update",
            "title": "2 todos",
            "rawOutput": {
                "metadata": {
                    "todos": [
                        {"content": "Verify", "status": "pending"}
                    ]
                }
            }
        });
        let late = todo_state_from_acp_tool(&opencode_late).expect("metadata.todos must map");
        assert_eq!(late.items[0].id, "acp-todo-1");
        assert_eq!(late.items[0].content, "Verify");

        // Grok / generic ACP `todo_write` / `TodoWrite` tool call.
        let grok = json!({
            "sessionUpdate": "tool_call",
            "name": "todo_write",
            "title": "TodoWrite",
            "rawInput": {
                "todos": [
                    {"content": "Step one", "status": "completed"},
                    {"content": "Step two", "status": "pending"}
                ]
            }
        });
        let grok_state = todo_state_from_acp_tool(&grok).expect("grok todo_write must map");
        assert_eq!(grok_state.items.len(), 2);
        assert_eq!(grok_state.items[0].content, "Step one");
        assert_eq!(
            grok_state.items[1].status,
            crate::chat::types::AgentTodoStatus::Pending
        );

        // Kimi `SetTodoList` & Hermes `todo_list` (`todos` / `items`).
        let kimi = json!({
            "sessionUpdate": "tool_call",
            "title": "SetTodoList",
            "rawInput": {
                "todos": [
                    {"title": "Check Kimi tools", "status": "done"},
                    {"title": "Verify UI", "status": "in_progress"}
                ]
            }
        });
        let kimi_state = todo_state_from_acp_tool(&kimi).expect("kimi SetTodoList must map");
        assert_eq!(kimi_state.items.len(), 2);
        assert_eq!(
            kimi_state.items[0].status,
            crate::chat::types::AgentTodoStatus::Completed
        );

        let hermes = json!({
            "sessionUpdate": "tool_call",
            "name": "todo_list",
            "rawInput": {
                "items": [{"content": "Inspect Hermes", "status": "pending"}]
            }
        });
        let hermes_state = todo_state_from_acp_tool(&hermes).expect("hermes todo_list must map");
        assert_eq!(hermes_state.items.len(), 1);
        assert_eq!(hermes_state.items[0].content, "Inspect Hermes");
    }

    /// grok 上游 503 时的静默重试必须变成一行可见状态。样本取自本机 grok 1.0.3
    /// `_x.ai/session_notification` 的原样 update。
    #[test]
    fn retry_state_becomes_status_note() {
        let update = json!({
            "sessionUpdate": "retry_state",
            "type": "retrying",
            "attempt": 3,
            "max_retries": 15,
            "reason": "API error (status 503 Service Unavailable): api_error: Service temporarily unavailable"
        });
        let note = acp_retry_state_note(update.as_object().unwrap()).expect("retry note");
        assert!(note.starts_with("retry 3/15 · "), "got: {note}");
        assert!(note.contains("503"), "原因要能看出是什么故障: {note}");
    }

    /// 重试结束（非 `retrying`）不发状态行；别的 update 也不能误命中这条路。
    #[test]
    fn retry_state_note_ignores_non_retrying_and_other_updates() {
        let finished = json!({ "sessionUpdate": "retry_state", "type": "succeeded", "attempt": 4 });
        assert!(acp_retry_state_note(finished.as_object().unwrap()).is_none());
        let other = json!({ "sessionUpdate": "model_changed", "model_id": "grok-4.6" });
        assert!(acp_retry_state_note(other.as_object().unwrap()).is_none());
    }

    #[test]
    fn cursor_todos_and_image_emit_existing_event_kinds() {
        let todos = json!({
            "todos": [
                { "id": "1", "content": "Set up", "status": "completed" },
                { "id": "2", "content": "Auth", "status": "in_progress" },
                { "id": "3", "content": "Skip", "status": "cancelled" }
            ]
        });
        let events = cursor_extension_events("cursor/update_todos", &todos);
        let UnifiedAgentEvent::TodoWrite { todos } = &events[0] else {
            panic!("expected TodoWrite");
        };
        assert_eq!(todos["todos"][2]["status"], json!("completed"));

        let task = json!({
            "toolCallId": "call_126",
            "description": "Explore codebase",
            "prompt": "Find auth",
            "subagentType": "explore"
        });
        let events = cursor_extension_events("cursor/task", &task);
        assert!(matches!(
            &events[0],
            UnifiedAgentEvent::SubagentProgress { task_id, preview, .. }
                if task_id == "call_126" && preview == "Explore codebase"
        ));

        let image = json!({
            "toolCallId": "call_127",
            "description": "icon",
            "filePath": "/tmp/icon.png"
        });
        let events = cursor_extension_events("cursor/generate_image", &image);
        assert!(events.iter().any(|event| matches!(
            event,
            UnifiedAgentEvent::ToolUse { name, .. } if name == "image_generation"
        )));
        assert!(events.iter().any(|event| matches!(
            event,
            UnifiedAgentEvent::ToolResult { content, .. } if content == "/tmp/icon.png"
        )));
        assert!(cursor_extension_is_blocking("cursor/ask_question"));
        assert!(cursor_extension_is_blocking("cursor/create_plan"));
        assert!(cursor_extension_is_blocking("elicitation/create"));
        assert!(!cursor_extension_is_blocking("cursor/update_todos"));
        assert_eq!(
            cursor_decision_result(
                "cursor/create_plan",
                &ApprovalDecision {
                    interaction_id: "1".to_string(),
                    approved: true,
                    updated_input: None,
                    set_permission_mode: None,
                    updated_permissions: None,
                    always: false,
                }
            ),
            json!({ "outcome": { "outcome": "accepted" } })
        );
        assert_eq!(
            unknown_blocking_rpc_result(),
            json!({ "outcome": { "outcome": "cancelled" } })
        );
        assert_eq!(
            cursor_decision_result(
                "elicitation/create",
                &ApprovalDecision {
                    interaction_id: "e1".to_string(),
                    approved: true,
                    updated_input: Some(json!({
                        "action": "accept",
                        "content": { "environment": "production" }
                    })),
                    set_permission_mode: None,
                    updated_permissions: None,
                    always: false,
                }
            ),
            json!({
                "action": "accept",
                "content": { "environment": "production" }
            })
        );
        assert_eq!(
            host_request_declined_result("elicitation/create"),
            json!({ "action": "decline" })
        );
        assert_eq!(
            host_request_cancelled_result("elicitation/create"),
            json!({ "action": "cancel" })
        );
    }

    #[test]
    fn session_load_params_carry_session_id_and_cwd() {
        let params = build_session_load_params(Path::new("/mnt/e/proj"), "sess-1", &[], None);
        assert_eq!(params["sessionId"], json!("sess-1"));
        assert_eq!(params["cwd"], json!("/mnt/e/proj"));
        assert_eq!(params["mcpServers"], json!([]));
        assert!(params.get("additionalDirectories").is_none());
    }

    #[test]
    fn kivio_mcp_uses_http_or_stdio_on_native_acp() {
        let mcp = Some(("http://127.0.0.1:1234/mcp", "Bearer test"));
        let capable = json!({"agentCapabilities":{"mcpCapabilities":{"http":true}}});
        for (init, http) in [
            (capable.clone(), true),
            (
                json!({"agentCapabilities":{"mcpCapabilities":{"http":false}}}),
                false,
            ),
            (json!({}), false),
        ] {
            let accepted = kivio_mcp_servers(&init, mcp).unwrap();
            let new = build_session_new_params(Path::new("/project"), &accepted, None);
            let load = build_session_load_params(Path::new("/project"), "session", &accepted, None);
            assert_eq!(new["mcpServers"], load["mcpServers"]);
            assert_eq!(new["mcpServers"].as_array().unwrap().len(), 1);
            let server = &new["mcpServers"][0];
            if http {
                assert_eq!(
                    *server,
                    json!({
                        "type": "http", "name": "Kivio-server", "url": "http://127.0.0.1:1234/mcp",
                        "headers": [{"name": "Authorization", "value": "Bearer test"}]
                    })
                );
            } else {
                assert_eq!(server["name"], "Kivio-server");
                assert!(server.get("type").is_none());
                assert!(Path::new(server["command"].as_str().unwrap()).is_absolute());
                assert_eq!(server["args"], json!(["--kivio-acp-mcp-bridge"]));
                assert_eq!(
                    server["env"],
                    json!([
                        {"name": "KIVIO_ACP_MCP_URL", "value": "http://127.0.0.1:1234/mcp"},
                        {"name": "KIVIO_ACP_MCP_AUTHORIZATION", "value": "Bearer test"}
                    ])
                );
            }
        }
        assert!(kivio_mcp_servers(&capable, None).unwrap().is_empty());
    }

    #[test]
    fn session_new_attaches_native_meta_instructions_for_grok_and_antigravity() {
        let (grok_meta, grok_fallback) =
            acp_session_new_instructions_meta("grok", &json!({}), Some("  grok rules  "));
        assert_eq!(grok_meta, Some(json!({ "rules": "grok rules" })));
        assert!(grok_fallback.is_none());
        let params = build_session_new_params_with_meta(Path::new("/tmp"), &[], None, grok_meta);
        assert_eq!(params["_meta"]["rules"], json!("grok rules"));

        let agy_capable = json!({
            "agentCapabilities": {
                "_meta": {
                    "antigravity": { "systemPrompt": { "append": true } }
                }
            }
        });
        let (agy_meta, agy_fallback) = acp_session_new_instructions_meta(
            "antigravity",
            &agy_capable,
            Some("agy standing rules"),
        );
        assert_eq!(
            agy_meta,
            Some(json!({ "antigravity": { "systemPrompt": { "append": "agy standing rules" } } }))
        );
        assert!(agy_fallback.is_none());

        let (legacy_meta, legacy_fallback) = acp_session_new_instructions_meta(
            "antigravity",
            &json!({ "agentCapabilities": {} }),
            Some("agy standing rules"),
        );
        assert!(legacy_meta.is_none());
        assert_eq!(legacy_fallback.as_deref(), Some("agy standing rules"));

        let (other_meta, other_fallback) =
            acp_session_new_instructions_meta("opencode", &agy_capable, Some("rules"));
        assert!(other_meta.is_none());
        assert!(other_fallback.is_none());
    }

    #[test]
    fn session_new_omits_additional_directories_unless_advertised() {
        let params = build_session_new_params(Path::new("/tmp"), &[], None);
        assert!(params.get("additionalDirectories").is_none());
        let params = build_session_new_params(
            Path::new("/tmp"),
            &[],
            Some(&["/home/me/biz-a".to_string()]),
        );
        assert_eq!(params["additionalDirectories"], json!(["/home/me/biz-a"]));
        let params = build_session_new_params(Path::new("/tmp"), &[], Some(&[]));
        assert_eq!(params["additionalDirectories"], json!([]));
    }

    #[test]
    fn additional_directories_capability_reads_v1_and_v2() {
        assert!(agent_supports_additional_directories(&json!({
            "agentCapabilities": {
                "sessionCapabilities": { "additionalDirectories": true }
            }
        })));
        assert!(agent_supports_additional_directories(&json!({
            "capabilities": { "session": { "additionalDirectories": true } }
        })));
        assert!(!agent_supports_additional_directories(&json!({
            "agentCapabilities": { "loadSession": true }
        })));
        assert!(!agent_supports_additional_directories(&json!({})));
    }

    #[test]
    fn live_handshake_advertises_terminal_capability() {
        let params = acp_initialize_params(AcpClientMode::live("grok"));
        assert_eq!(params["clientCapabilities"]["terminal"], json!(true));
        assert!(params["clientCapabilities"]["elicitation"]["form"].is_object());
        assert_eq!(params["protocolVersion"], json!(ACP_PROTOCOL_VERSION));
        assert_eq!(params["clientInfo"]["name"], json!("kivio"));
        assert_eq!(params["clientInfo"]["title"], json!("Kivio"));
        assert_eq!(
            params["clientInfo"]["version"],
            json!(env!("CARGO_PKG_VERSION"))
        );
        let agy = acp_initialize_params(AcpClientMode::live("antigravity"));
        assert_eq!(
            agy["clientCapabilities"],
            json!({"terminal":false, "elicitation":{"form":{}}})
        );
        let probe = acp_initialize_params(AcpClientMode::Probe);
        assert_eq!(probe["clientCapabilities"]["terminal"], json!(false));
        assert!(probe["clientCapabilities"].get("elicitation").is_none());
    }

    #[test]
    fn missing_acp_session_is_recognized() {
        assert!(is_missing_acp_session_error(
            "session/load: Session not found"
        ));
        assert!(is_missing_acp_session_error("unknown session id"));
        assert!(!is_missing_acp_session_error("ACP handshake timeout"));
        assert!(!is_missing_acp_session_error("Method not found"));
        assert!(!is_missing_acp_session_error(
            "ACP agent exited during handshake"
        ));
        assert!(!is_missing_acp_session_error("ACP session exited mid-turn"));
    }

    /// kimi 的 ACP 确实暴露推理档位——`configOptions` 里 `id="thinking"` /
    /// `category="thought_level"`。此前发现侧完全没读，胶囊上没有档位可选。
    /// 样本为本机 `kimi acp` 的 session/new 原样输出。
    #[test]
    fn reasoning_options_come_from_config_options() {
        let result = json!({
            "sessionId": "s1",
            "configOptions": [
                { "type": "select", "id": "model", "category": "model",
                  "currentValue": "kimi-code/k3-256k",
                  "options": [{ "value": "kimi-code/k3", "name": "K3" }] },
                { "type": "select", "id": "thinking", "category": "thought_level",
                  "currentValue": "high",
                  "options": [
                    { "value": "low", "name": "Low" },
                    { "value": "high", "name": "High" },
                    { "value": "max", "name": "Max" }
                  ] },
                { "type": "select", "id": "mode", "category": "mode",
                  "currentValue": "default",
                  "options": [{ "value": "default", "name": "Default" }] }
            ]
        });
        let (options, current) = extract_acp_reasoning(&result);
        assert_eq!(
            options.iter().map(|o| o.id.as_str()).collect::<Vec<_>>(),
            vec!["low", "high", "max"]
        );
        assert_eq!(options[1].label, "High");
        assert_eq!(current.as_deref(), Some("high"));
    }

    /// kimi always_thinking 模型（K2.7 Coding）ACP 只给 `options:[{on,On}]`——不能当 effort 显示。
    #[test]
    fn reasoning_options_skip_boolean_on_only_toggle() {
        let result = json!({
            "configOptions": [
                { "type": "select", "id": "thinking", "category": "thought_level",
                  "currentValue": "on",
                  "options": [{ "value": "on", "name": "On" }] }
            ]
        });
        let (options, current) = extract_acp_reasoning(&result);
        assert!(
            options.is_empty(),
            "On-only 不应成为 effort 档位: {options:?}"
        );
        assert!(current.is_none(), "On 当前值也不该回填: {current:?}");
    }

    /// Grok 1.0.92 按降序上报 reasoning_effort（xhigh → high → medium → low），
    /// 并且 grok-4.7 / grok-4.5 各自支持不同档位。探测必须升序排列并按模型记录。
    #[test]
    fn grok_descending_efforts_are_sorted_ascending_and_mapped_per_model() {
        let result = json!({
            "models": {
                "currentModelId": "grok-4.7",
                "availableModels": [
                    {
                        "modelId": "grok-4.7",
                        "name": "Grok 4.7",
                        "_meta": {
                            "reasoningEfforts": [
                                { "id": "xhigh", "label": "Extra High", "default": false },
                                { "id": "high", "label": "High", "default": true },
                                { "id": "medium", "label": "Medium", "default": false },
                                { "id": "low", "label": "Low", "default": false }
                            ]
                        }
                    },
                    {
                        "modelId": "grok-4.5",
                        "name": "Grok 4.5",
                        "_meta": {
                            "reasoningEfforts": [
                                { "id": "high", "label": "High", "default": true },
                                { "id": "medium", "label": "Medium", "default": false },
                                { "id": "low", "label": "Low", "default": false }
                            ]
                        }
                    }
                ]
            },
            "configOptions": [
                {
                    "id": "reasoning_effort",
                    "category": "thought_level",
                    "currentValue": "high",
                    "options": [
                        { "value": "xhigh", "name": "Extra High" },
                        { "value": "high", "name": "High" },
                        { "value": "medium", "name": "Medium" },
                        { "value": "low", "name": "Low" }
                    ]
                }
            ]
        });
        let (options, current) = extract_acp_reasoning(&result);
        assert_eq!(
            options.iter().map(|o| o.id.as_str()).collect::<Vec<_>>(),
            vec!["low", "medium", "high", "xhigh"]
        );
        assert_eq!(current.as_deref(), Some("high"));

        let mut by_model = HashMap::new();
        extract_acp_reasoning_by_model(&result, &mut by_model);
        assert_eq!(
            by_model["grok-4.7"]
                .iter()
                .map(|o| o.id.as_str())
                .collect::<Vec<_>>(),
            vec!["low", "medium", "high", "xhigh"]
        );
        assert_eq!(
            by_model["grok-4.5"]
                .iter()
                .map(|o| o.id.as_str())
                .collect::<Vec<_>>(),
            vec!["low", "medium", "high"]
        );
    }

    #[test]
    fn reasoning_options_are_empty_when_the_cli_exposes_none() {
        // cursor/grok 那种只给 model+mode 的形态：不得凭空造出档位。
        let result = json!({
            "configOptions": [
                { "id": "model", "category": "model", "options": [] },
                { "id": "mode", "category": "mode", "options": [] }
            ]
        });
        let (options, current) = extract_acp_reasoning(&result);
        assert!(options.is_empty(), "不该造出档位：{options:?}");
        assert!(current.is_none());
    }

    #[test]
    fn reasoning_options_survive_a_missing_options_array() {
        // 结构变形（有 currentValue 但没 options 列表）时不 panic，当前值仍要能读出来。
        let result = json!({
            "configOptions": [
                { "id": "effort", "category": "reasoning", "currentValue": "medium" }
            ]
        });
        let (options, current) = extract_acp_reasoning(&result);
        assert!(options.is_empty());
        assert_eq!(current.as_deref(), Some("medium"));
    }

    #[test]
    fn acp_models_skip_banner_and_parse_json() {
        // 首行 banner（非 JSON）后跟 session/new 结果，仍应解析出模型。
        let lines = [
            "cursor-agent v1.2.3 starting…",
            "",
            r#"{"id":2,"result":{"models":{"availableModels":[{"modelId":"gpt-5","name":"GPT-5"},{"modelId":"o3"}]}}}"#,
        ];
        let models = collect_acp_models_from_lines(&lines).expect("models parsed past banner");
        assert!(models.iter().any(|m| m.id == "gpt-5"));
        assert!(models.iter().any(|m| m.id == "o3"));
        assert_eq!(models[0].id, "default");
    }

    #[test]
    fn acp_models_merge_async_session_update_push() {
        // session/new 结果给出一个模型，随后异步 session/update 推送更多模型 → 合并去重。
        let lines = [
            r#"{"id":2,"result":{"models":{"availableModels":[{"modelId":"gpt-5"}]}}}"#,
            r#"{"jsonrpc":"2.0","method":"session/update","params":{"update":{"configOptions":[{"id":"model","options":[{"value":"claude-sonnet","name":"Claude Sonnet"},{"value":"gpt-5"}]}]}}}"#,
        ];
        let models = collect_acp_models_from_lines(&lines).expect("merged models");
        assert!(models.iter().any(|m| m.id == "gpt-5"));
        assert!(models.iter().any(|m| m.id == "claude-sonnet"));
        // gpt-5 出现在两处，去重后仅一次。
        assert_eq!(models.iter().filter(|m| m.id == "gpt-5").count(), 1);
    }

    #[test]
    fn acp_models_default_slot_enriched_by_current_model_id() {
        // Grok can additionally send a picker without capacity, alongside the model metadata.
        for options in [
            json!([]),
            json!([{"id":"model","options":[{"value":"grok-4.5","name":"Grok 4.5"}]}]),
        ] {
            let frame = json!({"id":2,"result":{
                "sessionId":"s1","configOptions":options,
                "models":{"currentModelId":"grok-4.5","availableModels":[
                    {"modelId":"grok-4.5","name":"Grok 4.5","_meta":{"totalContextTokens":500000}}
                ]}
            }})
            .to_string();
            let models = collect_acp_models_from_lines(&[&frame]).expect("models");
            assert_eq!(models[0].id, "default");
            assert_eq!(models[0].label, "Default (Grok 4.5)");
            assert_eq!(models[0].context_window_tokens, Some(500_000));
            let real = models
                .iter()
                .find(|m| m.id == "grok-4.5")
                .expect("real model");
            assert_eq!(real.context_window_tokens, Some(500_000));
        }
    }

    #[test]
    fn acp_split_catalog_enriches_picker_and_current_model() {
        let picker = json!({"id":2,"result":{
            "models":{"currentModelId":"active"},
            "configOptions":[{"id":"model","options":[{"value":"active","name":"Picker label"}]}]
        }})
        .to_string();
        let metadata = json!({"method":"session/update","params":{"update":{
            "models":{"availableModels":[{"modelId":"active","_meta":{"totalContextTokens":64000}}]}
        }}})
        .to_string();
        for frames in [[picker.as_str(), metadata.as_str()], [&metadata, &picker]] {
            let models = collect_acp_models_from_lines(&frames).unwrap();
            assert_eq!(models.len(), 2);
            assert_eq!(models[0].context_window_tokens, Some(64_000));
            assert_eq!(models[1].context_window_tokens, Some(64_000));
            assert_eq!(models[0].label, "Default (Picker label)");
            assert_eq!(models[1].label, "Picker label (active)");
        }
    }

    #[test]
    fn acp_models_none_when_no_models_present() {
        let lines = [
            "banner line",
            r#"{"id":1,"result":{}}"#,
            r#"{"id":2,"result":{}}"#,
        ];
        assert!(collect_acp_models_from_lines(&lines).is_none());
    }

    #[test]
    fn acp_prompt_blocks_text_only_when_no_images() {
        let blocks = acp_prompt_blocks("hello", &[]);
        assert_eq!(blocks.len(), 1);
        assert_eq!(blocks[0], json!({ "type": "text", "text": "hello" }));
    }

    #[test]
    fn acp_prompt_blocks_appends_image_block() {
        let img = crate::external_agents::attachments::ImageBlock {
            data_base64: "AAAA".to_string(),
            mime: "image/png".to_string(),
            path: std::path::PathBuf::from("/tmp/a.png"),
        };
        let blocks = acp_prompt_blocks("look", std::slice::from_ref(&img));
        assert_eq!(blocks.len(), 2);
        assert_eq!(blocks[0]["type"], json!("text"));
        assert_eq!(
            blocks[1],
            json!({ "type": "image", "data": "AAAA", "mimeType": "image/png" })
        );
    }

    /// Live cross-turn continuity over ACP: connect once to `cursor-agent acp`, run two prompt
    /// turns on the SAME process, and confirm turn 2 recalls a fact from turn 1 — proving the ACP
    /// session persists between turns (Phase 2). Requires a logged-in `cursor-agent` + network.
    #[tokio::test]
    #[ignore = "requires live cursor-agent login + network"]
    async fn acp_persistent_session_remembers_across_turns() {
        use crate::external_agents::session::live::SessionCommand;
        use tokio::sync::{mpsc, oneshot};

        let bin = which_bin("cursor-agent").expect("cursor-agent on PATH");
        let cwd = std::env::temp_dir();
        let session = AcpSession::connect(
            "cursor",
            &bin,
            &["acp".to_string()],
            &cwd,
            None,
            None,
            None,
            None,
            None,
            &[],
        )
        .await
        .expect("connect cursor-agent acp");
        let sid = session.session_id().to_string();
        assert!(!sid.is_empty());
        let control = spawn_acp_session_actor(session);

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
            let mut drx = drx;
            loop {
                tokio::select! {
                    biased;
                    r = &mut drx => {
                        while let Ok(e) = erx.try_recv() {
                            if let UnifiedAgentEvent::TextDelta { delta } = e { text.push_str(&delta); }
                        }
                        r.unwrap().unwrap();
                        break;
                    }
                    ev = erx.recv() => {
                        if let Some(UnifiedAgentEvent::TextDelta { delta }) = ev { text.push_str(&delta); }
                    }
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
        eprintln!("acp turn2 reply: {t2:?}");
        assert!(
            t2.contains("42"),
            "turn 2 should recall 42 from turn 1, got: {t2:?}"
        );
        let _ = control.send(SessionCommand::Close).await;
    }

    fn which_bin(name: &str) -> Option<std::path::PathBuf> {
        let out = std::process::Command::new(if cfg!(windows) { "where" } else { "which" })
            .arg(name)
            .output()
            .ok()?;
        if !out.status.success() {
            return None;
        }
        let stdout = String::from_utf8_lossy(&out.stdout);
        let candidates: Vec<std::path::PathBuf> = stdout
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .map(std::path::PathBuf::from)
            .filter(|path| path.is_file())
            .collect();
        if cfg!(windows) {
            if let Some(exe) = candidates.iter().find(|path| {
                path.extension()
                    .and_then(|ext| ext.to_str())
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"))
            }) {
                return Some(exe.clone());
            }
        }
        candidates.into_iter().next()
    }

    #[test]
    fn grok_kivio_dispatcher_returns_the_nested_mcp_output() {
        let text = r#"{"created":{"id":"fixture-saved","nextRunAt":"09:00"}}"#;
        for (server, tool_name, expected) in [
            ("Kivio-server", "tool_call", text),
            (
                "Kivio-server",
                "html_render",
                "Rendered page htmlrender-12345678-1234-4234-8234-123456789abc.",
            ),
            ("calendar", "tool_call", "tool"),
            ("calendar", "html_render", "tool"),
        ] {
            let body = if tool_name == "html_render" {
                "Rendered page htmlrender-12345678-1234-4234-8234-123456789abc."
            } else {
                text
            };
            let update = json!({"sessionUpdate":"tool_call_update","toolCallId":"call_2","status":"completed",
                "rawOutput":{"type":"MCP","tool_name":tool_name,"server_name":server,"output":{"OkayOutput":body}}});
            let mut events = Vec::new();
            apply_acp_session_update(
                update.as_object().unwrap(),
                &mut HashSet::new(),
                &mut |event| events.push(event),
            );
            assert!(
                matches!(events.last(), Some(UnifiedAgentEvent::ToolResult { content, is_error:false, .. }) if content == expected),
                "server={server} tool_name={tool_name} events={events:?}"
            );
        }
    }

    #[test]
    fn apply_acp_session_update_emits_tool_use_and_result() {
        let started = serde_json::Map::from_iter([
            ("sessionUpdate".to_string(), json!("tool_call")),
            ("toolCallId".to_string(), json!("acp-1")),
            ("title".to_string(), json!("Write")),
        ]);
        let finished = serde_json::Map::from_iter([
            ("sessionUpdate".to_string(), json!("tool_call_update")),
            ("toolCallId".to_string(), json!("acp-1")),
            ("title".to_string(), json!("Write")),
            ("status".to_string(), json!("completed")),
            ("content".to_string(), json!("done")),
        ]);
        let mut emitted = HashSet::new();
        let mut events = Vec::new();
        assert!(apply_acp_session_update(
            &started,
            &mut emitted,
            &mut |event| {
                events.push(event);
            }
        ));
        assert!(apply_acp_session_update(
            &finished,
            &mut emitted,
            &mut |event| {
                events.push(event);
            }
        ));
        assert!(events.iter().any(|event| matches!(
            event,
            UnifiedAgentEvent::ToolUse { id, name, .. } if id == "acp-1" && name == "Write"
        )));
        assert!(events.iter().any(|event| matches!(
            event,
            UnifiedAgentEvent::ToolResult { tool_use_id, content, is_error, .. }
                if tool_use_id == "acp-1" && content == "done" && !*is_error
        )));
    }

    #[test]
    fn acp_forwards_late_render_input_before_its_terminal_result() {
        let mut emitted = HashSet::new();
        let mut events = Vec::new();
        for update in [
            json!({"sessionUpdate": "tool_call", "toolCallId": "a", "title": "tool"}),
            json!({"sessionUpdate": "tool_call_update", "toolCallId": "a",
                "title": "Call html_render", "rawInput": {"title": "Chart"},
                "status": "completed", "content": "published"}),
        ] {
            apply_acp_session_update(update.as_object().unwrap(), &mut emitted, &mut |event| {
                events.push(event)
            });
        }
        assert!(matches!(events.as_slice(), [
            UnifiedAgentEvent::ToolUse { .. },
            UnifiedAgentEvent::ToolUse { name, input, .. },
            UnifiedAgentEvent::ToolResult { is_error: false, .. }
        ] if name == "Call html_render" && input["rawInput"]["title"] == "Chart"));
    }

    #[test]
    fn acp_subagent_receipt_forwards_metadata_before_result() {
        let mut emitted = HashSet::new();
        let mut events = Vec::new();
        for update in [
            json!({"sessionUpdate": "tool_call", "toolCallId": "worker", "name": "subagent",
                "title": "subagent", "kind": "think", "rawInput": {}}),
            json!({"sessionUpdate": "tool_call_update", "toolCallId": "worker", "kind": "think",
                "rawInput": {"description": "Inspect source", "prompt": "Read code", "agent": "explore"}}),
            json!({"sessionUpdate": "tool_call_update", "toolCallId": "worker", "status": "completed",
                "content": [{"type": "content", "content": {"type": "text", "text": "Background receipt"}}],
                "rawOutput": {"metadata": {"sessionID": "child", "status": "running"}}}),
        ] {
            apply_acp_session_update(update.as_object().unwrap(), &mut emitted, &mut |event| {
                events.push(event)
            });
        }
        assert!(matches!(events.as_slice(), [
            UnifiedAgentEvent::ToolUse { id, .. },
            UnifiedAgentEvent::ToolUse { input, .. },
            UnifiedAgentEvent::ToolUse { input: receipt, .. },
            UnifiedAgentEvent::ToolResult { tool_use_id, content, is_error: false, .. },
        ] if id == "worker" && tool_use_id == id
            && input["rawInput"]["agent"] == "explore"
            && receipt["rawOutput"]["metadata"]["status"] == "running"
            && content == "Background receipt"));
    }

    #[test]
    fn acp_forwards_programmatic_name_even_with_a_different_title() {
        let mut emitted = HashSet::new();
        let mut events = Vec::new();
        for update in [
            json!({"sessionUpdate": "tool_call", "toolCallId": "a",
                "title": "Rendering chart", "rawInput": {"title": "Chart"}}),
            json!({"sessionUpdate": "tool_call_update", "toolCallId": "a",
                "title": "Rendering chart", "name": "kivio/html_render",
                "rawInput": null, "status": "completed", "content": "published"}),
        ] {
            apply_acp_session_update(update.as_object().unwrap(), &mut emitted, &mut |event| {
                events.push(event)
            });
        }
        assert!(matches!(events.as_slice(), [
            UnifiedAgentEvent::ToolUse { .. },
            UnifiedAgentEvent::ToolUse { name, input, .. },
            UnifiedAgentEvent::ToolResult { is_error: false, .. }
        ] if name == "Rendering chart" && input["name"] == "kivio/html_render"));
    }

    #[test]
    fn acp_in_progress_tool_updates_emit_snapshots_without_completing() {
        let mut emitted = HashSet::new();
        let mut events = Vec::new();
        for update in [
            json!({
                "sessionUpdate": "tool_call_update", "toolCallId": "acp-1",
                "title": "Bash", "status": "in_progress",
                "content": [{"type": "content", "content": {"type": "text", "text": "first"}}]
            }),
            json!({
                "sessionUpdate": "tool_call_update", "toolCallId": "acp-1",
                "status": "in_progress", "output": "first\nsecond"
            }),
            json!({
                "sessionUpdate": "tool_call_update", "toolCallId": "acp-1",
                "result": "first\nsecond\nthird"
            }),
            json!({
                "sessionUpdate": "tool_call_update", "toolCallId": "acp-1",
                "status": "in_progress", "content": ""
            }),
            json!({
                "sessionUpdate": "tool_call_update", "toolCallId": "acp-1",
                "content": [{"type": "diff", "path": "file", "newText": "ignore"}]
            }),
            json!({
                "sessionUpdate": "tool_call_update", "toolCallId": "acp-1"
            }),
        ] {
            assert!(apply_acp_session_update(
                update.as_object().unwrap(),
                &mut emitted,
                &mut |event| events.push(event),
            ));
        }
        assert!(matches!(
            events.as_slice(),
            [
                UnifiedAgentEvent::ToolUse { id, name, .. },
                UnifiedAgentEvent::ToolPartialOutput { tool_use_id: id1, output: first },
                UnifiedAgentEvent::ToolPartialOutput { tool_use_id: id2, output: second },
                UnifiedAgentEvent::ToolPartialOutput { tool_use_id: id3, output: third },
                UnifiedAgentEvent::ToolUse { id: diff_id, input: diff_update, .. },
            ] if id == "acp-1" && name == "Bash"
                && id1 == "acp-1" && first == "first"
                && id2 == "acp-1" && second == "first\nsecond"
                && id3 == "acp-1" && third == "first\nsecond\nthird"
                && diff_id == "acp-1" && diff_update["content"][0]["path"] == "file"
        ));
        let finished = json!({
            "sessionUpdate": "tool_call_update", "toolCallId": "acp-1",
            "status": "completed", "result": "done"
        });
        assert!(apply_acp_session_update(
            finished.as_object().unwrap(),
            &mut emitted,
            &mut |event| events.push(event),
        ));
        assert!(matches!(
            events.last(),
            Some(UnifiedAgentEvent::ToolResult { tool_use_id, content, is_error, .. })
                if tool_use_id == "acp-1" && content == "done" && !*is_error
        ));
    }

    #[test]
    fn acp_in_progress_tool_update_resolves_terminal_output() {
        let mut host = AcpTerminalHost::new(std::env::temp_dir());
        host.seed_output("term_1", "current output");
        let update = json!({
            "sessionUpdate": "tool_call_update", "toolCallId": "bash-1",
            "status": "in_progress", "content": [
                {"type": "terminal", "terminalId": "term_1"},
                {"type": "diff", "path": "file", "newText": "ignore"}
            ]
        });
        let mut events = Vec::new();
        assert!(apply_acp_session_update_ex(
            update.as_object().unwrap(),
            &mut HashSet::new(),
            Some(&host),
            &mut |event| events.push(event),
        ));
        assert!(matches!(
            events.as_slice(),
            [
                UnifiedAgentEvent::ToolUse { id, .. },
                UnifiedAgentEvent::ToolPartialOutput { tool_use_id, output }
            ] if id == "bash-1" && tool_use_id == "bash-1" && output == "current output"
        ));
    }

    #[test]
    fn flatten_acp_tool_content_prefers_text_blocks_over_json() {
        assert_eq!(
            flatten_acp_tool_blocks(
                &json!([{
                    "type": "content",
                    "content": { "type": "text", "text": "hello" }
                }]),
                None
            ),
            "hello"
        );
        assert_eq!(
            flatten_acp_tool_blocks(
                &json!([{
                    "type": "terminal",
                    "terminalId": "term_missing"
                }]),
                None
            ),
            ""
        );
    }

    #[test]
    fn flatten_acp_tool_content_resolves_terminal_output() {
        let mut host = AcpTerminalHost::new(std::env::temp_dir());
        host.seed_output("term_1", "KIVIO_ACP_TERMINAL_OK\n");
        let finished = serde_json::Map::from_iter([
            ("sessionUpdate".to_string(), json!("tool_call_update")),
            ("toolCallId".to_string(), json!("bash-1")),
            ("title".to_string(), json!("Bash")),
            ("status".to_string(), json!("completed")),
            (
                "content".to_string(),
                json!([{ "type": "terminal", "terminalId": "term_1" }]),
            ),
        ]);
        let mut emitted = HashSet::new();
        let mut events = Vec::new();
        assert!(apply_acp_session_update_ex(
            &finished,
            &mut emitted,
            Some(&host),
            &mut |event| events.push(event),
        ));
        assert!(events.iter().any(|event| matches!(
            event,
            UnifiedAgentEvent::ToolResult { tool_use_id, content, is_error, .. }
                if tool_use_id == "bash-1"
                    && content.contains("KIVIO_ACP_TERMINAL_OK")
                    && !*is_error
        )));
    }

    #[test]
    fn kimi_glob_policy_error_is_explained() {
        let finished = serde_json::Map::from_iter([
            ("sessionUpdate".to_string(), json!("tool_call_update")),
            ("toolCallId".to_string(), json!("glob-1")),
            ("title".to_string(), json!("Glob")),
            ("status".to_string(), json!("failed")),
            (
                "content".to_string(),
                json!([{
                    "type": "content",
                    "content": {
                        "type": "text",
                        "text": "ACP runtime only supports interactive Bash tool processes"
                    }
                }]),
            ),
        ]);
        let mut emitted = HashSet::new();
        let mut events = Vec::new();
        assert!(apply_acp_session_update(
            &finished,
            &mut emitted,
            &mut |event| events.push(event),
        ));
        let content = events.iter().find_map(|event| match event {
            UnifiedAgentEvent::ToolResult {
                tool_use_id,
                content,
                is_error,
                ..
            } if tool_use_id == "glob-1" && *is_error => Some(content.clone()),
            _ => None,
        });
        let content = content.expect("failed Glob result");
        assert!(
            content.contains("不会把 Glob/Grep 交给宿主"),
            "content={content}"
        );
        assert!(content.contains("ACP runtime only supports interactive Bash tool processes"));
    }

    #[test]
    fn explain_acp_agent_policy_error_is_idempotent() {
        let once = explain_acp_agent_policy_error(
            "ACP runtime only supports interactive Bash tool processes",
        );
        assert_eq!(explain_acp_agent_policy_error(&once), once);
        assert_eq!(
            explain_acp_agent_policy_error("normal output".to_string()),
            "normal output"
        );
    }

    // ---- AcpTextAssembler / shared update-dedup (Step 2) ----

    fn msg_chunk(text: &str) -> serde_json::Map<String, Value> {
        serde_json::Map::from_iter([
            ("sessionUpdate".to_string(), json!("agent_message_chunk")),
            ("content".to_string(), json!({ "text": text })),
        ])
    }

    fn thought_chunk(text: &str) -> serde_json::Map<String, Value> {
        serde_json::Map::from_iter([
            ("sessionUpdate".to_string(), json!("agent_thought_chunk")),
            ("content".to_string(), json!({ "text": text })),
        ])
    }

    fn tool_call_update(id: &str) -> serde_json::Map<String, Value> {
        serde_json::Map::from_iter([
            ("sessionUpdate".to_string(), json!("tool_call")),
            ("toolCallId".to_string(), json!(id)),
            ("title".to_string(), json!("Write")),
        ])
    }

    fn run_updates(updates: &[serde_json::Map<String, Value>]) -> (String, Vec<UnifiedAgentEvent>) {
        let mut state = AcpUpdateState::default();
        let mut events = Vec::new();
        for u in updates {
            acp_apply_session_update(u, &mut state, &mut |e| events.push(e));
        }
        let text: String = events
            .iter()
            .filter_map(|e| match e {
                UnifiedAgentEvent::TextDelta { delta } => Some(delta.as_str()),
                _ => None,
            })
            .collect();
        (text, events)
    }

    #[test]
    fn opencode_child_updates_stay_with_their_exact_parent_tool() {
        let child = |id: &str, mut update: Value| {
            update["_meta"] =
                json!({"opencode/child-session": {"id": id, "parentID": "root", "depth": 1}});
            update.as_object().unwrap().clone()
        };
        let finish = |id: &str, session: &str| {
            json!({
                "sessionUpdate": "tool_call_update", "toolCallId": id, "status": "completed",
                "rawOutput": {"metadata": {"sessionID": session, "status": "completed"}},
                "content": [{"type": "content", "content": {"type": "text", "text": "done"}}]
            })
            .as_object()
            .unwrap()
            .clone()
        };
        let (text, events) = run_updates(&[
            msg_chunk("Root"),
            tool_call_update("task-a"),
            tool_call_update("task-b"),
            child(
                "a",
                json!({"sessionUpdate":"agent_thought_chunk", "content":{"text":"private thought"}}),
            ),
            child(
                "a",
                json!({"sessionUpdate":"tool_call", "toolCallId":"a:read", "title":"Read A"}),
            ),
            child(
                "b",
                json!({"sessionUpdate":"agent_message_chunk", "content":{"text":"Answer B"}}),
            ),
            child(
                "a",
                json!({"sessionUpdate":"agent_message_chunk", "content":{"text":"Answer A"}}),
            ),
            child("a", json!({"sessionUpdate":"plan", "entries":[]})),
            finish("task-b", "b"),
            finish("task-a", "a"),
            child(
                "a",
                json!({"sessionUpdate":"agent_message_chunk", "content":{"text":"late"}}),
            ),
            msg_chunk("Summary"),
        ]);
        assert_eq!(text, "RootSummary");
        assert!(!events.iter().any(|e| matches!(
            e,
            UnifiedAgentEvent::ThinkingDelta { .. } | UnifiedAgentEvent::TodoWrite { .. }
        )));
        let tools: Vec<_> = events
            .iter()
            .filter_map(|e| match e {
                UnifiedAgentEvent::ToolUse { id, .. } => Some(id.as_str()),
                _ => None,
            })
            .collect();
        assert!(tools.iter().all(|id| *id == "task-a" || *id == "task-b"));
        let progress: Vec<_> = events
            .iter()
            .filter_map(|e| match e {
                UnifiedAgentEvent::SubagentProgress {
                    task_id,
                    preview,
                    steps,
                    ..
                } => Some((task_id.as_str(), preview.as_str(), steps.clone())),
                _ => None,
            })
            .collect();
        assert_eq!(
            progress,
            vec![
                ("task-b", "Answer B", vec![]),
                ("task-a", "Answer A", vec!["Read A".to_string()])
            ]
        );
        for id in ["task-a", "task-b"] {
            let progress_at = events.iter().position(|e| matches!(e, UnifiedAgentEvent::SubagentProgress { task_id, .. } if task_id == id)).unwrap();
            let result_at = events.iter().position(|e| matches!(e, UnifiedAgentEvent::ToolResult { tool_use_id, .. } if tool_use_id == id)).unwrap();
            assert!(progress_at < result_at);
        }
    }

    #[test]
    fn opencode_child_progress_waits_for_tool_creation_and_ignores_malformed_metadata() {
        let child = |text: &str| {
            json!({"sessionUpdate":"agent_message_chunk", "content":{"text":text},
            "_meta":{"opencode/child-session":{"id":"child"}}})
            .as_object()
            .unwrap()
            .clone()
        };
        let link = |status: &str| {
            json!({"sessionUpdate":"tool_call_update", "toolCallId":"task", "status":"completed",
            "rawOutput":{"metadata":{"sessionID":"child", "status":status}}})
            .as_object()
            .unwrap()
            .clone()
        };
        let (text, events) = run_updates(&[
            child("A"),
            link("running"),
            child("AB"),
            link("completed"),
            child("late"),
            json!({"sessionUpdate":"agent_message_chunk", "content":{"text":"malformed child"},
                "_meta":{"opencode/child-session":null}})
            .as_object()
            .unwrap()
            .clone(),
        ]);
        assert!(text.is_empty());
        assert!(matches!(events[0], UnifiedAgentEvent::ToolUse { .. }));
        let previews: Vec<_> = events
            .iter()
            .filter_map(|event| match event {
                UnifiedAgentEvent::SubagentProgress {
                    task_id, preview, ..
                } => {
                    assert_eq!(task_id, "task");
                    Some(preview.as_str())
                }
                _ => None,
            })
            .collect();
        assert_eq!(previews, ["A", "AB", "AB"]);
        assert!(matches!(
            events.last(),
            Some(UnifiedAgentEvent::ToolResult { .. })
        ));
    }

    #[test]
    fn acp_plan_updates_are_not_text_or_thought_boundaries() {
        for update in [
            json!({"sessionUpdate": "plan", "entries": []}),
            json!({"sessionUpdate": "plan_update", "plan": {"type": "items", "entries": []}}),
            json!({"sessionUpdate": "plan_update", "plan": {"type": "markdown", "content": "plan"}}),
            json!({"sessionUpdate": "plan_removed", "planId": "plan-1"}),
        ] {
            let update = update.as_object().unwrap().clone();
            let (text, _) = run_updates(&[
                msg_chunk("abc"),
                update.clone(),
                msg_chunk("xyz"),
                msg_chunk("abcxyzEND"),
            ]);
            assert_eq!(text, "abcxyzEND");
            let (_, events) = run_updates(&[
                thought_chunk("abc"),
                update,
                thought_chunk("xyz"),
                thought_chunk("abcxyzEND"),
            ]);
            let thought: String = events
                .iter()
                .filter_map(|event| match event {
                    UnifiedAgentEvent::ThinkingDelta { delta } => Some(delta.as_str()),
                    _ => None,
                })
                .collect();
            assert_eq!(thought, "abcxyzEND");
        }
    }

    #[test]
    fn assembler_trims_per_message_accumulated_snapshots() {
        let mut a = AcpTextAssembler::default();
        assert_eq!(a.push_chunk("Hel"), Some("Hel".to_string()));
        assert_eq!(a.push_chunk("Hello"), Some("lo".to_string()));
        // 重复快照无新增内容。
        assert_eq!(a.push_chunk("Hello"), None);
    }

    #[test]
    fn driver_incremental_no_duplication() {
        let (text, _) = run_updates(&[msg_chunk("Hello"), msg_chunk(" there")]);
        assert_eq!(text, "Hello there");
    }

    #[test]
    fn driver_per_message_snapshots_with_tool_call_no_dup() {
        // msg1 按消息累积 → tool_call(边界)→ msg2 按消息累积。
        let (text, events) = run_updates(&[
            msg_chunk("Loo"),
            msg_chunk("Looking"),
            tool_call_update("t1"),
            msg_chunk("Don"),
            msg_chunk("Done"),
        ]);
        assert_eq!(text, "LookingDone");
        assert_eq!(
            events
                .iter()
                .filter(|e| matches!(e, UnifiedAgentEvent::ToolUse { .. }))
                .count(),
            1
        );
    }

    #[test]
    fn driver_whole_turn_snapshots_with_tool_call_no_dup_no_loss() {
        // 整轮累积:tool_call 后的快照仍以前一段正文为前缀,只应发出新尾巴。
        let (text, _) = run_updates(&[
            msg_chunk("Looking"),
            tool_call_update("t1"),
            msg_chunk("LookingDone"),
        ]);
        assert_eq!(text, "LookingDone");
    }

    #[test]
    fn driver_thought_then_message_are_separate_streams() {
        // 思考块与正文块互为边界,各自独立累积,互不裁剪对方内容。
        let (text, events) = run_updates(&[thought_chunk("plan"), msg_chunk("plan answer")]);
        // 正文以 "plan answer" 起头,思考游标不影响正文;正文应完整发出。
        assert_eq!(text, "plan answer");
        assert!(events
            .iter()
            .any(|e| matches!(e, UnifiedAgentEvent::ThinkingDelta { delta } if delta == "plan")));
    }

    // ---- ACP usage：usage_update（官方 RFD）与 PromptResponse.usage ----

    fn usage_update(fields: Value) -> serde_json::Map<String, Value> {
        let mut map =
            serde_json::Map::from_iter([("sessionUpdate".to_string(), json!("usage_update"))]);
        if let Some(obj) = fields.as_object() {
            for (k, v) in obj {
                map.insert(k.clone(), v.clone());
            }
        }
        map
    }

    #[test]
    fn usage_update_tolerates_missing_fields() {
        let only_used = usage_update(json!({ "used": 42 }));
        let parsed = parse_acp_usage_update(&only_used).expect("只有 used 也该解析");
        assert_eq!(parsed.input_tokens, None);
        assert_eq!(parsed.total_tokens, None);
        assert_eq!(parsed.context_tokens, Some(42));
        assert_eq!(parsed.context_window_tokens, None);

        let only_size = usage_update(json!({ "size": 262144 }));
        let parsed = parse_acp_usage_update(&only_size).expect("只有 size 也该解析");
        assert_eq!(parsed.input_tokens, None);
        assert_eq!(parsed.total_tokens, None);
        assert_eq!(parsed.context_tokens, None);
        assert_eq!(parsed.context_window_tokens, Some(262_144));

        let zero = parse_acp_usage_update(&usage_update(json!({ "used": 0 }))).unwrap();
        assert_eq!(zero.context_tokens, Some(0));
        assert_eq!(zero.input_tokens, None);

        // 两个都缺 → None，不 panic。
        assert!(parse_acp_usage_update(&usage_update(json!({}))).is_none());
        // 非数值/负数等异常形态也不得 panic。
        assert!(
            parse_acp_usage_update(&usage_update(json!({ "used": "many", "size": -1 }))).is_none()
        );
    }

    #[test]
    fn driver_emits_usage_event_for_usage_update() {
        let (_, events) = run_updates(&[usage_update(json!({ "used": 13477, "size": 200000 }))]);
        assert!(events.iter().any(|e| matches!(
            e,
            UnifiedAgentEvent::Usage { usage }
                if usage.input_tokens.is_none()
                    && usage.total_tokens.is_none()
                    && usage.context_tokens == Some(13_477)
                    && usage.context_window_tokens == Some(200_000)
        )));
    }

    #[test]
    fn usage_update_between_chunks_never_duplicates_text() {
        // 若 usage_update 被当成边界，游标会在下一条不同前缀的 chunk 处被清空，
        // 之后到来的整轮累积快照就不再以游标为前缀 → 整段正文重发一遍。
        let (text, _) = run_updates(&[
            msg_chunk("abc"),
            usage_update(json!({ "used": 100, "size": 200000 })),
            msg_chunk("xyz"),
            msg_chunk("abcxyzEND"),
        ]);
        assert_eq!(text, "abcxyzEND", "usage_update 不得重置正文游标");
    }

    #[test]
    fn usage_update_between_chunks_never_duplicates_thought() {
        let mut state = AcpUpdateState::default();
        let mut events = Vec::new();
        for u in [
            thought_chunk("abc"),
            usage_update(json!({ "used": 100 })),
            thought_chunk("xyz"),
            thought_chunk("abcxyzEND"),
        ] {
            acp_apply_session_update(&u, &mut state, &mut |e| events.push(e));
        }
        let thoughts: String = events
            .iter()
            .filter_map(|e| match e {
                UnifiedAgentEvent::ThinkingDelta { delta } => Some(delta.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(thoughts, "abcxyzEND", "usage_update 不得重置思考游标");
        // 用量事件仍要发出来。
        assert!(events
            .iter()
            .any(|e| matches!(e, UnifiedAgentEvent::Usage { .. })));
    }

    #[test]
    fn shared_update_mapper_also_emits_context_only_usage() {
        let update = usage_update(json!({ "used": 13477, "size": 200000 }));
        let mut emitted = HashSet::new();
        let mut events = Vec::new();
        assert!(apply_acp_session_update(&update, &mut emitted, &mut |e| {
            events.push(e);
        }));
        assert!(events.iter().any(|e| matches!(
            e,
            UnifiedAgentEvent::Usage { usage }
                if usage.input_tokens.is_none()
                    && usage.total_tokens.is_none()
                    && usage.context_tokens == Some(13_477)
                    && usage.context_window_tokens == Some(200_000)
        )));
    }

    #[test]
    fn prompt_response_usage_counts_cache_and_thought_tokens() {
        // opencode 本机实测样本；11685 + 4 + 11 + 1792 = 13492 = 其自报的 totalTokens。
        let usage = format_acp_usage(&json!({
            "inputTokens": 11685,
            "outputTokens": 4,
            "totalTokens": 13492,
            "thoughtTokens": 11,
            "cachedReadTokens": 1792
        }))
        .expect("有非零字段应产出用量");
        assert_eq!(usage.input_tokens, Some(11_685));
        assert_eq!(usage.output_tokens, Some(4));
        assert_eq!(usage.cached_input_tokens, Some(1_792));
        assert_eq!(usage.reasoning_tokens, Some(11));
        assert_eq!(usage.total_tokens, Some(13_492));
        // PromptResponse.usage 不带窗口——留 None 交给 run.rs 的窗口粘滞。
        assert_eq!(usage.context_window_tokens, None);
        assert_eq!(usage.context_tokens, None);
    }

    /// hermes 0.21.3 本机实测（2026-10-13，`openai-codex:gpt-6.1-sol` 经 chatgpt codex 代理）：
    /// 它的 `inputTokens` 是**全量 prompt（已含 cache）**、`cachedReadTokens ⊆ inputTokens`
    /// （OpenAI 口径，对账：其 state.db 累计非缓存 21448 + cache 175616 = 197064 = inputTokens）。
    /// 按「四项并列」累加会把 cache 双算成 373155（实机用量条 74.6%，真实 39.5%）。
    /// 与 grok `_meta` 路同理：CLI 自报了 `totalTokens` 就信它，不自己按分量猜口径。
    #[test]
    fn prompt_response_usage_trusts_cli_reported_total() {
        let usage = format_acp_usage(&json!({
            "inputTokens": 197064, "outputTokens": 466, "totalTokens": 197530,
            "thoughtTokens": 9, "cachedReadTokens": 175616
        }))
        .expect("hermes 上报的是真实用量");
        assert_eq!(
            usage.total_tokens,
            Some(197_530),
            "总量口径归 CLI 自报，不再按并列分量累加"
        );
        // 分量照实记录，成本面板还要用。
        assert_eq!(usage.input_tokens, Some(197_064));
        assert_eq!(usage.cached_input_tokens, Some(175_616));
        assert_eq!(usage.reasoning_tokens, Some(9));
    }

    #[test]
    fn prompt_response_usage_counts_cache_write() {
        let usage = format_acp_usage(&json!({ "cachedWriteTokens": 4096 }))
            .expect("只有 cache write 也是真实占用");
        assert_eq!(usage.cache_creation_input_tokens, Some(4_096));
        assert_eq!(usage.total_tokens, Some(4_096));
    }

    #[test]
    fn prompt_response_usage_is_none_when_empty_or_all_zero() {
        // ACP 标记 UNSTABLE，缺失/全零一律 None（不得报错，也不得造出 0 用量覆盖真实值）。
        assert!(format_acp_usage(&json!({})).is_none());
        assert!(format_acp_usage(&json!({
            "inputTokens": 0, "outputTokens": 0,
            "cachedReadTokens": 0, "cachedWriteTokens": 0, "thoughtTokens": 0
        }))
        .is_none());
    }

    /// grok 0.2.114 本机实测原文（2026-07-30）：`result` 里**没有** `usage`，用量全在 `_meta`。
    #[test]
    fn prompt_result_reads_grok_meta_usage() {
        let result = json!({
            "stopReason": "end_turn",
            "_meta": {
                "sessionId": "019fb3a1-b5d8-7a30-9a49-56c47a1c8df6",
                "totalTokens": 14893, "modelId": "grok-4.5",
                "inputTokens": 14870, "outputTokens": 23,
                "cachedReadTokens": 128, "reasoningTokens": 21,
                "usage": { "inputTokens": 14870, "outputTokens": 23, "totalTokens": 14893,
                           "cachedReadTokens": 128, "reasoningTokens": 21, "numTurns": 1 }
            }
        });
        let usage = usage_from_prompt_result(&result, None).expect("grok 的 _meta 必须被读到");
        // 信 grok 自报的 total：它的 cachedRead ⊆ input（14870 + 23 = 14893），
        // 按 opencode 那套并列口径累加会变成 15021（cache 双算）。
        assert_eq!(usage.total_tokens, Some(14_893));
        assert_eq!(usage.input_tokens, Some(14_870));
        assert_eq!(usage.cached_input_tokens, Some(128));
        assert_eq!(usage.context_tokens, Some(14_893));
    }

    /// grok 在每个 prompt 返回累计计费，顶层仍是末次模型请求的上下文。
    #[test]
    fn prompt_result_bills_grok_whole_turn_and_reports_last_request_context() {
        let previous = json!({
            "_meta": { "totalTokens": 22212, "usage": {
                "inputTokens": 22168, "outputTokens": 36, "totalTokens": 22204
            }}
        });
        let previous_usage = usage_from_prompt_result(&previous, None).unwrap();
        assert_eq!(previous_usage.total_tokens, Some(22_204));
        let result = json!({
            "stopReason": "end_turn",
            "_meta": {
                "totalTokens": 15137, "inputTokens": 15108, "outputTokens": 29,
                "cachedReadTokens": 14848, "reasoningTokens": 24,
                "usage": { "inputTokens": 30034, "outputTokens": 79, "totalTokens": 30113,
                           "cachedReadTokens": 29696, "cacheCreationTokens": 16,
                           "reasoningTokens": 50, "modelCalls": 2, "numTurns": 2 }
            }
        });
        let usage = usage_from_prompt_result(&result, Some(12_000)).expect("应读到用量");
        assert_eq!(usage.input_tokens, Some(30_034));
        assert_eq!(usage.output_tokens, Some(79));
        assert_eq!(usage.total_tokens, Some(30_113));
        assert_eq!(usage.cached_input_tokens, Some(29_696));
        assert_eq!(usage.cache_creation_input_tokens, Some(16));
        assert_eq!(usage.reasoning_tokens, Some(50));
        assert_eq!(usage.context_tokens, Some(15_137));
    }

    #[test]
    fn opencode_prompt_uses_turn_totals_and_latest_context_without_previous_turn() {
        let mut previous_state = AcpUpdateState::default();
        acp_apply_session_update(
            &usage_update(json!({ "used": 9000 })),
            &mut previous_state,
            &mut |_| {},
        );
        let previous = usage_from_prompt_result(
            &json!({ "usage": { "inputTokens": 8000, "outputTokens": 5, "totalTokens": 8005 } }),
            previous_state.context_tokens,
        )
        .unwrap();
        assert_eq!(previous.context_tokens, Some(9000));

        let mut state = AcpUpdateState::default();
        let mut events = Vec::new();
        for update in [
            usage_update(json!({ "used": 156, "size": 200000 })),
            usage_update(json!({ "used": 178 })),
            usage_update(json!({ "size": 200000 })),
        ] {
            acp_apply_session_update(&update, &mut state, &mut |event| events.push(event));
        }
        assert!(matches!(
            events.last(),
            Some(UnifiedAgentEvent::Usage { usage }) if usage.context_tokens == Some(178)
        ));
        // 两次请求的 input 100+120、output 4+5、cache 40+50 与 10+0。
        let result = json!({ "usage": {
            "inputTokens": 220, "outputTokens": 9, "cachedReadTokens": 90,
            "cachedWriteTokens": 10, "thoughtTokens": 5, "totalTokens": 334
        }});
        let usage = usage_from_prompt_result(&result, state.context_tokens).unwrap();
        assert_eq!(usage.input_tokens, Some(220));
        assert_eq!(usage.output_tokens, Some(9));
        assert_eq!(usage.cached_input_tokens, Some(90));
        assert_eq!(usage.cache_creation_input_tokens, Some(10));
        assert_eq!(usage.reasoning_tokens, Some(5));
        assert_eq!(usage.total_tokens, Some(334));
        assert_eq!(usage.context_tokens, Some(178));

        let next_state = AcpUpdateState::default();
        let without_update = usage_from_prompt_result(&result, next_state.context_tokens).unwrap();
        assert_eq!(without_update.context_tokens, None);
    }

    /// 官方 `result.usage` 优先于 `_meta`：opencode 那条路不能被 grok 分支改口径。
    #[test]
    fn prompt_result_prefers_official_usage_field() {
        let result = json!({
            "usage": { "inputTokens": 11685, "outputTokens": 4,
                       "thoughtTokens": 11, "cachedReadTokens": 1792 },
            "_meta": { "totalTokens": 999_999 }
        });
        let usage = usage_from_prompt_result(&result, Some(12_345)).expect("应读官方字段");
        assert_eq!(usage.total_tokens, Some(13_492)); // 四项并列相加，不是 _meta 的 999999
        assert_eq!(usage.context_tokens, Some(12_345));
    }

    #[test]
    fn prompt_result_without_usage_anywhere_is_none() {
        assert!(usage_from_prompt_result(&json!({ "stopReason": "end_turn" }), None).is_none());
        // `_meta` 存在但只有非用量字段（cursor/opencode 的 result 形状）——不得造出假用量。
        assert!(usage_from_prompt_result(
            &json!({
                "stopReason": "end_turn", "_meta": { "sessionId": "s1" }
            }),
            None
        )
        .is_none());
        // totalTokens 为 0 的空轮（斜杠命令）：不得覆盖真实值。
        assert!(
            usage_from_prompt_result(&json!({ "_meta": { "totalTokens": 0 } }), None).is_none()
        );
        let snapshot = usage_from_prompt_result(
            &json!({ "_meta": {
                "totalTokens": 120, "inputTokens": 110, "outputTokens": 10
            }}),
            None,
        )
        .unwrap();
        assert_eq!(snapshot.context_tokens, Some(120));
        assert_eq!(snapshot.input_tokens, None);
        assert_eq!(snapshot.total_tokens, None);
        let billing = usage_from_prompt_result(
            &json!({ "_meta": {
                "usage": { "inputTokens": 200, "outputTokens": 20, "totalTokens": 220 }
            }}),
            None,
        )
        .unwrap();
        assert_eq!(billing.total_tokens, Some(220));
        assert_eq!(billing.context_tokens, None);
    }

    #[test]
    fn normalize_models_from_available() {
        let result = json!({
            "models": {
                "availableModels": [
                    { "modelId": "grok-4.3", "name": "Grok 4.3" }
                ]
            }
        });
        let frame = json!({"id":2,"result":result}).to_string();
        let models = collect_acp_models_from_lines(&[&frame]).unwrap();
        assert!(models.iter().any(|m| m.id == "grok-4.3"));
    }

    #[test]
    fn cursor_model_id_params_carry_context_window() {
        // 本机实测 cursor 的 session/new 返回样本（2026-07-26）：窗口写在方括号参数里，
        // 且这些模型**没有** _meta.totalContextTokens。
        assert_eq!(
            context_window_from_model_id_params(
                "claude-opus-5[thinking=true,context=300k,effort=high,fast=false]"
            ),
            Some(300_000)
        );
        assert_eq!(
            context_window_from_model_id_params(
                "gpt-5.6-sol[context=272k,reasoning=medium,fast=false]"
            ),
            Some(272_000)
        );
        assert_eq!(
            context_window_from_model_id_params(
                "claude-sonnet-4-6[thinking=true,context=200k,effort=high,fast=false]"
            ),
            Some(200_000)
        );
        // 无 context= 提示 → None，不猜。
        assert_eq!(
            context_window_from_model_id_params("composer-2.5[fast=true]"),
            None
        );
        assert_eq!(context_window_from_model_id_params("default[]"), None);
        // 完全没有方括号（grok / kimi 形态）也不该 panic。
        assert_eq!(context_window_from_model_id_params("grok-4.5"), None);
        // 有 context= 但值解析不出来 → None。
        assert_eq!(
            context_window_from_model_id_params("weird[context=abc]"),
            None
        );
    }

    #[test]
    fn normalize_models_reads_cursor_context_hint_from_model_id() {
        let result = json!({
            "models": {
                "currentModelId": "composer-2.5[fast=true]",
                "availableModels": [
                    { "modelId": "claude-opus-5[thinking=true,context=300k,effort=high,fast=false]",
                      "name": "claude-opus-5" },
                    { "modelId": "gpt-5.6-sol[context=272k,reasoning=medium,fast=false]",
                      "name": "gpt-5.6-sol" },
                    { "modelId": "composer-2.5[fast=true]", "name": "composer-2.5" }
                ]
            }
        });
        let frame = json!({"id":2,"result":result}).to_string();
        let models = collect_acp_models_from_lines(&[&frame]).unwrap();
        let window_of = |id: &str| {
            models
                .iter()
                .find(|m| m.id == id)
                .unwrap_or_else(|| panic!("missing {id}"))
                .context_window_tokens
        };
        assert_eq!(
            window_of("claude-opus-5[thinking=true,context=300k,effort=high,fast=false]"),
            Some(300_000)
        );
        assert_eq!(
            window_of("gpt-5.6-sol[context=272k,reasoning=medium,fast=false]"),
            Some(272_000)
        );
        // 无提示的模型窗口留空——不许兜底成 200K。
        assert_eq!(window_of("composer-2.5[fast=true]"), None);
    }

    /// cursor 的模型实际是从 **configOptions** 分支出来的，不是 `models.availableModels`
    /// ——那条分支命中后会提前 return。真机实测 33 个模型全走 configOptions，
    /// 所以只给 availableModels 加窗口解析在生产里等于没做（实测 0/33 有窗口）。
    /// 这条测试钉住 configOptions 分支，防止再次回归。
    #[test]
    fn normalize_models_reads_context_hint_from_config_options_branch() {
        // 真机 `cursor-agent acp` 的 session/new 返回形状（含 mode 项，模型项排第二）。
        let result = json!({
            "configOptions": [
                { "id": "mode", "category": "mode", "options": [
                    { "value": "agent", "name": "Agent" }
                ]},
                { "id": "model", "category": "model",
                  "currentValue": "claude-opus-5[thinking=true,context=300k,effort=high,fast=false]",
                  "options": [
                    { "value": "default[]", "name": "Auto" },
                    { "value": "claude-opus-5[thinking=true,context=300k,effort=high,fast=false]",
                      "name": "claude-opus-5" },
                    { "value": "gpt-5.6-sol[context=272k,reasoning=medium,fast=false]",
                      "name": "gpt-5.6-sol" },
                    { "value": "composer-2.5[fast=true]", "name": "composer-2.5" }
                ]}
            ]
        });
        let frame = json!({"id":2,"result":result}).to_string();
        let models = collect_acp_models_from_lines(&[&frame]).unwrap();
        let window_of = |id: &str| {
            models
                .iter()
                .find(|m| m.id == id)
                .unwrap_or_else(|| panic!("missing {id}"))
                .context_window_tokens
        };
        assert_eq!(
            window_of("claude-opus-5[thinking=true,context=300k,effort=high,fast=false]"),
            Some(300_000)
        );
        assert_eq!(
            window_of("gpt-5.6-sol[context=272k,reasoning=medium,fast=false]"),
            Some(272_000)
        );
        // `default[]` 与无 context= 的模型都留空，不猜。
        assert_eq!(window_of("composer-2.5[fast=true]"), None);
        assert_eq!(window_of("default[]"), None);
    }

    #[test]
    fn normalize_models_prefers_meta_window_over_model_id_hint() {
        // 同时有 _meta.totalContextTokens 与 modelId 的 context= 时取 _meta（显式字段更可靠）。
        let result = json!({
            "models": {
                "availableModels": [
                    { "modelId": "x-model[context=300k]", "name": "X",
                      "_meta": { "totalContextTokens": 500000 } }
                ]
            }
        });
        let frame = json!({"id":2,"result":result}).to_string();
        let models = collect_acp_models_from_lines(&[&frame]).unwrap();
        assert_eq!(
            models
                .iter()
                .find(|m| m.id == "x-model[context=300k]")
                .expect("model")
                .context_window_tokens,
            Some(500_000)
        );
    }

    #[test]
    fn extract_acp_current_reads_current_model_and_reasoning() {
        // grok 形态：currentModelId + 当前模型的 _meta.reasoningEfforts 里 default=true。
        let result = json!({
            "models": {
                "currentModelId": "grok-4.5",
                "availableModels": [
                    { "modelId": "grok-4.5", "name": "Grok 4.5", "_meta": {
                        "reasoningEfforts": [
                            { "id": "low", "default": false },
                            { "id": "high", "default": true }
                        ]
                    }},
                    { "modelId": "grok-4-fast", "name": "Grok 4 Fast" }
                ]
            }
        });
        let (model, reasoning) = extract_acp_current(&result);
        assert_eq!(model.as_deref(), Some("grok-4.5"));
        assert_eq!(reasoning.as_deref(), Some("high"));
    }

    #[test]
    fn extract_acp_current_none_without_current() {
        let result = json!({
            "models": { "availableModels": [ { "modelId": "gpt-5" } ] }
        });
        let (model, reasoning) = extract_acp_current(&result);
        assert!(model.is_none());
        assert!(reasoning.is_none());
    }

    // ---- N3: per-turn model / reasoning change decisions (Step 5) ----

    #[test]
    fn model_set_rpc_uses_config_option_when_id_present() {
        let (method, params) = model_set_rpc("sess-1", Some("model"), "grok-4.5");
        assert_eq!(method, "session/set_config_option");
        assert_eq!(params["sessionId"], json!("sess-1"));
        assert_eq!(params["configId"], json!("model"));
        assert_eq!(params["value"], json!("grok-4.5"));
    }

    #[test]
    fn model_set_rpc_falls_back_to_set_model() {
        let (method, params) = model_set_rpc("sess-1", None, "sonnet-4");
        assert_eq!(method, "session/set_model");
        assert_eq!(params["sessionId"], json!("sess-1"));
        assert_eq!(params["modelId"], json!("sonnet-4"));
    }

    #[test]
    fn reasoning_action_no_change_when_equal() {
        let cur = Some("high".to_string());
        let want = Some("high".to_string());
        assert_eq!(
            reasoning_action(
                &cur,
                &want,
                &Some("reasoning".to_string()),
                false,
                &None,
                false
            ),
            ReasoningAction::NoChange
        );
    }

    #[test]
    fn reasoning_action_sets_config_when_option_available() {
        let cur = Some("low".to_string());
        let want = Some("high".to_string());
        assert_eq!(
            reasoning_action(
                &cur,
                &want,
                &Some("reasoning_effort".to_string()),
                false,
                &None,
                false,
            ),
            ReasoningAction::SetConfig {
                config_id: "reasoning_effort".to_string(),
                value: "high".to_string(),
            }
        );
    }

    #[test]
    fn reasoning_action_skips_default_when_selector_has_no_default_option() {
        let cur = Some("high".to_string());
        let want = None;
        // Already at the CLI's advertised default -> no change.
        assert_eq!(
            reasoning_action(
                &cur,
                &want,
                &Some("reasoning_effort".to_string()),
                false,
                &Some("high".to_string()),
                false,
            ),
            ReasoningAction::NoChange
        );
        // Previously switched away from the CLI's default -> restore the advertised default.
        assert_eq!(
            reasoning_action(
                &Some("low".to_string()),
                &want,
                &Some("reasoning_effort".to_string()),
                false,
                &Some("high".to_string()),
                false,
            ),
            ReasoningAction::SetConfig {
                config_id: "reasoning_effort".to_string(),
                value: "high".to_string(),
            }
        );
        // When default is unknown and selector has no "default" option -> keep current.
        assert_eq!(
            reasoning_action(
                &cur,
                &want,
                &Some("reasoning_effort".to_string()),
                false,
                &None,
                false,
            ),
            ReasoningAction::NoChange
        );
        assert_eq!(
            reasoning_action(
                &cur,
                &want,
                &Some("reasoning".to_string()),
                true,
                &None,
                false
            ),
            ReasoningAction::SetConfig {
                config_id: "reasoning".to_string(),
                value: "default".to_string(),
            }
        );
    }

    #[test]
    fn reasoning_action_reconnects_when_launch_flag_only() {
        // Launch-flag-only CLI → no config id → change forces a reconnect.
        let cur = Some("low".to_string());
        let want = Some("high".to_string());
        assert_eq!(
            reasoning_action(&cur, &want, &None, false, &None, false),
            ReasoningAction::Reconnect
        );
        // Config-only CLI (Antigravity) whose selected model exposes no thought_level selector
        // must ignore unsupported effort instead of reconnecting in a loop.
        assert_eq!(
            reasoning_action(&None, &want, &None, false, &None, true),
            ReasoningAction::NoChange
        );
    }

    #[test]
    fn acp_reasoning_state_detects_whether_default_value_is_offered() {
        let grok = json!({
            "configOptions": [{
                "id": "reasoning_effort",
                "category": "thought_level",
                "type": "select",
                "currentValue": "high",
                "options": [
                    { "value": "xhigh", "name": "Extra High" },
                    { "value": "high", "name": "High" },
                    { "value": "medium", "name": "Medium" },
                    { "value": "low", "name": "Low" }
                ]
            }]
        });
        assert_eq!(
            acp_reasoning_state(&grok),
            (Some("high".to_string()), false)
        );

        let with_default = json!({
            "configOptions": [{
                "id": "reasoning",
                "category": "reasoning",
                "type": "select",
                "currentValue": "high",
                "options": [
                    { "value": "default", "name": "Default" },
                    { "value": "low", "name": "Low" },
                    { "value": "high", "name": "High" }
                ]
            }]
        });
        assert_eq!(
            acp_reasoning_state(&with_default),
            (Some("high".to_string()), true)
        );
    }

    #[test]
    fn acp_exit_codes_require_a_completed_or_failed_noninterrupted_tool() {
        for status in ["cancelled", "aborted", "interrupted", "in_progress", ""] {
            let mut update = json!({"rawOutput":{"exit_code":0}});
            if !status.is_empty() {
                update["status"] = json!(status);
            }
            assert_eq!(
                acp_raw_exit_code(update.as_object().unwrap()),
                None,
                "{status}"
            );
        }
        let mut update = json!({"status":"completed","rawOutput":{"metadata":{"exit_code":0}}});
        assert_eq!(acp_raw_exit_code(update.as_object().unwrap()), Some(0));
        update["rawOutput"]["metadata"]["interrupted"] = json!(true);
        assert_eq!(acp_raw_exit_code(update.as_object().unwrap()), None);
    }

    #[test]
    fn decode_acp_frame_preserves_jsonrpc_error_data_string() {
        let line = r#"{"jsonrpc":"2.0","id":3,"error":{"code":-32602,"message":"Invalid params","data":"unknown reasoning_effort value"}}"#;
        match decode_acp_frame(line).expect("valid error frame") {
            AcpFrame::Response { id, result } => {
                assert_eq!(id, json!(3));
                assert_eq!(
                    result.unwrap_err(),
                    "Invalid params: unknown reasoning_effort value"
                );
            }
            _ => panic!("expected response frame"),
        }
    }

    /// Regression test for Grok CLI 1.0.92 delegated/default sessions (`reasoning: None`):
    /// `session/new` advertises `configOptions` with `reasoning_effort` (`currentValue: "high"`,
    /// concrete options only, no `"default"`). `run_turn` with `reasoning: None` must keep the
    /// CLI default instead of sending `value: "default"` and failing with `-32602 Invalid params`.
    #[tokio::test]
    async fn acp_grok_unset_reasoning_does_not_send_invalid_default_config_option() {
        let node = which_bin("node").expect("node must be available in test environment");
        let dir = tempfile::tempdir().expect("tempdir");
        let script_path = dir.path().join("mock-grok-acp.mjs");
        let peer_script = r#"
import readline from 'node:readline'

const CONFIG_OPTIONS = [
  {
    id: 'model',
    name: 'Model',
    category: 'model',
    type: 'select',
    currentValue: 'grok-4.7',
    options: [{ value: 'grok-4.7', name: 'Grok 4.7' }],
  },
  {
    id: 'reasoning_effort',
    name: 'Reasoning Effort',
    category: 'thought_level',
    type: 'select',
    currentValue: 'high',
    options: [
      { value: 'xhigh', name: 'Extra High' },
      { value: 'high', name: 'High' },
      { value: 'medium', name: 'Medium' },
      { value: 'low', name: 'Low' },
    ],
  },
]

function send(obj) {
  process.stdout.write(JSON.stringify({ jsonrpc: '2.0', ...obj }) + '\n')
}

const rl = readline.createInterface({ input: process.stdin, crlfDelay: Infinity })
rl.on('line', (line) => {
  if (!line.trim()) return
  const req = JSON.parse(line)
  const rid = req.id
  const method = req.method
  const params = req.params ?? {}
  if (method === 'initialize') {
    send({ id: rid, result: { protocolVersion: 1, agentCapabilities: { loadSession: true } } })
  } else if (method === 'session/new') {
    send({ id: rid, result: { sessionId: 'grok-sess-1', configOptions: CONFIG_OPTIONS } })
  } else if (method === 'session/set_config_option') {
    if (params.configId === 'reasoning_effort') {
      const val = params.value
      if (!['xhigh', 'high', 'medium', 'low'].includes(val)) {
        send({ id: rid, error: { code: -32602, message: 'Invalid params', data: 'unknown reasoning_effort value' } })
        return
      }
      CONFIG_OPTIONS[1].currentValue = val
    }
    send({ id: rid, result: { configOptions: CONFIG_OPTIONS } })
  } else if (method === 'session/prompt') {
    send({
      method: 'session/update',
      params: {
        sessionId: 'grok-sess-1',
        update: { sessionUpdate: 'agent_message_chunk', content: { type: 'text', text: 'ok' } },
      },
    })
    send({ id: rid, result: { stopReason: 'end_turn' } })
  } else if (rid !== undefined && rid !== null) {
    send({ id: rid, result: {} })
  }
})
"#;
        std::fs::write(&script_path, peer_script).expect("write mock ACP script");
        let args = vec![script_path.to_string_lossy().into_owned()];
        let mut session = AcpSession::connect(
            "grok",
            &node,
            &args,
            dir.path(),
            Some("grok-4.7"),
            None,
            Some("full"),
            None,
            None,
            &[],
        )
        .await
        .expect("connect mock grok ACP");

        let (_tx, mut control) = mpsc::channel(4);
        let mut approvals = None;

        // Turn 1: delegated/default turn with reasoning=None must succeed without sending "default".
        let (etx, mut erx) = mpsc::channel(16);
        session
            .run_turn(
                "check world news",
                Some("grok-4.7"),
                None,
                &[],
                &[],
                &etx,
                &mut control,
                &mut approvals,
                None,
                &TurnDelivery::default(),
            )
            .await
            .expect("turn with unset reasoning must not send invalid default");
        drop(etx);
        let mut reply = String::new();
        while let Some(ev) = erx.recv().await {
            if let UnifiedAgentEvent::TextDelta { delta } = ev {
                reply.push_str(&delta);
            }
        }
        assert_eq!(reply, "ok");

        // Turn 2: explicit reasoning override still updates via session/set_config_option.
        let (etx, _erx) = mpsc::channel(16);
        session
            .run_turn(
                "switch to low",
                Some("grok-4.7"),
                Some("low"),
                &[],
                &[],
                &etx,
                &mut control,
                &mut approvals,
                None,
                &TurnDelivery::default(),
            )
            .await
            .expect("explicit reasoning level must succeed");
        assert_eq!(session.current_reasoning.as_deref(), Some("low"));

        // Turn 3: clearing override back to None must also not send invalid "default".
        let (etx, _erx) = mpsc::channel(16);
        session
            .run_turn(
                "back to unset",
                Some("grok-4.7"),
                None,
                &[],
                &[],
                &etx,
                &mut control,
                &mut approvals,
                None,
                &TurnDelivery::default(),
            )
            .await
            .expect("unsetting reasoning when default is unsupported must not fail");

        session.close().await;
    }

    #[tokio::test]
    async fn antigravity_acp_probe_separates_models_and_per_model_thought_levels() {
        let node = which_bin("node").expect("node must be available in test environment");
        let dir = tempfile::tempdir().expect("tempdir");
        let script_path = dir.path().join("mock-antigravity-acp.mjs");
        let log_path = dir.path().join("rpc-log.jsonl");
        let script = r#"
import fs from 'node:fs'
import readline from 'node:readline'

const logPath = process.env.MOCK_RPC_LOG
const initialModel = process.env.MOCK_INITIAL_MODEL || 'gemini-4-neon'
let currentModel = initialModel
const THOUGHTS = {
  'gemini-4-neon': {
    id: 'thought_level',
    name: 'Thinking Level',
    category: 'thought_level',
    type: 'select',
    currentValue: 'high',
    options: [
      { value: 'low', name: 'Low' },
      { value: 'medium', name: 'Medium' },
      { value: 'high', name: 'High' },
      { value: 'xhigh', name: 'Extra' },
    ],
  },
  'gemini-4-carbon': {
    id: 'thought_level',
    name: 'Thinking Level',
    category: 'thought_level',
    type: 'select',
    currentValue: 'high',
    options: [
      { value: 'low', name: 'Low' },
      { value: 'medium', name: 'Medium' },
      { value: 'high', name: 'High' },
    ],
  },
  'claude-opus-5-5': {
    id: 'thought_level',
    name: 'Thinking Level',
    category: 'thought_level',
    type: 'select',
    currentValue: 'medium',
    options: [
      { value: 'low', name: 'Low' },
      { value: 'medium', name: 'Medium' },
      { value: 'high', name: 'High' },
    ],
  },
}

function configOptionsFor(model) {
  const opts = [
    {
      id: 'model',
      name: 'Model',
      category: 'model',
      type: 'select',
      currentValue: model,
      options: [
        { value: 'gemini-4-neon', name: 'Gemini 4 Neon' },
        { value: 'gemini-4-carbon', name: 'Gemini 4 Carbon' },
        { value: 'gemini-pro-orchestrator-neon', name: 'Orchestrator (Neon)' },
        { value: 'claude-opus-5-5', name: 'Claude Opus 5.5' },
      ],
    },
  ]
  if (THOUGHTS[model]) opts.push(THOUGHTS[model])
  return opts
}

function send(obj) {
  process.stdout.write(JSON.stringify({ jsonrpc: '2.0', ...obj }) + '\n')
}

const rl = readline.createInterface({ input: process.stdin, crlfDelay: Infinity })
rl.on('line', (line) => {
  if (!line.trim()) return
  const req = JSON.parse(line)
  if (logPath) fs.appendFileSync(logPath, JSON.stringify({ method: req.method, params: req.params }) + '\n')
  if (req.method === 'initialize') {
    send({ id: req.id, result: { protocolVersion: 1, agentCapabilities: { loadSession: true } } })
  } else if (req.method === 'session/new') {
    send({
      id: req.id,
      result: {
        sessionId: '11111111-2222-4333-8444-555555555555',
        models: {
          currentModelId: 'gemini-4-neon-high',
          availableModels: [
            { modelId: 'gemini-4-neon-high', name: 'Gemini 4 Neon (High)' },
            { modelId: 'gemini-4-neon-xhigh', name: 'Gemini 4 Neon (XHigh)' },
            { modelId: 'gemini-4-carbon-low', name: 'Gemini 4 Carbon (Low)' },
          ],
        },
        configOptions: configOptionsFor(currentModel),
      },
    })
  } else if (req.method === 'session/set_config_option') {
    if (req.params?.configId === 'model') {
      currentModel = req.params.value
    }
    send({ id: req.id, result: { configOptions: configOptionsFor(currentModel) } })
  } else if (req.method === 'session/close') {
    send({ id: req.id, result: {} })
  }
})
"#;
        std::fs::write(&script_path, script).expect("write mock antigravity acp");

        // Case 1: initial model is gemini-4-neon (has thought_level).
        let mut cmd = tokio::process::Command::new(&node);
        cmd.arg(&script_path)
            .env("MOCK_RPC_LOG", &log_path)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .kill_on_drop(true);
        let mut child = cmd.spawn().expect("spawn mock");
        let (probe, sid) = probe_antigravity_acp_stream(
            BufReader::new(child.stdout.take().unwrap()).lines(),
            child.stdin.take().unwrap(),
            dir.path(),
            Duration::from_secs(10),
        )
        .await;
        let _ = child.kill().await;
        let probe = probe.expect("probe result");
        assert_eq!(sid.as_deref(), Some("11111111-2222-4333-8444-555555555555"));
        assert_eq!(probe.current_model.as_deref(), Some("gemini-4-neon"));
        assert_eq!(probe.current_reasoning.as_deref(), Some("high"));

        let ids: Vec<&str> = probe.models.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(
            ids,
            vec![
                "default",
                "gemini-4-neon",
                "gemini-4-carbon",
                "gemini-pro-orchestrator-neon",
                "claude-opus-5-5",
            ]
        );
        let labels: Vec<&str> = probe.models.iter().map(|m| m.label.as_str()).collect();
        assert_eq!(
            labels,
            vec![
                "Default (Gemini 4 Neon)",
                "Gemini 4 Neon",
                "Gemini 4 Carbon",
                "Orchestrator (Neon)",
                "Claude Opus 5.5",
            ]
        );
        let effort_ids = |model: &str| -> Vec<&str> {
            probe.reasoning_by_model[model]
                .iter()
                .map(|o| o.id.as_str())
                .collect()
        };
        assert_eq!(
            effort_ids("gemini-4-neon"),
            vec!["low", "medium", "high", "xhigh"]
        );
        assert_eq!(probe.reasoning_by_model["gemini-4-neon"][3].label, "Extra");
        assert_eq!(effort_ids("gemini-4-carbon"), vec!["low", "medium", "high"]);
        assert!(effort_ids("gemini-pro-orchestrator-neon").is_empty());
        assert_eq!(effort_ids("claude-opus-5-5"), vec!["low", "medium", "high"]);

        let log = std::fs::read_to_string(&log_path).expect("rpc log");
        assert!(log.contains("\"method\":\"session/close\""));

        // Case 2: initial model is Orchestrator (no thought_level) — must still probe other models.
        let mut cmd2 = tokio::process::Command::new(&node);
        cmd2.arg(&script_path)
            .env("MOCK_INITIAL_MODEL", "gemini-pro-orchestrator-neon")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .kill_on_drop(true);
        let mut child2 = cmd2.spawn().expect("spawn mock 2");
        let (probe2, _) = probe_antigravity_acp_stream(
            BufReader::new(child2.stdout.take().unwrap()).lines(),
            child2.stdin.take().unwrap(),
            dir.path(),
            Duration::from_secs(10),
        )
        .await;
        let _ = child2.kill().await;
        let probe2 = probe2.expect("probe 2 result");
        assert_eq!(
            probe2.current_model.as_deref(),
            Some("gemini-pro-orchestrator-neon")
        );
        assert!(probe2.current_reasoning.is_none());
        assert!(probe2.reasoning_options.is_empty());
        assert!(probe2.reasoning_by_model["gemini-pro-orchestrator-neon"].is_empty());
        assert_eq!(
            probe2.reasoning_by_model["gemini-4-neon"]
                .iter()
                .map(|o| o.id.as_str())
                .collect::<Vec<_>>(),
            vec!["low", "medium", "high", "xhigh"]
        );
    }

    #[tokio::test]
    async fn antigravity_acp_session_switches_to_no_effort_model_without_reconnect() {
        let node = which_bin("node").expect("node must be available in test environment");
        let dir = tempfile::tempdir().expect("tempdir");
        let script_path = dir.path().join("mock-antigravity-live.mjs");
        let script = r#"
import readline from 'node:readline'

let currentModel = 'gemini-4-neon'
let currentThought = 'high'

function configOptionsFor(model) {
  const opts = [
    {
      id: 'model',
      name: 'Model',
      category: 'model',
      type: 'select',
      currentValue: model,
      options: [
        { value: 'gemini-4-neon', name: 'Gemini 4 Neon' },
        { value: 'gemini-4-carbon', name: 'Gemini 4 Carbon' },
        { value: 'gemini-pro-orchestrator-neon', name: 'Orchestrator (Neon)' },
      ],
    },
  ]
  if (model === 'gemini-4-neon') {
    opts.push({
      id: 'thought_level',
      name: 'Thinking Level',
      category: 'thought_level',
      type: 'select',
      currentValue: currentThought,
      options: [
        { value: 'low', name: 'Low' },
        { value: 'medium', name: 'Medium' },
        { value: 'high', name: 'High' },
        { value: 'xhigh', name: 'Extra' },
      ],
    })
  } else if (model === 'gemini-4-carbon') {
    opts.push({
      id: 'thought_level',
      name: 'Thinking Level',
      category: 'thought_level',
      type: 'select',
      currentValue: currentThought === 'xhigh' ? 'high' : currentThought,
      options: [
        { value: 'low', name: 'Low' },
        { value: 'medium', name: 'Medium' },
        { value: 'high', name: 'High' },
      ],
    })
  }
  return opts
}

function send(obj) {
  process.stdout.write(JSON.stringify({ jsonrpc: '2.0', ...obj }) + '\n')
}

const rl = readline.createInterface({ input: process.stdin, crlfDelay: Infinity })
rl.on('line', (line) => {
  if (!line.trim()) return
  const req = JSON.parse(line)
  if (req.method === 'initialize') {
    send({ id: req.id, result: { protocolVersion: 1, agentCapabilities: { loadSession: true } } })
  } else if (req.method === 'session/new') {
    send({ id: req.id, result: { sessionId: 'agy-live-1', configOptions: configOptionsFor(currentModel) } })
  } else if (req.method === 'session/set_config_option') {
    if (req.params?.configId === 'model') {
      currentModel = req.params.value
      currentThought = 'high'
    } else if (req.params?.configId === 'thought_level') {
      currentThought = req.params.value
    }
    send({ id: req.id, result: { configOptions: configOptionsFor(currentModel) } })
  } else if (req.method === 'session/prompt') {
    const label = currentModel === 'gemini-pro-orchestrator-neon'
      ? `${currentModel}:none`
      : `${currentModel}:${currentThought}`
    send({
      method: 'session/update',
      params: {
        sessionId: 'agy-live-1',
        update: { sessionUpdate: 'agent_message_chunk', content: { type: 'text', text: label } },
      },
    })
    if (currentModel === 'gemini-pro-orchestrator-neon') {
      currentModel = 'gemini-4-carbon'
      currentThought = 'low'
      send({
        method: 'session/update',
        params: {
          sessionId: 'agy-live-1',
          update: { sessionUpdate: 'config_option_update', configOptions: configOptionsFor(currentModel) },
        },
      })
    }
    send({ id: req.id, result: { stopReason: 'end_turn' } })
  } else if (req.id !== undefined) {
    send({ id: req.id, result: {} })
  }
})
"#;
        std::fs::write(&script_path, script).expect("write live mock");
        let args = vec![script_path.to_string_lossy().into_owned()];
        let mut session = AcpSession::connect(
            "antigravity",
            &node,
            &args,
            dir.path(),
            Some("gemini-4-neon"),
            Some("xhigh"),
            None,
            None,
            None,
            &[],
        )
        .await
        .expect("connect mock antigravity ACP");

        let (_tx, mut control) = mpsc::channel(4);
        let mut approvals = None;

        async fn run(
            session: &mut AcpSession,
            control: &mut mpsc::Receiver<SessionCommand>,
            approvals: &mut Option<ApprovalBridge>,
            model: &str,
            effort: Option<&str>,
        ) -> String {
            let (etx, mut erx) = mpsc::channel(16);
            session
                .run_turn(
                    "hi",
                    Some(model),
                    effort,
                    &[],
                    &[],
                    &etx,
                    control,
                    approvals,
                    None,
                    &TurnDelivery::default(),
                )
                .await
                .expect("turn must succeed");
            drop(etx);
            let mut text = String::new();
            while let Some(ev) = erx.recv().await {
                if let UnifiedAgentEvent::TextDelta { delta } = ev {
                    text.push_str(&delta);
                }
            }
            text
        }

        assert_eq!(
            run(
                &mut session,
                &mut control,
                &mut approvals,
                "gemini-4-neon",
                Some("xhigh")
            )
            .await,
            "gemini-4-neon:xhigh"
        );
        assert_eq!(
            run(
                &mut session,
                &mut control,
                &mut approvals,
                "gemini-4-carbon",
                Some("medium")
            )
            .await,
            "gemini-4-carbon:medium"
        );
        // Switching to Orchestrator (no thought_level selector) even with a stale effort must not
        // return NEEDS_RECONNECT or fail the turn.
        assert_eq!(
            run(
                &mut session,
                &mut control,
                &mut approvals,
                "gemini-pro-orchestrator-neon",
                Some("high")
            )
            .await,
            "gemini-pro-orchestrator-neon:none"
        );
        // The model and default effort changed via config_option_update after the previous reply.
        assert_eq!(
            run(
                &mut session,
                &mut control,
                &mut approvals,
                "gemini-4-carbon",
                None
            )
            .await,
            "gemini-4-carbon:low"
        );
        session.close().await;

        // Default-launched session: catalog backfill matching advertised default sends no extra
        // set_config_option, and resetting model to None restores the advertised default model.
        let mut default_session = AcpSession::connect(
            "antigravity",
            &node,
            &args,
            dir.path(),
            None,
            None,
            None,
            None,
            None,
            &[],
        )
        .await
        .expect("connect default mock antigravity ACP");
        assert_eq!(
            run(
                &mut default_session,
                &mut control,
                &mut approvals,
                "gemini-4-neon",
                Some("high")
            )
            .await,
            "gemini-4-neon:high"
        );
        assert_eq!(
            run(
                &mut default_session,
                &mut control,
                &mut approvals,
                "gemini-4-carbon",
                Some("low")
            )
            .await,
            "gemini-4-carbon:low"
        );
        let (etx, mut erx) = mpsc::channel(16);
        default_session
            .run_turn(
                "hi",
                None,
                None,
                &[],
                &[],
                &etx,
                &mut control,
                &mut approvals,
                None,
                &TurnDelivery::default(),
            )
            .await
            .expect("resetting to default model must succeed");
        drop(etx);
        let mut restored = String::new();
        while let Some(ev) = erx.recv().await {
            if let UnifiedAgentEvent::TextDelta { delta } = ev {
                restored.push_str(&delta);
            }
        }
        assert_eq!(restored, "gemini-4-neon:high");
        default_session.close().await;
    }

    #[tokio::test]
    async fn antigravity_cancel_drains_prompt_response_for_reuse_or_marks_lost_on_eof() {
        let kivio_tools = ManagedAcpTools::default();

        // Clean cancel: peer replies with stopReason=cancelled, leaving the stream aligned for the next turn.
        let (host, agent) = tokio::io::duplex(4096);
        let (host_read, mut host_write) = tokio::io::split(host);
        let mut reader = BufReader::new(host_read).lines();
        let (commands, mut control) = mpsc::channel(4);
        let _keep_commands = commands.clone();
        let (events, mut output) = mpsc::channel(16);
        let mut catalog = AcpModelCatalog::default();
        let peer = tokio::spawn(async move {
            let (peer_read, mut peer_write) = tokio::io::split(agent);
            let mut incoming = BufReader::new(peer_read).lines();
            commands.send(SessionCommand::Cancel).await.unwrap();
            assert_eq!(
                read_peer_frame(&mut incoming).await["method"],
                "session/cancel"
            );
            write_rpc_result(
                &mut peer_write,
                &json!(11),
                json!({"stopReason": "cancelled"}),
            )
            .await
            .unwrap();
            write_rpc_line(
                &mut peer_write,
                json!({
                    "jsonrpc": "2.0",
                    "method": "session/update",
                    "params": {
                        "sessionId": "ours",
                        "update": {
                            "sessionUpdate": "agent_message_chunk",
                            "content": {"type": "text", "text": "next turn clean"}
                        }
                    }
                }),
            )
            .await
            .unwrap();
            write_rpc_result(
                &mut peer_write,
                &json!(12),
                json!({"stopReason": "end_turn"}),
            )
            .await
            .unwrap();
        });
        assert_eq!(
            acp_read_prompt(
                &mut reader,
                &mut host_write,
                None,
                11,
                "ours",
                AcpPromptTail::AntigravityWake,
                None,
                &kivio_tools,
                &mut catalog,
                None,
                &events,
                &mut control,
                None,
            )
            .await,
            Err("cancelled".to_string())
        );
        assert_eq!(
            acp_read_prompt(
                &mut reader,
                &mut host_write,
                None,
                12,
                "ours",
                AcpPromptTail::AntigravityWake,
                None,
                &kivio_tools,
                &mut catalog,
                None,
                &events,
                &mut control,
                None,
            )
            .await,
            Ok(())
        );
        peer.await.unwrap();
        let next_turn_text: String = std::iter::from_fn(|| output.try_recv().ok())
            .filter_map(|event| match event {
                UnifiedAgentEvent::TextDelta { delta } => Some(delta),
                _ => None,
            })
            .collect();
        assert_eq!(next_turn_text, "next turn clean");

        // Broken cancel: peer closes stdout without answering prompt_id → CANCELLED_SESSION_LOST.
        let (host2, agent2) = tokio::io::duplex(4096);
        let (host2_read, mut host2_write) = tokio::io::split(host2);
        let mut reader2 = BufReader::new(host2_read).lines();
        let (commands2, mut control2) = mpsc::channel(4);
        commands2.send(SessionCommand::Cancel).await.unwrap();
        drop(agent2);
        assert_eq!(
            acp_read_prompt(
                &mut reader2,
                &mut host2_write,
                None,
                13,
                "ours",
                AcpPromptTail::AntigravityWake,
                None,
                &kivio_tools,
                &mut catalog,
                None,
                &events,
                &mut control2,
                None,
            )
            .await,
            Err(crate::external_agents::session::live::CANCELLED_SESSION_LOST.to_string())
        );
    }

    #[tokio::test]
    async fn acp_in_session_mode_switch_grok_default_reasoning_and_unsupported_resume() {
        let Some(node) = which_bin("node") else {
            return;
        };
        let dir = tempfile::tempdir().unwrap();
        let script_path = dir.path().join("mock-acp-multi.js");
        let script = r#"
const readline = require("readline");
const flavor = process.argv[2] || "opencode";
let mode = "build";
const rl = readline.createInterface({ input: process.stdin, crlfDelay: Infinity });
function send(msg) { process.stdout.write(JSON.stringify(msg) + "\n"); }
rl.on("line", (line) => {
  if (!line.trim()) return;
  const req = JSON.parse(line);
  if (req.method === "initialize") {
    const loadSession = flavor === "method-not-found";
    send({
      jsonrpc: "2.0",
      id: req.id,
      result: {
        protocolVersion: 1,
        agentInfo: { name: flavor },
        agentCapabilities: { loadSession }
      }
    });
  } else if (req.method === "session/load") {
    send({ jsonrpc: "2.0", id: req.id, error: { code: -32601, message: "Method not found" } });
  } else if (req.method === "session/new") {
    if (flavor === "grok") {
      send({
        jsonrpc: "2.0",
        id: req.id,
        result: {
          sessionId: "sess-grok",
          models: {
            currentModelId: "grok-4",
            availableModels: [{
              modelId: "grok-4",
              name: "Grok 4",
              _meta: {
                reasoningEfforts: [
                  { id: "low", default: false },
                  { id: "medium", default: true },
                  { id: "high", default: false }
                ]
              }
            }]
          }
        }
      });
    } else {
      send({
        jsonrpc: "2.0",
        id: req.id,
        result: {
          sessionId: "sess-mode",
          modes: {
            currentModeId: mode,
            availableModes: [{ id: "build", name: "Build" }, { id: "plan", name: "Plan" }]
          }
        }
      });
    }
  } else if (req.method === "session/set_mode") {
    mode = req.params.modeId;
    send({ jsonrpc: "2.0", id: req.id, result: {} });
  } else if (req.method === "session/prompt") {
    send({
      jsonrpc: "2.0",
      method: "session/update",
      params: {
        sessionId: req.params.sessionId,
        update: {
          sessionUpdate: "agent_message_chunk",
          content: { type: "text", text: "mode=" + mode }
        }
      }
    });
    send({ jsonrpc: "2.0", id: req.id, result: { stopReason: "end_turn" } });
  }
});
"#;
        std::fs::write(&script_path, script).unwrap();
        let script_arg = script_path.to_string_lossy().into_owned();

        // 1. Non-resumable ACP agent (`loadSession: false` and `-32601 Method not found` fallback)
        // must surface UNSUPPORTED_ACP_RESUME so `run.rs` falls back to visible-history replay.
        for flavor in ["gemini", "method-not-found"] {
            let args = vec![script_arg.clone(), flavor.to_string()];
            let err = match AcpSession::connect(
                "gemini",
                &node,
                &args,
                dir.path(),
                None,
                None,
                None,
                None,
                Some("stale-session-id"),
                &[],
            )
            .await
            {
                Ok(_) => panic!("resume on {flavor} must return UNSUPPORTED_ACP_RESUME"),
                Err(err) => err,
            };
            assert_eq!(err, UNSUPPORTED_ACP_RESUME);
        }

        // 2. OpenCode switches `build <-> plan` in-session via `session/set_mode` without restarting.
        let opencode_args = vec![script_arg.clone(), "opencode".to_string()];
        let mut opencode = AcpSession::connect(
            "opencode",
            &node,
            &opencode_args,
            dir.path(),
            None,
            None,
            None,
            None,
            None,
            &[],
        )
        .await
        .expect("connect mock opencode");
        let (_tx, mut control) = mpsc::channel(4);
        let mut approvals = None;
        for (sandbox, expected) in [
            (None, "mode=build"),
            (Some("plan"), "mode=plan"),
            (Some("full"), "mode=build"),
        ] {
            let (etx, mut erx) = mpsc::channel(16);
            opencode
                .run_turn_with_mode(
                    "check",
                    None,
                    Some("high"), // OpenCode has no thought_level config option here -> must NOT reconnect!
                    sandbox,
                    &[],
                    &[],
                    &etx,
                    &mut control,
                    &mut approvals,
                    None,
                    &TurnDelivery::default(),
                )
                .await
                .expect("in-session mode turn must succeed");
            drop(etx);
            let mut text = String::new();
            while let Some(ev) = erx.recv().await {
                if let UnifiedAgentEvent::TextDelta { delta } = ev {
                    text.push_str(&delta);
                }
            }
            assert_eq!(text, expected);
        }
        opencode.close().await;

        // 3. Grok advertised default reasoning ("medium"): Turn 1 `None` and Turn 2 backfill
        // `Some("medium")` stay in-session; explicit `Some("high")` returns NEEDS_RECONNECT.
        let grok_args = vec![script_arg, "grok".to_string()];
        let mut grok = AcpSession::connect(
            "grok",
            &node,
            &grok_args,
            dir.path(),
            None,
            None,
            None,
            None,
            None,
            &[],
        )
        .await
        .expect("connect mock grok");
        for effort in [None, Some("medium")] {
            let (etx, _erx) = mpsc::channel(16);
            grok.run_turn(
                "hi",
                Some("grok-4"),
                effort,
                &[],
                &[],
                &etx,
                &mut control,
                &mut approvals,
                None,
                &TurnDelivery::default(),
            )
            .await
            .expect("matching default effort must not reconnect");
        }
        let (etx, _erx) = mpsc::channel(16);
        let err = grok
            .run_turn(
                "hi",
                Some("grok-4"),
                Some("high"),
                &[],
                &[],
                &etx,
                &mut control,
                &mut approvals,
                None,
                &TurnDelivery::default(),
            )
            .await
            .expect_err("changing launch-flag effort on grok must request reconnect");
        assert_eq!(err, NEEDS_RECONNECT);
        grok.close().await;
    }

    #[test]
    fn acp_model_catalog_flattens_groups_and_disambiguates_duplicate_names() {
        let mut catalog = AcpModelCatalog::default();
        let payload = json!({
            "configOptions": [{
                "id": "model",
                "category": "model",
                "type": "select",
                "currentValue": "gemini-4-neon",
                "options": [
                    {
                        "groupId": "gemini",
                        "name": "Gemini",
                        "options": [
                            { "value": "gemini-4-neon", "name": "Gemini 4 Neon" },
                            { "value": "gemini-4-neon-preview", "name": "Gemini 4 Neon" },
                        ]
                    },
                    { "value": "gemini-pro-orchestrator-neon", "name": "Orchestrator (Neon)" }
                ]
            }],
            "models": {
                "currentModelId": "gemini-4-neon-high",
                "availableModels": [
                    { "modelId": "gemini-4-neon-high", "name": "Gemini 4 Neon (High)" }
                ]
            }
        });
        catalog.merge(payload.as_object().unwrap());
        assert_eq!(catalog.current_model.as_deref(), Some("gemini-4-neon"));
        let opts = catalog.into_disambiguated_options().unwrap();
        assert_eq!(opts.len(), 4);
        assert_eq!(opts[0].label, "Default (Gemini 4 Neon)");
        assert_eq!(opts[1].label, "Gemini 4 Neon");
        assert_eq!(opts[2].label, "Gemini 4 Neon (gemini-4-neon-preview)");
        assert_eq!(opts[3].label, "Orchestrator (Neon)");
    }

    #[test]
    fn cleanup_antigravity_probe_session_removes_only_valid_uuid_files() {
        let dir = tempfile::tempdir().expect("tempdir");
        let uuid = "11111111-2222-4333-8444-555555555555";
        let conv = dir.path().join("conversations");
        let brain = dir.path().join("brain").join(uuid);
        let ann = dir.path().join("annotations");
        std::fs::create_dir_all(&conv).unwrap();
        std::fs::create_dir_all(&brain).unwrap();
        std::fs::create_dir_all(&ann).unwrap();
        let db = conv.join(format!("{uuid}.db"));
        let keep = conv.join("other.db");
        let pb = ann.join(format!("{uuid}.pbtxt"));
        std::fs::write(&db, b"db").unwrap();
        std::fs::write(&keep, b"keep").unwrap();
        std::fs::write(&pb, b"pb").unwrap();

        cleanup_antigravity_probe_session_in(dir.path(), "../escape");
        assert!(db.exists());

        cleanup_antigravity_probe_session_in(dir.path(), uuid);
        assert!(!db.exists());
        assert!(!brain.exists());
        assert!(!pb.exists());
        assert!(keep.exists());
    }

    #[test]
    fn find_config_ids_picks_model_and_reasoning() {
        let result = json!({
            "configOptions": [
                { "id": "model", "options": [] },
                { "id": "reasoning_effort", "options": [] },
            ]
        });
        let (model_id, reasoning_id) = find_config_ids(&result);
        assert_eq!(model_id.as_deref(), Some("model"));
        assert_eq!(reasoning_id.as_deref(), Some("reasoning_effort"));
    }

    #[test]
    fn find_config_ids_none_when_absent() {
        let (model_id, reasoning_id) = find_config_ids(&json!({}));
        assert!(model_id.is_none());
        assert!(reasoning_id.is_none());
    }

    #[test]
    fn find_config_ids_skips_boolean_thinking_toggles() {
        let result = json!({
            "configOptions": [
                { "id": "model", "options": [] },
                {
                    "id": "always_thinking",
                    "category": "thought_level",
                    "options": [{ "value": "on" }, { "value": "off" }]
                }
            ]
        });
        let (model_id, reasoning_id) = find_config_ids(&result);
        assert_eq!(model_id.as_deref(), Some("model"));
        assert!(reasoning_id.is_none());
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
            UnifiedAgentEvent::ToolResult { .. } => "ToolResult",
            UnifiedAgentEvent::ToolPartialOutput { .. } => "ToolPartialOutput",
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

    /// 一轮真机 ACP 对话，**走生产用的常驻 actor**（`AcpSession::connect` +
    /// `spawn_acp_session_actor`）。
    ///
    /// 此前这条测试驱动的是 `run_acp_session` —— 一个只被它自己吊着命的一次性驱动，
    /// 也就是同一个协议的第二份实现。改成驱动生产代码后那份实现被删掉了。
    #[tokio::test]
    #[ignore = "requires live cursor-agent login + network"]
    async fn cursor_acp_smoke() {
        let Some(bin) = which_bin("cursor-agent") else {
            eprintln!("SKIP: cursor-agent 不在 PATH 上");
            return;
        };
        let cwd = std::env::temp_dir();
        let session = match AcpSession::connect(
            "cursor",
            &bin,
            &["acp".to_string()],
            &cwd,
            None,
            None,
            None,
            None,
            None,
            &[],
        )
        .await
        {
            Ok(session) => session,
            Err(err) => {
                eprintln!("SKIP: 连接失败（未登录 / 网络？）：{err}");
                return;
            }
        };
        let control = spawn_acp_session_actor(session);
        let captured = run_one_live_turn(
            &control,
            "Reply with exactly the token SMOKE_OK and nothing else.",
        )
        .await;

        eprintln!("=== cursor ACP smoke: {} events ===", captured.len());
        for (i, ev) in captured.iter().enumerate() {
            eprintln!("[{i}] {ev:?}");
        }
        let seq: Vec<&str> = captured.iter().map(event_variant).collect();
        eprintln!("cursor sequence: {seq:?}");

        let got_text = captured
            .iter()
            .any(|e| matches!(e, UnifiedAgentEvent::TextDelta { .. }));
        let got_error = captured
            .iter()
            .any(|e| matches!(e, UnifiedAgentEvent::Error { .. }));
        assert!(
            got_text || got_error,
            "expected at least one TextDelta or an Error, got: {seq:?}"
        );
    }

    /// 把一轮跑完并收齐事件。90s 墙钟上限 —— 挂住就是失败，不是慢。
    async fn run_one_live_turn(
        control: &tokio::sync::mpsc::Sender<SessionCommand>,
        prompt: &str,
    ) -> Vec<UnifiedAgentEvent> {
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
        match timeout(Duration::from_secs(90), done_rx).await {
            Ok(Ok(Ok(()))) => eprintln!("turn: Ok"),
            Ok(Ok(Err(err))) => eprintln!("turn: Err({err})"),
            Ok(Err(_)) => eprintln!("turn: actor dropped the done channel"),
            Err(_) => panic!("session HUNG past the 90s wall-clock guard"),
        }
        collector.await.expect("collector task")
    }

    /// Live proof that L6 recovers cursor's context window from the modelId params.
    ///
    /// cursor 是唯一把窗口写在 modelId 方括号里的 CLI（实测 32 个模型中 13 个带
    /// `context=`，且全都没有 `_meta.totalContextTokens`）。这条跑真实 `cursor-agent acp`
    /// 探测，断言确实有模型解析出了窗口——改动前这些全是 None，分母只能吃 200K 兜底。
    #[tokio::test]
    #[ignore = "requires live cursor-agent login + network"]
    async fn cursor_models_expose_context_window_from_model_id() {
        let bin = which_bin("cursor-agent").expect("cursor-agent on PATH");
        let cwd = std::env::temp_dir();
        let probe = detect_acp_models(&bin, &["acp"], &cwd, 60)
            .await
            .expect("cursor acp model probe");

        let with_window: Vec<_> = probe
            .models
            .iter()
            .filter(|m| m.context_window_tokens.is_some())
            .collect();
        eprintln!(
            "cursor models: {} total, {} with a window",
            probe.models.len(),
            with_window.len()
        );
        for m in with_window.iter().take(8) {
            eprintln!("  {} -> {:?}", m.id, m.context_window_tokens);
        }
        assert!(
            !with_window.is_empty(),
            "no cursor model exposed a context window; modelId parsing regressed"
        );
        // 实测样本里 claude-opus-5 是 300k、gpt-5.6-sol 是 272k，都应落在合理区间。
        for m in &with_window {
            let w = m.context_window_tokens.unwrap();
            assert!(
                (100_000..=2_000_000).contains(&w),
                "implausible window {w} for {}",
                m.id
            );
        }
    }

    /// Live end-to-end proof that the ACP usage channel (L1/L2) works against a real CLI.
    ///
    /// opencode 会发 `usage_update`。分母来自 size，轮末计费事件也必须保留最近的上下文。
    /// 计费 total 仍遵守 opencode 的 cache 口径。
    #[tokio::test]
    #[ignore = "requires live opencode login + network"]
    async fn opencode_acp_reports_usage_and_context_window() {
        let Some(bin) = which_bin("opencode") else {
            eprintln!("SKIP: opencode 不在 PATH 上");
            return;
        };
        let cwd = std::env::temp_dir();
        // 走生产用的常驻 actor（此前驱动的是只被真机测试吊着命的一次性 `run_acp_session`）。
        let session = match AcpSession::connect(
            "opencode",
            &bin,
            &["acp".to_string()],
            &cwd,
            None,
            None,
            None,
            None,
            None,
            &[],
        )
        .await
        {
            Ok(session) => session,
            Err(err) => {
                eprintln!("SKIP: 连接失败（未登录 / 网络？）：{err}");
                return;
            }
        };
        let control = spawn_acp_session_actor(session);
        // 这里不用 `run_one_live_turn`：它的墙钟超时是 panic，而 opencode 密钥失效导致的
        // 挂起是**环境**问题不是本层回归，必须按 SKIP 处理。
        let (events_tx, mut events_rx) = tokio::sync::mpsc::channel::<UnifiedAgentEvent>(256);
        let (done_tx, done_rx) = tokio::sync::oneshot::channel();
        control
            .send(SessionCommand::RunTurn {
                delivery: TurnDelivery::default(),
                cancelled: None,
                prompt: "Reply with exactly the token USAGE_OK and nothing else.".to_string(),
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
        let result = timeout(Duration::from_secs(120), done_rx).await;
        let captured = collector.await.expect("collector task");
        if result.is_err() {
            eprintln!("SKIP: opencode ACP 会话在 120s 内没有完成（多为密钥失效/网络问题）。先跑 `opencode run hi` 确认 CLI 本身可用。");
            return;
        }

        let usages: Vec<&crate::chat::model::ModelUsage> = captured
            .iter()
            .filter_map(|e| match e {
                UnifiedAgentEvent::Usage { usage } => Some(usage),
                _ => None,
            })
            .collect();
        for u in &usages {
            eprintln!(
                "opencode usage: input={:?} output={:?} cache_read={:?} reasoning={:?} \
                 total={:?} context={:?} window={:?}",
                u.input_tokens,
                u.output_tokens,
                u.cached_input_tokens,
                u.reasoning_tokens,
                u.total_tokens,
                u.context_tokens,
                u.context_window_tokens,
            );
        }
        assert!(
            !usages.is_empty(),
            "opencode reported no usage at all — the ACP usage channel regressed \
             (若 `opencode run hi` 也报 Invalid API Key，先修密钥再看这条)"
        );

        // 分母：来自 usage_update.size。
        let window = usages.iter().find_map(|u| u.context_window_tokens);
        assert!(
            window.is_some_and(|w| w > 0),
            "no context window from usage_update.size; usages={usages:?}"
        );

        let final_billing = usages
            .iter()
            .rev()
            .find(|usage| usage.total_tokens.is_some())
            .expect("no prompt billing usage");
        assert!(
            final_billing.context_tokens.is_some_and(|used| used > 0),
            "prompt billing lost the context snapshot: {final_billing:?}"
        );

        // 计费 total 仍须保留 opencode 自报的 cache。
        let counts_cache = usages.iter().any(|u| {
            let cache = u.cached_input_tokens.unwrap_or(0);
            let plain = u.input_tokens.unwrap_or(0) + u.output_tokens.unwrap_or(0);
            cache > 0 && u.total_tokens.unwrap_or(0) > plain
        });
        assert!(
            counts_cache,
            "no usage report counted cache tokens into total; usages={usages:?}"
        );
    }
}

#[cfg(test)]
mod live_reasoning_tests {
    use super::*;

    /// 真机跑 `kimi acp`，确认档位选项与当前值都能探到。
    /// 单测喂构造样本，这条证明真实 CLI 也给 —— 而且是 defs 静态表拿不到的
    /// （`acp_def` 把 reasoning_options 写死成空，所有 ACP CLI 共用）。
    #[tokio::test]
    #[ignore = "requires a real kimi CLI on this machine"]
    async fn live_kimi_exposes_reasoning_options() {
        // kimi 常装在 ~/.kimi-code/bin（不一定在 PATH 上），两处都找。
        let bin = crate::external_agents::spawn::resolve_binary(
            crate::external_agents::registry::get_agent_def("kimi").expect("kimi def"),
        )
        .await
        .or_else(|| {
            let home = directories::BaseDirs::new()?.home_dir().to_path_buf();
            let p = home.join(".kimi-code").join("bin").join("kimi");
            p.exists().then_some(p)
        })
        .expect("kimi on PATH or in ~/.kimi-code/bin");
        let probe = detect_acp_models(&bin, &["acp"], &std::env::temp_dir(), 60)
            .await
            .expect("kimi acp probe");
        eprintln!("current_model     = {:?}", probe.current_model);
        eprintln!("current_reasoning = {:?}", probe.current_reasoning);
        eprintln!(
            "reasoning_options = {:?}",
            probe
                .reasoning_options
                .iter()
                .map(|o| format!("{}/{}", o.id, o.label))
                .collect::<Vec<_>>()
        );
        assert!(
            !probe.reasoning_options.is_empty(),
            "kimi 应上报推理档位（实测 low/high/max），拿到空说明发现侧回归了"
        );
        assert!(
            probe.current_reasoning.is_some(),
            "kimi 的 configOptions 带 currentValue，当前档位不该是 None"
        );
    }
}

// -------------------------------------------------------------------------------------------
// 导入用：ACP 会话枚举
// -------------------------------------------------------------------------------------------

/// `session/list` 返回的一条会话（只取导入列表要用的字段）。
#[derive(Debug, Clone, PartialEq)]
pub struct AcpSessionSummary {
    pub session_id: String,
    pub cwd: Option<String>,
    pub title: Option<String>,
    pub updated_at: Option<i64>,
}

/// ACP `session/list` 探针：起进程 → `initialize` → 按 `cwd` 翻页拉会话 → 关掉。
///
/// **只在导入列表里用**，不参与聊天路径。
///
/// 返回 `None` 表示**该 agent 不支持导入**——要么 `initialize` 没声明 `loadSession`
/// （导进来也续不了聊，本机 gemini 就是这样），要么 `session/list` 回 `Method not found`。
/// 返回 `Some(vec![])` 是"支持但这个目录下没有会话"，两者含义不同，前端展示也不同。
///
/// `cwd` 必须传给 agent：不传的话它返回的是**全局**最近会话，翻页上限会在够到本目录的会话
/// 之前就截断（这个坑 paseo 也踩过并写在注释里）。
pub async fn probe_acp_sessions(
    bin: &Path,
    args: &[&str],
    cwd: &Path,
    timeout_secs: u64,
) -> Option<Vec<AcpSessionSummary>> {
    // ponytail: 每次列表都起一次进程握手（实测 opencode ~2s）。导入入口是低频动作，
    // 不做连接复用；真觉得慢再挂到 detection 的缓存上。
    let mut child = crate::external_agents::spawn::AgentChild::spawn(
        crate::external_agents::spawn::cli_probe_command(bin)
            .args(args)
            .current_dir(cwd)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null()),
    )
    .ok()?;

    let mut stdin = child.stdin.take()?;
    let stdout = child.stdout.take()?;
    let mut reader = BufReader::new(stdout).lines();

    let deadline = Duration::from_secs(timeout_secs);
    let started = std::time::Instant::now();

    write_rpc(
        &mut stdin,
        1,
        "initialize",
        acp_initialize_params(AcpClientMode::Probe),
    )
    .await
    .ok()?;

    let init = read_rpc_response(&mut reader, &mut stdin, 1, started, deadline).await?;
    validate_initialize_result(&init).ok()?;
    let supports_load = init
        .get("agentCapabilities")
        .and_then(|c| c.get("loadSession"))
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    if !supports_load {
        let _ = child.start_kill();
        return None;
    }

    let cwd_text = cli_protocol_cwd(bin, cwd).to_string_lossy().into_owned();
    let mut sessions = Vec::new();
    let mut cursor: Option<String> = None;
    let mut next_id: u64 = 2;
    // 翻页上限：防止 agent 返回一个永不为空的游标把我们困在这里。
    for _ in 0..20 {
        let mut params = json!({ "cwd": cwd_text });
        if let Some(c) = cursor.as_ref() {
            params["cursor"] = json!(c);
        }
        let id = next_id;
        next_id += 1;
        write_rpc(&mut stdin, id, "session/list", params)
            .await
            .ok()?;
        let result = read_rpc_response(&mut reader, &mut stdin, id, started, deadline).await?;
        for item in result.get("sessions")?.as_array()? {
            let session_id = item.get("sessionId")?.as_str()?;
            if session_id.is_empty() {
                return None;
            }
            sessions.push(AcpSessionSummary {
                session_id: session_id.to_string(),
                cwd: item.get("cwd").and_then(Value::as_str).map(str::to_owned),
                title: item
                    .get("title")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string),
                updated_at: item
                    .get("updatedAt")
                    .and_then(Value::as_str)
                    .and_then(|value| chrono::DateTime::parse_from_rfc3339(value).ok())
                    .map(|value| value.timestamp_millis()),
            });
        }
        cursor = match result.get("nextCursor") {
            None | Some(Value::Null) => None,
            Some(cursor) => Some(cursor.as_str()?.to_owned()),
        };
        if cursor.is_none() {
            break;
        }
    }

    let _ = child.start_kill();
    Some(sessions)
}

/// 读到指定 id 的 JSON-RPC 响应为止，途中的通知一律丢弃。超时或流结束返回 `None`。
async fn read_rpc_response(
    reader: &mut Lines<impl tokio::io::AsyncBufRead + Unpin>,
    stdin: &mut (impl AsyncWrite + Unpin),
    want_id: u64,
    started: std::time::Instant,
    deadline: Duration,
) -> Option<Value> {
    acp_read_until_id(
        reader,
        stdin,
        None,
        None,
        want_id,
        deadline.saturating_sub(started.elapsed()),
    )
    .await
    .and_then(AcpHandshakeReply::into_result)
    .ok()
}

/// 用 ACP `session/load` 把一条既有会话的历史重放出来，收集期间推送的 `session/update`。
///
/// 只在**导入**时用。返回的是原始 update 负载，交给 `import_history::parse_acp_updates`
/// 转成 `ChatMessage`——协议细节留在本模块，消息形状的事归那边。
///
/// 返回 `None` = 加载失败或该 agent 不支持；`Some(vec![])` = 加载成功但**不重放历史**
/// （kimi 实测就是这样）。两者调用方要区别对待。
pub async fn probe_acp_session_history(
    bin: &Path,
    args: &[&str],
    cwd: &Path,
    session_id: &str,
    timeout_secs: u64,
) -> Option<Vec<Value>> {
    let mut child = crate::external_agents::spawn::AgentChild::spawn(
        crate::external_agents::spawn::cli_probe_command(bin)
            .args(args)
            .current_dir(cwd)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null()),
    )
    .ok()?;

    let mut stdin = child.stdin.take()?;
    let stdout = child.stdout.take()?;
    let mut reader = BufReader::new(stdout).lines();

    let result = read_acp_session_history(
        &mut reader,
        &mut stdin,
        &cli_protocol_cwd(bin, cwd),
        session_id,
        Duration::from_secs(timeout_secs),
    )
    .await;
    let _ = child.start_kill();
    result
}

async fn read_acp_session_history(
    reader: &mut Lines<impl tokio::io::AsyncBufRead + Unpin>,
    stdin: &mut (impl AsyncWrite + Unpin),
    cwd: &Path,
    session_id: &str,
    deadline: Duration,
) -> Option<Vec<Value>> {
    let started = std::time::Instant::now();

    write_rpc(
        stdin,
        1,
        "initialize",
        acp_initialize_params(AcpClientMode::Probe),
    )
    .await
    .ok()?;
    let init = read_rpc_response(reader, stdin, 1, started, deadline).await?;
    validate_initialize_result(&init).ok()?;

    write_rpc(
        stdin,
        2,
        "session/load",
        json!({
            "sessionId": session_id,
            "cwd": cwd.to_string_lossy(),
            "mcpServers": [],
        }),
    )
    .await
    .ok()?;

    // 重放的通知**大部分在响应之前**到达，但不能只读到响应就停——实测部分 agent 会在
    // 响应之后再补推。所以收到响应后再多听一小段（tail window），否则会漏掉尾巴上的消息。
    let mut updates = Vec::new();
    let mut tail_deadline: Option<std::time::Instant> = None;
    while started.elapsed() < deadline
        && tail_deadline.is_none_or(|tail| std::time::Instant::now() < tail)
    {
        match acp_next_message(reader).await.ok()? {
            AcpNext::Frame(AcpFrame::Request { id, method, params }) => {
                handle_agent_to_client_request(stdin, None, &id, &method, &params)
                    .await
                    .ok()?;
            }
            AcpNext::Frame(AcpFrame::Response { id, result })
                if id.as_u64() == Some(2) && tail_deadline.is_none() =>
            {
                let result = result.ok()?;
                let reply = result.as_object()?;
                if reply
                    .get("sessionId")
                    .is_some_and(|value| value.as_str() != Some(session_id))
                {
                    return None;
                }
                tail_deadline = Some(std::time::Instant::now() + Duration::from_secs(3));
            }
            AcpNext::Frame(AcpFrame::Notification { method, params })
                if method == "session/update" =>
            {
                if let Some(update) = acp_session_update(&params, session_id) {
                    updates.push(Value::Object(update.clone()));
                }
            }
            AcpNext::Eof => break,
            _ => {}
        }
    }

    tail_deadline.map(|_| updates)
}

#[cfg(test)]
#[path = "acp_replay_tests.rs"]
mod replay_tests;
