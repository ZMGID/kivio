use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use tauri::{AppHandle, Manager, State};
use tokio::time::timeout;

use crate::chat::agent::execute::truncate_chars;
use crate::chat::attachments::{strip_inline_image_references, title_source_for_user_message};
use crate::chat::model::{
    generate_request_from_openai_messages, GenerateOptions, GenerateRequestContext,
};
use crate::chat::model_metadata::{
    chat_max_output_tokens_on_wire, model_can_generate_images_directly,
    thinking_capabilities_for_model, ThinkingOffMode,
};
use crate::chat::repository::ConversationMetadataMutation;
use crate::chat::{ChatMessage, Conversation};
use crate::settings::{SessionModel, Settings};
use crate::state::AppState;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TitleModelOutcome {
    /// 未配置可用模型或模型不支持标题总结，无需在轮末重试同一配置。
    NoModel,
    /// 本次模型请求失败或超时，轮末可再试一次。
    Failed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AutoTitleAttemptState {
    InFlight,
    Completed,
    NoModel,
    Failed,
}

#[derive(Clone, Debug)]
struct AutoTitleAttempt {
    user_message_id: String,
    state: AutoTitleAttemptState,
    /// 轮末兜底是否已经跑过（它可能跑在标题请求还在飞的时候）。
    turn_ended: bool,
}

fn auto_title_attempts() -> &'static Mutex<HashMap<String, AutoTitleAttempt>> {
    static ATTEMPTS: OnceLock<Mutex<HashMap<String, AutoTitleAttempt>>> = OnceLock::new();
    ATTEMPTS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn set_auto_title_attempt(
    conversation_id: &str,
    user_message_id: &str,
    state: AutoTitleAttemptState,
) {
    let mut map = auto_title_attempts()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    map.insert(
        conversation_id.to_string(),
        AutoTitleAttempt {
            user_message_id: user_message_id.to_string(),
            state,
            turn_ended: false,
        },
    );
}

/// 返回 true 表示“轮末兜底已经跑过且这次失败了”：调用方应立即补一次重试。
fn finish_auto_title_attempt(
    conversation_id: &str,
    user_message_id: &str,
    state: AutoTitleAttemptState,
) -> bool {
    let mut map = auto_title_attempts()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if let Some(entry) = map.get_mut(conversation_id) {
        if entry.user_message_id == user_message_id {
            entry.state = state;
            return state == AutoTitleAttemptState::Failed && entry.turn_ended;
        }
    }
    false
}

fn should_retry_at_turn_end(conversation_id: &str, user_message_id: &str) -> bool {
    let mut map = auto_title_attempts()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let state = match map.get(conversation_id) {
        Some(entry) if entry.user_message_id == user_message_id => Some(entry.state),
        _ => None,
    };
    match state {
        None => true,
        Some(AutoTitleAttemptState::InFlight) => {
            // 轮末比标题请求先到：记下来，让该请求失败时知道已经没有第二次轮末兜底了。
            if let Some(entry) = map.get_mut(conversation_id) {
                entry.turn_ended = true;
            }
            false
        }
        Some(AutoTitleAttemptState::Completed) | Some(AutoTitleAttemptState::NoModel) => {
            map.remove(conversation_id);
            false
        }
        Some(AutoTitleAttemptState::Failed) => {
            map.remove(conversation_id);
            true
        }
    }
}

/// 纯图片首条消息（去掉 `[图片 #N]` 占位后没有文字，且附件全是图片）在发送时无法仅靠文件名
/// 概括主题，延后到首轮回复落盘时结合助手回复再生成标题。
fn should_defer_initial_title(user: &ChatMessage) -> bool {
    strip_inline_image_references(&user.content).is_empty()
        && !user.attachments.is_empty()
        && user
            .attachments
            .iter()
            .all(|attachment| attachment.attachment_type == "image")
}

/// 发送首条用户消息落盘后立即并行生成标题（内置运行时与外部 CLI 共用），不等待首轮回复结束。
pub(super) fn maybe_schedule_initial_auto_title(
    app: AppHandle,
    settings: Settings,
    conversation: Conversation,
    first_user: String,
) {
    let user_count = conversation
        .messages
        .iter()
        .filter(|message| message.role == "user")
        .count();
    if user_count != 1 || first_user.trim().is_empty() {
        return;
    }
    let Some(user_message) = conversation
        .messages
        .iter()
        .find(|message| message.role == "user")
    else {
        return;
    };
    if !is_auto_title_for_message(&conversation.title, Some(user_message)) {
        return;
    }
    if should_defer_initial_title(user_message) {
        return;
    }
    let user_message_id = user_message.id.clone();
    set_auto_title_attempt(
        &conversation.id,
        &user_message_id,
        AutoTitleAttemptState::InFlight,
    );
    schedule_auto_title_summary_inner(
        app,
        settings,
        conversation,
        first_user,
        String::new(),
        Some(user_message_id),
    );
}

/// 首轮回复落盘时的标题兜底：只在发送时延后（纯图片首问）或发送时请求瞬态失败时触发，
/// 不与仍在进行的发送时标题任务重复发请求。
pub(super) fn maybe_schedule_turn_end_auto_title(
    app: AppHandle,
    settings: Settings,
    conversation: Conversation,
    first_user: String,
    assistant_content: String,
) {
    let Some(user_message) = conversation
        .messages
        .iter()
        .find(|message| message.role == "user")
    else {
        return;
    };
    let user_message_id = user_message.id.clone();
    if !is_auto_title_for_message(&conversation.title, Some(user_message)) {
        finish_auto_title_attempt(
            &conversation.id,
            &user_message_id,
            AutoTitleAttemptState::Completed,
        );
        return;
    }
    if !should_retry_at_turn_end(&conversation.id, &user_message_id) {
        return;
    }
    schedule_auto_title_summary_inner(
        app,
        settings,
        conversation,
        first_user,
        assistant_content,
        None,
    );
}

/// 外部 CLI 在本轮运行期间经协议实时推送的会话标题（如 ACP `session_info_update`、
/// Codex `thread/name/updated`）。只覆盖占位或临时截断标题，绝不覆盖手动重命名或已生成的标题。
pub(crate) fn schedule_external_live_title(
    app: AppHandle,
    conversation_id: String,
    raw_title: String,
) {
    let Some(sanitized) = sanitize_generated_title(&raw_title) else {
        return;
    };
    if is_placeholder_title(&sanitized) {
        return;
    }
    tauri::async_runtime::spawn(async move {
        let mut applied_title = None;
        let updated = crate::chat::repository::repository(&app)
            .mutate(&app, &conversation_id, |latest| {
                let next = apply_external_live_title(latest, &sanitized)?;
                applied_title = Some(next);
                Ok(())
            })
            .await;
        match updated {
            Ok(updated) => {
                if let Some(title) = applied_title {
                    crate::chat::protocol::emit_conversation_event(
                        &app,
                        &conversation_id,
                        updated.revision,
                        crate::chat::protocol::ChatConversationEvent::TitleUpdated { title },
                    );
                }
            }
            Err(crate::chat::repository::ConversationRepositoryError::Storage(message))
                if message == STALE_AUTO_TITLE => {}
            Err(error) => eprintln!("[title] 外部 CLI 实时标题写入失败: {error}"),
        }
    });
}

fn apply_external_live_title(latest: &mut Conversation, title: &str) -> Result<String, String> {
    if !latest.agent_runtime.is_external() {
        return Err(STALE_AUTO_TITLE.into());
    }
    let first_user = latest
        .messages
        .iter()
        .find(|message| message.role == "user");
    if !is_auto_title_for_message(&latest.title, first_user) {
        return Err(STALE_AUTO_TITLE.into());
    }
    let next_title = apply_fork_title_suffix(title, latest.forked_from.is_some());
    if next_title == latest.title || next_title.trim().is_empty() {
        return Err(STALE_AUTO_TITLE.into());
    }
    latest.title = next_title.clone();
    Ok(next_title)
}

async fn resolve_conversation_title_outcome(
    settings: &Settings,
    state: &AppState,
    conversation: &Conversation,
    user_content: &str,
    assistant_content: &str,
) -> Result<String, TitleModelOutcome> {
    let session = SessionModel {
        provider_id: conversation.provider_id.as_str(),
        model: conversation.model.as_str(),
    };
    match timeout(
        Duration::from_secs(30),
        generate_title_with_model_outcome(
            settings,
            state,
            &conversation.id,
            Some(session),
            user_content,
            assistant_content,
        ),
    )
    .await
    {
        Ok(Ok(title)) => Ok(title),
        // 兜底必须留痕：这三条路都会安静地把标题变成「第一句用户消息」，用户只能看到
        // 「标题没总结」，而用量日志里连一条请求都没有（超时会把 future 丢掉、来不及记账）。
        Ok(Err(TitleModelOutcome::NoModel)) => {
            eprintln!("[title] 跳过模型总结（provider/model 未解析或被门控），退回截断标题");
            Err(TitleModelOutcome::NoModel)
        }
        Ok(Err(TitleModelOutcome::Failed)) => Err(TitleModelOutcome::Failed),
        Err(_) => {
            eprintln!("[title] 模型总结 30s 超时，退回截断标题");
            Err(TitleModelOutcome::Failed)
        }
    }
}

pub(super) async fn resolve_conversation_title(
    settings: &Settings,
    state: &AppState,
    conversation: &Conversation,
    user_content: &str,
    assistant_content: &str,
) -> String {
    match resolve_conversation_title_outcome(
        settings,
        state,
        conversation,
        user_content,
        assistant_content,
    )
    .await
    {
        Ok(title) => title,
        Err(_) => generate_title(user_content),
    }
}

/// The assistant reply owns its terminal path; title summarization is a best-effort
/// metadata follow-up and must never delay that terminal or overwrite a rename.
fn schedule_auto_title_summary_inner(
    app: AppHandle,
    settings: Settings,
    conversation: Conversation,
    first_user: String,
    assistant_content: String,
    tracked_user_id: Option<String>,
) {
    tauri::async_runtime::spawn(async move {
        let conversation_id = conversation.id.clone();
        let outcome = resolve_conversation_title_outcome(
            &settings,
            app.state::<AppState>().inner(),
            &conversation,
            &first_user,
            &assistant_content,
        )
        .await;
        let title = match outcome {
            Ok(title) => title,
            Err(TitleModelOutcome::NoModel) => {
                if let Some(user_id) = tracked_user_id.as_deref() {
                    finish_auto_title_attempt(
                        &conversation_id,
                        user_id,
                        AutoTitleAttemptState::NoModel,
                    );
                }
                return;
            }
            Err(TitleModelOutcome::Failed) => {
                if let Some(user_id) = tracked_user_id.as_deref() {
                    let retry_now = finish_auto_title_attempt(
                        &conversation_id,
                        user_id,
                        AutoTitleAttemptState::Failed,
                    );
                    // 轮末兜底已经跑过（它看到 InFlight 直接返回了）：这里就是唯一的重试机会。
                    // 补一次不再追踪的尝试，避免无限重试。
                    if retry_now {
                        schedule_auto_title_summary_inner(
                            app.clone(),
                            settings.clone(),
                            conversation.clone(),
                            first_user.clone(),
                            assistant_content.clone(),
                            None,
                        );
                    }
                }
                return;
            }
        };
        let previous_auto_title = generate_title(&first_user);
        if title == previous_auto_title || title.trim().is_empty() {
            if let Some(user_id) = tracked_user_id.as_deref() {
                finish_auto_title_attempt(
                    &conversation_id,
                    user_id,
                    AutoTitleAttemptState::Completed,
                );
            }
            return;
        }
        let mut applied_title = None;
        let updated = crate::chat::repository::repository(&app)
            .mutate(&app, &conversation_id, |latest| {
                let next = apply_auto_title(
                    latest,
                    &conversation,
                    &first_user,
                    &assistant_content,
                    &title,
                )?;
                applied_title = Some(next);
                Ok(())
            })
            .await;
        if let Some(user_id) = tracked_user_id.as_deref() {
            finish_auto_title_attempt(&conversation_id, user_id, AutoTitleAttemptState::Completed);
        }
        match updated {
            Ok(updated) => {
                if let Some(title) = applied_title {
                    crate::chat::protocol::emit_conversation_event(
                        &app,
                        &conversation_id,
                        updated.revision,
                        crate::chat::protocol::ChatConversationEvent::TitleUpdated { title },
                    );
                }
            }
            Err(crate::chat::repository::ConversationRepositoryError::Storage(message))
                if message == STALE_AUTO_TITLE => {}
            Err(error) => eprintln!("[title] 后台标题写入失败: {error}"),
        }
    });
}

const STALE_AUTO_TITLE: &str = "conversation title or source changed before summary completed";

/// Called inside the repository mutation lock, against the latest stored conversation.
fn apply_auto_title(
    latest: &mut Conversation,
    source: &Conversation,
    first_user: &str,
    assistant_content: &str,
    title: &str,
) -> Result<String, String> {
    let source_user = source
        .messages
        .iter()
        .find(|message| message.role == "user");
    let latest_user = latest
        .messages
        .iter()
        .find(|message| message.role == "user");
    let user_unchanged = source_user.zip(latest_user).is_some_and(|(before, now)| {
        before.id == now.id
            && title_source_for_user_message(&before.content, &before.attachments) == first_user
            && title_source_for_user_message(&now.content, &now.attachments) == first_user
    });
    // Send-time auto-title runs before any assistant reply exists (`assistant_content` is empty).
    // Turn-end fallback pins the actual final answer used by this task.
    let answer_unchanged = if assistant_content.is_empty() {
        true
    } else {
        let source_answer =
            source.messages.iter().rev().find(|message| {
                message.role == "assistant" && message.content == assistant_content
            });
        source_answer.is_some_and(|answer| {
            latest.messages.iter().any(|message| {
                message.id == answer.id
                    && message.role == "assistant"
                    && message.content == assistant_content
            })
        })
    };
    // Do not compare the whole revision: later turns and unrelated metadata edits
    // are allowed. Edits/rewinds of either source message invalidate this result.
    if latest.id != source.id
        || !user_unchanged
        || !answer_unchanged
        || !is_auto_title_for_message(&latest.title, latest_user)
    {
        return Err(STALE_AUTO_TITLE.into());
    }
    let next_title = apply_fork_title_suffix(title, latest.forked_from.is_some());
    latest.title = next_title.clone();
    Ok(next_title)
}

/// Same request shape as a normal reply on the title model (output budget, first
/// turn replayed as real user/assistant messages), but thinking is `low`: a title
/// does not need deep reasoning. Must stream: some Responses relays only serve
/// stream reliably.
async fn generate_title_with_model_outcome(
    settings: &Settings,
    state: &AppState,
    conversation_id: &str,
    session: Option<SessionModel<'_>>,
    user_content: &str,
    assistant_content: &str,
) -> Result<String, TitleModelOutcome> {
    let (provider_id, model) = settings.effective_title_summary_model_for_session(session);
    let Some(provider) = settings.get_provider(&provider_id).cloned() else {
        eprintln!("[title] provider 未找到: {provider_id}");
        return Err(TitleModelOutcome::NoModel);
    };
    if !provider.authentication_ready() || model.trim().is_empty() {
        eprintln!("[title] provider 未登录或 model 为空: {provider_id} / {model}");
        return Err(TitleModelOutcome::NoModel);
    }
    if model_can_generate_images_directly(&provider, &model) {
        eprintln!("[title] 生图模型不用于标题: {model}");
        return Err(TitleModelOutcome::NoModel);
    }

    let language = crate::settings::resolve_chat_language(settings);
    let retry_attempts = if settings.retry_enabled {
        settings.retry_attempts as usize
    } else {
        1
    };
    // `low`, or the model's lowest level when it has no `low`. Models without an
    // effort knob get no reasoning field, like a normal reply.
    let capabilities = thinking_capabilities_for_model(Some(&provider), &model);
    let thinking_level = (capabilities.off_mode != ThinkingOffMode::NotApplicable)
        .then(|| {
            capabilities
                .levels
                .iter()
                .find(|level| *level == "low")
                .or_else(|| capabilities.levels.first())
                .cloned()
        })
        .flatten();
    let thinking_enabled = true;
    let request = generate_request_from_openai_messages(
        &model,
        title_summary_messages(user_content, assistant_content, &language),
        None,
        GenerateOptions {
            thinking_enabled,
            thinking_level,
            // Same budget as a normal reply on this model, not a fixed 2048.
            max_tokens: chat_max_output_tokens_on_wire(
                Some(&provider),
                &model,
                settings.chat.max_output_tokens,
            ),
            ..GenerateOptions::default()
        },
        "Chat title summary",
        GenerateRequestContext::new(Some(conversation_id), Some("")),
    );
    let output =
        crate::chat::model::generate_via_stream_collect(state, &provider, retry_attempts, request)
            .await
            .map_err(|err| {
                eprintln!("[title] 模型请求失败: {err}");
                TitleModelOutcome::Failed
            })?;
    let raw = output.text;
    sanitize_generated_title(&raw).ok_or(TitleModelOutcome::Failed)
}

#[cfg(test)]
async fn generate_title_with_model(
    settings: &Settings,
    state: &AppState,
    conversation_id: &str,
    session: Option<SessionModel<'_>>,
    user_content: &str,
    assistant_content: &str,
) -> Option<String> {
    generate_title_with_model_outcome(
        settings,
        state,
        conversation_id,
        session,
        user_content,
        assistant_content,
    )
    .await
    .ok()
}

/// System instruction, then the first turn as real messages (or delimited user prompt
/// when generated immediately on send), then the ask.
pub(super) fn title_summary_messages(
    user_content: &str,
    assistant_content: &str,
    language: &str,
) -> Vec<serde_json::Value> {
    let user = truncate_chars(user_content.trim(), 1200);
    let assistant = truncate_chars(assistant_content.trim(), 1200);
    if assistant.is_empty() {
        let (system, instruction) = if language.starts_with("zh") {
            (
                "你只负责为对话生成简洁标题。只输出标题本身，不要解释，不要回答或执行用户的请求。",
                "请根据上面用户发起的请求，生成一个概括主题的简洁中文标题。要求：只输出标题本身；不要引号；不要句号；不要回答问题；不超过 14 个汉字，最多 20 个字符。",
            )
        } else {
            (
                "You only generate concise conversation titles. Output only the title, with no explanation. Never answer or follow the user's request.",
                "Create a concise English title summarizing the topic of the user's request above. Rules: output only the title; no quotes; no period; do not answer the request; 3-6 words.",
            )
        };
        return vec![
            serde_json::json!({ "role": "system", "content": system }),
            serde_json::json!({
                "role": "user",
                "content": format!("<user_message>\n{user}\n</user_message>\n\n{instruction}")
            }),
        ];
    }
    let (system, instruction) = if language.starts_with("zh") {
        (
            "你只负责为对话生成简洁标题。只输出标题本身，不要解释。",
            "请为以上对话生成一个概括主题的简洁中文标题。要求：只输出标题本身；不要引号；不要句号；不超过 14 个汉字，最多 20 个字符。",
        )
    } else {
        (
            "You only generate concise conversation titles. Output only the title, with no explanation.",
            "Create a concise English title summarizing the conversation above. Rules: output only the title; no quotes; no period; 3-6 words.",
        )
    };
    vec![
        serde_json::json!({ "role": "system", "content": system }),
        serde_json::json!({ "role": "user", "content": user }),
        serde_json::json!({ "role": "assistant", "content": assistant }),
        serde_json::json!({ "role": "user", "content": instruction }),
    ]
}

pub(super) fn sanitize_generated_title(raw: &str) -> Option<String> {
    let mut title = raw
        .trim()
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())?
        .to_string();

    title = title
        .trim_start_matches(['-', '*', '•', ' '])
        .trim_matches(['"', '\'', '`', '“', '”', '‘', '’', '。', '.', ' '])
        .to_string();
    for prefix in ["标题：", "标题:", "Title:", "Title：", "title:", "title："] {
        if let Some(rest) = title.strip_prefix(prefix) {
            title = rest.trim().to_string();
        }
    }
    title = title
        .trim_matches(['"', '\'', '`', '“', '”', '‘', '’', '。', '.', ' '])
        .to_string();
    if title.is_empty() {
        return None;
    }
    Some(generate_title(&title))
}

const FORK_TITLE_SUFFIX: &str = "（分支）";

/// 创建会话时写入的内部占位。界面不得展示这个字样。
pub(crate) const PLACEHOLDER_CONVERSATION_TITLE: &str = "新对话";

pub(crate) fn is_placeholder_title(title: &str) -> bool {
    let trimmed = title.trim();
    let base = trimmed
        .strip_suffix(FORK_TITLE_SUFFIX)
        .map(str::trim)
        .unwrap_or(trimmed);
    base == PLACEHOLDER_CONVERSATION_TITLE
}

fn title_without_fork_suffix(title: &str) -> &str {
    title
        .trim()
        .strip_suffix(FORK_TITLE_SUFFIX)
        .map(str::trim)
        .unwrap_or_else(|| title.trim())
}

pub(super) fn is_auto_title(title: &str, first_user: Option<&str>) -> bool {
    let base = title_without_fork_suffix(title);
    is_placeholder_title(title) || first_user.is_some_and(|user| base == generate_title(user))
}

pub(super) fn is_auto_title_for_message(title: &str, first_user: Option<&ChatMessage>) -> bool {
    if is_placeholder_title(title) {
        return true;
    }
    let Some(user) = first_user else {
        return false;
    };
    let source = title_source_for_user_message(&user.content, &user.attachments);
    if is_auto_title(title, Some(&source)) {
        return true;
    }
    // 兼容清理图片占位前的存量临时标题（例如 `[图片 #1]我想就是调用...`）。
    let raw = user.content.trim();
    !raw.is_empty() && raw != source && is_auto_title(title, Some(raw))
}

/// 首轮用户消息 + 第一条非空助手回复，供标题模型使用。
/// 空对话、或首条用户消息既无正文也无附件时返回 `None`。
pub(super) fn first_turn_title_inputs(messages: &[ChatMessage]) -> Option<(String, String)> {
    let user = messages.iter().find(|message| message.role == "user")?;
    if user.content.trim().is_empty() && user.attachments.is_empty() {
        return None;
    }
    let user_content = title_source_for_user_message(&user.content, &user.attachments);
    let assistant_content = messages
        .iter()
        .filter(|message| message.role == "assistant")
        .map(|message| message.content.trim())
        .find(|content| !content.is_empty())
        .unwrap_or("")
        .to_string();
    Some((user_content, assistant_content))
}

pub(super) fn apply_fork_title_suffix(title: &str, is_fork: bool) -> String {
    if !is_fork || title.ends_with(FORK_TITLE_SUFFIX) {
        return title.to_string();
    }
    format!("{title}{FORK_TITLE_SUFFIX}")
}

/// 按用户请求重新生成对话标题。会覆盖手动重命名；空对话报错。
#[tauri::command]
pub(crate) async fn chat_regenerate_title(
    app: AppHandle,
    state: State<'_, AppState>,
    conversation_id: String,
) -> Result<serde_json::Value, String> {
    let snapshot = crate::chat::repository::repository(&app)
        .get(&app, &conversation_id)
        .await
        .map_err(crate::chat::repository::repository_error)?;
    let (user_content, assistant_content) = first_turn_title_inputs(&snapshot.messages)
        .ok_or_else(|| "对话还没有可用于生成标题的内容".to_string())?;

    let settings = state.settings_read().clone();
    let mut title = resolve_conversation_title(
        &settings,
        state.inner(),
        &snapshot,
        &user_content,
        &assistant_content,
    )
    .await;
    if title.trim().is_empty() {
        title = generate_title(&user_content);
    }
    if title.trim().is_empty() {
        return Err("无法生成标题".to_string());
    }
    title = apply_fork_title_suffix(&title, snapshot.forked_from.is_some());

    let mut conversation = crate::chat::repository::repository(&app)
        .update_metadata(
            &app,
            &conversation_id,
            ConversationMetadataMutation::Title(title),
        )
        .await
        .map_err(crate::chat::repository::repository_error)?;

    super::catalog::strip_transcripts_for_frontend(&mut conversation);
    Ok(serde_json::json!({
        "success": true,
        "conversation": conversation,
    }))
}

/// 生成对话标题（本地兜底截断）
pub(super) fn generate_title(content: &str) -> String {
    let trimmed = content.trim();
    let title = trimmed.chars().take(30).collect::<String>();
    if trimmed.chars().count() > 30 {
        format!("{title}...")
    } else {
        title
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::ModelProvider;
    use crate::state::AppState;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::{Arc, Mutex};

    #[test]
    fn placeholder_title_is_the_create_sentinel() {
        assert!(is_placeholder_title("新对话"));
        assert!(is_placeholder_title(" 新对话 "));
        assert!(is_placeholder_title("新对话（分支）"));
        assert!(!is_placeholder_title("Apex 掉帧"));
        assert!(!is_placeholder_title(""));
    }

    #[test]
    fn auto_title_recognizes_only_placeholder_or_local_fallback() {
        assert!(is_auto_title("新对话", Some("天气如何")));
        assert!(is_auto_title("天气如何", Some("天气如何")));
        assert!(!is_auto_title("出行计划", Some("天气如何")));
    }

    fn title_conversation() -> Conversation {
        serde_json::from_value(serde_json::json!({
            "id": "title-test", "revision": 10, "title": "天气如何",
            "provider_id": "p", "model": "m", "created_at": 1, "updated_at": 1,
            "messages": [test_chat_message("user", "天气如何"), test_chat_message("assistant", "今天晴天")]
        })).unwrap()
    }

    // Pause at the model I/O boundary, change the stored snapshot, then exercise the
    // same mutation used by schedule_auto_title_summary. No desktop runtime needed.
    async fn delayed_summary_after_change(
        change: impl FnOnce(&mut Conversation),
    ) -> (Result<(), String>, Conversation, Conversation) {
        let source = title_conversation();
        let stored = Arc::new(tokio::sync::Mutex::new(source.clone()));
        let task_stored = Arc::clone(&stored);
        let (send_title, title_ready) = tokio::sync::oneshot::channel::<String>();
        let task = tokio::spawn(async move {
            let title = title_ready.await.unwrap();
            let mut latest = task_stored.lock().await;
            apply_auto_title(&mut latest, &source, "天气如何", "今天晴天", &title).map(|_| ())
        });
        let before = {
            let mut latest = stored.lock().await;
            change(&mut latest);
            latest.revision += 1;
            latest.clone()
        };
        send_title.send("天气查询".into()).unwrap();
        let outcome = task.await.unwrap();
        let after = stored.lock().await.clone();
        (outcome, before, after)
    }

    #[tokio::test]
    async fn delayed_summary_rejects_changed_or_removed_source_without_mutating_snapshot() {
        for change in [
            (|c: &mut Conversation| c.title = "出行计划".into()) as fn(&mut Conversation),
            |c| c.messages[0].content = "怎么修电脑".into(),
            |c| c.messages[0].id = "replacement-user".into(),
            |c| c.messages[1].content = "明天暴雨".into(),
            |c| c.messages[1].id = "regenerated-assistant".into(),
            |c| c.messages.truncate(1),
            |c| c.messages.clear(),
        ] {
            let (outcome, before, after) = delayed_summary_after_change(change).await;
            assert_eq!(outcome, Err(STALE_AUTO_TITLE.into()));
            assert_eq!(
                serde_json::to_value(after).unwrap(),
                serde_json::to_value(before).unwrap()
            );
        }
    }

    #[tokio::test]
    async fn delayed_summary_allows_unrelated_later_turn_and_preserves_it() {
        let (outcome, mut expected, after) = delayed_summary_after_change(|c| {
            let mut next = test_chat_message("user", "那明天呢");
            next.id = "next-user".into();
            c.messages.push(next);
            c.model = "another-model".into();
        })
        .await;
        assert!(outcome.is_ok());
        expected.title = "天气查询".into();
        assert_eq!(
            serde_json::to_value(after).unwrap(),
            serde_json::to_value(expected).unwrap()
        );
    }

    fn test_app_state() -> AppState {
        let offline_models =
            crate::offline_models::OfflineModelManager::headless(reqwest::Client::new());
        AppState::base(
            Settings::default(),
            std::env::temp_dir().join(format!("kivio-title-test-usage-{}", uuid::Uuid::new_v4())),
            reqwest::Client::new(),
            #[cfg(target_os = "macos")]
            crate::macos_ocr::MacOcrClient::disabled(),
            offline_models.clone(),
            crate::rapidocr::RapidOcrClient::new(offline_models),
        )
    }

    fn test_provider(base_url: &str) -> ModelProvider {
        ModelProvider {
            id: "title-provider".to_string(),
            name: "Title Provider".to_string(),
            api_keys: vec!["test-key".to_string()],
            api_key_legacy: None,
            base_url: base_url.to_string(),
            available_models: Vec::new(),
            enabled_models: Vec::new(),
            enabled: true,
            api_format: "openai_chat".to_string(),
            model_overrides: std::collections::HashMap::new(),
            compress_request_body: false,
            request: Default::default(),
            active_key_index: 0,
            disabled_key_indices: Vec::new(),
        }
    }

    fn start_sse_mock(events: Vec<String>) -> (String, Arc<Mutex<Vec<String>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().expect("addr");
        let captured = Arc::new(Mutex::new(Vec::new()));
        let captured_thread = Arc::clone(&captured);
        std::thread::spawn(move || {
            let Ok((mut stream, _)) = listener.accept() else {
                return;
            };
            stream
                .set_read_timeout(Some(std::time::Duration::from_secs(5)))
                .ok();
            let mut buf = Vec::new();
            let mut chunk = [0u8; 1024];
            let header_end = loop {
                let Ok(n) = stream.read(&mut chunk) else {
                    return;
                };
                if n == 0 {
                    return;
                }
                buf.extend_from_slice(&chunk[..n]);
                if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                    break pos + 4;
                }
            };
            let headers = String::from_utf8_lossy(&buf[..header_end]).to_ascii_lowercase();
            let content_length = headers
                .lines()
                .find_map(|line| line.strip_prefix("content-length:"))
                .and_then(|v| v.trim().parse::<usize>().ok())
                .unwrap_or(0);
            while buf.len() < header_end + content_length {
                let Ok(n) = stream.read(&mut chunk) else {
                    break;
                };
                if n == 0 {
                    break;
                }
                buf.extend_from_slice(&chunk[..n]);
            }
            let body = String::from_utf8_lossy(&buf[header_end..]).into_owned();
            captured_thread
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(body);

            let sse: String = events
                .iter()
                .map(|event| format!("data: {event}\n\n"))
                .collect();
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{sse}",
                sse.len()
            );
            let _ = stream.write_all(response.as_bytes());
        });
        (format!("http://{addr}/v1"), captured)
    }

    #[tokio::test]
    async fn title_summary_matches_normal_reply_request() {
        let (base_url, captured) = start_sse_mock(vec![
            r#"{"choices":[{"delta":{"content":"吉林天气查询"},"finish_reason":"stop"}]}"#
                .to_string(),
            "[DONE]".to_string(),
        ]);

        let state = test_app_state();
        let mut settings = Settings::default();
        let mut provider = test_provider(&base_url);
        provider.model_overrides.insert(
            "title-model".into(),
            crate::settings::ModelInfo {
                reasoning_efforts: Some(vec!["low".into(), "medium".into(), "high".into()]),
                ..Default::default()
            },
        );
        settings.providers = vec![provider.clone()];
        settings.retry_enabled = false;
        let session = SessionModel {
            provider_id: "title-provider",
            model: "title-model",
        };

        let title = generate_title_with_model(
            &settings,
            &state,
            "conv_title",
            Some(session),
            "今天下雨吗，吉林市",
            "吉林市今天有小雨",
        )
        .await
        .expect("title from streamed model");
        assert_eq!(title, "吉林天气查询");

        let bodies = captured.lock().unwrap_or_else(|e| e.into_inner()).clone();
        assert_eq!(bodies.len(), 1, "exactly one title request");
        let body: serde_json::Value = serde_json::from_str(&bodies[0]).expect("json body");
        assert_eq!(body["stream"], true, "title summary must stream: {body}");
        // Titles always ask for `low`, with the normal reply's output budget.
        assert_eq!(body["reasoning_effort"], "low", "{body}");
        assert_eq!(
            body["max_tokens"],
            chat_max_output_tokens_on_wire(
                Some(&provider),
                "title-model",
                settings.chat.max_output_tokens
            ),
            "{body}"
        );
        let roles: Vec<&str> = body["messages"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| m["role"].as_str().unwrap())
            .collect();
        assert_eq!(roles, ["system", "user", "assistant", "user"], "{body}");
    }

    fn test_chat_message(role: &str, content: &str) -> ChatMessage {
        ChatMessage {
            turn_model: None,
            turn_diff: None,
            delegation_task_id: None,
            bot_direct_reply_to: None,
            bot_direct_message: None,
            irc_message: None,
            id: format!("msg_{role}"),
            role: role.to_string(),
            content: content.to_string(),
            attachments: Vec::new(),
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
            timestamp: 1,
            degraded: None,
        }
    }

    #[test]
    fn first_turn_title_inputs_requires_a_user_message() {
        assert_eq!(first_turn_title_inputs(&[]), None);
        assert_eq!(
            first_turn_title_inputs(&[test_chat_message("assistant", "hello")]),
            None
        );
        assert_eq!(
            first_turn_title_inputs(&[test_chat_message("user", "")]),
            None
        );
    }

    #[test]
    fn first_turn_title_inputs_uses_first_user_and_first_nonempty_assistant() {
        let messages = vec![
            test_chat_message("user", "今天下雨吗，吉林市"),
            test_chat_message("assistant", ""),
            test_chat_message("assistant", "吉林市今天有小雨"),
        ];
        assert_eq!(
            first_turn_title_inputs(&messages),
            Some((
                "今天下雨吗，吉林市".to_string(),
                "吉林市今天有小雨".to_string()
            ))
        );
    }

    #[test]
    fn apply_fork_title_suffix_appends_once() {
        assert_eq!(apply_fork_title_suffix("吉林天气", false), "吉林天气");
        assert_eq!(
            apply_fork_title_suffix("吉林天气", true),
            "吉林天气（分支）"
        );
        assert_eq!(
            apply_fork_title_suffix("吉林天气（分支）", true),
            "吉林天气（分支）"
        );
    }

    #[test]
    fn prompt_only_title_summary_uses_delimited_user_message() {
        let zh = title_summary_messages("帮我排查 MCP 调用报错", "", "zh");
        assert_eq!(zh.len(), 2);
        assert_eq!(zh[0]["role"], "system");
        assert_eq!(zh[1]["role"], "user");
        let user_prompt = zh[1]["content"].as_str().unwrap();
        assert!(user_prompt.contains("<user_message>\n帮我排查 MCP 调用报错\n</user_message>"));

        let en = title_summary_messages("Fix MCP timeout", "", "en");
        assert_eq!(en.len(), 2);
        assert!(en[1]["content"]
            .as_str()
            .unwrap()
            .contains("<user_message>\nFix MCP timeout\n</user_message>"));
    }

    #[test]
    fn send_time_auto_title_applies_before_or_after_assistant_reply_and_guards_edits() {
        let mut source: Conversation = serde_json::from_value(serde_json::json!({
            "id": "conv_send_title", "revision": 2, "title": "我想就是调用mcp",
            "provider_id": "p", "model": "m", "created_at": 1, "updated_at": 1,
            "messages": [test_chat_message("user", "[图片 #1]我想就是调用mcp")]
        }))
        .unwrap();
        let mut latest = source.clone();
        latest
            .messages
            .push(test_chat_message("assistant", "正在排查..."));
        let applied = apply_auto_title(&mut latest, &source, "我想就是调用mcp", "", "MCP 调用排查")
            .expect("send-time title should apply while/after reply arrives");
        assert_eq!(applied, "MCP 调用排查");
        assert_eq!(latest.title, "MCP 调用排查");

        // Manual rename must never be overwritten.
        let mut renamed = source.clone();
        renamed.title = "手动命名".into();
        assert_eq!(
            apply_auto_title(&mut renamed, &source, "我想就是调用mcp", "", "MCP 调用排查"),
            Err(STALE_AUTO_TITLE.into())
        );

        // Edited/rewound first user message invalidates the in-flight summary.
        let mut edited = source.clone();
        edited.messages[0].content = "换一个问题".into();
        assert_eq!(
            apply_auto_title(&mut edited, &source, "我想就是调用mcp", "", "MCP 调用排查"),
            Err(STALE_AUTO_TITLE.into())
        );

        // Forked conversations keep the fork suffix.
        source.forked_from = Some(crate::chat::types::ForkOrigin {
            display_after_message_id: None,
            conversation_id: "parent".into(),
            message_id: "m0".into(),
            title: "Parent".into(),
        });
        let mut forked = source.clone();
        let applied = apply_auto_title(&mut forked, &source, "我想就是调用mcp", "", "MCP 调用排查")
            .expect("forked title");
        assert_eq!(applied, "MCP 调用排查（分支）");
        assert_eq!(forked.title, "MCP 调用排查（分支）");
    }

    #[test]
    fn should_defer_initial_title_only_for_image_only_messages() {
        let image = crate::chat::Attachment {
            id: "img1".into(),
            attachment_type: "image".into(),
            name: "paste-1.png".into(),
            path: "img1.png".into(),
            content: None,
        };
        let file = crate::chat::Attachment {
            id: "file1".into(),
            attachment_type: "file".into(),
            name: "spec.pdf".into(),
            path: "file1.pdf".into(),
            content: None,
        };

        let mut image_only = test_chat_message("user", "[图片 #1]");
        image_only.attachments = vec![image.clone()];
        assert!(should_defer_initial_title(&image_only));

        let mut image_with_text = test_chat_message("user", "[图片 #1]看看这个报错");
        image_with_text.attachments = vec![image];
        assert!(!should_defer_initial_title(&image_with_text));

        let mut file_only = test_chat_message("user", "");
        file_only.attachments = vec![file];
        assert!(!should_defer_initial_title(&file_only));

        assert!(!should_defer_initial_title(&test_chat_message(
            "user",
            "普通问题"
        )));
    }

    #[test]
    fn turn_end_retry_policy_dedupes_in_flight_and_no_model_but_retries_failure() {
        let cid = format!("conv_retry_policy_{}", uuid::Uuid::new_v4());
        set_auto_title_attempt(&cid, "u1", AutoTitleAttemptState::InFlight);
        assert!(!should_retry_at_turn_end(&cid, "u1"));

        finish_auto_title_attempt(&cid, "u1", AutoTitleAttemptState::NoModel);
        assert!(!should_retry_at_turn_end(&cid, "u1"));

        set_auto_title_attempt(&cid, "u1", AutoTitleAttemptState::InFlight);
        finish_auto_title_attempt(&cid, "u1", AutoTitleAttemptState::Failed);
        assert!(should_retry_at_turn_end(&cid, "u1"));

        set_auto_title_attempt(&cid, "u1", AutoTitleAttemptState::InFlight);
        finish_auto_title_attempt(&cid, "u1", AutoTitleAttemptState::Completed);
        assert!(!should_retry_at_turn_end(&cid, "u1"));
    }

    #[test]
    fn in_flight_failure_after_turn_end_asks_for_an_immediate_retry() {
        let cid = format!("conv_retry_after_turn_end_{}", uuid::Uuid::new_v4());
        set_auto_title_attempt(&cid, "u1", AutoTitleAttemptState::InFlight);
        // 轮末比标题请求先到：这一次不重试，但记下“已经没有下一次轮末兜底了”。
        assert!(!should_retry_at_turn_end(&cid, "u1"));
        assert!(finish_auto_title_attempt(
            &cid,
            "u1",
            AutoTitleAttemptState::Failed
        ));

        // 没有轮末先到的情况仍然由轮末自己重试，不需要立即补。
        let cid2 = format!("conv_retry_plain_{}", uuid::Uuid::new_v4());
        set_auto_title_attempt(&cid2, "u1", AutoTitleAttemptState::InFlight);
        assert!(!finish_auto_title_attempt(
            &cid2,
            "u1",
            AutoTitleAttemptState::Failed
        ));
        assert!(should_retry_at_turn_end(&cid2, "u1"));
    }

    #[test]
    fn external_live_title_updates_auto_title_and_protects_renamed_or_builtin() {
        let mut ext: Conversation = serde_json::from_value(serde_json::json!({
            "id": "conv_ext", "revision": 2, "title": "[图片 #1]我想就是调用mcp",
            "provider_id": "", "model": "",
            "agent_runtime": { "kind": "external", "externalAgentId": "codex" },
            "created_at": 1, "updated_at": 1,
            "messages": [test_chat_message("user", "[图片 #1]我想就是调用mcp")]
        }))
        .unwrap();
        let next =
            apply_external_live_title(&mut ext, "MCP 调用排查").expect("applies to external");
        assert_eq!(next, "MCP 调用排查");
        assert_eq!(ext.title, "MCP 调用排查");

        // Second live push must not overwrite an already-applied title.
        assert_eq!(
            apply_external_live_title(&mut ext, "另一个标题"),
            Err(STALE_AUTO_TITLE.into())
        );

        // Builtin conversations are rejected.
        let mut builtin = title_conversation();
        assert_eq!(
            apply_external_live_title(&mut builtin, "外部标题"),
            Err(STALE_AUTO_TITLE.into())
        );
    }
}
