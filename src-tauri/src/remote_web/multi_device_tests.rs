use std::collections::HashMap;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use axum::extract::ws::{Message as AxumWsMessage, WebSocket, WebSocketUpgrade};
use axum::extract::State as AxumState;
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::IntoResponse;
use axum::routing::{get, post};
use axum::{Json, Router};
use chrono::Utc;
use futures::{SinkExt, StreamExt};
use parking_lot::Mutex;
use reqwest::Client;
use serde_json::{json, Value};
use tauri::{ipc::InvokeResponseBody, test::MockRuntime, AppHandle};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, oneshot};
use tokio_tungstenite::{
    connect_async,
    tungstenite::{Error as WsError, Message as WsMessage},
    MaybeTlsStream, WebSocketStream,
};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::kivio_link::auth::{
    GRANT_TYPE_DPOP_RENEWAL, GRANT_TYPE_TOKEN_EXCHANGE, TOKEN_TYPE_ACCESS_TOKEN,
    TOKEN_TYPE_BOOTSTRAP,
};
use crate::kivio_link::crypto::{
    compute_dpop_access_token_hash, env_issuer, DpopClientKeyPair, EnvironmentSigningKey,
    MINT_REQUEST_TYP, MINT_RESPONSE_TYP, TUNNEL_AUTH_TYP, verify_relay_ed25519_jwt,
};
use crate::kivio_link::shell::{
    build_trimmed_shell_snapshot, ShellAggregateChange, ShellAggregateKind, ShellConversationRow,
    ShellResolvedChangeRow, ShellSnapshot,
};
use crate::kivio_link::ssh_and_preview::{PreviewTunnelManager, RemotePreviewDialConfig};
use crate::kivio_link::tunnel::{KivioLinkHostUpdateInput, TunnelFrame, INITIAL_TUNNEL_STREAM_WINDOW};

use super::backend::{listen_event, ApiResult, EventHandler, RemoteBackend, Unlisten};
use super::server::serve;
use super::RemoteWebGateway;

type ClientWs = WebSocketStream<MaybeTlsStream<TcpStream>>;

#[derive(Clone)]
struct StatefulTestBackend {
    app: AppHandle<MockRuntime>,
    rpc_count: Arc<AtomicUsize>,
    threads: Arc<Mutex<Vec<ShellConversationRow>>>,
    projects: Arc<Mutex<Vec<Value>>>,
}

impl StatefulTestBackend {
    fn new(app: AppHandle<MockRuntime>) -> Self {
        Self {
            app,
            rpc_count: Arc::new(AtomicUsize::new(0)),
            threads: Arc::new(Mutex::new(Vec::new())),
            projects: Arc::new(Mutex::new(vec![json!({
                "id": "proj_1",
                "name": "Core Repo",
            })])),
        }
    }
}

impl RemoteBackend for StatefulTestBackend {
    async fn rpc(
        &self,
        cmd: String,
        args: Value,
        is_local_admin: bool,
    ) -> ApiResult<InvokeResponseBody> {
        let call_no = self.rpc_count.fetch_add(1, Ordering::SeqCst) + 1;
        let out = json!({
            "cmd": cmd,
            "args": args,
            "callNo": call_no,
            "isLocalAdmin": is_local_admin,
            "id": format!("conv_{call_no}"),
        });
        Ok(InvokeResponseBody::Json(out.to_string()))
    }

    fn listen(&self, event: &str, handler: EventHandler) -> Unlisten {
        listen_event(&self.app, event, handler)
    }

    async fn build_shell_snapshot(
        &self,
        snapshot_sequence: u64,
        omit_idle_subagents: bool,
        omit_older_settled: bool,
    ) -> ApiResult<ShellSnapshot> {
        let projects = self.projects.lock().clone();
        let threads = self.threads.lock().clone();
        Ok(build_trimmed_shell_snapshot(
            snapshot_sequence,
            projects,
            vec![json!({"id": "set_1", "name": "Default Set"})],
            vec![json!({"id": "bot_1", "name": "Ops Bot"})],
            threads,
            omit_idle_subagents,
            omit_older_settled,
        ))
    }

    async fn all_shell_conversation_rows(&self) -> Vec<ShellConversationRow> {
        self.threads.lock().clone()
    }

    async fn resolve_shell_change_rows(
        &self,
        changes: Vec<ShellAggregateChange>,
    ) -> Vec<ShellResolvedChangeRow> {
        let by_id: HashMap<String, Value> = self
            .threads
            .lock()
            .iter()
            .map(|r| (r.id.clone(), serde_json::to_value(r).unwrap()))
            .collect();
        changes
            .into_iter()
            .map(|ch| {
                let row = by_id.get(&ch.aggregate_id).cloned();
                ShellResolvedChangeRow {
                    aggregate_kind: ch.aggregate_kind,
                    aggregate_id: ch.aggregate_id,
                    sequence: ch.sequence,
                    deleted: row.is_none(),
                    row,
                    acknowledges_command: ch.acknowledged_sequence == ch.sequence
                        && ch.acknowledged_sequence > 0,
                }
            })
            .collect()
    }
}

struct MultiDeviceHarness {
    dir: TempDir,
    gateway: Arc<RemoteWebGateway>,
    backend: StatefulTestBackend,
    addr: SocketAddr,
    client: Client,
    shutdown: CancellationToken,
    task: tokio::task::JoinHandle<()>,
    _app: tauri::App<MockRuntime>,
}

impl MultiDeviceHarness {
    async fn start() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let gateway = Arc::new(RemoteWebGateway::load(dir.path().join("remote_web")).unwrap());
        let app = tauri::test::mock_app();
        let backend = StatefulTestBackend::new(app.handle().clone());
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let addr = listener.local_addr().unwrap();
        let shutdown = CancellationToken::new();
        let task = tokio::spawn(serve(
            listener,
            Arc::clone(&gateway),
            backend.clone(),
            None,
            None,
            shutdown.clone(),
        ));
        let client = Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(5))
            .build()
            .unwrap();
        Self {
            dir,
            gateway,
            backend,
            addr,
            client,
            shutdown,
            task,
            _app: app,
        }
    }

    fn base_url(&self) -> String {
        format!("http://{}", self.addr)
    }

    fn ws_base_url(&self) -> String {
        format!("ws://{}", self.addr)
    }
}

impl Drop for MultiDeviceHarness {
    fn drop(&mut self) {
        self.shutdown.cancel();
        self.task.abort();
    }
}

async fn recv_ws_json(ws: &mut ClientWs) -> Value {
    let msg = tokio::time::timeout(Duration::from_secs(5), ws.next())
        .await
        .expect("WS recv timeout")
        .expect("WS closed unexpectedly")
        .expect("WS error");
    serde_json::from_str(msg.to_text().expect("expected WS text frame")).unwrap()
}

#[tokio::test]
async fn descriptor_and_host_resources_over_http_and_local_admin_rpc() {
    let h = MultiDeviceHarness::start().await;

    // 1. Public descriptor
    let resp = h
        .client
        .get(format!("{}/api/v1/descriptor", h.base_url()))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(resp.headers()[header::CACHE_CONTROL], "no-store");
    let desc: Value = resp.json().await.unwrap();
    let env_id = desc["environmentId"].as_str().unwrap();
    assert!(Uuid::parse_str(env_id).is_ok());
    assert_eq!(desc["protocolVersion"], 1);
    for cap in [
        "accessTokenRenewal",
        "sessionKeyPairing",
        "signedAssets",
        "shellStream",
        "commandReceipts",
        "hostResources",
        "previewTunnel",
        "kivioLink",
        "deviceApproval",
        "peerLinks",
        "threadHandoff",
        "mcpModeLimitHeader",
        "linkFence",
        "linkThreadStream",
        "linkClientPairing",
        "linkPairingForLink",
    ] {
        assert_eq!(desc["capabilities"][cap], json!(true), "missing cap {cap}");
    }
    assert_eq!(desc["capabilities"]["wsAckWindow"], json!(16));

    // 2. Host resources requires authentication; succeeds with local admin Bearer token
    let unauthed = h
        .client
        .get(format!("{}/api/v1/host-resources", h.base_url()))
        .send()
        .await
        .unwrap();
    assert_eq!(unauthed.status(), StatusCode::UNAUTHORIZED);

    let admin_token = h.gateway.kivio_link().auth().local_admin_token().to_owned();
    let authed = h
        .client
        .get(format!("{}/api/v1/host-resources", h.base_url()))
        .bearer_auth(&admin_token)
        .send()
        .await
        .unwrap();
    assert_eq!(authed.status(), StatusCode::OK);
    let resources: Value = authed.json().await.unwrap();
    assert!(resources["cpuCount"].as_u64().unwrap() >= 1);
    assert!(resources["totalMemoryBytes"].as_u64().unwrap() > 0);

    // 3. Local admin Bearer can invoke local_admin_rpc_allowed commands without Origin/cookie CSRF
    let admin_rpc = h
        .client
        .post(format!("{}/api/v1/rpc", h.base_url()))
        .bearer_auth(&admin_token)
        .json(&json!({ "cmd": "kivio_link_host_snapshot", "args": {} }))
        .send()
        .await
        .unwrap();
    assert_eq!(admin_rpc.status(), StatusCode::OK);
    let body: Value = admin_rpc.json().await.unwrap();
    assert_eq!(body["isLocalAdmin"], json!(true));
}

#[tokio::test]
async fn dpop_exchange_clock_skew_in_place_renewal_live_ws_continuity_and_session_key_pairing() {
    let h = MultiDeviceHarness::start().await;
    let pairing = h.gateway.create_pairing(None).unwrap();
    let dpop_key = DpopClientKeyPair::generate().unwrap();
    let token_url = format!("{}/oauth/token", h.base_url());
    let now_sec = Utc::now().timestamp();

    // 1. Valid ES256 signature with skewed `iat` (+900s) MUST report explicit `clock_skew` + `serverTimeMs`!
    let skewed_proof = dpop_key
        .sign_proof("POST", &token_url, now_sec + 900, None, None)
        .unwrap();
    let skew_resp = h
        .client
        .post(&token_url)
        .header("Origin", "https://connect.kivio.ai")
        .header("DPoP", skewed_proof)
        .form(&[
            ("grant_type", GRANT_TYPE_TOKEN_EXCHANGE),
            ("subject_token", pairing.code.as_str()),
            ("subject_token_type", TOKEN_TYPE_BOOTSTRAP),
            ("client_label", "iPhone Safari"),
        ])
        .send()
        .await
        .unwrap();
    assert_eq!(skew_resp.status(), StatusCode::UNAUTHORIZED);
    assert!(skew_resp.headers().contains_key("x-kivio-server-time-ms"));
    assert_eq!(
        skew_resp.headers()[header::ACCESS_CONTROL_ALLOW_ORIGIN],
        "https://connect.kivio.ai"
    );
    let skew_json: Value = skew_resp.json().await.unwrap();
    assert_eq!(skew_json["dpopFailureReason"], "clock_skew");
    assert_eq!(skew_json["dpop_failure_reason"], "clock_skew");
    assert!(skew_json["serverTimeMs"].as_i64().unwrap() > 0);

    // 2. Redeem pairing code with calibrated `iat`
    let valid_proof = dpop_key
        .sign_proof("POST", &token_url, now_sec, None, None)
        .unwrap();
    let exchange_resp = h
        .client
        .post(&token_url)
        .header("Origin", "https://connect.kivio.ai")
        .header("DPoP", valid_proof)
        .form(&[
            ("grant_type", GRANT_TYPE_TOKEN_EXCHANGE),
            ("subject_token", pairing.code.as_str()),
            ("subject_token_type", TOKEN_TYPE_BOOTSTRAP),
            ("client_label", "iPhone Safari"),
        ])
        .send()
        .await
        .unwrap();
    assert_eq!(exchange_resp.status(), StatusCode::OK);
    let tok1: Value = exchange_resp.json().await.unwrap();
    let access_token_1 = tok1["access_token"].as_str().unwrap().to_owned();
    let session_id_1 = tok1["sessionId"].as_str().unwrap().to_owned();
    assert_eq!(tok1["token_type"], "DPoP");

    // Single-use pairing code cannot be replayed
    let replay_proof = dpop_key
        .sign_proof("POST", &token_url, now_sec, None, None)
        .unwrap();
    let replay_resp = h
        .client
        .post(&token_url)
        .header("DPoP", replay_proof)
        .json(&json!({
            "grant_type": GRANT_TYPE_TOKEN_EXCHANGE,
            "subject_token": pairing.code,
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(replay_resp.status(), StatusCode::UNAUTHORIZED);

    // 3. Issue 30s single-use WS ticket & verify DPoP proof key is re-checked on `/ws/v1` upgrade!
    let ticket_url = format!("{}/api/v1/auth/ws-ticket", h.base_url());
    let ticket_resp = h
        .client
        .post(&ticket_url)
        .header(header::AUTHORIZATION, format!("DPoP {access_token_1}"))
        .header(
            "DPoP",
            dpop_key
                .sign_proof("POST", &ticket_url, now_sec, None, Some(&access_token_1))
                .unwrap(),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(ticket_resp.status(), StatusCode::OK);
    let ticket_1 = ticket_resp.json::<Value>().await.unwrap()["ticket"]
        .as_str()
        .unwrap()
        .to_owned();

    // Upgrading without `?dpop=` proof fails closed and burns the single-use ticket
    let missing_dpop_ws = connect_async(format!("{}/ws/v1?ticket={ticket_1}", h.ws_base_url())).await;
    assert!(
        matches!(missing_dpop_ws, Err(WsError::Http(resp)) if resp.status() == StatusCode::UNAUTHORIZED)
    );

    // Mint a fresh ticket and upgrade WITH valid `?dpop=` proof
    let ticket_2 = h
        .client
        .post(&ticket_url)
        .header(header::AUTHORIZATION, format!("DPoP {access_token_1}"))
        .header(
            "DPoP",
            dpop_key
                .sign_proof("POST", &ticket_url, now_sec, None, Some(&access_token_1))
                .unwrap(),
        )
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap()["ticket"]
        .as_str()
        .unwrap()
        .to_owned();

    let ws_htu = format!("{}/ws/v1", h.base_url());
    let ws_upgrade_proof = dpop_key
        .sign_proof("GET", &ws_htu, now_sec, None, None)
        .unwrap();
    let (mut ws, _) = connect_async(format!(
        "{}/ws/v1?ticket={ticket_2}&dpop={ws_upgrade_proof}",
        h.ws_base_url()
    ))
    .await
    .unwrap();

    let hello = recv_ws_json(&mut ws).await;
    assert_eq!(hello["type"], "hello");
    assert_eq!(hello["sessionId"], session_id_1);
    assert_eq!(hello["ackWindow"], 16);

    // Verify `{ _tag: "Ping" }` -> `{ _tag: "Pong", serverTimeMs }` and `ServerProbe`
    ws.send(WsMessage::Text(json!({ "_tag": "Ping" }).to_string().into()))
        .await
        .unwrap();
    let pong = recv_ws_json(&mut ws).await;
    assert_eq!(pong["_tag"], "Pong");
    assert!(pong["serverTimeMs"].as_i64().unwrap() > 0);

    ws.send(WsMessage::Text(
        json!({ "_tag": "ServerProbe", "probeId": "probe-99" })
            .to_string()
            .into(),
    ))
    .await
    .unwrap();
    let probe_ack = recv_ws_json(&mut ws).await;
    assert_eq!(probe_ack["_tag"], "ServerProbeAck");
    assert_eq!(probe_ack["probeId"], "probe-99");

    // 4. In-place DPoP renewal (`urn:kivio:params:oauth:grant-type:dpop-renewal`) MUST keep WS open!
    let renew_proof = dpop_key
        .sign_proof("POST", &token_url, now_sec, None, Some(&access_token_1))
        .unwrap();
    let renew_resp = h
        .client
        .post(&token_url)
        .header(header::AUTHORIZATION, format!("DPoP {access_token_1}"))
        .header("DPoP", renew_proof)
        .json(&json!({
            "grant_type": GRANT_TYPE_DPOP_RENEWAL,
            "subject_token": access_token_1,
            "subject_token_type": TOKEN_TYPE_ACCESS_TOKEN,
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(renew_resp.status(), StatusCode::OK);
    let tok2: Value = renew_resp.json().await.unwrap();
    let access_token_2 = tok2["access_token"].as_str().unwrap().to_owned();
    assert_ne!(access_token_2, access_token_1);
    assert_eq!(tok2["sessionId"], session_id_1);

    // Live WebSocket opened before renewal is STILL alive and answers Ping + RPC!
    ws.send(WsMessage::Text(json!({ "_tag": "Ping" }).to_string().into()))
        .await
        .unwrap();
    assert_eq!(recv_ws_json(&mut ws).await["_tag"], "Pong");

    // 5. `bindToSessionKey` 1-click LAN route upgrade bound strictly to `dpop_key`!
    let rpc_url = format!("{}/api/v1/rpc", h.base_url());
    let bind_resp = h
        .client
        .post(&rpc_url)
        .header(header::AUTHORIZATION, format!("DPoP {access_token_2}"))
        .header(
            "DPoP",
            dpop_key
                .sign_proof("POST", &rpc_url, now_sec, None, Some(&access_token_2))
                .unwrap(),
        )
        .json(&json!({
            "cmd": "remote_web_create_pairing",
            "args": { "bindToSessionKey": true }
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(bind_resp.status(), StatusCode::OK);
    let bound_info: Value = bind_resp.json().await.unwrap();
    let bound_code = bound_info["code"].as_str().unwrap().to_owned();
    assert_eq!(
        bound_info["boundThumbprint"].as_str(),
        Some(dpop_key.thumbprint())
    );

    // Foreign DPoP key CANNOT redeem `bound_code`
    let attacker_key = DpopClientKeyPair::generate().unwrap();
    let attacker_resp = h
        .client
        .post(&token_url)
        .header(
            "DPoP",
            attacker_key
                .sign_proof("POST", &token_url, now_sec, None, None)
                .unwrap(),
        )
        .json(&json!({
            "grant_type": GRANT_TYPE_TOKEN_EXCHANGE,
            "subject_token": bound_code,
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(attacker_resp.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(
        attacker_resp.json::<Value>().await.unwrap()["dpopFailureReason"],
        "key_mismatch"
    );

    // Same `dpop_key` CAN redeem `bound_code`!
    let owner_resp = h
        .client
        .post(&token_url)
        .header(
            "DPoP",
            dpop_key
                .sign_proof("POST", &token_url, now_sec, None, None)
                .unwrap(),
        )
        .json(&json!({
            "grant_type": GRANT_TYPE_TOKEN_EXCHANGE,
            "subject_token": bound_code,
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(owner_resp.status(), StatusCode::OK);
}

#[tokio::test]
async fn device_approval_short_code_and_cloud_connect_non_renewable_rule() {
    let h = MultiDeviceHarness::start().await;
    h.gateway
        .kivio_link()
        .auth()
        .set_require_connect_device_approval(true)
        .unwrap();

    let client_key = DpopClientKeyPair::generate().unwrap();
    let (cloud_cred, _) = h
        .gateway
        .kivio_link()
        .auth()
        .issue_cloud_connect_credential(client_key.thumbprint(), Utc::now());

    let token_url = format!("{}/oauth/token", h.base_url());
    let now_sec = Utc::now().timestamp();

    // 1. Unapproved DPoP device receives `403 approval_pending` + `XXXX-XXXX` verification code
    let pending_resp = h
        .client
        .post(&token_url)
        .header(
            "DPoP",
            client_key
                .sign_proof("POST", &token_url, now_sec, None, None)
                .unwrap(),
        )
        .json(&json!({
            "grant_type": GRANT_TYPE_TOKEN_EXCHANGE,
            "subject_token": cloud_cred,
            "client_label": "iPad Pro",
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(pending_resp.status(), StatusCode::FORBIDDEN);
    let pending_json: Value = pending_resp.json().await.unwrap();
    assert_eq!(pending_json["error"], "approval_pending");
    let short_code = pending_json["verificationCode"].as_str().unwrap().to_owned();
    assert_eq!(short_code.len(), 9);

    // 2. Host owner approves the device by its 8-char short code
    let approved = h
        .gateway
        .kivio_link()
        .auth()
        .approve_connect_device(&short_code)
        .unwrap();
    assert_eq!(approved.thumbprint, client_key.thumbprint());

    // 3. Client's next poll with the unspent bootstrap credential succeeds (`200 OK`)
    let ok_resp = h
        .client
        .post(&token_url)
        .header(
            "DPoP",
            client_key
                .sign_proof("POST", &token_url, now_sec, None, None)
                .unwrap(),
        )
        .json(&json!({
            "grant_type": GRANT_TYPE_TOKEN_EXCHANGE,
            "subject_token": cloud_cred,
            "client_label": "iPad Pro",
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(ok_resp.status(), StatusCode::OK);
    let cloud_tok: Value = ok_resp.json().await.unwrap();
    let access_token = cloud_tok["access_token"].as_str().unwrap().to_owned();

    // 4. `cloud-connect` sessions MUST NEVER self-renew on the host!
    let renew_resp = h
        .client
        .post(&token_url)
        .header(header::AUTHORIZATION, format!("DPoP {access_token}"))
        .header(
            "DPoP",
            client_key
                .sign_proof("POST", &token_url, now_sec, None, Some(&access_token))
                .unwrap(),
        )
        .json(&json!({
            "grant_type": GRANT_TYPE_DPOP_RENEWAL,
            "subject_token": access_token,
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(renew_resp.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(
        renew_resp.json::<Value>().await.unwrap()["error"],
        "cloud_connect_renewal_forbidden"
    );
}

#[tokio::test]
async fn signed_assets_30m_bucketing_inode_swap_denylist_and_html_sandbox_over_http() {
    let h = MultiDeviceHarness::start().await;
    let root = h.dir.path();
    std::fs::create_dir_all(root.join("assets")).unwrap();
    std::fs::create_dir_all(root.join("artifacts/report/charts")).unwrap();

    let img_path = root.join("assets/chart.png");
    std::fs::write(&img_path, b"PNG-V1").unwrap();
    std::fs::write(
        root.join("artifacts/report/index.html"),
        b"<html><script src=\"charts/app.js\"></script></html>",
    )
    .unwrap();
    std::fs::write(
        root.join("artifacts/report/charts/app.js"),
        b"console.log('sandboxed');",
    )
    .unwrap();
    std::fs::write(root.join("settings.json"), b"{\"secret\":1}").unwrap();

    let now_ms = Utc::now().timestamp_millis();
    let signed_img = h
        .gateway
        .kivio_link()
        .sign_asset_url("assets/chart.png", &[], false, now_ms)
        .unwrap();
    assert_eq!(signed_img.expires_at % (30 * 60 * 1000), 0);

    // 1. Fetch signed image without cookies (browser `<img>` tag load)
    let img_resp = h
        .client
        .get(format!("{}{}", h.base_url(), signed_img.url))
        .send()
        .await
        .unwrap();
    assert_eq!(img_resp.status(), StatusCode::OK);
    assert_eq!(img_resp.headers()[header::CACHE_CONTROL], "private, max-age=1800");
    assert_eq!(
        img_resp.headers()["cross-origin-resource-policy"],
        "cross-origin"
    );
    assert_eq!(img_resp.bytes().await.unwrap().as_ref(), b"PNG-V1");

    // 2. Replace `chart.png` via rename with a new inode `(dev, ino)` -> old token fails closed!
    let replacement = root.join("assets/chart_new.png");
    std::fs::write(&replacement, b"PNG-SWAPPED").unwrap();
    std::fs::rename(&replacement, &img_path).unwrap();
    let swapped_resp = h
        .client
        .get(format!("{}{}", h.base_url(), signed_img.url))
        .send()
        .await
        .unwrap();
    assert_eq!(swapped_resp.status(), StatusCode::FORBIDDEN);

    // 3. Denylist blocks `kivio_link/`, `remote_web/`, `settings.json`
    for denied in [
        "kivio_link/auth_state.json",
        "remote_web/auth.json",
        "settings.json",
    ] {
        assert!(h
            .gateway
            .kivio_link()
            .sign_asset_url(denied, &[], false, now_ms)
            .is_err());
    }

    // 4. `html_render` HTML attachment serves entry HTML with sandbox CSP + relative subresources!
    let signed_html = h
        .gateway
        .kivio_link()
        .sign_asset_url("artifacts/report/index.html", &[], false, now_ms)
        .unwrap();
    let html_resp = h
        .client
        .get(format!("{}{}", h.base_url(), signed_html.url))
        .send()
        .await
        .unwrap();
    assert_eq!(html_resp.status(), StatusCode::OK);
    assert!(html_resp.headers()[header::CONTENT_SECURITY_POLICY]
        .to_str()
        .unwrap()
        .starts_with("sandbox allow-scripts;"));

    let base_token_dir = signed_html
        .url
        .strip_suffix("/index.html")
        .expect("entry suffix");
    let sub_js = h
        .client
        .get(format!("{}{base_token_dir}/charts/app.js", h.base_url()))
        .send()
        .await
        .unwrap();
    assert_eq!(sub_js.status(), StatusCode::OK);
    assert_eq!(sub_js.text().await.unwrap(), "console.log('sandboxed');");
}

#[tokio::test]
async fn three_tier_shell_stream_wakeup_ancestor_backfill_ack_window_and_command_receipts() {
    let h = MultiDeviceHarness::start().await;

    // Seed 30 settled conversations in `proj_1` + 1 idle 3-level subagent chain (`root_1 -> mid_sub -> leaf_sub`)
    {
        let mut rows = Vec::new();
        for idx in 0..30 {
            rows.push(ShellConversationRow {
                id: format!("settled_{idx}"),
                title: format!("Settled {idx}"),
                project_id: Some("proj_1".into()),
                set_id: None,
                bot_id: None,
                parent_conversation_id: None,
                is_subagent: false,
                is_running: false,
                is_pinned: false,
                unread: false,
                updated_at: 1_000 + idx,
                created_at: 1_000,
                model: None,
                provider_id: None,
                extra: None,
            });
        }
        rows.push(ShellConversationRow {
            id: "root_1".into(),
            title: "Root Thread".into(),
            project_id: Some("proj_1".into()),
            set_id: None,
            bot_id: None,
            parent_conversation_id: None,
            is_subagent: false,
            is_running: true,
            is_pinned: false,
            unread: false,
            updated_at: 5_000,
            created_at: 1_000,
            model: None,
            provider_id: None,
            extra: None,
        });
        rows.push(ShellConversationRow {
            id: "mid_sub".into(),
            title: "Idle Intermediate Subagent".into(),
            project_id: Some("proj_1".into()),
            set_id: None,
            bot_id: None,
            parent_conversation_id: Some("root_1".into()),
            is_subagent: true,
            is_running: false,
            is_pinned: false,
            unread: false,
            updated_at: 5_001,
            created_at: 1_000,
            model: None,
            provider_id: None,
            extra: None,
        });
        rows.push(ShellConversationRow {
            id: "leaf_sub".into(),
            title: "Idle Leaf Subagent".into(),
            project_id: Some("proj_1".into()),
            set_id: None,
            bot_id: None,
            parent_conversation_id: Some("mid_sub".into()),
            is_subagent: true,
            is_running: false,
            is_pinned: false,
            unread: false,
            updated_at: 5_002,
            created_at: 1_000,
            model: None,
            provider_id: None,
            extra: None,
        });
        *h.backend.threads.lock() = rows;
    }

    let admin_token = h.gateway.kivio_link().auth().local_admin_token().to_owned();

    // 1. CommandReceipt idempotency on `POST /api/v1/rpc`
    let cmd_id = "cmd-dedup-001";
    let first_rpc = h
        .client
        .post(format!("{}/api/v1/rpc", h.base_url()))
        .bearer_auth(&admin_token)
        .json(&json!({
            "cmd": "chat_create_conversation",
            "commandId": cmd_id,
            "args": { "projectId": "proj_1" }
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(first_rpc.status(), StatusCode::OK);
    let seq_hdr_1 = first_rpc.headers()["x-kivio-command-sequence"]
        .to_str()
        .unwrap()
        .to_owned();
    assert!(!first_rpc.headers().contains_key("x-kivio-command-deduplicated"));
    let first_body: Value = first_rpc.json().await.unwrap();
    assert_eq!(h.backend.rpc_count.load(Ordering::SeqCst), 1);

    // Retry with the exact same `commandId` MUST NOT execute backend a second time!
    let retry_rpc = h
        .client
        .post(format!("{}/api/v1/rpc", h.base_url()))
        .bearer_auth(&admin_token)
        .header("X-Kivio-Command-Id", cmd_id)
        .json(&json!({
            "cmd": "chat_create_conversation",
            "args": { "projectId": "proj_1" }
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(retry_rpc.status(), StatusCode::OK);
    assert_eq!(retry_rpc.headers()["x-kivio-command-deduplicated"], "1");
    assert_eq!(retry_rpc.headers()["x-kivio-command-sequence"], seq_hdr_1);
    assert_eq!(retry_rpc.json::<Value>().await.unwrap(), first_body);
    assert_eq!(h.backend.rpc_count.load(Ordering::SeqCst), 1);

    // 2. Open WS and subscribe to `ShellStream` with `ackWindow: 2`
    let ticket = h
        .client
        .post(format!("{}/api/v1/auth/ws-ticket", h.base_url()))
        .bearer_auth(&admin_token)
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap()["ticket"]
        .as_str()
        .unwrap()
        .to_owned();
    let (mut ws, _) = connect_async(format!("{}/ws/v1?ticket={ticket}", h.ws_base_url()))
        .await
        .unwrap();
    let _hello = recv_ws_json(&mut ws).await;

    ws.send(WsMessage::Text(
        json!({
            "type": "subscribe_shell",
            "omitIdleSubagents": true,
            "omitOlderSettled": true,
            "ackWindow": 2
        })
        .to_string()
        .into(),
    ))
    .await
    .unwrap();

    let snap_frame = recv_ws_json(&mut ws).await;
    assert_eq!(snap_frame["type"], "shell_snapshot");
    let threads = snap_frame["snapshot"]["threads"].as_array().unwrap();
    // 25 newest settled + 1 running `root_1` = 26 (idle `mid_sub` & `leaf_sub` omitted, 5 older settled folded!)
    assert_eq!(threads.len(), 26);
    assert!(!threads.iter().any(|t| t["id"] == "mid_sub" || t["id"] == "leaf_sub"));
    assert_eq!(
        snap_frame["snapshot"]["olderSettled"]["counts"][0]["count"],
        json!(5)
    );

    // 3. Wake `leaf_sub` -> subscriber MUST receive `shell_ancestor_backfill` with `[mid_sub]` BEFORE `shell_event`!
    {
        let mut guard = h.backend.threads.lock();
        if let Some(leaf) = guard.iter_mut().find(|r| r.id == "leaf_sub") {
            leaf.is_running = true;
        }
    }
    let woken_ev = h
        .gateway
        .kivio_link()
        .shell()
        .record_event(
            ShellAggregateKind::Conversation,
            "leaf_sub",
            "conversation.run_started",
            json!({ "conversationId": "leaf_sub" }),
            false,
            true,
            false,
        )
        .unwrap();

    let backfill_frame = recv_ws_json(&mut ws).await;
    assert_eq!(backfill_frame["type"], "shell_ancestor_backfill");
    assert_eq!(backfill_frame["wokenConversationId"], "leaf_sub");
    let backfilled = backfill_frame["ancestors"].as_array().unwrap();
    assert_eq!(backfilled.len(), 1);
    assert_eq!(backfilled[0]["id"], "mid_sub");

    let child_frame = recv_ws_json(&mut ws).await;
    assert_eq!(child_frame["type"], "shell_event");
    assert_eq!(child_frame["sequence"], woken_ev.sequence);

    // 4. Sliding-window ACK flow control (`ackWindow: 2`): 1 unacked already (`woken_ev`).
    // Emit 2 more events -> `ev2` sends (filling window = 2), `ev3` stays buffered until `shell_ack`!
    let ev2 = h
        .gateway
        .kivio_link()
        .shell()
        .record_event(
            ShellAggregateKind::Project,
            "proj_1",
            "project.updated",
            json!({}),
            false,
            false,
            false,
        )
        .unwrap();
    let ev3 = h
        .gateway
        .kivio_link()
        .shell()
        .record_event(
            ShellAggregateKind::Project,
            "proj_1",
            "project.updated_2",
            json!({}),
            false,
            false,
            false,
        )
        .unwrap();

    let frame_ev2 = recv_ws_json(&mut ws).await;
    assert_eq!(frame_ev2["sequence"], ev2.sequence);
    // `ev3` is held back while unacked == 2
    assert!(
        tokio::time::timeout(Duration::from_millis(80), ws.next())
            .await
            .is_err()
    );

    // Send `shell_ack` through `ev2.sequence` -> `ev3` flushes immediately!
    ws.send(WsMessage::Text(
        json!({ "type": "shell_ack", "sequence": ev2.sequence })
            .to_string()
            .into(),
    ))
    .await
    .unwrap();
    let frame_ev3 = recv_ws_json(&mut ws).await;
    assert_eq!(frame_ev3["sequence"], ev3.sequence);

    // 5. HTTP `GET /api/v1/shell?resumeFrom=...` Tier 1 (`events`)
    let tier1: Value = h
        .client
        .get(format!(
            "{}/api/v1/shell?resumeFrom={}",
            h.base_url(),
            woken_ev.sequence
        ))
        .bearer_auth(&admin_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(tier1["mode"], "events");
    assert_eq!(tier1["events"].as_array().unwrap().len(), 2);
}

#[tokio::test]
async fn kivio_link_reverse_tunnel_full_roundtrip_and_socks5_preview_loopback_tunnel() {
    let h = MultiDeviceHarness::start().await;

    // ── Part A: Simulated `kivio-link-server` Relay + Reverse Tunnel Roundtrip ──
    let relay_dir = tempfile::tempdir().unwrap();
    let relay_key = Arc::new(EnvironmentSigningKey::load_or_init(relay_dir.path()).unwrap());

    #[derive(Clone)]
    struct MockRelayState {
        relay_key: Arc<EnvironmentSigningKey>,
        relay_issuer: String,
        ws_url: String,
        outbound_tx: Arc<Mutex<Option<mpsc::Sender<TunnelFrame>>>>,
        responses: Arc<Mutex<HashMap<u32, oneshot::Sender<(u16, Vec<u8>)>>>>,
        ws_streams: Arc<Mutex<HashMap<u32, mpsc::UnboundedSender<TunnelFrame>>>>,
        connected_notify: Arc<tokio::sync::Notify>,
    }

    let relay_listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let relay_addr = relay_listener.local_addr().unwrap();
    let relay_base = format!("http://{relay_addr}");
    let relay_ws = format!("ws://{relay_addr}/api/v1/tunnel/connect");

    let relay_state = MockRelayState {
        relay_key: Arc::clone(&relay_key),
        relay_issuer: relay_base.clone(),
        ws_url: relay_ws.clone(),
        outbound_tx: Arc::new(Mutex::new(None)),
        responses: Arc::new(Mutex::new(HashMap::new())),
        ws_streams: Arc::new(Mutex::new(HashMap::new())),
        connected_notify: Arc::new(tokio::sync::Notify::new()),
    };

    let relay_router = Router::new()
        .route(
            "/api/v1/health",
            get({
                let st = relay_state.clone();
                move || {
                    let st = st.clone();
                    async move {
                        Json(json!({
                            "ok": true,
                            "relayIssuer": st.relay_issuer,
                            "cloudMintPublicKey": st.relay_key.public_key_pem(),
                        }))
                    }
                }
            }),
        )
        .route(
            "/api/v1/environments/link",
            post({
                let st = relay_state.clone();
                move |Json(body): Json<Value>| {
                    let st = st.clone();
                    async move {
                        let proof = body["proof"].as_str().unwrap();
                        // Decode envId from link proof
                        let payload_part = proof.split('.').nth(1).unwrap();
                        use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
                        let claims: Value =
                            serde_json::from_slice(&URL_SAFE_NO_PAD.decode(payload_part).unwrap())
                                .unwrap();
                        let env_id = claims["environmentId"].as_str().unwrap();
                        Json(json!({
                            "userId": "user_eastforce_1",
                            "relayIssuer": st.relay_issuer,
                            "cloudMintPublicKey": st.relay_key.public_key_pem(),
                            "environmentCredential": "env_cred_secret_123",
                            "tunnelConnectUrl": st.ws_url,
                            "endpoint": {
                                "httpBaseUrl": format!("https://api.eastforceglobal.com/kivio-link/t/{env_id}"),
                                "wsBaseUrl": format!("wss://api.eastforceglobal.com/kivio-link/t/{env_id}"),
                                "providerKind": "kivio_tunnel"
                            }
                        }))
                    }
                }
            }),
        )
        .route(
            "/api/v1/tunnel/connect",
            get({
                move |headers: HeaderMap, ws: WebSocketUpgrade, AxumState(st): AxumState<MockRelayState>| async move {
                    assert_eq!(
                        headers[header::AUTHORIZATION],
                        HeaderValue::from_static("Bearer env_cred_secret_123")
                    );
                    assert!(headers.contains_key("x-kivio-tunnel-proof"));
                    ws.on_upgrade(move |mut socket: WebSocket| async move {
                        let (tx, mut rx) = mpsc::channel::<TunnelFrame>(64);
                        *st.outbound_tx.lock() = Some(tx);

                        let mut http_bufs: HashMap<u32, (u16, Vec<u8>)> = HashMap::new();
                        loop {
                            tokio::select! {
                                Some(out_frame) = rx.recv() => {
                                    let bin = out_frame.encode_binary().unwrap();
                                    if socket.send(AxumWsMessage::Binary(bin.into())).await.is_err() {
                                        break;
                                    }
                                }
                                incoming = socket.recv() => {
                                    let Some(Ok(AxumWsMessage::Binary(bytes))) = incoming else {
                                        break;
                                    };
                                    let frame = TunnelFrame::decode_binary(&bytes).unwrap();
                                    match frame {
                                        TunnelFrame::Hello { environment_id, .. } => {
                                            let ack = TunnelFrame::Hello {
                                                protocol_version: 1,
                                                environment_id,
                                                generation: 7,
                                                initial_stream_window: INITIAL_TUNNEL_STREAM_WINDOW,
                                            };
                                            let _ = socket.send(AxumWsMessage::Binary(ack.encode_binary().unwrap().into())).await;
                                            st.connected_notify.notify_waiters();
                                        }
                                        TunnelFrame::HttpResponseStart { stream_id, status, end_stream, .. } => {
                                            if end_stream {
                                                if let Some(waiter) = st.responses.lock().remove(&stream_id) {
                                                    let _ = waiter.send((status, Vec::new()));
                                                }
                                            } else {
                                                http_bufs.insert(stream_id, (status, Vec::new()));
                                            }
                                        }
                                        TunnelFrame::HttpResponseBody { stream_id, end_stream, .. } => {
                                            let chunk = frame.payload_bytes().unwrap();
                                            if let Some((status, mut acc)) = http_bufs.remove(&stream_id) {
                                                acc.extend_from_slice(&chunk);
                                                if end_stream {
                                                    if let Some(waiter) = st.responses.lock().remove(&stream_id) {
                                                        let _ = waiter.send((status, acc));
                                                    }
                                                } else {
                                                    http_bufs.insert(stream_id, (status, acc));
                                                }
                                            }
                                        }
                                        TunnelFrame::WsOpenAck { stream_id, .. }
                                        | TunnelFrame::WsFrame { stream_id, .. }
                                        | TunnelFrame::WsClose { stream_id, .. } => {
                                            if let Some(wtx) = st.ws_streams.lock().get(&stream_id) {
                                                let _ = wtx.send(frame);
                                            }
                                        }
                                        _ => {}
                                    }
                                }
                            }
                        }
                    })
                }
            }),
        )
        .with_state(relay_state.clone());

    let relay_task = tokio::spawn(async move {
        let _ = axum::serve(relay_listener, relay_router).await;
    });

    // Wait briefly so `h` has attached its router to `KivioLinkHostConnector`
    let _ = h
        .client
        .get(format!("{}/api/v1/health", h.base_url()))
        .send()
        .await
        .unwrap();

    // Link host to mock `kivio-link-server` and wait for outbound tunnel handshake!
    let connected_fut = relay_state.connected_notify.notified();
    let link_snap = h
        .gateway
        .kivio_link()
        .connector()
        .update_host_config(KivioLinkHostUpdateInput {
            enabled: Some(true),
            relay_url: Some(relay_base.clone()),
            cloud_token: Some("cloud_user_jwt_abc".into()),
            label: Some("Mac Studio".into()),
            ..Default::default()
        })
        .await
        .unwrap();
    assert!(link_snap.linked);
    tokio::time::timeout(Duration::from_secs(5), connected_fut)
        .await
        .expect("host connector should connect outbound reverse tunnel");

    let env_id = link_snap.environment_id.clone();

    // Helper to send a tunnelled HTTP request from the mock relay into the host!
    let send_tunnel_http = |stream_id: u32,
                            method: &str,
                            path: &str,
                            headers: Vec<[String; 2]>,
                            body: Vec<u8>| {
        let st = relay_state.clone();
        let method = method.to_owned();
        let path = path.to_owned();
        async move {
            let (resp_tx, resp_rx) = oneshot::channel();
            st.responses.lock().insert(stream_id, resp_tx);
            let tx = st.outbound_tx.lock().clone().expect("tunnel tx");
            let has_body = !body.is_empty();
            tx.send(TunnelFrame::HttpRequestStart {
                stream_id,
                method,
                path_and_query: path,
                headers,
                end_stream: !has_body,
            })
            .await
            .unwrap();
            if has_body {
                tx.send(TunnelFrame::http_request_body(stream_id, body, true))
                    .await
                    .unwrap();
            }
            tokio::time::timeout(Duration::from_secs(5), resp_rx)
                .await
                .unwrap()
                .unwrap()
        }
    };

    // 1. Relay sends Ed25519-signed `/api/v1/cloud/mint` over the reverse tunnel!
    let client_dpop = DpopClientKeyPair::generate().unwrap();
    let now_sec = Utc::now().timestamp();
    let mint_req_proof = relay_key
        .sign_jwt(
            MINT_REQUEST_TYP,
            &json!({
                "iss": relay_base,
                "aud": env_issuer(&env_id),
                "sub": "user_eastforce_1",
                "jti": Uuid::new_v4().to_string(),
                "iat": now_sec,
                "exp": now_sec + 120,
                "environmentId": env_id,
                "clientProofKeyThumbprint": client_dpop.thumbprint(),
                "nonce": "mint-nonce-1",
            }),
        )
        .unwrap();

    let (mint_status, mint_bytes) = send_tunnel_http(
        1,
        "POST",
        "/api/v1/cloud/mint",
        vec![["content-type".into(), "application/json".into()]],
        serde_json::to_vec(&json!({ "proof": mint_req_proof })).unwrap(),
    )
    .await;
    assert_eq!(mint_status, 200);
    let mint_json: Value = serde_json::from_slice(&mint_bytes).unwrap();
    let bootstrap_cred = mint_json["credential"].as_str().unwrap().to_owned();
    assert!(bootstrap_cred.starts_with("kvc_"));
    // Verify host signed the mint response with its Ed25519 host key!
    let (_verified_mint_claims, _): (Value, String) = verify_relay_ed25519_jwt(
        mint_json["proof"].as_str().unwrap(),
        &h.gateway.kivio_link().connector().signing_key().public_key_pem(),
        MINT_RESPONSE_TYP,
        Some(&env_issuer(&env_id)),
        Some(&relay_base),
        now_sec,
        300,
    )
    .unwrap();

    // 2. Client exchanges `bootstrap_cred` over the Eastforce sub-path tunnel URL!
    let external_oauth_url =
        format!("https://api.eastforceglobal.com/kivio-link/t/{env_id}/oauth/token");
    let tunnel_dpop_proof = client_dpop
        .sign_proof("POST", &external_oauth_url, now_sec, None, None)
        .unwrap();
    let (oauth_status, oauth_bytes) = send_tunnel_http(
        2,
        "POST",
        "/oauth/token",
        vec![
            ["host".into(), "api.eastforceglobal.com".into()],
            ["x-forwarded-proto".into(), "https".into()],
            ["x-forwarded-host".into(), "api.eastforceglobal.com".into()],
            [
                "x-forwarded-prefix".into(),
                format!("/kivio-link/t/{env_id}"),
            ],
            ["x-kivio-original-url".into(), external_oauth_url.clone()],
            ["content-type".into(), "application/json".into()],
            ["dpop".into(), tunnel_dpop_proof],
        ],
        serde_json::to_vec(&json!({
            "grant_type": GRANT_TYPE_TOKEN_EXCHANGE,
            "subject_token": bootstrap_cred,
            "client_label": "Connect Browser",
        }))
        .unwrap(),
    )
    .await;
    assert_eq!(oauth_status, 200);
    let tunnel_tok: Value = serde_json::from_slice(&oauth_bytes).unwrap();
    let tunnel_access_token = tunnel_tok["access_token"].as_str().unwrap().to_owned();

    // 3. Client mints WS ticket and opens `/ws/v1` OVER THE REVERSE TUNNEL (`TunnelFrame::WsOpen`)!
    let external_ticket_url =
        format!("https://api.eastforceglobal.com/kivio-link/t/{env_id}/api/v1/auth/ws-ticket");
    let _ = compute_dpop_access_token_hash(&tunnel_access_token);
    let (t_status, t_bytes) = send_tunnel_http(
        3,
        "POST",
        "/api/v1/auth/ws-ticket",
        vec![
            ["x-kivio-original-url".into(), external_ticket_url.clone()],
            [
                "authorization".into(),
                format!("DPoP {tunnel_access_token}"),
            ],
            [
                "dpop".into(),
                client_dpop
                    .sign_proof(
                        "POST",
                        &external_ticket_url,
                        now_sec,
                        None,
                        Some(&tunnel_access_token),
                    )
                    .unwrap(),
            ],
        ],
        b"{}".to_vec(),
    )
    .await;
    assert_eq!(t_status, 200);
    let tunnel_ws_ticket = serde_json::from_slice::<Value>(&t_bytes).unwrap()["ticket"]
        .as_str()
        .unwrap()
        .to_owned();

    let external_ws_htu = format!("https://api.eastforceglobal.com/kivio-link/t/{env_id}/ws/v1");
    let ws_dpop = client_dpop
        .sign_proof("GET", &external_ws_htu, now_sec, None, None)
        .unwrap();

    let (ws_in_tx, mut ws_in_rx) = mpsc::unbounded_channel();
    relay_state.ws_streams.lock().insert(10, ws_in_tx);
    let tunnel_tx = relay_state.outbound_tx.lock().clone().unwrap();
    tunnel_tx
        .send(TunnelFrame::WsOpen {
            stream_id: 10,
            path_and_query: format!("/ws/v1?ticket={tunnel_ws_ticket}&dpop={ws_dpop}"),
            headers: vec![["x-kivio-original-url".into(), external_ws_htu]],
            subprotocols: vec![],
        })
        .await
        .unwrap();

    let ack_frame = tokio::time::timeout(Duration::from_secs(5), ws_in_rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(ack_frame, TunnelFrame::WsOpenAck { status: 101, .. }));

    let hello_ws_frame = tokio::time::timeout(Duration::from_secs(5), ws_in_rx.recv())
        .await
        .unwrap()
        .unwrap();
    let hello_json: Value = serde_json::from_slice(&hello_ws_frame.payload_bytes().unwrap()).unwrap();
    assert_eq!(hello_json["type"], "hello");

    tunnel_tx
        .send(TunnelFrame::ws_frame(
            10,
            "text",
            serde_json::to_vec(&json!({ "_tag": "Ping" })).unwrap(),
        ))
        .await
        .unwrap();
    let pong_ws_frame = tokio::time::timeout(Duration::from_secs(5), ws_in_rx.recv())
        .await
        .unwrap()
        .unwrap();
    let pong_json: Value = serde_json::from_slice(&pong_ws_frame.payload_bytes().unwrap()).unwrap();
    assert_eq!(pong_json["_tag"], "Pong");

    relay_task.abort();
    let _ = TUNNEL_AUTH_TYP;

    // ── Part B: SOCKS5 Remote `localhost` Preview Loopback Tunnel Roundtrip ──
    // Spawn a dummy HTTP server representing a dev server on the remote host's loopback
    let dev_listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let dev_port = dev_listener.local_addr().unwrap().port();
    let dev_router = Router::new().route("/hello", get(|| async { "remote-vite-ok" }));
    let dev_task = tokio::spawn(async move {
        let _ = axum::serve(dev_listener, dev_router).await;
    });

    // Expose a mock remote `/api/v1/preview/tunnel` endpoint that only dials `dev_port`
    // (returning `502 X-Kivio-Tunnel-Port-Refused: 1` for any other port, simulating a separate remote machine!)
    let remote_preview_listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let remote_preview_addr = remote_preview_listener.local_addr().unwrap();
    let remote_preview_router = Router::new().route(
        "/api/v1/preview/tunnel",
        get(
            move |axum::extract::Query(q): axum::extract::Query<HashMap<String, u16>>,
                  ws: WebSocketUpgrade| async move {
                let port = q.get("port").copied().unwrap_or(0);
                if port != dev_port {
                    let mut resp = StatusCode::BAD_GATEWAY.into_response();
                    resp.headers_mut().insert(
                        axum::http::HeaderName::from_static("x-kivio-tunnel-port-refused"),
                        HeaderValue::from_static("1"),
                    );
                    return resp;
                }
                let tcp = TcpStream::connect((Ipv4Addr::LOCALHOST, dev_port))
                    .await
                    .unwrap();
                ws.on_upgrade(move |sock| async move {
                    crate::kivio_link::ssh_and_preview::pump_axum_preview_ws(sock, tcp).await;
                })
            },
        ),
    );
    let remote_preview_task = tokio::spawn(async move {
        let _ = axum::serve(remote_preview_listener, remote_preview_router).await;
    });

    let preview_mgr = PreviewTunnelManager::default();
    let socks_info = preview_mgr
        .open_socks5_tunnel(
            env_id.clone(),
            None,
            RemotePreviewDialConfig {
                preview_ws_url: format!("ws://{remote_preview_addr}/api/v1/preview/tunnel"),
                bearer_token: Some("test-token".into()),
                dpop_token: None,
                cookie: None,
            },
        )
        .await
        .unwrap();
    assert_eq!(socks_info.mode, "socks5");

    // 1. SOCKS5 CONNECT `localhost:<dev_port>` -> HTTP GET `/hello` -> `"remote-vite-ok"`!
    {
        let mut s = TcpStream::connect((Ipv4Addr::LOCALHOST, socks_info.local_port))
            .await
            .unwrap();
        s.write_all(&[0x05, 0x01, 0x00]).await.unwrap();
        let mut method_reply = [0u8; 2];
        s.read_exact(&mut method_reply).await.unwrap();
        assert_eq!(method_reply, [0x05, 0x00]);

        let host_bytes = b"localhost";
        let mut req = vec![0x05, 0x01, 0x00, 0x03, host_bytes.len() as u8];
        req.extend_from_slice(host_bytes);
        req.extend_from_slice(&dev_port.to_be_bytes());
        s.write_all(&req).await.unwrap();

        let mut conn_reply = [0u8; 10];
        s.read_exact(&mut conn_reply).await.unwrap();
        assert_eq!(conn_reply[1], 0x00, "SOCKS5 CONNECT should succeed");

        s.write_all(b"GET /hello HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
            .await
            .unwrap();
        let mut http_out = String::new();
        s.read_to_string(&mut http_out).await.unwrap();
        assert!(http_out.contains("200 OK"), "{http_out}");
        assert!(http_out.ends_with("remote-vite-ok"), "{http_out}");
    }

    // 2. Non-loopback SOCKS5 CONNECT `example.com:80` MUST fail closed (`0x02` connection not allowed)
    {
        let mut s = TcpStream::connect((Ipv4Addr::LOCALHOST, socks_info.local_port))
            .await
            .unwrap();
        s.write_all(&[0x05, 0x01, 0x00]).await.unwrap();
        let mut method_reply = [0u8; 2];
        s.read_exact(&mut method_reply).await.unwrap();
        let host_bytes = b"example.com";
        let mut req = vec![0x05, 0x01, 0x00, 0x03, host_bytes.len() as u8];
        req.extend_from_slice(host_bytes);
        req.extend_from_slice(&80u16.to_be_bytes());
        s.write_all(&req).await.unwrap();
        let mut conn_reply = [0u8; 10];
        s.read_exact(&mut conn_reply).await.unwrap();
        assert_eq!(conn_reply[1], 0x02);
    }

    assert!(preview_mgr.close(&socks_info.tunnel_id).await);
    dev_task.abort();
    remote_preview_task.abort();
}

#[tokio::test]
async fn server_owner_lock_persisted_runtime_and_desktop_primary_local_daemon_reuse() {
    use crate::kivio_link::ownership::{
        probe_reusable_local_daemon, OwnershipError, ServerOwnershipGuard,
    };

    let h = MultiDeviceHarness::start().await;
    let env_id = h
        .gateway
        .kivio_link()
        .descriptor_service()
        .environment_id()
        .to_owned();

    // Acquire exclusive `server-owner.sqlite` lock & publish `server-runtime.json` as `kivio up` daemon
    let guard = ServerOwnershipGuard::acquire(h.dir.path()).unwrap();
    guard
        .publish_runtime("127.0.0.1", h.addr.port(), &env_id, "daemon")
        .unwrap();

    // Desktop Kivio attempting to acquire the same `app_data_dir()` sees `AlreadyOwned`...
    assert!(matches!(
        ServerOwnershipGuard::acquire(h.dir.path()),
        Err(OwnershipError::AlreadyOwned { .. })
    ));

    // ...and seamlessly probes & reuses the running local daemon via `PrimaryLocalBootstrap`!
    let reused = probe_reusable_local_daemon(h.dir.path())
        .await
        .expect("Desktop should reuse running same-version local kivio up daemon");
    assert!(reused.reused_daemon);
    assert_eq!(reused.environment_id, env_id);
    assert_eq!(reused.http_base_url, format!("http://127.0.0.1:{}", h.addr.port()));
    let local_bearer = reused
        .bearer_token
        .as_deref()
        .expect("local admin bearer token should be returned");

    // Verify Desktop's local admin bearer token works over `/api/v1/rpc` (including local-admin-only RPCs!) AND `/ws/v1`!
    let rpc_resp = h
        .client
        .post(format!("{}/api/v1/rpc", reused.http_base_url))
        .bearer_auth(local_bearer)
        .json(&json!({ "cmd": "chat_get_conversations" }))
        .send()
        .await
        .unwrap();
    assert_eq!(rpc_resp.status(), StatusCode::OK);

    let admin_only_resp = h
        .client
        .post(format!("{}/api/v1/rpc", reused.http_base_url))
        .bearer_auth(local_bearer)
        .json(&json!({ "cmd": "kivio_link_host_snapshot" }))
        .send()
        .await
        .unwrap();
    assert_eq!(admin_only_resp.status(), StatusCode::OK);

    let ticket_resp = h
        .client
        .post(format!("{}/api/v1/auth/ws-ticket", reused.http_base_url))
        .bearer_auth(local_bearer)
        .send()
        .await
        .unwrap();
    assert_eq!(ticket_resp.status(), StatusCode::OK);
    let ticket_json: Value = ticket_resp.json().await.unwrap();
    let ticket = ticket_json["ticket"].as_str().unwrap();

    let (mut ws, _) = tokio_tungstenite::connect_async(format!(
        "{}/ws/v1?ticket={ticket}",
        reused.ws_base_url
    ))
    .await
    .unwrap();
    let hello = recv_ws_json(&mut ws).await;
    assert_eq!(hello["type"], "hello");
    assert_eq!(hello["environmentId"], env_id);

    drop(guard);
}
