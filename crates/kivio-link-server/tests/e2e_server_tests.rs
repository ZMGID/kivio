use futures::{SinkExt, StreamExt};
use kivio_link_proto::*;
use kivio_link_server::{start_server, PublicUrlConfig, RunningLinkServer, ServerConfig};
use serde_json::{json, Value};
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;
use tempfile::TempDir;
use tokio::net::TcpListener;
use tokio::sync::{mpsc, Mutex};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::Message as TungMessage;
use uuid::Uuid;

fn now_secs() -> i64 {
    chrono::Utc::now().timestamp()
}

async fn spawn_test_server_on_subpath(
    temp_dir: &TempDir,
    subpath: &str,
    idle_reap_grace_secs: i64,
) -> RunningLinkServer {
    // Reserve an ephemeral port first so KIVIO_LINK_PUBLIC_URL matches the exact bound port!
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
    config.allow_password_auth = true;
    config.idle_reap_grace_secs = idle_reap_grace_secs;
    config.never_connected_reap_grace_secs = 3600;
    config.reap_sweep_interval_ms = 100;
    start_server(config).await.expect("start kivio-link-server")
}

type ReceivedWebhookList = Arc<Mutex<Vec<(String, String, Vec<u8>)>>>;
type InFlightHttpReq = (String, String, Vec<(String, String)>, Vec<u8>);

#[derive(Clone)]
struct SimulatedHostContext {
    env_id: String,
    host_key: Ed25519KeyPair,
    relay_issuer: String,
    cloud_mint_pub_pem: String,
    minted_credentials: Arc<Mutex<Vec<(String, String)>>>,
    received_webhooks: ReceivedWebhookList,
}

/// Spawns a simulated Kivio Host reverse-tunnel daemon connecting outbound to `/api/v1/tunnel/connect`.
async fn connect_simulated_host_tunnel(
    tunnel_ws_url: &str,
    env_credential: &str,
    ctx: SimulatedHostContext,
) -> (mpsc::Sender<()>, i64) {
    let now = now_secs();
    let auth_claims = TunnelAuthClaims {
        iss: env_issuer(&ctx.env_id),
        aud: ctx.relay_issuer.clone(),
        sub: ctx.env_id.clone(),
        jti: Uuid::new_v4().to_string(),
        iat: now,
        exp: now + 120,
        environment_id: ctx.env_id.clone(),
        nonce: Some(Uuid::new_v4().to_string()),
        update_restart: false,
    };
    let tunnel_proof = ctx
        .host_key
        .sign_jwt(TUNNEL_AUTH_TYP, &auth_claims)
        .expect("sign tunnel auth proof");

    let mut req = tunnel_ws_url.into_client_request().unwrap();
    req.headers_mut().insert(
        "authorization",
        format!("Bearer {env_credential}").parse().unwrap(),
    );
    req.headers_mut()
        .insert("x-kivio-tunnel-proof", tunnel_proof.parse().unwrap());

    let (mut ws, _) = tokio_tungstenite::connect_async(req)
        .await
        .expect("connect simulated host tunnel WS");

    // Read initial Hello frame
    let first_msg = ws.next().await.unwrap().unwrap();
    let hello = match first_msg {
        TungMessage::Binary(b) => TunnelFrame::decode_ws_message(true, &b).unwrap(),
        TungMessage::Text(t) => TunnelFrame::decode_ws_message(false, t.as_bytes()).unwrap(),
        other => panic!("expected Hello frame, got {other:?}"),
    };
    let generation = match hello {
        TunnelFrame::Hello {
            environment_id,
            generation,
            ..
        } => {
            assert_eq!(environment_id, ctx.env_id);
            generation
        }
        other => panic!("expected Hello, got {other:?}"),
    };

    let (stop_tx, mut stop_rx) = mpsc::channel::<()>(1);

    tokio::spawn(async move {
        let mut http_req_meta: std::collections::HashMap<u32, InFlightHttpReq> =
            std::collections::HashMap::new();
        let mut open_ws_streams: std::collections::HashSet<u32> =
            std::collections::HashSet::new();

        loop {
            tokio::select! {
                _ = stop_rx.recv() => {
                    let _ = ws.close(None).await;
                    break;
                }
                maybe_msg = ws.next() => {
                    let Some(Ok(msg)) = maybe_msg else { break };
                    let frame = match msg {
                        TungMessage::Binary(b) => TunnelFrame::decode_ws_message(true, &b).unwrap(),
                        TungMessage::Text(t) => TunnelFrame::decode_ws_message(false, t.as_bytes()).unwrap(),
                        TungMessage::Ping(p) => {
                            let _ = ws.send(TungMessage::Pong(p)).await;
                            continue;
                        }
                        TungMessage::Close(_) => break,
                        _ => continue,
                    };

                    match frame {
                        TunnelFrame::Ping { seq, sent_at_ms } => {
                            let pong = TunnelFrame::Pong {
                                seq,
                                sent_at_ms,
                                echoed_at_ms: chrono::Utc::now().timestamp_millis(),
                            };
                            let _ = ws.send(TungMessage::Binary(pong.encode_binary().into())).await;
                        }
                        TunnelFrame::HttpRequestStart {
                            stream_id,
                            method,
                            path_and_query,
                            headers,
                            end_stream,
                        } => {
                            if end_stream {
                                let (st, res_headers, res_body) = handle_simulated_host_http(
                                    &ctx,
                                    &method,
                                    &path_and_query,
                                    &headers,
                                    &[],
                                )
                                .await;
                                send_http_reply(&mut ws, stream_id, st, res_headers, res_body).await;
                            } else {
                                http_req_meta.insert(
                                    stream_id,
                                    (method, path_and_query, headers, Vec::new()),
                                );
                            }
                        }
                        TunnelFrame::HttpRequestBody {
                            stream_id,
                            data,
                            end_stream,
                        } => {
                            // Replenish stream window back to server for large uploads
                            if !data.is_empty() {
                                let win = TunnelFrame::StreamWindowUpdate {
                                    stream_id,
                                    delta_bytes: u32::try_from(data.len()).unwrap(),
                                };
                                let _ = ws.send(TungMessage::Binary(win.encode_binary().into())).await;
                            }
                            if let Some(entry) = http_req_meta.get_mut(&stream_id) {
                                entry.3.extend_from_slice(&data);
                                if end_stream {
                                    let (method, path_and_query, headers, body) =
                                        http_req_meta.remove(&stream_id).unwrap();
                                    let (st, res_headers, res_body) = handle_simulated_host_http(
                                        &ctx,
                                        &method,
                                        &path_and_query,
                                        &headers,
                                        &body,
                                    )
                                    .await;
                                    send_http_reply(&mut ws, stream_id, st, res_headers, res_body)
                                        .await;
                                }
                            }
                        }
                        TunnelFrame::WsOpen {
                            stream_id,
                            path_and_query,
                            subprotocols,
                            ..
                        } => {
                            if path_and_query.contains("ticket=reject") {
                                let ack = TunnelFrame::WsOpenAck {
                                    stream_id,
                                    status: 401,
                                    selected_subprotocol: None,
                                    headers: vec![],
                                };
                                let _ = ws.send(TungMessage::Binary(ack.encode_binary().into())).await;
                            } else {
                                open_ws_streams.insert(stream_id);
                                let ack = TunnelFrame::WsOpenAck {
                                    stream_id,
                                    status: 101,
                                    selected_subprotocol: subprotocols.first().cloned(),
                                    headers: vec![],
                                };
                                let _ = ws.send(TungMessage::Binary(ack.encode_binary().into())).await;
                            }
                        }
                        TunnelFrame::WsFrame {
                            stream_id,
                            frame_kind,
                            data,
                        } => {
                            if !open_ws_streams.contains(&stream_id) {
                                continue;
                            }
                            if !data.is_empty() {
                                let win = TunnelFrame::StreamWindowUpdate {
                                    stream_id,
                                    delta_bytes: u32::try_from(data.len()).unwrap(),
                                };
                                let _ = ws.send(TungMessage::Binary(win.encode_binary().into())).await;
                            }
                            let reply_data = if frame_kind == WsTunnelFrameKind::Text
                                && std::str::from_utf8(&data)
                                    .ok()
                                    .is_some_and(|s| s.contains("\"Ping\""))
                            {
                                br#"{"_tag":"Pong","serverTimeMs":1765000000000}"#.to_vec()
                            } else {
                                data
                            };
                            let echo = TunnelFrame::WsFrame {
                                stream_id,
                                frame_kind,
                                data: reply_data,
                            };
                            let _ = ws.send(TungMessage::Binary(echo.encode_binary().into())).await;
                        }
                        TunnelFrame::WsClose {
                            stream_id,
                            code,
                            reason,
                        } => {
                            open_ws_streams.remove(&stream_id);
                            let close_ack = TunnelFrame::WsClose {
                                stream_id,
                                code,
                                reason,
                            };
                            let _ = ws
                                .send(TungMessage::Binary(close_ack.encode_binary().into()))
                                .await;
                        }
                        _ => {}
                    }
                }
            }
        }
    });

    (stop_tx, generation)
}

async fn send_http_reply<S>(
    ws: &mut S,
    stream_id: u32,
    status: u16,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
) where
    S: futures::Sink<TungMessage> + Unpin,
{
    let start = TunnelFrame::HttpResponseStart {
        stream_id,
        status,
        headers,
        end_stream: body.is_empty(),
    };
    let _ = ws
        .send(TungMessage::Binary(start.encode_binary().into()))
        .await;
    if !body.is_empty() {
        let chunk = TunnelFrame::HttpResponseBody {
            stream_id,
            data: body,
            end_stream: true,
        };
        let _ = ws
            .send(TungMessage::Binary(chunk.encode_binary().into()))
            .await;
    }
}

async fn handle_simulated_host_http(
    ctx: &SimulatedHostContext,
    method: &str,
    path_and_query: &str,
    headers: &[(String, String)],
    body: &[u8],
) -> (u16, Vec<(String, String)>, Vec<u8>) {
    let find_hdr = |name: &str| -> Option<String> {
        headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.clone())
    };
    let path = path_and_query
        .split_once('?')
        .map(|(p, _)| p)
        .unwrap_or(path_and_query);

    match (method, path) {
        ("POST", "/api/v1/cloud/health") => {
            let req: CloudHealthHttpRequest = serde_json::from_slice(body).unwrap();
            let expected_aud = env_issuer(&ctx.env_id);
            let claims: HealthRequestClaims = verify_ed25519_jwt(
                &req.proof,
                &JwtVerifyOptions::new(
                    &ctx.cloud_mint_pub_pem,
                    HEALTH_REQUEST_TYP,
                    &ctx.relay_issuer,
                    &expected_aud,
                    now_secs(),
                ),
            )
            .expect("host verify relay health request JWT");

            let checked_at = chrono::Utc::now().to_rfc3339();
            let descriptor = json!({
                "environmentId": ctx.env_id,
                "label": "Mac Studio Host",
                "serverVersion": "4.0.7",
                "protocolVersion": 1,
                "alwaysOn": true
            });
            let now = now_secs();
            let res_claims = HealthResponseClaims {
                iss: expected_aud,
                aud: ctx.relay_issuer.clone(),
                sub: ctx.env_id.clone(),
                jti: Uuid::new_v4().to_string(),
                iat: now,
                exp: now + 120,
                environment_id: ctx.env_id.clone(),
                request_nonce: claims.nonce,
                status: "online".to_string(),
                descriptor: descriptor.clone(),
                checked_at: checked_at.clone(),
            };
            let proof = ctx
                .host_key
                .sign_jwt(HEALTH_RESPONSE_TYP, &res_claims)
                .unwrap();
            let out = CloudHealthHttpResponse {
                environment_id: ctx.env_id.clone(),
                status: "online".to_string(),
                descriptor,
                checked_at,
                proof,
            };
            (
                200,
                vec![("content-type".to_string(), "application/json".to_string())],
                serde_json::to_vec(&out).unwrap(),
            )
        }
        ("POST", "/api/v1/cloud/mint") => {
            let req: CloudMintHttpRequest = serde_json::from_slice(body).unwrap();
            let expected_aud = env_issuer(&ctx.env_id);
            let claims: MintRequestClaims = verify_ed25519_jwt(
                &req.proof,
                &JwtVerifyOptions::new(
                    &ctx.cloud_mint_pub_pem,
                    MINT_REQUEST_TYP,
                    &ctx.relay_issuer,
                    &expected_aud,
                    now_secs(),
                ),
            )
            .expect("host verify relay mint request JWT");

            let credential = format!("boot_{}", Uuid::new_v4().simple());
            ctx.minted_credentials.lock().await.push((
                credential.clone(),
                claims.client_proof_key_thumbprint.clone(),
            ));

            let now = now_secs();
            let exp = now + 3600;
            let expires_at = (chrono::Utc::now() + chrono::Duration::seconds(3600)).to_rfc3339();
            let res_claims = MintResponseClaims {
                iss: expected_aud,
                aud: ctx.relay_issuer.clone(),
                sub: ctx.env_id.clone(),
                jti: Uuid::new_v4().to_string(),
                iat: now,
                exp,
                environment_id: ctx.env_id.clone(),
                client_proof_key_thumbprint: claims.client_proof_key_thumbprint,
                request_nonce: claims.nonce,
                credential: credential.clone(),
            };
            let proof = ctx
                .host_key
                .sign_jwt(MINT_RESPONSE_TYP, &res_claims)
                .unwrap();
            let out = CloudMintHttpResponse {
                credential,
                expires_at,
                proof,
            };
            (
                200,
                vec![("content-type".to_string(), "application/json".to_string())],
                serde_json::to_vec(&out).unwrap(),
            )
        }
        ("POST", "/oauth/token") => {
            // Reconstruct external URL from X-Forwarded-Proto + X-Forwarded-Host + X-Forwarded-Prefix + path
            // to prove sub-path DPoP `htu` alignment across link-server <-> host-core <-> client-runtime!
            let proto = find_hdr("x-forwarded-proto").expect("x-forwarded-proto");
            let host = find_hdr("x-forwarded-host").expect("x-forwarded-host");
            let prefix = find_hdr("x-forwarded-prefix").expect("x-forwarded-prefix");
            let reconstructed_htu = format!("{proto}://{host}{prefix}{path}");
            let orig_url = find_hdr("x-kivio-original-url").expect("x-kivio-original-url");
            assert_eq!(reconstructed_htu, orig_url);

            let dpop_hdr = find_hdr("dpop");
            let verified_dpop = verify_dpop_proof(&DpopVerifyInput::new(
                dpop_hdr.as_deref(),
                "POST",
                &reconstructed_htu,
                now_secs(),
            ))
            .expect("host verify client DPoP over tunnel");

            let body_val: Value = serde_json::from_slice(body).unwrap();
            let subj = body_val["subject_token"].as_str().unwrap_or("");
            let valid = ctx
                .minted_credentials
                .lock()
                .await
                .iter()
                .any(|(cred, jkt)| cred == subj && jkt == &verified_dpop.thumbprint);
            if !valid {
                return (
                    401,
                    vec![("content-type".to_string(), "application/json".to_string())],
                    br#"{"error":"invalid_grant"}"#.to_vec(),
                );
            }
            (
                200,
                vec![("content-type".to_string(), "application/json".to_string())],
                serde_json::to_vec(&json!({
                    "access_token": "env_dpop_session_token_1",
                    "token_type": "DPoP",
                    "expires_in": 3600
                }))
                .unwrap(),
            )
        }
        ("GET", "/api/v1/descriptor") => (
            200,
            vec![("content-type".to_string(), "application/json".to_string())],
            serde_json::to_vec(&json!({
                "environmentId": ctx.env_id,
                "label": "Mac Studio Host",
                "protocolVersion": 1,
            }))
            .unwrap(),
        ),
        ("POST", "/api/v1/rpc-echo") => (
            200,
            vec![("content-type".to_string(), "application/json".to_string())],
            serde_json::to_vec(&json!({
                "receivedBytes": body.len(),
            }))
            .unwrap(),
        ),
        _ if path.starts_with("/hooks/") => {
            let delivery_hdr =
                find_hdr(HOOK_DELIVERY_HEADER).expect("missing x-kivio-relay-delivery JWT");
            let expected_aud = env_issuer(&ctx.env_id);
            let verified_delivery: HookDeliveryClaims = verify_ed25519_jwt(
                &delivery_hdr,
                &JwtVerifyOptions::new(
                    &ctx.cloud_mint_pub_pem,
                    HOOK_DELIVERY_TYP,
                    &ctx.relay_issuer,
                    &expected_aud,
                    now_secs(),
                ),
            )
            .expect("verify relay hook delivery JWT");
            ctx.received_webhooks.lock().await.push((
                verified_delivery.hook_id,
                path_and_query.to_string(),
                body.to_vec(),
            ));
            (
                200,
                vec![("content-type".to_string(), "application/json".to_string())],
                br#"{"accepted":true}"#.to_vec(),
            )
        }
        _ => (404, vec![], b"not found".to_vec()),
    }
}

#[tokio::test]
async fn full_e2e_auth_dpop_broker_subpath_tunnel_ws_reaper_host_requests_and_webhooks() {
    let temp = TempDir::new().unwrap();
    let server = spawn_test_server_on_subpath(&temp, "/kivio-link", 1).await;
    let base_subpath = server.state.config.public_url.relay_issuer.clone();
    let root_stripped = format!("http://{}", server.local_addr);
    let http = reqwest::Client::new();

    // 1. Verify 0700 / 0600 private CloudMintSigner permissions (NO OS Keychain!)
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let key_path = temp.path().join("private/cloud_mint_key.json");
        let dir_mode = std::fs::metadata(key_path.parent().unwrap())
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        let file_mode = std::fs::metadata(&key_path).unwrap().permissions().mode() & 0o777;
        assert_eq!(dir_mode, 0o700, "private dir must be 0700");
        assert_eq!(file_mode, 0o600, "signing key file must be 0600");
    }

    // 2. Health works BOTH behind prefix-stripping Nginx (/api/v1/health) AND direct sub-path (/kivio-link/api/v1/health)
    let health_stripped: HealthResponse = http
        .get(format!("{root_stripped}/api/v1/health"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let health_prefixed: HealthResponse = http
        .get(format!("{base_subpath}/api/v1/health"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(health_stripped.ok);
    assert_eq!(health_stripped, health_prefixed);
    assert_eq!(health_prefixed.relay_issuer, base_subpath);

    // 3. Register, Login, Me, PKCE S256 & OAuth Device Grant
    let reg: AuthTokenResponse = http
        .post(format!("{base_subpath}/api/v1/auth/register"))
        .json(&json!({
            "email": "Owner@Example.com",
            "password": "correct-horse-battery-staple",
            "displayName": "ZM"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(reg.user.id, reg.user.user_id);
    assert_eq!(reg.user.email, "owner@example.com");

    let login: AuthTokenResponse = http
        .post(format!("{base_subpath}/api/v1/auth/login"))
        .json(&json!({
            "email": "owner@example.com",
            "password": "correct-horse-battery-staple"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let me: MeResponse = http
        .get(format!("{base_subpath}/api/v1/auth/me"))
        .bearer_auth(&login.access_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(me.user.user_id, reg.user.user_id);

    // PKCE S256
    let verifier = "v_0123456789abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ";
    let challenge = {
        use base64::Engine;
        use sha2::Digest;
        base64::engine::general_purpose::URL_SAFE_NO_PAD
            .encode(sha2::Sha256::digest(verifier.as_bytes()))
    };
    let pkce_code: PkceAuthorizeResponse = http
        .post(format!("{base_subpath}/api/v1/auth/pkce/authorize"))
        .bearer_auth(&login.access_token)
        .json(&json!({
            "client_id": "kivio-desktop",
            "code_challenge": challenge,
            "code_challenge_method": "S256"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let pkce_tok: OAuthTokenResponse = http
        .post(format!("{base_subpath}/oauth/token"))
        .form(&[
            ("grant_type", "authorization_code"),
            ("code", &pkce_code.code),
            ("code_verifier", verifier),
            ("client_id", "kivio-desktop"),
        ])
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(!pkce_tok.access_token.is_empty());

    // OAuth Device Grant
    let dev: DeviceAuthResponse = http
        .post(format!("{base_subpath}/oauth/device"))
        .json(&json!({ "client_id": "kivio-cli" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let pending_res = http
        .post(format!("{base_subpath}/oauth/token"))
        .json(&json!({
            "grant_type": "urn:ietf:params:oauth:grant-type:device_code",
            "device_code": dev.device_code
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(pending_res.status(), 400);
    let pending_json: Value = pending_res.json().await.unwrap();
    assert_eq!(pending_json["error"], "authorization_pending");

    let approved_dev: DeviceApproveResponse = http
        .post(format!("{base_subpath}/oauth/device/approve"))
        .bearer_auth(&login.access_token)
        .json(&json!({ "userCode": dev.user_code }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(approved_dev.ok);

    let cli_tok: OAuthTokenResponse = http
        .post(format!("{base_subpath}/oauth/token"))
        .json(&json!({
            "grant_type": "urn:ietf:params:oauth:grant-type:device_code",
            "device_code": dev.device_code
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(!cli_tok.access_token.is_empty());

    // 4. Link Host Environment #1 & Connect Outbound Multiplexed Reverse Tunnel
    let env_id = Uuid::new_v4().to_string();
    let host_key = Ed25519KeyPair::generate().unwrap();
    let now = now_secs();
    let link_claims = LinkProofClaims {
        iss: env_issuer(&env_id),
        aud: base_subpath.clone(),
        sub: env_id.clone(),
        jti: Uuid::new_v4().to_string(),
        iat: now,
        exp: now + 300,
        environment_id: env_id.clone(),
        environment_public_key: host_key.public_key_pem().to_string(),
        descriptor: json!({
            "environmentId": env_id,
            "label": "Mac Studio Host",
            "protocolVersion": 1
        }),
        challenge: None,
        nonce: Some(Uuid::new_v4().to_string()),
        scopes: vec![
            "managed_tunnels".to_string(),
            "agent_activity_notifications".to_string(),
        ],
    };
    let link_proof = host_key.sign_jwt(LINK_PROOF_TYP, &link_claims).unwrap();
    let link_res: EnvironmentLinkResponse = http
        .post(format!("{base_subpath}/api/v1/environments/link"))
        .bearer_auth(&cli_tok.access_token)
        .json(&json!({
            "proof": link_proof,
            "managedTunnelsEnabled": true,
            "notificationsEnabled": true,
            "holdWebhooksWhileOffline": true
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(link_res.ok);
    assert_eq!(
        link_res.endpoint.http_base_url,
        format!("{base_subpath}/t/{env_id}/")
    );
    assert_eq!(
        link_res.endpoint.ws_base_url,
        format!("ws://{}/kivio-link/t/{env_id}/", server.local_addr)
    );

    let host_ctx = SimulatedHostContext {
        env_id: env_id.clone(),
        host_key: host_key.clone(),
        relay_issuer: base_subpath.clone(),
        cloud_mint_pub_pem: link_res.cloud_mint_public_key.clone(),
        minted_credentials: Arc::new(Mutex::new(Vec::new())),
        received_webhooks: Arc::new(Mutex::new(Vec::new())),
    };

    let (stop_tunnel_1, gen_1) = connect_simulated_host_tunnel(
        &link_res.tunnel_connect_url,
        &link_res.environment_credential,
        host_ctx.clone(),
    )
    .await;
    assert_eq!(gen_1, 1);

    // Discovery shows environment online with live health descriptor
    let envs_online: ListEnvironmentsResponse = http
        .get(format!("{base_subpath}/api/v1/environments"))
        .bearer_auth(&login.access_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(envs_online.environments.len(), 1);
    assert_eq!(envs_online.environments[0].status, "online");
    assert_eq!(
        envs_online.environments[0]
            .descriptor
            .as_ref()
            .unwrap()["alwaysOn"],
        json!(true)
    );

    // 5. Zero-Trust DPoP Bootstrap Broker (Clock Skew, Replay Rejection, & Valid Exchange)
    let client_dpop = DpopKeyPair::generate();
    let connect_url = format!("{base_subpath}/api/v1/environments/{env_id}/connect");

    // 5a. Clock-skewed DPoP proof (>300s) -> explicit 401 clock_skew + serverTimeMs header
    let skewed_proof = client_dpop
        .sign_proof(
            "POST",
            &connect_url,
            now_secs() - 900,
            "skew-jti-1",
            Some(&login.access_token),
        )
        .unwrap();
    let skew_resp = http
        .post(&connect_url)
        .bearer_auth(&login.access_token)
        .header("DPoP", &skewed_proof)
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(skew_resp.status(), 401);
    assert!(skew_resp.headers().contains_key("x-kivio-server-time-ms"));
    let skew_body: Value = skew_resp.json().await.unwrap();
    assert_eq!(skew_body["dpopFailureReason"], "clock_skew");
    assert_eq!(skew_body["dpop_failure_reason"], "clock_skew");

    // 5b. Valid DPoP proof -> mints bootstrap credential bound to client's JWK thumbprint
    let valid_dpop = client_dpop
        .sign_proof(
            "POST",
            &connect_url,
            now_secs(),
            "connect-jti-1",
            Some(&login.access_token),
        )
        .unwrap();
    let connect_res: EnvironmentConnectResponse = http
        .post(&connect_url)
        .bearer_auth(&login.access_token)
        .header("DPoP", &valid_dpop)
        .json(&json!({ "deviceId": "mobile-1" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(connect_res.credential.starts_with("boot_"));

    // 5c. Replaying exact same DPoP proof jti MUST fail with 401 replay
    let replay_resp = http
        .post(&connect_url)
        .bearer_auth(&login.access_token)
        .header("DPoP", &valid_dpop)
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(replay_resp.status(), 401);
    let replay_body: Value = replay_resp.json().await.unwrap();
    assert_eq!(replay_body["dpopFailureReason"], "replay");

    // 6. Client redeems bootstrap credential DIRECTLY with host over `/t/<envId>/oauth/token`
    // (proving sub-path X-Forwarded-Prefix DPoP `htu` reconstruction!)
    let host_token_url = format!("{}oauth/token", connect_res.endpoint.http_base_url);
    let host_dpop_proof = client_dpop
        .sign_proof("POST", &host_token_url, now_secs(), "host-tok-jti-1", None)
        .unwrap();
    let host_session_res = http
        .post(&host_token_url)
        .header("DPoP", &host_dpop_proof)
        .json(&json!({
            "grant_type": "urn:ietf:params:oauth:grant-type:token-exchange",
            "subject_token": connect_res.credential
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(host_session_res.status(), 200);
    let host_session_json: Value = host_session_res.json().await.unwrap();
    assert_eq!(
        host_session_json["access_token"],
        "env_dpop_session_token_1"
    );

    // 7. Raw WebSocket-over-Tunnel Upgrade Roundtrip (& Pre-upgrade 401 Rejection)
    let bad_ws_url = format!(
        "{}ws/v1?ticket=reject",
        connect_res.endpoint.ws_base_url
    );
    let bad_ws_err = tokio_tungstenite::connect_async(&bad_ws_url)
        .await
        .unwrap_err();
    assert!(
        bad_ws_err.to_string().contains("401"),
        "expected HTTP 401 pre-upgrade rejection, got {bad_ws_err}"
    );

    let good_ws_url = format!("{}ws/v1?ticket=ok", connect_res.endpoint.ws_base_url);
    let mut ws_req = good_ws_url.into_client_request().unwrap();
    ws_req
        .headers_mut()
        .insert("sec-websocket-protocol", "kivio.v1".parse().unwrap());
    let (mut client_ws, ws_resp) = tokio_tungstenite::connect_async(ws_req)
        .await
        .expect("connect client WS over reverse tunnel");
    assert_eq!(
        ws_resp
            .headers()
            .get("sec-websocket-protocol")
            .unwrap()
            .to_str()
            .unwrap(),
        "kivio.v1"
    );

    client_ws
        .send(TungMessage::Text(r#"{"_tag":"Ping"}"#.into()))
        .await
        .unwrap();
    let pong_msg = client_ws.next().await.unwrap().unwrap();
    assert!(pong_msg.into_text().unwrap().contains("\"Pong\""));

    let big_binary = vec![0xABu8; 90_000]; // larger than 64 KiB chunk size -> exercises flow control
    client_ws
        .send(TungMessage::Binary(big_binary.clone().into()))
        .await
        .unwrap();
    let echoed_bin = client_ws.next().await.unwrap().unwrap();
    assert_eq!(echoed_bin.into_data().as_ref(), big_binary.as_slice());
    client_ws.close(None).await.unwrap();

    // 8. Activity Publishing & Retrieval
    let act_state = AgentActivityStateDto {
        environment_id: env_id.clone(),
        thread_id: "thread-1".to_string(),
        project_title: "kivio".to_string(),
        thread_title: "Deploy Kivio Link".to_string(),
        phase: AgentAwarenessPhase::Running,
        headline: "Running tests".to_string(),
        detail: Some("Step 4/5".to_string()),
        model_title: "Claude".to_string(),
        updated_at: chrono::Utc::now().to_rfc3339(),
        deep_link: None,
    };
    let act_proof = host_key
        .sign_jwt(
            ACTIVITY_PUBLISH_TYP,
            &ActivityPublishClaims {
                iss: env_issuer(&env_id),
                aud: base_subpath.clone(),
                sub: env_id.clone(),
                jti: Uuid::new_v4().to_string(),
                iat: now_secs(),
                exp: now_secs() + 120,
                environment_id: env_id.clone(),
                thread_id: "thread-1".to_string(),
                nonce: None,
                state: Some(act_state.clone()),
            },
        )
        .unwrap();
    let act_pub_res = http
        .post(format!("{base_subpath}/api/v1/activity/publish"))
        .bearer_auth(&link_res.environment_credential)
        .json(&ActivityPublishRequest {
            environment_id: env_id.clone(),
            thread_id: "thread-1".to_string(),
            state: Some(act_state),
            proof: act_proof,
        })
        .send()
        .await
        .unwrap();
    assert_eq!(act_pub_res.status(), 200);

    let act_list: ActivityListResponse = http
        .get(format!("{base_subpath}/api/v1/activity"))
        .bearer_auth(&login.access_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(act_list.active_count, 1);
    assert_eq!(act_list.activities.len(), 1);
    assert_eq!(act_list.items.len(), 1);

    // 9. Idle Reaper (`tunnel_released`) + Offline Held Webhooks -> Drain on Tunnel Reconnect!
    let _ = stop_tunnel_1.send(()).await;
    // Wait for disconnect + 1s reaper sweep
    tokio::time::sleep(Duration::from_millis(1400)).await;

    let envs_reaped: ListEnvironmentsResponse = http
        .get(format!("{base_subpath}/api/v1/environments"))
        .bearer_auth(&login.access_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(envs_reaped.environments[0].status, "offline");
    assert_eq!(
        envs_reaped.environments[0].offline_reason.as_deref(),
        Some("tunnel_released")
    );

    // Post 2 webhooks while offline (`holdWebhooksWhileOffline: true`)
    for idx in 1..=2 {
        let wh_res = http
            .post(format!("{base_subpath}/hooks/{env_id}/gh-hook?seq={idx}"))
            .header("x-github-event", "push")
            .body(format!("{{\"commit\":{idx}}}"))
            .send()
            .await
            .unwrap();
        assert_eq!(wh_res.status(), 202);
        let wh_json: WebhookQueuedResponse = wh_res.json().await.unwrap();
        assert!(wh_json.queued);
    }

    // Reconnect tunnel -> generation advances & held webhooks automatically drain in FIFO order!
    let (stop_tunnel_2, gen_2) = connect_simulated_host_tunnel(
        &link_res.tunnel_connect_url,
        &link_res.environment_credential,
        host_ctx.clone(),
    )
    .await;
    assert!(gen_2 > gen_1, "generation must advance across reap + reconnect");

    tokio::time::sleep(Duration::from_millis(300)).await;
    {
        let received = host_ctx.received_webhooks.lock().await;
        assert_eq!(received.len(), 2);
        assert_eq!(received[0].0, "gh-hook");
        assert_eq!(received[0].1, "/hooks/gh-hook?seq=1");
        assert_eq!(received[0].2, b"{\"commit\":1}");
        assert_eq!(received[1].1, "/hooks/gh-hook?seq=2");
        assert_eq!(received[1].2, b"{\"commit\":2}");
    }
    let _ = stop_tunnel_2.send(()).await;

    // 10. Unattended Host Request (`kivio link --for owner@example.com`) & One-Time Approval Claim
    let headless_env_id = Uuid::new_v4().to_string();
    let headless_key = Ed25519KeyPair::generate().unwrap();
    let hr_create_proof = headless_key
        .sign_jwt(
            HOST_REQUEST_TYP,
            &HostRequestCreateClaims {
                iss: env_issuer(&headless_env_id),
                aud: base_subpath.clone(),
                sub: headless_env_id.clone(),
                jti: Uuid::new_v4().to_string(),
                iat: now_secs(),
                exp: now_secs() + 300,
                action: "create".to_string(),
                environment_id: headless_env_id.clone(),
                environment_public_key: headless_key.public_key_pem().to_string(),
                address: "owner@example.com".to_string(),
                managed_tunnels_enabled: true,
                reported: HostRequestReportedDto {
                    host_name: "Ubuntu Build Box".to_string(),
                    platform: "linux".to_string(),
                    arch: "x86_64".to_string(),
                    version: "4.0.7".to_string(),
                },
                nonce: None,
            },
        )
        .unwrap();

    let hr_view: HostRequestHostViewDto = http
        .post(format!("{base_subpath}/api/v1/host-requests"))
        .json(&json!({ "proof": hr_create_proof }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(hr_view.status, "pending");
    assert!(hr_view.request_id.starts_with("hr_"));

    // User lists pending via POST /api/v1/host-requests (`{ action: "list" }`) AND GET /api/v1/host-requests
    let listed_post: ListHostRequestsResponse = http
        .post(format!("{base_subpath}/api/v1/host-requests"))
        .bearer_auth(&login.access_token)
        .json(&json!({ "action": "list" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(listed_post.requests.len(), 1);
    assert_eq!(
        listed_post.requests[0].verification_code,
        hr_view.verification_code
    );
    assert_eq!(listed_post.requests[0].label, "Ubuntu Build Box");

    // User approves
    let approved_hr: HostRequestRecordDto = http
        .post(format!(
            "{base_subpath}/api/v1/host-requests/{}/approve",
            hr_view.request_id
        ))
        .bearer_auth(&login.access_token)
        .json(&json!({
            "hostKeyThumbprint": headless_key.thumbprint()
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(approved_hr.status, "approved");
    assert_eq!(approved_hr.ok, Some(true));

    // Host polls GET /api/v1/host-requests/:id with X-Kivio-Host-Proof -> receives challenge
    let poll_proof = headless_key
        .sign_jwt(
            HOST_REQUEST_TYP,
            &HostRequestActionClaims {
                iss: env_issuer(&headless_env_id),
                aud: base_subpath.clone(),
                sub: headless_env_id.clone(),
                jti: Uuid::new_v4().to_string(),
                iat: now_secs(),
                exp: now_secs() + 300,
                action: "poll".to_string(),
                request_id: hr_view.request_id.clone(),
                environment_id: headless_env_id.clone(),
                environment_public_key: headless_key.public_key_pem().to_string(),
                nonce: None,
            },
        )
        .unwrap();
    let polled_view: HostRequestHostViewDto = http
        .get(format!(
            "{base_subpath}/api/v1/host-requests/{}",
            hr_view.request_id
        ))
        .header("X-Kivio-Host-Proof", poll_proof)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(polled_view.status, "approved");
    let claim_challenge = polled_view.challenge.expect("approved challenge JWT");

    // Host claims once -> succeeds and issues environmentCredential
    let build_claim_proof = |chal: &str| {
        headless_key
            .sign_jwt(
                LINK_PROOF_TYP,
                &LinkProofClaims {
                    iss: env_issuer(&headless_env_id),
                    aud: base_subpath.clone(),
                    sub: headless_env_id.clone(),
                    jti: Uuid::new_v4().to_string(),
                    iat: now_secs(),
                    exp: now_secs() + 300,
                    environment_id: headless_env_id.clone(),
                    environment_public_key: headless_key.public_key_pem().to_string(),
                    descriptor: json!({
                        "environmentId": headless_env_id,
                        "label": "Ubuntu Build Box"
                    }),
                    challenge: Some(chal.to_string()),
                    nonce: None,
                    scopes: vec!["managed_tunnels".to_string()],
                },
            )
            .unwrap()
    };

    let claimed_link: EnvironmentLinkResponse = http
        .post(format!(
            "{base_subpath}/api/v1/host-requests/{}/link",
            hr_view.request_id
        ))
        .json(&json!({ "proof": build_claim_proof(&claim_challenge) }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(claimed_link.ok);
    assert_eq!(claimed_link.environment_id, headless_env_id);

    // Second claim attempt MUST fail (one-time consumption -> 409 linked)
    let second_claim = http
        .post(format!(
            "{base_subpath}/api/v1/host-requests/{}/link",
            hr_view.request_id
        ))
        .json(&json!({ "proof": build_claim_proof(&claim_challenge) }))
        .send()
        .await
        .unwrap();
    assert_eq!(second_claim.status(), 409);

    // 11. Unlink Environment #1
    let del_res: OkResponse = http
        .delete(format!("{base_subpath}/api/v1/environments/{env_id}"))
        .bearer_auth(&login.access_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(del_res.ok);

    let remaining: ListEnvironmentsResponse = http
        .get(format!("{base_subpath}/api/v1/environments"))
        .bearer_auth(&login.access_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(remaining.environments.len(), 1);
    assert_eq!(remaining.environments[0].environment_id, headless_env_id);

    server.shutdown().await;
}

#[tokio::test]
async fn root_origin_signer_persistence_concurrent_multiplexing_generation_race_and_isolation() {
    let temp = TempDir::new().unwrap();

    // First boot at root origin (no sub-path)
    let server1 = spawn_test_server_on_subpath(&temp, "", 1).await;
    let first_mint_pub = server1.state.signer.public_key_pem().to_string();
    server1.shutdown().await;

    // Second boot reloads exact same CloudMintSigner keypair from private 0600 file
    let server = spawn_test_server_on_subpath(&temp, "", 1).await;
    assert_eq!(server.state.signer.public_key_pem(), first_mint_pub);
    let base = server.state.config.public_url.relay_issuer.clone();
    let http = reqwest::Client::new();

    // Register User A and User B
    let user_a: AuthTokenResponse = http
        .post(format!("{base}/api/v1/auth/register"))
        .json(&json!({ "email": "alice@example.com", "password": "alice-password-123" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let user_b: AuthTokenResponse = http
        .post(format!("{base}/api/v1/auth/register"))
        .json(&json!({ "email": "bob@example.com", "password": "bob-password-123" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();

    // User A links environment at root origin
    let env_id = Uuid::new_v4().to_string();
    let host_key = Ed25519KeyPair::generate().unwrap();
    let link_proof = host_key
        .sign_jwt(
            LINK_PROOF_TYP,
            &LinkProofClaims {
                iss: env_issuer(&env_id),
                aud: base.clone(),
                sub: env_id.clone(),
                jti: Uuid::new_v4().to_string(),
                iat: now_secs(),
                exp: now_secs() + 300,
                environment_id: env_id.clone(),
                environment_public_key: host_key.public_key_pem().to_string(),
                descriptor: json!({ "environmentId": env_id, "label": "Root Host" }),
                challenge: None,
                nonce: None,
                scopes: vec!["managed_tunnels".to_string()],
            },
        )
        .unwrap();

    let link_a: EnvironmentLinkResponse = http
        .post(format!("{base}/api/v1/environments/link"))
        .bearer_auth(&user_a.access_token)
        .json(&json!({
            "proof": link_proof,
            "holdWebhooksWhileOffline": false
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(link_a.endpoint.http_base_url, format!("{base}/t/{env_id}/"));

    // Cross-account isolation: User B cannot re-claim User A's active environment
    let hijack_proof = host_key
        .sign_jwt(
            LINK_PROOF_TYP,
            &LinkProofClaims {
                iss: env_issuer(&env_id),
                aud: base.clone(),
                sub: env_id.clone(),
                jti: Uuid::new_v4().to_string(),
                iat: now_secs(),
                exp: now_secs() + 300,
                environment_id: env_id.clone(),
                environment_public_key: host_key.public_key_pem().to_string(),
                descriptor: json!({ "environmentId": env_id }),
                challenge: None,
                nonce: None,
                scopes: vec![],
            },
        )
        .unwrap();
    let hijack_res = http
        .post(format!("{base}/api/v1/environments/link"))
        .bearer_auth(&user_b.access_token)
        .json(&json!({ "proof": hijack_proof }))
        .send()
        .await
        .unwrap();
    assert_eq!(hijack_res.status(), 409);

    // Same user with different key must fail with 400 environment_key_mismatch
    let rogue_key = Ed25519KeyPair::generate().unwrap();
    let rogue_proof = rogue_key
        .sign_jwt(
            LINK_PROOF_TYP,
            &LinkProofClaims {
                iss: env_issuer(&env_id),
                aud: base.clone(),
                sub: env_id.clone(),
                jti: Uuid::new_v4().to_string(),
                iat: now_secs(),
                exp: now_secs() + 300,
                environment_id: env_id.clone(),
                environment_public_key: rogue_key.public_key_pem().to_string(),
                descriptor: json!({ "environmentId": env_id }),
                challenge: None,
                nonce: None,
                scopes: vec![],
            },
        )
        .unwrap();
    let rogue_res = http
        .post(format!("{base}/api/v1/environments/link"))
        .bearer_auth(&user_a.access_token)
        .json(&json!({ "proof": rogue_proof }))
        .send()
        .await
        .unwrap();
    assert_eq!(rogue_res.status(), 400);

    // User B cannot call /connect on User A's environment
    let bob_dpop = DpopKeyPair::generate();
    let connect_url = format!("{base}/api/v1/environments/{env_id}/connect");
    let bob_proof = bob_dpop
        .sign_proof(
            "POST",
            &connect_url,
            now_secs(),
            "bob-jti-1",
            Some(&user_b.access_token),
        )
        .unwrap();
    let bob_connect = http
        .post(&connect_url)
        .bearer_auth(&user_b.access_token)
        .header("DPoP", bob_proof)
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(bob_connect.status(), 403);

    // Webhook while offline with holdWebhooksWhileOffline == false returns 502 (not queued)
    let wh_offline = http
        .post(format!("{base}/hooks/{env_id}/ci"))
        .body("{}")
        .send()
        .await
        .unwrap();
    assert_eq!(wh_offline.status(), 502);

    // Optimistic generation superseding race: connect tunnel #1, then immediately connect tunnel #2
    // BEFORE closing #1; closing #1 must NOT clobber #2!
    let host_ctx = SimulatedHostContext {
        env_id: env_id.clone(),
        host_key: host_key.clone(),
        relay_issuer: base.clone(),
        cloud_mint_pub_pem: link_a.cloud_mint_public_key.clone(),
        minted_credentials: Arc::new(Mutex::new(Vec::new())),
        received_webhooks: Arc::new(Mutex::new(Vec::new())),
    };
    let (stop_1, g1) = connect_simulated_host_tunnel(
        &link_a.tunnel_connect_url,
        &link_a.environment_credential,
        host_ctx.clone(),
    )
    .await;
    let (stop_2, g2) = connect_simulated_host_tunnel(
        &link_a.tunnel_connect_url,
        &link_a.environment_credential,
        host_ctx.clone(),
    )
    .await;
    assert_eq!(g1, 1);
    assert_eq!(g2, 2);
    let _ = stop_1.send(()).await;
    tokio::time::sleep(Duration::from_millis(100)).await;

    // 12 concurrent multiplexed requests + >256 KiB payload backpressure over generation 2
    let mut join_set = tokio::task::JoinSet::new();
    for i in 0..12 {
        let client = http.clone();
        let url = format!("{base}/t/{env_id}/api/v1/rpc-echo?req={i}");
        let expected_len = if i == 0 { 320_000 } else { 4_096 + i * 17 };
        let payload = vec![b'x'; expected_len];
        join_set.spawn(async move {
            let res = client.post(url).body(payload).send().await.unwrap();
            assert_eq!(res.status(), 200);
            let body_json: Value = res.json().await.unwrap();
            assert_eq!(body_json["receivedBytes"], json!(expected_len));
        });
    }
    while let Some(res) = join_set.join_next().await {
        res.unwrap();
    }

    let _ = stop_2.send(()).await;

    // `update_restart: true` handoff prevents 1s idle reaper from releasing tunnel within 1-min window
    let restart_proof = host_key
        .sign_jwt(
            TUNNEL_AUTH_TYP,
            &TunnelAuthClaims {
                iss: env_issuer(&env_id),
                aud: base.clone(),
                sub: env_id.clone(),
                jti: Uuid::new_v4().to_string(),
                iat: now_secs(),
                exp: now_secs() + 120,
                environment_id: env_id.clone(),
                nonce: None,
                update_restart: true,
            },
        )
        .unwrap();
    let mut ws_req = link_a.tunnel_connect_url.as_str().into_client_request().unwrap();
    ws_req.headers_mut().insert(
        "authorization",
        format!("Bearer {}", link_a.environment_credential)
            .parse()
            .unwrap(),
    );
    ws_req
        .headers_mut()
        .insert("x-kivio-tunnel-proof", restart_proof.parse().unwrap());
    let (mut restart_ws, _) = tokio_tungstenite::connect_async(ws_req).await.unwrap();
    let _ = restart_ws.next().await; // Hello
    restart_ws.close(None).await.unwrap();

    // Sleep past 1s idle_reap_grace_secs: update_restart_until_epoch (+60s) must protect it!
    tokio::time::sleep(Duration::from_millis(1300)).await;
    let envs_handoff: ListEnvironmentsResponse = http
        .get(format!("{base}/api/v1/environments"))
        .bearer_auth(&user_a.access_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(envs_handoff.environments[0].status, "offline");
    assert_eq!(
        envs_handoff.environments[0].offline_reason, None,
        "update_restart window must prevent premature tunnel_released"
    );

    server.shutdown().await;
}

#[tokio::test]
async fn status_and_web_console_routes_and_zero_pii_invariants() {
    let tmp = TempDir::new().unwrap();
    let server = spawn_test_server_on_subpath(&tmp, "/kivio-link", 300).await;
    let root_base = format!("http://{}", server.local_addr);
    let sub_base = format!("{root_base}/kivio-link");
    let http = reqwest::Client::new();

    // 1. Create a user + linked environment + active reverse tunnel so DB & TunnelHub hold live data
    let secret_email = "pii-secret-owner@example.com";
    let secret_name = "Secret Owner PII";
    let secret_env_id = "env-secret-uuid-999";
    let secret_label = "Secret Workstation PII";

    let reg: AuthTokenResponse = http
        .post(format!("{sub_base}/api/v1/auth/register"))
        .json(&RegisterRequest {
            email: secret_email.to_string(),
            password: "strong-password-123".to_string(),
            display_name: Some(secret_name.to_string()),
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();

    let chal: EnvironmentLinkChallengeResponse = http
        .post(format!("{sub_base}/api/v1/environments/link-challenge"))
        .bearer_auth(&reg.access_token)
        .json(&EnvironmentLinkChallengeRequest::default())
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();

    let host_key = Ed25519KeyPair::generate().unwrap();
    let now = now_secs();
    let link_proof = host_key
        .sign_jwt(
            LINK_PROOF_TYP,
            &LinkProofClaims {
                iss: env_issuer(secret_env_id),
                aud: sub_base.clone(),
                sub: secret_env_id.to_string(),
                jti: Uuid::new_v4().to_string(),
                iat: now,
                exp: now + 120,
                environment_id: secret_env_id.to_string(),
                environment_public_key: host_key.public_key_pem().to_string(),
                descriptor: json!({
                    "environmentId": secret_env_id,
                    "label": secret_label,
                    "serverVersion": "0.9.9",
                    "platform": { "os": "darwin", "arch": "arm64", "machine": "laptop" }
                }),
                challenge: Some(chal.challenge),
                nonce: None,
                scopes: vec![
                    "managed_tunnels".to_string(),
                    "agent_activity_notifications".to_string(),
                ],
            },
        )
        .unwrap();

    let linked: EnvironmentLinkResponse = http
        .post(format!("{sub_base}/api/v1/environments/link"))
        .bearer_auth(&reg.access_token)
        .json(&EnvironmentLinkRequest {
            proof: link_proof,
            label: Some(secret_label.to_string()),
            managed_tunnels_enabled: true,
            notifications_enabled: true,
            hold_webhooks_while_offline: true,
            device_id: None,
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();

    let host_ctx = SimulatedHostContext {
        env_id: secret_env_id.to_string(),
        host_key: host_key.clone(),
        relay_issuer: sub_base.clone(),
        cloud_mint_pub_pem: linked.cloud_mint_public_key.clone(),
        minted_credentials: Arc::new(Mutex::new(Vec::new())),
        received_webhooks: Arc::new(Mutex::new(Vec::new())),
    };
    let (stop_tunnel, _) = connect_simulated_host_tunnel(
        &linked.tunnel_connect_url,
        &linked.environment_credential,
        host_ctx,
    )
    .await;

    // 2. Verify `GET /api/v1/status` & `GET /kivio-link/api/v1/status` report activeTunnels=1 and zero PII
    for status_url in [
        format!("{root_base}/api/v1/status"),
        format!("{sub_base}/api/v1/status"),
    ] {
        let res = http.get(&status_url).send().await.unwrap();
        assert_eq!(res.status(), 200, "GET {status_url}");
        assert!(res.headers().contains_key("x-kivio-server-time-ms"));
        let raw_text = res.text().await.unwrap();
        for forbidden in [secret_email, secret_name, secret_env_id, secret_label] {
            assert!(
                !raw_text.contains(forbidden),
                "public status response must never leak '{forbidden}'"
            );
        }
        let parsed: RelayStatusResponse = serde_json::from_str(&raw_text).unwrap();
        assert!(parsed.ok);
        assert_eq!(parsed.service, "kivio-link");
        assert_eq!(parsed.relay_issuer, sub_base);
        assert_eq!(parsed.active_tunnels, 1);
        assert_eq!(
            parsed.cloud_mint_key_thumbprint,
            server.state.signer.keypair().thumbprint()
        );
        assert_eq!(
            parsed.cloud_mint_public_key,
            server.state.signer.public_key_pem()
        );
    }

    // 3. Verify `GET /` & `GET /kivio-link/` are NOT publicly exposed (404),
    //    `/device?user_code=...` renders minimal device confirmation card (zero server internals),
    //    and `/admin` + `/api/v1/admin/overview` work on direct loopback but return 404 when reverse-proxied!
    let dev_grant: DeviceAuthResponse = http
        .post(format!("{sub_base}/oauth/device"))
        .json(&DeviceAuthRequest::default())
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(dev_grant.verification_uri, format!("{sub_base}/device"));
    assert_eq!(
        dev_grant.verification_uri_complete,
        format!("{sub_base}/device?user_code={}", dev_grant.user_code)
    );

    for root_url in [
        format!("{root_base}/"),
        sub_base.clone(),
        format!("{sub_base}/"),
    ] {
        let res = http.get(&root_url).send().await.unwrap();
        assert_eq!(
            res.status(),
            404,
            "public root {root_url} must not expose console UI"
        );
    }

    for html_url in [
        dev_grant.verification_uri.clone(),
        dev_grant.verification_uri_complete.clone(),
        format!(
            "{sub_base}/oauth/device/verify?user_code={}",
            dev_grant.user_code
        ),
        format!("{root_base}/device?user_code={}", dev_grant.user_code),
    ] {
        let res = http.get(&html_url).send().await.unwrap();
        assert_eq!(res.status(), 200, "GET {html_url} should return 200 HTML");
        let ct = res
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        assert!(
            ct.contains("text/html"),
            "expected text/html for {html_url}, got {ct}"
        );
        assert_eq!(
            res.headers()
                .get("referrer-policy")
                .and_then(|v| v.to_str().ok()),
            Some("no-referrer")
        );
        let html = res.text().await.unwrap();
        assert!(html.contains("id=\"kivio-link-boot\""));
        assert!(html.contains("id=\"inp-device-code\""));
        assert!(!html.contains("__KIVIO_DEVICE_BOOT_JSON__"));
        assert!(!html.contains("activeTunnels"));
        assert!(!html.contains("cloudMintPublicKey"));
        for forbidden in [secret_email, secret_name, secret_env_id, secret_label] {
            assert!(
                !html.contains(forbidden),
                "device auth card at {html_url} must never leak '{forbidden}'"
            );
        }
    }

    // Proxied external requests to `/admin` and `/api/v1/admin/overview` MUST return 404
    for proxied_header in ["X-Forwarded-For", "X-Real-IP", "Forwarded"] {
        for admin_url in [
            format!("{root_base}/admin"),
            format!("{sub_base}/admin"),
            format!("{root_base}/api/v1/admin/overview"),
            format!("{sub_base}/api/v1/admin/overview"),
        ] {
            let res = http
                .get(&admin_url)
                .header(proxied_header, "203.0.113.42")
                .send()
                .await
                .unwrap();
            assert_eq!(
                res.status(),
                404,
                "proxied {admin_url} with {proxied_header} must return 404"
            );
        }
    }

    // Direct 127.0.0.1 loopback requests (no proxy headers, e.g. SSH tunnel) succeed with 200
    let admin_html_res = http.get(format!("{root_base}/admin")).send().await.unwrap();
    assert_eq!(admin_html_res.status(), 200);
    assert!(admin_html_res
        .text()
        .await
        .unwrap()
        .contains("Kivio Link 内部运维管理后台"));

    let admin_overview: serde_json::Value = http
        .get(format!("{root_base}/api/v1/admin/overview"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(admin_overview["totalUsers"], 1);
    assert_eq!(admin_overview["totalLinkedEnvironments"], 1);
    assert_eq!(admin_overview["status"]["activeTunnels"], 1);
    assert_eq!(admin_overview["environments"][0]["online"], true);

    // 4. Disconnect simulated tunnel and confirm `activeTunnels` drops back to 0
    let _ = stop_tunnel.send(()).await;
    tokio::time::sleep(Duration::from_millis(120)).await;
    let after: RelayStatusResponse = http
        .get(format!("{sub_base}/api/v1/status"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(after.active_tunnels, 0);

    server.shutdown().await;
}
