//! Explicit Bot-to-Bot mail. The chat queue runs each recipient independently.
use serde_json::{json, Value};
use tauri::{AppHandle, Emitter, Manager};

use crate::chat::{
    orchestration::{enqueue_peer_bot_message, BOT_EVENT_OWNER},
    orchestration_queue::{OrchestrationQueue, QueueStatus, QueuedMessage},
    storage::load_conversation,
    types::{ChatMessage, Conversation},
};

use super::{
    routing::{self, SendDestination},
    store::{
        direct::{
            DirectDelivery, DirectKind, DirectMessage, DirectOutbox, DirectReply, DirectSend,
            DirectSendRoute, DirectSource,
        },
        now_secs, BotStore,
    },
    types::Bot,
};

pub(crate) use super::store::direct::DIRECT_MESSAGE_PREFIX as PREFIX;
const CHANGED: &str = "bot-direct-message-changed";

/// Serialize the final chat input commit with pause, deletion, and topic rebinding.
pub(crate) async fn admission_lock(app: &AppHandle) -> tokio::sync::MutexGuard<'_, ()> {
    super::service(app).inner().peer_send_lock.lock().await
}

pub(crate) fn changed(app: &AppHandle, message_id: &str) {
    let _ = app.emit(CHANGED, message_id);
}

pub(crate) fn reference(m: &DirectMessage) -> Value {
    json!({
        "messageId": m.message_id, "threadId": m.thread_id,
        "senderBotId": m.from_bot_id, "recipientBotId": m.to_bot_id,
    })
}

pub(crate) fn receipt(store: &BotStore, m: &DirectMessage) -> Result<Value, String> {
    Ok(json!({
        "status": "saved", "messageId": m.message_id, "threadId": m.thread_id,
        "message_id": m.message_id, "thread_id": m.thread_id, "botDirectMessage": reference(m),
        "toBotId": m.to_bot_id, "toBotName": store.get_bot(&m.to_bot_id)?.name,
        "fromBotName": store.get_bot(&m.from_bot_id)?.name,
        "targetConversationId": m.target_conversation_id, "deliveryState": m.delivery,
        "error": m.error, "subject":m.subject,
    }))
}

fn prompt(sender: &str, subject: &str, body: &str, id: &str) -> Result<String, String> {
    let quoted = format!("来自「{sender}」 · {subject}\n{body}").replace('\n', "\n> ");
    let text = format!(
        "[Bot 私聊]\n> {quoted}\n\n本条消息 ID：{id}。请用 bot_send(action=reply, reply_to=本条消息 ID, kind=follow_up|answer|correction|blocked|progress|acknowledged|completed, body=正文) 显式发信。progress 和 acknowledged 只记录。内置运行时可读取 tool://bot_send，本地 CLI 可用 tool_search 查找 bot_send。每次新发信使用独立 operation_key，重试复用同一键。"
    );
    OrchestrationQueue::validate_submission(&text, None)
        .map_err(|e| format!("私聊提示无法投递，请缩短消息后重试：{e}"))?;
    crate::chat::commands::send::validate_automation_prompt(&text)?;
    Ok(text)
}

fn source_binding(
    app: &AppHandle,
    caller: &Bot,
    source: &str,
    headless: bool,
) -> Result<String, String> {
    let bots = super::service(app);
    let binding = if headless {
        if !bots.memory_turns.is_active_bot_turn(&caller.id, source) {
            return Err("无头工作流没有该 Bot 的活动执行授权".into());
        }
        caller
            .home_conversation_id
            .as_deref()
            .ok_or("无头 Bot 缺少可接收回信的主对话")?
    } else {
        source
    };
    routing::validate_binding(&load_conversation(app, binding)?, &caller.id)?;
    if app.state::<OrchestrationQueue>().owner(binding).is_some() {
        return Err("受委派的会话不能代表父 Bot 发送私聊".into());
    }
    Ok(binding.into())
}

/// Only a real, bound chat or an active Bot automation with a return address can enter here.
pub(super) async fn write(
    app: &AppHandle,
    caller: &Bot,
    source: &str,
    headless: bool,
    causal: Option<&str>,
    selected: Option<&str>,
    args: &super::tools::BotSendCallArgs,
) -> Result<Value, String> {
    let bots = super::service(app);
    let _lock = bots.peer_send_lock.lock().await;
    let store = &bots.store;
    bots.ensure_available(&caller.id)?;
    let binding = source_binding(app, caller, source, headless)?;
    let origin = DirectSource {
        bot_id: &caller.id,
        conversation_id: &binding,
        scope_id: source,
        operation_key: args.operation_key.as_deref(),
    };
    let body = args
        .body
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .ok_or("私聊正文不能为空")?;
    let build = |m: &DirectMessage| prompt(&caller.name, &m.subject, &m.body, &m.message_id);
    let message = if args.action == "reply" {
        let reply_to = args.reply_to.as_deref().ok_or("请指定 reply_to 消息 ID")?;
        let kind_name = args.kind.as_deref().ok_or("reply 需要 kind")?;
        let kind = match kind_name {
            "follow_up" => DirectKind::FollowUp,
            "acknowledged" => DirectKind::Acknowledged,
            "blocked" => DirectKind::Blocked,
            "answer" => DirectKind::Answer,
            "completed" => DirectKind::Completed,
            "correction" => DirectKind::Correction,
            "progress" => DirectKind::Progress,
            _ => return Err("不支持的私聊回复类型".into()),
        };
        let selected_thread = selected
            .map(|id| {
                store
                    .direct_message(id)?
                    .map(|m| m.thread_id)
                    .ok_or_else(|| "引用的消息已不存在".to_string())
            })
            .transpose()?;
        store.direct_reply(
            &origin,
            &DirectReply {
                reply_to,
                required_thread_id: selected_thread.as_deref(),
                body,
                kind,
                causal_message_id: causal,
            },
            build,
        )?
    } else {
        let to = args.to.as_deref().ok_or("send 需要 to")?;
        let kind = match args.purpose.as_deref() {
            Some("question") => DirectKind::Question,
            Some("handoff") => DirectKind::Handoff,
            _ => return Err("请指定 question 或 handoff".into()),
        };
        let subject = args
            .subject
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .ok_or("send 需要 subject")?;
        let destination = args.destination()?;
        let send = DirectSend {
            target: to,
            subject,
            body,
            kind,
            destination,
            causal_message_id: causal,
        };
        if let Some(existing) = store.direct_find_send(&origin, &send)? {
            return receipt(store, &existing);
        }
        let target = store.find_bot_by_name_or_id(to).ok_or("未找到收件 Bot")?;
        bots.ensure_available(&target.id)?;
        if caller.id == target.id {
            return Err("bot_self: 不能向自己发送私聊".into());
        }
        if send.destination == SendDestination::NewTopic {
            prompt(
                &caller.name,
                subject,
                body,
                &format!("{PREFIX}{}", uuid::Uuid::nil()),
            )?;
        }
        let route =
            routing::resolve_destination(app, store, &target.id, &send.destination, subject)
                .await?;
        store.direct_send(
            &origin,
            &send,
            &DirectSendRoute {
                to_bot_id: &target.id,
                target_conversation_id: &route.conversation_id,
                item_uid: route.item_uid.as_deref(),
            },
            build,
        )?
    };
    changed(app, &message.message_id);
    if let Some(replied_to) = message.reply_to.as_deref() {
        changed(app, replied_to);
    }
    bots.peer_mail_changed.notify_one();
    receipt(store, &message)
}

pub(crate) fn saved_input_id(message: &ChatMessage) -> Option<&str> {
    let id = message
        .bot_direct_message
        .as_ref()?
        .get("messageId")?
        .as_str()?;
    (message.role == "user" && id == message.id).then_some(id)
}

pub(crate) fn incoming(
    app: &AppHandle,
    target: &Conversation,
    id: &str,
    allow_redelivery: bool,
) -> Result<Value, String> {
    let bots = super::service(app);
    let m = bots.store.direct_message(id)?.ok_or("私聊已不存在")?;
    let acceptable = m.delivery == DirectDelivery::Pending
        || (allow_redelivery && m.delivery == DirectDelivery::Delivered && !m.has_reply);
    if m.target_conversation_id != target.id || !acceptable {
        return Err("私聊投递目标或状态已变更".into());
    }
    routing::validate_binding(target, &m.to_bot_id)?;
    if bots.store.get_bot(&m.to_bot_id)?.paused {
        return Err("收件 Bot 已暂停".into());
    }
    Ok(reference(&m))
}

pub(crate) fn input_saved(app: &AppHandle, id: &str) {
    let bots = super::service(app);
    // The committed chat input is the durable delivery acknowledgement if this update fails.
    match bots.store.direct_message(id) {
        Ok(Some(m)) => {
            if let Err(error) = bots.store.direct_set_delivery(
                id,
                m.binding_version,
                DirectDelivery::Delivered,
                None,
                0,
            ) {
                eprintln!("[bots] acknowledge direct input: {error}");
            }
        }
        Ok(None) => {}
        Err(error) => eprintln!("[bots] resolve direct input: {error}"),
    }
    changed(app, id);
    bots.peer_mail_changed.notify_one();
}

fn round_result(job: &QueuedMessage) -> Option<Result<(), String>> {
    match job.status {
        QueueStatus::Completed => Some(Ok(())),
        QueueStatus::Failed => Some(Err(job
            .error
            .clone()
            .unwrap_or_else(|| "接收方回合执行失败".into()))),
        QueueStatus::Interrupted => Some(Err(match job.error.as_deref() {
            Some(reason) => format!("接收方回合已中断：{reason}"),
            None => "接收方回合已中断".into(),
        })),
        QueueStatus::Cancelled => Some(Err("接收方回合已取消".into())),
        _ => None,
    }
}

pub(crate) fn settle_round(store: &BotStore, job: &QueuedMessage) -> Result<(), String> {
    if let Some(result) = round_result(job) {
        store.direct_settle_round(&job.id, result.err().as_deref())?;
    }
    Ok(())
}

pub(crate) fn finish_round(app: &AppHandle, id: &str) {
    if id.starts_with(PREFIX) {
        if let Some(bots) = super::try_service(app) {
            if let Some(job) = app
                .state::<OrchestrationQueue>()
                .lookup_request(BOT_EVENT_OWNER, &format!("bot-peer:{id}"))
            {
                if let Err(e) = settle_round(&bots.store, &job) {
                    eprintln!("[bots] settle direct round: {e}");
                }
            }
            changed(app, id);
            bots.peer_mail_changed.notify_one();
        }
    }
}

pub(crate) fn enrich_page(app: &AppHandle, page: &mut super::store::direct::DirectPage) {
    let queue = app.try_state::<OrchestrationQueue>();
    let state = app.try_state::<crate::state::AppState>();
    let mut loaded_tails = std::collections::HashMap::<String, Option<String>>::new();
    for m in &mut page.messages {
        if m.delivery == DirectDelivery::Failed {
            m.can_retry = true;
            continue;
        }
        if m.delivery != DirectDelivery::Delivered || m.has_reply {
            continue;
        }
        let job = queue
            .as_ref()
            .and_then(|q| q.lookup_request(BOT_EVENT_OWNER, &format!("bot-peer:{}", m.message_id)));
        if let Some(j) = job.as_ref() {
            if j.status.is_pending() {
                m.error = None;
                m.round_finished = false;
                continue;
            }
            if let Some(result) = round_result(j) {
                m.error = result.err();
                m.round_finished = true;
            }
        }
        if m.round_finished && m.error.is_none() {
            continue;
        }
        if state
            .as_ref()
            .is_some_and(|s| s.chat_runtime().has_active_reply(&m.target_conversation_id))
        {
            continue;
        }
        let tail_user_id = loaded_tails
            .entry(m.target_conversation_id.clone())
            .or_insert_with(|| {
                load_conversation(app, &m.target_conversation_id)
                    .ok()
                    .and_then(|c| {
                        c.messages
                            .last()
                            .and_then(saved_input_id)
                            .map(str::to_owned)
                    })
            });
        if tail_user_id.as_deref() == Some(m.message_id.as_str()) {
            m.can_retry = true;
        }
    }
}

pub(super) async fn retry_delivered(app: &AppHandle, m: &DirectMessage) -> Result<(), String> {
    if m.has_reply {
        return Ok(());
    }
    let bots = super::service(app);
    bots.ensure_available(&m.to_bot_id)?;
    let queue = app
        .try_state::<OrchestrationQueue>()
        .ok_or("协作队列不可用")?;
    let previous = queue.lookup_request(BOT_EVENT_OWNER, &format!("bot-peer:{}", m.message_id));
    if previous.as_ref().is_some_and(|j| j.status.is_pending())
        || app
            .state::<crate::state::AppState>()
            .chat_runtime()
            .has_active_reply(&m.target_conversation_id)
    {
        return Err("接收话题正在处理中，请稍后再试".into());
    }
    if previous
        .as_ref()
        .and_then(round_result)
        .map_or(m.round_finished && m.error.is_none(), |result| {
            result.is_ok()
        })
    {
        return Err("接收方回合已完成，请引用该私聊追问".into());
    }
    let target = load_conversation(app, &m.target_conversation_id)?;
    routing::validate_receiving_topic(app, &target, &m.to_bot_id)?;
    if target.messages.last().and_then(saved_input_id) != Some(m.message_id.as_str()) {
        return Err("接收话题已有后续消息，请打开接收话题继续处理或引用该私聊追问".into());
    }
    if bots.store.get_bot(&m.to_bot_id)?.paused {
        return Err("收件 Bot 已暂停".into());
    }
    let outbox = bots
        .store
        .direct_outbox(&m.message_id)?
        .ok_or("私聊投递记录已不存在")?;
    queue.release_finished_direct_attempt(&m.message_id)?;
    bots.store
        .direct_clear_round(&m.message_id, m.binding_version)?;
    if let Err(error) = enqueue_peer_bot_message(
        app,
        Some(&m.to_bot_id),
        &m.target_conversation_id,
        &outbox.prompt,
        &m.message_id,
    )
    .await
    {
        bots.store
            .direct_settle_round(&m.message_id, Some(&error))?;
        changed(app, &m.message_id);
        return Err(error);
    }
    changed(app, &m.message_id);
    bots.peer_mail_changed.notify_one();
    Ok(())
}

pub(crate) async fn advance(
    app: &AppHandle,
    store: &BotStore,
    queue: &OrchestrationQueue,
    outbox: DirectOutbox,
) -> Result<(), String> {
    let bots = super::service(app);
    let _lock = bots.peer_send_lock.lock().await;
    let m = &outbox.message;
    // A command can rebind while this batch is waiting for the writer.
    if store.direct_message(&m.message_id)?.is_none_or(|live| {
        live.binding_version != m.binding_version
            || !matches!(
                live.delivery,
                DirectDelivery::Pending | DirectDelivery::WaitingPaused
            )
    }) {
        return Ok(());
    }
    let set = |state, error: Option<&str>, delay: i64| -> Result<(), String> {
        if store.direct_set_delivery(
            &m.message_id,
            m.binding_version,
            state,
            error,
            now_secs() + delay,
        )? && (m.delivery != state || m.error.as_deref() != error)
        {
            changed(app, &m.message_id);
        }
        Ok(())
    };
    let target = load_conversation(app, &m.target_conversation_id);
    let job = queue.lookup_request(BOT_EVENT_OWNER, &format!("bot-peer:{}", m.message_id));
    // The committed input is authoritative even when the queue lost its terminal receipt.
    if target.as_ref().is_ok_and(|c| {
        c.messages
            .iter()
            .any(|entry| entry.id == m.message_id && entry.role == "user")
    }) {
        set(DirectDelivery::Delivered, None, 0)?;
        if let Some(job) = job.as_ref().filter(|j| !j.status.is_pending()) {
            settle_round(store, job)?;
            changed(app, &m.message_id);
        }
        return Ok(());
    }
    if store.get_bot(&m.to_bot_id)?.paused {
        return set(DirectDelivery::WaitingPaused, None, 0);
    }
    if m.delivery == DirectDelivery::WaitingPaused {
        store.direct_resume(&m.to_bot_id)?;
    }
    if let Err(error) = &target {
        let path = crate::chat::storage::conversation_file_path(app, &m.target_conversation_id)?;
        if path.try_exists().map_err(|e| e.to_string())? {
            return set(DirectDelivery::Failed, Some(error), 0);
        }
    }
    let topic_error = match &target {
        Ok(chat) => routing::validate_receiving_topic(app, chat, &m.to_bot_id).err(),
        Err(_) => Some("原接收话题已归档或删除".into()),
    };
    if let Some(error) = topic_error {
        return set(DirectDelivery::NeedsTopic, Some(&error), 0);
    }
    if let Some(job) = job {
        if job.thread_id != m.target_conversation_id && job.status == QueueStatus::Queued {
            queue.cancel(BOT_EVENT_OWNER, &m.message_id)?;
            queue.release_finished_direct_attempt(&m.message_id)?;
        } else if job.status.is_pending() {
            return set(DirectDelivery::Pending, None, 2);
        } else if job.status == QueueStatus::Interrupted
            || job.thread_id != m.target_conversation_id
            || job.error.as_deref().is_some_and(|e| {
                e.contains("paused") || e.contains("已暂停") || e.contains("投递目标或状态已变更")
            })
        {
            queue.release_finished_direct_attempt(&m.message_id)?;
        } else {
            return set(
                DirectDelivery::Failed,
                Some(job.error.as_deref().unwrap_or("接收消息未保存")),
                0,
            );
        }
    }
    match enqueue_peer_bot_message(
        app,
        Some(&m.to_bot_id),
        &m.target_conversation_id,
        &outbox.prompt,
        &m.message_id,
    )
    .await
    {
        Ok(_) => set(DirectDelivery::Pending, None, 2),
        Err(_) if store.get_bot(&m.to_bot_id)?.paused => {
            set(DirectDelivery::WaitingPaused, None, 0)
        }
        Err(error) => set(DirectDelivery::Failed, Some(&error), 0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn direct_prompt_preserves_chinese_at_the_queue_byte_limit_and_rejects_overflow() {
        let id = format!("{PREFIX}{}", uuid::Uuid::nil());
        let envelope = prompt("邮件管家", "工作邮箱", "", &id).unwrap().len();
        let body_bytes = 16 * 1024 - envelope;
        let body = "信".repeat(body_bytes / 3) + &"a".repeat(body_bytes % 3);
        let text = prompt("邮件管家", "工作邮箱", &body, &id).unwrap();
        assert_eq!(text.len(), 16 * 1024);
        assert!(text.contains(&body));
        let error = prompt("邮件管家", "工作邮箱", &(body + "信"), &id).unwrap_err();
        assert!(error.contains("缩短消息"));
    }
}
