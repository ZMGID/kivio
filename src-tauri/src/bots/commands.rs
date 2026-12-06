use serde::Deserialize;
use serde_json::{json, Value};
use tauri::AppHandle;

use super::items::{self, SaveBotItemArgs};
use super::memory;
use super::templates::builtin_templates;
use super::tidy_up::{self, TidyUpOutcome};
use super::types::{
    BotCreateInput, BotHomeDocument, BotItem, BotItemDetail, BotItemQuestion, BotItemStatus,
    BotMemoryHistoryEntry, BotSummary, BotTemplate, BotUpdateInput, BotsSnapshot,
};
use super::{
    create_bot_and_home_chat, create_bot_topic_conversation, delete_bot_and_cleanup, emit_changed,
    ensure_home_conversation, service, update_bot_and_sync,
};

#[tauri::command]
pub fn bots_get_snapshot(app: AppHandle) -> Result<BotsSnapshot, String> {
    service(&app).store.snapshot()
}

#[tauri::command]
pub fn bots_list_templates() -> Vec<BotTemplate> {
    builtin_templates()
}

#[tauri::command]
pub async fn bots_create(
    app: AppHandle,
    input: BotCreateInput,
) -> Result<serde_json::Value, String> {
    let (bot, conversation) = create_bot_and_home_chat(&app, input).await?;
    Ok(serde_json::json!({
        "bot": bot,
        "homeConversation": conversation,
    }))
}

#[tauri::command]
pub async fn bots_open_home_chat(
    app: AppHandle,
    bot_id: String,
) -> Result<serde_json::Value, String> {
    let conversation = ensure_home_conversation(&app, &bot_id).await?;
    Ok(serde_json::json!({
        "conversation": conversation,
    }))
}

#[tauri::command]
pub async fn bots_create_topic_chat(
    app: AppHandle,
    bot_id: String,
    title: Option<String>,
) -> Result<serde_json::Value, String> {
    let conversation = create_bot_topic_conversation(&app, &bot_id, title).await?;
    Ok(serde_json::json!({
        "conversation": conversation,
    }))
}

#[tauri::command]
pub async fn bots_update(
    app: AppHandle,
    bot_id: String,
    patch: BotUpdateInput,
) -> Result<BotSummary, String> {
    update_bot_and_sync(&app, &bot_id, patch).await
}

#[tauri::command]
pub fn bots_reorder(app: AppHandle, ordered_ids: Vec<String>) -> Result<BotsSnapshot, String> {
    service(&app).store.reorder_bots(&ordered_ids)?;
    let snapshot = service(&app).store.snapshot()?;
    emit_changed(&app);
    Ok(snapshot)
}

#[tauri::command]
pub async fn bots_delete(
    app: AppHandle,
    bot_id: String,
    delete_home_folder: Option<bool>,
) -> Result<serde_json::Value, String> {
    delete_bot_and_cleanup(&app, &bot_id, delete_home_folder.unwrap_or(false)).await?;
    Ok(serde_json::json!({ "success": true }))
}

#[tauri::command]
pub fn bots_read_home_doc(
    app: AppHandle,
    bot_id: String,
    file_name: String,
) -> Result<BotHomeDocument, String> {
    match file_name.trim() {
        "SOUL.md" => service(&app).store.read_soul_document(&bot_id),
        "MEMORY.md" => service(&app).store.read_memory_document(&bot_id),
        other => Err(format!("不支持读取该文档: {other}")),
    }
}

#[tauri::command]
pub fn bots_write_home_doc(
    app: AppHandle,
    bot_id: String,
    file_name: String,
    content: String,
    expected_signature: Option<String>,
) -> Result<BotHomeDocument, String> {
    let bots = service(&app);
    let doc = match file_name.trim() {
        "SOUL.md" => bots.store.write_home_doc_cas(
            &bot_id,
            "SOUL.md",
            &content,
            expected_signature.as_deref(),
        )?,
        "MEMORY.md" => bots.memory_turns.write_owner_memory_doc(
            &bots.store,
            &bot_id,
            &content,
            expected_signature.as_deref(),
        )?,
        other => return Err(format!("不支持写入该文档: {other}")),
    };
    emit_changed(&app);
    Ok(doc)
}

#[tauri::command]
pub fn bots_mark_items_seen(
    app: AppHandle,
    bot_id: String,
    seen_event_id: Option<i64>,
) -> Result<serde_json::Value, String> {
    service(&app)
        .store
        .mark_items_seen(&bot_id, seen_event_id)?;
    emit_changed(&app);
    Ok(serde_json::json!({ "success": true }))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OwnerSaveItemInput {
    #[serde(default)]
    pub number: Option<i64>,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub done_means: Option<String>,
    #[serde(default)]
    pub status: Option<BotItemStatus>,
    #[serde(default)]
    pub question: Option<BotItemQuestion>,
    #[serde(default)]
    pub wait_summary: Option<String>,
    #[serde(default)]
    pub close_note: Option<String>,
    #[serde(default)]
    pub expected_version: Option<i64>,
}

#[tauri::command]
pub fn bots_list_items(
    app: AppHandle,
    bot_id: String,
    include_closed: Option<bool>,
) -> Result<Vec<BotItem>, String> {
    let mut list = items::list_items(
        &service(&app).store,
        &bot_id,
        include_closed.unwrap_or(false),
    )?;
    for item in &mut list {
        items::enrich_item_links_for_ui(&app, item);
    }
    Ok(list)
}

#[tauri::command]
pub fn bots_get_item_detail(
    app: AppHandle,
    bot_id: String,
    number: i64,
) -> Result<BotItemDetail, String> {
    let mut detail = items::get_item_detail(&service(&app).store, &bot_id, number)?;
    items::enrich_item_links_for_ui(&app, &mut detail.item);
    Ok(detail)
}

#[tauri::command]
pub async fn bots_save_item(
    app: AppHandle,
    bot_id: String,
    input: OwnerSaveItemInput,
) -> Result<BotItem, String> {
    let home = ensure_home_conversation(&app, &bot_id).await?;
    let item = items::save_item(
        &service(&app).store,
        &bot_id,
        &home.id,
        SaveBotItemArgs {
            number: input.number,
            title: input.title,
            description: input.description,
            done_means: input.done_means,
            status: input.status,
            question: input.question,
            wait_summary: input.wait_summary,
            close_note: input.close_note,
            expected_version: input.expected_version,
            conversation_id: None,
            actor: json!({ "kind": "owner" }),
            wake_on_working: true,
        },
    )?;
    emit_changed(&app);
    if item.status == BotItemStatus::Working {
        items::drain_owed_item_mail(&app).await;
    }
    Ok(item)
}

#[tauri::command]
pub async fn bots_comment_item(
    app: AppHandle,
    bot_id: String,
    number: i64,
    body: String,
    wake_bot: Option<bool>,
    request_id: Option<String>,
) -> Result<BotItem, String> {
    let wake = wake_bot.unwrap_or(true);
    let item = items::add_comment(
        &service(&app).store,
        &bot_id,
        number,
        &body,
        &json!({ "kind": "owner" }),
        wake,
        request_id.as_deref(),
    )?;
    emit_changed(&app);
    if wake {
        items::drain_owed_item_mail(&app).await;
    }
    Ok(item)
}

#[tauri::command]
pub async fn bots_answer_needs_you(
    app: AppHandle,
    bot_id: String,
    number: i64,
    answers: Value,
    note: Option<String>,
    request_id: String,
) -> Result<BotItem, String> {
    let mut item = items::answer_needs_you(
        &service(&app).store,
        &bot_id,
        number,
        answers,
        note.as_deref(),
        &request_id,
    )?;
    items::enrich_item_links_for_ui(&app, &mut item);
    emit_changed(&app);
    items::drain_owed_item_mail(&app).await;
    Ok(item)
}

#[tauri::command]
pub fn bots_list_memory_history(
    app: AppHandle,
    bot_id: String,
    limit: Option<usize>,
) -> Result<Vec<BotMemoryHistoryEntry>, String> {
    memory::list_memory_history(&service(&app).store, &bot_id, limit.unwrap_or(50))
}

#[tauri::command]
pub fn bots_undo_memory_change(
    app: AppHandle,
    bot_id: String,
    history_id: String,
) -> Result<BotHomeDocument, String> {
    let bots = service(&app);
    let doc = {
        let mutex = bots.memory_turns.bot_mutex(&bot_id);
        let _serial = mutex.lock();
        let prev_doc = bots.store.read_memory_document(&bot_id)?;
        memory::undo_memory_change(&bots.store, &bot_id, &history_id)?;
        let updated = bots.store.read_memory_document(&bot_id)?;
        // Rebase active turn baselines so the turn-end guard doesn't refill what was undone.
        bots.memory_turns.reconcile_external_change(
            &bot_id,
            None,
            &prev_doc.content,
            &updated.content,
        );
        updated
    };
    emit_changed(&app);
    Ok(doc)
}

#[tauri::command]
pub async fn bots_run_tidy_up_now(app: AppHandle, bot_id: String) -> Result<TidyUpOutcome, String> {
    // tidy-up rebases active turn baselines itself after applying its ops.
    tidy_up::run_tidy_up_now(&app, &bot_id).await
}
