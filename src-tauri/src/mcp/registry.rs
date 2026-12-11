use std::{collections::HashMap, fs, path::Path, time::Duration};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tauri::{AppHandle, Manager, State};

use crate::{
    chat::types::ToolCallStatus,
    native_tools::{
        resolve_tool_write_path, FileMutationResult, NativeToolWorkspace, ReadFileResult,
    },
    settings::{ChatMcpServer, Settings, WebSearchProvider},
    state::AppState,
};

use super::types::{
    list_native_builtin_tool_defs, mcp_tool_visible_to, mixer_generate_image_tool_for,
    native_skill_tools, tool_definition_from_mcp, ChatToolDefinition, McpToolCallResult,
};

#[derive(Clone)]
pub struct NativeToolContext<'a> {
    pub run_tools: &'a [ChatToolDefinition],
    pub control: Option<crate::chat::agent::control::AgentRunHandle>,
    pub progress: Option<crate::chat::agent::execute::ToolProgress>,
    pub conversation_id: String,
    pub message_id: String,
    pub provider: &'a crate::settings::ModelProvider,
    pub model: &'a str,
    pub tool_call_id: Option<String>,
    /// Parent run id of the agent loop issuing this call. Used by sub-agent
    /// management tools to address the parent tool card and cascade
    /// cancellation. Empty when not running under an agent loop.
    pub run_id: String,
    /// Generation of the issuing agent loop (for cancellation cascade).
    pub generation: u64,
    /// Agent-loop round of the issuing call. Providers may reuse tool call ids
    /// across responses, so ids are only unique together with the round.
    pub round: u32,
    /// Sub-agent nesting depth of the issuing agent loop (0 = top-level).
    pub depth: u8,
    /// The issuing run's frozen plan and effective MCP permissions.
    pub plan_state: &'a crate::chat::types::AgentPlanState,
    /// Exact (server ID, tool ID) pairs; empty means no MCP tools.
    pub mcp_tool_ids: &'a [(String, String)],
    pub mcp_server_ids: &'a [String],
    pub approval_policy: &'a str,
    pub interactive_host: bool,
    pub(crate) vault_environment: &'a [(String, String)],
    pub(crate) vault_redactions: Option<&'a crate::bots::vault::VaultRedactions>,
}

impl<'a> NativeToolContext<'a> {
    pub(crate) fn from_execution(
        ctx: &crate::chat::tool_runtime::ToolExecutionContext<'a>,
        progress: &crate::chat::agent::execute::ToolProgress,
    ) -> Self {
        Self {
            run_tools: ctx.run_tools,
            control: Some(progress.control.clone()),
            progress: Some(progress.clone()),
            conversation_id: ctx.tool_conversation_id.to_string(),
            message_id: ctx.message_id.to_string(),
            provider: ctx.provider,
            model: ctx.model,
            tool_call_id: Some(ctx.tool_call_id.to_string()),
            run_id: ctx.run_id.to_string(),
            generation: ctx.generation,
            round: ctx.round,
            depth: ctx.depth,
            plan_state: ctx.plan_state,
            mcp_tool_ids: ctx.mcp_tool_ids,
            mcp_server_ids: ctx.mcp_server_ids,
            approval_policy: ctx.approval_policy,
            interactive_host: ctx.interactive_host,
            vault_environment: ctx.vault_environment,
            vault_redactions: ctx.vault_redactions,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct McpListToolsResult {
    pub success: bool,
    pub tools: Vec<ChatToolDefinition>,
    pub error: Option<String>,
    pub discovery_pending: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct McpTestResult {
    pub success: bool,
    pub tools: Vec<ChatToolDefinition>,
    pub error: Option<String>,
    pub icons: Vec<super::icons::McpIconImage>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct McpImportResult {
    pub success: bool,
    pub servers: Vec<ChatMcpServer>,
    pub error: Option<String>,
}

#[derive(Debug, Deserialize)]
struct CursorMcpJson {
    #[serde(default, rename = "mcpServers")]
    mcp_servers: HashMap<String, CursorMcpServer>,
}

#[derive(Debug, Deserialize)]
struct CursorMcpServer {
    #[serde(default)]
    command: String,
    #[serde(default)]
    args: Vec<String>,
    #[serde(default)]
    env: HashMap<String, String>,
    #[serde(default)]
    headers: HashMap<String, String>,
    #[serde(default)]
    cwd: Option<String>,
    #[serde(default)]
    url: String,
    #[serde(default)]
    transport: Option<String>,
    #[serde(default, rename = "type")]
    server_type: Option<String>,
}

#[derive(Debug, Default)]
pub struct EnabledToolCatalog {
    pub tools: Vec<ChatToolDefinition>,
    pub unavailable_mcp_servers: Vec<String>,
    pub discovery_pending: bool,
}

#[tauri::command]
pub async fn chat_mcp_list_tools(
    app: AppHandle,
    state: State<'_, AppState>,
    cached_only: Option<bool>,
) -> Result<McpListToolsResult, String> {
    let catalog =
        list_enabled_tool_catalog_inner(&app, &state, cached_only.unwrap_or(false), None).await;
    Ok(McpListToolsResult {
        success: true,
        tools: catalog.tools,
        error: None,
        discovery_pending: catalog.discovery_pending,
    })
}

pub async fn list_enabled_tool_catalog(app: &AppHandle, state: &AppState) -> EnabledToolCatalog {
    list_enabled_tool_catalog_inner(app, state, false, None).await
}

pub async fn list_enabled_tool_catalog_for_run(
    app: &AppHandle,
    state: &AppState,
    allowed_mcp_server_ids: Option<&[String]>,
) -> EnabledToolCatalog {
    list_enabled_tool_catalog_inner(app, state, false, allowed_mcp_server_ids).await
}

/// Server authority includes resource-only servers; tool authority remains exact.
pub(crate) fn mcp_grants(
    tools: &[ChatToolDefinition],
    settings: &crate::settings::Settings,
    allowed_server_ids: Option<&[String]>,
) -> (Vec<(String, String)>, Vec<String>) {
    let mut tool_ids = Vec::new();
    for tool in tools.iter().filter(|tool| tool.source == "mcp") {
        if let Some(server_id) = tool.server_id.as_ref() {
            tool_ids.push((server_id.clone(), tool.id.clone()));
        }
    }
    let server_ids = eligible_mcp_servers(settings)
        .into_iter()
        .filter(|server| allowed_server_ids.is_none_or(|ids| ids.contains(&server.id)))
        .map(|server| server.id.clone())
        .collect();
    (tool_ids, server_ids)
}

async fn list_enabled_tool_catalog_inner(
    app: &AppHandle,
    state: &AppState,
    cached_only: bool,
    allowed_mcp_server_ids: Option<&[String]>,
) -> EnabledToolCatalog {
    let settings = state.settings_read().clone();
    let mut tools = list_native_builtin_tool_defs(
        &settings.chat_tools.native_tools,
        web_search_configured(&settings),
        crate::settings::chat_memory_tools_enabled(&settings),
    );
    if let Some((provider_id, model)) = settings.image_generation_model() {
        let provider = settings.get_provider(&provider_id);
        let mut tool = mixer_generate_image_tool_for(Some(&model), provider);
        let provider_name = provider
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

    if let Some((provider_id, model)) = settings.advisor_model() {
        let mut tool = super::types::native_advisor_tool();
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

    let (mcp_tools, unavailable_mcp_servers, discovery_pending) = if cached_only {
        let (tools, pending) = collect_display_mcp_tool_defs(state, &settings).await;
        (tools, Vec::new(), pending)
    } else {
        let (tools, unavailable) =
            collect_enabled_mcp_tool_defs(state, Some(app), &settings, allowed_mcp_server_ids)
                .await;
        (tools, unavailable, false)
    };
    tools.extend(mcp_tools);
    tools.extend(list_skill_tool_defs(&settings));

    EnabledToolCatalog {
        tools,
        unavailable_mcp_servers,
        discovery_pending,
    }
}

/// Passive tool indicators use the last successful schema without creating a
/// transport. Generation and explicit discovery still obtain the live catalog.
async fn collect_display_mcp_tool_defs(
    state: &AppState,
    settings: &crate::settings::Settings,
) -> (Vec<ChatToolDefinition>, bool) {
    let mut tools = Vec::new();
    let mut pending = false;
    for server in eligible_mcp_servers(settings) {
        let (cached, incomplete) = state.mcp_display_tools(server).await;
        tools.extend(tools_from_mcp(server, cached));
        pending |= incomplete;
    }
    (tools, pending)
}

/// Discover the enabled MCP servers once. A live schema is preferred; when a
/// connection fails, one matching last-known schema is the only fallback.
/// There is deliberately no aggregate tool-list cache: connected sessions
/// already retain their schema, and failed sessions already have reconnect
/// backoff, so another cache only creates stale-state invalidation paths.
///
/// 有快照的服务使用 [`WARM_TOOL_LIST_TIMEOUT`] 快速回退；首次发现使用完整连接预算。
/// 各服务并行且有界，超时与失败同路降级到落盘快照 / unavailable。
pub(crate) async fn collect_enabled_mcp_tool_defs(
    state: &AppState,
    sink: super::manager::McpEventSink<'_>,
    settings: &crate::settings::Settings,
    allowed_server_ids: Option<&[String]>,
) -> (Vec<ChatToolDefinition>, Vec<String>) {
    let servers = eligible_mcp_servers(settings)
        .into_iter()
        .filter(|server| allowed_server_ids.is_none_or(|ids| ids.iter().any(|id| id == &server.id)))
        .collect::<Vec<_>>();
    let listings = servers.iter().map(|server| async move {
        let result = list_tools_bounded(state, sink, server).await;
        (*server, result)
    });

    let mut tools = Vec::new();
    let mut unavailable = Vec::new();
    for (server, result) in futures::future::join_all(listings).await {
        match result {
            Ok(server_tools) => tools.extend(tools_from_mcp(server, server_tools)),
            Err(err) => match state.mcp_cached_tools(server).await {
                Some(last_known) => {
                    eprintln!(
                        "MCP server {} discovery failed; using its last-known tool schema: {err}",
                        server.name
                    );
                    tools.extend(tools_from_mcp(server, last_known));
                }
                None => {
                    eprintln!("MCP server {} discovery failed: {err}", server.name);
                    unavailable.push(server.name.clone());
                }
            },
        }
    }
    (tools, unavailable)
}

/// 有匹配快照时快速回退。没有快照的首次使用必须允许完整握手和发现，
/// 否则按需连接会把正常但启动超过 3 秒的服务排除在首轮工具列表之外。
pub(crate) const WARM_TOOL_LIST_TIMEOUT: Duration = Duration::from_secs(3);
const COLD_TOOL_LIST_TIMEOUT: Duration = Duration::from_secs(
    super::conn::HANDSHAKE_TIMEOUT.as_secs() + super::conn::LIST_TOOLS_TIMEOUT.as_secs(),
);

/// 有界等待的现场 listing。生产路径（sink 带 AppHandle）把 listing spawn 成独立后台任务，
/// 超时只**放弃等待、不取消任务**——慢 server 后台继续连完，成功后 `remember_mcp_tools`
/// 写快照 + emit Connected，下一轮直接可用。无 AppHandle（单测 / headless sink）拿不到
/// `'static` 的状态引用，退化为对 future 本体 timeout（超时即取消，对测试语义足够）。
async fn list_tools_bounded(
    state: &AppState,
    sink: super::manager::McpEventSink<'_>,
    server: &ChatMcpServer,
) -> Result<Vec<crate::mcp::types::McpTool>, String> {
    let timeout = if state.mcp_cached_tools(server).await.is_some() {
        WARM_TOOL_LIST_TIMEOUT
    } else {
        COLD_TOOL_LIST_TIMEOUT
    };
    match sink {
        Some(app) => {
            let app = app.clone();
            let owned = server.clone();
            let task = tauri::async_runtime::spawn(async move {
                let state = app.state::<AppState>();
                state.mcp_list_tools(Some(&app), &owned).await
            });
            match tokio::time::timeout(timeout, task).await {
                Ok(Ok(result)) => result,
                Ok(Err(join_err)) => Err(format!("MCP listing task failed: {join_err}")),
                Err(_) => Err(format!(
                    "tools/list did not answer within {}s; connection keeps warming in the background",
                    timeout.as_secs()
                )),
            }
        }
        None => tokio::time::timeout(timeout, state.mcp_list_tools(sink, server))
            .await
            .unwrap_or_else(|_| {
                Err(format!(
                    "tools/list did not answer within {}s",
                    timeout.as_secs()
                ))
            }),
    }
}

/// 预热目标筛选：None = 全部 runtime-eligible 的 server；Some = 其中 id 命中的子集。
/// 停用 / 全局工具开关关闭的 server 一律不预热。
fn select_warmup_servers(
    settings: &crate::settings::Settings,
    server_ids: Option<&[String]>,
) -> Vec<ChatMcpServer> {
    eligible_mcp_servers(settings)
        .into_iter()
        .filter(|server| server_ids.is_none_or(|ids| ids.iter().any(|id| id == &server.id)))
        .cloned()
        .collect()
}

/// 后台预热 MCP 连接：对指定（None = 全部启用）的 server 各自发起一次「连接 + tools/list」。
/// fire-and-forget：立即返回 Ok，结果经 `mcp-server-state` 事件推送呈现（连接中 → 已连接/错误）；
/// 成功的 tools/list 会顺手写内存 + 落盘快照。连接池单飞门闩保证与手动「测试连接」/
/// 对话触发的连接并发无害；单个 server 失败只打日志 + emit Error，不影响其他 server。
#[tauri::command]
pub async fn chat_mcp_warmup(
    app: AppHandle,
    state: State<'_, AppState>,
    server_ids: Option<Vec<String>>,
) -> Result<(), String> {
    let settings = state.settings_read().clone();
    for server in select_warmup_servers(&settings, server_ids.as_deref()) {
        let app = app.clone();
        tauri::async_runtime::spawn(async move {
            let state = app.state::<AppState>();
            if let Err(err) = state.mcp_list_tools(Some(&app), &server).await {
                eprintln!("MCP warmup for {} failed: {err}", server.name);
            }
        });
    }
    Ok(())
}

/// Apply the server's explicit per-tool setting and SEP-1865 visibility filter.
/// Tools with `_meta.ui.visibility` omitting `"model"` stay hidden from the LLM
/// while remaining callable by same-server MCP App views via `mcp_app_call_tool`.
pub(crate) fn tools_from_mcp(
    server: &ChatMcpServer,
    tools: Vec<crate::mcp::types::McpTool>,
) -> Vec<ChatToolDefinition> {
    tools
        .into_iter()
        .filter(|tool| {
            !crate::mcp::types::is_mcp_app_only_tool(tool)
                && mcp_server_tool_enabled(server, &tool.name)
        })
        .map(|tool| tool_definition_from_mcp(server, tool))
        .collect()
}

fn mcp_server_tool_enabled(server: &ChatMcpServer, tool_name: &str) -> bool {
    server.enabled_tools.is_empty() || server.enabled_tools.iter().any(|name| name == tool_name)
}

#[tauri::command]
pub async fn chat_mcp_test_server(
    state: State<'_, AppState>,
    server: ChatMcpServer,
    timeout_ms: Option<u64>,
) -> Result<McpTestResult, String> {
    // tauri command 必须返回 Result 才能用 State<'_, _>；前端仍读 McpTestResult（永不 Err）。
    Ok(
        match list_server_tools(&state.http(), &server, timeout_ms.unwrap_or(60_000)).await {
            Ok((tools, icons)) => McpTestResult {
                success: true,
                tools,
                error: None,
                icons,
            },
            Err(err) => McpTestResult {
                success: false,
                tools: Vec::new(),
                error: Some(err),
                icons: Vec::new(),
            },
        },
    )
}

#[tauri::command]
pub fn chat_mcp_import_json(path: String) -> McpImportResult {
    let raw = match fs::read_to_string(&path) {
        Ok(raw) => raw,
        Err(err) => {
            return McpImportResult {
                success: false,
                servers: Vec::new(),
                error: Some(format!("Read mcp.json failed: {err}")),
            }
        }
    };
    let parsed: CursorMcpJson = match serde_json::from_str(&raw) {
        Ok(parsed) => parsed,
        Err(err) => {
            return McpImportResult {
                success: false,
                servers: Vec::new(),
                error: Some(format!("Parse mcp.json failed: {err}")),
            }
        }
    };

    let servers = parsed
        .mcp_servers
        .into_iter()
        .map(|(name, server)| ChatMcpServer {
            id: format!("mcp-{}", uuid::Uuid::new_v4()),
            name,
            enabled: false,
            transport: normalize_imported_transport(&server),
            url: server.url,
            command: server.command,
            args: server.args,
            env: server.env,
            headers: server.headers,
            cwd: server.cwd,
            enabled_tools: Vec::new(),
            connector_id: None,
            auth: None,
        })
        .collect();

    McpImportResult {
        success: true,
        servers,
        error: None,
    }
}

/// 一个 CLI 的 MCP 扫描结果。`available` = 该 CLI 的配置文件存在（与是否解析出
/// server 无关）；解析失败降级为 `available:true, servers:[]`，不炸整个扫描。
#[derive(Debug, Clone, Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct CliMcpGroup {
    available: bool,
    servers: Vec<ChatMcpServer>,
}

/// 四个本地 CLI（Claude Code / Codex / OpenCode / Pi）的 MCP 扫描结果。
#[derive(Debug, Clone, Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct CliImportScan {
    claude: CliMcpGroup,
    codex: CliMcpGroup,
    opencode: CliMcpGroup,
    pi: CliMcpGroup,
}

/// Codex `~/.codex/config.toml` 的 `[mcp_servers.<name>]` 子表（全 stdio）。
/// 忽略 `enabled` / `startup_timeout_sec` 等字段。
#[derive(Debug, Deserialize)]
struct CodexMcpServer {
    #[serde(default)]
    command: String,
    #[serde(default)]
    args: Vec<String>,
    #[serde(default)]
    env: HashMap<String, String>,
    #[serde(default)]
    cwd: Option<String>,
}

#[derive(Debug, Deserialize)]
struct CodexConfig {
    #[serde(default)]
    mcp_servers: HashMap<String, CodexMcpServer>,
}

/// OpenCode `~/.config/opencode/opencode.json` 的 `mcp.<name>`。
/// `type:"local"` → stdio（`command` 是 `[cmd, ...args]` 数组）；
/// `type:"remote"` → streamable_http（`url` + `headers`）。
#[derive(Debug, Deserialize)]
struct OpencodeMcpServer {
    #[serde(default, rename = "type")]
    server_type: Option<String>,
    #[serde(default)]
    command: Vec<String>,
    #[serde(default)]
    environment: HashMap<String, String>,
    #[serde(default)]
    url: String,
    #[serde(default)]
    headers: HashMap<String, String>,
}

#[derive(Debug, Deserialize)]
struct OpencodeConfig {
    #[serde(default)]
    mcp: HashMap<String, OpencodeMcpServer>,
}

/// 组装一条导入用的 `ChatMcpServer`：新 uuid、默认停用、无连接器/认证。
fn imported_mcp_server(
    name: String,
    transport: String,
    url: String,
    command: String,
    args: Vec<String>,
    env: HashMap<String, String>,
    headers: HashMap<String, String>,
    cwd: Option<String>,
) -> ChatMcpServer {
    ChatMcpServer {
        id: format!("mcp-{}", uuid::Uuid::new_v4()),
        name,
        enabled: false,
        transport,
        url,
        command,
        args,
        env,
        headers,
        cwd,
        enabled_tools: Vec::new(),
        connector_id: None,
        auth: None,
    }
}

/// 读 `~/.claude.json` 顶层 `mcpServers`（schema 同 Cursor mcp.json）。跳过
/// `projects[*].mcpServers`。文件缺失 → `available:false`；解析失败 → 空组。
fn parse_claude_mcp(home: &Path) -> CliMcpGroup {
    let path = home.join(".claude.json");
    if !path.exists() {
        return CliMcpGroup::default();
    }
    let servers = fs::read_to_string(&path)
        .ok()
        .and_then(|raw| serde_json::from_str::<CursorMcpJson>(&raw).ok())
        .map(|parsed| {
            parsed
                .mcp_servers
                .into_iter()
                .map(|(name, server)| {
                    imported_mcp_server(
                        name,
                        normalize_imported_transport(&server),
                        server.url,
                        server.command,
                        server.args,
                        server.env,
                        server.headers,
                        server.cwd,
                    )
                })
                .collect()
        })
        .unwrap_or_default();
    CliMcpGroup {
        available: true,
        servers,
    }
}

/// 读 `~/.codex/config.toml` 的 `[mcp_servers.*]`（全 stdio）。
fn parse_codex_mcp(home: &Path) -> CliMcpGroup {
    let path = home.join(".codex").join("config.toml");
    if !path.exists() {
        return CliMcpGroup::default();
    }
    let servers = fs::read_to_string(&path)
        .ok()
        .and_then(|raw| toml::from_str::<CodexConfig>(&raw).ok())
        .map(|parsed| {
            parsed
                .mcp_servers
                .into_iter()
                .map(|(name, server)| {
                    imported_mcp_server(
                        name,
                        "stdio".to_string(),
                        String::new(),
                        server.command,
                        server.args,
                        server.env,
                        HashMap::new(),
                        server.cwd,
                    )
                })
                .collect()
        })
        .unwrap_or_default();
    CliMcpGroup {
        available: true,
        servers,
    }
}

/// 读 `~/.config/opencode/opencode.json` 的 `mcp.*`（local→stdio / remote→http）。
fn parse_opencode_mcp(home: &Path) -> CliMcpGroup {
    let path = home.join(".config").join("opencode").join("opencode.json");
    if !path.exists() {
        return CliMcpGroup::default();
    }
    let servers = fs::read_to_string(&path)
        .ok()
        .and_then(|raw| serde_json::from_str::<OpencodeConfig>(&raw).ok())
        .map(|parsed| {
            parsed
                .mcp
                .into_iter()
                .map(|(name, server)| {
                    let is_remote = server
                        .server_type
                        .as_deref()
                        .map(|kind| kind.eq_ignore_ascii_case("remote"))
                        .unwrap_or(false);
                    if is_remote {
                        imported_mcp_server(
                            name,
                            "streamable_http".to_string(),
                            server.url,
                            String::new(),
                            Vec::new(),
                            HashMap::new(),
                            server.headers,
                            None,
                        )
                    } else {
                        let mut parts = server.command.into_iter();
                        let command = parts.next().unwrap_or_default();
                        let args = parts.collect::<Vec<_>>();
                        imported_mcp_server(
                            name,
                            "stdio".to_string(),
                            String::new(),
                            command,
                            args,
                            server.environment,
                            HashMap::new(),
                            None,
                        )
                    }
                })
                .collect()
        })
        .unwrap_or_default();
    CliMcpGroup {
        available: true,
        servers,
    }
}

/// 读 Pi 用户级 MCP 配置。自有层认 `PI_CODING_AGENT_DIR`（否则 `~/.pi/agent/mcp.json`），
/// 再合并 `~/.config/mcp/mcp.json` 与 `~/.agents` 共享层；按优先级去重，单层解析失败跳过。
fn parse_pi_mcp(home: &Path) -> CliMcpGroup {
    let agent_dir = std::env::var_os("PI_CODING_AGENT_DIR")
        .filter(|value| !value.is_empty())
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| home.join(".pi").join("agent"));
    parse_pi_mcp_layers([
        agent_dir.join("mcp.json"),
        home.join(".config").join("mcp").join("mcp.json"),
        home.join(".agents").join("mcp.json"),
        home.join(".agents").join("mcp").join("mcp.json"),
    ])
}

fn parse_pi_mcp_layers(candidates: impl IntoIterator<Item = std::path::PathBuf>) -> CliMcpGroup {
    let mut available = false;
    let mut seen = std::collections::HashSet::new();
    let mut servers = Vec::new();
    for path in candidates {
        if !path.exists() {
            continue;
        }
        available = true;
        let Some(parsed) = fs::read_to_string(&path)
            .ok()
            .and_then(|raw| serde_json::from_str::<CursorMcpJson>(&raw).ok())
        else {
            continue;
        };
        // HashMap 迭代序随机，排序保证扫描结果稳定。
        let mut entries: Vec<_> = parsed.mcp_servers.into_iter().collect();
        entries.sort_by(|a, b| a.0.cmp(&b.0));
        for (name, server) in entries {
            if !seen.insert(name.clone()) {
                continue;
            }
            servers.push(imported_mcp_server(
                name,
                normalize_imported_transport(&server),
                server.url,
                server.command,
                server.args,
                server.env,
                server.headers,
                server.cwd,
            ));
        }
    }
    CliMcpGroup { available, servers }
}

/// 扫描本机已安装的 Claude Code / Codex / OpenCode / Pi 配置，解析出可导入的
/// MCP 服务器（按 CLI 分组）。缺配置文件 = 该组 `available:false`；单个 CLI
/// 解析失败降级为空组，绝不 panic、绝不返回 Err。
#[tauri::command]
pub fn chat_cli_import_scan() -> CliImportScan {
    let Some(base) = directories::BaseDirs::new() else {
        return CliImportScan::default();
    };
    let home = base.home_dir();
    CliImportScan {
        claude: parse_claude_mcp(home),
        codex: parse_codex_mcp(home),
        opencode: parse_opencode_mcp(home),
        pi: parse_pi_mcp(home),
    }
}

/// 单个连接器工具的元信息（名称 + 描述），给连接器详情面板的工具列表用。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConnectorToolInfo {
    pub name: String,
    pub description: String,
}

/// 列出某个 MCP server 的工具（含描述）。连接器详情面板用来渲染「工具」列表
/// 与逐工具允许/停用开关。不按 enabled_tools 过滤——前端需要拿到全部工具名
/// 才能正确展开/收拢白名单。
#[tauri::command]
pub async fn chat_mcp_list_tool_defs(
    app: AppHandle,
    state: State<'_, AppState>,
    server_id: String,
) -> Result<Vec<ConnectorToolInfo>, String> {
    let settings = state.settings_read().clone();
    let server = settings
        .chat_tools
        .servers
        .iter()
        .find(|server| server.id == server_id)
        .cloned()
        .ok_or_else(|| "MCP server is missing".to_string())?;
    let tools = state.mcp_list_tools(Some(&app), &server).await?;
    Ok(tools
        .into_iter()
        .map(|tool| ConnectorToolInfo {
            name: tool.name,
            description: tool.description,
        })
        .collect())
}

/// 读取某个 MCP server 的持久连接状态快照（状态点 / handshake 次数 / stderr 尾巴）。
#[tauri::command]
pub async fn chat_mcp_server_status(
    state: State<'_, AppState>,
    server_id: String,
) -> Result<crate::mcp::manager::McpServerStatusSnapshot, String> {
    Ok(state.mcp_server_state(&server_id).await)
}

/// 主动断开某个 MCP server 的持久会话（重连按钮）：下次调用透明重连。
#[tauri::command]
pub async fn chat_mcp_reload_server(
    app: AppHandle,
    state: State<'_, AppState>,
    server_id: String,
) -> Result<(), String> {
    state.mcp_reload_server(Some(&app), &server_id).await;
    Ok(())
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct McpAppLoadedResource {
    pub preview_id: String,
    pub mime_type: String,
    pub prefers_border: bool,
}

fn find_runtime_mcp_server(settings: &Settings, server_id: &str) -> Result<ChatMcpServer, String> {
    settings
        .chat_tools
        .servers
        .iter()
        .find(|server| server.id == server_id && mcp_server_is_runtime_eligible(server))
        .cloned()
        .ok_or_else(|| "MCP server is disabled or missing".to_string())
}

fn is_mcp_app_html_mime(mime: Option<&str>) -> bool {
    match mime.map(str::trim) {
        None | Some("") => true,
        Some(value) => {
            let lower = value.to_ascii_lowercase();
            lower == "text/html" || lower.starts_with("text/html;")
        }
    }
}

pub(crate) fn extract_mcp_app_resource(
    contents: &[kivio_agent_sdk::mcp::McpResourceContents],
) -> Result<(String, String, Option<String>, bool), String> {
    use base64::Engine as _;
    use kivio_agent_sdk::mcp::McpResourceContents;

    let item = contents
        .first()
        .ok_or_else(|| "MCP App resource returned empty contents".to_string())?;
    let (html, mime_type, meta) = match item {
        McpResourceContents::Text {
            mime_type,
            text,
            meta,
            ..
        } => {
            if !is_mcp_app_html_mime(mime_type.as_deref()) {
                return Err(format!(
                    "Unsupported MCP App MIME type: {}",
                    mime_type.as_deref().unwrap_or("")
                ));
            }
            (
                text.clone(),
                mime_type
                    .clone()
                    .filter(|value| !value.trim().is_empty())
                    .unwrap_or_else(|| "text/html;profile=mcp-app".to_string()),
                meta.as_ref(),
            )
        }
        McpResourceContents::Blob {
            mime_type,
            blob,
            meta,
            ..
        } => {
            if !is_mcp_app_html_mime(mime_type.as_deref()) {
                return Err(format!(
                    "Unsupported MCP App MIME type: {}",
                    mime_type.as_deref().unwrap_or("")
                ));
            }
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(blob.trim())
                .map_err(|error| format!("Invalid MCP App base64 resource: {error}"))?;
            let text = String::from_utf8(bytes)
                .map_err(|error| format!("MCP App resource is not valid UTF-8 HTML: {error}"))?;
            (
                text,
                mime_type
                    .clone()
                    .filter(|value| !value.trim().is_empty())
                    .unwrap_or_else(|| "text/html;profile=mcp-app".to_string()),
                meta.as_ref(),
            )
        }
    };
    let ui_meta = meta.and_then(|value| value.get("ui"));
    let csp = Some(crate::html_preview::build_mcp_app_csp(
        ui_meta.and_then(|ui| ui.get("csp")),
    ));
    let prefers_border = ui_meta
        .and_then(|ui| ui.get("prefersBorder"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    Ok((html, mime_type, csp, prefers_border))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct McpAppOrigin {
    conversation_id: String,
    server_id: String,
    resource_uri: String,
    origin_tool_call_id: String,
}

async fn resolve_mcp_app_origin(
    app: &AppHandle,
    state: &AppState,
    origin: &McpAppOrigin,
) -> Result<(ChatMcpServer, String, bool), String> {
    let conversation = crate::chat::repository::repository(app)
        .get(app, &origin.conversation_id)
        .await
        .map_err(crate::chat::repository::repository_error)?;
    let matches_call = |call: &&crate::chat::types::ToolCallRecord| {
        call.id == origin.origin_tool_call_id
            && call.source == "mcp"
            && call.status == ToolCallStatus::Success
            && call.server_id.as_deref() == Some(origin.server_id.as_str())
            && call.structured_content.as_ref().is_some_and(|result| {
                result["type"] == "mcp_app"
                    && result["serverId"] == origin.server_id.as_str()
                    && result["resourceUri"] == origin.resource_uri.as_str()
            })
    };
    let tool_name = conversation
        .messages
        .iter()
        .flat_map(|message| &message.tool_calls)
        .find(matches_call)
        .map(|call| call.name.clone())
        .or_else(|| {
            if !state
                .chat_runtime()
                .has_active_reply(&origin.conversation_id)
            {
                return None;
            }
            crate::chat::draft_journal::latest_drafts_for(app, &origin.conversation_id)
                .iter()
                .flat_map(|message| &message.tool_calls)
                .find(matches_call)
                .map(|call| call.name.clone())
        })
        .ok_or("MCP App must belong to a tool result in this conversation")?;
    let settings = state.settings_read().clone();
    if crate::chat::commands::allowed_mcp_server_ids(&conversation, &settings)
        .is_some_and(|allowed| !allowed.contains(&origin.server_id))
    {
        return Err("This conversation does not allow the MCP App server".into());
    }
    let server = find_runtime_mcp_server(&settings, &origin.server_id)?;
    let read_only =
        conversation.archived || crate::chat::orchestration::is_read_only(&conversation);
    Ok((server, tool_name, read_only))
}

#[tauri::command]
pub(crate) async fn mcp_app_load_resource(
    app: AppHandle,
    state: State<'_, AppState>,
    origin: McpAppOrigin,
) -> Result<McpAppLoadedResource, String> {
    let uri = origin.resource_uri.as_str();
    if !uri.starts_with("ui://") || uri.len() <= "ui://".len() {
        return Err("MCP App resource URI must start with ui://".to_string());
    }
    let (server, tool_name, _) = resolve_mcp_app_origin(&app, &state, &origin).await?;
    let declares_resource = state
        .mcp_list_tools(Some(&app), &server)
        .await?
        .iter()
        .any(|tool| {
            tool.name == tool_name
                && super::types::mcp_app_resource_uri_from_meta(tool.meta.as_ref()).as_deref()
                    == Some(uri)
        });
    if !declares_resource || !mcp_server_tool_enabled(&server, &tool_name) {
        return Err("The MCP App resource is no longer available".into());
    }
    let connection = state
        .mcp_resource_connection(Some(&app), &server, &[server.id.clone()])
        .await?;
    let contents = connection.read_resource_once(uri).await?;
    let (html, mime_type, csp, prefers_border) = extract_mcp_app_resource(&contents)?;
    let preview_id = crate::html_preview::create_html_preview_with_csp(html, csp)?;
    Ok(McpAppLoadedResource {
        preview_id,
        mime_type,
        prefers_border,
    })
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct McpAppToolRequest {
    origin: McpAppOrigin,
    tool_name: String,
    #[serde(default)]
    arguments: serde_json::Map<String, Value>,
}

#[tauri::command]
pub(crate) async fn mcp_app_call_tool(
    app: AppHandle,
    state: State<'_, AppState>,
    request: McpAppToolRequest,
) -> Result<Value, String> {
    let tool_name = request.tool_name.trim();
    if tool_name.is_empty() {
        return Err("Tool name must not be empty".to_string());
    }
    let (server, origin_tool_name, read_only) =
        resolve_mcp_app_origin(&app, &state, &request.origin).await?;
    if !mcp_server_tool_enabled(&server, &origin_tool_name)
        || !mcp_server_tool_enabled(&server, tool_name)
    {
        return Err("This MCP tool is disabled".into());
    }
    let tool = state
        .mcp_list_tools(Some(&app), &server)
        .await?
        .into_iter()
        .find(|tool| tool.name == tool_name && mcp_tool_visible_to(tool, "app"))
        .ok_or_else(|| "This tool is not available to MCP Apps".to_string())?;
    let args = Value::Object(request.arguments);
    if read_only && !tool_definition_from_mcp(&server, tool).is_read_only_call(&args) {
        return Err("This conversation allows only read-only MCP tool calls".into());
    }
    let result = state
        .mcp_call_tool(Some(&app), &server, tool_name, args, None)
        .await?;
    Ok(result.raw)
}

pub async fn call_tool(
    app: &AppHandle,
    state: &AppState,
    tool: &ChatToolDefinition,
    arguments: Value,
    skill_context: Option<&crate::skills::SkillRunContext>,
    native_ctx: Option<NativeToolContext<'_>>,
) -> Result<McpToolCallResult, String> {
    #[cfg(all(debug_assertions, target_os = "windows"))]
    crate::chat::probe::log_stack("tool registry entered");
    if tool.source == "native" {
        return call_native_tool(app, state, tool, arguments, native_ctx).await;
    }

    if tool.source == "skill" {
        return call_skill_tool(app, state, tool, arguments, skill_context).await;
    }

    if tool.source == "mixer" {
        return call_mixer_tool(app, state, tool, arguments, native_ctx).await;
    }

    let server_id = tool
        .server_id
        .as_deref()
        .ok_or_else(|| "MCP tool has no server id".to_string())?;
    let settings = state.settings_read().clone();
    let server = settings
        .chat_tools
        .servers
        .iter()
        .find(|server| server.id == server_id && mcp_server_is_runtime_eligible(server))
        .cloned()
        .ok_or_else(|| "MCP server is disabled or missing".to_string())?;
    let progress = native_ctx.as_ref().and_then(|ctx| ctx.progress.as_ref());
    let redactions = native_ctx.as_ref().and_then(|ctx| ctx.vault_redactions);
    let report_progress = |output: String| {
        if let Some(progress) = progress {
            progress.report_output(match redactions {
                Some(redactions) => {
                    crate::chat::tool_runtime::redact_vault_secrets(&output, redactions)
                }
                None => output,
            });
        }
    };
    // 走持久连接池：复用长连接、liveness 探活 + 透明重连、按 server_id 隔离。
    let mut result = state
        .mcp_manager()
        .mcp_call_tool(
            Some(app),
            &server,
            &tool.name,
            arguments.clone(),
            native_ctx.as_ref().and_then(|ctx| ctx.control.as_ref()),
            progress.map(|_| &report_progress as &(dyn Fn(String) + Sync)),
        )
        .await?;
    crate::chat::tool_output::redact_mcp_output(&mut result, redactions);
    // R1：MCP 工具结果里的图片 artifact 直达模型——vision 主模型直喂原图，
    // 纯文本主模型走辅助视觉模型审查向分析（R2）。通用于所有 MCP server，非
    // officecli 专属；无 native_ctx（如独立调用场景）时无法解析会话 provider/
    // model，直接跳过，保留 client.rs 生成的 `[image: <mime>]` 占位符。
    if let Some(ctx) = native_ctx.as_ref() {
        crate::chat::commands::attach_image_artifacts_for_model(
            app,
            &settings,
            &ctx.conversation_id,
            &ctx.message_id,
            ctx.provider,
            ctx.model,
            &mut result,
        )
        .await;
    }
    // OfficeCLI 插件：文档写/改成功后默认拉起 live preview（浏览器实时看）
    if let Some(note) =
        crate::plugins::note_after_officecli_tool(app, state, tool, &arguments, &result)
    {
        if result.content.trim().is_empty() {
            result.content = note;
        } else {
            result.content = format!("{}\n\n{note}", result.content.trim_end());
        }
    }
    Ok(result)
}

/// 一次性列出某个 server 的工具。给设置页的「测试连接」按钮用 —— 测的是**还没保存**
/// 的草稿配置，所以刻意不进连接池。
///
/// 整体套一层超时：rmcp 的握手本身不带超时，死服务器会把设置页挂死。这里取消 future
/// 是安全的（连接建完就拆，握手和 tools/list 都是幂等读），和 `tools/call` 不同。
async fn list_server_tools(
    http: &reqwest::Client,
    server: &ChatMcpServer,
    timeout_ms: u64,
) -> Result<(Vec<ChatToolDefinition>, Vec<super::icons::McpIconImage>), String> {
    let (tools, info) = tokio::time::timeout(
        Duration::from_millis(timeout_ms.max(1_000)),
        super::conn::inspect_server_once(server, http),
    )
    .await
    .map_err(|_| format!("MCP connection to {} timed out", server.name))??;
    let icons = if let Some(info) = info {
        let origin = if server.transport == "streamable_http" {
            Some(server.url.as_str())
        } else {
            info.website_url.as_deref()
        };
        super::icons::load_icons(info.icons.as_deref().unwrap_or_default(), origin).await
    } else {
        Vec::new()
    };
    Ok((tools_from_mcp(server, tools), icons))
}

fn normalize_imported_transport(server: &CursorMcpServer) -> String {
    let raw = server
        .transport
        .as_deref()
        .or(server.server_type.as_deref())
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    if raw == "http" || raw == "sse" || raw == "streamable_http" || !server.url.trim().is_empty() {
        "streamable_http".to_string()
    } else {
        "stdio".to_string()
    }
}

pub(crate) fn mcp_server_is_runtime_eligible(server: &ChatMcpServer) -> bool {
    if !server.enabled || crate::app_mcp::is_server_name(&server.id) {
        return false;
    }
    // Package ownership must be resolved before the broader catalog-plugin prefix.
    // Use the same owner switch as package skills and lifecycle reconciliation.
    if let Some(package_id) = server
        .connector_id
        .as_deref()
        .and_then(|connector_id| connector_id.strip_prefix("plugin:package:"))
    {
        return crate::plugins::packages::owner_enabled(package_id);
    }
    if let Some(plugin_id) = server
        .connector_id
        .as_deref()
        .and_then(|connector_id| connector_id.strip_prefix("plugin:"))
    {
        return crate::plugins::is_enabled(plugin_id) && crate::plugins::is_installed(plugin_id);
    }
    true
}

fn eligible_mcp_servers(settings: &crate::settings::Settings) -> Vec<&ChatMcpServer> {
    if !settings.chat_tools.enabled {
        return Vec::new();
    }
    settings
        .chat_tools
        .servers
        .iter()
        .filter(|server| mcp_server_is_runtime_eligible(server))
        .collect()
}

/// 从未成功连接过（Error 态且无缓存工具）的已启用 server 说明，注入系统提示词：
/// 让模型知道这些 server 已配置但当前不可用，而不是"不存在"。无此类 server ⇒ None。
pub fn unavailable_mcp_servers_note(names: &[String]) -> Option<String> {
    if names.is_empty() {
        return None;
    }
    Some(format!(
        "MCP servers configured but currently unreachable (connection failed, tools unavailable): {}. \
         If the user asks about these tools, tell them the server is configured but failing to \
         connect (they can check it in Settings) ? do not claim the tool does not exist.",
        names.join(", ")
    ))
}

fn tinyfish_mcp_configured(settings: &crate::settings::Settings) -> bool {
    let url = settings.lens.web_search.tinyfish_mcp_url.trim();
    if url.is_empty() {
        return false;
    }
    if settings
        .lens
        .web_search
        .tinyfish_mcp_auth
        .as_ref()
        .is_some_and(|auth| !auth.access_token.trim().is_empty())
    {
        return true;
    }
    let normalized = url.trim_end_matches('/');
    settings.chat_tools.servers.iter().any(|server| {
        if server.url.trim().trim_end_matches('/') != normalized {
            return false;
        }
        server
            .headers
            .get("Authorization")
            .is_some_and(|value| !value.trim().is_empty())
            || server
                .auth
                .as_ref()
                .is_some_and(|auth| !auth.access_token.trim().is_empty())
    })
}

pub(crate) fn web_search_provider_configured(
    settings: &crate::settings::Settings,
    provider: WebSearchProvider,
) -> bool {
    match provider {
        WebSearchProvider::Tavily => !settings.lens.web_search.tavily_api_key.trim().is_empty(),
        WebSearchProvider::Exa => !settings.lens.web_search.exa_api_key.trim().is_empty(),
        WebSearchProvider::ExaMcp => !settings.lens.web_search.exa_mcp_url.trim().is_empty(),
        WebSearchProvider::Ollama => !settings.lens.web_search.ollama_api_key.trim().is_empty(),
        WebSearchProvider::Grok => !settings.lens.web_search.grok_api_key.trim().is_empty(),
        WebSearchProvider::Deepseek => !settings.lens.web_search.deepseek_api_key.trim().is_empty(),
        WebSearchProvider::Brave => !settings.lens.web_search.brave_api_key.trim().is_empty(),
        WebSearchProvider::Serper => !settings.lens.web_search.serper_api_key.trim().is_empty(),
        WebSearchProvider::Bocha => !settings.lens.web_search.bocha_api_key.trim().is_empty(),
        WebSearchProvider::Zhipu => !settings.lens.web_search.zhipu_api_key.trim().is_empty(),
        WebSearchProvider::Tinyfish => !settings.lens.web_search.tinyfish_api_key.trim().is_empty(),
        WebSearchProvider::TinyfishMcp => tinyfish_mcp_configured(settings),
        WebSearchProvider::Searxng => !settings.lens.web_search.searxng_base_url.trim().is_empty(),
        WebSearchProvider::Kimi => !settings.lens.web_search.kimi_api_key.trim().is_empty(),
        // Keyless public endpoint: always usable.
        WebSearchProvider::Keenable => true,
        WebSearchProvider::Specstream => !settings
            .lens
            .web_search
            .specstream_api_key
            .trim()
            .is_empty(),
        WebSearchProvider::Sofya => !settings.lens.web_search.sofya_api_key.trim().is_empty(),
        WebSearchProvider::Unknown => false,
    }
}

pub(crate) fn web_search_configured(settings: &crate::settings::Settings) -> bool {
    web_search_provider_configured(settings, settings.lens.web_search.provider)
}

pub(crate) fn web_fetch_configured(settings: &crate::settings::Settings) -> bool {
    crate::web_search::resolved_fetch_provider(&settings.lens.web_search)
        .is_some_and(|provider| web_search_provider_configured(settings, provider))
}

async fn call_mixer_tool(
    app: &AppHandle,
    state: &AppState,
    tool: &ChatToolDefinition,
    arguments: Value,
    native_ctx: Option<NativeToolContext<'_>>,
) -> Result<McpToolCallResult, String> {
    match tool.name.as_str() {
        "mixer_generate_image" => {
            let conversation_id = native_ctx.as_ref().map(|ctx| ctx.conversation_id.as_str());
            crate::chat::image_generation::tool_generate_image(
                app,
                state,
                conversation_id,
                &arguments,
            )
            .await
        }
        other => Err(format!("Unknown mixer tool: {other}")),
    }
}

async fn call_skill_tool(
    app: &AppHandle,
    state: &AppState,
    tool: &ChatToolDefinition,
    arguments: Value,
    skill_context: Option<&crate::skills::SkillRunContext>,
) -> Result<McpToolCallResult, String> {
    let settings = state.settings_read().clone();
    let skill_name = crate::skills::extract_skill_name(&arguments)?;
    if tool.name != "skill" {
        return Err(format!("Unknown skill tool: {}", tool.name));
    }
    let context = if let Some(context) = skill_context {
        context.clone()
    } else {
        let app = app.clone();
        let paths = settings.chat_tools.skill_scan_paths.clone();
        let registry = tauri::async_runtime::spawn_blocking(move || {
            crate::skills::build_registry(&app, &paths)
        })
        .await
        .map_err(|e| e.to_string())??;
        crate::skills::for_run(std::sync::Arc::new(registry))
    };
    let record = context
        .registry()
        .find(&skill_name)
        .ok_or_else(|| format!("Skill not found: {skill_name}"))?;
    if let Some(err) = crate::settings::skill_global_unavailable_error(
        &settings.chat_tools,
        &record.meta.id,
        &skill_name,
    ) {
        return Err(err);
    }
    let output =
        kivio_agent_sdk::tools::call_typed(&crate::skills::SkillTool::new(context), arguments)
            .await
            .map_err(|error| error.to_string())?;

    Ok(McpToolCallResult {
        content: output.content,
        is_error: output.is_error,
        raw: Value::Null,
        artifacts: output.host_data,
        structured_content: output.structured_content,
        follow_up_user_messages: Vec::new(),
    })
}

pub fn skill_runtime_tools_enabled(settings: &crate::settings::Settings) -> bool {
    settings.chat_tools.native_tools.skill_runtime
}

pub fn list_skill_tool_defs(settings: &crate::settings::Settings) -> Vec<ChatToolDefinition> {
    if skill_runtime_tools_enabled(settings) {
        native_skill_tools()
    } else {
        Vec::new()
    }
}

async fn call_native_tool(
    app: &AppHandle,
    state: &AppState,
    tool: &ChatToolDefinition,
    arguments: Value,
    native_ctx: Option<NativeToolContext<'_>>,
) -> Result<McpToolCallResult, String> {
    use super::native_registry::{find_entry, text_tool_result, NativeCallCtx, NativeToolCall};

    #[cfg(all(debug_assertions, target_os = "windows"))]
    crate::chat::probe::log_stack("native tool entered");

    let Some(entry) = find_entry(&tool.name) else {
        return Err(format!("Unknown native tool: {}", tool.name));
    };

    // Conversation-scoped tools (todo) run before workspace resolution: they
    // only need the conversation id and must not fail when the conversation
    // project cannot be resolved.
    if let NativeToolCall::Conversation(handler) = &entry.call {
        let ctx = native_ctx
            .as_ref()
            .ok_or_else(|| format!("{} requires a conversation context", entry.name))?;
        let mut result = handler(app, ctx, &tool.name, arguments).await?;
        if tool.name == crate::html_render::HTML_PREVIEW_TOOL && !result.artifacts.is_empty() {
            let settings = state.settings_read().clone();
            crate::chat::commands::attach_image_artifacts_for_model(
                app,
                &settings,
                &ctx.conversation_id,
                &ctx.message_id,
                ctx.provider,
                ctx.model,
                &mut result,
            )
            .await;
        }
        return Ok(result);
    }
    if let NativeToolCall::SubAgent(handler) = &entry.call {
        // Sub-agent management tools manage agents, not files: dispatch before
        // workspace resolution with the parent run context.
        let ctx = native_ctx
            .as_ref()
            .ok_or_else(|| format!("{} requires an agent context", entry.name))?;
        return handler(crate::chat::sub_agent::SubAgentCallCtx {
            app,
            state,
            native_ctx: ctx,
            arguments: &arguments,
        })
        .await;
    }
    if matches!(entry.call, NativeToolCall::HostMediated) {
        // ask_user is host-mediated in chat/agent/execute.rs and must never
        // reach the registry dispatcher; keep the legacy fallback wording.
        return Err(format!("Unknown native tool: {}", tool.name));
    }

    if tool.name == "write" {
        if arguments
            .get("path")
            .and_then(Value::as_str)
            .is_some_and(|path| path.starts_with("tool://"))
        {
            return Err("tool:// execution requires the run tool executor".into());
        }
        if let Some(path) = arguments
            .get("path")
            .and_then(Value::as_str)
            .filter(|path| path.starts_with("agent://"))
        {
            let ctx = native_ctx
                .as_ref()
                .ok_or("write agent:// requires an agent context")?;
            let sender = state.sub_agents.owner_for_run(&ctx.run_id);
            if ctx.depth > 0 && sender == crate::chat::sub_agent::MAIN_AGENT_ID {
                return Err("The sending agent is no longer active".into());
            }
            let content = arguments
                .get("content")
                .and_then(Value::as_str)
                .ok_or("Agent messages require text content")?;
            let runtime_conversation = state
                .sub_agents
                .registry
                .find_by_run(&ctx.run_id)
                .filter(|(root, _)| root == &ctx.conversation_id)
                .and_then(|(root, id)| state.sub_agents.registry.get(&root, &id))
                .map_or_else(
                    || ctx.conversation_id.clone(),
                    |record| record.child_conversation_id,
                );
            if !state
                .chat_runtime()
                .is_generation_active(&runtime_conversation, ctx.generation)
            {
                return Err("cancelled".into());
            }
            let receipt = tokio::select! {
                biased;
                _ = state.chat_runtime().wait_for_generation_inactive(&runtime_conversation, ctx.generation) => return Err("cancelled".into()),
                receipt = crate::chat::sub_agent::irc::send(app, &ctx.conversation_id, &sender, path, content) => receipt?,
            };
            return Ok(McpToolCallResult {
                content: serde_json::to_string(&receipt).map_err(|error| error.to_string())?,
                structured_content: Some(
                    serde_json::to_value(&receipt).map_err(|error| error.to_string())?,
                ),
                is_error: receipt.status == "failed",
                ..Default::default()
            });
        }
    }
    if tool.name == "read" {
        if let Some(path) = arguments.get("path").and_then(Value::as_str) {
            if path.starts_with("tool://") {
                let ctx = native_ctx
                    .as_ref()
                    .ok_or("read tool:// requires an agent context")?;
                let content = crate::chat::tool_on_demand::read(ctx.run_tools, path)?;
                return read_file_tool_result(crate::native_tools::read_text_content(
                    path, content, &arguments,
                )?);
            }
            if path.starts_with("mcp://") {
                let ctx = native_ctx
                    .as_ref()
                    .ok_or("read mcp:// requires an agent context")?;
                let content = crate::chat::runtime_injections::mcp::read(app, ctx, path).await?;
                return read_file_tool_result(crate::native_tools::read_text_content(
                    path, content, &arguments,
                )?);
            }
            if path.starts_with("proc://") {
                let ctx = native_ctx
                    .as_ref()
                    .ok_or("read proc:// requires an agent context")?;
                let content = crate::chat::sub_agent::services::read(
                    app,
                    &ctx.conversation_id,
                    &ctx.run_id,
                    path,
                )
                .await?;
                return read_file_tool_result(crate::native_tools::read_text_content(
                    path, content, &arguments,
                )?);
            }
            if path.starts_with("agent://") || path.starts_with("history://") {
                let ctx = native_ctx.as_ref().ok_or_else(|| {
                    "read requires an agent context for internal URLs".to_string()
                })?;
                let content =
                    crate::chat::sub_agent::urls::read(app, &ctx.conversation_id, path).await?;
                return read_file_tool_result(crate::native_tools::read_text_content(
                    path, content, &arguments,
                )?);
            }
        }
    }

    let settings = state.settings_read().clone();
    let workspace = resolve_native_workspace(
        app,
        &settings.chat_tools.native_tools.working_directory,
        native_ctx
            .as_ref()
            .map(|ctx| (ctx.conversation_id.as_str(), ctx.run_id.as_str())),
    )
    .await?;

    let mut result = match &entry.call {
        NativeToolCall::SyncText(call) => Ok(text_tool_result(call(&workspace, &arguments)?)),
        NativeToolCall::SyncResult(call) => call(&workspace, &arguments),
        NativeToolCall::BlockingText(call) => {
            let content = run_blocking_file_mutation(&workspace, &arguments, *call).await?;
            Ok(text_tool_result(content))
        }
        NativeToolCall::BlockingMutation(call) => {
            let result = run_blocking_file_mutation(&workspace, &arguments, *call).await?;
            super::native_registry::notify_lsp_for_mutation(
                &NativeCallCtx {
                    app,
                    state,
                    settings: &settings,
                    workspace: &workspace,
                    arguments: &arguments,
                    native_ctx: native_ctx.as_ref(),
                },
                &result,
            )
            .await;
            file_mutation_tool_result(result)
        }
        NativeToolCall::Async(call) => {
            call(NativeCallCtx {
                app,
                state,
                settings: &settings,
                workspace: &workspace,
                arguments: &arguments,
                native_ctx: native_ctx.as_ref(),
            })
            .await
        }
        NativeToolCall::Conversation(_)
        | NativeToolCall::HostMediated
        | NativeToolCall::SubAgent(_) => unreachable!(),
    }?;
    if tool.name == "write" {
        if let Some(artifact) =
            delivery_artifact_for_write(&workspace, &arguments, native_ctx.as_ref())
        {
            result.artifacts.push(artifact);
        }
    }
    Ok(result)
}

/// Runs a file mutation tool on the blocking thread pool so in-process path
/// lock waits (`Condvar::wait`) and large synchronous IO do not stall tokio
/// runtime workers.
async fn run_blocking_file_mutation<T, F>(
    workspace: &NativeToolWorkspace,
    arguments: &Value,
    mutate: F,
) -> Result<T, String>
where
    T: Send + 'static,
    F: FnOnce(&NativeToolWorkspace, &Value) -> Result<T, String> + Send + 'static,
{
    let workspace = workspace.clone();
    let arguments = arguments.clone();
    tokio::task::spawn_blocking(move || mutate(&workspace, &arguments))
        .await
        .map_err(|err| format!("File mutation task failed: {err}"))?
}

pub fn file_mutation_tool_result(result: FileMutationResult) -> Result<McpToolCallResult, String> {
    let content = result.model_content();
    let is_error = !result.ok;
    let structured = serde_json::to_value(&result)
        .map_err(|err| format!("Serialize file mutation result failed: {err}"))?;
    Ok(McpToolCallResult {
        content,
        is_error,
        raw: structured.clone(),
        artifacts: Vec::new(),
        structured_content: Some(structured),
        follow_up_user_messages: Vec::new(),
    })
}

/// Build a downloadable file-card artifact when an ordinary-chat `write` resolves
/// inside that conversation's workbench. Returns `None` for project/external/temp
/// writes and for standalone calls
/// without a conversation context. Re-resolves the write path the same way
/// `write_file` did (pure path resolution, no IO) so the absolute on-disk path
/// is reliable across project vs. global workspaces.
fn delivery_artifact_for_write(
    workspace: &NativeToolWorkspace,
    arguments: &Value,
    native_ctx: Option<&NativeToolContext<'_>>,
) -> Option<crate::mcp::types::ChatToolArtifact> {
    native_ctx?;
    let raw_path = arguments.get("path").and_then(|v| v.as_str())?;
    let resolved = resolve_tool_write_path(workspace, raw_path).ok()?;
    let directory = workspace.conversation_directory()?;
    if !crate::native_tools::path_under_directory(directory, &resolved) {
        return None;
    }
    crate::native_tools::build_delivery_artifact_for_path(&resolved).ok()
}

pub fn read_file_tool_result(result: ReadFileResult) -> Result<McpToolCallResult, String> {
    // structured_content 保留完整 ReadFileResult 给前端 ToolCallBlock 渲染（不变）。
    let structured = serde_json::to_value(&result)
        .map_err(|err| format!("Serialize read_file result failed: {err}"))?;
    // 模型看到的 content 改成 cat -n 风格（`行号\t内容` + 精简头），行号便于模型引用并构造
    // 后续 edit_file。行号仅供参考、不属于文件内容；read_file/edit_file 描述里已说明
    // old_string 不要带行号前缀。
    let content = format_read_file_for_model(&result);
    Ok(McpToolCallResult {
        content,
        is_error: false,
        raw: structured.clone(),
        artifacts: Vec::new(),
        structured_content: Some(structured),
        follow_up_user_messages: Vec::new(),
    })
}

/// 把 ReadFileResult 渲染成模型友好的 `cat -n` 文本：一行精简元数据头 + `右对齐行号\t原文`，
/// 续读通知贴在**末尾**（对齐 pi）：模型读完一页，最后一眼看到的就是「用 offset=N 继续」，
/// 不会被两千行正文冲掉。没截断就没有尾注。
fn format_read_file_for_model(result: &ReadFileResult) -> String {
    let mut out = format!(
        "{} — lines {}-{} of {}",
        result.path, result.start_line, result.end_line, result.total_lines
    );
    if !result.content.is_empty() {
        let start = result.start_line.max(1);
        out.push('\n');
        let numbered: Vec<String> = result
            .content
            .lines()
            .enumerate()
            .map(|(i, line)| format!("{:>6}\t{}", start + i, line))
            .collect();
        out.push_str(&numbered.join("\n"));
    }
    let footer = read_continuation_footer(result);
    if !footer.is_empty() {
        out.push_str("\n\n");
        out.push_str(&footer);
    }
    out
}

/// 尾注正文：优先用 `read_file` 产出的通知（已含触顶原因）；截断了却没通知时兜底给一句
/// 最简的「用 offset=N 继续」，保证「截断必有下一步」这条契约不依赖上游。
fn read_continuation_footer(result: &ReadFileResult) -> String {
    if !result.warnings.is_empty() {
        return result.warnings.join("\n");
    }
    match (result.truncated, result.next_offset) {
        (true, Some(next)) => format!("[More lines in file. Use offset={next} to continue.]"),
        (true, None) => "[Output truncated.]".to_string(),
        (false, _) => String::new(),
    }
}

pub(crate) async fn resolve_native_workspace(
    app: &AppHandle,
    working_directory: &str,
    run: Option<(&str, &str)>,
) -> Result<NativeToolWorkspace, String> {
    let Some((conversation_id, run_id)) = run else {
        return Ok(NativeToolWorkspace::standalone());
    };
    if let Some(directory) =
        crate::chat::sub_agent::lifecycle::cwd_for_run(&app.state::<AppState>().sub_agents, run_id)
    {
        return Ok(NativeToolWorkspace::conversation(directory));
    }
    if let Some((bot_id, _)) = crate::automation::parse_bot_conversation_id(conversation_id) {
        let home = crate::bots::resolve_bot_home(app, bot_id)?;
        return Ok(NativeToolWorkspace::conversation(home));
    }
    if let Some(workspace) =
        crate::automation::workspace_for_conversation(working_directory, conversation_id)
    {
        return workspace;
    }
    let (owned_app, id) = (app.clone(), conversation_id.to_owned());
    let conversation = tokio::task::spawn_blocking(move || {
        crate::chat::storage::load_conversation(&owned_app, &id)
    })
    .await
    .map_err(|err| err.to_string())
    .and_then(|loaded| loaded)
    .map_err(|err| {
        format!(
            "Resolve native tool workspace failed for conversation {}: {err}",
            conversation_id
        )
    })?;
    let Some(project) = crate::chat::storage::resolve_conversation_project(app, &conversation)?
    else {
        let directory = crate::chat::repository::repository(app)
            .prepare_ordinary_workspace(app, &conversation.id, working_directory)
            .await
            .map_err(crate::chat::repository::repository_error)?;
        return Ok(NativeToolWorkspace::conversation(directory));
    };
    Ok(NativeToolWorkspace::project(
        project.id,
        project.name,
        project.root_path,
    ))
}

#[cfg(test)]
mod tests {
    #[test]
    fn mcp_grants_keep_exposed_tools_separate_from_server_authority() {
        let mut first = crate::mcp::types::native_read_file_tool();
        first.source = "mcp".into();
        first.id = "mcp__allowed__read".into();
        first.server_id = Some("allowed".into());
        let mut second = first.clone();
        second.id = "mcp__allowed__search".into();
        let mut malformed = first.clone();
        malformed.server_id = None;
        let tools = vec![
            first,
            second,
            malformed,
            crate::mcp::types::native_read_file_tool(),
        ];
        let settings =
            settings_with_servers(vec![enabled_server("allowed"), enabled_server("resources")]);
        let (tool_ids, server_ids) = super::mcp_grants(&tools, &settings, None);
        assert_eq!(
            tool_ids,
            vec![
                ("allowed".to_string(), "mcp__allowed__read".to_string()),
                ("allowed".to_string(), "mcp__allowed__search".to_string()),
            ]
        );
        assert_eq!(
            server_ids,
            vec!["allowed".to_string(), "resources".to_string()]
        );
        assert_eq!(
            super::mcp_grants(&[], &settings, Some(&[])),
            (Vec::new(), Vec::new())
        );
    }

    #[test]
    fn resource_only_server_keeps_authority_without_exposing_tools() {
        let settings = settings_with_servers(vec![enabled_server("resources")]);
        let (tools, servers) = super::mcp_grants(&[], &settings, None);
        assert!(tools.is_empty());
        assert_eq!(servers, vec![settings.chat_tools.servers[0].id.clone()]);
    }

    #[test]
    fn mcp_server_authority_obeys_assistant_and_live_configuration_limits() {
        let mut disabled = enabled_server("disabled");
        disabled.enabled = false;
        let mut settings = settings_with_servers(vec![
            enabled_server("resources"),
            enabled_server("other"),
            disabled,
        ]);
        assert_eq!(
            mcp_grants(
                &[],
                &settings,
                Some(&["resources".into(), "disabled".into(), "missing".into()])
            )
            .1,
            vec!["resources"]
        );
        assert!(mcp_grants(&[], &settings, Some(&[])).1.is_empty());
        settings.chat_tools.enabled = false;
        assert!(mcp_grants(&[], &settings, None).1.is_empty());
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn resource_only_server_is_discovered_and_read_by_native_dispatch() {
        let directory = tempfile::tempdir().unwrap();
        let mut context = tauri::generate_context!();
        context.config_mut().identifier = directory.path().to_string_lossy().into_owned();
        context.config_mut().app.windows.clear();
        let script = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../crates/kivio-agent-sdk/tests/fixtures/resource_server.py");
        let marker = directory.path().join("mcp-requests.txt");
        let server = ChatMcpServer {
            id: "resources-only".into(),
            name: "Resources only".into(),
            enabled: true,
            command: "py".into(),
            args: vec![
                "-X".into(),
                "utf8".into(),
                "-u".into(),
                script.to_string_lossy().into_owned(),
            ],
            env: HashMap::from([
                ("MCP_RESOURCE_ONLY".into(), "1".into()),
                (
                    "MCP_RESOURCE_MARKER".into(),
                    marker.to_string_lossy().into_owned(),
                ),
            ]),
            ..Default::default()
        };
        let state = crate::state::test_app_state();
        crate::settings::update_settings_in_memory(&state, |settings| {
            settings.chat_tools.enabled = true;
            settings.chat_tools.servers = vec![server.clone()];
            Ok(())
        })
        .unwrap();
        let application = tauri::Builder::default()
            .any_thread()
            .manage(state)
            .build(context)
            .unwrap();
        let app = application.handle();
        tauri::async_runtime::block_on(async {
            let state = app.state::<AppState>();
            let catalog =
                list_enabled_tool_catalog_for_run(app, &state, Some(&[server.id.clone()])).await;
            assert!(!catalog.tools.iter().any(|tool| tool.source == "mcp"));
            assert!(catalog.unavailable_mcp_servers.is_empty());
            let settings = state.settings_read().clone();
            let (tool_ids, server_ids) =
                mcp_grants(&catalog.tools, &settings, Some(&[server.id.clone()]));
            assert!(tool_ids.is_empty());
            let provider = crate::chat::agent::loop_::tests::test_provider("http://unused");
            let plan_state = Default::default();
            let native = NativeToolContext {
                run_tools: &[],
                control: None,
                progress: None,
                conversation_id: "resource-owner".into(),
                message_id: "message".into(),
                provider: &provider,
                model: "test",
                tool_call_id: None,
                run_id: "resource-run".into(),
                generation: 0,
                round: 0,
                depth: 0,
                plan_state: &plan_state,
                mcp_tool_ids: &tool_ids,
                mcp_server_ids: &server_ids,
                approval_policy: "auto",
                vault_environment: &[],
                vault_redactions: None,
                interactive_host: false,
            };
            state.runtime_injections.queue(
                &native.conversation_id,
                &native.conversation_id,
                state.background_commands_handle(),
            );
            let read = super::super::types::native_read_file_tool();
            let discovery = call_tool(
                app,
                &state,
                &read,
                serde_json::json!({"path":"mcp://"}),
                None,
                Some(native.clone()),
            )
            .await
            .unwrap();
            assert!(
                discovery.content.contains("mcp://resources-only"),
                "{}",
                discovery.content
            );
            let catalog = call_tool(
                app,
                &state,
                &read,
                serde_json::json!({"path":"mcp://resources-only"}),
                None,
                Some(native.clone()),
            )
            .await
            .unwrap();
            assert!(
                catalog.content.contains("test%3A%2F%2Fresource%2Fcurrent"),
                "{}",
                catalog.content
            );
            let resource = call_tool(
                app,
                &state,
                &read,
                serde_json::json!({"path":"mcp://resources-only/test%3A%2F%2Fresource%2Fcurrent"}),
                None,
                Some(native.clone()),
            )
            .await
            .unwrap();
            assert!(
                resource.content.contains("resource-body-1"),
                "{}",
                resource.content
            );
            let requests = fs::read_to_string(&marker).unwrap();
            assert!(requests.contains("resources/list"));
            assert!(requests.contains("resources/read"));
            assert!(!requests.contains("tools/list"));
            assert!(!requests.contains("tools/call"));

            let (_, denied_servers) = mcp_grants(&[], &settings, Some(&[]));
            let denied = NativeToolContext {
                mcp_server_ids: &denied_servers,
                ..native.clone()
            };
            let discovery = call_tool(
                app,
                &state,
                &read,
                serde_json::json!({"path":"mcp://"}),
                None,
                Some(denied.clone()),
            )
            .await
            .unwrap();
            assert!(!discovery.content.contains("resources-only"));
            assert!(call_tool(
                app,
                &state,
                &read,
                serde_json::json!({"path":"mcp://resources-only"}),
                None,
                Some(denied)
            )
            .await
            .is_err());
            crate::settings::update_settings_in_memory(&state, |settings| {
                settings.chat_tools.enabled = false;
                Ok(())
            })
            .unwrap();
            assert!(call_tool(
                app,
                &state,
                &read,
                serde_json::json!({"path":"mcp://resources-only"}),
                None,
                Some(native.clone())
            )
            .await
            .is_err());
            crate::settings::update_settings_in_memory(&state, |settings| {
                settings.chat_tools.enabled = true;
                settings.chat_tools.servers[0].enabled = false;
                Ok(())
            })
            .unwrap();
            assert!(call_tool(
                app,
                &state,
                &read,
                serde_json::json!({"path":"mcp://resources-only"}),
                None,
                Some(native)
            )
            .await
            .is_err());
            state.runtime_injections.forget("resource-owner");
            state.mcp_disconnect_all().await;
            let _ = fs::remove_dir_all(&state.usage_dir);
        });
    }

    #[test]
    fn successful_file_receipt_omits_code_but_preserves_disk_and_review() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = crate::native_tools::NativeToolWorkspace::global(&[dir
            .path()
            .to_string_lossy()
            .into_owned()]);
        let source = "def answer():\n    return 42\n".repeat(100);
        let mut mutation = crate::native_tools::write_file(
            &workspace,
            &crate::native_tools::WriteArgs {
                path: "answer.py".into(),
                content: source.clone(),
            },
        )
        .unwrap();
        mutation.warnings.push("retained warning".into());
        let original_diff = mutation.diff.clone();
        let result = super::file_mutation_tool_result(mutation).unwrap();
        assert!(!result.is_error);
        assert!(result.content.len() < 250);
        assert!(!result.content.contains("def answer"));
        assert!(result.content.contains("retained warning"));
        assert_eq!(
            std::fs::read_to_string(dir.path().join("answer.py")).unwrap(),
            source
        );
        assert_eq!(
            result.structured_content.as_ref().unwrap()["diff"],
            original_diff
        );

        let edit = crate::native_tools::edit_file(&workspace, &serde_json::json!({
            "path": "answer.py", "edits": [{"old_string": source, "new_string": "def answer():\n    return 43\n"}],
        })).unwrap();
        let result = super::file_mutation_tool_result(edit).unwrap();
        assert!(!result.is_error);
        assert!(!result.content.contains("return 43"));
        assert!(result.structured_content.as_ref().unwrap()["diff"]
            .as_str()
            .unwrap()
            .contains("return 43"));
        assert_eq!(
            std::fs::read_to_string(dir.path().join("answer.py")).unwrap(),
            "def answer():\n    return 43\n"
        );
    }

    use super::*;
    use crate::native_tools::ReadFileResult;

    #[tokio::test]
    async fn passive_catalog_uses_matching_snapshots_without_opening_sessions() {
        let state = crate::state::test_app_state();
        let server = enabled_server("passive-catalog");
        let settings = settings_with_servers(vec![server.clone()]);
        let (tools, pending) = collect_display_mcp_tool_defs(&state, &settings).await;
        assert!(tools.is_empty());
        assert!(
            pending,
            "an undiscovered server must not look like a server with no tools"
        );
        assert!(state.mcp_test_sessions_empty().await);

        state.set_mcp_tool_snapshot(
            server.id.clone(),
            crate::mcp::manager::config_fingerprint(&server),
            vec![crate::mcp::types::McpTool {
                name: "cached_tool".into(),
                description: "cached".into(),
                input_schema: serde_json::json!({"type":"object"}),
                output_schema: None,
                annotations: None,
                meta: None,
            }],
        );
        let (tools, pending) = collect_display_mcp_tool_defs(&state, &settings).await;
        assert!(
            pending,
            "a disk snapshot is not a complete live discovery after restart"
        );
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0].name, "cached_tool");
        assert!(state.mcp_test_sessions_empty().await);

        let mut changed = settings.clone();
        changed.chat_tools.servers[0].command = "different-server-command".into();
        let (tools, pending) = collect_display_mcp_tool_defs(&state, &changed).await;
        assert!(tools.is_empty());
        assert!(pending);
        let mut disabled = settings.clone();
        disabled.chat_tools.enabled = false;
        let (tools, pending) = collect_display_mcp_tool_defs(&state, &disabled).await;
        assert!(tools.is_empty());
        assert!(!pending);
        assert!(state.mcp_test_sessions_empty().await);
    }

    #[test]
    fn read_file_tool_result_preserves_structured_content() {
        let result = ReadFileResult {
            path: "src/App.tsx".to_string(),
            resolved_path: "/tmp/project/src/App.tsx".to_string(),
            content: "alpha\nbeta".to_string(),
            total_lines: 2,
            start_line: 1,
            end_line: 2,
            truncated: false,
            file_size: 10,
            next_offset: None,
            warnings: Vec::new(),
        };

        let output = read_file_tool_result(result).expect("tool result");
        let structured = output
            .structured_content
            .as_ref()
            .expect("structured content");

        assert!(!output.is_error);
        assert_eq!(output.raw, *structured);
        assert_eq!(structured["path"], "src/App.tsx");
        assert_eq!(structured["resolved_path"], "/tmp/project/src/App.tsx");
        assert_eq!(structured["content"], "alpha\nbeta");
        assert_eq!(structured["total_lines"], 2);
        assert_eq!(structured["start_line"], 1);
        assert_eq!(structured["end_line"], 2);
        assert_eq!(structured["truncated"], false);
        assert_eq!(structured["file_size"], 10);
        // 模型看到的 content 是 cat -n 文本（不再是 JSON），结构化内容仍完整保留给前端。
        assert_eq!(
            output.content,
            "src/App.tsx — lines 1-2 of 2\n     1\talpha\n     2\tbeta"
        );
    }

    #[test]
    fn runtime_eligibility_rejects_disabled_server_and_accepts_plain_enabled_server() {
        let mut server = ChatMcpServer::default();
        assert!(!mcp_server_is_runtime_eligible(&server));

        server.enabled = true;
        assert!(mcp_server_is_runtime_eligible(&server));
    }

    #[test]
    fn package_runtime_eligibility_tracks_owner_and_server_switches() {
        let root = tempfile::tempdir().unwrap();
        let _scope = crate::plugins::packages::TestPackagesRoot::new(root.path());
        let id = uuid::Uuid::new_v4().to_string();
        let dir = root.path().join(&id);
        fs::create_dir(&dir).unwrap();
        let record = dir.join("record.json");
        let mut server = enabled_server("package-test");
        server.connector_id = Some(format!("plugin:package:{id}"));

        assert!(!mcp_server_is_runtime_eligible(&server), "missing package");
        fs::write(&record, r#"{"enabled":true}"#).unwrap();
        assert!(mcp_server_is_runtime_eligible(&server), "enabled package");
        let settings = settings_with_servers(vec![server.clone()]);
        assert_eq!(select_warmup_servers(&settings, None).len(), 1);
        assert_eq!(
            select_warmup_servers(&settings, Some(&[server.id.clone()])).len(),
            1
        );

        server.enabled = false;
        assert!(!mcp_server_is_runtime_eligible(&server), "disabled server");
        server.enabled = true;
        fs::write(&record, r#"{"enabled":false}"#).unwrap();
        assert!(!mcp_server_is_runtime_eligible(&server), "disabled package");
        assert!(select_warmup_servers(&settings, None).is_empty());
        fs::write(&record, "invalid json").unwrap();
        assert!(!mcp_server_is_runtime_eligible(&server), "broken record");

        for connector in [
            "plugin:package:",
            "plugin:package:invalid",
            "plugin:missing-plugin",
        ] {
            server.connector_id = Some(connector.into());
            assert!(!mcp_server_is_runtime_eligible(&server), "{connector}");
        }
        server.connector_id = Some("connector:example".into());
        assert!(mcp_server_is_runtime_eligible(&server));
    }

    fn enabled_server(id: &str) -> ChatMcpServer {
        ChatMcpServer {
            id: id.to_string(),
            name: format!("{id} server"),
            enabled: true,
            transport: "stdio".to_string(),
            command: "true".to_string(),
            ..ChatMcpServer::default()
        }
    }

    fn settings_with_servers(servers: Vec<ChatMcpServer>) -> crate::settings::Settings {
        let mut settings = crate::settings::Settings::default();
        settings.chat_tools.enabled = true;
        settings.chat_tools.servers = servers;
        settings
    }

    #[test]
    fn warmup_selection_covers_all_eligible_or_the_requested_subset() {
        let mut disabled = enabled_server("off");
        disabled.enabled = false;
        let settings =
            settings_with_servers(vec![enabled_server("a"), enabled_server("b"), disabled]);

        // None = 全部 eligible（停用的不预热）
        let all = select_warmup_servers(&settings, None);
        assert_eq!(
            all.iter().map(|s| s.id.as_str()).collect::<Vec<_>>(),
            vec!["a", "b"]
        );

        // Some = 指定 id 子集；未知 id / 停用 server 被忽略
        let subset = select_warmup_servers(
            &settings,
            Some(&["b".to_string(), "off".to_string(), "ghost".to_string()]),
        );
        assert_eq!(
            subset.iter().map(|s| s.id.as_str()).collect::<Vec<_>>(),
            vec!["b"]
        );
    }

    #[test]
    fn warmup_selection_is_empty_when_chat_tools_disabled() {
        let mut settings = settings_with_servers(vec![enabled_server("a")]);
        settings.chat_tools.enabled = false;
        assert!(select_warmup_servers(&settings, None).is_empty());
    }

    #[tokio::test]
    async fn excluded_cold_server_does_not_delay_tool_collection() {
        let state = crate::state::test_app_state();
        let settings = settings_with_servers(vec![enabled_server("excluded")]);
        let result = tokio::time::timeout(
            Duration::from_millis(500),
            collect_enabled_mcp_tool_defs(&state, None, &settings, Some(&[])),
        )
        .await
        .expect("an excluded server must not start its transport");
        assert!(result.0.is_empty());
        assert!(result.1.is_empty());
        let _ = std::fs::remove_dir_all(&state.usage_dir);
    }

    /// 一快一慢（慢 = 永不应答握手）的工具收集：慢 server 不把整轮拖到全局 60s 超时，
    /// 快 server 工具照常返回。unix-gated：依赖 python3 + sleep 起 stdio 假 server。
    #[cfg(unix)]
    mod warm_timeout {
        use super::*;
        use crate::state::test_app_state;
        use std::io::Write;

        fn write_fast_fake_server() -> std::path::PathBuf {
            let script = r#"#!/usr/bin/env python3
import sys, json
while True:
    line = sys.stdin.readline()
    if not line:
        break
    line = line.strip()
    if not line:
        continue
    try:
        msg = json.loads(line)
    except Exception:
        continue
    mid = msg.get("id")
    method = msg.get("method")
    if mid is None:
        continue
    if method == "initialize":
        resp = {"jsonrpc":"2.0","id":mid,"result":{"protocolVersion":"2025-06-18","capabilities":{"tools":{}},"serverInfo":{"name":"fake","version":"1.0.0"}}}
    elif method == "tools/list":
        resp = {"jsonrpc":"2.0","id":mid,"result":{"tools":[{"name":"echo","description":"Echo","inputSchema":{"type":"object"}}]}}
    else:
        resp = {"jsonrpc":"2.0","id":mid,"result":{}}
    sys.stdout.write(json.dumps(resp)+"\n")
    sys.stdout.flush()
"#;
            let mut path = std::env::temp_dir();
            path.push(format!("kivio-fake-mcp-warm-{}.py", uuid::Uuid::new_v4()));
            let mut file = std::fs::File::create(&path).expect("create fake server");
            file.write_all(script.as_bytes())
                .expect("write fake server");
            path
        }

        fn fast_server(script: &std::path::Path) -> ChatMcpServer {
            ChatMcpServer {
                id: "fast".to_string(),
                name: "fast server".to_string(),
                enabled: true,
                transport: "stdio".to_string(),
                command: "python3".to_string(),
                args: vec!["-u".to_string(), script.to_str().unwrap().to_string()],
                ..ChatMcpServer::default()
            }
        }

        /// 进程能起但永不应答 initialize：没有本地超时时会等满全局 tool timeout（默认 60s）。
        fn hanging_server() -> ChatMcpServer {
            ChatMcpServer {
                id: "hang".to_string(),
                name: "hang server".to_string(),
                enabled: true,
                transport: "stdio".to_string(),
                command: "sleep".to_string(),
                args: vec!["120".to_string()],
                ..ChatMcpServer::default()
            }
        }

        #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
        async fn slow_server_is_bounded_and_fast_server_tools_survive() {
            let script = write_fast_fake_server();
            let state = test_app_state();
            let settings = settings_with_servers(vec![fast_server(&script), hanging_server()]);

            let started = std::time::Instant::now();
            let (tools, unavailable) =
                collect_enabled_mcp_tool_defs(&state, None, &settings, None).await;
            let elapsed = started.elapsed();

            assert!(
                elapsed < Duration::from_secs(COLD_TOOL_LIST_TIMEOUT.as_secs() + 7),
                "collection must be bounded by the per-server timeout, took {elapsed:?}"
            );
            assert!(
                tools.iter().any(|tool| tool.id == "mcp__fast__echo"),
                "fast server tools must survive the slow sibling: {tools:?}"
            );
            assert_eq!(
                unavailable,
                vec!["hang server".to_string()],
                "the hanging server has no snapshot, so it is unavailable this round"
            );

            state.mcp_disconnect_all().await;
            let _ = std::fs::remove_file(&script);
            let _ = std::fs::remove_dir_all(&state.usage_dir);
        }

        #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
        async fn slow_server_with_snapshot_degrades_to_last_known_schema() {
            let state = test_app_state();
            let server = hanging_server();
            state.set_mcp_tool_snapshot(
                server.id.clone(),
                crate::mcp::manager::config_fingerprint(&server),
                vec![crate::mcp::types::McpTool {
                    name: "cached_tool".to_string(),
                    description: "from snapshot".to_string(),
                    input_schema: serde_json::json!({ "type": "object" }),
                    output_schema: None,
                    annotations: None,
                    meta: None,
                }],
            );
            let settings = settings_with_servers(vec![server]);

            let (tools, unavailable) =
                collect_enabled_mcp_tool_defs(&state, None, &settings, None).await;

            assert!(
                tools.iter().any(|tool| tool.id == "mcp__hang__cached_tool"),
                "timeout with a matching snapshot must degrade to last-known schema: {tools:?}"
            );
            assert!(unavailable.is_empty());

            state.mcp_disconnect_all().await;
            let _ = std::fs::remove_dir_all(&state.usage_dir);
        }
    }

    #[test]
    fn read_file_tool_result_numbers_from_offset_and_flags_truncation() {
        let result = ReadFileResult {
            path: "src/big.txt".to_string(),
            resolved_path: "/tmp/project/src/big.txt".to_string(),
            content: "line ten\nline eleven".to_string(),
            total_lines: 100,
            start_line: 10,
            end_line: 11,
            truncated: true,
            file_size: 4096,
            next_offset: Some(12),
            warnings: Vec::new(),
        };
        // 没有上游通知时，尾注兜底；且一定在正文**之后**。
        let output = read_file_tool_result(result.clone()).expect("tool result");
        assert_eq!(
            output.content,
            "src/big.txt — lines 10-11 of 100\n    10\tline ten\n    11\tline eleven\n\n[More lines in file. Use offset=12 to continue.]"
        );

        // 上游给了通知（触顶原因）就原样贴在末尾，不再重复头部的 truncated 标记。
        let output = read_file_tool_result(ReadFileResult {
            warnings: vec![
                "[Showing lines 10-11 of 100 (50KB limit). Use offset=12 to continue.]".to_string(),
            ],
            ..result
        })
        .expect("tool result");
        assert!(output.content.ends_with(
            "    11\tline eleven\n\n[Showing lines 10-11 of 100 (50KB limit). Use offset=12 to continue.]"
        ));
        assert!(!output.content.contains("truncated;"));
    }

    fn temp_home(tag: &str) -> std::path::PathBuf {
        let dir =
            std::env::temp_dir().join(format!("kivio-cli-import-{tag}-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).expect("create temp home");
        dir
    }

    #[test]
    fn parse_claude_mcp_reads_top_level_servers() {
        let home = temp_home("claude");
        fs::write(
            home.join(".claude.json"),
            r#"{
              "mcpServers": {
                "codegraph": {
                  "command": "codegraph",
                  "args": ["mcp"],
                  "env": { "CODEGRAPH_DB": "/tmp/cg.db" }
                }
              },
              "projects": {
                "/some/path": { "mcpServers": { "should-skip": { "command": "nope" } } }
              }
            }"#,
        )
        .unwrap();

        let group = parse_claude_mcp(&home);
        assert!(group.available);
        assert_eq!(group.servers.len(), 1);
        let server = &group.servers[0];
        assert_eq!(server.name, "codegraph");
        assert_eq!(server.transport, "stdio");
        assert_eq!(server.command, "codegraph");
        assert_eq!(server.args, vec!["mcp".to_string()]);
        assert_eq!(
            server.env.get("CODEGRAPH_DB").map(String::as_str),
            Some("/tmp/cg.db")
        );
        assert!(!server.enabled);
        assert!(server.connector_id.is_none());

        fs::remove_dir_all(&home).ok();
    }

    #[test]
    fn parse_codex_mcp_reads_toml_env_subtable() {
        let home = temp_home("codex");
        fs::create_dir_all(home.join(".codex")).unwrap();
        fs::write(
            home.join(".codex").join("config.toml"),
            r#"
[mcp_servers.node_repl]
command = "node"
args = ["--experimental-repl-await"]
startup_timeout_sec = 20

[mcp_servers.node_repl.env]
NODE_ENV = "development"
FOO = "bar"
"#,
        )
        .unwrap();

        let group = parse_codex_mcp(&home);
        assert!(group.available);
        assert_eq!(group.servers.len(), 1);
        let server = &group.servers[0];
        assert_eq!(server.name, "node_repl");
        assert_eq!(server.transport, "stdio");
        assert_eq!(server.command, "node");
        assert_eq!(server.args, vec!["--experimental-repl-await".to_string()]);
        assert_eq!(
            server.env.get("NODE_ENV").map(String::as_str),
            Some("development")
        );
        assert_eq!(server.env.get("FOO").map(String::as_str), Some("bar"));

        fs::remove_dir_all(&home).ok();
    }

    #[test]
    fn parse_opencode_mcp_splits_local_command_array() {
        let home = temp_home("opencode");
        fs::create_dir_all(home.join(".config").join("opencode")).unwrap();
        fs::write(
            home.join(".config").join("opencode").join("opencode.json"),
            r#"{
              "mcp": {
                "local-fs": {
                  "type": "local",
                  "command": ["npx", "-y", "@modelcontextprotocol/server-filesystem", "/tmp"],
                  "environment": { "DEBUG": "1" }
                },
                "remote-svc": {
                  "type": "remote",
                  "url": "https://mcp.example.com/mcp",
                  "headers": { "Authorization": "Bearer x" }
                }
              }
            }"#,
        )
        .unwrap();

        let group = parse_opencode_mcp(&home);
        assert!(group.available);
        assert_eq!(group.servers.len(), 2);

        let local = group.servers.iter().find(|s| s.name == "local-fs").unwrap();
        assert_eq!(local.transport, "stdio");
        assert_eq!(local.command, "npx");
        assert_eq!(
            local.args,
            vec![
                "-y".to_string(),
                "@modelcontextprotocol/server-filesystem".to_string(),
                "/tmp".to_string()
            ]
        );
        assert_eq!(local.env.get("DEBUG").map(String::as_str), Some("1"));

        let remote = group
            .servers
            .iter()
            .find(|s| s.name == "remote-svc")
            .unwrap();
        assert_eq!(remote.transport, "streamable_http");
        assert_eq!(remote.url, "https://mcp.example.com/mcp");
        assert_eq!(
            remote.headers.get("Authorization").map(String::as_str),
            Some("Bearer x")
        );

        fs::remove_dir_all(&home).ok();
    }

    #[test]
    fn parsers_return_unavailable_group_when_config_missing() {
        let home = temp_home("missing");
        assert!(!parse_claude_mcp(&home).available);
        assert!(!parse_codex_mcp(&home).available);
        assert!(!parse_opencode_mcp(&home).available);
        assert!(!parse_pi_mcp(&home).available);
        fs::remove_dir_all(&home).ok();
    }

    #[test]
    fn parse_pi_mcp_merges_layers_and_dedupes_by_name() {
        let home = temp_home("pi");
        // Pi 自有层：同名 server 应压过共享层。
        fs::create_dir_all(home.join(".pi").join("agent")).unwrap();
        fs::write(
            home.join(".pi").join("agent").join("mcp.json"),
            r#"{
              "mcpServers": {
                "shared": { "command": "pi-owned", "args": ["stdio"] }
              }
            }"#,
        )
        .unwrap();
        // 共享层：一个同名（应被去重）+ 一个独有的 http server。
        fs::create_dir_all(home.join(".config").join("mcp")).unwrap();
        fs::write(
            home.join(".config").join("mcp").join("mcp.json"),
            r#"{
              "mcpServers": {
                "shared": { "command": "should-lose" },
                "remote": { "url": "https://mcp.example.com/mcp", "headers": { "X-Token": "t" } }
              }
            }"#,
        )
        .unwrap();

        let group = parse_pi_mcp(&home);
        assert!(group.available);
        assert_eq!(group.servers.len(), 2);
        let shared = group
            .servers
            .iter()
            .find(|server| server.name == "shared")
            .expect("shared server");
        assert_eq!(shared.command, "pi-owned");
        assert_eq!(shared.transport, "stdio");
        let remote = group
            .servers
            .iter()
            .find(|server| server.name == "remote")
            .expect("remote server");
        assert_eq!(remote.url, "https://mcp.example.com/mcp");
        assert_eq!(remote.transport, "streamable_http");

        fs::remove_dir_all(&home).ok();
    }

    #[test]
    fn parse_pi_mcp_skips_corrupt_layer_but_reads_others() {
        let home = temp_home("pi-corrupt");
        fs::create_dir_all(home.join(".pi").join("agent")).unwrap();
        fs::write(home.join(".pi").join("agent").join("mcp.json"), "{ nope").unwrap();
        fs::create_dir_all(home.join(".agents")).unwrap();
        fs::write(
            home.join(".agents").join("mcp.json"),
            r#"{ "mcpServers": { "ok": { "command": "run" } } }"#,
        )
        .unwrap();

        let group = parse_pi_mcp(&home);
        assert!(group.available);
        assert_eq!(group.servers.len(), 1);
        assert_eq!(group.servers[0].name, "ok");

        fs::remove_dir_all(&home).ok();
    }

    #[test]
    fn parse_pi_mcp_layers_reads_relocated_agent_dir() {
        let home = temp_home("pi-relocated");
        let agent = home.join("custom-pi");
        fs::create_dir_all(&agent).unwrap();
        fs::write(
            agent.join("mcp.json"),
            r#"{ "mcpServers": { "moved": { "command": "run" } } }"#,
        )
        .unwrap();
        fs::create_dir_all(home.join(".config").join("mcp")).unwrap();
        fs::write(
            home.join(".config").join("mcp").join("mcp.json"),
            r#"{ "mcpServers": { "shared": { "command": "shared" } } }"#,
        )
        .unwrap();

        let group = parse_pi_mcp_layers([
            agent.join("mcp.json"),
            home.join(".config").join("mcp").join("mcp.json"),
            home.join(".agents").join("mcp.json"),
            home.join(".agents").join("mcp").join("mcp.json"),
        ]);
        assert!(group.available);
        assert_eq!(group.servers.len(), 2);
        assert!(group.servers.iter().any(|server| server.name == "moved"));
        assert!(group.servers.iter().any(|server| server.name == "shared"));

        fs::remove_dir_all(&home).ok();
    }

    #[test]
    fn parsers_degrade_to_empty_group_on_corrupt_config() {
        let home = temp_home("corrupt");
        fs::write(home.join(".claude.json"), "{ not valid json").unwrap();
        fs::create_dir_all(home.join(".codex")).unwrap();
        fs::write(home.join(".codex").join("config.toml"), "= broken toml =").unwrap();
        fs::create_dir_all(home.join(".config").join("opencode")).unwrap();
        fs::write(
            home.join(".config").join("opencode").join("opencode.json"),
            "not json at all",
        )
        .unwrap();

        let claude = parse_claude_mcp(&home);
        assert!(claude.available);
        assert!(claude.servers.is_empty());
        let codex = parse_codex_mcp(&home);
        assert!(codex.available);
        assert!(codex.servers.is_empty());
        let opencode = parse_opencode_mcp(&home);
        assert!(opencode.available);
        assert!(opencode.servers.is_empty());

        fs::remove_dir_all(&home).ok();
    }

    #[test]
    fn tools_from_mcp_hides_app_only_tools_and_extract_mcp_app_resource_validates_mime() {
        use base64::Engine as _;
        let server = ChatMcpServer {
            id: "srv-app".into(),
            name: "App Server".into(),
            enabled: true,
            transport: "stdio".into(),
            url: String::new(),
            command: "app".into(),
            args: Vec::new(),
            env: std::collections::HashMap::new(),
            headers: std::collections::HashMap::new(),
            cwd: None,
            enabled_tools: Vec::new(),
            connector_id: None,
            auth: None,
        };
        let defs = tools_from_mcp(
            &server,
            vec![
                crate::mcp::types::McpTool {
                    name: "public_widget".into(),
                    description: String::new(),
                    input_schema: serde_json::json!({ "type": "object" }),
                    output_schema: None,
                    annotations: None,
                    meta: Some(serde_json::json!({
                        "ui": { "resourceUri": "ui://app/main", "visibility": ["model", "app"] }
                    })),
                },
                crate::mcp::types::McpTool {
                    name: "private_refresh".into(),
                    description: String::new(),
                    input_schema: serde_json::json!({ "type": "object" }),
                    output_schema: None,
                    annotations: None,
                    meta: Some(serde_json::json!({
                        "ui": { "visibility": ["app"] }
                    })),
                },
            ],
        );
        assert_eq!(defs.len(), 1);
        assert_eq!(defs[0].name, "public_widget");
        assert_eq!(defs[0].mcp_app_resource_uri(), Some("ui://app/main"));

        let encoded = base64::engine::general_purpose::STANDARD.encode("<h1>Hello</h1>");
        let (html, mime, csp, prefers_border) =
            extract_mcp_app_resource(&[kivio_agent_sdk::mcp::McpResourceContents::Blob {
                uri: "ui://app/main".into(),
                mime_type: Some("text/html;profile=mcp-app".into()),
                blob: encoded,
                meta: Some(serde_json::json!({
                    "ui": {
                        "prefersBorder": true,
                        "csp": { "connectDomains": ["https://api.app.example"] }
                    }
                })),
            }])
            .expect("decode valid MCP App blob");
        assert_eq!(html, "<h1>Hello</h1>");
        assert_eq!(mime, "text/html;profile=mcp-app");
        assert!(prefers_border);
        assert!(csp
            .unwrap()
            .contains("connect-src https://api.app.example;"));

        assert!(
            extract_mcp_app_resource(&[kivio_agent_sdk::mcp::McpResourceContents::Text {
                uri: "ui://app/main".into(),
                mime_type: Some("application/json".into()),
                text: "{}".into(),
                meta: None,
            },])
            .is_err()
        );
    }

    #[test]
    fn mcp_app_tool_visibility_requires_app_audience_when_declared() {
        let mut tool = crate::mcp::types::McpTool {
            name: "read_status".into(),
            description: String::new(),
            input_schema: serde_json::json!({ "type": "object" }),
            output_schema: None,
            annotations: None,
            meta: None,
        };
        assert!(mcp_tool_visible_to(&tool, "app"));
        tool.meta = Some(serde_json::json!({ "ui": { "visibility": ["model"] } }));
        assert!(!mcp_tool_visible_to(&tool, "app"));
        tool.meta = Some(serde_json::json!({ "ui": { "visibility": ["app"] } }));
        assert!(mcp_tool_visible_to(&tool, "app"));
        assert!(!mcp_tool_visible_to(&tool, "model"));
    }
}
