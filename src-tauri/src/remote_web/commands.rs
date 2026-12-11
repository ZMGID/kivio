use std::sync::Arc;

use chrono::Utc;
use tauri::{AppHandle, State};
use uuid::Uuid;

use super::types::{RemoteWebConfig, RemoteWebPairingInfo, RemoteWebSnapshot};
use super::RemoteWebGateway;

#[tauri::command]
pub(crate) fn remote_web_snapshot(
    gateway: State<'_, Arc<RemoteWebGateway>>,
) -> Result<RemoteWebSnapshot, String> {
    Ok(gateway.snapshot(Utc::now()))
}

#[tauri::command]
pub(crate) async fn remote_web_update_config(
    app: AppHandle,
    gateway: State<'_, Arc<RemoteWebGateway>>,
    config: RemoteWebConfig,
) -> Result<RemoteWebSnapshot, String> {
    gateway
        .apply_config(&app, config)
        .await
        .map_err(|error| error.to_string())
}

#[tauri::command]
pub(crate) fn remote_web_create_pairing(
    gateway: State<'_, Arc<RemoteWebGateway>>,
    preferred_base_url: Option<String>,
    bind_to_session_key: Option<bool>,
    bound_thumbprint: Option<String>,
) -> Result<RemoteWebPairingInfo, String> {
    let bind = if bound_thumbprint.is_some() {
        bound_thumbprint
    } else if bind_to_session_key == Some(true) {
        Some(gateway.resolve_single_dpop_thumbprint()?)
    } else {
        None
    };
    gateway.create_pairing_with_binding(preferred_base_url.as_deref(), bind)
}

#[tauri::command]
pub(crate) fn remote_web_reveal_master_token(
    gateway: State<'_, Arc<RemoteWebGateway>>,
) -> Result<String, String> {
    Ok(gateway.reveal_master_token())
}

#[tauri::command]
pub(crate) fn remote_web_revoke_session(
    app: AppHandle,
    gateway: State<'_, Arc<RemoteWebGateway>>,
    session_id: Uuid,
) -> Result<RemoteWebSnapshot, String> {
    gateway
        .revoke_session(session_id)
        .map_err(|error| error.to_string())?;
    Ok(gateway.publish_snapshot(&app))
}

#[tauri::command]
pub(crate) fn remote_web_reset_master_token(
    app: AppHandle,
    gateway: State<'_, Arc<RemoteWebGateway>>,
) -> Result<RemoteWebSnapshot, String> {
    gateway
        .reset_master_token()
        .map_err(|error| error.to_string())?;
    Ok(gateway.publish_snapshot(&app))
}
