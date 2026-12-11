pub mod auth;
mod backend;
pub(crate) mod commands;
mod server;
pub mod types;

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Utc};
use parking_lot::Mutex;
use tauri::{AppHandle, Emitter, Manager};
use tokio::net::TcpListener;
use tokio::sync::{broadcast, watch};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::chat::protocol::ChatProtocolEvent;

use self::auth::{AuthError, AuthStore};
use self::types::{RemoteWebBindMode, RemoteWebConfig, RemoteWebPairingInfo, RemoteWebSnapshot};

const CHANGED_EVENT: &str = "remote-web-changed";

/// Owns remote access configuration, credentials, and listener state.
pub struct RemoteWebGateway {
    root: PathBuf,
    auth: Mutex<AuthStore>,
    /// Serializes durable `auth.json` writes so `auth` is never held across `fsync`.
    persist_lock: Mutex<()>,
    config: Mutex<RemoteWebConfig>,
    lifecycle: tokio::sync::Mutex<()>,
    runtime: Mutex<GatewayRuntime>,
    events: broadcast::Sender<Arc<ChatProtocolEvent>>,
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

impl RemoteWebGateway {
    /// In production, pass the `remote_web` directory under the application's data dir.
    pub fn load(root: PathBuf) -> Result<Self, AuthError> {
        let (auth, config) = AuthStore::load_or_init(&root)?;
        Ok(Self {
            root,
            auth: Mutex::new(auth),
            persist_lock: Mutex::new(()),
            config: Mutex::new(config),
            lifecycle: tokio::sync::Mutex::default(),
            runtime: Mutex::default(),
            events: broadcast::channel(256).0,
        })
    }

    pub fn is_running(&self) -> bool {
        self.runtime.lock().bound_addr.is_some()
    }

    pub fn should_auto_start(&self) -> bool {
        let config = self.config.lock();
        config.enabled && config.auto_start
    }

    pub fn snapshot(&self, now: DateTime<Utc>) -> RemoteWebSnapshot {
        let config = self.config.lock().clone();
        let auth = self.auth.lock();
        let (bound_addr, last_error, active_ws_count, sessions) = {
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

    async fn start(self: &Arc<Self>, app: &AppHandle) {
        let _guard = self.lifecycle.lock().await;
        let config = self.config.lock().clone();
        if config.enabled && config.auto_start {
            self.reconcile_listener(app, &config).await;
            self.notify_changed(Some(app));
        }
    }

    async fn apply_config(
        self: &Arc<Self>,
        app: &AppHandle,
        config: RemoteWebConfig,
    ) -> Result<RemoteWebSnapshot, AuthError> {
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
        if config.enabled && self.runtime.lock().bound_addr == Some(addr) {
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
        self.stop_listener().await;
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
    }

    fn reveal_master_token(&self) -> String {
        self.auth.lock().reveal_master_token().to_owned()
    }

    fn create_pairing(
        &self,
        preferred_base_url: Option<&str>,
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
                    || url.path() != "/"
                    || url.query().is_some()
                    || url.fragment().is_some()
                {
                    return Err("Use an HTTP or HTTPS origin for the Remote Web base URL".into());
                }
                url.origin().ascii_serialization()
            }
            None if snapshot.config.bind_mode == RemoteWebBindMode::Lan => snapshot
                .network
                .lan_urls
                .into_iter()
                .next()
                .unwrap_or(snapshot.network.local_url),
            None => snapshot.network.local_url,
        };
        self.auth
            .lock()
            .create_pairing(&base, now)
            .map_err(|error| error.to_string())
    }

    fn verify_session_cookie(&self, raw_token: &str, ip: IpAddr) -> Option<Uuid> {
        let now = Utc::now();
        let (session_id, should_flush) =
            self.auth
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
        let prepared = self
            .auth
            .lock()
            .prepare_login(credential, label, ip, now)?;
        auth::persist_auth(&self.root, &prepared.candidate)?;
        let mut auth = self.auth.lock();
        let (_, token) = auth.commit_login(prepared);
        // Login can also evict an older device at the session limit.
        for (id, device) in &self.runtime.lock().active_ws_sessions {
            if !auth.session_is_valid(*id, now) {
                device.revoked.send_replace(Some("session_expired"));
            }
        }
        Ok(token)
    }

    fn revoke_session(&self, session: Uuid) -> Result<(), AuthError> {
        let _io = self.persist_lock.lock();
        let candidate = self.auth.lock().prepare_revoke_session(session);
        if let Some(candidate) = candidate {
            auth::persist_auth(&self.root, &candidate)?;
            let mut auth = self.auth.lock();
            auth.commit_revoke_session(session);
            if let Some(device) = self.runtime.lock().active_ws_sessions.get(&session) {
                device.revoked.send_replace(Some("session_revoked"));
            }
        } else if let Some(device) = self.runtime.lock().active_ws_sessions.get(&session) {
            device.revoked.send_replace(Some("session_revoked"));
        }
        Ok(())
    }

    fn reset_master_token(&self) -> Result<(), AuthError> {
        let _io = self.persist_lock.lock();
        let candidate = self.auth.lock().prepare_reset_master_token();
        auth::persist_auth(&self.root, &candidate)?;
        let mut auth = self.auth.lock();
        auth.commit_reset_master_token(candidate);
        for device in self.runtime.lock().active_ws_sessions.values() {
            device.revoked.send_replace(Some("master_token_reset"));
        }
        Ok(())
    }

    fn register_connection(
        self: &Arc<Self>,
        session: Uuid,
        app: Option<AppHandle>,
    ) -> Option<Connection> {
        let revoked = {
            let auth = self.auth.lock();
            if !auth.session_is_valid(session, Utc::now()) {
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
