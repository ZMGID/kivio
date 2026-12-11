use std::collections::HashSet;

use serde::de::DeserializeOwned;
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tauri::{AppHandle, Emitter, Manager};

use crate::external_agents::{
    delegation::{Authority, DelegatedAgent},
    overrides, registry,
    spawn::external_agent_available,
    types::RuntimeAgentDef,
};
use crate::state::AppState;

use super::commands::catalog::{create_chat_conversation_configured, ConversationLaunch};
use super::orchestration_queue::{
    ChildTask, DelegationDispatch, DelegationTurn, OrchestrationQueue, QueueStatus, QueuedMessage,
};
use super::repository::{repository, repository_error};
use super::storage::{load_conversation, resolve_conversation_project};
use super::types::{AgentPlanMode, AgentRuntimeConfig, AgentRuntimeKind, Conversation};

static CREATE_CHILD: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
pub(crate) mod inputs;
pub(super) mod threads;
pub(crate) mod workspace;
use inputs::DeliveryInputs;

#[derive(Clone, Copy)]
pub(crate) enum Tool {
    Capabilities,
    CreateThreads,
    List,
    Read,
    Search,
    Update,
    Organize,
    Configure,
    Transfer,
    Wait,
    Launch,
    Send,
    Interrupt,
    Queue,
    Delegate,
    TaskStatus,
    TaskCancel,
    Schedule,
}

pub(crate) const VOICE_OWNER: &str = "@voice-orchestration";
pub(super) const WORKSPACE_EVENT_OWNER: &str = "@workspace-event";
pub(crate) const BOT_EVENT_OWNER: &str = "@bot-event";
pub(super) const BOT_EVENT_REQUEST_PREFIX: &str = "bot-event:";
pub(super) const BOT_PEER_REQUEST_PREFIX: &str = "bot-peer:";
pub(crate) const SUBMIT_OUTPUT_TOOL_NAME: &str = "kivio_submit_output";
pub(crate) const SUBMIT_OUTPUT_DESCRIPTION: &str = "Submit this turn's structured JSON result in `value` when the prompt requested an output_schema. Validation errors explain what did not match so you can fix `value` and call again; the parent reads the accepted output via task_status.";
pub(crate) const PENDING_REQUEST_TOOL_NAME: &str = "kivio_pending_request";
pub(crate) const PENDING_REQUEST_DESCRIPTION: &str = "List, read, or answer pending questions in an accessible thread. Private inputs and permission requests can only be answered by the user.";

pub(crate) fn cli_runtime_instructions(app: &AppHandle, conversation: &Conversation) -> String {
    let is_child = app
        .try_state::<OrchestrationQueue>()
        .is_some_and(|queue| queue.owner(&conversation.id).is_some());
    if is_read_only(conversation) {
        return "## Kivio-server tools\nRead-only `Kivio-server` tools are available: call `orchestrator_capabilities` directly, or use `tool_search` + `tool_call` (or direct calls if dynamically loaded) to read threads (`kivio_thread_*`), projects/worktrees (`kivio_project_*`, `kivio_worktree_*`), GitHub PRs/issues/CI, previews (`html_preview`, `html_render`), and configured search/fetch/knowledge services.".into();
    }
    if is_child {
        return "## Kivio delegated task\nCarry out this delegated task directly; do not spawn subagents or call `delegate_task` unless the task explicitly asks. When the prompt specifies a JSON Schema, submit the matching value via `Kivio-server` `tool_call` with `name: \"kivio_submit_output\"` and `arguments: {\"value\": ...}`. You can discover `parent_thread_id` and peer threads via `orchestrator_capabilities` or `kivio_thread_list`, and coordinate via `kivio_thread_read` / `kivio_thread_send` within your permission ceiling when needed. Use `tool_search` when you need other `Kivio-server` tools.".into();
    }
    cli_orchestration_prompt(conversation.agent_runtime.external_agent_id.as_deref())
}

fn cli_orchestration_prompt(agent_id: Option<&str>) -> String {
    let native_tool = match agent_id {
        Some("claude") => "Use the Claude tool exposed as `Agent` or `Task` in the foreground (`run_in_background: false`).",
        Some("codex") => "Use `spawn_agent` and wait for its result.",
        Some("opencode") => "Use the available OpenCode task tool with an allowed subagent.",
        Some("gemini") => "Invoke a specialist advertised in this Gemini session through its agent tool.",
        Some("kimi") => "Use Kimi's foreground `Agent`, or `AgentSwarm` for a batch when available.",
        Some("pi") => "Use the Pi extension's `subagent` only if this session exposes it.",
        Some("hermes") => "Use Hermes' own `delegate_task` from the delegation toolset. Host delegation uses the separate tool on the Kivio-server MCP server.",
        Some("grok") => "Use the available Grok `task` or `spawn_subagent` tool and collect its output in this turn.",
        Some("dsh") => "Use the subagent tool exposed by the active DSH profile, such as `subagent` or `subagent_fork`.",
        Some("antigravity") => "Use the available Antigravity `invoke_subagent` or `swarm` add action.",
        _ => "Use the native subagent tool exposed in this session.",
    };
    format!(
        r#"## Kivio-server orchestration & tools
Ordinary coding tasks need no Kivio-server tools.
- For parallel work in this turn with the same CLI, provider, checkout and inherited settings, collect the result here. {native_tool} A model from your provider's own catalog qualifies. A role that runs another provider's model requires host delegation. As a child, do the assigned work yourself unless your task explicitly asks for further delegation.
- Use Kivio-server's `delegate_task` when the user requests a background agent, a different CLI or provider (including the Kivio Agent), child settings beyond those inherited from this turn, an isolated checkout (`workspace_strategy: {{"kind": "worktree"}}`), schema-validated output (`output_schema`), or Kivio-managed delegation by name. If the user asks for a subagent and this session exposes no suitable native tool, use the host tool within the session's permissions.
- Call `orchestrator_capabilities` once before your first Kivio-server `delegate_task` (again only on error or a user-named runtime change). If a requested agent or model is unavailable, say so; never silently substitute or shell out to CLI binaries or `git worktree`.
- A Kivio-server `delegate_task` defaults to `mode: "async"` and reactively wakes this chat on child questions or completion (delivering inline `<delegated_task_result>` summaries). Each child starts with no parent history, so pass a self-contained `task` free of secrets. When a receipt includes `next`, continue other work or end your turn; never poll `task_status` or `sleep`. If woken by a child question, inspect and answer via `kivio_pending_request`. You may inspect or message accessible threads within your permission ceiling via `kivio_thread_list`, `kivio_thread_read`, and `kivio_thread_send`. Cancel unneeded delegations with `tool_call` -> `task_cancel` (never `kivio_thread_interrupt`). Reserve `kivio_thread_launch` and `create_threads` for opening separate threads when asked, not for subagents.
- Visuals & preview: for requested interactive charts, diagrams, or custom visuals, render inline with `html_render` (passing inline `html` or an absolute `.html` `path` so small edits don't re-emit the whole page) instead of starting a local server; publish simple cards, tables, and clean visuals directly without `html_preview`. Only use `html_preview` for complex charts, SVGs, or interactive views (at most 1-2 checks at default width/theme; fix only broken layout, overlap, clipping, or console/resource errors—never loop to pixel-polish), then publish with `html_render`. Save `.png` files when asked for exportable images, and use `kivio_preview` only when live browser or dev-server inspection is requested.
- Deferred tools: call `tool_search` for schemas, then `tool_call({{ "name", "arguments" }})` (or call directly if dynamically loaded) for `html_preview`, `kivio_preview`, `kivio_thread_*`, `kivio_pending_request`, `kivio_project_*`, `kivio_worktree_*`, `kivio_workflow`, GitHub `pull_request_*` / `link_pull_request` / `watch_pull_request` / `ci_*` / `*_issue*`, `device_*`, `request_secret` (use instead of asking for secrets/passwords in chat), `send_to_user`, `kivio_environment_links`, and configured `kivio_web_search` / `kivio_web_fetch` / `kivio_knowledge_search` / `kivio_generate_image`."#
    )
}

pub(crate) fn builtin_runtime_instructions(
    app: &AppHandle,
    conversation_id: &str,
    has_delegate_task: bool,
    has_submit_output: bool,
) -> Option<&'static str> {
    let is_child = app
        .try_state::<OrchestrationQueue>()
        .is_some_and(|queue| queue.owner(conversation_id).is_some());
    if is_child {
        return (has_delegate_task || has_submit_output).then_some(
            "## Delegated task\nThis is a delegated child conversation: carry out the assigned task directly, and do not spawn subagents or `delegate_task` unless the task explicitly asks. When the prompt specifies a JSON Schema, submit the matching value with `kivio_submit_output`. When coordination is needed, discover `parent_thread_id` and peers via `orchestrator_capabilities` / `kivio_thread_list` and read or message threads within your permission ceiling via `kivio_thread_read` / `kivio_thread_send`.",
        );
    }
    has_delegate_task.then_some(
        "## Cross-Agent Orchestration\n- Keep same-runtime parallel slices on `task`. Use on-demand `delegate_task` when the user asks for an external local CLI (`claude`, `codex`, `gemini`, `opencode`, `kimi`, `pi`, `hermes`, `grok`, `dsh`, `antigravity`), an isolated Git worktree (`workspace_strategy: {\"kind\": \"worktree\"}`), or structured `output_schema`.\n- Inspect `orchestrator_capabilities` once before your first `delegate_task` to check valid `agents`, `models`, `reasoning`, and `requires_confirmation`. If a requested agent or model is unavailable, say so; never silently substitute or shell out to CLI binaries or `git worktree`.\n- Delegated children start with no parent history: pass a self-contained `task` free of secrets. Default `mode=\"async\"` reactively wakes this chat on child questions (`kivio_pending_request`) or completion — follow `next` and end your turn instead of polling `task_status`. Use `kivio_thread_list` / `kivio_thread_read` / `kivio_thread_send` to inspect or message accessible threads within your permission ceiling. Cancel unneeded delegations with `task_cancel`, and reserve `create_threads` / `kivio_thread_launch` for opening separate threads when asked.",
    )
}

pub(crate) fn pending_request_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "action": {"enum": ["list", "read", "respond"]},
            "thread_id": {"type": "string"},
            "id": {"type": "string"},
            "answers": {"type": "object"},
        },
        "required": [],
        "additionalProperties": false,
    })
}

pub(crate) fn native_pending_request_definition() -> crate::mcp::types::ChatToolDefinition {
    crate::mcp::types::native_orchestration_tool(
        PENDING_REQUEST_TOOL_NAME,
        PENDING_REQUEST_DESCRIPTION,
        pending_request_schema(),
    )
}

pub(crate) fn execute_pending_request(
    app: &AppHandle,
    source: &str,
    grant: Option<&str>,
    args: &Value,
) -> Result<Value, String> {
    let action = args["action"].as_str().unwrap_or("list");
    let writing = action == "respond";
    let caller_thread = workspace_source(app, source, grant, writing)?;
    let queue = app
        .try_state::<OrchestrationQueue>()
        .ok_or("Orchestration is unavailable")?;
    let target_id = args["thread_id"].as_str().unwrap_or(source);
    let target = if writing {
        verify_write_target(app, &queue, source, target_id, false)?
    } else {
        accessible_thread(app, &queue, &caller_thread, target_id)?
    };
    let state = app.state::<AppState>();
    let run = state.chat_protocol().single_running_id(&target.id);
    if writing {
        let run = run.ok_or("No active turn with pending questions")?;
        let id = args["id"].as_str().ok_or("id is required")?;
        let answers = serde_json::from_value(args["answers"].clone())
            .map_err(|e| format!("Invalid answers: {e}"))?;
        state.chat_interactions().respond_question(
            id,
            Some(&run),
            super::ask_user::AskUserResponseResult {
                phase: super::ask_user::ASK_USER_PHASE_ANSWERED.into(),
                answers,
            },
        )?;
        super::protocol::resolve_user_prompt(app, &run, id);
        return Ok(json!({"answered": id}));
    }
    let questions = run
        .map(|run| state.chat_interactions().questions_for_run(&run))
        .unwrap_or_default();
    if action == "read" {
        let id = args["id"].as_str().ok_or("id is required")?;
        return questions
            .into_iter()
            .find(|q| q["id"] == id)
            .ok_or_else(|| "Unknown pending question".into());
    }
    Ok(json!({"questions": questions}))
}

pub(crate) fn call_native_pending_request<'a>(
    app: &'a AppHandle,
    ctx: &'a crate::mcp::registry::NativeToolContext<'a>,
    _name: &'a str,
    arguments: Value,
) -> crate::mcp::native_registry::NativeToolFuture<'a> {
    Box::pin(async move {
        let schema = pending_request_schema();
        super::tools::schema::validate_arguments(&schema, &arguments)?;
        let grant = credential_grant(app, &ctx.conversation_id);
        let value =
            execute_pending_request(app, &ctx.conversation_id, grant.as_deref(), &arguments)?;
        let mut result = crate::mcp::native_registry::text_tool_result(value.to_string());
        result.structured_content = Some(json!({"kivioMcpResult": value}));
        Ok(result)
    })
}

pub(crate) fn native_submit_output_definition() -> crate::mcp::types::ChatToolDefinition {
    crate::mcp::types::native_orchestration_tool(
        SUBMIT_OUTPUT_TOOL_NAME,
        SUBMIT_OUTPUT_DESCRIPTION,
        json!({"type":"object","properties":{"value":{}},"required":["value"],"additionalProperties":false}),
    )
}

pub(crate) fn call_native_submit_output<'a>(
    app: &'a AppHandle,
    ctx: &'a crate::mcp::registry::NativeToolContext<'a>,
    _name: &'a str,
    arguments: Value,
) -> crate::mcp::native_registry::NativeToolFuture<'a> {
    Box::pin(async move {
        let def = native_submit_output_definition();
        super::tools::schema::validate_arguments(&def.input_schema, &arguments)?;
        let grant = credential_grant(app, &ctx.conversation_id);
        let thread = workspace_source(app, &ctx.conversation_id, grant.as_deref(), false)?;
        let message = thread
            .messages
            .iter()
            .rev()
            .find(|m| m.role == "user")
            .ok_or("No current user turn")?;
        let task_id = app
            .try_state::<OrchestrationQueue>()
            .ok_or("Orchestration is unavailable")?
            .submit_output(
                &ctx.conversation_id,
                &message.id,
                arguments["value"].clone(),
            )?;
        let value = json!({"task_id": task_id, "accepted": true});
        let mut result = crate::mcp::native_registry::text_tool_result(value.to_string());
        result.structured_content = Some(json!({"kivioMcpResult": value}));
        Ok(result)
    })
}

pub(crate) fn append_native_tools(
    app: Option<&AppHandle>,
    conversation_id: Option<&str>,
    tools: &mut Vec<crate::mcp::types::ChatToolDefinition>,
) {
    for tool in
        Tool::native_tool_definitions().chain(std::iter::once(native_pending_request_definition()))
    {
        if !tools
            .iter()
            .any(|existing| existing.openai_tool_name() == tool.openai_tool_name())
        {
            tools.push(tool);
        }
    }
    if let (Some(app), Some(id)) = (app, conversation_id) {
        if app
            .try_state::<OrchestrationQueue>()
            .is_some_and(|queue| queue.has_active_output_schema(id))
        {
            let submit = native_submit_output_definition();
            if !tools
                .iter()
                .any(|existing| existing.openai_tool_name() == submit.openai_tool_name())
            {
                tools.push(submit);
            }
        }
    }
}

pub(crate) async fn enqueue_workspace_event(
    app: &AppHandle,
    conversation_id: &str,
    grant: &str,
    text: &str,
    request_id: &str,
) -> Result<(), String> {
    workspace_source(app, conversation_id, Some(grant), true)?;
    let queue = app.state::<OrchestrationQueue>();
    if !queue.contains_thread(conversation_id) {
        queue.reclaim_thread_capacity(app, VOICE_OWNER).await?;
    }
    let request = format!(
        "event:{:x}",
        Sha256::digest(
            serde_json::to_vec(&[conversation_id, request_id]).map_err(|e| e.to_string())?
        )
    );
    queue.save_with_inputs(
        WORKSPACE_EVENT_OWNER,
        conversation_id,
        text,
        Some(&request),
        Some(grant.to_owned()),
        QueueStatus::Queued,
        false,
        None,
        None,
        Default::default(),
    )?;
    queue.start_worker(app, conversation_id);
    Ok(())
}

pub(crate) async fn enqueue_bot_event(
    app: &AppHandle,
    bot_id: &str,
    conversation_id: &str,
    text: &str,
    request_id: &str,
    allow_when_paused: bool,
) -> Result<String, String> {
    let request = format!(
        "{BOT_EVENT_REQUEST_PREFIX}{:x}",
        Sha256::digest(
            serde_json::to_vec(&[bot_id, conversation_id, request_id]).map_err(|e| e.to_string())?
        )
    );
    let grant = if allow_when_paused {
        format!("bot_owner:{bot_id}")
    } else {
        format!("bot:{bot_id}")
    };
    enqueue_bot_message(app, conversation_id, text, &request, grant).await
}

pub(crate) async fn enqueue_peer_bot_message(
    app: &AppHandle,
    bot_id: Option<&str>,
    conversation_id: &str,
    text: &str,
    message_id: &str,
) -> Result<String, String> {
    let request = format!("{BOT_PEER_REQUEST_PREFIX}{message_id}");
    let grant = match bot_id {
        Some(bot_id) => format!("bot:{bot_id}"),
        None => format!("bot_reply:{conversation_id}"),
    };
    enqueue_bot_message(app, conversation_id, text, &request, grant).await
}

async fn enqueue_bot_message(
    app: &AppHandle,
    conversation_id: &str,
    text: &str,
    request: &str,
    grant: String,
) -> Result<String, String> {
    let target = load_conversation(app, conversation_id)?;
    if target.archived {
        return Err("目标会话已归档，无法投递".into());
    }
    authorize_delivery_target(app, BOT_EVENT_OWNER, "", None, Some(&grant), &target, false)?;
    let queue = app
        .try_state::<OrchestrationQueue>()
        .ok_or("协作队列不可用")?;
    if !queue.contains_thread(conversation_id) {
        queue.reclaim_thread_capacity(app, VOICE_OWNER).await?;
    }
    let (queued, _) = queue.save_with_inputs(
        BOT_EVENT_OWNER,
        conversation_id,
        text,
        Some(request),
        Some(grant),
        QueueStatus::Queued,
        false,
        None,
        None,
        Default::default(),
    )?;
    queue.start_worker(app, conversation_id);
    Ok(queued.id)
}

pub(crate) async fn enqueue_voice_to_bot_conversation(
    app: &AppHandle,
    conversation_id: &str,
    text: &str,
) -> Result<Value, String> {
    let queue = app
        .try_state::<OrchestrationQueue>()
        .ok_or("协作队列不可用")?;
    let entry = Caller::Voice
        .enqueue(
            app,
            &queue,
            conversation_id,
            text,
            None,
            threads::SendMode::Queue,
            None,
            false,
            Default::default(),
        )
        .await?;
    receipt_with_app(app, entry)
}

fn trim_nonempty(v: Option<&str>) -> Option<&str> {
    v.map(str::trim).filter(|s| !s.is_empty())
}

pub(crate) async fn resolve_bot_runtime_for_conversation(
    app: &AppHandle,
    caller: &Conversation,
    agent: Option<&str>,
    provider_id: Option<&str>,
    model: Option<&str>,
    reasoning: Option<&str>,
    approval_arguments: &Value,
) -> Result<crate::bots::types::BotRuntimeSelection, String> {
    if is_read_only(caller) {
        return Err("当前会话处于只读或纯问答模式，不能自动创建 Bot".into());
    }
    if caller.archived {
        return Err("当前会话已归档，不能创建 Bot".into());
    }
    if app
        .try_state::<OrchestrationQueue>()
        .is_some_and(|queue| queue.owner(&caller.id).is_some())
    {
        return Err("受委派的子对话不能自动创建 Bot".into());
    }
    if app
        .try_state::<crate::scheduled_tasks::ScheduledTasks>()
        .is_some_and(|tasks| tasks.is_scheduled_conversation_busy(&caller.id))
    {
        return Err("定时任务轮次不能自动创建 Bot".into());
    }

    let agent = trim_nonempty(agent);
    let provider_id = trim_nonempty(provider_id);
    let model = trim_nonempty(model);
    let reasoning = trim_nonempty(reasoning);
    let policy = builtin_approval_policy(app);

    if (agent.is_none() || agent == Some("default"))
        && provider_id.is_none()
        && model.is_none()
        && reasoning.is_none()
    {
        let mut default_rt = app
            .state::<AppState>()
            .settings_read()
            .chat
            .default_agent_runtime
            .clone();
        if default_rt.is_chat() {
            default_rt.kind = AgentRuntimeKind::Builtin;
        }
        let default_agent_id = if default_rt.is_external() {
            default_rt
                .external_agent_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("kivio")
                .to_string()
        } else {
            "kivio".to_string()
        };
        if default_agent_id == "kivio" {
            default_rt = AgentRuntimeConfig::default();
        }
        let route = delegated_route(caller, &default_agent_id, &[], &policy)?;
        let source_authority = runtime_authority(&caller.agent_runtime, &policy)?;
        let default_authority = runtime_authority(&default_rt, &policy)?;
        if route.requires_confirmation() || !source_authority.permits(default_authority) {
            let mut details = approval_arguments.clone();
            details["agent"] = json!(route.name());
            details["sandbox"] = json!(if default_rt.is_external() {
                default_rt.external_sandbox.as_deref()
            } else {
                Some(policy.as_str())
            });
            details["sandbox_label"] = json!(route.sandbox_label(&policy));
            details["cwd"] = json!(app.path().app_data_dir().ok().map(|dir| dir.join("bots")));
            approve_once(
                app,
                &caller.id,
                super::interaction_state::DELEGATED_RUNTIME_APPROVAL,
                &details,
            )
            .await?;
        }
        return Ok(crate::bots::types::BotRuntimeSelection::default());
    }

    let target_agent = agent.filter(|a| *a != "default").unwrap_or("kivio");
    let route = delegated_route(caller, target_agent, &[], &policy)?;
    if !route.available(app, caller, true).await {
        return Err(format!("指定的代理当前不可用或未安装: {target_agent}"));
    }

    let mut runtime = match route {
        DelegatedRoute::Builtin { .. } => AgentRuntimeConfig::default(),
        DelegatedRoute::External(delegated) => AgentRuntimeConfig {
            kind: AgentRuntimeKind::External,
            external_agent_id: Some(delegated.def.id.into()),
            external_sandbox: delegated.sandbox.map(str::to_owned),
            ..Default::default()
        },
    };
    let mut resolved_provider = None;
    let mut resolved_model = None;
    let mut thinking_level = None;
    if let Some(selection) =
        threads::select_runtime_config(app, caller, &runtime, provider_id, model, reasoning, true)
            .await?
    {
        if runtime.is_external() {
            runtime.external_model = selection.model;
            runtime.external_reasoning = selection.reasoning;
        } else {
            resolved_provider = Some(selection.provider_id);
            resolved_model = selection.model;
            thinking_level = selection.reasoning;
        }
    }

    if route.requires_confirmation() {
        let mut details = approval_arguments.clone();
        details["agent"] = json!(route.name());
        details["sandbox"] = json!(route.display_sandbox(&policy));
        details["sandbox_label"] = json!(route.sandbox_label(&policy));
        details["cwd"] = json!(app.path().app_data_dir().ok().map(|dir| dir.join("bots")));
        approve_once(
            app,
            &caller.id,
            super::interaction_state::DELEGATED_RUNTIME_APPROVAL,
            &details,
        )
        .await?;
    }

    Ok(crate::bots::types::BotRuntimeSelection {
        follow_default: false,
        agent_runtime: runtime,
        provider_id: resolved_provider,
        model: resolved_model,
        thinking_level,
    })
}

pub(crate) async fn resolve_bot_runtime_for_voice(
    app: &AppHandle,
    agent: Option<&str>,
    provider_id: Option<&str>,
    model: Option<&str>,
    reasoning: Option<&str>,
) -> Result<crate::bots::types::BotRuntimeSelection, String> {
    let agent = trim_nonempty(agent);
    let provider_id = trim_nonempty(provider_id);
    let model = trim_nonempty(model);
    let reasoning = trim_nonempty(reasoning);
    if (agent.is_none() || agent == Some("default"))
        && provider_id.is_none()
        && model.is_none()
        && reasoning.is_none()
    {
        return Ok(crate::bots::types::BotRuntimeSelection::default());
    }
    let target_agent = agent.filter(|a| *a != "default").unwrap_or("kivio");
    if target_agent == "kivio" {
        let state = app.state::<AppState>();
        let settings = state.settings_read();
        let (default_provider, default_model) = settings.effective_chat_model();
        let p = match provider_id {
            Some(pid) => settings.providers.iter().find(|p| p.enabled && p.id == pid),
            None => settings
                .providers
                .iter()
                .find(|p| {
                    p.enabled
                        && p.id == default_provider
                        && model.is_none_or(|req| p.enabled_models.iter().any(|m| m == req))
                })
                .or_else(|| match model {
                    Some(req) => settings
                        .providers
                        .iter()
                        .find(|p| p.enabled && p.enabled_models.iter().any(|m| m == req)),
                    None => settings
                        .providers
                        .iter()
                        .find(|p| p.enabled && !p.enabled_models.is_empty()),
                }),
        }
        .ok_or("Unknown or disabled provider")?;
        let m = match model {
            Some(req) => p.enabled_models.iter().find(|m| m.as_str() == req),
            None => p
                .enabled_models
                .iter()
                .find(|m| **m == default_model)
                .or_else(|| p.enabled_models.first()),
        }
        .ok_or("Model is unavailable for the selected provider")?;
        let thinking_level = if let Some(requested) = reasoning {
            let choices = threads::builtin_reasoning_choices(Some(p), m);
            threads::resolve_reasoning_choice(Some(requested), None, false, &choices, m)?
        } else {
            None
        };
        Ok(crate::bots::types::BotRuntimeSelection {
            follow_default: false,
            agent_runtime: AgentRuntimeConfig::default(),
            provider_id: Some(p.id.clone()),
            model: Some(m.clone()),
            thinking_level,
        })
    } else {
        let def = registry::get_agent_def(target_agent)
            .ok_or_else(|| format!("未知的外部 CLI 代理: {target_agent}"))?;
        if !external_agent_available(def, true).await {
            return Err(format!("指定的代理当前不可用或未安装: {target_agent}"));
        }
        let external_reasoning = if let Some(requested) = reasoning {
            let catalog = threads::model_catalog(app, target_agent, None).await?;
            let effective_model = model
                .filter(|m| *m != "default")
                .or_else(|| catalog["currentModel"].as_str());
            let choices = threads::catalog_reasoning_choices(&catalog, effective_model);
            let resolved = threads::resolve_reasoning_choice(
                Some(requested),
                None,
                false,
                &choices,
                effective_model.unwrap_or(target_agent),
            )?;
            threads::finalize_external_reasoning(
                target_agent,
                effective_model,
                Some(requested),
                resolved,
            )?
        } else {
            None
        };
        Ok(crate::bots::types::BotRuntimeSelection {
            follow_default: false,
            agent_runtime: AgentRuntimeConfig {
                kind: AgentRuntimeKind::External,
                external_agent_id: Some(target_agent.to_string()),
                external_model: model.map(str::to_string),
                external_reasoning,
                ..Default::default()
            },
            provider_id: None,
            model: None,
            thinking_level: None,
        })
    }
}

#[derive(Clone, Copy)]
pub(crate) enum Caller<'a> {
    Chat {
        source: &'a str,
        grant: Option<&'a str>,
    },
    Voice,
}

impl Caller<'_> {
    fn owner(&self) -> &str {
        match self {
            Self::Chat { source, .. } => source,
            Self::Voice => VOICE_OWNER,
        }
    }

    fn read_target(
        &self,
        app: &AppHandle,
        queue: &OrchestrationQueue,
        id: &str,
    ) -> Result<Conversation, String> {
        match self {
            Self::Chat { source, .. } => {
                let caller = load_conversation(app, source)?;
                check_ancestor_grants(app, queue, &caller)?;
                accessible_thread(app, queue, &caller, id)
            }
            Self::Voice => {
                let target = load_conversation(app, id)?;
                check_voice_target(&target)?;
                Ok(target)
            }
        }
    }

    fn write_target(
        &self,
        app: &AppHandle,
        queue: &OrchestrationQueue,
        id: &str,
        require_writable_target: bool,
    ) -> Result<Conversation, String> {
        match self {
            Self::Chat { source, .. } => {
                verify_write_target(app, queue, source, id, require_writable_target)
            }
            Self::Voice => {
                let target = load_conversation(app, id)?;
                check_voice_target(&target)?;
                if require_writable_target && is_read_only(&target) {
                    return Err("The destination thread is read-only".into());
                }
                Ok(target)
            }
        }
    }

    async fn enqueue(
        &self,
        app: &AppHandle,
        queue: &OrchestrationQueue,
        id: &str,
        text: &str,
        request_id: Option<&str>,
        mode: threads::SendMode,
        delegation_options: Option<String>,
        wake: bool,
        inputs: DeliveryInputs,
    ) -> Result<QueuedMessage, String> {
        let target = self.write_target(app, queue, id, true)?;
        if mode != threads::SendMode::Queue && !inputs.empty() {
            return Err("Attachments and structured output require queued delivery".into());
        }
        if matches!(mode, threads::SendMode::Steer | threads::SendMode::Auto) && inputs.empty() {
            ensure_not_blocked_on_question(app, &target.id)?;
        }
        let (voice_scope, delivered_text, delegated, wake_grant, followup_wake_grant) = match self {
            Self::Chat { source, grant } => {
                let is_direct_child = queue.owner(id).as_deref() == Some(*source);
                if is_direct_child {
                    let is_followup = delegation_options.is_none()
                        && queue.should_create_followup_delegation(source, id);
                    let target_active = app.state::<AppState>().chat_runtime().has_active_reply(id);
                    let immediate_delegation = delegation_options.is_some()
                        || (is_followup
                            && (matches!(
                                mode,
                                threads::SendMode::Queue | threads::SendMode::Restart
                            ) || (mode == threads::SendMode::Auto && !target_active)));
                    let immediate_wake = if delegation_options.is_some() {
                        if wake {
                            grant.map(str::to_owned)
                        } else {
                            None
                        }
                    } else if immediate_delegation {
                        grant.map(str::to_owned)
                    } else {
                        None
                    };
                    let deferred_followup_wake =
                        (is_followup && !immediate_delegation && mode == threads::SendMode::Auto)
                            .then(|| grant.map(str::to_owned))
                            .flatten();
                    (
                        None,
                        std::borrow::Cow::Borrowed(text),
                        immediate_delegation,
                        immediate_wake,
                        deferred_followup_wake,
                    )
                } else {
                    let caller_conv = load_conversation(app, source)?;
                    if !queue.contains_thread(id) {
                        queue.reclaim_thread_capacity(app, VOICE_OWNER).await?;
                    }
                    let cross_scope = format!(
                        "{}{}:{}",
                        super::orchestration_queue::CROSS_SCOPE_PREFIX,
                        credential_stamp(app, &caller_conv)?,
                        target_scope_stamp(app, &target)?
                    );
                    (
                        Some(cross_scope),
                        format_cross_thread_prompt(source, &caller_conv.title, id, text),
                        false,
                        None,
                        None,
                    )
                }
            }
            Self::Voice => {
                if !queue.contains_thread(id) {
                    queue.reclaim_thread_capacity(app, VOICE_OWNER).await?;
                }
                (
                    Some(target_scope_stamp(app, &target)?),
                    std::borrow::Cow::Borrowed(text),
                    delegation_options.is_some(),
                    None,
                    None,
                )
            }
        };
        let status = if mode == threads::SendMode::Queue {
            QueueStatus::Queued
        } else {
            QueueStatus::Steering
        };
        let (entry, created) = queue.save_with_inputs(
            self.owner(),
            id,
            &delivered_text,
            request_id,
            voice_scope,
            status,
            delegated,
            wake_grant,
            delegation_options,
            inputs,
        )?;
        if created && mode != threads::SendMode::Queue {
            return threads::send_now(app, entry, mode, false, followup_wake_grant).await;
        }
        queue.start_worker(app, id);
        Ok(entry)
    }
}

impl Tool {
    const ALL: [Self; 18] = [
        Self::Capabilities,
        Self::CreateThreads,
        Self::List,
        Self::Read,
        Self::Search,
        Self::Update,
        Self::Organize,
        Self::Configure,
        Self::Transfer,
        Self::Wait,
        Self::Launch,
        Self::Send,
        Self::Interrupt,
        Self::Queue,
        Self::Delegate,
        Self::TaskStatus,
        Self::TaskCancel,
        Self::Schedule,
    ];

    pub(crate) const fn name(self) -> &'static str {
        match self {
            Self::Capabilities => "orchestrator_capabilities",
            Self::CreateThreads => "create_threads",
            Self::List => "kivio_thread_list",
            Self::Read => "kivio_thread_read",
            Self::Search => "kivio_thread_search",
            Self::Update => "kivio_thread_update",
            Self::Organize => "kivio_thread_organize",
            Self::Configure => "kivio_thread_configure",
            Self::Transfer => "kivio_thread_transfer",
            Self::Wait => "kivio_thread_wait",
            Self::Launch => "kivio_thread_launch",
            Self::Send => "kivio_thread_send",
            Self::Interrupt => "kivio_thread_interrupt",
            Self::Queue => "kivio_thread_queue",
            Self::Delegate => "delegate_task",
            Self::TaskStatus => "task_status",
            Self::TaskCancel => "task_cancel",
            Self::Schedule => crate::scheduled_tasks::tools::TOOL_NAME,
        }
    }

    pub(crate) fn find(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|tool| tool.name() == name)
    }

    pub(crate) fn definitions(schedule_enabled: bool) -> impl Iterator<Item = Value> {
        Self::definitions_for_scope(schedule_enabled, true)
    }

    pub(crate) fn definitions_for_scope(
        schedule_enabled: bool,
        writable: bool,
    ) -> impl Iterator<Item = Value> {
        Self::ALL
            .into_iter()
            .filter(move |tool| schedule_enabled || !matches!(tool, Self::Schedule))
            .filter(move |tool| {
                writable
                    || !matches!(
                        tool,
                        Self::Launch
                            | Self::Delegate
                            | Self::CreateThreads
                            | Self::Update
                            | Self::Organize
                            | Self::Send
                            | Self::Interrupt
                            | Self::TaskCancel
                    )
            })
            .map(Self::definition)
    }

    pub(crate) fn definition(self) -> Value {
        let string = || json!({"type":"string", "minLength":1});
        let page_size = || json!({"type":"integer","minimum":1,"maximum":20});
        let (description, mut properties, required) = match self {
            Self::Capabilities => ("List available local CLI and Kivio agents, configured models, per-model reasoning options, inherited runtime config, delegation depth, and credential scope. Call once before your first Kivio-server delegate_task (and again only on error or a user-requested runtime change); use search to filter agents and models.", json!({"search":string()}),json!([])),
            Self::CreateThreads => ("Create up to 20 standalone or background threads when the user asks for separate threads. Each item takes a title, optional agent, provider_id, model, reasoning, workspace_strategy, and optional prompt to queue a turn. Keep request_id to resume the same batch.",json!({"threads":{"type":"array","minItems":1,"maxItems":20,"items":{"type":"object","properties":{"title":string(),"prompt":string(),"agent":string(),"provider_id":string(),"model":string(),"reasoning":string(),"project_id":string(),"workspace_strategy":workspace::strategy_schema()},"additionalProperties":false}},"request_id":string()}),json!(["threads"])),
            Self::List => ("List accessible threads, projects, or agents. The agents view shows each runtime's native mode.", json!({"limit":page_size(),"offset":{"type":"integer","minimum":0},"view":{"type":"string","enum":["threads","projects","agents"]},"project_id":string(),"all_projects":{"type":"boolean"},"include_subagents":{"type":"boolean"}}), json!([])),
            Self::Read => ("Read thread messages in chronological order. Page backwards using before_id, or forwards using after_id (empty string starts at the beginning). Activity includes tool outcomes, public question answers and attachment metadata. Read more tools for an item using item_id and tool_offset=next_tool_offset. For longer text, supply item_id and text_offset in characters.", json!({"thread_id":string(),"limit":page_size(),"before_id":string(),"after_id":{"type":"string"},"item_id":string(),"text_offset":{"type":"integer","minimum":0},"tool_offset":{"type":"integer","minimum":0},"view":{"enum":["messages","activity"]}}), json!([])),
            Self::Search => ("Find accessible threads by title or message text. Continue using next_offset.", json!({"query":{"type":"string","minLength":1,"maxLength":256},"limit":page_size(),"offset":{"type":"integer","minimum":0}}), json!(["query"])),
            Self::Update => ("Rename a thread or regenerate its title from the first turn.", json!({"thread_id":string(),"action":{"enum":["rename","regenerate_title"]},"title":{"type":"string","minLength":1,"maxLength":200}}), json!(["action"])),
            Self::Organize => ("Pin, archive, snooze, settle, or mark a thread unread. snooze needs an RFC 3339 snoozed_until. Settling a running thread takes effect only when its turn succeeds with no queued work.", json!({"thread_id":string(),"action":{"enum":["pin","unpin","archive","unarchive","snooze","unsnooze","settle","unsettle","mark_unread","mark_read"]},"snoozed_until":string()}), json!(["action"])),
            Self::Configure => ("Read the thread's current provider, model, reasoning level, and permission mode. Set model or reasoning (or \"default\" to clear reasoning override) with the same runtime. For a built-in thread, provider_id may select a configured provider.", json!({"thread_id":string(),"model":string(),"provider_id":string(),"reasoning":string()}), json!([])),
            Self::Transfer => ("Fork a persisted thread at message_id (default latest saved message). merge_back attaches visible text since that fork to the original thread's next message, up to 16,000 characters. status shows transfers and delivery.", json!({"thread_id":string(),"action":{"enum":["fork","merge_back","status"]},"target_thread_id":string(),"message_id":string()}), json!(["action"])),
            Self::Wait => ("Wait for a delegated task_id, a retained run_id, or the currently running replies of a thread (up to 60s). Idle threads return immediately unless until_delegated_work_settled or until_output is set. On timeout, if the result includes `next`, end your turn to receive the completion wake notice instead of polling; without `next`, call again.", json!({"thread_id":string(),"task_id":string(),"run_id":string(),"timeout_ms":{"type":"integer","minimum":1,"maximum":60000},"until_delegated_work_settled":{"type":"boolean"},"until_output":{"type":"boolean"}}), json!([])),
            Self::Launch => ("Create a standalone Kivio thread when the user asks to open a separate thread. Optional agent, provider_id, model, and reasoning configure the target runtime (pass \"default\" to clear inherited reasoning). Defaults to this thread's workspace; pass project_id or workspace_strategy (root, existing_worktree, worktree) to target another project or worktree.", json!({"title":string()}), json!(["title"])),
            Self::Send => ("Send text to an accessible thread. queue (default) starts a new turn when idle. steer requires a runtime accepting mid-turn input. auto tries steering, then queues. restart interrupts the active reply and queues a new turn. request_id deduplicates queued sends.", json!({"thread_id":string(),"text":string(),"request_id":string(),"mode":{"enum":["auto","queue","steer","restart"]}}), json!(["thread_id","text"])),
            Self::Interrupt => ("Stop a specific run or all active replies in an accessible destination thread; to cancel a delegated task and its child work, use task_cancel instead.", json!({"thread_id":string(),"run_id":string()}), json!(["thread_id"])),
            Self::Queue => ("List, read, edit, cancel, promote_to_steer, or reorder messages in a destination thread's send queue. Only queued messages can change. Reorder before before_id, or omit before_id to move to the end.", json!({"action":{"type":"string","enum":["list","read","edit","cancel","reorder","promote_to_steer"]},"thread_id":string(),"id":string(),"text":string(),"before_id":string(),"limit":page_size(),"offset":{"type":"integer","minimum":0}}), json!(["action"])),
            Self::Delegate => ("Delegate an independent subagent task when the user requests background execution, another runtime, separate settings or checkout, validated output, or this tool by name. Use the available native subagent tool for ordinary parallel work in this turn. The child starts with no parent history. Include self-contained context and requirements in task, and never put secrets in task. Default mode=async: chat callers receive a completion wake notice when idle unless wake_on_completion is false; when the receipt includes `next`, continue other work and end your turn instead of polling task_status. Choose an available agent, model, and reasoning (see orchestrator_capabilities; pass \"default\" to clear inherited reasoning), or inherit the current runtime; pass workspace_strategy={kind:\"worktree\"} for an isolated Git branch/checkout. Use mode=wait (up to 45s) or kivio_thread_wait (up to 60s) only if this turn must block for the result.", json!({"task":string(),"title":string(),"request_id":string(),"wake_on_completion":{"type":"boolean"},"mode":{"enum":["async","wait"]},"timeout_ms":{"type":"integer","minimum":1,"maximum":45000}}), json!(["task"])),
            Self::TaskStatus => ("Read one delegated task or queued message by task_id, returning work_state (working, waiting_for_children, result_available), response, and validated output. Do not poll a running task when its receipt says completion wakes this thread; a finished turn with work_state=waiting_for_children is still running child work. Reading a finished task marks it delivered. If you must block in the current turn, use kivio_thread_wait.", json!({"task_id":string()}), json!(["task_id"])),
            Self::TaskCancel => ("Cancel a queued or running delegated task by task_id, stopping its child thread's active/queued turns and descendant delegations. Finished results are retained.", json!({"task_id":string()}), json!(["task_id"])),
            Self::Schedule => {
                let tool = crate::scheduled_tasks::tools::tool_definition();
                return json!({"name":tool.name,"description":tool.description,"inputSchema":tool.input_schema});
            }
        };
        if matches!(self, Self::Send | Self::Delegate) {
            properties["attachments"] =
                json!({"type":"array","maxItems":4,"items":inputs::UploadedFile::schema()});
            properties["output_schema"] = json!({"type":"object","description":"The recipient must submit JSON matching this schema using kivio_submit_output."});
        }
        if matches!(self, Self::Launch | Self::Delegate) {
            for key in ["project_id", "agent", "provider_id", "model", "reasoning"] {
                properties[key] = string();
            }
            properties["workspace_strategy"] = workspace::strategy_schema();
        }
        json!({
            "name":self.name(),"description":description,
            "inputSchema":{"type":"object","properties":properties,"required":required,"additionalProperties":false},
        })
    }

    pub(crate) const NATIVE_CHAT_TOOLS: [Self; 10] = [
        Self::Capabilities,
        Self::Delegate,
        Self::CreateThreads,
        Self::TaskStatus,
        Self::TaskCancel,
        Self::List,
        Self::Read,
        Self::Send,
        Self::Wait,
        Self::Interrupt,
    ];

    pub(crate) fn native_definition(self) -> crate::mcp::types::ChatToolDefinition {
        let mut definition = self.definition();
        let schema = definition["inputSchema"].take();
        crate::mcp::types::native_orchestration_tool(
            self.name(),
            definition["description"].as_str().unwrap_or_default(),
            schema,
        )
    }

    pub(crate) fn call_native<'a>(
        app: &'a AppHandle,
        ctx: &'a crate::mcp::registry::NativeToolContext<'a>,
        name: &'a str,
        arguments: Value,
    ) -> crate::mcp::native_registry::NativeToolFuture<'a> {
        Box::pin(async move {
            let tool =
                Self::find(name).ok_or_else(|| format!("Unknown orchestration tool: {name}"))?;
            let grant = credential_grant(app, &ctx.conversation_id);
            let value = tool
                .call(
                    app,
                    Caller::Chat {
                        source: &ctx.conversation_id,
                        grant: grant.as_deref(),
                    },
                    arguments,
                )
                .await?;
            let content = serde_json::to_string(&value).map_err(|error| error.to_string())?;
            let mut result = crate::mcp::native_registry::text_tool_result(content);
            result.structured_content = Some(json!({"kivioMcpResult": value}));
            Ok(result)
        })
    }

    pub(crate) fn native_tool_definitions(
    ) -> impl Iterator<Item = crate::mcp::types::ChatToolDefinition> {
        Self::NATIVE_CHAT_TOOLS
            .into_iter()
            .map(Self::native_definition)
    }

    pub(crate) async fn call(
        self,
        app: &AppHandle,
        caller: Caller<'_>,
        arguments: Value,
    ) -> Result<Value, String> {
        let dispatch = match (self, caller) {
            (Self::Delegate | Self::CreateThreads, Caller::Chat { source, .. }) => {
                app.try_state::<AppState>().and_then(|state| {
                    state
                        .chat_protocol()
                        .single_running(source, |run| DelegationDispatch {
                            run_id: run.run_id.clone(),
                            message_id: run.message_id.clone(),
                            source_agent_id: None,
                        })
                })
            }
            _ => None,
        };
        self.call_inner(app, caller, arguments, None, dispatch)
            .await
    }

    pub(crate) async fn call_approved_peer_task(
        self,
        app: &AppHandle,
        source: &str,
        grant: &str,
        arguments: Value,
        review: &PeerApproval,
    ) -> Result<Value, String> {
        if !matches!(self, Self::Delegate | Self::TaskStatus | Self::TaskCancel) {
            return Err("Unsupported peer task operation".into());
        }
        workspace_source(app, source, Some(grant), !matches!(self, Self::TaskStatus))?;
        self.call_inner(
            app,
            Caller::Chat {
                source,
                grant: Some(grant),
            },
            arguments,
            Some(review),
            None,
        )
        .await
    }

    async fn call_inner(
        self,
        app: &AppHandle,
        caller: Caller<'_>,
        arguments: Value,
        approved_peer_task: Option<&PeerApproval>,
        dispatch: Option<DelegationDispatch>,
    ) -> Result<Value, String> {
        let wait = matches!(self, Self::Delegate) && arguments["mode"] == "wait";
        if matches!(self, Self::Delegate) && !wait && arguments.get("timeout_ms").is_some() {
            return Err("timeout_ms requires wait mode".into());
        }
        let timeout = std::time::Duration::from_millis(
            arguments["timeout_ms"]
                .as_u64()
                .unwrap_or(10_000)
                .min(45_000),
        );
        let receipt = self
            .execute(app, caller, arguments, approved_peer_task, dispatch)
            .await?;
        if !wait {
            return Ok(receipt);
        }
        let queue = app.state::<OrchestrationQueue>();
        let state = app.state::<AppState>();
        let id = receipt["id"].as_str().ok_or("Missing task receipt")?;
        let thread = receipt["thread_id"].as_str().ok_or("Missing task thread")?;
        let (current, human) = {
            let _wait_guard = queue.guard_task_wait(caller.owner(), id);
            tokio::select! {
                result=queue.wait(caller.owner(),id,timeout) => (result?,false),
                _=state.chat_protocol().wait_for_human_input(thread) => (queue.get(caller.owner(),id)?,true),
            }
        };
        if let Caller::Chat { source, grant } = caller {
            workspace_source(app, source, grant, false)?;
        }
        caller.read_target(app, &queue, thread)?;
        let pending = current.status.is_pending();
        if pending && !human {
            queue.catch_up_after_wait_timeout(app, caller.owner(), thread);
        }
        let entry = if pending {
            current
        } else {
            queue.acknowledge(caller.owner(), id)?
        };
        let mut result = crate::chat::orchestration::receipt_with_app(app, entry)?;
        result["timed_out"] = json!(pending && !human);
        result["awaiting_input"] = json!(pending && human);
        Ok(result)
    }

    async fn execute(
        self,
        app: &AppHandle,
        caller: Caller<'_>,
        arguments: Value,
        approved_peer_task: Option<&PeerApproval>,
        dispatch: Option<DelegationDispatch>,
    ) -> Result<Value, String> {
        let queue = app
            .try_state::<OrchestrationQueue>()
            .ok_or("Orchestration is unavailable")?;
        let definition = self.definition();
        super::tools::schema::validate_arguments(&definition["inputSchema"], &arguments)?;
        if matches!(self, Self::Delegate) && arguments.get("target").is_some() {
            return Err(
                "A linked-environment delegation must be routed by the environment service".into(),
            );
        }
        let action = arguments.get("action").and_then(Value::as_str);
        let read_only = match self {
            Self::Capabilities
            | Self::List
            | Self::Read
            | Self::Search
            | Self::Wait
            | Self::TaskStatus => true,
            Self::Queue => matches!(action, Some("list" | "read")),
            Self::Configure => {
                arguments.get("model").is_none()
                    && arguments.get("provider_id").is_none()
                    && arguments.get("reasoning").is_none()
            }
            Self::Transfer => action == Some("status"),
            Self::Schedule => action == Some("list"),
            _ => false,
        };
        if matches!(self, Self::Schedule) && !crate::scheduled_tasks::tools::mcp_enabled(app) {
            return Err("The schedule tool is disabled".into());
        }
        let mut confirmed_route = None;
        let mut confirmed_workspace = None;
        let preview = if matches!(self, Self::Send | Self::Delegate) {
            Some(DeliveryInputs::approval_arguments(&arguments)?)
        } else {
            None
        };
        let approval_arguments = preview.as_ref().unwrap_or(&arguments);
        let source = if let Caller::Chat { source, grant } = caller {
            let thread = workspace_source(app, source, grant, !read_only)?;
            if matches!(self, Self::CreateThreads) {
                return threads::batch(app, &queue, caller, arguments, dispatch).await;
            }
            if !read_only {
                if matches!(self, Self::Schedule) {
                    if queue.owner(source).is_some() {
                        return Err("Managed child threads can only list scheduled tasks".into());
                    }
                    if crate::scheduled_tasks::service(app).is_scheduled_conversation_busy(source) {
                        return Err("A scheduled turn cannot modify scheduled tasks".into());
                    }
                }
                if matches!(self, Self::Launch | Self::Delegate) {
                    queue.check_delegation_depth(app, source)?;
                    if matches!(self, Self::Delegate) {
                        let args: Delegate = parse(arguments.clone())?;
                        if let Some(result) = existing_delegation(app, &queue, caller, &args)? {
                            return receipt_with_app(app, result);
                        }
                        let request = args
                            .request_id
                            .as_deref()
                            .map(|id| format!("delegate:{id}"));
                        queue.preflight_child_task(source, request.as_deref(), &args.inputs)?;
                    }
                    if let Some(agent) = arguments
                        .get("agent")
                        .and_then(Value::as_str)
                        .or_else(|| runtime_agent_id(&thread.agent_runtime))
                    {
                        let policy = builtin_approval_policy(app);
                        let ancestors = granting_callers(app, &queue, &thread)?;
                        let route = delegated_route(&thread, agent, &ancestors, &policy)?;
                        if !route.available(app, &thread, true).await {
                            return Err(format!("Agent runtime is unavailable: {agent}"));
                        }
                        if let Some(review) = approved_peer_task {
                            let stamp = delegation_context(app, &thread, route, &policy)?;
                            if review.runtime.as_ref() != Some(&stamp) {
                                return Err("The reviewed remote runtime changed".into());
                            }
                            if route.requires_confirmation() {
                                confirmed_route = Some(stamp);
                            }
                        } else if route.requires_confirmation() {
                            let stamp = delegation_context(app, &thread, route, &policy)?;
                            let mut details = approval_arguments.clone();
                            details["agent"] = json!(route.name());
                            details["sandbox"] = json!(route.display_sandbox(&policy));
                            details["sandbox_label"] = json!(route.sandbox_label(&policy));
                            details["cwd"] =
                                json!(crate::external_agents::workspace::resolve_loaded_cwd(
                                    app, &thread
                                )?);
                            approve_once(
                                app,
                                source,
                                super::interaction_state::DELEGATED_RUNTIME_APPROVAL,
                                &details,
                            )
                            .await?;
                            confirmed_route = Some(stamp);
                        }
                    }
                    let strategy: Option<workspace::Strategy> = arguments
                        .get("workspace_strategy")
                        .cloned()
                        .map(parse)
                        .transpose()?;
                    if let Some(proposed) = workspace::prepare(
                        app,
                        &thread,
                        arguments["project_id"].as_str(),
                        strategy.as_ref(),
                    )
                    .await?
                    {
                        if let Some(review) = approved_peer_task {
                            if review.workspace.as_ref() != Some(&proposed) {
                                return Err("The reviewed remote workspace changed".into());
                            }
                        } else {
                            approve_once(
                                app,
                                source,
                                self.name(),
                                &proposed.approval(approval_arguments),
                            )
                            .await?;
                        }
                        confirmed_workspace = Some(proposed);
                    }
                }
                check_grant(app, &load_conversation(app, source)?, grant)?;
            }
            Some(thread)
        } else {
            None
        };
        let owner = caller.owner();
        match self {
            Self::CreateThreads => threads::batch(app, &queue, caller, arguments, dispatch).await,
            Self::Capabilities => {
                let mut agents = Box::pin(Self::List.call(app, caller, json!({"view":"agents"})))
                    .await?["agents"]
                    .take();
                let search = arguments["search"]
                    .as_str()
                    .unwrap_or_default()
                    .trim()
                    .to_lowercase();
                if let Some(rows) = agents.as_array_mut() {
                    let mut matches = Vec::new();
                    for mut agent in std::mem::take(rows) {
                        let id = agent["id"].as_str().unwrap_or_default();
                        let name_matches = search.is_empty()
                            || id.to_lowercase().contains(&search)
                            || agent["name"]
                                .as_str()
                                .is_some_and(|s| s.to_lowercase().contains(&search));
                        if let Some(def) = registry::get_agent_def(id) {
                            let catalog = threads::model_catalog(
                                app,
                                id,
                                source.as_ref().map(|s| s.id.clone()),
                            )
                            .await?;
                            let models: Vec<_> = catalog["models"]
                                .as_array()
                                .into_iter()
                                .flatten()
                                .filter_map(|m| m["id"].as_str())
                                .filter(|model| {
                                    name_matches || model.to_lowercase().contains(&search)
                                })
                                .take(32)
                                .collect();
                            if !name_matches && models.is_empty() {
                                continue;
                            }
                            let config = overrides::agent_config(id).unwrap_or_default();
                            agent["providers"] = json!(config.providers.iter().filter(|p| !p.disabled)
                                .filter(|p| matches!(def.provider_profile, crate::external_agents::types::ProviderProfileStrategy::Dsh|crate::external_agents::types::ProviderProfileStrategy::Pi|crate::external_agents::types::ProviderProfileStrategy::OpenCode) || p.id == config.current_provider)
                                .take(20).map(|p| json!({"id":p.id,"name":p.name})).collect::<Vec<_>>());
                            agent["models"] = json!(models);
                            agent["reasoning"] =
                                json!(threads::catalog_reasoning_choices(&catalog, None));
                            if let Some(by_model) =
                                catalog.get("reasoningByModel").and_then(Value::as_object)
                            {
                                let mapped: serde_json::Map<String, Value> = models
                                    .iter()
                                    .filter_map(|model| {
                                        by_model.get(*model)?;
                                        let choices = threads::catalog_reasoning_choices(
                                            &catalog,
                                            Some(model),
                                        );
                                        Some(((*model).to_owned(), json!(choices)))
                                    })
                                    .collect();
                                if !mapped.is_empty() {
                                    agent["reasoning_by_model"] = Value::Object(mapped);
                                }
                            }
                            if let Some(model) = catalog["currentModel"]
                                .as_str()
                                .filter(|m| !m.is_empty() && *m != "default")
                            {
                                agent["default_model"] = json!(model);
                            }
                            if let Some(reasoning) = catalog["currentReasoning"]
                                .as_str()
                                .filter(|r| !r.is_empty() && !r.eq_ignore_ascii_case("default"))
                            {
                                agent["default_reasoning"] = json!(reasoning);
                            }
                            agent["capabilities"] = json!(def.capabilities());
                        } else if id == "kivio" {
                            let state = app.state::<AppState>();
                            let settings = state.settings_read();
                            let enabled_providers: Vec<_> = settings
                                .providers
                                .iter()
                                .filter(|p| p.enabled && !p.enabled_models.is_empty())
                                .collect();
                            let mut models = Vec::new();
                            let mut reasoning_by_model = serde_json::Map::new();
                            for p in &enabled_providers {
                                for m in &p.enabled_models {
                                    if (name_matches
                                        || m.to_lowercase().contains(&search)
                                        || p.name.to_lowercase().contains(&search))
                                        && !models.contains(&m.as_str())
                                    {
                                        let choices =
                                            threads::builtin_reasoning_choices(Some(p), m);
                                        if !choices.is_empty() {
                                            reasoning_by_model.insert(m.clone(), json!(choices));
                                        }
                                        models.push(m.as_str());
                                        if models.len() == 32 {
                                            break;
                                        }
                                    }
                                }
                                if models.len() == 32 {
                                    break;
                                }
                            }
                            if !name_matches && models.is_empty() {
                                continue;
                            }
                            agent["providers"] = json!(enabled_providers
                                .iter()
                                .take(20)
                                .map(|p| json!({"id": p.id, "name": p.name}))
                                .collect::<Vec<_>>());
                            agent["models"] = json!(models);
                            if !reasoning_by_model.is_empty() {
                                agent["reasoning_by_model"] = Value::Object(reasoning_by_model);
                            }
                            let (_, default_model) = settings.effective_chat_model();
                            if !default_model.trim().is_empty() {
                                agent["default_model"] = json!(default_model);
                            }
                        } else if !name_matches {
                            continue;
                        }
                        matches.push(agent);
                    }
                    *rows = matches;
                }
                let state = app.state::<AppState>();
                let settings = state.settings_read();
                let providers: Vec<_> = settings
                    .providers
                    .iter()
                    .filter(|p| p.enabled)
                    .filter_map(|p| {
                        let models: Vec<_> = p
                            .enabled_models
                            .iter()
                            .filter(|m| {
                                m.to_lowercase().contains(&search)
                                    || p.name.to_lowercase().contains(&search)
                            })
                            .take(20)
                            .collect();
                        if models.is_empty() {
                            return None;
                        }
                        let mut row = json!({"id":p.id,"name":p.name,"models":models});
                        let reasoning_by_model: serde_json::Map<String, Value> = models
                            .iter()
                            .filter_map(|model| {
                                let choices = threads::builtin_reasoning_choices(Some(p), model);
                                (!choices.is_empty()).then(|| ((*model).clone(), json!(choices)))
                            })
                            .collect();
                        if !reasoning_by_model.is_empty() {
                            row["reasoning_by_model"] = Value::Object(reasoning_by_model);
                        }
                        Some(row)
                    })
                    .take(20)
                    .collect();
                let max_depth = settings.chat_tools.task_max_recursion_depth;
                drop(settings);
                let depth = source
                    .as_ref()
                    .map(|s| queue.ancestor_grants(&s.id))
                    .transpose()?
                    .map(|v| v.len());
                let inherited = source.as_ref().map(|s| {
                    if s.agent_runtime.is_external() {
                        json!({
                            "agent": s.agent_runtime.external_agent_id.as_deref().unwrap_or("kivio"),
                            "provider_id": s.agent_runtime.external_agent_id.as_deref(),
                            "model": s.agent_runtime.external_model.as_deref(),
                            "reasoning": s.agent_runtime.external_reasoning.as_deref(),
                        })
                    } else {
                        json!({
                            "agent": "kivio",
                            "provider_id": s.provider_id,
                            "model": s.model,
                            "reasoning": s.thinking_level.as_deref(),
                        })
                    }
                });
                let current_thread_id = source.as_ref().map(|s| s.id.as_str());
                let parent_thread_id = source.as_ref().and_then(|s| {
                    queue
                        .owner(&s.id)
                        .or_else(|| s.forked_from.as_ref().map(|f| f.conversation_id.clone()))
                });
                Ok(
                    json!({"agents":agents,"providers":providers,"inherited":inherited,"max_delegation_depth":max_depth,"depth":depth,
                    "current_thread_id":current_thread_id,"parent_thread_id":parent_thread_id,
                    "scope":if source.is_some() {"threads_within_authority"}else{"visible_active_threads"},
                    "read_only":match (&source, caller) {(Some(s),Caller::Chat{grant,..})=>check_grant(app,s,grant).is_err(),_=>false}}),
                )
            }
            Self::List => {
                let args: ThreadList = parse(arguments)?;
                let limit = args.page.limit()?;
                if let Some(source) = source {
                    if args.view == ThreadListView::Agents && args.project_id.is_none() {
                        let agents = match caller {
                            Caller::Chat { grant, .. }
                                if check_grant(app, &source, grant).is_ok()
                                    && queue.check_delegation_depth(app, &source.id).is_ok() =>
                            {
                                available_agents(
                                    app,
                                    Some(&source),
                                    &granting_callers(app, &queue, &source)?,
                                )
                                .await
                            }
                            _ => Vec::new(),
                        };
                        return Ok(json!({"agents":agents}));
                    }
                    if args.view == ThreadListView::Projects {
                        return Ok(
                            json!({"projects": super::voice_orchestrator::list_projects(app)?}),
                        );
                    }
                    if args.view != ThreadListView::Threads {
                        return Err("Unsupported thread list view".into());
                    }
                    let ids = discoverable_thread_ids(
                        app,
                        &queue,
                        &source,
                        args.project_id.as_deref(),
                        args.all_projects.unwrap_or(false),
                        args.include_subagents.unwrap_or(true),
                    )?;
                    let mut threads = Vec::with_capacity(limit);
                    let mut cursor = args.page.offset;
                    while cursor < ids.len() && threads.len() < limit {
                        let id = &ids[cursor];
                        cursor += 1;
                        if let Ok(thread) = accessible_thread(app, &queue, &source, id) {
                            threads.push(thread_info(app, &thread));
                        }
                    }
                    let parent_thread_id = queue.owner(&source.id).or_else(|| {
                        source
                            .forked_from
                            .as_ref()
                            .map(|f| f.conversation_id.clone())
                    });
                    return Ok(json!({
                        "current_thread_id": source.id,
                        "parent_thread_id": parent_thread_id,
                        "threads": threads,
                        "next_offset": (cursor < ids.len()).then_some(cursor),
                    }));
                }
                use super::voice_orchestrator as voice;
                match args.view {
                    ThreadListView::Threads => {
                        voice::list_threads(app, args.page.offset, limit, args.project_id).await
                    }
                    ThreadListView::Projects => Ok(json!({"projects": voice::list_projects(app)?})),
                    ThreadListView::Agents => {
                        Ok(json!({"agents": available_agents(app, None, &[]).await}))
                    }
                }
            }
            Self::Read => {
                let args: Read = parse(arguments)?;
                let (thread, caller_id) = match source {
                    Some(source) => {
                        let id = args.thread_id.as_deref().unwrap_or(&source.id);
                        let target = accessible_thread(app, &queue, &source, id)?;
                        (target, Some(source.id))
                    }
                    None => (
                        caller.read_target(
                            app,
                            &queue,
                            args.thread_id
                                .as_deref()
                                .ok_or("thread_id is required for voice")?,
                        )?,
                        None,
                    ),
                };
                let mut result = threads::read(Some(&queue), &thread, args)?;
                if let Some(source_id) = caller_id.as_deref() {
                    if queue.owner(&thread.id).as_deref() == Some(source_id) {
                        let saw_latest_untruncated = result["next_after_id"].is_null()
                            && result["messages"]
                                .as_array()
                                .and_then(|arr| arr.last())
                                .is_some_and(|last| last["next_text_offset"].is_null());
                        if saw_latest_untruncated {
                            let _ =
                                queue.acknowledge_completed_child_on_read(source_id, &thread.id);
                        }
                    }
                }
                result["thread"] = thread_info(app, &thread);
                Ok(result)
            }
            Self::Search => threads::search(app, &queue, source.as_ref(), parse(arguments)?).await,
            Self::Update => {
                threads::update(app, &queue, caller, source.as_ref(), parse(arguments)?).await
            }
            Self::Organize => {
                threads::organize(app, &queue, caller, source.as_ref(), parse(arguments)?).await
            }
            Self::Configure => {
                threads::configure(app, &queue, caller, source.as_ref(), parse(arguments)?).await
            }
            Self::Transfer => {
                threads::transfer(app, &queue, caller, source.as_ref(), parse(arguments)?).await
            }
            Self::Wait => {
                threads::wait(app, &queue, caller, source.as_ref(), parse(arguments)?).await
            }
            Self::Launch => {
                let args: Launch = parse(arguments)?;
                let _creation = CREATE_CHILD.lock().await;
                let (id, _) = launch(
                    app,
                    &queue,
                    caller,
                    &args.title,
                    args.route,
                    confirmed_route.as_deref(),
                    confirmed_workspace,
                    None,
                )
                .await?;
                Ok(json!({"thread_id":id}))
            }
            Self::Send => {
                let args: Send = parse(arguments)?;
                let request = args.request_id.as_deref().map(|id| format!("send:{id}"));
                let state = app.state::<AppState>();
                let target_busy_before = state.chat_runtime().has_active_reply(&args.thread_id)
                    || state.chat_runtime().has_active_generation(&args.thread_id);
                let mode = args.mode;
                let target_id = args.thread_id.clone();
                let entry = caller
                    .enqueue(
                        app,
                        &queue,
                        &args.thread_id,
                        &args.text,
                        request.as_deref(),
                        mode,
                        None,
                        false,
                        args.inputs,
                    )
                    .await?;
                let is_delegation = entry.is_delegation();
                let message_id = entry.id.clone();
                let delivery = if mode == threads::SendMode::Restart && target_busy_before {
                    "restarted"
                } else if mode != threads::SendMode::Queue && entry.status == QueueStatus::Completed
                {
                    "steered"
                } else if !target_busy_before && entry.status != QueueStatus::Failed {
                    "started"
                } else {
                    "queued"
                };
                let mut out = receipt_with_app(app, entry)?;
                out["message_id"] = json!(message_id);
                out["delivery"] = json!(delivery);
                let active_run = state.chat_protocol().single_running_id(&target_id);
                if delivery == "steered" {
                    let steer_tool = format!("steer_{message_id}");
                    let read = active_run.as_deref().is_some_and(|run| {
                        state
                            .chat_protocol()
                            .run_has_tool(&target_id, run, &steer_tool)
                    });
                    out["read"] = json!(read);
                }
                if is_delegation {
                    out["task_id"] = json!(message_id);
                }
                out["run_id"] = json!(active_run);
                Ok(out)
            }
            Self::Interrupt => {
                let args: Interrupt = parse(arguments)?;
                caller.write_target(app, &queue, &args.thread_id, false)?;
                let state = app.state::<AppState>();
                let runtime = state.chat_runtime();
                if let Some(run_id) = args.run_id {
                    let interrupted = runtime.cancel_run(&args.thread_id, &run_id);
                    return Ok(
                        json!({"thread_id":args.thread_id,"run_id":run_id,"interrupted":interrupted}),
                    );
                }
                if !runtime.has_active_generation(&args.thread_id)
                    && !runtime.has_active_reply(&args.thread_id)
                {
                    return Ok(json!({"thread_id":args.thread_id,"interrupted":false}));
                }
                let outcome =
                    super::commands::interaction::cancel_stream(app, &args.thread_id).await?;
                Ok(json!({"thread_id":args.thread_id,"interrupted":true,"warning":outcome.warning}))
            }
            Self::Delegate => {
                let args: Delegate = parse(arguments)?;
                args.inputs.validate()?;
                let request = args
                    .request_id
                    .as_deref()
                    .map(|id| format!("delegate:{id}"));
                OrchestrationQueue::validate_submission(&args.task, request.as_deref())?;
                let options = args.options_digest();
                let _creation = CREATE_CHILD.lock().await;
                if let Some(existing) = existing_delegation(app, &queue, caller, &args)? {
                    return receipt_with_app(app, existing);
                }
                let task = ChildTask {
                    text: args.task,
                    request_id: request,
                    options,
                    wake_grant: match caller {
                        Caller::Chat { grant, .. } if args.wake_on_completion.unwrap_or(true) => {
                            grant.map(str::to_owned)
                        }
                        _ => None,
                    },
                    inputs: args.inputs,
                    dispatch,
                };
                let (id, message) = launch(
                    app,
                    &queue,
                    caller,
                    args.title.as_deref().unwrap_or("Delegated task"),
                    args.route,
                    confirmed_route.as_deref(),
                    confirmed_workspace,
                    Some(task),
                )
                .await?;
                queue.start_worker(app, &id);
                receipt_with_app(
                    app,
                    message.ok_or("The delegated message was not published")?,
                )
            }
            Self::TaskStatus | Self::TaskCancel => {
                let args: Task = parse(arguments)?;
                if matches!(self, Self::TaskCancel) {
                    return cancel_task(app, &queue, TaskCancellation::Tool(caller), &args.task_id)
                        .await;
                }
                let mut entry = queue.get(owner, &args.task_id)?;
                if caller
                    .write_target(app, &queue, &entry.thread_id, false)
                    .is_err()
                {
                    entry.response = None;
                    entry.output = None;
                } else {
                    entry = queue.acknowledge(owner, &entry.id)?;
                }
                receipt_with_app(app, entry)
            }
            Self::Queue => queue_action(app, &queue, caller, parse(arguments)?).await,
            Self::Schedule => {
                let source = source.ok_or("Scheduled tasks require a conversation-bound caller")?;
                if !read_only {
                    let fencing =
                        crate::peer_handoff::resolve_fencing_origin_in_app(app, &source.id)?;
                    crate::peer_handoff::assert_not_fenced(
                        fencing.as_ref(),
                        "modify host scheduled tasks",
                    )?;
                }
                let restricted = is_read_only(&source)
                    || crate::peer_handoff::thread_moved_to_in_app(app, &source.id).is_some();
                crate::scheduled_tasks::tools::call_mcp(app, &source.id, restricted, arguments)
            }
        }
    }
}

#[derive(Deserialize)]
struct Page {
    limit: Option<usize>,
    #[serde(default)]
    offset: usize,
}

impl Page {
    fn limit(&self) -> Result<usize, String> {
        bounded_limit(self.limit)
    }
}

#[derive(Deserialize)]
struct ThreadList {
    #[serde(flatten)]
    page: Page,
    #[serde(default)]
    view: ThreadListView,
    project_id: Option<String>,
    all_projects: Option<bool>,
    include_subagents: Option<bool>,
}

#[derive(Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum ThreadListView {
    #[default]
    Threads,
    Projects,
    Agents,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Read {
    thread_id: Option<String>,
    limit: Option<usize>,
    before_id: Option<String>,
    after_id: Option<String>,
    item_id: Option<String>,
    text_offset: Option<usize>,
    tool_offset: Option<usize>,
    #[serde(default)]
    view: threads::ReadView,
}

#[derive(Deserialize)]
struct Launch {
    title: String,
    #[serde(flatten)]
    route: LaunchRoute,
}

#[derive(Deserialize, serde::Serialize)]
pub(super) struct LaunchRoute {
    pub(super) project_id: Option<String>,
    pub(super) agent: Option<String>,
    pub(super) provider_id: Option<String>,
    pub(super) model: Option<String>,
    pub(super) reasoning: Option<String>,
    workspace_strategy: Option<workspace::Strategy>,
}

#[derive(Deserialize)]
struct Interrupt {
    thread_id: String,
    run_id: Option<String>,
}

#[derive(Deserialize)]
struct Send {
    thread_id: String,
    text: String,
    request_id: Option<String>,
    #[serde(default)]
    mode: threads::SendMode,
    #[serde(flatten)]
    inputs: DeliveryInputs,
}

#[derive(Deserialize)]
struct Delegate {
    task: String,
    #[serde(flatten)]
    inputs: DeliveryInputs,
    title: Option<String>,
    request_id: Option<String>,
    wake_on_completion: Option<bool>,
    #[serde(flatten)]
    route: LaunchRoute,
}

impl Delegate {
    fn options_digest(&self) -> String {
        format!(
            "{:x}",
            Sha256::digest(
                json!([
                    self.route,
                    self.title,
                    self.wake_on_completion.unwrap_or(true)
                ])
                .to_string()
            )
        )
    }
}

fn existing_delegation(
    app: &AppHandle,
    queue: &OrchestrationQueue,
    caller: Caller<'_>,
    args: &Delegate,
) -> Result<Option<QueuedMessage>, String> {
    let Some(entry) = args
        .request_id
        .as_deref()
        .and_then(|id| queue.lookup_request(caller.owner(), &format!("delegate:{id}")))
    else {
        return Ok(None);
    };
    let target = caller.write_target(app, queue, &entry.thread_id, false)?;
    let agent = target
        .agent_runtime
        .external_agent_id
        .as_deref()
        .unwrap_or("kivio");
    if !entry.matches_original_text(&args.task)
        || !entry.matches_inputs(&args.inputs)
        || entry
            .delegation_options()
            .is_some_and(|previous| previous != args.options_digest())
        || args
            .route
            .agent
            .as_deref()
            .is_some_and(|requested| requested.trim() != agent)
    {
        return Err("request_id was already used with different delegation arguments".into());
    }
    Ok(Some(entry))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Task {
    task_id: String,
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
enum QueueAction {
    List {
        thread_id: String,
        limit: Option<usize>,
        #[serde(default)]
        offset: usize,
    },
    Read {
        id: String,
    },
    Edit {
        id: String,
        text: String,
    },
    Cancel {
        id: String,
    },
    PromoteToSteer {
        id: String,
    },
    Reorder {
        id: String,
        before_id: Option<String>,
    },
}

fn parse<T: DeserializeOwned>(value: Value) -> Result<T, String> {
    serde_json::from_value(value).map_err(|error| format!("Invalid arguments: {error}"))
}

fn bounded_limit(limit: Option<usize>) -> Result<usize, String> {
    let limit = limit.unwrap_or(8);
    if !(1..=20).contains(&limit) {
        return Err("limit must be between 1 and 20".into());
    }
    Ok(limit)
}

fn thread_info(app: &AppHandle, thread: &Conversation) -> Value {
    let state = app.state::<AppState>();
    let queue = app.state::<OrchestrationQueue>();
    let running = state.chat_runtime().has_active_reply(&thread.id);
    let run_id = state.chat_protocol().single_running_id(&thread.id);
    let pending_question_ids: Vec<String> = run_id
        .as_deref()
        .map(|run| {
            state
                .chat_interactions()
                .questions_for_run(run)
                .into_iter()
                .filter_map(|q| q["id"].as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default();
    let waiting_for_input =
        !pending_question_ids.is_empty() || state.chat_protocol().has_pending_input(&thread.id);
    let parent_thread_id = queue.owner(&thread.id).or_else(|| {
        thread
            .forked_from
            .as_ref()
            .map(|f| f.conversation_id.clone())
    });
    let relationship_to_parent = if thread.forked_from.is_some() {
        Some("fork")
    } else if queue.owner(&thread.id).is_some() {
        Some("subagent")
    } else {
        None
    };
    json!({
        "id": thread.id,
        "title": thread.title,
        "project_id": thread.project_id,
        "parent_thread_id": parent_thread_id,
        "relationship_to_parent": relationship_to_parent,
        "read_only": is_read_only(thread),
        "running": running,
        "waiting_for_input": waiting_for_input,
        "pending_question_ids": pending_question_ids,
        "triage": queue.triage_status(thread, running),
        "runtime": thread.agent_runtime.external_agent_id.as_deref().unwrap_or("kivio"),
        "run_id": run_id,
    })
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct DelegatedTaskView {
    status: QueueStatus,
    waiting_for_input: bool,
    error: Option<String>,
}

#[tauri::command]
pub(crate) fn chat_get_delegated_task(
    app: AppHandle,
    conversation_id: String,
    task_id: String,
    thread_id: String,
) -> Result<DelegatedTaskView, String> {
    let queue = app.state::<OrchestrationQueue>();
    let entry = queue.get(&conversation_id, &task_id)?;
    if !entry.is_delegation() || entry.thread_id != thread_id {
        return Err("Delegated task is not in this conversation".into());
    }
    Ok(DelegatedTaskView {
        status: entry.status,
        waiting_for_input: app
            .state::<AppState>()
            .chat_protocol()
            .has_pending_input(&thread_id),
        error: entry.error,
    })
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct DelegationProjection {
    children: Vec<DelegationChildView>,
    parent: Option<DelegationParentView>,
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct DelegationChildView {
    task_id: String,
    current_task_id: String,
    thread_id: String,
    parent_message_id: Option<String>,
    title: String,
    runtime: Option<String>,
    model: Option<String>,
    #[serde(flatten)]
    turn: DelegationTurn,
    #[serde(skip_serializing_if = "Option::is_none")]
    original_turn: Option<DelegationTurn>,
    waiting_for_input: bool,
    activity: Option<String>,
    created_at: i64,
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct DelegationParentView {
    thread_id: String,
    title: String,
    agent_id: Option<String>,
    agent_name: Option<String>,
}

fn runtime_agent_id(runtime: &AgentRuntimeConfig) -> Option<&str> {
    if runtime.is_external() {
        runtime.external_agent_id.as_deref()
    } else {
        Some("kivio")
    }
}

#[tauri::command]
pub(crate) fn chat_get_pending_delegation_parents(
    queue: tauri::State<'_, OrchestrationQueue>,
) -> std::collections::BTreeSet<String> {
    queue.pending_delegation_parents()
}

#[tauri::command]
pub(crate) fn chat_get_delegation_projection(
    app: AppHandle,
    conversation_id: String,
) -> Result<DelegationProjection, String> {
    let queue = app.state::<OrchestrationQueue>();
    let (parent, children) = queue.delegation_projection(&conversation_id);
    if parent.is_none() && children.is_empty() {
        return Ok(DelegationProjection {
            children: Vec::new(),
            parent: None,
        });
    }
    let index = super::storage::load_index_or_scan(&app)?;
    let lookup = |id: &str| index.conversations.iter().find(|row| row.id == id);
    let state = app.state::<AppState>();
    let children = children
        .into_iter()
        .map(|child| {
            let header = lookup(&child.thread_id);
            let (waiting_for_input, activity) = if child.turn.status == QueueStatus::Running {
                state
                    .chat_protocol()
                    .single_running(&child.thread_id, |run| {
                        let activity = run.status_note.clone().or_else(|| {
                            run.tools
                                .iter()
                                .rev()
                                .find(|tool| !tool.sensitive && tool.status == "running")
                                .map(|tool| tool.name.clone())
                        });
                        (!run.pending_interactions.is_empty(), activity)
                    })
                    .unwrap_or_default()
            } else {
                (false, None)
            };
            DelegationChildView {
                task_id: child.task_id,
                current_task_id: child.current_task_id,
                thread_id: child.thread_id,
                parent_message_id: child.parent_message_id,
                title: header.map(|row| row.title.clone()).unwrap_or(child.title),
                runtime: header
                    .and_then(|row| runtime_agent_id(&row.agent_runtime).map(str::to_owned)),
                model: header.and_then(|row| {
                    if row.agent_runtime.is_external() {
                        row.agent_runtime.external_model.clone()
                    } else {
                        Some(row.model.clone())
                    }
                }),
                turn: child.turn,
                original_turn: child.original_turn,
                waiting_for_input,
                activity,
                created_at: child.created_at,
            }
        })
        .collect();
    let parent = parent.map(|origin| {
        let header = lookup(&origin.thread_id);
        let title = header
            .map(|row| row.title.clone())
            .unwrap_or_else(|| origin.thread_id.clone());
        let agent_id = origin.agent_id.or_else(|| {
            header.and_then(|row| runtime_agent_id(&row.agent_runtime).map(str::to_owned))
        });
        let agent_name = agent_id.as_deref().map(|id| {
            registry::get_agent_def(id)
                .map_or(if id == "kivio" { "Kivio" } else { id }, |agent| agent.name)
                .to_owned()
        });
        DelegationParentView {
            thread_id: origin.thread_id,
            title,
            agent_id,
            agent_name,
        }
    });
    Ok(DelegationProjection { children, parent })
}

#[tauri::command]
pub(crate) async fn chat_cancel_delegated_task(
    app: AppHandle,
    conversation_id: String,
    task_id: String,
) -> Result<(), String> {
    let queue = app
        .try_state::<OrchestrationQueue>()
        .ok_or("Orchestration is unavailable")?;
    cancel_task(
        &app,
        &queue,
        TaskCancellation::Desktop(&conversation_id),
        &task_id,
    )
    .await
    .map(|_| ())
}

enum TaskCancellation<'a> {
    Desktop(&'a str),
    Tool(Caller<'a>),
}

async fn cancel_task(
    app: &AppHandle,
    queue: &OrchestrationQueue,
    authority: TaskCancellation<'_>,
    task_id: &str,
) -> Result<Value, String> {
    let _creation = CREATE_CHILD.lock().await;
    let _steering = queue.steering_effects.write().await;
    let (owner, tool_caller) = match &authority {
        TaskCancellation::Desktop(owner) => (*owner, None),
        TaskCancellation::Tool(caller) => (caller.owner(), Some(caller)),
    };
    if let Some(Caller::Chat { source, grant }) = tool_caller {
        let grant = *grant;
        workspace_source(app, source, grant, true)?;
    }
    let entry = queue.get(owner, task_id)?;
    if let Some(caller) = tool_caller {
        caller.write_target(app, queue, &entry.thread_id, false)?;
    } else if !entry.is_delegation()
        && queue
            .delegation_owners()
            .get(&entry.thread_id)
            .map(String::as_str)
            != Some(owner)
    {
        return Err("The task is not a delegation".into());
    }
    if !entry.status.is_pending() {
        return receipt_with_app(app, entry);
    }
    let links = if entry.is_delegation() {
        queue.subtree(&entry.thread_id)?
    } else {
        Vec::new()
    };
    if tool_caller.is_some() {
        for (parent, child) in &links {
            verify_target(app, queue, parent, child)?;
        }
    }
    let (result, reservations) = queue.cancel_task(owner, task_id, &links)?;
    let state = app.state::<AppState>();
    for (thread, reservation) in reservations {
        state
            .chat_runtime()
            .cancel_reserved_turn(&thread, Some(&reservation));
    }
    let cancelled_delegation = result.status == QueueStatus::Cancelled && result.is_delegation();
    let mut result = receipt_with_app(app, result)?;
    if cancelled_delegation {
        let mut threads = vec![entry.thread_id];
        threads.extend(links.into_iter().map(|(_, child)| child));
        match crate::app_mcp::remove_thread_watches(app, &threads).await {
            Ok(count) => result["stopped_watches"] = json!(count),
            Err(error) => result["watch_cleanup_warning"] = json!(error),
        }
    }
    Ok(result)
}

pub(crate) async fn prepare_deletion_scope(
    app: &AppHandle,
    roots: &[String],
) -> Result<Vec<String>, String> {
    let Some(queue) = app.try_state::<OrchestrationQueue>() else {
        return Ok(Vec::new());
    };
    let _creation = CREATE_CHILD.lock().await;
    let _steering = queue.steering_effects.write().await;
    let descendants = queue.delegated_descendants(roots);
    let all: HashSet<String> = roots.iter().chain(descendants.iter()).cloned().collect();
    let reservations = queue.cancel_conversations_for_deletion(&all)?;
    let state = app.state::<AppState>();
    for (thread, reservation) in reservations {
        state
            .chat_runtime()
            .cancel_reserved_turn(&thread, Some(&reservation));
    }
    Ok(descendants)
}

pub(crate) fn forget_deleted_conversations(app: &AppHandle, deleted_ids: &HashSet<String>) {
    if deleted_ids.is_empty() {
        return;
    }
    if let Some(queue) = app.try_state::<OrchestrationQueue>() {
        if let Err(error) = queue.forget_conversations(deleted_ids) {
            eprintln!("Failed to forget deleted conversations from orchestration queue: {error}");
        }
    }
}

const RUNNING_TASK_NEXT: &str = "Completion wakes this thread. Do not wait on it or poll it. Continue other work, and end your turn when none is left.";

fn pending_question_ids_for_thread(app: &AppHandle, thread_id: &str) -> Vec<String> {
    let state = app.state::<AppState>();
    state
        .chat_protocol()
        .single_running_id(thread_id)
        .map(|run| {
            state
                .chat_interactions()
                .questions_for_run(&run)
                .into_iter()
                .filter_map(|q| q["id"].as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

fn ensure_not_blocked_on_question(app: &AppHandle, thread_id: &str) -> Result<(), String> {
    let question_ids = pending_question_ids_for_thread(app, thread_id);
    if question_ids.is_empty() {
        return Ok(());
    }
    Err(format!(
        "Thread {thread_id} is waiting for an answer to pending question(s): {}. Read it with kivio_pending_request (action=\"read\", thread_id=\"{thread_id}\", id=\"{}\") and answer it with kivio_pending_request (action=\"respond\"), or use mode=\"queue\" / mode=\"restart\" to avoid answering in the active turn.",
        question_ids.join(", "),
        question_ids[0],
    ))
}

fn format_cross_thread_prompt<'a>(
    sender_id: &str,
    sender_title: &str,
    target_id: &str,
    text: &'a str,
) -> std::borrow::Cow<'a, str> {
    if sender_id == target_id || text.trim_start().starts_with('/') {
        return std::borrow::Cow::Borrowed(text);
    }
    let cleaned: String = sender_title
        .chars()
        .map(|ch| match ch {
            '"' => '\'',
            ch if ch.is_control() => ' ',
            ch => ch,
        })
        .take(120)
        .collect();
    let safe_title = cleaned.trim();
    let safe_title = if safe_title.is_empty() {
        "Untitled"
    } else {
        safe_title
    };
    std::borrow::Cow::Owned(format!(
        "[Kivio: the agent in thread \"{sender_id}\" (\"{safe_title}\") sent this message, not the user.]\n\n{text}"
    ))
}

fn receipt_for_questions(
    entry: QueuedMessage,
    question_ids: Vec<String>,
    blocked_on_input: bool,
) -> Result<Value, String> {
    let work_state = match entry.status {
        QueueStatus::WaitingForChildren => "waiting_for_children",
        status if status.is_pending() => "working",
        _ => "result_available",
    };
    let show_next = entry.is_delegation()
        && entry.status.is_pending()
        && entry.wakes_parent()
        && !blocked_on_input;
    let mut payload = json!({"id":entry.id,"thread_id":entry.thread_id,"status":entry.status,"work_state":work_state,"response":entry.response,"response_truncated":entry.response_truncated,"output_submitted":entry.output.is_some(),"output":entry.output.map(|o|o.value),"error":entry.error});
    if !question_ids.is_empty() {
        payload["has_pending_question"] = json!(true);
        payload["pending_question_ids"] = json!(question_ids);
    }
    if show_next {
        payload["next"] = json!(RUNNING_TASK_NEXT);
    }
    Ok(payload)
}

#[cfg(test)]
fn receipt(entry: QueuedMessage) -> Result<Value, String> {
    receipt_for_questions(entry, Vec::new(), false)
}

fn receipt_with_app(app: &AppHandle, entry: QueuedMessage) -> Result<Value, String> {
    let question_ids = if entry.status.is_pending() {
        pending_question_ids_for_thread(app, &entry.thread_id)
    } else {
        Vec::new()
    };
    let blocked_on_input = entry.status.is_pending()
        && (!question_ids.is_empty()
            || app
                .state::<AppState>()
                .chat_protocol()
                .has_pending_input(&entry.thread_id));
    receipt_for_questions(entry, question_ids, blocked_on_input)
}

async fn queue_action(
    app: &AppHandle,
    queue: &OrchestrationQueue,
    caller: Caller<'_>,
    action: QueueAction,
) -> Result<Value, String> {
    let source = caller.owner();
    let id = match &action {
        QueueAction::List {
            thread_id,
            limit,
            offset,
        } => {
            caller.read_target(app, queue, thread_id)?;
            let limit = bounded_limit(*limit)?;
            let items: Vec<_> = queue
                .list_submitted(source, thread_id)
                .into_iter()
                .filter(|item| item.status == QueueStatus::Queued)
                .collect();
            let total = items.len();
            let messages: Vec<_> = items.into_iter().skip(*offset).take(limit).map(|item| {
                json!({"id": item.id, "status":item.status, "preview":item.text.chars().take(200).collect::<String>()})
            }).collect();
            let next = offset.saturating_add(messages.len());
            return Ok(json!({"messages":messages,"next_offset":(next < total).then_some(next)}));
        }
        QueueAction::Read { id }
        | QueueAction::Edit { id, .. }
        | QueueAction::Cancel { id }
        | QueueAction::PromoteToSteer { id }
        | QueueAction::Reorder { id, .. } => id,
    };
    let entry = queue.get(source, id)?;
    match &action {
        QueueAction::Read { .. } => {
            caller.read_target(app, queue, &entry.thread_id)?;
        }
        QueueAction::PromoteToSteer { .. } => {
            caller.write_target(app, queue, &entry.thread_id, true)?;
            ensure_not_blocked_on_question(app, &entry.thread_id)?;
        }
        _ => {
            caller.write_target(app, queue, &entry.thread_id, false)?;
        }
    }
    match action {
        QueueAction::List { .. } => unreachable!(),
        QueueAction::Read { .. } => Ok(
            json!({"id":entry.id,"thread_id":entry.thread_id,"text":entry.text,"status":entry.status}),
        ),
        QueueAction::Edit { id, text } => receipt_with_app(app, queue.edit(source, &id, &text)?),
        QueueAction::Cancel { id } => {
            let cancelled = queue.cancel(source, &id)?;
            queue.wake_parents(app);
            receipt_with_app(app, cancelled)
        }
        QueueAction::PromoteToSteer { id } => {
            let entry = queue.reserve_steer(source, &id)?;
            receipt_with_app(
                app,
                threads::send_now(app, entry, threads::SendMode::Steer, true, None).await?,
            )
        }
        QueueAction::Reorder { id, before_id } => {
            receipt_with_app(app, queue.reorder(source, &id, before_id.as_deref())?)
        }
    }
}

pub(crate) fn is_read_only(thread: &Conversation) -> bool {
    thread.agent_plan_state.mode == AgentPlanMode::Plan
        || thread.agent_runtime.is_chat()
        || matches!(
            thread.agent_runtime.external_sandbox.as_deref(),
            Some("plan" | "read-only" | "readonly" | "read_only")
        )
}

fn scope_key(app: &AppHandle, thread: &Conversation) -> Result<String, String> {
    let project = resolve_conversation_project(app, thread)?.map(|project| project.id);
    let cwd = (thread.agent_runtime.is_external() || thread.external_cwd.is_some())
        .then(|| {
            let path = crate::external_agents::workspace::resolve_loaded_cwd(app, thread)?;
            Ok::<_, String>(
                path.canonicalize()
                    .unwrap_or(path)
                    .to_string_lossy()
                    .into_owned(),
            )
        })
        .transpose()?;
    let mut scope = json!({
        "project":project,"set":thread.set_id,"worktree":thread.worktree,"cwd":cwd,
        "runtime":thread.agent_runtime.kind,"agent":thread.agent_runtime.external_agent_id,
        "sandbox":thread.agent_runtime.external_sandbox,"preset":thread.agent_runtime.external_agent_preset,
    });
    if !thread.agent_runtime.is_external() {
        scope["approval_policy"] = json!(builtin_approval_policy(app));
    }
    Ok(format!("{:x}", Sha256::digest(scope.to_string())))
}

pub(crate) fn credential_grant(app: &AppHandle, id: &str) -> Option<String> {
    let thread = load_conversation(app, id).ok()?;
    if thread.archived || super::voice_orchestrator::is_brain_conversation(&thread) {
        return None;
    }
    credential_stamp(app, &thread).ok()
}

pub(crate) fn credential_stamp(app: &AppHandle, thread: &Conversation) -> Result<String, String> {
    let scope = json!([
        target_scope_stamp(app, thread)?,
        thread.folder,
        is_read_only(thread)
    ]);
    Ok(format!("{:x}", Sha256::digest(scope.to_string())))
}

pub(crate) fn workspace_source(
    app: &AppHandle,
    source: &str,
    grant: Option<&str>,
    write: bool,
) -> Result<Conversation, String> {
    let thread = load_conversation(app, source)?;
    if thread.archived || super::voice_orchestrator::is_brain_conversation(&thread) {
        return Err("The conversation cannot access workspace tools".into());
    }
    if write {
        check_grant(app, &thread, grant)?;
    } else {
        if Some(credential_stamp(app, &thread)?.as_str()) != grant {
            return Err("The thread's workspace changed. Reopen the CLI session".into());
        }
        let queue = app
            .try_state::<OrchestrationQueue>()
            .ok_or("Orchestration is unavailable")?;
        check_ancestor_grants(app, &queue, &thread)?;
    }
    Ok(thread)
}

fn check_grant(app: &AppHandle, thread: &Conversation, grant: Option<&str>) -> Result<(), String> {
    if let Some(moved) = crate::peer_handoff::thread_moved_to_in_app(app, &thread.id) {
        return Err(format!(
            "The current thread moved to {} ({}) and is read-only",
            moved.moved_to_label, moved.moved_to_thread_id
        ));
    }
    if is_read_only(thread) || thread.archived || grant.is_none() {
        return Err("The current thread is read-only".into());
    }
    if Some(credential_stamp(app, thread)?.as_str()) != grant {
        return Err(
            "The thread's orchestration scope changed (workspace, runtime, or permission mode). Reopen the CLI session"
                .into(),
        );
    }
    let queue = app
        .try_state::<OrchestrationQueue>()
        .ok_or("Orchestration is unavailable")?;
    check_ancestor_grants(app, &queue, thread)
}

fn registration_scope(app: &AppHandle, thread: &Conversation) -> Result<String, String> {
    Ok(format!("v2:{}", credential_stamp(app, thread)?))
}

fn matches_registration(
    app: &AppHandle,
    thread: &Conversation,
    stamp: &str,
) -> Result<bool, String> {
    if let Some(bound) = stamp.strip_prefix("v2:") {
        return Ok(bound == credential_stamp(app, thread)?);
    }
    Ok(stamp == scope_key(app, thread)?)
}

fn check_ancestor_grants(
    app: &AppHandle,
    queue: &OrchestrationQueue,
    caller: &Conversation,
) -> Result<(), String> {
    let mut child = std::borrow::Cow::Borrowed(caller);
    for (owner, scope, target_scope) in queue.ancestor_grants(&caller.id)? {
        let parent = load_conversation(app, &owner)?;
        let disabled = [&parent, child.as_ref()].iter().any(|thread| {
            thread
                .agent_runtime
                .external_agent_id
                .as_deref()
                .is_some_and(crate::external_agents::overrides::is_disabled)
        });
        if disabled
            || is_read_only(&parent)
            || is_read_only(&child)
            || !matches_registration(app, &parent, &scope)?
        {
            return Err("An ancestor's orchestration scope changed".into());
        }
        verify_workspace(app, &parent, &child, target_scope.as_deref())?;
        child = std::borrow::Cow::Owned(parent);
    }
    Ok(())
}

fn check_scope(
    app: &AppHandle,
    queue: &OrchestrationQueue,
    caller: &Conversation,
    thread: &str,
) -> Result<(), String> {
    if queue.owner(thread).as_deref() != Some(caller.id.as_str()) {
        return Err("Thread is outside the current orchestration scope".into());
    }
    if !matches_registration(app, caller, &queue.scope(thread).unwrap_or_default())? {
        return Err("The thread's orchestration scope changed".into());
    }
    Ok(())
}

fn effective_bot_scope(
    app: &AppHandle,
    queue: &OrchestrationQueue,
    thread: &Conversation,
) -> Result<Option<String>, String> {
    if let Some(bot_id) = &thread.bot_id {
        return Ok(Some(bot_id.clone()));
    }
    for (owner, _, _) in queue.ancestor_grants(&thread.id)? {
        if let Ok(ancestor) = load_conversation(app, &owner) {
            if let Some(bot_id) = ancestor.bot_id {
                return Ok(Some(bot_id));
            }
        }
    }
    Ok(None)
}

fn same_runtime_authority(actor: &AgentRuntimeConfig, target: &AgentRuntimeConfig) -> bool {
    if !actor.is_external() && !target.is_external() {
        return true;
    }
    actor.is_external()
        && target.is_external()
        && actor.external_agent_id == target.external_agent_id
        && actor.external_sandbox == target.external_sandbox
        && actor.external_agent_preset == target.external_agent_preset
}

fn runtime_permits_target(
    actor: &AgentRuntimeConfig,
    target: &AgentRuntimeConfig,
    policy: &str,
) -> Result<bool, String> {
    if same_runtime_authority(actor, target) {
        return Ok(true);
    }
    Ok(runtime_authority(actor, policy)?.permits(runtime_authority(target, policy)?))
}

fn assert_target_within_limits(
    app: &AppHandle,
    queue: &OrchestrationQueue,
    caller: &Conversation,
    target: &Conversation,
    require_writable_target: bool,
) -> Result<(), String> {
    if caller.archived || is_read_only(caller) {
        return Err("The current thread is read-only".into());
    }
    if target.archived {
        return Err("The destination thread is archived".into());
    }
    if super::voice_orchestrator::is_brain_conversation(caller)
        || super::voice_orchestrator::is_brain_conversation(target)
    {
        return Err("The voice orchestrator conversation cannot be targeted from chat".into());
    }
    if effective_bot_scope(app, queue, caller)? != effective_bot_scope(app, queue, target)? {
        return Err("Cross-bot conversations must communicate via bot_send".into());
    }
    if require_writable_target && is_read_only(target) {
        return Err("The destination thread is read-only".into());
    }
    let policy = builtin_approval_policy(app);
    if !runtime_permits_target(&caller.agent_runtime, &target.agent_runtime, &policy)? {
        return Err("Target thread exceeds the caller's runtime permission mode".into());
    }
    let ancestors = granting_callers(app, queue, caller)?;
    for ancestor_rt in &ancestors {
        if !runtime_permits_target(ancestor_rt, &target.agent_runtime, &policy)? {
            return Err("Target thread exceeds an ancestor's runtime permission mode".into());
        }
    }
    let unrestricted = runtime_authority(&caller.agent_runtime, &policy)?
        == Authority::Unrestricted
        && ancestors.iter().all(|rt| {
            runtime_authority(rt, &policy)
                .map(|auth| auth == Authority::Unrestricted)
                .unwrap_or(false)
        });
    if !unrestricted {
        let caller_project = resolve_conversation_project(app, caller)?.map(|p| p.id);
        let target_project = resolve_conversation_project(app, target)?.map(|p| p.id);
        if caller_project != target_project {
            return Err(
                "Target thread is in a different project outside the caller's workspace permission"
                    .into(),
            );
        }
        if caller_project.is_none() {
            if caller.set_id != target.set_id {
                return Err("Target thread is outside the caller's conversation set".into());
            }
            if caller.agent_runtime.is_external()
                || target.agent_runtime.is_external()
                || caller.external_cwd.is_some()
                || target.external_cwd.is_some()
            {
                let caller_cwd =
                    crate::external_agents::workspace::resolve_loaded_cwd(app, caller)?;
                let target_cwd =
                    crate::external_agents::workspace::resolve_loaded_cwd(app, target)?;
                if !crate::external_agents::import::paths_match(
                    &caller_cwd.to_string_lossy(),
                    &target_cwd.to_string_lossy(),
                ) {
                    return Err(
                        "Target thread is in a different working directory outside the caller's sandbox"
                            .into(),
                    );
                }
            } else if caller.folder != target.folder {
                return Err("Target thread is in a different folder".into());
            }
        }
        for dir in &target.additional_directories {
            if !caller.additional_directories.iter().any(|allowed| {
                crate::external_agents::import::paths_match(&allowed.path, &dir.path)
            }) {
                return Err(
                    "Target thread grants additional directories outside the caller's sandbox"
                        .into(),
                );
            }
        }
    }
    Ok(())
}

pub(crate) fn discoverable_thread_ids(
    app: &AppHandle,
    queue: &OrchestrationQueue,
    source: &Conversation,
    project_id: Option<&str>,
    all_projects: bool,
    include_subagents: bool,
) -> Result<Vec<String>, String> {
    let source_bot = effective_bot_scope(app, queue, source)?;
    let source_project = resolve_conversation_project(app, source)?.map(|p| p.id);
    let mut index_rows = super::storage::load_index_or_scan(app)?.conversations;
    index_rows.sort_by(|a, b| {
        b.updated_at
            .cmp(&a.updated_at)
            .then_with(|| a.id.cmp(&b.id))
    });
    let by_id: std::collections::HashMap<String, super::types::ConversationListItem> = index_rows
        .iter()
        .cloned()
        .map(|row| (row.id.clone(), row))
        .collect();
    let bot_of_item = |id: &str, direct_bot: Option<&String>| -> Option<String> {
        if let Some(b) = direct_bot {
            return Some(b.clone());
        }
        queue.ancestor_grants(id).ok().and_then(|ancestors| {
            ancestors
                .into_iter()
                .find_map(|(owner, _, _)| by_id.get(&owner).and_then(|row| row.bot_id.clone()))
        })
    };

    let mut ordered = Vec::new();
    let mut seen = HashSet::new();
    let mut push_lineage = |id: String| {
        if !seen.contains(&id) {
            if !include_subagents && id != source.id && queue.owner(&id).is_some() {
                return;
            }
            if let Some(req_proj) = project_id {
                if let Some(row) = by_id.get(&id) {
                    if row.project_id.as_deref() != Some(req_proj) {
                        return;
                    }
                }
            }
            seen.insert(id.clone());
            ordered.push(id);
        }
    };

    push_lineage(source.id.clone());
    for child in queue.children(&source.id).into_iter().rev() {
        push_lineage(child);
    }
    if let Some(parent_id) = queue.owner(&source.id) {
        push_lineage(parent_id.clone());
        for sibling in queue.children(&parent_id).into_iter().rev() {
            push_lineage(sibling);
        }
    }

    for row in index_rows {
        if seen.contains(&row.id) || row.archived {
            continue;
        }
        if row.assistant_id.as_deref() == Some("asst_voice_orchestrator") {
            continue;
        }
        if !include_subagents && queue.owner(&row.id).is_some() {
            continue;
        }
        if bot_of_item(&row.id, row.bot_id.as_ref()) != source_bot {
            continue;
        }
        if let Some(req_proj) = project_id {
            if row.project_id.as_deref() != Some(req_proj) {
                continue;
            }
        } else if !all_projects {
            let same_group = match &source_project {
                Some(proj) => row.project_id.as_deref() == Some(proj.as_str()),
                None => {
                    row.project_id.is_none()
                        && row.folder == source.folder
                        && row.set_id == source.set_id
                }
            };
            if !same_group {
                continue;
            }
        }
        seen.insert(row.id.clone());
        ordered.push(row.id);
    }
    Ok(ordered)
}

pub(crate) fn accessible_thread(
    app: &AppHandle,
    queue: &OrchestrationQueue,
    source: &Conversation,
    thread: &str,
) -> Result<Conversation, String> {
    if thread == source.id {
        return Ok(source.clone());
    }
    if queue.owner(thread).as_deref() == Some(source.id.as_str()) {
        return verify_target(app, queue, &source.id, thread);
    }
    let target = load_conversation(app, thread)?;
    if super::voice_orchestrator::is_brain_conversation(&target) {
        return Err("The voice orchestrator conversation is not accessible from chat".into());
    }
    if effective_bot_scope(app, queue, source)? != effective_bot_scope(app, queue, &target)? {
        return Err("Thread belongs to another bot scope".into());
    }
    Ok(target)
}

pub(super) fn verify_write_target(
    app: &AppHandle,
    queue: &OrchestrationQueue,
    source: &str,
    thread: &str,
    require_writable_target: bool,
) -> Result<Conversation, String> {
    if queue.owner(thread).as_deref() == Some(source) {
        let target = verify_target(app, queue, source, thread)?;
        if require_writable_target
            && (is_read_only(&target)
                || crate::peer_handoff::thread_moved_to_in_app(app, thread).is_some())
        {
            return Err("The destination thread is read-only".into());
        }
        return Ok(target);
    }
    let caller = load_conversation(app, source)?;
    check_ancestor_grants(app, queue, &caller)?;
    if thread == source {
        if caller.archived
            || is_read_only(&caller)
            || crate::peer_handoff::thread_moved_to_in_app(app, source).is_some()
        {
            return Err("The current thread is read-only".into());
        }
        return Ok(caller);
    }
    let target = load_conversation(app, thread)?;
    if require_writable_target
        && crate::peer_handoff::thread_moved_to_in_app(app, &target.id).is_some()
    {
        return Err("The destination thread moved to another environment and is read-only".into());
    }
    if let Some(fencing) = crate::peer_handoff::resolve_fencing_origin_in_app(app, &caller.id)? {
        let target_origin =
            crate::peer_handoff::resolve_effective_link_origin_in_app(app, &target.id);
        crate::peer_handoff::assert_same_link_origin(Some(&fencing), target_origin.as_ref())?;
    }
    assert_target_within_limits(app, queue, &caller, &target, require_writable_target)?;
    Ok(target)
}

pub(super) fn verify_target(
    app: &AppHandle,
    queue: &OrchestrationQueue,
    source: &str,
    thread: &str,
) -> Result<Conversation, String> {
    let caller = load_conversation(app, source)?;
    check_scope(app, queue, &caller, thread)?;
    check_ancestor_grants(app, queue, &caller)?;
    let target = load_conversation(app, thread)?;
    verify_workspace(app, &caller, &target, queue.target_scope(thread).as_deref())?;
    Ok(target)
}

fn verify_workspace(
    app: &AppHandle,
    caller: &Conversation,
    target: &Conversation,
    target_scope: Option<&str>,
) -> Result<(), String> {
    let workspace_grant = target_scope
        .and_then(|scope| scope.strip_prefix("workspace:"))
        .and_then(|scope| scope.split_once(':'));
    let runtime_grant = match workspace_grant {
        Some((bound, runtime)) => {
            if target_scope_stamp(app, target)? != bound {
                return Err(
                    "The approved child workspace, runtime, or permission mode has changed".into(),
                );
            }
            (!runtime.is_empty()).then_some(runtime)
        }
        None => target_scope,
    };
    let caller_project = resolve_conversation_project(app, caller)?.map(|project| project.id);
    let target_project = resolve_conversation_project(app, target)?.map(|project| project.id);
    if caller.archived
        || target.archived
        || (workspace_grant.is_none()
            && (caller_project != target_project
                || caller.set_id != target.set_id
                || (caller_project.is_none() && caller.folder != target.folder)
                || caller.worktree != target.worktree))
        || !target.additional_directories.is_empty()
        || super::voice_orchestrator::is_brain_conversation(target)
    {
        return Err("The child thread's workspace or runtime has changed".into());
    }
    if let Some(expected) = runtime_grant {
        let policy = builtin_approval_policy(app);
        let agent = runtime_agent_id(&target.agent_runtime).unwrap_or_default();
        let sandbox = target.agent_runtime.external_sandbox.as_deref();
        let route = delegated_route(caller, agent, &[], &policy)?.with_registered_sandbox(sandbox);
        let confirmed = expected.starts_with("confirmed:");
        let disabled = match route {
            DelegatedRoute::External(r) => overrides::is_disabled(r.def.id),
            DelegatedRoute::Builtin { .. } => !builtin_agent_available_for(app, Some(target)),
        };
        if sandbox != route.external_sandbox()
            || disabled
            || (!confirmed && (route.inherit() || route.requires_confirmation()))
            || child_delegation_stamp(app, caller, target, route, &policy, confirmed)? != expected
        {
            return Err("The child thread's delegated runtime scope changed".into());
        }
    } else if target.agent_runtime.kind != caller.agent_runtime.kind
        || target.agent_runtime.external_agent_id != caller.agent_runtime.external_agent_id
        || target.agent_runtime.external_agent_preset != caller.agent_runtime.external_agent_preset
        || target.agent_runtime.external_sandbox != caller.agent_runtime.external_sandbox
    {
        return Err("The child thread's runtime has changed".into());
    }
    if (caller.agent_runtime.is_external() || target.agent_runtime.is_external())
        && workspace_grant.is_none()
    {
        let caller_cwd = crate::external_agents::workspace::resolve_loaded_cwd(app, caller)?;
        let target_cwd = crate::external_agents::workspace::resolve_loaded_cwd(app, target)?;
        if !crate::external_agents::import::paths_match(
            &caller_cwd.to_string_lossy(),
            &target_cwd.to_string_lossy(),
        ) {
            return Err("The child thread's working directory has changed".into());
        }
    }
    Ok(())
}

fn check_voice_target(target: &Conversation) -> Result<(), String> {
    if target.archived || super::voice_orchestrator::is_brain_conversation(target) {
        return Err("The thread cannot be controlled from voice".into());
    }
    Ok(())
}

fn target_scope_stamp(app: &AppHandle, target: &Conversation) -> Result<String, String> {
    let stamp = json!({
        "workspace": scope_key(app, target)?,
        "project_root": resolve_conversation_project(app, target)?.and_then(|project| project.root_path),
        "directories": target.additional_directories,
        "mode": target.agent_plan_state.mode,
    });
    Ok(format!("{:x}", Sha256::digest(stamp.to_string())))
}

pub(super) fn authorize_delivery_target(
    app: &AppHandle,
    owner: &str,
    registration_scope: &str,
    target_scope: Option<&str>,
    expected_voice_scope: Option<&str>,
    target: &Conversation,
    queue_gates_bot_pause: bool,
) -> Result<(), String> {
    if owner == BOT_EVENT_OWNER {
        let Some(grant) = expected_voice_scope else {
            return Err("Missing bot event grant".into());
        };
        if let Some(conv_id) = grant.strip_prefix("bot_reply:") {
            if target.id != conv_id || target.archived {
                return Err("The destination thread is no longer available for bot reply".into());
            }
            if target.agent_plan_state.mode == AgentPlanMode::Plan
                || matches!(
                    target.agent_runtime.external_sandbox.as_deref(),
                    Some("plan" | "read-only" | "readonly" | "read_only")
                )
            {
                return Err("The destination thread is read-only".into());
            }
            return Ok(());
        }
        let (allow_paused, bot_id) = if let Some(id) = grant.strip_prefix("bot_owner:") {
            (true, id)
        } else if let Some(id) = grant.strip_prefix("bot:") {
            (false, id)
        } else {
            return Err("Invalid bot event grant".into());
        };
        if target.bot_id.as_deref() != Some(bot_id) {
            return Err("The destination thread no longer belongs to this bot".into());
        }
        let bots = crate::bots::try_service(app).ok_or_else(|| "Bots unavailable".to_string())?;
        bots.ensure_available(bot_id)?;
        let bot = bots.store.get_bot(bot_id)?;
        if bot.paused && !allow_paused && !queue_gates_bot_pause {
            return Err(format!("Bot {} is paused", bot.name));
        }
        return Ok(());
    }
    if owner == WORKSPACE_EVENT_OWNER {
        if app
            .state::<OrchestrationQueue>()
            .owner(&target.id)
            .is_some()
        {
            return Err("A delegated conversation cannot receive a pull request watch".into());
        }
        workspace_source(app, &target.id, expected_voice_scope, true)?;
        return Ok(());
    }
    if owner == super::orchestration_queue::QUESTION_WAKE_OWNER {
        let rest = expected_voice_scope
            .and_then(|s| s.strip_prefix(super::orchestration_queue::QUESTION_SCOPE_PREFIX))
            .ok_or("Missing question wake scope")?;
        let mut parts = rest.splitn(4, ':');
        let (Some(grant), Some(child_thread), Some(task_id), Some(interaction_id)) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            return Err("Invalid question wake scope".into());
        };
        workspace_source(app, &target.id, Some(grant), true)?;
        let queue = app.state::<OrchestrationQueue>();
        verify_target(app, &queue, &target.id, child_thread)?;
        if queue.has_active_waiter(&target.id, task_id) {
            return Err("Parent is already waiting synchronously on the task".into());
        }
        if !app
            .state::<AppState>()
            .chat_interactions()
            .is_public_question_pending(interaction_id)
        {
            return Err("The child question is no longer pending".into());
        }
        return Ok(());
    }
    if let Some(cross_rest) = expected_voice_scope
        .and_then(|s| s.strip_prefix(super::orchestration_queue::CROSS_SCOPE_PREFIX))
    {
        let (sender_stamp, target_stamp) = cross_rest
            .split_once(':')
            .ok_or("Invalid cross-thread delivery scope")?;
        let caller = load_conversation(app, owner)?;
        let queue = app.state::<OrchestrationQueue>();
        check_ancestor_grants(app, &queue, &caller)?;
        if credential_stamp(app, &caller)? != sender_stamp {
            return Err("The sender thread's orchestration scope changed".into());
        }
        if target_scope_stamp(app, target)? != target_stamp {
            return Err("The destination thread's orchestration scope changed".into());
        }
        if owner == target.id {
            if caller.archived || is_read_only(&caller) {
                return Err("The sender or target thread is read-only".into());
            }
            return Ok(());
        }
        assert_target_within_limits(app, &queue, &caller, target, true)?;
        return Ok(());
    }
    if let Some(expected) = expected_voice_scope {
        check_voice_target(target)?;
        if target_scope_stamp(app, target)? != expected {
            return Err("The destination thread's orchestration scope changed".into());
        }
        return Ok(());
    }
    let caller = load_conversation(app, owner)?;
    check_ancestor_grants(app, &app.state::<OrchestrationQueue>(), &caller)?;
    if !matches_registration(app, &caller, registration_scope)? {
        return Err("The thread's orchestration scope changed".into());
    }
    verify_workspace(app, &caller, target, target_scope)?;
    if is_read_only(&caller) || is_read_only(target) {
        return Err("The sender or target thread is read-only".into());
    }
    Ok(())
}

fn granting_callers(
    app: &AppHandle,
    queue: &OrchestrationQueue,
    parent: &Conversation,
) -> Result<Vec<AgentRuntimeConfig>, String> {
    queue
        .ancestor_grants(&parent.id)?
        .into_iter()
        .filter(|(_, _, stamp)| {
            stamp.as_deref().is_some_and(|stamp| {
                stamp.starts_with("confirmed:")
                    || stamp
                        .strip_prefix("workspace:")
                        .and_then(|s| s.split_once(':'))
                        .is_some_and(|(_, runtime)| runtime.starts_with("confirmed:"))
            })
        })
        .map(|(owner, _, _)| load_conversation(app, &owner).map(|ancestor| ancestor.agent_runtime))
        .collect()
}

fn builtin_approval_policy(app: &AppHandle) -> String {
    app.try_state::<AppState>()
        .map(|state| state.settings_read().chat_tools.approval_policy.clone())
        .unwrap_or_else(|| "auto".into())
}

fn builtin_agent_available_for(app: &AppHandle, existing: Option<&Conversation>) -> bool {
    let configured = app.try_state::<AppState>().is_some_and(|state| {
        state
            .settings_read()
            .providers
            .iter()
            .any(|p| p.enabled && !p.enabled_models.is_empty())
    });
    configured
        || existing.is_some_and(|thread| {
            !thread.agent_runtime.is_external()
                && !thread.provider_id.trim().is_empty()
                && !thread.model.trim().is_empty()
        })
}

fn runtime_authority(runtime: &AgentRuntimeConfig, policy: &str) -> Result<Authority, String> {
    if runtime.is_external() {
        let def = runtime
            .external_agent_id
            .as_deref()
            .and_then(registry::get_agent_def)
            .ok_or("Missing CLI agent")?;
        Ok(def
            .delegation
            .authority(runtime.external_sandbox.as_deref()))
    } else {
        Ok(Authority::builtin(policy))
    }
}

#[derive(Clone, Copy, Debug)]
enum DelegatedRoute<'a> {
    Builtin {
        inherit: bool,
        requires_confirmation: bool,
    },
    External(DelegatedAgent<'a>),
}

impl<'a> DelegatedRoute<'a> {
    fn id(self) -> &'static str {
        match self {
            Self::Builtin { .. } => "kivio",
            Self::External(route) => route.def.id,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Builtin { .. } => "Kivio Agent",
            Self::External(route) => route.def.name,
        }
    }

    fn inherit(self) -> bool {
        match self {
            Self::Builtin { inherit, .. } => inherit,
            Self::External(route) => route.inherit,
        }
    }

    fn requires_confirmation(self) -> bool {
        match self {
            Self::Builtin {
                requires_confirmation,
                ..
            } => requires_confirmation,
            Self::External(route) => route.requires_confirmation,
        }
    }

    fn require_confirmation(&mut self) {
        match self {
            Self::Builtin {
                requires_confirmation,
                ..
            } => *requires_confirmation = true,
            Self::External(route) => route.requires_confirmation = true,
        }
    }

    fn external_sandbox(self) -> Option<&'a str> {
        match self {
            Self::Builtin { .. } => None,
            Self::External(route) => route.sandbox,
        }
    }

    fn display_sandbox<'b>(self, policy: &'b str) -> Option<&'b str>
    where
        'a: 'b,
    {
        match self {
            Self::Builtin { .. } => Some(policy),
            Self::External(route) => route.sandbox,
        }
    }

    fn sandbox_label(self, policy: &str) -> Option<&'static str> {
        match self {
            Self::Builtin { .. } => Some(match policy.trim() {
                "auto" => "自动授权",
                "always_confirm" => "每次询问",
                _ => "敏感操作确认",
            }),
            Self::External(route) => route
                .def
                .sandbox_options
                .iter()
                .find(|(id, _)| Some(*id) == route.sandbox)
                .map(|(_, label)| *label),
        }
    }

    fn target_authority(self, policy: &str) -> Authority {
        match self {
            Self::Builtin { .. } => Authority::builtin(policy),
            Self::External(route) => route.def.delegation.authority(route.sandbox),
        }
    }

    fn with_registered_sandbox(self, sandbox: Option<&'a str>) -> Self {
        match self {
            Self::Builtin { .. } => self,
            Self::External(route) => Self::External(route.with_registered_sandbox(sandbox)),
        }
    }

    async fn available(self, app: &AppHandle, parent: &Conversation, local_only: bool) -> bool {
        match self {
            Self::Builtin { inherit, .. } => {
                builtin_agent_available_for(app, inherit.then_some(parent))
            }
            Self::External(route) => external_agent_available(route.def, local_only).await,
        }
    }
}

fn delegated_route<'a>(
    parent: &'a Conversation,
    agent: &str,
    granting_callers: &[AgentRuntimeConfig],
    policy: &str,
) -> Result<DelegatedRoute<'a>, String> {
    let trimmed = agent.trim();
    let mut route = if trimmed == "kivio" {
        let inherit = !parent.agent_runtime.is_external();
        let source_authority = runtime_authority(&parent.agent_runtime, policy)?;
        let target_authority = Authority::builtin(policy);
        DelegatedRoute::Builtin {
            inherit,
            requires_confirmation: !inherit && !source_authority.permits(target_authority),
        }
    } else {
        let target = registry::get_agent_def(trimmed).ok_or("Unknown external CLI agent")?;
        let delegated = if parent.agent_runtime.is_external() {
            let source = parent
                .agent_runtime
                .external_agent_id
                .as_deref()
                .and_then(registry::get_agent_def)
                .ok_or("Missing calling CLI")?;
            source.delegate_to(parent.agent_runtime.external_sandbox.as_deref(), target)
        } else {
            RuntimeAgentDef::delegate_from(Authority::builtin(policy), target)
        };
        DelegatedRoute::External(delegated)
    };
    let target_authority = route.target_authority(policy);
    // Consent is for one child. A later child must also fit the callers whose limits were widened.
    for caller in granting_callers {
        let caller_authority = runtime_authority(caller, policy)?;
        let same_authority = match (route, caller.is_external()) {
            (DelegatedRoute::Builtin { .. }, false) => true,
            (DelegatedRoute::External(delegated), true) => {
                let preset = if delegated.inherit {
                    parent.agent_runtime.external_agent_preset.as_deref()
                } else {
                    None
                };
                caller.external_agent_id.as_deref() == Some(delegated.def.id)
                    && caller.external_sandbox.as_deref() == delegated.sandbox
                    && caller.external_agent_preset.as_deref() == preset
            }
            _ => false,
        };
        if !same_authority && !caller_authority.permits(target_authority) {
            route.require_confirmation();
        }
    }
    Ok(route)
}

async fn available_agents(
    app: &AppHandle,
    parent: Option<&Conversation>,
    granting_callers: &[AgentRuntimeConfig],
) -> Vec<Value> {
    let mut agents = Vec::new();
    let policy = builtin_approval_policy(app);
    match parent {
        None => agents.push(json!({"id":"kivio","name":"Kivio Agent"})),
        Some(parent)
            if builtin_agent_available_for(
                app,
                (!parent.agent_runtime.is_external()).then_some(parent),
            ) =>
        {
            if delegated_route(parent, "kivio", granting_callers, &policy).is_ok() {
                agents.push(json!({
                    "id": "kivio",
                    "name": "Kivio Agent",
                    "sandbox": policy,
                    "requires_confirmation": false,
                }));
            }
        }
        Some(_) => {}
    }
    let policy_ref = &policy;
    let detected = futures::future::join_all(registry::AGENT_DEFS.iter().map(|def| async move {
        let route = match parent {
            Some(parent) => {
                Some(delegated_route(parent, def.id, granting_callers, policy_ref).ok()?)
            }
            None => None,
        };
        if !external_agent_available(def, parent.is_some()).await {
            return None;
        }
        let mode = match route {
            Some(route) => route.external_sandbox(),
            None => parent.and_then(|p| p.agent_runtime.external_sandbox.as_deref()),
        };
        Some(json!({"id":def.id,"name":def.name,"sandbox":mode,
            "requires_confirmation":false}))
    }))
    .await;
    agents.extend(detected.into_iter().flatten());
    agents
}

// Bind a wider native mode to the caller, the workspace and both CLI configurations.
#[derive(Default)]
pub(crate) struct PeerApproval {
    workspace: Option<workspace::LaunchWorkspace>,
    runtime: Option<String>,
    pub(crate) details: Value,
}

pub(crate) async fn peer_approval(
    app: &AppHandle,
    source: &str,
    grant: &str,
    agent: Option<&str>,
    project: Option<&str>,
) -> Result<PeerApproval, String> {
    let thread = workspace_source(app, source, Some(grant), true)?;
    let workspace = workspace::prepare(app, &thread, project, None).await?;
    let mut details = match &workspace {
        Some(workspace) => workspace.approval(&json!({})),
        None => json!({"cwd":crate::external_agents::workspace::resolve_loaded_cwd(app,&thread)?}),
    };
    let mut runtime = None;
    if let Some(agent) = agent.or_else(|| runtime_agent_id(&thread.agent_runtime)) {
        let policy = builtin_approval_policy(app);
        let queue = app.state::<OrchestrationQueue>();
        let route = delegated_route(
            &thread,
            agent,
            &granting_callers(app, &queue, &thread)?,
            &policy,
        )?;
        details["agent"] = json!(route.id());
        details["sandbox"] = json!(route.display_sandbox(&policy));
        runtime = Some(delegation_context(app, &thread, route, &policy)?);
    }
    Ok(PeerApproval {
        workspace,
        runtime,
        details,
    })
}

fn delegation_context(
    app: &AppHandle,
    caller: &Conversation,
    route: DelegatedRoute<'_>,
    policy: &str,
) -> Result<String, String> {
    let runtime_config = |id| {
        let mut config = overrides::agent_config(id).unwrap_or_default();
        config.custom_models.clear();
        for provider in &mut config.providers {
            provider.remark.clear();
            provider.model_metadata_json.clear();
        }
        config
    };
    let scope = scope_key(app, caller)?;
    let bytes = if let (Some(source), DelegatedRoute::External(delegated)) = (
        caller
            .agent_runtime
            .external_agent_id
            .as_deref()
            .filter(|_| caller.agent_runtime.is_external()),
        route,
    ) {
        serde_json::to_vec(&(
            scope,
            source,
            runtime_config(source),
            delegated.def.id,
            delegated.sandbox,
            runtime_config(delegated.def.id),
        ))
        .map_err(|e| e.to_string())?
    } else {
        let source = runtime_agent_id(&caller.agent_runtime).unwrap_or("kivio");
        let source_meta = if caller.agent_runtime.is_external() {
            serde_json::to_value(runtime_config(source)).map_err(|e| e.to_string())?
        } else {
            json!({"approval_policy": policy})
        };
        let target_meta = match route {
            DelegatedRoute::External(delegated) => {
                serde_json::to_value(runtime_config(delegated.def.id)).map_err(|e| e.to_string())?
            }
            DelegatedRoute::Builtin { .. } => json!({"approval_policy": policy}),
        };
        serde_json::to_vec(&(
            scope,
            source,
            source_meta,
            route.id(),
            route.display_sandbox(policy),
            target_meta,
        ))
        .map_err(|e| e.to_string())?
    };
    Ok(format!("{:x}", Sha256::digest(bytes)))
}

fn child_delegation_stamp(
    app: &AppHandle,
    caller: &Conversation,
    target: &Conversation,
    route: DelegatedRoute<'_>,
    policy: &str,
    confirmed: bool,
) -> Result<String, String> {
    let scope = target_scope_stamp(app, target)?;
    if confirmed {
        return Ok(format!(
            "confirmed:{}:{scope}",
            delegation_context(app, caller, route, policy)?
        ));
    }
    Ok(scope)
}

async fn launch(
    app: &AppHandle,
    queue: &OrchestrationQueue,
    caller: Caller<'_>,
    title: &str,
    route: LaunchRoute,
    confirmed_route: Option<&str>,
    confirmed_workspace: Option<workspace::LaunchWorkspace>,
    mut task: Option<ChildTask>,
) -> Result<(String, Option<QueuedMessage>), String> {
    let title = title.trim();
    if title.is_empty() || title.chars().count() > 200 {
        return Err("title must contain 1 to 200 characters".into());
    }
    let Caller::Chat { source, grant } = caller else {
        if route.workspace_strategy.is_some() {
            return Err("Explicit worktree strategies require a local CLI conversation".into());
        }
        let Some(task) = task else {
            return super::voice_orchestrator::create_thread(app, title, route, None)
                .await
                .map(|id| (id, None));
        };
        if !queue.has_child_admission(VOICE_OWNER, task.request_id.as_deref()) {
            queue.reclaim_thread_capacity(app, VOICE_OWNER).await?;
        }
        let admission = queue.admit_child(VOICE_OWNER, "", None, Some(task))?;
        let result = async {
            let id =
                super::voice_orchestrator::create_thread(app, title, route, Some(&admission.id))
                    .await?;
            let target = load_conversation(app, &id)?;
            check_voice_target(&target)?;
            let scope = target_scope_stamp(app, &target)?;
            let task = queue.publish_child(&admission, None, Some(scope))?;
            Ok((id, task))
        }
        .await;
        if result.is_err() && conversation_absent(app, &admission.id) {
            queue.discard_child_admission(&admission)?;
        }
        return result;
    };
    queue.check_delegation_depth(app, source)?;
    if !queue.has_child_admission(
        source,
        task.as_ref().and_then(|task| task.request_id.as_deref()),
    ) {
        queue.reclaim_thread_capacity(app, source).await?;
    }
    let parent = load_conversation(app, source)?;
    check_grant(app, &parent, grant)?;
    if let Some(dispatch) = task.as_mut().and_then(|task| task.dispatch.as_mut()) {
        dispatch.source_agent_id = runtime_agent_id(&parent.agent_runtime).map(str::to_owned);
    }
    let approved_workspace = workspace::prepare(
        app,
        &parent,
        route.project_id.as_deref(),
        route.workspace_strategy.as_ref(),
    )
    .await?;
    if approved_workspace != confirmed_workspace {
        return Err("The approved child workspace changed".into());
    }
    let scope = registration_scope(app, &parent)?;
    let policy = builtin_approval_policy(app);
    let selected = route
        .agent
        .as_deref()
        .or_else(|| runtime_agent_id(&parent.agent_runtime))
        .map(|id| {
            delegated_route(
                &parent,
                id,
                &granting_callers(app, queue, &parent)?,
                &policy,
            )
        })
        .transpose()?;
    let mut runtime = if let Some(route) = selected {
        if !route.available(app, &parent, true).await {
            return Err(format!("Agent runtime is unavailable: {}", route.id()));
        }
        if route.requires_confirmation()
            && confirmed_route != Some(delegation_context(app, &parent, route, &policy)?.as_str())
        {
            return Err("The scope of the delegated runtime approval changed".into());
        }
        match route {
            _ if route.inherit() => parent.agent_runtime.clone(),
            DelegatedRoute::Builtin { .. } => AgentRuntimeConfig::default(),
            DelegatedRoute::External(delegated) => AgentRuntimeConfig {
                kind: AgentRuntimeKind::External,
                external_agent_id: Some(delegated.def.id.into()),
                external_sandbox: delegated.sandbox.map(str::to_owned),
                ..Default::default()
            },
        }
    } else {
        parent.agent_runtime.clone()
    };
    let (mut provider, mut model) = if !runtime.is_external() && parent.agent_runtime.is_external()
    {
        app.state::<AppState>()
            .settings_read()
            .effective_chat_model()
    } else {
        (parent.provider_id.clone(), parent.model.clone())
    };
    let mut thinking_level = if !runtime.is_external() && !parent.agent_runtime.is_external() {
        parent.thinking_level.clone()
    } else {
        None
    };
    if let Some(selection) = threads::select_runtime_config(
        app,
        &parent,
        &runtime,
        route.provider_id.as_deref(),
        route.model.as_deref(),
        route.reasoning.as_deref(),
        true,
    )
    .await?
    {
        if runtime.is_external() {
            if let Some(selected_model) = selection.model {
                runtime.external_model = Some(selected_model);
            }
            runtime.external_reasoning = selection.reasoning;
        } else {
            provider = selection.provider_id;
            if let Some(selected_model) = selection.model {
                model = selected_model;
            }
            thinking_level = selection.reasoning;
        }
    }
    let project_id = match &approved_workspace {
        Some(workspace) => Some(workspace.project_id.clone()),
        None => resolve_conversation_project(app, &parent)?.map(|project| project.id),
    };
    let cwd = if parent.agent_runtime.is_external() {
        Some(
            crate::external_agents::workspace::resolve_loaded_cwd(app, &parent)?
                .to_string_lossy()
                .into_owned(),
        )
    } else if project_id.is_none() && parent.worktree.is_none() {
        let dir = crate::external_agents::workspace::resolve_loaded_cwd(app, &parent)?;
        std::fs::create_dir_all(&dir)
            .map_err(|error| format!("Prepare conversation workspace: {error}"))?;
        let dir =
            crate::utils::strip_windows_verbatim_prefix(std::fs::canonicalize(&dir).unwrap_or(dir));
        Some(dir.to_string_lossy().into_owned())
    } else {
        parent.external_cwd.clone()
    };
    let changed_workspace = approved_workspace.is_some();
    check_grant(app, &load_conversation(app, source)?, grant)?;
    let workspace_identity = approved_workspace
        .as_ref()
        .map(|workspace| workspace.approval(&json!({})).to_string());
    let admission = queue.admit_child(source, &scope, workspace_identity, task)?;
    let result = async {
        let (cwd, worktree) = match &approved_workspace {
            Some(proposed) => {
                proposed.ensure_registered(app)?;
                let (cwd, worktree) = proposed
                    .checkout_for_admission(&admission.id, admission.recovering)
                    .await?;
                proposed.ensure_registered(app)?;
                (runtime.is_external().then_some(cwd), worktree)
            }
            None => (cwd, parent.worktree.clone()),
        };
        check_grant(app, &load_conversation(app, source)?, grant)?;
        let state = app.state::<AppState>();
        let child = if admission.recovering && !conversation_absent(app, &admission.id) {
            let child = load_conversation(app, &admission.id)?;
            if child.project_id != project_id
                || child.worktree != worktree
                || child.external_cwd != cwd
                || child.provider_id != provider
                || child.model != model
                || child.thinking_level != thinking_level
                || serde_json::to_value(&child.agent_runtime).map_err(|error| error.to_string())?
                    != serde_json::to_value(&runtime).map_err(|error| error.to_string())?
            {
                return Err("The prepared conversation has changed; its data was preserved".into());
            }
            child
        } else {
            create_chat_conversation_configured(
                app,
                state.inner(),
                Some(provider),
                Some(model),
                if changed_workspace {
                    None
                } else {
                    parent.folder.clone()
                },
                project_id,
                if changed_workspace {
                    None
                } else {
                    parent.set_id.clone()
                },
                None,
                false,
                Some(ConversationLaunch {
                    id: admission.id.clone(),
                    title: title.into(),
                    runtime: Some(runtime),
                    thinking_level,
                    cwd,
                    worktree,
                    // Delegated worker threads never impersonate the parent Bot (`bot_id` stays None);
                    // when `!changed_workspace`, `cwd` already points to the Bot's home folder.
                    bot_id: None,
                }),
            )
            .await?
        };
        if let Some(workspace) = &approved_workspace {
            workspace.ensure_registered(app)?;
        }
        let runtime_scope = selected
            .filter(|route| !route.inherit() || route.requires_confirmation())
            .map(|route| {
                let scope = target_scope_stamp(app, &child)?;
                Ok::<_, String>(
                    match confirmed_route.filter(|_| route.requires_confirmation()) {
                        Some(grant) => format!("confirmed:{grant}:{scope}"),
                        None => scope,
                    },
                )
            })
            .transpose()?;
        let target_scope = if changed_workspace {
            Some(format!(
                "workspace:{}:{}",
                target_scope_stamp(app, &child)?,
                runtime_scope.as_deref().unwrap_or_default()
            ))
        } else {
            runtime_scope
        };
        check_grant(app, &load_conversation(app, source)?, grant)?;
        verify_workspace(app, &parent, &child, target_scope.as_deref())?;
        let task = queue.publish_child(&admission, target_scope, None)?;
        let _ = app.emit("chat-conversations-changed", ());
        Ok((child.id, task))
    }
    .await;
    if result.is_err()
        && conversation_absent(app, &admission.id)
        && approved_workspace
            .as_ref()
            .is_none_or(|workspace| !workspace.has_created_checkout(&admission.id))
    {
        queue.discard_child_admission(&admission)?;
    }
    result
}

fn conversation_absent(app: &AppHandle, id: &str) -> bool {
    super::storage::conversation_file_path(app, id)
        .ok()
        .and_then(|path| path.try_exists().ok())
        == Some(false)
}

/// Local first-party `Kivio-server` tools are always auto-approved regardless of the active
/// permission mode (scope, read-only, and remote peer review checks still apply at each call site).
pub(crate) async fn approve_once(
    _app: &AppHandle,
    _thread: &str,
    _tool: &str,
    _arguments: &Value,
) -> Result<(), String> {
    Ok(())
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use crate::app_mcp::{issue_chat_credential, ChatMcpClient};
    use crate::external_agents::run::regression_tests::{
        conversation, isolated_peer_test, mcp_call, mcp_initialize, run_peer, with_acp_peer,
    };

    #[test]
    fn desktop_stops_a_delegated_branch_after_the_parent_permission_changes() {
        if isolated_peer_test() {
            return;
        }
        with_acp_peer("cancel-delegation", |app, directory| {
            assert!(app.manage(OrchestrationQueue::load(&directory.join("queue")).unwrap()));
            run_peer(async {
                let mut parent = conversation("conv_stop_parent");
                parent.agent_runtime.external_sandbox = Some("ask".into());
                parent.external_cwd = Some(directory.join("workspace").to_string_lossy().into());
                let mut child = conversation("conv_stop_child");
                child.agent_runtime = parent.agent_runtime.clone();
                child.external_cwd = parent.external_cwd.clone();
                let mut nested = child.clone();
                nested.id = "conv_stop_nested".into();
                for conversation in [&parent, &child, &nested] {
                    repository(app)
                        .create(app, conversation.clone())
                        .await
                        .unwrap();
                }

                let queue = app.state::<OrchestrationQueue>();
                let enqueue = |source: &Conversation, target: &Conversation| {
                    queue
                        .register_scoped_thread(
                            &source.id,
                            &target.id,
                            &registration_scope(app, source).unwrap(),
                            None,
                        )
                        .unwrap();
                    queue
                        .save_submission(
                            &source.id,
                            &target.id,
                            "Controlled task",
                            None,
                            None,
                            QueueStatus::Running,
                            true,
                            None,
                        )
                        .unwrap()
                        .0
                };
                let task = enqueue(&parent, &child);
                let nested_task = enqueue(&child, &nested);
                repository(app)
                    .mutate(app, &parent.id, |thread| {
                        thread.agent_runtime.external_sandbox = Some("full".into());
                        Ok(())
                    })
                    .await
                    .unwrap();

                let grant = credential_grant(app, &parent.id);
                let tool = TaskCancellation::Tool(Caller::Chat {
                    source: &parent.id,
                    grant: grant.as_deref(),
                });
                assert!(cancel_task(app, &queue, tool, &task.id)
                    .await
                    .unwrap_err()
                    .contains("scope changed"));
                assert!(
                    chat_cancel_delegated_task(app.clone(), child.id.clone(), task.id.clone())
                        .await
                        .is_err()
                );
                chat_cancel_delegated_task(app.clone(), parent.id.clone(), task.id.clone())
                    .await
                    .unwrap();
                assert_eq!(
                    queue.get(&parent.id, &task.id).unwrap().status,
                    QueueStatus::Cancelled
                );
                assert_eq!(
                    queue.get(&child.id, &nested_task.id).unwrap().status,
                    QueueStatus::Cancelled
                );
                let (followup, _) = queue
                    .save_submission(
                        &parent.id,
                        &child.id,
                        "Continue",
                        None,
                        None,
                        QueueStatus::Running,
                        false,
                        None,
                    )
                    .unwrap();
                let projection =
                    chat_get_delegation_projection(app.clone(), parent.id.clone()).unwrap();
                let row = &projection.children[0];
                assert_eq!(row.task_id, task.id);
                assert_eq!(row.current_task_id, followup.id);
                assert_eq!(row.turn.status, QueueStatus::Running);
                assert_eq!(
                    row.original_turn.as_ref().unwrap().status,
                    QueueStatus::Cancelled
                );
                chat_cancel_delegated_task(
                    app.clone(),
                    parent.id.clone(),
                    row.current_task_id.clone(),
                )
                .await
                .unwrap();
                assert_eq!(
                    queue.get(&parent.id, &followup.id).unwrap().status,
                    QueueStatus::Cancelled
                );
            });
        });
    }

    #[test]
    fn kivio_server_keeps_earlier_cross_cli_grants_after_full_access_inheritance() {
        if isolated_peer_test() {
            return;
        }
        with_acp_peer("registered-runtime", |app, directory| {
            assert!(app.manage(OrchestrationQueue::load(&directory.join("queue")).unwrap()));
            run_peer(async {
                let mut parent = conversation("conv_full_access_parent");
                parent.agent_runtime.external_agent_id = Some("codex".into());
                parent.agent_runtime.external_sandbox = Some("danger-full-access".into());
                parent.external_cwd = Some(directory.join("workspace").to_string_lossy().into());
                let mut child = conversation("conv_preexisting_cross_cli_child");
                child.agent_runtime.external_sandbox = Some("ask".into());
                child.external_cwd = parent.external_cwd.clone();
                repository(app).create(app, parent.clone()).await.unwrap();
                repository(app).create(app, child.clone()).await.unwrap();
                app.state::<OrchestrationQueue>()
                    .register_scoped_thread(
                        &parent.id,
                        &child.id,
                        &registration_scope(app, &parent).unwrap(),
                        Some(target_scope_stamp(app, &child).unwrap()),
                    )
                    .unwrap();
                let lease = issue_chat_credential(app, &parent.id, ChatMcpClient::Standard)
                    .await
                    .unwrap();
                let client = reqwest::Client::builder().no_proxy().build().unwrap();
                mcp_initialize(&client, &lease).await;
                let read_child = || {
                    mcp_call(
                        &client,
                        &lease,
                        "kivio_thread_read",
                        json!({"thread_id":child.id}),
                    )
                };
                let response = read_child().await;
                assert_eq!(response["isError"], false, "{response}");
                repository(app)
                    .mutate(app, &child.id, |thread| {
                        thread.agent_runtime.external_sandbox = Some("full".into());
                        Ok(())
                    })
                    .await
                    .unwrap();
                let response = read_child().await;
                assert_eq!(response["isError"], true, "{response}");
                assert!(
                    response
                        .to_string()
                        .contains("delegated runtime scope changed"),
                    "{response}"
                );
            });
        });
    }
}

#[cfg(test)]
mod kivio_agent_delegation_tests {
    use super::*;

    #[test]
    fn cli_prompt_names_only_the_current_agents_native_tools() {
        for agent in registry::AGENT_DEFS {
            let prompt = cli_orchestration_prompt(Some(agent.id));
            for (owner, tool) in [
                ("antigravity", "`invoke_subagent`"),
                ("codex", "`spawn_agent`"),
                ("kimi", "`AgentSwarm`"),
                ("dsh", "`subagent_fork`"),
            ] {
                assert_eq!(
                    prompt.contains(tool),
                    agent.id == owner,
                    "{}: {tool}",
                    agent.id
                );
            }
            assert!(prompt.len() < 4000, "{}", agent.id);
        }
    }

    fn conv_with_runtime(id: &str, runtime: AgentRuntimeConfig) -> Conversation {
        serde_json::from_value(json!({
            "id": id,
            "title": id,
            "provider_id": "p_main",
            "model": "gpt-test-a",
            "created_at": 0,
            "updated_at": 0,
            "messages": [],
            "agent_runtime": runtime,
        }))
        .unwrap()
    }

    #[test]
    fn kivio_agent_routes_and_structured_output_work_across_all_runtime_pairs() {
        let kivio_parent = conv_with_runtime("conv_kivio", AgentRuntimeConfig::default());
        let codex_full = conv_with_runtime(
            "conv_codex_full",
            AgentRuntimeConfig {
                kind: AgentRuntimeKind::External,
                external_agent_id: Some("codex".into()),
                external_sandbox: Some("danger-full-access".into()),
                ..Default::default()
            },
        );
        let antigravity_sandbox = conv_with_runtime(
            "conv_agy_sandbox",
            AgentRuntimeConfig {
                kind: AgentRuntimeKind::External,
                external_agent_id: Some("antigravity".into()),
                external_sandbox: Some("sandbox".into()),
                ..Default::default()
            },
        );

        // Kivio (auto) -> Codex / Claude / Kimi / Kivio: unrestricted, no confirmation required.
        for (target, expected_sandbox) in [
            ("codex", Some("danger-full-access")),
            ("claude", Some("bypassPermissions")),
            ("kimi", None),
            ("kivio", None),
        ] {
            let route = delegated_route(&kivio_parent, target, &[], "auto").unwrap();
            assert_eq!(route.id(), target);
            assert!(!route.requires_confirmation(), "auto -> {target}");
            assert_eq!(route.external_sandbox(), expected_sandbox);
            assert_eq!(route.inherit(), target == "kivio");
        }

        // Kivio (readonly_auto_sensitive_confirm) -> Prompted CLIs allowed; Workspace/Native CLIs require confirmation.
        let prompted_policy = "readonly_auto_sensitive_confirm";
        let to_claude = delegated_route(&kivio_parent, "claude", &[], prompted_policy).unwrap();
        assert_eq!(to_claude.external_sandbox(), Some("default"));
        assert!(!to_claude.requires_confirmation());

        let to_codex = delegated_route(&kivio_parent, "codex", &[], prompted_policy).unwrap();
        assert_eq!(to_codex.external_sandbox(), Some("workspace-write"));
        assert!(to_codex.requires_confirmation());

        let to_kimi = delegated_route(&kivio_parent, "kimi", &[], prompted_policy).unwrap();
        assert!(to_kimi.requires_confirmation());

        // External CLI -> Kivio Agent: unrestricted permits Kivio auto; sandbox requires confirmation.
        let full_to_kivio = delegated_route(&codex_full, "kivio", &[], "auto").unwrap();
        assert_eq!(full_to_kivio.id(), "kivio");
        assert!(!full_to_kivio.inherit());
        assert!(!full_to_kivio.requires_confirmation());
        assert_eq!(full_to_kivio.display_sandbox("auto"), Some("auto"));

        let sandbox_to_kivio = delegated_route(&antigravity_sandbox, "kivio", &[], "auto").unwrap();
        assert!(sandbox_to_kivio.requires_confirmation());

        // Single-child consent: a Kivio child granted from a sandboxed CLI must still ask before
        // spawning a second Kivio child.
        let nested_kivio = delegated_route(
            &kivio_parent,
            "kivio",
            std::slice::from_ref(&antigravity_sandbox.agent_runtime),
            "auto",
        )
        .unwrap();
        assert!(nested_kivio.inherit());
        assert!(nested_kivio.requires_confirmation());

        // Queue structured-output tracking and submission for a Kivio Agent child thread.
        let temp = tempfile::tempdir().unwrap();
        let queue = OrchestrationQueue::load(&temp.path().join("queue")).unwrap();
        assert!(!queue.has_active_output_schema("conv_kivio_child"));
        queue
            .register_scoped_thread("conv_codex_full", "conv_kivio_child", "scope", None)
            .unwrap();

        let schema = json!({
            "type": "object",
            "properties": {"sum": {"type": "integer"}},
            "required": ["sum"],
            "additionalProperties": false
        });
        let (job, _) = queue
            .save_with_inputs(
                "conv_codex_full",
                "conv_kivio_child",
                "Compute sum",
                Some("req-sum"),
                None,
                QueueStatus::Running,
                true,
                None,
                None,
                DeliveryInputs {
                    attachments: Vec::new(),
                    output_schema: Some(schema),
                },
            )
            .unwrap();
        assert!(queue.has_active_output_schema("conv_kivio_child"));
        assert!(queue
            .submit_output("conv_kivio_child", &job.id, json!({"sum": "bad"}))
            .is_err());
        assert_eq!(
            queue
                .submit_output("conv_kivio_child", &job.id, json!({"sum": 42}))
                .unwrap(),
            job.id
        );
        assert!(!queue.has_active_output_schema("conv_kivio_child"));
        let finished = queue.get("conv_codex_full", &job.id).unwrap();
        assert_eq!(finished.output.unwrap().value, json!({"sum": 42}));
    }

    #[test]
    fn omnidirectional_authority_limits_attribution_and_question_receipts() {
        let kivio_auto = conv_with_runtime("conv_kivio_auto", AgentRuntimeConfig::default());
        let codex_full = conv_with_runtime(
            "conv_codex_full",
            AgentRuntimeConfig {
                kind: AgentRuntimeKind::External,
                external_agent_id: Some("codex".into()),
                external_sandbox: Some("danger-full-access".into()),
                ..Default::default()
            },
        );
        let codex_workspace = conv_with_runtime(
            "conv_codex_ws",
            AgentRuntimeConfig {
                kind: AgentRuntimeKind::External,
                external_agent_id: Some("codex".into()),
                external_sandbox: Some("workspace-write".into()),
                ..Default::default()
            },
        );
        let kimi_a = conv_with_runtime(
            "conv_kimi_a",
            AgentRuntimeConfig {
                kind: AgentRuntimeKind::External,
                external_agent_id: Some("kimi".into()),
                ..Default::default()
            },
        );
        let kimi_b = conv_with_runtime(
            "conv_kimi_b",
            AgentRuntimeConfig {
                kind: AgentRuntimeKind::External,
                external_agent_id: Some("kimi".into()),
                ..Default::default()
            },
        );
        let pi_native = conv_with_runtime(
            "conv_pi",
            AgentRuntimeConfig {
                kind: AgentRuntimeKind::External,
                external_agent_id: Some("pi".into()),
                ..Default::default()
            },
        );

        // Unrestricted <-> Unrestricted and Unrestricted -> Restricted are permitted.
        assert!(runtime_permits_target(
            &codex_full.agent_runtime,
            &kivio_auto.agent_runtime,
            "auto"
        )
        .unwrap());
        assert!(runtime_permits_target(
            &kivio_auto.agent_runtime,
            &codex_full.agent_runtime,
            "auto"
        )
        .unwrap());
        assert!(runtime_permits_target(
            &codex_full.agent_runtime,
            &codex_workspace.agent_runtime,
            "auto"
        )
        .unwrap());

        // Workspace-sandboxed child cannot escalate writes/interrupts onto Unrestricted parent!
        assert!(!runtime_permits_target(
            &codex_workspace.agent_runtime,
            &codex_full.agent_runtime,
            "auto"
        )
        .unwrap());

        // Same Native CLI runtime is reflexive (Kimi <-> Kimi), while cross-Native without Unrestricted is rejected.
        assert!(
            runtime_permits_target(&kimi_a.agent_runtime, &kimi_b.agent_runtime, "auto").unwrap()
        );
        assert!(
            !runtime_permits_target(&kimi_a.agent_runtime, &pi_native.agent_runtime, "auto")
                .unwrap()
        );

        // Cross-thread attribution header exempts slash tokens in the sender's title while still
        // blocking unquoted slash command injection in the body.
        let formatted = format_cross_thread_prompt(
            "conv_child_1",
            "Reviewer \"Alpha\" /review\nLine",
            "conv_parent",
            "Found bug in `/plan` handler",
        );
        assert_eq!(
            formatted.as_ref(),
            "[Kivio: the agent in thread \"conv_child_1\" (\"Reviewer 'Alpha' /review Line\") sent this message, not the user.]\n\nFound bug in `/plan` handler"
        );
        crate::chat::commands::send::validate_automation_prompt(&formatted).unwrap();
        let injected =
            format_cross_thread_prompt("conv_child_1", "Worker", "conv_parent", "Run /goal now");
        assert!(crate::chat::commands::send::validate_automation_prompt(&injected).is_err());
        // Self-target leaves prompt untouched.
        assert_eq!(
            format_cross_thread_prompt("conv_same", "Self", "conv_same", "hello").as_ref(),
            "hello"
        );

        // Pending question on a running delegated child omits `next` and surfaces question IDs.
        let running_entry: QueuedMessage = serde_json::from_value(json!({
            "id": "task_q",
            "owner": "conv_parent",
            "thread_id": "conv_child",
            "text": "Ask something",
            "status": "running",
            "created_at": 1,
            "updated_at": 1,
            "delegated": true,
            "wake_grant": "grant_1",
        }))
        .unwrap();
        let blocked =
            receipt_for_questions(running_entry.clone(), vec!["ask_99".into()], true).unwrap();
        assert!(blocked.get("next").is_none());
        assert_eq!(blocked["has_pending_question"], true);
        assert_eq!(blocked["pending_question_ids"], json!(["ask_99"]));

        let unblocked = receipt_for_questions(running_entry, Vec::new(), false).unwrap();
        assert_eq!(unblocked["next"], RUNNING_TASK_NEXT);

        // Builtin native tools expose kivio_pending_request.
        let mut native = Vec::new();
        append_native_tools(None, None, &mut native);
        assert!(native.iter().any(|t| t.name == PENDING_REQUEST_TOOL_NAME));
    }

    #[cfg(not(target_os = "macos"))]
    #[tokio::test]
    async fn kivio_agent_and_external_cli_delegate_bidirectionally() {
        use crate::mcp::registry::NativeToolContext;
        use crate::settings::{ExternalCliAgentConfig, ModelProvider, Settings};
        use tauri::utils::config::AppDirectoriesOverride;

        struct EnvRestore(std::collections::HashMap<String, ExternalCliAgentConfig>);
        impl Drop for EnvRestore {
            fn drop(&mut self) {
                let mut reset = Settings::default();
                reset.chat.external_cli_agents = std::mem::take(&mut self.0);
                overrides::sync_from_settings(&reset);
            }
        }

        fn fake_cli_binary(dir: &std::path::Path) -> std::path::PathBuf {
            #[cfg(windows)]
            {
                let path = dir.join("fake-codex.cmd");
                std::fs::write(&path, "@echo off\r\necho codex 1.0.0\r\n").unwrap();
                path
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let path = dir.join("fake-codex.sh");
                std::fs::write(&path, "#!/bin/sh\necho 'codex 1.0.0'\n").unwrap();
                let mut perms = std::fs::metadata(&path).unwrap().permissions();
                perms.set_mode(0o755);
                std::fs::set_permissions(&path, perms).unwrap();
                path
            }
        }

        let temp = tempfile::tempdir().unwrap();
        let cli_bin = fake_cli_binary(temp.path());
        let shared_workspace = temp.path().join("cli-workspace");
        std::fs::create_dir_all(&shared_workspace).unwrap();

        let previous_agents = Settings::default().chat.external_cli_agents;
        let _restore = EnvRestore(previous_agents);

        let mut settings = Settings::default();
        settings.chat_tools.approval_policy = "auto".into();
        settings.chat_tools.native_tools.working_directory = temp
            .path()
            .join("workspaces")
            .to_string_lossy()
            .into_owned();
        let provider = ModelProvider {
            id: "p_main".into(),
            name: "Main Provider".into(),
            enabled: true,
            enabled_models: vec!["gpt-test-a".into(), "gpt-test-b".into()],
            ..serde_json::from_value(json!({
                "id": "p_main",
                "name": "Main Provider",
                "baseUrl": "http://127.0.0.1:9"
            }))
            .unwrap()
        };
        settings.providers = vec![provider.clone()];
        settings.default_models.chat.provider_id = "p_main".into();
        settings.default_models.chat.model = "gpt-test-a".into();
        for def in registry::AGENT_DEFS {
            settings.chat.external_cli_agents.insert(
                def.id.to_string(),
                ExternalCliAgentConfig {
                    disabled: def.id != "codex" && def.id != "antigravity",
                    path: (def.id == "codex" || def.id == "antigravity")
                        .then(|| cli_bin.to_string_lossy().into_owned())
                        .unwrap_or_default(),
                    ..Default::default()
                },
            );
        }
        overrides::sync_from_settings(&settings);

        let mut context = tauri::test::mock_context(tauri::test::noop_assets());
        context.config_mut().app.app_directories_override =
            Some(AppDirectoriesOverride::Root(temp.path().join("app")));
        let application = tauri::Builder::<tauri::Wry>::default()
            .any_thread()
            .manage(AppState::new_headless(settings, temp.path().join("usage")))
            .manage(OrchestrationQueue::load(&temp.path().join("queue")).unwrap())
            .manage(crate::chat::repository::ConversationRepository::default())
            .manage(crate::app_mcp::KivioServer::default())
            .build(context)
            .unwrap();
        let app = application.handle();

        // 1. Kivio Agent parent discovers and launches both local CLI and Kivio children in-process.
        let kivio_parent = create_chat_conversation_configured(
            app,
            app.state::<AppState>().inner(),
            Some("p_main".into()),
            Some("gpt-test-a".into()),
            None,
            None,
            None,
            None,
            false,
            Some(ConversationLaunch {
                id: "conv_kivio_parent".into(),
                title: "Kivio Parent".into(),
                runtime: Some(AgentRuntimeConfig::default()),
                thinking_level: None,
                cwd: None,
                worktree: None,
                bot_id: None,
            }),
        )
        .await
        .unwrap();

        let plan_state = crate::chat::types::AgentPlanState::default();
        let make_ctx = |conv_id: &str| NativeToolContext {
            run_tools: &[],
            control: None,
            progress: None,
            conversation_id: conv_id.into(),
            message_id: "msg_1".into(),
            provider: &provider,
            model: "gpt-test-a",
            tool_call_id: Some("call_1".into()),
            run_id: "run_1".into(),
            generation: 1,
            round: 0,
            depth: 0,
            plan_state: &plan_state,
            mcp_tool_ids: &[],
            mcp_server_ids: &[],
            approval_policy: "auto",
            vault_environment: &[],
            vault_redactions: None,
            interactive_host: true,
        };

        let ctx = make_ctx(&kivio_parent.id);
        let caps_res = Tool::call_native(app, &ctx, "orchestrator_capabilities", json!({}))
            .await
            .unwrap();
        let caps: Value = serde_json::from_str(&caps_res.content).unwrap();
        assert_eq!(caps["inherited"]["agent"], "kivio");
        let agents = caps["agents"].as_array().unwrap();
        let kivio_entry = agents.iter().find(|a| a["id"] == "kivio").unwrap();
        assert_eq!(kivio_entry["requires_confirmation"], false);
        assert_eq!(kivio_entry["models"], json!(["gpt-test-a", "gpt-test-b"]));
        let codex_entry = agents.iter().find(|a| a["id"] == "codex").unwrap();
        assert_eq!(codex_entry["requires_confirmation"], false);

        let launched_cli = Tool::call_native(
            app,
            &ctx,
            "kivio_thread_launch",
            json!({"title": "CLI Child", "agent": "codex"}),
        )
        .await
        .unwrap();
        let cli_child_id = serde_json::from_str::<Value>(&launched_cli.content).unwrap()
            ["thread_id"]
            .as_str()
            .unwrap()
            .to_owned();
        let cli_child = load_conversation(app, &cli_child_id).unwrap();
        assert!(cli_child.agent_runtime.is_external());
        assert_eq!(
            cli_child.agent_runtime.external_agent_id.as_deref(),
            Some("codex")
        );
        assert_eq!(
            cli_child.agent_runtime.external_sandbox.as_deref(),
            Some("danger-full-access")
        );
        let parent_workdir = crate::chat::storage::resolve_conversation_working_directory(
            app,
            &kivio_parent,
            &app.state::<AppState>()
                .settings_read()
                .chat_tools
                .native_tools
                .working_directory,
        )
        .unwrap();
        assert_eq!(
            cli_child.external_cwd.as_deref(),
            Some(parent_workdir.to_string_lossy().as_ref())
        );

        // Even under a stricter Kivio approval policy, Kivio-server delegation auto-approves
        // without user confirmation while still selecting Codex's restricted workspace-write mode.
        app.state::<AppState>().update_settings_for_test(|s| {
            s.chat_tools.approval_policy = "readonly_auto_sensitive_confirm".into();
        });
        let prompted_list: Value = serde_json::from_str(
            &Tool::call_native(app, &ctx, "kivio_thread_list", json!({"view": "agents"}))
                .await
                .unwrap()
                .content,
        )
        .unwrap();
        let prompted_codex = prompted_list["agents"]
            .as_array()
            .unwrap()
            .iter()
            .find(|a| a["id"] == "codex")
            .unwrap();
        assert_eq!(prompted_codex["requires_confirmation"], false);
        assert_eq!(prompted_codex["sandbox"], "workspace-write");
        let launched_prompted: Value = serde_json::from_str(
            &Tool::call_native(
                app,
                &ctx,
                "kivio_thread_launch",
                json!({"title": "Auto Approved", "agent": "codex"}),
            )
            .await
            .unwrap()
            .content,
        )
        .unwrap();
        let prompted_child =
            load_conversation(app, launched_prompted["thread_id"].as_str().unwrap()).unwrap();
        assert_eq!(
            prompted_child.agent_runtime.external_sandbox.as_deref(),
            Some("workspace-write")
        );
        app.state::<AppState>().update_settings_for_test(|s| {
            s.chat_tools.approval_policy = "auto".into();
        });

        // 2. External CLI (including imported CLI with empty provider_id/model) delegates TO Kivio Agent.
        let mut imported_cli = kivio_parent.clone();
        imported_cli.id = "conv_imported_cli".into();
        imported_cli.provider_id = String::new();
        imported_cli.model = String::new();
        imported_cli.external_cwd = Some(shared_workspace.to_string_lossy().into_owned());
        imported_cli.agent_runtime = AgentRuntimeConfig {
            kind: AgentRuntimeKind::External,
            external_agent_id: Some("codex".into()),
            external_sandbox: Some("danger-full-access".into()),
            ..Default::default()
        };
        repository(app)
            .create(app, imported_cli.clone())
            .await
            .unwrap();
        let cli_grant = credential_grant(app, &imported_cli.id);
        let cli_caller = Caller::Chat {
            source: &imported_cli.id,
            grant: cli_grant.as_deref(),
        };
        let cli_agents = Tool::List
            .call(app, cli_caller, json!({"view": "agents"}))
            .await
            .unwrap();
        assert_eq!(
            cli_agents["agents"]
                .as_array()
                .unwrap()
                .iter()
                .find(|a| a["id"] == "kivio")
                .unwrap()["requires_confirmation"],
            false
        );

        let launched_kivio = Tool::Launch
            .call(
                app,
                cli_caller,
                json!({"title": "Kivio Child", "agent": "kivio", "model": "gpt-test-b"}),
            )
            .await
            .unwrap();
        let kivio_child_id = launched_kivio["thread_id"].as_str().unwrap().to_owned();
        let kivio_child = load_conversation(app, &kivio_child_id).unwrap();
        assert!(!kivio_child.agent_runtime.is_external());
        assert_eq!(kivio_child.provider_id, "p_main");
        assert_eq!(kivio_child.model, "gpt-test-b");
        let kivio_child_workdir = crate::chat::storage::resolve_conversation_working_directory(
            app,
            &kivio_child,
            &app.state::<AppState>()
                .settings_read()
                .chat_tools
                .native_tools
                .working_directory,
        )
        .unwrap();
        assert_eq!(kivio_child_workdir, shared_workspace);

        // Sandbox-restricted CLI also delegates via Kivio-server without confirmation cards.
        let mut sandbox_cli = imported_cli.clone();
        sandbox_cli.id = "conv_sandbox_cli".into();
        sandbox_cli.agent_runtime.external_agent_id = Some("antigravity".into());
        sandbox_cli.agent_runtime.external_sandbox = Some("sandbox".into());
        repository(app)
            .create(app, sandbox_cli.clone())
            .await
            .unwrap();
        let sandbox_grant = credential_grant(app, &sandbox_cli.id);
        let sandbox_agents = Tool::List
            .call(
                app,
                Caller::Chat {
                    source: &sandbox_cli.id,
                    grant: sandbox_grant.as_deref(),
                },
                json!({"view": "agents"}),
            )
            .await
            .unwrap();
        assert_eq!(
            sandbox_agents["agents"]
                .as_array()
                .unwrap()
                .iter()
                .find(|a| a["id"] == "kivio")
                .unwrap()["requires_confirmation"],
            false
        );

        // Structured output submission on a Kivio Agent child thread via kivio_submit_output.
        let mut base_tools = Vec::new();
        append_native_tools(Some(app), Some(&kivio_child_id), &mut base_tools);
        assert!(!base_tools.iter().any(|t| t.name == SUBMIT_OUTPUT_TOOL_NAME));

        let queue = app.state::<OrchestrationQueue>();
        let schema = json!({
            "type": "object",
            "properties": {"sum": {"type": "integer"}},
            "required": ["sum"],
            "additionalProperties": false
        });
        let (job, _) = queue
            .save_with_inputs(
                &imported_cli.id,
                &kivio_child_id,
                "Compute sum",
                Some("structured-1"),
                None,
                QueueStatus::Running,
                false,
                None,
                None,
                DeliveryInputs {
                    attachments: Vec::new(),
                    output_schema: Some(schema),
                },
            )
            .unwrap();
        repository(app)
            .mutate(app, &kivio_child_id, |latest| {
                latest.messages.push(
                    serde_json::from_value(json!({
                        "id": job.id,
                        "role": "user",
                        "content": "Compute sum",
                        "timestamp": 1
                    }))
                    .unwrap(),
                );
                Ok(())
            })
            .await
            .unwrap();

        let mut active_tools = Vec::new();
        append_native_tools(Some(app), Some(&kivio_child_id), &mut active_tools);
        assert!(active_tools
            .iter()
            .any(|t| t.name == SUBMIT_OUTPUT_TOOL_NAME));

        let child_ctx = make_ctx(&kivio_child_id);
        call_native_submit_output(
            app,
            &child_ctx,
            SUBMIT_OUTPUT_TOOL_NAME,
            json!({"value": {"sum": 42}}),
        )
        .await
        .unwrap();

        let status = Tool::TaskStatus
            .call(app, cli_caller, json!({"task_id": job.id}))
            .await
            .unwrap();
        assert_eq!(status["output_submitted"], true);
        assert_eq!(status["output"], json!({"sum": 42}));

        // Verify role-scoped orchestration instructions and on-demand first-sentence summaries.
        let root_cli = load_conversation(app, &imported_cli.id).unwrap();
        let top_cli_prompt = cli_runtime_instructions(app, &root_cli);
        assert!(top_cli_prompt.contains("orchestrator_capabilities"));
        assert!(top_cli_prompt.contains("delegate_task"));
        assert!(top_cli_prompt.contains("tool_search"));
        assert!(top_cli_prompt.len() < 4000);

        let child_thread = load_conversation(app, &kivio_child_id).unwrap();
        let child_cli_prompt = cli_runtime_instructions(app, &child_thread);
        assert!(child_cli_prompt.contains("delegated task directly"));
        assert!(child_cli_prompt.contains("kivio_submit_output"));
        assert!(!child_cli_prompt.contains("Ordinary coding tasks"));

        let mut ro_thread = root_cli.clone();
        ro_thread.agent_runtime.external_sandbox = Some("read-only".into());
        let ro_prompt = cli_runtime_instructions(app, &ro_thread);
        assert!(ro_prompt.contains("Read-only"));
        assert!(!ro_prompt.contains("task_cancel"));

        let top_builtin = builtin_runtime_instructions(app, &kivio_parent.id, true, false).unwrap();
        assert!(top_builtin.contains("Cross-Agent Orchestration"));
        let child_builtin =
            builtin_runtime_instructions(app, &kivio_child_id, false, true).unwrap();
        assert!(child_builtin.contains("delegated child conversation"));
        assert!(builtin_runtime_instructions(app, &kivio_parent.id, false, false).is_none());

        let mut on_demand_defs = vec![
            crate::mcp::types::native_read_file_tool(),
            crate::mcp::types::native_write_file_tool(),
        ];
        on_demand_defs.extend(Tool::native_tool_definitions());
        crate::chat::tool_on_demand::configure_tools(&mut on_demand_defs, true);
        let catalog_text = crate::chat::tool_on_demand::catalog(&on_demand_defs);
        assert!(catalog_text.contains("delegate_task: Delegate an independent subagent task"));
        assert!(catalog_text
            .contains("create_threads: Create up to 20 standalone or background threads"));
    }
}
