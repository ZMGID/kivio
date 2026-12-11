//! WeCom (企业微信) AI Bot WebSocket Long-Connection adapter (`wss://openws.work.weixin.qq.com`).
//!
//! - Zero public IP, zero callback AES decryption (TLS WSS).
//! - Authenticates via `aibot_subscribe` (`bot_id` + `secret`).
//! - 30s `ping` / `pong` keepalive + exponential backoff reconnect.
//! - Native progressive streaming via `aibot_respond_msg` (`msgtype: "stream"`, `finish: false/true`).
//! - Proactive notifications via `aibot_send_msg`.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use aes::cipher::{Block, BlockDecrypt, KeyInit};
use aes::Aes256;
use base64::Engine;
use futures::{SinkExt, StreamExt};
use parking_lot::{Mutex, RwLock};
use serde_json::{json, Value};
use tokio::sync::mpsc;
use tokio::time::Instant;
use tokio_tungstenite::tungstenite::Message as WsMessage;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::{
    platform_https_url, read_response_bytes_limited, save_inbox_media,
    ws::{backoff_delay, connect_wss, WsStream},
    AdapterEvent, BoxFuture, ChannelRuntimeContext, ImOutboundClient, StreamHandle,
    IM_MAX_ATTACHMENT_BYTES, UNREDIRECTED_HTTP,
};
use crate::im::format::{flatten_markdown_tables, split_markdown_chunks};
use crate::im::types::{
    ImApprovalAction, ImChannelSecrets, ImChannelStatus, ImInboundAttachment, ImInboundMessage,
    ImOutboundTarget, ImPendingAttachment, ImPlatform, ImTestResult,
};

const WECOM_WSS_URL: &str = "wss://openws.work.weixin.qq.com";
const STREAM_MAX_BYTES: usize = 20_480;
const CONSUMED_REQ_ID_CAPACITY: usize = 512;
const STREAMING_REQ_ID_CAPACITY: usize = 128;
const STREAMING_REQ_ID_TTL: Duration = Duration::from_secs(10 * 60);
const HEARTBEAT_TIMEOUT: Duration = Duration::from_secs(75);

fn new_req_id(prefix: &str) -> String {
    format!("{prefix}_{}", Uuid::new_v4().simple())
}

struct WecomOutbound {
    tx_slot: RwLock<Option<mpsc::UnboundedSender<String>>>,
    passive_requests: Mutex<PassiveRequests>,
}

#[derive(Default)]
struct PassiveRequests {
    streaming: HashMap<String, Instant>,
    consumed: HashSet<String>,
    consumed_order: VecDeque<String>,
}

impl PassiveRequests {
    fn prune_stale_streams(&mut self, now: Instant) {
        self.streaming
            .retain(|_, started| now.saturating_duration_since(*started) < STREAMING_REQ_ID_TTL);
    }

    fn is_available(&mut self, req_id: &str) -> bool {
        self.prune_stale_streams(Instant::now());
        !self.streaming.contains_key(req_id) && !self.consumed.contains(req_id)
    }

    fn start_stream(&mut self, req_id: &str) {
        let now = Instant::now();
        self.prune_stale_streams(now);
        if !self.streaming.contains_key(req_id) && self.streaming.len() >= STREAMING_REQ_ID_CAPACITY
        {
            if let Some(oldest) = self
                .streaming
                .iter()
                .min_by_key(|(_, started)| **started)
                .map(|(id, _)| id.clone())
            {
                self.streaming.remove(&oldest);
            }
        }
        self.streaming.insert(req_id.to_owned(), now);
    }

    fn clear_streams(&mut self) {
        self.streaming.clear();
    }

    fn consume(&mut self, req_id: &str) {
        if self.consumed.insert(req_id.to_owned()) {
            self.consumed_order.push_back(req_id.to_owned());
            if self.consumed_order.len() > CONSUMED_REQ_ID_CAPACITY {
                if let Some(oldest) = self.consumed_order.pop_front() {
                    self.consumed.remove(&oldest);
                }
            }
        }
    }
}

impl WecomOutbound {
    fn send_frame(&self, frame: Value) -> Result<(), String> {
        let guard = self.tx_slot.read();
        let tx = guard
            .as_ref()
            .ok_or_else(|| "企业微信长连接当前未就绪，请等待自动重连".to_string())?;
        let text =
            serde_json::to_string(&frame).map_err(|e| format!("序列化企业微信报文失败: {e}"))?;
        tx.send(text)
            .map_err(|_| "企业微信长连接发送通道已关闭".to_string())
    }

    fn push_chunks(
        &self,
        target: &ImOutboundTarget,
        chunks: impl IntoIterator<Item = String>,
    ) -> Result<(), String> {
        for chunk in chunks {
            self.send_frame(json!({
                "cmd": "aibot_send_msg",
                "headers": { "req_id": new_req_id("push") },
                "body": {
                    "chatid": target.chat_id,
                    "chat_type": if target.is_group { 2 } else { 1 },
                    "msgtype": "markdown",
                    "markdown": { "content": chunk }
                }
            }))?;
        }
        Ok(())
    }

    fn send_stream_chunk(
        &self,
        req_id: &str,
        stream_id: &str,
        content: &str,
        finish: bool,
    ) -> Result<(), String> {
        self.send_frame(json!({
            "cmd": "aibot_respond_msg",
            "headers": { "req_id": req_id },
            "body": {
                "msgtype": "stream",
                "stream": {
                    "id": stream_id,
                    "content": content,
                    "finish": finish,
                }
            }
        }))
    }
}

impl ImOutboundClient for WecomOutbound {
    fn platform(&self) -> ImPlatform {
        ImPlatform::Wecom
    }

    fn send_text<'a>(
        &'a self,
        target: &'a ImOutboundTarget,
        text: &'a str,
    ) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            let formatted = flatten_markdown_tables(text);
            let chunks = split_markdown_chunks(&formatted, ImPlatform::Wecom.max_text_chars());
            let mut chunks = chunks.into_iter().peekable();
            if let Some(req_id) = target.reply_token.as_deref().filter(|s| !s.is_empty()) {
                let mut requests = self.passive_requests.lock();
                if let Some(first) = chunks.peek().filter(|_| requests.is_available(req_id)) {
                    self.send_stream_chunk(req_id, &new_req_id("stream"), first, true)?;
                    requests.consume(req_id);
                    let _ = chunks.next();
                }
            }
            self.push_chunks(target, chunks)
        })
    }

    fn send_approval_prompt<'a>(
        &'a self,
        target: &'a ImOutboundTarget,
        text: &'a str,
        _actions: &'a [ImApprovalAction],
    ) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            let formatted = flatten_markdown_tables(text);
            self.push_chunks(
                target,
                split_markdown_chunks(&formatted, ImPlatform::Wecom.max_text_chars()),
            )
        })
    }

    fn download_pending_attachment<'a>(
        &'a self,
        pending: &'a ImPendingAttachment,
        inbox_dir: &'a Path,
    ) -> BoxFuture<'a, Result<Option<ImInboundAttachment>, String>> {
        Box::pin(async move {
            let url = validate_wecom_attachment_url(&pending.url_or_key)?;
            let resp = UNREDIRECTED_HTTP
                .get()
                .get(url)
                .timeout(Duration::from_secs(30))
                .send()
                .await
                .map_err(|e| format!("企业微信附件下载失败: {}", e.without_url()))?;
            if !resp.status().is_success() {
                return Err(format!("企业微信附件下载失败 (HTTP {})", resp.status()));
            }
            let mut bytes = read_response_bytes_limited(resp, IM_MAX_ATTACHMENT_BYTES).await?;
            if let Some(key) = pending.aes_key.as_deref() {
                decrypt_wecom_media(&mut bytes, key)?;
            }
            let saved = save_inbox_media(inbox_dir, &pending.file_name, &bytes).await?;
            Ok(Some(ImInboundAttachment {
                file_name: pending.file_name.clone(),
                local_path: saved.to_string_lossy().into_owned(),
                mime_type: pending.mime_type.clone(),
            }))
        })
    }

    fn start_stream<'a>(
        &'a self,
        target: &'a ImOutboundTarget,
        initial_text: &'a str,
    ) -> BoxFuture<'a, Result<Option<StreamHandle>, String>> {
        Box::pin(async move {
            let Some(req_id) = target.reply_token.as_deref().filter(|s| !s.is_empty()) else {
                return Ok(None);
            };
            let stream_id = new_req_id("stream");
            let formatted = flatten_markdown_tables(initial_text);
            let content = &formatted[..formatted.floor_char_boundary(STREAM_MAX_BYTES)];
            let mut requests = self.passive_requests.lock();
            if !requests.is_available(req_id) {
                return Ok(None);
            }
            self.send_stream_chunk(req_id, &stream_id, content, false)?;
            requests.start_stream(req_id);
            Ok(Some(StreamHandle {
                platform_id: stream_id,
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
            let Some(req_id) = target.reply_token.as_deref().filter(|s| !s.is_empty()) else {
                return Ok(());
            };
            let formatted = flatten_markdown_tables(full_text);
            let preview = &formatted[..formatted.floor_char_boundary(STREAM_MAX_BYTES)];
            self.send_stream_chunk(req_id, &handle.platform_id, preview, false)
        })
    }

    fn finish_stream<'a>(
        &'a self,
        target: &'a ImOutboundTarget,
        handle: StreamHandle,
        final_text: &'a str,
    ) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            if let Some(req_id) = target.reply_token.as_deref().filter(|s| !s.is_empty()) {
                let formatted = flatten_markdown_tables(final_text);
                let (first, overflow) =
                    formatted.split_at(formatted.floor_char_boundary(STREAM_MAX_BYTES));
                {
                    let mut requests = self.passive_requests.lock();
                    // The first stream frame already owns this request, even if the final
                    // frame cannot be queued after a disconnect.
                    requests.streaming.remove(req_id);
                    requests.consume(req_id);
                    self.send_stream_chunk(req_id, &handle.platform_id, first, true)?;
                }
                self.push_chunks(
                    target,
                    split_markdown_chunks(overflow, ImPlatform::Wecom.max_text_chars()),
                )
            } else {
                self.send_text(target, final_text).await
            }
        })
    }
}

fn validate_wecom_attachment_url(raw: &str) -> Result<reqwest::Url, String> {
    if !raw.starts_with("https://") {
        return Err("企业微信附件地址必须使用 https://".into());
    }
    let url = platform_https_url(raw).ok_or("无效的企业微信附件 HTTPS 地址")?;
    let trusted = url.host_str().is_some_and(|host| {
        [
            ".weixin.qq.com",
            ".qpic.cn",
            ".wecom.work",
            ".gtimg.cn",
            ".qlogo.cn",
        ]
        .iter()
        .any(|suffix| host.ends_with(suffix))
    });
    if !trusted {
        return Err("企业微信附件地址不在受信任的企微 CDN 域名范围内".into());
    }
    Ok(url)
}

fn response_code(frame: &Value) -> Option<i64> {
    frame
        .get("errcode")
        .and_then(Value::as_i64)
        .or_else(|| frame.pointer("/body/errcode").and_then(Value::as_i64))
}

fn response_message(frame: &Value) -> &str {
    frame
        .get("errmsg")
        .or_else(|| frame.pointer("/body/errmsg"))
        .and_then(Value::as_str)
        .unwrap_or("unknown")
}

fn subscribe_ack(frame: &Value, sub_req_id: &str) -> Option<Result<(), String>> {
    if frame.pointer("/headers/req_id").and_then(Value::as_str) != Some(sub_req_id) {
        return None;
    }
    response_code(frame).map(|code| {
        if code == 0 {
            Ok(())
        } else {
            Err(format!(
                "企业微信订阅失败 (errcode={code}): {}",
                response_message(frame)
            ))
        }
    })
}

async fn subscribe(stream: &mut WsStream, bot_id: &str, secret: &str) -> Result<(), String> {
    let sub_req_id = new_req_id("sub");
    let frame = json!({
        "cmd": "aibot_subscribe",
        "headers": { "req_id": sub_req_id },
        "body": { "bot_id": bot_id, "secret": secret },
    });
    tokio::time::timeout(Duration::from_secs(10), async {
        stream
            .send(WsMessage::text(frame.to_string()))
            .await
            .map_err(|e| format!("企业微信订阅发送失败: {e}"))?;
        while let Some(msg) = stream.next().await {
            match msg.map_err(|e| format!("企业微信订阅读取失败: {e}"))? {
                WsMessage::Text(text) => {
                    if let Ok(frame) = serde_json::from_str(&text) {
                        if let Some(result) = subscribe_ack(&frame, &sub_req_id) {
                            return result;
                        }
                    }
                }
                WsMessage::Ping(payload) => stream
                    .send(WsMessage::Pong(payload))
                    .await
                    .map_err(|e| format!("企业微信心跳响应失败: {e}"))?,
                WsMessage::Close(_) => break,
                _ => {}
            }
        }
        Err("企业微信连接在订阅确认前关闭，请检查 Bot ID 与 Secret".into())
    })
    .await
    .map_err(|_| "企业微信订阅响应超时".to_string())?
}

pub async fn test_connection(secrets: &ImChannelSecrets) -> ImTestResult {
    let bot_id = secrets.bot_id.as_deref().unwrap_or("").trim();
    let secret = secrets.secret.as_deref().unwrap_or("").trim();
    let result = async {
        let mut stream = connect_wss(WECOM_WSS_URL).await?;
        subscribe(&mut stream, bot_id, secret).await
    }
    .await;
    match result {
        Ok(()) => ImTestResult {
            ok: true,
            message: "企业微信智能机器人长连接鉴权成功".into(),
            bot_username: Some(bot_id.to_string()),
        },
        Err(message) => ImTestResult {
            ok: false,
            message,
            bot_username: None,
        },
    }
}

pub fn spawn(
    ctx: ChannelRuntimeContext,
    events_tx: mpsc::UnboundedSender<AdapterEvent>,
    cancel: CancellationToken,
) -> Arc<dyn ImOutboundClient> {
    let bot_id = ctx
        .secrets
        .bot_id
        .as_deref()
        .unwrap_or("")
        .trim()
        .to_string();
    let secret = ctx
        .secrets
        .secret
        .as_deref()
        .unwrap_or("")
        .trim()
        .to_string();
    let outbound = Arc::new(WecomOutbound {
        tx_slot: RwLock::new(None),
        passive_requests: Mutex::default(),
    });
    let channel_id = ctx.config.id.clone();
    let runner_out = Arc::clone(&outbound);

    tauri::async_runtime::spawn(async move {
        let mut attempt = 0u32;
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
                bot_username: Some(bot_id.clone()),
                reconnect_attempt: attempt,
            });
            let res = run_wecom_session(
                &channel_id,
                &bot_id,
                &secret,
                &runner_out,
                &events_tx,
                &cancel,
                &mut attempt,
            )
            .await;
            *runner_out.tx_slot.write() = None;
            runner_out.passive_requests.lock().clear_streams();
            match res {
                Ok(()) => break,
                Err(err) => {
                    attempt = attempt.saturating_add(1);
                    let _ = events_tx.send(AdapterEvent::Status {
                        status: ImChannelStatus::Reconnecting,
                        error: Some(err),
                        bot_username: Some(bot_id.clone()),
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
            bot_username: Some(bot_id.clone()),
            reconnect_attempt: 0,
        });
    });

    outbound
}

async fn run_wecom_session(
    channel_id: &str,
    bot_id: &str,
    secret: &str,
    outbound: &WecomOutbound,
    events_tx: &mpsc::UnboundedSender<AdapterEvent>,
    cancel: &CancellationToken,
    attempt: &mut u32,
) -> Result<(), String> {
    let mut ws_stream = tokio::select! {
        _ = cancel.cancelled() => return Ok(()),
        result = async {
            let mut stream = connect_wss(WECOM_WSS_URL).await?;
            subscribe(&mut stream, bot_id, secret).await?;
            Ok::<_, String>(stream)
        } => result?,
    };

    let (out_tx, mut out_rx) = mpsc::unbounded_channel::<String>();
    *outbound.tx_slot.write() = Some(out_tx);
    *attempt = 0;
    let _ = events_tx.send(AdapterEvent::Status {
        status: ImChannelStatus::Connected,
        error: None,
        bot_username: Some(bot_id.to_string()),
        reconnect_attempt: 0,
    });

    let heartbeat_interval = Duration::from_secs(30);
    let mut last_pong = Instant::now();
    let mut ping_interval =
        tokio::time::interval_at(last_pong + heartbeat_interval, heartbeat_interval);
    ping_interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    loop {
        tokio::select! {
            _ = cancel.cancelled() => {
                let _ = ws_stream.close(None).await;
                return Ok(());
            }
            _ = tokio::time::sleep_until(last_pong + HEARTBEAT_TIMEOUT) => {
                return Err("企业微信长连接心跳响应超时".into());
            }
            _ = ping_interval.tick() => {
                let ping = json!({
                    "cmd": "ping",
                    "headers": { "req_id": new_req_id("ping") },
                });
                ws_stream
                    .send(WsMessage::text(ping.to_string()))
                    .await
                    .map_err(|e| format!("企业微信心跳失败: {e}"))?;
            }
            Some(payload) = out_rx.recv() => {
                ws_stream
                    .send(WsMessage::text(payload))
                    .await
                    .map_err(|e| format!("企业微信发送帧失败: {e}"))?;
            }
            next = ws_stream.next() => {
                let Some(msg) = next else {
                    return Err("企业微信长连接已断开".into());
                };
                match msg.map_err(|e| format!("企业微信读取异常: {e}"))? {
                    WsMessage::Text(txt) => {
                        let Ok(frame) = serde_json::from_str::<Value>(&txt) else {
                            continue;
                        };
                        let cmd = frame.get("cmd").and_then(Value::as_str).unwrap_or("");
                        let req_id = frame
                            .pointer("/headers/req_id")
                            .and_then(Value::as_str)
                            .unwrap_or("");
                        let code = response_code(&frame);
                        if matches!(cmd, "ping" | "pong") || (req_id.starts_with("ping_") && code.is_some()) {
                            last_pong = Instant::now();
                        }
                        if let Some(code) = code.filter(|&code| code != 0) {
                            eprintln!(
                                "[im/wecom] server ACK failed (channel={channel_id}, req_id={req_id}, errcode={code}): {}",
                                response_message(&frame)
                            );
                        }
                        if cmd == "aibot_msg_callback" {
                            if let Some(inbound) = parse_wecom_callback(channel_id, &frame) {
                                let _ = events_tx.send(AdapterEvent::Inbound(inbound));
                            }
                        }
                    }
                    WsMessage::Ping(payload) => {
                        last_pong = Instant::now();
                        ws_stream.send(WsMessage::Pong(payload)).await
                            .map_err(|e| format!("企业微信心跳响应失败: {e}"))?;
                    }
                    WsMessage::Pong(_) => last_pong = Instant::now(),
                    WsMessage::Close(_) => return Err("企业微信服务端关闭了连接".into()),
                    _ => {}
                }
            }
        }
    }
}

fn wecom_media(message: &Value, kind: &str, fallback_name: String) -> Option<ImPendingAttachment> {
    let media = message.get(kind)?;
    let url = media
        .get("url")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())?;
    let mime_type = match kind {
        "image" => Some("image/jpeg"),
        "video" => Some("video/mp4"),
        _ => None,
    };
    Some(ImPendingAttachment {
        file_name: media
            .get("filename")
            .or_else(|| media.get("file_name"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map_or(fallback_name, str::to_string),
        mime_type: mime_type.map(str::to_string),
        url_or_key: url.to_string(),
        aes_key: media
            .get("aeskey")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .map(str::to_string),
        kind: kind.to_string(),
        extra: Value::Null,
    })
}

fn decrypt_wecom_media(bytes: &mut Vec<u8>, aes_key: &str) -> Result<(), String> {
    if bytes.is_empty() || bytes.len() % 16 != 0 {
        return Err("无效的企业微信 AES-256-CBC 密文长度".into());
    }
    let key = base64::engine::general_purpose::STANDARD_NO_PAD
        .decode(aes_key.trim().trim_end_matches('='))
        .map_err(|_| "无效的企业微信附件 AES 密钥编码")?;
    let cipher = Aes256::new_from_slice(&key).map_err(|_| "无效的企业微信附件 AES 密钥长度")?;
    let mut previous = Block::<Aes256>::clone_from_slice(&key[..16]);
    for chunk in bytes.chunks_exact_mut(16) {
        let encrypted = Block::<Aes256>::clone_from_slice(chunk);
        cipher.decrypt_block(Block::<Aes256>::from_mut_slice(chunk));
        for (byte, prev) in chunk.iter_mut().zip(previous) {
            *byte ^= prev;
        }
        previous = encrypted;
    }
    // WeCom uses PKCS#7 padding to a 32-byte boundary for media.
    let pad = usize::from(bytes[bytes.len() - 1]);
    if !(1..=32).contains(&pad)
        || pad > bytes.len()
        || bytes[bytes.len() - pad..]
            .iter()
            .any(|&byte| usize::from(byte) != pad)
    {
        return Err("无效的企业微信附件 PKCS#7 填充".into());
    }
    bytes.truncate(bytes.len() - pad);
    Ok(())
}

pub fn parse_wecom_callback(channel_id: &str, frame: &Value) -> Option<ImInboundMessage> {
    let req_id = frame
        .pointer("/headers/req_id")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let body = frame.get("body")?;
    let msg_id = body
        .get("msgid")
        .and_then(Value::as_str)
        .unwrap_or(&req_id)
        .to_string();
    let sender_id = body
        .pointer("/from/userid")
        .and_then(Value::as_str)?
        .to_string();
    let chat_type = body
        .get("chattype")
        .and_then(Value::as_str)
        .unwrap_or("single");
    let is_group = chat_type == "group";
    let chat_id = body
        .get("chatid")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or(&sender_id)
        .to_string();

    let msgtype = body
        .get("msgtype")
        .and_then(Value::as_str)
        .unwrap_or("text");
    let mut pending_attachments = Vec::new();
    let text = match msgtype {
        "text" => body
            .pointer("/text/content")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string(),
        "mixed" => {
            let mut parts = Vec::new();
            if let Some(items) = body.pointer("/mixed/msg_item").and_then(Value::as_array) {
                for (index, item) in items.iter().enumerate() {
                    if let Some(t) = item.pointer("/text/content").and_then(Value::as_str) {
                        parts.push(t.trim().to_string());
                    }
                    if let Some(media) =
                        wecom_media(item, "image", format!("wecom_{msg_id}_{index}.jpg"))
                    {
                        pending_attachments.push(media);
                    }
                }
            }
            parts.join("\n")
        }
        "voice" => body
            .pointer("/voice/content")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string(),
        "image" | "file" | "video" => {
            let extension = match msgtype {
                "image" => "jpg",
                "video" => "mp4",
                _ => "bin",
            };
            if let Some(media) = wecom_media(body, msgtype, format!("wecom_{msg_id}.{extension}")) {
                pending_attachments.push(media);
            }
            String::new()
        }
        _ => String::new(),
    };
    if text.is_empty() && pending_attachments.is_empty() && !(is_group && msgtype == "text") {
        return None;
    }

    let (quoted_text, quoted_sender) = ["quote", "quoted_msg"]
        .into_iter()
        .find_map(|key| {
            let quote = body.get(key)?;
            let text = [
                quote.as_str(),
                quote.pointer("/text/content").and_then(Value::as_str),
                quote["text"].as_str(),
                quote["content"].as_str(),
            ]
            .into_iter()
            .flatten()
            .map(str::trim)
            .find(|text| !text.is_empty())?;
            let sender = quote.pointer("/from/userid").and_then(Value::as_str);
            Some((
                Some(text.chars().take(1200).collect()),
                sender.map(str::to_owned),
            ))
        })
        .unwrap_or_default();

    Some(ImInboundMessage {
        pending_attachments,
        channel_id: channel_id.to_string(),
        platform: ImPlatform::Wecom,
        platform_message_id: msg_id,
        chat_id: chat_id.clone(),
        thread_key: format!("wc:{chat_id}"),
        thread_id: None,
        is_group,
        // WeCom group AI bot callbacks are already `@bot`-scoped by the platform.
        mentioned_bot: true,
        is_at_all: false,
        quoted_text,
        quoted_sender,
        sender_id,
        sender_name: None,
        text,
        attachments: Vec::new(),
        reply_token: (!req_id.is_empty()).then_some(req_id),
        action_payload: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_wecom_aibot_msg_callback_text_and_req_id() {
        let mut frame = json!({
            "cmd": "aibot_msg_callback",
            "headers": { "req_id": "req_987" },
            "body": {
                "msgid": "msg_111",
                "chattype": "single",
                "from": { "userid": "zhangsan" },
                "msgtype": "text",
                "text": { "content": "帮我总结周报" }
            }
        });
        let parsed = parse_wecom_callback("im_wc", &frame).unwrap();
        assert_eq!(parsed.sender_id, "zhangsan");
        assert_eq!(parsed.chat_id, "zhangsan");
        assert_eq!(parsed.text, "帮我总结周报");
        assert_eq!(parsed.reply_token.as_deref(), Some("req_987"));
        assert_eq!(parsed.quoted_text, None);
        for key in ["quote", "quoted_msg"] {
            frame["body"][key] = json!({
                "text": { "content": "上周周报" },
                "from": { "userid": "alice" },
            });
            let parsed = parse_wecom_callback("im_wc", &frame).unwrap();
            assert_eq!(parsed.quoted_text.as_deref(), Some("上周周报"));
            assert_eq!(parsed.quoted_sender.as_deref(), Some("alice"));
            frame["body"].as_object_mut().unwrap().remove(key);
        }
    }
    #[test]
    fn decrypts_wecom_cbc_media_with_padded_and_unpadded_keys() {
        use aes::cipher::BlockEncrypt;

        let key = *b"0123456789abcdef0123456789abcdef";
        let encoded_key = base64::engine::general_purpose::STANDARD.encode(key);
        let cipher = Aes256::new_from_slice(&key).unwrap();
        for plain in [
            b"short media".as_slice(),
            b"an exactly 32-byte media payload",
        ] {
            let pad = 32 - plain.len() % 32;
            let mut ciphertext = plain.to_vec();
            ciphertext.resize(plain.len() + pad, pad as u8);
            let mut previous: [u8; 16] = key[..16].try_into().unwrap();
            for chunk in ciphertext.chunks_exact_mut(16) {
                for (byte, prev) in chunk.iter_mut().zip(previous) {
                    *byte ^= prev;
                }
                cipher.encrypt_block(Block::<Aes256>::from_mut_slice(chunk));
                previous.copy_from_slice(chunk);
            }

            for encoded in [&encoded_key, encoded_key.trim_end_matches('=')] {
                let mut decrypted = ciphertext.clone();
                decrypt_wecom_media(&mut decrypted, encoded).unwrap();
                assert_eq!(decrypted, plain);
            }

            // Changing the preceding block's last byte makes the final pad byte invalid.
            let preceding = ciphertext.len() - 17;
            ciphertext[preceding] ^= pad as u8;
            assert!(decrypt_wecom_media(&mut ciphertext, &encoded_key).is_err());
        }
    }

    #[test]
    fn subscribe_requires_matching_request_and_explicit_success() {
        assert!(subscribe_ack(&json!({"headers": {"req_id": "sub"}}), "sub").is_none());
        assert!(subscribe_ack(
            &json!({"headers": {"req_id": "another"}, "errcode": 0}),
            "sub"
        )
        .is_none());
        for response in [json!({"errcode": 0}), json!({"body": {"errcode": 0}})] {
            let mut frame = response;
            frame["headers"] = json!({"req_id": "sub"});
            assert_eq!(subscribe_ack(&frame, "sub"), Some(Ok(())));
        }
        let rejected =
            json!({"headers": {"req_id": "sub"}, "errcode": 42, "errmsg": "bad credentials"});
        let error = subscribe_ack(&rejected, "sub").unwrap().unwrap_err();
        assert!(error.contains("errcode=42"));
        assert!(error.contains("bad credentials"));
    }

    #[tokio::test]
    async fn only_first_reply_chunk_uses_the_passive_request() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let outbound = WecomOutbound {
            tx_slot: RwLock::new(Some(tx)),
            passive_requests: Mutex::default(),
        };
        let mut target = ImOutboundTarget {
            chat_id: "group".into(),
            thread_id: None,
            is_group: true,
            reply_to_message_id: None,
            reply_token: Some("inbound".into()),
        };
        let text = "🧪".repeat(STREAM_MAX_BYTES / 4 + 17);

        outbound.send_text(&target, &text).await.unwrap();
        let mut read_frame = || serde_json::from_str::<Value>(&rx.try_recv().unwrap()).unwrap();
        let first = read_frame();
        assert_eq!(first["cmd"], "aibot_respond_msg");
        assert_eq!(first["headers"]["req_id"], "inbound");
        assert_eq!(first["body"]["stream"]["finish"], true);
        let second = read_frame();
        assert_eq!(second["cmd"], "aibot_send_msg");
        assert_eq!(second["body"]["chatid"], "group");
        assert_eq!(second["body"]["chat_type"], 2);
        let first_text = first["body"]["stream"]["content"].as_str().unwrap();
        let second_text = second["body"]["markdown"]["content"].as_str().unwrap();
        assert_eq!(
            first_text.chars().count(),
            ImPlatform::Wecom.max_text_chars()
        );
        assert_eq!(format!("{first_text}{second_text}"), text);

        outbound.send_text(&target, "Next bubble").await.unwrap();
        let next = read_frame();
        assert_eq!(next["cmd"], "aibot_send_msg");
        assert_eq!(next["body"]["markdown"]["content"], "Next bubble");
        assert!(outbound
            .start_stream(&target, "Duplicate")
            .await
            .unwrap()
            .is_none());

        target.reply_token = Some("another-inbound".into());
        let stream = outbound
            .start_stream(&target, "Working")
            .await
            .unwrap()
            .unwrap();
        let started = read_frame();
        assert!(outbound
            .start_stream(&target, "Duplicate")
            .await
            .unwrap()
            .is_none());
        outbound.send_text(&target, "Desktop prompt").await.unwrap();
        let prompt = read_frame();
        assert_eq!(prompt["cmd"], "aibot_send_msg");
        assert_eq!(prompt["body"]["markdown"]["content"], "Desktop prompt");
        outbound
            .send_approval_prompt(&target, "Approve?", &[])
            .await
            .unwrap();
        let approval = read_frame();
        assert_eq!(approval["cmd"], "aibot_send_msg");
        assert_ne!(approval["headers"]["req_id"], "another-inbound");
        assert_eq!(approval["body"]["markdown"]["content"], "Approve?");

        outbound
            .finish_stream(&target, stream, &text)
            .await
            .unwrap();
        let finished = read_frame();
        assert_eq!(finished["headers"]["req_id"], "another-inbound");
        assert_eq!(
            finished["body"]["stream"]["id"],
            started["body"]["stream"]["id"]
        );
        assert_eq!(finished["body"]["stream"]["finish"], true);
        let first_text = finished["body"]["stream"]["content"].as_str().unwrap();
        assert_eq!(first_text.len(), STREAM_MAX_BYTES);
        let overflow = read_frame();
        assert_eq!(overflow["cmd"], "aibot_send_msg");
        let overflow_text = overflow["body"]["markdown"]["content"].as_str().unwrap();
        assert_eq!(format!("{first_text}{overflow_text}"), text);
        outbound.send_text(&target, "After finish").await.unwrap();
        assert_eq!(read_frame()["body"]["markdown"]["content"], "After finish");
        assert!(rx.try_recv().is_err());
    }

    #[tokio::test]
    async fn active_streams_remain_reserved_when_old_consumed_requests_are_evicted() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let outbound = WecomOutbound {
            tx_slot: RwLock::new(Some(tx)),
            passive_requests: Mutex::default(),
        };
        let active = ImOutboundTarget {
            chat_id: "recipient".into(),
            thread_id: None,
            is_group: false,
            reply_to_message_id: None,
            reply_token: Some("active".into()),
        };
        let stream = outbound
            .start_stream(&active, "Start")
            .await
            .unwrap()
            .unwrap();
        rx.try_recv().unwrap();
        let mut target = active.clone();
        for index in 0..=CONSUMED_REQ_ID_CAPACITY {
            target.reply_token = Some(format!("reply-{index}"));
            outbound.send_text(&target, "First reply").await.unwrap();
            rx.try_recv().unwrap();
        }
        outbound.send_text(&active, "Prompt").await.unwrap();
        let prompt: Value = serde_json::from_str(&rx.try_recv().unwrap()).unwrap();
        assert_eq!(prompt["cmd"], "aibot_send_msg");
        outbound
            .finish_stream(&active, stream, "Done")
            .await
            .unwrap();
        let finished: Value = serde_json::from_str(&rx.try_recv().unwrap()).unwrap();
        assert_eq!(finished["headers"]["req_id"], "active");
        assert_eq!(finished["body"]["stream"]["finish"], true);
        target.reply_token = Some("reply-0".into());
        outbound.send_text(&target, "Old request").await.unwrap();
        let oldest: Value = serde_json::from_str(&rx.try_recv().unwrap()).unwrap();
        assert_eq!(oldest["cmd"], "aibot_respond_msg");
        assert!(rx.try_recv().is_err());
    }

    #[tokio::test]
    async fn pushed_and_streamed_messages_flatten_wide_tables() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let outbound = WecomOutbound {
            tx_slot: RwLock::new(Some(tx)),
            passive_requests: Mutex::default(),
        };
        let mut target = ImOutboundTarget {
            chat_id: "recipient".into(),
            thread_id: None,
            is_group: false,
            reply_to_message_id: None,
            reply_token: None,
        };
        let table = "| Name | Status | Owner | ETA |\n| --- | --- | --- | --- |\n| **Build** | Green | Lin | Today |";
        let expected = "• **Build**\n  Status: Green\n  Owner: Lin\n  ETA: Today";
        outbound.send_text(&target, table).await.unwrap();
        let mut read_frame = || serde_json::from_str::<Value>(&rx.try_recv().unwrap()).unwrap();
        assert_eq!(read_frame()["body"]["markdown"]["content"], expected);

        target.reply_token = Some("inbound".into());
        let mut stream = outbound
            .start_stream(&target, table)
            .await
            .unwrap()
            .unwrap();
        outbound
            .update_stream(&target, &mut stream, table)
            .await
            .unwrap();
        outbound
            .finish_stream(&target, stream, table)
            .await
            .unwrap();
        for finish in [false, false, true] {
            let frame = read_frame();
            assert_eq!(frame["body"]["stream"]["content"], expected);
            assert_eq!(frame["body"]["stream"]["finish"], finish);
        }
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn preserves_media_only_callbacks_until_download() {
        for kind in ["image", "file", "video", "mixed"] {
            let image = json!({"url": "https://example.com/content", "aeskey": "encoded-key"});
            let mut frame = json!({
                "headers": {"req_id": "req"},
                "body": {"msgtype": kind, "from": {"userid": "user"}}
            });
            frame["body"][kind] = if kind == "mixed" {
                json!({"msg_item": [{"msgtype": "image", "image": image}]})
            } else {
                image
            };
            let msg = parse_wecom_callback("im", &frame).unwrap();
            assert!(msg.attachments.is_empty());
            let [pending] = msg.pending_attachments.as_slice() else {
                panic!("expected one pending attachment");
            };
            assert_eq!(pending.url_or_key, "https://example.com/content");
            assert_eq!(pending.aes_key.as_deref(), Some("encoded-key"));
            assert_eq!(pending.kind, if kind == "mixed" { "image" } else { kind });
        }
    }

    #[test]
    fn wecom_attachment_url_enforces_https_and_cdn_allowlist() {
        for trusted in [
            "https://wwcdn.weixin.qq.com/node/wework/images/a.png",
            "https://qyapi.weixin.qq.com/cgi-bin/media/get",
            "https://p.qpic.cn/wework/a.jpg",
            "https://files.wecom.work/download/123",
        ] {
            assert!(
                validate_wecom_attachment_url(trusted).is_ok(),
                "rejected {trusted}"
            );
        }
        for untrusted in [
            "http://wwcdn.weixin.qq.com/a.png",
            "https://127.0.0.1/secret",
            "https://[::1]/secret",
            "https://evil.example/a.png",
            "https://evilweixin.qq.com/a.png",
            "https://wwcdn.weixin.qq.com:8443/a.png",
            "https://user@wwcdn.weixin.qq.com/a.png",
        ] {
            assert!(
                validate_wecom_attachment_url(untrusted).is_err(),
                "accepted {untrusted}"
            );
        }
    }

    #[tokio::test]
    async fn passive_streaming_requests_are_bounded_when_never_finished() {
        let mut requests = PassiveRequests::default();
        for index in 0..=STREAMING_REQ_ID_CAPACITY {
            requests.start_stream(&format!("stream-{index}"));
        }
        assert_eq!(requests.streaming.len(), STREAMING_REQ_ID_CAPACITY);
        requests.clear_streams();
        assert!(requests.streaming.is_empty());
    }
}
