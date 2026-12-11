use tauri::{AppHandle, Manager, State};
use uuid::Uuid;

use crate::chat::attachments::{
    compose_text_attachments_for_api, compose_user_content_for_api, save_message_attachments,
    stored_image_paths_for_attachments, title_source_for_user_message, TextAttachmentInput,
};
use crate::chat::slash_commands::{builtin_goal_command, BuiltinGoalCommand};
use crate::chat::storage::conversation_attachments_dir;
use crate::chat::Attachment;
use crate::chat::{ChatMessage, Conversation, ToolCallRecord, ToolCallStatus};
use crate::state::AppState;

use super::catalog::strip_transcripts_for_frontend;
use super::complete_assistant_reply;
use super::context::{
    compute_context_state, emit_chat_context_state, persist_context_state_best_effort,
};
use super::fan_out::run_reply_fan_out;
use super::interaction::mark_unanswered_stop;
pub(crate) use super::reply::ReplyOptions;
use super::reply::{is_no_change, SilentReplyTerminal};
use super::reply_runtime::{resolve_reply_arms, ChatSendReservation, CHAT_REPLY_BUSY_ERROR};
use super::title::{generate_title, is_placeholder_title};
use super::turn_model::emit_turn_model;
#[cfg(test)]
use super::turn_model::record_turn_model;

/// Continue an already-active Goal without creating a synthetic user message.
#[tauri::command]
pub(crate) async fn chat_continue_goal(
    app: AppHandle,
    state: State<'_, AppState>,
    conversation_id: String,
) -> Result<serde_json::Value, String> {
    let Some(send_reservation) = ChatSendReservation::try_acquire(state.inner(), &conversation_id)
    else {
        return Ok(serde_json::json!({ "success": false, "error": CHAT_REPLY_BUSY_ERROR }));
    };
    let interruption_epoch = send_reservation.interruption_epoch();
    let mut conversation = crate::bots::load_conversation_for_turn(&app, &conversation_id).await?;
    if let Some(moved) = crate::peer_handoff::thread_moved_to_in_app(&app, &conversation_id) {
        return Err(format!(
            "This conversation moved to {} ({}) and is now read-only on this machine.",
            moved.moved_to_label, moved.moved_to_thread_id
        ));
    }
    let goal = conversation.goal_state.as_ref().ok_or("No Goal exists")?;
    if !crate::chat::goal::is_running(goal.status) {
        return Err("Goal is not active".into());
    }
    if !state
        .sub_agents
        .resume_user_turn(&conversation_id, interruption_epoch)
    {
        strip_transcripts_for_frontend(&mut conversation);
        return Ok(serde_json::json!({ "success": true, "conversation": conversation }));
    }
    let outcome = complete_assistant_reply(
        &app,
        &state,
        &mut conversation,
        None,
        None,
        &[],
        None,
        crate::chat::agent::AgentRunEntry::Send,
        None,
        Default::default(),
    )
    .await;
    strip_transcripts_for_frontend(&mut conversation);
    match outcome {
        Ok(_) => Ok(serde_json::json!({
            "success": true,
            "conversation": conversation,
        })),
        Err(error) if error == "cancelled" => Ok(serde_json::json!({
            "success": true,
            "conversation": conversation,
        })),
        Err(error) => Ok(serde_json::json!({
            "success": false,
            "conversation": conversation,
            "error": error,
        })),
    }
}

/// 发送消息
#[tauri::command]
pub(crate) async fn chat_send_message(
    app: AppHandle,
    state: State<'_, AppState>,
    conversation_id: String,
    content: String,
    attachments: Vec<String>,
    text_attachments: Option<Vec<TextAttachmentInput>>,
    active_skill_id: Option<String>,
    plan_message_id: Option<String>,
    user_message_id: Option<String>,
    bot_direct_reply_to: Option<String>,
) -> Result<serde_json::Value, String> {
    // Busy 拒绝：该会话仍有任意一条 run 在跑（含多模型并发组）时不允许再发新消息。
    #[cfg(all(debug_assertions, target_os = "windows"))]
    crate::chat::probe::log_stack("command entered");
    // 用原子的哨兵预留替代「先 check 后 register」，关闭并发发送同时通过 busy 检查的 TOCTOU 窗口。
    // 哨兵在本命令返回前一直存活；实际的 per-run 槽位 / generation 在 `complete_assistant_reply`
    // 内 run_id 生成处额外注册，与哨兵按不同 run_id 共存。
    let Some(send_reservation) = ChatSendReservation::try_acquire(state.inner(), &conversation_id)
    else {
        return Ok(serde_json::json!({
            "success": false,
            "error": CHAT_REPLY_BUSY_ERROR,
        }));
    };
    send_reserved(
        app,
        state,
        conversation_id,
        content,
        attachments,
        text_attachments,
        active_skill_id,
        plan_message_id,
        user_message_id,
        None,
        bot_direct_reply_to,
        send_reservation.interruption_epoch(),
        None,
        None,
        Default::default(),
    )
    .await
}

pub(crate) enum QueuedSendOutcome {
    Sent {
        user_message_id: String,
        assistant_message_id: Option<String>,
        reply_text: String,
        no_change: bool,
        usage: Option<crate::chat::model::ModelUsage>,
    },
    Cancelled,
    Interrupted,
}

pub(crate) enum AutomationTurnOutcome {
    Completed(String),
    Failed(String),
    Interrupted,
}

pub(crate) type SendTargetCheck<'a> =
    &'a (dyn Fn(&Conversation) -> Result<(), String> + Send + Sync);

fn is_plan_approval(content: &str) -> bool {
    matches!(
        content.trim(),
        "开始执行" | "按计划执行" | "执行计划" | "按这条计划开始执行。"
    )
}

pub(crate) fn validate_automation_prompt(content: &str) -> Result<(), String> {
    if content.trim().is_empty() {
        return Err("Message text is required".into());
    }
    if content.trim_start().starts_with('/')
        || !crate::chat::slash_commands::command_ranges(content).is_empty()
        || is_plan_approval(content)
    {
        return Err("Automated messages cannot execute slash commands or approve plans".into());
    }
    Ok(())
}

struct SendCompletion<'a>(&'a (dyn Fn() + Send + Sync));

impl Drop for SendCompletion<'_> {
    fn drop(&mut self) {
        (self.0)();
    }
}

/// Backend-initiated user send (scheduled tasks). Unlike the command it does
/// not reject a busy conversation: it waits until every reply has finished,
/// then runs the normal send transaction. Cancellation applies only while waiting.
/// `on_send_ready` admits the send after reservation; `on_user_message_saved`
/// runs once the user message is committed, before the reply starts.
pub(crate) async fn send_user_message_when_idle(
    app: &AppHandle,
    conversation_id: &str,
    content: String,
    options: ReplyOptions<'_>,
    mut cancelled: tokio::sync::watch::Receiver<bool>,
    on_send_ready: &(dyn Fn() -> bool + Send + Sync),
    on_user_message_saved: &(dyn Fn() + Send + Sync),
    on_send_finished: &(dyn Fn() + Send + Sync),
) -> Result<QueuedSendOutcome, String> {
    let state = app.state::<AppState>();
    let send_reservation = tokio::select! {
        biased;
        _ = cancelled.wait_for(|value| *value) => return Ok(QueuedSendOutcome::Cancelled),
        reservation = ChatSendReservation::acquire_when_idle(state.inner(), conversation_id) => reservation,
    };
    let was_cancelled = *cancelled.borrow();
    if was_cancelled || !on_send_ready() {
        return Ok(QueuedSendOutcome::Cancelled);
    }
    // Clear the scheduled-turn guard before releasing Chat's send reservation.
    let _completion = SendCompletion(on_send_finished);
    let user_message_id = format!("msg_{}", Uuid::new_v4());
    let terminal = SilentReplyTerminal::new(app);
    let options = ReplyOptions {
        silent_terminal: options.silent_on_no_change.then_some(&terminal),
        ..options
    };
    let reply = send_backend_user_message(
        app,
        conversation_id,
        content,
        &user_message_id,
        None,
        Vec::new(),
        &send_reservation,
        on_user_message_saved,
        None,
        options,
    )
    .await?;
    match queued_turn_reply_with_selection(&reply, &user_message_id, options.silent_on_no_change)? {
        QueuedReply::Completed(completed) => {
            let no_change = options.silent_on_no_change && is_no_change(completed.text);
            if no_change {
                let assistant_id = completed.message_id.ok_or("Missing silent reply ID")?;
                let revision =
                    retract_silent_turn(app, conversation_id, &user_message_id, assistant_id)
                        .await?;
                terminal.finish(Some(revision));
            } else if options.silent_on_no_change {
                let repository = crate::chat::repository::repository(app);
                if let Ok(conversation) = repository.get(app, conversation_id).await {
                    if !conversation
                        .goal_state
                        .as_ref()
                        .is_some_and(|goal| crate::chat::goal::is_running(goal.status))
                    {
                        crate::chat::completion_notification::notify_reply_completed(
                            app,
                            state.inner(),
                            &conversation,
                        );
                    }
                }
            }
            Ok(QueuedSendOutcome::Sent {
                user_message_id,
                assistant_message_id: completed.message_id.map(str::to_owned),
                reply_text: completed.text.to_owned(),
                usage: completed.usage,
                no_change,
            })
        }
        QueuedReply::Interrupted => Ok(QueuedSendOutcome::Interrupted),
    }
}

async fn retract_silent_turn(
    app: &AppHandle,
    conversation_id: &str,
    user_id: &str,
    assistant_id: &str,
) -> Result<u64, String> {
    use crate::chat::repository::{repository, repository_error, ConversationRepositoryError};

    let repository = repository(app);
    let snapshot = repository
        .get(app, conversation_id)
        .await
        .map_err(repository_error)?;
    let original_cwd = if snapshot.agent_runtime.is_external() {
        crate::external_agents::workspace::bound_original_cwd(app, conversation_id)?
    } else {
        None
    };
    let updated = repository
        .mutate(app, conversation_id, |latest| {
            let user_index = latest
                .messages
                .iter()
                .position(|message| message.id == user_id && message.role == "user")
                .ok_or("The silent turn's user message is missing")?;
            let assistant_index = latest
                .messages
                .iter()
                .position(|message| {
                    message.id == assistant_id
                        && message.role == "assistant"
                        && is_no_change(&message.content)
                })
                .filter(|index| *index > user_index)
                .ok_or("The silent turn's completed reply is missing")?;
            if latest.agent_runtime.is_external() {
                latest.messages.remove(assistant_index);
                latest.messages.remove(user_index);
                crate::external_agents::context::invalidate_external_history_meter(latest);
                latest.external_cwd = original_cwd;
                // Align the CLI with retained messages on the next turn using its rewind strategy.
                latest.external_history = Some(crate::chat::types::ExternalHistoryTransition::new(
                    latest,
                    crate::chat::types::ExternalHistoryMethod::NativeRewind,
                ));
            } else {
                crate::chat::session_history::retract_turn(latest, user_id, assistant_id)?;
            }
            super::context::mark_summary_stale_if_needed(latest, user_index);
            super::context::invalidate_context_measurement(app.state::<AppState>().inner(), latest);
            Ok(())
        })
        .await;
    let latest = match updated {
        Ok(latest) => latest,
        Err(err @ ConversationRepositoryError::Committed { .. }) => {
            crate::chat::repository::recover_committed(app, err)
                .await?
                .0
        }
        Err(err) => return Err(repository_error(err)),
    };
    emit_chat_context_state(app, &latest.id, latest.revision, &latest.context_state);
    crate::chat::gc::sweep_conversation_attachments(app, conversation_id);
    Ok(latest.revision)
}

/// Backend-initiated user send from an external IM channel, supporting downloaded inbound
/// attachment paths and waiting cleanly until the target Bot conversation is idle.
pub(crate) async fn send_im_user_message_when_idle<T>(
    app: &AppHandle,
    conversation_id: &str,
    content: String,
    attachments: Vec<String>,
    cancelled: tokio_util::sync::CancellationToken,
    on_acquired: impl FnOnce() -> Option<T>,
) -> Result<QueuedSendOutcome, String> {
    let state = app.state::<AppState>();
    let send_reservation = tokio::select! {
        biased;
        _ = cancelled.cancelled() => return Ok(QueuedSendOutcome::Cancelled),
        reservation = ChatSendReservation::acquire_when_idle(state.inner(), conversation_id) => reservation,
    };
    if cancelled.is_cancelled() {
        return Ok(QueuedSendOutcome::Cancelled);
    }
    // Drop the IM registration before releasing the conversation reservation.
    let Some(_turn) = on_acquired() else {
        return Ok(QueuedSendOutcome::Cancelled);
    };
    let user_message_id = format!("msg_{}", Uuid::new_v4());
    let reply = send_backend_user_message(
        app,
        conversation_id,
        content,
        &user_message_id,
        None,
        attachments,
        &send_reservation,
        &|| {},
        None,
        Default::default(),
    )
    .await?;
    match queued_turn_reply(&reply, &user_message_id)? {
        QueuedReply::Completed(completed) => Ok(QueuedSendOutcome::Sent {
            user_message_id,
            assistant_message_id: completed.message_id.map(str::to_owned),
            reply_text: completed.text.to_owned(),
            usage: completed.usage,
            no_change: false,
        }),
        QueuedReply::Interrupted => Ok(QueuedSendOutcome::Interrupted),
    }
}

#[cfg(test)]
pub(crate) async fn send_automation_message_when_idle(
    app: &AppHandle,
    conversation_id: &str,
    claim: impl FnOnce(&str) -> Result<Option<(String, String)>, String>,
    check_target: &(dyn Fn(&str, &Conversation) -> Result<(), String> + Send + Sync),
) -> Result<Option<(String, AutomationTurnOutcome)>, String> {
    send_automation_with_inputs(app, conversation_id, claim, check_target, |_| {
        Ok(Default::default())
    })
    .await
}

pub(crate) async fn send_automation_with_inputs(
    app: &AppHandle,
    conversation_id: &str,
    claim: impl FnOnce(&str) -> Result<Option<(String, String)>, String>,
    check_target: &(dyn Fn(&str, &Conversation) -> Result<(), String> + Send + Sync),
    load_inputs: impl FnOnce(
        &str,
    ) -> Result<
        (
            super::super::orchestration::inputs::DeliveryInputs,
            Option<String>,
        ),
        String,
    >,
) -> Result<Option<(String, AutomationTurnOutcome)>, String> {
    let state = app.state::<AppState>();
    let Some((reservation, id, content)) =
        claim_automation_message_when_idle(state.inner(), conversation_id, claim).await?
    else {
        return Ok(None);
    };
    let outcome = async {
        validate_automation_prompt(&content)?;
        let (inputs, delegation_task_id) = load_inputs(&id)?;
        let directory = if inputs.attachments.is_empty() {
            None
        } else {
            Some(tempfile::tempdir().map_err(|e| e.to_string())?)
        };
        let paths = directory
            .as_ref()
            .map(|dir| inputs.materialize(dir.path()))
            .transpose()?
            .unwrap_or_default();
        let content = inputs.prompt(content);
        send_backend_user_message(
            app,
            conversation_id,
            content,
            &id,
            delegation_task_id,
            paths,
            &reservation,
            &|| {},
            Some(&|target| check_target(&id, target)),
            Default::default(),
        )
        .await
        .and_then(|reply| automation_turn_outcome(&reply, &id))
    }
    .await
    .unwrap_or_else(|error| match error.as_str() {
        "cancelled" => AutomationTurnOutcome::Interrupted,
        _ => AutomationTurnOutcome::Failed(error),
    });
    Ok(Some((id, outcome)))
}

async fn claim_automation_message_when_idle<'a>(
    state: &'a AppState,
    conversation_id: &str,
    claim: impl FnOnce(&str) -> Result<Option<(String, String)>, String>,
) -> Result<Option<(ChatSendReservation<'a>, String, String)>, String> {
    let reservation = ChatSendReservation::acquire_when_idle(state, conversation_id).await;
    Ok(claim(reservation.id())?.map(|(id, text)| (reservation, id, text)))
}

async fn send_backend_user_message(
    app: &AppHandle,
    conversation_id: &str,
    content: String,
    user_message_id: &str,
    delegation_task_id: Option<String>,
    attachments: Vec<String>,
    reservation: &ChatSendReservation<'_>,
    on_user_message_saved: &(dyn Fn() + Send + Sync),
    check_target: Option<SendTargetCheck<'_>>,
    options: ReplyOptions<'_>,
) -> Result<serde_json::Value, String> {
    let outcome = send_reserved(
        app.clone(),
        app.state::<AppState>(),
        conversation_id.to_string(),
        content,
        attachments,
        None,
        None,
        None,
        Some(user_message_id.to_string()),
        delegation_task_id,
        None,
        reservation.interruption_epoch(),
        Some(on_user_message_saved),
        check_target,
        options,
    )
    .await?;
    if let Some(summary) = outcome["replyError"].as_str() {
        return Err(summary.to_owned());
    }
    if outcome.get("success").and_then(|value| value.as_bool()) == Some(true) {
        Ok(outcome)
    } else {
        Err(outcome
            .get("error")
            .and_then(|value| value.as_str())
            .unwrap_or("发送失败")
            .to_string())
    }
}

pub(crate) fn automation_turn_outcome(
    outcome: &serde_json::Value,
    user_id: &str,
) -> Result<AutomationTurnOutcome, String> {
    match queued_turn_reply(outcome, user_id)? {
        QueuedReply::Completed(completed) if completed.text.is_empty() => {
            Err("The queued turn has no completed text reply".into())
        }
        QueuedReply::Completed(completed) => {
            Ok(AutomationTurnOutcome::Completed(completed.text.to_owned()))
        }
        QueuedReply::Interrupted => Ok(AutomationTurnOutcome::Interrupted),
    }
}

struct QueuedCompletedMessage<'a> {
    message_id: Option<&'a str>,
    text: &'a str,
    usage: Option<crate::chat::model::ModelUsage>,
}

enum QueuedReply<'a> {
    Completed(QueuedCompletedMessage<'a>),
    Interrupted,
}

fn completed_message<'a>(
    message: &'a serde_json::Value,
    text: &'a str,
) -> QueuedCompletedMessage<'a> {
    QueuedCompletedMessage {
        message_id: message["id"].as_str(),
        text,
        usage: serde_json::from_value(message["usage"].clone()).ok(),
    }
}

fn queued_turn_reply<'a>(
    outcome: &'a serde_json::Value,
    user_id: &str,
) -> Result<QueuedReply<'a>, String> {
    queued_turn_reply_with_selection(outcome, user_id, false)
}

fn queued_turn_reply_with_selection<'a>(
    outcome: &'a serde_json::Value,
    user_id: &str,
    latest: bool,
) -> Result<QueuedReply<'a>, String> {
    let conversation = &outcome["conversation"];
    let messages = conversation["messages"]
        .as_array()
        .ok_or("Message history is unavailable")?;
    let user_index = messages
        .iter()
        .position(|message| message["role"] == "user" && message["id"] == user_id)
        .ok_or("The queued message was not saved")?;
    let user = &messages[user_index];
    let interrupted = |message: &serde_json::Value| {
        matches!(
            message["stream_outcome"].as_str(),
            Some("cancelled" | "interrupted")
        )
    };
    if interrupted(user) {
        return Ok(QueuedReply::Interrupted);
    }
    let mut first: Option<QueuedCompletedMessage<'a>> = None;
    let mut was_interrupted = false;
    let mut completed_without_text: Option<&'a serde_json::Value> = None;
    for message in messages[user_index + 1..]
        .iter()
        .take_while(|message| message["role"] != "user")
        .filter(|message| {
            message["role"] == "assistant"
                && message["irc_message"].is_null()
                && !message["id"]
                    .as_str()
                    .is_some_and(|id| id.starts_with("subagent-result-"))
                && message["group_id"] == user["group_id"]
        })
    {
        was_interrupted |= interrupted(message);
        if !message["degraded"].is_null()
            || message["stream_outcome"]
                .as_str()
                .is_some_and(|status| status != "completed")
        {
            continue;
        }
        let Some(text) = message["content"]
            .as_str()
            .filter(|text| !text.trim().is_empty())
        else {
            completed_without_text.get_or_insert(message);
            continue;
        };
        if message["group_id"]
            .as_str()
            .is_some_and(|group| conversation["group_selections"][group] == message["id"])
        {
            return Ok(QueuedReply::Completed(completed_message(message, text)));
        }
        if first.is_none() || latest {
            first = Some(completed_message(message, text));
        }
    }
    if let Some(completed) = first {
        Ok(QueuedReply::Completed(completed))
    } else if let Some(message) = completed_without_text {
        Ok(QueuedReply::Completed(completed_message(message, "")))
    } else if was_interrupted {
        Ok(QueuedReply::Interrupted)
    } else {
        Err("回复失败，详情见目标对话".into())
    }
}

/// Resume an idle parent with persisted background results, without a user message.
pub(crate) async fn resume_subagents_when_idle(
    app: &AppHandle,
    conversation_id: &str,
) -> Result<(), String> {
    let state = app.state::<AppState>();
    let _reservation = ChatSendReservation::acquire_when_idle(state.inner(), conversation_id).await;
    let pending = !state
        .sub_agents
        .jobs
        .undelivered(conversation_id, crate::chat::sub_agent::MAIN_AGENT_ID)
        .is_empty()
        || state.sub_agents.irc.has_pending_main(conversation_id)
        || state.runtime_injections.has_waking_input(conversation_id);
    if !pending || state.sub_agents.user_interrupted(conversation_id) {
        return Ok(());
    }
    let mut conversation = crate::bots::load_conversation_for_turn(app, conversation_id).await?;
    if state.sub_agents.user_interrupted(conversation_id) {
        return Ok(());
    }
    complete_assistant_reply(
        app,
        &state,
        &mut conversation,
        None,
        None,
        &[],
        None,
        crate::chat::agent::AgentRunEntry::Send,
        None,
        Default::default(),
    )
    .await
    .map(|_| ())
}

struct MainRecovery<'a> {
    user: &'a ChatMessage,
    checkpoint: &'a ChatMessage,
    child_calls: Vec<(String, String)>,
}

fn main_recovery(conversation: &Conversation) -> Option<MainRecovery<'_>> {
    if conversation.agent_runtime.kind != crate::chat::types::AgentRuntimeKind::Builtin {
        return None;
    }
    let user_index = conversation
        .messages
        .iter()
        .rposition(|message| message.role == "user")?;
    let user = &conversation.messages[user_index];
    let handed_off = conversation.agent_handoffs.last().is_some_and(|handoff| {
        conversation.messages[user_index..]
            .iter()
            .any(|m| m.id == handoff.after_message_id)
    });
    if handed_off
        || user.group_id.is_some()
        || user_index < super::context::context_replay_start_index(conversation)
    {
        return None;
    }
    let main_answers = || {
        conversation.messages[user_index + 1..]
            .iter()
            .filter(|message| {
                message.role == "assistant"
                    && !message.id.starts_with("subagent-result-")
                    && message.irc_message.is_none()
            })
    };
    let checkpoint = main_answers().last()?;
    if checkpoint.group_id.is_some()
        || !matches!(
            checkpoint.stream_outcome.as_deref(),
            Some("interrupted" | "completed")
        )
    {
        return None;
    }
    let child_calls = main_answers()
        .filter(|message| {
            message.group_id.is_none()
                && matches!(
                    message.stream_outcome.as_deref(),
                    Some("interrupted" | "completed")
                )
        })
        .flat_map(|message| &message.tool_calls)
        .filter(|call| is_accepted_task_record(call))
        .filter_map(|call| Some((call.trace_id.as_ref()?.clone(), call.id.clone())))
        .collect();
    Some(MainRecovery {
        user,
        checkpoint,
        child_calls,
    })
}

fn is_accepted_task_record(call: &ToolCallRecord) -> bool {
    if call.source != "native"
        || !matches!(call.name.as_str(), "task" | "native__task")
        || call.id.is_empty()
    {
        return false;
    }
    match call.status {
        ToolCallStatus::Success => true,
        ToolCallStatus::Error => call.structured_content.as_ref().is_some_and(|receipt| {
            receipt["async"]["state"] == "running"
                && receipt["agents"].as_array().is_some_and(|agents| {
                    agents
                        .iter()
                        .any(|agent| agent["jobId"].as_str().is_some_and(|id| !id.is_empty()))
                })
        }),
        _ => false,
    }
}

fn resumable_checkpoint(conversation: &Conversation, draft: &ChatMessage) -> bool {
    if draft.stream_outcome.as_deref() != Some("interrupted")
        || draft.tool_calls.iter().any(|call| {
            matches!(
                call.status,
                ToolCallStatus::Pending | ToolCallStatus::Running
            )
        })
    {
        return false;
    }
    if let Some(state) = &conversation.builtin_history {
        let Some(range) = state.bindings.get(&draft.id).copied().flatten() else {
            return false;
        };
        let path = state.snapshot.history().active_path();
        return path.iter().any(|entry| entry.id == range.first)
            && path.iter().any(|entry| entry.id == range.last);
    }
    let fallback;
    let messages = if draft.model_messages.is_empty() {
        fallback =
            crate::chat::model::model_messages_from_openai_messages(draft.api_messages.clone());
        &fallback
    } else {
        &draft.model_messages
    };
    !messages.is_empty()
        && matches!(
            crate::chat::model::paired_model_messages(messages),
            std::borrow::Cow::Borrowed(_)
        )
}

async fn register_recovered_children(
    app: &AppHandle,
    conversation_id: &str,
    calls: &[(String, String)],
    epoch: u64,
) -> Vec<String> {
    match crate::chat::sub_agent::lifecycle::restore_interrupted(app, conversation_id, calls, epoch)
        .await
    {
        Ok(jobs) => jobs,
        Err(error) => {
            eprintln!("Cannot restore subagent jobs for {conversation_id}: {error}");
            Vec::new()
        }
    }
}

fn prepared_user_fact(
    content: &str,
    attachments: &[Attachment],
) -> crate::chat::agent::history::RuntimeMessage {
    let mut fact = crate::chat::agent::history::RuntimeMessage::text(
        crate::chat::model::ModelRole::User,
        content,
    );
    let parts = &mut fact.model_message_mut().expect("User message").content;
    for attachment in attachments {
        if attachment.attachment_type == "image" {
            parts.push(crate::chat::model::MessagePart::Image {
                mime_type: crate::chat::vision::image_mime_for_path(std::path::Path::new(
                    &attachment.name,
                ))
                .to_string(),
                data: String::new(),
                path: Some(attachment.path.clone()),
                detail: None,
            });
        } else if let Some(mime) = crate::chat::video::mime_for_name(&attachment.name) {
            parts.push(crate::chat::model::MessagePart::Video {
                mime_type: mime.to_string(),
                data: String::new(),
                path: Some(attachment.path.clone()),
            });
        }
    }
    fact
}

#[cfg(test)]
mod recovery_tests {
    use super::*;
    use serde_json::{json, Value};

    #[test]
    fn prepared_media_keeps_typed_attachment_references_and_enriched_input() {
        let attachments: Vec<Attachment> = serde_json::from_value(json!([
            {"id":"image", "type":"image", "name":"photo.jpeg", "path":"att-photo.jpeg"},
            {"id":"video", "type":"video", "name":"clip.mp4", "path":"att-clip.mp4"}
        ]))
        .unwrap();
        let fact = prepared_user_fact("question plus inline document", &attachments);
        let model = fact.model_message().unwrap();
        assert_eq!(model.role, crate::chat::model::ModelRole::User);
        assert!(
            matches!(&model.content[0], crate::chat::model::MessagePart::Text { text } if text == "question plus inline document")
        );
        assert!(
            matches!(&model.content[1], crate::chat::model::MessagePart::Image { mime_type, data, path, .. } if mime_type == "image/jpeg" && data.is_empty() && path.as_deref() == Some("att-photo.jpeg"))
        );
        assert!(
            matches!(&model.content[2], crate::chat::model::MessagePart::Video { data, path, .. } if data.is_empty() && path.as_deref() == Some("att-clip.mp4"))
        );
    }

    fn checkpoint(id: &str, run: &str, outcome: &str) -> Value {
        json!({
            "id": id, "role": "assistant", "content": "", "timestamp": 2, "stream_outcome": outcome,
            "tool_calls": [{"id": "dispatch", "name": "task", "source": "native", "trace_id": run, "status": "success"}],
            "api_messages": [
                {"role": "assistant", "tool_calls": [{"id": "dispatch", "type": "function",
                    "function": {"name": "task", "arguments": "{}"}}]},
                {"role": "tool", "tool_call_id": "dispatch", "content": "Accepted job"}
            ]
        })
    }

    fn conversation(messages: Vec<Value>) -> Conversation {
        serde_json::from_value(json!({
            "id": "conv", "title": "Title", "provider_id": "provider", "model": "model",
            "created_at": 1, "updated_at": 2, "messages": messages,
        }))
        .unwrap()
    }

    fn user(id: &str) -> Value {
        json!({"id": id, "role": "user", "content": "Analyze", "timestamp": 1})
    }

    #[test]
    fn turn_model_uses_the_retained_user_turn_after_reload_and_regenerate() {
        let mut chat = conversation(vec![user("first"), user("second"), user("third")]);
        let settings = crate::settings::Settings::default();
        chat.agent_runtime.kind = crate::chat::types::AgentRuntimeKind::External;
        chat.agent_runtime.external_agent_id = Some("claude".into());
        chat.agent_runtime.external_model = Some("claude-opus-5-5".into());
        chat.agent_runtime.external_reasoning = Some("high".into());
        super::record_turn_model(&mut chat, 0, &settings);
        super::record_turn_model(&mut chat, 1, &settings);
        assert!(chat.messages[1]
            .turn_model
            .as_ref()
            .unwrap()
            .previous
            .is_none());
        chat.agent_runtime.external_model = Some("claude-sonnet-5-5".into());
        chat.agent_runtime.external_reasoning = Some("medium".into());
        super::record_turn_model(&mut chat, 2, &settings);
        let mut reopened: Conversation =
            serde_json::from_slice(&serde_json::to_vec(&chat).unwrap()).unwrap();
        let turn = reopened.messages[2].turn_model.as_ref().unwrap();
        assert_eq!(
            turn.previous.as_ref().unwrap().model_name.as_deref(),
            Some("Opus 5.5")
        );
        assert_eq!(turn.current.model_name.as_deref(), Some("Sonnet 5.5"));
        assert_eq!(turn.current.effort.as_deref(), Some("medium"));
        reopened.messages.truncate(2);
        super::record_turn_model(&mut reopened, 1, &settings);
        assert_eq!(reopened.messages[1].turn_model, chat.messages[2].turn_model);
    }

    #[test]
    fn scheduled_builtin_selection_is_scoped_to_one_turn() {
        use crate::chat::agent::loop_::tests::test_provider;
        use crate::settings::Settings;

        let mut chat = conversation(vec![user("scheduled"), user("interactive")]);
        chat.provider_id = "interactive".into();
        chat.model = "gpt-5".into();
        chat.thinking_level = Some("high".into());
        let mut normal = test_provider("http://127.0.0.1:8001/v1");
        normal.id = "interactive".into();
        let mut routine = test_provider("http://127.0.0.1:8002/v1");
        routine.id = "routine".into();
        let settings = Settings {
            providers: vec![normal, routine],
            ..Settings::default()
        };
        let options = super::ReplyOptions {
            provider_id: Some("routine"),
            model: Some("gpt-5-mini"),
            thinking_level: Some("low"),
            ..Default::default()
        };

        crate::chat::commands::turn_model::record_turn_model_with_options(
            &mut chat, 0, &settings, options,
        );
        super::record_turn_model(&mut chat, 1, &settings);
        let scheduled = &chat.messages[0].turn_model.as_ref().unwrap().current;
        assert_eq!(scheduled.provider, "routine");
        assert_eq!(scheduled.model.as_deref(), Some("gpt-5-mini"));
        assert_eq!(scheduled.effort.as_deref(), Some("low"));
        let interactive = &chat.messages[1].turn_model.as_ref().unwrap().current;
        assert_eq!(interactive.provider, "interactive");
        assert_eq!(interactive.model.as_deref(), Some("gpt-5"));
        assert_eq!(interactive.effort.as_deref(), Some("high"));
        assert_eq!(chat.provider_id, "interactive");
        assert_eq!(chat.model, "gpt-5");
        assert_eq!(chat.thinking_level.as_deref(), Some("high"));
    }

    #[test]
    fn latest_parent_checkpoint_survives_background_reports_but_not_a_newer_turn() {
        let mut conversation = conversation(vec![
            user("old-user"),
            checkpoint("old-answer", "old-run", "completed"),
            user("current-user"),
            checkpoint("draft", "current-run", "interrupted"),
            json!({"id": "subagent-result-job", "role": "assistant", "content": "Result", "timestamp": 3}),
        ]);
        let recovery = main_recovery(&conversation).unwrap();
        assert_eq!(recovery.user.id, "current-user");
        assert_eq!(recovery.checkpoint.id, "draft");
        assert_eq!(
            recovery.child_calls,
            vec![("current-run".to_string(), "dispatch".to_string())]
        );
        assert!(resumable_checkpoint(&conversation, recovery.checkpoint));

        conversation
            .messages
            .push(serde_json::from_value(user("new-user")).unwrap());
        assert!(main_recovery(&conversation).is_none());
    }

    #[test]
    fn recovery_keeps_background_jobs_from_a_mixed_task_error() {
        let mut draft = checkpoint("draft", "current-run", "interrupted");
        draft["tool_calls"] = json!([
            {"id":"mixed","name":"task","source":"native","trace_id":"current-run","status":"error",
                "structured_content":{
                    "agents":[{"agentId":"Inline","jobId":"inline-job"},{"agentId":"Background","jobId":"background-job"}],
                    "results":[{"id":"inline-job","status":"failed"}],
                    "async":{"state":"running"}
                }},
            {"id":"rejected","name":"task","source":"native","trace_id":"current-run","status":"error",
                "error":"unknown agent"},
            {"id":"inline-only","name":"task","source":"native","trace_id":"current-run","status":"error",
                "structured_content":{
                    "agents":[{"agentId":"Inline","jobId":"inline-job"}],
                    "results":[{"id":"inline-job","status":"failed"}],
                    "async":{"state":"failed"}
                }}
        ]);
        let conversation = conversation(vec![user("current-user"), draft]);
        let recovery = main_recovery(&conversation).unwrap();
        assert_eq!(
            recovery.child_calls,
            vec![("current-run".into(), "mixed".into())]
        );
    }

    #[test]
    fn only_paired_checkpoint_without_pending_tool_effects_can_continue() {
        let mut draft: ChatMessage =
            serde_json::from_value(checkpoint("draft", "run", "interrupted")).unwrap();
        let source = conversation(vec![user("user")]);
        assert!(resumable_checkpoint(&source, &draft));
        draft.tool_calls[0].status = ToolCallStatus::Running;
        assert!(!resumable_checkpoint(&source, &draft));
        draft.tool_calls[0].status = ToolCallStatus::Success;
        draft.api_messages.pop();
        assert!(!resumable_checkpoint(&source, &draft));

        let stopped = conversation(vec![
            user("user"),
            checkpoint("stopped", "run", "cancelled"),
        ]);
        assert!(main_recovery(&stopped).is_none());
    }

    #[test]
    fn canonical_checkpoint_uses_its_selected_binding_after_ui_transcripts_are_removed() {
        let mut source = conversation(vec![
            user("user"),
            checkpoint("draft", "run", "interrupted"),
        ]);
        crate::chat::session_history::ensure_migrated(&mut source).unwrap();
        assert!(source.messages[1].model_messages.is_empty());
        assert!(source.messages[1].api_messages.is_empty());
        assert!(resumable_checkpoint(&source, &source.messages[1]));
        source
            .builtin_history
            .as_mut()
            .unwrap()
            .bindings
            .remove("draft");
        assert!(!resumable_checkpoint(&source, &source.messages[1]));
    }
}

#[cfg(test)]
mod automation_send_tests {
    use super::*;
    use serde_json::json;

    #[tokio::test]
    async fn queue_claim_runs_after_busy_reply_and_uses_current_head() {
        let state = crate::state::test_app_state();
        let conversation_id = "queued-thread";
        let busy = ChatSendReservation::try_acquire(&state, conversation_id).unwrap();
        let head = std::sync::Mutex::new(("first".to_string(), "old head".to_string()));
        let waiting = claim_automation_message_when_idle(&state, conversation_id, |_| {
            Ok(Some(head.lock().unwrap().clone()))
        });
        tokio::pin!(waiting);
        assert!(futures::poll!(waiting.as_mut()).is_pending());
        *head.lock().unwrap() = ("second".to_string(), "edited head".to_string());
        drop(busy);
        let (reservation, id, text) = waiting.await.unwrap().unwrap();
        assert_eq!((id.as_str(), text.as_str()), ("second", "edited head"));
        assert!(ChatSendReservation::try_acquire(&state, conversation_id).is_none());
        drop(reservation);
        assert!(ChatSendReservation::try_acquire(&state, conversation_id).is_some());
    }

    #[test]
    fn only_checked_direct_delivery_can_reuse_its_saved_tail_input() {
        let id = "msg_dm_f4cf611a-f1fd-4292-b7c0-4373f6ee3493";
        let mut messages: Vec<ChatMessage> = serde_json::from_value(json!([{
            "id": id, "role": "user", "content": "private mail", "timestamp": 1,
            "botDirectMessage": { "messageId": id }
        }]))
        .unwrap();
        assert!(reuse_saved_input(&messages, id, true).unwrap());
        assert!(reuse_saved_input(&messages, id, false).is_err());
        assert!(!reuse_saved_input(&messages, "another-id", true).unwrap());
        messages.push(
            serde_json::from_value(json!({
                "id": "later", "role": "user", "content": "later input", "timestamp": 2
            }))
            .unwrap(),
        );
        assert!(reuse_saved_input(&messages, id, true).is_err());
        assert!(reuse_saved_input(&messages, "later", true).is_err());
    }

    #[test]
    fn automation_cannot_trigger_slash_commands_or_plan_approval() {
        for text in [
            "  ",
            "   /goal finish",
            "请启动/goal 新任务",
            "Please use /review before finishing",
            " / ",
            "开始执行",
            "  按计划执行\n",
            "执行计划",
            "按这条计划开始执行。",
        ] {
            assert!(validate_automation_prompt(text).is_err(), "{text}");
        }
        for text in [
            "Please continue the review",
            "请解释 `/goal` 的用途",
            "Read C:/repo/plan.md",
            "你可以解释为什么有人会说“开始执行”吗？",
        ] {
            assert!(validate_automation_prompt(text).is_ok(), "{text}");
        }
    }

    #[test]
    fn no_change_must_be_the_entire_completed_text() {
        for marker in [
            "NO_CHANGE",
            "  NO_CHANGE\n",
            "`NO_CHANGE`",
            "```\nNO_CHANGE\n```",
        ] {
            assert!(super::is_no_change(marker), "{marker:?}");
        }
        for text in [
            "no_change",
            "There is NO_CHANGE",
            "NO_CHANGE\nNew detail",
            "NO_CHANGE\nNO_CHANGE",
            "NO_REPLY",
        ] {
            assert!(!super::is_no_change(text), "{text:?}");
        }
    }

    #[test]
    fn response_from_send_matches_user_id_and_excludes_background_reports() {
        let reply = json!({"conversation": {
            "messages": [
                {"id": "manual", "role": "user", "content": "same question"},
                {"id": "old", "role": "assistant", "content": "prior answer"},
                {"id": "target", "role": "user", "content": "same question"},
                {"id": "subagent-result-job", "role": "assistant", "content": "background job"},
                {"id": "irc", "role": "assistant", "content": "background message", "irc_message": {}},
                {"id": "other-arm", "role": "assistant", "content": "different group", "group_id": "other"},
                {"id": "answer", "role": "assistant", "content": " the exact answer\n", "stream_outcome": "completed"},
                {"id": "later", "role": "user", "content": "same question"},
                {"id": "next", "role": "assistant", "content": "later answer"}
            ]
        }});
        assert!(matches!(
            automation_turn_outcome(&reply, "target").unwrap(),
            AutomationTurnOutcome::Completed(text) if text == " the exact answer\n"
        ));
        assert!(automation_turn_outcome(&reply, "unknown").is_err());
    }

    #[test]
    fn cancelled_turn_does_not_return_partial_text_and_fan_out_uses_selected_result() {
        let reply = json!({"conversation": {
            "group_selections": {"g": "picked"},
            "messages": [
                {"id": "grouped", "role": "user", "group_id": "g"},
                {"id": "degraded", "role": "assistant", "group_id": "g", "content": "degraded", "degraded": {}},
                {"id": "first", "role": "assistant", "group_id": "g", "content": "first"},
                {"id": "picked", "role": "assistant", "group_id": "g", "content": "picked"},
                {"id": "stopped", "role": "user"},
                {"id": "partial", "role": "assistant", "content": "partial", "stream_outcome": "cancelled"},
                {"id": "next", "role": "user"},
                {"id": "next-answer", "role": "assistant", "content": "next"}
            ]
        }});
        assert!(matches!(
            automation_turn_outcome(&reply, "grouped").unwrap(),
            AutomationTurnOutcome::Completed(text) if text == "picked"
        ));
        assert!(matches!(
            automation_turn_outcome(&reply, "stopped").unwrap(),
            AutomationTurnOutcome::Interrupted
        ));
    }
}

fn reuse_saved_input(
    messages: &[ChatMessage],
    id: &str,
    direct_input: bool,
) -> Result<bool, String> {
    if direct_input
        && messages
            .last()
            .and_then(crate::bots::direct::saved_input_id)
            == Some(id)
    {
        return Ok(true);
    }
    if messages.iter().any(|message| message.id == id) {
        return Err("User message already exists".into());
    }
    Ok(false)
}

/// The send transaction; the caller already holds the conversation's send reservation.
#[allow(clippy::too_many_arguments)]
async fn send_reserved(
    app: AppHandle,
    state: State<'_, AppState>,
    conversation_id: String,
    content: String,
    attachments: Vec<String>,
    text_attachments: Option<Vec<TextAttachmentInput>>,
    active_skill_id: Option<String>,
    plan_message_id: Option<String>,
    user_message_id: Option<String>,
    delegation_task_id: Option<String>,
    bot_direct_reply_to: Option<String>,
    interruption_epoch: u64,
    on_user_message_saved: Option<&(dyn Fn() + Send + Sync)>,
    check_target: Option<SendTargetCheck<'_>>,
    options: ReplyOptions<'_>,
) -> Result<serde_json::Value, String> {
    #[cfg(all(debug_assertions, target_os = "windows"))]
    crate::chat::probe::log_stack("send_reserved entered");
    crate::chat::draft_journal::ensure_run_can_start(&app, &conversation_id)?;
    let user_message_id = match user_message_id {
        Some(id)
            if id
                .strip_prefix("msg_")
                .is_some_and(|value| Uuid::parse_str(value).is_ok()) =>
        {
            id
        }
        Some(id)
            if check_target.is_some()
                && [crate::bots::direct::PREFIX, "msg_peer_"]
                    .iter()
                    .any(|prefix| {
                        id.strip_prefix(prefix)
                            .is_some_and(|uuid| Uuid::parse_str(uuid).is_ok())
                    }) =>
        {
            id
        }
        Some(_) => return Err("Invalid user message id".into()),
        None => format!("msg_{}", Uuid::new_v4()),
    };
    // 内存文本附件（粘贴长文本虚拟 txt）：前端总传；缺省为空数组以兼容旧调用。
    let mut text_attachments = text_attachments.unwrap_or_default();

    let mut conversation = crate::bots::load_conversation_for_turn(&app, &conversation_id).await?;
    if let Some(moved) = crate::peer_handoff::thread_moved_to_in_app(&app, &conversation_id) {
        return Err(format!(
            "This conversation moved to {} ({}) and is now read-only on this machine.",
            moved.moved_to_label, moved.moved_to_thread_id
        ));
    }
    let direct_input =
        check_target.is_some() && user_message_id.starts_with(crate::bots::direct::PREFIX);
    let is_direct_retry =
        reuse_saved_input(&conversation.messages, &user_message_id, direct_input)?;

    if let Some(id) = bot_direct_reply_to.as_deref() {
        if content.trim().is_empty() {
            return Err("请填写对该往来的指示".into());
        }
        let bot = conversation
            .bot_id
            .as_deref()
            .ok_or("只有参与私聊的 Bot 话题可以引用消息")?;
        crate::bots::routing::validate_binding(&conversation, bot)?;
        crate::bots::service(&app)
            .store
            .direct_check_quote(id, bot, &conversation_id)?;
    }
    let recovery = (on_user_message_saved.is_none()
        && !state.sub_agents.user_interrupted(&conversation_id))
    .then(|| main_recovery(&conversation))
    .flatten()
    .filter(|scope| {
        // A Stop accepted just before process exit still fences this saved user turn.
        crate::chat::draft_journal::stop_fences_user_turn(&app, &conversation_id, &scope.user.id)
            .is_ok_and(|stopped| !stopped)
    })
    .filter(|_| {
        let settings = state.settings_read();
        !conversation.model.trim().is_empty()
            && settings
                .get_provider(&conversation.provider_id)
                .is_some_and(|provider| {
                    provider.authentication_ready()
                        && !crate::chat::model_metadata::model_can_generate_images_directly(
                            provider,
                            &conversation.model,
                        )
                })
    });
    let continue_requested = (content.trim() == "继续"
        || content.trim().eq_ignore_ascii_case("continue"))
        && attachments.is_empty()
        && text_attachments.is_empty()
        && active_skill_id.is_none()
        && plan_message_id.is_none()
        && bot_direct_reply_to.is_none();
    if let Some(scope) = recovery.as_ref().filter(|scope| {
        continue_requested
            && scope.user.attachments.is_empty()
            && resumable_checkpoint(&conversation, scope.checkpoint)
    }) {
        let outcome = if state
            .sub_agents
            .resume_user_turn(&conversation_id, interruption_epoch)
        {
            let restored = register_recovered_children(
                &app,
                &conversation_id,
                &scope.child_calls,
                interruption_epoch,
            )
            .await;
            complete_assistant_reply(
                &app,
                &state,
                &mut conversation,
                None,
                None,
                &[],
                None,
                crate::chat::agent::AgentRunEntry::Send,
                Some(&restored),
                Default::default(),
            )
            .await
        } else {
            Ok(None)
        };
        strip_transcripts_for_frontend(&mut conversation);
        return Ok(match outcome {
            Ok(_) => serde_json::json!({ "success": true, "conversation": conversation }),
            Err(error) if error == "cancelled" => {
                serde_json::json!({ "success": true, "conversation": conversation })
            }
            Err(error) => {
                serde_json::json!({ "success": false, "conversation": conversation, "error": error })
            }
        });
    }
    let idle_parent_calls = recovery
        .filter(|scope| scope.checkpoint.stream_outcome.as_deref() == Some("completed"))
        .map(|scope| scope.child_calls);
    if let Some(calls) = idle_parent_calls.as_ref().filter(|_| continue_requested) {
        let restored =
            register_recovered_children(&app, &conversation_id, calls, interruption_epoch).await;
        if !restored.is_empty() {
            strip_transcripts_for_frontend(&mut conversation);
            return Ok(serde_json::json!({ "success": true, "conversation": conversation }));
        }
    }

    let plan_message_id = plan_message_id.or_else(|| {
        (conversation.agent_plan_state.document.is_some() && is_plan_approval(&content))
            .then(String::new)
    });
    let selected_plan = if let Some(id) = plan_message_id.as_deref() {
        let snapshot = crate::chat::plan_document::prepare_execution(&app, &mut conversation, id)?;
        text_attachments.push(TextAttachmentInput {
            name: "执行计划.md".into(),
            content: snapshot,
        });
        Some(conversation.agent_plan_state.clone())
    } else {
        None
    };

    let goal_started = match builtin_goal_command(conversation.agent_runtime.kind, &content) {
        Some(BuiltinGoalCommand::Start(objective)) => Some(objective),
        Some(BuiltinGoalCommand::Empty) => {
            strip_transcripts_for_frontend(&mut conversation);
            return Ok(serde_json::json!({ "success": true, "conversation": conversation }));
        }
        None => None,
    };
    if goal_started.is_some()
        && conversation.goal_state.as_ref().is_some_and(|goal| {
            !matches!(
                goal.status,
                crate::chat::types::GoalStatus::Completed
                    | crate::chat::types::GoalStatus::Cancelled
            )
        })
    {
        return Err(
            "An unfinished Goal already exists. Use the Goal card's edit action to replace it."
                .into(),
        );
    }
    let resumed_waiting_goal = goal_started.is_none()
        && conversation
            .goal_state
            .as_ref()
            .is_some_and(|goal| matches!(goal.status, crate::chat::types::GoalStatus::Waiting));
    let waiting_goal_guard = resumed_waiting_goal.then(|| {
        let goal = conversation
            .goal_state
            .as_ref()
            .expect("waiting Goal was checked");
        (goal.id.clone(), goal.version)
    });

    // Keep the user's command and task verbatim. Skill instructions are resolved
    // in reply preparation, so send, retry and edit all use the same path.

    let queue = app.try_state::<crate::chat::orchestration_queue::OrchestrationQueue>();
    let mut context_transfer = None;
    if let Some(queue) = queue.as_ref() {
        if let Some(transfer) = queue
            .transfers(&conversation_id)
            .into_iter()
            .find(|t| t.target == conversation_id && t.delivered_to.is_none())
        {
            let name = transfer.filename();
            if let Some(previous) = conversation.messages.iter().find(|m| {
                m.attachments
                    .iter()
                    .any(|a| a.name == name && a.content.as_deref() == Some(&transfer.text))
            }) {
                queue.consume_transfer(&transfer.id, &previous.id)?;
            } else if transfer.target_scope
                == crate::chat::orchestration::credential_stamp(&app, &conversation)?
            {
                text_attachments.push(TextAttachmentInput {
                    name,
                    content: transfer.text.clone(),
                });
                context_transfer = Some(transfer);
            } else {
                queue.consume_transfer(&transfer.id, "scope_changed")?;
            }
        }
    }
    let mut message_attachments = save_message_attachments(&app, &conversation_id, attachments)?;
    // 虚拟文本附件（memory:// 标记、不落盘）：持久化附件记录（含正文，随对话消息保存，
    // 不生成独立磁盘文件），使回复完成后已发送消息的气泡仍能展示并可点击查看内容。
    for text_attachment in &text_attachments {
        message_attachments.push(Attachment {
            id: format!("att-mem-{}", Uuid::new_v4()),
            attachment_type: "file".to_string(),
            name: text_attachment.name.clone(),
            path: format!("memory://{}", Uuid::new_v4()),
            content: Some(text_attachment.content.clone()),
        });
    }
    let attachments_dir = if message_attachments.is_empty() {
        None
    } else {
        Some(conversation_attachments_dir(&app, &conversation_id)?)
    };
    let mut api_content =
        compose_user_content_for_api(&content, &message_attachments, attachments_dir.as_deref());
    // 内存文本附件（虚拟 txt）正文直接内联进 API 内容，不落盘、不持久化。
    if !text_attachments.is_empty() {
        api_content = compose_text_attachments_for_api(&api_content, &text_attachments);
    }
    let title_source = title_source_for_user_message(&content, &message_attachments);
    let last_user_image_paths =
        stored_image_paths_for_attachments(&app, &conversation_id, &message_attachments)?;

    // 多模型一问多答（任务 06-30）：从会话级 reply_models 解析本次要并行的「臂」。
    // 0/1 个有效臂 → 单模型现状路径（行为完全不变，防回归 AC5）。≥2 → fan-out。
    // 仅普通（Act）模式生效（R11）：plan 模式下不 fan-out。
    let reply_arms = if conversation.agent_runtime.is_external() || options.requires_single_reply()
    {
        Vec::new()
    } else {
        let settings = state.settings_read();
        resolve_reply_arms(&settings, &conversation.reply_models)?
    };
    let plan_mode = crate::chat::plan::is_plan_mode(&conversation.agent_plan_state);
    let fan_out = reply_arms.len() >= 2 && !plan_mode && selected_plan.is_none();
    // fan-out 时所有臂共享一个 group_id；用户消息也打上它，便于前端把这一问的 N 答聚成一组。
    let group_id = if fan_out {
        Some(format!("grp_{}", Uuid::new_v4()))
    } else {
        None
    };

    // 创建用户消息
    let user_message = ChatMessage {
        turn_model: None,
        turn_diff: None,
        delegation_task_id,
        bot_direct_reply_to: bot_direct_reply_to.clone(),
        bot_direct_message: if direct_input {
            Some(crate::bots::direct::incoming(
                &app,
                &conversation,
                &user_message_id,
                is_direct_retry,
            )?)
        } else {
            None
        },
        irc_message: None,
        id: user_message_id,
        role: "user".to_string(),
        content: content.clone(),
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
        group_id: group_id.clone(),
        provider_id: None,
        model: None,
        timestamp: chrono::Local::now().timestamp(),
        degraded: None,
    };

    let user_fact = prepared_user_fact(&api_content, &user_message.attachments);

    if !is_direct_retry {
        conversation.messages.push(user_message.clone());
    }
    conversation.updated_at = chrono::Local::now().timestamp();
    let provisional_title = {
        let candidate = generate_title(&title_source);
        if is_placeholder_title(&conversation.title)
            && !candidate.is_empty()
            && !is_placeholder_title(&candidate)
        {
            Some(candidate)
        } else {
            None
        }
    };
    let direct_admission =
        if user_message.bot_direct_message.is_some() || bot_direct_reply_to.is_some() {
            Some(crate::bots::direct::admission_lock(&app).await)
        } else {
            None
        };
    let saved = crate::chat::repository::repository(&app)
        .mutate(&app, &conversation_id, {
            let app = app.clone();
            let app_state = state.inner();
            let user_message = user_message.clone();
            let provisional_title = provisional_title.clone();
            let goal_started = goal_started.clone();
            let waiting_goal_guard = waiting_goal_guard.clone();
            let selected_plan = selected_plan.clone();
            let plan_message_id = plan_message_id.clone();
            let transfer_scope = context_transfer.as_ref().map(|t|t.target_scope.clone());
            move |latest| {
                if let Some(expected)=transfer_scope.as_deref() {
                    if crate::chat::orchestration::credential_stamp(&app,latest)? != expected {
                        return Err("The context transfer destination changed".into());
                    }
                }
                if let Some(check) = check_target {
                    check(latest)?;
                }
                if reuse_saved_input(&latest.messages, &user_message.id, direct_input)? != is_direct_retry {
                    return Err("接收话题的私聊输入已变更".into());
                }
                if direct_input {
                    crate::bots::direct::incoming(&app,latest,&user_message.id,is_direct_retry)?;
                }
                if let Some(quoted)=user_message.bot_direct_reply_to.as_deref() {
                    let bot=latest.bot_id.as_deref().ok_or("当前话题不属于 Bot")?;
                    crate::bots::routing::validate_binding(latest,bot)?;
                    crate::bots::service(&app).store.direct_check_quote(quoted,bot,&latest.id)?;
                }
                if is_direct_retry {
                    if !latest.agent_runtime.is_external() {
                        crate::chat::session_history::ensure_migrated(latest)?;
                        crate::chat::session_history::admit_pending_reports(latest)?;
                    }
                    if let Some(last) = latest.messages.last_mut() {
                        last.stream_outcome = None;
                        last.group_id = user_message.group_id.clone();
                    }
                    if !fan_out {
                        let index = latest.messages.len() - 1;
                        super::turn_model::record_turn_model_with_options(latest, index, &app_state.settings_read(), options);
                    }
                } else {
                    if latest.agent_runtime.is_external() {
                        crate::external_agents::session::handoff::check_before_user_append(&app, latest)?;
                    } else {
                        crate::chat::session_history::ensure_migrated(latest)?;
                        crate::chat::session_history::admit_pending_reports(latest)?;
                        crate::chat::session_history::admit_input(latest, &user_message.id, vec![user_fact])?;
                    }
                    latest.messages.push(user_message);
                    if !fan_out {
                        let index = latest.messages.len() - 1;
                        super::turn_model::record_turn_model_with_options(latest, index, &app_state.settings_read(), options);
                    }
                }
                // 往归档对话里继续发 = 重新启用。否则侧栏排除归档后，乐观行一剪这条就消失。
                latest.archived = false;
                if let Some(plan) = selected_plan {
                    if let Some(message) = latest.messages.iter_mut().find(|m| Some(m.id.as_str()) == plan_message_id.as_deref()) {
                        message.agent_plan = Some(plan.clone());
                    }
                    latest.agent_plan_state = plan;
                }
                if let Some(objective) = goal_started.as_deref() {
                    if latest.goal_state.as_ref().is_some_and(|goal| {
                        !matches!(goal.status, crate::chat::types::GoalStatus::Completed | crate::chat::types::GoalStatus::Cancelled)
                    }) {
                        return Err("An unfinished Goal already exists. Use the Goal card's edit action to replace it.".into());
                    }
                    crate::chat::goal::start(latest, objective)?;
                } else if let Some((goal_id, goal_version)) = waiting_goal_guard.as_ref() {
                    let goal = latest.goal_state.as_mut().ok_or("The waiting Goal no longer exists")?;
                    if goal.id != *goal_id || goal.version != *goal_version || goal.status != crate::chat::types::GoalStatus::Waiting {
                        return Err("The Goal changed before the user reply was saved; retry the message".into());
                    }
                    goal.version += 1;
                    goal.status = crate::chat::types::GoalStatus::Active;
                    goal.status_reason = None;
                    goal.active_run_id = None;
                    goal.updated_at = chrono::Local::now().timestamp();
                }
                if let Some(title) = provisional_title {
                    if is_placeholder_title(&latest.title) {
                        latest.title = title;
                    }
                }
                Ok(())
            }
        })
        .await;
    let warning = match saved {
        Ok(saved) => {
            conversation = saved;
            None
        }
        Err(error @ crate::chat::repository::ConversationRepositoryError::Committed { .. }) => {
            let (saved, warning) = crate::chat::repository::recover_committed(&app, error).await?;
            conversation = saved;
            Some(warning)
        }
        Err(error) => return Err(crate::chat::repository::repository_error(error)),
    };
    if let (Some(id), Some(bot)) = (
        bot_direct_reply_to.as_deref(),
        conversation.bot_id.as_deref(),
    ) {
        crate::bots::service(&app)
            .store
            .direct_reset(id, bot, &conversation_id)?;
    }
    if user_message.bot_direct_message.is_some() {
        crate::bots::direct::input_saved(&app, &user_message.id);
    }
    drop(direct_admission);
    if let (Some(queue), Some(transfer)) = (queue, context_transfer) {
        if let Err(error) = queue.consume_transfer(&transfer.id, &user_message.id) {
            eprintln!(
                "Cannot acknowledge context transfer {}: {error}",
                transfer.id
            );
        }
    }
    if let Some(message) = conversation.messages.last().filter(|m| {
        m.turn_model
            .as_ref()
            .is_some_and(|turn| turn.previous.is_some())
    }) {
        emit_turn_model(&app, &conversation, message);
    }
    let resumed = state
        .sub_agents
        .resume_user_turn(&conversation_id, interruption_epoch);
    if goal_started.is_some() || resumed_waiting_goal {
        crate::chat::goal::emit_goal_state(&app, &conversation);
    }
    if let Some(on_user_message_saved) = on_user_message_saved {
        on_user_message_saved();
    }
    if !resumed {
        mark_unanswered_stop(&app, &mut conversation).await?;
        strip_transcripts_for_frontend(&mut conversation);
        return Ok(
            serde_json::json!({ "success": true, "conversation": conversation, "warning": warning }),
        );
    }
    // 首条用户消息落盘后立即并行生成标题（内置运行时与外部 CLI 共用），不等待首轮回复结束。
    super::title::maybe_schedule_initial_auto_title(
        app.clone(),
        state.settings_read().clone(),
        conversation.clone(),
        title_source.clone(),
    );
    #[cfg(all(debug_assertions, target_os = "windows"))]
    crate::chat::probe::log_stack("message saved; computing context");
    // Usage is a cache. A concurrent refresh/rename must not abort an
    // already persisted user message or overwrite a newer summary.
    let context_state = compute_context_state(&app, state.inner(), &conversation);
    conversation =
        persist_context_state_best_effort(&app, &conversation_id, conversation, context_state)
            .await?;
    emit_chat_context_state(
        &app,
        &conversation.id,
        conversation.revision,
        &conversation.context_state,
    );
    #[cfg(all(debug_assertions, target_os = "windows"))]
    crate::chat::probe::log_stack("context computed");
    let forced_skill_id = active_skill_id
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .map(str::to_string);

    if state.sub_agents.user_interrupted(&conversation_id) {
        mark_unanswered_stop(&app, &mut conversation).await?;
        strip_transcripts_for_frontend(&mut conversation);
        return Ok(
            serde_json::json!({ "success": true, "conversation": conversation, "warning": warning }),
        );
    }

    if let Some(calls) = idle_parent_calls {
        register_recovered_children(&app, &conversation_id, &calls, interruption_epoch).await;
    }
    if fan_out {
        let group_id = group_id.expect("fan_out implies group_id set");
        let fan_out_outcome = run_reply_fan_out(
            &app,
            &state,
            &mut conversation,
            &reply_arms,
            &group_id,
            Some(api_content.as_str()),
            &last_user_image_paths,
            forced_skill_id.as_deref(),
        )
        .await;
        if fan_out_outcome.as_ref().is_err_and(|e| e == "cancelled") {
            mark_unanswered_stop(&app, &mut conversation).await?;
        }
        strip_transcripts_for_frontend(&mut conversation);
        return match fan_out_outcome {
            Ok(()) => Ok(serde_json::json!({
                "success": true,
                "conversation": conversation, "warning": warning,
            })),
            // 全部臂都失败（非取消）才算硬失败；部分成功在 run_reply_fan_out 内已合并落盘并返回 Ok。
            Err(err) if err == "cancelled" => Ok(serde_json::json!({
                "success": true,
                "conversation": conversation, "warning": warning,
            })),
            Err(err) => Ok(serde_json::json!({
                "success": false,
                "conversation": conversation, "warning": warning,
                "error": err,
            })),
        };
    }
    #[cfg(all(debug_assertions, target_os = "windows"))]
    crate::chat::probe::log_stack("starting reply");
    let reply_outcome = complete_assistant_reply(
        &app,
        &state,
        &mut conversation,
        Some(title_source.as_str()),
        Some(api_content.as_str()),
        &last_user_image_paths,
        forced_skill_id.as_deref(),
        crate::chat::agent::AgentRunEntry::Send,
        None,
        options,
    )
    .await;
    // 剥离按臂做、且在各臂最后一次写盘之后。发送前超上下文那条提前返回的分支会先 rollback
    // 再持久化，若在 match 前统一剥，就会把剥光的对话写回磁盘、永久丢掉盘上转录。
    match reply_outcome {
        Ok(summary) => {
            strip_transcripts_for_frontend(&mut conversation);
            let mut response = serde_json::json!({
                "success": true,
                "conversation": conversation, "warning": warning,
            });
            if let Some(summary) = summary {
                response["replyError"] = summary.into();
            }
            Ok(response)
        }
        Err(err) if err == "cancelled" => {
            mark_unanswered_stop(&app, &mut conversation).await?;
            strip_transcripts_for_frontend(&mut conversation);
            Ok(serde_json::json!({
                "success": true,
                "conversation": conversation, "warning": warning,
            }))
        }
        Err(err) => {
            // 生成中途硬失败（403 / 空响应 等）发生在用户消息已落盘之后。**不要回滚**——
            // 把问题留在线程里，用户可一键重试而无需重打（与 chat_regenerate_message 的
            // 错误路径一致：那条路径报错时也保留用户消息）。盘上已是「用户消息、无 assistant」
            // 的干净状态（run_agent_loop 的 Err 在 push_assistant_message 之前冒泡），直接返回即可。
            strip_transcripts_for_frontend(&mut conversation);
            Ok(serde_json::json!({
                "success": false,
                "conversation": conversation, "warning": warning,
                "error": err,
            }))
        }
    }
}
