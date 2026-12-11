use std::{path::PathBuf, time::Instant};

use tauri::{AppHandle, Manager, State};
use uuid::Uuid;

use crate::chat::agent::execute::truncate_chars;
use crate::chat::agent_preparation as agent_prepare;
use crate::chat::attachments::{
    compose_text_attachments_for_api, text_attachments_from_attachments,
};
use crate::chat::model_metadata::{
    chat_max_output_tokens_on_wire, model_can_generate_images_directly,
};
use crate::chat::storage::live_set_system_prompt;
use crate::chat::vision::{
    analyze_chat_images_with_auxiliary_model, auxiliary_vision_model_for_images,
    auxiliary_vision_tool_record, finish_auxiliary_vision_tool_record,
    user_content_with_auxiliary_vision_result,
};
use crate::chat::{session_model_for_conversation, Conversation, ToolCallStatus};
use crate::state::AppState;

#[cfg(debug_assertions)]
use super::agent_host::ProbeAgentHost;
use super::agent_host::{ChatAgentHost, RegistryToolExecutor};
use super::catalog::{
    chat_memory_prompt_for_request, is_builder_conversation, project_prompt_context_for,
};
use super::context::resolve_usage_anchor;
use super::direct_image::complete_direct_image_generation_reply;
use super::interaction::{emit_chat_stream_delta, emit_chat_tool_record, wait_for_chat_cancel};
use super::messages::{
    auxiliary_tool_segments, build_assistant_message, push_assistant_message,
    tool_segment_for_record,
};
use super::reply_runtime::{
    resolve_reply_provider, ArmReplyOutcome, ChatReplyGuard, ReplyArm, ReplyHistoryCommit,
};
use super::resolve_thinking;
use super::tooling::{
    allowed_mcp_server_ids, append_agent_ask_user_tools, append_agent_todo_tools,
    append_goal_tools, apply_agent_plan_tool_filter, apply_chat_mode_tool_filter,
    apply_inline_code_request_tool_filter, apply_web_search_mode_tool_filter,
    await_chat_tool_discovery, list_tools_for_chat, resolve_request_skill,
};

#[derive(Clone, Copy, Default)]
pub(crate) struct ReplyOptions<'a> {
    pub provider_id: Option<&'a str>,
    pub model: Option<&'a str>,
    pub thinking_level: Option<&'a str>,
    pub silent_on_no_change: bool,
    pub(crate) silent_terminal: Option<&'a SilentReplyTerminal<'a>>,
}

impl<'a> ReplyOptions<'a> {
    pub(super) fn requires_single_reply(self) -> bool {
        self.silent_on_no_change || self.overrides_model() || self.thinking_level.is_some()
    }

    fn overrides_model(self) -> bool {
        self.provider_id.is_some() || self.model.is_some()
    }

    pub(super) fn selection<'b>(&'b self, conversation: &'b Conversation) -> (&'b str, &'b str) {
        (
            self.provider_id.unwrap_or(&conversation.provider_id),
            self.model.unwrap_or(&conversation.model),
        )
    }

    pub(super) fn thinking(
        self,
        conversation: &Conversation,
        settings: &crate::settings::Settings,
        provider: Option<&crate::settings::ModelProvider>,
        model: &str,
    ) -> Result<(bool, Option<String>), String> {
        let resolve =
            |level| resolve_thinking(level, settings.chat.thinking_enabled, provider, model);
        resolve(
            self.thinking_level
                .or(conversation.thinking_level.as_deref()),
        )
        .or_else(|error| {
            // An inherited effort may be specific to the old model. Use the new
            // model's default if the task changed the model without choosing an effort.
            if self.thinking_level.is_none() && self.overrides_model() {
                resolve(None)
            } else {
                Err(error)
            }
        })
    }
}

pub(crate) fn is_no_change(text: &str) -> bool {
    text.trim().trim_matches('`').trim() == "NO_CHANGE"
}

/// Keep the terminal event behind the transcript transaction so every window
/// reloads the revised history. Dropping the receipt publishes the saved reply
/// if the scheduler cannot withdraw it.
pub(crate) struct SilentReplyTerminal<'a> {
    app: &'a AppHandle,
    pending: parking_lot::Mutex<Option<(String, String, u64)>>,
}

impl<'a> SilentReplyTerminal<'a> {
    pub(super) fn new(app: &'a AppHandle) -> Self {
        Self {
            app,
            pending: Default::default(),
        }
    }

    pub(crate) fn defer(
        &self,
        guard: &mut crate::chat::protocol::RegisteredRunGuard,
        run_id: &str,
        outcome: &str,
        text: &str,
        revision: u64,
    ) -> bool {
        if outcome != "completed" || !is_no_change(text) {
            return false;
        }
        let mut pending = self.pending.lock();
        debug_assert!(pending.is_none());
        *pending = Some((run_id.to_owned(), text.to_owned(), revision));
        guard.defer_terminal();
        true
    }

    fn is_pending(&self) -> bool {
        self.pending.lock().is_some()
    }

    pub(super) fn finish(&self, withdrawn_revision: Option<u64>) {
        let Some((run_id, text, revision)) = self.pending.lock().take() else {
            return;
        };
        crate::chat::protocol::finish_run(
            self.app,
            &run_id,
            "completed",
            if withdrawn_revision.is_some() {
                ""
            } else {
                &text
            },
            withdrawn_revision.unwrap_or(revision),
        );
    }
}

impl Drop for SilentReplyTerminal<'_> {
    fn drop(&mut self) {
        self.finish(None);
    }
}

pub(super) async fn complete_assistant_reply(
    app: &AppHandle,
    state: &State<'_, AppState>,
    conversation: &mut Conversation,
    title_from_first_user: Option<&str>,
    last_user_api_content: Option<&str>,
    last_user_image_paths: &[PathBuf],
    active_skill_id: Option<&str>,
    entry: crate::chat::agent::AgentRunEntry,
    resumed_jobs: Option<&[String]>,
    options: ReplyOptions<'_>,
) -> Result<Option<String>, String> {
    crate::chat::draft_journal::ensure_run_can_start(app, &conversation.id)?;
    let _bot_activity = conversation
        .bot_id
        .as_deref()
        .map(|bot_id| {
            crate::bots::service(app)
                .inner()
                .begin_activity(bot_id, &conversation.id)
        })
        .transpose()?;
    let bot_turn_meta = conversation
        .bot_id
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .map(|bot_id| {
            let last_user = conversation
                .messages
                .iter()
                .rev()
                .find(|m| m.role == "user");
            (
                bot_id.to_string(),
                conversation.id.clone(),
                last_user.map(|m| m.id.clone()),
                last_user.map(|m| m.content.clone()),
            )
        });
    if let Some((ref bot_id, ref conv_id, _, _)) = bot_turn_meta {
        crate::bots::runtime::on_bot_turn_started(app, bot_id, conv_id);
    }

    let mut outcome = complete_assistant_reply_inner(
        app,
        state,
        conversation,
        title_from_first_user,
        last_user_api_content,
        last_user_image_paths,
        active_skill_id,
        entry,
        None,
        false,
        resumed_jobs,
        options,
    )
    .await;
    let supports_goal =
        conversation.agent_runtime.kind == crate::chat::types::AgentRuntimeKind::Builtin;
    while supports_goal
        && outcome.as_ref().is_ok_and(|reply| reply.error.is_none())
        && !options
            .silent_terminal
            .is_some_and(SilentReplyTerminal::is_pending)
    {
        if !conversation
            .goal_state
            .as_ref()
            .is_some_and(|goal| crate::chat::goal::is_running(goal.status))
        {
            break;
        }
        if state
            .chat_runtime()
            .has_goal_user_queue_pending(&conversation.id)
        {
            break;
        }
        let continuation_skill = conversation.active_skill_id.clone();
        let next = complete_assistant_reply_inner(
            app,
            state,
            conversation,
            None,
            None,
            &[],
            continuation_skill.as_deref(),
            crate::chat::agent::AgentRunEntry::Send,
            None,
            false,
            None,
            options,
        )
        .await;
        outcome = next;
    }
    let error = match &outcome {
        Err(error) => Some(error.as_str()),
        Ok(reply) => reply.error.as_deref(),
    };
    if let Some(error) =
        error.or_else(|| (!supports_goal).then_some("Goal mode is available only for Kivio Agent"))
    {
        if let Some(goal) = conversation
            .goal_state
            .as_ref()
            .filter(|goal| crate::chat::goal::is_running(goal.status))
            .cloned()
        {
            if let Ok(updated) = crate::chat::goal::pause_after_error(
                app,
                &conversation.id,
                &goal.id,
                goal.version,
                error,
            )
            .await
            {
                *conversation = updated;
            }
        }
    }
    if error.is_none()
        && !options.silent_on_no_change
        && !conversation
            .goal_state
            .as_ref()
            .is_some_and(|goal| crate::chat::goal::is_running(goal.status))
    {
        crate::chat::completion_notification::notify_reply_completed(
            app,
            state.inner(),
            conversation,
        );
    }
    if let Some((bot_id, conv_id, user_msg_id, user_content)) = bot_turn_meta {
        let user_pos = user_msg_id
            .as_deref()
            .and_then(|uid| conversation.messages.iter().rposition(|m| m.id == uid));
        let assistant_after_user = match user_pos {
            Some(pos) => conversation.messages[pos + 1..].iter().rev().find(|m| {
                m.role == "assistant"
                    && m.irc_message.is_none()
                    && !m.id.starts_with("subagent-result-")
            }),
            None => None,
        };
        let completed_ok = outcome.as_ref().is_ok_and(|reply| reply.error.is_none())
            && assistant_after_user.is_some_and(|m| {
                !matches!(
                    m.stream_outcome.as_deref(),
                    Some("cancelled" | "error" | "failed")
                )
            });
        crate::bots::runtime::on_bot_turn_finished(
            app,
            &bot_id,
            &conv_id,
            user_content.as_deref(),
            completed_ok,
        );
    }
    outcome.map(|reply| reply.error)
}

#[derive(Clone, Copy)]
struct ReplyRequest<'a, 'state> {
    app: &'a AppHandle,
    state: &'a State<'state, AppState>,
    title_from_first_user: Option<&'a str>,
    last_user_api_content: Option<&'a str>,
    last_user_image_paths: &'a [PathBuf],
    active_skill_id: Option<&'a str>,
    entry: crate::chat::agent::AgentRunEntry,
    arm: Option<&'a ReplyArm>,
    probe: bool,
    resumed_jobs: Option<&'a [String]>,
    options: ReplyOptions<'a>,
}

enum PreparedReply<'a> {
    Finished(ArmReplyOutcome),
    Session(Box<PreparedReplySession<'a>>),
}

struct PreparedReplySession<'a> {
    config: Box<crate::chat::session_policy::ApplicationRunConfig<'a>>,
    host: std::sync::Arc<dyn crate::chat::tool_runtime::ApplicationHost>,
    executor: std::sync::Arc<RegistryToolExecutor>,
    events: std::sync::Arc<dyn crate::chat::agent::events::AgentEventSink>,
    handle: crate::chat::agent::control::AgentRunHandle,
    completion: Box<ReplyCompletion<'a>>,
}

struct ReplyCompletion<'a> {
    started_at: Instant,
    settings: std::sync::Arc<crate::settings::Settings>,
    run_id: String,
    assistant_message_id: String,
    source_anchor: Option<kivio_agent_sdk::agent::EntryId>,
    source_branch_id: String,
    resolved_provider_id: String,
    resolved_model: String,
    skill_id: Option<String>,
    plan_mode: bool,
    auxiliary_tool_records: Vec<crate::chat::ToolCallRecord>,
    turn_diff_baseline:
        Option<tauri::async_runtime::JoinHandle<Option<crate::chat::turn_diff::TurnDiffBaseline>>>,
    protocol_guard: crate::chat::protocol::RegisteredRunGuard,
    _reply_guard: ChatReplyGuard<'a>,
}

struct ReplyAdmission<'a> {
    run_generation: u64,
    run_id: String,
    _reply_guard: ChatReplyGuard<'a>,
}

fn admit_reply_generation<'a>(
    state: &'a AppState,
    conversation_id: &str,
    registered_run_id: Option<&str>,
) -> Result<ReplyAdmission<'a>, String> {
    let run_generation = state
        .chat_runtime()
        .begin_reply_generation(conversation_id)
        .ok_or_else(|| "cancelled".to_string())?;
    let run_id = registered_run_id
        .map(str::to_string)
        .unwrap_or_else(|| format!("chat-run-{}-{}", run_generation, Uuid::new_v4()));
    // Install cleanup before Goal claiming or any other fallible await.
    let guard = ChatReplyGuard::try_new(state, conversation_id, &run_id, run_generation)
        .expect("new reply run ID is unique");
    Ok(ReplyAdmission {
        run_generation,
        run_id,
        _reply_guard: guard,
    })
}

/// 共享实现：`arm = None` 为单模型现状（直接落盘，返回 `Ok(())` 语义不变）；
/// `arm = Some(..)` 为多模型臂（用臂的 provider/model、自动批准工具、**不落盘**，
/// 把产出的 assistant 消息通过 `ArmReplyOutcome.message` 返回给协调者）。
pub(super) fn complete_assistant_reply_inner<'a, 'state: 'a>(
    app: &'a AppHandle,
    state: &'a State<'state, AppState>,
    conversation: &'a mut Conversation,
    title_from_first_user: Option<&'a str>,
    last_user_api_content: Option<&'a str>,
    last_user_image_paths: &'a [PathBuf],
    active_skill_id: Option<&'a str>,
    entry: crate::chat::agent::AgentRunEntry,
    arm: Option<&'a ReplyArm>,
    probe: bool,
    resumed_jobs: Option<&'a [String]>,
    options: ReplyOptions<'a>,
) -> impl std::future::Future<Output = Result<ArmReplyOutcome, String>> + Send + 'a + use<'a, 'state>
{
    Box::pin(async move {
        let request = ReplyRequest {
            app,
            state,
            title_from_first_user,
            last_user_api_content,
            last_user_image_paths,
            active_skill_id,
            entry,
            arm,
            probe,
            resumed_jobs,
            options,
        };
        match prepare_assistant_reply(request, conversation).await? {
            PreparedReply::Finished(outcome) => Ok(outcome),
            PreparedReply::Session(session) => {
                run_prepared_reply(request, conversation, session).await
            }
        }
    })
}

fn prepare_assistant_reply<'a: 'prepare, 'state: 'a, 'prepare>(
    request: ReplyRequest<'a, 'state>,
    conversation: &'prepare mut Conversation,
) -> impl std::future::Future<Output = Result<PreparedReply<'a>, String>>
       + Send
       + 'prepare
       + use<'a, 'state, 'prepare> {
    Box::pin(async move {
        let ReplyRequest {
            app,
            state,
            title_from_first_user,
            last_user_api_content,
            last_user_image_paths,
            active_skill_id,
            entry,
            arm,
            probe,
            resumed_jobs,
            options,
        } = request;
        #[cfg(all(debug_assertions, target_os = "windows"))]
        crate::chat::probe::log_stack("reply entered");
        if conversation.agent_runtime.is_external() {
            let latest_user = conversation
                .messages
                .iter()
                .rev()
                .find(|m| m.role == "user");
            // 虚拟文本附件（memory://）正文只存在附件记录里、不在 message.content 中：
            // 在此重建内联正文，外部 CLI 才能看到粘贴的长文本。磁盘附件仍走
            // file_paths → file_attachments_note 的路径说明（run.rs），不进正文。
            let latest_user_text = latest_user
                .map(|m| {
                    let text_attachments = text_attachments_from_attachments(&m.attachments);
                    if text_attachments.is_empty() {
                        return Ok(m.content.clone());
                    }
                    if conversation.agent_runtime.external_agent_id.as_deref() == Some("codex")
                        && crate::external_agents::session::codex_app_server::is_codex_goal_command(
                            &m.content,
                        )
                    {
                        return Err("请单独发送 Codex /goal 命令，附件可以另发。".to_string());
                    }
                    Ok(compose_text_attachments_for_api(
                        &m.content,
                        &text_attachments,
                    ))
                })
                .transpose()?
                .unwrap_or_default();
            // 外部 CLI 也要带附件：图片走各协议原生块 / 降级，文件走路径说明。图片路径已由调用方
            // 算好（last_user_image_paths）；文件路径从最后一条 user 消息现解析（best-effort）。
            let latest_user_file_paths = latest_user
                .map(|m| {
                    crate::chat::attachments::stored_file_paths_for_attachments(
                        app,
                        &conversation.id,
                        &m.attachments,
                    )
                    .unwrap_or_default()
                })
                .unwrap_or_default();
            return crate::external_agents::run::run_external_cli_reply_in(
                app,
                state,
                conversation,
                title_from_first_user,
                &latest_user_text,
                last_user_image_paths,
                &latest_user_file_paths,
                active_skill_id,
                entry,
                None,
                options.model,
                options.silent_terminal,
            )
            .await
            .map(|outcome| {
                PreparedReply::Finished(ArmReplyOutcome {
                    history: None,
                    message: None,
                    error: match outcome {
                        crate::external_agents::ExternalCliTurnOutcome::Failed(summary) => {
                            Some(summary)
                        }
                        _ => None,
                    },
                })
            });
        }

        let started_at = Instant::now();
        if conversation.builtin_history.is_none()
            || crate::chat::session_history::needs_report_admission(conversation)
        {
            *conversation = crate::chat::repository::repository(app)
                .mutate(app, &conversation.id, |latest| {
                    crate::chat::session_history::ensure_migrated(latest)?;
                    crate::chat::session_history::admit_pending_reports(latest)
                })
                .await
                .map_err(crate::chat::repository::repository_error)?;
        }
        let source_branch_id = conversation
            .builtin_history
            .as_ref()
            .expect("Migrated history")
            .active_branch_id
            .clone();
        let settings = std::sync::Arc::new(state.settings_read().clone());
        // 多模型臂用自己的 provider/model；单模型用会话级（行为不变）。
        // 提前转成 owned，避免对 `conversation` 的长期不可变借用挡住后续的 `&mut conversation`。
        let (provider_id, model) = options.selection(conversation);
        let (resolved_provider_id, resolved_model) = arm.map_or_else(
            || (provider_id.to_owned(), model.to_owned()),
            |arm| (arm.provider_id.clone(), arm.model.clone()),
        );
        let provider =
            resolve_reply_provider(&settings, &resolved_provider_id, &resolved_model)?.clone();

        let last_user_idx = conversation.messages.iter().rposition(|m| m.role == "user");
        let video_plan =
            crate::chat::video_analysis::plan(&settings, &provider, &resolved_model, conversation)?;
        let has_video = video_plan.has_video;
        if has_video {
            if model_can_generate_images_directly(&provider, &resolved_model) {
                return Err("视频输入请选择视频理解模型，直接生图模式暂不支持视频。".into());
            }
        }
        let language = crate::settings::resolve_chat_language(&settings);
        // Validate the conversation choice against model capabilities before generating.
        let (thinking_enabled, thinking_level) =
            options.thinking(conversation, &settings, Some(&provider), &resolved_model)?;
        let retry_attempts = if settings.retry_enabled {
            settings.retry_attempts as usize
        } else {
            1
        };
        let chat_mode = conversation.agent_runtime.is_chat();
        // Plan only applies to the full Kivio Agent runtime, not Chat.
        let plan_mode =
            !chat_mode && crate::chat::plan::is_plan_mode(&conversation.agent_plan_state);
        let direct_image_model =
            !plan_mode && model_can_generate_images_directly(&provider, &resolved_model);
        if direct_image_model
            && conversation
                .goal_state
                .as_ref()
                .is_some_and(|goal| crate::chat::goal::is_running(goal.status))
        {
            return Err(
            "Goal mode requires a tool-capable text model; direct image models are not supported"
                .into(),
        );
        }
        let ReplyAdmission {
            run_generation,
            run_id,
            _reply_guard,
        } = admit_reply_generation(
            state.inner(),
            &conversation.id,
            arm.map(|arm| arm.run_id.as_str()),
        )?;
        let assistant_message_id = arm
            .map(|arm| arm.message_id.clone())
            .unwrap_or_else(|| format!("msg_{}", Uuid::new_v4()));
        if let Some(goal) = conversation
            .goal_state
            .as_ref()
            .filter(|goal| crate::chat::goal::is_running(goal.status))
            .cloned()
        {
            *conversation = crate::chat::goal::claim_run(
                app,
                &conversation.id,
                &goal.id,
                goal.version,
                &run_id,
            )
            .await?;
        }
        if arm.is_none() {
            crate::chat::protocol::register_reply_run(
                app,
                conversation,
                &run_id,
                &assistant_message_id,
                None,
            )?;
        }
        let mut protocol_guard =
            crate::chat::protocol::RegisteredRunGuard::new(app, &run_id, conversation.revision);
        if arm.is_some() {
            protocol_guard.defer_terminal();
        }
        if direct_image_model && arm.is_some() {
            protocol_guard.defer_terminal();
            return Ok(PreparedReply::Finished(ArmReplyOutcome {
                history: None,
                message: None,
                error: Some(
                    "多模型并行回答暂不支持直接生图模型，请在多答选择中移除该模型。".to_string(),
                ),
            }));
        }
        if direct_image_model {
            return complete_direct_image_generation_reply(
                app,
                state,
                &settings,
                &provider,
                conversation,
                title_from_first_user,
                last_user_api_content,
                last_user_image_paths,
                active_skill_id,
                &run_id,
                assistant_message_id,
                run_generation,
                retry_attempts,
                entry,
            )
            .await
            .map(|_| {
                PreparedReply::Finished(ArmReplyOutcome {
                    history: None,
                    message: None,
                    error: None,
                })
            });
        }
        let session = session_model_for_conversation(conversation);
        let auxiliary_vision_model = auxiliary_vision_model_for_images(
            &settings,
            Some(&provider),
            &resolved_model,
            last_user_image_paths,
            Some(session),
        );
        let mut auxiliary_tool_records = Vec::new();
        let auxiliary_vision_result = if let Some(auxiliary_vision_model) = auxiliary_vision_model {
            let mut record = auxiliary_vision_tool_record(
                &settings,
                &auxiliary_vision_model,
                last_user_image_paths.len(),
            );
            let started = Instant::now();
            emit_chat_stream_delta(
                app,
                &run_id,
                "",
                None,
                Some(&tool_segment_for_record(&record, 100, None)),
            );
            emit_chat_tool_record(app, &run_id, &record);
            let analysis = tokio::select! {
                result = analyze_chat_images_with_auxiliary_model(
                    state,
                    &settings,
                    &auxiliary_vision_model,
                    &conversation.id,
                    &assistant_message_id,
                    last_user_api_content,
                    last_user_image_paths,
                    retry_attempts,
                    &language,
                ) => result,
                _ = wait_for_chat_cancel(state.inner(), &conversation.id, run_generation) => {
                    finish_auxiliary_vision_tool_record(
                        &mut record,
                        ToolCallStatus::Cancelled,
                        started,
                        None,
                        Some("Mixer vision analysis cancelled".to_string()),
                    );
                    emit_chat_tool_record(app, &run_id, &record);
                    auxiliary_tool_records.push(record);
                    if arm.is_some() {
                        protocol_guard.defer_terminal();
                        return Ok(PreparedReply::Finished(ArmReplyOutcome {
                    history: None,
                            message: None,
                            error: Some("cancelled".to_string()),
                        }));
                    }
                    crate::chat::protocol::finish_run(
                        app,
                        &run_id,
                        "cancelled",
                        "",
                        conversation.revision,
                    );
                    return Err("cancelled".to_string());
                }
            };
            match analysis {
                Ok(result) => {
                    finish_auxiliary_vision_tool_record(
                        &mut record,
                        ToolCallStatus::Success,
                        started,
                        Some(truncate_chars(result.content.trim(), 1000)),
                        None,
                    );
                    emit_chat_tool_record(app, &run_id, &record);
                    auxiliary_tool_records.push(record);
                    Some(result)
                }
                Err(err) => {
                    finish_auxiliary_vision_tool_record(
                        &mut record,
                        ToolCallStatus::Error,
                        started,
                        None,
                        Some(err.clone()),
                    );
                    emit_chat_tool_record(app, &run_id, &record);
                    auxiliary_tool_records.push(record);
                    if arm.is_some() {
                        protocol_guard.defer_terminal();
                        return Ok(PreparedReply::Finished(ArmReplyOutcome {
                            history: None,
                            message: None,
                            error: Some(err),
                        }));
                    }
                    return Err(err);
                }
            }
        } else {
            None
        };
        let empty_image_paths: &[PathBuf] = &[];
        let main_image_paths = if auxiliary_vision_result.is_some() {
            empty_image_paths
        } else {
            last_user_image_paths
        };
        let skill_cwd = crate::chat::storage::resolve_conversation_working_directory(
            app,
            conversation,
            &settings.chat_tools.native_tools.working_directory,
        )
        .ok();
        let bot_skills_changed = crate::bots::check_and_refresh_bot_skills(app, conversation);
        let resources = state
            .chat_runtime()
            .resource_catalog(
                app,
                &conversation.id,
                &settings.chat_tools.skill_scan_paths,
                skill_cwd.as_deref(),
                bot_skills_changed,
            )
            .await?;
        let builder_mode = is_builder_conversation(conversation);
        let skill_registry = if builder_mode {
            std::sync::Arc::default()
        } else {
            crate::skills::for_assistant(
                &resources.skills,
                conversation.assistant_snapshot.as_ref(),
            )
        };
        let mut effective_chat_tools = settings.chat_tools.clone();
        // Read the stored text, before attachment/vision augmentation, so those
        // documents never become slash arguments. This also covers edited retries.
        let user_content = conversation
            .messages
            .iter()
            .rev()
            .find(|message| message.role == "user")
            .map(|message| message.content.as_str())
            .unwrap_or_default();
        let requested_skill = active_skill_id.or(conversation.active_skill_id.as_deref());
        let mut selected: Vec<String> = if conversation.agent_runtime.is_chat() {
            Vec::new()
        } else {
            crate::chat::slash_commands::command_ranges(user_content)
                .into_iter()
                .filter_map(|range| skill_registry.find_by_trigger(&user_content[range]))
                .map(|record| record.meta.id.clone())
                .collect()
        };
        if let Some(record) = requested_skill.and_then(|id| skill_registry.find(id)) {
            selected.push(record.meta.id.clone());
        }
        selected.retain(|id| crate::settings::skill_globally_available(&effective_chat_tools, id));
        selected.sort();
        selected.dedup();
        let request_registry = if selected.is_empty() {
            skill_registry.clone()
        } else {
            let catalog = skill_registry.clone();
            std::sync::Arc::new(
                tauri::async_runtime::spawn_blocking(move || {
                    crate::skills::read_selected(&catalog, &selected)
                })
                .await
                .map_err(|e| e.to_string())??,
            )
        };
        let (skill_id, active_skill_detail) = resolve_request_skill(
            &request_registry,
            &mut effective_chat_tools,
            if conversation.agent_runtime.is_chat() {
                ""
            } else {
                user_content
            },
            active_skill_id.or(conversation.active_skill_id.as_deref()),
        );
        if skill_id.is_none() && conversation.active_skill_id.is_some() {
            conversation.active_skill_id = None;
        }
        if probe {
            // Explicitly requested headless probes have no GUI approval channel.
            // Ordinary multi-answer arms retain the user's policy; the execution owner blocks
            // operations requiring interactive approval instead of silently granting them.
            effective_chat_tools.approval_policy = "auto".to_string();
        }
        let (memory_prompt, memory_warning) = chat_memory_prompt_for_request(app, &settings);
        if let Some(warning) = memory_warning.as_ref() {
            conversation.context_state.warning = Some(warning.clone());
        }
        let is_brain = crate::chat::voice_orchestrator::is_brain_conversation(conversation);
        let tools_capable = agent_prepare::chat_tools_capable(
            &effective_chat_tools,
            settings.chat_memory.enabled,
            crate::settings::chat_image_generation_enabled_for_session(
                &settings,
                Some(session_model_for_conversation(conversation)),
            ),
        ) || video_plan.model.is_some();
        let mentioned_builtin_plugins = if !builder_mode && user_content.contains('@') {
            let catalog = crate::external_agents::composer_plugins::list_builtin_composer_plugins(
                app,
                state.inner(),
            )
            .await;
            crate::external_agents::composer_plugins::find_mentioned_plugin_items(
                user_content,
                &catalog,
            )
            .into_iter()
            .filter(|item| item.status == "connected")
            .cloned()
            .collect::<Vec<_>>()
        } else {
            Vec::new()
        };
        let mentioned_mcp_server_ids: std::collections::HashSet<String> = mentioned_builtin_plugins
            .iter()
            .filter(|item| item.id.starts_with("kivio-mcp:"))
            .filter_map(|item| item.runtime_ref_id.clone())
            .collect();
        let allowed_mcp = allowed_mcp_server_ids(conversation, &settings);
        let tool_list = await_chat_tool_discovery(
            state.inner(),
            &conversation.id,
            run_generation,
            list_tools_for_chat(
                app,
                state.inner(),
                &settings,
                Some(session_model_for_conversation(conversation)),
                allowed_mcp,
            ),
        )
        .await;
        let tool_list = match tool_list {
            Ok(tools) => tools,
            Err(error) => {
                return finish_reply_failure(
                    app,
                    conversation,
                    &assistant_message_id,
                    &run_id,
                    arm.is_some(),
                    &mut protocol_guard,
                    error,
                )
                .await
                .map(PreparedReply::Finished);
            }
        };
        let unavailable_mcp_servers = tool_list.unavailable_mcp_servers;
        let mut tools = tool_list.tools;
        let effective_kb_ids = crate::bots::effective_knowledge_base_ids(app, conversation);
        super::apply_knowledge_base_tool_filter(&mut tools, &effective_kb_ids);
        if video_plan.model.is_some() {
            tools.push(crate::chat::video_analysis::tool_definition());
        }
        if conversation.bot_id.is_some() {
            // Bot conversations never mutate global L1/L2 memory; they own `<home>/MEMORY.md`.
            tools.retain(|tool| {
                !(tool.source == "native"
                    && matches!(
                        tool.name.as_str(),
                        "memory_read" | "memory_modify" | "memory_search"
                    ))
            });
            if last_user_api_content.is_some_and(crate::bots::types::is_bot_kickoff_message) {
                // First-run greeting rule: run no commands, read nothing, reply in 1 short sentence.
                // Clearing tools makes TTFT sub-second with zero tool schema overhead!
                tools.clear();
            }
        }
        if builder_mode {
            // 搭建会话只暴露 save_assistant,屏蔽文件/命令/MCP/技能等,保持聚焦。
            tools.clear();
            tools.push(crate::mcp::types::native_save_assistant_tool());
        }
        apply_inline_code_request_tool_filter(&mut tools, last_user_api_content);
        let blocked_tool_calls = if chat_mode {
            apply_chat_mode_tool_filter(&mut tools, true, &settings.chat.chat_mode)
        } else {
            apply_agent_plan_tool_filter(&mut tools, plan_mode)
        };
        // 会话级三态联网搜索（任务 07-23）：按有效模式收敛第三方 `search_web` 的暴露；
        // 内置搜索走 `config.web_search_mode` → 各适配器请求体注入，不在工具列表里。
        // builder 会话已清空工具（只留 save_assistant），不参与搜索门控。
        let web_search_mode =
            crate::chat::types::WebSearchMode::resolve(conversation.web_search_mode, &settings)
                .for_provider(&provider);
        if !builder_mode {
            let attachments = last_user_idx
                .map(|index| conversation.messages[index].attachments.as_slice())
                .unwrap_or_default();
            apply_web_search_mode_tool_filter(&mut tools, web_search_mode, &settings, attachments);
        }
        append_voice_orchestration_tools(&mut tools, is_brain);
        crate::chat::plan_document::append_tools(&mut tools, plan_mode && !builder_mode);
        let user_tools_available = (tools_capable || is_brain) && !tools.is_empty();
        agent_prepare::apply_skill_fallback_when_tools_unavailable(
            &mut effective_chat_tools,
            skill_id.as_deref(),
            user_tools_available,
        );
        let ask_user_tools_available = append_agent_ask_user_tools(&mut tools);
        if !chat_mode && !plan_mode {
            append_agent_todo_tools(&mut tools);
        }
        let project_prompt_context = project_prompt_context_for(app, conversation);
        append_main_subagent_tools(
            &mut tools,
            &settings,
            &resources.agents,
            chat_mode,
            builder_mode,
            arm.is_some(),
        );
        if effective_chat_tools.native_tools.run_command
            && !chat_mode
            && !plan_mode
            && !builder_mode
            && !is_brain
            && arm.is_none()
        {
            crate::chat::orchestration::append_native_tools(
                Some(app),
                Some(&conversation.id),
                &mut tools,
            );
        } else if !chat_mode && !plan_mode && !builder_mode && !is_brain && arm.is_none() {
            // Even when shell execution is disabled, a delegated child turn must still be able
            // to submit its requested structured output.
            if app
                .try_state::<crate::chat::orchestration_queue::OrchestrationQueue>()
                .is_some_and(|queue| queue.has_active_output_schema(&conversation.id))
            {
                tools.push(crate::chat::orchestration::native_submit_output_definition());
            }
        }
        if settings.chat_tools.native_tools.scheduled_tasks
            && !plan_mode
            && !builder_mode
            && arm.is_none()
        {
            crate::scheduled_tasks::tools::append_tools(app, &conversation.id, &mut tools);
        }
        if !builder_mode
            && !is_brain
            && arm.is_none()
            && !(conversation.bot_id.is_some()
                && (chat_mode
                    || last_user_api_content
                        .is_some_and(crate::bots::types::is_bot_kickoff_message)))
        {
            crate::bots::tools::append_tools(app, &conversation.id, plan_mode, &mut tools);
        }
        let goal_tools_available = if !chat_mode && !plan_mode && arm.is_none() {
            append_goal_tools(&mut tools, conversation.goal_state.as_ref())
        } else {
            false
        };
        if let Some(assistant) = &conversation.assistant_snapshot {
            agent_prepare::apply_assistant_mcp_preferences(&mut tools, assistant);
        }
        agent_prepare::apply_mentioned_mcp_preferences(&mut tools, &mentioned_mcp_server_ids);
        super::tooling::move_mcp_tools_to_end(&mut tools);
        crate::chat::tool_on_demand::configure_tools(
            &mut tools,
            effective_chat_tools.tools_on_demand,
        );
        let runtime_tools_available = !tools.is_empty();
        let available_builtin_tools = agent_prepare::available_builtin_tool_names(&tools);
        let task_available = tools.iter().any(|tool| {
            tool.source == "native" && tool.name == crate::chat::sub_agent::TASK_TOOL_NAME
        });
        let agent_ask_user_prompt = crate::chat::ask_user::format_prompt(ask_user_tools_available);
        let delegation = task_available.then(|| {
            crate::chat::sub_agent::task::delegation_prompt(&resolved_model, &effective_chat_tools)
        });
        let runtime_prompts = agent_prepare::resolve_runtime_prompt_sources(
            chat_mode,
            settings.chat.system_prompt.as_str(),
            settings.chat.chat_mode.system_prompt.as_str(),
            &conversation.agent_plan_state,
            delegation.as_deref(),
        );
        // Default workbench surfaced to the model. It is an ergonomic default, not
        // a sandbox; explicit user paths continue to take precedence.
        let workbench_dir = crate::chat::storage::resolve_conversation_working_directory(
            app,
            conversation,
            &settings.chat_tools.native_tools.working_directory,
        )
        .ok()
        .map(|path| path.display().to_string());
        // 集的系统提示词：按对话 set_id 实时取（不冻结），随集编辑立即对集内对话生效。
        let set_system_prompt = live_set_system_prompt(app, conversation);
        let prepared_bot_prompts = crate::bots::prepare_bot_turn_prompts(
            app,
            conversation,
            last_user_api_content,
            memory_prompt.as_deref(),
        );
        let effective_set_or_bot_prompt = match (&prepared_bot_prompts, &set_system_prompt) {
            (Some(bot_p), _) => Some(bot_p.standing_instructions.clone()),
            (None, Some(set_p)) => Some(set_p.clone()),
            (None, None) => None,
        };
        let effective_memory_prompt = if prepared_bot_prompts.is_some() {
            // Bot prompt already incorporates global L1 read-only when `inherit_global_l1 = true`.
            None
        } else {
            memory_prompt.as_deref()
        };
        let knowledge_base_prompt = crate::chat::knowledge_base::mount_system_prompt(
            app,
            &effective_kb_ids,
            conversation.force_knowledge_search,
        );
        let mut prepared_prompt = agent_prepare::build_chat_prompt(
            &language,
            !main_image_paths.is_empty(),
            thinking_enabled,
            &skill_registry,
            &effective_chat_tools,
            runtime_tools_available,
            &available_builtin_tools,
            skill_id.as_deref(),
            active_skill_detail.as_ref(),
            conversation.assistant_snapshot.as_ref(),
            effective_set_or_bot_prompt.as_deref(),
            runtime_prompts.custom_system_prompt.as_str(),
            runtime_prompts.is_chat_runtime,
            effective_memory_prompt,
            runtime_prompts.agent_plan_prompt.as_deref(),
            Some(&agent_ask_user_prompt),
            project_prompt_context.as_ref(),
            workbench_dir.as_deref(),
            knowledge_base_prompt.as_deref(),
            &conversation.additional_directories,
        );
        let bot_turn_context =
            prepared_bot_prompts.and_then(|prompts| prompts.dynamic_turn_context);
        if !mentioned_builtin_plugins.is_empty() {
            let names: Vec<String> = mentioned_builtin_plugins
                .iter()
                .map(|item| format!("{} ({})", item.name, item.kind.to_uppercase()))
                .collect();
            prepared_prompt.context.push_str(&format!(
                "\n\n[用户在本轮消息中显式指定使用以下已启用插件/MCP：{}，请优先调用其对应的工具或技能完成任务。]",
                names.join("、")
            ));
        }
        crate::chat::tool_on_demand::update_prompt(&mut prepared_prompt.context, &tools);
        let mut conversation_context = String::new();
        let has_delegate_task = tools
            .iter()
            .any(|tool| tool.source == "native" && tool.name == "delegate_task");
        let has_submit_output = tools.iter().any(|tool| {
            tool.source == "native"
                && tool.name == crate::chat::orchestration::SUBMIT_OUTPUT_TOOL_NAME
        });
        if let Some(orchestration_prompt) = crate::chat::orchestration::builtin_runtime_instructions(
            app,
            &conversation.id,
            has_delegate_task,
            has_submit_output,
        ) {
            conversation_context.push_str(&format!("\n\n{orchestration_prompt}"));
        }
        if tools
            .iter()
            .any(|tool| tool.source == "native" && tool.name == crate::bots::tools::BOT_SEND_TOOL)
        {
            if let Some(bots_roster_ctx) =
                crate::bots::ordinary_chat_bots_context(app, conversation, last_user_api_content)
            {
                conversation_context.push_str(&format!("\n\n{bots_roster_ctx}"));
            }
        }
        if !settings.chat.default_language.trim().is_empty() {
            conversation_context.push_str(&format!(
            "\n\nResponse language: answer in {} unless the user explicitly asks for another language; this setting overrides matching the user's language.",
            crate::utils::language_name(&language)
        ));
        }
        // Study sources are reference material, not set instructions.
        if let Some(source) = crate::reading::chat::source_prompt(app, &conversation.id)? {
            conversation_context.push_str(&format!("\n\n{source}"));
        }
        if let Some(note) =
            crate::mcp::registry::unavailable_mcp_servers_note(&unavailable_mcp_servers)
        {
            conversation_context.push_str(&format!("\n\n{note}"));
        }
        if let Some(jobs) = resumed_jobs {
            conversation_context.push_str(
                "\n\nThe previous process ended mid-turn. Continue the original user request from \
             the recorded tool results. Do not repeat recorded tool effects. If an effect has no \
             saved result, verify its state before attempting it again.",
            );
            if !jobs.is_empty() {
                conversation_context.push_str(&format!(
                " Restored subagent jobs: {}. Use wait for those assignments rather than dispatching them again.",
                jobs.join(", ")
            ));
            }
        }

        prepared_prompt.context.push_str(&conversation_context);
        // Goal tools are absent from the provider-tools fallback, so only the tool run gets this.
        if let Some(goal_prompt) =
            crate::chat::goal::format_prompt(conversation.goal_state.as_ref())
                .filter(|_| goal_tools_available)
        {
            prepared_prompt
                .context
                .push_str(&format!("\n\n{goal_prompt}"));
        }

        let mut history = crate::chat::session_history::history(conversation)?;
        let source_anchor = history.active_leaf();
        history.set_system_prompt(&prepared_prompt.system);
        if let Some(result) = &auxiliary_vision_result {
            history.push(crate::chat::agent::history::RuntimeMessage::text(
                crate::chat::model::ModelRole::User,
                user_content_with_auxiliary_vision_result(None, result, &language),
            ));
        }
        let current_user_id = last_user_idx.map(|index| conversation.messages[index].id.clone());
        let request_projection = crate::chat::context_policy::MainRequestProjection {
            app: app.clone(),
            include_video: video_plan.send_video,
            image_omission: auxiliary_vision_result
                .as_ref()
                .and(current_user_id.clone()),
            user_message_id: current_user_id,
            video_reports: video_plan.reports.clone(),
            language: language.clone(),
        };
        let mut fallback_chat_tools = effective_chat_tools.clone();
        if skill_id.is_some() && fallback_chat_tools.skill_fallback_mode == "progressive" {
            fallback_chat_tools.skill_fallback_mode = "skill_md_only".to_string();
        }
        let fallback_plan_prompt = (!chat_mode)
            .then(|| crate::chat::plan::format_prompt(&conversation.agent_plan_state, None));
        let mut provider_tools_fallback_prompt = agent_prepare::build_chat_prompt(
            &language,
            !main_image_paths.is_empty(),
            thinking_enabled,
            &skill_registry,
            &fallback_chat_tools,
            false,
            &[],
            skill_id.as_deref(),
            active_skill_detail.as_ref(),
            conversation.assistant_snapshot.as_ref(),
            effective_set_or_bot_prompt.as_deref(),
            runtime_prompts.custom_system_prompt.as_str(),
            runtime_prompts.is_chat_runtime,
            effective_memory_prompt,
            fallback_plan_prompt.as_deref(),
            Some(&crate::chat::ask_user::format_prompt(false)),
            project_prompt_context.as_ref(),
            workbench_dir.as_deref(),
            knowledge_base_prompt.as_deref(),
            &conversation.additional_directories,
        );

        provider_tools_fallback_prompt
            .context
            .push_str(&conversation_context);

        let chat_host = std::sync::Arc::new(ChatAgentHost {
            source_anchor,
            source_branch_id: source_branch_id.clone(),
            workflow_hooks: if chat_mode {
                Default::default()
            } else {
                let mut runtime = crate::plugins::packages::hook_runtime(
                    &resources.hooks,
                    workbench_dir
                        .as_deref()
                        .map(PathBuf::from)
                        .unwrap_or_else(std::env::temp_dir),
                    "main".into(),
                    last_user_idx
                        .and_then(|index| conversation.messages.get(index))
                        .map(|m| m.content.clone()),
                );
                if resumed_jobs.is_some() {
                    runtime
                        .hooks
                        .retain(|hook| hook.event != "UserPromptSubmit");
                }
                runtime
            },
            app: app.clone(),
            run_id: run_id.clone(),
            // 多模型臂不直接落盘（最终由协调者统一 upsert + save），因此抑制 loop 的
            // mid-run 部分快照写盘，避免 N 条并发 run 同写 conversations/{id}.json 的竞态。
            suppress_partial_persist: arm.is_some(),
            interactive_approval: arm.is_none(),
            context_owner: arm.is_none()
                || (resolved_provider_id == conversation.provider_id
                    && resolved_model == conversation.model),
            // 生命周期 Hooks：无启用条目时为 None，loop 完全不感知。先用 `any_enabled`
            // 短路，没配 Hook 时连下面这几个 id / model 字符串都不分配（验收 6）。
            hooks: crate::chat::hooks::HookDispatcher::any_enabled(&settings.chat_tools.hooks)
                .then(|| {
                    crate::chat::hooks::HookDispatcher::new(
                        app.clone(),
                        &settings.chat_tools.hooks,
                        conversation.id.clone(),
                        run_id.clone(),
                        assistant_message_id.clone(),
                        workbench_dir
                            .as_deref()
                            .map(PathBuf::from)
                            .unwrap_or_else(std::env::temp_dir),
                        format!("{}:{}", provider.id, resolved_model),
                    )
                })
                .flatten(),
        });
        // probe（无头测试通道，仅 debug）：换用自动放行审批/consent/ask_user 的 host，
        // 否则模型调用敏感工具或 ask_user 会 await GUI 应答而永久挂起。
        #[cfg(debug_assertions)]
        let probe_host = std::sync::Arc::new(ProbeAgentHost {
            chat_host: chat_host.clone(),
            run_id: run_id.clone(),
            app: app.clone(),
        });
        let host: std::sync::Arc<dyn crate::chat::tool_runtime::ApplicationHost> = {
            #[cfg(debug_assertions)]
            {
                if probe {
                    probe_host.clone()
                } else {
                    chat_host.clone()
                }
            }
            #[cfg(not(debug_assertions))]
            {
                let _ = probe;
                chat_host.clone()
            }
        };
        let executor = std::sync::Arc::new(RegistryToolExecutor {
            app: app.clone(),
            skills: crate::skills::for_run(skill_registry.clone()),
            video_analysis: tokio::sync::Mutex::new(crate::chat::video_analysis::VideoTool::new(
                conversation.clone(),
                video_plan,
            )),
        });
        let max_output_tokens = chat_max_output_tokens_on_wire(
            Some(&provider),
            &resolved_model,
            settings.chat.max_output_tokens,
        );
        // 真实用量锚点：run 首次压缩检查前，用上一轮落盘 usage 把上下文占用锚定到 provider 实报值
        // （对齐 pi/opencode 的 ground-truth 口径，避免字符估算低估导致压缩过晚/超窗）。
        let (initial_anchor_total_tokens, initial_anchor_trailing_estimate) =
            resolve_usage_anchor(conversation, Some(&provider));
        state.chat_runtime().seed_context_measurement(
            &conversation.id,
            conversation.context_state.lifecycle_id,
            conversation.context_state.measurement_seq,
            conversation.context_state.request_measurement.as_ref(),
        );
        let (mcp_tool_ids, mcp_server_ids) =
            crate::mcp::registry::mcp_grants(&tools, &settings, allowed_mcp);
        let control = crate::chat::runtime_state::ChatRunControl::new(
            state.chat_runtime(),
            &conversation.id,
            run_generation,
        );
        let handle = crate::chat::agent::control::AgentRunHandle::new(
            crate::chat::agent::events::AgentRunIdentity {
                conversation_id: &conversation.id,
                run_id: &run_id,
                message_id: &assistant_message_id,
                generation: run_generation,
            },
            std::sync::Arc::new(control),
        );
        let events: std::sync::Arc<dyn crate::chat::agent::events::AgentEventSink> = {
            #[cfg(debug_assertions)]
            {
                if probe {
                    probe_host.clone()
                } else {
                    chat_host.clone()
                }
            }
            #[cfg(not(debug_assertions))]
            {
                chat_host.clone()
            }
        };
        let config = Box::new(crate::chat::session_policy::ApplicationRunConfig {
            state: state.inner(),
            provider_runtime: None,
            todo_state: conversation.agent_todo_state.clone(),
            conversation_id: conversation.id.clone(),
            tool_conversation_id: conversation.id.clone(),
            depth: 0,
            interactive_host: !probe,
            run_id: run_id.clone(),
            message_id: assistant_message_id.clone(),
            generation: run_generation,
            provider,
            model: resolved_model.clone(),
            history,
            runtime_context: Some(prepared_prompt.context),
            bot_turn_context,
            request_projection: Some(request_projection),
            tools,
            blocked_tool_calls,
            plan_state: if chat_mode {
                Default::default()
            } else {
                conversation.agent_plan_state.clone()
            },
            mcp_tool_ids,
            mcp_server_ids,
            settings: settings.as_ref().clone(),
            effective_chat_tools,
            bot_tools: crate::chat::tool_runtime::BotToolScope::for_conversation(
                app,
                conversation.bot_id.as_deref(),
            ),
            language,
            thinking_enabled,
            thinking_level,
            web_search_mode,
            max_output_tokens,
            retry_attempts,
            provider_tools_fallback_prompt,
            initial_cache_usage: super::context::conversation_cache_usage(conversation, &settings),
            initial_anchor_total_tokens,
            initial_anchor_trailing_estimate,
        });
        let turn_diff_baseline = (!runtime_prompts.is_chat_runtime && arm.is_none())
            .then(|| {
                crate::chat::turn_diff::spawn_baseline(
                    &conversation.id,
                    workbench_dir.as_deref().map(PathBuf::from),
                    conversation.worktree.is_some(),
                )
            })
            .flatten();
        Ok(PreparedReply::Session(Box::new(PreparedReplySession {
            config,
            host,
            executor,
            events,
            handle,
            completion: Box::new(ReplyCompletion {
                started_at,
                settings,
                run_id,
                assistant_message_id,
                source_anchor,
                source_branch_id,
                resolved_provider_id,
                resolved_model,
                skill_id,
                plan_mode,
                auxiliary_tool_records,
                turn_diff_baseline,
                protocol_guard,
                _reply_guard,
            }),
        })))
    })
}

fn run_prepared_reply<'a, 'state: 'a>(
    request: ReplyRequest<'a, 'state>,
    conversation: &'a mut Conversation,
    session: Box<PreparedReplySession<'a>>,
) -> impl std::future::Future<Output = Result<ArmReplyOutcome, String>> + Send + 'a + use<'a, 'state>
{
    Box::pin(async move {
        let PreparedReplySession {
            config,
            host,
            executor,
            events,
            handle,
            completion,
        } = *session;
        #[cfg(all(debug_assertions, target_os = "windows"))]
        crate::chat::probe::log_stack("starting model session");
        let result = crate::chat::session_policy::run_session(
            config,
            host,
            executor,
            events.as_ref(),
            handle,
        )
        .await;
        finish_prepared_reply(request, conversation, completion, result).await
    })
}

fn finish_prepared_reply<'a, 'state: 'a>(
    request: ReplyRequest<'a, 'state>,
    conversation: &'a mut Conversation,
    completion: Box<ReplyCompletion<'a>>,
    result: Result<
        crate::chat::session_policy::ApplicationRunResult,
        crate::chat::session_policy::ApplicationRunError,
    >,
) -> impl std::future::Future<Output = Result<ArmReplyOutcome, String>> + Send + 'a + use<'a, 'state>
{
    Box::pin(async move {
        let ReplyRequest {
            app,
            state,
            title_from_first_user,
            last_user_api_content,
            entry,
            arm,
            options,
            ..
        } = request;
        let ReplyCompletion {
            started_at,
            settings,
            run_id,
            assistant_message_id,
            source_anchor,
            source_branch_id,
            resolved_provider_id,
            resolved_model,
            skill_id,
            plan_mode,
            auxiliary_tool_records,
            turn_diff_baseline,
            mut protocol_guard,
            _reply_guard,
        } = *completion;
        let run_duration_ms = started_at.elapsed().as_millis() as u64;
        let (mut result, run_error) = match result {
            Ok(result) => (result, None),
            Err(crate::chat::session_policy::ApplicationRunError::Failed { cause, partial }) => {
                let error = partial
                    .degraded
                    .as_ref()
                    .and_then(|card| card.detail.clone())
                    .unwrap_or_else(|| cause.to_string());
                (*partial, Some(error))
            }
            Err(error) => {
                return finish_reply_failure(
                    app,
                    conversation,
                    &assistant_message_id,
                    &run_id,
                    arm.is_some(),
                    &mut protocol_guard,
                    error.to_string(),
                )
                .await;
            }
        };

        if let Some(error) = &run_error {
            result
                .degraded
                .get_or_insert_with(|| crate::chat::recovery_policy::DegradedAnswer {
                    kind: "unknown".into(),
                    reason: error.clone(),
                    detail: None,
                    text: error.clone(),
                });
        }

        let refreshed = crate::chat::repository::repository(app)
            .get(app, &conversation.id)
            .await
            .map_err(crate::chat::repository::repository_error);
        *conversation = match refreshed {
            Ok(conversation) => conversation,
            Err(error) => {
                if arm.is_some() {
                    protocol_guard.defer_terminal();
                    return Ok(ArmReplyOutcome {
                        history: None,
                        message: None,
                        error: Some(error),
                    });
                }
                return Err(error);
            }
        };
        // A saved document, not the wording of the final response, identifies a plan.
        let message_plan = if plan_mode
            && result.tool_records.iter().any(|tool| {
                tool.name == "save_plan"
                    && tool.status == crate::chat::agent::content::AgentToolStatus::Success
            }) {
            let latest = crate::chat::storage::load_conversation(app, &conversation.id)?;
            (crate::chat::plan::is_plan_mode(&latest.agent_plan_state)
                && latest.agent_plan_state.document.is_some())
            .then(|| latest.agent_plan_state.clone())
        } else {
            None
        };
        let (projected_tools, projected_blocks) = crate::chat::agent_presentation::project_snapshot(
            &result.tool_records,
            &result.segments,
            Some(&run_id),
        );
        let mut segments = auxiliary_tool_segments(&auxiliary_tool_records);
        segments.extend(projected_blocks);
        let mut tool_records = auxiliary_tool_records;
        tool_records.extend(projected_tools);
        let promoted_answer_segments = if arm.is_none()
            && matches!(
                result.status,
                crate::chat::agent::types::AgentRunStatus::Completed
            )
            && result.degraded.is_none()
        {
            segments = super::messages::normalize_assistant_segments(
                &result.content,
                result.reasoning.as_deref(),
                &tool_records,
                segments,
            );
            let pending_main_work = crate::chat::sub_agent::delivery::has_pending_main_work(
                state.inner(),
                &conversation.id,
            );
            super::messages::promote_completed_answer_segments(
                &mut segments,
                &tool_records,
                &result.content,
                pending_main_work,
            )
        } else {
            Vec::new()
        };
        // 模型原生生成的图片（Gemini native image gen，任务 07-24）→ assistant 消息级 artifacts，
        // 前端答案下方图片画廊直接展示（消费 message.artifacts）。空则无开销。
        let artifacts = generated_image_artifacts(&result.images);
        let run_entry = agent_run_entry_label(entry);
        let history_commit = ReplyHistoryCommit {
            compaction: super::reply_runtime::RunCompaction {
                boundaries: result.compaction_boundaries,
                summary: result.compaction_summary,
            },
            history: result.history,
            source_anchor,
            branch_id: source_branch_id,
        };
        if let Some(arm) = arm {
            // 多模型臂：构造 assistant 消息但**不落盘**，交协调者统一合并 + 一次性 save。
            let mut message = build_assistant_message(
                assistant_message_id,
                result.content,
                result.reasoning,
                artifacts,
                tool_records,
                result.api_messages,
                segments,
                skill_id.as_deref(),
                Some(run_entry),
                Some(crate::chat::agent_presentation::run_status(&result.status)),
                result.usage,
                result.last_step_usage,
                message_plan,
                Some((
                    arm.group_id.clone(),
                    resolved_provider_id.clone(),
                    resolved_model.clone(),
                )),
            );
            // 降级兜底的结构化描述挂到消息上，前端渲染成独立错误卡片（正文不再混故障文案）。
            message.run_duration_ms = Some(run_duration_ms);
            message.cache_pair_input = result.cache_pairs.map(|pair| pair.0);
            message.cache_pair_read = result.cache_pairs.map(|pair| pair.1);
            message.degraded = result.degraded;
            protocol_guard.defer_terminal();
            return Ok(ArmReplyOutcome {
                history: Some(history_commit),
                message: Some(message),
                error: run_error,
            });
        }
        let terminal_outcome =
            crate::chat::agent_presentation::run_status(&result.status).to_string();
        let goal_assistant_message_id = assistant_message_id.clone();
        let goal_run = conversation
            .goal_state
            .as_ref()
            .filter(|g| g.active_run_id.as_deref() == Some(run_id.as_str()))
            .map(|g| (g.id.clone(), result.content.clone()));
        let terminal_content = if result
            .degraded
            .as_ref()
            .is_some_and(|card| card.text == result.content)
        {
            String::new()
        } else {
            crate::chat::protocol::terminal_content(&result.content).to_owned()
        };
        let goal_usage = result.usage.clone();
        let run_plan_update = message_plan.clone();
        let turn_diff = crate::chat::turn_diff::finish_turn_diff(
            app,
            &conversation.id,
            turn_diff_baseline,
            &tool_records,
        )
        .await;
        push_assistant_message(
            app,
            state,
            &settings,
            conversation,
            assistant_message_id,
            result.content,
            result.reasoning,
            artifacts,
            tool_records,
            result.api_messages,
            segments,
            skill_id.as_deref(),
            title_from_first_user,
            Some(run_entry),
            Some(crate::chat::agent_presentation::run_status(&result.status)),
            run_duration_ms,
            result.usage,
            result.last_step_usage,
            message_plan,
            result.degraded,
            None,
            Some(history_commit),
            turn_diff,
        )
        .await?;
        if let Some((goal_id, content)) = goal_run {
            *conversation = crate::chat::goal::record_run(
                app,
                &conversation.id,
                &goal_id,
                &run_id,
                &goal_assistant_message_id,
                &content,
                goal_usage.as_ref(),
                last_user_api_content.is_none(),
            )
            .await?;
        }
        if let Some(plan_state) = run_plan_update {
            crate::chat::protocol::emit_run_event(
                app,
                &run_id,
                crate::chat::protocol::ChatRunEvent::PlanUpdated {
                    plan_state: (&plan_state).into(),
                },
            );
        }
        for segment in &promoted_answer_segments {
            crate::chat::protocol::emit_run_event(
                app,
                &run_id,
                crate::chat::protocol::ChatRunEvent::TextDelta {
                    delta: String::new(),
                    segment: Some(crate::chat::protocol::ChatSegmentPayload::from(segment)),
                },
            );
        }
        if !options.silent_terminal.is_some_and(|terminal| {
            terminal.defer(
                &mut protocol_guard,
                &run_id,
                &terminal_outcome,
                &terminal_content,
                conversation.revision,
            )
        }) {
            crate::chat::protocol::finish_run(
                app,
                &run_id,
                &terminal_outcome,
                &terminal_content,
                conversation.revision,
            );
        }
        if let Some(error) = run_error {
            return Err(error);
        }
        Ok(ArmReplyOutcome {
            history: None,
            message: None,
            error: None,
        })
    })
}

fn append_voice_orchestration_tools(
    tools: &mut Vec<crate::mcp::types::ChatToolDefinition>,
    is_brain: bool,
) {
    if is_brain {
        tools.extend(
            [crate::app_mcp::TOOL_SEARCH, crate::app_mcp::TOOL_CALL]
                .map(crate::app_mcp::native_voice_gateway),
        );
    }
}

/// Preparation cancellation and agent-loop failures share the same terminal
/// protocol and latest persisted conversation, including a concurrently paused Goal.
async fn finish_reply_failure(
    app: &AppHandle,
    conversation: &mut Conversation,
    assistant_message_id: &str,
    run_id: &str,
    is_arm: bool,
    protocol_guard: &mut crate::chat::protocol::RegisteredRunGuard,
    error: String,
) -> Result<ArmReplyOutcome, String> {
    if is_arm {
        protocol_guard.defer_terminal();
        return Ok(ArmReplyOutcome {
            history: None,
            message: None,
            error: Some(error),
        });
    }
    let (terminal_content, terminal_revision) = match crate::chat::repository::repository(app)
        .get(app, &conversation.id)
        .await
    {
        Ok(latest) => {
            let content = latest
                .messages
                .iter()
                .find(|message| message.id == assistant_message_id)
                .map(|message| message.content.clone())
                .unwrap_or_default();
            let revision = latest.revision;
            *conversation = latest;
            (content, revision)
        }
        Err(_) => (String::new(), conversation.revision),
    };
    crate::chat::protocol::finish_run(
        app,
        run_id,
        if error == "cancelled" {
            "cancelled"
        } else {
            "error"
        },
        &terminal_content,
        terminal_revision,
    );
    Err(error)
}

pub(super) fn agent_run_entry_label(entry: crate::chat::agent::AgentRunEntry) -> &'static str {
    match entry {
        crate::chat::agent::AgentRunEntry::Send => "send",
        crate::chat::agent::AgentRunEntry::Regenerate => "regenerate",
    }
}

/// 把模型原生生成的图片（`GenerateOutput.images`，任务 07-24）转成 assistant 消息级
/// `ChatToolArtifact`：`data:{mime};base64,{data}` 内联，name `generated-image-{i}.{ext}`
/// （1 基）。复用 image_generation 的 `extension_for_mime` / `decoded_base64_len`，与 Mixer
/// 出图工具的 artifact 形态保持一致。空输入 → 空 Vec（无开销）。
fn generated_image_artifacts(
    images: &[crate::chat::model::GeneratedImageData],
) -> Vec<crate::mcp::types::ChatToolArtifact> {
    use crate::chat::image_generation::{decoded_base64_len, extension_for_mime};
    images
        .iter()
        .enumerate()
        .map(|(idx, image)| {
            let extension = extension_for_mime(&image.mime_type);
            crate::mcp::types::ChatToolArtifact {
                id: None,
                name: format!("generated-image-{}.{}", idx + 1, extension),
                mime_type: image.mime_type.clone(),
                data_url: format!("data:{};base64,{}", image.mime_type, image.data),
                size_bytes: decoded_base64_len(&image.data),
                path: None,
            }
        })
        .collect()
}

fn append_main_subagent_tools(
    tools: &mut Vec<crate::mcp::ChatToolDefinition>,
    settings: &crate::settings::Settings,
    agents: &[crate::agents::AgentDefinition],
    chat_mode: bool,
    builder_mode: bool,
    parallel_answer: bool,
) {
    if !chat_mode && !builder_mode {
        crate::chat::sub_agent::append_tool_definitions(tools, settings, agents);
        if parallel_answer {
            tools.retain(|tool| {
                tool.source != "native" || tool.name != crate::chat::sub_agent::TASK_TOOL_NAME
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chat::model::GeneratedImageData;

    #[tokio::test]
    async fn dropped_preparation_retires_admitted_generation_and_preserves_sibling_run() {
        let state = crate::state::test_app_state();
        let first = admit_reply_generation(&state, "conversation", None).unwrap();
        let sibling = admit_reply_generation(&state, "conversation", None).unwrap();
        let generation = first.run_generation;
        let sibling_generation = sibling.run_generation;
        let preparation = async move {
            let _admission = first;
            std::future::pending::<()>().await;
        };
        let mut preparation = Box::pin(preparation);
        assert!(futures::poll!(preparation.as_mut()).is_pending());
        assert!(state
            .chat_runtime()
            .is_generation_active("conversation", generation));
        drop(preparation);
        assert!(!state
            .chat_runtime()
            .is_generation_active("conversation", generation));
        assert!(state
            .chat_runtime()
            .is_generation_active("conversation", sibling_generation));
        drop(sibling);
        assert!(!state.chat_runtime().has_active_reply("conversation"));
        assert!(admit_reply_generation(&state, "conversation", None).is_ok());
    }

    #[test]
    fn plan_delegation_respects_chat_builder_and_depth_gates() {
        let plan = crate::chat::types::AgentPlanState {
            mode: crate::chat::types::AgentPlanMode::Plan,
            ..Default::default()
        };
        let mut settings = crate::settings::Settings::default();
        for (chat_mode, builder_mode, parallel_answer, depth, expected_task, expected_wait) in [
            (false, false, false, 2, true, true),
            (false, false, false, 0, false, true),
            (false, false, false, -1, true, true),
            (true, false, false, 2, false, false),
            (false, true, false, 2, false, false),
            (false, false, true, 2, false, true),
        ] {
            settings.chat_tools.task_max_recursion_depth = depth;
            let mut tools = Vec::new();
            append_main_subagent_tools(
                &mut tools,
                &settings,
                &[],
                chat_mode,
                builder_mode,
                parallel_answer,
            );
            let task = tools
                .iter()
                .any(|tool| tool.name == crate::chat::sub_agent::TASK_TOOL_NAME);
            let wait = tools
                .iter()
                .any(|tool| tool.name == crate::chat::sub_agent::WAIT_TOOL_NAME);
            assert_eq!(task, expected_task);
            assert_eq!(wait, expected_wait);
            assert_eq!(
                crate::chat::sub_agent::task::require_task_tool(&tools).is_ok(),
                expected_task,
            );
            if parallel_answer {
                assert!(tools.iter().any(|tool| tool.name == "eval"));
            }
            assert_eq!(
                crate::chat::plan::format_prompt(&plan, task.then_some("# Delegation"))
                    .contains("read-only planning investigations"),
                expected_task,
            );
        }
    }

    #[test]
    fn orchestration_tools_are_appended_only_for_the_brain() {
        let mut conversation: Conversation = serde_json::from_value(serde_json::json!({
            "id": "test", "title": "test", "provider_id": "provider", "model": "model",
            "messages": [], "created_at": 1, "updated_at": 1
        }))
        .unwrap();
        let mut tools = vec![crate::mcp::types::native_web_fetch_tool()];
        append_voice_orchestration_tools(
            &mut tools,
            crate::chat::voice_orchestrator::is_brain_conversation(&conversation),
        );
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0].name, "web_fetch");

        conversation.assistant_snapshot = Some(
            serde_json::from_value(serde_json::json!({
                "id": "asst_voice_orchestrator", "name": "Voice"
            }))
            .unwrap(),
        );
        append_voice_orchestration_tools(
            &mut tools,
            crate::chat::voice_orchestrator::is_brain_conversation(&conversation),
        );
        assert_eq!(
            tools
                .iter()
                .map(|tool| tool.name.as_str())
                .collect::<Vec<_>>(),
            ["web_fetch", "tool_search", "tool_call",]
        );
    }

    /// 任务 07-24：Gemini 原生出图 → assistant 消息级 artifacts。转换产出 data_url 前缀 +
    /// size_bytes，穿过 build_assistant_message 后落在 ChatMessage.artifacts。
    #[test]
    fn native_image_becomes_assistant_message_artifact() {
        let images = vec![GeneratedImageData {
            mime_type: "image/png".to_string(),
            // base64("hello") = "aGVsbG8=" → 解码 5 字节。
            data: "aGVsbG8=".to_string(),
        }];
        let artifacts = generated_image_artifacts(&images);

        let message = build_assistant_message(
            "msg_test".to_string(),
            "这是图片。".to_string(),
            None,
            artifacts,
            Vec::new(),
            Vec::new(),
            Vec::new(),
            None,
            Some("send"),
            Some("completed"),
            None,
            None,
            None,
            None,
        );

        assert_eq!(message.artifacts.len(), 1);
        let artifact = &message.artifacts[0];
        assert_eq!(artifact.name, "generated-image-1.png");
        assert_eq!(artifact.mime_type, "image/png");
        assert!(artifact.data_url.starts_with("data:image/png;base64,"));
        assert!(artifact.data_url.ends_with("aGVsbG8="));
        assert_eq!(artifact.size_bytes, Some(5));
    }
}
