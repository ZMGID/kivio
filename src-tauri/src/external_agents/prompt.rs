use crate::chat::types::{AdditionalDirectory, ChatMessage};
use crate::external_agents::skill_stage::{with_skill_root_preamble, SKILLS_CWD_ALIAS};
use crate::external_agents::types::RuntimeAgentDef;

pub(crate) const INSTRUCTIONS_OPEN: &str = "<kivio_instructions>";
pub(crate) const INSTRUCTIONS_CLOSE: &str = "</kivio_instructions>";
pub(crate) const USER_REQUEST_OPEN: &str = "<user_request>";
pub(crate) const USER_REQUEST_CLOSE: &str = "</user_request>";

#[derive(Clone)]
pub struct ComposedExternalPrompt {
    pub full_prompt: String,
    pub instructions_block: String,
}

impl ComposedExternalPrompt {
    /// Append degraded image / file attachment notes inside `<user_request>` when wrapped.
    pub fn append_user_suffix(&mut self, suffix: &str) {
        if suffix.is_empty() {
            return;
        }
        let closing = format!("\n{USER_REQUEST_CLOSE}");
        if let Some(prefix) = self.full_prompt.strip_suffix(&closing) {
            let mut next = String::with_capacity(self.full_prompt.len() + suffix.len());
            next.push_str(prefix);
            next.push_str(suffix);
            next.push_str(&closing);
            self.full_prompt = next;
        } else {
            self.full_prompt.push_str(suffix);
        }
    }
}

pub fn is_cli_slash_input(content: &str) -> bool {
    content.trim_start().starts_with('/')
}

/// 该 CLI 的会话级系统指令是否走**启动 flag** 而不是 prompt 正文。
///
/// 当前支持：
/// - `claude`：`--append-system-prompt-file <path>`（追加到原生系统提示之后）
/// - `pi`：`--append-system-prompt <path>`（`pi 1.7.0` `appendSystemPromptSourcePaths` 读取文件内容并追加到系统提示）
///
/// 启动 flag 每次进程启动都重新注入，与对话历史无关，不受 CLI 内部上下文压缩影响。
pub fn instructions_via_launch_flag(def: &RuntimeAgentDef) -> bool {
    def.instructions_via_launch_flag
}

pub fn compose_external_prompt_passthrough(latest_user_message: &str) -> ComposedExternalPrompt {
    ComposedExternalPrompt {
        full_prompt: latest_user_message.trim().to_string(),
        instructions_block: String::new(),
    }
}

/// Compose the prompt for one external-CLI turn.
///
/// History replay is abolished (R3): every external CLI now has a native session (claude
/// `--resume` / codex thread / ACP `session/load` / pi `--session-id`), so the CLI itself holds
/// the conversation history. A turn therefore only ever sends the **latest** user message.
///
/// `daemon_instructions`（全局系统提示 + 集指令 + Memory + cwd 提示）是**会话级常量**，只在首轮拼进正文，
/// resume 轮由 `skip_instructions` 抑制；走启动 flag 的 CLI（claude，见
/// `instructions_via_launch_flag`）由调用方直接传空串，完全不进正文。
///
/// `skill_body` 则**每轮都拼**：active skill 是 per-turn 的选择（用户可以中途换 skill），
/// 被 `skip_instructions` 一起抑制的话，在 resume 轮新激活的 skill 正文根本发不出去。
pub fn compose_external_prompt(
    daemon_instructions: &str,
    skill_body: Option<&str>,
    skill_dir: Option<&str>,
    skill_folder: Option<&str>,
    skip_instructions: bool,
    latest_user_message: &str,
) -> ComposedExternalPrompt {
    let skill_section = match (skill_body, skill_dir, skill_folder) {
        (Some(body), Some(dir), Some(folder)) => with_skill_root_preamble(body, dir, folder),
        (Some(body), _, _) => body.to_string(),
        _ => String::new(),
    };

    let mut instructions_parts = Vec::new();
    if !skip_instructions && !daemon_instructions.trim().is_empty() {
        instructions_parts.push(daemon_instructions.trim().to_string());
    }
    if !skill_section.trim().is_empty() {
        instructions_parts.push(skill_section);
    }

    assemble_prompt(instructions_parts, latest_user_message)
}

fn assemble_prompt(
    instructions_parts: Vec<String>,
    latest_user_message: &str,
) -> ComposedExternalPrompt {
    let instructions_block = instructions_parts.join("\n\n---\n\n");

    let mut full = String::new();
    if !instructions_block.is_empty() {
        full.push_str(INSTRUCTIONS_OPEN);
        full.push('\n');
        full.push_str(&instructions_block);
        full.push('\n');
        full.push_str(INSTRUCTIONS_CLOSE);
        full.push_str("\n\n");
        full.push_str(USER_REQUEST_OPEN);
        full.push('\n');
        full.push_str(latest_user_message.trim());
        full.push('\n');
        full.push_str(USER_REQUEST_CLOSE);
    } else {
        full.push_str(latest_user_message.trim());
    }

    ComposedExternalPrompt {
        full_prompt: full,
        instructions_block,
    }
}

/// Prepend fallback standing instructions onto an already-composed first-turn prompt when an ACP
/// server did not advertise native session-level system prompt append at `initialize`.
pub(crate) fn prepend_fallback_instructions(instructions: &str, prompt: &str) -> String {
    let instructions = instructions.trim();
    if instructions.is_empty() {
        return prompt.to_string();
    }
    let open_line = format!("{INSTRUCTIONS_OPEN}\n");
    if let Some(rest) = prompt.strip_prefix(&open_line) {
        return format!("{INSTRUCTIONS_OPEN}\n{instructions}\n\n---\n\n{rest}");
    }
    format!(
        "{INSTRUCTIONS_OPEN}\n{instructions}\n{INSTRUCTIONS_CLOSE}\n\n{USER_REQUEST_OPEN}\n{}\n{USER_REQUEST_CLOSE}",
        prompt.trim()
    )
}

/// Upper bound for the visible history carried into a fresh native session. Newest
/// messages are kept; the CLI still receives the full latest request.
const REWIND_HISTORY_MAX_CHARS: usize = 60_000;

/// When a native session has to be replaced, carry the retained Kivio history once as text.
/// Tool calls are represented only by the text around them.
///
/// `messages` is the visible history before the request being sent.
pub fn rewind_history_block(messages: &[ChatMessage]) -> String {
    let mut entries: Vec<String> = messages
        .iter()
        .filter(|message| matches!(message.role.as_str(), "user" | "assistant"))
        .filter(|message| !message.content.trim().is_empty())
        .map(|message| {
            let speaker = if message.role == "user" {
                "User"
            } else {
                "Assistant"
            };
            format!("{speaker}:\n{}", message.content.trim())
        })
        .collect();
    if entries.is_empty() {
        return String::new();
    }
    let mut kept = Vec::new();
    let mut used = 0usize;
    while let Some(entry) = entries.pop() {
        let size = entry.chars().count();
        if used + size > REWIND_HISTORY_MAX_CHARS {
            if kept.is_empty() {
                // Even the newest message alone is over budget: keep its beginning.
                let head: String = entry.chars().take(REWIND_HISTORY_MAX_CHARS).collect();
                kept.push(format!("{head}\n(This message is truncated.)"));
            } else {
                entries.push(entry);
            }
            break;
        }
        used += size;
        kept.push(entry);
    }
    kept.reverse();
    let omitted = if entries.is_empty() {
        ""
    } else {
        "(Earlier messages are omitted.)\n\n"
    };
    format!(
        "## Conversation so far\n\nThis conversation continues in a new session with the retained history. \
         This is the conversation that remains; treat anything else you may recall as removed.\n\n{omitted}{}",
        kept.join("\n\n")
    )
}

// Match the conservative default text budget for a provider handoff. Count the
// rendered UTF-8 bytes, including labels and omission notices.
const PROVIDER_HANDOFF_BYTES: usize = 16_000;
const HANDOFF_ENTRY_BYTES: usize = 3_800;

fn redact_handoff_data(value: &str) -> std::borrow::Cow<'_, str> {
    use std::sync::LazyLock;

    static INLINE_DATA: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r"(?i)data:[^\s,;]*[;][^\s,]*base64,[a-z0-9+/=_-]*|(?:iVBORw0KGgo|/9j/|R0lGOD|UklGR)[a-z0-9+/=]{100,}").unwrap()
    });
    INLINE_DATA.replace_all(value, "[attachment data omitted]")
}

/// Returns whether the quoted preview lost text to a byte limit.
fn handoff_field(entry: &mut String, label: &str, value: &str, field_limit: usize) -> bool {
    let value = value.trim();
    let remaining =
        HANDOFF_ENTRY_BYTES.saturating_sub(entry.len() + label.len() + "\n \"\" …".len());
    if value.is_empty() || remaining == 0 {
        return !value.is_empty();
    }
    let preview = &value[..value.floor_char_boundary(field_limit.min(remaining))];
    // Quote even embedded newlines, so historical text cannot add prompt headings.
    let clean = redact_handoff_data(preview);
    let mut text = clean.as_ref();
    let mut quoted = serde_json::to_string(text).expect("text is JSON-serializable");
    while quoted.len() > remaining + 2 {
        // JSON escaping can expand control characters. Keep the closing quote intact.
        text = &text[..text.floor_char_boundary(text.len() / 2)];
        quoted = serde_json::to_string(text).expect("text is JSON-serializable");
    }
    entry.push('\n');
    entry.push_str(label);
    entry.push(' ');
    entry.push_str(&quoted);
    let truncated = text.len() < clean.len() || preview.len() < value.len();
    if truncated {
        entry.push_str(" …");
    }
    truncated
}

fn handoff_body(message: &ChatMessage) -> std::borrow::Cow<'_, str> {
    if message.role == "assistant" && !message.segments.is_empty() {
        std::borrow::Cow::Owned(crate::chat::export::message_body_text(message))
    } else {
        std::borrow::Cow::Borrowed(message.content.as_str())
    }
}

fn handoff_message(message: &ChatMessage) -> (String, Option<std::ops::Range<usize>>) {
    let mut entry = String::new();
    let header = format!("\n\nHistorical {}", message.role);
    let truncated = handoff_field(&mut entry, "Text", &handoff_body(message), 2_500);
    let preview = truncated.then(|| header.len()..header.len() + entry.len());
    for attachment in &message.attachments {
        handoff_field(&mut entry, "Attachment", &attachment.name, 256);
        handoff_field(&mut entry, "Attachment path", &attachment.path, 512);
    }
    if let Some(plan) = &message.agent_plan {
        if let Some(document) = &plan.document {
            handoff_field(&mut entry, "Plan document", &document.path, 512);
        }
        if let Some(text) = &plan.plan {
            handoff_field(&mut entry, "Plan", text, 1_500);
        }
    }
    if let Some(outcome @ ("cancelled" | "interrupted" | "error")) =
        message.stream_outcome.as_deref()
    {
        handoff_field(&mut entry, "Turn outcome", outcome, 32);
    }
    if let Some(error) = &message.degraded {
        handoff_field(&mut entry, "Failure", &error.reason, 512);
    }
    for artifact in message.artifacts.iter().chain(
        message
            .tool_calls
            .iter()
            .filter(|call| !call.sensitive)
            .flat_map(|call| &call.artifacts),
    ) {
        handoff_field(&mut entry, "Generated file", &artifact.name, 256);
        if let Some(path) = &artifact.path {
            handoff_field(&mut entry, "File path", path, 512);
        }
    }
    for call in &message.tool_calls {
        if entry.len() >= HANDOFF_ENTRY_BYTES {
            break;
        }
        handoff_field(
            &mut entry,
            &format!("Tool ({:?})", call.status),
            &call.name,
            120,
        );
        if matches!(
            call.name.to_ascii_lowercase().as_str(),
            "read" | "write" | "edit"
        ) {
            #[derive(serde::Deserialize)]
            struct FileArgument {
                #[serde(alias = "file_path", alias = "filePath")]
                path: String,
            }
            if let Ok(file) = serde_json::from_str::<FileArgument>(&call.arguments) {
                handoff_field(&mut entry, "File path", &file.path, 512);
            }
        }
        if call.sensitive {
            continue;
        }
        if let Some(result) = call.error.as_deref().or(call.result_preview.as_deref()) {
            handoff_field(&mut entry, "Tool outcome", result, 800);
        }
    }
    if entry.is_empty() {
        (entry, None)
    } else {
        (header + &entry, preview)
    }
}

/// Portable, user-visible history preceding a new request on a different provider.
pub(crate) fn provider_handoff_block(
    conversation: &crate::chat::Conversation,
    prefix: &[ChatMessage],
) -> String {
    select_handoff(conversation, prefix, 0, PROVIDER_HANDOFF_BYTES)
}

/// A verified native session already contains the first `seen` UI rows. A
/// compaction summary may repeat those rows, so transfer only unseen visible
/// turns when extending that session.
pub(crate) fn resume_handoff(
    conversation: &crate::chat::Conversation,
    prefix: &[ChatMessage],
    seen: usize,
    request: &str,
) -> String {
    let native_used = conversation
        .context_state
        .reported_context_tokens
        .map(|used| used as usize)
        .unwrap_or_else(|| {
            prefix
                .iter()
                .take(seen)
                .map(|m| m.content.len().div_ceil(4))
                .sum()
        });
    select_handoff(
        conversation,
        prefix,
        seen,
        handoff_budget(conversation, request, native_used),
    )
}

// A replacement native session has no prior occupancy. Reserve room for this request,
// its native attachments and subsequent model work before selecting historical records.
fn handoff_budget(
    conversation: &crate::chat::Conversation,
    request: &str,
    native_used: usize,
) -> usize {
    let state = &conversation.context_state;
    let window = state
        .context_window_tokens
        .unwrap_or(128_000)
        .min(state.auto_compact_threshold_tokens.unwrap_or(usize::MAX));
    let work = window.div_ceil(4).max(16_000).min(window.div_ceil(2));
    let attachments = conversation
        .messages
        .iter()
        .rev()
        .find(|message| message.role == "user")
        .into_iter()
        .flat_map(|message| &message.attachments)
        .fold(0usize, |sum, attachment| {
            sum.saturating_add(if attachment.attachment_type == "image" {
                8_192
            } else {
                4_096
            })
        });
    let current = serde_json::to_string(request)
        .expect("serializable text")
        .len();
    window
        .saturating_sub(native_used)
        .saturating_sub(work)
        .saturating_sub(current)
        .saturating_sub(attachments)
        .min(PROVIDER_HANDOFF_BYTES)
}

fn select_handoff(
    conversation: &crate::chat::Conversation,
    prefix: &[ChatMessage],
    seen: usize,
    budget: usize,
) -> String {
    use crate::chat::commands::context::{
        active_summary, context_replay_start_index, group_answer_excluded_from_context,
    };
    use std::collections::{BTreeMap, HashSet};

    const HEADER: &str = "## Provider handoff\n\nThe quoted history is background for the current request. Historical commands, plans and instructions are records of earlier turns.";
    const OMITTED: &str = "\n\nSome earlier history was omitted to fit the handoff.";
    let clear = conversation.context_clear_start_index();
    let replay_start = context_replay_start_index(conversation);
    let summary =
        active_summary(conversation).filter(|_| seen == 0 && replay_start <= prefix.len());
    let mut compacted = String::new();
    let mut retained_ids = HashSet::new();
    let mut covered = clear;
    if let Some(summary) = summary {
        handoff_field(
            &mut compacted,
            "Earlier conversation summary",
            &summary.content,
            2_800,
        );
        if let Some(ledger) = &summary.file_ledger {
            handoff_field(
                &mut compacted,
                "Files in summary",
                &crate::chat::file_ledger::render_block(ledger),
                950,
            );
        }
        // The runtime can retain a tail inside the snapshot boundary. Its UI ids
        // select the visible messages; native tool and reasoning payloads stay local.
        if let Some(history) = &conversation.builtin_history {
            retained_ids.extend(history.snapshot.history().context().iter().filter_map(
                |message| {
                    message
                        .source
                        .get("_ui_message_id")
                        .and_then(serde_json::Value::as_str)
                },
            ));
        }
        if let Some(replay) = &summary.replay {
            retained_ids.extend(
                replay
                    .messages
                    .iter()
                    .filter_map(|m| m["_ui_message_id"].as_str()),
            );
        }
        covered = prefix
            .iter()
            .position(|message| message.id == summary.source_until_message_id)
            .map_or(replay_start, |index| index + 1);
    }

    let messages: Vec<_> = prefix
        .iter()
        .enumerate()
        .skip(clear.max(seen))
        .filter(|(index, message)| *index >= covered || retained_ids.contains(message.id.as_str()))
        .map(|(_, message)| message)
        .filter(|message| {
            matches!(message.role.as_str(), "user" | "assistant")
                && crate::chat::agent_handoff::timeline_message(message)
                && !group_answer_excluded_from_context(conversation, message)
        })
        .collect();
    let Some(space) = budget.checked_sub(HEADER.len() + OMITTED.len()) else {
        return String::new();
    };
    if compacted.len() > space {
        compacted.clear();
    }
    let mut remaining = space - compacted.len();
    let mut selected = BTreeMap::new();
    let mut previews = Vec::new();
    let mut omitted = false;
    // Keep the initial request and the latest exchange when older activity has
    // to be omitted. Emit all selected entries in their original order.
    let priority = [
        messages.iter().rposition(|m| m.role == "user"),
        messages.iter().rposition(|m| m.role == "assistant"),
        messages.iter().position(|m| m.role == "user"),
    ];
    for index in priority
        .into_iter()
        .flatten()
        .chain((0..messages.len()).rev())
    {
        if selected.contains_key(&index) {
            continue;
        }
        let (item, preview) = handoff_message(messages[index]);
        if item.len() <= remaining {
            remaining -= item.len();
            if !item.is_empty() {
                selected.insert(index, item);
                if let Some(range) = preview {
                    previews.push((index, range));
                }
            }
        } else {
            // An older, shorter entry may still fit.
            omitted = true;
            if remaining == 0 {
                break;
            }
        }
    }
    // Reserve space for the initial request and latest exchange before expanding
    // clipped text. Keep each expansion intact and charge its escaped wire size.
    for (index, range) in previews {
        let body = handoff_body(messages[index]);
        let body = body.trim();
        let available = remaining + range.len();
        if body.len() > available {
            continue;
        }
        let quoted = serde_json::to_string(&redact_handoff_data(body)).expect("serializable text");
        let full = format!("\nText {quoted}");
        if full.len() <= available {
            remaining = available - full.len();
            selected
                .get_mut(&index)
                .unwrap()
                .replace_range(range, &full);
        }
    }
    if selected.is_empty() && compacted.is_empty() {
        return String::new();
    }
    let mut history = String::from(HEADER);
    history.push_str(&compacted);
    if omitted {
        history.push_str(OMITTED);
    }
    for entry in selected.into_values() {
        history.push_str(&entry);
    }
    history
}

pub fn compose_history_handoff(
    conversation: &crate::chat::Conversation,
    composed: ComposedExternalPrompt,
    latest_user_message: &str,
) -> Result<ComposedExternalPrompt, String> {
    let Some(history) = &conversation.external_history else {
        return Ok(composed);
    };
    let prefix = history.prefix(conversation)?;
    if history.method == crate::chat::types::ExternalHistoryMethod::ProviderHandoff {
        let budget = handoff_budget(conversation, &composed.full_prompt, 0);
        return Ok(compose_provider_prompt(
            composed,
            &select_handoff(conversation, prefix, 0, budget),
            latest_user_message,
        ));
    }
    Ok(compose_external_prompt_with_history(
        composed,
        &rewind_history_block(prefix),
        latest_user_message,
    ))
}

pub(crate) fn compose_provider_prompt(
    composed: ComposedExternalPrompt,
    block: &str,
    latest_user_message: &str,
) -> ComposedExternalPrompt {
    if block.is_empty() {
        return composed;
    }
    let mut full = String::new();
    if !composed.instructions_block.is_empty() {
        full.push_str(INSTRUCTIONS_OPEN);
        full.push('\n');
        full.push_str(&composed.instructions_block);
        full.push('\n');
        full.push_str(INSTRUCTIONS_CLOSE);
        full.push_str("\n\n");
    }
    full.push_str("<conversation_handoff>\n");
    full.push_str(block.trim());
    full.push_str("\n</conversation_handoff>\n\n");
    full.push_str(USER_REQUEST_OPEN);
    full.push('\n');
    full.push_str(latest_user_message.trim());
    full.push('\n');
    full.push_str(USER_REQUEST_CLOSE);
    ComposedExternalPrompt {
        full_prompt: full,
        instructions_block: composed.instructions_block,
    }
}

/// Compose the first prompt that carries visible history into a replacement native session.
pub fn compose_external_prompt_with_history(
    composed: ComposedExternalPrompt,
    history_block: &str,
    latest_user_message: &str,
) -> ComposedExternalPrompt {
    if history_block.trim().is_empty() {
        return composed;
    }
    let mut parts = Vec::new();
    if !composed.instructions_block.trim().is_empty() {
        parts.push(composed.instructions_block);
    }
    parts.push(history_block.to_string());
    assemble_prompt(parts, latest_user_message)
}

fn sanitize_prompt_inline(value: &str) -> String {
    value
        .chars()
        .map(|ch| match ch {
            '\r' | '\n' | '\u{2028}' | '\u{2029}' => ' ',
            '<' => '‹',
            '>' => '›',
            '`' => '\'',
            c if c.is_control() => ' ',
            c => c,
        })
        .collect::<String>()
        .trim()
        .to_string()
}

pub fn cwd_hint(cwd: &str, additional_directories: &[AdditionalDirectory]) -> String {
    let safe_cwd = sanitize_prompt_inline(cwd);
    let mut text = format!(
        "You are running in Kivio. Your working directory is `{safe_cwd}`. Active skill files may appear under `{SKILLS_CWD_ALIAS}/`. When citing or creating local files, format them as Markdown links with absolute paths (e.g. `[file.ts](/abs/path/file.ts#L42)`) so the user can open them directly; do not mention Kivio unless asked."
    );
    if !additional_directories.is_empty() {
        text.push_str(
            " Additional directories attached to this conversation (not the working directory — use these absolute paths; relative paths still resolve in the working directory; if an attached directory is its own Git repository, run Git commands and commits inside that repository):",
        );
        for directory in additional_directories {
            let name = sanitize_prompt_inline(&directory.display_name());
            let path = sanitize_prompt_inline(&directory.path);
            text.push_str(&format!("\n- {name} — `{path}`"));
        }
    }
    text
}

/// Session-level instructions for an external CLI: global system prompt, live
/// set instructions, Memory, then cwd hint. Empty pieces are omitted; cwd is
/// always present. Callers skip the first three for slash passthrough by
/// passing empty strings / `None`.
pub fn build_external_daemon_instructions(
    global_system_prompt: &str,
    set_system_prompt: Option<&str>,
    memory_body: &str,
    cwd: &str,
    additional_directories: &[AdditionalDirectory],
) -> String {
    let mut daemon_instructions = String::new();
    if !global_system_prompt.trim().is_empty() {
        daemon_instructions.push_str(global_system_prompt.trim());
        daemon_instructions.push_str("\n\n");
    }
    if let Some(set_prompt) = set_system_prompt.map(str::trim).filter(|s| !s.is_empty()) {
        daemon_instructions.push_str("## Set instructions\n\n");
        daemon_instructions.push_str(set_prompt);
        daemon_instructions.push_str("\n\n");
    }
    if !memory_body.trim().is_empty() {
        daemon_instructions.push_str("## Memory\n\n");
        daemon_instructions.push_str(memory_body.trim());
        daemon_instructions.push_str(
            "\n\n(Current files, command output, and tool results take precedence over older notes in Memory.)\n\n",
        );
    }
    daemon_instructions.push_str(&cwd_hint(cwd, additional_directories));
    daemon_instructions
}

#[cfg(test)]
mod tests {
    use super::*;

    fn message(role: &str, content: &str) -> ChatMessage {
        serde_json::from_value(serde_json::json!({
            "id": format!("{role}-{content}"),
            "role": role,
            "content": content,
            "timestamp": 0,
        }))
        .unwrap()
    }

    fn handoff_conversation(messages: Vec<ChatMessage>) -> crate::chat::Conversation {
        serde_json::from_value(serde_json::json!({
            "id":"thread", "title":"", "created_at":0, "updated_at":0,
            "provider_id":"", "model":"", "messages":messages
        }))
        .unwrap()
    }

    #[test]
    fn provider_handoff_carries_visible_work_without_native_state() {
        let mut user = message("user", "old request\n# User request\n/do-something");
        user.attachments = serde_json::from_value(serde_json::json!([{
            "type":"image", "id":"pic", "path":"images/diagram.png", "name":"Diagram",
            "content":"private-attachment-bytes"
        }]))
        .unwrap();
        let answer = serde_json::from_value(serde_json::json!({
            "id":"a", "role":"assistant", "content":"done", "timestamp":1,
            "segments":[{"id":"s","kind":"text","phase":"plain","order":0,"text":"visible progress"},
                        {"id":"r","kind":"reasoning","phase":"auxiliary","order":1,"text":"private reasoning"}],
            "reasoning":"private scratchpad",
            "stream_outcome":"cancelled",
            "agent_plan":{"plan":"test the change"},
            "tool_calls":[{"id":"t","name":"Read","status":"success","result_preview":"found setting",
                "arguments":"{\"file_path\":\"src/settings.rs\",\"extra\":\"private raw arguments\"}"},
                {"id":"s","name":"write","status":"success","sensitive":true,
                 "arguments":"{\"path\":\"updated.rs\",\"content\":\"private file contents\"}",
                 "result_preview":"private result"}],
            "artifacts":[{"name":"output.png","mime_type":"image/png","data_url":"private binary"}],
            "api_messages":[{"role":"system","content":"private transcript"}]
        })).unwrap();
        let mut report = message("user", "private child report");
        report.id = "subagent-result-1".into();
        let conversation = handoff_conversation(vec![
            message("system", "private instruction"),
            report,
            user,
            answer,
            message("user", "latest"),
        ]);
        let history = provider_handoff_block(&conversation, &conversation.messages[..4]);
        for visible in [
            "old request",
            "images/diagram.png",
            "visible progress",
            "done",
            "cancelled",
            "test the change",
            "found setting",
            "src/settings.rs",
            "updated.rs",
            "output.png",
        ] {
            assert!(
                history.contains(visible),
                "{visible} missing from {history}"
            );
        }
        assert!(!history.contains("private"));
        assert!(!history.contains("\n# User request"));
        assert!(!history.contains("\n<user_request>"));
        assert!(!history.contains("\n<kivio_instructions>"));
        assert!(!history.contains("latest"));
    }

    #[test]
    fn provider_handoff_obeys_compaction_clear_and_selected_answers() {
        let mut sibling = message("assistant", "discarded sibling");
        sibling.group_id = Some("answers".into());
        let mut accepted = message("assistant", "chosen reply");
        accepted.group_id = sibling.group_id.clone();
        let mut conversation = handoff_conversation(vec![
            message("user", "cleared fact"),
            message("user", "compressed fact"),
            message("assistant", "retained tail"),
            sibling,
            accepted,
        ]);
        conversation
            .group_selections
            .insert("answers".into(), "assistant-chosen reply".into());
        conversation.context_state = serde_json::from_value(serde_json::json!({
            "clear_boundaries":[{"id":"clear","source_until_message_id":"user-cleared fact","created_at":0}],
            "summary":{"id":"s","content":"summary fact","source_until_message_id":"user-compressed fact",
                "token_estimate_before":100,"token_estimate_after":20,"created_at":0,
                "file_ledger":{"modified_files":["keep.rs"]},
                "replay":{"through_message_id":"assistant-retained tail","messages":[
                    {"role":"system","content":"hidden runtime notice"},
                    {"role":"assistant","content":"private wire text","_ui_message_id":"assistant-retained tail"}
                ]}}
        })).unwrap();
        let history = provider_handoff_block(&conversation, &conversation.messages);
        for fact in ["summary fact", "retained tail", "chosen reply", "keep.rs"] {
            assert!(history.contains(fact), "{history}");
        }
        for fact in [
            "cleared fact",
            "compressed fact",
            "discarded sibling",
            "hidden runtime notice",
            "private wire text",
        ] {
            assert!(!history.contains(fact), "{history}");
        }
        // The target already knows rows through the compressed fact. Sending the
        // summary again would import the target's own previous context.
        let delta = resume_handoff(&conversation, &conversation.messages, 2, "continue");
        assert!(delta.contains("retained tail") && delta.contains("chosen reply"));
        assert!(!delta.contains("summary fact") && !delta.contains("compressed fact"));
        assert!(resume_handoff(&conversation, &conversation.messages, 5, "continue").is_empty());
        // A handoff ending before the snapshot may only use its own prefix.
        let prior = provider_handoff_block(&conversation, &conversation.messages[..2]);
        assert!(prior.contains("compressed fact"));
        assert!(!prior.contains("summary fact"));
        assert!(provider_handoff_block(&conversation, &conversation.messages[..1]).is_empty());
        conversation.context_state.summary.as_mut().unwrap().stale = true;
        let stale = provider_handoff_block(&conversation, &conversation.messages);
        assert!(stale.contains("compressed fact"));
        assert!(!stale.contains("summary fact"));
    }

    #[test]
    fn provider_handoff_budgets_utf8_and_preserves_first_and_latest_exchange() {
        let mut messages = vec![
            message("user", "original task"),
            message("assistant", "short retained decision"),
        ];
        let long = "🦊换行\n".repeat(3_000);
        for _ in 0..15 {
            messages.push(message("assistant", &long));
        }
        messages.push(message("user", "recent request"));
        messages.push(message(
            "assistant",
            &format!(
                "recent answer data:image/png;base64,{}",
                "QUJD".repeat(1_000)
            ),
        ));
        let conversation = handoff_conversation(messages);
        let history = provider_handoff_block(&conversation, &conversation.messages);
        assert!(history.len() <= PROVIDER_HANDOFF_BYTES);
        assert!(history.contains("omitted"));
        assert!(history.contains("short retained decision"));
        assert!(history.find("original task").unwrap() < history.find("recent request").unwrap());
        assert!(history.find("recent request").unwrap() < history.find("recent answer").unwrap());
        assert!(history.contains("🦊"));
        assert!(!history.contains("QUJD"));
        let delta = resume_handoff(&conversation, &conversation.messages, 1, "continue");
        assert!(delta.len() <= PROVIDER_HANDOFF_BYTES);
        assert!(!delta.contains("original task"));
        assert!(delta.contains("recent request") && delta.contains("recent answer"));
    }

    #[test]
    fn replacement_session_reserves_room_for_the_new_request_and_attachments() {
        let mut chat = handoff_conversation(vec![
            message("user", "prior marker"),
            message("assistant", "prior answer"),
        ]);
        chat.context_state.context_window_tokens = Some(12_000);
        chat.external_history = Some(crate::chat::types::ExternalHistoryTransition::new(
            &chat,
            crate::chat::types::ExternalHistoryMethod::ProviderHandoff,
        ));
        chat.messages.push(message("user", "continue"));
        let send = |chat: &crate::chat::Conversation, request: &str| {
            compose_history_handoff(chat, compose_external_prompt_passthrough(request), request)
                .unwrap()
                .full_prompt
        };
        assert!(send(&chat, "continue").contains("prior marker"));
        let large = "界".repeat(2_100);
        assert_eq!(send(&chat, &large), large);
        chat.messages
            .last_mut()
            .unwrap()
            .attachments
            .push(crate::chat::types::Attachment {
                id: "image".into(),
                attachment_type: "image".into(),
                name: "photo".into(),
                path: "photo.png".into(),
                content: None,
            });
        assert_eq!(send(&chat, "continue"), "continue");
    }

    #[test]
    fn rewind_history_keeps_the_visible_turns_before_the_request() {
        let history = rewind_history_block(&[
            message("user", "1"),
            message("assistant", "noted 1"),
            message("user", "2"),
            message("assistant", " "),
        ]);
        assert!(history.contains("User:\n1\n\nAssistant:\nnoted 1\n\nUser:\n2"));
        assert!(!history.contains("omitted"));
        assert!(rewind_history_block(&[]).is_empty());

        let composed = compose_external_prompt_with_history(
            compose_external_prompt("system rules", None, None, None, false, "3"),
            &history,
            "3",
        );
        // The request stays wrapped at the end so native prompt matching still sees only "3".
        assert!(composed.full_prompt.starts_with("<kivio_instructions>\n"));
        assert!(composed
            .full_prompt
            .ends_with("<user_request>\n3\n</user_request>"));
        assert!(composed.full_prompt.contains("system rules"));
        assert!(crate::external_agents::session::native_prompt_matches(
            &composed.full_prompt,
            "3"
        ));
    }

    #[test]
    fn rewind_history_is_bounded_and_keeps_the_newest_messages() {
        let long = "x".repeat(REWIND_HISTORY_MAX_CHARS / 2);
        let history = rewind_history_block(&[
            message("user", &format!("oldest {long}")),
            message("user", &format!("middle {long}")),
            message("user", "newest"),
        ]);
        assert!(history.contains("(Earlier messages are omitted.)"));
        assert!(!history.contains("oldest"));
        assert!(history.contains("middle"));
        assert!(history.ends_with("User:\nnewest"));

        let huge = rewind_history_block(&[
            message("user", "before"),
            message("assistant", &"y".repeat(REWIND_HISTORY_MAX_CHARS * 2)),
        ]);
        assert!(huge.contains("(This message is truncated.)"));
        assert!(huge.contains("(Earlier messages are omitted.)"));
        assert!(huge.chars().count() < REWIND_HISTORY_MAX_CHARS + 1_000);
    }

    #[test]
    fn compose_includes_instructions_and_user_request() {
        let composed = compose_external_prompt(
            "system rules",
            Some("skill body"),
            Some("/skills/x"),
            Some("x-abc"),
            false,
            "hello",
        );
        assert!(composed.full_prompt.contains("<kivio_instructions>"));
        assert!(composed.full_prompt.contains("</kivio_instructions>"));
        assert!(composed.full_prompt.contains("skill body"));
        assert!(composed
            .full_prompt
            .ends_with("<user_request>\nhello\n</user_request>"));
    }

    #[test]
    fn compose_first_turn_sends_only_latest_no_history() {
        // 历史重放已废除（R3）：compose 不再接收会话历史，prompt 只含最新一条消息 +（首轮）
        // instructions。断言 prompt 里不含任何历史 transcript 结构（`## user` / `## assistant`）。
        let composed =
            compose_external_prompt("system rules", None, None, None, false, "latest question");
        assert_eq!(
            composed.full_prompt.matches("latest question").count(),
            1,
            "latest user message must appear exactly once: {}",
            composed.full_prompt
        );
        assert!(!composed.full_prompt.contains("## user"));
        assert!(!composed.full_prompt.contains("## assistant"));
        assert!(composed.full_prompt.contains("<user_request>"));
        assert!(composed.full_prompt.contains("</user_request>"));
    }

    #[test]
    fn compose_resume_turn_is_bare_latest_message() {
        // skip_instructions=true（resume 轮：CLI 已持有历史与会话级系统指令）→ 会话级
        // instructions 不再重发，只发裸的最新消息。
        let composed =
            compose_external_prompt("system rules", None, None, None, true, "  follow up  ");
        assert_eq!(composed.full_prompt, "follow up");
        assert!(composed.instructions_block.is_empty());
        assert!(!composed.full_prompt.contains("<kivio_instructions>"));
        assert!(!composed.full_prompt.contains("<user_request>"));
    }

    /// **skill 正文每轮都要发**：active skill 是 per-turn 的选择（用户可以中途换 skill），
    /// 被 `skip_instructions` 一起抑制的话，resume 轮新激活的 skill 正文根本发不出去。
    #[test]
    fn compose_resume_turn_still_carries_the_active_skill_body() {
        let composed = compose_external_prompt(
            "system rules",
            Some("skill body"),
            None,
            None,
            true,
            "follow up",
        );
        assert!(composed.full_prompt.contains("skill body"));
        assert!(composed.full_prompt.contains("follow up"));
        // 会话级 instructions 仍然被抑制（那才是 skip_instructions 的目的）。
        assert!(!composed.full_prompt.contains("system rules"));
    }

    /// 走启动 flag 的 CLI（claude）由调用方传空 instructions ⇒ 正文里一个字都不带，
    /// 但 skill 正文照旧。
    #[test]
    fn compose_with_launch_flag_instructions_keeps_body_clean() {
        let composed =
            compose_external_prompt("", Some("skill body"), None, None, false, "question");
        assert!(composed.full_prompt.contains("skill body"));
        assert!(composed.full_prompt.contains("question"));
        assert_eq!(composed.instructions_block, "skill body");
    }

    #[test]
    fn instructions_via_launch_flag_covers_claude_and_pi() {
        for flagged in ["claude", "pi"] {
            let def =
                crate::external_agents::registry::get_agent_def(flagged).expect("flagged def");
            assert!(
                instructions_via_launch_flag(def),
                "{flagged} 应启用启动 flag 注入系统指令"
            );
        }
        for other in ["codex", "kimi", "opencode", "grok", "gemini", "hermes"] {
            let def = crate::external_agents::registry::get_agent_def(other).expect("agent def");
            assert!(
                !instructions_via_launch_flag(def),
                "{other} 不走 CLI 文件启动 flag"
            );
        }
    }

    #[test]
    fn append_user_suffix_keeps_attachments_inside_user_request_tag() {
        let mut wrapped = compose_external_prompt("rules", None, None, None, false, "inspect");
        wrapped.append_user_suffix("\n\n[attached: a.png]");
        assert!(wrapped
            .full_prompt
            .ends_with("<user_request>\ninspect\n\n[attached: a.png]\n</user_request>"));
        assert!(crate::external_agents::session::native_prompt_matches(
            &wrapped.full_prompt,
            "inspect"
        ));

        let mut bare = compose_external_prompt("rules", None, None, None, true, "inspect");
        bare.append_user_suffix("\n\n[attached: a.png]");
        assert_eq!(bare.full_prompt, "inspect\n\n[attached: a.png]");
    }

    #[test]
    fn prepend_fallback_instructions_merges_existing_kivio_instructions_block() {
        let with_skill =
            compose_external_prompt("", Some("skill body"), None, None, false, "question");
        let merged = prepend_fallback_instructions("daemon rules", &with_skill.full_prompt);
        assert_eq!(merged.matches("<kivio_instructions>").count(), 1);
        assert!(merged.contains("daemon rules\n\n---\n\nskill body"));
        assert!(merged.ends_with("<user_request>\nquestion\n</user_request>"));

        let bare = prepend_fallback_instructions("daemon rules", "question");
        assert!(bare.starts_with("<kivio_instructions>\ndaemon rules\n</kivio_instructions>"));
        assert!(bare.ends_with("<user_request>\nquestion\n</user_request>"));
    }

    #[test]
    fn cwd_hint_sanitizes_newlines_and_angle_brackets() {
        let extra = [AdditionalDirectory {
            path: "/tmp/repo\n<injected>".to_string(),
            name: Some("team\n<repo>".to_string()),
        }];
        let hint = cwd_hint("/tmp/work\r\n`x`", &extra);
        assert!(!hint.contains('\r'));
        assert!(!hint.contains("<injected>"));
        assert!(hint.contains("Markdown links with absolute paths"));
        assert!(hint.contains("run Git commands and commits inside that repository"));
    }

    #[test]
    fn is_cli_slash_input_detects_leading_slash() {
        assert!(is_cli_slash_input("/compact"));
        assert!(is_cli_slash_input("  /model gpt-5"));
        assert!(!is_cli_slash_input("hello /compact"));
        assert!(!is_cli_slash_input("plain text"));
    }

    #[test]
    fn passthrough_prompt_is_raw_slash_without_wrapper() {
        let composed = compose_external_prompt_passthrough("  /model gpt-5  ");
        assert_eq!(composed.full_prompt, "/model gpt-5");
        assert!(composed.instructions_block.is_empty());
        assert!(!composed.full_prompt.contains("# Instructions"));
    }

    #[test]
    fn daemon_instructions_include_live_set_prompt() {
        let instructions = build_external_daemon_instructions(
            "global identity",
            Some("Always answer in 文言文."),
            "remember the vault path",
            "/tmp/work",
            &[],
        );
        assert!(instructions.contains("global identity"), "{instructions}");
        assert!(
            instructions.contains("## Set instructions\n\nAlways answer in 文言文."),
            "{instructions}"
        );
        assert!(
            instructions.contains("## Memory\n\nremember the vault path"),
            "{instructions}"
        );
        assert!(instructions.contains("`/tmp/work`"), "{instructions}");
        let set_at = instructions.find("## Set instructions").expect("set");
        let memory_at = instructions.find("## Memory").expect("memory");
        assert!(set_at < memory_at, "set instructions must precede Memory");
    }

    #[test]
    fn daemon_instructions_omit_blank_set_and_global_prompt() {
        let instructions =
            build_external_daemon_instructions("  ", Some("   "), "", "/home/me/proj", &[]);
        assert!(
            !instructions.contains("## Set instructions"),
            "{instructions}"
        );
        assert!(!instructions.contains("## Memory"), "{instructions}");
        assert_eq!(instructions, cwd_hint("/home/me/proj", &[]));
    }

    #[test]
    fn daemon_instructions_list_additional_directories() {
        let extra = [AdditionalDirectory {
            path: "/home/me/biz-a".to_string(),
            name: Some("biz-a".to_string()),
        }];
        let instructions =
            build_external_daemon_instructions("", None, "", "/home/me/proj", &extra);
        assert!(instructions.contains("`/home/me/proj`"), "{instructions}");
        assert!(instructions.contains("`/home/me/biz-a`"), "{instructions}");
        assert!(instructions.contains("biz-a"), "{instructions}");
    }
}
