use axum::extract::State;
use axum::http::{header, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use kivio_link_proto::OAuthProviderStatus;
use serde::Serialize;
use std::sync::Arc;

use crate::routes::AppState;

const CONSOLE_HTML_TEMPLATE: &str = include_str!("console_ui.html");

const CONSOLE_CSP: &str = concat!(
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
struct ConsoleBootPayload<'a> {
    ok: bool,
    service: &'a str,
    version: &'a str,
    started_at: &'a str,
    uptime_seconds: u64,
    server_time_ms: i64,
    path_prefix: &'a str,
    relay_issuer: &'a str,
    cloud_mint_public_key: &'a str,
    cloud_mint_key_thumbprint: &'a str,
    active_tunnels: usize,
    password_auth_enabled: bool,
    oauth_providers: &'a [OAuthProviderStatus],
}

/// Renders the self-contained Kivio Link Status & Web Console HTML with redacted public bootstrap JSON.
pub fn render_console_html(state: &AppState) -> String {
    let status = state.status_snapshot();
    let boot = ConsoleBootPayload {
        ok: status.ok,
        service: &status.service,
        version: &status.version,
        started_at: &status.started_at,
        uptime_seconds: status.uptime_seconds,
        server_time_ms: status.server_time_ms,
        path_prefix: &state.config.public_url.path_prefix,
        relay_issuer: &status.relay_issuer,
        cloud_mint_public_key: &status.cloud_mint_public_key,
        cloud_mint_key_thumbprint: &status.cloud_mint_key_thumbprint,
        active_tunnels: status.active_tunnels,
        password_auth_enabled: status.password_auth_enabled,
        oauth_providers: &status.oauth_providers,
    };
    let raw_json = serde_json::to_string(&boot).unwrap_or_else(|_| "{}".to_string());
    // Escape `</` so closing script tags can never break out of `<script type="application/json">`.
    let safe_json = raw_json.replace("</", "<\\/");
    CONSOLE_HTML_TEMPLATE.replace("__KIVIO_LINK_BOOT_JSON__", &safe_json)
}

pub async fn handle_console_page(State(state): State<Arc<AppState>>) -> Response {
    let html = render_console_html(&state);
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
        HeaderValue::from_static(CONSOLE_CSP),
    );
    resp
}
