//! Application coordinator for `action.agent` nodes.
//! Auto-approves tools (unattended schedule/hotkey cannot prompt). Built-in
//! and Chat runs do not write a sidebar conversation (`auto_{id}` workspace
//! only). External CLI needs a `conv_` session, so it uses an archived
//! `conv_auto_{id}` conversation that stays off the default sidebar.
use crate::chat::session_policy::{
    run_session as run_agent_loop, ApplicationRunConfig as AgentRunConfig,
};
use crate::chat::tool_runtime::{ToolDispatcher as ToolExecutor, ToolExecutionContext};

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::Mutex;

use serde_json::Value;
use tauri::{AppHandle, Manager};

use crate::chat::agent::{AgentHost, AgentHostFuture, AgentRunEntry, ToolExecutorFuture};
use crate::chat::agent_preparation::{available_builtin_tool_names, build_chat_prompt};
use crate::chat::ask_user::{AskUserPromptPayload, AskUserResponseResult};
use crate::chat::types::{
    AgentPlanState, AgentRuntimeConfig, AgentRuntimeKind, AgentTodoState, ChatMessage,
    Conversation, ConversationContextState, WebSearchMode,
};
use crate::mcp::ChatToolDefinition;
use crate::skills;
use crate::state::AppState;

use super::types::{AgentNodeRequest, BotNodeRequest, NodeOutput};
use super::workspace;

pub(crate) fn begin_run(app: &AppHandle, automation_id: &str, run_id: &str) -> Result<(), String> {
    app.state::<AppState>()
        .automation_runs
        .begin(automation_id, run_id)
        .map_err(|error| error.to_string())
}

pub(crate) fn finish_run_slot(app: &AppHandle, automation_id: &str, run_id: &str) {
    app.state::<AppState>()
        .automation_runs
        .finish(automation_id, run_id);
}

pub(crate) fn active_automation_ids(app: &AppHandle) -> Vec<String> {
    app.state::<AppState>()
        .automation_runs
        .active_automation_ids()
}

pub(crate) fn automation_runs_empty(app: &AppHandle) -> bool {
    app.state::<AppState>().automation_runs.is_empty()
}

pub(crate) fn mark_run_cancelled(app: &AppHandle, automation_id: &str) -> bool {
    app.state::<AppState>()
        .automation_runs
        .mark_cancelled(automation_id)
        .is_some()
}

pub(crate) fn is_run_cancelled(app: &AppHandle, run_id: &str) -> bool {
    app.state::<AppState>().automation_runs.is_cancelled(run_id)
}

trait ChatCancelPort {
    fn cancel_generation(&self, conversation_id: &str);
}

trait AutomationActivityPort {
    fn chat_generation_active(&self, conversation_id: &str, generation: u64) -> bool;
    fn automation_run_active(&self, automation_id: &str, run_id: &str) -> bool;
}

impl AutomationActivityPort for AppState {
    fn chat_generation_active(&self, conversation_id: &str, generation: u64) -> bool {
        self.chat_runtime()
            .is_generation_active(conversation_id, generation)
    }

    fn automation_run_active(&self, automation_id: &str, run_id: &str) -> bool {
        self.automation_runs.is_active(automation_id, run_id)
    }
}

fn chat_owner_active_with(
    port: &dyn AutomationActivityPort,
    chat_generation: Option<(&str, u64)>,
) -> bool {
    chat_generation
        .map(|(conversation_id, generation)| {
            port.chat_generation_active(conversation_id, generation)
        })
        .unwrap_or(true)
}

pub(crate) fn chat_owner_active(app: &AppHandle, chat_generation: Option<(&str, u64)>) -> bool {
    let state = app.state::<AppState>();
    chat_owner_active_with(&*state, chat_generation)
}

pub(crate) fn automation_run_active(app: &AppHandle, automation_id: &str, run_id: &str) -> bool {
    let state = app.state::<AppState>();
    automation_run_active_with(&*state, automation_id, run_id)
}

fn automation_run_active_with(
    port: &dyn AutomationActivityPort,
    automation_id: &str,
    run_id: &str,
) -> bool {
    port.automation_run_active(automation_id, run_id)
}

impl ChatCancelPort for AppState {
    fn cancel_generation(&self, conversation_id: &str) {
        self.cancel_chat_generation(conversation_id);
    }
}

fn cancel_agent_generations_with(
    port: &dyn ChatCancelPort,
    automation_id: &str,
    agent_node_ids: impl IntoIterator<Item = String>,
) {
    port.cancel_generation(&workspace::conversation_id(automation_id));
    port.cancel_generation(&workspace::external_conversation_id(automation_id, ""));
    for node_id in agent_node_ids {
        port.cancel_generation(&workspace::external_conversation_id(
            automation_id,
            &node_id,
        ));
    }
}

pub(crate) fn cancel_agent_generations(
    app: &AppHandle,
    automation_id: &str,
    agent_node_ids: impl IntoIterator<Item = String>,
) {
    let state = app.state::<AppState>();
    cancel_agent_generations_with(&*state, automation_id, agent_node_ids);
}

pub(crate) fn cancel_bot_agent_generations(
    app: &AppHandle,
    automation_id: &str,
    bot_ids: impl IntoIterator<Item = String>,
) {
    let state = app.state::<AppState>();
    let bots_svc = crate::bots::try_service(app);
    for raw_id in bot_ids {
        state.cancel_chat_generation(&workspace::bot_conversation_id(automation_id, &raw_id));
        if let Some(bots) = bots_svc.as_ref() {
            if let Some(resolved) = bots.store.find_bot_by_name_or_id(&raw_id) {
                if resolved.id != raw_id {
                    state.cancel_chat_generation(&workspace::bot_conversation_id(
                        automation_id,
                        &resolved.id,
                    ));
                }
            }
        }
    }
}

pub(crate) fn cleanup_deleted_automation(
    app: &AppHandle,
    automation_id: &str,
    agent_node_ids: Vec<String>,
) {
    let working_dir = automation_working_directory(app);
    workspace::remove_workbench_dir(&working_dir, automation_id);

    let mut conv_ids = vec![workspace::external_conversation_id(automation_id, "")];
    for node_id in agent_node_ids {
        let cid = workspace::external_conversation_id(automation_id, &node_id);
        if !conv_ids.contains(&cid) {
            conv_ids.push(cid);
        }
    }
    let app_handle = app.clone();
    tauri::async_runtime::spawn(async move {
        let state = app_handle.state::<AppState>();
        let repo = crate::chat::repository::repository(&app_handle);
        for cid in conv_ids {
            state.cancel_chat_generation(&cid);
            let _ = state
                .external_live_sessions()
                .retire_conversation(&cid)
                .await;
            crate::external_agents::session::clear_live_handle(&app_handle, &cid);
            let _ = repo.delete(&app_handle, &cid).await;
        }
    });
}

pub(crate) fn settings_language(app: &AppHandle) -> String {
    app.state::<AppState>()
        .settings_read()
        .settings_language
        .clone()
        .unwrap_or_else(|| "zh".to_string())
}

pub(crate) fn automation_working_directory(app: &AppHandle) -> String {
    app.state::<AppState>()
        .settings_read()
        .chat_tools
        .native_tools
        .working_directory
        .clone()
}

pub(crate) fn http_client(app: &AppHandle) -> reqwest::Client {
    app.state::<AppState>().http()
}

pub(crate) async fn run_captured_command(
    app: &AppHandle,
    command: &str,
    cwd: std::path::PathBuf,
    timeout_ms: u64,
) -> Result<crate::native_tools::CapturedCommand, String> {
    let state = app.state::<AppState>();
    crate::native_tools::run_captured_command(command, cwd, timeout_ms, Some(&*state)).await
}

#[derive(Default)]
struct WorkflowAgentEvents {
    text: Mutex<String>,
}

fn apply_workflow_event(text: &mut String, event: &crate::chat::agent::events::AgentEvent<'_>) {
    use crate::chat::agent::events::AgentEventKind;
    match &event.kind {
        AgentEventKind::Content { delta, .. } => text.push_str(delta),
        AgentEventKind::AttemptDiscarded { text_chars, .. } => {
            crate::chat::protocol::truncate_stream_tail(text, *text_chars);
        }
        _ => {}
    }
}

impl crate::chat::agent::events::AgentEventSink for WorkflowAgentEvents {
    fn on_event(
        &self,
        event: &crate::chat::agent::events::AgentEvent<'_>,
    ) -> crate::chat::agent::events::EventDelivery {
        if let Ok(mut text) = self.text.lock() {
            apply_workflow_event(&mut text, event);
        }
        crate::chat::agent::events::EventDelivery::Accepted
    }
}

struct WorkflowAgentHost;

impl AgentHost for WorkflowAgentHost {}

impl crate::chat::tool_runtime::ApplicationHost for WorkflowAgentHost {
    fn request_tool_approval<'a>(
        &'a self,
        ctx: &'a crate::chat::tool_runtime::ToolExecutionContext<'a>,
        _record: &'a crate::chat::agent::content::AgentToolCall,
    ) -> AgentHostFuture<'a, bool> {
        Box::pin(async move { ctx.bot_tools.is_none() })
    }

    fn request_session_consent<'a>(
        &'a self,
        ctx: &'a crate::chat::tool_runtime::ToolExecutionContext<'a>,
    ) -> AgentHostFuture<'a, bool> {
        Box::pin(async move { ctx.bot_tools.is_none() })
    }

    fn request_user_response<'a>(
        &'a self,
        _ctx: &'a crate::chat::tool_runtime::ToolExecutionContext<'a>,
        _record: &'a crate::chat::agent::content::AgentToolCall,
        _prompt: AskUserPromptPayload,
    ) -> AgentHostFuture<'a, AskUserResponseResult> {
        Box::pin(async {
            AskUserResponseResult {
                phase: "cancelled".to_string(),
                answers: HashMap::new(),
            }
        })
    }
}

struct WorkflowToolExecutor {
    app: AppHandle,
    skills: skills::SkillRunContext,
}

impl ToolExecutor for WorkflowToolExecutor {
    fn call<'a>(
        &'a self,
        progress: &'a crate::chat::agent::execute::ToolProgress,
        ctx: &'a ToolExecutionContext<'a>,
        tool: &'a ChatToolDefinition,
        arguments: Value,
    ) -> ToolExecutorFuture<'a> {
        Box::pin(async move {
            let result_arguments = arguments.clone();
            let output: crate::mcp::types::McpToolCallResult = async {
                let native_ctx =
                    crate::mcp::registry::NativeToolContext::from_execution(ctx, progress);
                crate::mcp::registry::call_tool(
                    &self.app,
                    &self.app.state::<AppState>(),
                    tool,
                    arguments,
                    Some(&self.skills),
                    Some(native_ctx),
                )
                .await
            }
            .await?;
            crate::chat::tool_output::prepare(
                &self.app,
                ctx.tool_conversation_id,
                ctx.message_id,
                tool,
                &result_arguments,
                output,
                ctx.vault_redactions,
            )
            .await
        })
    }
}

struct BotBuiltinRunContext<'a> {
    bot: &'a crate::bots::types::Bot,
    provider_id: &'a str,
    model: &'a str,
    thinking_level: Option<&'a str>,
    home_dir: &'a Path,
}

struct BotExternalRunContext<'a> {
    bot: &'a crate::bots::types::Bot,
    runtime: &'a AgentRuntimeConfig,
    home_dir: &'a Path,
}

pub(crate) async fn run_bot_node(
    app: &AppHandle,
    request: BotNodeRequest,
) -> Result<NodeOutput, String> {
    let prompt = request.prompt.trim();
    if prompt.is_empty() {
        return Err("Bot prompt is empty".to_string());
    }
    if is_run_cancelled(app, &request.run_id) {
        return Err("cancelled".to_string());
    }
    let bots = crate::bots::try_service(app).ok_or_else(|| "Bots 服务尚未初始化".to_string())?;
    let bot_ref = request.bot_id.trim();
    let bot = bots
        .store
        .get_bot(bot_ref)
        .ok()
        .or_else(|| bots.store.find_bot_by_name_or_id(bot_ref))
        .ok_or_else(|| format!("找不到数字员工「{bot_ref}」"))?;
    if bot.paused {
        return Err(format!(
            "数字员工「{}」当前已暂停，跳过本次自动化执行",
            bot.name
        ));
    }

    let mode = match request.mode.trim() {
        "" => "inline",
        other => other,
    };
    match mode {
        "inline" => {
            run_agent_node(
                app,
                AgentNodeRequest {
                    automation_id: request.automation_id,
                    run_id: request.run_id,
                    node_id: request.node_id,
                    spec: serde_json::json!({
                        "runtimeKind": "bot",
                        "botId": bot.id,
                        "prompt": prompt,
                    }),
                },
            )
            .await
        }
        "handoff" => {
            let auto_name = request.automation_name.trim();
            let subject = request
                .subject
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| {
                    if auto_name.is_empty() {
                        "自动化流程移交".to_string()
                    } else {
                        format!("自动化移交 · {auto_name}")
                    }
                });
            let from_label = if auto_name.is_empty() {
                "自动化流程".to_string()
            } else {
                format!("自动化 · {auto_name}")
            };
            let from_conversation_id = crate::bots::peer::automation_handoff_origin(
                &request.automation_id,
                &request.run_id,
            );
            let receipt = crate::bots::peer::dispatch_peer_send(
                app,
                &bots.store,
                crate::bots::peer::PeerSendArgs {
                    from_bot_id: None,
                    from_label: Some(from_label),
                    from_conversation_id,
                    triggering_message_id: None,
                    to_target: bot.id.clone(),
                    purpose: "handoff".to_string(),
                    subject,
                    body: prompt.to_string(),
                    destination: if request.new_topic {
                        crate::bots::routing::SendDestination::NewTopic
                    } else {
                        crate::bots::routing::SendDestination::Home
                    },
                },
            )
            .await?;
            crate::bots::emit_changed(app);
            let json_val = serde_json::to_value(&receipt).unwrap_or_else(|_| {
                serde_json::json!({
                    "status": receipt.status,
                    "toBotId": receipt.to_bot_id,
                    "toBotName": receipt.to_bot_name,
                })
            });
            Ok(NodeOutput::with_json(receipt.note, json_val))
        }
        other => Err(format!("Unsupported Bot node mode: {other}")),
    }
}

pub(crate) async fn run_agent_node(
    app: &AppHandle,
    request: AgentNodeRequest,
) -> Result<NodeOutput, String> {
    let spec = AgentSpec::from_json(&request.spec);
    let prompt = spec.prompt.trim();
    if prompt.is_empty() {
        return Err("Agent prompt is empty".to_string());
    }
    if spec.is_bot_runtime {
        let bot_id = spec
            .bot_id
            .as_deref()
            .ok_or_else(|| "Select a Bot on the Agent runtime slot".to_string())?;
        let bots =
            crate::bots::try_service(app).ok_or_else(|| "Bots 服务尚未初始化".to_string())?;
        let bot = bots
            .store
            .get_bot(bot_id)
            .ok()
            .or_else(|| bots.store.find_bot_by_name_or_id(bot_id))
            .ok_or_else(|| format!("找不到数字员工「{}」", bot_id.trim()))?;
        if bot.paused {
            return Err(format!(
                "数字员工「{}」当前已暂停，跳过本次自动化执行",
                bot.name
            ));
        }
        let (bot_runtime, bot_provider, bot_model, bot_thinking) =
            crate::bots::resolve_effective_bot_runtime_and_model(app, &bot);
        let activity_id = if bot_runtime.is_external() {
            workspace::external_conversation_id(&request.automation_id, &request.node_id)
        } else {
            workspace::bot_conversation_id(&request.automation_id, &bot.id)
        };
        let _bot_activity = bots.begin_activity(&bot.id, &activity_id)?;
        let bot_home = bots.store.bot_home_dir(&bot);
        if bot_runtime.is_external() {
            return run_external_agent_node(
                app,
                &request.automation_id,
                &request.run_id,
                &request.node_id,
                &spec,
                Some(BotExternalRunContext {
                    bot: &bot,
                    runtime: &bot_runtime,
                    home_dir: &bot_home,
                }),
            )
            .await;
        }
        return run_builtin_agent_node(
            app,
            &request.automation_id,
            &request.run_id,
            prompt,
            &spec,
            Some(BotBuiltinRunContext {
                bot: &bot,
                provider_id: &bot_provider,
                model: &bot_model,
                thinking_level: bot_thinking.as_deref(),
                home_dir: &bot_home,
            }),
        )
        .await;
    }
    if spec.runtime_kind == AgentRuntimeKind::External {
        return run_external_agent_node(
            app,
            &request.automation_id,
            &request.run_id,
            &request.node_id,
            &spec,
            None,
        )
        .await;
    }
    run_builtin_agent_node(
        app,
        &request.automation_id,
        &request.run_id,
        prompt,
        &spec,
        None,
    )
    .await
}

struct AgentSpec {
    prompt: String,
    runtime_kind: AgentRuntimeKind,
    is_bot_runtime: bool,
    bot_id: Option<String>,
    external_agent_id: Option<String>,
    external_model: Option<String>,
    provider_id: Option<String>,
    model: Option<String>,
    tool_ids: Vec<String>,
    skill_ids: Vec<String>,
}

impl AgentSpec {
    fn from_json(value: &serde_json::Value) -> Self {
        let str_field = |key: &str| {
            value
                .get(key)
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        };
        let mut skill_ids = json_string_list(value.get("skillIds"));
        if let Some(legacy) = str_field("skillId") {
            if !skill_ids.iter().any(|id| id == &legacy) {
                skill_ids.insert(0, legacy);
            }
        }
        let raw_kind = str_field("runtimeKind");
        let is_bot_runtime = raw_kind.as_deref() == Some("bot");
        let runtime_kind = match raw_kind.as_deref() {
            Some("chat") => AgentRuntimeKind::Chat,
            Some("external") => AgentRuntimeKind::External,
            _ => AgentRuntimeKind::Builtin,
        };
        Self {
            prompt: value
                .get("prompt")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string(),
            runtime_kind,
            is_bot_runtime,
            bot_id: str_field("botId"),
            external_agent_id: str_field("externalAgentId"),
            external_model: str_field("externalModel"),
            provider_id: str_field("providerId"),
            model: str_field("model"),
            tool_ids: json_string_list(value.get("toolIds")),
            skill_ids,
        }
    }
}

fn json_string_list(value: Option<&serde_json::Value>) -> Vec<String> {
    let Some(serde_json::Value::Array(items)) = value else {
        return Vec::new();
    };
    let mut seen = HashSet::new();
    let mut ids = Vec::new();
    for item in items {
        let Some(id) = item.as_str().map(str::trim).filter(|s| !s.is_empty()) else {
            continue;
        };
        if seen.insert(id.to_string()) {
            ids.push(id.to_string());
        }
    }
    ids
}

async fn run_builtin_agent_node(
    app: &AppHandle,
    automation_id: &str,
    run_id: &str,
    prompt: &str,
    spec: &AgentSpec,
    bot_ctx: Option<BotBuiltinRunContext<'_>>,
) -> Result<NodeOutput, String> {
    let state = app.state::<AppState>();
    let state: &AppState = &state;
    let settings = state.settings_read().clone();
    let (provider_id, model) = if let Some(ctx) = bot_ctx.as_ref() {
        (ctx.provider_id.to_string(), ctx.model.to_string())
    } else {
        resolve_kivio_model(&settings, spec)?
    };
    let provider = settings
        .get_provider(&provider_id)
        .filter(|p| p.enabled && p.authentication_ready())
        .cloned()
        .ok_or_else(|| {
            "Configure a chat provider and model in Settings before running an Agent step"
                .to_string()
        })?;

    let conversation_id = if let Some(ctx) = bot_ctx.as_ref() {
        workspace::bot_conversation_id(automation_id, &ctx.bot.id)
    } else {
        workspace::conversation_id(automation_id)
    };
    state
        .chat_interactions()
        .grant_session_consent(&conversation_id);
    struct GenerationGuard<'a> {
        runtime: &'a crate::chat::runtime_state::ChatRuntimeState,
        conversation_id: String,
        generation: u64,
    }
    impl Drop for GenerationGuard<'_> {
        fn drop(&mut self) {
            self.runtime
                .end_generation(&self.conversation_id, self.generation);
        }
    }
    let generation = state.chat_runtime().begin_generation(&conversation_id);
    let _generation_guard = GenerationGuard {
        runtime: state.chat_runtime(),
        conversation_id: conversation_id.clone(),
        generation,
    };
    let message_id = format!("auto-msg-{run_id}");

    let catalog = crate::mcp::registry::list_enabled_tool_catalog(app, state).await;
    let mut tools = catalog.tools;
    let bot_kb_ids: &[String] = bot_ctx
        .as_ref()
        .map(|ctx| ctx.bot.knowledge_base_ids.as_slice())
        .unwrap_or(&[]);
    crate::chat::commands::apply_knowledge_base_tool_filter(&mut tools, bot_kb_ids);
    let is_chat = bot_ctx.is_none() && spec.runtime_kind == AgentRuntimeKind::Chat;
    if is_chat {
        crate::chat::commands::apply_chat_mode_tool_filter(
            &mut tools,
            true,
            &settings.chat.chat_mode,
        );
    }
    crate::bots::tools::append_tools(app, &conversation_id, is_chat, &mut tools);
    apply_agent_tool_whitelist(&mut tools, &spec.tool_ids, bot_ctx.is_some())?;
    strip_workflow_forbidden_tools(&mut tools);
    if !is_chat {
        ensure_skill_activate_tool(&mut tools);
    }
    crate::chat::tool_on_demand::configure_tools(&mut tools, settings.chat_tools.tools_on_demand);
    let builtin_names = available_builtin_tool_names(&tools);

    let workdir = if let Some(ctx) = bot_ctx.as_ref() {
        Some(ctx.home_dir.to_path_buf())
    } else {
        workspace::workbench_dir(
            &settings.chat_tools.native_tools.working_directory,
            automation_id,
        )
    };
    let workdir_str = workdir.as_ref().map(|p| p.to_string_lossy().into_owned());
    let registry = state
        .chat_runtime()
        .skill_registry(
            app,
            &conversation_id,
            &settings.chat_tools.skill_scan_paths,
            workdir.as_deref(),
            false,
        )
        .await?;
    let catalog = registry.clone();
    let selected = spec.skill_ids.clone();
    let loaded =
        tauri::async_runtime::spawn_blocking(move || skills::read_selected(&catalog, &selected))
            .await
            .map_err(|e| e.to_string())??;
    let active_skill_id = spec.skill_ids.first().map(|id| id.as_str());
    let active_skill_detail = active_skill_id
        .and_then(|id| loaded.find(id))
        .map(|record| skills::SkillDetail {
            meta: record.meta.clone(),
            body: record.body.clone(),
        });

    let mut effective_chat_tools = settings.chat_tools.clone();
    effective_chat_tools.approval_policy = "auto".to_string();
    let tools_available = !tools.is_empty();
    let language = settings
        .settings_language
        .clone()
        .unwrap_or_else(|| "zh".to_string());
    let custom_system_prompt = settings.chat.system_prompt.clone();
    let bot_standing_prompt = bot_ctx.as_ref().and_then(|ctx| {
        let bots = crate::bots::try_service(app)?;
        let global_l1 = settings
            .chat_memory
            .enabled
            .then(|| crate::chat::memory::l1_prompt_block(app).ok().flatten())
            .flatten();
        let mounted_kbs = crate::bots::resolve_mounted_knowledge_bases(app, bot_kb_ids);
        Some(crate::bots::runtime::build_bot_headless_instructions(
            &bots.store,
            ctx.bot,
            global_l1.as_deref(),
            &mounted_kbs,
            &crate::bots::vault::prompt_handles(app, &ctx.bot.id),
        ))
    });
    let kb_prompt = crate::chat::knowledge_base::mount_system_prompt(app, bot_kb_ids, false);
    let additional_directories: [crate::chat::types::AdditionalDirectory; 0] = [];
    let mut system_prompt = build_chat_prompt(
        &language,
        false,
        true,
        &registry,
        &effective_chat_tools,
        tools_available,
        &builtin_names,
        active_skill_id,
        active_skill_detail.as_ref(),
        None,
        bot_standing_prompt.as_deref(),
        &custom_system_prompt,
        is_chat,
        None,
        None,
        None,
        None,
        workdir_str.as_deref(),
        kb_prompt.as_deref(),
        &additional_directories,
    );
    if bot_ctx.is_none() {
        if let Some(bots) = crate::bots::try_service(app) {
            if let Some(roster) =
                crate::bots::runtime::build_ordinary_chat_bots_context(&bots.store, Some(prompt))
            {
                system_prompt.context.push_str("\n\n");
                system_prompt.context.push_str(&roster);
            }
        }
    }
    crate::chat::tool_on_demand::update_prompt(&mut system_prompt.context, &tools);
    if let Some(extra) = extra_loaded_skill_bodies(&loaded, &spec.skill_ids) {
        system_prompt.context.push_str("\n\n");
        system_prompt.context.push_str(&extra);
    }

    let runtime_messages = vec![
        serde_json::json!({ "role": "system", "content": system_prompt.system }),
        serde_json::json!({ "role": "user", "content": prompt }),
    ];

    let host = std::sync::Arc::new(WorkflowAgentHost);
    let events = WorkflowAgentEvents::default();
    let executor = std::sync::Arc::new(WorkflowToolExecutor {
        app: app.clone(),
        skills: skills::for_run(registry.clone()),
    });
    let retry_attempts = if settings.retry_enabled {
        settings.retry_attempts as usize
    } else {
        1
    };
    let max_output_tokens = settings.chat.max_output_tokens;
    let web_search_mode = WebSearchMode::resolve(None, &settings);
    let (mcp_tool_ids, mcp_server_ids) = crate::mcp::registry::mcp_grants(
        &tools,
        &settings,
        if is_chat && !settings.chat.chat_mode.mcp_read_only {
            Some(&[])
        } else {
            None
        },
    );

    let config = AgentRunConfig {
        state,
        provider_runtime: None,
        todo_state: Default::default(),
        conversation_id: conversation_id.clone(),
        tool_conversation_id: conversation_id.clone(),
        depth: 0,
        interactive_host: false,
        run_id: format!("auto-run-{run_id}"),
        message_id,
        generation,
        provider,
        model,
        history: crate::chat::agent::history::import_history(runtime_messages).into(),
        runtime_context: Some(system_prompt.context.clone()),
        bot_turn_context: None,
        request_projection: None,
        tools,
        blocked_tool_calls: Vec::new(),
        plan_state: Default::default(),
        mcp_tool_ids,
        mcp_server_ids,
        settings,
        effective_chat_tools,
        bot_tools: crate::chat::tool_runtime::BotToolScope::for_conversation(
            app,
            bot_ctx.as_ref().map(|ctx| ctx.bot.id.as_str()),
        ),
        language,
        thinking_enabled: true,
        thinking_level: bot_ctx
            .as_ref()
            .and_then(|c| c.thinking_level.map(str::to_string)),
        web_search_mode,
        max_output_tokens,
        retry_attempts,
        provider_tools_fallback_prompt: system_prompt,
        initial_cache_usage: None,
        initial_anchor_total_tokens: None,
        initial_anchor_trailing_estimate: 0,
    };

    let control = crate::chat::runtime_state::ChatRunControl::new(
        state.chat_runtime(),
        &conversation_id,
        generation,
    );
    let run_id = config.run_id.clone();
    let message_id = config.message_id.clone();
    let handle = crate::chat::agent::control::AgentRunHandle::new(
        crate::chat::agent::events::AgentRunIdentity {
            conversation_id: &conversation_id,
            run_id: &run_id,
            message_id: &message_id,
            generation,
        },
        std::sync::Arc::new(control),
    );
    if let Some(ctx) = bot_ctx.as_ref() {
        crate::bots::runtime::on_bot_turn_started(app, &ctx.bot.id, &conversation_id);
    }
    let outcome = run_agent_loop(Box::new(config), host, executor, &events, handle).await;
    if let Some(ctx) = bot_ctx.as_ref() {
        if let Some(bots) = crate::bots::try_service(app) {
            let _ = bots
                .memory_turns
                .finish_turn_guard(&bots.store, &ctx.bot.id, &conversation_id);
            crate::bots::emit_changed(app);
        }
    }
    drop(_generation_guard);
    let fallback = events
        .text
        .lock()
        .ok()
        .map(|text| text.clone())
        .unwrap_or_default();
    builtin_agent_node_output(outcome.map_err(|error| error.to_string()), fallback)
}

fn builtin_agent_node_output(
    outcome: Result<crate::chat::session_policy::ApplicationRunResult, String>,
    fallback_text: String,
) -> Result<NodeOutput, String> {
    let result = outcome?;
    let text = if result.content.trim().is_empty() {
        fallback_text
    } else {
        result.content
    };
    if text.trim().is_empty() {
        Err("Agent returned an empty response".to_string())
    } else {
        Ok(NodeOutput::from_text(text))
    }
}

fn resolve_kivio_model(
    settings: &crate::settings::Settings,
    spec: &AgentSpec,
) -> Result<(String, String), String> {
    match (&spec.provider_id, &spec.model) {
        (Some(provider_id), Some(model)) => Ok((provider_id.clone(), model.clone())),
        (None, None) => Ok(settings.effective_chat_model()),
        _ => Err(
            "Agent model is incomplete: set both provider and model, or leave both empty".into(),
        ),
    }
}

fn apply_agent_tool_whitelist(
    tools: &mut Vec<ChatToolDefinition>,
    ids: &[String],
    is_bot_run: bool,
) -> Result<(), String> {
    // Read-only tools and the `skill` loader are always mounted so the Skill
    // slot can load bodies and the model can still `read` / search. `toolIds`
    // only opts in write/side-effect tools. Memory never mounts.
    // When running as a Bot, its own `bot_items` / `bot_memory_forget` / `bot_send`
    // tools are always mounted; for ordinary Agent runs, `bot_send` is available too.
    tools.retain(|tool| {
        if is_workflow_forbidden_tool(tool) {
            return false;
        }
        if is_bot_run && crate::bots::tools::is_bot_tool_name(&tool.name) {
            return true;
        }
        if !is_bot_run && tool.name == crate::bots::tools::BOT_SEND_TOOL {
            return true;
        }
        if is_always_on_automation_tool(tool) {
            return true;
        }
        ids.iter()
            .any(|entry| crate::chat::tool_filter::entry_matches(tool, entry))
    });
    if !ids.is_empty() && tools.is_empty() {
        return Err("None of the selected tools are currently available".into());
    }
    Ok(())
}

fn is_memory_tool(tool: &ChatToolDefinition) -> bool {
    tool.name != crate::bots::tools::BOT_MEMORY_FORGET_TOOL
        && (tool.name.starts_with("memory_") || tool.id.contains("memory_"))
}

fn is_skill_activate_tool(tool: &ChatToolDefinition) -> bool {
    tool.source == "skill" || tool.name == "skill"
}

fn is_automation_control_tool(tool: &ChatToolDefinition) -> bool {
    tool.name == "automation"
        || tool.id == "native__automation"
        || tool.name.starts_with("automation_")
        || tool.id.contains("automation_")
}

fn is_workflow_forbidden_tool(tool: &ChatToolDefinition) -> bool {
    is_memory_tool(tool)
        || is_automation_control_tool(tool)
        || crate::chat::sub_agent::is_sub_agent_tool_name(&tool.name)
}

fn is_always_on_automation_tool(tool: &ChatToolDefinition) -> bool {
    !is_workflow_forbidden_tool(tool) && (is_skill_activate_tool(tool) || tool.is_read_only_tool())
}

fn ensure_skill_activate_tool(tools: &mut Vec<ChatToolDefinition>) {
    if tools.iter().any(is_skill_activate_tool) {
        return;
    }
    tools.push(crate::mcp::types::native_skill_activate_tool());
}

fn strip_workflow_forbidden_tools(tools: &mut Vec<ChatToolDefinition>) {
    tools.retain(|tool| !is_workflow_forbidden_tool(tool));
}

fn extra_skill_bodies(
    app: &AppHandle,
    scan_paths: &[String],
    workdir: Option<&Path>,
    skill_ids: &[String],
) -> Option<String> {
    if skill_ids.len() <= 1 {
        return None;
    }
    let registry = skills::build_registry_in(app, scan_paths, workdir).ok()?;
    let loaded = skills::read_selected(&registry, skill_ids).ok()?;
    extra_loaded_skill_bodies(&loaded, skill_ids)
}

fn extra_loaded_skill_bodies(
    registry: &skills::SkillRegistry,
    skill_ids: &[String],
) -> Option<String> {
    let mut parts = Vec::new();
    for id in skill_ids.iter().skip(1) {
        let Some(detail) = registry.find(id) else {
            continue;
        };
        let name = if detail.meta.name.trim().is_empty() {
            id.as_str()
        } else {
            detail.meta.name.as_str()
        };
        let body = detail.body.trim();
        if body.is_empty() {
            continue;
        }
        parts.push(format!("## Skill: {name}\n\n{body}"));
    }
    if parts.is_empty() {
        None
    } else {
        Some(format!(
            "Additional mounted skills (read-only context):\n\n{}",
            parts.join("\n\n")
        ))
    }
}

fn workflow_user_message(content: String) -> ChatMessage {
    ChatMessage {
        turn_model: None,
        turn_diff: None,
        delegation_task_id: None,
        bot_direct_reply_to: None,
        bot_direct_message: None,
        irc_message: None,
        id: format!("msg_{}", uuid::Uuid::new_v4()),
        role: "user".to_string(),
        content,
        attachments: Vec::new(),
        reasoning: None,
        artifacts: Vec::new(),
        tool_calls: Vec::new(),
        segments: Vec::new(),
        agent_plan: None,
        api_messages: Vec::new(),
        model_messages: Vec::new(),
        active_skill_id: None,
        run_entry: None,
        stream_outcome: None,
        usage: None,
        anchor_usage: None,
        cache_pair_input: None,
        cache_pair_read: None,
        run_duration_ms: None,
        group_id: None,
        provider_id: None,
        model: None,
        timestamp: chrono::Local::now().timestamp(),
        degraded: None,
    }
}

async fn run_external_agent_node(
    app: &AppHandle,
    automation_id: &str,
    _run_id: &str,
    node_id: &str,
    spec: &AgentSpec,
    bot_ctx: Option<BotExternalRunContext<'_>>,
) -> Result<NodeOutput, String> {
    let agent_id = if let Some(ctx) = bot_ctx.as_ref() {
        ctx.runtime
            .external_agent_id
            .as_deref()
            .ok_or_else(|| "Bot 的外部 CLI 配置缺失".to_string())?
    } else {
        spec.external_agent_id
            .as_deref()
            .ok_or_else(|| "Select an external CLI on the Agent runtime slot".to_string())?
    };
    let mut prompt = spec.prompt.clone();
    let settings = app.state::<AppState>().settings_read().clone();
    let workdir = if let Some(ctx) = bot_ctx.as_ref() {
        Some(ctx.home_dir.to_path_buf())
    } else {
        workspace::workbench_dir(
            &settings.chat_tools.native_tools.working_directory,
            automation_id,
        )
    };
    if let Some(extra) = extra_skill_bodies(
        app,
        &settings.chat_tools.skill_scan_paths,
        workdir.as_deref(),
        &spec.skill_ids,
    ) {
        prompt = format!("{extra}\n\n{prompt}");
    }

    let mut conversation = load_or_create_external_conversation(
        app,
        automation_id,
        node_id,
        spec,
        agent_id,
        bot_ctx.as_ref(),
    )
    .await?;
    let state = app.state::<AppState>();
    let _reservation =
        crate::chat::commands::ChatSendReservation::try_acquire(&state, &conversation.id)
            .ok_or_else(|| "该对话正在生成中，请稍后再试".to_string())?;
    let user_message = workflow_user_message(prompt.clone());
    conversation = crate::chat::repository::repository(app)
        .mutate(app, &conversation.id, {
            let user_message = user_message.clone();
            move |latest| {
                latest.messages.push(user_message);
                Ok(())
            }
        })
        .await
        .map_err(crate::chat::repository::repository_error)?;

    if let Some(ctx) = bot_ctx.as_ref() {
        // Workflow runs start with a fresh CLI history even when reusing the conversation ID.
        if let Some(bots) = crate::bots::try_service(app) {
            bots.context_cache
                .evict_conversations(&std::collections::HashSet::from([conversation.id.clone()]));
        }
        crate::bots::runtime::on_bot_turn_started(app, &ctx.bot.id, &conversation.id);
    }
    let reply_outcome = crate::external_agents::run_external_cli_reply_in(
        app,
        &state,
        &mut conversation,
        None,
        &prompt,
        &[],
        &[],
        spec.skill_ids.first().map(|id| id.as_str()),
        AgentRunEntry::Send,
        workdir.as_deref(),
        None,
        None,
    )
    .await;
    if let Some(ctx) = bot_ctx.as_ref() {
        let completed_ok = matches!(
            reply_outcome,
            Ok(crate::external_agents::ExternalCliTurnOutcome::Completed)
        );
        crate::bots::runtime::on_bot_turn_finished(
            app,
            &ctx.bot.id,
            &conversation.id,
            Some(&prompt),
            completed_ok,
        );
    }
    reply_outcome?.require_completed()?;

    let text = conversation
        .messages
        .iter()
        .rev()
        .find(|message| message.role == "assistant")
        .map(|message| message.content.clone())
        .unwrap_or_default();
    if text.trim().is_empty() {
        Err("Agent returned an empty response".to_string())
    } else {
        Ok(NodeOutput::from_text(text))
    }
}

async fn load_or_create_external_conversation(
    app: &AppHandle,
    automation_id: &str,
    node_id: &str,
    spec: &AgentSpec,
    agent_id: &str,
    bot_ctx: Option<&BotExternalRunContext<'_>>,
) -> Result<Conversation, String> {
    let id = workspace::external_conversation_id(automation_id, node_id);
    let repo = crate::chat::repository::repository(app);
    let runtime = if let Some(ctx) = bot_ctx {
        ctx.runtime.clone()
    } else {
        AgentRuntimeConfig {
            kind: AgentRuntimeKind::External,
            external_agent_id: Some(agent_id.to_string()),
            external_model: spec.external_model.clone(),
            external_reasoning: None,
            external_service_tier: None,
            external_sandbox: None,
            external_agent_preset: None,
        }
    };
    let bot_id = bot_ctx.map(|ctx| ctx.bot.id.clone());
    let external_cwd = bot_ctx.map(|ctx| ctx.home_dir.to_string_lossy().into_owned());
    let active_skill_id = spec.skill_ids.first().cloned();
    if repo.get(app, &id).await.is_ok() {
        let state = app.state::<AppState>();
        let _ = state
            .external_live_sessions()
            .retire_conversation(&id)
            .await;
        crate::external_agents::session::clear_live_handle(app, &id);
        return repo
            .mutate(app, &id, {
                let runtime = runtime.clone();
                let active_skill_id = active_skill_id.clone();
                let bot_id = bot_id.clone();
                let external_cwd = external_cwd.clone();
                move |latest| {
                    latest.archived = true;
                    latest.messages.clear();
                    latest.external_history = None;
                    latest.context_state = ConversationContextState::default();
                    latest.bot_id = bot_id;
                    latest.external_cwd = external_cwd;
                    latest.agent_runtime = runtime;
                    latest.active_skill_id = active_skill_id;
                    Ok(())
                }
            })
            .await
            .map_err(crate::chat::repository::repository_error);
    }

    let now = chrono::Local::now().timestamp();
    let conversation = Conversation {
        builtin_history: None,
        external_history: None,
        agent_handoffs: Vec::new(),
        external_cwd,
        worktree: None,
        runtime_locked: false,
        id,
        revision: 0,
        title: format!("Automation {automation_id}"),
        provider_id: String::new(),
        model: String::new(),
        messages: Vec::new(),
        active_skill_id,
        assistant_id: None,
        assistant_snapshot: None,
        created_at: now,
        updated_at: now,
        pinned: false,
        archived: true,
        folder: None,
        project_id: None,
        set_id: None,
        bot_id,
        context_state: ConversationContextState::default(),
        agent_todo_state: AgentTodoState::default(),
        agent_plan_state: AgentPlanState::default(),
        goal_state: None,
        knowledge_base_ids: Vec::new(),
        force_knowledge_search: false,
        additional_directories: Vec::new(),
        thinking_level: None,
        web_search_mode: None,
        reply_models: Vec::new(),
        group_selections: std::collections::HashMap::new(),
        forked_from: None,
        agent_runtime: runtime,
    };
    repo.create(app, conversation)
        .await
        .map_err(crate::chat::repository::repository_error)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[derive(Default)]
    struct FakeChatCancelPort {
        cancelled: Mutex<Vec<String>>,
    }

    struct FakeActivityPort {
        chat_active: bool,
        run_active: bool,
    }

    impl AutomationActivityPort for FakeActivityPort {
        fn chat_generation_active(&self, _conversation_id: &str, _generation: u64) -> bool {
            self.chat_active
        }

        fn automation_run_active(&self, _automation_id: &str, _run_id: &str) -> bool {
            self.run_active
        }
    }

    impl ChatCancelPort for FakeChatCancelPort {
        fn cancel_generation(&self, conversation_id: &str) {
            self.cancelled
                .lock()
                .unwrap()
                .push(conversation_id.to_string());
        }
    }

    #[test]
    fn cancellation_crosses_the_chat_port_for_every_agent_workspace() {
        let port = FakeChatCancelPort::default();
        cancel_agent_generations_with(
            &port,
            "daily",
            ["summarize".to_string(), "publish".to_string()],
        );
        assert_eq!(
            *port.cancelled.lock().unwrap(),
            vec![
                workspace::conversation_id("daily"),
                workspace::external_conversation_id("daily", ""),
                workspace::external_conversation_id("daily", "summarize"),
                workspace::external_conversation_id("daily", "publish"),
            ]
        );
    }

    #[test]
    fn tool_activity_checks_are_owned_by_the_application_port() {
        let active = FakeActivityPort {
            chat_active: true,
            run_active: true,
        };
        assert!(chat_owner_active_with(&active, None));
        assert!(chat_owner_active_with(&active, Some(("conversation", 7))));
        assert!(automation_run_active_with(&active, "automation", "run"));

        let cancelled = FakeActivityPort {
            chat_active: false,
            run_active: false,
        };
        assert!(!chat_owner_active_with(
            &cancelled,
            Some(("conversation", 7))
        ));
        assert!(!automation_run_active_with(&cancelled, "automation", "run"));
    }

    #[test]
    fn spec_defaults_to_builtin_and_merges_legacy_skill() {
        let spec = AgentSpec::from_json(&json!({
            "prompt": "  hello  ",
            "skillId": "pdf",
            "skillIds": ["docx", "pdf"],
        }));
        assert_eq!(spec.runtime_kind, AgentRuntimeKind::Builtin);
        assert_eq!(spec.prompt, "  hello  ");
        assert_eq!(spec.skill_ids, vec!["docx", "pdf"]);
        assert!(spec.tool_ids.is_empty());
    }

    #[test]
    fn spec_parses_external_runtime_and_tool_whitelist() {
        let spec = AgentSpec::from_json(&json!({
            "runtimeKind": "external",
            "externalAgentId": "claude",
            "externalModel": "sonnet",
            "toolIds": ["read", "read", "", "glob"],
            "skillIds": ["pdf"],
        }));
        assert_eq!(spec.runtime_kind, AgentRuntimeKind::External);
        assert_eq!(spec.external_agent_id.as_deref(), Some("claude"));
        assert_eq!(spec.external_model.as_deref(), Some("sonnet"));
        assert_eq!(spec.tool_ids, vec!["read", "glob"]);
    }

    #[test]
    fn spec_parses_chat_runtime_and_model_override() {
        let spec = AgentSpec::from_json(&json!({
            "runtimeKind": "chat",
            "providerId": "openai",
            "model": "gpt-4.1",
        }));
        assert_eq!(spec.runtime_kind, AgentRuntimeKind::Chat);
        assert_eq!(spec.provider_id.as_deref(), Some("openai"));
        assert_eq!(spec.model.as_deref(), Some("gpt-4.1"));
    }

    #[test]
    fn spec_parses_bot_runtime() {
        let spec = AgentSpec::from_json(&json!({
            "runtimeKind": "bot",
            "botId": "bot_123",
            "prompt": "check items",
        }));
        assert!(spec.is_bot_runtime);
        assert_eq!(spec.bot_id.as_deref(), Some("bot_123"));
        assert_eq!(spec.prompt, "check items");
    }

    fn tool(id: &str, name: &str) -> ChatToolDefinition {
        ChatToolDefinition {
            id: id.into(),
            name: name.into(),
            description: String::new(),
            source: "native".into(),
            server_id: None,
            server_name: None,
            input_schema: json!({}),
            sensitive: false,
            annotations: None,
            output_schema: None,
        }
    }

    fn skill_tool() -> ChatToolDefinition {
        let mut tool = tool("skill__activate", "skill");
        tool.source = "skill".into();
        tool
    }

    #[test]
    fn empty_tool_ids_keeps_read_only_and_skill() {
        let mut tools = vec![
            tool("native__read", "read"),
            tool("native__run_command", "bash"),
            tool("native__memory_read", "memory_read"),
            skill_tool(),
        ];
        apply_agent_tool_whitelist(&mut tools, &[], false).unwrap();
        let names: Vec<_> = tools.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(names, vec!["read", "skill"]);
    }

    #[test]
    fn bot_run_keeps_bot_tools_without_manual_whitelist() {
        let mut tools = vec![
            tool("native__read", "read"),
            tool("native__bot_items", "bot_items"),
            tool("native__bot_memory_forget", "bot_memory_forget"),
            tool("native__bot_send", "bot_send"),
            tool("native__write_file", "write"),
            skill_tool(),
        ];
        apply_agent_tool_whitelist(&mut tools, &[], true).unwrap();
        let names: Vec<_> = tools.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(
            names,
            vec![
                "read",
                "bot_items",
                "bot_memory_forget",
                "bot_send",
                "skill"
            ]
        );
    }

    #[test]
    fn write_tools_are_opt_in_on_top_of_read_only() {
        let mut tools = vec![
            tool("native__read", "read"),
            tool("native__run_command", "bash"),
            tool("native__write_file", "write"),
            skill_tool(),
        ];
        apply_agent_tool_whitelist(&mut tools, &["bash".into()], false).unwrap();
        let names: Vec<_> = tools.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(names, vec!["read", "bash", "skill"]);
    }

    #[test]
    fn memory_tools_are_stripped_even_when_selected() {
        let mut tools = vec![
            tool("native__read", "read"),
            tool("native__memory_read", "memory_read"),
            tool("native__memory_search", "memory_search"),
            tool("native__memory_modify", "memory_modify"),
        ];
        apply_agent_tool_whitelist(
            &mut tools,
            &["native__read".into(), "native__memory_read".into()],
            false,
        )
        .unwrap();
        strip_workflow_forbidden_tools(&mut tools);
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0].name, "read");
    }

    #[test]
    fn automation_control_tools_are_stripped_even_when_read_only() {
        let mut tools = vec![
            tool("native__read", "read"),
            tool("native__automation", "automation"),
            tool("native__automation_list", "automation_list"),
            tool("native__automation_run", "automation_run"),
        ];
        apply_agent_tool_whitelist(&mut tools, &["automation_run".into()], false).unwrap();
        strip_workflow_forbidden_tools(&mut tools);
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0].name, "read");
    }

    #[test]
    fn sub_agent_tools_are_stripped_even_when_selected() {
        for name in ["task", "wait"] {
            let mut tools = vec![
                tool("native__read", "read"),
                tool(&format!("native__{name}"), name),
            ];
            apply_agent_tool_whitelist(&mut tools, &[name.into()], false).unwrap();
            strip_workflow_forbidden_tools(&mut tools);
            assert_eq!(tools.len(), 1);
            assert_eq!(tools[0].name, "read");
        }
    }

    #[test]
    fn ensure_skill_activate_tool_appends_when_missing() {
        let mut tools = vec![tool("native__read", "read")];
        ensure_skill_activate_tool(&mut tools);
        assert!(tools.iter().any(is_skill_activate_tool));
        let count = tools.len();
        ensure_skill_activate_tool(&mut tools);
        assert_eq!(tools.len(), count);
    }

    #[cfg(windows)]
    #[test]
    fn external_agent_node_rejects_failed_and_cancelled_partial_output() {
        use crate::external_agents::run::regression_tests::{
            isolated_peer_test, run_peer, with_acp_peer,
        };
        if isolated_peer_test() {
            return;
        }
        for mode in ["error", "cancel", "complete"] {
            with_acp_peer(mode, |app, _| {
                run_peer(async {
                    let output = run_agent_node(app, AgentNodeRequest {
                        automation_id: "terminal-regression".into(),
                        run_id: "run".into(),
                        node_id: "agent".into(),
                        spec: json!({"prompt":"produce output", "runtimeKind":"external", "externalAgentId":"grok"}),
                    }).await;
                    app.state::<AppState>()
                        .external_live_sessions()
                        .close_all()
                        .await;
                    let id = workspace::external_conversation_id("terminal-regression", "agent");
                    let saved = crate::chat::repository::repository(app)
                        .get(app, &id)
                        .await
                        .unwrap();
                    let answer = saved.messages.last().unwrap();
                    assert!(answer.content.contains("partial answer"));
                    assert_eq!(
                        saved.messages.len(),
                        2,
                        "one assistant message per automation run"
                    );
                    assert_eq!(
                        answer.stream_outcome.as_deref(),
                        Some(match mode {
                            "cancel" => "cancelled",
                            "error" => "error",
                            _ => "completed",
                        })
                    );
                    if mode == "complete" {
                        assert_eq!(output.unwrap().text, "partial answer");
                    } else {
                        assert!(
                            output.is_err(),
                            "{mode} terminal became a successful automation output"
                        );
                    }
                })
            });
        }
    }
}

#[cfg(test)]
#[path = "application_sdk04_tests.rs"]
mod sdk04_tests;
