//! Discord Gateway v10 inbound transport and Bot REST API delivery.

use std::{path::Path, sync::Arc, time::Duration};

use futures::{SinkExt, StreamExt};
use reqwest::{multipart, Client, RequestBuilder, Url};
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::mpsc;
use tokio::time::{self, Instant, MissedTickBehavior};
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

const API_BASE: &str = "https://discord.com/api/v10";
const GATEWAY_URL: &str = "wss://gateway.discord.gg";
const INTENTS: u32 = 37377; // GUILDS | GUILD_MESSAGES | DIRECT_MESSAGES | MESSAGE_CONTENT
const HTTP_TIMEOUT: Duration = Duration::from_secs(20);
const MAX_UPLOAD_BYTES: usize = 10 * 1024 * 1024;

struct DiscordOutbound {
    http: Client,
    api_base: Url,
    token: String,
}

impl DiscordOutbound {
    fn new(http: Client, secrets: &ImChannelSecrets) -> Self {
        Self {
            http,
            api_base: Url::parse(API_BASE).expect("valid Discord API base URL"),
            token: secrets
                .bot_token
                .as_deref()
                .unwrap_or_default()
                .trim()
                .to_owned(),
        }
    }

    fn request(&self, method: reqwest::Method, segments: &[&str]) -> RequestBuilder {
        let mut url = self.api_base.clone();
        url.path_segments_mut()
            .expect("HTTP URL has a path")
            .extend(segments.iter().copied());
        self.http
            .request(method, url)
            .header("Authorization", format!("Bot {}", self.token))
            .header(
                "User-Agent",
                "DiscordBot (https://github.com/kivio-app/kivio, 1.0)",
            )
            .timeout(HTTP_TIMEOUT)
    }

    async fn identity(&self) -> Result<DiscordUser, String> {
        discord_response(self.request(reqwest::Method::GET, &["users", "@me"]))
            .await?
            .json()
            .await
            .map_err(|err| format!("Discord 用户响应无效: {}", err.without_url()))
    }

    async fn test_connection(&self) -> ImTestResult {
        match self.identity().await {
            Ok(user) => ImTestResult {
                ok: true,
                message: "Discord Bot 鉴权成功".into(),
                bot_username: Some(user.name.username),
            },
            Err(message) => ImTestResult {
                ok: false,
                message,
                bot_username: None,
            },
        }
    }

    async fn gateway_url(&self) -> Result<Url, String> {
        let response: GatewayDiscovery =
            discord_response(self.request(reqwest::Method::GET, &["gateway", "bot"]))
                .await?
                .json()
                .await
                .map_err(|err| format!("Discord Gateway 响应无效: {}", err.without_url()))?;
        if response
            .session_start_limit
            .is_some_and(|limit| limit.remaining == 0)
        {
            return Err("Discord Gateway 会话启动额度已用尽，等待恢复".into());
        }
        let mut url = Url::parse(response.url.as_deref().unwrap_or(GATEWAY_URL))
            .map_err(|_| "Discord Gateway 地址无效")?;
        if url.scheme() != "wss"
            || url.port().is_some()
            || !url.username().is_empty()
            || url.password().is_some()
            || !url
                .host_str()
                .is_some_and(|host| host.ends_with(".discord.gg"))
        {
            return Err("Discord Gateway 地址无效".into());
        }
        url.set_path("/");
        url.set_query(Some("v=10&encoding=json"));
        url.set_fragment(None);
        Ok(url)
    }

    async fn connect(
        &self,
        channel_id: &str,
        events: &mpsc::UnboundedSender<AdapterEvent>,
    ) -> Result<(), String> {
        let bot = self.identity().await?;
        let url = self.gateway_url().await?;
        let mut socket = ws::connect_wss(url.as_str()).await?;
        self.run_gateway(&mut socket, channel_id, &bot, events)
            .await
    }

    async fn run_gateway<S: AsyncRead + AsyncWrite + Unpin>(
        &self,
        socket: &mut WebSocketStream<S>,
        channel_id: &str,
        bot: &DiscordUser,
        events: &mpsc::UnboundedSender<AdapterEvent>,
    ) -> Result<(), String> {
        let hello = time::timeout(HTTP_TIMEOUT, read_gateway_frame(socket))
            .await
            .map_err(|_| "Discord Gateway 等待 Hello 超时")??;
        let heartbeat_ms = hello.data["heartbeat_interval"]
            .as_u64()
            .filter(|ms| *ms > 0 && *ms <= 300_000)
            .filter(|_| hello.op == 10)
            .ok_or("Discord Gateway Hello 无效")?;
        send_gateway_frame(
            socket,
            json!({
                "op": 2,
                "d": {
                    "token": self.token, "intents": INTENTS,
                    "properties": {"os": "macos", "browser": "kivio", "device": "kivio"}
                }
            }),
        )
        .await?;

        // The read loop owns heartbeats so the sequence and ACK state follow this socket.
        let jitter_ms = rand::random::<u64>() % heartbeat_ms;
        let mut heartbeat = time::interval_at(
            Instant::now() + Duration::from_millis(jitter_ms),
            Duration::from_millis(heartbeat_ms),
        );
        heartbeat.set_missed_tick_behavior(MissedTickBehavior::Delay);
        let ready_timeout = time::sleep(Duration::from_secs(30));
        tokio::pin!(ready_timeout);
        let (mut sequence, mut awaiting_ack, mut ready) = (None, false, false);
        loop {
            tokio::select! {
                _ = &mut ready_timeout, if !ready => return Err("Discord Gateway 等待 READY 超时".into()),
                _ = heartbeat.tick() => {
                    if awaiting_ack {
                        return Err("Discord Gateway 心跳未确认".into());
                    }
                    send_gateway_frame(socket, json!({"op": 1, "d": sequence})).await?;
                    awaiting_ack = true;
                }
                frame = read_gateway_frame(socket) => {
                    let frame = frame?;
                    match (frame.op, frame.event.as_deref()) {
                        (0, event) => {
                            sequence = frame.sequence.or(sequence);
                            match event {
                                Some("READY") => {
                                    ready = true;
                                    let _ = events.send(AdapterEvent::Status {
                                        status: ImChannelStatus::Connected, error: None,
                                        bot_username: Some(bot.name.username.clone()), reconnect_attempt: 0,
                                    });
                                }
                                Some("MESSAGE_CREATE") if ready => {
                                    if let Some(message) = parse_message(frame.data, channel_id, &bot.id) {
                                        let _ = events.send(AdapterEvent::Inbound(message));
                                    }
                                }
                                _ => {}
                            }
                        }
                        (1, _) => {
                            send_gateway_frame(socket, json!({"op": 1, "d": sequence})).await?;
                            awaiting_ack = true;
                        }
                        (11, _) => awaiting_ack = false,
                        (7 | 9, _) => {
                            let _ = time::timeout(Duration::from_secs(2), socket.close(None)).await;
                            return Ok(());
                        }
                        _ => {}
                    }
                }
            }
        }
    }

    async fn post_message(&self, chat_id: &str, payload: Value) -> Result<(), String> {
        discord_response(
            self.request(reqwest::Method::POST, &["channels", chat_id, "messages"])
                .json(&payload),
        )
        .await?;
        Ok(())
    }
}

async fn discord_response(request: RequestBuilder) -> Result<reqwest::Response, String> {
    let response = request
        .send()
        .await
        .map_err(|err| format!("Discord 请求失败: {}", err.without_url()))?;
    if !response.status().is_success() {
        return Err(format!("Discord 请求失败 (HTTP {})", response.status()));
    }
    Ok(response)
}

fn message_payload(content: Option<&str>, reply_id: Option<&str>) -> Value {
    let mut payload = json!({"allowed_mentions": {"parse": [], "replied_user": false}});
    if let Some(content) = content {
        payload["content"] = json!(content);
    }
    if let Some(id) = reply_id {
        payload["message_reference"] = json!({"message_id": id, "fail_if_not_exists": false});
    }
    payload
}

impl ImOutboundClient for DiscordOutbound {
    fn platform(&self) -> ImPlatform {
        ImPlatform::Discord
    }

    fn send_text<'a>(
        &'a self,
        target: &'a ImOutboundTarget,
        text: &'a str,
    ) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            let mut reply = target.reply_to_message_id.as_deref();
            for chunk in outbound_markdown_chunks(self.platform(), text) {
                self.post_message(&target.chat_id, message_payload(Some(&chunk), reply.take()))
                    .await?;
            }
            Ok(())
        })
    }

    fn send_typing<'a>(&'a self, target: &'a ImOutboundTarget) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            let _ = self
                .request(
                    reqwest::Method::POST,
                    &["channels", &target.chat_id, "typing"],
                )
                .send()
                .await;
        })
    }

    fn send_reaction<'a>(
        &'a self,
        target: &'a ImOutboundTarget,
        emoji: &'a str,
    ) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            if let Some(id) = target.reply_to_message_id.as_deref() {
                let _ = self
                    .request(
                        reqwest::Method::PUT,
                        &[
                            "channels",
                            &target.chat_id,
                            "messages",
                            id,
                            "reactions",
                            emoji,
                            "@me",
                        ],
                    )
                    .send()
                    .await;
            }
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
            let name = file_path.file_name().ok_or("Discord 附件缺少文件名")?;
            let file = multipart::Part::bytes(bytes).file_name(name.to_string_lossy().into_owned());
            let chunks = outbound_markdown_chunks(self.platform(), caption.unwrap_or_default());
            let mut chunks = chunks.iter();
            let payload = message_payload(
                chunks.next().map(String::as_str),
                target.reply_to_message_id.as_deref(),
            );
            let form = multipart::Form::new()
                .part("files[0]", file)
                .text("payload_json", payload.to_string());
            discord_response(
                self.request(
                    reqwest::Method::POST,
                    &["channels", &target.chat_id, "messages"],
                )
                .multipart(form),
            )
            .await?;
            for chunk in chunks {
                self.post_message(&target.chat_id, message_payload(Some(chunk), None))
                    .await?;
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
            let url = attachment_url(&pending.url_or_key).ok_or("Discord 附件地址无效")?;
            let response =
                discord_response(UNREDIRECTED_HTTP.get().get(url).timeout(HTTP_TIMEOUT)).await?;
            let bytes = read_response_bytes_limited(response, IM_MAX_ATTACHMENT_BYTES).await?;
            let unique_name = format!("{}_{}", uuid::Uuid::new_v4().simple(), pending.file_name);
            let path = save_inbox_media(inbox_dir, &unique_name, &bytes)?;
            Ok(Some(ImInboundAttachment {
                file_name: pending.file_name.clone(),
                local_path: path.to_string_lossy().into_owned(),
                mime_type: pending.mime_type.clone(),
            }))
        })
    }
}

fn attachment_url(raw: &str) -> Option<Url> {
    let url = platform_https_url(raw)?;
    matches!(
        url.host_str(),
        Some("cdn.discordapp.com" | "media.discordapp.net")
    )
    .then_some(url)
}

#[derive(Deserialize)]
struct GatewayDiscovery {
    url: Option<String>,
    session_start_limit: Option<SessionStartLimit>,
}

#[derive(Deserialize)]
struct SessionStartLimit {
    remaining: u64,
}

#[derive(Deserialize)]
struct GatewayFrame {
    op: u8,
    #[serde(default, rename = "d")]
    data: Value,
    #[serde(rename = "s")]
    sequence: Option<u64>,
    #[serde(rename = "t")]
    event: Option<String>,
}

async fn read_gateway_frame<S: AsyncRead + AsyncWrite + Unpin>(
    socket: &mut WebSocketStream<S>,
) -> Result<GatewayFrame, String> {
    while let Some(message) = socket.next().await {
        match message.map_err(|_| "Discord Gateway 收包失败")? {
            Message::Text(text) => {
                if let Ok(frame) = serde_json::from_str(&text) {
                    return Ok(frame);
                }
            }
            Message::Ping(_) => socket
                .flush()
                .await
                .map_err(|_| "Discord Gateway Pong 失败")?,
            Message::Close(frame) => {
                return Err(match frame.map(|frame| u16::from(frame.code)) {
                    Some(4014) => {
                        "Discord Gateway 拒绝特权权限，请启用 Message Content Intent".into()
                    }
                    Some(code) => format!("Discord Gateway 已关闭 ({code})"),
                    None => "Discord Gateway 已关闭".into(),
                });
            }
            _ => {}
        }
    }
    Err("Discord Gateway 已断开".into())
}

async fn send_gateway_frame<S: AsyncRead + AsyncWrite + Unpin>(
    socket: &mut WebSocketStream<S>,
    frame: Value,
) -> Result<(), String> {
    time::timeout(HTTP_TIMEOUT, socket.send(Message::text(frame.to_string())))
        .await
        .map_err(|_| "Discord Gateway 发包超时")?
        .map_err(|_| "Discord Gateway 发包失败".into())
}

#[derive(Deserialize)]
struct DiscordUser {
    id: String,
    #[serde(flatten)]
    name: DiscordName,
    #[serde(default)]
    bot: bool,
}

#[derive(Deserialize)]
struct DiscordName {
    username: String,
    global_name: Option<String>,
}

impl DiscordName {
    fn display_name(self) -> String {
        self.global_name.unwrap_or(self.username)
    }
}

#[derive(Deserialize)]
struct DiscordMention {
    id: String,
}

#[derive(Deserialize)]
struct DiscordMessage {
    id: String,
    channel_id: String,
    guild_id: Option<String>,
    author: DiscordUser,
    #[serde(default)]
    content: String,
    #[serde(default)]
    mentions: Vec<DiscordMention>,
    mention_everyone: Option<bool>,
    #[serde(default)]
    attachments: Vec<DiscordAttachment>,
    referenced_message: Option<DiscordReference>,
}

#[derive(Deserialize)]
struct DiscordAttachment {
    url: String,
    filename: String,
    content_type: Option<String>,
    size: Option<usize>,
}

#[derive(Deserialize)]
struct DiscordReference {
    content: Option<String>,
    author: Option<DiscordName>,
}

fn parse_message(data: Value, channel_id: &str, bot_id: &str) -> Option<ImInboundMessage> {
    let message: DiscordMessage = serde_json::from_value(data).ok()?;
    if message.author.bot || message.author.id == bot_id {
        return None;
    }
    let is_group = message.guild_id.is_some();
    let mentioned_bot = !is_group || message.mentions.iter().any(|user| user.id == bot_id);
    let text = message
        .content
        .replace(&format!("<@{bot_id}>"), "")
        .replace(&format!("<@!{bot_id}>"), "");
    let pending_attachments = message
        .attachments
        .into_iter()
        .filter_map(|file| {
            attachment_url(&file.url)?;
            if file.size.is_some_and(|size| size > IM_MAX_ATTACHMENT_BYTES) {
                return None;
            }
            Some(ImPendingAttachment {
                file_name: file.filename,
                mime_type: file.content_type,
                url_or_key: file.url,
                aes_key: None,
                kind: "file".into(),
                extra: Value::Null,
            })
        })
        .collect();
    let (quoted_text, quoted_sender) =
        message
            .referenced_message
            .map_or((None, None), |reference| {
                (
                    reference.content,
                    reference.author.map(|user| user.display_name()),
                )
            });
    Some(ImInboundMessage {
        channel_id: channel_id.to_owned(),
        platform: ImPlatform::Discord,
        platform_message_id: message.id,
        chat_id: message.channel_id.clone(),
        thread_key: message.channel_id,
        thread_id: None,
        is_group,
        mentioned_bot,
        is_at_all: message.mention_everyone == Some(true),
        quoted_text,
        quoted_sender,
        sender_name: Some(message.author.name.display_name()),
        sender_id: message.author.id,
        text: text.trim().to_owned(),
        attachments: Vec::new(),
        pending_attachments,
        reply_token: None,
        action_payload: None,
    })
}

pub(super) fn spawn(
    ctx: ChannelRuntimeContext,
    events: mpsc::UnboundedSender<AdapterEvent>,
    cancel: CancellationToken,
) -> Arc<dyn ImOutboundClient> {
    let outbound = Arc::new(DiscordOutbound::new(ctx.http, &ctx.secrets));
    let runtime = Arc::clone(&outbound);
    let channel_id = ctx.config.id;
    tauri::async_runtime::spawn(async move {
        reconnect_websocket(&events, cancel, || runtime.connect(&channel_id, &events)).await;
    });
    outbound
}

pub(super) async fn test_connection(http: &Client, secrets: &ImChannelSecrets) -> ImTestResult {
    DiscordOutbound::new(http.clone(), secrets)
        .test_connection()
        .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        body::Bytes,
        extract::OriginalUri,
        http::{HeaderMap, StatusCode},
        routing::{get, post, put},
        Json, Router,
    };
    use tokio_tungstenite::tungstenite::protocol::Role;

    fn mock_client() -> DiscordOutbound {
        DiscordOutbound::new(
            Client::builder().no_proxy().build().unwrap(),
            &ImChannelSecrets {
                bot_token: Some("test-token".into()),
                ..Default::default()
            },
        )
    }

    fn inbound() -> Value {
        json!({
            "id": "100", "channel_id": "200",
            "author": {"id": "7", "username": "ada", "global_name": "Ada"},
            "content": "hello"
        })
    }

    #[test]
    fn parses_dm_guild_mentions_quotes_and_filters_discord_bots() {
        let message = parse_message(inbound(), "configured", "42").unwrap();
        assert_eq!(message.channel_id, "configured");
        assert_eq!(message.chat_id, "200");
        assert_eq!(message.thread_key, "200");
        assert_eq!(message.platform_message_id, "100");
        assert_eq!(message.sender_id, "7");
        assert_eq!(message.sender_name.as_deref(), Some("Ada"));
        assert_eq!(message.text, "hello");
        assert!(!message.is_group);
        assert!(message.mentioned_bot);
        assert!(!message.is_at_all);

        let mut guild = inbound();
        guild["guild_id"] = json!("300");
        assert!(
            !parse_message(guild.clone(), "configured", "42")
                .unwrap()
                .mentioned_bot
        );

        guild["mentions"] = json!([{"id":"42"},{"id":"8"}]);
        guild["mention_everyone"] = json!(true);
        guild["content"] = json!("<@42> Hi <@8>, <@!42> @everyone");
        guild["referenced_message"] = json!({
            "content": "original message",
            "author": {"username": "grace", "global_name": "Grace"}
        });
        let message = parse_message(guild.clone(), "configured", "42").unwrap();
        assert!(message.is_group && message.is_at_all && message.mentioned_bot);
        assert_eq!(message.text, "Hi <@8>,  @everyone");
        assert_eq!(message.quoted_text.as_deref(), Some("original message"));
        assert_eq!(message.quoted_sender.as_deref(), Some("Grace"));

        guild["content"] = json!(" <@!42> ");
        guild["mention_everyone"] = json!(false);
        guild["referenced_message"]["author"]["global_name"] = Value::Null;
        let empty = parse_message(guild.clone(), "configured", "42").unwrap();
        assert!(empty.mentioned_bot && empty.text.is_empty());
        assert_eq!(empty.quoted_sender.as_deref(), Some("grace"));

        guild["author"]["bot"] = json!(true);
        assert!(parse_message(guild.clone(), "configured", "42").is_none());
        guild["author"]["bot"] = json!(false);
        guild["author"]["id"] = json!("42");
        assert!(parse_message(guild, "configured", "42").is_none());
    }

    #[test]
    fn admits_attachments_only_from_discord_cdn_within_the_size_cap() {
        let mut message = inbound();
        message["content"] = json!("");
        message["attachments"] = json!([
            {"url":"https://cdn.discordapp.com/attachments/voice.ogg?ex=123", "filename":"voice.ogg", "content_type":"audio/ogg", "size":123},
            {"url":"https://media.discordapp.net/attachments/image.png", "filename":"image.png"},
            {"url":"https://cdn.discordapp.com.evil.test/file", "filename":"spoof"},
            {"url":"http://cdn.discordapp.com/file", "filename":"plain-http"},
            {"url":"https://cdn.discordapp.com/file", "filename":"oversize", "size":IM_MAX_ATTACHMENT_BYTES+1}
        ]);
        let message = parse_message(message, "configured", "42").unwrap();
        assert_eq!(message.pending_attachments.len(), 2);
        let voice = &message.pending_attachments[0];
        assert_eq!(voice.file_name, "voice.ogg");
        assert_eq!(voice.mime_type.as_deref(), Some("audio/ogg"));
        assert!(voice.url_or_key.ends_with("?ex=123"));
        assert_eq!(message.pending_attachments[1].file_name, "image.png");
    }

    async fn send_frame<S: AsyncRead + AsyncWrite + Unpin>(
        socket: &mut WebSocketStream<S>,
        frame: Value,
    ) {
        socket.send(Message::text(frame.to_string())).await.unwrap();
    }

    async fn next_frame<S: AsyncRead + AsyncWrite + Unpin>(
        socket: &mut WebSocketStream<S>,
    ) -> Value {
        let text = socket.next().await.unwrap().unwrap().into_text().unwrap();
        serde_json::from_str(&text).unwrap()
    }

    #[tokio::test(start_paused = true)]
    async fn gateway_identifies_publishes_ready_replies_to_heartbeats_and_reconnects() {
        let (client, server) = tokio::io::duplex(8192);
        let mut server = WebSocketStream::from_raw_socket(server, Role::Server, None).await;
        let (tx, mut rx) = mpsc::unbounded_channel();
        let task = tokio::spawn(async move {
            let mut client = WebSocketStream::from_raw_socket(client, Role::Client, None).await;
            let bot = serde_json::from_value(json!({"id":"42", "username":"kivio"})).unwrap();
            mock_client()
                .run_gateway(&mut client, "channel", &bot, &tx)
                .await
        });
        time::timeout(Duration::from_secs(3), async {
            send_frame(&mut server, json!({"op":10, "d":{"heartbeat_interval":45_000}})).await;
            assert_eq!(next_frame(&mut server).await, json!({
                "op": 2,
                "d": {
                    "token":"test-token",
                    "intents":37377,
                    "properties":{"os":"macos","browser":"kivio","device":"kivio"}
                }
            }));
            send_frame(&mut server, json!({"op":0,"s":1,"t":"READY","d":{}})).await;
            assert!(matches!(
                rx.recv().await,
                Some(AdapterEvent::Status {status: ImChannelStatus::Connected, bot_username: Some(name), ..}) if name == "kivio"
            ));
            send_frame(&mut server, json!({"op":0,"s":9,"t":"MESSAGE_CREATE","d":inbound()})).await;
            assert!(matches!(
                rx.recv().await,
                Some(AdapterEvent::Inbound(message)) if message.channel_id == "channel" && message.text == "hello"
            ));
            send_frame(&mut server, json!({"op":1})).await;
            loop {
                let reply = next_frame(&mut server).await;
                assert_eq!(reply["op"], 1);
                send_frame(&mut server, json!({"op":11})).await;
                if reply["d"] == 9 {
                    break;
                }
            }
            send_frame(&mut server, json!({"op":7})).await;
            assert!(matches!(server.next().await, Some(Ok(Message::Close(_)))));
            task.await.unwrap().unwrap();
        }).await.unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn gateway_reconnects_when_the_heartbeat_is_not_acknowledged() {
        let (client, server) = tokio::io::duplex(8192);
        let mut server = WebSocketStream::from_raw_socket(server, Role::Server, None).await;
        let (tx, _rx) = mpsc::unbounded_channel();
        let task = tokio::spawn(async move {
            let mut client = WebSocketStream::from_raw_socket(client, Role::Client, None).await;
            let bot = serde_json::from_value(json!({"id":"42", "username":"kivio"})).unwrap();
            mock_client()
                .run_gateway(&mut client, "channel", &bot, &tx)
                .await
        });
        time::timeout(Duration::from_secs(5), async {
            send_frame(
                &mut server,
                json!({"op":10, "d":{"heartbeat_interval":1000}}),
            )
            .await;
            assert_eq!(next_frame(&mut server).await["op"], 2);
            assert_eq!(next_frame(&mut server).await, json!({"op":1,"d":null}));
            assert_eq!(
                task.await.unwrap().unwrap_err(),
                "Discord Gateway 心跳未确认"
            );
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn rest_authenticates_sends_chunked_replies_and_encodes_reactions() {
        let (tx, mut calls) = mpsc::unbounded_channel();
        let (effects_tx, mut effects) = mpsc::unbounded_channel();
        let typing_tx = effects_tx.clone();
        let server = Router::new()
            .route(
                "/api/v10/users/@me",
                get(|headers: HeaderMap| async move {
                    assert_eq!(headers["authorization"], "Bot test-token");
                    Json(json!({"id":"42","username":"kivio"}))
                }),
            )
            .route(
                "/api/v10/gateway/bot",
                get(|headers: HeaderMap| async move {
                    assert_eq!(headers["authorization"], "Bot test-token");
                    Json(json!({"session_start_limit": {"remaining": 100}}))
                }),
            )
            .route(
                "/api/v10/channels/200/messages",
                post(move |headers: HeaderMap, Json(body): Json<Value>| {
                    let tx = tx.clone();
                    async move {
                        assert_eq!(headers["authorization"], "Bot test-token");
                        tx.send(body).unwrap();
                        StatusCode::CREATED
                    }
                }),
            )
            .route(
                "/api/v10/channels/200/messages/100/reactions/{emoji}/@me",
                put(move |headers: HeaderMap, OriginalUri(uri): OriginalUri| {
                    let effects_tx = effects_tx.clone();
                    async move {
                        assert_eq!(headers["authorization"], "Bot test-token");
                        effects_tx.send(uri.path().to_owned()).unwrap();
                        StatusCode::NO_CONTENT
                    }
                }),
            )
            .route(
                "/api/v10/channels/200/typing",
                post(move |headers: HeaderMap| {
                    let typing_tx = typing_tx.clone();
                    async move {
                        assert_eq!(headers["authorization"], "Bot test-token");
                        typing_tx.send("typing".to_owned()).unwrap();
                        StatusCode::NO_CONTENT
                    }
                }),
            );
        let mut client = mock_client();
        client.api_base = super::super::mock_http(server)
            .await
            .join("api/v10")
            .unwrap();
        let target = ImOutboundTarget {
            chat_id: "200".into(),
            thread_id: None,
            is_group: true,
            reply_to_message_id: Some("100".into()),
            reply_token: None,
        };

        let identity = client.test_connection().await;
        assert!(identity.ok, "{}", identity.message);
        assert_eq!(identity.bot_username.as_deref(), Some("kivio"));
        assert_eq!(
            client.gateway_url().await.unwrap().as_str(),
            "wss://gateway.discord.gg/?v=10&encoding=json"
        );
        let content = format!("```rs\n{}\n```", "x".repeat(2000));
        client.send_text(&target, &content).await.unwrap();
        client.send_reaction(&target, "🤔").await;
        client.send_typing(&target).await;
        assert_eq!(
            effects.try_recv().unwrap(),
            "/api/v10/channels/200/messages/100/reactions/%F0%9F%A4%94/@me"
        );
        assert_eq!(effects.try_recv().unwrap(), "typing");

        let first = calls.try_recv().unwrap();
        let second = calls.try_recv().unwrap();
        assert!(calls.try_recv().is_err());
        assert_eq!(
            first["message_reference"],
            json!({"message_id":"100","fail_if_not_exists":false})
        );
        assert!(second.get("message_reference").is_none());
        for message in [&first, &second] {
            let text = message["content"].as_str().unwrap();
            assert!(text.starts_with("```rs\n") && text.ends_with("\n```"));
            assert!(text.chars().count() <= 1950);
            assert_eq!(message["allowed_mentions"]["parse"], json!([]));
        }
        assert_eq!(
            first["content"].as_str().unwrap().matches('x').count()
                + second["content"].as_str().unwrap().matches('x').count(),
            2000
        );
    }

    #[tokio::test]
    async fn media_upload_carries_caption_and_reply_and_rejects_oversized_files() {
        let (tx, mut uploads) = mpsc::unbounded_channel();
        let server = Router::new().route(
            "/channels/200/messages",
            post(move |headers: HeaderMap, body: Bytes| {
                let tx = tx.clone();
                async move {
                    assert_eq!(headers["authorization"], "Bot test-token");
                    assert!(headers["content-type"]
                        .to_str()
                        .unwrap()
                        .starts_with("multipart/form-data; boundary="));
                    tx.send(body).unwrap();
                    StatusCode::CREATED
                }
            }),
        );
        let mut client = mock_client();
        client.api_base = super::super::mock_http(server).await;
        let target = ImOutboundTarget {
            chat_id: "200".into(),
            thread_id: None,
            is_group: false,
            reply_to_message_id: Some("100".into()),
            reply_token: None,
        };
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("voice.ogg");
        std::fs::write(&file, b"OggS-voice-bytes").unwrap();
        client
            .send_media_file(&target, &file, Some("Voice message"))
            .await
            .unwrap();
        let body = uploads.try_recv().unwrap();
        let body = std::str::from_utf8(&body).unwrap();
        assert!(body.contains("name=\"files[0]\"; filename=\"voice.ogg\""));
        assert!(body.contains("OggS-voice-bytes"));
        assert!(body.contains("name=\"payload_json\""));
        assert!(body.contains("\"content\":\"Voice message\""));
        assert!(body.contains("\"message_id\":\"100\""));

        std::fs::OpenOptions::new()
            .write(true)
            .open(&file)
            .unwrap()
            .set_len(MAX_UPLOAD_BYTES as u64 + 1)
            .unwrap();
        assert!(client
            .send_media_file(&target, &file, None)
            .await
            .unwrap_err()
            .contains("上限"));
        assert!(uploads.try_recv().is_err());
    }
}
