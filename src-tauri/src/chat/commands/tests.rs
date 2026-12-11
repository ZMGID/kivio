use std::{collections::HashMap, path::Path};

use crate::chat::agent_preparation as agent_prepare;
use crate::chat::attachments::compose_user_content_for_api;
use crate::chat::context_estimate::estimate_image_tokens;
use crate::chat::model::{
    openai_messages_from_model_messages, MessagePart, ModelMessage, ModelRole,
};
use crate::chat::vision::{user_content_with_auxiliary_vision_result, AuxiliaryVisionResult};
use crate::chat::{
    AgentTodoState, Attachment, CompactionBoundaryRecord, ConversationContextState,
    ConversationContextSummary, ModelRef,
};
use crate::mcp::ChatToolDefinition;
use crate::settings::{ModelProvider, SessionModel, Settings};
use crate::skills;

use super::catalog::{assistant_from_builder_args, strip_transcripts_for_frontend};
use super::context::{
    accumulate_source_ids, apply_context_clear, build_chat_api_messages, conversation_cache_usage,
    count_tokens_in_value, group_answer_excluded_from_context, mark_summary_stale_if_needed,
    resolve_usage_anchor,
};
use super::interaction::{format_tool_approval_summary, stream_delta_event_kinds};
use super::messages::{
    assistant_model_messages_for_storage, build_assistant_message, build_error_arm_message,
    content_from_segments, history_unchanged, normalize_assistant_segments,
    reasoning_from_segments, reconcile_orphan_tool_segments, replace_final_text_segments_for_edit,
};
use super::mutations::{
    apply_regenerate_truncation, apply_reply_with_model_result, build_fork_messages,
    build_fork_messages_before_anchor, prepare_reply_with_model, remove_assistant_answer,
};
use super::reply_runtime::resolve_reply_arms;
use super::sanitization::sanitize_image_payloads_for_model;
use super::title::{generate_title, sanitize_generated_title};
use super::tooling::{
    apply_agent_plan_tool_filter, apply_chat_mode_tool_filter,
    apply_inline_code_request_tool_filter, resolve_request_skill,
    should_answer_inline_without_file_write, try_apply_skill_slash_trigger,
};
use super::*;

#[test]
fn accumulate_source_ids_unions_previous_and_new_range() {
    use crate::chat::types::ConversationContextState;
    let messages: Vec<ChatMessage> = ["m0", "m1", "m2", "m3", "m4"]
        .iter()
        .map(|id| test_chat_message(id, "user", "x", 0))
        .collect();
    let mut conversation = test_conversation_with_messages(messages);
    // 已有 S1 覆盖 m0..=m1（source_until = m1，ids = [m0, m1]）。
    conversation.context_state = ConversationContextState {
        summary: Some(ConversationContextSummary {
            id: "ctxsum_prev".to_string(),
            content: "prev".to_string(),
            source_message_ids: vec!["m0".to_string(), "m1".to_string()],
            source_until_message_id: "m1".to_string(),
            token_estimate_before: 0,
            token_estimate_after: 0,
            created_at: 0,
            provider_id: "p".to_string(),
            model: "m".to_string(),
            stale: false,
            file_ledger: None,
            replay: None,
        }),
        ..Default::default()
    };
    // 新压缩覆盖到 m3 → ids = S1.ids ∪ (m2, m3)。
    let ids = accumulate_source_ids(&conversation, "m3");
    assert_eq!(ids, vec!["m0", "m1", "m2", "m3"]);
    // until_id 未找到 → 仅旧 ids。
    assert_eq!(
        accumulate_source_ids(&conversation, "nope"),
        vec!["m0", "m1"]
    );
}

#[test]
fn accumulate_source_ids_no_previous_summary() {
    let messages: Vec<ChatMessage> = ["a", "b", "c"]
        .iter()
        .map(|id| test_chat_message(id, "user", "x", 0))
        .collect();
    let conversation = test_conversation_with_messages(messages);
    // 无旧 summary → 从头累积到 until_id。
    assert_eq!(accumulate_source_ids(&conversation, "b"), vec!["a", "b"]);
}

#[test]
fn accumulate_source_ids_starts_after_context_clear() {
    let messages: Vec<ChatMessage> = ["a", "b", "c"]
        .iter()
        .map(|id| test_chat_message(id, "user", "x", 0))
        .collect();
    let mut conversation = test_conversation_with_messages(messages);
    conversation.context_state.clear_boundaries.push(
        crate::chat::types::ContextClearBoundaryRecord {
            id: "clr".to_string(),
            source_until_message_id: "a".to_string(),
            created_at: 1,
        },
    );
    assert_eq!(accumulate_source_ids(&conversation, "c"), vec!["b", "c"]);
}

#[test]
fn history_window_resolves_segment_and_presentation_dependencies_from_tools() {
    let artifact = serde_json::json!({"id":"art_tool", "name":"tool.png", "mime_type":"image/png", "data_url":""});
    let mut origin = test_chat_message("origin", "assistant", "", 1);
    origin.tool_calls = serde_json::from_value(serde_json::json!([{
        "id":"read", "name":"read", "source":"native", "arguments":"{}", "status":"success", "artifacts":[artifact]
    }])).unwrap();
    let mut target = test_chat_message("target", "assistant", "", 2);
    target.segments = serde_json::from_value(serde_json::json!([{
        "id":"text", "kind":"text", "phase":"plain", "order":0, "text":"![tool](artifact:art_tool)"
    }]))
    .unwrap();
    let mut messages = vec![origin, target];
    assert_eq!(
        crate::chat::artifacts::missing_history_artifact_ids(&messages[1..2]).len(),
        1
    );
    messages[1].segments.clear();
    for mode in ["preview", "prepare"] {
        messages[1].tool_calls = serde_json::from_value(serde_json::json!([{
            "id":"present", "name":"present_artifacts", "source":"native", "arguments":"{}", "status":"success",
            "structured_content":{"type":"artifact_presentation", "artifactIds":["art_tool", "art_tool", "art_missing"], "mode":mode}
        }])).unwrap();
        let dependencies = crate::chat::artifacts::missing_history_artifact_ids(&messages[1..2]);
        assert!(dependencies.contains("art_tool"));
        assert!(dependencies.contains("art_missing"));
    }
}

#[test]
fn resolve_thinking_maps_levels_and_defaults_to_high() {
    let mut provider = test_provider("test", "Test", vec!["effort-model"]);
    provider.model_overrides.insert(
        "effort-model".into(),
        crate::settings::ModelInfo {
            reasoning_efforts: Some(
                ["low", "medium", "high", "xhigh", "max"]
                    .into_iter()
                    .map(str::to_string)
                    .collect(),
            ),
            ..Default::default()
        },
    );
    let r = |level: Option<&str>, global: bool| {
        resolve_thinking(level, global, Some(&provider), "effort-model").unwrap()
    };
    // 未设置 → 默认档 high，不再跟随全局（全局只服务 lens / 翻译）。
    assert_eq!(r(None, true), (true, Some("high".to_string())));
    assert_eq!(r(None, false), (true, Some("high".to_string())));
    // off → 强制关。
    assert_eq!(r(Some("off"), true), (false, None));
    // 具体等级 → 开 + 带等级。
    assert_eq!(r(Some("low"), false), (true, Some("low".to_string())));
    assert_eq!(r(Some("high"), false), (true, Some("high".to_string())));
    // 各个受支持的等级原样放行。
    assert_eq!(r(Some("xhigh"), false), (true, Some("xhigh".to_string())));
    assert_eq!(r(Some("max"), false), (true, Some("max".to_string())));
    // 未知值 → 当作未设置，落默认档 high。
    assert_eq!(r(Some("ultra"), true), (true, Some("high".to_string())));
}

#[test]
fn text_only_video_replay_preserves_identity_without_opening_missing_files() {
    let conversation: Conversation = serde_json::from_value(serde_json::json!({
        "id": "video-replay", "title": "video", "provider_id": "main", "model": "text",
        "created_at": 1, "updated_at": 1,
        "messages": [{"id": "u1", "role": "user", "content": "Hello", "timestamp": 1,
            "attachments": [{"id": "v1", "type": "video", "name": "clip.mp4", "path": "missing.mp4"}]}]
    })).unwrap();
    let messages = super::context::build_chat_api_messages_with_video(
        None,
        "system",
        &conversation,
        Some(0),
        None,
        &[],
        false,
    )
    .unwrap();
    assert_eq!(crate::chat::video_analysis::video_count(&messages), 0);
    assert!(messages[1]["content"][0]["text"]
        .as_str()
        .unwrap()
        .contains("clip.mp4 [v1]"));
    assert_eq!(messages[1]["content"][1]["text"], "Hello");
    assert_eq!(conversation.messages[0].attachments.len(), 1);
}

#[test]
fn only_the_builtin_schedule_skips_tool_approval() {
    use crate::chat::tool_runtime::tool_requires_approval_for_policy;
    let mut tool = crate::scheduled_tasks::tools::tool_definition();
    assert!(!tool_requires_approval_for_policy("always_confirm", &tool));
    tool.source = "mcp".into();
    tool.server_id = Some("third-party".into());
    assert!(tool_requires_approval_for_policy("always_confirm", &tool));
}

#[test]
fn video_analysis_tool_is_available_in_chat_and_plan_without_extra_approval() {
    let tool = crate::chat::video_analysis::tool_definition();
    assert!(agent_prepare::builtin_tool_bypasses_approval(&tool));
    let mut tools = vec![tool.clone()];
    assert!(
        super::tooling::apply_chat_mode_tool_filter(&mut tools, true, &Default::default())
            .is_empty()
    );
    assert_eq!(tools.len(), 1);
    assert!(super::tooling::apply_agent_plan_tool_filter(&mut tools, true).is_empty());
    assert_eq!(tools.len(), 1);
}

#[test]
fn resolve_thinking_drops_level_for_models_without_effort_knob() {
    let mut provider = test_provider("test", "Test", vec!["toggle-model"]);
    provider.model_overrides.insert(
        "toggle-model".into(),
        crate::settings::ModelInfo {
            reasoning_efforts: Some(Vec::new()),
            ..Default::default()
        },
    );
    assert_eq!(
        resolve_thinking(Some("high"), true, Some(&provider), "toggle-model").unwrap(),
        (true, None)
    );
    assert_eq!(
        resolve_thinking(Some("off"), true, Some(&provider), "toggle-model").unwrap(),
        (false, None)
    );
}

#[test]
fn builder_args_produce_valid_assistant() {
    let args = serde_json::json!({
        "name": "  写作助手 ",
        "system_prompt": "你是写作助手。",
        "description": "写文案",
        "mcp_server_ids": ["mcp-1", "  ", "mcp-2"],
        "skill_ids": ["doc"],
        "knowledge_base_ids": ["kb_docs", "kb_faq"]
    });
    let a = assistant_from_builder_args(&args).expect("should parse");
    assert!(a.id.starts_with("asst_"));
    assert_eq!(a.name, "写作助手");
    assert_eq!(a.system_prompt, "你是写作助手。");
    assert_eq!(a.source, "user");
    assert!(!a.built_in);
    assert_eq!(a.mcp_server_ids, vec!["mcp-1", "mcp-2"]); // 空串被过滤
    assert_eq!(a.skill_ids, vec!["doc"]);
    assert_eq!(a.defaults.knowledge_base_ids, ["kb_docs", "kb_faq"]);
}

#[test]
fn blank_chat_reuse_requires_the_current_expert_and_untouched_mounts() {
    let expert: crate::chat::types::ChatAssistantSnapshot =
        serde_json::from_value(serde_json::json!({
            "id": "asst_docs", "name": "Docs", "tool_policy": "allowlist",
            "mcp_server_ids": ["docs"], "skill_ids": ["read"], "knowledge_base_ids": ["kb_docs"],
        }))
        .unwrap();
    let mut blank = test_conversation_with_messages(vec![]);
    blank.apply_assistant(Some(expert.clone()));
    assert!(blank.matches_new_expert(&expert));

    let mut edited = expert.clone();
    edited.mcp_server_ids.clear();
    assert!(!blank.matches_new_expert(&edited));
    let mut edited = expert.clone();
    edited.skill_ids.clear();
    assert!(!blank.matches_new_expert(&edited));

    blank.attach_manual_knowledge_bases(&["kb_docs".into()]);
    assert!(!blank.matches_new_expert(&expert));
}

#[test]
fn expert_knowledge_defaults_follow_switches_and_leave_manual_sources_attached() {
    let mut chat = test_conversation_with_messages(vec![]);
    chat.knowledge_base_ids.push("kb_manual".into());
    let expert = |id: &str, ids: &[&str]| {
        serde_json::from_value(serde_json::json!({
            "id": id, "name": id, "knowledge_base_ids": ids,
        }))
        .unwrap()
    };
    let mut older = chat.clone();
    older.assistant_snapshot = Some(expert("pre-provenance", &["kb_manual"]));
    older.apply_assistant(None);
    assert_eq!(older.knowledge_base_ids, ["kb_manual"]);
    chat.apply_assistant(Some(expert("a", &["kb_one", "kb_shared", "kb_manual"])));
    assert_eq!(
        chat.knowledge_base_ids,
        ["kb_manual", "kb_one", "kb_shared"]
    );
    chat.apply_assistant(Some(expert("b", &["kb_shared"])));
    assert_eq!(chat.knowledge_base_ids, ["kb_manual", "kb_shared"]);
    chat.set_knowledge_bases(vec!["kb_manual".into()]);
    chat.attach_manual_knowledge_bases(&["kb_shared".into()]);
    let mut chat: Conversation =
        serde_json::from_value(serde_json::to_value(chat).unwrap()).unwrap();
    chat.apply_assistant(None);
    assert_eq!(chat.knowledge_base_ids, ["kb_manual", "kb_shared"]);
}

#[test]
fn builder_args_reject_missing_required() {
    assert!(assistant_from_builder_args(&serde_json::json!({ "system_prompt": "x" })).is_err());
    assert!(assistant_from_builder_args(&serde_json::json!({ "name": "x" })).is_err());
    assert!(assistant_from_builder_args(
        &serde_json::json!({ "name": "x", "system_prompt": "  " })
    )
    .is_err());
}
fn slash_skill_record(id: &str, name: &str, triggers: Vec<&str>) -> skills::SkillRecord {
    skills::SkillRecord {
        meta: skills::SkillMeta {
            id: id.to_string(),
            name: name.to_string(),
            description: "desc".to_string(),
            source: "user".to_string(),
            path: None,
            recommended_tools: vec![],
            disable_model_invocation: false,
            files: vec![],
            triggers: triggers.into_iter().map(str::to_string).collect(),
            argument_hint: Some("<message>".to_string()),
            arguments: vec!["message".to_string()],
        },
        location: std::path::PathBuf::from(format!("/skills/{id}/SKILL.md")),
        base_dir: std::path::PathBuf::from(format!("/skills/{id}")),
        body: "Write a commit for: $ARGUMENTS (subject $MESSAGE)".to_string(),
    }
}

fn slash_skill_registry(record: skills::SkillRecord) -> skills::SkillRegistry {
    skills::SkillRegistry {
        records: vec![record],
        warnings: vec![],
        scan_failed: false,
    }
}

#[test]
fn slash_trigger_prepares_instructions_and_pins_skill() {
    let registry = slash_skill_registry(slash_skill_record("commit", "Commit", vec!["/commit"]));
    let chat_tools = crate::settings::ChatToolsConfig::default();

    let (skill_id, rewritten) =
        try_apply_skill_slash_trigger(&registry, &chat_tools, "/commit fix login")
            .expect("slash trigger should match");

    assert_eq!(skill_id, "commit");
    assert!(rewritten.starts_with("<skill_content name=\"Commit\">"));
    assert!(rewritten.contains("Skill directory:"));
    assert!(rewritten.contains("Write a commit for: fix login"));
    // first positional arg ($MESSAGE) → "fix"
    assert!(rewritten.contains("subject fix"));
}

#[test]
fn slash_trigger_keeps_user_task_and_loads_instructions_once() {
    let mut record = slash_skill_record("frontend-design", "Frontend Design", vec![]);
    record.body = "Create distinctive interfaces.".to_string();
    let registry = slash_skill_registry(record);
    // Re-resolve persisted/edited text for every reply, including no-argument use.
    for input in [
        "/frontend-design",
        "/frontend-design 做一个登录页",
        "/frontend-design 改成深色",
    ] {
        for tools_available in [false, true] {
            let mut chat_tools = crate::settings::ChatToolsConfig::default();
            chat_tools.skill_fallback_mode = "progressive".to_string();
            let (id, detail) =
                resolve_request_skill(&registry, &mut chat_tools, input, Some("another-skill"));
            assert_eq!(id.as_deref(), Some("frontend-design"));
            let prompt = agent_prepare::build_chat_prompt(
                "zh-CN",
                false,
                false,
                &registry,
                &chat_tools,
                tools_available,
                &[],
                id.as_deref(),
                detail.as_ref(),
                None,
                None,
                "",
                false,
                None,
                None,
                None,
                None,
                None,
                None,
                &[],
            );
            let prompt = format!("{}\n{}", prompt.system, prompt.context);
            assert_eq!(prompt.matches("Create distinctive interfaces.").count(), 1);
            assert!(!prompt.contains("Activate it with the skill tool"));
            let conversation = test_conversation_with_messages(vec![test_chat_message(
                "user-slash",
                "user",
                input,
                1,
            )]);
            let stored = serde_json::to_string(&conversation).unwrap();
            assert!(!stored.contains("Create distinctive interfaces."));
            let reloaded: Conversation = serde_json::from_str(&stored).unwrap();
            let messages =
                build_chat_api_messages(None, &prompt, &reloaded, Some(0), None, &[]).unwrap();
            assert_eq!(messages[1]["content"], input);
        }
    }
}

#[test]
fn slash_trigger_resolves_arguments_without_changing_registry_or_other_turns() {
    let registry = slash_skill_registry(slash_skill_record("commit", "Commit", vec!["/ci"]));
    for (input, expected) in [
        ("/ci fix login", "fix login"),
        ("/ci fix logout", "fix logout"),
    ] {
        let mut config = crate::settings::ChatToolsConfig::default();
        let (_, detail) = resolve_request_skill(&registry, &mut config, input, None);
        assert!(detail
            .unwrap()
            .body
            .contains(&format!("Write a commit for: {expected}")));
    }
    assert!(registry.records[0].body.contains("$ARGUMENTS"));
    let mut config = crate::settings::ChatToolsConfig::default();
    config.skill_fallback_mode = "progressive".to_string();
    let (id, detail) = resolve_request_skill(&registry, &mut config, "next task", None);
    assert!(id.is_none() && detail.is_none());
    assert_eq!(config.skill_fallback_mode, "progressive");
}

#[test]
fn slash_trigger_ignores_non_slash_and_unknown() {
    let registry = slash_skill_registry(slash_skill_record("commit", "Commit", vec!["/commit"]));
    let chat_tools = crate::settings::ChatToolsConfig::default();

    assert!(try_apply_skill_slash_trigger(&registry, &chat_tools, "commit fix").is_none());
    assert!(try_apply_skill_slash_trigger(&registry, &chat_tools, "/unknown x").is_none());
}

#[test]
fn slash_trigger_activates_inline_skills_without_losing_the_task() {
    let registry = slash_skill_registry(slash_skill_record("commit", "Commit", vec!["/commit"]));
    let config = crate::settings::ChatToolsConfig::default();
    for content in [
        "请用/commit fix login",
        "please /commit fix login",
        "please\n/commit fix login",
    ] {
        let (id, body) = try_apply_skill_slash_trigger(&registry, &config, content).unwrap();
        assert_eq!(id, "commit");
        assert!(body.contains("Write a commit for: fix login"));
    }
    for content in [
        "https://host/commit",
        "`/commit`",
        "/commit/file",
        "> /commit",
    ] {
        assert!(try_apply_skill_slash_trigger(&registry, &config, content).is_none());
    }
}

#[test]
fn slash_trigger_loads_multiple_inline_skills_once() {
    let registry = skills::SkillRegistry {
        records: vec![
            slash_skill_record("review", "Review", vec![]),
            slash_skill_record("commit", "Commit", vec![]),
        ],
        warnings: vec![],
        scan_failed: false,
    };
    let mut config = crate::settings::ChatToolsConfig::default();
    let (id, detail) = resolve_request_skill(
        &registry,
        &mut config,
        "please /review changes then /commit fix login /review again",
        None,
    );
    assert_eq!(id.as_deref(), Some("review"));
    let body = detail.unwrap().body;
    assert_eq!(body.matches("<skill_content name=\"Review\">").count(), 1);
    assert_eq!(body.matches("<skill_content name=\"Commit\">").count(), 1);
    assert!(body.contains("Write a commit for: fix login"));
}

#[test]
fn slash_trigger_skips_disabled_skill() {
    let registry = slash_skill_registry(slash_skill_record("commit", "Commit", vec!["/commit"]));
    let mut chat_tools = crate::settings::ChatToolsConfig::default();
    chat_tools.disabled_skill_ids = vec!["commit".to_string()];

    assert!(try_apply_skill_slash_trigger(&registry, &chat_tools, "/commit fix").is_none());
}

#[test]
fn slash_trigger_allows_explicit_only_skills() {
    let mut record = slash_skill_record("commit", "Commit", vec![]);
    record.meta.disable_model_invocation = true;
    let registry = slash_skill_registry(record);
    let mut config = crate::settings::ChatToolsConfig::default();
    config.skill_fallback_mode = "progressive".to_string();
    let (id, _) = resolve_request_skill(&registry, &mut config, "/commit fix", None);
    assert_eq!(id.as_deref(), Some("commit"));
}

fn test_provider(id: &str, name: &str, enabled_models: Vec<&str>) -> ModelProvider {
    ModelProvider {
        id: id.to_string(),
        name: name.to_string(),
        api_keys: vec!["sk-test".to_string()],
        api_key_legacy: None,
        base_url: "https://api.example.com/v1".to_string(),
        available_models: Vec::new(),
        enabled_models: enabled_models.into_iter().map(str::to_string).collect(),
        enabled: true,
        api_format: "openai_chat".to_string(),
        model_overrides: HashMap::new(),
        compress_request_body: false,
        request: Default::default(),
        active_key_index: 0,
        disabled_key_indices: Vec::new(),
    }
}

#[test]
fn inline_code_request_filter_removes_file_creation_tools_for_fenced_code() {
    let mut tools = vec![
        crate::mcp::types::native_read_file_tool(),
        crate::mcp::types::native_write_file_tool(),
        crate::mcp::types::native_edit_file_tool(),
    ];

    apply_inline_code_request_tool_filter(
        &mut tools,
        Some("生成一个完整的 HTML demo，用 ```html 代码块包起来。"),
    );

    assert!(tools.iter().any(|tool| tool.name == "read"));
    assert!(!tools.iter().any(|tool| tool.name == "write"));
    assert!(tools.iter().any(|tool| tool.name == "edit"));
}

#[test]
fn inline_code_request_filter_does_not_hide_file_tools_for_generic_demo_words() {
    let mut tools = vec![
        crate::mcp::types::native_read_file_tool(),
        crate::mcp::types::native_write_file_tool(),
    ];

    apply_inline_code_request_tool_filter(&mut tools, Some("生成一个完整的 HTML demo"));

    assert!(tools.iter().any(|tool| tool.name == "write"));
}

#[test]
fn inline_code_request_filter_treats_put_into_code_block_as_inline() {
    let mut tools = vec![
        crate::mcp::types::native_read_file_tool(),
        crate::mcp::types::native_write_file_tool(),
    ];

    apply_inline_code_request_tool_filter(&mut tools, Some("把完整 HTML 放到代码块里给我"));

    assert!(!tools.iter().any(|tool| tool.name == "write"));
}

#[test]
fn inline_code_request_filter_keeps_write_tools_for_save_intent() {
    let mut tools = vec![
        crate::mcp::types::native_read_file_tool(),
        crate::mcp::types::native_write_file_tool(),
        crate::mcp::types::native_edit_file_tool(),
    ];

    apply_inline_code_request_tool_filter(
        &mut tools,
        Some("生成一个完整的 HTML demo，保存为 ~/news-demo.html。"),
    );

    assert!(tools.iter().any(|tool| tool.name == "write"));
    assert!(tools.iter().any(|tool| tool.name == "edit"));
}

#[test]
fn agent_plan_tool_filter_keeps_only_read_only_and_agent_state_tools() {
    let readonly_mcp_tool = ChatToolDefinition {
        id: "mcp__docs__search".to_string(),
        name: "search".to_string(),
        description: "Search docs".to_string(),
        source: "mcp".to_string(),
        server_id: Some("docs".to_string()),
        server_name: Some("Docs".to_string()),
        input_schema: serde_json::json!({"type": "object"}),
        sensitive: false,
        annotations: Some(serde_json::json!({ "readOnlyHint": true })),
        output_schema: None,
    };
    let write_mcp_tool = ChatToolDefinition {
        id: "mcp__fs__write".to_string(),
        name: "write".to_string(),
        description: "Write file".to_string(),
        source: "mcp".to_string(),
        server_id: Some("fs".to_string()),
        server_name: Some("FS".to_string()),
        input_schema: serde_json::json!({"type": "object"}),
        sensitive: true,
        annotations: Some(serde_json::json!({ "readOnlyHint": false })),
        output_schema: None,
    };
    let mut tools = vec![
        crate::mcp::types::native_read_file_tool(),
        crate::mcp::types::native_write_file_tool(),
        crate::mcp::types::native_run_command_tool(),
        crate::mcp::types::native_memory_read_tool(),
        crate::mcp::types::native_memory_modify_tool(),
        crate::mcp::types::mixer_generate_image_tool(),
        crate::mcp::types::native_skill_activate_tool(),
        crate::chat::ask_user::ask_user_tool(),
        crate::chat::todo::todo_write_tool(),
        readonly_mcp_tool,
        write_mcp_tool,
    ];

    let blocked = apply_agent_plan_tool_filter(&mut tools, true);

    let names = tools
        .iter()
        .map(|tool| tool.openai_tool_name())
        .collect::<Vec<_>>();
    let blocked_names = blocked
        .iter()
        .map(|tool| tool.openai_tool_name())
        .collect::<Vec<_>>();
    assert!(names.contains(&"read".to_string()));
    assert!(names.contains(&"memory_read".to_string()));
    assert!(names.contains(&"skill".to_string()));
    assert!(names.contains(&"ask_user".to_string()));
    assert!(names.contains(&"todo_write".to_string()));
    assert!(names.contains(&"mcp__docs__search".to_string()));
    assert!(!names.contains(&"write".to_string()));
    assert!(!names.contains(&"bash".to_string()));
    assert!(!names.contains(&"memory_modify".to_string()));
    assert!(!names.contains(&"mixer_generate_image".to_string()));
    assert!(!names.contains(&"mcp__fs__write".to_string()));
    assert!(blocked_names.contains(&"write".to_string()));
    assert!(blocked_names.contains(&"bash".to_string()));
    assert!(blocked_names.contains(&"memory_modify".to_string()));
    assert!(blocked_names.contains(&"mixer_generate_image".to_string()));
    assert!(blocked_names.contains(&"mcp__fs__write".to_string()));
}

#[test]
fn agent_plan_tool_filter_is_noop_outside_plan_mode() {
    let mut tools = vec![
        crate::mcp::types::native_read_file_tool(),
        crate::mcp::types::native_write_file_tool(),
        crate::mcp::types::native_run_command_tool(),
    ];

    let blocked = apply_agent_plan_tool_filter(&mut tools, false);

    assert!(tools.iter().any(|tool| tool.name == "read"));
    assert!(tools.iter().any(|tool| tool.name == "write"));
    assert!(tools.iter().any(|tool| tool.name == "bash"));
    assert!(blocked.is_empty());
}

#[test]
fn chat_mode_tool_filter_keeps_research_tools_only() {
    let readonly_mcp_tool = ChatToolDefinition {
        id: "mcp__docs__search".to_string(),
        name: "search".to_string(),
        description: "Search docs".to_string(),
        source: "mcp".to_string(),
        server_id: Some("docs".to_string()),
        server_name: Some("Docs".to_string()),
        input_schema: serde_json::json!({"type": "object"}),
        sensitive: false,
        annotations: Some(serde_json::json!({ "readOnlyHint": true })),
        output_schema: None,
    };
    let write_mcp_tool = ChatToolDefinition {
        id: "mcp__fs__write".to_string(),
        name: "write".to_string(),
        description: "Write file".to_string(),
        source: "mcp".to_string(),
        server_id: Some("fs".to_string()),
        server_name: Some("FS".to_string()),
        input_schema: serde_json::json!({"type": "object"}),
        sensitive: true,
        annotations: Some(serde_json::json!({ "readOnlyHint": false })),
        output_schema: None,
    };
    let mut tools = vec![
        crate::mcp::types::native_web_search_tool(),
        crate::mcp::types::native_web_fetch_tool(),
        crate::mcp::types::native_knowledge_search_tool(),
        crate::mcp::types::native_automation_tool(),
        crate::scheduled_tasks::tools::tool_definition(),
        crate::mcp::types::native_read_file_tool(),
        crate::mcp::types::native_write_file_tool(),
        crate::mcp::types::native_run_command_tool(),
        crate::mcp::types::native_memory_read_tool(),
        crate::mcp::types::native_memory_modify_tool(),
        crate::mcp::types::native_skill_activate_tool(),
        crate::chat::ask_user::ask_user_tool(),
        crate::mcp::types::native_html_render_tool(),
        crate::mcp::types::native_html_preview_tool(),
        crate::chat::todo::todo_write_tool(),
        readonly_mcp_tool,
        write_mcp_tool,
    ];

    let blocked = apply_chat_mode_tool_filter(
        &mut tools,
        true,
        &crate::settings::ChatModeConfig::default(),
    );
    let names = tools
        .iter()
        .map(|tool| tool.openai_tool_name())
        .collect::<Vec<_>>();
    let blocked_names = blocked
        .iter()
        .map(|tool| tool.openai_tool_name())
        .collect::<Vec<_>>();

    assert!(names.contains(&"search_web".to_string()) || names.contains(&"web_search".to_string()));
    assert!(names.contains(&"web_fetch".to_string()));
    assert!(names.contains(&"knowledge_search".to_string()));
    assert!(names.contains(&"automation".to_string()));
    assert!(names.contains(&"schedule".to_string()));
    assert!(names.contains(&"memory_read".to_string()));
    assert!(names.contains(&"ask_user".to_string()));
    assert!(names.contains(&"html_render".to_string()));
    assert!(names.contains(&"html_preview".to_string()));
    assert!(names.contains(&"mcp__docs__search".to_string()));
    assert!(!names.contains(&"read".to_string()));
    assert!(!names.contains(&"write".to_string()));
    assert!(!names.contains(&"bash".to_string()));
    assert!(!names.contains(&"todo_write".to_string()));
    assert!(!names.contains(&"skill".to_string()));
    assert!(!names.contains(&"memory_modify".to_string()));
    assert!(!names.contains(&"mcp__fs__write".to_string()));
    assert!(blocked_names.contains(&"read".to_string()));
    assert!(blocked_names.contains(&"bash".to_string()));
}

#[test]
fn chat_mode_tool_filter_is_noop_when_disabled() {
    let mut tools = vec![
        crate::mcp::types::native_read_file_tool(),
        crate::mcp::types::native_write_file_tool(),
    ];
    let blocked = apply_chat_mode_tool_filter(
        &mut tools,
        false,
        &crate::settings::ChatModeConfig::default(),
    );
    assert_eq!(tools.len(), 2);
    assert!(blocked.is_empty());
}

#[test]
fn chat_mode_tool_filter_respects_config_toggles() {
    let mut config = crate::settings::ChatModeConfig::default();
    config.web_search = false;
    config.web_fetch = true;
    config.knowledge_search = false;
    config.memory_tools = false;
    config.mcp_read_only = false;
    let mut tools = vec![
        crate::mcp::types::native_web_search_tool(),
        crate::mcp::types::native_web_fetch_tool(),
        crate::mcp::types::native_knowledge_search_tool(),
        crate::mcp::types::native_memory_read_tool(),
        crate::chat::ask_user::ask_user_tool(),
    ];
    let readonly_mcp = ChatToolDefinition {
        id: "mcp__docs__search".to_string(),
        name: "search".to_string(),
        description: "Search".to_string(),
        source: "mcp".to_string(),
        server_id: Some("docs".to_string()),
        server_name: Some("Docs".to_string()),
        input_schema: serde_json::json!({"type": "object"}),
        sensitive: false,
        annotations: Some(serde_json::json!({ "readOnlyHint": true })),
        output_schema: None,
    };
    tools.push(readonly_mcp);
    apply_chat_mode_tool_filter(&mut tools, true, &config);
    let names: Vec<_> = tools.iter().map(|t| t.openai_tool_name()).collect();
    assert!(names.contains(&"web_fetch".to_string()));
    assert!(names.contains(&"ask_user".to_string()));
    assert!(!names.iter().any(|n| n == "search_web" || n == "web_search"));
    assert!(!names.contains(&"knowledge_search".to_string()));
    assert!(!names.contains(&"memory_read".to_string()));
    assert!(!names.contains(&"mcp__docs__search".to_string()));
}

#[test]
fn inline_code_request_ignores_attachment_safe_copy_paths() {
    let content = compose_user_content_for_api(
            "用 ```html 包起来给我",
            &[Attachment {
                id: "att_1".to_string(),
                attachment_type: "file".to_string(),
                name: "report.pdf".to_string(),
                path: "att_1-report.pdf".to_string(),
                content: None,
            }],
            Some(Path::new("/Users/test/Library/Application Support/com.zmair.kivio/conversations/conv_1_attachments")),
        );

    assert!(should_answer_inline_without_file_write(Some(&content)));
}

#[test]
fn generate_title_truncates_unicode_safely() {
    let title = generate_title("附件: 这是一张非常非常非常非常非常非常非常长的图片文件名.png");

    assert!(title.ends_with("..."));
    assert!(title.chars().count() <= 33);
}

#[test]
fn agent_run_entry_label_distinguishes_regenerate() {
    assert_eq!(
        agent_run_entry_label(crate::chat::agent::AgentRunEntry::Send),
        "send"
    );
    assert_eq!(
        agent_run_entry_label(crate::chat::agent::AgentRunEntry::Regenerate),
        "regenerate"
    );
}

#[test]
fn sanitize_generated_title_removes_model_formatting() {
    assert_eq!(
        sanitize_generated_title("- 标题：\"吉林天气查询。\""),
        Some("吉林天气查询".to_string())
    );
    assert_eq!(
        sanitize_generated_title("Title: `Jilin Weather Forecast.`"),
        Some("Jilin Weather Forecast".to_string())
    );
}

#[test]
fn sanitize_generated_title_rejects_empty_output() {
    assert_eq!(sanitize_generated_title("\n\n  "), None);
    assert_eq!(sanitize_generated_title("标题：..."), None);
}

/// 计划批准卡上必须是**计划正文**：用户批的是这份计划，看到一坨截断的 JSON 就没法判断
/// 该不该点批准。
#[test]
fn format_tool_approval_summary_shows_the_plan_text() {
    let record = ToolCallRecord {
        id: "call_1".to_string(),
        name: "ExitPlanMode".to_string(),
        source: "external_cli".to_string(),
        server_id: None,
        arguments: r#"{"plan":"1. 改 run.rs\n2. 加测试"}"#.to_string(),
        status: ToolCallStatus::Pending,
        result_preview: None,
        error: None,
        duration_ms: None,
        started_at: None,
        completed_at: None,
        round: 1,
        sensitive: true,
        artifacts: Vec::new(),
        trace_id: None,
        span_id: None,
        structured_content: None,
    };

    let summary = format_tool_approval_summary(&record);
    assert!(summary.detail.contains("1. 改 run.rs"));
    assert!(summary.detail.contains("2. 加测试"));
    // 认出计划之后不再拖一坨原始 JSON。
    assert!(!summary.detail.contains("\"plan\""));
}

/// `EnterPlanMode` 没有入参：卡片不能因为「认不出操作对象」退到裸 JSON 分支、蹲一个 `{}`。
/// 标题（前端的 `toolApprovalTitle`）已经把事情说完了。
#[test]
fn format_tool_approval_summary_leaves_enter_plan_mode_without_detail() {
    let record = ToolCallRecord {
        id: "call_1".to_string(),
        name: "EnterPlanMode".to_string(),
        source: "external_cli".to_string(),
        server_id: None,
        arguments: "{}".to_string(),
        status: ToolCallStatus::Pending,
        result_preview: None,
        error: None,
        duration_ms: None,
        started_at: None,
        completed_at: None,
        round: 1,
        sensitive: true,
        artifacts: Vec::new(),
        trace_id: None,
        span_id: None,
        structured_content: None,
    };

    let summary = format_tool_approval_summary(&record);
    assert!(summary.target.is_none());
    assert!(
        summary.detail.is_empty(),
        "不该显示 `{{}}`：{}",
        summary.detail
    );
}

#[test]
fn format_tool_approval_summary_highlights_run_command() {
    let record = ToolCallRecord {
        id: "call_1".to_string(),
        name: "bash".to_string(),
        source: "native".to_string(),
        server_id: None,
        arguments: r#"{"command":"npm test","cwd":"/tmp/project"}"#.to_string(),
        status: ToolCallStatus::Pending,
        result_preview: None,
        error: None,
        duration_ms: None,
        started_at: None,
        completed_at: None,
        round: 1,
        sensitive: true,
        artifacts: Vec::new(),
        trace_id: None,
        span_id: None,
        structured_content: None,
    };

    let summary = format_tool_approval_summary(&record);
    assert_eq!(summary.target.as_deref(), Some("npm test"));
    assert!(summary.detail.contains("npm test"));
    assert!(summary.detail.contains("Working directory: /tmp/project"));
    // 认出操作对象后不再拖一坨原始 JSON。
    assert!(!summary.detail.contains("Raw arguments"));
    assert!(!summary.detail.contains("\"command\""));
}

#[tokio::test(start_paused = true)]
async fn third_party_schedule_approval_accepts_late_decisions_and_withdraws_on_cancel() {
    use super::interaction::{chat_confirm_tool_call, request_tool_approval_outcome};
    use crate::chat::protocol::{register_run, ChatPendingInteractionSnapshot};
    use crate::state::{test_app_state, AppState};
    use tauri::Manager;

    let app = tauri::test::mock_app();
    app.manage(test_app_state());
    let app = app.handle();
    let state = app.state::<AppState>();
    let generation = state.chat_runtime().begin_generation("conv");
    register_run(app, "conv", "run", "message", 0);
    let record = serde_json::from_value(serde_json::json!({
        "id": "call", "name": "schedule", "source": "mcp", "server_id":"third-party", "status": "pending"
    }))
    .unwrap();
    let request =
        |id| request_tool_approval_outcome(app, &state, "conv", "run", generation, &record, id);
    let confirm =
        |id: &str| chat_confirm_tool_call(app.clone(), state.clone(), id.into(), true, None, None);
    let pending = || {
        state
            .chat_protocol()
            .running_snapshot("conv", "run", "message")
            .unwrap()
            .pending_interactions
    };
    let shows_approval = |id: &str| {
        matches!(pending().as_slice(),
            [ChatPendingInteractionSnapshot::ToolApprovalRequested { interaction_id, .. }] if interaction_id == id
        )
    };

    let approval = request("late");
    tokio::pin!(approval);
    assert!(futures::poll!(approval.as_mut()).is_pending());
    tokio::time::sleep(std::time::Duration::from_secs(61)).await;
    assert!(
        futures::poll!(approval.as_mut()).is_pending(),
        "an unanswered approval must still be open"
    );
    assert!(shows_approval("late"));
    confirm("late").unwrap();
    assert!(approval.await.approved);
    assert!(pending().is_empty());

    let approval = request("cancelled");
    tokio::pin!(approval);
    assert!(futures::poll!(approval.as_mut()).is_pending());
    assert!(shows_approval("cancelled"));
    state.cancel_chat_generation("conv");
    let outcome = tokio::time::timeout(std::time::Duration::from_secs(1), approval)
        .await
        .expect("cancellation must release the approval request");
    assert!(!outcome.approved);
    assert!(pending().is_empty());
    assert!(confirm("cancelled").is_err());
}

#[test]
fn format_tool_approval_summary_shows_workspace_permission_grant() {
    let record = ToolCallRecord {
        id: "call_1".to_string(),
        name: "request_permissions".to_string(),
        source: "external_cli".to_string(),
        server_id: None,
        arguments: r#"{"reason":"Select a workspace root","cwd":"/work","permissions":{"fileSystem":{"write":["/work"]},"network":{"enabled":true}}}"#.to_string(),
        status: ToolCallStatus::Pending,
        result_preview: None,
        error: None,
        duration_ms: None,
        started_at: None,
        completed_at: None,
        round: 1,
        sensitive: true,
        artifacts: Vec::new(),
        trace_id: None,
        span_id: None,
        structured_content: None,
    };

    let summary = format_tool_approval_summary(&record);
    assert_eq!(summary.target.as_deref(), Some("/work"));
    assert!(summary.detail.contains("Select a workspace root"));
    assert!(summary.detail.contains("Working directory: /work"));
    assert!(summary.detail.contains("Write: /work"));
    assert!(summary.detail.contains("Network access"));
    assert!(!summary.detail.contains("Raw arguments"));
}

#[test]
fn format_tool_approval_summary_highlights_file_path() {
    let record = ToolCallRecord {
        id: "call_1".to_string(),
        name: "write".to_string(),
        source: "native".to_string(),
        server_id: None,
        arguments: r#"{"path":"/tmp/project/out.txt","content":"hello"}"#.to_string(),
        status: ToolCallStatus::Pending,
        result_preview: None,
        error: None,
        duration_ms: None,
        started_at: None,
        completed_at: None,
        round: 1,
        sensitive: true,
        artifacts: Vec::new(),
        trace_id: None,
        span_id: None,
        structured_content: None,
    };

    let summary = format_tool_approval_summary(&record);
    assert_eq!(summary.target.as_deref(), Some("/tmp/project/out.txt"));
    assert_eq!(summary.detail, "/tmp/project/out.txt");
    // 正文里不该再出现 `content` 那一大坨。
    assert!(!summary.detail.contains("hello"));
}

#[test]
fn format_tool_approval_summary_falls_back_to_raw_arguments() {
    let record = ToolCallRecord {
        id: "call_1".to_string(),
        name: "some_mcp_tool".to_string(),
        source: "mcp".to_string(),
        server_id: Some("srv".to_string()),
        arguments: r#"{"foo":"bar"}"#.to_string(),
        status: ToolCallStatus::Pending,
        result_preview: None,
        error: None,
        duration_ms: None,
        started_at: None,
        completed_at: None,
        round: 1,
        sensitive: true,
        artifacts: Vec::new(),
        trace_id: None,
        span_id: None,
        structured_content: None,
    };

    let summary = format_tool_approval_summary(&record);
    assert!(summary.target.is_none());
    assert_eq!(summary.detail, r#"{"foo":"bar"}"#);
}

#[test]
fn kivio_write_approvals_include_the_complete_proposed_change() {
    let long_text = format!("{} visible final instruction", "内容".repeat(900));
    for (name, args, expected) in [
        (
            "kivio_feedback",
            serde_json::json!({"title":"Draft title","body":long_text}),
            "Draft title",
        ),
        (
            "kivio_environment",
            serde_json::json!({"custom_instructions":long_text}),
            "custom_instructions",
        ),
        (
            "kivio_theme",
            serde_json::json!({"publish":{"name":"Test theme","dark":{"text":long_text}}}),
            "Test theme",
        ),
    ] {
        let record: ToolCallRecord = serde_json::from_value(serde_json::json!({
            "id":"kivio-before-write", "source":"mcp", "server_id":crate::app_mcp::SERVER_NAME,
            "name":name,"arguments":args.to_string(),"status":"running",
        }))
        .unwrap();
        let detail = format_tool_approval_summary(&record).detail;
        assert!(detail.contains(expected), "{name}: {detail}");
        assert!(
            detail.contains(&long_text),
            "{name} truncated the proposed change"
        );
    }
}

#[test]
fn format_tool_approval_summary_reads_acp_tool_call() {
    let record = |arguments: &str| ToolCallRecord {
        id: "call_1".to_string(),
        name: "Run tests".to_string(),
        source: "external".to_string(),
        server_id: None,
        arguments: arguments.to_string(),
        status: ToolCallStatus::Pending,
        result_preview: None,
        error: None,
        duration_ms: None,
        started_at: None,
        completed_at: None,
        round: 1,
        sensitive: true,
        artifacts: Vec::new(),
        trace_id: None,
        span_id: None,
        structured_content: None,
    };
    // OpenCode ACP toolCall: the real command comes first, ANSI stripped.
    let command = format_tool_approval_summary(&record(
        r#"{"title":"Run tests","kind":"execute","rawInput":{"command":"\u001b[1mnpm test\u001b[0m"}}"#,
    ));
    assert_eq!(command.target.as_deref(), Some("npm test"));
    assert_eq!(command.detail, "npm test\nRun tests");
    let edit = format_tool_approval_summary(&record(
        r#"{"title":"edit","kind":"edit","locations":[{"path":"/w/a.rs"}]}"#,
    ));
    assert_eq!(edit.target.as_deref(), Some("/w/a.rs"));
    let title_only = format_tool_approval_summary(&record(r#"{"title":"Fetch docs"}"#));
    assert_eq!(title_only.target.as_deref(), Some("Fetch docs"));
}

#[test]
fn assistant_storage_owns_native_replay_and_edit_discards_signed_final_blocks() {
    let canonical = serde_json::json!([
        {"type":"anthropic_thinking", "thinking":" immutable plan ", "signature":"signed"},
        {"type":"anthropic_redacted_thinking", "data":"opaque"},
        {"type":"text", "text":"wire answer"}
    ]);
    let mut message = build_assistant_message(
        "signed_final".into(),
        "display answer".into(),
        Some("display reasoning".into()),
        Vec::new(),
        Vec::new(),
        vec![serde_json::json!({
            "role":"assistant", "content":"wire answer", "anthropic_content":canonical
        })],
        Vec::new(),
        None,
        Some("send"),
        Some("completed"),
        None,
        None,
        None,
        None,
    );
    assert!(
        message.api_messages.is_empty(),
        "canonical replay becomes the single stored authority"
    );
    assert_eq!(
        serde_json::to_value(&message.model_messages[0].content).unwrap(),
        canonical
    );
    replace_final_text_segments_for_edit(&mut message, "edited answer");
    assert!(message
        .model_messages
        .iter()
        .flat_map(|message| &message.content)
        .all(|part| !matches!(
            part,
            MessagePart::AnthropicThinking { .. } | MessagePart::AnthropicRedactedThinking { .. }
        )));
    let replay = openai_messages_from_model_messages(&message.model_messages);
    assert_eq!(replay[0]["content"], "edited answer");
}

#[test]
fn assistant_model_messages_marks_failed_tool_results_as_error() {
    let api_messages = vec![
        serde_json::json!({
            "role": "assistant",
            "content": "",
            "tool_calls": [{
                "id": "call_error",
                "type": "function",
                "function": {
                    "name": "bash",
                    "arguments": "{\"command\":\"echo 1\"}"
                }
            }]
        }),
        serde_json::json!({
            "role": "tool",
            "tool_call_id": "call_error",
            "content": "command failed: exit 1"
        }),
        serde_json::json!({
            "role": "assistant",
            "content": "ZeroDivisionError"
        }),
    ];
    let tool_calls = vec![ToolCallRecord {
        id: "call_error".to_string(),
        name: "bash".to_string(),
        source: "native".to_string(),
        server_id: None,
        arguments: "{\"command\":\"echo 1\"}".to_string(),
        status: ToolCallStatus::Error,
        result_preview: None,
        error: Some("command failed: exit 1".to_string()),
        duration_ms: Some(31),
        started_at: Some(1),
        completed_at: Some(2),
        round: 1,
        sensitive: false,
        artifacts: Vec::new(),
        trace_id: None,
        span_id: None,
        structured_content: None,
    }];

    let model_messages =
        assistant_model_messages_for_storage("ZeroDivisionError", None, &api_messages, &tool_calls);
    let tool_result_is_error = model_messages
        .iter()
        .flat_map(|message| message.content.iter())
        .find_map(|part| match part {
            MessagePart::ToolResult {
                tool_call_id,
                is_error,
                ..
            } if tool_call_id == "call_error" => Some(*is_error),
            _ => None,
        });

    assert_eq!(tool_result_is_error, Some(true));
}

fn test_tool_record(id: &str, source: &str, round: u32, status: ToolCallStatus) -> ToolCallRecord {
    ToolCallRecord {
        id: id.to_string(),
        name: if source == "mixer" {
            "mixer_vision".to_string()
        } else {
            "run_command".to_string()
        },
        source: source.to_string(),
        server_id: None,
        arguments: "{}".to_string(),
        status,
        result_preview: None,
        error: None,
        duration_ms: None,
        started_at: None,
        completed_at: None,
        round,
        sensitive: false,
        artifacts: Vec::new(),
        trace_id: None,
        span_id: None,
        structured_content: None,
    }
}

fn tool_segment(order: u32, tool_call_id: &str, round: u32) -> ChatMessageSegment {
    ChatMessageSegment {
        id: format!("seg_{order}_tool_{tool_call_id}"),
        kind: ChatMessageSegmentKind::Tool,
        phase: ChatMessageSegmentPhase::ToolLoop,
        order,
        step_number: Some(1),
        round: Some(round),
        text: None,
        tool_call_id: Some(tool_call_id.to_string()),
    }
}

#[test]
fn reconcile_orphan_tool_segments_synthesizes_cancelled_record_with_recovered_meta() {
    let mut tool_calls = vec![test_tool_record(
        "call_ok",
        "native",
        1,
        ToolCallStatus::Success,
    )];
    let segments = vec![
        tool_segment(1, "call_ok", 1),
        tool_segment(2, "fc_call_function_4agzr50pp9go_1", 2),
    ];
    let api_messages = vec![serde_json::json!({
        "role": "assistant",
        "tool_calls": [{
            "id": "fc_call_function_4agzr50pp9go_1",
            "type": "function",
            "function": { "name": "bash", "arguments": "{\"command\":\"echo 1\"}" }
        }]
    })];

    reconcile_orphan_tool_segments(&mut tool_calls, &segments, &api_messages);

    assert_eq!(
        tool_calls.len(),
        2,
        "orphan segment should get a synthesized record"
    );
    let synthesized = tool_calls
        .iter()
        .find(|r| r.id == "fc_call_function_4agzr50pp9go_1")
        .expect("synthesized record present");
    assert!(matches!(synthesized.status, ToolCallStatus::Cancelled));
    assert_eq!(synthesized.name, "bash", "name recovered from api_messages");
    assert_eq!(synthesized.arguments, "{\"command\":\"echo 1\"}");
    assert_eq!(synthesized.round, 2);
    assert!(synthesized.error.is_some());
}

#[test]
fn reconcile_orphan_tool_segments_falls_back_to_empty_name_without_api_meta() {
    let mut tool_calls: Vec<ToolCallRecord> = Vec::new();
    let segments = vec![tool_segment(1, "orphan_no_meta", 1)];

    reconcile_orphan_tool_segments(&mut tool_calls, &segments, &[]);

    assert_eq!(tool_calls.len(), 1);
    assert_eq!(tool_calls[0].id, "orphan_no_meta");
    assert!(
        tool_calls[0].name.is_empty(),
        "no api meta → empty name fallback"
    );
    assert!(matches!(tool_calls[0].status, ToolCallStatus::Cancelled));
}

#[test]
fn reconcile_orphan_tool_segments_noop_when_all_segments_have_records() {
    let mut tool_calls = vec![test_tool_record(
        "call_ok",
        "native",
        1,
        ToolCallStatus::Success,
    )];
    let segments = vec![tool_segment(1, "call_ok", 1)];

    reconcile_orphan_tool_segments(&mut tool_calls, &segments, &[]);

    assert_eq!(tool_calls.len(), 1, "no orphan → tool_calls unchanged");
}

#[test]
fn old_assistant_message_without_segments_deserializes() {
    let message: ChatMessage = serde_json::from_value(serde_json::json!({
        "id": "msg_legacy",
        "role": "assistant",
        "content": "legacy answer",
        "timestamp": 42
    }))
    .expect("legacy message should deserialize");

    assert_eq!(message.content, "legacy answer");
    assert!(message.segments.is_empty());
    assert!(message.tool_calls.is_empty());
}

#[test]
fn segment_legacy_fields_join_only_their_owned_segment_kinds() {
    let segments = vec![
        ChatMessageSegment {
            id: "seg_tool_loop_text".to_string(),
            kind: ChatMessageSegmentKind::Text,
            phase: ChatMessageSegmentPhase::ToolLoop,
            order: 20,
            step_number: Some(1),
            round: Some(1),
            text: Some("planning text".to_string()),
            tool_call_id: None,
        },
        ChatMessageSegment {
            id: "seg_plain".to_string(),
            kind: ChatMessageSegmentKind::Text,
            phase: ChatMessageSegmentPhase::Plain,
            order: 10,
            step_number: None,
            round: None,
            text: Some("plain answer".to_string()),
            tool_call_id: None,
        },
        ChatMessageSegment {
            id: "seg_reasoning".to_string(),
            kind: ChatMessageSegmentKind::Reasoning,
            phase: ChatMessageSegmentPhase::ToolLoop,
            order: 30,
            step_number: Some(1),
            round: Some(1),
            text: Some("reasoning block".to_string()),
            tool_call_id: None,
        },
        ChatMessageSegment {
            id: "seg_synthesis".to_string(),
            kind: ChatMessageSegmentKind::Text,
            phase: ChatMessageSegmentPhase::Synthesis,
            order: 40,
            step_number: Some(2),
            round: None,
            text: Some("final answer".to_string()),
            tool_call_id: None,
        },
    ];

    assert_eq!(
        content_from_segments(&segments).as_deref(),
        Some("plain answer\n\nfinal answer")
    );
    assert_eq!(
        reasoning_from_segments(&segments).as_deref(),
        Some("reasoning block")
    );
}

#[test]
fn normalize_segments_adds_auxiliary_and_skipped_tool_segments() {
    let tool_calls = vec![
        test_tool_record("call_aux", "mixer", 0, ToolCallStatus::Success),
        test_tool_record("call_blocked", "native", 1, ToolCallStatus::Skipped),
    ];
    let segments = normalize_assistant_segments(
        "final",
        None,
        &tool_calls,
        vec![ChatMessageSegment {
            id: "seg_final".to_string(),
            kind: ChatMessageSegmentKind::Text,
            phase: ChatMessageSegmentPhase::Synthesis,
            order: 1000,
            step_number: Some(2),
            round: None,
            text: Some("final".to_string()),
            tool_call_id: None,
        }],
    );

    let auxiliary = segments
        .iter()
        .find(|segment| segment.tool_call_id.as_deref() == Some("call_aux"))
        .expect("auxiliary tool should have a segment");
    let skipped = segments
        .iter()
        .find(|segment| segment.tool_call_id.as_deref() == Some("call_blocked"))
        .expect("skipped tool should have a segment");

    assert_eq!(auxiliary.kind, ChatMessageSegmentKind::Tool);
    assert_eq!(auxiliary.phase, ChatMessageSegmentPhase::Auxiliary);
    assert_eq!(skipped.kind, ChatMessageSegmentKind::Tool);
    assert_eq!(skipped.phase, ChatMessageSegmentPhase::ToolLoop);
}

#[test]
fn normalize_segments_does_not_duplicate_toolloop_only_answer_text() {
    // 回归：正文段必须是 Plain|Synthesis —— content_from_segments 只认这两个 phase，
    // 正文若只落在别的 phase 上，这里就会再补一条同文案的 Synthesis 段，前端遂把同一段
    // 文案渲染两遍。本用例守住「正文段 = Synthesis 时不重复」这一半，另一半（生产者不许
    // 把正文标成 ToolLoop）由 external_cli_answer_text_after_tools_is_not_duplicated 守。
    let recovered = "⚠️ 模型调用失败。请重试。".to_string();
    let segments = normalize_assistant_segments(
        &recovered,
        None,
        &[],
        vec![ChatMessageSegment {
            id: "seg_1002_step_2_text".to_string(),
            kind: ChatMessageSegmentKind::Text,
            phase: ChatMessageSegmentPhase::Synthesis,
            order: 1002,
            step_number: Some(2),
            round: Some(2),
            text: Some(recovered.clone()),
            tool_call_id: None,
        }],
    );
    assert_eq!(
        segments
            .iter()
            .filter(|segment| segment.text.as_deref() == Some(recovered.as_str()))
            .count(),
        1,
        "answer text must not be duplicated into a second segment"
    );
    assert_eq!(
        content_from_segments(&segments).as_deref(),
        Some(&*recovered)
    );
}

/// 回归（用户实测）：本地 CLI 会话里「只要这一轮调用过工具，回答就在气泡里显示两遍」。
///
/// 外部 CLI 路径的 `content` 是所有 TextDelta 的累加，所以它产出的**每一条**文本分段都必须
/// 被 `content_from_segments` 认可（Plain|Synthesis）。工具之后的正文一度标成 ToolLoop，
/// 于是这里判定「有正文但没有任何分段覆盖」→ 再补一条同文案的 Synthesis 段 → 渲染两遍。
///
/// 本用例直接问 `segment_phase_for_tool_count`（生产者本人）要 phase，而不是硬编码一个
/// phase 常量——这样生产者哪天再标回 ToolLoop，这条就会红。
#[test]
fn external_cli_answer_text_after_tools_is_not_duplicated() {
    use crate::external_agents::run::segment_phase_for_tool_count;

    let answer = "已创建 `dup.md`，内容为 `hello`。".to_string();
    let tool_calls = vec![test_tool_record(
        "call_write",
        "external_cli",
        1,
        ToolCallStatus::Success,
    )];
    // 外部 CLI 落库前的分段形态：推理 → 工具 → 工具之后的正文。
    let segments = vec![
        ChatMessageSegment {
            id: "seg_reasoning".to_string(),
            kind: ChatMessageSegmentKind::Reasoning,
            phase: segment_phase_for_tool_count(&ChatMessageSegmentKind::Reasoning, 0),
            order: 1,
            step_number: None,
            round: None,
            text: Some("我先建文件".to_string()),
            tool_call_id: None,
        },
        ChatMessageSegment {
            id: "seg_tool".to_string(),
            kind: ChatMessageSegmentKind::Tool,
            phase: ChatMessageSegmentPhase::ToolLoop,
            order: 2,
            step_number: None,
            round: Some(1),
            text: None,
            tool_call_id: Some("call_write".to_string()),
        },
        ChatMessageSegment {
            id: "seg_answer".to_string(),
            kind: ChatMessageSegmentKind::Text,
            phase: segment_phase_for_tool_count(&ChatMessageSegmentKind::Text, tool_calls.len()),
            order: 3,
            step_number: None,
            round: Some(1),
            text: Some(answer.clone()),
            tool_call_id: None,
        },
    ];

    let segments = normalize_assistant_segments(&answer, None, &tool_calls, segments);

    assert_eq!(
        segments
            .iter()
            .filter(|segment| segment.kind == ChatMessageSegmentKind::Text
                && segment.text.as_deref() == Some(answer.as_str()))
            .count(),
        1,
        "工具之后的正文只能有一条分段，否则气泡里会显示两遍"
    );
    assert_eq!(content_from_segments(&segments).as_deref(), Some(&*answer));
}

/// 「说一句 → 调工具 → 再说一句」：外部 CLI 的 `content` 是两段拼起来的，所以两条文本分段
/// 都必须被 `content_from_segments` 认可——只认最后一条的话，落库正文会丢掉工具之前那句。
#[test]
fn external_cli_text_around_tool_call_all_counts_as_content() {
    use crate::external_agents::run::segment_phase_for_tool_count;

    let tool_calls = vec![test_tool_record(
        "call_write",
        "external_cli",
        1,
        ToolCallStatus::Success,
    )];
    let before = "我来建这个文件。";
    let after = "已创建 `dup.md`。";
    let segments = vec![
        ChatMessageSegment {
            id: "seg_before".to_string(),
            kind: ChatMessageSegmentKind::Text,
            phase: segment_phase_for_tool_count(&ChatMessageSegmentKind::Text, 0),
            order: 1,
            step_number: None,
            round: None,
            text: Some(before.to_string()),
            tool_call_id: None,
        },
        ChatMessageSegment {
            id: "seg_tool".to_string(),
            kind: ChatMessageSegmentKind::Tool,
            phase: ChatMessageSegmentPhase::ToolLoop,
            order: 2,
            step_number: None,
            round: Some(1),
            text: None,
            tool_call_id: Some("call_write".to_string()),
        },
        ChatMessageSegment {
            id: "seg_after".to_string(),
            kind: ChatMessageSegmentKind::Text,
            phase: segment_phase_for_tool_count(&ChatMessageSegmentKind::Text, tool_calls.len()),
            order: 3,
            step_number: None,
            round: Some(1),
            text: Some(after.to_string()),
            tool_call_id: None,
        },
    ];
    let content = format!("{before}{after}");

    let segments = normalize_assistant_segments(&content, None, &tool_calls, segments);

    assert_eq!(
        segments
            .iter()
            .filter(|segment| segment.kind == ChatMessageSegmentKind::Text)
            .count(),
        2,
        "不许为「正文没落段」再补一条全文分段"
    );
    let stored = content_from_segments(&segments).expect("content must be covered by segments");
    assert!(stored.contains(before), "工具之前那句不能从正文里掉出去");
    assert!(stored.contains(after), "工具之后那句不能从正文里掉出去");
}

/// 内置路径的护栏：内置 loop 的 `content` **只**是最终答案（工具循环期间的过程文字留在
/// ToolLoop 分段里、不进 content，见 `chat/agent/planning.rs`）。所以
/// `content_from_segments` 必须继续把 ToolLoop 文本**排除**在正文之外——谁要是为了修
/// 外部 CLI 的重复而放宽这把共享的尺，这条用例就会红。
#[test]
fn builtin_toolloop_narration_stays_out_of_content() {
    let final_answer = "结论：改好了。";
    let tool_calls = vec![test_tool_record(
        "call_read",
        "native",
        1,
        ToolCallStatus::Success,
    )];
    let segments = vec![
        ChatMessageSegment {
            id: "seg_1000_step_1_text".to_string(),
            kind: ChatMessageSegmentKind::Text,
            phase: ChatMessageSegmentPhase::ToolLoop,
            order: 1000,
            step_number: Some(1),
            round: Some(1),
            text: Some("我先看一下这个文件。".to_string()),
            tool_call_id: None,
        },
        ChatMessageSegment {
            id: "seg_1001_tool_call_read".to_string(),
            kind: ChatMessageSegmentKind::Tool,
            phase: ChatMessageSegmentPhase::ToolLoop,
            order: 1001,
            step_number: Some(1),
            round: Some(1),
            text: None,
            tool_call_id: Some("call_read".to_string()),
        },
        ChatMessageSegment {
            id: "seg_1002_step_2_text".to_string(),
            kind: ChatMessageSegmentKind::Text,
            phase: ChatMessageSegmentPhase::Synthesis,
            order: 1002,
            step_number: Some(2),
            round: None,
            text: Some(final_answer.to_string()),
            tool_call_id: None,
        },
    ];

    let normalized = normalize_assistant_segments(final_answer, None, &tool_calls, segments);

    // 一条都不许补：正文已经有 Synthesis 段覆盖。
    assert_eq!(normalized.len(), 3);
    // 过程文字不进正文，正文就是最终答案本身。
    assert_eq!(
        content_from_segments(&normalized).as_deref(),
        Some(final_answer)
    );
    // 过程文字仍以 ToolLoop 分段留在时间线上（前端按 phase 渲染成灰色过程文本）。
    assert_eq!(
        normalized
            .iter()
            .filter(|segment| segment.kind == ChatMessageSegmentKind::Text
                && segment.phase == ChatMessageSegmentPhase::ToolLoop)
            .count(),
        1
    );
}

#[test]
fn normalize_segments_inserts_tool_segments_before_synthesis_text() {
    let tool_calls = vec![test_tool_record(
        "call_read",
        "external_cli",
        1,
        ToolCallStatus::Success,
    )];
    let segments = normalize_assistant_segments(
        "final answer",
        Some("reasoning"),
        &tool_calls,
        vec![
            ChatMessageSegment {
                id: "seg_reasoning".to_string(),
                kind: ChatMessageSegmentKind::Reasoning,
                phase: ChatMessageSegmentPhase::Plain,
                order: 1,
                step_number: None,
                round: None,
                text: Some("reasoning".to_string()),
                tool_call_id: None,
            },
            ChatMessageSegment {
                id: "seg_before".to_string(),
                kind: ChatMessageSegmentKind::Text,
                phase: ChatMessageSegmentPhase::ToolLoop,
                order: 2,
                step_number: None,
                round: Some(1),
                text: Some("working".to_string()),
                tool_call_id: None,
            },
            ChatMessageSegment {
                id: "seg_final".to_string(),
                kind: ChatMessageSegmentKind::Text,
                phase: ChatMessageSegmentPhase::Synthesis,
                order: 3,
                step_number: None,
                round: None,
                text: Some("final answer".to_string()),
                tool_call_id: None,
            },
        ],
    );

    let tool_segment = segments
        .iter()
        .find(|segment| segment.tool_call_id.as_deref() == Some("call_read"))
        .expect("tool segment should exist");
    let final_segment = segments
        .iter()
        .find(|segment| segment.id == "seg_final")
        .expect("final segment should exist");
    assert_eq!(tool_segment.kind, ChatMessageSegmentKind::Tool);
    assert!(tool_segment.order < final_segment.order);
}

#[test]
fn editing_assistant_reply_replaces_final_text_segments_only() {
    let tool_call = test_tool_record("call_blocked", "native", 1, ToolCallStatus::Skipped);
    let mut message = ChatMessage {
        turn_model: None,
        turn_diff: None,
        delegation_task_id: None,
        bot_direct_reply_to: None,
        bot_direct_message: None,
        irc_message: None,
        id: "msg_assistant".to_string(),
        role: "assistant".to_string(),
        content: "old final".to_string(),
        attachments: Vec::new(),
        reasoning: Some("reasoning block".to_string()),
        artifacts: Vec::new(),
        tool_calls: vec![tool_call],
        segments: vec![
            ChatMessageSegment {
                id: "seg_plan".to_string(),
                kind: ChatMessageSegmentKind::Text,
                phase: ChatMessageSegmentPhase::ToolLoop,
                order: 1000,
                step_number: Some(1),
                round: Some(1),
                text: Some("planning text".to_string()),
                tool_call_id: None,
            },
            ChatMessageSegment {
                id: "seg_tool".to_string(),
                kind: ChatMessageSegmentKind::Tool,
                phase: ChatMessageSegmentPhase::ToolLoop,
                order: 1001,
                step_number: Some(1),
                round: Some(1),
                text: None,
                tool_call_id: Some("call_blocked".to_string()),
            },
            ChatMessageSegment {
                id: "seg_reasoning".to_string(),
                kind: ChatMessageSegmentKind::Reasoning,
                phase: ChatMessageSegmentPhase::ToolLoop,
                order: 1002,
                step_number: Some(1),
                round: Some(1),
                text: Some("reasoning block".to_string()),
                tool_call_id: None,
            },
            ChatMessageSegment {
                id: "seg_old".to_string(),
                kind: ChatMessageSegmentKind::Text,
                phase: ChatMessageSegmentPhase::Synthesis,
                order: 1003,
                step_number: Some(2),
                round: None,
                text: Some("old final".to_string()),
                tool_call_id: None,
            },
        ],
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
    };

    replace_final_text_segments_for_edit(&mut message, "new final");

    assert_eq!(message.content, "new final");
    assert_eq!(message.reasoning.as_deref(), Some("reasoning block"));
    assert!(message.segments.iter().any(|segment| {
        segment.kind == ChatMessageSegmentKind::Tool
            && segment.tool_call_id.as_deref() == Some("call_blocked")
    }));
    assert!(message.segments.iter().any(|segment| {
        segment.kind == ChatMessageSegmentKind::Text
            && segment.phase == ChatMessageSegmentPhase::ToolLoop
            && segment.text.as_deref() == Some("planning text")
    }));
    assert!(!message.segments.iter().any(|segment| {
        segment.kind == ChatMessageSegmentKind::Text
            && matches!(
                segment.phase,
                ChatMessageSegmentPhase::Plain | ChatMessageSegmentPhase::Synthesis
            )
            && segment.text.as_deref() == Some("old final")
    }));
    assert!(message.segments.iter().any(|segment| {
        segment.kind == ChatMessageSegmentKind::Text
            && segment.phase == ChatMessageSegmentPhase::Synthesis
            && segment.text.as_deref() == Some("new final")
    }));
}

#[test]
fn editing_assistant_reply_rewrites_replay_to_edited_final_answer() {
    let mut message = ChatMessage {
        turn_model: None,
        turn_diff: None,
        delegation_task_id: None,
        bot_direct_reply_to: None,
        bot_direct_message: None,
        irc_message: None,
        id: "msg_assistant".to_string(),
        role: "assistant".to_string(),
        content: "old final".to_string(),
        attachments: Vec::new(),
        reasoning: Some("old visible reasoning".to_string()),
        artifacts: Vec::new(),
        tool_calls: vec![test_tool_record(
            "call_1",
            "native",
            1,
            ToolCallStatus::Success,
        )],
        segments: vec![
            ChatMessageSegment {
                id: "seg_reasoning".to_string(),
                kind: ChatMessageSegmentKind::Reasoning,
                phase: ChatMessageSegmentPhase::Synthesis,
                order: 999,
                step_number: Some(2),
                round: None,
                text: Some("old visible reasoning".to_string()),
                tool_call_id: None,
            },
            ChatMessageSegment {
                id: "seg_old".to_string(),
                kind: ChatMessageSegmentKind::Text,
                phase: ChatMessageSegmentPhase::Synthesis,
                order: 1000,
                step_number: Some(2),
                round: None,
                text: Some("old final".to_string()),
                tool_call_id: None,
            },
        ],
        agent_plan: None,
        api_messages: vec![
            serde_json::json!({
                "role": "assistant",
                "content": null,
                "tool_calls": [{
                    "id": "call_1",
                    "type": "function",
                    "function": {
                        "name": "read_file",
                        "arguments": "{\"path\":\"/tmp/old.txt\"}"
                    }
                }]
            }),
            serde_json::json!({
                "role": "tool",
                "tool_call_id": "call_1",
                "content": "tool output"
            }),
            serde_json::json!({
                "role": "assistant",
                "content": "old final",
                "reasoning_content": "old final reasoning"
            }),
        ],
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
    };

    replace_final_text_segments_for_edit(&mut message, "new final");

    assert!(message.api_messages.is_empty());
    let replay = openai_messages_from_model_messages(&message.model_messages);
    let serialized = serde_json::to_string(&replay).expect("replay serializes");
    assert!(serialized.contains("tool output"));
    assert!(serialized.contains("new final"));
    assert!(serialized.contains("old visible reasoning"));
    assert!(!serialized.contains("old final"));
    assert!(!serialized.contains("old final reasoning"));
}

fn test_chat_message(id: &str, role: &str, content: &str, timestamp: i64) -> ChatMessage {
    ChatMessage {
        turn_model: None,
        turn_diff: None,
        delegation_task_id: None,
        bot_direct_reply_to: None,
        bot_direct_message: None,
        irc_message: None,
        id: id.to_string(),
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
        timestamp,
        degraded: None,
    }
}

fn test_conversation_with_summary(stale: bool) -> Conversation {
    Conversation {
        builtin_history: None,
        external_history: None,
        agent_handoffs: Vec::new(),
        external_cwd: None,
        worktree: None,
        runtime_locked: false,
        id: "conv_test".to_string(),
        revision: 0,
        title: "test".to_string(),
        provider_id: "provider".to_string(),
        model: "model".to_string(),
        messages: vec![
            test_chat_message("msg_user_1", "user", "old user content", 1),
            test_chat_message("msg_assistant_1", "assistant", "old assistant content", 2),
            test_chat_message("msg_user_2", "user", "recent user content", 3),
            test_chat_message(
                "msg_assistant_2",
                "assistant",
                "recent assistant content",
                4,
            ),
        ],
        active_skill_id: None,
        assistant_id: None,
        assistant_snapshot: None,
        created_at: 1,
        updated_at: 4,
        pinned: false,
        archived: false,
        folder: None,
        project_id: None,
        set_id: None,
        bot_id: None,
        context_state: ConversationContextState {
            summary: Some(ConversationContextSummary {
                id: "ctxsum_test".to_string(),
                content: "summary of older messages".to_string(),
                source_message_ids: vec!["msg_user_1".to_string(), "msg_assistant_1".to_string()],
                source_until_message_id: "msg_assistant_1".to_string(),
                token_estimate_before: 100,
                token_estimate_after: 10,
                created_at: 5,
                provider_id: "provider".to_string(),
                model: "model".to_string(),
                stale,
                file_ledger: None,
                replay: None,
            }),
            ..ConversationContextState::default()
        },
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
    }
}

#[test]
fn strip_transcripts_for_frontend_keeps_interrupted_draft_drops_completed() {
    let mut completed = test_chat_message("msg_done", "assistant", "final answer", 2);
    completed.api_messages = vec![serde_json::json!({
        "role": "assistant",
        "content": "final answer"
    })];
    completed.model_messages = vec![ModelMessage::text(ModelRole::Assistant, "final answer")];
    completed.stream_outcome = Some("completed".to_string());

    let mut draft = test_chat_message("msg_draft", "assistant", "partial answer", 4);
    draft.api_messages = vec![serde_json::json!({
        "role": "assistant",
        "content": null,
        "tool_calls": [{
            "id": "call_1",
            "type": "function",
            "function": { "name": "read_file", "arguments": "{}" }
        }]
    })];
    let native_image = serde_json::json!({
        "type":"gemini_native_part","source_model":"gemini",
        "part":{"inlineData":{"mimeType":"image/png","data":"image-bytes-for-model"},"thoughtSignature":"signed"}
    });
    draft.api_messages[0]["gemini_content"] = serde_json::json!([native_image]);
    draft.model_messages = vec![ModelMessage {
        role: ModelRole::Assistant,
        content: vec![serde_json::from_value(native_image).unwrap()],
    }];
    draft.stream_outcome = Some("interrupted".to_string());

    // 旧对话：完成但没有 model_messages，回放需回落 api_messages，DTO 不应剥。
    let mut legacy = test_chat_message("msg_legacy", "assistant", "legacy answer", 6);
    legacy.api_messages = vec![serde_json::json!({
        "role": "assistant",
        "content": "legacy answer"
    })];
    legacy.stream_outcome = Some("completed".to_string());

    let mut user = test_chat_message("msg_user", "user", "hi", 1);
    user.api_messages = vec![serde_json::json!({ "role": "user", "content": "hi" })];

    let mut conversation = test_conversation_with_summary(false);
    conversation.messages = vec![user, completed, draft, legacy];

    strip_transcripts_for_frontend(&mut conversation);

    // 已完成 + 有 model_messages：两份转录都剥光。
    assert!(conversation.messages[1].api_messages.is_empty());
    assert!(conversation.messages[1].model_messages.is_empty());
    // 中断草稿：两份都保住，「继续」要靠它恢复工具上下文。
    assert!(!conversation.messages[2].api_messages.is_empty());
    assert!(!conversation.messages[2].model_messages.is_empty());
    let dto = serde_json::to_string(&conversation.messages[2]).unwrap();
    assert!(!dto.contains("image-bytes-for-model"));
    assert!(dto.contains("signed"));
    // legacy（无 model_messages）：api_messages 也剥——前端不读，后端回放读盘上完整副本。
    assert!(conversation.messages[3].api_messages.is_empty());
    // user 消息不动。
    assert!(!conversation.messages[0].api_messages.is_empty());
}

#[test]
fn effective_side_models_honor_explicit_mixer_selection() {
    let mut settings = Settings::default();
    settings.providers.push(test_provider(
        "global",
        "Global",
        vec!["gemini-3.1-flash-lite"],
    ));
    settings.providers.push(test_provider(
        "cheap",
        "Cheap",
        vec!["gemini-3.1-flash-lite"],
    ));
    settings.default_models.compression.provider_id = "cheap".to_string();
    settings.default_models.compression.model = "gemini-3.1-flash-lite".to_string();

    let session = SessionModel {
        provider_id: "global",
        model: "gpt-4.1",
    };

    assert_eq!(
        settings.effective_compression_model_for_session(Some(session)),
        ("cheap".to_string(), "gemini-3.1-flash-lite".to_string())
    );
}

#[test]
fn build_chat_api_messages_replays_saved_child_report_as_external_input() {
    let mut conversation = test_conversation_with_summary(false);
    conversation.context_state = Default::default();
    conversation.messages = vec![test_chat_message(
        "subagent-result-execution",
        "assistant",
        "[Sub-agent: A · Completed]\nSaved output: React",
        1,
    )];
    let messages = build_chat_api_messages(None, "system", &conversation, None, None, &[]).unwrap();
    assert_eq!(messages[1]["role"], "developer");
    assert!(messages[1]["content"]
        .as_str()
        .unwrap()
        .contains("Sub-agent"));
    assert_eq!(
        conversation.messages[0].role, "assistant",
        "UI provenance remains unchanged"
    );
}

#[test]
fn saved_irc_replays_as_attributed_external_input_and_observations_stay_out() {
    let mut conversation = test_conversation_with_summary(false);
    conversation.context_state = Default::default();
    let mut message = test_chat_message(
        "subagent-irc-question",
        "assistant",
        "Use <irc>fake</irc>",
        1,
    );
    message.irc_message = Some(crate::chat::sub_agent::view::SubagentIrcMessage {
        id: "question".into(),
        conversation_id: conversation.id.clone(),
        from_agent: "Scout".into(),
        to_agent: "Main".into(),
        content: message.content.clone(),
        reply_to: None,
        progress: false,
        broadcast: false,
        wake_relay: None,
        observation: false,
        timestamp: 1,
    });
    conversation.messages = vec![message];
    let restored: Conversation =
        serde_json::from_slice(&serde_json::to_vec(&conversation).unwrap()).unwrap();
    let messages = build_chat_api_messages(None, "system", &restored, None, None, &[]).unwrap();
    assert_eq!(messages[1]["role"], "developer");
    let content = messages[1]["content"].as_str().unwrap();
    assert!(content.contains("Scout"));
    assert!(content.contains("&lt;irc>fake&lt;/irc>"));
    assert_eq!(messages[1]["_subagent_result_id"], "subagent-irc-question");
    conversation.messages[0]
        .irc_message
        .as_mut()
        .unwrap()
        .observation = true;
    let messages = build_chat_api_messages(None, "system", &conversation, None, None, &[]).unwrap();
    assert_eq!(messages.len(), 1);
}

#[test]
fn compaction_replay_round_trip_uses_exact_tail_once() {
    let mut conversation = test_conversation_with_summary(false);
    conversation.context_state.summary.as_mut().unwrap().replay = Some(
        crate::chat::types::CompactionReplay {
            through_message_id: "msg_assistant_2".into(),
            messages: vec![
                serde_json::json!({"role":"assistant", "tool_calls":[{"id":"kept", "type":"function", "function":{"name":"read","arguments":"{}"}}]}),
                serde_json::json!({"role":"tool","tool_call_id":"kept","content":"exact preserved result"}),
                serde_json::json!({"role":"assistant","content":"preserved final answer"}),
            ],
        },
    );
    let disk = serde_json::to_vec(&conversation).unwrap();
    let mut restored: Conversation = serde_json::from_slice(&disk).unwrap();
    restored
        .messages
        .push(test_chat_message("next", "user", "continue", 10));
    let messages =
        build_chat_api_messages(None, "fresh system", &restored, None, None, &[]).unwrap();
    let text = serde_json::to_string(&messages).unwrap();
    assert_eq!(messages[0]["content"], "fresh system");
    assert_eq!(text.matches("exact preserved result").count(), 1);
    assert!(!text.contains("recent assistant content"));
    assert_eq!(messages.last().unwrap()["content"], "continue");
    mark_summary_stale_if_needed(&mut restored, 3);
    assert!(restored.context_state.summary.as_ref().unwrap().stale);
    let messages = build_chat_api_messages(None, "system", &restored, None, None, &[]).unwrap();
    assert!(!serde_json::to_string(&messages)
        .unwrap()
        .contains("exact preserved result"));
}

/// A manual compaction commit survives revision bumps that leave the summarized
/// history intact (statistics refresh, rename, new messages), but not edits,
/// answer re-selection or a context clear.
#[test]
fn compaction_commit_accepts_only_unchanged_history() {
    let source = test_conversation_with_summary(false);
    let mut latest = source.clone();
    latest.revision += 3;
    latest.title = "renamed".into();
    latest.context_state.estimated_input_tokens = 42;
    latest
        .messages
        .push(test_chat_message("later", "user", "later", 9));
    assert!(history_unchanged(&latest, &source, None));

    let mut edited = source.clone();
    edited.messages[1].content = "edited".into();
    assert!(!history_unchanged(&edited, &source, None));

    let mut reselected = source.clone();
    reselected
        .group_selections
        .insert("group".into(), "msg_assistant_1".into());
    assert!(!history_unchanged(&reselected, &source, None));

    let mut cleared = source.clone();
    apply_context_clear(&mut cleared).unwrap();
    assert!(!history_unchanged(&cleared, &source, None));
}

/// Auto compaction keeps a tail that starts with an assistant tool call. The
/// persisted summary must stay a user turn: as a system message it would be
/// hoisted into the system prompt, leaving the tool call as the first provider
/// message, which Gemini rejects. Run-scoped system notices saved in older
/// snapshots must not be hoisted into later system prompts either.
#[test]
fn compaction_replay_starts_with_user_summary_and_drops_run_notices() {
    let mut conversation = test_conversation_with_summary(false);
    conversation.context_state.summary.as_mut().unwrap().replay = Some(
        crate::chat::types::CompactionReplay {
            through_message_id: "msg_assistant_2".into(),
            messages: vec![
                serde_json::json!({"role":"assistant","content":null,"tool_calls":[{"id":"kept","type":"function","function":{"name":"read","arguments":"{}"}}]}),
                serde_json::json!({"role":"tool","tool_call_id":"kept","content":"kept result"}),
                serde_json::json!({"role":"system","content":"已达到本轮工具调用轮次上限。"}),
                serde_json::json!({"role":"assistant","content":"kept final answer"}),
            ],
        },
    );
    conversation
        .messages
        .push(test_chat_message("next", "user", "continue", 10));

    let messages =
        build_chat_api_messages(None, "fresh system", &conversation, None, None, &[]).unwrap();
    assert_eq!(messages[1]["role"], "user");
    assert!(messages[1]["content"]
        .as_str()
        .unwrap()
        .starts_with("Previous conversation summary:"));
    assert!(!serde_json::to_string(&messages)
        .unwrap()
        .contains("工具调用轮次上限"));

    let request = crate::chat::model::generate_request_from_openai_messages(
        "test-model",
        messages,
        None,
        Default::default(),
        "test",
        Default::default(),
    );
    assert_eq!(request.system, "fresh system");
    assert!(matches!(request.messages[0].role, ModelRole::User));
    let contents = crate::chat::model::gemini::gemini_contents_from_generate_request(&request);
    assert_eq!(contents[0]["role"], "user");
    assert!(contents[0]
        .to_string()
        .contains("summary of older messages"));
}

/// A child report delivered during a compacted run lives both in the snapshot
/// (where the run saw it) and as a persisted `subagent-result-*` message that
/// may sort after the reply. It must reach the model exactly once.
#[test]
fn compaction_replay_does_not_duplicate_snapshot_child_reports() {
    let mut conversation = test_conversation_with_summary(false);
    let mut report = crate::chat::sub_agent::delivery::report_input("CHILD_A findings");
    report[crate::chat::sub_agent::delivery::REPORT_MESSAGE_ID_KEY] =
        serde_json::json!("subagent-result-a");
    conversation.context_state.summary.as_mut().unwrap().replay =
        Some(crate::chat::types::CompactionReplay {
            through_message_id: "msg_assistant_2".into(),
            messages: vec![
                report,
                serde_json::json!({"role":"assistant","content":"kept final answer"}),
            ],
        });
    conversation.messages.push(test_chat_message(
        "subagent-result-a",
        "assistant",
        "CHILD_A findings",
        10,
    ));
    conversation.messages.push(test_chat_message(
        "subagent-result-b",
        "assistant",
        "CHILD_B findings",
        11,
    ));

    let text = serde_json::to_string(
        &build_chat_api_messages(None, "system", &conversation, None, None, &[]).unwrap(),
    )
    .unwrap();
    assert_eq!(text.matches("CHILD_A findings").count(), 1);
    assert_eq!(
        text.matches("CHILD_B findings").count(),
        1,
        "reports outside the snapshot still replay"
    );
}

#[test]
fn clear_context_discards_compacted_tail_too() {
    let mut conversation = test_conversation_with_summary(false);
    conversation.context_state.summary.as_mut().unwrap().replay =
        Some(crate::chat::types::CompactionReplay {
            through_message_id: "msg_assistant_2".into(),
            messages: vec![serde_json::json!({"role":"user","content":"old retained details"})],
        });
    apply_context_clear(&mut conversation).unwrap();
    assert_eq!(
        build_chat_api_messages(None, "system", &conversation, None, None, &[])
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn build_chat_api_messages_injects_summary_and_skips_old_raw_messages() {
    let conversation = test_conversation_with_summary(false);
    let messages = build_chat_api_messages(None, "system", &conversation, None, None, &[])
        .expect("messages should build");
    let serialized = serde_json::to_string(&messages).expect("messages serialize");

    assert_eq!(messages.len(), 4);
    assert!(serialized.contains("Previous conversation summary"));
    assert!(serialized.contains("summary of older messages"));
    assert!(!serialized.contains("old user content"));
    assert!(!serialized.contains("old assistant content"));
    assert!(serialized.contains("recent user content"));
    assert!(serialized.contains("recent assistant content"));
}

#[test]
fn build_chat_api_messages_skips_cleared_messages_without_summary() {
    let mut conversation = test_conversation_with_summary(false);
    conversation.context_state.summary = None;
    apply_context_clear(&mut conversation).expect("clear");
    let messages = build_chat_api_messages(None, "system", &conversation, None, None, &[])
        .expect("messages should build");
    let serialized = serde_json::to_string(&messages).expect("messages serialize");

    assert_eq!(
        messages.len(),
        1,
        "only the system prompt remains after a tail clear"
    );
    assert!(!serialized.contains("Previous conversation summary"));
    assert!(!serialized.contains("old user content"));
    assert!(!serialized.contains("recent assistant content"));
}

#[test]
fn build_chat_api_messages_ignores_summary_covered_by_clear() {
    let mut conversation = test_conversation_with_summary(false);
    apply_context_clear(&mut conversation).expect("clear drops the live summary");
    assert!(conversation.context_state.summary.is_none());
    let messages = build_chat_api_messages(None, "system", &conversation, None, None, &[])
        .expect("messages should build");
    let serialized = serde_json::to_string(&messages).expect("messages serialize");
    assert!(!serialized.contains("Previous conversation summary"));
    assert!(!serialized.contains("summary of older messages"));
    assert!(!serialized.contains("recent user content"));
}

#[test]
fn apply_context_clear_rejects_external_runtime() {
    let mut conversation = test_conversation_with_summary(false);
    conversation.agent_runtime.kind = crate::chat::AgentRuntimeKind::External;
    conversation.agent_runtime.external_agent_id = Some("claude".to_string());
    let err = apply_context_clear(&mut conversation).expect_err("external");
    assert!(err.contains("Kivio Agent"));
}

#[test]
fn apply_context_clear_is_idempotent_at_the_tail() {
    let mut conversation = test_conversation_with_summary(false);
    apply_context_clear(&mut conversation).expect("first clear");
    let err = apply_context_clear(&mut conversation).expect_err("already clear");
    assert!(err.contains("空上下文"));
}

#[test]
fn rewind_past_clear_restores_live_context() {
    let mut conversation = test_conversation_with_summary(false);
    conversation.context_state.summary = None;
    apply_context_clear(&mut conversation).expect("clear");
    let cleared_branch = conversation
        .builtin_history
        .as_ref()
        .unwrap()
        .active_branch_id
        .clone();
    crate::chat::session_history::truncate_before(&mut conversation, "msg_user_2").expect("rewind");
    assert!(conversation.context_state.clear_boundaries.is_empty());
    let messages = build_chat_api_messages(None, "system", &conversation, None, None, &[])
        .expect("messages should build");
    let serialized = serde_json::to_string(&messages).expect("messages serialize");
    assert!(serialized.contains("old user content"));
    assert!(serialized.contains("old assistant content"));
    assert!(!serialized.contains("recent user content"));
    let mut restored: Conversation =
        serde_json::from_value(serde_json::to_value(&conversation).unwrap()).unwrap();
    crate::chat::session_history::switch_branch(&mut restored, &cleared_branch)
        .expect("restore cleared branch");
    let restored_messages =
        build_chat_api_messages(None, "system", &restored, None, None, &[]).unwrap();
    assert_eq!(restored_messages.len(), 1);
    assert_eq!(restored.context_state.clear_boundaries.len(), 1);
}

#[test]
fn stale_summary_is_ignored_by_message_builder() {
    let conversation = test_conversation_with_summary(true);
    let messages = build_chat_api_messages(None, "system", &conversation, None, None, &[])
        .expect("messages should build");
    let serialized = serde_json::to_string(&messages).expect("messages serialize");

    assert!(!serialized.contains("Previous conversation summary"));
    assert!(serialized.contains("old user content"));
    assert!(serialized.contains("recent assistant content"));
}

#[test]
fn auxiliary_vision_result_becomes_text_for_main_chat_model() {
    let conversation = Conversation {
        builtin_history: None,
        external_history: None,
        agent_handoffs: Vec::new(),
        external_cwd: None,
        worktree: None,
        runtime_locked: false,
        id: "conv_test".to_string(),
        revision: 0,
        title: "test".to_string(),
        provider_id: "provider".to_string(),
        model: "text-model".to_string(),
        messages: vec![test_chat_message("msg_user_1", "user", "这是什么？", 1)],
        active_skill_id: None,
        assistant_id: None,
        assistant_snapshot: None,
        created_at: 1,
        updated_at: 1,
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
    let result = AuxiliaryVisionResult {
        provider_name: "Vision Provider".to_string(),
        model: "vision-model".to_string(),
        content: "图片里是一张 Kivio 设置页截图。".to_string(),
    };
    let augmented = user_content_with_auxiliary_vision_result(Some("这是什么？"), &result, "zh");

    let messages = build_chat_api_messages(
        None,
        "system",
        &conversation,
        Some(0),
        Some(&augmented),
        &[],
    )
    .expect("messages should build");
    let content = &messages[1]["content"];

    assert!(content.is_string());
    assert!(content.as_str().unwrap().contains("[混音器视觉副任务结果]"));
    assert!(content.as_str().unwrap().contains("Kivio 设置页截图"));
    assert!(!serde_json::to_string(&messages)
        .expect("messages serialize")
        .contains("image_url"));
}

#[test]
fn mark_summary_stale_if_boundary_or_older_message_changes() {
    let mut after_boundary = test_conversation_with_summary(false);
    mark_summary_stale_if_needed(&mut after_boundary, 2);
    assert_eq!(
        after_boundary
            .context_state
            .summary
            .as_ref()
            .map(|summary| summary.stale),
        Some(false)
    );

    let mut at_boundary = test_conversation_with_summary(false);
    mark_summary_stale_if_needed(&mut at_boundary, 1);
    assert_eq!(
        at_boundary
            .context_state
            .summary
            .as_ref()
            .map(|summary| summary.stale),
        Some(true)
    );
}

#[test]
fn regenerate_truncation_edits_user_content_and_truncates_after() {
    // 编辑 msg_user_2（index 2）：内容替换、其后 assistant 被截、摘要保持未过期
    // （msg_user_2 在摘要 boundary msg_assistant_1 之后，不触发 stale）。
    let mut conversation = test_conversation_with_summary(false);
    apply_regenerate_truncation(&mut conversation, 2, Some("edited question".to_string())).unwrap();
    assert_eq!(conversation.messages.len(), 3);
    assert_eq!(conversation.messages[2].id, "msg_user_2");
    assert_eq!(conversation.messages[2].content, "edited question");
    assert_eq!(
        conversation.context_state.summary.as_ref().map(|s| s.stale),
        Some(false)
    );

    // 编辑被摘要覆盖的 msg_user_1（index 0）：摘要必须标 stale（内容变了摘要即过期）。
    let mut covered = test_conversation_with_summary(false);
    apply_regenerate_truncation(
        &mut covered,
        0,
        Some("rewritten first question".to_string()),
    )
    .unwrap();
    assert_eq!(covered.messages.len(), 1);
    assert_eq!(covered.messages[0].content, "rewritten first question");
    assert_eq!(
        covered.context_state.summary.as_ref().map(|s| s.stale),
        Some(true)
    );
}

#[test]
fn regenerating_external_history_discards_the_removed_turns_context() {
    let mut conversation = test_conversation_with_summary(false);
    conversation.agent_runtime.kind = crate::chat::types::AgentRuntimeKind::External;
    conversation.agent_runtime.external_agent_id = Some("pi".into());
    conversation.agent_runtime.external_model = None;
    conversation.context_state = crate::chat::types::ConversationContextState {
        context_source: Some("external_cli".into()),
        external_agent_id: Some("pi".into()),
        token_count_source: Some("cli_reported".into()),
        estimated_input_tokens: 190000,
        context_window_tokens: Some(200000),
        measurement_seq: 7,
        ..Default::default()
    };
    apply_regenerate_truncation(&mut conversation, 2, None).unwrap();
    let state = crate::external_agents::context::compute_external_context_state(
        &conversation,
        "pi",
        "default",
        None,
        None,
        None,
    );
    assert_eq!(state.token_count_source, None);
    assert!(state.measurement_seq > 7);
    assert_eq!(state.context_window_tokens, Some(200000));
}

#[test]
fn regenerate_preserves_folded_reports_for_the_current_turn() {
    let mut conversation = test_conversation_with_summary(false);
    conversation.context_state = Default::default();
    conversation.messages.push(test_chat_message(
        "subagent-result-unique",
        "assistant",
        "background findings",
        10,
    ));
    let mut retry_answer = conversation.clone();
    apply_regenerate_truncation(&mut retry_answer, 3, None).unwrap();
    assert_eq!(
        retry_answer.messages.last().unwrap().id,
        "subagent-result-unique"
    );
    let replay = build_chat_api_messages(None, "system", &retry_answer, None, None, &[]).unwrap();
    assert!(replay.iter().any(|message| message["role"] == "developer"
        && message["content"]
            .as_str()
            .is_some_and(|text| text.contains("background findings"))));

    let mut retry_user = conversation.clone();
    apply_regenerate_truncation(&mut retry_user, 2, Some("revised question".into())).unwrap();
    assert_eq!(retry_user.messages[2].content, "revised question");
    assert_eq!(
        retry_user.messages.last().unwrap().id,
        "subagent-result-unique"
    );

    apply_regenerate_truncation(&mut conversation, 0, None).unwrap();
    assert!(!conversation
        .messages
        .iter()
        .any(|message| message.id == "subagent-result-unique"));
}

#[test]
fn truncating_history_rewinds_the_todo_list_to_the_retained_snapshot() {
    use crate::chat::types::{AgentTodoItem, AgentTodoStatus, ToolCallRecord};
    fn snapshot(content: &str) -> AgentTodoState {
        AgentTodoState {
            items: vec![AgentTodoItem {
                id: "1".to_string(),
                content: content.to_string(),
                status: AgentTodoStatus::InProgress,
                ..Default::default()
            }],
            updated_at: 1,
        }
    }
    fn todo_call(state: &AgentTodoState) -> ToolCallRecord {
        let mut record: ToolCallRecord = serde_json::from_value(serde_json::json!({
            "id": "call", "name": "todo_write", "status": "success"
        }))
        .unwrap();
        record.structured_content = Some(serde_json::json!({ "todoState": state }));
        record
    }
    let mut conversation = test_conversation_with_summary(false);
    conversation.messages[1].tool_calls = vec![todo_call(&snapshot("early step"))];
    conversation.messages[3].tool_calls = vec![todo_call(&snapshot("later step"))];
    conversation.agent_todo_state = snapshot("later step");

    // Regenerating the last answer drops its todo_write; the list follows the history.
    apply_regenerate_truncation(&mut conversation, 3, None).unwrap();
    super::mutations::restore_todo_state_from_history(&mut conversation);
    assert_eq!(conversation.agent_todo_state.items[0].content, "early step");

    let history = conversation.builtin_history.as_ref().unwrap();
    let rewound = history.active_branch_id.clone();
    let original = history.archived_branches.last().unwrap().id.clone();
    crate::chat::session_history::switch_branch(&mut conversation, &original).unwrap();
    super::mutations::restore_todo_state_from_history(&mut conversation);
    assert_eq!(conversation.agent_todo_state.items[0].content, "later step");
    crate::chat::session_history::switch_branch(&mut conversation, &rewound).unwrap();
    super::mutations::restore_todo_state_from_history(&mut conversation);
    assert_eq!(conversation.agent_todo_state.items[0].content, "early step");

    // Going back before any todo_write empties it.
    conversation.messages.truncate(1);
    super::mutations::restore_todo_state_from_history(&mut conversation);
    assert!(conversation.agent_todo_state.items.is_empty());

    // External CLIs keep their own list: not every CLI leaves a record to rebuild it from.
    let mut external = test_conversation_with_summary(false);
    external.agent_runtime.kind = crate::chat::types::AgentRuntimeKind::External;
    external.agent_runtime.external_agent_id = Some("codex".to_string());
    external.agent_todo_state = snapshot("codex plan");
    super::mutations::restore_todo_state_from_history(&mut external);
    assert_eq!(external.agent_todo_state.items[0].content, "codex plan");
}

#[test]
fn regenerate_truncation_rejects_bad_edit_targets() {
    // 空内容 → 报错且对话未被改动。
    let mut conversation = test_conversation_with_summary(false);
    let err =
        apply_regenerate_truncation(&mut conversation, 2, Some("   ".to_string())).unwrap_err();
    assert_eq!(err, "消息内容不能为空");
    assert_eq!(conversation.messages.len(), 4);

    // new_content 指向 assistant → 明确报错（不静默忽略）。
    let err =
        apply_regenerate_truncation(&mut conversation, 3, Some("nope".to_string())).unwrap_err();
    assert_eq!(err, "编辑内容仅支持用户消息");
    assert_eq!(conversation.messages.len(), 4);

    // 无 new_content 的既有行为不回归：assistant 截到它之前；user 孤儿保留自身。
    let mut plain = test_conversation_with_summary(false);
    apply_regenerate_truncation(&mut plain, 3, None).unwrap();
    assert_eq!(plain.messages.len(), 3);
    assert_eq!(plain.messages.last().unwrap().id, "msg_user_2");
}

#[test]
fn prepare_reply_with_model_tags_last_turn_and_rejects_duplicates() {
    let mut conversation = test_conversation_with_summary(false);
    conversation.context_state.summary = None;
    let prep = prepare_reply_with_model(
        &conversation,
        "msg_assistant_2",
        "other-provider",
        "other-model",
        Some("grp_preferred"),
    )
    .expect("prep");
    assert_eq!(prep.group_id, "grp_preferred");
    assert_eq!(prep.sibling_ids, vec!["msg_assistant_2"]);
    assert_eq!(prep.arm_index, 1);
    assert_eq!(prep.user_index, 2);

    let err = prepare_reply_with_model(&conversation, "msg_assistant_2", "provider", "model", None)
        .expect_err("session model already answered");
    assert!(err.contains("已经回答"));

    let err = prepare_reply_with_model(
        &conversation,
        "msg_assistant_1",
        "other-provider",
        "other-model",
        None,
    )
    .expect_err("not last turn");
    assert!(err.contains("最后一轮"));

    conversation.agent_runtime.kind = crate::chat::AgentRuntimeKind::External;
    conversation.agent_runtime.external_agent_id = Some("claude".to_string());
    let err = prepare_reply_with_model(
        &conversation,
        "msg_assistant_2",
        "other-provider",
        "other-model",
        None,
    )
    .expect_err("external");
    assert!(err.contains("Kivio Agent"));
}

#[test]
fn reply_with_model_ignores_folded_reports_as_answers() {
    let mut conversation = test_conversation_with_summary(false);
    conversation.context_state.summary = None;
    conversation.messages.push(test_chat_message(
        "subagent-result-work",
        "assistant",
        "background report",
        10,
    ));
    let prep = prepare_reply_with_model(
        &conversation,
        "msg_assistant_2",
        "other-provider",
        "other-model",
        None,
    )
    .unwrap();
    assert_eq!(prep.sibling_ids, vec!["msg_assistant_2"]);
    assert_eq!(prep.user_index, 2);
    assert!(prepare_reply_with_model(
        &conversation,
        "subagent-result-work",
        "other-provider",
        "other-model",
        None,
    )
    .is_err());
}

#[test]
fn apply_reply_with_model_result_groups_existing_answer() {
    let mut conversation = test_conversation_with_summary(false);
    conversation.context_state.summary = None;
    let prep = prepare_reply_with_model(
        &conversation,
        "msg_assistant_2",
        "other-provider",
        "other-model",
        Some("grp_new"),
    )
    .unwrap();
    let mut extra = test_chat_message("msg_assistant_3", "assistant", "from other model", 5);
    extra.group_id = Some("grp_new".to_string());
    extra.provider_id = Some("other-provider".to_string());
    extra.model = Some("other-model".to_string());
    apply_reply_with_model_result(&mut conversation, &prep, extra).unwrap();
    assert_eq!(
        conversation.messages[3].group_id.as_deref(),
        Some("grp_new")
    );
    assert_eq!(
        conversation.messages[3].provider_id.as_deref(),
        Some("provider")
    );
    assert_eq!(conversation.messages[4].id, "msg_assistant_3");
    assert_eq!(
        conversation
            .group_selections
            .get("grp_new")
            .map(String::as_str),
        Some("msg_assistant_3")
    );
}

#[test]
fn canonical_alternative_answer_keeps_tools_compaction_and_later_turns() {
    use crate::chat::agent::history::RuntimeMessage;
    use kivio_agent_sdk::agent::session::CompactionPlan;
    let mut conversation =
        test_conversation_with_messages(vec![test_chat_message("user", "user", "question", 1)]);
    crate::chat::session_history::ensure_migrated(&mut conversation).unwrap();
    let prefix = crate::chat::session_history::history(&conversation).unwrap();
    let anchor = prefix.active_leaf();
    let arm_history = |label: &str| {
        let mut history = prefix.clone();
        history.extend([
            serde_json::json!({"role":"assistant","tool_calls":[{"id":format!("call-{label}"),"type":"function","function":{"name":"read","arguments":"{}"}}]}),
            serde_json::json!({"role":"tool","tool_call_id":format!("call-{label}"),"content":format!("tool result {label}")}),
        ].iter().map(|value| crate::chat::session_history::import_legacy(value).unwrap()));
        history
            .compact(CompactionPlan {
                covered: 2..4,
                replacement: vec![RuntimeMessage::system(format!("tool summary {label}"))],
            })
            .unwrap();
        history.push(RuntimeMessage::text(
            ModelRole::Assistant,
            format!("MODEL_{label}"),
        ));
        history
    };
    let first = arm_history("A");
    crate::chat::session_history::commit_completed_run(
        &mut conversation,
        "a",
        &first,
        anchor,
        true,
    )
    .unwrap();
    conversation
        .messages
        .push(test_chat_message("a", "assistant", "DISPLAY_A", 2));
    let prep =
        prepare_reply_with_model(&conversation, "a", "other", "other", Some("group")).unwrap();
    let second = arm_history("B");
    crate::chat::session_history::commit_completed_run(
        &mut conversation,
        "b",
        &second,
        anchor,
        false,
    )
    .unwrap();
    for (id, role, text) in [
        ("later-user", "user", "later question"),
        ("later-answer", "assistant", "later answer"),
    ] {
        conversation
            .messages
            .push(test_chat_message(id, role, text, 3));
        crate::chat::session_history::admit_input(
            &mut conversation,
            id,
            vec![RuntimeMessage::text(
                if role == "user" {
                    ModelRole::User
                } else {
                    ModelRole::Assistant
                },
                text,
            )],
        )
        .unwrap();
    }
    let mut answer = test_chat_message("b", "assistant", "DISPLAY_B", 4);
    answer.group_id = Some("group".into());
    apply_reply_with_model_result(&mut conversation, &prep, answer).unwrap();
    let restored: Conversation =
        serde_json::from_slice(&serde_json::to_vec(&conversation).unwrap()).unwrap();
    let request = serde_json::to_string(
        &build_chat_api_messages(None, "system", &restored, None, None, &[]).unwrap(),
    )
    .unwrap();
    assert!(request.contains("MODEL_B"), "{request}");
    assert!(request.contains("tool summary B"), "{request}");
    assert!(
        request.contains("later question") && request.contains("later answer"),
        "{request}"
    );
    assert!(
        !request.contains("MODEL_A") && !request.contains("DISPLAY_B"),
        "{request}"
    );
    let facts = serde_json::to_string(
        restored
            .builtin_history
            .as_ref()
            .unwrap()
            .snapshot
            .entries(),
    )
    .unwrap();
    assert!(facts.contains("tool result A") && facts.contains("tool result B"));
    assert!(facts.contains("MODEL_A") && facts.contains("MODEL_B"));
}

#[test]
fn canonical_reply_commit_rejects_changed_branch_and_allows_metadata_updates() {
    let mut conversation =
        test_conversation_with_messages(vec![test_chat_message("user", "user", "question", 1)]);
    crate::chat::session_history::ensure_migrated(&mut conversation).unwrap();
    let commit = super::reply_runtime::ReplyHistoryCommit {
        compaction: Default::default(),
        history: crate::chat::session_history::history(&conversation).unwrap(),
        source_anchor: conversation
            .builtin_history
            .as_ref()
            .unwrap()
            .snapshot
            .active_leaf(),
        branch_id: conversation
            .builtin_history
            .as_ref()
            .unwrap()
            .active_branch_id
            .clone(),
    };
    conversation.title = "renamed while generating".into();
    conversation.revision += 1;
    super::messages::validate_reply_history_branch(&conversation, &commit.branch_id).unwrap();
    crate::chat::session_history::archive_branch(&mut conversation).unwrap();
    let before = serde_json::to_value(&conversation).unwrap();
    assert!(
        super::messages::validate_reply_history_branch(&conversation, &commit.branch_id).is_err()
    );
    assert_eq!(serde_json::to_value(&conversation).unwrap(), before);
}

#[test]
fn canonical_error_column_is_visible_without_becoming_model_history() {
    let mut conversation =
        test_conversation_with_messages(vec![test_chat_message("user", "user", "question", 1)]);
    crate::chat::session_history::ensure_migrated(&mut conversation).unwrap();
    let mut error = build_error_arm_message(
        "group",
        "provider".into(),
        "model".into(),
        "UI_ONLY_FAILURE".into(),
        "send",
        None,
    );
    let error_id = error.id.clone();
    error.api_messages = vec![serde_json::json!({"role":"assistant","content":"UI_ONLY_FAILURE"})];
    super::messages::upsert_assistant_message(&mut conversation, error);
    assert_eq!(
        conversation
            .builtin_history
            .as_ref()
            .unwrap()
            .bindings
            .get(&error_id),
        Some(&None)
    );
    assert!(conversation.messages[1].api_messages.is_empty());
    assert!(conversation.messages[1].model_messages.is_empty());
    let request = serde_json::to_string(
        &build_chat_api_messages(None, "system", &conversation, None, None, &[]).unwrap(),
    )
    .unwrap();
    assert!(!request.contains("UI_ONLY_FAILURE"), "{request}");
    assert!(conversation.messages[1].content.contains("UI_ONLY_FAILURE"));
}

fn canonical_error_group_with_followup() -> (Conversation, String) {
    let mut conversation = test_conversation_with_messages(vec![
        test_chat_message("user", "user", "question", 1),
        grouped_assistant("answer", "answer", "group", 2),
    ]);
    crate::chat::session_history::ensure_migrated(&mut conversation).unwrap();
    let error = build_error_arm_message(
        "group",
        "provider".into(),
        "model".into(),
        "UI_ONLY_FAILURE".into(),
        "send",
        None,
    );
    let error_id = error.id.clone();
    super::messages::upsert_assistant_message(&mut conversation, error);
    let followup = test_chat_message("followup", "user", "followup", 3);
    crate::chat::session_history::admit_input(
        &mut conversation,
        &followup.id,
        vec![crate::chat::agent::history::RuntimeMessage::text(
            ModelRole::User,
            "followup",
        )],
    )
    .unwrap();
    conversation.messages.push(followup);
    (conversation, error_id)
}

fn canonical_context_texts(conversation: &Conversation) -> Vec<String> {
    crate::chat::session_history::history(conversation)
        .unwrap()
        .context()
        .iter()
        .filter(|message| message.role().is_some())
        .map(crate::chat::agent::history::RuntimeMessage::text_content)
        .collect()
}

#[test]
fn canonical_ui_only_error_selection_roundtrip_preserves_followup_and_original_branch() {
    let (mut conversation, error_id) = canonical_error_group_with_followup();
    let original = conversation
        .builtin_history
        .as_ref()
        .unwrap()
        .active_branch_id
        .clone();
    crate::chat::session_history::select_group_answer(&mut conversation, "group", &error_id)
        .unwrap();
    assert_eq!(
        canonical_context_texts(&conversation),
        ["question", "followup"]
    );
    crate::chat::session_history::select_group_answer(&mut conversation, "group", "answer")
        .unwrap();
    assert_eq!(
        canonical_context_texts(&conversation),
        ["question", "answer", "followup"]
    );
    let mut restored: Conversation =
        serde_json::from_slice(&serde_json::to_vec(&conversation).unwrap()).unwrap();
    crate::chat::session_history::switch_branch(&mut restored, &original).unwrap();
    assert_eq!(
        canonical_context_texts(&restored),
        ["question", "answer", "followup"]
    );
}

#[test]
fn canonical_ui_only_error_deletion_restores_successful_fallback() {
    let (mut conversation, error_id) = canonical_error_group_with_followup();
    crate::chat::session_history::select_group_answer(&mut conversation, "group", &error_id)
        .unwrap();
    crate::chat::session_history::delete_answer(&mut conversation, &error_id).unwrap();
    assert_eq!(
        canonical_context_texts(&conversation),
        ["question", "answer", "followup"]
    );
    assert!(!conversation
        .messages
        .iter()
        .any(|message| message.id == error_id));
}

#[test]
fn canonical_ui_only_error_can_be_edited_on_selected_and_inactive_branches() {
    for selected in [false, true] {
        let (mut conversation, error_id) = canonical_error_group_with_followup();
        if selected {
            crate::chat::session_history::select_group_answer(
                &mut conversation,
                "group",
                &error_id,
            )
            .unwrap();
        }
        crate::chat::session_history::edit_message(&mut conversation, &error_id, "corrected")
            .unwrap();
        assert_eq!(
            canonical_context_texts(&conversation),
            if selected {
                vec!["question", "corrected", "followup"]
            } else {
                vec!["question", "answer", "followup"]
            }
        );
        crate::chat::session_history::select_group_answer(&mut conversation, "group", &error_id)
            .unwrap();
        assert_eq!(
            canonical_context_texts(&conversation),
            ["question", "corrected", "followup"]
        );
        assert!(!canonical_context_texts(&conversation)
            .iter()
            .any(|text| text.contains("UI_ONLY_FAILURE")));
    }
}

#[test]
fn canonical_ui_only_error_regeneration_and_fork_use_the_user_anchor() {
    let (mut conversation, error_id) = canonical_error_group_with_followup();
    crate::chat::session_history::prepare_regenerate(&mut conversation.clone(), &error_id, None)
        .unwrap();
    let retained = vec![
        conversation.messages[0].clone(),
        conversation.messages[2].clone(),
    ];
    let fork = crate::chat::session_history::fork_prefix(&mut conversation, &retained).unwrap();
    conversation.messages = retained;
    conversation.builtin_history = Some(fork);
    assert_eq!(canonical_context_texts(&conversation), ["question"]);
    let mut edited = conversation.clone();
    crate::chat::session_history::edit_message(&mut edited, &error_id, "corrected").unwrap();
    assert_eq!(canonical_context_texts(&edited), ["question", "corrected"]);
    crate::chat::session_history::prepare_regenerate(&mut conversation, &error_id, None).unwrap();
    assert_eq!(canonical_context_texts(&conversation), ["question"]);
    assert_eq!(conversation.messages.len(), 1);
}

#[test]
fn canonical_reply_prefix_readmits_folded_reports_without_restoring_the_original_answer() {
    let mut conversation = test_conversation_with_messages(vec![
        test_chat_message("user", "user", "question", 1),
        test_chat_message("answer", "assistant", "ORIGINAL_ANSWER", 2),
        test_chat_message("subagent-result-report", "assistant", "folded report", 3),
    ]);
    crate::chat::session_history::ensure_migrated(&mut conversation).unwrap();
    let retained = vec![
        conversation.messages[0].clone(),
        conversation.messages[2].clone(),
    ];
    let fork = crate::chat::session_history::fork_prefix(&mut conversation, &retained).unwrap();
    conversation.messages = retained;
    conversation.builtin_history = Some(fork);
    assert!(!crate::chat::session_history::needs_report_admission(
        &conversation
    ));
    let request = serde_json::to_string(
        &build_chat_api_messages(None, "system", &conversation, None, None, &[]).unwrap(),
    )
    .unwrap();
    assert!(request.contains("folded report"), "{request}");
    assert!(!request.contains("ORIGINAL_ANSWER"), "{request}");
}

#[test]
fn canonical_extra_answer_with_folded_report_commits_from_its_prepared_anchor() {
    use crate::chat::{session_history, storage};
    let temp = tempfile::tempdir().unwrap();
    let mut conversation = test_conversation_with_messages(vec![
        test_chat_message("user", "user", "question", 1),
        test_chat_message("answer", "assistant", "ORIGINAL_ANSWER", 2),
        test_chat_message("subagent-result-report", "assistant", "folded report", 3),
    ]);
    session_history::ensure_migrated(&mut conversation).unwrap();
    let selected = conversation
        .builtin_history
        .as_ref()
        .unwrap()
        .snapshot
        .active_leaf();
    let bindings = conversation
        .builtin_history
        .as_ref()
        .unwrap()
        .bindings
        .clone();
    let prep =
        prepare_reply_with_model(&conversation, "answer", "other", "other", Some("group")).unwrap();
    let retained = vec![
        conversation.messages[0].clone(),
        conversation.messages[2].clone(),
    ];
    let prefix =
        super::mutations::prepare_reply_with_model_history(&mut conversation, &retained).unwrap();
    assert_eq!(
        conversation
            .builtin_history
            .as_ref()
            .unwrap()
            .snapshot
            .active_leaf(),
        selected
    );
    assert_eq!(
        conversation.builtin_history.as_ref().unwrap().bindings,
        bindings
    );
    let path = temp.path().join(format!("{}.json", conversation.id));
    storage::write_conversation_file_at_path(&path, conversation.clone()).unwrap();
    let mut latest = storage::read_conversation_file(&path, &conversation.id).unwrap();
    let mut run = prefix.snapshot.into_history();
    let anchor = run.active_leaf();
    run.push(crate::chat::agent::history::RuntimeMessage::text(
        ModelRole::Assistant,
        "new answer",
    ));
    session_history::commit_completed_run(&mut latest, "alternative", &run, anchor, false).unwrap();
    let mut answer = test_chat_message("alternative", "assistant", "new answer", 4);
    answer.group_id = Some("group".into());
    apply_reply_with_model_result(&mut latest, &prep, answer).unwrap();
    let selected_texts = canonical_context_texts(&latest);
    assert!(!selected_texts
        .iter()
        .any(|text| text.contains("ORIGINAL_ANSWER")));
    assert_eq!(
        selected_texts
            .iter()
            .filter(|text| text.contains("folded report"))
            .count(),
        1
    );
    assert!(selected_texts.iter().any(|text| text == "new answer"));
    session_history::select_group_answer(&mut latest, "group", "answer").unwrap();
    assert!(canonical_context_texts(&latest)
        .iter()
        .any(|text| text == "ORIGINAL_ANSWER"));
    assert_eq!(
        canonical_context_texts(&latest)
            .iter()
            .filter(|text| text.contains("folded report"))
            .count(),
        1
    );
}

#[test]
fn legacy_extra_answer_persists_the_source_branch_before_running_the_model() {
    use crate::chat::{session_history, storage};
    let temp = tempfile::tempdir().unwrap();
    let mut conversation = test_conversation_with_messages(vec![
        test_chat_message("user", "user", "question", 1),
        test_chat_message("answer", "assistant", "original answer", 2),
    ]);
    let path = temp.path().join(format!("{}.json", conversation.id));
    storage::write_conversation_file_at_path(&path, conversation.clone()).unwrap();
    assert!(storage::read_conversation_file(&path, &conversation.id)
        .unwrap()
        .builtin_history
        .is_none());
    let prep =
        prepare_reply_with_model(&conversation, "answer", "other", "other", Some("group")).unwrap();
    let retained = vec![conversation.messages[0].clone()];
    let prefix =
        super::mutations::prepare_reply_with_model_history(&mut conversation, &retained).unwrap();
    storage::write_conversation_file_at_path(&path, conversation.clone()).unwrap();
    let mut latest = storage::read_conversation_file(&path, &conversation.id).unwrap();
    super::messages::validate_reply_history_branch(&latest, &prefix.active_branch_id).unwrap();
    let mut run = prefix.snapshot.into_history();
    let anchor = run.active_leaf();
    run.push(crate::chat::agent::history::RuntimeMessage::text(
        ModelRole::Assistant,
        "new answer",
    ));
    session_history::commit_completed_run(&mut latest, "alternative", &run, anchor, false).unwrap();
    let mut answer = test_chat_message("alternative", "assistant", "new answer", 3);
    answer.group_id = Some("group".into());
    apply_reply_with_model_result(&mut latest, &prep, answer).unwrap();
    storage::write_conversation_file_at_path(&path, latest).unwrap();
    let mut reopened = storage::read_conversation_file(&path, &conversation.id).unwrap();
    assert_eq!(
        canonical_context_texts(&reopened),
        ["question", "new answer"]
    );
    session_history::select_group_answer(&mut reopened, "group", "answer").unwrap();
    assert_eq!(
        canonical_context_texts(&reopened),
        ["question", "original answer"]
    );
}

#[test]
fn build_chat_api_messages_replays_hidden_tool_transcript() {
    let conversation = Conversation {
        builtin_history: None,
        external_history: None,
        agent_handoffs: Vec::new(),
        external_cwd: None,
        worktree: None,
        runtime_locked: false,
        id: "conv_test".to_string(),
        revision: 0,
        title: "test".to_string(),
        provider_id: "provider".to_string(),
        model: "model".to_string(),
        messages: vec![
            ChatMessage {
                turn_model: None,
                turn_diff: None,
                delegation_task_id: None,
                bot_direct_reply_to: None,
                bot_direct_message: None,
                irc_message: None,
                id: "msg_user_1".to_string(),
                role: "user".to_string(),
                content: "use a skill".to_string(),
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
            },
            ChatMessage {
                turn_model: None,
                turn_diff: None,
                delegation_task_id: None,
                bot_direct_reply_to: None,
                bot_direct_message: None,
                irc_message: None,
                id: "msg_assistant_1".to_string(),
                role: "assistant".to_string(),
                content: "visible answer".to_string(),
                attachments: Vec::new(),
                reasoning: Some("hidden thinking".to_string()),
                artifacts: Vec::new(),
                tool_calls: Vec::new(),
                segments: Vec::new(),
                agent_plan: None,
                api_messages: vec![
                    serde_json::json!({
                        "role": "assistant",
                        "content": null,
                        "reasoning_content": "plan",
                        "tool_calls": [{
                            "id": "call_1",
                            "type": "function",
                            "function": {
                                "name": "skill_activate",
                                "arguments": "{\"name\":\"doc\"}"
                            }
                        }]
                    }),
                    serde_json::json!({
                        "role": "tool",
                        "tool_call_id": "call_1",
                        "content": "Skill body"
                    }),
                    serde_json::json!({
                        "role": "assistant",
                        "content": "visible answer",
                        "reasoning_content": "final"
                    }),
                ],
                model_messages: Vec::new(),
                active_skill_id: Some("doc".to_string()),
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
                timestamp: 2,
                degraded: None,
            },
        ],
        active_skill_id: Some("doc".to_string()),
        assistant_id: None,
        assistant_snapshot: None,
        created_at: 1,
        updated_at: 2,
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

    let messages = build_chat_api_messages(None, "system", &conversation, None, None, &[])
        .expect("messages should build");

    assert_eq!(messages.len(), 5);
    assert_eq!(
        messages[0].get("role").and_then(|value| value.as_str()),
        Some("system")
    );
    assert_eq!(
        messages[1].get("role").and_then(|value| value.as_str()),
        Some("user")
    );
    assert_eq!(
        messages[2]
            .get("tool_calls")
            .and_then(|value| value.as_array())
            .and_then(|calls| calls.first())
            .and_then(|call| call.get("function"))
            .and_then(|function| function.get("name"))
            .and_then(|value| value.as_str()),
        Some("skill_activate")
    );
    assert_eq!(
        messages[3].get("role").and_then(|value| value.as_str()),
        Some("tool")
    );
    assert_eq!(
        messages[4]
            .get("reasoning_content")
            .and_then(|value| value.as_str()),
        Some("final")
    );
}

#[test]
fn sanitize_image_payloads_replaces_data_urls() {
    let content = "before ![img](data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA) after";

    let sanitized = sanitize_image_payloads_for_model(content);

    assert!(sanitized.contains("[image data URL omitted; image is available as a tool artifact]"));
    assert!(!sanitized.contains("data:image/png;base64"));
    assert!(!sanitized.contains("iVBORw0KGgo"));
}

#[test]
fn sanitize_image_payloads_replaces_raw_base64_lines() {
    let content = concat!(
            "stdout:\n",
            "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA\n",
            "done\n"
        );

    let sanitized = sanitize_image_payloads_for_model(content);

    assert!(sanitized.contains("[image base64 omitted; image is available as a tool artifact]"));
    assert!(!sanitized.contains("iVBORw0KGgoAAAANSUhEUgAAAAEAAAAB"));
    assert!(sanitized.contains("done"));
}

#[test]
fn build_chat_api_messages_sanitizes_image_payloads_in_replayed_history() {
    let conversation = Conversation {
        builtin_history: None,
            external_history: None,
            agent_handoffs: Vec::new(),
            external_cwd: None,
        worktree: None,
            runtime_locked: false,
            id: "conv_test".to_string(),
            revision: 0,
            title: "test".to_string(),
            provider_id: "provider".to_string(),
            model: "model".to_string(),
            messages: vec![
                test_chat_message("msg_user_1", "user", "make an image", 1),
                ChatMessage {
            turn_model: None,
            turn_diff: None,
            delegation_task_id: None,
            bot_direct_reply_to: None,
            bot_direct_message: None,
            irc_message: None,
                    id: "msg_assistant_1".to_string(),
                    role: "assistant".to_string(),
                    content: "![img](data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA)".to_string(),
                    attachments: Vec::new(),
                    reasoning: None,
                    artifacts: Vec::new(),
                    tool_calls: Vec::new(),
                    segments: Vec::new(),
                    agent_plan: None,
                    api_messages: vec![
                        serde_json::json!({
                            "role": "assistant",
                            "content": "![img](data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA)"
                        }),
                        serde_json::json!({
                            "role": "tool",
                            "content": concat!(
                                "stdout:\n",
                                "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA\n"
                            )
                        }),
                    ],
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
                    timestamp: 2,
                    degraded: None,
                },
            ],
            active_skill_id: None,
            assistant_id: None,
            assistant_snapshot: None,
            created_at: 1,
            updated_at: 2,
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

    let messages = build_chat_api_messages(None, "system", &conversation, None, None, &[])
        .expect("messages should build");
    let serialized = serde_json::to_string(&messages).expect("messages serialize");

    assert!(serialized.contains("[image data URL omitted; image is available as a tool artifact]"));
    assert!(serialized.contains("[image base64 omitted; image is available as a tool artifact]"));
    assert!(!serialized.contains("data:image/png;base64"));
    assert!(!serialized.contains("iVBORw0KGgoAAAANSUhEUgAAAAEAAAAB"));
}

#[test]
fn context_token_count_ignores_image_data_url_payloads() {
    let image_part = serde_json::json!({
        "type": "image_url",
        "image_url": {
            "url": format!(
                "data:image/png;base64,{}",
                "A".repeat(200_000)
            )
        }
    });
    let text_part = serde_json::json!({
        "type": "text",
        "text": "describe this image"
    });

    assert_eq!(count_tokens_in_value(&image_part), 0);
    assert_eq!(
        count_tokens_in_value(&text_part),
        agent_prepare::estimate_tokens("describe this image")
    );
}

#[test]
fn image_token_estimates_follow_provider_dimension_rules() {
    assert_eq!(
        estimate_image_tokens(None, "gpt-4o", Some((1024, 1024)), None),
        765
    );
    assert_eq!(
        estimate_image_tokens(None, "gpt-4o", Some((2048, 4096)), None),
        1105
    );
    assert_eq!(
        estimate_image_tokens(None, "gpt-4.1-mini", Some((1024, 1024)), None),
        1659
    );
    assert_eq!(
        estimate_image_tokens(None, "claude-sonnet-4", Some((1000, 1000)), None),
        1334
    );
    assert_eq!(
        estimate_image_tokens(None, "gemini-2.0-flash", Some((384, 384)), None),
        258
    );
    assert_eq!(
        estimate_image_tokens(None, "gemini-2.0-flash", Some((1024, 1024)), None),
        1032
    );
}

// ===== 任务 06-30 多模型一问多答（步骤 3 + 步骤 4）=====

fn test_conversation_with_messages(messages: Vec<ChatMessage>) -> Conversation {
    Conversation {
        builtin_history: None,
        external_history: None,
        agent_handoffs: Vec::new(),
        external_cwd: None,
        worktree: None,
        runtime_locked: false,
        id: "conv_multi".to_string(),
        revision: 0,
        title: "test".to_string(),
        provider_id: "openai".to_string(),
        model: "gpt-4o".to_string(),
        messages,
        active_skill_id: None,
        assistant_id: None,
        assistant_snapshot: None,
        created_at: 1,
        updated_at: 1,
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
        knowledge_base_ids: Vec::new(),
        force_knowledge_search: false,
        additional_directories: Vec::new(),
        thinking_level: None,
        web_search_mode: None,
        reply_models: Vec::new(),
        group_selections: std::collections::HashMap::new(),
        forked_from: None,
        agent_runtime: crate::chat::AgentRuntimeConfig::default(),
    }
}

#[test]
fn legacy_expert_allowlist_survives_resave_and_applies_to_discovery_slash_and_skill_tools() {
    let profile: crate::chat::types::ChatAssistant = serde_json::from_value(serde_json::json!({
        "id":"asst_legacy", "name":"legacy", "created_at":1, "updated_at":1,
        "mcp_server_ids":["docs"], "skill_ids":["read"]
    }))
    .unwrap();
    let snapshot = crate::chat::types::ChatAssistantSnapshot::from(&profile);
    let mut chat = test_conversation_with_messages(vec![]);
    chat.apply_assistant(Some(snapshot));
    let chat: Conversation = serde_json::from_slice(&serde_json::to_vec(&chat).unwrap()).unwrap();
    let settings = Settings::default();
    assert_eq!(
        super::tooling::allowed_mcp_server_ids(&chat, &settings),
        Some(["docs".to_owned()].as_slice())
    );
    let mut catalog = slash_skill_registry(slash_skill_record("read", "Read", vec!["/read"]));
    catalog
        .records
        .push(slash_skill_record("write", "Write", vec!["/write"]));
    let all = std::sync::Arc::new(catalog);
    let scoped = crate::skills::for_assistant(&all, chat.assistant_snapshot.as_ref());
    assert!(try_apply_skill_slash_trigger(&scoped, &settings.chat_tools, "/read").is_some());
    assert!(try_apply_skill_slash_trigger(&scoped, &settings.chat_tools, "/write").is_none());
    assert!(crate::skills::for_run(scoped).load("write", None).is_err());
    let new_profile = assistant_from_builder_args(
        &serde_json::json!({"name":"new","system_prompt":"test","skill_ids":["read"]}),
    )
    .unwrap();
    let snapshot = crate::chat::types::ChatAssistantSnapshot::from(&new_profile);
    assert!(std::sync::Arc::ptr_eq(
        &all,
        &crate::skills::for_assistant(&all, Some(&snapshot))
    ));
}

#[test]
fn chat_without_read_only_mcp_skips_discovery_before_tool_filtering() {
    let mut conversation = test_conversation_with_messages(Vec::new());
    conversation.assistant_snapshot = Some(
        serde_json::from_value(serde_json::json!({
            "id": "expert", "name": "Expert", "mcp_server_ids": ["docs"], "knowledge_base_ids": []
        }))
        .unwrap(),
    );
    conversation.agent_runtime.kind = crate::chat::AgentRuntimeKind::Chat;
    let mut settings = Settings::default();
    settings.chat.chat_mode.mcp_read_only = false;
    assert!(
        super::tooling::allowed_mcp_server_ids(&conversation, &settings)
            .is_some_and(|ids| ids.is_empty())
    );
    settings.chat.chat_mode.mcp_read_only = true;
    assert_eq!(
        super::tooling::allowed_mcp_server_ids(&conversation, &settings),
        None,
    );
}

#[test]
fn execute_document_reads_selected_file_and_missing_file_does_not_switch_mode() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("选定 计划.md");
    std::fs::write(&path, "用户编辑后的方案，无需列表").unwrap();
    let mut message = test_chat_message("selected", "assistant", "已保存", 1);
    message.agent_plan = Some(AgentPlanState {
        document: Some(crate::chat::plan_document::PlanDocument {
            id: "selected-plan".into(),
            title: "方案".into(),
            path: path.to_string_lossy().into(),
        }),
        ..Default::default()
    });
    let mut conversation = test_conversation_with_messages(vec![message]);
    conversation.agent_plan_state.mode = crate::chat::AgentPlanMode::Plan;
    let snapshot =
        crate::chat::plan_document::prepare_execution_in(&mut conversation, "selected", dir.path())
            .unwrap();
    assert_eq!(snapshot, "用户编辑后的方案，无需列表");
    assert_eq!(
        conversation.agent_plan_state.mode,
        crate::chat::AgentPlanMode::Act
    );
    assert_eq!(
        conversation.agent_plan_state.document.as_ref().unwrap().id,
        "selected-plan"
    );
    std::fs::remove_file(path).unwrap();
    conversation.agent_plan_state.mode = crate::chat::AgentPlanMode::Plan;
    assert!(crate::chat::plan_document::prepare_execution_in(
        &mut conversation,
        "selected",
        dir.path()
    )
    .is_err());
    assert_eq!(
        conversation.agent_plan_state.mode,
        crate::chat::AgentPlanMode::Plan
    );
}

#[test]
fn execute_legacy_plan_creates_document_once() {
    let mut message = test_chat_message("legacy", "assistant", "旧计划正文", 1);
    message.agent_plan = Some(AgentPlanState {
        plan: Some("旧计划正文".into()),
        ..Default::default()
    });
    let mut conversation = test_conversation_with_messages(vec![message]);
    let dir = tempfile::tempdir().unwrap();
    crate::chat::plan_document::prepare_execution_in(&mut conversation, "legacy", dir.path())
        .unwrap();
    let document = conversation.agent_plan_state.document.clone().unwrap();
    assert_eq!(
        std::fs::read_to_string(&document.path).unwrap(),
        "旧计划正文"
    );
    crate::chat::plan_document::prepare_execution_in(&mut conversation, "legacy", dir.path())
        .unwrap();
    assert_eq!(
        conversation.agent_plan_state.document.as_ref(),
        Some(&document)
    );
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
}

fn grouped_assistant(id: &str, content: &str, group_id: &str, ts: i64) -> ChatMessage {
    let mut m = test_chat_message(id, "assistant", content, ts);
    m.group_id = Some(group_id.to_string());
    m.provider_id = Some("openai".to_string());
    m.model = Some("gpt-4o".to_string());
    m
}

fn test_settings_with_providers(provider_ids: &[&str]) -> Settings {
    let mut settings = Settings::default();
    settings.providers = provider_ids
        .iter()
        .map(|id| {
            serde_json::from_value::<ModelProvider>(serde_json::json!({
                "id": id,
                "name": id,
                "baseUrl": "https://example.com/v1",
                "apiKeys": ["k"],
            }))
            .expect("provider deserialize")
        })
        .collect();
    settings
}

/// 带 anchor_usage 的 assistant（openai_chat 口径：anchor_prompt = input_tokens）。
fn assistant_with_anchor(id: &str, ts: i64, input_tokens: u64) -> ChatMessage {
    let mut m = test_chat_message(id, "assistant", "reply", ts);
    m.provider_id = Some("openai".to_string());
    m.model = Some("gpt-4o".to_string());
    m.anchor_usage = Some(crate::chat::model::ModelUsage {
        input_tokens: Some(input_tokens),
        output_tokens: Some(100),
        ..Default::default()
    });
    m
}

fn boundary_at(created_at: i64) -> CompactionBoundaryRecord {
    CompactionBoundaryRecord {
        id: "ctxbd_test".to_string(),
        source_until_message_id: "u1".to_string(),
        display_after_message_id: None,
        token_estimate_before: 0,
        token_estimate_after: 0,
        summary_content: String::new(),
        trigger: "manual".to_string(),
        created_at,
    }
}

#[test]
fn history_directory_keeps_compaction_after_display_anchor_deletion() {
    let mut conversation = test_conversation_with_messages(vec![
        test_chat_message("u1", "user", "old question", 1),
        test_chat_message("a2", "assistant", "replacement", 3),
    ]);
    let mut boundary = boundary_at(2);
    boundary.display_after_message_id = Some("deleted-assistant".to_string());
    conversation
        .context_state
        .compaction_boundaries
        .push(boundary);
    let indices = conversation
        .messages
        .iter()
        .enumerate()
        .map(|(i, m)| (m.id.clone(), i))
        .collect();
    let directory = super::catalog::history_boundary_directory(&conversation, &indices);
    let entry = directory
        .iter()
        .find(|entry| entry["kind"] == "compaction")
        .expect("the fallback compaction marker must stay navigable");
    assert_eq!(entry["message_id"], "u1");
    assert_eq!(entry["message_index"], 0);
}

#[test]
fn resolve_usage_anchor_reports_prompt_and_trailing() {
    let conv = test_conversation_with_messages(vec![
        test_chat_message("u1", "user", "hi", 1),
        assistant_with_anchor("a1", 2, 100_000),
        test_chat_message("u2", "user", "follow-up question here", 3),
    ]);
    let provider = test_provider("openai", "OpenAI", vec!["gpt-4o"]);
    let (total, trailing) = resolve_usage_anchor(&conv, Some(&provider));
    // openai 无 total_tokens → input(100000) + output(100)。
    assert_eq!(total, Some(100_100), "openai anchor = input + output");
    // trailing = 锚点 assistant **之后** 的消息（新 user），> 0；锚点响应本身不算进 trailing。
    assert!(trailing > 0);
}

#[test]
fn resolve_usage_anchor_none_without_usage() {
    let conv = test_conversation_with_messages(vec![
        test_chat_message("u1", "user", "hi", 1),
        test_chat_message("a1", "assistant", "reply", 2),
    ]);
    let provider = test_provider("openai", "OpenAI", vec!["gpt-4o"]);
    assert_eq!(resolve_usage_anchor(&conv, Some(&provider)), (None, 0));
}

#[test]
fn context_estimate_counts_native_reasoning_and_display_copy_once() {
    let native = serde_json::json!({
        "role": "assistant", "content": "Done",
        "reasoning_items": [{"model": "deepseek-flash", "item": {
            "type": "reasoning", "content": [{"type": "reasoning_text", "text": "think ".repeat(100)}],
            "summary": [], "encrypted_content": "opaque".repeat(1000)
        }}]
    });
    let mut mirrored = native.clone();
    mirrored["reasoning_content"] = serde_json::json!("think ".repeat(100));
    assert_eq!(
        count_tokens_in_value(&mirrored),
        count_tokens_in_value(&native)
    );
    let mut different_ciphertext = native.clone();
    different_ciphertext["reasoning_items"][0]["item"]["encrypted_content"] =
        serde_json::json!("x");
    assert_eq!(
        count_tokens_in_value(&native),
        count_tokens_in_value(&different_ciphertext)
    );
}

#[test]
fn resolve_usage_anchor_invalidated_on_provider_switch() {
    let conv = test_conversation_with_messages(vec![
        test_chat_message("u1", "user", "hi", 1),
        assistant_with_anchor("a1", 2, 100_000),
    ]);
    // 会话切换到 anthropic：旧 openai 锚点计数口径不可比 → 作废。
    let provider = test_provider("anthropic", "Anthropic", vec!["claude"]);
    assert_eq!(resolve_usage_anchor(&conv, Some(&provider)), (None, 0));
}

#[test]
fn resolve_usage_anchor_invalidated_after_compaction() {
    // 手动压缩发生在锚点消息之后（boundary.created_at=10 > anchor.ts=2）→ 锚点失真 → 作废（R4）。
    let mut conv = test_conversation_with_messages(vec![
        test_chat_message("u1", "user", "hi", 1),
        assistant_with_anchor("a1", 2, 100_000),
    ]);
    conv.context_state.compaction_boundaries = vec![boundary_at(10)];
    let provider = test_provider("openai", "OpenAI", vec!["gpt-4o"]);
    assert_eq!(resolve_usage_anchor(&conv, Some(&provider)), (None, 0));
}

#[test]
fn resolve_usage_anchor_kept_when_compaction_precedes_anchor() {
    // run 内自动压缩：boundary.created_at=2 <= 压缩后生成的 assistant.ts=5 → 锚点仍有效。
    let mut conv = test_conversation_with_messages(vec![
        test_chat_message("u1", "user", "hi", 1),
        assistant_with_anchor("a1", 5, 100_000),
    ]);
    conv.context_state.compaction_boundaries = vec![boundary_at(2)];
    let provider = test_provider("openai", "OpenAI", vec!["gpt-4o"]);
    let (total, _) = resolve_usage_anchor(&conv, Some(&provider));
    assert_eq!(total, Some(100_100)); // input(100000) + output(100)
}

#[test]
fn resolve_reply_arms_dedups_filters_and_caps() {
    let settings = test_settings_with_providers(&["openai", "anthropic"]);

    // 单模型 / 空 → ≤1（调用方走单模型路径）。
    assert!(resolve_reply_arms(&settings, &[]).unwrap().is_empty());
    let one = vec![ModelRef {
        provider_id: "openai".to_string(),
        model: "gpt-4o".to_string(),
    }];
    assert_eq!(resolve_reply_arms(&settings, &one).unwrap().len(), 1);

    // 去重（相同 provider+model）、保序、丢空、丢未知 provider。
    let many = vec![
        ModelRef {
            provider_id: "openai".to_string(),
            model: "gpt-4o".to_string(),
        },
        ModelRef {
            provider_id: "openai".to_string(),
            model: "gpt-4o".to_string(),
        }, // dup
        ModelRef {
            provider_id: "anthropic".to_string(),
            model: "claude-3".to_string(),
        },
        ModelRef {
            provider_id: "ghost".to_string(),
            model: "y".to_string(),
        }, // unknown provider
    ];
    let arms = resolve_reply_arms(&settings, &many).unwrap();
    assert_eq!(
        arms,
        vec![
            ("openai".to_string(), "gpt-4o".to_string()),
            ("anthropic".to_string(), "claude-3".to_string()),
        ]
    );

    // 空 provider 也被丢弃（单独验证，避免与上面的 4 条上限冲突）。
    let with_empty = vec![
        ModelRef {
            provider_id: "openai".to_string(),
            model: "gpt-4o".to_string(),
        },
        ModelRef {
            provider_id: "".to_string(),
            model: "x".to_string(),
        },
    ];
    assert_eq!(resolve_reply_arms(&settings, &with_empty).unwrap().len(), 1);

    // 超上限 → Err。
    let over: Vec<ModelRef> = (0..(MAX_REPLY_MODELS + 1))
        .map(|i| ModelRef {
            provider_id: "openai".to_string(),
            model: format!("m{i}"),
        })
        .collect();
    assert!(resolve_reply_arms(&settings, &over).is_err());
}

#[test]
fn build_assistant_message_records_group_meta_only_when_provided() {
    let single = build_assistant_message(
        "msg_single".to_string(),
        "hi".to_string(),
        None,
        Vec::new(),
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
    assert!(single.group_id.is_none());
    assert!(single.provider_id.is_none());
    assert!(single.model.is_none());

    let arm = build_assistant_message(
        "msg_arm".to_string(),
        "hi".to_string(),
        None,
        Vec::new(),
        Vec::new(),
        Vec::new(),
        Vec::new(),
        None,
        Some("send"),
        Some("completed"),
        None,
        None,
        None,
        Some((
            "grp_1".to_string(),
            "anthropic".to_string(),
            "claude-3".to_string(),
        )),
    );
    assert_eq!(arm.group_id.as_deref(), Some("grp_1"));
    assert_eq!(arm.provider_id.as_deref(), Some("anthropic"));
    assert_eq!(arm.model.as_deref(), Some("claude-3"));
}

#[test]
fn build_error_arm_message_keeps_column_identity_and_marks_error() {
    // 报错臂合成的「错误列」：保留 group_id/provider/model，错误信息进 content，
    // stream_outcome 标 error —— 这样前端仍按 group_id 聚合出该列，不再被吞掉。
    let msg = build_error_arm_message(
        "grp_err",
        "provider-x".to_string(),
        "model-y".to_string(),
        "上游返回 429：额度不足".to_string(),
        "send",
        None,
    );
    assert_eq!(msg.role, "assistant");
    assert_eq!(msg.group_id.as_deref(), Some("grp_err"));
    assert_eq!(msg.provider_id.as_deref(), Some("provider-x"));
    assert_eq!(msg.model.as_deref(), Some("model-y"));
    assert_eq!(msg.stream_outcome.as_deref(), Some("error"));
    assert!(msg.content.contains("429"));
    assert!(msg.id.starts_with("msg_"));
}

#[test]
fn build_chat_api_messages_keeps_only_selected_group_answer() {
    // user + 3 答（grp_1）。默认无 group_selections → 取顺序第一条 a1。
    let messages = vec![
        test_chat_message("msg_user", "user", "compare these", 1),
        grouped_assistant("msg_a1", "answer one", "grp_1", 2),
        grouped_assistant("msg_a2", "answer two", "grp_1", 3),
        grouped_assistant("msg_a3", "answer three", "grp_1", 4),
    ];
    let mut conversation = test_conversation_with_messages(messages);

    let built =
        build_chat_api_messages(None, "system", &conversation, Some(0), None, &[]).expect("build");
    let serialized = serde_json::to_string(&built).unwrap();
    assert!(serialized.contains("answer one"));
    assert!(!serialized.contains("answer two"));
    assert!(!serialized.contains("answer three"));

    // 用户点选第二条 → 历史改为只含 a2。
    conversation
        .group_selections
        .insert("grp_1".to_string(), "msg_a2".to_string());
    let built =
        build_chat_api_messages(None, "system", &conversation, Some(0), None, &[]).expect("build");
    let serialized = serde_json::to_string(&built).unwrap();
    assert!(!serialized.contains("answer one"));
    assert!(serialized.contains("answer two"));
    assert!(!serialized.contains("answer three"));
}

#[test]
fn build_chat_api_messages_default_first_follows_deletion() {
    // 删除第一条后，默认「顺序第一条」自动变成原第二条。
    let messages = vec![
        test_chat_message("msg_user", "user", "compare these", 1),
        grouped_assistant("msg_a2", "answer two", "grp_1", 3),
        grouped_assistant("msg_a3", "answer three", "grp_1", 4),
    ];
    let conversation = test_conversation_with_messages(messages);
    let built =
        build_chat_api_messages(None, "system", &conversation, Some(0), None, &[]).expect("build");
    let serialized = serde_json::to_string(&built).unwrap();
    assert!(serialized.contains("answer two"));
    assert!(!serialized.contains("answer three"));
}

#[test]
fn build_chat_api_messages_default_skips_errored_arm() {
    // 首臂报错（stream_outcome=error）+ 次臂正常，且无显式 group_selections：
    // 默认应保留首个「非错误」臂、跳过错误臂文案，避免把错误回灌给模型（F2 修复）。
    let mut a1 = grouped_assistant("msg_a1", "arm one failed", "grp_1", 2);
    a1.stream_outcome = Some("error".to_string());
    let a2 = grouped_assistant("msg_a2", "arm two ok", "grp_1", 3);
    let messages = vec![
        test_chat_message("msg_user", "user", "compare these", 1),
        a1,
        a2,
    ];
    let conversation = test_conversation_with_messages(messages);
    let built =
        build_chat_api_messages(None, "system", &conversation, Some(0), None, &[]).expect("build");
    let serialized = serde_json::to_string(&built).unwrap();
    assert!(
        !serialized.contains("arm one failed"),
        "errored arm must be excluded from context"
    );
    assert!(
        serialized.contains("arm two ok"),
        "first non-errored arm is retained"
    );
}

#[test]
fn build_chat_api_messages_single_answer_unaffected() {
    // 无 group_id 的常规历史完全不受过滤影响（防回归 AC5/AC6）。
    let messages = vec![
        test_chat_message("msg_user", "user", "hello", 1),
        test_chat_message("msg_a", "assistant", "world", 2),
    ];
    let conversation = test_conversation_with_messages(messages);
    let built =
        build_chat_api_messages(None, "system", &conversation, Some(0), None, &[]).expect("build");
    let serialized = serde_json::to_string(&built).unwrap();
    assert!(serialized.contains("hello"));
    assert!(serialized.contains("world"));
}

#[test]
fn group_excludes_only_non_selected_assistants() {
    let messages = vec![
        test_chat_message("msg_user", "user", "q", 1),
        grouped_assistant("msg_a1", "a1", "grp_1", 2),
        grouped_assistant("msg_a2", "a2", "grp_1", 3),
    ];
    let conversation = test_conversation_with_messages(messages);
    // 默认选第一条：a1 保留、a2 排除。
    assert!(!group_answer_excluded_from_context(
        &conversation,
        &conversation.messages[1]
    ));
    assert!(group_answer_excluded_from_context(
        &conversation,
        &conversation.messages[2]
    ));
    // user 消息（即便带 group_id）永不被该过滤排除。
    let mut user_in_group = test_chat_message("msg_u2", "user", "uq", 4);
    user_in_group.group_id = Some("grp_1".to_string());
    assert!(!group_answer_excluded_from_context(
        &conversation,
        &user_in_group
    ));
}

#[test]
fn stale_group_selection_falls_back_to_first_remaining() {
    // 删掉显式选中的那一条：只少这一条，组选中记录被清掉，续聊回退到剩余的第一条。
    let messages = vec![
        test_chat_message("msg_user", "user", "q", 1),
        grouped_assistant("msg_a1", "answer one", "grp_1", 2),
        grouped_assistant("msg_a2", "answer two", "grp_1", 3),
        grouped_assistant("msg_a3", "answer three", "grp_1", 4),
        test_chat_message("msg_user_2", "user", "next question", 5),
        test_chat_message("msg_later", "assistant", "later answer", 6),
    ];
    let mut conversation = test_conversation_with_messages(messages);
    conversation
        .group_selections
        .insert("grp_1".to_string(), "msg_a2".to_string());
    conversation
        .group_selections
        .insert("grp_other".to_string(), "msg_later".to_string());

    remove_assistant_answer(&mut conversation, "msg_a2").unwrap();

    let ids: Vec<&str> = conversation
        .messages
        .iter()
        .map(|m| m.id.as_str())
        .collect();
    assert_eq!(
        ids,
        vec!["msg_user", "msg_a1", "msg_a3", "msg_user_2", "msg_later"]
    );
    assert!(conversation.group_selections.get("grp_1").is_none());
    assert_eq!(
        conversation
            .group_selections
            .get("grp_other")
            .map(String::as_str),
        Some("msg_later")
    );
    assert!(!group_answer_excluded_from_context(
        &conversation,
        &conversation.messages[1]
    ));
    let built =
        build_chat_api_messages(None, "system", &conversation, Some(0), None, &[]).expect("build");
    let serialized = serde_json::to_string(&built).unwrap();
    assert!(serialized.contains("answer one"));
    assert!(!serialized.contains("answer two"));
    assert!(!serialized.contains("answer three"));
    assert!(serialized.contains("next question"));
    assert!(serialized.contains("later answer"));
}

#[test]
fn remove_assistant_answer_keeps_selection_when_another_sibling_is_deleted() {
    let mut conversation = test_conversation_with_messages(vec![
        test_chat_message("msg_user", "user", "q", 1),
        grouped_assistant("msg_a1", "answer one", "grp_1", 2),
        grouped_assistant("msg_a2", "answer two", "grp_1", 3),
    ]);
    conversation
        .group_selections
        .insert("grp_1".to_string(), "msg_a2".to_string());

    remove_assistant_answer(&mut conversation, "msg_a1").unwrap();

    assert_eq!(
        conversation
            .messages
            .iter()
            .map(|m| m.id.as_str())
            .collect::<Vec<_>>(),
        vec!["msg_user", "msg_a2"]
    );
    assert_eq!(
        conversation
            .group_selections
            .get("grp_1")
            .map(String::as_str),
        Some("msg_a2")
    );
    assert_eq!(
        remove_assistant_answer(&mut conversation, "msg_user").unwrap_err(),
        "仅支持删除助手回复"
    );
    assert_eq!(conversation.messages.len(), 2);
}

// ===== 对话分支（方案 B）=====

// Wry supports creating the desktop app off the main thread on Windows.
#[cfg(windows)]
#[test]
fn fork_saved_history_while_source_is_generating() {
    use crate::chat::repository::{repository, ConversationRepository};
    use crate::state::{test_app_state, AppState};
    use tauri::{utils::config::AppDirectoriesOverride, Manager};

    let directory = tempfile::tempdir().unwrap();
    let mut context = tauri::test::mock_context(tauri::test::noop_assets());
    context.config_mut().app.app_directories_override =
        Some(AppDirectoriesOverride::Root(directory.path().to_path_buf()));
    let application = tauri::Builder::<tauri::Wry>::default()
        .any_thread()
        .manage(test_app_state())
        .manage(ConversationRepository::default())
        .build(context)
        .unwrap();
    let app = application.handle();
    tauri::async_runtime::block_on(async {
        let mut source = test_conversation_with_messages(vec![
            test_chat_message("question", "user", "q1", 1),
            test_chat_message("anchor", "assistant", "a1", 2),
            test_chat_message("next", "user", "q2", 3),
        ]);
        let goal = crate::chat::goal::start(&mut source, "Keep working in the original").unwrap();
        let source = repository(app).create(app, source).await.unwrap();
        let state = app.state::<AppState>();
        let runtime = state.chat_runtime();
        assert!(runtime.try_reserve_send(&source.id, "active-reply"));
        let generation = runtime.begin_generation(&source.id);

        let result = super::mutations::chat_fork_conversation(
            app.clone(),
            source.id.clone(),
            "anchor".into(),
            None,
        )
        .await
        .unwrap();
        let fork_id = result["conversation"]["id"].as_str().unwrap();
        let fork = crate::chat::storage::load_conversation(app, fork_id).unwrap();
        assert_ne!(fork.id, source.id);
        assert_eq!(
            fork.messages
                .iter()
                .map(|message| message.id.as_str())
                .collect::<Vec<_>>(),
            ["question", "anchor"]
        );
        assert!(fork.goal_state.is_none());

        let error = super::mutations::chat_fork_conversation(
            app.clone(),
            source.id.clone(),
            "unsaved-reply".into(),
            None,
        )
        .await
        .unwrap_err();
        assert_eq!(error, "消息不存在");
        let original = crate::chat::storage::load_conversation(app, &source.id).unwrap();
        assert_eq!(original.revision, source.revision);
        assert_eq!(original.goal_state, Some(goal));
        assert!(runtime.has_active_reply(&source.id));
        assert!(runtime.is_generation_active(&source.id, generation));
    });
}

#[test]
fn build_fork_messages_keeps_prefix_including_anchor() {
    let messages = vec![
        test_chat_message("m0", "user", "q1", 1),
        test_chat_message("m1", "assistant", "a1", 2),
        test_chat_message("m2", "user", "q2", 3),
        test_chat_message("m3", "assistant", "a2", 4),
    ];
    // 在 m2（user）建分支：保留 m0..=m2，丢弃其后。
    let forked = build_fork_messages(&messages, 2);
    let ids: Vec<&str> = forked.iter().map(|m| m.id.as_str()).collect();
    assert_eq!(ids, vec!["m0", "m1", "m2"]);
    // 源不变。
    assert_eq!(messages.len(), 4);
}

#[test]
fn pi_fork_prefix_stops_before_the_selected_user_message() {
    let messages = vec![
        test_chat_message("m0", "user", "q1", 1),
        test_chat_message("m1", "assistant", "a1", 2),
        test_chat_message("m2", "user", "q2", 3),
    ];
    let forked = build_fork_messages_before_anchor(&messages, 2);
    assert_eq!(
        forked
            .iter()
            .map(|message| message.id.as_str())
            .collect::<Vec<_>>(),
        vec!["m0", "m1"]
    );
    assert!(build_fork_messages_before_anchor(&messages, 0).is_empty());
}

#[test]
fn build_fork_messages_collapses_group_to_selected_column() {
    // 一轮多模型多答：m0 user，m1/m2/m3 同组三列答案。锚点选中 m2。
    let messages = vec![
        test_chat_message("m0", "user", "q", 1),
        grouped_assistant("m1", "col1", "grp", 2),
        grouped_assistant("m2", "col2", "grp", 3),
        grouped_assistant("m3", "col3", "grp", 4),
    ];
    let forked = build_fork_messages(&messages, 2);
    let ids: Vec<&str> = forked.iter().map(|m| m.id.as_str()).collect();
    // 只留 user + 选中列 m2，丢弃 m1（前序兄弟列）与 m3（切片外）。
    assert_eq!(ids, vec!["m0", "m2"]);
    // 锚点转普通单答（去 group_id）。
    assert_eq!(forked.last().unwrap().group_id, None);
}

#[test]
fn build_fork_messages_non_group_anchor_leaves_group_id_untouched() {
    let messages = vec![
        test_chat_message("m0", "user", "q", 1),
        test_chat_message("m1", "assistant", "a", 2),
    ];
    let forked = build_fork_messages(&messages, 1);
    assert_eq!(forked.len(), 2);
    assert_eq!(forked[1].group_id, None);
}

#[test]
fn fork_group_selection_cleanup_drops_dangling_and_collapsed() {
    // 模拟 chat_fork_conversation 内的 group_selections 清理逻辑。
    // 新前缀：g1 组完整保留（选中 s1）；g2 组被折叠成单答（锚点去 group_id）。
    let messages = vec![
        test_chat_message("u1", "user", "q1", 1),
        grouped_assistant("s1", "g1a", "g1", 2),
        grouped_assistant("s2", "g1b", "g1", 3),
        test_chat_message("u2", "user", "q2", 4),
        // g2 折叠后：这条已去 group_id（模拟 build_fork_messages 结果）。
        test_chat_message("s3", "assistant", "g2sel", 5),
    ];
    let existing_groups: std::collections::HashMap<&str, &str> = messages
        .iter()
        .filter_map(|m| m.group_id.as_deref().map(|g| (m.id.as_str(), g)))
        .collect();
    let mut selections: std::collections::HashMap<String, String> =
        std::collections::HashMap::new();
    selections.insert("g1".to_string(), "s1".to_string()); // 有效：s1 仍在且仍属 g1
    selections.insert("g2".to_string(), "s3".to_string()); // 失效：s3 已去 group_id（组被折叠）
    selections.insert("g3".to_string(), "gone".to_string()); // 失效：消息已不存在
    selections
        .retain(|group_id, sel| existing_groups.get(sel.as_str()) == Some(&group_id.as_str()));

    assert_eq!(selections.len(), 1);
    assert_eq!(selections.get("g1").map(String::as_str), Some("s1"));
}

/// End-to-end channel: a file-op tool call in the summarized region →
/// build_for_boundary → summary.file_ledger → build_chat_api_messages injects a
/// system summary message carrying the `### Files touched` block.
#[test]
fn file_ledger_flows_into_replayed_summary_message() {
    fn file_call(id: &str, name: &str, path: &str) -> ToolCallRecord {
        ToolCallRecord {
            id: id.to_string(),
            name: name.to_string(),
            source: "agent".to_string(),
            server_id: None,
            arguments: serde_json::json!({ "path": path }).to_string(),
            status: crate::chat::types::ToolCallStatus::Success,
            result_preview: None,
            error: None,
            duration_ms: None,
            started_at: None,
            completed_at: None,
            round: 1,
            sensitive: false,
            artifacts: Vec::new(),
            trace_id: None,
            span_id: None,
            structured_content: None,
        }
    }

    let mut conversation = test_conversation_with_summary(false);
    // Attach file ops to the boundary assistant message (covered by the summary).
    let boundary = conversation
        .messages
        .iter_mut()
        .find(|m| m.id == "msg_assistant_1")
        .unwrap();
    boundary.tool_calls = vec![
        file_call("t1", "read", "src/lib.rs"),
        file_call("t2", "write", "src/main.rs"),
    ];

    // Recompute the ledger over the covered history and store it (mirrors both
    // compaction persist sites).
    let ledger = crate::chat::file_ledger::build_for_boundary(&conversation, "msg_assistant_1");
    assert!(!ledger.is_empty(), "ledger should capture the two ops");
    conversation
        .context_state
        .summary
        .as_mut()
        .unwrap()
        .file_ledger = Some(ledger);

    let messages =
        build_chat_api_messages(None, "system prompt", &conversation, Some(2), None, &[]).unwrap();

    // The injected summary message (a user turn at index 1) must carry the ledger block.
    let summary_sys = messages
        .iter()
        .find(|m| {
            m.get("role").and_then(|r| r.as_str()) == Some("user")
                && m.get("content")
                    .and_then(|c| c.as_str())
                    .map(|c| c.contains("### Files touched"))
                    .unwrap_or(false)
        })
        .expect("the summary message carries the Files touched block");
    let content = summary_sys["content"].as_str().unwrap();
    assert!(
        content.contains(r#"Modified: "src/main.rs""#),
        "modified path: {content}"
    );
    assert!(
        content.contains(r#"Read: "src/lib.rs""#),
        "read path: {content}"
    );
    // The summary text itself is still present above the ledger.
    assert!(content.contains("summary of older messages"));
}

/// 回归护栏：空 delta + 有 segment 是工具卡 / 内置搜索卡的「占位」调用，必须照发一条
/// TextDelta，否则工具卡整场流式期间都不渲染（协议里工具事件不带 segment/order）。
#[test]
fn empty_delta_with_segment_still_emits_a_placeholder_event() {
    // 工具槽位宣告：只发 text。
    assert_eq!(stream_delta_event_kinds("", None, true), (false, true));
    // reasoning 占位：只发 reasoning，不重复发 text。
    assert_eq!(stream_delta_event_kinds("", Some(""), true), (true, false));
    // 有 reasoning 正文时同样不重复发 text。
    assert_eq!(
        stream_delta_event_kinds("", Some("think"), true),
        (true, false)
    );
    // 正常文本增量。
    assert_eq!(stream_delta_event_kinds("hi", None, true), (false, true));
    // 什么都没有：一条都不发。
    assert_eq!(stream_delta_event_kinds("", None, false), (false, false));
    assert_eq!(
        stream_delta_event_kinds("", Some(""), false),
        (false, false)
    );
}

#[test]
fn external_context_settlement_keeps_live_measurement_and_rejects_late_history() {
    let mut source =
        test_conversation_with_messages(vec![test_chat_message("u1", "user", "continue", 1)]);
    source.agent_runtime.kind = crate::chat::types::AgentRuntimeKind::External;
    source.agent_runtime.external_agent_id = Some("pi".into());
    source.context_state.context_source = Some("external_cli".into());
    source.context_state.measurement_seq = 5;
    source.context_state.estimated_input_tokens = 8_000;
    source.context_state.token_count_source = Some("cli_reported".into());
    let mut latest = source.clone();
    latest.context_state = Default::default();
    latest.title = "renamed during run".into();
    super::messages::adopt_compacted_context(&mut latest, &source, "reply");
    assert_eq!(latest.context_state.estimated_input_tokens, 8_000);
    assert_eq!(latest.context_state.measurement_seq, 5);
    assert_eq!(latest.title, "renamed during run");
    for newer_measurement in [false, true] {
        let mut latest = source.clone();
        latest.context_state.estimated_input_tokens = 123;
        if newer_measurement {
            latest.context_state.measurement_seq = 6;
        } else {
            latest.messages[0].content = "edited meanwhile".into();
        }
        super::messages::adopt_compacted_context(&mut latest, &source, "reply");
        assert_eq!(latest.context_state.estimated_input_tokens, 123);
    }
}

#[test]
fn late_compaction_preserves_concurrent_edits_but_allows_title_changes() {
    let mut source = test_conversation_with_summary(false);
    source.context_state.summary.as_mut().unwrap().replay =
        Some(crate::chat::types::CompactionReplay {
            through_message_id: "completed-reply".into(),
            messages: vec![],
        });
    let mut latest = source.clone();
    latest.context_state.summary = None;
    latest.title = "user renamed".into();
    super::messages::adopt_compacted_context(&mut latest, &source, "completed-reply");
    assert!(latest.context_state.summary.is_some());
    assert_eq!(latest.title, "user renamed");

    latest.context_state.summary = None;
    latest.messages[0].content = "concurrent correction".into();
    super::messages::adopt_compacted_context(&mut latest, &source, "completed-reply");
    assert!(latest.context_state.summary.is_none());
    assert_eq!(latest.messages[0].content, "concurrent correction");

    let mut cleared = source.clone();
    apply_context_clear(&mut cleared).unwrap();
    super::messages::adopt_compacted_context(&mut cleared, &source, "completed-reply");
    assert!(cleared.context_state.summary.is_none());
    assert_eq!(cleared.context_state.clear_boundaries.len(), 1);
}

#[test]
fn compaction_fix_new_selected_answer_invalidates_saved_tail() {
    let mut conversation = test_conversation_with_summary(false);
    conversation.context_state.summary.as_mut().unwrap().replay =
        Some(crate::chat::types::CompactionReplay {
            through_message_id: "msg_assistant_2".into(),
            messages: vec![
                serde_json::json!({"role":"assistant","content":"STALE_SNAPSHOT_ANSWER"}),
            ],
        });
    let prep = prepare_reply_with_model(
        &conversation,
        "msg_assistant_2",
        "other",
        "other",
        Some("g"),
    )
    .unwrap();
    let mut answer = test_chat_message("answer_b", "assistant", "SELECTED_ANSWER_B", 6);
    answer.group_id = Some("g".into());
    apply_reply_with_model_result(&mut conversation, &prep, answer).unwrap();
    let restored: Conversation =
        serde_json::from_slice(&serde_json::to_vec(&conversation).unwrap()).unwrap();
    let wire = serde_json::to_string(
        &build_chat_api_messages(None, "system", &restored, None, None, &[]).unwrap(),
    )
    .unwrap();
    assert!(
        !wire.contains("STALE_SNAPSHOT_ANSWER"),
        "obsolete replay survived selection change: {wire}"
    );
    assert!(wire.contains("SELECTED_ANSWER_B"));
    assert!(!wire.contains("recent assistant content"));
}

#[test]
fn compaction_fix_late_summary_does_not_override_answer_selection() {
    let mut source = test_conversation_with_summary(false);
    source.context_state.summary.as_mut().unwrap().replay =
        Some(crate::chat::types::CompactionReplay {
            through_message_id: "reply".into(),
            messages: vec![],
        });
    source.messages[3].group_id = Some("g".into());
    let mut other = test_chat_message("answer_b", "assistant", "B", 6);
    other.group_id = Some("g".into());
    source.messages.push(other);
    let mut latest = source.clone();
    latest
        .group_selections
        .insert("g".into(), "answer_b".into());
    latest.context_state.summary = None;
    super::messages::adopt_compacted_context(&mut latest, &source, "reply");
    assert!(
        latest.context_state.summary.is_none(),
        "late compaction ignored the changed selection"
    );
}

#[test]
fn compaction_fix_selection_respects_snapshot_boundary_and_no_op() {
    for replay in [false, true] {
        let mut conversation = test_conversation_with_summary(false);
        conversation.messages[1].group_id = Some("old-group".into());
        conversation.messages[3].group_id = Some("new-group".into());
        conversation
            .group_selections
            .insert("old-group".into(), "msg_assistant_1".into());
        if replay {
            conversation.context_state.summary.as_mut().unwrap().replay =
                Some(crate::chat::types::CompactionReplay {
                    through_message_id: "msg_assistant_2".into(),
                    messages: vec![serde_json::json!({"role":"assistant","content":"snapshot"})],
                });
        }
        // Selecting the explicit current answer again must leave the snapshot usable.
        conversation.select_group_answer("old-group".into(), "msg_assistant_1".into());
        assert!(!conversation.context_state.summary.as_ref().unwrap().stale);
        conversation.select_group_answer("new-group".into(), "msg_assistant_2".into());
        // The older format ends before this group; the replay format includes it.
        assert_eq!(
            conversation.context_state.summary.as_ref().unwrap().stale,
            replay
        );

        let mut alternative = test_chat_message("alternative", "assistant", "CHOSEN", 7);
        alternative.group_id = Some("old-group".into());
        conversation.messages.insert(2, alternative);
        conversation.select_group_answer("old-group".into(), "alternative".into());
        assert!(conversation.context_state.summary.as_ref().unwrap().stale);
        let wire = serde_json::to_string(
            &build_chat_api_messages(None, "system", &conversation, None, None, &[]).unwrap(),
        )
        .unwrap();
        assert!(wire.contains("CHOSEN"));
        assert!(!wire.contains("old assistant content"));
        assert!(!wire.contains("Previous conversation summary"));
    }
}

#[test]
fn usage_anchor_requires_matching_model_identity() {
    let mut conversation =
        test_conversation_with_messages(vec![assistant_with_anchor("a1", 2, 30_000)]);
    let provider = test_provider("openai", "OpenAI", vec!["gpt-4o"]);
    assert_eq!(
        resolve_usage_anchor(&conversation, Some(&provider)).0,
        Some(30_100)
    );
    conversation.model = "different-model".into();
    assert_eq!(
        resolve_usage_anchor(&conversation, Some(&provider)),
        (None, 0)
    );
    conversation.model = "gpt-4o".into();
    conversation.messages[0].model = None;
    assert_eq!(
        resolve_usage_anchor(&conversation, Some(&provider)),
        (None, 0)
    );
}

#[test]
fn display_meter_ignores_an_older_anchor_when_the_latest_request_did_not_report() {
    let mut latest = assistant_with_anchor("a2", 3, 900);
    latest.anchor_usage = None;
    let mut conversation =
        test_conversation_with_messages(vec![assistant_with_anchor("a1", 2, 7_000), latest]);
    conversation.context_state.lifecycle_id = 1;
    conversation.context_state.measurement_seq = 5;
    conversation.context_state.request_measurement =
        Some(crate::chat::types::ContextRequestMeasurement {
            seq: 5,
            lifecycle_id: 1,
            request_id: "run-latest".into(),
            provider_id: "openai".into(),
            model: "gpt-4o".into(),
            reported_tokens: None,
            segments: Vec::new(),
        });
    let display = crate::chat::context_measure::resolve_display(&conversation, None);
    assert_eq!(display.reported_tokens, None);
    let provider = test_provider("openai", "OpenAI", vec!["gpt-4o"]);
    assert_eq!(
        resolve_usage_anchor(&conversation, Some(&provider)).0,
        Some(7_100)
    );
}

#[test]
fn live_measurement_outranks_an_older_disk_report_and_a_lower_seq_does_not() {
    let mut conversation = test_conversation_with_messages(Vec::new());
    conversation.context_state.lifecycle_id = 1;
    conversation.context_state.request_measurement =
        Some(crate::chat::types::ContextRequestMeasurement {
            seq: 2,
            lifecycle_id: 1,
            request_id: "disk".into(),
            provider_id: "openai".into(),
            model: "gpt-4o".into(),
            reported_tokens: Some(7_100),
            segments: Vec::new(),
        });
    let live = crate::chat::context_measure::LiveContextMeasurement {
        seq: 9,
        lifecycle_id: 1,
        request_id: "run".into(),
        provider_id: "openai".into(),
        model: "gpt-4o".into(),
        reported_tokens: Some(53_000),
        report_received: true,
        ..Default::default()
    };
    let display = crate::chat::context_measure::resolve_display(&conversation, Some(&live));
    assert_eq!(display.reported_tokens, Some(53_000));
    let stale = crate::chat::context_measure::LiveContextMeasurement {
        seq: 1,
        reported_tokens: Some(1_000),
        ..live
    };
    let display = crate::chat::context_measure::resolve_display(&conversation, Some(&stale));
    assert_eq!(display.reported_tokens, Some(7_100));
    let blank = crate::chat::context_measure::LiveContextMeasurement {
        seq: 99,
        ..Default::default()
    };
    let display = crate::chat::context_measure::resolve_display(&conversation, Some(&blank));
    assert_eq!(display.reported_tokens, Some(7_100));
}

#[test]
fn returning_to_a_previous_model_does_not_restore_its_display_report() {
    let mut conversation =
        test_conversation_with_messages(vec![assistant_with_anchor("a1", 2, 7_000)]);
    conversation.context_state.lifecycle_id = 4;
    conversation.context_state.measurement_seq = 4;
    conversation.context_state.reported_context_tokens = None;
    conversation.context_state.token_count_source = None;
    conversation.context_state.request_measurement = None;
    let display = crate::chat::context_measure::resolve_display(&conversation, None);
    assert_eq!(display.reported_tokens, None);
    let provider = test_provider("openai", "OpenAI", vec!["gpt-4o"]);
    assert_eq!(
        resolve_usage_anchor(&conversation, Some(&provider)).0,
        Some(7_100)
    );
}

#[test]
fn persisted_cache_pairs_keep_the_same_total_when_a_later_request_omits_telemetry() {
    let mut complete = assistant_with_anchor("a1", 1, 100);
    complete.cache_pair_input = Some(100);
    complete.cache_pair_read = Some(90);
    complete.usage = Some(crate::chat::model::ModelUsage {
        input_tokens: Some(100),
        cached_input_tokens: Some(90),
        ..Default::default()
    });
    let mut missing = assistant_with_anchor("a2", 2, 900);
    missing.usage = Some(crate::chat::model::ModelUsage {
        input_tokens: Some(900),
        cached_input_tokens: None,
        ..Default::default()
    });
    let mut child = assistant_with_anchor("subagent-result-child", 3, 50);
    child.cache_pair_input = Some(50);
    child.cache_pair_read = Some(50);
    let conversation = test_conversation_with_messages(vec![complete, missing, child]);
    assert_eq!(
        conversation_cache_usage(&conversation, &Settings::default()),
        Some((100, 90))
    );
}

#[test]
fn request_measurement_refresh_preserves_last_report_until_replacement() {
    use crate::chat::context_measure::resolve_display;
    use crate::chat::runtime_state::ChatRuntimeState;

    let runtime = ChatRuntimeState::default();
    let mut conversation = test_conversation_with_messages(Vec::new());
    let id = conversation.id.clone();
    let segments = vec![crate::chat::ContextUsageSegment {
        id: "tools".into(),
        label: "Tools".into(),
        estimated_tokens: 42,
        chars: 168,
        color: None,
    }];
    runtime.bind_prepared_context(&id, "first", "reply", "openai", "gpt-4o", &segments, None);
    // Without any provider report the meter really is unknown.
    assert_eq!(
        resolve_display(&conversation, runtime.context_measurement(&id).as_ref()).reported_tokens,
        None
    );
    runtime.report_context_tokens(&id, "first", 7_100).unwrap();
    let first = resolve_display(&conversation, runtime.context_measurement(&id).as_ref());
    conversation.context_state.measurement_seq = first.seq;
    conversation.context_state.request_measurement = first.persist;

    let mut next_segments = segments.clone();
    next_segments[0].estimated_tokens = 84;
    runtime.bind_prepared_context(
        &id,
        "second",
        "reply",
        "openai",
        "gpt-4o",
        &next_segments,
        None,
    );
    // Reopening/refreshing during the next request must show one coherent report.
    let waiting = resolve_display(&conversation, runtime.context_measurement(&id).as_ref());
    assert_eq!(waiting.reported_tokens, Some(7_100));
    assert_eq!(waiting.segments[0].estimated_tokens, 42);
    assert!(runtime
        .report_context_tokens(&id, "first", 99_000)
        .is_none());

    runtime
        .report_context_tokens(&id, "second", 53_000)
        .unwrap();
    let refreshed = resolve_display(&conversation, runtime.context_measurement(&id).as_ref());
    assert_eq!(refreshed.reported_tokens, Some(53_000));
    assert_eq!(refreshed.segments[0].estimated_tokens, 84);
    assert!(refreshed.seq > waiting.seq);

    // An unreported request must not erase the latest valid report, even when
    // disk still contains the first request and another request follows it.
    for request in ["third", "fourth"] {
        runtime.bind_prepared_context(&id, request, "reply", "openai", "gpt-4o", &segments, None);
        assert!(runtime.finish_unreported_context(&id, request).is_none());
        let retained = resolve_display(&conversation, runtime.context_measurement(&id).as_ref());
        assert_eq!(retained.reported_tokens, Some(53_000));
        assert_eq!(retained.segments[0].estimated_tokens, 84);
    }
    let retained = resolve_display(&conversation, runtime.context_measurement(&id).as_ref());
    conversation.context_state.measurement_seq = retained.seq;
    conversation.context_state.request_measurement = retained.persist;
    let restored: Conversation =
        serde_json::from_slice(&serde_json::to_vec(&conversation).unwrap()).unwrap();
    assert_eq!(
        resolve_display(&restored, None).reported_tokens,
        Some(53_000)
    );
    let restarted = ChatRuntimeState::default();
    restarted.seed_context_measurement(
        &id,
        restored.context_state.lifecycle_id,
        restored.context_state.measurement_seq,
        restored.context_state.request_measurement.as_ref(),
    );
    restarted.bind_prepared_context(&id, "fifth", "reply", "openai", "gpt-4o", &segments, None);
    let waiting = resolve_display(&restored, restarted.context_measurement(&id).as_ref());
    assert_eq!(waiting.reported_tokens, Some(53_000));
    assert_eq!(waiting.segments[0].estimated_tokens, 84);

    let invalid = restarted.invalidate_context_display(&id);
    conversation.context_state.lifecycle_id = invalid.lifecycle_id;
    conversation.context_state.measurement_seq = invalid.seq;
    conversation.context_state.request_measurement = Some(invalid.stored());
    restarted.bind_prepared_context(
        &id,
        "after-clear",
        "reply",
        "openai",
        "gpt-4o",
        &segments,
        None,
    );
    assert!(restarted
        .finish_unreported_context(&id, "after-clear")
        .is_some());
    assert_eq!(
        resolve_display(&conversation, restarted.context_measurement(&id).as_ref()).reported_tokens,
        None
    );
}

#[test]
fn model_switch_back_and_restart_keep_invalidated_measurements_unknown() {
    use crate::chat::context_measure::resolve_display;
    use crate::chat::runtime_state::ChatRuntimeState;

    let runtime = ChatRuntimeState::default();
    let mut conversation = test_conversation_with_messages(Vec::new());
    let id = conversation.id.clone();
    runtime.bind_prepared_context(&id, "old", "reply", "openai", "gpt-4o", &[], None);
    runtime.report_context_tokens(&id, "old", 7_100).unwrap();
    let invalid = runtime.invalidate_context_display(&id);
    conversation.model = "other-model".into();
    conversation.context_state.lifecycle_id = invalid.lifecycle_id;
    conversation.context_state.measurement_seq = invalid.seq;
    conversation.context_state.reported_context_tokens = None;
    conversation.context_state.token_count_source = None;
    assert!(runtime.report_context_tokens(&id, "old", 99_000).is_none());
    conversation.model = "gpt-4o".into();
    assert_eq!(
        resolve_display(&conversation, runtime.context_measurement(&id).as_ref()).reported_tokens,
        None
    );

    let restarted = ChatRuntimeState::default();
    restarted.seed_context_measurement(&id, invalid.lifecycle_id, invalid.seq, None);
    restarted.bind_prepared_context(&id, "new", "new-reply", "openai", "gpt-4o", &[], None);
    let (reported, _) = restarted.report_context_tokens(&id, "new", 12_000).unwrap();
    assert!(reported.seq > invalid.seq);
    assert_eq!(
        resolve_display(&conversation, Some(&reported)).reported_tokens,
        Some(12_000)
    );
}

#[test]
fn review_regression_request_images_have_independent_cost_without_character_inflation() {
    use super::context::measure_request_segments;
    use base64::Engine as _;
    let mut png = std::io::Cursor::new(Vec::new());
    image::DynamicImage::new_rgb8(64, 64)
        .write_to(&mut png, image::ImageFormat::Png)
        .unwrap();
    let url = format!(
        "data:image/png;base64,{}",
        base64::engine::general_purpose::STANDARD.encode(png.into_inner())
    );
    let plain = serde_json::json!({"role":"user","content":[{"type":"text","text":"inspect"}]});
    let mut with_image = plain.clone();
    with_image["content"]
        .as_array_mut()
        .unwrap()
        .push(serde_json::json!({"type":"image_url","image_url":{"url":url}}));
    let plain = measure_request_segments(&[plain], &[], None, "gemini-2.0-flash");
    let measured = measure_request_segments(&[with_image], &[], None, "gemini-2.0-flash");
    let before = plain
        .iter()
        .find(|segment| segment.id == "conversation")
        .unwrap();
    let after = measured
        .iter()
        .find(|segment| segment.id == "conversation")
        .unwrap();
    assert_eq!(after.chars, before.chars);
    assert_eq!(after.estimated_tokens - before.estimated_tokens, 258);
}

#[test]
fn review_regression_branch_selection_invalidates_memory_disk_and_late_reports() {
    use crate::chat::context_measure::resolve_display;
    let state = crate::state::test_app_state();
    let mut first = assistant_with_anchor("first", 1, 100);
    first.group_id = Some("group".into());
    first.cache_pair_input = Some(100);
    first.cache_pair_read = Some(90);
    let mut second = assistant_with_anchor("second", 2, 100);
    second.group_id = Some("group".into());
    second.cache_pair_input = Some(100);
    second.cache_pair_read = Some(10);
    let mut conversation = test_conversation_with_messages(vec![first, second]);
    conversation
        .group_selections
        .insert("group".into(), "first".into());
    let runtime = state.chat_runtime();
    runtime.bind_prepared_context(
        &conversation.id,
        "old",
        "reply",
        "openai",
        "gpt-4o",
        &[],
        None,
    );
    let (live, _) = runtime
        .report_context_tokens(&conversation.id, "old", 53_000)
        .unwrap();
    conversation.context_state.measurement_seq = live.seq;
    conversation.context_state.request_measurement = Some(live.stored());
    super::mutations::apply_group_selection(
        &state,
        &mut conversation,
        "group".into(),
        "second".into(),
    )
    .unwrap();
    assert_eq!(
        resolve_display(
            &conversation,
            runtime.context_measurement(&conversation.id).as_ref()
        )
        .reported_tokens,
        None
    );
    assert_eq!(conversation.context_state.cache_hit_rate, Some(0.1));
    assert!(runtime
        .report_context_tokens(&conversation.id, "old", 99_000)
        .is_none());
    let restored: Conversation =
        serde_json::from_slice(&serde_json::to_vec(&conversation).unwrap()).unwrap();
    assert_eq!(resolve_display(&restored, None).reported_tokens, None);
    let seq = conversation.context_state.measurement_seq;
    assert!(seq > live.seq);
    super::mutations::apply_group_selection(
        &state,
        &mut conversation,
        "group".into(),
        "second".into(),
    )
    .unwrap();
    assert_eq!(conversation.context_state.measurement_seq, seq);
    assert!(super::mutations::apply_group_selection(
        &state,
        &mut conversation,
        "group".into(),
        "absent".into()
    )
    .is_err());
    assert_eq!(conversation.context_state.measurement_seq, seq);

    runtime.bind_prepared_context(
        &conversation.id,
        "new",
        "second",
        "openai",
        "gpt-4o",
        &[],
        None,
    );
    runtime
        .report_context_tokens(&conversation.id, "new", 7_100)
        .unwrap();
    super::mutations::apply_group_selection(
        &state,
        &mut conversation,
        "group".into(),
        "second".into(),
    )
    .unwrap();
    assert_eq!(
        resolve_display(
            &conversation,
            runtime.context_measurement(&conversation.id).as_ref()
        )
        .reported_tokens,
        Some(7_100)
    );
    assert!(runtime
        .report_context_tokens(&conversation.id, "old", 99_000)
        .is_none());
    super::mutations::apply_group_selection(
        &state,
        &mut conversation,
        "group".into(),
        "first".into(),
    )
    .unwrap();
    assert_eq!(
        resolve_display(
            &conversation,
            runtime.context_measurement(&conversation.id).as_ref()
        )
        .reported_tokens,
        None
    );
    assert_eq!(conversation.context_state.cache_hit_rate, Some(0.9));
    assert!(runtime
        .report_context_tokens(&conversation.id, "new", 99_000)
        .is_none());
}

#[test]
fn image_request_estimates_respect_model_detail_without_changing_character_shares() {
    use super::context::measure_request_segments;
    use base64::Engine as _;
    let mut png = std::io::Cursor::new(Vec::new());
    image::DynamicImage::new_rgb8(2048, 2048)
        .write_to(&mut png, image::ImageFormat::Png)
        .unwrap();
    let url = format!(
        "data:image/png;base64,{}",
        base64::engine::general_purpose::STANDARD.encode(png.into_inner())
    );
    for (model, detail, expected) in [
        ("gpt-4o", "low", 85),
        ("gpt-4o", "high", 765),
        ("gpt-5.5", "low", 308),
        ("gpt-5.5", "high", 3000),
        ("gpt-5.5", "original", 4916),
        ("gpt-5.4-mini", "low", 4916),
        ("gpt-5.4-mini", "high", 3000),
        ("gpt-5.4-mini", "original", 4916),
    ] {
        let plain = serde_json::json!({"role":"user","content":[{"type":"text","text":"inspect"}]});
        let mut request = plain.clone();
        request["content"]
            .as_array_mut()
            .unwrap()
            .push(serde_json::json!({"type":"image_url","image_url":{"url":url,"detail":detail}}));
        let before = measure_request_segments(&[plain], &[], None, model);
        let after = measure_request_segments(&[request], &[], None, model);
        let before = before
            .iter()
            .find(|segment| segment.id == "conversation")
            .unwrap();
        let after = after
            .iter()
            .find(|segment| segment.id == "conversation")
            .unwrap();
        assert_eq!(after.chars, before.chars, "{model}/{detail}");
        assert_eq!(
            after.estimated_tokens - before.estimated_tokens,
            expected,
            "{model}/{detail}"
        );
    }
}

#[test]
fn image_request_estimates_use_model_detail_budgets_for_unknown_dimensions() {
    use super::context::measure_request_segments;
    for (model, detail, expected) in [
        ("gpt-4o", "low", 85),
        ("gpt-4o", "high", 1445),
        ("gpt-5.5", "low", 308),
        ("gpt-5.5", "high", 3000),
        ("gpt-5.5", "original", 12000),
        ("gpt-5.5", "auto", 12000),
        ("gpt-5.4", "auto", 3000),
        ("gpt-5.4", "original", 12000),
        ("gpt-6-astra", "original", 36000),
    ] {
        for url in [
            "https://example.invalid/image.png",
            "data:image/png;base64,invalid!",
        ] {
            let plain = serde_json::json!({"role":"user","content":[]});
            let request = serde_json::json!({"role":"user","content":[
                {"type":"image_url","image_url":{"url":url,"detail":detail}}
            ]});
            let before = measure_request_segments(&[plain], &[], None, model);
            let after = measure_request_segments(&[request], &[], None, model);
            let before = before
                .iter()
                .find(|segment| segment.id == "conversation")
                .unwrap();
            let after = after
                .iter()
                .find(|segment| segment.id == "conversation")
                .unwrap();
            assert_eq!(after.chars, before.chars);
            assert_eq!(
                after.estimated_tokens - before.estimated_tokens,
                expected,
                "{model}/{detail}"
            );
        }
    }
}

#[test]
fn image_request_estimates_count_supported_image_blocks_once() {
    use super::context::measure_request_segments;
    use base64::Engine as _;
    let mut png = std::io::Cursor::new(Vec::new());
    image::DynamicImage::new_rgb8(1024, 1024)
        .write_to(&mut png, image::ImageFormat::Png)
        .unwrap();
    let data = base64::engine::general_purpose::STANDARD.encode(png.into_inner());
    let url = format!("data:image/png;base64,{data}");
    let plain = serde_json::json!({"role":"user","content":[]});
    let before = measure_request_segments(&[plain], &[], None, "gpt-5.5");
    let before = before
        .iter()
        .find(|segment| segment.id == "conversation")
        .unwrap();
    for block in [
        serde_json::json!({"type":"image_url","image_url":{"url":url,"detail":"high"}}),
        serde_json::json!({"type":"input_image","image_url":url,"detail":"high"}),
        serde_json::json!({"type":"image","source":{"type":"base64","media_type":"image/png","data":data},"detail":"high"}),
        serde_json::json!({"type":"image","data":data,"mimeType":"image/png","detail":"high"}),
    ] {
        let request = serde_json::json!({"role":"user","content":[block]});
        let measured = measure_request_segments(&[request], &[], None, "gpt-5.5");
        let after = measured
            .iter()
            .find(|segment| segment.id == "conversation")
            .unwrap();
        assert_eq!(after.chars, before.chars);
        assert_eq!(after.estimated_tokens - before.estimated_tokens, 1229);
    }
}

#[test]
fn image_patch_estimates_fit_dimensions_before_budget_and_preserve_original() {
    assert_eq!(
        estimate_image_tokens(None, "gpt-5.5", Some((4096, 512)), Some("high")),
        615
    );
    assert_eq!(
        estimate_image_tokens(None, "gpt-6-astra", Some((4096, 512)), Some("high")),
        2458
    );
    assert_eq!(
        estimate_image_tokens(None, "gpt-5.5", Some((6400, 6400)), Some("original")),
        12000
    );
    assert_eq!(
        estimate_image_tokens(None, "gpt-6-astra", Some((6400, 6400)), Some("original")),
        48000
    );
    assert_eq!(
        estimate_image_tokens(None, "gpt-5.5", Some((1, 100_000)), Some("high")),
        77
    );
}

// Behavior only: levels come from a provider override, never from catalog entries that
// change on every model-database refresh.
#[test]
fn resolve_thinking_validates_stored_levels_and_picks_a_default() {
    let mut provider = test_provider("test", "Test", vec!["with-high", "no-high", "plain"]);
    let efforts = |levels: &[&str]| crate::settings::ModelInfo {
        reasoning_efforts: Some(levels.iter().map(|level| level.to_string()).collect()),
        ..Default::default()
    };
    provider
        .model_overrides
        .insert("with-high".into(), efforts(&["low", "high"]));
    provider
        .model_overrides
        .insert("no-high".into(), efforts(&["low", "medium", "xhigh"]));
    provider.model_overrides.insert(
        "plain".into(),
        crate::settings::ModelInfo {
            capabilities: Some(crate::settings::ModelCapabilities {
                reasoning: Some(false),
                ..Default::default()
            }),
            ..Default::default()
        },
    );
    let resolve = |level, model| resolve_thinking(level, true, Some(&provider), model);

    assert_eq!(
        resolve(None, "with-high").unwrap(),
        (true, Some("high".into()))
    );
    assert_eq!(
        resolve(None, "no-high").unwrap(),
        (true, Some("xhigh".into()))
    );
    assert_eq!(
        resolve(Some("medium"), "no-high").unwrap(),
        (true, Some("medium".into()))
    );
    assert!(resolve(Some("high"), "no-high")
        .unwrap_err()
        .contains("不支持思考强度"));
    // Non-reasoning models ignore any stored choice, including Off.
    assert_eq!(resolve(Some("off"), "plain").unwrap(), (true, None));
}
#[test]
fn maintenance_review_deleting_pending_history_boundary_keeps_handoff_sendable() {
    let mut conversation = test_conversation_with_messages(vec![
        test_chat_message("user_a", "user", "question A", 1),
        test_chat_message("answer_a", "assistant", "answer A", 2),
    ]);
    conversation.agent_runtime.kind = crate::chat::types::AgentRuntimeKind::External;
    conversation.agent_runtime.external_agent_id = Some("claude".into());
    conversation.external_history = Some(crate::chat::types::ExternalHistoryTransition::new(
        &conversation,
        crate::chat::types::ExternalHistoryMethod::Replay,
    ));
    remove_assistant_answer(&mut conversation, "answer_a").unwrap();
    conversation
        .messages
        .push(test_chat_message("user_b", "user", "question B", 3));
    let prompt = crate::external_agents::prompt::compose_history_handoff(
        &conversation,
        crate::external_agents::prompt::compose_external_prompt_passthrough("question B"),
        "question B",
    )
    .expect("deleting a displayed answer must not block a branch's first send");
    assert!(prompt.full_prompt.contains("question A"));
    assert!(!prompt.full_prompt.contains("answer A"));
    assert_eq!(prompt.full_prompt.matches("question B").count(), 1);
}

#[test]
fn maintenance_review_history_deletion_rejects_old_delivery_receipts() {
    use crate::chat::types::{
        ExternalHistoryDelivery, ExternalHistoryMethod, ExternalHistoryTransition,
    };
    for removed in ["answer_a", "answer_b"] {
        let mut conversation = test_conversation_with_messages(vec![
            test_chat_message("user_a", "user", "question A", 1),
            test_chat_message("answer_a", "assistant", "answer A", 2),
            test_chat_message("user_b", "user", "question B", 3),
            test_chat_message("answer_b", "assistant", "answer B", 4),
        ]);
        conversation.agent_runtime.kind = crate::chat::types::AgentRuntimeKind::External;
        conversation.agent_runtime.external_agent_id = Some("claude".into());
        let mut history =
            ExternalHistoryTransition::new(&conversation, ExternalHistoryMethod::NativeRewind);
        let attempt = crate::external_agents::session::HistoryAttempt {
            transition_id: history.id.clone(),
            native_id: "old-native".into(),
            attempt_id: "old-attempt".into(),
            generation: 1,
        };
        history.delivery = ExternalHistoryDelivery::MayHaveSent {
            native_id: attempt.native_id.clone(),
            attempt_id: attempt.attempt_id.clone(),
            generation: 1,
        };
        let delivery = history.delivery.clone();
        conversation.external_history = Some(history);
        remove_assistant_answer(&mut conversation, removed).unwrap();
        crate::external_agents::session::settle_history_delivery(&mut conversation, &attempt);
        let history = conversation
            .external_history
            .as_ref()
            .expect("old receipt cannot settle edited history");
        assert_ne!(history.id, attempt.transition_id);
        assert_eq!(history.method, ExternalHistoryMethod::Replay);
        assert_eq!(history.delivery, delivery);
        assert!(history
            .prefix(&conversation)
            .unwrap()
            .iter()
            .all(|message| message.id != removed));
    }
}

#[test]
fn explicit_answer_survives_storage_normalization() {
    let segment = ChatMessageSegment {
        id: "answer".into(),
        kind: ChatMessageSegmentKind::Text,
        phase: ChatMessageSegmentPhase::Answer,
        order: 1,
        step_number: None,
        round: None,
        text: Some("Complete answer".into()),
        tool_call_id: None,
    };
    let segments = normalize_assistant_segments("Complete answer", None, &[], vec![segment]);
    assert_eq!(segments.len(), 1);
    assert_eq!(
        content_from_segments(&segments).as_deref(),
        Some("Complete answer")
    );
    let saved = serde_json::to_string(&segments).unwrap();
    let restored: Vec<ChatMessageSegment> = serde_json::from_str(&saved).unwrap();
    assert_eq!(restored[0].phase, ChatMessageSegmentPhase::Answer);
}

#[test]
fn completed_answer_promotion_distinguishes_handoffs_from_settled_or_substantive_answers() {
    use super::messages::{is_substantive_answer_text, promote_completed_answer_segments};

    assert!(!is_substantive_answer_text("Audit handed off."));
    assert!(!is_substantive_answer_text(
        "我已派出两个子代理分别检查前端和后端，等结果返回后统一汇总。"
    ));
    assert!(is_substantive_answer_text(
        "### 会唤醒 Bot 的方式\n\n| 唤醒方式 | 说明 |\n| --- | --- |\n| 手动消息 | 直接唤醒 |"
    ));
    assert!(is_substantive_answer_text(
        "共有两类：\n- 主人直接发消息\n- 跨 Bot 提问或移交"
    ));

    let make_segments = |text: &str| {
        vec![
            ChatMessageSegment {
                id: "seg_1000".into(),
                kind: ChatMessageSegmentKind::Text,
                phase: ChatMessageSegmentPhase::ToolLoop,
                order: 1000,
                step_number: Some(1),
                round: Some(1),
                text: Some("Let me check the scout results.".into()),
                tool_call_id: None,
            },
            ChatMessageSegment {
                id: "seg_1001".into(),
                kind: ChatMessageSegmentKind::Text,
                phase: ChatMessageSegmentPhase::Plain,
                order: 1001,
                step_number: Some(2),
                round: Some(2),
                text: Some(text.into()),
                tool_call_id: None,
            },
        ]
    };

    // Brief interim handoff while background jobs still run stays Plain so UI folds it later.
    let mut handoff = make_segments("Audit handed off.");
    let promoted = promote_completed_answer_segments(&mut handoff, &[], "Audit handed off.", true);
    assert!(promoted.is_empty());
    assert_eq!(handoff[0].phase, ChatMessageSegmentPhase::ToolLoop);
    assert_eq!(handoff[1].phase, ChatMessageSegmentPhase::Plain);

    // Settled turn with no background jobs pending becomes Answer even when concise.
    let mut settled = make_segments("Done.");
    let promoted = promote_completed_answer_segments(&mut settled, &[], "Done.", false);
    assert_eq!(promoted.len(), 1);
    assert!(promoted[0].text.is_none());
    assert_eq!(settled[0].phase, ChatMessageSegmentPhase::ToolLoop);
    assert_eq!(settled[1].phase, ChatMessageSegmentPhase::Answer);

    // Substantive structured report while a background job still runs is also preserved as Answer.
    let table_reply =
        "枳萌，一共有 5 类路径：\n\n| 唤醒方式 | 具体入口 |\n| --- | --- |\n| 发消息 | 输入框 |";
    let mut substantive = make_segments(table_reply);
    let promoted = promote_completed_answer_segments(&mut substantive, &[], table_reply, true);
    assert_eq!(promoted.len(), 1);
    assert_eq!(substantive[0].phase, ChatMessageSegmentPhase::ToolLoop);
    assert_eq!(substantive[1].phase, ChatMessageSegmentPhase::Answer);

    // A candidate Plain draft superseded by a later tool round stays Plain so Worked folds it,
    // while an answer separated by user_follow_up is preserved alongside the final answer.
    let mut grep = test_tool_record("call_grep", "native", 2, ToolCallStatus::Success);
    grep.name = "grep".into();
    let mut follow_up = test_tool_record("call_follow_up", "native", 3, ToolCallStatus::Success);
    follow_up.name = crate::chat::agent_presentation::FOLLOW_UP_TOOL_NAME.into();
    let mut edit = test_tool_record("call_edit", "native", 4, ToolCallStatus::Success);
    edit.name = "edit".into();
    let mut multi_part = vec![
        ChatMessageSegment {
            id: "seg_1".into(),
            kind: ChatMessageSegmentKind::Text,
            phase: ChatMessageSegmentPhase::Plain,
            order: 1,
            step_number: Some(1),
            round: Some(1),
            text: Some("Superseded pre-tool draft".into()),
            tool_call_id: None,
        },
        ChatMessageSegment {
            id: "seg_2".into(),
            kind: ChatMessageSegmentKind::Tool,
            phase: ChatMessageSegmentPhase::ToolLoop,
            order: 2,
            step_number: Some(2),
            round: Some(2),
            text: None,
            tool_call_id: Some("call_grep".into()),
        },
        ChatMessageSegment {
            id: "seg_3".into(),
            kind: ChatMessageSegmentKind::Text,
            phase: ChatMessageSegmentPhase::Plain,
            order: 3,
            step_number: Some(2),
            round: Some(2),
            text: Some("文件看过了。".into()),
            tool_call_id: None,
        },
        ChatMessageSegment {
            id: "seg_4".into(),
            kind: ChatMessageSegmentKind::Tool,
            phase: ChatMessageSegmentPhase::ToolLoop,
            order: 4,
            step_number: Some(3),
            round: Some(3),
            text: None,
            tool_call_id: Some("call_follow_up".into()),
        },
        ChatMessageSegment {
            id: "seg_5".into(),
            kind: ChatMessageSegmentKind::Tool,
            phase: ChatMessageSegmentPhase::ToolLoop,
            order: 5,
            step_number: Some(4),
            round: Some(4),
            text: None,
            tool_call_id: Some("call_edit".into()),
        },
        ChatMessageSegment {
            id: "seg_6".into(),
            kind: ChatMessageSegmentKind::Text,
            phase: ChatMessageSegmentPhase::Plain,
            order: 6,
            step_number: Some(4),
            round: Some(4),
            text: Some("README 也改了。".into()),
            tool_call_id: None,
        },
    ];
    let promoted = promote_completed_answer_segments(
        &mut multi_part,
        &[grep, follow_up, edit],
        "README 也改了。",
        false,
    );
    assert_eq!(promoted.len(), 2);
    assert_eq!(
        multi_part[0].phase,
        ChatMessageSegmentPhase::Plain,
        "superseded pre-tool draft must stay Plain so UI folds it into Worked"
    );
    assert_eq!(multi_part[2].phase, ChatMessageSegmentPhase::Answer);
    assert_eq!(multi_part[5].phase, ChatMessageSegmentPhase::Answer);
}

#[tokio::test]
async fn bot_irreversible_approval_is_once_even_with_a_prior_tool_grant() {
    use super::interaction::{chat_confirm_tool_call, request_bot_tool_approval};
    use crate::chat::protocol::{register_run, ChatPendingInteractionSnapshot};
    use crate::state::{test_app_state, AppState};
    use tauri::Manager;

    let app = tauri::test::mock_app();
    let temp = tempfile::tempdir().unwrap();
    app.manage(test_app_state());
    app.manage(crate::bots::Bots::load(temp.path().join("bots")).unwrap());
    let app = app.handle();
    let state = app.state::<AppState>();
    let bots = crate::bots::service(app);
    let (bot, _) = bots
        .store
        .create_bot(crate::bots::types::BotCreateInput {
            name: "审批测试".into(),
            ..Default::default()
        })
        .unwrap();
    let generation = state.chat_runtime().begin_generation("conv");
    register_run(app, "conv", "run", "message", 0);
    let record = serde_json::from_value(serde_json::json!({
        "id":"call", "name":"bash", "source":"native", "status":"pending",
        "arguments":"{\"command\":\"ls\"}"
    }))
    .unwrap();
    let signature = "native:bash";
    let ordinary = request_bot_tool_approval(
        app,
        &state,
        "conv",
        "run",
        generation,
        &record,
        "ordinary",
        &bot.id,
        Some(signature),
        false,
    );
    tokio::pin!(ordinary);
    assert!(futures::poll!(ordinary.as_mut()).is_pending());
    chat_confirm_tool_call(
        app.clone(),
        state.clone(),
        "ordinary".into(),
        true,
        Some(true),
        None,
    )
    .unwrap();
    assert!(ordinary.await);
    assert_eq!(
        bots.store
            .get_bot(&bot.id)
            .unwrap()
            .tool_policy
            .allowed_tools,
        [signature]
    );

    let irreversible = serde_json::from_value(serde_json::json!({
        "id":"call-2", "name":"bash", "source":"native", "status":"pending",
        "arguments":"{\"command\":\"git reset --hard\"}"
    }))
    .unwrap();
    let approval = request_bot_tool_approval(
        app,
        &state,
        "conv",
        "run",
        generation,
        &irreversible,
        "once",
        &bot.id,
        Some(signature),
        true,
    );
    tokio::pin!(approval);
    assert!(futures::poll!(approval.as_mut()).is_pending());
    let pending = state
        .chat_protocol()
        .running_snapshot("conv", "run", "message")
        .unwrap()
        .pending_interactions;
    assert!(matches!(pending.as_slice(),
        [ChatPendingInteractionSnapshot::ToolApprovalRequested { sensitivity, arguments_preview, .. }]
            if sensitivity == "once" && arguments_preview.starts_with("Security warning: 不可逆外部操作，请核对草稿内容后再放行\n")
            && arguments_preview.contains("git reset --hard")
    ));
    chat_confirm_tool_call(
        app.clone(),
        state.clone(),
        "once".into(),
        true,
        Some(true),
        None,
    )
    .unwrap();
    assert!(approval.await);
    assert_eq!(
        bots.store
            .get_bot(&bot.id)
            .unwrap()
            .tool_policy
            .allowed_tools,
        [signature]
    );
}
