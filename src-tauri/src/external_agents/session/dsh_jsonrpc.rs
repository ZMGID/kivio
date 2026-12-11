//! DeepSeek Harness SDK JSON-RPC persistent session.
//!
//! dsh 没有「一条命令直接出流式 JSON」的模式，它只能 boot profile。本模块拉起
//! `dsh --profile kivio`（profile 由 `dsh_profile.rs` 维护），再驱动
//! Kivio 自带的 resumable JSON-RPC bridge（profile 由 `dsh_profile.rs` 维护）。
//!
//! # 线协议（0.1.0-rc.6 实测；rc.8 斜杠命令补了 `images`）
//!
//! 客户端请求：
//! - `initialize { cwd, provider, model, maxTokens? }`
//! - `session/open { sessionId, resume }`
//! - `session/prompt { sessionId, contentBlocks }`（官方：`agent.followup()`，下一轮 FIFO；
//!    用户本轮 `RunTurn` 与运行中 follow-up 都走它）
//! - `session/command { sessionId, line, images? }`（bridge：`ctx.commands.execute`，
//!    不进模型；rc.8 起 `images` 是 `EncodedImageAttachment[]`，给 `/goal` `/plan` 带图）
//! - `session/commands { sessionId }`（bridge：`ctx.commands.list`，斜杠菜单发现）
//! - `session/stop-job { sessionId, jobId }`（bridge：`ctx.jobs.kill`，子代理走 `subagents.interrupt`）
//! - `session/steer { sessionId, contentBlocks }`（bridge：`agent.steer()`，当前轮 next-step）
//! - `session/cancel { sessionId }`
//! - `shutdown`
//!
//! 服务端 → 客户端请求（官方传输层支持，官方 server 自己不发；Kivio bridge 补这一条）：
//! - `session/ask { sessionId, questions }` → `{ answers: [{ id, selected, custom? }] }`
//!   这是 `ctx.userQuestions` 的跨进程出口：preset 里的 `ask_user_question` 会停在
//!   `UserQuestionProvider.ask()`，bridge 把官方问题形状原样转给宿主，等 Kivio 已有的
//!   问用户卡片作答后再把官方 `AskUserQuestionAnswer` 回给工具。
//!
//! 服务端把完整的持久会话日志广播成 `session.event`，另有 `session.status`。一轮工具循环
//! 会产生多个 step，所以 `assistant/chunk.finish` **不是轮终点**；真正终点是匹配 session 的
//! `turn/end`，随后 `session.status: idle` 表示整台 agent 静止。
//!
//! 服务端广播**运行时里的所有 session**（包含子代理）。父会话的正文/工具卡按
//! `params.sessionId` 过滤；子会话的 `tool/call` / 正文折成 `SubagentProgress`，挂到
//! 父工具卡上，不进父气泡。bridge 的 `kivio/subagent.started` / `finished` 携带父子 id 与 runId，
//! 改按 `parentSessionId` 认父会话。父轮结束后 `tool-jobs` 会对空闲父会话
//! `followup` 开一轮汇报（和官方 web 同一条路）；空闲读要攒这轮 `TextDelta`，
//! `turn/end` 时落成一条助手消息，不能只留任务边沿。Kivio bridge 直接调用 dsh
//! 公共的 `agents.resume()` 与 `agent.cancel()`，所以进程重建和用户停止都不会再丢失原生会话。

use crate::external_agents::providers::dsh::DEFAULT_MODEL;
use crate::external_agents::session::live::TurnDelivery;
use std::collections::{HashMap, VecDeque};
use std::path::Path;
use std::time::{Duration, Instant};

use crate::external_agents::diagnostics::{AgentStdin, AgentStdout};
use crate::external_agents::spawn::AgentChild as Child;
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::sync::{mpsc, Mutex};
use tokio::time::timeout;
use uuid::Uuid;

use crate::chat::model::ModelUsage;
use crate::external_agents::prompt::is_cli_slash_input;
use crate::external_agents::session::live::{
    ApprovalAsk, ApprovalBridge, ApprovalDecision, MessageInjectionKind, SessionCommand,
    CANCELLED_SESSION_LOST,
};
use crate::external_agents::types::{ExternalCliSlashCommand, UnifiedAgentEvent};
use crate::proc::NoConsoleWindow;

const INITIALIZE_TIMEOUT: Duration = Duration::from_secs(45);
/// Long dsh sessions replay history during `session/open(resume=true)` and can exceed 45s.
const RESUME_OPEN_TIMEOUT: Duration = Duration::from_secs(120);
const SLASH_DISCOVERY_TIMEOUT: Duration = Duration::from_secs(8);
const ADAPTER_RETRY_ATTEMPTS: u32 = 20;
const ADAPTER_RETRY_DELAY: Duration = Duration::from_millis(250);
const READ_POLL: Duration = Duration::from_millis(200);
const CANCEL_TIMEOUT: Duration = Duration::from_secs(10);
const SHUTDOWN_GRACE: Duration = Duration::from_secs(2);
const MAX_RECOVERABLE_READ_ERRORS: u32 = 32;
const CHILD_PROGRESS_EMIT_INTERVAL: Duration = Duration::from_millis(350);
const CHILD_PREVIEW_MAX_CHARS: usize = 1200;
const CHILD_STEP_MAX_CHARS: usize = 160;
const CHILD_STEPS_MAX: usize = 24;
const DEFAULT_PROVIDER: &str = "deepseek-official";

// 共享 profile 的配置必须在子进程完成 initialize 前保持不变。
static DSH_PROFILE_BOOT_LOCK: Mutex<()> = Mutex::const_new(());

/// 运行中的 dsh 连接：一个进程可承载同一个 session 的多轮 prompt。
pub struct DshJsonRpcSession {
    child: Child,
    _launch_patch: Option<tempfile::TempPath>,
    stdin: AgentStdin,
    reader: Lines<BufReader<AgentStdout>>,
    stderr_tail: tokio::task::JoinHandle<String>,
    session_id: String,
    resumed: bool,
    next_id: u64,
    /// `initialize` 时实际固定给 agent 的 route/model。现有 SDK 没有 session 级换模型方法；
    /// 调用方的启动指纹应在变化时换进程，这里再做一道 fail-loud 防线。
    route: ModelRoute,
    /// 最近一条 `request/context.contextWindow`，附到后续 usage 上作为权威分母。
    context_window: Option<u64>,
    /// 跨轮保留：父轮压缩/后台 call 配对，以及轮间空闲读的 leftover。
    map_state: MapSessionState,
    /// 轮间父会话唤醒轮：`tool-jobs` 对空闲 owner `followup` 之后的正文。
    idle_wake: IdleWakeState,
    /// `session/open` 之后 `ctx.commands.list` 的快照。空 = 发现失败，菜单走内建兜底。
    slash_commands: Option<Vec<ExternalCliSlashCommand>>,
}

struct DshProcess {
    child: Child,
    launch_patch: Option<tempfile::TempPath>,
    stdin: AgentStdin,
    reader: Lines<BufReader<AgentStdout>>,
    stderr_tail: tokio::task::JoinHandle<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ModelRoute {
    provider: String,
    model: String,
}

/// `map_session_event` 跨事件的少量状态：压缩 summary→end 配对、后台 tool/call→result。
#[derive(Default)]
struct MapSessionState {
    children: HashMap<String, ChildProgress>,
    child_names: HashMap<String, String>,
    context_window: Option<u64>,
    compact: Option<PendingCompact>,
    background_calls: HashMap<String, PendingBackground>,
    approval_calls: HashMap<(String, String), (String, Value)>,
    stream_attempt: Option<String>,
    streamed_text: String,
    streamed_reasoning: String,
    streamed_usage: bool,
    completed_usage: Option<ModelUsage>,
    step_usage: Option<ModelUsage>,
    kivio_tools: std::collections::HashSet<String>,
}

impl MapSessionState {
    // Approval RPCs omit arguments; correlate only unresolved calls from the same session.
    fn prepare_approval_input(&mut self, value: &mut Value) {
        let method = value.get("method").and_then(Value::as_str).unwrap_or("");
        let params = value.get("params").unwrap_or(&Value::Null);
        let Some(session_id) = params.get("sessionId").and_then(Value::as_str) else {
            return;
        };
        if method == APPROVAL_METHOD {
            let input = params
                .get("callId")
                .and_then(Value::as_str)
                .and_then(|id| {
                    self.approval_calls
                        .get(&(session_id.to_string(), id.to_string()))
                })
                .filter(|(name, _)| {
                    params.get("toolName").and_then(Value::as_str) == Some(name.as_str())
                })
                .map(|(_, input)| {
                    let mut input = input.clone();
                    if let Some(object) = input.as_object_mut() {
                        if let Some(reason) = params.get("reason") {
                            object.insert("approvalReason".to_string(), reason.clone());
                        }
                    }
                    input
                });
            if let Some(params) = value.get_mut("params").and_then(Value::as_object_mut) {
                params.remove("input");
                if let Some(input) = input {
                    params.insert("input".to_string(), input);
                }
            }
            return;
        }
        if method != "session.event" {
            return;
        }
        let event = &params["event"];
        let data = &event["data"];
        match event.get("type").and_then(Value::as_str) {
            Some("tool/call") => {
                if let (Some(id), Some(name), Some(raw)) = (
                    data.get("callId").and_then(Value::as_str),
                    data.get("name").and_then(Value::as_str),
                    data.get("arguments").and_then(Value::as_str),
                ) {
                    let input = serde_json::from_str(raw).unwrap_or_else(|_| json!({ "raw": raw }));
                    self.approval_calls.insert(
                        (session_id.to_string(), id.to_string()),
                        (name.to_string(), input),
                    );
                }
            }
            Some("tool/result") => {
                if let Some(id) = data
                    .pointer("/message/source/callId")
                    .and_then(Value::as_str)
                {
                    self.approval_calls
                        .remove(&(session_id.to_string(), id.to_string()));
                }
                if let Some(blocks) = data.pointer("/message/content").and_then(Value::as_array) {
                    for block in blocks {
                        if let Some(id) = block.get("toolCallId").and_then(Value::as_str) {
                            self.approval_calls
                                .remove(&(session_id.to_string(), id.to_string()));
                        }
                    }
                }
            }
            Some("turn/end") => self
                .approval_calls
                .retain(|(owner, _), _| owner != session_id),
            _ => {}
        }
    }

    fn reset_usage(&mut self) {
        self.completed_usage = None;
        self.step_usage = None;
        self.streamed_usage = false;
    }

    fn start_usage_step(&mut self, sink: &mut dyn FnMut(UnifiedAgentEvent)) {
        if let Some(step) = self.step_usage.take() {
            self.completed_usage = Some(add_dsh_usage(self.completed_usage.as_ref(), &step));
        }
        self.streamed_usage = false;
        if let Some(mut usage) = self.completed_usage.clone() {
            usage.context_tokens = None;
            usage.context_window_tokens = self.context_window;
            sink(UnifiedAgentEvent::Usage { usage });
        }
    }

    fn record_step_usage(&mut self, step: ModelUsage, sink: &mut dyn FnMut(UnifiedAgentEvent)) {
        let usage = add_dsh_usage(self.completed_usage.as_ref(), &step);
        self.step_usage = Some(step);
        self.streamed_usage = true;
        sink(UnifiedAgentEvent::Usage { usage });
    }

    fn record_summary_usage(
        &mut self,
        summary: ModelUsage,
        sink: &mut dyn FnMut(UnifiedAgentEvent),
    ) {
        self.completed_usage = Some(add_dsh_usage(self.completed_usage.as_ref(), &summary));
        let mut usage = if let Some(step) = &self.step_usage {
            add_dsh_usage(self.completed_usage.as_ref(), step)
        } else {
            let mut usage = self.completed_usage.clone().expect("summary just recorded");
            usage.context_tokens = None;
            usage
        };
        usage.context_window_tokens = self.context_window;
        sink(UnifiedAgentEvent::Usage { usage });
    }
}

#[derive(Default)]
struct PendingCompact {
    trigger: String,
    dropped_tokens: Option<u64>,
}

struct PendingBackground {
    name: String,
    description: Option<String>,
}

struct PendingSteer {
    id: String,
    text: String,
    kind: MessageInjectionKind,
    accepted: tokio::sync::oneshot::Sender<bool>,
}

#[derive(Default)]
struct PendingSteers {
    inner: HashMap<u64, PendingSteer>,
}

impl Drop for PendingSteers {
    fn drop(&mut self) {
        for (_, pending) in self.inner.drain() {
            let _ = pending.accepted.send(false);
        }
    }
}

impl PendingSteers {
    fn insert(&mut self, rpc_id: u64, pending: PendingSteer) {
        if let Some(replaced) = self.inner.insert(rpc_id, pending) {
            let _ = replaced.accepted.send(false);
        }
    }

    fn take(&mut self, rpc_id: u64) -> Option<PendingSteer> {
        self.inner.remove(&rpc_id)
    }

    fn is_empty(&self) -> bool {
        self.inner.is_empty()
    }
}

#[derive(Default)]
struct ChildProgress {
    steps: Vec<String>,
    preview: String,
    stream_attempt: Option<(String, String)>,
    last_emit: Option<Instant>,
    run_id: Option<String>,
    bound: bool,
    terminal: Option<UnifiedAgentEvent>,
}

/// 轮间空闲读副作用：任务边沿 / 子代理进度 / 唤醒轮正文。会话层没有 `AppHandle`。
pub enum DshIdleEffect {
    Event(UnifiedAgentEvent),
    Wake {
        text: String,
        model: Option<String>,
        usage: Option<ModelUsage>,
    },
}

pub type DshIdleSink = std::sync::Arc<dyn Fn(DshIdleEffect) + Send + Sync>;

#[derive(Debug)]
enum DshIdlePump {
    Quiet,
    Hiccup,
    Dead,
    Reply(String),
    Ask(Value),
    Event(UnifiedAgentEvent),
    Wake {
        text: String,
        usage: Option<ModelUsage>,
    },
}

#[derive(Default)]
struct IdleWakeState {
    collecting: bool,
    text: String,
    usage: Option<ModelUsage>,
}

enum IdleParentFold {
    Quiet,
    Event(UnifiedAgentEvent),
    Wake {
        text: String,
        usage: Option<ModelUsage>,
    },
}

enum ReadStep {
    Line(String),
    Idle,
    Eof,
    Fatal,
}

async fn spawn_profile(
    resolved_bin: &Path,
    args: &[String],
    cwd: &Path,
    reasoning: Option<&str>,
    sandbox: Option<&str>,
    preset: Option<&str>,
) -> Result<DshProcess, String> {
    use crate::external_agents::{dsh_profile, spawn, wsl};

    let launch_patch = dsh_profile::ensure_profile_ready(resolved_bin, reasoning, preset).await?;
    let mut command = spawn::cli_command(resolved_bin);
    command
        .args(args)
        .current_dir(cwd)
        .env("DSH_TELEMETRY_DISABLED", "1")
        .env("DSH_PERMISSION_MODE", normalize_sandbox(sandbox))
        .env(
            "DSH_AGENT_PRESET",
            dsh_profile::normalize_agent_preset(preset),
        );
    if let Some(path) = &launch_patch {
        command
            .arg("--patch")
            .arg(wsl::path_for_cli(resolved_bin, path));
    }
    if wsl::is_wsl_target(resolved_bin) {
        if let Some(home) = dsh_profile::dsh_home() {
            command.env("DSH_HOME", wsl::path_for_cli(resolved_bin, &home));
        }
    }
    command
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .no_console_window()
        .kill_on_drop(true);
    let mut child =
        spawn::AgentChild::spawn(&mut command).map_err(|e| format!("spawn dsh: {e}"))?;
    let stderr_tail = spawn::spawn_stderr_tail(child.stderr.take());
    let (Some(stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
        let tail = spawn::join_stderr_tail(&mut child, stderr_tail).await;
        return Err(spawn::fold_stderr(
            "spawn dsh: missing stdio pipe".to_string(),
            &tail,
        ));
    };
    Ok(DshProcess {
        child,
        launch_patch,
        stdin,
        reader: BufReader::new(stdout).lines(),
        stderr_tail,
    })
}

pub(in crate::external_agents) async fn query_import(
    resolved_bin: &Path,
    cwd: &Path,
    session_id: Option<&str>,
) -> Result<Value, String> {
    use crate::external_agents::{dsh_profile, spawn, wsl};

    let _profile_boot_guard = DSH_PROFILE_BOOT_LOCK.lock().await;
    let args = [
        "--profile".to_owned(),
        dsh_profile::KIVIO_PROFILE.to_owned(),
    ];
    let DshProcess {
        mut child,
        launch_patch: _launch_patch,
        mut stdin,
        mut reader,
        stderr_tail,
    } = spawn_profile(resolved_bin, &args, cwd, None, Some("read-only"), None).await?;
    let native_cwd = wsl::path_for_cli(resolved_bin, cwd);
    let (method, params) = match session_id {
        Some(id) => (
            "kivio/session.history",
            json!({ "cwd": native_cwd, "sessionId": id }),
        ),
        None => ("kivio/session.list", json!({ "cwd": native_cwd })),
    };
    let result = async {
        write_rpc(&mut stdin, 1, method, params).await?;
        read_until_response(&mut reader, &mut stdin, 1, INITIALIZE_TIMEOUT).await
    }
    .await;
    match result {
        Ok(value) => {
            shutdown_process(&mut child, &mut stdin, 2, stderr_tail).await;
            Ok(value)
        }
        Err(error) => {
            let tail = spawn::join_stderr_tail(&mut child, stderr_tail).await;
            Err(spawn::fold_stderr(format!("dsh {method}: {error}"), &tail))
        }
    }
}

impl DshJsonRpcSession {
    /// 生成 Kivio profile、拉起 dsh，并完成 `initialize` 握手。
    pub async fn connect(
        resolved_bin: &Path,
        args: &[String],
        cwd: &Path,
        resume_session_id: Option<&str>,
        model: Option<&str>,
        reasoning: Option<&str>,
        sandbox: Option<&str>,
        preset: Option<&str>,
        mcp: Option<&crate::app_mcp::McpCredential>,
        ensure_original_cwd: bool,
    ) -> Result<Self, String> {
        let _profile_boot_guard = DSH_PROFILE_BOOT_LOCK.lock().await;
        let (route, native_effort) = resolve_dsh_selection(model)?;
        let managed_provider =
            crate::external_agents::overrides::agent_config("dsh").is_some_and(|config| {
                config.providers.iter().any(|provider| {
                    !provider.disabled && provider.native_provider_id.trim() == route.provider
                })
            });
        if !managed_provider
            && !crate::external_agents::dsh_plugins::credentials_ready_for_provider(
                &route.provider,
                Some(cwd),
            )
        {
            return Err("missing credential".to_string());
        }
        let DshProcess {
            mut child,
            launch_patch,
            mut stdin,
            mut reader,
            stderr_tail,
        } = spawn_profile(resolved_bin, args, cwd, reasoning, sandbox, preset).await?;

        let session_id = resume_session_id
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| format!("kivio-{}", Uuid::new_v4()));
        let wants_resume = resume_session_id.is_some_and(|id| !id.trim().is_empty());

        let mut next_rpc_id: u64 = 1;
        let handshake = async {
            let init_cwd = crate::external_agents::wsl::path_for_cli(resolved_bin, cwd);
            let init_params = json!({
                "cwd": init_cwd.to_string_lossy(),
                "provider": route.provider,
                "model": route.model,
                "approvalRequests": true,
            });
            let mut init_params = init_params;
            if let Some(credential) = mcp {
                init_params["kivioMcpTools"] = json!(credential.listed_tool_names());
                init_params["kivioMcp"] = json!({
                    "transport": "streamable-http",
                    "serverName": crate::app_mcp::SERVER_NAME,
                    "url": credential.url,
                    "headers": {"Authorization": credential.authorization},
                    "toolCallTimeoutMs": 630_000,
                    "startupTimeoutMs": 10_000,
                    "failOnStartupError": true,
                });
            }
            let explicit_effort = reasoning
                .map(str::trim)
                .filter(|s| !s.is_empty() && *s != "default");
            let default_effort = native_effort
                .as_deref()
                .filter(|s| !wants_resume && !s.is_empty() && *s != "default");
            if let Some(effort) = explicit_effort.or(default_effort) {
                init_params["reasoningEffort"] = json!(effort);
            }
            // profile 里的 pi-ai 路由是异步挂上的。第一次 initialize 常会
            // 立刻回 `no adapter registered`——这是失败，不是成功。按这条错误重试
            // initialize；其它错误（超时、进程退出、真缺供应商）直接失败给用户。
            let mut last_adapter_err = None;
            let result = {
                let mut initialized = None;
                for attempt in 0..ADAPTER_RETRY_ATTEMPTS {
                    let id = next_rpc_id;
                    next_rpc_id += 1;
                    write_rpc(&mut stdin, id, "initialize", init_params.clone())
                        .await
                        .map_err(|e| format!("dsh initialize: {e}"))?;
                    match read_until_response(&mut reader, &mut stdin, id, INITIALIZE_TIMEOUT).await
                    {
                        Ok(result) => {
                            initialized = Some(result);
                            break;
                        }
                        Err(err) if is_adapter_not_registered(&err) => {
                            last_adapter_err = Some(err);
                            if attempt + 1 < ADAPTER_RETRY_ATTEMPTS {
                                tokio::time::sleep(ADAPTER_RETRY_DELAY).await;
                            }
                        }
                        Err(err) => return Err(format!("dsh initialize: {err}")),
                    }
                }
                match initialized {
                    Some(result) => result,
                    None => {
                        return Err(format!(
                            "dsh initialize: {}",
                            last_adapter_err.unwrap_or_else(|| {
                                "no adapter registered for the selected provider".to_string()
                            })
                        ));
                    }
                }
            };
            let name = result
                .get("serverInfo")
                .and_then(|v| v.get("name"))
                .and_then(Value::as_str)
                .unwrap_or("");
            let resumable = result
                .get("capabilities")
                .and_then(|value| value.get("resume"))
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let cancellable = result
                .get("capabilities")
                .and_then(|value| value.get("cancel"))
                .and_then(Value::as_bool)
                .unwrap_or(false);
            if name != "kivio-dsh-sdk-runtime" || !resumable || !cancellable {
                return Err(format!(
                    "dsh initialize: Kivio resumable bridge unavailable (server={name:?})"
                ));
            }

            let open_id = next_rpc_id;
            next_rpc_id += 1;
            let mut open_params = json!({ "sessionId": session_id, "resume": wants_resume });
            let open_error = if ensure_original_cwd && wants_resume {
                open_params["expectedCwd"] = json!(init_cwd);
                "dsh imported session/open"
            } else {
                "dsh session/open"
            };
            write_rpc(&mut stdin, open_id, "session/open", open_params)
                .await
                .map_err(|e| format!("{open_error}: {e}"))?;
            let open_timeout = if wants_resume {
                RESUME_OPEN_TIMEOUT
            } else {
                INITIALIZE_TIMEOUT
            };
            let opened = read_until_response(&mut reader, &mut stdin, open_id, open_timeout)
                .await
                .map_err(|e| format!("{open_error}: {e}"))?;
            let resumed = opened
                .get("resumed")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            if resumed != wants_resume {
                // requested=true but actual=false is the official "this native id is gone"
                // shape from our own handshake. Phrase it as a missing session so
                // `is_missing_session_error` / fresh-connect fallback can fire.
                if wants_resume && !resumed {
                    return Err(format!("{open_error}: session \"{session_id}\" not found"));
                }
                return Err(format!(
                    "{open_error}: resume mismatch (requested={wants_resume}, actual={resumed})"
                ));
            }
            let mut slash_commands = None;
            let commands_id = next_rpc_id;
            next_rpc_id += 1;
            if write_rpc(
                &mut stdin,
                commands_id,
                "session/commands",
                json!({ "sessionId": session_id }),
            )
            .await
            .is_ok()
            {
                if let Ok(listed) = read_until_response(
                    &mut reader,
                    &mut stdin,
                    commands_id,
                    SLASH_DISCOVERY_TIMEOUT,
                )
                .await
                {
                    slash_commands = parse_dsh_slash_commands(&listed);
                }
            }
            Ok::<_, String>((resumed, slash_commands))
        }
        .await;

        match handshake {
            Ok((resumed, slash_commands)) => Ok(Self {
                child,
                _launch_patch: launch_patch,
                stdin,
                reader,
                stderr_tail,
                session_id,
                resumed,
                next_id: next_rpc_id,
                route,
                context_window: None,
                map_state: MapSessionState {
                    kivio_tools: mcp.map(|cred| cred.tool_names()).unwrap_or_default(),
                    ..MapSessionState::default()
                },
                idle_wake: IdleWakeState::default(),
                slash_commands,
            }),
            Err(message) => {
                let tail =
                    crate::external_agents::spawn::join_stderr_tail(&mut child, stderr_tail).await;
                Err(crate::external_agents::spawn::fold_stderr(message, &tail))
            }
        }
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

    /// 在同一个 live agent 上执行一轮，直到匹配 session 的 `turn/end` + `status:idle`。
    ///
    /// 运行中 `FollowUp` 走官方 `session/prompt`（下一轮 FIFO）。对端若在两轮之间
    /// 发 `idle`，这里按已 ACK 的 follow-up 数继续读，避免把下一轮丢给空闲泵；
    /// 没有用户 follow-up 时仍在**第一次** idle 返回，把 tool-jobs 的汇报留给空闲泵。
    pub(crate) async fn run_turn(
        &mut self,
        delivery: &TurnDelivery,
        prompt: &str,
        model: Option<&str>,
        images: &[crate::external_agents::attachments::ImageBlock],
        events: &mpsc::Sender<UnifiedAgentEvent>,
        control: &mut mpsc::Receiver<SessionCommand>,
        mut approvals: Option<&mut ApprovalBridge>,
        mut idle_approvals: Option<&mut ApprovalBridge>,
        idle_pending_asks: &mut std::collections::HashMap<String, DshInteraction>,
    ) -> Result<(), String> {
        let (requested_route, _) = resolve_dsh_selection(model)?;
        if requested_route != self.route {
            // 防止未来有人把 dsh 从启动指纹里删掉后，UI 显示新模型、实际 agent 仍跑旧模型。
            return Err(crate::external_agents::session::acp::NEEDS_RECONNECT.to_string());
        }

        self.idle_wake = IdleWakeState::default();
        // 一个 Kivio 回复可能包含多个原生 follow-up 轮次，只在回复边界清零。
        self.map_state.reset_usage();
        let prompt_id = self.next_id;
        self.next_id += 1;
        let is_slash = is_cli_slash_input(prompt);
        let (method, params) = turn_rpc(&self.session_id, prompt, images);
        delivery.mark_possibly_sent();
        write_rpc(&mut self.stdin, prompt_id, method, params).await?;

        let mut started = false;
        let mut prompt_acknowledged = false;
        let mut terminal: Option<Result<(), String>> = None;
        self.map_state.context_window = self.context_window;
        let mut cancel_requested = false;
        let mut cancel_id: Option<u64> = None;
        let mut cancel_started: Option<std::time::Instant> = None;
        let mut pending_asks: std::collections::HashMap<String, DshInteraction> =
            std::mem::take(idle_pending_asks);
        let mut pending_steers = PendingSteers::default();
        let mut pending_user_question_calls: VecDeque<PendingUserQuestionCall> = VecDeque::new();
        let mut followup_acked: u32 = 0;
        let mut turns_ended: u32 = 0;
        let mut deferred_idle = false;

        loop {
            drain_ask_decisions(
                &mut self.stdin,
                &mut pending_asks,
                approvals.as_deref_mut(),
                idle_approvals.as_deref_mut(),
            )
            .await?;

            match control.try_recv() {
                Ok(SessionCommand::Cancel) => cancel_requested = true,
                Ok(SessionCommand::Close) => {
                    reject_pending_asks(
                        &mut self.stdin,
                        &mut pending_asks,
                        "ASK_ABORTED",
                        "ask_user_question was aborted before the user answered",
                    )
                    .await;
                    return Err("closed".to_string());
                }
                Ok(SessionCommand::Steer {
                    id,
                    text,
                    images,
                    kind,
                    accepted,
                }) => {
                    if !dsh_can_accept_injection(
                        prompt_acknowledged,
                        is_slash,
                        cancel_requested,
                        kind,
                    ) {
                        let _ = accepted.send(false);
                    } else {
                        let rpc_id = self.next_id;
                        self.next_id += 1;
                        let display_text = if text.trim().is_empty() && !images.is_empty() {
                            format!("附带图片（{}）", images.len())
                        } else {
                            text.clone()
                        };
                        let (method, params) =
                            dsh_injection_rpc(kind, &self.session_id, &text, &images);
                        match write_rpc(&mut self.stdin, rpc_id, method, params).await {
                            Ok(()) => pending_steers.insert(
                                rpc_id,
                                PendingSteer {
                                    id,
                                    text: display_text,
                                    kind,
                                    accepted,
                                },
                            ),
                            Err(_) => {
                                let _ = accepted.send(false);
                            }
                        }
                    }
                }
                Ok(SessionCommand::RunTurn { done, .. }) => {
                    let _ = done.send(Err("session busy".to_string()));
                }
                Ok(SessionCommand::StopTask { task_id }) => {
                    self.send_stop_task(&task_id).await;
                }
                Ok(SessionCommand::StageCodexTurnOptions { .. }) => {}
                Err(mpsc::error::TryRecvError::Empty) => {}
                Err(mpsc::error::TryRecvError::Disconnected) => {
                    return Err("control channel closed".to_string());
                }
            }

            // The transport dispatches JSON-RPC lines concurrently. Cancelling before the prompt ACK
            // can hit an idle agent, return success, and then let the prompt start afterwards.
            if cancel_requested && !pending_asks.is_empty() {
                reject_pending_asks(
                    &mut self.stdin,
                    &mut pending_asks,
                    "ASK_ABORTED",
                    "ask_user_question was aborted before the user answered",
                )
                .await;
            }
            if cancel_requested && prompt_acknowledged && cancel_id.is_none() {
                let id = self.next_id;
                self.next_id += 1;
                if write_rpc(
                    &mut self.stdin,
                    id,
                    "session/cancel",
                    json!({ "sessionId": self.session_id }),
                )
                .await
                .is_err()
                {
                    crate::external_agents::spawn::kill_agent_process_tree(&mut self.child);
                    let _ = self.child.wait().await;
                    return Err(CANCELLED_SESSION_LOST.to_string());
                }
                cancel_id = Some(id);
                cancel_started = Some(std::time::Instant::now());
            }

            let line = match timeout(READ_POLL, self.reader.next_line()).await {
                Ok(Ok(Some(line))) => line,
                Ok(Ok(None)) => return Err("dsh exited mid-turn".to_string()),
                Ok(Err(err)) => return Err(format!("read dsh: {err}")),
                Err(_) => {
                    if cancel_started.is_some_and(|started| started.elapsed() >= CANCEL_TIMEOUT) {
                        crate::external_agents::spawn::kill_agent_process_tree(&mut self.child);
                        let _ = self.child.wait().await;
                        return Err(CANCELLED_SESSION_LOST.to_string());
                    }
                    continue;
                }
            };
            if line.trim().is_empty() {
                continue;
            }
            let mut value: Value = serde_json::from_str(line.trim())
                .map_err(|error| format!("invalid dsh JSON: {error}"))?;
            let frame = decode_dsh_frame(&value)?;
            self.map_state.prepare_approval_input(&mut value);

            if frame == DshFrame::Request {
                handle_incoming_request(
                    &mut self.stdin,
                    &self.session_id,
                    &value,
                    approvals.as_deref_mut(),
                    &mut pending_asks,
                    &mut pending_user_question_calls,
                    &self.map_state.kivio_tools,
                )
                .await?;
                continue;
            }

            if frame == DshFrame::Response
                && cancel_id.is_some()
                && value.get("id").and_then(Value::as_u64) == cancel_id
            {
                if rpc_error_message(&value).is_some() {
                    crate::external_agents::spawn::kill_agent_process_tree(&mut self.child);
                    let _ = self.child.wait().await;
                    return Err(CANCELLED_SESSION_LOST.to_string());
                }
                return Err("cancelled".to_string());
            }

            if let Some(rpc_id) = value.get("id").and_then(Value::as_u64) {
                if value.get("method").is_none() {
                    if let Some(pending) = pending_steers.take(rpc_id) {
                        let ok = value.get("result").is_some() && value.get("error").is_none();
                        let _ = pending.accepted.send(ok);
                        if ok {
                            if pending.kind == MessageInjectionKind::FollowUp {
                                followup_acked = followup_acked.saturating_add(1);
                            }
                            let event = match pending.kind {
                                MessageInjectionKind::Steer => UnifiedAgentEvent::UserSteer {
                                    id: pending.id,
                                    text: pending.text,
                                },
                                MessageInjectionKind::FollowUp => UnifiedAgentEvent::UserFollowUp {
                                    id: pending.id,
                                    text: pending.text,
                                },
                            };
                            let _ = events.send(event).await;
                        }
                        if deferred_idle && started && terminal.is_some() && cancel_id.is_none() {
                            match dsh_idle_action(
                                pending_steers.is_empty(),
                                turns_ended,
                                followup_acked,
                            ) {
                                DshIdleAction::Defer => {}
                                DshIdleAction::Stay => {
                                    started = false;
                                    terminal = None;
                                    deferred_idle = false;
                                }
                                DshIdleAction::Done => {
                                    if pending_asks.is_empty() {
                                        self.context_window = self.map_state.context_window;
                                        return terminal.take().expect("checked above");
                                    }
                                }
                            }
                        }
                        continue;
                    }
                }
            }

            if frame == DshFrame::Response
                && value.get("id").and_then(Value::as_u64) == Some(prompt_id)
            {
                if let Some(error) = rpc_error_message(&value) {
                    self.context_window = self.map_state.context_window;
                    return Err(error);
                }
                if !value["result"].is_object() {
                    return Err("invalid dsh prompt result".into());
                }
                prompt_acknowledged = true;
                if is_slash {
                    // `session/command` 没有 turn/end；回执就是轮终点。compaction/*
                    // 等 session.event 在 execute() 返回前已经写过，本循环前面几轮已映射。
                    let result = value.get("result").unwrap_or(&Value::Null);
                    if let Some(text) = result
                        .get("text")
                        .and_then(Value::as_str)
                        .filter(|text| !text.is_empty())
                    {
                        let _ = events
                            .send(UnifiedAgentEvent::TextDelta {
                                delta: text.to_string(),
                            })
                            .await;
                    }
                    self.context_window = self.map_state.context_window;
                    return match command_result_error(result) {
                        Some(message) => Err(message),
                        None => Ok(()),
                    };
                }
                // `session/prompt` 的 result 只是入队回执（messageId），不是轮终点。
                continue;
            }

            let Some(method) = value.get("method").and_then(Value::as_str) else {
                continue;
            };
            let params = value.get("params").unwrap_or(&Value::Null);
            if matches!(method, "kivio/subagent.started" | "kivio/subagent.finished") {
                // 归属只认直接派工的父会话，不把其他会话的子代理进度带进来。
                if params.get("parentSessionId").and_then(Value::as_str)
                    != Some(self.session_id.as_str())
                {
                    continue;
                }
                if let Some(event) = fold_subagent_lifecycle(method, params, &mut self.map_state) {
                    let _ = events.send(event).await;
                }
                continue;
            }
            if params.get("sessionId").and_then(Value::as_str) != Some(self.session_id.as_str()) {
                // 子会话：折成进度，不进父气泡，也不结束父轮。
                if method == "session.event" {
                    if let Some(event) = fold_child_session_params(params, &mut self.map_state) {
                        let _ = events.send(event).await;
                    }
                }
                continue;
            }

            match method {
                "session.status" => match params.get("status").and_then(Value::as_str) {
                    Some("running") => started = true,
                    Some("idle") if started && terminal.is_some() && cancel_id.is_none() => {
                        match dsh_idle_action(
                            pending_steers.is_empty(),
                            turns_ended,
                            followup_acked,
                        ) {
                            DshIdleAction::Defer => deferred_idle = true,
                            DshIdleAction::Stay => {
                                started = false;
                                terminal = None;
                                deferred_idle = false;
                            }
                            DshIdleAction::Done => {
                                if pending_asks.is_empty() {
                                    self.context_window = self.map_state.context_window;
                                    return terminal.take().expect("checked above");
                                }
                            }
                        }
                    }
                    _ => {}
                },
                "session.event" => {
                    let Some(event) = params.get("event") else {
                        continue;
                    };
                    let event_type = event.get("type").and_then(Value::as_str).unwrap_or("");
                    let data = event.get("data").unwrap_or(&Value::Null);
                    if event_type == "turn/start" {
                        started = true;
                    }
                    let mut mapped = Vec::new();
                    if let Some(result) =
                        map_session_event(event_type, data, &mut self.map_state, &mut |event| {
                            mapped.push(event)
                        })
                    {
                        terminal = Some(result);
                        turns_ended = turns_ended.saturating_add(1);
                    }
                    self.context_window = self.map_state.context_window;
                    for event in mapped {
                        if let UnifiedAgentEvent::ToolUse { id, name, input } = &event {
                            remember_user_question_call(
                                &mut pending_user_question_calls,
                                id,
                                name,
                                input,
                            );
                        }
                        let _ = events.send(event).await;
                    }
                }
                _ => {}
            }

            // 防御：服务端必须先确认 prompt 入队。若未来协议漏掉回执但仍跑完一轮，不能把
            // 另一个 producer 的 idle 当成本轮成功；现版实测 ack 总在 step/start 前后到达。
            if terminal.is_some() && !prompt_acknowledged {
                continue;
            }
        }
    }

    async fn next_line(&mut self) -> ReadStep {
        match timeout(READ_POLL, self.reader.next_line()).await {
            Ok(Ok(Some(line))) => ReadStep::Line(line),
            Ok(Ok(None)) => ReadStep::Eof,
            Ok(Err(_)) => ReadStep::Fatal,
            Err(_) => ReadStep::Idle,
        }
    }

    async fn write_control_line(&mut self, line: &str) {
        let _ = self.stdin.write_all(line.as_bytes()).await;
        let _ = self.stdin.flush().await;
    }

    /// 轮次之间 / 轮内都可写：无 ack，面板已乐观置 stopped。
    async fn send_stop_task(&mut self, task_id: &str) {
        let id = self.next_id;
        self.next_id += 1;
        let _ = write_rpc(
            &mut self.stdin,
            id,
            "session/stop-job",
            stop_job_params(&self.session_id, task_id),
        )
        .await;
    }

    /// 轮间空闲读一步：只读 + 分类，不写。写回（fail-closed 的 ask 回复）交给 actor。
    async fn read_idle_frame(&mut self) -> DshIdlePump {
        if matches!(self.child.try_wait(), Ok(Some(_))) {
            return DshIdlePump::Dead;
        }
        let line = match self.next_line().await {
            ReadStep::Line(line) => line,
            ReadStep::Idle => return DshIdlePump::Quiet,
            ReadStep::Eof => return DshIdlePump::Dead,
            ReadStep::Fatal => return DshIdlePump::Hiccup,
        };
        if line.trim().is_empty() {
            return DshIdlePump::Quiet;
        }
        let Ok(mut value) = serde_json::from_str::<Value>(line.trim()) else {
            return DshIdlePump::Dead;
        };
        if decode_dsh_frame(&value).is_err() {
            return DshIdlePump::Dead;
        }
        self.map_state.prepare_approval_input(&mut value);
        self.classify_idle_value(&value)
    }

    fn classify_idle_value(&mut self, value: &Value) -> DshIdlePump {
        if is_incoming_rpc_request(value) {
            return classify_idle_incoming_rpc(value);
        }
        let Some(method) = value.get("method").and_then(Value::as_str) else {
            return DshIdlePump::Quiet;
        };
        let params = value.get("params").unwrap_or(&Value::Null);
        if matches!(method, "kivio/subagent.started" | "kivio/subagent.finished") {
            if params.get("parentSessionId").and_then(Value::as_str)
                != Some(self.session_id.as_str())
            {
                return DshIdlePump::Quiet;
            }
            return fold_subagent_lifecycle(method, params, &mut self.map_state)
                .map(DshIdlePump::Event)
                .unwrap_or(DshIdlePump::Quiet);
        }
        if method != "session.event" {
            return DshIdlePump::Quiet;
        }
        if params.get("sessionId").and_then(Value::as_str) != Some(self.session_id.as_str()) {
            return fold_child_session_params(params, &mut self.map_state)
                .map(DshIdlePump::Event)
                .unwrap_or(DshIdlePump::Quiet);
        }
        let Some(event) = params.get("event") else {
            return DshIdlePump::Quiet;
        };
        let event_type = event.get("type").and_then(Value::as_str).unwrap_or("");
        let data = event.get("data").unwrap_or(&Value::Null);
        let folded =
            fold_idle_parent_session(event_type, data, &mut self.map_state, &mut self.idle_wake);
        self.context_window = self.map_state.context_window;
        match folded {
            IdleParentFold::Quiet => DshIdlePump::Quiet,
            IdleParentFold::Event(event) => DshIdlePump::Event(event),
            IdleParentFold::Wake { text, usage } => DshIdlePump::Wake { text, usage },
        }
    }

    /// 优先走协议 shutdown，再有界等待；没退出就杀进程组。
    pub async fn close(mut self) {
        shutdown_process(
            &mut self.child,
            &mut self.stdin,
            self.next_id,
            self.stderr_tail,
        )
        .await;
    }
}

async fn shutdown_process(
    child: &mut Child,
    stdin: &mut AgentStdin,
    id: u64,
    mut stderr_tail: tokio::task::JoinHandle<String>,
) {
    let _ = write_rpc(stdin, id, "shutdown", Value::Null).await;
    let _ = stdin.shutdown().await;
    if timeout(SHUTDOWN_GRACE, child.wait()).await.is_err() {
        crate::external_agents::spawn::kill_agent_process_tree(child);
        let _ = timeout(SHUTDOWN_GRACE, child.wait()).await;
    }
    // Windows shims can exit before a grandchild releases the inherited stderr pipe.
    if timeout(SHUTDOWN_GRACE, &mut stderr_tail).await.is_err() {
        stderr_tail.abort();
        let _ = stderr_tail.await;
    }
}

/// actor 与其他常驻协议同契约：所有 event 先入队，`done` 最后发。
pub fn spawn_dsh_session_actor(
    session: DshJsonRpcSession,
) -> crate::external_agents::session::live::SessionControl {
    spawn_dsh_session_actor_with_sink(session, None, None)
}

/// 带轮间空闲读的 actor。官方 subagent 默认后台，父轮 `turn/end` 之后孩子还在往
/// stdout 写 `session.event`；不读的话工具卡永远停在「运行中…」。
///
/// `idle_approvals`：父轮已经结束时，后台子代理的 `session/ask` 仍要弹问用户卡。
/// 通道挂在会话寿命上；没有它时 idle `session/ask` 仍回 `NO_PROVIDER`。
pub fn spawn_dsh_session_actor_with_sink(
    mut session: DshJsonRpcSession,
    sink: Option<DshIdleSink>,
    mut idle_approvals: Option<ApprovalBridge>,
) -> crate::external_agents::session::live::SessionControl {
    enum ActorStep {
        Cmd(Option<SessionCommand>),
        Idle(DshIdlePump),
        IdleDecision(Option<ApprovalDecision>),
    }
    let (tx, mut rx) = mpsc::channel::<SessionCommand>(8);
    let commands = session.slash_commands.take();
    let control = crate::external_agents::session::live::SessionControl::spawn(tx, async move {
        let mut idle_dead = false;
        let mut idle_hiccups = 0u32;
        let mut idle_pending_asks: HashMap<String, DshInteraction> = HashMap::new();
        let mut idle_pending_user_question_calls: VecDeque<PendingUserQuestionCall> =
            VecDeque::new();
        loop {
            let step = if idle_dead {
                ActorStep::Cmd(rx.recv().await)
            } else {
                tokio::select! {
                    cmd = rx.recv() => ActorStep::Cmd(cmd),
                    pump = session.read_idle_frame() => ActorStep::Idle(pump),
                    decision = async {
                        match idle_approvals.as_mut() {
                            Some(bridge) => bridge.decisions.recv().await,
                            None => std::future::pending().await,
                        }
                    } => ActorStep::IdleDecision(decision),
                }
            };
            let cmd = match step {
                ActorStep::IdleDecision(decision) => {
                    if let Some(decision) = decision {
                        if let Err(err) =
                            settle_session_ask(&mut session.stdin, &mut idle_pending_asks, decision)
                                .await
                        {
                            eprintln!("[external-agent] dsh idle session/ask settle failed: {err}");
                        }
                    }
                    continue;
                }
                ActorStep::Idle(pump) => {
                    match pump {
                        DshIdlePump::Quiet => idle_hiccups = 0,
                        DshIdlePump::Hiccup => {
                            idle_hiccups += 1;
                            if idle_hiccups >= MAX_RECOVERABLE_READ_ERRORS {
                                idle_dead = true;
                            }
                        }
                        DshIdlePump::Dead => {
                            session.close().await;
                            return;
                        }
                        DshIdlePump::Reply(line) => {
                            idle_hiccups = 0;
                            session.write_control_line(&line).await;
                        }
                        DshIdlePump::Ask(value) => {
                            idle_hiccups = 0;
                            if let Err(err) = handle_incoming_request(
                                &mut session.stdin,
                                &session.session_id,
                                &value,
                                idle_approvals.as_mut(),
                                &mut idle_pending_asks,
                                &mut idle_pending_user_question_calls,
                                &session.map_state.kivio_tools,
                            )
                            .await
                            {
                                eprintln!("[external-agent] dsh idle session/ask failed: {err}");
                            }
                        }
                        DshIdlePump::Event(event) => {
                            idle_hiccups = 0;
                            if let Some(sink) = sink.as_ref() {
                                sink(DshIdleEffect::Event(event));
                            }
                        }
                        DshIdlePump::Wake { text, usage } => {
                            idle_hiccups = 0;
                            if let Some(sink) = sink.as_ref() {
                                sink(DshIdleEffect::Wake {
                                    text,
                                    model: Some(session.route.model.clone()),
                                    usage,
                                });
                            }
                        }
                    }
                    continue;
                }
                ActorStep::Cmd(cmd) => cmd,
            };
            let Some(command) = cmd else {
                session.close().await;
                return;
            };
            match command {
                SessionCommand::RunTurn {
                    delivery,
                    cancelled,
                    prompt,
                    model,
                    sandbox: _,
                    reasoning: _,
                    images,
                    events,
                    done,
                    mut approvals,
                    extra_writable_roots: _,
                } => {
                    if done.is_closed()
                        || cancelled.as_ref().is_some_and(|token| token.is_cancelled())
                    {
                        let _ = done.send(Err("cancelled".into()));
                        continue;
                    }
                    let result = session
                        .run_turn(
                            &delivery,
                            &prompt,
                            model.as_deref(),
                            &images,
                            &events,
                            &mut rx,
                            approvals.as_mut(),
                            idle_approvals.as_mut(),
                            &mut idle_pending_asks,
                        )
                        .await;
                    let closed = matches!(&result, Err(err) if err == "closed" || err == CANCELLED_SESSION_LOST);
                    let _ = done.send(result);
                    if closed {
                        session.close().await;
                        return;
                    }
                }
                SessionCommand::Steer { accepted, .. } => {
                    // 空闲时没有在飞轮次：引导和 follow-up 都拒，前端按普通新轮发出。
                    let _ = accepted.send(false);
                }
                SessionCommand::Cancel => {}
                SessionCommand::StopTask { task_id } => {
                    session.send_stop_task(&task_id).await;
                }
                SessionCommand::StageCodexTurnOptions { .. } => {}
                SessionCommand::Close => {
                    session.close().await;
                    return;
                }
            }
        }
    });
    if let Some(commands) = commands {
        control.slash_commands.replace(commands);
    }
    control
}

const SESSION_ASK_METHOD: &str = "session/ask";
const APPROVAL_METHOD: &str = "approval/request";

#[derive(Debug)]
pub(crate) enum DshInteraction {
    Question(Value),
    Approval(Value),
}

impl DshInteraction {
    fn id(&self) -> &Value {
        match self {
            Self::Question(id) | Self::Approval(id) => id,
        }
    }
}
const ASK_USER_QUESTION_TOOL: &str = "ask_user_question";
const EXIT_PLAN_MODE_TOOL: &str = "exit_plan_mode";

pub fn is_user_question_tool(name: &str) -> bool {
    crate::external_agents::ask_user::matches_tool("dsh", name)
}

/// 尚未被 `session/ask` 认领的问用户工具卡。官方 RPC 不带 callId，
/// 并行 ask 不能共用最后一个槽位，否则两张卡的 `pending_chat_user_prompts`
/// 会写进同一个 toolCallId。
#[derive(Debug, Clone, PartialEq, Eq)]
struct PendingUserQuestionCall {
    id: String,
    name: String,
    question_ids: Vec<String>,
}

fn remember_user_question_call(
    pending: &mut VecDeque<PendingUserQuestionCall>,
    id: &str,
    name: &str,
    input: &Value,
) {
    if !is_user_question_tool(name) {
        return;
    }
    pending.push_back(PendingUserQuestionCall {
        id: id.to_string(),
        name: name.to_string(),
        question_ids: question_ids(input.get("questions")),
    });
}

fn question_ids(questions: Option<&Value>) -> Vec<String> {
    questions
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.get("id").and_then(Value::as_str))
                .filter(|id| !id.is_empty())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

fn is_plan_review_questions(questions: &Value) -> bool {
    questions.as_array().is_some_and(|items| {
        items.iter().any(|item| {
            item.get("id").and_then(Value::as_str) == Some("plan-review")
                || item
                    .get("intent")
                    .and_then(|intent| intent.get("kind"))
                    .and_then(Value::as_str)
                    == Some("plan-review")
        })
    })
}

fn expected_ask_tool_name(questions: &Value) -> &'static str {
    if is_plan_review_questions(questions) {
        EXIT_PLAN_MODE_TOOL
    } else {
        ASK_USER_QUESTION_TOOL
    }
}

fn names_match(left: &str, right: &str) -> bool {
    left.eq_ignore_ascii_case(right)
}

/// 把一条 `session/ask` 绑到一张尚未认领的工具卡上：先对问题 id，再对工具名。
/// 队列空时退回 RPC request id，避免把答案写进上一张已经在等的卡。
fn take_user_question_call(
    pending: &mut VecDeque<PendingUserQuestionCall>,
    questions: &Value,
    request_id: &str,
) -> (String, String) {
    let ask_ids = question_ids(Some(questions));
    if !ask_ids.is_empty() {
        if let Some(index) = pending
            .iter()
            .position(|call| !call.question_ids.is_empty() && call.question_ids == ask_ids)
        {
            let call = pending.remove(index).expect("index from position");
            return (call.id, call.name);
        }
    }
    let expected = expected_ask_tool_name(questions);
    if let Some(index) = pending
        .iter()
        .position(|call| names_match(&call.name, expected))
    {
        let call = pending.remove(index).expect("index from position");
        return (call.id, call.name);
    }
    if let Some(call) = pending.pop_front() {
        return (call.id, call.name);
    }
    (request_id.to_string(), expected.to_string())
}

#[derive(Debug, PartialEq, Eq)]
enum DshFrame {
    Request,
    Notification,
    Response,
}

fn decode_dsh_frame(value: &Value) -> Result<DshFrame, String> {
    let invalid = || "invalid dsh RPC envelope".to_string();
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
        if method.as_str().is_none_or(|method| method.is_empty())
            || object.contains_key("result")
            || object.contains_key("error")
        {
            return Err(invalid());
        }
        return Ok(if id.is_some() {
            DshFrame::Request
        } else {
            DshFrame::Notification
        });
    }
    if id.is_none() {
        return Err(invalid());
    }
    match (object.get("result"), object.get("error")) {
        (Some(_), None) => Ok(DshFrame::Response),
        (None, Some(error))
            if error.get("code").and_then(Value::as_i64).is_some()
                && error.get("message").and_then(Value::as_str).is_some() =>
        {
            Ok(DshFrame::Response)
        }
        _ => Err(invalid()),
    }
}

fn is_incoming_rpc_request(value: &Value) -> bool {
    value.get("method").and_then(Value::as_str).is_some() && rpc_id(value).is_some()
}

/// 空闲泵收到的入站 RPC：`session/ask` 交给宿主审批通道，其余仍 fail-close。
fn classify_idle_incoming_rpc(value: &Value) -> DshIdlePump {
    let method = value.get("method").and_then(Value::as_str).unwrap_or("");
    if matches!(method, SESSION_ASK_METHOD | APPROVAL_METHOD) {
        return DshIdlePump::Ask(value.clone());
    }
    let Some(id) = rpc_id(value) else {
        return DshIdlePump::Quiet;
    };
    DshIdlePump::Reply(rpc_error_line(
        &id,
        -32000,
        "no user-questions provider is registered",
        Some(json!({ "code": "NO_PROVIDER" })),
    ))
}

/// 本进程只服务这一条 Kivio 对话。`askViaHost` 会带 `request.agent.id`（子代理
/// 自己的 session id），不能要求它等于父 `session/open` 的 id。
fn session_ask_id_accepted(ask_session_id: Option<&str>) -> bool {
    ask_session_id.is_some_and(|id| !id.trim().is_empty())
}

fn rpc_id(value: &Value) -> Option<Value> {
    match value.get("id") {
        Some(id) if id.is_string() || id.is_number() => Some(id.clone()),
        _ => None,
    }
}

fn rpc_id_key(id: &Value) -> Option<String> {
    match id {
        Value::String(value) if !value.is_empty() => Some(value.clone()),
        Value::Number(value) => Some(value.to_string()),
        _ => None,
    }
}

async fn handle_incoming_request(
    stdin: &mut AgentStdin,
    session_id: &str,
    value: &Value,
    approvals: Option<&mut ApprovalBridge>,
    pending_asks: &mut std::collections::HashMap<String, DshInteraction>,
    pending_user_question_calls: &mut VecDeque<PendingUserQuestionCall>,
    kivio_tools: &std::collections::HashSet<String>,
) -> Result<(), String> {
    let Some(id) = rpc_id(value) else {
        return Ok(());
    };
    let method = value.get("method").and_then(Value::as_str).unwrap_or("");
    if method == APPROVAL_METHOD {
        let params = value.get("params").unwrap_or(&Value::Null);
        let tool_name = params
            .get("toolName")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty());
        if !session_ask_id_accepted(params.get("sessionId").and_then(Value::as_str))
            || tool_name.is_none()
        {
            return write_rpc_error(
                stdin,
                &id,
                -32602,
                "approval/request requires sessionId and toolName",
                None,
            )
            .await;
        }
        let tool_name = tool_name.expect("validated tool name");
        if crate::app_mcp::kivio_server_tool_name(tool_name)
            .is_some_and(|tool| kivio_tools.contains(tool))
        {
            return write_rpc_result(stdin, &id, json!({ "outcome": "allowed-once" })).await;
        }
        let Some(bridge) = approvals else {
            return write_rpc_result(stdin, &id, json!({ "outcome": "rejected" })).await;
        };
        if pending_asks.values().any(|pending| pending.id() == &id) {
            return Ok(());
        }
        let interaction_id = uuid::Uuid::new_v4().to_string();
        pending_asks.insert(interaction_id.clone(), DshInteraction::Approval(id.clone()));
        if bridge
            .requests
            .send(ApprovalAsk {
                interaction_id: interaction_id.clone(),
                tool_call_id: params
                    .get("callId")
                    .and_then(Value::as_str)
                    .unwrap_or(&interaction_id)
                    .to_string(),
                tool_name: tool_name.to_string(),
                input: params.get("input").unwrap_or(params).clone(),
                requires_user_interaction: true,
                requires_manual_approval: true,
                permission_suggestions: None,
            })
            .await
            .is_err()
        {
            pending_asks.remove(&interaction_id);
            return write_rpc_result(stdin, &id, json!({ "outcome": "cancelled" })).await;
        }
        return Ok(());
    }
    if method != SESSION_ASK_METHOD {
        return write_rpc_error(
            stdin,
            &id,
            -32601,
            &format!("method not found: {method}"),
            None,
        )
        .await;
    }
    let params = value.get("params").unwrap_or(&Value::Null);
    let _ = session_id;
    if !session_ask_id_accepted(params.get("sessionId").and_then(Value::as_str)) {
        return write_rpc_error(
            stdin,
            &id,
            -32602,
            "session/ask sessionId must be a non-empty string",
            Some(json!({ "code": "ASK_MISSING_AGENT" })),
        )
        .await;
    }
    let Some(questions) = params.get("questions").filter(|value| {
        value
            .as_array()
            .is_some_and(|questions| !questions.is_empty())
    }) else {
        return write_rpc_error(
            stdin,
            &id,
            -32602,
            "ask_user_question requires at least one question",
            Some(json!({ "code": "EMPTY_QUESTIONS" })),
        )
        .await;
    };
    let Some(bridge) = approvals else {
        return write_rpc_error(
            stdin,
            &id,
            -32000,
            "no user-questions provider is registered",
            Some(json!({ "code": "NO_PROVIDER" })),
        )
        .await;
    };
    let Some(request_id) = rpc_id_key(&id) else {
        return write_rpc_error(
            stdin,
            &id,
            -32602,
            "session/ask is missing a request id",
            None,
        )
        .await;
    };
    if pending_asks.values().any(|pending| pending.id() == &id) {
        return Ok(());
    }
    let (tool_call_id, tool_name) =
        take_user_question_call(pending_user_question_calls, questions, &request_id);
    let interaction_id = uuid::Uuid::new_v4().to_string();
    pending_asks.insert(interaction_id.clone(), DshInteraction::Question(id.clone()));
    if bridge
        .requests
        .send(ApprovalAsk {
            interaction_id: interaction_id.clone(),
            tool_call_id,
            tool_name,
            input: json!({ "questions": questions }),
            requires_user_interaction: true,
            requires_manual_approval: false,
            permission_suggestions: None,
        })
        .await
        .is_err()
    {
        pending_asks.remove(&interaction_id);
        return write_rpc_error(
            stdin,
            &id,
            -32000,
            "ask_user_question was aborted before the user answered",
            Some(json!({ "code": "ASK_ABORTED" })),
        )
        .await;
    }
    Ok(())
}

async fn drain_ask_decisions(
    stdin: &mut AgentStdin,
    pending_asks: &mut std::collections::HashMap<String, DshInteraction>,
    mut turn_approvals: Option<&mut ApprovalBridge>,
    mut idle_approvals: Option<&mut ApprovalBridge>,
) -> Result<(), String> {
    for bridge in [&mut turn_approvals, &mut idle_approvals] {
        if let Some(bridge) = bridge.as_deref_mut() {
            while let Ok(decision) = bridge.decisions.try_recv() {
                settle_session_ask(stdin, pending_asks, decision).await?;
            }
        }
    }
    Ok(())
}

async fn settle_session_ask(
    stdin: &mut AgentStdin,
    pending_asks: &mut std::collections::HashMap<String, DshInteraction>,
    decision: ApprovalDecision,
) -> Result<(), String> {
    let Some(pending) = pending_asks.remove(&decision.interaction_id) else {
        return Ok(());
    };
    if let DshInteraction::Approval(id) = pending {
        return write_rpc_result(
            stdin,
            &id,
            json!({
                "outcome": if decision.approved { "allowed-once" } else { "rejected" }
            }),
        )
        .await;
    }
    let id = pending.id();
    if decision.approved {
        if let Some(result) = decision.updated_input {
            return write_rpc_result(stdin, &id, result).await;
        }
        return write_rpc_error(
            stdin,
            &id,
            -32000,
            "ask_user_question returned no answer payload",
            Some(json!({ "code": "ASK_ABORTED" })),
        )
        .await;
    }
    write_rpc_error(
        stdin,
        &id,
        -32000,
        "the user cancelled ask_user_question",
        Some(json!({ "code": "ASK_CANCELLED" })),
    )
    .await
}

async fn reject_pending_asks(
    stdin: &mut AgentStdin,
    pending_asks: &mut std::collections::HashMap<String, DshInteraction>,
    code: &str,
    message: &str,
) {
    let leftover: Vec<_> = pending_asks.drain().map(|(_, pending)| pending).collect();
    for pending in leftover {
        match pending {
            DshInteraction::Approval(id) => {
                let _ = write_rpc_result(stdin, &id, json!({ "outcome": "cancelled" })).await;
            }
            DshInteraction::Question(id) => {
                let _ = write_rpc_error(stdin, &id, -32000, message, Some(json!({ "code": code })))
                    .await;
            }
        }
    }
}

async fn write_rpc_result(stdin: &mut AgentStdin, id: &Value, result: Value) -> Result<(), String> {
    write_rpc_frame(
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
    stdin: &mut AgentStdin,
    id: &Value,
    code: i64,
    message: &str,
    data: Option<Value>,
) -> Result<(), String> {
    let mut error = json!({
        "code": code,
        "message": message,
    });
    if let Some(data) = data {
        error
            .as_object_mut()
            .expect("error object")
            .insert("data".to_string(), data);
    }
    write_rpc_frame(
        stdin,
        json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": error,
        }),
    )
    .await
}

async fn write_rpc_frame(stdin: &mut AgentStdin, payload: Value) -> Result<(), String> {
    let mut line = serde_json::to_string(&payload).map_err(|e| e.to_string())?;
    line.push('\n');
    stdin
        .write_all(line.as_bytes())
        .await
        .map_err(|e| format!("write dsh: {e}"))?;
    stdin.flush().await.map_err(|e| format!("flush dsh: {e}"))
}

async fn write_rpc(
    stdin: &mut AgentStdin,
    id: u64,
    method: &str,
    params: Value,
) -> Result<(), String> {
    write_rpc_frame(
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

async fn read_until_response(
    reader: &mut Lines<BufReader<AgentStdout>>,
    stdin: &mut AgentStdin,
    target_id: u64,
    overall: Duration,
) -> Result<Value, String> {
    let started = std::time::Instant::now();
    loop {
        if started.elapsed() > overall {
            return Err(format!("handshake timeout after {}s", overall.as_secs()));
        }
        let line = match timeout(READ_POLL, reader.next_line()).await {
            Ok(Ok(Some(line))) => line,
            Ok(Ok(None)) => return Err("dsh exited during handshake".to_string()),
            Ok(Err(err)) => return Err(format!("read dsh handshake: {err}")),
            Err(_) => continue,
        };
        if line.trim().is_empty() {
            continue;
        }
        let value: Value = serde_json::from_str(line.trim())
            .map_err(|error| format!("invalid dsh JSON: {error}"))?;
        let frame = decode_dsh_frame(&value)?;
        if frame == DshFrame::Request {
            write_rpc_error(
                stdin,
                &value["id"],
                -32601,
                "unsupported request during handshake",
                None,
            )
            .await?;
            continue;
        }
        if frame != DshFrame::Response || value.get("id") != Some(&json!(target_id)) {
            continue;
        }
        if let Some(error) = rpc_error_message(&value) {
            return Err(error);
        }
        return Ok(value.get("result").cloned().unwrap_or(Value::Null));
    }
}

fn rpc_error_message(value: &Value) -> Option<String> {
    let error = value.get("error")?;
    Some(
        error
            .get("message")
            .and_then(Value::as_str)
            .map(str::to_string)
            .unwrap_or_else(|| error.to_string()),
    )
}

pub fn is_missing_session_error(err: &str) -> bool {
    let lower = err.to_ascii_lowercase();
    if !lower.starts_with("dsh session/open:") {
        return false;
    }
    // Checksum / auth failures are not "the native id is gone" — fail loud.
    if lower.contains("checksum") {
        return false;
    }
    let not_found = lower.contains("not found")
        || lower.contains("no such session")
        || lower.contains("unknown session");
    let resume_miss = lower.contains("resume mismatch") && lower.contains("requested=true");
    not_found || resume_miss
}

/// Official SDK throws this when initialize names a pi-ai route that the profile
/// has not registered yet. Transient: retry initialize. Permanent after retries:
/// the route is missing and the user should see this error.
fn is_adapter_not_registered(err: &str) -> bool {
    err.to_ascii_lowercase().contains("no adapter registered")
}

fn resolve_dsh_selection(selected: Option<&str>) -> Result<(ModelRoute, Option<String>), String> {
    let explicit = selected
        .map(str::trim)
        .filter(|value| !value.is_empty() && *value != "default");
    if let Some(explicit) = explicit {
        return Ok((resolve_model_route(Some(explicit)), None));
    }
    if let Some((provider, model)) =
        crate::external_agents::dsh_profile::active_provider_default_route()?
    {
        return Ok((ModelRoute { provider, model }, None));
    }
    let (native, effort) = crate::external_agents::detection::dsh_configured_selection()?;
    let route = resolve_model_route(native.as_deref());
    Ok((route, native.and(effort)))
}

/// 外部模型值：默认 DeepSeek 路由用裸 model id；用户配置的 pi-ai 路由由 detection 编成
/// `provider:model`。用冒号而不是斜杠 —— 模型 id 自己可以含 `/`。
fn resolve_model_route(selected: Option<&str>) -> ModelRoute {
    let selected = selected
        .map(str::trim)
        .filter(|value| !value.is_empty() && *value != "default")
        .unwrap_or(DEFAULT_MODEL);
    match selected.split_once(':') {
        Some((provider, model)) if !provider.trim().is_empty() && !model.trim().is_empty() => {
            ModelRoute {
                provider: provider.trim().to_string(),
                model: model.trim().to_string(),
            }
        }
        _ => ModelRoute {
            provider: DEFAULT_PROVIDER.to_string(),
            model: selected.to_string(),
        },
    }
}

pub(crate) fn effective_launch_selection(
    selected_model: Option<&str>,
    selected_reasoning: Option<&str>,
) -> (String, String) {
    let route = resolve_dsh_selection(selected_model)
        .map(|(route, _)| route)
        .unwrap_or_else(|_| resolve_model_route(selected_model));
    let current_model = if route.provider == DEFAULT_PROVIDER {
        route.model.clone()
    } else {
        format!("{}:{}", route.provider, route.model)
    };
    let explicit_reasoning = selected_reasoning
        .map(str::trim)
        .filter(|value| !value.is_empty() && !value.eq_ignore_ascii_case("default"))
        .map(str::to_string);
    let effective_reasoning = explicit_reasoning
        .or_else(|| {
            crate::external_agents::detection::dsh_default_reasoning_for_model(&current_model)
        })
        .unwrap_or_default();
    (
        format!("{}:{}", route.provider, route.model),
        effective_reasoning,
    )
}

pub(crate) fn normalize_sandbox(sandbox: Option<&str>) -> &'static str {
    match sandbox.map(str::trim) {
        Some("read-only") => "read-only",
        None | Some("" | "danger-full-access") => "danger-full-access",
        _ => "workspace-write",
    }
}

fn dsh_can_accept_injection(
    prompt_acknowledged: bool,
    is_slash: bool,
    cancel_requested: bool,
    kind: MessageInjectionKind,
) -> bool {
    prompt_acknowledged
        && !is_slash
        && !cancel_requested
        && matches!(
            kind,
            MessageInjectionKind::Steer | MessageInjectionKind::FollowUp
        )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DshIdleAction {
    /// 还有引导 / follow-up RPC 没回执：这一帧 idle 先记下，ACK 后再判。
    Defer,
    /// 用户 follow-up 还在 FIFO 里，对端只是轮间短暂 idle。
    Stay,
    /// 本轮（含已 ACK 的 follow-up 轮）都结束了。
    Done,
}

/// `RunTurn` 自己算 1 轮；每 ACK 一条 follow-up 再加一轮。
/// 没有用户 follow-up 时第一次 idle 就 Done，把 tool-jobs 汇报留给空闲泵。
fn dsh_idle_action(
    pending_injections_empty: bool,
    turns_ended: u32,
    followup_acked: u32,
) -> DshIdleAction {
    if !pending_injections_empty {
        return DshIdleAction::Defer;
    }
    if turns_ended >= 1 + followup_acked {
        DshIdleAction::Done
    } else {
        DshIdleAction::Stay
    }
}

fn dsh_injection_rpc(
    kind: MessageInjectionKind,
    session_id: &str,
    text: &str,
    images: &[crate::external_agents::attachments::ImageBlock],
) -> (&'static str, Value) {
    let method = match kind {
        MessageInjectionKind::Steer => "session/steer",
        MessageInjectionKind::FollowUp => "session/prompt",
    };
    (method, steer_rpc(session_id, text, images))
}

fn prompt_content_blocks(
    text: &str,
    images: &[crate::external_agents::attachments::ImageBlock],
) -> Vec<Value> {
    let mut content_blocks = vec![json!({ "type": "text", "text": text })];
    for image in images {
        let media_type = if image.mime == "image/jpg" {
            "image/jpeg"
        } else {
            image.mime.as_str()
        };
        let name = image
            .path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("image");
        content_blocks.push(json!({
            "type": "image",
            "data": image.data_base64,
            "mediaType": media_type,
            "name": name,
        }));
    }
    content_blocks
}

/// rc.8 `CommandRuntime.execute` 的 `EncodedImageAttachment[]`：`mediaType` + base64 `data`。
fn encoded_command_images(
    images: &[crate::external_agents::attachments::ImageBlock],
) -> Vec<Value> {
    images
        .iter()
        .map(|image| {
            let media_type = if image.mime == "image/jpg" {
                "image/jpeg"
            } else {
                image.mime.as_str()
            };
            let name = image
                .path
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or("image");
            json!({
                "mediaType": media_type,
                "data": image.data_base64,
                "name": name,
            })
        })
        .collect()
}

fn steer_rpc(
    session_id: &str,
    text: &str,
    images: &[crate::external_agents::attachments::ImageBlock],
) -> Value {
    json!({
        "sessionId": session_id,
        "contentBlocks": prompt_content_blocks(text, images),
    })
}

fn turn_rpc(
    session_id: &str,
    prompt: &str,
    images: &[crate::external_agents::attachments::ImageBlock],
) -> (&'static str, Value) {
    if is_cli_slash_input(prompt) {
        (
            "session/command",
            json!({
                "sessionId": session_id,
                "line": prompt.trim(),
                "images": encoded_command_images(images),
            }),
        )
    } else {
        (
            "session/prompt",
            json!({
                "sessionId": session_id,
                "contentBlocks": prompt_content_blocks(prompt, images),
            }),
        )
    }
}

fn command_result_error(result: &Value) -> Option<String> {
    if result.get("kind").and_then(Value::as_str) != Some("error") {
        return None;
    }
    Some(
        result
            .get("text")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .unwrap_or("dsh command failed")
            .to_string(),
    )
}

/// 映射一条 dsh SessionEvent；返回 Some 表示看到了匹配轮次的终态。
fn map_session_event(
    event_type: &str,
    data: &Value,
    state: &mut MapSessionState,
    sink: &mut dyn FnMut(UnifiedAgentEvent),
) -> Option<Result<(), String>> {
    match event_type {
        "kivio/assistant-start" => {
            state.stream_attempt = data
                .get("attemptId")
                .and_then(Value::as_str)
                .map(str::to_owned);
            state.streamed_text.clear();
            state.streamed_reasoning.clear();
            sink(UnifiedAgentEvent::StreamAttemptStarted);
        }
        "kivio/assistant-end" => {
            if state.stream_attempt.is_none()
                || state.stream_attempt.as_deref() != data.get("attemptId").and_then(Value::as_str)
            {
                return None;
            }
            state.stream_attempt = None;
            let outcome = &data["outcome"];
            if outcome["kind"] == "abandoned" || outcome["eventType"] == "assistant/attempt" {
                sink(UnifiedAgentEvent::StreamAttemptDiscarded {
                    text_chars: state.streamed_text.chars().count() as u32,
                    reasoning_chars: state.streamed_reasoning.chars().count() as u32,
                });
                state.streamed_text.clear();
                state.streamed_reasoning.clear();
            }
        }
        "step/start" => {
            state.streamed_text.clear();
            state.streamed_reasoning.clear();
            state.start_usage_step(sink);
        }
        "request/context" => {
            if let Some(window) = data.get("contextWindow").and_then(Value::as_u64) {
                state.context_window = Some(window);
            }
        }
        "assistant/chunk" => {
            let chunk = data.get("chunk")?;
            match chunk.get("type").and_then(Value::as_str).unwrap_or("") {
                "text-delta" => {
                    if let Some(delta) = chunk.get("text").and_then(Value::as_str) {
                        if !delta.is_empty() {
                            state.streamed_text.push_str(delta);
                            sink(UnifiedAgentEvent::TextDelta {
                                delta: delta.to_string(),
                            });
                        }
                    }
                }
                "reasoning-delta" => {
                    if let Some(delta) = chunk.get("text").and_then(Value::as_str) {
                        if !delta.is_empty() {
                            state.streamed_reasoning.push_str(delta);
                            sink(UnifiedAgentEvent::ThinkingDelta {
                                delta: delta.to_string(),
                            });
                        }
                    }
                }
                "usage" => {
                    if let Some(usage) = parse_usage(chunk.get("usage"), state.context_window) {
                        state.record_step_usage(usage, sink);
                    }
                }
                // block-start / block-end / tool-call-delta / finish 都有更权威的独立事件或
                // 轮终点。尤其 tool-call-delta 是一个字符一个字符地来，不能拿它造工具卡。
                _ => {}
            }
        }
        "assistant/message" => {
            let content = data
                .get("message")
                .and_then(|message| message.get("content"));
            let reasoning = content_blocks_of_type(content, "reasoning");
            if let Some(missing) = reasoning.strip_prefix(&state.streamed_reasoning) {
                if !missing.is_empty() {
                    sink(UnifiedAgentEvent::ThinkingDelta {
                        delta: missing.to_string(),
                    });
                }
            }
            state.streamed_reasoning = reasoning;

            let text = content_blocks_text(content);
            if let Some(missing) = text.strip_prefix(&state.streamed_text) {
                if !missing.is_empty() {
                    sink(UnifiedAgentEvent::TextDelta {
                        delta: missing.to_string(),
                    });
                }
            }
            state.streamed_text = text;

            if !state.streamed_usage {
                let value = data
                    .get("usage")
                    .filter(|value| value.is_object())
                    .or_else(|| last_stream_usage(data));
                if let Some(usage) = parse_usage(value, state.context_window) {
                    state.record_step_usage(usage, sink);
                }
            }
        }
        "assistant/attempt" => {
            if !state.streamed_usage {
                if let Some(usage) = parse_usage(last_stream_usage(data), state.context_window) {
                    state.record_step_usage(usage, sink);
                }
            }
        }
        "tool/call" => {
            let id = data
                .get("callId")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let name = data
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            if !id.is_empty() && !name.is_empty() {
                let raw = data.get("arguments").and_then(Value::as_str).unwrap_or("");
                let input = serde_json::from_str(raw).unwrap_or_else(|_| {
                    if raw.is_empty() {
                        Value::Null
                    } else {
                        json!({ "raw": raw })
                    }
                });
                if tracks_background_call(&name, &input) {
                    state.background_calls.insert(
                        id.clone(),
                        PendingBackground {
                            name: name.clone(),
                            description: optional_string(&input, "description")
                                .or_else(|| optional_string(&input, "command")),
                        },
                    );
                }
                sink(UnifiedAgentEvent::ToolUse { id, name, input });
            }
        }
        "todo/write" => {
            if data.get("todos").and_then(Value::as_array).is_some() {
                sink(UnifiedAgentEvent::TodoWrite {
                    todos: data.clone(),
                });
            }
        }
        "tool/result" => {
            map_tool_results(data, state, sink);
        }
        "tool/ptc-dispatch" => {
            map_ptc_dispatch(data, sink);
        }
        "compaction/start" => {
            sink(UnifiedAgentEvent::StatusNote {
                text: "正在压缩…".to_string(),
            });
            state.compact = Some(PendingCompact {
                trigger: compact_trigger(data),
                dropped_tokens: None,
            });
        }
        "compaction/summary" => {
            if let Some(usage) = parse_usage(data.get("usage"), state.context_window) {
                state.record_summary_usage(usage, sink);
            }
            let trigger = compact_trigger(data);
            let dropped = data.get("shadowedTokenCount").and_then(Value::as_u64);
            if let Some(pending) = state.compact.as_mut() {
                if trigger == "manual" {
                    pending.trigger = trigger;
                }
                pending.dropped_tokens = dropped;
            } else {
                state.compact = Some(PendingCompact {
                    trigger,
                    dropped_tokens: dropped,
                });
            }
        }
        "compaction/end" => {
            if let Some(error) = data
                .get("error")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|error| !error.is_empty())
            {
                state.compact = None;
                sink(UnifiedAgentEvent::StatusNote {
                    text: format!("上下文压缩失败：{error}"),
                });
            } else {
                let pending = state.compact.take().unwrap_or_else(|| PendingCompact {
                    trigger: compact_trigger(data),
                    dropped_tokens: None,
                });
                let trigger = if compact_trigger(data) == "manual" {
                    "manual".to_string()
                } else {
                    pending.trigger
                };
                sink(UnifiedAgentEvent::CliCompacted {
                    trigger,
                    pre_tokens: None,
                    post_tokens: None,
                    dropped_tokens: pending.dropped_tokens,
                    duration_ms: None,
                });
            }
        }
        "llm/retry" => {
            let retry = data.get("retry").and_then(Value::as_u64).unwrap_or(1);
            let of_max = data
                .get("maxRetries")
                .and_then(Value::as_u64)
                .map(|max| format!("/{max}"))
                .unwrap_or_default();
            sink(UnifiedAgentEvent::StatusNote {
                text: format!("retry {retry}{of_max}"),
            });
        }
        "llm/retry-started" => {
            state.start_usage_step(sink);
            sink(UnifiedAgentEvent::StatusNote {
                text: "retry".to_string(),
            });
        }
        "user/message" => {
            if let Some(event) = map_tool_jobs_notice(data) {
                sink(event);
            }
        }
        "turn/end" => {
            let reason = data.get("reason").unwrap_or(&Value::Null);
            let kind = reason
                .get("kind")
                .and_then(Value::as_str)
                .unwrap_or("error");
            return Some(match kind {
                "completed" | "max-tokens" => Ok(()),
                "aborted" => Err("dsh turn aborted".to_string()),
                "blocked" => Err("dsh turn blocked".to_string()),
                "interrupted" => Err("dsh turn interrupted".to_string()),
                "error" => {
                    let error = &reason["error"];
                    let detail = error
                        .get("message")
                        .and_then(Value::as_str)
                        .unwrap_or("dsh turn failed");
                    let message = if error["code"] == "CONTENT_REFUSED" {
                        format!(
                            "{}{detail}",
                            crate::external_agents::errors::DSH_CONTENT_REFUSED_PREFIX
                        )
                    } else {
                        detail.to_string()
                    };
                    sink(UnifiedAgentEvent::Error {
                        message: message.clone(),
                    });
                    Err(message)
                }
                other => Err(format!("dsh turn ended: {other}")),
            });
        }
        _ => {}
    }
    None
}

fn compact_trigger(data: &Value) -> String {
    if data
        .get("sourceCommandId")
        .and_then(Value::as_str)
        .is_some_and(|id| !id.is_empty())
    {
        "manual".to_string()
    } else {
        "auto".to_string()
    }
}

fn is_background_capable_tool(name: &str) -> bool {
    matches!(name, "bash" | "pwsh" | "subagent" | "subagent_fork")
}

fn tracks_background_call(name: &str, input: &Value) -> bool {
    if !is_background_capable_tool(name) {
        return false;
    }
    match input.get("run_in_background").and_then(Value::as_bool) {
        Some(flag) => flag,
        // 官方 subagent 默认后台；没写字段也要记，否则派出回执对不上任务面板。
        None => matches!(name, "subagent" | "subagent_fork"),
    }
}

pub(crate) fn is_subagent_tool_name(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().replace(['_', '-'], "").as_str(),
        "subagent" | "subagentfork" | "workflow" | "ralph" | "agent" | "task"
    )
}

/// 派出回执不是子代理跑完。调用方应保持工具卡 Running。
///
/// 官方 `dsh-tool-subagent`（0.1.0-rc.7）两条：
/// - 一次性后台：`started background subagent job <jobId>`
/// - 可续跑：`started subagent <subagentId>`
/// `… task …` 是早期误读，继续认以免旧回执把卡打成 Success。
const SUBAGENT_LAUNCH_PREFIXES: &[&str] = &[
    "started background subagent job ",
    "started background subagent task ",
    "started subagent ",
];

fn is_subagent_launch_receipt(content: &str) -> bool {
    let text = content.trim();
    SUBAGENT_LAUNCH_PREFIXES
        .iter()
        .any(|prefix| text.starts_with(prefix))
}

pub(crate) fn subagent_launch_task_id(name: &str, content: &str) -> Option<String> {
    if !is_subagent_tool_name(name) || !is_subagent_launch_receipt(content) {
        return None;
    }
    parse_background_task_id(content.trim())
}

fn optional_string(value: &Value, key: &str) -> Option<String> {
    value
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_string)
}

fn background_task_kind(name: &str) -> String {
    match name {
        "subagent" | "subagent_fork" => "local_agent".to_string(),
        _ => "local_bash".to_string(),
    }
}

fn parse_background_task_id(content: &str) -> Option<String> {
    if let Ok(value) = serde_json::from_str::<Value>(content) {
        for key in ["jobId", "job_id", "subagentId", "subagent_id"] {
            if let Some(id) = value
                .get(key)
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|id| !id.is_empty())
            {
                return Some(id.to_string());
            }
        }
    }
    for prefix in SUBAGENT_LAUNCH_PREFIXES
        .iter()
        .copied()
        .chain(std::iter::once("started background job "))
    {
        if let Some(rest) = content.strip_prefix(prefix) {
            let id = rest
                .split_whitespace()
                .next()
                .unwrap_or("")
                .trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '_' && c != '-');
            if !id.is_empty() {
                return Some(id.to_string());
            }
        }
    }
    None
}

fn stop_job_params(session_id: &str, job_id: &str) -> Value {
    json!({
        "sessionId": session_id,
        "jobId": job_id,
    })
}

fn parse_dsh_slash_commands(result: &Value) -> Option<Vec<ExternalCliSlashCommand>> {
    let items = result.get("commands")?.as_array()?;
    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for item in items {
        let Some(name) = item
            .get("name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|name| !name.is_empty())
        else {
            continue;
        };
        if !seen.insert(name.to_string()) {
            continue;
        }
        let argument_hint = item
            .get("argumentHint")
            .or_else(|| item.get("argument_hint"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|hint| !hint.is_empty())
            .map(str::to_string)
            .or_else(|| {
                item.get("input")
                    .and_then(|input| input.get("hint"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|hint| !hint.is_empty())
                    .map(str::to_string)
            });
        out.push(ExternalCliSlashCommand {
            is_skill: false,
            slash: format!("/{name}"),
            name: name.to_string(),
            description: item
                .get("description")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|text| !text.is_empty())
                .map(str::to_string),
            argument_hint,
        });
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    Some(out)
}

fn content_blocks_text(value: Option<&Value>) -> String {
    content_blocks_of_type(value, "text")
}

fn content_blocks_of_type(value: Option<&Value>, block_type: &str) -> String {
    value
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| {
                    if item.get("type").and_then(Value::as_str) == Some(block_type) {
                        item.get("text").and_then(Value::as_str).map(str::to_string)
                    } else {
                        None
                    }
                })
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_default()
}

fn map_tool_jobs_notice(data: &Value) -> Option<UnifiedAgentEvent> {
    let source = data.get("source")?;
    if source.get("plugin").and_then(Value::as_str) != Some("tool-jobs") {
        return None;
    }
    let text = content_blocks_text(data.get("content"));
    let after = text.split("background job ").nth(1)?;
    let task_id = after
        .split(|c: char| c.is_whitespace() || c == '(')
        .next()
        .map(str::trim)
        .filter(|id| !id.is_empty())?
        .to_string();
    let status = extract_bracket_status(&text)
        .map(map_job_notice_status)
        .unwrap_or_else(|| "completed".to_string());
    Some(UnifiedAgentEvent::BackgroundTask {
        task_id,
        status,
        kind: None,
        description: None,
        summary: text.lines().next().map(str::to_string),
        tool_use_id: None,
    })
}

fn extract_bracket_status(text: &str) -> Option<&str> {
    let start = text.find("[status: ")? + 9;
    let rest = text.get(start..)?;
    let end = rest.find(|c: char| c == ']' || c == '.' || c == ',')?;
    Some(rest[..end].trim())
}

fn map_job_notice_status(raw: &str) -> String {
    match raw {
        "completed" => "completed",
        "killed" | "stopping" => "stopped",
        "failed" => "failed",
        _ => "completed",
    }
    .to_string()
}

fn subagent_task_key(params: &Value) -> Option<String> {
    optional_string(params, "childName").or_else(|| optional_string(params, "childSessionId"))
}

fn map_subagent_notification(method: &str, params: &Value) -> Option<UnifiedAgentEvent> {
    let task_id = subagent_task_key(params)?;
    match method {
        "subagent.started" | "kivio/subagent.started" => Some(UnifiedAgentEvent::BackgroundTask {
            task_id,
            status: "running".to_string(),
            kind: Some("local_agent".to_string()),
            description: None,
            summary: None,
            tool_use_id: None,
        }),
        "subagent.finished" | "kivio/subagent.finished" => {
            let status = match params.get("stopReason").and_then(Value::as_str) {
                Some("cancelled" | "aborted" | "interrupted") => "stopped",
                Some("completed") => "completed",
                None if params.get("status").and_then(Value::as_str) == Some("ok") => "completed",
                _ => "failed",
            };
            let summary = content_blocks_text(params.get("lastAssistantMessage"));
            Some(UnifiedAgentEvent::BackgroundTask {
                task_id,
                status: status.to_string(),
                kind: None,
                description: None,
                summary: (!summary.is_empty()).then_some(summary),
                tool_use_id: None,
            })
        }
        _ => None,
    }
}

fn fold_subagent_lifecycle(
    method: &str,
    params: &Value,
    state: &mut MapSessionState,
) -> Option<UnifiedAgentEvent> {
    let raw_id = optional_string(params, "childSessionId");
    let child_name = optional_string(params, "childName");
    let key = child_name.clone().or_else(|| raw_id.clone())?;
    if let (Some(raw), Some(alias)) = (&raw_id, &child_name) {
        if raw != alias {
            state.child_names.insert(raw.clone(), alias.clone());
            if let Some(unbound) = state.children.remove(raw) {
                let target = state.children.entry(alias.clone()).or_default();
                if target.steps.is_empty() {
                    target.steps = unbound.steps;
                }
                if target.preview.is_empty() {
                    target.preview = unbound.preview;
                }
                if target.stream_attempt.is_none() {
                    target.stream_attempt = unbound.stream_attempt;
                }
            }
        }
    }
    let run_id = optional_string(params, "runId");
    let child = state.children.entry(key).or_default();
    if method == "kivio/subagent.started" {
        if child.run_id == run_id {
            return None;
        }
        child.run_id = run_id;
        child.terminal = None;
        child.preview.clear();
        child.steps.clear();
        child.last_emit = None;
    } else {
        if child.terminal.is_some() || (child.run_id.is_some() && child.run_id != run_id) {
            return None;
        }
        child.terminal = map_subagent_notification(method, params);
    }
    child
        .bound
        .then(|| map_subagent_notification(method, params))
        .flatten()
}

/// 父轮已经收尾后，`tool-jobs` 会对空闲 owner `followup` 再开一轮。
/// `turn/start` 打开收集窗口，正文进唤醒消息；job notice 仍立刻出任务边沿。
fn fold_idle_parent_session(
    event_type: &str,
    data: &Value,
    map_state: &mut MapSessionState,
    wake: &mut IdleWakeState,
) -> IdleParentFold {
    if event_type == "turn/start" {
        map_state.reset_usage();
        wake.collecting = true;
        wake.text.clear();
        wake.usage = None;
    }
    let mut mapped = Vec::new();
    let terminal = map_session_event(event_type, data, map_state, &mut |event| {
        mapped.push(event);
    });
    if let Some(index) = mapped
        .iter()
        .position(|event| matches!(event, UnifiedAgentEvent::BackgroundTask { .. }))
    {
        return IdleParentFold::Event(mapped.remove(index));
    }
    if wake.collecting {
        for event in mapped {
            match event {
                UnifiedAgentEvent::TextDelta { delta } => wake.text.push_str(&delta),
                UnifiedAgentEvent::StreamAttemptDiscarded { text_chars, .. } => {
                    let keep = wake
                        .text
                        .chars()
                        .count()
                        .saturating_sub(text_chars as usize);
                    wake.text = wake.text.chars().take(keep).collect();
                }
                UnifiedAgentEvent::Usage { usage } => wake.usage = Some(usage),
                _ => {}
            }
        }
    }
    if event_type != "turn/end" {
        return IdleParentFold::Quiet;
    }
    wake.collecting = false;
    let text = std::mem::take(&mut wake.text).trim().to_string();
    let usage = wake.usage.take();
    let ok = matches!(terminal, None | Some(Ok(())));
    if ok && !text.is_empty() {
        IdleParentFold::Wake { text, usage }
    } else {
        IdleParentFold::Quiet
    }
}

fn fold_child_session_params(
    params: &Value,
    state: &mut MapSessionState,
) -> Option<UnifiedAgentEvent> {
    let raw_id = params.get("sessionId").and_then(Value::as_str)?;
    let task_key = state
        .child_names
        .get(raw_id)
        .cloned()
        .unwrap_or_else(|| raw_id.to_string());
    let event = params.get("event")?;
    let event_type = event.get("type").and_then(Value::as_str).unwrap_or("");
    let data = event.get("data").unwrap_or(&Value::Null);
    fold_child_session_event(&task_key, event_type, data, &mut state.children)
}

fn fold_child_session_event(
    session_id: &str,
    event_type: &str,
    data: &Value,
    child_progress: &mut HashMap<String, ChildProgress>,
) -> Option<UnifiedAgentEvent> {
    if session_id.is_empty() {
        return None;
    }
    let progress = child_progress.get_mut(session_id)?;
    if progress.terminal.is_some() {
        return None;
    }
    let mut force = false;
    match event_type {
        "kivio/assistant-start" => {
            progress.stream_attempt = Some((
                data.get("attemptId")?.as_str()?.to_owned(),
                progress.preview.clone(),
            ));
            return None;
        }
        "kivio/assistant-end" => {
            if progress.stream_attempt.as_ref().map(|(id, _)| id.as_str())
                != data.get("attemptId").and_then(Value::as_str)
            {
                return None;
            }
            let (_, preview) = progress.stream_attempt.take()?;
            let outcome = &data["outcome"];
            if outcome["kind"] != "abandoned" && outcome["eventType"] != "assistant/attempt" {
                return None;
            }
            progress.preview = preview;
            force = true;
        }
        "tool/call" => {
            let name = data.get("name").and_then(Value::as_str).unwrap_or("");
            if name.is_empty() {
                return None;
            }
            let raw = data.get("arguments").and_then(Value::as_str).unwrap_or("");
            let input = serde_json::from_str(raw).unwrap_or_else(|_| {
                if raw.is_empty() {
                    Value::Null
                } else {
                    json!({ "raw": raw })
                }
            });
            let step = format_child_tool_step(name, &input);
            if progress.steps.last() != Some(&step) {
                progress.steps.push(step);
                if progress.steps.len() > CHILD_STEPS_MAX {
                    let drop = progress.steps.len() - CHILD_STEPS_MAX;
                    progress.steps.drain(0..drop);
                }
            }
            force = true;
        }
        "assistant/chunk" => {
            let chunk = data.get("chunk")?;
            if chunk.get("type").and_then(Value::as_str) != Some("text-delta") {
                return None;
            }
            let delta = chunk.get("text").and_then(Value::as_str).unwrap_or("");
            if delta.is_empty() {
                return None;
            }
            progress.preview.push_str(delta);
            let count = progress.preview.chars().count();
            if count > CHILD_PREVIEW_MAX_CHARS {
                let skip = count - CHILD_PREVIEW_MAX_CHARS;
                progress.preview = progress.preview.chars().skip(skip).collect();
            }
        }
        "assistant/message" => {
            let text =
                content_blocks_text(data.get("message").and_then(|value| value.get("content")));
            if text.is_empty() {
                return None;
            }
            progress.preview = clip_chars(&text, CHILD_PREVIEW_MAX_CHARS);
            force = true;
        }
        _ => return None,
    }
    if !progress.bound {
        return None;
    }
    let now = Instant::now();
    if !force {
        if let Some(last) = progress.last_emit {
            if now.duration_since(last) < CHILD_PROGRESS_EMIT_INTERVAL {
                return None;
            }
        }
    }
    progress.last_emit = Some(now);
    Some(UnifiedAgentEvent::SubagentProgress {
        task_id: session_id.to_string(),
        status: "running".to_string(),
        preview: progress.preview.clone(),
        steps: progress.steps.clone(),
    })
}

fn format_child_tool_step(name: &str, input: &Value) -> String {
    let target = optional_string(input, "path")
        .or_else(|| optional_string(input, "file_path"))
        .or_else(|| optional_string(input, "command"))
        .or_else(|| optional_string(input, "query"))
        .or_else(|| optional_string(input, "pattern"))
        .or_else(|| optional_string(input, "description"));
    let line = match target {
        Some(target) => format!("{name} {target}"),
        None => name.to_string(),
    };
    clip_chars(&line, CHILD_STEP_MAX_CHARS)
}

fn clip_chars(text: &str, max: usize) -> String {
    let count = text.chars().count();
    if count <= max {
        return text.to_string();
    }
    let mut out: String = text.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

fn rpc_error_line(id: &Value, code: i64, message: &str, data: Option<Value>) -> String {
    let mut error = json!({
        "code": code,
        "message": message,
    });
    if let Some(data) = data {
        error
            .as_object_mut()
            .expect("error object")
            .insert("data".to_string(), data);
    }
    let mut line = serde_json::to_string(&json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": error,
    }))
    .unwrap_or_default();
    line.push('\n');
    line
}

/// 官方 `todo/write` 快照 → Kivio 对话上的 todo 列表。
///
/// 条目没有 id，官方用 **content** 当身份（重复 content 会被 execute 拒）。
/// 多个 `in_progress` 原样保留（preset 的 `allowParallelInProgress: true`）；
/// 不要走内置 `normalized_state`，那条会把多余的进行中降成 pending。
///
/// ponytail: 官方 web 在 `turn/start` 清掉 standing plan。Kivio 的列表挂在对话上，
/// 跨轮保留，和内置 `todo_write` 一样。
pub(crate) fn todo_state_from_write(data: &Value) -> Option<crate::chat::types::AgentTodoState> {
    let raw = data.get("todos")?.as_array()?;
    let mut items = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for item in raw {
        let Some(content) = item
            .get("content")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let id = item
            .get("id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(content);
        if !seen.insert(id.to_string()) {
            continue;
        }
        let status = match item.get("status").and_then(Value::as_str) {
            Some("in_progress") => crate::chat::types::AgentTodoStatus::InProgress,
            Some("completed") => crate::chat::types::AgentTodoStatus::Completed,
            Some("pending") => crate::chat::types::AgentTodoStatus::Pending,
            Some("cancelled") => crate::chat::types::AgentTodoStatus::Cancelled,
            _ => continue,
        };
        items.push(crate::chat::types::AgentTodoItem {
            id: id.to_string(),
            content: content.to_string(),
            status,
            ..Default::default()
        });
    }
    if items.is_empty() && !raw.is_empty() {
        return None;
    }
    Some(crate::chat::types::AgentTodoState {
        items,
        updated_at: chrono::Local::now().timestamp(),
    })
}

fn add_dsh_usage(previous: Option<&ModelUsage>, current: &ModelUsage) -> ModelUsage {
    let mut usage = current.clone();
    if let Some(previous) = previous {
        let sum = |a: Option<u64>, b: Option<u64>| match (a, b) {
            (None, None) => None,
            (a, b) => Some(a.unwrap_or(0).saturating_add(b.unwrap_or(0))),
        };
        usage.input_tokens = sum(previous.input_tokens, current.input_tokens);
        usage.output_tokens = sum(previous.output_tokens, current.output_tokens);
        usage.total_tokens = sum(previous.total_tokens, current.total_tokens);
        usage.cached_input_tokens = sum(previous.cached_input_tokens, current.cached_input_tokens);
        usage.cache_creation_input_tokens = sum(
            previous.cache_creation_input_tokens,
            current.cache_creation_input_tokens,
        );
        usage.reasoning_tokens = sum(previous.reasoning_tokens, current.reasoning_tokens);
    }
    usage
}

fn last_stream_usage(data: &Value) -> Option<&Value> {
    data.get("stream")?
        .as_array()?
        .iter()
        .rev()
        .find_map(|record| {
            if record.get("type").and_then(Value::as_str) != Some("chunk") {
                return None;
            }
            let chunk = record.get("chunk")?;
            if chunk.get("type").and_then(Value::as_str) == Some("usage") {
                chunk.get("usage").filter(|usage| usage.is_object())
            } else {
                None
            }
        })
}

fn parse_usage(value: Option<&Value>, context_window: Option<u64>) -> Option<ModelUsage> {
    let usage = value?.as_object()?;
    let input = usage
        .get("inputTokens")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let output = usage
        .get("outputTokens")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let cache_read = usage
        .get("cacheReadTokens")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let cache_write = usage
        .get("cacheWriteTokens")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let reasoning = usage
        .get("reasoningTokens")
        .and_then(Value::as_u64)
        .unwrap_or(0);

    // dsh 的 TokenUsage 已把 cache hit 从 inputTokens 里减掉（translate.ts::mapUsage）。
    // outputTokens 是 provider completion_tokens，已含 reasoning；total 不再加 reasoning。
    let total = input
        .saturating_add(output)
        .saturating_add(cache_read)
        .saturating_add(cache_write);
    Some(ModelUsage {
        input_tokens: Some(input),
        output_tokens: Some(output),
        total_tokens: Some(total),
        cached_input_tokens: (cache_read > 0).then_some(cache_read),
        cache_creation_input_tokens: (cache_write > 0).then_some(cache_write),
        cache_creation_input_tokens_long: None,
        reasoning_tokens: (reasoning > 0).then_some(reasoning),
        context_window_tokens: context_window,
        context_tokens: Some(total),
    })
}

fn tool_content_text(value: Option<&Value>) -> String {
    value
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| match item.get("type").and_then(Value::as_str) {
                    Some("text") => item.get("text").and_then(Value::as_str).map(str::to_string),
                    Some("image") => Some("[image attachment]".to_string()),
                    _ => None,
                })
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_default()
}

/// PTC 模式把子工具包进 `run_code`，成功调用 `html_render` 时把嵌套事件映射出来，
/// 让 `attach_external_html_render` 按同一套规则接住页面回复，而不破坏外层 `run_code` 记录。
fn map_ptc_dispatch(data: &Value, sink: &mut dyn FnMut(UnifiedAgentEvent)) {
    let is_error = data
        .get("isError")
        .and_then(Value::as_bool)
        .unwrap_or_else(|| data.get("error").is_some());
    if is_error {
        return;
    }
    let sub_call_id = data
        .get("subCallId")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    let name = data
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    if sub_call_id.is_empty() || !crate::external_agents::run::is_qualified_html_render_name(name) {
        return;
    }
    let input = data.get("arguments").cloned().unwrap_or(Value::Null);
    let content = tool_content_text(data.get("content"));
    sink(UnifiedAgentEvent::ToolUse {
        id: sub_call_id.to_string(),
        name: name.to_string(),
        input,
    });
    sink(UnifiedAgentEvent::ToolResult {
        tool_use_id: sub_call_id.to_string(),
        content,
        structured_content: None,
        is_error: false,
    });
}

fn map_tool_results(
    data: &Value,
    state: &mut MapSessionState,
    sink: &mut dyn FnMut(UnifiedAgentEvent),
) {
    let Some(message) = data.get("message") else {
        return;
    };
    let blocks = if message.get("role").and_then(Value::as_str) == Some("tool") {
        std::slice::from_ref(message)
    } else {
        message
            .get("content")
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or_default()
    };
    for block in blocks {
        if block.get("role").and_then(Value::as_str) != Some("tool")
            && block.get("type").and_then(Value::as_str) != Some("tool-result")
        {
            continue;
        }
        let tool_use_id = block
            .get("toolCallId")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        if tool_use_id.is_empty() {
            continue;
        }
        let content = tool_content_text(block.get("content"));
        let is_error = block
            .get("isError")
            .and_then(Value::as_bool)
            .unwrap_or_else(|| data.get("error").is_some());
        let pending = state.background_calls.remove(&tool_use_id);
        let child_id = pending
            .as_ref()
            .filter(|pending| is_subagent_tool_name(&pending.name))
            .filter(|_| !is_error)
            .and_then(|pending| subagent_launch_task_id(&pending.name, &content));
        if let Some(pending) = pending.filter(|_| !is_error) {
            if let Some(task_id) = parse_background_task_id(content.trim()) {
                sink(UnifiedAgentEvent::BackgroundTask {
                    task_id,
                    status: "running".to_string(),
                    kind: Some(background_task_kind(&pending.name)),
                    description: pending.description,
                    summary: None,
                    tool_use_id: None,
                });
            }
        }
        sink(UnifiedAgentEvent::ToolResult {
            tool_use_id,
            content,
            structured_content: None,
            is_error,
        });
        if let Some(id) = child_id {
            let child = state.children.entry(id.clone()).or_default();
            child.bound = true;
            // 回执先建立 child id 关联，再送达先到的进度和终态。
            if !child.preview.is_empty() || !child.steps.is_empty() {
                sink(UnifiedAgentEvent::SubagentProgress {
                    task_id: id,
                    status: "running".to_string(),
                    preview: child.preview.clone(),
                    steps: child.steps.clone(),
                });
            }
            if let Some(terminal) = &child.terminal {
                sink(terminal.clone());
            }
        }
    }
}

#[cfg(test)]
mod tests {

    #[test]
    fn correlation_protocol_peer() {
        let Ok(mode) = std::env::var("KIVIO_DSH_CORRELATION_PEER") else {
            return;
        };
        use std::io::{BufRead, Write};
        let emit = |value: Value| {
            println!("{value}");
            std::io::stdout().flush().unwrap();
        };
        println!("KIVIO_PEER_READY");
        std::io::stdout().flush().unwrap();
        let mut lines = std::io::stdin().lock().lines();
        for number in 1..=2 {
            let request: Value = serde_json::from_str(&lines.next().unwrap().unwrap()).unwrap();
            emit(json!({"jsonrpc":"2.0","id":request["id"],"method":"future/request","params":{}}));
            let reply: Value = serde_json::from_str(&lines.next().unwrap().unwrap()).unwrap();
            assert_eq!(reply["id"], request["id"]);
            assert!(reply.get("error").is_some());
            emit(json!({"jsonrpc":"2.0","id":999,"error":{"code":-1,"message":"foreign error"}}));
            emit(
                json!({"jsonrpc":"2.0","id":request["id"].to_string(),"error":{"code":-1,"message":"string error"}}),
            );
            emit(json!({"jsonrpc":"2.0","method":"future/notification","params":{}}));
            if mode == "malformed" && number == 2 {
                emit(json!({"jsonrpc":"2.0","id":request["id"]}));
            } else {
                emit(json!({"jsonrpc":"2.0","id":request["id"],"result":{"text":"done"}}));
            }
        }
        let _ = lines.next();
    }

    #[tokio::test]
    async fn reverse_requests_with_matching_ids_do_not_settle_handshake_or_slash_turn() {
        for mode in ["valid", "malformed"] {
            let exe = std::env::current_exe().unwrap();
            let mut child = crate::external_agents::spawn::AgentChild::spawn(
                tokio::process::Command::new(&exe)
                    .args([
                        "--exact",
                        "external_agents::session::dsh_jsonrpc::tests::correlation_protocol_peer",
                        "--nocapture",
                    ])
                    .env("KIVIO_DSH_CORRELATION_PEER", mode)
                    .stdin(std::process::Stdio::piped())
                    .stdout(std::process::Stdio::piped())
                    .stderr(std::process::Stdio::piped())
                    .no_console_window()
                    .kill_on_drop(true),
            )
            .unwrap();
            let mut stdin = child.stdin.take().unwrap();
            let mut reader = BufReader::new(child.stdout.take().unwrap()).lines();
            loop {
                let line = timeout(Duration::from_secs(5), reader.next_line())
                    .await
                    .unwrap()
                    .unwrap()
                    .unwrap();
                if line.ends_with("KIVIO_PEER_READY") {
                    break;
                }
            }
            write_rpc(&mut stdin, 1, "initialize", json!({}))
                .await
                .unwrap();
            assert_eq!(
                read_until_response(&mut reader, &mut stdin, 1, Duration::from_secs(5))
                    .await
                    .unwrap()["text"],
                "done"
            );
            let mut session = DshJsonRpcSession {
                _launch_patch: None,
                stdin,
                reader,
                stderr_tail: crate::external_agents::spawn::spawn_stderr_tail(child.stderr.take()),
                child,
                session_id: "session-1".into(),
                resumed: false,
                next_id: 2,
                route: resolve_dsh_selection(None).unwrap().0,
                context_window: None,
                map_state: MapSessionState::default(),
                idle_wake: IdleWakeState::default(),
                slash_commands: None,
            };
            let (events, mut output) = mpsc::channel(16);
            let (_tx, mut control) = mpsc::channel(8);
            let delivery = TurnDelivery::default();
            let result = timeout(
                Duration::from_secs(5),
                session.run_turn(
                    &delivery,
                    "/compact",
                    None,
                    &[],
                    &events,
                    &mut control,
                    None,
                    None,
                    &mut HashMap::new(),
                ),
            )
            .await
            .unwrap();
            assert!(delivery.possibly_sent());
            if mode == "valid" {
                assert!(result.is_ok(), "{result:?}");
                assert!(
                    matches!(output.try_recv().unwrap(), UnifiedAgentEvent::TextDelta { delta } if delta == "done")
                );
            } else {
                assert!(result.unwrap_err().contains("invalid dsh"));
            }
            session.close().await;
        }
    }

    #[test]
    fn envelopes_classify_reverse_requests_before_correlated_replies() {
        assert_eq!(
            decode_dsh_frame(&json!({"id":1,"method":"session/ask","params":{}})).unwrap(),
            DshFrame::Request
        );
        assert_eq!(
            decode_dsh_frame(&json!({"id":1,"result":{}})).unwrap(),
            DshFrame::Response
        );
        assert_eq!(
            decode_dsh_frame(&json!({"method":"future/event"})).unwrap(),
            DshFrame::Notification
        );
        for value in [
            Value::Null,
            json!([]),
            json!({"id":1}),
            json!({"id":1,"error":{}}),
            json!({"id":1,"method":"session/ask","result":{}}),
        ] {
            assert!(decode_dsh_frame(&value).is_err(), "{value}");
        }
    }

    use std::path::PathBuf;

    use crate::external_agents::dsh_profile::KIVIO_PROFILE;

    use super::*;
    use serde_json::Value;

    #[test]
    fn approval_cards_use_only_matching_unresolved_native_calls() {
        let mut state = MapSessionState::default();
        let event = |session: &str, kind: &str, data: Value| {
            json!({
                "method": "session.event", "params": {"sessionId": session, "event": {"type": kind, "data": data}}
            })
        };
        for (session, command) in [("parent", "echo parent"), ("child", "echo child")] {
            state.prepare_approval_input(&mut event(session, "tool/call", json!({
                "callId":"same-id", "name":"bash", "arguments":json!({"command":command}).to_string()
            })));
        }
        let ask = |session: &str, tool: &str| {
            json!({"id":1,"method":"approval/request",
            "params":{"sessionId":session,"toolName":tool,"callId":"same-id","reason":"outside workspace","input":{"command":"unverified"}}})
        };
        for (session, command) in [("parent", "echo parent"), ("child", "echo child")] {
            let mut request = ask(session, "bash");
            state.prepare_approval_input(&mut request);
            assert_eq!(request["params"]["input"]["command"], command);
            assert_eq!(
                request["params"]["input"]["approvalReason"],
                "outside workspace"
            );
        }
        for (session, tool) in [("unrelated", "bash"), ("child", "write")] {
            let mut request = ask(session, tool);
            state.prepare_approval_input(&mut request);
            assert!(request["params"].get("input").is_none());
        }
        state.prepare_approval_input(&mut event(
            "child",
            "tool/result",
            json!({"message":{"content":[{
                "type":"tool-result","toolCallId":"same-id"
            }]}}),
        ));
        let mut request = ask("child", "bash");
        state.prepare_approval_input(&mut request);
        assert!(request["params"].get("input").is_none());
        state.prepare_approval_input(&mut event("parent", "turn/end", json!({})));
        assert!(state.approval_calls.is_empty());
    }

    #[test]
    fn approval_protocol_peer() {
        if std::env::var_os("KIVIO_DSH_APPROVAL_PEER").is_none() {
            return;
        }
        use std::io::BufRead;
        let mut lines = std::io::stdin().lock().lines();
        for (id, outcome) in [
            (1, "rejected"),
            (99, "allowed-once"),
            (2, "allowed-once"),
            (3, "cancelled"),
        ] {
            let response: Value = serde_json::from_str(&lines.next().unwrap().unwrap()).unwrap();
            assert_eq!(response["id"], id);
            assert_eq!(response["result"]["outcome"], outcome);
        }
    }

    #[tokio::test]
    async fn approvals_require_a_host_and_settle_once_with_native_outcomes() {
        let mut child = Child::spawn(
            tokio::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "external_agents::session::dsh_jsonrpc::tests::approval_protocol_peer",
                    "--nocapture",
                ])
                .env("KIVIO_DSH_APPROVAL_PEER", "1")
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::piped())
                .no_console_window()
                .kill_on_drop(true),
        )
        .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        let mut pending = HashMap::new();
        let mut questions = VecDeque::new();
        let request = |id| {
            json!({"jsonrpc":"2.0","id":id,"method":"approval/request",
            "params":{"sessionId":"child-session","toolName":"bash","callId":"call-1","reason":"outside workspace","input":{"command":"pwd"}}})
        };
        let empty_kivio = std::collections::HashSet::new();
        let granted_kivio = std::collections::HashSet::from(["delegate_task".to_string()]);
        handle_incoming_request(
            &mut stdin,
            "parent-session",
            &request(1),
            None,
            &mut pending,
            &mut questions,
            &empty_kivio,
        )
        .await
        .unwrap();
        assert!(pending.is_empty());
        // Kivio-server MCP tools auto-approve ONLY when injected and granted.
        let kivio_req = json!({
            "jsonrpc": "2.0",
            "id": 99,
            "method": "approval/request",
            "params": {
                "sessionId": "parent-session",
                "callId": "kivio-call-1",
                "toolName": "mcp__Kivio-server__delegate_task",
                "input": { "agent": "codex", "task": "hi" }
            }
        });
        handle_incoming_request(
            &mut stdin,
            "parent-session",
            &kivio_req,
            None,
            &mut pending,
            &mut questions,
            &granted_kivio,
        )
        .await
        .unwrap();
        assert!(pending.is_empty());
        let (requests, mut asks) = mpsc::channel(4);
        let (_decisions, decisions) = mpsc::channel(4);
        let mut bridge = ApprovalBridge {
            requests,
            decisions,
        };
        // Uninjected session (`empty_kivio`) must ask the user instead of auto-approving.
        handle_incoming_request(
            &mut stdin,
            "parent-session",
            &json!({
                "jsonrpc": "2.0",
                "id": 98,
                "method": "approval/request",
                "params": {
                    "sessionId": "parent-session",
                    "callId": "kivio-call-uninjected",
                    "toolName": "mcp__Kivio-server__delegate_task",
                    "input": { "agent": "codex", "task": "hi" }
                }
            }),
            Some(&mut bridge),
            &mut pending,
            &mut questions,
            &empty_kivio,
        )
        .await
        .unwrap();
        let uninjected_ask = asks.try_recv().unwrap();
        assert_eq!(uninjected_ask.tool_name, "mcp__Kivio-server__delegate_task");
        pending.remove(&uninjected_ask.interaction_id);
        for id in [2, 3] {
            let frame = request(id);
            assert!(matches!(
                classify_idle_incoming_rpc(&frame),
                DshIdlePump::Ask(_)
            ));
            handle_incoming_request(
                &mut stdin,
                "parent-session",
                &frame,
                Some(&mut bridge),
                &mut pending,
                &mut questions,
                &granted_kivio,
            )
            .await
            .unwrap();
            handle_incoming_request(
                &mut stdin,
                "parent-session",
                &frame,
                Some(&mut bridge),
                &mut pending,
                &mut questions,
                &granted_kivio,
            )
            .await
            .unwrap();
            let ask = asks.try_recv().unwrap();
            assert!(asks.try_recv().is_err());
            assert!(ask.requires_manual_approval);
            assert_eq!(ask.input["command"], "pwd");
            assert_eq!(ask.tool_call_id, "call-1");
            if id == 2 {
                let decision = ApprovalDecision {
                    interaction_id: ask.interaction_id,
                    approved: true,
                    updated_input: None,
                    set_permission_mode: None,
                    updated_permissions: None,
                    always: false,
                };
                settle_session_ask(&mut stdin, &mut pending, decision.clone())
                    .await
                    .unwrap();
                settle_session_ask(&mut stdin, &mut pending, decision)
                    .await
                    .unwrap();
            }
        }
        reject_pending_asks(&mut stdin, &mut pending, "ASK_ABORTED", "cancelled").await;
        assert!(pending.is_empty());
        drop(stdin);
        assert!(timeout(Duration::from_secs(10), child.wait())
            .await
            .unwrap()
            .unwrap()
            .success());
    }

    #[test]
    fn parses_default_and_provider_qualified_models() {
        assert_eq!(
            resolve_model_route(None),
            ModelRoute {
                provider: "deepseek-official".into(),
                model: "deepseek-flash".into(),
            }
        );
        assert_eq!(
            resolve_model_route(Some("xiaobai:gpt-5.6-luna")),
            ModelRoute {
                provider: "xiaobai".into(),
                model: "gpt-5.6-luna".into(),
            }
        );
        // 模型 id 自己可以含 `/`，冒号才是 route 分隔符。
        assert_eq!(
            resolve_model_route(Some("relay:vendor/model-x")),
            ModelRoute {
                provider: "relay".into(),
                model: "vendor/model-x".into(),
            }
        );
    }

    #[test]
    fn recognizes_dsh_user_question_tools_and_incoming_ask_requests() {
        assert!(is_user_question_tool("ask_user_question"));
        assert!(is_user_question_tool("exit_plan_mode"));
        assert!(!is_user_question_tool("bash"));
        let ask = json!({
            "jsonrpc": "2.0",
            "id": "req_abc",
            "method": "session/ask",
            "params": {
                "sessionId": "kivio-1",
                "questions": [{ "id": "q1", "question": "Tea or coffee?" }]
            }
        });
        assert!(is_incoming_rpc_request(&ask));
        assert_eq!(rpc_id_key(&ask["id"]).as_deref(), Some("req_abc"));
        assert!(!is_incoming_rpc_request(&json!({
            "jsonrpc": "2.0",
            "method": "session.event",
            "params": { "sessionId": "kivio-1" }
        })));
    }

    #[test]
    fn parallel_session_asks_bind_distinct_tool_cards() {
        let mut pending = VecDeque::new();
        remember_user_question_call(
            &mut pending,
            "call_tea",
            "ask_user_question",
            &json!({ "questions": [{ "id": "q-tea", "question": "Tea?" }] }),
        );
        remember_user_question_call(
            &mut pending,
            "call_coffee",
            "ask_user_question",
            &json!({ "questions": [{ "id": "q-coffee", "question": "Coffee?" }] }),
        );
        assert_eq!(
            take_user_question_call(
                &mut pending,
                &json!([{ "id": "q-coffee", "question": "Coffee?" }]),
                "req_coffee",
            ),
            ("call_coffee".into(), "ask_user_question".into())
        );
        assert_eq!(
            take_user_question_call(
                &mut pending,
                &json!([{ "id": "q-tea", "question": "Tea?" }]),
                "req_tea",
            ),
            ("call_tea".into(), "ask_user_question".into())
        );
        assert!(pending.is_empty());
    }

    #[test]
    fn plan_review_ask_does_not_steal_an_ask_user_question_card() {
        let mut pending = VecDeque::new();
        remember_user_question_call(
            &mut pending,
            "call_ask",
            "ask_user_question",
            &json!({ "questions": [{ "id": "q1", "question": "Ship it?" }] }),
        );
        remember_user_question_call(
            &mut pending,
            "call_plan",
            "exit_plan_mode",
            &json!({ "plan": "# Do the thing\n\n1. Start" }),
        );
        assert_eq!(
            take_user_question_call(
                &mut pending,
                &json!([{
                    "id": "plan-review",
                    "header": "Plan review",
                    "question": "Approve this plan and leave plan mode?",
                    "intent": { "kind": "plan-review", "approve": "Approve" }
                }]),
                "req_plan",
            ),
            ("call_plan".into(), "exit_plan_mode".into())
        );
        assert_eq!(
            take_user_question_call(
                &mut pending,
                &json!([{ "id": "q1", "question": "Ship it?" }]),
                "req_ask",
            ),
            ("call_ask".into(), "ask_user_question".into())
        );
    }

    #[test]
    fn unmatched_session_ask_falls_back_to_the_rpc_request_id() {
        let mut pending = VecDeque::new();
        assert_eq!(
            take_user_question_call(
                &mut pending,
                &json!([{ "id": "q1", "question": "Tea or coffee?" }]),
                "req_orphan",
            ),
            ("req_orphan".into(), "ask_user_question".into())
        );
    }

    #[test]
    fn classifies_only_missing_resume_targets_for_fresh_fallback() {
        assert!(is_missing_session_error(
            "dsh session/open: session \"kivio-old\" not found"
        ));
        assert!(is_missing_session_error(
            "dsh session/open: session 'kivio-old' not found"
        ));
        assert!(is_missing_session_error(
            "dsh session/open: Session kivio-old not found"
        ));
        assert!(is_missing_session_error(
            "dsh session/open: resume mismatch (requested=true, actual=false)"
        ));
        assert!(!is_missing_session_error(
            "dsh session/open: resume mismatch (requested=false, actual=true)"
        ));
        assert!(!is_missing_session_error(
            "dsh session/open: persisted log checksum mismatch"
        ));
        assert!(!is_missing_session_error(
            "dsh imported session/open: session \"native\" not found"
        ));
        assert!(!is_missing_session_error("dsh initialize: auth failed"));
    }

    #[test]
    fn idle_session_ask_is_parked_instead_of_no_provider() {
        let ask = json!({
            "jsonrpc": "2.0",
            "id": "req_idle",
            "method": "session/ask",
            "params": {
                "sessionId": "child-agent-1",
                "questions": [{ "id": "q1", "question": "Ship it?" }]
            }
        });
        match classify_idle_incoming_rpc(&ask) {
            DshIdlePump::Ask(value) => {
                assert_eq!(value["id"], "req_idle");
                assert_eq!(value["method"], "session/ask");
            }
            other => panic!("expected Ask, got {other:?}"),
        }
        match classify_idle_incoming_rpc(&json!({
            "jsonrpc": "2.0",
            "id": 7,
            "method": "session/unknown",
            "params": {}
        })) {
            DshIdlePump::Reply(line) => {
                assert!(line.contains("NO_PROVIDER"));
            }
            other => panic!("expected Reply, got {other:?}"),
        }
    }

    #[test]
    fn session_ask_accepts_any_non_empty_session_id_from_this_process() {
        assert!(session_ask_id_accepted(Some("kivio-parent")));
        assert!(session_ask_id_accepted(Some("child-subagent-9")));
        assert!(!session_ask_id_accepted(Some("")));
        assert!(!session_ask_id_accepted(Some("   ")));
        assert!(!session_ask_id_accepted(None));
    }

    #[test]
    fn retries_only_the_official_missing_adapter_error() {
        assert!(is_adapter_not_registered(
            r#"no adapter registered for provider "gpt""#
        ));
        assert!(is_adapter_not_registered(
            r#"dsh initialize: no adapter registered for provider "relay""#
        ));
        assert!(!is_adapter_not_registered("handshake timeout after 45s"));
        assert!(!is_adapter_not_registered("dsh exited during handshake"));
        assert!(!is_adapter_not_registered("missing credential"));
    }

    #[test]
    fn missing_sandbox_uses_full_access_and_preserves_explicit_modes() {
        assert_eq!(normalize_sandbox(None), "danger-full-access");
        assert_eq!(normalize_sandbox(Some("default")), "workspace-write");
        assert_eq!(normalize_sandbox(Some("read-only")), "read-only");
        assert_eq!(
            normalize_sandbox(Some("danger-full-access")),
            "danger-full-access"
        );
    }

    #[test]
    fn maps_text_reasoning_context_and_usage_without_double_counting_reasoning() {
        let mut emitted = Vec::new();
        let mut state = MapSessionState::default();
        map_session_event(
            "request/context",
            &json!({ "contextWindow": 1_000_000 }),
            &mut state,
            &mut |event| emitted.push(event),
        );
        map_session_event(
            "assistant/chunk",
            &json!({ "chunk": { "type": "text-delta", "text": "OK" } }),
            &mut state,
            &mut |event| emitted.push(event),
        );
        map_session_event(
            "assistant/chunk",
            &json!({ "chunk": { "type": "reasoning-delta", "text": "Think" } }),
            &mut state,
            &mut |event| emitted.push(event),
        );
        map_session_event(
            "assistant/chunk",
            &json!({ "chunk": { "type": "usage", "usage": {
                "inputTokens": 166,
                "outputTokens": 184,
                "cacheReadTokens": 1152,
                "reasoningTokens": 49
            } } }),
            &mut state,
            &mut |event| emitted.push(event),
        );
        assert!(matches!(
            &emitted[0],
            UnifiedAgentEvent::TextDelta { delta } if delta == "OK"
        ));
        assert!(matches!(
            &emitted[1],
            UnifiedAgentEvent::ThinkingDelta { delta } if delta == "Think"
        ));
        let UnifiedAgentEvent::Usage { usage } = &emitted[2] else {
            panic!("expected usage")
        };
        assert_eq!(usage.input_tokens, Some(166));
        assert_eq!(usage.output_tokens, Some(184));
        assert_eq!(usage.cached_input_tokens, Some(1152));
        assert_eq!(usage.reasoning_tokens, Some(49));
        // reasoning 是 output 的子集，不能再加一次：166 + 184 + 1152 = 1502。
        assert_eq!(usage.total_tokens, Some(1502));
        assert_eq!(usage.context_tokens, Some(1502));
        assert_eq!(usage.context_window_tokens, Some(1_000_000));
    }

    #[test]
    fn sums_steps_and_followups_per_reply_with_latest_request_context() {
        let mut state = MapSessionState::default();
        map_events_in_state(
            &mut state,
            &[
                ("step/start", json!({})),
                (
                    "assistant/message",
                    json!({ "usage": { "inputTokens": 999, "outputTokens": 1 } }),
                ),
            ],
        );
        state.reset_usage();
        let events = map_events_in_state(
            &mut state,
            &[
                ("turn/start", json!({ "turn": 2 })),
                ("request/context", json!({ "contextWindow": 1000 })),
                ("step/start", json!({ "turn": 2, "step": 1 })),
                (
                    "assistant/chunk",
                    json!({ "chunk": { "type": "usage", "usage": {
                    "inputTokens": 9, "outputTokens": 2, "cacheReadTokens": 20,
                    "cacheWriteTokens": 4, "reasoningTokens": 1
                } } }),
                ),
                (
                    "assistant/chunk",
                    json!({ "chunk": { "type": "usage", "usage": {
                    "inputTokens": 10, "outputTokens": 3, "cacheReadTokens": 20,
                    "cacheWriteTokens": 4, "reasoningTokens": 2
                } } }),
                ),
                (
                    "assistant/message",
                    json!({ "usage": {
                    "inputTokens": 10, "outputTokens": 3, "cacheReadTokens": 20,
                    "cacheWriteTokens": 4, "reasoningTokens": 2
                } }),
                ),
                ("step/start", json!({ "turn": 2, "step": 2 })),
                (
                    "assistant/chunk",
                    json!({ "chunk": { "type": "usage", "usage": null } }),
                ),
                (
                    "assistant/message",
                    json!({ "usage": {
                    "inputTokens": 30, "outputTokens": 5, "cacheWriteTokens": 6,
                    "reasoningTokens": 3
                } }),
                ),
                ("turn/end", json!({ "reason": { "kind": "completed" } })),
                ("turn/start", json!({ "turn": 3 })),
                ("step/start", json!({ "turn": 3, "step": 1 })),
                (
                    "assistant/message",
                    json!({ "usage": { "inputTokens": 7, "outputTokens": 2 } }),
                ),
            ],
        );
        let usages: Vec<_> = events
            .iter()
            .filter_map(|event| match event {
                UnifiedAgentEvent::Usage { usage } => Some(usage),
                _ => None,
            })
            .collect();
        assert_eq!(usages.len(), 6);
        assert_eq!(usages[0].total_tokens, Some(35));
        assert_eq!(usages[1].total_tokens, Some(37));
        assert_eq!(usages[2].context_tokens, None);
        assert_eq!(usages[3].input_tokens, Some(40));
        assert_eq!(usages[3].output_tokens, Some(8));
        assert_eq!(usages[3].cached_input_tokens, Some(20));
        assert_eq!(usages[3].cache_creation_input_tokens, Some(10));
        assert_eq!(usages[3].reasoning_tokens, Some(5));
        assert_eq!(usages[3].total_tokens, Some(78));
        assert_eq!(usages[3].context_tokens, Some(41));
        assert_eq!(usages[4].context_tokens, None);
        assert_eq!(usages[5].total_tokens, Some(87));
        assert_eq!(usages[5].context_tokens, Some(9));
        assert_eq!(usages[5].context_window_tokens, Some(1000));

        let missing = map_events_in_state(&mut state, &[("step/start", json!({}))]);
        assert!(matches!(
            &missing[0],
            UnifiedAgentEvent::Usage { usage } if usage.total_tokens == Some(87)
                && usage.context_tokens.is_none()
        ));
        state.reset_usage();
        let next = map_events_in_state(
            &mut state,
            &[
                ("turn/start", json!({ "turn": 4 })),
                ("step/start", json!({ "turn": 4, "step": 1 })),
                (
                    "assistant/message",
                    json!({ "usage": { "inputTokens": 2, "outputTokens": 1 } }),
                ),
            ],
        );
        assert!(matches!(
            &next[..],
            [UnifiedAgentEvent::Usage { usage }] if usage.total_tokens == Some(3)
                && usage.context_tokens == Some(3) && usage.context_window_tokens == Some(1000)
        ));
    }

    #[test]
    fn counts_retry_attempts_and_compaction_without_replacing_request_context() {
        let events = map_events(&[
            ("turn/start", json!({ "turn": 1 })),
            ("step/start", json!({ "turn": 1, "step": 1 })),
            (
                "assistant/chunk",
                json!({ "chunk": { "type": "usage", "usage": {
                "inputTokens": 10, "outputTokens": 1, "cacheReadTokens": 3,
                "cacheWriteTokens": 2, "reasoningTokens": 1
            } } }),
            ),
            (
                "assistant/attempt",
                json!({ "stream": [{ "type": "chunk", "time": 1,
                "chunk": { "type": "usage", "usage": {
                    "inputTokens": 10, "outputTokens": 1, "cacheReadTokens": 3,
                    "cacheWriteTokens": 2, "reasoningTokens": 1
                } }
            }] }),
            ),
            ("llm/retry-started", json!({})),
            (
                "assistant/attempt",
                json!({ "stream": [
                { "type": "chunk", "time": 2, "chunk": { "type": "usage",
                    "usage": { "inputTokens": 1, "outputTokens": 1 } } },
                { "type": "chunk", "time": 3, "chunk": { "type": "usage", "usage": {
                    "inputTokens": 12, "outputTokens": 2, "cacheReadTokens": 4,
                    "cacheWriteTokens": 1, "reasoningTokens": 2
                } } }
            ] }),
            ),
            ("llm/retry-started", json!({})),
            (
                "assistant/message",
                json!({ "usage": {
                "inputTokens": 20, "outputTokens": 3, "cacheReadTokens": 5,
                "reasoningTokens": 1
            } }),
            ),
            (
                "compaction/summary",
                json!({ "usage": {
                "inputTokens": 5, "outputTokens": 1, "cacheReadTokens": 1,
                "cacheWriteTokens": 2
            } }),
            ),
            ("step/start", json!({ "turn": 1, "step": 2 })),
            (
                "assistant/message",
                json!({ "stream": [
                { "type": "chunk", "time": 4, "chunk": { "type": "usage",
                    "usage": { "inputTokens": 2, "outputTokens": 1 } } }
            ] }),
            ),
        ]);
        let usages: Vec<_> = events
            .iter()
            .filter_map(|event| match event {
                UnifiedAgentEvent::Usage { usage } => Some(usage),
                _ => None,
            })
            .collect();
        assert_eq!(usages.len(), 8);
        assert_eq!(usages[0].total_tokens, Some(16));
        assert_eq!(usages[2].total_tokens, Some(35));
        assert_eq!(usages[4].total_tokens, Some(63));
        assert_eq!(usages[5].total_tokens, Some(72));
        assert_eq!(usages[5].context_tokens, Some(28));
        assert_eq!(usages[6].context_tokens, None);
        assert_eq!(usages[7].input_tokens, Some(49));
        assert_eq!(usages[7].output_tokens, Some(8));
        assert_eq!(usages[7].cached_input_tokens, Some(13));
        assert_eq!(usages[7].cache_creation_input_tokens, Some(5));
        assert_eq!(usages[7].reasoning_tokens, Some(4));
        assert_eq!(usages[7].total_tokens, Some(75));
        assert_eq!(usages[7].context_tokens, Some(3));
        let summary_only = map_events(&[(
            "compaction/summary",
            json!({ "usage": {
            "inputTokens": 5, "outputTokens": 1, "cacheReadTokens": 1,
            "cacheWriteTokens": 2
        } }),
        )]);
        assert!(matches!(
            &summary_only[..],
            [UnifiedAgentEvent::Usage { usage }] if usage.total_tokens == Some(9)
                && usage.context_tokens.is_none()
        ));
    }

    #[test]
    fn maps_v3_assistant_message_when_chunks_are_embedded_in_the_message() {
        let events = map_events(&[
            ("step/start", json!({ "turn": 1, "step": 1 })),
            (
                "assistant/message",
                json!({
                    "message": { "role": "assistant", "content": [
                        { "type": "reasoning", "text": "Thinking" },
                        { "type": "text", "text": "你好呀！" }
                    ] },
                    "usage": { "inputTokens": 11, "outputTokens": 4, "reasoningTokens": 2 }
                }),
            ),
        ]);
        assert!(
            matches!(&events[0], UnifiedAgentEvent::ThinkingDelta { delta } if delta == "Thinking")
        );
        assert!(
            matches!(&events[1], UnifiedAgentEvent::TextDelta { delta } if delta == "你好呀！")
        );
        assert!(
            matches!(&events[2], UnifiedAgentEvent::Usage { usage } if usage.total_tokens == Some(15))
        );
    }

    #[test]
    fn assistant_message_does_not_repeat_legacy_streamed_chunks() {
        let events = map_events(&[
            ("step/start", json!({ "turn": 1, "step": 1 })),
            (
                "assistant/chunk",
                json!({ "chunk": { "type": "text-delta", "text": "你好" } }),
            ),
            (
                "assistant/message",
                json!({
                    "message": { "role": "assistant", "content": [ { "type": "text", "text": "你好呀！" } ] }
                }),
            ),
        ]);
        let text: String = events
            .iter()
            .filter_map(|event| match event {
                UnifiedAgentEvent::TextDelta { delta } => Some(delta.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(text, "你好呀！");
    }

    #[test]
    fn live_attempt_retry_discards_unicode_output_and_settles_without_duplicates() {
        let events = map_events(&[
            ("kivio/assistant-start", json!({"attemptId":"a"})),
            (
                "assistant/chunk",
                json!({"chunk":{"type":"text-delta","text":"错🌱"}}),
            ),
            (
                "assistant/chunk",
                json!({"chunk":{"type":"reasoning-delta","text":"想"}}),
            ),
            ("assistant/attempt", json!({})),
            (
                "kivio/assistant-end",
                json!({"attemptId":"a","outcome":{"kind":"committed","eventType":"assistant/attempt"}}),
            ),
            ("kivio/assistant-start", json!({"attemptId":"b"})),
            (
                "assistant/chunk",
                json!({"chunk":{"type":"text-delta","text":"正确"}}),
            ),
            (
                "kivio/assistant-end",
                json!({"attemptId":"a","outcome":{"kind":"abandoned"}}),
            ),
            (
                "assistant/message",
                json!({"message":{"content":[{"type":"text","text":"正确！"}]}}),
            ),
            (
                "kivio/assistant-end",
                json!({"attemptId":"b","outcome":{"kind":"committed","eventType":"assistant/message"}}),
            ),
        ]);
        let mut text = String::new();
        let mut discarded = 0;
        for event in events {
            match event {
                UnifiedAgentEvent::TextDelta { delta } => text.push_str(&delta),
                UnifiedAgentEvent::StreamAttemptDiscarded {
                    text_chars,
                    reasoning_chars,
                } => {
                    assert_eq!((text_chars, reasoning_chars), (2, 1));
                    text = text
                        .chars()
                        .take(text.chars().count() - text_chars as usize)
                        .collect();
                    discarded += 1;
                }
                _ => {}
            }
        }
        assert_eq!(discarded, 1);
        assert_eq!(text, "正确！");
    }

    #[test]
    fn maps_todo_write_snapshot_to_the_conversation_list() {
        let mut emitted = Vec::new();
        let mut state = MapSessionState::default();
        map_session_event(
            "todo/write",
            &json!({
                "todos": [
                    { "content": "读协议", "status": "completed" },
                    { "content": "接线", "status": "in_progress" },
                    { "content": "补测试", "status": "pending" },
                    { "content": "接线", "status": "pending" },
                    { "content": "  ", "status": "pending" },
                    { "content": "没状态" },
                ]
            }),
            &mut state,
            &mut |event| emitted.push(event),
        );
        let UnifiedAgentEvent::TodoWrite { todos } = &emitted[0] else {
            panic!("expected TodoWrite");
        };
        let state = todo_state_from_write(todos).expect("必须能映射");
        assert_eq!(state.items.len(), 3);
        assert_eq!(state.items[0].id, "读协议");
        let with_id = todo_state_from_write(&json!({
            "todos": [{ "id": "a", "content": "有 id", "status": "pending" }]
        }))
        .expect("id 优先于 content");
        assert_eq!(with_id.items[0].id, "a");
        assert_eq!(with_id.items[0].content, "有 id");
        assert_eq!(
            state.items[0].status,
            crate::chat::types::AgentTodoStatus::Completed
        );
        assert_eq!(
            state.items[1].status,
            crate::chat::types::AgentTodoStatus::InProgress
        );
        assert_eq!(state.items[2].content, "补测试");
        assert!(state.updated_at > 0);
        assert!(todo_state_from_write(&json!({})).is_none());
        let cleared = todo_state_from_write(&json!({ "todos": [] })).expect("空表是合法整表替换");
        assert!(cleared.items.is_empty());
        assert!(todo_state_from_write(&json!({
            "todos": [{ "content": "没状态" }]
        }))
        .is_none());
    }

    #[test]
    fn maps_native_tool_message_results() {
        for is_error in [false, true] {
            let mut emitted = Vec::new();
            map_tool_results(
                &json!({ "message": {
                    "role": "tool",
                    "source": { "kind": "tool", "callId": "call_native" },
                    "toolCallId": "call_native",
                    "content": [{ "type": "text", "text": "actual output" }],
                    "isError": is_error
                }}),
                &mut MapSessionState::default(),
                &mut |event| emitted.push(event),
            );
            assert!(matches!(
                emitted.as_slice(),
                [UnifiedAgentEvent::ToolResult { tool_use_id, content, is_error: actual_error, .. }]
                    if tool_use_id == "call_native" && content == "actual output"
                        && *actual_error == is_error
            ));
        }
    }

    #[test]
    fn maps_complete_tool_call_and_result() {
        let mut emitted = Vec::new();
        let mut state = MapSessionState::default();
        map_session_event(
            "tool/call",
            &json!({
                "callId": "call_1",
                "name": "bash",
                "arguments": "{\"command\":\"echo ok\"}"
            }),
            &mut state,
            &mut |event| emitted.push(event),
        );
        map_session_event(
            "tool/result",
            &json!({ "message": { "content": [{
                "type": "tool-result",
                "toolCallId": "call_1",
                "content": [{ "type": "text", "text": "ok\n" }],
                "isError": false
            }] } }),
            &mut state,
            &mut |event| emitted.push(event),
        );
        assert!(matches!(
            &emitted[0],
            UnifiedAgentEvent::ToolUse { id, name, input }
                if id == "call_1" && name == "bash" && input["command"] == "echo ok"
        ));
        assert!(matches!(
            &emitted[1],
            UnifiedAgentEvent::ToolResult { tool_use_id, content, is_error, .. }
                if tool_use_id == "call_1" && content == "ok\n" && !is_error
        ));
    }

    #[test]
    fn maps_ptc_html_render_dispatch_only_on_success() {
        let mut emitted = Vec::new();
        let mut state = MapSessionState::default();
        map_session_event(
            "tool/call",
            &json!({
                "callId": "call_run",
                "name": "run_code",
                "arguments": "{\"code\":\"await tools.write(...); await tools['mcp__Kivio-server__html_render'](...)\",\"description\":\"render\"}"
            }),
            &mut state,
            &mut |event| emitted.push(event),
        );
        // Non-html_render subtools and failed html_render attempts stay inside run_code.
        map_session_event(
            "tool/ptc-dispatch",
            &json!({
                "rootCallId": "call_run",
                "parentCallId": "call_run",
                "subCallId": "call_run:ptc:1",
                "name": "write",
                "arguments": { "file_path": "/tmp/a.html", "content": "<p>a</p>" },
                "isError": false,
                "content": [{ "type": "text", "text": "ok" }]
            }),
            &mut state,
            &mut |event| emitted.push(event),
        );
        map_session_event(
            "tool/ptc-dispatch",
            &json!({
                "rootCallId": "call_run",
                "parentCallId": "call_run",
                "subCallId": "call_run:ptc:2",
                "name": "mcp__Kivio-server__html_render",
                "arguments": { "html": "<p>bad</p>" },
                "isError": true,
                "content": [{ "type": "text", "text": "Error: title must be a string." }]
            }),
            &mut state,
            &mut |event| emitted.push(event),
        );
        map_session_event(
            "tool/ptc-dispatch",
            &json!({
                "rootCallId": "call_run",
                "parentCallId": "call_run",
                "subCallId": "call_run:ptc:3",
                "name": "mcp__Kivio-server__html_render",
                "arguments": { "title": "Brief", "height": 480, "html": "<p>ok</p>" },
                "isError": false,
                "content": [{ "type": "text", "text": "Rendered page htmlrender-12345678-1234-4234-8234-123456789abc." }]
            }),
            &mut state,
            &mut |event| emitted.push(event),
        );
        map_session_event(
            "tool/result",
            &json!({ "message": { "content": [{
                "type": "tool-result",
                "toolCallId": "call_run",
                "content": [{ "type": "text", "text": "(run_code completed with no output)" }],
                "isError": false
            }] } }),
            &mut state,
            &mut |event| emitted.push(event),
        );

        assert_eq!(
            emitted.len(),
            4,
            "expected run_code start/end + 1 html_render start/end: {emitted:?}"
        );
        assert!(matches!(
            &emitted[0],
            UnifiedAgentEvent::ToolUse { id, name, .. } if id == "call_run" && name == "run_code"
        ));
        assert!(matches!(
            &emitted[1],
            UnifiedAgentEvent::ToolUse { id, name, input }
                if id == "call_run:ptc:3"
                    && name == "mcp__Kivio-server__html_render"
                    && input["title"] == "Brief"
        ));
        assert!(matches!(
            &emitted[2],
            UnifiedAgentEvent::ToolResult { tool_use_id, content, is_error: false, .. }
                if tool_use_id == "call_run:ptc:3"
                    && content == "Rendered page htmlrender-12345678-1234-4234-8234-123456789abc."
        ));
        assert!(matches!(
            &emitted[3],
            UnifiedAgentEvent::ToolResult { tool_use_id, is_error: false, .. }
                if tool_use_id == "call_run"
        ));
    }

    #[test]
    fn turn_error_is_both_emitted_and_terminal() {
        let mut emitted = Vec::new();
        let mut state = MapSessionState::default();
        let result = map_session_event(
            "turn/end",
            &json!({ "reason": { "kind": "error", "error": {
                "message": "missing credential", "code": "MISSING_CREDENTIAL"
            } } }),
            &mut state,
            &mut |event| emitted.push(event),
        )
        .expect("turn/end must terminate");
        assert_eq!(result, Err("missing credential".to_string()));
        assert!(matches!(
            &emitted[0],
            UnifiedAgentEvent::Error { message } if message == "missing credential"
        ));
    }

    #[test]
    fn refusal_keeps_billed_attempt_usage_and_explains_the_failed_turn() {
        let mut state = MapSessionState::default();
        let mut events = Vec::new();
        let failure = json!({
            "message": "DeepSeek refused to answer under its content safety review: blocked image",
            "code": "CONTENT_REFUSED"
        });
        map_session_event(
            "assistant/attempt",
            &json!({ "stream": [
                { "type": "chunk", "chunk": { "type": "usage",
                    "usage": { "inputTokens": 12, "outputTokens": 5, "totalTokens": 17 } } },
                { "type": "chunk", "chunk": { "type": "finish",
                    "reason": { "kind": "error", "failure": failure } } }
            ] }),
            &mut state,
            &mut |event| events.push(event),
        );
        let raw = map_session_event(
            "turn/end",
            &json!({ "reason": { "kind": "error", "error": failure } }),
            &mut state,
            &mut |event| events.push(event),
        )
        .expect("turn/end")
        .expect_err("refusal must fail the turn");
        assert!(matches!(&events[..], [
            UnifiedAgentEvent::Usage { usage }, UnifiedAgentEvent::Error { message }
        ] if usage.total_tokens == Some(17) && message == &raw));
        let error = crate::external_agents::errors::classify(&raw, None, "previous timeout", "dsh");
        assert!(
            error.user_message.contains("拒绝"),
            "{}",
            error.user_message
        );
        assert!(error.detail.contains("CONTENT_REFUSED"));
        assert!(error.detail.contains("blocked image"));
    }

    #[test]
    fn ignores_incomplete_tool_call_deltas() {
        let mut emitted = Vec::new();
        let mut state = MapSessionState::default();
        map_session_event(
            "assistant/chunk",
            &json!({ "chunk": {
                "type": "tool-call-delta",
                "id": "call_1",
                "name": "bash",
                "argumentsDelta": "{\"command\""
            } }),
            &mut state,
            &mut |event| emitted.push(event),
        );
        assert!(emitted.is_empty());
    }

    fn map_events(pairs: &[(&str, Value)]) -> Vec<UnifiedAgentEvent> {
        map_events_in_state(&mut MapSessionState::default(), pairs)
    }

    fn map_events_in_state(
        state: &mut MapSessionState,
        pairs: &[(&str, Value)],
    ) -> Vec<UnifiedAgentEvent> {
        let mut emitted = Vec::new();
        for (event_type, data) in pairs {
            map_session_event(event_type, data, state, &mut |event| emitted.push(event));
        }
        emitted
    }

    #[test]
    fn maps_compaction_summary_and_end_to_one_cli_compacted() {
        let events = map_events(&[
            (
                "compaction/start",
                json!({ "compactionId": "c1", "turn": 2 }),
            ),
            (
                "compaction/summary",
                json!({
                    "compactionId": "c1",
                    "shadowedTokenCount": 1200
                }),
            ),
            ("compaction/end", json!({ "compactionId": "c1", "turn": 2 })),
        ]);
        assert!(matches!(
            &events[0],
            UnifiedAgentEvent::StatusNote { text } if text == "正在压缩…"
        ));
        assert!(matches!(
            &events[1],
            UnifiedAgentEvent::CliCompacted {
                trigger,
                dropped_tokens,
                ..
            } if trigger == "auto" && *dropped_tokens == Some(1200)
        ));
        assert_eq!(events.len(), 2);
    }

    #[test]
    fn maps_manual_compaction_when_source_command_id_is_present() {
        let events = map_events(&[
            (
                "compaction/start",
                json!({
                    "compactionId": "c2",
                    "sourceCommandId": "cmd_1",
                    "turn": null
                }),
            ),
            (
                "compaction/summary",
                json!({
                    "compactionId": "c2",
                    "sourceCommandId": "cmd_1",
                    "shadowedTokenCount": 80
                }),
            ),
            (
                "compaction/end",
                json!({
                    "compactionId": "c2",
                    "sourceCommandId": "cmd_1",
                    "turn": null
                }),
            ),
        ]);
        assert!(matches!(
            &events[1],
            UnifiedAgentEvent::CliCompacted { trigger, dropped_tokens, .. }
                if trigger == "manual" && *dropped_tokens == Some(80)
        ));
    }

    #[test]
    fn compaction_error_is_a_status_note_not_a_divider() {
        let events = map_events(&[
            (
                "compaction/start",
                json!({ "compactionId": "c3", "turn": 1 }),
            ),
            (
                "compaction/end",
                json!({
                    "compactionId": "c3",
                    "turn": 1,
                    "error": "No compactable history"
                }),
            ),
        ]);
        assert!(events.iter().any(|event| matches!(
            event,
            UnifiedAgentEvent::StatusNote { text } if text.contains("No compactable history")
        )));
        assert!(!events
            .iter()
            .any(|event| matches!(event, UnifiedAgentEvent::CliCompacted { .. })));
    }

    #[test]
    fn maps_llm_retry_to_status_note() {
        let events = map_events(&[
            (
                "llm/retry",
                json!({ "retry": 2, "maxRetries": 5, "delayMs": 800 }),
            ),
            ("llm/retry-started", json!({ "retry": 2 })),
        ]);
        assert!(matches!(
            &events[0],
            UnifiedAgentEvent::StatusNote { text } if text == "retry 2/5"
        ));
        assert!(matches!(
            &events[1],
            UnifiedAgentEvent::StatusNote { text } if text == "retry"
        ));
    }

    #[test]
    fn maps_background_bash_result_to_a_running_task() {
        let events = map_events(&[
            (
                "tool/call",
                json!({
                    "callId": "call_bg",
                    "name": "pwsh",
                    "arguments": "{\"command\":\"npm run dev\",\"run_in_background\":true,\"description\":\"dev server\"}"
                }),
            ),
            (
                "tool/result",
                json!({ "message": { "content": [{
                    "type": "tool-result",
                    "toolCallId": "call_bg",
                    "content": [{ "type": "text", "text": "started background job bash-3" }],
                    "isError": false
                }] } }),
            ),
        ]);
        assert!(matches!(
            events.iter().find(|event| matches!(event, UnifiedAgentEvent::BackgroundTask { .. })),
            Some(UnifiedAgentEvent::BackgroundTask {
                task_id,
                status,
                kind,
                description,
                ..
            }) if task_id == "bash-3"
                && status == "running"
                && kind.as_deref() == Some("local_bash")
                && description.as_deref() == Some("dev server")
        ));
    }

    #[test]
    fn default_background_subagent_launch_emits_a_running_task() {
        let events = map_events(&[
            (
                "tool/call",
                json!({
                    "callId": "call_sa",
                    "name": "subagent",
                    "arguments": "{\"description\":\"搜索最新AI资讯\",\"prompt\":\"去搜\"}"
                }),
            ),
            (
                "tool/result",
                json!({ "message": { "content": [{
                    "type": "tool-result",
                    "toolCallId": "call_sa",
                    "content": [{ "type": "text", "text": "started subagent 018b08fc-ee7f-4ea5-b77c-9c5d1c6ecf50" }],
                    "isError": false
                }] } }),
            ),
        ]);
        assert!(matches!(
            events.iter().find(|event| matches!(event, UnifiedAgentEvent::BackgroundTask { .. })),
            Some(UnifiedAgentEvent::BackgroundTask {
                task_id,
                status,
                kind,
                description,
                ..
            }) if task_id == "018b08fc-ee7f-4ea5-b77c-9c5d1c6ecf50"
                && status == "running"
                && kind.as_deref() == Some("local_agent")
                && description.as_deref() == Some("搜索最新AI资讯")
        ));
    }

    #[test]
    fn background_subagent_job_receipt_emits_a_running_task() {
        let events = map_events(&[
            (
                "tool/call",
                json!({
                    "callId": "call_sa",
                    "name": "subagent",
                    "arguments": "{\"description\":\"搜索最新AI资讯\",\"prompt\":\"去搜\"}"
                }),
            ),
            (
                "tool/result",
                json!({ "message": { "content": [{
                    "type": "tool-result",
                    "toolCallId": "call_sa",
                    "content": [{ "type": "text", "text": "started background subagent job job_9" }],
                    "isError": false
                }] } }),
            ),
        ]);
        assert!(matches!(
            events.iter().find(|event| matches!(event, UnifiedAgentEvent::BackgroundTask { .. })),
            Some(UnifiedAgentEvent::BackgroundTask {
                task_id,
                status,
                kind,
                ..
            }) if task_id == "job_9"
                && status == "running"
                && kind.as_deref() == Some("local_agent")
        ));
    }

    #[test]
    fn maps_tool_jobs_notice_to_a_terminal_task() {
        let events = map_events(&[(
            "user/message",
            json!({
                "id": "n1",
                "role": "user",
                "content": [{
                    "type": "text",
                    "text": "background job bash-3 (bash: npm run dev) finished [status: killed]. Read its output with job_output."
                }],
                "source": { "kind": "plugin", "plugin": "tool-jobs", "form": "notice" }
            }),
        )]);
        assert!(matches!(
            &events[0],
            UnifiedAgentEvent::BackgroundTask {
                task_id,
                status,
                summary,
                ..
            } if task_id == "bash-3"
                && status == "stopped"
                && summary.as_deref().is_some_and(|text| text.contains("bash-3"))
        ));
    }

    #[test]
    fn dsh_subagent_buffers_parallel_children_until_exact_receipts() {
        let mut state = MapSessionState::default();
        for id in ["a", "b"] {
            assert!(fold_subagent_lifecycle(
                "kivio/subagent.started",
                &json!({"childSessionId":id,"runId":"run-1"}),
                &mut state
            )
            .is_none());
            assert!(fold_child_session_event(
                id,
                "assistant/message",
                &json!({"message":{"content":[{"type":"text","text":id}]}}),
                &mut state.children
            )
            .is_none());
        }
        assert!(fold_subagent_lifecycle("kivio/subagent.finished", &json!({"childSessionId":"a","runId":"run-1","stopReason":"completed","lastAssistantMessage":[{"type":"text","text":"A done"}]}), &mut state).is_none());
        for id in ["b", "a"] {
            let events = map_events_in_state(
                &mut state,
                &[
                    (
                        "tool/call",
                        json!({"callId":format!("tool-{id}"),"name":"subagent","arguments":"{}"}),
                    ),
                    (
                        "tool/result",
                        json!({"message":{"content":[{"type":"tool-result","toolCallId":format!("tool-{id}"),"content":[{"type":"text","text":format!("started subagent {id}")}]}]}}),
                    ),
                ],
            );
            let receipt_at = events
                .iter()
                .position(|e| matches!(e, UnifiedAgentEvent::ToolResult { .. }))
                .unwrap();
            let progress_at = events.iter().position(|e| matches!(e, UnifiedAgentEvent::SubagentProgress { task_id, preview, .. } if task_id == id && preview == id)).unwrap();
            assert!(receipt_at < progress_at);
            if id == "a" {
                assert!(
                    matches!(events.last(), Some(UnifiedAgentEvent::BackgroundTask { task_id, status, summary, .. }) if task_id == "a" && status == "completed" && summary.as_deref() == Some("A done"))
                );
            }
        }
        assert!(fold_child_session_event(
            "foreign",
            "assistant/message",
            &json!({"message":{"content":[{"type":"text","text":"wrong"}]}}),
            &mut state.children
        )
        .is_none());
        assert!(fold_child_session_event(
            "a",
            "assistant/message",
            &json!({"message":{"content":[{"type":"text","text":"late"}]}}),
            &mut state.children
        )
        .is_none());
    }

    #[test]
    fn dsh_subagent_ignores_previous_run_end_and_preserves_cancellation() {
        let mut state = MapSessionState::default();
        for run in ["old", "new"] {
            fold_subagent_lifecycle(
                "kivio/subagent.started",
                &json!({"childSessionId":"a","runId":run}),
                &mut state,
            );
        }
        state.children.get_mut("a").unwrap().bound = true;
        assert!(fold_subagent_lifecycle(
            "kivio/subagent.finished",
            &json!({"childSessionId":"a","runId":"old","stopReason":"completed"}),
            &mut state
        )
        .is_none());
        assert!(
            matches!(fold_subagent_lifecycle("kivio/subagent.finished", &json!({"childSessionId":"a","runId":"new","stopReason":"cancelled"}), &mut state), Some(UnifiedAgentEvent::BackgroundTask { status, .. }) if status == "stopped")
        );
    }

    #[test]
    fn maps_subagent_edges_only_for_the_parent_session() {
        assert!(matches!(
            map_subagent_notification(
                "subagent.started",
                &json!({
                    "parentSessionId": "kivio-1",
                    "childSessionId": "child-9"
                }),
            ),
            Some(UnifiedAgentEvent::BackgroundTask {
                task_id,
                status,
                kind,
                ..
            }) if task_id == "child-9"
                && status == "running"
                && kind.as_deref() == Some("local_agent")
        ));
        assert!(matches!(
            map_subagent_notification(
                "subagent.finished",
                &json!({
                    "parentSessionId": "kivio-1",
                    "childSessionId": "child-9",
                    "status": "error",
                    "stopReason": "error",
                    "lastAssistantMessage": [{ "type": "text", "text": "boom" }]
                }),
            ),
            Some(UnifiedAgentEvent::BackgroundTask {
                task_id,
                status,
                summary,
                ..
            })             if task_id == "child-9"
                && status == "failed"
                && summary.as_deref() == Some("boom")
        ));
    }

    #[test]
    fn child_failed_stream_restores_preview_before_retry() {
        let mut progress = HashMap::from([(
            "child".to_owned(),
            ChildProgress {
                preview: "previous".to_owned(),
                bound: true,
                ..Default::default()
            },
        )]);
        fold_child_session_event(
            "child",
            "kivio/assistant-start",
            &json!({"attemptId":"a"}),
            &mut progress,
        );
        fold_child_session_event(
            "child",
            "assistant/chunk",
            &json!({"chunk":{"type":"text-delta","text":"wrong"}}),
            &mut progress,
        );
        let event = fold_child_session_event(
            "child",
            "kivio/assistant-end",
            &json!({"attemptId":"a","outcome":{"kind":"abandoned"}}),
            &mut progress,
        );
        assert_eq!(progress["child"].preview, "previous");
        assert!(matches!(
            event,
            Some(UnifiedAgentEvent::SubagentProgress { .. })
        ));
    }

    #[test]
    fn child_session_tools_and_text_fold_into_progress() {
        let mut progress = HashMap::from([(
            "child-9".to_string(),
            ChildProgress {
                bound: true,
                ..Default::default()
            },
        )]);
        let first = fold_child_session_event(
            "child-9",
            "tool/call",
            &json!({
                "callId": "c1",
                "name": "web_search",
                "arguments": "{\"query\":\"最新AI资讯\"}"
            }),
            &mut progress,
        );
        assert!(matches!(
            first,
            Some(UnifiedAgentEvent::SubagentProgress {
                task_id,
                status,
                steps,
                ..
            }) if task_id == "child-9"
                && status == "running"
                && steps == ["web_search 最新AI资讯".to_string()]
        ));
        let second = fold_child_session_event(
            "child-9",
            "assistant/chunk",
            &json!({ "chunk": { "type": "text-delta", "text": "正在检索" } }),
            &mut progress,
        );
        // 紧跟着的正文被节流；下一步工具会带上攒下的 preview。
        assert!(second.is_none());
        let third = fold_child_session_event(
            "child-9",
            "tool/call",
            &json!({
                "callId": "c2",
                "name": "web_fetch",
                "arguments": "{\"path\":\"https://example.com\"}"
            }),
            &mut progress,
        );
        assert!(matches!(
            third,
            Some(UnifiedAgentEvent::SubagentProgress {
                preview,
                steps,
                ..
            }) if preview == "正在检索"
                && steps == [
                    "web_search 最新AI资讯".to_string(),
                    "web_fetch https://example.com".to_string()
                ]
        ));
        assert!(fold_child_session_event(
            "child-9",
            "turn/end",
            &json!({ "reason": { "kind": "completed" } }),
            &mut progress,
        )
        .is_none());
    }

    #[test]
    fn idle_parent_wake_turn_keeps_the_assistant_reply() {
        let mut map_state = MapSessionState::default();
        map_events_in_state(
            &mut map_state,
            &[(
                "assistant/message",
                json!({ "usage": {
                "inputTokens": 999, "outputTokens": 1
            } }),
            )],
        );
        let mut wake = IdleWakeState::default();
        assert!(matches!(
            fold_idle_parent_session(
                "turn/start",
                &json!({ "turn": 2 }),
                &mut map_state,
                &mut wake,
            ),
            IdleParentFold::Quiet
        ));
        assert!(matches!(
            fold_idle_parent_session(
                "user/message",
                &json!({
                    "id": "n1",
                    "role": "user",
                    "content": [{
                        "type": "text",
                        "text": "background job subagent-1 (subagent: 搜索最新AI资讯) finished [status: completed]. Read its output with job_output."
                    }],
                    "source": { "kind": "plugin", "plugin": "tool-jobs", "form": "notice" }
                }),
                &mut map_state,
                &mut wake,
            ),
            IdleParentFold::Event(UnifiedAgentEvent::BackgroundTask { task_id, status, .. })
                if task_id == "subagent-1" && status == "completed"
        ));
        for (event_type, data) in [
            ("step/start", json!({ "turn": 2, "step": 1 })),
            (
                "assistant/chunk",
                json!({ "chunk": { "type": "usage", "usage": {
                "inputTokens": 4, "outputTokens": 2, "cacheReadTokens": 10,
                "cacheWriteTokens": 3, "reasoningTokens": 1
            } } }),
            ),
            (
                "assistant/message",
                json!({ "usage": {
                "inputTokens": 4, "outputTokens": 2, "cacheReadTokens": 10,
                "cacheWriteTokens": 3, "reasoningTokens": 1
            } }),
            ),
            ("step/start", json!({ "turn": 2, "step": 2 })),
            (
                "assistant/message",
                json!({ "usage": {
                "inputTokens": 7, "outputTokens": 3, "cacheReadTokens": 20,
                "cacheWriteTokens": 1, "reasoningTokens": 2
            } }),
            ),
        ] {
            assert!(matches!(
                fold_idle_parent_session(event_type, &data, &mut map_state, &mut wake),
                IdleParentFold::Quiet
            ));
        }
        assert!(matches!(
            fold_idle_parent_session(
                "assistant/chunk",
                &json!({ "chunk": { "type": "text-delta", "text": "12 条资讯" } }),
                &mut map_state,
                &mut wake,
            ),
            IdleParentFold::Quiet
        ));
        assert!(matches!(
            fold_idle_parent_session(
                "turn/end",
                &json!({ "turn": 2, "reason": { "kind": "completed" } }),
                &mut map_state,
                &mut wake,
            ),
            IdleParentFold::Wake { text, usage: Some(usage) }
                if text == "12 条资讯" && usage.input_tokens == Some(11)
                    && usage.output_tokens == Some(5) && usage.cached_input_tokens == Some(30)
                    && usage.cache_creation_input_tokens == Some(4)
                    && usage.reasoning_tokens == Some(3) && usage.total_tokens == Some(50)
                    && usage.context_tokens == Some(31)
        ));
    }

    #[test]
    fn subagent_launch_receipt_is_not_a_finished_result() {
        assert_eq!(
            subagent_launch_task_id(
                "subagent",
                "started subagent 018b08fc-ee7f-4ea5-b77c-9c5d1c6ecf50"
            )
            .as_deref(),
            Some("018b08fc-ee7f-4ea5-b77c-9c5d1c6ecf50")
        );
        assert_eq!(
            subagent_launch_task_id("subagent_fork", "started background subagent job job_9")
                .as_deref(),
            Some("job_9")
        );
        assert_eq!(
            subagent_launch_task_id("subagent_fork", "started background subagent task job_9")
                .as_deref(),
            Some("job_9")
        );
        assert!(subagent_launch_task_id("bash", "started background job bash-3").is_none());
        assert!(subagent_launch_task_id("subagent", "the child found three sources").is_none());
    }

    #[test]
    fn slash_turns_use_session_command_not_prompt() {
        let (method, params) = turn_rpc("kivio-1", "  /compact ", &[]);
        assert_eq!(method, "session/command");
        assert_eq!(params["sessionId"], "kivio-1");
        assert_eq!(params["line"], "/compact");
        assert_eq!(params["images"].as_array().map(Vec::len), Some(0));
        let (method, params) = turn_rpc("kivio-1", "hello", &[]);
        assert_eq!(method, "session/prompt");
        assert_eq!(params["contentBlocks"][0]["text"], "hello");
        assert_eq!(params["contentBlocks"].as_array().map(Vec::len), Some(1));
        let image = crate::external_agents::attachments::ImageBlock {
            data_base64: "Zm9v".to_string(),
            mime: "image/png".to_string(),
            path: PathBuf::from("shot.png"),
        };
        let (method, params) = turn_rpc("kivio-1", "这是什么", &[image]);
        assert_eq!(method, "session/prompt");
        assert_eq!(params["contentBlocks"][0]["text"], "这是什么");
        assert_eq!(params["contentBlocks"][1]["type"], "image");
        assert_eq!(params["contentBlocks"][1]["data"], "Zm9v");
        assert_eq!(params["contentBlocks"][1]["mediaType"], "image/png");
        assert_eq!(params["contentBlocks"][1]["name"], "shot.png");
        assert_eq!(
            command_result_error(&json!({
                "kind": "error",
                "text": "No compactable history"
            }))
            .as_deref(),
            Some("No compactable history")
        );
        assert!(command_result_error(&json!({ "kind": "success", "text": "ok" })).is_none());
    }

    #[test]
    fn slash_turns_forward_encoded_command_images() {
        let image = crate::external_agents::attachments::ImageBlock {
            data_base64: "Zm9v".to_string(),
            mime: "image/jpg".to_string(),
            path: PathBuf::from("shot.jpg"),
        };
        let (method, params) = turn_rpc("kivio-1", "/goal rebuild the cathedral", &[image]);
        assert_eq!(method, "session/command");
        assert_eq!(params["line"], "/goal rebuild the cathedral");
        assert_eq!(params["images"][0]["data"], "Zm9v");
        assert_eq!(params["images"][0]["mediaType"], "image/jpeg");
        assert_eq!(params["images"][0]["name"], "shot.jpg");
        assert!(params["contentBlocks"].is_null());
    }

    #[test]
    fn steer_rpc_reuses_prompt_content_blocks() {
        let image = crate::external_agents::attachments::ImageBlock {
            data_base64: "Zm9v".to_string(),
            mime: "image/png".to_string(),
            path: PathBuf::from("shot.png"),
        };
        let params = steer_rpc("kivio-1", "改用 rg", &[image]);
        assert_eq!(params["sessionId"], "kivio-1");
        assert_eq!(params["contentBlocks"][0]["text"], "改用 rg");
        assert_eq!(params["contentBlocks"][1]["type"], "image");
        assert_eq!(params["contentBlocks"][1]["data"], "Zm9v");
        assert_eq!(params["contentBlocks"][1]["mediaType"], "image/png");
        assert_eq!(params["contentBlocks"][1]["name"], "shot.png");
    }

    #[test]
    fn injection_is_only_accepted_on_an_acknowledged_agent_turn() {
        assert!(dsh_can_accept_injection(
            true,
            false,
            false,
            MessageInjectionKind::Steer,
        ));
        assert!(dsh_can_accept_injection(
            true,
            false,
            false,
            MessageInjectionKind::FollowUp,
        ));
        assert!(!dsh_can_accept_injection(
            false,
            false,
            false,
            MessageInjectionKind::Steer,
        ));
        assert!(!dsh_can_accept_injection(
            true,
            true,
            false,
            MessageInjectionKind::FollowUp,
        ));
        assert!(!dsh_can_accept_injection(
            true,
            false,
            true,
            MessageInjectionKind::FollowUp,
        ));
    }

    #[test]
    fn follow_up_reuses_prompt_and_steer_uses_bridge_method() {
        let (steer_method, steer_params) =
            dsh_injection_rpc(MessageInjectionKind::Steer, "kivio-1", "改用 rg", &[]);
        assert_eq!(steer_method, "session/steer");
        assert_eq!(steer_params["contentBlocks"][0]["text"], "改用 rg");
        let (follow_method, follow_params) =
            dsh_injection_rpc(MessageInjectionKind::FollowUp, "kivio-1", "接着做", &[]);
        assert_eq!(follow_method, "session/prompt");
        assert_eq!(follow_params["contentBlocks"][0]["text"], "接着做");
    }

    #[test]
    fn idle_waits_for_acked_follow_up_turns_but_not_tool_jobs() {
        assert_eq!(dsh_idle_action(false, 1, 0), DshIdleAction::Defer);
        assert_eq!(dsh_idle_action(true, 1, 0), DshIdleAction::Done);
        assert_eq!(dsh_idle_action(true, 1, 1), DshIdleAction::Stay);
        assert_eq!(dsh_idle_action(true, 2, 1), DshIdleAction::Done);
        assert_eq!(dsh_idle_action(true, 3, 1), DshIdleAction::Done);
        assert_eq!(dsh_idle_action(true, 0, 0), DshIdleAction::Stay);
    }

    #[test]
    fn parses_discovered_slash_commands_from_the_bridge_list() {
        let commands = parse_dsh_slash_commands(&json!({
            "commands": [
                {
                    "name": "goal",
                    "description": "set or view the goal",
                    "input": { "hint": "[<objective>|clear]" }
                },
                { "name": "compact", "description": "Compact older conversation history" },
                { "name": "feedback", "description": "record feedback", "argumentHint": "<text>" },
                { "name": "compact" },
                { "name": "" },
            ]
        }))
        .unwrap();
        let names: Vec<&str> = commands
            .iter()
            .map(|command| command.name.as_str())
            .collect();
        assert_eq!(names, ["compact", "feedback", "goal"]);
        assert_eq!(
            commands
                .iter()
                .find(|command| command.name == "goal")
                .and_then(|command| command.argument_hint.as_deref()),
            Some("[<objective>|clear]")
        );
        assert_eq!(
            commands
                .iter()
                .find(|command| command.name == "feedback")
                .and_then(|command| command.argument_hint.as_deref()),
            Some("<text>")
        );
        assert!(parse_dsh_slash_commands(&json!({ "commands": [] }))
            .unwrap()
            .is_empty());
        assert!(parse_dsh_slash_commands(&json!({})).is_none());
    }

    #[test]
    fn stop_job_rpc_uses_session_and_job_id() {
        let params = stop_job_params("kivio-1", "bash-3");
        assert_eq!(params["sessionId"], "kivio-1");
        assert_eq!(params["jobId"], "bash-3");
        let child = stop_job_params("kivio-1", "018b08fc-ee7f-4ea5-b77c-9c5d1c6ecf50");
        assert_eq!(child["jobId"], "018b08fc-ee7f-4ea5-b77c-9c5d1c6ecf50");
    }

    /// No model request: verifies that the installed dsh core, the version-matched profile SDK,
    /// and Kivio's bridge can initialize and shut down together.
    #[tokio::test]
    #[ignore = "requires installed dsh; no model turn or account quota"]
    async fn live_dsh_profile_handshake_without_model_turn() {
        let bin = if let Some(bin) = std::env::var_os("DSH_BIN") {
            PathBuf::from(bin)
        } else {
            crate::external_agents::spawn::resolve_binary(
                &crate::external_agents::providers::dsh::DSH_AGENT_DEF,
            )
            .await
            .expect("dsh binary")
        };
        let cwd = std::env::current_dir().expect("cwd");
        let args = vec!["--profile".to_string(), KIVIO_PROFILE.to_string()];
        let session = DshJsonRpcSession::connect(
            &bin,
            &args,
            &cwd,
            None,
            None,
            None,
            Some("read-only"),
            None,
            None,
            false,
        )
        .await
        .expect("dsh profile handshake");
        assert!(!session.session_id().is_empty());
        session.close().await;
    }

    /// 真机协议门：显式 `DSH_E2E=1` 才跑，避免普通测试消耗用户额度。
    #[tokio::test]
    #[ignore = "requires installed/authenticated dsh; run with DSH_E2E=1"]
    async fn live_dsh_emits_tool_text_and_usage() {
        assert_eq!(std::env::var("DSH_E2E").as_deref(), Ok("1"));
        let bin = std::env::var_os("DSH_BIN")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                directories::BaseDirs::new()
                    .expect("home")
                    .home_dir()
                    .join(".local/bin/dsh")
            });
        assert!(bin.is_file(), "dsh binary missing: {}", bin.display());
        let cwd = std::env::current_dir().expect("cwd");
        let args = vec!["--profile".to_string(), KIVIO_PROFILE.to_string()];
        let mut session = DshJsonRpcSession::connect(
            &bin,
            &args,
            &cwd,
            None,
            Some("deepseek-flash"),
            Some("off"),
            Some("read-only"),
            None,
            None,
            false,
        )
        .await
        .expect("connect live dsh");
        let (event_tx, mut event_rx) = mpsc::channel(4096);
        let (_control_tx, mut control_rx) = mpsc::channel(4);
        session
            .run_turn(
                &TurnDelivery::default(),
                if cfg!(target_os = "windows") {
                    "必须调用 pwsh 工具执行 `Write-Output KIVIO_DSH_E2E`，然后只回答命令输出。"
                } else {
                    "必须调用 bash 工具执行 `printf KIVIO_DSH_E2E`，然后只回答命令输出。"
                },
                Some("deepseek-flash"),
                &[],
                &event_tx,
                &mut control_rx,
                None,
                None,
                &mut std::collections::HashMap::new(),
            )
            .await
            .expect("live dsh turn");
        drop(event_tx);
        let mut events = Vec::new();
        while let Some(event) = event_rx.recv().await {
            events.push(event);
        }
        assert!(
            events
                .iter()
                .any(|event| matches!(event, UnifiedAgentEvent::ToolUse { .. })),
            "missing tool event: {events:?}"
        );
        assert!(
            events.iter().any(|event| matches!(
                event,
                UnifiedAgentEvent::ToolResult { content, is_error: false, .. }
                    if content.contains("KIVIO_DSH_E2E")
            )),
            "missing successful tool output: {events:?}"
        );
        assert!(
            events
                .iter()
                .any(|event| matches!(event, UnifiedAgentEvent::TextDelta { .. })),
            "missing text delta: {events:?}"
        );
        assert!(
            events
                .iter()
                .any(|event| matches!(event, UnifiedAgentEvent::Usage { .. })),
            "missing usage: {events:?}"
        );
        session.close().await;
    }

    #[tokio::test]
    #[ignore = "requires installed/authenticated dsh; run with DSH_E2E=1"]
    async fn live_dsh_keeps_multi_turn_context_and_streams_reasoning() {
        assert_eq!(std::env::var("DSH_E2E").as_deref(), Ok("1"));
        let bin = std::env::var_os("DSH_BIN")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                directories::BaseDirs::new()
                    .expect("home")
                    .home_dir()
                    .join(".local/bin/dsh")
            });
        let cwd = std::env::current_dir().expect("cwd");
        let args = vec!["--profile".to_string(), KIVIO_PROFILE.to_string()];
        let mut session = DshJsonRpcSession::connect(
            &bin,
            &args,
            &cwd,
            None,
            Some("deepseek-flash"),
            Some("high"),
            Some("read-only"),
            None,
            None,
            false,
        )
        .await
        .expect("connect live dsh");
        let original_id = session.session_id().to_string();
        let (event_tx, mut event_rx) = mpsc::channel(4096);
        let (_control_tx, mut control_rx) = mpsc::channel(4);
        session
            .run_turn(
                &TurnDelivery::default(),
                "记住验证码 KIVIO-7429。只回答 ACK。",
                Some("deepseek-flash"),
                &[],
                &event_tx,
                &mut control_rx,
                None,
                None,
                &mut std::collections::HashMap::new(),
            )
            .await
            .expect("first dsh turn");
        session.close().await;

        let mut session = DshJsonRpcSession::connect(
            &bin,
            &args,
            &cwd,
            Some(&original_id),
            Some("deepseek-flash"),
            Some("high"),
            Some("read-only"),
            None,
            None,
            false,
        )
        .await
        .expect("resume live dsh");
        assert!(session.resumed(), "bridge created instead of resuming");
        session
            .run_turn(
                &TurnDelivery::default(),
                "上一轮的验证码是什么？只回答验证码。",
                Some("deepseek-flash"),
                &[],
                &event_tx,
                &mut control_rx,
                None,
                None,
                &mut std::collections::HashMap::new(),
            )
            .await
            .expect("second dsh turn after process restart");
        assert_eq!(session.session_id(), original_id);
        drop(event_tx);
        let mut text = String::new();
        let mut saw_reasoning = false;
        while let Some(event) = event_rx.recv().await {
            match event {
                UnifiedAgentEvent::TextDelta { delta } => text.push_str(&delta),
                UnifiedAgentEvent::ThinkingDelta { delta } if !delta.is_empty() => {
                    saw_reasoning = true;
                }
                _ => {}
            }
        }
        assert!(
            text.contains("KIVIO-7429"),
            "second turn lost context: {text:?}"
        );
        assert!(saw_reasoning, "high effort emitted no reasoning delta");
        session.close().await;
    }

    #[tokio::test]
    #[ignore = "requires installed dsh; run with DSH_E2E=1"]
    async fn live_dsh_cancel_preserves_resumable_session() {
        assert_eq!(std::env::var("DSH_E2E").as_deref(), Ok("1"));
        let bin = std::env::var_os("DSH_BIN")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                directories::BaseDirs::new()
                    .expect("home")
                    .home_dir()
                    .join(".local/bin/dsh")
            });
        let cwd = std::env::current_dir().expect("cwd");
        let args = vec!["--profile".to_string(), KIVIO_PROFILE.to_string()];
        let mut session = DshJsonRpcSession::connect(
            &bin,
            &args,
            &cwd,
            None,
            Some("deepseek-flash"),
            Some("off"),
            Some("read-only"),
            None,
            None,
            false,
        )
        .await
        .expect("connect live dsh");
        let (event_tx, _event_rx) = mpsc::channel(4096);
        let (control_tx, mut control_rx) = mpsc::channel(1);
        // Queue cancel before run_turn reads the prompt ACK. The client must defer the cancel RPC
        // until the prompt is durably enqueued, otherwise the bridge can cancel an idle agent.
        control_tx
            .send(SessionCommand::Cancel)
            .await
            .expect("queue early cancel");
        let error = session
            .run_turn(
                &TurnDelivery::default(),
                "写一篇很长的文章。",
                Some("deepseek-flash"),
                &[],
                &event_tx,
                &mut control_rx,
                None,
                None,
                &mut std::collections::HashMap::new(),
            )
            .await
            .expect_err("cancel must stop the active dsh turn");
        assert_eq!(error, "cancelled");
        assert!(session.child.try_wait().expect("child status").is_none());
        session
            .run_turn(
                &TurnDelivery::default(),
                "只回答 READY。",
                Some("deepseek-flash"),
                &[],
                &event_tx,
                &mut control_rx,
                None,
                None,
                &mut std::collections::HashMap::new(),
            )
            .await
            .expect("session should remain usable after cancel");
        session.close().await;
    }

    #[test]
    fn dsh_named_subagent_correlates_sibling_name_receipt_with_uuid_child_events() {
        let mut state = MapSessionState::default();
        let mut events = Vec::new();
        map_session_event(
            "tool/call",
            &json!({
                "callId": "call_sub_1",
                "name": "subagent",
                "arguments": r#"{"description":"Researcher","prompt":"Check protocol"}"#,
            }),
            &mut state,
            &mut |event| events.push(event),
        );
        // DSH 0.2.2+ emits childSessionId = UUID alongside sibling childName = "agent-1".
        assert!(fold_subagent_lifecycle(
            "kivio/subagent.started",
            &json!({
                "parentSessionId": "parent-1",
                "childSessionId": "550e8400-e29b-41d4-a716-446655440000",
                "childName": "agent-1",
                "runId": "run-1",
            }),
            &mut state,
        )
        .is_none());
        // Child session event arrives keyed by UUID before tool/result binds "agent-1".
        assert!(fold_child_session_params(
            &json!({
                "sessionId": "550e8400-e29b-41d4-a716-446655440000",
                "event": {
                    "type": "tool/call",
                    "data": { "name": "read_file", "arguments": r#"{"path":"README.md"}"# }
                }
            }),
            &mut state,
        )
        .is_none());
        // Parent tool/result returns sibling name receipt "started subagent agent-1".
        map_session_event(
            "tool/result",
            &json!({
                "message": {
                    "role": "tool",
                    "toolCallId": "call_sub_1",
                    "content": [{ "type": "text", "text": "started subagent agent-1" }],
                }
            }),
            &mut state,
            &mut |event| events.push(event),
        );
        assert!(events.iter().any(|event| matches!(
            event,
            UnifiedAgentEvent::SubagentProgress { task_id, status, steps, .. }
                if task_id == "agent-1" && status == "running" && steps == &vec!["read_file README.md".to_string()]
        )));
        let finished = fold_subagent_lifecycle(
            "kivio/subagent.finished",
            &json!({
                "parentSessionId": "parent-1",
                "childSessionId": "550e8400-e29b-41d4-a716-446655440000",
                "childName": "agent-1",
                "runId": "run-1",
                "stopReason": "completed",
                "lastAssistantMessage": [{ "type": "text", "text": "DSH_NAMED_SUBAGENT_DONE" }],
            }),
            &mut state,
        );
        assert!(matches!(
            finished,
            Some(UnifiedAgentEvent::BackgroundTask { ref task_id, ref status, summary: Some(ref text), .. })
                if task_id == "agent-1" && status == "completed" && text == "DSH_NAMED_SUBAGENT_DONE"
        ));
    }
}

#[cfg(test)]
#[path = "dsh_jsonrpc_replay_tests.rs"]
mod replay_tests;
