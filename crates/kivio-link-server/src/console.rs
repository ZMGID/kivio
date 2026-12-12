use axum::extract::{ConnectInfo, Request, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use kivio_link_proto::{OAuthProviderStatus, RelayStatusResponse};
use serde::Serialize;
use std::net::SocketAddr;
use std::sync::Arc;

use crate::crypto::now_epoch_secs;
use crate::db::AdminUserSummary;
use crate::error::ApiError;
use crate::routes::AppState;

const DEVICE_AUTH_HTML_TEMPLATE: &str = include_str!("device_auth_ui.html");
const ADMIN_HTML_TEMPLATE: &str = include_str!("admin_ui.html");

const STRICT_HTML_CSP: &str = concat!(
    "default-src 'none'; ",
    "script-src 'unsafe-inline'; ",
    "style-src 'unsafe-inline'; ",
    "img-src 'self' data:; ",
    "font-src 'self' data:; ",
    "connect-src 'self'; ",
    "form-action 'self'; ",
    "frame-ancestors 'none'; ",
    "base-uri 'none'; ",
    "object-src 'none'"
);

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct DeviceBootPayload<'a> {
    path_prefix: &'a str,
    oauth_providers: &'a [OAuthProviderStatus],
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct AdminBootPayload<'a> {
    path_prefix: &'a str,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AdminEnvironmentView {
    pub environment_id: String,
    pub label: String,
    pub owner_email: String,
    pub online: bool,
    pub ready_at: Option<String>,
    pub disconnected_at: Option<String>,
    pub updated_at: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AdminOverviewResponse {
    pub status: RelayStatusResponse,
    pub total_users: i64,
    pub active_sessions: i64,
    pub total_linked_environments: i64,
    pub pending_host_requests: i64,
    pub users: Vec<AdminUserSummary>,
    pub environments: Vec<AdminEnvironmentView>,
}

fn html_response_no_store(html: String) -> Response {
    let mut resp = (StatusCode::OK, html).into_response();
    let headers = resp.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/html; charset=utf-8"),
    );
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    headers.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(STRICT_HTML_CSP),
    );
    resp
}

/// Enforces that the operator admin console and overview API are strictly reachable ONLY on direct
/// local loopback (`127.0.0.1` / `::1`, e.g. via SSH local port forwarding) and never through a
/// reverse proxy (`Forwarded`, `X-Forwarded-*`, `X-Real-IP` headers) or non-loopback network interface.
/// Returns `404 Not Found` on external requests so the admin endpoint is never exposed publicly.
fn ensure_private_loopback_admin(
    headers: &HeaderMap,
    peer_addr: Option<SocketAddr>,
) -> Result<(), ApiError> {
    const PROXY_HEADERS: &[&str] = &[
        "forwarded",
        "x-forwarded-for",
        "x-forwarded-host",
        "x-forwarded-proto",
        "x-real-ip",
        "cf-connecting-ip",
    ];
    for name in PROXY_HEADERS {
        if headers.contains_key(*name) {
            return Err(ApiError::not_found("not_found", "Not found."));
        }
    }
    if let Some(addr) = peer_addr {
        if !addr.ip().is_loopback() {
            return Err(ApiError::not_found("not_found", "Not found."));
        }
    }
    Ok(())
}

/// Serves the minimal client device-login confirmation card (`/device?user_code=...`).
/// Exposes zero server metrics, zero active tunnel counts, zero Ed25519 keys, and zero admin console.
pub async fn handle_device_auth_page(State(state): State<Arc<AppState>>) -> Response {
    let providers = state.config.oauth_provider_statuses();
    let boot = DeviceBootPayload {
        path_prefix: &state.config.public_url.path_prefix,
        oauth_providers: &providers,
    };
    let raw_json = serde_json::to_string(&boot).unwrap_or_else(|_| "{}".to_string());
    let safe_json = raw_json.replace("</", "<\\/");
    let html = DEVICE_AUTH_HTML_TEMPLATE.replace("__KIVIO_DEVICE_BOOT_JSON__", &safe_json);
    html_response_no_store(html)
}

/// Serves the private loopback-only operator admin dashboard (`GET /admin`).
pub async fn handle_admin_page(
    State(state): State<Arc<AppState>>,
    req: Request,
) -> Result<Response, ApiError> {
    let peer = req
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|ci| ci.0);
    ensure_private_loopback_admin(req.headers(), peer)?;

    let boot = AdminBootPayload {
        path_prefix: &state.config.public_url.path_prefix,
    };
    let raw_json = serde_json::to_string(&boot).unwrap_or_else(|_| "{}".to_string());
    let safe_json = raw_json.replace("</", "<\\/");
    let html = ADMIN_HTML_TEMPLATE.replace("__KIVIO_ADMIN_BOOT_JSON__", &safe_json);
    Ok(html_response_no_store(html))
}

/// Returns live operational metrics for the private loopback-only operator admin dashboard (`GET /api/v1/admin/overview`).
pub async fn handle_admin_overview(
    State(state): State<Arc<AppState>>,
    req: Request,
) -> Result<Json<AdminOverviewResponse>, ApiError> {
    let peer = req
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|ci| ci.0);
    ensure_private_loopback_admin(req.headers(), peer)?;

    let db_stats = state
        .db
        .query_admin_stats(now_epoch_secs())
        .map_err(ApiError::internal)?;
    let online_ids = state.tunnel_hub.active_environment_ids();
    let environments = db_stats
        .environments
        .into_iter()
        .map(|e| AdminEnvironmentView {
            online: online_ids.contains(&e.environment_id),
            environment_id: e.environment_id,
            label: e.label,
            owner_email: e.owner_email,
            ready_at: e.ready_at,
            disconnected_at: e.disconnected_at,
            updated_at: e.updated_at,
        })
        .collect();

    Ok(Json(AdminOverviewResponse {
        status: state.status_snapshot(),
        total_users: db_stats.total_users,
        active_sessions: db_stats.active_sessions,
        total_linked_environments: db_stats.total_linked_environments,
        pending_host_requests: db_stats.pending_host_requests,
        users: db_stats.users,
        environments,
    }))
}
