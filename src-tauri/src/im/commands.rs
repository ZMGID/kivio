//! Tauri IPC command adapters for the IM Gateway.

use tauri::{AppHandle, Manager, State};

use crate::state::AppState;

use super::adapters::{feishu, qq, wechat};
use super::types::{
    ImChannelCreateInput, ImChannelSecrets, ImChannelSummary, ImChannelUpdateInput, ImPlatform,
    ImPlatformOptions, ImQrPollResult, ImQrStartResult, ImSnapshot, ImTestResult,
};
use super::{ImGateway, QrPendingSession};

#[tauri::command]
pub fn im_snapshot(app: AppHandle, gateway: State<'_, ImGateway>) -> Result<ImSnapshot, String> {
    gateway.snapshot(&app)
}

#[tauri::command]
pub fn im_create_channel(
    app: AppHandle,
    gateway: State<'_, ImGateway>,
    input: ImChannelCreateInput,
) -> Result<ImChannelSummary, String> {
    gateway.create_channel(&app, input)
}

#[tauri::command]
pub fn im_update_channel(
    app: AppHandle,
    gateway: State<'_, ImGateway>,
    id: String,
    patch: ImChannelUpdateInput,
) -> Result<ImChannelSummary, String> {
    gateway.update_channel(&app, &id, patch)
}

#[tauri::command]
pub fn im_delete_channel(
    app: AppHandle,
    gateway: State<'_, ImGateway>,
    id: String,
) -> Result<(), String> {
    gateway.delete_channel(&app, &id)
}

#[tauri::command]
pub fn im_reconnect_channel(
    app: AppHandle,
    gateway: State<'_, ImGateway>,
    id: String,
) -> Result<ImSnapshot, String> {
    gateway.reconcile_channel(&app, &id);
    gateway.snapshot(&app)
}

#[tauri::command]
pub async fn im_test_channel(
    app: AppHandle,
    gateway: State<'_, ImGateway>,
    channel_id: Option<String>,
    platform: ImPlatform,
    secrets: Option<ImChannelSecrets>,
    platform_options: Option<ImPlatformOptions>,
) -> Result<ImTestResult, String> {
    Ok(gateway
        .test_channel(
            &app,
            channel_id.as_deref(),
            platform,
            secrets,
            platform_options,
        )
        .await)
}

#[tauri::command]
pub async fn im_approve_pairing(
    app: AppHandle,
    gateway: State<'_, ImGateway>,
    code: String,
) -> Result<ImSnapshot, String> {
    gateway.approve_pairing(&app, &code).await
}

#[tauri::command]
pub fn im_reject_pairing(
    app: AppHandle,
    gateway: State<'_, ImGateway>,
    code: String,
) -> Result<ImSnapshot, String> {
    gateway.reject_pairing(&app, &code)
}

#[tauri::command]
pub fn im_remove_allowed_sender(
    app: AppHandle,
    gateway: State<'_, ImGateway>,
    channel_id: String,
    sender_id: String,
) -> Result<ImSnapshot, String> {
    gateway
        .store
        .remove_allowed_sender(&channel_id, &sender_id)?;
    gateway.publish_snapshot(&app)
}

#[tauri::command]
pub async fn im_start_wechat_qr(
    app: AppHandle,
    gateway: State<'_, ImGateway>,
    platform_options: Option<ImPlatformOptions>,
) -> Result<ImQrStartResult, String> {
    let http = app.state::<AppState>().http();
    let opts = platform_options.unwrap_or_default();
    let (result, token) = wechat::start_qr_login(&http, &opts).await?;
    gateway.put_qr_session(
        result.session_id.clone(),
        QrPendingSession::Wechat {
            qrcode_token: token,
            options: opts,
            expires_at: super::store::now_secs() + result.expires_in_secs as i64,
        },
    );
    Ok(result)
}

#[tauri::command]
pub async fn im_poll_wechat_qr(
    app: AppHandle,
    gateway: State<'_, ImGateway>,
    session_id: String,
) -> Result<ImQrPollResult, String> {
    let Some(QrPendingSession::Wechat {
        qrcode_token,
        options,
        ..
    }) = gateway.get_qr_session(&session_id)
    else {
        return Ok(ImQrPollResult {
            status: "expired".into(),
            message: Some("二维码会话已失效，请重新生成".into()),
            secrets: None,
            platform_options: None,
            suggested_name: None,
        });
    };
    let http = app.state::<AppState>().http();
    let res = wechat::poll_qr_login(&http, &options, &qrcode_token).await;
    if matches!(res.status.as_str(), "confirmed" | "expired") {
        gateway.remove_qr_session(&session_id);
    }
    Ok(res)
}

#[tauri::command]
pub async fn im_start_feishu_qr(
    app: AppHandle,
    gateway: State<'_, ImGateway>,
    platform_options: Option<ImPlatformOptions>,
) -> Result<ImQrStartResult, String> {
    let http = app.state::<AppState>().http();
    let opts = platform_options.unwrap_or_default();
    let (result, device_code) = feishu::start_qr_registration(&http, &opts).await?;
    gateway.put_qr_session(
        result.session_id.clone(),
        QrPendingSession::Feishu {
            device_code,
            options: opts,
            expires_at: super::store::now_secs() + result.expires_in_secs as i64,
        },
    );
    Ok(result)
}

#[tauri::command]
pub async fn im_poll_feishu_qr(
    app: AppHandle,
    gateway: State<'_, ImGateway>,
    session_id: String,
) -> Result<ImQrPollResult, String> {
    let Some(QrPendingSession::Feishu {
        device_code,
        options,
        ..
    }) = gateway.get_qr_session(&session_id)
    else {
        return Ok(ImQrPollResult {
            status: "expired".into(),
            message: Some("飞书扫码注册会话已失效，请重新生成".into()),
            secrets: None,
            platform_options: None,
            suggested_name: None,
        });
    };
    let http = app.state::<AppState>().http();
    let res = feishu::poll_qr_registration(&http, &options, &device_code).await;
    if matches!(res.status.as_str(), "confirmed" | "expired") {
        gateway.remove_qr_session(&session_id);
    }
    Ok(res)
}

#[tauri::command]
pub async fn im_start_qq_qr(
    app: AppHandle,
    gateway: State<'_, ImGateway>,
) -> Result<ImQrStartResult, String> {
    let http = app.state::<AppState>().http();
    let (result, task_id, key_b64) = qq::start_qr_bind(&http).await?;
    gateway.put_qr_session(
        result.session_id.clone(),
        QrPendingSession::Qq {
            task_id,
            key_b64,
            expires_at: super::store::now_secs() + result.expires_in_secs as i64,
        },
    );
    Ok(result)
}

#[tauri::command]
pub async fn im_poll_qq_qr(
    app: AppHandle,
    gateway: State<'_, ImGateway>,
    session_id: String,
) -> Result<ImQrPollResult, String> {
    let Some(QrPendingSession::Qq {
        task_id, key_b64, ..
    }) = gateway.get_qr_session(&session_id)
    else {
        return Ok(ImQrPollResult {
            status: "expired".into(),
            message: Some("QQ 扫码绑定会话已失效，请重新生成".into()),
            secrets: None,
            platform_options: None,
            suggested_name: None,
        });
    };
    let http = app.state::<AppState>().http();
    let res = qq::poll_qr_bind(&http, &task_id, &key_b64).await;
    if matches!(res.status.as_str(), "confirmed" | "expired") {
        gateway.remove_qr_session(&session_id);
    }
    Ok(res)
}
