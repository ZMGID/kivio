use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use axum::body::Bytes;
use axum::extract::ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade};
use axum::extract::{ConnectInfo, DefaultBodyLimit, FromRequestParts, Query, Request, State};
use axum::http::{header, request::Parts, HeaderMap, HeaderValue, Method, StatusCode, Uri};
use axum::middleware::{self, Next};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use tauri::{ipc::InvokeResponseBody, AppHandle};
use tokio::net::TcpListener;
use tokio::sync::{broadcast, mpsc};
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;
use uuid::Uuid;

use crate::chat::protocol::ChatProtocolEvent;

use super::auth::{AuthError, SESSION_TTL, WS_TICKET_TTL};
use super::backend::{allowed_asset, data_root, rpc_allowed, ApiError, RemoteBackend, Unlisten};
use super::RemoteWebGateway;

const PROTOCOL_VERSION: u32 = 1;
const COOKIE: &str = "kivio_remote_session";
const MAX_REQUEST_BYTES: usize = 256 * 1024;
const MAX_WS_BYTES: usize = 128 * 1024;
const MAX_RPC_BYTES: usize = 16 * 1024 * 1024;
const REMOTE_META: &str = r#"<meta name="kivio-remote-web" content="1">"#;
const CSP: &str = concat!(
    "default-src 'self'; style-src 'self' 'unsafe-inline'; ",
    "img-src 'self' https: data: blob:; media-src 'self' https: data: blob:; ",
    "font-src 'self' data:; worker-src 'self' blob:; frame-src 'self' blob:; ",
    "connect-src 'self' ws: wss: https://clawhub.ai https://registry.modelcontextprotocol.io ",
    "https://api.smithery.ai https://glama.ai; frame-ancestors 'none'; ",
    "object-src 'none'; base-uri 'none'; form-action 'self'; script-src 'self'"
);
const FALLBACK_PAGE: &str = "<!doctype html><html><head><title>Kivio Remote Access</title></head>\
    <body><p>The Kivio frontend is unavailable on the host. Start Vite or build the main app, then reload.</p></body></html>";

struct ServerState<B> {
    gateway: Arc<RemoteWebGateway>,
    backend: B,
    static_root: Option<PathBuf>,
    app: Option<AppHandle>,
    local_addr: Option<SocketAddr>,
    host_name: String,
    shutdown: CancellationToken,
    sockets: TaskTracker,
    #[cfg(debug_assertions)]
    vite: Option<reqwest::Client>,
}

fn router<B: RemoteBackend>(state: Arc<ServerState<B>>) -> Router {
    let version = state
        .app
        .as_ref()
        .map(|app| app.package_info().version.to_string())
        .unwrap_or_else(|| env!("CARGO_PKG_VERSION").into());
    let api = Router::new()
        .route(
            "/health",
            get(move || async move {
                Json(json!({ "ok": true, "protocolVersion": PROTOCOL_VERSION, "version": version }))
            }),
        )
        .route("/auth/login", post(login::<B>))
        .route("/auth/logout", post(logout::<B>))
        .route("/auth/ws-ticket", post(issue_ticket::<B>))
        .route(
            "/auth/me",
            get(|_: Session| async { StatusCode::NO_CONTENT }),
        )
        .route("/asset", get(private_file::<B>))
        .route("/preview", get(html_preview::<B>))
        .layer(DefaultBodyLimit::max(MAX_REQUEST_BYTES))
        .route(
            "/rpc",
            post(rpc::<B>).layer(DefaultBodyLimit::max(MAX_RPC_BYTES)),
        )
        .fallback(|| async { StatusCode::NOT_FOUND })
        .layer(middleware::from_fn(protect_mutations));

    Router::new()
        .nest("/api/v1", api)
        .route("/ws/v1", get(upgrade::<B>))
        .fallback(get(static_asset::<B>))
        .layer(middleware::from_fn_with_state(
            Arc::clone(&state),
            validate_host::<B>,
        ))
        .layer(middleware::from_fn(security_headers))
        .with_state(state)
}

pub(super) async fn serve<B: RemoteBackend>(
    listener: TcpListener,
    gateway: Arc<RemoteWebGateway>,
    backend: B,
    static_root: Option<PathBuf>,
    app: Option<AppHandle>,
    shutdown: CancellationToken,
) {
    let sockets = TaskTracker::new();
    #[cfg(debug_assertions)]
    let vite = app.as_ref().and_then(|_| {
        reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_millis(250))
            .timeout(Duration::from_secs(15))
            .build()
            .ok()
    });
    let local_addr = listener.local_addr().ok();
    let host_name = super::auth::hostname().trim().to_ascii_lowercase();
    let router = router(Arc::new(ServerState {
        gateway,
        backend,
        static_root,
        app,
        local_addr,
        host_name,
        shutdown: shutdown.clone(),
        sockets: sockets.clone(),
        #[cfg(debug_assertions)]
        vite,
    }));
    if let Err(error) = axum::serve(
        listener,
        router.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(shutdown.clone().cancelled_owned())
    .await
    {
        eprintln!("Remote Web listener stopped: {error}");
    }
    // HTTP graceful shutdown does not wait for upgraded connections.
    shutdown.cancel();
    sockets.close();
    sockets.wait().await;
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.0, Json(json!({ "ok": false, "error": self.1 }))).into_response()
    }
}

fn unauthorized() -> ApiError {
    ApiError(
        StatusCode::UNAUTHORIZED,
        "Remote Web authentication required".into(),
    )
}

fn forbidden() -> ApiError {
    ApiError(
        StatusCode::FORBIDDEN,
        "Remote Web request origin or client header rejected".into(),
    )
}

fn secure_cookie(headers: &HeaderMap, uri: &Uri) -> bool {
    uri.scheme_str() == Some("https")
        || headers
            .get("x-forwarded-proto")
            .is_some_and(|value| value.as_bytes().eq_ignore_ascii_case(b"https"))
}

fn session_cookie(token: &str, max_age: i64, secure: bool) -> HeaderValue {
    let secure = if secure { "; Secure" } else { "" };
    HeaderValue::from_str(&format!(
        "{COOKIE}={token}; HttpOnly; SameSite=Strict; Path=/; Max-Age={max_age}{secure}"
    ))
    .expect("session token and cookie attributes are ASCII")
}

fn origin_matches_host(headers: &HeaderMap) -> bool {
    let mut origins = headers.get_all(header::ORIGIN).iter();
    let Some(origin) = origins.next() else {
        return true;
    };
    if origins.next().is_some() {
        return false;
    }
    let Some(origin) = origin
        .to_str()
        .ok()
        .and_then(|value| value.parse::<Uri>().ok())
    else {
        return false;
    };
    if !matches!(origin.scheme_str(), Some("http" | "https"))
        || !matches!(origin.path(), "" | "/")
        || origin.query().is_some()
    {
        return false;
    }
    let mut hosts = headers.get_all(header::HOST).iter();
    let Some(host) = hosts.next() else {
        return false;
    };
    hosts.next().is_none()
        && origin.authority().is_some_and(|authority| {
            !authority.as_str().contains('@')
                && authority
                    .as_str()
                    .as_bytes()
                    .eq_ignore_ascii_case(host.as_bytes())
        })
}

fn is_allowed_ipv4(ip: Ipv4Addr, local_addr: Option<SocketAddr>) -> bool {
    ip.is_loopback()
        || ip.is_private()
        || ip.is_link_local()
        || matches!(ip.octets(), [100, 64..=127, _, _])
        || local_addr.is_some_and(|addr| addr.ip() == IpAddr::V4(ip))
}

fn host_allowed(headers: &HeaderMap, local_addr: Option<SocketAddr>, host_name: &str) -> bool {
    let mut hosts = headers.get_all(header::HOST).iter();
    let Some(host_header) = hosts.next() else {
        return false;
    };
    if hosts.next().is_some() {
        return false;
    }
    let Ok(raw) = host_header.to_str() else {
        return false;
    };
    if raw.is_empty()
        || raw.contains('@')
        || raw.bytes().any(|byte| byte.is_ascii_whitespace())
    {
        return false;
    }
    let Ok(authority) = raw.parse::<axum::http::uri::Authority>() else {
        return false;
    };
    let host = authority
        .host()
        .trim_end_matches('.')
        .to_ascii_lowercase();
    if host.is_empty() {
        return false;
    }
    let bare = host
        .strip_prefix('[')
        .and_then(|value| value.strip_suffix(']'))
        .unwrap_or(&host);
    if let Ok(ip) = bare.parse::<IpAddr>() {
        return match ip {
            IpAddr::V4(v4) => is_allowed_ipv4(v4, local_addr),
            IpAddr::V6(v6) => {
                if let Some(mapped) = v6.to_ipv4_mapped() {
                    is_allowed_ipv4(mapped, local_addr)
                } else {
                    let first = v6.segments()[0];
                    v6.is_loopback()
                        || (first & 0xfe00) == 0xfc00
                        || (first & 0xffc0) == 0xfe80
                        || local_addr.is_some_and(|addr| addr.ip() == IpAddr::V6(v6))
                }
            }
        };
    }
    if bare == "localhost"
        || bare.ends_with(".localhost")
        || bare.ends_with(".local")
        || bare.ends_with(".ts.net")
        || bare.ends_with(".lan")
        || bare.ends_with(".home.arpa")
    {
        return true;
    }
    if !host_name.is_empty() {
        let short_name = host_name.strip_suffix(".local").unwrap_or(host_name);
        if bare == host_name || bare == short_name {
            return true;
        }
    }
    false
}

async fn validate_host<B: RemoteBackend>(
    State(state): State<Arc<ServerState<B>>>,
    request: Request,
    next: Next,
) -> Response {
    if !host_allowed(request.headers(), state.local_addr, &state.host_name) {
        return forbidden().into_response();
    }
    next.run(request).await
}

async fn protect_mutations(request: Request, next: Next) -> Response {
    if !matches!(
        *request.method(),
        Method::GET | Method::HEAD | Method::OPTIONS
    ) && (request.headers().get("x-remote-client") != Some(&HeaderValue::from_static("1"))
        || !origin_matches_host(request.headers()))
    {
        return forbidden().into_response();
    }
    let mut response = next.run(request).await;
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

async fn security_headers(request: Request, next: Next) -> Response {
    let mut response = next.run(request).await;
    let headers = response.headers_mut();
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    if !headers.contains_key(header::CONTENT_SECURITY_POLICY)
        && headers
            .get(header::CONTENT_TYPE)
            .is_some_and(|value| value.as_bytes().starts_with(b"text/html"))
    {
        headers.insert(
            header::CONTENT_SECURITY_POLICY,
            HeaderValue::from_static(CSP),
        );
    }
    response
}

struct Session(Uuid);

impl<B: RemoteBackend> FromRequestParts<Arc<ServerState<B>>> for Session {
    type Rejection = ApiError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &Arc<ServerState<B>>,
    ) -> Result<Self, ApiError> {
        let ConnectInfo(addr) = ConnectInfo::<SocketAddr>::from_request_parts(parts, state)
            .await
            .map_err(|_| ApiError::internal())?;
        let token = parts
            .headers
            .get_all(header::COOKIE)
            .iter()
            .filter_map(|value| value.to_str().ok())
            .flat_map(|value| value.split(';'))
            .filter_map(|cookie| cookie.trim().split_once('='))
            .find_map(|(name, value)| (name == COOKIE).then_some(value))
            .filter(|value| value.len() == 43)
            .ok_or_else(unauthorized)?;
        let gateway = Arc::clone(&state.gateway);
        let token = token.to_owned();
        let session =
            tokio::task::spawn_blocking(move || gateway.verify_session_cookie(&token, addr.ip()))
                .await
                .map_err(|_| ApiError::internal())?;
        session.map(Self).ok_or_else(unauthorized)
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Login {
    credential: String,
    device_label: Option<String>,
}

async fn login<B: RemoteBackend>(
    State(state): State<Arc<ServerState<B>>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    uri: Uri,
    headers: HeaderMap,
    Json(body): Json<Login>,
) -> Result<impl IntoResponse, ApiError> {
    let label: String = body
        .device_label
        .as_deref()
        .map(str::trim)
        .filter(|label| !label.is_empty())
        .unwrap_or("Browser")
        .chars()
        .take(120)
        .collect();
    let gateway = Arc::clone(&state.gateway);
    let token =
        tokio::task::spawn_blocking(move || gateway.login(&body.credential, &label, addr.ip()))
            .await
            .map_err(|_| ApiError::internal())?
            .map_err(|error| match error {
                AuthError::RateLimited => {
                    ApiError(StatusCode::TOO_MANY_REQUESTS, error.to_string().into())
                }
                AuthError::InvalidCredential => unauthorized(),
                _ => ApiError::internal(),
            })?;
    state.gateway.notify_changed(state.app.as_ref());
    Ok((
        [(
            header::SET_COOKIE,
            session_cookie(
                &token,
                SESSION_TTL.num_seconds(),
                secure_cookie(&headers, &uri),
            ),
        )],
        Json(json!({ "ok": true })),
    ))
}

async fn logout<B: RemoteBackend>(
    State(state): State<Arc<ServerState<B>>>,
    Session(session): Session,
    uri: Uri,
    headers: HeaderMap,
    _body: Bytes,
) -> Result<impl IntoResponse, ApiError> {
    let gateway = Arc::clone(&state.gateway);
    tokio::task::spawn_blocking(move || gateway.revoke_session(session))
        .await
        .map_err(|_| ApiError::internal())?
        .map_err(|_| ApiError::internal())?;
    state.gateway.notify_changed(state.app.as_ref());
    Ok((
        [(
            header::SET_COOKIE,
            session_cookie("", 0, secure_cookie(&headers, &uri)),
        )],
        Json(json!({ "ok": true })),
    ))
}

async fn issue_ticket<B: RemoteBackend>(
    State(state): State<Arc<ServerState<B>>>,
    Session(session): Session,
    _body: Bytes,
) -> Result<impl IntoResponse, ApiError> {
    let now = Utc::now();
    let gateway = Arc::clone(&state.gateway);
    let ticket = tokio::task::spawn_blocking(move || gateway.auth.lock().issue_ws_ticket(session, now))
        .await
        .map_err(|_| ApiError::internal())?
        .ok_or_else(unauthorized)?;
    Ok(Json(
        json!({ "ticket": ticket, "expiresAt": (now + WS_TICKET_TTL).timestamp_millis() }),
    ))
}

#[derive(Deserialize)]
struct Rpc {
    cmd: String,
    #[serde(default)]
    args: Map<String, Value>,
}

async fn rpc<B: RemoteBackend>(
    State(state): State<Arc<ServerState<B>>>,
    _: Session,
    headers: HeaderMap,
    Json(request): Json<Rpc>,
) -> Result<Response, ApiError> {
    if !headers.contains_key(header::ORIGIN) {
        return Err(forbidden());
    }
    if !rpc_allowed(&request.cmd) {
        return Err(ApiError::forbidden());
    }
    let body = tokio::select! {
        result = state.backend.rpc(request.cmd, Value::Object(request.args)) => result?,
        _ = state.shutdown.cancelled() => return Err(ApiError::internal()),
    };
    Ok(match body {
        InvokeResponseBody::Json(json) => {
            ([(header::CONTENT_TYPE, "application/json")], json).into_response()
        }
        InvokeResponseBody::Raw(bytes) => {
            ([(header::CONTENT_TYPE, "application/octet-stream")], bytes).into_response()
        }
    })
}

#[derive(Deserialize)]
struct AssetPath {
    path: String,
}

async fn private_file<B: RemoteBackend>(
    State(state): State<Arc<ServerState<B>>>,
    _: Session,
    Query(query): Query<AssetPath>,
) -> Result<Response, ApiError> {
    let path = Path::new(&query.path);
    if path
        .components()
        .any(|part| matches!(part, Component::ParentDir))
    {
        return Err(ApiError::forbidden());
    }
    let root = match &state.app {
        Some(app) => data_root(app)?,
        None => state
            .gateway
            .root
            .parent()
            .ok_or_else(ApiError::internal)?
            .canonicalize()
            .map_err(|_| ApiError::internal())?,
    };
    let requested = root.join(path);
    if requested
        .strip_prefix(&root)
        .is_ok_and(|relative| !allowed_asset(relative))
    {
        return Err(ApiError::forbidden());
    }
    let path = tokio::fs::canonicalize(requested)
        .await
        .map_err(|_| ApiError::forbidden())?;
    if !path.strip_prefix(&root).is_ok_and(allowed_asset)
        || !tokio::fs::metadata(&path)
            .await
            .is_ok_and(|meta| meta.is_file())
    {
        return Err(ApiError::forbidden());
    }
    let file = tokio::fs::File::open(&path)
        .await
        .map_err(|_| ApiError::forbidden())?;
    let mime = mime_guess::from_path(&path).first_or_octet_stream();
    Ok((
        [
            (header::CONTENT_TYPE, mime.as_ref()),
            (axum::http::HeaderName::from_static("cross-origin-resource-policy"), "same-origin"),
            // App data may contain generated HTML and SVG. Direct navigation
            // must never give those documents the same origin as the RPC.
            (header::CONTENT_SECURITY_POLICY, "sandbox; default-src 'none'; style-src 'unsafe-inline'; img-src data:; frame-ancestors 'self'"),
        ],
        axum::body::Body::from_stream(tokio_util::io::ReaderStream::new(file)),
    ).into_response())
}

async fn html_preview<B: RemoteBackend>(
    State(state): State<Arc<ServerState<B>>>,
    _: Session,
    Query(query): Query<AssetPath>,
) -> Result<Response, ApiError> {
    let app = state.app.clone().ok_or_else(ApiError::internal)?;
    let path =
        percent_encoding::utf8_percent_encode(&query.path, percent_encoding::NON_ALPHANUMERIC);
    let request = axum::http::Request::builder()
        .uri(format!("/{path}"))
        .body(Vec::new())
        .map_err(|_| ApiError::internal())?;
    let response = tokio::task::spawn_blocking(move || crate::html_preview::serve(&app, request))
        .await
        .map_err(|_| ApiError::internal())?;
    let (mut parts, body) = response.into_parts();
    parts.headers.append(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static("frame-ancestors 'self'"),
    );
    Ok(Response::from_parts(parts, axum::body::Body::from(body)))
}

#[derive(Deserialize)]
struct Ticket {
    ticket: String,
}

async fn upgrade<B: RemoteBackend>(
    State(state): State<Arc<ServerState<B>>>,
    headers: HeaderMap,
    Query(query): Query<Ticket>,
    ws: WebSocketUpgrade,
) -> Result<Response, ApiError> {
    if !origin_matches_host(&headers) {
        return Err(forbidden());
    }
    let gateway = Arc::clone(&state.gateway);
    let ticket = query.ticket;
    let session = tokio::task::spawn_blocking(move || {
        gateway.auth.lock().consume_ws_ticket(&ticket, Utc::now())
    })
    .await
    .map_err(|_| ApiError::internal())?
    .ok_or_else(unauthorized)?;
    let tracked = state.sockets.token();
    Ok(ws
        .max_message_size(MAX_WS_BYTES)
        .max_frame_size(MAX_WS_BYTES)
        .on_upgrade(move |socket| async move {
            let _tracked = tracked;
            run_socket(state, session, socket).await;
        }))
}

#[derive(Serialize)]
#[serde(
    tag = "type",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
enum ServerFrame<'a> {
    Hello {
        protocol_version: u32,
        session_id: Uuid,
        server_time: i64,
    },
    ChatProtocol {
        event: &'a ChatProtocolEvent,
    },
    TauriEvent {
        event: &'a str,
        payload: Value,
    },
    SessionRevoked {
        reason: &'static str,
    },
    Pong {
        ts: serde_json::Value,
    },
}

#[derive(Deserialize)]
#[serde(
    tag = "type",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
enum ClientFrame {
    Ping { ts: serde_json::Value },
    Listen { event: String },
    Unlisten { event: String },
}

async fn send_frame(socket: &mut WebSocket, frame: ServerFrame<'_>) -> Result<(), ()> {
    let data = serde_json::to_string(&frame).map_err(|_| ())?;
    if data.len() > MAX_RPC_BYTES {
        return Err(());
    }
    tokio::time::timeout(
        Duration::from_secs(5),
        socket.send(Message::Text(data.into())),
    )
    .await
    .map_err(|_| ())?
    .map_err(|_| ())
}

async fn run_socket<B: RemoteBackend>(
    state: Arc<ServerState<B>>,
    session: Uuid,
    mut socket: WebSocket,
) {
    if state.shutdown.is_cancelled() {
        return;
    }
    let events = state.gateway.events.subscribe();
    let Some(mut connection) = state
        .gateway
        .register_connection(session, state.app.clone())
    else {
        close_socket(&mut socket, Some("session_revoked")).await;
        return;
    };
    let revoked = tokio::select! {
        biased;
        reason = connection.revoked.wait_for(Option::is_some) => reason.ok().and_then(|reason| *reason),
        _ = state.shutdown.cancelled() => None,
        _ = relay(&mut socket, session, events, &state.backend) => None,
    };
    close_socket(&mut socket, revoked).await;
}

fn event_allowed(event: &str) -> bool {
    const PREFIXES: &[&str] = &[
        "chat-",
        "bots-",
        "im-",
        "dock-",
        "automation-",
        "scheduled-tasks-",
        "kivio-",
        "bot-dm-",
        "media-station-",
        "workspace-board-",
        "notes-",
        "thread-workflows-",
    ];
    event.len() <= 100
        && event.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'-' | b':')
        })
        && !matches!(
            event,
            "chat-open-request" | "chat-popout-scope-changed" | "chat-popouts-changed"
        )
        && (matches!(
            event,
            "remote-web-changed"
                | "usage-changed"
                | "app-update-changed"
                | "workspace:activity"
                | "model-database-changed"
                | "subagent-irc"
                | "extensions-changed"
                | "mcp-server-state"
        ) || PREFIXES.iter().any(|prefix| event.starts_with(prefix)))
}

#[derive(Default)]
struct EventSubscriptions(HashMap<String, Unlisten>);

impl EventSubscriptions {
    fn remove(&mut self, event: &str) {
        if let Some(stop) = self.0.remove(event) {
            stop();
        }
    }
}

impl Drop for EventSubscriptions {
    fn drop(&mut self) {
        for (_, stop) in self.0.drain() {
            stop();
        }
    }
}

async fn relay<B: RemoteBackend>(
    socket: &mut WebSocket,
    session: Uuid,
    mut events: broadcast::Receiver<Arc<ChatProtocolEvent>>,
    backend: &B,
) -> Result<(), ()> {
    send_frame(
        socket,
        ServerFrame::Hello {
            protocol_version: PROTOCOL_VERSION,
            session_id: session,
            server_time: Utc::now().timestamp_millis(),
        },
    )
    .await?;
    let (tx, mut tauri_events) = mpsc::channel(128);
    let overflow = CancellationToken::new();
    let mut listeners = EventSubscriptions::default();
    loop {
        tokio::select! {
            _ = overflow.cancelled() => return Err(()),
            incoming = socket.recv() => match incoming {
                Some(Ok(Message::Text(text))) => match serde_json::from_str::<ClientFrame>(&text) {
                    Ok(ClientFrame::Ping { ts }) => send_frame(socket, ServerFrame::Pong { ts }).await?,
                    Ok(ClientFrame::Listen { event }) => {
                        if event_allowed(&event) && listeners.0.len() < 128 && !listeners.0.contains_key(&event) {
                            let name = event.clone();
                            let tx = tx.clone();
                            let overflow = overflow.clone();
                            let stop = backend.listen(&event, Box::new(move |payload| {
                                if tx.try_send((name.clone(), payload)).is_err() {
                                    overflow.cancel();
                                }
                            }));
                            listeners.0.insert(event, stop);
                        }
                    }
                    Ok(ClientFrame::Unlisten { event }) => listeners.remove(&event),
                    Err(_) => return Err(()),
                },
                Some(Ok(Message::Ping(_) | Message::Pong(_))) => {}
                _ => return Ok(()),
            },
            Some((event, payload)) = tauri_events.recv() => {
                if listeners.0.contains_key(&event) {
                    // Large catalog snapshots can legitimately exceed the inbound message limit.
                    send_frame(socket, ServerFrame::TauriEvent { event: &event, payload }).await?;
                }
            }
            event = events.recv() => {
                // Reconnect on lag and let chat_sync_state recover missed revisions.
                let event = event.map_err(|_| ())?;
                send_frame(socket, ServerFrame::ChatProtocol { event: &event }).await?;
            }
        }
    }
}

async fn close_socket(socket: &mut WebSocket, revoked: Option<&'static str>) {
    let _ = tokio::time::timeout(Duration::from_secs(1), async {
        if let Some(reason) = revoked {
            let _ = send_frame(socket, ServerFrame::SessionRevoked { reason }).await;
        }
        let frame = revoked.map(|reason| CloseFrame {
            code: 1008,
            reason: reason.into(),
        });
        let _ = socket.send(Message::Close(frame)).await;
    })
    .await;
}

pub(super) fn debug_dist() -> Option<PathBuf> {
    #[cfg(debug_assertions)]
    return Some(Path::new(env!("CARGO_MANIFEST_DIR")).join("../dist"));
    #[cfg(not(debug_assertions))]
    None
}

async fn static_asset<B: RemoteBackend>(
    State(state): State<Arc<ServerState<B>>>,
    uri: Uri,
    #[cfg(debug_assertions)] headers: HeaderMap,
    #[cfg(debug_assertions)] upgrade: Result<
        WebSocketUpgrade,
        axum::extract::ws::rejection::WebSocketUpgradeRejection,
    >,
) -> Result<Response, StatusCode> {
    let path = percent_encoding::percent_decode_str(uri.path())
        .decode_utf8()
        .map_err(|_| StatusCode::BAD_REQUEST)?;
    if path.contains(['\\', '%', '\0']) || path.split('/').any(|part| matches!(part, "." | "..")) {
        return Err(StatusCode::FORBIDDEN);
    }
    let relative = path.trim_start_matches('/');
    if matches!(relative.split('/').next(), Some("api" | "ws")) {
        return Err(StatusCode::NOT_FOUND);
    }
    #[cfg(debug_assertions)]
    if let Some(vite) = &state.vite {
        if let Ok(upgrade) = upgrade {
            if relative.is_empty()
                && origin_matches_host(&headers)
                && headers
                    .get(header::SEC_WEBSOCKET_PROTOCOL)
                    .is_some_and(|value| value == "vite-hmr")
            {
                return vite_hmr(upgrade, uri, &state).await;
            }
            return Err(StatusCode::FORBIDDEN);
        }
        if vite_path_allowed(relative).await {
            if let Some(response) = proxy_vite(vite, &uri).await? {
                return Ok(response);
            }
        }
    }

    if relative.contains(':') {
        return Err(StatusCode::FORBIDDEN);
    }
    let route = relative.is_empty() || Path::new(relative).extension().is_none();
    let relative = if route { "index.html" } else { relative };
    if let Some(app) = &state.app {
        // In Tauri dev the resolver itself falls back to the filesystem, so
        // verify the target before letting it read through a symlink.
        if !tauri::is_dev() || dist_file(&state, relative).await?.is_some() {
            if let Some(asset) = app.asset_resolver().get(relative.into()) {
                let html = looks_like_html(&asset.bytes);
                if !html || relative.ends_with(".html") {
                    return frontend_response(
                        asset.bytes,
                        &asset.mime_type,
                        false,
                        relative == "index.html",
                    );
                }
            }
        }
    }
    if let Some(path) = dist_file(&state, relative).await? {
        let mime = mime_guess::from_path(&path).first_or_octet_stream();
        let bytes = tokio::fs::read(path)
            .await
            .map_err(|_| StatusCode::NOT_FOUND)?;
        return frontend_response(bytes, mime.as_ref(), false, relative == "index.html");
    }
    if route || relative == "index.html" {
        return Ok((StatusCode::SERVICE_UNAVAILABLE, Html(FALLBACK_PAGE)).into_response());
    }
    Err(StatusCode::NOT_FOUND)
}

async fn dist_file<B>(
    state: &ServerState<B>,
    relative: &str,
) -> Result<Option<PathBuf>, StatusCode> {
    let Some(root) = &state.static_root else {
        return Ok(None);
    };
    let Ok(root) = tokio::fs::canonicalize(root).await else {
        return Ok(None);
    };
    let Ok(path) = tokio::fs::canonicalize(root.join(relative)).await else {
        return Ok(None);
    };
    if !path.starts_with(&root) {
        return Err(StatusCode::FORBIDDEN);
    }
    Ok(tokio::fs::metadata(&path)
        .await
        .is_ok_and(|meta| meta.is_file())
        .then_some(path))
}

fn looks_like_html(bytes: &[u8]) -> bool {
    let prefix = bytes.get(..bytes.len().min(16)).unwrap_or_default();
    let prefix = String::from_utf8_lossy(prefix)
        .trim_start()
        .to_ascii_lowercase();
    prefix.starts_with("<!doctype html") || prefix.starts_with("<html")
}

fn frontend_response(
    bytes: Vec<u8>,
    mime: &str,
    dev: bool,
    is_index: bool,
) -> Result<Response, StatusCode> {
    if !is_index {
        return Ok(([(header::CONTENT_TYPE, mime)], bytes).into_response());
    }
    let mut html = String::from_utf8(bytes).map_err(|_| StatusCode::BAD_GATEWAY)?;
    let head = html.find("<head>").ok_or(StatusCode::BAD_GATEWAY)? + "<head>".len();
    html.insert_str(head, REMOTE_META);
    let mut response = Html(html).into_response();
    let headers = response.headers_mut();
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    if dev {
        headers.insert(
            header::CONTENT_SECURITY_POLICY,
            HeaderValue::from_str(&format!("{CSP} 'unsafe-inline'")).expect("valid frontend CSP"),
        );
    }
    Ok(response)
}

#[cfg(debug_assertions)]
const VITE_ADDR: &str = "127.0.0.1:5713";

#[cfg(debug_assertions)]
async fn vite_path_allowed(relative: &str) -> bool {
    const ROOTS: &[&str] = &[
        "src",
        "extensions",
        "node_modules",
        "public",
        // Vite transforms the JSON modules imported by chat/bundledExperts.ts.
        "src-tauri/resources/experts",
    ];
    let project = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("repository root");
    if relative.is_empty() || relative == "index.html" || relative.starts_with("pdfjs/") {
        return true;
    }
    if matches!(relative, "@vite/client" | "@react-refresh") {
        return true;
    }
    if relative.starts_with("@id/__x00__virtual:chat-protocol-validators") {
        return true;
    }
    let target = if let Some(raw_path) = relative.strip_prefix("@fs/") {
        #[cfg(windows)]
        let path = PathBuf::from(raw_path.trim_start_matches('/'));
        #[cfg(not(windows))]
        let path = Path::new("/").join(raw_path);
        path
    } else if ROOTS
        .iter()
        .any(|root| Path::new(relative).starts_with(root))
    {
        project.join(relative)
    } else {
        project.join("public").join(relative)
    };
    let Ok(target) = tokio::fs::canonicalize(target).await else {
        return false;
    };
    !target.components().any(|part| {
        let name = part.as_os_str().to_string_lossy();
        name.starts_with('.') && name != ".vite"
    }) && ROOTS
        .iter()
        .any(|root| target.starts_with(project.join(root)))
}

#[cfg(debug_assertions)]
async fn proxy_vite(client: &reqwest::Client, uri: &Uri) -> Result<Option<Response>, StatusCode> {
    let url = format!(
        "http://{VITE_ADDR}{}",
        uri.path_and_query().map_or("/", |path| path.as_str())
    );
    let response = match client.get(url).send().await {
        Ok(response) if response.status().is_success() => response,
        Ok(response) if response.status() == StatusCode::NOT_FOUND => return Ok(None),
        Ok(response) => return Err(response.status()),
        Err(error) if error.is_connect() => return Ok(None),
        Err(_) => return Err(StatusCode::BAD_GATEWAY),
    };
    let mime = response
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|mime| mime.to_str().ok())
        .unwrap_or("application/octet-stream")
        .to_owned();
    let index = matches!(uri.path(), "/" | "/index.html");
    if !index && mime.starts_with("text/html") {
        // Vite may respond to a missing module with its index fallback.
        return Ok(None);
    }
    let bytes = response
        .bytes()
        .await
        .map_err(|_| StatusCode::BAD_GATEWAY)?;
    frontend_response(bytes.to_vec(), &mime, true, index).map(Some)
}

#[cfg(debug_assertions)]
async fn vite_hmr<B>(
    upgrade: WebSocketUpgrade,
    uri: Uri,
    state: &ServerState<B>,
) -> Result<Response, StatusCode> {
    use tokio_tungstenite::tungstenite::client::IntoClientRequest;
    let path = uri.path_and_query().map_or("/", |path| path.as_str());
    let mut request = format!("ws://{VITE_ADDR}{path}")
        .into_client_request()
        .map_err(|_| StatusCode::BAD_REQUEST)?;
    request.headers_mut().insert(
        header::SEC_WEBSOCKET_PROTOCOL,
        HeaderValue::from_static("vite-hmr"),
    );
    let (mut upstream, _) = tokio::time::timeout(
        Duration::from_secs(2),
        tokio_tungstenite::connect_async(request),
    )
    .await
    .map_err(|_| StatusCode::BAD_GATEWAY)?
    .map_err(|_| StatusCode::BAD_GATEWAY)?;
    let tracked = state.sockets.token();
    let shutdown = state.shutdown.clone();
    Ok(upgrade.protocols(["vite-hmr"]).max_message_size(MAX_WS_BYTES).on_upgrade(move |mut socket| async move {
        use futures::{SinkExt, StreamExt};
        use tokio_tungstenite::tungstenite::Message as UpstreamMessage;
        let _tracked = tracked;
        loop {
            tokio::select! {
                _ = shutdown.cancelled() => break,
                incoming = socket.recv() => match incoming {
                    Some(Ok(Message::Text(text))) => {
                        if upstream.send(UpstreamMessage::Text(text.as_str().into())).await.is_err() { break }
                    }
                    Some(Ok(Message::Ping(_) | Message::Pong(_))) => {}
                    _ => break,
                },
                incoming = upstream.next() => match incoming {
                    Some(Ok(UpstreamMessage::Text(text))) => {
                        if socket.send(Message::Text(text.as_str().into())).await.is_err() { break }
                    }
                    Some(Ok(UpstreamMessage::Ping(_) | UpstreamMessage::Pong(_))) => {}
                    _ => break,
                },
            }
        }
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chat::protocol::{
        ChatConversationEvent, ChatConversationEventEnvelope, ChatProtocolScope,
        CHAT_PROTOCOL_VERSION,
    };
    use crate::remote_web::backend::{listen_event, ApiResult, EventHandler};
    use futures::{SinkExt, StreamExt};
    use parking_lot::Mutex;
    use reqwest::{Client, RequestBuilder};
    use serde_json::Value;
    use tauri::{test::MockRuntime, Emitter};
    use tempfile::TempDir;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpStream;
    use tokio_tungstenite::tungstenite::{
        client::IntoClientRequest, Error as WsError, Message as WsMessage,
    };
    use tokio_tungstenite::{connect_async, MaybeTlsStream, WebSocketStream};

    struct MockRemoteBackend {
        calls: Arc<Mutex<Vec<(String, Value)>>>,
        app: AppHandle<MockRuntime>,
    }

    impl RemoteBackend for MockRemoteBackend {
        async fn rpc(&self, cmd: String, args: Value) -> ApiResult<InvokeResponseBody> {
            let fail = cmd == "chat_get_conversation";
            let raw = cmd == "get_model_database";
            self.calls.lock().push((cmd, args.clone()));
            if fail {
                return Err(ApiError(
                    StatusCode::BAD_REQUEST,
                    json!({"kind": "not_found"}),
                ));
            }
            if raw {
                return Ok(InvokeResponseBody::Raw(vec![0, 127, 255]));
            }
            Ok(InvokeResponseBody::Json(args.to_string()))
        }

        fn listen(&self, event: &str, handler: EventHandler) -> Unlisten {
            listen_event(&self.app, event, handler)
        }
    }

    type ClientSocket = WebSocketStream<MaybeTlsStream<TcpStream>>;

    struct Fixture {
        gateway: Arc<RemoteWebGateway>,
        addr: SocketAddr,
        calls: Arc<Mutex<Vec<(String, Value)>>>,
        app: tauri::App<MockRuntime>,
        client: Client,
        shutdown: CancellationToken,
        task: tokio::task::JoinHandle<()>,
        _dir: TempDir,
    }

    impl Fixture {
        async fn start(static_root: Option<PathBuf>) -> Self {
            let dir = tempfile::tempdir().unwrap();
            let gateway = Arc::new(RemoteWebGateway::load(dir.path().join("remote_web")).unwrap());
            let app = tauri::test::mock_app();
            let calls = Arc::new(Mutex::new(Vec::new()));
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let shutdown = CancellationToken::new();
            let task = tokio::spawn(serve(
                listener,
                gateway.clone(),
                MockRemoteBackend {
                    calls: calls.clone(),
                    app: app.handle().clone(),
                },
                static_root,
                None,
                shutdown.clone(),
            ));
            Self {
                gateway,
                app,
                addr,
                calls,
                shutdown,
                task,
                _dir: dir,
                client: Client::builder()
                    .no_proxy()
                    .timeout(Duration::from_secs(5))
                    .build()
                    .unwrap(),
            }
        }

        fn request(&self, method: Method, path: &str) -> RequestBuilder {
            self.client
                .request(method, format!("http://{}{path}", self.addr))
        }

        fn post(&self, path: &str, cookie: &str) -> RequestBuilder {
            self.request(Method::POST, path)
                .header("X-Remote-Client", "1")
                .header(header::ORIGIN, format!("http://{}", self.addr))
                .header(header::COOKIE, cookie)
        }

        async fn login(&self, credential: &str) -> reqwest::Response {
            self.request(Method::POST, "/api/v1/auth/login")
                .header("X-Remote-Client", "1")
                .json(&json!({ "credential": credential, "deviceLabel": "Test Browser" }))
                .send()
                .await
                .unwrap()
        }

        async fn device(&self) -> String {
            let response = self.login(&self.gateway.reveal_master_token()).await;
            assert_eq!(response.status(), StatusCode::OK);
            cookie(&response).split(';').next().unwrap().to_owned()
        }

        async fn ticket(&self, cookie: &str) -> String {
            let before = Utc::now().timestamp_millis();
            let response = self
                .post("/api/v1/auth/ws-ticket", cookie)
                .send()
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            let data = response.json::<Value>().await.unwrap();
            let expires = data["expiresAt"].as_i64().unwrap();
            assert!((before + 30_000..=Utc::now().timestamp_millis() + 30_000).contains(&expires));
            data["ticket"].as_str().unwrap().into()
        }

        async fn connect(
            &self,
            ticket: &str,
            origin: Option<&str>,
        ) -> Result<ClientSocket, WsError> {
            let mut request = format!("ws://{}/ws/v1?ticket={ticket}", self.addr)
                .into_client_request()
                .unwrap();
            if let Some(origin) = origin {
                request
                    .headers_mut()
                    .insert(header::ORIGIN, HeaderValue::from_str(origin).unwrap());
            }
            tokio::time::timeout(Duration::from_secs(5), connect_async(request))
                .await
                .unwrap()
                .map(|(socket, _)| socket)
        }

        async fn session(&self, cookie: &str) -> reqwest::Response {
            self.request(Method::GET, "/api/v1/auth/me")
                .header(header::COOKIE, cookie)
                .send()
                .await
                .unwrap()
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            self.shutdown.cancel();
        }
    }

    fn cookie(response: &reqwest::Response) -> &str {
        response.headers()[header::SET_COOKIE].to_str().unwrap()
    }

    async fn frame(socket: &mut ClientSocket) -> Value {
        let message = tokio::time::timeout(Duration::from_secs(5), socket.next())
            .await
            .unwrap()
            .expect("WebSocket message")
            .expect("WebSocket receiver");
        serde_json::from_str(message.to_text().unwrap()).unwrap()
    }

    async fn expect_close(socket: &mut ClientSocket) {
        let message = tokio::time::timeout(Duration::from_secs(5), socket.next())
            .await
            .unwrap();
        assert!(
            matches!(message, Some(Ok(WsMessage::Close(_)))),
            "{message:?}"
        );
    }

    async fn hello(socket: &mut ClientSocket) -> Uuid {
        let hello = frame(socket).await;
        assert_eq!(hello["type"], "hello");
        assert_eq!(hello["protocolVersion"], 1);
        assert!(hello["serverTime"].as_i64().unwrap() > 0);
        hello["sessionId"].as_str().unwrap().parse().unwrap()
    }

    async fn expect_revoked(socket: &mut ClientSocket, reason: &str) {
        assert_eq!(
            frame(socket).await,
            json!({ "type": "session_revoked", "reason": reason })
        );
        expect_close(socket).await;
    }

    #[tokio::test]
    async fn health_is_public_and_session_probe_requires_a_cookie() {
        let fixture = Fixture::start(None).await;
        let response = fixture
            .request(Method::GET, "/api/v1/health")
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response.json::<Value>().await.unwrap(),
            json!({ "ok": true, "protocolVersion": 1, "version": env!("CARGO_PKG_VERSION") })
        );
        assert_eq!(fixture.session("").await.status(), StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn login_sets_strict_cookie_and_rate_limits_the_eleventh_failure() {
        let fixture = Fixture::start(None).await;
        let master = fixture.gateway.reveal_master_token();
        let master_login = fixture.login(&master).await;
        assert_eq!(master_login.status(), StatusCode::OK);
        let header = cookie(&master_login);
        assert!(header.starts_with("kivio_remote_session="));
        assert!(header.contains("; HttpOnly; SameSite=Strict; Path=/"));
        assert!(!header.contains("; Secure"));
        let device = header.split(';').next().unwrap();
        assert_eq!(
            fixture.session(device).await.status(),
            StatusCode::NO_CONTENT
        );

        let pairing = fixture.gateway.create_pairing(None).unwrap();
        let pair_login = fixture
            .request(Method::POST, "/api/v1/auth/login")
            .header("X-Remote-Client", "1")
            .header(header::ORIGIN, format!("https://{}", fixture.addr))
            .header("x-forwarded-proto", "https")
            .json(&json!({ "credential": pairing.code }))
            .send()
            .await
            .unwrap();
        assert_eq!(pair_login.status(), StatusCode::OK);
        let header = cookie(&pair_login);
        assert!(header.starts_with("kivio_remote_session="));
        assert!(header.contains("; HttpOnly; SameSite=Strict; Path=/"));
        assert!(header.ends_with("; Secure"));

        assert_eq!(
            fixture.login(&pairing.code).await.status(),
            StatusCode::UNAUTHORIZED
        );
        for _ in 0..9 {
            assert_eq!(
                fixture.login("incorrect").await.status(),
                StatusCode::UNAUTHORIZED
            );
        }
        assert_eq!(
            fixture.login("incorrect").await.status(),
            StatusCode::TOO_MANY_REQUESTS
        );
    }

    #[tokio::test]
    async fn mutations_require_client_header_matching_origin_and_bounded_body() {
        let fixture = Fixture::start(None).await;
        let master = fixture.gateway.reveal_master_token();
        let request = || {
            fixture
                .request(Method::POST, "/api/v1/auth/login")
                .json(&json!({ "credential": master }))
        };
        let response = request().send().await.unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        for origin in ["https://example.invalid", "null", "http://127.0.0.1:1"] {
            let response = request()
                .header("X-Remote-Client", "1")
                .header(header::ORIGIN, origin)
                .send()
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::FORBIDDEN);
        }
        let device = fixture.device().await;
        let mutating = fixture
            .request(Method::POST, "/api/v1/rpc")
            .header("X-Remote-Client", "1")
            .header(header::COOKIE, &device)
            .header(header::ORIGIN, "https://example.invalid")
            .json(&json!({}))
            .send()
            .await
            .unwrap();
        assert_eq!(mutating.status(), StatusCode::FORBIDDEN);
        let too_large = "a".repeat(256 * 1024);
        let response = fixture
            .post("/api/v1/auth/login", &device)
            .json(&json!({ "credential": too_large }))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::PAYLOAD_TOO_LARGE);
        let response = fixture
            .post("/api/v1/auth/ws-ticket", &device)
            .body(vec![0; 256 * 1024 + 1])
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::PAYLOAD_TOO_LARGE);
        assert!(fixture.calls.lock().is_empty());
    }

    #[tokio::test]
    async fn rpc_checks_auth_and_origin_and_preserves_tauri_results() {
        let fixture = Fixture::start(None).await;
        let path = "/api/v1/rpc";
        let original = json!({ "models": ["a:test"], "extra": { "preserve": true } });
        let request = json!({ "cmd": "set_favorite_models", "args": original });
        let response = fixture.post(path, "").json(&request).send().await.unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        let device = fixture.device().await;
        let response = fixture
            .request(Method::POST, path)
            .header("X-Remote-Client", "1")
            .header(header::COOKIE, &device)
            .json(&request)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);

        for cmd in [
            "remote_web_reveal_master_token",
            "remote_web_reset_master_token",
            "remote_web_update_config",
            "remote_web_create_pairing",
            "lens_read_image",
            "capture_window",
            "screenshot",
            "ocr_read",
            "computer_control_check",
            "desktop_pet_set_enabled",
            "shortcuts_register",
            "open_devtools",
            "quit_app",
            "exit_app",
            "show_chat_window",
            "hide_chat_window",
            "close_translator_window",
            "chat_open_conversation_popout",
            "chat_mcp_test_server",
            "dock_available_editors",
            "dock_terminal_create",
            "plugin:shell|execute",
            "future_desktop_command",
        ] {
            let response = fixture
                .post(path, &device)
                .json(&json!({ "cmd": cmd }))
                .send()
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::FORBIDDEN, "{cmd}");
        }
        assert!(fixture.calls.lock().is_empty());

        let response = fixture
            .post(path, &device)
            .json(&request)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.json::<Value>().await.unwrap(), original);
        assert_eq!(
            &*fixture.calls.lock(),
            &[("set_favorite_models".into(), original)]
        );
        let response = fixture
            .post(path, &device)
            .json(&json!({ "cmd": "remote_web_snapshot" }))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);

        let response = fixture
            .post(path, &device)
            .json(&json!({
                "cmd": "chat_get_conversation", "args": { "id": "missing" }
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        assert_eq!(
            response.json::<Value>().await.unwrap()["error"],
            json!({ "kind": "not_found" })
        );

        let response = fixture
            .post(path, &device)
            .json(&json!({"cmd": "get_model_database"}))
            .send()
            .await
            .unwrap();
        assert_eq!(
            response.headers()[header::CONTENT_TYPE],
            "application/octet-stream"
        );
        assert_eq!(response.bytes().await.unwrap().as_ref(), &[0, 127, 255]);

        for (size, status) in [
            (300_000, StatusCode::OK),
            (MAX_RPC_BYTES, StatusCode::PAYLOAD_TOO_LARGE),
        ] {
            let response = fixture
                .post(path, &device)
                .json(&json!({
                    "cmd": "chat_send_message", "args": { "content": "a".repeat(size) }
                }))
                .send()
                .await
                .unwrap();
            assert_eq!(response.status(), status);
        }
    }

    #[tokio::test]
    async fn authenticated_assets_are_confined_to_noncredential_regular_files() {
        let fixture = Fixture::start(None).await;
        let root = fixture._dir.path();
        for name in [
            "assets",
            "conversations/conv_1",
            "im/credentials",
            "provider-oauth",
            "external-cli-providers",
            "unknown-dir",
            "bots/assistant",
        ] {
            std::fs::create_dir_all(root.join(name)).unwrap();
        }
        let allowed = root.join("assets/image.png");
        let allowed_conv = root.join("conversations/conv_1/pic.png");
        std::fs::write(&allowed, "image fixture").unwrap();
        std::fs::write(&allowed_conv, "conv image").unwrap();
        for name in [
            "im/credentials/fixture.json",
            "provider-oauth/key.json",
            "external-cli-providers/profile.json",
            "unknown-dir/secret.json",
            "bots/bots.sqlite",
            "bots/assistant/bot.json",
            "settings.json",
            "settings-recovery-fixture.json",
        ] {
            std::fs::write(root.join(name), "credential fixture").unwrap();
        }
        #[cfg(unix)]
        std::os::unix::fs::symlink(
            root.join("remote_web/auth.json"),
            root.join("assets/alias.json"),
        )
        .unwrap();
        let outside = tempfile::tempdir().unwrap();
        let outside_file = outside.path().join("visible.txt");
        std::fs::write(&outside_file, "outside fixture").unwrap();
        let fetch = |path: &str, cookie: &str| {
            let path =
                percent_encoding::utf8_percent_encode(path, percent_encoding::NON_ALPHANUMERIC);
            fixture
                .request(Method::GET, &format!("/api/v1/asset?path={path}"))
                .header(header::COOKIE, cookie)
                .send()
        };
        assert_eq!(
            fetch(allowed.to_str().unwrap(), "").await.unwrap().status(),
            StatusCode::UNAUTHORIZED
        );
        let device = fixture.device().await;
        let response = fetch(allowed.to_str().unwrap(), &device).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()[header::CONTENT_TYPE], "image/png");
        assert_eq!(
            response.headers()[header::X_CONTENT_TYPE_OPTIONS],
            "nosniff"
        );
        assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
        assert_eq!(response.text().await.unwrap(), "image fixture");
        assert_eq!(
            fetch(allowed_conv.to_str().unwrap(), &device)
                .await
                .unwrap()
                .status(),
            StatusCode::OK
        );
        for path in [
            "../assets/image.png",
            "assets/../assets/image.png",
            "assets",
            "remote_web/auth.json",
            "im/credentials/fixture.json",
            "provider-oauth/key.json",
            "external-cli-providers/profile.json",
            "unknown-dir/secret.json",
            "bots/bots.sqlite",
            "bots/assistant/bot.json",
            "settings.json",
            "settings-recovery-fixture.json",
            outside_file.to_str().unwrap(),
            #[cfg(unix)]
            "assets/alias.json",
        ] {
            assert_eq!(
                fetch(path, &device).await.unwrap().status(),
                StatusCode::FORBIDDEN,
                "{path}"
            );
        }
    }

    #[tokio::test]
    async fn websocket_ticket_is_single_use_and_relay_delivers_chat_and_subscribed_tauri_events() {
        let fixture = Fixture::start(None).await;
        let token = fixture.device().await;
        let ticket = fixture.ticket(&token).await;
        let denied = fixture
            .connect(&ticket, Some("https://elsewhere.invalid"))
            .await;
        assert!(
            matches!(denied, Err(WsError::Http(response)) if response.status() == StatusCode::FORBIDDEN)
        );
        let origin = format!("http://{}", fixture.addr);
        let mut socket = fixture.connect(&ticket, Some(&origin)).await.unwrap();
        hello(&mut socket).await;
        let replay = fixture.connect(&ticket, Some(&origin)).await;
        assert!(
            matches!(replay, Err(WsError::Http(response)) if response.status() == StatusCode::UNAUTHORIZED)
        );

        async fn send(socket: &mut ClientSocket, data: Value) {
            socket
                .send(WsMessage::Text(data.to_string().into()))
                .await
                .unwrap();
        }

        let name = "kivio-settings-changed";
        let denied = "hotkey-warning";
        for event in [name, name, denied] {
            send(&mut socket, json!({"type":"listen", "event":event})).await;
        }
        send(&mut socket, json!({"type":"ping","ts":42})).await;
        assert_eq!(frame(&mut socket).await, json!({"type":"pong","ts":42}));
        fixture.app.emit(denied, 0).unwrap();
        fixture.app.emit(name, json!({"version": 7})).unwrap();
        assert_eq!(
            frame(&mut socket).await,
            json!({"type": "tauri_event", "event": name, "payload": {"version":7}})
        );
        send(&mut socket, json!({"type":"unlisten", "event":name})).await;
        send(&mut socket, json!({"type":"ping","ts":43})).await;
        assert_eq!(frame(&mut socket).await, json!({"type":"pong","ts":43}));
        fixture.app.emit(name, 0).unwrap();
        let event = ChatProtocolEvent::Conversation(ChatConversationEventEnvelope {
            protocol_version: CHAT_PROTOCOL_VERSION,
            scope: ChatProtocolScope::Conversation,
            conversation_id: "conv_remote".into(),
            revision: 12,
            event: ChatConversationEvent::TitleUpdated {
                title: "New title".into(),
            },
        });
        fixture.gateway.observe_protocol(&event);
        assert_eq!(
            frame(&mut socket).await,
            json!({
                "type":"chat_protocol","event":{"protocolVersion":1,"scope":"conversation",
                "conversationId":"conv_remote","revision":12,"type":"title_updated","title":"New title"}
            })
        );

        // The production limit applies to messages, including valid JSON over the cap.
        let oversized = json!({"type":"ping","ts":"x".repeat(128 * 1024)}).to_string();
        socket
            .send(WsMessage::Text(oversized.into()))
            .await
            .unwrap();
        expect_close(&mut socket).await;
    }

    #[tokio::test]
    async fn revoke_closes_all_tabs_for_one_device_and_reset_closes_the_remaining_devices() {
        let fixture = Fixture::start(None).await;
        let first = fixture.device().await;
        let second = fixture.device().await;
        let third = fixture.device().await;
        let mut one = fixture
            .connect(&fixture.ticket(&first).await, None)
            .await
            .unwrap();
        let mut tab = fixture
            .connect(&fixture.ticket(&first).await, None)
            .await
            .unwrap();
        let mut two = fixture
            .connect(&fixture.ticket(&second).await, None)
            .await
            .unwrap();
        let mut three = fixture
            .connect(&fixture.ticket(&third).await, None)
            .await
            .unwrap();
        let id = hello(&mut one).await;
        assert_eq!(hello(&mut tab).await, id);
        assert_ne!(hello(&mut two).await, id);
        assert_ne!(hello(&mut three).await, id);
        assert_eq!(fixture.gateway.snapshot(Utc::now()).active_ws_count, 4);

        fixture.gateway.revoke_session(id).unwrap();
        expect_revoked(&mut one, "session_revoked").await;
        expect_revoked(&mut tab, "session_revoked").await;
        assert_eq!(
            fixture.session(&first).await.status(),
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            fixture.session(&second).await.status(),
            StatusCode::NO_CONTENT
        );

        let old_ticket = fixture.ticket(&second).await;
        fixture.gateway.reset_master_token().unwrap();
        expect_revoked(&mut two, "master_token_reset").await;
        expect_revoked(&mut three, "master_token_reset").await;
        for cookie in [&first, &second, &third] {
            assert_eq!(
                fixture.session(cookie).await.status(),
                StatusCode::UNAUTHORIZED
            );
        }
        let stale_ticket = fixture.connect(&old_ticket, None).await;
        assert!(
            matches!(stale_ticket, Err(WsError::Http(response)) if response.status() == StatusCode::UNAUTHORIZED)
        );
        assert_eq!(fixture.gateway.snapshot(Utc::now()).active_ws_count, 0);
    }

    #[tokio::test]
    async fn logout_clears_cookie_and_stop_closes_websocket_and_listener() {
        let mut fixture = Fixture::start(None).await;
        let device = fixture.device().await;
        let mut socket = fixture
            .connect(&fixture.ticket(&device).await, None)
            .await
            .unwrap();
        hello(&mut socket).await;
        let response = fixture
            .post("/api/v1/auth/logout", &device)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert!(cookie(&response).starts_with("kivio_remote_session=;"));
        assert!(cookie(&response).contains("Max-Age=0"));
        expect_revoked(&mut socket, "session_revoked").await;
        assert_eq!(
            fixture.session(&device).await.status(),
            StatusCode::UNAUTHORIZED
        );

        let device = fixture.device().await;
        let mut socket = fixture
            .connect(&fixture.ticket(&device).await, None)
            .await
            .unwrap();
        hello(&mut socket).await;
        fixture.shutdown.cancel();
        expect_close(&mut socket).await;
        tokio::time::timeout(Duration::from_secs(5), &mut fixture.task)
            .await
            .unwrap()
            .unwrap();
        assert!(TcpStream::connect(fixture.addr).await.is_err());
    }

    #[cfg(debug_assertions)]
    #[tokio::test]
    async fn vite_can_load_the_main_workbench_expert_modules() {
        assert!(vite_path_allowed("src-tauri/resources/experts/acceptance.json").await);
        assert!(!vite_path_allowed("src-tauri/Cargo.toml").await);
    }

    #[tokio::test]
    async fn static_files_and_spa_are_served_with_security_headers_without_traversal() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("dist");
        std::fs::create_dir_all(root.join("assets")).unwrap();
        std::fs::write(
            root.join("index.html"),
            "<html><head></head><body>Built frontend</body></html>",
        )
        .unwrap();
        std::fs::write(root.join("assets/main.js"), "export const ready = true;").unwrap();
        std::fs::write(dir.path().join("auth.json"), "private fixture").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(
            dir.path().join("auth.json"),
            root.join("assets/escape.json"),
        )
        .unwrap();
        let fixture = Fixture::start(Some(root.canonicalize().unwrap())).await;

        for path in ["/", "/conversations/conv_remote"] {
            let response = fixture.request(Method::GET, path).send().await.unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            assert_eq!(
                response.headers()[header::CONTENT_TYPE],
                "text/html; charset=utf-8"
            );
            assert_eq!(
                response.headers()[header::X_CONTENT_TYPE_OPTIONS],
                "nosniff"
            );
            assert_eq!(response.headers()[header::REFERRER_POLICY], "no-referrer");
            let csp = response.headers()[header::CONTENT_SECURITY_POLICY]
                .to_str()
                .unwrap();
            assert!(csp.contains("frame-ancestors 'none'") && csp.contains("script-src 'self'"));
            assert!(!csp.contains("script-src 'self' 'unsafe-inline'"));
            assert_eq!(
                response.text().await.unwrap(),
                format!("<html><head>{REMOTE_META}</head><body>Built frontend</body></html>")
            );
        }
        let asset = fixture
            .request(Method::GET, "/assets/main.js")
            .send()
            .await
            .unwrap();
        assert_eq!(asset.status(), StatusCode::OK);
        assert!(asset.headers()[header::CONTENT_TYPE]
            .to_str()
            .unwrap()
            .contains("javascript"));
        assert_eq!(asset.text().await.unwrap(), "export const ready = true;");
        for path in ["/api/v1/unknown", "/ws/unknown", "/assets/missing.js"] {
            assert_eq!(
                fixture
                    .request(Method::GET, path)
                    .send()
                    .await
                    .unwrap()
                    .status(),
                StatusCode::NOT_FOUND
            );
        }

        // URL clients can normalize dot segments before sending. Use the raw HTTP target here.
        for path in [
            "/../auth.json",
            "/%2e%2e/auth.json",
            "/assets/..%2f..%2fauth.json",
        ] {
            let mut stream = TcpStream::connect(fixture.addr).await.unwrap();
            stream
                .write_all(
                    format!(
                        "GET {path} HTTP/1.1\r\nHost: {}\r\nConnection: close\r\n\r\n",
                        fixture.addr
                    )
                    .as_bytes(),
                )
                .await
                .unwrap();
            let mut response = String::new();
            tokio::time::timeout(Duration::from_secs(5), stream.read_to_string(&mut response))
                .await
                .unwrap()
                .unwrap();
            assert!(response.starts_with("HTTP/1.1 403"), "{response}");
            assert!(!response.contains("private fixture"));
        }
        #[cfg(unix)]
        assert_eq!(
            fixture
                .request(Method::GET, "/assets/escape.json")
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::FORBIDDEN
        );

        let fallback = Fixture::start(None).await;
        let response = fallback.request(Method::GET, "/").send().await.unwrap();
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(
            response.headers()[header::CONTENT_TYPE],
            "text/html; charset=utf-8"
        );
        assert!(response
            .headers()
            .contains_key(header::CONTENT_SECURITY_POLICY));
        assert!(response
            .text()
            .await
            .unwrap()
            .contains("The Kivio frontend is unavailable on the host"));
    }

    #[test]
    fn event_allowlist_accepts_mcp_server_state_and_rejects_typo() {
        assert!(event_allowed("mcp-server-state"));
        assert!(!event_allowed("mcp-server-state-changed"));
    }

    #[tokio::test]
    async fn host_header_rejects_dns_rebinding_domains_and_allows_local_lan_tailscale() {
        let local: SocketAddr = "127.0.0.1:3773".parse().unwrap();
        for ok in [
            "localhost:3773",
            "127.0.0.1:8080",
            "[::1]:3773",
            "192.168.1.42:3773",
            "10.0.0.5:3773",
            "100.64.0.2:3773",
            "my-mac.local:3773",
            "my-mac.tail1234.ts.net",
            "my-mac:3773",
        ] {
            let mut headers = HeaderMap::new();
            headers.insert(header::HOST, HeaderValue::from_str(ok).unwrap());
            assert!(host_allowed(&headers, Some(local), "my-mac"), "{ok}");
        }
        for bad in [
            "evil.com:3773",
            "attacker.example",
            "8.8.8.8:3773",
            "1.1.1.1",
            "user@localhost:3773",
        ] {
            let mut headers = HeaderMap::new();
            headers.insert(header::HOST, HeaderValue::from_str(bad).unwrap());
            assert!(!host_allowed(&headers, Some(local), "my-mac"), "{bad}");
        }

        let fixture = Fixture::start(None).await;
        let mut stream = TcpStream::connect(fixture.addr).await.unwrap();
        stream
            .write_all(
                b"GET /api/v1/health HTTP/1.1\r\nHost: evil.com:3773\r\nOrigin: http://evil.com:3773\r\nConnection: close\r\n\r\n",
            )
            .await
            .unwrap();
        let mut response = String::new();
        tokio::time::timeout(Duration::from_secs(5), stream.read_to_string(&mut response))
            .await
            .unwrap()
            .unwrap();
        assert!(response.starts_with("HTTP/1.1 403"), "{response}");
    }
}
