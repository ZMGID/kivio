//! Matrix Client-Server API and outbound /sync long polling.

use std::{collections::HashMap, path::Path, sync::Arc, time::Duration};

use reqwest::{header, Method, StatusCode};
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::sync::{mpsc, OnceCell};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::super::{
    format::outbound_markdown_chunks,
    types::{
        ImChannelSecrets, ImChannelStatus, ImInboundAttachment, ImInboundMessage, ImOutboundTarget,
        ImPendingAttachment, ImPlatform, ImPlatformOptions, ImTestResult,
    },
};
use super::{
    connection_test_result, emit_connected, im_http_error, im_http_json, im_http_response,
    read_local_media, read_response_bytes_limited, save_pending_attachment, ws, AdapterEvent,
    AuthenticatedServer, BoxFuture, ChannelRuntimeContext, ImOutboundClient,
    IM_MAX_ATTACHMENT_BYTES, IM_MAX_UPLOAD_BYTES,
};

const CURSOR_KEY: &str = "matrix_since";
const QUOTE_TIMEOUT: Duration = Duration::from_secs(3);
const SYNC_TIMEOUT: Duration = Duration::from_secs(45);

struct Matrix {
    server: AuthenticatedServer,
    identity: OnceCell<User>,
}

#[derive(Deserialize)]
struct User {
    user_id: String,
}

impl User {
    fn local_mention(&self) -> &str {
        self.user_id
            .split_once(':')
            .map_or(&self.user_id, |(local, _)| local)
    }
}

#[derive(Deserialize)]
struct SyncResponse {
    next_batch: String,
    #[serde(default)]
    rooms: Rooms,
}

#[derive(Default, Deserialize)]
struct Rooms {
    #[serde(default)]
    join: HashMap<String, JoinedRoom>,
}

#[derive(Deserialize)]
struct JoinedRoom {
    #[serde(default)]
    summary: MemberCounts,
    #[serde(default)]
    timeline: Timeline,
}

#[derive(Default, Deserialize)]
struct Timeline {
    #[serde(default)]
    events: Vec<Value>,
}

#[derive(Default, Deserialize)]
struct MemberCounts {
    #[serde(rename = "m.joined_member_count")]
    joined: Option<u64>,
    #[serde(rename = "m.invited_member_count")]
    invited: Option<u64>,
}

impl MemberCounts {
    fn update(&mut self, summary: Self) {
        self.joined = summary.joined.or(self.joined);
        self.invited = summary.invited.or(self.invited);
    }

    fn is_group(&self) -> bool {
        match (self.joined, self.invited) {
            (None, None) => true,
            (joined, invited) => {
                joined
                    .unwrap_or_default()
                    .saturating_add(invited.unwrap_or_default())
                    > 2
            }
        }
    }
}

async fn current_user(server: &AuthenticatedServer) -> Result<User, String> {
    let user: User = im_http_json(server.request(
        Method::GET,
        &["_matrix", "client", "v3", "account", "whoami"],
    ))
    .await?;
    if user.user_id.split_once(':').is_none_or(|(local, server)| {
        !local.starts_with('@') || local.len() < 2 || server.is_empty()
    }) {
        return Err("Matrix 未返回有效的用户 ID".into());
    }
    Ok(user)
}

pub async fn test_connection(
    http: &reqwest::Client,
    secrets: &ImChannelSecrets,
    options: &ImPlatformOptions,
) -> ImTestResult {
    let result = async {
        let server = AuthenticatedServer::new(http.clone(), options, secrets, ImPlatform::Matrix)?;
        Ok(current_user(&server).await?.user_id)
    }
    .await;
    connection_test_result(result)
}

pub fn spawn(
    ctx: ChannelRuntimeContext,
    events: mpsc::UnboundedSender<AdapterEvent>,
    cancel: CancellationToken,
) -> Result<Arc<dyn ImOutboundClient>, String> {
    let server = AuthenticatedServer::new(
        ctx.http,
        &ctx.config.platform_options,
        &ctx.secrets,
        ImPlatform::Matrix,
    )?;
    let client = Arc::new(Matrix {
        server,
        identity: OnceCell::new(),
    });
    let inbound = Arc::clone(&client);
    tauri::async_runtime::spawn(async move {
        tokio::select! {
            _ = cancel.cancelled() => {}
            _ = events.closed() => {}
            _ = inbound.run(&ctx.config.id, ctx.initial_cursor, &events) => {}
        }
    });
    Ok(client)
}

impl Matrix {
    async fn identity(&self) -> Result<&User, String> {
        self.identity
            .get_or_try_init(|| current_user(&self.server))
            .await
    }

    async fn sync(&self, since: Option<&str>) -> Result<SyncResponse, String> {
        let filter;
        let query = match since {
            Some(since) => [("since", since), ("timeout", "30000")],
            None => {
                filter = json!({
                    "presence": { "types": [] },
                    "room": { "timeline": { "limit": 0 }, "state": { "types": [] } },
                })
                .to_string();
                [("timeout", "0"), ("filter", &filter)]
            }
        };
        let request = self
            .server
            .request_with_query(Method::GET, &["_matrix", "client", "v3", "sync"], &query)
            .timeout(SYNC_TIMEOUT);
        let sync: SyncResponse = im_http_json(request).await?;
        if sync.next_batch.is_empty() {
            return Err("Matrix 未返回同步游标".into());
        }
        Ok(sync)
    }

    async fn run(
        &self,
        channel_id: &str,
        mut since: Option<String>,
        events: &mpsc::UnboundedSender<AdapterEvent>,
    ) {
        let mut counts = HashMap::<String, MemberCounts>::new();
        let mut connected = false;
        let mut attempt = 0u32;
        loop {
            let result = async {
                let user = self.identity().await?;
                let initial_sync = since.is_none();
                if !initial_sync && !connected && attempt == 0 {
                    emit_connected(events, &user.user_id);
                    connected = true;
                }
                let sync = self.sync(since.as_deref()).await?;
                if !initial_sync && !connected {
                    emit_connected(events, &user.user_id);
                    connected = true;
                }
                for (room_id, room) in sync.rooms.join {
                    let members = counts.entry(room_id.clone()).or_default();
                    members.update(room.summary);
                    if initial_sync {
                        continue;
                    }
                    if members.joined.is_none()
                        && members.invited.is_none()
                        && room.timeline.events.iter().any(|event| {
                            event["type"] == "m.room.message" && event["sender"] != user.user_id
                        })
                    {
                        // An incremental sync may omit unchanged counts after an app restart.
                        if let Ok(snapshot) = self.room_members(&room_id, &sync.next_batch).await {
                            members.update(snapshot);
                        }
                    }
                    for event in &room.timeline.events {
                        if let Some((mut message, reply_id)) =
                            parse_message(event, channel_id, &room_id, members.is_group(), user)
                        {
                            if let Some(reply_id) = reply_id {
                                self.load_quote(&mut message, reply_id).await;
                            }
                            if events.send(AdapterEvent::Inbound(message)).is_err() {
                                return Ok(());
                            }
                        }
                    }
                }
                events
                    .send(AdapterEvent::CursorUpdate {
                        key: CURSOR_KEY.into(),
                        value: sync.next_batch.clone(),
                    })
                    .map_err(|_| "Matrix 渠道已关闭".to_owned())?;
                since = Some(sync.next_batch);
                if !connected {
                    emit_connected(events, &user.user_id);
                    connected = true;
                }
                Ok::<(), String>(())
            }
            .await;

            if let Err(error) = result {
                connected = false;
                attempt = attempt.saturating_add(1);
                if events
                    .send(AdapterEvent::Status {
                        status: ImChannelStatus::Reconnecting,
                        error: Some(error),
                        bot_username: None,
                        reconnect_attempt: attempt,
                    })
                    .is_err()
                {
                    return;
                }
                tokio::time::sleep(ws::backoff_delay(attempt)).await;
            } else {
                attempt = 0;
            }
        }
    }

    async fn room_members(&self, room_id: &str, at: &str) -> Result<MemberCounts, String> {
        #[derive(Deserialize)]
        struct Members {
            chunk: Vec<Value>,
        }
        let response: Members = im_http_json(
            self.server
                .request_with_query(
                    Method::GET,
                    &["_matrix", "client", "v3", "rooms", room_id, "members"],
                    &[("at", at)],
                )
                .timeout(QUOTE_TIMEOUT),
        )
        .await?;
        let mut joined = 0;
        let mut invited = 0;
        for member in response.chunk {
            match member["content"]["membership"].as_str() {
                Some("join") => joined += 1,
                Some("invite") => invited += 1,
                _ => {}
            }
        }
        Ok(MemberCounts {
            joined: Some(joined),
            invited: Some(invited),
        })
    }

    async fn load_quote(&self, message: &mut ImInboundMessage, reply_id: &str) {
        if message.quoted_text.is_some() && message.quoted_sender.is_some() {
            return;
        }
        let quoted: Result<Value, String> = im_http_json(
            self.server
                .request(
                    Method::GET,
                    &[
                        "_matrix",
                        "client",
                        "v3",
                        "rooms",
                        &message.chat_id,
                        "event",
                        reply_id,
                    ],
                )
                .timeout(QUOTE_TIMEOUT),
        )
        .await;
        if let Ok(quoted) = quoted {
            if let Some(body) = quoted["content"]["body"].as_str() {
                let (body, _, _) = strip_reply_fallback(body);
                message.quoted_text = Some(body.to_owned());
            }
            if let Some(sender) = quoted["sender"].as_str() {
                message.quoted_sender = Some(sender.to_owned());
            }
        }
    }

    async fn send_event(
        &self,
        target: &ImOutboundTarget,
        mut content: Value,
    ) -> Result<(), String> {
        if target.is_group {
            if let Some(reply_id) = &target.reply_to_message_id {
                content["m.relates_to"] = json!({ "m.in_reply_to": { "event_id": reply_id } });
            }
        }
        let txn_id = Uuid::new_v4().simple().to_string();
        im_http_response(
            self.server
                .request(
                    Method::PUT,
                    &[
                        "_matrix",
                        "client",
                        "v3",
                        "rooms",
                        &target.chat_id,
                        "send",
                        "m.room.message",
                        &txn_id,
                    ],
                )
                .json(&content),
        )
        .await?;
        Ok(())
    }

    async fn typing(&self, target: &ImOutboundTarget, typing: bool) -> Result<(), String> {
        let user = self.identity().await?;
        let content = if typing {
            json!({ "typing": true, "timeout": 10000 })
        } else {
            json!({ "typing": false })
        };
        im_http_response(
            self.server
                .request(
                    Method::PUT,
                    &[
                        "_matrix",
                        "client",
                        "v3",
                        "rooms",
                        &target.chat_id,
                        "typing",
                        &user.user_id,
                    ],
                )
                .json(&content),
        )
        .await?;
        Ok(())
    }
}

fn strip_reply_fallback(body: &str) -> (&str, Option<String>, Option<String>) {
    let mut lines = body.split_inclusive('\n');
    let Some(first) = lines.next() else {
        return (body, None, None);
    };
    let mut consumed = first.len();
    let first = first.trim_end_matches(['\r', '\n']);
    let Some((sender, first_line)) = first
        .strip_prefix("> <")
        .and_then(|line| line.split_once("> "))
    else {
        return (body, None, None);
    };
    if !sender.starts_with('@') || !sender.contains(':') {
        return (body, None, None);
    }
    let mut quote = first_line.to_owned();
    for line in lines {
        consumed += line.len();
        let line = line.trim_end_matches(['\r', '\n']);
        if line.is_empty() {
            return (&body[consumed..], Some(quote), Some(sender.to_owned()));
        }
        let Some(line) = line.strip_prefix("> ") else {
            break;
        };
        quote.push('\n');
        quote.push_str(line);
    }
    (body, None, None)
}

fn mxc_parts(uri: &str) -> Option<(&str, &str)> {
    let (server, media_id) = uri.strip_prefix("mxc://")?.split_once('/')?;
    let safe_segment = |value: &str| {
        !value.is_empty() && value != "." && value != ".." && !value.contains(['/', '?', '#'])
    };
    (safe_segment(server) && safe_segment(media_id)).then_some((server, media_id))
}

fn parse_message<'a>(
    event: &'a Value,
    channel_id: &str,
    room_id: &str,
    is_group: bool,
    user: &User,
) -> Option<(ImInboundMessage, Option<&'a str>)> {
    let sender = event["sender"].as_str()?;
    if event["type"] != "m.room.message" || sender == user.user_id {
        return None;
    }
    let event_id = event["event_id"].as_str()?;
    let content = &event["content"];
    let msgtype = content["msgtype"].as_str()?;
    let raw = content["body"].as_str().unwrap_or_default();
    let pending_attachments = match msgtype {
        "m.text" | "m.notice" | "m.emote" => Vec::new(),
        "m.image" | "m.audio" | "m.file" | "m.video" => {
            let uri = content["url"].as_str();
            match uri.and_then(|uri| mxc_parts(uri).map(|(_, id)| (uri, id))) {
                Some((uri, id)) => vec![ImPendingAttachment {
                    file_name: content["filename"]
                        .as_str()
                        .filter(|name| !name.is_empty())
                        .or_else(|| (!raw.is_empty()).then_some(raw))
                        .unwrap_or(id)
                        .to_owned(),
                    mime_type: content["info"]["mimetype"].as_str().map(str::to_owned),
                    url_or_key: uri.to_owned(),
                    aes_key: None,
                    kind: msgtype.trim_start_matches("m.").to_owned(),
                    extra: Value::Null,
                }],
                None => Vec::new(),
            }
        }
        _ => return None,
    };
    let reply_id = content["m.relates_to"]["m.in_reply_to"]["event_id"]
        .as_str()
        .filter(|id| !id.is_empty());
    let (body, quoted_text, quoted_sender) = if reply_id.is_some() {
        strip_reply_fallback(raw)
    } else {
        (raw, None, None)
    };
    let mentions = &content["m.mentions"];
    let direct_mention = mentions["user_ids"]
        .as_array()
        .is_some_and(|ids| ids.iter().any(|id| id == &user.user_id))
        || body.contains(&user.user_id)
        || body.contains(user.local_mention());
    let is_at_all = mentions["room"].as_bool().unwrap_or(false) || body.contains("@room");
    if body.trim().is_empty() && pending_attachments.is_empty() && !(is_group && direct_mention) {
        return None;
    }
    Some((
        ImInboundMessage {
            channel_id: channel_id.to_owned(),
            platform: ImPlatform::Matrix,
            platform_message_id: event_id.to_owned(),
            chat_id: room_id.to_owned(),
            thread_key: room_id.to_owned(),
            thread_id: None,
            is_group,
            mentioned_bot: !is_group || direct_mention,
            is_at_all,
            quoted_text,
            quoted_sender,
            sender_id: sender.to_owned(),
            sender_name: None,
            text: body.trim().to_owned(),
            attachments: Vec::new(),
            pending_attachments,
            reply_token: None,
            action_payload: None,
        },
        reply_id,
    ))
}

impl ImOutboundClient for Matrix {
    fn platform(&self) -> ImPlatform {
        ImPlatform::Matrix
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
            for chunk in outbound_markdown_chunks(self.platform(), text) {
                self.send_event(target, json!({ "msgtype": "m.text", "body": chunk }))
                    .await?;
            }
            Ok(())
        })
    }

    fn send_typing<'a>(&'a self, target: &'a ImOutboundTarget) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            let _ = self.typing(target, true).await;
        })
    }

    fn stop_typing<'a>(&'a self, target: &'a ImOutboundTarget) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            let _ = self.typing(target, false).await;
        })
    }

    fn download_pending_attachment<'a>(
        &'a self,
        pending: &'a ImPendingAttachment,
        inbox_dir: &'a Path,
    ) -> BoxFuture<'a, Result<Option<ImInboundAttachment>, String>> {
        Box::pin(async move {
            let (server, media_id) =
                mxc_parts(&pending.url_or_key).ok_or("无效的 Matrix 媒体地址")?;
            let response = self
                .server
                .request(
                    Method::GET,
                    &[
                        "_matrix", "client", "v1", "media", "download", server, media_id,
                    ],
                )
                .send()
                .await
                .map_err(im_http_error)?;
            let response = match response.status() {
                StatusCode::NOT_FOUND
                | StatusCode::METHOD_NOT_ALLOWED
                | StatusCode::NOT_IMPLEMENTED => {
                    im_http_response(self.server.request(
                        Method::GET,
                        &["_matrix", "media", "v3", "download", server, media_id],
                    ))
                    .await?
                }
                status if status.is_success() => response,
                status => return Err(format!("Matrix 媒体下载失败 ({status})")),
            };
            let mut pending = pending.clone();
            if pending.mime_type.is_none() {
                pending.mime_type = response
                    .headers()
                    .get(header::CONTENT_TYPE)
                    .and_then(|value| value.to_str().ok())
                    .map(str::to_owned);
            }
            let bytes = read_response_bytes_limited(response, IM_MAX_ATTACHMENT_BYTES).await?;
            save_pending_attachment(&pending, inbox_dir, &bytes).await
        })
    }

    fn send_media_file<'a>(
        &'a self,
        target: &'a ImOutboundTarget,
        file_path: &'a Path,
        caption: Option<&'a str>,
    ) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            let bytes = read_local_media(file_path, IM_MAX_UPLOAD_BYTES).await?;
            let name = file_path
                .file_name()
                .ok_or("Matrix 附件缺少文件名")?
                .to_string_lossy();
            let mime = crate::chat::attachments::mime_type_for_attachment(&name);
            let upload: Value = im_http_json(
                self.server
                    .request_with_query(
                        Method::POST,
                        &["_matrix", "media", "v3", "upload"],
                        &[("filename", &name)],
                    )
                    .header(header::CONTENT_TYPE, mime)
                    .body(bytes),
            )
            .await?;
            let uri = upload["content_uri"]
                .as_str()
                .filter(|uri| mxc_parts(uri).is_some())
                .ok_or("Matrix 未返回有效的媒体地址")?;
            let msgtype = if mime.starts_with("image/") {
                "m.image"
            } else {
                "m.file"
            };
            let chunks = outbound_markdown_chunks(self.platform(), caption.unwrap_or_default());
            let mut chunks = chunks.iter();
            self.send_event(
                target,
                json!({
                    "msgtype": msgtype,
                    "body": chunks.next().map_or(name.as_ref(), String::as_str),
                    "filename": name,
                    "url": uri,
                    "info": { "mimetype": mime },
                }),
            )
            .await?;
            for chunk in chunks {
                self.send_event(target, json!({ "msgtype": "m.text", "body": chunk }))
                    .await?;
            }
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use axum::{
        body::to_bytes,
        extract::{Query, Request, State},
        http::HeaderMap,
        response::{IntoResponse, Response},
        routing::get,
        Json, Router,
    };

    use super::super::{mock_http, spawn_adapter, test_runtime_context};
    use super::*;

    const BOT: &str = "@bot:example.org";

    fn settings(url: &reqwest::Url) -> (ImPlatformOptions, ImChannelSecrets) {
        (
            ImPlatformOptions {
                server_url: Some(url.to_string()),
                ..Default::default()
            },
            ImChannelSecrets {
                bot_token: Some("test-token".into()),
                ..Default::default()
            },
        )
    }

    fn client(url: &reqwest::Url) -> Matrix {
        let (options, secrets) = settings(url);
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        Matrix {
            server: AuthenticatedServer::new(http, &options, &secrets, ImPlatform::Matrix).unwrap(),
            identity: OnceCell::new(),
        }
    }

    fn target(is_group: bool) -> ImOutboundTarget {
        ImOutboundTarget {
            chat_id: "!room/segment:example.org".into(),
            thread_id: None,
            is_group,
            reply_to_message_id: Some("$quoted".into()),
            reply_token: None,
        }
    }

    fn message(id: &str, sender: &str, content: Value) -> Value {
        json!({"type":"m.room.message","event_id":id,"sender":sender,"content":content})
    }

    async fn whoami(headers: HeaderMap) -> Response {
        match headers
            .get("authorization")
            .and_then(|value| value.to_str().ok())
        {
            Some("Bearer test-token") => Json(json!({ "user_id": BOT })).into_response(),
            _ => StatusCode::UNAUTHORIZED.into_response(),
        }
    }

    async fn next(events: &mut mpsc::UnboundedReceiver<AdapterEvent>) -> AdapterEvent {
        tokio::time::timeout(Duration::from_secs(5), events.recv())
            .await
            .unwrap()
            .unwrap()
    }

    #[tokio::test]
    async fn sync_skips_history_and_routes_live_messages_using_cached_counts_and_mentions() {
        let app = Router::new()
            .route("/_matrix/client/v3/account/whoami", get(whoami))
            .route("/_matrix/client/v3/sync", get(|headers: HeaderMap, Query(query): Query<HashMap<String, String>>| async move {
                assert_eq!(headers["authorization"], "Bearer test-token");
                match query.get("since").map(String::as_str) {
                    None => {
                        assert_eq!(query["timeout"], "0");
                        assert_eq!(serde_json::from_str::<Value>(&query["filter"]).unwrap()["room"]["timeline"]["limit"], 0);
                        Json(json!({"next_batch":"s+1","rooms":{"join":{
                            "!dm:example.org": {
                                "summary": {"m.joined_member_count":2,"m.invited_member_count":0},
                                "timeline": {"events": [message("$old", "@alice:example.org", json!({"msgtype":"m.text","body":"old"}))]}
                            },
                            "!group:example.org": {"summary":{"m.joined_member_count":2,"m.invited_member_count":1}}
                        }}}))
                    }
                    Some("s+1") => {
                        assert_eq!(query["timeout"], "30000");
                        Json(json!({"next_batch":"s2","rooms":{"join":{
                            "!dm:example.org": {"timeline":{"events":[
                                message("$dm", "@alice:example.org", json!({"msgtype":"m.text","body":"private"})),
                                message("$self", BOT, json!({"msgtype":"m.text","body":"echo"}))
                            ]}},
                            "!group:example.org": {"summary":{"m.joined_member_count":2},"timeline":{"events":[
                                message("$mention", "@alice:example.org", json!({"msgtype":"m.text","body":"hi","m.mentions":{"user_ids":[BOT],"room":true}})),
                                message("$all", "@alice:example.org", json!({"msgtype":"m.emote","body":"waves @room"})),
                                message("$fallback", "@alice:example.org", json!({
                                    "msgtype":"m.text","body":"> <@bob:example.org> first line\n> second line\n\nhello @bot",
                                    "m.relates_to":{"m.in_reply_to":{"event_id":"$fallback-quote"}}
                                })),
                                message("$lookup", "@alice:example.org", json!({
                                    "msgtype":"m.notice","body":"hello @bot:example.org",
                                    "m.relates_to":{"m.in_reply_to":{"event_id":"$lookup-quote"}}
                                }))
                            ]}}
                        }}}))
                    }
                    Some("s2") => std::future::pending().await,
                    _ => panic!("unexpected Matrix cursor"),
                }
            }))
            .route("/_matrix/client/v3/rooms/{room}/event/{event}", get(
                |axum::extract::Path((room, event)): axum::extract::Path<(String, String)>| async move {
                    assert_eq!((room.as_str(), event.as_str()), ("!group:example.org", "$lookup-quote"));
                    Json(json!({"sender":"@carol:example.org","content":{"body":"server quote"}}))
                }
            ));
        let url = mock_http(app).await;
        let (options, secrets) = settings(&url);
        let (tx, mut rx) = mpsc::unbounded_channel();
        let cancel = CancellationToken::new();
        let _outbound = spawn_adapter(
            test_runtime_context(ImPlatform::Matrix, options, secrets, Default::default()),
            tx,
            cancel.clone(),
        )
        .unwrap();
        assert!(
            matches!(next(&mut rx).await, AdapterEvent::CursorUpdate { key, value } if key == "matrix_since" && value == "s+1")
        );
        assert!(
            matches!(next(&mut rx).await, AdapterEvent::Status { status: ImChannelStatus::Connected, bot_username: Some(name), .. } if name == BOT)
        );
        let mut inbound = HashMap::new();
        loop {
            match next(&mut rx).await {
                AdapterEvent::Inbound(message) => {
                    inbound.insert(message.platform_message_id.clone(), message);
                }
                AdapterEvent::CursorUpdate { key, value } => {
                    assert_eq!((key.as_str(), value.as_str()), ("matrix_since", "s2"));
                    break;
                }
                event => panic!("unexpected Matrix event: {event:?}"),
            }
        }
        assert_eq!(inbound.len(), 5);
        assert!(!inbound["$dm"].is_group && inbound["$dm"].mentioned_bot);
        assert_eq!(inbound["$dm"].sender_id, "@alice:example.org");
        assert_eq!(inbound["$dm"].chat_id, "!dm:example.org");
        assert!(
            inbound["$mention"].is_group
                && inbound["$mention"].mentioned_bot
                && inbound["$mention"].is_at_all
        );
        assert!(inbound["$all"].is_at_all && !inbound["$all"].mentioned_bot);
        assert_eq!(inbound["$fallback"].text, "hello @bot");
        assert!(inbound["$fallback"].mentioned_bot);
        assert_eq!(
            inbound["$fallback"].quoted_text.as_deref(),
            Some("first line\nsecond line")
        );
        assert_eq!(
            inbound["$fallback"].quoted_sender.as_deref(),
            Some("@bob:example.org")
        );
        assert!(inbound["$lookup"].mentioned_bot);
        assert_eq!(
            inbound["$lookup"].quoted_text.as_deref(),
            Some("server quote")
        );
        assert_eq!(
            inbound["$lookup"].quoted_sender.as_deref(),
            Some("@carol:example.org")
        );
        cancel.cancel();
        assert!(tokio::time::timeout(Duration::from_secs(2), rx.recv())
            .await
            .unwrap()
            .is_none());
    }

    #[tokio::test]
    async fn resumed_sync_recovers_room_size_when_server_omits_unchanged_summary() {
        let app = Router::new()
            .route("/_matrix/client/v3/account/whoami", get(whoami))
            .route("/_matrix/client/v3/sync", get(|Query(query): Query<HashMap<String, String>>| async move {
                assert_eq!(query["timeout"], "30000");
                match query["since"].as_str() {
                    "saved" => Json(json!({"next_batch":"live","rooms":{"join":{
                        "!dm:example.org":{"timeline":{"events":[
                            message("$new", "@alice:example.org", json!({"msgtype":"m.text","body":"hello"}))
                        ]}}
                    }}})),
                    "live" => std::future::pending().await,
                    _ => panic!("unexpected Matrix cursor"),
                }
            }))
            .route("/_matrix/client/v3/rooms/!dm:example.org/members", get(
                |headers: HeaderMap, Query(query): Query<HashMap<String, String>>| async move {
                    assert_eq!(headers["authorization"], "Bearer test-token");
                    assert_eq!(query["at"], "live");
                    Json(json!({"chunk":[
                        {"state_key":BOT,"content":{"membership":"join"}},
                        {"state_key":"@alice:example.org","content":{"membership":"join"}},
                        {"state_key":"@bob:example.org","content":{"membership":"leave"}}
                    ]}))
                }
            ));
        let url = mock_http(app).await;
        let (options, secrets) = settings(&url);
        let mut ctx =
            test_runtime_context(ImPlatform::Matrix, options, secrets, Default::default());
        ctx.initial_cursor = Some("saved".into());
        let (tx, mut rx) = mpsc::unbounded_channel();
        let cancel = CancellationToken::new();
        let _outbound = spawn_adapter(ctx, tx, cancel.clone()).unwrap();
        assert!(matches!(
            next(&mut rx).await,
            AdapterEvent::Status {
                status: ImChannelStatus::Connected,
                ..
            }
        ));
        assert!(
            matches!(next(&mut rx).await, AdapterEvent::Inbound(message) if !message.is_group && message.platform_message_id == "$new")
        );
        assert!(
            matches!(next(&mut rx).await, AdapterEvent::CursorUpdate { value, .. } if value == "live")
        );
        cancel.cancel();
    }

    #[tokio::test]
    async fn http_whoami_text_and_typing_send_encoded_rooms_and_unique_transactions() {
        async fn put(
            State(tx): State<mpsc::UnboundedSender<(String, Value)>>,
            request: Request,
        ) -> StatusCode {
            assert_eq!(request.method(), Method::PUT);
            assert_eq!(request.headers()["authorization"], "Bearer test-token");
            let path = request.uri().path().to_owned();
            let body = to_bytes(request.into_body(), 32 * 1024).await.unwrap();
            tx.send((path, serde_json::from_slice(&body).unwrap()))
                .unwrap();
            StatusCode::OK
        }
        let (tx, mut requests) = mpsc::unbounded_channel();
        let mut url = mock_http(
            Router::new()
                .route("/relay/_matrix/client/v3/account/whoami", get(whoami))
                .fallback(put)
                .with_state(tx),
        )
        .await;
        url.set_path("/relay///");
        let client = client(&url);
        let (options, mut secrets) = settings(&url);
        let result = test_connection(&client.server.http, &secrets, &options).await;
        assert!(result.ok);
        assert_eq!(result.bot_username.as_deref(), Some(BOT));
        secrets.bot_token = Some("denied".into());
        let result = test_connection(&client.server.http, &secrets, &options).await;
        assert!(!result.ok && result.message.contains("401"));

        client
            .send_text(&target(true), &"界".repeat(3801))
            .await
            .unwrap();
        client.send_text(&target(false), "DM").await.unwrap();
        client.send_typing(&target(true)).await;
        client.stop_typing(&target(true)).await;
        let mut transactions = std::collections::HashSet::new();
        for (raw, group) in [
            ("界".repeat(3800), true),
            ("界".into(), true),
            ("DM".into(), false),
        ] {
            let (path, body) = requests.try_recv().unwrap();
            let (room, transaction) = path
                .strip_prefix("/relay/_matrix/client/v3/rooms/")
                .unwrap()
                .split_once("/send/m.room.message/")
                .unwrap();
            assert!(room.contains("%2F") && !room.contains('/'));
            assert!(Uuid::parse_str(transaction).is_ok());
            assert!(transactions.insert(transaction.to_owned()));
            let mut expected = json!({"msgtype":"m.text","body":raw});
            if group {
                expected["m.relates_to"] = json!({"m.in_reply_to":{"event_id":"$quoted"}});
            }
            assert_eq!(body, expected);
        }
        for expected in [
            json!({"typing":true,"timeout":10000}),
            json!({"typing":false}),
        ] {
            let (path, body) = requests.try_recv().unwrap();
            assert!(path.starts_with("/relay/_matrix/client/v3/rooms/"));
            assert!(path.ends_with("/typing/@bot:example.org"));
            assert_eq!(body, expected);
        }
        assert!(requests.try_recv().is_err());
    }

    #[tokio::test]
    async fn media_uses_authenticated_download_fallback_and_uploads_images() {
        async fn handle(request: Request) -> Response {
            assert_eq!(request.headers()["authorization"], "Bearer test-token");
            match (request.method(), request.uri().path()) {
                (&Method::GET, "/_matrix/client/v1/media/download/media.example.org/png1") => {
                    StatusCode::NOT_FOUND.into_response()
                }
                (&Method::GET, "/_matrix/media/v3/download/media.example.org/png1") => {
                    ([(header::CONTENT_TYPE, "image/png")], "png").into_response()
                }
                (&Method::POST, "/_matrix/media/v3/upload") => {
                    let query = request.uri().query().unwrap();
                    assert_eq!(query, "filename=picture+1.png");
                    assert_eq!(request.headers()["content-type"], "image/png");
                    assert_eq!(
                        to_bytes(request.into_body(), 4096).await.unwrap().as_ref(),
                        b"png"
                    );
                    Json(json!({"content_uri":"mxc://example.org/upload1"})).into_response()
                }
                (&Method::PUT, path) if path.contains("/send/m.room.message/") => {
                    let body = to_bytes(request.into_body(), 4096).await.unwrap();
                    assert_eq!(
                        serde_json::from_slice::<Value>(&body).unwrap(),
                        json!({
                            "msgtype":"m.image","body":"caption","filename":"picture 1.png",
                            "url":"mxc://example.org/upload1","info":{"mimetype":"image/png"},
                        })
                    );
                    Json(json!({"event_id":"$sent"})).into_response()
                }
                _ => StatusCode::BAD_REQUEST.into_response(),
            }
        }
        let url = mock_http(Router::new().fallback(handle)).await;
        let client = client(&url);
        let inbound = message(
            "$image",
            "@alice:example.org",
            json!({
                "msgtype":"m.image","body":"picture 1.png","url":"mxc://media.example.org/png1"
            }),
        );
        let user = User {
            user_id: BOT.into(),
        };
        let (message, _) =
            parse_message(&inbound, "channel", "!room:example.org", true, &user).unwrap();
        let pending = &message.pending_attachments[0];
        assert_eq!(pending.kind, "image");
        let inbox = tempfile::tempdir().unwrap();
        let downloaded = client
            .download_pending_attachment(pending, inbox.path())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(downloaded.file_name, "picture 1.png");
        assert_eq!(downloaded.mime_type.as_deref(), Some("image/png"));
        assert_eq!(std::fs::read(downloaded.local_path).unwrap(), b"png");
        let upload = inbox.path().join("picture 1.png");
        std::fs::write(&upload, b"png").unwrap();
        client
            .send_media_file(&target(false), &upload, Some("caption"))
            .await
            .unwrap();
    }
}
