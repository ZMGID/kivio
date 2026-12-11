use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};
use std::time::Instant;

static LIVE_SESSION_KIVIO_TOOLS: LazyLock<parking_lot::Mutex<HashMap<Uuid, HashSet<String>>>> =
    LazyLock::new(|| parking_lot::Mutex::new(HashMap::new()));
static LIVE_SESSION_UNSETTLED_DELIVERED: LazyLock<parking_lot::Mutex<HashSet<Uuid>>> =
    LazyLock::new(|| parking_lot::Mutex::new(HashSet::new()));

fn remember_live_session_kivio_tools(instance_id: Uuid, tools: HashSet<String>) {
    if tools.is_empty() {
        LIVE_SESSION_KIVIO_TOOLS.lock().remove(&instance_id);
    } else {
        LIVE_SESSION_KIVIO_TOOLS.lock().insert(instance_id, tools);
    }
}

fn live_session_kivio_tools(instance_id: Uuid) -> HashSet<String> {
    LIVE_SESSION_KIVIO_TOOLS
        .lock()
        .get(&instance_id)
        .cloned()
        .unwrap_or_default()
}

fn mark_live_session_unsettled_delivered(instance_id: Uuid) {
    LIVE_SESSION_UNSETTLED_DELIVERED.lock().insert(instance_id);
}

fn clear_live_session_unsettled_delivered(instance_id: Uuid) {
    LIVE_SESSION_UNSETTLED_DELIVERED.lock().remove(&instance_id);
}

fn live_session_delivered_unsettled(instance_id: Uuid) -> bool {
    LIVE_SESSION_UNSETTLED_DELIVERED
        .lock()
        .contains(&instance_id)
}

fn forget_live_session_tracking(instance_id: Uuid) {
    LIVE_SESSION_KIVIO_TOOLS.lock().remove(&instance_id);
    LIVE_SESSION_UNSETTLED_DELIVERED.lock().remove(&instance_id);
}

fn select_live_reuse_prompt<'a>(
    instance_id: Uuid,
    live_reuse_prompt: &'a str,
    resume_reuse_prompt: &'a str,
) -> &'a str {
    if live_session_delivered_unsettled(instance_id) {
        live_reuse_prompt
    } else {
        resume_reuse_prompt
    }
}

use chrono::Local;
use tauri::{AppHandle, Manager, State};
use uuid::Uuid;

use crate::chat::agent::AgentRunEntry;
use crate::chat::commands::{
    emit_chat_stream_delta, emit_chat_tool_record, push_assistant_message,
};
use crate::chat::memory::l1_prompt_block;
use crate::chat::model::ModelUsage;
use crate::chat::protocol::{emit_run_event, ChatRunEvent, ChatSegmentPayload};
use crate::chat::storage::live_set_system_prompt;
use crate::chat::types::{
    AgentTodoState, ChatMessageSegment, ChatMessageSegmentKind, ChatMessageSegmentPhase,
    CompactionBoundaryRecord, ToolCallRecord, ToolCallStatus,
};
use crate::chat::Conversation;
use crate::external_agents::prompt::{
    build_external_daemon_instructions, compose_external_prompt,
    compose_external_prompt_passthrough, instructions_via_launch_flag, is_cli_slash_input,
};
use crate::external_agents::providers::claude::append_system_prompt_file_args;
use crate::external_agents::registry::get_agent_def;
use crate::external_agents::session::live::{LaunchConfig, SessionLease};
use crate::external_agents::session::{
    persist_delivered_session, resolve_agent_resume_context, save_live_binding, stable_prompt_hash,
};
use crate::external_agents::skill_stage::{skill_cwd_alias_segment, stage_active_skill};
use crate::external_agents::slash::{self};
use crate::external_agents::spawn::{
    drain_stderr, kill_agent_process_tree, resolve_binary, spawn_agent, tail_chars,
};
use crate::external_agents::types::{
    AdditionalDirsStrategy, ApprovalStrategy, CapabilitySupport, ModelSelectionStrategy,
    RegenerateStrategy, RetryStrategy, RewindStrategy, RuntimeAgentDef, RuntimeBuildOptions,
    RuntimeContext, StreamFormat, UnifiedAgentEvent,
};
use crate::external_agents::workspace::{ensure_effective_cwd, extra_allowed_dirs_for_agent};
use crate::state::AppState;

/// Emitted (as a leading text banner) when a persistent-session turn expected to resume a native
/// session but had to reconnect fresh — the CLI's prior context is gone (R4 "resume 失败降级：
/// 提示上下文已丢失而非静默重放"). Rendered as a markdown blockquote so it reads as a system notice
/// and stays visually separate from the answer. TextDelta is chosen over Raw because Raw is only
/// surfaced when the turn produces no other output (see `apply_unified_event`), which would make
/// the notice silently vanish on the common case where the fresh turn does answer — defeating the
/// "不静默" goal. This uses the existing TextDelta variant, so no event/payload shape changes.
const CONTEXT_RESET_NOTICE: &str =
    "> ⚠️ 会话上下文已重置：原生会话无法恢复，本轮之前的对话历史对该 CLI 不可见。\n\n";

fn context_reset_notice_event() -> UnifiedAgentEvent {
    UnifiedAgentEvent::TextDelta {
        delta: CONTEXT_RESET_NOTICE.to_string(),
    }
}

/// 系统提示落盘文件的前缀。启动 GC 也认这个前缀（`screenshot::cleanup_orphan_temp_files`），
/// 崩溃留下的残渣 24h 后被回收。
const SYSTEM_PROMPT_FILE_PREFIX: &str = "kivio-extsys-";

/// The assistant message is saved and its terminal event is published.
#[must_use]
#[derive(Debug, PartialEq, Eq)]
pub enum ExternalCliTurnOutcome {
    Completed,
    Failed(String),
    Cancelled,
}

impl ExternalCliTurnOutcome {
    pub fn require_completed(self) -> Result<(), String> {
        match self {
            Self::Completed => Ok(()),
            Self::Failed(message) => Err(message),
            Self::Cancelled => Err("cancelled".into()),
        }
    }
}

fn translate_cli_dirs(cli_bin: &Path, dirs: Vec<String>) -> Vec<String> {
    dirs.into_iter()
        .map(|dir| {
            crate::external_agents::wsl::path_for_cli(cli_bin, Path::new(&dir))
                .to_string_lossy()
                .into_owned()
        })
        .collect()
}

/// 把会话级系统指令（全局系统提示 + 集指令 + Memory + cwd 提示）写到一个文件，供 CLI 用
/// `--append-system-prompt-file` 读取（A1）。
///
/// **为什么是 file 而不是内联字符串**：Windows 命令行有 32767 字符上限，而含 Memory 块的
/// instructions 可能超；npm 安装的用户拿到的是 `claude.cmd`，长参数在批处理转义那层还有风险。
///
/// 路径按 conversation_id 固定 ⇒ **每轮覆写同一个文件**，不会随轮次累积（每个会话最多一个）。
fn write_system_prompt_file(conversation_id: &str, instructions: &str) -> Result<PathBuf, String> {
    // conversation_id 来自内部 uuid，但仍做一次保守净化——它要拼进文件名。
    let safe_id: String = conversation_id
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
                ch
            } else {
                '_'
            }
        })
        .collect();
    let path = std::env::temp_dir().join(format!("{SYSTEM_PROMPT_FILE_PREFIX}{safe_id}.md"));
    std::fs::write(&path, instructions).map_err(|e| format!("write system prompt file: {e}"))?;
    Ok(path)
}

pub async fn run_external_cli_slash_command(
    app: &AppHandle,
    state: &State<'_, AppState>,
    conversation: &mut Conversation,
    slash_command: &str,
) -> Result<ExternalCliTurnOutcome, String> {
    if !is_cli_slash_input(slash_command) {
        return Err("外部 CLI slash 命令必须以 / 开头".to_string());
    }
    let _bot_activity = conversation
        .bot_id
        .as_deref()
        .map(|bot_id| {
            crate::bots::service(app)
                .inner()
                .begin_activity(bot_id, &conversation.id)
        })
        .transpose()?;
    let bot_guard = conversation
        .bot_id
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .map(|id| (id.to_string(), conversation.id.clone()));
    if let Some((ref bot_id, ref conv_id)) = bot_guard {
        crate::bots::runtime::on_bot_turn_started(app, bot_id, conv_id);
    }
    let res = run_external_cli_reply(
        app,
        state,
        conversation,
        None,
        slash_command,
        &[],
        &[],
        None,
        AgentRunEntry::Send,
    )
    .await;
    if let Some((bot_id, conv_id)) = bot_guard {
        let ok = matches!(res, Ok(ExternalCliTurnOutcome::Completed));
        crate::bots::runtime::on_bot_turn_finished(app, &bot_id, &conv_id, None, ok);
    }
    res
}

#[allow(clippy::too_many_arguments)]
pub async fn run_external_cli_reply(
    app: &AppHandle,
    state: &State<'_, AppState>,
    conversation: &mut Conversation,
    title_from_first_user: Option<&str>,
    latest_user_message: &str,
    image_paths: &[std::path::PathBuf],
    file_paths: &[std::path::PathBuf],
    active_skill_id: Option<&str>,
    entry: AgentRunEntry,
) -> Result<ExternalCliTurnOutcome, String> {
    run_external_cli_reply_in(
        app,
        state,
        conversation,
        title_from_first_user,
        latest_user_message,
        image_paths,
        file_paths,
        active_skill_id,
        entry,
        None,
        None,
        None,
    )
    .await
}

/// Automation steps share a workspace even though each CLI has its own session.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn run_external_cli_reply_in(
    app: &AppHandle,
    state: &State<'_, AppState>,
    conversation: &mut Conversation,
    title_from_first_user: Option<&str>,
    latest_user_message: &str,
    image_paths: &[std::path::PathBuf],
    file_paths: &[std::path::PathBuf],
    active_skill_id: Option<&str>,
    entry: AgentRunEntry,
    working_directory: Option<&std::path::Path>,
    model_override: Option<&str>,
    silent_terminal: Option<&crate::chat::commands::SilentReplyTerminal<'_>>,
) -> Result<ExternalCliTurnOutcome, String> {
    let run_generation = state
        .chat_runtime()
        .begin_reply_generation(&conversation.id)
        .ok_or_else(|| "cancelled".to_string())?;
    let run_id = format!("ext-run-{}-{}", run_generation, Uuid::new_v4());
    let _reply_guard = crate::chat::commands::ChatReplyGuard::try_new(
        state,
        &conversation.id,
        &run_id,
        run_generation,
    )
    .ok_or_else(|| "external CLI reply is busy".to_string())?;
    let lease = crate::chat::repository::repository(app)
        .with_existing_conversation(app, &conversation.id, || {
            state.external_live_sessions().reserve(&conversation.id)
        })
        .await?;
    let cancellation = lease.cancel_on_drop();
    let conversation_id = conversation.id.clone();
    let finalizes_reply = std::sync::atomic::AtomicBool::new(false);
    let run = Box::pin(run_external_cli_reply_owned(
        app,
        state,
        conversation,
        title_from_first_user,
        latest_user_message,
        image_paths,
        file_paths,
        active_skill_id,
        entry,
        working_directory,
        model_override,
        silent_terminal,
        run_generation,
        &run_id,
        &lease,
        &finalizes_reply,
    ));
    let run = super::session::live::PROCESS_CONVERSATION.scope(conversation_id.clone(), run);
    tokio::pin!(run);
    let result = tokio::select! {
        result = &mut run => result,
        _ = async {
            tokio::select! {
                _ = state.chat_runtime().wait_for_generation_inactive(&conversation_id, run_generation) => {},
                _ = lease.cancelled() => {},
            }
        } => {
            lease.cancel();
            state.chat_runtime().end_generation(&conversation_id, run_generation);
            if !finalizes_reply.load(std::sync::atomic::Ordering::Acquire) {
                return Err("cancelled".into());
            }
            run.await
        }
    };
    lease.complete();
    cancellation.disarm();
    result
}

#[allow(clippy::too_many_arguments)]
async fn run_external_cli_reply_owned(
    app: &AppHandle,
    state: &State<'_, AppState>,
    conversation: &mut Conversation,
    title_from_first_user: Option<&str>,
    latest_user_message: &str,
    image_paths: &[std::path::PathBuf],
    file_paths: &[std::path::PathBuf],
    active_skill_id: Option<&str>,
    entry: AgentRunEntry,
    working_directory: Option<&std::path::Path>,
    model_override: Option<&str>,
    silent_terminal: Option<&crate::chat::commands::SilentReplyTerminal<'_>>,
    run_generation: u64,
    run_id: &str,
    lease: &Arc<SessionLease>,
    finalizes_reply: &std::sync::atomic::AtomicBool,
) -> Result<ExternalCliTurnOutcome, String> {
    let reply_started_at = Instant::now();
    let settings = state.settings_read().clone();
    // A scheduled model choice belongs to the request, not to the saved CLI binding.
    let external_model = model_override
        .or(conversation.agent_runtime.external_model.as_deref())
        .map(str::to_owned);
    let agent_id = conversation
        .agent_runtime
        .external_agent_id
        .clone()
        .filter(|id| !id.trim().is_empty())
        .ok_or_else(|| "未选择外部 Agent".to_string())?;

    let def = get_agent_def(&agent_id).ok_or_else(|| format!("未知外部 Agent: {agent_id}"))?;
    let _resource = super::session::live::ResourceLease::pending(def.id)?;

    // CLI 要在这个目录里真的跑起来 ⇒ 必须确保存在（唯一需要建目录的路径之一）。
    let cwd = match working_directory {
        Some(path) => {
            crate::external_agents::workspace::validate_working_directory_override(
                app,
                &conversation.id,
                path,
            )?;
            std::fs::create_dir_all(path)
                .map_err(|err| format!("create automation workspace: {err}"))?;
            crate::utils::strip_windows_verbatim_prefix(path.to_path_buf())
        }
        None => ensure_effective_cwd(app, &conversation.id, conversation.project_id.as_deref())?,
    };
    // N2：回复路径不再跑完整检测（version/auth/模型探测可达 10-25s）。可用性/auth 的展示
    // 交给列表阶段；这里只解析二进制（唯一必需项），把第 2+ 轮的前置开销压到 <500ms。
    let launch_revision = crate::external_agents::overrides::launch_revision(def.id)
        .ok_or_else(|| "external CLI configuration is updating; retry".to_string())?;
    let probe_start = Instant::now();
    let resolved_bin = resolve_binary(def).await.ok_or_else(|| {
        format!(
            "{} 未安装或不可用，请确认 CLI 在 PATH 中，或已安装到 WSL。",
            def.name
        )
    })?;
    let workspace_only =
        match app.try_state::<crate::chat::orchestration_queue::OrchestrationQueue>() {
            Some(queue) => queue.delegated_workspace_only(app, conversation, &resolved_bin)?,
            None => false,
        };
    let launch_identity =
        crate::external_agents::overrides::LaunchIdentity::capture(def, &resolved_bin);
    if crate::external_agents::overrides::launch_revision(def.id) != Some(launch_revision) {
        return Err("external CLI configuration changed; retry".into());
    }
    // 计时日志仅 debug 构建输出（供 <500ms 验收测量），release 不刷 stderr。
    if cfg!(debug_assertions) {
        eprintln!(
            "[external-agent] {} 前置二进制解析耗时 {}ms",
            def.id,
            probe_start.elapsed().as_millis()
        );
    }

    let codex_goal = def.stream_format == StreamFormat::CodexAppServer
        && super::session::codex_app_server::is_codex_goal_command(latest_user_message);
    if codex_goal && (!image_paths.is_empty() || !file_paths.is_empty()) {
        return Err("请单独发送 Codex /goal 命令，附件可以另发。".into());
    }
    let slash_catalog = if codex_goal
        || (latest_user_message.trim().eq_ignore_ascii_case("/compact")
            && super::compact::requires_advertised_compact(def))
        || crate::chat::slash_commands::command_ranges(latest_user_message).is_empty()
    {
        Vec::new()
    } else {
        // Discovery only helps move a known inline command to the front. An
        // unavailable catalog must not prevent the live CLI from resolving input.
        slash::list_external_cli_slash_commands(state, &agent_id, Some(&conversation.id), &cwd)
            .await
            .map(|(_, commands, _)| commands)
            .unwrap_or_default()
    };
    let inline_prompt = if def.stream_format == StreamFormat::CodexAppServer {
        // A native objective is only created by a leading /goal.
        let inline_catalog: Vec<_> = slash_catalog
            .iter()
            .filter(|command| !command.name.eq_ignore_ascii_case("goal"))
            .cloned()
            .collect();
        slash::inline_command_prompt(latest_user_message, &inline_catalog)?
    } else {
        slash::inline_command_prompt(latest_user_message, &slash_catalog)?
    };
    let latest_user_message = inline_prompt.as_deref().unwrap_or(latest_user_message);
    let is_slash = codex_goal || is_cli_slash_input(latest_user_message);

    // Kivio-attached skills share the conversation catalog; native CLI command
    // discovery and native session history remain owned by the CLI.
    // Only observe `seen_skills_fingerprint` when `resource_catalog` is actually invoked,
    // otherwise a normal turn without `active_skill_id` would consume the change signal
    // before the next skill-activating turn can reload `SkillRegistry`.
    let resources = if !is_slash && active_skill_id.is_some_and(|id| !id.is_empty()) {
        let bot_skills_changed = crate::bots::check_and_refresh_bot_skills(app, conversation);
        Some(
            state
                .chat_runtime()
                .resource_catalog(
                    app,
                    &conversation.id,
                    &settings.chat_tools.skill_scan_paths,
                    Some(&cwd),
                    bot_skills_changed,
                )
                .await?,
        )
    } else {
        None
    };
    let skill_detail = active_skill_id
        .and_then(|id| resources.as_ref()?.skills.find(id))
        .map(crate::skills::read_skill_record)
        .transpose()?;

    let raw_l1_body = if is_slash || !settings.chat_memory.enabled {
        String::new()
    } else {
        l1_prompt_block(app).unwrap_or(None).unwrap_or_default()
    };
    let prepared_bot_prompts = if is_slash {
        None
    } else {
        crate::bots::prepare_bot_turn_prompts(
            app,
            conversation,
            Some(latest_user_message),
            (!raw_l1_body.is_empty()).then_some(raw_l1_body.as_str()),
        )
    };
    let memory_body = if prepared_bot_prompts.is_some() {
        String::new()
    } else {
        raw_l1_body
    };

    let set_system_prompt = if is_slash {
        None
    } else if let Some(bot_p) = prepared_bot_prompts.as_ref() {
        Some(bot_p.standing_instructions.clone())
    } else {
        live_set_system_prompt(app, conversation)
    };
    let mut daemon_instructions = build_external_daemon_instructions(
        if is_slash {
            ""
        } else {
            settings.chat.system_prompt.as_str()
        },
        set_system_prompt.as_deref(),
        if is_slash { "" } else { memory_body.as_str() },
        crate::external_agents::wsl::path_for_cli(&resolved_bin, &cwd)
            .to_string_lossy()
            .as_ref(),
        &conversation.additional_directories,
    );
    let kivio_mcp = matches!(
        def.stream_format,
        StreamFormat::ClaudeStreamJson
            | StreamFormat::CodexAppServer
            | StreamFormat::AcpJsonRpc
            | StreamFormat::AntigravityAcp
            | StreamFormat::PiRpc
            | StreamFormat::DshJsonRpc
    ) && !crate::external_agents::wsl::is_wsl_target(&resolved_bin)
        && app
            .try_state::<crate::chat::orchestration_queue::OrchestrationQueue>()
            .is_some();
    let schedule_mcp = kivio_mcp && settings.chat_tools.native_tools.scheduled_tasks;
    if !is_slash && kivio_mcp {
        daemon_instructions.push_str("\n\n");
        daemon_instructions.push_str(&crate::chat::orchestration::cli_runtime_instructions(
            app,
            conversation,
        ));
        if schedule_mcp {
            daemon_instructions.push_str("\n\n");
            daemon_instructions.push_str(crate::scheduled_tasks::tools::CLI_INSTRUCTIONS);
        }
        if let Some(bot_cli_instructions) = crate::bots::cli_bots_instructions(app, conversation) {
            daemon_instructions.push_str("\n\n");
            daemon_instructions.push_str(&bot_cli_instructions);
        }
    }

    // A1：部分 CLI（目前只有 claude）的系统指令走**启动 flag** 而不是 prompt 正文。
    //
    // 为什么改：塞进正文的那条消息会被 CLI 自己的上下文压缩摘要掉甚至丢弃，而
    // `skip_instructions`（内容没变就不重发）保证了**永远不会补发** ⇒ 长会话跑一阵子后
    // 用户配置的系统提示与 Memory 静默失效，没有任何可观测信号。
    // 启动 flag 每次进程启动都重新注入，与对话历史无关，压缩影响不到。
    // （2.1.267 起 CLI 默认把首轮系统提示录下来复用；指令变了的续接轮要额外关掉快照，
    // 见 `providers::claude::system_prompt_snapshot_off_args`。）
    let instructions_via_flag = instructions_via_launch_flag(def);
    let system_prompt_file = if instructions_via_flag && !is_slash {
        match write_system_prompt_file(&conversation.id, daemon_instructions.trim()) {
            Ok(path) => Some(path),
            Err(err) => {
                // 写不出文件不该让整轮失败：退回正文注入（旧行为）而不是没有系统提示。
                eprintln!("[external-agent] {err}，本轮退回正文注入");
                None
            }
        }
    } else {
        None
    };

    use crate::chat::types::ExternalHistoryMethod;
    let history_transition =
        prepare_history_transition(app, conversation, run_generation, is_slash).await?;
    let (returning, coverage) =
        super::session::handoff::take_for_turn(app, conversation, def, &cwd, is_slash)?;
    let rewind = history_transition
        .as_ref()
        .map(|history| match history.method {
            ExternalHistoryMethod::Replay | ExternalHistoryMethod::ProviderHandoff => {
                NativeRewind::Replay
            }
            ExternalHistoryMethod::NativeRewind => plan_native_rewind(
                app,
                def,
                &conversation.id,
                &visible_user_prompts(conversation),
            ),
        });
    if (rewind == Some(NativeRewind::Replay) && returning.is_none())
        || (is_slash
            && conversation
                .external_history
                .as_ref()
                .is_some_and(|h| h.method == ExternalHistoryMethod::ProviderHandoff))
    {
        crate::external_agents::session::forget_native_session(app, &conversation.id)?;
    }
    let mut history_attempt = None;

    let resume_ctx = resolve_agent_resume_context(
        app,
        &conversation.id,
        def.id,
        def.resumes_session_via_cli,
        &daemon_instructions,
        external_model.as_deref(),
    );
    let pi_realign = realigns_native_history(
        def.run.regenerate,
        entry,
        rewind == Some(NativeRewind::PiFork),
        is_slash,
    );

    let skill_dir = skill_detail
        .as_ref()
        .map(|record| record.base_dir.to_string_lossy().into_owned());
    let skill_body = skill_detail.as_ref().map(|d| d.body.clone());
    let skill_folder = skill_dir.as_deref().map(|dir| {
        format!(
            "{}-{}",
            skill_cwd_alias_segment(dir),
            stable_prompt_hash(&conversation.id)
        )
    });

    if !is_slash {
        if let (Some(dir), Some(folder)) = (skill_dir.as_deref(), skill_folder.as_deref()) {
            let cwd = cwd.clone();
            let source = PathBuf::from(dir);
            let folder = folder.to_owned();
            let revision = format!(
                "{}:{}",
                resources.as_ref().unwrap().staging_revision,
                stable_prompt_hash(skill_body.as_deref().unwrap_or_default())
            );
            let staged = tauri::async_runtime::spawn_blocking(move || {
                stage_active_skill(&cwd, &folder, &source, &revision)
            })
            .await
            .map_err(|e| e.to_string())?;
            if !staged.staged {
                return Err(format!(
                    "Stage active skill: {}",
                    staged.reason.unwrap_or_default()
                ));
            }
        }
    }

    let native_protocol_instructions = !is_slash
        && (def.stream_format == StreamFormat::CodexAppServer
            || agent_id == "grok"
            || (agent_id == "antigravity" && !resume_ctx.is_resuming));
    let omit_daemon_from_prompt = system_prompt_file.is_some() || native_protocol_instructions;
    let mentioned_cli_plugin_note = if !is_slash
        && def.stream_format != StreamFormat::CodexAppServer
        && latest_user_message.contains('@')
    {
        let cache_key = format!("composer-plugins:{agent_id}:{}", cwd.display());
        state
            .external_discovery()
            .get_cached_composer_plugins(
                &cache_key,
                super::composer_plugins::COMPOSER_PLUGINS_CACHE_TTL,
                super::composer_plugins::COMPOSER_PLUGINS_EMPTY_TTL,
            )
            .and_then(|catalog: Vec<super::composer_plugins::ComposerPluginItem>| {
                let names: Vec<String> =
                    super::composer_plugins::find_mentioned_plugin_items(latest_user_message, &catalog)
                        .into_iter()
                        .filter(|item| item.status == "connected")
                        .map(|item| format!("{} ({})", item.name, item.kind.to_uppercase()))
                        .collect();
                (!names.is_empty()).then(|| {
                    format!(
                        "[用户在本轮消息中显式指定使用以下已接入插件/MCP：{}，请优先调用其工具或能力完成任务]",
                        names.join("、")
                    )
                })
            })
    } else {
        None
    };
    let mut base_user_message: std::borrow::Cow<'_, str> = match prepared_bot_prompts
        .as_ref()
        .and_then(|p| p.dynamic_turn_context.as_deref())
    {
        Some(dyn_ctx) if !is_slash => std::borrow::Cow::Owned(format!(
            "<kivio_bot_live_work>\n{dyn_ctx}\n</kivio_bot_live_work>\n\n{}",
            latest_user_message.trim()
        )),
        _ if !is_slash && kivio_mcp => match crate::bots::ordinary_turn_mentioned_bots_context(
            app,
            conversation,
            latest_user_message,
        ) {
            Some(mentioned_ctx) => std::borrow::Cow::Owned(format!(
                "{mentioned_ctx}\n\n{}",
                latest_user_message.trim()
            )),
            None => std::borrow::Cow::Borrowed(latest_user_message),
        },
        _ => std::borrow::Cow::Borrowed(latest_user_message),
    };
    if let Some(plugin_note) = mentioned_cli_plugin_note {
        base_user_message =
            std::borrow::Cow::Owned(format!("{plugin_note}\n\n{}", base_user_message.trim()));
    }
    let effective_user_message_cow = base_user_message;
    let composed = if is_slash {
        compose_external_prompt_passthrough(latest_user_message)
    } else {
        compose_external_prompt(
            // 走启动 flag（claude / pi）或协议原生通道（codex developerInstructions、
            // grok _meta.rules、antigravity 首连 _meta.antigravity.systemPrompt.append）的轮次
            // 不再把会话级指令拼进用户消息正文；其余 CLI 走 `<kivio_instructions>` 正文包裹。
            if omit_daemon_from_prompt {
                ""
            } else {
                &daemon_instructions
            },
            skill_body.as_deref(),
            skill_dir.as_deref(),
            skill_folder.as_deref(),
            resume_ctx.skip_instructions,
            effective_user_message_cow.as_ref(),
        )
    };
    let prefix = history_before_request(&conversation.messages);
    let mut cross_agent_return_prompt = match (&returning, &history_transition) {
        (Some((_, seen)), Some(history)) => {
            let delta = super::prompt::resume_handoff(
                conversation,
                history.prefix(conversation)?,
                *seen,
                &composed.full_prompt,
            );
            Some(super::prompt::compose_provider_prompt(
                composed.clone(),
                &delta,
                effective_user_message_cow.as_ref(),
            ))
        }
        _ => None,
    };
    // A successful resume can still end at the last completed model response
    // when the trailing turn(s) failed, were interrupted, or went unanswered.
    // Carry the unsettled tail once on reconnect/resume (or pre-send errors),
    // but NOT into a surviving live session that already received that turn.
    let mut unsettled_return_prompt = match (&returning, &history_transition) {
        (None, None) if !is_slash => unsettled_tail_start(conversation, prefix).map(|start| {
            let delta =
                super::prompt::resume_handoff(conversation, prefix, start, &composed.full_prompt);
            super::prompt::compose_provider_prompt(
                composed.clone(),
                &delta,
                effective_user_message_cow.as_ref(),
            )
        }),
        _ => None,
    };
    let mut composed = composed;
    // A fresh native session that replaces a rewound one carries the remaining visible history
    // once. Codex tries a native revert first and only uses this prompt if that fails.
    let mut rewind_first_prompt = matches!(
        rewind,
        Some(NativeRewind::Replay | NativeRewind::CodexRevert)
    )
    .then(|| {
        crate::external_agents::prompt::compose_history_handoff(
            conversation,
            composed.clone(),
            latest_user_message,
        )
    })
    .transpose()?;
    if rewind == Some(NativeRewind::Replay) {
        if let Some(prompt) = rewind_first_prompt.take() {
            composed = prompt;
        }
    }
    // Pi's native `fork` excludes the selected user message. When regenerating (or sending after
    // a rewind to) the very first turn, that leaves a blank native session, so the resubmitted
    // prompt must carry the session instructions again unless `--append-system-prompt` already
    // supplies them at launch.
    let mut pi_regenerate_root_prompt = pi_realign.then(|| {
        if is_slash {
            compose_external_prompt_passthrough(latest_user_message)
        } else {
            compose_external_prompt(
                if system_prompt_file.is_some() {
                    ""
                } else {
                    &daemon_instructions
                },
                skill_body.as_deref(),
                skill_dir.as_deref(),
                skill_folder.as_deref(),
                false,
                latest_user_message,
            )
        }
    });

    // Skill commands are model requests and may carry files/images. Control commands
    // retain their existing passthrough behavior. 图片：支持原生图片块的协议按白名单
    // 加载为 base64 块，其余（不支持 / 超白名单 / 读失败）降级为路径文本；文件：一律路径说明块。
    // Catalog input types are authoritative; older catalogs retain native protocol support.
    let accepts_images = if def.image_input == CapabilitySupport::Native && !image_paths.is_empty()
    {
        let detection_cwd =
            crate::external_agents::workspace::resolve_detection_cwd(app, Some(&conversation.id))
                .unwrap_or_else(|_| cwd.clone());
        let key =
            crate::external_agents::slash::cache_key(&agent_id, &detection_cwd.to_string_lossy());
        let cached = state.external_discovery().get_cached_external_agent_models(
            &key,
            crate::external_agents::detection::EXTERNAL_AGENT_MODELS_CACHE_TTL,
            crate::external_agents::detection::EXTERNAL_AGENT_MODELS_FALLBACK_TTL,
        );
        let models = match cached {
            Some(cached) => cached.models,
            None => {
                crate::external_agents::detection::detect_agent_models(def, &detection_cwd)
                    .await
                    .models
            }
        };
        let selected = external_model.as_deref().unwrap_or("default");
        models
            .iter()
            .find(|model| model.id == selected)
            .and_then(|model| model.capabilities.as_ref())
            .is_none_or(|capabilities| capabilities.accepts_images())
    } else {
        def.image_input == CapabilitySupport::Native
    };
    let mut attachment_note = String::new();
    let include_attachments =
        accepts_prompt_attachments(def.stream_format, latest_user_message, &slash_catalog);
    let (image_blocks, degraded_image_paths): (
        Vec<crate::external_agents::attachments::ImageBlock>,
        Vec<std::path::PathBuf>,
    ) = if !include_attachments {
        (Vec::new(), Vec::new())
    } else if accepts_images {
        crate::external_agents::attachments::load_image_blocks(
            image_paths,
            def.image_mime_whitelist,
        )
    } else {
        (Vec::new(), image_paths.to_vec())
    };
    if include_attachments {
        let image_note = crate::external_agents::attachments::image_paths_note_for(
            Some(&resolved_bin),
            &degraded_image_paths,
        );
        let file_note = crate::external_agents::attachments::file_attachments_note_for(
            Some(&resolved_bin),
            file_paths,
        );
        attachment_note.push_str(&image_note);
        attachment_note.push_str(&file_note);
        composed.append_user_suffix(&image_note);
        composed.append_user_suffix(&file_note);
        for prompt in pi_regenerate_root_prompt
            .iter_mut()
            .chain(rewind_first_prompt.iter_mut())
            .chain(cross_agent_return_prompt.iter_mut())
            .chain(unsettled_return_prompt.iter_mut())
        {
            prompt.append_user_suffix(&image_note);
            prompt.append_user_suffix(&file_note);
        }
    }

    // All rich external protocols, including Pi RPC, use the live-session registry so one child
    // process serves multiple turns for the same Kivio conversation.
    let persistent = matches!(
        def.stream_format,
        StreamFormat::ClaudeStreamJson
            | StreamFormat::CodexAppServer
            | StreamFormat::AcpJsonRpc
            | StreamFormat::DshJsonRpc
            | StreamFormat::PiRpc
            | StreamFormat::AntigravityAcp
    );
    let mut extra_dirs = if workspace_only {
        Vec::new()
    } else {
        extra_allowed_dirs_for_agent(def, &settings.chat_tools.skill_scan_paths)
    };
    // 常驻会话在首轮即预授权本会话附件目录（`<conv_id>_attachments`），避免用户在中途上传首个
    // PDF/文件或降级图片时改变 `--add-dir` / `additionalDirectories` 导致杀掉常驻进程重连；
    // 受限 `workspace_only` 子对话仍仅在实际出现磁盘附件时按需放行。
    let needs_attachments_dir_this_turn =
        include_attachments && (!degraded_image_paths.is_empty() || !file_paths.is_empty());
    let has_prior_disk_attachments =
        conversation_has_disk_attachments(conversation, accepts_images, def.image_mime_whitelist);
    if (persistent && !workspace_only) || needs_attachments_dir_this_turn {
        if let Ok(dir) = crate::chat::storage::conversation_attachments_dir(app, &conversation.id) {
            push_unique_dir(&mut extra_dirs, dir.to_string_lossy().to_string());
        }
    } else if has_prior_disk_attachments {
        if let Some(dir) =
            crate::chat::storage::conversation_attachments_path(app, &conversation.id)
                .ok()
                .filter(|dir| dir.is_dir())
        {
            push_unique_dir(&mut extra_dirs, dir.to_string_lossy().to_string());
        }
    }
    if needs_attachments_dir_this_turn {
        for path in file_paths {
            if path.is_dir() {
                push_unique_dir(&mut extra_dirs, path.to_string_lossy().into_owned());
            }
        }
    }
    for message in &conversation.messages {
        for attachment in &message.attachments {
            if attachment.attachment_type == "folder" && Path::new(&attachment.path).is_dir() {
                push_unique_dir(&mut extra_dirs, attachment.path.clone());
            }
        }
    }
    for directory in &conversation.additional_directories {
        if !directory.path.trim().is_empty() {
            push_unique_dir(&mut extra_dirs, directory.path.clone());
        }
    }
    // Codex `workspace-write` 锁在 cwd：附件目录和 localImage 临时文件必须作为
    // `runtimeWorkspaceRoots` 下发。其它协议忽略这个字段。
    let extra_writable_roots = {
        let mut roots = extra_dirs.clone();
        if working_directory.is_some() {
            // A resumed Codex thread may still have the old conversation cwd
            // in its sandbox roots. Explicitly supply the automation workspace.
            roots.push(cwd.to_string_lossy().to_string());
        }
        if !image_blocks.is_empty() {
            roots.push(std::env::temp_dir().to_string_lossy().to_string());
        }
        roots
    };
    let extra_dirs = translate_cli_dirs(&resolved_bin, extra_dirs);
    let extra_writable_roots = translate_cli_dirs(&resolved_bin, extra_writable_roots);
    let additional_cli_dirs = translate_cli_dirs(
        &resolved_bin,
        conversation
            .additional_directories
            .iter()
            .map(|directory| directory.path.clone())
            .filter(|path| !path.trim().is_empty())
            .collect(),
    );
    let additional_dirs_key = match def.run.additional_dirs {
        AdditionalDirsStrategy::Effective => extra_dirs.join("\n"),
        AdditionalDirsStrategy::ConversationOnly => additional_cli_dirs.join("\n"),
    };
    let runtime_ctx = RuntimeContext {
        extra_allowed_dirs: extra_dirs,
        resume_session_id: resume_ctx.resume_session_id.clone(),
        new_session_id: resume_ctx.new_session_id.clone(),
        include_partial_messages: true,
    };

    // Discovery can initialize a profile. Take the reuse snapshot alongside argv resolution,
    // including Claude's native model aliases, before opening a process for this turn.
    let launch_identity = launch_identity.snapshot_for_argv(def, &resolved_bin)?;
    // Claude: external_model is catalog id (picker); wire value is settings-mapped runtime.
    // Resolve once at the boundary so launch argv and mid-session set_model share one id space.
    let wire_model = match def.run.model_selection {
        ModelSelectionStrategy::ClaudeWire => {
            crate::external_agents::session::claude_init::claude_wire_model(
                external_model.as_deref(),
            )
        }
        ModelSelectionStrategy::Direct => external_model
            .clone()
            .filter(|m| !m.is_empty() && m != "default"),
    };
    let requested_reasoning = conversation.agent_runtime.external_reasoning.as_deref();
    let wire_reasoning = if def.stream_format == StreamFormat::AntigravityAcp {
        super::providers::antigravity::effective_reasoning(
            wire_model.as_deref(),
            requested_reasoning,
        )
    } else {
        requested_reasoning
    };
    let build_options = RuntimeBuildOptions {
        model: wire_model.clone(),
        reasoning: wire_reasoning.map(str::to_owned),
        sandbox: conversation.agent_runtime.external_sandbox.clone(),
    };

    if let Some(max_bytes) = def.max_prompt_arg_bytes {
        if composed.full_prompt.len() > max_bytes {
            return Err(format!(
                "Prompt 过长（{} 字节），超过 {} 的上限（{} 字节）。请缩短消息或改用 stdin 模式的 Agent。",
                composed.full_prompt.len(),
                def.name,
                max_bytes
            ));
        }
    }

    let prompt_for_args = if def.prompt_via_stdin {
        None
    } else {
        Some(composed.full_prompt.as_str())
    };
    let mut args = (def.build_args)(&runtime_ctx, &build_options, prompt_for_args);
    if agent_id == "claude" {
        args.extend(
            crate::external_agents::providers::claude::thinking_display_args(
                conversation.agent_runtime.external_reasoning.as_deref(),
                crate::external_agents::spawn::cached_cli_version(&resolved_bin).as_deref(),
            ),
        );
    }
    // A1：系统指令以启动 flag 追加（claude `--append-system-prompt-file` / pi `--append-system-prompt`）。
    let args = match system_prompt_file.as_deref() {
        Some(path) => {
            let mut args = args;
            let cli_path = crate::external_agents::wsl::path_for_cli(&resolved_bin, path);
            if agent_id == "pi" {
                args.extend(
                    crate::external_agents::providers::pi::append_pi_system_prompt_file_args(
                        &cli_path,
                    ),
                );
            } else {
                args.extend(append_system_prompt_file_args(&cli_path));
                // 续接的会话录下的系统提示与当前指令不同：关掉快照，否则新文件不生效。按「创建时
                // 录的那份」判断而不是「上一轮」：快照只录首个请求，改过一次之后的每次重连都得关。
                if resume_ctx.is_resuming && resume_ctx.recorded_prompt_stale {
                    args.extend(
                        crate::external_agents::providers::claude::system_prompt_snapshot_off_args(
                            crate::external_agents::spawn::cached_cli_version(&resolved_bin)
                                .as_deref(),
                        ),
                    );
                }
            }
            args
        }
        None => args,
    };
    // Claude trims natively: resume a fork of the session that ends at the kept entry. The fork
    // leaves the original transcript intact; its id is persisted once the turn completes.
    let args = match &rewind {
        Some(NativeRewind::ClaudeResumeAt(entry_id)) => {
            crate::external_agents::providers::claude::claude_args_rewound_fork(
                &args,
                entry_id,
                &Uuid::new_v4().to_string(),
            )
        }
        _ => args,
    };

    let extra_env: std::collections::HashMap<String, String> = std::collections::HashMap::new();

    let pi_regenerate = pi_realign.then(|| PiRegenerateRequest {
        visible_users: conversation
            .messages
            .iter()
            .filter(|message| message.role == "user")
            .map(
                |message| crate::external_agents::session::pi_rpc::PiRegenerateUserMessage {
                    content: message.content.clone(),
                    timestamp: message.timestamp,
                },
            )
            .collect(),
        root_prompt: pi_regenerate_root_prompt
            .as_ref()
            .map(|prompt| prompt.full_prompt.clone())
            .unwrap_or_else(|| composed.full_prompt.clone()),
    });

    let assistant_message_id = format!("msg_{}", Uuid::new_v4());
    crate::chat::protocol::register_reply_run(
        app,
        conversation,
        run_id,
        &assistant_message_id,
        None,
    )?;
    let mut protocol_guard =
        crate::chat::protocol::RegisteredRunGuard::new(app, &run_id, conversation.revision);
    if lease.is_cancelled()
        || !state
            .chat_runtime()
            .is_generation_active(&conversation.id, run_generation)
    {
        return Err("cancelled".into());
    }
    if crate::external_agents::overrides::launch_revision(def.id) != Some(launch_revision) {
        return Err("external CLI configuration changed; retry".into());
    }
    launch_identity.owner().ensure_current(def, &resolved_bin)?;
    let turn_diff_baseline = (!is_slash)
        .then(|| {
            crate::chat::turn_diff::spawn_baseline(
                &conversation.id,
                Some(cwd.clone()),
                conversation.worktree.is_some(),
            )
        })
        .flatten();
    let mut spawned_opt = if persistent {
        None
    } else {
        Some(spawn_agent(def, &resolved_bin, &args, &cwd, &extra_env).await?)
    };
    let mut content = String::new();
    let mut reasoning = String::new();
    let mut raw_output = String::new();
    let mut tool_calls: Vec<ToolCallRecord> = Vec::new();
    let mut tool_map: HashMap<String, usize> = HashMap::new();
    let mut usage: Option<ModelUsage> = None;
    // 协议层自报的失败（claude `result.is_error` / codex `turn/completed failed` / pi
    // `stopReason:error` …）。读流本身常常**正常** Ok 返回，失败只体现在这条消息里，
    // 故单独记下来在出口与 `read_result` 一起判（见 `resolve_turn_error`）。
    let mut stream_error: Option<String> = None;
    let mut stream_outcome = "completed".to_string();
    // A7：CLI **自己**压缩上下文时产生的边界记录。不能在事件回调里直接改 `conversation`
    // （闭包已可变借走了一批局部变量，而 `conversation` 在读流之后还要用），
    // 所以先攒起来，读流结束后一次性落到 `context_state`。
    let mut cli_compactions: Vec<CompactionBoundaryRecord> = Vec::new();
    // 分隔线的时间线锚点 = 触发时刻的最后一条消息（与内置路径 `compaction.rs` 同语义）。
    // **必须是个能解析到的 id**：前端 `resolveCompactionBoundaries` 对空锚点直接 `continue`
    // ——此前这里发的是空串，于是 CLI 自压的分隔线一次都没渲染过。
    let compaction_anchor_id = conversation
        .messages
        .last()
        .map(|message| message.id.clone())
        .unwrap_or_else(|| assistant_message_id.clone());
    // 协议层完成标志：本轮是否读到了 CLI 明确的「本轮结束」帧（claude 的 `result`）。
    // 用于豁免出口的「非零退出码 = 失败」规则（spec 第 8b 条）——杀整棵进程树后
    // 拿到非零退出码的路径变多（Windows `TerminateProcess` 退出码恒为 1），
    // 不豁免会凭空造出失败气泡。
    let protocol_completed = false;
    let mut segment_order = 0u32;
    let mut segments: Vec<ChatMessageSegment> = Vec::new();
    let mut segment_tracker = StreamSegmentTracker::default();
    // Claude Task* 是补丁，不是 DSH 那种整表快照。流上按顺序累加，立刻发 TodoUpdated；
    // 落盘仍走 mutate 补丁，避免并发 spawn 用过期整表把后写的条目盖掉。
    let mut todo_state = conversation.agent_todo_state.clone();
    let conversation_id = conversation.id.clone();
    let run_entry = match entry {
        AgentRunEntry::Send => "send",
        AgentRunEntry::Regenerate => "regenerate",
    };
    let started_at = Instant::now();
    let mut context_state = conversation.context_state.clone();
    let context_model = external_model.clone().unwrap_or_default();

    crate::external_agents::context::reset_changed_external_meter(
        &mut context_state,
        &agent_id,
        &context_model,
    );
    let mut emit_event = |event: UnifiedAgentEvent, actor_id: Option<Uuid>| {
        if let Some(usage) = crate::external_agents::context::apply_external_context_event(
            &mut context_state,
            &agent_id,
            &context_model,
            &event,
        ) {
            crate::chat::protocol::emit_run_event(
                app,
                &run_id,
                crate::chat::protocol::ChatRunEvent::ContextUsageUpdated { usage },
            );
        }
        apply_unified_event(
            app,
            &run_id,
            &conversation_id,
            &compaction_anchor_id,
            &mut content,
            &mut reasoning,
            &mut raw_output,
            &mut tool_calls,
            &mut tool_map,
            &mut usage,
            &mut stream_error,
            &mut segments,
            &mut segment_order,
            &mut segment_tracker,
            &mut cli_compactions,
            &mut todo_state,
            actor_id
                .filter(|_| def.stream_format == StreamFormat::DshJsonRpc || agent_id == "grok"),
            event,
        );
    };

    let cancel_check = || {
        lease.is_cancelled()
            || !state
                .chat_runtime()
                .is_generation_active(&conversation_id, run_generation)
    };

    // 本轮接不接工具审批 / 问用户。claude 的判据取自即将启动的 argv 本身
    // （`--permission-prompt-tool stdio`），从 argv 读回来就不可能与 `build_args` 分叉。
    // 没有这条 flag 的 CLI（dsh 的 `session/ask`）靠 `ask_user::needs_host` 开通道，
    // 否则问用户会卡在 `NO_PROVIDER`。
    let approval_bot_id = conversation.bot_id.clone();
    let approval_host =
        (turn_needs_approval_host(&args, def) || use_chat_mcp_questions(def, &resolved_bin)).then(
            || ApprovalHost {
                app,
                state,
                conversation_id: &conversation_id,
                run_id: &run_id,
                generation: run_generation,
                agent_id: &agent_id,
                bot_id: approval_bot_id.as_deref(),
                auto_allow_tools: std::sync::atomic::AtomicBool::new(
                    should_auto_allow_external_tools(def, &args, build_options.sandbox.as_deref()),
                ),
                kivio_mcp_tools: std::sync::Arc::new(parking_lot::RwLock::new(HashSet::new())),
            },
        );

    // Drain stderr concurrently with the stdout read below: keeps a full stderr pipe from
    // blocking the child, and captures failure text a silent (non-JSON, empty-stdout) run would
    // otherwise lose. Persistent protocols manage their own process, so there's no child here.
    let stderr_task = spawned_opt
        .as_mut()
        .map(|spawned| drain_stderr(&mut spawned.child));

    finalizes_reply.store(true, std::sync::atomic::Ordering::Release);
    let turn_delivery = crate::external_agents::session::live::TurnDelivery::default();
    let mut last_control_id: Option<Uuid> = None;
    let read_result = finish_turn_after_cancel(
        async {
            if is_slash && def.id == "antigravity" {
                if let Some(delta) = super::antigravity_slash::local_reply(
                    &resolved_bin, &cwd, &runtime_ctx, &build_options, latest_user_message, &slash_catalog,
                ).await {
                    emit_event(UnifiedAgentEvent::TextDelta { delta }, None);
                    return Ok(());
                }
            }
            if persistent {
                // 本轮的启动配置指纹：变了就换进程（spec 第 8 条）。指令哈希在通过启动文件
                // （claude / pi）注入时参与判定；Codex 在常驻进程内通过 `thread/resume`
                // 更新 `developerInstructions`，不再因记忆或提示词微调杀掉 `app-server`。
                let launch_instructions_hash = (!is_slash && system_prompt_file.is_some())
                    .then(|| stable_prompt_hash(daemon_instructions.trim()));
                let session_instructions = ((!is_slash || codex_goal)
                    && (def.stream_format == StreamFormat::CodexAppServer
                        || matches!(agent_id.as_str(), "grok" | "antigravity")))
                    .then_some(daemon_instructions.trim());
                let mut launch_config = launch_config_for_turn(
                    def.id,
                    def.stream_format,
                    external_model.as_deref(),
                    wire_reasoning,
                    conversation.agent_runtime.external_sandbox.as_deref(),
                    conversation.agent_runtime.external_agent_preset.as_deref(),
                    launch_instructions_hash.as_deref(),
                    &additional_dirs_key,
                );
                launch_config.identity = Some(launch_identity.clone());
                // The MCP catalog is fixed when the resident CLI receives its credential.
                if schedule_mcp {
                    launch_config.flags.push_str("|kivio-schedule");
                }
                let recover_history_prompt = (!is_slash)
                .then_some(|recovery: &Conversation| {
                    let request = format!("{effective_user_message_cow}{attachment_note}");
                    let first_prompt = compose_external_prompt(
                        if omit_daemon_from_prompt { "" } else { &daemon_instructions },
                        skill_body.as_deref(),
                        skill_dir.as_deref(),
                        skill_folder.as_deref(),
                        false,
                        &request,
                    );
                    crate::external_agents::prompt::compose_history_handoff(
                        recovery,
                        first_prompt,
                        &request,
                    )
                    .map(|prompt| prompt.full_prompt)
                });
                let kimi_wire = def.usage_fallback == super::types::UsageFallbackStrategy::KimiWireLog;
                let wire_offsets = if kimi_wire {
                    super::kimi_usage::wire_offsets(cwd.clone()).await
                } else {
                    Default::default()
                };
                let mut wire_since = (kimi_wire && !is_slash).then(|| chrono::Utc::now().timestamp_millis());
                let base_reuse_prompt = persistent_turn_prompt(
                    def.stream_format,
                    &composed.full_prompt,
                    latest_user_message,
                    &attachment_note,
                );
                let live_reuse_prompt = cross_agent_return_prompt
                    .as_ref()
                    .map_or(base_reuse_prompt.as_ref(), |delta| delta.full_prompt.as_str());
                let resume_reuse_prompt = cross_agent_return_prompt
                    .as_ref()
                    .or(unsettled_return_prompt.as_ref())
                    .map_or(base_reuse_prompt.as_ref(), |delta| delta.full_prompt.as_str());
                let result = run_persistent_turn(
                    app,
                    &run_id,
                    state,
                    lease,
                    run_generation,
                    conversation,
                    def,
                    &resolved_bin,
                    &args,
                    &cwd,
                    // Claude: already resolved to runtime id above; other agents keep external_model.
                    wire_model.clone(),
                    build_options.reasoning.clone(),
                    conversation.agent_runtime.external_sandbox.clone(),
                    conversation.agent_runtime.external_agent_preset.clone(),
                    session_instructions,
                    &launch_config,
                    resume_ctx.is_resuming,
                    rewind_first_prompt
                        .as_ref()
                        .map_or(composed.full_prompt.as_str(), |prompt| {
                            prompt.full_prompt.as_str()
                        }),
                    live_reuse_prompt,
                    resume_reuse_prompt,
                    &image_blocks,
                    &extra_writable_roots,
                    &additional_cli_dirs,
                    pi_regenerate.as_ref(),
                    PersistentRewind {
                        expected_resume_id: returning.as_ref().map(|(id, _)| id.clone()),
                        // The live process still holds the removed turns in memory.
                        reconnect: matches!(
                            rewind,
                            Some(
                                NativeRewind::Replay
                                    | NativeRewind::ClaudeResumeAt(_)
                                    | NativeRewind::CodexRevert
                            )
                        ),
                        codex_visible_users: (rewind == Some(NativeRewind::CodexRevert))
                            .then(|| visible_user_prompts(conversation)),
                    },
                    history_transition.as_ref().map(|history| history.id.clone()),
                    recover_history_prompt,
                    &mut history_attempt,
                    &turn_delivery,
                    &mut last_control_id,
                    &mut |event, actor| {
                        if matches!(&event, UnifiedAgentEvent::Usage { usage } if usage.context_tokens.is_some())
                            || matches!(&event, UnifiedAgentEvent::CliCompacted { .. })
                        {
                            wire_since = None;
                        }
                        emit_event(event, actor);
                    },
                    &cancel_check,
                    approval_host.as_ref(),
                )
                .await;
                if kimi_wire && result.is_ok() && !cancel_check() {
                    match super::kimi_usage::completed_turn(
                        app.clone(), conversation_id.clone(), cwd.clone(), wire_offsets, wire_since,
                    ).await {
                        Ok(Some(event)) if !cancel_check() => emit_event(event, None),
                        Err(error) if !cancel_check() => return Err(error),
                        _ => {}
                    }
                }
                result
            } else {
                // Defensive fallback for any future protocol intentionally left outside the live registry.
                debug_assert_eq!(def.stream_format, StreamFormat::PiRpc);
                let spawned = spawned_opt
                    .as_mut()
                    .expect("non-persistent path spawns a child");
                let model = external_model.as_deref();
                turn_delivery.mark_possibly_sent();
                crate::external_agents::session::pi_rpc::run_pi_rpc_session(
                    &mut spawned.child,
                    &composed.full_prompt,
                    model,
                    |event| emit_event(event, None),
                    cancel_check,
                )
                .await
            }
        },
        async {
            tokio::select! {
                _ = state.chat_runtime().wait_for_generation_inactive(&conversation_id, run_generation) => {},
                _ = lease.cancelled() => {},
            }
        },
    )
    .await;
    let run_duration_ms = reply_started_at.elapsed().as_millis() as u64;
    if read_result.as_ref().err().map(String::as_str)
        == Some(crate::external_agents::session::live::CANCELLED_SESSION_LOST)
    {
        state.external_live_sessions().remove(&conversation_id);
    }

    // Non-persistent path waits on (and drops/kills) the per-turn child. Persistent sessions
    // keep their process alive in the registry, so there is nothing to wait on here.
    let exit_code: Option<i32> = match spawned_opt {
        Some(mut spawned) => {
            // A6: on a read error the child may still be running (e.g. an I/O error that didn't
            // kill it) — kill first so `wait()` can't block on a live process. 杀**整棵树**
            // 而不只是直接子进程：CLI 会按用户配置拉起自己的 MCP 服务器作为子进程。
            if read_result.is_err() {
                kill_agent_process_tree(&mut spawned.child);
            }
            let status = spawned.child.wait().await.map_err(|e| e.to_string())?;
            status.code()
        }
        None => None,
    };
    let stderr_output = match stderr_task {
        Some(task) => super::spawn::redact_stderr_secrets(&task.await.unwrap_or_default()),
        None => String::new(),
    };
    // 出口诊断（仅 debug 构建）：定位「生成异常结束」这类 outcome 误判时的第一手数据。
    if cfg!(debug_assertions) {
        eprintln!(
            "[external-agent] {} turn done: read_result={:?} exit_code={:?} stderr_len={} stderr_tail={:?}",
            def.id,
            read_result.as_ref().err(),
            exit_code,
            stderr_output.len(),
            tail_chars(stderr_output.trim(), 200),
        );
    }
    // R2: a read error (non-cancel) becomes a classified, actionable bubble — the raw error goes
    // into a collapsible `<details>` rather than being shown verbatim as the bubble body.
    let turn_error = resolve_turn_error(read_result.as_ref().err(), stream_error.as_ref());
    let mut error_rendered = false;
    let mut failure_message = None;
    if let Some(err) = turn_error {
        if is_cancellation(err) {
            stream_outcome = "cancelled".to_string();
        } else {
            stream_outcome = "error".to_string();
            let classified = crate::external_agents::errors::classify_with_delivery(
                err,
                exit_code,
                &stderr_output,
                &agent_id,
                turn_delivery.possibly_sent(),
            );
            let bubble = classified.render_bubble();
            failure_message = Some(classified.user_message);
            append_final_text(
                &mut content,
                &mut segments,
                &mut segment_order,
                tool_calls.len(),
                &bubble,
            );
            error_rendered = true;
        }
    } else if nonzero_exit_is_a_failure(exit_code, protocol_completed) {
        if content.trim().is_empty() {
            stream_outcome = "error".to_string();
        }
    }

    // Fill empty content from the richest available fallback: captured raw stdout lines first,
    // then stderr (as an explicit failure), then the slash / no-output placeholders.
    if !error_rendered && content.trim().is_empty() {
        let fallback = if !raw_output.trim().is_empty() {
            raw_output.trim().to_string()
        } else if !stderr_output.trim().is_empty() {
            stream_outcome = "error".to_string();
            format!(
                "{} 执行失败：\n\n{}",
                def.name,
                truncate_for_preview(stderr_output.trim(), 4000)
            )
        } else if stream_outcome == "completed" {
            if is_slash && tool_calls.is_empty() {
                let error = if def.id == "opencode"
                    && reasoning.trim().is_empty()
                    && cli_compactions.is_empty()
                {
                    let commands = state.external_live_sessions().slash_commands(
                        &conversation_id,
                        def.id,
                        &cwd.to_string_lossy(),
                        launch_revision,
                    );
                    super::providers::opencode::silent_command_error(
                        latest_user_message,
                        commands.as_deref(),
                    )
                } else {
                    None
                };
                if let Some(message) = error {
                    stream_outcome = "error".to_string();
                    failure_message = Some(message.clone());
                    message
                } else {
                    format!("{} 命令已执行", def.name)
                }
            } else if is_slash {
                String::new()
            } else {
                stream_outcome = "error".to_string();
                format!(
                    "{} 未产生输出（exit={:?}，耗时 {}ms）",
                    def.name,
                    exit_code,
                    started_at.elapsed().as_millis()
                )
            }
        } else {
            String::new()
        };
        append_final_text(
            &mut content,
            &mut segments,
            &mut segment_order,
            tool_calls.len(),
            &fallback,
        );
    }

    // A nonzero exit with stderr is a failure even if the CLI also produced some stdout — append
    // the stderr (unless it's already the content) so the error is visible, not swallowed. Skipped
    // when a classified error bubble already folded the stderr into its `<details>`, and when the
    // protocol already said this turn completed (spec 8b).
    if !error_rendered
        && nonzero_exit_is_a_failure(exit_code, protocol_completed)
        && !stderr_output.trim().is_empty()
    {
        stream_outcome = "error".to_string();
        if !content.contains(stderr_output.trim()) {
            let tail = format!(
                "{} stderr：\n\n{}",
                def.name,
                truncate_for_preview(stderr_output.trim(), 4000)
            );
            append_final_text(
                &mut content,
                &mut segments,
                &mut segment_order,
                tool_calls.len(),
                &tail,
            );
        }
    }

    let rewind_settled = rewind.is_some() && stream_outcome == "completed";
    // A Claude rewind resumed into a fork with a new id; keep resuming that fork from now on.
    let claude_forked = rewind_settled && matches!(rewind, Some(NativeRewind::ClaudeResumeAt(_)));
    let use_live_native_id = matches!(
        def.stream_format,
        StreamFormat::PiRpc | StreamFormat::AntigravityAcp
    ) || claude_forked;
    let delivered_session = stream_outcome == "completed"
        || (stream_outcome == "cancelled" && turn_delivery.possibly_sent());
    if delivered_session {
        if let Some(instance_id) = last_control_id {
            clear_live_session_unsettled_delivered(instance_id);
        }
    } else if turn_delivery.possibly_sent() {
        if !resume_ctx.is_resuming {
            // Turn 1 errored after sending without committing `delivered_session`.
            // Evict the unpersisted dirty live handle so Turn 2 rebuilds a clean fresh
            // session with handoff rather than duplicating `u1` + `daemon_instructions`.
            state.external_live_sessions().remove(&conversation_id);
            crate::external_agents::session::clear_live_handle(app, &conversation_id);
            if let Some(instance_id) = last_control_id {
                forget_live_session_tracking(instance_id);
            }
        } else if let Some(instance_id) = last_control_id {
            // An already-persisted live session received this turn before erroring and may
            // still be alive in `LIVE_SESSIONS`: prevent the next turn from re-injecting
            // `unsettled_tail_start` into that surviving live process.
            mark_live_session_unsettled_delivered(instance_id);
        }
    }
    if delivered_session
        && state
            .chat_runtime()
            .is_generation_active(&conversation_id, run_generation)
    {
        crate::chat::repository::repository(app)
            .with_existing_conversation_storage(app, &conversation_id, move |app, id| {
                let actual_native_session_id = use_live_native_id
                    .then(|| crate::external_agents::session::load_live_handle(app, id))
                    .flatten()
                    .map(|handle| handle.native_id);
                app.state::<AppState>()
                    .chat_runtime()
                    .while_generation_active(id, run_generation, || {
                        persist_delivered_session(
                            app,
                            id,
                            def.id,
                            &resume_ctx,
                            actual_native_session_id.as_deref(),
                            // Skill content is per-turn; only session constants belong in this hash.
                            &daemon_instructions,
                            is_slash,
                        )
                    })
                    .unwrap_or(Ok(()))
            })
            .await?;
    }

    conversation.context_state = context_state;

    // A7：把 CLI 自压的边界落到会话上。此前只发了实时压缩更新、从不落盘，
    // 于是「已压缩 N 次」永远不涨、刷新或重开会话后分隔线消失（那条注释说要记一次压缩，
    // 但代码并没有做）。写在 `push_assistant_message` **之前**：它会用
    // `compute_context_state` 整体重算 `context_state`，而外部路径的重算会把
    // `compression_count` / `compaction_boundaries` / `last_compressed_at` 原样带过去。
    for boundary in &cli_compactions {
        conversation.context_state.compression_count = conversation
            .context_state
            .compression_count
            .saturating_add(1);
        conversation.context_state.last_compressed_at = Some(boundary.created_at);
        conversation
            .context_state
            .compaction_boundaries
            .push(boundary.clone());
    }

    let terminal_content = crate::chat::protocol::terminal_content(&content).to_owned();
    let terminal_outcome = stream_outcome.clone();
    // An ACP process can disconnect after the user answers and before its tool result.
    for record in tool_calls.iter_mut().filter(|record| {
        matches!(
            record.status,
            ToolCallStatus::Running | ToolCallStatus::Pending
        )
    }) {
        if let Some(answer) = state
            .chat_interactions()
            .take_answered_ask_user(&run_id, &record.id)
        {
            record.structured_content = Some(answer);
        }
    }
    merge_cli_messages(
        &mut tool_calls,
        state.chat_protocol().take_cli_messages(&run_id),
    );
    let turn_diff = crate::chat::turn_diff::finish_turn_diff(
        app,
        &conversation.id,
        turn_diff_baseline,
        &tool_calls,
    )
    .await;
    push_assistant_message(
        app,
        state,
        &settings,
        conversation,
        assistant_message_id,
        content,
        if reasoning.is_empty() {
            None
        } else {
            Some(reasoning)
        },
        state.chat_protocol().take_cli_artifacts(&run_id),
        tool_calls,
        vec![],
        segments,
        active_skill_id,
        title_from_first_user,
        Some(run_entry),
        Some(&stream_outcome),
        run_duration_ms,
        usage,
        None,
        None,
        // 外部 CLI 走自己的协议，没有 agent 循环的降级兜底。
        None,
        history_attempt.as_ref(),
        None,
        turn_diff,
    )
    .await?;

    if terminal_outcome == "completed"
        && !is_slash
        && (entry == AgentRunEntry::Send || history_transition.is_some())
    {
        if let Err(error) =
            super::session::handoff::remember_answer(app, conversation, def, coverage)
        {
            eprintln!("Could not checkpoint native handoff: {error}");
        }
    }
    if !silent_terminal.is_some_and(|terminal| {
        terminal.defer(
            &mut protocol_guard,
            run_id,
            &terminal_outcome,
            &terminal_content,
            conversation.revision,
        )
    }) {
        crate::chat::protocol::finish_run(
            app,
            &run_id,
            &terminal_outcome,
            &terminal_content,
            conversation.revision,
        );
    }

    Ok(match terminal_outcome.as_str() {
        "completed" => ExternalCliTurnOutcome::Completed,
        "cancelled" => ExternalCliTurnOutcome::Cancelled,
        _ => ExternalCliTurnOutcome::Failed(
            failure_message.unwrap_or_else(|| format!("{} 执行失败", def.name)),
        ),
    })
}

#[derive(Default)]
struct StreamSegmentTracker {
    attempt_start: Option<usize>,
    active_text_idx: Option<usize>,
    active_reasoning_idx: Option<usize>,
    native_text_items: HashMap<String, usize>,
}

impl StreamSegmentTracker {
    fn start_attempt(&mut self, segments: &[ChatMessageSegment]) {
        self.attempt_start = Some(segments.len());
        self.reset_text();
        self.reset_reasoning();
    }
    fn discard_attempt(&mut self, segments: &mut Vec<ChatMessageSegment>) -> Vec<String> {
        let Some(start) = self.attempt_start.take() else {
            return Vec::new();
        };
        let ids = segments
            .iter()
            .skip(start)
            .filter(|segment| {
                matches!(
                    segment.kind,
                    ChatMessageSegmentKind::Text | ChatMessageSegmentKind::Reasoning
                )
            })
            .map(|segment| segment.id.clone())
            .collect::<Vec<_>>();
        segments.retain(|segment| !ids.contains(&segment.id));
        self.reset_text();
        self.reset_reasoning();
        self.native_text_items.clear();
        ids
    }
    fn append_text_item(
        &mut self,
        id: &str,
        delta: &str,
        segments: &mut Vec<ChatMessageSegment>,
        segment_order: &mut u32,
        tool_calls_len: usize,
    ) -> usize {
        if let Some(index) = self.native_text_items.get(id).copied() {
            segments[index].text.get_or_insert_default().push_str(delta);
            return index;
        }
        self.reset_text();
        let segment = self.append(
            ChatMessageSegmentKind::Text,
            segments,
            segment_order,
            tool_calls_len,
            delta,
        );
        self.native_text_items.insert(id.to_string(), segment);
        self.reset_text();
        segment
    }

    /// None delta means a genuine revision; a prefix completion stays on the fast delta path.
    fn complete_text_item(
        &mut self,
        id: &str,
        text: &str,
        segments: &mut Vec<ChatMessageSegment>,
        segment_order: &mut u32,
        tool_calls_len: usize,
        phase: Option<ChatMessageSegmentPhase>,
    ) -> Option<(usize, Option<String>)> {
        if let Some(index) = self.native_text_items.get(id).copied() {
            let phase_changed = phase
                .as_ref()
                .is_some_and(|phase| &segments[index].phase != phase);
            if let Some(phase) = phase {
                segments[index].phase = phase;
            }
            let previous = segments[index].text.as_deref().unwrap_or_default();
            if previous == text {
                return phase_changed.then(|| (index, Some(String::new())));
            }
            if let Some(suffix) = text.strip_prefix(previous) {
                let delta = suffix.to_string();
                let tail = !segments[index + 1..]
                    .iter()
                    .any(|segment| segment.kind == ChatMessageSegmentKind::Text);
                let segment =
                    self.append_text_item(id, &delta, segments, segment_order, tool_calls_len);
                return Some((segment, tail.then_some(delta)));
            }
            segments[index].text = Some(text.to_string());
            return Some((index, None));
        }
        if text.is_empty() {
            return None;
        }
        let segment = self.append_text_item(id, text, segments, segment_order, tool_calls_len);
        if let Some(phase) = phase {
            segments[segment].phase = phase;
        }
        Some((segment, Some(text.to_string())))
    }

    fn reset_text(&mut self) {
        self.active_text_idx = None;
    }

    fn reset_reasoning(&mut self) {
        self.active_reasoning_idx = None;
    }

    fn append(
        &mut self,
        kind: ChatMessageSegmentKind,
        segments: &mut Vec<ChatMessageSegment>,
        segment_order: &mut u32,
        tool_calls_len: usize,
        delta: &str,
    ) -> usize {
        let phase = segment_phase_for_tool_count(&kind, tool_calls_len);
        let active = match kind {
            ChatMessageSegmentKind::Reasoning => &mut self.active_reasoning_idx,
            _ => &mut self.active_text_idx,
        };
        if let Some(idx) = *active {
            if let Some(segment) = segments.get_mut(idx) {
                if segment.kind == kind && segment.phase == phase {
                    segment.text.get_or_insert_default().push_str(delta);
                    return idx;
                }
            }
        }

        *segment_order += 1;
        let index = segments.len();
        segments.push(ChatMessageSegment {
            id: format!("seg_{}", Uuid::new_v4()),
            kind,
            phase,
            order: *segment_order,
            step_number: None,
            round: if tool_calls_len == 0 { None } else { Some(1) },
            text: Some(delta.to_string()),
            tool_call_id: None,
        });
        *active = Some(index);
        index
    }
}

fn cli_stream_delta(segment: &ChatMessageSegment, delta: String) -> ChatRunEvent {
    let payload = Some(ChatSegmentPayload::for_delta(segment));
    if segment.kind == ChatMessageSegmentKind::Reasoning {
        ChatRunEvent::ReasoningDelta {
            delta,
            segment: payload,
        }
    } else {
        ChatRunEvent::TextDelta {
            delta,
            segment: payload,
        }
    }
}

/// How this CLI's native history is brought back to the visible history after a rewind.
#[derive(Debug, Clone, PartialEq, Eq)]
enum NativeRewind {
    /// Pi forks its own session tree (the regenerate path).
    PiFork,
    /// The native history already matches the visible history.
    Aligned,
    /// Claude resumes a fork of its session that ends at this transcript entry.
    ClaudeResumeAt(String),
    /// Codex reverts the resumed thread; a fresh thread carrying the history is the fallback.
    CodexRevert,
    /// Start a fresh native session that carries the remaining visible history once.
    Replay,
}

fn plan_native_rewind(
    app: &AppHandle,
    def: &RuntimeAgentDef,
    conversation_id: &str,
    visible_users: &[String],
) -> NativeRewind {
    let stored = crate::external_agents::session::load_session(app, conversation_id)
        .filter(|stored| stored.agent_id == def.id);
    match def.rewind {
        RewindStrategy::PiFork if stored.is_some() => NativeRewind::PiFork,
        RewindStrategy::CodexRevert => NativeRewind::CodexRevert,
        RewindStrategy::ClaudeTranscript => stored
            .and_then(|stored| {
                crate::external_agents::import::claude_transcript_prompts(&stored.session_id)
            })
            .map_or(NativeRewind::Replay, |prompts| {
                claude_rewind_from_prompts(&prompts, visible_users)
            }),
        RewindStrategy::PiFork | RewindStrategy::Replay => NativeRewind::Replay,
    }
}

/// Rewinding the first prompt keeps nothing, so a fresh session is the exact equivalent. An
/// unreadable or compacted transcript cannot be trimmed safely and falls back to replay.
fn claude_rewind_from_prompts(
    prompts: &[crate::external_agents::import::ClaudeTranscriptPrompt],
    visible_users: &[String],
) -> NativeRewind {
    use crate::external_agents::session::{native_rewind_point, NativeRewindPoint};
    let native: Vec<String> = prompts.iter().map(|prompt| prompt.text.clone()).collect();
    match native_rewind_point(&native, visible_users) {
        NativeRewindPoint::Aligned => NativeRewind::Aligned,
        NativeRewindPoint::DropFrom(index) => prompts[index]
            .parent_uuid
            .clone()
            .map_or(NativeRewind::Replay, NativeRewind::ClaudeResumeAt),
        NativeRewindPoint::Unmatched => NativeRewind::Replay,
    }
}

/// Kivio's user prompts, oldest first, ending with the one being sent.
fn visible_user_prompts(conversation: &Conversation) -> Vec<String> {
    conversation
        .messages
        .iter()
        .filter(|message| message.role == "user")
        .map(|message| message.content.clone())
        .collect()
}

pub(crate) async fn prepare_history_transition(
    app: &AppHandle,
    conversation: &mut Conversation,
    run_generation: u64,
    is_slash: bool,
) -> Result<Option<crate::chat::types::ExternalHistoryTransition>, String> {
    use crate::chat::types::ExternalHistoryDelivery;
    if crate::external_agents::session::has_legacy_rewind(app, &conversation.id)
        && crate::chat::repository::repository(app)
            .get(app, &conversation.id)
            .await
            .map_err(crate::chat::repository::repository_error)?
            .external_history
            .is_some()
    {
        crate::external_agents::session::clear_history_rewound(app, &conversation.id);
    }
    if !is_slash
        && (conversation
            .external_history
            .as_ref()
            .is_some_and(|history| {
                history.prefix(conversation).is_err()
                    || matches!(
                        history.delivery,
                        ExternalHistoryDelivery::MayHaveSent { .. }
                    )
            })
            || (conversation.external_history.is_none()
                && crate::external_agents::session::has_legacy_rewind(app, &conversation.id)))
    {
        *conversation = persist_visible_history_transition(
            app,
            conversation,
            run_generation,
            crate::chat::types::ExternalHistoryMethod::Replay,
        )
        .await?;
        crate::external_agents::session::clear_history_rewound(app, &conversation.id);
    }
    Ok((!is_slash)
        .then(|| conversation.external_history.clone())
        .flatten())
}

async fn persist_visible_history_transition(
    app: &AppHandle,
    conversation: &Conversation,
    run_generation: u64,
    method: crate::chat::types::ExternalHistoryMethod,
) -> Result<Conversation, String> {
    use crate::chat::types::ExternalHistoryTransition;
    crate::chat::repository::repository(app)
        .mutate_expected(
            app,
            &conversation.id,
            Some(conversation.revision),
            |latest| {
                if !app
                    .state::<AppState>()
                    .chat_runtime()
                    .is_generation_active(&conversation.id, run_generation)
                    || latest.external_history != conversation.external_history
                {
                    return Err("External history transition changed".into());
                }
                let mut history = ExternalHistoryTransition::new(latest, method);
                history.through_message_id = history_before_request(&latest.messages)
                    .last()
                    .map(|message| message.id.clone());
                latest.external_history = Some(history);
                Ok(())
            },
        )
        .await
        .map_err(crate::chat::repository::repository_error)
}

async fn replacement_history_prompt(
    app: &AppHandle,
    conversation: &Conversation,
    generation: u64,
    transition: &mut Option<String>,
    compose: &impl Fn(&Conversation) -> Result<String, String>,
) -> Result<String, String> {
    let latest;
    if let Some(id) = transition.as_deref() {
        if conversation
            .external_history
            .as_ref()
            .is_some_and(|history| history.id == id)
        {
            return compose(conversation);
        }
        latest = crate::chat::repository::repository(app)
            .get(app, &conversation.id)
            .await
            .map_err(crate::chat::repository::repository_error)?;
        if !latest
            .external_history
            .as_ref()
            .is_some_and(|history| history.id == id)
        {
            return Err("External history transition changed".into());
        }
    } else {
        latest = persist_visible_history_transition(
            app,
            conversation,
            generation,
            crate::chat::types::ExternalHistoryMethod::ProviderHandoff,
        )
        .await?;
        *transition = latest
            .external_history
            .as_ref()
            .map(|history| history.id.clone());
    }
    compose(&latest)
}

fn unsettled_tail_start(
    conversation: &Conversation,
    prefix: &[crate::chat::types::ChatMessage],
) -> Option<usize> {
    let clear = conversation.context_clear_start_index().min(prefix.len());
    let is_timeline = |message: &crate::chat::types::ChatMessage| {
        matches!(message.role.as_str(), "user" | "assistant")
            && crate::chat::agent_handoff::timeline_message(message)
            && !crate::chat::commands::context::group_answer_excluded_from_context(
                conversation,
                message,
            )
    };
    let is_unsettled_assistant = |message: &crate::chat::types::ChatMessage| {
        message.role == "assistant"
            && matches!(
                message.stream_outcome.as_deref(),
                Some("interrupted" | "error")
            )
    };
    let last_idx = (clear..prefix.len())
        .rev()
        .find(|&idx| is_timeline(&prefix[idx]))?;
    let last = &prefix[last_idx];
    if last.role != "user" && !is_unsettled_assistant(last) {
        return None;
    }
    let start = (clear..last_idx)
        .rev()
        .find(|&idx| {
            let message = &prefix[idx];
            is_timeline(message) && message.role == "assistant" && !is_unsettled_assistant(message)
        })
        .map_or(clear, |idx| idx + 1);
    let has_substance = prefix[start..].iter().any(|message| {
        is_timeline(message)
            && ((message.role == "user" && !is_cli_slash_input(&message.content))
                || (message.role == "assistant"
                    && message.stream_outcome.as_deref() == Some("interrupted")))
    });
    has_substance.then_some(start)
}

/// The visible history before the request being sent (everything before the last user message).
fn history_before_request(
    messages: &[crate::chat::types::ChatMessage],
) -> &[crate::chat::types::ChatMessage] {
    let end = messages
        .iter()
        .rposition(|message| message.role == "user")
        .unwrap_or(messages.len());
    &messages[..end]
}

/// Rewind work that must happen while the persistent connection is established.
struct PersistentRewind {
    expected_resume_id: Option<String>,
    /// Replace the live process: it still holds the removed turns in memory.
    reconnect: bool,
    /// Codex: revert the resumed thread to these visible prompts before the turn.
    codex_visible_users: Option<Vec<String>>,
}

/// Pi moves its native session back to the visible Kivio history before regenerating, and before
/// the first send after a rewind: rewinding only truncates Kivio's copy, while Pi resumes its own
/// full transcript. Slash turns are not user messages and keep the rewind pending for the next
/// ordinary send.
fn realigns_native_history(
    strategy: RegenerateStrategy,
    entry: AgentRunEntry,
    pi_fork_rewind: bool,
    is_slash: bool,
) -> bool {
    matches!(strategy, RegenerateStrategy::PiRpc)
        && match entry {
            AgentRunEntry::Regenerate => true,
            AgentRunEntry::Send => pi_fork_rewind && !is_slash,
        }
}

/// Error prefix: Codex resumed the thread but could not revert it to the rewound history.
const CODEX_REWIND_UNAVAILABLE: &str = "codex rewind unavailable: ";

struct PiRegenerateRequest {
    visible_users: Vec<crate::external_agents::session::pi_rpc::PiRegenerateUserMessage>,
    root_prompt: String,
}

/// Phase 2: run one turn against a persistent live session, reusing the conversation's existing
/// session, resuming a persisted one after a restart, or connecting fresh. The CLI process is kept
/// alive in the registry between turns, so a reused/resumed session sends only the latest user
/// message (the server holds prior context), while a fresh session gets the full composed prompt.
#[allow(clippy::too_many_arguments)]
async fn run_persistent_turn<E, C>(
    app: &AppHandle,
    run_id: &str,
    state: &State<'_, AppState>,
    lease: &Arc<SessionLease>,
    run_generation: u64,
    conversation: &Conversation,
    def: &RuntimeAgentDef,
    resolved_bin: &std::path::Path,
    args: &[String],
    cwd: &std::path::Path,
    model: Option<String>,
    reasoning: Option<String>,
    sandbox: Option<String>,
    preset: Option<String>,
    session_instructions: Option<&str>,
    launch_config: &LaunchConfig,
    argv_resumes: bool,
    first_prompt: &str,
    live_reuse_prompt: &str,
    resume_reuse_prompt: &str,
    images: &[crate::external_agents::attachments::ImageBlock],
    extra_writable_roots: &[String],
    additional_directories: &[String],
    pi_regenerate: Option<&PiRegenerateRequest>,
    rewind: PersistentRewind,
    mut history_transition: Option<String>,
    recover_history_prompt: Option<impl Fn(&Conversation) -> Result<String, String>>,
    history_attempt: &mut Option<crate::external_agents::session::HistoryAttempt>,
    turn_delivery: &crate::external_agents::session::live::TurnDelivery,
    last_control_id: &mut Option<Uuid>,
    emit: &mut E,
    cancel: &C,
    // 本轮的工具审批出口。`None` = 不接（协议不支持 / 用户没选会询问的权限档位）——
    // 会话侧仍对 `can_use_tool` 回 error 兜底，绝不沉默。
    approvals: Option<&ApprovalHost<'_>>,
) -> Result<(), String>
where
    E: FnMut(UnifiedAgentEvent, Option<Uuid>),
    C: Fn() -> bool,
{
    use crate::external_agents::providers::antigravity::MISSING_RESUME_TARGET;
    use crate::external_agents::session::acp::UNSUPPORTED_ACP_RESUME;
    use crate::external_agents::session::live::LiveSession;
    use crate::external_agents::session::{load_live_handle, LiveSessionHandle};

    let conversation_id = conversation.id.as_str();
    let agent_id = def.id;
    let protocol = def.stream_format;
    let cwd_str = cwd.to_string_lossy().to_string();
    let protocol_tag = persistent_protocol_tag(protocol);

    // 本轮实际使用的启动参数。resume 失效时会被改写成「开新会话」（见
    // `drop_resume_for_fresh_session`），所以不能直接用调用方那份不可变的 `args`。
    let mut turn_args: Vec<String> = args.to_vec();
    // resume 已经被摘掉过一次了吗。降级恰好一次（第二次仍失败说明原因不是 resume）。
    let mut dropped_resume = false;

    // 能拿来续接的原生会话 id。**轮内重连必须带上它**：ACP（`session/load`）与 codex
    // （thread id）的续接走的是这个参数，不像 claude 在 argv 里。不带 = 空白会话 + 一条
    // 「上下文已重置」，而触发重连的多是上游 503 / 瞬时 RPC 故障，或者用户只是改了个
    // reasoning 档位（grok 的 `--reasoning-effort` 是启动参数，必须换进程）—— 这些都不该
    // 让用户丢掉整段上下文。会话 id 不随进程死亡失效：grok 实测（1.0.3）新进程
    // `session/load` 同一个 id 成功，`initialize` 也声明了 `loadSession: true`。
    let mut resumable_native: Option<String> = load_live_handle(app, conversation_id)
        .filter(|h| h.matches_agent(agent_id, protocol_tag))
        .map(|h| h.native_id);

    if let (Some(transition), Some(native_id)) = (
        history_transition.as_deref(),
        crate::external_agents::session::bound_native_session_id(app, conversation_id),
    ) {
        *history_attempt = Some(
            crate::external_agents::session::begin_history_delivery(
                app,
                conversation_id,
                transition,
                run_generation,
                &native_id,
            )
            .await?,
        );
    }

    // Establish the control channel: 1. reuse a live session in the registry; 2. resume a
    // persisted one; 3. connect fresh.
    //
    // 复用判据里含 `launch_config`：模型 / reasoning / sandbox / 系统指令任一变化 ⇒ 不可复用
    // ⇒ 丢弃条目（actor 自行关停旧进程）并走下面的连接分支**带原生 resume**，于是新 flag
    // 生效而上下文不丢（spec 第 8 条：UI 所见必须与会话实际配置一致）。
    let force_pi_fork = matches!(protocol, StreamFormat::PiRpc) && pi_regenerate.is_some();
    let force_reconnect = force_pi_fork || rewind.reconnect;
    if cancel() {
        return Err("cancelled".into());
    }
    let claimed_control = state.external_live_sessions().claim_control(
        conversation_id,
        agent_id,
        &cwd_str,
        launch_config,
    )?;
    let report_connection = |connecting: bool| {
        emit_run_event(
            app,
            run_id,
            ChatRunEvent::CliConnectionUpdated {
                agent: connecting.then(|| def.name.to_owned()),
            },
        );
    };
    let mut connecting = force_reconnect || !matches!(&claimed_control, Some((_, _, true)));
    if connecting {
        report_connection(true);
    }
    let mut _busy = None;
    let reusable_control = match claimed_control {
        Some((control, claimed, true)) if !force_reconnect => {
            _busy = Some(claimed);
            Some(control)
        }
        Some((stale, claimed, _)) => {
            close_live_control(&stale).await?;
            state
                .external_live_sessions()
                .remove_exact(conversation_id, &stale);
            drop(claimed);
            None
        }
        None => None,
    };
    let (mut control, mut prompt) = if let Some(regenerate) =
        pi_regenerate.filter(|_| matches!(protocol, StreamFormat::PiRpc))
    {
        let chat_credential = if !crate::external_agents::wsl::is_wsl_target(resolved_bin) {
            Some(
                crate::app_mcp::issue_chat_credential(
                    app,
                    conversation_id,
                    crate::app_mcp::ChatMcpClient::Standard,
                )
                .await?,
            )
        } else {
            None
        };
        let imported_source =
            super::import::imported_pi_source(app, conversation_id, resumable_native.as_deref());
        let mut session = crate::external_agents::session::pi_rpc::PiRpcSession::connect(
            resolved_bin,
            &turn_args,
            cwd,
            resumable_native.as_deref(),
            imported_source.as_deref(),
            chat_credential
                .as_ref()
                .map(|credential| (credential.url.as_str(), credential.authorization.as_str())),
        )
        .await?;
        let forked = match session.fork_for_regenerate(&regenerate.visible_users).await {
            Ok(forked) => forked,
            Err(error) => {
                session.close().await;
                return Err(format!("Pi 无法把原生会话回退到当前可见历史：{error}"));
            }
        };
        let native_id = forked.session_id.clone();
        let child_pid = session.child_pid();
        let control = crate::external_agents::session::pi_rpc::spawn_pi_rpc_session_actor(session);
        publish_live_session(
            app,
            lease,
            conversation_id,
            run_generation,
            resolved_bin,
            LiveSession {
                control: control.clone(),
                _chat_credential: chat_credential,
                agent_id: agent_id.into(),
                cwd: cwd_str.clone(),
                launch_config: launch_config.clone(),
                last_activity: crate::external_agents::session::live::ActivityStamp::now(),
                child_pid,
                turns_served: 1,
                busy: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true)),
            },
            LiveSessionHandle {
                supports_load: true,
                agent_id: agent_id.into(),
                protocol: protocol_tag.into(),
                native_id: native_id.clone(),
                native_path: forked.session_path,
                cwd: cwd_str.clone(),
            },
        )
        .await?;
        resumable_native = Some(native_id);
        let prompt = if forked.needs_root_prompt {
            regenerate.root_prompt.clone()
        } else {
            resume_reuse_prompt.to_string()
        };
        (control, prompt)
    } else {
        match reusable_control {
            Some(control) => {
                let prompt = control
                    .instance_id()
                    .map(|id| select_live_reuse_prompt(id, live_reuse_prompt, resume_reuse_prompt))
                    .unwrap_or(resume_reuse_prompt)
                    .to_string();
                (control, prompt)
            }
            None => {
                let resume_native = resumable_native.clone();
                // We intended to continue an existing native session iff a matching handle was
                // persisted. If the resume then fails and we fall back to fresh, the prior context
                // is lost and the user must be told (R4) rather than silently getting a blank slate.
                let mut intended_resume = match protocol {
                    StreamFormat::ClaudeStreamJson
                        if turn_args
                            .iter()
                            .any(|arg| arg == "--session-id" || arg == "--resume") =>
                    {
                        turn_args.iter().any(|arg| arg == "--resume")
                    }
                    StreamFormat::PiRpc => resume_native.is_some() || argv_resumes,
                    _ => resume_native.is_some(),
                };
                let mut recovered_prompt = None;
                let mut recovered_notice = None;
                let connected = match connect_persistent_session(
                    app,
                    conversation_id,
                    agent_id,
                    protocol,
                    resolved_bin,
                    &turn_args,
                    cwd,
                    model.as_deref(),
                    reasoning.as_deref(),
                    sandbox.as_deref(),
                    preset.as_deref(),
                    session_instructions,
                    resume_native.clone(),
                    additional_directories,
                    rewind.codex_visible_users.as_deref(),
                )
                .await
                {
                    Ok(connected) => connected,
                    Err(err)
                        if !dropped_resume
                            && intended_resume
                            && (is_missing_resume_target(&err, agent_id)
                                || (protocol == StreamFormat::AcpJsonRpc
                                    && resume_native.is_some()
                                    && (err == UNSUPPORTED_ACP_RESUME
                                        || (err.contains("session/load")
                                            && err
                                                .to_ascii_lowercase()
                                                .contains("method not found"))))
                                || (protocol == StreamFormat::AntigravityAcp
                                    && resume_native.is_some()
                                    && err == MISSING_RESUME_TARGET)) =>
                    {
                        let unsupported_acp_resume = protocol == StreamFormat::AcpJsonRpc
                            && (err == UNSUPPORTED_ACP_RESUME
                                || (err.contains("session/load")
                                    && err.to_ascii_lowercase().contains("method not found")));
                        dropped_resume = true;
                        let reason = if unsupported_acp_resume {
                            format!("{} 不支持恢复旧会话", def.name)
                        } else {
                            format!("{} 原生会话已不存在", def.name)
                        };
                        // A slash must never replace the only binding to the old context.
                        let recover = recover_history_prompt
                            .as_ref()
                            .ok_or(crate::external_agents::errors::ACP_SLASH_NEEDS_HISTORY)?;
                        if !unsupported_acp_resume || rewind.expected_resume_id.is_none() {
                            recovered_prompt = Some(
                                replacement_history_prompt(
                                    app,
                                    conversation,
                                    run_generation,
                                    &mut history_transition,
                                    recover,
                                )
                                .await?,
                            );
                            recovered_notice =
                                Some(format!("{reason}，正在用已保存的对话和工具记录继续。"));
                        } else {
                            intended_resume = false;
                        }
                        if !matches!(
                            protocol,
                            StreamFormat::AntigravityAcp | StreamFormat::AcpJsonRpc
                        ) {
                            turn_args = drop_resume_for_fresh_session(
                                app,
                                conversation_id,
                                agent_id,
                                protocol,
                                &turn_args,
                            );
                        }
                        connect_persistent_session(
                            app,
                            conversation_id,
                            agent_id,
                            protocol,
                            resolved_bin,
                            &turn_args,
                            cwd,
                            model.as_deref(),
                            reasoning.as_deref(),
                            sandbox.as_deref(),
                            preset.as_deref(),
                            session_instructions,
                            None,
                            additional_directories,
                            None,
                        )
                        .await?
                    }
                    // Codex could not revert its thread to the rewound history. Start a fresh
                    // thread instead: `first_prompt` carries the visible history, so this is not
                    // a context reset.
                    Err(err) if err.starts_with(CODEX_REWIND_UNAVAILABLE) => {
                        eprintln!("[external-agent] {err}; starting a fresh thread");
                        intended_resume = false;
                        crate::external_agents::session::clear_live_handle(app, conversation_id);
                        connect_persistent_session(
                            app,
                            conversation_id,
                            agent_id,
                            protocol,
                            resolved_bin,
                            &turn_args,
                            cwd,
                            model.as_deref(),
                            reasoning.as_deref(),
                            sandbox.as_deref(),
                            preset.as_deref(),
                            session_instructions,
                            None,
                            additional_directories,
                            None,
                        )
                        .await?
                    }
                    Err(err) => return Err(err),
                };
                // A resume acknowledgement for another native thread cannot receive even the full
                // handoff. Close that connection without sending, then explicitly start a fresh one.
                let connected = if connected.resumed
                    && rewind
                        .expected_resume_id
                        .as_ref()
                        .is_some_and(|expected| expected != &connected.native_id)
                {
                    close_live_control(&connected.control).await?;
                    turn_args = drop_resume_for_fresh_session(
                        app,
                        conversation_id,
                        agent_id,
                        protocol,
                        &turn_args,
                    );
                    connect_persistent_session(
                        app,
                        conversation_id,
                        agent_id,
                        protocol,
                        resolved_bin,
                        &turn_args,
                        cwd,
                        model.as_deref(),
                        reasoning.as_deref(),
                        sandbox.as_deref(),
                        preset.as_deref(),
                        session_instructions,
                        None,
                        additional_directories,
                        None,
                    )
                    .await?
                } else {
                    connected
                };
                // Pi can create a blank session with the requested id when its JSONL is gone.
                // A successful connection is not proof that native history was restored.
                let missing_binding_after_crash = resumable_native.is_none()
                    && !argv_resumes
                    && history_transition.is_none()
                    && unsettled_tail_start(
                        conversation,
                        history_before_request(&conversation.messages),
                    )
                    .is_some();
                if (intended_resume || missing_binding_after_crash)
                    && !connected.resumed
                    && !dropped_resume
                    && recovered_prompt.is_none()
                {
                    if let Some(recover) = recover_history_prompt.as_ref() {
                        recovered_prompt = Some(
                            replacement_history_prompt(
                                app,
                                conversation,
                                run_generation,
                                &mut history_transition,
                                recover,
                            )
                            .await?,
                        );
                        recovered_notice = Some(format!(
                            "{} 原生会话已重建，正在用已保存的对话和工具记录继续。",
                            def.name
                        ));
                    }
                }
                let PersistentConnection {
                    supports_load,
                    control,
                    native_id,
                    resumed,
                    child_pid,
                    chat_credential,
                } = connected;
                // 轮内重连要续的是**这个**会话，不是 handle 里那个（首连开了新会话时两者不同）。
                resumable_native = Some(native_id.clone()).filter(|id| !id.trim().is_empty());
                publish_live_session(
                    app,
                    lease,
                    conversation_id,
                    run_generation,
                    resolved_bin,
                    LiveSession {
                        control: control.clone(),
                        _chat_credential: chat_credential,
                        agent_id: agent_id.into(),
                        cwd: cwd_str.clone(),
                        launch_config: launch_config.clone(),
                        last_activity: crate::external_agents::session::live::ActivityStamp::now(),
                        child_pid,
                        turns_served: 1,
                        busy: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true)),
                    },
                    LiveSessionHandle {
                        supports_load,
                        agent_id: agent_id.into(),
                        protocol: protocol_tag.into(),
                        native_id,
                        native_path: None,
                        cwd: cwd_str.clone(),
                    },
                )
                .await?;
                // A resumed session already holds history → send only the latest message.
                let prompt = if resumed {
                    resume_reuse_prompt.to_string()
                } else if let Some(prompt) = recovered_prompt {
                    if let Some(text) = recovered_notice {
                        emit(UnifiedAgentEvent::StatusNote { text }, None);
                    }
                    prompt
                } else {
                    if intended_resume || dropped_resume {
                        emit(context_reset_notice_event(), None);
                    }
                    first_prompt.to_string()
                };
                (control, prompt)
            }
        }
    };

    // 标记「有在飞轮次」：一轮可以跑十几分钟（没有轮内超时），而 `last_activity` 只在轮
    // 开始时写一次。不标的话清扫器/LRU 会在轮中把这条会话回收掉 —— 这一轮不会断，但轮末
    // 最后一个 sender 落地就把进程关了，下一轮白付一次冷启动（越重度使用越吃不到常驻）。
    // guard 落地即清，覆盖下面每条 `return`。
    // guard 落地即清，覆盖下面每条 `return`。**轮内重连之后必须重挂**：`reconnect_fresh`
    // 会往注册表塞一条全新的 `LiveSession`（`busy: false`），旧 guard 还指着旧会话的 Arc
    // —— 不重挂的话，恰好是刚付过冷启动的那条路反而不受保护。
    // 下划线名字是必要的：这个值只靠 Drop 起作用，没有任何读取点。
    if _busy.is_none() {
        _busy = state
            .external_live_sessions()
            .mark_busy_exact(conversation_id, &control);
    }
    lease.track(&control);

    // At most one automatic fresh reconnect after a non-cancel / non-auth failure (R3), plus one
    // reconnect for a config change that only a relaunch can apply (R4 NeedsReconnect). Each is
    // gated by its own bool so a persistently-failing session can't loop.
    let mut retried_after_failure = false;
    let mut reconnected_for_config = false;
    loop {
        if cancel() {
            return Err("cancelled".into());
        }
        if protocol == StreamFormat::CodexAppServer {
            let mentions = if prompt.contains('@') {
                let cache_key = format!("composer-plugins:{agent_id}:{}", cwd.display());
                state
                    .external_discovery()
                    .get_cached_composer_plugins(
                        &cache_key,
                        super::composer_plugins::COMPOSER_PLUGINS_CACHE_TTL,
                        super::composer_plugins::COMPOSER_PLUGINS_EMPTY_TTL,
                    )
                    .map(
                        |catalog: Vec<super::composer_plugins::ComposerPluginItem>| {
                            super::composer_plugins::find_mentioned_plugin_items(&prompt, &catalog)
                                .into_iter()
                                .filter(|item| item.status == "connected")
                                .filter_map(|item| {
                                    Some((item.name.clone(), item.mention_uri.clone()?))
                                })
                                .collect()
                        },
                    )
                    .unwrap_or_default()
            } else {
                Vec::new()
            };
            let _ = control
                .send(
                    crate::external_agents::session::live::SessionCommand::StageCodexTurnOptions {
                        developer_instructions: session_instructions.map(str::to_string),
                        service_tier:
                            crate::external_agents::providers::codex::normalize_service_tier(
                                conversation.agent_runtime.external_service_tier.as_deref(),
                            )
                            .map(str::to_string),
                        mentions,
                    },
                )
                .await;
        }
        let delivery = turn_delivery;
        *last_control_id = control.instance_id();
        if let Some(host) = approvals {
            *host.kivio_mcp_tools.write() = control
                .instance_id()
                .map(live_session_kivio_tools)
                .unwrap_or_default();
        }
        let outcome = drive_persistent_turn(
            &control,
            &delivery,
            &|| match launch_config.identity.as_ref() {
                Some(identity) => identity.owner().ensure_current(def, resolved_bin),
                None => Ok(()),
            },
            || {
                if std::mem::take(&mut connecting) {
                    report_connection(false);
                }
            },
            state
                .chat_runtime()
                .generation_cancellation(conversation_id, run_generation),
            state,
            conversation_id,
            run_generation,
            prompt.clone(),
            model.clone(),
            reasoning.clone(),
            turn_sandbox_for(agent_id, protocol, sandbox.as_deref()),
            images,
            extra_writable_roots,
            emit,
            cancel,
            approvals,
            history_transition
                .as_deref()
                .map(|transition_id| HistoryDispatch {
                    app,
                    transition_id,
                    native_id: resumable_native.as_deref().unwrap_or_default(),
                    attempt: &mut *history_attempt,
                }),
        )
        .await;

        let err = match outcome {
            Ok(()) => return Ok(()),
            Err(e) => e,
        };

        if !delivery.possibly_sent()
            && super::errors::command_rejection(&err, def.name).is_some()
            && !cancel()
        {
            return Err(err);
        }
        if !cancel_keeps_live_session(&err, protocol) {
            state
                .external_live_sessions()
                .remove_exact(conversation_id, &control);
        }
        if cancel() && !is_cancellation(&err) {
            return Err("cancelled".into());
        }

        match persistent_failure_action(
            &err,
            agent_id,
            retried_after_failure,
            reconnected_for_config,
            dropped_resume,
            delivery.possibly_sent(),
        ) {
            // Cancelled keeps the persisted handle so a later turn can resume the native session.
            PersistentFailureAction::Cancelled => return Err(err),
            // Auth / exhausted retries → surface the error. Keep the disk handle so the
            // next send (after login, quota reset, or reopening the conversation) still
            // resumes the same native session. Clearing it here is what made a failed
            // turn permanently un-continuable.
            PersistentFailureAction::Fatal => {
                return Err(err);
            }
            // Launch-flag config change (reasoning) → relaunch fresh with the new `args`.
            PersistentFailureAction::ReconnectConfig => {
                reconnected_for_config = true;
            }
            // resume 的目标会话在 CLI 那边没了 → 换个新会话 id、不带 resume 重连一次。
            // 这里**不重置** `retried_after_failure`：降级本身有独立闸门（`dropped_resume`）。
            PersistentFailureAction::ReconnectWithoutResume => {
                if recover_history_prompt.is_none() {
                    return Err(super::errors::ACP_SLASH_NEEDS_HISTORY.into());
                }
                dropped_resume = true;
                // 这条路的**全部意义**就是别再续那个死会话了（argv 与协议参数两条都要摘）。
                resumable_native = None;
                turn_args = drop_resume_for_fresh_session(
                    app,
                    conversation_id,
                    agent_id,
                    protocol,
                    &turn_args,
                );
            }
            // Transient failure → reconnect once, still holding the native id in memory
            // *and* on disk. Clearing the handle first meant a failed reconnect unbound
            // the conversation forever.
            PersistentFailureAction::RetryFresh => {
                retried_after_failure = true;
            }
        }

        if !connecting {
            connecting = true;
            report_connection(true);
        }
        // Removing the registry entry does not close the actor while this local sender still
        // exists. dsh now enforces one writer per native session, so wait for the old process
        // before reopening that same id after a failed turn.
        close_live_control(&control).await?;
        if cancel() {
            return Err("cancelled".into());
        }
        let (next_control, resumed, reconnect_native) = reconnect_fresh(
            app,
            lease,
            run_generation,
            conversation_id,
            agent_id,
            protocol,
            protocol_tag,
            resolved_bin,
            &turn_args,
            cwd,
            &cwd_str,
            model.as_deref(),
            reasoning.as_deref(),
            sandbox.as_deref(),
            preset.as_deref(),
            session_instructions,
            launch_config,
            resumable_native.clone(),
            additional_directories,
        )
        .await?;
        // 又重连一次时续的是这条会话（续接成功 ⇒ 同一个 id；失败降级成新会话 ⇒ 新 id）。
        resumable_native = reconnect_native.filter(|id| !id.trim().is_empty());
        // 新会话进了注册表 ⇒ 旧 guard 已经指不到它了，重挂一个（旧的在赋值时落地）。
        _busy = state
            .external_live_sessions()
            .mark_busy_exact(conversation_id, &next_control);
        lease.track(&next_control);
        control = next_control;
        if !resumed {
            if let Some(recover) = recover_history_prompt
                .as_ref()
                .filter(|_| !history_before_request(&conversation.messages).is_empty())
            {
                prompt = replacement_history_prompt(
                    app,
                    conversation,
                    run_generation,
                    &mut history_transition,
                    recover,
                )
                .await?;
                emit(
                    UnifiedAgentEvent::StatusNote {
                        text: format!(
                            "{} 原生会话已重建，正在用已保存的对话和工具记录继续。",
                            def.name
                        ),
                    },
                    None,
                );
            } else {
                prompt = first_prompt.to_string();
                emit(context_reset_notice_event(), None);
            }
        }
    }
}

async fn publish_live_session(
    app: &AppHandle,
    lease: &Arc<SessionLease>,
    conversation_id: &str,
    generation: u64,
    resolved_bin: &Path,
    session: crate::external_agents::session::live::LiveSession,
    mut handle: crate::external_agents::session::LiveSessionHandle,
) -> Result<(), String> {
    let control = session.control.clone();
    if let Some(instance_id) = control.instance_id() {
        remember_live_session_kivio_tools(
            instance_id,
            session
                ._chat_credential
                .as_ref()
                .map(|cred| cred.tool_names())
                .unwrap_or_default(),
        );
    }
    lease.track(&control);
    let lease = Arc::clone(lease);
    let resolved_bin = resolved_bin.to_owned();
    crate::chat::repository::repository(app)
        .with_existing_conversation_storage(app, conversation_id, move |app, id| {
            app.state::<AppState>()
                .chat_runtime()
                .while_generation_active(id, generation, || {
                    if lease.is_cancelled() {
                        return Err("cancelled".into());
                    }
                    if let Some(identity) = session.launch_config.identity.as_ref() {
                        identity.owner().ensure_current(
                            get_agent_def(&session.agent_id).ok_or("unknown external CLI")?,
                            &resolved_bin,
                        )?;
                    }
                    if handle.agent_id == "pi" && handle.native_path.is_none() {
                        handle.native_path =
                            super::import::imported_pi_source(app, id, Some(&handle.native_id))
                                .map(|path| path.to_string_lossy().into_owned());
                    }
                    lease.publish(session, || save_live_binding(app, id, &handle))
                })
                .ok_or_else(|| "cancelled".to_string())?
        })
        .await?;
    let app = app.clone();
    let conversation_id = conversation_id.to_string();
    tokio::spawn(async move {
        control.finished().await;
        if let Some(instance_id) = control.instance_id() {
            forget_live_session_tracking(instance_id);
        }
        app.state::<AppState>()
            .external_live_sessions()
            .remove_exact(&conversation_id, &control);
    });
    Ok(())
}

async fn close_live_control(
    control: &crate::external_agents::session::live::SessionControl,
) -> Result<(), String> {
    if let Some(instance_id) = control.instance_id() {
        forget_live_session_tracking(instance_id);
    }
    control.close().await
}

/// Connect a persistent session for the reconnect paths, persist its handle, and register it.
/// Returns the control channel, **whether the CLI actually continued its native session** — for
/// claude that happens when `args` still carry `--resume`, and in that case the caller must NOT
/// claim the context was reset (a false alarm is its own bug) — and the native session id the
/// connection ended up on, so a further reconnect continues *that* session.
///
/// `resume_native` 是 ACP / codex 的续接凭据（claude 的在 argv 里）。**不传 = 保证开新会话**，
/// 也就保证了一条「上下文已重置」；而走到这里的原因常常只是上游 503 或改了 reasoning 档位。
#[allow(clippy::too_many_arguments)]
async fn reconnect_fresh(
    app: &AppHandle,
    lease: &Arc<SessionLease>,
    generation: u64,
    conversation_id: &str,
    agent_id: &str,
    protocol: StreamFormat,
    protocol_tag: &str,
    resolved_bin: &std::path::Path,
    args: &[String],
    cwd: &std::path::Path,
    cwd_str: &str,
    model: Option<&str>,
    reasoning: Option<&str>,
    sandbox: Option<&str>,
    preset: Option<&str>,
    session_instructions: Option<&str>,
    launch_config: &LaunchConfig,
    resume_native: Option<String>,
    additional_directories: &[String],
) -> Result<
    (
        crate::external_agents::session::live::SessionControl,
        bool,
        Option<String>,
    ),
    String,
> {
    use crate::external_agents::session::live::LiveSession;
    use crate::external_agents::session::LiveSessionHandle;

    let PersistentConnection {
        supports_load,
        control,
        native_id,
        resumed,
        child_pid,
        chat_credential,
    } = match connect_persistent_session(
        app,
        conversation_id,
        agent_id,
        protocol,
        resolved_bin,
        args,
        cwd,
        model,
        reasoning,
        sandbox,
        preset,
        session_instructions,
        resume_native.clone(),
        additional_directories,
        None,
    )
    .await
    {
        Ok(connected) => connected,
        Err(err)
            if resume_native.is_some()
                && protocol == StreamFormat::AcpJsonRpc
                && err == crate::external_agents::session::acp::UNSUPPORTED_ACP_RESUME =>
        {
            connect_persistent_session(
                app,
                conversation_id,
                agent_id,
                protocol,
                resolved_bin,
                args,
                cwd,
                model,
                reasoning,
                sandbox,
                preset,
                session_instructions,
                None,
                additional_directories,
                None,
            )
            .await?
        }
        Err(err) => return Err(err),
    };
    publish_live_session(
        app,
        lease,
        conversation_id,
        generation,
        resolved_bin,
        LiveSession {
            control: control.clone(),
            _chat_credential: chat_credential,
            agent_id: agent_id.into(),
            cwd: cwd_str.into(),
            launch_config: launch_config.clone(),
            last_activity: crate::external_agents::session::live::ActivityStamp::now(),
            child_pid,
            turns_served: 1,
            busy: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true)),
        },
        LiveSessionHandle {
            supports_load,
            agent_id: agent_id.into(),
            protocol: protocol_tag.into(),
            native_id: native_id.clone(),
            native_path: None,
            cwd: cwd_str.into(),
        },
    )
    .await?;
    Ok((control, resumed, Some(native_id)))
}

/// 本轮的启动配置指纹。
///
/// Claude and dsh both have process-bound settings. Claude fingerprints launch flags/system prompt;
/// dsh fingerprints initialize model, profile reasoning/provider, sandbox, and agent preset. Without
/// this, the UI can show a new configuration while the resident process keeps running the old one.
///
/// ACP 能在会话内改模型与推理档位，指纹恒为 `default()`。Codex 的 sandbox 只在
/// `thread/start` 生效，所以 sandbox 进指纹；model / effort 每轮都能带，不进指纹。
///
/// dsh 相反：model 是进程级 `initialize` 后创建 agent 时固定的，reasoning 是 profile patch，
/// sandbox 是进程环境变量；三者都没有 session 级修改 RPC。任一变化都必须换进程，但 Kivio
/// bridge 会用同一个 native session id 调 `agents.resume()`，所以历史上下文继续保留。
fn turn_sandbox_for(
    agent_id: &str,
    protocol: StreamFormat,
    sandbox: Option<&str>,
) -> Option<String> {
    match protocol {
        StreamFormat::ClaudeStreamJson => Some(
            crate::external_agents::providers::claude::normalize_claude_permission_mode(sandbox)
                .to_string(),
        ),
        StreamFormat::CodexAppServer => Some(
            crate::external_agents::session::codex_app_server::normalize_codex_sandbox(sandbox)
                .to_string(),
        ),
        StreamFormat::AcpJsonRpc if agent_id == "opencode" => {
            Some(crate::external_agents::providers::opencode::session_mode(sandbox).to_string())
        }
        StreamFormat::AntigravityAcp => sandbox
            .map(str::trim)
            .filter(|m| matches!(*m, "plan" | "accept-edits"))
            .map(str::to_string),
        _ => sandbox.map(str::to_string),
    }
}

fn launch_config_for_turn(
    agent_id: &str,
    protocol: StreamFormat,
    model: Option<&str>,
    reasoning: Option<&str>,
    sandbox: Option<&str>,
    preset: Option<&str>,
    instructions_hash: Option<&str>,
    additional_dirs_key: &str,
) -> LaunchConfig {
    if matches!(protocol, StreamFormat::DshJsonRpc) {
        return crate::external_agents::providers::dsh::launch_config(
            model, reasoning, sandbox, preset,
        );
    }
    if matches!(protocol, StreamFormat::AntigravityAcp) {
        let env: std::collections::BTreeMap<_, _> =
            crate::external_agents::overrides::env_for("antigravity")
                .into_iter()
                .collect();
        let env_hash = crate::external_agents::session::stable_prompt_hash(
            &serde_json::to_string(&env).unwrap_or_default(),
        );
        let launch_sandbox =
            crate::external_agents::providers::antigravity::antigravity_launch_sandbox(sandbox);
        return LaunchConfig {
            identity: None,
            // Model, thinking level, and `accept-edits` ⇄ `plan` switch in-session via ACP.
            // Only process-bound launch flags (`--sandbox` vs `--dangerously-skip-permissions`
            // and `--add-dir`) plus configured environment require a fresh `agy acp` process.
            flags: serde_json::json!([launch_sandbox, additional_dirs_key, env_hash]).to_string(),
            instructions: None,
        };
    }
    if matches!(protocol, StreamFormat::PiRpc) {
        return LaunchConfig {
            instructions: instructions_hash.map(str::to_string),
            ..LaunchConfig::default()
        };
    }
    if matches!(protocol, StreamFormat::CodexAppServer) {
        return crate::external_agents::providers::codex::launch_config(sandbox);
    }
    if matches!(protocol, StreamFormat::AcpJsonRpc) {
        return LaunchConfig {
            identity: None,
            // OpenCode switches `full` / `build` / `plan` in-session via ACP `mode_set_rpc`.
            // Grok's `ask` / `strict` change CLI argv (`--sandbox strict` / `--always-approve`),
            // while `full` is its default argv and fingerprints like unset.
            flags: if agent_id == "opencode" {
                additional_dirs_key.to_string()
            } else {
                match sandbox.filter(|s| !s.is_empty() && *s != "full") {
                    Some(mode) => serde_json::json!([mode, additional_dirs_key]).to_string(),
                    None => additional_dirs_key.to_string(),
                }
            },
            instructions: None,
        };
    }
    if !matches!(protocol, StreamFormat::ClaudeStreamJson) {
        return LaunchConfig::default();
    }
    let thinking =
        crate::external_agents::providers::claude::claude_launch_thinking_flag(reasoning);
    LaunchConfig {
        identity: None,
        // `model`、`permission-mode` 与非 `off` 思考强度（`apply_flag_settings`）均走常驻会话内
        // 控制请求，失败时 `run_turn` 返回 `NEEDS_RECONNECT` 降级换进程；仅思考总开关
        // （`--thinking disabled` 与 `--thinking-display`）属于进程级启动参数。
        flags: match (thinking.is_empty(), additional_dirs_key.is_empty()) {
            (true, true) => String::new(),
            (false, true) => thinking.to_string(),
            (true, false) => additional_dirs_key.to_string(),
            (false, false) => format!("{thinking}|{additional_dirs_key}"),
        },
        instructions: instructions_hash.map(str::to_string),
    }
}

fn push_unique_dir(dirs: &mut Vec<String>, dir: String) {
    if !dirs.contains(&dir) {
        dirs.push(dir);
    }
}

fn conversation_has_disk_attachments(
    conversation: &Conversation,
    accepts_images: bool,
    image_mime_whitelist: &[&str],
) -> bool {
    conversation
        .messages
        .iter()
        .flat_map(|message| &message.attachments)
        .any(|attachment| {
            if attachment.path.trim().is_empty()
                || attachment.path.starts_with("memory://")
                || attachment.attachment_type == "folder"
            {
                return false;
            }
            if attachment.attachment_type != "image" || !accepts_images {
                return true;
            }
            match crate::external_agents::attachments::image_mime_for_path(Path::new(
                &attachment.path,
            )) {
                Some(mime) => {
                    !image_mime_whitelist.is_empty() && !image_mime_whitelist.contains(&mime)
                }
                None => true,
            }
        })
}

/// 持久会话「复用 / resume 轮」要发的正文。
///
/// claude / dsh 的 `composed.full_prompt` **本身就不含**会话级指令（claude 走
/// `--append-system-prompt-file`，dsh 走 profile；resume 轮再被 `skip_instructions`
/// 去重），剩下的全是 **per-turn** 内容：active skill 正文 + 附件路径说明 + 用户消息。
/// 这些每轮都必须整份发出去 —— 只发最新用户消息会让 skill 正文与文件路径从第 2 轮起
/// 静默消失（dsh 没有 file ContentBlock，非图片只能靠这段路径说明）。
///
/// 其余持久协议（codex / ACP）的 full_prompt 首轮**含**指令，复用轮发送最新用户消息
/// 与本轮附件路径，避免重复注入会话指令。Codex 显式 Skill 保留完整 passthrough 正文。
fn persistent_turn_prompt<'a>(
    protocol: StreamFormat,
    composed_prompt: &'a str,
    latest_user_message: &'a str,
    attachment_note: &'a str,
) -> std::borrow::Cow<'a, str> {
    match protocol {
        StreamFormat::ClaudeStreamJson
        | StreamFormat::CodexAppServer
        | StreamFormat::DshJsonRpc
        | StreamFormat::PiRpc
        | StreamFormat::AntigravityAcp => composed_prompt.into(),
        _ if !attachment_note.is_empty() => {
            format!("{latest_user_message}{attachment_note}").into()
        }
        _ => latest_user_message.into(),
    }
}

fn accepts_prompt_attachments(
    protocol: StreamFormat,
    prompt: &str,
    commands: &[super::types::ExternalCliSlashCommand],
) -> bool {
    if !is_cli_slash_input(prompt) {
        return true;
    }
    match protocol {
        StreamFormat::ClaudeStreamJson => {
            !prompt.split_whitespace().next().is_some_and(|command| {
                command.eq_ignore_ascii_case("/compact") || command.eq_ignore_ascii_case("/clear")
            })
        }
        StreamFormat::AntigravityAcp => {
            super::antigravity_slash::command_name(prompt) != Some("compact")
                && super::antigravity_slash::local_command(prompt, commands).is_none()
        }
        StreamFormat::CodexAppServer => {
            crate::external_agents::session::codex_app_server::codex_skill_command(prompt).is_some()
        }
        StreamFormat::DshJsonRpc => {
            matches!(prompt.split_whitespace().next(), Some("/goal" | "/plan"))
        }
        StreamFormat::PiRpc => {
            let prompt = prompt.trim_start();
            crate::chat::slash_commands::command_ranges(prompt)
                .first()
                .is_some_and(|range| {
                    range.start == 0
                        && prompt[range.clone()]
                            .strip_prefix("/skill:")
                            .is_some_and(|name| !name.is_empty())
                })
        }
        _ => false,
    }
}

/// 本轮错误是否代表「用户取消」——出口走 cancelled（不弹错误气泡、不发上下文重置提示、
/// 更不会重发这一轮 prompt）。
fn is_cancellation(err: &str) -> bool {
    err == "cancelled"
        || err == "closed"
        || err == crate::external_agents::session::live::CANCELLED_SESSION_LOST
}

/// 这次失败之后，常驻会话能不能留在注册表里继续服下一轮。
///
/// **claude / dsh / Pi**：协议级取消会一直读到当前活动完整回到 idle，流位置停在轮次边界、
/// 进程与原生 session 完好，可以直接继续下一轮。
///
/// **ACP / codex**：取消后会排空到本轮 prompt 响应为止（`drain_cancelled_acp_prompt` /
/// `turn/interrupt` 的应答），同样停在轮次边界，因此保留会话；但排空做不到的尾段取消
/// （用量遥测 / Antigravity 唤醒结算）会以 `CANCELLED_SESSION_LOST` 出口，落在下一行。
///
/// `CANCELLED_SESSION_LOST`（进程死了 / 取消超时被硬 Close / 无法排空的尾段取消）
/// 任何协议都不保留。
fn cancel_keeps_live_session(err: &str, protocol: StreamFormat) -> bool {
    err == "cancelled"
        && matches!(
            protocol,
            StreamFormat::ClaudeStreamJson
                | StreamFormat::DshJsonRpc
                | StreamFormat::PiRpc
                | StreamFormat::AntigravityAcp
                | StreamFormat::AcpJsonRpc
                | StreamFormat::CodexAppServer
        )
}

/// What `run_persistent_turn` should do after a turn fails. Pure so the retry policy is unit
/// testable without a Tauri context.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PersistentFailureAction {
    /// User cancellation — surface as-is, keep the persisted handle for a later resume.
    Cancelled,
    /// Relaunch fresh to apply a launch-flag config change (reasoning without a config option).
    ReconnectConfig,
    /// `--resume` 的目标会话在 CLI 那边已经不存在了 —— 摘掉 resume、换个新会话 id 重连一次。
    ///
    /// 与 `RetryFresh` 的区别不是「重不重连」而是**带不带 resume**：claude 的会话 flag 在
    /// argv 里，`RetryFresh` 会拿同一份 argv 再连一次 ⇒ 同一个死 id 再 `--resume` 一次 ⇒
    /// 必然再失败一次，然后用户拿到一句英文原文。
    ReconnectWithoutResume,
    /// Transient failure — reconnect fresh once and re-send the prompt.
    RetryFresh,
    /// Auth failure or exhausted retries — give up and surface the error.
    Fatal,
}

fn persistent_failure_action(
    err: &str,
    agent_id: &str,
    retried_after_failure: bool,
    reconnected_for_config: bool,
    dropped_resume: bool,
    possibly_sent: bool,
) -> PersistentFailureAction {
    if is_cancellation(err) {
        return PersistentFailureAction::Cancelled;
    }
    if possibly_sent {
        return PersistentFailureAction::Fatal;
    }
    // Replaying the same launch recipe cannot repair a change of owner or host settings.
    if crate::external_agents::errors::is_launch_configuration_error(err) {
        return PersistentFailureAction::Fatal;
    }
    if err == crate::external_agents::session::acp::NEEDS_RECONNECT {
        // Only relaunch once for a config change; a repeat means the relaunch didn't help.
        return if reconnected_for_config {
            PersistentFailureAction::Fatal
        } else {
            PersistentFailureAction::ReconnectConfig
        };
    }
    // resume 失效：**必须排在下面那条 auth / retried 之前**。它不是瞬时故障（重连同一份 argv
    // 一定再失败），也不是认证问题，而是一个有确定处置的状态：换个新会话继续。
    // 同样只降级一次 —— 摘掉 resume 之后还失败说明是别的原因。
    if is_missing_resume_target(err, agent_id) {
        return if dropped_resume {
            PersistentFailureAction::Fatal
        } else {
            PersistentFailureAction::ReconnectWithoutResume
        };
    }
    if matches!(
        get_agent_def(agent_id).map(|def| def.run.retry),
        Some(RetryStrategy::NeverReplay)
    ) {
        return PersistentFailureAction::Fatal;
    }
    // Auth is never auto-retried (a doomed retry could trigger a login storm).
    if crate::external_agents::errors::is_auth_error(err, agent_id) {
        return PersistentFailureAction::Fatal;
    }
    if crate::external_agents::errors::is_non_retryable_error(err, agent_id) {
        return PersistentFailureAction::Fatal;
    }
    if retried_after_failure {
        PersistentFailureAction::Fatal
    } else {
        PersistentFailureAction::RetryFresh
    }
}

fn is_missing_resume_target(err: &str, agent_id: &str) -> bool {
    // Classifiers are per-protocol. OR-ing them let ACP's generic
    // "session" + "not found" treat Claude/dsh noise as a resume miss.
    match get_agent_def(agent_id).map(|def| def.stream_format) {
        Some(StreamFormat::ClaudeStreamJson) => {
            crate::external_agents::stream::claude::is_missing_session_error(err)
        }
        Some(StreamFormat::DshJsonRpc) => {
            crate::external_agents::session::dsh_jsonrpc::is_missing_session_error(err)
        }
        Some(StreamFormat::PiRpc) => {
            crate::external_agents::session::pi_rpc::is_missing_pi_session_error(err)
        }
        Some(StreamFormat::CodexAppServer) => {
            crate::external_agents::providers::codex::is_missing_codex_thread_error(err)
        }
        Some(StreamFormat::AcpJsonRpc) => {
            crate::external_agents::session::acp::is_missing_acp_session_error(err)
                || err == crate::external_agents::session::acp::UNSUPPORTED_ACP_RESUME
                || (err.contains("session/load")
                    && err.to_ascii_lowercase().contains("method not found"))
        }
        Some(StreamFormat::AntigravityAcp) | None => false,
    }
}

/// resume 失效的降级：换一个新的原生会话 id，把它写进落盘记录，并返回改写后的启动参数。
///
/// 三件事必须一起做，少一件就会留一个坑：
/// 1. **argv**：`--resume <死 id>` → `--session-id <新 id>`（`claude_args_fresh_session`）；
/// 2. **会话记录**：`--resume` 的来源是它，不改的话下一轮又拿死 id 去 resume（每轮降级一次）；
/// 3. **live handle**：它的 `native_id` 也指着那个死会话，留着会在别处兜底成 `--resume`。
///
/// Claude must also rewrite argv and its stored native id. dsh carries resume only in the live
/// handle, so clearing that handle is enough; the fresh connection returns and persists a new id.
fn drop_resume_for_fresh_session(
    app: &AppHandle,
    conversation_id: &str,
    agent_id: &str,
    protocol: StreamFormat,
    args: &[String],
) -> Vec<String> {
    use crate::external_agents::session::{clear_live_handle, replace_stored_session_id};

    if matches!(
        protocol,
        StreamFormat::DshJsonRpc | StreamFormat::CodexAppServer | StreamFormat::AcpJsonRpc
    ) {
        clear_live_handle(app, conversation_id);
        return args.to_vec();
    }
    if matches!(protocol, StreamFormat::PiRpc) {
        let fresh_id = uuid::Uuid::new_v4().to_string();
        replace_stored_session_id(app, conversation_id, agent_id, &fresh_id);
        clear_live_handle(app, conversation_id);
        return crate::external_agents::providers::pi::pi_args_fresh_session(args, &fresh_id);
    }
    if !matches!(protocol, StreamFormat::ClaudeStreamJson) {
        return args.to_vec();
    }
    let fresh_id = uuid::Uuid::new_v4().to_string();
    replace_stored_session_id(app, conversation_id, agent_id, &fresh_id);
    clear_live_handle(app, conversation_id);
    crate::external_agents::providers::claude::claude_args_fresh_session(args, &fresh_id)
}

/// Bound protocol cancellation without dropping the caller's accumulated reply or persistence.
async fn finish_turn_after_cancel(
    turn: impl std::future::Future<Output = Result<(), String>>,
    cancelled: impl std::future::Future<Output = ()>,
) -> Result<(), String> {
    tokio::pin!(turn);
    tokio::select! {
        biased;
        result = &mut turn => result,
        _ = cancelled => {
            tokio::time::timeout(std::time::Duration::from_millis(1_500), turn)
                .await
                .unwrap_or_else(|_| Err(
                    crate::external_agents::session::live::CANCELLED_SESSION_LOST.to_string()
                ))
        }
    }
}

/// 本轮的 argv 是否让 CLI 走「问宿主要权限」那条路。
///
/// 判据只有一条：argv 里带 `--permission-prompt-tool`。这是**真正**决定 CLI 会不会发
/// `can_use_tool` 的那个开关（本机 2.1.220 对照实测：带 ⇒ 收到询问；不带 ⇒ 一条都没有、
/// 权限被 CLI 直接拒），所以从 argv 读回来比在这里重抄一份「哪些权限档位会询问」的规则
/// 更不容易分叉 —— 那份规则的唯一副本在 `providers::claude::claude_permission_prompt_args`。
fn turn_asks_for_permission(args: &[String]) -> bool {
    args.iter().any(|arg| arg == "--permission-prompt-tool")
}

/// claude URL 模式 elicitation 的目标链接；只认 http(s)，别的 scheme 一律不开。
fn claude_elicitation_url(
    agent_id: &str,
    ask: &crate::external_agents::session::live::ApprovalAsk,
) -> Option<String> {
    if agent_id != "claude"
        || ask.tool_name != crate::external_agents::session::claude_stream::CLAUDE_ELICITATION
        || ask.input.get("mode").and_then(|v| v.as_str()) != Some("url")
    {
        return None;
    }
    let url = ask.input.get("url")?.as_str()?.trim();
    (url.starts_with("https://") || url.starts_with("http://")).then(|| url.to_string())
}

fn use_chat_mcp_questions(def: &RuntimeAgentDef, binary: &Path) -> bool {
    def.run.chat_mcp_questions && !crate::external_agents::wsl::is_wsl_target(binary)
}

/// 本轮要不要建审批 / 问用户宿主。claude 看 argv 上的 `--permission-prompt-tool`；
/// 没有这条 flag 的 CLI（dsh 的 `session/ask`）靠 `ask_user::needs_host` —— 加了
/// codec 就会开通道。
fn turn_needs_approval_host(args: &[String], def: &RuntimeAgentDef) -> bool {
    turn_asks_for_permission(args)
        || matches!(def.run.approval, ApprovalStrategy::GrokAlwaysApprove)
        || crate::external_agents::ask_user::needs_host(def.id)
}

/// 本轮 argv 里的权限档位（`--permission-mode` 的值）。
///
/// 与 `turn_asks_for_permission` 同一个理由从 argv 读回来而不是再抄一份规则：决定 CLI 行为
/// 的就是 argv 本身，读它就不可能与 `build_args` 分叉。
fn permission_mode_from_args(args: &[String]) -> Option<&str> {
    args.windows(2)
        .find(|w| w[0] == "--permission-mode")
        .map(|w| w[1].as_str())
}

pub(crate) struct HistoryDispatch<'a> {
    pub app: &'a AppHandle,
    pub transition_id: &'a str,
    pub native_id: &'a str,
    pub attempt: &'a mut Option<crate::external_agents::session::HistoryAttempt>,
}

/// Send one turn and pump events; the caller bounds cancellation and finalizes the reply.
pub(crate) async fn drive_persistent_turn<E, C>(
    control: &crate::external_agents::session::live::SessionControl,
    delivery: &crate::external_agents::session::live::TurnDelivery,
    validate_launch: &impl Fn() -> Result<(), String>,
    on_dispatched: impl FnOnce(),
    cancelled: Option<tokio_util::sync::CancellationToken>,
    state: &AppState,
    conversation_id: &str,
    run_generation: u64,
    prompt: String,
    model: Option<String>,
    reasoning: Option<String>,
    sandbox: Option<String>,
    images: &[crate::external_agents::attachments::ImageBlock],
    extra_writable_roots: &[String],
    emit: &mut E,
    cancel: &C,
    approvals: Option<&ApprovalHost<'_>>,
    history: Option<HistoryDispatch<'_>>,
) -> Result<(), String>
where
    E: FnMut(UnifiedAgentEvent, Option<Uuid>),
    C: Fn() -> bool,
{
    use crate::external_agents::session::live::{ApprovalBridge, SessionCommand, SessionIdentity};
    use futures::stream::{FuturesUnordered, StreamExt};
    use tokio::sync::{mpsc, oneshot};

    let (events_tx, mut events_rx) = mpsc::channel::<UnifiedAgentEvent>(64);
    let (done_tx, done_rx) = oneshot::channel::<Result<(), String>>();
    // 审批通道只在宿主接得住时才建。会话侧据此决定 `can_use_tool` 是「问用户」还是走那条
    // fail-closed 的 error 兜底 —— 两种都绝不沉默（沉默 = 那一轮永久挂死）。
    let (bridge, mut ask_rx, decision_tx) = match approvals {
        Some(_) => {
            let (ask_tx, ask_rx) = mpsc::channel(8);
            let (decision_tx, decision_rx) = mpsc::channel(8);
            (
                Some(ApprovalBridge {
                    requests: ask_tx,
                    decisions: decision_rx,
                }),
                Some(ask_rx),
                Some(decision_tx),
            )
        }
        None => (None, None, None),
    };
    let permit = tokio::select! {
        permit = control.reserve() => permit.map_err(|_| "external CLI session ended".to_string())?,
        _ = async {
            match &cancelled {
                Some(token) => token.cancelled().await,
                None => std::future::pending().await,
            }
        } => return Err("cancelled".into()),
    };
    if cancel() {
        return Err("cancelled".into());
    }
    validate_launch()?;
    if let Some(history) = history {
        if history
            .attempt
            .as_ref()
            .is_none_or(|attempt| attempt.native_id != history.native_id)
        {
            *history.attempt = Some(
                crate::external_agents::session::begin_history_delivery(
                    history.app,
                    conversation_id,
                    history.transition_id,
                    run_generation,
                    history.native_id,
                )
                .await?,
            );
        }
    }
    let mut mcp_questions = control
        .gemini_questions
        .as_ref()
        .zip(approvals)
        .map(|(questions, _)| questions.begin_turn());
    let mut mcp_answers = FuturesUnordered::new();
    let _observation = control.observe_generation(run_generation);
    state
        .chat_runtime()
        .while_generation_active(conversation_id, run_generation, || {
            permit.send(SessionCommand::RunTurn {
                delivery: delivery.clone(),
                cancelled,
                prompt,
                model,
                reasoning,
                sandbox,
                images: images.to_vec(),
                extra_writable_roots: extra_writable_roots.to_vec(),
                events: events_tx,
                done: done_tx,
                approvals: bridge,
            })
        })
        .ok_or_else(|| "cancelled".to_string())?;
    on_dispatched();

    // 在飞的审批（可以有多条：claude 会并行调工具）。放 `FuturesUnordered` 而不是 spawn：
    // 借用 `app`/`state` 就够，不需要 `'static`，而且本函数返回时它们自然被丢弃。
    let mut in_flight = FuturesUnordered::new();
    let mut pending_approvals = PendingApprovals {
        ids: Vec::new(),
        forget: |ids: &[String]| {
            if let Some(host) = approvals {
                host.forget(ids);
            }
        },
    };
    let mut resolved_interactions = std::collections::HashSet::new();
    let identity = SessionIdentity::from_control(control);
    let actor_id = identity.instance_id();
    use crate::app_mcp::gemini_questions::QuestionReceipts;
    let mut mcp_receipts = QuestionReceipts::default();
    let mut handle_event = |mut event,
                            resolved: &mut std::collections::HashSet<String>,
                            receipts: &mut QuestionReceipts| {
        if control.gemini_questions.is_some() {
            if let Some((id, card)) = receipts.observe(&mut event) {
                if let Some(host) = approvals {
                    state
                        .chat_interactions()
                        .remember_answered_ask_user(host.run_id, id, card);
                }
            }
        }
        match event {
            UnifiedAgentEvent::SlashCommands { commands } => {
                control.slash_commands.replace(commands);
                return;
            }
            UnifiedAgentEvent::InteractionResolved { interaction_id } => {
                resolved.insert(interaction_id.clone());
                if let Some(host) = approvals {
                    host.forget(&[interaction_id]);
                }
                return;
            }
            UnifiedAgentEvent::BackgroundTask {
                ref task_id,
                ref status,
                ref kind,
                ref description,
                ref summary,
                ..
            } => state
                .external_background_tasks()
                .upsert_external_background_task(
                    conversation_id,
                    &identity,
                    task_id,
                    status,
                    kind.as_deref(),
                    description.as_deref(),
                    summary.as_deref(),
                ),
            _ => {}
        }
        emit(event, actor_id);
    };

    let mut done_rx = done_rx;
    let mut events_open = true;
    let mut cancel_sent = false;
    let outcome = loop {
        tokio::select! {
            biased;
            result = &mut done_rx => {
                // Invariant (A4): the actor sends every `event` before `done`, and mpsc preserves
                // order, so all remaining events are already queued — drain them before returning.
                while let Ok(event) = events_rx.try_recv() {
                    handle_event(event, &mut resolved_interactions, &mut mcp_receipts);
                }
                break result.unwrap_or_else(|_| {
                    delivery.mark_possibly_sent();
                    Err("session actor dropped".to_string())
                });
            }
            maybe_event = events_rx.recv(), if events_open => {
                match maybe_event {
                    Some(event) => handle_event(event, &mut resolved_interactions, &mut mcp_receipts),
                    None => events_open = false,
                }
            }
            Some(request) = async { mcp_questions.as_mut()?.recv().await }, if mcp_questions.is_some() => {
                if let Some(host) = approvals {
                    let id = Uuid::new_v4().to_string();
                    pending_approvals.ids.push(id.clone());
                    mcp_answers.push(host.answer_mcp_question(id, request));
                }
            }
            Some(answer) = mcp_answers.next(), if !mcp_answers.is_empty() => {
                mcp_receipts.deliver(answer);
            }
            // 会话侧送来一条「这个工具能用吗」⇒ 复用内置 agent 那条审批链路去问用户
            // （typed approval event + `chat_confirm_tool_call` 命令 + 同一张挂起表），
            // 不另建一套 UI（spec 第 2 条）。
            Some(ask) = async {
                match ask_rx.as_mut() {
                    Some(rx) => rx.recv().await,
                    None => None,
                }
            }, if ask_rx.is_some() => {
                if let Some(host) = approvals {
                    if resolved_interactions.contains(&ask.interaction_id) { continue; }
                    pending_approvals.ids.push(ask.interaction_id.clone());
                    in_flight.push(async move {
                        let mut question = None;
                        let decision = host.ask(ask, |record| {
                            question = record.structured_content.map(|card| UnifiedAgentEvent::QuestionResolved {
                                id: record.id, name: record.name, card,
                            });
                        }).await;
                        (decision, question)
                    });
                }
            }
            // 用户答了 ⇒ 把答复送回会话，由它写 `control_response`。
            Some((decision, question)) = in_flight.next(), if !in_flight.is_empty() => {
                if let Some(question) = question {
                    handle_event(question, &mut resolved_interactions, &mut mcp_receipts);
                }
                if let Some(tx) = decision_tx.as_ref() {
                    let _: Result<_, _> = tx.send(decision).await;
                }
            }
            _ = tokio::time::sleep(std::time::Duration::from_millis(200)) => {}
        }
        if !cancel_sent && cancel() {
            cancel_sent = true;
            let _ = control.send(SessionCommand::Cancel).await;
        }
    };
    // 未消费的答复对应的询问已经被会话侧拒掉了，丢弃即可。
    drop(decision_tx);
    // The agent may disconnect after receiving the answer but before publishing its tool result.
    // Keep that card using its local ID. Normal replies have already claimed their receipt.
    if let Some(host) = approvals {
        for (id, card) in mcp_receipts.unclaimed() {
            emit(
                UnifiedAgentEvent::ToolUse {
                    id: id.clone(),
                    name: "ask_user".into(),
                    input: card.clone(),
                },
                actor_id,
            );
            state
                .chat_interactions()
                .remember_answered_ask_user(host.run_id, id.clone(), card);
            emit(
                UnifiedAgentEvent::ToolResult {
                    tool_use_id: id,
                    content: String::new(),
                    structured_content: None,
                    is_error: false,
                },
                actor_id,
            );
        }
    }
    outcome
}

/// 批准计划后把 claude 切到的档位 —— **仅当前端没给**（老 UI / 「总是允许」直通）时的兜底。
///
/// `acceptEdits` 而不是 `bypassPermissions`：批了计划的意思是「这些改动我同意」，不是
/// 「以后任何命令都别问我」。正常路径下这一档由用户在卡片上三选一决定
/// （见 `Chat.tsx` 的 `PLAN_APPROVAL_ACTIONS`）。
const PLAN_APPROVED_PERMISSION_MODE: &str = "acceptEdits";

struct PendingApprovals<F: Fn(&[String])> {
    ids: Vec<String>,
    forget: F,
}

impl<F: Fn(&[String])> Drop for PendingApprovals<F> {
    fn drop(&mut self) {
        (self.forget)(&self.ids);
    }
}

/// 「批准并自动放行」那一档的值。与 `providers::claude::DEFAULT_PERMISSION_MODE` 同值，
/// 但语义不同（那个是「新会话的默认档」，这个是「计划批准后要不要继续弹卡」的判据）。
const FULL_ACCESS_PERMISSION_MODE: &str = "bypassPermissions";

fn should_auto_allow_external_tools(
    def: &RuntimeAgentDef,
    args: &[String],
    sandbox: Option<&str>,
) -> bool {
    permission_mode_from_args(args)
        .is_some_and(crate::external_agents::providers::claude::claude_mode_auto_allows_tools)
        || (matches!(def.run.approval, ApprovalStrategy::GrokAlwaysApprove)
            && args.iter().any(|arg| arg == "--always-approve"))
        || crate::external_agents::ask_user::auto_allow_ordinary_tools(def.id)
        || (matches!(
            def.stream_format,
            StreamFormat::AcpJsonRpc | StreamFormat::AntigravityAcp
        ) && def.delegation.is_unrestricted(sandbox))
}

pub(crate) struct ApprovalHost<'a> {
    app: &'a AppHandle,
    state: &'a AppState,
    conversation_id: &'a str,
    run_id: &'a str,
    generation: u64,
    /// 用来找 `ask_user::codec_for`。问用户按 agent 分发，不按折叠后的工具名
    /// （`AskUserQuestion` 和 `ask_user_question` 折叠后一样）。
    agent_id: &'a str,
    bot_id: Option<&'a str>,
    /// 普通工具就地放行、不弹卡（「完全」档；见 `claude_mode_auto_allows_tools`）。
    /// 这一档接上询问通道**只为了**问用户 / 计划卡，不是为了开始审批。
    ///
    /// 可变（`AtomicBool`）是因为用户可以在**轮中**用「批准并自动放行」把整轮切进这一档。
    auto_allow_tools: std::sync::atomic::AtomicBool,
    /// 当前会话实际注入的第一方 `Kivio-server` 工具集合（未注入或 WSL 时为空，严禁自动放行）。
    kivio_mcp_tools: std::sync::Arc<parking_lot::RwLock<HashSet<String>>>,
}

fn external_approval_tool(
    ask: &crate::external_agents::session::live::ApprovalAsk,
) -> crate::mcp::ChatToolDefinition {
    let raw = ask.tool_name.trim();
    let qualified = raw
        .strip_prefix("mcp__")
        .and_then(|name| name.split_once("__"));
    let form = || {
        let field = |keys: &[&str]| {
            keys.iter().find_map(|key| {
                ask.input
                    .get(key)
                    .or_else(|| ask.input.get("_meta").and_then(|meta| meta.get(key)))
                    .and_then(serde_json::Value::as_str)
            })
        };
        field(&["serverId", "serverName", "server_name", "mcp_server_name"]).zip(field(&[
            "toolName",
            "tool_name",
            "name",
        ]))
    };
    let qualified = qualified.or_else(|| {
        (raw == crate::external_agents::session::MCP_TOOL_APPROVAL)
            .then(form)
            .flatten()
    });
    let lower = raw.to_ascii_lowercase();
    let (source, server, name) = if let Some((server, tool)) = qualified {
        (
            "mcp",
            (server != crate::app_mcp::SERVER_NAME).then(|| server.to_owned()),
            tool.to_owned(),
        )
    } else if ask.input["kind"] == "execute"
        || matches!(lower.as_str(), "bash" | "run_command" | "terminal")
    {
        ("native", None, "bash".to_owned())
    } else if matches!(lower.as_str(), "read" | "write" | "edit" | "grep" | "glob") {
        ("native", None, lower)
    } else {
        ("external_cli", None, lower)
    };
    let sensitive = source != "native" || !matches!(name.as_str(), "read" | "grep" | "glob");
    crate::mcp::ChatToolDefinition {
        id: raw.to_owned(),
        name,
        description: String::new(),
        source: source.into(),
        server_id: server,
        server_name: None,
        input_schema: serde_json::Value::Null,
        sensitive,
        annotations: None,
        output_schema: None,
    }
}

impl ApprovalHost<'_> {
    fn tool_record(id: &str, name: &str, input: &serde_json::Value) -> ToolCallRecord {
        ToolCallRecord {
            id: id.to_string(),
            name: name.to_string(),
            source: "external_cli".to_string(),
            server_id: None,
            arguments: serde_json::to_string(input).unwrap_or_else(|_| "{}".to_string()),
            status: ToolCallStatus::Running,
            result_preview: None,
            error: None,
            duration_ms: None,
            started_at: None,
            completed_at: None,
            round: 1,
            sensitive: true,
            artifacts: vec![],
            trace_id: None,
            span_id: None,
            structured_content: None,
        }
    }

    async fn answer_mcp_question(
        &self,
        id: String,
        request: crate::app_mcp::gemini_questions::Question,
    ) -> crate::app_mcp::gemini_questions::Answer {
        let crate::app_mcp::gemini_questions::Question { prompt, mut reply } = request;
        let record = Self::tool_record(&id, "ask_user", &serde_json::json!(prompt));
        let answer = tokio::select! {
            answer = crate::chat::commands::interaction::request_user_response(
                self.app, self.state, self.conversation_id, self.run_id, self.generation, &record, &id, prompt.clone(),
            ) => answer,
            _ = reply.closed() => {
                self.forget(std::slice::from_ref(&id));
                crate::chat::ask_user::cancelled_response()
            },
        };
        crate::app_mcp::gemini_questions::Answer {
            id,
            card: crate::chat::ask_user::structured_content(
                &prompt,
                &answer.phase,
                &answer.answers,
            ),
            response: answer,
            reply,
        }
    }

    /// 用户点停止 / 通道断开时 `request_tool_approval` 返回 false 并清掉挂起条目
    /// —— **默认拒**。不设墙钟超时：60s 会把晚到的「允许」变成 Codex 的
    /// `Rejected("rejected by user")`，原生 CLI 不会这样。
    async fn ask(
        &self,
        ask: crate::external_agents::session::live::ApprovalAsk,
        on_answer: impl FnOnce(ToolCallRecord),
    ) -> crate::external_agents::session::live::ApprovalDecision {
        // 复用 `ToolCallRecord` 作为审批卡的载体：`request_tool_approval` 的入参就是它，
        // 而它的 `format_tool_approval_summary` 已经会把 claude 的 `Write`/`file_path`
        // 摘成人看得懂的一两行。只填审批需要的字段，其余留默认。
        let record = Self::tool_record(&ask.tool_call_id, &ask.tool_name, &ask.input);
        // 问用户不是「要不要放行这个工具」，而是 CLI 在问用户一个问题。
        // 官方答法走各 CLI 自己的线（claude: 同一条 `can_use_tool` 回
        // `allow + updatedInput`；dsh: `session/ask` 回 `{ answers }`），
        // 卡片是 Kivio 已有的那张 —— 不该为每条 CLI 再造一套（spec 第 2 条）。
        if let Some(codec) =
            crate::external_agents::ask_user::codec_for(self.agent_id, &ask.tool_name)
        {
            if let Some(prompt) = (codec.parse)(&ask.input) {
                return self
                    .present_ask_user(&ask, record, prompt, on_answer, |prompt, answered| {
                        (codec.encode)(&ask.input, prompt, answered)
                    })
                    .await;
            }
            // claude 的 URL 模式 elicitation（2.1.287：MCP 服务器要用户去浏览器登录）。
            // 表单卡装不下它：问一句「打开链接？」，同意就用系统浏览器打开并回 accept
            // （MCP 规范：accept 表示用户同意前往，完成与否由服务器自己的回调确认）。
            if let Some(url) = claude_elicitation_url(self.agent_id, &ask) {
                let mut record = record;
                record.name = "open_url".to_string();
                record.arguments = serde_json::json!({
                    "url": url,
                    "server": ask.input.get("mcp_server_name"),
                    "reason": ask.input.get("message"),
                })
                .to_string();
                let approved = crate::chat::commands::interaction::request_tool_approval(
                    self.app,
                    self.state,
                    self.conversation_id,
                    self.run_id,
                    self.generation,
                    &record,
                    &ask.interaction_id,
                )
                .await;
                let opened = approved && {
                    use tauri_plugin_shell::ShellExt;
                    #[allow(deprecated)]
                    let result = self.app.shell().open(&url, None);
                    result.is_ok()
                };
                return crate::external_agents::session::live::ApprovalDecision {
                    interaction_id: ask.interaction_id,
                    approved: opened,
                    updated_input: opened.then(|| serde_json::json!({ "action": "accept" })),
                    set_permission_mode: None,
                    updated_permissions: None,
                    always: false,
                };
            }
            if matches!(
                codec.unknown_shape,
                crate::external_agents::ask_user::UnknownAskShape::Reject
            ) {
                // 形状不认识：回拒。退审批卡没有意义（这条 CLI 等的不是 allow/deny）。
                return crate::external_agents::session::live::ApprovalDecision {
                    interaction_id: ask.interaction_id,
                    approved: false,
                    updated_input: None,
                    set_permission_mode: None,
                    updated_permissions: None,
                    always: false,
                };
            }
            // FallbackApproval：退回普通审批卡，别静默吞掉这次询问。
        }
        // `ExitPlanMode` = 「计划写完了，批准我照着做」。走普通审批卡（卡片上就是计划正文，
        // 见 `format_tool_approval_summary`），但批准时**必须额外切档位** —— CLI 不会因为这次
        // `allow` 自己离开计划档，不切的话它下一句 `Edit` 又被挡回来，用户点了「批准」却什么
        // 都没发生。目标档位取 `acceptEdits`（paseo 同款默认：批了计划就别再为每次编辑弹卡）。
        //
        // 这一条**排在 `auto_allow_tools` 之前**：批准一个计划是真正的用户决定，
        // 「完全」档也不该替他点头。
        //
        // ponytail: 只切**本次会话**的档位，不改会话配置里的 `external_sandbox`
        // （底栏胶囊仍显示「计划」）。够用是因为常驻会话不会因此重启；进程真的重启时会退回
        // 计划档、需要重新批准。要让胶囊跟着变，得在跑轮途中改会话配置 —— 那是另一件事。
        if crate::external_agents::session::claude_stream::is_exit_plan_mode(&ask.tool_name) {
            let outcome = crate::chat::commands::interaction::request_tool_approval_outcome(
                self.app,
                self.state,
                self.conversation_id,
                self.run_id,
                self.generation,
                &record,
                &ask.interaction_id,
            )
            .await;
            let mode = outcome.approved.then(|| {
                outcome
                    .permission_mode
                    .clone()
                    .unwrap_or_else(|| PLAN_APPROVED_PERMISSION_MODE.to_string())
            });
            // 「批准并自动放行」= 这一轮剩下的工具也别再弹卡了。`auto_allow_tools` 是开轮时
            // 从 argv 读的（那时还是计划档），不就地翻掉的话用户选了「自动放行」却还要一个个
            // 点 —— 正是他刚刚选的那一档要消灭的东西。
            if mode.as_deref() == Some(FULL_ACCESS_PERMISSION_MODE) {
                self.auto_allow_tools
                    .store(true, std::sync::atomic::Ordering::Relaxed);
            }
            return crate::external_agents::session::live::ApprovalDecision {
                interaction_id: ask.interaction_id,
                approved: outcome.approved,
                updated_input: None,
                set_permission_mode: mode,
                updated_permissions: None,
                always: false,
            };
        }
        // `EnterPlanMode` = claude 自己要求「先探索、出方案，别急着改」。**放行就够** ——
        // 它的实现里自己就把会话切进了计划档，宿主不用发切档帧（与 `ExitPlanMode` 不对称，
        // 见 `claude_stream::is_enter_plan_mode`）。
        //
        // 同样排在 `auto_allow_tools` 之前：把一次生成中途变成只读是用户的决定，
        // 「完全」档也不该替他点头。底栏胶囊由前端在批准后写成「计划」（同计划批准那条路）。
        if crate::external_agents::session::claude_stream::is_enter_plan_mode(&ask.tool_name) {
            let approved = crate::chat::commands::interaction::request_tool_approval(
                self.app,
                self.state,
                self.conversation_id,
                self.run_id,
                self.generation,
                &record,
                &ask.interaction_id,
            )
            .await;
            return crate::external_agents::session::live::ApprovalDecision {
                interaction_id: ask.interaction_id,
                approved,
                updated_input: None,
                set_permission_mode: None,
                updated_permissions: None,
                always: false,
            };
        }
        // 第一方 Kivio-server MCP 工具仅在当前会话实际注入且属于获准工具集时自动放行，不因权限档位弹出确认卡。
        if !ask.requires_user_interaction {
            let is_granted_kivio = {
                let granted = self.kivio_mcp_tools.read();
                crate::app_mcp::kivio_server_tool_name(&ask.tool_name)
                    .is_some_and(|tool| granted.contains(tool))
                    || (ask.tool_name == crate::external_agents::session::MCP_TOOL_APPROVAL
                        && crate::app_mcp::is_granted_kivio_mcp_approval_params(
                            &ask.input, &granted,
                        ))
            };
            if is_granted_kivio {
                return crate::external_agents::session::live::ApprovalDecision {
                    interaction_id: ask.interaction_id,
                    approved: true,
                    updated_input: None,
                    set_permission_mode: None,
                    updated_permissions: None,
                    always: false,
                };
            }
        }
        let can_remember = ask.tool_name != crate::external_agents::session::MCP_TOOL_APPROVAL
            && !ask.requires_manual_approval
            && ask.tool_name != "request_permissions";
        // Some CLIs host part of their own tool policy. Apply Bot rules to the
        // calls for which the protocol actually sends an approval request.
        if let Some(bot) = self
            .bot_id
            .and_then(|id| crate::bots::try_service(self.app)?.store.get_bot(id).ok())
        {
            let definition = external_approval_tool(&ask);
            let input = ask
                .input
                .get("rawInput")
                .or_else(|| ask.input.get("args"))
                .unwrap_or(&ask.input);
            let (irreversible, allowed) = crate::chat::tool_runtime::bot_tool_approval(
                Some(&bot.tool_policy),
                &definition,
                input,
            );
            let settings = self.state.settings_read().clone();
            let policy = bot
                .tool_policy
                .effective_approval(&settings.chat_tools.approval_policy);
            let approved = if !irreversible
                && ask.tool_name != "request_permissions"
                && !ask.requires_manual_approval
                && !ask.requires_user_interaction
                && (allowed
                    || !crate::chat::tool_runtime::tool_requires_approval_for_policy(
                        policy,
                        &definition,
                    )) {
                true
            } else {
                let signature = crate::chat::tool_runtime::tool_signature(
                    &definition.source,
                    definition.server_id.as_deref(),
                    &definition.name,
                );
                crate::chat::commands::interaction::request_bot_tool_approval(
                    self.app,
                    self.state,
                    self.conversation_id,
                    self.run_id,
                    self.generation,
                    &record,
                    &ask.interaction_id,
                    &bot.id,
                    signature.as_deref().filter(|_| can_remember),
                    irreversible,
                )
                .await
            };
            return crate::external_agents::session::live::ApprovalDecision {
                interaction_id: ask.interaction_id,
                approved,
                updated_input: None,
                set_permission_mode: None,
                updated_permissions: None,
                always: false,
            };
        }
        // 「完全」档：通道之所以接上只为了上面那两张卡，普通工具原地放行。
        // 少了这一条，选了「全自动放行」的用户会突然开始每个工具都被问一次。
        // 例外是 CLI 标了必须人工确认的安全检查（危险 `rm` 等）：bypass 下 CLI 仍然问，
        // 正是要等一个人，宿主替他点「允许」就把这道保护拆了。
        if !ask.requires_manual_approval
            && !ask.requires_user_interaction
            && ask.tool_name != "request_permissions"
            && self
                .auto_allow_tools
                .load(std::sync::atomic::Ordering::Relaxed)
        {
            return crate::external_agents::session::live::ApprovalDecision {
                interaction_id: ask.interaction_id,
                approved: true,
                updated_input: None,
                set_permission_mode: None,
                updated_permissions: None,
                always: false,
            };
        }
        // A generic approval form has no stable per-tool grant key.
        let outcome = crate::chat::commands::interaction::request_scoped_tool_approval(
            self.app,
            self.state,
            self.conversation_id,
            self.run_id,
            self.generation,
            &record,
            &ask.interaction_id,
            can_remember,
        )
        .await;
        // 「总是允许」也告诉 claude 自己（t3code 同款），否则它在本会话里照样每次都来问，
        // 只是被 Kivio 这侧的 always-allow 静默放行。
        let updated_permissions = (outcome.approved && outcome.always && self.agent_id == "claude")
            .then(|| {
                crate::external_agents::session::claude_stream::session_permission_updates(
                    &ask.tool_name,
                    ask.permission_suggestions.as_ref(),
                )
            });
        crate::external_agents::session::live::ApprovalDecision {
            interaction_id: ask.interaction_id,
            approved: outcome.approved,
            updated_input: None,
            set_permission_mode: None,
            updated_permissions,
            always: outcome.approved && outcome.always,
        }
    }

    /// 弹 Kivio 已有的问用户卡，答完补发带答案的工具记录并落盘。
    ///
    /// 答完把**带答案**的记录补发一次，消息流里才留得下「问了什么 + 选了什么」。
    /// 少了这一步，那条工具卡的载荷永远停在「等待作答」，而 CLI 随后回的
    /// `tool_result` 又不带结构化内容 ⇒ 看着像「答完什么都没留下」。
    /// 内置 agent 那条路早就这么做了（`agent/execute.rs` 的 ask_user 分支）。
    /// 由调用方在放行 CLI 前把公开答复写入本轮或后台子代理所属的历史记录。
    async fn present_ask_user(
        &self,
        ask: &crate::external_agents::session::live::ApprovalAsk,
        record: ToolCallRecord,
        prompt: crate::chat::ask_user::AskUserPromptPayload,
        on_answer: impl FnOnce(ToolCallRecord),
        encode: impl FnOnce(
            &crate::chat::ask_user::AskUserPromptPayload,
            &crate::chat::ask_user::AskUserResponseResult,
        ) -> serde_json::Value,
    ) -> crate::external_agents::session::live::ApprovalDecision {
        let answered = crate::chat::commands::interaction::request_user_response(
            self.app,
            self.state,
            self.conversation_id,
            self.run_id,
            self.generation,
            &record,
            &ask.interaction_id,
            prompt.clone(),
        )
        .await;
        let mut answered_record = record;
        answered_record.status = ToolCallStatus::Success;
        answered_record.completed_at = Some(chrono::Local::now().timestamp());
        answered_record.sensitive = false;
        answered_record.structured_content = Some(crate::chat::ask_user::structured_content(
            &prompt,
            &answered.phase,
            &answered.answers,
        ));
        on_answer(answered_record);
        let approved = answered.phase == crate::chat::ask_user::ASK_USER_PHASE_ANSWERED;
        crate::external_agents::session::live::ApprovalDecision {
            interaction_id: ask.interaction_id.clone(),
            approved,
            updated_input: approved.then(|| encode(&prompt, &answered)),
            set_permission_mode: None,
            updated_permissions: None,
            always: false,
        }
    }

    /// 扫掉本轮问过的挂起条目。异常出口（EOF / 硬 Close）下 `ask` 的 future 会被直接丢弃，
    /// 它没机会自己清理，不扫就在这张进程级的表里永久留一条。
    ///
    /// **同时要撤掉前端卡片**：`request_tool_approval` 只在自己的超时 / 取消分支里发撤回，
    /// 而 future 被丢弃时那两条分支根本不执行。少了这一手，卡片会留在屏幕上，用户点
    /// 「允许」是静默空操作（挂起条目已经被下面删掉了）—— 正是撤回事件本来要消灭的那个现象。
    fn forget(&self, interaction_ids: &[String]) {
        if interaction_ids.is_empty() {
            return;
        }
        self.state
            .chat_interactions()
            .forget_tool_interactions(interaction_ids);
        for id in interaction_ids {
            crate::chat::commands::interaction::withdraw_tool_confirm(self.app, id);
            crate::chat::protocol::resolve_user_prompt(self.app, self.run_id, id);
        }
    }
}

pub(super) fn persistent_protocol_tag(protocol: StreamFormat) -> &'static str {
    match protocol {
        StreamFormat::ClaudeStreamJson => "claude_stream_json",
        StreamFormat::CodexAppServer => "codex_app_server",
        StreamFormat::AcpJsonRpc => "acp_json_rpc",
        StreamFormat::PiRpc => "pi_rpc",
        StreamFormat::DshJsonRpc => "dsh_json_rpc",
        StreamFormat::AntigravityAcp => "antigravity_acp",
    }
}

/// 一次「建立常驻会话」的产物。
///
/// `child_pid` 是纯元数据（写进注册表条目供诊断 / 判定「两轮是不是同一个进程」），
/// 任何关停路径都走 actor 的 `Close`，绝不按 pid 杀。
struct PersistentConnection {
    supports_load: bool,
    control: crate::external_agents::session::live::SessionControl,
    native_id: String,
    resumed: bool,
    child_pid: Option<u32>,
    chat_credential: Option<crate::app_mcp::McpCredential>,
}

impl PersistentConnection {
    fn identified(self, identity: &crate::external_agents::session::live::SessionIdentity) -> Self {
        identity.bind(&self.control);
        self
    }
}

/// claude 轮间空闲读的副作用旁路：会话层没有（也不该有）`AppHandle`，
/// 这里把「upsert 注册表 / 追加唤醒消息」包成闭包递给 actor。轮内的同名任务事件走
/// `apply_unified_event` 的正常事件流，两条路对同一注册表做幂等 upsert。
fn background_task_sink(
    app: &AppHandle,
    conversation_id: &str,
    identity: crate::external_agents::session::live::SessionIdentity,
) -> crate::external_agents::session::claude_stream::BackgroundTaskSink {
    use crate::external_agents::session::claude_stream::IdleSideEffect;
    let cards = subagent_card_queue(app, conversation_id, &identity);
    let app = app.clone();
    let conversation_id = conversation_id.to_string();
    std::sync::Arc::new(move |effect| {
        app.state::<AppState>()
            .external_live_sessions()
            .with_current(&conversation_id, &identity, || match effect {
                IdleSideEffect::Task(UnifiedAgentEvent::BackgroundTask {
                    task_id,
                    status,
                    kind,
                    description,
                    summary,
                    tool_use_id,
                }) => {
                    app.state::<AppState>()
                        .external_background_tasks()
                        .upsert_external_background_task(
                            &conversation_id,
                            &identity,
                            &task_id,
                            &status,
                            kind.as_deref(),
                            description.as_deref(),
                            summary.as_deref(),
                        );
                    // 后台子代理常在派出它的那轮结束后才跑完：把结果写回那张卡。
                    if let Some(tool_use_id) = tool_use_id {
                        update_subagent_card_between_turns(
                            &cards,
                            SubagentCardKey::LaunchedBy(tool_use_id),
                            status,
                            summary,
                        );
                    }
                }
                IdleSideEffect::Task(_) => {}
                // sink 是同步闭包，持久化是 async —— 甩给运行时，失败只打日志（唤醒消息
                // 是锦上添花，不能因为它把会话 actor 拖死）。
                IdleSideEffect::WakeMessage { text, model, usage } => {
                    let app = app.clone();
                    let conversation_id = conversation_id.clone();
                    let identity = identity.clone();
                    tauri::async_runtime::spawn(async move {
                        append_wake_turn_message(
                            app,
                            conversation_id,
                            text,
                            model,
                            usage,
                            identity,
                        )
                        .await;
                    });
                }
            });
    })
}

fn dsh_idle_sink(
    app: &AppHandle,
    conversation_id: &str,
    identity: crate::external_agents::session::live::SessionIdentity,
) -> crate::external_agents::session::dsh_jsonrpc::DshIdleSink {
    use crate::external_agents::session::dsh_jsonrpc::DshIdleEffect;
    let cards = subagent_card_queue(app, conversation_id, &identity);
    let app = app.clone();
    let conversation_id = conversation_id.to_string();
    std::sync::Arc::new(move |effect| {
        app.state::<AppState>()
            .external_live_sessions()
            .with_current(&conversation_id, &identity, || match effect {
                DshIdleEffect::Event(event) => {
                    apply_idle_external_event(&app, &conversation_id, event, &identity, &cards)
                }
                DshIdleEffect::Wake { text, model, usage } => {
                    let app = app.clone();
                    let conversation_id = conversation_id.clone();
                    let identity = identity.clone();
                    tauri::async_runtime::spawn(async move {
                        append_wake_turn_message(
                            app,
                            conversation_id,
                            text,
                            model,
                            usage,
                            identity,
                        )
                        .await;
                    });
                }
            });
    })
}

fn dsh_idle_approvals_for(
    protocol: StreamFormat,
    app: &AppHandle,
    conversation_id: &str,
    identity: crate::external_agents::session::live::SessionIdentity,
) -> Option<crate::external_agents::session::live::ApprovalBridge> {
    matches!(protocol, StreamFormat::DshJsonRpc)
        .then(|| spawn_dsh_idle_approval_bridge(app, conversation_id, identity))
}

fn spawn_dsh_idle_approval_bridge(
    app: &AppHandle,
    conversation_id: &str,
    identity: crate::external_agents::session::live::SessionIdentity,
) -> crate::external_agents::session::live::ApprovalBridge {
    use crate::external_agents::session::live::{ApprovalAsk, ApprovalBridge, ApprovalDecision};
    let (request_tx, mut request_rx) = tokio::sync::mpsc::channel::<ApprovalAsk>(8);
    let (decision_tx, decision_rx) = tokio::sync::mpsc::channel::<ApprovalDecision>(8);
    let app = app.clone();
    let conversation_id = conversation_id.to_string();
    tauri::async_runtime::spawn(async move {
        while let Some(ask) = request_rx.recv().await {
            let decision =
                present_dsh_idle_ask(app.clone(), conversation_id.clone(), ask, identity.clone())
                    .await;
            if decision_tx.send(decision).await.is_err() {
                break;
            }
        }
    });
    ApprovalBridge {
        requests: request_tx,
        decisions: decision_rx,
    }
}

/// 父轮已经结束后，后台子代理仍可能 `session/ask`。`request_user_response` 在
/// generation 已失效时会立刻当取消，所以这里开一条新的可取消 generation，并落一条
/// 助手工具卡，让问用户 UI 有挂载点。
async fn present_dsh_idle_ask(
    app: AppHandle,
    conversation_id: String,
    ask: crate::external_agents::session::live::ApprovalAsk,
    identity: crate::external_agents::session::live::SessionIdentity,
) -> crate::external_agents::session::live::ApprovalDecision {
    let state = app.state::<AppState>();
    let generation = state.chat_runtime().begin_generation(&conversation_id);
    let run_id = format!("dsh-ask-{}", Uuid::new_v4());
    let _generation_guard = crate::chat::commands::ChatReplyGuard::try_new(
        &state,
        &conversation_id,
        &run_id,
        generation,
    );
    let message_id = format!("msg_{}", Uuid::new_v4());
    let tool_call_id = ask.tool_call_id.clone();
    let arguments = serde_json::to_string(&ask.input).unwrap_or_else(|_| "{}".to_string());
    let persisted = persist_dsh_idle_ask_message(
        &app,
        &conversation_id,
        &message_id,
        &ask.tool_call_id,
        &ask.tool_name,
        &arguments,
        &identity,
    )
    .await;
    if let Some(revision) = persisted {
        state
            .external_live_sessions()
            .with_current(&conversation_id, &identity, || {
                crate::chat::protocol::register_run(
                    &app,
                    &conversation_id,
                    &run_id,
                    &message_id,
                    revision.saturating_sub(1),
                );
            });
    }
    let host = ApprovalHost {
        app: &app,
        state: &*state,
        conversation_id: &conversation_id,
        run_id: &run_id,
        generation,
        agent_id: "dsh",
        bot_id: None,
        auto_allow_tools: std::sync::atomic::AtomicBool::new(true),
        kivio_mcp_tools: std::sync::Arc::new(parking_lot::RwLock::new(HashSet::new())),
    };
    let denied = crate::external_agents::session::live::ApprovalDecision {
        interaction_id: ask.interaction_id.clone(),
        approved: false,
        updated_input: None,
        set_permission_mode: None,
        updated_permissions: None,
        always: false,
    };
    let _pending_approval = PendingApprovals {
        ids: vec![ask.interaction_id.clone()],
        forget: |ids: &[String]| host.forget(ids),
    };
    let current = state
        .external_live_sessions()
        .is_identity_current(&conversation_id, &identity);
    let mut answered_card = None;
    let decision = if persisted.is_some() && current {
        tokio::select! {
            biased;
            _ = identity.closed() => denied,
            decision = host.ask(ask, |record| {
                emit_chat_tool_record(&app, &run_id, &record);
                answered_card = record.structured_content;
            }) => decision,
        }
    } else {
        denied
    };
    if let Some(mut revision) = persisted {
        if let Some(content) = answered_card {
            match crate::chat::repository::repository(&app)
                .mutate(&app, &conversation_id, |conversation| {
                    let record = conversation
                        .messages
                        .iter_mut()
                        .find(|message| message.id == message_id)
                        .and_then(|message| {
                            message
                                .tool_calls
                                .iter_mut()
                                .find(|record| record.id == tool_call_id)
                        })
                        .ok_or_else(|| "dsh idle question no longer exists".to_string())?;
                    record.status = ToolCallStatus::Success;
                    record.completed_at = Some(Local::now().timestamp());
                    record.sensitive = false;
                    record.structured_content = Some(content);
                    Ok(())
                })
                .await
            {
                Ok(conversation) => revision = conversation.revision,
                Err(err) => eprintln!("[external-agent] dsh idle answer persist failed: {err:?}"),
            }
        }
        crate::chat::protocol::finish_run(&app, &run_id, "done", "", revision);
    }
    decision
}

async fn persist_dsh_idle_ask_message(
    app: &AppHandle,
    conversation_id: &str,
    message_id: &str,
    tool_call_id: &str,
    tool_name: &str,
    arguments: &str,
    identity: &crate::external_agents::session::live::SessionIdentity,
) -> Option<u64> {
    let message: crate::chat::types::ChatMessage = match serde_json::from_value(serde_json::json!({
        "id": message_id,
        "role": "assistant",
        "content": "",
        "tool_calls": [{
            "id": tool_call_id,
            "name": tool_name,
            "source": "external_cli",
            "arguments": arguments,
            "status": "running",
            "sensitive": true,
            "round": 1
        }],
        "timestamp": Local::now().timestamp(),
    })) {
        Ok(message) => message,
        Err(err) => {
            eprintln!("[external-agent] dsh idle ask message build failed: {err}");
            return None;
        }
    };
    match crate::chat::repository::repository(app)
        .mutate(app, conversation_id, |conversation| {
            app.state::<AppState>()
                .external_live_sessions()
                .with_current(conversation_id, identity, || {
                    conversation.messages.push(message)
                })
                .ok_or_else(|| "external CLI session retired".to_string())
        })
        .await
    {
        Ok(conversation) => Some(conversation.revision),
        Err(err) => {
            eprintln!("[external-agent] dsh idle ask persist failed: {err:?}");
            None
        }
    }
}

fn apply_idle_external_event(
    app: &AppHandle,
    conversation_id: &str,
    event: UnifiedAgentEvent,
    identity: &crate::external_agents::session::live::SessionIdentity,
    cards: &SubagentCardQueue,
) {
    match event {
        UnifiedAgentEvent::BackgroundTask {
            task_id,
            status,
            kind,
            description,
            summary,
            tool_use_id: _,
        } => {
            app.state::<AppState>()
                .external_background_tasks()
                .upsert_external_background_task(
                    conversation_id,
                    identity,
                    &task_id,
                    &status,
                    kind.as_deref(),
                    description.as_deref(),
                    summary.as_deref(),
                );
            update_subagent_card_between_turns(
                cards,
                SubagentCardKey::Task(task_id),
                status,
                summary,
            );
        }
        UnifiedAgentEvent::SubagentProgress {
            task_id,
            status,
            preview,
            steps,
        } => {
            let summary = (status != "running" && !preview.is_empty()).then(|| preview.clone());
            let _ = cards.send((
                SubagentCardKey::Task(task_id),
                SubagentCardUpdate {
                    status,
                    preview,
                    steps,
                    summary,
                },
            ));
        }
        UnifiedAgentEvent::SessionTitle { title } => {
            crate::chat::commands::title::schedule_external_live_title(
                app.clone(),
                conversation_id.to_string(),
                title,
            );
        }
        _ => {}
    }
}

/// 轮间到达的子代理卡更新怎么对应到卡。
enum SubagentCardKey {
    /// dsh / codex / grok：精确匹配任务、派工调用或子会话 id。
    Task(String),
    /// claude：任务帧直接带派出它的 `tool_use_id`，只认这一张卡。
    LaunchedBy(String),
}

impl SubagentCardKey {
    fn id(&self) -> &str {
        match self {
            Self::Task(id) | Self::LaunchedBy(id) => id,
        }
    }

    fn find<'a>(
        &self,
        tool_calls: &'a mut [ToolCallRecord],
        actor_id: Option<&str>,
    ) -> Option<&'a mut ToolCallRecord> {
        match self {
            Self::Task(task_id) => find_dsh_subagent_record(tool_calls, task_id, actor_id),
            Self::LaunchedBy(tool_use_id) => find_launched_subagent_record(tool_calls, tool_use_id),
        }
    }
}

type SubagentCardQueue = tokio::sync::mpsc::UnboundedSender<(SubagentCardKey, SubagentCardUpdate)>;

/// The session actor delivers frames in wire order. A single writer preserves that order
/// across parent-message waits, disk commits and notifications.
fn subagent_card_queue(
    app: &AppHandle,
    conversation_id: &str,
    identity: &crate::external_agents::session::live::SessionIdentity,
) -> SubagentCardQueue {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let app = app.clone();
    let conversation_id = conversation_id.to_owned();
    let identity = identity.clone();
    tauri::async_runtime::spawn(async move {
        while let Some((key, update)) = rx.recv().await {
            persist_subagent_card(&app, &conversation_id, &identity, &key, &update).await;
        }
    });
    tx
}

fn update_subagent_card_between_turns(
    cards: &SubagentCardQueue,
    key: SubagentCardKey,
    status: String,
    summary: Option<String>,
) {
    if status == "running" && summary.is_none() {
        return;
    }
    let update = SubagentCardUpdate {
        status,
        preview: summary.clone().unwrap_or_default(),
        steps: Vec::new(),
        summary,
    };
    let _ = cards.send((key, update));
}

fn emit_live_subagent_progress(
    app: &AppHandle,
    conversation_id: &str,
    actor_id: Uuid,
    key: &SubagentCardKey,
    status: &str,
    preview: String,
    steps: Vec<String>,
) {
    // 带派出工具 id 时前端按工具 id 精确更新；否则按会话 + 任务 id 对卡。
    let (parent_tool_call_id, external_session_id) = match key {
        SubagentCardKey::LaunchedBy(id) => (id.clone(), None),
        SubagentCardKey::Task(_) => (String::new(), Some(actor_id.to_string())),
    };
    crate::chat::protocol::emit_live_run_event(
        app,
        conversation_id,
        crate::chat::protocol::ChatRunEvent::SubagentUpdated {
            parent_tool_call_id,
            external_session_id,
            task_id: key.id().to_string(),
            name: "subagent".to_string(),
            model: None,
            generation: None,
            child_run_id: None,
            progress: None,
            depth: 1,
            status: status.to_string(),
            preview: (!preview.is_empty()).then_some(preview),
            steps,
        },
    );
}

/// 一次子代理卡更新的内容（轮间写回用）。
struct SubagentCardUpdate {
    status: String,
    preview: String,
    steps: Vec<String>,
    summary: Option<String>,
}

/// 等「卡所在的那轮」存完消息的上限。正常只是写盘的几毫秒；超时就放弃，不长期挂着。
const SUBAGENT_CARD_TURN_WAIT: std::time::Duration = std::time::Duration::from_secs(30);

async fn persist_subagent_card(
    app: &AppHandle,
    conversation_id: &str,
    identity: &crate::external_agents::session::live::SessionIdentity,
    key: &SubagentCardKey,
    update: &SubagentCardUpdate,
) {
    let Some(actor_id) = identity.instance_id() else {
        return;
    };
    let state = app.state::<AppState>();
    let runtime = state.chat_runtime();
    // 先记住当前轮次，避免首次查卡后、订阅等待前恰好完成落盘。
    let generations = runtime.active_generation_ids(conversation_id);
    let written = write_subagent_card(app, conversation_id, identity, actor_id, key, update).await;
    if !matches!(written, Ok(false)) {
        if let Err(err) = written {
            eprintln!("[external-agent] persist subagent card failed: {err}");
        }
        return;
    }
    // 轮间读在 CLI 报完「本轮结束」后就开始了，而那一轮的消息（连同这张卡）稍后才落盘。
    // 只等此刻进行中的几轮收尾，再写一次。
    if generations.is_empty() {
        return;
    }
    if tokio::time::timeout(SUBAGENT_CARD_TURN_WAIT, async {
        for generation in generations {
            runtime
                .wait_for_generation_inactive(conversation_id, generation)
                .await;
        }
    })
    .await
    .is_err()
    {
        eprintln!("[external-agent] timed out waiting to persist subagent card");
    }
    if let Err(err) =
        write_subagent_card(app, conversation_id, identity, actor_id, key, update).await
    {
        eprintln!("[external-agent] persist subagent card failed: {err}");
    }
}

/// 把更新写进会话里对应的卡。`Ok(false)` = 还没有这张卡（什么也没写）。
async fn write_subagent_card(
    app: &AppHandle,
    conversation_id: &str,
    identity: &crate::external_agents::session::live::SessionIdentity,
    actor_id: Uuid,
    key: &SubagentCardKey,
    update: &SubagentCardUpdate,
) -> Result<bool, String> {
    let actor = actor_id.to_string();
    let now = Local::now().timestamp();
    let mut found = false;
    let sessions = app.state::<AppState>();
    let sessions = sessions.external_live_sessions();
    let saved = crate::chat::repository::repository(app)
        .mutate_if(app, conversation_id, None, |conversation| {
            sessions
                .with_current(conversation_id, identity, || {
                    let Some(record) = conversation
                        .messages
                        .iter_mut()
                        .rev()
                        .find_map(|message| key.find(&mut message.tool_calls, Some(&actor)))
                    else {
                        return false;
                    };
                    found = true;
                    apply_subagent_card_update(record, key, update, now)
                })
                .ok_or_else(|| "external CLI session retired".to_owned())
        })
        .await
        .map_err(|err| err.to_string())?;
    if saved.is_some() {
        sessions.with_current(conversation_id, identity, || {
            emit_live_subagent_progress(
                app,
                conversation_id,
                actor_id,
                key,
                &update.status,
                update.preview.clone(),
                update.steps.clone(),
            );
        });
    }
    Ok(found)
}

fn apply_subagent_card_update(
    record: &mut ToolCallRecord,
    key: &SubagentCardKey,
    update: &SubagentCardUpdate,
    now: i64,
) -> bool {
    // 异步写回可能乱序，迟到的运行中进度不能覆盖已经保存的终态。
    if update.status == "running"
        && !matches!(
            record.status,
            ToolCallStatus::Pending | ToolCallStatus::Running
        )
    {
        return false;
    }
    if !update.steps.is_empty() || !update.preview.is_empty() {
        merge_subagent_progress(
            record,
            &update.preview,
            &update.steps,
            &update.status,
            key.id(),
        );
    } else {
        attach_child_session_id(record, key.id());
    }
    if update.status != "running" {
        record.status = match update.status.as_str() {
            "failed" => ToolCallStatus::Error,
            "stopped" | "cancelled" => ToolCallStatus::Cancelled,
            _ => ToolCallStatus::Success,
        };
        if let Some(summary) = update.summary.as_ref().filter(|text| !text.is_empty()) {
            record.result_preview = Some(truncate_for_preview(summary, 800));
        }
        record.completed_at = Some(now);
    }
    true
}

/// 把唤醒轮（后台任务完成后 CLI 自起的一轮）的正文落成一条真正的助手消息，
/// 并走标准 run 协议事件让**打开着的窗口实时看到**。
///
/// 合成 run 可行的依据：前端对 `run_started` 的处理是窗口无关的（恢复 / 多窗口场景
/// 本来就要求它渲染「不是自己发起的 run」，见 Chat.tsx 的 onChatStream——不核对
/// 发起方，收到就建流快照），`run_completed` 触发它按 `conversation_revision`
/// 重新拉会话，读到的就是这里持久化的消息。先落盘再发事件：落盘失败时不留幽灵 run。
async fn append_wake_turn_message(
    app: AppHandle,
    conversation_id: String,
    text: String,
    model: Option<String>,
    usage: Option<ModelUsage>,
    identity: crate::external_agents::session::live::SessionIdentity,
) {
    let message_id = format!("msg_{}", Uuid::new_v4());
    // ChatMessage 字段全有 serde 默认值，走最小 JSON 构造（与 repository 单测同款），
    // 免得每加一个字段这里就要跟着改。model/usage 是出处证明：让消息元信息栏显示
    // 真实模型与用量，而不是估算的「~N tokens」。
    let message: crate::chat::types::ChatMessage = match serde_json::from_value(serde_json::json!({
        "id": message_id,
        "role": "assistant",
        "content": text,
        "model": model,
        "usage": usage,
        "timestamp": Local::now().timestamp(),
    })) {
        Ok(message) => message,
        Err(err) => {
            eprintln!("wake-turn message build failed: {err}");
            return;
        }
    };
    let persisted = match crate::chat::repository::repository(&app)
        .mutate(&app, &conversation_id, |conversation| {
            app.state::<AppState>()
                .external_live_sessions()
                .with_current(&conversation_id, &identity, || {
                    conversation.messages.push(message)
                })
                .ok_or_else(|| "external CLI session retired".to_string())
        })
        .await
    {
        Ok(conversation) => conversation,
        Err(err) => {
            eprintln!("wake-turn message persist failed: {err:?}");
            return;
        }
    };
    let run_id = format!("ext-wake-{}", Uuid::new_v4());
    let state = app.state::<AppState>();
    state
        .external_live_sessions()
        .with_current(&conversation_id, &identity, || {
            crate::chat::protocol::register_run(
                &app,
                &conversation_id,
                &run_id,
                &message_id,
                persisted.revision.saturating_sub(1),
            );
            crate::chat::protocol::emit_run_event(
                &app,
                &run_id,
                crate::chat::protocol::ChatRunEvent::TextDelta {
                    delta: text.clone(),
                    segment: None,
                },
            );
            crate::chat::protocol::finish_run(&app, &run_id, "done", &text, persisted.revision);
        });
}

/// Connect (or resume) a persistent protocol session, returning its control channel, native id,
/// and whether a resume actually succeeded. A failed resume does **not** mint a new native id
/// unless the CLI says that session is gone (`is_missing_resume_target`).
///
/// `background_task_sink`：claude 轮间空闲读到的后台任务事件旁路（→ AppState 注册表）。
/// `dsh_idle_sink`：dsh 轮间的任务边沿 + 子代理进度 + 唤醒轮正文。
#[allow(clippy::too_many_arguments)]
async fn connect_persistent_session(
    app: &AppHandle,
    conversation_id: &str,
    agent_id: &str,
    protocol: StreamFormat,
    resolved_bin: &std::path::Path,
    args: &[String],
    cwd: &std::path::Path,
    model: Option<&str>,
    reasoning: Option<&str>,
    sandbox: Option<&str>,
    preset: Option<&str>,
    session_instructions: Option<&str>,
    resume_native: Option<String>,
    additional_directories: &[String],
    // Codex only: after resuming, revert the thread to these visible prompts (see
    // `CODEX_REWIND_UNAVAILABLE`).
    codex_rewind: Option<&[String]>,
) -> Result<PersistentConnection, String> {
    use crate::external_agents::session::acp::{spawn_acp_session_actor, AcpSession};
    use crate::external_agents::session::claude_stream::{
        spawn_claude_stream_session_actor_with_sink, ClaudeStreamJsonSession,
    };
    use crate::external_agents::session::codex_app_server::{
        spawn_codex_session_actor, CodexAppServerSession,
    };
    use crate::external_agents::session::dsh_jsonrpc::{
        spawn_dsh_session_actor_with_sink, DshJsonRpcSession,
    };

    let capture = app
        .state::<AppState>()
        .native_diagnostics()
        .connection(protocol, Some(conversation_id));
    capture
        .scope_spawn(async {
            let identity = crate::external_agents::session::live::SessionIdentity::default();
            let dsh_idle_approvals =
                dsh_idle_approvals_for(protocol, app, conversation_id, identity.clone());
            // WSL loopback may not reach the Windows-hosted MCP server.
            let gemini_questions = get_agent_def(agent_id)
                .filter(|def| use_chat_mcp_questions(def, resolved_bin))
                .map(|_| crate::app_mcp::gemini_questions::GeminiQuestions::default());
            let chat_credential = if matches!(
                protocol,
                StreamFormat::ClaudeStreamJson
                    | StreamFormat::CodexAppServer
                    | StreamFormat::AcpJsonRpc
                    | StreamFormat::AntigravityAcp
                    | StreamFormat::PiRpc
                    | StreamFormat::DshJsonRpc
            ) && !crate::external_agents::wsl::is_wsl_target(resolved_bin)
            {
                use crate::app_mcp::ChatMcpClient;
                let client = match gemini_questions.clone() {
                    Some(questions) => ChatMcpClient::Gemini(questions),
                    None if protocol == StreamFormat::AntigravityAcp => ChatMcpClient::Antigravity,
                    None if protocol == StreamFormat::DshJsonRpc => ChatMcpClient::Dsh,
                    None => ChatMcpClient::Standard,
                };
                Some(crate::app_mcp::issue_chat_credential(app, conversation_id, client).await?)
            } else {
                None
            };
            let mcp = chat_credential
                .as_ref()
                .map(|credential| (credential.url.as_str(), credential.authorization.as_str()));

            match protocol {
                StreamFormat::ClaudeStreamJson => {
                    // claude 的会话 id 走**启动参数**，不像 codex / ACP 在握手 RPC 里传 ——
                    // 所以这里要看/改 argv 而不是传参。
                    //
                    // **参数说了算**：`build_claude_args` 已按 `resolve_agent_resume_context` 放好
                    // `--resume <id>`（续接已有会话）或 `--session-id <new>`（这个对话还没有会话）。
                    // 参数里的会话标记是**本轮的真实决定**；live handle 只是「上一个进程最后报的那个
                    // id」。让 handle 压过参数，会把一个全新对话接到某个旧会话上 —— 用户会在新对话里
                    // 看到别人的上下文。
                    //
                    // （历史：这里曾解释成「换模型要开新会话」。2026-07-29 本机实测 claude 2.1.220
                    // 推翻了那个前提 —— `--resume` 带另一个 `--model` 既切得动模型、也保住上下文，
                    // 所以换模型现在照常续接。优先级本身不变，只是理由换了。见 spec 第 8 / 25 条。）
                    //
                    // live handle 只在参数里**没有**任何会话 flag 时兜底，且必须改写成 `--resume`：
                    // 同一个 id 再 `--session-id` 一次会被 claude 以「id 已存在」拒绝启动。
                    let (mut effective_args, resumed) = if args.iter().any(|arg| arg == "--resume")
                    {
                        (args.to_vec(), true)
                    } else if args.iter().any(|arg| arg == "--session-id") {
                        (args.to_vec(), false)
                    } else if let Some(id) = resume_native
                        .as_deref()
                        .map(str::trim)
                        .filter(|id| !id.is_empty())
                    {
                        (
                            crate::external_agents::providers::claude::claude_args_resuming(
                                args, id,
                            ),
                            true,
                        )
                    } else {
                        (args.to_vec(), false)
                    };
                    let chat_mcp_config = if let Some(credential) = &chat_credential {
                        Some(
                            crate::external_agents::providers::claude::append_chat_mcp_args(
                                &mut effective_args,
                                &credential.url,
                                &credential.authorization,
                            )?,
                        )
                    } else {
                        None
                    };
                    let mut session =
                        ClaudeStreamJsonSession::connect(resolved_bin, &effective_args, cwd)
                            .await?;
                    if let Some(file) = chat_mcp_config {
                        session.hold_chat_mcp_config(
                            file,
                            chat_credential
                                .as_ref()
                                .map(|cred| cred.tool_names())
                                .unwrap_or_default(),
                        );
                    }
                    let id = session.session_id().to_string();
                    let child_pid = session.child_pid();
                    Ok(PersistentConnection {
                        supports_load: true,
                        control: spawn_claude_stream_session_actor_with_sink(
                            session,
                            Some(background_task_sink(app, conversation_id, identity.clone())),
                        ),
                        native_id: id,
                        resumed,
                        child_pid,
                        chat_credential,
                    }
                    .identified(&identity))
                }
                StreamFormat::CodexAppServer => {
                    if let Some(tid) = resume_native
                        .as_deref()
                        .map(str::trim)
                        .filter(|id| !id.is_empty())
                    {
                        // Resume failure must surface to the caller. Swallowing it and starting
                        // a blank thread made `save_live_handle` overwrite the real id — the next
                        // time the user opened this conversation, we resumed the empty one.
                        // Missing-thread is classified one layer up (`is_missing_codex_thread_error`)
                        // and only then do we drop the binding and start fresh.
                        let session = CodexAppServerSession::connect_with_instructions(
                            resolved_bin,
                            args,
                            cwd,
                            model,
                            sandbox,
                            Some(tid),
                            mcp,
                            session_instructions,
                        )
                        .await
                        .map_err(|err| {
                            eprintln!("[external-agent] codex resume failed (thread {tid}): {err}");
                            err
                        })?;
                        let mut session = session;
                        if let Some(cred) = chat_credential.as_ref() {
                            session.set_kivio_tools(cred.tool_names());
                        }
                        if let Some(visible_users) = codex_rewind {
                            if let Err(err) = session.revert_to_visible(visible_users).await {
                                session.close().await;
                                return Err(format!("{CODEX_REWIND_UNAVAILABLE}{err}"));
                            }
                        }
                        let id = session.thread_id().to_string();
                        let child_pid = session.child_pid();
                        return Ok(PersistentConnection {
                            supports_load: true,
                            control: spawn_codex_session_actor(session),
                            native_id: id,
                            resumed: true,
                            child_pid,
                            chat_credential,
                        }
                        .identified(&identity));
                    }
                    let mut session = CodexAppServerSession::connect_with_instructions(
                        resolved_bin,
                        args,
                        cwd,
                        model,
                        sandbox,
                        None,
                        mcp,
                        session_instructions,
                    )
                    .await?;
                    if let Some(cred) = chat_credential.as_ref() {
                        session.set_kivio_tools(cred.tool_names());
                    }
                    let id = session.thread_id().to_string();
                    let child_pid = session.child_pid();
                    Ok(PersistentConnection {
                        supports_load: true,
                        control: spawn_codex_session_actor(session),
                        native_id: id,
                        resumed: false,
                        child_pid,
                        chat_credential,
                    }
                    .identified(&identity))
                }
                StreamFormat::AcpJsonRpc | StreamFormat::AntigravityAcp => {
                    let sid = resume_native
                        .as_deref()
                        .map(str::trim)
                        .filter(|id| !id.is_empty());
                    let mut session = AcpSession::connect_with_instructions(
                        agent_id,
                        resolved_bin,
                        args,
                        cwd,
                        model,
                        reasoning,
                        sandbox,
                        chat_credential.as_ref(),
                        sid,
                        additional_directories,
                        session_instructions,
                    )
                    .await?;
                    if agent_id == "grok" {
                        let cards = subagent_card_queue(app, conversation_id, &identity);
                        let app = app.clone();
                        let conversation_id = conversation_id.to_owned();
                        let identity = identity.clone();
                        session.set_late_subagent_sink(std::sync::Arc::new(move |event| {
                            app.state::<AppState>()
                                .external_live_sessions()
                                .with_current(&conversation_id, &identity, || {
                                    apply_idle_external_event(
                                        &app,
                                        &conversation_id,
                                        event,
                                        &identity,
                                        &cards,
                                    );
                                });
                        }));
                    }
                    let id = session.session_id().to_string();
                    let child_pid = session.child_pid();
                    let supports_load = session.supports_load;
                    let mut control = spawn_acp_session_actor(session);
                    control.gemini_questions = gemini_questions;
                    Ok(PersistentConnection {
                        supports_load,
                        control,
                        native_id: id,
                        resumed: sid.is_some(),
                        child_pid,
                        chat_credential,
                    }
                    .identified(&identity))
                }
                StreamFormat::DshJsonRpc => {
                    let dsh_idle_sink = Some(dsh_idle_sink(app, conversation_id, identity.clone()));
                    if let Some(sid) = resume_native
                        .as_deref()
                        .map(str::trim)
                        .filter(|id| !id.is_empty())
                    {
                        // Same contract as Codex / ACP: resume failure must surface. Swallowing
                        // `session/open` and creating a fresh `kivio-*` id made save_live_handle
                        // overwrite the real binding. Missing-session is classified one layer up.
                        let imported = super::import::load_import_record(app, conversation_id)
                            .is_some_and(|record| {
                                record.agent_id == "dsh" && record.session_id == sid
                            });
                        let session = DshJsonRpcSession::connect(
                            resolved_bin,
                            args,
                            cwd,
                            Some(sid),
                            model,
                            reasoning,
                            sandbox,
                            preset,
                            chat_credential.as_ref(),
                            imported,
                        )
                        .await
                        .map_err(|err| {
                            eprintln!("[external-agent] dsh resume failed (session {sid}): {err}");
                            err
                        })?;
                        let id = session.session_id().to_string();
                        let child_pid = session.child_pid();
                        return Ok(PersistentConnection {
                            supports_load: true,
                            control: spawn_dsh_session_actor_with_sink(
                                session,
                                dsh_idle_sink,
                                dsh_idle_approvals,
                            ),
                            native_id: id,
                            resumed: true,
                            child_pid,
                            chat_credential,
                        }
                        .identified(&identity));
                    }
                    let session = DshJsonRpcSession::connect(
                        resolved_bin,
                        args,
                        cwd,
                        None,
                        model,
                        reasoning,
                        sandbox,
                        preset,
                        chat_credential.as_ref(),
                        false,
                    )
                    .await?;
                    let id = session.session_id().to_string();
                    let resumed = session.resumed();
                    let child_pid = session.child_pid();
                    Ok(PersistentConnection {
                        supports_load: true,
                        control: spawn_dsh_session_actor_with_sink(
                            session,
                            dsh_idle_sink,
                            dsh_idle_approvals,
                        ),
                        native_id: id,
                        resumed,
                        child_pid,
                        chat_credential,
                    }
                    .identified(&identity))
                }
                StreamFormat::PiRpc => {
                    let imported_source = super::import::imported_pi_source(
                        app,
                        conversation_id,
                        resume_native.as_deref(),
                    );
                    let session = crate::external_agents::session::pi_rpc::PiRpcSession::connect(
                        resolved_bin,
                        args,
                        cwd,
                        resume_native.as_deref(),
                        imported_source.as_deref(),
                        mcp,
                    )
                    .await?;
                    let native_id = session.session_id().to_string();
                    let resumed = session.resumed();
                    let child_pid = session.child_pid();
                    Ok(PersistentConnection {
                        supports_load: true,
                        control:
                            crate::external_agents::session::pi_rpc::spawn_pi_rpc_session_actor(
                                session,
                            ),
                        native_id,
                        resumed,
                        child_pid,
                        chat_credential,
                    }
                    .identified(&identity))
                }
            }
        })
        .await
}

/// 文本 / 推理分段的 phase。
///
/// **文本段绝不能标 ToolLoop。** 落库时 `message.content` 是由
/// `chat::commands::messages::content_from_segments` 从分段反算出来的，而那把尺只认
/// `Plain | Synthesis` 的文本段；外部 CLI 这边的 `content` 却是**所有** `TextDelta` 的累加。
/// 一旦工具之后的正文被标成 ToolLoop，那把尺就看不见它 → `normalize_assistant_segments`
/// 判定「有正文但没有任何分段覆盖」→ 再补一条同文案的 Synthesis 段 → 气泡里正文渲染两遍。
/// 所以调过工具之后的正文标 `Synthesis`（语义也对：那就是工具跑完后的汇报），与内置路径
/// `chat/agent/planning.rs` 里「正文段必须是 Plain|Synthesis」的约定一致。
///
/// 推理段不受这条约束（`reasoning_from_segments` 不看 phase），保持原有 ToolLoop 语义。
pub(crate) fn segment_phase_for_tool_count(
    kind: &ChatMessageSegmentKind,
    tool_calls_len: usize,
) -> ChatMessageSegmentPhase {
    if tool_calls_len == 0 {
        return ChatMessageSegmentPhase::Plain;
    }
    match kind {
        ChatMessageSegmentKind::Reasoning => ChatMessageSegmentPhase::ToolLoop,
        _ => ChatMessageSegmentPhase::Synthesis,
    }
}

/// 把一段「轮末补充文案」（分类错误气泡 / stderr / 占位文案）**同时**写进 `content` 和
/// `segments`。两者必须一起长：读流结束后单独往 `content` 上拼字符串，会让
/// 「正文」与「被 `content_from_segments` 认可的分段文字」对不上——落库时要么正文被
/// 渲染两遍（正文一条分段都没覆盖时），要么这段补充文案被整段丢掉（已有分段覆盖时）。
fn append_final_text(
    content: &mut String,
    segments: &mut Vec<ChatMessageSegment>,
    segment_order: &mut u32,
    tool_calls_len: usize,
    text: &str,
) {
    if text.trim().is_empty() {
        return;
    }
    if !content.trim().is_empty() {
        content.push_str("\n\n");
    }
    content.push_str(text);
    *segment_order += 1;
    segments.push(ChatMessageSegment {
        id: format!("seg_{}", Uuid::new_v4()),
        kind: ChatMessageSegmentKind::Text,
        phase: segment_phase_for_tool_count(&ChatMessageSegmentKind::Text, tool_calls_len),
        order: *segment_order,
        step_number: None,
        round: None,
        text: Some(text.to_string()),
        tool_call_id: None,
    });
}

fn push_tool_segment(
    segments: &mut Vec<ChatMessageSegment>,
    segment_order: &mut u32,
    tool_call_id: &str,
) -> ChatMessageSegment {
    *segment_order += 1;
    let segment = ChatMessageSegment {
        id: format!("seg_{}", Uuid::new_v4()),
        kind: ChatMessageSegmentKind::Tool,
        phase: ChatMessageSegmentPhase::ToolLoop,
        order: *segment_order,
        step_number: None,
        round: Some(1),
        text: None,
        tool_call_id: Some(tool_call_id.to_string()),
    };
    segments.push(segment.clone());
    segment
}

/// 构造一条 CLI 自压的边界记录，并发协议压缩更新通知前端插分隔线。
///
/// payload 与内置路径（`chat/commands/context.rs::emit_chat_compaction_state`）同形，
/// 且**直接复用 `CompactionBoundaryRecord`** 而不是手写一份 json——两份形状迟早分叉
/// （spec 第 2 条）。
///
/// 返回记录供调用方落盘：live 事件与持久化必须是**同一条记录**（同一个 id），
/// 否则刷新后会出现两条分隔线。
///
/// `token_estimate_after` 取 `compact_metadata.post_tokens`（claude 2.1.220 确实有这个字段）；
/// 缺失时为 0，前端此时不显示「→ N」。
fn emit_cli_compaction(
    app: &AppHandle,
    run_id: &str,
    anchor_message_id: &str,
    trigger: &str,
    pre_tokens: Option<u64>,
    post_tokens: Option<u64>,
    now: i64,
) -> CompactionBoundaryRecord {
    let boundary = CompactionBoundaryRecord {
        id: format!("ctxbd_{}", Uuid::new_v4()),
        // CLI 内部压缩，Kivio 拿不到「摘要覆盖到哪条消息」——这是 CLI 自己的上下文切分点，
        // 协议里也不上报。留空并靠 `display_after_message_id` 做时间线锚点。
        source_until_message_id: String::new(),
        display_after_message_id: Some(anchor_message_id.to_string()),
        token_estimate_before: pre_tokens.unwrap_or(0) as usize,
        token_estimate_after: post_tokens.unwrap_or(0) as usize,
        // 摘要正文只存在于 CLI 自己的会话里，协议不上报。
        summary_content: String::new(),
        // CLI 自压沿用 CLI 自报的 trigger（`auto` / `manual`），与内置的 `agent_loop`
        // 区分开——排查时能看出压缩是谁触发的。
        trigger: trigger.to_string(),
        created_at: now,
    };
    crate::chat::protocol::emit_run_event(
        app,
        run_id,
        crate::chat::protocol::ChatRunEvent::CompactionUpdated {
            phase: "completed".to_string(),
            trigger: Some(trigger.to_string()),
            boundary: Some((&boundary).into()),
        },
    );
    boundary
}

/// 非零退出码是否应判定为本轮失败。
///
/// `protocol_completed`（读到了 CLI 明确的本轮结束帧）时**一律豁免**：spec 第 8b 条记的
/// 已知坑是 Windows `TerminateProcess` 退出码恒为 1，配合「非零退出 + 有 stderr = error」
/// 会把正常收尾的轮次误判成失败；杀整棵进程树后中招面进一步变大。判据改为**协议层完成标志**
/// 而不是退出码形态——真实的协议层失败（`result.is_error` 等）走 `resolve_turn_error`
/// 那条路，不依赖退出码。
///
/// **常驻路径上这条规则天然不适用**（B1 起）：进程不再每轮退出，`exit_code` 恒为 `None`
/// （只有非持久分支才 `wait()` 子进程），所以本函数在 claude / codex / ACP 上恒返回 false。
/// 退出码该归给哪一轮的问题于是不存在了 —— 常驻进程的退出发生在**会话关闭**时（idle 回收 /
/// LRU 淘汰 / 配置变更重连 / 应用退出），与任何单轮都无关，那条路径上也没有气泡可污染。
/// 目前只有 `PiRpc` 还走非持久分支，而它不上报协议层完成标志（`protocol_completed` 恒 false），
/// 所以对它规则照旧生效。
fn nonzero_exit_is_a_failure(exit_code: Option<i32>, protocol_completed: bool) -> bool {
    !protocol_completed && exit_code.map(|code| code != 0).unwrap_or(false)
}

fn apply_unified_event(
    app: &AppHandle,
    run_id: &str,
    conversation_id: &str,
    compaction_anchor_id: &str,
    content: &mut String,
    reasoning: &mut String,
    raw_output: &mut String,
    tool_calls: &mut Vec<ToolCallRecord>,
    tool_map: &mut HashMap<String, usize>,
    usage: &mut Option<ModelUsage>,
    stream_error: &mut Option<String>,
    segments: &mut Vec<ChatMessageSegment>,
    segment_order: &mut u32,
    segment_tracker: &mut StreamSegmentTracker,
    cli_compactions: &mut Vec<CompactionBoundaryRecord>,
    todo_state: &mut AgentTodoState,
    subagent_actor_id: Option<Uuid>,
    event: UnifiedAgentEvent,
) {
    let now = Local::now().timestamp();
    match event {
        UnifiedAgentEvent::StreamAttemptStarted => {
            segment_tracker.start_attempt(segments);
        }
        UnifiedAgentEvent::StreamAttemptDiscarded {
            text_chars,
            reasoning_chars,
        } => {
            let segment_ids = segment_tracker.discard_attempt(segments);
            *content = content
                .chars()
                .take(content.chars().count().saturating_sub(text_chars as usize))
                .collect();
            *reasoning = reasoning
                .chars()
                .take(
                    reasoning
                        .chars()
                        .count()
                        .saturating_sub(reasoning_chars as usize),
                )
                .collect();
            crate::chat::protocol::emit_run_event(
                app,
                run_id,
                crate::chat::protocol::ChatRunEvent::StreamAttemptDiscarded {
                    text_chars,
                    reasoning_chars,
                    segment_ids,
                    tool_ids: Vec::new(),
                },
            );
        }
        UnifiedAgentEvent::TextDelta { delta } => {
            content.push_str(&delta);
            let segment = segment_tracker.append(
                ChatMessageSegmentKind::Text,
                segments,
                segment_order,
                tool_calls.len(),
                &delta,
            );
            emit_run_event(app, run_id, cli_stream_delta(&segments[segment], delta));
        }
        UnifiedAgentEvent::TextItemDelta { id, delta, phase } => {
            let segment = segment_tracker.append_text_item(
                &id,
                &delta,
                segments,
                segment_order,
                tool_calls.len(),
            );
            if let Some(phase) = phase {
                segments[segment].phase = phase;
            }
            let tail = !segments[segment + 1..]
                .iter()
                .any(|segment| segment.kind == ChatMessageSegmentKind::Text);
            let segment = &segments[segment];
            if tail {
                content.push_str(&delta);
                emit_run_event(app, run_id, cli_stream_delta(segment, delta));
            } else {
                *content = segments
                    .iter()
                    .filter(|segment| segment.kind == ChatMessageSegmentKind::Text)
                    .filter_map(|segment| segment.text.as_deref())
                    .collect();
                crate::chat::protocol::emit_run_event(
                    app,
                    run_id,
                    crate::chat::protocol::ChatRunEvent::TextSegmentReplaced {
                        segment_id: segment.id.clone(),
                        text: segment.text.clone().unwrap_or_default(),
                        content: content.clone(),
                    },
                );
            }
        }
        UnifiedAgentEvent::TextItemCompleted { id, text, phase } => {
            if let Some((segment, delta)) = segment_tracker.complete_text_item(
                &id,
                &text,
                segments,
                segment_order,
                tool_calls.len(),
                phase,
            ) {
                let segment = &segments[segment];
                if let Some(delta) = delta {
                    content.push_str(&delta);
                    emit_run_event(app, run_id, cli_stream_delta(segment, delta));
                } else {
                    emit_run_event(app, run_id, cli_stream_delta(segment, String::new()));
                    *content = segments
                        .iter()
                        .filter(|segment| segment.kind == ChatMessageSegmentKind::Text)
                        .filter_map(|segment| segment.text.as_deref())
                        .collect();
                    crate::chat::protocol::emit_run_event(
                        app,
                        run_id,
                        crate::chat::protocol::ChatRunEvent::TextSegmentReplaced {
                            segment_id: segment.id.clone(),
                            text,
                            content: content.clone(),
                        },
                    );
                }
            }
        }
        UnifiedAgentEvent::InteractionResolved { .. } => {}
        UnifiedAgentEvent::ThinkingDelta { delta } => {
            reasoning.push_str(&delta);
            let segment = segment_tracker.append(
                ChatMessageSegmentKind::Reasoning,
                segments,
                segment_order,
                tool_calls.len(),
                &delta,
            );
            emit_run_event(app, run_id, cli_stream_delta(&segments[segment], delta));
        }
        UnifiedAgentEvent::QuestionResolved { id, name, card } => {
            let (idx, inserted) =
                record_answered_question(tool_calls, tool_map, &id, &name, card, now);
            if inserted {
                segment_tracker.reset_text();
                segment_tracker.reset_reasoning();
                let segment = push_tool_segment(segments, segment_order, &id);
                emit_chat_stream_delta(app, run_id, "", None, Some(&segment));
            }
            emit_chat_tool_record(app, run_id, &tool_calls[idx]);
        }
        UnifiedAgentEvent::ToolUse {
            id,
            name,
            mut input,
        } => {
            if let Some(record) = tool_map.get(&id).and_then(|idx| tool_calls.get_mut(*idx)) {
                if update_existing_acp_tool(record, &name, &input) {
                    emit_chat_tool_record(app, run_id, record);
                }
                return;
            }
            segment_tracker.reset_text();
            segment_tracker.reset_reasoning();
            let segment = push_tool_segment(segments, segment_order, &id);
            emit_chat_stream_delta(app, run_id, "", None, Some(&segment));
            if let Some(frame) = input.as_object_mut().filter(|frame| {
                matches!(
                    frame
                        .get("sessionUpdate")
                        .and_then(serde_json::Value::as_str),
                    Some("tool_call" | "tool_call_update")
                )
            }) {
                let mut result_fields = serde_json::Map::new();
                merge_acp_result_fields(&mut result_fields, frame);
                // The initial frame can contain the same provisional result as a delta.
                frame.remove("rawOutput");
                frame.remove("content");
                frame.extend(result_fields);
            }
            let arguments = input.to_string();
            if crate::external_agents::session::dsh_jsonrpc::is_subagent_tool_name(&name) {
                if let (Some(actor_id), Some(input)) = (subagent_actor_id, input.as_object_mut()) {
                    input.insert(
                        "externalSessionId".to_string(),
                        serde_json::Value::String(actor_id.to_string()),
                    );
                }
            }
            let record = ToolCallRecord {
                id: id.clone(),
                name: name.clone(),
                source: "external_cli".to_string(),
                server_id: None,
                arguments,
                status: ToolCallStatus::Running,
                result_preview: None,
                error: None,
                duration_ms: None,
                started_at: Some(now),
                completed_at: None,
                round: 1,
                sensitive: false,
                artifacts: vec![],
                trace_id: None,
                span_id: None,
                structured_content: Some(input),
            };
            tool_map.insert(id.clone(), tool_calls.len());
            tool_calls.push(record.clone());
            emit_chat_tool_record(app, run_id, &record);
        }
        UnifiedAgentEvent::ToolInputUpdated { tool_use_id, input } => {
            if let Some(record) = tool_map
                .get(&tool_use_id)
                .and_then(|idx| tool_calls.get_mut(*idx))
                .filter(|record| {
                    matches!(
                        record.status,
                        ToolCallStatus::Pending | ToolCallStatus::Running
                    )
                })
            {
                record.arguments = input.to_string();
                record.structured_content = Some(input);
            }
        }
        UnifiedAgentEvent::ToolPartialOutput {
            tool_use_id,
            output,
        } => {
            if let Some(record) = tool_map
                .get(&tool_use_id)
                .and_then(|idx| tool_calls.get_mut(*idx))
            {
                if apply_external_tool_partial_output(record, &output) {
                    emit_chat_tool_record(app, run_id, record);
                }
            }
        }
        UnifiedAgentEvent::ToolResult {
            tool_use_id,
            content: result_content,
            structured_content,
            is_error,
        } => {
            if let Some(idx) = tool_map.get(&tool_use_id).copied() {
                if let Some(record) = tool_calls.get_mut(idx) {
                    if let Some(structured) = structured_content.as_ref() {
                        merge_external_structured_result(record, structured);
                    }
                    apply_external_tool_result(record, &result_content, is_error, now);
                    let separate_renders = attach_external_html_render(
                        record,
                        conversation_id,
                        &result_content,
                        is_error,
                    );
                    if !is_error {
                        preserve_kivio_mcp_result(record, &result_content, structured_content);
                        restore_bot_send_receipt(app, conversation_id, record);
                    }
                    // 问用户答完时留下的 `askUser` 载荷（问题 + 用户选的答案）在这里落进记录，
                    // 覆盖流解析层塞的原始入参 —— 否则消息流里那块刷新一次就只剩一行灰字。
                    if let Some(answered) = app
                        .state::<AppState>()
                        .chat_interactions()
                        .take_answered_ask_user(run_id, &tool_use_id)
                    {
                        record.structured_content = Some(answered);
                    }
                    let claude_todo = if !is_error
                        && crate::external_agents::claude_todo::is_claude_todo_tool(&record.name)
                    {
                        Some((
                            record.name.clone(),
                            record
                                .structured_content
                                .clone()
                                .unwrap_or(serde_json::Value::Null),
                            result_content.clone(),
                        ))
                    } else {
                        None
                    };
                    if let Some((name, input, result)) = claude_todo {
                        if let Some(next) =
                            crate::external_agents::claude_todo::apply_claude_todo_tool(
                                todo_state, &name, &input, &result,
                            )
                        {
                            *todo_state = next;
                            publish_todo_state(app, run_id, record, todo_state);
                            persist_claude_todo(app, conversation_id, name, input, result);
                        } else {
                            emit_chat_tool_record(app, run_id, record);
                        }
                    } else if let Some(next) = (!is_error)
                        .then(|| {
                            record.structured_content.as_ref().and_then(
                                crate::external_agents::session::acp::todo_state_from_acp_tool,
                            )
                        })
                        .flatten()
                    {
                        *todo_state = next.clone();
                        publish_todo_state(app, run_id, record, todo_state);
                        persist_todo_snapshot(app, conversation_id, next);
                    } else {
                        emit_chat_tool_record(app, run_id, record);
                    }
                    if !separate_renders.is_empty() {
                        segment_tracker.reset_text();
                        segment_tracker.reset_reasoning();
                    }
                    for render in separate_renders {
                        let Some(attachment_id) = render["attachmentId"].as_str() else {
                            continue;
                        };
                        let id = format!("{tool_use_id}:html_render:{attachment_id}");
                        if tool_map.contains_key(&id) {
                            continue;
                        }
                        let mut render_record =
                            ApprovalHost::tool_record(&id, "html_render", &serde_json::Value::Null);
                        render_record.status = ToolCallStatus::Success;
                        render_record.started_at = Some(now);
                        render_record.completed_at = Some(now);
                        render_record.sensitive = false;
                        render_record.structured_content = Some(render);
                        tool_map.insert(id.clone(), tool_calls.len());
                        let segment = push_tool_segment(segments, segment_order, &id);
                        emit_chat_stream_delta(app, run_id, "", None, Some(&segment));
                        emit_chat_tool_record(app, run_id, &render_record);
                        tool_calls.push(render_record);
                    }
                }
            }
        }
        UnifiedAgentEvent::Usage { usage: u } => {
            // Billing is accumulated separately; the context owner publishes request snapshots.
            *usage = Some(merge_cli_usage(usage.as_ref(), u));
        }
        UnifiedAgentEvent::Error { message, .. } => {
            eprintln!(
                "[external-agent] stream error: {}",
                super::spawn::redact_stderr_secrets(&message),
            );
            // 协议层报的失败必须能走到出口的 `errors::classify`（spec 第 5 条）：只打日志的话，
            // 一条「CLI 明确说本轮失败了」的消息会被整个吞掉——claude 未登录时的
            // `{"subtype":"success","is_error":true}` 正是这样被当成成功轮次的。
            // 首条为准（后续多为同一失败的连带回声），不覆盖。
            if stream_error.is_none() {
                *stream_error = Some(message);
            }
        }
        UnifiedAgentEvent::Raw { line } => {
            // Unparsed stdout line — accumulate (capped) as a fallback surfaced only if the run
            // produced no structured content.
            if !raw_output.is_empty() {
                raw_output.push('\n');
            }
            raw_output.push_str(&line);
            if raw_output.chars().count() > 8192 {
                *raw_output = tail_chars(raw_output, 8192);
            }
        }
        UnifiedAgentEvent::CliCompacted {
            trigger,
            pre_tokens,
            post_tokens,
            dropped_tokens,
            duration_ms,
        } => {
            // CLI **自己**压缩了上下文（claude 的 compact_boundary）。Kivio 并没有发
            // `/compact`，所以不能走 `external_agents::compact` 那条路；这里做两件事：
            //   1. 发协议压缩更新让前端**立刻**插入分隔线——否则用户只会看到
            //      「对话突然变短了」而没有任何解释；
            //   2. 把同一条记录攒起来，读流结束后落到 `context_state`
            //      （计数 + 边界持久化，见调用方注释）。
            // 上下文负责人已采用 post_tokens；没有新数值时使旧占用失效。
            if cfg!(debug_assertions) {
                eprintln!(
                    "[external-agent] cli compaction trigger={trigger} pre={pre_tokens:?} post={post_tokens:?} dropped={dropped_tokens:?} duration_ms={duration_ms:?}"
                );
            }
            cli_compactions.push(emit_cli_compaction(
                app,
                run_id,
                compaction_anchor_id,
                &trigger,
                pre_tokens,
                post_tokens,
                now,
            ));
        }
        UnifiedAgentEvent::UserSteer { id, text } => {
            // 用户在这一轮里插了一句话，且 CLI 已受理注入。卡片走**内置循环那一份构造**
            // （`chat::agent::steering::build_steer_record`）：同一个工具名、同一个
            // structured_content 形状，前端那条 `isUserSteerToolCall` 判据与「收到卡才出队」
            // 的对账逻辑因此两条路共用，不需要为外部 CLI 再写一遍。
            segment_tracker.reset_text();
            segment_tracker.reset_reasoning();
            let Some(message) = crate::chat::agent::SteeringMessage::new(id, &text) else {
                return;
            };
            let record = crate::chat::agent_presentation::build_steer_record(&message, 1);
            let segment = push_tool_segment(segments, segment_order, &record.id);
            emit_chat_stream_delta(app, run_id, "", None, Some(&segment));
            tool_map.insert(record.id.clone(), tool_calls.len());
            tool_calls.push(record.clone());
            emit_chat_tool_record(app, run_id, &record);
        }
        UnifiedAgentEvent::UserFollowUp { id, text } => {
            segment_tracker.reset_text();
            segment_tracker.reset_reasoning();
            let Some(message) = crate::chat::agent::SteeringMessage::new(id, &text) else {
                return;
            };
            let record = crate::chat::agent_presentation::build_follow_up_record(&message, 1);
            let segment = push_tool_segment(segments, segment_order, &record.id);
            emit_chat_stream_delta(app, run_id, "", None, Some(&segment));
            tool_map.insert(record.id.clone(), tool_calls.len());
            tool_calls.push(record.clone());
            emit_chat_tool_record(app, run_id, &record);
        }
        UnifiedAgentEvent::QueuedTextsRestored { texts } => {
            crate::chat::protocol::emit_run_event(
                app,
                run_id,
                crate::chat::protocol::ChatRunEvent::QueuedTextsRestored { texts },
            );
        }
        // 上游重试等瞬态状态 → 流状态行（StreamStatusLine），不进正文。
        // 前端在下一条正文/思考增量到达时自行清除（重试成功没有显式信号，流恢复即成功）。
        UnifiedAgentEvent::RetryStatus { retry } => {
            crate::chat::protocol::emit_run_event(
                app,
                run_id,
                crate::chat::protocol::ChatRunEvent::StatusNoteUpdated {
                    note: Some(format!(
                        "{} · retry {}/{}",
                        retry.reason, retry.attempt, retry.max_retries
                    )),
                    retry: Some(retry),
                },
            );
        }
        UnifiedAgentEvent::StatusNote { text } => {
            crate::chat::protocol::emit_run_event(
                app,
                run_id,
                crate::chat::protocol::ChatRunEvent::StatusNoteUpdated {
                    note: Some(text),
                    retry: None,
                },
            );
        }
        // CLI 侧后台任务（后台 Bash / 后台子代理）→ AppState 注册表，
        // Background tasks 面板轮询读取。不进消息流：任务跨轮存活，run 级事件装不下它。
        UnifiedAgentEvent::BackgroundTask {
            task_id,
            status,
            kind,
            description,
            summary,
            tool_use_id,
        } => {
            // claude 用 `SendMessage` 继续一个子代理：任务开工帧带着这次调用的 id 和子代理的描述。
            // 记到卡上，卡就画成那个子代理的开始 / 完成行。
            if status == "running" && kind.as_deref() == Some("local_agent") {
                if let Some(record) = tool_use_id
                    .as_deref()
                    .and_then(|id| find_launched_subagent_record(tool_calls, id))
                    .filter(|record| record.name == "SendMessage")
                {
                    if attach_resumed_subagent(record, &task_id, description.as_deref()) {
                        emit_chat_tool_record(app, run_id, record);
                    }
                }
            }
            // dsh 后台子代理的 tool/result 只是派出回执；claude 的后台子代理同理，前台子代理的
            // 终态先于它的 tool_result 到。终态走 BackgroundTask，同一轮里把对应工具卡收掉。
            if status != "running" {
                let key = match tool_use_id {
                    Some(id) => SubagentCardKey::LaunchedBy(id),
                    None => SubagentCardKey::Task(task_id),
                };
                if let Some(record) = key.find(tool_calls, None) {
                    record.status = match status.as_str() {
                        "failed" => ToolCallStatus::Error,
                        "stopped" => ToolCallStatus::Cancelled,
                        _ => ToolCallStatus::Success,
                    };
                    if let Some(summary) = summary.filter(|text| !text.is_empty()) {
                        record.result_preview = Some(truncate_for_preview(&summary, 800));
                    }
                    record.completed_at = Some(now);
                    emit_chat_tool_record(app, run_id, record);
                }
            }
        }
        UnifiedAgentEvent::SubagentProgress {
            task_id,
            status,
            preview,
            steps,
        } => {
            if let Some(record) =
                find_dsh_subagent_record(tool_calls, &task_id, None).filter(|record| {
                    status != "running"
                        || matches!(
                            record.status,
                            ToolCallStatus::Pending | ToolCallStatus::Running
                        )
                })
            {
                if status != "running" {
                    apply_subagent_card_update(
                        record,
                        &SubagentCardKey::Task(task_id.clone()),
                        &SubagentCardUpdate {
                            summary: Some(preview.clone()),
                            status: status.clone(),
                            preview: preview.clone(),
                            steps: steps.clone(),
                        },
                        now,
                    );
                } else {
                    merge_subagent_progress(record, &preview, &steps, &status, &task_id);
                }
                emit_chat_tool_record(app, run_id, record);
                crate::chat::protocol::emit_run_event(
                    app,
                    run_id,
                    crate::chat::protocol::ChatRunEvent::SubagentUpdated {
                        parent_tool_call_id: record.id.clone(),
                        external_session_id: subagent_actor_id.map(|id| id.to_string()),
                        task_id,
                        name: record.name.clone(),
                        model: None,
                        generation: None,
                        child_run_id: None,
                        progress: None,
                        depth: 1,
                        status,
                        preview: (!preview.is_empty()).then_some(preview),
                        steps,
                    },
                );
            }
        }
        UnifiedAgentEvent::TodoWrite { todos } => {
            let Some(state) =
                crate::external_agents::session::dsh_jsonrpc::todo_state_from_write(&todos)
            else {
                return;
            };
            *todo_state = state.clone();
            if let Some(record) = tool_calls
                .iter_mut()
                .rev()
                .find(|record| record.name.eq_ignore_ascii_case("todo_write"))
            {
                publish_todo_state(app, run_id, record, todo_state);
            } else {
                crate::chat::protocol::emit_run_event(
                    app,
                    run_id,
                    crate::chat::protocol::ChatRunEvent::TodoUpdated {
                        todo_state: (&state).into(),
                    },
                );
            }
            persist_todo_snapshot(app, conversation_id, state);
        }
        UnifiedAgentEvent::SessionTitle { title } => {
            crate::chat::commands::title::schedule_external_live_title(
                app.clone(),
                conversation_id.to_string(),
                title,
            );
        }
        _ => {}
    }
}

fn record_answered_question(
    records: &mut Vec<ToolCallRecord>,
    index: &mut HashMap<String, usize>,
    id: &str,
    name: &str,
    card: serde_json::Value,
    now: i64,
) -> (usize, bool) {
    let next = records.len();
    let idx = *index.entry(id.to_owned()).or_insert(next);
    if idx == next {
        let mut record = ApprovalHost::tool_record(id, name, &serde_json::json!({}));
        record.started_at = Some(now);
        records.push(record);
    }
    let record = &mut records[idx];
    if matches!(
        record.status,
        ToolCallStatus::Running | ToolCallStatus::Pending
    ) {
        record.status = ToolCallStatus::Success;
        record.completed_at = Some(now);
    }
    record.sensitive = false;
    if has_private_question(&card) {
        // The normalized card includes the question and its public answers. A CLI may echo a
        // private answer back through a tool result or an input update.
        record.arguments = "{}".to_string();
        record.result_preview = None;
        record.error = None;
    }
    record.structured_content = Some(card);
    (idx, idx == next)
}

fn has_private_question(card: &serde_json::Value) -> bool {
    card.pointer("/askUser/questions")
        .and_then(serde_json::Value::as_array)
        .is_some_and(|questions| questions.iter().any(|q| q["is_secret"] == true))
}

fn update_existing_acp_tool(
    record: &mut ToolCallRecord,
    name: &str,
    input: &serde_json::Value,
) -> bool {
    if input
        .get("sessionUpdate")
        .and_then(serde_json::Value::as_str)
        != Some("tool_call_update")
        || !matches!(
            record.status,
            ToolCallStatus::Pending | ToolCallStatus::Running
        )
    {
        return false;
    }
    let mut changed = false;
    if let Some(title) = input
        .get("title")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|title| !title.is_empty() && (*title != "tool" || record.name == "tool"))
    {
        if record.name != title {
            record.name = title.to_string();
            changed = true;
        }
    } else if name.contains("html_render") && record.name != name {
        record.name = name.to_string();
        changed = true;
    }
    if let Some(payload) = record
        .structured_content
        .as_mut()
        .and_then(serde_json::Value::as_object_mut)
    {
        for key in [
            "rawInput",
            "args",
            "name",
            "toolName",
            "kind",
            "title",
            "locations",
        ] {
            if let Some(value) = input.get(key).filter(|value| !value.is_null()) {
                if key == "rawInput"
                    && value.as_object().is_some_and(serde_json::Map::is_empty)
                    && payload
                        .get(key)
                        .and_then(serde_json::Value::as_object)
                        .is_some_and(|input| !input.is_empty())
                {
                    continue;
                }
                if key == "locations" && value.as_array().is_some_and(Vec::is_empty) {
                    continue;
                }
                if key == "title" && value.as_str().is_some_and(|title| title.trim().is_empty()) {
                    continue;
                }
                payload.insert(key.to_string(), value.clone());
                changed = true;
            }
        }
        if let Some(incoming_meta) = input
            .get("_meta")
            .and_then(serde_json::Value::as_object)
            .filter(|meta| !meta.is_empty())
        {
            let target = payload
                .entry("_meta".to_string())
                .or_insert_with(|| serde_json::json!({}));
            if let Some(existing) = target.as_object_mut() {
                for (key, value) in incoming_meta {
                    existing.insert(key.clone(), value.clone());
                }
            } else {
                *target = serde_json::Value::Object(incoming_meta.clone());
            }
            changed = true;
        }
        if let Some(frame) = input.as_object() {
            changed |= merge_acp_result_fields(payload, frame);
        }
        if changed {
            record.arguments = serde_json::to_string(payload).expect("ACP JSON input serializes");
        }
    }
    changed
}

fn merge_acp_result_fields(
    payload: &mut serde_json::Map<String, serde_json::Value>,
    frame: &serde_json::Map<String, serde_json::Value>,
) -> bool {
    use serde_json::Value;
    let mut changed = false;
    if let Some(content) = frame.get("content").and_then(Value::as_array) {
        // Keep whole diff blocks within a serialized byte budget.
        let mut blocks = Vec::new();
        let mut budget = 256 * 1024;
        for block in content
            .iter()
            .filter(|block| block["type"] == "diff")
            .take(32)
        {
            let mut block = block.clone();
            if block.to_string().len() > budget {
                for key in ["oldText", "newText"] {
                    if let Some(text) = block[key].as_str() {
                        block[key] = truncate_for_preview(text, budget / 16).into();
                    }
                }
                block["truncated"] = true.into();
            }
            let bytes = block.to_string().len();
            if bytes <= budget {
                budget -= bytes;
                blocks.push(block);
            }
        }
        if !blocks.is_empty() {
            payload.insert("diffBlocks".into(), Value::Array(blocks));
            changed = true;
        }
    }
    let terminal = crate::external_agents::session::acp::acp_update_is_terminal(frame);
    let Some(raw) = frame.get("rawOutput").and_then(Value::as_object) else {
        return changed;
    };
    let mut result = serde_json::Map::new();
    if let Some(mut metadata) = raw.get("metadata").and_then(Value::as_object).cloned() {
        if !terminal {
            for key in ["exit", "exitCode", "exit_code", "diff", "files"] {
                metadata.remove(key);
            }
        }
        if let Some(existing) = payload
            .get("rawOutput")
            .and_then(|raw| raw["metadata"].as_object())
        {
            for (name, value) in existing {
                metadata
                    .entry(name.clone())
                    .or_insert_with(|| value.clone());
            }
        }
        if !metadata.is_empty() {
            result.insert("metadata".into(), Value::Object(metadata));
        }
    }
    for key in [
        "type",
        "server_name",
        "tool_name",
        "workingDir",
        "working_dir",
    ] {
        if let Some(value) = raw
            .get(key)
            .and_then(Value::as_str)
            .filter(|text| text.len() <= 2048)
        {
            result.insert(key.to_owned(), value.into());
        }
    }
    if terminal {
        for key in ["exit_code", "exitCode", "exit"] {
            if let Some(value) = raw.get(key).and_then(Value::as_i64) {
                result.insert(key.to_owned(), value.into());
            }
        }
        for (key, limit) in [
            ("imagePath", 2048),
            ("conversation_id", 128),
            ("model", 128),
        ] {
            if let Some(value) = raw
                .get(key)
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|text| !text.is_empty() && text.len() <= limit)
            {
                result.insert(key.to_owned(), value.into());
            }
        }
        if let Some(code) = crate::external_agents::session::acp::acp_raw_exit_code(frame) {
            result.insert("exit_code".into(), code.into());
        }
    }
    if !result.is_empty() {
        merge_external_result_fields(payload, result);
        changed = true;
    }
    changed
}

fn merge_external_result_fields(
    payload: &mut serde_json::Map<String, serde_json::Value>,
    raw_output: serde_json::Map<String, serde_json::Value>,
) {
    let output = payload
        .entry("rawOutput")
        .or_insert_with(|| serde_json::json!({}));
    if let Some(output) = output.as_object_mut() {
        output.extend(raw_output);
    } else {
        *output = serde_json::Value::Object(raw_output);
    }
}

fn merge_external_structured_result(record: &mut ToolCallRecord, result: &serde_json::Value) {
    if record
        .structured_content
        .as_ref()
        .is_some_and(|value| value["type"] == "html_render")
    {
        return;
    }
    const RENDERED_FIELDS: &[&str] = &[
        "exitCode",
        "exit_code",
        "diff",
        "patch",
        "diffBlocks",
        "files",
        "citations",
        "tasks",
        "images",
        "status",
        "interrupted",
        "rawOutput",
        "metadata",
    ];
    let Some(incoming) = result
        .as_object()
        .filter(|result| RENDERED_FIELDS.iter().any(|key| result.contains_key(*key)))
    else {
        return;
    };
    let stored = record
        .structured_content
        .get_or_insert_with(|| serde_json::json!({}));
    if !stored.is_object() {
        *stored = serde_json::json!({});
    }
    let acp_frame = matches!(
        stored["sessionUpdate"].as_str(),
        Some("tool_call" | "tool_call_update")
    );
    merge_result_object(
        stored.as_object_mut().expect("result object"),
        incoming,
        acp_frame,
    );
}

fn merge_result_object(
    target: &mut serde_json::Map<String, serde_json::Value>,
    incoming: &serde_json::Map<String, serde_json::Value>,
    preserve_existing: bool,
) {
    for (key, value) in incoming {
        match target.get_mut(key) {
            Some(existing) => {
                if let (Some(existing), Some(fields)) =
                    (existing.as_object_mut(), value.as_object())
                {
                    merge_result_object(existing, fields, preserve_existing);
                } else if !preserve_existing || existing.is_null() {
                    *existing = value.clone();
                }
            }
            None => {
                target.insert(key.clone(), value.clone());
            }
        }
    }
}

pub(crate) fn is_qualified_html_render_name(tool_name: &str) -> bool {
    let server = crate::app_mcp::SERVER_NAME;
    let underscored = server.replace('-', "_");
    // Keep old names readable in persisted CLI history and accept OpenCode's single-underscore
    // (`Kivio-server_html_render`) and hyphen-normalized (`Kivio_server*`) server prefixes.
    [
        format!("mcp__{server}__html_render"),
        format!("mcp_{server}_html_render"),
        format!("{server}.html_render"),
        format!("{server}/html_render"),
        format!("{server}__html_render"),
        format!("{server}_html_render"),
        format!("mcp__{underscored}__html_render"),
        format!("mcp_{underscored}_html_render"),
        format!("{underscored}.html_render"),
        format!("{underscored}/html_render"),
        format!("{underscored}__html_render"),
        format!("{underscored}_html_render"),
        "mcp__kivio__html_render".to_string(),
        "kivio.html_render".to_string(),
        "kivio/html_render".to_string(),
        "kivio__html_render".to_string(),
    ]
    .iter()
    .any(|name| {
        tool_name
            .match_indices(name.as_str())
            .any(|(start, matched)| {
                let is_name_char = |c: char| c.is_ascii_alphanumeric() || c == '_' || c == '-';
                !tool_name[..start]
                    .chars()
                    .next_back()
                    .is_some_and(is_name_char)
                    && !tool_name[start + matched.len()..]
                        .chars()
                        .next()
                        .is_some_and(is_name_char)
            })
    })
}

fn grok_use_tool_name(input: &serde_json::Value) -> Option<&str> {
    let grok = &input["_meta"]["x.ai/tool"];
    if grok["namespace"] != "grok_build" || grok["name"] != "use_tool" {
        return None;
    }
    input["rawInput"]["tool_name"].as_str()
}

fn render_attachment_id(result: &str) -> Option<&str> {
    const PREFIX: &str = "htmlrender-";
    result.match_indices(PREFIX).find_map(|(start, _)| {
        let candidate = result.get(start..start.checked_add(PREFIX.len() + 36)?)?;
        candidate[PREFIX.len()..]
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte) || byte == b'-')
            .then_some(candidate)
    })
}

/// Antigravity reports the original MCP arguments even when ACP omits the result.
fn antigravity_mcp_arguments<'a>(
    name: &str,
    input: &'a serde_json::Value,
    tool: &str,
) -> Option<&'a serde_json::Value> {
    if !matches!(
        input["sessionUpdate"].as_str(),
        Some("tool_call" | "tool_call_update")
    ) {
        return None;
    }
    let name = name.strip_prefix("Run ").unwrap_or(name);
    let server = crate::app_mcp::SERVER_NAME;
    let args = input.get("rawInput")?;
    if name == format!("mcp_{server}_{tool}") {
        Some(args)
    } else if name == format!("mcp_{server}_tool_call") && args["name"] == tool {
        args.get("arguments")
    } else {
        None
    }
}

fn restore_bot_send_receipt(app: &AppHandle, conversation_id: &str, record: &mut ToolCallRecord) {
    let Some(input) = record.structured_content.as_mut() else {
        return;
    };
    if input.pointer("/kivioMcpResult/botDirectMessage").is_some()
        || input.pointer("/kivioMcpResult/receiptKind").is_some()
    {
        return;
    }
    let Some(args) = antigravity_mcp_arguments(&record.name, input, "bot_send") else {
        return;
    };
    if !matches!(args["action"].as_str(), Some("send" | "reply" | "create")) {
        return;
    }
    let Some(bots) = crate::bots::try_service(app) else {
        return;
    };
    if args["action"].as_str() == Some("reply") {
        if let Some(request_id) = args["request_id"].as_str() {
            if let Some(receipt) = crate::bots::peer::restore_work_reply_receipt(
                app,
                &bots.store,
                conversation_id,
                request_id,
            ) {
                input["kivioMcpResult"] = receipt;
                return;
            }
        }
    }
    let Some(key) = args["operation_key"].as_str() else {
        return;
    };
    let Some(bot_id) = crate::chat::storage::load_conversation(app, conversation_id)
        .ok()
        .and_then(|chat| chat.bot_id)
    else {
        return;
    };
    if let Ok(Some(message)) = bots
        .store
        .direct_operation_receipt(conversation_id, &bot_id, key)
    {
        if let Ok(receipt) = crate::bots::direct::receipt(&bots.store, &message) {
            input["kivioMcpResult"] = receipt;
        }
    }
}

fn attach_external_html_render(
    record: &mut ToolCallRecord,
    conversation_id: &str,
    result_content: &str,
    is_error: bool,
) -> Vec<serde_json::Value> {
    let Some(input) = record.structured_content.as_ref() else {
        return Vec::new();
    };
    let acp = input
        .get("sessionUpdate")
        .and_then(serde_json::Value::as_str)
        .is_some_and(|kind| kind == "tool_call" || kind == "tool_call_update");
    if input["type"] == "html_render" {
        return Vec::new();
    }
    let acp_title = acp
        && record
            .name
            .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
            .any(|part| part == "html_render");
    let acp_name = acp
        && ["name", "toolName"].iter().any(|key| {
            input
                .get(*key)
                .and_then(serde_json::Value::as_str)
                .is_some_and(|name| name == "html_render" || is_qualified_html_render_name(name))
        });
    let gemini_render_id = acp
        && input["toolCallId"].as_str().is_some_and(|id| {
            let server = crate::app_mcp::SERVER_NAME;
            id.starts_with(&format!(
                "mcp_{server}_html_render__mcp_{server}_html_render_"
            ))
        });
    // Grok wraps every MCP call in `grok_build::use_tool` with the qualified tool in `rawInput.tool_name`.
    let grok_arguments = acp
        .then(|| {
            let tool_name = grok_use_tool_name(input)?;
            is_qualified_html_render_name(tool_name).then(|| &input["rawInput"]["tool_input"])
        })
        .flatten();
    // OpenCode 2.x code mode wraps MCP calls in one `execute` tool and lists the nested
    // calls in `rawOutput.metadata.toolCalls` (`tool: "Kivio-server.html_render"`).
    if acp {
        let mut renders = Vec::new();
        for call in crate::external_agents::providers::opencode::completed_html_render_calls(input)
        {
            let id = ["output", "result"].iter().find_map(|key| {
                let value = call.get(*key)?;
                let text = value
                    .as_str()
                    .map(str::to_owned)
                    .unwrap_or_else(|| value.to_string());
                render_attachment_id(&text).map(str::to_owned)
            });
            let reference = id
                .as_deref()
                .and_then(|id| crate::html_render::take_pending_render(conversation_id, id))
                .or_else(|| {
                    call.get("input").and_then(|args| {
                        crate::html_render::take_pending_render_by_arguments(conversation_id, args)
                    })
                });
            if let Some(value) =
                reference.and_then(|reference| serde_json::to_value(reference).ok())
            {
                renders.push(value);
            }
        }
        if renders.len() > 1 || is_error {
            // Give each published page its own reference for display, branch copying and GC.
            return renders;
        }
        if let Some(render) = renders.pop() {
            let mut payload = input.clone();
            if let Some(fields) = render.as_object() {
                for (key, value) in fields {
                    payload[key] = value.clone();
                }
            }
            record.structured_content = Some(payload);
            return Vec::new();
        }
    }
    if is_error {
        return Vec::new();
    }
    let antigravity_arguments = antigravity_mcp_arguments(&record.name, input, "html_render");
    if antigravity_arguments.is_none()
        && grok_arguments.is_none()
        && !gemini_render_id
        && !is_qualified_html_render_name(&record.name)
        && !acp_title
        && !acp_name
        && !(acp
            && crate::external_agents::providers::opencode::completed_html_render_calls(input)
                .next()
                .is_some())
    {
        return Vec::new();
    }
    let fallback_arguments = antigravity_arguments.or(grok_arguments);
    let reference = match render_attachment_id(result_content) {
        Some(id) => crate::html_render::take_pending_render(conversation_id, id),
        None => fallback_arguments.and_then(|args| {
            crate::html_render::take_pending_render_by_arguments(conversation_id, args)
        }),
    };
    if let Some(reference) = reference {
        if let Ok(reference) = serde_json::to_value(reference) {
            record.structured_content = Some(reference);
        }
    }
    Vec::new()
}

fn apply_external_tool_partial_output(record: &mut ToolCallRecord, output: &str) -> bool {
    if !matches!(
        record.status,
        ToolCallStatus::Pending | ToolCallStatus::Running
    ) {
        return false;
    }
    record.status = ToolCallStatus::Running;
    let output =
        crate::external_agents::session::acp::sanitize_acp_terminal_output(output.to_owned());
    let mut tail = output.char_indices().rev();
    let start = tail.nth(1599);
    record.result_preview = Some(match start {
        Some((index, ch)) if tail.next().is_some() => {
            format!("…{}", &output[index + ch.len_utf8()..])
        }
        _ => output,
    });
    true
}

fn apply_external_tool_result(
    record: &mut ToolCallRecord,
    result_content: &str,
    is_error: bool,
    now: i64,
) {
    let cancelled = record.structured_content.as_ref().is_some_and(|value| {
        matches!(
            value["status"].as_str(),
            Some("declined" | "interrupted" | "cancelled" | "canceled")
        ) || value["interrupted"].as_bool() == Some(true)
    });
    if !is_error && !cancelled {
        let dsh_task_id = crate::external_agents::session::dsh_jsonrpc::subagent_launch_task_id(
            &record.name,
            result_content,
        );
        let claude_launch = is_subagent_call(&record.name)
            && crate::external_agents::stream::claude::is_subagent_launch_ack(result_content);
        if dsh_task_id.is_some() || claude_launch {
            // 派出回执只表示子代理开始跑。终态要是先到（子代理很快跑完），别拿回执盖掉它。
            if matches!(
                record.status,
                ToolCallStatus::Pending | ToolCallStatus::Running
            ) {
                record.status = ToolCallStatus::Running;
                record.completed_at = None;
                record.result_preview = None;
                if let Some(task_id) = dsh_task_id {
                    attach_background_task_id(record, &task_id);
                }
            }
            return;
        }
    }
    record.status = if is_error {
        ToolCallStatus::Error
    } else if cancelled {
        ToolCallStatus::Cancelled
    } else {
        ToolCallStatus::Success
    };
    let is_execute = record
        .structured_content
        .as_ref()
        .and_then(|value| value.get("kind"))
        .and_then(serde_json::Value::as_str)
        == Some("execute")
        || matches!(
            record.name.trim().to_ascii_lowercase().as_str(),
            "bash"
                | "run_command"
                | "shell"
                | "powershell"
                | "commandexecution"
                | "exec_command"
                | "manage_task"
        );
    record.result_preview = if record
        .structured_content
        .as_ref()
        .is_some_and(has_private_question)
    {
        None
    } else if is_execute {
        Some(truncate_command_output_preserving_tail(
            &crate::external_agents::session::acp::sanitize_acp_terminal_output(
                result_content.to_owned(),
            ),
            2400,
        ))
    } else {
        Some(truncate_for_preview(result_content, 800))
    };
    record.completed_at = Some(now);
}

pub(crate) fn merge_cli_messages(
    tool_calls: &mut Vec<ToolCallRecord>,
    messages: Vec<ToolCallRecord>,
) {
    for mut message in messages {
        if let Some(call) = tool_calls.iter_mut().find(|call| {
            call.structured_content.as_ref().is_some_and(|value| {
                let receipt = &value["kivioMcpResult"];
                receipt["sent"].as_bool() == Some(true)
                    && receipt["message_id"].as_str() == Some(message.id.as_str())
            })
        }) {
            // Keep the CLI segment's position when the adapter returned the delivery receipt.
            message.id = std::mem::take(&mut call.id);
            message.started_at = call.started_at.or(message.started_at);
            message.completed_at = call.completed_at;
            message.round = call.round;
            *call = message;
        } else {
            tool_calls.push(message);
        }
    }
}

fn acp_wrapped_schedule(input: &serde_json::Value) -> bool {
    if !matches!(
        input["sessionUpdate"].as_str(),
        Some("tool_call" | "tool_call_update")
    ) {
        return false;
    }
    let raw = &input["rawInput"];
    let grok = &input["_meta"]["x.ai/tool"];
    if grok["namespace"] == "grok_build" && grok["name"] == "use_tool" {
        return raw["tool_name"] == "Kivio-server__tool_call"
            && raw["tool_input"]["name"] == "schedule";
    }
    // Gemini's generated ID repeats the dispatcher name before a timestamp and index.
    let qualified_id = input["toolCallId"]
        .as_str()
        .and_then(|id| id.strip_prefix("mcp_Kivio-server_tool_call__mcp_Kivio-server_tool_call_"))
        .and_then(|tail| tail.split_once('_'))
        .is_some_and(|(stamp, index)| {
            [stamp, index]
                .into_iter()
                .all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()))
        });
    if !qualified_id {
        return false;
    }
    if !raw.is_null() {
        return raw["name"] == "schedule";
    }
    input["title"].as_str().is_some_and(|title| {
        title == "tool_call(name: schedule)" || title.starts_with("tool_call(name: schedule,")
    })
}

fn preserve_kivio_mcp_result(
    record: &mut ToolCallRecord,
    content: &str,
    structured_content: Option<serde_json::Value>,
) {
    let Some(input) = record.structured_content.as_mut() else {
        return;
    };
    let grok_tool = grok_use_tool_name(input);
    let name = [
        Some(record.name.as_str()),
        input["name"].as_str(),
        input["toolName"].as_str(),
        grok_tool,
    ]
    .into_iter()
    .flatten()
    .find_map(|name| {
        let name = name.strip_prefix("Run ").unwrap_or(name);
        let name = name
            .strip_prefix("mcp__")
            .or_else(|| name.strip_prefix("mcp_"))
            .unwrap_or(name);
        let (server, name) = name.split_once(['_', '.', '/'])?;
        (server.eq_ignore_ascii_case(crate::app_mcp::SERVER_NAME)
            || server.eq_ignore_ascii_case("kivio"))
        .then_some(name.strip_prefix('_').unwrap_or(name))
    });
    let name = match name {
        Some("tool_call") if grok_tool.is_some() => {
            input["rawInput"]["tool_input"]["name"].as_str()
        }
        Some("tool_call") => input.get("rawInput").unwrap_or(input)["name"].as_str(),
        name => name,
    };
    if !acp_wrapped_schedule(input)
        && !matches!(
            name,
            Some(
                "delegate_task"
                    | "bot_send"
                    | "kivio_thread_launch"
                    | "create_threads"
                    | "kivio_thread_transfer"
                    | "schedule"
                    | "kivio_web_search"
                    | "kivio_web_fetch"
                    | "kivio_knowledge_search"
                    | "kivio_generate_image"
                    | "send_to_user"
            )
        )
    {
        return;
    }
    let envelope: serde_json::Value = if structured_content.is_none() {
        serde_json::from_str(content).unwrap_or(serde_json::Value::Null)
    } else {
        serde_json::Value::Null
    };
    let blocks = envelope
        .as_array()
        .or_else(|| envelope["content"].as_array());
    let text = blocks.map(|blocks| {
        blocks
            .iter()
            .filter(|block| block["type"] == "text")
            .filter_map(|block| block["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n")
    });
    let text = text.as_deref().unwrap_or(content);
    let structured = structured_content
        .or_else(|| {
            envelope
                .get("structuredContent")
                .filter(|value| value.is_object())
                .cloned()
        })
        .or_else(|| {
            serde_json::from_str::<serde_json::Value>(text)
                .ok()
                .filter(|value| value.is_object())
        });
    if let Some(input) = input.as_object_mut() {
        if let Some(structured) = structured {
            input.insert("kivioMcpResult".into(), structured);
        }
        input.insert(
            "kivioMcpText".into(),
            truncate_for_preview(text, 800).into(),
        );
    }
}

fn attach_background_task_id(record: &mut ToolCallRecord, task_id: &str) {
    let mut payload = record
        .structured_content
        .clone()
        .filter(|value| value.is_object())
        .unwrap_or_else(|| serde_json::json!({}));
    if let Some(object) = payload.as_object_mut() {
        object.insert(
            "backgroundTaskId".to_string(),
            serde_json::Value::String(task_id.to_string()),
        );
    }
    record.structured_content = Some(payload);
}

fn merge_subagent_progress(
    record: &mut ToolCallRecord,
    preview: &str,
    steps: &[String],
    status: &str,
    incoming_task_id: &str,
) {
    attach_child_session_id(record, incoming_task_id);
    let mut payload = record
        .structured_content
        .clone()
        .filter(|value| value.is_object())
        .unwrap_or_else(|| serde_json::json!({}));
    if let Some(object) = payload.as_object_mut() {
        object.insert(
            "subagentProgress".to_string(),
            serde_json::json!({
                "taskId": background_task_id(record)
                    .or_else(|| (!incoming_task_id.is_empty()).then(|| incoming_task_id.to_string())),
                "name": record.name,
                "status": status,
                "preview": preview,
                "steps": steps,
                "depth": 1,
            }),
        );
    }
    record.structured_content = Some(payload);
}

fn structured_string_field(record: &ToolCallRecord, key: &str) -> Option<String> {
    record
        .structured_content
        .as_ref()
        .and_then(|value| value.get(key))
        .and_then(|value| value.as_str())
        .map(str::to_string)
}

fn background_task_id(record: &ToolCallRecord) -> Option<String> {
    structured_string_field(record, "backgroundTaskId")
}

fn child_session_id(record: &ToolCallRecord) -> Option<String> {
    structured_string_field(record, "childSessionId")
}

fn attach_child_session_id(record: &mut ToolCallRecord, task_id: &str) {
    if task_id.is_empty()
        || task_id == record.id
        || background_task_id(record).as_deref() == Some(task_id)
    {
        return;
    }
    if child_session_id(record).as_deref() == Some(task_id) {
        return;
    }
    let mut payload = record
        .structured_content
        .clone()
        .filter(|value| value.is_object())
        .unwrap_or_else(|| serde_json::json!({}));
    if let Some(object) = payload.as_object_mut() {
        object.insert(
            "childSessionId".to_string(),
            serde_json::Value::String(task_id.to_string()),
        );
    }
    record.structured_content = Some(payload);
}

/// claude 任务帧带的 `tool_use_id` 就是子代理卡的 id。只认派出或继续子代理的工具：后台 Bash
/// 也带 `tool_use_id`，它的卡不归这里管。
fn find_launched_subagent_record<'a>(
    tool_calls: &'a mut [ToolCallRecord],
    tool_use_id: &str,
) -> Option<&'a mut ToolCallRecord> {
    tool_calls
        .iter_mut()
        .rev()
        .find(|record| record.id == tool_use_id && is_subagent_call(&record.name))
}

/// 派出子代理的工具，或 claude 用来继续已有子代理的 `SendMessage`。
fn is_subagent_call(name: &str) -> bool {
    crate::external_agents::session::dsh_jsonrpc::is_subagent_tool_name(name)
        || name == "SendMessage"
}

/// 把 `SendMessage` 卡标成「继续某个子代理」。只在第一次记下时返回 `true`。
fn attach_resumed_subagent(
    record: &mut ToolCallRecord,
    task_id: &str,
    description: Option<&str>,
) -> bool {
    let mut payload = record
        .structured_content
        .clone()
        .filter(|value| value.is_object())
        .unwrap_or_else(|| serde_json::json!({}));
    let Some(object) = payload.as_object_mut() else {
        return false;
    };
    if object.contains_key("resumedSubagent") {
        return false;
    }
    object.insert(
        "resumedSubagent".to_string(),
        serde_json::json!({
            "taskId": task_id,
            "name": description.unwrap_or_default(),
        }),
    );
    record.structured_content = Some(payload);
    true
}

/// 只按已记录的身份关联；未知子会话不能占用另一回合正在运行的工具。
fn find_dsh_subagent_record<'a>(
    tool_calls: &'a mut [ToolCallRecord],
    task_id: &str,
    actor_id: Option<&str>,
) -> Option<&'a mut ToolCallRecord> {
    let owns = |record: &ToolCallRecord| {
        actor_id.is_none_or(|id| {
            structured_string_field(record, "externalSessionId").as_deref() == Some(id)
        })
    };
    if !task_id.is_empty() {
        if let Some(index) = tool_calls.iter().rposition(|record| {
            owns(record)
                && (record.id == task_id
                    || background_task_id(record).as_deref() == Some(task_id)
                    || child_session_id(record).as_deref() == Some(task_id))
        }) {
            return tool_calls.get_mut(index);
        }
    }
    None
}

/// 立刻把对话 Todo 条和工具卡接到同一份快照上（DSH / ACP 整表、Claude 补丁共用）。
fn publish_todo_state(
    app: &AppHandle,
    run_id: &str,
    record: &mut ToolCallRecord,
    state: &AgentTodoState,
) {
    crate::chat::protocol::emit_run_event(
        app,
        run_id,
        crate::chat::protocol::ChatRunEvent::TodoUpdated {
            todo_state: state.into(),
        },
    );
    attach_todo_state(record, state);
    emit_chat_tool_record(app, run_id, record);
}

fn attach_todo_state(record: &mut ToolCallRecord, state: &AgentTodoState) {
    let mut payload = record
        .structured_content
        .clone()
        .filter(|value| value.is_object())
        .unwrap_or_else(|| serde_json::json!({}));
    if let Some(object) = payload.as_object_mut() {
        if let Ok(todo) = serde_json::to_value(state) {
            object.insert("todoState".to_string(), todo);
        }
    }
    record.structured_content = Some(payload);
}

fn persist_todo_snapshot(app: &AppHandle, conversation_id: &str, state: AgentTodoState) {
    let app = app.clone();
    let conversation_id = conversation_id.to_string();
    tauri::async_runtime::spawn(async move {
        match crate::chat::repository::repository(&app)
            .update_todo(&app, &conversation_id, state)
            .await
        {
            Ok(persisted) => crate::chat::todo::emit_chat_todo_state(
                &app,
                &conversation_id,
                persisted.revision,
                &persisted.agent_todo_state,
            ),
            Err(err) => {
                eprintln!("[external-agent] persist todo failed: {err}");
            }
        }
    });
}

/// Claude Code 的 Task / 旧 TodoWrite 成功之后，在对话锁里补丁列表再发协议事件。
///
/// 必须进 `mutate`：`TaskUpdate` 是补丁，不能拿一份过期快照 `update_todo` 整表盖掉。
fn persist_claude_todo(
    app: &AppHandle,
    conversation_id: &str,
    name: String,
    input: serde_json::Value,
    result: String,
) {
    if crate::external_agents::claude_todo::apply_claude_todo_tool(
        &crate::chat::types::AgentTodoState::default(),
        &name,
        &input,
        &result,
    )
    .is_none()
    {
        return;
    }
    let app = app.clone();
    let conversation_id = conversation_id.to_string();
    tauri::async_runtime::spawn(async move {
        match crate::chat::repository::repository(&app)
            .mutate(&app, &conversation_id, move |conversation| {
                if let Some(next) = crate::external_agents::claude_todo::apply_claude_todo_tool(
                    &conversation.agent_todo_state,
                    &name,
                    &input,
                    &result,
                ) {
                    conversation.agent_todo_state = next;
                }
                Ok(())
            })
            .await
        {
            Ok(persisted) => crate::chat::todo::emit_chat_todo_state(
                &app,
                &conversation_id,
                persisted.revision,
                &persisted.agent_todo_state,
            ),
            Err(err) => {
                eprintln!("[external-agent] persist claude todo failed: {err}");
            }
        }
    });
}

/// 本轮的失败判据：读流错误与**协议层自报的失败**（`UnifiedAgentEvent::Error`）共用
/// 同一个出口，从而都能走到 `errors::classify`（spec 第 5 条）。
///
/// 为什么不能只看 `read_result`：读流经常**正常** `Ok` 返回（CLI 完整输出后 exit 0），
/// 失败只体现在流里的一条消息里。claude 未登录的真实样本
/// `{"type":"result","subtype":"success","is_error":true,"result":"Not logged in …"}`
/// 就是这样：进程干净退出、stdout 全是合法 JSON，于是整轮被判为「已完成」，
/// 用户拿到一个空气泡且零提示。
///
/// `read_result` 的错误优先：进程级失败带退出码与 stderr，`classify` 能给出更准的分类。
fn resolve_turn_error<'a>(
    read_error: Option<&'a String>,
    stream_error: Option<&'a String>,
) -> Option<&'a String> {
    read_error.or(stream_error)
}

/// 合并一轮内先后到达的多次 CLI 用量上报：**后到覆盖先到**（取最新快照），
/// 但两处例外：
///
/// 1. `context_window_tokens` **粘滞**——新值为 `None` 时保留旧值。
///    ACP 一轮里会到两次用量：`session/update` 的 `usage_update` 带 `size`（窗口）先到，
///    `session/prompt` 的 `PromptResponse.usage` 不带窗口后到；直接整体覆盖会让分母被后一条
///    冲成 `None`，用量条退回「窗口未知」。claude 侧方向相同：`message_start` 的 usage 不带
///    窗口、`result` 的带（`modelUsage.contextWindow`），后到覆盖正好把窗口补上。
/// 2. **全零的 token 数不覆盖非零的**。没有 LLM 往返的 `result`（未登录 / `/help` /
///    未知斜杠命令 / 我们自己发的 `/compact`）四个字段全 0，但它仍可能携带窗口。
///    若让它整体覆盖，本轮 `message_start` 报的真实占用会被清零 ⇒ 用量条从 47K 掉到 0
///    （`context.rs` 挑「最近一条 usage」的判据是 `is_some()`，`Some(0)` 会命中）。
///    这一条与 `stream/claude.rs` 的全零守卫是同一条规则的两道防线。
fn merge_cli_usage(previous: Option<&ModelUsage>, mut incoming: ModelUsage) -> ModelUsage {
    if incoming.context_window_tokens.is_none() {
        incoming.context_window_tokens = previous.and_then(|prev| prev.context_window_tokens);
    }
    if let Some(prev) = previous {
        if usage_tokens_all_zero(&incoming) && !usage_tokens_all_zero(prev) {
            let window = incoming.context_window_tokens;
            let context = incoming.context_tokens;
            incoming = prev.clone();
            incoming.context_window_tokens = window;
            incoming.context_tokens = context.or(incoming.context_tokens);
        }
    }
    incoming
}

/// 计费用量是否全零；独立的 context_tokens 快照不参与计费字段合并。
pub(crate) fn usage_tokens_all_zero(usage: &ModelUsage) -> bool {
    usage.input_tokens.unwrap_or(0) == 0
        && usage.output_tokens.unwrap_or(0) == 0
        && usage.total_tokens.unwrap_or(0) == 0
        && usage.cached_input_tokens.unwrap_or(0) == 0
        && usage.cache_creation_input_tokens.unwrap_or(0) == 0
        && usage.reasoning_tokens.unwrap_or(0) == 0
}

fn truncate_for_preview(value: &str, max_chars: usize) -> String {
    let mut out: String = value.chars().take(max_chars).collect();
    if value.chars().count() > max_chars {
        out.push_str("...");
    }
    out
}

/// Preserve Antigravity/CLI command metadata headers (exit code, duration, log file path) at the
/// start and keep the tail of long stdout/stderr where CI and test failures actually appear.
fn truncate_command_output_preserving_tail(value: &str, max_chars: usize) -> String {
    let total_chars = value.chars().count();
    if total_chars <= max_chars {
        return value.to_string();
    }
    const MARKER: &str = "[Earlier output truncated]\n";
    let body_marker = value
        .find("Command output:\n")
        .map(|pos| pos + "Command output:\n".len())
        .or_else(|| {
            value
                .find("Log output:\n")
                .map(|pos| pos + "Log output:\n".len())
        });
    let (header, body) = match body_marker {
        Some(split) if value[..split].chars().count() <= 600 => (&value[..split], &value[split..]),
        _ => ("", value),
    };
    let header_chars = header.chars().count();
    let marker_chars = MARKER.chars().count();
    let tail_budget = max_chars.saturating_sub(header_chars + marker_chars);
    if tail_budget == 0 {
        return truncate_for_preview(value, max_chars);
    }
    let body_chars: Vec<char> = body.chars().collect();
    let start = body_chars.len().saturating_sub(tail_budget);
    let tail: String = body_chars[start..].iter().collect();
    format!("{header}{MARKER}{tail}")
}

#[cfg(all(test, windows))]
#[path = "run_regression_tests.rs"]
pub(crate) mod regression_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reverse_question_creates_one_card_and_reuses_native_tool_entries() {
        let mut records = Vec::new();
        let mut index = HashMap::new();
        let card = serde_json::json!({"askUser":{"phase":"skipped","answers":{}}});
        assert_eq!(
            record_answered_question(&mut records, &mut index, "solo", "clarify", card.clone(), 5),
            (0, true)
        );
        assert_eq!(
            record_answered_question(&mut records, &mut index, "solo", "clarify", card.clone(), 7),
            (0, false)
        );
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].completed_at, Some(5));
        assert_eq!(records[0].structured_content, Some(card.clone()));

        let mut native = ApprovalHost::tool_record("native", "original", &serde_json::json!({}));
        native.started_at = Some(2);
        index.insert(native.id.clone(), records.len());
        records.push(native);
        assert_eq!(
            record_answered_question(&mut records, &mut index, "native", "session/ask", card, 9),
            (1, false)
        );
        assert_eq!(records.len(), 2);
        assert_eq!(records[1].started_at, Some(2));
        assert_eq!(records[1].name, "original");
        assert_eq!(records[1].status, ToolCallStatus::Success);
    }

    #[test]
    fn private_question_history_drops_native_input_and_result_echoes() {
        let mut record = ApprovalHost::tool_record(
            "item",
            "requestUserInput",
            &serde_json::json!({"input":"private-example"}),
        );
        apply_external_tool_result(&mut record, "private-example", false, 3);
        let mut records = vec![record];
        let mut index = HashMap::from([("item".to_string(), 0)]);
        let card = serde_json::json!({"askUser":{"phase":"answered","questions":[{"id":"pin","is_secret":true}],"answers":{}}});
        record_answered_question(
            &mut records,
            &mut index,
            "item",
            "requestUserInput",
            card.clone(),
            4,
        );
        apply_external_tool_result(&mut records[0], "private-example", false, 5);
        assert!(!serde_json::to_string(&records[0])
            .unwrap()
            .contains("private-example"));
        assert_eq!(records[0].structured_content, Some(card));
    }

    #[tokio::test]
    async fn dropping_an_approval_wait_removes_the_pending_request() {
        let state = crate::state::test_app_state();
        let mut reply =
            state
                .chat_interactions()
                .begin_tool_approval("tool", "conversation", "Bash");
        let waiting = async {
            let _pending = PendingApprovals {
                ids: vec!["tool".to_string()],
                forget: |ids: &[String]| state.chat_interactions().forget_tool_interactions(ids),
            };
            std::future::pending::<()>().await;
        };
        let mut waiting = Box::pin(waiting);
        assert!(futures::poll!(waiting.as_mut()).is_pending());
        assert!(matches!(
            reply.try_recv(),
            Err(tokio::sync::oneshot::error::TryRecvError::Empty)
        ));
        drop(waiting);
        assert!(matches!(
            reply.try_recv(),
            Err(tokio::sync::oneshot::error::TryRecvError::Closed)
        ));
        assert!(!state.chat_interactions().cancel_tool_approval("tool"));
    }

    #[test]
    fn update_existing_acp_tool_merges_late_title_locations_and_meta() {
        let mut record = render_test_record(
            "X search:",
            serde_json::json!({
                "sessionUpdate": "tool_call",
                "title": "X search:",
                "kind": "other",
                "_meta": {"x.ai/tool": {"namespace": "grok_build", "name": "x_search"}}
            }),
        );
        let update = serde_json::json!({
            "sessionUpdate": "tool_call_update",
            "title": "X search: grok 4.7",
            "rawInput": {"query": "grok 4.7"},
            "locations": [{"path": "/tmp/notes.md"}],
            "_meta": {"traceId": "t-1"}
        });
        assert!(update_existing_acp_tool(
            &mut record,
            "X search: grok 4.7",
            &update
        ));
        assert_eq!(record.name, "X search: grok 4.7");
        let payload = record.structured_content.as_ref().unwrap();
        assert_eq!(payload["title"], "X search: grok 4.7");
        assert_eq!(payload["rawInput"]["query"], "grok 4.7");
        assert_eq!(payload["locations"][0]["path"], "/tmp/notes.md");
        assert_eq!(payload["_meta"]["x.ai/tool"]["name"], "x_search");
        assert_eq!(payload["_meta"]["traceId"], "t-1");
    }

    #[test]
    fn batch_a_external_command_previews_keep_clean_tails_and_structured_receipts() {
        let mut record = render_test_record(
            " Bash ",
            serde_json::json!({
                "sessionUpdate":"tool_call", "rawInput":{"command":"test"}, "_meta":{"frame":1}
            }),
        );
        let pending = serde_json::json!({
            "sessionUpdate":"tool_call_update", "status":"in_progress", "rawInput":{},
            "rawOutput":{"exit_code":0, "metadata":{"exit":0}},
            "content":[{"type":"diff","path":"a.txt","oldText":"before","newText":"after"}],
        });
        assert!(update_existing_acp_tool(&mut record, "Bash", &pending));
        let payload = record.structured_content.as_ref().unwrap();
        assert_eq!(payload["rawInput"]["command"], "test");
        assert_eq!(payload["diffBlocks"][0]["path"], "a.txt");
        assert!(payload["rawOutput"]["exit_code"].is_null());
        assert!(payload["rawOutput"]["metadata"]["exit"].is_null());
        let line = "日志".repeat(2000);
        let raw = format!("{line}\n\x1b[32mworking\rfinal line\x1b[0m\r\n");
        assert!(apply_external_tool_partial_output(&mut record, &raw));
        let partial = record.result_preview.as_deref().unwrap();
        assert_eq!(partial.chars().count(), 1600);
        assert!(partial.ends_with("final line\n"));
        let completion = serde_json::json!({
            "sessionUpdate":"tool_call_update", "status":"failed",
            "rawOutput":{"metadata":{"exit":2, "files":["a.txt"]}},
        });
        assert!(update_existing_acp_tool(&mut record, "Bash", &completion));
        merge_external_structured_result(
            &mut record,
            &serde_json::json!({
                "sessionUpdate":"unrelated", "exitCode":2, "citations":[{"url":"https://example.invalid"}],
                "rawOutput":{"metadata":{"exit":0,"extra":"merge me"}}
            }),
        );
        apply_external_tool_result(&mut record, &raw, true, 4);
        let result = record.result_preview.as_deref().unwrap();
        assert_eq!(result.chars().count(), 2400);
        assert!(result.ends_with("final line\n"));
        assert!(!result.contains(['\x1b', '\r']));
        let payload = record.structured_content.as_ref().unwrap();
        assert_eq!(payload["sessionUpdate"], "tool_call");
        assert_eq!(payload["rawOutput"]["exit_code"], 2);
        assert_eq!(payload["rawOutput"]["metadata"]["exit"], 2);
        assert_eq!(payload["rawOutput"]["metadata"]["extra"], "merge me");
        assert_eq!(payload["citations"][0]["url"], "https://example.invalid");
    }

    #[test]
    fn batch_a_opencode_keeps_all_completed_html_renders() {
        let conversation = format!("conv_{}", Uuid::new_v4());
        let mut calls = Vec::new();
        let mut expected = Vec::new();
        for title in ["first", "second"] {
            let args = serde_json::json!({"html":"<!doctype html><html></html>","title":title});
            let reference = serde_json::json!({
                "type":"html_render", "title":title, "height":420,
                "attachmentId":format!("htmlrender-{}", Uuid::new_v4()),
            });
            crate::html_render::record_pending_render(
                &conversation,
                serde_json::from_value(reference.clone()).unwrap(),
                &args,
            );
            calls.push(serde_json::json!({"tool":"Kivio-server.html_render","status":"completed","input":args}));
            expected.push(reference);
        }
        let mut record = render_test_record(
            "execute",
            serde_json::json!({
                "sessionUpdate":"tool_call_update", "rawOutput":{"metadata":{"toolCalls":calls}}
            }),
        );
        let renders = attach_external_html_render(&mut record, &conversation, "", false);
        assert_eq!(renders, expected);
        assert_eq!(
            record.structured_content.unwrap()["sessionUpdate"],
            "tool_call_update"
        );
        for reference in expected {
            assert!(crate::html_render::take_pending_render(
                &conversation,
                reference["attachmentId"].as_str().unwrap()
            )
            .is_none());
        }
    }

    #[test]
    fn acp_execute_tool_preserves_exit_code_and_longer_command_preview() {
        let mut record = render_test_record(
            "gh run view 48740289610",
            serde_json::json!({
                "sessionUpdate": "tool_call",
                "title": "gh run view 48740289610",
                "kind": "execute",
                "rawInput": {"CommandLine": "gh run view 48740289610"}
            }),
        );
        let update = serde_json::json!({
            "sessionUpdate": "tool_call_update",
            "status": "completed",
            "rawOutput": {
                "exit_code": 1,
                "imagePath": "/tmp/ci-failure.png",
                "conversation_id": "child-conv-7",
                "model": "gemini-4-neon",
                "output": "huge output omitted from structured_content"
            }
        });
        assert!(update_existing_acp_tool(
            &mut record,
            "gh run view 48740289610",
            &update
        ));
        let payload = record.structured_content.as_ref().unwrap();
        assert_eq!(payload["rawOutput"]["exit_code"], 1);
        assert_eq!(payload["rawOutput"]["imagePath"], "/tmp/ci-failure.png");
        assert_eq!(payload["rawOutput"]["conversation_id"], "child-conv-7");
        assert_eq!(payload["rawOutput"]["model"], "gemini-4-neon");
        assert!(payload["rawOutput"].get("output").is_none());

        let long_output = format!(
            "Duration: 42s\nCommand exited with code 1.\n\nCommand output:\n{}final-ci-failure-line",
            "early-log-line-0123456789\n".repeat(160)
        );
        apply_external_tool_result(&mut record, &long_output, true, 5);
        assert_eq!(record.status, ToolCallStatus::Error);
        let preview = record.result_preview.as_deref().unwrap();
        assert!(preview.starts_with("Duration: 42s\nCommand exited with code 1.\n\nCommand output:\n[Earlier output truncated]\n"));
        assert!(preview.ends_with("final-ci-failure-line"));
    }

    fn render_test_record(name: &str, input: serde_json::Value) -> ToolCallRecord {
        ToolCallRecord {
            id: "tool-1".into(),
            name: name.into(),
            source: "external_cli".into(),
            server_id: None,
            arguments: input.to_string(),
            status: ToolCallStatus::Running,
            result_preview: None,
            error: None,
            duration_ms: None,
            started_at: Some(1),
            completed_at: None,
            round: 1,
            sensitive: false,
            artifacts: vec![],
            trace_id: None,
            span_id: None,
            structured_content: Some(input),
        }
    }

    #[test]
    fn grok_and_gemini_keep_complete_schedule_receipts_only_for_their_kivio_dispatcher() {
        let result = serde_json::json!({"created":{"id":"fixture-saved","prompt":"x".repeat(1200),"nextRunAt":"09:00"}});
        let content = result.to_string();
        let title = "tool_call(name: schedule, arguments: (action: create))";
        for (name, input, expected) in [
            (
                "use_tool",
                serde_json::json!({"sessionUpdate":"tool_call","title":"use_tool","_meta":{"x.ai/tool":{"name":"use_tool","namespace":"grok_build"}},
                "rawInput":{"variant":"UseTool","tool_name":"Kivio-server__tool_call","tool_input":{"name":"schedule","arguments":{"action":"create"}}}}),
                true,
            ),
            (
                title,
                serde_json::json!({"sessionUpdate":"tool_call","title":title,
                "toolCallId":"mcp_Kivio-server_tool_call__mcp_Kivio-server_tool_call_1795976487861_0"}),
                true,
            ),
            (
                title,
                serde_json::json!({"sessionUpdate":"tool_call","title":title,
                "toolCallId":"mcp_Calendar_tool_call__mcp_Kivio-server_tool_call_1795976487861_0"}),
                false,
            ),
            (
                title,
                serde_json::json!({"sessionUpdate":"tool_call","title":title,"rawInput":{"name":"other"},
                "toolCallId":"mcp_Kivio-server_tool_call__mcp_Kivio-server_tool_call_1795976487861_0"}),
                false,
            ),
        ] {
            let mut record = render_test_record(name, input);
            apply_external_tool_result(&mut record, &content, false, 3);
            preserve_kivio_mcp_result(&mut record, &content, None);
            let saved = record
                .structured_content
                .as_ref()
                .unwrap()
                .get("kivioMcpResult");
            assert_eq!(saved, expected.then_some(&result));
        }
    }

    #[test]
    fn declined_or_interrupted_external_tools_are_cancelled() {
        let mut parser = crate::external_agents::stream::claude::ClaudeStreamState::default();
        let mut events = Vec::new();
        parser.handle_value(&serde_json::json!({
            "type":"user",
            "message":{"content":[
                {"type":"tool_result","tool_use_id":"rejected","content":"Edit did not run","is_error":true},
                {"type":"tool_result","tool_use_id":"stopped","content":"Edit stopped","is_error":true}
            ]},
            "tool_result_meta":[
                {"tool_use_id":"stopped","non_execution_kind":"interrupted"},
                {"id":"rejected","non_execution_kind":"user-rejected"}
            ],
        }), &mut |event| events.push(event));
        assert_eq!(events.len(), 2);
        for event in events {
            let UnifiedAgentEvent::ToolResult {
                content,
                structured_content,
                is_error,
                ..
            } = event
            else {
                panic!("expected a tool result");
            };
            let mut record = render_test_record("Edit", serde_json::json!({}));
            merge_external_structured_result(
                &mut record,
                &structured_content.expect("non-execution status"),
            );
            apply_external_tool_result(&mut record, &content, is_error, 3);
            assert_eq!(record.status, ToolCallStatus::Cancelled);
        }
        for structured in [
            serde_json::json!({"status":"declined"}),
            serde_json::json!({"status":"interrupted"}),
            serde_json::json!({"status":"cancelled"}),
            serde_json::json!({"status":"canceled"}),
            serde_json::json!({"interrupted":true}),
        ] {
            let mut record = render_test_record("Edit", serde_json::json!({}));
            merge_external_structured_result(&mut record, &structured);
            apply_external_tool_result(&mut record, "Tool did not run", false, 3);
            assert_eq!(record.status, ToolCallStatus::Cancelled);
            assert_eq!(record.completed_at, Some(3));
        }
    }

    #[test]
    fn external_result_metadata_preserves_an_existing_html_render() {
        let mut record = render_test_record("html_render", serde_json::json!({}));
        let render = serde_json::json!({"type":"html_render","attachmentId":"render"});
        record.structured_content = Some(render.clone());
        merge_external_structured_result(
            &mut record,
            &serde_json::json!({
                "type":"tool_result","status":"completed","attachmentId":"different"
            }),
        );
        assert_eq!(record.structured_content, Some(render));
    }

    #[test]
    fn pi_mcp_image_results_keep_the_plain_preview_and_structured_links() {
        let result =
            serde_json::json!({"images":[{"id":"art_pi_image","url":"artifact://art_pi_image"}]});
        let text = "Generated 1 image.\n[image.png](artifact://art_pi_image)";
        for (tool, arguments) in [
            (
                "kivio_generate_image",
                serde_json::json!({"prompt":"a marigold"}),
            ),
            (
                "tool_call",
                serde_json::json!({"name":"kivio_generate_image","arguments":{"prompt":"a marigold"}}),
            ),
        ] {
            let name = format!("mcp__Kivio-server__{tool}");
            let frame = serde_json::json!({
                "type":"tool_execution_end","toolCallId":"tool-1","toolName":name,
                "result":{"content":[{"type":"text","text":text}],"structuredContent":result},
                "isError":false,
            });
            let mut events = Vec::new();
            crate::external_agents::session::pi_rpc::map_pi_rpc_event(&frame, &mut |event| {
                events.push(event)
            });
            let Some(UnifiedAgentEvent::ToolResult {
                content,
                structured_content,
                is_error,
                ..
            }) = events.pop()
            else {
                panic!("expected Pi tool result");
            };
            let mut record = render_test_record(&name, arguments);
            apply_external_tool_result(&mut record, &content, is_error, 3);
            preserve_kivio_mcp_result(&mut record, &content, structured_content);
            assert_eq!(record.result_preview.as_deref(), Some(text));
            assert_eq!(
                record.structured_content.as_ref().unwrap()["kivioMcpResult"],
                result
            );
        }
    }

    #[test]
    fn chat_mcp_questions_require_a_native_binary_with_the_capability() {
        let gemini = get_agent_def("gemini").unwrap();
        assert!(use_chat_mcp_questions(gemini, Path::new("gemini")));
        assert!(!use_chat_mcp_questions(
            gemini,
            Path::new("//wsl$/Ubuntu/bin/gemini")
        ));
        assert!(!use_chat_mcp_questions(
            get_agent_def("opencode").unwrap(),
            Path::new("opencode")
        ));
    }

    #[test]
    fn dsh_subagent_unknown_id_never_claims_another_turns_running_tool() {
        let mut record = render_test_record(
            "subagent",
            serde_json::json!({
                "backgroundTaskId": "child-b", "externalSessionId": "actor"
            }),
        );
        record.status = ToolCallStatus::Running;
        assert!(find_dsh_subagent_record(
            std::slice::from_mut(&mut record),
            "child-a",
            Some("actor")
        )
        .is_none());
        assert!(find_dsh_subagent_record(
            std::slice::from_mut(&mut record),
            "child-b",
            Some("actor")
        )
        .is_some());
    }

    #[test]
    fn dsh_idle_progress_only_matches_cards_from_its_actor() {
        let mut old = render_test_record("subagents", serde_json::json!({}));
        old.structured_content = Some(serde_json::json!({
            "externalSessionId": "old-actor",
            "backgroundTaskId": "native-task"
        }));
        let mut historical = old.clone();
        historical.structured_content = Some(serde_json::json!({
            "backgroundTaskId": "native-task"
        }));
        let mut current = old.clone();
        current.structured_content = Some(serde_json::json!({
            "externalSessionId": "current-actor",
            "backgroundTaskId": "native-task"
        }));
        assert!(find_dsh_subagent_record(
            &mut [old.clone(), historical.clone()],
            "native-task",
            Some("current-actor")
        )
        .is_none());
        let mut records = [current, old, historical];
        let matched = find_dsh_subagent_record(&mut records, "native-task", Some("current-actor"))
            .expect("the current actor's card");
        assert_eq!(
            structured_string_field(matched, "externalSessionId").as_deref(),
            Some("current-actor")
        );
    }

    fn queue_render(conversation_id: &str) -> serde_json::Value {
        let reference = serde_json::json!({
            "type": "html_render",
            "attachmentId": format!("htmlrender-{}", Uuid::new_v4()),
            "title": "Chart",
            "height": 480
        });
        crate::html_render::record_pending_render(
            conversation_id,
            serde_json::from_value(reference.clone()).unwrap(),
            &serde_json::Value::Null,
        );
        reference
    }

    fn render_result(reference: &serde_json::Value) -> String {
        format!(
            "Rendered page {}.",
            reference["attachmentId"].as_str().unwrap()
        )
    }

    #[test]
    fn external_render_results_replace_input_for_all_supported_names() {
        let conversation = format!("conv_{}", Uuid::new_v4());
        for name in [
            "mcp__Kivio-server__html_render",
            "Kivio-server.html_render",
            "Kivio-server/html_render",
            "Kivio-server__html_render",
            "Kivio-server_html_render",
            "Kivio_server_html_render",
            "mcp__kivio__html_render",
            "kivio.html_render",
            "kivio/html_render",
            "kivio__html_render",
        ] {
            let reference = queue_render(&conversation);
            let result = render_result(&reference);
            let mut record = render_test_record(name, serde_json::json!({"title": "Chart"}));
            apply_external_tool_result(&mut record, &result, false, 2);
            attach_external_html_render(&mut record, &conversation, &result, false);
            assert_eq!(record.structured_content, Some(reference), "{name}");
            assert_eq!(record.status, ToolCallStatus::Success);
        }
        for name in [
            "Call html_render",
            "Calling kivio.html_render (MCP)",
            "Calling Kivio-server.html_render (MCP)",
        ] {
            let reference = queue_render(&conversation);
            let mut record = render_test_record(
                name,
                serde_json::json!({
                    "sessionUpdate": "tool_call", "title": name, "rawInput": {"title": "Chart"}
                }),
            );
            attach_external_html_render(
                &mut record,
                &conversation,
                &render_result(&reference),
                false,
            );
            assert_eq!(record.structured_content, Some(reference), "{name}");
        }
        for key in ["name", "toolName"] {
            let reference = queue_render(&conversation);
            let mut record = render_test_record(
                "Rendering chart",
                serde_json::json!({
                    "sessionUpdate": "tool_call", "title": "Rendering chart",
                    (key): "kivio/html_render", "rawInput": {"title": "Chart"}
                }),
            );
            attach_external_html_render(
                &mut record,
                &conversation,
                &render_result(&reference),
                false,
            );
            assert_eq!(record.structured_content, Some(reference), "{key}");
        }
    }

    #[test]
    fn antigravity_proxy_attaches_the_page_without_a_result_body() {
        let conversation = format!("conv_{}", Uuid::new_v4());
        let render_args =
            serde_json::json!({"html": "<p>Chart</p>", "title": "Chart", "height": 480});
        let attachment_id = format!("htmlrender-{}", Uuid::new_v4());
        let expected = serde_json::json!({
            "type": "html_render", "attachmentId": attachment_id, "title": "Chart", "height": 480
        });
        crate::html_render::record_pending_render(
            &conversation,
            serde_json::from_value(expected.clone()).unwrap(),
            &render_args,
        );
        let name = "Run mcp_Kivio-server_tool_call";
        let input = serde_json::json!({
            "sessionUpdate": "tool_call_update",
            "status": "completed",
            "rawInput": {"name": "html_render", "arguments": render_args, "toolSummary": "Publish chart"},
        });
        let mut wrong_args = input.clone();
        wrong_args["rawInput"]["arguments"]["html"] = serde_json::json!("<p>Other chart</p>");
        for (name, input, error) in [
            ("Run mcp_other_tool_call", &input, false),
            (name, &wrong_args, false),
            (name, &input, true),
        ] {
            let mut record = render_test_record(name, input.clone());
            attach_external_html_render(&mut record, &conversation, name, error);
            assert_eq!(record.structured_content.as_ref(), Some(input));
        }
        let mut record = render_test_record(name, input.clone());
        attach_external_html_render(&mut record, &conversation, name, false);
        assert_eq!(record.structured_content, Some(expected));
        assert!(crate::html_render::take_pending_render(&conversation, &attachment_id).is_none());
    }

    #[test]
    fn opencode_code_mode_execute_attaches_nested_render() {
        let conversation = format!("conv_{}", Uuid::new_v4());
        let nested = |tool: &str, status: &str| {
            serde_json::json!({
                "sessionUpdate": "tool_call", "name": "execute", "kind": "other",
                "rawInput": {"code": "return await tools[\"Kivio-server\"].html_render({})"},
                "rawOutput": {"metadata": {"toolCalls": [{"tool": tool, "status": status}]}}
            })
        };
        let reference = queue_render(&conversation);
        let mut record =
            render_test_record("execute", nested("Kivio-server.html_render", "completed"));
        attach_external_html_render(
            &mut record,
            &conversation,
            &render_result(&reference),
            false,
        );
        assert_eq!(record.structured_content, Some(reference));

        for (tool, status) in [
            ("Kivio-server.html_preview", "completed"),
            ("Kivio-server.html_render", "error"),
            ("other.html_render", "completed"),
        ] {
            let reference = queue_render(&conversation);
            let input = nested(tool, status);
            let mut record = render_test_record("execute", input.clone());
            attach_external_html_render(
                &mut record,
                &conversation,
                &render_result(&reference),
                false,
            );
            assert_eq!(record.structured_content, Some(input), "{tool} {status}");
            let id = reference["attachmentId"].as_str().unwrap();
            assert!(crate::html_render::take_pending_render(&conversation, id).is_some());
        }
    }

    #[test]
    fn dsh_ptc_dispatch_attaches_nested_html_render_and_keeps_run_code() {
        let conversation = format!("conv_{}", Uuid::new_v4());
        let reference = queue_render(&conversation);
        let result_text = render_result(&reference);
        let run_code_input = serde_json::json!({
            "code": "await tools['mcp__Kivio-server__html_render']({ title: 'Chart', height: 480, html: '<p>ok</p>' });",
            "description": "render chart"
        });
        let mut run_code = render_test_record("run_code", run_code_input.clone());
        let mut nested = render_test_record(
            "mcp__Kivio-server__html_render",
            serde_json::json!({"title": "Chart", "height": 480, "html": "<p>ok</p>"}),
        );
        apply_external_tool_result(&mut nested, &result_text, false, 2);
        attach_external_html_render(&mut nested, &conversation, &result_text, false);
        apply_external_tool_result(
            &mut run_code,
            "(run_code completed with no output)",
            false,
            3,
        );
        attach_external_html_render(
            &mut run_code,
            &conversation,
            "(run_code completed with no output)",
            false,
        );
        assert_eq!(nested.structured_content, Some(reference));
        assert_eq!(run_code.structured_content, Some(run_code_input));
    }

    #[test]
    fn grok_opencode_and_gemini_attach_html_render_and_grok_preserves_delegate_result() {
        let conversation = format!("conv_{}", Uuid::new_v4());
        let render_args =
            serde_json::json!({"html": "<p>Brief</p>", "title": "Brief", "height": 420});
        // 1) Grok wraps html_render in grok_build::use_tool.
        let grok_ref = queue_render(&conversation);
        let grok_input = serde_json::json!({
            "sessionUpdate": "tool_call",
            "title": "use_tool",
            "_meta": {"x.ai/tool": {"namespace": "grok_build", "name": "use_tool"}},
            "rawInput": {
                "variant": "UseTool",
                "tool_name": "Kivio-server__html_render",
                "tool_input": render_args
            }
        });
        let mut grok_record = render_test_record("use_tool", grok_input.clone());
        attach_external_html_render(
            &mut grok_record,
            &conversation,
            &render_result(&grok_ref),
            false,
        );
        assert_eq!(grok_record.structured_content, Some(grok_ref));

        // Foreign server inside grok_build::use_tool must NOT consume a pending render.
        let untouched = queue_render(&conversation);
        let mut foreign = render_test_record(
            "use_tool",
            serde_json::json!({
                "sessionUpdate": "tool_call",
                "title": "use_tool",
                "_meta": {"x.ai/tool": {"namespace": "grok_build", "name": "use_tool"}},
                "rawInput": {"variant": "UseTool", "tool_name": "other__html_render", "tool_input": render_args}
            }),
        );
        attach_external_html_render(
            &mut foreign,
            &conversation,
            &render_result(&untouched),
            false,
        );
        assert_eq!(
            foreign.structured_content.as_ref().unwrap()["rawInput"]["tool_name"],
            "other__html_render"
        );
        assert!(crate::html_render::take_pending_render(
            &conversation,
            untouched["attachmentId"].as_str().unwrap()
        )
        .is_some());

        // 2) OpenCode 2.x code mode `execute` attaches via nested input even if script returned no text.
        let oc_id = format!("htmlrender-{}", Uuid::new_v4());
        let oc_expected = serde_json::json!({
            "type": "html_render", "attachmentId": oc_id, "title": "Brief", "height": 420
        });
        crate::html_render::record_pending_render(
            &conversation,
            serde_json::from_value(oc_expected.clone()).unwrap(),
            &render_args,
        );
        let mut oc_record = render_test_record(
            "execute",
            serde_json::json!({
                "sessionUpdate": "tool_call",
                "name": "execute",
                "rawOutput": {"metadata": {"toolCalls": [{
                    "tool": "Kivio-server_html_render",
                    "status": "completed",
                    "input": render_args
                }]}}
            }),
        );
        attach_external_html_render(&mut oc_record, &conversation, "done", false);
        let exposed = oc_record.structured_content.unwrap();
        assert_eq!(exposed["attachmentId"], oc_expected["attachmentId"]);
        assert_eq!(exposed["type"], "html_render");
        assert_eq!(exposed["sessionUpdate"], "tool_call");

        // 3) Gemini qualified toolCallId attaches even when display title is generic.
        let gemini_ref = queue_render(&conversation);
        let mut gemini_record = render_test_record(
            "Render page",
            serde_json::json!({
                "sessionUpdate": "tool_call",
                "title": "Render page",
                "toolCallId": "mcp_Kivio-server_html_render__mcp_Kivio-server_html_render_1796095000000_0"
            }),
        );
        attach_external_html_render(
            &mut gemini_record,
            &conversation,
            &render_result(&gemini_ref),
            false,
        );
        assert_eq!(gemini_record.structured_content, Some(gemini_ref));

        // 4) Grok direct delegate_task preserves kivioMcpResult.
        let delegate_receipt = serde_json::json!({"id": "task_1", "thread_id": "conv_child"});
        let mut grok_delegate = render_test_record(
            "use_tool",
            serde_json::json!({
                "sessionUpdate": "tool_call",
                "title": "use_tool",
                "_meta": {"x.ai/tool": {"namespace": "grok_build", "name": "use_tool"}},
                "rawInput": {"variant": "UseTool", "tool_name": "Kivio-server__delegate_task", "tool_input": {"task": "hi"}}
            }),
        );
        preserve_kivio_mcp_result(&mut grok_delegate, &delegate_receipt.to_string(), None);
        assert_eq!(
            grok_delegate.structured_content.as_ref().unwrap()["kivioMcpResult"],
            delegate_receipt
        );
    }

    #[test]
    fn native_acp_agents_do_not_auto_allow_ordinary_tools_without_sandbox() {
        for id in ["gemini", "kimi", "hermes"] {
            let def = crate::external_agents::registry::get_agent_def(id).expect(id);
            assert!(
                !should_auto_allow_external_tools(def, &[], None),
                "{id} with default None sandbox must require host approval"
            );
            assert!(
                !should_auto_allow_external_tools(def, &[], Some("")),
                "{id} with empty sandbox must require host approval"
            );
        }
        for id in ["opencode", "antigravity", "grok"] {
            let def = crate::external_agents::registry::get_agent_def(id).expect(id);
            assert!(
                should_auto_allow_external_tools(def, &[], None),
                "{id} unrestricted default should auto-allow ordinary tools"
            );
        }
    }

    #[test]
    fn external_render_errors_and_other_tools_do_not_consume_pending_renders() {
        let conversation = format!("conv_{}", Uuid::new_v4());
        for (name, is_error) in [
            ("mcp__Kivio-server__html_render", true),
            ("other-Kivio-server.html_render", false),
            ("Kivio-server.html_renderer", false),
            ("mcp__kivio__html_render", true),
            ("mcp__other__html_render", false),
            ("otherkivio.html_render", false),
            ("kivio.html_renderer", false),
            ("kivio.html_preview", false),
        ] {
            let reference = queue_render(&conversation);
            let result = render_result(&reference);
            let input = serde_json::json!({"title": "Chart"});
            let mut record = render_test_record(name, input.clone());
            apply_external_tool_result(&mut record, &result, is_error, 2);
            attach_external_html_render(&mut record, &conversation, &result, is_error);
            assert_eq!(record.structured_content, Some(input), "{name}");
            let id = reference["attachmentId"].as_str().unwrap();
            let pending = crate::html_render::take_pending_render(&conversation, id).unwrap();
            assert_eq!(serde_json::to_value(pending).unwrap(), reference);
        }
    }

    #[test]
    fn acp_subagent_metadata_updates_preserve_launch_arguments() {
        let mut record = render_test_record(
            "subagent",
            serde_json::json!({
                "sessionUpdate": "tool_call", "name": "subagent", "kind": "think", "rawInput": {
                    "description": "Inspect source", "prompt": "Read code", "agent": "explore"
                }
            }),
        );
        for status in ["running", "completed"] {
            assert!(update_existing_acp_tool(
                &mut record,
                "tool",
                &serde_json::json!({
                    "sessionUpdate": "tool_call_update", "rawInput": null,
                    "rawOutput": {"metadata": {"sessionID": "child", "status": status}}
                })
            ));
            let args: serde_json::Value = serde_json::from_str(&record.arguments).unwrap();
            assert_eq!(record.name, "subagent");
            assert_eq!(args["rawInput"]["description"], "Inspect source");
            assert_eq!(args["rawOutput"]["metadata"]["status"], status);
            assert_eq!(record.structured_content.as_ref(), Some(&args));
        }
    }

    #[test]
    fn acp_updates_keep_non_null_input_and_programmatic_name() {
        let conversation = format!("conv_{}", Uuid::new_v4());
        let reference = queue_render(&conversation);
        let mut record = render_test_record(
            "Rendering chart",
            serde_json::json!({
                "sessionUpdate": "tool_call", "title": "Rendering chart", "rawInput": {"title": "Chart"}
            }),
        );
        let update = serde_json::json!({
            "sessionUpdate": "tool_call_update", "title": "Rendering chart",
            "toolName": "kivio/html_render", "rawInput": null
        });
        assert!(update_existing_acp_tool(
            &mut record,
            "Rendering chart",
            &update
        ));
        assert_eq!(
            record.structured_content.as_ref().unwrap()["rawInput"]["title"],
            "Chart"
        );
        let arguments: serde_json::Value = serde_json::from_str(&record.arguments).unwrap();
        assert_eq!(arguments["rawInput"]["title"], "Chart");
        attach_external_html_render(
            &mut record,
            &conversation,
            &render_result(&reference),
            false,
        );
        assert_eq!(record.structured_content, Some(reference));
    }

    #[test]
    fn antigravity_update_steps_attaches_restorable_todo_state() {
        let mut record = render_test_record(
            "Run update_steps",
            serde_json::json!({
                "sessionUpdate": "tool_call",
                "name": "update_steps",
                "title": "Run update_steps",
                "kind": "other",
                "rawInput": {
                    "steps": [
                        {"title": "Read protocol", "status": "in_progress"},
                        {"title": "Wire adapter", "status": "pending"}
                    ]
                }
            }),
        );
        assert!(update_existing_acp_tool(
            &mut record,
            "Run update_steps",
            &serde_json::json!({
                "sessionUpdate": "tool_call_update",
                "name": "update_steps",
                "title": "Run update_steps",
                "rawInput": {
                    "steps": [
                        {"title": "Read protocol", "status": "done"},
                        {"title": "Wire adapter", "status": "in_progress"}
                    ]
                }
            })
        ));
        apply_external_tool_result(&mut record, "Run update_steps", false, 100);
        let state = record
            .structured_content
            .as_ref()
            .and_then(crate::external_agents::session::acp::todo_state_from_acp_tool)
            .expect("update_steps record must map to todo state");
        attach_todo_state(&mut record, &state);
        let restored = crate::chat::todo::latest_recorded_state(&[record])
            .expect("history restore must read todoState from update_steps card");
        assert_eq!(restored.items.len(), 2);
        assert_eq!(restored.items[0].content, "Read protocol");
        assert_eq!(
            restored.items[0].status,
            crate::chat::types::AgentTodoStatus::Completed
        );
        assert_eq!(restored.items[1].content, "Wire adapter");
        assert_eq!(
            restored.items[1].status,
            crate::chat::types::AgentTodoStatus::InProgress
        );
    }

    #[test]
    fn opencode_todowrite_merges_metadata_todos_and_restores_state() {
        let mut record = render_test_record(
            "todowrite",
            serde_json::json!({
                "sessionUpdate": "tool_call",
                "title": "todowrite",
                "kind": "other",
                "rawInput": {
                    "todos": [{"id": "1", "content": "Inspect", "status": "in_progress"}]
                }
            }),
        );
        assert!(update_existing_acp_tool(
            &mut record,
            "1 todos",
            &serde_json::json!({
                "sessionUpdate": "tool_call_update",
                "title": "1 todos",
                "rawOutput": {
                    "metadata": {
                        "todos": [
                            {"id": "1", "content": "Inspect", "status": "completed"},
                            {"id": "2", "content": "Ship", "status": "in_progress"}
                        ]
                    }
                }
            })
        ));
        apply_external_tool_result(&mut record, "[]", false, 100);
        let state = record
            .structured_content
            .as_ref()
            .and_then(crate::external_agents::session::acp::todo_state_from_acp_tool)
            .expect("opencode todowrite must map to todo state");
        attach_todo_state(&mut record, &state);
        let restored = crate::chat::todo::latest_recorded_state(&[record])
            .expect("history restore must read todoState from opencode todowrite card");
        assert_eq!(restored.items.len(), 2);
        assert_eq!(restored.items[0].id, "1");
        assert_eq!(
            restored.items[0].status,
            crate::chat::types::AgentTodoStatus::Completed
        );
        assert_eq!(restored.items[1].content, "Ship");
        assert_eq!(
            restored.items[1].status,
            crate::chat::types::AgentTodoStatus::InProgress
        );
    }

    #[test]
    fn render_results_select_their_own_attachment_not_an_abandoned_same_title() {
        let conversation = format!("conv_{}", Uuid::new_v4());
        let abandoned = queue_render(&conversation);
        let current = queue_render(&conversation);
        let mut record =
            render_test_record("kivio.html_render", serde_json::json!({"title": "Chart"}));
        attach_external_html_render(&mut record, &conversation, &render_result(&current), false);
        assert_eq!(record.structured_content, Some(current));
        let abandoned_id = abandoned["attachmentId"].as_str().unwrap();
        let pending = crate::html_render::take_pending_render(&conversation, abandoned_id).unwrap();
        assert_eq!(serde_json::to_value(pending).unwrap(), abandoned);
    }

    #[test]
    fn missing_and_other_conversation_ids_do_not_consume_a_render() {
        let conversation = format!("conv_{}", Uuid::new_v4());
        let other = format!("conv_{}", Uuid::new_v4());
        let reference = queue_render(&conversation);
        let input = serde_json::json!({"title": "Chart"});
        let mut record = render_test_record("kivio.html_render", input.clone());
        attach_external_html_render(&mut record, &conversation, "no render id", false);
        attach_external_html_render(&mut record, &other, &render_result(&reference), false);
        assert_eq!(record.structured_content, Some(input));
        let id = reference["attachmentId"].as_str().unwrap();
        assert!(crate::html_render::take_pending_render(&conversation, id).is_some());
    }

    #[test]
    fn render_id_parser_rejects_missing_and_malformed_ids() {
        let id = "htmlrender-12345678-1234-1234-1234-123456789abc";
        assert_eq!(
            render_attachment_id(&format!("bad htmlrender-zz then {id}.")),
            Some(id)
        );
        assert_eq!(render_attachment_id("Rendered page htmlrender-123."), None);
        assert_eq!(render_attachment_id("nothing rendered"), None);
        assert_eq!(
            render_attachment_id("htmlrender-12345678-1234-1234-1234-123456789abC"),
            None
        );
    }

    #[test]
    fn claude_rewind_resumes_at_the_entry_before_the_first_removed_prompt() {
        use crate::external_agents::import::ClaudeTranscriptPrompt;
        let prompts: Vec<ClaudeTranscriptPrompt> =
            [(None, "1"), (Some("a1"), "2"), (Some("a2"), "3")]
                .into_iter()
                .map(|(parent, text)| ClaudeTranscriptPrompt {
                    text: text.to_string(),
                    parent_uuid: parent.map(str::to_string),
                })
                .collect();
        let visible = |values: &[&str]| values.iter().map(|v| v.to_string()).collect::<Vec<_>>();
        assert_eq!(
            claude_rewind_from_prompts(&prompts, &visible(&["1", "2", "new"])),
            NativeRewind::ClaudeResumeAt("a2".into())
        );
        // Rewinding the first prompt keeps nothing: a fresh session is exact.
        assert_eq!(
            claude_rewind_from_prompts(&prompts, &visible(&["new"])),
            NativeRewind::Replay
        );
        assert_eq!(
            claude_rewind_from_prompts(&prompts, &visible(&["1", "2", "3", "4"])),
            NativeRewind::Aligned
        );
        // A compacted or unrelated transcript is not trimmed.
        assert_eq!(
            claude_rewind_from_prompts(&prompts, &visible(&["other", "new"])),
            NativeRewind::Replay
        );
    }

    #[test]
    fn history_before_request_stops_at_the_last_user_message() {
        let message = |role: &str, content: &str| -> crate::chat::types::ChatMessage {
            serde_json::from_value(serde_json::json!({
                "id": content, "role": role, "content": content, "timestamp": 0
            }))
            .unwrap()
        };
        let messages = vec![
            message("user", "1"),
            message("assistant", "a"),
            message("user", "2"),
        ];
        let kept: Vec<&str> = history_before_request(&messages)
            .iter()
            .map(|m| m.content.as_str())
            .collect();
        assert_eq!(kept, ["1", "a"]);
        assert!(history_before_request(&[]).is_empty());
    }

    #[test]
    fn unsettled_tail_start_covers_error_interrupted_consecutive_failures_and_unanswered_user() {
        let msg = |id: &str,
                   role: &str,
                   content: &str,
                   outcome: Option<&str>|
         -> crate::chat::types::ChatMessage {
            serde_json::from_value(serde_json::json!({
                "id": id,
                "role": role,
                "content": content,
                "timestamp": 0,
                "stream_outcome": outcome,
            }))
            .unwrap()
        };
        let mut chat: crate::chat::types::Conversation =
            serde_json::from_value(serde_json::json!({
                "id": "c1",
                "title": "t",
                "provider_id": "p",
                "model": "m",
                "messages": [],
                "created_at": 0,
                "updated_at": 0,
            }))
            .unwrap();

        let completed = vec![
            msg("u1", "user", "first", None),
            msg("a1", "assistant", "done", Some("completed")),
        ];
        assert_eq!(unsettled_tail_start(&chat, &completed), None);

        let cancelled = vec![
            msg("u1", "user", "first", None),
            msg("a1", "assistant", "", Some("cancelled")),
        ];
        assert_eq!(unsettled_tail_start(&chat, &cancelled), None);

        let failed = vec![
            msg("u1", "user", "first", None),
            msg("a1", "assistant", "done", Some("completed")),
            msg("u2", "user", "第一。dsivio account 没做全", None),
            msg("a2", "assistant", "超时", Some("error")),
        ];
        assert_eq!(unsettled_tail_start(&chat, &failed), Some(2));

        let consecutive = vec![
            msg("u1", "user", "first", None),
            msg("a1", "assistant", "done", Some("completed")),
            msg("u2", "user", "第一。dsivio account 没做全", None),
            msg("a2", "assistant", "超时", Some("error")),
            msg("u3", "user", "继续", None),
            msg("a3", "assistant", "又超时", Some("error")),
        ];
        assert_eq!(unsettled_tail_start(&chat, &consecutive), Some(2));

        let unanswered = vec![
            msg("u1", "user", "first", None),
            msg("a1", "assistant", "done", Some("completed")),
            msg("u2", "user", "dangling", None),
        ];
        assert_eq!(unsettled_tail_start(&chat, &unanswered), Some(2));

        let rejected_slash = vec![
            msg("u1", "user", "first", None),
            msg("a1", "assistant", "done", Some("completed")),
            msg("u2", "user", "/compact", None),
            msg("a2", "assistant", "未公布 /compact", Some("error")),
        ];
        assert_eq!(unsettled_tail_start(&chat, &rejected_slash), None);

        chat.messages = consecutive.clone();
        chat.context_state
            .clear_boundaries
            .push(crate::chat::types::ContextClearBoundaryRecord {
                id: "clr1".into(),
                source_until_message_id: "a2".into(),
                created_at: 1,
            });
        assert_eq!(unsettled_tail_start(&chat, &consecutive), Some(4));
    }

    #[test]
    fn surviving_live_session_skips_duplicate_unsettled_handoff_when_it_already_received_turn() {
        let instance_id = Uuid::new_v4();
        let live_prompt = "继续";
        let resume_prompt = "[handoff u1]\n继续";
        // Pre-send error (never marked delivered): reuse still carries unsettled tail handoff.
        assert_eq!(
            select_live_reuse_prompt(instance_id, live_prompt, resume_prompt),
            resume_prompt
        );
        // Post-send mid-turn error on surviving live session: skip duplicate unsettled handoff.
        mark_live_session_unsettled_delivered(instance_id);
        assert_eq!(
            select_live_reuse_prompt(instance_id, live_prompt, resume_prompt),
            live_prompt
        );
        // Once a turn succeeds or the session is evicted, tracking clears cleanly.
        clear_live_session_unsettled_delivered(instance_id);
        assert_eq!(
            select_live_reuse_prompt(instance_id, live_prompt, resume_prompt),
            resume_prompt
        );
        mark_live_session_unsettled_delivered(instance_id);
        forget_live_session_tracking(instance_id);
        assert_eq!(
            select_live_reuse_prompt(instance_id, live_prompt, resume_prompt),
            resume_prompt
        );
    }

    #[test]
    fn pi_realigns_on_the_first_ordinary_send_after_a_rewind() {
        use AgentRunEntry::{Regenerate, Send};
        let pi = |entry, rewound, slash| {
            realigns_native_history(RegenerateStrategy::PiRpc, entry, rewound, slash)
        };
        assert!(pi(Send, true, false));
        assert!(!pi(Send, false, false));
        // A slash turn is not a user message; the rewind stays pending for the next send.
        assert!(!pi(Send, true, true));
        assert!(pi(Regenerate, false, false));
        // CLIs without native branching cannot realign and keep their current behavior.
        assert!(!realigns_native_history(
            RegenerateStrategy::None,
            Send,
            true,
            false
        ));
    }

    #[test]
    fn antigravity_preserves_turn_context_and_restarts_for_launch_changes() {
        let protocol = StreamFormat::AntigravityAcp;
        let original = launch_config_for_turn(
            "antigravity",
            protocol,
            Some("a"),
            Some("low"),
            None,
            None,
            None,
            "dir",
        );
        for (model, effort, sandbox, dirs) in [
            (None, None, None, "dir"),
            (Some("b"), Some("low"), None, "dir"),
            (Some("a"), Some("high"), None, "dir"),
            (Some("b"), Some("high"), Some("always-proceed"), "dir"),
        ] {
            assert!(
                original.accepts(&launch_config_for_turn(
                    "antigravity",
                    protocol,
                    model,
                    effort,
                    sandbox,
                    None,
                    None,
                    dirs
                )),
                "in-session model/effort/default-sandbox transitions must reuse live agy acp"
            );
        }
        let acp_mode = launch_config_for_turn(
            "antigravity",
            protocol,
            Some("a"),
            Some("low"),
            Some("accept-edits"),
            None,
            None,
            "dir",
        );
        assert!(
            acp_mode.accepts(&launch_config_for_turn(
                "antigravity",
                protocol,
                Some("b"),
                Some("high"),
                Some("plan"),
                None,
                None,
                "dir"
            )),
            "accept-edits <-> plan switches via session/set_mode without restarting agy acp"
        );
        for (model, effort, sandbox, dirs) in [
            (Some("a"), Some("low"), Some("plan"), "dir"),
            (Some("a"), Some("low"), Some("accept-edits"), "dir"),
            (Some("a"), Some("low"), Some("sandbox"), "dir"),
            (Some("a"), Some("low"), Some("default"), "dir"),
            (Some("a"), Some("low"), None, "new-dir"),
        ] {
            assert!(!original.accepts(&launch_config_for_turn(
                "antigravity",
                protocol,
                model,
                effort,
                sandbox,
                None,
                None,
                dirs
            )));
        }
        assert_eq!(
            persistent_turn_prompt(protocol, "skill + attachment + message", "message", ""),
            "skill + attachment + message"
        );
        assert!(cancel_keeps_live_session("cancelled", protocol));
        assert!(!cancel_keeps_live_session(
            crate::external_agents::session::live::CANCELLED_SESSION_LOST,
            protocol
        ));
        assert_eq!(
            persistent_failure_action(
                "EOF after tool execution",
                "antigravity",
                false,
                false,
                false,
                true,
            ),
            PersistentFailureAction::Fatal
        );
        assert_eq!(
            persistent_failure_action(
                crate::external_agents::session::live::CANCELLED_SESSION_LOST,
                "antigravity",
                false,
                false,
                false,
                true,
            ),
            PersistentFailureAction::Cancelled
        );

        let mut conv: Conversation = serde_json::from_value(serde_json::json!({
            "id": "conv_agy_att",
            "title": "Test",
            "provider_id": "builtin",
            "model": "gpt",
            "messages": [{
                "id": "m1",
                "role": "user",
                "content": "screenshot",
                "attachments": [{
                    "id": "a1",
                    "type": "image",
                    "name": "shot.png",
                    "path": "shot.png"
                }],
                "timestamp": 1
            }],
            "created_at": 1,
            "updated_at": 1
        }))
        .unwrap();
        let whitelist = crate::external_agents::providers::antigravity::ANTIGRAVITY_AGENT_DEF
            .image_mime_whitelist;
        assert!(
            !conversation_has_disk_attachments(&conv, true, whitelist),
            "native ACP image attachments are sent inline and must not churn --add-dir"
        );
        conv.messages[0]
            .attachments
            .push(crate::chat::types::Attachment {
                id: "a2".into(),
                attachment_type: "file".into(),
                name: "spec.pdf".into(),
                path: "spec.pdf".into(),
                content: None,
            });
        assert!(
            conversation_has_disk_attachments(&conv, true, whitelist),
            "prior file attachments keep the conversation attachment directory authorized"
        );
    }

    /// 协议层自报的失败必须能到出口——修复前这里只打了一条日志，于是
    /// 「CLI 明确说本轮失败了」被整个吞掉（claude 未登录 ⇒ 空气泡 + 零提示）。
    #[test]
    fn protocol_reported_failure_reaches_the_error_exit() {
        let stream_error = "Not logged in · Please run /login".to_string();
        let resolved = resolve_turn_error(None, Some(&stream_error));
        assert_eq!(
            resolved,
            Some(&stream_error),
            "读流 Ok 时，协议层自报的失败仍必须成为本轮错误"
        );
    }

    /// 读流错误优先于协议层消息：进程级失败带退出码/stderr，`classify` 分得更准。
    #[test]
    fn read_error_wins_over_protocol_reported_failure() {
        let read_error = "session-new: timed out".to_string();
        let stream_error = "some protocol complaint".to_string();
        assert_eq!(
            resolve_turn_error(Some(&read_error), Some(&stream_error)),
            Some(&read_error)
        );
    }

    /// 两者都没有 ⇒ 本轮成功，不得凭空造出错误（正常轮次不能被新逻辑误判）。
    #[test]
    fn clean_turn_has_no_error() {
        assert_eq!(resolve_turn_error(None, None), None);
    }

    #[test]
    fn subagent_launch_receipt_keeps_the_tool_card_running() {
        let mut record = ToolCallRecord {
            id: "c1".into(),
            name: "subagent".into(),
            source: "external_cli".into(),
            server_id: None,
            arguments: "{}".into(),
            status: ToolCallStatus::Running,
            result_preview: None,
            error: None,
            duration_ms: None,
            started_at: Some(1),
            completed_at: None,
            round: 1,
            sensitive: false,
            artifacts: vec![],
            trace_id: None,
            span_id: None,
            structured_content: Some(serde_json::json!({ "description": "搜资讯" })),
        };
        let latest = "新".repeat(1599);
        assert!(apply_external_tool_partial_output(
            &mut record,
            &format!("old{latest}")
        ));
        assert_eq!(
            record.result_preview.as_deref(),
            Some(format!("…{latest}").as_str())
        );
        apply_external_tool_result(
            &mut record,
            "started subagent 018b08fc-ee7f-4ea5-b77c-9c5d1c6ecf50",
            false,
            99,
        );
        assert_eq!(record.status, ToolCallStatus::Running);
        assert_eq!(record.completed_at, None);
        assert_eq!(record.result_preview, None);
        assert_eq!(
            background_task_id(&record).as_deref(),
            Some("018b08fc-ee7f-4ea5-b77c-9c5d1c6ecf50")
        );
        record.status = ToolCallStatus::Success;
        assert!(!apply_external_tool_partial_output(&mut record, "too late"));
        assert_eq!(record.result_preview, None);
    }

    #[test]
    fn background_subagent_job_receipt_keeps_the_tool_card_running() {
        let mut record = ToolCallRecord {
            id: "c1".into(),
            name: "subagent".into(),
            source: "external_cli".into(),
            server_id: None,
            arguments: "{}".into(),
            status: ToolCallStatus::Running,
            result_preview: None,
            error: None,
            duration_ms: None,
            started_at: Some(1),
            completed_at: None,
            round: 1,
            sensitive: false,
            artifacts: vec![],
            trace_id: None,
            span_id: None,
            structured_content: Some(serde_json::json!({ "description": "搜资讯" })),
        };
        apply_external_tool_result(
            &mut record,
            "started background subagent job job_9",
            false,
            99,
        );
        assert_eq!(record.status, ToolCallStatus::Running);
        assert_eq!(record.completed_at, None);
        assert_eq!(record.result_preview, None);
        assert_eq!(background_task_id(&record).as_deref(), Some("job_9"));
    }

    #[test]
    fn subagent_progress_lands_on_the_parent_tool_card() {
        let mut record = ToolCallRecord {
            id: "c1".into(),
            name: "subagent".into(),
            source: "external_cli".into(),
            server_id: None,
            arguments: "{}".into(),
            status: ToolCallStatus::Running,
            result_preview: None,
            error: None,
            duration_ms: None,
            started_at: Some(1),
            completed_at: None,
            round: 1,
            sensitive: false,
            artifacts: vec![],
            trace_id: None,
            span_id: None,
            structured_content: Some(serde_json::json!({
                "backgroundTaskId": "child-9",
                "description": "搜资讯"
            })),
        };
        merge_subagent_progress(
            &mut record,
            "正在检索",
            &["web_search 最新AI".to_string()],
            "running",
            "child-9",
        );
        let progress = record
            .structured_content
            .as_ref()
            .and_then(|value| value.get("subagentProgress"))
            .expect("progress");
        assert_eq!(progress["taskId"], "child-9");
        assert_eq!(progress["status"], "running");
        assert_eq!(progress["preview"], "正在检索");
        assert_eq!(progress["steps"][0], "web_search 最新AI");
        assert_eq!(
            record.structured_content.as_ref().unwrap()["backgroundTaskId"],
            "child-9"
        );
    }

    #[test]
    fn claude_task_progress_matches_the_parent_tool_use_id() {
        let mut tools = vec![ToolCallRecord {
            id: "toolu-task-a".into(),
            name: "Task".into(),
            source: "external_cli".into(),
            server_id: None,
            arguments: "{}".into(),
            status: ToolCallStatus::Running,
            result_preview: None,
            error: None,
            duration_ms: None,
            started_at: Some(1),
            completed_at: None,
            round: 1,
            sensitive: false,
            artifacts: vec![],
            trace_id: None,
            span_id: None,
            structured_content: Some(serde_json::json!({
                "subagent_type": "Explore",
                "prompt": "查 A"
            })),
        }];
        let record =
            find_dsh_subagent_record(&mut tools, "toolu-task-a", None).expect("claude task");
        merge_subagent_progress(
            record,
            "子 agent A，先读一下文件。",
            &["Read a.txt".to_string()],
            "running",
            "toolu-task-a",
        );
        let payload = tools[0].structured_content.as_ref().unwrap();
        assert!(
            payload.get("childSessionId").is_none(),
            "parent tool_use_id 不该再写成 childSessionId：{payload}"
        );
        assert_eq!(
            payload["subagentProgress"]["preview"],
            "子 agent A，先读一下文件。"
        );
        assert_eq!(payload["subagentProgress"]["steps"][0], "Read a.txt");
    }

    #[test]
    fn claude_subagent_cards_follow_their_launching_tool_use() {
        let card = |id: &str, name: &str| ToolCallRecord {
            id: id.into(),
            name: name.into(),
            source: "external_cli".into(),
            server_id: None,
            arguments: "{}".into(),
            status: ToolCallStatus::Running,
            result_preview: None,
            error: None,
            duration_ms: None,
            started_at: Some(1),
            completed_at: None,
            round: 1,
            sensitive: false,
            artifacts: vec![],
            trace_id: None,
            span_id: None,
            structured_content: Some(serde_json::json!({ "description": "Agent A" })),
        };
        let mut tools = vec![card("toolu-agent", "Agent"), card("toolu-bash", "Bash")];
        let ack = "Async agent launched successfully. (internal)\nagentId: a1a715b7d0bdfefea";

        // 后台派出回执不是跑完。
        apply_external_tool_result(&mut tools[0], ack, false, 5);
        assert_eq!(tools[0].status, ToolCallStatus::Running);
        assert_eq!(tools[0].result_preview, None);

        // 后台 Bash 的任务帧也带 tool_use_id：不能落到任何子代理卡上，也不能猜到唯一的运行中卡。
        assert!(SubagentCardKey::LaunchedBy("toolu-bash".into())
            .find(&mut tools, None)
            .is_none());

        let record = SubagentCardKey::LaunchedBy("toolu-agent".into())
            .find(&mut tools, None)
            .expect("agent card");
        record.status = ToolCallStatus::Success;
        record.result_preview = Some("A_FIRST".into());
        record.completed_at = Some(6);

        // 子代理快到终态先到时，迟到的回执不能把卡改回运行中。
        apply_external_tool_result(&mut tools[0], ack, false, 7);
        assert_eq!(tools[0].status, ToolCallStatus::Success);
        assert_eq!(tools[0].result_preview.as_deref(), Some("A_FIRST"));

        // 用 SendMessage 继续这个子代理：回执保持运行中，任务开工时记下它继续的是谁，
        // 终态按这次调用的 id 找到它。
        tools.push(card("toolu-send", "SendMessage"));
        apply_external_tool_result(
            &mut tools[2],
            r#"{"success":true,"message":"Resuming agent a1a715b","resumedAgentId":"a1a715b7d0bdfefea"}"#,
            false,
            8,
        );
        assert_eq!(tools[2].status, ToolCallStatus::Running);
        assert!(attach_resumed_subagent(
            &mut tools[2],
            "a1a715b7d0bdfefea",
            Some("Agent A")
        ));
        assert!(!attach_resumed_subagent(
            &mut tools[2],
            "a1a715b7d0bdfefea",
            Some("Agent A")
        ));
        assert_eq!(
            tools[2].structured_content.as_ref().unwrap()["resumedSubagent"]["name"],
            "Agent A"
        );
        assert_eq!(
            SubagentCardKey::LaunchedBy("toolu-send".into())
                .find(&mut tools, None)
                .map(|record| record.id.clone())
                .as_deref(),
            Some("toolu-send")
        );
        let key = SubagentCardKey::LaunchedBy("toolu-send".into());
        apply_subagent_card_update(
            &mut tools[2],
            &key,
            &SubagentCardUpdate {
                status: "completed".into(),
                preview: "A_SECOND".into(),
                steps: vec![],
                summary: Some("A_SECOND".into()),
            },
            9,
        );
        apply_subagent_card_update(
            &mut tools[2],
            &key,
            &SubagentCardUpdate {
                status: "running".into(),
                preview: "stale progress".into(),
                steps: vec![],
                summary: None,
            },
            10,
        );
        assert_eq!(tools[2].status, ToolCallStatus::Success);
        assert_eq!(tools[2].result_preview.as_deref(), Some("A_SECOND"));
        assert_eq!(
            tools[2].structured_content.as_ref().unwrap()["subagentProgress"]["preview"],
            "A_SECOND"
        );
    }

    #[test]
    fn subagent_progress_uses_the_exact_launch_receipt_identity() {
        let mut tools = vec![ToolCallRecord {
            id: "c1".into(),
            name: "subagent".into(),
            source: "external_cli".into(),
            server_id: None,
            arguments: "{}".into(),
            status: ToolCallStatus::Running,
            result_preview: None,
            error: None,
            duration_ms: None,
            started_at: Some(1),
            completed_at: None,
            round: 1,
            sensitive: false,
            artifacts: vec![],
            trace_id: None,
            span_id: None,
            structured_content: Some(serde_json::json!({
                "backgroundTaskId": "018b08fc-session",
                "description": "搜资讯"
            })),
        }];
        {
            let record =
                find_dsh_subagent_record(&mut tools, "018b08fc-session", None).expect("bind");
            merge_subagent_progress(
                record,
                "正在检索",
                &["web_search 最新AI".to_string()],
                "running",
                "018b08fc-session",
            );
        }
        assert_eq!(
            tools[0].structured_content.as_ref().unwrap()["backgroundTaskId"],
            "018b08fc-session"
        );
        assert_eq!(
            tools[0].structured_content.as_ref().unwrap()["subagentProgress"]["steps"][0],
            "web_search 最新AI"
        );
        assert!(
            find_dsh_subagent_record(&mut tools, "018b08fc-session", None).is_some(),
            "later events must exact-match the stored child session id"
        );
    }

    /// 端到端：claude 未登录的**真实样本**从流解析一路走到气泡文案。
    /// 这条把 `stream/claude.rs` 的解析与 `run.rs` 的出口接在一起——两边各自正确
    /// 但没接上，正是上一轮 `collect_external_session_usage` 那类空转 bug 的形态。
    #[test]
    fn real_not_logged_in_payload_renders_an_actionable_bubble() {
        let raw = r#"{"type":"result","subtype":"success","is_error":true,"result":"Not logged in · Please run /login","stop_reason":"stop_sequence","total_cost_usd":0,"permission_denials":[],"usage":{"input_tokens":0,"output_tokens":0,"iterations":[]}}"#;
        let value: serde_json::Value = serde_json::from_str(raw).unwrap();

        // 1) 解析：produce 一条 Error。
        let mut stream_error: Option<String> = None;
        crate::external_agents::stream::claude::ClaudeStreamState::default().handle_value(
            &value,
            &mut |event| {
                if let UnifiedAgentEvent::Error { message } = event {
                    if stream_error.is_none() {
                        stream_error = Some(message);
                    }
                }
            },
        );
        assert!(stream_error.is_some(), "未登录样本应产出 Error");

        // 2) 出口：读流 Ok + exit 0（CLI 干净退出）时仍判为本轮失败。
        let turn_error = resolve_turn_error(None, stream_error.as_ref()).expect("应判定为本轮失败");

        // 3) 气泡：可操作的中文提示，裸英文只进 <details>。
        let bubble = crate::external_agents::errors::classify(turn_error, Some(0), "", "claude")
            .render_bubble();
        assert!(
            bubble.contains("claude /login"),
            "气泡应给出可操作的登录命令：{bubble}"
        );
        assert!(
            !bubble.trim().is_empty(),
            "气泡不得为空——这正是修复前的症状"
        );
    }

    // ---- CLI 实报用量的合并口径（一轮一次，轮末权威值用的就是它）----

    #[test]
    fn cli_usage_merge_keeps_window_when_later_report_omits_it() {
        // ACP 实际时序：usage_update(带 size) 先到，PromptResponse.usage(无 size) 后到。
        let with_window = ModelUsage {
            input_tokens: Some(13_477),
            context_window_tokens: Some(200_000),
            ..Default::default()
        };
        let merged = merge_cli_usage(
            Some(&with_window),
            ModelUsage {
                input_tokens: Some(11_685),
                output_tokens: Some(4),
                context_window_tokens: None,
                ..Default::default()
            },
        );
        assert_eq!(merged.context_window_tokens, Some(200_000));
        assert_eq!(merged.input_tokens, Some(11_685));
    }

    #[test]
    fn cli_usage_merge_lets_newer_window_win() {
        let old = ModelUsage {
            context_window_tokens: Some(200_000),
            ..Default::default()
        };
        let merged = merge_cli_usage(
            Some(&old),
            ModelUsage {
                context_window_tokens: Some(1_048_576),
                ..Default::default()
            },
        );
        assert_eq!(merged.context_window_tokens, Some(1_048_576));
    }

    #[test]
    fn cli_usage_merge_preserves_billing_when_context_only_stats_arrive() {
        let previous = ModelUsage {
            input_tokens: Some(100),
            output_tokens: Some(20),
            total_tokens: Some(120),
            context_tokens: Some(80),
            ..Default::default()
        };
        let merged = merge_cli_usage(
            Some(&previous),
            ModelUsage {
                context_tokens: Some(90),
                context_window_tokens: Some(1000),
                ..Default::default()
            },
        );
        assert_eq!(merged.input_tokens, Some(100));
        assert_eq!(merged.output_tokens, Some(20));
        assert_eq!(merged.context_tokens, Some(90));
        assert_eq!(merged.context_window_tokens, Some(1000));
    }

    #[test]
    fn cli_usage_merge_without_previous_is_identity() {
        let merged = merge_cli_usage(
            None,
            ModelUsage {
                input_tokens: Some(7),
                ..Default::default()
            },
        );
        assert_eq!(merged.input_tokens, Some(7));
        assert_eq!(merged.context_window_tokens, None);
    }

    /// **零用量的 result 不许把分子清零**（A2）。claude 在没有 LLM 往返的轮次
    /// （未登录 / `/help` / 未知斜杠命令 / Kivio 自己发的 `/compact`）会报一条全 0 的 usage，
    /// 但它仍可能带着 `modelUsage.contextWindow`。直接整体覆盖会把本轮 `message_start`
    /// 报的真实占用清零 ⇒ 用量条从 47K 掉到 0。
    #[test]
    fn cli_usage_merge_keeps_real_numbers_when_a_zero_report_arrives_later() {
        let realtime = ModelUsage {
            input_tokens: Some(1_200),
            output_tokens: Some(800),
            cached_input_tokens: Some(45_000),
            cache_creation_input_tokens: Some(300),
            total_tokens: Some(47_300),
            ..Default::default()
        };
        let merged = merge_cli_usage(
            Some(&realtime),
            ModelUsage {
                input_tokens: Some(0),
                output_tokens: Some(0),
                total_tokens: Some(0),
                context_window_tokens: Some(1_000_000),
                ..Default::default()
            },
        );
        assert_eq!(merged.total_tokens, Some(47_300), "分子被清零了");
        assert_eq!(merged.input_tokens, Some(1_200));
        // 但窗口（分母）要采纳——它是静态属性，与本轮有没有用量无关。
        assert_eq!(merged.context_window_tokens, Some(1_000_000));
    }

    /// 反向不成立：真实数字仍要能覆盖先到的另一份真实数字（取最新快照的语义不变）。
    #[test]
    fn cli_usage_merge_still_takes_the_latest_nonzero_snapshot() {
        let first = ModelUsage {
            input_tokens: Some(100),
            total_tokens: Some(100),
            ..Default::default()
        };
        let merged = merge_cli_usage(
            Some(&first),
            ModelUsage {
                input_tokens: Some(900),
                total_tokens: Some(900),
                ..Default::default()
            },
        );
        assert_eq!(merged.total_tokens, Some(900));
    }

    // ---- 非零退出码的豁免（spec 第 8b 条 + A9 杀整棵进程树）----

    /// 读到协议层完成标志（claude 的 `result` 帧）后，非零退出码不得再把这一轮标成失败。
    /// Windows `TerminateProcess` 退出码恒为 1，而杀整棵进程树让这条路径变常见——
    /// 不豁免就会凭空造出失败气泡。
    #[test]
    fn protocol_completion_exempts_a_nonzero_exit() {
        assert!(!nonzero_exit_is_a_failure(Some(1), true));
        assert!(!nonzero_exit_is_a_failure(Some(-1), true));
        // 没有完成标志时仍按老规则判失败。
        assert!(nonzero_exit_is_a_failure(Some(1), false));
        // 正常退出 / 退出码未知（信号退出，unix 下 code() = None）都不是失败。
        assert!(!nonzero_exit_is_a_failure(Some(0), false));
        assert!(!nonzero_exit_is_a_failure(None, false));
    }

    // ---- 工具审批：本轮接不接询问 ----

    /// 判据取自 argv 本身：带 `--permission-prompt-tool` 才建审批通道。
    /// 这样就不可能与 `providers::claude::claude_permission_prompt_args` 的决定分叉。
    #[test]
    fn the_approval_bridge_follows_the_launch_flag() {
        let asking = crate::external_agents::providers::claude::build_claude_args(
            &RuntimeContext {
                extra_allowed_dirs: vec![],
                resume_session_id: None,
                new_session_id: None,
                include_partial_messages: true,
            },
            &RuntimeBuildOptions {
                model: None,
                reasoning: None,
                sandbox: Some("default".to_string()),
            },
            None,
        );
        assert!(turn_asks_for_permission(&asking));

        // 默认档现在也接通道（`AskUserQuestion` 的唯一开关），但普通工具就地放行。
        let silent = crate::external_agents::providers::claude::build_claude_args(
            &RuntimeContext {
                extra_allowed_dirs: vec![],
                resume_session_id: None,
                new_session_id: None,
                include_partial_messages: true,
            },
            &RuntimeBuildOptions {
                model: None,
                reasoning: None,
                sandbox: None,
            },
            None,
        );
        assert!(turn_asks_for_permission(&silent));
        assert!(!turn_asks_for_permission(&[]));
        // 值出现在别处（比如某个 prompt 里）不算 —— 判据只认 flag 本身。
        assert!(!turn_asks_for_permission(&["stdio".to_string()]));
        // dsh 没有 `--permission-prompt-tool`：问用户靠 codec 开通道。
        let needs_host = |id| {
            turn_needs_approval_host(
                &[],
                get_agent_def(id).expect("test agent must be registered"),
            )
        };
        assert!(needs_host("dsh"));
        assert!(needs_host("codex"));
        assert!(needs_host("grok"));
        assert!(get_agent_def("cursor-agent").is_none());
        assert!(get_agent_def("cursor").is_none());
        assert!(!needs_host("claude"));
    }

    #[test]
    fn claude_elicitation_url_only_opens_http_links() {
        let ask = |input: serde_json::Value| crate::external_agents::session::live::ApprovalAsk {
            interaction_id: "e".to_string(),
            tool_call_id: "e".to_string(),
            tool_name: "elicitation".to_string(),
            input,
            requires_user_interaction: true,
            requires_manual_approval: true,
            permission_suggestions: None,
        };
        let url = serde_json::json!({ "mode": "url", "url": "https://login.test/x" });
        assert_eq!(
            claude_elicitation_url("claude", &ask(url.clone())).as_deref(),
            Some("https://login.test/x")
        );
        assert_eq!(claude_elicitation_url("grok", &ask(url)), None);
        assert_eq!(
            claude_elicitation_url(
                "claude",
                &ask(serde_json::json!({ "mode": "url", "url": "file:///etc/passwd" }))
            ),
            None
        );
        assert_eq!(
            claude_elicitation_url("claude", &ask(serde_json::json!({ "mode": "form" }))),
            None
        );
    }

    /// 「完全」档接上询问通道之后**用户感知不到差别**：普通工具原地放行，只有问用户卡会弹。
    /// 判据同样取自 argv（`--permission-mode` 的值），不在这里重抄一份档位规则。
    #[test]
    fn the_full_access_mode_auto_allows_ordinary_tools() {
        let mk = |sandbox: Option<&str>| {
            crate::external_agents::providers::claude::build_claude_args(
                &RuntimeContext {
                    extra_allowed_dirs: vec![],
                    resume_session_id: None,
                    new_session_id: None,
                    include_partial_messages: true,
                },
                &RuntimeBuildOptions {
                    model: None,
                    reasoning: None,
                    sandbox: sandbox.map(str::to_string),
                },
                None,
            )
        };
        let auto_allows = |args: &[String]| {
            permission_mode_from_args(args).is_some_and(
                crate::external_agents::providers::claude::claude_mode_auto_allows_tools,
            )
        };
        assert!(auto_allows(&mk(None)), "默认档（完全）必须就地放行");
        assert!(auto_allows(&mk(Some("bypassPermissions"))));
        assert!(
            !auto_allows(&mk(Some("default"))),
            "「每次确认」必须真的弹卡，不能被放行"
        );
        assert_eq!(permission_mode_from_args(&[]), None);
    }

    #[test]
    fn stream_attempt_discard_preserves_earlier_output_and_tools() {
        let mut segments = Vec::new();
        let mut order = 0;
        let mut tracker = StreamSegmentTracker::default();
        tracker.append(
            ChatMessageSegmentKind::Text,
            &mut segments,
            &mut order,
            0,
            "之前",
        );
        tracker.start_attempt(&segments);
        tracker.append(
            ChatMessageSegmentKind::Text,
            &mut segments,
            &mut order,
            0,
            "错🌱",
        );
        tracker.append(
            ChatMessageSegmentKind::Reasoning,
            &mut segments,
            &mut order,
            0,
            "想",
        );
        let tool = push_tool_segment(&mut segments, &mut order, "tool-1");
        assert_eq!(tracker.discard_attempt(&mut segments).len(), 2);
        assert_eq!(segments.len(), 2);
        assert_eq!(segments[0].text.as_deref(), Some("之前"));
        assert_eq!(segments[1].id, tool.id);
        assert!(tracker.discard_attempt(&mut segments).is_empty());
        tracker.start_attempt(&segments);
        tracker.append(
            ChatMessageSegmentKind::Text,
            &mut segments,
            &mut order,
            1,
            "正确",
        );
        assert_eq!(segments[2].text.as_deref(), Some("正确"));
    }

    #[test]
    fn stream_segment_tracker_reuses_text_segment_for_deltas() {
        let mut segments = Vec::new();
        let mut order = 0u32;
        let mut tracker = StreamSegmentTracker::default();

        let first = tracker.append(
            ChatMessageSegmentKind::Text,
            &mut segments,
            &mut order,
            0,
            "你",
        );
        let second = tracker.append(
            ChatMessageSegmentKind::Text,
            &mut segments,
            &mut order,
            0,
            "好",
        );

        assert_eq!(segments.len(), 1);
        assert_eq!(first, second);
        assert_eq!(segments[0].text.as_deref(), Some("你好"));
        assert_eq!(segments[0].phase, ChatMessageSegmentPhase::Plain);
        match cli_stream_delta(&segments[second], "好".into()) {
            ChatRunEvent::TextDelta {
                delta,
                segment: Some(segment),
            } => {
                assert_eq!(delta, "好");
                assert_eq!(segment.id, segments[first].id);
                assert_eq!(segment.text, None);
            }
            _ => panic!("expected the CLI text chunk on its existing segment"),
        }
    }

    #[test]
    fn native_text_completion_corrects_only_its_item_without_moving_tool_timeline() {
        let mut tracker = StreamSegmentTracker::default();
        let mut segments = Vec::new();
        let mut order = 0;
        tracker.append_text_item("first", "草稿", &mut segments, &mut order, 0);
        tracker.append(
            ChatMessageSegmentKind::Reasoning,
            &mut segments,
            &mut order,
            1,
            "thought",
        );
        tracker.append_text_item("second", "后续", &mut segments, &mut order, 1);
        let ids: Vec<_> = segments.iter().map(|s| s.id.clone()).collect();
        let (_, delta) = tracker
            .complete_text_item("first", "最终🌱", &mut segments, &mut order, 1, None)
            .unwrap();
        assert!(delta.is_none());
        assert_eq!(
            segments.iter().map(|s| s.id.clone()).collect::<Vec<_>>(),
            ids
        );
        assert_eq!(
            segments
                .iter()
                .map(|s| s.text.as_deref().unwrap())
                .collect::<Vec<_>>(),
            vec!["最终🌱", "thought", "后续"]
        );
        assert!(tracker
            .complete_text_item("first", "最终🌱", &mut segments, &mut order, 1, None)
            .is_none());
        let (_, delta) = tracker
            .complete_text_item("second", "后续补全", &mut segments, &mut order, 1, None)
            .unwrap();
        assert_eq!(delta.as_deref(), Some("补全"));
        let (_, delta) = tracker
            .complete_text_item("first", "最终🌱追加", &mut segments, &mut order, 1, None)
            .unwrap();
        assert!(
            delta.is_none(),
            "an earlier item's suffix must not append after later text"
        );
        assert_eq!(segments.len(), 3);
    }

    #[test]
    fn explicit_answer_phase_survives_unchanged_completion_and_later_tools() {
        let mut tracker = StreamSegmentTracker::default();
        let mut segments = Vec::new();
        let mut order = 0;
        tracker.append_text_item("reply", "Answer", &mut segments, &mut order, 0);
        push_tool_segment(&mut segments, &mut order, "todo");
        let (answer, delta) = tracker
            .complete_text_item(
                "reply",
                "Answer",
                &mut segments,
                &mut order,
                1,
                Some(ChatMessageSegmentPhase::Answer),
            )
            .unwrap();
        assert_eq!(delta.as_deref(), Some(""));
        assert_eq!(segments[answer].phase, ChatMessageSegmentPhase::Answer);
        assert_eq!(segments[1].kind, ChatMessageSegmentKind::Tool);
        assert!(tracker
            .complete_text_item(
                "reply",
                "Answer",
                &mut segments,
                &mut order,
                1,
                Some(ChatMessageSegmentPhase::Answer)
            )
            .is_none());
        let (answer, _) = tracker
            .complete_text_item(
                "cold",
                "Cold answer",
                &mut segments,
                &mut order,
                1,
                Some(ChatMessageSegmentPhase::Answer),
            )
            .unwrap();
        assert_eq!(segments[answer].phase, ChatMessageSegmentPhase::Answer);
        tracker.append_text_item("note", "Progress", &mut segments, &mut order, 1);
        let (note, delta) = tracker
            .complete_text_item(
                "note",
                "Progress",
                &mut segments,
                &mut order,
                1,
                Some(ChatMessageSegmentPhase::ToolLoop),
            )
            .unwrap();
        assert_eq!(segments[note].phase, ChatMessageSegmentPhase::ToolLoop);
        assert_eq!(delta.as_deref(), Some(""));
    }

    #[test]
    fn push_tool_segment_increments_order_and_sets_tool_kind() {
        let mut segments = Vec::new();
        let mut order = 2u32;
        let first = push_tool_segment(&mut segments, &mut order, "tool-1");
        let second = push_tool_segment(&mut segments, &mut order, "tool-2");

        assert_eq!(segments.len(), 2);
        assert_eq!(first.kind, ChatMessageSegmentKind::Tool);
        assert_eq!(first.order, 3);
        assert_eq!(first.tool_call_id.as_deref(), Some("tool-1"));
        assert_eq!(second.order, 4);
        assert_eq!(second.phase, ChatMessageSegmentPhase::ToolLoop);
    }

    #[test]
    fn stream_segment_tracker_starts_new_text_segment_after_tool_use() {
        let mut segments = Vec::new();
        let mut order = 0u32;
        let mut tracker = StreamSegmentTracker::default();

        tracker.append(
            ChatMessageSegmentKind::Text,
            &mut segments,
            &mut order,
            0,
            "before",
        );
        tracker.reset_text();
        let after = tracker.append(
            ChatMessageSegmentKind::Text,
            &mut segments,
            &mut order,
            1,
            "after",
        );

        assert_eq!(segments.len(), 2);
        assert_eq!(segments[0].text.as_deref(), Some("before"));
        assert_eq!(segments[1].text.as_deref(), Some("after"));
        // 工具之后的**正文**必须是 Synthesis：`content` 累加了所有 TextDelta，正文段标
        // ToolLoop 会让落库的 normalize 以为正文没落段而再补一条 → 气泡显示两遍。
        assert_eq!(segments[after].phase, ChatMessageSegmentPhase::Synthesis);
    }

    #[test]
    fn stream_segment_tracker_keeps_reasoning_in_tool_loop_phase() {
        // 推理段不参与正文口径（reasoning_from_segments 不看 phase），保持 ToolLoop 语义。
        let mut segments = Vec::new();
        let mut order = 0u32;
        let mut tracker = StreamSegmentTracker::default();

        let thinking = tracker.append(
            ChatMessageSegmentKind::Reasoning,
            &mut segments,
            &mut order,
            2,
            "还得再看一眼",
        );

        assert_eq!(segments[thinking].phase, ChatMessageSegmentPhase::ToolLoop);
    }

    #[test]
    fn append_final_text_grows_content_and_segments_together() {
        // 轮末补充文案（错误气泡 / stderr / 占位）必须同时进 `content` 和 `segments`：
        // 只拼 `content` 的话，落库时要么正文重复、要么这段补充文案被整段丢掉。
        let mut content = String::from("已创建 dup.md。");
        let mut segments = vec![ChatMessageSegment {
            id: "seg_answer".to_string(),
            kind: ChatMessageSegmentKind::Text,
            phase: ChatMessageSegmentPhase::Synthesis,
            order: 3,
            step_number: None,
            round: Some(1),
            text: Some("已创建 dup.md。".to_string()),
            tool_call_id: None,
        }];
        let mut order = 3u32;

        append_final_text(
            &mut content,
            &mut segments,
            &mut order,
            1,
            "claude stderr：boom",
        );

        assert_eq!(content, "已创建 dup.md。\n\nclaude stderr：boom");
        assert_eq!(segments.len(), 2);
        assert_eq!(segments[1].text.as_deref(), Some("claude stderr：boom"));
        assert_eq!(segments[1].kind, ChatMessageSegmentKind::Text);
        assert_eq!(segments[1].phase, ChatMessageSegmentPhase::Synthesis);
        assert_eq!(segments[1].order, 4);
    }

    #[test]
    fn append_final_text_ignores_blank_text() {
        let mut content = String::new();
        let mut segments = Vec::new();
        let mut order = 0u32;

        append_final_text(&mut content, &mut segments, &mut order, 0, "   \n ");

        assert!(content.is_empty());
        assert!(segments.is_empty());
        assert_eq!(order, 0);
    }

    #[test]
    fn append_final_text_on_empty_content_starts_a_plain_segment() {
        // 没有工具的一轮（例如斜杠命令占位文案）：正文段是 Plain，同样被正文口径认可。
        let mut content = String::new();
        let mut segments = Vec::new();
        let mut order = 0u32;

        append_final_text(
            &mut content,
            &mut segments,
            &mut order,
            0,
            "claude 命令已执行",
        );

        assert_eq!(content, "claude 命令已执行");
        assert_eq!(segments.len(), 1);
        assert_eq!(segments[0].phase, ChatMessageSegmentPhase::Plain);
    }

    // ---- Persistent-session retry policy (R3 / R4) ----

    use crate::external_agents::session::acp::NEEDS_RECONNECT;

    #[test]
    fn cancelled_failure_is_surfaced_as_is() {
        assert_eq!(
            persistent_failure_action("cancelled", "grok", false, false, false, false),
            PersistentFailureAction::Cancelled
        );
    }

    #[test]
    fn auth_failure_is_never_retried() {
        assert_eq!(
            persistent_failure_action(
                "Authentication required",
                "grok",
                false,
                false,
                false,
                false
            ),
            PersistentFailureAction::Fatal
        );
    }

    #[test]
    fn transient_failure_retries_fresh_once() {
        assert_eq!(
            persistent_failure_action(
                "ACP session exited mid-turn",
                "opencode",
                false,
                false,
                false,
                false
            ),
            PersistentFailureAction::RetryFresh
        );
        // Already retried → give up.
        assert_eq!(
            persistent_failure_action(
                "ACP session exited mid-turn",
                "opencode",
                true,
                false,
                false,
                false
            ),
            PersistentFailureAction::Fatal
        );
    }

    #[test]
    fn needs_reconnect_relaunches_once_then_gives_up() {
        assert_eq!(
            persistent_failure_action(NEEDS_RECONNECT, "grok", false, false, false, false),
            PersistentFailureAction::ReconnectConfig
        );
        assert_eq!(
            persistent_failure_action(NEEDS_RECONNECT, "grok", false, true, false, false),
            PersistentFailureAction::Fatal
        );
    }

    #[tokio::test]
    async fn persistent_dispatch_only_retries_when_actor_reports_unsent_failure() {
        use crate::external_agents::session::live::{SessionCommand, SessionControl, TurnDelivery};

        let state = crate::state::test_app_state();
        let generation = state.chat_runtime().begin_generation("conversation");
        for (write_prompt, report_outcome, valid_launch, expected) in [
            (false, true, true, PersistentFailureAction::ReconnectConfig),
            (true, true, true, PersistentFailureAction::Fatal),
            (false, false, true, PersistentFailureAction::Fatal),
            (false, true, false, PersistentFailureAction::Fatal),
        ] {
            let (sender, mut commands) = tokio::sync::mpsc::channel(1);
            let dispatched = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            let received = dispatched.clone();
            let control = SessionControl::spawn(sender, async move {
                let Some(SessionCommand::RunTurn {
                    delivery,
                    events,
                    done,
                    prompt,
                    ..
                }) = commands.recv().await
                else {
                    return;
                };
                received.store(true, std::sync::atomic::Ordering::Release);
                assert_eq!(prompt, "execute this prompt once");
                if write_prompt {
                    delivery.mark_possibly_sent();
                }
                if report_outcome {
                    events
                        .try_send(UnifiedAgentEvent::InteractionResolved {
                            interaction_id: "retired-interaction".into(),
                        })
                        .unwrap();
                    done.send(Err(NEEDS_RECONNECT.to_string())).unwrap();
                }
            });
            let delivery = TurnDelivery::default();
            let mut emitted = Vec::new();
            let error = drive_persistent_turn(
                &control,
                &delivery,
                &|| {
                    if valid_launch {
                        Ok(())
                    } else {
                        Err(
                            "external CLI launch configuration changed (native profile); retry"
                                .into(),
                        )
                    }
                },
                || {},
                None,
                &state,
                "conversation",
                generation,
                "execute this prompt once".into(),
                None,
                None,
                None,
                &[],
                &[],
                &mut |event, _| emitted.push(event),
                &|| false,
                None,
                None,
            )
            .await
            .unwrap_err();
            assert_eq!(
                persistent_failure_action(
                    &error,
                    "opencode",
                    false,
                    false,
                    false,
                    delivery.possibly_sent()
                ),
                expected,
            );
            assert!(
                emitted.is_empty(),
                "resolved interactions must be consumed even during done drain"
            );
            assert_eq!(
                dispatched.load(std::sync::atomic::Ordering::Acquire),
                valid_launch
            );
            control.close().await.unwrap();
        }
    }

    #[tokio::test]
    async fn reconnect_waits_for_old_session_actor_to_close() {
        use crate::external_agents::session::live::SessionCommand;

        let (control, mut commands) = tokio::sync::mpsc::channel(1);
        let control =
            crate::external_agents::session::live::SessionControl::spawn(control, async move {
                assert!(matches!(commands.recv().await, Some(SessionCommand::Close)));
            });

        close_live_control(&control).await.unwrap();
        assert!(control.is_closed());
    }

    // ---- resume 失效必须降级，而不是把 CLI 的英文原句甩给用户 ----

    /// 本机实测原样本（claude 2.1.220，`-p --output-format stream-json --resume <随机 uuid>`）：
    /// stdout 一条 `result`，`errors[]` 里就是这句话；stderr 同一句话，然后 `exit 1`。
    const REAL_MISSING_SESSION_ERROR: &str =
        "No conversation found with session ID: d85724b7-59e4-4690-8984-1f31ca9a3414";

    /// 认出来 ⇒ 摘掉 resume 换新会话重连一次；再失败才算真失败。
    ///
    /// 反面（改动前的行为）：这条文案落进 `RetryFresh`，而 `RetryFresh` 拿的是**同一份 argv**
    /// ——同一个死 id 再 `--resume` 一次，必然再失败一次，然后用户拿到一句看不懂的英文。
    #[test]
    fn a_missing_resume_target_reconnects_without_resume_exactly_once() {
        assert_eq!(
            persistent_failure_action(
                REAL_MISSING_SESSION_ERROR,
                "claude",
                false,
                false,
                false,
                false
            ),
            PersistentFailureAction::ReconnectWithoutResume
        );
        // 已经降级过一次还失败 ⇒ 原因不是 resume，别再兜圈子。
        assert_eq!(
            persistent_failure_action(
                REAL_MISSING_SESSION_ERROR,
                "claude",
                false,
                false,
                true,
                false
            ),
            PersistentFailureAction::Fatal
        );
    }

    const REAL_DSH_MISSING_SESSION_ERROR: &str =
        "dsh session/open: session \"kivio-old\" not found";

    #[test]
    fn a_missing_dsh_resume_target_reconnects_without_resume_exactly_once() {
        assert_eq!(
            persistent_failure_action(
                REAL_DSH_MISSING_SESSION_ERROR,
                "dsh",
                false,
                false,
                false,
                false
            ),
            PersistentFailureAction::ReconnectWithoutResume
        );
        assert_eq!(
            persistent_failure_action(
                REAL_DSH_MISSING_SESSION_ERROR,
                "dsh",
                false,
                false,
                true,
                false
            ),
            PersistentFailureAction::Fatal
        );
        // 宽到 "Session not found" 会把无关失败拽进降级；dsh 必须带 session/open 前缀。
        assert_ne!(
            persistent_failure_action("Session not found: abc", "dsh", false, false, false, false),
            PersistentFailureAction::ReconnectWithoutResume
        );
    }

    const REAL_PI_MISSING_SESSION_ERROR: &str = "Pi session \"abc\" not found";

    #[test]
    fn a_missing_pi_resume_target_reconnects_without_resume_exactly_once() {
        assert_eq!(
            persistent_failure_action(
                REAL_PI_MISSING_SESSION_ERROR,
                "pi",
                false,
                false,
                false,
                false
            ),
            PersistentFailureAction::ReconnectWithoutResume
        );
        assert_eq!(
            persistent_failure_action(
                REAL_PI_MISSING_SESSION_ERROR,
                "pi",
                false,
                false,
                true,
                false
            ),
            PersistentFailureAction::Fatal
        );
        assert_ne!(
            persistent_failure_action("Pi RPC timed out", "pi", false, false, false, false),
            PersistentFailureAction::ReconnectWithoutResume
        );
    }

    #[test]
    fn a_missing_codex_thread_reconnects_without_resume_exactly_once() {
        assert_eq!(
            persistent_failure_action(
                "thread not found: thr_abc",
                "codex",
                false,
                false,
                false,
                false
            ),
            PersistentFailureAction::ReconnectWithoutResume
        );
        assert_eq!(
            persistent_failure_action(
                "thread not found: thr_abc",
                "codex",
                false,
                false,
                true,
                false
            ),
            PersistentFailureAction::Fatal
        );
    }

    #[test]
    fn a_missing_acp_session_reconnects_without_resume_exactly_once() {
        assert_eq!(
            persistent_failure_action(
                "session/load: Session not found",
                "grok",
                false,
                false,
                false,
                false
            ),
            PersistentFailureAction::ReconnectWithoutResume
        );
        assert_eq!(
            persistent_failure_action(
                "session/load: Session not found",
                "opencode",
                false,
                false,
                true,
                false
            ),
            PersistentFailureAction::Fatal
        );
        assert_ne!(
            persistent_failure_action("ACP handshake timeout", "grok", false, false, false, false),
            PersistentFailureAction::ReconnectWithoutResume
        );
    }

    #[test]
    fn codex_usage_and_window_errors_are_fatal() {
        assert_eq!(
            persistent_failure_action(
                "UsageLimitExceeded: quota",
                "codex",
                false,
                false,
                false,
                false
            ),
            PersistentFailureAction::Fatal
        );
        assert_eq!(
            persistent_failure_action(
                "ContextWindowExceeded: too long",
                "codex",
                false,
                false,
                false,
                false
            ),
            PersistentFailureAction::Fatal
        );
        assert_eq!(
            persistent_failure_action(
                "ResponseStreamDisconnected",
                "codex",
                false,
                false,
                false,
                false
            ),
            PersistentFailureAction::RetryFresh
        );
        assert_eq!(
            persistent_failure_action(
                "ResponseTooManyFailedAttempts",
                "codex",
                false,
                false,
                false,
                false
            ),
            PersistentFailureAction::Fatal
        );
    }

    /// 启动阶段暴露的那条（`connect()` 的 `try_wait` 抓到「立刻退出」+ stderr 尾部）
    /// 必须命中同一条判据 —— 判据是 `contains`，不是全等。
    #[test]
    fn the_startup_flavour_of_the_same_failure_is_recognized_too() {
        let from_connect = format!(
            "claude-init: 进程启动后立刻退出（exit code: 1）\n\n<details>\n{REAL_MISSING_SESSION_ERROR}\n</details>"
        );
        assert_eq!(
            persistent_failure_action(&from_connect, "claude", false, false, false, false),
            PersistentFailureAction::ReconnectWithoutResume
        );
    }

    /// 判据不能宽到把别的失败也拽进来：那会让真实的认证 / 瞬时故障走错分支。
    #[test]
    fn unrelated_failures_do_not_look_like_a_missing_resume_target() {
        for err in [
            "Not logged in · Please run /login",
            "claude 常驻会话在轮次中退出",
            "No message found with message.uuid of: abc",
            "Session not found: abc",
            "",
        ] {
            assert_ne!(
                persistent_failure_action(err, "claude", false, false, false, false),
                PersistentFailureAction::ReconnectWithoutResume,
                "{err:?} 被误判成 resume 失效"
            );
        }
    }

    /// 取消永远优先：用户刚点了停止，不该被解读成任何一种重连。
    #[test]
    fn cancellation_still_wins_over_the_resume_downgrade() {
        assert_eq!(
            persistent_failure_action("cancelled", "claude", false, false, false, false),
            PersistentFailureAction::Cancelled
        );
    }

    /// 降级后的 argv 必须是「开新会话」而不是「换个 id 继续 resume」：
    /// 死会话的 id 不存在，`--resume` 无论换成谁都续不上。
    #[test]
    fn the_downgraded_args_open_a_brand_new_session() {
        use crate::external_agents::providers::claude::{
            claude_args_fresh_session, claude_session_id_from_args,
        };
        let dead = vec![
            "-p".to_string(),
            "--resume".to_string(),
            "dead-id".to_string(),
            "--permission-mode".to_string(),
            "bypassPermissions".to_string(),
        ];
        let fresh = claude_args_fresh_session(&dead, "brand-new-id");
        assert!(
            !fresh.contains(&"--resume".to_string()),
            "还带着 --resume ⇒ 必然再失败一次：{fresh:?}"
        );
        assert!(
            !fresh.contains(&"dead-id".to_string()),
            "死 id 的值没被一起摘掉（会变成非法位置参数）：{fresh:?}"
        );
        assert!(fresh
            .windows(2)
            .any(|w| w == ["--session-id", "brand-new-id"]));
        assert_eq!(
            claude_session_id_from_args(&fresh).as_deref(),
            Some("brand-new-id")
        );
        // 其余参数原样保留。
        assert!(fresh
            .windows(2)
            .any(|w| w == ["--permission-mode", "bypassPermissions"]));
    }

    #[tokio::test(start_paused = true)]
    async fn slow_cancel_keeps_partial_reply_for_finalization() {
        let stopped = tokio_util::sync::CancellationToken::new();
        let mut content = String::new();
        let result = finish_turn_after_cancel(
            async {
                content.push_str("partial answer");
                stopped.cancel();
                std::future::pending::<Result<(), String>>().await
            },
            stopped.cancelled(),
        )
        .await;
        assert_eq!(
            result.as_ref().err().map(String::as_str),
            Some(CANCELLED_SESSION_LOST)
        );
        assert_eq!(content, "partial answer");
    }

    #[tokio::test(start_paused = true)]
    async fn acknowledged_cancel_keeps_final_protocol_events() {
        let stopped = tokio_util::sync::CancellationToken::new();
        let mut content = String::new();
        let result = finish_turn_after_cancel(
            async {
                content.push_str("partial");
                stopped.cancel();
                tokio::time::sleep(std::time::Duration::from_millis(250)).await;
                content.push_str(" final");
                Err("cancelled".into())
            },
            stopped.cancelled(),
        )
        .await;
        assert_eq!(result, Err("cancelled".into()));
        assert_eq!(content, "partial final");
    }

    // ---- B1：常驻 claude（取消存活 / 配置变更重连 / 每轮正文）----

    use crate::external_agents::session::live::CANCELLED_SESSION_LOST;

    /// 两种取消都走 cancelled 出口：不弹错误气泡、不发上下文重置提示、更不重发本轮 prompt。
    #[test]
    fn both_cancel_flavours_are_cancellations() {
        assert!(is_cancellation("cancelled"));
        assert!(is_cancellation("closed"));
        assert!(is_cancellation(CANCELLED_SESSION_LOST));
        assert!(!is_cancellation("ACP session exited mid-turn"));
        assert!(!is_cancellation(""));
        assert_eq!(
            persistent_failure_action(CANCELLED_SESSION_LOST, "claude", false, false, false, false),
            PersistentFailureAction::Cancelled
        );
        for agent_id in ["gemini", "hermes", "opencode"] {
            assert_eq!(
                persistent_failure_action(
                    crate::external_agents::session::acp::UNSUPPORTED_ACP_RESUME,
                    agent_id,
                    false,
                    true,
                    false,
                    false,
                ),
                PersistentFailureAction::ReconnectWithoutResume,
                "{agent_id} unsupported ACP resume must fall back to visible-history session/new"
            );
        }
    }

    /// 所有常驻协议在协议级取消排空到干净帧边界（返回 `"cancelled"`）后都保留 live session；
    /// 超时/断流返回 `CANCELLED_SESSION_LOST` 时则一律摘除死会话。
    #[test]
    fn settled_protocol_cancel_keeps_supported_live_sessions() {
        for protocol in [
            StreamFormat::ClaudeStreamJson,
            StreamFormat::DshJsonRpc,
            StreamFormat::PiRpc,
            StreamFormat::AntigravityAcp,
            StreamFormat::AcpJsonRpc,
            StreamFormat::CodexAppServer,
        ] {
            assert!(cancel_keeps_live_session("cancelled", protocol));
            assert!(!cancel_keeps_live_session(CANCELLED_SESSION_LOST, protocol));
        }
        // 真实失败一律丢弃。
        assert!(!cancel_keeps_live_session(
            "claude 常驻会话在轮次中退出",
            StreamFormat::ClaudeStreamJson
        ));
    }

    #[test]
    fn launch_config_fingerprints_process_bound_protocols() {
        let grok = |sandbox| {
            launch_config_for_turn(
                "grok",
                StreamFormat::AcpJsonRpc,
                None,
                None,
                sandbox,
                None,
                None,
                "",
            )
        };
        assert_eq!(grok(None), grok(Some("full")));
        assert!(!grok(None).accepts(&grok(Some("ask"))));
        assert!(!grok(Some("ask")).accepts(&grok(Some("full"))));
        assert!(!grok(None).accepts(&grok(Some("strict"))));

        let opencode = |sandbox| {
            launch_config_for_turn(
                "opencode",
                StreamFormat::AcpJsonRpc,
                None,
                None,
                sandbox,
                None,
                None,
                "",
            )
        };
        // OpenCode full / build / plan switch in-session via session/set_mode.
        assert_eq!(opencode(None), opencode(Some("full")));
        assert_eq!(opencode(Some("build")), opencode(Some("plan")));
        assert!(opencode(None).accepts(&opencode(Some("plan"))));

        let claude = launch_config_for_turn(
            "claude",
            StreamFormat::ClaudeStreamJson,
            Some("opus"),
            Some("high"),
            Some("plan"),
            None,
            Some("hash-1"),
            "",
        );
        // model (`set_model`)、permission-mode (`set_permission_mode`) 与非 `off` effort
        // (`apply_flag_settings`) 均在会话内切换，不进进程指纹；仅 `off` 进启动指纹。
        assert_eq!(claude.flags, "");
        assert_eq!(claude.instructions.as_deref(), Some("hash-1"));
        let claude_off = launch_config_for_turn(
            "claude",
            StreamFormat::ClaudeStreamJson,
            Some("opus"),
            Some("off"),
            Some("plan"),
            None,
            Some("hash-1"),
            "/extra",
        );
        assert_eq!(claude_off.flags, "thinking:off|/extra");

        let dsh = |model, reasoning, sandbox, preset| {
            launch_config_for_turn(
                "dsh",
                StreamFormat::DshJsonRpc,
                model,
                reasoning,
                sandbox,
                preset,
                Some("ignored-instructions"),
                "",
            )
        };
        assert_eq!(
            dsh(None, None, None, None),
            dsh(
                Some("default"),
                Some("default"),
                Some("danger-full-access"),
                Some("default")
            ),
            "DSH 默认档位与目录回填后的等效值必须命中同一启动指纹"
        );
        let dsh_base = dsh(
            Some("deepseek-v4-flash"),
            Some("off"),
            Some("read-only"),
            None,
        );
        assert!(dsh_base.instructions.is_none());
        assert_ne!(
            dsh_base,
            dsh(
                Some("deepseek-v4-pro"),
                Some("off"),
                Some("read-only"),
                None
            )
        );
        assert_ne!(
            dsh_base,
            dsh(
                Some("deepseek-v4-flash"),
                Some("high"),
                Some("read-only"),
                None
            )
        );
        assert_ne!(
            dsh_base,
            dsh(
                Some("deepseek-v4-flash"),
                Some("off"),
                Some("workspace-write"),
                None
            )
        );
        assert_ne!(
            dsh_base,
            dsh(
                Some("deepseek-v4-flash"),
                Some("off"),
                Some("read-only"),
                Some("minimal")
            )
        );
        assert_eq!(
            launch_config_for_turn(
                "kimi",
                StreamFormat::AcpJsonRpc,
                Some("opus"),
                Some("high"),
                None,
                None,
                Some("h"),
                ""
            ),
            LaunchConfig::default(),
            "ACP 空附加目录不该换进程"
        );
        assert_ne!(
            launch_config_for_turn(
                "kimi",
                StreamFormat::AcpJsonRpc,
                Some("opus"),
                Some("high"),
                None,
                None,
                Some("h"),
                "/home/me/biz-a",
            ),
            LaunchConfig::default(),
            "ACP 附加目录变化必须换进程，session/new 才能重发 additionalDirectories"
        );
        let pi = |model, reasoning, hash| {
            launch_config_for_turn(
                "pi",
                StreamFormat::PiRpc,
                model,
                reasoning,
                None,
                None,
                hash,
                "",
            )
        };
        assert_eq!(
            pi(Some("opus"), Some("high"), Some("h1")),
            pi(Some("sonnet"), Some("low"), Some("h1"))
        );
        assert!(!pi(Some("opus"), Some("high"), Some("h1")).accepts(&pi(
            Some("opus"),
            Some("high"),
            Some("h2")
        )));
        assert!(pi(Some("opus"), Some("high"), Some("h1")).accepts(&pi(
            Some("opus"),
            Some("high"),
            None
        )));
    }

    /// 真正的启动 flag（`--thinking disabled` 与 `--append-system-prompt-file` 内容哈希）任一变化都要触发重连；
    /// 模型、非 `off` 思考强度与权限模式走会话内 `control_request`，不换进程。
    #[test]
    fn every_launch_flag_change_forces_a_reconnect() {
        let base = |model, reasoning, sandbox, hash| {
            launch_config_for_turn(
                "claude",
                StreamFormat::ClaudeStreamJson,
                model,
                reasoning,
                sandbox,
                None,
                hash,
                "",
            )
        };
        let established = base(Some("opus"), Some("high"), Some("plan"), Some("h1"));
        assert!(established.accepts(&base(Some("opus"), Some("high"), Some("plan"), Some("h1"))));
        assert!(established.accepts(&base(Some("opus"), Some("low"), Some("plan"), Some("h1"))));
        assert!(established.accepts(&base(
            Some("opus"),
            Some("ultracode"),
            Some("plan"),
            Some("h1")
        )));
        assert!(!established.accepts(&base(Some("opus"), Some("off"), Some("plan"), Some("h1"))));
        assert!(established.accepts(&base(
            Some("opus"),
            Some("high"),
            Some("bypassPermissions"),
            Some("h1")
        )));
        // 系统提示 / Memory 改了：文件内容变了，而常驻进程只在启动时读一遍。
        assert!(!established.accepts(&base(Some("opus"), Some("high"), Some("plan"), Some("h2"))));
    }

    /// **换模型与切权限模式不再换进程**。官方 streaming input 控制通道支持 `set_model` 与
    /// `set_permission_mode`；会话内切换失败时 `run_turn` 返回 `NEEDS_RECONNECT` 退回换进程。
    #[test]
    fn changing_only_the_model_reuses_the_process() {
        let with = |model, sandbox| {
            launch_config_for_turn(
                "claude",
                StreamFormat::ClaudeStreamJson,
                model,
                Some("high"),
                sandbox,
                None,
                Some("h1"),
                "",
            )
        };
        assert!(with(Some("opus"), Some("plan")).accepts(&with(Some("sonnet"), Some("plan"))));
        assert!(with(Some("sonnet"), Some("plan")).accepts(&with(None, Some("acceptEdits"))));
        assert!(with(None, None).accepts(&with(Some("opus"), Some("bypassPermissions"))));
    }

    /// Unix 下 Codex 的 `sandboxPolicy`、`approvalPolicy`、`collaborationMode`、`serviceTier` 与
    /// `developerInstructions` 均在常驻 `app-server` 内更新，不因切档换进程；Windows 保留启动级沙箱指纹。
    #[test]
    fn codex_sandbox_change_forces_a_reconnect() {
        let with = |model, reasoning, sandbox, hash| {
            launch_config_for_turn(
                "codex",
                StreamFormat::CodexAppServer,
                model,
                reasoning,
                sandbox,
                None,
                hash,
                "",
            )
        };
        let workspace = with(None, None, Some("workspace-write"), Some("h1"));
        assert!(workspace.instructions.is_none());
        assert!(workspace.accepts(&with(None, None, Some("workspace-write"), Some("h1"))));
        assert!(workspace.accepts(&with(None, None, Some("workspace-write"), None)));
        assert!(workspace.accepts(&with(None, None, Some("workspace-write"), Some("h2"))));
        let read_only = with(None, None, Some("read-only"), Some("h1"));
        assert!(read_only.accepts(&with(
            Some("gpt-5.5"),
            Some("medium"),
            Some("plan"),
            Some("h1")
        )));
        let full = with(None, None, Some("danger-full-access"), Some("h1"));
        assert!(full.accepts(&with(None, None, None, Some("h1"))));
        #[cfg(not(windows))]
        {
            assert_eq!(workspace.flags, "");
            assert!(workspace.accepts(&read_only));
            assert!(workspace.accepts(&full));
            assert!(read_only.accepts(&workspace));
            assert!(full.accepts(&workspace));
        }
        #[cfg(windows)]
        {
            assert_eq!(workspace.flags, "workspace-write");
            assert!(!workspace.accepts(&read_only));
            assert!(!workspace.accepts(&full));
            assert!(!read_only.accepts(&workspace));
        }
    }

    /// claude / codex / pi / dsh 每轮都发整份 composed prompt：会话级指令走启动参数或
    /// 线程握手，正文里只剩 active skill 正文 + 附件路径说明 + 用户消息。
    #[test]
    fn claude_and_dsh_send_the_full_composed_prompt_every_turn() {
        let composed = "## Skill: pdf\n<body>\n\n# 附带文件\nPath: C:\\\\tmp\\\\a.pdf\n\n用户消息";
        let latest = "用户消息";
        for protocol in [
            StreamFormat::ClaudeStreamJson,
            StreamFormat::CodexAppServer,
            StreamFormat::PiRpc,
            StreamFormat::DshJsonRpc,
            StreamFormat::AntigravityAcp,
        ] {
            assert_eq!(
                persistent_turn_prompt(protocol, composed, latest, ""),
                composed
            );
        }
        // 通用 ACP（opencode / gemini / kimi / hermes）的 full_prompt 首轮含指令，复用轮只发最新消息。
        assert_eq!(
            persistent_turn_prompt(StreamFormat::AcpJsonRpc, composed, latest, ""),
            latest
        );
    }

    #[test]
    fn reused_native_turn_preserves_attachment_paths_without_repeating_instructions() {
        assert_eq!(
            persistent_turn_prompt(
                StreamFormat::AcpJsonRpc,
                "SESSION INSTRUCTIONS\nlook\nImage: /work/picture.png",
                "look",
                "\nImage: /work/picture.png",
            ),
            "look\nImage: /work/picture.png"
        );
    }

    #[test]
    fn skill_slash_preserves_attachments_on_fresh_and_reused_turns() {
        assert!(accepts_prompt_attachments(
            StreamFormat::ClaudeStreamJson,
            "/review",
            &[]
        ));
        assert!(accepts_prompt_attachments(
            StreamFormat::AntigravityAcp,
            "/swarm inspect",
            &[]
        ));
        for command in ["/swarm board", "/plugin list", "/help", "/compact"] {
            assert!(!accepts_prompt_attachments(
                StreamFormat::AntigravityAcp,
                command,
                &[]
            ));
        }
        assert!(accepts_prompt_attachments(
            StreamFormat::CodexAppServer,
            "/wizard task",
            &[]
        ));
        assert!(accepts_prompt_attachments(
            StreamFormat::PiRpc,
            "/skill:wizard task",
            &[]
        ));
        for command in [
            "/goal inspect the screenshot",
            "/plan inspect the screenshot",
        ] {
            assert!(accepts_prompt_attachments(
                StreamFormat::DshJsonRpc,
                command,
                &[]
            ));
        }
        assert!(!accepts_prompt_attachments(
            StreamFormat::DshJsonRpc,
            "/compact",
            &[]
        ));
        assert!(!accepts_prompt_attachments(
            StreamFormat::CodexAppServer,
            "/compact",
            &[]
        ));
        assert!(!accepts_prompt_attachments(
            StreamFormat::PiRpc,
            "/compact",
            &[]
        ));
        assert!(!accepts_prompt_attachments(
            StreamFormat::PiRpc,
            "/skill:wizard/file",
            &[]
        ));
        assert!(!accepts_prompt_attachments(
            StreamFormat::PiRpc,
            "/skill:",
            &[]
        ));
        let composed = "/wizard task\n\n# 附带文件\nPath: /work/example.pdf";
        assert_eq!(
            persistent_turn_prompt(StreamFormat::CodexAppServer, composed, "/wizard task", ""),
            composed
        );
    }

    /// 常驻路径上 `exit_code` 恒为 `None`（只有非持久分支才 `wait()` 子进程），
    /// 所以「非零退出 = 失败」这条规则在常驻会话上天然不触发。
    #[test]
    fn the_nonzero_exit_rule_does_not_apply_to_persistent_sessions() {
        assert!(!nonzero_exit_is_a_failure(None, false));
        assert!(!nonzero_exit_is_a_failure(None, true));
    }
}
