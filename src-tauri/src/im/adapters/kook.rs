use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use futures::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::mpsc;
use tokio::time::{sleep, Instant};
use tokio_tungstenite::{tungstenite::Message, WebSocketStream};
use tokio_util::sync::CancellationToken;

use super::super::{
    format::outbound_markdown_chunks,
    types::{
        ImChannelSecrets, ImInboundAttachment, ImInboundMessage, ImOutboundTarget,
        ImPendingAttachment, ImPlatform, ImTestResult,
    },
};
use super::{
    connection_test_result, emit_connected, platform_https_url, read_local_media,
    read_response_bytes_limited, reconnect_websocket, save_pending_attachment, ws, AdapterEvent,
    BoxFuture, ChannelRuntimeContext, ImOutboundClient, IM_MAX_ATTACHMENT_BYTES, UNREDIRECTED_HTTP,
};

const API: &str = "https://www.kookapp.cn/api/v3";
const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(30);
const HEARTBEAT_TIMEOUT: Duration = Duration::from_secs(6);

struct Kook {
    http: reqwest::Client,
    api: String,
    bot_token: String,
}

struct Identity {
    id: String,
    username: String,
}

impl Kook {
    fn new(http: reqwest::Client, secrets: &ImChannelSecrets) -> Self {
        Self {
            http,
            api: API.into(),
            bot_token: secrets
                .bot_token
                .as_deref()
                .unwrap_or_default()
                .trim()
                .to_owned(),
        }
    }

    fn request(&self, method: reqwest::Method, path: &str) -> reqwest::RequestBuilder {
        self.http
            .request(method, format!("{}/{path}", self.api))
            .header(
                reqwest::header::AUTHORIZATION,
                format!("Bot {}", self.bot_token),
            )
            .timeout(Duration::from_secs(20))
    }

    async fn data(request: reqwest::RequestBuilder) -> Result<Value, String> {
        let response = request
            .send()
            .await
            .and_then(reqwest::Response::error_for_status)
            .map_err(|err| format!("KOOK API: {}", err.without_url()))?;
        let body: Value = response
            .json()
            .await
            .map_err(|err| format!("KOOK API: {}", err.without_url()))?;
        match body["code"].as_i64() {
            Some(0) => Ok(body["data"].clone()),
            Some(code) => Err(format!("KOOK API 错误 ({code})")),
            None => Err("KOOK API 响应无效".into()),
        }
    }

    async fn identity(&self) -> Result<Identity, String> {
        let user = Self::data(self.request(reqwest::Method::GET, "user/me")).await?;
        let id = user["id"]
            .as_str()
            .filter(|id| !id.is_empty())
            .ok_or("KOOK user/me 未返回 Bot ID")?;
        Ok(Identity {
            id: id.into(),
            username: user["username"].as_str().unwrap_or(id).into(),
        })
    }

    async fn connect(
        &self,
        channel_id: &str,
        events: &mpsc::UnboundedSender<AdapterEvent>,
    ) -> Result<(), String> {
        let identity = self.identity().await?;
        let gateway =
            Self::data(self.request(reqwest::Method::GET, "gateway/index?compress=0")).await?;
        let url = gateway["url"].as_str().ok_or("KOOK 未返回 Gateway 地址")?;
        let mut socket = ws::connect_wss(url).await?;
        run_gateway(&mut socket, channel_id, &identity, events).await
    }

    async fn check_connection(&self) -> ImTestResult {
        connection_test_result(self.identity().await.map(|user| user.username))
    }

    async fn send_message(
        &self,
        target: &ImOutboundTarget,
        kind: u64,
        content: &str,
        quote: Option<&str>,
    ) -> Result<(), String> {
        let path = if target.is_group {
            "message/create"
        } else {
            "direct-message/create"
        };
        let mut body = json!({"type": kind, "target_id": target.chat_id, "content": content});
        if let Some(quote) = quote {
            body["quote"] = json!(quote);
        }
        Self::data(self.request(reqwest::Method::POST, path).json(&body)).await?;
        Ok(())
    }
}

async fn run_gateway<S: AsyncRead + AsyncWrite + Unpin>(
    socket: &mut WebSocketStream<S>,
    channel_id: &str,
    identity: &Identity,
    events: &mpsc::UnboundedSender<AdapterEvent>,
) -> Result<(), String> {
    let heartbeat = sleep(HEARTBEAT_TIMEOUT);
    let pong_deadline = sleep(HEARTBEAT_TIMEOUT);
    tokio::pin!(heartbeat, pong_deadline);
    let mut connected = false;
    let mut awaiting_pong = false;
    let mut last_sn = 0;
    loop {
        tokio::select! {
            _ = &mut heartbeat => {
                if !connected {
                    return Err("KOOK Gateway 握手超时".into());
                }
                socket.send(Message::text(json!({"s": 2, "sn": last_sn}).to_string()))
                    .await.map_err(|_| "KOOK Gateway 心跳发送失败")?;
                heartbeat.as_mut().reset(Instant::now() + HEARTBEAT_INTERVAL);
                pong_deadline.as_mut().reset(Instant::now() + HEARTBEAT_TIMEOUT);
                awaiting_pong = true;
            }
            _ = &mut pong_deadline, if awaiting_pong => {
                return Err("KOOK Gateway 心跳超时".into());
            }
            frame = socket.next() => match frame {
                Some(Ok(Message::Text(raw))) => {
                    let Ok(signal) = serde_json::from_str::<Value>(&raw) else { continue };
                    match signal["s"].as_u64() {
                        Some(1 | 6) if !connected => {
                            if let Some(code) = signal["d"]["code"].as_i64().filter(|code| *code != 0) {
                                return Err(format!("KOOK Gateway 握手失败 ({code})"));
                            }
                            connected = true;
                            heartbeat.as_mut().reset(Instant::now() + HEARTBEAT_INTERVAL);
                            emit_connected(events, &identity.username);
                        }
                        Some(0) if connected => {
                            if let Some(sn) = signal["sn"].as_u64() {
                                last_sn = last_sn.max(sn);
                            }
                            if let Some(msg) = inbound(&signal, channel_id, &identity.id) {
                                let _ = events.send(AdapterEvent::Inbound(msg));
                            }
                        }
                        Some(3) => awaiting_pong = false,
                        Some(5) => {
                            let _ = socket.close(None).await;
                            return Ok(());
                        }
                        _ => {}
                    }
                }
                Some(Ok(Message::Ping(_))) => socket.flush().await
                    .map_err(|_| "KOOK Gateway 心跳发送失败")?,
                Some(Ok(Message::Close(_))) | None => return Ok(()),
                Some(Err(_)) => return Err("KOOK Gateway 连接中断".into()),
                _ => {}
            }
        }
    }
}

fn inbound(signal: &Value, channel_id: &str, bot_id: &str) -> Option<ImInboundMessage> {
    if signal["s"].as_u64()? != 0 {
        return None;
    }
    let event = &signal["d"];
    let sender = event["author_id"].as_str()?;
    let extra = &event["extra"];
    let author = &extra["author"];
    if sender == bot_id || author["bot"].as_bool() == Some(true) {
        return None;
    }
    let is_group = match event["channel_type"].as_str()? {
        "GROUP" => true,
        "PERSON" => false,
        _ => return None,
    };
    let chat_id = if is_group {
        event["target_id"].as_str()?
    } else {
        sender
    };
    let mentioned_bot = !is_group
        || extra["mention"]
            .as_array()
            .is_some_and(|ids| ids.iter().any(|id| id.as_str() == Some(bot_id)));
    let is_at_all = extra["mention_all"].as_bool() == Some(true)
        || extra["mention_here"].as_bool() == Some(true);
    let content = event["content"].as_str().unwrap_or_default();
    let kind = event["type"].as_u64()?;
    let attachment = match kind {
        2 => Some(("image", "image/jpeg", "kook-image.jpg")),
        3 => Some(("video", "video/mp4", "kook-video.mp4")),
        4 => Some(("file", "application/octet-stream", "kook-attachment")),
        8 => Some(("audio", "audio/mpeg", "kook-audio.mp3")),
        1 | 9 => None,
        _ => return None,
    };
    let pending_attachments = attachment
        .and_then(|(kind, mime, name)| {
            let file = &extra["attachments"];
            let url = file["url"]
                .as_str()
                .and_then(kook_asset_url)
                .or_else(|| kook_asset_url(content))?;
            Some(ImPendingAttachment {
                file_name: file["name"].as_str().unwrap_or(name).into(),
                mime_type: Some(file["file_type"].as_str().unwrap_or(mime).into()),
                url_or_key: url.to_string(),
                aes_key: None,
                kind: kind.into(),
                extra: Value::Null,
            })
        })
        .into_iter()
        .collect::<Vec<_>>();
    let text = if attachment.is_some() {
        String::new()
    } else {
        content
            .replace(&format!("(met){bot_id}(met)"), "")
            .trim()
            .to_owned()
    };
    if text.is_empty() && pending_attachments.is_empty() && !(is_group && mentioned_bot) {
        return None;
    }
    let quote = &extra["quote"];
    Some(ImInboundMessage {
        channel_id: channel_id.into(),
        platform: ImPlatform::Kook,
        platform_message_id: event["msg_id"].as_str()?.into(),
        chat_id: chat_id.into(),
        thread_key: format!("{}:{chat_id}", if is_group { "group" } else { "dm" }),
        thread_id: None,
        is_group,
        mentioned_bot,
        is_at_all,
        quoted_text: quote["content"].as_str().map(str::to_owned),
        quoted_sender: quote["author"]["username"].as_str().map(str::to_owned),
        sender_id: sender.into(),
        sender_name: author["username"].as_str().map(str::to_owned),
        text,
        attachments: Vec::new(),
        pending_attachments,
        reply_token: None,
        action_payload: None,
    })
}

fn kook_asset_url(raw: &str) -> Option<reqwest::Url> {
    let url = platform_https_url(raw)?;
    let host = url.host_str()?;
    ["kookapp.cn", "kookapp.com", "kaiheila.cn"]
        .iter()
        .any(|domain| {
            host == *domain
                || host
                    .strip_suffix(domain)
                    .is_some_and(|prefix| prefix.ends_with('.'))
        })
        .then_some(url)
}

impl ImOutboundClient for Kook {
    fn platform(&self) -> ImPlatform {
        ImPlatform::Kook
    }

    fn send_text<'a>(
        &'a self,
        target: &'a ImOutboundTarget,
        text: &'a str,
    ) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            for (i, chunk) in outbound_markdown_chunks(self.platform(), text)
                .into_iter()
                .enumerate()
            {
                let quote = if i == 0 {
                    target.reply_to_message_id.as_deref()
                } else {
                    None
                };
                self.send_message(target, 9, &chunk, quote).await?;
            }
            Ok(())
        })
    }

    fn send_reaction<'a>(
        &'a self,
        target: &'a ImOutboundTarget,
        emoji: &'a str,
    ) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            if let Some(id) = target
                .reply_to_message_id
                .as_ref()
                .filter(|_| target.is_group)
            {
                let request = self
                    .request(reqwest::Method::POST, "message/add-reaction")
                    .json(&json!({"msg_id": id, "emoji": emoji}));
                let _ = Self::data(request).await;
            }
        })
    }

    fn download_pending_attachment<'a>(
        &'a self,
        pending: &'a ImPendingAttachment,
        inbox_dir: &'a Path,
    ) -> BoxFuture<'a, Result<Option<ImInboundAttachment>, String>> {
        Box::pin(async move {
            let url = kook_asset_url(&pending.url_or_key).ok_or("无效的 KOOK 附件地址")?;
            let response = UNREDIRECTED_HTTP
                .get()
                .get(url)
                .timeout(Duration::from_secs(30))
                .send()
                .await
                .map_err(|err| err.without_url().to_string())?;
            if !response.status().is_success() {
                return Err(format!("KOOK 附件下载失败 ({})", response.status()));
            }
            let bytes = read_response_bytes_limited(response, IM_MAX_ATTACHMENT_BYTES).await?;
            save_pending_attachment(pending, inbox_dir, &bytes).await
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
            let mime =
                crate::chat::attachments::mime_type_for_attachment(&file_path.to_string_lossy());
            let kind = if mime.starts_with("image/") { 2 } else { 4 };
            let name = file_path
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or("attachment");
            let form = reqwest::multipart::Form::new().part(
                "file",
                reqwest::multipart::Part::bytes(bytes)
                    .file_name(name.to_owned())
                    .mime_str(mime)
                    .map_err(|_| "无效的 KOOK 附件类型")?,
            );
            let asset = Self::data(
                self.request(reqwest::Method::POST, "asset/create")
                    .timeout(Duration::from_secs(60))
                    .multipart(form),
            )
            .await?;
            let url = asset["url"].as_str().ok_or("KOOK 未返回附件地址")?;
            self.send_message(target, kind, url, target.reply_to_message_id.as_deref())
                .await?;
            if let Some(caption) = caption.filter(|text| !text.trim().is_empty()) {
                let follow_up = ImOutboundTarget {
                    reply_to_message_id: None,
                    ..target.clone()
                };
                // The asset has already been delivered, so a caption failure must not retry it.
                let _ = self.send_text(&follow_up, caption).await;
            }
            Ok(())
        })
    }
}

pub(super) fn spawn(
    ctx: ChannelRuntimeContext,
    events: mpsc::UnboundedSender<AdapterEvent>,
    cancel: CancellationToken,
) -> Arc<dyn ImOutboundClient> {
    let client = Arc::new(Kook::new(ctx.http, &ctx.secrets));
    let runtime = Arc::clone(&client);
    let channel_id = ctx.config.id;
    tauri::async_runtime::spawn(async move {
        reconnect_websocket(&events, cancel, || runtime.connect(&channel_id, &events)).await;
    });
    client
}

pub(super) async fn test_connection(
    http: &reqwest::Client,
    secrets: &ImChannelSecrets,
) -> ImTestResult {
    Kook::new(http.clone(), secrets).check_connection().await
}

#[cfg(test)]
mod tests {
    use axum::{
        extract::{Request, State},
        routing::{get, post},
        Json, Router,
    };

    use super::*;

    #[test]
    fn gateway_normalizes_dm_mentions_quotes_and_attachments() {
        let dm = json!({"s":0,"sn":1,"d":{
            "channel_type":"PERSON","type":9,"target_id":"BOT","author_id":"U1","msg_id":"M1",
            "content":"Hi","extra":{"author":{"username":"User"},"quote":{"content":"Before","author":{"username":"Other"}}}
        }});
        let msg = inbound(&dm, "kook", "BOT").unwrap();
        assert!(!msg.is_group && msg.mentioned_bot);
        assert_eq!(msg.chat_id, "U1");
        assert_eq!(msg.text, "Hi");
        assert_eq!(msg.quoted_text.as_deref(), Some("Before"));
        assert_eq!(msg.quoted_sender.as_deref(), Some("Other"));

        let mut group = json!({"s":0,"sn":2,"d":{
            "channel_type":"GROUP","type":9,"target_id":"C1","author_id":"U1","msg_id":"M2",
            "content":"(met)BOT(met) hello","extra":{"mention":["BOT"],"mention_all":true}
        }});
        let msg = inbound(&group, "kook", "BOT").unwrap();
        assert!(msg.is_group && msg.mentioned_bot && msg.is_at_all);
        assert_eq!(msg.chat_id, "C1");
        assert_eq!(msg.text, "hello");
        group["d"]["content"] = json!("(met)BOT(met)");
        assert!(inbound(&group, "kook", "BOT").unwrap().text.is_empty());
        group["d"]["extra"]["author"]["bot"] = json!(true);
        assert!(inbound(&group, "kook", "BOT").is_none());

        let voice = json!({"s":0,"d":{
            "channel_type":"PERSON","type":8,"author_id":"U1","msg_id":"M3",
            "content":"https://img.kaiheila.cn/voice.mp3",
            "extra":{"attachments":{"url":"https://img.kookapp.cn/actual.mp3","name":"voice.mp3","file_type":"audio/mpeg"}}
        }});
        let msg = inbound(&voice, "kook", "BOT").unwrap();
        assert!(msg.text.is_empty());
        assert_eq!(
            msg.pending_attachments[0].url_or_key,
            "https://img.kookapp.cn/actual.mp3"
        );
        assert_eq!(
            msg.pending_attachments[0].mime_type.as_deref(),
            Some("audio/mpeg")
        );
    }

    #[tokio::test(start_paused = true)]
    async fn gateway_heartbeats_report_sequence_and_reconnect_after_pong_timeout_or_signal() {
        use tokio_tungstenite::tungstenite::protocol::Role;

        for server_requests_reconnect in [false, true] {
            let (client, server) = tokio::io::duplex(4096);
            let mut server = WebSocketStream::from_raw_socket(server, Role::Server, None).await;
            let (send, mut events) = mpsc::unbounded_channel();
            let task = tokio::spawn(async move {
                let mut client = WebSocketStream::from_raw_socket(client, Role::Client, None).await;
                let identity = Identity {
                    id: "BOT".into(),
                    username: "KOOK Bot".into(),
                };
                run_gateway(&mut client, "kook", &identity, &send).await
            });
            tokio::time::timeout(Duration::from_secs(90), async {
                server.send(Message::text(r#"{"s":1,"d":{"code":0}}"#)).await.unwrap();
                assert!(matches!(events.recv().await, Some(AdapterEvent::Status {
                    status: super::super::super::types::ImChannelStatus::Connected, ..
                })));
                server.send(Message::text(r#"{"s":0,"sn":17,"d":{"channel_type":"PERSON","type":1,"author_id":"U1","msg_id":"M1","content":"hello"}}"#))
                    .await.unwrap();
                assert!(matches!(events.recv().await, Some(AdapterEvent::Inbound(msg)) if msg.text == "hello"));
                let ping = server.next().await.unwrap().unwrap().into_text().unwrap();
                assert_eq!(serde_json::from_str::<Value>(&ping).unwrap(), json!({"s":2,"sn":17}));
                if server_requests_reconnect {
                    server.send(Message::text(r#"{"s":3}"#)).await.unwrap();
                    let ping = server.next().await.unwrap().unwrap().into_text().unwrap();
                    assert_eq!(serde_json::from_str::<Value>(&ping).unwrap(), json!({"s":2,"sn":17}));
                    server.send(Message::text(r#"{"s":5}"#)).await.unwrap();
                    assert!(matches!(server.next().await, Some(Ok(Message::Close(_)))));
                    task.await.unwrap().unwrap();
                } else {
                    assert_eq!(task.await.unwrap().unwrap_err(), "KOOK Gateway 心跳超时");
                }
            }).await.unwrap();
        }
    }

    #[tokio::test]
    async fn web_api_flattens_tables_and_uses_group_and_dm_routes() {
        type Record = (String, String, Value);
        async fn handle(
            State(records): State<mpsc::UnboundedSender<Record>>,
            request: Request,
        ) -> Json<Value> {
            let path = request.uri().path().to_owned();
            let auth = request.headers()["authorization"]
                .to_str()
                .unwrap()
                .to_owned();
            let payload = if request.method() == "POST" {
                let bytes = axum::body::to_bytes(request.into_body(), 32 * 1024)
                    .await
                    .unwrap();
                serde_json::from_slice(&bytes).unwrap()
            } else {
                Value::Null
            };
            let result = match path.as_str() {
                "/user/me" if auth == "Bot good" => {
                    json!({"code":0,"data":{"id":"BOT","username":"KOOK Bot"}})
                }
                "/user/me" => json!({"code":40100}),
                _ => json!({"code":0,"data":{"msg_id":"posted"}}),
            };
            records.send((path, auth, payload)).unwrap();
            Json(result)
        }

        let (record, mut requests) = mpsc::unbounded_channel();
        let api = super::super::mock_http(
            Router::new()
                .route("/user/me", get(handle))
                .route("/message/create", post(handle))
                .route("/direct-message/create", post(handle))
                .route("/message/add-reaction", post(handle))
                .with_state(record),
        )
        .await;
        let mut client = Kook::new(
            reqwest::Client::builder().no_proxy().build().unwrap(),
            &ImChannelSecrets {
                bot_token: Some("good".into()),
                ..Default::default()
            },
        );
        client.api = api.as_str().trim_end_matches('/').into();
        let result = client.check_connection().await;
        assert!(result.ok);
        assert_eq!(result.bot_username.as_deref(), Some("KOOK Bot"));

        let group = ImOutboundTarget {
            chat_id: "C1".into(),
            thread_id: None,
            is_group: true,
            reply_to_message_id: Some("M1".into()),
            reply_token: None,
        };
        let dm = ImOutboundTarget {
            chat_id: "U1".into(),
            is_group: false,
            ..group.clone()
        };
        client
            .send_text(&group, "| Name | Color |\n| --- | --- |\n| Cat | White |")
            .await
            .unwrap();
        client.send_text(&dm, &"界".repeat(3801)).await.unwrap();
        client.send_reaction(&group, "👀").await;
        client.send_reaction(&dm, "👀").await;
        client.bot_token = "bad".into();
        let result = client.check_connection().await;
        assert!(!result.ok);
        assert!(result.message.contains("40100"));

        let mut next = |path: &str, auth: &str| {
            let (actual_path, actual_auth, body) = requests.try_recv().unwrap();
            assert_eq!(actual_path, path);
            assert_eq!(actual_auth, auth);
            body
        };
        next("/user/me", "Bot good");
        let table = next("/message/create", "Bot good");
        assert_eq!(table["type"], 9);
        assert_eq!(table["target_id"], "C1");
        assert_eq!(table["quote"], "M1");
        let table = table["content"].as_str().unwrap();
        assert!(table.contains("Cat") && table.contains("White") && !table.contains('|'));
        assert_eq!(
            next("/direct-message/create", "Bot good"),
            json!({
                "type":9,"target_id":"U1","content":"界".repeat(3800),"quote":"M1"
            })
        );
        assert_eq!(
            next("/direct-message/create", "Bot good"),
            json!({"type":9,"target_id":"U1","content":"界"})
        );
        assert_eq!(
            next("/message/add-reaction", "Bot good"),
            json!({"msg_id":"M1","emoji":"👀"})
        );
        next("/user/me", "Bot bad");
        assert!(requests.try_recv().is_err());
    }
}
