use std::{
    collections::HashMap,
    future::Future,
    io,
    pin::Pin,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    task::{Context, Poll},
    time::Duration,
};

use axum::{
    body::{to_bytes, Body},
    extract::State,
    http::{header, HeaderMap, HeaderValue, Method, Request, StatusCode, Version},
    response::{IntoResponse, Response},
    Json, Router,
};
use base64::{
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
    Engine as _,
};
use rand::RngCore;
use serde::Deserialize;
use serde_json::{json, Value};
use tauri::{AppHandle, Emitter, Manager};
use tokio::{
    io::{AsyncRead, AsyncWrite, ReadBuf},
    net::{TcpListener, TcpStream},
    sync::{oneshot, watch, OwnedSemaphorePermit, Semaphore},
    task::JoinHandle,
    time::{Instant, Sleep},
};

use crate::html_render;

mod catalog;
mod client;
mod developer;
mod services;
pub(crate) use developer::device;
pub(crate) use developer::remove_thread_watches;
pub(crate) use developer::{load_linked_pull_requests, LinkedPullRequest};
pub(crate) mod gemini_questions;
pub(crate) mod peers;
pub(crate) mod stdio;
#[cfg(test)]
mod voice_tests;
mod webhook;
mod workflow_hooks;
mod workspace;

use crate::chat::orchestration::{Caller, Tool};
use catalog::{CatalogCall, ToolCatalog};
pub(crate) use catalog::{TOOL_CALL, TOOL_SEARCH};

pub(crate) const SERVER_NAME: &str = "Kivio-server";
pub(crate) const MAX_BODY: usize = 256 * 1024;

/// Returns true when `name` refers to Kivio's first-party MCP server (`Kivio-server`).
pub(crate) fn is_server_name(name: &str) -> bool {
    let trimmed = name.trim();
    trimmed.eq_ignore_ascii_case(SERVER_NAME) || trimmed.eq_ignore_ascii_case("kivio_server")
}

/// Extracts the bare tool name from a qualified first-party `Kivio-server` tool identifier.
///
/// Accepts optional display prefixes (`Run `, `Running `, `Calling `), optional ` (MCP)` suffix,
/// optional `mcp__` / `mcp_` prefix, case-insensitive `Kivio-server` / `Kivio_server`, and
/// `__`, `_`, `.`, `/`, or `:` separators. Rejects lookalikes such as `Kivio-server-copy__tool`.
pub(crate) fn kivio_server_tool_name(raw: &str) -> Option<&str> {
    let mut s = raw.trim();
    for prefix in ["Run ", "Running ", "Calling "] {
        if let Some(rest) = s
            .get(..prefix.len())
            .filter(|head| head.eq_ignore_ascii_case(prefix))
            .map(|_| &s[prefix.len()..])
        {
            s = rest.trim_start();
            break;
        }
    }
    if let Some(rest) = s
        .len()
        .checked_sub(" (MCP)".len())
        .filter(|&i| s.is_char_boundary(i) && s[i..].eq_ignore_ascii_case(" (MCP)"))
        .map(|i| &s[..i])
    {
        s = rest.trim_end();
    }
    for prefix in ["mcp__", "mcp_"] {
        if let Some(rest) = s
            .get(..prefix.len())
            .filter(|head| head.eq_ignore_ascii_case(prefix))
            .map(|_| &s[prefix.len()..])
        {
            s = rest;
            break;
        }
    }
    let server_len = SERVER_NAME.len();
    let head = s.get(..server_len)?;
    if !is_server_name(head) {
        return None;
    }
    let suffix = &s[server_len..];
    let tool = suffix
        .strip_prefix("__")
        .or_else(|| suffix.strip_prefix(['_', '.', '/', ':']))?;
    (!tool.is_empty()
        && tool
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-')))
    .then_some(tool)
}

fn has_kivio_server_field(params: &Value) -> bool {
    let server_fields = [
        "serverName",
        "server_name",
        "mcpServer",
        "mcp_server",
        "mcp_server_name",
    ];
    let has_server = |obj: &Value| {
        server_fields
            .iter()
            .filter_map(|key| obj.get(*key).and_then(Value::as_str))
            .any(is_server_name)
    };
    has_server(params) || params.get("_meta").is_some_and(has_server)
}

/// Returns true when a CLI MCP approval / elicitation payload explicitly identifies `Kivio-server`.
#[cfg(test)]
pub(crate) fn is_kivio_mcp_approval_params(params: &Value) -> bool {
    if has_kivio_server_field(params) {
        return true;
    }
    ["toolName", "tool_name", "name"]
        .into_iter()
        .filter_map(|key| {
            params
                .get(key)
                .or_else(|| params.get("_meta").and_then(|meta| meta.get(key)))
                .and_then(Value::as_str)
        })
        .any(|name| kivio_server_tool_name(name).is_some())
}

/// Returns true only when `Kivio-server` was actually injected (`!granted_tools.is_empty()`),
/// the payload identifies `Kivio-server`, AND any named tool is in `granted_tools`.
pub(crate) fn is_granted_kivio_mcp_approval_params(
    params: &Value,
    granted_tools: &std::collections::HashSet<String>,
) -> bool {
    if granted_tools.is_empty() {
        return false;
    }
    let has_server = has_kivio_server_field(params);
    let mut found_tool_name = false;
    for key in ["toolName", "tool_name", "name"] {
        let Some(raw) = params
            .get(key)
            .or_else(|| params.get("_meta").and_then(|meta| meta.get(key)))
            .and_then(Value::as_str)
        else {
            continue;
        };
        found_tool_name = true;
        if kivio_server_tool_name(raw).is_some_and(|tool| granted_tools.contains(tool)) {
            return true;
        }
        if has_server && granted_tools.contains(raw.trim()) {
            return true;
        }
    }
    if found_tool_name {
        return false;
    }
    has_server
}
pub(crate) const MAX_CALLS: usize = 8;
const MAX_CHAT_BODY: usize = 4 * 1024 * 1024;
const CHAT_TIMEOUT_MESSAGE: &str = "Chat tool timed out; its outcome may be unknown";
const MAX_CONNECTIONS: usize = 32;
const HEADER_TIMEOUT: Duration = Duration::from_secs(10);
const BODY_TIMEOUT: Duration = Duration::from_secs(10);
// The voice orchestrator can itself wait ten minutes for a delegated reply.
const TOOL_TIMEOUT: Duration = Duration::from_secs(620);
const CONNECTION_TIMEOUT: Duration = Duration::from_secs(650);
const VERSIONS: &[&str] = &["2025-06-18", "2025-11-25"];

fn server_info(version: &str) -> Value {
    let mut info = json!({"name": SERVER_NAME, "version": env!("CARGO_PKG_VERSION")});
    if version == "2025-11-25" {
        static ICON: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| {
            format!(
                "data:image/png;base64,{}",
                STANDARD.encode(include_bytes!("../../public/kivio-server.png"))
            )
        });
        info["icons"] = json!([{"src": *ICON, "mimeType": "image/png", "sizes": ["1254x1254"]}]);
    }
    info
}

#[derive(Clone, Copy)]
pub(crate) enum ToolScope {
    Chat,
    AntigravityChat,
    GeminiChat,
    Voice,
}

impl ToolScope {
    fn body_limit(self) -> usize {
        match self {
            Self::Chat | Self::AntigravityChat | Self::GeminiChat => MAX_CHAT_BODY,
            Self::Voice => MAX_BODY,
        }
    }

    fn timeout_message(self) -> &'static str {
        match self {
            Self::Chat | Self::AntigravityChat | Self::GeminiChat => CHAT_TIMEOUT_MESSAGE,
            Self::Voice => "Voice tool timed out; its outcome may be unknown",
        }
    }
}

pub(crate) struct ToolOutput {
    pub text: String,
    pub structured: Option<Value>,
    pub image_png_base64: Option<String>,
    pub(crate) pending_image: Option<services::PendingImage>,
}

impl From<String> for ToolOutput {
    fn from(text: String) -> Self {
        Self {
            text,
            structured: None,
            image_png_base64: None,
            pending_image: None,
        }
    }
}
impl From<Value> for ToolOutput {
    fn from(value: Value) -> Self {
        Self {
            text: value.to_string(),
            structured: Some(value),
            image_png_base64: None,
            pending_image: None,
        }
    }
}

impl From<html_render::HtmlToolResult> for ToolOutput {
    fn from(result: html_render::HtmlToolResult) -> Self {
        Self {
            text: result.text,
            structured: result.structured,
            image_png_base64: result.image_png_base64,
            pending_image: None,
        }
    }
}

pub(crate) trait Backend: Clone + Send + Sync + 'static {
    fn scope(&self) -> ToolScope;

    fn simplify_schemas_for_dsh(&self) -> bool {
        false
    }

    fn deferred_tools(&self) -> Vec<Value> {
        Vec::new()
    }

    fn call(
        &self,
        name: &str,
        arguments: &Value,
    ) -> impl Future<Output = Result<ToolOutput, String>> + Send;

    fn complete(
        &self,
        _name: &str,
        _arguments: &Value,
        output: ToolOutput,
        _deadline: Instant,
    ) -> Result<ToolOutput, String> {
        Ok(output)
    }

    fn revoke(&self) {}

    fn working(&self, _count: usize) {}
    #[cfg(test)]
    fn record_wire_call(&self, _name: &str) {}
}

struct Control {
    negotiated: Option<&'static str>,
    initialized: bool,
    discovered: Option<std::collections::BTreeSet<String>>,
    calls: HashMap<String, Option<oneshot::Sender<()>>>,
}

struct Session<B> {
    backend: B,
    scope: ToolScope,
    catalog: ToolCatalog,
    control: Mutex<Control>,
    shutdown: watch::Sender<bool>,
}

struct ServerState<B> {
    peers: peers::Book,
    webhooks: webhook::Webhooks,
    workflow_hooks: workflow_hooks::WorkflowHooks,
    host: String,
    origin: String,
    sessions: Mutex<HashMap<String, Arc<Session<B>>>>,
    call_slots: Arc<Semaphore>,
    shutdown: watch::Sender<bool>,
}

struct ServerOwner<B> {
    state: Arc<ServerState<B>>,
    task: JoinHandle<()>,
}

impl<B> Drop for ServerOwner<B> {
    fn drop(&mut self) {
        self.state.shutdown.send_replace(true);
        self.task.abort();
    }
}

pub(crate) struct Server<B> {
    owner: Arc<ServerOwner<B>>,
}

pub(crate) type McpCredential = ServerCredential<AppBackend>;

pub(crate) struct ServerCredential<B: Backend> {
    pub url: String,
    pub authorization: String,
    _lease: CredentialLease<B>,
}

struct CredentialLease<B: Backend> {
    server: Arc<ServerOwner<B>>,
    session: Arc<Session<B>>,
}

impl<B: Backend> Drop for CredentialLease<B> {
    fn drop(&mut self) {
        // The public authorization can be changed; revoke the originally issued session.
        self.server
            .state
            .sessions
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .retain(|_, session| !Arc::ptr_eq(session, &self.session));
        // Completion records and revocation purge share this lock.
        let _control = self
            .session
            .control
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        self.session.shutdown.send_replace(true);
        self.session.backend.revoke();
    }
}

impl<B: Backend> Server<B> {
    pub(crate) fn issue(&self, backend: B) -> Result<ServerCredential<B>, String> {
        let mut sessions = self
            .owner
            .state
            .sessions
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if *self.owner.state.shutdown.borrow() {
            return Err(format!("{SERVER_NAME} is shutting down"));
        }
        loop {
            let mut secret = [0u8; 32];
            rand::rngs::OsRng
                .try_fill_bytes(&mut secret)
                .map_err(|_| format!("Failed to generate {SERVER_NAME} credential"))?;
            let authorization = format!("Bearer {}", URL_SAFE_NO_PAD.encode(secret));
            if sessions.contains_key(&authorization) {
                continue;
            }
            let (shutdown, _) = watch::channel(false);
            let scope = backend.scope();
            let catalog = ToolCatalog::new(scope, backend.deferred_tools());
            let session = Arc::new(Session {
                backend,
                scope,
                catalog,
                control: Mutex::new(Control {
                    negotiated: None,
                    initialized: false,
                    discovered: None,
                    calls: HashMap::new(),
                }),
                shutdown,
            });
            sessions.insert(authorization.clone(), session.clone());
            return Ok(ServerCredential {
                url: format!("{}/mcp", self.owner.state.origin),
                authorization,
                _lease: CredentialLease {
                    server: self.owner.clone(),
                    session,
                },
            });
        }
    }

    fn shutdown(&self) {
        self.owner.state.peers.close();
        let mut sessions = self
            .owner
            .state
            .sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        self.owner.state.shutdown.send_replace(true);
        self.owner.state.webhooks.clear();
        self.owner.state.workflow_hooks.clear();
        self.owner.task.abort();
        for (_, session) in sessions.drain() {
            let _control = session.control.lock().unwrap_or_else(|e| e.into_inner());
            session.shutdown.send_replace(true);
            session.backend.revoke();
        }
    }
}

async fn start_server<B: Backend>() -> Result<Server<B>, String> {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .map_err(|error| format!("Failed to bind {SERVER_NAME} listener: {error}"))?;
    let address = listener
        .local_addr()
        .map_err(|error| format!("Failed to inspect {SERVER_NAME} listener: {error}"))?;
    let host = address.to_string();
    let origin = format!("http://{host}");
    let (shutdown, _) = watch::channel(false);
    let state = Arc::new(ServerState {
        peers: peers::Book::default(),
        webhooks: Default::default(),
        workflow_hooks: Default::default(),
        host,
        origin,
        sessions: Mutex::new(HashMap::new()),
        call_slots: Arc::new(Semaphore::new(MAX_CALLS)),
        shutdown: shutdown.clone(),
    });
    let listener = LimitedListener {
        listener,
        slots: Arc::new(Semaphore::new(MAX_CONNECTIONS)),
        shutdown: shutdown.subscribe(),
    };
    let router = Router::new()
        .fallback(endpoint::<B>)
        .with_state(state.clone());
    let task = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    Ok(Server {
        owner: Arc::new(ServerOwner { state, task }),
    })
}

#[derive(Clone)]
pub(crate) enum ChatMcpClient {
    Standard,
    Antigravity,
    Dsh,
    Gemini(gemini_questions::GeminiQuestions),
}

#[derive(Clone)]
pub(crate) enum AppBackend {
    Chat {
        app: AppHandle,
        conversation_id: String,
        client: ChatMcpClient,
        files: client::SessionFiles,
        links: peers::Outgoing,
        previews: html_render::live::PreviewBook,
        orchestration_grant: Option<String>,
    },
    Voice {
        app: AppHandle,
        session_id: String,
    },
    #[cfg(test)]
    Test {
        scope: ToolScope,
    },
    #[cfg(test)]
    TestRender {
        attachments_dir: std::path::PathBuf,
        conversation_id: String,
    },
}
impl AppBackend {
    fn conversation_id(&self) -> Option<&str> {
        match self {
            Self::Voice { .. } => None,
            Self::Chat {
                conversation_id, ..
            } => Some(conversation_id),
            #[cfg(test)]
            Self::TestRender {
                conversation_id, ..
            } => Some(conversation_id),
            #[cfg(test)]
            Self::Test { .. } => None,
        }
    }
}

#[cfg(test)]
#[derive(Default)]
pub(crate) struct TestWireCalls(pub parking_lot::Mutex<Vec<(String, String)>>);

impl Backend for AppBackend {
    #[cfg(test)]
    fn record_wire_call(&self, name: &str) {
        if let Self::Chat {
            app,
            conversation_id,
            ..
        } = self
        {
            if let Some(calls) = app.try_state::<TestWireCalls>() {
                calls
                    .0
                    .lock()
                    .push((conversation_id.clone(), name.to_owned()));
            }
        }
    }
    fn scope(&self) -> ToolScope {
        match self {
            Self::Voice { .. } => ToolScope::Voice,
            Self::Chat {
                client: ChatMcpClient::Gemini(_),
                ..
            } => ToolScope::GeminiChat,
            Self::Chat {
                client: ChatMcpClient::Antigravity,
                ..
            } => ToolScope::AntigravityChat,
            Self::Chat { .. } => ToolScope::Chat,
            #[cfg(test)]
            Self::Test { scope } => *scope,
            #[cfg(test)]
            Self::TestRender { .. } => ToolScope::Chat,
        }
    }

    fn simplify_schemas_for_dsh(&self) -> bool {
        matches!(
            self,
            Self::Chat {
                client: ChatMcpClient::Dsh,
                ..
            }
        )
    }

    fn deferred_tools(&self) -> Vec<Value> {
        match self {
            Self::Voice { app, .. } => voice_deferred_tools(app),
            Self::Chat {
                app,
                conversation_id,
                orchestration_grant,
                client: chat_client,
                ..
            } if app
                .try_state::<crate::chat::orchestration_queue::OrchestrationQueue>()
                .is_some() =>
            {
                let source = crate::chat::orchestration::workspace_source(
                    app,
                    conversation_id,
                    orchestration_grant.as_deref(),
                    true,
                );
                let writable = source.is_ok();
                let source = source
                    .or_else(|_| {
                        crate::chat::orchestration::workspace_source(
                            app,
                            conversation_id,
                            orchestration_grant.as_deref(),
                            false,
                        )
                    })
                    .ok();
                let readable = source.is_some();
                let workflow_bot = !readable
                    && active_workflow_bot_grant(app, conversation_id)
                        .is_some_and(|stamp| Some(&stamp) == orchestration_grant.as_ref());
                let can_link = writable
                    && app
                        .state::<crate::chat::orchestration_queue::OrchestrationQueue>()
                        .owner(conversation_id)
                        .is_none();
                crate::chat::orchestration::Tool::definitions_for_scope(
                    crate::scheduled_tasks::tools::mcp_enabled(app),
                    writable,
                )
                .filter(|_| readable)
                .chain(workspace::definitions(writable).filter(|_| readable))
                .map(|definition| peers::include_peer_targets(definition, can_link, chat_client))
                .chain(developer::definitions(writable, can_link).filter(|_| readable))
                .chain(
                    client::ClientTool::definitions(
                        matches!(chat_client, ChatMcpClient::Gemini(_)),
                        writable,
                    )
                    .filter(|_| readable),
                )
                .chain(services::definitions(app, source.as_ref(), writable))
                .chain(peers::definitions().filter(|_| can_link))
                .chain(readable.then(html_render::live::definition))
                .chain(
                    (writable && crate::scheduled_tasks::tools::mcp_enabled(app))
                        .then(webhook::definition),
                )
                .chain(
                    (readable
                        && crate::automation::tools::mcp_enabled_for_conversation(
                            app,
                            conversation_id,
                        ))
                    .then(|| crate::automation::tools::mcp_definition(writable)),
                )
                .chain(
                    (readable || workflow_bot)
                        .then(|| {
                            crate::bots::tools::mcp_definitions_for_conversation(
                                app,
                                conversation_id,
                                writable || workflow_bot,
                            )
                        })
                        .into_iter()
                        .flatten()
                        .filter(|tool| {
                            !workflow_bot || tool["name"] == crate::bots::tools::BOT_SEND_TOOL
                        }),
                )
                .collect()
            }
            _ => Vec::new(),
        }
    }

    async fn call(&self, name: &str, arguments: &Value) -> Result<ToolOutput, String> {
        match self {
            Self::Voice { app, .. } => execute_voice_tool(app, name, arguments).await,
            Self::Chat {
                client: ChatMcpClient::Gemini(questions),
                ..
            } if name == gemini_questions::TOOL => {
                questions.ask(arguments.clone()).await.map(Into::into)
            }
            Self::Chat {
                app,
                conversation_id,
                orchestration_grant,
                files,
                links,
                previews,
                client,
            } => {
                let grant = orchestration_grant.as_deref();
                if peers::handles(name, arguments) {
                    return peers::call(app, conversation_id, grant, links, name, arguments)
                        .await
                        .map(Into::into);
                }
                if name == webhook::NAME {
                    let fencing = crate::peer_handoff::resolve_fencing_origin_in_app(app, conversation_id)?;
                    crate::peer_handoff::assert_not_fenced(
                        fencing.as_ref(),
                        "configure host webhooks",
                    )?;
                    let owner = app.state::<KivioServer>();
                    let server = owner.server.get().ok_or("MCP listener unavailable")?;
                    let state = &server.owner.state;
                    return Ok(state
                        .webhooks
                        .configure(&state.origin, app, conversation_id, grant, arguments)
                        .await?
                        .into());
                }
                if workflow_hooks::handles(name, arguments) {
                    let fencing = crate::peer_handoff::resolve_fencing_origin_in_app(app, conversation_id)?;
                    crate::peer_handoff::assert_not_fenced(
                        fencing.as_ref(),
                        "configure host workflow hooks",
                    )?;
                    let owner = app.state::<KivioServer>();
                    let server = owner.server.get().ok_or("MCP listener unavailable")?;
                    let state = &server.owner.state;
                    return state
                        .workflow_hooks
                        .configure(&state.origin, app, conversation_id, grant, arguments)
                        .await
                        .map(Into::into);
                }
                if name == html_render::live::NAME {
                    crate::chat::orchestration::workspace_source(
                        app,
                        conversation_id,
                        grant,
                        false,
                    )?;
                    return previews.call(app, conversation_id, grant, arguments).await;
                }
                if let Some(service) = services::Service::find(name) {
                    return service.call(app, conversation_id, grant, arguments).await;
                }
                if let Some(tool) = client::ClientTool::find(name) {
                    return Ok(tool
                        .call(app, conversation_id, grant, files, arguments)
                        .await?
                        .into());
                }
                if name == crate::automation::tools::TOOL_NAME {
                    let require_writable =
                        !crate::automation::tools::is_read_only_action(arguments);
                    if require_writable {
                        let fencing = crate::peer_handoff::resolve_fencing_origin_in_app(
                            app,
                            conversation_id,
                        )?;
                        crate::peer_handoff::assert_not_fenced(
                            fencing.as_ref(),
                            "modify host automations",
                        )?;
                    }
                    crate::chat::orchestration::workspace_source(
                        app,
                        conversation_id,
                        grant,
                        require_writable,
                    )?;
                    let (text, structured) =
                        crate::automation::tools::execute_mcp_tool(app, conversation_id, arguments)
                            .await?;
                    return Ok(ToolOutput {
                        text,
                        structured,
                        image_png_base64: None,
                        pending_image: None,
                    });
                }
                if crate::bots::tools::is_bot_tool_name(name) {
                    let require_writable =
                        !crate::bots::tools::is_read_only_bot_tool_call(name, arguments);
                    if require_writable {
                        let fencing = crate::peer_handoff::resolve_fencing_origin_in_app(
                            app,
                            conversation_id,
                        )?;
                        crate::peer_handoff::assert_not_fenced(
                            fencing.as_ref(),
                            "modify host bots",
                        )?;
                    }
                    let source = crate::chat::orchestration::workspace_source(
                        app,
                        conversation_id,
                        grant,
                        require_writable,
                    )
                    .or_else(|error| {
                        if name == crate::bots::tools::BOT_SEND_TOOL
                            && active_workflow_bot_grant(app, conversation_id)
                                .is_some_and(|stamp| Some(stamp.as_str()) == grant)
                        {
                            crate::chat::storage::load_conversation(app, conversation_id)
                        } else {
                            Err(error)
                        }
                    })?;
                    if matches!(client, ChatMcpClient::Antigravity)
                        && source.bot_id.is_some()
                        && name == crate::bots::tools::BOT_SEND_TOOL
                        && ((arguments["action"] == "send" && arguments["purpose"] != "status")
                            || crate::bots::tools::has_create_initial_task(arguments)
                            || (arguments["action"] == "reply"
                                && (arguments["reply_to"].is_string()
                                    || arguments["request_id"].as_str().is_some_and(|id| {
                                        id.starts_with(crate::bots::direct::PREFIX)
                                    }))))
                        && arguments["operation_key"]
                            .as_str()
                            .is_none_or(|key| key.trim().is_empty())
                    {
                        return Err("此客户端的收发回执需要 operation_key。为本次发送指定唯一键，重试时沿用同一个键。".into());
                    }
                    return crate::bots::tools::execute_bot_tool(
                        app,
                        conversation_id,
                        name,
                        arguments,
                    )
                    .await
                    .map(Into::into);
                }
                if let Some(tool) = developer::find(name) {
                    return tool.call(app, conversation_id, grant, arguments).await;
                }
                if let Some(result) =
                    workspace::call(app, conversation_id, grant, name, arguments.clone()).await
                {
                    return result.map(Into::into);
                }
                match crate::chat::orchestration::Tool::find(name) {
                    Some(tool) => {
                        let value = tool
                            .call(
                                app,
                                Caller::Chat {
                                    source: conversation_id,
                                    grant: orchestration_grant.as_deref(),
                                },
                                arguments.clone(),
                            )
                            .await?;
                        Ok(value.into())
                    }
                    None => html_render::call_tool(app, conversation_id, name, arguments)
                        .await
                        .map(Into::into),
                }
            }
            #[cfg(test)]
            Self::Test { .. } => Err("Test credential has no tool backend".to_string()),
            #[cfg(test)]
            Self::TestRender {
                attachments_dir, ..
            } => {
                if name != html_render::HTML_RENDER_TOOL {
                    return Err(format!("Unknown HTML tool: {name}"));
                }
                html_render::call_render_in_directory(attachments_dir, arguments)
                    .await
                    .map(Into::into)
            }
        }
    }

    fn complete(
        &self,
        name: &str,
        arguments: &Value,
        mut output: ToolOutput,
        deadline: Instant,
    ) -> Result<ToolOutput, String> {
        if let Self::Chat {
            app,
            conversation_id,
            orchestration_grant,
            ..
        } = self
        {
            if let Some(image) = output.pending_image.take() {
                return image.publish(
                    app,
                    conversation_id,
                    orchestration_grant.as_deref(),
                    output,
                    deadline,
                );
            }
        }
        match self.conversation_id() {
            Some(conversation_id) => chat_tool_output(conversation_id, name, arguments, output),
            None => Ok(output),
        }
    }

    fn revoke(&self) {
        if let Self::Chat {
            files,
            previews,
            links,
            ..
        } = self
        {
            links.close();
            files.clear();
            previews.revoke();
        }
        if let Some(conversation_id) = self.conversation_id() {
            html_render::clear_pending_renders(conversation_id);
            developer::device::close_conversation_devices(conversation_id);
        }
    }

    fn working(&self, count: usize) {
        if let Self::Voice { app, session_id } = self {
            let _ = app.emit(
                "voice-codex-event",
                json!({
                    "sessionId": session_id,
                    "type": "working",
                    "count": count,
                }),
            );
        }
    }
}

fn chat_tool_output(
    conversation_id: &str,
    name: &str,
    arguments: &Value,
    result: ToolOutput,
) -> Result<ToolOutput, String> {
    if name == html_render::HTML_RENDER_TOOL {
        let structured = result
            .structured
            .as_ref()
            .ok_or_else(|| "HTML render returned no reference".to_string())?;
        let reference = html_render::HtmlRenderReference::deserialize(structured)
            .map_err(|error| format!("Invalid HTML render reference: {error}"))?;
        html_render::record_pending_render(conversation_id, reference, arguments);
    }
    Ok(result)
}

fn complete_tool_call<B: Backend>(
    session: &Session<B>,
    key: &str,
    call: CatalogCall<'_>,
    output: ToolOutput,
    deadline: Instant,
) -> Result<Result<ToolOutput, String>, StatusCode> {
    let control = session
        .control
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    if *session.shutdown.borrow() {
        return Err(StatusCode::UNAUTHORIZED);
    }
    if !control.calls.get(key).is_some_and(Option::is_some) {
        return Err(StatusCode::ACCEPTED);
    }
    if Instant::now() >= deadline {
        return Ok(Err(session.scope.timeout_message().into()));
    }
    Ok(match call {
        CatalogCall::Invoke { name, arguments } => {
            session.backend.complete(name, arguments, output, deadline)
        }
        CatalogCall::Search(_) | CatalogCall::Names(_) => Ok(output),
    })
}

#[derive(Default)]
pub(crate) struct KivioServer {
    server: tokio::sync::OnceCell<Server<AppBackend>>,
    stopped: AtomicBool,
    developer_worker: Mutex<Option<developer::WatchWorker>>,
}

impl KivioServer {
    pub(crate) fn preview_books(
        &self,
        conversation_id: &str,
    ) -> Vec<html_render::live::PreviewBook> {
        let Some(server) = self.server.get() else {
            return Vec::new();
        };
        let sessions = server
            .owner
            .state
            .sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        sessions
            .values()
            .filter_map(|session| match &session.backend {
                AppBackend::Chat {
                    conversation_id: id,
                    previews,
                    ..
                } if id == conversation_id => Some(previews.clone()),
                _ => None,
            })
            .collect()
    }

    pub(crate) fn resume_developer(&self, app: &AppHandle) {
        let mut worker = self
            .developer_worker
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if worker.is_some() || self.stopped.load(Ordering::Acquire) {
            return;
        }
        match developer::resume(app) {
            Ok(current) => *worker = current,
            Err(error) => eprintln!("Could not resume developer watches: {error}"),
        }
    }

    async fn running(&self) -> Result<&Server<AppBackend>, String> {
        if self.stopped.load(Ordering::Acquire) {
            return Err(format!("{SERVER_NAME} is shutting down"));
        }
        let server = self.server.get_or_try_init(start_server).await?;
        if self.stopped.load(Ordering::Acquire) {
            server.shutdown();
            return Err(format!("{SERVER_NAME} is shutting down"));
        }
        Ok(server)
    }

    async fn issue(&self, backend: AppBackend) -> Result<McpCredential, String> {
        self.running().await?.issue(backend)
    }

    pub(crate) fn schedule_webhook_status(
        &self,
        app: &AppHandle,
        task_id: &str,
    ) -> Result<crate::scheduled_tasks::types::WebhookStatusInfo, String> {
        let Some(server) = self.server.get() else {
            // Still validate that the task exists.
            let _ = crate::scheduled_tasks::service(app).get(task_id)?;
            return Ok(crate::scheduled_tasks::types::WebhookStatusInfo {
                active: false,
                url: None,
                method: "POST",
            });
        };
        server.owner.state.webhooks.status_for_user(app, task_id)
    }

    pub(crate) async fn schedule_webhook_issue(
        &self,
        app: &AppHandle,
        task_id: &str,
    ) -> Result<crate::scheduled_tasks::types::WebhookStatusInfo, String> {
        let server = self.running().await?;
        server
            .owner
            .state
            .webhooks
            .issue_for_user(&server.owner.state.origin, app, task_id)
    }

    pub(crate) fn schedule_webhook_revoke(
        &self,
        app: &AppHandle,
        task_id: &str,
    ) -> Result<bool, String> {
        let _ = crate::scheduled_tasks::service(app).get(task_id)?;
        let Some(server) = self.server.get() else {
            return Ok(false);
        };
        Ok(server.owner.state.webhooks.revoke_for_user(task_id))
    }

    pub(crate) fn resolve_peer_host_job(
        &self,
        link_id: uuid::Uuid,
        job_id: uuid::Uuid,
    ) -> Option<(Option<String>, String)> {
        let server = self.server.get()?;
        peers::resolve_host_job(&server.owner.state.peers, link_id, job_id)
    }

    pub(crate) fn publish_peer_protocol_event(
        &self,
        event: &crate::chat::protocol::ChatProtocolEvent,
    ) {
        if let Some(server) = self.server.get() {
            server.owner.state.peers.host.publish_protocol_event(event);
        }
    }

    pub(crate) async fn dispatch_incoming_peer_action(
        &self,
        app: &AppHandle,
        admitted: crate::peer_handoff::AuthenticatedIncomingLink,
        payload: Value,
    ) -> Result<Value, String> {
        let server = self.running().await?;
        peers::dispatch_persistent_incoming_action(
            &server.owner.state.peers,
            app,
            admitted,
            payload,
        )
        .await
    }

    pub(crate) fn shutdown(&self) {
        self.stopped.store(true, Ordering::Release);
        self.developer_worker
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .take();
        if let Some(server) = self.server.get() {
            server.shutdown();
        }
    }
}

/// Only the archived conversation of a currently running workflow Bot can use this grant.
/// The ordinary workspace grant deliberately rejects archived conversations.
fn active_workflow_bot_grant(app: &AppHandle, id: &str) -> Option<String> {
    if !id.starts_with("conv_auto_") {
        return None;
    }
    let conversation = crate::chat::storage::load_conversation(app, id).ok()?;
    let bot_id = conversation.bot_id.as_deref()?;
    if !conversation.archived
        || crate::chat::orchestration::is_read_only(&conversation)
        || !crate::bots::try_service(app)?
            .memory_turns
            .is_active_bot_turn(bot_id, id)
    {
        return None;
    }
    let stamp = crate::chat::orchestration::credential_stamp(app, &conversation).ok()?;
    Some(format!("workflow-bot:{bot_id}:{stamp}"))
}

pub(crate) async fn issue_chat_credential(
    app: &AppHandle,
    conversation_id: &str,
    client: ChatMcpClient,
) -> Result<McpCredential, String> {
    app.state::<KivioServer>()
        .issue(AppBackend::Chat {
            app: app.clone(),
            conversation_id: conversation_id.to_string(),
            client,
            files: client::SessionFiles::default(),
            links: peers::Outgoing::default(),
            previews: html_render::live::PreviewBook::default(),
            orchestration_grant: crate::chat::orchestration::credential_grant(app, conversation_id)
                .or_else(|| active_workflow_bot_grant(app, conversation_id)),
        })
        .await
}

fn voice_deferred_tools(app: &AppHandle) -> Vec<Value> {
    if app
        .try_state::<crate::chat::orchestration_queue::OrchestrationQueue>()
        .is_none()
    {
        return Vec::new();
    }
    let mut tools: Vec<Value> = Tool::definitions(false).collect();
    if crate::bots::try_service(app).is_some() {
        tools.push(crate::bots::tools::mcp_bot_send_definition());
    }
    tools
}

async fn execute_voice_tool(
    app: &AppHandle,
    name: &str,
    arguments: &Value,
) -> Result<ToolOutput, String> {
    if name == crate::bots::tools::BOT_SEND_TOOL {
        return crate::bots::tools::execute_voice_bot_tool(app, arguments)
            .await
            .map(Into::into);
    }
    let tool = Tool::find(name).ok_or("Unknown orchestration tool")?;
    let value = tool.call(app, Caller::Voice, arguments.clone()).await?;
    Ok(value.into())
}

pub(crate) fn native_voice_gateway(name: &str) -> crate::mcp::types::ChatToolDefinition {
    let mut definition = catalog::discovery_definitions(ToolScope::Voice, false)
        .into_iter()
        .find(|tool| tool["name"] == name)
        .expect("registered discovery tool");
    let schema = definition["inputSchema"].take();
    crate::mcp::types::native_orchestration_tool(
        name,
        definition["description"].as_str().unwrap(),
        schema,
    )
}

pub(crate) async fn call_native_voice_gateway(
    app: &AppHandle,
    source: &str,
    name: &str,
    arguments: &Value,
) -> Result<String, String> {
    let conversation = crate::chat::repository::repository(app)
        .get(app, source)
        .await
        .map_err(crate::chat::repository::repository_error)?;
    if !crate::chat::voice_orchestrator::is_brain_conversation(&conversation) {
        return Err("Voice orchestration requires the voice orchestration conversation".into());
    }
    let catalog = ToolCatalog::new(ToolScope::Voice, voice_deferred_tools(app));
    match catalog.resolve(name, arguments)? {
        CatalogCall::Search(query) => Ok(catalog.search(query).text),
        CatalogCall::Names(query) => Ok(catalog.names(query).text),
        CatalogCall::Invoke { name, arguments } => {
            Ok(execute_voice_tool(app, name, arguments).await?.text)
        }
    }
}

pub(crate) async fn issue_voice_credential(
    app: &AppHandle,
    session_id: &str,
) -> Result<McpCredential, String> {
    app.state::<KivioServer>()
        .issue(AppBackend::Voice {
            app: app.clone(),
            session_id: session_id.to_string(),
        })
        .await
}

#[cfg(test)]
pub(crate) struct TestCredentialProbe {
    server: Arc<ServerOwner<AppBackend>>,
    authorization: String,
}

#[cfg(test)]
impl TestCredentialProbe {
    pub(crate) fn is_active(&self) -> bool {
        self.server
            .state
            .sessions
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .contains_key(&self.authorization)
    }
}

#[cfg(test)]
pub(crate) async fn issue_test_chat_credential(
) -> Result<(McpCredential, TestCredentialProbe), String> {
    let server = start_server().await?;
    let credential = server.issue(AppBackend::Test {
        scope: ToolScope::Chat,
    })?;
    let probe = TestCredentialProbe {
        server: server.owner.clone(),
        authorization: credential.authorization.clone(),
    };
    Ok((credential, probe))
}

async fn stopped(mut shutdown: watch::Receiver<bool>) {
    if !*shutdown.borrow() {
        let _ = shutdown.changed().await;
    }
}

// axum spawns connection tasks independently of its accept loop. Cap them and
// make their sockets close on owner drop, including incomplete HTTP headers.
struct LimitedListener {
    listener: TcpListener,
    slots: Arc<Semaphore>,
    shutdown: watch::Receiver<bool>,
}

impl axum::serve::Listener for LimitedListener {
    type Io = LimitedStream;
    type Addr = std::net::SocketAddr;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        let permit = self
            .slots
            .clone()
            .acquire_owned()
            .await
            .expect("connection semaphore is never closed");
        let (stream, address) = axum::serve::Listener::accept(&mut self.listener).await;
        let shutdown = self.shutdown.clone();
        (
            LimitedStream {
                stream,
                _permit: permit,
                shutdown: Box::pin(stopped(shutdown)),
                deadline: Box::pin(tokio::time::sleep(HEADER_TIMEOUT)),
                header_prefix: 0,
                headers_complete: false,
            },
            address,
        )
    }

    fn local_addr(&self) -> io::Result<Self::Addr> {
        self.listener.local_addr()
    }
}

struct LimitedStream {
    stream: TcpStream,
    _permit: OwnedSemaphorePermit,
    shutdown: Pin<Box<dyn Future<Output = ()> + Send>>,
    deadline: Pin<Box<Sleep>>,
    header_prefix: usize,
    headers_complete: bool,
}

impl LimitedStream {
    fn expired(&mut self, cx: &mut Context<'_>) -> bool {
        self.shutdown.as_mut().poll(cx).is_ready() || self.deadline.as_mut().poll(cx).is_ready()
    }
}

fn closed_socket() -> io::Error {
    io::Error::new(
        io::ErrorKind::ConnectionAborted,
        "voice MCP connection closed",
    )
}

impl AsyncRead for LimitedStream {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        if self.expired(cx) {
            return Poll::Ready(Err(closed_socket()));
        }
        let before = buf.filled().len();
        let result = Pin::new(&mut self.stream).poll_read(cx, buf);
        if matches!(result, Poll::Ready(Ok(()))) && !self.headers_complete {
            for &byte in &buf.filled()[before..] {
                if byte == b"\r\n\r\n"[self.header_prefix] {
                    self.header_prefix += 1;
                    if self.header_prefix == 4 {
                        self.headers_complete = true;
                        self.deadline
                            .as_mut()
                            .reset(Instant::now() + CONNECTION_TIMEOUT);
                        break;
                    }
                } else {
                    self.header_prefix = usize::from(byte == b'\r');
                }
            }
        }
        result
    }
}

impl AsyncWrite for LimitedStream {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        data: &[u8],
    ) -> Poll<io::Result<usize>> {
        if self.expired(cx) {
            return Poll::Ready(Err(closed_socket()));
        }
        Pin::new(&mut self.stream).poll_write(cx, data)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        if self.expired(cx) {
            return Poll::Ready(Err(closed_socket()));
        }
        Pin::new(&mut self.stream).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_shutdown(cx)
    }
}

fn one_header<'a>(headers: &'a HeaderMap, name: &'static str) -> Result<Option<&'a str>, ()> {
    let all = headers.get_all(name);
    let mut values = all.iter();
    let first = values.next();
    if values.next().is_some() {
        return Err(());
    }
    first
        .map(|value| value.to_str().map_err(|_| ()))
        .transpose()
}

pub(crate) fn same_secret(actual: &str, expected: &str) -> bool {
    actual.len() == expected.len()
        && actual
            .as_bytes()
            .iter()
            .zip(expected.as_bytes())
            .fold(0u8, |diff, (a, b)| diff | (a ^ b))
            == 0
}

fn validate_request_origin<B>(
    state: &ServerState<B>,
    request: &Request<Body>,
) -> Result<(), StatusCode> {
    let headers = request.headers();
    if one_header(headers, "host").ok().flatten() != Some(state.host.as_str())
        || request
            .uri()
            .authority()
            .is_some_and(|authority| authority.as_str() != state.host)
    {
        return Err(StatusCode::FORBIDDEN);
    }
    match one_header(headers, "origin") {
        Ok(None) => Ok(()),
        Ok(Some(origin)) if origin == state.origin => Ok(()),
        _ => Err(StatusCode::FORBIDDEN),
    }
}

fn authorize<B>(
    state: &ServerState<B>,
    request: &Request<Body>,
) -> Result<Arc<Session<B>>, StatusCode> {
    let headers = request.headers();
    validate_request_origin(state, request)?;
    let authorization = one_header(headers, "authorization")
        .ok()
        .flatten()
        .ok_or(StatusCode::UNAUTHORIZED)?;
    let session = state
        .sessions
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .iter()
        .find_map(|(secret, session)| same_secret(authorization, secret).then(|| session.clone()))
        .ok_or(StatusCode::UNAUTHORIZED)?;
    match one_header(headers, "mcp-protocol-version") {
        Ok(None) => {}
        Ok(Some(version)) if VERSIONS.contains(&version) => {}
        _ => return Err(StatusCode::BAD_REQUEST),
    }
    Ok(session)
}

pub(crate) fn accepts_json(headers: &HeaderMap) -> bool {
    accepts_media(headers, "application/json", "application/*")
}

fn accepts_media(headers: &HeaderMap, expected: &str, wildcard: &str) -> bool {
    let all = headers.get_all(header::ACCEPT);
    if all.iter().next().is_none() {
        return true;
    }
    let mut best: Option<(u8, f32)> = None;
    for item in all
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
    {
        let mut parts = item.split(';');
        let media = parts.next().unwrap_or("").trim();
        let specificity = if media.eq_ignore_ascii_case(expected) {
            2
        } else if media.eq_ignore_ascii_case(wildcard) {
            1
        } else if media == "*/*" {
            0
        } else {
            continue;
        };
        let mut quality = 1.0f32;
        for part in parts {
            if let Some((name, value)) = part.trim().split_once('=') {
                if name.trim().eq_ignore_ascii_case("q") {
                    quality = value.trim().parse().unwrap_or(0.0);
                }
            }
        }
        if !quality.is_finite() || !(0.0..=1.0).contains(&quality) {
            quality = 0.0;
        }
        if best.is_none_or(|(current, q)| {
            specificity > current || (specificity == current && quality > q)
        }) {
            best = Some((specificity, quality));
        }
    }
    best.is_some_and(|(_, quality)| quality > 0.0)
}

fn rpc_result(id: Value, result: Value) -> Response {
    Json(json!({"jsonrpc": "2.0", "id": id, "result": result})).into_response()
}

fn rpc_error(status: StatusCode, id: Value, code: i32, message: &str) -> Response {
    (
        status,
        Json(json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}})),
    )
        .into_response()
}

fn valid_id(id: &Value) -> bool {
    id.is_string() || id.as_i64().is_some() || id.as_u64().is_some()
}

async fn endpoint<B: Backend>(
    State(state): State<Arc<ServerState<B>>>,
    request: Request<Body>,
) -> Response {
    let http_version = request.version();
    let mut response = handle_request(state, request).await;
    // The connection's deadline covers one complete HTTP/1 exchange, including
    // slow headers and bodies, rather than cutting short a later reused request.
    if http_version != Version::HTTP_2 {
        response
            .headers_mut()
            .insert(header::CONNECTION, HeaderValue::from_static("close"));
    }
    response
}

async fn handle_request<B: Backend>(
    state: Arc<ServerState<B>>,
    request: Request<Body>,
) -> Response {
    if request.uri().path() == peers::PATH
        || request.uri().path().starts_with(peers::SUBPATH_PREFIX)
    {
        return peers::endpoint(&state, request).await;
    }
    let workflow_hook = request.uri().path().starts_with(workflow_hooks::PREFIX);
    if workflow_hook || request.uri().path().starts_with(webhook::PREFIX) {
        if let Err(status) = validate_request_origin(&state, &request) {
            return status.into_response();
        }
        if *state.shutdown.borrow() {
            return StatusCode::SERVICE_UNAVAILABLE.into_response();
        }
        let Ok(_permit) = state.call_slots.clone().try_acquire_owned() else {
            return StatusCode::TOO_MANY_REQUESTS.into_response();
        };
        return if workflow_hook {
            state.workflow_hooks.receive(request).await
        } else {
            state.webhooks.receive(request).await
        };
    }
    let session = match authorize(&state, &request) {
        Ok(session) => session,
        Err(status) => {
            let mut response = status.into_response();
            if status == StatusCode::UNAUTHORIZED {
                response
                    .headers_mut()
                    .insert(header::WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
            }
            return response;
        }
    };
    if request.uri().path() != "/mcp" {
        return StatusCode::NOT_FOUND.into_response();
    }
    if request.method() != Method::POST {
        let mut response = StatusCode::METHOD_NOT_ALLOWED.into_response();
        response
            .headers_mut()
            .insert(header::ALLOW, HeaderValue::from_static("POST"));
        return response;
    }
    match one_header(request.headers(), "content-type") {
        Ok(Some(value))
            if value
                .split(';')
                .next()
                .unwrap_or("")
                .trim()
                .eq_ignore_ascii_case("application/json") => {}
        _ => return StatusCode::UNSUPPORTED_MEDIA_TYPE.into_response(),
    }
    if !accepts_json(request.headers()) {
        return StatusCode::NOT_ACCEPTABLE.into_response();
    }
    let accepts_events = accepts_media(request.headers(), "text/event-stream", "text/*");
    let bytes = tokio::select! {
        biased;
        _ = stopped(state.shutdown.subscribe()) => return StatusCode::SERVICE_UNAVAILABLE.into_response(),
        _ = stopped(session.shutdown.subscribe()) => return StatusCode::UNAUTHORIZED.into_response(),
        result = tokio::time::timeout(BODY_TIMEOUT, to_bytes(request.into_body(), session.scope.body_limit())) => match result {
            Ok(Ok(bytes)) => bytes,
            Ok(Err(_)) => return StatusCode::PAYLOAD_TOO_LARGE.into_response(),
            Err(_) => return StatusCode::REQUEST_TIMEOUT.into_response(),
        },
    };
    let message: Value = match serde_json::from_slice(&bytes) {
        Ok(value) => value,
        Err(_) => return rpc_error(StatusCode::BAD_REQUEST, Value::Null, -32700, "Parse error"),
    };
    let Some(object) = message.as_object() else {
        return rpc_error(
            StatusCode::BAD_REQUEST,
            Value::Null,
            -32600,
            "Invalid Request",
        );
    };
    let id = object.get("id").cloned();
    if object.get("jsonrpc").and_then(Value::as_str) != Some("2.0")
        || id.as_ref().is_some_and(|value| !valid_id(value))
        || object.get("params").is_some_and(|value| !value.is_object())
    {
        return rpc_error(
            StatusCode::BAD_REQUEST,
            Value::Null,
            -32600,
            "Invalid Request",
        );
    }
    let Some(method) = object.get("method").and_then(Value::as_str) else {
        if !object.contains_key("method")
            && id.is_some()
            && (object.contains_key("result") ^ object.contains_key("error"))
        {
            return StatusCode::ACCEPTED.into_response();
        }
        return rpc_error(
            StatusCode::BAD_REQUEST,
            Value::Null,
            -32600,
            "Invalid Request",
        );
    };
    let params = object.get("params");
    let Some(id) = id else {
        match method {
            "notifications/initialized" => {
                let mut control = session
                    .control
                    .lock()
                    .unwrap_or_else(|error| error.into_inner());
                if control.negotiated.is_none() {
                    return StatusCode::BAD_REQUEST.into_response();
                }
                control.initialized = true;
            }
            "notifications/cancelled" => {
                if let Some(id) = params
                    .and_then(|params| params.get("requestId"))
                    .filter(|id| valid_id(id))
                {
                    let mut control = session
                        .control
                        .lock()
                        .unwrap_or_else(|error| error.into_inner());
                    if let Some(cancel) = control
                        .calls
                        .get_mut(&id.to_string())
                        .and_then(Option::take)
                    {
                        let _ = cancel.send(());
                    }
                }
            }
            _ => {}
        }
        return StatusCode::ACCEPTED.into_response();
    };

    match method {
        "initialize" => {
            let version = params
                .and_then(|params| params.get("protocolVersion"))
                .and_then(Value::as_str);
            let capabilities = params.and_then(|params| params.get("capabilities"));
            let info = params.and_then(|params| params.get("clientInfo"));
            if version.is_none()
                || !capabilities.is_some_and(Value::is_object)
                || !info.is_some_and(|value| {
                    value.get("name").is_some_and(Value::is_string)
                        && value.get("version").is_some_and(Value::is_string)
                })
            {
                return rpc_error(StatusCode::OK, id, -32602, "Invalid initialize parameters");
            }
            let version = VERSIONS
                .iter()
                .copied()
                .find(|supported| Some(*supported) == version)
                .unwrap_or("2025-11-25");
            let dynamic = accepts_events
                && matches!(session.scope, ToolScope::Chat)
                && capabilities
                    .and_then(|caps| caps.pointer("/experimental/kivio.dynamicToolList"))
                    .is_some_and(Value::is_object);
            {
                let mut control = session
                    .control
                    .lock()
                    .unwrap_or_else(|error| error.into_inner());
                control.negotiated = Some(version);
                control.initialized = false;
                control.discovered = dynamic.then(Default::default);
            }
            let mut result = json!({
                "protocolVersion": version,
                "capabilities": {"tools": {"listChanged": dynamic}},
                "serverInfo": server_info(version),
            });
            if session.catalog.has_schedule() {
                result["instructions"] = json!(crate::scheduled_tasks::tools::CLI_INSTRUCTIONS);
            }
            rpc_result(id, result)
        }
        "ping" => rpc_result(id, json!({})),
        "tools/list" | "tools/call" => {
            if !session
                .control
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .initialized
            {
                return rpc_error(StatusCode::OK, id, -32002, "Server not initialized");
            }
            if method == "tools/list" {
                if params.and_then(|params| params.get("cursor")).is_some() {
                    return rpc_error(StatusCode::OK, id, -32602, "Invalid cursor");
                }
                let control = session
                    .control
                    .lock()
                    .unwrap_or_else(|error| error.into_inner());
                let mut listed = session.catalog.listed(session.scope);
                if let Some(names) = &control.discovered {
                    listed.extend(session.catalog.discovered_tools(names));
                }
                if session.backend.simplify_schemas_for_dsh() {
                    let simplified: Vec<Value> = listed
                        .into_iter()
                        .map(catalog::simplify_tool_for_dsh)
                        .collect();
                    return rpc_result(id, json!({"tools": simplified}));
                }
                return rpc_result(id, json!({"tools": listed}));
            }
            let Some(name) = params
                .and_then(|params| params.get("name"))
                .and_then(Value::as_str)
            else {
                return rpc_error(StatusCode::OK, id, -32602, "Invalid tool name");
            };
            let empty = json!({});
            let arguments = params
                .and_then(|params| params.get("arguments"))
                .unwrap_or(&empty);
            let call = match session.catalog.resolve(name, arguments) {
                Ok(call) => call,
                Err(message) => return rpc_error(StatusCode::OK, id, -32602, message),
            };
            let permit = match state.call_slots.clone().try_acquire_owned() {
                Ok(permit) => permit,
                Err(_) => {
                    return rpc_error(StatusCode::OK, id, -32000, "Too many concurrent tool calls")
                }
            };
            let (cancel, cancelled) = oneshot::channel();
            let key = id.to_string();
            {
                let mut control = session
                    .control
                    .lock()
                    .unwrap_or_else(|error| error.into_inner());
                if control.calls.contains_key(&key) {
                    return rpc_error(StatusCode::OK, id, -32600, "Duplicate request ID");
                }
                control.calls.insert(key.clone(), Some(cancel));
                session.backend.working(control.calls.len());
            }
            let pending_call = PendingCall {
                session: session.clone(),
                key,
                _permit: permit,
            };
            #[cfg(test)]
            session.backend.record_wire_call(name);
            let run = async {
                match call {
                    CatalogCall::Search(query) => {
                        let dynamic = session
                            .control
                            .lock()
                            .unwrap_or_else(|error| error.into_inner())
                            .discovered
                            .is_some();
                        Ok(if dynamic {
                            session.catalog.dynamic_search(query)
                        } else {
                            session.catalog.search(query)
                        })
                    }
                    CatalogCall::Names(query) => Ok(session.catalog.names(query)),
                    CatalogCall::Invoke { name, arguments } => {
                        session.backend.call(name, arguments).await
                    }
                }
            };
            let deadline = Instant::now() + TOOL_TIMEOUT;
            let result = tokio::select! {
                biased;
                _ = stopped(state.shutdown.subscribe()) => return StatusCode::SERVICE_UNAVAILABLE.into_response(),
                _ = stopped(session.shutdown.subscribe()) => return StatusCode::UNAUTHORIZED.into_response(),
                _ = cancelled => return StatusCode::ACCEPTED.into_response(),
                result = tokio::time::timeout_at(deadline, run) => match result {
                    Ok(result) => result,
                    Err(_) => Err(session.scope.timeout_message().to_string()),
                },
            };
            let result = match result {
                Ok(output) => {
                    match complete_tool_call(&session, &pending_call.key, call, output, deadline) {
                        Ok(result) => result,
                        Err(status) => return status.into_response(),
                    }
                }
                Err(error) => Err(error),
            };
            let (output, is_error) = match result {
                Ok(output) => (output, false),
                Err(error) => (ToolOutput::from(error), true),
            };
            let mut content = vec![json!({"type": "text", "text": output.text})];
            if let Some(image) = output.image_png_base64 {
                content.push(json!({"type": "image", "data": image, "mimeType": "image/png"}));
            }
            let mut result = json!({"content": content, "isError": is_error});
            if let Some(structured) = output.structured {
                result["structuredContent"] = structured;
            }
            if matches!(call, CatalogCall::Search(_)) && !is_error {
                let mut control = session
                    .control
                    .lock()
                    .unwrap_or_else(|error| error.into_inner());
                if let Some(loaded) = &mut control.discovered {
                    let before = loaded.len();
                    for tool in result
                        .pointer("/structuredContent/tools")
                        .and_then(Value::as_array)
                        .into_iter()
                        .flatten()
                    {
                        if let Some(name) = tool["name"].as_str() {
                            if !catalog::CHAT_ORCHESTRATION_TOOLS.contains(&name) {
                                loaded.insert(name.to_owned());
                            }
                        }
                    }
                    if loaded.len() != before && accepts_events {
                        let notice =
                            json!({"jsonrpc":"2.0","method":"notifications/tools/list_changed"});
                        let reply = json!({"jsonrpc":"2.0","id":id,"result":result});
                        return ([(header::CONTENT_TYPE, "text/event-stream")],
                            format!("event: message\ndata: {notice}\n\nevent: message\ndata: {reply}\n\n")).into_response();
                    }
                }
            }
            rpc_result(id, result)
        }
        _ => rpc_error(StatusCode::OK, id, -32601, "Method not found"),
    }
}

struct PendingCall<B: Backend> {
    session: Arc<Session<B>>,
    key: String,
    _permit: OwnedSemaphorePermit,
}

impl<B: Backend> Drop for PendingCall<B> {
    fn drop(&mut self) {
        let mut control = self
            .session
            .control
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if control.calls.remove(&self.key).is_some() {
            self.session.backend.working(control.calls.len());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::sync::Notify;

    const CHAT_TOOL_NAMES: [&str; 3] = ["html_render", "tool_search", "tool_call"];

    fn listed_names(response: &Value) -> Vec<&str> {
        response["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|tool| tool["name"].as_str().unwrap())
            .collect()
    }

    #[test]
    fn server_icon_is_transparent_png_and_only_advertised_on_supported_versions() {
        assert!(server_info("2025-06-18").get("icons").is_none());
        let info = server_info("2025-11-25");
        let src = info["icons"][0]["src"].as_str().unwrap();
        let bytes = STANDARD
            .decode(src.strip_prefix("data:image/png;base64,").unwrap())
            .unwrap();
        let image = image::load_from_memory(&bytes).unwrap().to_rgba8();
        assert_eq!(
            info["icons"][0]["sizes"][0],
            format!("{}x{}", image.width(), image.height())
        );
        assert_eq!(image.get_pixel(0, 0)[3], 0);
        assert!(image.pixels().any(|pixel| pixel[3] == 255));
    }

    #[derive(Clone)]
    struct ScopedBackend {
        conversation: &'static str,
        scope: ToolScope,
        started: Arc<Notify>,
        workspace_tools: bool,
        dsh_schemas: bool,
    }

    impl Backend for ScopedBackend {
        fn scope(&self) -> ToolScope {
            self.scope
        }

        fn simplify_schemas_for_dsh(&self) -> bool {
            self.dsh_schemas
        }

        fn deferred_tools(&self) -> Vec<Value> {
            if self.workspace_tools || matches!(self.scope, ToolScope::Voice) {
                Tool::definitions(false).collect()
            } else {
                Vec::new()
            }
        }

        async fn call(&self, name: &str, arguments: &Value) -> Result<ToolOutput, String> {
            if arguments.get("wait") == Some(&json!(true)) {
                self.started.notify_one();
                std::future::pending::<()>().await;
            }
            Ok(ToolOutput {
                text: if name == html_render::HTML_RENDER_TOOL {
                    "Rendered page htmlrender-00000000-0000-4000-8000-000000000000.".to_string()
                } else {
                    self.conversation.to_string()
                },
                structured: Some(if name == html_render::HTML_RENDER_TOOL {
                    json!({
                        "type": "html_render",
                        "attachmentId": "htmlrender-00000000-0000-4000-8000-000000000000",
                        "title": self.conversation,
                        "height": 480
                    })
                } else {
                    json!({"width": 728})
                }),
                image_png_base64: (name == html_render::HTML_PREVIEW_TOOL)
                    .then(|| "aGVsbG8=".to_string()),
                pending_image: None,
            })
        }

        fn complete(
            &self,
            name: &str,
            _arguments: &Value,
            output: ToolOutput,
            _deadline: Instant,
        ) -> Result<ToolOutput, String> {
            if output.image_png_base64.is_some() && name != html_render::HTML_PREVIEW_TOOL {
                return Err("Preview completed under the wrong tool name".into());
            }
            Ok(output)
        }
    }

    fn backend(conversation: &'static str) -> ScopedBackend {
        ScopedBackend {
            conversation,
            scope: ToolScope::Chat,
            started: Arc::new(Notify::new()),
            workspace_tools: false,
            dsh_schemas: false,
        }
    }

    #[tokio::test]
    async fn dsh_tools_list_simplifies_input_schemas_over_mcp_wire() {
        let server = start_server().await.unwrap();
        let client = client();
        let credential = server
            .issue(ScopedBackend {
                workspace_tools: true,
                dsh_schemas: true,
                ..backend("dsh chat")
            })
            .unwrap();
        initialize(&client, &credential).await;
        let listed: Value = post(
            &client,
            &credential,
            json!({"jsonrpc":"2.0", "id":2, "method":"tools/list"}),
        )
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
        let tools = listed["result"]["tools"].as_array().unwrap();
        let render = tools
            .iter()
            .find(|tool| tool["name"] == html_render::HTML_RENDER_TOOL)
            .expect("html_render listed");
        assert_eq!(render["inputSchema"]["required"], json!(["title"]));
        assert_eq!(
            render["inputSchema"]["properties"]["page_id"]["type"],
            "string"
        );
        assert!(render["inputSchema"]["properties"]["path"]
            .get("minLength")
            .is_none());
        assert!(render["inputSchema"]["properties"]["html"]
            .get("minLength")
            .is_none());
        assert!(render["inputSchema"]["properties"]["height"]
            .get("minimum")
            .is_none());
        let delegate = tools
            .iter()
            .find(|tool| tool["name"] == Tool::Delegate.name())
            .expect("delegate_task listed");
        assert_eq!(
            delegate["inputSchema"]["properties"]["mode"]["type"],
            json!("string")
        );
    }

    #[tokio::test]
    async fn antigravity_discovers_and_calls_both_html_tools_from_a_fixed_catalog() {
        let server = start_server().await.unwrap();
        let client = client();
        let credential = server
            .issue(ScopedBackend {
                scope: ToolScope::AntigravityChat,
                workspace_tools: true,
                ..backend("antigravity chat")
            })
            .unwrap();
        initialize(&client, &credential).await;
        let list_request = json!({"jsonrpc":"2.0", "id":2, "method":"tools/list"});
        let listed: Value = post(&client, &credential, list_request)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(
            listed_names(&listed),
            [
                "tool_search",
                "tool_call",
                "orchestrator_capabilities",
                "delegate_task",
                "task_status",
            ]
        );
        for name in [
            html_render::HTML_PREVIEW_TOOL,
            html_render::HTML_RENDER_TOOL,
        ] {
            let found =
                call_tool(&client, &credential, "tool_search", json!({"query": name})).await;
            assert_eq!(
                found["result"]["structuredContent"]["tools"][0]["name"],
                name
            );
            let result = call_tool(&client, &credential, "tool_call", json!({
                "name": name, "arguments": {"html": "<p>Chart</p>", "title": "Chart", "height": 480}
            })).await;
            assert_eq!(result["result"]["isError"], false);
            if name == html_render::HTML_PREVIEW_TOOL {
                assert_eq!(result["result"]["content"][1]["mimeType"], "image/png");
            } else {
                assert_eq!(result["result"]["structuredContent"]["type"], name);
            }
        }
    }

    #[tokio::test]
    async fn acp_stdio_bridge_preserves_tool_results_and_revocation() {
        use tokio::io::{
            AsyncBufRead, AsyncBufReadExt, AsyncWrite, AsyncWriteExt, BufReader, Lines,
        };

        async fn send(stdin: &mut (impl AsyncWrite + Unpin), frame: Value) {
            stdin
                .write_all(format!("{frame}\n").as_bytes())
                .await
                .unwrap();
        }
        async fn recv(stdout: &mut Lines<impl AsyncBufRead + Unpin>) -> Value {
            serde_json::from_str(&stdout.next_line().await.unwrap().unwrap()).unwrap()
        }

        let server = start_server().await.unwrap();
        let backend = backend("stdio conversation");
        let started = backend.started.clone();
        let credential = server.issue(backend).unwrap();
        let session = credential._lease.session.clone();
        let bridge = stdio::StdioBridge::new(&credential.url, &credential.authorization).unwrap();
        let (client, transport) = tokio::io::duplex(8192);
        let (input, output) = tokio::io::split(transport);
        let (output_reader, mut input_writer) = tokio::io::split(client);
        let task = tokio::spawn(async move { bridge.run(input, output).await.unwrap() });
        let mut replies = BufReader::new(output_reader).lines();

        tokio::time::timeout(Duration::from_secs(10), async {
            send(
                &mut input_writer,
                json!({
                    "jsonrpc":"2.0", "id":1, "method":"initialize", "params":{
                        "protocolVersion":"2025-11-25", "capabilities":{"experimental":{"kivio.dynamicToolList":{}}},
                        "clientInfo":{"name":"acp-stdio-test", "version":"1"}
                    }
                }),
            )
            .await;
            send(
                &mut input_writer,
                json!({"jsonrpc":"2.0", "method":"notifications/initialized"}),
            )
            .await;
            send(
                &mut input_writer,
                json!({"jsonrpc":"2.0", "id":2, "method":"tools/list"}),
            )
            .await;
            let initialized = recv(&mut replies).await;
            assert_eq!(initialized["result"]["serverInfo"]["name"], SERVER_NAME);
            assert_eq!(initialized["result"]["capabilities"]["tools"]["listChanged"], true);
            let catalog = recv(&mut replies).await;
            assert_eq!(listed_names(&catalog), CHAT_TOOL_NAMES);

            send(&mut input_writer, json!({
                "jsonrpc":"2.0","id":"names","method":"tools/call","params":{
                    "name":"tool_search","arguments":{"query":"preview","names_only":true}}
            })).await;
            let directory = recv(&mut replies).await;
            assert_eq!(directory["result"]["structuredContent"],json!({"names":["html_preview"]}));

            send(
                &mut input_writer,
                json!({"jsonrpc":"2.0", "id":"search", "method":"tools/call",
                "params":{"name":"tool_search", "arguments":{"query":"HTML_PREVIEW"}}}),
            )
            .await;
            assert_eq!(recv(&mut replies).await["method"], "notifications/tools/list_changed");
            let search = recv(&mut replies).await;
            assert_eq!(search["id"], "search");
            let discovery = &search["result"]["structuredContent"];
            let tool = &discovery["tools"][0];
            assert_eq!(tool["name"], "html_preview");
            assert!(tool.get("inputSchema").is_none());
            send(&mut input_writer,json!({"jsonrpc":"2.0","id":"refreshed","method":"tools/list"})).await;
            let refreshed=recv(&mut replies).await;
            assert_eq!(
                refreshed["result"]["tools"]
                    .as_array()
                    .unwrap()
                    .last()
                    .unwrap()["inputSchema"]["properties"]["path"]["type"],
                "string"
            );
            assert_eq!(
                serde_json::from_str::<Value>(search["result"]["content"][0]["text"].as_str().unwrap()).unwrap(),
                *discovery
            );

            send(
                &mut input_writer,
                json!({"jsonrpc":"2.0", "id":"preview", "method":"tools/call",
                "params":{"name":"tool_call", "arguments":{"name":tool["name"],"arguments":{"html":"<p>preview</p>"}}}}),
            )
            .await;
            let preview = recv(&mut replies).await;
            assert_eq!(preview["id"], "preview");
            assert_eq!(
                preview["result"]["content"][0]["text"],
                "stdio conversation"
            );
            assert_eq!(preview["result"]["content"][1]["data"], "aGVsbG8=");
            assert_eq!(preview["result"]["structuredContent"]["width"], 728);

            send(
                &mut input_writer,
                json!({"jsonrpc":"2.0", "id":3, "method":"tools/call",
                "params":{"name":"tool_call", "arguments":{"name":"html_preview","arguments":{"wait":true}}}}),
            )
            .await;
            started.notified().await;
            send(
                &mut input_writer,
                json!({"jsonrpc":"2.0", "method":"notifications/cancelled",
                "params":{"requestId":3}}),
            )
            .await;
            while !session.control.lock().unwrap().calls.is_empty() {
                tokio::task::yield_now().await;
            }

            drop(credential);
            send(
                &mut input_writer,
                json!({"jsonrpc":"2.0", "id":4, "method":"tools/list"}),
            )
            .await;
            let revoked = recv(&mut replies).await;
            assert_eq!(revoked["id"], 4);
            assert_eq!(
                revoked["error"]["message"],
                "Kivio-server returned HTTP 401"
            );
            input_writer.shutdown().await.unwrap();
            task.await.unwrap();
        })
        .await
        .unwrap();
    }

    fn client() -> reqwest::Client {
        reqwest::Client::builder().no_proxy().build().unwrap()
    }

    fn post<B: Backend>(
        client: &reqwest::Client,
        credential: &ServerCredential<B>,
        message: Value,
    ) -> reqwest::RequestBuilder {
        client
            .post(&credential.url)
            .header(header::AUTHORIZATION, &credential.authorization)
            .json(&message)
    }

    async fn call_tool<B: Backend>(
        client: &reqwest::Client,
        credential: &ServerCredential<B>,
        name: &str,
        arguments: Value,
    ) -> Value {
        post(
            client,
            credential,
            json!({"jsonrpc": "2.0", "id": 5, "method": "tools/call", "params": {"name": name, "arguments": arguments}}),
        )
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap()
    }

    async fn initialize<B: Backend>(client: &reqwest::Client, credential: &ServerCredential<B>) {
        let response = post(
            client,
            credential,
            json!({
                "jsonrpc": "2.0", "id": 1, "method": "initialize",
                "params": {"protocolVersion": "2025-11-25", "capabilities": {},
                    "clientInfo": {"name": "test", "version": "1"}}
            }),
        )
        .send()
        .await
        .unwrap();
        let body: Value = response.json().await.unwrap();
        assert_eq!(body["result"]["serverInfo"]["name"], SERVER_NAME);
        assert_eq!(
            body["result"]["capabilities"]["tools"]["listChanged"],
            false
        );
        let response = post(
            client,
            credential,
            json!({
                "jsonrpc": "2.0", "method": "notifications/initialized"
            }),
        )
        .send()
        .await
        .unwrap();
        assert_eq!(response.status(), StatusCode::ACCEPTED);
    }

    async fn server() -> Server<ScopedBackend> {
        start_server().await.unwrap()
    }

    #[tokio::test]
    async fn pi_extension_calls_shared_server_with_scoped_credentials() {
        use crate::proc::NoConsoleWindow;
        let node = "node";
        if !tokio::process::Command::new(node)
            .arg("--version")
            .no_console_window()
            .output()
            .await
            .is_ok_and(|output| output.status.success())
        {
            eprintln!("Node.js is unavailable; skipping Pi extension integration");
            return;
        }
        let server = server().await;
        for conversation in ["pi-conversation-a", "pi-conversation-b"] {
            let credential = server
                .issue(ScopedBackend {
                    workspace_tools: true,
                    ..backend(conversation)
                })
                .unwrap();
            let extension = crate::external_agents::providers::pi::chat_mcp_extension().unwrap();
            let output = tokio::time::timeout(
                Duration::from_secs(30),
                tokio::process::Command::new(node)
                    .args(["--input-type=module", "-e", r#"
                        import assert from 'node:assert/strict';
                        import { pathToFileURL } from 'node:url';
                        const { default: extension } = await import(pathToFileURL(process.env.KIVIO_TEST_EXTENSION));
                        const fetch = globalThis.fetch;
                        let listRequests = 0;
                        globalThis.fetch = (url, options) => {
                          if (JSON.parse(options.body).method === 'tools/list') listRequests++;
                          return fetch(url, options);
                        };
                        const tools = new Map();
                        const dynamic = process.env.KIVIO_TEST_CONVERSATION.endsWith('-a');
                        let activeTools = [];
                        await extension({
                          on() {},
                          registerTool: tool => tools.set(tool.name, tool),
                          ...(dynamic ? {
                            getActiveTools: () => activeTools,
                            setActiveTools: names => { activeTools = names; },
                          } : {}),
                        });
                        assert.deepEqual([...tools.keys()], [
                          'mcp__Kivio-server__html_render', 'mcp__Kivio-server__tool_search', 'mcp__Kivio-server__tool_call',
                          'mcp__Kivio-server__orchestrator_capabilities', 'mcp__Kivio-server__delegate_task', 'mcp__Kivio-server__task_status',
                        ]);
                        const capabilities = await tools.get('mcp__Kivio-server__orchestrator_capabilities').execute('capabilities', {});
                        assert.equal(capabilities.content[0].text, process.env.KIVIO_TEST_CONVERSATION);
                        const search = await tools.get('mcp__Kivio-server__tool_search').execute('search', { query: 'preview screenshot' });
                        const [tool] = JSON.parse(search.content[0].text).tools;
                        assert.equal(tool.name, 'html_preview');
                        let preview;
                        if (dynamic) {
                          assert.equal(tool.inputSchema, undefined);
                          assert.equal(tools.get('mcp__Kivio-server__html_preview').parameters.properties.path.type, 'string');
                          assert.deepEqual(activeTools, ['mcp__Kivio-server__html_preview']);
                          preview = await tools.get('mcp__Kivio-server__html_preview').execute('preview', { html: '<p>preview</p>' });
                        } else {
                          assert.equal(tool.inputSchema.properties.path.type, 'string');
                          assert.equal(tools.has('mcp__Kivio-server__html_preview'), false);
                          preview = await tools.get('mcp__Kivio-server__tool_call').execute('preview', {
                            name: 'html_preview', arguments: { html: '<p>preview</p>' },
                          });
                        }
                        await tools.get('mcp__Kivio-server__tool_search').execute('again', { query: 'html_preview' });
                        assert.equal(preview.content[0].text, process.env.KIVIO_TEST_CONVERSATION);
                        assert.equal(preview.content[1].type, 'image');
                        assert.equal(preview.content[1].data, 'aGVsbG8=');
                        const render = await tools.get('mcp__Kivio-server__html_render').execute('render', {});
                        assert.equal(render.structuredContent.type, 'html_render');
                        assert.equal(listRequests, dynamic ? 2 : 1);
                    "#])
                    .env("KIVIO_TEST_EXTENSION", extension.path())
                    .env("KIVIO_TEST_CONVERSATION", conversation)
                    .env("KIVIO_MCP_URL", &credential.url)
                    .env("KIVIO_MCP_AUTHORIZATION", &credential.authorization)
                    .no_console_window()
                    .kill_on_drop(true)
                    .output(),
            ).await.unwrap().unwrap();
            assert!(
                output.status.success(),
                "Pi MCP integration failed: {}",
                String::from_utf8_lossy(&output.stderr)
            );
        }
        assert!(server.owner.state.sessions.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn discovery_keeps_each_scope_and_rejects_invalid_gateway_calls() {
        let client = client();
        let server = server().await;
        let chat = server.issue(backend("chat")).unwrap();
        let gemini = server
            .issue(ScopedBackend {
                scope: ToolScope::GeminiChat,
                ..backend("gemini")
            })
            .unwrap();
        let voice = server
            .issue(ScopedBackend {
                scope: ToolScope::Voice,
                ..backend("voice")
            })
            .unwrap();
        for credential in [&chat, &gemini, &voice] {
            initialize(&client, credential).await;
        }

        let catalog: Value = post(
            &client,
            &gemini,
            json!({"jsonrpc":"2.0","id":2,"method":"tools/list"}),
        )
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
        assert_eq!(
            listed_names(&catalog),
            ["html_render", "tool_search", "tool_call", "kivio_ask_user"]
        );
        assert_eq!(
            call_tool(&client, &gemini, "kivio_ask_user", json!({})).await["result"]["isError"],
            false
        );
        assert_eq!(
            call_tool(&client, &chat, "kivio_ask_user", json!({})).await["error"]["code"],
            -32602
        );

        let all = call_tool(&client, &gemini, "tool_search", json!({"query":""})).await;
        assert_eq!(
            all["result"]["structuredContent"]["tools"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        assert_eq!(
            all["result"]["structuredContent"]["tools"][0]["name"],
            "html_preview"
        );
        assert_eq!(all["result"]["structuredContent"]["truncated"], false);
        let no_matches = call_tool(
            &client,
            &gemini,
            "tool_search",
            json!({"query":"界".repeat(256)}),
        )
        .await;
        assert_eq!(
            no_matches["result"]["structuredContent"],
            json!({"tools":[],"truncated":false})
        );
        for arguments in [
            json!({}),
            json!({"query":42}),
            json!({"query":"界".repeat(257)}),
        ] {
            assert_eq!(
                call_tool(&client, &chat, "tool_search", arguments).await["error"]["code"],
                -32602
            );
        }

        for name in [
            "tool_search",
            "tool_call",
            "html_render",
            "kivio_ask_user",
            "kivio_send_message",
            "HTML_PREVIEW",
            "unknown",
        ] {
            let response = call_tool(
                &client,
                &gemini,
                "tool_call",
                json!({"name":name,"arguments":{}}),
            )
            .await;
            assert_eq!(response["error"]["code"], -32602, "{name}");
        }
        for arguments in [
            json!({"name":"html_preview"}),
            json!({"name":"html_preview","arguments":[]}),
            json!({"name":"html_preview","arguments":null}),
        ] {
            assert_eq!(
                call_tool(&client, &chat, "tool_call", arguments).await["error"]["code"],
                -32602
            );
        }
        for (name, arguments) in [
            ("tool_call", json!({"name":"html_preview","arguments":{}})),
            ("html_preview", json!({})),
        ] {
            assert_eq!(
                call_tool(&client, &voice, name, arguments).await["error"]["code"],
                -32602,
                "{name}"
            );
        }
    }

    #[tokio::test]
    async fn shared_service_isolates_tools_and_limits_and_keeps_chat_alive_after_hangup() {
        let service = KivioServer::default();
        let temp = tempfile::tempdir().unwrap();
        let conversation = format!("mcp-shared-{}", uuid::Uuid::new_v4());
        let (chat, voice) = tokio::join!(
            service.issue(AppBackend::TestRender {
                attachments_dir: temp.path().to_path_buf(),
                conversation_id: conversation.clone(),
            }),
            service.issue(AppBackend::Test {
                scope: ToolScope::Voice
            }),
        );
        let chat = chat.unwrap();
        let voice = voice.unwrap();
        assert_eq!(chat.url, voice.url);
        assert_ne!(chat.authorization, voice.authorization);
        let client = client();
        initialize(&client, &chat).await;
        initialize(&client, &voice).await;
        for (credential, tool_count, forbidden) in
            [(&chat, 3, "kivio_send_message"), (&voice, 2, "html_render")]
        {
            let listed: Value = post(
                &client,
                credential,
                json!({"jsonrpc":"2.0", "id":2, "method":"tools/list"}),
            )
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
            assert_eq!(listed_names(&listed).len(), tool_count);
            let denied: Value = post(
                &client,
                credential,
                json!({
                    "jsonrpc":"2.0", "id":3, "method":"tools/call",
                    "params":{"name":forbidden, "arguments":{}}
                }),
            )
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
            assert_eq!(denied["error"]["code"], -32602);
        }
        // The same valid body exceeds only the voice credential's limit.
        let large_ping = json!({"jsonrpc":"2.0", "id":4, "method":"ping",
            "params":{"padding":" ".repeat(MAX_BODY)}});
        assert_eq!(
            post(&client, &voice, large_ping.clone())
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::PAYLOAD_TOO_LARGE
        );
        assert_eq!(
            post(&client, &chat, large_ping)
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::OK
        );

        let revoked_request = post(
            &client,
            &voice,
            json!({"jsonrpc":"2.0", "id":5, "method":"ping"}),
        );
        drop(voice);
        assert_eq!(
            revoked_request.send().await.unwrap().status(),
            StatusCode::UNAUTHORIZED
        );
        let rendered: Value = post(
            &client,
            &chat,
            json!({
                "jsonrpc":"2.0", "id":6, "method":"tools/call",
                "params":{"name":"html_render", "arguments":{
                    "html":"<p>chat survives hangup</p>", "title":"After hangup", "height":480
                }}
            }),
        )
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
        assert_eq!(rendered["result"]["isError"], false);
        let id = rendered["result"]["structuredContent"]["attachmentId"]
            .as_str()
            .unwrap();
        assert_eq!(
            std::fs::read_to_string(temp.path().join(format!("{id}.html"))).unwrap(),
            "<p>chat survives hangup</p>"
        );
        service.shutdown();
        assert!(html_render::take_pending_render(&conversation, id).is_none());
        assert!(service
            .issue(AppBackend::Test {
                scope: ToolScope::Voice
            })
            .await
            .is_err());
    }

    #[tokio::test]
    async fn hangup_cancels_only_voice_requests_and_reconnection_gets_new_credentials() {
        let server = server().await;
        let voice_backend = ScopedBackend {
            scope: ToolScope::Voice,
            ..backend("voice")
        };
        let chat_backend = backend("chat");
        let voice = server.issue(voice_backend.clone()).unwrap();
        let chat = server.issue(chat_backend.clone()).unwrap();
        let client = client();
        initialize(&client, &voice).await;
        initialize(&client, &chat).await;
        let mut tasks = Vec::new();
        for (credential, backend, tool) in [
            (&voice, &voice_backend, "kivio_thread_list"),
            (&chat, &chat_backend, "html_preview"),
        ] {
            let request = post(
                &client,
                credential,
                json!({
                    "jsonrpc":"2.0", "id":42, "method":"tools/call",
                    "params":{"name":tool, "arguments":{"wait":true}}
                }),
            );
            tasks.push(tokio::spawn(async move { request.send().await }));
            tokio::time::timeout(Duration::from_secs(3), backend.started.notified())
                .await
                .unwrap();
        }
        let old_token = voice.authorization.clone();
        drop(voice);
        let voice_task = tasks.remove(0);
        assert_eq!(
            tokio::time::timeout(Duration::from_secs(3), voice_task)
                .await
                .unwrap()
                .unwrap()
                .unwrap()
                .status(),
            StatusCode::UNAUTHORIZED
        );
        assert!(!tasks[0].is_finished());
        let reconnected = server.issue(voice_backend).unwrap();
        assert_eq!(reconnected.url, chat.url);
        assert_ne!(reconnected.authorization, old_token);
        initialize(&client, &reconnected).await;
        let result: Value = post(
            &client,
            &reconnected,
            json!({
                "jsonrpc":"2.0", "id":42, "method":"tools/call",
                "params":{"name":"kivio_thread_list", "arguments":{}}
            }),
        )
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
        assert_eq!(result["result"]["content"][0]["text"], "voice");
        drop(chat);
        assert_eq!(
            tokio::time::timeout(Duration::from_secs(3), tasks.remove(0))
                .await
                .unwrap()
                .unwrap()
                .unwrap()
                .status(),
            StatusCode::UNAUTHORIZED
        );
    }

    #[tokio::test]
    async fn shutdown_revokes_all_scopes_and_closes_idle_connections() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let server = server().await;
        let chat = server.issue(backend("chat")).unwrap();
        let voice = server
            .issue(ScopedBackend {
                scope: ToolScope::Voice,
                ..backend("voice")
            })
            .unwrap();
        let mut socket = TcpStream::connect(
            chat.url
                .trim_start_matches("http://")
                .trim_end_matches("/mcp"),
        )
        .await
        .unwrap();
        socket
            .write_all(b"POST /mcp HTTP/1.1\r\nHost: ")
            .await
            .unwrap();
        server.shutdown();
        for credential in [&chat, &voice] {
            assert!(*credential._lease.session.shutdown.borrow());
        }
        assert!(server.issue(backend("late")).is_err());
        let mut buffer = [0u8; 1];
        let read = tokio::time::timeout(Duration::from_secs(3), socket.read(&mut buffer))
            .await
            .unwrap();
        assert!(matches!(read, Ok(0) | Err(_)));
        assert!(TcpStream::connect(
            chat.url
                .trim_start_matches("http://")
                .trim_end_matches("/mcp")
        )
        .await
        .is_err());

        let not_started = KivioServer::default();
        not_started.shutdown();
        assert!(not_started
            .issue(AppBackend::Test {
                scope: ToolScope::Chat
            })
            .await
            .is_err());
        assert!(not_started.server.get().is_none());
    }

    #[tokio::test]
    async fn chat_http_publishes_real_html_only_for_the_authorized_conversation() {
        let temp = tempfile::tempdir().unwrap();
        let first_dir = temp.path().join("first");
        let second_dir = temp.path().join("second");
        std::fs::create_dir_all(&first_dir).unwrap();
        std::fs::create_dir_all(&second_dir).unwrap();
        let first_conversation = format!("mcp-http-first-{}", uuid::Uuid::new_v4());
        let second_conversation = format!("mcp-http-second-{}", uuid::Uuid::new_v4());
        let server = start_server().await.unwrap();
        let first = server
            .issue(AppBackend::TestRender {
                attachments_dir: first_dir.clone(),
                conversation_id: first_conversation.clone(),
            })
            .unwrap();
        let second = server
            .issue(AppBackend::TestRender {
                attachments_dir: second_dir.clone(),
                conversation_id: second_conversation.clone(),
            })
            .unwrap();
        let other_server = start_server().await.unwrap();
        let other_token = other_server
            .issue(AppBackend::Test {
                scope: ToolScope::Chat,
            })
            .unwrap();
        let client = client();
        initialize(&client, &first).await;
        initialize(&client, &second).await;

        let listed: Value = post(
            &client,
            &first,
            json!({
                "jsonrpc": "2.0", "id": 2, "method": "tools/list"
            }),
        )
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
        assert_eq!(listed_names(&listed), CHAT_TOOL_NAMES);

        let title = "HTTP render";
        let first_html = "<html><body><p>first conversation</p></body></html>";
        let second_html = "<html><body><p>second conversation</p></body></html>";
        let first_call = json!({
            "jsonrpc": "2.0", "id": 3, "method": "tools/call",
            "params": {"name": html_render::HTML_RENDER_TOOL, "arguments": {
                "html": first_html, "title": title, "height": 480,
                "conversationId": &second_conversation
            }}
        });
        let denied = client
            .post(&first.url)
            .header(header::AUTHORIZATION, &other_token.authorization)
            .json(&first_call)
            .send()
            .await
            .unwrap();
        assert_eq!(denied.status(), StatusCode::UNAUTHORIZED);
        assert!(std::fs::read_dir(&first_dir).unwrap().next().is_none());

        let invalid: Value = post(
            &client,
            &first,
            json!({
                "jsonrpc": "2.0", "id": 4, "method": "tools/call",
                "params": {"name": html_render::HTML_RENDER_TOOL, "arguments": {
                    "html": first_html, "title": "", "height": 420
                }}
            }),
        )
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
        assert_eq!(invalid["result"]["isError"], true);
        assert!(std::fs::read_dir(&first_dir).unwrap().next().is_none());

        let first_result: Value = post(&client, &first, first_call)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(first_result["result"]["isError"], false);
        assert_eq!(first_result["result"]["content"][0]["type"], "text");
        let first_reference = first_result["result"]["structuredContent"].clone();
        assert_eq!(first_reference["type"], "html_render");
        assert_eq!(first_reference["title"], title);
        assert_eq!(first_reference["height"], 480);
        let first_id = first_reference["attachmentId"].as_str().unwrap();
        assert!(first_result["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .starts_with(&format!("Rendered page {first_id}.")));
        assert_eq!(
            std::fs::read_to_string(first_dir.join(format!("{first_id}.html"))).unwrap(),
            first_html
        );
        assert!(html_render::take_pending_render(&second_conversation, first_id).is_none());

        let current_result: Value = post(
            &client,
            &first,
            json!({
                "jsonrpc": "2.0", "id": 6, "method": "tools/call",
                "params": {"name": html_render::HTML_RENDER_TOOL, "arguments": {
                    "html": "<p>new page with the same title</p>", "title": title, "height": 480
                }}
            }),
        )
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
        assert_eq!(current_result["result"]["isError"], false);
        let current_reference = current_result["result"]["structuredContent"].clone();
        let current_id = current_reference["attachmentId"].as_str().unwrap();
        assert_ne!(first_id, current_id);
        assert!(current_result["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .starts_with(&format!("Rendered page {current_id}.")));
        assert_eq!(
            serde_json::to_value(
                html_render::take_pending_render(&first_conversation, current_id).unwrap()
            )
            .unwrap(),
            current_reference
        );
        assert_eq!(
            serde_json::to_value(
                html_render::take_pending_render(&first_conversation, first_id).unwrap()
            )
            .unwrap(),
            first_reference
        );

        let abandoned_result: Value = post(
            &client,
            &first,
            json!({
                "jsonrpc": "2.0", "id": 7, "method": "tools/call",
                "params": {"name": html_render::HTML_RENDER_TOOL, "arguments": {
                    "html": "<p>abandoned on revoke</p>", "title": title, "height": 480
                }}
            }),
        )
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
        assert_eq!(abandoned_result["result"]["isError"], false);
        let abandoned_id = abandoned_result["result"]["structuredContent"]["attachmentId"]
            .as_str()
            .unwrap();
        assert!(abandoned_result["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .starts_with(&format!("Rendered page {abandoned_id}.")));

        let second_result: Value = post(
            &client,
            &second,
            json!({
                "jsonrpc": "2.0", "id": 5, "method": "tools/call",
                "params": {"name": html_render::HTML_RENDER_TOOL, "arguments": {
                    "html": second_html, "title": title, "height": 480,
                    "conversationId": &first_conversation
                }}
            }),
        )
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
        assert_eq!(second_result["result"]["isError"], false);
        let second_reference = second_result["result"]["structuredContent"].clone();
        let second_id = second_reference["attachmentId"].as_str().unwrap();
        assert!(second_result["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .starts_with(&format!("Rendered page {second_id}.")));
        assert_ne!(first_id, second_id);
        assert_eq!(
            std::fs::read_to_string(second_dir.join(format!("{second_id}.html"))).unwrap(),
            second_html
        );
        assert!(!first_dir.join(format!("{second_id}.html")).exists());
        assert!(!second_dir.join(format!("{first_id}.html")).exists());
        assert!(html_render::take_pending_render(&first_conversation, second_id).is_none());
        drop(first);
        assert!(html_render::take_pending_render(&first_conversation, abandoned_id).is_none());
        assert_eq!(
            serde_json::to_value(
                html_render::take_pending_render(&second_conversation, second_id).unwrap()
            )
            .unwrap(),
            second_reference
        );
    }

    #[tokio::test]
    async fn chat_http_scopes_credentials_and_preserves_tool_results() {
        let server = server().await;
        let first = server.issue(backend("first")).unwrap();
        let second = server.issue(backend("second")).unwrap();
        let client = client();
        assert_eq!(first.url, second.url);
        assert!(first.url.starts_with("http://127.0.0.1:"));
        assert!(!same_secret(&first.authorization, &second.authorization));

        initialize(&client, &first).await;
        let before_init: Value = post(
            &client,
            &second,
            json!({
                "jsonrpc": "2.0", "id": 2, "method": "tools/list"
            }),
        )
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
        assert_eq!(before_init["error"]["code"], -32002);
        initialize(&client, &second).await;

        let listed: Value = post(
            &client,
            &first,
            json!({
                "jsonrpc": "2.0", "id": 3, "method": "tools/list"
            }),
        )
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
        assert_eq!(listed_names(&listed), CHAT_TOOL_NAMES);

        for (credential, conversation) in [(&first, "first"), (&second, "second")] {
            let render: Value = post(
                &client,
                credential,
                json!({
                    "jsonrpc": "2.0", "id": 4, "method": "tools/call",
                    "params": {"name": html_render::HTML_RENDER_TOOL, "arguments": {}}
                }),
            )
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
            let id = render["result"]["structuredContent"]["attachmentId"]
                .as_str()
                .unwrap();
            assert!(render["result"]["content"][0]["text"]
                .as_str()
                .unwrap()
                .starts_with(&format!("Rendered page {id}.")));
            assert_eq!(render["result"]["structuredContent"]["title"], conversation);
            assert_eq!(render["result"]["structuredContent"]["type"], "html_render");
            assert_eq!(render["result"]["isError"], false);
        }
        let search = call_tool(
            &client,
            &first,
            "tool_search",
            json!({"query": "  PREVIEW ScReEnShOt  "}),
        )
        .await;
        let tool = &search["result"]["structuredContent"]["tools"][0];
        assert_eq!(tool["name"], "html_preview");
        let definition = html_render::tool_definitions()
            .into_iter()
            .find(|tool| tool["name"] == "html_preview")
            .unwrap();
        assert_eq!(*tool, definition);
        let arguments = json!({"html": "<p>preview</p>", "width": 728});
        let direct = call_tool(&client, &first, "html_preview", arguments.clone()).await;
        let preview = call_tool(
            &client,
            &first,
            "tool_call",
            json!({"name": tool["name"], "arguments": arguments}),
        )
        .await;
        assert_eq!(preview["result"], direct["result"]);
        assert_eq!(
            preview["result"]["content"][1],
            json!({
                "type": "image", "data": "aGVsbG8=", "mimeType": "image/png"
            })
        );
        assert_eq!(preview["result"]["structuredContent"]["width"], 728);

        let ping = json!({"jsonrpc": "2.0", "id": 6, "method": "ping"});
        assert_eq!(
            client
                .post(&first.url)
                .json(&ping)
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            post(&client, &first, ping.clone())
                .header(header::AUTHORIZATION, &first.authorization)
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            post(&client, &first, ping.clone())
                .header(header::ORIGIN, "https://evil.example")
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            post(&client, &first, ping)
                .header(header::HOST, "evil.example")
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::FORBIDDEN
        );
    }

    #[tokio::test]
    async fn chat_revocation_cancels_only_its_own_calls() {
        let server = server().await;
        let first_backend = backend("first");
        let second_backend = backend("second");
        let first = server.issue(first_backend.clone()).unwrap();
        let second = server.issue(second_backend.clone()).unwrap();
        let client = client();
        initialize(&client, &first).await;
        initialize(&client, &second).await;

        let call = json!({"jsonrpc": "2.0", "id": 42, "method": "tools/call",
            "params": {"name": "tool_call", "arguments": {"name": "html_preview", "arguments": {"wait": true}}}});
        let first_request = post(&client, &first, call.clone());
        let first_task = tokio::spawn(async move { first_request.send().await });
        tokio::time::timeout(Duration::from_secs(3), first_backend.started.notified())
            .await
            .unwrap();
        let second_request = post(&client, &second, call);
        let second_task = tokio::spawn(async move { second_request.send().await });
        tokio::time::timeout(Duration::from_secs(3), second_backend.started.notified())
            .await
            .unwrap();

        let cancelled = post(
            &client,
            &second,
            json!({
                "jsonrpc": "2.0", "method": "notifications/cancelled", "params": {"requestId": 42}
            }),
        )
        .send()
        .await
        .unwrap();
        assert_eq!(cancelled.status(), StatusCode::ACCEPTED);
        assert_eq!(
            second_task.await.unwrap().unwrap().status(),
            StatusCode::ACCEPTED
        );
        assert!(!first_task.is_finished());

        let old_url = first.url.clone();
        let old_authorization = first.authorization.clone();
        drop(first);
        assert_eq!(
            first_task.await.unwrap().unwrap().status(),
            StatusCode::UNAUTHORIZED
        );
        let ping = json!({"jsonrpc": "2.0", "id": 9, "method": "ping"});
        assert_eq!(
            client
                .post(old_url)
                .header(header::AUTHORIZATION, old_authorization)
                .json(&ping)
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            post(&client, &second, ping).send().await.unwrap().status(),
            StatusCode::OK
        );
    }

    #[tokio::test]
    async fn chat_accepts_full_escaped_html_but_still_bounds_bodies() {
        let server = server().await;
        let credential = server.issue(backend("first")).unwrap();
        let client = client();
        initialize(&client, &credential).await;
        assert!(TOOL_TIMEOUT >= Duration::from_secs(120));
        let accepted = post(&client, &credential, json!({
            "jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": {"name": html_render::HTML_RENDER_TOOL, "arguments": {"html": "\0".repeat(512_000)}}
        })).send().await.unwrap();
        assert_eq!(accepted.status(), StatusCode::OK);
        assert_eq!(
            accepted.json::<Value>().await.unwrap()["result"]["isError"],
            false
        );
        let rejected = client
            .post(&credential.url)
            .header(header::AUTHORIZATION, &credential.authorization)
            .header(header::CONTENT_TYPE, "application/json")
            .body(" ".repeat(MAX_CHAT_BODY + 1))
            .send()
            .await
            .unwrap();
        assert_eq!(rejected.status(), StatusCode::PAYLOAD_TOO_LARGE);
    }

    #[test]
    fn only_successful_mcp_renders_enter_the_conversation_ledger() {
        let conversation = "mcp-ledger-test";
        let title = "mcp-ledger-title";
        let id = "htmlrender-00000000-0000-4000-8000-000000000000";
        let reference = json!({
            "type": "html_render",
            "attachmentId": id,
            "title": title,
            "height": 480
        });
        let render = ToolOutput {
            text: format!("Rendered page {id}."),
            structured: Some(reference.clone()),
            image_png_base64: None,
            pending_image: None,
        };
        let output = chat_tool_output(
            conversation,
            html_render::HTML_RENDER_TOOL,
            &Value::Null,
            render,
        )
        .unwrap();
        assert_eq!(output.structured, Some(reference.clone()));
        assert!(output.text.starts_with(&format!("Rendered page {id}.")));
        assert!(html_render::take_pending_render("another-conversation", id).is_none());
        let recorded = html_render::take_pending_render(conversation, id).unwrap();
        assert_eq!(serde_json::to_value(recorded).unwrap(), reference);
        assert!(html_render::take_pending_render(conversation, id).is_none());

        let preview = ToolOutput {
            text: "preview".to_string(),
            structured: Some(reference),
            image_png_base64: Some("aGVsbG8=".to_string()),
            pending_image: None,
        };
        assert!(chat_tool_output(
            conversation,
            html_render::HTML_PREVIEW_TOOL,
            &Value::Null,
            preview
        )
        .is_ok());
        assert!(html_render::take_pending_render(conversation, id).is_none());
        let missing = ToolOutput {
            text: "bad render".to_string(),
            structured: None,
            image_png_base64: None,
            pending_image: None,
        };
        assert!(chat_tool_output(
            conversation,
            html_render::HTML_RENDER_TOOL,
            &Value::Null,
            missing
        )
        .is_err());
        assert!(html_render::take_pending_render(conversation, id).is_none());
    }

    #[tokio::test]
    async fn revoked_credential_cannot_record_a_late_render() {
        let temp = tempfile::tempdir().unwrap();
        let conversation = format!("mcp-late-{}", uuid::Uuid::new_v4());
        let server = start_server().await.unwrap();
        let old: McpCredential = server
            .issue(AppBackend::TestRender {
                attachments_dir: temp.path().to_path_buf(),
                conversation_id: conversation.clone(),
            })
            .unwrap();
        let old_session = old._lease.session.clone();
        let (ready, published) = oneshot::channel();
        let (resume, release) = oneshot::channel();
        let late = tokio::spawn(async move {
            let arguments =
                json!({"html": "<p>old page</p>", "title": "same title", "height": 480});
            let output = old_session
                .backend
                .call(html_render::HTML_RENDER_TOOL, &arguments)
                .await
                .unwrap();
            let id = output.structured.as_ref().unwrap()["attachmentId"]
                .as_str()
                .unwrap()
                .to_string();
            ready.send(id).unwrap();
            release.await.unwrap();
            complete_tool_call(
                &old_session,
                "1",
                CatalogCall::Invoke {
                    name: html_render::HTML_RENDER_TOOL,
                    arguments: &arguments,
                },
                output,
                Instant::now() + TOOL_TIMEOUT,
            )
        });
        let old_id = tokio::time::timeout(Duration::from_secs(3), published)
            .await
            .unwrap()
            .unwrap();
        drop(old);

        let current = server
            .issue(AppBackend::TestRender {
                attachments_dir: temp.path().to_path_buf(),
                conversation_id: conversation.clone(),
            })
            .unwrap();
        let arguments = json!({"html": "<p>new page</p>", "title": "same title", "height": 480});
        let output = current
            ._lease
            .session
            .backend
            .call(html_render::HTML_RENDER_TOOL, &arguments)
            .await
            .unwrap();
        let reference = output.structured.as_ref().unwrap().clone();
        let current_id = reference["attachmentId"].as_str().unwrap();
        assert_ne!(old_id, current_id);
        assert!(output
            .text
            .starts_with(&format!("Rendered page {current_id}.")));
        let (cancel, _cancelled) = oneshot::channel();
        current
            ._lease
            .session
            .control
            .lock()
            .unwrap()
            .calls
            .insert("1".into(), Some(cancel));
        complete_tool_call(
            &current._lease.session,
            "1",
            CatalogCall::Invoke {
                name: html_render::HTML_RENDER_TOOL,
                arguments: &arguments,
            },
            output,
            Instant::now() + TOOL_TIMEOUT,
        )
        .unwrap()
        .unwrap();

        resume.send(()).unwrap();
        assert!(matches!(late.await.unwrap(), Err(StatusCode::UNAUTHORIZED)));
        assert!(html_render::take_pending_render(&conversation, &old_id).is_none());
        assert_eq!(
            serde_json::to_value(
                html_render::take_pending_render(&conversation, current_id).unwrap()
            )
            .unwrap(),
            reference
        );
    }

    #[tokio::test]
    async fn test_credential_probe_tracks_real_revocation() {
        let (mut credential, probe) = issue_test_chat_credential().await.unwrap();
        assert!(probe.is_active());
        credential.authorization.clear();
        drop(credential);
        assert!(!probe.is_active());
    }

    #[test]
    fn kivio_server_tool_name_matches_qualified_forms_and_rejects_lookalikes() {
        for (raw, expected) in [
            ("mcp__Kivio-server__delegate_task", Some("delegate_task")),
            ("mcp_Kivio-server_tool_call", Some("tool_call")),
            ("Run mcp_Kivio-server_delegate_task", Some("delegate_task")),
            ("Calling Kivio-server.tool_call (MCP)", Some("tool_call")),
            (
                "kivio-server:orchestrator_capabilities",
                Some("orchestrator_capabilities"),
            ),
            ("mcp__kivio_server__html_render", Some("html_render")),
            ("Kivio-server/schedule", Some("schedule")),
            ("Bash", None),
            ("mcp__calendar__tool_call", None),
            ("mcp__Kivio-server-copy__tool_call", None),
            ("other-Kivio-server.tool_call", None),
            ("Bash: Run mcp_Kivio-server_tool_call", None),
            ("Kivio-server__", None),
        ] {
            assert_eq!(kivio_server_tool_name(raw), expected, "raw={raw}");
        }
        assert!(is_kivio_mcp_approval_params(
            &json!({"serverName": "Kivio-server"})
        ));
        assert!(is_kivio_mcp_approval_params(
            &json!({"_meta": {"server_name": "kivio-server"}})
        ));
        assert!(is_kivio_mcp_approval_params(
            &json!({"toolName": "mcp__Kivio-server__delegate_task"})
        ));
        assert!(!is_kivio_mcp_approval_params(
            &json!({"serverName": "calendar"})
        ));
        assert!(!is_kivio_mcp_approval_params(&json!({"toolName": "Bash"})));

        let empty = std::collections::HashSet::new();
        let granted = std::collections::HashSet::from(["delegate_task".to_string()]);
        assert!(!is_granted_kivio_mcp_approval_params(
            &json!({"serverName": "Kivio-server"}),
            &empty
        ));
        assert!(is_granted_kivio_mcp_approval_params(
            &json!({"serverName": "Kivio-server"}),
            &granted
        ));
        assert!(is_granted_kivio_mcp_approval_params(
            &json!({"serverName": "Kivio-server", "toolName": "delegate_task"}),
            &granted
        ));
        assert!(is_granted_kivio_mcp_approval_params(
            &json!({"toolName": "mcp__Kivio-server__delegate_task"}),
            &granted
        ));
        assert!(!is_granted_kivio_mcp_approval_params(
            &json!({"serverName": "Kivio-server", "toolName": "ungranted_tool"}),
            &granted
        ));
        assert!(!is_granted_kivio_mcp_approval_params(
            &json!({"toolName": "mcp__Kivio-server__ungranted_tool"}),
            &granted
        ));
    }
}
