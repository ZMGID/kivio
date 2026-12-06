use tauri::AppHandle;

use crate::mcp::{self, ChatToolDefinition};
use crate::settings::{skill_globally_available, SessionModel, Settings};
use crate::skills;
use crate::state::AppState;

/// Determine which MCP servers can survive this conversation's tool filters
/// before opening any transports. None means unrestricted; Some([]) means none.
pub(crate) fn allowed_mcp_server_ids<'a>(
    conversation: &'a crate::chat::Conversation,
    settings: &Settings,
) -> Option<&'a [String]> {
    if super::catalog::is_builder_conversation(conversation)
        || (conversation.agent_runtime.is_chat() && !settings.chat.chat_mode.mcp_read_only)
    {
        return Some(&[]);
    }
    conversation
        .assistant_snapshot
        .as_ref()
        .filter(|assistant| assistant.restricts_tools())
        .map(|assistant| assistant.mcp_server_ids.as_slice())
}

/// Resolve explicit skill commands anywhere outside code/URLs in the user task.
/// Returns the first skill ID and deduplicated instructions for all referenced
/// skills, with each command's following arguments substituted.
/// Never replace the user message: its command and task must survive display,
/// persistence, editing and replay. Skill activation never changes enabled tools.
///
/// `disable_model_invocation` only gates *model* auto-invocation, so it is
/// intentionally ignored here — an explicit user slash command may still trigger
/// such a skill. Global skill and plugin settings still apply.
pub(super) fn try_apply_skill_slash_trigger(
    registry: &skills::SkillRegistry,
    chat_tools: &crate::settings::ChatToolsConfig,
    content: &str,
) -> Option<(String, String)> {
    let matches: Vec<_> = crate::chat::slash_commands::command_ranges(content)
        .into_iter()
        .filter_map(|range| {
            let record = registry.find_by_trigger(&content[range.clone()])?;
            skill_globally_available(chat_tools, &record.meta.id).then_some((range, record))
        })
        .collect();
    let first_id = matches.first()?.1.meta.id.clone();
    let mut seen = std::collections::HashSet::new();
    let mut instructions = Vec::new();
    for (index, (range, record)) in matches.iter().enumerate() {
        if !seen.insert(&record.meta.id) {
            continue;
        }
        let end = matches
            .get(index + 1)
            .map_or(content.len(), |(range, _)| range.start);
        let args_raw = content[range.end..end].trim_start();
        let mut rendered = (*record).clone();
        rendered.body =
            skills::substitute_arguments(&record.body, args_raw, &record.meta.arguments);
        instructions.push(skills::activate_skill(&rendered));
    }
    Some((first_id, instructions.join("\n\n")))
}

/// Shared by replies (including retries) and context accounting. Explicit slash
/// instructions are loaded once, independently of the visible user content.
pub(super) fn resolve_request_skill(
    registry: &skills::SkillRegistry,
    chat_tools: &mut crate::settings::ChatToolsConfig,
    content: &str,
    requested: Option<&str>,
) -> (Option<String>, Option<skills::SkillDetail>) {
    let slash = try_apply_skill_slash_trigger(registry, chat_tools, content);
    let id = resolve_forced_skill_id(
        chat_tools,
        registry,
        slash.as_ref().map(|(id, _)| id.as_str()).or(requested),
    );
    let detail = id
        .as_deref()
        .and_then(|id| registry.find(id))
        .map(|record| skills::SkillDetail {
            meta: record.meta.clone(),
            body: slash
                .as_ref()
                .map(|(_, body)| body.clone())
                .unwrap_or_else(|| record.body.clone()),
        });
    if slash.is_some() {
        chat_tools.skill_fallback_mode = "skill_md_only".to_string();
    }
    (id, detail)
}

pub(super) fn resolve_forced_skill_id(
    chat_tools: &crate::settings::ChatToolsConfig,
    registry: &skills::SkillRegistry,
    requested: Option<&str>,
) -> Option<String> {
    let requested = requested.map(str::trim).filter(|id| !id.is_empty())?;
    let enabled = registry
        .records
        .iter()
        .filter(|record| skill_globally_available(chat_tools, &record.meta.id))
        .any(|record| {
            record.meta.id == requested
                || record.meta.name == requested
                || skills::slugify(requested) == record.meta.id
        });
    if enabled {
        Some(requested.to_string())
    } else {
        None
    }
}

#[derive(Default)]
pub(super) struct ChatToolList {
    pub tools: Vec<ChatToolDefinition>,
    pub unavailable_mcp_servers: Vec<String>,
}

/// Wait for the run's catalog while retaining the shared MCP connection tasks.
pub(super) async fn await_chat_tool_discovery(
    state: &AppState,
    conversation_id: &str,
    generation: u64,
    discovery: impl std::future::Future<Output = ChatToolList>,
) -> Result<ChatToolList, String> {
    tokio::select! {
        // A run cancelled during earlier preparation must not open transports.
        biased;
        _ = super::interaction::wait_for_chat_cancel(state, conversation_id, generation) => {
            Err("cancelled".into())
        }
        catalog = discovery => Ok(catalog),
    }
}

pub(crate) async fn list_tools_for_chat(
    app: &AppHandle,
    state: &AppState,
    settings: &Settings,
    session: Option<SessionModel<'_>>,
    allowed_mcp_server_ids: Option<&[String]>,
) -> ChatToolList {
    if !(settings.chat_tools.enabled
        || crate::settings::chat_native_tools_enabled(&settings.chat_tools)
        || crate::settings::chat_memory_tools_enabled(settings)
        || crate::settings::chat_image_generation_enabled_for_session(settings, session)
        || settings.advisor_model().is_some())
    {
        return ChatToolList::default();
    }
    let catalog =
        mcp::registry::list_enabled_tool_catalog_for_run(app, state, allowed_mcp_server_ids).await;
    let mut tools = catalog.tools;
    if let Some((provider_id, model)) =
        crate::chat::model_metadata::image_generation_model_for_session(settings, session)
    {
        if !tools.iter().any(|tool| tool.name == "mixer_generate_image") {
            let mut tool = mcp::types::mixer_generate_image_tool_for(Some(&model));
            let provider_name = settings
                .get_provider(&provider_id)
                .map(|provider| {
                    if provider.name.trim().is_empty() {
                        provider.id.clone()
                    } else {
                        provider.name.clone()
                    }
                })
                .unwrap_or(provider_id);
            tool.server_id = Some(format!("{provider_name} / {model}"));
            tools.push(tool);
        }
    }
    ChatToolList {
        tools,
        unavailable_mcp_servers: catalog.unavailable_mcp_servers,
    }
}

pub(super) fn append_agent_todo_tools(tools: &mut Vec<ChatToolDefinition>) {
    crate::chat::todo::append_tool_definitions(tools);
}

pub(super) fn append_goal_tools(
    tools: &mut Vec<ChatToolDefinition>,
    goal: Option<&crate::chat::types::GoalState>,
) -> bool {
    crate::chat::goal::append_tool_definitions(tools, goal)
}

/// Discovery can change MCP tools mid-conversation; preserve the other tools' cache prefix.
pub(crate) fn move_mcp_tools_to_end(tools: &mut [ChatToolDefinition]) {
    tools.sort_by_key(|tool| tool.source == "mcp");
}

pub(super) fn append_agent_ask_user_tools(tools: &mut Vec<ChatToolDefinition>) -> bool {
    crate::chat::ask_user::append_tool_definitions(tools);
    true
}

pub(crate) fn apply_knowledge_base_tool_filter(
    tools: &mut Vec<ChatToolDefinition>,
    knowledge_base_ids: &[String],
) {
    if knowledge_base_ids.is_empty() {
        tools.retain(|tool| !(tool.source == "native" && tool.name == "knowledge_search"));
    }
}

pub(super) fn apply_agent_plan_tool_filter(
    tools: &mut Vec<ChatToolDefinition>,
    plan_mode: bool,
) -> Vec<ChatToolDefinition> {
    if !plan_mode {
        return Vec::new();
    }
    let mut blocked = Vec::new();
    tools.retain_mut(|tool| {
        let allowed = agent_plan_allows_tool(tool);
        if allowed {
            tool.restrict_to_read_only_calls("plan");
        }
        if !allowed {
            blocked.push(tool.clone());
        }
        allowed
    });
    blocked
}

/// Chat mode: conversational research tools only — gated by `ChatModeConfig` toggles.
/// Blocks local fs mutation, shell, sub-agents, skills, todos, and write-capable MCP.
pub(crate) fn apply_chat_mode_tool_filter(
    tools: &mut Vec<ChatToolDefinition>,
    chat_mode: bool,
    config: &crate::settings::ChatModeConfig,
) -> Vec<ChatToolDefinition> {
    if !chat_mode {
        return Vec::new();
    }
    let mut blocked = Vec::new();
    tools.retain_mut(|tool| {
        let allowed = chat_mode_allows_tool(tool, config);
        if allowed {
            tool.restrict_to_read_only_calls("chat");
        }
        if !allowed {
            blocked.push(tool.clone());
        }
        allowed
    });
    blocked
}

fn chat_mode_allows_tool(
    tool: &ChatToolDefinition,
    config: &crate::settings::ChatModeConfig,
) -> bool {
    if tool.source == "mixer" && tool.name == "mixer_video_analysis" {
        return true;
    }
    if tool.source == "native" && crate::chat::ask_user::is_ask_user_tool_name(&tool.name) {
        return true;
    }
    if tool.source == "mcp" {
        return config.mcp_read_only && tool.is_read_only_tool();
    }
    if tool.source != "native" {
        return false;
    }
    match tool.name.as_str() {
        "web_search" | "search_web" => config.web_search,
        "web_fetch" => config.web_fetch,
        "knowledge_search" => config.knowledge_search,
        "automation" | "schedule" => tool.has_read_only_calls(),
        // Display-only: writes just this conversation's own render attachments.
        "html_render" | "html_preview" => true,
        "memory_read" | "memory_search" => config.memory_tools,
        _ => false,
    }
}

fn agent_plan_allows_tool(tool: &ChatToolDefinition) -> bool {
    if tool.source == "mixer" && tool.name == "mixer_video_analysis" {
        return true;
    }
    if tool.source == "native" && crate::chat::ask_user::is_ask_user_tool_name(&tool.name) {
        return true;
    }
    if tool.source == "native" && crate::chat::todo::is_agent_todo_tool_name(&tool.name) {
        return true;
    }
    if tool.source == "native" {
        return tool.has_read_only_calls();
    }
    if tool.source == "mcp" {
        return tool.has_read_only_calls();
    }
    tool.source == "skill" && tool.name == "skill"
}

/// 会话级三态联网搜索（任务 07-23）：按有效模式收敛第三方 `search_web` 工具的暴露。
/// - `ThirdParty`：保证 `search_web` 存在（列表因全局开关缺席时，若已配置搜索 key 则补回）。
/// - `Builtin` / `Off`：移除 `search_web`（内置走请求体注入，Off 完全不联网）。
///
/// 内置注入不在此处——由 `AgentRunConfig.builtin_web_search_active()` 经 `GenerateOptions`
/// 驱动各适配器；此函数只管客户端工具的去留。
pub(super) fn apply_web_search_mode_tool_filter(
    tools: &mut Vec<ChatToolDefinition>,
    mode: crate::chat::types::WebSearchMode,
    settings: &crate::settings::Settings,
    overrides: Option<crate::chat::types::WebSearchProviderOverride>,
    attachments: &[crate::chat::types::Attachment],
) {
    let provider =
        crate::web_search::with_conversation_override(&settings.lens.web_search, overrides)
            .provider;
    const SEARCH_WEB_ID: &str = "native__web_search";
    match mode {
        crate::chat::types::WebSearchMode::ThirdParty
            if crate::mcp::registry::web_search_provider_configured(settings, provider) =>
        {
            if !tools.iter().any(|tool| tool.id == SEARCH_WEB_ID) {
                tools.push(crate::mcp::types::native_web_search_tool());
            }
            if provider == crate::settings::WebSearchProvider::Deepseek {
                if let Some(tool) = tools.iter_mut().find(|tool| tool.id == SEARCH_WEB_ID) {
                    let images: Vec<_> = attachments
                        .iter()
                        .filter(|a| a.attachment_type == "image")
                        .map(|a| &a.path)
                        .collect();
                    if !images.is_empty() {
                        tool.input_schema["properties"]["image_attachment"] = serde_json::json!({
                            "type": "string", "enum": images,
                            "description": "For reverse image search, select the image from the current user message. Omit for a text search."
                        });
                        tool.description.push_str(
                            " Use image_attachment to find the source of an attached picture.",
                        );
                    }
                }
            }
        }
        _ => {
            tools.retain(|t| t.id != SEARCH_WEB_ID);
        }
    }
}

pub(super) fn apply_inline_code_request_tool_filter(
    tools: &mut Vec<ChatToolDefinition>,
    last_user_api_content: Option<&str>,
) {
    if !should_answer_inline_without_file_write(last_user_api_content) {
        return;
    }
    tools.retain(|tool| !(tool.source == "native" && tool.name == "write"));
}

pub(super) fn should_answer_inline_without_file_write(last_user_api_content: Option<&str>) -> bool {
    let Some(content) = last_user_api_content else {
        return false;
    };
    let user_text = content
        .split("[已添加附件]")
        .next()
        .unwrap_or(content)
        .trim();
    if user_text.is_empty() {
        return false;
    }
    let normalized = user_text.to_ascii_lowercase();
    if has_explicit_file_write_intent(user_text, &normalized) {
        return false;
    }
    has_inline_code_request_intent(user_text, &normalized)
}

fn has_explicit_file_write_intent(text: &str, normalized: &str) -> bool {
    const ZH_MARKERS: &[&str] = &[
        "保存",
        "写入",
        "写到",
        "写进",
        "输出到",
        "导出",
        "创建文件",
        "生成文件",
        "另存为",
        "存成",
        "落盘",
    ];
    const EN_MARKERS: &[&str] = &[
        "save",
        "create file",
        "output file",
        "output to",
        "export",
        "save as",
        "write to",
        "file named",
    ];
    ZH_MARKERS.iter().any(|marker| text.contains(marker))
        || EN_MARKERS.iter().any(|marker| normalized.contains(marker))
}

fn has_inline_code_request_intent(text: &str, normalized: &str) -> bool {
    const ZH_MARKERS: &[&str] = &["```", "代码块", "代码框", "围栏代码"];
    const EN_MARKERS: &[&str] = &["```", "code block", "fenced code"];
    ZH_MARKERS.iter().any(|marker| text.contains(marker))
        || EN_MARKERS.iter().any(|marker| normalized.contains(marker))
}

#[cfg(test)]
mod discovery_tests {
    use super::*;
    use crate::chat::commands::reply_runtime::{ChatReplyGuard, ChatSendReservation};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;
    use tokio::io::AsyncReadExt;

    #[test]
    fn knowledge_search_needs_an_attached_base() {
        let tool = crate::mcp::types::native_knowledge_search_tool();
        let mut tools = vec![tool.clone(), crate::mcp::types::native_automation_tool()];
        apply_knowledge_base_tool_filter(&mut tools, &["kb".into()]);
        assert_eq!(tools.len(), 2);
        apply_knowledge_base_tool_filter(&mut tools, &[]);
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0].name, "automation");
    }

    #[tokio::test]
    async fn cancelled_cold_mcp_discovery_releases_the_conversation_for_resend() {
        let state = crate::state::test_app_state();
        let conversation_id = "conv_cancel_discovery";
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let server_task = tokio::spawn(async move {
            let (mut connection, _) = listener.accept().await.unwrap();
            let mut request = [0u8; 4096];
            assert!(connection.read(&mut request).await.unwrap() > 0);
            started_tx.send(()).unwrap();
            // Accept the actual MCP initialize request, but never answer it.
            std::future::pending::<()>().await;
            drop(connection);
        });
        let mut settings = Settings::default();
        settings.chat_tools.enabled = true;
        settings.chat_tools.servers = vec![crate::settings::ChatMcpServer {
            id: "cancel-cold-discovery".into(),
            name: "Stalled cold MCP".into(),
            enabled: true,
            transport: "streamable_http".into(),
            url: format!("http://{address}/mcp"),
            ..Default::default()
        }];
        let generation = state.chat_runtime().begin_generation(conversation_id);
        let reply = async {
            let _send = ChatSendReservation::try_acquire(&state, conversation_id).unwrap();
            let _reply =
                ChatReplyGuard::try_new(&state, conversation_id, "run-discovery", generation)
                    .unwrap();
            await_chat_tool_discovery(&state, conversation_id, generation, async {
                let (tools, unavailable_mcp_servers) =
                    mcp::registry::collect_enabled_mcp_tool_defs(&state, None, &settings, None)
                        .await;
                ChatToolList {
                    tools,
                    unavailable_mcp_servers,
                }
            })
            .await
        };
        let cancel = async {
            tokio::time::timeout(Duration::from_secs(1), started_rx)
                .await
                .expect("real MCP discovery must start before cancellation")
                .unwrap();
            assert!(ChatSendReservation::try_acquire(&state, conversation_id).is_none());
            state.cancel_chat_generation(conversation_id);
        };
        let (result, ()) =
            tokio::join!(tokio::time::timeout(Duration::from_secs(2), reply), cancel);
        server_task.abort();
        state.mcp_disconnect_all().await;
        assert!(
            result.is_ok(),
            "stopping during MCP discovery must not wait for its 30s handshake timeout"
        );
        assert!(matches!(result.unwrap(), Err(error) if error == "cancelled"));
        assert!(ChatSendReservation::try_acquire(&state, conversation_id).is_some());
        assert!(!state
            .chat_runtime()
            .is_generation_active(conversation_id, generation));
    }

    #[tokio::test]
    async fn cancelled_run_does_not_start_tool_discovery() {
        let state = crate::state::test_app_state();
        let id = "conv_already_cancelled";
        let generation = state.chat_runtime().begin_generation(id);
        state.cancel_chat_generation(id);
        let started = AtomicBool::new(false);
        let result = await_chat_tool_discovery(&state, id, generation, async {
            started.store(true, Ordering::SeqCst);
            ChatToolList::default()
        })
        .await;
        assert!(matches!(result, Err(error) if error == "cancelled"));
        assert!(!started.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn active_run_keeps_the_discovered_tool_catalog() {
        let state = crate::state::test_app_state();
        let id = "conv_discovery_success";
        let generation = state.chat_runtime().begin_generation(id);
        let result = await_chat_tool_discovery(&state, id, generation, async {
            ChatToolList {
                tools: vec![mcp::types::native_web_fetch_tool()],
                unavailable_mcp_servers: vec!["Unavailable fixture".into()],
            }
        })
        .await
        .unwrap();
        assert_eq!(result.tools[0].id, "native__web_fetch");
        assert_eq!(result.unavailable_mcp_servers, ["Unavailable fixture"]);
    }
}

#[cfg(test)]
mod web_search_filter_tests {
    use super::*;
    use crate::chat::types::WebSearchMode;

    #[test]
    fn off_and_builtin_remove_search_web() {
        let settings = crate::settings::Settings::default();
        for mode in [WebSearchMode::Off, WebSearchMode::Builtin] {
            let mut tools = vec![
                crate::mcp::types::native_web_search_tool(),
                crate::mcp::types::native_web_fetch_tool(),
            ];
            apply_web_search_mode_tool_filter(&mut tools, mode, &settings, None, &[]);
            assert!(
                !tools.iter().any(|t| t.id == "native__web_search"),
                "search_web should be stripped in {mode:?}"
            );
            assert!(
                tools.iter().any(|t| t.id == "native__web_fetch"),
                "unrelated tools must survive in {mode:?}"
            );
        }
    }

    #[test]
    fn third_party_search_is_exposed_only_when_the_selected_provider_is_configured() {
        use crate::chat::types::WebSearchProviderOverride;
        use crate::settings::WebSearchProvider;

        let mut settings = crate::settings::Settings::default();
        settings.lens.web_search.provider = WebSearchProvider::Tavily;
        settings.lens.web_search.tavily_api_key.clear();
        let overrides = Some(WebSearchProviderOverride {
            provider: Some(WebSearchProvider::Keenable),
            fetch_provider: None,
        });
        let mut tools = Vec::new();
        apply_web_search_mode_tool_filter(
            &mut tools,
            WebSearchMode::ThirdParty,
            &settings,
            overrides,
            &[],
        );
        assert!(tools.iter().any(|tool| tool.id == "native__web_search"));

        apply_web_search_mode_tool_filter(
            &mut tools,
            WebSearchMode::ThirdParty,
            &settings,
            None,
            &[],
        );
        assert!(tools.is_empty());
    }
}
