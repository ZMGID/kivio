use std::collections::{HashMap, HashSet, VecDeque};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use axum::body::{Body, Bytes};
use axum::extract::ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade};
use axum::extract::{
    ConnectInfo, DefaultBodyLimit, FromRequestParts, Path as AxumPath, Query, Request, State,
};
use axum::http::{
    header, request::Parts, HeaderMap, HeaderName, HeaderValue, Method, StatusCode, Uri,
};
use axum::middleware::{self, Next};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{any, get, post};
use axum::{Json, Router};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use tauri::{ipc::InvokeResponseBody, AppHandle};
use tokio::net::TcpListener;
use tokio::sync::{broadcast, mpsc};
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;
use tower_service::Service;
use uuid::Uuid;

use crate::chat::protocol::ChatProtocolEvent;
use crate::kivio_link::auth::{
    AuthSessionMethod, AuthenticatedEnvironmentSession, OAuthExchangeError, OAuthTokenRequest,
    SUBJECT_BROWSER_COOKIE,
};
use crate::kivio_link::commands::emit_kivio_link_snapshot;
use crate::kivio_link::environment::{
    sample_host_resources, ServerDirectEndpoint, DEFAULT_WS_ACK_WINDOW,
};
use crate::kivio_link::shell::{
    wakeup_ancestor_backfill, CommandReceiptStatus, PlannedShellResume, ShellAggregateKind,
    ShellStoredEvent,
};
use crate::kivio_link::ssh_and_preview::{
    dial_host_preview_loopback, pump_axum_preview_ws, LEGACY_PORT_REFUSED_HEADER,
    PORT_REFUSED_HEADER,
};
use crate::kivio_link::tunnel::{
    CloudLinkProofRequest, CloudSignedProofBody, TrustedTunnelExtension,
};

use super::auth::{AuthError, SESSION_TTL, WS_TICKET_TTL};
use super::backend::{
    allowed_asset, data_root, local_admin_rpc_allowed, rpc_allowed, ApiError, RemoteBackend,
    Unlisten,
};
use super::RemoteWebGateway;

const PROTOCOL_VERSION: u32 = 1;
const COOKIE: &str = "kivio_remote_session";
const MAX_REQUEST_BYTES: usize = 256 * 1024;
const MAX_WS_BYTES: usize = 128 * 1024;
const MAX_RPC_BYTES: usize = 16 * 1024 * 1024;
const REMOTE_META: &str = r#"<meta name="kivio-remote-web" content="1">"#;
const SERVER_TIME_HEADER: &str = "x-kivio-server-time-ms";
const COMMAND_SEQ_HEADER: &str = "x-kivio-command-sequence";
const COMMAND_DEDUP_HEADER: &str = "x-kivio-command-deduplicated";
const CSP: &str = concat!(
    "default-src 'self'; style-src 'self' 'unsafe-inline'; ",
    "img-src 'self' https: data: blob:; media-src 'self' https: data: blob:; ",
    "font-src 'self' data:; worker-src 'self' blob:; frame-src 'self' blob:; ",
    "connect-src 'self' ws: wss: https://clawhub.ai https://registry.modelcontextprotocol.io ",
    "https://api.smithery.ai https://glama.ai; frame-ancestors 'none'; ",
    "object-src 'none'; base-uri 'none'; form-action 'self'; script-src 'self'"
);
const SANDBOX_ASSET_CSP: &str = concat!(
    "sandbox allow-scripts; default-src 'none'; ",
    "style-src 'self' 'unsafe-inline'; img-src 'self' https: data: blob:; ",
    "media-src 'self' https: data: blob:; font-src 'self' data:; ",
    "script-src 'self' 'unsafe-inline'; connect-src 'none'; frame-ancestors *"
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
        .route("/descriptor", get(descriptor::<B>))
        .route("/oauth/token", post(oauth_token::<B>))
        .route("/auth/login", post(login::<B>))
        .route("/auth/logout", post(logout::<B>))
        .route("/auth/ws-ticket", post(issue_ticket::<B>))
        .route(
            "/auth/me",
            get(|_: UnifiedAuth| async { StatusCode::NO_CONTENT }),
        )
        .route("/host-resources", get(host_resources::<B>))
        .route("/shell", get(http_shell_stream::<B>))
        .route("/asset", get(private_file::<B>))
        .route("/assets/{token}", get(signed_asset_exact::<B>))
        .route(
            "/assets/{token}/{*filename}",
            get(signed_asset_with_tail::<B>),
        )
        .route("/preview", get(html_preview::<B>))
        .route("/preview/signed/{token}", get(signed_html_preview::<B>))
        .route("/preview/tunnel", get(preview_loopback_tunnel::<B>))
        .route("/cloud/link-proof", post(cloud_link_proof::<B>))
        .route("/cloud/health", post(cloud_health::<B>))
        .route("/cloud/mint", post(cloud_mint::<B>))
        .layer(DefaultBodyLimit::max(MAX_REQUEST_BYTES))
        .route(
            "/rpc",
            post(rpc::<B>).layer(DefaultBodyLimit::max(MAX_RPC_BYTES)),
        )
        .fallback(|| async { StatusCode::NOT_FOUND })
        .layer(middleware::from_fn(protect_mutations));

    Router::new()
        .route(
            "/oauth/token",
            post(oauth_token::<B>).layer(DefaultBodyLimit::max(MAX_REQUEST_BYTES)),
        )
        .nest("/api/v1", api)
        .route("/ws/v1", get(upgrade::<B>))
        .route("/peer/v1", any(forward_peer_root::<B>))
        .route("/peer/v1/{*rest}", any(forward_peer_subpath::<B>))
        .route("/hooks/{*rest}", any(forward_hooks::<B>))
        .fallback(get(static_asset::<B>))
        .layer(middleware::from_fn_with_state(
            Arc::clone(&state),
            validate_host_and_cors::<B>,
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
    let gateway_for_tunnel = Arc::clone(&gateway);
    let built_router = router(Arc::new(ServerState {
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

    // Attach this Axum router + bound port to KivioLinkHostConnector so reverse-tunnelled
    // HTTP & WS traffic routes directly into this host!
    gateway_for_tunnel
        .kivio_link()
        .connector()
        .attach_local_server(built_router.clone(), local_addr.map(|a| a.port()));

    if let Err(error) = axum::serve(
        listener,
        built_router.into_make_service_with_connect_info::<SocketAddr>(),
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

fn oauth_error_response(err: OAuthExchangeError) -> Response {
    match err {
        OAuthExchangeError::ApprovalPending {
            verification_code,
            server_time_ms,
            trace_id,
        } => {
            let mut resp = (
                StatusCode::FORBIDDEN,
                Json(json!({
                    "ok": false,
                    "error": "approval_pending",
                    "verificationCode": verification_code,
                    "serverTimeMs": server_time_ms,
                    "traceId": trace_id,
                })),
            )
                .into_response();
            if let Ok(v) = HeaderValue::from_str(&server_time_ms.to_string()) {
                resp.headers_mut()
                    .insert(HeaderName::from_static(SERVER_TIME_HEADER), v);
            }
            resp
        }
        OAuthExchangeError::InvalidDpop {
            reason,
            message,
            server_time_ms,
            trace_id,
        } => {
            let mut resp = (
                StatusCode::UNAUTHORIZED,
                Json(json!({
                    "ok": false,
                    "error": "invalid_dpop_proof",
                    "message": message,
                    "dpopFailureReason": reason.as_str(),
                    "dpop_failure_reason": reason.as_str(),
                    "serverTimeMs": server_time_ms,
                    "traceId": trace_id,
                })),
            )
                .into_response();
            if let Ok(v) = HeaderValue::from_str(&server_time_ms.to_string()) {
                resp.headers_mut()
                    .insert(HeaderName::from_static(SERVER_TIME_HEADER), v);
            }
            resp
        }
        OAuthExchangeError::InvalidGrant {
            reason,
            message,
            server_time_ms,
            trace_id,
        } => {
            let mut resp = (
                StatusCode::UNAUTHORIZED,
                Json(json!({
                    "ok": false,
                    "error": reason,
                    "message": message,
                    "serverTimeMs": server_time_ms,
                    "traceId": trace_id,
                })),
            )
                .into_response();
            if let Ok(v) = HeaderValue::from_str(&server_time_ms.to_string()) {
                resp.headers_mut()
                    .insert(HeaderName::from_static(SERVER_TIME_HEADER), v);
            }
            resp
        }
        OAuthExchangeError::Internal(msg) => {
            ApiError(StatusCode::INTERNAL_SERVER_ERROR, Value::String(msg)).into_response()
        }
    }
}

fn is_trusted_tunnel_parts<B>(parts: &Parts, state: &ServerState<B>) -> bool {
    if parts.extensions.get::<TrustedTunnelExtension>().is_some() {
        return true;
    }
    parts
        .headers
        .get("x-kivio-trusted-tunnel")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|given| given == state.gateway.kivio_link().connector().internal_ws_secret())
}

fn is_trusted_tunnel_req<B>(req: &Request, state: &ServerState<B>) -> bool {
    if req.extensions().get::<TrustedTunnelExtension>().is_some() {
        return true;
    }
    req.headers()
        .get("x-kivio-trusted-tunnel")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|given| given == state.gateway.kivio_link().connector().internal_ws_secret())
}

/// Reconstructs the external request URL (without query/fragment) for RFC 9449 DPoP `htu`.
fn reconstruct_external_url<B>(parts: &Parts, state: &ServerState<B>) -> String {
    let request_path = parts
        .extensions
        .get::<axum::extract::OriginalUri>()
        .map_or_else(|| parts.uri.path(), |orig| orig.0.path());

    if is_trusted_tunnel_parts(parts, state) {
        if let Some(orig) = parts
            .headers
            .get("x-kivio-original-url")
            .and_then(|v| v.to_str().ok())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            if let Ok(mut parsed) = url::Url::parse(orig) {
                parsed.set_query(None);
                parsed.set_fragment(None);
                return parsed.to_string();
            }
        }
        let proto = parts
            .headers
            .get("x-forwarded-proto")
            .and_then(|v| v.to_str().ok())
            .filter(|s| matches!(*s, "http" | "https"))
            .unwrap_or("https");
        let host = parts
            .headers
            .get("x-forwarded-host")
            .or_else(|| parts.headers.get(header::HOST))
            .and_then(|v| v.to_str().ok())
            .unwrap_or("localhost");
        let prefix = parts
            .headers
            .get("x-forwarded-prefix")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .trim_end_matches('/');
        return format!("{proto}://{host}{prefix}{request_path}");
    }

    let proto = if parts.uri.scheme_str() == Some("https")
        || parts
            .headers
            .get("x-forwarded-proto")
            .is_some_and(|v| v.as_bytes().eq_ignore_ascii_case(b"https"))
    {
        "https"
    } else {
        "http"
    };
    let default_host = state
        .local_addr
        .map_or_else(|| "127.0.0.1:3773".to_owned(), |a| a.to_string());
    let host = parts
        .headers
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .unwrap_or(&default_host);
    format!("{proto}://{host}{request_path}")
}

fn has_explicit_token_auth(headers: &HeaderMap) -> bool {
    headers.contains_key(header::AUTHORIZATION) || headers.contains_key("dpop")
}

fn is_cross_origin_capable_route(path: &str, headers: &HeaderMap, uri: &Uri) -> bool {
    has_explicit_token_auth(headers)
        || path == "/oauth/token"
        || path == "/api/v1/oauth/token"
        || path == "/api/v1/descriptor"
        || path.starts_with("/api/v1/assets/")
        || path.starts_with("/api/v1/preview/signed/")
        || path.starts_with("/api/v1/cloud/")
        || path == "/peer/v1"
        || path.starts_with("/peer/v1/")
        || path.starts_with("/hooks/")
        || (path == "/ws/v1"
            && uri
                .query()
                .is_some_and(|q| q.split('&').any(|kv| kv.starts_with("dpop="))))
        || (path == "/api/v1/preview/tunnel"
            && uri
                .query()
                .is_some_and(|q| q.split('&').any(|kv| kv.starts_with("ticket="))))
}

fn valid_syntactic_host(headers: &HeaderMap) -> bool {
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
    !raw.is_empty()
        && !raw.contains('@')
        && !raw.bytes().any(|b| b.is_ascii_whitespace())
        && raw.parse::<axum::http::uri::Authority>().is_ok()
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
    if raw.is_empty() || raw.contains('@') || raw.bytes().any(|byte| byte.is_ascii_whitespace()) {
        return false;
    }
    let Ok(authority) = raw.parse::<axum::http::uri::Authority>() else {
        return false;
    };
    let host = authority.host().trim_end_matches('.').to_ascii_lowercase();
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

fn attach_cors_headers(headers: &mut HeaderMap, request_origin: Option<&HeaderValue>) {
    if let Some(origin) = request_origin {
        headers.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, origin.clone());
        headers.insert(header::VARY, HeaderValue::from_static("Origin"));
    } else {
        headers.insert(
            header::ACCESS_CONTROL_ALLOW_ORIGIN,
            HeaderValue::from_static("*"),
        );
    }
    headers.insert(
        header::ACCESS_CONTROL_ALLOW_METHODS,
        HeaderValue::from_static("GET, POST, PUT, PATCH, DELETE, OPTIONS"),
    );
    headers.insert(
        header::ACCESS_CONTROL_ALLOW_HEADERS,
        HeaderValue::from_static(
            "Authorization, DPoP, Content-Type, X-Remote-Client, X-Kivio-Command-Id, X-Kivio-Host-Proof",
        ),
    );
    headers.insert(
        header::ACCESS_CONTROL_EXPOSE_HEADERS,
        HeaderValue::from_static(
            "X-Kivio-Server-Time-Ms, X-Kivio-Command-Sequence, X-Kivio-Command-Deduplicated, X-Kivio-Tunnel-Port-Refused, X-T3-Tunnel-Port-Refused",
        ),
    );
    headers.insert(
        header::ACCESS_CONTROL_MAX_AGE,
        HeaderValue::from_static("600"),
    );
}

async fn validate_host_and_cors<B: RemoteBackend>(
    State(state): State<Arc<ServerState<B>>>,
    request: Request,
    next: Next,
) -> Response {
    let path = request.uri().path();
    let is_options = *request.method() == Method::OPTIONS
        && (path == "/oauth/token"
            || path.starts_with("/api/v1/")
            || path == "/peer/v1"
            || path.starts_with("/peer/v1/")
            || path.starts_with("/hooks/"));
    let trusted_tunnel = is_trusted_tunnel_req(&request, &state);
    let cross_origin_ok = trusted_tunnel
        || is_options
        || is_cross_origin_capable_route(path, request.headers(), request.uri());

    if cross_origin_ok {
        if !trusted_tunnel && !valid_syntactic_host(request.headers()) {
            return forbidden().into_response();
        }
    } else if !host_allowed(request.headers(), state.local_addr, &state.host_name) {
        return forbidden().into_response();
    }

    let req_origin = request.headers().get(header::ORIGIN).cloned();
    if is_options {
        let mut resp = StatusCode::NO_CONTENT.into_response();
        attach_cors_headers(resp.headers_mut(), req_origin.as_ref());
        return resp;
    }

    let mut response = next.run(request).await;
    if cross_origin_ok && req_origin.is_some() {
        attach_cors_headers(response.headers_mut(), req_origin.as_ref());
    }
    response
}

async fn protect_mutations(request: Request, next: Next) -> Response {
    let path = request.uri().path();
    let exempt_from_cookie_csrf = request
        .extensions()
        .get::<TrustedTunnelExtension>()
        .is_some()
        || has_explicit_token_auth(request.headers())
        || path == "/api/v1/oauth/token"
        || path == "/oauth/token"
        || path.starts_with("/api/v1/cloud/");

    if !exempt_from_cookie_csrf
        && !matches!(
            *request.method(),
            Method::GET | Method::HEAD | Method::OPTIONS
        )
        && (request.headers().get("x-remote-client") != Some(&HeaderValue::from_static("1"))
            || !origin_matches_host(request.headers()))
    {
        return forbidden().into_response();
    }
    let mut response = next.run(request).await;
    if !response.headers().contains_key(header::CACHE_CONTROL) {
        response
            .headers_mut()
            .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    }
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

struct CookieSession(Uuid);

impl<B: RemoteBackend> FromRequestParts<Arc<ServerState<B>>> for CookieSession {
    type Rejection = ApiError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &Arc<ServerState<B>>,
    ) -> Result<Self, ApiError> {
        let addr = parts
            .extensions
            .get::<ConnectInfo<SocketAddr>>()
            .map_or(SocketAddr::from(([127, 0, 0, 1], 0)), |ci| ci.0);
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

struct UnifiedAuth(AuthenticatedEnvironmentSession);

impl<B: RemoteBackend> FromRequestParts<Arc<ServerState<B>>> for UnifiedAuth {
    type Rejection = Response;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &Arc<ServerState<B>>,
    ) -> Result<Self, Response> {
        let addr = parts
            .extensions
            .get::<ConnectInfo<SocketAddr>>()
            .map_or(SocketAddr::from(([127, 0, 0, 1], 0)), |ci| ci.0);

        if let Some(auth_hdr) = parts
            .headers
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
        {
            let dpop_hdr = parts.headers.get("dpop").and_then(|v| v.to_str().ok());
            let external_url = reconstruct_external_url(parts, state);
            let now_ms = Utc::now().timestamp_millis();
            return state
                .gateway
                .kivio_link()
                .auth()
                .authenticate_header_request(
                    auth_hdr,
                    dpop_hdr,
                    parts.method.as_str(),
                    &external_url,
                    Some(addr.ip()),
                    now_ms,
                )
                .map(Self)
                .map_err(oauth_error_response);
        }

        match CookieSession::from_request_parts(parts, state).await {
            Ok(CookieSession(session_id)) => Ok(Self(AuthenticatedEnvironmentSession {
                session_id,
                subject: SUBJECT_BROWSER_COOKIE.into(),
                scopes: vec!["environment:full".into(), "access:write".into()],
                method: AuthSessionMethod::Cookie,
                proof_key_thumbprint: None,
                expires_at_ms: None,
            })),
            Err(err) => Err(err.into_response()),
        }
    }
}

async fn descriptor<B: RemoteBackend>(
    State(state): State<Arc<ServerState<B>>>,
) -> impl IntoResponse {
    let desc = state
        .gateway
        .kivio_link()
        .descriptor_service()
        .descriptor(state.local_addr)
        .await;
    ([(header::CACHE_CONTROL, "no-store")], Json(desc))
}

async fn host_resources<B: RemoteBackend>(_: UnifiedAuth) -> Result<impl IntoResponse, ApiError> {
    let snap = tokio::task::spawn_blocking(sample_host_resources)
        .await
        .map_err(|_| ApiError::internal())?;
    Ok(Json(snap))
}

fn parse_oauth_token_body(
    headers: &HeaderMap,
    body: &Bytes,
) -> Result<OAuthTokenRequest, Response> {
    let content_type = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_ascii_lowercase();

    if content_type.contains("application/x-www-form-urlencoded") {
        let mut map = Map::new();
        for (k, v) in form_urlencoded::parse(body) {
            map.insert(k.into_owned(), Value::String(v.into_owned()));
        }
        serde_json::from_value::<OAuthTokenRequest>(Value::Object(map)).map_err(|err| {
            (
                StatusCode::BAD_REQUEST,
                Json(
                    json!({ "ok": false, "error": "invalid_request", "message": err.to_string() }),
                ),
            )
                .into_response()
        })
    } else {
        serde_json::from_slice::<OAuthTokenRequest>(body).map_err(|err| {
            (
                StatusCode::BAD_REQUEST,
                Json(
                    json!({ "ok": false, "error": "invalid_request", "message": err.to_string() }),
                ),
            )
                .into_response()
        })
    }
}

async fn oauth_token<B: RemoteBackend>(
    State(state): State<Arc<ServerState<B>>>,
    request: Request,
) -> Response {
    let (parts, body) = request.into_parts();
    let Ok(bytes) = axum::body::to_bytes(body, MAX_REQUEST_BYTES).await else {
        return StatusCode::PAYLOAD_TOO_LARGE.into_response();
    };
    let req = match parse_oauth_token_body(&parts.headers, &bytes) {
        Ok(r) => r,
        Err(resp) => return resp,
    };
    let addr = parts
        .extensions
        .get::<ConnectInfo<SocketAddr>>()
        .map(|ci| ci.0.ip());
    let external_url = reconstruct_external_url(&parts, &state);
    let dpop_hdr = parts
        .headers
        .get("dpop")
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let auth_hdr = parts
        .headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);

    let gateway = Arc::clone(&state.gateway);
    let result = tokio::task::spawn_blocking(move || {
        let now = Utc::now();
        gateway.kivio_link().auth().exchange_or_renew_oauth_token(
            &req,
            dpop_hdr.as_deref(),
            auth_hdr.as_deref(),
            &external_url,
            addr,
            |cred, ts| gateway.consume_legacy_pairing_or_master(cred, ts),
            now,
        )
    })
    .await;

    match result {
        Ok(Ok(token_resp)) => {
            state.gateway.notify_changed(state.app.as_ref());
            let mut resp = (StatusCode::OK, Json(&token_resp)).into_response();
            if let Ok(v) = HeaderValue::from_str(&token_resp.server_time_ms.to_string()) {
                resp.headers_mut()
                    .insert(HeaderName::from_static(SERVER_TIME_HEADER), v);
            }
            resp
        }
        Ok(Err(err)) => {
            if matches!(err, OAuthExchangeError::ApprovalPending { .. }) {
                if let Some(app) = &state.app {
                    let snap = state.gateway.kivio_link().connector().snapshot();
                    emit_kivio_link_snapshot(app, &snap);
                }
            }
            oauth_error_response(err)
        }
        Err(_) => ApiError::internal().into_response(),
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
    UnifiedAuth(session): UnifiedAuth,
    uri: Uri,
    headers: HeaderMap,
    _body: Bytes,
) -> Result<impl IntoResponse, ApiError> {
    let gateway = Arc::clone(&state.gateway);
    let sid = session.session_id;
    tokio::task::spawn_blocking(move || gateway.revoke_session(sid))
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
    UnifiedAuth(session): UnifiedAuth,
    _body: Bytes,
) -> Result<impl IntoResponse, ApiError> {
    let now = Utc::now();
    let now_ms = now.timestamp_millis();
    if session.method == AuthSessionMethod::Cookie {
        let gateway = Arc::clone(&state.gateway);
        let sid = session.session_id;
        let ticket =
            tokio::task::spawn_blocking(move || gateway.auth.lock().issue_ws_ticket(sid, now))
                .await
                .map_err(|_| ApiError::internal())?
                .ok_or_else(unauthorized)?;
        return Ok(Json(json!({
            "ticket": ticket,
            "expiresAt": (now + WS_TICKET_TTL).timestamp_millis(),
            "serverTimeMs": now_ms,
        })));
    }

    let (ticket, expires_at) = state
        .gateway
        .kivio_link()
        .auth()
        .issue_ws_ticket(&session, now_ms);
    Ok(Json(json!({
        "ticket": ticket,
        "expiresAt": expires_at,
        "serverTimeMs": now_ms,
    })))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Rpc {
    cmd: String,
    #[serde(default)]
    args: Map<String, Value>,
    #[serde(default, alias = "command_id")]
    command_id: Option<String>,
}

fn classify_rpc_command_for_shell(
    cmd: &str,
    args: &Map<String, Value>,
    resp_json: Option<&str>,
) -> (ShellAggregateKind, String, bool) {
    let str_arg = |camel: &str, snake: &str| -> Option<String> {
        args.get(camel)
            .or_else(|| args.get(snake))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    };
    let resp_id = |nested_key: Option<&str>| -> Option<String> {
        let parsed: Value = serde_json::from_str(resp_json?).ok()?;
        if let Some(nk) = nested_key {
            parsed
                .get(nk)
                .and_then(|v| v.get("id"))
                .and_then(Value::as_str)
                .map(str::to_owned)
        } else {
            parsed.get("id").and_then(Value::as_str).map(str::to_owned)
        }
    };

    match cmd {
        "chat_create_conversation" => (
            ShellAggregateKind::Conversation,
            resp_id(Some("conversation"))
                .or_else(|| resp_id(None))
                .unwrap_or_else(|| "conversation".into()),
            true,
        ),
        "chat_update_conversation"
        | "chat_delete_conversation"
        | "chat_send_message"
        | "chat_cancel_stream"
        | "chat_regenerate_title"
        | "chat_fork_conversation"
        | "chat_set_agent_plan_mode"
        | "chat_execute_agent_plan"
        | "chat_start_goal"
        | "chat_edit_goal"
        | "chat_pause_goal"
        | "chat_resume_goal"
        | "chat_cancel_goal"
        | "chat_continue_goal"
        | "chat_confirm_tool_call"
        | "chat_respond_session_consent"
        | "chat_submit_user_choice"
        | "chat_steer_message"
        | "chat_follow_up_message" => (
            ShellAggregateKind::Conversation,
            str_arg("conversationId", "conversation_id")
                .or_else(|| str_arg("interactionId", "interaction_id"))
                .unwrap_or_else(|| "conversation".into()),
            true,
        ),
        "chat_bulk_update_conversations" | "chat_bulk_delete_conversations" => {
            let first = args
                .get("ids")
                .and_then(Value::as_array)
                .and_then(|a| a.first())
                .and_then(Value::as_str)
                .unwrap_or("bulk")
                .to_owned();
            (ShellAggregateKind::Conversation, first, true)
        }
        "chat_create_project"
        | "chat_update_project"
        | "chat_delete_project"
        | "chat_reorder_projects" => (
            ShellAggregateKind::Project,
            str_arg("projectId", "project_id")
                .or_else(|| resp_id(Some("project")))
                .unwrap_or_else(|| "projects".into()),
            true,
        ),
        "chat_create_set" | "chat_update_set" | "chat_delete_set" | "chat_reorder_sets" => (
            ShellAggregateKind::Set,
            str_arg("setId", "set_id")
                .or_else(|| resp_id(Some("set")))
                .unwrap_or_else(|| "sets".into()),
            true,
        ),
        "bots_create" | "bots_update" | "bots_delete" | "bots_reorder" => (
            ShellAggregateKind::Bot,
            str_arg("botId", "bot_id")
                .or_else(|| resp_id(Some("bot")))
                .or_else(|| resp_id(None))
                .unwrap_or_else(|| "bots".into()),
            true,
        ),
        _ => (
            ShellAggregateKind::Conversation,
            str_arg("conversationId", "conversation_id").unwrap_or_else(|| cmd.to_owned()),
            false,
        ),
    }
}

async fn execute_rpc_with_receipts<B: RemoteBackend>(
    state: &ServerState<B>,
    session: &AuthenticatedEnvironmentSession,
    cmd: String,
    args: Map<String, Value>,
    command_id: Option<String>,
) -> Result<(InvokeResponseBody, Option<u64>, bool), ApiError> {
    // 1-click LAN route upgrade: an authenticated DPoP session with write access can mint
    // a short-lived pairing credential strictly bound to its OWN DPoP key thumbprint!
    if cmd == "remote_web_create_pairing"
        && session.method == AuthSessionMethod::Dpop
        && args.get("bindToSessionKey").and_then(Value::as_bool) == Some(true)
    {
        if !session.has_write_access() {
            return Err(ApiError::forbidden());
        }
        let Some(jkt) = session.proof_key_thumbprint.clone() else {
            return Err(ApiError::forbidden());
        };
        let preferred = args
            .get("preferredBaseUrl")
            .or_else(|| args.get("preferred_base_url"))
            .and_then(Value::as_str);
        let info = state
            .gateway
            .create_pairing_with_binding(preferred, Some(jkt))
            .map_err(|e| ApiError(StatusCode::BAD_REQUEST, Value::String(e)))?;
        let encoded = serde_json::to_string(&info).map_err(|_| ApiError::internal())?;
        return Ok((InvokeResponseBody::Json(encoded), None, false));
    }

    let allowed = if session.is_local_admin() {
        local_admin_rpc_allowed(&cmd)
    } else {
        rpc_allowed(&cmd)
    };
    if !allowed {
        return Err(ApiError::forbidden());
    }

    let normalized_cid = command_id
        .or_else(|| {
            args.get("commandId")
                .or_else(|| args.get("command_id"))
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());

    if let Some(cid) = &normalized_cid {
        if let Ok(Some(existing)) = state.gateway.kivio_link().shell().get_command_receipt(cid) {
            match existing.status {
                CommandReceiptStatus::Accepted => {
                    let cached_json = existing.response_json.unwrap_or_else(|| "null".into());
                    return Ok((
                        InvokeResponseBody::Json(cached_json),
                        Some(existing.result_sequence),
                        true,
                    ));
                }
                CommandReceiptStatus::Rejected => {
                    let err_val = existing
                        .error
                        .and_then(|s| {
                            serde_json::from_str::<Value>(&s)
                                .ok()
                                .or(Some(Value::String(s)))
                        })
                        .unwrap_or_else(|| Value::String("Command previously rejected".into()));
                    return Err(ApiError(StatusCode::BAD_REQUEST, err_val));
                }
            }
        }
    }

    let is_local_admin = session.is_local_admin();
    let seq_before = state.gateway.kivio_link().shell().latest_sequence();
    let rpc_res = tokio::select! {
        result = state.backend.rpc(cmd.clone(), Value::Object(args.clone()), is_local_admin) => result,
        _ = state.shutdown.cancelled() => return Err(ApiError::internal()),
    };

    match rpc_res {
        Ok(body) => {
            let json_text = match &body {
                InvokeResponseBody::Json(text) => Some(text.as_str()),
                InvokeResponseBody::Raw(_) => None,
            };
            let (agg_kind, agg_id, is_shell_mutation) =
                classify_rpc_command_for_shell(&cmd, &args, json_text);
            let seq_after = state.gateway.kivio_link().shell().latest_sequence();
            let domain_emitted = seq_after > seq_before;

            let mut recorded_seq = domain_emitted.then_some(seq_after);
            if let Some(cid) = &normalized_cid {
                if let Ok(receipt) = state.gateway.kivio_link().shell().record_command_outcome(
                    cid,
                    agg_kind,
                    &agg_id,
                    &cmd,
                    CommandReceiptStatus::Accepted,
                    json_text,
                    None,
                    !domain_emitted,
                ) {
                    recorded_seq = Some(receipt.result_sequence);
                }
            } else if is_shell_mutation && !domain_emitted {
                let is_delete = cmd.contains("delete") || cmd.contains("remove");
                let fallback_type = if is_delete {
                    format!("{}.deleted", agg_kind.as_str())
                } else {
                    format!("{}.patched", agg_kind.as_str())
                };
                let fallback_payload = if is_delete {
                    json!({ "id": agg_id, "aggregateId": agg_id, "deleted": true, "commandType": cmd })
                } else {
                    json!({ "id": agg_id, "aggregateId": agg_id, "commandType": cmd })
                };
                if let Ok(ev) = state.gateway.kivio_link().shell().record_event(
                    agg_kind,
                    &agg_id,
                    &fallback_type,
                    fallback_payload,
                    false,
                    false,
                    true,
                ) {
                    recorded_seq = Some(ev.sequence);
                }
            }

            Ok((body, recorded_seq, false))
        }
        Err(api_err) => {
            if let Some(cid) = &normalized_cid {
                if api_err.0 == StatusCode::BAD_REQUEST {
                    let (agg_kind, agg_id, _) = classify_rpc_command_for_shell(&cmd, &args, None);
                    let err_str =
                        serde_json::to_string(&api_err.1).unwrap_or_else(|_| api_err.1.to_string());
                    let _ = state.gateway.kivio_link().shell().record_command_outcome(
                        cid,
                        agg_kind,
                        &agg_id,
                        &cmd,
                        CommandReceiptStatus::Rejected,
                        None,
                        Some(&err_str),
                        false,
                    );
                }
            }
            Err(api_err)
        }
    }
}

async fn rpc<B: RemoteBackend>(
    State(state): State<Arc<ServerState<B>>>,
    UnifiedAuth(session): UnifiedAuth,
    headers: HeaderMap,
    Json(request): Json<Rpc>,
) -> Result<Response, ApiError> {
    if session.method == AuthSessionMethod::Cookie && !headers.contains_key(header::ORIGIN) {
        return Err(forbidden());
    }
    let header_cid = headers
        .get("x-kivio-command-id")
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let command_id = request.command_id.or(header_cid);

    let (body, seq, deduplicated) =
        execute_rpc_with_receipts(&state, &session, request.cmd, request.args, command_id).await?;

    let mut resp = match body {
        InvokeResponseBody::Json(json) => {
            ([(header::CONTENT_TYPE, "application/json")], json).into_response()
        }
        InvokeResponseBody::Raw(bytes) => {
            ([(header::CONTENT_TYPE, "application/octet-stream")], bytes).into_response()
        }
    };
    if let Some(seq) = seq {
        if let Ok(v) = HeaderValue::from_str(&seq.to_string()) {
            resp.headers_mut()
                .insert(HeaderName::from_static(COMMAND_SEQ_HEADER), v);
        }
    }
    if deduplicated {
        resp.headers_mut().insert(
            HeaderName::from_static(COMMAND_DEDUP_HEADER),
            HeaderValue::from_static("1"),
        );
    }
    Ok(resp)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ShellQuery {
    #[serde(
        default,
        alias = "resume_from",
        alias = "afterSequence",
        alias = "after_sequence"
    )]
    resume_from: Option<u64>,
    #[serde(default, alias = "omit_idle_subagents")]
    omit_idle_subagents: Option<bool>,
    #[serde(default, alias = "omit_older_settled")]
    omit_older_settled: Option<bool>,
}

async fn http_shell_stream<B: RemoteBackend>(
    State(state): State<Arc<ServerState<B>>>,
    _: UnifiedAuth,
    Query(query): Query<ShellQuery>,
) -> Result<Response, ApiError> {
    let omit_idle = query.omit_idle_subagents.unwrap_or(true);
    let omit_older = query.omit_older_settled.unwrap_or(true);
    let shell = state.gateway.kivio_link().shell();

    let Some(after) = query.resume_from else {
        let head = shell.latest_sequence();
        let snapshot = state
            .backend
            .build_shell_snapshot(head, omit_idle, omit_older)
            .await?;
        return Ok(Json(json!({
            "mode": "snapshot",
            "sequence": head,
            "snapshot": snapshot,
        }))
        .into_response());
    };

    let planned = shell
        .plan_shell_resume(after)
        .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, Value::String(e)))?;

    match planned {
        PlannedShellResume::Events {
            sequence,
            through_sequence,
            items,
        } => Ok(Json(json!({
            "mode": "events",
            "sequence": sequence,
            "throughSequence": through_sequence,
            "events": items,
        }))
        .into_response()),
        PlannedShellResume::Changes {
            sequence,
            through_sequence,
            changes,
        } => {
            let rows = state
                .backend
                .resolve_shell_change_rows(changes.clone())
                .await;
            Ok(Json(json!({
                "mode": "changes",
                "sequence": sequence,
                "throughSequence": through_sequence,
                "changes": changes,
                "rows": rows,
            }))
            .into_response())
        }
        PlannedShellResume::Snapshot { sequence } => {
            let snapshot = state
                .backend
                .build_shell_snapshot(sequence, omit_idle, omit_older)
                .await?;
            Ok(Json(json!({
                "mode": "snapshot",
                "sequence": sequence,
                "snapshot": snapshot,
            }))
            .into_response())
        }
    }
}

fn allowed_workspace_roots(app: Option<&AppHandle>) -> Vec<PathBuf> {
    let Some(app) = app else {
        return Vec::new();
    };
    crate::chat::storage::get_projects(app)
        .unwrap_or_default()
        .into_iter()
        .filter_map(|p| p.root_path)
        .filter(|p| !p.trim().is_empty())
        .map(PathBuf::from)
        .collect()
}

async fn serve_resolved_signed_asset<B: RemoteBackend>(
    state: &ServerState<B>,
    token: &str,
    tail: Option<&str>,
) -> Result<Response, ApiError> {
    let app_clone = state.app.clone();
    let gateway = Arc::clone(&state.gateway);
    let token_owned = token.to_owned();
    let tail_owned = tail.map(str::to_owned);

    let resolved = tokio::task::spawn_blocking(move || {
        let roots = allowed_workspace_roots(app_clone.as_ref());
        gateway.kivio_link().resolve_asset(
            &roots,
            &token_owned,
            tail_owned.as_deref(),
            Utc::now().timestamp_millis(),
        )
    })
    .await
    .map_err(|_| ApiError::internal())?
    .ok_or_else(ApiError::forbidden)?;

    let file = tokio::fs::File::open(&resolved.canonical_path)
        .await
        .map_err(|_| ApiError::forbidden())?;
    let mut resp = Body::from_stream(tokio_util::io::ReaderStream::new(file)).into_response();
    let headers = resp.headers_mut();
    if let Ok(ct) = HeaderValue::from_str(&resolved.mime_type) {
        headers.insert(header::CONTENT_TYPE, ct);
    }
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, max-age=1800"),
    );
    headers.insert(
        HeaderName::from_static("cross-origin-resource-policy"),
        HeaderValue::from_static("cross-origin"),
    );
    if resolved.is_html_document || resolved.mime_type.contains("svg") {
        headers.insert(
            header::CONTENT_SECURITY_POLICY,
            HeaderValue::from_static(SANDBOX_ASSET_CSP),
        );
    }
    if let Some(dl_name) = resolved.download_name {
        let safe_name: String = dl_name
            .chars()
            .filter(|c| !matches!(c, '"' | '\\' | '\r' | '\n'))
            .collect();
        if let Ok(cd) = HeaderValue::from_str(&format!("attachment; filename=\"{safe_name}\"")) {
            headers.insert(header::CONTENT_DISPOSITION, cd);
        }
    }
    Ok(resp)
}

async fn signed_asset_exact<B: RemoteBackend>(
    State(state): State<Arc<ServerState<B>>>,
    AxumPath(token): AxumPath<String>,
) -> Result<Response, ApiError> {
    serve_resolved_signed_asset(&state, &token, None).await
}

async fn signed_asset_with_tail<B: RemoteBackend>(
    State(state): State<Arc<ServerState<B>>>,
    AxumPath((token, filename)): AxumPath<(String, String)>,
) -> Result<Response, ApiError> {
    serve_resolved_signed_asset(&state, &token, Some(&filename)).await
}

async fn cloud_link_proof<B: RemoteBackend>(
    State(state): State<Arc<ServerState<B>>>,
    UnifiedAuth(session): UnifiedAuth,
    Json(req): Json<CloudLinkProofRequest>,
) -> Result<Response, ApiError> {
    if !session.is_local_admin() {
        return Err(ApiError::forbidden());
    }
    let proof = state
        .gateway
        .kivio_link()
        .connector()
        .generate_link_proof(
            &req.relay_issuer,
            req.challenge.as_deref(),
            req.nonce.as_deref(),
        )
        .await
        .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, Value::String(e)))?;
    Ok(Json(json!({
        "environmentId": state.gateway.kivio_link().descriptor_service().environment_id(),
        "proof": proof,
    }))
    .into_response())
}

async fn cloud_health<B: RemoteBackend>(
    State(state): State<Arc<ServerState<B>>>,
    Json(body): Json<CloudSignedProofBody>,
) -> Response {
    match state
        .gateway
        .kivio_link()
        .connector()
        .handle_cloud_health(body)
        .await
    {
        Ok(val) => (StatusCode::OK, Json(val)).into_response(),
        Err((code, msg)) => (
            StatusCode::from_u16(code).unwrap_or(StatusCode::BAD_REQUEST),
            Json(json!({ "ok": false, "error": msg })),
        )
            .into_response(),
    }
}

async fn cloud_mint<B: RemoteBackend>(
    State(state): State<Arc<ServerState<B>>>,
    Json(body): Json<CloudSignedProofBody>,
) -> Response {
    match state
        .gateway
        .kivio_link()
        .connector()
        .handle_cloud_mint(body)
        .await
    {
        Ok(val) => (StatusCode::OK, Json(val)).into_response(),
        Err((code, msg)) => (
            StatusCode::from_u16(code).unwrap_or(StatusCode::BAD_REQUEST),
            Json(json!({ "ok": false, "error": msg })),
        )
            .into_response(),
    }
}

#[derive(Deserialize)]
struct PreviewTunnelQuery {
    port: u16,
    #[serde(default)]
    ticket: Option<String>,
    #[serde(default)]
    dpop: Option<String>,
}

async fn preview_loopback_tunnel<B: RemoteBackend>(
    State(state): State<Arc<ServerState<B>>>,
    Query(query): Query<PreviewTunnelQuery>,
    ws: WebSocketUpgrade,
    request: Request,
) -> Response {
    let (mut parts, _) = request.into_parts();
    // Authenticate either via standard `UnifiedAuth` headers/cookies OR via 30s WS `?ticket=...`!
    let authed = if let Some(ticket) = query.ticket.as_deref().filter(|s| !s.is_empty()) {
        let external_url = reconstruct_external_url(&parts, &state);
        let dpop_proof = query
            .dpop
            .as_deref()
            .or_else(|| parts.headers.get("dpop").and_then(|v| v.to_str().ok()));
        let now_ms = Utc::now().timestamp_millis();
        match state.gateway.kivio_link().auth().consume_ws_ticket(
            ticket,
            dpop_proof,
            &external_url,
            now_ms,
        ) {
            Ok(Some(sess)) => Ok(sess),
            Ok(None) => Err(unauthorized().into_response()),
            Err(err) => Err(oauth_error_response(err)),
        }
    } else {
        UnifiedAuth::from_request_parts(&mut parts, &state)
            .await
            .map(|u| u.0)
    };

    if let Err(resp) = authed {
        return resp;
    }
    if query.port == 0 {
        return ApiError(StatusCode::BAD_REQUEST, "Invalid preview port 0".into()).into_response();
    }

    match dial_host_preview_loopback(query.port).await {
        Ok(tcp_stream) => {
            let tracked = state.sockets.token();
            ws.on_upgrade(move |socket| async move {
                let _tracked = tracked;
                pump_axum_preview_ws(socket, tcp_stream).await;
            })
        }
        Err(err) => {
            let mut resp = (
                StatusCode::BAD_GATEWAY,
                Json(json!({
                    "ok": false,
                    "error": format!("Loopback port {} refused connection: {err}", query.port),
                })),
            )
                .into_response();
            resp.headers_mut().insert(
                HeaderName::from_static(PORT_REFUSED_HEADER),
                HeaderValue::from_static("1"),
            );
            resp.headers_mut().insert(
                HeaderName::from_static(LEGACY_PORT_REFUSED_HEADER),
                HeaderValue::from_static("1"),
            );
            resp
        }
    }
}

async fn forward_peer_root<B: RemoteBackend>(
    State(state): State<Arc<ServerState<B>>>,
    request: Request,
) -> Response {
    let Some(mut peer_router) = state.gateway.peer_router() else {
        return StatusCode::NOT_FOUND.into_response();
    };
    peer_router
        .call(request)
        .await
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

async fn forward_peer_subpath<B: RemoteBackend>(
    State(state): State<Arc<ServerState<B>>>,
    request: Request,
) -> Response {
    let Some(mut peer_router) = state.gateway.peer_router() else {
        return StatusCode::NOT_FOUND.into_response();
    };
    peer_router
        .call(request)
        .await
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

async fn forward_hooks<B: RemoteBackend>(
    State(state): State<Arc<ServerState<B>>>,
    request: Request,
) -> Response {
    let Some(mut hooks_router) = state.gateway.hooks_router() else {
        return StatusCode::NOT_FOUND.into_response();
    };
    hooks_router
        .call(request)
        .await
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

#[derive(Deserialize)]
struct AssetPath {
    path: String,
}

async fn private_file<B: RemoteBackend>(
    State(state): State<Arc<ServerState<B>>>,
    _: UnifiedAuth,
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
            .app_data_dir()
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
            (
                HeaderName::from_static("cross-origin-resource-policy"),
                "same-origin",
            ),
            (
                header::CONTENT_SECURITY_POLICY,
                "sandbox; default-src 'none'; style-src 'unsafe-inline'; img-src data:; frame-ancestors 'self'",
            ),
        ],
        Body::from_stream(tokio_util::io::ReaderStream::new(file)),
    )
        .into_response())
}

async fn html_preview<B: RemoteBackend>(
    State(state): State<Arc<ServerState<B>>>,
    _: UnifiedAuth,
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
    Ok(Response::from_parts(parts, Body::from(body)))
}

async fn signed_html_preview<B: RemoteBackend>(
    State(state): State<Arc<ServerState<B>>>,
    AxumPath(token): AxumPath<String>,
) -> Result<Response, ApiError> {
    let now_ms = Utc::now().timestamp_millis();
    let preview_path = state
        .gateway
        .kivio_link()
        .resolve_preview(&token, now_ms)
        .ok_or_else(ApiError::forbidden)?;
    let app = state.app.clone().ok_or_else(ApiError::internal)?;
    let encoded_path =
        percent_encoding::utf8_percent_encode(&preview_path, percent_encoding::NON_ALPHANUMERIC);
    let request = axum::http::Request::builder()
        .uri(format!("/{encoded_path}"))
        .body(Vec::new())
        .map_err(|_| ApiError::internal())?;
    let response = tokio::task::spawn_blocking(move || crate::html_preview::serve(&app, request))
        .await
        .map_err(|_| ApiError::internal())?;
    let (mut parts, body) = response.into_parts();
    parts.headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, max-age=1800"),
    );
    parts.headers.insert(
        HeaderName::from_static("cross-origin-resource-policy"),
        HeaderValue::from_static("cross-origin"),
    );
    Ok(Response::from_parts(parts, Body::from(body)))
}

#[derive(Deserialize)]
struct Ticket {
    ticket: String,
    #[serde(default)]
    dpop: Option<String>,
}

async fn upgrade<B: RemoteBackend>(
    State(state): State<Arc<ServerState<B>>>,
    Query(query): Query<Ticket>,
    ws: WebSocketUpgrade,
    request: Request,
) -> Response {
    let (parts, _) = request.into_parts();
    let now = Utc::now();
    let now_ms = now.timestamp_millis();
    let external_url = reconstruct_external_url(&parts, &state);
    let dpop_proof = query
        .dpop
        .as_deref()
        .or_else(|| parts.headers.get("dpop").and_then(|v| v.to_str().ok()));

    // 1. Try consuming DPoP / LocalAdmin WS ticket first (re-verifies DPoP proof key on upgrade!).
    let dpop_ticket_res = state.gateway.kivio_link().auth().consume_ws_ticket(
        &query.ticket,
        dpop_proof,
        &external_url,
        now_ms,
    );
    let authed_session = match dpop_ticket_res {
        Ok(Some(sess)) => sess,
        Err(err) => return oauth_error_response(err),
        Ok(None) => {
            // 2. Fall back to legacy cookie-originated WS ticket (enforces same-origin check).
            if !is_trusted_tunnel_parts(&parts, &state) && !origin_matches_host(&parts.headers) {
                return forbidden().into_response();
            }
            let gateway = Arc::clone(&state.gateway);
            let ticket = query.ticket;
            let Ok(Some(cookie_sid)) = tokio::task::spawn_blocking(move || {
                gateway.auth.lock().consume_ws_ticket(&ticket, now)
            })
            .await
            else {
                return unauthorized().into_response();
            };
            AuthenticatedEnvironmentSession {
                session_id: cookie_sid,
                subject: SUBJECT_BROWSER_COOKIE.into(),
                scopes: vec!["environment:full".into(), "access:write".into()],
                method: AuthSessionMethod::Cookie,
                proof_key_thumbprint: None,
                expires_at_ms: None,
            }
        }
    };

    let tracked = state.sockets.token();
    ws.max_message_size(MAX_WS_BYTES)
        .max_frame_size(MAX_WS_BYTES)
        .on_upgrade(move |socket| async move {
            let _tracked = tracked;
            run_socket(state, authed_session, socket).await;
        })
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
        server_time_ms: i64,
        environment_id: &'a str,
        ack_window: u32,
        #[serde(skip_serializing_if = "Vec::is_empty")]
        direct_endpoints: Vec<ServerDirectEndpoint>,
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
        ts: Value,
    },
}

async fn send_json_value(socket: &mut WebSocket, val: &Value) -> Result<(), ()> {
    let data = serde_json::to_string(val).map_err(|_| ())?;
    send_raw_text(socket, data).await
}

async fn send_possibly_chunked_value(
    socket: &mut WebSocket,
    val: &Value,
    chunk_bytes: Option<usize>,
) -> Result<(), ()> {
    let data = serde_json::to_string(val).map_err(|_| ())?;
    if let Some(limit) = chunk_bytes.filter(|&n| n >= 1024 && data.len() > n) {
        let chunk_id = Uuid::new_v4().to_string();
        let bytes = data.as_bytes();
        let mut parts = Vec::new();
        let mut start = 0usize;
        while start < bytes.len() {
            let mut end = (start + limit).min(bytes.len());
            while end < bytes.len() && !data.is_char_boundary(end) {
                end -= 1;
            }
            if end == start {
                end = bytes.len();
            }
            parts.push(&data[start..end]);
            start = end;
        }
        let total = parts.len();
        for (index, piece) in parts.into_iter().enumerate() {
            send_json_value(
                socket,
                &json!({
                    "type": "shell_chunk",
                    "chunkId": chunk_id,
                    "index": index,
                    "total": total,
                    "data": piece,
                }),
            )
            .await?;
        }
        return Ok(());
    }
    send_raw_text(socket, data).await
}

async fn send_raw_text(socket: &mut WebSocket, data: String) -> Result<(), ()> {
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

async fn send_frame(socket: &mut WebSocket, frame: ServerFrame<'_>) -> Result<(), ()> {
    let data = serde_json::to_string(&frame).map_err(|_| ())?;
    send_raw_text(socket, data).await
}

async fn run_socket<B: RemoteBackend>(
    state: Arc<ServerState<B>>,
    session: AuthenticatedEnvironmentSession,
    mut socket: WebSocket,
) {
    if state.shutdown.is_cancelled() {
        return;
    }
    let events = state.gateway.events.subscribe();
    let Some(mut connection) = state
        .gateway
        .register_connection(session.session_id, state.app.clone())
    else {
        close_socket(&mut socket, Some("session_revoked")).await;
        return;
    };
    let revoked = tokio::select! {
        biased;
        reason = connection.revoked.wait_for(Option::is_some) => reason.ok().and_then(|reason| *reason),
        _ = state.shutdown.cancelled() => None,
        _ = relay(&mut socket, &state, &session, events) => None,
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

struct ShellSubscriptionState {
    rx: broadcast::Receiver<Arc<ShellStoredEvent>>,
    omit_idle_subagents: bool,
    known_client_ids: HashSet<String>,
    last_sent_seq: u64,
    last_acked_seq: u64,
    ack_window: u32,
    chunk_bytes: Option<usize>,
    pending_queue: VecDeque<Arc<ShellStoredEvent>>,
}

impl ShellSubscriptionState {
    fn can_send_more(&self) -> bool {
        self.last_sent_seq.saturating_sub(self.last_acked_seq) < u64::from(self.ack_window.max(1))
    }
}

async fn emit_live_shell_event<B: RemoteBackend>(
    socket: &mut WebSocket,
    state: &ServerState<B>,
    sub: &mut ShellSubscriptionState,
    ev: &ShellStoredEvent,
) -> Result<(), ()> {
    if ev.sequence <= sub.last_sent_seq {
        return Ok(());
    }
    if sub.omit_idle_subagents
        && ev.aggregate_kind == ShellAggregateKind::Conversation
        && (ev.is_subagent_created
            || ev.event_type == "conversation.run_started"
            || ev.event_type == "conversation.subagent_updated")
    {
        let all_rows = state.backend.all_shell_conversation_rows().await;
        let ancestors =
            wakeup_ancestor_backfill(&ev.aggregate_id, &all_rows, &sub.known_client_ids);
        if !ancestors.is_empty() {
            for row in &ancestors {
                sub.known_client_ids.insert(row.id.clone());
            }
            send_possibly_chunked_value(
                socket,
                &json!({
                    "type": "shell_ancestor_backfill",
                    "wokenConversationId": ev.aggregate_id,
                    "sequence": ev.sequence,
                    "ancestors": ancestors,
                }),
                sub.chunk_bytes,
            )
            .await?;
        }
        sub.known_client_ids.insert(ev.aggregate_id.clone());
    }

    sub.last_sent_seq = ev.sequence;
    send_possibly_chunked_value(
        socket,
        &json!({
            "type": "shell_event",
            "sequence": ev.sequence,
            "event": ev,
        }),
        sub.chunk_bytes,
    )
    .await
}

#[allow(clippy::too_many_lines)]
async fn relay<B: RemoteBackend>(
    socket: &mut WebSocket,
    state: &Arc<ServerState<B>>,
    session: &AuthenticatedEnvironmentSession,
    mut events: broadcast::Receiver<Arc<ChatProtocolEvent>>,
) -> Result<(), ()> {
    let now_ms = Utc::now().timestamp_millis();
    let desc_svc = state.gateway.kivio_link().descriptor_service();
    let direct_endpoints = desc_svc.resolve_direct_endpoints(state.local_addr).await;
    send_frame(
        socket,
        ServerFrame::Hello {
            protocol_version: PROTOCOL_VERSION,
            session_id: session.session_id,
            server_time: now_ms,
            server_time_ms: now_ms,
            environment_id: desc_svc.environment_id(),
            ack_window: DEFAULT_WS_ACK_WINDOW,
            direct_endpoints,
        },
    )
    .await?;

    let (tx, mut tauri_events) = mpsc::channel(128);
    let overflow = CancellationToken::new();
    let mut listeners = EventSubscriptions::default();
    let mut shell_sub: Option<ShellSubscriptionState> = None;

    loop {
        tokio::select! {
            _ = overflow.cancelled() => return Err(()),
            incoming = socket.recv() => match incoming {
                Some(Ok(Message::Text(text))) => {
                    let parsed: Value = serde_json::from_str(&text).map_err(|_| ())?;

                    // 1. `_tag`-dispatched frames (`Ping` / `ServerProbe` / `SubscribeShell` / `ShellAck`)
                    if let Some(tag) = parsed.get("_tag").and_then(Value::as_str) {
                        match tag {
                            "Ping" => {
                                let ts_ms = Utc::now().timestamp_millis();
                                send_json_value(socket, &json!({
                                    "_tag": "Pong",
                                    "serverTimeMs": ts_ms,
                                })).await?;
                                continue;
                            }
                            "ServerProbe" => {
                                let ts_ms = Utc::now().timestamp_millis();
                                let probe_id = parsed
                                    .get("probeId")
                                    .or_else(|| parsed.get("id"))
                                    .cloned()
                                    .unwrap_or(Value::Null);
                                send_json_value(socket, &json!({
                                    "type": "probe_ack",
                                    "_tag": "ServerProbeAck",
                                    "probeId": probe_id,
                                    "id": probe_id,
                                    "serverTimeMs": ts_ms,
                                })).await?;
                                continue;
                            }
                            "ShellAck" => {
                                if let (Some(sub), Some(seq)) = (
                                    shell_sub.as_mut(),
                                    parsed.get("sequence").and_then(Value::as_u64),
                                ) {
                                    sub.last_acked_seq = sub.last_acked_seq.max(seq);
                                    while sub.can_send_more() {
                                        let Some(ev) = sub.pending_queue.pop_front() else {
                                            break;
                                        };
                                        emit_live_shell_event(socket, state, sub, &ev).await?;
                                    }
                                }
                                continue;
                            }
                            _ => {}
                        }
                    }

                    // 2. `type`-dispatched frames
                    let Some(frame_type) = parsed.get("type").and_then(Value::as_str) else {
                        return Err(());
                    };
                    match frame_type {
                        "ping" => {
                            let ts = parsed.get("ts").cloned().ok_or(())?;
                            send_frame(socket, ServerFrame::Pong { ts }).await?;
                        }
                        "probe" => {
                            let ts_ms = Utc::now().timestamp_millis();
                            let probe_id = parsed
                                .get("probeId")
                                .or_else(|| parsed.get("id"))
                                .cloned()
                                .unwrap_or(Value::Null);
                            send_json_value(socket, &json!({
                                "type": "probe_ack",
                                "_tag": "ServerProbeAck",
                                "probeId": probe_id,
                                "id": probe_id,
                                "serverTimeMs": ts_ms,
                            })).await?;
                        }
                        "listen" => {
                            let event = parsed.get("event").and_then(Value::as_str).ok_or(())?.to_owned();
                            if event_allowed(&event) && listeners.0.len() < 128 && !listeners.0.contains_key(&event) {
                                let name = event.clone();
                                let tx = tx.clone();
                                let overflow = overflow.clone();
                                let stop = state.backend.listen(&event, Box::new(move |payload| {
                                    if tx.try_send((name.clone(), payload)).is_err() {
                                        overflow.cancel();
                                    }
                                }));
                                listeners.0.insert(event, stop);
                            }
                        }
                        "unlisten" => {
                            let event = parsed.get("event").and_then(Value::as_str).ok_or(())?;
                            listeners.remove(event);
                        }
                        "subscribe_shell" => {
                            let resume_from = parsed
                                .get("resumeFrom")
                                .or_else(|| parsed.get("afterSequence"))
                                .and_then(Value::as_u64);
                            let omit_idle = parsed
                                .get("omitIdleSubagents")
                                .and_then(Value::as_bool)
                                .unwrap_or(true);
                            let omit_older = parsed
                                .get("omitOlderSettled")
                                .and_then(Value::as_bool)
                                .unwrap_or(true);
                            let ack_window = parsed
                                .get("ackWindow")
                                .and_then(Value::as_u64)
                                .map_or(DEFAULT_WS_ACK_WINDOW, |w| (w as u32).clamp(1, 256));
                            let chunk_bytes = parsed
                                .get("chunkBytes")
                                .and_then(Value::as_u64)
                                .map(|b| b as usize);

                            let shell = state.gateway.kivio_link().shell();
                            let live_rx = shell.subscribe_live();
                            let mut known_ids = HashSet::new();
                            let synced_seq;

                            match resume_from {
                                None => {
                                    let head = shell.latest_sequence();
                                    let snap = state
                                        .backend
                                        .build_shell_snapshot(head, omit_idle, omit_older)
                                        .await
                                        .map_err(|_| ())?;
                                    for row in &snap.threads {
                                        known_ids.insert(row.id.clone());
                                    }
                                    synced_seq = snap.snapshot_sequence;
                                    send_possibly_chunked_value(
                                        socket,
                                        &json!({
                                            "type": "shell_snapshot",
                                            "mode": "snapshot",
                                            "sequence": synced_seq,
                                            "snapshot": snap,
                                        }),
                                        chunk_bytes,
                                    )
                                    .await?;
                                }
                                Some(after) => {
                                    match shell.plan_shell_resume(after).map_err(|_| ())? {
                                        PlannedShellResume::Events {
                                            sequence,
                                            through_sequence,
                                            items,
                                        } => {
                                            for r in state.backend.all_shell_conversation_rows().await {
                                                if !r.is_subagent || r.is_running {
                                                    known_ids.insert(r.id);
                                                }
                                            }
                                            synced_seq = through_sequence;
                                            send_possibly_chunked_value(
                                                socket,
                                                &json!({
                                                    "type": "shell_events",
                                                    "mode": "events",
                                                    "sequence": sequence,
                                                    "throughSequence": through_sequence,
                                                    "events": items,
                                                }),
                                                chunk_bytes,
                                            )
                                            .await?;
                                        }
                                        PlannedShellResume::Changes {
                                            sequence,
                                            through_sequence,
                                            changes,
                                        } => {
                                            let rows = state
                                                .backend
                                                .resolve_shell_change_rows(changes.clone())
                                                .await;
                                            for r in state.backend.all_shell_conversation_rows().await {
                                                if !r.is_subagent || r.is_running {
                                                    known_ids.insert(r.id);
                                                }
                                            }
                                            synced_seq = through_sequence;
                                            send_possibly_chunked_value(
                                                socket,
                                                &json!({
                                                    "type": "shell_changes",
                                                    "mode": "changes",
                                                    "sequence": sequence,
                                                    "throughSequence": through_sequence,
                                                    "changes": changes,
                                                    "rows": rows,
                                                }),
                                                chunk_bytes,
                                            )
                                            .await?;
                                        }
                                        PlannedShellResume::Snapshot { sequence } => {
                                            let snap = state
                                                .backend
                                                .build_shell_snapshot(sequence, omit_idle, omit_older)
                                                .await
                                                .map_err(|_| ())?;
                                            for row in &snap.threads {
                                                known_ids.insert(row.id.clone());
                                            }
                                            synced_seq = snap.snapshot_sequence;
                                            send_possibly_chunked_value(
                                                socket,
                                                &json!({
                                                    "type": "shell_snapshot",
                                                    "mode": "snapshot",
                                                    "sequence": synced_seq,
                                                    "snapshot": snap,
                                                }),
                                                chunk_bytes,
                                            )
                                            .await?;
                                        }
                                    }
                                }
                            }

                            shell_sub = Some(ShellSubscriptionState {
                                rx: live_rx,
                                omit_idle_subagents: omit_idle,
                                known_client_ids: known_ids,
                                last_sent_seq: synced_seq,
                                last_acked_seq: synced_seq,
                                ack_window,
                                chunk_bytes,
                                pending_queue: VecDeque::new(),
                            });
                        }
                        "unsubscribe_shell" => {
                            shell_sub = None;
                        }
                        "shell_ack" => {
                            if let (Some(sub), Some(seq)) = (
                                shell_sub.as_mut(),
                                parsed.get("sequence").and_then(Value::as_u64),
                            ) {
                                sub.last_acked_seq = sub.last_acked_seq.max(seq);
                                while sub.can_send_more() {
                                    let Some(ev) = sub.pending_queue.pop_front() else {
                                        break;
                                    };
                                    emit_live_shell_event(socket, state, sub, &ev).await?;
                                }
                            }
                        }
                        "rpc" => {
                            let id = parsed.get("id").cloned().unwrap_or(Value::Null);
                            let cmd = parsed.get("cmd").and_then(Value::as_str).ok_or(())?.to_owned();
                            let args = parsed
                                .get("args")
                                .and_then(Value::as_object)
                                .cloned()
                                .unwrap_or_default();
                            let command_id = parsed
                                .get("commandId")
                                .or_else(|| parsed.get("command_id"))
                                .and_then(Value::as_str)
                                .map(str::to_owned);

                            match execute_rpc_with_receipts(state, session, cmd, args, command_id).await {
                                Ok((body, seq, deduplicated)) => {
                                    let val = match body {
                                        InvokeResponseBody::Json(text) => {
                                            serde_json::from_str::<Value>(&text).unwrap_or(Value::String(text))
                                        }
                                        InvokeResponseBody::Raw(bytes) => {
                                            use base64::{engine::general_purpose::STANDARD, Engine as _};
                                            json!({ "__rawBase64": STANDARD.encode(bytes) })
                                        }
                                    };
                                    send_json_value(
                                        socket,
                                        &json!({
                                            "type": "rpc_result",
                                            "id": id,
                                            "ok": true,
                                            "result": val,
                                            "sequence": seq,
                                            "deduplicated": deduplicated,
                                        }),
                                    )
                                    .await?;
                                }
                                Err(api_err) => {
                                    send_json_value(
                                        socket,
                                        &json!({
                                            "type": "rpc_result",
                                            "id": id,
                                            "ok": false,
                                            "status": api_err.0.as_u16(),
                                            "error": api_err.1,
                                        }),
                                    )
                                    .await?;
                                }
                            }
                        }
                        _ => return Err(()),
                    }
                }
                Some(Ok(Message::Ping(_) | Message::Pong(_))) => {}
                _ => return Ok(()),
            },
            Some((event, payload)) = tauri_events.recv() => {
                if listeners.0.contains_key(&event) {
                    send_frame(socket, ServerFrame::TauriEvent { event: &event, payload }).await?;
                }
            }
            shell_item = async {
                match shell_sub.as_mut() {
                    Some(sub) => sub.rx.recv().await,
                    None => std::future::pending().await,
                }
            } => {
                let ev = shell_item.map_err(|_| ())?;
                if let Some(sub) = shell_sub.as_mut() {
                    if ev.sequence > sub.last_sent_seq {
                        if sub.can_send_more() {
                            emit_live_shell_event(socket, state, sub, &ev).await?;
                        } else {
                            if sub.pending_queue.len() >= 1024 {
                                return Err(());
                            }
                            sub.pending_queue.push_back(ev);
                        }
                    }
                }
            }
            event = events.recv() => {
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
    if matches!(
        relative.split('/').next(),
        Some("api" | "ws" | "oauth" | "peer" | "hooks")
    ) {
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
    for root in ROOTS {
        let Ok(canon_root) = tokio::fs::canonicalize(project.join(root)).await else {
            continue;
        };
        if let Ok(rel_within_root) = target.strip_prefix(&canon_root) {
            return !rel_within_root.components().any(|part| {
                let name = part.as_os_str().to_string_lossy();
                name.starts_with('.') && name != ".vite"
            });
        }
    }
    false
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
    Ok(upgrade
        .protocols(["vite-hmr"])
        .max_message_size(MAX_WS_BYTES)
        .on_upgrade(move |mut socket| async move {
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
        async fn rpc(
            &self,
            cmd: String,
            args: Value,
            _is_local_admin: bool,
        ) -> ApiResult<InvokeResponseBody> {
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
            "kivio_link/auth_state.json",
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
