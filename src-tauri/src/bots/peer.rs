//! Bot collaboration (`@Bot` & `bot_send`) across ordinary chats, local CLI agents, and peer Bots,
//! guarded by 4-layer anti-ping-pong loop protection.
//!
//! 1. `bot_self`: forbids sending a message to the same Bot.
//! 2. `bot_paused`: refuses delivery if target Bot is paused.
//! 3. `send_key` idempotency: deduplicates identical pending requests from the same turn/conversation.
//! 4. Chain depth (`depth <= 4`) + sliding-window pair/conversation rate limit (`<= 6` wakeups per 10m).
//! 5. `status` purpose NEVER wakes the target Bot — it only appends a note to the referenced Item!

use rusqlite::{params, OptionalExtension};
use serde_json::json;
use sha2::{Digest, Sha256};
use tauri::AppHandle;
use uuid::Uuid;

use super::items;
use super::store::{hex_prefix, now_secs, BotStore};

pub const MAX_PEER_CHAIN_DEPTH: i64 = 4;
pub const PAIR_WINDOW_SECS: i64 = 600;
pub const MAX_PAIR_WAKEUPS_PER_WINDOW: i64 = 6;

#[derive(Debug, Clone)]
pub struct PeerSendArgs {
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
    pub item_number: Option<i64>,
    pub new_topic: bool,
}

#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PeerSendReceipt {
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

pub fn admit_peer_send(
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
        if let Some(num) = args.item_number {
            let actor = match sender_bot_id.as_deref() {
                Some(bot_id) => json!({ "kind": "peer_bot", "id": bot_id, "name": sender_name }),
                None => json!({
                    "kind": "conversation",
                    "id": args.from_conversation_id,
                    "name": sender_name,
                }),
            };
            let _ = items::add_comment(
                store,
                &target.id,
                num,
                &format!("[来自「{}」的状态同步 · {}] {}", sender_name, subject, body),
                &actor,
                false,
                None,
            );
        }
        return Ok(Err(PeerSendReceipt {
            status: "recorded_quietly",
            to_bot_id: target.id,
            to_bot_name: target.name,
            purpose,
            target_conversation_id: None,
            message_id: None,
            note: "status 状态同步已记录，按防打扰规则不会唤醒对方运行。".to_string(),
        }));
    }

    let now = now_secs();
    let send_key_digest = Sha256::digest(
        format!(
            "{}|{}|{}|{}|{}",
            args.from_conversation_id, target.id, purpose, subject, body
        )
        .as_bytes(),
    );
    let send_key = hex_prefix(&send_key_digest, 16);

    let (root_key, next_depth, duplicate_msg_id) = store.with_conn(|conn| {
        // Guard 3: Deduplicate identical awaiting/recent send_key within 120s
        let dup: Option<String> = conn
            .query_row(
                "SELECT message_id FROM bot_requests
                 WHERE send_key = ?1 AND created_at >= ?2 AND COALESCE(outcome, '') != 'dropped'
                 ORDER BY created_at DESC LIMIT 1",
                params![send_key, now - 120],
                |r| r.get(0),
            )
            .optional()
            .map_err(|e| format!("check duplicate send_key: {e}"))?;
        if let Some(existing_id) = dup {
            return Ok((String::new(), 0, Some(existing_id)));
        }

        // Resolve chain depth from triggering incoming message_id if this turn itself was a peer request
        let (root, current_depth) = if let Some(trig_id) = args.triggering_message_id.as_deref() {
            conn.query_row(
                "SELECT root_key, depth FROM bot_requests WHERE message_id = ?1",
                params![trig_id],
                |r| {
                    let raw_root: String = r.get(0)?;
                    let base_root = raw_root
                        .split('@')
                        .next()
                        .unwrap_or(raw_root.as_str())
                        .to_string();
                    Ok((base_root, r.get::<_, i64>(1)?))
                },
            )
            .optional()
            .map_err(|e| format!("query parent peer request: {e}"))?
            .unwrap_or_else(|| (format!("root_{}", Uuid::new_v4()), 0))
        } else {
            (format!("root_{}", Uuid::new_v4()), 0)
        };

        let next_depth = current_depth + 1;
        // Guard 4a: Hard chain depth cap
        if next_depth > MAX_PEER_CHAIN_DEPTH {
            return Err(format!(
                "loop_guard_depth: 跨会话/跨 Bot 连续调用跳数已达上限（>{MAX_PEER_CHAIN_DEPTH}），已拦截防止循环消耗额度；请先向主人汇报现状。"
            ));
        }

        // Guard 4b: Sliding-window rate limit (pair of Bots OR originating conversation -> Bot)
        if let Some(ref s_id) = sender_bot_id {
            let pair_count: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM bot_requests
                     WHERE ((from_bot_id = ?1 AND to_bot_id = ?2) OR (from_bot_id = ?2 AND to_bot_id = ?1))
                       AND purpose IN ('question', 'handoff')
                       AND created_at >= ?3",
                    params![s_id, target.id, now - PAIR_WINDOW_SECS],
                    |r| r.get(0),
                )
                .map_err(|e| format!("count pair peer requests: {e}"))?;
            if pair_count >= MAX_PAIR_WAKEUPS_PER_WINDOW {
                return Err(format!(
                    "loop_guard_rate: 「{}」与「{}」在 10 分钟内互相唤醒已达 {MAX_PAIR_WAKEUPS_PER_WINDOW} 次上限，已自动熔断防乒乓死循环。",
                    sender_name, target.name
                ));
            }
        } else {
            let suffix_pattern = format!("%@{}", args.from_conversation_id);
            let conv_count: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM bot_requests
                     WHERE from_bot_id IS NULL
                       AND to_bot_id = ?1
                       AND root_key LIKE ?2
                       AND purpose IN ('question', 'handoff')
                       AND created_at >= ?3",
                    params![target.id, suffix_pattern, now - PAIR_WINDOW_SECS],
                    |r| r.get(0),
                )
                .map_err(|e| format!("count conversation bot requests: {e}"))?;
            if conv_count >= MAX_PAIR_WAKEUPS_PER_WINDOW {
                return Err(format!(
                    "loop_guard_rate: 当前会话在 10 分钟内唤醒「{}」已达 {MAX_PAIR_WAKEUPS_PER_WINDOW} 次上限，已自动熔断。",
                    target.name
                ));
            }
        }

        Ok((root, next_depth, None))
    })?;

    if let Some(existing_id) = duplicate_msg_id {
        return Ok(Err(PeerSendReceipt {
            status: "deduplicated",
            to_bot_id: target.id,
            to_bot_name: target.name.clone(),
            purpose,
            target_conversation_id: None,
            message_id: Some(existing_id),
            note: format!(
                "已向「{}」发送过相同请求，无需重复发送，请先结束本轮等待回复。",
                target.name
            ),
        }));
    }

    let mode_hint = if purpose == "question" {
        "对方正在等待你的直接答复：请在本轮直接给出准确简洁的结论，宿主会自动把你的本轮答复回传给发起方；不要发送“收到/谢谢”等礼貌客套。"
    } else {
        "这是一项正式移交（handoff）：请直接接手推进；若涉及多步执行、后台任务、等待条件或需主人拍板，请用 bot_items 建立或更新事项卡片跟踪闭环。"
    };
    let formatted_prompt = match sender_bot_id.as_deref() {
        Some(s_id) => format!(
            "[跨数字员工请求 · 来自「{sender_name}」(id: `{s_id}`) · 类型：{purpose} · 主题：{subject}]\n\
             {mode_hint}\n\n\
             <peer_bot_message from=\"{sender_name}\">\n{body}\n</peer_bot_message>"
        ),
        None => format!(
            "[工作会话协同请求 · 来自对话「{sender_name}」(conv: `{conv_id}`) · 类型：{purpose} · 主题：{subject}]\n\
             {mode_hint}\n\n\
             <peer_bot_message from=\"{sender_name}\">\n{body}\n</peer_bot_message>",
            conv_id = args.from_conversation_id
        ),
    };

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

pub fn record_dispatched_peer_request(
    store: &BotStore,
    queued_message_id: &str,
    from_bot_id: Option<&str>,
    from_conversation_id: &str,
    admitted: &AdmittedPeerDelivery,
) -> Result<(), String> {
    let now = now_secs();
    let awaiting = i64::from(admitted.purpose == "question");
    let outcome = if admitted.purpose == "handoff" {
        Some("delivered")
    } else {
        None
    };
    let stored_root = format!("{}@{}", admitted.root_key, from_conversation_id);
    let clean_from_bot = from_bot_id.map(str::trim).filter(|s| !s.is_empty());
    store.with_conn(|conn| {
        conn.execute(
            "INSERT OR REPLACE INTO bot_requests (
                message_id, root_key, from_bot_id, to_bot_id, purpose, depth,
                send_key, awaiting, outcome, created_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            params![
                queued_message_id,
                stored_root,
                clean_from_bot,
                admitted.to_bot_id,
                admitted.purpose,
                admitted.depth,
                admitted.send_key,
                awaiting,
                outcome,
                now,
            ],
        )
        .map_err(|e| format!("insert bot_request: {e}"))?;
        Ok(())
    })
}

pub async fn dispatch_peer_send(
    app: &AppHandle,
    store: &BotStore,
    args: PeerSendArgs,
) -> Result<PeerSendReceipt, String> {
    let admitted = match admit_peer_send(store, &args)? {
        Ok(admitted) => admitted,
        Err(immediate_receipt) => return Ok(immediate_receipt),
    };

    let target_conv = if args.new_topic && admitted.purpose == "handoff" {
        super::create_bot_topic_conversation(
            app,
            &admitted.to_bot_id,
            Some(args.subject.trim().to_string()),
        )
        .await?
    } else {
        super::ensure_home_conversation(app, &admitted.to_bot_id).await?
    };

    let req_id = format!("peer-{}", admitted.send_key);
    let queued_msg_id = crate::chat::orchestration::enqueue_bot_event(
        app,
        &admitted.to_bot_id,
        &target_conv.id,
        &admitted.formatted_prompt,
        &req_id,
        false,
    )
    .await?;

    record_dispatched_peer_request(
        store,
        &queued_msg_id,
        args.from_bot_id.as_deref(),
        &args.from_conversation_id,
        &admitted,
    )?;

    let note = if admitted.purpose == "question" {
        format!(
            "问题已投递给「{}」，对方空闲作答后会自动唤醒本对话，请先结束当前回合等待回复。",
            admitted.to_bot_name
        )
    } else {
        format!(
            "工作已移交给「{}」（目标会话 `{}`），对方将直接接手跟进。",
            admitted.to_bot_name, target_conv.id
        )
    };

    Ok(PeerSendReceipt {
        status: "queued",
        to_bot_id: admitted.to_bot_id,
        to_bot_name: admitted.to_bot_name,
        purpose: admitted.purpose,
        target_conversation_id: Some(target_conv.id),
        message_id: Some(queued_msg_id),
        note,
    })
}

/// When Bot B finishes a turn whose user message was a queued `question` (from either peer Bot A
/// OR an ordinary/CLI conversation), automatically route Bot B's answer back to the caller!
///
/// `assistant_reply_text` is `None` (or blank) when that turn failed, was stopped, or produced
/// no visible text. Those cases must settle too: `awaiting` is only cleared here, so leaving it
/// at 1 means the asking bot waits for a receipt that never arrives.
pub fn settle_incoming_peer_turn(
    app: &AppHandle,
    store: &BotStore,
    user_message_id: &str,
    assistant_reply_text: Option<&str>,
) {
    // An empty, failed or suppressed reply still has to settle the request as `dropped`:
    // returning early here would leave `awaiting = 1` forever and the asker would wait for a
    // receipt that never arrives.
    let reply_trimmed = assistant_reply_text
        .map(str::trim)
        .filter(|text| {
            !text.is_empty() && !super::connector::should_suppress_outbound_reply(text)
        })
        .unwrap_or("");
    let answered = !reply_trimmed.is_empty();
    // Schema allows only ('answered','delivered','dropped'); 'dropped' also re-opens the
    // 120s duplicate-send guard, so the owner can simply ask again.
    let outcome = if answered { "answered" } else { "dropped" };

    let pending = store
        .with_conn(|conn| {
            let row: Option<(String, Option<String>, String, i64)> = conn
                .query_row(
                    "SELECT root_key, from_bot_id, to_bot_id, depth
                     FROM bot_requests
                     WHERE message_id = ?1 AND purpose = 'question' AND awaiting = 1",
                    params![user_message_id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                )
                .optional()
                .map_err(|e| format!("query awaiting peer request: {e}"))?;
            if row.is_some() {
                let _ = conn.execute(
                    "UPDATE bot_requests SET awaiting = 0, outcome = ?2 WHERE message_id = ?1",
                    params![user_message_id, outcome],
                );
            }
            Ok(row)
        })
        .ok()
        .flatten();

    let Some((stored_root, from_bot_id_opt, responder_bot_id, parent_depth)) = pending else {
        return;
    };
    let pure_root = stored_root
        .split('@')
        .next()
        .unwrap_or(stored_root.as_str())
        .to_string();
    let origin_conv_id = stored_root
        .rsplit_once('@')
        .map(|(_, conv)| conv.to_string())
        .filter(|s| !s.trim().is_empty());
    let responder_name = store
        .get_bot(&responder_bot_id)
        .map(|b| b.name)
        .unwrap_or_else(|_| responder_bot_id.clone());

    let answer_prompt = if answered {
        format!(
            "[跨数字员工问题回执 · 来自「{responder_name}」(id: `{responder_bot_id}`)]\n\
             对方已答复你之前的提问（注意：收到此回执后请直接推进你的工作或向主人汇报，不要再向对方回复“收到/谢谢”）：\n\
             <peer_bot_reply from=\"{responder_name}\">\n{reply_trimmed}\n</peer_bot_reply>"
        )
    } else {
        format!(
            "[跨数字员工问题回执 · 来自「{responder_name}」(id: `{responder_bot_id}`)]\n\
             对方这一轮没有给出答复（回合被中断、出错，或只调用了工具而没有输出正文）。\n\
             请不要再等待对方：按你已掌握的信息继续推进，或直接向主人说明这条提问未获答复。"
        )
    };
    let app_clone = app.clone();
    let req_key = format!("peer-reply-{user_message_id}");
    tauri::async_runtime::spawn(async move {
        let dispatched_reply = match from_bot_id_opt {
            Some(from_bot_id) => {
                let target_conv = match origin_conv_id {
                    Some(cid)
                        if crate::chat::storage::load_conversation(&app_clone, &cid)
                            .is_ok_and(|c| !c.archived) =>
                    {
                        cid
                    }
                    _ => match super::ensure_home_conversation(&app_clone, &from_bot_id).await {
                        Ok(home) => home.id,
                        Err(_) => return,
                    },
                };
                crate::chat::orchestration::enqueue_bot_event(
                    &app_clone,
                    &from_bot_id,
                    &target_conv,
                    &answer_prompt,
                    &req_key,
                    false,
                )
                .await
                .ok()
                .map(|msg_id| (msg_id, Some(responder_bot_id.clone()), from_bot_id))
            }
            None => {
                let Some(target_conv) = origin_conv_id else {
                    return;
                };
                crate::chat::orchestration::enqueue_bot_reply_to_conversation(
                    &app_clone,
                    &target_conv,
                    &answer_prompt,
                    &req_key,
                )
                .await
                .ok()
                .map(|msg_id| (msg_id, None, responder_bot_id.clone()))
            }
        };

        if let Some((reply_msg_id, recorded_from_bot, recorded_to_bot)) = dispatched_reply {
            // Record the reply's queued message ID so any follow-up `bot_send` triggered by this
            // answer inherits `pure_root` and `parent_depth + 1` instead of resetting depth to 1!
            if let Some(bots) = super::try_service(&app_clone) {
                let now = now_secs();
                let _ = bots.store.with_conn(|conn| {
                    let _ = conn.execute(
                        "INSERT OR REPLACE INTO bot_requests (
                            message_id, root_key, from_bot_id, to_bot_id, purpose, depth,
                            send_key, awaiting, outcome, created_at
                         ) VALUES (?1, ?2, ?3, ?4, 'status', ?5, NULL, 0, 'delivered', ?6)",
                        params![
                            reply_msg_id,
                            pure_root,
                            recorded_from_bot,
                            recorded_to_bot,
                            parent_depth + 1,
                            now,
                        ],
                    );
                    Ok(())
                });
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bots::types::{BotCreateInput, BotUpdateInput};

    #[test]
    fn four_layer_anti_loop_and_quiet_status_work_exact() {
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
                item_number: None,
                new_topic: false,
            },
        )
        .unwrap_err();
        assert!(self_err.contains("bot_self"));

        // 2. `status` never wakes target Bot
        let status_res = admit_peer_send(
            &store,
            &PeerSendArgs {
                from_bot_id: Some(bot_a.id.clone()),
                from_label: None,
                from_conversation_id: "conv_a".into(),
                triggering_message_id: None,
                to_target: "研发管家".into(),
                purpose: "status".into(),
                subject: "进展同步".into(),
                body: "海报素材已就绪".into(),
                item_number: None,
                new_topic: false,
            },
        )
        .unwrap();
        assert!(matches!(status_res, Err(r) if r.status == "recorded_quietly"));

        // 3. Chain depth cap (> 4) enforced
        let mut parent_msg_id: Option<String> = None;
        for step in 1..=MAX_PEER_CHAIN_DEPTH {
            let from = if step % 2 == 1 { &bot_a.id } else { &bot_b.id };
            let to = if step % 2 == 1 {
                "研发管家"
            } else {
                "运营管家"
            };
            let admitted = admit_peer_send(
                &store,
                &PeerSendArgs {
                    from_bot_id: Some(from.clone()),
                    from_label: None,
                    from_conversation_id: format!("conv_{step}"),
                    triggering_message_id: parent_msg_id.clone(),
                    to_target: to.into(),
                    purpose: "question".into(),
                    subject: format!("链路第 {step} 跳"),
                    body: "请确认参数".into(),
                    item_number: None,
                    new_topic: false,
                },
            )
            .unwrap()
            .ok()
            .unwrap();
            assert_eq!(admitted.depth, step);
            let msg_id = format!("msg_hop_{step}");
            record_dispatched_peer_request(&store, &msg_id, Some(from), "conv", &admitted).unwrap();
            parent_msg_id = Some(msg_id);
        }

        // Hop 5 must be blocked by loop_guard_depth!
        let hop5_err = admit_peer_send(
            &store,
            &PeerSendArgs {
                from_bot_id: Some(bot_a.id.clone()),
                from_label: None,
                from_conversation_id: "conv_5".into(),
                triggering_message_id: parent_msg_id,
                to_target: "研发管家".into(),
                purpose: "question".into(),
                subject: "第 5 跳越界".into(),
                body: "越界测试".into(),
                item_number: None,
                new_topic: false,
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
                item_number: None,
                new_topic: false,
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
                item_number: None,
                new_topic: false,
            },
        )
        .unwrap()
        .expect("should admit ordinary conversation handoff");
        assert_eq!(admitted.to_bot_id, bot.id);
        assert!(admitted
            .formatted_prompt
            .starts_with("[工作会话协同请求 · 来自对话「登录模块重构」(conv: `conv_work_1`) · 类型：handoff · 主题：整理接口文档并盯测试验收]"));
        record_dispatched_peer_request(&store, "msg_ord_1", None, "conv_work_1", &admitted)
            .unwrap();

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
                item_number: None,
                new_topic: false,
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
                    item_number: None,
                    new_topic: false,
                },
            )
            .unwrap()
            .unwrap();
            record_dispatched_peer_request(
                &store,
                &format!("msg_ord_{idx}"),
                None,
                "conv_work_1",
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
                item_number: None,
                new_topic: false,
            },
        )
        .unwrap_err();
        assert!(rate_err.contains("loop_guard_rate"));
    }
}
