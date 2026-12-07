use crate::bots::routing::SendDestination;

use rusqlite::{params, Connection, OptionalExtension, Row, TransactionBehavior};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use super::{now_secs, BotStore};
use crate::bots::peer::{MAX_PAIR_WAKEUPS_PER_WINDOW, MAX_PEER_CHAIN_DEPTH, PAIR_WINDOW_SECS};

pub(crate) const DIRECT_MESSAGE_PREFIX: &str = "msg_dm_";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum DirectKind {
    Question,
    Handoff,
    FollowUp,
    Answer,
    Correction,
    Blocked,
    Progress,
    Acknowledged,
    Completed,
}

impl DirectKind {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Question => "question",
            Self::Handoff => "handoff",
            Self::FollowUp => "follow_up",
            Self::Answer => "answer",
            Self::Correction => "correction",
            Self::Blocked => "blocked",
            Self::Progress => "progress",
            Self::Acknowledged => "acknowledged",
            Self::Completed => "completed",
        }
    }

    fn is_first(self) -> bool {
        matches!(self, Self::Question | Self::Handoff)
    }

    fn is_silent(self) -> bool {
        matches!(self, Self::Progress | Self::Acknowledged)
    }

    fn from_row(row: &Row<'_>, column: usize) -> rusqlite::Result<Self> {
        match row.get::<_, String>(column)?.as_str() {
            "question" => Ok(Self::Question),
            "handoff" => Ok(Self::Handoff),
            "follow_up" => Ok(Self::FollowUp),
            "answer" => Ok(Self::Answer),
            "correction" => Ok(Self::Correction),
            "blocked" => Ok(Self::Blocked),
            "progress" => Ok(Self::Progress),
            "acknowledged" => Ok(Self::Acknowledged),
            "completed" => Ok(Self::Completed),
            _ => Err(rusqlite::Error::InvalidQuery),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum DirectDelivery {
    Pending,
    WaitingPaused,
    NeedsTopic,
    Failed,
    Delivered,
    Silent,
    NeedsHuman,
}

impl DirectDelivery {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::WaitingPaused => "waiting_paused",
            Self::NeedsTopic => "needs_topic",
            Self::Failed => "failed",
            Self::Delivered => "delivered",
            Self::Silent => "silent",
            Self::NeedsHuman => "needs_human",
        }
    }

    fn from_row(row: &Row<'_>, column: usize) -> rusqlite::Result<Self> {
        match row.get::<_, String>(column)?.as_str() {
            "pending" => Ok(Self::Pending),
            "waiting_paused" => Ok(Self::WaitingPaused),
            "needs_topic" => Ok(Self::NeedsTopic),
            "failed" => Ok(Self::Failed),
            "delivered" => Ok(Self::Delivered),
            "silent" => Ok(Self::Silent),
            "needs_human" => Ok(Self::NeedsHuman),
            _ => Err(rusqlite::Error::InvalidQuery),
        }
    }
}

pub(crate) struct DirectSource<'a> {
    pub bot_id: &'a str,
    pub conversation_id: &'a str,
    pub scope_id: &'a str,
    pub operation_key: Option<&'a str>,
}

pub(crate) struct DirectSend<'a> {
    pub target: &'a str,
    pub subject: &'a str,
    pub body: &'a str,
    pub kind: DirectKind,
    pub destination: SendDestination,
    pub causal_message_id: Option<&'a str>,
}

pub(crate) struct DirectSendRoute<'a> {
    pub to_bot_id: &'a str,
    pub target_conversation_id: &'a str,
    pub item_uid: Option<&'a str>,
}

pub(crate) struct DirectReply<'a> {
    pub reply_to: &'a str,
    pub body: &'a str,
    pub kind: DirectKind,
    pub causal_message_id: Option<&'a str>,
    pub required_thread_id: Option<&'a str>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct DirectMessage {
    pub message_id: String,
    pub thread_id: String,
    pub pair_id: String,
    pub reply_to: Option<String>,
    #[serde(rename = "senderBotId")]
    pub from_bot_id: String,
    #[serde(rename = "recipientBotId")]
    pub to_bot_id: String,
    pub source_conversation_id: String,
    pub target_conversation_id: String,
    pub subject: String,
    pub item_uid: Option<String>,
    pub body: String,
    pub kind: DirectKind,
    pub sequence: i64,
    pub created_at: i64,
    #[serde(rename = "deliveryState")]
    pub delivery: DirectDelivery,
    pub error: Option<String>,
    pub binding_version: i64,
    pub round_finished: bool,
    pub has_reply: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub can_retry: bool,
}

#[derive(Debug)]
pub(crate) struct DirectOutbox {
    pub message: DirectMessage,
    pub prompt: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct DirectContact {
    pub bot_id: String,
    pub name: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct DirectPageQuery {
    pub bot_id: String,
    pub peer_bot_id: String,
    pub thread_id: Option<String>,
    pub message_id: Option<String>,
    pub before: Option<i64>,
    pub after: Option<i64>,
    pub limit: Option<u32>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct DirectPage {
    pub messages: Vec<DirectMessage>,
    pub has_earlier: bool,
    pub has_later: bool,
}

const MESSAGE_FIELDS: &str = "m.message_id, m.thread_id, m.pair_id, m.reply_to, m.from_bot_id,
    m.to_bot_id, m.source_conversation_id, o.target_conversation_id, t.subject, t.item_uid,
    m.body, m.kind, m.sequence, m.created_at, o.state, o.error, o.binding_version, o.round_finished,
    EXISTS(SELECT 1 FROM bot_dm_messages r
           WHERE r.reply_to = m.message_id AND r.from_bot_id = m.to_bot_id)";

const MESSAGE_FROM: &str = "FROM bot_dm_messages m
    JOIN bot_dm_threads t ON t.thread_id = m.thread_id
    JOIN bot_dm_outbox o ON o.message_id = m.message_id";

const PENDING_FILTER: &str =
    "(o.state = 'pending' OR (o.state = 'waiting_paused' AND b.paused = 0))";

fn read_message(row: &Row<'_>) -> rusqlite::Result<DirectMessage> {
    Ok(DirectMessage {
        message_id: row.get(0)?,
        thread_id: row.get(1)?,
        pair_id: row.get(2)?,
        reply_to: row.get(3)?,
        from_bot_id: row.get(4)?,
        to_bot_id: row.get(5)?,
        source_conversation_id: row.get(6)?,
        target_conversation_id: row.get(7)?,
        subject: row.get(8)?,
        item_uid: row.get(9)?,
        body: row.get(10)?,
        kind: DirectKind::from_row(row, 11)?,
        sequence: row.get(12)?,
        created_at: row.get(13)?,
        delivery: DirectDelivery::from_row(row, 14)?,
        error: row.get(15)?,
        binding_version: row.get(16)?,
        round_finished: row.get(17)?,
        has_reply: row.get(18)?,
        can_retry: false,
    })
}

fn read_outbox(row: &Row<'_>) -> rusqlite::Result<DirectOutbox> {
    Ok(DirectOutbox {
        message: read_message(row)?,
        prompt: row.get("prompt")?,
    })
}

fn sql_error(error: rusqlite::Error) -> String {
    format!("读取或保存 Bot 私聊失败：{error}")
}

pub(super) fn init_schema(conn: &Connection) -> Result<(), String> {
    conn.execute_batch(
        "BEGIN IMMEDIATE;
         CREATE TABLE IF NOT EXISTS bot_dm_pairs (
             pair_id    TEXT PRIMARY KEY,
             low_bot_id TEXT NOT NULL REFERENCES bots(id) ON DELETE CASCADE,
             high_bot_id TEXT NOT NULL REFERENCES bots(id) ON DELETE CASCADE,
             CHECK(low_bot_id < high_bot_id),
             UNIQUE(low_bot_id, high_bot_id)
         );
         CREATE INDEX IF NOT EXISTS idx_bot_dm_pairs_high ON bot_dm_pairs(high_bot_id);
         CREATE TABLE IF NOT EXISTS bot_dm_threads (
             thread_id TEXT PRIMARY KEY,
             pair_id   TEXT NOT NULL REFERENCES bot_dm_pairs(pair_id) ON DELETE CASCADE,
             subject   TEXT NOT NULL,
             item_uid  TEXT REFERENCES bot_items(uid) ON DELETE SET NULL
         );
         CREATE INDEX IF NOT EXISTS idx_bot_dm_threads_pair ON bot_dm_threads(pair_id);
         CREATE TABLE IF NOT EXISTS bot_dm_bindings (
             thread_id TEXT NOT NULL REFERENCES bot_dm_threads(thread_id) ON DELETE CASCADE,
             bot_id    TEXT NOT NULL REFERENCES bots(id) ON DELETE CASCADE,
             conversation_id TEXT NOT NULL,
             version INTEGER NOT NULL DEFAULT 1,
             reset_sequence INTEGER NOT NULL DEFAULT 0,
             PRIMARY KEY(thread_id, bot_id)
         );
         CREATE TABLE IF NOT EXISTS bot_dm_messages (
             sequence INTEGER PRIMARY KEY AUTOINCREMENT,
             message_id TEXT NOT NULL UNIQUE,
             thread_id TEXT NOT NULL REFERENCES bot_dm_threads(thread_id) ON DELETE CASCADE,
             pair_id TEXT NOT NULL REFERENCES bot_dm_pairs(pair_id) ON DELETE CASCADE,
             reply_to TEXT REFERENCES bot_dm_messages(message_id) ON DELETE CASCADE,
             from_bot_id TEXT NOT NULL REFERENCES bots(id) ON DELETE CASCADE,
             to_bot_id TEXT NOT NULL REFERENCES bots(id) ON DELETE CASCADE,
             source_conversation_id TEXT NOT NULL,
             kind TEXT NOT NULL CHECK(kind IN
                 ('question','handoff','follow_up','answer','correction','blocked','progress','acknowledged','completed')),
             body TEXT NOT NULL,
             created_at INTEGER NOT NULL,
             operation_scope_id TEXT NOT NULL,
             operation_key TEXT,
             operation_fingerprint TEXT,
             hop INTEGER NOT NULL,
             wake_charged INTEGER NOT NULL CHECK(wake_charged IN (0,1)),
             CHECK(from_bot_id <> to_bot_id),
             CHECK((operation_key IS NULL) = (operation_fingerprint IS NULL))
         );
         CREATE UNIQUE INDEX IF NOT EXISTS idx_bot_dm_operation
             ON bot_dm_messages(operation_scope_id, operation_key, from_bot_id)
             WHERE operation_key IS NOT NULL;
         CREATE INDEX IF NOT EXISTS idx_bot_dm_message_pair ON bot_dm_messages(pair_id, sequence);
         CREATE INDEX IF NOT EXISTS idx_bot_dm_message_thread ON bot_dm_messages(thread_id, sequence);
         CREATE INDEX IF NOT EXISTS idx_bot_dm_reply ON bot_dm_messages(reply_to, from_bot_id);
         CREATE INDEX IF NOT EXISTS idx_bot_dm_wakes
             ON bot_dm_messages(pair_id, created_at) WHERE wake_charged = 1;
         CREATE TABLE IF NOT EXISTS bot_dm_outbox (
             message_id TEXT PRIMARY KEY REFERENCES bot_dm_messages(message_id) ON DELETE CASCADE,
             target_conversation_id TEXT NOT NULL,
             binding_version INTEGER NOT NULL,
             prompt TEXT NOT NULL,
             state TEXT NOT NULL CHECK(state IN
                 ('pending','waiting_paused','needs_topic','failed','delivered','silent','needs_human')),
             error TEXT,
             next_attempt_at INTEGER NOT NULL DEFAULT 0,
             round_finished INTEGER NOT NULL DEFAULT 0 CHECK(round_finished IN (0,1))
         );
         CREATE INDEX IF NOT EXISTS idx_bot_dm_outbox_due
             ON bot_dm_outbox(next_attempt_at) WHERE state IN ('pending','waiting_paused');
         COMMIT;",
    )
    .map_err(sql_error)
}

enum Intent<'a> {
    Send(&'a DirectSend<'a>, &'a DirectSendRoute<'a>),
    Reply(&'a DirectReply<'a>),
}

fn send_fingerprint(send: &DirectSend<'_>) -> String {
    let fields = (
        "send",
        send.target,
        send.subject,
        send.body,
        send.kind.as_str(),
        send.destination.item_number(),
        send.destination == SendDestination::NewTopic,
    );
    match send.destination.topic_id() {
        Some(topic_id) => sha256_json(&(fields, topic_id)),
        None => sha256_json(&fields),
    }
}

fn sha256_json(value: &impl Serialize) -> String {
    let data = serde_json::to_vec(value).expect("Bot DM operation fields serialize");
    format!("{:x}", Sha256::digest(data))
}

fn validate_operation_key(key: Option<&str>) -> Result<(), String> {
    if key.is_some_and(|key| key.trim().is_empty() || key.len() > 256) {
        return Err("operation_key 必须非空，且不能超过 256 个 UTF-8 字节。".into());
    }
    Ok(())
}

fn operation_result(
    conn: &Connection,
    source: &DirectSource<'_>,
    fingerprint: &str,
) -> Result<Option<DirectMessage>, String> {
    let Some(key) = source.operation_key else {
        return Ok(None);
    };
    match find_operation(conn, source.scope_id, source.bot_id, key)? {
        Some((_, stored)) if stored != fingerprint => {
            Err("operation_key_conflict：此操作键已用于另一条 Bot 私聊消息。".into())
        }
        Some((message, _)) => Ok(Some(message)),
        None => Ok(None),
    }
}

fn find_operation(
    conn: &Connection,
    scope_id: &str,
    bot_id: &str,
    operation_key: &str,
) -> Result<Option<(DirectMessage, String)>, String> {
    let sql = format!(
        "SELECT {MESSAGE_FIELDS}, m.operation_fingerprint {MESSAGE_FROM}
         WHERE m.operation_scope_id = ?1 AND m.operation_key = ?2 AND m.from_bot_id = ?3"
    );
    conn.query_row(&sql, params![scope_id, operation_key, bot_id], |row| {
        Ok((
            read_message(row)?,
            row.get::<_, String>("operation_fingerprint")?,
        ))
    })
    .optional()
    .map_err(sql_error)
}

struct Destination {
    thread_id: String,
    pair_id: String,
    bot_id: String,
    conversation_id: String,
    binding_version: i64,
    subject: String,
    item_uid: Option<String>,
    reply_to: Option<String>,
    inherited_hop: i64,
}

fn sorted_pair<'a>(a: &'a str, b: &'a str) -> (&'a str, &'a str) {
    if a < b {
        (a, b)
    } else {
        (b, a)
    }
}

fn start_thread(
    tx: &Connection,
    source: &DirectSource<'_>,
    send: &DirectSend<'_>,
    thread_id: &str,
    route: &DirectSendRoute<'_>,
) -> Result<Destination, String> {
    if !send.kind.is_first() || source.bot_id == route.to_bot_id {
        return Err("需要向另一位 Bot 发起提问或移交。".into());
    }
    if send
        .destination
        .topic_id()
        .is_some_and(|id| id != route.target_conversation_id)
    {
        return Err("接收话题与指定话题不一致".into());
    }
    if let Some(number) = send.destination.item_number() {
        let owned = tx
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM bot_items WHERE uid = ?1 AND owner_bot_id = ?2 AND number = ?3 AND conversation_id = ?4)",
                params![route.item_uid, route.to_bot_id, number, route.target_conversation_id],
                |row| row.get::<_, bool>(0),
            )
            .map_err(sql_error)?;
        if !owned {
            return Err("找不到属于收件 Bot 的事项。".into());
        }
    }
    let (low, high) = sorted_pair(source.bot_id, route.to_bot_id);
    tx.execute(
        "INSERT INTO bot_dm_pairs(pair_id, low_bot_id, high_bot_id) VALUES (?1, ?2, ?3)
         ON CONFLICT(low_bot_id, high_bot_id) DO NOTHING",
        params![format!("dm_pair_{}", Uuid::new_v4()), low, high],
    )
    .map_err(sql_error)?;
    let pair_id: String = tx
        .query_row(
            "SELECT pair_id FROM bot_dm_pairs WHERE low_bot_id = ?1 AND high_bot_id = ?2",
            params![low, high],
            |row| row.get(0),
        )
        .map_err(sql_error)?;
    tx.execute(
        "INSERT INTO bot_dm_threads(thread_id, pair_id, subject, item_uid) VALUES (?1, ?2, ?3, ?4)",
        params![thread_id, pair_id, send.subject, route.item_uid],
    )
    .map_err(sql_error)?;
    tx.execute(
        "INSERT INTO bot_dm_bindings(thread_id, bot_id, conversation_id) VALUES (?1, ?2, ?3), (?1, ?4, ?5)",
        params![thread_id, source.bot_id, source.conversation_id, route.to_bot_id, route.target_conversation_id],
    )
    .map_err(sql_error)?;
    Ok(Destination {
        thread_id: thread_id.into(),
        pair_id,
        bot_id: route.to_bot_id.into(),
        conversation_id: route.target_conversation_id.into(),
        binding_version: 1,
        subject: send.subject.into(),
        item_uid: route.item_uid.map(str::to_owned),
        reply_to: None,
        inherited_hop: 0,
    })
}

fn reply_destination(
    tx: &Connection,
    source: &DirectSource<'_>,
    reply: &DirectReply<'_>,
) -> Result<Destination, String> {
    if reply.kind.is_first() {
        return Err("请选择有效的私聊回复类型。".into());
    }
    tx.query_row(
        "SELECT m.thread_id, m.pair_id, target.bot_id, target.conversation_id, target.version,
                t.subject, t.item_uid, CASE WHEN m.sequence > origin.reset_sequence THEN m.hop ELSE 0 END
         FROM bot_dm_messages m
         JOIN bot_dm_threads t ON t.thread_id = m.thread_id
         JOIN bot_dm_bindings origin ON origin.thread_id = t.thread_id AND origin.bot_id = ?2
         JOIN bot_dm_bindings target ON target.thread_id = t.thread_id AND target.bot_id <> ?2
         WHERE m.message_id = ?1 AND origin.conversation_id = ?3
           AND (?4 IS NULL OR m.thread_id = ?4)",
        params![reply.reply_to, source.bot_id, source.conversation_id, reply.required_thread_id],
        |row| {
            Ok(Destination {
                thread_id: row.get(0)?,
                pair_id: row.get(1)?,
                bot_id: row.get(2)?,
                conversation_id: row.get(3)?,
                binding_version: row.get(4)?,
                subject: row.get(5)?,
                item_uid: row.get(6)?,
                reply_to: Some(reply.reply_to.to_owned()),
                inherited_hop: row.get(7)?,
            })
        },
    )
    .optional()
    .map_err(sql_error)?
    .ok_or_else(|| "这条 Bot 私聊消息未绑定到当前话题或选中的往来。".into())
}

fn causal_hop(
    tx: &Connection,
    source: &DirectSource<'_>,
    causal_message_id: Option<&str>,
    reply_thread_id: Option<&str>,
) -> Result<i64, String> {
    let Some(id) = causal_message_id else {
        return Ok(0);
    };
    Ok(tx
        .query_row(
            "SELECT m.hop FROM bot_dm_messages m JOIN bot_dm_outbox o USING (message_id)
         WHERE m.message_id = ?1 AND m.to_bot_id = ?2 AND o.target_conversation_id = ?3
           AND (?4 IS NULL OR m.thread_id = ?4)",
            params![id, source.bot_id, source.conversation_id, reply_thread_id],
            |row| row.get(0),
        )
        .optional()
        .map_err(sql_error)?
        .unwrap_or(0))
}

fn quote_thread(
    conn: &Connection,
    id: &str,
    bot_id: &str,
    conversation_id: &str,
) -> Result<String, String> {
    conn.query_row(
        "SELECT m.thread_id FROM bot_dm_messages m JOIN bot_dm_bindings b USING (thread_id)
         WHERE m.message_id = ?1 AND b.bot_id = ?2 AND b.conversation_id = ?3",
        params![id, bot_id, conversation_id],
        |row| row.get(0),
    )
    .optional()
    .map_err(sql_error)?
    .ok_or_else(|| "这条 Bot 私聊消息未绑定到当前话题。".into())
}

fn wake_delivery(
    tx: &Connection,
    destination: &Destination,
    kind: DirectKind,
    hop: i64,
    now: i64,
) -> Result<(DirectDelivery, Option<String>), String> {
    if kind.is_silent() {
        return Ok((DirectDelivery::Silent, None));
    }
    if hop > MAX_PEER_CHAIN_DEPTH {
        return Ok((
            DirectDelivery::NeedsHuman,
            Some("已达到自动往返上限，请在原话题中继续。".into()),
        ));
    }
    let wakes: i64 = tx
        .query_row(
            "SELECT count(*) FROM bot_dm_messages
             WHERE pair_id = ?1 AND wake_charged = 1 AND created_at >= ?2",
            params![destination.pair_id, now - PAIR_WINDOW_SECS],
            |row| row.get(0),
        )
        .map_err(sql_error)?;
    if wakes >= MAX_PAIR_WAKEUPS_PER_WINDOW {
        return Ok((
            DirectDelivery::NeedsHuman,
            Some("双方的唤醒次数已达上限，请在稍后继续。".into()),
        ));
    }
    let paused = tx
        .query_row(
            "SELECT paused FROM bots WHERE id = ?1",
            [&destination.bot_id],
            |row| row.get::<_, bool>(0),
        )
        .map_err(sql_error)?;
    Ok((
        if paused {
            DirectDelivery::WaitingPaused
        } else {
            DirectDelivery::Pending
        },
        None,
    ))
}

impl BotStore {
    pub(crate) fn direct_find_send(
        &self,
        source: &DirectSource<'_>,
        send: &DirectSend<'_>,
    ) -> Result<Option<DirectMessage>, String> {
        validate_operation_key(source.operation_key)?;
        if source.operation_key.is_none() {
            return Ok(None);
        }
        self.with_conn(|conn| operation_result(conn, source, &send_fingerprint(send)))
    }

    pub(crate) fn direct_send(
        &self,
        source: &DirectSource<'_>,
        send: &DirectSend<'_>,
        route: &DirectSendRoute<'_>,
        build_prompt: impl FnOnce(&DirectMessage) -> Result<String, String>,
    ) -> Result<DirectMessage, String> {
        self.direct_write(source, Intent::Send(send, route), build_prompt)
    }

    pub(crate) fn direct_reply(
        &self,
        source: &DirectSource<'_>,
        reply: &DirectReply<'_>,
        build_prompt: impl FnOnce(&DirectMessage) -> Result<String, String>,
    ) -> Result<DirectMessage, String> {
        self.direct_write(source, Intent::Reply(reply), build_prompt)
    }

    fn direct_write(
        &self,
        source: &DirectSource<'_>,
        intent: Intent<'_>,
        build_prompt: impl FnOnce(&DirectMessage) -> Result<String, String>,
    ) -> Result<DirectMessage, String> {
        validate_operation_key(source.operation_key)?;
        self.with_conn(|conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate).map_err(sql_error)?;
            let (kind, body, fingerprint, causal_message_id) = match &intent {
                Intent::Send(send, _) => (send.kind, send.body, send_fingerprint(send), send.causal_message_id),
                Intent::Reply(reply) => (
                    reply.kind,
                    reply.body,
                    sha256_json(&("reply", reply.reply_to, reply.body, reply.kind.as_str())),
                    reply.causal_message_id,
                ),
            };
            if let Some(message) = operation_result(&tx, source, &fingerprint)? {
                return Ok(message);
            }
            let message_id = format!("{DIRECT_MESSAGE_PREFIX}{}", Uuid::new_v4());
            let destination = match intent {
                Intent::Send(send, route) => start_thread(&tx, source, send, &message_id, route)?,
                Intent::Reply(reply) => reply_destination(&tx, source, reply)?,
            };
            let reply_thread_id = destination.reply_to.as_ref().map(|_| destination.thread_id.as_str());
            let hop = destination.inherited_hop.max(causal_hop(&tx, source, causal_message_id, reply_thread_id)?)
                + i64::from(!kind.is_silent());
            let now = now_secs();
            let (delivery, error) = wake_delivery(&tx, &destination, kind, hop, now)?;
            let wake_charged = matches!(delivery, DirectDelivery::Pending | DirectDelivery::WaitingPaused);
            tx.execute(
                "INSERT INTO bot_dm_messages
                 (message_id, thread_id, pair_id, reply_to, from_bot_id, to_bot_id, source_conversation_id,
                  kind, body, created_at, operation_scope_id, operation_key, operation_fingerprint, hop, wake_charged)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)",
                params![message_id, destination.thread_id, destination.pair_id, destination.reply_to,
                    source.bot_id, destination.bot_id, source.conversation_id, kind.as_str(), body, now,
                    source.scope_id, source.operation_key, source.operation_key.map(|_| &fingerprint), hop, wake_charged],
            )
            .map_err(sql_error)?;
            let message = DirectMessage {
                message_id,
                thread_id: destination.thread_id,
                pair_id: destination.pair_id,
                reply_to: destination.reply_to,
                from_bot_id: source.bot_id.into(),
                to_bot_id: destination.bot_id,
                source_conversation_id: source.conversation_id.into(),
                target_conversation_id: destination.conversation_id,
                subject: destination.subject,
                item_uid: destination.item_uid,
                body: body.into(),
                kind,
                sequence: tx.last_insert_rowid(),
                created_at: now,
                delivery,
                error,
                binding_version: destination.binding_version,
                round_finished: false,
                has_reply: false,
                can_retry: false,
            };
            let prompt = build_prompt(&message)?;
            tx.execute(
                "INSERT INTO bot_dm_outbox(message_id, target_conversation_id, binding_version, prompt, state, error)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![message.message_id, message.target_conversation_id, message.binding_version, prompt,
                    message.delivery.as_str(), message.error],
            )
            .map_err(sql_error)?;
            tx.commit().map_err(sql_error)?;
            Ok(message)
        })
    }

    pub(crate) fn direct_message(&self, id: &str) -> Result<Option<DirectMessage>, String> {
        self.with_conn(|conn| {
            conn.query_row(
                &format!("SELECT {MESSAGE_FIELDS} {MESSAGE_FROM} WHERE m.message_id = ?1"),
                [id],
                read_message,
            )
            .optional()
            .map_err(sql_error)
        })
    }

    pub(crate) fn direct_operation_receipt(
        &self,
        scope_id: &str,
        bot_id: &str,
        operation_key: &str,
    ) -> Result<Option<DirectMessage>, String> {
        self.with_conn(|conn| {
            Ok(find_operation(conn, scope_id, bot_id, operation_key)?.map(|(message, _)| message))
        })
    }

    pub(crate) fn direct_outbox(&self, id: &str) -> Result<Option<DirectOutbox>, String> {
        self.with_conn(|conn| {
            conn.query_row(
                &format!(
                    "SELECT {MESSAGE_FIELDS}, o.prompt {MESSAGE_FROM} WHERE m.message_id = ?1"
                ),
                [id],
                read_outbox,
            )
            .optional()
            .map_err(sql_error)
        })
    }

    pub(crate) fn direct_pending(&self, limit: u32) -> Result<Vec<DirectOutbox>, String> {
        self.with_conn(|conn| {
            let mut stmt = conn
                .prepare_cached(&format!(
                    "SELECT {MESSAGE_FIELDS}, o.prompt {MESSAGE_FROM}
                 JOIN bots b ON b.id = m.to_bot_id
                 WHERE o.state IN ('pending','waiting_paused') AND {PENDING_FILTER}
                   AND o.next_attempt_at <= ?1
                 ORDER BY o.next_attempt_at, m.sequence LIMIT ?2"
                ))
                .map_err(sql_error)?;
            let rows = stmt
                .query_map(params![now_secs(), limit], read_outbox)
                .map_err(sql_error)?;
            rows.collect::<rusqlite::Result<Vec<_>>>()
                .map_err(sql_error)
        })
    }

    pub(crate) fn direct_has_pending(&self) -> Result<bool, String> {
        self.with_conn(|conn| {
            conn.query_row(
                &format!(
                    "SELECT EXISTS(SELECT 1 FROM bot_dm_outbox o
                     JOIN bot_dm_messages m USING (message_id) JOIN bots b ON b.id = m.to_bot_id
                     WHERE {PENDING_FILTER})"
                ),
                [],
                |row| row.get(0),
            )
            .map_err(sql_error)
        })
    }

    pub(crate) fn direct_resume(&self, bot_id: &str) -> Result<(), String> {
        self.with_conn(|conn| {
            conn.execute(
                "UPDATE bot_dm_outbox SET state = 'pending', next_attempt_at = 0
                 WHERE state = 'waiting_paused' AND message_id IN (
                     SELECT m.message_id FROM bot_dm_messages m JOIN bots b ON b.id = m.to_bot_id
                     WHERE m.to_bot_id = ?1 AND b.paused = 0
                 )",
                [bot_id],
            )
            .map(|_| ())
            .map_err(sql_error)
        })
    }

    pub(crate) fn direct_set_delivery(
        &self,
        id: &str,
        expected_version: i64,
        state: DirectDelivery,
        error: Option<&str>,
        next_attempt_at: i64,
    ) -> Result<bool, String> {
        if matches!(state, DirectDelivery::Silent | DirectDelivery::NeedsHuman) {
            return Err("该私聊状态只能在保存消息时设置。".into());
        }
        self.with_conn(|conn| {
            conn.execute(
                "UPDATE bot_dm_outbox SET state = ?3, error = ?4, next_attempt_at = ?5
                 WHERE message_id = ?1 AND binding_version = ?2 AND state IN ('pending','waiting_paused')",
                params![id, expected_version, state.as_str(), error, next_attempt_at],
            )
            .map(|updated| updated == 1)
            .map_err(sql_error)
        })
    }

    pub(crate) fn direct_settle_round(&self, id: &str, error: Option<&str>) -> Result<(), String> {
        self.with_conn(|conn| {
            conn.execute(
                "UPDATE bot_dm_outbox SET round_finished = 1, error = ?2
                 WHERE message_id = ?1 AND state = 'delivered' AND (round_finished = 0 OR error IS NOT ?2)",
                params![id, error],
            )
            .map(|_| ())
            .map_err(sql_error)
        })
    }

    pub(crate) fn direct_finish_round(&self, id: &str) -> Result<(), String> {
        self.direct_settle_round(id, None)
    }

    pub(crate) fn direct_clear_round(
        &self,
        id: &str,
        expected_version: i64,
    ) -> Result<bool, String> {
        self.with_conn(|conn| {
            conn.execute(
                "UPDATE bot_dm_outbox SET error = NULL, round_finished = 0
                 WHERE message_id = ?1 AND binding_version = ?2 AND state = 'delivered'",
                params![id, expected_version],
            )
            .map(|updated| updated == 1)
            .map_err(sql_error)
        })
    }

    pub(crate) fn direct_retry(&self, id: &str, expected_version: i64) -> Result<bool, String> {
        self.with_conn(|conn| {
            conn.execute(
                "UPDATE bot_dm_outbox SET state = 'pending', error = NULL, next_attempt_at = 0, round_finished = 0
                 WHERE message_id = ?1 AND binding_version = ?2 AND state = 'failed'",
                params![id, expected_version],
            )
            .map(|updated| updated == 1)
            .map_err(sql_error)
        })
    }

    pub(crate) fn direct_rebind(
        &self,
        id: &str,
        expected_version: i64,
        new_chat: &str,
    ) -> Result<bool, String> {
        self.with_conn(|conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate).map_err(sql_error)?;
            let blocked = tx.query_row(
                "SELECT m.thread_id, m.to_bot_id FROM bot_dm_messages m JOIN bot_dm_outbox o USING (message_id)
                 WHERE m.message_id = ?1 AND o.binding_version = ?2 AND o.state = 'needs_topic'",
                params![id, expected_version],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
            )
            .optional()
            .map_err(sql_error)?;
            let Some((thread_id, bot_id)) = blocked else {
                return Ok(false);
            };
            let updated = tx.execute(
                "UPDATE bot_dm_bindings SET conversation_id = ?4, version = version + 1, reset_sequence = 0
                 WHERE thread_id = ?1 AND bot_id = ?2 AND version = ?3",
                params![thread_id, bot_id, expected_version, new_chat],
            )
            .map_err(sql_error)?;
            if updated != 1 {
                return Ok(false);
            }
            tx.execute(
                "UPDATE bot_dm_outbox
                 SET target_conversation_id = ?4, binding_version = binding_version + 1,
                     state = 'pending', error = NULL, next_attempt_at = 0, round_finished = 0
                 WHERE binding_version = ?3 AND state IN ('needs_topic','pending','waiting_paused','failed')
                   AND message_id IN (SELECT message_id FROM bot_dm_messages WHERE thread_id = ?1 AND to_bot_id = ?2)",
                params![thread_id, bot_id, expected_version, new_chat],
            )
            .map_err(sql_error)?;
            tx.commit().map_err(sql_error)?;
            Ok(true)
        })
    }

    pub(crate) fn direct_check_quote(
        &self,
        id: &str,
        bot_id: &str,
        conversation_id: &str,
    ) -> Result<(), String> {
        self.with_conn(|conn| quote_thread(conn, id, bot_id, conversation_id).map(|_| ()))
    }

    pub(crate) fn direct_reset(
        &self,
        id: &str,
        bot_id: &str,
        conversation_id: &str,
    ) -> Result<bool, String> {
        self.with_conn(|conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate).map_err(sql_error)?;
            let thread_id = quote_thread(&tx, id, bot_id, conversation_id)?;
            let updated = tx.execute(
                "UPDATE bot_dm_bindings AS b
                 SET reset_sequence = (SELECT max(sequence) FROM bot_dm_messages WHERE thread_id = b.thread_id)
                 WHERE b.thread_id = ?1 AND b.bot_id = ?2",
                params![thread_id, bot_id],
            )
            .map_err(sql_error)?;
            tx.commit().map_err(sql_error)?;
            Ok(updated == 1)
        })
    }

    pub(crate) fn direct_contacts(&self, bot_id: &str) -> Result<Vec<DirectContact>, String> {
        self.with_conn(|conn| {
            let mut stmt = conn
                .prepare_cached(
                    "SELECT b.id, b.name FROM (
                     SELECT high_bot_id AS id FROM bot_dm_pairs WHERE low_bot_id = ?1
                     UNION ALL
                     SELECT low_bot_id AS id FROM bot_dm_pairs WHERE high_bot_id = ?1
                 ) p JOIN bots b USING (id) ORDER BY b.name COLLATE NOCASE, b.id",
                )
                .map_err(sql_error)?;
            let rows = stmt
                .query_map([bot_id], |row| {
                    Ok(DirectContact {
                        bot_id: row.get(0)?,
                        name: row.get(1)?,
                    })
                })
                .map_err(sql_error)?;
            rows.collect::<rusqlite::Result<Vec<_>>>()
                .map_err(sql_error)
        })
    }

    pub(crate) fn direct_page(&self, query: &DirectPageQuery) -> Result<DirectPage, String> {
        if query.before.is_some() && query.after.is_some() {
            return Err("请选择向前或向后加载私聊消息。".into());
        }
        let limit = query.limit.unwrap_or(50).clamp(1, 100);
        self.with_conn(|conn| {
            let tx = conn.transaction().map_err(sql_error)?;
            let (low, high) = sorted_pair(&query.bot_id, &query.peer_bot_id);
            let pair_id = tx
                .query_row(
                    "SELECT pair_id FROM bot_dm_pairs WHERE low_bot_id = ?1 AND high_bot_id = ?2",
                    params![low, high],
                    |row| row.get::<_, String>(0),
                )
                .optional()
                .map_err(sql_error)?;
            let Some(pair_id) = pair_id else {
                if query.message_id.is_some() || query.thread_id.is_some() {
                    return Err("找不到双方的私聊记录。".into());
                }
                return Ok(DirectPage { messages: Vec::new(), has_earlier: false, has_later: false });
            };
            let scope = PageScope { pair_id: &pair_id, thread_id: query.thread_id.as_deref() };
            let anchor = query.message_id.as_deref().map(|id| {
                tx.query_row(
                    &format!("SELECT m.sequence FROM bot_dm_messages m WHERE {} AND m.message_id = ?3", scope.filter()),
                    params![scope.pair_id, scope.thread_id, id],
                    |row| row.get::<_, i64>(0),
                )
                .optional()
                .map_err(sql_error)?
                .ok_or_else(|| "找不到此私聊中的指定消息。".to_owned())
            })
            .transpose()?;
            let messages = if let Some(before) = query.before {
                page_slice(&tx, &scope, before, false, limit)?
            } else if let Some(after) = query.after {
                page_slice(&tx, &scope, after, true, limit)?
            } else if let Some(anchor) = anchor {
                let mut earlier = page_slice(&tx, &scope, anchor, false, limit / 2)?;
                let remaining = limit - earlier.len() as u32;
                earlier.extend(page_slice(&tx, &scope, anchor - 1, true, remaining)?);
                earlier
            } else {
                page_slice(&tx, &scope, i64::MAX, false, limit)?
            };
            let has_earlier = if let Some(message) = messages.first() {
                has_page(&tx, &scope, message.sequence, false)?
            } else {
                false
            };
            let has_later = if let Some(message) = messages.last() {
                has_page(&tx, &scope, message.sequence, true)?
            } else {
                false
            };
            Ok(DirectPage { messages, has_earlier, has_later })
        })
    }
}

struct PageScope<'a> {
    pair_id: &'a str,
    thread_id: Option<&'a str>,
}

impl PageScope<'_> {
    fn filter(&self) -> &'static str {
        if self.thread_id.is_some() {
            "m.pair_id = ?1 AND m.thread_id = ?2"
        } else {
            "m.pair_id = ?1 AND ?2 IS NULL"
        }
    }
}

fn page_slice(
    tx: &Connection,
    scope: &PageScope<'_>,
    cursor: i64,
    after: bool,
    limit: u32,
) -> Result<Vec<DirectMessage>, String> {
    let (comparison, order) = if after { (">", "ASC") } else { ("<", "DESC") };
    let mut stmt = tx
        .prepare_cached(&format!(
            "SELECT {MESSAGE_FIELDS} {MESSAGE_FROM}
         WHERE {} AND m.sequence {comparison} ?3 ORDER BY m.sequence {order} LIMIT ?4",
            scope.filter()
        ))
        .map_err(sql_error)?;
    let rows = stmt
        .query_map(
            params![scope.pair_id, scope.thread_id, cursor, limit],
            read_message,
        )
        .map_err(sql_error)?;
    let mut messages = rows
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(sql_error)?;
    if !after {
        messages.reverse();
    }
    Ok(messages)
}

fn has_page(
    tx: &Connection,
    scope: &PageScope<'_>,
    cursor: i64,
    after: bool,
) -> Result<bool, String> {
    let comparison = if after { ">" } else { "<" };
    tx.query_row(
        &format!(
            "SELECT EXISTS(SELECT 1 FROM bot_dm_messages m WHERE {} AND m.sequence {comparison} ?3)",
            scope.filter()
        ),
        params![scope.pair_id, scope.thread_id, cursor],
        |row| row.get(0),
    )
    .map_err(sql_error)
}

#[cfg(test)]
#[path = "direct_store_tests.rs"]
mod tests;
