use std::path::Path;

use chrono::{Local, TimeZone};
use tauri::AppHandle;

use super::{
    storage::load_conversation, Attachment, ChatMessage, ChatMessageSegmentKind,
    ChatMessageSegmentPhase, Conversation,
};

#[derive(Clone, Copy)]
struct ExportLabels {
    created: &'static str,
    updated: &'static str,
    model: &'static str,
    user: &'static str,
    assistant: &'static str,
    image: &'static str,
    attachment: &'static str,
}

fn labels(language: &str) -> ExportLabels {
    if language.eq_ignore_ascii_case("en") {
        ExportLabels {
            created: "Created",
            updated: "Updated",
            model: "Model",
            user: "User",
            assistant: "Assistant",
            image: "Image",
            attachment: "Attachment",
        }
    } else {
        ExportLabels {
            created: "创建时间",
            updated: "更新时间",
            model: "模型",
            user: "用户",
            assistant: "助手",
            image: "图片",
            attachment: "附件",
        }
    }
}

fn format_timestamp(timestamp: i64) -> String {
    Local
        .timestamp_opt(timestamp, 0)
        .single()
        .map(|value| value.format("%Y-%m-%d %H:%M:%S").to_string())
        .unwrap_or_else(|| timestamp.to_string())
}

fn markdown_title(title: &str) -> String {
    let title = title.split_whitespace().collect::<Vec<_>>().join(" ");
    if title.is_empty() {
        "Conversation".to_string()
    } else {
        title
    }
}

fn attachment_placeholder(attachment: &Attachment, labels: ExportLabels) -> String {
    let kind = if attachment.attachment_type == "image" {
        labels.image
    } else {
        labels.attachment
    };
    let name = attachment.name.replace(['\r', '\n'], " ");
    if name.trim().is_empty() {
        format!("[{kind}]")
    } else {
        format!("[{kind}: {name}]")
    }
}

/// Display/export projection, independent of stored content and model replay.
/// Kept in sync with messageBody.ts through tests/fixtures/message-body.json.
pub(crate) fn message_body_text(message: &ChatMessage) -> String {
    if message.role != "assistant" {
        return message.content.clone();
    }
    let mut segments: Vec<_> = message.segments.iter().collect();
    segments.sort_by_key(|segment| segment.order);
    let mut parts: Vec<&str> = Vec::new();
    let mut raw_parts: Vec<&str> = Vec::new();
    let mut final_parts: Vec<&str> = Vec::new();
    for segment in segments {
        if segment.kind != ChatMessageSegmentKind::Text {
            continue;
        }
        raw_parts.push(segment.text.as_deref().unwrap_or_default());
        let text = segment.text.as_deref().unwrap_or_default().trim();
        if text.is_empty() {
            continue;
        }
        // Only normalize_assistant_segments' known fallback can be a duplicate;
        // identical independently generated text must still be retained.
        let synthesized = segment
            .id
            .strip_prefix("seg_")
            .and_then(|id| id.strip_suffix("_synthesis_text"))
            .is_some_and(|order| !order.is_empty() && order.bytes().all(|b| b.is_ascii_digit()))
            && matches!(
                segment.phase,
                ChatMessageSegmentPhase::Plain
                    | ChatMessageSegmentPhase::Synthesis
                    | ChatMessageSegmentPhase::Answer
                    | ChatMessageSegmentPhase::PartialAnswer
            );
        if synthesized && text == parts.join("\n\n") {
            continue;
        }
        parts.push(text);
        if matches!(
            segment.phase,
            ChatMessageSegmentPhase::Plain
                | ChatMessageSegmentPhase::Synthesis
                | ChatMessageSegmentPhase::Answer
                | ChatMessageSegmentPhase::PartialAnswer
        ) {
            final_parts.push(text);
        }
    }
    let content = message.content.trim();
    let is_content_mirror = parts.contains(&content)
        || content == parts.join("\n\n")
        || content == parts.join("\n")
        || content == raw_parts.join("").trim()
        || content == final_parts.join("\n\n");
    if !content.is_empty() && !is_content_mirror {
        parts.push(content);
    }
    parts.join("\n\n")
}

fn render_message(message: &ChatMessage, labels: ExportLabels) -> Option<String> {
    let body = message_body_text(message);
    let body = body.trim();
    if body.is_empty() && message.attachments.is_empty() {
        return None;
    }

    let role = if message.role == "user" {
        labels.user
    } else if message.role == "assistant" {
        labels.assistant
    } else {
        return None;
    };

    let mut section = format!("**{role}** · {}\n", format_timestamp(message.timestamp));
    if !body.is_empty() {
        section.push('\n');
        section.push_str(body);
        section.push('\n');
    }
    for attachment in &message.attachments {
        section.push('\n');
        section.push_str(&attachment_placeholder(attachment, labels));
        section.push('\n');
        // 虚拟文本附件（memory://）没有磁盘文件可引用，正文只存在附件记录里：
        // 直接内联渲染，否则导出的对话会永久缺失这部分用户输入。
        if let Some(text) = &attachment.content {
            let body = text.trim_end();
            if !body.is_empty() {
                section.push_str("\n附件正文：\n````text\n");
                section.push_str(body);
                section.push_str("\n````");
            }
        }
    }
    Some(section.trim_end().to_string())
}

pub(crate) fn render_conversation_markdown(conversation: &Conversation, language: &str) -> String {
    let labels = labels(language);
    let mut sections = vec![format!(
        "# {}\n\n- {}: {}\n- {}: {}\n- {}: {}",
        markdown_title(&conversation.title),
        labels.created,
        format_timestamp(conversation.created_at),
        labels.updated,
        format_timestamp(conversation.updated_at),
        labels.model,
        conversation.model,
    )];

    sections.extend(
        conversation
            .messages
            .iter()
            .filter_map(|message| render_message(message, labels)),
    );
    format!("{}\n", sections.join("\n\n---\n\n"))
}

#[tauri::command]
pub(crate) fn chat_export_conversation_markdown(
    app: AppHandle,
    conversation_id: String,
    path: String,
    language: String,
) -> Result<(), String> {
    if path.trim().is_empty() {
        return Err("export path is empty".to_string());
    }
    let conversation = load_conversation(&app, &conversation_id)?;
    let markdown = render_conversation_markdown(&conversation, &language);
    std::fs::write(Path::new(&path), markdown)
        .map_err(|err| format!("write conversation export: {err}"))
}

#[tauri::command]
pub(crate) async fn chat_export_set_backup(
    app: AppHandle,
    set_id: String,
    path: String,
) -> Result<(), String> {
    super::repository::repository(&app)
        .export_set_backup(&app, set_id, path.into())
        .await
        .map_err(super::repository::repository_error)
}

#[tauri::command]
pub(crate) async fn chat_import_set_backup(
    app: AppHandle,
    path: String,
) -> Result<super::ChatSet, String> {
    super::repository::repository(&app)
        .import_set_backup(&app, path.into())
        .await
        .map_err(super::repository::repository_error)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chat::{
        AgentPlanState, AgentRuntimeConfig, AgentTodoState, ConversationContextState,
    };
    use std::collections::HashMap;

    #[test]
    fn exported_body_matches_visible_body_fixtures() {
        let cases: serde_json::Value =
            serde_json::from_str(include_str!("../../../tests/fixtures/message-body.json"))
                .unwrap();
        for case in cases.as_array().unwrap() {
            let mut conversation = conversation();
            let mut message = conversation.messages.remove(1);
            message.content = case["content"].as_str().unwrap().to_string();
            message.segments = serde_json::from_value(case["segments"].clone()).unwrap();
            message.attachments.clear();
            let before = serde_json::to_value(&message).unwrap();
            conversation.messages = vec![message.clone()];
            let rendered = render_conversation_markdown(&conversation, "en");
            let mut expected = message.clone();
            expected.content = case["expected"].as_str().unwrap().to_string();
            expected.segments.clear();
            conversation.messages = vec![expected];
            assert_eq!(
                rendered,
                render_conversation_markdown(&conversation, "en"),
                "{}",
                case["name"]
            );
            assert_eq!(serde_json::to_value(&message).unwrap(), before);
        }
    }

    fn conversation() -> Conversation {
        Conversation {
            builtin_history: None,
            external_history: None,
            agent_handoffs: Vec::new(),
            external_cwd: None,
            worktree: None,
            runtime_locked: false,
            id: "conv_test".to_string(),
            revision: 0,
            title: "Export test".to_string(),
            provider_id: "secret-provider".to_string(),
            model: "gpt-test".to_string(),
            messages: vec![
                ChatMessage {
                    turn_model: None,
                    turn_diff: None,
                    delegation_task_id: None,
                    bot_direct_reply_to: None,
                    bot_direct_message: None,
                    irc_message: None,
                    id: "user_1".to_string(),
                    role: "user".to_string(),
                    content: "Hello".to_string(),
                    attachments: vec![Attachment {
                        id: "att_1".to_string(),
                        attachment_type: "file".to_string(),
                        name: "notes.pdf".to_string(),
                        path: "private/notes.pdf".to_string(),
                        content: None,
                    }],
                    reasoning: None,
                    artifacts: vec![],
                    tool_calls: vec![],
                    segments: vec![],
                    agent_plan: None,
                    api_messages: vec![],
                    model_messages: vec![],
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
                    timestamp: 1_700_000_000,
                    degraded: None,
                },
                ChatMessage {
                    turn_model: None,
                    turn_diff: None,
                    delegation_task_id: None,
                    bot_direct_reply_to: None,
                    bot_direct_message: None,
                    irc_message: None,
                    id: "assistant_1".to_string(),
                    role: "assistant".to_string(),
                    content: "Final answer".to_string(),
                    attachments: vec![Attachment {
                        id: "att_2".to_string(),
                        attachment_type: "image".to_string(),
                        name: "chart.png".to_string(),
                        path: "private/chart.png".to_string(),
                        content: None,
                    }],
                    reasoning: Some("private reasoning".to_string()),
                    artifacts: vec![],
                    tool_calls: vec![],
                    segments: vec![],
                    agent_plan: None,
                    api_messages: vec![serde_json::json!({"secret": "api transcript"})],
                    model_messages: vec![],
                    active_skill_id: None,
                    run_entry: None,
                    stream_outcome: Some("completed".to_string()),
                    usage: None,
                    anchor_usage: None,
                    cache_pair_input: None,
                    cache_pair_read: None,
                    run_duration_ms: None,
                    group_id: None,
                    provider_id: None,
                    model: None,
                    timestamp: 1_700_000_001,
                    degraded: None,
                },
            ],
            agent_runtime: AgentRuntimeConfig::default(),
            active_skill_id: None,
            assistant_id: None,
            assistant_snapshot: None,
            created_at: 1_700_000_000,
            updated_at: 1_700_000_001,
            pinned: false,
            archived: false,
            folder: None,
            project_id: None,
            set_id: None,
            bot_id: None,
            context_state: ConversationContextState::default(),
            agent_todo_state: AgentTodoState::default(),
            agent_plan_state: AgentPlanState::default(),
            goal_state: None,
            knowledge_base_ids: vec![],
            force_knowledge_search: false,
            additional_directories: Vec::new(),
            thinking_level: None,
            web_search_mode: None,
            reply_models: vec![],
            group_selections: HashMap::new(),
            forked_from: None,
        }
    }

    #[test]
    fn renders_readable_chinese_markdown_without_internal_fields() {
        let markdown = render_conversation_markdown(&conversation(), "zh");
        assert!(markdown.contains("# Export test"));
        assert!(markdown.contains("notes.pdf"));
        assert!(markdown.contains("chart.png"));
        assert!(markdown.contains("Final answer"));
        assert!(!markdown.contains("private reasoning"));
        assert!(!markdown.contains("api transcript"));
        assert!(!markdown.contains("secret-provider"));
        assert!(!markdown.contains("private/chart.png"));
    }

    #[test]
    fn renders_memory_text_attachment_body_inline() {
        let mut conversation = conversation();
        conversation.messages[0].attachments.push(Attachment {
            id: "att_mem".to_string(),
            attachment_type: "file".to_string(),
            name: "已粘贴的文本.txt".to_string(),
            path: "memory://abc".to_string(),
            content: Some("第一行日志\n第二行日志".to_string()),
        });

        let markdown = render_conversation_markdown(&conversation, "zh");
        assert!(markdown.contains("已粘贴的文本.txt"));
        assert!(markdown.contains("第一行日志\n第二行日志"));
    }

    #[test]
    fn skips_empty_internal_only_messages() {
        let mut conversation = conversation();
        let before = render_conversation_markdown(&conversation, "en");
        conversation.messages.push(ChatMessage {
            turn_model: None,
            turn_diff: None,
            delegation_task_id: None,
            bot_direct_reply_to: None,
            bot_direct_message: None,
            irc_message: None,
            id: "assistant_empty".to_string(),
            role: "assistant".to_string(),
            content: String::new(),
            attachments: vec![],
            reasoning: Some("hidden".to_string()),
            artifacts: vec![],
            tool_calls: vec![],
            segments: vec![],
            agent_plan: None,
            api_messages: vec![],
            model_messages: vec![],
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
            timestamp: 1_700_000_002,
            degraded: None,
        });

        let markdown = render_conversation_markdown(&conversation, "en");
        assert_eq!(markdown, before);
        assert!(!markdown.contains("hidden"));
    }
}
