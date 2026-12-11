use std::{collections::HashMap, time::Duration};

use serde_json::Value;
use tauri::{AppHandle, Manager, State};
use tokio::time::timeout;

use crate::chat::agent::execute::truncate_chars;
use crate::chat::attachments::{compose_text_attachments_for_api, TextAttachmentInput};
use crate::chat::{AgentPlanState, ChatMessage, ChatMessageSegment, Conversation, ToolCallRecord};
use crate::external_agents::types::CapabilitySupport;
use crate::state::AppState;
use crate::utils::strip_control_chars;

use super::catalog::strip_transcripts_for_frontend;

/// 认领外部入口排队给 Chat 前端发送的消息；成功处理后必须逐条 ack。
#[tauri::command]
pub(crate) fn chat_take_external_sends(
    state: State<'_, AppState>,
    owner_id: String,
) -> Result<serde_json::Value, String> {
    let batch = state.chat_external_send_mailbox().claim_all(&owner_id);

    Ok(serde_json::json!({
        "success": true,
        "requests": batch.requests,
        "pendingLeased": batch.pending_leased,
    }))
}

#[tauri::command]
pub(crate) fn chat_ack_external_send(
    state: State<'_, AppState>,
    owner_id: String,
    request_id: String,
) -> Result<serde_json::Value, String> {
    Ok(serde_json::json!({
        "success": state.chat_external_send_mailbox().ack(&owner_id, &request_id),
    }))
}

#[tauri::command]
pub(crate) fn chat_renew_external_sends(
    state: State<'_, AppState>,
    owner_id: String,
) -> Result<serde_json::Value, String> {
    Ok(serde_json::json!({
        "success": true,
        "renewed": state.chat_external_send_mailbox().renew(&owner_id),
    }))
}

#[tauri::command]
pub(crate) fn chat_release_external_sends(
    state: State<'_, AppState>,
    owner_id: String,
) -> Result<serde_json::Value, String> {
    state.chat_external_send_mailbox().release(&owner_id);
    Ok(serde_json::json!({ "success": true }))
}

#[tauri::command]
pub(crate) async fn chat_set_agent_plan_mode(
    app: AppHandle,
    conversation_id: String,
    mode: String,
) -> Result<serde_json::Value, String> {
    let mode = crate::chat::plan::mode_from_str(&mode)?;
    let mut conversation = crate::chat::repository::repository(&app)
        .mutate(&app, &conversation_id, |conversation| {
            if mode != crate::chat::types::AgentPlanMode::Act {
                if let Some(goal) = conversation
                    .goal_state
                    .as_mut()
                    .filter(|g| crate::chat::goal::is_running(g.status))
                {
                    goal.version += 1;
                    goal.status = crate::chat::types::GoalStatus::Paused;
                    goal.status_reason = Some("Paused because the Agent mode changed".into());
                    goal.active_run_id = None;
                    goal.updated_at = chrono::Local::now().timestamp();
                }
            }
            conversation.agent_plan_state =
                crate::chat::plan::with_mode(&conversation.agent_plan_state, mode);
            Ok(())
        })
        .await
        .map_err(crate::chat::repository::repository_error)?;
    emit_chat_plan_state(
        &app,
        &conversation.id,
        conversation.revision,
        &conversation.agent_plan_state,
    );

    strip_transcripts_for_frontend(&mut conversation);
    Ok(serde_json::json!({
        "success": true,
        "conversation": conversation,
        "planState": conversation.agent_plan_state,
    }))
}

#[tauri::command]
pub(crate) async fn chat_execute_agent_plan(
    app: AppHandle,
    state: State<'_, AppState>,
    conversation_id: String,
    message_id: Option<String>,
) -> Result<serde_json::Value, String> {
    // Legacy command uses the same reserved send path as the document card.
    super::send::chat_send_message(
        app,
        state,
        conversation_id,
        "按这条计划开始执行。".into(),
        vec![],
        None,
        None,
        Some(message_id.unwrap_or_default()),
        None,
        None,
    )
    .await
}

#[derive(Default, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum UserStopScope {
    #[default]
    Generation,
    BackgroundWait,
}

#[derive(serde::Serialize)]
pub(crate) struct StopOutcome {
    pub(crate) warning: Option<String>,
}

/// 取消指定对话的生成，或停止等待仍在后台运行的任务。
#[tauri::command]
pub(crate) async fn chat_cancel_stream(
    app: AppHandle,
    conversation_id: String,
    scope: Option<UserStopScope>,
) -> Result<StopOutcome, String> {
    stop_generation(&app, &conversation_id, Some(scope.unwrap_or_default())).await
}

pub(super) fn cancel_user_generation<R>(
    state: &AppState,
    conversation_id: &str,
    scope: UserStopScope,
    persist_stop: impl FnOnce() -> R,
) -> R {
    state.sub_agents.interrupt_user_turn(conversation_id, || {
        match scope {
            UserStopScope::Generation => state.cancel_chat_generation(conversation_id),
            UserStopScope::BackgroundWait => {
                state.chat_runtime().cancel_conversation(conversation_id)
            }
        }
        persist_stop()
    })
}

pub(crate) async fn cancel_stream(
    app: &AppHandle,
    conversation_id: &str,
) -> Result<StopOutcome, String> {
    stop_generation(app, conversation_id, None).await
}

async fn stop_generation(
    app: &AppHandle,
    conversation_id: &str,
    scope: Option<UserStopScope>,
) -> Result<StopOutcome, String> {
    let app_for_stop = app.clone();
    let stopped_id = conversation_id.to_owned();
    let repository = crate::chat::repository::repository(app);
    let (goal, fence_result) = repository
        .with_conversation_storage(
            conversation_id,
            move || {
                // Capture the stopped Goal/turn while holding the same storage
                // lock used by Send, Goal Resume/Edit and conversation deletion.
                let path = crate::chat::storage::conversation_file_path(&app_for_stop, &stopped_id);
                let goal = path
                    .as_ref()
                    .map_err(Clone::clone)
                    .and_then(|path| crate::chat::storage::conversation_stop_goal(path))
                    .map(|goal| goal.filter(|goal| crate::chat::goal::is_running(goal.status)));
                let state = app_for_stop.state::<AppState>();
                let persist_fence = scope.is_some();
                let capture = || {
                    let fence = if persist_fence {
                        path.and_then(|path| write_stop_fence(&app_for_stop, &stopped_id, &path))
                    } else {
                        Ok(())
                    };
                    (goal, fence)
                };
                Ok(if let Some(scope) = scope {
                    cancel_user_generation(state.inner(), &stopped_id, scope, capture)
                } else {
                    state.cancel_chat_generation(&stopped_id);
                    capture()
                })
            },
            "stop conversation",
        )
        .await
        .map_err(crate::chat::repository::repository_error)?;

    let goal_result = match goal {
        Ok(Some(goal)) => pause_stopped_goal(app, conversation_id, &goal).await,
        Ok(None) => Ok(()),
        Err(error) => Err(error),
    };
    let warning = match (fence_result, goal_result) {
        (Ok(()), Ok(())) => None,
        (Err(fence), Ok(())) => Some(format!("Generation stopped. Its stop marker could not be saved. {fence}")),
        (Ok(()), Err(goal)) => Some(format!("Generation stopped. Goal state could not be published. {goal}")),
        (Err(fence), Err(goal)) => Some(format!("Generation stopped. Its stop marker and Goal state could not be published. {fence}\n{goal}")),
    };
    Ok(StopOutcome { warning })
}

/// A stop can win before a reply or its first token is written. Anchor that stop
/// on the question so it survives reload without inventing an assistant reply.
pub(super) async fn mark_unanswered_stop(
    app: &AppHandle,
    conversation: &mut Conversation,
) -> Result<(), String> {
    let Some(user) = super::messages::last_turn_user(&conversation.messages) else {
        return Ok(());
    };
    let user_id = &user.id;
    let saved = crate::chat::repository::repository(app)
        .mutate_if(app, &conversation.id, None, |latest| {
            Ok(record_unanswered_stop(&mut latest.messages, user_id))
        })
        .await
        .map_err(crate::chat::repository::repository_error)?;
    if let Some(saved) = saved {
        *conversation = saved;
    }
    Ok(())
}

fn record_unanswered_stop(messages: &mut [ChatMessage], user_id: &str) -> bool {
    let Some(index) = super::messages::last_turn_user_index(messages) else {
        return false;
    };
    let user = &mut messages[index];
    if user.id != user_id || user.stream_outcome.as_deref() == Some("cancelled") {
        return false;
    }
    user.stream_outcome = Some("cancelled".into());
    true
}

#[cfg(test)]
mod timeline_stop_tests {
    use super::*;

    #[test]
    fn only_an_unanswered_question_records_an_early_stop() {
        let message = |id: &str, role: &str| {
            serde_json::from_value(serde_json::json!({
                "id": id, "role": role, "content": "", "timestamp": 1
            }))
            .unwrap()
        };
        let mut messages = vec![message("first", "user"), message("next", "user")];
        assert!(!record_unanswered_stop(&mut messages, "first"));
        assert!(record_unanswered_stop(&mut messages, "next"));
        assert_eq!(messages[1].stream_outcome.as_deref(), Some("cancelled"));
        assert!(!record_unanswered_stop(&mut messages, "next"));
        messages.push(message("reply", "assistant"));
        messages[1].stream_outcome = None;
        assert!(!record_unanswered_stop(&mut messages, "next"));
        assert!(messages[1].stream_outcome.is_none());
    }
}

fn write_stop_fence(app: &AppHandle, id: &str, path: &std::path::Path) -> Result<(), String> {
    use crate::chat::storage;

    if storage::conversation_uses_external_runtime(path)? {
        return Ok(());
    }
    let conversation = storage::read_conversation_file(path, id)?;
    let user = conversation
        .messages
        .iter()
        .rev()
        .find(|message| message.role == "user");
    user.map_or(Ok(()), |message| {
        let path = crate::chat::draft_journal::stop_fence_path(app, id)?;
        storage::atomic_write(&path, &message.id, "conversation stop marker")
    })
}

async fn pause_stopped_goal(
    app: &AppHandle,
    conversation_id: &str,
    stopped_goal: &crate::chat::storage::RestartGoal,
) -> Result<(), String> {
    use crate::chat::repository::{
        recover_committed, repository, repository_error, ConversationRepositoryError,
    };

    match repository(app)
        .mutate_if(app, conversation_id, None, |conversation| {
            Ok(pause_matching_goal(conversation, stopped_goal))
        })
        .await
    {
        Ok(Some(conversation)) => crate::chat::goal::emit_goal_state(app, &conversation),
        Ok(None) => {}
        Err(error @ ConversationRepositoryError::Committed { .. }) => {
            let (conversation, warning) = recover_committed(app, error).await?;
            crate::chat::goal::emit_goal_state(app, &conversation);
            return Err(warning);
        }
        Err(error) => return Err(repository_error(error)),
    }
    Ok(())
}

fn pause_matching_goal(
    conversation: &mut crate::chat::Conversation,
    stopped_goal: &crate::chat::storage::RestartGoal,
) -> bool {
    let Some(goal) = conversation.goal_state.as_mut().filter(|goal| {
        goal.id == stopped_goal.id
            && goal.version == stopped_goal.version
            && crate::chat::goal::is_running(goal.status)
    }) else {
        return false;
    };
    goal.version += 1;
    goal.status = crate::chat::types::GoalStatus::Paused;
    goal.status_reason = Some("Paused by user".into());
    goal.active_run_id = None;
    goal.updated_at = chrono::Local::now().timestamp();
    true
}

#[cfg(test)]
#[test]
fn delayed_stop_only_pauses_the_goal_version_it_captured() {
    let mut conversation: crate::chat::Conversation = serde_json::from_value(serde_json::json!({
        "id": "conv_stop", "title": "Stop", "provider_id": "provider", "model": "model",
        "created_at": 1, "updated_at": 1, "messages": [],
    }))
    .unwrap();
    assert!(conversation.goal_state.is_none());
    let goal = crate::chat::goal::start(&mut conversation, "Check the run").unwrap();
    let mut stopped = crate::chat::storage::RestartGoal {
        id: goal.id,
        version: goal.version,
        status: goal.status,
    };
    // A Resume/Edit that wins the next storage slot advances this version.
    conversation.goal_state.as_mut().unwrap().version += 1;
    assert!(!pause_matching_goal(&mut conversation, &stopped));
    assert_eq!(
        conversation.goal_state.as_ref().unwrap().status,
        crate::chat::GoalStatus::Active
    );

    stopped.version += 1;
    assert!(pause_matching_goal(&mut conversation, &stopped));
    assert_eq!(
        conversation.goal_state.as_ref().unwrap().status,
        crate::chat::GoalStatus::Paused
    );
    assert!(!pause_matching_goal(&mut conversation, &stopped));
}

/// 响应敏感工具调用确认。`always=true` 时额外把「本对话内该工具不再询问」落进
/// `chat_tool_always_allow`——决策通道本身仍是 bool，三态只存在于这一层。
#[tauri::command]
pub(crate) fn chat_confirm_tool_call<R: tauri::Runtime>(
    app: AppHandle<R>,
    state: State<AppState>,
    interaction_id: String,
    approved: bool,
    always: Option<bool>,
    // 计划批准（`ExitPlanMode`）三选一里用户选的那一档，决定批准后把 CLI 切到哪个权限
    // 模式。普通审批不传。
    permission_mode: Option<String>,
) -> Result<(), String> {
    if state.chat_interactions().respond_tool_approval(
        &interaction_id,
        crate::chat::interaction_state::ToolApprovalOutcome {
            approved,
            permission_mode: permission_mode
                .map(|mode| mode.trim().to_string())
                .filter(|mode| !mode.is_empty()),
            always: false,
        },
        always.unwrap_or(false),
    ) {
        crate::chat::protocol::withdraw_tool_approval(&app, &interaction_id);
        return Ok(());
    }
    Err("这条审批已经失效".to_string())
}

/// 返回开发者「请求调试」缓冲快照（最新在前）。仅内存，未开启开关时通常为空。
#[tauri::command]
pub(crate) fn get_request_debug_records(
    state: State<AppState>,
) -> Vec<crate::chat::request_debug::RequestDebugRecord> {
    crate::chat::request_debug::snapshot(&state)
}

/// 清空开发者「请求调试」缓冲。
#[tauri::command]
pub(crate) fn clear_request_debug_records(state: State<AppState>) {
    crate::chat::request_debug::clear(&state);
}

/// Background tasks 面板的统一列表：内置 `run_command background:true` 作业 +
/// 外部 CLI（claude）自报的后台任务（后台 Bash / 后台子代理）。Running 与终态都返回，
/// 前端分 Running / Finished 两段渲染；`startedAtMs` 供排序，`elapsedSecs` 只对
/// running 有意义（终态不显示时长，Desktop 面板同款语义）。
///
/// **按对话隔离**：面板挂在会话视图里，只展示当前对话自己的任务（换对话/新建对话
/// 不能看到别人的）。`conversation_id` 为 `None` 时不过滤（诊断用）；内置作业里
/// 无会话归属的旧条目在过滤模式下不展示。
///
/// 外部任务的对账：常驻 CLI 会话没了（回收 / 重连 / 崩溃）⇒ 它的后台任务随进程一起
/// 消失，但 `task_notification` 永远不会来。列表是唯一的读取口，就在这里把这类
/// 孤儿 running 条目翻成 stopped（单点收口，不用追每个会话关闭路径）。
#[tauri::command]
pub(crate) fn chat_list_background_tasks(
    state: State<AppState>,
    conversation_id: Option<String>,
) -> Vec<serde_json::Value> {
    background_task_rows(&state, conversation_id.as_deref())
}

pub(crate) fn background_task_rows(
    state: &AppState,
    wanted: Option<&str>,
) -> Vec<serde_json::Value> {
    let mut out: Vec<(std::time::SystemTime, serde_json::Value)> = Vec::new();

    {
        for j in state.background_commands_handle().snapshots(wanted, false) {
            use crate::native_tools::BackgroundCommandStatus as S;
            let (status, exit_code) = match &j.status {
                S::Running => ("running", None),
                S::Exited { code: Some(0) } => ("completed", Some(0)),
                S::Exited { code } => ("failed", *code),
                S::Killed => ("stopped", None),
                S::Error { .. } => ("failed", None),
            };
            let value = serde_json::json!({
                "id": j.job_id,
                "source": "builtin",
                "kind": "bash",
                "title": j.command,
                "status": status,
                "exitCode": exit_code,
                "pid": j.pid,
                "cwd": j.cwd,
                "elapsedSecs": j.started_at.elapsed().map(|d| d.as_secs()).unwrap_or(0),
                "startedAtMs": epoch_ms(j.started_at),
            });
            out.push((j.started_at, value));
        }
    }

    {
        for t in state
            .external_background_tasks()
            .snapshot_reconciled(wanted, |id, owner| {
                state
                    .external_live_sessions()
                    .is_identity_current(id, owner)
            })
        {
            let value = serde_json::json!({
                "id": t.task_id,
                "source": "external",
                "kind": t.kind,
                "title": t.description,
                "status": t.status,
                "summary": t.summary,
                "conversationId": t.conversation_id,
                "elapsedSecs": t.started_at.elapsed().map(|d| d.as_secs()).unwrap_or(0),
                "startedAtMs": epoch_ms(t.started_at),
            });
            out.push((t.started_at, value));
        }
    }

    out.sort_by_key(|(started_at, _)| *started_at);
    out.into_iter().map(|(_, value)| value).collect()
}

fn epoch_ms(t: std::time::SystemTime) -> u64 {
    t.duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// 面板的「清空 Finished」：两个注册表里**本对话**的终态条目一并移除（`None` = 不过滤）。
/// 运行中的不动。注意被清的内置作业其 `bash_output` 会开始报「no such job」——用户显式
/// 清理，可接受；日志文件仍在磁盘（启动 GC 兜底）。
#[tauri::command]
pub(crate) fn chat_clear_finished_background_tasks(
    state: State<AppState>,
    conversation_id: Option<String>,
) {
    let wanted = conversation_id.as_deref();
    state.background_commands_handle().clear_finished(wanted);
    state.external_background_tasks().clear_finished(wanted);
}

/// 面板停止一条外部 CLI 后台任务：往常驻会话 actor 送 `StopTask`（claude 写
/// `stop_task` 控制请求；dsh 写 `session/stop-job`）。乐观置 stopped —— 确认帧
/// 要到下一次读 stdout 才到，等它面板会像没反应；真没停掉的话下一轮的帧会把状态改回来。
#[tauri::command]
pub(crate) async fn chat_stop_external_background_task(
    state: State<'_, AppState>,
    conversation_id: String,
    task_id: String,
) -> Result<(), String> {
    request_external_background_stop(&state, &conversation_id, &task_id, None).await?;
    Ok(())
}

pub(crate) async fn request_external_background_stop(
    state: &AppState,
    conversation_id: &str,
    task_id: &str,
    required_kind: Option<&str>,
) -> Result<bool, String> {
    let tasks = state.external_background_tasks();
    let Some(target) = tasks.lookup_stop(conversation_id, task_id) else {
        return Ok(false);
    };
    if target.status != "running" || required_kind.is_some_and(|kind| target.kind != kind) {
        return Ok(false);
    }
    if state
        .external_live_sessions()
        .is_identity_current(conversation_id, &target.owner)
    {
        if let Some(control) = target.owner.sender() {
            control
                .send(
                    crate::external_agents::session::live::SessionCommand::StopTask {
                        task_id: target.native_task_id,
                    },
                )
                .await
                .map_err(|_| "The external CLI session closed before accepting the stop request")?;
            tasks.mark_stopped(conversation_id, task_id);
            return Ok(true);
        }
    }
    tasks.mark_stopped(conversation_id, task_id);
    Ok(false)
}

/// 从 UI 终止一个后台命令。复用 agent 的 `kill_background`（整组杀 + 标记 Killed）。
/// 用户从 UI 面板显式操作（面板已按对话过滤过），不再二次传会话过滤。
#[tauri::command]
pub(crate) fn chat_kill_background_command(
    state: State<AppState>,
    job_id: String,
) -> Result<(), String> {
    crate::native_tools::kill_background(&state, &serde_json::json!({ "job_id": job_id }), None)
        .map(|_| ())
}

/// 响应会话级文件/命令工具授权请求(按 conversation_id)。
#[tauri::command]
pub(crate) fn chat_respond_session_consent(
    app: AppHandle,
    state: State<AppState>,
    conversation_id: String,
    granted: bool,
) -> Result<(), String> {
    if let Some(run_id) = state
        .chat_interactions()
        .respond_session_consent(&conversation_id, granted)
    {
        crate::chat::protocol::resolve_session_consent(&app, &run_id);
    }
    Ok(())
}

/// 回答 ask_user 澄清卡片。
#[tauri::command]
pub(crate) fn chat_submit_user_choice(
    app: AppHandle,
    state: State<AppState>,
    interaction_id: String,
    answers: HashMap<String, crate::chat::ask_user::AskUserAnswer>,
    skipped: bool,
) -> Result<(), String> {
    let response = if skipped {
        crate::chat::ask_user::skipped_response()
    } else {
        crate::chat::ask_user::AskUserResponseResult {
            phase: crate::chat::ask_user::ASK_USER_PHASE_ANSWERED.to_string(),
            answers,
        }
    };
    let run_id = state
        .chat_interactions()
        .respond_user_prompt(&interaction_id, response)?;
    crate::chat::protocol::resolve_user_prompt(&app, &run_id, &interaction_id);
    Ok(())
}

/// 运行中「立刻引导」：把用户这条消息注入正在跑的这一轮。
///
/// 两条运行时各走各的通道：
///   - **内置 agent 循环** → 放进 `pending_chat_steering` 信箱，`run_agent_loop` 在下一个轮次
///     边界取走（`chat::agent::steering`）。
///   - **外部 CLI** → 把 `SessionCommand::Steer` 送进常驻会话的 actor，由各协议自己决定：
///     codex 走 `turn/steer`（真注入，不中断）；dsh 走 `session/steer` → `agent.steer()`；
///     claude 的 stream-json 输入是**顺序**处理的、没有注入原语，ACP 也没有 —— 那两条会回 false。
///
/// 返回 `false` = 没进去（此刻没有在跑的轮次 / 该协议不支持 / 对端拒绝），前端据此把这条留在
/// 队列里，按普通消息在轮末发出去。注意「进去了」不等于「已生效」：真正生效的信号是那张
/// `user_steer` 卡的事件，前端收到才把队列里那条出队。
#[tauri::command]
pub(crate) async fn chat_steer_message(
    state: State<'_, AppState>,
    conversation_id: String,
    steer_id: String,
    content: String,
    attachments: Option<Vec<String>>,
    text_attachments: Option<Vec<TextAttachmentInput>>,
) -> Result<bool, String> {
    inject_running_message(
        &state,
        conversation_id,
        steer_id,
        content,
        attachments.unwrap_or_default(),
        text_attachments,
        crate::external_agents::session::live::MessageInjectionKind::Steer,
    )
    .await
}

// Commands need the normal send path's skill/protocol resolution. Returning false
// preserves the queue item for that path instead of injecting an unexpanded token.
// Inspect only the user's draft, before attachments add quoted source material.
fn defer_command_injection(content: &str) -> bool {
    !crate::chat::slash_commands::command_ranges(content).is_empty()
}

#[cfg(test)]
mod command_injection_tests {
    use super::defer_command_injection;

    #[tokio::test]
    async fn native_injection_preserves_attachments_and_requires_the_actor_receipt() {
        use crate::external_agents::session::live::{
            LaunchConfig, LiveSession, MessageInjectionKind, SessionCommand, SessionControl,
        };
        use std::sync::{atomic::AtomicBool, Arc};
        for (agent, kind, receipt) in [
            ("codex", MessageInjectionKind::Steer, true),
            ("codex", MessageInjectionKind::Steer, false),
            ("pi", MessageInjectionKind::FollowUp, true),
        ] {
            let state = crate::state::test_app_state();
            let (sender, mut commands) = tokio::sync::mpsc::channel(1);
            let (observed, observation) = tokio::sync::oneshot::channel();
            let control = SessionControl::spawn(sender, async move {
                let Some(SessionCommand::Steer {
                    id,
                    text,
                    images,
                    kind,
                    accepted,
                }) = commands.recv().await
                else {
                    panic!("missing input command");
                };
                let _ = observed.send((id, text, images.len(), kind));
                let _ = accepted.send(receipt);
            });
            state.external_live_sessions().register(
                "injection".into(),
                LiveSession {
                    control,
                    _chat_credential: None,
                    agent_id: agent.into(),
                    cwd: "/tmp".into(),
                    launch_config: LaunchConfig::default(),
                    last_activity: crate::external_agents::session::live::ActivityStamp::now(),
                    child_pid: None,
                    turns_served: 1,
                    busy: Arc::new(AtomicBool::new(true)),
                },
            );
            let image = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("icons/32x32.png");
            let accepted = tokio::time::timeout(
                std::time::Duration::from_secs(2),
                super::inject_running_message(
                    &state,
                    "injection".into(),
                    "q1".into(),
                    "Look".into(),
                    vec![
                        image.to_string_lossy().into_owned(),
                        "/tmp/notes.pdf".into(),
                    ],
                    Some(vec![crate::chat::attachments::TextAttachmentInput {
                        name: "paste.txt".into(),
                        content: "source material".into(),
                    }]),
                    kind,
                ),
            )
            .await
            .unwrap()
            .unwrap();
            assert_eq!(accepted, receipt);
            let (id, text, images, actual_kind) = observation.await.unwrap();
            assert_eq!(id, "q1");
            assert_eq!(actual_kind, kind);
            assert_eq!(images, 1);
            assert!(
                text.contains("Look")
                    && text.contains("source material")
                    && text.contains("/tmp/notes.pdf")
            );
        }
        let state = crate::state::test_app_state();
        let _generation = state.chat_runtime().begin_generation("builtin");
        assert!(
            !super::inject_running_message(
                &state,
                "builtin".into(),
                "q1".into(),
                "Look".into(),
                vec!["/tmp/notes.pdf".into()],
                None,
                MessageInjectionKind::Steer,
            )
            .await
            .unwrap(),
            "a text-only runtime must preserve disk attachments for normal delivery"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn cancellation_releases_a_pending_request_without_poll_delay() {
        let state = crate::state::test_app_state();
        let generation = state.chat_runtime().begin_generation("cancel-wait");
        let wait = super::wait_for_chat_cancel(&state, "cancel-wait", generation);
        tokio::pin!(wait);
        assert!(futures::poll!(wait.as_mut()).is_pending());
        state.chat_runtime().cancel_conversation("cancel-wait");
        let next = state.chat_runtime().begin_generation("cancel-wait");
        tokio::time::timeout(std::time::Duration::from_millis(20), wait)
            .await
            .expect("cancel must release the pending request without a polling tick");
        assert!(state
            .chat_runtime()
            .is_generation_active("cancel-wait", next));
    }

    #[test]
    fn explicit_commands_wait_for_normal_send() {
        for content in ["/wizard task", "请用/skill:wizard task", "/unknown task"] {
            assert!(defer_command_injection(content), "{content}");
        }
    }

    #[test]
    fn literal_commands_and_paths_still_allow_injection() {
        for content in [
            "ordinary task",
            "https://host/wizard",
            "C:/wizard",
            "`/wizard`",
            "```\n/wizard\n```",
            "> /wizard",
        ] {
            assert!(!defer_command_injection(content), "{content}");
        }
    }
}

/// 原生 follow-up：把消息排到当前运行结束后，由同一个常驻会话 / 内置循环继续处理。
///
/// 外部 CLI：Pi RPC `follow_up`；dsh 官方 `session/prompt` → `agent.followup()`。
/// 内置 Kivio Agent / Chat：放进 `pending_chat_follow_up` 信箱，终答边界注入（不打断工具循环）。
/// 空闲（没有在飞轮次）时回 false，前端再按普通新轮发出。
///
/// 返回 false 时前端保留本地队列，轮末按普通消息发送；只有对端明确响应 success 才返回 true。
#[tauri::command]
pub(crate) async fn chat_follow_up_message(
    state: State<'_, AppState>,
    conversation_id: String,
    follow_up_id: String,
    content: String,
    attachments: Vec<String>,
    text_attachments: Option<Vec<TextAttachmentInput>>,
) -> Result<bool, String> {
    inject_running_message(
        &state,
        conversation_id,
        follow_up_id,
        content,
        attachments,
        text_attachments,
        crate::external_agents::session::live::MessageInjectionKind::FollowUp,
    )
    .await
}

/// One delivery owner for both injection intents: preserve attachments and await the actor receipt.
async fn inject_running_message(
    state: &AppState,
    conversation_id: String,
    message_id: String,
    content: String,
    attachments: Vec<String>,
    text_attachments: Option<Vec<TextAttachmentInput>>,
    kind: crate::external_agents::session::live::MessageInjectionKind,
) -> Result<bool, String> {
    let deferred = defer_command_injection(&content);
    let goal_control = deferred
        && matches!(
            kind,
            crate::external_agents::session::live::MessageInjectionKind::Steer
        )
        && attachments.is_empty()
        && text_attachments.as_ref().is_none_or(Vec::is_empty)
        && crate::external_agents::session::codex_app_server::is_codex_goal_control(&content);
    if deferred && !goal_control {
        return Ok(false);
    }
    let mut content =
        compose_text_attachments_for_api(&content, &text_attachments.unwrap_or_default());
    let paths: Vec<std::path::PathBuf> = attachments.into_iter().map(Into::into).collect();
    let (image_paths, file_paths): (Vec<_>, Vec<_>) = paths
        .into_iter()
        .partition(|path| crate::external_agents::attachments::image_mime_for_path(path).is_some());
    if let Some((control, definition)) = state
        .external_live_sessions()
        .injection_control(&conversation_id)
    {
        if goal_control && definition.id != "codex" {
            return Ok(false);
        }
        let support = match kind {
            crate::external_agents::session::live::MessageInjectionKind::Steer => {
                definition.steering
            }
            crate::external_agents::session::live::MessageInjectionKind::FollowUp => {
                definition.follow_up
            }
        };
        if support != CapabilitySupport::Native {
            return Ok(false);
        }
        let (images, degraded_images) = if definition.image_input == CapabilitySupport::Native {
            crate::external_agents::attachments::load_image_blocks(
                &image_paths,
                definition.image_mime_whitelist,
            )
        } else {
            (Vec::new(), image_paths)
        };
        content.push_str(&crate::external_agents::attachments::image_paths_note(
            &degraded_images,
        ));
        content.push_str(&crate::external_agents::attachments::file_attachments_note(
            &file_paths,
        ));
        if content.trim().is_empty() && images.is_empty() {
            return Ok(false);
        }
        let text = crate::chat::agent::SteeringMessage::new(message_id.clone(), &content)
            .map(|message| message.text)
            .unwrap_or_default();
        let (accepted_tx, accepted_rx) = tokio::sync::oneshot::channel();
        let sent = control
            .send(
                crate::external_agents::session::live::SessionCommand::Steer {
                    id: message_id,
                    text,
                    images,
                    kind,
                    accepted: accepted_tx,
                },
            )
            .await
            .is_ok();
        if !sent {
            return Ok(false);
        }
        return Ok(accepted_rx.await.unwrap_or(false));
    }
    if goal_control {
        return Ok(false);
    }
    // 内置循环只接文本（含虚拟文本附件）。磁盘/图片走轮末普通发送，避免静默丢附件。
    if !image_paths.is_empty() || !file_paths.is_empty() {
        return Ok(false);
    }
    let Some(message) = crate::chat::agent::SteeringMessage::new(message_id, &content) else {
        return Ok(false);
    };
    Ok(match kind {
        crate::external_agents::session::live::MessageInjectionKind::Steer => state
            .chat_runtime()
            .push_steering(&conversation_id, message),
        crate::external_agents::session::live::MessageInjectionKind::FollowUp => state
            .chat_runtime()
            .push_follow_up(&conversation_id, message),
    })
}

pub(super) fn emit_chat_plan_state(
    app: &AppHandle,
    conversation_id: &str,
    revision: u64,
    plan_state: &AgentPlanState,
) {
    crate::chat::protocol::emit_conversation_event(
        app,
        conversation_id,
        revision,
        crate::chat::protocol::ChatConversationEvent::PlanUpdated {
            plan_state: plan_state.into(),
        },
    );
}

pub(super) async fn request_session_consent(
    app: &AppHandle,
    state: &AppState,
    conversation_id: &str,
    run_id: &str,
    generation: u64,
) -> bool {
    // Already granted for this conversation — no prompt.
    if state
        .chat_interactions()
        .has_session_consent(conversation_id)
    {
        return true;
    }
    // Serialize prompts so concurrent first-round tools (read/grep/find/ls run
    // in parallel) don't each insert a pending sender and clobber one another.
    // Whoever wins the lock prompts once; the rest re-check consent and reuse
    // the grant without a second dialog.
    let _prompt_guard = state.chat_interactions().lock_consent_prompt().await;
    if state
        .chat_interactions()
        .has_session_consent(conversation_id)
    {
        return true;
    }
    let rx = state
        .chat_interactions()
        .begin_session_consent(conversation_id, run_id);
    crate::chat::protocol::emit_run_event(
        app,
        run_id,
        crate::chat::protocol::ChatRunEvent::SessionConsentRequested,
    );
    let result = tokio::select! {
        result = timeout(Duration::from_secs(60), rx) => result,
        _ = wait_for_chat_cancel(state, conversation_id, generation) => {
            state.chat_interactions().cancel_session_consent(conversation_id);
            crate::chat::protocol::resolve_session_consent(app, run_id);
            return false;
        }
    };
    crate::chat::protocol::resolve_session_consent(app, run_id);
    match result {
        Ok(Ok(true)) => {
            state
                .chat_interactions()
                .grant_session_consent(conversation_id);
            true
        }
        _ => {
            state
                .chat_interactions()
                .cancel_session_consent(conversation_id);
            false
        }
    }
}

pub(crate) async fn request_tool_approval(
    app: &AppHandle,
    state: &AppState,
    conversation_id: &str,
    run_id: &str,
    generation: u64,
    record: &ToolCallRecord,
    interaction_id: &str,
) -> bool {
    request_tool_approval_outcome(
        app,
        state,
        conversation_id,
        run_id,
        generation,
        record,
        interaction_id,
    )
    .await
    .approved
}

/// 同 `request_tool_approval`，但把用户选的那一档也带回来（计划批准的三选一）。
pub(crate) async fn request_tool_approval_outcome<R: tauri::Runtime>(
    app: &AppHandle<R>,
    state: &AppState,
    conversation_id: &str,
    run_id: &str,
    generation: u64,
    record: &ToolCallRecord,
    interaction_id: &str,
) -> crate::chat::interaction_state::ToolApprovalOutcome {
    request_scoped_tool_approval(
        app,
        state,
        conversation_id,
        run_id,
        generation,
        record,
        interaction_id,
        true,
    )
    .await
}

pub(crate) async fn request_scoped_tool_approval<R: tauri::Runtime>(
    app: &AppHandle<R>,
    state: &AppState,
    conversation_id: &str,
    run_id: &str,
    generation: u64,
    record: &ToolCallRecord,
    interaction_id: &str,
    remember: bool,
) -> crate::chat::interaction_state::ToolApprovalOutcome {
    request_tool_approval_card(
        app,
        state,
        conversation_id,
        run_id,
        generation,
        record,
        interaction_id,
        remember,
        None,
    )
    .await
}

pub(crate) async fn request_bot_tool_approval<R: tauri::Runtime>(
    app: &AppHandle<R>,
    state: &AppState,
    conversation_id: &str,
    run_id: &str,
    generation: u64,
    record: &ToolCallRecord,
    interaction_id: &str,
    bot_id: &str,
    signature: Option<&str>,
    irreversible: bool,
) -> bool {
    let mut record = record.clone();
    if irreversible {
        let mut args = serde_json::from_str::<Value>(&record.arguments).unwrap_or(Value::Null);
        if !args.is_object() {
            args = serde_json::json!({ "args": args });
        }
        args["_kivioApprovalWarning"] = crate::chat::tool_runtime::IRREVERSIBLE_WARNING.into();
        record.arguments = args.to_string();
    }
    let remember = !irreversible && signature.is_some();
    let outcome = request_tool_approval_card(
        app,
        state,
        conversation_id,
        run_id,
        generation,
        &record,
        interaction_id,
        remember,
        signature,
    )
    .await;
    if let Some(signature) = signature.filter(|_| remember && outcome.approved && outcome.always) {
        let stored = crate::bots::try_service(app).is_some_and(|bots| {
            match bots.store.allow_tool(bot_id, signature.to_owned()) {
                Ok(changed) => {
                    if changed {
                        crate::bots::emit_changed(app);
                    }
                    true
                }
                Err(_) => false,
            }
        });
        if !stored {
            return false;
        }
    }
    outcome.approved
}

async fn request_tool_approval_card<R: tauri::Runtime>(
    app: &AppHandle<R>,
    state: &AppState,
    conversation_id: &str,
    run_id: &str,
    generation: u64,
    record: &ToolCallRecord,
    interaction_id: &str,
    remember: bool,
    bot_signature: Option<&str>,
) -> crate::chat::interaction_state::ToolApprovalOutcome {
    // 用户此前对该工具按过「总是允许」→ 本对话内直接放行，不弹卡、不占挂起表。
    // 内置 agent 与外部 CLI 都走这个函数，所以一处判断两条路同时生效。
    if remember
        && bot_signature.is_none()
        && state
            .chat_interactions()
            .has_tool_always_allow(conversation_id, &record.name)
    {
        return crate::chat::interaction_state::ToolApprovalOutcome {
            approved: true,
            permission_mode: None,
            always: true,
        };
    }
    let rx = state.chat_interactions().begin_scoped_tool_approval(
        interaction_id,
        conversation_id,
        bot_signature.unwrap_or(&record.name),
        remember,
    );
    let summary = format_tool_approval_summary(record);
    crate::chat::protocol::emit_run_event(
        app,
        run_id,
        crate::chat::protocol::ChatRunEvent::ToolApprovalRequested {
            interaction_id: interaction_id.to_string(),
            tool_call_id: record.id.clone(),
            name: record.name.clone(),
            source: record.source.clone(),
            server_id: record.server_id.clone(),
            target: summary.target,
            arguments_preview: summary.detail,
            sensitivity: if remember { "sensitive" } else { "once" }.to_string(),
        },
    );
    // 墙钟超时会把晚到的「允许」变成 Codex 的 `Rejected("rejected by user")`：卡片撤了，
    // 点允许是空操作。原生 CLI 一直等到用户点或取消，这里对齐。
    let result = tokio::select! {
        result = rx => result,
        _ = wait_for_chat_cancel(state, conversation_id, generation) => {
            state.chat_interactions().cancel_tool_approval(interaction_id);
            withdraw_tool_confirm(app, interaction_id);
            return crate::chat::interaction_state::ToolApprovalOutcome::default();
        }
    };
    match result {
        Ok(value) => value,
        Err(_) => {
            state
                .chat_interactions()
                .cancel_tool_approval(interaction_id);
            withdraw_tool_confirm(app, interaction_id);
            crate::chat::interaction_state::ToolApprovalOutcome::default()
        }
    }
}

/// 通知前端撤掉某条审批卡（已超时 / 已取消 / 询问方已经不在了，答复不再有意义）。
pub(crate) fn withdraw_tool_confirm<R: tauri::Runtime>(app: &AppHandle<R>, interaction_id: &str) {
    crate::chat::protocol::withdraw_tool_approval(app, interaction_id);
}

pub(crate) async fn request_user_response(
    app: &AppHandle,
    state: &AppState,
    conversation_id: &str,
    run_id: &str,
    generation: u64,
    record: &ToolCallRecord,
    interaction_id: &str,
    prompt: crate::chat::ask_user::AskUserPromptPayload,
) -> crate::chat::ask_user::AskUserResponseResult {
    let rx = state
        .chat_interactions()
        .begin_user_prompt(interaction_id, run_id, prompt.clone());

    let empty_answers = HashMap::new();
    let structured_content = crate::chat::ask_user::structured_content(
        &prompt,
        crate::chat::ask_user::ASK_USER_PHASE_AWAITING,
        &empty_answers,
    );
    crate::chat::protocol::emit_run_event(
        app,
        run_id,
        crate::chat::protocol::ChatRunEvent::UserPromptRequested {
            interaction_id: interaction_id.to_string(),
            tool_call_id: record.id.clone(),
            name: record.name.clone(),
            source: record.source.clone(),
            prompt: (&prompt).into(),
            structured_content: Some(structured_content),
        },
    );

    struct QuestionWakeCleanup<'a> {
        app: &'a AppHandle,
        interaction_id: &'a str,
        active: bool,
    }
    impl Drop for QuestionWakeCleanup<'_> {
        fn drop(&mut self) {
            if self.active {
                if let Some(queue) = self
                    .app
                    .try_state::<crate::chat::orchestration_queue::OrchestrationQueue>()
                {
                    queue.on_child_question_resolved(self.app, self.interaction_id);
                }
            }
        }
    }
    let is_public_question = !prompt.questions.iter().any(|q| q.is_secret);
    if is_public_question {
        if let Some(queue) = app.try_state::<crate::chat::orchestration_queue::OrchestrationQueue>()
        {
            queue.on_child_question_requested(app, conversation_id, run_id, interaction_id);
        }
    }
    let mut question_wake_cleanup = QuestionWakeCleanup {
        app,
        interaction_id,
        active: is_public_question,
    };

    let result = tokio::select! {
        result = timeout(Duration::from_secs(600), rx) => result,
        _ = wait_for_chat_cancel(state, conversation_id, generation) => {
            state.chat_interactions().cancel_user_prompt(interaction_id);
            question_wake_cleanup.active = false;
            crate::chat::protocol::resolve_user_prompt(app, run_id, interaction_id);
            return crate::chat::ask_user::cancelled_response();
        }
    };
    let response = match result {
        Ok(Ok(response)) => response,
        Ok(Err(_)) => {
            state.chat_interactions().cancel_user_prompt(interaction_id);
            crate::chat::ask_user::cancelled_response()
        }
        Err(_) => {
            state.chat_interactions().cancel_user_prompt(interaction_id);
            crate::chat::ask_user::timeout_response()
        }
    };
    question_wake_cleanup.active = false;
    crate::chat::protocol::resolve_user_prompt(app, run_id, interaction_id);
    response
}

pub(super) async fn wait_for_chat_cancel(state: &AppState, conversation_id: &str, generation: u64) {
    state
        .chat_runtime()
        .wait_for_generation_inactive(conversation_id, generation)
        .await;
}

pub(crate) fn emit_chat_tool_record(app: &AppHandle, run_id: &str, record: &ToolCallRecord) {
    crate::chat::protocol::emit_run_event(
        app,
        run_id,
        crate::chat::agent_presentation::project_tool_event(record),
    );
}

/// 决定一次 `emit_chat_stream_delta` 要发哪几条事件：`(发 reasoning, 发 text)`。
///
/// 空 delta + 有 segment 是「宣告段位置」的专用调用（工具卡槽位、内置搜索卡预留槽、段
/// phase 改写）。`ChatToolPayload` 不带 segment/order，工具事件自己说不清该插在哪儿，这条
/// 空 delta 事件就是唯一的位置载体——丢掉它，工具卡在流式期间根本不渲染，内置搜索卡会掉到
/// 答案末尾。delta 和 segment 都空才是真的没内容，那才一条都不发。
pub(super) fn stream_delta_event_kinds(
    delta: &str,
    reasoning_delta: Option<&str>,
    has_segment: bool,
) -> (bool, bool) {
    let emit_reasoning = reasoning_delta.is_some_and(|value| !value.is_empty() || has_segment);
    let emit_text = !delta.is_empty() || (has_segment && !emit_reasoning);
    (emit_reasoning, emit_text)
}

pub(crate) fn emit_chat_stream_delta(
    app: &AppHandle,
    run_id: &str,
    delta: &str,
    reasoning_delta: Option<&str>,
    segment: Option<&ChatMessageSegment>,
) {
    for event in
        crate::chat::agent_presentation::project_stream_delta(delta, reasoning_delta, segment)
    {
        crate::chat::protocol::emit_run_event(app, run_id, event);
    }
}

/// 审批卡要展示的两样东西：`target` 是这次操作的对象（文件路径 / 命令），用来在前端拼
/// 「允许写入 xxx.md？」这种自然语言标题；`detail` 是代码块正文。
pub(super) struct ToolApprovalSummary {
    pub target: Option<String>,
    pub detail: String,
}

pub(super) fn format_tool_approval_summary(record: &ToolCallRecord) -> ToolApprovalSummary {
    let parsed = serde_json::from_str::<Value>(&record.arguments).ok();
    let nested_input = parsed
        .as_ref()
        .and_then(|value| value.get("rawInput").or_else(|| value.get("args")));
    let sources = [
        parsed.as_ref(),
        nested_input,
        parsed.as_ref().and_then(|value| value.get("_meta")),
    ];
    let get = |name: &str| {
        sources
            .into_iter()
            .flatten()
            .filter_map(|value| value.get(name))
            .find(|value| {
                !value.is_null() && value.as_str().is_none_or(|text| !text.trim().is_empty())
            })
    };
    let field = |names: &[&str]| -> Option<String> {
        names.iter().find_map(|name| {
            sources
                .into_iter()
                .flatten()
                .filter_map(|value| value.get(name).and_then(Value::as_str))
                .filter(|text| !text.trim().is_empty())
                .map(strip_control_chars)
                .find(|text| !text.is_empty())
        })
    };
    let approval_warning = parsed
        .as_ref()
        .and_then(|value| value.get("_kivioApprovalWarning"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string);
    if record.server_id.as_deref() == Some(crate::app_mcp::SERVER_NAME) {
        match record.name.as_str() {
            "kivio_feedback" => {
                let title = parsed.as_ref().and_then(|value| value["title"].as_str());
                let body = parsed.as_ref().and_then(|value| value["body"].as_str());
                if let (Some(title), Some(body)) = (title, body) {
                    return ToolApprovalSummary {
                        target: Some(title.to_owned()),
                        detail: format!("{title}\n\n{body}"),
                    };
                }
            }
            "kivio_environment" | "kivio_theme" => {
                return ToolApprovalSummary {
                    target: None,
                    detail: parsed
                        .as_ref()
                        .and_then(|value| serde_json::to_string_pretty(value).ok())
                        .unwrap_or_else(|| record.arguments.clone()),
                };
            }
            _ => {}
        }
    }
    let mut target = None;
    let mut lines = Vec::new();
    // 工具名归一化：内置 agent 用小写 snake_case（`bash` / `write`），而**外部 CLI 报的是
    // 自己的原名**（claude 的 `Bash` / `Write` / `Edit` / `Read` 是 PascalCase）。不归一化
    // 的话外部 CLI 的审批卡永远落进 `_` 分支、只剩一坨截断的 JSON（与 spec 第 23 条前端
    // 工具卡踩过的是同一个坑）。字段名同理：claude 用 `file_path`，我们用 `path`。
    let acp_kind = parsed
        .as_ref()
        .and_then(|value| value.get("kind"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let lowered_name = record.name.to_ascii_lowercase();
    let normalized_name = match (lowered_name.as_str(), acp_kind) {
        (
            name @ ("bash" | "run_command" | "write_stdin" | "open_url" | "write" | "edit" | "read"
            | "write_file" | "edit_file" | "read_file" | "notebookedit" | "exitplanmode"
            | "enterplanmode" | "shell" | "apply_patch" | "glob" | "grep" | "powershell"
            | "exec_command" | "commandexecution" | "mcp tool approval"),
            _,
        ) => name,
        (name, _) if name == crate::chat::interaction_state::DELEGATED_RUNTIME_APPROVAL => name,
        (_, "execute") => "run_command",
        (_, "edit") => "edit_file",
        (_, "read") => "read_file",
        (name, _) => name,
    };
    match normalized_name {
        crate::chat::interaction_state::DELEGATED_RUNTIME_APPROVAL => {
            target = field(&["agent"]);
            let mode = match (field(&["sandbox_label"]), field(&["sandbox"])) {
                (Some(label), Some(id)) => format!("{label} ({id})"),
                (_, Some(id)) => id,
                _ => "CLI 当前配置".into(),
            };
            lines.push(format!("目标运行模式：{mode}"));
            if let Some(cwd) = field(&["cwd"]) {
                lines.push(format!("工作目录：{cwd}"));
            }
            lines.push("目标 CLI 无法保证沿用当前对话的权限限制。允许后，这条子对话及后续发给它的消息将使用上面的运行模式。".into());
            if let Some(task) = field(&["task", "title"]) {
                lines.push(format!("任务：{}", truncate_chars(&task, 600)));
            }
        }
        "bash" | "run_command" | "write_stdin" | "shell" | "powershell" | "exec_command"
        | "commandexecution" => {
            if let Some(command) = field(&[
                "command",
                "CommandLine",
                "commandLine",
                "command_line",
                "shell",
                "chars",
            ]) {
                target = Some(truncate_chars(
                    command.lines().next().unwrap_or(&command),
                    120,
                ));
                lines.push(command);
            }
            if let Some(cwd) = field(&[
                "cwd",
                "Cwd",
                "working_directory",
                "WorkingDirectory",
                "working_dir",
                "workingDir",
            ]) {
                lines.push(format!("Working directory: {cwd}"));
            }
            if let Some(reason) = field(&["reason"]) {
                lines.push(truncate_chars(&reason, 400));
            }
        }
        "mcp tool approval" => {
            let server = field(&["serverName", "server_name", "server"]);
            let tool = field(&["toolName", "tool_name", "name"]);
            target = match (&server, &tool) {
                (Some(server), Some(tool)) => Some(format!("{server} / {tool}")),
                _ => tool.or(server),
            };
            lines.push(
                field(&["message", "reason", "description"]).unwrap_or_else(|| {
                    target.as_ref().map_or_else(
                        || "Allow this MCP tool call?".to_owned(),
                        |target| format!("Allow MCP tool {target}?"),
                    )
                }),
            );
        }
        // claude 转来的 MCP URL 请求（如登录）：卡片要露出完整链接和是哪个服务器在要。
        "open_url" => {
            if let Some(url) = field(&["url"]) {
                target = Some(truncate_chars(&url, 120));
                lines.push(url);
            }
            if let Some(server) = field(&["server"]) {
                lines.push(format!("MCP server: {server}"));
            }
            if let Some(reason) = field(&["reason"]) {
                lines.push(truncate_chars(&reason, 400));
            }
        }
        "write" | "edit" | "read" | "write_file" | "edit_file" | "read_file" | "notebookedit"
        | "apply_patch" | "glob" | "grep" => {
            if let Some(path) = field(&[
                "path",
                "Path",
                "file_path",
                "filePath",
                "subpath",
                "TargetFile",
                "target_file",
                "AbsolutePath",
                "absolute_path",
                "DirectoryPath",
                "notebook_path",
            ]) {
                target = Some(path.clone());
                lines.push(path);
            }
            if let Some(pattern) = field(&["glob_pattern", "globPattern", "pattern"]) {
                target.get_or_insert_with(|| pattern.clone());
                lines.push(format!("Pattern: {pattern}"));
            }
            if normalized_name == "apply_patch" {
                if let Some(patch) = field(&["patch", "patchText", "patch_text", "input"]) {
                    lines.push(truncate_chars(&patch, 800));
                }
            }
            if let Some(reason) = field(&["reason"]) {
                lines.push(truncate_chars(&reason, 400));
            }
            if matches!(normalized_name, "edit" | "edit_file") {
                // Current shape: edits: [{old_string, new_string}, ...]. Preview the
                // first edit's old_string; fall back to the legacy single-edit field.
                let first_old = get("edits")
                    .and_then(|value| value.as_array())
                    .and_then(|edits| edits.first())
                    .and_then(|edit| edit.get("old_string").or_else(|| edit.get("oldString")))
                    .and_then(|value| value.as_str())
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .map(str::to_string)
                    .or_else(|| field(&["old_string", "oldString", "old"]));
                if let Some(old) = first_old {
                    lines.push(format!("Replace: {}", truncate_chars(&old, 180)));
                }
            }
        }
        // claude 的「计划写完了，批准我照着做」。卡片上要看到的是**计划正文**本身
        // —— 用户批的是这份计划，不是一个工具名。
        //
        // 留得比别的分支长得多（20k 字符）有两个理由：卡片上那块灰框自己会滚
        // （`max-h-40 overflow-auto`），而**右侧栏会拿同一份文本渲染整份计划**
        // （`requestDockMarkdownPreview`）—— 在这里截短就等于右边也读不全。
        "exitplanmode" => {
            if let Some(plan) = field(&["plan"]) {
                lines.push(truncate_chars(&plan, 20_000));
            }
        }
        // claude 自己要求进入计划档。这个工具**没有入参**，标题已经把事情说完了；
        // 不给 detail，否则会退到下面的裸 JSON 分支、卡片上蹲一个 `{}`。
        "enterplanmode" => {
            return ToolApprovalSummary {
                target: None,
                detail: String::new(),
            };
        }
        "request_permissions" | "permissions" => {
            if let Some(cwd) = field(&["cwd", "working_directory"]) {
                target = Some(cwd.clone());
                lines.push(format!("Working directory: {cwd}"));
            }
            if let Some(reason) = field(&["reason"]) {
                if target.is_none() {
                    target = Some(truncate_chars(&reason, 120));
                }
                lines.push(reason);
            }
            if get("permissions")
                .and_then(|value| value.pointer("/network/enabled"))
                .and_then(Value::as_bool)
                == Some(true)
            {
                lines.push("Network access".to_string());
            }
            for (access, label) in [("read", "Read"), ("write", "Write")] {
                if let Some(paths) =
                    get("permissions").and_then(|value| value["fileSystem"][access].as_array())
                {
                    for path in paths.iter().filter_map(Value::as_str) {
                        lines.push(format!("{label}: {path}"));
                    }
                }
            }
            if let Some(entries) = get("permissions")
                .and_then(|value| value.pointer("/fileSystem/entries"))
                .and_then(Value::as_array)
            {
                for entry in entries {
                    let access = entry
                        .get("access")
                        .and_then(Value::as_str)
                        .unwrap_or("access");
                    if let Some(kind) = entry.pointer("/path/value/kind").and_then(Value::as_str) {
                        lines.push(format!("{access}: {kind}"));
                    } else if let Some(path) = entry.pointer("/path/path").and_then(Value::as_str) {
                        lines.push(format!("{access}: {path}"));
                    }
                }
            }
        }
        _ => {}
    }

    if acp_kind == "execute" && !lines.is_empty() {
        if let Some(title) = field(&["title"]).filter(|title| !lines.contains(title)) {
            lines.push(title);
        }
    }

    // ACP `session/request_permission` 的 toolCall（OpenCode 等）：`{title, kind, rawInput,
    // locations}`，工具名是标题而不是 `bash`。T3 同样先露真实命令、再退到标题；去掉 ANSI/控制符。
    if lines.is_empty() {
        let ptr = |path: &str| {
            parsed
                .as_ref()
                .and_then(|value| value.pointer(path))
                .and_then(Value::as_str)
                .map(strip_control_chars)
                .filter(|value| !value.is_empty())
        };
        if let Some(command) = ptr("/rawInput/command") {
            target = Some(truncate_chars(
                command.lines().next().unwrap_or(&command),
                120,
            ));
            lines.push(command);
        } else if let Some(path) = [
            "/rawInput/filePath",
            "/rawInput/file_path",
            "/rawInput/path",
            "/locations/0/path",
        ]
        .into_iter()
        .find_map(|p| ptr(p))
        {
            target = Some(path.clone());
            lines.push(path);
        }
        if let Some(title) = ptr("/title").filter(|t| !lines.contains(t)) {
            if target.is_none() {
                target = Some(truncate_chars(&title, 120));
            }
            lines.push(title);
        }
    }
    // ponytail: 只有认不出操作对象时才退回裸 JSON。认出来了还把 `Raw arguments:` 追在后面，
    // 卡片就退化成一坨截断的 JSON（旧版本正是如此），用户看不出自己在批准什么。
    let mut detail = if lines.is_empty() {
        truncate_chars(&record.arguments, 800)
    } else {
        lines.join("\n")
    };
    if let Some(warning) = approval_warning {
        let warning_line = format!("Security warning: {}", strip_control_chars(&warning));
        detail = if detail.is_empty() {
            warning_line
        } else {
            format!("{warning_line}\n{detail}")
        };
    }
    ToolApprovalSummary {
        target: if lines.is_empty() { None } else { target },
        detail,
    }
}

#[cfg(test)]
mod batch_a_tests {
    use super::*;

    #[test]
    fn approval_summaries_expose_provider_parameters_in_human_readable_form() {
        for (name, arguments, target, detail) in [
            (
                "shell",
                serde_json::json!({"rawInput":{"shell":"npm test","reason":"Run checks"}}),
                Some("npm test"),
                "Run checks",
            ),
            (
                "shell",
                serde_json::json!({"command":["node","check.js"],"rawInput":{"command":"node check.js","reason":"Run script"}}),
                Some("node check.js"),
                "Run script",
            ),
            (
                "write_stdin",
                serde_json::json!({"chars":"yes","reason":"Finish command"}),
                Some("yes"),
                "Finish command",
            ),
            (
                "Edit",
                serde_json::json!({"filePath":"notes.txt","oldString":"before"}),
                Some("notes.txt"),
                "Replace: before",
            ),
            (
                "apply_patch",
                serde_json::json!({"patch":"*** Update File: notes.txt"}),
                None,
                "*** Update File: notes.txt",
            ),
            (
                "glob",
                serde_json::json!({"subpath":"src","glob_pattern":"**/*.rs"}),
                Some("src"),
                "Pattern: **/*.rs",
            ),
            (
                "request_permissions",
                serde_json::json!({"cwd":"/tmp","permissions":{"fileSystem":{"read":["src"],"write":["out"]}}}),
                Some("/tmp"),
                "Read: src",
            ),
            (
                "MCP tool approval",
                serde_json::json!({"_meta":{"serverName":"Calendar","toolName":"list"}}),
                Some("Calendar / list"),
                "Allow MCP tool Calendar / list?",
            ),
        ] {
            let record: ToolCallRecord = serde_json::from_value(serde_json::json!({
                "id":"call", "name":name, "arguments":arguments.to_string(), "status":"pending",
            }))
            .unwrap();
            let summary = format_tool_approval_summary(&record);
            assert_eq!(summary.target.as_deref(), target, "{name}");
            assert!(
                summary.detail.contains(detail),
                "{name}: {}",
                summary.detail
            );
        }
    }
}
