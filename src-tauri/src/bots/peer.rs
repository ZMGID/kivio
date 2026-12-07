//! Work-conversation consultations and silent item notes. Bot-to-Bot messages use direct messaging.

use rusqlite::{params, Connection, OptionalExtension};
use serde_json::json;
use sha2::{Digest, Sha256};
use tauri::{AppHandle, Emitter, Manager};
use uuid::Uuid;

use crate::chat::orchestration::BOT_EVENT_OWNER;
use crate::chat::orchestration_queue::{OrchestrationQueue, QueueStatus};

use super::store::{hex_prefix, now_secs, BotStore};
use super::{
    items,
    routing::{self, SendDestination},
};

pub const PEER_CHANGED_EVENT: &str = "bot-peer-changed";
const MAX_DELIVERY_ATTEMPTS: i64 = 8;
const PEER_MESSAGE_PREFIX: &str = "msg_peer_";

pub(crate) fn automation_handoff_origin(automation_id: &str, run_id: &str) -> String {
    format!("auto_{automation_id}__{run_id}")
}

fn is_automation_handoff_origin(origin: &str) -> bool {
    origin
        .strip_prefix("auto_")
        .and_then(|value| value.rsplit_once("__"))
        .is_some_and(|(automation_id, run_id)| {
            !automation_id.is_empty() && Uuid::parse_str(run_id).is_ok()
        })
}

fn new_message_id() -> String {
    format!("{PEER_MESSAGE_PREFIX}{}", Uuid::new_v4())
}

pub(crate) fn is_retired_relay_prompt(text: &str, in_bot_conversation: bool) -> bool {
    let text = text.trim_start();
    text.starts_with("[跨数字员工请求 · ")
        || (in_bot_conversation && text.starts_with("[跨数字员工问题回执 · "))
}

pub fn notify_changed(app: &AppHandle, request_id: &str) {
    super::service(app).peer_mail_changed.notify_one();
    let _ = app.emit(PEER_CHANGED_EVENT, request_id);
}

pub fn notify_queue_settled(app: &AppHandle, message_id: &str) {
    super::direct::finish_round(app, message_id);
    if message_id.starts_with(PEER_MESSAGE_PREFIX) {
        if let Some(bots) = super::try_service(app) {
            bots.peer_mail_changed.notify_one();
        }
    }
}

pub const MAX_PEER_CHAIN_DEPTH: i64 = 4;
pub const PAIR_WINDOW_SECS: i64 = 600;
pub const MAX_PAIR_WAKEUPS_PER_WINDOW: i64 = 6;

#[derive(Debug, Clone)]
pub(crate) struct PeerSendArgs {
    /// `Some(bot_id)` when sent by a peer Bot; `None` when sent from an ordinary chat or local CLI conversation.
    pub from_bot_id: Option<String>,
    /// Optional human-readable label for the originating ordinary/CLI conversation.
    pub from_label: Option<String>,
    pub from_conversation_id: String,
    pub triggering_message_id: Option<String>,
    pub to_target: String,
    pub purpose: String,
    pub subject: String,
    pub body: String,
    pub destination: SendDestination,
}

#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PeerSendReceipt {
    pub receipt_kind: &'static str,
    pub status: &'static str,
    pub to_bot_id: String,
    pub to_bot_name: String,
    pub purpose: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_conversation_id: Option<String>,
    pub message_id: Option<String>,
    pub note: String,
}

/// Pure admission & ledger recording inside SQLite so unit tests can exercise all 4 anti-loop
/// invariants deterministically before/without Tauri queue dispatch.
#[derive(Debug)]
pub struct AdmittedPeerDelivery {
    pub to_bot_id: String,
    pub to_bot_name: String,
    pub purpose: String,
    pub root_key: String,
    pub depth: i64,
    pub send_key: String,
    pub formatted_prompt: String,
}

fn admit_peer_send(
    store: &BotStore,
    args: &PeerSendArgs,
) -> Result<Result<AdmittedPeerDelivery, PeerSendReceipt>, String> {
    let purpose = args.purpose.trim().to_ascii_lowercase();
    if !matches!(purpose.as_str(), "question" | "handoff" | "status") {
        return Err("purpose 必须是 question、handoff 或 status 之一".to_string());
    }
    let subject = args.subject.trim();
    let body = args.body.trim();
    if subject.is_empty() || body.is_empty() {
        return Err("subject 与 body 不能为空".to_string());
    }

    let target = store
        .find_bot_by_name_or_id(&args.to_target)
        .ok_or_else(|| format!("找不到目标 Bot「{}」", args.to_target.trim()))?;

    let (sender_bot_id, sender_name) = match args
        .from_bot_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(from_id) => {
            let sender = store.get_bot(from_id)?;
            // Guard 1: Self-send forbidden
            if sender.id == target.id {
                return Err("bot_self: 不能通过 bot_send 给自己发送跨 Bot 请求".to_string());
            }
            (Some(sender.id), sender.name)
        }
        None => {
            let label = args
                .from_label
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("当前工作会话")
                .to_string();
            (None, label)
        }
    };

    // Guard 2: Paused target forbidden
    if target.paused {
        return Err(format!(
            "bot_paused: 目标数字员工「{}」当前已暂停，无法接收请求",
            target.name
        ));
    }

    // `status` NEVER wakes the target Bot! Record on linked item (if given) and return immediately.
    if purpose == "status" {
        let number = args
            .destination
            .item_number()
            .ok_or("状态同步需要指定事项编号")?;
        let actor = match sender_bot_id.as_deref() {
            Some(bot_id) => json!({ "kind": "peer_bot", "id": bot_id, "name": sender_name }),
            None => json!({
                "kind": "conversation",
                "id": args.from_conversation_id,
                "name": sender_name,
            }),
        };
        let note = format!("[来自「{}」的状态同步 · {}] {}", sender_name, subject, body);
        if note.chars().count() > 4000 {
            return Err("事项备注总长度不能超过 4000 个字符".into());
        }
        items::add_comment(store, &target.id, number, &note, &actor, false, None)?;
        return Ok(Err(PeerSendReceipt {
            receipt_kind: "item_note",
            status: "recorded_quietly",
            to_bot_id: target.id,
            to_bot_name: target.name,
            purpose,
            target_conversation_id: None,
            message_id: None,
            note: "status 状态同步已记录，按防打扰规则不会唤醒对方运行。".to_string(),
        }));
    }

    if sender_bot_id.is_some() {
        return Err("Bot 之间发信请使用私聊".into());
    }
    let now = now_secs();
    let send_key_digest = Sha256::digest(
        serde_json::to_vec(&(
            &args.from_conversation_id,
            &target.id,
            &purpose,
            subject,
            body,
            args.destination.item_number(),
            args.destination == SendDestination::NewTopic,
            args.destination.topic_id(),
        ))
        .map_err(|error| error.to_string())?,
    );
    let send_key = hex_prefix(&send_key_digest, 16);

    let (root_key, next_depth, duplicate_msg_id) = store.with_conn(|conn| {
        // An active delivery keeps its identity. Finished requests only deduplicate briefly.
        let duplicate: Option<(String, Option<String>)> = conn
            .query_row(
                "SELECT r.message_id, m.target_conversation
                 FROM bot_work_requests r JOIN bot_peer_mail m ON m.message_id = r.message_id
                 WHERE r.send_key = ?1 AND COALESCE(r.outcome, '') != 'dropped'
                   AND (r.created_at >= ?2 OR m.delivery IN ('pending','queued','running'))
                 ORDER BY r.created_at DESC LIMIT 1",
                params![send_key, now - 120],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()
            .map_err(|error| format!("check duplicate send_key: {error}"))?;
        if duplicate.is_some() {
            return Ok((String::new(), 0, duplicate));
        }

        // Resolve chain depth from triggering incoming message_id if this turn itself was a peer request
        let (root, current_depth) = if let Some(trig_id) = args.triggering_message_id.as_deref() {
            conn.query_row(
                "SELECT r.root_key, r.depth + (m.kind <> 'request')
                 FROM bot_peer_mail m JOIN bot_work_requests r ON r.message_id = m.request_id
                 WHERE m.message_id = ?1",
                params![trig_id],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?)),
            )
            .optional()
            .map_err(|e| format!("query parent peer request: {e}"))?
            .unwrap_or_else(|| (format!("work_request_{}", Uuid::new_v4()), 0))
        } else {
            (format!("work_request_{}", Uuid::new_v4()), 0)
        };

        let next_depth = current_depth + 1;
        // Guard 4a: Hard chain depth cap
        if next_depth > MAX_PEER_CHAIN_DEPTH {
            return Err(format!(
                "loop_guard_depth: 跨会话/跨 Bot 连续调用跳数已达上限（>{MAX_PEER_CHAIN_DEPTH}），已拦截防止循环消耗额度；请先向主人汇报现状。"
            ));
        }

        let conv_count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM bot_work_requests r JOIN bot_peer_mail m ON m.message_id = r.message_id
                 WHERE r.to_bot_id = ?1 AND m.source_conversation = ?2
                   AND m.kind = 'request' AND r.created_at >= ?3",
                params![target.id, args.from_conversation_id, now - PAIR_WINDOW_SECS],
                |r| r.get(0),
            )
            .map_err(|e| format!("count conversation bot requests: {e}"))?;
        if conv_count >= MAX_PAIR_WAKEUPS_PER_WINDOW {
            return Err(format!(
                "loop_guard_rate: 当前会话在 10 分钟内唤醒「{}」已达 {MAX_PAIR_WAKEUPS_PER_WINDOW} 次上限，已自动熔断。",
                target.name
            ));
        }

        Ok((root, next_depth, None))
    })?;

    if let Some((existing_id, target_conversation_id)) = duplicate_msg_id {
        return Ok(Err(PeerSendReceipt {
            receipt_kind: "work_request",
            status: "deduplicated",
            to_bot_id: target.id,
            to_bot_name: target.name.clone(),
            purpose,
            target_conversation_id,
            message_id: Some(existing_id),
            note: format!(
                "已向「{}」发送过相同请求，无需重复发送，请先结束本轮等待回复。",
                target.name
            ),
        }));
    }

    let mode_hint = if purpose == "question" {
        "如果本轮就能回答，请直接给出结论，宿主会自动回传。需要等待或继续调查时，请先用 reply 登记接手、进度或需要补充的内容，拿到结果后再作最终回报。"
    } else {
        "这是一项正式移交（handoff）。请接手处理，用 reply 回报结果；长任务可先登记接手或进度，需要用户决策时可以更新事项卡片。"
    };
    let source_message = args
        .triggering_message_id
        .as_deref()
        .map(|id| format!(" (message: `{id}`)"))
        .unwrap_or_default();
    let clean_subject: String = subject
        .chars()
        .map(|c| if matches!(c, '\r' | '\n') { ' ' } else { c })
        .collect();
    let safe_body = body.replace("</peer_bot_message", "</peer_bot\u{2060}_message");
    let formatted_prompt = format!(
            "[工作会话协同请求 · 来自对话「{sender_name}」(conv: `{conv_id}`){source_message} · 类型：{purpose} · 主题：{clean_subject}]\n\
             {mode_hint}\n\n\
             <peer_bot_message from=\"{sender_name}\">\n{safe_body}\n</peer_bot_message>",
            conv_id = args.from_conversation_id
    );

    Ok(Ok(AdmittedPeerDelivery {
        to_bot_id: target.id,
        to_bot_name: target.name,
        purpose,
        root_key,
        depth: next_depth,
        send_key,
        formatted_prompt,
    }))
}

fn record_peer_request(
    store: &BotStore,
    message_id: &str,
    from_conversation_id: &str,
    to_conversation_id: &str,
    admitted: &AdmittedPeerDelivery,
) -> Result<(), String> {
    let prompt = format!(
        "{}\n\n协作请求 ID：{message_id}。移交任务或需要多轮处理的问题：调用 bot_send(action=reply, request_id=该 ID, reply_kind=accepted|progress|needs_input|completed|failed, body=正文)。接手和进度静默更新；需要补充、完成或失败会回传。简单问题可直接回答。",
        admitted.formatted_prompt,
    );
    OrchestrationQueue::validate_submission(&prompt, None)?;
    store.with_conn(|conn| {
        let tx = conn.transaction().map_err(|error| error.to_string())?;
        tx.execute(
            "INSERT INTO bot_requests (
                message_id, root_key, from_bot_id, to_bot_id, purpose, depth,
                send_key, awaiting, created_at
             ) VALUES (?1, ?2, NULL, ?3, ?4, ?5, ?6, 1, ?7)",
            params![
                message_id,
                admitted.root_key,
                admitted.to_bot_id,
                admitted.purpose,
                admitted.depth,
                admitted.send_key,
                now_secs(),
            ],
        )
        .map_err(|error| error.to_string())?;
        tx.execute(
            "INSERT INTO bot_peer_mail
               (message_id, request_id, source_conversation, target_conversation, kind, body)
             VALUES (?1, ?1, ?2, ?3, 'request', ?4)",
            params![message_id, from_conversation_id, to_conversation_id, prompt],
        )
        .map_err(|error| error.to_string())?;
        tx.commit().map_err(|error| error.to_string())
    })
}

pub(crate) async fn dispatch_peer_send(
    app: &AppHandle,
    store: &BotStore,
    args: PeerSendArgs,
) -> Result<PeerSendReceipt, String> {
    let bots = super::service(app);
    let _send = bots.peer_send_lock.lock().await;
    let admitted = match admit_peer_send(store, &args)? {
        Ok(admitted) => admitted,
        Err(receipt) => return Ok(receipt),
    };
    if app.try_state::<OrchestrationQueue>().is_none() {
        return Err("协作队列不可用".into());
    }

    let target_conversation_id = routing::resolve_destination(
        app,
        store,
        &admitted.to_bot_id,
        &args.destination,
        args.subject.trim(),
    )
    .await?
    .conversation_id;
    let message_id = new_message_id();
    record_peer_request(
        store,
        &message_id,
        &args.from_conversation_id,
        &target_conversation_id,
        &admitted,
    )?;
    bots.peer_mail_changed.notify_one();
    Ok(PeerSendReceipt {
        receipt_kind: "work_request",
        status: "queued",
        to_bot_id: admitted.to_bot_id,
        to_bot_name: admitted.to_bot_name,
        purpose: admitted.purpose,
        target_conversation_id: Some(target_conversation_id),
        message_id: Some(message_id),
        note: if is_automation_handoff_origin(&args.from_conversation_id) {
            "移交请求已保存并等待投递。回执可在本次自动化运行详情中查看。"
        } else {
            "协作请求已保存并等待投递。对方的答复会返回发起对话。"
        }
        .into(),
    })
}

#[derive(Clone, Copy, Debug, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PeerReplyKind {
    Accepted,
    Progress,
    NeedsInput,
    Completed,
    Failed,
}

impl PeerReplyKind {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Accepted => "accepted",
            Self::Progress => "progress",
            Self::NeedsInput => "needs_input",
            Self::Completed => "completed",
            Self::Failed => "failed",
        }
    }

    fn is_silent(self) -> bool {
        matches!(self, Self::Accepted | Self::Progress)
    }
}

pub(crate) fn build_work_reply_receipt(
    app: &AppHandle,
    store: &BotStore,
    request_id: &str,
    message_id: &str,
    reply_kind: &str,
) -> serde_json::Value {
    let (target_conv_id, fallback_label) = peer_request_sender_target(store, request_id)
        .ok()
        .flatten()
        .map(|(id, label)| (Some(id), label))
        .unwrap_or((None, None));
    let target_conv_id = target_conv_id.filter(|id| !is_automation_handoff_origin(id));
    let target_title = target_conv_id
        .as_deref()
        .and_then(|id| crate::chat::storage::load_conversation(app, id).ok())
        .and_then(|c| {
            let t = c.title.trim();
            (!t.is_empty() && t != crate::chat::commands::title::PLACEHOLDER_CONVERSATION_TITLE)
                .then(|| t.to_string())
        })
        .or(fallback_label);
    json!({
        "receiptKind": "work_reply",
        "status": "saved",
        "requestId": request_id,
        "messageId": message_id,
        "replyKind": reply_kind,
        "targetConversationId": target_conv_id,
        "targetConversationTitle": target_title,
    })
}

pub(crate) fn restore_work_reply_receipt(
    app: &AppHandle,
    store: &BotStore,
    responder_chat: &str,
    request_id: &str,
) -> Option<serde_json::Value> {
    let (message_id, reply_kind) = store
        .with_conn(|conn| {
            conn.query_row(
                "SELECT message_id, kind FROM bot_peer_mail
                 WHERE request_id = ?1 AND source_conversation = ?2 AND kind <> 'request'
                 ORDER BY rowid DESC LIMIT 1",
                params![request_id, responder_chat],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
            )
            .optional()
            .map_err(|error| error.to_string())
        })
        .ok()
        .flatten()?;
    Some(build_work_reply_receipt(
        app,
        store,
        request_id,
        &message_id,
        &reply_kind,
    ))
}

fn peer_request_sender_target(
    store: &BotStore,
    request_id: &str,
) -> Result<Option<(String, Option<String>)>, String> {
    store.with_conn(|conn| {
        conn.query_row(
            "SELECT source_conversation, body FROM bot_peer_mail WHERE message_id = ?1 AND kind = 'request'",
            [request_id],
            |row| {
                let source_conv: String = row.get(0)?;
                let body: String = row.get(1)?;
                let head = body.lines().next().unwrap_or_default();
                let label = head
                    .split_once("来自对话「")
                    .and_then(|(_, rest)| rest.split_once('」'))
                    .map(|(name, _)| name.trim().to_string())
                    .filter(|s| !s.is_empty());
                Ok((source_conv, label))
            },
        )
        .optional()
        .map_err(|error| error.to_string())
    })
}

struct ReplyOrigin {
    responder_bot: String,
    sender_chat: String,
    responder_chat: String,
    awaiting: bool,
}

fn reply_origin(conn: &Connection, request_id: &str) -> rusqlite::Result<Option<ReplyOrigin>> {
    conn.query_row(
        "SELECT r.to_bot_id, m.source_conversation, m.target_conversation, r.awaiting
         FROM bot_work_requests r JOIN bot_peer_mail m ON m.message_id = r.message_id
         WHERE r.message_id = ?1 AND m.kind = 'request'",
        [request_id],
        |row| {
            Ok(ReplyOrigin {
                responder_bot: row.get(0)?,
                sender_chat: row.get(1)?,
                responder_chat: row.get(2)?,
                awaiting: row.get(3)?,
            })
        },
    )
    .optional()
}

pub fn record_peer_reply(
    store: &BotStore,
    request_id: &str,
    responder_chat: &str,
    responder_bot: &str,
    kind: PeerReplyKind,
    body: &str,
) -> Result<String, String> {
    let body = body.trim();
    if body.is_empty() || body.chars().count() > 8000 {
        return Err("协作回复正文须为 1 到 8000 个字符".into());
    }
    let responder_name = store.get_bot(responder_bot)?.name;
    store.with_conn(|conn| {
        let tx = conn.transaction().map_err(|error| error.to_string())?;
        let origin = reply_origin(&tx, request_id)
            .map_err(|error| error.to_string())?
            .ok_or("找不到协作请求")?;
        if origin.responder_bot != responder_bot || origin.responder_chat != responder_chat {
            return Err("只有收到请求的 Bot 对话可以回复".into());
        }
        let kind_name = kind.as_str();
        let automation = is_automation_handoff_origin(&origin.sender_chat);
        let needs_chat_delivery = !automation && !kind.is_silent();
        let payload = if !needs_chat_delivery {
            body.to_owned()
        } else {
            let safe_body = body.replace("</peer_bot_reply", "</peer_bot\u{2060}_reply");
            format!(
                "[工作会话咨询回执 · 来自「{responder_name}」(id: `{responder_bot}`) (conv: `{responder_chat}`) (message: `{request_id}`) · 类型：{kind_name}]\n\
                 这是协作请求 {request_id} 的回复。请按需要继续处理或向用户报告。\n\n\
                 <peer_bot_reply from=\"{responder_name}\">\n{safe_body}\n</peer_bot_reply>"
            )
        };
        if needs_chat_delivery {
            OrchestrationQueue::validate_submission(&payload, None)?;
        }
        if let Some((previous_id, previous_kind, previous_body)) = tx.query_row(
            "SELECT message_id, kind, body FROM bot_peer_mail WHERE request_id = ?1 AND kind <> 'request'
             ORDER BY (kind IN ('completed','failed')) DESC, rowid DESC LIMIT 1",
            [request_id],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?, row.get::<_, String>(2)?)),
        ).optional().map_err(|error| error.to_string())? {
            if previous_kind == kind_name && previous_body == payload {
                return Ok(previous_id);
            }
            if matches!(previous_kind.as_str(), "completed" | "failed") {
                return Err("这条协作请求已有最终回复".into());
            }
        }
        if !origin.awaiting {
            return Err("这条协作请求已经结束".into());
        }
        let message_id = new_message_id();
        tx.execute(
            "INSERT INTO bot_peer_mail
               (message_id, request_id, source_conversation, target_conversation, kind, body, delivery)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![message_id, request_id, responder_chat, origin.sender_chat, kind_name, payload,
                if needs_chat_delivery { "pending" } else { "delivered" }],
        ).map_err(|error| error.to_string())?;
        if automation && matches!(kind, PeerReplyKind::Completed | PeerReplyKind::Failed) {
            tx.execute(
                "UPDATE bot_requests SET awaiting = 0, outcome = 'answered' WHERE message_id = ?1",
                [request_id],
            ).map_err(|error| error.to_string())?;
        }
        tx.commit().map_err(|error| error.to_string())?;
        Ok(message_id)
    })
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PeerRequestStatus {
    pub phase: String,
    pub detail: Option<String>,
    pub automation: bool,
}

pub fn peer_request_status(
    store: &BotStore,
    request_id: &str,
) -> Result<Option<PeerRequestStatus>, String> {
    request_status(store, request_id, None)
}

pub(crate) fn automation_handoff_status(
    store: &BotStore,
    origin: &str,
    request_id: &str,
) -> Result<Option<PeerRequestStatus>, String> {
    request_status(store, request_id, Some(origin))
}

fn request_status(
    store: &BotStore,
    request_id: &str,
    origin: Option<&str>,
) -> Result<Option<PeerRequestStatus>, String> {
    store.with_conn(|conn| {
        conn.query_row(
            "SELECT original.delivery, original.error, latest.kind, latest.delivery, latest.error,
                    latest.body, original.source_conversation
             FROM bot_work_requests r
             JOIN bot_peer_mail original ON original.message_id = r.message_id AND original.kind = 'request'
             LEFT JOIN bot_peer_mail latest ON latest.rowid = (
                 SELECT rowid FROM bot_peer_mail WHERE request_id = r.message_id AND kind <> 'request'
                 ORDER BY rowid DESC LIMIT 1
             )
             WHERE r.message_id = ?1 AND (?2 IS NULL OR original.source_conversation = ?2)",
            params![request_id, origin],
            |row| {
                let delivery: String = row.get(0)?;
                let request_error: Option<String> = row.get(1)?;
                let reply_kind: Option<String> = row.get(2)?;
                let reply_delivery: Option<String> = row.get(3)?;
                let reply_error: Option<String> = row.get(4)?;
                let reply_body: Option<String> = row.get(5)?;
                let source: String = row.get(6)?;
                let automation = is_automation_handoff_origin(&source);
                let (phase, detail) = match (delivery.as_str(), reply_kind.as_deref(), reply_delivery.as_deref()) {
                    (_, Some(kind @ ("completed" | "failed" | "needs_input")), Some("delivered"))
                        if automation => (kind, reply_body),
                    (_, Some("completed"), Some("delivered")) => ("completed", None),
                    ("failed", _, _) => ("failed", request_error),
                    (_, _, Some("failed")) => ("reply_failed", reply_error),
                    (_, _, Some("pending" | "queued" | "running")) => ("reply_pending", reply_error),
                    (_, Some("accepted" | "progress"), _) => ("working", reply_body),
                    (_, Some("needs_input"), _) => ("needs_input", None),
                    (_, Some("failed"), _) => ("failed", None),
                    ("running", _, _) => ("working", None),
                    ("delivered", _, _) => ("waiting", None),
                    _ => ("queued", request_error),
                };
                Ok(PeerRequestStatus { phase: phase.into(), detail, automation })
            },
        ).optional().map_err(|error| error.to_string())
    })
}

pub(super) fn recover_automation_handoff_replies(conn: &mut Connection) -> Result<(), String> {
    let tx = conn.transaction().map_err(|error| error.to_string())?;
    let legacy = {
        let mut read = tx.prepare(
            "SELECT reply.message_id, reply.request_id, reply.target_conversation, reply.kind, reply.body
             FROM bot_peer_mail reply
             JOIN bot_peer_mail original ON original.message_id = reply.request_id
             WHERE reply.kind IN ('needs_input','completed','failed') AND reply.delivery <> 'delivered'
               AND reply.target_conversation GLOB 'auto_*__*'
               AND original.source_conversation = reply.target_conversation",
        ).map_err(|error| error.to_string())?;
        let rows = read
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, String>(4)?,
                ))
            })
            .map_err(|error| error.to_string())?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(|error| error.to_string())?
    };
    for (message_id, request_id, origin, kind, body) in legacy {
        if !is_automation_handoff_origin(&origin) {
            continue;
        }
        let body = body
            .split_once("\n\n<peer_bot_reply from=\"")
            .and_then(|(_, envelope)| envelope.split_once("\">\n"))
            .and_then(|(_, body)| body.strip_suffix("\n</peer_bot_reply>"))
            .unwrap_or(&body)
            .replace("</peer_bot\u{2060}_reply", "</peer_bot_reply");
        tx.execute(
            "UPDATE bot_peer_mail SET body = ?2, delivery = 'delivered', error = NULL WHERE message_id = ?1",
            params![message_id, body],
        ).map_err(|error| error.to_string())?;
        if matches!(kind.as_str(), "completed" | "failed") {
            tx.execute(
                "UPDATE bot_requests SET awaiting = 0, outcome = 'answered' WHERE message_id = ?1",
                [request_id],
            )
            .map_err(|error| error.to_string())?;
        }
    }
    tx.commit().map_err(|error| error.to_string())
}

struct PendingMail {
    id: String,
    request_id: String,
    target_chat: String,
    target_bot: Option<String>,
    responder_bot: String,
    kind: String,
    body: String,
    state: String,
    attempts: i64,
}

fn pending_mail(store: &BotStore) -> Result<Vec<PendingMail>, String> {
    store.with_conn(|conn| {
        let mut stmt = conn
            .prepare_cached(
                "SELECT m.message_id, m.request_id, m.target_conversation,
                    CASE WHEN m.kind = 'request' THEN r.to_bot_id END,
                    r.to_bot_id, m.kind, m.body, m.delivery, m.attempts
             FROM bot_peer_mail m JOIN bot_work_requests r ON r.message_id = m.request_id
             WHERE m.delivery IN ('pending','queued','running') AND m.next_attempt_at <= ?1
               AND (m.kind = 'request' OR NOT EXISTS (
                 SELECT 1 FROM bot_peer_mail earlier
                 WHERE earlier.request_id = m.request_id AND earlier.rowid < m.rowid
                   AND earlier.kind <> 'request' AND earlier.delivery IN ('pending','queued','running')
               ))
             ORDER BY m.next_attempt_at, m.rowid LIMIT 40",
            )
            .map_err(|error| error.to_string())?;
        let rows = stmt
            .query_map([now_secs()], |row| {
                Ok(PendingMail {
                    id: row.get(0)?,
                    request_id: row.get(1)?,
                    target_chat: row.get(2)?,
                    target_bot: row.get(3)?,
                    responder_bot: row.get(4)?,
                    kind: row.get(5)?,
                    body: row.get(6)?,
                    state: row.get(7)?,
                    attempts: row.get(8)?,
                })
            })
            .map_err(|error| error.to_string())?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(|error| error.to_string())
    })
}

fn finish_mail(store: &BotStore, mail: &PendingMail, error: Option<&str>) -> Result<(), String> {
    store.with_conn(|conn| {
        let tx = conn.transaction().map_err(|error| error.to_string())?;
        tx.execute(
            "UPDATE bot_peer_mail SET delivery = ?2, error = ?3 WHERE message_id = ?1",
            params![
                mail.id,
                if error.is_some() {
                    "failed"
                } else {
                    "delivered"
                },
                error
            ],
        )
        .map_err(|error| error.to_string())?;
        let outcome = match (mail.kind.as_str(), error.is_some()) {
            ("request", true) => Some("dropped"),
            ("completed" | "failed", false) => Some("answered"),
            ("completed" | "failed", true) => Some("dropped"),
            _ => None,
        };
        if let Some(outcome) = outcome {
            tx.execute(
                "UPDATE bot_requests SET awaiting = 0, outcome = ?2 WHERE message_id = ?1 AND awaiting = 1",
                params![mail.request_id, outcome],
            )
            .map_err(|error| error.to_string())?;
        }
        tx.commit().map_err(|error| error.to_string())
    })
}

fn finish_request_turn(store: &BotStore, mail: &PendingMail, text: &str) -> Result<(), String> {
    let is_simple_question = store.with_conn(|conn| {
        conn.query_row(
            "SELECT purpose = 'question' AND awaiting = 1 AND NOT EXISTS (
                 SELECT 1 FROM bot_peer_mail WHERE request_id = ?1 AND kind <> 'request'
             ) FROM bot_requests WHERE message_id = ?1",
            [&mail.request_id],
            |row| row.get::<_, bool>(0),
        )
        .map_err(|error| error.to_string())
    })?;
    if is_simple_question {
        if super::connector::should_suppress_outbound_reply(text) {
            return fail_mail(store, mail, "接收方本轮没有可回传的答复");
        }
        let body = automatic_reply_body(text);
        record_peer_reply(
            store,
            &mail.request_id,
            &mail.target_chat,
            &mail.responder_bot,
            PeerReplyKind::Completed,
            &body,
        )?;
    }
    finish_mail(store, mail, None)
}

fn automatic_reply_body(text: &str) -> String {
    let text = text.trim();
    let end = text.floor_char_boundary(text.len().min(12 * 1024));
    let mut body: String = text[..end].chars().take(7900).collect();
    if body.len() < text.len() {
        body.push_str("\n\n［完整答复见来源对话］");
    }
    body
}

async fn advance_mail(
    app: &AppHandle,
    store: &BotStore,
    queue: &OrchestrationQueue,
    mail: &PendingMail,
) -> Result<bool, String> {
    let request = mail.kind == "request";
    let job = queue.get(BOT_EVENT_OWNER, &mail.id).ok();
    if let Some(job) = &job {
        if job.status.is_pending() {
            let state = if job.status == QueueStatus::Running {
                "running"
            } else {
                "queued"
            };
            defer_mail(store, mail, state, None, mail.attempts, 2)?;
            return Ok(mail.state != state);
        }
        if job.status == QueueStatus::Completed {
            if request {
                finish_request_turn(store, mail, job.response.as_deref().unwrap_or_default())?;
            } else {
                finish_mail(store, mail, None)?;
            }
            return Ok(true);
        }
    }

    let conversation = crate::chat::storage::load_conversation(app, &mail.target_chat).ok();
    if let Some(conv) = conversation
        .as_ref()
        .filter(|conv| conv.bot_id.as_deref() == mail.target_bot.as_deref())
    {
        if let Some(position) = conv
            .messages
            .iter()
            .position(|message| message.id == mail.id)
        {
            if !request {
                // The reply itself is already in the transcript, even if the woken model failed.
                finish_mail(store, mail, None)?;
                return Ok(true);
            }
            let answer = conv.messages[position + 1..]
                .iter()
                .take_while(|message| message.role != "user")
                .filter(|message| {
                    message.role == "assistant"
                        && message.stream_outcome.as_deref() == Some("completed")
                })
                .last();
            if let Some(answer) = answer {
                finish_request_turn(store, mail, &answer.content)?;
                return Ok(true);
            }
            fail_mail(
                store,
                mail,
                job.as_ref()
                    .and_then(|job| job.error.as_deref())
                    .unwrap_or("请求已送达，接收方运行未完成"),
            )?;
            return Ok(true);
        }
    }

    if let Some(job) = job {
        fail_mail(
            store,
            mail,
            job.error.as_deref().unwrap_or("协作轮次已中断"),
        )?;
        return Ok(true);
    }
    match crate::chat::orchestration::enqueue_peer_bot_message(
        app,
        mail.target_bot.as_deref(),
        &mail.target_chat,
        &mail.body,
        &mail.id,
    )
    .await
    {
        Ok(_) => defer_mail(store, mail, "queued", None, mail.attempts, 2)?,
        Err(error) if mail.attempts + 1 < MAX_DELIVERY_ATTEMPTS => {
            let delay = 2_i64.pow((mail.attempts + 1) as u32).min(60);
            defer_mail(
                store,
                mail,
                "pending",
                Some(&error),
                mail.attempts + 1,
                delay,
            )?;
        }
        Err(error) => fail_mail(store, mail, &error)?,
    }
    Ok(true)
}

fn fail_mail(store: &BotStore, mail: &PendingMail, reason: &str) -> Result<(), String> {
    if mail.kind == "request" {
        let body = automatic_reply_body(reason);
        if let Err(error) = record_peer_reply(
            store,
            &mail.request_id,
            &mail.target_chat,
            &mail.responder_bot,
            PeerReplyKind::Failed,
            &body,
        ) {
            eprintln!(
                "[bots] could not record failed request {}: {error}",
                mail.id
            );
        }
    }
    finish_mail(store, mail, Some(reason))
}

fn defer_mail(
    store: &BotStore,
    mail: &PendingMail,
    state: &str,
    error: Option<&str>,
    attempts: i64,
    delay: i64,
) -> Result<(), String> {
    store.with_conn(|conn| {
        conn.execute(
            "UPDATE bot_peer_mail SET delivery = ?2, error = ?3, attempts = ?4, next_attempt_at = ?5
             WHERE message_id = ?1",
            params![mail.id, state, error, attempts, now_secs() + delay],
        ).map_err(|error| error.to_string())?;
        Ok(())
    })
}

pub fn spawn_delivery_worker(app: AppHandle) {
    tauri::async_runtime::spawn(async move {
        let Some(bots) = super::try_service(&app) else {
            return;
        };
        let Some(queue) = app.try_state::<OrchestrationQueue>() else {
            return;
        };
        loop {
            match bots.store.direct_pending(32) {
                Ok(batch) => {
                    for row in batch {
                        if let Err(error) =
                            super::direct::advance(&app, &bots.store, &queue, row).await
                        {
                            eprintln!("[bots] direct delivery: {error}");
                        }
                    }
                }
                Err(error) => eprintln!("[bots] read direct outbox: {error}"),
            }
            match pending_mail(&bots.store) {
                Ok(batch) => {
                    for mail in batch {
                        match advance_mail(&app, &bots.store, &queue, &mail).await {
                            Ok(true) => {
                                let _ = app.emit(PEER_CHANGED_EVENT, &mail.request_id);
                            }
                            Ok(false) => {}
                            Err(error) => {
                                eprintln!("[bots] could not settle peer mail {}: {error}", mail.id);
                                let _ = defer_mail(
                                    &bots.store,
                                    &mail,
                                    &mail.state,
                                    Some(&error),
                                    mail.attempts,
                                    30,
                                );
                                let _ = app.emit(PEER_CHANGED_EVENT, &mail.request_id);
                            }
                        }
                    }
                }
                Err(error) => eprintln!("[bots] could not read peer mail: {error}"),
            }
            let has_pending = bots.store.with_conn(|conn| {
                conn.query_row(
                    "SELECT EXISTS(SELECT 1 FROM bot_peer_mail m JOIN bot_work_requests r ON r.message_id = m.request_id
                      WHERE m.delivery IN ('pending','queued','running'))",
                    [],
                    |row| row.get::<_, bool>(0),
                ).map_err(|error| error.to_string())
            });
            if has_pending == Ok(false) && bots.store.direct_has_pending() == Ok(false) {
                bots.peer_mail_changed.notified().await;
            } else {
                tokio::select! {
                    _ = tokio::time::sleep(std::time::Duration::from_secs(2)) => {}
                    _ = bots.peer_mail_changed.notified() => {}
                }
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bots::types::{BotCreateInput, BotUpdateInput};

    #[test]
    fn deleting_the_sender_does_not_restart_retired_relays() {
        let directory = tempfile::tempdir().unwrap();
        let store = BotStore::open(directory.path().into()).unwrap();
        let (sender, _) = store
            .create_bot(BotCreateInput {
                name: "Sender".into(),
                ..Default::default()
            })
            .unwrap();
        let (recipient, _) = store
            .create_bot(BotCreateInput {
                name: "Recipient".into(),
                ..Default::default()
            })
            .unwrap();
        store.with_conn(|conn| {
            conn.execute(
                "INSERT INTO bot_requests(message_id, root_key, from_bot_id, to_bot_id, purpose, depth, created_at)
                 VALUES ('retired', 'root_old@source-chat', ?1, ?2, 'question', 1, 1)",
                params![sender.id, recipient.id],
            ).unwrap();
            conn.execute(
                "INSERT INTO bot_peer_mail(message_id, request_id, source_conversation, target_conversation, kind, body)
                 VALUES ('retired', 'retired', 'source-chat', 'target-chat', 'request', 'Retired request')",
                [],
            ).unwrap();
            Ok(())
        }).unwrap();

        assert!(pending_mail(&store).unwrap().is_empty());
        store.delete_bot(&sender.id).unwrap();
        assert!(pending_mail(&store).unwrap().is_empty());
        assert!(peer_request_status(&store, "retired").unwrap().is_none());
    }

    #[test]
    fn handoff_replies_keep_their_route_and_state_across_store_reopen() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().to_path_buf();
        let store = BotStore::open(root.clone()).unwrap();
        let (reviewer, _) = store
            .create_bot(BotCreateInput {
                name: "Reviewer".into(),
                ..Default::default()
            })
            .unwrap();
        let request = admit_peer_send(
            &store,
            &PeerSendArgs {
                from_bot_id: None,
                from_label: None,
                from_conversation_id: "conv_author_draft".into(),
                triggering_message_id: None,
                to_target: reviewer.id.clone(),
                purpose: "handoff".into(),
                subject: "Review the draft".into(),
                body: "Report when the review is done".into(),
                destination: SendDestination::Home,
            },
        )
        .unwrap()
        .unwrap();
        record_peer_request(
            &store,
            "request",
            "conv_author_draft",
            "conv_review",
            &request,
        )
        .unwrap();
        assert!(record_peer_reply(
            &store,
            "request",
            "conv_wrong",
            &reviewer.id,
            PeerReplyKind::Accepted,
            "I will review it"
        )
        .is_err());
        record_peer_reply(
            &store,
            "request",
            "conv_review",
            &reviewer.id,
            PeerReplyKind::Accepted,
            "I will review it",
        )
        .unwrap();
        let status = peer_request_status(&store, "request").unwrap().unwrap();
        assert_eq!(
            (status.phase.as_str(), status.detail.as_deref()),
            ("working", Some("I will review it"))
        );
        assert_eq!(
            pending_mail(&store).unwrap().len(),
            1,
            "Acceptance does not wake the author"
        );

        let reply = || {
            record_peer_reply(
                &store,
                "request",
                "conv_review",
                &reviewer.id,
                PeerReplyKind::Completed,
                "Reviewed. The draft is ready.",
            )
            .unwrap()
        };
        let reply_id = reply();
        assert_eq!(reply(), reply_id);
        drop(store);

        let reopened = BotStore::open(root).unwrap();
        let pending = pending_mail(&reopened).unwrap();
        assert_eq!(pending.len(), 2);
        let result = pending.iter().find(|mail| mail.id == reply_id).unwrap();
        assert!(result.target_bot.is_none());
        assert_eq!(result.target_chat, "conv_author_draft");
        assert!(result.body.contains("Reviewed. The draft is ready."));
        assert_eq!(
            peer_request_status(&reopened, "request")
                .unwrap()
                .unwrap()
                .phase,
            "reply_pending"
        );

        finish_mail(&reopened, result, None).unwrap();
        assert_eq!(
            peer_request_status(&reopened, "request")
                .unwrap()
                .unwrap()
                .phase,
            "completed"
        );
        assert!(record_peer_reply(
            &reopened,
            "request",
            "conv_review",
            &reviewer.id,
            PeerReplyKind::Progress,
            "Late update"
        )
        .is_err());
    }

    #[test]
    fn automation_handoff_replies_settle_without_a_chat_delivery() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().to_path_buf();
        let store = BotStore::open(root.clone()).unwrap();
        let (bot, _) = store
            .create_bot(BotCreateInput {
                name: "Reviewer".into(),
                ..Default::default()
            })
            .unwrap();
        let source = "auto_radar__37dae51b-c943-4a00-a2fd-9b3790b128ae";
        let request = admit_peer_send(
            &store,
            &PeerSendArgs {
                from_bot_id: None,
                from_label: Some("Automation".into()),
                from_conversation_id: source.into(),
                triggering_message_id: None,
                to_target: bot.id.clone(),
                purpose: "handoff".into(),
                subject: "Review".into(),
                body: "Report the result".into(),
                destination: SendDestination::Home,
            },
        )
        .unwrap()
        .unwrap();
        record_peer_request(&store, "handoff", source, "conv_review", &request).unwrap();
        let original = pending_mail(&store).unwrap().pop().unwrap();
        finish_mail(&store, &original, None).unwrap();
        record_peer_reply(
            &store,
            "handoff",
            "conv_review",
            &bot.id,
            PeerReplyKind::NeedsInput,
            "Please confirm the title",
        )
        .unwrap();
        let status = automation_handoff_status(&store, source, "handoff")
            .unwrap()
            .unwrap();
        assert_eq!(
            (status.phase.as_str(), status.detail.as_deref()),
            ("needs_input", Some("Please confirm the title")),
        );
        let reply_id = record_peer_reply(
            &store,
            "handoff",
            "conv_review",
            &bot.id,
            PeerReplyKind::Completed,
            "Review complete",
        )
        .unwrap();
        assert_eq!(
            peer_request_status(&store, "handoff")
                .unwrap()
                .unwrap()
                .phase,
            "completed",
        );
        assert!(pending_mail(&store).unwrap().is_empty());
        let other_run = automation_handoff_origin("radar", &Uuid::new_v4().to_string());
        assert!(automation_handoff_status(&store, &other_run, "handoff")
            .unwrap()
            .is_none());

        // A reply already persisted by the old version, before its chat delivery was rejected.
        store.with_conn(|conn| {
            conn.execute(
                "UPDATE bot_peer_mail SET delivery = 'failed', error = ?2, body = ?3 WHERE message_id = ?1",
                params![reply_id, format!("Invalid conversation id: {source}"),
                    "[工作会话咨询回执]\n\n<peer_bot_reply from=\"Reviewer\">\nReview complete\n</peer_bot_reply>"],
            ).map(|_| ()).map_err(|error| error.to_string())
        }).unwrap();
        drop(store);
        for _ in 0..2 {
            let reopened = BotStore::open(root.clone()).unwrap();
            let status = automation_handoff_status(&reopened, source, "handoff")
                .unwrap()
                .unwrap();
            assert_eq!(
                (status.phase.as_str(), status.detail.as_deref()),
                ("completed", Some("Review complete")),
            );
            assert!(pending_mail(&reopened).unwrap().is_empty());
        }
    }

    #[test]
    fn work_requests_guard_depth_and_paused_bots_and_status_is_quiet() {
        let dir = tempfile::tempdir().unwrap();
        let store = BotStore::open(dir.path().to_path_buf()).unwrap();
        let (bot_a, _) = store
            .create_bot(BotCreateInput {
                name: "运营管家".into(),
                ..Default::default()
            })
            .unwrap();
        let (bot_b, _) = store
            .create_bot(BotCreateInput {
                name: "研发管家".into(),
                ..Default::default()
            })
            .unwrap();

        // 1. Self-send rejected
        let self_err = admit_peer_send(
            &store,
            &PeerSendArgs {
                from_bot_id: Some(bot_a.id.clone()),
                from_label: None,
                from_conversation_id: "conv_a".into(),
                triggering_message_id: None,
                to_target: "运营管家".into(),
                purpose: "question".into(),
                subject: "自问".into(),
                body: "测试".into(),
                destination: SendDestination::Home,
            },
        )
        .unwrap_err();
        assert!(self_err.contains("bot_self"));

        // Status succeeds only after writing an actual, silent item comment.
        let mut status_args = PeerSendArgs {
            from_bot_id: Some(bot_a.id.clone()),
            from_label: None,
            from_conversation_id: "conv_a".into(),
            triggering_message_id: None,
            to_target: "研发管家".into(),
            purpose: "status".into(),
            subject: "进展同步".into(),
            body: "海报素材已就绪".into(),
            destination: SendDestination::Home,
        };
        assert!(admit_peer_send(&store, &status_args).is_err());
        status_args.destination = SendDestination::Item(999);
        assert!(admit_peer_send(&store, &status_args).is_err());
        let item = items::save_item(
            &store,
            &bot_b.id,
            "conv_b",
            items::SaveBotItemArgs {
                title: Some("整理素材".into()),
                done_means: Some("交付海报素材".into()),
                actor: json!({ "kind": "bot", "id": bot_b.id }),
                ..Default::default()
            },
        )
        .unwrap();
        status_args.destination = SendDestination::Item(item.number);
        let status = admit_peer_send(&store, &status_args).unwrap();
        assert!(
            matches!(status, Err(r) if r.status == "recorded_quietly" && r.message_id.is_none())
        );
        let detail = items::get_item_detail(&store, &bot_b.id, item.number).unwrap();
        assert!(detail.events.iter().any(|event| event.kind == "commented"
            && event.data["body"]
                .as_str()
                .is_some_and(|body| body.contains("海报素材已就绪"))));
        assert!(pending_mail(&store).unwrap().is_empty());

        // 3. Chain depth cap (> 4) enforced
        let mut parent_msg_id: Option<String> = None;
        for step in 1..=MAX_PEER_CHAIN_DEPTH {
            let to = if step % 2 == 1 {
                "研发管家"
            } else {
                "运营管家"
            };
            let admitted = admit_peer_send(
                &store,
                &PeerSendArgs {
                    from_bot_id: None,
                    from_label: None,
                    from_conversation_id: format!("conv_{step}"),
                    triggering_message_id: parent_msg_id.clone(),
                    to_target: to.into(),
                    purpose: "question".into(),
                    subject: format!("链路第 {step} 跳"),
                    body: "请确认参数".into(),
                    destination: SendDestination::Home,
                },
            )
            .unwrap()
            .ok()
            .unwrap();
            assert_eq!(admitted.depth, step);
            let msg_id = format!("msg_hop_{step}");
            record_peer_request(&store, &msg_id, "conv", "target", &admitted).unwrap();
            parent_msg_id = Some(msg_id);
        }

        // Hop 5 must be blocked by loop_guard_depth!
        let hop5_err = admit_peer_send(
            &store,
            &PeerSendArgs {
                from_bot_id: None,
                from_label: None,
                from_conversation_id: "conv_5".into(),
                triggering_message_id: parent_msg_id,
                to_target: "研发管家".into(),
                purpose: "question".into(),
                subject: "第 5 跳越界".into(),
                body: "越界测试".into(),
                destination: SendDestination::Home,
            },
        )
        .unwrap_err();
        assert!(hop5_err.contains("loop_guard_depth"));

        // 4. Paused Bot rejected
        store
            .update_bot(
                &bot_b.id,
                BotUpdateInput {
                    paused: Some(true),
                    ..Default::default()
                },
            )
            .unwrap();
        let paused_err = admit_peer_send(
            &store,
            &PeerSendArgs {
                from_bot_id: Some(bot_a.id),
                from_label: None,
                from_conversation_id: "conv_a".into(),
                triggering_message_id: None,
                to_target: "研发管家".into(),
                purpose: "handoff".into(),
                subject: "暂停测试".into(),
                body: "应被拒收".into(),
                destination: SendDestination::Home,
            },
        )
        .unwrap_err();
        assert!(paused_err.contains("bot_paused"));
    }

    #[test]
    fn ordinary_and_cli_conversations_can_handoff_ask_and_rate_limit_cleanly() {
        let dir = tempfile::tempdir().unwrap();
        let store = BotStore::open(dir.path().to_path_buf()).unwrap();
        let (bot, _) = store
            .create_bot(BotCreateInput {
                name: "日常全能助理".into(),
                ..Default::default()
            })
            .unwrap();

        // `@name` resolution + ordinary conversation (`from_bot_id: None`) handoff
        let admitted = admit_peer_send(
            &store,
            &PeerSendArgs {
                from_bot_id: None,
                from_label: Some("登录模块重构".into()),
                from_conversation_id: "conv_work_1".into(),
                triggering_message_id: None,
                to_target: "@日常全能助理".into(),
                purpose: "handoff".into(),
                subject: "整理接口文档并盯测试验收".into(),
                body: "登录接口已调通，请接手整理文档并跟进回归验收。".into(),
                destination: SendDestination::Home,
            },
        )
        .unwrap()
        .expect("should admit ordinary conversation handoff");
        assert_eq!(admitted.to_bot_id, bot.id);
        assert!(admitted
            .formatted_prompt
            .starts_with("[工作会话协同请求 · 来自对话「登录模块重构」(conv: `conv_work_1`) · 类型：handoff · 主题：整理接口文档并盯测试验收]"));
        record_peer_request(&store, "msg_ord_1", "conv_work_1", "conv_bot", &admitted).unwrap();

        // Duplicate identical handoff within 120s returns `deduplicated`
        let dup = admit_peer_send(
            &store,
            &PeerSendArgs {
                from_bot_id: None,
                from_label: Some("登录模块重构".into()),
                from_conversation_id: "conv_work_1".into(),
                triggering_message_id: None,
                to_target: "日常全能助理".into(),
                purpose: "handoff".into(),
                subject: "整理接口文档并盯测试验收".into(),
                body: "登录接口已调通，请接手整理文档并跟进回归验收。".into(),
                destination: SendDestination::Home,
            },
        )
        .unwrap();
        assert!(matches!(dup, Err(r) if r.status == "deduplicated"));

        // Per-conversation sliding-window rate cap (`MAX_PAIR_WAKEUPS_PER_WINDOW == 6`)
        for idx in 2..=MAX_PAIR_WAKEUPS_PER_WINDOW {
            let adm = admit_peer_send(
                &store,
                &PeerSendArgs {
                    from_bot_id: None,
                    from_label: Some("登录模块重构".into()),
                    from_conversation_id: "conv_work_1".into(),
                    triggering_message_id: None,
                    to_target: "日常全能助理".into(),
                    purpose: "question".into(),
                    subject: format!("追问 #{idx}"),
                    body: format!("问题内容 {idx}"),
                    destination: SendDestination::Home,
                },
            )
            .unwrap()
            .unwrap();
            record_peer_request(
                &store,
                &format!("msg_ord_{idx}"),
                "conv_work_1",
                "conv_bot",
                &adm,
            )
            .unwrap();
        }
        let rate_err = admit_peer_send(
            &store,
            &PeerSendArgs {
                from_bot_id: None,
                from_label: Some("登录模块重构".into()),
                from_conversation_id: "conv_work_1".into(),
                triggering_message_id: None,
                to_target: "日常全能助理".into(),
                purpose: "question".into(),
                subject: "超限追问".into(),
                body: "第 7 次唤醒应被熔断".into(),
                destination: SendDestination::Home,
            },
        )
        .unwrap_err();
        assert!(rate_err.contains("loop_guard_rate"));
        // Prose slash pairs (`线程/Agent`, `输入/output`) and paths inside handoff/reply bodies
        // must pass queue prompt validation without false-positive slash command rejection.
        let slash_admitted = admit_peer_send(
            &store,
            &PeerSendArgs {
                from_bot_id: None,
                from_label: Some("项目编排系统实现分析".into()),
                from_conversation_id: "conv_work_slash".into(),
                triggering_message_id: None,
                to_target: "@日常全能助理".into(),
                purpose: "handoff".into(),
                subject: "撰写线程/Agent 运行层说明".into(),
                body: "`apps/server/src/orchestration-v2` 是线程/Agent 运行层，并核对输入/output 与 /Desktop 路径。".into(),
                destination: SendDestination::Home,
            },
        )
        .unwrap()
        .expect("prose slash in work handoff should be admitted");
        record_peer_request(
            &store,
            "msg_ord_slash",
            "conv_work_slash",
            "conv_bot",
            &slash_admitted,
        )
        .expect("work handoff with prose slash should pass queue submission check");
        record_peer_reply(
            &store,
            "msg_ord_slash",
            "conv_bot",
            &bot.id,
            PeerReplyKind::Completed,
            "已整理线程/Agent 说明并保存到 /Desktop 目录。",
        )
        .expect("work reply with prose slash should pass queue submission check");
    }
}
