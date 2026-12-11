//! Personal WeChat adapter via Tencent's official iLink Bot API (`ilinkai.weixin.qq.com`).
//!
//! - Zero public IP, zero grey-market desktop hooking: official QR code login + HTTP long-polling.
//! - Echoes inbound `context_token` on every reply (`POST /ilink/bot/sendmessage`).
//! - Persists `get_updates_buf` cursor across restarts and detects `403` single-client conflicts.
//! - Decrypts CDN media payloads using AES-128-ECB + PKCS7 via `aes`/`cipher` crates.

use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use aes::cipher::{generic_array::GenericArray, BlockDecrypt, BlockEncrypt, KeyInit};
use aes::Aes128;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine;
use parking_lot::Mutex;
use rand::Rng;
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::io::AsyncReadExt;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::{
    platform_https_url, read_response_bytes_limited, save_inbox_media, ws::backoff_delay,
    AdapterEvent, BoxFuture, ChannelRuntimeContext, ImOutboundClient, IM_MAX_ATTACHMENT_BYTES,
};
use crate::im::format::{markdown_to_plain_text, render_qr_svg, split_markdown_chunks};
use crate::im::types::{
    ImChannelSecrets, ImChannelStatus, ImInboundAttachment, ImInboundMessage, ImOutboundTarget,
    ImPendingAttachment, ImPlatform, ImPlatformOptions, ImQrPollResult, ImQrStartResult,
    ImTestResult,
};

const DEFAULT_ILINK_BASE: &str = "https://ilinkai.weixin.qq.com";
const ILINK_CDN_BASE: &str = "https://novac2c.cdn.weixin.qq.com/c2c";
const CHANNEL_VERSION: &str = "1.0.2";
const CURSOR_KEY: &str = "get_updates_buf";
const SESSION_EXPIRED: &str = "微信登录会话已过期（errcode=-14），请重新扫码登录";
const POLL_TIMEOUT: Duration = Duration::from_secs(45);
const TOKEN_CACHE_CAPACITY: usize = 512;
const MAX_UPLOAD_BYTES: usize = 10 * 1024 * 1024;

fn validate_wechat_base_url(raw: &str) -> Result<String, String> {
    let invalid = || "微信 iLink 地址必须使用受信任的 HTTPS 域名".to_string();
    let url = reqwest::Url::parse(raw).map_err(|_| invalid())?;
    let trusted_host = url
        .host_str()
        .is_some_and(|host| host.ends_with(".weixin.qq.com") || host.ends_with(".wechat.com"));
    if url.scheme() != "https"
        || !trusted_host
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(invalid());
    }
    Ok(url.as_str().trim_end_matches('/').to_string())
}

fn random_wechat_uin() -> String {
    let val: u32 = rand::thread_rng().gen();
    base64::engine::general_purpose::STANDARD.encode(val.to_string().as_bytes())
}

fn ilink_post(
    http: &reqwest::Client,
    base_url: &str,
    path: &str,
    bot_token: &str,
) -> reqwest::RequestBuilder {
    http.post(format!("{base_url}{path}"))
        .header("Content-Type", "application/json")
        .header("AuthorizationType", "ilink_bot_token")
        .header("Authorization", format!("Bearer {bot_token}"))
        .header("X-WECHAT-UIN", random_wechat_uin())
}

struct WechatOutbound {
    http: reqwest::Client,
    cdn_http: Result<reqwest::Client, String>,
    base_url: Result<String, String>,
    bot_token: String,
    bot_id: String,
    session_expired: AtomicBool,
    /// Cached `typing_ticket` per user ID.
    typing_tickets: Mutex<TokenCache>,
    /// Cached latest `context_token` per `chat_id` for replies & active-window pushes.
    context_tokens: Mutex<TokenCache>,
}

#[derive(Default)]
struct TokenCache {
    entries: HashMap<String, (String, u64)>,
    revision: u64,
}

impl TokenCache {
    fn get(&self, user_id: &str) -> Option<String> {
        self.entries.get(user_id).map(|(token, _)| token.clone())
    }

    fn insert(&mut self, user_id: &str, token: &str) {
        if self.entries.len() == TOKEN_CACHE_CAPACITY && !self.entries.contains_key(user_id) {
            if let Some((oldest, _)) = self
                .entries
                .iter()
                .min_by_key(|(_, (_, revision))| revision)
            {
                let oldest = oldest.clone();
                self.entries.remove(&oldest);
            }
        }
        self.revision += 1;
        self.entries
            .insert(user_id.into(), (token.into(), self.revision));
    }
}

impl WechatOutbound {
    fn post(&self, path: &str) -> Result<reqwest::RequestBuilder, String> {
        if self.session_expired.load(Ordering::Relaxed) {
            return Err(SESSION_EXPIRED.into());
        }
        let base_url = self.base_url.as_ref().map_err(Clone::clone)?;
        Ok(ilink_post(&self.http, base_url, path, &self.bot_token))
    }

    fn context_token(&self, target: &ImOutboundTarget) -> Option<String> {
        target
            .reply_token
            .as_deref()
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| self.context_tokens.lock().get(&target.chat_id))
    }

    fn required_context_token(&self, target: &ImOutboundTarget) -> Result<String, String> {
        self.context_token(target).ok_or_else(|| {
            "微信 iLink 回复需要有效的 context_token（请先从微信向机器人发送一条消息）".to_owned()
        })
    }

    async fn post_json(
        &self,
        path: &str,
        payload: Value,
        operation: &str,
    ) -> Result<Value, String> {
        let response = self
            .post(path)?
            .timeout(Duration::from_secs(20))
            .json(&payload)
            .send()
            .await
            .map_err(|err| format!("{operation}失败: {}", err.without_url()))?;
        let status = response.status();
        let body: Value = response.json().await.unwrap_or(Value::Null);
        let ret = body["ret"].as_i64().unwrap_or(0);
        let errcode = body["errcode"].as_i64().unwrap_or(0);
        if !status.is_success() || ret != 0 || errcode != 0 {
            let message = body["errmsg"].as_str().unwrap_or("unknown");
            return Err(format!(
                "{operation}失败 (HTTP {status}, ret={ret}, errcode={errcode}): {message}"
            ));
        }
        Ok(body)
    }

    async fn send_item(
        &self,
        target: &ImOutboundTarget,
        context_token: &str,
        item: Value,
    ) -> Result<(), String> {
        self.post_json(
            "/ilink/bot/sendmessage",
            json!({
                "msg": {
                    "from_user_id": "",
                    "to_user_id": target.chat_id,
                    "client_id": format!("kivio_{}", Uuid::new_v4().simple()),
                    "message_type": 2,
                    "message_state": 2,
                    "context_token": context_token,
                    "item_list": [item],
                },
                "base_info": { "channel_version": CHANNEL_VERSION },
            }),
            "微信发送消息",
        )
        .await?;
        Ok(())
    }

    async fn fetch_typing_ticket(&self, user_id: &str, context_token: &str) -> Option<String> {
        if let Some(existing) = self.typing_tickets.lock().get(user_id) {
            return Some(existing);
        }
        let resp = self
            .post("/ilink/bot/getconfig")
            .ok()?
            .timeout(Duration::from_secs(10))
            .json(&json!({
                "ilink_user_id": user_id,
                "context_token": context_token,
                "base_info": { "channel_version": CHANNEL_VERSION }
            }))
            .send()
            .await
            .ok()?
            .error_for_status()
            .ok()?;
        let data: Value = resp.json().await.ok()?;
        let ticket = data.get("typing_ticket").and_then(nonempty_string)?;
        self.typing_tickets.lock().insert(user_id, ticket);
        Some(ticket.to_string())
    }

    async fn set_typing(&self, user_id: &str, ticket: &str, status: u8) {
        let Ok(req) = self.post("/ilink/bot/sendtyping") else {
            return;
        };
        let _ = req
            .timeout(Duration::from_secs(8))
            .json(&json!({
                "ilink_user_id": user_id,
                "typing_ticket": ticket,
                "status": status,
                "base_info": { "channel_version": CHANNEL_VERSION }
            }))
            .send()
            .await;
    }
}

impl ImOutboundClient for WechatOutbound {
    fn platform(&self) -> ImPlatform {
        ImPlatform::Wechat
    }

    fn supports_markdown(&self) -> bool {
        false
    }

    fn send_text<'a>(
        &'a self,
        target: &'a ImOutboundTarget,
        text: &'a str,
    ) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            let plain_text = markdown_to_plain_text(text);
            let chunks = split_markdown_chunks(&plain_text, ImPlatform::Wechat.max_text_chars());
            if chunks.is_empty() {
                return Ok(());
            }
            let context_token = self.required_context_token(target)?;
            for chunk in chunks {
                self.send_item(
                    target,
                    &context_token,
                    json!({"type": 1, "text_item": {"text": chunk}}),
                )
                .await?;
            }
            Ok(())
        })
    }

    fn send_typing<'a>(&'a self, target: &'a ImOutboundTarget) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            if let Some(context_token) = self.context_token(target) {
                if let Some(ticket) = self
                    .fetch_typing_ticket(&target.chat_id, &context_token)
                    .await
                {
                    self.set_typing(&target.chat_id, &ticket, 1).await;
                }
            }
        })
    }

    fn stop_typing<'a>(&'a self, target: &'a ImOutboundTarget) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            let ticket = self.typing_tickets.lock().get(&target.chat_id);
            if let Some(ticket) = ticket {
                self.set_typing(&target.chat_id, &ticket, 2).await;
            }
        })
    }

    fn send_media_file<'a>(
        &'a self,
        target: &'a ImOutboundTarget,
        path: &'a Path,
        caption: Option<&'a str>,
    ) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            let context_token = self.required_context_token(target)?;
            let cdn_http = self.cdn_http.as_ref().map_err(Clone::clone)?;
            let file = tokio::fs::File::open(path)
                .await
                .map_err(|err| format!("读取微信附件失败: {err}"))?;
            let mut bytes = Vec::new();
            file.take((MAX_UPLOAD_BYTES + 1) as u64)
                .read_to_end(&mut bytes)
                .await
                .map_err(|err| format!("读取微信附件失败: {err}"))?;
            let rawsize = bytes.len();
            if rawsize > MAX_UPLOAD_BYTES {
                return Err("微信附件超过 10 MiB 上传上限".into());
            }
            let rawfilemd5 = lowercase_hex(&md5(&bytes));
            let filekey = lowercase_hex(&rand::random::<[u8; 16]>());
            let aes_key = rand::random::<[u8; 16]>();
            let aes_key_hex = lowercase_hex(&aes_key);
            let ciphertext_size = rawsize + (16 - rawsize % 16);
            let is_image = path
                .extension()
                .and_then(|extension| extension.to_str())
                .is_some_and(|extension| {
                    matches!(
                        extension.to_ascii_lowercase().as_str(),
                        "png" | "jpg" | "jpeg" | "webp" | "gif"
                    )
                });
            let upload = self
                .post_json(
                    "/ilink/bot/getuploadurl",
                    json!({
                        "filekey": filekey,
                        "media_type": if is_image { 1 } else { 3 },
                        "to_user_id": target.chat_id,
                        "rawsize": rawsize,
                        "rawfilemd5": rawfilemd5,
                        "filesize": ciphertext_size,
                        "no_need_thumb": true,
                        "aeskey": aes_key_hex,
                        "base_info": { "channel_version": CHANNEL_VERSION },
                    }),
                    "获取微信附件上传地址",
                )
                .await?;
            let upload_url = wechat_upload_url(&upload, &filekey)?;
            encrypt_aes_128_ecb_pkcs7(&mut bytes, &aes_key);
            let response = cdn_http
                .post(upload_url)
                .timeout(Duration::from_secs(30))
                .header(reqwest::header::CONTENT_TYPE, "application/octet-stream")
                .body(bytes)
                .send()
                .await
                .map_err(|err| format!("上传微信附件失败: {}", err.without_url()))?;
            if !response.status().is_success() {
                return Err(format!("上传微信附件失败 (HTTP {})", response.status()));
            }
            let query = response
                .headers()
                .get("x-encrypted-param")
                .and_then(|value| value.to_str().ok())
                .filter(|value| !value.trim().is_empty())
                .ok_or("微信 CDN 未返回附件下载参数")?;
            let media = json!({
                "encrypt_query_param": query,
                "aes_key": BASE64_STANDARD.encode(aes_key_hex.as_bytes()),
                "encrypt_type": 1,
            });
            let item = if is_image {
                json!({"type": 2, "image_item": {"media": media, "mid_size": ciphertext_size}})
            } else {
                let file_name = path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .unwrap_or("attachment");
                json!({"type": 4, "file_item": {"media": media, "file_name": file_name, "len": rawsize.to_string()}})
            };
            self.send_item(target, &context_token, item).await?;
            if let Some(caption) = caption.filter(|text| !text.trim().is_empty()) {
                self.send_text(target, caption).await?;
            }
            Ok(())
        })
    }

    fn download_pending_attachment<'a>(
        &'a self,
        pending: &'a ImPendingAttachment,
        inbox_dir: &'a Path,
    ) -> BoxFuture<'a, Result<Option<ImInboundAttachment>, String>> {
        Box::pin(async move {
            let key = pending
                .aes_key
                .as_deref()
                .and_then(decode_wechat_aes_key)
                .ok_or("无效的微信附件 AES 密钥")?;
            let query = url::form_urlencoded::byte_serialize(pending.url_or_key.as_bytes())
                .collect::<String>();
            let cdn_http = self.cdn_http.as_ref().map_err(Clone::clone)?;
            let resp = cdn_http
                .get(format!(
                    "{ILINK_CDN_BASE}/download?encrypted_query_param={query}"
                ))
                .timeout(Duration::from_secs(30))
                .send()
                .await
                .map_err(|e| format!("微信附件下载失败: {}", e.without_url()))?;
            if !resp.status().is_success() {
                return Err(format!("微信附件下载失败 (HTTP {})", resp.status()));
            }
            let encrypted = read_response_bytes_limited(resp, IM_MAX_ATTACHMENT_BYTES).await?;
            let plaintext = decrypt_aes_128_ecb_pkcs7(&encrypted, &key)?;
            let saved = save_inbox_media(inbox_dir, &pending.file_name, &plaintext).await?;
            Ok(Some(ImInboundAttachment {
                file_name: pending.file_name.clone(),
                local_path: saved.to_string_lossy().into_owned(),
                mime_type: pending.mime_type.clone(),
            }))
        })
    }
}

// ===== QR Code Login Flow =====

pub async fn start_qr_login(
    http: &reqwest::Client,
    options: &ImPlatformOptions,
) -> Result<(ImQrStartResult, String), String> {
    let base = validate_wechat_base_url(options.wechat_api_base())?;
    let url = format!("{base}/ilink/bot/get_bot_qrcode?bot_type=3");
    let resp = http
        .get(&url)
        .timeout(Duration::from_secs(15))
        .send()
        .await
        .map_err(|e| format!("获取微信扫码二维码失败: {e}"))?;
    let data: Value = resp
        .json()
        .await
        .map_err(|e| format!("解析微信二维码响应失败: {e}"))?;
    let qrcode_token = data
        .get("qrcode")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or("微信 iLink 响应缺少 qrcode 令牌")?
        .to_string();
    let qr_url = data
        .get("qrcode_img_content")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or("微信 iLink 响应缺少 qrcode_img_content")?
        .to_string();
    let qr_svg = render_qr_svg(&qr_url)?;
    let session_id = format!("wxqr_{}", Uuid::new_v4().simple());
    Ok((
        ImQrStartResult {
            session_id,
            qr_url,
            qr_svg,
            expires_in_secs: 240,
        },
        qrcode_token,
    ))
}

fn qr_poll_error(message: String) -> ImQrPollResult {
    ImQrPollResult {
        status: "error".into(),
        message: Some(message),
        secrets: None,
        platform_options: None,
        suggested_name: None,
    }
}

pub async fn poll_qr_login(
    http: &reqwest::Client,
    options: &ImPlatformOptions,
    qrcode_token: &str,
) -> ImQrPollResult {
    let base = match validate_wechat_base_url(options.wechat_api_base()) {
        Ok(base) => base,
        Err(error) => return qr_poll_error(error),
    };
    let encoded = url::form_urlencoded::byte_serialize(qrcode_token.as_bytes()).collect::<String>();
    let url = format!("{base}/ilink/bot/get_qrcode_status?qrcode={encoded}");
    let resp = match http
        .get(&url)
        .header("iLink-App-ClientVersion", "1")
        .timeout(Duration::from_secs(20))
        .send()
        .await
    {
        Ok(r) => r,
        Err(e) => {
            return ImQrPollResult {
                status: "error".into(),
                message: Some(format!("查询微信扫码状态失败: {e}")),
                secrets: None,
                platform_options: None,
                suggested_name: None,
            }
        }
    };
    let data: Value = match resp.json().await {
        Ok(v) => v,
        Err(e) => {
            return ImQrPollResult {
                status: "error".into(),
                message: Some(format!("解析微信扫码状态失败: {e}")),
                secrets: None,
                platform_options: None,
                suggested_name: None,
            }
        }
    };
    let raw_status = data.get("status").and_then(Value::as_str).unwrap_or("wait");
    match raw_status {
        "wait" => ImQrPollResult {
            status: "pending".into(),
            message: Some("请使用手机微信扫描二维码…".into()),
            secrets: None,
            platform_options: None,
            suggested_name: None,
        },
        "scaned" | "scanned" => ImQrPollResult {
            status: "scanned".into(),
            message: Some("已扫码，请在手机微信上点击「确认登录」".into()),
            secrets: None,
            platform_options: None,
            suggested_name: None,
        },
        "confirmed" => {
            let bot_token = data
                .get("bot_token")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_string();
            let ilink_bot_id = data
                .get("ilink_bot_id")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_string();
            let ilink_user_id = data
                .get("ilink_user_id")
                .and_then(Value::as_str)
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());
            let baseurl = data
                .get("baseurl")
                .and_then(Value::as_str)
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());
            if bot_token.is_empty() {
                return ImQrPollResult {
                    status: "error".into(),
                    message: Some("微信确认登录成功但未返回 bot_token".into()),
                    secrets: None,
                    platform_options: None,
                    suggested_name: None,
                };
            }
            let base_url =
                match validate_wechat_base_url(baseurl.as_deref().unwrap_or(DEFAULT_ILINK_BASE)) {
                    Ok(base_url) => base_url,
                    Err(error) => return qr_poll_error(error),
                };
            let mut next_opts = options.clone();
            next_opts.wechat_base_url = Some(base_url);
            next_opts.wechat_bot_id = (!ilink_bot_id.is_empty()).then_some(ilink_bot_id.clone());
            next_opts.wechat_owner_user_id = ilink_user_id;
            ImQrPollResult {
                status: "confirmed".into(),
                message: Some("微信登录成功！凭证已准备就绪".into()),
                secrets: Some(ImChannelSecrets {
                    wechat_bot_token: Some(bot_token),
                    wechat_ilink_bot_id: (!ilink_bot_id.is_empty()).then_some(ilink_bot_id),
                    ..Default::default()
                }),
                platform_options: Some(next_opts),
                suggested_name: Some("个人微信".into()),
            }
        }
        "expired" => ImQrPollResult {
            status: "expired".into(),
            message: Some("二维码已过期，请刷新二维码重试".into()),
            secrets: None,
            platform_options: None,
            suggested_name: None,
        },
        other => ImQrPollResult {
            status: "error".into(),
            message: Some(format!("微信登录返回异常状态: {other}")),
            secrets: None,
            platform_options: None,
            suggested_name: None,
        },
    }
}

#[derive(Deserialize)]
struct GetUpdates {
    ret: Option<i64>,
    errcode: Option<i64>,
    errmsg: Option<String>,
    longpolling_timeout_ms: Option<i64>,
    get_updates_buf: Option<String>,
    msgs: Option<Vec<Value>>,
}

impl GetUpdates {
    fn session_expired(&self) -> bool {
        self.ret == Some(-14) || self.errcode == Some(-14)
    }
}

enum PollError {
    SessionExpired,
    Retry(String),
}

impl PollError {
    fn message(self) -> String {
        match self {
            Self::SessionExpired => SESSION_EXPIRED.into(),
            Self::Retry(message) => message,
        }
    }
}

async fn get_updates(
    http: &reqwest::Client,
    base_url: &str,
    token: &str,
    cursor: &str,
    timeout: Duration,
) -> Result<GetUpdates, PollError> {
    let resp = ilink_post(http, base_url, "/ilink/bot/getupdates", token)
        .timeout(timeout)
        .json(&json!({
            "get_updates_buf": cursor,
            "base_info": { "channel_version": CHANNEL_VERSION }
        }))
        .send()
        .await
        .map_err(|e| PollError::Retry(format!("微信长轮询网络错误: {}", e.without_url())))?;
    decode_get_updates(resp).await
}

async fn decode_get_updates(resp: reqwest::Response) -> Result<GetUpdates, PollError> {
    let status = resp.status();
    let data = resp.json::<GetUpdates>().await;
    if data.as_ref().is_ok_and(GetUpdates::session_expired) {
        return Err(PollError::SessionExpired);
    }
    if !status.is_success() {
        let message = if status == reqwest::StatusCode::FORBIDDEN {
            "微信 iLink 返回 403：登录态已失效或有其他客户端同时轮询该微信号，请检查冲突或重新扫码"
                .into()
        } else {
            format!("微信 iLink HTTP {status}")
        };
        return Err(PollError::Retry(message));
    }
    let data = data.map_err(|e| PollError::Retry(format!("解析微信长轮询响应失败: {e}")))?;
    let ret = data.ret.unwrap_or(0);
    let code = data.errcode.unwrap_or(0);
    if ret != 0 || code != 0 {
        return Err(PollError::Retry(format!(
            "微信长轮询失败 (ret={ret}, errcode={code}): {}",
            data.errmsg.as_deref().unwrap_or("unknown")
        )));
    }
    Ok(data)
}

pub async fn test_connection(
    http: &reqwest::Client,
    secrets: &ImChannelSecrets,
    options: &ImPlatformOptions,
) -> ImTestResult {
    let token = secrets.wechat_bot_token.as_deref().unwrap_or("").trim();
    let result = async {
        let base = validate_wechat_base_url(options.wechat_api_base()).map_err(PollError::Retry)?;
        get_updates(http, &base, token, "", POLL_TIMEOUT).await
    }
    .await;
    match result {
        Ok(_) => ImTestResult {
            ok: true,
            message: "微信 iLink 凭证与长轮询通道正常".into(),
            bot_username: options.wechat_bot_id.clone(),
        },
        Err(error) => ImTestResult {
            ok: false,
            message: error.message(),
            bot_username: options.wechat_bot_id.clone(),
        },
    }
}

pub fn spawn(
    ctx: ChannelRuntimeContext,
    events_tx: mpsc::UnboundedSender<AdapterEvent>,
    cancel: CancellationToken,
) -> Arc<dyn ImOutboundClient> {
    let base_url = validate_wechat_base_url(ctx.config.platform_options.wechat_api_base());
    let bot_token = ctx
        .secrets
        .wechat_bot_token
        .as_deref()
        .unwrap_or("")
        .trim()
        .to_string();
    let bot_id = ctx
        .secrets
        .wechat_ilink_bot_id
        .as_deref()
        .or(ctx.config.platform_options.wechat_bot_id.as_deref())
        .unwrap_or("wechat")
        .trim()
        .to_string();

    let outbound = Arc::new(WechatOutbound {
        http: ctx.http,
        cdn_http: crate::network_proxy::client_builder()
            .https_only(true)
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|err| format!("初始化微信 CDN 客户端失败: {err}")),
        base_url,
        bot_token,
        bot_id,
        session_expired: AtomicBool::new(false),
        typing_tickets: Mutex::default(),
        context_tokens: Mutex::default(),
    });
    let channel_id = ctx.config.id.clone();
    let initial_cursor = ctx.initial_cursor.unwrap_or_default();
    let runner_out = Arc::clone(&outbound);

    tauri::async_runtime::spawn(async move {
        run_wechat_polling(
            &runner_out,
            &channel_id,
            initial_cursor,
            &events_tx,
            &cancel,
        )
        .await;
        // The gateway marks closed event channels disconnected. Keep this sender alive
        // after a terminal error until the channel is explicitly stopped or restarted.
        cancel.cancelled().await;
    });

    outbound
}

async fn run_wechat_polling(
    outbound: &WechatOutbound,
    channel_id: &str,
    mut cursor: String,
    events_tx: &mpsc::UnboundedSender<AdapterEvent>,
    cancel: &CancellationToken,
) {
    let set_status = |status, error, reconnect_attempt| {
        let _ = events_tx.send(AdapterEvent::Status {
            status,
            error,
            bot_username: Some(outbound.bot_id.clone()),
            reconnect_attempt,
        });
    };
    let base_url = match &outbound.base_url {
        Ok(base_url) => base_url,
        Err(error) => {
            set_status(ImChannelStatus::Error, Some(error.clone()), 0);
            return;
        }
    };
    set_status(ImChannelStatus::Connecting, None, 0);
    let mut poll_timeout = POLL_TIMEOUT;
    let mut attempt = 0u32;
    let mut connected = false;

    while !cancel.is_cancelled() {
        let poll = get_updates(
            &outbound.http,
            base_url,
            &outbound.bot_token,
            &cursor,
            poll_timeout,
        );
        let result = tokio::select! {
            _ = cancel.cancelled() => break,
            result = poll => result,
        };
        let data = match result {
            Ok(data) => data,
            Err(PollError::SessionExpired) => {
                outbound.session_expired.store(true, Ordering::Relaxed);
                let _ = events_tx.send(AdapterEvent::CursorUpdate {
                    key: CURSOR_KEY.into(),
                    value: String::new(),
                });
                set_status(ImChannelStatus::Error, Some(SESSION_EXPIRED.into()), 0);
                return;
            }
            Err(PollError::Retry(error)) => {
                connected = false;
                attempt = attempt.saturating_add(1);
                set_status(ImChannelStatus::Reconnecting, Some(error), attempt);
                tokio::select! {
                    _ = cancel.cancelled() => break,
                    _ = tokio::time::sleep(backoff_delay(attempt)) => {}
                }
                continue;
            }
        };

        if !connected {
            connected = true;
            attempt = 0;
            set_status(ImChannelStatus::Connected, None, 0);
        }
        if let Some(timeout_ms) = data.longpolling_timeout_ms {
            poll_timeout = Duration::from_millis(timeout_ms.clamp(5_000, 60_000) as u64);
        }
        if let Some(next) = data
            .get_updates_buf
            .filter(|s| !s.is_empty() && *s != cursor)
        {
            cursor = next;
            let _ = events_tx.send(AdapterEvent::CursorUpdate {
                key: CURSOR_KEY.into(),
                value: cursor.clone(),
            });
        }
        for item in data.msgs.unwrap_or_default() {
            if let Some(inbound) = parse_wechat_message(channel_id, &item, &outbound.context_tokens)
            {
                let _ = events_tx.send(AdapterEvent::Inbound(inbound));
            }
        }
    }

    if cancel.is_cancelled() {
        set_status(ImChannelStatus::Disconnected, None, 0);
    }
}

fn nonempty_string(value: &Value) -> Option<&str> {
    value.as_str().map(str::trim).filter(|s| !s.is_empty())
}

fn is_trusted_wechat_cdn_host(host: &str) -> bool {
    [".weixin.qq.com", ".wechat.com", ".qpic.cn"]
        .iter()
        .any(|suffix| host.ends_with(suffix))
}

fn wechat_upload_url(upload: &Value, filekey: &str) -> Result<reqwest::Url, String> {
    if let Some(full_url) = nonempty_string(&upload["upload_full_url"]) {
        let invalid = "无效的微信 CDN HTTPS 上传地址";
        let url = platform_https_url(full_url)
            .filter(|url| url.host_str().is_some_and(is_trusted_wechat_cdn_host))
            .ok_or(invalid)?;
        return Ok(url);
    }
    let param = nonempty_string(&upload["upload_param"]).ok_or("微信 iLink 未返回附件上传地址")?;
    reqwest::Url::parse_with_params(
        &format!("{ILINK_CDN_BASE}/upload"),
        [("encrypted_query_param", param), ("filekey", filekey)],
    )
    .map_err(|_| "无效的微信 CDN 上传地址".into())
}

fn quoted_wechat_item(reference: &Value) -> Option<String> {
    let item = &reference["message_item"];
    let text = nonempty_string(&item["text_item"]["text"])
        .or_else(|| nonempty_string(&reference["title"]))
        .or_else(|| match item["type"].as_i64() {
            Some(2) => Some("[图片]"),
            Some(3) => Some("[语音]"),
            Some(4) => Some("[文件]"),
            Some(5) => Some("[视频]"),
            _ => None,
        })?;
    Some(text.chars().take(1200).collect())
}

fn parse_wechat_message(
    channel_id: &str,
    msg: &Value,
    context_tokens: &Mutex<TokenCache>,
) -> Option<ImInboundMessage> {
    // Only handle inbound user messages (`message_type == 1`), ignore bot echoes (`2`).
    let msg_type = msg.get("message_type").and_then(Value::as_i64).unwrap_or(1);
    if msg_type != 1 {
        return None;
    }
    let from_user = msg
        .get("from_user_id")
        .and_then(Value::as_str)?
        .trim()
        .to_string();
    if from_user.is_empty() {
        return None;
    }
    let msg_id = msg
        .get("message_id")
        .and_then(|v| {
            v.as_str()
                .map(str::to_string)
                .or_else(|| v.as_i64().map(|n| n.to_string()))
        })
        .or_else(|| {
            msg.get("seq")
                .and_then(Value::as_i64)
                .map(|n| n.to_string())
        })
        .unwrap_or_else(|| Uuid::new_v4().to_string());
    let context_token = msg
        .get("context_token")
        .and_then(nonempty_string)
        .map(str::to_string);
    if let Some(token) = context_token.as_deref() {
        context_tokens.lock().insert(&from_user, token);
    }

    let mut texts = Vec::new();
    let mut pending_attachments = Vec::new();
    let mut quoted_text = None;
    if let Some(items) = msg.get("item_list").and_then(Value::as_array) {
        for (index, item) in items.iter().enumerate() {
            if quoted_text.is_none() {
                quoted_text = quoted_wechat_item(&item["ref_msg"]);
            }
            let (kind, extension, mime) = match item.get("type").and_then(Value::as_i64) {
                Some(1) => {
                    if let Some(text) = item.pointer("/text_item/text").and_then(nonempty_string) {
                        texts.push(text);
                    }
                    continue;
                }
                Some(2) => ("image", "jpg", Some("image/jpeg")),
                Some(3) => {
                    if let Some(text) = item.pointer("/voice_item/text").and_then(nonempty_string) {
                        texts.push(text);
                        continue;
                    }
                    let (extension, mime) = match item
                        .pointer("/voice_item/encode_type")
                        .and_then(Value::as_i64)
                    {
                        Some(5) => ("amr", Some("audio/amr")),
                        Some(6) => ("silk", None),
                        Some(7) => ("mp3", Some("audio/mpeg")),
                        Some(8) => ("ogg", Some("audio/ogg")),
                        _ => ("bin", None),
                    };
                    ("voice", extension, mime)
                }
                Some(4) => ("file", "bin", None),
                Some(5) => ("video", "mp4", Some("video/mp4")),
                _ => continue,
            };
            let Some(details) = item.get(format!("{kind}_item")) else {
                continue;
            };
            let Some(media) = details.get("media") else {
                continue;
            };
            let query = media
                .get("encrypt_query_param")
                .and_then(nonempty_string)
                .or_else(|| media.get("encrypted_query_param").and_then(nonempty_string));
            let aes_key = details
                .get("aeskey")
                .and_then(nonempty_string)
                .or_else(|| media.get("aes_key").and_then(nonempty_string));
            if let (Some(query), Some(aes_key)) = (query, aes_key) {
                pending_attachments.push(ImPendingAttachment {
                    file_name: details
                        .get("file_name")
                        .and_then(nonempty_string)
                        .map_or_else(
                            || format!("wx_{kind}_{msg_id}_{index}.{extension}"),
                            str::to_string,
                        ),
                    mime_type: mime.map(str::to_string),
                    url_or_key: query.to_string(),
                    aes_key: Some(aes_key.to_string()),
                    kind: kind.into(),
                    extra: Value::Null,
                });
            }
        }
    }

    let text = texts.join("\n");
    if text.is_empty() && pending_attachments.is_empty() {
        return None;
    }

    Some(ImInboundMessage {
        pending_attachments,
        channel_id: channel_id.to_string(),
        platform: ImPlatform::Wechat,
        platform_message_id: msg_id,
        chat_id: from_user.clone(),
        thread_key: format!("wx:{from_user}"),
        thread_id: None,
        is_group: false,
        mentioned_bot: true,
        is_at_all: false,
        quoted_text,
        quoted_sender: None,
        sender_id: from_user,
        sender_name: None,
        text,
        attachments: Vec::new(),
        reply_token: context_token,
        action_payload: None,
    })
}

// ===== WeChat CDN AES-128-ECB + PKCS7 =====

fn lowercase_hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut encoded = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        encoded.push(DIGITS[(byte >> 4) as usize] as char);
        encoded.push(DIGITS[(byte & 0xf) as usize] as char);
    }
    encoded
}

// RFC 1321. iLink requires this digest as the plaintext file checksum.
fn md5(bytes: &[u8]) -> [u8; 16] {
    const SHIFTS: [[u32; 4]; 4] = [
        [7, 12, 17, 22],
        [5, 9, 14, 20],
        [4, 11, 16, 23],
        [6, 10, 15, 21],
    ];
    const K: [u32; 64] = [
        0xd76aa478, 0xe8c7b756, 0x242070db, 0xc1bdceee, 0xf57c0faf, 0x4787c62a, 0xa8304613,
        0xfd469501, 0x698098d8, 0x8b44f7af, 0xffff5bb1, 0x895cd7be, 0x6b901122, 0xfd987193,
        0xa679438e, 0x49b40821, 0xf61e2562, 0xc040b340, 0x265e5a51, 0xe9b6c7aa, 0xd62f105d,
        0x02441453, 0xd8a1e681, 0xe7d3fbc8, 0x21e1cde6, 0xc33707d6, 0xf4d50d87, 0x455a14ed,
        0xa9e3e905, 0xfcefa3f8, 0x676f02d9, 0x8d2a4c8a, 0xfffa3942, 0x8771f681, 0x6d9d6122,
        0xfde5380c, 0xa4beea44, 0x4bdecfa9, 0xf6bb4b60, 0xbebfbc70, 0x289b7ec6, 0xeaa127fa,
        0xd4ef3085, 0x04881d05, 0xd9d4d039, 0xe6db99e5, 0x1fa27cf8, 0xc4ac5665, 0xf4292244,
        0x432aff97, 0xab9423a7, 0xfc93a039, 0x655b59c3, 0x8f0ccc92, 0xffeff47d, 0x85845dd1,
        0x6fa87e4f, 0xfe2ce6e0, 0xa3014314, 0x4e0811a1, 0xf7537e82, 0xbd3af235, 0x2ad7d2bb,
        0xeb86d391,
    ];
    let mut state = [0x67452301u32, 0xefcdab89, 0x98badcfe, 0x10325476];
    let blocks = bytes.chunks_exact(64);
    let tail = blocks.remainder();
    let mut final_blocks = [0; 128];
    final_blocks[..tail.len()].copy_from_slice(tail);
    final_blocks[tail.len()] = 0x80;
    let end = if tail.len() < 56 { 64 } else { 128 };
    final_blocks[end - 8..end].copy_from_slice(&(bytes.len() as u64).wrapping_mul(8).to_le_bytes());
    for block in blocks.chain(final_blocks[..end].chunks_exact(64)) {
        let mut words = [0; 16];
        for (word, chunk) in words.iter_mut().zip(block.chunks_exact(4)) {
            *word = u32::from_le_bytes(chunk.try_into().unwrap());
        }
        let [mut a, mut b, mut c, mut d] = state;
        for (i, k) in K.into_iter().enumerate() {
            let (mix, word) = match i {
                0..=15 => ((b & c) | (!b & d), i),
                16..=31 => ((d & b) | (!d & c), (5 * i + 1) % 16),
                32..=47 => (b ^ c ^ d, (3 * i + 5) % 16),
                _ => (c ^ (b | !d), (7 * i) % 16),
            };
            let rotated = a
                .wrapping_add(mix)
                .wrapping_add(k)
                .wrapping_add(words[word])
                .rotate_left(SHIFTS[i / 16][i % 4]);
            (a, b, c, d) = (d, b.wrapping_add(rotated), b, c);
        }
        for (word, sum) in state.iter_mut().zip([a, b, c, d]) {
            *word = word.wrapping_add(sum);
        }
    }
    let mut digest = [0; 16];
    for (output, word) in digest.chunks_exact_mut(4).zip(state) {
        output.copy_from_slice(&word.to_le_bytes());
    }
    digest
}

fn encrypt_aes_128_ecb_pkcs7(bytes: &mut Vec<u8>, key: &[u8; 16]) {
    let padding = 16 - bytes.len() % 16;
    bytes.resize(bytes.len() + padding, padding as u8);
    let cipher = Aes128::new(GenericArray::from_slice(key));
    for block in bytes.chunks_exact_mut(16) {
        cipher.encrypt_block(GenericArray::from_mut_slice(block));
    }
}

fn decode_wechat_aes_key(raw: &str) -> Option<[u8; 16]> {
    let trimmed = raw.trim();
    // Format A: 32-char hex string (16 raw bytes)
    if trimmed.len() == 32 && trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
        let mut out = [0u8; 16];
        for i in 0..16 {
            out[i] = u8::from_str_radix(&trimmed[i * 2..i * 2 + 2], 16).ok()?;
        }
        return Some(out);
    }
    // Format B: Base64-encoded 16 raw bytes OR Base64-encoded 32-char hex string
    let decoded = base64::engine::general_purpose::STANDARD
        .decode(trimmed)
        .ok()?;
    if decoded.len() == 16 {
        let mut out = [0u8; 16];
        out.copy_from_slice(&decoded);
        return Some(out);
    }
    if decoded.len() == 32 {
        let hex_str = std::str::from_utf8(&decoded).ok()?;
        if hex_str.bytes().all(|b| b.is_ascii_hexdigit()) {
            let mut out = [0u8; 16];
            for i in 0..16 {
                out[i] = u8::from_str_radix(&hex_str[i * 2..i * 2 + 2], 16).ok()?;
            }
            return Some(out);
        }
    }
    None
}

pub fn decrypt_aes_128_ecb_pkcs7(ciphertext: &[u8], key: &[u8; 16]) -> Result<Vec<u8>, String> {
    if ciphertext.is_empty() || ciphertext.len() % 16 != 0 {
        return Err("无效的 AES-128-ECB 密文长度".into());
    }
    let cipher = Aes128::new(GenericArray::from_slice(key));
    let mut buf = ciphertext.to_vec();
    for chunk in buf.chunks_exact_mut(16) {
        let block = GenericArray::from_mut_slice(chunk);
        cipher.decrypt_block(block);
    }
    let pad = *buf.last().unwrap_or(&0) as usize;
    if pad == 0 || pad > 16 || pad > buf.len() {
        return Err("无效的 PKCS7 填充".into());
    }
    if !buf[buf.len() - pad..].iter().all(|&b| b as usize == pad) {
        return Err("PKCS7 填充字节校验失败".into());
    }
    buf.truncate(buf.len() - pad);
    Ok(buf)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn send_text_cleans_markdown_and_checks_both_ilink_error_codes() {
        use axum::{routing::post, Json, Router};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base_url = format!("http://{}", listener.local_addr().unwrap());
        let (tx, mut rx) = mpsc::unbounded_channel();
        let app = Router::new().route(
            "/ilink/bot/sendmessage",
            post(move |Json(body): Json<Value>| async move {
                let response = match body["msg"]["item_list"][0]["text_item"]["text"].as_str() {
                    Some("ret error") => json!({"ret": -1, "errcode": 0, "errmsg": "denied"}),
                    Some("errcode error") => json!({"ret": 0, "errcode": -2, "errmsg": "denied"}),
                    _ => json!({"ret": 0, "errcode": 0}),
                };
                tx.send(body).unwrap();
                Json(response)
            }),
        );
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let outbound = WechatOutbound {
            http: reqwest::Client::builder().no_proxy().build().unwrap(),
            cdn_http: Ok(reqwest::Client::new()),
            base_url: Ok(base_url),
            bot_token: String::new(),
            bot_id: String::new(),
            session_expired: AtomicBool::new(false),
            typing_tickets: Mutex::default(),
            context_tokens: Mutex::default(),
        };
        assert!(!outbound.supports_markdown());
        let mut target = ImOutboundTarget {
            chat_id: "recipient".into(),
            thread_id: None,
            is_group: false,
            reply_to_message_id: None,
            reply_token: None,
        };
        outbound.send_text(&target, " \n---\n ").await.unwrap();
        target.reply_token = Some("context".into());
        outbound
            .send_text(
                &target,
                "### Report\n\n**Ready**\n\n| Name | Status |\n| --- | --- |\n| Build | Green |",
            )
            .await
            .unwrap();
        let body = rx.try_recv().unwrap();
        assert_eq!(
            body["msg"]["item_list"][0]["text_item"]["text"],
            "Report\n\nReady\n\n• Name: Build · Status: Green"
        );
        assert!(rx.try_recv().is_err());
        for (text, code) in [("ret error", "ret=-1"), ("errcode error", "errcode=-2")] {
            let error = outbound.send_text(&target, text).await.unwrap_err();
            assert!(error.contains(code) && error.contains("denied"), "{error}");
        }
    }

    #[test]
    fn aes_128_ecb_pkcs7_round_trip_and_key_formats() {
        let key: [u8; 16] = *b"0123456789abcdef";
        let hex_key = "30313233343536373839616263646566";
        assert_eq!(decode_wechat_aes_key(hex_key), Some(key));
        let b64_key = base64::engine::general_purpose::STANDARD.encode(key);
        assert_eq!(decode_wechat_aes_key(&b64_key), Some(key));
        let b64_hex_key = base64::engine::general_purpose::STANDARD.encode(hex_key.as_bytes());
        assert_eq!(decode_wechat_aes_key(&b64_hex_key), Some(key));

        for plain in [
            b"".as_slice(),
            b"0123456789abcdef",
            b"hello wechat ilink media!",
        ] {
            let mut encrypted = plain.to_vec();
            encrypt_aes_128_ecb_pkcs7(&mut encrypted, &key);
            assert_eq!(encrypted.len(), (plain.len() / 16 + 1) * 16);
            assert_eq!(decrypt_aes_128_ecb_pkcs7(&encrypted, &key).unwrap(), plain);
        }
    }

    #[test]
    fn md5_matches_rfc_1321_vectors() {
        for (input, expected) in [
            ("", "d41d8cd98f00b204e9800998ecf8427e"),
            ("abc", "900150983cd24fb0d6963f7d28e17f72"),
            (
                "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789",
                "d174ab98d277d9f5a5611c2c9f419d9f",
            ),
            (
                "12345678901234567890123456789012345678901234567890123456789012345678901234567890",
                "57edf4a22be3c955ac49da2e2107b67a",
            ),
        ] {
            assert_eq!(lowercase_hex(&md5(input.as_bytes())), expected);
        }
    }

    #[test]
    fn reads_quoted_text_title_and_media_markers_from_inbound_items() {
        let tokens = Mutex::default();
        let long = "旧".repeat(1201);
        for (reference, expected) in [
            (
                json!({"message_item": {"type": 1, "text_item": {"text": long}}}),
                "旧".repeat(1200),
            ),
            (json!({"title": "标题"}), "标题".into()),
            (json!({"message_item": {"type": 2}}), "[图片]".into()),
            (json!({"message_item": {"type": 3}}), "[语音]".into()),
            (json!({"message_item": {"type": 4}}), "[文件]".into()),
            (json!({"message_item": {"type": 5}}), "[视频]".into()),
        ] {
            let message = parse_wechat_message(
                "wechat",
                &json!({
                    "from_user_id": "user",
                    "item_list": [{
                        "type": 1, "text_item": {"text": "请看这条"}, "ref_msg": reference,
                    }],
                }),
                &tokens,
            )
            .unwrap();
            assert_eq!(message.text, "请看这条");
            assert_eq!(message.quoted_text, Some(expected));
        }
    }

    #[tokio::test]
    async fn uploads_encrypted_files_and_sends_native_items_with_the_conversation_token() {
        use axum::{
            body::Bytes,
            extract::OriginalUri,
            http::{HeaderMap, Uri},
            routing::post,
            Json, Router,
        };

        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let address = listener.local_addr().unwrap();
        let base_url = format!("https://localhost:{}", address.port());
        let cdn_host = "novac2c.cdn.weixin.qq.com";
        let tls =
            rcgen::generate_simple_self_signed(vec!["localhost".into(), cdn_host.into()]).unwrap();
        let http = reqwest::Client::builder()
            .no_proxy()
            .https_only(true)
            .redirect(reqwest::redirect::Policy::none())
            .resolve(cdn_host, address)
            .tls_certs_only([reqwest::Certificate::from_der(tls.cert.der()).unwrap()])
            .build()
            .unwrap();
        let config = axum_server::tls_rustls::RustlsConfig::from_der(
            vec![tls.cert.der().to_vec()],
            tls.key_pair.serialize_der(),
        )
        .await
        .unwrap();
        let (api_requests, mut api) = mpsc::unbounded_channel();
        let (cdn_requests, mut cdn) = mpsc::unbounded_channel();
        let full_url = format!("https://{cdn_host}/signed-upload");
        let upload_param = "+abc/=&";
        let api_handler = post(
            move |OriginalUri(uri): OriginalUri, headers: HeaderMap, Json(body): Json<Value>| {
                let response = match uri.path() {
                    "/ilink/bot/getuploadurl" if body["media_type"] == 1 => {
                        json!({"upload_full_url": full_url, "upload_param": "must-not-use"})
                    }
                    "/ilink/bot/getuploadurl" => json!({"upload_param": upload_param}),
                    "/ilink/bot/getconfig" => json!({"ret": 0, "typing_ticket": "ticket"}),
                    _ => json!({"ret": 0}),
                };
                api_requests.send((uri, headers, body)).unwrap();
                async move { Json(response) }
            },
        );
        let cdn_handler = post(
            move |uri: Uri, headers: HeaderMap, body: Bytes| async move {
                cdn_requests.send((uri, headers, body)).unwrap();
                [("x-encrypted-param", "signed-download")]
            },
        );
        let app = Router::new()
            .route("/ilink/bot/getuploadurl", api_handler.clone())
            .route("/ilink/bot/sendmessage", api_handler.clone())
            .route("/ilink/bot/getconfig", api_handler.clone())
            .route("/ilink/bot/sendtyping", api_handler)
            .route("/signed-upload", cdn_handler.clone())
            .route("/c2c/upload", cdn_handler);
        let server = tokio::spawn(
            axum_server::from_tcp_rustls(listener, config).serve(app.into_make_service()),
        );
        let outbound = WechatOutbound {
            http: http.clone(),
            cdn_http: Ok(http),
            base_url: Ok(base_url),
            bot_token: "mock-bot-token".into(),
            bot_id: "bot".into(),
            session_expired: AtomicBool::new(false),
            typing_tickets: Mutex::default(),
            context_tokens: Mutex::default(),
        };
        outbound
            .context_tokens
            .lock()
            .insert("recipient", "cached-context");
        let mut target = ImOutboundTarget {
            chat_id: "recipient".into(),
            thread_id: None,
            is_group: false,
            reply_to_message_id: None,
            reply_token: Some("inbound-context".into()),
        };
        let png = BASE64_STANDARD
            .decode("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAIAAACQd1PeAAAADElEQVR4nGP4z8AAAAMBAQDJ/pLvAAAAAElFTkSuQmCC")
            .unwrap();
        let dir = tempfile::tempdir().unwrap();
        for (name, bytes, digest, size, media_type, item_type, reply_token, caption) in [
            (
                "t2i-card.PNG",
                png.as_slice(),
                "ee76702403cd15dbc71587365494cbe5",
                80,
                1,
                2,
                Some("inbound-context"),
                Some("说明"),
            ),
            (
                "test.txt",
                b"abc".as_slice(),
                "900150983cd24fb0d6963f7d28e17f72",
                16,
                3,
                4,
                None,
                None,
            ),
        ] {
            target.reply_token = reply_token.map(str::to_owned);
            let path = dir.path().join(name);
            tokio::fs::write(&path, bytes).await.unwrap();
            outbound
                .send_media_file(&target, &path, caption)
                .await
                .unwrap();
            let (uri, headers, upload) = api.try_recv().unwrap();
            assert_eq!(uri.path(), "/ilink/bot/getuploadurl");
            assert_eq!(headers["authorization"], "Bearer mock-bot-token");
            assert_eq!(headers["authorizationtype"], "ilink_bot_token");
            assert!(headers.contains_key("x-wechat-uin"));
            let key = upload["aeskey"].as_str().unwrap();
            let filekey = upload["filekey"].as_str().unwrap();
            for generated in [key, filekey] {
                assert_eq!(generated.len(), 32);
                assert!(generated
                    .bytes()
                    .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase()));
            }
            assert_eq!(
                upload,
                json!({
                    "filekey": filekey, "media_type": media_type, "to_user_id": "recipient",
                    "rawsize": bytes.len(), "rawfilemd5": digest, "filesize": size,
                    "no_need_thumb": true, "aeskey": key, "base_info": {"channel_version": CHANNEL_VERSION},
                })
            );
            let (uri, headers, ciphertext) = cdn.try_recv().unwrap();
            if media_type == 1 {
                assert_eq!(uri.path(), "/signed-upload");
                assert!(uri.query().is_none());
            } else {
                assert_eq!(uri.path(), "/c2c/upload");
                let query = url::form_urlencoded::parse(uri.query().unwrap().as_bytes())
                    .collect::<HashMap<_, _>>();
                assert_eq!(query["encrypted_query_param"], upload_param);
                assert_eq!(query["filekey"], filekey);
            }
            assert!(!headers.contains_key("authorization"));
            assert_eq!(headers["content-type"], "application/octet-stream");
            assert_eq!(ciphertext.len(), size);
            assert_eq!(
                decrypt_aes_128_ecb_pkcs7(&ciphertext, &decode_wechat_aes_key(key).unwrap())
                    .unwrap(),
                bytes
            );

            let (uri, _, body) = api.try_recv().unwrap();
            assert_eq!(uri.path(), "/ilink/bot/sendmessage");
            let message = &body["msg"];
            assert_eq!(
                message["context_token"],
                reply_token.unwrap_or("cached-context")
            );
            assert_eq!(message["to_user_id"], "recipient");
            assert_eq!(message["message_type"], 2);
            assert_eq!(message["message_state"], 2);
            let media = json!({
                "encrypt_query_param": "signed-download",
                "aes_key": BASE64_STANDARD.encode(key.as_bytes()), "encrypt_type": 1,
            });
            let expected_item = if media_type == 1 {
                json!({"type": item_type, "image_item": {"media": media, "mid_size": size}})
            } else {
                json!({"type": item_type, "file_item": {"media": media, "file_name": name, "len": "3"}})
            };
            assert_eq!(message["item_list"], json!([expected_item]));
            if let Some(caption) = caption {
                let (uri, _, body) = api.try_recv().unwrap();
                assert_eq!(uri.path(), "/ilink/bot/sendmessage");
                assert_eq!(body["msg"]["context_token"], "inbound-context");
                assert_eq!(
                    body["msg"]["item_list"],
                    json!([{"type": 1, "text_item": {"text": caption}}])
                );
            }
        }
        assert!(api.try_recv().is_err() && cdn.try_recv().is_err());
        let oversized = dir.path().join("oversized.png");
        std::fs::File::create(&oversized)
            .unwrap()
            .set_len(10 * 1024 * 1024 + 1)
            .unwrap();
        assert!(outbound
            .send_media_file(&target, &oversized, None)
            .await
            .unwrap_err()
            .contains("10 MiB"));
        assert!(api.try_recv().is_err() && cdn.try_recv().is_err());

        outbound.send_typing(&target).await;
        outbound.stop_typing(&target).await;
        let (uri, _, body) = api.try_recv().unwrap();
        assert_eq!(uri.path(), "/ilink/bot/getconfig");
        assert_eq!(body["context_token"], "cached-context");
        for status in [1, 2] {
            let (uri, _, body) = api.try_recv().unwrap();
            assert_eq!(uri.path(), "/ilink/bot/sendtyping");
            assert_eq!(body["typing_ticket"], "ticket");
            assert_eq!(body["status"], status);
        }
        server.abort();
    }
    #[test]
    fn only_trusted_https_origins_can_receive_ilink_credentials() {
        for url in [
            "https://ilinkai.weixin.qq.com/",
            "https://bot.wx.weixin.qq.com",
            "https://ilink.wechat.com",
        ] {
            assert_eq!(
                validate_wechat_base_url(url).unwrap(),
                url.trim_end_matches('/')
            );
        }
        for url in [
            "http://ilinkai.weixin.qq.com",
            "https://ilinkai.weixin.qq.com.evil.test",
            "https://evilweixin.qq.com",
            "https://evilwechat.com",
            "https://ilinkai.weixin.qq.com@evil.test",
            "https://evil.test@ilinkai.weixin.qq.com",
            "https://127.0.0.1",
            "https://[::1]",
            "https://evil.test/ilinkai.weixin.qq.com",
            "https://ilinkai.weixin.qq.com?redirect=https://evil.test",
        ] {
            assert!(validate_wechat_base_url(url).is_err(), "accepted {url}");
        }
    }

    #[tokio::test]
    async fn getupdates_recognizes_expired_sessions_in_either_error_field() {
        let response = |status: u16, body: Value| {
            reqwest::Response::from(
                http::Response::builder()
                    .status(status)
                    .body(body.to_string())
                    .unwrap(),
            )
        };
        for body in [
            json!({"ret": -14, "errcode": 0}),
            json!({"ret": 0, "errcode": -14, "msgs": null}),
        ] {
            for status in [200, 403] {
                let result = decode_get_updates(response(status, body.clone())).await;
                assert!(matches!(result, Err(PollError::SessionExpired)));
                assert_eq!(
                    result.err().unwrap().message(),
                    "微信登录会话已过期（errcode=-14），请重新扫码登录"
                );
            }
        }
        for body in [
            json!({"ret": -1, "errcode": 0}),
            json!({"ret": 0, "errcode": -2}),
        ] {
            assert!(matches!(
                decode_get_updates(response(200, body)).await,
                Err(PollError::Retry(_))
            ));
        }
        assert!(decode_get_updates(response(200, json!({"msgs": []})))
            .await
            .is_ok());
    }

    #[test]
    fn parses_both_cdn_query_fields_and_voice_fallback() {
        let msg = json!({
            "from_user_id": "user",
            "message_id": 42,
            "item_list": [
                {"type": 2, "image_item": {"aeskey": "image-key", "media": {"encrypt_query_param": "image-query"}}},
                {"type": 4, "file_item": {"file_name": "notes.txt", "media": {"encrypted_query_param": "file-query", "aes_key": "file-key"}}},
                {"type": 3, "voice_item": {"text": "   ", "media": {"encrypt_query_param": "voice-query", "aes_key": "voice-key"}}},
                {"type": 3, "voice_item": {"text": " transcript ", "media": {"encrypt_query_param": "not-needed", "aes_key": "key"}}},
                {"type": 5, "video_item": {"media": {"encrypted_query_param": "video-query", "aes_key": "video-key"}}}
            ]
        });
        let parsed = parse_wechat_message("im", &msg, &Mutex::default()).unwrap();
        assert_eq!(parsed.text, "transcript");
        assert!(parsed.attachments.is_empty());
        let media: Vec<_> = parsed
            .pending_attachments
            .iter()
            .map(|item| {
                (
                    item.kind.as_str(),
                    item.url_or_key.as_str(),
                    item.aes_key.as_deref(),
                )
            })
            .collect();
        assert_eq!(
            media,
            [
                ("image", "image-query", Some("image-key")),
                ("file", "file-query", Some("file-key")),
                ("voice", "voice-query", Some("voice-key")),
                ("video", "video-query", Some("video-key")),
            ]
        );
        assert_eq!(parsed.pending_attachments[1].file_name, "notes.txt");
    }

    #[test]
    fn context_cache_evicts_oldest_token_and_preserves_refreshed_token() {
        let context_tokens = Mutex::default();
        let record = |user: String, token: &str| {
            let msg = json!({"from_user_id": user, "context_token": token, "item_list": []});
            parse_wechat_message("im", &msg, &context_tokens);
        };
        for index in 0..512 {
            record(format!("user{index}"), "original");
        }
        record("user0".into(), "refreshed");
        record("new-user".into(), "new-token");

        let cache = context_tokens.lock();
        assert_eq!(cache.entries.len(), 512);
        assert_eq!(cache.get("user1"), None);
        assert_eq!(cache.get("user0").as_deref(), Some("refreshed"));
        assert_eq!(cache.get("user511").as_deref(), Some("original"));
        assert_eq!(cache.get("new-user").as_deref(), Some("new-token"));
    }

    #[test]
    fn wechat_upload_url_enforces_trusted_https_cdn_hosts() {
        for trusted in [
            "https://novac2c.cdn.weixin.qq.com/c2c/upload?sig=1",
            "https://media.wechat.com/upload",
            "https://upload.qpic.cn/put",
            "https://res.wechat.com/upload",
        ] {
            let url = wechat_upload_url(&json!({"upload_full_url": trusted}), "key").unwrap();
            assert_eq!(url.as_str(), trusted);
        }
        for untrusted in [
            "http://novac2c.cdn.weixin.qq.com/upload",
            "https://127.0.0.1/upload",
            "https://[::1]/upload",
            "https://localhost/upload",
            "https://evil.example/upload",
            "https://evilweixin.qq.com/upload",
            "https://novac2c.cdn.weixin.qq.com:8443/upload",
            "https://user@novac2c.cdn.weixin.qq.com/upload",
        ] {
            assert!(
                wechat_upload_url(&json!({"upload_full_url": untrusted}), "key").is_err(),
                "accepted {untrusted}"
            );
        }
    }
}
