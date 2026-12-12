use axum::extract::State;
use axum::http::{header, HeaderMap, StatusCode};
use axum::routing::{get, post};
use axum::{Form, Json, Router};
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use kivio_link_proto::*;
use kivio_link_server::{
    start_server, LinkDatabase, PublicUrlConfig, RunningLinkServer, ServerConfig,
};
use rusqlite::Connection;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::Arc;
use tempfile::TempDir;
use tokio::net::TcpListener;
use tokio::sync::Mutex;
use url::Url;

#[derive(Clone, Default)]
struct MockOAuthState {
    /// Maps issued authorization `code` -> expected PKCE S256 `code_challenge`.
    expected_pkce_challenges: Arc<Mutex<HashMap<String, String>>>,
    google_userinfo_by_token: Arc<Mutex<HashMap<String, Value>>>,
    github_user_by_token: Arc<Mutex<HashMap<String, Value>>>,
    github_emails_by_token: Arc<Mutex<HashMap<String, Value>>>,
    code_to_token: Arc<Mutex<HashMap<String, String>>>,
}

async fn spawn_mock_oauth_provider() -> (String, MockOAuthState, tokio::task::JoinHandle<()>) {
    let mock_state = MockOAuthState::default();
    let app = Router::new()
        .route("/google/token", post(handle_mock_google_token))
        .route("/google/userinfo", get(handle_mock_google_userinfo))
        .route("/github/access_token", post(handle_mock_github_token))
        .route("/github/api/user", get(handle_mock_github_user))
        .route("/github/api/user/emails", get(handle_mock_github_emails))
        .with_state(mock_state.clone());

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (format!("http://{addr}"), mock_state, handle)
}

async fn handle_mock_google_token(
    State(state): State<MockOAuthState>,
    Form(form): Form<HashMap<String, String>>,
) -> (StatusCode, Json<Value>) {
    assert_eq!(
        form.get("grant_type").map(String::as_str),
        Some("authorization_code")
    );
    assert_eq!(
        form.get("client_id").map(String::as_str),
        Some("google-test-client-id")
    );
    assert_eq!(
        form.get("client_secret").map(String::as_str),
        Some("google-test-client-secret")
    );
    let Some(code) = form.get("code") else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "invalid_request" })),
        );
    };
    let Some(verifier) = form.get("code_verifier") else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "missing_pkce_verifier" })),
        );
    };

    if let Some(expected_challenge) = state.expected_pkce_challenges.lock().await.get(code) {
        let computed = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
        if &computed != expected_challenge {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({
                    "error": "invalid_grant",
                    "error_description": "PKCE code_verifier mismatch"
                })),
            );
        }
    }

    let Some(tok) = state.code_to_token.lock().await.get(code).cloned() else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "invalid_grant" })),
        );
    };

    (
        StatusCode::OK,
        Json(json!({
            "access_token": tok,
            "token_type": "Bearer",
            "expires_in": 3600
        })),
    )
}

fn extract_bearer(headers: &HeaderMap) -> Option<String> {
    let raw = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    raw.strip_prefix("Bearer ").map(|s| s.trim().to_string())
}

async fn handle_mock_google_userinfo(
    State(state): State<MockOAuthState>,
    headers: HeaderMap,
) -> (StatusCode, Json<Value>) {
    let Some(tok) = extract_bearer(&headers) else {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "error": "unauthorized" })),
        );
    };
    let Some(payload) = state.google_userinfo_by_token.lock().await.get(&tok).cloned() else {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "error": "invalid_token" })),
        );
    };
    (StatusCode::OK, Json(payload))
}

async fn handle_mock_github_token(
    State(state): State<MockOAuthState>,
    headers: HeaderMap,
    Form(form): Form<HashMap<String, String>>,
) -> (StatusCode, Json<Value>) {
    assert_eq!(
        headers.get(header::USER_AGENT).and_then(|v| v.to_str().ok()),
        Some("kivio-link-server")
    );
    assert_eq!(
        form.get("client_id").map(String::as_str),
        Some("github-test-client-id")
    );
    assert_eq!(
        form.get("client_secret").map(String::as_str),
        Some("github-test-client-secret")
    );
    let Some(code) = form.get("code") else {
        return (
            StatusCode::OK,
            Json(json!({ "error": "bad_verification_code" })),
        );
    };
    let Some(verifier) = form.get("code_verifier") else {
        return (
            StatusCode::OK,
            Json(json!({ "error": "missing_code_verifier" })),
        );
    };
    if let Some(expected_challenge) = state.expected_pkce_challenges.lock().await.get(code) {
        let computed = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
        assert_eq!(&computed, expected_challenge, "GitHub PKCE S256 mismatch");
    }
    let Some(tok) = state.code_to_token.lock().await.get(code).cloned() else {
        return (
            StatusCode::OK,
            Json(json!({
                "error": "bad_verification_code",
                "error_description": "The code passed is incorrect or expired."
            })),
        );
    };
    (
        StatusCode::OK,
        Json(json!({
            "access_token": tok,
            "token_type": "bearer",
            "scope": "read:user,user:email"
        })),
    )
}

async fn handle_mock_github_user(
    State(state): State<MockOAuthState>,
    headers: HeaderMap,
) -> (StatusCode, Json<Value>) {
    assert_eq!(
        headers.get(header::USER_AGENT).and_then(|v| v.to_str().ok()),
        Some("kivio-link-server")
    );
    assert_eq!(
        headers.get(header::ACCEPT).and_then(|v| v.to_str().ok()),
        Some("application/vnd.github+json")
    );
    let Some(tok) = extract_bearer(&headers) else {
        return (StatusCode::UNAUTHORIZED, Json(json!({ "message": "Bad credentials" })));
    };
    let Some(payload) = state.github_user_by_token.lock().await.get(&tok).cloned() else {
        return (StatusCode::UNAUTHORIZED, Json(json!({ "message": "Bad credentials" })));
    };
    (StatusCode::OK, Json(payload))
}

async fn handle_mock_github_emails(
    State(state): State<MockOAuthState>,
    headers: HeaderMap,
) -> (StatusCode, Json<Value>) {
    assert_eq!(
        headers.get(header::USER_AGENT).and_then(|v| v.to_str().ok()),
        Some("kivio-link-server")
    );
    assert_eq!(
        headers.get(header::ACCEPT).and_then(|v| v.to_str().ok()),
        Some("application/vnd.github+json")
    );
    let Some(tok) = extract_bearer(&headers) else {
        return (StatusCode::UNAUTHORIZED, Json(json!({ "message": "Bad credentials" })));
    };
    let Some(payload) = state.github_emails_by_token.lock().await.get(&tok).cloned() else {
        return (StatusCode::UNAUTHORIZED, Json(json!({ "message": "Bad credentials" })));
    };
    (StatusCode::OK, Json(payload))
}

async fn spawn_oauth_relay(
    temp_dir: &TempDir,
    subpath: &str,
    mock_base: Option<&str>,
) -> RunningLinkServer {
    let probe = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr: SocketAddr = probe.local_addr().unwrap();
    drop(probe);

    let public_raw = format!("http://{addr}{subpath}");
    let mut config = ServerConfig::new(
        addr,
        temp_dir.path().join("private/kivio-link.sqlite"),
        temp_dir.path().join("private/cloud_mint_key.json"),
        PublicUrlConfig::parse(&public_raw).unwrap(),
    );
    // Notice `config.allow_password_auth` stays at its default (`false`)!
    if let Some(base) = mock_base {
        config.google_client_id = Some("google-test-client-id".to_string());
        config.google_client_secret = Some("google-test-client-secret".to_string());
        config.google_auth_url = format!("{base}/google/authorize");
        config.google_token_url = format!("{base}/google/token");
        config.google_userinfo_url = format!("{base}/google/userinfo");

        config.github_client_id = Some("github-test-client-id".to_string());
        config.github_client_secret = Some("github-test-client-secret".to_string());
        config.github_auth_url = format!("{base}/github/authorize");
        config.github_token_url = format!("{base}/github/access_token");
        config.github_api_base_url = format!("{base}/github/api");
    }

    start_server(config).await.expect("start kivio-link-server")
}

fn no_redirect_client() -> reqwest::Client {
    kivio_link_server::config::ensure_rustls_crypto_provider();
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap()
}

#[tokio::test]
async fn password_auth_disabled_by_default_and_provider_discovery_endpoints() {
    let tmp = TempDir::new().unwrap();
    let server = spawn_oauth_relay(&tmp, "/kivio-link", None).await;
    let base = server.state.config.public_url.relay_issuer.clone();
    let root = format!("http://{}", server.local_addr);
    let http = no_redirect_client();

    // 1. Both `/api/v1/status` and `/api/v1/auth/providers` report passwordAuthEnabled=false and unconfigured providers
    let status: RelayStatusResponse = http
        .get(format!("{base}/api/v1/status"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(!status.password_auth_enabled);
    assert_eq!(
        status.oauth_providers,
        vec![
            OAuthProviderStatus {
                id: "google".to_string(),
                enabled: false,
            },
            OAuthProviderStatus {
                id: "github".to_string(),
                enabled: false,
            },
        ]
    );

    let providers: AuthProvidersResponse = http
        .get(format!("{root}/api/v1/auth/providers"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(!providers.password_auth_enabled);
    assert_eq!(providers.oauth_providers, status.oauth_providers);

    // 2. Register & Login return 403 `password_auth_disabled` (even with empty body or valid credentials payload)
    for endpoint in [
        format!("{base}/api/v1/auth/register"),
        format!("{root}/api/v1/auth/register"),
        format!("{base}/api/v1/auth/login"),
    ] {
        let res = http
            .post(&endpoint)
            .json(&json!({
                "email": "blocked@example.com",
                "password": "correct-horse-battery-staple"
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::FORBIDDEN, "POST {endpoint}");
        let err: RelayApiErrorDto = res.json().await.unwrap();
        assert_eq!(err.code, "password_auth_disabled");
        assert_eq!(
            err.message.as_deref(),
            Some("Use Google or GitHub sign-in.")
        );
    }

    let empty_body_reg = http
        .post(format!("{base}/api/v1/auth/register"))
        .send()
        .await
        .unwrap();
    assert_eq!(empty_body_reg.status(), StatusCode::FORBIDDEN);

    // 3. Starting an unconfigured OAuth provider returns 503 `oauth_provider_not_configured`
    for start_path in ["google/start", "github/start"] {
        let res = http
            .get(format!("{base}/api/v1/auth/{start_path}"))
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::SERVICE_UNAVAILABLE);
        let err: RelayApiErrorDto = res.json().await.unwrap();
        assert_eq!(err.code, "oauth_provider_not_configured");
    }

    // 4. Public root returns 404 (not exposed), and `/device` renders minimal Google/GitHub device card with zero password form
    let root_res = http.get(format!("{base}/")).send().await.unwrap();
    assert_eq!(root_res.status(), StatusCode::NOT_FOUND);

    let html = http
        .get(format!("{base}/device"))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(html.contains("Continue with Google"));
    assert!(html.contains("Continue with GitHub"));
    assert!(html.contains("使用 Google 继续"));
    assert!(html.contains("使用 GitHub 继续"));
    assert!(!html.contains("type=\"password\""));

    server.shutdown().await;
}

#[tokio::test]
async fn google_oauth_pkce_exchange_device_user_code_and_unverified_rejection() {
    let (mock_base, mock_state, mock_handle) = spawn_mock_oauth_provider().await;
    let tmp = TempDir::new().unwrap();
    let server = spawn_oauth_relay(&tmp, "/kivio-link", Some(&mock_base)).await;
    let base = server.state.config.public_url.relay_issuer.clone();
    let http = no_redirect_client();

    // Verify status reports both providers enabled
    let status: RelayStatusResponse = http
        .get(format!("{base}/api/v1/status"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(!status.password_auth_enabled);
    assert!(status
        .oauth_providers
        .iter()
        .all(|p| (p.id == "google" || p.id == "github") && p.enabled));

    // 1. Start a Desktop/CLI Device Flow grant first to test `?user_code=` end-to-end
    let device_grant: DeviceAuthResponse = http
        .post(format!("{base}/oauth/device"))
        .json(&json!({ "client_id": "kivio-desktop", "scope": "environments:all" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();

    // 2. Hit `GET /kivio-link/api/v1/auth/google/start?user_code=<CODE>`
    let start_res = http
        .get(format!(
            "{base}/api/v1/auth/google/start?user_code={}",
            device_grant.user_code
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(start_res.status(), StatusCode::FOUND);
    let loc = start_res
        .headers()
        .get(header::LOCATION)
        .unwrap()
        .to_str()
        .unwrap();
    let parsed_auth = Url::parse(loc).unwrap();
    assert_eq!(parsed_auth.path(), "/google/authorize");
    let query_map: HashMap<String, String> = parsed_auth.query_pairs().into_owned().collect();
    assert_eq!(query_map.get("client_id").unwrap(), "google-test-client-id");
    assert_eq!(query_map.get("scope").unwrap(), "openid email profile");
    assert_eq!(query_map.get("code_challenge_method").unwrap(), "S256");
    assert_eq!(
        query_map.get("redirect_uri").unwrap(),
        &format!("{base}/api/v1/auth/google/callback")
    );
    let oauth_state = query_map.get("state").unwrap().clone();
    let pkce_challenge = query_map.get("code_challenge").unwrap().clone();

    // Register mock Google code + verified OIDC userinfo
    mock_state
        .expected_pkce_challenges
        .lock()
        .await
        .insert("g_code_verified".to_string(), pkce_challenge);
    mock_state
        .code_to_token
        .lock()
        .await
        .insert("g_code_verified".to_string(), "g_tok_verified".to_string());
    mock_state.google_userinfo_by_token.lock().await.insert(
        "g_tok_verified".to_string(),
        json!({
            "sub": "google-sub-10001",
            "email": "Alice.Verified@Example.com",
            "email_verified": true,
            "name": "Alice Google",
            "picture": "https://lh3.googleusercontent.com/a/alice"
        }),
    );

    // 3. Callback exchanges code + PKCE verifier, links user, and redirects 302 with `?user_code=...#oauth_code=...`
    let cb_res = http
        .get(format!(
            "{base}/api/v1/auth/google/callback?code=g_code_verified&state={oauth_state}"
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(cb_res.status(), StatusCode::FOUND);
    let cb_loc = cb_res
        .headers()
        .get(header::LOCATION)
        .unwrap()
        .to_str()
        .unwrap();
    assert!(
        cb_loc.starts_with(&format!(
            "{base}/device?user_code={}#oauth_code=",
            device_grant.user_code
        )),
        "unexpected callback redirect: {cb_loc}"
    );
    let parsed_cb = Url::parse(cb_loc).unwrap();
    let frag_pairs: HashMap<String, String> =
        url::form_urlencoded::parse(parsed_cb.fragment().unwrap().as_bytes())
            .into_owned()
            .collect();
    let exchange_code = frag_pairs.get("oauth_code").unwrap().clone();

    // Replaying the consumed `oauth_state` must fail immediately
    let replay_state_res = http
        .get(format!(
            "{base}/api/v1/auth/google/callback?code=g_code_verified&state={oauth_state}"
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(replay_state_res.status(), StatusCode::BAD_REQUEST);

    // 4. Exchange 60s single-use `oauth_exchange_code` via `POST /api/v1/auth/exchange`
    let session_res: AuthSessionResponse = http
        .post(format!("{base}/api/v1/auth/exchange"))
        .json(&OAuthExchangeRequest {
            code: exchange_code.clone(),
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(session_res.token_type, "Bearer");
    assert_eq!(session_res.user.email, "alice.verified@example.com");
    assert_eq!(
        session_res.user.display_name.as_deref(),
        Some("Alice Google")
    );
    assert_eq!(session_res.user.auth_provider.as_deref(), Some("google"));
    assert_eq!(
        session_res.user.avatar_url.as_deref(),
        Some("https://lh3.googleusercontent.com/a/alice")
    );
    assert!(session_res.user.email_verified);

    // Replaying the single-use `oauth_exchange_code` must fail
    let replay_exchange = http
        .post(format!("{base}/api/v1/auth/exchange"))
        .json(&OAuthExchangeRequest {
            code: exchange_code,
        })
        .send()
        .await
        .unwrap();
    assert_eq!(replay_exchange.status(), StatusCode::BAD_REQUEST);

    // Password authentication on the newly created OAuth account must never succeed even in DB layer
    assert!(server
        .state
        .db
        .authenticate_user("alice.verified@example.com", "")
        .unwrap()
        .is_none());

    // 5. Complete the 1-click Desktop/CLI Device Flow approval with the exchanged Bearer session
    let approved: DeviceApproveResponse = http
        .post(format!("{base}/oauth/device/approve"))
        .bearer_auth(&session_res.access_token)
        .json(&json!({ "user_code": device_grant.user_code }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(approved.ok);

    let device_tok: OAuthTokenResponse = http
        .post(format!("{base}/oauth/token"))
        .json(&json!({
            "grant_type": "urn:ietf:params:oauth:grant-type:device_code",
            "device_code": device_grant.device_code
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let me: MeResponse = http
        .get(format!("{base}/api/v1/auth/me"))
        .bearer_auth(&device_tok.access_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(me.user.user_id, session_res.user.user_id);
    assert_eq!(me.user.email, "alice.verified@example.com");

    // 6. Verify Google userinfo with `email_verified: false` is strictly rejected with 403
    let start_unverified = http
        .get(format!("{base}/api/v1/auth/google/start"))
        .send()
        .await
        .unwrap();
    let unv_url = Url::parse(
        start_unverified
            .headers()
            .get(header::LOCATION)
            .unwrap()
            .to_str()
            .unwrap(),
    )
    .unwrap();
    let unv_q: HashMap<String, String> = unv_url.query_pairs().into_owned().collect();
    mock_state
        .expected_pkce_challenges
        .lock()
        .await
        .insert("g_code_unverified".to_string(), unv_q["code_challenge"].clone());
    mock_state
        .code_to_token
        .lock()
        .await
        .insert("g_code_unverified".to_string(), "g_tok_unverified".to_string());
    mock_state.google_userinfo_by_token.lock().await.insert(
        "g_tok_unverified".to_string(),
        json!({
            "sub": "google-sub-unverified",
            "email": "victim@example.com",
            "email_verified": false,
            "name": "Attacker"
        }),
    );

    let rejected = http
        .get(format!(
            "{base}/api/v1/auth/google/callback?code=g_code_unverified&state={}",
            unv_q["state"]
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(rejected.status(), StatusCode::FORBIDDEN);
    let rej_err: RelayApiErrorDto = rejected.json().await.unwrap();
    assert_eq!(rej_err.code, "oauth_email_unverified");

    server.shutdown().await;
    mock_handle.abort();
}

#[tokio::test]
async fn github_oauth_verified_email_selection_unverified_rejection_and_cross_provider_linking() {
    let (mock_base, mock_state, mock_handle) = spawn_mock_oauth_provider().await;
    let tmp = TempDir::new().unwrap();
    let server = spawn_oauth_relay(&tmp, "/kivio-link", Some(&mock_base)).await;
    let base = server.state.config.public_url.relay_issuer.clone();
    let root = format!("http://{}", server.local_addr);
    let http = no_redirect_client();

    // Seed an existing verified user via Google so we can verify GitHub links onto the same verified email
    let pre_google = server
        .state
        .db
        .upsert_oauth_identity_user(
            "google",
            "google-sub-shared-77",
            "dev.shared@example.com",
            Some("Shared Dev"),
            None,
        )
        .unwrap();

    // 1. GitHub OAuth where primary email is NOT verified, so server falls back to secondary `verified == true` email!
    let gh_start = http
        .get(format!("{root}/api/v1/auth/github/start"))
        .send()
        .await
        .unwrap();
    assert_eq!(gh_start.status(), StatusCode::FOUND);
    let gh_auth_url = Url::parse(
        gh_start
            .headers()
            .get(header::LOCATION)
            .unwrap()
            .to_str()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(gh_auth_url.path(), "/github/authorize");
    let gh_q: HashMap<String, String> = gh_auth_url.query_pairs().into_owned().collect();
    assert_eq!(gh_q.get("scope").unwrap(), "read:user user:email");
    assert_eq!(
        gh_q.get("redirect_uri").unwrap(),
        &format!("{base}/api/v1/auth/github/callback")
    );

    mock_state
        .expected_pkce_challenges
        .lock()
        .await
        .insert("gh_code_ok".to_string(), gh_q["code_challenge"].clone());
    mock_state
        .code_to_token
        .lock()
        .await
        .insert("gh_code_ok".to_string(), "gh_tok_ok".to_string());
    mock_state.github_user_by_token.lock().await.insert(
        "gh_tok_ok".to_string(),
        json!({
            "id": 987654321_u64,
            "login": "shared-octocat",
            "name": null,
            "avatar_url": "https://avatars.githubusercontent.com/u/987654321"
        }),
    );
    mock_state.github_emails_by_token.lock().await.insert(
        "gh_tok_ok".to_string(),
        json!([
            {
                "email": "unverified-primary@attacker.example",
                "primary": true,
                "verified": false
            },
            {
                "email": "Dev.Shared@Example.com",
                "primary": false,
                "verified": true
            }
        ]),
    );

    let gh_cb = http
        .get(format!(
            "{root}/api/v1/auth/github/callback?code=gh_code_ok&state={}",
            gh_q["state"]
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(gh_cb.status(), StatusCode::FOUND);
    let gh_loc = gh_cb
        .headers()
        .get(header::LOCATION)
        .unwrap()
        .to_str()
        .unwrap();
    assert!(gh_loc.starts_with(&format!("{base}/device#oauth_code=")));
    let gh_frag: HashMap<String, String> =
        url::form_urlencoded::parse(Url::parse(gh_loc).unwrap().fragment().unwrap().as_bytes())
            .into_owned()
            .collect();

    let gh_sess: AuthSessionResponse = http
        .post(format!("{base}/api/v1/auth/exchange"))
        .json(&OAuthExchangeRequest {
            code: gh_frag["oauth_code"].clone(),
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    // Linked onto the exact same `user_id` via verified email, ignoring the unverified primary email!
    assert_eq!(gh_sess.user.user_id, pre_google.user_id);
    assert_eq!(gh_sess.user.email, "dev.shared@example.com");
    assert_eq!(gh_sess.user.auth_provider.as_deref(), Some("github"));
    assert_eq!(
        gh_sess.user.avatar_url.as_deref(),
        Some("https://avatars.githubusercontent.com/u/987654321")
    );

    // 2. GitHub OAuth where NO email is `verified == true` MUST be rejected with 403 (`--for <email>` anti-hijack!)
    let gh_start_bad = http
        .get(format!("{base}/api/v1/auth/github/start"))
        .send()
        .await
        .unwrap();
    let bad_url = Url::parse(
        gh_start_bad
            .headers()
            .get(header::LOCATION)
            .unwrap()
            .to_str()
            .unwrap(),
    )
    .unwrap();
    let bad_q: HashMap<String, String> = bad_url.query_pairs().into_owned().collect();

    mock_state
        .expected_pkce_challenges
        .lock()
        .await
        .insert("gh_code_unverified".to_string(), bad_q["code_challenge"].clone());
    mock_state
        .code_to_token
        .lock()
        .await
        .insert("gh_code_unverified".to_string(), "gh_tok_unverified".to_string());
    mock_state.github_user_by_token.lock().await.insert(
        "gh_tok_unverified".to_string(),
        json!({
            "id": 444444_u64,
            "login": "hijack-attempt",
            "email": "dev.shared@example.com",
            "name": "Hijacker"
        }),
    );
    mock_state.github_emails_by_token.lock().await.insert(
        "gh_tok_unverified".to_string(),
        json!([
            {
                "email": "dev.shared@example.com",
                "primary": true,
                "verified": false
            }
        ]),
    );

    let gh_bad_cb = http
        .get(format!(
            "{base}/api/v1/auth/github/callback?code=gh_code_unverified&state={}",
            bad_q["state"]
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(gh_bad_cb.status(), StatusCode::FORBIDDEN);
    let err: RelayApiErrorDto = gh_bad_cb.json().await.unwrap();
    assert_eq!(err.code, "oauth_email_unverified");

    server.shutdown().await;
    mock_handle.abort();
}

#[test]
fn legacy_sqlite_schema_migrates_cleanly_and_links_existing_users() {
    let tmp = TempDir::new().unwrap();
    let db_path = tmp.path().join("legacy-eastforce.sqlite");

    // Create a pre-OAuth SQLite DB matching the original v0.1.0 schema (without avatar_url/auth_provider or oauth_* tables)
    {
        let raw_conn = Connection::open(&db_path).unwrap();
        raw_conn
            .execute_batch(
                "
                CREATE TABLE link_users (
                    user_id TEXT PRIMARY KEY,
                    email TEXT NOT NULL UNIQUE,
                    email_digest TEXT NOT NULL,
                    password_hash TEXT NOT NULL,
                    display_name TEXT,
                    email_verified INTEGER NOT NULL DEFAULT 1,
                    created_at TEXT NOT NULL,
                    updated_at TEXT NOT NULL
                );
                ",
            )
            .unwrap();
        let digest = host_request_address_digest("legacy@example.com");
        raw_conn
            .execute(
                "INSERT INTO link_users (
                    user_id, email, email_digest, password_hash, display_name, email_verified, created_at, updated_at
                 ) VALUES ('usr_legacy_001', 'legacy@example.com', ?1, '', 'Legacy Owner', 1, '2026-12-01T00:00:00Z', '2026-12-01T00:00:00Z')",
                [digest],
            )
            .unwrap();
    }

    // Reopen via `LinkDatabase::open` and verify backward-compatible migration + verified-email OAuth linking
    let db = LinkDatabase::open(&db_path).expect("migrate legacy SQLite DB");
    let loaded = db
        .get_user_by_id("usr_legacy_001")
        .unwrap()
        .expect("existing user preserved");
    assert_eq!(loaded.email, "legacy@example.com");
    assert_eq!(loaded.display_name.as_deref(), Some("Legacy Owner"));

    let linked = db
        .upsert_oauth_identity_user(
            "github",
            "gh-legacy-sub-1",
            "Legacy@Example.com",
            Some("Updated Name"),
            Some("https://avatars.githubusercontent.com/u/1"),
        )
        .unwrap();
    assert_eq!(linked.user_id, "usr_legacy_001");
    assert_eq!(linked.display_name.as_deref(), Some("Legacy Owner"));
    assert_eq!(linked.auth_provider.as_deref(), Some("github"));
    assert_eq!(
        linked.avatar_url.as_deref(),
        Some("https://avatars.githubusercontent.com/u/1")
    );
}
