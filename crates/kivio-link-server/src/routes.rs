use axum::body::Body;
use axum::extract::ws::WebSocketUpgrade;
use axum::extract::{FromRequestParts, Path, Query, Request, State};
use axum::http::{header, HeaderMap, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, delete, get, post};
use axum::{Json, Router};
use base64::Engine;
use bytes::Bytes;
use kivio_link_proto::*;
use parking_lot::Mutex;
use serde::Deserialize;
use std::collections::HashSet;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tower_http::cors::{Any, CorsLayer};
use url::Url;
use uuid::Uuid;

use crate::config::ServerConfig;
use crate::crypto::{future_iso_secs, now_epoch_ms, now_epoch_secs, now_iso};
use crate::db::{
    AuthenticatedUserSession, DevicePollOutcome, HostRequestCreateOutcome, LinkDatabase,
    VerifiedEnvironmentCredential,
};
use crate::error::ApiError;
use crate::signer::CloudMintSigner;
use crate::tunnel_hub::{
    bridge_client_websocket_over_tunnel, forward_streaming_http_over_tunnel,
    is_hop_by_hop_header, InboundStreamEvent, TunnelDispatchError, TunnelHub,
};

pub struct AppState {
    pub config: ServerConfig,
    pub signer: CloudMintSigner,
    pub db: LinkDatabase,
    pub tunnel_hub: TunnelHub,
    pub http_client: reqwest::Client,
    started_at: String,
    started_instant: Instant,
    draining_hook_envs: Mutex<HashSet<String>>,
}

fn build_oauth_http_client() -> reqwest::Client {
    crate::config::ensure_rustls_crypto_provider();
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let root_store = rustls::RootCertStore {
        roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
    };
    let tls_config = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .expect("rustls safe default protocol versions")
        .with_root_certificates(root_store)
        .with_no_client_auth();
    reqwest::Client::builder()
        .tls_backend_preconfigured(tls_config)
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(15))
        .connect_timeout(Duration::from_secs(10))
        .build()
        .expect("build pure-rustls OAuth HTTP client")
}

impl AppState {
    pub fn new(config: ServerConfig, signer: CloudMintSigner, db: LinkDatabase) -> Arc<Self> {
        Arc::new(Self {
            config,
            signer,
            db,
            tunnel_hub: TunnelHub::new(),
            http_client: build_oauth_http_client(),
            started_at: now_iso(),
            started_instant: Instant::now(),
            draining_hook_envs: Mutex::new(HashSet::new()),
        })
    }

    /// Builds a strictly redacted public status snapshot (zero emails, zero environment IDs, zero PII).
    pub fn status_snapshot(&self) -> RelayStatusResponse {
        RelayStatusResponse {
            ok: true,
            service: "kivio-link".to_string(),
            version: env!("CARGO_PKG_VERSION").to_string(),
            started_at: self.started_at.clone(),
            uptime_seconds: self.started_instant.elapsed().as_secs(),
            server_time_ms: now_epoch_ms(),
            relay_issuer: self.config.public_url.relay_issuer.clone(),
            cloud_mint_public_key: self.signer.public_key_pem().to_string(),
            cloud_mint_key_thumbprint: self.signer.keypair().thumbprint().to_string(),
            active_tunnels: self.tunnel_hub.active_count(),
            password_auth_enabled: self.config.allow_password_auth,
            oauth_providers: self.config.oauth_provider_statuses(),
        }
    }
}

pub fn build_router(state: Arc<AppState>) -> Router {
    let prefix = state.config.public_url.path_prefix.clone();
    let base = core_routes(Arc::clone(&state));
    let router = if prefix.is_empty() {
        base
    } else {
        base.nest(&prefix, core_routes(Arc::clone(&state)))
    };

    let cors = CorsLayer::new()
        .allow_origin(Any)
        .allow_methods(Any)
        .allow_headers(Any)
        .expose_headers([
            header::HeaderName::from_static("x-kivio-server-time-ms"),
            header::HeaderName::from_static("x-kivio-link-expires-at"),
            header::HeaderName::from_static("x-kivio-command-sequence"),
            header::HeaderName::from_static("x-kivio-command-deduplicated"),
            header::HeaderName::from_static("x-kivio-tunnel-port-refused"),
        ]);

    router.layer(cors)
}

fn core_routes(state: Arc<AppState>) -> Router {
    Router::new()
        // Minimal client device-login confirmation card (zero server metrics, zero public console)
        .route("/device", get(crate::console::handle_device_auth_page))
        .route("/device/", get(crate::console::handle_device_auth_page))
        .route(
            "/oauth/device/verify",
            get(crate::console::handle_device_auth_page),
        )
        .route(
            "/oauth/device/verify/",
            get(crate::console::handle_device_auth_page),
        )
        // Private loopback-only Operator Admin Dashboard (strictly 404 when reverse-proxied)
        .route("/admin", get(crate::console::handle_admin_page))
        .route("/admin/", get(crate::console::handle_admin_page))
        .route(
            "/api/v1/admin/overview",
            get(crate::console::handle_admin_overview),
        )
        .route("/api/v1/health", get(handle_health))
        .route("/api/v1/status", get(handle_status))
        // Account & OAuth CLI / Device / PKCE / Google & GitHub OAuth 2.0 auth
        .route("/api/v1/auth/providers", get(handle_auth_providers))
        .route("/api/v1/auth/google/start", get(handle_google_oauth_start))
        .route(
            "/api/v1/auth/google/callback",
            get(handle_google_oauth_callback),
        )
        .route("/api/v1/auth/github/start", get(handle_github_oauth_start))
        .route(
            "/api/v1/auth/github/callback",
            get(handle_github_oauth_callback),
        )
        .route("/api/v1/auth/exchange", post(handle_oauth_exchange))
        .route("/api/v1/auth/register", post(handle_register))
        .route("/api/v1/auth/login", post(handle_login))
        .route("/api/v1/auth/me", get(handle_me))
        .route("/api/v1/auth/pkce/authorize", post(handle_pkce_authorize))
        .route("/oauth/authorize", post(handle_pkce_authorize))
        .route("/oauth/device", post(handle_oauth_device))
        .route("/oauth/device/approve", post(handle_oauth_device_approve))
        .route("/oauth/token", post(handle_oauth_token))
        // Environment link, discovery & DPoP bootstrap broker
        .route(
            "/api/v1/environments/link-challenge",
            post(handle_link_challenge),
        )
        .route("/api/v1/environments/link", post(handle_environment_link))
        .route("/api/v1/environments", get(handle_list_environments))
        .route(
            "/api/v1/environments/{environment_id}",
            delete(handle_unlink_environment),
        )
        .route(
            "/api/v1/environments/{environment_id}/preferences",
            post(handle_environment_preferences),
        )
        .route(
            "/api/v1/environments/{environment_id}/connect",
            post(handle_environment_connect),
        )
        .route(
            "/api/v1/environments/{environment_id}/hooks/wake",
            post(handle_wake_hooks),
        )
        // Unattended host requests (`kivio link --for <email>`)
        .route(
            "/api/v1/host-requests",
            get(handle_list_host_requests).post(handle_post_host_requests),
        )
        .route("/api/v1/host-requests/{id}", get(handle_get_host_request))
        .route(
            "/api/v1/host-requests/{id}/poll",
            post(handle_poll_host_request),
        )
        .route(
            "/api/v1/host-requests/{id}/cancel",
            post(handle_cancel_host_request),
        )
        .route(
            "/api/v1/host-requests/{id}/approve",
            post(handle_approve_host_request),
        )
        .route(
            "/api/v1/host-requests/{id}/reject",
            post(handle_reject_host_request),
        )
        .route(
            "/api/v1/host-requests/{id}/link",
            post(handle_claim_host_request),
        )
        .route(
            "/api/v1/host-requests/{id}/claim",
            post(handle_claim_host_request),
        )
        // Outbound multiplexed reverse tunnel hub & forwarding data plane
        .route("/api/v1/tunnel/connect", get(handle_tunnel_connect))
        .route("/t/{environment_id}", any(handle_tunnel_proxy_root))
        .route(
            "/t/{environment_id}/{*path}",
            any(handle_tunnel_proxy_subpath),
        )
        // Redacted activity & webhooks
        .route("/api/v1/activity/publish", post(handle_activity_publish))
        .route("/api/v1/activity", get(handle_activity_list))
        .route(
            "/hooks/{environment_id}/{hook_id}",
            any(handle_webhook_root),
        )
        .route(
            "/hooks/{environment_id}/{hook_id}/{*rest}",
            any(handle_webhook_subpath),
        )
        .with_state(state)
}

// ---------------------------------------------------------------------------
// Auth & DPoP Helpers
// ---------------------------------------------------------------------------

fn extract_auth_scheme_and_token(headers: &HeaderMap) -> Option<(&str, &str)> {
    let raw = headers.get(header::AUTHORIZATION)?.to_str().ok()?.trim();
    let (scheme, rest) = raw.split_once(' ')?;
    let tok = rest.trim();
    if tok.is_empty() {
        return None;
    }
    Some((scheme, tok))
}

fn authenticate_user(
    state: &AppState,
    headers: &HeaderMap,
    method: &str,
    canonical_route_path: &str,
) -> Result<(AuthenticatedUserSession, String, Option<VerifiedDpopProof>), ApiError> {
    let Some((scheme, raw_token)) = extract_auth_scheme_and_token(headers) else {
        return Err(ApiError::unauthorized(
            "missing_bearer",
            "Missing Authorization header.",
        ));
    };
    let is_bearer = scheme.eq_ignore_ascii_case("Bearer");
    let is_dpop_scheme = scheme.eq_ignore_ascii_case("DPoP");
    if !is_bearer && !is_dpop_scheme {
        return Err(ApiError::unauthorized(
            "invalid_bearer",
            "Unsupported Authorization scheme.",
        ));
    }

    let now = now_epoch_secs();
    let session = state
        .db
        .verify_access_token(raw_token, now)
        .map_err(ApiError::internal)?
        .ok_or_else(|| {
            ApiError::unauthorized("invalid_bearer", "Invalid or expired access token.")
        })?;

    let dpop_header = headers.get("dpop").and_then(|v| v.to_str().ok());
    let must_verify_dpop =
        is_dpop_scheme || session.dpop_thumbprint.is_some() || dpop_header.is_some();

    let verified_dpop = if must_verify_dpop {
        let expected_htu = state.config.public_url.expected_dpop_htu(canonical_route_path);
        let mut input = DpopVerifyInput::new(dpop_header, method, &expected_htu, now);
        if let Some(bound_jkt) = session.dpop_thumbprint.as_deref() {
            input.expected_thumbprint = Some(bound_jkt);
        }
        // Validate `ath` when bound to a DPoP token or when client included `ath` in the proof.
        let proof_has_ath = dpop_header.is_some_and(|raw_jwt| {
            raw_jwt
                .split('.')
                .nth(1)
                .and_then(|p| {
                    base64::engine::general_purpose::URL_SAFE_NO_PAD
                        .decode(p)
                        .ok()
                })
                .and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok())
                .is_some_and(|v| v.get("ath").is_some())
        });
        if is_dpop_scheme || session.dpop_thumbprint.is_some() || proof_has_ath {
            input.expected_access_token = Some(raw_token);
        }
        let verified = verify_dpop_proof(&input).map_err(ApiError::dpop_error)?;
        let replay_exp = verified.iat + DPOP_MAX_CLOCK_SKEW_SECONDS + 1;
        let fresh = state
            .db
            .consume_proof_jti(&verified.thumbprint, &verified.jti, verified.iat, replay_exp)
            .map_err(ApiError::internal)?;
        if !fresh {
            return Err(ApiError::dpop_replay());
        }
        Some(verified)
    } else {
        None
    };

    Ok((session, raw_token.to_string(), verified_dpop))
}

fn verify_optional_dpop_on_token_endpoint(
    state: &AppState,
    headers: &HeaderMap,
    canonical_route_path: &str,
    expected_access_token: Option<&str>,
) -> Result<Option<VerifiedDpopProof>, ApiError> {
    let Some(raw_dpop) = headers.get("dpop").and_then(|v| v.to_str().ok()) else {
        return Ok(None);
    };
    if raw_dpop.trim().is_empty() {
        return Ok(None);
    }
    let now = now_epoch_secs();
    let expected_htu = state.config.public_url.expected_dpop_htu(canonical_route_path);
    let mut input = DpopVerifyInput::new(Some(raw_dpop), "POST", &expected_htu, now);
    input.expected_access_token = expected_access_token;
    let verified = verify_dpop_proof(&input).map_err(ApiError::dpop_error)?;
    let replay_exp = verified.iat + DPOP_MAX_CLOCK_SKEW_SECONDS + 1;
    let fresh = state
        .db
        .consume_proof_jti(&verified.thumbprint, &verified.jti, verified.iat, replay_exp)
        .map_err(ApiError::internal)?;
    if !fresh {
        return Err(ApiError::dpop_replay());
    }
    Ok(Some(verified))
}

fn authenticate_environment_bearer(
    state: &AppState,
    headers: &HeaderMap,
) -> Result<VerifiedEnvironmentCredential, ApiError> {
    let Some((scheme, raw_token)) = extract_auth_scheme_and_token(headers) else {
        return Err(ApiError::unauthorized(
            "missing_bearer",
            "Missing environment Bearer credential.",
        ));
    };
    if !scheme.eq_ignore_ascii_case("Bearer") {
        return Err(ApiError::unauthorized(
            "invalid_bearer",
            "Expected Bearer environment credential.",
        ));
    }
    state
        .db
        .verify_environment_credential(raw_token)
        .map_err(ApiError::internal)?
        .ok_or_else(|| {
            ApiError::unauthorized(
                "invalid_bearer",
                "Invalid or revoked environment credential.",
            )
        })
}

fn decode_json_or_form<T: serde::de::DeserializeOwned>(
    headers: &HeaderMap,
    body: &[u8],
) -> Result<T, ApiError> {
    if body.is_empty() {
        return serde_json::from_slice(b"{}")
            .map_err(|e| ApiError::bad_request("invalid_request", e.to_string()));
    }
    let content_type = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    if content_type.contains("application/x-www-form-urlencoded") {
        let pairs: Vec<(String, String)> = url::form_urlencoded::parse(body)
            .into_owned()
            .collect();
        let mut map = serde_json::Map::new();
        for (k, v) in pairs {
            map.insert(k, serde_json::Value::String(v));
        }
        serde_json::from_value(serde_json::Value::Object(map))
            .map_err(|e| ApiError::bad_request("invalid_request", e.to_string()))
    } else {
        serde_json::from_slice(body)
            .map_err(|e| ApiError::bad_request("invalid_request", e.to_string()))
    }
}

// ---------------------------------------------------------------------------
// 1. Health & Redacted Public Status
// ---------------------------------------------------------------------------

async fn handle_health(State(state): State<Arc<AppState>>) -> Json<HealthResponse> {
    Json(HealthResponse {
        ok: true,
        version: env!("CARGO_PKG_VERSION").to_string(),
        relay_issuer: state.config.public_url.relay_issuer.clone(),
        cloud_mint_public_key: state.signer.public_key_pem().to_string(),
    })
}

async fn handle_status(State(state): State<Arc<AppState>>) -> Response {
    let snapshot = state.status_snapshot();
    let server_time = snapshot.server_time_ms.to_string();
    let mut resp = Json(snapshot).into_response();
    resp.headers_mut().insert(
        header::CACHE_CONTROL,
        header::HeaderValue::from_static("no-store"),
    );
    if let Ok(hv) = header::HeaderValue::from_str(&server_time) {
        resp.headers_mut().insert(
            header::HeaderName::from_static("x-kivio-server-time-ms"),
            hv,
        );
    }
    resp
}

// ---------------------------------------------------------------------------
// 2. Account, Google/GitHub OAuth 2.0 & CLI OAuth (Device Grant, PKCE, Token)
// ---------------------------------------------------------------------------

const OAUTH_USER_AGENT: &str = "kivio-link-server";
const OAUTH_STATE_TTL_SECS: i64 = 600;
const OAUTH_EXCHANGE_CODE_TTL_SECS: i64 = 60;
const DEFAULT_SESSION_SCOPE: &str = "environment:connect environment:status";
const DEFAULT_CONSOLE_SESSION_TTL_SECS: i64 = 7 * 24 * 3600;

#[derive(Debug, Default, Deserialize)]
struct OAuthStartQuery {
    #[serde(default)]
    user_code: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
struct OAuthCallbackQuery {
    #[serde(default)]
    code: Option<String>,
    #[serde(default)]
    state: Option<String>,
    #[serde(default)]
    error: Option<String>,
}

#[derive(Debug, Deserialize)]
struct ProviderTokenExchangePayload {
    #[serde(default)]
    access_token: Option<String>,
    #[serde(default)]
    error: Option<String>,
    #[serde(default)]
    error_description: Option<String>,
}

#[derive(Debug, Deserialize)]
struct GoogleUserInfoPayload {
    sub: String,
    #[serde(default)]
    email: Option<String>,
    #[serde(default)]
    email_verified: Option<bool>,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    picture: Option<String>,
}

#[derive(Debug, Deserialize)]
struct GitHubUserProfilePayload {
    id: serde_json::Value,
    login: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    avatar_url: Option<String>,
}

#[derive(Debug, Deserialize)]
struct GitHubUserEmailEntry {
    email: String,
    #[serde(default)]
    verified: bool,
    #[serde(default)]
    primary: bool,
}

fn redirect_no_store(target_url: &str) -> Result<Response, ApiError> {
    let loc = header::HeaderValue::from_str(target_url)
        .map_err(|e| ApiError::internal(format!("invalid redirect location: {e}")))?;
    let mut resp = StatusCode::FOUND.into_response();
    let headers = resp.headers_mut();
    headers.insert(header::LOCATION, loc);
    headers.insert(
        header::CACHE_CONTROL,
        header::HeaderValue::from_static("no-store"),
    );
    Ok(resp)
}

fn build_device_oauth_redirect(
    relay_issuer: &str,
    user_code: Option<&str>,
    fragment_key: &str,
    fragment_val: &str,
) -> String {
    let base = format!("{}/device", relay_issuer.trim_end_matches('/'));
    let encoded_frag_val: String =
        url::form_urlencoded::byte_serialize(fragment_val.as_bytes()).collect();
    if let Some(code) = crate::db::sanitize_optional_user_code(user_code) {
        let encoded_code: String = url::form_urlencoded::byte_serialize(code.as_bytes()).collect();
        format!("{base}?user_code={encoded_code}#{fragment_key}={encoded_frag_val}")
    } else {
        format!("{base}#{fragment_key}={encoded_frag_val}")
    }
}

fn is_plausible_verified_email(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.len() < 3 || trimmed.contains(char::is_whitespace) {
        return false;
    }
    let Some((local, domain)) = trimmed.split_once('@') else {
        return false;
    };
    !local.is_empty() && domain.contains('.') && !domain.starts_with('.') && !domain.ends_with('.')
}

fn stringify_provider_subject(val: &serde_json::Value) -> Option<String> {
    match val {
        serde_json::Value::Number(n) => Some(n.to_string()),
        serde_json::Value::String(s) if !s.trim().is_empty() => Some(s.trim().to_string()),
        _ => None,
    }
}

async fn handle_auth_providers(State(state): State<Arc<AppState>>) -> Response {
    let payload = AuthProvidersResponse {
        password_auth_enabled: state.config.allow_password_auth,
        oauth_providers: state.config.oauth_provider_statuses(),
    };
    let mut resp = Json(payload).into_response();
    resp.headers_mut().insert(
        header::CACHE_CONTROL,
        header::HeaderValue::from_static("no-store"),
    );
    resp
}

async fn handle_google_oauth_start(
    State(state): State<Arc<AppState>>,
    Query(query): Query<OAuthStartQuery>,
) -> Result<Response, ApiError> {
    let Some(client_id) = state
        .config
        .google_client_id
        .as_deref()
        .filter(|_| state.config.google_oauth_enabled())
    else {
        return Err(ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "oauth_provider_not_configured",
            "oauth_provider_not_configured",
            "Google OAuth is not configured on this server.",
        ));
    };

    let created = state
        .db
        .create_oauth_state("google", query.user_code.as_deref(), OAUTH_STATE_TTL_SECS)
        .map_err(ApiError::internal)?;
    let redirect_uri = format!(
        "{}/api/v1/auth/google/callback",
        state.config.public_url.relay_issuer
    );

    let mut auth_url = Url::parse(&state.config.google_auth_url)
        .map_err(|e| ApiError::internal(format!("invalid google_auth_url: {e}")))?;
    auth_url
        .query_pairs_mut()
        .append_pair("response_type", "code")
        .append_pair("client_id", client_id)
        .append_pair("redirect_uri", &redirect_uri)
        .append_pair("scope", "openid email profile")
        .append_pair("state", &created.state)
        .append_pair("code_challenge", &created.code_challenge)
        .append_pair("code_challenge_method", "S256");

    redirect_no_store(auth_url.as_str())
}

async fn handle_google_oauth_callback(
    State(state): State<Arc<AppState>>,
    Query(query): Query<OAuthCallbackQuery>,
) -> Result<Response, ApiError> {
    let (Some(client_id), Some(client_secret)) = (
        state.config.google_client_id.as_deref(),
        state.config.google_client_secret.as_deref(),
    ) else {
        return Err(ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "oauth_provider_not_configured",
            "oauth_provider_not_configured",
            "Google OAuth is not configured on this server.",
        ));
    };
    if !state.config.google_oauth_enabled() {
        return Err(ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "oauth_provider_not_configured",
            "oauth_provider_not_configured",
            "Google OAuth is not configured on this server.",
        ));
    }

    let raw_state = query
        .state
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| {
            ApiError::bad_request("invalid_oauth_state", "Missing OAuth state parameter.")
        })?;
    let consumed = state
        .db
        .consume_oauth_state("google", raw_state, now_epoch_secs())
        .map_err(ApiError::internal)?
        .ok_or_else(|| {
            ApiError::bad_request(
                "invalid_oauth_state",
                "Invalid, expired, or already consumed OAuth state.",
            )
        })?;

    if let Some(provider_err) = query.error.as_deref().filter(|s| !s.trim().is_empty()) {
        let dest = build_device_oauth_redirect(
            &state.config.public_url.relay_issuer,
            consumed.user_code.as_deref(),
            "oauth_error",
            provider_err,
        );
        return redirect_no_store(&dest);
    }

    let code = query
        .code
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            ApiError::bad_request(
                "missing_oauth_code",
                "Missing OAuth authorization code parameter.",
            )
        })?;

    let redirect_uri = format!(
        "{}/api/v1/auth/google/callback",
        state.config.public_url.relay_issuer
    );
    let token_resp = state
        .http_client
        .post(&state.config.google_token_url)
        .header(header::ACCEPT, "application/json")
        .header(header::USER_AGENT, OAUTH_USER_AGENT)
        .form(&[
            ("grant_type", "authorization_code"),
            ("code", code),
            ("client_id", client_id),
            ("client_secret", client_secret),
            ("redirect_uri", redirect_uri.as_str()),
            ("code_verifier", consumed.code_verifier.as_str()),
        ])
        .send()
        .await
        .map_err(|e| {
            ApiError::new(
                StatusCode::BAD_GATEWAY,
                "oauth_upstream_error",
                "token_exchange_unreachable",
                format!("Failed to reach Google token endpoint: {e}"),
            )
        })?;
    let token_status = token_resp.status();
    let token_payload: ProviderTokenExchangePayload = token_resp.json().await.map_err(|e| {
        ApiError::new(
            StatusCode::BAD_GATEWAY,
            "oauth_upstream_error",
            "invalid_token_response",
            format!("Invalid Google token response: {e}"),
        )
    })?;
    if !token_status.is_success() || token_payload.error.is_some() {
        let detail = token_payload
            .error_description
            .or(token_payload.error)
            .unwrap_or_else(|| format!("Google token exchange failed ({token_status})"));
        let status = if token_status.is_client_error() {
            StatusCode::BAD_REQUEST
        } else {
            StatusCode::BAD_GATEWAY
        };
        return Err(ApiError::new(
            status,
            "oauth_token_exchange_failed",
            "oauth_token_exchange_failed",
            detail,
        ));
    }
    let google_access_token = token_payload
        .access_token
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            ApiError::new(
                StatusCode::BAD_GATEWAY,
                "oauth_token_exchange_failed",
                "missing_access_token",
                "Google token endpoint did not return an access_token.",
            )
        })?;

    let userinfo_resp = state
        .http_client
        .get(&state.config.google_userinfo_url)
        .header(header::ACCEPT, "application/json")
        .header(header::USER_AGENT, OAUTH_USER_AGENT)
        .bearer_auth(google_access_token)
        .send()
        .await
        .map_err(|e| {
            ApiError::new(
                StatusCode::BAD_GATEWAY,
                "oauth_upstream_error",
                "userinfo_unreachable",
                format!("Failed to fetch Google OIDC userinfo: {e}"),
            )
        })?;
    if !userinfo_resp.status().is_success() {
        return Err(ApiError::new(
            StatusCode::BAD_GATEWAY,
            "oauth_userinfo_failed",
            "oauth_userinfo_failed",
            format!(
                "Google OIDC userinfo endpoint returned HTTP {}.",
                userinfo_resp.status()
            ),
        ));
    }
    let userinfo: GoogleUserInfoPayload = userinfo_resp.json().await.map_err(|e| {
        ApiError::new(
            StatusCode::BAD_GATEWAY,
            "oauth_userinfo_failed",
            "invalid_userinfo_json",
            format!("Invalid Google OIDC userinfo response: {e}"),
        )
    })?;

    if userinfo.sub.trim().is_empty() {
        return Err(ApiError::bad_request(
            "oauth_invalid_profile",
            "Google userinfo is missing subject identifier.",
        ));
    }
    if userinfo.email_verified != Some(true) {
        return Err(ApiError::forbidden(
            "oauth_email_unverified",
            "email_not_verified",
            "Google account must have a verified email address.",
        ));
    }
    let verified_email = userinfo
        .email
        .as_deref()
        .filter(|e| is_plausible_verified_email(e))
        .ok_or_else(|| {
            ApiError::forbidden(
                "oauth_email_unverified",
                "email_not_verified",
                "Google account did not provide a valid verified email address.",
            )
        })?;

    let user = state
        .db
        .upsert_oauth_identity_user(
            "google",
            userinfo.sub.trim(),
            verified_email,
            userinfo.name.as_deref(),
            userinfo.picture.as_deref(),
        )
        .map_err(ApiError::internal)?;
    let exchange_code = state
        .db
        .create_oauth_exchange_code(&user.user_id, "google", OAUTH_EXCHANGE_CODE_TTL_SECS)
        .map_err(ApiError::internal)?;

    let dest = build_device_oauth_redirect(
        &state.config.public_url.relay_issuer,
        consumed.user_code.as_deref(),
        "oauth_code",
        &exchange_code,
    );
    redirect_no_store(&dest)
}

async fn handle_github_oauth_start(
    State(state): State<Arc<AppState>>,
    Query(query): Query<OAuthStartQuery>,
) -> Result<Response, ApiError> {
    let Some(client_id) = state
        .config
        .github_client_id
        .as_deref()
        .filter(|_| state.config.github_oauth_enabled())
    else {
        return Err(ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "oauth_provider_not_configured",
            "oauth_provider_not_configured",
            "GitHub OAuth is not configured on this server.",
        ));
    };

    let created = state
        .db
        .create_oauth_state("github", query.user_code.as_deref(), OAUTH_STATE_TTL_SECS)
        .map_err(ApiError::internal)?;
    let redirect_uri = format!(
        "{}/api/v1/auth/github/callback",
        state.config.public_url.relay_issuer
    );

    let mut auth_url = Url::parse(&state.config.github_auth_url)
        .map_err(|e| ApiError::internal(format!("invalid github_auth_url: {e}")))?;
    auth_url
        .query_pairs_mut()
        .append_pair("response_type", "code")
        .append_pair("client_id", client_id)
        .append_pair("redirect_uri", &redirect_uri)
        .append_pair("scope", "read:user user:email")
        .append_pair("state", &created.state)
        .append_pair("code_challenge", &created.code_challenge)
        .append_pair("code_challenge_method", "S256");

    redirect_no_store(auth_url.as_str())
}

async fn handle_github_oauth_callback(
    State(state): State<Arc<AppState>>,
    Query(query): Query<OAuthCallbackQuery>,
) -> Result<Response, ApiError> {
    let (Some(client_id), Some(client_secret)) = (
        state.config.github_client_id.as_deref(),
        state.config.github_client_secret.as_deref(),
    ) else {
        return Err(ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "oauth_provider_not_configured",
            "oauth_provider_not_configured",
            "GitHub OAuth is not configured on this server.",
        ));
    };
    if !state.config.github_oauth_enabled() {
        return Err(ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "oauth_provider_not_configured",
            "oauth_provider_not_configured",
            "GitHub OAuth is not configured on this server.",
        ));
    }

    let raw_state = query
        .state
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| {
            ApiError::bad_request("invalid_oauth_state", "Missing OAuth state parameter.")
        })?;
    let consumed = state
        .db
        .consume_oauth_state("github", raw_state, now_epoch_secs())
        .map_err(ApiError::internal)?
        .ok_or_else(|| {
            ApiError::bad_request(
                "invalid_oauth_state",
                "Invalid, expired, or already consumed OAuth state.",
            )
        })?;

    if let Some(provider_err) = query.error.as_deref().filter(|s| !s.trim().is_empty()) {
        let dest = build_device_oauth_redirect(
            &state.config.public_url.relay_issuer,
            consumed.user_code.as_deref(),
            "oauth_error",
            provider_err,
        );
        return redirect_no_store(&dest);
    }

    let code = query
        .code
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            ApiError::bad_request(
                "missing_oauth_code",
                "Missing OAuth authorization code parameter.",
            )
        })?;

    let redirect_uri = format!(
        "{}/api/v1/auth/github/callback",
        state.config.public_url.relay_issuer
    );
    let token_resp = state
        .http_client
        .post(&state.config.github_token_url)
        .header(header::ACCEPT, "application/json")
        .header(header::USER_AGENT, OAUTH_USER_AGENT)
        .form(&[
            ("client_id", client_id),
            ("client_secret", client_secret),
            ("code", code),
            ("redirect_uri", redirect_uri.as_str()),
            ("code_verifier", consumed.code_verifier.as_str()),
        ])
        .send()
        .await
        .map_err(|e| {
            ApiError::new(
                StatusCode::BAD_GATEWAY,
                "oauth_upstream_error",
                "token_exchange_unreachable",
                format!("Failed to reach GitHub token endpoint: {e}"),
            )
        })?;
    let token_status = token_resp.status();
    let token_payload: ProviderTokenExchangePayload = token_resp.json().await.map_err(|e| {
        ApiError::new(
            StatusCode::BAD_GATEWAY,
            "oauth_upstream_error",
            "invalid_token_response",
            format!("Invalid GitHub token response: {e}"),
        )
    })?;
    if !token_status.is_success() || token_payload.error.is_some() {
        let detail = token_payload
            .error_description
            .or(token_payload.error)
            .unwrap_or_else(|| format!("GitHub token exchange failed ({token_status})"));
        let status = if token_status.is_client_error() || token_status.is_success() {
            StatusCode::BAD_REQUEST
        } else {
            StatusCode::BAD_GATEWAY
        };
        return Err(ApiError::new(
            status,
            "oauth_token_exchange_failed",
            "oauth_token_exchange_failed",
            detail,
        ));
    }
    let github_access_token = token_payload
        .access_token
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            ApiError::new(
                StatusCode::BAD_GATEWAY,
                "oauth_token_exchange_failed",
                "missing_access_token",
                "GitHub token endpoint did not return an access_token.",
            )
        })?;

    let api_base = state.config.github_api_base_url.trim_end_matches('/');
    let user_url = format!("{api_base}/user");
    let emails_url = format!("{api_base}/user/emails");

    let (profile_res, emails_res) = tokio::join!(
        state
            .http_client
            .get(&user_url)
            .header(header::ACCEPT, "application/vnd.github+json")
            .header(header::USER_AGENT, OAUTH_USER_AGENT)
            .bearer_auth(github_access_token)
            .send(),
        state
            .http_client
            .get(&emails_url)
            .header(header::ACCEPT, "application/vnd.github+json")
            .header(header::USER_AGENT, OAUTH_USER_AGENT)
            .bearer_auth(github_access_token)
            .send()
    );

    let profile_resp = profile_res.map_err(|e| {
        ApiError::new(
            StatusCode::BAD_GATEWAY,
            "oauth_upstream_error",
            "github_user_unreachable",
            format!("Failed to fetch GitHub /user: {e}"),
        )
    })?;
    if !profile_resp.status().is_success() {
        return Err(ApiError::new(
            StatusCode::BAD_GATEWAY,
            "oauth_userinfo_failed",
            "github_user_failed",
            format!("GitHub /user returned HTTP {}.", profile_resp.status()),
        ));
    }
    let profile: GitHubUserProfilePayload = profile_resp.json().await.map_err(|e| {
        ApiError::new(
            StatusCode::BAD_GATEWAY,
            "oauth_userinfo_failed",
            "invalid_github_user_json",
            format!("Invalid GitHub /user response: {e}"),
        )
    })?;

    let emails_resp = emails_res.map_err(|e| {
        ApiError::new(
            StatusCode::BAD_GATEWAY,
            "oauth_upstream_error",
            "github_emails_unreachable",
            format!("Failed to fetch GitHub /user/emails: {e}"),
        )
    })?;
    if !emails_resp.status().is_success() {
        return Err(ApiError::new(
            StatusCode::BAD_GATEWAY,
            "oauth_userinfo_failed",
            "github_emails_failed",
            format!(
                "GitHub /user/emails returned HTTP {}.",
                emails_resp.status()
            ),
        ));
    }
    let emails: Vec<GitHubUserEmailEntry> = emails_resp.json().await.map_err(|e| {
        ApiError::new(
            StatusCode::BAD_GATEWAY,
            "oauth_userinfo_failed",
            "invalid_github_emails_json",
            format!("Invalid GitHub /user/emails response: {e}"),
        )
    })?;

    let provider_subject = stringify_provider_subject(&profile.id).ok_or_else(|| {
        ApiError::bad_request(
            "oauth_invalid_profile",
            "GitHub /user profile is missing numeric or string id.",
        )
    })?;

    // Strictly select primary verified email first, falling back to another verified email.
    // Never accept unverified emails so `kivio link --for <email>` host requests cannot be hijacked.
    let verified_email = emails
        .iter()
        .find(|e| e.verified && e.primary && is_plausible_verified_email(&e.email))
        .or_else(|| {
            emails
                .iter()
                .find(|e| e.verified && is_plausible_verified_email(&e.email))
        })
        .map(|e| e.email.trim())
        .ok_or_else(|| {
            ApiError::forbidden(
                "oauth_email_unverified",
                "email_not_verified",
                "GitHub account does not have a verified email address.",
            )
        })?;

    let display_name = profile
        .name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            let login = profile.login.trim();
            if login.is_empty() {
                None
            } else {
                Some(login)
            }
        });

    let user = state
        .db
        .upsert_oauth_identity_user(
            "github",
            &provider_subject,
            verified_email,
            display_name,
            profile.avatar_url.as_deref(),
        )
        .map_err(ApiError::internal)?;
    let exchange_code = state
        .db
        .create_oauth_exchange_code(&user.user_id, "github", OAUTH_EXCHANGE_CODE_TTL_SECS)
        .map_err(ApiError::internal)?;

    let dest = build_device_oauth_redirect(
        &state.config.public_url.relay_issuer,
        consumed.user_code.as_deref(),
        "oauth_code",
        &exchange_code,
    );
    redirect_no_store(&dest)
}

async fn handle_oauth_exchange(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, ApiError> {
    let req: OAuthExchangeRequest = decode_json_or_form(&headers, &body)?;
    let user = state
        .db
        .consume_oauth_exchange_code(&req.code, now_epoch_secs())
        .map_err(ApiError::internal)?
        .ok_or_else(|| {
            ApiError::oauth_error(
                StatusCode::BAD_REQUEST,
                "invalid_grant",
                "Invalid, expired, or already used OAuth exchange code.",
            )
        })?;

    let issued = state
        .db
        .issue_session(
            &user.user_id,
            None,
            DEFAULT_SESSION_SCOPE,
            DEFAULT_CONSOLE_SESSION_TTL_SECS,
        )
        .map_err(ApiError::internal)?;

    let mut resp = Json(AuthTokenResponse {
        user,
        access_token: issued.access_token,
        token_type: "Bearer".to_string(),
        expires_at: issued.expires_at,
    })
    .into_response();
    resp.headers_mut().insert(
        header::CACHE_CONTROL,
        header::HeaderValue::from_static("no-store"),
    );
    Ok(resp)
}

async fn handle_register(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<(StatusCode, Json<AuthTokenResponse>), ApiError> {
    if !state.config.allow_password_auth {
        return Err(ApiError::forbidden(
            "password_auth_disabled",
            "password_auth_disabled",
            "Use Google or GitHub sign-in.",
        ));
    }
    let req: RegisterRequest = decode_json_or_form(&headers, &body)?;
    let user = match state
        .db
        .register_user(&req.email, &req.password, req.display_name.as_deref())
        .map_err(ApiError::internal)?
    {
        Ok(u) => u,
        Err("invalid_email") => {
            return Err(ApiError::bad_request(
                "invalid_email",
                "A valid email address is required.",
            ))
        }
        Err("weak_password") => {
            return Err(ApiError::bad_request(
                "weak_password",
                "Password must be at least 8 characters.",
            ))
        }
        Err("email_already_registered") => {
            return Err(ApiError::conflict(
                "email_already_registered",
                "registered",
                "An account with this email already exists.",
            ))
        }
        Err(other) => return Err(ApiError::bad_request(other, "Registration failed.")),
    };

    let issued = state
        .db
        .issue_session(
            &user.user_id,
            None,
            DEFAULT_SESSION_SCOPE,
            DEFAULT_CONSOLE_SESSION_TTL_SECS,
        )
        .map_err(ApiError::internal)?;

    Ok((
        StatusCode::CREATED,
        Json(AuthTokenResponse {
            user,
            access_token: issued.access_token,
            token_type: issued.token_type,
            expires_at: issued.expires_at,
        }),
    ))
}

async fn handle_login(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<AuthTokenResponse>, ApiError> {
    if !state.config.allow_password_auth {
        return Err(ApiError::forbidden(
            "password_auth_disabled",
            "password_auth_disabled",
            "Use Google or GitHub sign-in.",
        ));
    }
    let req: LoginRequest = decode_json_or_form(&headers, &body)?;
    let user = state
        .db
        .authenticate_user(&req.email, &req.password)
        .map_err(ApiError::internal)?
        .ok_or_else(|| {
            ApiError::unauthorized("invalid_credentials", "Invalid email or password.")
        })?;

    let issued = state
        .db
        .issue_session(
            &user.user_id,
            None,
            DEFAULT_SESSION_SCOPE,
            DEFAULT_CONSOLE_SESSION_TTL_SECS,
        )
        .map_err(ApiError::internal)?;

    Ok(Json(AuthTokenResponse {
        user,
        access_token: issued.access_token,
        token_type: issued.token_type,
        expires_at: issued.expires_at,
    }))
}

async fn handle_me(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<Json<MeResponse>, ApiError> {
    let (session, _, _) = authenticate_user(&state, &headers, "GET", "/api/v1/auth/me")?;
    Ok(Json(MeResponse { user: session.user }))
}

async fn handle_pkce_authorize(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    uri: axum::http::Uri,
    body: Bytes,
) -> Result<Json<PkceAuthorizeResponse>, ApiError> {
    let route_path = if uri.path().ends_with("/oauth/authorize") {
        "/oauth/authorize"
    } else {
        "/api/v1/auth/pkce/authorize"
    };
    let (session, _, _) = authenticate_user(&state, &headers, "POST", route_path)?;
    let req: PkceAuthorizeRequest = decode_json_or_form(&headers, &body)?;
    if !req.code_challenge_method.eq_ignore_ascii_case("S256")
        || req.code_challenge.trim().is_empty()
    {
        return Err(ApiError::bad_request(
            "invalid_request",
            "PKCE S256 code_challenge is required.",
        ));
    }
    let scope = req
        .scope
        .as_deref()
        .unwrap_or("environment:connect environment:status");
    let (code, expires_in) = state
        .db
        .create_pkce_code(
            &session.user.user_id,
            req.client_id.trim(),
            req.code_challenge.trim(),
            "S256",
            req.redirect_uri.as_deref(),
            scope,
        )
        .map_err(ApiError::internal)?;
    Ok(Json(PkceAuthorizeResponse { code, expires_in }))
}

async fn handle_oauth_device(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<DeviceAuthResponse>, ApiError> {
    let req: DeviceAuthRequest = decode_json_or_form(&headers, &body)?;
    let client_id = req.client_id.as_deref().unwrap_or("kivio-cli");
    let scope = req
        .scope
        .as_deref()
        .unwrap_or("environment:connect environment:status");
    let (device_code, user_code, expires_in) = state
        .db
        .create_device_grant(client_id, scope)
        .map_err(ApiError::internal)?;
    let verification_uri = format!("{}/device", state.config.public_url.relay_issuer);
    let verification_uri_complete = format!("{verification_uri}?user_code={user_code}");
    Ok(Json(DeviceAuthResponse {
        device_code,
        user_code,
        verification_uri,
        verification_uri_complete,
        expires_in,
        interval: 4,
    }))
}

async fn handle_oauth_device_approve(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<DeviceApproveResponse>, ApiError> {
    let (session, _, _) = authenticate_user(&state, &headers, "POST", "/oauth/device/approve")?;
    let req: DeviceApproveRequest = decode_json_or_form(&headers, &body)?;
    let approved_code = state
        .db
        .approve_device_grant(&session.user.user_id, &req.user_code, now_epoch_secs())
        .map_err(ApiError::internal)?
        .ok_or_else(|| {
            ApiError::not_found(
                "invalid_user_code",
                "Device code not found, expired, or already used.",
            )
        })?;
    Ok(Json(DeviceApproveResponse {
        ok: true,
        user_code: approved_code,
        status: "approved".to_string(),
    }))
}

async fn handle_oauth_token(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<OAuthTokenResponse>, ApiError> {
    let req: OAuthTokenRequest = decode_json_or_form(&headers, &body)?;
    let now = now_epoch_secs();

    match req.grant_type.as_str() {
        "urn:ietf:params:oauth:grant-type:device_code" => {
            let dpop =
                verify_optional_dpop_on_token_endpoint(&state, &headers, "/oauth/token", None)?;
            let Some(device_code) = req.device_code.as_deref() else {
                return Err(ApiError::oauth_error(
                    StatusCode::BAD_REQUEST,
                    "invalid_request",
                    "device_code is required.",
                ));
            };
            match state
                .db
                .poll_device_grant(device_code, now)
                .map_err(ApiError::internal)?
            {
                DevicePollOutcome::AuthorizationPending => Err(ApiError::oauth_error(
                    StatusCode::BAD_REQUEST,
                    "authorization_pending",
                    "Waiting for user approval.",
                )),
                DevicePollOutcome::Expired => Err(ApiError::oauth_error(
                    StatusCode::BAD_REQUEST,
                    "expired_token",
                    "Device code has expired.",
                )),
                DevicePollOutcome::NotFound => Err(ApiError::oauth_error(
                    StatusCode::BAD_REQUEST,
                    "invalid_grant",
                    "Unknown or already consumed device_code.",
                )),
                DevicePollOutcome::Approved { user_id, scope } => {
                    let issued = state
                        .db
                        .issue_session(
                            &user_id,
                            dpop.as_ref().map(|d| d.thumbprint.as_str()),
                            &scope,
                            3600,
                        )
                        .map_err(ApiError::internal)?;
                    Ok(Json(OAuthTokenResponse {
                        access_token: issued.access_token,
                        token_type: issued.token_type,
                        expires_in: issued.expires_in,
                        refresh_token: Some(issued.refresh_token),
                        scope: issued.scope,
                        issued_token_type: None,
                    }))
                }
            }
        }
        "authorization_code" => {
            let dpop =
                verify_optional_dpop_on_token_endpoint(&state, &headers, "/oauth/token", None)?;
            let (Some(code), Some(verifier)) =
                (req.code.as_deref(), req.code_verifier.as_deref())
            else {
                return Err(ApiError::oauth_error(
                    StatusCode::BAD_REQUEST,
                    "invalid_request",
                    "code and code_verifier are required.",
                ));
            };
            let (user_id, scope) = state
                .db
                .consume_pkce_code(
                    code,
                    verifier,
                    req.client_id.as_deref(),
                    req.redirect_uri.as_deref(),
                    now,
                )
                .map_err(ApiError::internal)?
                .ok_or_else(|| {
                    ApiError::oauth_error(
                        StatusCode::BAD_REQUEST,
                        "invalid_grant",
                        "Invalid, expired, or mismatched PKCE authorization code.",
                    )
                })?;
            let issued = state
                .db
                .issue_session(
                    &user_id,
                    dpop.as_ref().map(|d| d.thumbprint.as_str()),
                    &scope,
                    3600,
                )
                .map_err(ApiError::internal)?;
            Ok(Json(OAuthTokenResponse {
                access_token: issued.access_token,
                token_type: issued.token_type,
                expires_in: issued.expires_in,
                refresh_token: Some(issued.refresh_token),
                scope: issued.scope,
                issued_token_type: None,
            }))
        }
        "refresh_token" => {
            let dpop =
                verify_optional_dpop_on_token_endpoint(&state, &headers, "/oauth/token", None)?;
            let Some(rt) = req.refresh_token.as_deref() else {
                return Err(ApiError::oauth_error(
                    StatusCode::BAD_REQUEST,
                    "invalid_request",
                    "refresh_token is required.",
                ));
            };
            let issued = state
                .db
                .exchange_refresh_token(rt, dpop.as_ref().map(|d| d.thumbprint.as_str()), now)
                .map_err(ApiError::internal)?
                .ok_or_else(|| {
                    ApiError::oauth_error(
                        StatusCode::BAD_REQUEST,
                        "invalid_grant",
                        "Invalid or expired refresh_token.",
                    )
                })?;
            Ok(Json(OAuthTokenResponse {
                access_token: issued.access_token,
                token_type: issued.token_type,
                expires_in: issued.expires_in,
                refresh_token: Some(issued.refresh_token),
                scope: issued.scope,
                issued_token_type: None,
            }))
        }
        "urn:ietf:params:oauth:grant-type:token-exchange" => {
            let Some(subject_token) = req.subject_token.as_deref() else {
                return Err(ApiError::oauth_error(
                    StatusCode::BAD_REQUEST,
                    "invalid_request",
                    "subject_token is required.",
                ));
            };
            let dpop = verify_optional_dpop_on_token_endpoint(
                &state,
                &headers,
                "/oauth/token",
                None,
            )?
            .ok_or_else(|| {
                ApiError::unauthorized("invalid_dpop", "DPoP proof header is required.")
            })?;
            let subj_session = state
                .db
                .verify_access_token(subject_token, now)
                .map_err(ApiError::internal)?
                .ok_or_else(|| {
                    ApiError::unauthorized("invalid_bearer", "Invalid subject_token.")
                })?;
            let scope = req.scope.as_deref().unwrap_or(&subj_session.scope);
            let issued = state
                .db
                .issue_session(&subj_session.user.user_id, Some(&dpop.thumbprint), scope, 3600)
                .map_err(ApiError::internal)?;
            Ok(Json(OAuthTokenResponse {
                access_token: issued.access_token,
                token_type: "DPoP".to_string(),
                expires_in: issued.expires_in,
                refresh_token: Some(issued.refresh_token),
                scope: issued.scope,
                issued_token_type: Some(
                    "urn:ietf:params:oauth:token-type:access_token".to_string(),
                ),
            }))
        }
        other => Err(ApiError::oauth_error(
            StatusCode::BAD_REQUEST,
            "unsupported_grant_type",
            format!("Unsupported grant_type '{other}'."),
        )),
    }
}

// ---------------------------------------------------------------------------
// 3. Environment Link & Discovery
// ---------------------------------------------------------------------------

fn issue_link_challenge_jwt(
    state: &AppState,
    user_id: &str,
    managed_tunnels_enabled: bool,
    notifications_enabled: bool,
) -> Result<(String, String), ApiError> {
    let now = now_epoch_secs();
    let (expires_at, exp) = future_iso_secs(300);
    let claims = LinkChallengeClaims {
        iss: state.config.public_url.relay_issuer.clone(),
        aud: state.config.public_url.relay_issuer.clone(),
        sub: user_id.to_string(),
        jti: Uuid::new_v4().to_string(),
        iat: now,
        exp,
        nonce: Uuid::new_v4().to_string(),
        managed_tunnels_enabled,
        notifications_enabled,
    };
    let jwt = state
        .signer
        .keypair()
        .sign_jwt(LINK_CHALLENGE_TYP, &claims)
        .map_err(|e| ApiError::internal(e.to_string()))?;
    Ok((jwt, expires_at))
}

async fn handle_link_challenge(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<EnvironmentLinkChallengeResponse>, ApiError> {
    let (session, _, _) = authenticate_user(
        &state,
        &headers,
        "POST",
        "/api/v1/environments/link-challenge",
    )?;
    let req: EnvironmentLinkChallengeRequest = decode_json_or_form(&headers, &body)?;
    let (challenge, expires_at) = issue_link_challenge_jwt(
        &state,
        &session.user.user_id,
        req.managed_tunnels_enabled,
        req.notifications_enabled,
    )?;
    Ok(Json(EnvironmentLinkChallengeResponse {
        challenge,
        expires_at,
    }))
}

fn verify_and_consume_host_link_proof(
    state: &AppState,
    user_id: &str,
    proof_token: &str,
    require_challenge: bool,
) -> Result<(LinkProofClaims, String), ApiError> {
    let (_, unverified) = decode_unverified_jwt::<LinkProofClaims>(proof_token)
        .map_err(|e| ApiError::jwt_proof_error("environment_link_proof_invalid", e))?;
    let host_tp = host_key_thumbprint(&unverified.environment_public_key).ok_or_else(|| {
        ApiError::bad_request(
            "environment_link_proof_invalid",
            "Invalid Ed25519 SPKI environmentPublicKey.",
        )
    })?;

    let now = now_epoch_secs();
    let expected_iss = env_issuer(&unverified.environment_id);
    let opts = JwtVerifyOptions::new(
        &unverified.environment_public_key,
        LINK_PROOF_TYP,
        &expected_iss,
        &state.config.public_url.relay_issuer,
        now,
    );
    let verified: LinkProofClaims = verify_ed25519_jwt(proof_token, &opts)
        .map_err(|e| ApiError::jwt_proof_error("environment_link_proof_invalid", e))?;

    if verified.sub.trim() != verified.environment_id.trim() || verified.environment_id.is_empty() {
        return Err(ApiError::bad_request(
            "environment_link_proof_invalid",
            "sub and environmentId must match.",
        ));
    }
    if let Some(desc_env) = verified
        .descriptor
        .get("environmentId")
        .and_then(|v| v.as_str())
    {
        if desc_env != verified.environment_id {
            return Err(ApiError::bad_request(
                "descriptor_mismatch",
                "descriptor.environmentId does not match proof environmentId.",
            ));
        }
    }

    if let Some(chal_token) = verified.challenge.as_deref().filter(|s| !s.is_empty()) {
        let chal_opts = JwtVerifyOptions::new(
            state.signer.public_key_pem(),
            LINK_CHALLENGE_TYP,
            &state.config.public_url.relay_issuer,
            &state.config.public_url.relay_issuer,
            now,
        );
        let chal: LinkChallengeClaims = verify_ed25519_jwt(chal_token, &chal_opts)
            .map_err(|e| ApiError::jwt_proof_error("challenge_invalid", e))?;
        if chal.sub != user_id {
            return Err(ApiError::bad_request(
                "challenge_invalid",
                "Challenge subject does not match linking user.",
            ));
        }
        let chal_fresh = state
            .db
            .consume_proof_jti("link-challenge", &chal.jti, chal.iat, chal.exp + 61)
            .map_err(ApiError::internal)?;
        if !chal_fresh {
            return Err(ApiError::bad_request(
                "challenge_invalid",
                "Link challenge has already been consumed.",
            ));
        }
    } else if require_challenge {
        return Err(ApiError::bad_request(
            "challenge_invalid",
            "Host request claim requires the relay-issued approval challenge.",
        ));
    }

    let replay_exp = verified.exp.min(verified.iat + 300) + 61;
    let proof_fresh = state
        .db
        .consume_proof_jti(&format!("link:{host_tp}"), &verified.jti, verified.iat, replay_exp)
        .map_err(ApiError::internal)?;
    if !proof_fresh {
        return Err(ApiError::bad_request(
            "replayed_nonce",
            "Environment link proof jti was already consumed.",
        ));
    }

    Ok((verified, host_tp))
}

#[allow(clippy::too_many_arguments)]
fn complete_environment_link(
    state: &AppState,
    user_id: &str,
    verified: &LinkProofClaims,
    explicit_label: Option<&str>,
    managed_tunnels_enabled: bool,
    notifications_enabled: bool,
    hold_webhooks_while_offline: bool,
    device_id: Option<&str>,
) -> Result<EnvironmentLinkResponse, ApiError> {
    let label = explicit_label
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| verified.descriptor.get("label").and_then(|v| v.as_str()))
        .unwrap_or("Kivio Environment")
        .to_string();
    let endpoint = state
        .config
        .public_url
        .environment_endpoint(&verified.environment_id);

    let environment_credential = match state
        .db
        .upsert_environment_link_and_credential(
            user_id,
            &verified.environment_id,
            &label,
            &verified.environment_public_key,
            &endpoint,
            notifications_enabled,
            managed_tunnels_enabled,
            hold_webhooks_while_offline,
            &verified.descriptor,
            device_id,
        )
        .map_err(ApiError::internal)?
    {
        Ok(cred) => cred,
        Err("account_mismatch") => {
            return Err(ApiError::conflict(
                "account_mismatch",
                "linked_to_other_account",
                "This environment is already linked to a different Kivio Link account.",
            ))
        }
        Err("environment_key_mismatch") => {
            return Err(ApiError::bad_request(
                "environment_key_mismatch",
                "Active environment link uses a different public key; unlink first.",
            ))
        }
        Err(other) => return Err(ApiError::bad_request(other, "Failed to link environment.")),
    };

    Ok(EnvironmentLinkResponse {
        ok: true,
        cloud_user_id: user_id.to_string(),
        environment_id: verified.environment_id.clone(),
        label,
        endpoint,
        tunnel_connect_url: state.config.public_url.tunnel_connect_url(),
        relay_issuer: state.config.public_url.relay_issuer.clone(),
        environment_credential,
        cloud_mint_public_key: state.signer.public_key_pem().to_string(),
    })
}

async fn handle_environment_link(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<EnvironmentLinkRequest>,
) -> Result<Json<EnvironmentLinkResponse>, ApiError> {
    let (session, _, _) = authenticate_user(&state, &headers, "POST", "/api/v1/environments/link")?;
    let (verified, _) =
        verify_and_consume_host_link_proof(&state, &session.user.user_id, &req.proof, false)?;
    let resp = complete_environment_link(
        &state,
        &session.user.user_id,
        &verified,
        req.label.as_deref(),
        req.managed_tunnels_enabled,
        req.notifications_enabled,
        req.hold_webhooks_while_offline,
        req.device_id.as_deref(),
    )?;
    Ok(Json(resp))
}

async fn probe_live_host_health(
    state: &AppState,
    user_id: &str,
    environment_id: &str,
    environment_public_key: &str,
) -> Option<serde_json::Value> {
    let now = now_epoch_secs();
    let nonce = Uuid::new_v4().to_string();
    let expected_host_iss = env_issuer(environment_id);
    let claims = HealthRequestClaims {
        iss: state.config.public_url.relay_issuer.clone(),
        aud: expected_host_iss.clone(),
        sub: user_id.to_string(),
        jti: Uuid::new_v4().to_string(),
        iat: now,
        exp: now + 120,
        environment_id: environment_id.to_string(),
        nonce: nonce.clone(),
        scope: vec!["environment:status".to_string()],
    };
    let proof = state
        .signer
        .keypair()
        .sign_jwt(HEALTH_REQUEST_TYP, &claims)
        .ok()?;
    let payload = serde_json::to_vec(&CloudHealthHttpRequest { proof }).ok()?;
    let (status, bytes) = state
        .tunnel_hub
        .post_json_over_tunnel(
            environment_id,
            "/api/v1/cloud/health",
            Vec::new(),
            payload,
            Duration::from_secs(3),
        )
        .await
        .ok()?;
    if status != 200 {
        return None;
    }
    let decoded: CloudHealthHttpResponse = serde_json::from_slice(&bytes).ok()?;
    let opts = JwtVerifyOptions::new(
        environment_public_key,
        HEALTH_RESPONSE_TYP,
        &expected_host_iss,
        &state.config.public_url.relay_issuer,
        now_epoch_secs(),
    );
    let verified: HealthResponseClaims = verify_ed25519_jwt(&decoded.proof, &opts).ok()?;
    if verified.environment_id != environment_id || verified.request_nonce != nonce {
        return None;
    }
    let _ = state
        .db
        .update_cached_descriptor(environment_id, &decoded.descriptor);
    Some(decoded.descriptor)
}

async fn handle_list_environments(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<Json<ListEnvironmentsResponse>, ApiError> {
    let (session, _, _) = authenticate_user(&state, &headers, "GET", "/api/v1/environments")?;
    let rows = state
        .db
        .list_environments_for_user(&session.user.user_id)
        .map_err(ApiError::internal)?;

    let mut environments = Vec::with_capacity(rows.len());
    for row in rows {
        let checked_at = now_iso();
        let live_tunnel = state.tunnel_hub.get(&row.environment_id);
        let (status, descriptor, offline_reason, endpoint_failure) = if live_tunnel.is_some() {
            let fresh_desc = probe_live_host_health(
                &state,
                &session.user.user_id,
                &row.environment_id,
                &row.environment_public_key,
            )
            .await
            .or(row.cached_descriptor);
            ("online".to_string(), fresh_desc, None, None)
        } else {
            let reason = row
                .tunnel_released_at
                .as_ref()
                .map(|_| "tunnel_released".to_string());
            (
                "offline".to_string(),
                row.cached_descriptor,
                reason,
                Some("tunnel_down".to_string()),
            )
        };

        environments.push(EnvironmentListItemDto {
            environment_id: row.environment_id,
            label: row.label,
            endpoint: row.endpoint,
            status,
            linked_at: row.linked_at,
            checked_at,
            descriptor,
            offline_reason,
            endpoint_failure,
            generation: row.generation,
            hold_webhooks_while_offline: row.hold_webhooks_while_offline,
        });
    }

    Ok(Json(ListEnvironmentsResponse { environments }))
}

async fn handle_unlink_environment(
    State(state): State<Arc<AppState>>,
    Path(environment_id): Path<String>,
    headers: HeaderMap,
) -> Result<Json<OkResponse>, ApiError> {
    let route = format!("/api/v1/environments/{environment_id}");
    let (session, _, _) = authenticate_user(&state, &headers, "DELETE", &route)?;
    let removed = state
        .db
        .unlink_environment(&session.user.user_id, &environment_id)
        .map_err(ApiError::internal)?;
    if removed {
        state.tunnel_hub.disconnect_environment(&environment_id);
    }
    Ok(Json(OkResponse { ok: true }))
}

async fn handle_environment_preferences(
    State(state): State<Arc<AppState>>,
    Path(environment_id): Path<String>,
    headers: HeaderMap,
    Json(req): Json<EnvironmentPreferencesRequest>,
) -> Result<Json<EnvironmentPreferencesResponse>, ApiError> {
    let route = format!("/api/v1/environments/{environment_id}/preferences");
    // Accept either user Bearer/DPoP token OR the environment's own Bearer credential.
    let user_id_filter = if let Ok(env_cred) = authenticate_environment_bearer(&state, &headers) {
        if env_cred.environment_id != environment_id {
            return Err(ApiError::forbidden(
                "not_authorized",
                "environment_mismatch",
                "Credential does not match target environmentId.",
            ));
        }
        Some(env_cred.user_id)
    } else {
        let (session, _, _) = authenticate_user(&state, &headers, "POST", &route)?;
        Some(session.user.user_id)
    };

    let (hold_webhooks_while_offline, notifications_enabled, label) = state
        .db
        .update_environment_preferences(
            &environment_id,
            user_id_filter.as_deref(),
            req.hold_webhooks_while_offline,
            req.notifications_enabled,
            req.label.as_deref(),
        )
        .map_err(ApiError::internal)?
        .ok_or_else(|| {
            ApiError::not_found(
                "environment_link_not_found",
                "Active environment link not found.",
            )
        })?;

    Ok(Json(EnvironmentPreferencesResponse {
        ok: true,
        hold_webhooks_while_offline,
        notifications_enabled,
        label,
    }))
}

// ---------------------------------------------------------------------------
// 4. Zero-Trust DPoP Bootstrap Broker (`POST /api/v1/environments/{id}/connect`)
// ---------------------------------------------------------------------------

async fn handle_environment_connect(
    State(state): State<Arc<AppState>>,
    Path(environment_id): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<EnvironmentConnectResponse>, ApiError> {
    let route = format!("/api/v1/environments/{environment_id}/connect");
    let (session, _raw_token, maybe_dpop) = authenticate_user(&state, &headers, "POST", &route)?;
    let verified_dpop = maybe_dpop.ok_or_else(|| {
        ApiError::unauthorized(
            "invalid_dpop",
            "ES256 DPoP header is required for zero-trust environment connect.",
        )
    })?;

    let req: EnvironmentConnectRequest = decode_json_or_form(&headers, &body)?;
    if let Some(explicit_tp) = req
        .client_proof_key_thumbprint
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if explicit_tp != verified_dpop.thumbprint {
            return Err(ApiError::forbidden(
                "environment_connect_not_authorized",
                "client_proof_key_thumbprint_mismatch",
                "clientProofKeyThumbprint does not match verified DPoP header JWK.",
            ));
        }
    }
    let client_thumbprint = verified_dpop.thumbprint;

    let link = state
        .db
        .get_environment_link_for_user(&session.user.user_id, &environment_id)
        .map_err(ApiError::internal)?
        .ok_or_else(|| {
            ApiError::forbidden(
                "environment_connect_not_authorized",
                "environment_link_not_found",
                "No active environment link found for this user.",
            )
        })?;

    let offline_reason = link
        .tunnel_released_at
        .as_ref()
        .map(|_| "tunnel_released".to_string());

    let now = now_epoch_secs();
    let request_nonce = Uuid::new_v4().to_string();
    let expected_host_iss = env_issuer(&environment_id);
    let mint_claims = MintRequestClaims {
        iss: state.config.public_url.relay_issuer.clone(),
        aud: expected_host_iss.clone(),
        sub: session.user.user_id.clone(),
        jti: Uuid::new_v4().to_string(),
        iat: now,
        exp: now + 120,
        environment_id: environment_id.clone(),
        client_proof_key_thumbprint: client_thumbprint.clone(),
        cnf: CnfJkt {
            jkt: client_thumbprint.clone(),
        },
        device_id: req.device_id,
        nonce: request_nonce.clone(),
        scope: vec!["environment:connect".to_string()],
    };
    let mint_proof = state
        .signer
        .keypair()
        .sign_jwt(MINT_REQUEST_TYP, &mint_claims)
        .map_err(|e| ApiError::internal(e.to_string()))?;
    let mint_payload = serde_json::to_vec(&CloudMintHttpRequest { proof: mint_proof })
        .map_err(|e| ApiError::internal(e.to_string()))?;

    let (status, res_bytes) = match state
        .tunnel_hub
        .post_json_over_tunnel(
            &environment_id,
            "/api/v1/cloud/mint",
            Vec::new(),
            mint_payload,
            Duration::from_secs(10),
        )
        .await
    {
        Ok(res) => res,
        Err(TunnelDispatchError::Offline) => {
            return Err(ApiError::tunnel_unavailable(
                "tunnel_down",
                offline_reason,
                "Environment tunnel is offline.",
            ))
        }
        Err(TunnelDispatchError::Timeout) => {
            return Err(ApiError::tunnel_timeout(
                "Timed out waiting for host /api/v1/cloud/mint.",
            ))
        }
        Err(TunnelDispatchError::Protocol(msg)) => {
            return Err(ApiError::tunnel_unavailable(
                "origin_unreachable",
                offline_reason,
                msg,
            ))
        }
    };

    if status != 200 {
        return Err(ApiError::tunnel_unavailable(
            "origin_unreachable",
            offline_reason,
            format!("Host /api/v1/cloud/mint returned HTTP {status}."),
        ));
    }

    let mint_res: CloudMintHttpResponse = serde_json::from_slice(&res_bytes).map_err(|_| {
        ApiError::tunnel_unavailable(
            "invalid_response",
            None,
            "Host returned malformed JSON from /api/v1/cloud/mint.",
        )
    })?;

    let verify_opts = JwtVerifyOptions::new(
        &link.environment_public_key,
        MINT_RESPONSE_TYP,
        &expected_host_iss,
        &state.config.public_url.relay_issuer,
        now_epoch_secs(),
    );
    // Allow host bootstrap credential exp up to 24h while still enforcing signature + nonce + clock tolerance.
    let mut mint_verify_opts = verify_opts;
    mint_verify_opts.max_token_age_seconds = 24 * 3600;
    let verified_host_proof: MintResponseClaims =
        verify_ed25519_jwt(&mint_res.proof, &mint_verify_opts).map_err(|_| {
            ApiError::tunnel_unavailable(
                "invalid_response",
                None,
                "Host Ed25519 mint response proof failed verification.",
            )
        })?;

    if verified_host_proof.environment_id != environment_id
        || verified_host_proof.request_nonce != request_nonce
        || verified_host_proof.client_proof_key_thumbprint != client_thumbprint
        || verified_host_proof.credential != mint_res.credential
    {
        return Err(ApiError::tunnel_unavailable(
            "invalid_response",
            None,
            "Host mint response proof claims did not match request nonce or DPoP thumbprint.",
        ));
    }

    let host_tp = host_key_thumbprint(&link.environment_public_key).unwrap_or_default();
    let fresh = state
        .db
        .consume_proof_jti(
            &format!("mint-res:{host_tp}"),
            &verified_host_proof.jti,
            verified_host_proof.iat,
            verified_host_proof.iat + 3660,
        )
        .map_err(ApiError::internal)?;
    if !fresh {
        return Err(ApiError::tunnel_unavailable(
            "invalid_response",
            None,
            "Replayed host mint response proof.",
        ));
    }

    Ok(Json(EnvironmentConnectResponse {
        environment_id: environment_id.clone(),
        endpoint: state.config.public_url.environment_endpoint(&environment_id),
        credential: mint_res.credential,
        expires_at: mint_res.expires_at,
    }))
}

// ---------------------------------------------------------------------------
// 5. Unattended Host Requests (`kivio link --for <email>`)
// ---------------------------------------------------------------------------

fn to_host_view(
    state: &AppState,
    row: &crate::db::StoredHostRequestRow,
    now_epoch: i64,
    include_challenge_if_approved: bool,
) -> Result<HostRequestHostViewDto, ApiError> {
    let eff = row.effective_status(now_epoch);
    let challenge = if include_challenge_if_approved && eff == "approved" {
        if let Some(approver_id) = row.approver_user_id.as_deref() {
            let (jwt, _) = issue_link_challenge_jwt(
                state,
                approver_id,
                row.managed_tunnels_enabled,
                true,
            )?;
            Some(jwt)
        } else {
            None
        }
    } else {
        None
    };
    let verification_code =
        host_request_verification_code(&row.request_id, &row.host_key_thumbprint);
    Ok(HostRequestHostViewDto {
        request_id: row.request_id.clone(),
        status: eff,
        verification_code,
        host_key_thumbprint: row.host_key_thumbprint.clone(),
        expires_at: row.expires_at.clone(),
        challenge,
    })
}

async fn handle_list_host_requests(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<Json<ListHostRequestsResponse>, ApiError> {
    let (session, _, _) = authenticate_user(&state, &headers, "GET", "/api/v1/host-requests")?;
    list_host_requests_for_session(&state, &session)
}

fn list_host_requests_for_session(
    state: &AppState,
    session: &AuthenticatedUserSession,
) -> Result<Json<ListHostRequestsResponse>, ApiError> {
    if !session.user.email_verified {
        return Ok(Json(ListHostRequestsResponse {
            requests: Vec::new(),
        }));
    }
    let now = now_epoch_secs();
    let digest = host_request_address_digest(&session.user.email);
    let rows = state
        .db
        .list_active_host_requests_for_digest(&digest, now)
        .map_err(ApiError::internal)?;
    let requests = rows
        .into_iter()
        .map(|r| r.to_record_dto(now, Some(session.user.email.clone()), None))
        .collect();
    Ok(Json(ListHostRequestsResponse { requests }))
}

/// Supports BOTH host unattended creation (`{ proof }`) AND user-authenticated pending list (`{}` / `{ action: "list" }`).
async fn handle_post_host_requests(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, ApiError> {
    let payload: HostRequestProofPayload = decode_json_or_form(&headers, &body)?;
    if payload.proof.as_deref().map(str::trim).unwrap_or("").is_empty()
        && headers.contains_key(header::AUTHORIZATION)
    {
        let (session, _, _) =
            authenticate_user(&state, &headers, "POST", "/api/v1/host-requests")?;
        return Ok(list_host_requests_for_session(&state, &session)?.into_response());
    }

    let raw_proof = payload.proof.as_deref().ok_or_else(|| {
        ApiError::bad_request("host_request_invalid", "Host request proof JWT is required.")
    })?;

    let (_, unverified) = decode_unverified_jwt::<HostRequestCreateClaims>(raw_proof)
        .map_err(|e| ApiError::jwt_proof_error("host_request_invalid", e))?;
    let host_tp = host_key_thumbprint(&unverified.environment_public_key).ok_or_else(|| {
        ApiError::bad_request(
            "host_request_invalid",
            "Invalid Ed25519 environmentPublicKey.",
        )
    })?;

    let now = now_epoch_secs();
    let expected_iss = env_issuer(&unverified.environment_id);
    let opts = JwtVerifyOptions::new(
        &unverified.environment_public_key,
        HOST_REQUEST_TYP,
        &expected_iss,
        &state.config.public_url.relay_issuer,
        now,
    );
    let verified: HostRequestCreateClaims = verify_ed25519_jwt(raw_proof, &opts)
        .map_err(|e| ApiError::jwt_proof_error("host_request_invalid", e))?;

    if verified.action != "create"
        || verified.sub.trim() != verified.environment_id.trim()
        || verified.environment_id.trim().is_empty()
    {
        return Err(ApiError::bad_request(
            "host_request_invalid",
            "Invalid host request create claims.",
        ));
    }
    let email = verified.address.trim();
    if !email.contains('@') || email.contains(char::is_whitespace) || email.len() < 3 {
        return Err(ApiError::bad_request(
            "invalid_address",
            "Invalid target email address.",
        ));
    }

    let replay_exp = verified.exp.min(verified.iat + 300) + 61;
    let fresh = state
        .db
        .consume_proof_jti(
            &format!("host-req:{host_tp}"),
            &verified.jti,
            verified.iat,
            replay_exp,
        )
        .map_err(ApiError::internal)?;
    if !fresh {
        return Err(ApiError::bad_request(
            "invalid_proof",
            "Host request proof jti was already consumed.",
        ));
    }

    let digest = host_request_address_digest(email);
    let outcome = state
        .db
        .create_or_reuse_host_request(
            &verified.environment_id,
            &verified.environment_public_key,
            &host_tp,
            &digest,
            verified.managed_tunnels_enabled,
            &verified.reported,
        )
        .map_err(ApiError::internal)?;

    match outcome {
        HostRequestCreateOutcome::RateLimited => Err(ApiError::too_many_requests(
            "host_request_rate_limited",
            "Too many pending host requests for this email address.",
        )),
        HostRequestCreateOutcome::Created(row) => {
            let view = to_host_view(&state, &row, now, false)?;
            Ok((StatusCode::CREATED, Json(view)).into_response())
        }
        HostRequestCreateOutcome::Reused(row) => {
            let view = to_host_view(&state, &row, now, true)?;
            Ok((StatusCode::OK, Json(view)).into_response())
        }
    }
}

fn verify_host_request_action(
    state: &AppState,
    request_id: &str,
    raw_proof: &str,
    expected_action: &str,
) -> Result<crate::db::StoredHostRequestRow, ApiError> {
    let row = state
        .db
        .get_host_request(request_id)
        .map_err(ApiError::internal)?
        .ok_or_else(|| ApiError::not_found("host_request_not_found", "Host request not found."))?;

    let now = now_epoch_secs();
    let expected_iss = env_issuer(&row.environment_id);
    let opts = JwtVerifyOptions::new(
        &row.environment_public_key,
        HOST_REQUEST_TYP,
        &expected_iss,
        &state.config.public_url.relay_issuer,
        now,
    );
    let verified: HostRequestActionClaims = verify_ed25519_jwt(raw_proof, &opts)
        .map_err(|e| ApiError::jwt_proof_error("host_request_invalid", e))?;
    if verified.action != expected_action
        || verified.request_id != request_id
        || verified.environment_id != row.environment_id
        || verified.sub != row.environment_id
    {
        return Err(ApiError::bad_request(
            "invalid_proof",
            "Host action proof does not match request.",
        ));
    }

    let replay_exp = verified.exp.min(verified.iat + 300) + 61;
    let fresh = state
        .db
        .consume_proof_jti(
            &format!("host-req:{}", row.host_key_thumbprint),
            &verified.jti,
            verified.iat,
            replay_exp,
        )
        .map_err(ApiError::internal)?;
    if !fresh {
        return Err(ApiError::bad_request(
            "invalid_proof",
            "Host action proof jti was already consumed.",
        ));
    }
    Ok(row)
}

async fn handle_get_host_request(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    headers: HeaderMap,
    uri: axum::http::Uri,
) -> Result<Response, ApiError> {
    // Host polling via `X-Kivio-Host-Proof` header or `?proof=...` query param
    let query_proof = uri.query().and_then(|q| {
        url::form_urlencoded::parse(q.as_bytes())
            .find(|(k, _)| k == "proof")
            .map(|(_, v)| v.into_owned())
    });
    let header_proof = headers
        .get("x-kivio-host-proof")
        .and_then(|v| v.to_str().ok())
        .map(ToOwned::to_owned);

    if let Some(raw_proof) = header_proof.or(query_proof) {
        let row = verify_host_request_action(&state, &id, &raw_proof, "poll")?;
        state
            .db
            .touch_host_request(&id)
            .map_err(ApiError::internal)?;
        let view = to_host_view(&state, &row, now_epoch_secs(), true)?;
        return Ok(Json(view).into_response());
    }

    // Account-side GET with user Bearer token
    let route = format!("/api/v1/host-requests/{id}");
    let (session, _, _) = authenticate_user(&state, &headers, "GET", &route)?;
    let row = state
        .db
        .get_host_request(&id)
        .map_err(ApiError::internal)?
        .ok_or_else(|| ApiError::not_found("host_request_not_found", "Host request not found."))?;
    let digest = host_request_address_digest(&session.user.email);
    if row.address_digest != digest {
        return Err(ApiError::not_found(
            "host_request_not_found",
            "Host request not found.",
        ));
    }
    Ok(Json(row.to_record_dto(
        now_epoch_secs(),
        Some(session.user.email),
        None,
    ))
    .into_response())
}

async fn handle_poll_host_request(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(req): Json<HostRequestProofPayload>,
) -> Result<Json<HostRequestHostViewDto>, ApiError> {
    let raw_proof = req.proof.as_deref().ok_or_else(|| {
        ApiError::bad_request("invalid_proof", "Host poll proof JWT is required.")
    })?;
    let row = verify_host_request_action(&state, &id, raw_proof, "poll")?;
    state
        .db
        .touch_host_request(&id)
        .map_err(ApiError::internal)?;
    let view = to_host_view(&state, &row, now_epoch_secs(), true)?;
    Ok(Json(view))
}

async fn handle_cancel_host_request(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(req): Json<HostRequestProofPayload>,
) -> Result<Json<HostRequestHostViewDto>, ApiError> {
    let raw_proof = req.proof.as_deref().ok_or_else(|| {
        ApiError::bad_request("invalid_proof", "Host cancel proof JWT is required.")
    })?;
    let _ = verify_host_request_action(&state, &id, raw_proof, "cancel")?;
    let now = now_epoch_secs();
    let updated = state
        .db
        .cancel_host_request(&id, now)
        .map_err(ApiError::internal)?
        .ok_or_else(|| ApiError::not_found("host_request_not_found", "Host request not found."))?;
    Ok(Json(to_host_view(&state, &updated, now, false)?))
}

async fn handle_approve_host_request(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<HostRequestRecordDto>, ApiError> {
    let route = format!("/api/v1/host-requests/{id}/approve");
    let (session, _, _) = authenticate_user(&state, &headers, "POST", &route)?;
    let req: ApproveHostRequestPayload = decode_json_or_form(&headers, &body)?;
    let digest = host_request_address_digest(&session.user.email);
    let now = now_epoch_secs();

    match state
        .db
        .approve_host_request(
            &id,
            &session.user.user_id,
            &digest,
            req.host_key_thumbprint.as_deref(),
            req.verification_code.as_deref(),
            now,
        )
        .map_err(ApiError::internal)?
    {
        Ok(row) => Ok(Json(row.to_record_dto(
            now,
            Some(session.user.email),
            Some(true),
        ))),
        Err("not_found") => Err(ApiError::not_found(
            "host_request_not_found",
            "Host request not found.",
        )),
        Err("key_mismatch" | "code_mismatch") => Err(ApiError::bad_request(
            "key_mismatch",
            "Host key thumbprint or verification code does not match.",
        )),
        Err("conflict") => {
            let cur = state.db.get_host_request(&id).map_err(ApiError::internal)?;
            let st = cur
                .map(|r| r.effective_status(now))
                .unwrap_or_else(|| "unknown".to_string());
            Err(ApiError::conflict(
                "host_request_conflict",
                &st,
                format!("Host request is already {st}."),
            ))
        }
        Err(other) => Err(ApiError::bad_request(other, "Failed to approve host request.")),
    }
}

async fn handle_reject_host_request(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Result<Json<HostRequestRecordDto>, ApiError> {
    let route = format!("/api/v1/host-requests/{id}/reject");
    let (session, _, _) = authenticate_user(&state, &headers, "POST", &route)?;
    let digest = host_request_address_digest(&session.user.email);
    let now = now_epoch_secs();

    match state
        .db
        .reject_host_request(&id, &digest, now)
        .map_err(ApiError::internal)?
    {
        Ok(row) => Ok(Json(row.to_record_dto(
            now,
            Some(session.user.email),
            Some(true),
        ))),
        Err("not_found") => Err(ApiError::not_found(
            "host_request_not_found",
            "Host request not found.",
        )),
        Err(_) => Err(ApiError::conflict(
            "host_request_conflict",
            "settled",
            "Host request can no longer be rejected.",
        )),
    }
}

/// One-time consumption of an approved host request (`approved -> linked`).
async fn handle_claim_host_request(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(req): Json<HostRequestProofPayload>,
) -> Result<Json<EnvironmentLinkResponse>, ApiError> {
    let raw_proof = req.proof.as_deref().ok_or_else(|| {
        ApiError::bad_request("invalid_proof", "Environment link proof is required.")
    })?;
    let row = state
        .db
        .get_host_request(&id)
        .map_err(ApiError::internal)?
        .ok_or_else(|| ApiError::not_found("host_request_not_found", "Host request not found."))?;
    let now = now_epoch_secs();
    let eff = row.effective_status(now);
    let Some(approver_user_id) = row.approver_user_id.clone() else {
        return Err(ApiError::conflict(
            "host_request_conflict",
            &eff,
            format!("Host request is {eff}, not approved."),
        ));
    };
    if eff != "approved" {
        return Err(ApiError::conflict(
            "host_request_conflict",
            &eff,
            format!("Host request is already {eff}."),
        ));
    }

    let (verified, host_tp) =
        verify_and_consume_host_link_proof(&state, &approver_user_id, raw_proof, true)?;
    if verified.environment_id != row.environment_id || host_tp != row.host_key_thumbprint {
        return Err(ApiError::bad_request(
            "key_mismatch",
            "Proof environmentId or key does not match approved host request.",
        ));
    }

    // Atomically spend approval once (`approved -> linked`).
    let spent = state
        .db
        .spend_approved_host_request(&id, &row.environment_id, &row.host_key_thumbprint, now)
        .map_err(ApiError::internal)?;
    if spent.is_none() {
        return Err(ApiError::conflict(
            "host_request_conflict",
            "linked",
            "Host request approval was already consumed.",
        ));
    }

    let resp = complete_environment_link(
        &state,
        &approver_user_id,
        &verified,
        Some(&row.reported.host_name),
        row.managed_tunnels_enabled,
        true,
        false,
        None,
    )?;
    Ok(Json(resp))
}

// ---------------------------------------------------------------------------
// 6. Outbound Multiplexed Reverse Tunnel Hub & Data-Plane Proxy
// ---------------------------------------------------------------------------

async fn handle_tunnel_connect(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Result<Response, ApiError> {
    let cred = authenticate_environment_bearer(&state, &headers)?;
    let raw_proof = headers
        .get("x-kivio-tunnel-proof")
        .and_then(|v| v.to_str().ok())
        .ok_or_else(|| {
            ApiError::unauthorized(
                "missing_tunnel_proof",
                "Missing X-Kivio-Tunnel-Proof Ed25519 JWT header.",
            )
        })?;

    let now = now_epoch_secs();
    let expected_iss = env_issuer(&cred.environment_id);
    let opts = JwtVerifyOptions::new(
        &cred.environment_public_key,
        TUNNEL_AUTH_TYP,
        &expected_iss,
        &state.config.public_url.relay_issuer,
        now,
    );
    let verified: TunnelAuthClaims = verify_ed25519_jwt(raw_proof, &opts)
        .map_err(|e| ApiError::jwt_proof_error("tunnel_proof_invalid", e))?;
    if verified.environment_id != cred.environment_id || verified.sub != cred.environment_id {
        return Err(ApiError::unauthorized(
            "tunnel_proof_invalid",
            "Tunnel proof environmentId mismatch.",
        ));
    }

    let host_tp = host_key_thumbprint(&cred.environment_public_key).unwrap_or_default();
    let replay_exp = verified.exp.min(verified.iat + 300) + 61;
    let fresh = state
        .db
        .consume_proof_jti(
            &format!("tunnel:{host_tp}"),
            &verified.jti,
            verified.iat,
            replay_exp,
        )
        .map_err(ApiError::internal)?;
    if !fresh {
        return Err(ApiError::unauthorized(
            "replayed_nonce",
            "Tunnel proof jti was already consumed.",
        ));
    }

    let generation = state
        .db
        .claim_tunnel_connect_generation(
            &cred.user_id,
            &cred.environment_id,
            verified.update_restart,
        )
        .map_err(ApiError::internal)?;

    let state_for_ws = Arc::clone(&state);
    let env_id = cred.environment_id;
    let user_id = cred.user_id;

    Ok(ws.on_upgrade(move |socket| async move {
        let drain_state = Arc::clone(&state_for_ws);
        let drain_env = env_id.clone();
        state_for_ws
            .tunnel_hub
            .run_host_tunnel_socket(
                state_for_ws.db.clone(),
                env_id,
                user_id,
                generation,
                socket,
                move |_ready_session| {
                    tokio::spawn(async move {
                        drain_held_webhooks(&drain_state, &drain_env).await;
                    });
                },
            )
            .await;
    }))
}

async fn handle_tunnel_proxy_root(
    State(state): State<Arc<AppState>>,
    Path(environment_id): Path<String>,
    req: Request,
) -> Result<Response, ApiError> {
    proxy_to_environment_tunnel(state, environment_id, "/".to_string(), req).await
}

async fn handle_tunnel_proxy_subpath(
    State(state): State<Arc<AppState>>,
    Path((environment_id, tail)): Path<(String, String)>,
    req: Request,
) -> Result<Response, ApiError> {
    let subpath = if tail.starts_with('/') {
        tail
    } else {
        format!("/{tail}")
    };
    proxy_to_environment_tunnel(state, environment_id, subpath, req).await
}

fn build_tunnel_forwarded_headers(
    state: &AppState,
    environment_id: &str,
    subpath_without_query: &str,
    incoming: &HeaderMap,
) -> Vec<(String, String)> {
    let mut out = Vec::with_capacity(incoming.len() + 5);
    for (name, val) in incoming {
        let name_str = name.as_str();
        if is_hop_by_hop_header(name_str)
            || name_str.eq_ignore_ascii_case("host")
            || name_str.eq_ignore_ascii_case("x-forwarded-proto")
            || name_str.eq_ignore_ascii_case("x-forwarded-host")
            || name_str.eq_ignore_ascii_case("x-forwarded-prefix")
            || name_str.eq_ignore_ascii_case("x-kivio-original-url")
            || name_str.eq_ignore_ascii_case(HOOK_DELIVERY_HEADER)
        {
            continue;
        }
        if let Ok(v) = val.to_str() {
            out.push((name_str.to_string(), v.to_string()));
        }
    }
    let pub_url = &state.config.public_url;
    out.push(("host".to_string(), pub_url.host_authority.clone()));
    out.push((
        "x-forwarded-host".to_string(),
        pub_url.host_authority.clone(),
    ));
    out.push(("x-forwarded-proto".to_string(), pub_url.scheme.clone()));
    out.push((
        "x-forwarded-prefix".to_string(),
        pub_url.tunnel_forwarded_prefix(environment_id),
    ));
    out.push((
        "x-kivio-original-url".to_string(),
        pub_url.tunnel_original_url(environment_id, subpath_without_query),
    ));
    out
}

async fn proxy_to_environment_tunnel(
    state: Arc<AppState>,
    environment_id: String,
    subpath: String,
    req: Request,
) -> Result<Response, ApiError> {
    let link = state
        .db
        .get_active_link_by_environment(&environment_id)
        .map_err(ApiError::internal)?;
    let offline_reason = link
        .as_ref()
        .and_then(|l| l.tunnel_released_at.as_ref())
        .map(|_| "tunnel_released".to_string());

    let Some(session) = state.tunnel_hub.get(&environment_id) else {
        return Err(ApiError::tunnel_unavailable(
            "tunnel_down",
            offline_reason,
            "Host reverse tunnel is not connected.",
        ));
    };

    let path_and_query = match req.uri().query() {
        Some(q) if !q.is_empty() => format!("{subpath}?{q}"),
        _ => subpath.clone(),
    };

    let is_ws_upgrade = req
        .headers()
        .get(header::UPGRADE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.eq_ignore_ascii_case("websocket"));

    if is_ws_upgrade {
        let (mut parts, _body) = req.into_parts();
        let forwarded_headers =
            build_tunnel_forwarded_headers(&state, &environment_id, &subpath, &parts.headers);
        let subprotocols: Vec<String> = parts
            .headers
            .get_all("sec-websocket-protocol")
            .iter()
            .filter_map(|v| v.to_str().ok())
            .flat_map(|s| s.split(','))
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();

        let ws_upgrade = WebSocketUpgrade::from_request_parts(&mut parts, &state)
            .await
            .map_err(|e| ApiError::bad_request("invalid_websocket_upgrade", e.to_string()))?;

        let mut tunnel_stream = session.open_stream().map_err(|_| {
            ApiError::tunnel_unavailable(
                "tunnel_down",
                offline_reason.clone(),
                "Host tunnel closed.",
            )
        })?;
        session
            .send_frame(TunnelFrame::WsOpen {
                stream_id: tunnel_stream.stream_id,
                path_and_query,
                headers: forwarded_headers,
                subprotocols,
            })
            .await
            .map_err(|_| {
                ApiError::tunnel_unavailable(
                    "tunnel_down",
                    offline_reason.clone(),
                    "Host tunnel closed during WS open.",
                )
            })?;

        let ack = tokio::time::timeout(Duration::from_secs(15), tunnel_stream.recv())
            .await
            .map_err(|_| ApiError::tunnel_timeout("Timed out waiting for host WsOpenAck."))?
            .ok_or_else(|| {
                ApiError::tunnel_unavailable(
                    "tunnel_down",
                    None,
                    "Host tunnel closed before WsOpenAck.",
                )
            })?;

        match ack {
            InboundStreamEvent::WsOpenAck {
                status,
                selected_subprotocol,
                headers: ack_headers,
            } => {
                if status != 101 {
                    let st = StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_GATEWAY);
                    let mut resp = Response::new(Body::empty());
                    *resp.status_mut() = st;
                    for (k, v) in ack_headers {
                        if let (Ok(hn), Ok(hv)) = (
                            header::HeaderName::from_bytes(k.as_bytes()),
                            header::HeaderValue::from_str(&v),
                        ) {
                            resp.headers_mut().append(hn, hv);
                        }
                    }
                    return Ok(resp);
                }
                let ws_upgrade = if let Some(proto) = selected_subprotocol {
                    ws_upgrade.protocols([proto])
                } else {
                    ws_upgrade
                };
                return Ok(ws_upgrade.on_upgrade(move |client_socket| {
                    bridge_client_websocket_over_tunnel(client_socket, tunnel_stream)
                }));
            }
            InboundStreamEvent::Reset { reason } => {
                return Err(ApiError::tunnel_unavailable(
                    "origin_unreachable",
                    None,
                    format!("Host rejected WebSocket open: {reason}"),
                ))
            }
            _ => {
                return Err(ApiError::tunnel_unavailable(
                    "invalid_response",
                    None,
                    "Unexpected frame while awaiting WsOpenAck.",
                ))
            }
        }
    }

    let method = req.method().as_str().to_string();
    let forwarded_headers =
        build_tunnel_forwarded_headers(&state, &environment_id, &subpath, req.headers());
    forward_streaming_http_over_tunnel(
        session,
        method,
        path_and_query,
        forwarded_headers,
        req.into_body(),
        offline_reason,
    )
    .await
}

// ---------------------------------------------------------------------------
// 7. Redacted Agent Activity & Bounded Offline Webhooks
// ---------------------------------------------------------------------------

async fn handle_activity_publish(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<ActivityPublishRequest>,
) -> Result<Json<OkResponse>, ApiError> {
    let cred = authenticate_environment_bearer(&state, &headers)?;
    if req.environment_id != cred.environment_id {
        return Err(ApiError::unauthorized(
            "environment_mismatch",
            "Activity publish environmentId does not match credential.",
        ));
    }

    let now = now_epoch_secs();
    let expected_iss = env_issuer(&cred.environment_id);
    let opts = JwtVerifyOptions::new(
        &cred.environment_public_key,
        ACTIVITY_PUBLISH_TYP,
        &expected_iss,
        &state.config.public_url.relay_issuer,
        now,
    );
    let verified: ActivityPublishClaims = verify_ed25519_jwt(&req.proof, &opts)
        .map_err(|e| ApiError::jwt_proof_error("agent_activity_publish_proof_invalid", e))?;

    if verified.environment_id != req.environment_id
        || verified.thread_id != req.thread_id
        || verified.state != req.state
    {
        return Err(ApiError::unauthorized(
            "invalid_signature_or_payload",
            "Activity proof payload does not match request body.",
        ));
    }
    if let Some(s) = req.state.as_ref() {
        if s.environment_id != req.environment_id || s.thread_id != req.thread_id {
            return Err(ApiError::bad_request(
                "invalid_activity_state",
                "Activity state IDs do not match outer request.",
            ));
        }
    }

    let host_tp = host_key_thumbprint(&cred.environment_public_key).unwrap_or_default();
    let replay_exp = verified.exp.min(verified.iat + 300) + 61;
    let fresh = state
        .db
        .consume_proof_jti(
            &format!("activity:{host_tp}"),
            &verified.jti,
            verified.iat,
            replay_exp,
        )
        .map_err(ApiError::internal)?;
    if !fresh {
        return Err(ApiError::unauthorized(
            "replayed_nonce",
            "Activity publish proof jti was already consumed.",
        ));
    }

    state
        .db
        .upsert_or_remove_agent_activity(
            &cred.environment_id,
            &cred.environment_public_key,
            &req.thread_id,
            req.state.as_ref(),
        )
        .map_err(ApiError::internal)?;

    Ok(Json(OkResponse { ok: true }))
}

async fn handle_activity_list(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<Json<ActivityListResponse>, ApiError> {
    let (session, _, _) = authenticate_user(&state, &headers, "GET", "/api/v1/activity")?;
    let activities = state
        .db
        .list_agent_activity_for_user(&session.user.user_id)
        .map_err(ApiError::internal)?;
    let active_count = activities
        .iter()
        .filter(|a| {
            matches!(
                a.phase,
                AgentAwarenessPhase::Starting
                    | AgentAwarenessPhase::Running
                    | AgentAwarenessPhase::WaitingForApproval
                    | AgentAwarenessPhase::WaitingForInput
            )
        })
        .count();
    let updated_at = activities.first().map(|a| a.updated_at.clone());
    let items = activities.clone();
    Ok(Json(ActivityListResponse {
        active_count,
        updated_at,
        activities,
        items,
    }))
}

fn sign_hook_delivery_header(
    state: &AppState,
    environment_id: &str,
    hook_id: &str,
    delivery_id: &str,
    received_at: &str,
) -> Result<String, String> {
    let now = now_epoch_secs();
    let claims = HookDeliveryClaims {
        iss: state.config.public_url.relay_issuer.clone(),
        aud: env_issuer(environment_id),
        sub: environment_id.to_string(),
        jti: Uuid::new_v4().to_string(),
        iat: now,
        exp: now + 300,
        environment_id: environment_id.to_string(),
        delivery_id: delivery_id.to_string(),
        received_at: received_at.to_string(),
        hook_id: hook_id.to_string(),
    };
    state
        .signer
        .keypair()
        .sign_jwt(HOOK_DELIVERY_TYP, &claims)
        .map_err(|e| e.to_string())
}

async fn handle_webhook_root(
    State(state): State<Arc<AppState>>,
    Path((environment_id, hook_id)): Path<(String, String)>,
    method: Method,
    headers: HeaderMap,
    uri: axum::http::Uri,
    body: Bytes,
) -> Result<Response, ApiError> {
    let subpath = format!("/hooks/{hook_id}");
    process_webhook(state, environment_id, hook_id, subpath, method, headers, uri, body).await
}

async fn handle_webhook_subpath(
    State(state): State<Arc<AppState>>,
    Path((environment_id, hook_id, rest)): Path<(String, String, String)>,
    method: Method,
    headers: HeaderMap,
    uri: axum::http::Uri,
    body: Bytes,
) -> Result<Response, ApiError> {
    let tail = rest.trim_start_matches('/');
    let subpath = format!("/hooks/{hook_id}/{tail}");
    process_webhook(state, environment_id, hook_id, subpath, method, headers, uri, body).await
}

#[allow(clippy::too_many_arguments)]
async fn process_webhook(
    state: Arc<AppState>,
    environment_id: String,
    hook_id: String,
    subpath: String,
    method: Method,
    headers: HeaderMap,
    uri: axum::http::Uri,
    body: Bytes,
) -> Result<Response, ApiError> {
    let link = state
        .db
        .get_active_link_by_environment(&environment_id)
        .map_err(ApiError::internal)?
        .ok_or_else(|| {
            ApiError::not_found("environment_not_found", "Unknown webhook environment.")
        })?;

    let delivery_id = format!("whd_{}", Uuid::new_v4().simple());
    let received_at = now_iso();
    let query = uri.query().unwrap_or("").to_string();

    let mut clean_headers = Vec::new();
    for (k, v) in &headers {
        let ks = k.as_str();
        if is_hop_by_hop_header(ks)
            || ks.eq_ignore_ascii_case("host")
            || ks.eq_ignore_ascii_case(HOOK_DELIVERY_HEADER)
        {
            continue;
        }
        if let Ok(vs) = v.to_str() {
            clean_headers.push((ks.to_string(), vs.to_string()));
        }
    }

    if state.tunnel_hub.get(&environment_id).is_some() {
        let delivery_jwt = sign_hook_delivery_header(
            &state,
            &environment_id,
            &hook_id,
            &delivery_id,
            &received_at,
        )
        .map_err(ApiError::internal)?;
        let mut live_headers = clean_headers.clone();
        live_headers.push((HOOK_DELIVERY_HEADER.to_string(), delivery_jwt));
        let path_and_query = if query.is_empty() {
            subpath.clone()
        } else {
            format!("{subpath}?{query}")
        };
        if let Ok((status, res_body)) = state
            .tunnel_hub
            .dispatch_buffered_http(
                &environment_id,
                method.as_str(),
                &path_and_query,
                live_headers,
                body.to_vec(),
                Duration::from_secs(15),
            )
            .await
        {
            let st = StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_GATEWAY);
            return Ok((st, res_body).into_response());
        }
    }

    // Tunnel is offline (or disconnected mid-flight): hold in bounded SQLite inbox if enabled.
    if !link.hold_webhooks_while_offline {
        return Err(ApiError::tunnel_unavailable(
            "tunnel_down",
            link.tunnel_released_at
                .map(|_| "tunnel_released".to_string()),
            "Environment is offline and holdWebhooksWhileOffline is disabled.",
        ));
    }

    match state
        .db
        .enqueue_held_webhook(
            &delivery_id,
            &environment_id,
            &hook_id,
            &subpath,
            &query,
            method.as_str(),
            &clean_headers,
            &body,
        )
        .map_err(ApiError::internal)?
    {
        Ok(()) => Ok((
            StatusCode::ACCEPTED,
            Json(WebhookQueuedResponse {
                ok: true,
                queued: true,
                delivery_id,
            }),
        )
            .into_response()),
        Err("payload_too_large") => Err(ApiError::new(
            StatusCode::PAYLOAD_TOO_LARGE,
            "webhook_payload_too_large",
            "payload_too_large",
            "Webhook payload exceeds offline inbox size limit.",
        )),
        Err("inbox_full" | "hook_inbox_full") => Err(ApiError::too_many_requests(
            "webhook_inbox_full",
            "Offline webhook inbox capacity reached for this environment.",
        )),
        Err(other) => Err(ApiError::bad_request(other, "Could not hold webhook.")),
    }
}

async fn handle_wake_hooks(
    State(state): State<Arc<AppState>>,
    Path(environment_id): Path<String>,
    headers: HeaderMap,
) -> Result<Json<OkResponse>, ApiError> {
    let cred = authenticate_environment_bearer(&state, &headers)?;
    if cred.environment_id != environment_id {
        return Err(ApiError::forbidden(
            "not_authorized",
            "environment_mismatch",
            "Credential does not match environmentId.",
        ));
    }
    let drain_state = Arc::clone(&state);
    tokio::spawn(async move {
        drain_held_webhooks(&drain_state, &environment_id).await;
    });
    Ok(Json(OkResponse { ok: true }))
}

struct DrainGuard<'a> {
    state: &'a AppState,
    env_id: String,
}

impl Drop for DrainGuard<'_> {
    fn drop(&mut self) {
        self.state.draining_hook_envs.lock().remove(&self.env_id);
    }
}

pub async fn drain_held_webhooks(state: &AppState, environment_id: &str) {
    {
        let mut active = state.draining_hook_envs.lock();
        if !active.insert(environment_id.to_string()) {
            return;
        }
    }
    let _guard = DrainGuard {
        state,
        env_id: environment_id.to_string(),
    };

    loop {
        if state.tunnel_hub.get(environment_id).is_none() {
            break;
        }
        let Ok(batch) = state
            .db
            .peek_held_webhooks(environment_id, 20, now_epoch_secs())
        else {
            break;
        };
        if batch.is_empty() {
            break;
        }
        for item in batch {
            let Ok(delivery_jwt) = sign_hook_delivery_header(
                state,
                &item.environment_id,
                &item.hook_id,
                &item.delivery_id,
                &item.received_at,
            ) else {
                break;
            };
            let mut headers = item.headers;
            headers.push((HOOK_DELIVERY_HEADER.to_string(), delivery_jwt));
            let path_and_query = if item.query.is_empty() {
                item.subpath
            } else {
                format!("{}?{}", item.subpath, item.query)
            };
            match state
                .tunnel_hub
                .dispatch_buffered_http(
                    environment_id,
                    &item.method,
                    &path_and_query,
                    headers,
                    item.body,
                    Duration::from_secs(15),
                )
                .await
            {
                Ok((status, _)) if status < 500 => {
                    let _ = state.db.delete_held_webhook(item.seq);
                }
                _ => {
                    // Stop draining on transient failure/disconnect; remaining items stay queued in order.
                    return;
                }
            }
        }
    }
}
