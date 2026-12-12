//! Multi-Device Host Engine & `Kivio Link` Zero-Trust Edge Subsystem.
//!
//! All private keys, DPoP device trust records, session hashes, signed asset secrets,
//! and client stores reside strictly in `<appDataDir>/kivio_link/` with `0700` directory
//! and `0600` atomic `temp + fsync + rename` JSON files (never system credential stores).

pub mod assets;
pub mod auth;
pub mod cli;
pub mod commands;
pub mod crypto;
pub mod environment;
pub mod ownership;
pub mod shell;
pub mod ssh_and_preview;
pub mod storage;
pub mod tunnel;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use self::assets::{
    issue_signed_asset_url, resolve_signed_asset, resolve_signed_preview, AssetSigner,
    ResolvedSignedAsset, SignedAssetUrlResult,
};
use self::auth::EnvironmentAuthStore;
use self::environment::EnvironmentDescriptorService;
use self::shell::ShellStateStore;
use self::ssh_and_preview::{PreviewTunnelManager, SshEnvironmentManager};
use self::tunnel::KivioLinkHostConnector;

/// Encapsulates all multi-device host & desktop remote runtime services behind narrow methods.
pub struct KivioLinkEngine {
    app_data_dir: PathBuf,
    descriptor: Arc<EnvironmentDescriptorService>,
    auth: Arc<EnvironmentAuthStore>,
    asset_signer: AssetSigner,
    shell: Arc<ShellStateStore>,
    connector: Arc<KivioLinkHostConnector>,
    ssh: SshEnvironmentManager,
    preview: PreviewTunnelManager,
}

impl KivioLinkEngine {
    pub fn load(app_data_dir: PathBuf, default_label: String) -> Result<Arc<Self>, String> {
        let descriptor = Arc::new(EnvironmentDescriptorService::new(
            app_data_dir.clone(),
            default_label,
        )?);
        let auth = Arc::new(EnvironmentAuthStore::load_or_init(&app_data_dir)?);
        let asset_signer = AssetSigner::load_or_init(&app_data_dir)?;
        let shell = Arc::new(ShellStateStore::open(&app_data_dir)?);
        let connector = KivioLinkHostConnector::load(
            app_data_dir.clone(),
            Arc::clone(&descriptor),
            Arc::clone(&auth),
        )?;

        Ok(Arc::new(Self {
            app_data_dir,
            descriptor,
            auth,
            asset_signer,
            shell,
            connector,
            ssh: SshEnvironmentManager::default(),
            preview: PreviewTunnelManager::default(),
        }))
    }

    pub fn app_data_dir(&self) -> &Path {
        &self.app_data_dir
    }

    pub fn descriptor_service(&self) -> &Arc<EnvironmentDescriptorService> {
        &self.descriptor
    }

    pub fn auth(&self) -> &Arc<EnvironmentAuthStore> {
        &self.auth
    }

    pub fn shell(&self) -> &Arc<ShellStateStore> {
        &self.shell
    }

    pub fn connector(&self) -> &Arc<KivioLinkHostConnector> {
        &self.connector
    }

    pub fn ssh(&self) -> &SshEnvironmentManager {
        &self.ssh
    }

    pub fn preview(&self) -> &PreviewTunnelManager {
        &self.preview
    }

    pub fn sign_asset_url(
        &self,
        requested_path: &str,
        allowed_workspace_roots: &[PathBuf],
        download: bool,
        now_ms: i64,
    ) -> Result<SignedAssetUrlResult, String> {
        issue_signed_asset_url(
            &self.asset_signer,
            &self.app_data_dir,
            requested_path,
            allowed_workspace_roots,
            download,
            now_ms,
        )
    }

    pub fn resolve_asset(
        &self,
        allowed_workspace_roots: &[PathBuf],
        token: &str,
        tail_path: Option<&str>,
        now_ms: i64,
    ) -> Option<ResolvedSignedAsset> {
        resolve_signed_asset(
            &self.asset_signer,
            &self.app_data_dir,
            allowed_workspace_roots,
            token,
            tail_path,
            now_ms,
        )
    }

    pub fn resolve_preview(&self, token: &str, now_ms: i64) -> Option<String> {
        resolve_signed_preview(&self.asset_signer, token, now_ms)
    }

    pub async fn shutdown(&self) {
        self.connector.shutdown();
        self.preview.shutdown_all();
        self.ssh.shutdown_all().await;
    }
}
