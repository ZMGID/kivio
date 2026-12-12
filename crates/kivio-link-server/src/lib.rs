pub mod config;
pub mod console;
pub mod crypto;
pub mod db;
pub mod error;
pub mod routes;
pub mod signer;
pub mod tunnel_hub;

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;
use tokio::net::TcpListener;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

pub use config::{PublicUrlConfig, ServerConfig};
pub use db::LinkDatabase;
pub use routes::{build_router, AppState};
pub use signer::CloudMintSigner;
pub use tunnel_hub::TunnelHub;

pub struct RunningLinkServer {
    pub local_addr: SocketAddr,
    pub state: Arc<AppState>,
    shutdown_tx: Option<oneshot::Sender<()>>,
    reaper_handle: JoinHandle<()>,
    server_handle: JoinHandle<Result<(), std::io::Error>>,
}

impl RunningLinkServer {
    pub async fn shutdown(mut self) {
        self.reaper_handle.abort();
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
        let _ = self.server_handle.await;
    }
}

/// Initializes SQLite WAL + private `0700`/`0600` Ed25519 `CloudMintSigner`, binds the TCP listener,
/// starts the background 5-minute idle tunnel reaper & replay window pruner, and serves Axum HTTP/WS.
pub async fn start_server(config: ServerConfig) -> Result<RunningLinkServer, String> {
    let signer = CloudMintSigner::load_or_generate(&config.signing_key_path)?;
    let db = LinkDatabase::open(&config.db_path)?;
    let state = AppState::new(config.clone(), signer, db);
    let app = build_router(Arc::clone(&state));

    let listener = TcpListener::bind(config.bind_addr)
        .await
        .map_err(|e| format!("bind {}: {e}", config.bind_addr))?;
    let local_addr = listener
        .local_addr()
        .map_err(|e| format!("read local_addr: {e}"))?;

    let reaper_state = Arc::clone(&state);
    let sweep_ms = config.reap_sweep_interval_ms.max(25);
    let idle_grace = config.idle_reap_grace_secs;
    let never_grace = config.never_connected_reap_grace_secs;
    let reaper_handle = tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_millis(sweep_ms));
        loop {
            interval.tick().await;
            let now = crate::crypto::now_epoch_secs();
            let _ = reaper_state
                .db
                .reap_idle_tunnels(now, idle_grace, never_grace);
            let _ = reaper_state.db.prune_expired_proofs(now);
            let _ = reaper_state.db.prune_expired_webhooks(now);
            let _ = reaper_state.db.prune_expired_oauth_ephemerals(now);
        }
    });

    let (shutdown_tx, shutdown_rx) = oneshot::channel::<()>();
    let server_handle = tokio::spawn(async move {
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .with_graceful_shutdown(async move {
            let _ = shutdown_rx.await;
        })
        .await
    });

    Ok(RunningLinkServer {
        local_addr,
        state,
        shutdown_tx: Some(shutdown_tx),
        reaper_handle,
        server_handle,
    })
}
