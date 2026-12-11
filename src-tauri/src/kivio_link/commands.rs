//! Desktop Tauri IPC & Host RPC commands for Multi-Device Runtime & Kivio Link.

use std::path::PathBuf;
use std::sync::Arc;

use chrono::Utc;
use tauri::{AppHandle, Emitter, Manager, State};

use crate::remote_web::RemoteWebGateway;

use super::assets::SignedAssetUrlResult;
use super::environment::{sample_host_resources, HostResourcesSnapshot};
use super::ownership::PrimaryLocalBootstrap;
use super::ssh_and_preview::{
    DesktopSshEnvironmentConnection, DesktopSshEnvironmentTarget, PreviewTunnelInfo,
    RemotePreviewDialConfig,
};
use super::storage::{client_store_read, client_store_write};
use super::tunnel::{KivioLinkHostSnapshot, KivioLinkHostUpdateInput};

pub const KIVIO_LINK_CHANGED_EVENT: &str = "kivio-link-changed";
pub const KIVIO_LINK_HOST_CHANGED_EVENT: &str = "kivio-link-host-changed";

pub(crate) fn emit_kivio_link_snapshot(app: &AppHandle, snap: &KivioLinkHostSnapshot) {
    let _ = app.emit(KIVIO_LINK_CHANGED_EVENT, snap);
    let _ = app.emit(KIVIO_LINK_HOST_CHANGED_EVENT, snap);
}

fn resolve_app_data_dir(app: &AppHandle) -> Result<PathBuf, String> {
    app.path()
        .app_data_dir()
        .map_err(|e| format!("app_data_dir unavailable: {e}"))
}

#[tauri::command]
pub fn kivio_client_store_read(app: AppHandle, key: String) -> Result<Option<String>, String> {
    let dir = resolve_app_data_dir(&app)?;
    client_store_read(&dir, &key)
}

#[tauri::command]
pub fn kivio_client_store_write(
    app: AppHandle,
    key: String,
    value: Option<String>,
) -> Result<(), String> {
    let dir = resolve_app_data_dir(&app)?;
    client_store_write(&dir, &key, value.as_deref())
}

#[tauri::command]
pub async fn kivio_primary_local_info(
    app: AppHandle,
    gateway: State<'_, Arc<RemoteWebGateway>>,
) -> Result<PrimaryLocalBootstrap, String> {
    if !gateway.is_reusing_daemon() && !gateway.is_running() {
        gateway.ensure_loopback_started(&app).await;
    }
    Ok(gateway.primary_local_info().await)
}

#[tauri::command]
pub fn kivio_link_host_snapshot(
    gateway: State<'_, Arc<RemoteWebGateway>>,
) -> Result<KivioLinkHostSnapshot, String> {
    Ok(gateway.kivio_link().connector().snapshot())
}

#[tauri::command]
pub async fn kivio_link_host_update(
    app: AppHandle,
    gateway: State<'_, Arc<RemoteWebGateway>>,
    config: KivioLinkHostUpdateInput,
) -> Result<KivioLinkHostSnapshot, String> {
    // Ensure local router is attached (and listener reconciled if enabled)
    if config.enabled == Some(true) && !gateway.is_running() {
        gateway.ensure_loopback_started(&app).await;
    }
    let snap = gateway
        .kivio_link()
        .connector()
        .update_host_config(config)
        .await?;
    emit_kivio_link_snapshot(&app, &snap);
    Ok(snap)
}

#[tauri::command]
pub fn kivio_link_approve_device(
    app: AppHandle,
    gateway: State<'_, Arc<RemoteWebGateway>>,
    thumbprint_or_code: String,
) -> Result<KivioLinkHostSnapshot, String> {
    let _ = gateway
        .kivio_link()
        .auth()
        .approve_connect_device(&thumbprint_or_code)?;
    let snap = gateway.kivio_link().connector().snapshot();
    emit_kivio_link_snapshot(&app, &snap);
    Ok(snap)
}

#[tauri::command]
pub fn kivio_link_revoke_device(
    app: AppHandle,
    gateway: State<'_, Arc<RemoteWebGateway>>,
    thumbprint: String,
) -> Result<KivioLinkHostSnapshot, String> {
    let revoked_sessions = gateway.kivio_link().auth().revoke_connect_device(&thumbprint)?;
    for sid in revoked_sessions {
        gateway.disconnect_ws_session(sid, "device_revoked");
    }
    let snap = gateway.kivio_link().connector().snapshot();
    emit_kivio_link_snapshot(&app, &snap);
    gateway.emit_snapshot(&app);
    Ok(snap)
}

#[tauri::command]
pub async fn kivio_ssh_environments_list(
    gateway: State<'_, Arc<RemoteWebGateway>>,
) -> Result<Vec<DesktopSshEnvironmentConnection>, String> {
    Ok(gateway.kivio_link().ssh().list().await)
}

#[tauri::command]
pub async fn kivio_ssh_environment_connect(
    gateway: State<'_, Arc<RemoteWebGateway>>,
    target: DesktopSshEnvironmentTarget,
) -> Result<DesktopSshEnvironmentConnection, String> {
    gateway.kivio_link().ssh().connect(target).await
}

#[tauri::command]
pub async fn kivio_ssh_environment_disconnect(
    gateway: State<'_, Arc<RemoteWebGateway>>,
    connection_id: String,
) -> Result<bool, String> {
    Ok(gateway.kivio_link().ssh().disconnect(&connection_id).await)
}

#[tauri::command]
pub fn kivio_preview_tunnels_list(
    gateway: State<'_, Arc<RemoteWebGateway>>,
) -> Result<Vec<PreviewTunnelInfo>, String> {
    Ok(gateway.kivio_link().preview().list())
}

#[allow(clippy::too_many_arguments)]
#[tauri::command]
pub async fn kivio_preview_tunnel_open(
    gateway: State<'_, Arc<RemoteWebGateway>>,
    environment_id: String,
    remote_port: Option<u16>,
    local_port: Option<u16>,
    mode: Option<String>,
    preview_ws_url: Option<String>,
    bearer_token: Option<String>,
    dpop_token: Option<String>,
) -> Result<PreviewTunnelInfo, String> {
    let ws_url = match preview_ws_url.filter(|u| !u.trim().is_empty()) {
        Some(url) => url,
        None => {
            // Try matching an active Desktop SSH tunnel for `environment_id`!
            let ssh_list = gateway.kivio_link().ssh().list().await;
            if let Some(ssh_conn) = ssh_list
                .into_iter()
                .find(|c| c.environment_id == environment_id)
            {
                format!(
                    "{}/api/v1/preview/tunnel",
                    ssh_conn.ws_base_url.trim_end_matches('/')
                )
            } else {
                return Err("previewWsUrl is required for non-SSH remote environment preview tunnel".into());
            }
        }
    };
    let dial = RemotePreviewDialConfig {
        preview_ws_url: ws_url,
        bearer_token,
        dpop_token,
        cookie: None,
    };
    let use_socks5 = mode.as_deref() == Some("socks5") || remote_port.is_none();
    if use_socks5 {
        gateway
            .kivio_link()
            .preview()
            .open_socks5_tunnel(environment_id, local_port, dial)
            .await
    } else {
        gateway
            .kivio_link()
            .preview()
            .open_port_forward(
                environment_id,
                remote_port.unwrap_or(3000),
                local_port,
                dial,
            )
            .await
    }
}

#[tauri::command]
pub async fn kivio_preview_tunnel_close(
    gateway: State<'_, Arc<RemoteWebGateway>>,
    tunnel_id: String,
) -> Result<bool, String> {
    Ok(gateway.kivio_link().preview().close(&tunnel_id).await)
}

#[tauri::command]
pub fn host_resources_snapshot() -> HostResourcesSnapshot {
    sample_host_resources()
}

#[tauri::command]
pub fn remote_sign_asset_url(
    app: AppHandle,
    gateway: State<'_, Arc<RemoteWebGateway>>,
    path: String,
    download: Option<bool>,
) -> Result<SignedAssetUrlResult, String> {
    let workspace_roots: Vec<PathBuf> = crate::chat::storage::get_projects(&app)
        .unwrap_or_default()
        .into_iter()
        .filter_map(|p| p.root_path)
        .filter(|p| !p.trim().is_empty())
        .map(PathBuf::from)
        .collect();
    gateway.kivio_link().sign_asset_url(
        &path,
        &workspace_roots,
        download.unwrap_or(false),
        Utc::now().timestamp_millis(),
    )
}
