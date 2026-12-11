//! Cross-machine persistent peer links (`PeerLinks`), live SSE thread streaming (`PeerThreadRelay`),
//! one-click remote client pairing (`PeerClientPairing`), and live conversation + uncommitted Git
//! workspace migration (`ThreadHandoff` + `HandoffGit`).

pub mod git;
pub mod handoff;
pub mod relay;
pub mod store;
#[cfg(test)]
mod tests;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use axum::{
    body::Bytes,
    extract::{DefaultBodyLimit, Query, State},
    http::{header, HeaderMap, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use chrono::{TimeDelta, Utc};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tauri::{AppHandle, Emitter, Manager};
use uuid::Uuid;

pub use git::{
    moved_subagent_branch, normalize_canonical_git_url, normalize_submodule_path,
    resolve_canonical_repo_identity, AppliedHandoffWorkspace, CanonicalRepoIdentity,
    HandoffApplyInput, HandoffExtra, HandoffExtraInput, HandoffGit, HandoffGitError,
    HandoffPackInput, HandoffPackage, HandoffSubagentBranch, HandoffUndo,
    MAX_HANDOFF_BUNDLE_BYTES, MOVED_BRANCH_PREFIX,
};
pub use handoff::{
    AppHandoffHostBackend, ArrivingThreadImport, HandoffHostBackend, HandoffProjectChoice,
    HeadlessHandoffBackend, ImportedAttachmentPayload, ImportedMessagePayload,
    InspectRepoRequest, InspectRepoResponse, RemoteBundleRef, RemoteImportRequest,
    RemoteImportResponse, SourceSubagentSummary, SourceThreadSnapshot, ThreadHandoffManager,
    ThreadHandoffOption, ThreadHandoffOptionsResponse, ThreadHandoffStartInput,
    ThreadHandoffStatus,
};
pub use relay::{
    spawn_event_driven_task_watcher, AppThreadReadBackend, InMemoryThreadBackend,
    PeerThreadEventHub, PeerThreadHistoryPage, PeerThreadItemDetail, PeerThreadMessageSummary,
    PeerThreadReadError, PeerThreadReadErrorReason, PeerThreadRelayClient, PeerThreadSnapshot,
    PeerThreadStreamItem, RelayTimingConfig, ThreadReadBackend, DEFAULT_ACCESS_RECHECK_INTERVAL,
    DEFAULT_SILENT_STREAM_TIMEOUT, DEFAULT_SSE_HEARTBEAT_INTERVAL,
};
pub use store::{
    assert_not_fenced, assert_same_link_origin, attach_thread_peer_metadata,
    default_machine_label, ensure_private_dir, format_rfc3339_ms, is_loopback_host,
    is_tailnet_host, normalize_peer_base_url, parse_rfc3339_ms, peer_http_client,
    probe_peer_descriptor, probe_timeout_for_url, race_matching_peer_urls,
    read_or_init_environment_id, resolve_effective_link_origin_in_app,
    resolve_fencing_origin_in_app, scoped_idempotency_key, thread_moved_to_in_app,
    AuthenticatedIncomingLink, ConversationLinkOrigin, ConversationMovedSource,
    ConversationMovedTarget, LinkedSenderThread, PeerAccessLevel, PeerCapabilities,
    PeerDescriptor, PeerLinkCreateInput, PeerLinkError, PeerLinkErrorReason, PeerLinkRecord,
    PeerLinkStore, PeerLinkSummary, PendingPeerInvite, ResolvedPeerLink, StoredPeerThreadMetadata,
    CLIENT_PAIRING_TTL_MS, DESCRIPTOR_PATH, LINK_EXPIRES_AT_HEADER, LINK_LABEL_HEADER,
    MODE_LIMIT_HEADER, PEER_INVITE_TTL_MS, PEER_LINK_RENEWAL_STEP_MS, PEER_LINK_TTL_MS,
    PEER_V1_PATH, SENDER_THREAD_HEADER,
};

pub const CLIENT_PAIRING_PATH: &str = "/peer/v1/client-pairing";
const STANDARD_CLIENT_SCOPES: &[&str] = &["access:read", "access:write", "environment:connect"];
const CLIENT_LABEL_MAX_CHARS: usize = 80;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PeerClientPairingLinkOption {
    pub access: PeerAccessLevel,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PeerClientPairingWireRequest {
    #[serde(default)]
    pub scopes: Vec<String>,
    #[serde(default)]
    pub client_label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link: Option<PeerClientPairingLinkOption>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IssuedClientPairingCredential {
    pub credential: String,
    pub expires_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pairing_url: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PeerClientPairingInput {
    pub environment_id: Uuid,
    #[serde(default)]
    pub scopes: Option<Vec<String>>,
    #[serde(default)]
    pub client_label: Option<String>,
    #[serde(default)]
    pub for_link_access: Option<PeerAccessLevel>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "snake_case", rename_all_fields = "camelCase")]
pub enum PeerClientPairingResult {
    Credential {
        environment_id: Uuid,
        label: String,
        urls: Vec<String>,
        credential: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pairing_url: Option<String>,
        expires_at: String,
    },
    Unsupported {
        environment_id: Uuid,
        label: String,
        urls: Vec<String>,
        /// `"link_access" | "unreachable" | "version" | "refused"`
        reason: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        message: Option<String>,
    },
}

/// Callback registered by the host gateway (`RemoteWebGateway` / `EnvironmentAuth`) to mint
/// a short-lived one-time client pairing credential when requested over a full-access peer link.
pub type ClientPairingIssuer = Arc<
    dyn Fn(&str, &[String]) -> Result<IssuedClientPairingCredential, String> + Send + Sync,
>;

/// Optional delegate handler for `/peer/v1` task/catalog actions (`catalog`, `delegate`, `status`,
/// `cancel`, `read`, `wait`) when mounted outside `app_mcp`.
pub type PeerActionDispatcher = Arc<
    dyn Fn(
            AuthenticatedIncomingLink,
            Value,
        )
            -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<Value, String>> + Send>>
        + Send
        + Sync,
>;

struct ServiceCallbacks {
    client_pairing_issuer: Option<ClientPairingIssuer>,
    action_dispatcher: Option<PeerActionDispatcher>,
}

/// Unified domain owner for persistent `PeerLinks`, `PeerThreadRelay`, `PeerClientPairing`,
/// and `ThreadHandoff`.
pub struct PeerHandoffService {
    store: PeerLinkStore,
    event_hub: PeerThreadEventHub,
    relay_client: PeerThreadRelayClient,
    thread_backend: Arc<dyn ThreadReadBackend>,
    handoff: ThreadHandoffManager,
    callbacks: Mutex<ServiceCallbacks>,
}

impl PeerHandoffService {
    pub fn load_for_app(app: &AppHandle) -> Result<Arc<Self>, String> {
        let data_dir = app
            .path()
            .app_data_dir()
            .map_err(|e| format!("app_data_dir unavailable: {e}"))?;
        let kivio_link_dir = data_dir.join("kivio_link");
        let store = PeerLinkStore::load_or_init(kivio_link_dir, default_machine_label())?;
        let event_hub = PeerThreadEventHub::default();
        let relay_client = PeerThreadRelayClient::with_default_timeout(store.clone());

        let app_for_tasks = app.clone();
        let task_resolver = Arc::new(move |link_id: Uuid, job_id: Uuid| {
            let server = app_for_tasks.try_state::<crate::app_mcp::KivioServer>()?;
            server.resolve_peer_host_job(link_id, job_id)
        });
        let thread_backend: Arc<dyn ThreadReadBackend> =
            Arc::new(AppThreadReadBackend::new(app.clone(), Some(task_resolver)));
        let handoff_backend: Arc<dyn HandoffHostBackend> =
            Arc::new(AppHandoffHostBackend::new(app.clone(), store.clone()));
        let handoff = ThreadHandoffManager::new(store.clone(), HandoffGit::new(), handoff_backend);

        // Default client pairing issuer (the host gateway may register its own via `set_client_pairing_issuer`).
        let default_issuer: ClientPairingIssuer = Arc::new(move |_label, _scopes| {
            let expires_at =
                (Utc::now() + TimeDelta::milliseconds(CLIENT_PAIRING_TTL_MS)).to_rfc3339();
            Ok(IssuedClientPairingCredential {
                credential: format!("kvpair1.{}", store::generate_secret_token()),
                expires_at,
                pairing_url: None,
            })
        });

        let app_for_actions = app.clone();
        let default_dispatcher: PeerActionDispatcher = Arc::new(move |admitted, payload| {
            let app = app_for_actions.clone();
            Box::pin(async move {
                let server = app.state::<crate::app_mcp::KivioServer>();
                server.dispatch_incoming_peer_action(&app, admitted, payload).await
            })
        });

        Ok(Arc::new(Self {
            store,
            event_hub,
            relay_client,
            thread_backend,
            handoff,
            callbacks: Mutex::new(ServiceCallbacks {
                client_pairing_issuer: Some(default_issuer),
                action_dispatcher: Some(default_dispatcher),
            }),
        }))
    }

    pub fn new_custom(
        kivio_link_dir: PathBuf,
        label: String,
        timing: RelayTimingConfig,
        thread_backend: Arc<dyn ThreadReadBackend>,
        handoff_backend: Arc<dyn HandoffHostBackend>,
    ) -> Result<Arc<Self>, String> {
        let store = PeerLinkStore::load_or_init(kivio_link_dir, label)?;
        let event_hub = PeerThreadEventHub::new(timing.clone());
        let relay_client = PeerThreadRelayClient::new(store.clone(), timing.silent_stream_timeout);
        let handoff = ThreadHandoffManager::new(store.clone(), HandoffGit::new(), handoff_backend);
        let default_issuer: ClientPairingIssuer = Arc::new(|_label, _scopes| {
            let expires_at =
                (Utc::now() + TimeDelta::milliseconds(CLIENT_PAIRING_TTL_MS)).to_rfc3339();
            Ok(IssuedClientPairingCredential {
                credential: format!("kvpair1.{}", store::generate_secret_token()),
                expires_at,
                pairing_url: None,
            })
        });
        Ok(Arc::new(Self {
            store,
            event_hub,
            relay_client,
            thread_backend,
            handoff,
            callbacks: Mutex::new(ServiceCallbacks {
                client_pairing_issuer: Some(default_issuer),
                action_dispatcher: None,
            }),
        }))
    }

    pub fn store(&self) -> &PeerLinkStore {
        &self.store
    }

    pub fn event_hub(&self) -> &PeerThreadEventHub {
        &self.event_hub
    }

    pub fn relay_client(&self) -> &PeerThreadRelayClient {
        &self.relay_client
    }

    pub fn thread_backend(&self) -> &Arc<dyn ThreadReadBackend> {
        &self.thread_backend
    }

    pub fn handoff(&self) -> &ThreadHandoffManager {
        &self.handoff
    }

    pub fn set_client_pairing_issuer(&self, issuer: ClientPairingIssuer) {
        self.callbacks.lock().client_pairing_issuer = Some(issuer);
    }

    pub fn set_action_dispatcher(&self, dispatcher: PeerActionDispatcher) {
        self.callbacks.lock().action_dispatcher = Some(dispatcher);
    }

    /// Requests a one-time client pairing code (or peer-link code) from a Full-Access linked peer
    /// so a user watching a remote delegated task can connect directly in one click.
    pub async fn request_client_pairing(
        &self,
        input: PeerClientPairingInput,
    ) -> Result<PeerClientPairingResult, String> {
        let stored = self
            .store
            .get_outgoing(input.environment_id)
            .ok_or_else(|| "This environment is not linked to that machine.".to_string())?;

        let now_ms = Utc::now().timestamp_millis();
        if parse_rfc3339_ms(&stored.expires_at).is_some_and(|exp| exp <= now_ms) {
            return Err(format!(
                "The link to {} expired. Pair it again first.",
                stored.label
            ));
        }

        if stored.access != PeerAccessLevel::FullAccess {
            return Ok(PeerClientPairingResult::Unsupported {
                environment_id: stored.environment_id,
                label: stored.label,
                urls: stored.urls,
                reason: "link_access".into(),
                message: Some("Only a full-access peer link can mint a direct client pairing code.".into()),
            });
        }

        let Ok(resolved) = self.store.resolve(input.environment_id).await else {
            return Ok(PeerClientPairingResult::Unsupported {
                environment_id: stored.environment_id,
                label: stored.label,
                urls: stored.urls,
                reason: "unreachable".into(),
                message: Some("The linked environment did not answer.".into()),
            });
        };

        if !resolved.capabilities.link_client_pairing
            || (input.for_link_access.is_some() && !resolved.capabilities.link_pairing_for_link)
        {
            return Ok(PeerClientPairingResult::Unsupported {
                environment_id: resolved.link.environment_id,
                label: resolved.link.label,
                urls: resolved.link.urls,
                reason: "version".into(),
                message: Some("The linked machine runs an older version without direct client pairing.".into()),
            });
        }

        let client_label: String = input
            .client_label
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("Kivio client")
            .chars()
            .take(CLIENT_LABEL_MAX_CHARS)
            .collect();

        let scopes = input.scopes.unwrap_or_else(|| {
            vec![
                "access:read".to_owned(),
                "access:write".to_owned(),
                "environment:connect".to_owned(),
            ]
        });

        let wire_req = PeerClientPairingWireRequest {
            scopes: if input.for_link_access.is_some() {
                Vec::new()
            } else {
                scopes
            },
            client_label,
            link: input
                .for_link_access
                .map(|access| PeerClientPairingLinkOption { access }),
        };

        let client = peer_http_client(&resolved.url);
        let resp = match client
            .post(format!("{}{CLIENT_PAIRING_PATH}", resolved.url))
            .bearer_auth(&resolved.token)
            .timeout(probe_timeout_for_url(&resolved.url))
            .json(&wire_req)
            .send()
            .await
        {
            Ok(r) => r,
            Err(_) => {
                return Ok(PeerClientPairingResult::Unsupported {
                    environment_id: resolved.link.environment_id,
                    label: resolved.link.label,
                    urls: resolved.link.urls,
                    reason: "unreachable".into(),
                    message: None,
                });
            }
        };

        if !resp.status().is_success() {
            return Ok(PeerClientPairingResult::Unsupported {
                environment_id: resolved.link.environment_id,
                label: resolved.link.label,
                urls: resolved.link.urls,
                reason: "refused".into(),
                message: None,
            });
        }

        self.store.record_outgoing_expiry_header(
            input.environment_id,
            resp.headers()
                .get(LINK_EXPIRES_AT_HEADER)
                .and_then(|v| v.to_str().ok()),
        );

        let Ok(issued) = resp.json::<IssuedClientPairingCredential>().await else {
            return Ok(PeerClientPairingResult::Unsupported {
                environment_id: resolved.link.environment_id,
                label: resolved.link.label,
                urls: resolved.link.urls,
                reason: "refused".into(),
                message: None,
            });
        };

        Ok(PeerClientPairingResult::Credential {
            environment_id: resolved.link.environment_id,
            label: resolved.link.label,
            urls: resolved.link.urls,
            credential: issued.credential,
            pairing_url: issued.pairing_url,
            expires_at: issued.expires_at,
        })
    }

    pub async fn handle_client_pairing_http(
        &self,
        headers: HeaderMap,
        req: PeerClientPairingWireRequest,
    ) -> Response {
        if headers.contains_key(header::ORIGIN) {
            return json_no_store(
                StatusCode::FORBIDDEN,
                json!({ "error": "origin_not_allowed", "message": "Peer routes do not accept browser requests." }),
            );
        }
        let auth = headers
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok());
        let mode_limit = headers.get(MODE_LIMIT_HEADER).and_then(|v| v.to_str().ok());
        let link_label = headers.get(LINK_LABEL_HEADER).and_then(|v| v.to_str().ok());
        let sender_thread = headers
            .get(SENDER_THREAD_HEADER)
            .and_then(|v| v.to_str().ok());

        let admitted = match self
            .store
            .authenticate_incoming(auth, mode_limit, link_label, sender_thread)
        {
            Ok(ok) => ok,
            Err(err) => {
                let status = if err.reason == PeerLinkErrorReason::PermissionDenied {
                    StatusCode::UNAUTHORIZED
                } else {
                    StatusCode::FORBIDDEN
                };
                return json_no_store(
                    status,
                    json!({ "error": err.reason.as_str(), "message": err.message }),
                );
            }
        };

        if admitted.link_access != PeerAccessLevel::FullAccess
            || admitted.effective_access != PeerAccessLevel::FullAccess
        {
            return json_no_store(
                StatusCode::FORBIDDEN,
                json!({
                    "error": "not_a_full_access_link",
                    "message": "Only a full-access peer link may pair a client here."
                }),
            );
        }

        if let Some(link_opt) = req.link {
            return match self.store.create_invite(
                link_opt.access,
                None,
                format!("Link · via {}", admitted.peer_label),
                None,
                Vec::new(),
            ) {
                Ok(inv) => attach_no_store_and_expiry(
                    Json(IssuedClientPairingCredential {
                        credential: inv.code,
                        expires_at: format_rfc3339_ms(inv.expires_at_ms),
                        pairing_url: None,
                    })
                    .into_response(),
                    &admitted.expires_at_rfc3339,
                ),
                Err(err) => json_no_store(
                    StatusCode::FORBIDDEN,
                    json!({ "error": "policy", "message": err }),
                ),
            };
        }

        let filtered_scopes: Vec<String> = STANDARD_CLIENT_SCOPES
            .iter()
            .filter(|&&s| req.scopes.iter().any(|asked| asked == s))
            .map(|&s| s.to_owned())
            .collect();
        if filtered_scopes.is_empty() {
            return json_no_store(
                StatusCode::FORBIDDEN,
                json!({
                    "error": "no_scopes",
                    "message": "The requesting client holds no scopes that a pairing code may grant."
                }),
            );
        }

        let client_name: String = req
            .client_label
            .trim()
            .chars()
            .take(CLIENT_LABEL_MAX_CHARS)
            .collect();
        let composite_label = format!(
            "{} · via {}",
            if client_name.is_empty() {
                "Kivio client"
            } else {
                &client_name
            },
            admitted.peer_label
        );

        let issuer = self.callbacks.lock().client_pairing_issuer.clone();
        let Some(issuer) = issuer else {
            return json_no_store(
                StatusCode::FORBIDDEN,
                json!({ "error": "disabled", "message": "Client pairing is unavailable on this host." }),
            );
        };

        match issuer(&composite_label, &filtered_scopes) {
            Ok(issued) => attach_no_store_and_expiry(
                Json(issued).into_response(),
                &admitted.expires_at_rfc3339,
            ),
            Err(err) => json_no_store(
                StatusCode::FORBIDDEN,
                json!({ "error": "policy", "message": err }),
            ),
        }
    }

    /// Handles `POST /peer/v1` base JSON actions (`pair`, `ping`, `unlink`, and delegated actions).
    pub async fn handle_base_action_http(&self, headers: HeaderMap, body: Value) -> Response {
        if headers.contains_key(header::ORIGIN) {
            return json_no_store(
                StatusCode::FORBIDDEN,
                json!({ "error": "origin_not_allowed", "message": "Peer routes do not accept browser requests." }),
            );
        }
        let action_name = body["action"].as_str().unwrap_or("");
        if action_name == "pair" {
            let Some(code) = body["pairing_code"]
                .as_str()
                .or_else(|| {
                    headers
                        .get(header::AUTHORIZATION)
                        .and_then(|v| v.to_str().ok())
                        .and_then(|h| h.strip_prefix("Bearer "))
                })
            else {
                return json_no_store(
                    StatusCode::UNAUTHORIZED,
                    json!({ "error": "missing_pairing_code", "message": "Pairing code is required." }),
                );
            };
            let peer_env_id = body["client_environment_id"]
                .as_str()
                .and_then(|s| Uuid::parse_str(s).ok());
            let peer_label = body["client_label"].as_str();
            let requested_access = body
                .get("requested_access")
                .and_then(|v| serde_json::from_value::<PeerAccessLevel>(v.clone()).ok());

            return match self.store.redeem_invite_on_host(
                code,
                peer_env_id,
                peer_label,
                requested_access,
            ) {
                Ok((inc, raw_token, host_env_id, host_label)) => {
                    let expires_rfc = format_rfc3339_ms(inc.expires_at_ms);
                    attach_no_store_and_expiry(
                        Json(json!({
                            "id": inc.link_id,
                            "environmentId": host_env_id,
                            "name": host_label,
                            "label": host_label,
                            "token": raw_token,
                            "access": inc.access,
                            "repeatable_task": inc.repeatable_task,
                            "expiresAt": expires_rfc,
                        }))
                        .into_response(),
                        &expires_rfc,
                    )
                }
                Err(err) => json_no_store(
                    StatusCode::CONFLICT,
                    json!({ "error": err.reason.as_str(), "message": err.message }),
                ),
            };
        }

        let auth = headers
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok());
        let mode_limit = headers.get(MODE_LIMIT_HEADER).and_then(|v| v.to_str().ok());
        let link_label = headers.get(LINK_LABEL_HEADER).and_then(|v| v.to_str().ok());
        let sender_thread = headers
            .get(SENDER_THREAD_HEADER)
            .and_then(|v| v.to_str().ok());

        let admitted = match self
            .store
            .authenticate_incoming(auth, mode_limit, link_label, sender_thread)
        {
            Ok(ok) => ok,
            Err(err) => {
                let status = if err.reason == PeerLinkErrorReason::PermissionDenied {
                    StatusCode::UNAUTHORIZED
                } else {
                    StatusCode::FORBIDDEN
                };
                return json_no_store(
                    status,
                    json!({ "error": err.reason.as_str(), "message": err.message }),
                );
            }
        };

        let expires_rfc = admitted.expires_at_rfc3339.clone();
        match action_name {
            "ping" => attach_no_store_and_expiry(
                Json(json!({
                    "online": true,
                    "environmentId": self.store.environment_id(),
                    "label": self.store.label(),
                    "effectiveAccess": admitted.effective_access,
                }))
                .into_response(),
                &expires_rfc,
            ),
            "unlink" => {
                let revoked = self.store.revoke_incoming(admitted.link_id);
                json_no_store(StatusCode::OK, json!({ "revoked": revoked }))
            }
            _ => {
                let dispatcher = self.callbacks.lock().action_dispatcher.clone();
                let Some(dispatcher) = dispatcher else {
                    return json_no_store(
                        StatusCode::NOT_IMPLEMENTED,
                        json!({ "error": "unsupported_action", "message": "Action dispatcher not configured." }),
                    );
                };
                match dispatcher(admitted, body).await {
                    Ok(val) => {
                        attach_no_store_and_expiry(Json(val).into_response(), &expires_rfc)
                    }
                    Err(err) => json_no_store(
                        StatusCode::CONFLICT,
                        json!({ "error": "peer_action_failed", "message": err }),
                    ),
                }
            }
        }
    }
}

fn json_no_store(status: StatusCode, body: Value) -> Response {
    let mut resp = (status, Json(body)).into_response();
    resp.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    resp
}

fn attach_no_store_and_expiry(mut resp: Response, expires_rfc: &str) -> Response {
    resp.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    if let Ok(val) = HeaderValue::from_str(expires_rfc) {
        resp.headers_mut().insert(
            axum::http::HeaderName::from_static(LINK_EXPIRES_AT_HEADER),
            val,
        );
    }
    resp
}

// ============================================================================
// Axum Router Constructors (for mounting at `.nest("/peer/v1", ...)` or root)
// ============================================================================

/// Builds an Axum router suitable for `.nest("/peer/v1", peer_v1_router(service))`.
pub fn peer_v1_router(service: Arc<PeerHandoffService>) -> Router {
    let upload_limit = (MAX_HANDOFF_BUNDLE_BYTES as usize) + (1024 * 1024);
    let import_limit = 20 * 1024 * 1024;

    Router::new()
        .route(
            "/",
            post(
                |State(svc): State<Arc<PeerHandoffService>>,
                 headers: HeaderMap,
                 Json(body): Json<Value>| async move {
                    svc.handle_base_action_http(headers, body).await
                },
            ),
        )
        .route(
            "/client-pairing",
            post(
                |State(svc): State<Arc<PeerHandoffService>>,
                 headers: HeaderMap,
                 Json(req): Json<PeerClientPairingWireRequest>| async move {
                    svc.handle_client_pairing_http(headers, req).await
                },
            ),
        )
        .route(
            "/thread-stream",
            get(
                |State(svc): State<Arc<PeerHandoffService>>,
                 headers: HeaderMap,
                 Query(params): Query<HashMap<String, String>>| async move {
                    relay::handle_thread_stream_http(
                        svc.store().clone(),
                        svc.event_hub().clone(),
                        Arc::clone(svc.thread_backend()),
                        headers,
                        params,
                    )
                    .await
                },
            ),
        )
        .route(
            "/thread-history",
            get(
                |State(svc): State<Arc<PeerHandoffService>>,
                 headers: HeaderMap,
                 Query(params): Query<HashMap<String, String>>| async move {
                    relay::handle_thread_history_http(
                        svc.store().clone(),
                        Arc::clone(svc.thread_backend()),
                        headers,
                        params,
                    )
                    .await
                },
            ),
        )
        .route(
            "/thread-item",
            get(
                |State(svc): State<Arc<PeerHandoffService>>,
                 headers: HeaderMap,
                 Query(params): Query<HashMap<String, String>>| async move {
                    relay::handle_thread_item_http(
                        svc.store().clone(),
                        Arc::clone(svc.thread_backend()),
                        headers,
                        params,
                    )
                    .await
                },
            ),
        )
        .route(
            "/handoff/inspect-repo",
            post(
                |State(svc): State<Arc<PeerHandoffService>>,
                 headers: HeaderMap,
                 Json(req): Json<InspectRepoRequest>| async move {
                    svc.handoff().handle_inspect_repo_http(headers, req).await
                },
            ),
        )
        .route(
            "/handoff/upload-bundle",
            post(
                |State(svc): State<Arc<PeerHandoffService>>,
                 headers: HeaderMap,
                 body: Bytes| async move {
                    svc.handoff().handle_upload_bundle_http(headers, body).await
                },
            )
            .layer(DefaultBodyLimit::max(upload_limit)),
        )
        .route(
            "/handoff/import",
            post(
                |State(svc): State<Arc<PeerHandoffService>>,
                 headers: HeaderMap,
                 Json(req): Json<RemoteImportRequest>| async move {
                    svc.handoff().handle_import_http(headers, req).await
                },
            )
            .layer(DefaultBodyLimit::max(import_limit)),
        )
        .with_state(service)
}

/// Builds a full root-mounted router serving `/peer/v1` and `/peer/v1/*` directly.
pub fn peer_v1_root_router(service: Arc<PeerHandoffService>) -> Router {
    Router::new().nest(PEER_V1_PATH, peer_v1_router(service))
}

// ============================================================================
// Tauri / Host RPC Commands
// ============================================================================

pub fn ensure_service(app: &AppHandle) -> Result<Arc<PeerHandoffService>, String> {
    if let Some(existing) = app.try_state::<Arc<PeerHandoffService>>() {
        return Ok(Arc::clone(&existing));
    }
    let loaded = PeerHandoffService::load_for_app(app)?;
    let _ = app.manage(Arc::clone(&loaded));
    Ok(loaded)
}

/// Forwards live `ChatProtocolEvent` frames to connected `/peer/v1/thread-stream` SSE subscribers.
pub fn observe_protocol<R: tauri::Runtime>(
    app: &AppHandle<R>,
    event: &crate::chat::protocol::ChatProtocolEvent,
) {
    if let Some(svc) = app.try_state::<Arc<PeerHandoffService>>() {
        svc.event_hub().publish_chat_protocol_event(event);
    }
    if let Some(server) = app.try_state::<crate::app_mcp::KivioServer>() {
        server.publish_peer_protocol_event(event);
    }
}

#[tauri::command]
pub async fn kivio_peer_client_pairing(
    app: AppHandle,
    input: PeerClientPairingInput,
) -> Result<PeerClientPairingResult, String> {
    let svc = ensure_service(&app)?;
    svc.request_client_pairing(input).await
}

#[derive(Debug, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", rename_all_fields = "camelCase")]
pub enum PeerThreadRelayCommandAction {
    Subscribe {
        #[serde(default)]
        subscription_id: Option<String>,
        environment_id: Uuid,
        thread_id: String,
    },
    Unsubscribe {
        subscription_id: String,
    },
    History {
        environment_id: Uuid,
        thread_id: String,
        #[serde(default)]
        cursor: Option<String>,
        #[serde(default)]
        limit: Option<usize>,
    },
    Item {
        environment_id: Uuid,
        thread_id: String,
        item_id: String,
    },
}

#[tauri::command]
pub async fn kivio_peer_thread_relay(
    app: AppHandle,
    action: PeerThreadRelayCommandAction,
) -> Result<Value, String> {
    let svc = ensure_service(&app)?;
    match action {
        PeerThreadRelayCommandAction::Subscribe {
            subscription_id,
            environment_id,
            thread_id,
        } => {
            let sub_id = subscription_id
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| format!("peer_sub_{}", Uuid::new_v4().simple()));
            let app_emit = app.clone();
            let (id, label, snapshot) = svc
                .relay_client()
                .subscribe_for_client(
                    sub_id,
                    environment_id,
                    thread_id,
                    Arc::new(move |payload| {
                        let _ = app_emit.emit("kivio-peer-thread-stream", payload);
                    }),
                )
                .await
                .map_err(|e| e.message)?;
            Ok(json!({
                "subscriptionId": id,
                "label": label,
                "snapshot": snapshot,
            }))
        }
        PeerThreadRelayCommandAction::Unsubscribe { subscription_id } => {
            let stopped = svc.relay_client().unsubscribe_client(&subscription_id);
            Ok(json!({ "stopped": stopped }))
        }
        PeerThreadRelayCommandAction::History {
            environment_id,
            thread_id,
            cursor,
            limit,
        } => {
            let page = svc
                .relay_client()
                .fetch_history_page(environment_id, &thread_id, cursor.as_deref(), limit)
                .await
                .map_err(|e| e.message)?;
            serde_json::to_value(page).map_err(|e| e.to_string())
        }
        PeerThreadRelayCommandAction::Item {
            environment_id,
            thread_id,
            item_id,
        } => {
            let detail = svc
                .relay_client()
                .fetch_item_detail(environment_id, &thread_id, &item_id)
                .await
                .map_err(|e| e.message)?;
            serde_json::to_value(detail).map_err(|e| e.to_string())
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", rename_all_fields = "camelCase")]
pub enum PeerHandoffCommandAction {
    Options {
        thread_id: String,
    },
    Start(ThreadHandoffStartInput),
    Cancel {
        thread_id: String,
        #[serde(default)]
        handoff_id: Option<String>,
    },
    Adopt {
        thread_id: String,
    },
}

#[tauri::command]
pub async fn kivio_peer_handoff(
    app: AppHandle,
    action: PeerHandoffCommandAction,
) -> Result<Value, String> {
    let svc = ensure_service(&app)?;
    match action {
        PeerHandoffCommandAction::Options { thread_id } => {
            let opts = svc.handoff().options(&thread_id).await?;
            serde_json::to_value(opts).map_err(|e| e.to_string())
        }
        PeerHandoffCommandAction::Start(input) => {
            let status = svc.handoff().start(input).await?;
            serde_json::to_value(status).map_err(|e| e.to_string())
        }
        PeerHandoffCommandAction::Cancel {
            thread_id,
            handoff_id,
        } => {
            let cancelled = svc.handoff().cancel(&thread_id, handoff_id.as_deref())?;
            Ok(json!({ "cancelled": cancelled }))
        }
        PeerHandoffCommandAction::Adopt { thread_id } => {
            let adopted = svc.handoff().adopt(&thread_id).await?;
            Ok(json!({ "adopted": adopted, "threadId": thread_id }))
        }
    }
}
