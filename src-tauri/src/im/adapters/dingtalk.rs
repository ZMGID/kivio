//! DingTalk Stream Mode callbacks and robot OpenAPI delivery.

use std::{collections::HashMap, path::Path, sync::Arc, time::Duration};

use futures::{SinkExt, StreamExt};
use parking_lot::Mutex as SyncMutex;
use reqwest::{multipart, Client, RequestBuilder, Url};
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::{mpsc, Mutex};
use tokio::time::{self, Instant};
use tokio_tungstenite::{tungstenite::Message, WebSocketStream};
use tokio_util::sync::CancellationToken;

use super::super::format::outbound_markdown_chunks;
use super::super::types::{
    ImChannelSecrets, ImChannelStatus, ImInboundAttachment, ImInboundMessage, ImOutboundTarget,
    ImPendingAttachment, ImPlatform, ImTestResult,
};
use super::{
    platform_https_url, read_local_media, read_response_bytes_limited, reconnect_websocket,
    save_inbox_media, ws, AdapterEvent, BoxFuture, ChannelRuntimeContext, ImOutboundClient,
    IM_MAX_ATTACHMENT_BYTES, UNREDIRECTED_HTTP,
};

const API_BASE: &str = "https://api.dingtalk.com/v1.0";
const MEDIA_UPLOAD_URL: &str = "https://oapi.dingtalk.com/media/upload";
const BOT_TOPIC: &str = "/v1.0/im/bot/messages/get";
const ACCESS_TOKEN_HEADER: &str = "x-acs-dingtalk-access-token";
const HTTP_TIMEOUT: Duration = Duration::from_secs(20);
const MAX_CHAT_ROUTES: usize = 1024;

struct DingTalkOutbound {
    http: Client,
    api_base: String,
    app_id: String,
    app_secret: String,
    access_token: Mutex<Option<AccessToken>>,
    chats: SyncMutex<HashMap<String, ChatRoute>>,
}

struct AccessToken {
    value: String,
    refresh_at: Instant,
}

struct SessionWebhook {
    url: Url,
    expires_at_ms: Option<i64>,
}

struct ChatRoute {
    staff_id: Option<String>,
    webhook: Option<SessionWebhook>,
    seen_at: Instant,
}

impl DingTalkOutbound {
    fn new(http: Client, secrets: &ImChannelSecrets) -> Self {
        Self {
            http,
            api_base: API_BASE.to_owned(),
            app_id: secrets
                .app_id
                .as_deref()
                .unwrap_or_default()
                .trim()
                .to_owned(),
            app_secret: secrets
                .app_secret
                .as_deref()
                .unwrap_or_default()
                .trim()
                .to_owned(),
            access_token: Mutex::new(None),
            chats: SyncMutex::default(),
        }
    }

    async fn access_token(&self) -> Result<String, String> {
        let mut cache = self.access_token.lock().await;
        if let Some(token) = cache
            .as_ref()
            .filter(|token| token.refresh_at > Instant::now())
        {
            return Ok(token.value.clone());
        }
        let payload = json!({"appKey": self.app_id, "appSecret": self.app_secret});
        let body = ding_json(
            self.http
                .post(format!("{}/oauth2/accessToken", self.api_base))
                .json(&payload),
            "鉴权",
        )
        .await?;
        let value = nonempty_string(&body, "accessToken").ok_or("钉钉鉴权响应缺少 accessToken")?;
        let lifetime = body["expireIn"].as_u64().unwrap_or(0).min(86_400);
        let refresh_at = Instant::now() + Duration::from_secs(lifetime.saturating_sub(60));
        *cache = Some(AccessToken {
            value: value.to_owned(),
            refresh_at,
        });
        Ok(value.to_owned())
    }

    async fn test_connection(&self) -> ImTestResult {
        match self.access_token().await {
            Ok(_) => ImTestResult {
                ok: true,
                message: "钉钉机器人鉴权成功".into(),
                bot_username: Some(self.app_id.clone()),
            },
            Err(message) => ImTestResult {
                ok: false,
                message,
                bot_username: None,
            },
        }
    }

    async fn connect(
        &self,
        channel_id: &str,
        events: &mpsc::UnboundedSender<AdapterEvent>,
    ) -> Result<(), String> {
        let body = ding_json(
            self.http
                .post(format!("{}/gateway/connections/open", self.api_base))
                .json(&json!({
                    "clientId": self.app_id,
                    "clientSecret": self.app_secret,
                    "subscriptions": [{"type": "CALLBACK", "topic": BOT_TOPIC}],
                    "ua": "kivio-im/1.0",
                    "localIp": "127.0.0.1"
                })),
            "Stream 连接协商",
        )
        .await?;
        let endpoint = nonempty_string(&body, "endpoint").ok_or("钉钉响应缺少 Stream endpoint")?;
        let ticket = nonempty_string(&body, "ticket").ok_or("钉钉响应缺少 Stream ticket")?;
        let mut url = Url::parse(endpoint).map_err(|_| "钉钉 Stream 地址无效")?;
        if url.scheme() != "wss"
            || url.port().is_some()
            || !dingtalk_host(&url)
            || !url.username().is_empty()
            || url.password().is_some()
            || url.fragment().is_some()
        {
            return Err("钉钉 Stream 地址无效".into());
        }
        url.query_pairs_mut().append_pair("ticket", ticket);
        let mut socket = ws::connect_wss(url.as_str()).await?;
        let _ = events.send(AdapterEvent::Status {
            status: ImChannelStatus::Connected,
            error: None,
            bot_username: Some(self.app_id.clone()),
            reconnect_attempt: 0,
        });
        self.run_stream(&mut socket, channel_id, events).await
    }

    async fn run_stream<S: AsyncRead + AsyncWrite + Unpin>(
        &self,
        socket: &mut WebSocketStream<S>,
        channel_id: &str,
        events: &mpsc::UnboundedSender<AdapterEvent>,
    ) -> Result<(), String> {
        while let Some(frame) = socket.next().await {
            let frame = frame.map_err(|_| "钉钉 Stream 收包失败")?;
            match frame {
                Message::Text(text) => {
                    let Ok(frame) = serde_json::from_str::<StreamFrame>(&text) else {
                        continue;
                    };
                    let ack_data = match (frame.kind.as_str(), frame.headers.topic.as_str()) {
                        ("SYSTEM", "ping") => frame.data.clone(),
                        ("SYSTEM", "disconnect") => {
                            let _ = time::timeout(Duration::from_secs(2), socket.close(None)).await;
                            return Ok(());
                        }
                        ("CALLBACK", BOT_TOPIC) => json!("{\"response\":null}"),
                        _ => continue,
                    };
                    let Some(message_id) = frame.headers.message_id else {
                        continue;
                    };
                    let ack = json!({
                        "code": 200,
                        "headers": {"contentType": "application/json", "messageId": message_id},
                        "message": "OK",
                        "data": ack_data,
                    });
                    time::timeout(HTTP_TIMEOUT, socket.send(Message::text(ack.to_string())))
                        .await
                        .map_err(|_| "钉钉 Stream 回执超时")?
                        .map_err(|_| "钉钉 Stream 回执发送失败")?;
                    if frame.kind == "CALLBACK" {
                        if let Some((message, route)) = parse_callback(frame.data, channel_id) {
                            self.remember_chat(&message.chat_id, route);
                            if events.send(AdapterEvent::Inbound(message)).is_err() {
                                return Ok(());
                            }
                        }
                    }
                }
                Message::Ping(_) => socket.flush().await.map_err(|_| "钉钉 Stream Pong 失败")?,
                Message::Close(_) => return Err("钉钉 Stream 已关闭".into()),
                _ => {}
            }
        }
        Err("钉钉 Stream 已断开".into())
    }

    fn remember_chat(&self, chat_id: &str, mut route: ChatRoute) {
        let mut chats = self.chats.lock();
        if let Some(previous) = chats.remove(chat_id) {
            route.staff_id = route.staff_id.or(previous.staff_id);
            if route.webhook.as_ref().and_then(|hook| hook.expires_at_ms)
                < previous
                    .webhook
                    .as_ref()
                    .and_then(|hook| hook.expires_at_ms)
                || route.webhook.is_none()
            {
                route.webhook = previous.webhook;
            }
        } else if chats.len() >= MAX_CHAT_ROUTES {
            if let Some(oldest) = chats
                .iter()
                .min_by_key(|(_, route)| route.seen_at)
                .map(|(id, _)| id.clone())
            {
                chats.remove(&oldest);
            }
        }
        chats.insert(chat_id.to_owned(), route);
    }

    fn reply_webhook(&self, target: &ImOutboundTarget) -> Option<Url> {
        let explicit = target.reply_token.as_deref().and_then(session_webhook_url);
        let chats = self.chats.lock();
        let cached = chats
            .get(&target.chat_id)
            .and_then(|route| route.webhook.as_ref());
        let now = chrono::Utc::now().timestamp_millis();
        match (explicit, cached) {
            (Some(url), Some(hook)) if hook.url == url => hook
                .expires_at_ms
                .is_none_or(|expiry| expiry > now)
                .then_some(url),
            (_, Some(hook)) if hook.expires_at_ms.is_some_and(|expiry| expiry > now) => {
                Some(hook.url.clone())
            }
            (explicit, None) => explicit,
            _ => None,
        }
    }

    fn expire_webhook(&self, chat_id: &str, url: &Url) {
        if let Some(hook) = self
            .chats
            .lock()
            .get_mut(chat_id)
            .and_then(|route| route.webhook.as_mut())
        {
            if &hook.url == url {
                hook.expires_at_ms = Some(0);
            }
        }
    }

    async fn send_openapi(
        &self,
        target: &ImOutboundTarget,
        key: &str,
        params: Value,
    ) -> Result<(), String> {
        let mut payload = json!({
            "robotCode": self.app_id,
            "msgKey": key,
            "msgParam": params.to_string(),
        });
        let path = if target.is_group {
            payload["openConversationId"] = json!(target.chat_id);
            "robot/groupMessages/send"
        } else {
            let staff_id = match self.chats.lock().get(&target.chat_id) {
                Some(route) => route
                    .staff_id
                    .clone()
                    .ok_or("钉钉私聊缺少发送者 Staff ID")?,
                // An explicit DM target or a restored binding supplies a Staff ID directly.
                None => target.chat_id.clone(),
            };
            payload["userIds"] = json!([staff_id]);
            "robot/oToMessages/batchSend"
        };
        let token = self.access_token().await?;
        let response = ding_json(
            self.http
                .post(format!("{}/{path}", self.api_base))
                .header(ACCESS_TOKEN_HEADER, token)
                .json(&payload),
            "发送消息",
        )
        .await?;
        if !target.is_group
            && response["invalidStaffIdList"]
                .as_array()
                .is_some_and(|ids| !ids.is_empty())
        {
            return Err("钉钉拒绝向该 Staff ID 发送消息".into());
        }
        Ok(())
    }
}

fn dingtalk_host(url: &Url) -> bool {
    url.host_str()
        .is_some_and(|host| host.ends_with(".dingtalk.com"))
}

fn session_webhook_url(raw: &str) -> Option<Url> {
    let url = platform_https_url(raw)?;
    dingtalk_host(&url).then_some(url)
}

async fn ding_request(request: RequestBuilder, action: &str) -> Result<reqwest::Response, String> {
    request
        .timeout(HTTP_TIMEOUT)
        .send()
        .await
        .map_err(|err| format!("钉钉{action}失败: {}", err.without_url()))
}

fn ding_accepted(body: &Value) -> bool {
    body.get("errcode")
        .is_none_or(|code| code.as_i64() == Some(0) || code.as_str() == Some("0"))
}

async fn ding_json(request: RequestBuilder, action: &str) -> Result<Value, String> {
    let response = ding_request(request, action).await?;
    if !response.status().is_success() {
        return Err(format!("钉钉{action}失败 (HTTP {})", response.status()));
    }
    let body = response
        .json()
        .await
        .map_err(|err| format!("钉钉{action}响应无效: {}", err.without_url()))?;
    if !ding_accepted(&body) {
        return Err(format!("钉钉{action}被拒绝"));
    }
    Ok(body)
}

/// A definitive rejection can use OpenAPI. A timeout may have delivered the message already.
async fn send_webhook(url: &Url, markdown: &Value) -> Result<bool, String> {
    let response = ding_request(
        UNREDIRECTED_HTTP.get().post(url.clone()).json(&json!({
            "msgtype": "markdown", "markdown": markdown
        })),
        "会话回复",
    )
    .await?;
    let status = response.status();
    if matches!(status.as_u16(), 401 | 403 | 404 | 410) {
        return Ok(false);
    }
    if !status.is_success() {
        return Err(format!("钉钉会话回复失败 (HTTP {status})"));
    }
    let body = response
        .json()
        .await
        .map_err(|err| format!("钉钉会话回复响应无效: {}", err.without_url()))?;
    Ok(ding_accepted(&body))
}

impl ImOutboundClient for DingTalkOutbound {
    fn platform(&self) -> ImPlatform {
        ImPlatform::Dingtalk
    }

    fn send_text<'a>(
        &'a self,
        target: &'a ImOutboundTarget,
        text: &'a str,
    ) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            let mut webhook = self.reply_webhook(target);
            for chunk in outbound_markdown_chunks(self.platform(), text) {
                let title = chunk
                    .lines()
                    .next()
                    .map(str::trim)
                    .filter(|line| !line.is_empty())
                    .unwrap_or("Kivio");
                let params = json!({"title": title, "text": chunk});
                if let Some(url) = &webhook {
                    if send_webhook(url, &params).await? {
                        continue;
                    }
                    self.expire_webhook(&target.chat_id, url);
                    webhook = None;
                }
                self.send_openapi(target, "sampleMarkdown", params).await?;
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
            let bytes = read_local_media(file_path, IM_MAX_ATTACHMENT_BYTES).await?;
            let name = file_path
                .file_name()
                .ok_or("钉钉附件缺少文件名")?
                .to_string_lossy();
            let extension = file_path
                .extension()
                .and_then(|ext| ext.to_str())
                .map(str::to_ascii_lowercase);
            let is_image = matches!(
                extension.as_deref(),
                Some("jpg" | "jpeg" | "png" | "gif" | "webp" | "bmp")
            );
            let kind = if is_image { "image" } else { "file" };
            let token = self.access_token().await?;
            let file = multipart::Part::bytes(bytes).file_name(name.to_string());
            let mut upload = Url::parse(MEDIA_UPLOAD_URL).expect("valid DingTalk upload URL");
            upload
                .query_pairs_mut()
                .append_pair("access_token", &token)
                .append_pair("type", kind);
            let body = ding_json(
                self.http
                    .post(upload)
                    .multipart(multipart::Form::new().part("media", file)),
                "上传媒体",
            )
            .await?;
            let media_id = nonempty_string(&body, "media_id").ok_or("钉钉上传响应缺少 media_id")?;
            let (key, params) = if is_image {
                ("sampleImageMsg", json!({"photoURL": media_id}))
            } else {
                (
                    "sampleFile",
                    json!({
                        "mediaId": media_id,
                        "fileName": name,
                        "fileType": extension.as_deref().unwrap_or("file"),
                    }),
                )
            };
            self.send_openapi(target, key, params).await?;
            if let Some(caption) = caption {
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
            let token = self.access_token().await?;
            let body = ding_json(
                self.http
                    .post(format!("{}/robot/messageFiles/download", self.api_base))
                    .header(ACCESS_TOKEN_HEADER, token)
                    .json(&json!({"downloadCode": pending.url_or_key, "robotCode": self.app_id})),
                "获取附件",
            )
            .await?;
            let url = nonempty_string(&body, "downloadUrl")
                .and_then(platform_https_url)
                .ok_or("钉钉附件下载地址无效")?;
            let response = ding_request(UNREDIRECTED_HTTP.get().get(url), "下载附件").await?;
            if !response.status().is_success() {
                return Err(format!("钉钉下载附件失败 (HTTP {})", response.status()));
            }
            let mime_type = response
                .headers()
                .get(reqwest::header::CONTENT_TYPE)
                .and_then(|mime| mime.to_str().ok())
                .filter(|mime| *mime != "application/octet-stream")
                .map(str::to_owned)
                .or_else(|| pending.mime_type.clone());
            let bytes = read_response_bytes_limited(response, IM_MAX_ATTACHMENT_BYTES).await?;
            let name = nonempty_string(&body, "fileName")
                .or_else(|| nonempty_string(&body, "fieldName"))
                .unwrap_or(&pending.file_name);
            let unique_name = format!("{}_{}", uuid::Uuid::new_v4().simple(), name);
            let path = save_inbox_media(inbox_dir, &unique_name, &bytes)?;
            Ok(Some(ImInboundAttachment {
                file_name: name.to_owned(),
                local_path: path.to_string_lossy().into_owned(),
                mime_type,
            }))
        })
    }
}

#[derive(Deserialize)]
struct StreamFrame {
    #[serde(rename = "type")]
    kind: String,
    headers: StreamHeaders,
    #[serde(default)]
    data: Value,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct StreamHeaders {
    topic: String,
    message_id: Option<String>,
}

fn nonempty_string<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value
        .get(key)?
        .as_str()
        .map(str::trim)
        .filter(|value| !value.is_empty())
}

fn strip_bot_mention<'a>(text: &'a str, payload: &Value) -> &'a str {
    let text = text.trim();
    let Some(mention) = text.strip_prefix('@') else {
        return text;
    };
    let bot_names = [
        nonempty_string(payload, "chatbotNick"),
        nonempty_string(payload, "chatbotName"),
        nonempty_string(payload, "chatbotUserId"),
        Some("bot"),
    ];
    let separator = |ch: char| ch.is_whitespace() || matches!(ch, ':' | '：' | ',' | '，');
    for name in bot_names.into_iter().flatten() {
        if let Some(tail) = mention.strip_prefix(name) {
            if tail.is_empty() || tail.starts_with(separator) {
                return tail.trim_start_matches(separator);
            }
        }
    }
    text
}

fn parse_callback(data: Value, channel_id: &str) -> Option<(ImInboundMessage, ChatRoute)> {
    let data = match data {
        Value::String(data) => serde_json::from_str(&data).ok()?,
        data => data,
    };
    let platform_message_id = nonempty_string(&data, "msgId")?.to_owned();
    let chat_id = nonempty_string(&data, "conversationId")?.to_owned();
    let is_group = match nonempty_string(&data, "conversationType")? {
        "1" => false,
        "2" => true,
        _ => return None,
    };
    let staff_id = nonempty_string(&data, "senderStaffId");
    let sender_id = staff_id
        .or_else(|| nonempty_string(&data, "senderId"))?
        .to_owned();
    let content = &data["content"];
    let text = nonempty_string(&data["text"], "content")
        .map(str::to_owned)
        .unwrap_or_else(|| {
            content["richText"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|segment| segment["text"].as_str())
                .collect()
        });
    let mut pending_attachments = Vec::new();
    if let Some(kind @ ("picture" | "file" | "audio")) = nonempty_string(&data, "msgtype") {
        if let Some(attachment) = media_attachment(content, kind) {
            pending_attachments.push(attachment);
        }
    }
    if let Some(rich_text) = content["richText"].as_array() {
        pending_attachments.extend(
            rich_text
                .iter()
                .filter(|segment| segment["type"] == "picture")
                .filter_map(|segment| media_attachment(segment, "picture")),
        );
    }

    let reply_url = nonempty_string(&data, "sessionWebhook").and_then(session_webhook_url);
    let reply_token = reply_url.as_ref().map(ToString::to_string);
    let route = ChatRoute {
        staff_id: staff_id.filter(|_| !is_group).map(str::to_owned),
        webhook: reply_url.map(|url| SessionWebhook {
            url,
            expires_at_ms: data["sessionWebhookExpiredTime"]
                .as_i64()
                .or_else(|| data["sessionWebhookExpiredTime"].as_str()?.parse().ok()),
        }),
        seen_at: Instant::now(),
    };
    Some((
        ImInboundMessage {
            channel_id: channel_id.to_owned(),
            platform: ImPlatform::Dingtalk,
            thread_key: chat_id.clone(),
            chat_id,
            platform_message_id,
            thread_id: None,
            is_group,
            mentioned_bot: !is_group || data["isInAtList"].as_bool().unwrap_or(true),
            is_at_all: false,
            quoted_text: None,
            quoted_sender: None,
            sender_id,
            sender_name: nonempty_string(&data, "senderNick").map(str::to_owned),
            text: strip_bot_mention(&text, &data).to_owned(),
            attachments: Vec::new(),
            pending_attachments,
            reply_token,
            action_payload: None,
        },
        route,
    ))
}

fn media_attachment(content: &Value, kind: &str) -> Option<ImPendingAttachment> {
    let code = nonempty_string(content, "downloadCode")?;
    let (name, default_mime) = match kind {
        "picture" => ("dingtalk-image.jpg", Some("image/jpeg")),
        "audio" => ("dingtalk-voice.amr", Some("audio/amr")),
        _ => ("dingtalk-file", None),
    };
    Some(ImPendingAttachment {
        file_name: nonempty_string(content, "fileName")
            .unwrap_or(name)
            .to_owned(),
        mime_type: nonempty_string(content, "contentType")
            .or(default_mime)
            .map(str::to_owned),
        url_or_key: code.to_owned(),
        aes_key: None,
        kind: kind.to_owned(),
        extra: Value::Null,
    })
}

pub(super) fn spawn(
    ctx: ChannelRuntimeContext,
    events: mpsc::UnboundedSender<AdapterEvent>,
    cancel: CancellationToken,
) -> Arc<dyn ImOutboundClient> {
    let outbound = Arc::new(DingTalkOutbound::new(ctx.http, &ctx.secrets));
    let runtime = Arc::clone(&outbound);
    let channel_id = ctx.config.id;
    tauri::async_runtime::spawn(async move {
        reconnect_websocket(&events, cancel, || runtime.connect(&channel_id, &events)).await;
    });
    outbound
}

pub(super) async fn test_connection(http: &Client, secrets: &ImChannelSecrets) -> ImTestResult {
    DingTalkOutbound::new(http.clone(), secrets)
        .test_connection()
        .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{http::HeaderMap, routing::post, Json, Router};
    use tokio_tungstenite::tungstenite::protocol::Role;

    fn mock_client() -> DingTalkOutbound {
        DingTalkOutbound::new(
            Client::builder().no_proxy().build().unwrap(),
            &ImChannelSecrets {
                app_id: Some("app-key".into()),
                app_secret: Some("app-secret".into()),
                ..Default::default()
            },
        )
    }

    fn callback(conversation_type: &str) -> Value {
        json!({
            "conversationType": conversation_type,
            "conversationId": "cid123",
            "msgId": "msg123",
            "senderStaffId": "staff123",
            "senderId": "opaque123",
            "senderNick": "Ada",
            "msgtype": "text",
            "text": {"content": "  hello  "},
            "sessionWebhook": "https://oapi.dingtalk.com/robot/sendBySession?session=token",
            "sessionWebhookExpiredTime": 2_000_000_000_000_i64
        })
    }

    #[test]
    fn parses_direct_and_group_callbacks_with_mentions_and_media() {
        let dm = callback("1");
        let (direct, route) = parse_callback(json!(dm.to_string()), "channel").unwrap();
        assert_eq!(direct.channel_id, "channel");
        assert_eq!(direct.chat_id, "cid123");
        assert_eq!(direct.thread_key, "cid123");
        assert_eq!(direct.platform_message_id, "msg123");
        assert_eq!(direct.sender_id, "staff123");
        assert_eq!(direct.sender_name.as_deref(), Some("Ada"));
        assert_eq!(direct.text, "hello");
        assert!(!direct.is_group);
        assert!(direct.mentioned_bot);
        assert_eq!(route.staff_id.as_deref(), Some("staff123"));
        assert_eq!(direct.reply_token.as_deref(), dm["sessionWebhook"].as_str());
        assert_eq!(
            route.webhook.unwrap().expires_at_ms,
            Some(2_000_000_000_000)
        );

        let mut group = callback("2");
        group.as_object_mut().unwrap().remove("senderStaffId");
        group.as_object_mut().unwrap().remove("text");
        group["msgtype"] = json!("richText");
        group["chatbotNick"] = json!("小K");
        group["content"] = json!({"richText": [
            {"text": " @小K：看"}, {"type": "picture", "downloadCode": "photo"}, {"text": "这里"}
        ]});
        let (message, route) = parse_callback(group.clone(), "channel").unwrap();
        assert!(message.is_group && message.mentioned_bot);
        assert_eq!(message.sender_id, "opaque123");
        assert_eq!(message.text, "看这里");
        assert_eq!(message.pending_attachments[0].url_or_key, "photo");
        assert!(route.staff_id.is_none());

        group["isInAtList"] = json!(false);
        group["sessionWebhook"] = json!("https://oapi.dingtalk.com.invalid/robot");
        group["msgtype"] = json!("audio");
        group["content"] = json!({"downloadCode": "voice"});
        let (message, route) = parse_callback(group, "channel").unwrap();
        assert!(!message.mentioned_bot);
        assert!(message.reply_token.is_none());
        assert!(route.webhook.is_none());
        assert_eq!(
            message.pending_attachments[0].file_name,
            "dingtalk-voice.amr"
        );
        assert_eq!(
            message.pending_attachments[0].mime_type.as_deref(),
            Some("audio/amr")
        );

        let mut file = callback("1");
        file["msgtype"] = json!("file");
        file["content"] = json!({"downloadCode": "doc", "fileName": "hello.pdf"});
        assert_eq!(
            parse_callback(file, "channel")
                .unwrap()
                .0
                .pending_attachments[0]
                .file_name,
            "hello.pdf"
        );
    }

    #[test]
    fn accepts_only_https_webhooks_on_dingtalk_subdomains() {
        for (url, allowed) in [
            (
                "https://oapi.dingtalk.com/robot/sendBySession?session=abc",
                true,
            ),
            ("https://api.dingtalk.com:443/robot", true),
            ("https://dingtalk.com/robot", false),
            ("http://oapi.dingtalk.com/robot", false),
            ("https://oapi.dingtalk.com:444/robot", false),
            ("https://oapi.dingtalk.com.evil.test/robot", false),
            ("https://fakedingtalk.com/robot", false),
            ("https://oapi.dingtalk.com@evil.test/robot", false),
            ("https://evil.test@oapi.dingtalk.com/robot", false),
        ] {
            assert_eq!(session_webhook_url(url).is_some(), allowed, "{url}");
        }
    }

    #[tokio::test]
    async fn stream_acks_system_ping_and_callback_before_decoding_and_closes_on_disconnect() {
        let (client, server) = tokio::io::duplex(8192);
        let mut server = WebSocketStream::from_raw_socket(server, Role::Server, None).await;
        let (tx, mut rx) = mpsc::unbounded_channel();
        let task = tokio::spawn(async move {
            let mut client = WebSocketStream::from_raw_socket(client, Role::Client, None).await;
            mock_client().run_stream(&mut client, "channel", &tx).await
        });
        time::timeout(Duration::from_secs(3), async {
            let data = json!("{\"opaque\":\"test\"}");
            for (id, kind, topic, data, expected_ack) in [
                ("ping-1", "SYSTEM", "ping", data.clone(), data),
                (
                    "bad-1",
                    "CALLBACK",
                    BOT_TOPIC,
                    json!("not-json"),
                    json!("{\"response\":null}"),
                ),
                (
                    "bot-1",
                    "CALLBACK",
                    BOT_TOPIC,
                    callback("1"),
                    json!("{\"response\":null}"),
                ),
            ] {
                server
                    .send(Message::text(
                        json!({
                            "type": kind,
                            "headers": {"topic": topic, "messageId": id},
                            "data": data
                        })
                        .to_string(),
                    ))
                    .await
                    .unwrap();
                let frame = server.next().await.unwrap().unwrap().into_text().unwrap();
                let ack: Value = serde_json::from_str(&frame).unwrap();
                assert_eq!(
                    ack,
                    json!({
                        "code": 200,
                        "headers": {"contentType": "application/json", "messageId": id},
                        "message": "OK",
                        "data": expected_ack
                    })
                );
            }
            let Some(AdapterEvent::Inbound(message)) = rx.recv().await else {
                panic!("expected inbound callback");
            };
            assert_eq!(message.platform_message_id, "msg123");
            assert!(rx.try_recv().is_err());
            server
                .send(Message::text(
                    json!({
                        "type": "SYSTEM",
                        "headers": {"topic": "disconnect"},
                        "data": "{}"
                    })
                    .to_string(),
                ))
                .await
                .unwrap();
            assert!(matches!(server.next().await, Some(Ok(Message::Close(_)))));
            task.await.unwrap().unwrap();
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn openapi_authenticates_and_sends_markdown_to_group_and_cached_staff_id() {
        let (tx, mut requests) = mpsc::unbounded_channel();
        let group_tx = tx.clone();
        let dm_tx = tx.clone();
        let server = Router::new()
            .route(
                "/oauth2/accessToken",
                post(move |Json(body): Json<Value>| {
                    let tx = tx.clone();
                    async move {
                        assert_eq!(body, json!({"appKey":"app-key","appSecret":"app-secret"}));
                        tx.send(("auth", body)).unwrap();
                        Json(json!({"accessToken":"access-token","expireIn":7200}))
                    }
                }),
            )
            .route(
                "/robot/groupMessages/send",
                post(move |headers: HeaderMap, Json(body): Json<Value>| {
                    let tx = group_tx.clone();
                    async move {
                        assert_eq!(headers[ACCESS_TOKEN_HEADER], "access-token");
                        tx.send(("group", body)).unwrap();
                        Json(json!({"processQueryKey":"ok"}))
                    }
                }),
            )
            .route(
                "/robot/oToMessages/batchSend",
                post(move |headers: HeaderMap, Json(body): Json<Value>| {
                    let tx = dm_tx.clone();
                    async move {
                        assert_eq!(headers[ACCESS_TOKEN_HEADER], "access-token");
                        if body["userIds"] == json!(["unknown-staff"]) {
                            return Json(json!({"invalidStaffIdList": ["unknown-staff"]}));
                        }
                        tx.send(("dm", body)).unwrap();
                        Json(json!({"processQueryKey":"ok"}))
                    }
                }),
            );
        let mut client = mock_client();
        client.api_base = super::super::mock_http(server)
            .await
            .as_str()
            .trim_end_matches('/')
            .to_owned();

        let test = client.test_connection().await;
        assert!(test.ok, "{}", test.message);
        assert_eq!(test.bot_username.as_deref(), Some("app-key"));
        let group = ImOutboundTarget {
            chat_id: "cid-group".into(),
            thread_id: None,
            is_group: true,
            reply_to_message_id: None,
            reply_token: None,
        };
        let text = format!(
            "Metric | Value\n--- | ---\nCount | 5\n\n{}",
            "字".repeat(4001)
        );
        client.send_text(&group, &text).await.unwrap();

        let mut dm = callback("1");
        dm["sessionWebhookExpiredTime"] = json!(1);
        let (message, route) = parse_callback(dm, "channel").unwrap();
        client.remember_chat(&message.chat_id, route);
        let direct = ImOutboundTarget {
            chat_id: message.chat_id,
            is_group: false,
            reply_token: message.reply_token,
            ..group
        };
        client.send_text(&direct, "hello **Ada**").await.unwrap();
        let unknown_staff = ImOutboundTarget {
            chat_id: "unknown-staff".into(),
            reply_token: None,
            ..direct
        };
        assert!(client
            .send_text(&unknown_staff, "hello")
            .await
            .unwrap_err()
            .contains("Staff ID"));

        assert_eq!(requests.try_recv().unwrap().0, "auth");
        let mut chunks = Vec::new();
        let mut direct_sends = 0;
        while let Ok((kind, body)) = requests.try_recv() {
            assert_eq!(body["robotCode"], "app-key");
            assert_eq!(body["msgKey"], "sampleMarkdown");
            let params: Value = serde_json::from_str(body["msgParam"].as_str().unwrap()).unwrap();
            let text = params["text"].as_str().unwrap();
            match kind {
                "group" => {
                    assert_eq!(body["openConversationId"], "cid-group");
                    assert!(text.chars().count() <= 4000);
                    assert_eq!(params["title"], text.lines().next().unwrap());
                    chunks.push(text.to_owned());
                }
                "dm" => {
                    direct_sends += 1;
                    assert_eq!(body["userIds"], json!(["staff123"]));
                    assert_eq!(text, "hello **Ada**");
                }
                _ => panic!("unexpected request {kind}"),
            }
        }
        assert_eq!(direct_sends, 1);
        assert!(chunks.len() > 1);
        assert!(chunks[0].contains("Metric: Count · Value: 5"));
        assert_eq!(chunks.concat().matches('字').count(), 4001);
    }

    #[tokio::test]
    async fn token_test_rejects_success_response_without_access_token() {
        let server = Router::new().route(
            "/oauth2/accessToken",
            post(|| async { Json(json!({"expireIn":7200})) }),
        );
        let mut client = mock_client();
        client.api_base = super::super::mock_http(server)
            .await
            .as_str()
            .trim_end_matches('/')
            .to_owned();
        let result = client.test_connection().await;
        assert!(!result.ok);
        assert!(result.message.contains("accessToken"));
    }
}
