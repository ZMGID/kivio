use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use futures::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::mpsc;
use tokio_tungstenite::{tungstenite::Message, WebSocketStream};
use tokio_util::sync::CancellationToken;

use super::super::{
    format::outbound_markdown_chunks,
    types::{
        ImApprovalAction, ImChannelSecrets, ImInboundAttachment, ImInboundMessage,
        ImOutboundTarget, ImPendingAttachment, ImPlatform, ImTestResult,
    },
};
use super::{
    connection_test_result, emit_connected, platform_https_url, read_local_media,
    read_response_bytes_limited, reconnect_websocket, save_pending_attachment, ws, AdapterEvent,
    BoxFuture, ChannelRuntimeContext, ImOutboundClient, StreamHandle, IM_MAX_ATTACHMENT_BYTES,
    UNREDIRECTED_HTTP,
};

const API: &str = "https://slack.com/api";
const MAX_UPLOAD_BYTES: usize = 10 * 1024 * 1024;
const APPROVAL_ACTION_PREFIX: &str = "kivio_approval_";

struct Slack {
    http: reqwest::Client,
    api: String,
    bot_token: String,
    app_token: String,
}

struct Identity<'a> {
    user_id: &'a str,
    bot_id: Option<&'a str>,
    username: &'a str,
}

impl Slack {
    fn new(http: reqwest::Client, secrets: &ImChannelSecrets) -> Self {
        Self {
            http,
            api: API.into(),
            bot_token: secrets
                .bot_token
                .as_deref()
                .unwrap_or_default()
                .trim()
                .into(),
            app_token: secrets
                .app_token
                .as_deref()
                .unwrap_or_default()
                .trim()
                .into(),
        }
    }

    async fn api(&self, method: &str, token: &str, body: Value) -> Result<Value, String> {
        let response = self
            .http
            .post(format!("{}/{method}", self.api))
            .bearer_auth(token)
            .timeout(Duration::from_secs(20))
            .json(&body)
            .send()
            .await
            .and_then(reqwest::Response::error_for_status)
            .map_err(|err| format!("Slack {method}: {}", err.without_url()))?;
        let data: Value = response
            .json()
            .await
            .map_err(|err| format!("Slack {method}: {}", err.without_url()))?;
        if data["ok"].as_bool() != Some(true) {
            let error = data["error"]
                .as_str()
                .filter(|code| {
                    !code.is_empty() && code.bytes().all(|b| b.is_ascii_lowercase() || b == b'_')
                })
                .unwrap_or("invalid_response");
            return Err(format!("Slack {method}: {error}"));
        }
        Ok(data)
    }

    async fn auth(&self) -> Result<Value, String> {
        self.api("auth.test", &self.bot_token, json!({})).await
    }

    async fn socket_url(&self) -> Result<String, String> {
        let data = self
            .api("apps.connections.open", &self.app_token, json!({}))
            .await?;
        let url = data["url"]
            .as_str()
            .filter(|raw| {
                reqwest::Url::parse(raw).is_ok_and(|url| {
                    url.scheme() == "wss"
                        && url.host_str().is_some()
                        && url.username().is_empty()
                        && url.password().is_none()
                })
            })
            .ok_or("Slack 未返回有效的 Socket Mode 地址")?;
        Ok(url.to_owned())
    }

    async fn check_connection(&self) -> Result<String, String> {
        let auth = self.auth().await?;
        let identity = identity(&auth)?;
        self.socket_url().await?;
        Ok(identity.username.to_owned())
    }

    async fn connect(
        &self,
        channel_id: &str,
        events: &mpsc::UnboundedSender<AdapterEvent>,
    ) -> Result<(), String> {
        let auth = self.auth().await?;
        let identity = identity(&auth)?;
        let mut socket = ws::connect_wss(&self.socket_url().await?).await?;
        run_socket(&mut socket, channel_id, &identity, events).await
    }

    async fn post_message(
        &self,
        target: &ImOutboundTarget,
        mut body: Value,
    ) -> Result<Value, String> {
        body["channel"] = json!(target.chat_id);
        if let Some(thread_ts) = &target.thread_id {
            body["thread_ts"] = json!(thread_ts);
        }
        self.api("chat.postMessage", &self.bot_token, body).await
    }

    async fn edit(
        &self,
        target: &ImOutboundTarget,
        handle: &StreamHandle,
        text: &str,
    ) -> Result<(), String> {
        self.api(
            "chat.update",
            &self.bot_token,
            json!({
                "channel": target.chat_id, "ts": handle.platform_id, "text": text,
            }),
        )
        .await?;
        Ok(())
    }
}

fn identity(auth: &Value) -> Result<Identity<'_>, String> {
    let user_id = auth["user_id"]
        .as_str()
        .filter(|id| !id.is_empty())
        .ok_or("Slack auth.test 未返回 Bot 用户 ID")?;
    Ok(Identity {
        user_id,
        bot_id: auth["bot_id"].as_str(),
        username: auth["user"].as_str().unwrap_or(user_id),
    })
}

async fn run_socket<S: AsyncRead + AsyncWrite + Unpin>(
    socket: &mut WebSocketStream<S>,
    channel_id: &str,
    identity: &Identity<'_>,
    events: &mpsc::UnboundedSender<AdapterEvent>,
) -> Result<(), String> {
    let hello_deadline = tokio::time::sleep(Duration::from_secs(15));
    tokio::pin!(hello_deadline);
    let mut connected = false;
    loop {
        let frame = tokio::select! {
            _ = &mut hello_deadline, if !connected => return Err("Slack Socket Mode 握手超时".into()),
            frame = socket.next() => frame,
        };
        match frame {
            Some(Ok(Message::Text(text))) => {
                let Ok(envelope) = serde_json::from_str::<Value>(&text) else {
                    continue;
                };
                if let Some(id) = envelope["envelope_id"].as_str() {
                    socket
                        .send(Message::text(json!({"envelope_id": id}).to_string()))
                        .await
                        .map_err(|_| "Slack Socket Mode 回执发送失败")?;
                }
                match envelope["type"].as_str() {
                    Some("hello") if !connected => {
                        connected = true;
                        emit_connected(events, identity.username);
                    }
                    Some("disconnect") => {
                        let _ = socket.close(None).await;
                        return Ok(());
                    }
                    _ => {
                        if let Some(msg) = inbound(&envelope, channel_id, identity) {
                            let _ = events.send(AdapterEvent::Inbound(msg));
                        }
                    }
                }
            }
            // Tungstenite queues the matching pong when it reads a ping.
            Some(Ok(Message::Ping(_))) => socket
                .flush()
                .await
                .map_err(|_| "Slack Socket Mode 心跳发送失败")?,
            Some(Ok(Message::Close(_))) | None => return Ok(()),
            Some(Err(_)) => return Err("Slack Socket Mode 连接中断".into()),
            _ => {}
        }
    }
}

fn inbound(
    envelope: &Value,
    channel_id: &str,
    identity: &Identity<'_>,
) -> Option<ImInboundMessage> {
    let payload = &envelope["payload"];
    let (chat_id, sender_id, ts, parent, is_group, text, mentioned_bot, is_at_all, files, action) =
        match envelope["type"].as_str()? {
            "events_api" => {
                let event = &payload["event"];
                let kind = event["type"].as_str()?;
                let sender = event["user"].as_str()?;
                if !matches!(kind, "message" | "app_mention")
                    || !event["bot_id"].is_null()
                    || (!event["subtype"].is_null()
                        && event["subtype"].as_str() != Some("file_share"))
                    || sender == identity.user_id
                    || Some(sender) == identity.bot_id
                {
                    return None;
                }
                let chat = event["channel"].as_str()?;
                let is_group = event["channel_type"]
                    .as_str()
                    .map_or(!chat.starts_with('D'), |kind| kind != "im");
                let mention = format!("<@{}>", identity.user_id);
                let raw = event["text"].as_str().unwrap_or_default();
                let mentioned = !is_group || kind == "app_mention" || raw.contains(&mention);
                let at_all = ["<!channel>", "<!here>", "<!everyone>"]
                    .iter()
                    .any(|tag| raw.contains(tag));
                let files = event["files"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|file| {
                        let url = file["url_private_download"]
                            .as_str()
                            .and_then(slack_file_url)
                            .or_else(|| file["url_private"].as_str().and_then(slack_file_url))?;
                        Some(ImPendingAttachment {
                            file_name: file["name"]
                                .as_str()
                                .unwrap_or("slack-attachment")
                                .to_owned(),
                            mime_type: file["mimetype"].as_str().map(str::to_owned),
                            url_or_key: url.to_string(),
                            aes_key: None,
                            kind: "file".into(),
                            extra: Value::Null,
                        })
                    })
                    .collect::<Vec<_>>();
                let text = raw.replace(&mention, "").trim().to_owned();
                if text.is_empty() && files.is_empty() && !(is_group && mentioned) {
                    return None;
                }
                (
                    chat,
                    sender,
                    event["ts"]
                        .as_str()
                        .or_else(|| event["client_msg_id"].as_str())?,
                    event["thread_ts"].as_str(),
                    is_group,
                    text,
                    mentioned,
                    at_all,
                    files,
                    None,
                )
            }
            "interactive" if payload["type"].as_str() == Some("block_actions") => {
                let chat = payload["channel"]["id"]
                    .as_str()
                    .or_else(|| payload["container"]["channel_id"].as_str())?;
                let user = payload["user"]["id"].as_str()?;
                let action = payload["actions"].as_array()?.iter().find(|action| {
                    action["action_id"]
                        .as_str()
                        .is_some_and(|id| id.starts_with(APPROVAL_ACTION_PREFIX))
                })?;
                let value = action["value"].as_str()?.to_owned();
                let ts = payload["container"]["message_ts"]
                    .as_str()
                    .or_else(|| payload["message"]["ts"].as_str())?;
                let parent = payload["message"]["thread_ts"]
                    .as_str()
                    .or_else(|| payload["container"]["thread_ts"].as_str());
                (
                    chat,
                    user,
                    ts,
                    parent,
                    !chat.starts_with('D'),
                    String::new(),
                    true,
                    false,
                    Vec::new(),
                    Some(value),
                )
            }
            _ => return None,
        };
    let thread_id = parent.or(is_group.then_some(ts));
    let thread_key = match thread_id {
        Some(thread) => format!("{chat_id}:{thread}"),
        None => chat_id.to_owned(),
    };
    // Both message and app_mention carry the same timestamp. Slack only guarantees
    // uniqueness within the conversation, so include the chat ID in the deduplication key.
    let message_id = if action.is_some() {
        format!("action:{}", envelope["envelope_id"].as_str()?)
    } else {
        format!("{chat_id}:{ts}")
    };
    Some(ImInboundMessage {
        channel_id: channel_id.to_owned(),
        platform: ImPlatform::Slack,
        platform_message_id: message_id,
        chat_id: chat_id.to_owned(),
        thread_key,
        thread_id: thread_id.map(str::to_owned),
        is_group,
        mentioned_bot,
        is_at_all,
        quoted_text: None,
        quoted_sender: None,
        sender_id: sender_id.to_owned(),
        sender_name: None,
        text,
        attachments: Vec::new(),
        pending_attachments: files,
        reply_token: Some(ts.to_owned()),
        action_payload: action,
    })
}

fn slack_file_url(raw: &str) -> Option<reqwest::Url> {
    let url = platform_https_url(raw)?;
    let host = url.host_str()?;
    host.ends_with(".slack.com").then_some(url)
}

impl ImOutboundClient for Slack {
    fn platform(&self) -> ImPlatform {
        ImPlatform::Slack
    }

    fn send_text<'a>(
        &'a self,
        target: &'a ImOutboundTarget,
        text: &'a str,
    ) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            for chunk in outbound_markdown_chunks(self.platform(), text) {
                self.post_message(target, json!({"text": chunk})).await?;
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
            let Some(first) = outbound_markdown_chunks(self.platform(), initial_text)
                .into_iter()
                .next()
            else {
                return Ok(None);
            };
            let response = self.post_message(target, json!({"text": first})).await?;
            let ts = response["ts"]
                .as_str()
                .ok_or("Slack chat.postMessage 未返回时间戳")?;
            Ok(Some(StreamHandle {
                platform_id: ts.to_owned(),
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
            if let Some(first) = outbound_markdown_chunks(self.platform(), full_text).first() {
                self.edit(target, handle, first).await?;
            }
            Ok(())
        })
    }

    fn finish_stream<'a>(
        &'a self,
        target: &'a ImOutboundTarget,
        handle: StreamHandle,
        final_text: &'a str,
    ) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            let mut chunks = outbound_markdown_chunks(self.platform(), final_text).into_iter();
            if let Some(first) = chunks.next() {
                self.edit(target, &handle, &first).await?;
            }
            for chunk in chunks {
                self.post_message(target, json!({"text": chunk})).await?;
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
            if let Some(ts) = target
                .reply_token
                .as_ref()
                .or(target.reply_to_message_id.as_ref())
            {
                let _ = self
                    .api(
                        "reactions.add",
                        &self.bot_token,
                        json!({
                            "channel": target.chat_id, "timestamp": ts, "name": emoji,
                        }),
                    )
                    .await;
            }
        })
    }

    fn send_approval_prompt<'a>(
        &'a self,
        target: &'a ImOutboundTarget,
        text: &'a str,
        actions: &'a [ImApprovalAction],
    ) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            let mut chunks = super::super::format::split_markdown_chunks(text, 3000)
                .into_iter()
                .peekable();
            while let Some(chunk) = chunks.next() {
                let mut body = json!({"text": chunk});
                if chunks.peek().is_none() && !actions.is_empty() {
                    let buttons = actions
                        .iter()
                        .enumerate()
                        .map(|(i, action)| {
                            json!({
                                "type": "button",
                                "action_id": format!("{APPROVAL_ACTION_PREFIX}{i}"),
                                "text": {"type": "plain_text", "text": action.label},
                                "value": action.payload,
                            })
                        })
                        .collect::<Vec<_>>();
                    body["blocks"] = json!([
                        {"type": "section", "text": {"type": "mrkdwn", "text": chunk}},
                        {"type": "actions", "elements": buttons},
                    ]);
                }
                self.post_message(target, body).await?;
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
            let url = slack_file_url(&pending.url_or_key).ok_or("无效的 Slack 附件地址")?;
            let response = UNREDIRECTED_HTTP
                .get()
                .get(url)
                .bearer_auth(&self.bot_token)
                .timeout(Duration::from_secs(30))
                .send()
                .await
                .map_err(|err| err.without_url().to_string())?;
            if !response.status().is_success() {
                return Err(format!("Slack 附件下载失败 ({})", response.status()));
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
            let bytes = read_local_media(file_path, MAX_UPLOAD_BYTES).await?;
            let name = file_path
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or("attachment");
            let upload = self
                .api(
                    "files.getUploadURLExternal",
                    &self.bot_token,
                    json!({"filename": name, "length": bytes.len()}),
                )
                .await?;
            let url = upload["upload_url"]
                .as_str()
                .and_then(slack_file_url)
                .ok_or("Slack 未返回有效的文件上传地址")?;
            let id = upload["file_id"].as_str().ok_or("Slack 未返回文件 ID")?;
            let response = UNREDIRECTED_HTTP
                .get()
                .post(url)
                .header(reqwest::header::CONTENT_TYPE, "application/octet-stream")
                .timeout(Duration::from_secs(60))
                .body(bytes)
                .send()
                .await
                .map_err(|err| err.without_url().to_string())?;
            if !response.status().is_success() {
                return Err(format!("Slack 附件上传失败 ({})", response.status()));
            }
            let mut body =
                json!({"files": [{"id": id, "title": name}], "channel_id": target.chat_id});
            if let Some(thread_ts) = &target.thread_id {
                body["thread_ts"] = json!(thread_ts);
            }
            if let Some(caption) = caption.filter(|caption| !caption.is_empty()) {
                body["initial_comment"] = json!(caption);
            }
            self.api("files.completeUploadExternal", &self.bot_token, body)
                .await?;
            Ok(())
        })
    }
}

pub(super) fn spawn(
    ctx: ChannelRuntimeContext,
    events: mpsc::UnboundedSender<AdapterEvent>,
    cancel: CancellationToken,
) -> Arc<dyn ImOutboundClient> {
    let client = Arc::new(Slack::new(ctx.http, &ctx.secrets));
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
    connection_test_result(Slack::new(http.clone(), secrets).check_connection().await)
}

#[cfg(test)]
mod tests {
    use axum::{extract::State, http::HeaderMap, routing::post, Json, Router};

    use super::*;

    #[tokio::test]
    async fn socket_acknowledges_all_envelopes_and_routes_messages_and_actions() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("ws://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let (tcp, _) = listener.accept().await.unwrap();
            let mut socket = tokio_tungstenite::accept_async(tcp).await.unwrap();
            socket
                .send(Message::text(r#"{"type":"hello"}"#))
                .await
                .unwrap();
            let fixtures = [
                json!({"type": "unknown", "envelope_id": "unknown"}),
                json!({"type": "events_api", "envelope_id": "dm", "payload": {"event": {
                    "type": "message", "ts": "2.01", "user": "U1", "channel": "D1",
                    "channel_type": "im", "text": "hello"
                }}}),
                json!({"type": "events_api", "envelope_id": "mention", "payload": {"event": {
                    "type": "app_mention", "ts": "2.01", "user": "U1", "channel": "C1",
                    "text": "<@UBOT> <!channel> hi"
                }}}),
                json!({"type": "events_api", "envelope_id": "copy", "payload": {"event": {
                    "type": "message", "ts": "2.01", "client_msg_id": "unique-in-one-event", "user": "U1",
                    "channel": "C1", "channel_type": "channel", "text": "<@UBOT> <!channel> hi"
                }}}),
                json!({"type": "events_api", "envelope_id": "empty", "payload": {"event": {
                    "type": "message", "ts": "2.02", "thread_ts": "2.01", "user": "U1",
                    "channel": "C1", "channel_type": "channel", "text": " <@UBOT> "
                }}}),
                json!({"type": "events_api", "envelope_id": "bot", "payload": {"event": {
                    "type": "message", "ts": "2.03", "user": "U2", "bot_id": "B2",
                    "channel": "C1", "text": "ignore me"
                }}}),
                json!({"type": "events_api", "envelope_id": "file", "payload": {"event": {
                    "type": "message", "subtype": "file_share", "ts": "2.04", "user": "U1", "channel": "D1",
                    "files": [
                        {"name": "report.pdf", "mimetype": "application/pdf",
                         "url_private_download": "https://files.slack.com.evil.test/report.pdf",
                         "url_private": "https://files.slack.com/report.pdf"},
                        {"name": "foreign", "url_private": "https://example.test/x"}
                    ]
                }}}),
                json!({"type": "interactive", "envelope_id": "click", "payload": {
                    "type": "block_actions", "user": {"id": "U1"}, "channel": {"id": "C1"},
                    "container": {"message_ts": "2.05"}, "message": {"thread_ts": "2.01"},
                    "actions": [{"action_id": "kivio_approval_0", "value": "approve:test"}]
                }}),
                json!({"type": "disconnect", "envelope_id": "disconnect"}),
            ];
            for fixture in fixtures {
                socket
                    .send(Message::text(fixture.to_string()))
                    .await
                    .unwrap();
                let ack = socket.next().await.unwrap().unwrap().into_text().unwrap();
                assert_eq!(
                    serde_json::from_str::<Value>(&ack).unwrap(),
                    json!({"envelope_id": fixture["envelope_id"]})
                );
            }
            assert!(matches!(
                socket.next().await.unwrap().unwrap(),
                Message::Close(_)
            ));
        });

        let (events, mut rx) = mpsc::unbounded_channel();
        let (mut socket, _) = tokio_tungstenite::connect_async(url).await.unwrap();
        let identity = Identity {
            user_id: "UBOT",
            bot_id: Some("BBOT"),
            username: "kivio",
        };
        tokio::time::timeout(Duration::from_secs(5), async {
            run_socket(&mut socket, "channel", &identity, &events)
                .await
                .unwrap();
            server.await.unwrap();
        })
        .await
        .unwrap();
        let AdapterEvent::Status {
            status,
            bot_username,
            ..
        } = rx.try_recv().unwrap()
        else {
            panic!("expected connected status");
        };
        assert_eq!(
            status,
            super::super::super::types::ImChannelStatus::Connected
        );
        assert_eq!(bot_username.as_deref(), Some("kivio"));
        let mut next = || match rx.try_recv().unwrap() {
            AdapterEvent::Inbound(msg) => msg,
            other => panic!("expected inbound, got {other:?}"),
        };
        let dm = next();
        assert!(!dm.is_group && dm.mentioned_bot);
        assert_eq!(dm.text, "hello");
        assert_eq!(dm.thread_id, None);
        let group = next();
        assert!(group.is_group && group.mentioned_bot && group.is_at_all);
        assert_eq!(group.text, "<!channel> hi");
        assert_eq!(group.thread_id.as_deref(), Some("2.01"));
        assert_ne!(dm.platform_message_id, group.platform_message_id);
        assert_eq!(next().platform_message_id, group.platform_message_id);
        let empty = next();
        assert!(empty.is_group && empty.mentioned_bot && empty.text.is_empty());
        assert_eq!(empty.thread_key, group.thread_key);
        let file = next();
        assert_eq!(file.pending_attachments.len(), 1);
        assert_eq!(
            file.pending_attachments[0].url_or_key,
            "https://files.slack.com/report.pdf"
        );
        let click = next();
        assert_eq!(click.action_payload.as_deref(), Some("approve:test"));
        assert_eq!(click.thread_key, group.thread_key);
        assert_ne!(click.platform_message_id, "2.05");
        assert!(rx.try_recv().is_err());
    }

    #[tokio::test]
    async fn web_api_uses_correct_tokens_and_stream_timestamp() {
        type Request = (String, String, Value);
        async fn handle(
            State(record): State<mpsc::UnboundedSender<Request>>,
            axum::extract::Path(method): axum::extract::Path<String>,
            headers: HeaderMap,
            Json(body): Json<Value>,
        ) -> Json<Value> {
            let token = headers["authorization"].to_str().unwrap().to_owned();
            let result = match method.as_str() {
                "auth.test" => json!({"ok":true,"user_id":"UBOT","bot_id":"BBOT","user":"kivio"}),
                "apps.connections.open" if token == "Bearer xapp-good" => {
                    json!({"ok":true,"url":"wss://wss-primary.slack.com/link"})
                }
                "apps.connections.open" => json!({"ok":false,"error":"invalid_auth"}),
                "chat.postMessage" => json!({"ok":true,"ts":"40.01"}),
                _ => json!({"ok":true}),
            };
            record.send((method, token, body)).unwrap();
            Json(result)
        }

        let (sent, mut requests) = mpsc::unbounded_channel();
        let api = super::super::mock_http(
            Router::new()
                .route("/{method}", post(handle))
                .with_state(sent),
        )
        .await;
        let mut client = Slack::new(
            reqwest::Client::builder().no_proxy().build().unwrap(),
            &ImChannelSecrets {
                bot_token: Some("xoxb-good".into()),
                app_token: Some("xapp-good".into()),
                ..Default::default()
            },
        );
        client.api = api.as_str().trim_end_matches('/').into();
        assert_eq!(client.check_connection().await.unwrap(), "kivio");
        client.app_token = "xapp-bad".into();
        assert!(client
            .check_connection()
            .await
            .unwrap_err()
            .contains("invalid_auth"));

        let target = ImOutboundTarget {
            chat_id: "C1".into(),
            thread_id: Some("20.02".into()),
            is_group: true,
            reply_to_message_id: Some("30.01".into()),
            reply_token: None,
        };
        client.send_text(&target, &"界".repeat(3801)).await.unwrap();
        let mut stream = client
            .start_stream(&target, "starting")
            .await
            .unwrap()
            .unwrap();
        client
            .update_stream(&target, &mut stream, "progress")
            .await
            .unwrap();
        client
            .finish_stream(&target, stream, &"终".repeat(3801))
            .await
            .unwrap();
        client.send_reaction(&target, "eyes").await;
        client
            .send_approval_prompt(
                &target,
                "allow?",
                &[ImApprovalAction {
                    label: "Approve".into(),
                    payload: "approve:abc".into(),
                }],
            )
            .await
            .unwrap();

        let mut next = |method: &str, token: &str| {
            let (path, auth, body) = requests.try_recv().unwrap();
            assert_eq!(path, method);
            assert_eq!(auth, format!("Bearer {token}"));
            body
        };
        for app_token in ["xapp-good", "xapp-bad"] {
            next("auth.test", "xoxb-good");
            next("apps.connections.open", app_token);
        }
        for text in ["界".repeat(3800), "界".into(), "starting".into()] {
            assert_eq!(
                next("chat.postMessage", "xoxb-good"),
                json!({"text":text,"channel":"C1","thread_ts":"20.02"})
            );
        }
        for text in ["progress".into(), "终".repeat(3800)] {
            assert_eq!(
                next("chat.update", "xoxb-good"),
                json!({"text":text,"channel":"C1","ts":"40.01"})
            );
        }
        assert_eq!(next("chat.postMessage", "xoxb-good")["text"], "终");
        assert_eq!(
            next("reactions.add", "xoxb-good"),
            json!({"channel":"C1","timestamp":"30.01","name":"eyes"})
        );
        let approval = next("chat.postMessage", "xoxb-good");
        assert_eq!(approval["thread_ts"], "20.02");
        assert_eq!(approval["blocks"][1]["elements"][0]["value"], "approve:abc");
        assert!(requests.try_recv().is_err());
    }
}
