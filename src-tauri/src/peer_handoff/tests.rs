use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command as StdCommand;
use std::sync::Arc;
use std::time::Duration;

use axum::{
    body::Body,
    extract::State,
    http::{header, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    routing::get,
    Json, Router,
};
use base64::{engine::general_purpose::STANDARD, Engine as _};
use chrono::{TimeDelta, Utc};
use serde_json::{json, Value};
use tokio::net::TcpListener;
use tokio::task::JoinHandle;
use uuid::Uuid;

use super::*;

struct TestPeerNode {
    _temp: tempfile::TempDir,
    pub service: Arc<PeerHandoffService>,
    pub thread_backend: InMemoryThreadBackend,
    pub handoff_backend: HeadlessHandoffBackend,
    pub base_url: String,
    pub subpath_url: String,
    server_task: JoinHandle<()>,
}

impl Drop for TestPeerNode {
    fn drop(&mut self) {
        self.server_task.abort();
    }
}

async fn spawn_peer_node(label: &str, timing: RelayTimingConfig) -> TestPeerNode {
    let temp = tempfile::tempdir().expect("tempdir");
    let kivio_link_dir = temp.path().join("kivio_link");
    let projects_dir = temp.path().join("projects");
    let thread_backend = InMemoryThreadBackend::default();
    let handoff_backend = HeadlessHandoffBackend::new(projects_dir);

    let service = PeerHandoffService::new_custom(
        kivio_link_dir,
        label.to_owned(),
        timing,
        Arc::new(thread_backend.clone()),
        Arc::new(handoff_backend.clone()),
    )
    .expect("create PeerHandoffService");

    let env_id = service.store().environment_id();
    let descriptor_handler = |State(svc): State<Arc<PeerHandoffService>>| async move {
        Json(PeerDescriptor {
            environment_id: svc.store().environment_id(),
            label: svc.store().label(),
            server_version: Some("0.9.0-test".into()),
            protocol_version: Some(1),
            always_on: Some(true),
            capabilities: PeerCapabilities::default(),
        })
    };

    let core_routes = Router::new()
        .route(DESCRIPTOR_PATH, get(descriptor_handler))
        .with_state(Arc::clone(&service))
        .merge(peer_v1_root_router(Arc::clone(&service)));

    let subpath_prefix = format!("/kivio-link/t/{env_id}");
    let app = Router::new()
        .merge(core_routes.clone())
        .nest(&subpath_prefix, core_routes);

    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind tcp");
    let addr = listener.local_addr().expect("local_addr");
    let server_task = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let base_url = format!("http://127.0.0.1:{}", addr.port());
    let subpath_url = format!("{base_url}{subpath_prefix}");

    TestPeerNode {
        _temp: temp,
        service,
        thread_backend,
        handoff_backend,
        base_url,
        subpath_url,
        server_task,
    }
}

fn git_cmd(cwd: &Path, args: &[&str]) -> String {
    let out = StdCommand::new("git")
        .current_dir(cwd)
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_AUTHOR_NAME", "Test User")
        .env("GIT_AUTHOR_EMAIL", "test@kivio.local")
        .env("GIT_COMMITTER_NAME", "Test User")
        .env("GIT_COMMITTER_EMAIL", "test@kivio.local")
        .output()
        .expect("spawn git");
    assert!(
        out.status.success(),
        "git {:?} in {} failed: {}",
        args,
        cwd.display(),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

#[tokio::test]
async fn persistent_multi_route_peer_links_survive_restarts_renew_expiry_and_enforce_url_safety() {
    // 1. Transport URL normalization & plain-HTTP rejection outside loopback / Tailnet.
    assert!(normalize_peer_base_url("http://example.com:8080").is_err());
    assert!(normalize_peer_base_url("http://192.168.1.25:8080").is_err());
    assert_eq!(
        normalize_peer_base_url("https://api.eastforceglobal.com/kivio-link/t/env-123/").unwrap(),
        "https://api.eastforceglobal.com/kivio-link/t/env-123"
    );
    assert_eq!(
        normalize_peer_base_url("http://100.88.12.34:4411/").unwrap(),
        "http://100.88.12.34:4411"
    );
    assert_eq!(
        normalize_peer_base_url("http://127.0.0.1:9999/").unwrap(),
        "http://127.0.0.1:9999"
    );

    // 2. Redirect refusal (`redirect: Policy::none()`): never follow redirects or leak tokens.
    let redirect_app = Router::new().route(
        DESCRIPTOR_PATH,
        get(|| async {
            let mut resp = StatusCode::FOUND.into_response();
            resp.headers_mut().insert(
                header::LOCATION,
                HeaderValue::from_static("http://127.0.0.1:1/api/v1/descriptor"),
            );
            resp
        }),
    );
    let redirect_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let redirect_port = redirect_listener.local_addr().unwrap().port();
    let redirect_task = tokio::spawn(async move {
        let _ = axum::serve(redirect_listener, redirect_app).await;
    });
    let redirect_err =
        probe_peer_descriptor(&format!("http://127.0.0.1:{redirect_port}"), Duration::from_secs(2))
            .await
            .unwrap_err();
    assert_eq!(redirect_err.reason, PeerLinkErrorReason::Unreachable);
    assert!(redirect_err.message.contains("redirect"));
    redirect_task.abort();

    // 3. Two live peer nodes + one rogue node to test `/api/v1/descriptor` identity pre-check.
    let node_a = spawn_peer_node("MacBook-A", RelayTimingConfig::default()).await;
    let node_b = spawn_peer_node("Workstation-B", RelayTimingConfig::default()).await;
    let rogue_node = spawn_peer_node("Rogue-Host", RelayTimingConfig::default()).await;

    let invite = node_b
        .service
        .store()
        .create_invite(
            PeerAccessLevel::FullAccess,
            None,
            "Workstation-B".into(),
            None,
            vec![node_b.subpath_url.clone()],
        )
        .unwrap();

    // Attempting to redeem against `rogue_node` while expecting `node_b.environment_id` MUST fail
    // at descriptor verification BEFORE consuming or transmitting `invite.code`!
    let mismatch = node_a
        .service
        .store()
        .link_peer(
            PeerLinkCreateInput {
                url: rogue_node.base_url.clone(),
                alternate_urls: Vec::new(),
                pairing_code: invite.code.clone(),
                access: PeerAccessLevel::FullAccess,
                expected_environment_id: Some(node_b.service.store().environment_id()),
                expected_label: Some("Workstation-B".into()),
            },
            false,
        )
        .await
        .unwrap_err();
    assert_eq!(mismatch.reason, PeerLinkErrorReason::Unreachable);
    assert_eq!(mismatch.answered_as.as_deref(), Some("Rogue-Host"));

    // 4. Multi-URL racing: dead primary URL + live sub-path `/kivio-link/t/<envId>` alternate URL!
    // Because `invite.code` was never leaked to `rogue_node`, it still redeems cleanly on `node_b`.
    let dead_url = "http://127.0.0.1:9".to_owned();
    let (linked_record, already_linked) = node_a
        .service
        .store()
        .link_peer(
            PeerLinkCreateInput {
                url: dead_url.clone(),
                alternate_urls: vec![node_b.subpath_url.clone(), node_b.base_url.clone()],
                pairing_code: invite.code.clone(),
                access: PeerAccessLevel::FullAccess,
                expected_environment_id: Some(node_b.service.store().environment_id()),
                expected_label: Some("Workstation-B".into()),
            },
            false,
        )
        .await
        .expect("multi-URL link_peer should succeed via subpath URL");
    assert!(!already_linked);
    assert_eq!(
        linked_record.environment_id,
        node_b.service.store().environment_id()
    );
    assert_eq!(linked_record.urls.len(), 3);

    // 5. Verify Unix `0700` directory and `0600` file permissions (ZERO OS Keychain).
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let dir_mode = fs::metadata(node_a.service.store().kivio_link_dir())
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        let peers_mode = fs::metadata(node_a.service.store().peers_file_path())
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        let env_mode =
            fs::metadata(node_a.service.store().kivio_link_dir().join("environment_id"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
        assert_eq!(dir_mode, 0o700, "kivio_link directory must be 0700");
        assert_eq!(peers_mode, 0o600, "peers.json must be 0600");
        assert_eq!(env_mode, 0o600, "environment_id must be 0600");
    }

    // 6. Persistence across full restart: reload `PeerLinkStore` from disk on BOTH A and B.
    let reloaded_a = PeerLinkStore::load_or_init(
        node_a.service.store().kivio_link_dir(),
        "MacBook-A".into(),
    )
    .expect("reload store A");
    assert_eq!(
        reloaded_a.environment_id(),
        node_a.service.store().environment_id()
    );
    let resolved = reloaded_a
        .resolve(node_b.service.store().environment_id())
        .await
        .expect("resolve across dead URL to live subpath URL after restart");
    assert!(
        resolved.url == node_b.subpath_url || resolved.url == node_b.base_url,
        "unexpected winning URL: {}",
        resolved.url
    );

    // 7. 30-day sliding expiry auto-renewal by 1-day step via `X-Kivio-Link-Expires-At`.
    // Backdate incoming session on B and outgoing record on A by 3 days (27 days remaining),
    // then send an authenticated ping and prove both advance back to ~30 days!
    let incoming_id = node_b.service.store().incoming_views()[0]["id"]
        .as_str()
        .unwrap()
        .parse::<Uuid>()
        .unwrap();
    let shortened_ms = (Utc::now() + TimeDelta::days(27)).timestamp_millis();
    node_b
        .service
        .store()
        .set_incoming_expiry_for_test(incoming_id, shortened_ms);
    reloaded_a.record_outgoing_expiry_header(
        node_b.service.store().environment_id(),
        Some(&format_rfc3339_ms(shortened_ms)),
    );

    let client = peer_http_client(&resolved.url);
    let ping_resp = client
        .post(format!("{}/peer/v1", resolved.url))
        .bearer_auth(&resolved.token)
        .json(&json!({ "action": "ping" }))
        .send()
        .await
        .unwrap();
    assert_eq!(ping_resp.status(), StatusCode::OK);
    let renewed_header = ping_resp
        .headers()
        .get(LINK_EXPIRES_AT_HEADER)
        .and_then(|v| v.to_str().ok())
        .expect("X-Kivio-Link-Expires-At header present");
    let renewed_ms = parse_rfc3339_ms(renewed_header).unwrap();
    assert!(
        renewed_ms - shortened_ms >= 2 * 24 * 3600 * 1000,
        "sliding expiry should renew by >= 2 days back toward 30 days"
    );
    reloaded_a.record_outgoing_expiry_header(
        node_b.service.store().environment_id(),
        Some(renewed_header),
    );
    let after_renew = reloaded_a
        .get_outgoing(node_b.service.store().environment_id())
        .unwrap();
    assert_eq!(parse_rfc3339_ms(&after_renew.expires_at), Some(renewed_ms));

    // 8. Instant local + remote revocation on unlink.
    let (removed, ended_there) = reloaded_a
        .unlink_outgoing(node_b.service.store().environment_id())
        .await
        .expect("unlink_outgoing");
    assert!(removed);
    assert!(ended_there);
    assert!(reloaded_a
        .get_outgoing(node_b.service.store().environment_id())
        .is_none());

    // Old bearer token is immediately rejected by B with 401!
    let post_unlink = client
        .post(format!("{}/peer/v1", resolved.url))
        .bearer_auth(&resolved.token)
        .json(&json!({ "action": "ping" }))
        .send()
        .await
        .unwrap();
    assert_eq!(post_unlink.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn downward_mode_limit_link_origin_fencing_and_peer_client_pairing() {
    let node_a = spawn_peer_node("Laptop-A", RelayTimingConfig::default()).await;
    let node_b = spawn_peer_node("Studio-B", RelayTimingConfig::default()).await;
    let node_c = spawn_peer_node("Server-C", RelayTimingConfig::default()).await;

    // Pair A -> B with FullAccess, and A -> C with WorkspaceWrite.
    let inv_b = node_b
        .service
        .store()
        .create_invite(
            PeerAccessLevel::FullAccess,
            None,
            "Studio-B".into(),
            None,
            vec![node_b.base_url.clone()],
        )
        .unwrap();
    node_a
        .service
        .store()
        .link_peer(
            PeerLinkCreateInput {
                url: node_b.base_url.clone(),
                alternate_urls: Vec::new(),
                pairing_code: inv_b.code,
                access: PeerAccessLevel::FullAccess,
                expected_environment_id: None,
                expected_label: None,
            },
            false,
        )
        .await
        .unwrap();

    let inv_c = node_c
        .service
        .store()
        .create_invite(
            PeerAccessLevel::WorkspaceWrite,
            None,
            "Server-C".into(),
            None,
            vec![node_c.base_url.clone()],
        )
        .unwrap();
    node_a
        .service
        .store()
        .link_peer(
            PeerLinkCreateInput {
                url: node_c.base_url.clone(),
                alternate_urls: Vec::new(),
                pairing_code: inv_c.code,
                access: PeerAccessLevel::WorkspaceWrite,
                expected_environment_id: None,
                expected_label: None,
            },
            false,
        )
        .await
        .unwrap();

    // 1. Downward `X-Kivio-Mode-Limit` ceiling on FullAccess link (A -> B) and WorkspaceWrite link (A -> C).
    let res_b = node_a
        .service
        .store()
        .resolve(node_b.service.store().environment_id())
        .await
        .unwrap();
    let client = peer_http_client(&res_b.url);
    let narrowed_ping: Value = client
        .post(format!("{}/peer/v1", res_b.url))
        .bearer_auth(&res_b.token)
        .header(MODE_LIMIT_HEADER, "read_only")
        .json(&json!({ "action": "ping" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(narrowed_ping["effectiveAccess"], "read_only");

    // Unknown `X-Kivio-Mode-Limit` header value MUST fail closed!
    let bad_mode = client
        .post(format!("{}/peer/v1", res_b.url))
        .bearer_auth(&res_b.token)
        .header(MODE_LIMIT_HEADER, "root_superuser")
        .json(&json!({ "action": "ping" }))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_mode.status(), StatusCode::UNAUTHORIZED);

    // Sending `full_access` on WorkspaceWrite link (A -> C) NEVER widens beyond `workspace_write`!
    let res_c = node_a
        .service
        .store()
        .resolve(node_c.service.store().environment_id())
        .await
        .unwrap();
    let ceiling_ping: Value = client
        .post(format!("{}/peer/v1", res_c.url))
        .bearer_auth(&res_c.token)
        .header(MODE_LIMIT_HEADER, "full_access")
        .json(&json!({ "action": "ping" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(ceiling_ping["effectiveAccess"], "workspace_write");

    // 2. `linkOrigin` fencing & namespaced idempotency keys.
    let origin_1 = ConversationLinkOrigin {
        link_id: Uuid::new_v4().to_string(),
        environment_id: Some(Uuid::new_v4().to_string()),
        label: "Peer-1".into(),
        access: PeerAccessLevel::WorkspaceWrite,
        fenced: true,
    };
    let origin_2 = ConversationLinkOrigin {
        link_id: Uuid::new_v4().to_string(),
        environment_id: Some(Uuid::new_v4().to_string()),
        label: "Peer-2".into(),
        access: PeerAccessLevel::WorkspaceWrite,
        fenced: true,
    };
    assert!(assert_not_fenced(Some(&origin_1), "modify host projects").is_err());
    assert!(assert_same_link_origin(Some(&origin_1), None).is_err());
    assert!(assert_same_link_origin(Some(&origin_1), Some(&origin_2)).is_err());
    assert!(assert_same_link_origin(Some(&origin_1), Some(&origin_1)).is_ok());

    let mut unfenced = origin_1.clone();
    unfenced.fenced = false;
    assert!(assert_not_fenced(Some(&unfenced), "modify host projects").is_ok());
    assert!(assert_same_link_origin(Some(&unfenced), None).is_ok());

    assert_ne!(
        scoped_idempotency_key("link:a", "req-1"),
        scoped_idempotency_key("link:b", "req-1")
    );
    assert_eq!(
        scoped_idempotency_key("link:a", "req-1"),
        scoped_idempotency_key("link:a", "req-1")
    );

    // 3. `PeerClientPairing`: succeeds over FullAccess link (A -> B), refused over WorkspaceWrite link (A -> C).
    let paired_b = node_a
        .service
        .request_client_pairing(PeerClientPairingInput {
            environment_id: node_b.service.store().environment_id(),
            scopes: None,
            client_label: Some("MacBook Watcher".into()),
            for_link_access: None,
        })
        .await
        .expect("request_client_pairing on FullAccess link");
    match paired_b {
        PeerClientPairingResult::Credential {
            environment_id,
            credential,
            ..
        } => {
            assert_eq!(environment_id, node_b.service.store().environment_id());
            assert!(credential.starts_with("kvpair1."));
        }
        other => panic!("Expected Credential, got {other:?}"),
    }

    // Minting a peer-link pairing code over FullAccess (`for_link_access: Some(WorkspaceWrite)`) also works!
    let link_code_b = node_a
        .service
        .request_client_pairing(PeerClientPairingInput {
            environment_id: node_b.service.store().environment_id(),
            scopes: None,
            client_label: Some("Third Machine".into()),
            for_link_access: Some(PeerAccessLevel::WorkspaceWrite),
        })
        .await
        .unwrap();
    assert!(matches!(
        link_code_b,
        PeerClientPairingResult::Credential { .. }
    ));

    // Over WorkspaceWrite link (A -> C), `PeerClientPairing` returns `Unsupported { reason: "link_access" }`.
    let denied_c = node_a
        .service
        .request_client_pairing(PeerClientPairingInput {
            environment_id: node_c.service.store().environment_id(),
            scopes: None,
            client_label: Some("Blocked".into()),
            for_link_access: None,
        })
        .await
        .unwrap();
    match denied_c {
        PeerClientPairingResult::Unsupported { reason, .. } => {
            assert_eq!(reason, "link_access");
        }
        other => panic!("Expected Unsupported(link_access), got {other:?}"),
    }
}

#[tokio::test]
async fn peer_thread_relay_streams_live_sse_heartbeats_silent_timeout_revocation_and_event_watcher()
{
    let fast_timing = RelayTimingConfig {
        heartbeat_interval: Duration::from_millis(60),
        access_recheck_interval: Duration::from_millis(90),
        silent_stream_timeout: Duration::from_millis(240),
    };
    let node_a = spawn_peer_node("Watcher-A", fast_timing.clone()).await;
    let node_b = spawn_peer_node("Runner-B", fast_timing.clone()).await;

    let inv = node_b
        .service
        .store()
        .create_invite(
            PeerAccessLevel::ReadOnly,
            None,
            "Runner-B".into(),
            None,
            vec![node_b.base_url.clone()],
        )
        .unwrap();
    node_a
        .service
        .store()
        .link_peer(
            PeerLinkCreateInput {
                url: node_b.base_url.clone(),
                alternate_urls: Vec::new(),
                pairing_code: inv.code,
                access: PeerAccessLevel::ReadOnly,
                expected_environment_id: None,
                expected_label: None,
            },
            false,
        )
        .await
        .unwrap();
    let env_b = node_b.service.store().environment_id();

    // Seed 55 messages + a rich tool_call item on Runner-B so initial snapshot is bounded to 40
    // and older history can be paged via `/peer/v1/thread-history`.
    let all_messages: Vec<PeerThreadMessageSummary> = (0..55)
        .map(|i| PeerThreadMessageSummary {
            id: format!("msg_{i:03}"),
            role: if i % 2 == 0 {
                "user".into()
            } else {
                "assistant".into()
            },
            content: format!("Turn message #{i}"),
            reasoning: None,
            model: Some("claude-sonnet".into()),
            provider_id: None,
            stream_outcome: None,
            tool_call_ids: if i == 54 {
                vec!["tc_build_1".into()]
            } else {
                Vec::new()
            },
            timestamp: 1_700_000_000_000 + i,
        })
        .collect();

    node_b.thread_backend.upsert_thread(PeerThreadSnapshot {
        thread_id: "conv_remote_42".into(),
        title: "Remote Build Task".into(),
        status: "running".into(),
        revision: 12,
        updated_at: 1_700_000_000_999,
        messages: all_messages,
        has_more_history: false,
        history_cursor: None,
        active_run: Some(json!([{ "runId": "run_1" }])),
        output: None,
        response: None,
        error: None,
    });
    node_b.thread_backend.upsert_item(PeerThreadItemDetail {
        thread_id: "conv_remote_42".into(),
        item_id: "tc_build_1".into(),
        kind: "tool_call".into(),
        item: json!({ "id": "tc_build_1", "name": "cargo_test", "output": "all 42 tests passed" }),
    });

    // 1. Live SSE subscription + initial bounded snapshot + heartbeat survival + live deltas.
    let (_label, mut events_rx) = node_a
        .service
        .relay_client()
        .subscribe_stream(env_b, "conv_remote_42")
        .await
        .expect("open SSE relay stream");
    let first_item = tokio::time::timeout(Duration::from_secs(2), events_rx.recv())
        .await
        .expect("initial snapshot timely")
        .expect("stream open")
        .expect("valid initial item");
    let initial_snapshot = match first_item {
        PeerThreadStreamItem::Snapshot { snapshot } => snapshot,
        other => panic!("Expected initial Snapshot, got {other:?}"),
    };
    assert_eq!(initial_snapshot.messages.len(), 40);
    assert!(initial_snapshot.has_more_history);
    assert_eq!(initial_snapshot.messages.first().unwrap().id, "msg_015");

    // Page older history (`msg_000..msg_015`) and fetch item detail (`tc_build_1`).
    let history = node_a
        .service
        .relay_client()
        .fetch_history_page(
            env_b,
            "conv_remote_42",
            initial_snapshot.history_cursor.as_deref(),
            Some(25),
        )
        .await
        .expect("fetch_history_page");
    assert_eq!(history.messages.len(), 15);
    assert_eq!(history.messages.first().unwrap().id, "msg_000");
    assert!(!history.has_more);

    let detail = node_a
        .service
        .relay_client()
        .fetch_item_detail(env_b, "conv_remote_42", "tc_build_1")
        .await
        .expect("fetch_item_detail");
    assert_eq!(detail.kind, "tool_call");
    assert_eq!(detail.item["name"], "cargo_test");

    // Sleep longer than `silent_stream_timeout` (300ms > 240ms) with zero thread events:
    // the 60ms SSE heartbeats from Runner-B MUST keep the relay stream alive!
    tokio::time::sleep(Duration::from_millis(300)).await;

    node_b.service.event_hub().publish_delta(
        "conv_remote_42",
        Some("run_1".into()),
        Some("msg_055".into()),
        "text",
        "Live streamed token delta!",
    );

    let live_ev = tokio::time::timeout(Duration::from_secs(2), events_rx.recv())
        .await
        .expect("timely live SSE delta")
        .expect("stream open")
        .expect("valid item");
    match live_ev {
        PeerThreadStreamItem::Delta { delta, channel, .. } => {
            assert_eq!(channel, "text");
            assert_eq!(delta, "Live streamed token delta!");
        }
        other => panic!("Expected Delta, got {other:?}"),
    }

    // 2. Event-driven delegated task completion watcher (zero 2s polling delay!).
    let (done_tx, done_rx) = tokio::sync::oneshot::channel::<String>();
    let done_slot = Arc::new(parking_lot::Mutex::new(Some(done_tx)));
    let done_slot_cb = Arc::clone(&done_slot);
    spawn_event_driven_task_watcher(
        node_a.service.relay_client().clone(),
        env_b,
        "conv_remote_42".into(),
        || async { Ok(None) },
        move |term_status| {
            let tx_opt = done_slot_cb.lock().take();
            async move {
                if let Some(tx) = tx_opt {
                    let _ = tx.send(term_status);
                }
            }
        },
    );
    let watcher_started = tokio::time::Instant::now();
    tokio::time::sleep(Duration::from_millis(40)).await;
    node_b.service.event_hub().publish_status(
        "conv_remote_42",
        Vec::new(),
        "completed",
        Some("Finished cleanly".into()),
        None,
        None,
    );
    let term = tokio::time::timeout(Duration::from_millis(600), done_rx)
        .await
        .expect("event-driven watcher must wake in <600ms without 2s polling")
        .unwrap();
    assert_eq!(term, "completed");
    assert!(watcher_started.elapsed() < Duration::from_millis(600));

    // 3. Instant stream closure on link revocation.
    let inc_id = node_b.service.store().incoming_views()[0]["id"]
        .as_str()
        .unwrap()
        .parse::<Uuid>()
        .unwrap();
    assert!(node_b.service.store().revoke_incoming(inc_id));
    // Drain any buffered status event and verify stream closes promptly!
    let closed = tokio::time::timeout(Duration::from_secs(1), async {
        while let Some(item) = events_rx.recv().await {
            if item.is_err() {
                break;
            }
        }
    })
    .await;
    assert!(
        closed.is_ok(),
        "SSE stream must terminate immediately on link revocation"
    );

    // 4. Silent-stream timeout test: server sends initial snapshot and then stalls completely (no heartbeats).
    let silent_env_id = Uuid::new_v4();
    let silent_app = Router::new()
        .route(
            DESCRIPTOR_PATH,
            get(move || async move {
                Json(PeerDescriptor {
                    environment_id: silent_env_id,
                    label: "Stalled-Peer".into(),
                    server_version: Some("0.9.0".into()),
                    protocol_version: Some(1),
                    always_on: Some(true),
                    capabilities: PeerCapabilities::default(),
                })
            }),
        )
        .route(
            "/peer/v1",
            axum::routing::post(move || async move {
                Json(json!({
                    "id": Uuid::new_v4(),
                    "environmentId": silent_env_id,
                    "label": "Stalled-Peer",
                    "token": "stalled_token_123456789012345678901234567890123",
                    "access": "read_only",
                    "expiresAt": (Utc::now() + TimeDelta::days(30)).to_rfc3339(),
                }))
            }),
        )
        .route(
            "/peer/v1/thread-stream",
            get(|| async {
                let (tx, rx) =
                    tokio::sync::mpsc::channel::<Result<axum::body::Bytes, std::convert::Infallible>>(
                        4,
                    );
                tokio::spawn(async move {
                    let snap = PeerThreadStreamItem::Snapshot {
                        snapshot: PeerThreadSnapshot {
                            thread_id: "conv_stalled".into(),
                            title: "Stalled".into(),
                            status: "running".into(),
                            revision: 1,
                            updated_at: 1,
                            messages: Vec::new(),
                            has_more_history: false,
                            history_cursor: None,
                            active_run: None,
                            output: None,
                            response: None,
                            error: None,
                        },
                    };
                    let frame = format!(
                        "event: thread\ndata: {}\n\n",
                        serde_json::to_string(&snap).unwrap()
                    );
                    let _ = tx.send(Ok(axum::body::Bytes::from(frame))).await;
                    // Hold `tx` open without sending heartbeats so stream stays silent!
                    tokio::time::sleep(Duration::from_secs(10)).await;
                    drop(tx);
                });
                let body = Body::from_stream(futures::stream::unfold(rx, |mut rx| async move {
                    rx.recv().await.map(|item| (item, rx))
                }));
                Response::builder()
                    .status(StatusCode::OK)
                    .header(header::CONTENT_TYPE, "text/event-stream")
                    .body(body)
                    .unwrap()
            }),
        );
    let silent_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let silent_url = format!(
        "http://127.0.0.1:{}",
        silent_listener.local_addr().unwrap().port()
    );
    let silent_task = tokio::spawn(async move {
        let _ = axum::serve(silent_listener, silent_app).await;
    });

    node_a
        .service
        .store()
        .link_peer(
            PeerLinkCreateInput {
                url: silent_url,
                alternate_urls: Vec::new(),
                pairing_code: "dummy-code".into(),
                access: PeerAccessLevel::ReadOnly,
                expected_environment_id: None,
                expected_label: None,
            },
            false,
        )
        .await
        .unwrap();

    let (_stalled_label, mut stalled_rx) = node_a
        .service
        .relay_client()
        .subscribe_stream(silent_env_id, "conv_stalled")
        .await
        .expect("connect to stalled SSE stream");
    let first_stalled = tokio::time::timeout(Duration::from_secs(2), stalled_rx.recv())
        .await
        .expect("initial snapshot arrives")
        .expect("item present")
        .expect("snapshot ok");
    assert!(matches!(first_stalled, PeerThreadStreamItem::Snapshot { .. }));
    let timeout_err = tokio::time::timeout(Duration::from_secs(2), stalled_rx.recv())
        .await
        .expect("silent timeout must fire")
        .expect("timeout error sent")
        .unwrap_err();
    assert_eq!(timeout_err.reason, PeerThreadReadErrorReason::Unreachable);
    assert!(
        timeout_err.message.contains("went silent"),
        "unexpected timeout message: {}",
        timeout_err.message
    );
    silent_task.abort();
}

#[tokio::test]
async fn handoff_git_and_thread_handoff_preserve_unpushed_commits_staged_index_dirty_worktree_untracked_subagents_and_rollback_cleanly()
{
    let git_dir = tempfile::tempdir().unwrap();
    let bare_remote = git_dir.path().join("origin.git");
    fs::create_dir_all(&bare_remote).unwrap();
    git_cmd(&bare_remote, &["init", "--bare", "--initial-branch=main"]);

    // Seed initial repository on Machine A and push `main` to `origin.git`.
    let repo_a = git_dir.path().join("machine_a_repo");
    git_cmd(
        git_dir.path(),
        &[
            "clone",
            bare_remote.to_str().unwrap(),
            repo_a.to_str().unwrap(),
        ],
    );
    git_cmd(&repo_a, &["checkout", "-b", "main"]);
    fs::write(repo_a.join(".gitignore"), "*.log\n").unwrap();
    fs::write(repo_a.join("tracked.txt"), "base line\n").unwrap();
    fs::write(repo_a.join("force_tracked.log"), "initial forced log\n").unwrap();
    git_cmd(&repo_a, &["add", ".gitignore", "tracked.txt"]);
    git_cmd(&repo_a, &["add", "-f", "force_tracked.log"]);
    git_cmd(&repo_a, &["commit", "-m", "initial commit"]);
    git_cmd(&repo_a, &["push", "-u", "origin", "main"]);

    // Clone Machine B's repository from the same canonical remote (`origin.git`).
    let repo_b = git_dir.path().join("machine_b_repo");
    git_cmd(
        git_dir.path(),
        &[
            "clone",
            bare_remote.to_str().unwrap(),
            repo_b.to_str().unwrap(),
        ],
    );
    // Give `repo_a` a `git@github.com:org/widget.git` URL on `upstream` and `repo_b`
    // `https://github.com/org/widget.git` on `upstream` to prove SSH <-> HTTPS canonical matching!
    git_cmd(
        &repo_a,
        &[
            "remote",
            "add",
            "upstream",
            "git@github.com:kivio-org/widget-core.git",
        ],
    );
    git_cmd(
        &repo_b,
        &[
            "remote",
            "add",
            "upstream",
            "https://github.com/kivio-org/widget-core",
        ],
    );

    // Create a feature branch on Machine A with:
    // 1) An unpushed commit,
    // 2) A distinct staged index edit (`tracked.txt` = "staged index version\n"),
    // 3) A distinct unstaged working-tree edit (`tracked.txt` = "dirty working tree version\n"),
    // 4) An untracked non-ignored file (`src_new.rs`),
    // 5) An untracked ignored file (`ignored_debug.log` — MUST NOT be carried) + modified force-added ignored file (`force_tracked.log` — MUST be carried!),
    // 6) A subagent worktree (`sub_wt` on branch `subagent/audit`) with its own uncommitted edit!
    git_cmd(&repo_a, &["checkout", "-b", "feat/handoff-live"]);
    fs::write(repo_a.join("unpushed_commit.txt"), "committed on laptop\n").unwrap();
    git_cmd(&repo_a, &["add", "unpushed_commit.txt"]);
    git_cmd(&repo_a, &["commit", "-m", "feat: unpushed commit on laptop"]);
    let expected_tip = git_cmd(&repo_a, &["rev-parse", "HEAD"]);

    // Staged index edit:
    fs::write(repo_a.join("tracked.txt"), "staged index version\n").unwrap();
    git_cmd(&repo_a, &["add", "tracked.txt"]);
    // Distinct unstaged working-tree edit on the exact same file:
    fs::write(repo_a.join("tracked.txt"), "dirty working tree version\n").unwrap();

    // Untracked non-ignored file:
    fs::create_dir_all(repo_a.join("src")).unwrap();
    fs::write(
        repo_a.join("src/new_untracked.rs"),
        "pub fn migrated() -> usize { 42 }\n",
    )
    .unwrap();

    // Ignored untracked file vs force-tracked ignored file:
    fs::write(repo_a.join("ignored_debug.log"), "should stay behind\n").unwrap();
    fs::write(
        repo_a.join("force_tracked.log"),
        "updated force-tracked log\n",
    )
    .unwrap();

    // Subagent worktree with uncommitted edits:
    let sub_wt = git_dir.path().join("machine_a_sub_wt");
    git_cmd(
        &repo_a,
        &[
            "worktree",
            "add",
            "-b",
            "subagent/audit",
            sub_wt.to_str().unwrap(),
            "HEAD",
        ],
    );
    fs::write(
        sub_wt.join("subagent_notes.md"),
        "# Subagent Audit\nFound 0 blockers.\n",
    )
    .unwrap();

    // Boot Machine A and Machine B over TCP and link A -> B with `WorkspaceWrite` (so destination is fenced!).
    let node_a = spawn_peer_node("Laptop-A", RelayTimingConfig::default()).await;
    let node_b = spawn_peer_node("Desktop-B", RelayTimingConfig::default()).await;

    node_a
        .handoff_backend
        .register_project("proj_a", "widget-core", &repo_a);
    node_b
        .handoff_backend
        .register_project("proj_b", "widget-core", &repo_b);

    node_a.handoff_backend.upsert_thread(SourceThreadSnapshot {
        id: "conv_migrate_1".into(),
        title: "Implement live workspace migration".into(),
        archived: false,
        is_busy: false,
        has_running_subagents: false,
        link_origin: None,
        moved_to: None,
        project_id: Some("proj_a".into()),
        project_name: Some("widget-core".into()),
        cwd: Some(repo_a.clone()),
        tracked_folders: Vec::new(),
        carried_subagent_branches: Vec::new(),
        subagents: vec![SourceSubagentSummary {
            title: "Security Auditor".into(),
            status: "completed".into(),
            prompt: "Audit git bundle restore".into(),
            report: "Verified path traversal guards and atomic undo.".into(),
            worktree_path: Some(sub_wt.clone()),
            branch: Some("subagent/audit".into()),
        }],
        messages: vec![
            ImportedMessagePayload {
                id: "msg_u1".into(),
                role: "user".into(),
                content: "Start implementing the migration module".into(),
                reasoning: None,
                timestamp: 1_700_000_001,
                attachments: vec![ImportedAttachmentPayload {
                    id: "att_1".into(),
                    attachment_type: "file".into(),
                    name: "spec.txt".into(),
                    text_content: Some("Spec v1".into()),
                    bytes_base64: None,
                }],
            },
            ImportedMessagePayload {
                id: "msg_a1".into(),
                role: "assistant".into(),
                content: "I staged the index changes and have local edits ready to test on Desktop-B.".into(),
                reasoning: Some("Checking staged vs unstaged split".into()),
                timestamp: 1_700_000_002,
                attachments: vec![ImportedAttachmentPayload {
                    id: "att_bin".into(),
                    attachment_type: "file".into(),
                    name: "diagram.bin".into(),
                    text_content: None,
                    bytes_base64: Some(STANDARD.encode(b"PNG-BINARY-FIXTURE")),
                }],
            },
        ],
        provider_id: "anthropic".into(),
        model: "claude-sonnet-4-5".into(),
        agent_runtime: crate::chat::AgentRuntimeConfig::default(),
        caller_mode_ceiling: PeerAccessLevel::FullAccess,
    });

    let inv_b = node_b
        .service
        .store()
        .create_invite(
            PeerAccessLevel::WorkspaceWrite,
            None,
            "Desktop-B".into(),
            None,
            vec![node_b.subpath_url.clone()],
        )
        .unwrap();
    node_a
        .service
        .store()
        .link_peer(
            PeerLinkCreateInput {
                url: node_b.subpath_url.clone(),
                alternate_urls: Vec::new(),
                pairing_code: inv_b.code,
                access: PeerAccessLevel::WorkspaceWrite,
                expected_environment_id: None,
                expected_label: None,
            },
            false,
        )
        .await
        .unwrap();
    let env_b = node_b.service.store().environment_id();

    // 1. Inspect handoff options: canonical SSH <-> HTTPS remote identity matches `proj_b`!
    let opts = node_a
        .service
        .handoff()
        .options("conv_migrate_1")
        .await
        .expect("handoff options");
    assert!(opts.can_pack_git);
    assert_eq!(
        opts.canonical_repo_key.as_deref(),
        Some("github.com/kivio-org/widget-core")
    );
    assert_eq!(opts.options.len(), 1);
    assert!(opts.options[0].eligible);
    assert_eq!(opts.options[0].project_id.as_deref(), Some("proj_b"));

    // 2. FAILURE & ATOMIC `HandoffUndo` ROLLBACK TEST:
    // Inject a conversation import failure on Machine B AFTER `HandoffGit::apply` creates the
    // isolated worktree and advances branch refs -> verify ZERO worktree/branch/ref residue remains!
    node_b
        .handoff_backend
        .set_fail_import(Some("simulated database import failure".into()));
    let failed_res = node_a
        .service
        .handoff()
        .start(ThreadHandoffStartInput {
            thread_id: "conv_migrate_1".into(),
            environment_id: env_b,
            project_id: Some("proj_b".into()),
            auto_clone: false,
            auto_clone_parent_dir: None,
            continuation_prompt: None,
            resume_on_arrival: true,
        })
        .await;
    assert!(
        failed_res
            .unwrap_err()
            .contains("simulated database import failure"),
        "import error should surface cleanly"
    );

    // Verify Machine B has ZERO partial worktrees, ZERO `feat/handoff-live` branch, ZERO `kivio/moved/*` branches,
    // and ZERO `refs/kivio/handoff/*` refs!
    let wt_list_after_rollback = git_cmd(&repo_b, &["worktree", "list", "--porcelain"]);
    assert_eq!(
        wt_list_after_rollback
            .lines()
            .filter(|l| l.starts_with("worktree "))
            .count(),
        1,
        "rollback must remove the newly created worktree completely"
    );
    assert!(
        git_cmd(&repo_b, &["branch", "--list", "feat/handoff-live"]).is_empty(),
        "rollback must delete newly created branch ref"
    );
    assert!(
        git_cmd(&repo_b, &["branch", "--list", "kivio/moved/*"]).is_empty(),
        "rollback must delete carried subagent branch refs"
    );
    assert!(
        git_cmd(&repo_b, &["for-each-ref", "refs/kivio/"]).is_empty(),
        "rollback must leave zero temporary refs/kivio/* refs"
    );
    let sibling_wt_container = git_dir.path().join("machine_b_repo-worktrees");
    assert!(
        !sibling_wt_container.exists()
            || fs::read_dir(&sibling_wt_container).unwrap().next().is_none(),
        "rollback must remove empty sibling worktree directory"
    );
    // Source thread on Machine A must NOT be marked departed when handoff failed!
    assert!(node_a
        .handoff_backend
        .get_thread("conv_migrate_1")
        .unwrap()
        .moved_to
        .is_none());

    // 3. SUCCESSFUL END-TO-END LIVE MIGRATION:
    node_b.handoff_backend.set_fail_import(None);
    let status = node_a
        .service
        .handoff()
        .start(ThreadHandoffStartInput {
            thread_id: "conv_migrate_1".into(),
            environment_id: env_b,
            project_id: Some("proj_b".into()),
            auto_clone: false,
            auto_clone_parent_dir: None,
            continuation_prompt: None,
            resume_on_arrival: true,
        })
        .await
        .expect("live handoff succeeds");

    assert_eq!(status.state, "departed");
    assert!(status.fenced, "WorkspaceWrite link arrival must be fenced");
    assert_eq!(status.branch.as_deref(), Some("feat/handoff-live"));
    let dest_thread_id = status.moved_to_thread_id.clone().expect("dest thread id");
    let dest_wt = PathBuf::from(status.worktree_path.clone().expect("dest worktree path"));
    assert!(dest_wt.is_dir(), "destination isolated worktree exists");

    // Verify `repo_b`'s main checkout stayed untouched on `main`, while `dest_wt` has `feat/handoff-live`!
    assert_eq!(git_cmd(&repo_b, &["rev-parse", "--abbrev-ref", "HEAD"]), "main");
    assert_eq!(
        git_cmd(&dest_wt, &["rev-parse", "--abbrev-ref", "HEAD"]),
        "feat/handoff-live"
    );
    assert_eq!(
        git_cmd(&dest_wt, &["rev-parse", "HEAD"]),
        expected_tip,
        "unpushed commit tip restored accurately"
    );
    assert_eq!(
        fs::read_to_string(dest_wt.join("unpushed_commit.txt")).unwrap(),
        "committed on laptop\n"
    );

    // Verify STAGED INDEX vs UNSTAGED WORKING TREE split on `tracked.txt`!
    let staged_blob = git_cmd(&dest_wt, &["show", ":tracked.txt"]);
    assert_eq!(
        staged_blob, "staged index version",
        "staged index must hold the staged version distinct from working tree"
    );
    let working_tree_file = fs::read_to_string(dest_wt.join("tracked.txt")).unwrap();
    assert_eq!(
        working_tree_file, "dirty working tree version\n",
        "working tree must hold the unstaged dirty version"
    );

    // Verify UNTRACKED non-ignored file, EXCLUDED ignored file, and PRESERVED force-tracked ignored file!
    assert_eq!(
        fs::read_to_string(dest_wt.join("src/new_untracked.rs")).unwrap(),
        "pub fn migrated() -> usize { 42 }\n"
    );
    assert!(
        !dest_wt.join("ignored_debug.log").exists(),
        "untracked gitignored files must not be transferred"
    );
    assert_eq!(
        fs::read_to_string(dest_wt.join("force_tracked.log")).unwrap(),
        "updated force-tracked log\n",
        "force-added tracked files matching .gitignore must preserve dirty edits"
    );

    // Verify carried subagent branch `kivio/moved/<shortHandoffId>/1-subagent-audit` exists with uncommitted snapshot!
    let expected_sub_branch =
        moved_subagent_branch(&status.handoff_id, 0, Some("subagent/audit"));
    let sub_file_in_branch = git_cmd(
        &repo_b,
        &["show", &format!("{expected_sub_branch}:subagent_notes.md")],
    );
    assert!(sub_file_in_branch.contains("Found 0 blockers."));

    // Verify source conversation on Machine A is marked read-only with `{ movedToEnvironmentId, movedToLabel, movedToThreadId }`.
    let departed_source = node_a
        .handoff_backend
        .get_thread("conv_migrate_1")
        .expect("source thread still readable");
    let moved_meta = departed_source.moved_to.expect("moved_to metadata set");
    assert_eq!(moved_meta.moved_to_environment_id, env_b.to_string());
    assert_eq!(moved_meta.moved_to_label, "Desktop-B");
    assert_eq!(moved_meta.moved_to_thread_id, dest_thread_id);
    assert_eq!(
        departed_source.caller_mode_ceiling,
        PeerAccessLevel::ReadOnly
    );

    // Verify destination conversation on Machine B carries messages, attachments, subagent report summary,
    // continuation prompt, and `fenced == true`, and `adopt` lifts the fence!
    let arrived_thread = node_b
        .handoff_backend
        .get_thread(&dest_thread_id)
        .expect("arrived thread stored on B");
    assert!(arrived_thread
        .link_origin
        .as_ref()
        .is_some_and(|o| o.fenced));
    assert_eq!(
        arrived_thread.carried_subagent_branches,
        vec![expected_sub_branch.clone()]
    );
    assert!(arrived_thread
        .messages
        .iter()
        .any(|m| m.content.contains("Security Auditor") && m.content.contains(&expected_sub_branch)));
    assert!(arrived_thread
        .messages
        .last()
        .unwrap()
        .content
        .contains("uncommitted Git workspace"));

    let adopted = node_b
        .service
        .handoff()
        .adopt(&dest_thread_id)
        .await
        .expect("adopt fenced thread");
    assert!(adopted);
    let after_adopt = node_b.handoff_backend.get_thread(&dest_thread_id).unwrap();
    assert!(!after_adopt.link_origin.unwrap().fenced);
}

#[tokio::test]
async fn handoff_git_rejects_diverged_branch_unsafe_submodules_detects_lfs_and_supports_auto_clone()
{
    let temp = tempfile::tempdir().unwrap();
    let bare = temp.path().join("remote.git");
    fs::create_dir_all(&bare).unwrap();
    git_cmd(&bare, &["init", "--bare", "--initial-branch=main"]);

    let repo_a = temp.path().join("repo_a");
    git_cmd(
        temp.path(),
        &["clone", bare.to_str().unwrap(), repo_a.to_str().unwrap()],
    );
    git_cmd(&repo_a, &["checkout", "-b", "main"]);
    fs::write(repo_a.join("README.md"), "hello\n").unwrap();
    git_cmd(&repo_a, &["add", "README.md"]);
    git_cmd(&repo_a, &["commit", "-m", "init"]);
    git_cmd(&repo_a, &["push", "-u", "origin", "main"]);

    let repo_b = temp.path().join("repo_b");
    git_cmd(
        temp.path(),
        &["clone", bare.to_str().unwrap(), repo_b.to_str().unwrap()],
    );

    let git = HandoffGit::new();

    // 1. Diverged destination branch rejection (`BranchDiverged`).
    git_cmd(&repo_a, &["checkout", "-b", "feat/conflict"]);
    fs::write(repo_a.join("a.txt"), "from A\n").unwrap();
    git_cmd(&repo_a, &["add", "a.txt"]);
    git_cmd(&repo_a, &["commit", "-m", "commit A"]);

    git_cmd(&repo_b, &["checkout", "-b", "feat/conflict"]);
    fs::write(repo_b.join("b.txt"), "diverged on B\n").unwrap();
    git_cmd(&repo_b, &["add", "b.txt"]);
    git_cmd(&repo_b, &["commit", "-m", "commit B"]);

    let pkg = git
        .pack(HandoffPackInput {
            cwd: repo_a.clone(),
            handoff_id: "hid_diverge_1".into(),
            out_dir: temp.path().join("bundles"),
            tracked_folders: Vec::new(),
            extras: Vec::new(),
        })
        .await
        .expect("pack A");

    let diverged_wt = temp.path().join("repo_b-worktrees/feat-conflict");
    let apply_err = match git
        .apply(HandoffApplyInput {
            repo_root: repo_b.clone(),
            worktree_path: diverged_wt.clone(),
            handoff_id: "hid_diverge_1".into(),
            bundle_path: pkg.bundle_path.clone(),
            branch: pkg.branch.clone(),
            tip: pkg.tip.clone(),
            snapshot: pkg.snapshot.clone(),
            fenced: false,
            extras: Vec::new(),
        })
        .await
    {
        Ok(_) => panic!("diverged destination branch must be rejected"),
        Err(err) => err,
    };
    assert!(
        matches!(apply_err, HandoffGitError::BranchDiverged { .. }),
        "expected BranchDiverged, got {apply_err:?}"
    );
    assert!(!diverged_wt.exists());
    let _ = fs::remove_file(&pkg.bundle_path);

    // 2. Unsafe `.gitmodules` path traversal & `.git` injection rejection.
    for bad_path in ["../escape", "sub/../../pwn", ".git/hooks/post-checkout"] {
        assert!(normalize_submodule_path(bad_path).is_none());
    }
    fs::write(
        repo_a.join(".gitmodules"),
        "[submodule \"evil\"]\n\tpath = ../escape\n\turl = https://github.com/example/sub.git\n",
    )
    .unwrap();
    let sub_err = git
        .pack(HandoffPackInput {
            cwd: repo_a.clone(),
            handoff_id: "hid_evil_sub".into(),
            out_dir: temp.path().join("bundles"),
            tracked_folders: Vec::new(),
            extras: Vec::new(),
        })
        .await
        .unwrap_err();
    assert!(
        matches!(&sub_err, HandoffGitError::Step { step, .. } if step == "submodule"),
        "expected submodule safety error, got {sub_err:?}"
    );
    let _ = fs::remove_file(repo_a.join(".gitmodules"));

    // 3. Git LFS pointer detection + safety guard + Auto-Clone end-to-end migration to Machine C (which has zero local repos!).
    let lfs_pointer = "version https://git-lfs.github.com/spec/v1\noid sha256:4d7a214614ab2935c943f9e0ff69d22eadbb8f32b1258daaa5e2ca24d17e2393\nsize 12345\n";
    fs::write(repo_a.join("weights.bin"), lfs_pointer).unwrap();
    // Unstaged/unpushed LFS pointer modifications are rejected so LFS objects cannot dangle on destination:
    let unpushed_lfs_err = git
        .pack(HandoffPackInput {
            cwd: repo_a.clone(),
            handoff_id: "hid_unpushed_lfs".into(),
            out_dir: temp.path().join("bundles"),
            tracked_folders: Vec::new(),
            extras: Vec::new(),
        })
        .await
        .unwrap_err();
    assert!(
        unpushed_lfs_err.to_string().contains("Git LFS"),
        "expected LFS safety guard, got {unpushed_lfs_err}"
    );
    // Commit & push the LFS pointer to origin, then make new unpushed commits + dirty edits:
    git_cmd(&repo_a, &["add", "weights.bin"]);
    git_cmd(&repo_a, &["commit", "-m", "track weights via git lfs"]);
    git_cmd(&repo_a, &["push", "-u", "origin", "feat/conflict"]);
    fs::write(repo_a.join("unpushed_feature.rs"), "pub const READY: bool = true;\n").unwrap();
    git_cmd(&repo_a, &["add", "unpushed_feature.rs"]);
    git_cmd(&repo_a, &["commit", "-m", "unpushed commit after lfs"]);
    fs::write(repo_a.join("dirty_after_lfs.txt"), "uncommitted change\n").unwrap();

    let node_a = spawn_peer_node("Author-A", RelayTimingConfig::default()).await;
    let node_c = spawn_peer_node("EmptyHost-C", RelayTimingConfig::default()).await;

    node_a
        .handoff_backend
        .register_project("proj_a", "auto-clone-demo", &repo_a);
    node_a.handoff_backend.upsert_thread(SourceThreadSnapshot {
        id: "conv_autoclone".into(),
        title: "Auto-clone + LFS test".into(),
        archived: false,
        is_busy: false,
        has_running_subagents: false,
        link_origin: None,
        moved_to: None,
        project_id: Some("proj_a".into()),
        project_name: Some("auto-clone-demo".into()),
        cwd: Some(repo_a.clone()),
        tracked_folders: Vec::new(),
        carried_subagent_branches: Vec::new(),
        subagents: Vec::new(),
        messages: vec![ImportedMessagePayload {
            id: "msg_1".into(),
            role: "user".into(),
            content: "Migrate and auto-clone this repo on Machine C".into(),
            reasoning: None,
            timestamp: 1_700_000_100,
            attachments: Vec::new(),
        }],
        provider_id: "openai".into(),
        model: "gpt-5".into(),
        agent_runtime: crate::chat::AgentRuntimeConfig::default(),
        caller_mode_ceiling: PeerAccessLevel::FullAccess,
    });

    let inv_c = node_c
        .service
        .store()
        .create_invite(
            PeerAccessLevel::FullAccess,
            None,
            "EmptyHost-C".into(),
            None,
            vec![node_c.base_url.clone()],
        )
        .unwrap();
    node_a
        .service
        .store()
        .link_peer(
            PeerLinkCreateInput {
                url: node_c.base_url.clone(),
                alternate_urls: Vec::new(),
                pairing_code: inv_c.code,
                access: PeerAccessLevel::FullAccess,
                expected_environment_id: None,
                expected_label: None,
            },
            false,
        )
        .await
        .unwrap();
    let env_c = node_c.service.store().environment_id();

    let opts = node_a
        .service
        .handoff()
        .options("conv_autoclone")
        .await
        .unwrap();
    assert!(opts.options[0].can_auto_clone);
    assert!(opts.options[0].project_id.is_none());

    let migrated = node_a
        .service
        .handoff()
        .start(ThreadHandoffStartInput {
            thread_id: "conv_autoclone".into(),
            environment_id: env_c,
            project_id: None,
            auto_clone: true,
            auto_clone_parent_dir: None,
            continuation_prompt: None,
            resume_on_arrival: true,
        })
        .await
        .expect("auto-clone handoff succeeds");
    assert_eq!(migrated.state, "departed");
    assert!(migrated.lfs, "Git LFS pointer must be detected");
    assert!(!migrated.fenced, "FullAccess link arrival is unfenced");

    let cloned_wt = PathBuf::from(migrated.worktree_path.unwrap());
    assert_eq!(
        fs::read_to_string(cloned_wt.join("dirty_after_lfs.txt")).unwrap(),
        "uncommitted change\n"
    );
    assert_eq!(
        fs::read_to_string(cloned_wt.join("weights.bin")).unwrap(),
        lfs_pointer
    );
    let dest_thread = node_c
        .handoff_backend
        .get_thread(&migrated.moved_to_thread_id.unwrap())
        .unwrap();
    assert!(
        dest_thread
            .messages
            .last()
            .unwrap()
            .content
            .contains("Git LFS files in this checkout arrived as pointers"),
        "LFS guidance notice should be included on arrival"
    );
}
