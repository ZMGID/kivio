//! Telegram Bot API adapter (HTTP Long Polling + `sendMessageDraft` native streaming +
//! inline approval buttons + inbound/outbound media, reusing Kivio's outbound proxy).

use std::path::Path;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use reqwest::{RequestBuilder, StatusCode};
use serde_json::{json, Value};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use super::{
    read_local_media, read_response_bytes_limited, save_inbox_media, ws::backoff_delay,
    AdapterEvent, BoxFuture, ChannelRuntimeContext, ImOutboundClient, StreamHandle,
    IM_MAX_ATTACHMENT_BYTES, IM_MAX_UPLOAD_BYTES,
};
use crate::im::format::{
    flatten_markdown_tables, markdown_to_telegram_html, split_markdown_chunks,
};
use crate::im::types::{
    ImApprovalAction, ImChannelSecrets, ImChannelStatus, ImInboundAttachment, ImInboundMessage,
    ImOutboundTarget, ImPendingAttachment, ImPlatform, ImTestResult,
};

const TG_API_BASE: &str = "https://api.telegram.org";
const OFFSET_KEY: &str = "tg_offset";
static NEXT_DRAFT_ID: AtomicI64 = AtomicI64::new(1);

struct TelegramError {
    status: Option<StatusCode>,
    code: Option<i64>,
    description: String,
    retry_after: Option<u64>,
}

impl TelegramError {
    fn from_response(status: StatusCode, data: &Value) -> Self {
        Self {
            status: Some(status),
            code: data["error_code"].as_i64(),
            description: data["description"]
                .as_str()
                .unwrap_or("unknown error")
                .into(),
            retry_after: data["parameters"]["retry_after"].as_u64(),
        }
    }

    fn is_bad_request(&self) -> bool {
        self.status
            .is_some_and(|status| status == StatusCode::BAD_REQUEST || status.is_success())
            && self.code.unwrap_or(400) == 400
    }

    fn rejects_html(&self) -> bool {
        self.is_bad_request()
            && self
                .description
                .to_ascii_lowercase()
                .contains("parse entities")
    }

    fn draft_unsupported(&self) -> bool {
        let desc = self.description.to_ascii_lowercase();
        self.code == Some(404)
            || (self.is_bad_request()
                && [
                    "method not found",
                    "not supported",
                    "not available",
                    "not allowed",
                    "private chat",
                ]
                .iter()
                .any(|reason| desc.contains(reason)))
    }

    fn retry_delay(&self) -> Option<Duration> {
        if self.status == Some(StatusCode::TOO_MANY_REQUESTS) || self.code == Some(429) {
            return self
                .retry_after
                .map(|seconds| Duration::from_secs(seconds.min(10)));
        }
        None
    }
}

impl std::fmt::Display for TelegramError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if let Some(status) = self.status {
            write!(f, "{status}: ")?;
        }
        f.write_str(&self.description)
    }
}

struct TelegramOutbound {
    http: reqwest::Client,
    api_base: String,
    token: String,
}

impl TelegramOutbound {
    fn endpoint(&self, method: &str) -> String {
        format!("{}/bot{}/{method}", self.api_base, self.token)
    }

    async fn call(&self, request: impl Fn() -> RequestBuilder) -> Result<Value, TelegramError> {
        let mut retried = false;
        loop {
            let resp = request().send().await.map_err(|err| TelegramError {
                status: None,
                code: None,
                description: err.without_url().to_string(),
                retry_after: None,
            })?;
            let status = resp.status();
            let data: Value = resp.json().await.map_err(|err| TelegramError {
                status: Some(status),
                code: None,
                description: format!("解析响应失败: {}", err.without_url()),
                retry_after: None,
            })?;
            if status.is_success() && data["ok"].as_bool() == Some(true) {
                return Ok(data["result"].clone());
            }
            let err = TelegramError::from_response(status, &data);
            if !retried {
                if let Some(delay) = err.retry_delay() {
                    retried = true;
                    tokio::time::sleep(delay).await;
                    continue;
                }
            }
            return Err(err);
        }
    }

    async fn call_api(&self, method: &str, body: &Value) -> Result<Value, TelegramError> {
        self.call(|| {
            self.http
                .post(self.endpoint(method))
                .timeout(Duration::from_secs(30))
                .json(body)
        })
        .await
    }

    async fn call_json(&self, method: &str, body: &Value) -> Result<Value, String> {
        self.call_api(method, body)
            .await
            .map_err(|err| format!("Telegram {method} 失败: {err}"))
    }

    async fn call_text(
        &self,
        method: &str,
        mut payload: Value,
        text: &str,
    ) -> Result<Value, TelegramError> {
        payload["text"] = json!(markdown_to_telegram_html(text));
        payload["parse_mode"] = json!("HTML");
        match self.call_api(method, &payload).await {
            Err(err) if prepare_plain_text_retry(&err, &mut payload, text) => {
                self.call_api(method, &payload).await
            }
            result => result,
        }
    }

    async fn send_single_chunk(
        &self,
        target: &ImOutboundTarget,
        chunk: &str,
        reply_markup: Option<Value>,
    ) -> Result<String, String> {
        let payload = send_message_payload(target, reply_markup);
        let res = self
            .call_text("sendMessage", payload, chunk)
            .await
            .map_err(|err| format!("Telegram sendMessage 失败: {err}"))?;
        res["message_id"]
            .as_i64()
            .map(|id| id.to_string())
            .ok_or_else(|| "Telegram sendMessage 响应缺少 message_id".into())
    }

    async fn send_draft(
        &self,
        target: &ImOutboundTarget,
        draft_id: i64,
        text: &str,
    ) -> Result<(), TelegramError> {
        let mut payload = json!({ "chat_id": target.chat_id, "draft_id": draft_id });
        add_thread_id(&mut payload, target);
        self.call_text("sendMessageDraft", payload, text)
            .await
            .map(|_| ())
    }

    async fn edit_message(
        &self,
        target: &ImOutboundTarget,
        message_id: &str,
        text: &str,
    ) -> Result<(), String> {
        let message_id = message_id.parse::<i64>().map_err(|err| err.to_string())?;
        let payload = json!({
            "chat_id": target.chat_id,
            "message_id": message_id,
            "disable_web_page_preview": true,
        });
        match self.call_text("editMessageText", payload, text).await {
            Ok(_) => Ok(()),
            Err(err)
                if err.is_bad_request() && err.description.contains("message is not modified") =>
            {
                Ok(())
            }
            Err(err) => Err(format!("Telegram editMessageText 失败: {err}")),
        }
    }
}

fn prepare_plain_text_retry(err: &TelegramError, payload: &mut Value, text: &str) -> bool {
    if !err.rejects_html() {
        return false;
    }
    payload["text"] = json!(text);
    payload.as_object_mut().unwrap().remove("parse_mode");
    true
}

fn telegram_markdown_chunks(text: &str) -> impl Iterator<Item = String> {
    split_markdown_chunks(
        &flatten_markdown_tables(text),
        ImPlatform::Telegram.max_text_chars(),
    )
    .into_iter()
}

fn telegram_preview(text: &str) -> String {
    flatten_markdown_tables(text).chars().take(3800).collect()
}

fn target_thread_id(target: &ImOutboundTarget) -> Option<i64> {
    target
        .thread_id
        .as_deref()
        .and_then(|id| id.parse().ok())
        .or_else(|| {
            // The router forwards reply_token, including for commands and pairing replies.
            let (_, topic) = target
                .reply_token
                .as_deref()?
                .strip_prefix("tg:")?
                .split_once(':')?;
            topic.parse().ok()
        })
}

fn add_thread_id(payload: &mut Value, target: &ImOutboundTarget) {
    if let Some(thread_id) = target_thread_id(target) {
        payload["message_thread_id"] = json!(thread_id);
    }
}

fn send_message_payload(target: &ImOutboundTarget, reply_markup: Option<Value>) -> Value {
    let mut payload = json!({
        "chat_id": target.chat_id,
        "disable_web_page_preview": true,
    });
    add_thread_id(&mut payload, target);
    if let Some(reply_id) = target
        .reply_to_message_id
        .as_deref()
        .and_then(|id| id.parse::<i64>().ok())
    {
        payload["reply_parameters"] = json!({
            "message_id": reply_id,
            "allow_sending_without_reply": true,
        });
    }
    if let Some(markup) = reply_markup {
        payload["reply_markup"] = markup;
    }
    payload
}

impl ImOutboundClient for TelegramOutbound {
    fn platform(&self) -> ImPlatform {
        ImPlatform::Telegram
    }

    fn send_text<'a>(
        &'a self,
        target: &'a ImOutboundTarget,
        text: &'a str,
    ) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            for chunk in telegram_markdown_chunks(text) {
                self.send_single_chunk(target, &chunk, None).await?;
            }
            Ok(())
        })
    }

    fn send_typing<'a>(&'a self, target: &'a ImOutboundTarget) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            let mut payload = json!({ "chat_id": target.chat_id, "action": "typing" });
            add_thread_id(&mut payload, target);
            let _ = self.call_json("sendChatAction", &payload).await;
        })
    }

    fn send_reaction<'a>(
        &'a self,
        target: &'a ImOutboundTarget,
        emoji: &'a str,
    ) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            let Some(message_id) = target
                .reply_to_message_id
                .as_deref()
                .and_then(|id| id.parse::<i64>().ok())
            else {
                return;
            };
            let _ = self
                .http
                .post(self.endpoint("setMessageReaction"))
                .timeout(Duration::from_secs(5))
                .json(&json!({
                    "chat_id": target.chat_id,
                    "message_id": message_id,
                    "reaction": [{"type": "emoji", "emoji": emoji}],
                }))
                .send()
                .await;
        })
    }

    fn download_pending_attachment<'a>(
        &'a self,
        pending: &'a ImPendingAttachment,
        inbox_dir: &'a Path,
    ) -> BoxFuture<'a, Result<Option<ImInboundAttachment>, String>> {
        Box::pin(async move {
            let info = self
                .call_json("getFile", &json!({ "file_id": pending.url_or_key }))
                .await?;
            let file_path = info["file_path"]
                .as_str()
                .ok_or("Telegram 响应缺少 file_path")?;
            let url = format!("{TG_API_BASE}/file/bot{}/{file_path}", self.token);
            let resp = self
                .http
                .get(url)
                .timeout(Duration::from_secs(30))
                .send()
                .await
                .and_then(reqwest::Response::error_for_status)
                .map_err(|err| format!("Telegram 下载附件失败: {}", err.without_url()))?;
            let bytes = read_response_bytes_limited(resp, IM_MAX_ATTACHMENT_BYTES)
                .await
                .map_err(|err| err.replace(&self.token, "[redacted]"))?;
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
            let preview = telegram_preview(initial_text);
            if preview.trim().is_empty() {
                return Ok(None);
            }
            let draft_id = NEXT_DRAFT_ID.fetch_add(1, Ordering::Relaxed);
            // Telegram supports drafts in private chats.
            if !target.is_group {
                match self.send_draft(target, draft_id, &preview).await {
                    Ok(()) => {
                        return Ok(Some(StreamHandle {
                            platform_id: String::new(),
                            draft_id,
                            used_fallback_message: false,
                        }))
                    }
                    Err(err) if err.draft_unsupported() => {}
                    Err(err) => return Err(format!("Telegram sendMessageDraft 失败: {err}")),
                }
            }
            let msg_id = self.send_single_chunk(target, &preview, None).await?;
            Ok(Some(StreamHandle {
                platform_id: msg_id,
                draft_id,
                used_fallback_message: true,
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
            let preview = telegram_preview(full_text);
            if preview.trim().is_empty() {
                return Ok(());
            }
            if handle.used_fallback_message {
                return self
                    .edit_message(target, &handle.platform_id, &preview)
                    .await;
            }
            match self.send_draft(target, handle.draft_id, &preview).await {
                Ok(()) => Ok(()),
                Err(err) if err.draft_unsupported() => {
                    handle.platform_id = self.send_single_chunk(target, &preview, None).await?;
                    handle.used_fallback_message = true;
                    Ok(())
                }
                Err(err) => Err(format!("Telegram sendMessageDraft 失败: {err}")),
            }
        })
    }

    fn finish_stream<'a>(
        &'a self,
        target: &'a ImOutboundTarget,
        handle: StreamHandle,
        final_text: &'a str,
    ) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            let mut chunks = telegram_markdown_chunks(final_text);
            // Drafts are ephemeral, so send all final chunks as messages for native drafts.
            if handle.used_fallback_message {
                if let Some(first) = chunks.next() {
                    self.edit_message(target, &handle.platform_id, &first)
                        .await?;
                }
            }
            for chunk in chunks {
                self.send_single_chunk(target, &chunk, None).await?;
            }
            Ok(())
        })
    }

    fn send_approval_prompt<'a>(
        &'a self,
        target: &'a ImOutboundTarget,
        text: &'a str,
        actions: &'a [ImApprovalAction],
    ) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            let buttons: Vec<Value> = actions
                .iter()
                .map(|a| {
                    json!({
                        "text": a.label,
                        "callback_data": a.payload,
                    })
                })
                .collect();
            let mut markup = Some(json!({
                "inline_keyboard": [buttons],
            }));
            let mut chunks = telegram_markdown_chunks(text).peekable();
            while let Some(chunk) = chunks.next() {
                let reply_markup = if chunks.peek().is_none() {
                    markup.take()
                } else {
                    None
                };
                self.send_single_chunk(target, &chunk, reply_markup).await?;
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
            let file_name = file_path
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("attachment.bin")
                .to_string();
            let ext = file_path
                .extension()
                .and_then(|s| s.to_str())
                .unwrap_or("")
                .to_ascii_lowercase();
            let is_photo = matches!(ext.as_str(), "png" | "jpg" | "jpeg" | "webp" | "gif");
            let max_bytes = if is_photo {
                IM_MAX_UPLOAD_BYTES
            } else {
                IM_MAX_ATTACHMENT_BYTES
            };
            let bytes = read_local_media(file_path, max_bytes).await?;
            let (method, field) = if is_photo {
                ("sendPhoto", "photo")
            } else {
                ("sendDocument", "document")
            };
            let caption = caption
                .map(str::trim)
                .filter(|cap| !cap.is_empty())
                .map(|cap| cap.chars().take(900).collect::<String>());
            let thread_id = target_thread_id(target).map(|id| id.to_string());
            self.call(|| {
                let mut form = reqwest::multipart::Form::new()
                    .text("chat_id", target.chat_id.clone())
                    .part(
                        field,
                        reqwest::multipart::Part::bytes(bytes.clone()).file_name(file_name.clone()),
                    );
                if let Some(id) = &thread_id {
                    form = form.text("message_thread_id", id.clone());
                }
                if let Some(cap) = &caption {
                    form = form.text("caption", cap.clone());
                }
                self.http
                    .post(self.endpoint(method))
                    .timeout(Duration::from_secs(45))
                    .multipart(form)
            })
            .await
            .map_err(|err| format!("Telegram {method} 发送失败: {err}"))?;
            Ok(())
        })
    }
}

pub async fn test_connection(http: &reqwest::Client, secrets: &ImChannelSecrets) -> ImTestResult {
    let token = secrets
        .bot_token
        .as_deref()
        .unwrap_or("")
        .trim()
        .to_string();
    let client = TelegramOutbound {
        http: http.clone(),
        api_base: TG_API_BASE.into(),
        token,
    };
    match client.call_json("getMe", &json!({})).await {
        Ok(res) => {
            let username = res
                .get("username")
                .and_then(Value::as_str)
                .map(|u| format!("@{u}"));
            let first = res
                .get("first_name")
                .and_then(Value::as_str)
                .unwrap_or("Bot");
            ImTestResult {
                ok: true,
                message: format!(
                    "连接成功：{first} {}",
                    username.as_deref().unwrap_or_default()
                ),
                bot_username: username,
            }
        }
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
    let token = ctx
        .secrets
        .bot_token
        .as_deref()
        .unwrap_or("")
        .trim()
        .to_string();
    let outbound = Arc::new(TelegramOutbound {
        http: ctx.http.clone(),
        api_base: TG_API_BASE.into(),
        token: token.clone(),
    });
    let channel_id = ctx.config.id.clone();
    let runner_out = Arc::clone(&outbound);

    tauri::async_runtime::spawn(async move {
        let mut attempt = 0u32;
        let mut offset = initial_offset(ctx.initial_cursor.as_deref());
        let mut bot_username: Option<String> = None;

        // First verify `getMe` and fetch `@username` for group mention detection.
        loop {
            if cancel.is_cancelled() {
                return;
            }
            let _ = events_tx.send(AdapterEvent::Status {
                status: if attempt == 0 {
                    ImChannelStatus::Connecting
                } else {
                    ImChannelStatus::Reconnecting
                },
                error: None,
                bot_username: bot_username.clone(),
                reconnect_attempt: attempt,
            });
            let Some(me_result) = cancel
                .run_until_cancelled(runner_out.call_json("getMe", &json!({})))
                .await
            else {
                return;
            };
            match me_result {
                Ok(me) => {
                    bot_username = me
                        .get("username")
                        .and_then(Value::as_str)
                        .map(|u| u.to_string());
                    attempt = 0;
                    // Drain stale webhook if previously configured, so long-polling works reliably.
                    if cancel
                        .run_until_cancelled(
                            runner_out.call_json(
                                "deleteWebhook",
                                &json!({ "drop_pending_updates": false }),
                            ),
                        )
                        .await
                        .is_none()
                    {
                        return;
                    }
                    let _ = events_tx.send(AdapterEvent::Status {
                        status: ImChannelStatus::Connected,
                        error: None,
                        bot_username: bot_username.as_ref().map(|u| format!("@{u}")),
                        reconnect_attempt: 0,
                    });
                    break;
                }
                Err(err) => {
                    attempt = attempt.saturating_add(1);
                    let _ = events_tx.send(AdapterEvent::Status {
                        status: ImChannelStatus::Reconnecting,
                        error: Some(err),
                        bot_username: None,
                        reconnect_attempt: attempt,
                    });
                    tokio::select! {
                        _ = cancel.cancelled() => return,
                        _ = tokio::time::sleep(backoff_delay(attempt)) => {}
                    }
                }
            }
        }

        // Long-polling loop.
        loop {
            if cancel.is_cancelled() {
                break;
            }
            let body = json!({
                "offset": offset,
                "timeout": 25,
                "allowed_updates": ["message", "callback_query"],
            });
            let poll_fut = runner_out
                .http
                .post(runner_out.endpoint("getUpdates"))
                .timeout(Duration::from_secs(35))
                .json(&body)
                .send();
            let resp = tokio::select! {
                _ = cancel.cancelled() => break,
                res = poll_fut => res,
            };
            match resp {
                Ok(r) => match r.json::<Value>().await {
                    Ok(data) if data.get("ok").and_then(Value::as_bool).unwrap_or(false) => {
                        if attempt > 0 {
                            attempt = 0;
                            let _ = events_tx.send(AdapterEvent::Status {
                                status: ImChannelStatus::Connected,
                                error: None,
                                bot_username: bot_username.as_ref().map(|u| format!("@{u}")),
                                reconnect_attempt: 0,
                            });
                        }
                        if let Some(updates) = data.get("result").and_then(Value::as_array) {
                            let previous_offset = offset;
                            for upd in updates {
                                if let Some(uid) = upd["update_id"].as_i64() {
                                    offset = offset.max(uid.saturating_add(1));
                                }
                                if let Some(callback_id) = upd["callback_query"]["id"].as_str() {
                                    let client = Arc::clone(&runner_out);
                                    let cancel = cancel.clone();
                                    let body = json!({ "callback_query_id": callback_id, "text": "已收到操作" });
                                    tauri::async_runtime::spawn(async move {
                                        let _ = cancel
                                            .run_until_cancelled(
                                                client.call_json("answerCallbackQuery", &body),
                                            )
                                            .await;
                                    });
                                }
                                if let Some(inbound) =
                                    parse_telegram_update(&channel_id, upd, bot_username.as_deref())
                                {
                                    let _ = events_tx.send(AdapterEvent::Inbound(inbound));
                                }
                            }
                            if offset > previous_offset {
                                let _ = events_tx.send(AdapterEvent::CursorUpdate {
                                    key: OFFSET_KEY.into(),
                                    value: offset.to_string(),
                                });
                            }
                        }
                    }
                    Ok(data) => {
                        let desc = data
                            .get("description")
                            .and_then(Value::as_str)
                            .unwrap_or("Telegram getUpdates 返回错误")
                            .to_string();
                        attempt = attempt.saturating_add(1);
                        let _ = events_tx.send(AdapterEvent::Status {
                            status: ImChannelStatus::Reconnecting,
                            error: Some(desc),
                            bot_username: bot_username.as_ref().map(|u| format!("@{u}")),
                            reconnect_attempt: attempt,
                        });
                        tokio::select! {
                            _ = cancel.cancelled() => break,
                            _ = tokio::time::sleep(backoff_delay(attempt)) => {}
                        }
                    }
                    Err(e) => {
                        attempt = attempt.saturating_add(1);
                        let _ = events_tx.send(AdapterEvent::Status {
                            status: ImChannelStatus::Reconnecting,
                            error: Some(format!("解析 Telegram 更新失败: {}", e.without_url())),
                            bot_username: bot_username.as_ref().map(|u| format!("@{u}")),
                            reconnect_attempt: attempt,
                        });
                        tokio::select! {
                            _ = cancel.cancelled() => break,
                            _ = tokio::time::sleep(backoff_delay(attempt)) => {}
                        }
                    }
                },
                Err(e) => {
                    attempt = attempt.saturating_add(1);
                    let _ = events_tx.send(AdapterEvent::Status {
                        status: ImChannelStatus::Reconnecting,
                        error: Some(format!("Telegram 长轮询网络异常: {}", e.without_url())),
                        bot_username: bot_username.as_ref().map(|u| format!("@{u}")),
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
            bot_username: bot_username.as_ref().map(|u| format!("@{u}")),
            reconnect_attempt: 0,
        });
    });

    outbound
}

fn initial_offset(cursor: Option<&str>) -> i64 {
    cursor
        .and_then(|value| value.trim().parse().ok())
        .unwrap_or(0)
}

fn telegram_thread(chat_id: &str, msg: &Value) -> (String, Option<String>) {
    let message_id = msg["message_id"].as_i64();
    match msg["message_thread_id"].as_i64() {
        Some(topic_id) => (
            format!("tg:{chat_id}:{topic_id}"),
            message_id.map(|id| format!("tg:{id}:{topic_id}")),
        ),
        None => (format!("tg:{chat_id}"), message_id.map(|id| id.to_string())),
    }
}

fn parse_telegram_update(
    channel_id: &str,
    upd: &Value,
    bot_username: Option<&str>,
) -> Option<ImInboundMessage> {
    // 1. Inline keyboard button callback (used for tool approval buttons).
    if let Some(cb) = upd.get("callback_query") {
        let cb_id = cb.get("id").and_then(Value::as_str)?;
        let from = cb.get("from")?;
        let sender_id = from.get("id").and_then(Value::as_i64)?.to_string();
        let sender_name = format_tg_user_name(from);
        let msg = cb.get("message")?;
        let chat = msg.get("chat")?;
        let chat_id = chat.get("id").and_then(Value::as_i64)?.to_string();
        let chat_type = chat
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or("private");
        let is_group = chat_type != "private";
        let data = cb.get("data").and_then(Value::as_str)?.to_string();
        let (thread_key, reply_token) = telegram_thread(&chat_id, msg);
        return Some(ImInboundMessage {
            pending_attachments: Vec::new(),
            channel_id: channel_id.to_string(),
            platform: ImPlatform::Telegram,
            platform_message_id: format!("cb_{cb_id}"),
            chat_id,
            thread_key,
            thread_id: msg["message_thread_id"].as_i64().map(|id| id.to_string()),
            is_group,
            mentioned_bot: true,
            is_at_all: false,
            quoted_text: None,
            quoted_sender: None,
            sender_id,
            sender_name,
            text: String::new(),
            attachments: Vec::new(),
            reply_token,
            action_payload: Some(data),
        });
    }

    // 2. Regular incoming message.
    let msg = upd.get("message")?;
    let from = msg.get("from")?;
    if from.get("is_bot").and_then(Value::as_bool).unwrap_or(false) {
        return None;
    }
    let sender_id = from.get("id").and_then(Value::as_i64)?.to_string();
    let sender_name = format_tg_user_name(from);
    let chat = msg.get("chat")?;
    let chat_id = chat.get("id").and_then(Value::as_i64)?.to_string();
    let chat_type = chat
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or("private");
    let is_group = chat_type != "private";
    let msg_id = msg.get("message_id").and_then(Value::as_i64)?.to_string();
    let (thread_key, reply_token) = telegram_thread(&chat_id, msg);

    let raw_text = msg
        .get("text")
        .or_else(|| msg.get("caption"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let reply = &msg["reply_to_message"];
    let quoted_text = [reply["text"].as_str(), reply["caption"].as_str()]
        .into_iter()
        .flatten()
        .map(str::trim)
        .find(|text| !text.is_empty())
        .map(|text| text.chars().take(1200).collect());
    let quoted_sender = format_tg_user_name(&reply["from"])
        .or_else(|| reply["from"]["id"].as_i64().map(|id| id.to_string()));
    let (cleaned_text, direct_mention) = strip_telegram_bot_mentions(raw_text, bot_username);
    // Replying directly to a bot message in a group also counts as addressing the bot.
    let reply_to_bot = reply["from"]["username"]
        .as_str()
        .zip(bot_username)
        .is_some_and(|(sender, bot)| sender.eq_ignore_ascii_case(bot));
    let mentioned_bot = !is_group || direct_mention || reply_to_bot;

    let photos = msg["photo"].as_array().and_then(|photos| photos.last());
    let pending_attachments = [
        (
            "photo",
            photos,
            format!("tg_photo_{msg_id}.jpg"),
            Some("image/jpeg"),
        ),
        ("document", msg.get("document"), "document.bin".into(), None),
        (
            "voice",
            msg.get("voice"),
            format!("tg_voice_{msg_id}.ogg"),
            Some("audio/ogg"),
        ),
        (
            "audio",
            msg.get("audio"),
            format!("tg_audio_{msg_id}.mp3"),
            None,
        ),
    ]
    .into_iter()
    .filter_map(|(kind, file, default_name, default_mime)| {
        let file = file?;
        let file_id = file["file_id"].as_str().filter(|id| !id.is_empty())?;
        Some(ImPendingAttachment {
            url_or_key: file_id.into(),
            file_name: file["file_name"]
                .as_str()
                .map(str::to_owned)
                .unwrap_or(default_name),
            mime_type: file["mime_type"]
                .as_str()
                .or(default_mime)
                .map(str::to_owned),
            kind: kind.into(),
            aes_key: None,
            extra: Value::Null,
        })
    })
    .collect::<Vec<_>>();

    if cleaned_text.is_empty() && pending_attachments.is_empty() && !(is_group && direct_mention) {
        return None;
    }

    Some(ImInboundMessage {
        pending_attachments,
        channel_id: channel_id.to_string(),
        platform: ImPlatform::Telegram,
        platform_message_id: msg_id,
        chat_id,
        thread_key,
        thread_id: msg["message_thread_id"].as_i64().map(|id| id.to_string()),
        is_group,
        mentioned_bot,
        is_at_all: false,
        quoted_text,
        quoted_sender,
        sender_id,
        sender_name,
        text: cleaned_text,
        attachments: Vec::new(),
        reply_token,
        action_payload: None,
    })
}

fn strip_telegram_bot_mentions(text: &str, bot_username: Option<&str>) -> (String, bool) {
    let Some(bot_username) = bot_username.filter(|name| !name.is_empty()) else {
        return (text.trim().to_owned(), false);
    };
    let mut cleaned = String::new();
    let mut cursor = 0;
    for (index, _) in text.match_indices('@') {
        let name_start = index + 1;
        let name_len = text[name_start..]
            .bytes()
            .take_while(|byte| byte.is_ascii_alphanumeric() || *byte == b'_')
            .count();
        if text[name_start..name_start + name_len].eq_ignore_ascii_case(bot_username) {
            cleaned.push_str(&text[cursor..index]);
            cursor = name_start + name_len;
        }
    }
    cleaned.push_str(&text[cursor..]);
    (cleaned.trim().to_owned(), cursor != 0)
}

fn format_tg_user_name(from: &Value) -> Option<String> {
    let first = from.get("first_name").and_then(Value::as_str).unwrap_or("");
    let last = from.get("last_name").and_then(Value::as_str).unwrap_or("");
    let full = format!("{first} {last}").trim().to_string();
    if !full.is_empty() {
        return Some(full);
    }
    from.get("username")
        .and_then(Value::as_str)
        .map(|u| format!("@{u}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn outbound_html_uses_table_rows_that_fit_within_the_chunk_limit() {
        let long_divider = "-".repeat(ImPlatform::Telegram.max_text_chars());
        let table = format!(
            "| Name | Status | Owner | ETA |\n| {long_divider} | --- | --- | --- |\n| **Build** | Green | Lin | Today |"
        );
        let html: Vec<_> = telegram_markdown_chunks(&table)
            .map(|chunk| markdown_to_telegram_html(&chunk))
            .collect();
        assert_eq!(
            html,
            ["• <b>Build</b>\n  Status: Green\n  Owner: Lin\n  ETA: Today"]
        );
    }

    #[test]
    fn restart_resumes_the_saved_update_offset() {
        for (stored, expected) in [
            (None, 0),
            (Some(""), 0),
            (Some("invalid"), 0),
            (Some("  598001\n"), 598001),
        ] {
            assert_eq!(initial_offset(stored), expected);
        }
    }

    fn forum_message() -> Value {
        json!({
            "message_id": 23,
            "message_thread_id": 42,
            "chat": { "id": -100555, "type": "supergroup" },
            "from": { "id": 7 },
            "text": "Hello",
        })
    }

    fn routed_target(message: ImInboundMessage) -> ImOutboundTarget {
        ImOutboundTarget {
            chat_id: message.chat_id,
            thread_id: None,
            is_group: message.is_group,
            reply_to_message_id: Some(message.platform_message_id),
            reply_token: message.reply_token,
        }
    }

    #[test]
    fn extracts_inline_replies_and_delivers_empty_bot_mentions() {
        let mut update = json!({"message": forum_message()});
        update["message"]["text"] = json!("  @KiViO_Bot ");
        update["message"]["reply_to_message"] = json!({
            "text": "上次的决定",
            "from": {"id": 99, "first_name": "小王", "username": "wang"}
        });
        let message = parse_telegram_update("telegram", &update, Some("kivio_bot")).unwrap();
        assert!(message.is_group && message.mentioned_bot);
        assert!(message.text.is_empty());
        assert_eq!(message.quoted_text.as_deref(), Some("上次的决定"));
        assert_eq!(message.quoted_sender.as_deref(), Some("小王"));

        update["message"]["text"] = json!("@kivio_bot_help 继续");
        update["message"]["reply_to_message"] = json!({
            "caption": "图".repeat(1201), "from": {"username": "wang"},
        });
        let message = parse_telegram_update("telegram", &update, Some("kivio_bot")).unwrap();
        assert!(!message.mentioned_bot);
        assert_eq!(message.text, "@kivio_bot_help 继续");
        assert_eq!(message.quoted_text.unwrap(), "图".repeat(1200));
        assert_eq!(message.quoted_sender.as_deref(), Some("@wang"));
    }

    #[tokio::test]
    async fn sends_reaction_to_the_inbound_message_id() {
        use axum::{routing::post, Json, Router};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let api_base = format!("http://{}", listener.local_addr().unwrap());
        let (requests, mut received) = tokio::sync::mpsc::unbounded_channel();
        let app = Router::new().route(
            "/botmock-token/setMessageReaction",
            post(move |Json(body): Json<Value>| async move {
                requests.send(body).unwrap();
                axum::http::StatusCode::BAD_REQUEST
            }),
        );
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let client = TelegramOutbound {
            http: reqwest::Client::builder().no_proxy().build().unwrap(),
            api_base,
            token: "mock-token".into(),
        };
        let update = json!({"message": forum_message()});
        let mut target = routed_target(parse_telegram_update("telegram", &update, None).unwrap());
        client.send_reaction(&target, "👍").await;
        assert_eq!(
            received.try_recv().unwrap(),
            json!({"chat_id": "-100555", "message_id": 23, "reaction": [{"type": "emoji", "emoji": "👍"}]})
        );
        target.reply_to_message_id = Some("invalid".into());
        client.send_reaction(&target, "👍").await;
        assert!(received.try_recv().is_err());
        server.abort();
    }

    #[test]
    fn entity_error_retries_plain_text_with_topic_reply_and_keyboard_intact() {
        let update = json!({ "message": forum_message() });
        let inbound = parse_telegram_update("channel", &update, None).unwrap();
        assert_eq!(inbound.thread_key, "tg:-100555:42");
        let markup =
            json!({ "inline_keyboard": [[{ "text": "Approve", "callback_data": "approve:1" }]] });
        let mut payload = send_message_payload(&routed_target(inbound), Some(markup.clone()));
        payload["text"] = json!("<b>reply</b>");
        payload["parse_mode"] = json!("HTML");
        let original = payload.clone();

        for (status, code) in [
            (StatusCode::TOO_MANY_REQUESTS, 429),
            (StatusCode::FORBIDDEN, 403),
        ] {
            let err = TelegramError::from_response(
                status,
                &json!({
                    "error_code": code, "description": "can't parse entities",
                }),
            );
            assert!(!prepare_plain_text_retry(&err, &mut payload, "**reply**"));
            assert_eq!(payload, original);
        }
        let timeout = TelegramError {
            status: None,
            code: None,
            description: "timeout".into(),
            retry_after: None,
        };
        assert!(!prepare_plain_text_retry(
            &timeout,
            &mut payload,
            "**reply**"
        ));
        let invalid_topic = TelegramError::from_response(
            StatusCode::BAD_REQUEST,
            &json!({
                "error_code": 400, "description": "Bad Request: message thread not found",
            }),
        );
        assert!(!prepare_plain_text_retry(
            &invalid_topic,
            &mut payload,
            "**reply**"
        ));

        let entity_error = TelegramError::from_response(
            StatusCode::BAD_REQUEST,
            &json!({
                "error_code": 400, "description": "Bad Request: can't parse entities: unsupported tag",
            }),
        );
        assert!(prepare_plain_text_retry(
            &entity_error,
            &mut payload,
            "**reply**"
        ));
        assert_eq!(
            payload,
            json!({
                "chat_id": "-100555",
                "message_thread_id": 42,
                "reply_parameters": { "message_id": 23, "allow_sending_without_reply": true },
                "reply_markup": markup,
                "disable_web_page_preview": true,
                "text": "**reply**",
            })
        );
    }

    #[tokio::test]
    async fn rate_limited_requests_retry_once() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let body = r#"{"ok":false,"error_code":429,"description":"Too Many Requests","parameters":{"retry_after":0}}"#;
            let response = format!(
                "HTTP/1.1 429 Too Many Requests\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len(),
            );
            for _ in 0..2 {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut buffer = [0; 4096];
                assert!(socket.read(&mut buffer).await.unwrap() > 0);
                socket.write_all(response.as_bytes()).await.unwrap();
            }
        });
        let client = TelegramOutbound {
            http: reqwest::Client::builder().no_proxy().build().unwrap(),
            api_base: TG_API_BASE.into(),
            token: String::new(),
        };
        let err = tokio::time::timeout(
            Duration::from_secs(3),
            client.call(|| client.http.get(&url)),
        )
        .await
        .unwrap()
        .unwrap_err();
        assert_eq!(err.code, Some(429));
        tokio::time::timeout(Duration::from_secs(3), server)
            .await
            .unwrap()
            .unwrap();

        let err = TelegramError::from_response(
            StatusCode::TOO_MANY_REQUESTS,
            &json!({ "parameters": { "retry_after": 45 } }),
        );
        assert_eq!(err.retry_delay(), Some(Duration::from_secs(10)));
    }

    #[test]
    fn callback_replies_preserve_the_forum_topic() {
        let update = json!({ "callback_query": {
            "id": "callback",
            "data": "approve:decision",
            "from": { "id": 7 },
            "message": forum_message(),
        } });
        let inbound = parse_telegram_update("channel", &update, None).unwrap();
        assert_eq!(inbound.thread_key, "tg:-100555:42");
        let mut target = routed_target(inbound);
        assert_eq!(target_thread_id(&target), Some(42));
        target.thread_id = Some("94".into());
        assert_eq!(target_thread_id(&target), Some(94));
    }

    #[test]
    fn attachment_only_updates_preserve_photo_document_voice_and_audio_descriptors() {
        let cases = [
            (
                "photo",
                json!([{ "file_id": "small" }, { "file_id": "original" }]),
                "original",
                "tg_photo_23.jpg",
                Some("image/jpeg"),
            ),
            (
                "document",
                json!({ "file_id": "document-key", "file_name": "report.pdf", "mime_type": "application/pdf" }),
                "document-key",
                "report.pdf",
                Some("application/pdf"),
            ),
            (
                "voice",
                json!({ "file_id": "voice-key" }),
                "voice-key",
                "tg_voice_23.ogg",
                Some("audio/ogg"),
            ),
            (
                "audio",
                json!({ "file_id": "audio-key", "file_name": "track.m4a", "mime_type": "audio/mp4" }),
                "audio-key",
                "track.m4a",
                Some("audio/mp4"),
            ),
        ];
        for (kind, media, id, name, mime) in cases {
            let mut message = forum_message();
            message.as_object_mut().unwrap().remove("text");
            message[kind] = media;
            let inbound =
                parse_telegram_update("channel", &json!({ "message": message }), None).unwrap();
            assert!(inbound.attachments.is_empty());
            assert!(inbound.text.is_empty());
            let [attachment] = inbound.pending_attachments.as_slice() else {
                panic!("expected one attachment for {kind}")
            };
            assert_eq!(attachment.kind, kind);
            assert_eq!(attachment.url_or_key, id);
            assert_eq!(attachment.file_name, name);
            assert_eq!(attachment.mime_type.as_deref(), mime);
        }
    }
}
