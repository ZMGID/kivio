use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;

use serde_json::Value;
use tauri::{AppHandle, Emitter, Manager, State};
use tauri_plugin_shell::ShellExt;
use uuid::Uuid;

use crate::chat::agent_preparation as agent_prepare;
use crate::chat::attachments::{save_message_attachments, title_source_for_user_message};
use crate::chat::storage::{
    archive_assistant, assistant_snapshot, create_assistant, create_set, delete_project,
    delete_set, duplicate_assistant, find_project_by_id, find_project_by_name, find_set_by_id,
    get_assistants, get_projects, get_sets, load_conversation, update_assistant, update_project,
    update_set,
};
use crate::chat::{
    AgentPlanState, AgentTodoState, Attachment, ChatAssistant, ChatMessage, Conversation,
    ConversationContextState, ConversationListItem,
};
use crate::settings::Settings;
use crate::skills;
use crate::state::AppState;

use super::history_tool_results::DeferredToolResults;
use super::messages::reconcile_orphan_tool_segments;

/// 外部入口（如 Lens 交接）预置会话历史时的一条消息。
#[derive(Debug, Clone, serde::Deserialize)]
pub(crate) struct ExternalConversationMessage {
    pub role: String,
    pub content: String,
}

pub(super) fn chat_memory_prompt_for_request(
    app: &AppHandle,
    settings: &Settings,
) -> (Option<String>, Option<String>) {
    if !settings.chat_memory.enabled {
        return (None, None);
    }
    match crate::chat::memory::l1_prompt_block(app) {
        Ok(prompt) => (prompt, None),
        Err(err) => (None, Some(err)),
    }
}

/// Resolves the conversation's project binding into prompt context so the
/// model knows the path base before generating file tool arguments.
pub(super) fn project_prompt_context_for(
    app: &AppHandle,
    conversation: &Conversation,
) -> Option<agent_prepare::ProjectPromptContext> {
    let project = crate::chat::storage::resolve_conversation_project(app, conversation)
        .ok()
        .flatten()?;
    Some(agent_prepare::ProjectPromptContext {
        name: project.name,
        root_path: project
            .root_path
            .map(|root| root.trim().to_string())
            .filter(|root| !root.is_empty()),
    })
}

/// 获取对话列表
#[tauri::command]
pub(crate) async fn chat_get_conversations(
    app: AppHandle,
    offset: usize,
    limit: usize,
    folder: Option<String>,
    project_id: Option<String>,
    set_id: Option<String>,
    sidebar: Option<bool>,
    bot_id: Option<String>,
) -> Result<serde_json::Value, String> {
    let sidebar = sidebar.unwrap_or(false);
    let (read_offset, read_limit) = if sidebar || bot_id.is_some() {
        (0, usize::MAX)
    } else {
        (offset, limit)
    };
    let mut conversations = crate::chat::repository::repository(&app)
        .list(&app, read_offset, read_limit, folder, project_id, set_id)
        .await
        .map_err(crate::chat::repository::repository_error)?;
    if let Some(bot_id) = &bot_id {
        conversations.retain(|item| item.bot_id.as_ref() == Some(bot_id));
        if !sidebar {
            conversations = conversations.into_iter().skip(offset).take(limit).collect();
        }
    }
    let queue = app.try_state::<crate::chat::orchestration_queue::OrchestrationQueue>();
    let delegated_parents = if sidebar {
        let owners = queue
            .as_ref()
            .map(|queue| queue.delegation_owners())
            .unwrap_or_default();
        let active_ids: HashSet<&str> = conversations.iter().map(|c| c.id.as_str()).collect();
        let missing_owners: HashSet<String> = owners
            .values()
            .filter(|owner| !active_ids.contains(owner.as_str()))
            .cloned()
            .collect();
        let extra_ancestors = if missing_owners.is_empty() {
            Vec::new()
        } else {
            crate::chat::repository::repository(&app)
                .list_by_ids(&app, missing_owners)
                .await
                .map_err(crate::chat::repository::repository_error)?
        };
        let parents = sidebar_delegated_parents(&conversations, &extra_ancestors, &owners);
        conversations = conversations
            .into_iter()
            .filter(|item| !parents.contains_key(&item.id))
            .skip(offset)
            .take(limit)
            .collect();
        parents
    } else {
        BTreeMap::new()
    };
    let mut conversations = serde_json::to_value(conversations).map_err(|e| e.to_string())?;
    if let Some(items) = conversations.as_array_mut() {
        for item in items {
            if let Some(id) = item["id"].as_str().map(str::to_owned) {
                crate::peer_handoff::attach_thread_peer_metadata(&app, &id, item);
                if let Some(queue) = queue.as_ref().filter(|q| q.has_triage(&id)) {
                    if let Ok(thread) = load_conversation(&app, &id) {
                        item["triage"] = queue.triage_status(
                            &thread,
                            app.state::<AppState>()
                                .chat_runtime()
                                .has_active_reply(&thread.id),
                        );
                    }
                }
            }
        }
    }
    Ok(serde_json::json!({
        "success": true,
        "conversations": conversations,
        "delegatedParents": delegated_parents,
    }))
}

fn sidebar_delegated_parents(
    conversations: &[ConversationListItem],
    extra_ancestors: &[ConversationListItem],
    owners: &BTreeMap<String, String>,
) -> BTreeMap<String, ConversationListItem> {
    let by_id: HashMap<_, _> = conversations
        .iter()
        .chain(extra_ancestors.iter())
        .map(|conversation| (conversation.id.as_str(), conversation))
        .collect();
    owners
        .keys()
        .filter_map(|child| {
            let mut ancestor = child.as_str();
            let mut visited = HashSet::from([ancestor]);
            while let Some(parent) = owners
                .get(ancestor)
                .map(String::as_str)
                .filter(|parent| by_id.contains_key(parent))
            {
                if !visited.insert(parent) {
                    return None;
                }
                ancestor = parent;
            }
            (ancestor != child.as_str()).then(|| (child.clone(), by_id[ancestor].clone()))
        })
        .collect()
}

#[tauri::command]
pub(crate) async fn chat_get_conversation_summaries(
    app: AppHandle,
    ids: HashSet<String>,
) -> Result<Vec<ConversationListItem>, String> {
    crate::chat::repository::repository(&app)
        .list_by_ids(&app, ids)
        .await
        .map_err(crate::chat::repository::repository_error)
}

#[cfg(test)]
mod sidebar_tests {
    use super::*;

    fn list_item(id: &str, archived: bool) -> ConversationListItem {
        serde_json::from_value(serde_json::json!({
            "id": id, "title": id, "preview": "", "provider_id": "", "model": "",
            "message_count": 0, "created_at": 0, "updated_at": 0, "archived": archived
        }))
        .unwrap()
    }

    #[test]
    fn sidebar_delegations_follow_existing_ancestors_including_archived_and_keep_deleted_orphans() {
        let active = vec![
            list_item("parent", false),
            list_item("child", false),
            list_item("grandchild", false),
            list_item("child-of-archived", false),
            list_item("orphan", false),
        ];
        let extra = vec![list_item("archived-parent", true)];
        let owners = BTreeMap::from([
            ("child".into(), "parent".into()),
            ("grandchild".into(), "child".into()),
            ("child-of-archived".into(), "archived-parent".into()),
            ("orphan".into(), "deleted-parent".into()),
            ("archived-child".into(), "parent".into()),
        ]);
        let parents = sidebar_delegated_parents(&active, &extra, &owners);

        assert_eq!(parents.len(), 4);
        assert_eq!(parents["child"].id, "parent");
        assert_eq!(parents["grandchild"].id, "parent");
        assert_eq!(parents["child-of-archived"].id, "archived-parent");
        assert_eq!(parents["archived-child"].id, "parent");
        assert!(!parents.contains_key("orphan"));
    }

    #[test]
    fn library_exclusion_hides_children_with_existing_parents_and_keeps_orphans() {
        let existing_owners = vec![
            list_item("parent", false),
            list_item("archived-parent", true),
            list_item("orphan-parent", false),
        ];
        let owners = BTreeMap::from([
            ("child".into(), "parent".into()),
            ("archived-child".into(), "archived-parent".into()),
            ("orphan-parent".into(), "deleted-root".into()),
            ("orphan-grandchild".into(), "orphan-parent".into()),
        ]);
        let excluded: HashSet<String> = sidebar_delegated_parents(&existing_owners, &[], &owners)
            .into_keys()
            .collect();

        assert!(excluded.contains("child"));
        assert!(excluded.contains("archived-child"));
        assert!(excluded.contains("orphan-grandchild"));
        assert!(!excluded.contains("orphan-parent"));
    }
}

/// 全量搜索对话（不止侧栏默认加载的前 N 个）。先按标题/预览/文件夹匹配元数据，
/// 未命中再全文扫消息正文（content + reasoning），让搜索能找到深埋在对话中间的内容。
#[tauri::command]
pub(crate) async fn chat_search_conversations(
    app: AppHandle,
    window: tauri::WebviewWindow,
    query: String,
    limit: usize,
    scope: Option<crate::chat::storage::ConversationSearchScope>,
) -> Result<serde_json::Value, String> {
    let conversations = crate::chat::repository::repository(&app)
        .search(
            &app,
            window.label(),
            &query,
            limit,
            scope.unwrap_or_default(),
        )
        .await
        .map_err(crate::chat::repository::repository_error)?;
    Ok(serde_json::json!({
        "success": true,
        "conversations": conversations,
    }))
}

/// 对话库统一查询（扩展 → 对话库）。返回 `{ items, total }`。
#[tauri::command]
pub(crate) async fn chat_query_conversations(
    app: AppHandle,
    offset: Option<usize>,
    limit: Option<usize>,
    sort: Option<String>,
    order: Option<String>,
    q: Option<String>,
    full_text: Option<bool>,
    shelf: Option<String>,
    project_id: Option<String>,
    set_id: Option<String>,
    assistant_id: Option<String>,
    provider_id: Option<String>,
    runtime_kind: Option<String>,
) -> Result<serde_json::Value, String> {
    let exclude_ids = if let Some(queue) =
        app.try_state::<crate::chat::orchestration_queue::OrchestrationQueue>()
    {
        let owners = queue.delegation_owners();
        if owners.is_empty() {
            HashSet::new()
        } else {
            let owner_ids: HashSet<String> = owners.values().cloned().collect();
            let existing_owners = crate::chat::repository::repository(&app)
                .list_by_ids(&app, owner_ids)
                .await
                .map_err(crate::chat::repository::repository_error)?;
            sidebar_delegated_parents(&existing_owners, &[], &owners)
                .into_keys()
                .collect()
        }
    } else {
        HashSet::new()
    };
    let query = crate::chat::storage::ConversationLibraryQuery {
        offset: offset.unwrap_or(0),
        limit: limit.unwrap_or(80),
        sort: sort.unwrap_or_else(|| "updated".into()),
        order: order.unwrap_or_else(|| "desc".into()),
        q,
        full_text: full_text.unwrap_or(true),
        shelf: shelf.unwrap_or_else(|| "all".into()),
        project_id,
        set_id,
        assistant_id,
        provider_id,
        runtime_kind,
        exclude_ids,
    };
    let page = crate::chat::repository::repository(&app)
        .query_library(&app, query)
        .await
        .map_err(crate::chat::repository::repository_error)?;
    Ok(serde_json::json!({
        "success": true,
        "items": page.items,
        "total": page.total,
    }))
}

/// Initialize or explicitly reload one conversation's skill catalog. No model request.
#[tauri::command]
pub(crate) async fn chat_session_skills(
    app: AppHandle,
    state: State<'_, AppState>,
    conversation_id: String,
    reload: Option<bool>,
) -> Result<skills::SkillListResult, String> {
    let settings = state.settings_read().clone();
    let (cwd, bot_skills_changed) = {
        let app = app.clone();
        let id = conversation_id.clone();
        let working_directory = settings.chat_tools.native_tools.working_directory.clone();
        tauri::async_runtime::spawn_blocking(
            move || -> Result<(std::path::PathBuf, bool), String> {
                let conversation = crate::chat::history_projection::get_metadata(&app, &id)?;
                let skills_changed = crate::bots::check_and_refresh_bot_skills(&app, &conversation);
                let dir = if conversation.agent_runtime.is_external() {
                    crate::external_agents::workspace::resolve_loaded_cwd(&app, &conversation)?
                } else {
                    crate::chat::storage::resolve_conversation_working_directory(
                        &app,
                        &conversation,
                        &working_directory,
                    )?
                };
                Ok((dir, skills_changed))
            },
        )
        .await
        .map_err(|e| format!("resolve session skill directory: {e}"))??
    };
    let registry = state
        .chat_runtime()
        .skill_registry(
            &app,
            &conversation_id,
            &settings.chat_tools.skill_scan_paths,
            Some(&cwd),
            reload.unwrap_or(false) || bot_skills_changed,
        )
        .await?;
    Ok(skills::SkillListResult {
        success: true,
        skills: registry.metas(),
        warnings: registry.warnings.clone(),
        error: None,
    })
}

/// 获取对话详情
#[tauri::command]
pub(crate) async fn chat_get_conversation(
    app: AppHandle,
    conversation_id: String,
) -> Result<serde_json::Value, String> {
    let repository = crate::chat::repository::repository(&app);
    // 存量迁移：老会话的 `model_messages` 里可能还躺着图片 base64（外置是后来才补的）。
    // 打开时顺手外置一次，之后这份 JSON 就回到 KB 量级。一次读盘；无图不写。
    // 迁移失败只记警告——它是优化，绝不该挡住打开会话。
    let mut conversation = match repository
        .externalize_stored_images(&app, &conversation_id)
        .await
    {
        Ok(conversation) => conversation,
        Err(err) => {
            eprintln!("externalize stored images failed ({conversation_id}): {err}");
            repository
                .get(&app, &conversation_id)
                .await
                .map_err(crate::chat::repository::repository_error)?
        }
    };
    reconcile_conversation_orphan_tool_segments(&mut conversation);
    if let Some(queue) = app.try_state::<crate::chat::orchestration_queue::OrchestrationQueue>() {
        match queue.mark_viewed(&conversation_id) {
            Ok(true) => {
                let _ = app.emit("chat-conversations-changed", ());
            }
            Ok(false) => {}
            Err(error) => eprintln!("mark conversation viewed ({conversation_id}): {error}"),
        }
    }
    strip_transcripts_for_frontend(&mut conversation);
    let mut conv_value = serde_json::to_value(&conversation).map_err(|e| e.to_string())?;
    crate::peer_handoff::attach_thread_peer_metadata(&app, &conversation.id, &mut conv_value);
    Ok(serde_json::json!({
        "success": true,
        "conversation": conv_value,
    }))
}

#[derive(serde::Serialize)]
pub(crate) struct HistoryWindowResponse {
    success: bool,
    conversation: Conversation,
    history_start: usize,
    history_total: usize,
    history_turn_count: usize,
    history_usage: Vec<crate::chat::history_projection::ProviderTokenUsage>,
    history_source: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    history_gap: Option<std::ops::Range<usize>>,
    history_directory: Vec<Value>,
    history_artifacts: Vec<crate::chat::model::ModelArtifact>,
    #[serde(skip_serializing_if = "DeferredToolResults::is_empty")]
    deferred_tool_results: DeferredToolResults,
    read_ms: f64,
    prepare_ms: f64,
}

#[derive(serde::Serialize)]
pub(crate) struct HistoryPageResponse {
    success: bool,
    revision: u64,
    history_source: String,
    start: usize,
    end: usize,
    total: usize,
    messages: Vec<ChatMessage>,
    history_directory: Vec<Value>,
    history_artifacts: Vec<crate::chat::model::ModelArtifact>,
    #[serde(skip_serializing_if = "DeferredToolResults::is_empty")]
    deferred_tool_results: DeferredToolResults,
}

/// Return a bounded first-paint window and a compact turn directory. The
/// repository remains authoritative; edits and sends still use full snapshots.
#[tauri::command]
pub(crate) async fn chat_get_conversation_window(
    app: AppHandle,
    conversation_id: String,
    anchor_message_id: Option<String>,
    defer_tool_results: Option<bool>,
    mark_viewed: Option<bool>,
) -> Result<Value, String> {
    let started = std::time::Instant::now();
    let app_for_view = app.clone();
    let id_for_view = conversation_id.clone();
    let response = crate::chat::repository::repository(&app)
        .with_existing_conversation_storage(&app, &conversation_id, move |app, id| {
            crate::chat::history_projection::read(app, id, |view| {
                let mut conversation = view.metadata(app)?;
                let read_ms = started.elapsed().as_secs_f64() * 1_000.0;
                let ranges = view.window_ranges(
                    anchor_message_id.as_deref(),
                    defer_tool_results.unwrap_or(false),
                )?;
                let start = ranges[0].start;
                let history_gap = ranges.get(1).map(|tail| ranges[0].end..tail.start);
                let history_directory = view.directory(&ranges)?;
                let page = view.messages(app, id, &ranges, defer_tool_results.unwrap_or(false))?;
                conversation.messages = page.messages;
                Ok(HistoryWindowResponse {
                    success: true,
                    conversation,
                    history_start: start,
                    history_total: view.total,
                    history_turn_count: view.turn_count,
                    history_usage: view.usage()?,
                    history_source: view.source.clone(),
                    history_gap,
                    history_directory,
                    history_artifacts: page.artifacts,
                    deferred_tool_results: page.deferred,
                    read_ms,
                    prepare_ms: started.elapsed().as_secs_f64() * 1_000.0 - read_ms,
                })
            })
        })
        .await?;
    if mark_viewed == Some(true) {
        if let Some(queue) =
            app_for_view.try_state::<crate::chat::orchestration_queue::OrchestrationQueue>()
        {
            match queue.mark_viewed(&id_for_view) {
                Ok(true) => {
                    let _ = app_for_view.emit("chat-conversations-changed", ());
                }
                Ok(false) => {}
                Err(error) => {
                    eprintln!("mark conversation viewed ({id_for_view}): {error}");
                }
            }
        }
    }
    let mut payload = serde_json::to_value(response).map_err(|e| e.to_string())?;
    if let Some(conv_obj) = payload.get_mut("conversation") {
        crate::peer_handoff::attach_thread_peer_metadata(&app_for_view, &id_for_view, conv_obj);
    }
    Ok(payload)
}

#[tauri::command]
pub(crate) async fn chat_get_conversation_directory(
    app: AppHandle,
    conversation_id: String,
) -> Result<Value, String> {
    crate::chat::repository::repository(&app)
        .with_existing_conversation_storage(&app, &conversation_id, |app, id| {
            crate::chat::history_projection::read(app, id, |view| {
                Ok(serde_json::json!({"revision":view.revision, "history_directory":view.directory(&[0..view.total])?}))
            })
        }).await
}

pub(crate) fn history_boundary_directory(
    conversation: &Conversation,
    message_indices: &std::collections::HashMap<String, usize>,
) -> Vec<Value> {
    let mut directory = Vec::new();
    for record in &conversation.context_state.compaction_boundaries {
        let anchor = record
            .display_after_message_id
            .as_deref()
            .filter(|anchor| message_indices.contains_key(*anchor))
            .unwrap_or(&record.source_until_message_id);
        let Some(&index) = message_indices.get(anchor) else {
            continue;
        };
        directory.push(serde_json::json!({
            "kind": "compaction",
            "id": format!("compaction-{}", record.id),
            "message_id": anchor,
            "message_index": index,
            "title": "已压缩此前上下文",
            "answer_preview": record.summary_content.chars().take(120).collect::<String>(),
        }));
    }
    if conversation.context_state.compaction_boundaries.is_empty() {
        if let Some(summary) = conversation
            .context_state
            .summary
            .as_ref()
            .filter(|summary| !summary.stale)
        {
            if let Some(&index) = message_indices.get(summary.source_until_message_id.as_str()) {
                directory.push(serde_json::json!({
                    "kind": "compaction",
                    "id": format!("compaction-{}", summary.id),
                    "message_id": summary.source_until_message_id,
                    "message_index": index,
                    "title": "已压缩此前上下文",
                    "answer_preview": summary.content.chars().take(120).collect::<String>(),
                }));
            }
        }
    }
    for record in &conversation.context_state.clear_boundaries {
        let Some(&index) = message_indices.get(record.source_until_message_id.as_str()) else {
            continue;
        };
        directory.push(serde_json::json!({
            "kind": "clear",
            "id": format!("clear-{}", record.id),
            "message_id": record.source_until_message_id,
            "message_index": index,
            "title": "清空上下文",
        }));
    }
    directory.sort_by_key(|entry| entry["message_index"].as_u64().unwrap_or(u64::MAX));
    directory
}

/// Older pages are admitted only by the renderer when revision still matches.
#[tauri::command]
pub(crate) async fn chat_get_conversation_page(
    app: AppHandle,
    conversation_id: String,
    before: usize,
    after: Option<usize>,
    defer_tool_results: Option<bool>,
) -> Result<HistoryPageResponse, String> {
    crate::chat::repository::repository(&app)
        .with_existing_conversation_storage(&app, &conversation_id, move |app, id| {
            crate::chat::history_projection::read(app, id, |view| {
                let range = view.page_range(before, after, defer_tool_results.unwrap_or(false))?;
                let page = view.messages(
                    app,
                    id,
                    std::slice::from_ref(&range),
                    defer_tool_results.unwrap_or(false),
                )?;
                Ok(HistoryPageResponse {
                    success: true,
                    revision: view.revision,
                    history_source: view.source.clone(),
                    start: range.start,
                    end: range.end,
                    total: view.total,
                    messages: page.messages,
                    history_directory: view.directory(std::slice::from_ref(&range))?,
                    history_artifacts: page.artifacts,
                    deferred_tool_results: page.deferred,
                })
            })
        })
        .await
}

pub(crate) fn normalize_history_message(message: &mut ChatMessage) {
    restore_delegation_notice(message);
    if message.role == "assistant" {
        reconcile_orphan_tool_segments(
            &mut message.tool_calls,
            &message.segments,
            &message.api_messages,
        );
        strip_assistant_transcripts(message);
    }
}

fn restore_delegation_notice(message: &mut ChatMessage) {
    if message.role == "user" && message.delegation_task_id.is_none() {
        message.delegation_task_id = crate::chat::orchestration_queue::local_completion_task_id(
            &message.id,
            &message.content,
        )
        .map(str::to_owned);
    }
}

/// 读取时对账(只读、不写盘):对每条 assistant 消息补齐孤立工具分段为中断态记录,
/// 使**存量**坏会话(改动前落库、含「有分段无记录」的消息)打开即正常显示,而不必等
/// 该消息被重新落库自愈。必须在 [`strip_transcripts_for_frontend`] **之前**跑——它会清空
/// 已完成消息的 `api_messages`,而这里要靠 `api_messages` 回捞被删工具的 name/arguments。
/// 中断草稿的 `api_messages` 不被剥,所以最常见的中断场景仍能拿到真名。
pub(super) fn reconcile_conversation_orphan_tool_segments(conversation: &mut Conversation) {
    for message in conversation.messages.iter_mut() {
        if message.role != "assistant" {
            continue;
        }
        reconcile_orphan_tool_segments(
            &mut message.tool_calls,
            &message.segments,
            &message.api_messages,
        );
    }
}

/// 剥离发给前端的 Conversation 副本里两份转录：`api_messages`（OpenAI 线格式）和
/// `model_messages`（provider 无关回放转录，含全部工具结果原文，是单条消息里最重的字段）。
///
/// 前端两份都从不读（全仓 grep 零引用，回放/编辑全在后端），但它们照样整本序列化进 IPC
/// 白占渲染器 JS heap，且随对话历史线性增长——大对话里 `model_messages` 是前端堆头号占用。
/// 这里**只动发给前端的内存副本，不写盘**——磁盘仍保留完整转录，后端回放读的是独立
/// `load_conversation` 的盘上副本（见 `build_chat_api_messages`），不受此处影响。
///
/// ⚠️ 中断草稿（`stream_outcome == Some("interrupted")`）的转录是「继续」恢复工具上下文
/// 所必需的（见 commit 9d247b0），**绝不剥**。仅剥已完成的 assistant 消息（至多保留最后
/// 一条中断草稿的转录，体积有界）。
pub(crate) fn strip_transcripts_for_frontend(conversation: &mut Conversation) {
    strip_conversation_replay(conversation);
    for message in &mut conversation.messages {
        if message.role == "assistant" {
            strip_assistant_transcripts(message);
        } else {
            restore_delegation_notice(message);
        }
    }
}

fn strip_conversation_replay(conversation: &mut Conversation) {
    conversation.builtin_history = None;
    if let Some(summary) = &mut conversation.context_state.summary {
        summary.replay = None;
    }
}

fn strip_assistant_transcripts(message: &mut ChatMessage) {
    // 中断草稿的转录是「继续」恢复工具上下文所必需的，绝不剥。但**图片 base64 要剥**：
    // 一张截图 2.5MB，整份灌进渲染器 JS heap 纯属白占（前端两份转录都从不读）。
    // 中断草稿是唯一同时持有两份转录的形态（persist_partial_assistant_snapshot 两个都填），
    // 所以两份都要剥——落盘副本已经外置成引用，这里兜住"还没落盘就发出去"的运行期形态。
    if message.stream_outcome.as_deref() == Some("interrupted") {
        strip_image_payloads_from_model_messages(&mut message.model_messages);
        strip_image_payloads_from_api_messages(&mut message.api_messages);
        return;
    }
    // 两份转录前端都从不读；后端回放走盘上独立副本（build_chat_api_messages 经
    // load_conversation 读盘）。完成态一律剥——含 legacy 老对话（其唯一转录是 api_messages，
    // 但那是磁盘的事，发给前端的副本不需要保留）。legacy 历史转录正是冷加载时最重的一块。
    message.model_messages = Vec::new();
    message.api_messages = Vec::new();
}

/// 清掉 `model_messages` 里图片部件的 base64（保留 mime / path，转录结构不变）。
/// 用于中断草稿：它的转录整份要留给「继续」用，但图片字节没必要过 IPC。
fn strip_image_payloads_from_model_messages(messages: &mut [crate::chat::model::ModelMessage]) {
    for model_message in messages.iter_mut() {
        for part in model_message.content.iter_mut() {
            if let crate::chat::model::MessagePart::Image { data, .. }
            | crate::chat::model::MessagePart::Video { data, .. } = part
            {
                data.clear();
            } else if let crate::chat::model::MessagePart::GeminiNativePart { part, .. } = part {
                strip_gemini_inline_data(part);
            }
        }
    }
}

fn strip_gemini_inline_data(part: &mut serde_json::Value) {
    if let Some(data) = part.pointer_mut("/inlineData/data") {
        *data = serde_json::Value::String(String::new());
    }
}

/// `strip_image_payloads_from_model_messages` 的 wire-JSON 版：把 `api_messages` 里
/// 图片部件的 `data:` URL 换成短占位串。**只动发给前端的内存副本**，磁盘上是
/// `kivio-attachment://` 哨兵（见 `attachments::externalize_api_message_images`）。
fn strip_image_payloads_from_api_messages(messages: &mut [serde_json::Value]) {
    for message in messages.iter_mut() {
        for entry in message
            .get_mut("gemini_content")
            .and_then(serde_json::Value::as_array_mut)
            .into_iter()
            .flatten()
        {
            if entry["type"] == "gemini_native_part" {
                if let Some(part) = entry.get_mut("part") {
                    strip_gemini_inline_data(part);
                }
            }
        }
        let Some(parts) = message.get_mut("content").and_then(|c| c.as_array_mut()) else {
            continue;
        };
        for part in parts.iter_mut() {
            let key = if part.get("type").and_then(serde_json::Value::as_str) == Some("video_url") {
                "video_url"
            } else {
                "image_url"
            };
            let Some(image_url) = part.get_mut(key) else {
                continue;
            };
            // 对象形（`image_url.url`）与字符串形（Responses 的 `input_image`）都要覆盖。
            let slot = if image_url.is_object() {
                image_url.get_mut("url")
            } else if image_url.is_string() {
                Some(image_url)
            } else {
                None
            };
            let Some(slot) = slot else { continue };
            if slot
                .as_str()
                .is_some_and(|url| url.starts_with("data:image/") || url.starts_with("data:video/"))
            {
                *slot = serde_json::Value::String(String::new());
            }
        }
    }
}

/// 创建新对话
#[tauri::command]
pub(crate) async fn chat_create_conversation(
    app: AppHandle,
    state: State<'_, AppState>,
    provider_id: Option<String>,
    model: Option<String>,
    folder: Option<String>,
    project_id: Option<String>,
    set_id: Option<String>,
    assistant_id: Option<String>,
) -> Result<serde_json::Value, String> {
    let conversation = create_chat_conversation_internal(
        &app,
        state.inner(),
        provider_id,
        model,
        folder,
        project_id,
        set_id,
        assistant_id,
        true,
    )
    .await?;

    Ok(serde_json::json!({
        "success": true,
        "conversation": conversation,
    }))
}

/// `reuse_blank`: hand back a matching untouched blank conversation instead of
/// creating another one (UI "new chat"). Background creators that must own a
/// fresh conversation pass false.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn create_chat_conversation_internal(
    app: &AppHandle,
    state: &AppState,
    provider_id: Option<String>,
    model: Option<String>,
    folder: Option<String>,
    project_id: Option<String>,
    set_id: Option<String>,
    assistant_id: Option<String>,
    reuse_blank: bool,
) -> Result<Conversation, String> {
    create_chat_conversation_configured(
        app,
        state,
        provider_id,
        model,
        folder,
        project_id,
        set_id,
        assistant_id,
        reuse_blank,
        None,
    )
    .await
}

pub(crate) struct ConversationLaunch {
    pub id: String,
    pub title: String,
    pub runtime: Option<crate::chat::types::AgentRuntimeConfig>,
    pub thinking_level: Option<String>,
    pub cwd: Option<String>,
    pub worktree: Option<crate::chat::types::ConversationWorktree>,
    pub bot_id: Option<String>,
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn create_chat_conversation_configured(
    app: &AppHandle,
    state: &AppState,
    provider_id: Option<String>,
    model: Option<String>,
    folder: Option<String>,
    project_id: Option<String>,
    set_id: Option<String>,
    assistant_id: Option<String>,
    reuse_blank: bool,
    launch: Option<ConversationLaunch>,
) -> Result<Conversation, String> {
    let settings = state.settings_read().clone();
    let set_id = set_id.and_then(non_empty_string);
    // 归属互斥：集与项目至多一个。在创建边界强制（防直连 API 同时传两者）——集优先，清掉项目/文件夹。
    let project_id = if set_id.is_some() { None } else { project_id };
    let folder = if set_id.is_some() { None } else { folder };
    let mut assistant_snapshot = assistant_id
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .map(|id| assistant_snapshot(&app, id))
        .transpose()?;
    // 在集下新建且未显式指定助手时，用集的默认助手（创建时冻结进快照，与现有助手行为一致）。
    // 默认助手不可用（归档/停用/不存在）则静默回退为无助手，不阻断建对话。
    if assistant_snapshot.is_none() {
        if let Some(set_id) = set_id.as_deref() {
            if let Some(default_assistant_id) = find_set_by_id(&app, set_id)
                .ok()
                .and_then(|set| set.default_assistant_id)
                .filter(|id| !id.trim().is_empty())
            {
                assistant_snapshot =
                    crate::chat::storage::assistant_snapshot(&app, default_assistant_id.trim())
                        .ok();
            }
        }
    }

    // 使用提供的 provider/model，或者回退到默认模型配置。
    let (default_provider_id, default_model) = settings.effective_chat_model();
    let provider_id = provider_id
        .and_then(non_empty_string)
        .or_else(|| {
            assistant_snapshot
                .as_ref()
                .and_then(|assistant| non_empty_string(assistant.provider_id.clone()))
        })
        .unwrap_or(default_provider_id);
    let model = model
        .and_then(non_empty_string)
        .or_else(|| {
            assistant_snapshot
                .as_ref()
                .and_then(|assistant| non_empty_string(assistant.model.clone()))
        })
        .unwrap_or(default_model);
    let requested_project_id = project_id.and_then(|value| {
        let trimmed = value.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        }
    });
    let folder = folder.and_then(|value| {
        let trimmed = value.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        }
    });
    let project = match requested_project_id.as_deref() {
        Some(project_id) => Some(find_project_by_id(app, project_id)?),
        None => match folder.as_deref() {
            Some(folder) => find_project_by_name(app, folder)?,
            None => None,
        },
    };
    let project_id = project.as_ref().map(|project| project.id.clone());
    let folder = project
        .as_ref()
        .map(|project| project.name.clone())
        .or(folder);
    let conversation = {
        let _create_guard = state.chat_runtime().lock_conversation_creation().await;
        let reusable = if reuse_blank && launch.is_none() {
            crate::chat::repository::repository(app)
                .find_reusable_blank(
                    app,
                    &provider_id,
                    &model,
                    folder.as_deref(),
                    project_id.as_deref(),
                    set_id.as_deref(),
                    assistant_snapshot.as_ref(),
                )
                .await
                .map_err(crate::chat::repository::repository_error)?
        } else {
            None
        };
        if let Some(conversation) = reusable {
            conversation
        } else {
            let now = chrono::Local::now().timestamp();
            let mut conversation = Conversation {
                builtin_history: None,
                external_history: None,
                agent_handoffs: Vec::new(),
                external_cwd: None,
                worktree: None,
                runtime_locked: false,
                id: format!("conv_{}", Uuid::new_v4()),
                revision: 0,
                title: super::title::PLACEHOLDER_CONVERSATION_TITLE.to_string(),
                provider_id,
                model,
                messages: vec![],
                // 专家选择的技能仅表示优先使用。
                active_skill_id: None,
                assistant_id: None,
                assistant_snapshot: None,
                created_at: now,
                updated_at: now,
                pinned: false,
                archived: false,
                folder,
                project_id,
                set_id,
                bot_id: None,
                context_state: ConversationContextState::default(),
                agent_todo_state: AgentTodoState::default(),
                agent_plan_state: AgentPlanState::default(),
                goal_state: None,
                knowledge_base_ids: Vec::new(),
                force_knowledge_search: false,
                additional_directories: Vec::new(),
                thinking_level: None,
                web_search_mode: None,
                reply_models: Vec::new(),
                group_selections: std::collections::HashMap::new(),
                forked_from: None,
                agent_runtime: settings.chat.default_agent_runtime.clone(),
            };

            conversation.apply_assistant(assistant_snapshot);
            if let Some(launch) = launch {
                conversation.id = launch.id;
                conversation.title = launch.title;
                if let Some(runtime) = launch.runtime {
                    conversation.agent_runtime = runtime;
                }
                conversation.thinking_level = launch.thinking_level;
                conversation.external_cwd = launch.cwd;
                conversation.worktree = launch.worktree;
                if let Some(bot_id) = launch.bot_id.filter(|id| !id.trim().is_empty()) {
                    conversation.bot_id = Some(bot_id);
                    conversation.project_id = None;
                    conversation.set_id = None;
                    conversation.folder = None;
                }
            }
            crate::chat::repository::repository(app)
                .create(app, conversation)
                .await
                .map_err(crate::chat::repository::repository_error)?
        }
    };

    if !conversation.agent_runtime.is_external() {
        let initialization = async {
            let cwd = crate::chat::storage::resolve_conversation_working_directory(
                app,
                &conversation,
                &settings.chat_tools.native_tools.working_directory,
            )?;
            state
                .chat_runtime()
                .skill_registry(
                    app,
                    &conversation.id,
                    &settings.chat_tools.skill_scan_paths,
                    Some(&cwd),
                    false,
                )
                .await
        }
        .await;
        if let Err(error) = initialization {
            // Creation has committed. Loading the catalog can retry through the
            // session endpoint without reporting the saved conversation as lost.
            eprintln!(
                "Initialize conversation skills failed ({}): {error}",
                conversation.id
            );
        }
    }
    Ok(conversation)
}

/// 用一段预置的多轮历史 + 截图创建一个新会话（不触发回复）。
/// Lens「在 AI 客户端继续」按钮经由 external-send 管道走这条路径：
/// 把 Lens 浮窗内已有的 user/assistant 历史搬到客户端成为真正的对话历史，截图挂在首个 user 轮，
/// 用户落地后可直接继续输入。
#[tauri::command]
pub(crate) async fn chat_import_external_conversation(
    app: AppHandle,
    state: State<'_, AppState>,
    messages: Vec<ExternalConversationMessage>,
    attachments: Vec<String>,
    provider_id: Option<String>,
    model: Option<String>,
    project_id: Option<String>,
) -> Result<serde_json::Value, String> {
    let history: Vec<ExternalConversationMessage> = messages
        .into_iter()
        .filter(|m| !m.content.trim().is_empty())
        .collect();
    if history.is_empty() {
        return Err("Missing conversation history".to_string());
    }

    // 始终新建会话（不复用空白会话）：历史预置需要干净的容器。
    let mut conversation = create_chat_conversation_internal(
        &app,
        state.inner(),
        provider_id,
        model,
        None,
        project_id,
        None,
        None,
        true,
    )
    .await?;
    // create 可能复用了一个空白会话；这里清空以确保从干净状态写入历史。
    conversation.messages.clear();

    // 截图等附件存入会话目录，只挂在首个 user 轮。
    let stored_attachments = save_message_attachments(&app, &conversation.id, attachments)?;

    let now = chrono::Local::now().timestamp();
    let mut first_user_seen = false;
    let mut title_set = false;
    for entry in history {
        let role = if entry.role == "assistant" {
            "assistant"
        } else {
            "user"
        };
        let mut message_attachments: Vec<Attachment> = Vec::new();
        if role == "user" && !first_user_seen {
            first_user_seen = true;
            message_attachments = stored_attachments.clone();
        }
        if role == "user" && !title_set {
            let title_source = title_source_for_user_message(&entry.content, &message_attachments);
            if !title_source.is_empty() {
                conversation.title = title_source.chars().take(40).collect();
                title_set = true;
            }
        }
        conversation.messages.push(ChatMessage {
            turn_model: None,
            turn_diff: None,
            delegation_task_id: None,
            bot_direct_reply_to: None,
            bot_direct_message: None,
            irc_message: None,
            id: format!("msg_{}", Uuid::new_v4()),
            role: role.to_string(),
            content: entry.content,
            attachments: message_attachments,
            reasoning: None,
            artifacts: Vec::new(),
            tool_calls: Vec::new(),
            segments: Vec::new(),
            agent_plan: None,
            api_messages: Vec::new(),
            model_messages: Vec::new(),
            active_skill_id: None,
            run_entry: None,
            stream_outcome: None,
            usage: None,
            anchor_usage: None,
            cache_pair_input: None,
            cache_pair_read: None,
            run_duration_ms: None,
            group_id: None,
            provider_id: None,
            model: None,
            timestamp: now,
            degraded: None,
        });
    }

    let imported_title = conversation.title.clone();
    let imported_messages = conversation.messages.clone();
    conversation = crate::chat::repository::repository(&app)
        .mutate_expected(
            &app,
            &conversation.id,
            Some(conversation.revision),
            |latest| {
                latest.title = imported_title;
                latest.messages = imported_messages;
                Ok(())
            },
        )
        .await
        .map_err(crate::chat::repository::repository_error)?;

    strip_transcripts_for_frontend(&mut conversation);
    let mut conv_value = serde_json::to_value(&conversation).map_err(|e| e.to_string())?;
    crate::peer_handoff::attach_thread_peer_metadata(&app, &conversation.id, &mut conv_value);
    Ok(serde_json::json!({
        "success": true,
        "conversation": conv_value,
    }))
}

fn non_empty_string(value: String) -> Option<String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

#[tauri::command]
pub(crate) async fn chat_get_assistants(app: AppHandle) -> Result<serde_json::Value, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let assistants = get_assistants(&app, false)?;
        Ok(serde_json::json!({
            "success": true,
            "assistants": assistants,
        }))
    })
    .await
    .map_err(|error| format!("chat_get_assistants failed: {error}"))?
}

#[tauri::command]
pub(crate) fn chat_create_assistant(
    app: AppHandle,
    assistant: ChatAssistant,
) -> Result<serde_json::Value, String> {
    let assistant = create_assistant(&app, assistant)?;
    Ok(serde_json::json!({
        "success": true,
        "assistant": assistant,
    }))
}

#[tauri::command]
pub(crate) fn chat_update_assistant(
    app: AppHandle,
    assistant: ChatAssistant,
) -> Result<serde_json::Value, String> {
    let assistant = update_assistant(&app, assistant)?;
    Ok(serde_json::json!({
        "success": true,
        "assistant": assistant,
    }))
}

/// 对话搭建专家的会话哨兵 id:挂在 assistant_snapshot 上,既注入搭建系统提示词,
/// 又作为「搭建模式」标记(仅此类会话暴露 save_assistant 工具)。
const BUILDER_ASSISTANT_ID: &str = "asst_builder";

pub(super) fn is_builder_conversation(conversation: &Conversation) -> bool {
    conversation
        .assistant_snapshot
        .as_ref()
        .map(|a| a.id.as_str())
        == Some(BUILDER_ASSISTANT_ID)
}

/// 把 `save_assistant` 的工具参数解析成一个待落库的 ChatAssistant(纯函数,便于单测)。
/// 校验/裁剪交给 storage::normalize_assistant;这里只做必填检查与字段提取。
pub(super) fn assistant_from_builder_args(arguments: &Value) -> Result<ChatAssistant, String> {
    let name = arguments
        .get("name")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "save_assistant 需要非空的 name".to_string())?;
    let system_prompt = arguments
        .get("system_prompt")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim();
    if system_prompt.is_empty() {
        return Err("save_assistant 需要非空的 system_prompt".to_string());
    }
    let str_field = |key: &str| -> String {
        arguments
            .get(key)
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string()
    };
    let str_arr = |key: &str| -> Vec<String> {
        arguments
            .get(key)
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|x| x.as_str())
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect()
            })
            .unwrap_or_default()
    };
    let now = chrono::Local::now().timestamp();
    Ok(ChatAssistant {
        id: format!("asst_{}", Uuid::new_v4()),
        name: name.to_string(),
        description: str_field("description"),
        icon: str_field("icon"),
        color: str_field("color"),
        source: "user".to_string(),
        system_prompt: system_prompt.to_string(),
        provider_id: String::new(),
        model: String::new(),
        mcp_server_ids: str_arr("mcp_server_ids"),
        skill_ids: str_arr("skill_ids"),
        defaults: crate::chat::types::AssistantDefaults::preferences(str_arr("knowledge_base_ids")),
        enabled: true,
        installed: true,
        archived: false,
        built_in: false,
        created_at: now,
        updated_at: now,
    })
}

/// 由对话搭建流程的 `save_assistant` 工具调用:把工具参数组装成一个新专家并落库。
/// 返回给模型的成功摘要。校验/字段裁剪交给 storage::normalize_assistant。
pub(crate) fn create_assistant_via_builder(
    app: &AppHandle,
    arguments: &Value,
) -> Result<String, String> {
    let assistant = assistant_from_builder_args(arguments)?;
    let saved = create_assistant(app, assistant)?;
    let _ = app.emit("chat-assistants-changed", &saved.id);
    Ok(format!(
        "已创建专家「{}」(MCP {} 个 / 技能 {} 个)。可在「专家套件」里查看、编辑或开始对话。",
        saved.name,
        saved.mcp_server_ids.len(),
        saved.skill_ids.len()
    ))
}

/// 构造搭建助手的系统提示词:固定流程指令 + 当前可用的 MCP 服务器与技能目录(供模型选 id)。
fn builder_system_prompt(app: &AppHandle, settings: &Settings) -> String {
    let mcp_block = {
        let items: Vec<String> = settings
            .chat_tools
            .servers
            .iter()
            .filter(|s| s.enabled)
            .map(|s| format!("- {} ({})", s.id, s.name))
            .collect();
        if items.is_empty() {
            "（无已启用的 MCP 服务器）".to_string()
        } else {
            items.join("\n")
        }
    };
    let skills_block = match skills::build_registry(app, &settings.chat_tools.skill_scan_paths) {
        Ok(registry) => {
            let items: Vec<String> = registry
                .records
                .iter()
                .filter(|r| crate::settings::is_skill_enabled(&settings.chat_tools, &r.meta.id))
                .map(|r| format!("- {} ({})", r.meta.id, r.meta.name))
                .collect();
            if items.is_empty() {
                "（无可用技能）".to_string()
            } else {
                items.join("\n")
            }
        }
        Err(_) => "（无可用技能）".to_string(),
    };
    let libraries = crate::chat::knowledge_base::load_libraries(app).unwrap_or_default();
    let knowledge_block = libraries
        .iter()
        .map(|lib| format!("- {} ({})", lib.id, lib.name))
        .collect::<Vec<_>>()
        .join("\n");
    format!(
        "你是「专家搭建助手」。任务:通过对话帮用户创建一个新的 Kivio 专家(assistant),最后调用 save_assistant 工具落库。回答语言跟随用户。\n\n\
流程:\n\
1. 先用一两个问题问清这个专家「要做什么、面向什么场景、语气/风格、有没有边界或禁忌」。一次只问一两个,别一次性列一堆。\n\
2. 据此为它撰写 system_prompt(这是该专家自己的系统指令,用第二人称写给它)。\n\
3. 判断它应优先使用哪些 MCP 服务器和技能,只能从下面「可用」列表里选并给出精确 id;用不到就留空。\n\
4. 调用 save_assistant 前,先把完整配置(名称/描述/系统提示词要点/选用的 MCP/技能和默认知识库)复述给用户,得到明确确认后再调用;确认前不要调用工具。\n\
5. save_assistant 成功后,简短告诉用户已创建、可在「专家套件」查看。\n\n\
可用 MCP 服务器(格式 id (名称)):\n{mcp_block}\n\n\
可用技能(格式 id (名称)):\n{skills_block}\n\n\
可选默认知识库(可多选，格式 id (名称)):\n{knowledge_block}\n\n\
注意:mcp_server_ids / skill_ids / knowledge_base_ids 必须使用上面列出的精确 id,不要编造;name 与 system_prompt 必填。"
    )
}

#[tauri::command]
pub(crate) async fn chat_create_builder_conversation(
    app: AppHandle,
    state: State<'_, AppState>,
    provider_id: Option<String>,
    model: Option<String>,
    project_id: Option<String>,
) -> Result<serde_json::Value, String> {
    let settings = state.settings_read().clone();
    let (default_provider_id, default_model) = settings.effective_chat_model();
    let provider_id = provider_id
        .and_then(non_empty_string)
        .unwrap_or(default_provider_id);
    let model = model.and_then(non_empty_string).unwrap_or(default_model);

    let project = match project_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(pid) => Some(find_project_by_id(&app, pid)?),
        None => None,
    };
    let resolved_project_id = project.as_ref().map(|p| p.id.clone());
    let folder = project.as_ref().map(|p| p.name.clone());

    let snapshot = crate::chat::types::ChatAssistantSnapshot {
        id: BUILDER_ASSISTANT_ID.to_string(),
        name: "专家搭建助手".to_string(),
        description: "通过对话帮你创建一个新专家。".to_string(),
        source: "builtin".to_string(),
        system_prompt: builder_system_prompt(&app, &settings),
        provider_id: String::new(),
        model: String::new(),
        mcp_server_ids: Vec::new(),
        skill_ids: Vec::new(),
        defaults: crate::chat::types::AssistantDefaults::preferences(Vec::new()),
        mounted_default_ids: Vec::new(),
    };

    let now = chrono::Local::now().timestamp();
    let conversation = Conversation {
        builtin_history: None,
        external_history: None,
        agent_handoffs: Vec::new(),
        external_cwd: None,
        worktree: None,
        runtime_locked: false,
        id: format!("conv_{}", Uuid::new_v4()),
        revision: 0,
        title: "搭建新专家".to_string(),
        provider_id,
        model,
        messages: vec![],
        active_skill_id: None,
        assistant_id: None,
        assistant_snapshot: Some(snapshot),
        created_at: now,
        updated_at: now,
        pinned: false,
        archived: false,
        folder,
        project_id: resolved_project_id,
        set_id: None,
        bot_id: None,
        context_state: ConversationContextState::default(),
        agent_todo_state: AgentTodoState::default(),
        agent_plan_state: AgentPlanState::default(),
        goal_state: None,
        knowledge_base_ids: Vec::new(),
        force_knowledge_search: false,
        additional_directories: Vec::new(),
        thinking_level: None,
        web_search_mode: None,
        reply_models: Vec::new(),
        group_selections: std::collections::HashMap::new(),
        forked_from: None,
        agent_runtime: crate::chat::AgentRuntimeConfig::default(),
    };
    let conversation = crate::chat::repository::repository(&app)
        .create(&app, conversation)
        .await
        .map_err(crate::chat::repository::repository_error)?;
    Ok(serde_json::json!({
        "success": true,
        "conversation": conversation,
    }))
}

#[tauri::command]
pub(crate) fn chat_duplicate_assistant(
    app: AppHandle,
    assistant_id: String,
) -> Result<serde_json::Value, String> {
    let assistant = duplicate_assistant(&app, &assistant_id)?;
    Ok(serde_json::json!({
        "success": true,
        "assistant": assistant,
    }))
}

#[tauri::command]
pub(crate) fn chat_delete_assistant(
    app: AppHandle,
    assistant_id: String,
) -> Result<serde_json::Value, String> {
    archive_assistant(&app, &assistant_id)?;
    Ok(serde_json::json!({
        "success": true,
    }))
}

#[tauri::command]
pub(crate) async fn chat_get_projects(app: AppHandle) -> Result<serde_json::Value, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let projects = get_projects(&app)?;
        Ok(serde_json::json!({
            "success": true,
            "projects": projects,
        }))
    })
    .await
    .map_err(|error| format!("chat_get_projects failed: {error}"))?
}

#[tauri::command]
pub(crate) async fn chat_get_conversation_pins(
    app: AppHandle,
) -> Result<serde_json::Value, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let pins = crate::chat::storage::load_conversation_pins(&app)?;
        Ok(serde_json::json!({ "success": true, "pins": pins }))
    })
    .await
    .map_err(|error| format!("chat_get_conversation_pins failed: {error}"))?
}

/// `group_id` 是集或项目的 id（前缀不同，不会撞）。空 pins 表示清掉该分组的钉子。
#[tauri::command]
pub(crate) fn chat_set_conversation_pins(
    app: AppHandle,
    group_id: String,
    pins: Vec<crate::chat::ConversationPin>,
) -> Result<serde_json::Value, String> {
    crate::chat::storage::set_conversation_pins(&app, &group_id, pins)?;
    Ok(serde_json::json!({ "success": true }))
}

#[tauri::command]
pub(crate) fn chat_reorder_projects(
    app: AppHandle,
    ids: Vec<String>,
) -> Result<serde_json::Value, String> {
    let projects = crate::chat::storage::reorder_projects(&app, &ids)?;
    Ok(serde_json::json!({
        "success": true,
        "projects": projects,
    }))
}

#[tauri::command]
pub(crate) fn chat_create_project(
    app: AppHandle,
    name: String,
    description: Option<String>,
    color: Option<String>,
    root_path: Option<String>,
    // 为 true 时：root_path 必须是尚不存在的同名子文件夹（新建空白项目）。
    ensure_root_dir: Option<bool>,
) -> Result<serde_json::Value, String> {
    let now = chrono::Local::now().timestamp();
    let project = crate::chat::storage::create_project_with_options(
        &app,
        crate::chat::ChatProject {
            id: format!("proj_{}", Uuid::new_v4()),
            name,
            description,
            color,
            root_path,
            created_at: now,
            updated_at: now,
        },
        ensure_root_dir.unwrap_or(false),
    )?;

    Ok(serde_json::json!({
        "success": true,
        "project": project,
    }))
}

/// 从 Git 仓库新建项目：克隆到 `parent_dir/name` 并登记，克隆期间只写临时目录。
#[tauri::command]
pub(crate) async fn chat_clone_project(
    app: AppHandle,
    url: String,
    parent_dir: String,
    name: String,
) -> Result<serde_json::Value, String> {
    let project = crate::chat::project_clone::clone_project(&app, &url, &parent_dir, &name).await?;
    Ok(serde_json::json!({
        "success": true,
        "project": project,
    }))
}

#[tauri::command]
pub(crate) async fn chat_update_project(
    app: AppHandle,
    project_id: String,
    name: Option<String>,
    description: Option<String>,
    description_set: Option<bool>,
    color: Option<String>,
    color_set: Option<bool>,
    root_path: Option<String>,
    root_path_set: Option<bool>,
) -> Result<serde_json::Value, String> {
    let description_has_value = description.is_some();
    let color_has_value = color.is_some();
    let root_path_has_value = root_path.is_some();
    let project = update_project(
        &app,
        &project_id,
        name,
        description,
        description_set.unwrap_or(description_has_value),
        color,
        color_set.unwrap_or(color_has_value),
        root_path,
        root_path_set.unwrap_or(root_path_has_value),
    )
    .await?;
    Ok(serde_json::json!({
        "success": true,
        "project": project,
    }))
}

#[tauri::command]
pub(crate) async fn chat_delete_project(
    app: AppHandle,
    project_id: String,
) -> Result<serde_json::Value, String> {
    delete_project(&app, &project_id).await?;
    Ok(serde_json::json!({
        "success": true,
    }))
}

#[tauri::command]
#[allow(deprecated)]
pub(crate) fn chat_project_open_folder(
    app: AppHandle,
    project_id: String,
) -> Result<serde_json::Value, String> {
    let project = find_project_by_id(&app, &project_id)?;
    let Some(root_path) = project
        .root_path
        .as_ref()
        .map(|path| path.trim())
        .filter(|path| !path.is_empty())
    else {
        return Err("该项目尚未配置文件夹".to_string());
    };
    let path = Path::new(root_path);
    if !path.is_dir() {
        return Err("项目文件夹不存在或无法访问".to_string());
    }
    app.shell()
        .open(root_path.to_string(), None)
        .map_err(|e| e.to_string())?;
    Ok(serde_json::json!({
        "success": true,
        "path": root_path,
    }))
}

// ===== Chat 集(Set) 命令：仿 project 命令 =====

#[tauri::command]
pub(crate) async fn chat_get_sets(app: AppHandle) -> Result<serde_json::Value, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let sets = get_sets(&app)?;
        Ok(serde_json::json!({ "success": true, "sets": sets }))
    })
    .await
    .map_err(|error| format!("chat_get_sets failed: {error}"))?
}

#[tauri::command]
pub(crate) fn chat_reorder_sets(
    app: AppHandle,
    ids: Vec<String>,
) -> Result<serde_json::Value, String> {
    let sets = crate::chat::storage::reorder_sets(&app, &ids)?;
    Ok(serde_json::json!({ "success": true, "sets": sets }))
}

#[tauri::command]
pub(crate) fn chat_create_set(
    app: AppHandle,
    name: String,
    system_prompt: Option<String>,
    default_assistant_id: Option<String>,
    color: Option<String>,
) -> Result<serde_json::Value, String> {
    let now = chrono::Local::now().timestamp();
    let set = create_set(
        &app,
        crate::chat::ChatSet {
            id: format!("set_{}", Uuid::new_v4()),
            name,
            system_prompt: system_prompt.unwrap_or_default(),
            default_assistant_id: default_assistant_id.filter(|id| !id.trim().is_empty()),
            color,
            created_at: now,
            updated_at: now,
        },
    )?;
    Ok(serde_json::json!({ "success": true, "set": set }))
}

#[tauri::command]
pub(crate) fn chat_update_set(
    app: AppHandle,
    set_id: String,
    name: Option<String>,
    system_prompt: Option<String>,
    system_prompt_set: Option<bool>,
    default_assistant_id: Option<String>,
    default_assistant_id_set: Option<bool>,
    color: Option<String>,
    color_set: Option<bool>,
) -> Result<serde_json::Value, String> {
    let system_prompt_has_value = system_prompt.is_some();
    let default_assistant_has_value = default_assistant_id.is_some();
    let color_has_value = color.is_some();
    let set = update_set(
        &app,
        &set_id,
        name,
        system_prompt,
        system_prompt_set.unwrap_or(system_prompt_has_value),
        default_assistant_id,
        default_assistant_id_set.unwrap_or(default_assistant_has_value),
        color,
        color_set.unwrap_or(color_has_value),
    )?;
    Ok(serde_json::json!({ "success": true, "set": set }))
}

#[tauri::command]
pub(crate) async fn chat_delete_set(
    app: AppHandle,
    set_id: String,
) -> Result<serde_json::Value, String> {
    delete_set(&app, &set_id).await?;
    Ok(serde_json::json!({ "success": true }))
}
