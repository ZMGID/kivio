use std::borrow::Cow;

use super::messages::{is_subagent_report, last_turn_user, last_turn_user_index};

use tauri::{AppHandle, Manager, State};
use uuid::Uuid;

use crate::chat::agent::execute::truncate_chars;
use crate::chat::attachments::{
    attachments_for_composer, compose_text_attachments_for_api, compose_user_content_for_api,
    stored_image_paths_for_attachments, text_attachments_from_attachments,
};
use crate::state::AppState;

use super::super::storage::{
    assistant_snapshot, conversation_attachments_dir, find_project_by_id, find_project_by_name,
    find_set_by_id, load_conversation, normalize_additional_directories,
    resolve_conversation_working_directory,
};
use super::super::{
    AdditionalDirectory, AgentPlanState, ChatMessage, Conversation, ConversationContextState,
    ForkOrigin,
};
use super::catalog::{reconcile_conversation_orphan_tool_segments, strip_transcripts_for_frontend};
use super::context::{
    compute_context_state, emit_chat_context_state, mark_summary_stale_if_needed,
};
use super::messages::{replace_final_text_segments_for_edit, upsert_assistant_message};
use super::{
    agent_run_entry_label, complete_assistant_reply, complete_assistant_reply_inner,
    ChatSendReservation, ReplyArm, CHAT_REPLY_BUSY_ERROR, MAX_REPLY_MODELS,
};

fn find_message_index(conversation: &Conversation, message_id: &str) -> Result<usize, String> {
    conversation
        .messages
        .iter()
        .position(|m| m.id == message_id)
        .ok_or_else(|| "消息不存在".to_string())
}

/// 只拿掉这一条助手回答。同组其它模型、用户提问和之后的轮次都留着。
/// 组选中若正指向被删的那条，清掉该组记录，续聊回退到剩余回答里的第一条；
/// 选中的是别的回答、或别的组，则不动。
pub(super) fn remove_assistant_answer(
    conversation: &mut Conversation,
    message_id: &str,
) -> Result<(), String> {
    let idx = find_message_index(conversation, message_id)?;
    if conversation.messages[idx].role != "assistant" {
        return Err("仅支持删除助手回复".to_string());
    }
    if !conversation.agent_runtime.is_external() {
        return crate::chat::session_history::delete_answer(conversation, message_id);
    }
    let changes_pending_history = conversation
        .external_history
        .as_ref()
        .is_some_and(|history| {
            history
                .prefix(conversation)
                .is_ok_and(|prefix| idx < prefix.len())
        });
    mark_summary_stale_if_needed(conversation, idx);
    let removed = conversation.messages.remove(idx);
    if changes_pending_history {
        if let Some(history) = &mut conversation.external_history {
            if history.through_message_id.as_deref() == Some(message_id) {
                history.through_message_id = idx
                    .checked_sub(1)
                    .map(|previous| conversation.messages[previous].id.clone());
            }
            history.id = Uuid::new_v4().to_string();
            history.committed_revision = conversation.revision.saturating_add(1);
            if history.method != crate::chat::types::ExternalHistoryMethod::ProviderHandoff {
                history.method = crate::chat::types::ExternalHistoryMethod::Replay;
            }
        }
    }
    if let Some(group_id) = removed.group_id.as_deref() {
        if conversation
            .group_selections
            .get(group_id)
            .map(String::as_str)
            == Some(removed.id.as_str())
        {
            conversation.group_selections.remove(group_id);
        }
    }
    Ok(())
}

/// Validated turn for 「换模型回答」: add another model's answer as a sibling
/// column on the last user question, without replacing the existing reply.
#[derive(Debug)]
pub(super) struct ReplyWithModelPrep {
    pub group_id: String,
    pub user_index: usize,
    pub sibling_ids: Vec<String>,
    pub arm_index: usize,
    pub group_size: usize,
    pub user_skill_id: Option<String>,
}

fn assistant_arm_key(
    message: &ChatMessage,
    fallback_provider: &str,
    fallback_model: &str,
) -> (String, String) {
    let provider = message
        .provider_id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or(fallback_provider);
    let model = message
        .model
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or(fallback_model);
    (provider.to_string(), model.to_string())
}

fn same_reply_group(target: &ChatMessage, other: &ChatMessage) -> bool {
    match (
        target.group_id.as_deref().filter(|id| !id.is_empty()),
        other.group_id.as_deref().filter(|id| !id.is_empty()),
    ) {
        (Some(target_group), Some(other_group)) => target_group == other_group,
        (None, None) => true,
        _ => false,
    }
}

/// Inclusive sibling span of the assistant turn that contains `message_id`.
fn assistant_turn_span(
    conversation: &Conversation,
    message_id: &str,
) -> Result<(usize, usize, usize), String> {
    let target_idx = find_message_index(conversation, message_id)?;
    if conversation.messages[target_idx].role != "assistant"
        || is_subagent_report(&conversation.messages[target_idx])
    {
        return Err("仅支持对助手回复换模型回答".to_string());
    }
    let user_idx = conversation.messages[..target_idx]
        .iter()
        .rposition(|message| message.role == "user")
        .ok_or_else(|| "缺少对应的用户消息，无法换模型回答".to_string())?;
    let target = &conversation.messages[target_idx];
    let mut start = target_idx;
    while start > user_idx + 1 {
        let previous = &conversation.messages[start - 1];
        if previous.role != "assistant"
            || is_subagent_report(previous)
            || !same_reply_group(target, previous)
        {
            break;
        }
        start -= 1;
    }
    let mut end = target_idx;
    while end + 1 < conversation.messages.len() {
        let next = &conversation.messages[end + 1];
        if next.role != "assistant" || is_subagent_report(next) || !same_reply_group(target, next) {
            break;
        }
        end += 1;
    }
    Ok((user_idx, start, end))
}

pub(super) fn prepare_reply_with_model(
    conversation: &Conversation,
    message_id: &str,
    provider_id: &str,
    model: &str,
    preferred_group_id: Option<&str>,
) -> Result<ReplyWithModelPrep, String> {
    if conversation.agent_runtime.is_external() {
        return Err("换模型回答仅支持 Kivio Agent 和 Kivio Chat".to_string());
    }
    if crate::chat::plan::is_plan_mode(&conversation.agent_plan_state) {
        return Err("Plan 模式下无法换模型回答".to_string());
    }
    let provider_id = provider_id.trim();
    let model = model.trim();
    if provider_id.is_empty() || model.is_empty() {
        return Err("请选择要回答的模型".to_string());
    }
    let (user_idx, start, end) = assistant_turn_span(conversation, message_id)?;
    if conversation.messages[end + 1..]
        .iter()
        .any(|message| !is_subagent_report(message))
    {
        return Err("只能对最后一轮回答换模型".to_string());
    }
    let siblings = &conversation.messages[start..=end];
    if siblings.len() >= MAX_REPLY_MODELS {
        return Err(format!(
            "同一问题最多同时保留 {MAX_REPLY_MODELS} 个模型回答"
        ));
    }
    let occupied: Vec<(String, String)> = siblings
        .iter()
        .map(|message| assistant_arm_key(message, &conversation.provider_id, &conversation.model))
        .collect();
    if occupied.iter().any(|(existing_provider, existing_model)| {
        existing_provider == provider_id && existing_model == model
    }) {
        return Err("该模型已经回答过此问题".to_string());
    }
    let group_id = siblings
        .iter()
        .find_map(|message| {
            message
                .group_id
                .as_deref()
                .map(str::trim)
                .filter(|id| !id.is_empty())
                .map(str::to_string)
        })
        .or_else(|| {
            preferred_group_id
                .map(str::trim)
                .filter(|id| !id.is_empty())
                .map(str::to_string)
        })
        .unwrap_or_else(|| format!("grp_{}", Uuid::new_v4()));
    Ok(ReplyWithModelPrep {
        group_id,
        user_index: user_idx,
        sibling_ids: siblings.iter().map(|message| message.id.clone()).collect(),
        arm_index: siblings.len(),
        group_size: siblings.len() + 1,
        user_skill_id: conversation.messages[user_idx].active_skill_id.clone(),
    })
}

fn bind_reply_sibling(message: &mut ChatMessage, group_id: &str, provider_id: &str, model: &str) {
    let (provider, model) = assistant_arm_key(message, provider_id, model);
    message.group_id = Some(group_id.to_owned());
    message.provider_id = Some(provider);
    message.model = Some(model);
}

/// A first alternative can be interrupted before its original answer receives a group ID.
/// Restrict recovery to the same contiguous siblings validated when the run began.
pub(crate) fn restore_added_model_group(
    messages: &mut [ChatMessage],
    group: &crate::chat::protocol::ChatRunRecoveryMetadata,
    provider_id: &str,
    model: &str,
) -> Option<usize> {
    let end = messages
        .iter()
        .rposition(|message| !is_subagent_report(message))?
        + 1;
    let start = end.checked_sub(group.arm_index as usize)?;
    let siblings = &mut messages[start..end];
    if siblings.iter().any(|message| {
        message.role != "assistant"
            || is_subagent_report(message)
            || message
                .group_id
                .as_deref()
                .is_some_and(|id| !id.is_empty() && id != group.group_id)
    }) {
        return None;
    }
    for sibling in siblings {
        bind_reply_sibling(sibling, &group.group_id, provider_id, model);
    }
    Some(end)
}

pub(super) fn apply_reply_with_model_result(
    conversation: &mut Conversation,
    prep: &ReplyWithModelPrep,
    message: ChatMessage,
) -> Result<(), String> {
    for sibling_id in &prep.sibling_ids {
        if let Some(existing) = conversation
            .messages
            .iter_mut()
            .find(|item| item.id == *sibling_id)
        {
            bind_reply_sibling(
                existing,
                &prep.group_id,
                &conversation.provider_id,
                &conversation.model,
            );
        }
    }
    let new_id = message.id.clone();
    upsert_assistant_message(conversation, message);
    crate::chat::session_history::select_group_answer(conversation, &prep.group_id, &new_id)
}

/// 更新单条消息（仅助手回复）
#[tauri::command]
pub(crate) async fn chat_update_message(
    app: AppHandle,
    state: State<'_, AppState>,
    conversation_id: String,
    message_id: String,
    content: String,
) -> Result<serde_json::Value, String> {
    let trimmed = content.trim();
    if trimmed.is_empty() {
        return Err("消息内容不能为空".to_string());
    }
    let Some(_send_reservation) = ChatSendReservation::try_acquire(state.inner(), &conversation_id)
    else {
        return Ok(serde_json::json!({ "success": false, "error": CHAT_REPLY_BUSY_ERROR }));
    };
    let repository = crate::chat::repository::repository(&app);
    let mut snapshot = repository
        .get(&app, &conversation_id)
        .await
        .map_err(crate::chat::repository::repository_error)?;
    let mut attempt = 0;
    let mut warning = None;
    let (mut conversation, context_state) = loop {
        let mut candidate = snapshot.clone();
        let idx = find_message_index(&candidate, &message_id)?;
        if candidate.messages[idx].role != "assistant" {
            return Err("仅支持编辑助手回复".to_string());
        }
        if !candidate.agent_runtime.is_external() {
            crate::chat::session_history::edit_message(&mut candidate, &message_id, trimmed)?;
        } else {
            mark_summary_stale_if_needed(&mut candidate, idx);
        }
        replace_final_text_segments_for_edit(&mut candidate.messages[idx], trimmed);
        if candidate.builtin_history.is_some() {
            candidate.messages[idx].model_messages.clear();
            candidate.messages[idx].api_messages.clear();
        }
        candidate.messages[idx].timestamp = chrono::Local::now().timestamp();
        super::context::invalidate_context_measurement(&state, &mut candidate);
        let context_state = compute_context_state(&app, state.inner(), &candidate);
        candidate.context_state = context_state.clone();
        match repository
            .mutate_expected(&app, &conversation_id, Some(snapshot.revision), |latest| {
                *latest = candidate;
                Ok(())
            })
            .await
        {
            Ok(latest) => break (latest, context_state),
            Err(error @ crate::chat::repository::ConversationRepositoryError::Committed { .. }) => {
                let (latest, message) =
                    crate::chat::repository::recover_committed(&app, error).await?;
                warning = Some(message);
                break (latest, context_state);
            }
            Err(crate::chat::repository::ConversationRepositoryError::Conflict { .. })
                if attempt == 0 =>
            {
                attempt += 1;
                snapshot = repository
                    .get(&app, &conversation_id)
                    .await
                    .map_err(crate::chat::repository::repository_error)?;
            }
            Err(err) => return Err(crate::chat::repository::repository_error(err)),
        }
    };
    emit_chat_context_state(
        &app,
        &conversation.id,
        conversation.revision,
        &context_state,
    );

    strip_transcripts_for_frontend(&mut conversation);
    Ok(serde_json::json!({
        "success": true,
        "conversation": conversation,
        "warning": warning,
    }))
}

/// `chat_regenerate_message` 的截断/编辑核心（纯函数，便于单测）：
/// - assistant：截到它之前（`new_content` 无意义 → 报错）。
/// - user + `new_content`：trim 校验非空 → 替换内容（编辑提问；附件保留）→ 保留该条截掉其后。
///   摘要失效用 `idx`（内容变了，覆盖到该条的摘要即失效）。
/// - user 无 `new_content`：孤儿重试，摘要失效用 `idx + 1`，保留该条截掉其后。
pub(crate) fn apply_regenerate_truncation(
    conversation: &mut Conversation,
    idx: usize,
    new_content: Option<String>,
) -> Result<(), String> {
    if !conversation.agent_runtime.is_external() {
        let message_id = conversation.messages[idx].id.clone();
        return crate::chat::session_history::prepare_regenerate(
            conversation,
            &message_id,
            new_content.as_deref(),
        );
    }
    let current_turn = !conversation.messages[idx + 1..]
        .iter()
        .any(|message| message.role == "user");
    let keep = match conversation.messages[idx].role.as_str() {
        "assistant" => {
            if new_content.is_some() {
                return Err("编辑内容仅支持用户消息".to_string());
            }
            mark_summary_stale_if_needed(conversation, idx);
            idx
        }
        "user" => {
            if let Some(content) = new_content {
                let trimmed = content.trim();
                if trimmed.is_empty() {
                    return Err("消息内容不能为空".to_string());
                }
                mark_summary_stale_if_needed(conversation, idx);
                conversation.messages[idx].content = trimmed.to_string();
                conversation.messages[idx].timestamp = chrono::Local::now().timestamp();
            } else {
                mark_summary_stale_if_needed(conversation, idx + 1);
            }
            idx + 1
        }
        _ => return Err("仅支持重新生成助手回复或重试用户消息".to_string()),
    };
    crate::external_agents::context::invalidate_external_history_meter(conversation);
    let removed = conversation.messages.split_off(keep);
    if current_turn {
        conversation
            .messages
            .extend(removed.into_iter().filter(is_subagent_report));
    }
    if conversation.external_history.is_some() {
        let mut history = crate::chat::types::ExternalHistoryTransition::new(
            conversation,
            crate::chat::types::ExternalHistoryMethod::Replay,
        );
        history.through_message_id = conversation
            .messages
            .iter()
            .rposition(|message| message.role == "user")
            .and_then(|index| index.checked_sub(1))
            .map(|index| conversation.messages[index].id.clone());
        conversation.external_history = Some(history);
    }
    Ok(())
}

/// Truncating history also rewinds the agent todo list to the last snapshot the
/// retained messages recorded, so it never shows steps from a removed future.
/// External CLIs keep their list: Codex plan updates and ACP todo notifications
/// leave no tool record to rebuild it from.
pub(super) fn restore_todo_state_from_history(conversation: &mut Conversation) {
    if conversation.agent_runtime.is_external() {
        return;
    }
    let restored = crate::chat::todo::state_from_messages(
        &conversation.messages,
        &conversation.group_selections,
    );
    if restored.items != conversation.agent_todo_state.items {
        conversation.agent_todo_state = restored;
    }
}

/// 重新生成助手回复（移除该条及之后的消息，再基于此前上下文请求新回复）。
/// `new_content`：编辑用户提问并重新生成——仅当目标是 user 消息时有效，先替换其内容
/// 再走截断+重生成（附件保留；一个原子命令，避免"改了历史但不重生成"的不一致状态）。
#[tauri::command]
pub(crate) async fn chat_regenerate_message(
    app: AppHandle,
    state: State<'_, AppState>,
    conversation_id: String,
    message_id: String,
    new_content: Option<String>,
) -> Result<serde_json::Value, String> {
    // Busy 拒绝：该会话仍有任意一条 run 在跑时不允许再触发重新生成。
    // 原子哨兵预留关闭 TOCTOU 窗口；per-run 槽位 / generation 在 `complete_assistant_reply` 内注册。
    crate::chat::draft_journal::ensure_run_can_start(&app, &conversation_id)?;
    let Some(send_reservation) = ChatSendReservation::try_acquire(state.inner(), &conversation_id)
    else {
        return Ok(serde_json::json!({
            "success": false,
            "error": CHAT_REPLY_BUSY_ERROR,
        }));
    };
    let interruption_epoch = send_reservation.interruption_epoch();

    let repository = crate::chat::repository::repository(&app);
    let mut snapshot = crate::bots::load_conversation_for_turn(&app, &conversation_id).await?;
    let mut attempt = 0;
    let mut warning = None;
    let mut conversation = loop {
        let next_content = new_content.clone();
        match repository
            .mutate_expected(&app, &conversation_id, Some(snapshot.revision), |latest| {
                let idx = find_message_index(latest, &message_id)?;
                apply_regenerate_truncation(latest, idx, next_content)?;
                let index = last_turn_user_index(&latest.messages)
                    .ok_or("缺少对应的用户消息，无法重新生成")?;
                crate::chat::agent_handoff::restore_after_truncation(latest, &snapshot, index)?;
                latest.messages[index].stream_outcome = None;
                super::turn_model::record_turn_model(latest, index, &state.settings_read());
                let existing_ids: std::collections::HashSet<String> = latest
                    .messages
                    .iter()
                    .map(|message| message.id.clone())
                    .collect();
                latest
                    .group_selections
                    .retain(|_, selected| existing_ids.contains(selected));
                restore_todo_state_from_history(latest);
                Ok(())
            })
            .await
        {
            Ok(latest) => {
                crate::chat::todo::emit_chat_todo_state(
                    &app,
                    &latest.id,
                    latest.revision,
                    &latest.agent_todo_state,
                );
                break latest;
            }
            Err(error @ crate::chat::repository::ConversationRepositoryError::Committed { .. }) => {
                let (latest, message) =
                    crate::chat::repository::recover_committed(&app, error).await?;
                warning = Some(message);
                break latest;
            }
            Err(crate::chat::repository::ConversationRepositoryError::Conflict { .. })
                if attempt == 0 =>
            {
                attempt += 1;
                snapshot = repository
                    .get(&app, &conversation_id)
                    .await
                    .map_err(crate::chat::repository::repository_error)?;
            }
            Err(err) => return Err(crate::chat::repository::repository_error(err)),
        }
    };
    if let Some(user) = last_turn_user(&conversation.messages) {
        super::turn_model::emit_turn_model(&app, &conversation, user);
    }
    state.invalidate_chat_context_notifications(&conversation_id);
    if !state
        .sub_agents
        .resume_user_turn(&conversation_id, interruption_epoch)
    {
        super::interaction::mark_unanswered_stop(&app, &mut conversation).await?;
        strip_transcripts_for_frontend(&mut conversation);
        return Ok(
            serde_json::json!({ "success": true, "conversation": conversation, "warning": warning }),
        );
    }

    let last_user_api_content = last_turn_user(&conversation.messages).map(|message| {
        let attachment_dir = if message.attachments.is_empty() {
            None
        } else {
            conversation_attachments_dir(&app, &conversation_id).ok()
        };
        let mut api_content = compose_user_content_for_api(
            &message.content,
            &message.attachments,
            attachment_dir.as_deref(),
        );
        // 虚拟文本附件（memory://）正文只存在附件记录里、不在 message.content 中：
        // 重新生成时同样要内联，否则模型只会看到原始短提示词或空内容。
        let text_attachments = text_attachments_from_attachments(&message.attachments);
        if !text_attachments.is_empty() {
            api_content = compose_text_attachments_for_api(&api_content, &text_attachments);
        }
        api_content
    });
    let last_user_image_paths = last_turn_user(&conversation.messages)
        .map(|message| {
            stored_image_paths_for_attachments(&app, &conversation_id, &message.attachments)
        })
        .transpose()?
        .unwrap_or_default();
    for attempt in 0..2 {
        let context_state = compute_context_state(&app, state.inner(), &conversation);
        match repository
            .update_context(
                &app,
                &conversation_id,
                conversation.revision,
                context_state.clone(),
            )
            .await
        {
            Ok(latest) => {
                conversation = latest;
                emit_chat_context_state(
                    &app,
                    &conversation.id,
                    conversation.revision,
                    &context_state,
                );
                break;
            }
            Err(crate::chat::repository::ConversationRepositoryError::Conflict { .. })
                if attempt == 0 =>
            {
                conversation = repository
                    .get(&app, &conversation_id)
                    .await
                    .map_err(crate::chat::repository::repository_error)?;
            }
            Err(err) => {
                eprintln!("Context state commit failed before regenerate: {err}");
                break;
            }
        }
    }
    if state.sub_agents.user_interrupted(&conversation_id) {
        super::interaction::mark_unanswered_stop(&app, &mut conversation).await?;
        strip_transcripts_for_frontend(&mut conversation);
        return Ok(
            serde_json::json!({ "success": true, "conversation": conversation, "warning": warning }),
        );
    }
    let reply_outcome = complete_assistant_reply(
        &app,
        &state,
        &mut conversation,
        None,
        last_user_api_content.as_deref(),
        &last_user_image_paths,
        None,
        crate::chat::agent::AgentRunEntry::Regenerate,
        None,
        Default::default(),
    )
    .await;
    if reply_outcome.as_ref().is_err_and(|e| e == "cancelled") {
        super::interaction::mark_unanswered_stop(&app, &mut conversation).await?;
    }
    strip_transcripts_for_frontend(&mut conversation);
    match reply_outcome {
        Ok(_) => Ok(serde_json::json!({
            "success": true,
            "conversation": conversation,
            "warning": warning,
        })),
        Err(err) if err == "cancelled" => Ok(serde_json::json!({
            "success": true,
            "conversation": conversation,
            "warning": warning,
        })),
        Err(err) => Ok(serde_json::json!({
            "success": false,
            "error": err,
        })),
    }
}

/// 删除单条消息
#[tauri::command]
pub(crate) async fn chat_delete_message(
    app: AppHandle,
    state: State<'_, AppState>,
    conversation_id: String,
    message_id: String,
) -> Result<serde_json::Value, String> {
    // 与 rewind 同一把哨兵：生成中途写盘的 `msgimg-*` / `artifact-*` 可能还没进 JSON，
    // 这时按旧引用集扫附件会把轮次还在用的图当成孤儿删掉。
    let Some(_send_reservation) = ChatSendReservation::try_acquire(state.inner(), &conversation_id)
    else {
        return Ok(serde_json::json!({
            "success": false,
            "error": CHAT_REPLY_BUSY_ERROR,
        }));
    };

    let repository = crate::chat::repository::repository(&app);
    let mut snapshot = repository
        .get(&app, &conversation_id)
        .await
        .map_err(crate::chat::repository::repository_error)?;
    let mut attempt = 0;
    let mut warning = None;
    let (mut conversation, context_state) = loop {
        let mut candidate = snapshot.clone();
        remove_assistant_answer(&mut candidate, &message_id)?;
        candidate.agent_handoffs =
            crate::chat::agent_handoff::retained_handoffs(&snapshot, &candidate.messages);
        super::context::invalidate_context_measurement(&state, &mut candidate);
        let context_state = compute_context_state(&app, state.inner(), &candidate);
        candidate.context_state = context_state.clone();
        match repository
            .mutate_expected(&app, &conversation_id, Some(snapshot.revision), |latest| {
                *latest = candidate;
                Ok(())
            })
            .await
        {
            Ok(latest) => break (latest, context_state),
            Err(error @ crate::chat::repository::ConversationRepositoryError::Committed { .. }) => {
                let (latest, message) =
                    crate::chat::repository::recover_committed(&app, error).await?;
                warning = Some(message);
                break (latest, context_state);
            }
            Err(crate::chat::repository::ConversationRepositoryError::Conflict { .. })
                if attempt == 0 =>
            {
                attempt += 1;
                snapshot = repository
                    .get(&app, &conversation_id)
                    .await
                    .map_err(crate::chat::repository::repository_error)?;
            }
            Err(err) => return Err(crate::chat::repository::repository_error(err)),
        }
    };
    emit_chat_context_state(
        &app,
        &conversation.id,
        conversation.revision,
        &context_state,
    );

    // 删消息是附件引用真正消失的时机：清掉不再被任何消息引用的 GC 托管附件
    // （`msgimg-*` / `artifact-*` / `htmlrender-*.html`）。用户上传的 `att_*` 永不自动删。
    // 传 id 不传对象：GC 自己从磁盘重读完整转录算引用集合，不受下面 strip 的影响。
    let (removed_files, freed) =
        crate::chat::gc::sweep_conversation_attachments(&app, &conversation_id);
    if removed_files > 0 {
        eprintln!(
            "[chat-gc] 删除消息后回收 {removed_files} 个孤儿附件（{:.1} MB）",
            freed as f64 / (1024.0 * 1024.0)
        );
    }

    strip_transcripts_for_frontend(&mut conversation);
    Ok(serde_json::json!({
        "success": true,
        "conversation": conversation,
        "warning": warning,
    }))
}

/// 一键 rewind（「回到这里」）：删掉这条用户提问**及其之后**的所有消息，把原文回传给前端塞进输入框。
/// 与 `chat_regenerate_message` 的区别：不自动重生成，用户可以改完再自己发。
/// ponytail: 用户上传的附件（`att_*`）留在会话附件目录里 —— 原文回输入框但附件不回，
/// 删掉就找不回来了，清理留给会话删除时的整目录清空。GC 托管的 `msgimg-*`、
/// `artifact-*` 和 `htmlrender-*.html` 在下面按引用对账回收。
#[tauri::command]
pub(crate) async fn chat_rewind_to_message(
    app: AppHandle,
    state: State<'_, AppState>,
    conversation_id: String,
    message_id: String,
) -> Result<serde_json::Value, String> {
    // 与 regenerate 同一把哨兵：会话里还有 run 在跑时不许截历史。
    let Some(_send_reservation) = ChatSendReservation::try_acquire(state.inner(), &conversation_id)
    else {
        return Ok(serde_json::json!({
            "success": false,
            "error": CHAT_REPLY_BUSY_ERROR,
        }));
    };

    // ponytail: 故意不在这里跑 compute_context_state —— 它要列 MCP 工具/扫技能，能拖几秒，
    // 而 rewind 只是删消息。前端拿到结果立刻更新，随后 fire-and-forget 调 chat_get_context_stats
    // 补算上下文用量。
    let repository = crate::chat::repository::repository(&app);
    let mut snapshot = repository
        .get(&app, &conversation_id)
        .await
        .map_err(crate::chat::repository::repository_error)?;
    let original_cwd = if snapshot.agent_runtime.is_external() {
        crate::external_agents::workspace::bound_original_cwd(&app, &conversation_id)?
    } else {
        None
    };
    let mut attempt = 0;
    let mut warning = None;
    let (mut conversation, content, attachments) = loop {
        let idx = find_message_index(&snapshot, &message_id)?;
        if snapshot.messages[idx].role != "user" {
            return Err("仅支持回到用户提问".to_string());
        }
        let content = snapshot.messages[idx].content.clone();
        let attachments = attachments_for_composer(
            &snapshot.messages[idx].attachments,
            &conversation_attachments_dir(&app, &conversation_id)?,
        );
        match repository
            .mutate_expected(&app, &conversation_id, Some(snapshot.revision), |latest| {
                let latest_idx = find_message_index(latest, &message_id)?;
                if latest.messages[latest_idx].role != "user" {
                    return Err("仅支持回到用户提问".to_string());
                }
                if latest.agent_runtime.is_external() {
                    mark_summary_stale_if_needed(latest, latest_idx);
                    latest.messages.truncate(latest_idx);
                    crate::external_agents::context::invalidate_external_history_meter(latest);
                    latest.external_cwd = original_cwd.clone();
                    latest.external_history =
                        Some(crate::chat::types::ExternalHistoryTransition::new(
                            latest,
                            crate::chat::types::ExternalHistoryMethod::NativeRewind,
                        ));
                } else {
                    crate::chat::session_history::truncate_before(latest, &message_id)?;
                }
                crate::chat::agent_handoff::restore_after_truncation(
                    latest,
                    &snapshot,
                    latest.messages.len(),
                )?;
                let existing_ids: std::collections::HashSet<String> = latest
                    .messages
                    .iter()
                    .map(|message| message.id.clone())
                    .collect();
                latest
                    .group_selections
                    .retain(|_, selected| existing_ids.contains(selected));
                restore_todo_state_from_history(latest);
                Ok(())
            })
            .await
        {
            Ok(latest) => {
                crate::external_agents::session::clear_history_rewound(&app, &conversation_id);
                crate::chat::todo::emit_chat_todo_state(
                    &app,
                    &latest.id,
                    latest.revision,
                    &latest.agent_todo_state,
                );
                // Like ZCode, a rewound history starts a fresh compaction circuit breaker.
                state
                    .chat_runtime()
                    .set_auto_compact_failures(&conversation_id, 0);
                break (latest, content, attachments);
            }
            Err(error @ crate::chat::repository::ConversationRepositoryError::Committed { .. }) => {
                let (latest, message) =
                    crate::chat::repository::recover_committed(&app, error).await?;
                warning = Some(message);
                break (latest, content, attachments);
            }
            Err(crate::chat::repository::ConversationRepositoryError::Conflict { .. })
                if attempt == 0 =>
            {
                attempt += 1;
                snapshot = repository
                    .get(&app, &conversation_id)
                    .await
                    .map_err(crate::chat::repository::repository_error)?;
            }
            Err(err) => return Err(crate::chat::repository::repository_error(err)),
        }
    };

    state.invalidate_chat_context_notifications(&conversation_id);
    // rewind 一次砍掉一整段历史，是孤儿附件最容易堆积的地方。GC 托管的文件
    // 没人引用就回收；用户上传的 `att_*` 一律保留，供输入框恢复与再次发送。
    // 传 id 不传对象：GC 自己从磁盘重读完整转录算引用集合。
    let (removed_files, freed) =
        crate::chat::gc::sweep_conversation_attachments(&app, &conversation_id);
    if removed_files > 0 {
        eprintln!(
            "[chat-gc] rewind 后回收 {removed_files} 个孤儿附件（{:.1} MB）",
            freed as f64 / (1024.0 * 1024.0)
        );
    }

    strip_transcripts_for_frontend(&mut conversation);
    Ok(serde_json::json!({
        "success": true,
        "conversation": conversation,
        "content": content,
        "attachments": attachments,
        "warning": warning,
    }))
}

/// 组装分叉分支的消息前缀（纯函数，便于单测）：
/// - 取 `messages[0..=anchor_idx]`（含锚点）。
/// - 若锚点属于某多模型多答组（`group_id = Some(g)`，决策 Q2）：只保留锚点那一列，
///   移除前缀内其余同组兄弟列（组内更晚的列已被切片排除），并把锚点的 `group_id` 置 None
///   转为普通单答，使新对话该轮成为干净的线性单答。
/// - 保留原 message id（跨对话无需唯一，`group_selections` 引用因此仍有效）。
pub(super) fn build_fork_messages(messages: &[ChatMessage], anchor_idx: usize) -> Vec<ChatMessage> {
    let anchor_id = messages[anchor_idx].id.clone();
    let anchor_group = messages[anchor_idx].group_id.clone();
    let mut out: Vec<ChatMessage> = messages[..=anchor_idx].to_vec();

    if let Some(group) = anchor_group {
        // 丢弃同组的其它兄弟列，仅留锚点那条。
        out.retain(|m| m.group_id.as_deref() != Some(group.as_str()) || m.id == anchor_id);
        // 锚点转普通单答。
        if let Some(anchor) = out.iter_mut().find(|m| m.id == anchor_id) {
            anchor.group_id = None;
        }
    }

    out
}

pub(super) fn build_fork_messages_before_anchor(
    messages: &[ChatMessage],
    anchor_idx: usize,
) -> Vec<ChatMessage> {
    anchor_idx
        .checked_sub(1)
        .map(|index| build_fork_messages(messages, index))
        .unwrap_or_default()
}
/// 分叉成新对话（方案 B）：把源对话某消息及其之前的消息复制进一个全新对话，之后独立继续。
/// 纯复制 + 打开，不自动发送（决策 Q1）。新对话继承源的会话级配置、深拷被引用的附件/图片
/// artifact，并记录 `forked_from` 供 UI 面包屑回跳。源对话完全只读、不受影响。
#[tauri::command]
pub(crate) async fn chat_fork_conversation(
    app: AppHandle,
    conversation_id: String,
    message_id: String,
    exclude_anchor: Option<bool>,
) -> Result<serde_json::Value, String> {
    tauri::async_runtime::spawn(async move {
        // Read committed history, not the live draft journal. Copying a prefix
        // neither needs the source send reservation nor pauses its running goal.
        let source = load_conversation(&app, &conversation_id)?;
        fork_conversation_snapshot(&app, app.state(), source, message_id, exclude_anchor).await
    })
    .await
    .map_err(|error| error.to_string())?
}

/// Clone the already-authorized, persisted conversation prefix. This reads assets
/// by content ID and creates a separate conversation without changing the source.
pub(crate) async fn fork_conversation_snapshot(
    app: &AppHandle,
    state: State<'_, AppState>,
    mut source: Conversation,
    message_id: String,
    exclude_anchor: Option<bool>,
) -> Result<serde_json::Value, String> {
    let conversation_id = source.id.clone();
    crate::chat::session_history::ensure_migrated(&mut source)?;
    let anchor_idx = find_message_index(&source, &message_id)?;

    let now = chrono::Local::now().timestamp();
    let new_id = format!("conv_{}", Uuid::new_v4());
    let messages = if exclude_anchor.unwrap_or(false) {
        build_fork_messages_before_anchor(&source.messages, anchor_idx)
    } else {
        build_fork_messages(&source.messages, anchor_idx)
    };

    let _staging = crate::external_agents::import::ConversationStaging {
        app: app.clone(),
        id: new_id.clone(),
    };
    let external_cwd = if source.agent_runtime.is_external() {
        Some(
            crate::external_agents::workspace::resolve_effective_cwd(
                &app,
                &source.id,
                source.project_id.as_deref(),
            )?
            .to_string_lossy()
            .into_owned(),
        )
    } else {
        None
    };

    // 深拷被复制消息引用的附件、artifact 和 HTML render 文件到新对话目录。
    // Missing attachment files are warnings rather than fork blockers. Workbench outputs are not copied when forking.
    copy_forked_conversation_files(&app, &conversation_id, &new_id, &messages);
    crate::reading::chat::fork_sources(&app, &conversation_id, &new_id, &messages)?;

    // 清理 group_selections：仅保留其选中 message_id 仍存在于新 messages、且该消息仍带 group_id 的条目。
    let existing_groups: std::collections::HashMap<&str, &str> = messages
        .iter()
        .filter_map(|m| m.group_id.as_deref().map(|g| (m.id.as_str(), g)))
        .collect();
    let mut group_selections = source.group_selections.clone();
    group_selections.retain(|group_id, sel_msg_id| {
        existing_groups.get(sel_msg_id.as_str()) == Some(&group_id.as_str())
    });

    // 标题加「（分支）」后缀（R7）。先把源标题截到留出后缀空间，保证后缀在 40 字上限内始终可见。
    const FORK_SUFFIX: &str = "（分支）";
    let base = truncate_chars(&source.title, 40 - FORK_SUFFIX.chars().count());
    let title = format!("{base}{FORK_SUFFIX}");

    // The branch keeps the todo list as it stood at the fork point.
    let agent_todo_state = crate::chat::todo::state_from_messages(&messages, &group_selections);
    let builtin_history = if source.agent_runtime.is_external() {
        None
    } else {
        Some(crate::chat::session_history::fork_prefix(
            &mut source,
            &messages,
        )?)
    };
    let display_after_message_id = messages.last().map(|message| message.id.clone());
    let mut conversation = Conversation {
        builtin_history,
        external_history: None,
        agent_handoffs: crate::chat::agent_handoff::retained_handoffs(&source, &messages),
        external_cwd: None,
        // 分叉继承源对话的 worktree，继续在同一个工作树里改。
        worktree: source.worktree.clone(),
        runtime_locked: false,
        id: new_id,
        revision: 0,
        title,
        provider_id: source.provider_id.clone(),
        model: source.model.clone(),
        messages,
        agent_runtime: source.agent_runtime.clone(),
        active_skill_id: source.active_skill_id.clone(),
        assistant_id: source.assistant_id.clone(),
        assistant_snapshot: source.assistant_snapshot.clone(),
        created_at: now,
        updated_at: now,
        pinned: false,
        archived: false,
        folder: source.folder.clone(),
        project_id: source.project_id.clone(),
        set_id: source.set_id.clone(),
        bot_id: source.bot_id.clone(),
        context_state: if source.agent_runtime.is_external() {
            ConversationContextState::default()
        } else {
            source.context_state.clone()
        },
        agent_todo_state,
        agent_plan_state: AgentPlanState::default(),
        goal_state: None,
        knowledge_base_ids: source.knowledge_base_ids.clone(),
        force_knowledge_search: source.force_knowledge_search,
        additional_directories: source.additional_directories.clone(),
        thinking_level: source.thinking_level.clone(),
        web_search_mode: source.web_search_mode,
        reply_models: source.reply_models.clone(),
        group_selections,
        forked_from: Some(ForkOrigin {
            display_after_message_id,
            conversation_id: source.id.clone(),
            message_id: source.messages[anchor_idx].id.clone(),
            title: source.title.clone(),
        }),
    };

    if source.agent_runtime.is_external() {
        conversation.external_cwd = external_cwd;
        conversation.external_history = Some(crate::chat::types::ExternalHistoryTransition::new(
            &conversation,
            crate::chat::types::ExternalHistoryMethod::Replay,
        ));
    } else {
        let retained: std::collections::HashSet<_> = conversation
            .messages
            .iter()
            .map(|message| message.id.clone())
            .collect();
        conversation
            .context_state
            .clear_boundaries
            .retain(|boundary| retained.contains(&boundary.source_until_message_id));
        conversation
            .context_state
            .compaction_boundaries
            .retain(|boundary| {
                retained.contains(
                    boundary
                        .display_after_message_id
                        .as_ref()
                        .unwrap_or(&boundary.source_until_message_id),
                )
            });
        if conversation
            .context_state
            .summary
            .as_ref()
            .is_some_and(|summary| !retained.contains(&summary.source_until_message_id))
        {
            conversation.context_state.summary = None;
        }
        super::context::invalidate_context_measurement(&state, &mut conversation);
        crate::chat::attachments::copy_builtin_conversation_resources(
            app,
            &conversation_id,
            &mut conversation,
        )?;
    }

    let created = crate::chat::repository::repository(&app)
        .create(&app, conversation)
        .await;
    let (conversation, warning) = match created {
        Ok(conversation) => (conversation, None),
        Err(error @ crate::chat::repository::ConversationRepositoryError::Committed { .. }) => {
            let (conversation, warning) =
                crate::chat::repository::recover_committed(app, error).await?;
            (conversation, Some(warning))
        }
        Err(error) => return Err(crate::chat::repository::repository_error(error)),
    };

    let mut conversation = conversation;
    // 与 chat_get_conversation 一致：返回前做读时孤立工具分段对账（必须在 strip 之前——
    // strip 会清掉已完成消息的 api_messages，而回捞工具名依赖它）。源存量文件若有孤立分段，
    // 分叉后的即时展示也能正常显示工具卡（tool-segment-record-reconcile 契约）。
    reconcile_conversation_orphan_tool_segments(&mut conversation);
    strip_transcripts_for_frontend(&mut conversation);
    Ok(serde_json::json!({
        "success": true,
        "conversation": conversation,
        "warning": warning,
    }))
}

/// 深拷分叉消息引用的对话目录文件到新对话附件目录。
fn copy_forked_conversation_files(
    app: &AppHandle,
    source_id: &str,
    new_id: &str,
    messages: &[ChatMessage],
) {
    let names = forked_conversation_file_names(messages);
    if names.is_empty() {
        return;
    }

    let (Ok(src_dir), Ok(dst_dir)) = (
        conversation_attachments_dir(app, source_id),
        conversation_attachments_dir(app, new_id),
    ) else {
        eprintln!("fork: 无法解析附件目录，跳过附件深拷（source={source_id} new={new_id}）");
        return;
    };

    copy_forked_files(&src_dir, &dst_dir, &names);
}

// A render or turn-diff filename is copied only from a validated structured reference.
fn is_ordinary_fork_attachment(path: &str) -> bool {
    let bytes = path.as_bytes();
    let is_html_render = bytes
        .get(..11)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case(b"htmlrender-"))
        && bytes
            .get(bytes.len().saturating_sub(5)..)
            .is_some_and(|suffix| suffix.eq_ignore_ascii_case(b".html"));
    let is_turn_diff = bytes
        .get(..9)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case(b"turndiff-"))
        && bytes
            .get(bytes.len().saturating_sub(6)..)
            .is_some_and(|suffix| suffix.eq_ignore_ascii_case(b".patch"));
    !path.is_empty() && !is_html_render && !is_turn_diff
}

fn forked_conversation_file_names(messages: &[ChatMessage]) -> Vec<Cow<'_, str>> {
    // 收集所有被引用的裸文件名（附件、artifact 和结构化 HTML render）。
    let mut names: Vec<Cow<'_, str>> = Vec::new();
    for message in messages {
        for att in &message.attachments {
            if is_ordinary_fork_attachment(&att.path) {
                names.push(att.path.as_str().into());
            }
        }
        for artifact in &message.artifacts {
            if let Some(p) = artifact
                .path
                .as_deref()
                .filter(|p| is_ordinary_fork_attachment(p))
            {
                names.push(p.into());
            }
        }
        for tool_call in &message.tool_calls {
            for artifact in &tool_call.artifacts {
                if let Some(p) = artifact
                    .path
                    .as_deref()
                    .filter(|p| is_ordinary_fork_attachment(p))
                {
                    names.push(p.into());
                }
            }
            if let Some(name) = super::super::gc::html_render_attachment_name(tool_call) {
                names.push(name.into());
            }
        }
        if let Some(diff_id) = message
            .turn_diff
            .as_ref()
            .and_then(|diff| diff.diff_id.as_deref())
            .filter(|id| crate::chat::turn_diff::is_valid_turn_diff_id(id))
        {
            names.push(format!("{diff_id}.patch").into());
        }
    }
    names.sort_unstable();
    names.dedup();
    names
}

fn copy_forked_files(src_dir: &std::path::Path, dst_dir: &std::path::Path, names: &[Cow<'_, str>]) {
    for name in names {
        let name: &str = name;
        // 只接受裸文件名，拒绝路径分隔符和 Windows 盘符（防越目录）。
        if name.contains(['/', '\\', ':']) {
            eprintln!("fork: 跳过非法附件路径 {name}");
            continue;
        }
        let src = src_dir.join(name);
        let dst = dst_dir.join(name);
        if !src.is_file() {
            eprintln!("fork: 源附件不存在，跳过 {name}");
            continue;
        }
        if let Err(e) = std::fs::copy(&src, &dst) {
            eprintln!("fork: 拷贝附件失败 {name}: {e}");
        }
    }
}

#[cfg(test)]
mod fork_file_tests {
    use super::*;

    fn render_message(id: &str, group: Option<&str>, reference: serde_json::Value) -> ChatMessage {
        serde_json::from_value(serde_json::json!({
            "id": id, "role": "assistant", "content": "", "timestamp": 1, "group_id": group,
            "tool_calls": [{
                "id": format!("{id}-call"), "name": "html_render", "status": "success",
                "structured_content": reference
            }]
        }))
        .unwrap()
    }

    #[test]
    fn fork_copies_only_valid_renders_from_retained_messages() {
        let root = tempfile::tempdir().unwrap();
        let src = root.path().join("source");
        let dst = root.path().join("fork");
        let before_dst = root.path().join("fork-before");
        std::fs::create_dir(&src).unwrap();
        std::fs::create_dir(&dst).unwrap();
        std::fs::create_dir(&before_dst).unwrap();

        let retained = "htmlrender-12345678-1234-4234-8234-123456789abc";
        let sibling = "htmlrender-12345678-1234-4234-8234-123456789abd";
        let selected = "htmlrender-12345678-1234-4234-8234-123456789abe";
        let later = "htmlrender-12345678-1234-4234-8234-123456789abf";
        let unstructured = "htmlrender-12345678-1234-4234-8234-123456789ab0";
        let render = |id: &str| serde_json::json!({"type": "html_render", "attachmentId": id});
        let mut messages = vec![
            render_message("retained", None, render(retained)),
            render_message("sibling", Some("group"), render(sibling)),
            render_message("selected", Some("group"), render(selected)),
            render_message("later", None, render(later)),
        ];
        messages[0].attachments = serde_json::from_value(serde_json::json!([
            {"id": "upload", "type": "file", "name": "upload.txt", "path": "att_upload.txt"},
            {"id": "ordinary", "type": "file", "name": "render.html",
             "path": format!("{unstructured}.html")},
            {"id": "case", "type": "file", "name": "render.html",
             "path": format!("{unstructured}.HTML").to_uppercase()},
            {"id": "escape", "type": "file", "name": "secret.html", "path": "../secret.html"}
        ]))
        .unwrap();
        messages[0].artifacts = serde_json::from_value(serde_json::json!([
            {"name": "output.png", "mime_type": "image/png", "data_url": "",
             "path": "artifact-output.png"},
            {"name": "unstructured.html", "mime_type": "text/html", "data_url": "",
             "path": format!("{unstructured}.html")}
        ]))
        .unwrap();
        messages[0].tool_calls[0].artifacts = serde_json::from_value(serde_json::json!([
            {"name": "unstructured.html", "mime_type": "text/html", "data_url": "",
             "path": format!("{unstructured}.html")}
        ]))
        .unwrap();
        let invalid: Vec<crate::chat::ToolCallRecord> =
            serde_json::from_value(serde_json::json!([
                {"id": "slash", "name": "html_render", "status": "success",
                 "structured_content": {"type": "html_render", "attachmentId": "htmlrender-../../secret"}},
                {"id": "backslash", "name": "html_render", "status": "success",
                 "structured_content": {"type": "html_render", "attachmentId": format!("{retained}\\..\\secret")}},
                {"id": "wrong-type", "name": "html_render", "status": "success",
                 "structured_content": {"type": "other", "attachmentId": unstructured}},
                {"id": "invalid-id", "name": "html_render", "status": "success",
                 "structured_content": {"type": "html_render", "attachmentId": "htmlrender-not-a-uuid"}}
            ]))
            .unwrap();
        messages[0].tool_calls.extend(invalid);

        for name in [
            format!("{retained}.html"),
            format!("{sibling}.html"),
            format!("{selected}.html"),
            format!("{later}.html"),
            format!("{unstructured}.html"),
            "htmlrender-not-a-uuid.html".to_string(),
            "att_upload.txt".to_string(),
            "artifact-output.png".to_string(),
        ] {
            std::fs::write(src.join(&name), name.as_bytes()).unwrap();
        }
        std::fs::write(root.path().join("secret.html"), b"outside").unwrap();

        let fork = build_fork_messages(&messages, 2);
        let names = forked_conversation_file_names(&fork);
        copy_forked_files(&src, &dst, &names);
        for name in [
            format!("{retained}.html"),
            format!("{selected}.html"),
            "att_upload.txt".to_string(),
            "artifact-output.png".to_string(),
        ] {
            assert_eq!(
                std::fs::read(dst.join(&name)).unwrap().as_slice(),
                name.as_bytes()
            );
        }
        for id in [sibling, later, unstructured] {
            assert!(!dst.join(format!("{id}.html")).exists());
        }
        assert!(!dst.join("htmlrender-not-a-uuid.html").exists());
        assert_eq!(
            std::fs::read(root.path().join("secret.html")).unwrap(),
            b"outside"
        );

        let before = build_fork_messages_before_anchor(&messages, 2);
        let before_names = forked_conversation_file_names(&before);
        copy_forked_files(&src, &before_dst, &before_names);
        assert!(before_dst.join(format!("{retained}.html")).is_file());
        assert!(before_dst.join(format!("{sibling}.html")).is_file());
        assert!(!before_dst.join(format!("{selected}.html")).exists());
        assert!(!before_dst.join(format!("{later}.html")).exists());
    }
}

async fn forget_subagents(
    state: &AppState,
    conversation_id: &str,
    artifacts_dir: impl FnOnce() -> Result<std::path::PathBuf, String>,
) -> Result<(), String> {
    crate::chat::storage::validate_conversation_id(conversation_id)?;
    let dir = artifacts_dir()?;
    state
        .forget_chat_conversation_runtime(conversation_id)
        .await?;
    let result = std::fs::remove_dir_all(&dir);
    #[cfg(windows)]
    let result = {
        use windows::Win32::Foundation::ERROR_SHARING_VIOLATION;
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(3);
        let mut result = result;
        while result
            .as_ref()
            .is_err_and(|error| error.raw_os_error() == Some(ERROR_SHARING_VIOLATION.0 as i32))
            && tokio::time::Instant::now() < deadline
        {
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            result = std::fs::remove_dir_all(&dir);
        }
        result
    };
    match result {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(format!(
            "remove sub-agent artifacts {}: {error}",
            dir.display()
        )),
    }
}

#[cfg(test)]
mod subagent_cleanup_tests {
    use super::forget_subagents;
    use crate::chat::sub_agent::{
        registry::{AgentRecord, AgentStatus},
        SubAgentManager, MAIN_AGENT_ID,
    };
    use std::path::Path;

    #[cfg(windows)]
    struct RunningCommand {
        pid: u32,
        handle: windows::Win32::Foundation::HANDLE,
    }

    #[cfg(windows)]
    impl RunningCommand {
        async fn start(state: &crate::state::AppState, owner: &str, cwd: &Path) -> Self {
            use windows::Win32::System::Threading::{OpenProcess, PROCESS_SYNCHRONIZE};
            let output = crate::native_tools::run_command(
                &crate::native_tools::NativeToolWorkspace::conversation(cwd.to_owned()),
                &serde_json::json!({
                    "command": "powershell.exe -NoProfile -NonInteractive -Command \"Start-Sleep -Seconds 60\"",
                    "background": true,
                }),
                Some(state),
                Some(owner),
            ).await.unwrap();
            let pid = output
                .lines()
                .find_map(|line| line.strip_prefix("pid: "))
                .unwrap()
                .parse()
                .unwrap();
            Self {
                pid,
                handle: unsafe { OpenProcess(PROCESS_SYNCHRONIZE, false, pid) }.unwrap(),
            }
        }

        fn stopped(&self) -> bool {
            use windows::Win32::{
                Foundation::WAIT_OBJECT_0, System::Threading::WaitForSingleObject,
            };
            unsafe { WaitForSingleObject(self.handle, 0) == WAIT_OBJECT_0 }
        }
    }

    #[cfg(windows)]
    impl Drop for RunningCommand {
        fn drop(&mut self) {
            if !self.stopped() {
                crate::native_tools::kill_process_group(self.pid);
            }
            unsafe {
                let _ = windows::Win32::Foundation::CloseHandle(self.handle);
            }
        }
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn root_deletion_reaps_root_and_child_commands_before_removing_artifacts() {
        let state = crate::state::test_app_state();
        let dir = tempfile::tempdir().unwrap();
        let artifacts = dir.path().join("conv_a");
        std::fs::create_dir(&artifacts).unwrap();
        register_agent(&state.sub_agents, "conv_a", "child", &artifacts);
        register_agent(&state.sub_agents, "conv_a", "legacy", &artifacts);
        let commands = state.background_commands_handle();
        let child_queue =
            state
                .runtime_injections
                .queue("subagent-conv_a-child", "conv_a", commands.clone());
        let root = RunningCommand::start(&state, "conv_a", dir.path()).await;
        let child = RunningCommand::start(&state, "subagent-conv_a-child", &artifacts).await;
        let legacy = RunningCommand::start(&state, "subagent-conv_a-legacy", &artifacts).await;
        let unrelated = RunningCommand::start(&state, "conv_ab", dir.path()).await;
        let child_notice = commands
            .snapshots(Some("subagent-conv_a-child"), false)
            .pop()
            .unwrap();
        assert!(state
            .runtime_injections
            .shell_completed(child_notice.clone()));
        assert!(child_queue.has_waking_input());

        let result = forget_subagents(&state, "conv_a", || Ok(artifacts.clone())).await;
        assert!(
            root.stopped(),
            "root process still alive when cleanup returned: {result:?}"
        );
        assert!(
            child.stopped(),
            "child process still alive when cleanup returned: {result:?}"
        );
        assert!(
            legacy.stopped(),
            "child without mailbox survived root deletion: {result:?}"
        );
        result.unwrap();
        assert!(!artifacts.exists());
        assert!(!unrelated.stopped());
        assert!(commands.snapshots(Some("conv_a"), false).is_empty());
        assert!(commands
            .snapshots(Some("subagent-conv_a-child"), false)
            .is_empty());
        assert!(commands
            .snapshots(Some("subagent-conv_a-legacy"), false)
            .is_empty());
        assert_eq!(commands.snapshots(Some("conv_ab"), false).len(), 1);
        assert!(!child_queue.has_waking_input());
        assert!(!state.runtime_injections.shell_completed(child_notice));
        forget_subagents(&state, "conv_a", || Ok(artifacts.clone()))
            .await
            .unwrap();
    }

    fn register_agent(manager: &SubAgentManager, root: &str, id: &str, dir: &Path) {
        manager.registry.register(AgentRecord {
            id: id.into(),
            root: root.into(),
            parent_id: MAIN_AGENT_ID.into(),
            generation: 0,
            published: true,
            display_name: id.into(),
            agent_type: "task".into(),
            status: AgentStatus::Running,
            depth: 1,
            child_conversation_id: format!("subagent-{root}-{id}"),
            run_id: Some(format!("run-{id}")),
            session_file: dir.join(format!("{id}.jsonl")),
            output_file: dir.join(format!("{id}.md")),
            last_activity: 0,
            activity: None,
        });
    }

    #[tokio::test]
    async fn deletion_forgets_only_the_root_and_removes_its_artifacts() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("conv_a");
        let other = dir.path().join("conv_ab");
        std::fs::create_dir_all(target.join("nested")).unwrap();
        std::fs::create_dir_all(&other).unwrap();
        std::fs::write(target.join("nested/session.jsonl"), "target").unwrap();
        std::fs::write(other.join("session.jsonl"), "other").unwrap();
        let state = crate::state::test_app_state();
        let manager = &state.sub_agents;
        register_agent(&manager, "conv_a", "agent-a", &target);
        register_agent(&manager, "conv_ab", "agent-b", &other);
        let (job, cancelled) = manager
            .jobs
            .register("conv_a", MAIN_AGENT_ID, "agent-a", "task");
        let (other_job, other_cancelled) =
            manager
                .jobs
                .register("conv_ab", MAIN_AGENT_ID, "agent-b", "task");
        manager.set_user_interrupted("conv_a", true);
        manager.set_user_interrupted("conv_ab", true);

        for invalid in ["", ".", "..", "../conv_ab", "conv_../conv_ab"] {
            assert!(forget_subagents(&state, invalid, || {
                panic!("invalid id reached the artifact resolver")
            })
            .await
            .is_err());
        }
        assert!(
            forget_subagents(&state, "conv_ab", || Err("path unavailable".into()))
                .await
                .is_err()
        );
        assert!(manager.registry.get("conv_ab", "agent-b").is_some());
        assert!(other.join("session.jsonl").is_file());

        forget_subagents(&state, "conv_a", || Ok(target.clone()))
            .await
            .unwrap();
        assert!(!target.exists());
        assert_eq!(
            std::fs::read(other.join("session.jsonl"))
                .unwrap()
                .as_slice(),
            b"other"
        );
        assert!(manager.registry.get("conv_a", "agent-a").is_none());
        assert!(manager.registry.get("conv_ab", "agent-b").is_some());
        assert!(manager.jobs.get(&job).is_none());
        assert!(manager.jobs.get(&other_job).is_some());
        assert!(*cancelled.borrow());
        assert!(!*other_cancelled.borrow());
        assert!(!manager.user_interrupted("conv_a"));
        assert!(manager.user_interrupted("conv_ab"));
        forget_subagents(&state, "conv_a", || Ok(target.clone()))
            .await
            .unwrap();

        let file = dir.path().join("conv_bad");
        std::fs::write(&file, "keep").unwrap();
        let error = forget_subagents(&state, "conv_bad", || Ok(file.clone()))
            .await
            .unwrap_err();
        assert!(error.contains("remove sub-agent artifacts"), "{error}");
        assert_eq!(std::fs::read(&file).unwrap().as_slice(), b"keep");
        assert!(other.join("session.jsonl").is_file());
    }
}

fn delegated_descendants_for(app: &AppHandle, roots: &[String]) -> Vec<String> {
    app.try_state::<crate::chat::orchestration_queue::OrchestrationQueue>()
        .map(|queue| queue.delegated_descendants(roots))
        .unwrap_or_default()
}

async fn retire_runtime_for_deletion(
    app: &AppHandle,
    state: &AppState,
    conversation_id: &str,
) -> Result<(), String> {
    // 删对话即终止其持久外部 CLI 会话（actor 关闭子进程）并清掉跨重启 resume 句柄。
    state.cancel_chat_generation(conversation_id);
    let _retirement = state
        .external_live_sessions()
        .retire_conversation(conversation_id)
        .await?;
    crate::external_agents::session::clear_live_handle(app, conversation_id);
    Ok(())
}

async fn delete_single_conversation(
    app: &AppHandle,
    state: &AppState,
    conversation_id: &str,
) -> Result<Vec<String>, String> {
    let artifacts = crate::chat::sub_agent::registry::artifacts_dir(app, conversation_id)?;
    retire_runtime_for_deletion(app, state, conversation_id).await?;
    forget_subagents(state, conversation_id, || Ok(artifacts)).await?;
    crate::chat::popout::close_popout_for_conversation(app, conversation_id);
    crate::chat::repository::repository(app)
        .delete(app, conversation_id)
        .await
        .map_err(crate::chat::repository::repository_error)
}

/// 删除对话及其全部委派子对话（按最深子对话优先、父对话最后的顺序删除，
/// 避免中途失败时暴露孤儿子对话）。
async fn delete_conversation_with_delegations(
    app: &AppHandle,
    state: &AppState,
    conversation_id: &str,
) -> Result<(Vec<String>, std::collections::HashSet<String>), String> {
    if let Ok(target_conv) = crate::chat::storage::load_conversation(app, conversation_id) {
        crate::bots::ensure_not_bot_home_conversation(app, &target_conv, "删除")?;
    }
    let root = vec![conversation_id.to_owned()];
    let mut retired = std::collections::HashSet::new();
    let initial = delegated_descendants_for(app, &root);
    for id in std::iter::once(conversation_id.to_owned()).chain(initial) {
        if retired.insert(id.clone()) {
            retire_runtime_for_deletion(app, state, &id).await?;
        }
    }
    let mut descendants = Vec::new();
    for _ in 0..4 {
        descendants = crate::chat::orchestration::prepare_deletion_scope(app, &root).await?;
        let unretired: Vec<String> = descendants
            .iter()
            .filter(|id| !retired.contains(*id))
            .cloned()
            .collect();
        if unretired.is_empty() {
            break;
        }
        for id in unretired {
            if retired.insert(id.clone()) {
                retire_runtime_for_deletion(app, state, &id).await?;
            }
        }
    }

    let mut targets = descendants;
    targets.push(conversation_id.to_owned());

    let mut warnings = Vec::new();
    if let Err(error) = crate::app_mcp::remove_thread_watches(app, &targets).await {
        warnings.push(error);
    }

    let mut deleted_ids = std::collections::HashSet::new();
    for target in targets {
        match delete_single_conversation(app, state, &target).await {
            Ok(item_warnings) => {
                deleted_ids.insert(target.clone());
                for warning in item_warnings {
                    if target == conversation_id {
                        warnings.push(warning);
                    } else {
                        warnings.push(format!("{target}: {warning}"));
                    }
                }
            }
            Err(error) => {
                crate::chat::orchestration::forget_deleted_conversations(app, &deleted_ids);
                return Err(error);
            }
        }
    }
    crate::chat::orchestration::forget_deleted_conversations(app, &deleted_ids);
    Ok((warnings, deleted_ids))
}

/// 删除对话
#[tauri::command]
pub(crate) async fn chat_delete_conversation(
    app: AppHandle,
    state: tauri::State<'_, crate::state::AppState>,
    conversation_id: String,
) -> Result<serde_json::Value, String> {
    let (warnings, _) =
        delete_conversation_with_delegations(&app, state.inner(), &conversation_id).await?;
    Ok(serde_json::json!({
        "success": true,
        "warnings": warnings,
    }))
}

/// 更新对话（标题、置顶、归档、文件夹等）
#[tauri::command]
pub(crate) async fn chat_update_conversation(
    app: AppHandle,
    state: State<'_, AppState>,
    conversation_id: String,
    title: Option<String>,
    pinned: Option<bool>,
    archived: Option<bool>,
    folder: Option<String>,
    project_id: Option<String>,
    set_id: Option<String>,
    provider_id: Option<String>,
    model: Option<String>,
    active_skill_id: Option<String>,
    assistant_id: Option<String>,
    knowledge_base_ids: Option<Vec<String>>,
    attach_knowledge_base_ids: Option<Vec<String>>,
    force_knowledge_search: Option<bool>,
    additional_directories: Option<Vec<AdditionalDirectory>>,
    thinking_level: Option<String>,
    web_search_mode: Option<String>,
    reply_models: Option<Vec<crate::chat::ModelRef>>,
) -> Result<serde_json::Value, String> {
    if provider_id.is_some() || model.is_some() || thinking_level.is_some() {
        crate::bots::apply_runtime_before_topic_edit(&app, &conversation_id).await?;
    }
    let pauses_goal = project_id.is_some()
        || set_id.is_some()
        || provider_id.is_some()
        || model.is_some()
        || additional_directories.is_some()
        || reply_models.is_some();
    let mut switch_reservation = None;
    let mut conversation = crate::chat::repository::repository(&app)
        .mutate(&app, &conversation_id, |conversation| {
            if !conversation.agent_runtime.is_external()
                && provider_id
                    .as_ref()
                    .is_some_and(|id| *id != conversation.provider_id)
            {
                switch_reservation = Some(
                    ChatSendReservation::try_acquire(state.inner(), &conversation_id)
                        .ok_or(CHAT_REPLY_BUSY_ERROR)?,
                );
            }
            if pauses_goal {
                if switch_reservation.is_none() {
                    state.cancel_chat_generation(&conversation_id);
                }
                if let Some(goal) = conversation
                    .goal_state
                    .as_mut()
                    .filter(|goal| crate::chat::goal::is_running(goal.status))
                {
                    goal.version += 1;
                    goal.status = crate::chat::types::GoalStatus::Paused;
                    goal.status_reason =
                        Some("Paused because the execution context changed".into());
                    goal.active_run_id = None;
                    goal.updated_at = chrono::Local::now().timestamp();
                }
            }
            if let Some(t) = title {
                if !super::title::is_placeholder_title(&t) {
                    conversation.title = t;
                }
            }
            if let Some(p) = pinned {
                conversation.pinned = p;
            }
            if let Some(a) = archived {
                if a {
                    crate::bots::ensure_not_bot_home_conversation(&app, conversation, "归档")?;
                }
                conversation.archived = a;
            }
            if let Some(folder) = folder {
                if conversation.bot_id.is_some() && !folder.trim().is_empty() {
                    return Err("Bot 对话与项目互斥，无法移入项目文件夹".into());
                }
                let trimmed = folder.trim();
                conversation.folder = if trimmed.is_empty() {
                    None
                } else {
                    Some(trimmed.to_string())
                };
                conversation.project_id = match conversation.folder.as_deref() {
                    Some(folder) => find_project_by_name(&app, folder)?.map(|project| project.id),
                    None => None,
                };
            }
            if let Some(project_id) = project_id {
                let trimmed = project_id.trim();
                if trimmed.is_empty() {
                    conversation.project_id = None;
                    conversation.folder = None;
                } else {
                    if conversation.bot_id.is_some() {
                        return Err("Bot 对话与项目互斥，无法移入项目".into());
                    }
                    let project = find_project_by_id(&app, trimmed)?;
                    conversation.project_id = Some(project.id);
                    conversation.folder = Some(project.name);
                    conversation.set_id = None; // 集与项目互斥
                }
            }
            if let Some(set_id) = set_id {
                let trimmed = set_id.trim();
                if trimmed.is_empty() {
                    conversation.set_id = None;
                } else {
                    if conversation.bot_id.is_some() {
                        return Err("Bot 对话与集互斥，无法移入集".into());
                    }
                    let set = find_set_by_id(&app, trimmed)?;
                    conversation.set_id = Some(set.id);
                    // 集与项目互斥：归入集即移出项目/文件夹
                    conversation.project_id = None;
                    conversation.folder = None;
                }
            }
            let model_changed = provider_id
                .as_ref()
                .is_some_and(|id| id != &conversation.provider_id)
                || model
                    .as_ref()
                    .is_some_and(|model| model != &conversation.model);
            if let Some(provider_id) = provider_id {
                conversation.provider_id = provider_id;
            }
            if let Some(model) = model {
                conversation.model = model;
            }
            if model_changed && !conversation.agent_runtime.is_external() {
                super::context::invalidate_context_measurement(&state, conversation);
                let context = &mut conversation.context_state;
                context.session_input_tokens = None;
                context.reported_context_tokens = None;
                context.cache_hit_rate = None;
                context.token_count_source = None;
                context.usage_ratio = None;
                context.status = "unknown".into();
                context.context_window_tokens = None;
                context.context_window_estimated = false;
                context.auto_compact_threshold_tokens = None;
            }
            if let Some(skill_id) = active_skill_id {
                let trimmed = skill_id.trim();
                conversation.active_skill_id = if trimmed.is_empty() {
                    None
                } else {
                    Some(trimmed.to_string())
                };
            }
            if let Some(assistant_id) = assistant_id {
                let id = assistant_id.trim();
                let snapshot = if id.is_empty() {
                    None
                } else {
                    Some(assistant_snapshot(&app, id)?)
                };
                conversation.apply_assistant(snapshot);
            }
            if let Some(ids) = knowledge_base_ids {
                // Drop blanks/dups; order preserved.
                let mut seen = std::collections::HashSet::new();
                conversation.set_knowledge_bases(
                    ids.into_iter()
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty() && seen.insert(s.clone()))
                        .collect(),
                );
            }
            if let Some(ids) = attach_knowledge_base_ids {
                let ids: Vec<_> = ids
                    .into_iter()
                    .map(|id| id.trim().to_owned())
                    .filter(|id| !id.is_empty())
                    .collect();
                conversation.attach_manual_knowledge_bases(&ids);
            }
            if let Some(force) = force_knowledge_search {
                conversation.force_knowledge_search = force;
            }
            if let Some(entries) = additional_directories {
                let settings = crate::settings::load_settings(&app);
                let primary = resolve_conversation_working_directory(
                    &app,
                    conversation,
                    &settings.chat_tools.native_tools.working_directory,
                )
                .ok()
                .map(|path| path.to_string_lossy().to_string());
                conversation.additional_directories =
                    normalize_additional_directories(entries, primary.as_deref())?;
            }
            if let Some(level) = thinking_level {
                // 仅接受已知值；空串/未知 → 清除（回到「跟随全局」）。
                conversation.thinking_level = match level.trim() {
                    "off" | "low" | "medium" | "high" | "xhigh" | "max" => {
                        Some(level.trim().to_string())
                    }
                    _ => None,
                };
            }
            if let Some(mode) = web_search_mode {
                // 会话级三态联网搜索（任务 07-23）。空/未知 → 清除（回退全局 nativeTools.webSearch）。
                use crate::chat::types::WebSearchMode;
                conversation.web_search_mode = match mode.trim() {
                    "off" => Some(WebSearchMode::Off),
                    "builtin" => Some(WebSearchMode::Builtin),
                    "third_party" => Some(WebSearchMode::ThirdParty),
                    _ => None,
                };
            }
            if let Some(reply_models) = reply_models {
                // 多模型一问多答（决策 D2/D4）：持久化会话级多答模型集。去重（provider+model）、
                // 丢空、保序、上限 MAX_REPLY_MODELS（超出报错，前端应已禁选）。
                if reply_models.len() > MAX_REPLY_MODELS {
                    return Err(format!(
                        "多模型并行回答最多同时选择 {MAX_REPLY_MODELS} 个模型。"
                    ));
                }
                let mut seen = std::collections::HashSet::new();
                conversation.reply_models = reply_models
                    .into_iter()
                    .filter_map(|m| {
                        let provider_id = m.provider_id.trim().to_string();
                        let model = m.model.trim().to_string();
                        if provider_id.is_empty() || model.is_empty() {
                            return None;
                        }
                        let key = format!("{provider_id}\u{0}{model}");
                        if seen.insert(key) {
                            Some(crate::chat::ModelRef { provider_id, model })
                        } else {
                            None
                        }
                    })
                    .collect();
            }

            Ok(())
        })
        .await
        .map_err(crate::chat::repository::repository_error)?;

    if pauses_goal {
        crate::chat::goal::emit_goal_state(&app, &conversation);
    }

    if let Some(archived) = archived {
        let descendants: std::collections::HashSet<String> =
            delegated_descendants_for(&app, std::slice::from_ref(&conversation_id))
                .into_iter()
                .collect();
        if !descendants.is_empty() {
            crate::chat::repository::repository(&app)
                .bulk_mutate(&app, |item| {
                    if !descendants.contains(&item.id) || item.archived == archived {
                        return Ok(false);
                    }
                    item.archived = archived;
                    Ok(true)
                })
                .await
                .map_err(crate::chat::repository::repository_error)?;
        }
    }

    strip_transcripts_for_frontend(&mut conversation);
    Ok(serde_json::json!({
        "success": true,
        "conversation": conversation,
    }))
}

/// 对话库批量更新：收藏/归档/移入集或项目。一次 IPC，走 repository bulk_mutate。
#[tauri::command]
pub(crate) async fn chat_bulk_update_conversations(
    app: AppHandle,
    ids: Vec<String>,
    pinned: Option<bool>,
    archived: Option<bool>,
    project_id: Option<String>,
    set_id: Option<String>,
) -> Result<serde_json::Value, String> {
    if ids.is_empty() {
        return Ok(serde_json::json!({ "success": true, "updated": 0 }));
    }
    if ids.len() > 500 {
        return Err("单次最多批量更新 500 条对话".into());
    }
    let id_set: std::collections::HashSet<String> = ids.iter().cloned().collect();
    let cascaded_archive_ids: std::collections::HashSet<String> = if archived.is_some() {
        delegated_descendants_for(&app, &ids)
            .into_iter()
            .filter(|id| !id_set.contains(id))
            .collect()
    } else {
        std::collections::HashSet::new()
    };

    // 预解析归属目标（避免在 mutate 闭包里反复查）
    let project_patch = match project_id.as_deref().map(str::trim) {
        None => None,
        Some("") => Some((None, None)),
        Some(pid) => {
            let p = find_project_by_id(&app, pid)?;
            Some((Some(p.id), Some(p.name)))
        }
    };
    let set_patch = match set_id.as_deref().map(str::trim) {
        None => None,
        Some("") => Some(None),
        Some(sid) => {
            let s = find_set_by_id(&app, sid)?;
            Some(Some(s.id))
        }
    };

    let updated = crate::chat::repository::repository(&app)
        .bulk_mutate(&app, |conversation| {
            if !id_set.contains(&conversation.id) {
                if let Some(a) =
                    archived.filter(|_| cascaded_archive_ids.contains(&conversation.id))
                {
                    if a && crate::bots::is_bot_home_conversation(&app, conversation) {
                        return Ok(false);
                    }
                    if conversation.archived != a {
                        conversation.archived = a;
                        return Ok(true);
                    }
                }
                return Ok(false);
            }
            let mut changed = false;
            if let Some(p) = pinned {
                if conversation.pinned != p {
                    conversation.pinned = p;
                    changed = true;
                }
            }
            if let Some(a) = archived {
                if a && crate::bots::is_bot_home_conversation(&app, conversation) {
                    return Ok(false);
                }
                if conversation.archived != a {
                    conversation.archived = a;
                    changed = true;
                }
            }
            // 集与项目互斥：若两者都传，set 优先（与单条 update 一致的产品语义可调整；
            // 前端批量条一次只发一种归属）。
            if let Some(set_id_opt) = &set_patch {
                if conversation.bot_id.is_some() && set_id_opt.is_some() {
                    return Ok(false);
                }
                let next = set_id_opt.clone();
                if conversation.set_id != next {
                    conversation.set_id = next;
                    if conversation.set_id.is_some() {
                        conversation.project_id = None;
                        conversation.folder = None;
                    }
                    changed = true;
                }
            } else if let Some((proj_id, folder)) = &project_patch {
                if conversation.bot_id.is_some() && proj_id.is_some() {
                    return Ok(false);
                }
                if conversation.project_id != *proj_id || conversation.folder != *folder {
                    conversation.project_id = proj_id.clone();
                    conversation.folder = folder.clone();
                    if conversation.project_id.is_some() {
                        conversation.set_id = None;
                    }
                    changed = true;
                }
            }
            if changed {
                conversation.updated_at = chrono::Local::now().timestamp();
            }
            Ok(changed)
        })
        .await
        .map_err(crate::chat::repository::repository_error)?;

    Ok(serde_json::json!({
        "success": true,
        "updated": updated,
    }))
}

/// 对话库批量删除。
#[tauri::command]
pub(crate) async fn chat_bulk_delete_conversations(
    app: AppHandle,
    state: State<'_, AppState>,
    ids: Vec<String>,
) -> Result<serde_json::Value, String> {
    if ids.is_empty() {
        return Ok(serde_json::json!({
            "success": true,
            "deleted": 0,
            "warnings": [],
        }));
    }
    if ids.len() > 500 {
        return Err("单次最多批量删除 500 条对话".into());
    }
    let mut deleted = 0usize;
    let mut warnings: Vec<String> = Vec::new();
    let mut already_deleted = std::collections::HashSet::new();
    let mut seen_requested = std::collections::HashSet::new();
    for conversation_id in ids {
        if !seen_requested.insert(conversation_id.clone()) {
            continue;
        }
        if already_deleted.contains(&conversation_id) {
            deleted += 1;
            continue;
        }
        match delete_conversation_with_delegations(&app, state.inner(), &conversation_id).await {
            Ok((ws, removed)) => {
                deleted += 1;
                already_deleted.extend(removed);
                for w in ws {
                    warnings.push(format!("{conversation_id}: {w}"));
                }
            }
            Err(error) => {
                warnings.push(format!("{conversation_id}: {error}"));
            }
        }
    }
    Ok(serde_json::json!({
        "success": true,
        "deleted": deleted,
        "warnings": warnings,
    }))
}

pub(super) fn apply_group_selection(
    state: &AppState,
    conversation: &mut Conversation,
    group_id: String,
    message_id: String,
) -> Result<(), String> {
    let valid = conversation.messages.iter().any(|message| {
        message.id == message_id
            && message.role == "assistant"
            && message.group_id.as_deref() == Some(group_id.as_str())
    });
    if !valid {
        return Err("选中的回答不属于该多答组".to_string());
    }
    if conversation.group_selections.get(&group_id) == Some(&message_id) {
        return Ok(());
    }
    if conversation.agent_runtime.is_external() {
        conversation.select_group_answer(group_id, message_id);
    } else {
        crate::chat::session_history::select_group_answer(conversation, &group_id, &message_id)?;
    }
    if !conversation.agent_runtime.is_external() {
        super::context::invalidate_context_measurement(state, conversation);
        conversation.context_state.cache_hit_rate =
            super::context::conversation_cache_usage(conversation, &state.settings_read())
                .map(|(input, read)| read as f64 / input as f64);
    }
    Ok(())
}

/// 设置某个多答组（task 06-30）的「选中条」（决策 D5）：用户点选某一列后续聊以它为准。
/// `message_id` 必须是属于 `group_id` 这组的某条 assistant 消息；写入
/// `conversation.group_selections[group_id] = message_id`，下一轮历史拼装据此只保留该条。
#[tauri::command]
pub(crate) async fn chat_set_group_selection(
    app: AppHandle,
    state: State<'_, AppState>,
    conversation_id: String,
    group_id: String,
    message_id: String,
) -> Result<serde_json::Value, String> {
    let group_id = group_id.trim().to_string();
    let message_id = message_id.trim().to_string();
    if group_id.is_empty() || message_id.is_empty() {
        return Err("group_id 与 message_id 不能为空".to_string());
    }
    let Some(_send_reservation) = ChatSendReservation::try_acquire(state.inner(), &conversation_id)
    else {
        return Ok(serde_json::json!({ "success": false, "error": CHAT_REPLY_BUSY_ERROR }));
    };
    let selected = crate::chat::repository::repository(&app)
        .mutate(&app, &conversation_id, |conversation| {
            apply_group_selection(&state, conversation, group_id, message_id)
        })
        .await;
    let (mut conversation, warning) = match selected {
        Ok(conversation) => (conversation, None),
        Err(error @ crate::chat::repository::ConversationRepositoryError::Committed { .. }) => {
            let (conversation, warning) =
                crate::chat::repository::recover_committed(&app, error).await?;
            (conversation, Some(warning))
        }
        Err(error) => return Err(crate::chat::repository::repository_error(error)),
    };

    emit_chat_context_state(
        &app,
        &conversation.id,
        conversation.revision,
        &conversation.context_state,
    );
    strip_transcripts_for_frontend(&mut conversation);
    Ok(serde_json::json!({
        "success": true,
        "conversation": conversation,
        "warning": warning,
    }))
}

#[tauri::command]
pub(crate) async fn chat_get_branches(
    app: AppHandle,
    conversation_id: String,
) -> Result<serde_json::Value, String> {
    let conversation = crate::chat::repository::repository(&app)
        .get(&app, &conversation_id)
        .await
        .map_err(crate::chat::repository::repository_error)?;
    let Some(history) = crate::chat::session_history::branch_history(&conversation) else {
        return Ok(serde_json::json!({"success":true,"branches":[]}));
    };
    let label = |messages: &[ChatMessage]| {
        messages
            .iter()
            .rev()
            .find(|message| !message.content.trim().is_empty())
            .map(|message| truncate_chars(message.content.trim(), 48))
            .unwrap_or_else(|| "空白分支".into())
    };
    let mut branches: Vec<_> = history.archived_branches.iter().map(|branch| serde_json::json!({"id":branch.id,"label":label(&branch.messages),"active":false})).collect();
    branches.push(serde_json::json!({"id":history.active_branch_id,"label":label(&conversation.messages),"active":true}));
    Ok(serde_json::json!({"success":true,"branches":branches}))
}

#[tauri::command]
pub(crate) async fn chat_switch_branch(
    app: AppHandle,
    state: State<'_, AppState>,
    conversation_id: String,
    branch_id: String,
) -> Result<serde_json::Value, String> {
    let Some(_reservation) = ChatSendReservation::try_acquire(state.inner(), &conversation_id)
    else {
        return Ok(serde_json::json!({"success":false,"error":CHAT_REPLY_BUSY_ERROR}));
    };
    let result = crate::chat::repository::repository(&app)
        .mutate(&app, &conversation_id, |conversation| {
            crate::chat::session_history::switch_branch(conversation, &branch_id)?;
            restore_todo_state_from_history(conversation);
            if let Some(goal) = conversation
                .goal_state
                .as_mut()
                .filter(|goal| crate::chat::goal::is_running(goal.status))
            {
                goal.version += 1;
                goal.status = crate::chat::types::GoalStatus::Paused;
                goal.status_reason = Some("Paused before switching history branch".into());
                goal.active_run_id = None;
                goal.updated_at = chrono::Local::now().timestamp();
            }
            super::context::invalidate_context_measurement(&state, conversation);
            Ok(())
        })
        .await;
    let (mut conversation, warning) = match result {
        Ok(conversation) => (conversation, None),
        Err(error @ crate::chat::repository::ConversationRepositoryError::Committed { .. }) => {
            let (conversation, warning) =
                crate::chat::repository::recover_committed(&app, error).await?;
            (conversation, Some(warning))
        }
        Err(error) => return Err(crate::chat::repository::repository_error(error)),
    };
    emit_chat_context_state(
        &app,
        &conversation.id,
        conversation.revision,
        &conversation.context_state,
    );
    crate::chat::goal::emit_goal_state(&app, &conversation);
    strip_transcripts_for_frontend(&mut conversation);
    Ok(serde_json::json!({"success":true,"conversation":conversation,"warning":warning}))
}

pub(super) fn prepare_reply_with_model_history(
    conversation: &mut Conversation,
    retained: &[ChatMessage],
) -> Result<Box<crate::chat::session_history::BuiltinHistory>, String> {
    crate::chat::session_history::admit_pending_reports(conversation)?;
    let mut prefix =
        crate::chat::session_history::fork_prefix(&mut conversation.clone(), retained)?;
    prefix.active_branch_id = conversation
        .builtin_history
        .as_ref()
        .ok_or("Missing canonical history")?
        .active_branch_id
        .clone();
    let state = conversation
        .builtin_history
        .as_mut()
        .expect("Migrated history");
    let mut shared = prefix.snapshot.clone().into_history();
    shared.switch_branch(state.snapshot.active_leaf())?;
    state.snapshot = shared.snapshot()?;
    Ok(prefix)
}

/// 对最后一轮同一问题再请一个模型作答。已有回答保留，新回答作为多答组的一列。
#[tauri::command]
pub(crate) async fn chat_reply_with_model(
    app: AppHandle,
    state: State<'_, AppState>,
    conversation_id: String,
    message_id: String,
    provider_id: String,
    model: String,
    group_id: Option<String>,
) -> Result<serde_json::Value, String> {
    crate::chat::draft_journal::ensure_run_can_start(&app, &conversation_id)?;
    let Some(send_reservation) = ChatSendReservation::try_acquire(state.inner(), &conversation_id)
    else {
        return Ok(serde_json::json!({
            "success": false,
            "error": CHAT_REPLY_BUSY_ERROR,
        }));
    };
    let interruption_epoch = send_reservation.interruption_epoch();

    let repository = crate::chat::repository::repository(&app);
    let mut conversation = crate::bots::load_conversation_for_turn(&app, &conversation_id).await?;
    let prep = match prepare_reply_with_model(
        &conversation,
        &message_id,
        &provider_id,
        &model,
        group_id.as_deref(),
    ) {
        Ok(prep) => prep,
        Err(err) => {
            return Ok(serde_json::json!({
                "success": false,
                "error": err,
            }));
        }
    };
    {
        let settings = state.settings_read();
        if settings.get_provider(provider_id.trim()).is_none() {
            return Ok(serde_json::json!({
                "success": false,
                "error": "Chat provider not found",
            }));
        }
    }

    let user_message = &conversation.messages[prep.user_index];
    let attachment_dir = if user_message.attachments.is_empty() {
        None
    } else {
        conversation_attachments_dir(&app, &conversation_id).ok()
    };
    let mut last_user_api_content = compose_user_content_for_api(
        &user_message.content,
        &user_message.attachments,
        attachment_dir.as_deref(),
    );
    let text_attachments = text_attachments_from_attachments(&user_message.attachments);
    if !text_attachments.is_empty() {
        last_user_api_content =
            compose_text_attachments_for_api(&last_user_api_content, &text_attachments);
    }
    let last_user_image_paths =
        stored_image_paths_for_attachments(&app, &conversation_id, &user_message.attachments)?;
    if !state
        .sub_agents
        .resume_user_turn(&conversation_id, interruption_epoch)
    {
        strip_transcripts_for_frontend(&mut conversation);
        return Ok(serde_json::json!({ "success": true, "conversation": conversation }));
    }
    let user_skill_id = prep.user_skill_id.clone();

    let mut arm_conversation = conversation.clone();
    let removed = arm_conversation.messages.split_off(prep.user_index + 1);
    arm_conversation
        .messages
        .extend(removed.into_iter().filter(is_subagent_report));
    let mut prefix = None;
    let prepared = repository
        .mutate_expected(
            &app,
            &conversation_id,
            Some(conversation.revision),
            |latest| {
                prefix = Some(prepare_reply_with_model_history(
                    latest,
                    &arm_conversation.messages,
                )?);
                Ok(())
            },
        )
        .await;
    let preparation_warning;
    (conversation, preparation_warning) = match prepared {
        Ok(latest) => (latest, None),
        Err(error @ crate::chat::repository::ConversationRepositoryError::Committed { .. }) => {
            let (latest, warning) = crate::chat::repository::recover_committed(&app, error).await?;
            (latest, Some(warning))
        }
        Err(error) => return Err(crate::chat::repository::repository_error(error)),
    };
    arm_conversation.builtin_history = prefix;

    let arm = ReplyArm::new(
        prep.group_id.clone(),
        prep.group_size,
        1,
        prep.arm_index,
        provider_id.trim().to_string(),
        model.trim().to_string(),
    );
    let _arm_guard = arm.register(&app, &arm_conversation)?;
    let run_entry = agent_run_entry_label(crate::chat::agent::AgentRunEntry::Send);
    let _bot_activity = arm_conversation
        .bot_id
        .as_deref()
        .map(|bot_id| {
            crate::bots::service(&app)
                .inner()
                .begin_activity(bot_id, &conversation_id)
        })
        .transpose()?;
    let bot_guard = arm_conversation
        .bot_id
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .map(|id| (id.to_string(), conversation_id.clone()));
    if let Some((ref bot_id, ref conv_id)) = bot_guard {
        crate::bots::runtime::on_bot_turn_started(&app, bot_id, conv_id);
    }
    let outcome = complete_assistant_reply_inner(
        &app,
        &state,
        &mut arm_conversation,
        None,
        Some(last_user_api_content.as_str()),
        &last_user_image_paths,
        user_skill_id.as_deref(),
        crate::chat::agent::AgentRunEntry::Send,
        Some(&arm),
        false,
        None,
        Default::default(),
    )
    .await;
    if let Some((bot_id, conv_id)) = bot_guard {
        let ok = outcome.as_ref().is_ok_and(|r| r.error.is_none());
        crate::bots::runtime::on_bot_turn_finished(&app, &bot_id, &conv_id, None, ok);
    }

    let outcome = arm.normalize_outcome(outcome, run_entry, user_skill_id.as_deref());
    let history = outcome.history;
    let Some(produced) = outcome.message else {
        crate::chat::protocol::close_committed_run_journal(&app, &conversation_id, &arm.message_id);
        crate::chat::protocol::finish_run(
            &app,
            &arm.run_id,
            "cancelled",
            "",
            conversation.revision,
        );
        let mut latest = repository
            .get(&app, &conversation_id)
            .await
            .map_err(crate::chat::repository::repository_error)?;
        strip_transcripts_for_frontend(&mut latest);
        return Ok(serde_json::json!({
            "success": true,
            "conversation": latest,
            "warning": preparation_warning,
        }));
    };
    let outcome_label = produced
        .stream_outcome
        .clone()
        .unwrap_or_else(|| "completed".to_string());
    let content = crate::chat::protocol::terminal_content(&produced.content).to_owned();

    let group_id_for_apply = prep.group_id.clone();
    let source_branch_id = conversation
        .builtin_history
        .as_ref()
        .map(|history| history.active_branch_id.clone());
    let state_ref = state.inner();
    let app_ref = &app;
    let applied = repository
        .mutate(&app, &conversation_id, move |latest| {
            if let Some(branch_id) = source_branch_id.as_deref() {
                super::messages::validate_reply_history_branch(latest, branch_id)?;
            }
            let prep = prepare_reply_with_model(
                latest,
                &message_id,
                &provider_id,
                &model,
                Some(&group_id_for_apply),
            )?;
            let compaction = if let Some(history) = history {
                super::messages::commit_reply_history(
                    app_ref,
                    latest,
                    &produced.id,
                    history,
                    false,
                )?
            } else {
                Default::default()
            };
            apply_reply_with_model_result(latest, &prep, produced)?;
            compaction.apply(latest);
            if !latest.agent_runtime.is_external() {
                super::context::invalidate_context_measurement(state_ref, latest);
            }
            latest.context_state = compute_context_state(app_ref, state_ref, latest);
            Ok(())
        })
        .await;
    let (mut latest, warning) = match applied {
        Ok(latest) => (latest, preparation_warning),
        Err(error @ crate::chat::repository::ConversationRepositoryError::Committed { .. }) => {
            let (latest, warning) = crate::chat::repository::recover_committed(&app, error).await?;
            (
                latest,
                Some(match preparation_warning {
                    Some(previous) => format!("{previous}\n{warning}"),
                    None => warning,
                }),
            )
        }
        Err(error) => return Err(crate::chat::repository::repository_error(error)),
    };

    crate::chat::protocol::close_committed_run_journal(&app, &conversation_id, &arm.message_id);
    emit_chat_context_state(&app, &latest.id, latest.revision, &latest.context_state);

    crate::chat::protocol::finish_run(&app, &arm.run_id, &outcome_label, &content, latest.revision);

    strip_transcripts_for_frontend(&mut latest);
    Ok(serde_json::json!({
        "success": true,
        "conversation": latest,
        "warning": warning,
    }))
}
