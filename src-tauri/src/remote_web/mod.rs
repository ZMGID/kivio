pub mod auth;
mod backend;
pub(crate) mod commands;
mod server;
pub mod types;

use std::collections::HashMap;
use std::future::Future;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Utc};
use parking_lot::Mutex;
use serde_json::{json, Value};
use tauri::{AppHandle, Emitter, Manager};
use tokio::net::TcpListener;
use tokio::sync::{broadcast, watch};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::chat::protocol::{ChatConversationEvent, ChatProtocolEvent, ChatRunEvent};
use crate::kivio_link::environment::{save_uptime_slot, SLOT_MILLIS};
use crate::kivio_link::ownership::{PrimaryLocalBootstrap, ServerOwnershipGuard};
use crate::kivio_link::shell::ShellAggregateKind;
use crate::kivio_link::KivioLinkEngine;

use self::auth::{AuthError, AuthStore};
use self::types::{RemoteWebBindMode, RemoteWebConfig, RemoteWebPairingInfo, RemoteWebSnapshot};

const CHANGED_EVENT: &str = "remote-web-changed";

pub(crate) type BoxRpcFuture = Pin<Box<dyn Future<Output = Result<Value, String>> + Send>>;
pub(crate) type ExtensionRpcHandler =
    Arc<dyn Fn(&AppHandle, &str, &Value) -> Option<BoxRpcFuture> + Send + Sync>;

/// Owns remote access configuration, credentials, multi-device `KivioLinkEngine`,
/// single-directory ownership lock, and HTTP/WS listener state.
///
/// All fields remain strictly private behind domain methods.
pub struct RemoteWebGateway {
    root: PathBuf,
    app_data_dir: PathBuf,
    auth: Mutex<AuthStore>,
    /// Serializes durable `auth.json` writes so `auth` is never held across `fsync`.
    persist_lock: Mutex<()>,
    config: Mutex<RemoteWebConfig>,
    lifecycle: tokio::sync::Mutex<()>,
    runtime: Mutex<GatewayRuntime>,
    events: broadcast::Sender<Arc<ChatProtocolEvent>>,
    kivio_link: Arc<KivioLinkEngine>,
    ownership: Mutex<Option<ServerOwnershipGuard>>,
    reused_daemon: Mutex<Option<PrimaryLocalBootstrap>>,
    server_mode: Mutex<&'static str>,
    peer_router: Mutex<Option<axum::Router>>,
    hooks_router: Mutex<Option<axum::Router>>,
    extension_rpc: Mutex<Option<ExtensionRpcHandler>>,
}

#[derive(Default)]
struct GatewayRuntime {
    bound_addr: Option<SocketAddr>,
    last_error: Option<String>,
    listener: Option<RunningListener>,
    active_ws_sessions: HashMap<Uuid, ActiveDevice>,
}

struct RunningListener {
    shutdown: CancellationToken,
    task: tokio::task::JoinHandle<()>,
}

struct ActiveDevice {
    count: usize,
    revoked: watch::Sender<Option<&'static str>>,
}

struct Connection {
    gateway: Arc<RemoteWebGateway>,
    app: Option<AppHandle>,
    session: Uuid,
    revoked: watch::Receiver<Option<&'static str>>,
}

impl Drop for Connection {
    fn drop(&mut self) {
        {
            let mut runtime = self.gateway.runtime.lock();
            if let Some(device) = runtime.active_ws_sessions.get_mut(&self.session) {
                device.count -= 1;
                if device.count == 0 {
                    runtime.active_ws_sessions.remove(&self.session);
                }
            }
        }
        self.gateway.notify_changed(self.app.as_ref());
    }
}

fn derive_app_data_dir(root: &Path) -> PathBuf {
    if root.file_name().is_some_and(|name| name == "remote_web") {
        if let Some(parent) = root.parent() {
            return parent.to_path_buf();
        }
    }
    root.to_path_buf()
}

impl RemoteWebGateway {
    /// In production, pass the `remote_web` directory under the application's data dir.
    pub fn load(root: PathBuf) -> Result<Self, AuthError> {
        let app_data_dir = derive_app_data_dir(&root);
        let (auth, config) = AuthStore::load_or_init(&root)?;
        let default_label = {
            let host = auth::hostname();
            let trimmed = host.trim();
            if trimmed.is_empty() || trimmed == "host" {
                "Kivio Host".to_owned()
            } else {
                trimmed.to_owned()
            }
        };
        let kivio_link = KivioLinkEngine::load(app_data_dir.clone(), default_label)
            .map_err(AuthError::Storage)?;
        Ok(Self {
            root,
            app_data_dir,
            auth: Mutex::new(auth),
            persist_lock: Mutex::new(()),
            config: Mutex::new(config),
            lifecycle: tokio::sync::Mutex::default(),
            runtime: Mutex::default(),
            events: broadcast::channel(256).0,
            kivio_link,
            ownership: Mutex::new(None),
            reused_daemon: Mutex::new(None),
            server_mode: Mutex::new("desktop"),
            peer_router: Mutex::new(None),
            hooks_router: Mutex::new(None),
            extension_rpc: Mutex::new(None),
        })
    }

    pub fn app_data_dir(&self) -> &Path {
        &self.app_data_dir
    }

    pub fn kivio_link(&self) -> &Arc<KivioLinkEngine> {
        &self.kivio_link
    }

    pub fn attach_ownership_guard(&self, guard: ServerOwnershipGuard, mode: &'static str) {
        *self.server_mode.lock() = mode;
        *self.ownership.lock() = Some(guard);
    }

    pub fn set_reused_daemon(&self, bootstrap: PrimaryLocalBootstrap) {
        *self.reused_daemon.lock() = Some(bootstrap);
    }

    pub fn is_reusing_daemon(&self) -> bool {
        self.reused_daemon.lock().is_some()
    }

    pub fn bound_addr(&self) -> Option<SocketAddr> {
        self.runtime.lock().bound_addr
    }

    pub fn is_running(&self) -> bool {
        self.runtime.lock().bound_addr.is_some()
    }

    pub fn should_auto_start(&self) -> bool {
        let config = self.config.lock();
        (config.enabled && config.auto_start) || self.kivio_link.connector().snapshot().enabled
    }

    #[allow(dead_code)]
    pub(crate) fn set_peer_router(&self, router: axum::Router) {
        *self.peer_router.lock() = Some(router);
    }

    pub(crate) fn peer_router(&self) -> Option<axum::Router> {
        self.peer_router.lock().clone()
    }

    #[allow(dead_code)]
    pub(crate) fn set_hooks_router(&self, router: axum::Router) {
        *self.hooks_router.lock() = Some(router);
    }

    pub(crate) fn hooks_router(&self) -> Option<axum::Router> {
        self.hooks_router.lock().clone()
    }

    #[allow(dead_code)]
    pub(crate) fn set_extension_rpc_handler(&self, handler: ExtensionRpcHandler) {
        *self.extension_rpc.lock() = Some(handler);
    }

    pub(crate) fn try_dispatch_extension_rpc(
        &self,
        app: &AppHandle,
        cmd: &str,
        args: &Value,
    ) -> Option<BoxRpcFuture> {
        let handler = self.extension_rpc.lock().clone()?;
        handler(app, cmd, args)
    }

    pub fn snapshot(&self, now: DateTime<Utc>) -> RemoteWebSnapshot {
        let config = self.config.lock().clone();
        let auth = self.auth.lock();
        let (bound_addr, last_error, active_ws_count, mut sessions) = {
            let runtime = self.runtime.lock();
            (
                runtime.bound_addr,
                runtime.last_error.clone(),
                runtime
                    .active_ws_sessions
                    .values()
                    .map(|device| device.count)
                    .sum(),
                auth.sessions(now, |id| runtime.active_ws_sessions.contains_key(&id)),
            )
        };
        let master_token_masked = auth.master_token_masked();
        drop(auth);

        let dpop_sessions = {
            let runtime = self.runtime.lock();
            self.kivio_link
                .auth()
                .dpop_sessions_snapshot(now.timestamp_millis(), |id| {
                    runtime.active_ws_sessions.contains_key(&id)
                })
        };
        if !dpop_sessions.is_empty() {
            sessions.extend(dpop_sessions);
            sessions.sort_by_key(|s| std::cmp::Reverse(s.last_seen_at));
        }

        let network = auth::detect_network_info(&config, bound_addr.map(|addr| addr.port()));
        RemoteWebSnapshot {
            config,
            running: bound_addr.is_some(),
            bound_addr: bound_addr.map(|addr| addr.to_string()),
            last_error,
            active_ws_count,
            master_token_masked,
            sessions,
            network,
        }
    }

    pub fn emit_snapshot(&self, app: &AppHandle) {
        let _ = self.publish_snapshot(app);
    }

    fn publish_snapshot(&self, app: &AppHandle) -> RemoteWebSnapshot {
        let snapshot = self.snapshot(Utc::now());
        let _ = app.emit(CHANGED_EVENT, &snapshot);
        snapshot
    }

    fn notify_changed(&self, app: Option<&AppHandle>) {
        if let Some(app) = app {
            self.publish_snapshot(app);
        }
    }

    pub async fn primary_local_info(&self) -> PrimaryLocalBootstrap {
        if let Some(reused) = self.reused_daemon.lock().clone() {
            return reused;
        }
        let bound = self.runtime.lock().bound_addr;
        let descriptor = self.kivio_link.descriptor_service().descriptor(bound).await;
        let port = bound.map_or(self.config.lock().port, |addr| addr.port());
        PrimaryLocalBootstrap {
            environment_id: descriptor.environment_id.clone(),
            label: descriptor.label.clone(),
            http_base_url: format!("http://127.0.0.1:{port}"),
            ws_base_url: format!("ws://127.0.0.1:{port}"),
            bearer_token: Some(self.kivio_link.auth().local_admin_token().to_owned()),
            reused_daemon: false,
            descriptor: Some(descriptor),
        }
    }

    /// Starts an internal loopback HTTP/WS listener on demand (e.g. when Desktop enables
    /// `Kivio Link` or requests `PrimaryLocal` info) without changing LAN exposure.
    pub async fn ensure_loopback_started(self: &Arc<Self>, app: &AppHandle) {
        if self.is_reusing_daemon() {
            return;
        }
        let _guard = self.lifecycle.lock().await;
        if self.runtime.lock().bound_addr.is_some() {
            return;
        }
        let mut cfg = self.config.lock().clone();
        cfg.enabled = true;
        if cfg.bind_mode != RemoteWebBindMode::Lan {
            cfg.port = 0;
        }
        self.reconcile_listener(app, &cfg).await;
    }

    /// Starts the gateway explicitly with `config` (used by headless `kivio up`).
    pub async fn start_with_override_config(
        self: &Arc<Self>,
        app: &AppHandle,
        config: RemoteWebConfig,
    ) -> Result<SocketAddr, String> {
        let app_for_kivio_link = app.clone();
        self.kivio_link
            .connector()
            .set_snapshot_listener(Arc::new(move |snap| {
                crate::kivio_link::commands::emit_kivio_link_snapshot(&app_for_kivio_link, &snap);
            }));
        let _guard = self.lifecycle.lock().await;
        *self.config.lock() = config.clone();
        self.reconcile_listener(app, &config).await;
        let runtime = self.runtime.lock();
        if let Some(addr) = runtime.bound_addr {
            Ok(addr)
        } else {
            Err(runtime
                .last_error
                .clone()
                .unwrap_or_else(|| "Failed to bind Remote Web listener".into()))
        }
    }

    async fn start(self: &Arc<Self>, app: &AppHandle) {
        if self.is_reusing_daemon() {
            return;
        }
        let _guard = self.lifecycle.lock().await;
        let mut config = self.config.lock().clone();
        if (config.enabled && config.auto_start) || self.kivio_link.connector().snapshot().enabled {
            if !config.enabled {
                config.enabled = true;
                config.bind_mode = RemoteWebBindMode::Loopback;
                config.port = 0;
            }
            self.reconcile_listener(app, &config).await;
            self.notify_changed(Some(app));
        }
    }

    async fn apply_config(
        self: &Arc<Self>,
        app: &AppHandle,
        config: RemoteWebConfig,
    ) -> Result<RemoteWebSnapshot, AuthError> {
        if self.is_reusing_daemon() {
            return Err(AuthError::Storage(
                "A local `kivio up` daemon currently owns this data directory".into(),
            ));
        }
        let _guard = self.lifecycle.lock().await;
        let root = self.root.clone();
        let config = tokio::task::spawn_blocking(move || auth::save_config(&root, config))
            .await
            .map_err(|error| AuthError::Storage(format!("Save Remote Web config: {error}")))??;
        *self.config.lock() = config.clone();
        self.reconcile_listener(app, &config).await;
        Ok(self.publish_snapshot(app))
    }

    async fn reconcile_listener(self: &Arc<Self>, app: &AppHandle, config: &RemoteWebConfig) {
        let addr = SocketAddr::from((config.bind_mode.address(), config.port));
        if config.enabled && config.port != 0 && self.runtime.lock().bound_addr == Some(addr) {
            return;
        }
        self.stop_listener().await;
        self.runtime.lock().last_error = None;
        if !config.enabled {
            return;
        }

        let result = async {
            let listener = TcpListener::bind(addr).await?;
            let bound_addr = listener.local_addr()?;
            let shutdown = CancellationToken::new();

            // Periodically record 5-minute uptime slots while the server is active.
            let uptime_dir = self.app_data_dir.clone();
            let uptime_cancel = shutdown.clone();
            tokio::spawn(async move {
                let mut ticker = tokio::time::interval(Duration::from_millis(SLOT_MILLIS as u64));
                loop {
                    tokio::select! {
                        _ = uptime_cancel.cancelled() => break,
                        _ = ticker.tick() => {
                            let dir = uptime_dir.clone();
                            let _ = tokio::task::spawn_blocking(move || {
                                let _ = save_uptime_slot(&dir, Utc::now().timestamp_millis());
                            }).await;
                        }
                    }
                }
            });

            if let Some(guard) = self.ownership.lock().as_ref() {
                let host_str = if bound_addr.ip().is_unspecified() {
                    Ipv4Addr::UNSPECIFIED.to_string()
                } else {
                    Ipv4Addr::LOCALHOST.to_string()
                };
                let mode = *self.server_mode.lock();
                let _ = guard.publish_runtime(
                    &host_str,
                    bound_addr.port(),
                    self.kivio_link.descriptor_service().environment_id(),
                    mode,
                );
            }

            let task = tokio::spawn(server::serve(
                listener,
                Arc::clone(self),
                backend::TauriRemoteBackend(app.clone()),
                server::debug_dist(),
                Some(app.clone()),
                shutdown.clone(),
            ));
            let mut runtime = self.runtime.lock();
            runtime.bound_addr = Some(bound_addr);
            runtime.listener = Some(RunningListener { shutdown, task });
            Ok::<_, std::io::Error>(())
        }
        .await;
        if let Err(error) = result {
            self.runtime.lock().last_error = Some(format!("Could not listen on {addr}: {error}"));
        }
    }

    async fn stop(&self, app: &AppHandle) {
        let _guard = self.lifecycle.lock().await;
        self.kivio_link.shutdown().await;
        self.stop_listener().await;
        let _ = self.ownership.lock().take();
        self.notify_changed(Some(app));
    }

    async fn stop_listener(&self) {
        let listener = {
            let mut runtime = self.runtime.lock();
            runtime.bound_addr = None;
            runtime.listener.take()
        };
        if let Some(RunningListener { shutdown, mut task }) = listener {
            shutdown.cancel();
            if tokio::time::timeout(Duration::from_secs(3), &mut task)
                .await
                .is_err()
            {
                task.abort();
                let _ = task.await;
            }
        }
    }

    fn observe_protocol(&self, event: &ChatProtocolEvent) {
        if self.events.receiver_count() > 0 {
            let _ = self.events.send(Arc::new(event.clone()));
        }
        self.kivio_link
            .connector()
            .observe_protocol_for_awareness(event);

        // Record sidebar/shell state transitions (skipping per-token stream deltas).
        let now_secs = Utc::now().timestamp();
        match event {
            ChatProtocolEvent::Run(env) => {
                let (event_type, is_subagent_created, patch_payload) = match &env.event {
                    ChatRunEvent::RunStarted { .. } => (
                        "conversation.run_started",
                        false,
                        json!({
                            "id": env.conversation_id,
                            "conversationId": env.conversation_id,
                            "runId": env.run_id,
                            "isRunning": true,
                            "status": "running",
                            "updatedAt": now_secs,
                        }),
                    ),
                    ChatRunEvent::RunCompleted { .. } => (
                        "conversation.run_completed",
                        false,
                        json!({
                            "id": env.conversation_id,
                            "conversationId": env.conversation_id,
                            "runId": env.run_id,
                            "isRunning": false,
                            "status": "idle",
                            "updatedAt": now_secs,
                        }),
                    ),
                    ChatRunEvent::RunFailed { .. } => (
                        "conversation.run_failed",
                        false,
                        json!({
                            "id": env.conversation_id,
                            "conversationId": env.conversation_id,
                            "runId": env.run_id,
                            "isRunning": false,
                            "status": "idle",
                            "updatedAt": now_secs,
                        }),
                    ),
                    ChatRunEvent::RunCancelled { .. } => (
                        "conversation.run_cancelled",
                        false,
                        json!({
                            "id": env.conversation_id,
                            "conversationId": env.conversation_id,
                            "runId": env.run_id,
                            "isRunning": false,
                            "status": "idle",
                            "updatedAt": now_secs,
                        }),
                    ),
                    ChatRunEvent::ToolApprovalRequested { .. } => (
                        "conversation.approval_requested",
                        false,
                        json!({
                            "id": env.conversation_id,
                            "conversationId": env.conversation_id,
                            "isRunning": true,
                            "status": "waiting_for_approval",
                            "updatedAt": now_secs,
                        }),
                    ),
                    ChatRunEvent::SessionConsentRequested => (
                        "conversation.consent_requested",
                        false,
                        json!({
                            "id": env.conversation_id,
                            "conversationId": env.conversation_id,
                            "isRunning": true,
                            "status": "waiting_for_approval",
                            "updatedAt": now_secs,
                        }),
                    ),
                    ChatRunEvent::UserPromptRequested { .. } => (
                        "conversation.input_requested",
                        false,
                        json!({
                            "id": env.conversation_id,
                            "conversationId": env.conversation_id,
                            "isRunning": true,
                            "status": "waiting_for_input",
                            "updatedAt": now_secs,
                        }),
                    ),
                    ChatRunEvent::SubagentUpdated { status, .. } => (
                        "conversation.subagent_updated",
                        status == "started" || status == "running",
                        json!({
                            "id": env.conversation_id,
                            "conversationId": env.conversation_id,
                            "updatedAt": now_secs,
                        }),
                    ),
                    _ => return,
                };
                let _ = self.kivio_link.shell().record_event(
                    ShellAggregateKind::Conversation,
                    &env.conversation_id,
                    event_type,
                    patch_payload,
                    false,
                    is_subagent_created,
                    false,
                );
            }
            ChatProtocolEvent::Conversation(env) => {
                let (event_type, is_subagent_transcript, patch_payload) = match &env.event {
                    ChatConversationEvent::TitleUpdated { title } => (
                        "conversation.title_updated",
                        false,
                        json!({
                            "id": env.conversation_id,
                            "conversationId": env.conversation_id,
                            "title": title,
                            "revision": env.revision,
                            "updatedAt": now_secs,
                        }),
                    ),
                    ChatConversationEvent::SubagentActivityAdded => (
                        "conversation.subagent_activity",
                        true,
                        json!({
                            "id": env.conversation_id,
                            "conversationId": env.conversation_id,
                            "revision": env.revision,
                            "updatedAt": now_secs,
                        }),
                    ),
                    ChatConversationEvent::GoalUpdated { .. } => (
                        "conversation.goal_updated",
                        false,
                        json!({
                            "id": env.conversation_id,
                            "conversationId": env.conversation_id,
                            "revision": env.revision,
                            "updatedAt": now_secs,
                        }),
                    ),
                    ChatConversationEvent::PlanUpdated { .. } => (
                        "conversation.plan_updated",
                        false,
                        json!({
                            "id": env.conversation_id,
                            "conversationId": env.conversation_id,
                            "revision": env.revision,
                            "updatedAt": now_secs,
                        }),
                    ),
                    ChatConversationEvent::TodoUpdated { .. } => (
                        "conversation.todo_updated",
                        false,
                        json!({
                            "id": env.conversation_id,
                            "conversationId": env.conversation_id,
                            "revision": env.revision,
                            "updatedAt": now_secs,
                        }),
                    ),
                    _ => return,
                };
                let _ = self.kivio_link.shell().record_event(
                    ShellAggregateKind::Conversation,
                    &env.conversation_id,
                    event_type,
                    patch_payload,
                    is_subagent_transcript,
                    false,
                    false,
                );
            }
        }
    }

    fn reveal_master_token(&self) -> String {
        self.auth.lock().reveal_master_token().to_owned()
    }

    pub fn resolve_single_dpop_thumbprint(&self) -> Result<String, String> {
        let now_ms = Utc::now().timestamp_millis();
        let runtime = self.runtime.lock();
        self.kivio_link
            .auth()
            .single_active_thumbprint(now_ms, |id| runtime.active_ws_sessions.contains_key(&id))
    }

    pub fn create_pairing(
        &self,
        preferred_base_url: Option<&str>,
    ) -> Result<RemoteWebPairingInfo, String> {
        self.create_pairing_with_binding(preferred_base_url, None)
    }

    pub fn create_pairing_with_binding(
        &self,
        preferred_base_url: Option<&str>,
        bound_thumbprint: Option<String>,
    ) -> Result<RemoteWebPairingInfo, String> {
        let now = Utc::now();
        let snapshot = self.snapshot(now);
        let base = match preferred_base_url {
            Some(base) => {
                let url =
                    url::Url::parse(base.trim()).map_err(|_| "Invalid Remote Web base URL")?;
                if !matches!(url.scheme(), "http" | "https")
                    || url.host().is_none()
                    || !url.username().is_empty()
                    || url.password().is_some()
                    || url.query().is_some()
                    || url.fragment().is_some()
                {
                    return Err("Use an HTTP or HTTPS URL for the Remote Web base URL".into());
                }
                if url.path() == "/" {
                    url.origin().ascii_serialization()
                } else {
                    format!(
                        "{}{}",
                        url.origin().ascii_serialization(),
                        url.path().trim_end_matches('/')
                    )
                }
            }
            None if snapshot.config.bind_mode == RemoteWebBindMode::Lan => snapshot
                .network
                .lan_urls
                .into_iter()
                .next()
                .unwrap_or(snapshot.network.local_url),
            None => snapshot.network.local_url,
        };

        if let Some(bound) = bound_thumbprint {
            let issued =
                self.kivio_link
                    .auth()
                    .issue_pairing_credential(&base, Some(bound), None, now)?;
            return Ok(RemoteWebPairingInfo {
                code: issued.code,
                expires_at: issued.expires_at,
                pairing_url: issued.pairing_url,
                qr_svg: issued.qr_svg,
                bound_thumbprint: issued.bound_thumbprint,
            });
        }

        self.auth
            .lock()
            .create_pairing(&base, now)
            .map_err(|error| error.to_string())
    }

    pub(super) fn consume_legacy_pairing_or_master(
        &self,
        credential: &str,
        now: DateTime<Utc>,
    ) -> bool {
        self.auth.lock().consume_pairing_or_master(credential, now)
    }

    pub fn disconnect_ws_session(&self, session: Uuid, reason: &'static str) {
        if let Some(device) = self.runtime.lock().active_ws_sessions.get(&session) {
            device.revoked.send_replace(Some(reason));
        }
    }

    fn verify_session_cookie(&self, raw_token: &str, ip: IpAddr) -> Option<Uuid> {
        let now = Utc::now();
        let (session_id, should_flush) = self
            .auth
            .lock()
            .verify_session_cookie_in_memory(raw_token, ip, now);
        if should_flush {
            if let Some(_io) = self.persist_lock.try_lock() {
                let snapshot = self.auth.lock().stored_snapshot();
                let _ = auth::persist_auth(&self.root, &snapshot);
            }
        }
        session_id
    }

    fn login(&self, credential: &str, label: &str, ip: IpAddr) -> Result<String, AuthError> {
        let _io = self.persist_lock.lock();
        let now = Utc::now();
        let prepared = self.auth.lock().prepare_login(credential, label, ip, now)?;
        auth::persist_auth(&self.root, &prepared.candidate)?;
        let mut auth = self.auth.lock();
        let (_, token) = auth.commit_login(prepared);
        // Login can also evict an older device at the session limit.
        let now_ms = now.timestamp_millis();
        for (id, device) in &self.runtime.lock().active_ws_sessions {
            if !auth.session_is_valid(*id, now)
                && !self.kivio_link.auth().session_is_valid(*id, now_ms)
            {
                device.revoked.send_replace(Some("session_expired"));
            }
        }
        Ok(token)
    }

    fn revoke_session(&self, session: Uuid) -> Result<(), AuthError> {
        let _ = self
            .kivio_link
            .auth()
            .revoke_dpop_session(session)
            .map_err(AuthError::Storage)?;
        let _io = self.persist_lock.lock();
        let candidate = self.auth.lock().prepare_revoke_session(session);
        if let Some(candidate) = candidate {
            auth::persist_auth(&self.root, &candidate)?;
            let mut auth = self.auth.lock();
            auth.commit_revoke_session(session);
        }
        self.disconnect_ws_session(session, "session_revoked");
        Ok(())
    }

    fn reset_master_token(&self) -> Result<(), AuthError> {
        let _io = self.persist_lock.lock();
        let candidate = self.auth.lock().prepare_reset_master_token();
        auth::persist_auth(&self.root, &candidate)?;
        let mut auth = self.auth.lock();
        auth.commit_reset_master_token(candidate);
        let now_ms = Utc::now().timestamp_millis();
        for (id, device) in &self.runtime.lock().active_ws_sessions {
            if !self.kivio_link.auth().session_is_valid(*id, now_ms) {
                device.revoked.send_replace(Some("master_token_reset"));
            }
        }
        Ok(())
    }

    fn register_connection(
        self: &Arc<Self>,
        session: Uuid,
        app: Option<AppHandle>,
    ) -> Option<Connection> {
        let revoked = {
            let now = Utc::now();
            let valid_cookie = self.auth.lock().session_is_valid(session, now);
            let valid_dpop = self
                .kivio_link
                .auth()
                .session_is_valid(session, now.timestamp_millis());
            if !valid_cookie && !valid_dpop {
                return None;
            }
            let mut runtime = self.runtime.lock();
            let device = runtime
                .active_ws_sessions
                .entry(session)
                .or_insert_with(|| ActiveDevice {
                    count: 0,
                    revoked: watch::channel(None).0,
                });
            device.count += 1;
            device.revoked.subscribe()
        };
        self.notify_changed(app.as_ref());
        Some(Connection {
            gateway: Arc::clone(self),
            app,
            session,
            revoked,
        })
    }
}

pub(crate) fn install(app: &AppHandle) {
    let gateway = Arc::clone(app.state::<Arc<RemoteWebGateway>>().inner());
    let app_for_kivio_link = app.clone();
    gateway
        .kivio_link()
        .connector()
        .set_snapshot_listener(Arc::new(move |snap| {
            crate::kivio_link::commands::emit_kivio_link_snapshot(&app_for_kivio_link, &snap);
        }));
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        gateway.start(&app).await;
    });
}

pub(crate) fn shutdown(app: &AppHandle) {
    if let Some(gateway) = app.try_state::<Arc<RemoteWebGateway>>() {
        tauri::async_runtime::block_on(gateway.stop(app));
    }
}

pub(crate) fn observe_protocol<R: tauri::Runtime>(app: &AppHandle<R>, event: &ChatProtocolEvent) {
    if let Some(gateway) = app.try_state::<Arc<RemoteWebGateway>>() {
        gateway.observe_protocol(event);
    }
}

fn build_shell_row_for_item(
    app: &AppHandle,
    item: &crate::chat::types::ConversationListItem,
    pinned_group_ids: &std::collections::HashSet<String>,
) -> crate::kivio_link::shell::ShellConversationRow {
    let parent_conversation_id = app
        .try_state::<crate::chat::orchestration_queue::OrchestrationQueue>()
        .and_then(|q| q.delegation_owners().get(&item.id).cloned());
    let is_subagent = parent_conversation_id.is_some();
    let is_running = app
        .try_state::<crate::state::AppState>()
        .is_some_and(|st| st.chat_runtime().has_active_reply(&item.id));
    let is_pinned = item.pinned || pinned_group_ids.contains(&item.id);
    let extra = serde_json::to_value(item).ok();
    crate::kivio_link::shell::ShellConversationRow {
        id: item.id.clone(),
        title: item.title.clone(),
        project_id: item.project_id.clone(),
        set_id: item.set_id.clone(),
        bot_id: item.bot_id.clone(),
        parent_conversation_id,
        is_subagent,
        is_running,
        is_pinned,
        unread: false,
        updated_at: item.updated_at,
        created_at: item.created_at,
        model: (!item.model.is_empty()).then(|| item.model.clone()),
        provider_id: (!item.provider_id.is_empty()).then(|| item.provider_id.clone()),
        extra,
    }
}

pub(crate) fn record_shell_conversation_upserted(
    app: &AppHandle,
    item: &crate::chat::types::ConversationListItem,
    is_created: bool,
) {
    let Some(gateway) = app.try_state::<Arc<RemoteWebGateway>>() else {
        return;
    };
    if item.archived {
        let _ = gateway.kivio_link().shell().record_event(
            ShellAggregateKind::Conversation,
            &item.id,
            "conversation.deleted",
            json!({ "id": item.id, "deleted": true }),
            false,
            false,
            true,
        );
        return;
    }
    let pinned_group_ids: std::collections::HashSet<String> =
        crate::chat::storage::load_conversation_pins(app)
            .unwrap_or_default()
            .into_values()
            .flatten()
            .map(|pin| pin.id)
            .collect();
    let row = build_shell_row_for_item(app, item, &pinned_group_ids);
    let is_subagent_created = is_created && row.is_subagent;
    if let Ok(payload) = serde_json::to_value(&row) {
        let _ = gateway.kivio_link().shell().record_event(
            ShellAggregateKind::Conversation,
            &row.id,
            if is_created {
                "conversation.created"
            } else {
                "conversation.updated"
            },
            payload,
            false,
            is_subagent_created,
            true,
        );
    }
}

pub(crate) fn record_shell_conversations_upserted(
    app: &AppHandle,
    items: &[crate::chat::types::ConversationListItem],
) {
    if items.is_empty() {
        return;
    }
    let Some(gateway) = app.try_state::<Arc<RemoteWebGateway>>() else {
        return;
    };
    let pinned_group_ids: std::collections::HashSet<String> =
        crate::chat::storage::load_conversation_pins(app)
            .unwrap_or_default()
            .into_values()
            .flatten()
            .map(|pin| pin.id)
            .collect();
    for item in items {
        if item.archived {
            let _ = gateway.kivio_link().shell().record_event(
                ShellAggregateKind::Conversation,
                &item.id,
                "conversation.deleted",
                json!({ "id": item.id, "deleted": true }),
                false,
                false,
                true,
            );
        } else {
            let row = build_shell_row_for_item(app, item, &pinned_group_ids);
            if let Ok(payload) = serde_json::to_value(&row) {
                let _ = gateway.kivio_link().shell().record_event(
                    ShellAggregateKind::Conversation,
                    &row.id,
                    "conversation.updated",
                    payload,
                    false,
                    false,
                    true,
                );
            }
        }
    }
}

pub(crate) fn record_shell_conversation_deleted(app: &AppHandle, conversation_id: &str) {
    if let Some(gateway) = app.try_state::<Arc<RemoteWebGateway>>() {
        let _ = gateway.kivio_link().shell().record_event(
            ShellAggregateKind::Conversation,
            conversation_id,
            "conversation.deleted",
            json!({ "id": conversation_id, "deleted": true }),
            false,
            false,
            true,
        );
    }
}

pub(crate) fn record_shell_conversation_pins_changed(app: &AppHandle, changed: &[(String, bool)]) {
    if changed.is_empty() {
        return;
    }
    if let Some(gateway) = app.try_state::<Arc<RemoteWebGateway>>() {
        for (cid, is_pinned) in changed {
            let _ = gateway.kivio_link().shell().record_event(
                ShellAggregateKind::Conversation,
                cid,
                "conversation.patched",
                json!({ "id": cid, "isPinned": is_pinned }),
                false,
                false,
                true,
            );
        }
    }
}

pub(crate) fn record_shell_project_upserted(
    app: &AppHandle,
    project: &crate::chat::types::ChatProject,
) {
    if let Some(gateway) = app.try_state::<Arc<RemoteWebGateway>>() {
        if let Ok(payload) = serde_json::to_value(project) {
            let _ = gateway.kivio_link().shell().record_event(
                ShellAggregateKind::Project,
                &project.id,
                "project.updated",
                payload,
                false,
                false,
                true,
            );
        }
    }
}

pub(crate) fn record_shell_projects_upserted(
    app: &AppHandle,
    projects: &[crate::chat::types::ChatProject],
) {
    for project in projects {
        record_shell_project_upserted(app, project);
    }
}

pub(crate) fn record_shell_project_deleted(app: &AppHandle, project_id: &str) {
    if let Some(gateway) = app.try_state::<Arc<RemoteWebGateway>>() {
        let _ = gateway.kivio_link().shell().record_event(
            ShellAggregateKind::Project,
            project_id,
            "project.deleted",
            json!({ "id": project_id, "deleted": true }),
            false,
            false,
            true,
        );
    }
}

pub(crate) fn record_shell_set_upserted(app: &AppHandle, set: &crate::chat::types::ChatSet) {
    if let Some(gateway) = app.try_state::<Arc<RemoteWebGateway>>() {
        if let Ok(payload) = serde_json::to_value(set) {
            let _ = gateway.kivio_link().shell().record_event(
                ShellAggregateKind::Set,
                &set.id,
                "set.updated",
                payload,
                false,
                false,
                true,
            );
        }
    }
}

pub(crate) fn record_shell_sets_upserted(app: &AppHandle, sets: &[crate::chat::types::ChatSet]) {
    for set in sets {
        record_shell_set_upserted(app, set);
    }
}

pub(crate) fn record_shell_set_deleted(app: &AppHandle, set_id: &str) {
    if let Some(gateway) = app.try_state::<Arc<RemoteWebGateway>>() {
        let _ = gateway.kivio_link().shell().record_event(
            ShellAggregateKind::Set,
            set_id,
            "set.deleted",
            json!({ "id": set_id, "deleted": true }),
            false,
            false,
            true,
        );
    }
}

pub(crate) fn record_shell_bots_snapshot<R: tauri::Runtime>(
    app: &AppHandle<R>,
    snapshot: &crate::bots::types::BotsSnapshot,
) {
    if let Some(gateway) = app.try_state::<Arc<RemoteWebGateway>>() {
        for summary in &snapshot.bots {
            if let Ok(payload) = serde_json::to_value(summary) {
                let _ = gateway.kivio_link().shell().record_event(
                    ShellAggregateKind::Bot,
                    &summary.bot.id,
                    "bot.updated",
                    payload,
                    false,
                    false,
                    true,
                );
            }
        }
    }
}

pub(crate) fn record_shell_bot_deleted(app: &AppHandle, bot_id: &str) {
    if let Some(gateway) = app.try_state::<Arc<RemoteWebGateway>>() {
        let _ = gateway.kivio_link().shell().record_event(
            ShellAggregateKind::Bot,
            bot_id,
            "bot.deleted",
            json!({ "id": bot_id, "deleted": true }),
            false,
            false,
            true,
        );
    }
}

#[cfg(test)]
mod multi_device_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{IpAddr, Ipv4Addr};

    #[test]
    fn snapshot_serializes_session_metadata_without_any_credentials() {
        let dir = tempfile::tempdir().unwrap();
        let gateway = RemoteWebGateway::load(dir.path().to_owned()).unwrap();
        let now = Utc::now();
        let (master, session_id, token) = {
            let mut auth = gateway.auth.lock();
            let master = auth.reveal_master_token().to_owned();
            let (session_id, token) = auth
                .verify_login(&master, "Phone", IpAddr::V4(Ipv4Addr::LOCALHOST), now)
                .unwrap();
            (master, session_id, token)
        };
        let snapshot = gateway.snapshot(now);
        let json = serde_json::to_string(&snapshot).unwrap();
        assert!(!json.contains(&master));
        assert!(!json.contains(&token));
        let fields: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(
            fields["masterTokenMasked"],
            format!("kv_****…{}", &master[master.len() - 4..])
        );
        assert_eq!(fields["sessions"][0]["sessionId"], session_id.to_string());
        assert_eq!(fields["sessions"][0]["deviceLabel"], "Phone");
        assert_eq!(fields["sessions"][0].as_object().unwrap().len(), 7);
        assert_eq!(fields["running"], false);
        assert_eq!(fields["config"]["bindMode"], "loopback");
    }

    #[test]
    fn snapshot_reports_bound_address_and_multiple_connections_per_device() {
        let dir = tempfile::tempdir().unwrap();
        let gateway = RemoteWebGateway::load(dir.path().to_owned()).unwrap();
        let now = Utc::now();
        let session_id = {
            let mut auth = gateway.auth.lock();
            let master = auth.reveal_master_token().to_owned();
            auth.verify_login(&master, "Laptop", IpAddr::V4(Ipv4Addr::LOCALHOST), now)
                .unwrap()
                .0
        };
        {
            let mut runtime = gateway.runtime.lock();
            runtime.bound_addr = Some("127.0.0.1:4800".parse().unwrap());
            let (revoked, _) = watch::channel(None);
            runtime
                .active_ws_sessions
                .insert(session_id, ActiveDevice { count: 2, revoked });
        }
        let snapshot = gateway.snapshot(now);
        assert!(snapshot.running);
        assert_eq!(snapshot.bound_addr.as_deref(), Some("127.0.0.1:4800"));
        assert_eq!(snapshot.active_ws_count, 2);
        assert!(snapshot.sessions[0].online);
        assert_eq!(snapshot.network.local_url, "http://127.0.0.1:4800");
    }
}
