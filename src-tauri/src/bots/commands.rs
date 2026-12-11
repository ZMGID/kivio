use serde::Deserialize;
use serde_json::{json, Value};
use tauri::{AppHandle, Manager};

use super::items::{self, SaveBotItemArgs};
use super::memory;
use super::templates::builtin_templates;
use super::tidy_up::{self, TidyUpOutcome};
use super::types::{
    BotCreateInput, BotHomeDocument, BotItem, BotItemDetail, BotItemQuestion, BotItemStatus,
    BotMemoryHistoryEntry, BotPagePreview, BotPageSummary, BotSummary, BotTemplate, BotUpdateInput,
    BotsSnapshot,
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
pub async fn bots_get_usage(
    app: AppHandle,
    bot_id: String,
    days: Option<u32>,
) -> Result<crate::usage::BotUsageReport, String> {
    let bot = service(&app).store.get_bot(&bot_id)?;
    let days = days.unwrap_or(7).clamp(1, 90);
    let since = super::store::now_secs() - i64::from(days) * 86_400;
    let mut ids = crate::chat::repository::repository(&app)
        .bot_conversation_ids(&app, &bot.id, true)
        .await
        .map_err(crate::chat::repository::repository_error)?
        .into_iter()
        .collect::<std::collections::HashSet<_>>();
    ids.extend(bot.home_conversation_id);
    tauri::async_runtime::spawn_blocking(move || {
        let scheduler = crate::scheduled_tasks::service(&app);
        let runs = scheduler.runs_for_conversations(&ids)?;
        let state = app.state::<crate::state::AppState>();
        crate::usage::summarize_bot_usage(&state.usage_dir, bot.id, days, since, &ids, &runs)
    })
    .await
    .map_err(|err| err.to_string())?
}

#[tauri::command]
pub fn bots_list_pages(app: AppHandle, bot_id: String) -> Result<Vec<BotPageSummary>, String> {
    service(&app).store.list_pages(&bot_id)
}

#[tauri::command]
pub fn bots_open_page_preview(
    app: AppHandle,
    bot_id: String,
    page_id: String,
) -> Result<BotPagePreview, String> {
    let (page, html) = service(&app).store.read_page(&bot_id, &page_id)?;
    let (id, url) = crate::html_preview::create_rendered_preview(html)?;
    Ok(BotPagePreview {
        id,
        url,
        slug: page.slug,
        title: page.title,
        height: page.height,
        revision: page.revision,
        updated_at: page.updated_at,
    })
}

#[tauri::command]
pub fn bots_open_page_in_browser(
    app: AppHandle,
    bot_id: String,
    page_id: String,
    theme_css: String,
) -> Result<(), String> {
    let (_, html) = service(&app).store.read_page(&bot_id, &page_id)?;
    crate::html_preview::open_in_browser(app, &html, &theme_css)
}

#[tauri::command]
pub fn bots_delete_page(app: AppHandle, bot_id: String, page_id: String) -> Result<(), String> {
    service(&app).store.delete_page(&bot_id, &page_id)?;
    emit_changed(&app);
    Ok(())
}

#[tauri::command]
pub fn bots_vault_list(app: AppHandle) -> Result<Vec<super::vault::VaultSecretMeta>, String> {
    super::vault::list(&app)
}

#[tauri::command]
pub fn bots_vault_upsert(
    app: AppHandle,
    input: super::vault::VaultSecretUpsertInput,
) -> Result<super::vault::VaultSecretMeta, String> {
    super::vault::save_secret(&app, input)
}

#[tauri::command]
pub fn bots_vault_delete(app: AppHandle, id: String) -> Result<(), String> {
    super::vault::delete(&app, &id)
}

#[tauri::command]
pub fn bots_get_peer_request(
    app: AppHandle,
    request_id: String,
) -> Result<Option<super::peer::PeerRequestStatus>, String> {
    super::peer::peer_request_status(&service(&app).store, &request_id)
}

use super::store::direct::{
    DirectContact, DirectDelivery, DirectMessage, DirectPage, DirectPageQuery,
};

#[tauri::command]
pub(crate) fn bot_dm_contacts(
    app: AppHandle,
    bot_id: String,
) -> Result<Vec<DirectContact>, String> {
    service(&app).store.direct_contacts(&bot_id)
}

#[tauri::command]
pub(crate) async fn bot_dm_receiving_topics(
    app: AppHandle,
    bot_id: String,
) -> Result<Vec<super::routing::ReceivableTopic>, String> {
    let bot = service(&app).store.get_bot(&bot_id)?;
    super::routing::list_topics(&app, &bot).await
}

#[tauri::command]
pub(crate) fn bot_dm_page(
    app: AppHandle,
    bot_id: String,
    peer_bot_id: String,
    thread_id: Option<String>,
    message_id: Option<String>,
    before: Option<i64>,
    after: Option<i64>,
    limit: Option<u32>,
) -> Result<DirectPage, String> {
    let mut page = service(&app).store.direct_page(&DirectPageQuery {
        bot_id,
        peer_bot_id,
        thread_id,
        message_id,
        before,
        after,
        limit,
    })?;
    super::direct::enrich_page(&app, &mut page);
    Ok(page)
}

fn participant_message(app: &AppHandle, bot_id: &str, id: &str) -> Result<DirectMessage, String> {
    service(app)
        .store
        .direct_message(id)?
        .filter(|m| m.from_bot_id == bot_id || m.to_bot_id == bot_id)
        .ok_or_else(|| "此 Bot 无法访问该私聊消息".into())
}

#[tauri::command]
pub(crate) async fn bot_dm_retry(
    app: AppHandle,
    bot_id: String,
    message_id: String,
) -> Result<(), String> {
    let bots = service(&app);
    let _lock = bots.peer_send_lock.lock().await;
    let m = participant_message(&app, &bot_id, &message_id)?;
    if m.delivery == DirectDelivery::Failed {
        app.state::<crate::chat::orchestration_queue::OrchestrationQueue>()
            .release_finished_direct_attempt(&message_id)?;
        bots.store.direct_retry(&message_id, m.binding_version)?;
        super::direct::changed(&app, &message_id);
        bots.peer_mail_changed.notify_one();
    } else if m.delivery == DirectDelivery::Delivered && !m.has_reply {
        super::direct::retry_delivered(&app, &m).await?;
    }
    Ok(())
}

#[tauri::command]
pub(crate) async fn bot_dm_rebind(
    app: AppHandle,
    bot_id: String,
    message_id: String,
    conversation_id: String,
    binding_version: i64,
) -> Result<(), String> {
    let bots = service(&app);
    let _lock = bots.peer_send_lock.lock().await;
    let m = participant_message(&app, &bot_id, &message_id)?;
    if m.target_conversation_id == conversation_id && m.binding_version > binding_version {
        return Ok(());
    }
    if m.delivery != DirectDelivery::NeedsTopic || m.binding_version != binding_version {
        return Err("接收话题已变更，请刷新往来后重试".into());
    }
    let target = crate::chat::storage::load_conversation(&app, &conversation_id)?;
    super::routing::validate_receiving_topic(&app, &target, &m.to_bot_id)?;
    // A rebind also retargets siblings in this direction. Settle inputs committed just
    // before a crash and fence a queued send's final chat write while switching the binding.
    if crate::chat::storage::conversation_file_path(&app, &m.target_conversation_id)?
        .try_exists()
        .map_err(|e| e.to_string())?
    {
        let old = crate::chat::storage::load_conversation(&app, &m.target_conversation_id)?;
        for received in old.messages.iter().filter(|entry| {
            entry.role == "user"
                && entry.bot_direct_message.as_ref().is_some_and(|r| {
                    r["threadId"] == m.thread_id && r["recipientBotId"] == m.to_bot_id
                })
        }) {
            if bots.store.direct_set_delivery(
                &received.id,
                binding_version,
                DirectDelivery::Delivered,
                None,
                0,
            )? {
                super::direct::changed(&app, &received.id);
            }
        }
    }
    if !bots
        .store
        .direct_rebind(&message_id, binding_version, &conversation_id)?
    {
        return Err("接收话题已变更，请刷新往来后重试".into());
    }
    super::direct::changed(&app, &message_id);
    bots.peer_mail_changed.notify_one();
    Ok(())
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
    // Older clients may have promised the user that their files would be kept.
    if delete_home_folder != Some(true) {
        return Err("请刷新界面，确认同时删除 Bot 及其家目录后重试。".into());
    }
    delete_bot_and_cleanup(&app, &bot_id).await?;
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
    expected_version: i64,
    answers: Value,
    note: Option<String>,
    request_id: String,
) -> Result<BotItem, String> {
    let mut item = items::answer_needs_you(
        &service(&app).store,
        &bot_id,
        number,
        expected_version,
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
