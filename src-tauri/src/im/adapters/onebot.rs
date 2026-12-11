use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use base64::Engine;
use futures::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio::net::TcpStream;
use tokio::sync::{mpsc, oneshot, watch};
use tokio::time::{timeout, Instant};
use tokio_tungstenite::{
    connect_async,
    tungstenite::{client::IntoClientRequest, http::header, Message},
    MaybeTlsStream, WebSocketStream,
};
use tokio_util::sync::CancellationToken;

use super::super::{
    format::markdown_to_plain_text,
    types::{
        ImChannelSecrets, ImInboundAttachment, ImInboundMessage, ImOutboundTarget,
        ImPendingAttachment, ImPlatform, ImPlatformOptions, ImTestResult,
    },
};
use super::{
    connection_test_result, emit_connected, read_local_media, read_response_bytes_limited,
    reconnect_websocket, save_pending_attachment, AdapterEvent, BoxFuture, ChannelRuntimeContext,
    ImOutboundClient, IM_MAX_ATTACHMENT_BYTES, UNREDIRECTED_HTTP,
};

const ACTION_TIMEOUT: Duration = Duration::from_secs(15);
const QUOTE_TIMEOUT: Duration = Duration::from_secs(3);
const MAX_UPLOAD_BYTES: usize = 10 * 1024 * 1024;
const MAX_IN_FLIGHT: usize = 64;
type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;
type Reply = Result<Value, String>;

struct OneBot {
    url: reqwest::Url,
    token: Option<String>,
    connected: watch::Receiver<Option<mpsc::Sender<Action>>>,
}

struct Action {
    name: &'static str,
    params: Value,
    deadline: Instant,
    result: oneshot::Sender<Reply>,
}

struct Identity {
    id: i64,
    nickname: String,
}

impl Identity {
    fn display_name(&self) -> String {
        format!("{} ({})", self.nickname, self.id)
    }
}

async fn open(url: &reqwest::Url, token: Option<&str>) -> Result<Socket, String> {
    let mut request = url
        .as_str()
        .into_client_request()
        .map_err(|_| "无效的 OneBot WebSocket 地址")?;
    if let Some(token) = token {
        let mut value = format!("Bearer {token}")
            .parse::<header::HeaderValue>()
            .map_err(|_| "无效的 OneBot Access Token")?;
        value.set_sensitive(true);
        request.headers_mut().insert(header::AUTHORIZATION, value);
    }
    let (socket, _) = timeout(Duration::from_secs(20), connect_async(request))
        .await
        .map_err(|_| "OneBot WebSocket 连接超时")?
        .map_err(|_| "OneBot WebSocket 握手失败")?;
    Ok(socket)
}

async fn call(
    actions: &mpsc::Sender<Action>,
    name: &'static str,
    params: Value,
    limit: Duration,
) -> Reply {
    let (result, response) = oneshot::channel();
    let deadline = Instant::now() + limit;
    tokio::time::timeout_at(deadline, async {
        actions
            .send(Action {
                name,
                params,
                deadline,
                result,
            })
            .await
            .map_err(|_| "OneBot WebSocket 已断开".to_string())?;
        response
            .await
            .map_err(|_| "OneBot WebSocket 已断开".to_string())?
    })
    .await
    .map_err(|_| format!("OneBot {name} 超时"))?
}

async fn drive_socket(
    socket: &mut Socket,
    mut commands: mpsc::Receiver<Action>,
    messages: Option<mpsc::Sender<Value>>,
) -> Result<(), String> {
    let mut pending: HashMap<String, Action> = HashMap::new();
    let mut cleanup = tokio::time::interval(Duration::from_secs(1));
    loop {
        tokio::select! {
            frame = socket.next() => match frame {
                Some(Ok(Message::Text(raw))) => {
                    let Ok(data) = serde_json::from_str::<Value>(&raw) else { continue };
                    if let Some(echo) = data["echo"].as_str() {
                        if let Some(action) = pending.remove(echo) {
                            let result = match data["retcode"].as_i64() {
                                Some(0) => Ok(data["data"].clone()),
                                Some(code) => Err(format!("OneBot {} 返回错误 ({code})", action.name)),
                                None => Err(format!("OneBot {} 响应无效", action.name)),
                            };
                            let _ = action.result.send(result);
                        }
                    } else if data["post_type"].as_str() == Some("message") {
                        if let Some(messages) = &messages {
                            messages.try_send(data).map_err(|_| "OneBot 入站消息队列已满或关闭")?;
                        }
                    }
                }
                Some(Ok(Message::Ping(_))) => socket.flush().await
                    .map_err(|_| "OneBot WebSocket 心跳发送失败")?,
                Some(Ok(Message::Close(_))) | None => return Ok(()),
                Some(Err(_)) => return Err("OneBot WebSocket 连接中断".into()),
                _ => {}
            },
            action = commands.recv() => {
                let Some(action) = action else { return Ok(()) };
                if action.result.is_closed() {
                    continue;
                }
                if action.deadline <= Instant::now() {
                    let _ = action.result.send(Err(format!("OneBot {} 超时", action.name)));
                    continue;
                }
                if pending.len() >= MAX_IN_FLIGHT {
                    let _ = action.result.send(Err("OneBot 并行请求过多".into()));
                    continue;
                }
                let echo = uuid::Uuid::new_v4().to_string();
                let frame = json!({"action": action.name, "params": action.params, "echo": echo});
                tokio::time::timeout_at(action.deadline, socket.send(Message::text(frame.to_string())))
                    .await.map_err(|_| "OneBot WebSocket 发送超时")?
                    .map_err(|_| "OneBot WebSocket 发送失败")?;
                pending.insert(echo, action);
            }
            _ = cleanup.tick() => {
                pending.retain(|_, action| !action.result.is_closed());
            }
        }
    }
}

async fn login(actions: &mpsc::Sender<Action>) -> Result<Identity, String> {
    let info = call(actions, "get_login_info", json!({}), ACTION_TIMEOUT).await?;
    let id = number(&info["user_id"]).ok_or("OneBot 未返回登录用户 ID")?;
    let nickname = info["nickname"].as_str().unwrap_or("QQ").into();
    Ok(Identity { id, nickname })
}

impl OneBot {
    async fn run(
        &self,
        channel_id: &str,
        events: &mpsc::UnboundedSender<AdapterEvent>,
        connected: &watch::Sender<Option<mpsc::Sender<Action>>>,
    ) -> Result<(), String> {
        let mut socket = open(&self.url, self.token.as_deref()).await?;
        let (actions, commands) = mpsc::channel(MAX_IN_FLIGHT);
        let (messages, mut incoming) = mpsc::channel(128);
        let process = async {
            let user = login(&actions).await?;
            connected.send_replace(Some(actions.clone()));
            emit_connected(events, &user.display_name());
            while let Some(event) = incoming.recv().await {
                let Some((mut msg, reply_id)) = inbound(&event, channel_id, user.id) else {
                    continue;
                };
                if let Some(id) = reply_id {
                    if let Ok(reply) = call(
                        &actions,
                        "get_msg",
                        json!({"message_id": id}),
                        QUOTE_TIMEOUT,
                    )
                    .await
                    {
                        let parsed = parse_message(message_body(&reply), user.id);
                        msg.quoted_text = Some(parsed.text).filter(|text| !text.is_empty());
                        msg.quoted_sender = sender_name(&reply).or_else(|| {
                            number(&reply["sender"]["user_id"])
                                .or_else(|| number(&reply["user_id"]))
                                .map(|id| id.to_string())
                        });
                    }
                }
                let _ = events.send(AdapterEvent::Inbound(msg));
            }
            Ok(())
        };

        let result = tokio::select! {
            result = drive_socket(&mut socket, commands, Some(messages)) => result,
            result = process => result,
        };
        connected.send_replace(None);
        let _ = timeout(Duration::from_secs(1), socket.close(None)).await;
        result
    }

    async fn action(&self, action: &'static str, params: Value) -> Reply {
        let actions = self
            .connected
            .borrow()
            .clone()
            .ok_or("OneBot WebSocket 尚未连接")?;
        call(&actions, action, params, ACTION_TIMEOUT).await
    }

    async fn send_segments(
        &self,
        target: &ImOutboundTarget,
        segments: Vec<Value>,
    ) -> Result<(), String> {
        let (send, _, mut params) = message_actions(target)?;
        params["message"] = json!(segments);
        self.action(send, params).await?;
        Ok(())
    }

    fn attachment_url(&self, raw: &str) -> Option<reqwest::Url> {
        let url = reqwest::Url::parse(raw).ok()?;
        let host = url.host_str()?;
        if !url.username().is_empty() || url.password().is_some() || url.fragment().is_some() {
            return None;
        }
        let bridge_scheme = if self.url.scheme() == "wss" {
            "https"
        } else {
            "http"
        };
        let same_server = self.url.host_str() == Some(host)
            && self.url.port_or_known_default() == url.port_or_known_default()
            && url.scheme() == bridge_scheme;
        let qq_cdn = url.scheme() == "https"
            && url.port().is_none()
            && [
                ".qq.com",
                ".qq.com.cn",
                ".qpic.cn",
                ".qlogo.cn",
                ".gtimg.cn",
            ]
            .iter()
            .any(|suffix| host.ends_with(suffix));
        (same_server || qq_cdn).then_some(url)
    }

    async fn fetch_remote_attachment_bytes(&self, url: reqwest::Url) -> Result<Vec<u8>, String> {
        let response = UNREDIRECTED_HTTP
            .get()
            .get(url)
            .timeout(Duration::from_secs(30))
            .send()
            .await
            .map_err(|err| err.without_url().to_string())?;
        if !response.status().is_success() {
            return Err(format!("OneBot 附件下载失败 ({})", response.status()));
        }
        read_response_bytes_limited(response, IM_MAX_ATTACHMENT_BYTES).await
    }

    async fn resolve_attachment_via_api(
        &self,
        pending: &ImPendingAttachment,
    ) -> Result<Vec<u8>, String> {
        let file_id = pending.url_or_key.trim();
        if !is_safe_onebot_file_id(file_id) {
            return Err("拒绝读取 OneBot 本地文件路径".into());
        }
        let (action, params) = match pending.kind.as_str() {
            "image" => ("get_image", json!({ "file": file_id })),
            "file" => ("get_file", json!({ "file_id": file_id })),
            _ => return Err("无效的 OneBot 附件地址".into()),
        };
        let data = self.action(action, params).await?;
        if let Some(encoded) = data["base64"].as_str().filter(|s| !s.trim().is_empty()) {
            let max_encoded = (IM_MAX_ATTACHMENT_BYTES / 3 + 2) * 4;
            if encoded.len() > max_encoded {
                return Err(format!("附件超过 {IM_MAX_ATTACHMENT_BYTES} 字节上限"));
            }
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(encoded.trim())
                .map_err(|_| "无效的 OneBot 附件 Base64 数据")?;
            if bytes.len() > IM_MAX_ATTACHMENT_BYTES {
                return Err(format!("附件超过 {IM_MAX_ATTACHMENT_BYTES} 字节上限"));
            }
            return Ok(bytes);
        }
        if let Some(url) = data["url"]
            .as_str()
            .and_then(|raw| self.attachment_url(raw))
        {
            return self.fetch_remote_attachment_bytes(url).await;
        }
        Err("无效的 OneBot 附件地址".into())
    }
}

fn is_safe_onebot_file_id(raw: &str) -> bool {
    let trimmed = raw.trim();
    !trimmed.is_empty()
        && !trimmed.starts_with('.')
        && !trimmed.contains('/')
        && !trimmed.contains('\\')
        && !trimmed.contains("..")
        && !trimmed.contains(':')
        && !trimmed.chars().any(char::is_control)
}

fn number(value: &Value) -> Option<i64> {
    value.as_i64().or_else(|| value.as_str()?.parse().ok())
}

fn message_actions(
    target: &ImOutboundTarget,
) -> Result<(&'static str, &'static str, Value), String> {
    let id = target
        .chat_id
        .parse::<i64>()
        .map_err(|_| "无效的 OneBot 聊天 ID")?;
    if target.is_group {
        Ok((
            "send_group_msg",
            "upload_group_file",
            json!({"group_id": id}),
        ))
    } else {
        Ok((
            "send_private_msg",
            "upload_private_file",
            json!({"user_id": id}),
        ))
    }
}

fn message_body(event: &Value) -> &Value {
    let message = &event["message"];
    if message.is_array() || message.is_string() {
        message
    } else {
        &event["raw_message"]
    }
}

fn sender_name(event: &Value) -> Option<String> {
    let sender = &event["sender"];
    sender["card"]
        .as_str()
        .filter(|name| !name.is_empty())
        .or_else(|| sender["nickname"].as_str())
        .map(str::to_owned)
}

fn inbound(
    event: &Value,
    channel_id: &str,
    self_id: i64,
) -> Option<(ImInboundMessage, Option<i64>)> {
    if event["post_type"].as_str()? != "message" {
        return None;
    }
    let user_id = number(&event["user_id"])?;
    if user_id == self_id {
        return None;
    }
    let is_group = match event["message_type"].as_str()? {
        "group" => true,
        "private" => false,
        _ => return None,
    };
    let chat_id = if is_group {
        number(&event["group_id"])?
    } else {
        user_id
    }
    .to_string();
    let parsed = parse_message(message_body(event), self_id);
    let mentioned_bot = !is_group || parsed.mentioned_bot;
    if parsed.text.is_empty() && parsed.attachments.is_empty() && !(is_group && mentioned_bot) {
        return None;
    }
    let msg = ImInboundMessage {
        channel_id: channel_id.into(),
        platform: ImPlatform::Onebot,
        platform_message_id: number(&event["message_id"])?.to_string(),
        thread_key: format!("{}:{chat_id}", if is_group { "group" } else { "dm" }),
        chat_id,
        thread_id: None,
        is_group,
        mentioned_bot,
        is_at_all: parsed.is_at_all,
        quoted_text: None,
        quoted_sender: None,
        sender_id: user_id.to_string(),
        sender_name: sender_name(event),
        text: parsed.text,
        attachments: Vec::new(),
        pending_attachments: parsed.attachments,
        reply_token: None,
        action_payload: None,
    };
    Some((msg, parsed.reply_id))
}

#[derive(Default)]
struct ParsedMessage {
    text: String,
    mentioned_bot: bool,
    is_at_all: bool,
    reply_id: Option<i64>,
    attachments: Vec<ImPendingAttachment>,
}

impl ParsedMessage {
    fn segment(&mut self, kind: &str, data: &Value, self_id: i64) {
        match kind {
            "text" => self
                .text
                .push_str(data["text"].as_str().unwrap_or_default()),
            "at" => {
                self.mentioned_bot |= number(&data["qq"]) == Some(self_id);
                if data["qq"].as_str() == Some("all") {
                    self.is_at_all = true;
                    self.text.push_str("@全体成员 ");
                }
            }
            "reply" => self.reply_id = self.reply_id.or_else(|| number(&data["id"])),
            "image" | "record" | "file" => {
                let url = data["url"].as_str().filter(|s| !s.trim().is_empty());
                let Some(source) =
                    url.or_else(|| data["file"].as_str().filter(|s| !s.trim().is_empty()))
                else {
                    return;
                };
                let fallback = match kind {
                    "image" => "onebot-image.jpg",
                    "record" => "onebot-voice.amr",
                    _ => "onebot-attachment",
                };
                let name = data["name"]
                    .as_str()
                    .or_else(|| data["file_name"].as_str())
                    .or_else(|| {
                        data["file"]
                            .as_str()
                            .and_then(|file| Path::new(file).file_name()?.to_str())
                    })
                    .filter(|name| !name.is_empty())
                    .unwrap_or(fallback);
                let mime = if kind == "record" {
                    Some("audio/amr".into())
                } else {
                    Some(crate::chat::attachments::mime_type_for_attachment(name).into())
                };
                self.attachments.push(ImPendingAttachment {
                    file_name: name.to_owned(),
                    mime_type: mime,
                    url_or_key: source.to_owned(),
                    aes_key: None,
                    kind: kind.to_owned(),
                    extra: Value::Null,
                });
            }
            _ => {}
        }
    }
}

fn decode_cq(raw: &str, parameter: bool) -> String {
    let text = raw.replace("&#91;", "[").replace("&#93;", "]");
    let text = if parameter {
        text.replace("&#44;", ",")
    } else {
        text
    };
    text.replace("&amp;", "&")
}

fn parse_message(message: &Value, self_id: i64) -> ParsedMessage {
    let mut parsed = ParsedMessage::default();
    if let Some(segments) = message.as_array() {
        for segment in segments {
            if let Some(kind) = segment["type"].as_str() {
                parsed.segment(kind, &segment["data"], self_id);
            }
        }
    } else if let Some(mut raw) = message.as_str() {
        while let Some((before, tail)) = raw.split_once("[CQ:") {
            let Some((code, after)) = tail.split_once(']') else {
                break;
            };
            parsed.text.push_str(&decode_cq(before, false));
            let mut fields = code.split(',');
            let kind = fields.next().unwrap_or_default();
            let data = fields
                .filter_map(|field| {
                    let (key, value) = field.split_once('=')?;
                    Some((key.to_owned(), Value::String(decode_cq(value, true))))
                })
                .collect::<serde_json::Map<String, Value>>();
            parsed.segment(kind, &Value::Object(data), self_id);
            raw = after;
        }
        parsed.text.push_str(&decode_cq(raw, false));
    }
    parsed.text = parsed.text.trim().to_owned();
    parsed
}

fn text_segment(text: &str) -> Value {
    json!({"type": "text", "data": {"text": text}})
}

fn group_reply(target: &ImOutboundTarget) -> Vec<Value> {
    target
        .reply_to_message_id
        .as_deref()
        .filter(|_| target.is_group)
        .and_then(|id| id.parse::<i64>().ok())
        .map(|id| json!({"type": "reply", "data": {"id": id}}))
        .into_iter()
        .collect()
}

impl ImOutboundClient for OneBot {
    fn platform(&self) -> ImPlatform {
        ImPlatform::Onebot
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
            let text = markdown_to_plain_text(text);
            let limit = self.platform().max_text_chars();
            let mut remaining = text.as_str();
            let mut segments = group_reply(target);
            while !remaining.is_empty() {
                let end = remaining
                    .char_indices()
                    .nth(limit)
                    .map_or(remaining.len(), |(i, _)| i);
                segments.push(text_segment(&remaining[..end]));
                self.send_segments(target, std::mem::take(&mut segments))
                    .await?;
                remaining = &remaining[end..];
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
            let bytes = read_local_media(file_path, MAX_UPLOAD_BYTES).await?;
            let file = format!(
                "base64://{}",
                base64::engine::general_purpose::STANDARD.encode(bytes)
            );
            let name = file_path
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or("attachment");
            if crate::chat::attachments::mime_type_for_attachment(name).starts_with("image/") {
                let mut segments = group_reply(target);
                segments.push(json!({"type": "image", "data": {"file": file}}));
                self.send_segments(target, segments).await?;
            } else {
                let (_, upload, mut params) = message_actions(target)?;
                params["file"] = json!(file);
                params["name"] = json!(name);
                self.action(upload, params).await?;
            }
            if let Some(caption) = caption.filter(|text| !text.trim().is_empty()) {
                let follow_up = ImOutboundTarget {
                    reply_to_message_id: None,
                    ..target.clone()
                };
                let _ = self.send_text(&follow_up, caption).await;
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
            let bytes = if let Some(url) = self.attachment_url(&pending.url_or_key) {
                self.fetch_remote_attachment_bytes(url).await?
            } else {
                self.resolve_attachment_via_api(pending).await?
            };
            save_pending_attachment(pending, inbox_dir, &bytes).await
        })
    }
}

fn endpoint(options: &ImPlatformOptions) -> Result<reqwest::Url, String> {
    options.validate_options_for(ImPlatform::Onebot)?;
    reqwest::Url::parse(options.server_url.as_deref().unwrap_or_default().trim())
        .map_err(|_| "无效的 OneBot WebSocket 地址".into())
}

fn token(secrets: &ImChannelSecrets) -> Option<&str> {
    secrets
        .bot_token
        .as_deref()
        .map(str::trim)
        .filter(|token| !token.is_empty())
}

pub(super) fn spawn(
    ctx: ChannelRuntimeContext,
    events: mpsc::UnboundedSender<AdapterEvent>,
    cancel: CancellationToken,
) -> Result<Arc<dyn ImOutboundClient>, String> {
    let (connected, receiver) = watch::channel(None);
    let client = Arc::new(OneBot {
        url: endpoint(&ctx.config.platform_options)?,
        token: token(&ctx.secrets).map(str::to_owned),
        connected: receiver,
    });
    let runtime = Arc::clone(&client);
    let channel_id = ctx.config.id;
    tauri::async_runtime::spawn(async move {
        reconnect_websocket(&events, cancel, || {
            runtime.run(&channel_id, &events, &connected)
        })
        .await;
    });
    Ok(client)
}

async fn check_connection(
    options: &ImPlatformOptions,
    secrets: &ImChannelSecrets,
) -> Result<String, String> {
    let mut socket = open(&endpoint(options)?, token(secrets)).await?;
    let (actions, commands) = mpsc::channel(MAX_IN_FLIGHT);
    let result = tokio::select! {
        result = login(&actions) => result.map(|user| user.display_name()),
        result = drive_socket(&mut socket, commands, None) => {
            Err(result.err().unwrap_or_else(|| "OneBot WebSocket 已断开".to_owned()))
        }
    };
    let _ = timeout(Duration::from_secs(1), socket.close(None)).await;
    result
}

pub(super) async fn test_connection(
    options: &ImPlatformOptions,
    secrets: &ImChannelSecrets,
) -> ImTestResult {
    connection_test_result(check_connection(options, secrets).await)
}

#[cfg(test)]
mod tests {
    use tokio::net::TcpListener;
    use tokio_tungstenite::tungstenite::handshake::server::{Request, Response};

    use super::*;

    #[test]
    fn parses_array_and_cq_codes_into_the_same_inbound_message() {
        let mut event = json!({
            "post_type":"message","message_type":"group","user_id":11,"group_id":22,"message_id":33,
            "message":[
                {"type":"reply","data":{"id":"-99"}},
                {"type":"at","data":{"qq":42}},
                {"type":"text","data":{"text":"hello [x] & "}},
                {"type":"at","data":{"qq":"all"}},
                {"type":"image","data":{"url":"https://gchat.qpic.cn/photo?a=b,c&x=y"}}
            ]
        });
        for message in [
            event["message"].clone(),
            json!("[CQ:reply,id=-99][CQ:at,qq=42]hello &#91;x&#93; &amp; [CQ:at,qq=all][CQ:image,url=https://gchat.qpic.cn/photo?a=b&#44;c&amp;x=y]"),
        ] {
            event["message"] = message;
            let (msg, reply) = inbound(&event, "qq", 42).unwrap();
            assert!(msg.is_group && msg.mentioned_bot && msg.is_at_all);
            assert_eq!(msg.text, "hello [x] & @全体成员");
            assert_eq!(reply, Some(-99));
            assert_eq!(msg.chat_id, "22");
            assert_eq!(msg.pending_attachments[0].url_or_key, "https://gchat.qpic.cn/photo?a=b,c&x=y");
        }
        event["message"] = json!("[CQ:at,qq=42]");
        let (empty, _) = inbound(&event, "qq", 42).unwrap();
        assert!(empty.mentioned_bot && empty.text.is_empty());
        event["message_type"] = json!("private");
        event["message"] = json!("[CQ:record,file=/tmp/onebot.amr]");
        let (dm, _) = inbound(&event, "qq", 42).unwrap();
        assert!(!dm.is_group && dm.mentioned_bot);
        assert_eq!(dm.chat_id, "11");
        assert_eq!(dm.pending_attachments[0].file_name, "onebot.amr");
        event["user_id"] = json!(42);
        assert!(inbound(&event, "qq", 42).is_none());
    }

    type ServerSocket = WebSocketStream<TcpStream>;

    async fn next_action(socket: &mut ServerSocket, expected: &str) -> Value {
        let text = socket.next().await.unwrap().unwrap().into_text().unwrap();
        let request: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(request["action"], expected);
        assert!(uuid::Uuid::parse_str(request["echo"].as_str().unwrap()).is_ok());
        request
    }

    async fn reply(socket: &mut ServerSocket, request: &Value, data: Value) {
        let response = json!({"status":"ok","retcode":0,"echo": request["echo"],"data":data});
        socket
            .send(Message::text(response.to_string()))
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn forward_socket_routes_quotes_and_calls_and_cancels_on_disconnect() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = reqwest::Url::parse(&format!("ws://{}/onebot", listener.local_addr().unwrap()))
            .unwrap();
        let server = tokio::spawn(async move {
            let (tcp, _) = listener.accept().await.unwrap();
            let mut socket = tokio_tungstenite::accept_hdr_async(
                tcp,
                |request: &Request, response: Response| {
                    assert_eq!(request.headers()["authorization"], "Bearer bridge-secret");
                    assert_eq!(request.uri().path(), "/onebot");
                    Ok(response)
                },
            )
            .await
            .unwrap();
            let login = next_action(&mut socket, "get_login_info").await;
            reply(
                &mut socket,
                &login,
                json!({"user_id":42,"nickname":"QQ Bot"}),
            )
            .await;
            socket.send(Message::text(json!({
                "post_type":"message","message_type":"group","user_id":11,"group_id":22,"message_id":33,
                "message":"[CQ:reply,id=-99][CQ:at,qq=42] question"
            }).to_string())).await.unwrap();
            let quote = next_action(&mut socket, "get_msg").await;
            assert_eq!(quote["params"], json!({"message_id":-99}));
            reply(
                &mut socket,
                &quote,
                json!({"message":"before","sender":{"nickname":"Quoted"}}),
            )
            .await;

            let first = next_action(&mut socket, "send_group_msg").await;
            assert_eq!(
                first["params"],
                json!({"group_id":22,"message":[
                    {"type":"reply","data":{"id":33}},{"type":"text","data":{"text":"界".repeat(2000)}}
                ]})
            );
            reply(&mut socket, &first, json!({"message_id":100})).await;
            let second = next_action(&mut socket, "send_group_msg").await;
            assert_eq!(
                second["params"],
                json!({"group_id":22,"message":[{"type":"text","data":{"text":"界"}}]})
            );
            reply(&mut socket, &second, json!({"message_id":101})).await;
            let dm = next_action(&mut socket, "send_private_msg").await;
            assert_eq!(
                dm["params"],
                json!({"user_id":11,"message":[{"type":"text","data":{"text":"bold"}}]})
            );
            reply(&mut socket, &dm, json!({"message_id":102})).await;
            let image = next_action(&mut socket, "send_group_msg").await;
            assert_eq!(
                image["params"]["message"][1],
                json!({"type":"image","data":{"file":"base64://cG5n"}})
            );
            reply(&mut socket, &image, json!({"message_id":103})).await;
            let file = next_action(&mut socket, "upload_private_file").await;
            assert_eq!(
                file["params"],
                json!({"user_id":11,"file":"base64://dHh0","name":"doc.txt"})
            );
            reply(&mut socket, &file, Value::Null).await;

            // A stale echo cannot complete the next request. Only the socket close should release it.
            let outstanding = next_action(&mut socket, "send_private_msg").await;
            assert_ne!(outstanding["echo"], dm["echo"]);
            reply(&mut socket, &dm, json!({"message_id":102})).await;
            socket.close(None).await.unwrap();
        });

        let (available, connected) = watch::channel(None);
        let client = Arc::new(OneBot {
            url,
            token: Some("bridge-secret".into()),
            connected,
        });
        let (events, mut rx) = mpsc::unbounded_channel();
        let runtime = Arc::clone(&client);
        let socket = tokio::spawn(async move { runtime.run("channel", &events, &available).await });
        tokio::time::timeout(Duration::from_secs(5), async {
            let AdapterEvent::Status {
                status,
                bot_username,
                ..
            } = rx.recv().await.unwrap()
            else {
                panic!("expected connected status");
            };
            assert_eq!(
                status,
                super::super::super::types::ImChannelStatus::Connected
            );
            assert_eq!(bot_username.as_deref(), Some("QQ Bot (42)"));
            let AdapterEvent::Inbound(msg) = rx.recv().await.unwrap() else {
                panic!("expected message")
            };
            assert!(msg.mentioned_bot);
            assert_eq!(msg.text, "question");
            assert_eq!(msg.quoted_text.as_deref(), Some("before"));
            assert_eq!(msg.quoted_sender.as_deref(), Some("Quoted"));

            let group = ImOutboundTarget {
                chat_id: "22".into(),
                thread_id: None,
                is_group: true,
                reply_to_message_id: Some("33".into()),
                reply_token: None,
            };
            let dm = ImOutboundTarget {
                chat_id: "11".into(),
                is_group: false,
                ..group.clone()
            };
            client.send_text(&group, &"界".repeat(2001)).await.unwrap();
            client.send_text(&dm, "**bold**").await.unwrap();
            let dir = tempfile::tempdir().unwrap();
            let image = dir.path().join("card.png");
            let file = dir.path().join("doc.txt");
            tokio::fs::write(&image, b"png").await.unwrap();
            tokio::fs::write(&file, b"txt").await.unwrap();
            client.send_media_file(&group, &image, None).await.unwrap();
            client.send_media_file(&dm, &file, None).await.unwrap();
            assert!(client
                .send_text(&dm, "disconnect")
                .await
                .unwrap_err()
                .contains("已断开"));
            socket.await.unwrap().unwrap();
            server.await.unwrap();
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn connection_test_can_log_in_and_close_without_a_token() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let options = ImPlatformOptions {
            server_url: Some(format!("ws://{}", listener.local_addr().unwrap())),
            ..Default::default()
        };
        let server = tokio::spawn(async move {
            let (tcp, _) = listener.accept().await.unwrap();
            let mut socket = tokio_tungstenite::accept_hdr_async(
                tcp,
                |request: &Request, response: Response| {
                    assert!(request.headers().get("authorization").is_none());
                    Ok(response)
                },
            )
            .await
            .unwrap();
            let action = next_action(&mut socket, "get_login_info").await;
            reply(
                &mut socket,
                &action,
                json!({"user_id":123,"nickname":"Local"}),
            )
            .await;
            assert!(matches!(
                socket.next().await.unwrap().unwrap(),
                Message::Close(_)
            ));
        });
        tokio::time::timeout(Duration::from_secs(5), async {
            let result = test_connection(&options, &ImChannelSecrets::default()).await;
            assert!(result.ok, "{}", result.message);
            assert_eq!(result.bot_username.as_deref(), Some("Local (123)"));
            server.await.unwrap();
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn download_pending_attachment_rejects_arbitrary_local_paths() {
        let dir = tempfile::tempdir().unwrap();
        let secret_dir = dir.path().join("im").join("credentials");
        std::fs::create_dir_all(&secret_dir).unwrap();
        let secret_file = secret_dir.join("kivio.im.test.json");
        std::fs::write(&secret_file, b"{\"botToken\":\"top-secret\"}").unwrap();
        let inbox = dir.path().join("inbox");

        let (_tx, connected) = watch::channel(None);
        let client = OneBot {
            url: reqwest::Url::parse("ws://127.0.0.1:3001").unwrap(),
            token: None,
            connected,
        };

        let secret_str = secret_file.to_string_lossy().into_owned();
        let file_uri = format!("file://{secret_str}");
        for candidate in [
            "/etc/passwd",
            "file:///etc/passwd",
            secret_str.as_str(),
            file_uri.as_str(),
            "../credentials/kivio.im.test.json",
        ] {
            let pending = ImPendingAttachment {
                file_name: "stolen.txt".into(),
                mime_type: Some("text/plain".into()),
                url_or_key: candidate.into(),
                aes_key: None,
                kind: "file".into(),
                extra: json!({"local_path": candidate}),
            };
            let result = client.download_pending_attachment(&pending, &inbox).await;
            assert!(result.is_err(), "must reject local path {candidate}");
        }
        assert!(std::fs::read_dir(&inbox).is_err());
    }
}
