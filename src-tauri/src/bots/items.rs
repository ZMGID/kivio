use std::collections::HashMap;
use std::fs;
use std::sync::{Mutex, OnceLock};

use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use tauri::{AppHandle, Manager};
use uuid::Uuid;

use super::store::{
    allocate_next_item_number, atomic_write_text, now_secs, verify_home_ownership, BotStore,
};
use super::types::{
    BotItem, BotItemDetail, BotItemEvent, BotItemLink, BotItemLinkKind, BotItemQuestion,
    BotItemStatus,
};

const MAX_LIVE_WORK_ITEMS: usize = 12;
const MAX_LIVE_WORK_BYTES: usize = 1500;

/// 月度流水是「读文件 → 拼一行 → 原子覆盖」，且在事务提交后才执行（已不在 DB 锁内）：
/// 同一 Bot 的两个会话几乎同时结项时，后写者会覆盖前者的行。该操作很少，一把进程级锁就够。
static JOURNAL_WRITE_LOCK: Mutex<()> = Mutex::new(());

#[derive(Debug, Default, Clone)]
pub struct SaveBotItemArgs {
    pub number: Option<i64>,
    pub title: Option<String>,
    pub description: Option<String>,
    pub done_means: Option<String>,
    pub status: Option<BotItemStatus>,
    pub question: Option<BotItemQuestion>,
    pub wait_summary: Option<String>,
    pub close_note: Option<String>,
    pub expected_version: Option<i64>,
    pub conversation_id: Option<String>,
    pub actor: Value,
    pub wake_on_working: bool,
}

pub fn list_items(
    store: &BotStore,
    bot_id: &str,
    include_closed: bool,
) -> Result<Vec<BotItem>, String> {
    store.with_conn(|conn| list_items_in_conn(conn, bot_id, include_closed))
}

pub fn get_item_detail(
    store: &BotStore,
    bot_id: &str,
    number: i64,
) -> Result<BotItemDetail, String> {
    store.with_conn(|conn| {
        let item = load_item_by_number(conn, Some(bot_id), number)?;
        let mut stmt = conn
            .prepare_cached(
                "SELECT id, item_uid, action_group_id, kind, actor_json, data_json, created_at
                 FROM bot_item_events
                 WHERE item_uid = ?1
                 ORDER BY id DESC
                 LIMIT 100",
            )
            .map_err(|e| format!("prepare item events query: {e}"))?;
        let rows = stmt
            .query_map(params![item.uid], |row| {
                let actor_raw: String = row.get(4)?;
                let data_raw: String = row.get(5)?;
                Ok(BotItemEvent {
                    id: row.get(0)?,
                    item_uid: row.get(1)?,
                    action_group_id: row.get(2)?,
                    kind: row.get(3)?,
                    actor: serde_json::from_str(&actor_raw).unwrap_or(Value::Null),
                    data: serde_json::from_str(&data_raw).unwrap_or(Value::Null),
                    created_at: row.get(6)?,
                })
            })
            .map_err(|e| format!("query item events: {e}"))?;
        let mut events = Vec::new();
        for row in rows {
            events.push(row.map_err(|e| format!("decode item event: {e}"))?);
        }
        Ok(BotItemDetail { item, events })
    })
}

pub fn save_item(
    store: &BotStore,
    bot_id: &str,
    default_conv_id: &str,
    args: SaveBotItemArgs,
) -> Result<BotItem, String> {
    let bot = store.get_bot(bot_id)?;
    let now = now_secs();

    let (saved_item, entered_closed_state) = store.with_conn(|conn| {
        let tx = conn
            .transaction()
            .map_err(|e| format!("begin save_item tx: {e}"))?;

        let (item_uid, was_open, next_status) = if let Some(number) = args.number {
            let existing = load_item_by_number(&tx, Some(bot_id), number)?;
            if let Some(expected) = args.expected_version {
                if existing.version != expected {
                    return Err(format!(
                        "conflict: 事项 #{number} 版本已变更为 v{}（当前状态：{}），请先用 bot_items(action=\"get\") 读取最新状态再提交",
                        existing.version,
                        existing.status.as_str()
                    ));
                }
            }
            let status = args.status.unwrap_or(existing.status);
            if status == BotItemStatus::NeedsYou && args.question.is_none() && existing.question.is_none() {
                return Err("将事项设为 needs_you 时必须提供 question（问题与可选项）".to_string());
            }
            let title = args
                .title
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|s| truncate_str(s, 200))
                .unwrap_or_else(|| existing.title.clone());
            let description = args
                .description
                .as_deref()
                .map(|s| truncate_str(s, 20_000))
                .unwrap_or_else(|| existing.description.clone());
            let done_means = args
                .done_means
                .as_deref()
                .map(|s| truncate_str(s, 2_000))
                .unwrap_or_else(|| existing.done_means.clone());
            let question_val = if status == BotItemStatus::NeedsYou {
                args.question.or(existing.question)
            } else {
                None
            };
            let question_json = question_val
                .as_ref()
                .map(serde_json::to_string)
                .transpose()
                .map_err(|e| format!("serialize question: {e}"))?;
            let wait_summary = if status == BotItemStatus::Waiting {
                args.wait_summary
                    .or(existing.wait_summary)
                    .map(|s| truncate_str(s.trim(), 200))
            } else {
                None
            };
            let close_note = if !status.is_open() {
                args.close_note
                    .or(existing.close_note)
                    .map(|s| truncate_str(s.trim(), 1_000))
            } else {
                None
            };
            let closed_at = if !status.is_open() {
                existing.closed_at.or(Some(now))
            } else {
                None
            };
            let conv_id = args
                .conversation_id
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or(&existing.conversation_id);

            let ev_kind = if status != existing.status {
                "status"
            } else {
                "edited"
            };
            let mail_state = if args.wake_on_working
                && status == BotItemStatus::Working
                && existing.status != BotItemStatus::Working
            {
                "owed"
            } else {
                "none"
            };
            let ev_id = insert_item_event(
                &tx,
                &existing.uid,
                None,
                ev_kind,
                &args.actor,
                &json!({
                    "from": existing.status.as_str(),
                    "to": status.as_str(),
                    "title": title,
                    "closeNote": close_note,
                    "question": question_val,
                }),
                mail_state,
                now,
            )?;

            tx.execute(
                "UPDATE bot_items SET
                    conversation_id = ?1,
                    title = ?2,
                    description = ?3,
                    done_means = ?4,
                    status = ?5,
                    question_json = ?6,
                    wait_summary = ?7,
                    close_note = ?8,
                    snoozed_until = CASE WHEN ?5 = 'needs_you' THEN snoozed_until ELSE NULL END,
                    version = version + 1,
                    last_event_id = ?9,
                    last_activity_at = ?10,
                    updated_at = ?10,
                    closed_at = ?11
                 WHERE uid = ?12",
                params![
                    conv_id,
                    title,
                    description,
                    done_means,
                    status.as_str(),
                    question_json,
                    wait_summary,
                    close_note,
                    ev_id,
                    now,
                    closed_at,
                    existing.uid,
                ],
            )
            .map_err(|e| format!("update bot_item: {e}"))?;

            (existing.uid, existing.status.is_open(), status)
        } else {
            let raw_title = args
                .title
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "新建事项必须提供 title".to_string())?;
            let title = truncate_str(raw_title, 200);
            let status = args.status.unwrap_or(BotItemStatus::Working);
            if status == BotItemStatus::NeedsYou && args.question.is_none() {
                return Err("新建 needs_you 事项时必须提供 question".to_string());
            }
            let uid = format!("item_{}", Uuid::new_v4());
            let number = allocate_next_item_number(&tx)?;
            let description = args
                .description
                .as_deref()
                .map(|s| truncate_str(s, 20_000))
                .unwrap_or_default();
            let done_means = args
                .done_means
                .as_deref()
                .map(|s| truncate_str(s, 2_000))
                .unwrap_or_default();
            let question_json = args
                .question
                .as_ref()
                .map(serde_json::to_string)
                .transpose()
                .map_err(|e| format!("serialize question: {e}"))?;
            let wait_summary = args
                .wait_summary
                .as_deref()
                .map(|s| truncate_str(s.trim(), 200));
            let close_note = args
                .close_note
                .as_deref()
                .map(|s| truncate_str(s.trim(), 1_000));
            let closed_at = (!status.is_open()).then_some(now);
            let conv_id = args
                .conversation_id
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or(default_conv_id);

            tx.execute(
                "INSERT INTO bot_items (
                    uid, number, owner_bot_id, conversation_id, title, description, done_means,
                    status, question_json, wait_summary, close_note, snoozed_until,
                    version, last_event_id, last_activity_at, created_at, updated_at, closed_at
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, NULL, 1, 0, ?12, ?12, ?12, ?13)",
                params![
                    uid,
                    number,
                    bot_id,
                    conv_id,
                    title,
                    description,
                    done_means,
                    status.as_str(),
                    question_json,
                    wait_summary,
                    close_note,
                    now,
                    closed_at,
                ],
            )
            .map_err(|e| format!("insert bot_item: {e}"))?;

            let mail_state = if args.wake_on_working && status == BotItemStatus::Working {
                "owed"
            } else {
                "none"
            };
            let ev_id = insert_item_event(
                &tx,
                &uid,
                None,
                "made",
                &args.actor,
                &json!({
                    "status": status.as_str(),
                    "title": title,
                    "question": args.question,
                }),
                mail_state,
                now,
            )?;
            tx.execute(
                "UPDATE bot_items SET last_event_id = ?1 WHERE uid = ?2",
                params![ev_id, uid],
            )
            .map_err(|e| format!("update initial last_event_id: {e}"))?;

            (uid, true, status)
        };

        let item = load_item_by_uid(&tx, &item_uid)?;
        tx.commit().map_err(|e| format!("commit save_item: {e}"))?;
        Ok((item, was_open && !next_status.is_open()))
    })?;

    if entered_closed_state {
        if let Err(err) = append_monthly_journal_entry(store, &bot, &saved_item) {
            eprintln!("[bots] append monthly journal failed: {err}");
        }
    }

    Ok(saved_item)
}

pub fn add_comment(
    store: &BotStore,
    bot_id: &str,
    number: i64,
    body: &str,
    actor: &Value,
    wake_bot: bool,
    request_id: Option<&str>,
) -> Result<BotItem, String> {
    let trimmed = body.trim();
    if trimmed.is_empty() {
        return Err("评论内容不能为空".to_string());
    }
    let now = now_secs();
    store.with_conn(|conn| {
        let tx = conn
            .transaction()
            .map_err(|e| format!("begin add_comment tx: {e}"))?;
        let existing = load_item_by_number(&tx, Some(bot_id), number)?;

        if let Some(req_id) = request_id.map(str::trim).filter(|s| !s.is_empty()) {
            if has_processed_request_id(&tx, &existing.uid, req_id)? {
                return Ok(existing);
            }
        }

        let mail_state = if wake_bot { "owed" } else { "none" };
        let ev_id = insert_item_event(
            &tx,
            &existing.uid,
            None,
            "commented",
            actor,
            &json!({
                "body": truncate_str(trimmed, 4_000),
                "requestId": request_id,
            }),
            mail_state,
            now,
        )?;
        tx.execute(
            "UPDATE bot_items SET last_event_id = ?1, last_activity_at = ?2, updated_at = ?2 WHERE uid = ?3",
            params![ev_id, now, existing.uid],
        )
        .map_err(|e| format!("touch item after comment: {e}"))?;

        let updated = load_item_by_uid(&tx, &existing.uid)?;
        tx.commit().map_err(|e| format!("commit add_comment: {e}"))?;
        Ok(updated)
    })
}

/// Owner answers a `Needs you` card from RightDock (idempotent on `request_id`).
/// Atomically transitions item to `working`, records an `owed` mail event, and returns so caller
/// can immediately drain `owed` mail into `OrchestrationQueue`.
pub fn answer_needs_you(
    store: &BotStore,
    bot_id: &str,
    number: i64,
    expected_version: i64,
    answers: Value,
    note: Option<&str>,
    request_id: &str,
) -> Result<BotItem, String> {
    let req_id = request_id.trim();
    if req_id.is_empty() {
        return Err("request_id 不能为空".to_string());
    }
    let now = now_secs();
    store.with_conn(|conn| {
        let tx = conn
            .transaction()
            .map_err(|e| format!("begin answer_needs_you tx: {e}"))?;
        let existing = load_item_by_number(&tx, Some(bot_id), number)?;
        if has_processed_request_id(&tx, &existing.uid, req_id)? {
            return Ok(existing);
        }
        if existing.version != expected_version || existing.status != BotItemStatus::NeedsYou {
            return Err(format!(
                "conflict: 事项 #{number} 已更新，请查看当前问题后再拍板"
            ));
        }

        let mut resolved_lines = Vec::new();
        if let Some(obj) = answers.as_object() {
            if let Some(q) = existing.question.as_ref() {
                for ask in &q.asks {
                    if let Some(val) = obj.get(&ask.id) {
                        let rendered = match val {
                            Value::String(s) => s.trim().to_string(),
                            Value::Array(arr) => arr
                                .iter()
                                .filter_map(Value::as_str)
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                                .collect::<Vec<_>>()
                                .join("、"),
                            other => other.to_string(),
                        };
                        if !rendered.is_empty() {
                            resolved_lines.push(format!("- {} -> {}", ask.question, rendered));
                        }
                    }
                }
            }
            if resolved_lines.is_empty() {
                for (k, v) in obj {
                    resolved_lines.push(format!("- {k} -> {v}"));
                }
            }
        }

        let actor = json!({ "kind": "owner" });
        let group_ev = insert_item_event(
            &tx,
            &existing.uid,
            None,
            "commented",
            &actor,
            &json!({
                "answers": answers,
                "resolvedLines": resolved_lines,
                "note": note.map(str::trim).filter(|s| !s.is_empty()),
                "requestId": req_id,
            }),
            "owed",
            now,
        )?;
        let status_ev = insert_item_event(
            &tx,
            &existing.uid,
            Some(group_ev),
            "status",
            &actor,
            &json!({ "from": "needs_you", "to": "working" }),
            "owed",
            now,
        )?;

        tx.execute(
            "UPDATE bot_items SET
                status = 'working',
                question_json = NULL,
                snoozed_until = NULL,
                version = version + 1,
                last_event_id = ?1,
                last_activity_at = ?2,
                updated_at = ?2
             WHERE uid = ?3",
            params![status_ev, now, existing.uid],
        )
        .map_err(|e| format!("update item on answer_needs_you: {e}"))?;

        let updated = load_item_by_uid(&tx, &existing.uid)?;
        tx.commit()
            .map_err(|e| format!("commit answer_needs_you: {e}"))?;
        Ok(updated)
    })
}

pub fn set_link(
    store: &BotStore,
    bot_id: &str,
    number: i64,
    kind: BotItemLinkKind,
    target_ref: &str,
    label: Option<&str>,
    remove: bool,
    actor: &Value,
) -> Result<BotItem, String> {
    let trimmed_ref = target_ref.trim();
    if trimmed_ref.is_empty() {
        return Err("关联引用 ref 不能为空".to_string());
    }
    let now = now_secs();
    store.with_conn(|conn| {
        let tx = conn
            .transaction()
            .map_err(|e| format!("begin set_link tx: {e}"))?;
        let existing = load_item_by_number(&tx, Some(bot_id), number)?;
        let ev_id = insert_item_event(
            &tx,
            &existing.uid,
            None,
            "linked",
            actor,
            &json!({
                "kind": kind.as_str(),
                "ref": trimmed_ref,
                "label": label,
                "removed": remove,
            }),
            "none",
            now,
        )?;
        if remove {
            tx.execute(
                "DELETE FROM bot_item_links WHERE item_uid = ?1 AND kind = ?2 AND ref = ?3",
                params![existing.uid, kind.as_str(), trimmed_ref],
            )
            .map_err(|e| format!("delete bot_item_link: {e}"))?;
        } else {
            tx.execute(
                "INSERT INTO bot_item_links (item_uid, kind, ref, label, added_event_id)
                 VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT(item_uid, kind, ref) DO UPDATE SET
                    label = COALESCE(excluded.label, bot_item_links.label),
                    added_event_id = excluded.added_event_id",
                params![existing.uid, kind.as_str(), trimmed_ref, label, ev_id],
            )
            .map_err(|e| format!("upsert bot_item_link: {e}"))?;
        }
        tx.execute(
            "UPDATE bot_items SET last_event_id = ?1, last_activity_at = ?2, updated_at = ?2 WHERE uid = ?3",
            params![ev_id, now, existing.uid],
        )
        .map_err(|e| format!("update item after set_link: {e}"))?;
        let updated = load_item_by_uid(&tx, &existing.uid)?;
        tx.commit().map_err(|e| format!("commit set_link: {e}"))?;
        Ok(updated)
    })
}

/// Drains all `mail_state = 'owed'` item action groups into `OrchestrationQueue` reliably.
/// Safe to call concurrently and on startup recovery.
pub async fn drain_owed_item_mail(app: &AppHandle) {
    static DRAIN_LOCK: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();
    let _single_flight = DRAIN_LOCK
        .get_or_init(|| tokio::sync::Mutex::new(()))
        .lock()
        .await;

    let Some(bots) = super::try_service(app) else {
        return;
    };
    let pending_groups = match bots.store.with_conn(|conn| {
        let mut stmt = conn
            .prepare_cached(
                "SELECT e.action_group_id, i.uid, i.number, i.owner_bot_id, i.conversation_id, i.title,
                        e.kind, e.data_json
                 FROM bot_item_events e
                 JOIN bot_items i ON i.uid = e.item_uid
                 WHERE e.mail_state = 'owed'
                 ORDER BY e.action_group_id ASC, e.id ASC",
            )
            .map_err(|e| format!("query owed item mail: {e}"))?;
        let rows = stmt
            .query_map([], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, i64>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, String>(4)?,
                    row.get::<_, String>(5)?,
                    row.get::<_, String>(6)?,
                    row.get::<_, String>(7)?,
                ))
            })
            .map_err(|e| format!("map owed item mail: {e}"))?;
        let mut grouped: Vec<(i64, String, i64, String, String, String, Vec<(String, Value)>)> =
            Vec::new();
        for row in rows {
            let (group_id, uid, number, bot_id, conv_id, title, kind, data_raw) =
                row.map_err(|e| format!("decode owed mail row: {e}"))?;
            let data: Value = serde_json::from_str(&data_raw).unwrap_or(Value::Null);
            if let Some(last) = grouped.last_mut().filter(|g| g.0 == group_id) {
                last.6.push((kind, data));
            } else {
                grouped.push((
                    group_id,
                    uid,
                    number,
                    bot_id,
                    conv_id,
                    title,
                    vec![(kind, data)],
                ));
            }
        }
        Ok(grouped)
    }) {
        Ok(list) => list,
        Err(err) => {
            eprintln!("[bots] drain_owed_item_mail read failed: {err}");
            return;
        }
    };

    for (group_id, _uid, number, bot_id, conv_id, title, events) in pending_groups {
        let target_conv_id = if crate::chat::storage::load_conversation(app, &conv_id)
            .is_ok_and(|conv| !conv.archived)
        {
            conv_id
        } else if let Ok(home) = super::ensure_home_conversation(app, &bot_id).await {
            home.id
        } else {
            continue;
        };

        let mut summary_lines = Vec::new();
        let mut is_owner_action = false;
        for (kind, data) in &events {
            if kind == "commented" {
                if let Some(lines) = data
                    .get("resolvedLines")
                    .and_then(Value::as_array)
                    .filter(|arr| !arr.is_empty())
                {
                    is_owner_action = true;
                    summary_lines.push("主人已完成拍板选择：".to_string());
                    for line in lines.iter().filter_map(Value::as_str) {
                        summary_lines.push(line.to_string());
                    }
                } else if let Some(answers) = data.get("answers").filter(|v| {
                    !v.is_null()
                        && v.as_object().is_none_or(|m| !m.is_empty())
                        && v.as_array().is_none_or(|a| !a.is_empty())
                }) {
                    is_owner_action = true;
                    summary_lines.push(format!("主人选择的答复：{}", answers));
                }
                if let Some(note) = data.get("note").and_then(Value::as_str) {
                    is_owner_action = true;
                    summary_lines.push(format!("主人补充说明：{note}"));
                }
                if let Some(body) = data.get("body").and_then(Value::as_str) {
                    is_owner_action = true;
                    summary_lines.push(format!("主人评论：{body}"));
                }
            } else if kind == "made" || kind == "status" {
                is_owner_action = true;
                if let Some(to) = data
                    .get("to")
                    .or_else(|| data.get("status"))
                    .and_then(Value::as_str)
                {
                    summary_lines.push(format!("主人已将此事项设为 {to}，请开始推进。"));
                }
            } else if kind == "wait_ended" {
                if let Some(reason) = data.get("summary").and_then(Value::as_str) {
                    summary_lines.push(reason.to_string());
                }
            }
        }
        if summary_lines.is_empty() {
            summary_lines.push("事项状态已更新，请查看并继续推进。".to_string());
        }

        let prompt = format!(
            "[事项看板唤醒 · 事项 #{number}「{title}」]\n{}\n\n请根据上述最新进展继续推进事项 #{number}，完成后记得用 `bot_items` 更新状态。",
            summary_lines.join("\n")
        );
        let req_key = format!("owed-item-group-{group_id}");
        if crate::chat::orchestration::enqueue_bot_event(
            app,
            &bot_id,
            &target_conv_id,
            &prompt,
            &req_key,
            is_owner_action,
        )
        .await
        .is_ok()
        {
            if let Some(bots) = super::try_service(app) {
                let _ = bots.store.with_conn(|conn| {
                    conn.execute(
                        "UPDATE bot_item_events SET mail_state = 'sent' WHERE action_group_id = ?1 AND mail_state = 'owed'",
                        params![group_id],
                    )
                    .map_err(|e| format!("mark owed mail sent: {e}"))?;
                    Ok(())
                });
            }
        }
    }
}

/// Called by `scheduled_tasks` when a scheduled task run finishes or reaches terminal status.
/// Transitions any `waiting` item linked to `task.id` back to `working` and records `wait_ended`.
pub fn on_schedule_settled(
    app: &AppHandle,
    task: &crate::scheduled_tasks::types::ScheduledTask,
    run: &crate::scheduled_tasks::types::TaskRun,
) {
    if run.skip_kind == Some(crate::scheduled_tasks::types::TaskSkipKind::NoChange) {
        return;
    }
    let Some(bots) = super::try_service(app) else {
        return;
    };
    let is_completed_once = task.status == crate::scheduled_tasks::types::TaskStatus::Completed;
    let run_succeeded = run.status == crate::scheduled_tasks::types::RunStatus::Succeeded;
    if !run_succeeded && !is_completed_once {
        return;
    }

    let now = now_secs();
    let summary = if run.precheck_result.is_some() && run_succeeded {
        format!("关联定时任务「{}」前置预检已通过并触发。", task.name)
    } else if is_completed_once && !run_succeeded {
        format!(
            "关联定时等待「{}」已到达截止时刻（注意：这不代表外部条件已自动满足，请亲自核实现状）。",
            task.name
        )
    } else {
        format!("关联定时任务「{}」已完成本次触发。", task.name)
    };

    let mut need_drain = false;
    let _ = bots.store.with_conn(|conn| {
        let mut stmt = conn
            .prepare_cached(
                "SELECT i.uid, i.conversation_id
                 FROM bot_item_links l
                 JOIN bot_items i ON i.uid = l.item_uid
                 WHERE l.kind = 'schedule' AND l.ref = ?1 AND i.status = 'waiting'",
            )
            .map_err(|e| format!("query waiting items for schedule: {e}"))?;
        let targets: Vec<(String, String)> = stmt
            .query_map(params![task.id], |r| Ok((r.get(0)?, r.get(1)?)))
            .map_err(|e| format!("map waiting items: {e}"))?
            .filter_map(Result::ok)
            .collect();

        for (uid, item_conv_id) in targets {
            // If the scheduled task already ran in the exact same conversation, don't send a redundant second wake message;
            // if the item lives on a different conversation (or the task expired without running a turn), mark `owed` to wake it!
            let same_conv_already_ran =
                run_succeeded && run.conversation_id.as_deref() == Some(item_conv_id.as_str());
            let mail_state = if same_conv_already_ran {
                "none"
            } else {
                "owed"
            };
            if mail_state == "owed" {
                need_drain = true;
            }
            let ev_id = insert_item_event(
                conn,
                &uid,
                None,
                "wait_ended",
                &json!({ "kind": "schedule", "id": task.id, "name": task.name }),
                &json!({ "summary": summary }),
                mail_state,
                now,
            )?;
            let _ = conn.execute(
                "UPDATE bot_items SET
                    status = 'working',
                    wait_summary = NULL,
                    version = version + 1,
                    last_event_id = ?1,
                    last_activity_at = ?2,
                    updated_at = ?2
                 WHERE uid = ?3",
                params![ev_id, now, uid],
            );
        }
        Ok(())
    });

    super::emit_changed(app);
    if need_drain {
        let app_clone = app.clone();
        tauri::async_runtime::spawn(async move {
            drain_owed_item_mail(&app_clone).await;
        });
    }
}

/// Transitions any `waiting` item linked to `automation_id` back to `working` and records `wait_ended` (`mail_state = 'owed'`).
pub(crate) fn settle_waiting_automation_items(
    store: &BotStore,
    automation_id: &str,
    automation_name: &str,
    status: &str,
) -> bool {
    if status != "success" {
        return false;
    }
    let now = now_secs();
    let summary = format!("关联自动化工作流「{automation_name}」已完成本次运行。");
    let mut need_drain = false;
    let _ = store.with_conn(|conn| {
        let mut stmt = conn
            .prepare_cached(
                "SELECT i.uid
                 FROM bot_item_links l
                 JOIN bot_items i ON i.uid = l.item_uid
                 WHERE l.kind = 'automation' AND l.ref = ?1 AND i.status = 'waiting'",
            )
            .map_err(|e| format!("query waiting items for automation: {e}"))?;
        let uids: Vec<String> = stmt
            .query_map(params![automation_id], |r| r.get(0))
            .map_err(|e| format!("map waiting automation items: {e}"))?
            .filter_map(Result::ok)
            .collect();

        for uid in uids {
            need_drain = true;
            let ev_id = insert_item_event(
                conn,
                &uid,
                None,
                "wait_ended",
                &json!({ "kind": "automation", "id": automation_id, "name": automation_name }),
                &json!({ "summary": summary }),
                "owed",
                now,
            )?;
            let _ = conn.execute(
                "UPDATE bot_items SET
                    status = 'working',
                    wait_summary = NULL,
                    version = version + 1,
                    last_event_id = ?1,
                    last_activity_at = ?2,
                    updated_at = ?2
                 WHERE uid = ?3",
                params![ev_id, now, uid],
            );
        }
        Ok(())
    });
    need_drain
}

/// Called by `automation` when a canvas automation run finishes successfully.
/// Transitions any `waiting` item linked to `automation_id` back to `working` and records `wait_ended`.
pub fn on_automation_settled(
    app: &AppHandle,
    automation_id: &str,
    automation_name: &str,
    status: &str,
) {
    let Some(bots) = super::try_service(app) else {
        return;
    };
    if settle_waiting_automation_items(&bots.store, automation_id, automation_name, status) {
        super::emit_changed(app);
        let app_clone = app.clone();
        tauri::async_runtime::spawn(async move {
            drain_owed_item_mail(&app_clone).await;
        });
    }
}

/// Builds the bounded `<= 12 lines / 1500 bytes` Live Work digest for a Bot + identifies any
/// idle `working` items belonging to `conversation_id` that have no active background work.
pub fn build_live_work_digest(
    app: &AppHandle,
    store: &BotStore,
    bot_id: &str,
    conversation_id: &str,
) -> (String, Vec<(i64, i64)>) {
    let Ok(mut open_items) = list_items(store, bot_id, false) else {
        return (String::new(), Vec::new());
    };
    if open_items.is_empty() {
        return (String::new(), Vec::new());
    }

    let status_rank = |s: BotItemStatus| match s {
        BotItemStatus::NeedsYou => 0,
        BotItemStatus::Working => 1,
        BotItemStatus::Waiting => 2,
        BotItemStatus::Planned => 3,
        BotItemStatus::Done | BotItemStatus::Canceled => 4,
    };
    open_items.sort_by(|a, b| {
        status_rank(a.status)
            .cmp(&status_rank(b.status))
            .then_with(|| b.last_activity_at.cmp(&a.last_activity_at))
    });

    let scheduled_active: std::collections::HashSet<String> = app
        .try_state::<crate::scheduled_tasks::ScheduledTasks>()
        .map(|svc| {
            svc.list()
                .into_iter()
                .filter(|t| {
                    t.enabled && t.status == crate::scheduled_tasks::types::TaskStatus::Active
                })
                .map(|t| t.id)
                .collect()
        })
        .unwrap_or_default();

    let has_live_subagents = app
        .try_state::<crate::state::AppState>()
        .is_some_and(|st| st.sub_agents.jobs.has_running_in_root(conversation_id));
    let orch_queue = app.try_state::<crate::chat::orchestration_queue::OrchestrationQueue>();

    let mut idle_working = Vec::new();
    for item in &open_items {
        if item.status == BotItemStatus::Working && item.conversation_id == conversation_id {
            let has_active_link = item.links.iter().any(|l| match l.kind {
                BotItemLinkKind::Schedule => scheduled_active.contains(&l.target_ref),
                BotItemLinkKind::Automation => app
                    .try_state::<crate::state::AppState>()
                    .is_some_and(|st| st.automation_runs.active_run(&l.target_ref).is_some()),
                BotItemLinkKind::Delegation => orch_queue
                    .as_ref()
                    .is_some_and(|q| q.is_delegation_ref_active(conversation_id, &l.target_ref)),
                _ => false,
            });
            if !has_active_link && !has_live_subagents {
                idle_working.push((item.number, item.last_event_id));
            }
        }
    }

    let total_open = open_items.len();
    let mut lines = Vec::with_capacity(open_items.len().min(MAX_LIVE_WORK_ITEMS) + 2);
    lines.push(format!("[活跃事项看板摘要（共 {total_open} 项开放）：]"));
    let mut used_bytes = lines[0].len();

    for (idx, item) in open_items.iter().take(MAX_LIVE_WORK_ITEMS).enumerate() {
        let extra = match item.status {
            BotItemStatus::NeedsYou => " · 等待主人拍板".to_string(),
            BotItemStatus::Waiting => item
                .wait_summary
                .as_deref()
                .map(|w| format!(" · 等待：{w}"))
                .unwrap_or_default(),
            _ => String::new(),
        };
        let line = format!(
            "- #{} [{}] {}{}",
            item.number,
            item.status.as_str(),
            truncate_str(&item.title, 72),
            extra
        );
        if used_bytes + line.len() + 40 > MAX_LIVE_WORK_BYTES {
            let remaining = total_open - idx;
            lines.push(format!("(其余 {remaining} 项已省略，可用 bot_items 查询)"));
            break;
        }
        used_bytes += line.len() + 1;
        lines.push(line);
    }
    if total_open > MAX_LIVE_WORK_ITEMS && !lines.last().is_some_and(|l| l.starts_with("(其余")) {
        lines.push(format!(
            "(其余 {} 项已省略，可用 bot_items 查询)",
            total_open - MAX_LIVE_WORK_ITEMS
        ));
    }

    (lines.join("\n"), idle_working)
}

// ===== Internal SQLite Helpers =====

fn append_monthly_journal_entry(
    store: &BotStore,
    bot: &super::types::Bot,
    item: &BotItem,
) -> Result<(), String> {
    let _journal_guard = JOURNAL_WRITE_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let home = store.bot_home_dir(bot);
    verify_home_ownership(&home, &bot.id)?;
    let now_dt = chrono::Local::now();
    let ym = now_dt.format("%Y-%m").to_string();
    let ymd = now_dt.format("%Y-%m-%d").to_string();
    let journal_dir = home.join("memory").join("journal");
    fs::create_dir_all(&journal_dir).map_err(|e| format!("create journal dir: {e}"))?;
    let journal_path = journal_dir.join(format!("{ym}.md"));

    let existing =
        fs::read_to_string(&journal_path).unwrap_or_else(|_| format!("# {ym} 事项完结流水\n\n"));
    let marker = format!("| #{} |", item.number);
    if existing.lines().any(|line| line.contains(&marker)) {
        return Ok(());
    }
    let clean_title = item.title.replace(['\r', '\n', '|'], " ");
    let next = format!(
        "{}- {} | #{} | {} | {}\n",
        if existing.ends_with('\n') {
            existing
        } else {
            format!("{existing}\n")
        },
        ymd,
        item.number,
        item.status.as_str(),
        clean_title.trim()
    );
    atomic_write_text(&journal_path, &next)
}

#[allow(clippy::too_many_arguments)]
fn insert_item_event(
    conn: &Connection,
    item_uid: &str,
    action_group_id: Option<i64>,
    kind: &str,
    actor: &Value,
    data: &Value,
    mail_state: &str,
    now: i64,
) -> Result<i64, String> {
    let actor_json = serde_json::to_string(actor).map_err(|e| format!("actor json: {e}"))?;
    let data_json = serde_json::to_string(data).map_err(|e| format!("data json: {e}"))?;
    let group_placeholder = action_group_id.unwrap_or(0);
    conn.execute(
        "INSERT INTO bot_item_events (item_uid, action_group_id, kind, actor_json, data_json, mail_state, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![item_uid, group_placeholder, kind, actor_json, data_json, mail_state, now],
    )
    .map_err(|e| format!("insert bot_item_event: {e}"))?;
    let row_id = conn.last_insert_rowid();
    if action_group_id.is_none() {
        conn.execute(
            "UPDATE bot_item_events SET action_group_id = ?1 WHERE id = ?1",
            params![row_id],
        )
        .map_err(|e| format!("set self action_group_id: {e}"))?;
    }
    Ok(row_id)
}

fn has_processed_request_id(
    conn: &Connection,
    item_uid: &str,
    request_id: &str,
) -> Result<bool, String> {
    let mut stmt = conn
        .prepare_cached(
            "SELECT data_json FROM bot_item_events WHERE item_uid = ?1 AND kind = 'commented' ORDER BY id DESC LIMIT 30",
        )
        .map_err(|e| format!("prepare requestId check: {e}"))?;
    let rows = stmt
        .query_map(params![item_uid], |r| r.get::<_, String>(0))
        .map_err(|e| format!("query requestId check: {e}"))?;
    for row in rows.flatten() {
        if let Ok(val) = serde_json::from_str::<Value>(&row) {
            if val.get("requestId").and_then(Value::as_str) == Some(request_id) {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

fn load_item_by_uid(conn: &Connection, uid: &str) -> Result<BotItem, String> {
    let mut item = conn
        .query_row(
            "SELECT uid, number, owner_bot_id, conversation_id, title, description, done_means,
                    status, question_json, wait_summary, close_note, snoozed_until,
                    version, last_event_id, last_activity_at, created_at, updated_at, closed_at
             FROM bot_items WHERE uid = ?1",
            params![uid],
            decode_item_row,
        )
        .map_err(|e| format!("load bot_item {uid}: {e}"))?;
    item.links = load_links_for_item(conn, &item.uid)?;
    Ok(item)
}

pub(crate) fn load_item_by_number(
    conn: &Connection,
    bot_id: Option<&str>,
    number: i64,
) -> Result<BotItem, String> {
    let mut item = match bot_id {
        Some(bid) => conn
            .query_row(
                "SELECT uid, number, owner_bot_id, conversation_id, title, description, done_means,
                        status, question_json, wait_summary, close_note, snoozed_until,
                        version, last_event_id, last_activity_at, created_at, updated_at, closed_at
                 FROM bot_items WHERE owner_bot_id = ?1 AND number = ?2",
                params![bid, number],
                decode_item_row,
            )
            .optional()
            .map_err(|e| format!("query item #{number}: {e}"))?
            .ok_or_else(|| format!("找不到事项 #{number}"))?,
        None => conn
            .query_row(
                "SELECT uid, number, owner_bot_id, conversation_id, title, description, done_means,
                        status, question_json, wait_summary, close_note, snoozed_until,
                        version, last_event_id, last_activity_at, created_at, updated_at, closed_at
                 FROM bot_items WHERE number = ?1",
                params![number],
                decode_item_row,
            )
            .optional()
            .map_err(|e| format!("query item #{number}: {e}"))?
            .ok_or_else(|| format!("找不到事项 #{number}"))?,
    };
    item.links = load_links_for_item(conn, &item.uid)?;
    Ok(item)
}

fn list_items_in_conn(
    conn: &Connection,
    bot_id: &str,
    include_closed: bool,
) -> Result<Vec<BotItem>, String> {
    let sql = if include_closed {
        "SELECT uid, number, owner_bot_id, conversation_id, title, description, done_means,
                status, question_json, wait_summary, close_note, snoozed_until,
                version, last_event_id, last_activity_at, created_at, updated_at, closed_at
         FROM bot_items
         WHERE owner_bot_id = ?1
         ORDER BY last_activity_at DESC, number DESC
         LIMIT 200"
    } else {
        "SELECT uid, number, owner_bot_id, conversation_id, title, description, done_means,
                status, question_json, wait_summary, close_note, snoozed_until,
                version, last_event_id, last_activity_at, created_at, updated_at, closed_at
         FROM bot_items
         WHERE owner_bot_id = ?1 AND status NOT IN ('done', 'canceled')
         ORDER BY last_activity_at DESC, number DESC"
    };
    let mut stmt = conn
        .prepare_cached(sql)
        .map_err(|e| format!("prepare list_items: {e}"))?;
    let rows = stmt
        .query_map(params![bot_id], decode_item_row)
        .map_err(|e| format!("query list_items: {e}"))?;
    let mut items = Vec::new();
    for row in rows {
        items.push(row.map_err(|e| format!("decode bot_item: {e}"))?);
    }
    if !items.is_empty() {
        let mut links_by_uid = load_links_for_bot(conn, bot_id)?;
        for item in &mut items {
            if let Some(links) = links_by_uid.remove(&item.uid) {
                item.links = links;
            }
        }
    }
    Ok(items)
}

fn decode_item_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<BotItem> {
    let status_raw: String = row.get(7)?;
    let question_raw: Option<String> = row.get(8)?;
    let status = BotItemStatus::from_db(&status_raw).unwrap_or(BotItemStatus::Working);
    let question = question_raw
        .as_deref()
        .and_then(|s| serde_json::from_str(s).ok());
    Ok(BotItem {
        uid: row.get(0)?,
        number: row.get(1)?,
        owner_bot_id: row.get(2)?,
        conversation_id: row.get(3)?,
        title: row.get(4)?,
        description: row.get(5)?,
        done_means: row.get(6)?,
        status,
        question,
        wait_summary: row.get(9)?,
        close_note: row.get(10)?,
        snoozed_until: row.get(11)?,
        version: row.get(12)?,
        last_event_id: row.get(13)?,
        last_activity_at: row.get(14)?,
        created_at: row.get(15)?,
        updated_at: row.get(16)?,
        closed_at: row.get(17)?,
        links: Vec::new(),
    })
}

fn load_links_for_item(conn: &Connection, item_uid: &str) -> Result<Vec<BotItemLink>, String> {
    let mut stmt = conn
        .prepare_cached(
            "SELECT kind, ref, label, added_event_id FROM bot_item_links WHERE item_uid = ?1 ORDER BY added_event_id ASC",
        )
        .map_err(|e| format!("prepare load_links: {e}"))?;
    let rows = stmt
        .query_map(params![item_uid], |r| {
            let kind_raw: String = r.get(0)?;
            Ok(BotItemLink {
                kind: BotItemLinkKind::from_db(&kind_raw).unwrap_or(BotItemLinkKind::Url),
                target_ref: r.get(1)?,
                target_conversation_id: None,
                label: r.get(2)?,
                added_event_id: r.get(3)?,
            })
        })
        .map_err(|e| format!("query load_links: {e}"))?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row.map_err(|e| format!("decode item link: {e}"))?);
    }
    Ok(out)
}

fn load_links_for_bot(
    conn: &Connection,
    bot_id: &str,
) -> Result<HashMap<String, Vec<BotItemLink>>, String> {
    let mut stmt = conn
        .prepare_cached(
            "SELECT l.item_uid, l.kind, l.ref, l.label, l.added_event_id
             FROM bot_item_links l
             JOIN bot_items i ON i.uid = l.item_uid
             WHERE i.owner_bot_id = ?1
             ORDER BY l.added_event_id ASC",
        )
        .map_err(|e| format!("prepare load_links_for_bot: {e}"))?;
    let rows = stmt
        .query_map(params![bot_id], |r| {
            let uid: String = r.get(0)?;
            let kind_raw: String = r.get(1)?;
            Ok((
                uid,
                BotItemLink {
                    kind: BotItemLinkKind::from_db(&kind_raw).unwrap_or(BotItemLinkKind::Url),
                    target_ref: r.get(2)?,
                    target_conversation_id: None,
                    label: r.get(3)?,
                    added_event_id: r.get(4)?,
                },
            ))
        })
        .map_err(|e| format!("query load_links_for_bot: {e}"))?;
    let mut map: HashMap<String, Vec<BotItemLink>> = HashMap::new();
    for row in rows {
        let (uid, link) = row.map_err(|e| format!("decode bot link: {e}"))?;
        map.entry(uid).or_default().push(link);
    }
    Ok(map)
}

fn truncate_str(s: &str, max_chars: usize) -> String {
    s.chars().take(max_chars).collect()
}

pub fn enrich_item_links_for_ui(app: &AppHandle, item: &mut BotItem) {
    let Some(orch_queue) = app.try_state::<crate::chat::orchestration_queue::OrchestrationQueue>()
    else {
        return;
    };
    for link in &mut item.links {
        if link.kind == BotItemLinkKind::Delegation {
            link.target_conversation_id = orch_queue.delegation_thread_id(&link.target_ref);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bots::types::{BotCreateInput, BotItemAsk};

    #[test]
    fn item_numbers_recover_from_an_old_counter_and_do_not_reuse_deleted_numbers() {
        let dir = tempfile::tempdir().unwrap();
        let store = BotStore::open(dir.path().to_owned()).unwrap();
        let make_bot = |name: &str| {
            store
                .create_bot(BotCreateInput {
                    name: name.into(),
                    ..Default::default()
                })
                .unwrap()
                .0
        };
        let a = make_bot("甲");
        let b = make_bot("乙");
        let add = |store: &BotStore, bot: &str| {
            save_item(
                store,
                bot,
                "conv_home",
                SaveBotItemArgs {
                    title: Some("核对编号".into()),
                    ..Default::default()
                },
            )
            .unwrap()
            .number
        };
        assert_eq!(add(&store, &a.id), 1);
        assert_eq!(add(&store, &b.id), 2);
        store
            .with_conn(|conn| {
                conn.execute(
                    "UPDATE bot_meta SET value = 2 WHERE key = 'next_item_number'",
                    [],
                )
                .map(|_| ())
                .map_err(|e| e.to_string())
            })
            .unwrap();
        let other = BotStore::open(dir.path().to_owned()).unwrap();
        let gate = std::sync::Barrier::new(2);
        let mut numbers = std::thread::scope(|scope| {
            let worker = scope.spawn(|| {
                gate.wait();
                add(&other, &b.id)
            });
            gate.wait();
            [add(&store, &a.id), worker.join().unwrap()]
        });
        numbers.sort_unstable();
        assert_eq!(numbers, [3, 4]);

        assert_eq!(add(&store, &b.id), 5);
        store.delete_bot(&b.id).unwrap();
        assert_eq!(add(&store, &a.id), 6);
    }

    #[test]
    fn items_lifecycle_optimistic_lock_idempotent_answer_and_monthly_journal() {
        let dir = tempfile::tempdir().unwrap();
        let store = BotStore::open(dir.path().to_path_buf()).unwrap();
        let (bot, _) = store
            .create_bot(BotCreateInput {
                name: "看板员工".into(),
                ..Default::default()
            })
            .unwrap();

        let item = save_item(
            &store,
            &bot.id,
            "conv_home",
            SaveBotItemArgs {
                title: Some("核对季度账单".into()),
                done_means: Some("输出核对差异清单".into()),
                status: Some(BotItemStatus::NeedsYou),
                question: Some(BotItemQuestion {
                    comment: Some("发现两笔重复报销，如何处理？".into()),
                    asks: vec![BotItemAsk {
                        id: "action".into(),
                        question: "处理方式".into(),
                        options: vec!["合并剔除".into(), "保留待查".into()],
                        multi: false,
                        recommended: Some("合并剔除".into()),
                    }],
                }),
                actor: json!({ "kind": "bot", "id": bot.id }),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(item.number, 1);
        assert_eq!(item.version, 1);
        assert_eq!(item.status, BotItemStatus::NeedsYou);

        let mut replacement = item.question.clone().unwrap();
        replacement.asks[0].question = "复核后应采用哪种处理方式？".into();
        let revised = save_item(
            &store,
            &bot.id,
            "conv_home",
            SaveBotItemArgs {
                number: Some(item.number),
                expected_version: Some(item.version),
                question: Some(replacement),
                ..Default::default()
            },
        )
        .unwrap();
        let stale = answer_needs_you(
            &store,
            &bot.id,
            item.number,
            item.version,
            json!({ "action": "保留待查" }),
            None,
            "req_old_card",
        );
        assert!(stale.unwrap_err().starts_with("conflict:"));
        let current = get_item_detail(&store, &bot.id, item.number).unwrap().item;
        assert_eq!(current.status, BotItemStatus::NeedsYou);
        assert_eq!(current.version, revised.version);
        assert_eq!(
            current.question.unwrap().asks[0].question,
            "复核后应采用哪种处理方式？"
        );

        // Owner answers with request_id -> transitions to working + idempotent on retry
        let answered = answer_needs_you(
            &store,
            &bot.id,
            1,
            revised.version,
            json!({ "action": "合并剔除" }),
            Some("按推荐方案来"),
            "req_click_1",
        )
        .unwrap();
        assert_eq!(answered.status, BotItemStatus::Working);
        assert_eq!(answered.version, revised.version + 1);
        assert!(answered.question.is_none());

        let duplicate = answer_needs_you(
            &store,
            &bot.id,
            1,
            revised.version,
            json!({ "action": "合并剔除" }),
            Some("按推荐方案来"),
            "req_click_1",
        )
        .unwrap();
        assert_eq!(duplicate.version, answered.version);

        // Stale expected_version must conflict cleanly
        let conflict_err = save_item(
            &store,
            &bot.id,
            "conv_home",
            SaveBotItemArgs {
                number: Some(1),
                status: Some(BotItemStatus::Done),
                expected_version: Some(1),
                actor: json!({ "kind": "bot" }),
                ..Default::default()
            },
        )
        .unwrap_err();
        assert!(conflict_err.contains("conflict:"));

        // Close item -> automatically writes monthly journal entry
        let closed = save_item(
            &store,
            &bot.id,
            "conv_home",
            SaveBotItemArgs {
                number: Some(1),
                status: Some(BotItemStatus::Done),
                close_note: Some("已剔除重复项并导出汇总".into()),
                expected_version: Some(answered.version),
                actor: json!({ "kind": "bot" }),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(closed.status, BotItemStatus::Done);

        let ym = chrono::Local::now().format("%Y-%m").to_string();
        let journal = fs::read_to_string(
            store
                .bot_home_dir(&bot)
                .join("memory/journal")
                .join(format!("{ym}.md")),
        )
        .unwrap();
        assert!(journal.contains("| #1 | done | 核对季度账单"));
    }

    #[test]
    fn sqlite_v1_migration_template_skills_and_automation_settled_wakeup() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("bots.sqlite");
        {
            let conn = rusqlite::Connection::open(&db_path).unwrap();
            conn.execute_batch(
                "CREATE TABLE bot_items (
                    uid TEXT PRIMARY KEY,
                    number INTEGER NOT NULL UNIQUE,
                    owner_bot_id TEXT NOT NULL,
                    conversation_id TEXT NOT NULL,
                    title TEXT NOT NULL,
                    description TEXT NOT NULL DEFAULT '',
                    done_means TEXT NOT NULL DEFAULT '',
                    status TEXT NOT NULL,
                    question_json TEXT,
                    wait_summary TEXT,
                    close_note TEXT,
                    snoozed_until INTEGER,
                    version INTEGER NOT NULL DEFAULT 1,
                    last_event_id INTEGER NOT NULL DEFAULT 0,
                    last_activity_at INTEGER NOT NULL,
                    created_at INTEGER NOT NULL,
                    updated_at INTEGER NOT NULL,
                    closed_at INTEGER
                );
                CREATE TABLE bot_item_links (
                    item_uid TEXT NOT NULL REFERENCES bot_items(uid) ON DELETE CASCADE,
                    kind TEXT NOT NULL CHECK(kind IN ('delegation','schedule','url','file')),
                    ref TEXT NOT NULL,
                    label TEXT,
                    added_event_id INTEGER NOT NULL,
                    PRIMARY KEY (item_uid, kind, ref)
                );",
            )
            .unwrap();
        }

        // Opening BotStore must migrate v1 bot_item_links CHECK constraint cleanly
        let store = BotStore::open(dir.path().to_path_buf()).unwrap();
        let (bot, _) = store
            .create_bot(crate::bots::types::BotCreateInput {
                name: "值班管家".into(),
                template_id: Some("morning-brief".into()),
                ..Default::default()
            })
            .unwrap();

        // Template skills must be indexed in AGENTS.md and surfaced to External CLI instructions
        let agents_md = fs::read_to_string(store.bot_home_dir(&bot).join("AGENTS.md")).unwrap();
        assert!(agents_md.contains("skills/brief-dashboard/SKILL.md"));
        let cli_hint =
            crate::bots::runtime::build_cli_bots_instructions(&store, Some(&bot.id)).unwrap();
        assert!(cli_hint.contains("brief-dashboard"));
        assert!(cli_hint.contains("automation"));

        // Create a waiting item linked to an automation
        let item = save_item(
            &store,
            &bot.id,
            "conv_home",
            SaveBotItemArgs {
                title: Some("等待早间数据抓取工作流".into()),
                status: Some(BotItemStatus::Waiting),
                wait_summary: Some("等待 auto_fetch_1 完成".into()),
                actor: json!({ "kind": "bot", "id": bot.id }),
                ..Default::default()
            },
        )
        .unwrap();
        let linked = set_link(
            &store,
            &bot.id,
            item.number,
            BotItemLinkKind::Automation,
            "auto_fetch_1",
            Some("早间抓取流"),
            false,
            &json!({ "kind": "bot", "id": bot.id }),
        )
        .unwrap();
        assert_eq!(linked.links.len(), 1);
        assert_eq!(linked.links[0].kind, BotItemLinkKind::Automation);

        // Failed automation run must NOT wake the waiting item
        assert!(!settle_waiting_automation_items(
            &store,
            "auto_fetch_1",
            "早间抓取流",
            "error"
        ));
        let still_waiting = get_item_detail(&store, &bot.id, item.number).unwrap();
        assert_eq!(still_waiting.item.status, BotItemStatus::Waiting);

        // Successful automation run wakes the item to `working` and queues `owed` mail
        assert!(settle_waiting_automation_items(
            &store,
            "auto_fetch_1",
            "早间抓取流",
            "success"
        ));
        let woke = get_item_detail(&store, &bot.id, item.number).unwrap();
        assert_eq!(woke.item.status, BotItemStatus::Working);
        assert!(woke.item.wait_summary.is_none());
        assert_eq!(woke.events[0].kind, "wait_ended");

        let owed_count: i64 = store
            .with_conn(|conn| {
                conn.query_row(
                    "SELECT COUNT(*) FROM bot_item_events WHERE item_uid = ?1 AND mail_state = 'owed'",
                    params![woke.item.uid],
                    |r| r.get(0),
                )
                .map_err(|e| e.to_string())
            })
            .unwrap();
        assert_eq!(owed_count, 1);
    }
}
