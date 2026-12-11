//! Official QQ Bot API v2 WebSocket Gateway adapter (`api.sgroup.qq.com` / `bots.qq.com`).
//!
//! - OAuth2 `getAppAccessToken` with automatic refresh 60s before expiry (`Authorization: QQBot {token}`).
//! - WebSocket Gateway v2: OpCode 10 Hello -> OpCode 2 Identify (`GROUP_AND_C2C_EVENT = 1 << 25`)
//!   -> OpCode 0 READY + OpCode 1 Heartbeat + OpCode 6 Resume on reconnect.
//! - Handles `C2C_MESSAGE_CREATE` and `GROUP_AT_MESSAGE_CREATE` with attachment downloads.
//! - Replies via `/v2/users/{openid}/messages` & `/v2/groups/{group_openid}/messages` with incrementing `msg_seq`.

use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use aes_gcm::{
    aead::{Aead, KeyInit},
    Aes256Gcm, Nonce,
};
use base64::Engine as _;
use futures::{SinkExt, StreamExt};
use parking_lot::Mutex as SyncMutex;
use rand::RngCore;
use reqwest::StatusCode;
use serde_json::{json, Value};
use tokio::io::AsyncReadExt;
use tokio::sync::{mpsc, Mutex};
use tokio_tungstenite::tungstenite::Message as WsMessage;
use tokio_util::sync::CancellationToken;

use super::{
    platform_https_url, read_response_bytes_limited, save_inbox_media,
    ws::{backoff_delay, connect_wss},
    AdapterEvent, BoxFuture, ChannelRuntimeContext, ImOutboundClient, StreamHandle,
    IM_MAX_ATTACHMENT_BYTES, UNREDIRECTED_HTTP,
};
use crate::im::format::{
    flatten_markdown_tables, markdown_to_plain_text, render_qr_svg, split_markdown_chunks,
};
use crate::im::types::{
    ImChannelSecrets, ImChannelStatus, ImInboundAttachment, ImInboundMessage, ImOutboundTarget,
    ImPendingAttachment, ImPlatform, ImPlatformOptions, ImQrPollResult, ImQrStartResult,
    ImTestResult,
};

const QQ_TOKEN_ENDPOINT: &str = "https://bots.qq.com/app/getAppAccessToken";
const QQ_QR_CREATE_ENDPOINT: &str = "https://q.qq.com/lite/create_bind_task";
const QQ_QR_POLL_ENDPOINT: &str = "https://q.qq.com/lite/poll_bind_result";
const QQ_QR_CONNECT_BASE: &str = "https://q.qq.com/qqbot/openclaw/connect.html";
/// `GROUP_AND_C2C_EVENT` intent bitmask (`1 << 25 = 33554432`).
const INTENT_GROUP_AND_C2C: u64 = 1 << 25;
const MSG_SEQ_CAPACITY: usize = 1024;
const QQ_MAX_INLINE_MEDIA_BYTES: usize = 10 * 1024 * 1024;
const INVALID_ACCESS_TOKEN: i64 = 11244;

struct CachedQqToken {
    token: String,
    expires_at: Instant,
}

struct QqOutbound {
    http: reqwest::Client,
    api_base: String,
    app_id: String,
    app_secret: String,
    token_cache: Mutex<Option<Arc<CachedQqToken>>>,
    markdown_enabled: AtomicBool,
    /// Incrementing `msg_seq` counter per inbound `msg_id` (QQ deduplicates identical `(msg_id, msg_seq)`).
    msg_seqs: SyncMutex<MsgSequences>,
}

#[derive(Default)]
struct MsgSequence(AtomicU32);

type PassiveReply<'a> = Option<(&'a str, Arc<MsgSequence>)>;

impl MsgSequence {
    fn next_msg_seq(&self) -> u32 {
        self.0.fetch_add(1, Ordering::Relaxed) + 1
    }
}

#[derive(Default)]
struct MsgSequences {
    counters: HashMap<String, Arc<MsgSequence>>,
    order: VecDeque<String>,
}

impl MsgSequences {
    fn acquire(&mut self, msg_id: &str) -> Result<Arc<MsgSequence>, String> {
        if let Some(seq) = self.counters.get(msg_id) {
            return Ok(Arc::clone(seq));
        }
        if self.counters.len() == MSG_SEQ_CAPACITY {
            // An active reply keeps its counter alive across all of its REST requests.
            let oldest_idle = self
                .order
                .iter()
                .position(|id| Arc::strong_count(&self.counters[id]) == 1)
                .ok_or("QQ 并发回复已达上限，请稍后重试")?;
            if let Some(oldest) = self.order.remove(oldest_idle) {
                self.counters.remove(&oldest);
            }
        }
        let seq = Arc::new(MsgSequence::default());
        self.order.push_back(msg_id.to_string());
        self.counters.insert(msg_id.to_string(), Arc::clone(&seq));
        Ok(seq)
    }
}

fn qq_error_code(data: &Value) -> Option<i64> {
    ["err_code", "code"].iter().find_map(|field| {
        let value = data.get(field)?;
        value
            .as_i64()
            .or_else(|| value.as_str()?.parse().ok())
            .filter(|&code| code != 0)
    })
}

enum QqRequestError {
    Request(String),
    Rejected {
        operation: &'static str,
        status: StatusCode,
        code: Option<i64>,
        message: String,
    },
}

impl fmt::Display for QqRequestError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Request(message) => f.write_str(message),
            Self::Rejected {
                operation,
                status,
                code,
                message,
            } => write!(
                f,
                "{operation}被拒 (HTTP {status}, code={}): {message}",
                code.unwrap_or(0)
            ),
        }
    }
}

impl QqRequestError {
    fn message_rejection(&self) -> Option<(Option<i64>, &str)> {
        match self {
            Self::Rejected {
                status,
                code,
                message,
                ..
            } if (status.is_success() || status.is_client_error())
                && *status != StatusCode::UNAUTHORIZED
                && *status != StatusCode::TOO_MANY_REQUESTS
                && *code != Some(INVALID_ACCESS_TOKEN) =>
            {
                Some((*code, message))
            }
            _ => None,
        }
    }

    fn markdown_not_allowed(&self) -> bool {
        self.message_rejection().is_some_and(|(code, message)| {
            let message = message.to_ascii_lowercase();
            matches!(code, Some(50056 | 40034012 | 40034090))
                || (message.contains("markdown")
                    && ["不允许", "无权限", "没有权限", "permission", "not allowed"]
                        .iter()
                        .any(|reason| message.contains(reason)))
        })
    }

    fn passive_reply_expired(&self) -> bool {
        !self.markdown_not_allowed()
            && self.message_rejection().is_some_and(|(code, message)| {
                let message = message.to_ascii_lowercase();
                matches!(code, Some(304103 | 40034005 | 40034128))
                    || (["msg_id", "passive repl", "被动回复", "被动消息"]
                        .iter()
                        .any(|context| message.contains(context))
                        && [
                            "expired",
                            "limit exceeded",
                            "过期",
                            "超时",
                            "超限",
                            "超出",
                            "超过",
                        ]
                        .iter()
                        .any(|reason| message.contains(reason)))
            })
    }
}

fn qq_media_type(path: &Path) -> u8 {
    let extension = path.extension().and_then(|ext| ext.to_str()).unwrap_or("");
    match extension.to_ascii_lowercase().as_str() {
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" => 1,
        "mp4" => 2,
        _ => 4,
    }
}

fn qq_stream_chunks(text: &str) -> impl Iterator<Item = String> {
    // Leave room for the DONE newline and one extra newline on retry.
    split_markdown_chunks(
        &flatten_markdown_tables(text),
        ImPlatform::Qq.max_text_chars() - 2,
    )
    .into_iter()
}

impl QqOutbound {
    async fn access_token(&self) -> Result<Arc<CachedQqToken>, String> {
        let mut guard = self.token_cache.lock().await;
        if let Some(ref cached) = *guard {
            if Instant::now() + Duration::from_secs(60) < cached.expires_at {
                return Ok(Arc::clone(cached));
            }
        }
        let resp = self
            .http
            .post(QQ_TOKEN_ENDPOINT)
            .timeout(Duration::from_secs(15))
            .json(&json!({
                "appId": self.app_id,
                "clientSecret": self.app_secret,
            }))
            .send()
            .await
            .map_err(|e| format!("获取 QQ Bot access_token 失败: {e}"))?;
        let status = resp.status();
        let data: Value = resp
            .json()
            .await
            .map_err(|e| format!("解析 QQ Bot 鉴权响应失败: {e}"))?;
        let token = data
            .get("access_token")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty());
        let Some(token) = token.filter(|_| status.is_success() && qq_error_code(&data).is_none())
        else {
            let msg = data
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("请检查 AppID 与 AppSecret");
            return Err(format!("QQ Bot 鉴权失败 (HTTP {status}): {msg}"));
        };
        let expires_in = data
            .get("expires_in")
            .and_then(|v| {
                v.as_u64()
                    .or_else(|| v.as_str().and_then(|s| s.parse::<u64>().ok()))
            })
            .unwrap_or(7200);
        let token = Arc::new(CachedQqToken {
            token: token.to_string(),
            expires_at: Instant::now() + Duration::from_secs(expires_in),
        });
        *guard = Some(Arc::clone(&token));
        Ok(token)
    }

    async fn invalidate_token(&self, rejected: &Arc<CachedQqToken>) {
        let mut cache = self.token_cache.lock().await;
        if cache
            .as_ref()
            .is_some_and(|cached| Arc::ptr_eq(cached, rejected))
        {
            *cache = None;
        }
    }

    async fn request_json(
        &self,
        request: impl Fn() -> reqwest::RequestBuilder,
        operation: &'static str,
    ) -> Result<Value, QqRequestError> {
        let mut retry = true;
        loop {
            let token = self.access_token().await.map_err(QqRequestError::Request)?;
            let resp = request()
                .header("Authorization", format!("QQBot {}", token.token))
                .send()
                .await
                .map_err(|e| {
                    QqRequestError::Request(format!("{operation}失败: {}", e.without_url()))
                })?;
            let status = resp.status();
            let data: Value = if status == reqwest::StatusCode::UNAUTHORIZED {
                Value::Null
            } else {
                resp.json().await.unwrap_or(Value::Null)
            };
            let code = qq_error_code(&data);
            if status == reqwest::StatusCode::UNAUTHORIZED || code == Some(INVALID_ACCESS_TOKEN) {
                self.invalidate_token(&token).await;
                if retry {
                    retry = false;
                    continue;
                }
            }
            if !status.is_success() || code.is_some() {
                return Err(QqRequestError::Rejected {
                    operation,
                    status,
                    code,
                    message: ["message", "err_msg", "errmsg"]
                        .iter()
                        .find_map(|key| data.get(key)?.as_str())
                        .unwrap_or("unknown")
                        .to_owned(),
                });
            }
            return Ok(data);
        }
    }

    async fn post_json(
        &self,
        url: &str,
        body: &Value,
        timeout: Duration,
        operation: &'static str,
    ) -> Result<Value, QqRequestError> {
        self.request_json(
            || self.http.post(url).timeout(timeout).json(body),
            operation,
        )
        .await
    }

    fn target_url(&self, target: &ImOutboundTarget, resource: &str) -> Result<String, String> {
        let chat_id = target.chat_id.trim();
        if chat_id.is_empty() || matches!(chat_id, "." | "..") {
            return Err("无效的 QQ 目标会话 ID".into());
        }
        let scope = if target.is_group { "groups" } else { "users" };
        let mut url =
            reqwest::Url::parse(&self.api_base).map_err(|_| "无效的 QQ API 地址".to_string())?;
        url.path_segments_mut()
            .map_err(|_| "无效的 QQ API 地址".to_string())?
            .pop_if_empty()
            .extend(["v2", scope, chat_id, resource]);
        Ok(url.into())
    }

    fn passive_reply<'a>(&self, target: &'a ImOutboundTarget) -> Result<PassiveReply<'a>, String> {
        target
            .reply_token
            .as_deref()
            .filter(|id| !id.is_empty())
            .map(|id| self.msg_seqs.lock().acquire(id).map(|seq| (id, seq)))
            .transpose()
    }

    async fn post_message(
        &self,
        url: &str,
        mut body: Value,
        reply: &mut PassiveReply<'_>,
    ) -> Result<(), QqRequestError> {
        body["msg_seq"] = json!(1);
        if let Some((id, seq)) = reply.as_ref() {
            body["msg_id"] = json!(id);
            body["msg_seq"] = json!(seq.next_msg_seq());
        }
        let timeout = Duration::from_secs(20);
        match self.post_json(url, &body, timeout, "QQ 发送消息").await {
            Err(err) if reply.is_some() && err.passive_reply_expired() => {
                *reply = None;
                body.as_object_mut().unwrap().remove("msg_id");
                body["msg_seq"] = json!(1);
                self.post_json(url, &body, timeout, "QQ 主动发送消息")
                    .await?;
                Ok(())
            }
            result => result.map(|_| ()),
        }
    }

    async fn send_plain_text(
        &self,
        url: &str,
        reply: &mut PassiveReply<'_>,
        text: &str,
    ) -> Result<(), String> {
        let formatted = markdown_to_plain_text(text);
        for chunk in split_markdown_chunks(&formatted, ImPlatform::Qq.max_text_chars()) {
            self.post_message(url, json!({ "content": chunk, "msg_type": 0 }), reply)
                .await
                .map_err(|err| err.to_string())?;
        }
        Ok(())
    }

    async fn post_stream_chunk(
        &self,
        target: &ImOutboundTarget,
        handle: Option<&StreamHandle>,
        content: &str,
        done: bool,
    ) -> Result<(u32, Value), String> {
        let (msg_id, seq) = self
            .passive_reply(target)?
            .ok_or("QQ 流式回复需要有效的 msg_id")?;
        let url = self.target_url(target, "stream_messages")?;
        let mut content = content.to_owned();
        if done && !content.ends_with('\n') {
            content.push('\n');
        }
        let (msg_seq, stream_msg_id) = match handle {
            Some(handle) => match handle.platform_id.split_once(':') {
                Some((seq_str, sid)) => (
                    seq_str
                        .parse::<u32>()
                        .unwrap_or_else(|_| seq.next_msg_seq()),
                    Some(sid),
                ),
                None => (seq.next_msg_seq(), Some(handle.platform_id.as_str())),
            },
            None => (seq.next_msg_seq(), None),
        };
        let mut body = json!({
            "input_mode": "replace",
            "input_state": if done { 10 } else { 1 },
            "content_type": "markdown",
            "content_raw": content,
            "msg_id": msg_id,
            "msg_seq": msg_seq,
            "index": handle.map_or(0, |handle| handle.draft_id),
        });
        if let Some(sid) = stream_msg_id {
            body["stream_msg_id"] = json!(sid);
        }

        let post = async |body: &Value| {
            self.post_json(&url, body, Duration::from_secs(20), "QQ 发送流式消息")
                .await
        };
        let mut result = post(&body).await;
        if result.as_ref().err().is_some_and(|err| {
            err.message_rejection()
                .is_some_and(|(_, message)| message.contains("流式消息md分片需要"))
        }) {
            content.push('\n');
            body["content_raw"] = json!(content);
            result = post(&body).await;
        }
        result.map(|data| (msg_seq, data)).map_err(|err| {
            if err.markdown_not_allowed() {
                self.markdown_enabled.store(false, Ordering::Relaxed);
            }
            err.to_string()
        })
    }

    async fn fetch_gateway_url(&self) -> Result<String, String> {
        let url = format!("{}/gateway", self.api_base);
        let data = self
            .request_json(
                || self.http.get(&url).timeout(Duration::from_secs(15)),
                "获取 QQ Gateway 地址",
            )
            .await
            .map_err(|err| err.to_string())?;
        data.get("url")
            .and_then(Value::as_str)
            .map(str::to_string)
            .ok_or_else(|| {
                "获取 QQ Gateway 失败: 未返回 gateway url（请确认 QQ 开放平台已配置 IP 白名单或沙箱权限）".into()
            })
    }
}

impl ImOutboundClient for QqOutbound {
    fn platform(&self) -> ImPlatform {
        ImPlatform::Qq
    }

    fn supports_markdown(&self) -> bool {
        self.markdown_enabled.load(Ordering::Relaxed)
    }

    fn send_text<'a>(
        &'a self,
        target: &'a ImOutboundTarget,
        text: &'a str,
    ) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            if text.trim().is_empty() {
                return Ok(());
            }
            let url = self.target_url(target, "messages")?;
            let mut reply = self.passive_reply(target)?;
            if !self.supports_markdown() {
                return self.send_plain_text(&url, &mut reply, text).await;
            }
            let formatted = flatten_markdown_tables(text);
            for (index, chunk) in split_markdown_chunks(&formatted, ImPlatform::Qq.max_text_chars())
                .into_iter()
                .enumerate()
            {
                if self.supports_markdown() {
                    let body = json!({ "markdown": { "content": chunk }, "msg_type": 2 });
                    match self.post_message(&url, body, &mut reply).await {
                        Ok(()) => continue,
                        Err(err) if err.markdown_not_allowed() => {
                            self.markdown_enabled.store(false, Ordering::Relaxed);
                        }
                        Err(err) => return Err(err.to_string()),
                    }
                }
                if index == 0 {
                    // Render the full source while no chunk has been delivered, so inline
                    // markup spanning the original chunk boundary stays intact for cleaning.
                    return self.send_plain_text(&url, &mut reply, text).await;
                }
                self.send_plain_text(&url, &mut reply, &chunk).await?;
            }
            Ok(())
        })
    }

    fn start_stream<'a>(
        &'a self,
        target: &'a ImOutboundTarget,
        initial_text: &'a str,
    ) -> BoxFuture<'a, Result<Option<StreamHandle>, String>> {
        Box::pin(async move {
            if target.is_group
                || !self.supports_markdown()
                || target.reply_token.as_deref().is_none_or(str::is_empty)
            {
                return Ok(None);
            }
            let Some(preview) = qq_stream_chunks(initial_text).next() else {
                return Ok(None);
            };
            let Ok((msg_seq, data)) = self.post_stream_chunk(target, None, &preview, false).await
            else {
                return Ok(None);
            };
            let stream_id = ["id", "stream_msg_id"]
                .iter()
                .find_map(|field| data.get(field)?.as_str().filter(|id| !id.is_empty()));
            Ok(stream_id.map(|id| StreamHandle {
                platform_id: format!("{msg_seq}:{id}"),
                draft_id: 0,
                used_fallback_message: false,
            }))
        })
    }

    fn update_stream<'a>(
        &'a self,
        target: &'a ImOutboundTarget,
        handle: &'a mut StreamHandle,
        full_text: &'a str,
    ) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            let Some(preview) = qq_stream_chunks(full_text).next() else {
                return Ok(());
            };
            handle.draft_id += 1;
            self.post_stream_chunk(target, Some(handle), &preview, false)
                .await
                .map(|_| ())
        })
    }

    fn finish_stream<'a>(
        &'a self,
        target: &'a ImOutboundTarget,
        mut handle: StreamHandle,
        final_text: &'a str,
    ) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            let mut chunks = qq_stream_chunks(final_text);
            let first = chunks.next();
            handle.draft_id += 1;
            if let Err(err) = self
                .post_stream_chunk(
                    target,
                    Some(&handle),
                    first.as_deref().unwrap_or("（已处理）"),
                    true,
                )
                .await
            {
                if final_text.trim().is_empty() {
                    return Err(err);
                }
                return self.send_text(target, final_text).await;
            }
            for chunk in chunks {
                self.send_text(target, &chunk).await?;
            }
            Ok(())
        })
    }

    fn send_media_file<'a>(
        &'a self,
        target: &'a ImOutboundTarget,
        file_path: &'a Path,
        caption: Option<&'a str>,
    ) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            let file = tokio::fs::File::open(file_path)
                .await
                .map_err(|err| format!("读取 QQ 附件失败: {err}"))?;
            let mut bytes = Vec::new();
            file.take(QQ_MAX_INLINE_MEDIA_BYTES as u64 + 1)
                .read_to_end(&mut bytes)
                .await
                .map_err(|err| format!("读取 QQ 附件失败: {err}"))?;
            if bytes.len() > QQ_MAX_INLINE_MEDIA_BYTES {
                return Err("QQ 内联附件大小不能超过 10 MiB".into());
            }

            let file_type = qq_media_type(file_path);
            let mut upload = json!({
                "file_type": file_type,
                "file_data": base64::engine::general_purpose::STANDARD.encode(bytes),
                "srv_send_msg": false,
            });
            if file_type == 4 {
                if let Some(name) = file_path.file_name() {
                    upload["file_name"] = json!(name.to_string_lossy());
                }
            }
            let mut reply = self.passive_reply(target)?;
            let files_url = self.target_url(target, "files")?;
            let data = self
                .post_json(&files_url, &upload, Duration::from_secs(60), "QQ 上传附件")
                .await
                .map_err(|err| err.to_string())?;
            let file_info = data["file_info"]
                .as_str()
                .filter(|info| !info.is_empty())
                .ok_or("QQ 上传附件响应缺少 file_info")?;
            let mut message = json!({
                "msg_type": 7,
                "media": { "file_info": file_info },
            });
            if let Some(caption) = caption.filter(|caption| !caption.trim().is_empty()) {
                message["content"] = json!(caption);
            }
            let messages_url = self.target_url(target, "messages")?;
            self.post_message(&messages_url, message, &mut reply)
                .await
                .map_err(|err| err.to_string())
        })
    }

    fn download_pending_attachment<'a>(
        &'a self,
        pending: &'a ImPendingAttachment,
        inbox_dir: &'a Path,
    ) -> BoxFuture<'a, Result<Option<ImInboundAttachment>, String>> {
        Box::pin(async move {
            let url = validate_qq_attachment_url(&pending.url_or_key)?;
            let resp = UNREDIRECTED_HTTP
                .get()
                .get(url)
                .timeout(Duration::from_secs(20))
                .send()
                .await
                .map_err(|e| format!("QQ 附件下载失败: {}", e.without_url()))?;
            if !resp.status().is_success() {
                return Err(format!("QQ 附件下载失败 (HTTP {})", resp.status()));
            }
            let bytes = read_response_bytes_limited(resp, IM_MAX_ATTACHMENT_BYTES).await?;
            let saved = save_inbox_media(inbox_dir, &pending.file_name, &bytes).await?;
            Ok(Some(ImInboundAttachment {
                file_name: pending.file_name.clone(),
                local_path: saved.to_string_lossy().into_owned(),
                mime_type: pending.mime_type.clone(),
            }))
        })
    }
}

fn validate_qq_attachment_url(raw: &str) -> Result<reqwest::Url, String> {
    if !raw.starts_with("https://") {
        return Err("QQ 附件地址必须使用 https://".into());
    }
    let url = platform_https_url(raw).ok_or("无效的 QQ 附件 HTTPS 地址")?;
    let trusted = url.host_str().is_some_and(|host| {
        [
            ".qq.com",
            ".qq.com.cn",
            ".qpic.cn",
            ".qlogo.cn",
            ".gtimg.cn",
        ]
        .iter()
        .any(|suffix| host.ends_with(suffix))
    });
    if !trusted {
        return Err("QQ 附件地址不在受信任的 QQ CDN 域名范围内".into());
    }
    Ok(url)
}

pub async fn test_connection(
    http: &reqwest::Client,
    secrets: &ImChannelSecrets,
    options: &ImPlatformOptions,
) -> ImTestResult {
    let client = QqOutbound {
        http: http.clone(),
        api_base: options.qq_api_base().to_string(),
        app_id: secrets.app_id.as_deref().unwrap_or("").trim().to_string(),
        app_secret: secrets
            .app_secret
            .as_deref()
            .unwrap_or("")
            .trim()
            .to_string(),
        token_cache: Mutex::new(None),
        markdown_enabled: AtomicBool::new(options.effective_qq_markdown()),
        msg_seqs: SyncMutex::default(),
    };
    match client.fetch_gateway_url().await {
        Ok(_url) => ImTestResult {
            ok: true,
            message: format!(
                "QQ Bot 鉴权与 Gateway 协商成功（{}）",
                if options.qq_sandbox {
                    "沙箱环境"
                } else {
                    "正式环境"
                }
            ),
            bot_username: Some(client.app_id.clone()),
        },
        Err(err) => ImTestResult {
            ok: false,
            message: err,
            bot_username: None,
        },
    }
}

pub fn spawn(
    ctx: ChannelRuntimeContext,
    events_tx: mpsc::UnboundedSender<AdapterEvent>,
    cancel: CancellationToken,
) -> Arc<dyn ImOutboundClient> {
    let outbound = Arc::new(QqOutbound {
        http: ctx.http.clone(),
        api_base: ctx.config.platform_options.qq_api_base().to_string(),
        app_id: ctx
            .secrets
            .app_id
            .as_deref()
            .unwrap_or("")
            .trim()
            .to_string(),
        app_secret: ctx
            .secrets
            .app_secret
            .as_deref()
            .unwrap_or("")
            .trim()
            .to_string(),
        token_cache: Mutex::new(None),
        markdown_enabled: AtomicBool::new(ctx.config.platform_options.effective_qq_markdown()),
        msg_seqs: SyncMutex::default(),
    });
    let channel_id = ctx.config.id.clone();
    let runner_out = Arc::clone(&outbound);

    tauri::async_runtime::spawn(async move {
        let mut attempt = 0u32;
        let mut session_id: Option<String> = None;
        let mut last_seq: Option<u64> = None;

        loop {
            if cancel.is_cancelled() {
                break;
            }
            let _ = events_tx.send(AdapterEvent::Status {
                status: if attempt == 0 {
                    ImChannelStatus::Connecting
                } else {
                    ImChannelStatus::Reconnecting
                },
                error: None,
                bot_username: Some(runner_out.app_id.clone()),
                reconnect_attempt: attempt,
            });
            match run_qq_session(
                &channel_id,
                &runner_out,
                &events_tx,
                &cancel,
                &mut attempt,
                &mut session_id,
                &mut last_seq,
            )
            .await
            {
                Ok(()) => break,
                Err(error) => {
                    let (status, message) = match error {
                        SessionError::Retry(message) => (ImChannelStatus::Reconnecting, message),
                        SessionError::Closed(code) => {
                            if non_resumable_close(code) {
                                session_id = None;
                                last_seq = None;
                            }
                            match code {
                                4004 => (
                                    ImChannelStatus::Error,
                                    "QQ Gateway access_token 无效 (4004)，将刷新凭证并重连".into(),
                                ),
                                4914 => (
                                    ImChannelStatus::Error,
                                    "QQ 机器人已下线 (4914)，请检查开放平台状态与沙箱配置".into(),
                                ),
                                4915 => (
                                    ImChannelStatus::Error,
                                    "QQ 机器人已被封禁 (4915)，请检查开放平台状态".into(),
                                ),
                                _ => (
                                    ImChannelStatus::Reconnecting,
                                    format!("QQ Gateway 收到 Close 帧 (code={code})"),
                                ),
                            }
                        }
                    };
                    attempt = attempt.saturating_add(1);
                    let _ = events_tx.send(AdapterEvent::Status {
                        status,
                        error: Some(message),
                        bot_username: Some(runner_out.app_id.clone()),
                        reconnect_attempt: attempt,
                    });
                    tokio::select! {
                        _ = cancel.cancelled() => break,
                        _ = tokio::time::sleep(backoff_delay(attempt)) => {}
                    }
                }
            }
        }
        let _ = events_tx.send(AdapterEvent::Status {
            status: ImChannelStatus::Disconnected,
            error: None,
            bot_username: Some(runner_out.app_id.clone()),
            reconnect_attempt: 0,
        });
    });

    outbound
}

enum SessionError {
    Retry(String),
    Closed(u16),
}

impl From<String> for SessionError {
    fn from(message: String) -> Self {
        Self::Retry(message)
    }
}

fn non_resumable_close(code: u16) -> bool {
    matches!(code, 4004 | 4009 | 4914 | 4915)
}

async fn run_qq_session(
    channel_id: &str,
    client: &QqOutbound,
    events_tx: &mpsc::UnboundedSender<AdapterEvent>,
    cancel: &CancellationToken,
    attempt: &mut u32,
    session_id: &mut Option<String>,
    last_seq: &mut Option<u64>,
) -> Result<(), SessionError> {
    let Some(ws_url) = cancel.run_until_cancelled(client.fetch_gateway_url()).await else {
        return Ok(());
    };
    let ws_url = ws_url?;
    let Some(ws_stream) = cancel.run_until_cancelled(connect_wss(&ws_url)).await else {
        return Ok(());
    };
    let ws_stream = ws_stream?;
    let (mut ws_sink, mut ws_source) = ws_stream.split();

    let mut heartbeat_ms: u64 = 41250;
    let mut heartbeat = tokio::time::interval(Duration::from_millis(heartbeat_ms));
    heartbeat.tick().await;
    let mut heartbeat_active = false;
    let mut heartbeat_acked = true;
    let mut socket_token = None;

    loop {
        tokio::select! {
            _ = cancel.cancelled() => {
                let _ = ws_sink.close().await;
                return Ok(());
            }
            _ = heartbeat.tick(), if heartbeat_active => {
                if !heartbeat_acked {
                    return Err(SessionError::Retry("QQ Gateway 心跳确认超时".into()));
                }
                let hb = json!({ "op": 1, "d": *last_seq });
                ws_sink
                    .send(WsMessage::Text(hb.to_string().into()))
                    .await
                    .map_err(|e| format!("QQ Gateway 心跳发送失败: {e}"))?;
                heartbeat_acked = false;
            }
            next = ws_source.next() => {
                let Some(msg) = next else {
                    return Err(SessionError::Retry("QQ Gateway 长连接已关闭".into()));
                };
                let txt = match msg.map_err(|e| format!("QQ Gateway 读取失败: {e}"))? {
                    WsMessage::Text(txt) => txt,
                    WsMessage::Ping(payload) => {
                        ws_sink.send(WsMessage::Pong(payload)).await
                            .map_err(|e| format!("QQ Gateway 心跳响应失败: {e}"))?;
                        continue;
                    }
                    WsMessage::Close(Some(frame)) => {
                        let code = u16::from(frame.code);
                        if matches!(code, 4004 | 4914) {
                            if let Some(token) = &socket_token {
                                client.invalidate_token(token).await;
                            } else {
                                *client.token_cache.lock().await = None;
                            }
                        }
                        return Err(SessionError::Closed(code));
                    }
                    WsMessage::Close(None) => return Err(SessionError::Retry("QQ Gateway 收到 Close 帧".into())),
                    _ => continue,
                };
                let Ok(payload) = serde_json::from_str::<Value>(&txt) else {
                    continue;
                };
                if let Some(s) = payload.get("s").and_then(Value::as_u64) {
                    *last_seq = Some(s);
                }
                let op = payload.get("op").and_then(Value::as_u64).unwrap_or(99);
                match op {
                    10 => {
                        // Hello: configure heartbeat & send Identify (or Resume).
                        if let Some(ms) = payload.pointer("/d/heartbeat_interval").and_then(Value::as_u64) {
                            heartbeat_ms = ms.max(5000);
                            heartbeat = tokio::time::interval(Duration::from_millis(heartbeat_ms));
                            heartbeat.tick().await;
                        }
                        heartbeat_active = true;
                        let Some(token) = cancel.run_until_cancelled(client.access_token()).await
                        else {
                            let _ = ws_sink.close().await;
                            return Ok(());
                        };
                        let token = token?;
                        let auth_frame = if let (Some(ref sid), Some(seq)) = (session_id.as_ref(), *last_seq) {
                            json!({
                                "op": 6,
                                "d": {
                                    "token": format!("QQBot {}", token.token),
                                    "session_id": sid,
                                    "seq": seq,
                                }
                            })
                        } else {
                            json!({
                                "op": 2,
                                "d": {
                                    "token": format!("QQBot {}", token.token),
                                    "intents": INTENT_GROUP_AND_C2C,
                                    "shard": [0, 1],
                                    "properties": {
                                        "$os": std::env::consts::OS,
                                        "$browser": "kivio",
                                        "$device": "kivio",
                                    }
                                }
                            })
                        };
                        socket_token = Some(token);
                        ws_sink
                            .send(WsMessage::Text(auth_frame.to_string().into()))
                            .await
                            .map_err(|e| format!("QQ Gateway 鉴权发送失败: {e}"))?;
                    }
                    11 => heartbeat_acked = true,
                    7 => {
                        // Reconnect requested by server; keep session_id/seq for Resume.
                        return Err(SessionError::Retry("QQ Gateway 要求重连".into()));
                    }
                    9 => {
                        // Invalid session: clear resume state and reconnect fresh.
                        *session_id = None;
                        *last_seq = None;
                        return Err(SessionError::Retry("QQ Gateway 会话失效，将重新鉴权".into()));
                    }
                    0 => {
                        // Dispatch event
                        let event_name = payload.get("t").and_then(Value::as_str).unwrap_or("");
                        let d = payload.get("d").cloned().unwrap_or(Value::Null);
                        match event_name {
                            "READY" => {
                                *attempt = 0;
                                if let Some(sid) = d.get("session_id").and_then(Value::as_str) {
                                    *session_id = Some(sid.to_string());
                                }
                                let uname = d
                                    .pointer("/user/username")
                                    .and_then(Value::as_str)
                                    .map(str::to_string)
                                    .or_else(|| Some(client.app_id.clone()));
                                let _ = events_tx.send(AdapterEvent::Status {
                                    status: ImChannelStatus::Connected,
                                    error: None,
                                    bot_username: uname,
                                    reconnect_attempt: 0,
                                });
                            }
                            "RESUMED" => {
                                *attempt = 0;
                                let _ = events_tx.send(AdapterEvent::Status {
                                    status: ImChannelStatus::Connected,
                                    error: None,
                                    bot_username: Some(client.app_id.clone()),
                                    reconnect_attempt: 0,
                                });
                            }
                            "C2C_MESSAGE_CREATE" | "GROUP_AT_MESSAGE_CREATE" => {
                                if let Some(inbound) = parse_qq_event(channel_id, event_name, &d) {
                                    let _ = events_tx.send(AdapterEvent::Inbound(inbound));
                                }
                            }
                            _ => {}
                        }
                    }
                    _ => {}
                }
            }
        }
    }
}

fn parse_qq_event(channel_id: &str, event_name: &str, d: &Value) -> Option<ImInboundMessage> {
    let is_group = event_name == "GROUP_AT_MESSAGE_CREATE";
    let msg_id = d.get("id").and_then(Value::as_str)?.to_string();
    let text = d
        .get("content")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let sender_id = d
        .pointer("/author/user_openid")
        .or_else(|| d.pointer("/author/member_openid"))
        .or_else(|| d.pointer("/author/id"))
        .and_then(Value::as_str)?
        .to_string();
    let chat_id = if is_group {
        d.get("group_openid")
            .or_else(|| d.get("group_id"))
            .and_then(Value::as_str)?
            .to_string()
    } else {
        sender_id.clone()
    };

    let mut pending_attachments = Vec::new();
    if let Some(atts) = d.get("attachments").and_then(Value::as_array) {
        for att in atts {
            if let Some(url) = att
                .get("url")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            {
                pending_attachments.push(ImPendingAttachment {
                    file_name: att
                        .get("filename")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .unwrap_or("qq_attachment.bin")
                        .into(),
                    mime_type: att
                        .get("content_type")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                    url_or_key: url.to_string(),
                    aes_key: None,
                    kind: "file".into(),
                    extra: Value::Null,
                });
            }
        }
    }
    if !is_group && text.is_empty() && pending_attachments.is_empty() {
        return None;
    }

    Some(ImInboundMessage {
        pending_attachments,
        channel_id: channel_id.to_string(),
        platform: ImPlatform::Qq,
        platform_message_id: msg_id.clone(),
        chat_id: chat_id.clone(),
        thread_key: format!("qq:{}:{chat_id}", if is_group { "g" } else { "c" }),
        thread_id: None,
        is_group,
        mentioned_bot: true,
        is_at_all: false,
        quoted_text: None,
        quoted_sender: None,
        sender_id,
        sender_name: None,
        text,
        attachments: Vec::new(),
        reply_token: Some(msg_id),
        action_payload: None,
    })
}

/// Start QQ official QR code bot creation/binding session (`q.qq.com/lite/create_bind_task`).
pub async fn start_qr_bind(
    http: &reqwest::Client,
) -> Result<(ImQrStartResult, String, String), String> {
    let mut key_bytes = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut key_bytes);
    let key_b64 = base64::engine::general_purpose::STANDARD.encode(key_bytes);

    let resp = http
        .post(QQ_QR_CREATE_ENDPOINT)
        .header("Accept", "application/json")
        .timeout(Duration::from_secs(12))
        .json(&json!({ "key": key_b64 }))
        .send()
        .await
        .map_err(|e| format!("发起 QQ 扫码绑定失败: {e}"))?;
    let status = resp.status();
    let data: Value = resp
        .json()
        .await
        .map_err(|e| format!("解析 QQ 扫码响应失败 ({status}): {e}"))?;
    if !status.is_success() || data["retcode"].as_i64() != Some(0) {
        let msg = data["msg"].as_str().unwrap_or("create_bind_task failed");
        return Err(format!("生成 QQ 绑定二维码失败 ({status}): {msg}"));
    }
    let task_id = data["data"]["task_id"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "QQ 扫码接口未返回 task_id".to_string())?
        .to_string();

    let mut connect_url = reqwest::Url::parse(QQ_QR_CONNECT_BASE)
        .map_err(|e| format!("构造 QQ 绑定链接失败: {e}"))?;
    connect_url
        .query_pairs_mut()
        .append_pair("task_id", &task_id)
        .append_pair("_wv", "2");
    let qr_url = connect_url.to_string();
    let qr_svg = render_qr_svg(&qr_url)?;

    let session_id = format!("qqqr_{}", uuid::Uuid::new_v4().simple());
    Ok((
        ImQrStartResult {
            session_id,
            qr_url,
            qr_svg,
            expires_in_secs: 300,
        },
        task_id,
        key_b64,
    ))
}

/// Poll QQ QR code bind status (`q.qq.com/lite/poll_bind_result`) and decrypt `AppSecret` via AES-256-GCM.
pub async fn poll_qr_bind(http: &reqwest::Client, task_id: &str, key_b64: &str) -> ImQrPollResult {
    let resp = match http
        .post(QQ_QR_POLL_ENDPOINT)
        .header("Accept", "application/json")
        .timeout(Duration::from_secs(12))
        .json(&json!({ "task_id": task_id }))
        .send()
        .await
    {
        Ok(r) => r,
        Err(err) => {
            return ImQrPollResult {
                status: "error".into(),
                message: Some(format!("轮询 QQ 扫码状态失败: {err}")),
                secrets: None,
                platform_options: None,
                suggested_name: None,
            };
        }
    };
    let status = resp.status();
    let data: Value = match resp.json().await {
        Ok(v) => v,
        Err(err) => {
            return ImQrPollResult {
                status: "error".into(),
                message: Some(format!("解析 QQ 扫码状态失败 ({status}): {err}")),
                secrets: None,
                platform_options: None,
                suggested_name: None,
            };
        }
    };
    if !status.is_success() {
        return ImQrPollResult {
            status: "error".into(),
            message: Some(format!("轮询 QQ 扫码状态异常 ({status})")),
            secrets: None,
            platform_options: None,
            suggested_name: None,
        };
    }
    parse_qq_bind_poll(&data, key_b64)
}

fn parse_qq_bind_poll(data: &Value, key_b64: &str) -> ImQrPollResult {
    if data["retcode"].as_i64() != Some(0) {
        let msg = data["msg"].as_str().unwrap_or("poll_bind_result failed");
        return ImQrPollResult {
            status: "error".into(),
            message: Some(format!("查询 QQ 绑定结果失败: {msg}")),
            secrets: None,
            platform_options: None,
            suggested_name: None,
        };
    }
    let payload = &data["data"];
    match payload["status"].as_i64() {
        Some(0) => ImQrPollResult {
            status: "pending".into(),
            message: Some("等待手机 QQ 扫码…".into()),
            secrets: None,
            platform_options: None,
            suggested_name: None,
        },
        Some(1) => ImQrPollResult {
            status: "scanned".into(),
            message: Some("已扫码，请在手机 QQ 上确认授权或创建机器人…".into()),
            secrets: None,
            platform_options: None,
            suggested_name: None,
        },
        Some(2) => {
            let app_id = payload["bot_appid"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .or_else(|| payload["bot_appid"].as_u64().map(|n| n.to_string()))
                .unwrap_or_default();
            let enc_secret = payload["bot_encrypt_secret"]
                .as_str()
                .map(str::trim)
                .unwrap_or("");
            if app_id.is_empty() || enc_secret.is_empty() {
                return ImQrPollResult {
                    status: "error".into(),
                    message: Some("QQ 绑定完成但未返回完整 AppID / 密钥".into()),
                    secrets: None,
                    platform_options: None,
                    suggested_name: None,
                };
            }
            match decrypt_qq_bind_secret(enc_secret, key_b64) {
                Ok(app_secret) => ImQrPollResult {
                    status: "confirmed".into(),
                    message: Some("QQ 机器人绑定成功，已自动回填 AppID 与 AppSecret".into()),
                    secrets: Some(ImChannelSecrets {
                        app_id: Some(app_id.clone()),
                        app_secret: Some(app_secret),
                        ..Default::default()
                    }),
                    platform_options: None,
                    suggested_name: Some(format!("QQ 机器人 ({app_id})")),
                },
                Err(err) => ImQrPollResult {
                    status: "error".into(),
                    message: Some(err),
                    secrets: None,
                    platform_options: None,
                    suggested_name: None,
                },
            }
        }
        Some(3) => ImQrPollResult {
            status: "expired".into(),
            message: Some("二维码已过期，请重新生成".into()),
            secrets: None,
            platform_options: None,
            suggested_name: None,
        },
        other => ImQrPollResult {
            status: "error".into(),
            message: Some(match other {
                Some(status) => format!("未知的 QQ 绑定状态: {status}"),
                None => "QQ 绑定响应缺少有效的 status 字段".into(),
            }),
            secrets: None,
            platform_options: None,
            suggested_name: None,
        },
    }
}

/// Decrypt QQ `bot_encrypt_secret` (`base64(nonce[12] || ciphertext || gcm_tag[16])`) using the 32-byte AES-256-GCM key.
fn decrypt_qq_bind_secret(encrypted_b64: &str, key_b64: &str) -> Result<String, String> {
    let key = base64::engine::general_purpose::STANDARD
        .decode(key_b64.trim())
        .map_err(|e| format!("QQ 绑定密钥解码失败: {e}"))?;
    if key.len() != 32 {
        return Err("QQ 绑定密钥长度无效（预期 32 字节）".into());
    }
    let raw = base64::engine::general_purpose::STANDARD
        .decode(encrypted_b64.trim())
        .map_err(|e| format!("QQ 加密凭据解码失败: {e}"))?;
    if raw.len() <= 12 + 16 {
        return Err("QQ 加密凭据长度无效".into());
    }
    let cipher =
        Aes256Gcm::new_from_slice(&key).map_err(|e| format!("初始化 AES-256-GCM 失败: {e}"))?;
    let nonce = Nonce::from_slice(&raw[..12]);
    let plaintext = cipher
        .decrypt(nonce, &raw[12..])
        .map_err(|_| "解密 QQ AppSecret 失败（GCM 校验不通过）".to_string())?;
    String::from_utf8(plaintext).map_err(|e| format!("QQ AppSecret 非有效 UTF-8: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn outbound(api_base: String, markdown_enabled: bool) -> QqOutbound {
        QqOutbound {
            http: reqwest::Client::builder().no_proxy().build().unwrap(),
            api_base,
            app_id: String::new(),
            app_secret: String::new(),
            token_cache: Mutex::new(Some(Arc::new(CachedQqToken {
                token: "test-token".into(),
                expires_at: Instant::now() + Duration::from_secs(3600),
            }))),
            markdown_enabled: AtomicBool::new(markdown_enabled),
            msg_seqs: SyncMutex::default(),
        }
    }

    async fn mock_qq(
        responses: Vec<(StatusCode, Value)>,
    ) -> (QqOutbound, mpsc::UnboundedReceiver<(String, Value)>) {
        use axum::{Json, Router};
        use http::{HeaderMap, Uri};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let api_base = format!("http://{}", listener.local_addr().unwrap());
        let responses = Arc::new(SyncMutex::new(responses.into_iter()));
        let (tx, rx) = mpsc::unbounded_channel();
        let app = Router::new().fallback(
            move |uri: Uri, headers: HeaderMap, Json(body): Json<Value>| {
                let response = responses.lock().next();
                assert_eq!(headers["authorization"], "QQBot test-token");
                tx.send((uri.path().to_string(), body)).unwrap();
                async move {
                    let (status, data) =
                        response.unwrap_or((StatusCode::INTERNAL_SERVER_ERROR, Value::Null));
                    (status, Json(data))
                }
            },
        );
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (outbound(api_base, true), rx)
    }

    fn target(is_group: bool) -> ImOutboundTarget {
        ImOutboundTarget {
            chat_id: "recipient".into(),
            thread_id: None,
            is_group,
            reply_to_message_id: None,
            reply_token: Some("inbound".into()),
        }
    }

    #[tokio::test]
    async fn markdown_permission_rejection_retries_as_plain_text_and_is_cached() {
        let (outbound, mut requests) = mock_qq(vec![
            (StatusCode::FORBIDDEN, json!({"err_code": "40034012"})),
            (StatusCode::OK, json!({})),
            (StatusCode::OK, json!({})),
            (StatusCode::OK, json!({})),
        ])
        .await;
        let target = target(true);
        assert!(outbound.supports_markdown());
        let tail = "x".repeat(ImPlatform::Qq.max_text_chars());
        let text = format!(
            "### Report\n**Ready**\n\n| Name | Status |\n| --- | --- |\n| Build | Green |\n**{tail}**"
        );
        outbound.send_text(&target, &text).await.unwrap();
        assert!(!outbound.supports_markdown());
        let long_bold = format!("**{}**", "新".repeat(ImPlatform::Qq.max_text_chars()));
        outbound.send_text(&target, &long_bold).await.unwrap();

        let (path, body) = requests.try_recv().unwrap();
        assert_eq!(path, "/v2/groups/recipient/messages");
        assert_eq!(
            body,
            json!({
                "msg_type": 2, "msg_id": "inbound", "msg_seq": 1,
                "markdown": { "content": "### Report\n**Ready**\n\n• Name: Build · Status: Green" },
            })
        );
        for (seq, expected) in [
            (
                2,
                "Report\n\nReady\n\n• Name: Build · Status: Green".to_owned(),
            ),
            (3, tail),
            (4, "新".repeat(ImPlatform::Qq.max_text_chars())),
        ] {
            let (_, body) = requests.try_recv().unwrap();
            assert_eq!(
                body,
                json!({
                    "content": expected, "msg_type": 0, "msg_id": "inbound", "msg_seq": seq,
                })
            );
        }
        assert!(requests.try_recv().is_err());
    }

    #[tokio::test]
    async fn only_explicit_passive_reply_limits_retry_without_message_id() {
        let (outbound, mut requests) = mock_qq(vec![
            (StatusCode::BAD_REQUEST, json!({"code": 40034128})),
            (StatusCode::OK, json!({})),
            (
                StatusCode::TOO_MANY_REQUESTS,
                json!({"message": "rate limit exceeded"}),
            ),
        ])
        .await;
        outbound
            .send_text(&target(false), "**Hello**")
            .await
            .unwrap();
        let (_, reply) = requests.try_recv().unwrap();
        let (path, active) = requests.try_recv().unwrap();
        assert_eq!(path, "/v2/users/recipient/messages");
        assert_eq!(reply["msg_id"], "inbound");
        assert!(active.get("msg_id").is_none());
        assert_eq!(active["markdown"], reply["markdown"]);
        assert!(outbound.send_text(&target(false), "next").await.is_err());
        let (_, rate_limited) = requests.try_recv().unwrap();
        assert_eq!(rate_limited["msg_id"], "inbound");
        assert!(requests.try_recv().is_err());
    }

    #[tokio::test]
    async fn c2c_replaces_stream_frames_and_sends_only_final_overflow_as_a_message() {
        let (outbound, mut requests) = mock_qq(vec![
            (
                StatusCode::BAD_REQUEST,
                json!({"message": "流式消息md分片需要\\n结束"}),
            ),
            (StatusCode::OK, json!({"stream_msg_id": "stream"})),
            (StatusCode::OK, json!({})),
            (
                StatusCode::BAD_REQUEST,
                json!({"message": "流式消息md分片需要\\n结束"}),
            ),
            (StatusCode::OK, json!({})),
            (StatusCode::OK, json!({})),
        ])
        .await;
        assert!(outbound
            .start_stream(&target(true), "group")
            .await
            .unwrap()
            .is_none());
        let mut target = target(false);
        target.reply_token = None;
        assert!(outbound
            .start_stream(&target, "no context")
            .await
            .unwrap()
            .is_none());
        target.reply_token = Some("inbound".into());

        let mut stream = outbound
            .start_stream(&target, "Start")
            .await
            .unwrap()
            .unwrap();
        let table = "| Name | Status |\n| --- | --- |\n| Build | Green |";
        outbound
            .update_stream(&target, &mut stream, table)
            .await
            .unwrap();
        let first = "字".repeat(ImPlatform::Qq.max_text_chars() - 2);
        outbound
            .finish_stream(&target, stream, &format!("{first}\n{table}"))
            .await
            .unwrap();

        for (index, seq, state, content) in [
            (0, 1, 1, "Start".into()),
            (0, 1, 1, "Start\n".into()),
            (1, 1, 1, "• Name: Build · Status: Green".into()),
            (2, 1, 10, format!("{first}\n")),
            (2, 1, 10, format!("{first}\n\n")),
        ] {
            let (path, received) = requests.try_recv().unwrap();
            assert_eq!(path, "/v2/users/recipient/stream_messages");
            let mut expected = json!({
                "input_mode": "replace", "input_state": state, "content_type": "markdown",
                "content_raw": content, "msg_id": "inbound", "msg_seq": seq, "index": index,
            });
            if index > 0 {
                expected["stream_msg_id"] = json!("stream");
            }
            assert_eq!(received, expected);
        }
        let (path, overflow) = requests.try_recv().unwrap();
        assert_eq!(path, "/v2/users/recipient/messages");
        assert_eq!(
            overflow,
            json!({
                "msg_type": 2, "msg_id": "inbound", "msg_seq": 2,
                "markdown": { "content": "• Name: Build · Status: Green" },
            })
        );
        assert!(requests.try_recv().is_err());
    }

    #[tokio::test]
    async fn stream_permission_denials_allow_regular_reply_delivery() {
        let permission_denied = (
            StatusCode::FORBIDDEN,
            json!({"message": "不允许发送原生 markdown"}),
        );
        for fail_on_finish in [false, true] {
            let mut responses = Vec::new();
            if fail_on_finish {
                responses.push((StatusCode::OK, json!({"id": "stream"})));
            }
            responses.extend([permission_denied.clone(), (StatusCode::OK, json!({}))]);
            let (outbound, mut requests) = mock_qq(responses).await;
            let target = target(false);
            let stream = outbound.start_stream(&target, "Start").await.unwrap();
            assert_eq!(stream.is_some(), fail_on_finish);
            if let Some(stream) = stream {
                outbound
                    .finish_stream(&target, stream, "**Complete**")
                    .await
                    .unwrap();
                assert!(requests.try_recv().unwrap().0.ends_with("/stream_messages"));
            } else {
                outbound.send_text(&target, "**Complete**").await.unwrap();
            }
            assert!(!outbound.supports_markdown());
            assert!(requests.try_recv().unwrap().0.ends_with("/stream_messages"));
            let (path, body) = requests.try_recv().unwrap();
            assert_eq!(path, "/v2/users/recipient/messages");
            assert_eq!(body["msg_id"], "inbound");
            assert_eq!(body["msg_type"], 0);
            assert_eq!(body["content"], "Complete");
            assert!(outbound
                .start_stream(&target, "again")
                .await
                .unwrap()
                .is_none());
            assert!(requests.try_recv().is_err());
        }
    }

    #[tokio::test]
    async fn blank_final_text_closes_a_c2c_stream() {
        let (outbound, mut requests) = mock_qq(vec![
            (StatusCode::OK, json!({"id": "stream"})),
            (StatusCode::OK, json!({})),
        ])
        .await;
        let target = target(false);
        let stream = outbound
            .start_stream(&target, "Start")
            .await
            .unwrap()
            .unwrap();
        outbound
            .finish_stream(&target, stream, " \n ")
            .await
            .unwrap();

        let (_, started) = requests.try_recv().unwrap();
        let (path, done) = requests.try_recv().unwrap();
        assert!(path.ends_with("/stream_messages"));
        assert_eq!(done["input_state"], 10);
        assert_eq!(done["stream_msg_id"], "stream");
        assert_eq!(done["msg_seq"], started["msg_seq"]);
        assert_eq!(done["content_raw"], "（已处理）\n");
        assert!(requests.try_recv().is_err());
    }

    #[tokio::test]
    async fn media_classifies_and_uploads_files_before_sending_rich_messages() {
        let (outbound, mut requests) = mock_qq(
            [
                (StatusCode::OK, json!({"file_info": "uploaded"})),
                (StatusCode::OK, json!({})),
            ]
            .into_iter()
            .cycle()
            .take(6)
            .collect(),
        )
        .await;
        let temp = tempfile::tempdir().unwrap();
        for (name, file_type, seq, group, scope, caption) in [
            ("t2i-report.png", 1, 1, false, "users", Some("Caption")),
            ("clip.mp4", 2, 2, true, "groups", None),
            ("report.pdf", 4, 3, true, "groups", Some(" \n ")),
        ] {
            let path = temp.path().join(name);
            if file_type == 1 {
                image::RgbImage::from_pixel(2, 2, image::Rgb([255, 0, 0]))
                    .save(&path)
                    .unwrap();
            } else {
                std::fs::write(&path, b"abc").unwrap();
            }
            outbound
                .send_media_file(&target(group), &path, caption)
                .await
                .unwrap();
            let (path, upload) = requests.try_recv().unwrap();
            assert_eq!(path, format!("/v2/{scope}/recipient/files"));
            assert_eq!(upload["file_type"], file_type);
            let uploaded = base64::engine::general_purpose::STANDARD
                .decode(upload["file_data"].as_str().unwrap())
                .unwrap();
            assert_eq!(uploaded, std::fs::read(temp.path().join(name)).unwrap());
            assert_eq!(upload["srv_send_msg"], false);
            if file_type == 4 {
                assert_eq!(upload["file_name"], name);
            }
            let (path, message) = requests.try_recv().unwrap();
            assert_eq!(path, format!("/v2/{scope}/recipient/messages"));
            let mut expected = json!({
                "msg_type": 7, "msg_id": "inbound", "msg_seq": seq,
                "media": { "file_info": "uploaded" },
            });
            if seq == 1 {
                expected["content"] = json!("Caption");
            }
            assert_eq!(message, expected);
        }

        let oversized = temp.path().join("oversized.png");
        std::fs::File::create(&oversized)
            .unwrap()
            .set_len(10 * 1024 * 1024 + 1)
            .unwrap();
        let error = outbound
            .send_media_file(&target(false), &oversized, None)
            .await
            .unwrap_err();
        assert!(error.contains("10 MiB"), "{error}");
        assert!(requests.try_recv().is_err());
    }

    #[test]
    fn invalid_qq_bind_status_is_an_error() {
        for payload in [json!({}), json!({"status": "0"}), json!({"status": null})] {
            let result = parse_qq_bind_poll(&json!({"retcode": 0, "data": payload}), "");
            assert_eq!(result.status, "error");
            assert!(result.message.unwrap().contains("status"));
        }
    }

    #[test]
    fn parses_qq_c2c_and_group_at_events() {
        let c2c = json!({
            "id": "msg_c2c_1",
            "content": "  你好小K  ",
            "author": { "user_openid": "OPENID_U1" }
        });
        let parsed = parse_qq_event("im_qq", "C2C_MESSAGE_CREATE", &c2c).unwrap();
        assert!(!parsed.is_group);
        assert_eq!(parsed.chat_id, "OPENID_U1");
        assert_eq!(parsed.sender_id, "OPENID_U1");
        assert_eq!(parsed.text, "你好小K");

        let mut grp = json!({
            "id": "msg_grp_1",
            "content": "看下构建",
            "group_openid": "OPENID_G1",
            "author": { "member_openid": "OPENID_M1" }
        });
        let parsed_g = parse_qq_event("im_qq", "GROUP_AT_MESSAGE_CREATE", &grp).unwrap();
        assert!(parsed_g.is_group);
        assert_eq!(parsed_g.chat_id, "OPENID_G1");
        assert_eq!(parsed_g.sender_id, "OPENID_M1");
        grp["content"] = json!(" ");
        let empty_mention = parse_qq_event("im_qq", "GROUP_AT_MESSAGE_CREATE", &grp).unwrap();
        assert!(empty_mention.is_group && empty_mention.mentioned_bot);
        assert!(empty_mention.text.is_empty());
    }
    #[test]
    fn close_codes_discard_resume_state_only_when_non_resumable() {
        for code in [4004, 4009, 4914, 4915] {
            assert!(non_resumable_close(code), "code {code}");
        }
        for code in [1000, 1006, 4000, 4008] {
            assert!(!non_resumable_close(code), "code {code}");
        }
    }

    #[test]
    fn sequence_cache_evicts_fifo_and_preserves_recent_counters() {
        let mut seqs = MsgSequences::default();
        for i in 0..1024 {
            assert_eq!(seqs.acquire(&format!("msg{i}")).unwrap().next_msg_seq(), 1);
        }
        assert_eq!(seqs.acquire("msg0").unwrap().next_msg_seq(), 2);
        assert_eq!(seqs.acquire("msg1023").unwrap().next_msg_seq(), 2);
        assert_eq!(seqs.acquire("new").unwrap().next_msg_seq(), 1);
        assert_eq!(seqs.acquire("msg1023").unwrap().next_msg_seq(), 3);
        assert_eq!(seqs.acquire("msg1").unwrap().next_msg_seq(), 2);
        assert_eq!(seqs.acquire("msg0").unwrap().next_msg_seq(), 1);
        assert_eq!(seqs.acquire("new").unwrap().next_msg_seq(), 2);
    }

    #[test]
    fn an_in_flight_reply_retains_its_counter_under_fifo_pressure() {
        let mut seqs = MsgSequences::default();
        let active = seqs.acquire("active").unwrap();
        assert_eq!(active.next_msg_seq(), 1);
        for i in 0..1024 {
            seqs.acquire(&format!("msg{i}")).unwrap().next_msg_seq();
        }
        assert_eq!(seqs.acquire("active").unwrap().next_msg_seq(), 2);
        assert_eq!(active.next_msg_seq(), 3);
        assert_eq!(seqs.acquire("msg0").unwrap().next_msg_seq(), 1);
        assert_eq!(seqs.counters.len(), 1024);
    }

    #[tokio::test]
    async fn pending_attachments_reject_non_https_urls_before_download() {
        let outbound = outbound(String::new(), true);
        let tmp = tempfile::tempdir().unwrap();
        for url in [
            "http://127.0.0.1/attachment",
            "file:///tmp/attachment",
            "//cdn.test/attachment",
        ] {
            let message = json!({
                "id": "message", "author": {"user_openid": "user"},
                "attachments": [{"url": url, "filename": "image.png", "content_type": "image/png"}]
            });
            let inbound = parse_qq_event("im", "C2C_MESSAGE_CREATE", &message).unwrap();
            assert!(inbound.attachments.is_empty());
            let [pending] = inbound.pending_attachments.as_slice() else {
                panic!("expected one pending attachment");
            };
            assert_eq!(pending.url_or_key, url);
            assert_eq!(pending.file_name, "image.png");
            let result = outbound
                .download_pending_attachment(pending, tmp.path())
                .await;
            assert_eq!(result.unwrap_err(), "QQ 附件地址必须使用 https://");
        }
        assert!(std::fs::read_dir(tmp.path()).unwrap().next().is_none());
    }

    #[test]
    fn decrypts_qq_bind_secret_and_maps_poll_statuses() {
        let key_bytes = [0x42u8; 32];
        let key_b64 = base64::engine::general_purpose::STANDARD.encode(key_bytes);
        let nonce_bytes = [0x11u8; 12];
        let cipher = Aes256Gcm::new_from_slice(&key_bytes).unwrap();
        let ct_and_tag = cipher
            .encrypt(
                Nonce::from_slice(&nonce_bytes),
                b"secret_qq_token_xyz".as_ref(),
            )
            .unwrap();
        let mut combined = Vec::with_capacity(12 + ct_and_tag.len());
        combined.extend_from_slice(&nonce_bytes);
        combined.extend_from_slice(&ct_and_tag);
        let enc_b64 = base64::engine::general_purpose::STANDARD.encode(&combined);

        assert_eq!(
            decrypt_qq_bind_secret(&enc_b64, &key_b64).unwrap(),
            "secret_qq_token_xyz"
        );
        assert!(decrypt_qq_bind_secret("short", &key_b64).is_err());

        let wait = parse_qq_bind_poll(&json!({"retcode": 0, "data": {"status": 0}}), &key_b64);
        assert_eq!(wait.status, "pending");

        let scanned = parse_qq_bind_poll(&json!({"retcode": 0, "data": {"status": 1}}), &key_b64);
        assert_eq!(scanned.status, "scanned");

        let done = parse_qq_bind_poll(
            &json!({
                "retcode": 0,
                "data": {
                    "status": 2,
                    "bot_appid": 102030405u64,
                    "bot_encrypt_secret": enc_b64
                }
            }),
            &key_b64,
        );
        assert_eq!(done.status, "confirmed");
        let secrets = done.secrets.unwrap();
        assert_eq!(secrets.app_id.as_deref(), Some("102030405"));
        assert_eq!(secrets.app_secret.as_deref(), Some("secret_qq_token_xyz"));

        let expired = parse_qq_bind_poll(&json!({"retcode": 0, "data": {"status": 3}}), &key_b64);
        assert_eq!(expired.status, "expired");
    }

    #[test]
    fn qq_attachment_url_enforces_https_and_cdn_allowlist() {
        for trusted in [
            "https://multimedia.nt.qq.com.cn/download?appid=1407",
            "https://gchat.qpic.cn/gchatpic_new/1/2/0",
            "https://c2cpicdw.qpic.cn/offpic_new/1/2/0",
            "https://cdn.gtimg.cn/img.png",
        ] {
            assert!(
                validate_qq_attachment_url(trusted).is_ok(),
                "rejected {trusted}"
            );
        }
        for untrusted in [
            "http://gchat.qpic.cn/img.png",
            "https://127.0.0.1/secret",
            "https://[::1]/secret",
            "https://evil.example/img.png",
            "https://evilqq.com/img.png",
            "https://gchat.qpic.cn:8443/img.png",
            "https://user@gchat.qpic.cn/img.png",
            "https://gchat.qpic.cn/img.png#frag",
        ] {
            assert!(
                validate_qq_attachment_url(untrusted).is_err(),
                "accepted {untrusted}"
            );
        }
    }

    #[test]
    fn target_url_percent_encodes_chat_id_and_rejects_traversal_segments() {
        let client = outbound("https://api.sgroup.qq.com".into(), true);
        let mut target = target(false);
        target.chat_id = "../groups/victim?x=1#frag".into();
        let url = client.target_url(&target, "messages").unwrap();
        assert_eq!(
            url,
            "https://api.sgroup.qq.com/v2/users/..%2Fgroups%2Fvictim%3Fx=1%23frag/messages"
        );
        for bad in ["", " ", ".", ".."] {
            target.chat_id = bad.into();
            assert!(
                client.target_url(&target, "messages").is_err(),
                "accepted {bad:?}"
            );
        }
    }
}
