use std::fs;
use std::path::{Path, PathBuf};

use kivio::bots::types::{
    BotAvatar, BotConnectorKind, BotConnectorSessionRouting, BotItemLinkKind, BotItemStatus,
    BotTemplateCategory, TidyUpFrequency, BOT_KICKOFF_PREFIX,
};
use kivio::chat::protocol::{
    ChatAskUserOptionPayload, ChatAskUserPromptPayload, ChatAskUserQuestionPayload,
    ChatCompactionBoundaryPayload, ChatCompactionSnapshot, ChatContextClearBoundaryPayload,
    ChatContextStatePayload, ChatContextSummaryPayload, ChatContextUsagePayload,
    ChatContextUsageSegmentPayload, ChatConversationEvent, ChatConversationEventEnvelope,
    ChatFileLedgerPayload, ChatGoalCriterionPayload, ChatGoalStatePayload, ChatGoalStatus,
    ChatHistoryCursor, ChatHistoryReplay, ChatPendingInteractionSnapshot, ChatPlanMode,
    ChatPlanStatePayload, ChatPlanStatus, ChatProtocolEvent, ChatProtocolScope,
    ChatRetryStatusPayload, ChatRevisionPatch, ChatRunCursor, ChatRunEvent, ChatRunEventEnvelope,
    ChatRunRecoveryMetadata, ChatRunSnapshot, ChatRunStatus, ChatRunSync, ChatSegmentKind,
    ChatSegmentPayload, ChatSegmentPhase, ChatSubagentSnapshot, ChatSyncRequest, ChatSyncResult,
    ChatTerminalSnapshot, ChatTodoItemPayload, ChatTodoStatePayload, ChatTodoStatus,
    ChatToolArtifactPayload, ChatToolPayload, ChatWarningSnapshot, CHAT_PROTOCOL_VERSION,
};
use kivio::chat::sub_agent::{
    registry::AgentStatus,
    view::{
        SubagentActivity, SubagentActivityKind, SubagentIrcMessage, SubagentRoster,
        SubagentSendReceipt, SubagentTranscriptCursor, SubagentTranscriptEntry,
        SubagentTranscriptKind, SubagentTranscriptPage, SubagentView,
    },
};
use kivio::external_agents::types::{CapabilitySupport, ProviderCapabilities};
use schemars::schema_for;
use serde_json::Value;
use ts_rs::{Config, TS};

fn generated_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("src-tauri must have a parent")
        .join("src/generated")
}

fn typescript() -> String {
    let config = Config::default().with_large_int("number");
    let declarations = [
        CapabilitySupport::decl(&config),
        ProviderCapabilities::decl(&config),
        AgentStatus::decl(&config),
        SubagentView::decl(&config),
        SubagentRoster::decl(&config),
        SubagentTranscriptCursor::decl(&config),
        SubagentTranscriptKind::decl(&config),
        SubagentTranscriptEntry::decl(&config),
        SubagentTranscriptPage::decl(&config),
        SubagentSendReceipt::decl(&config),
        SubagentIrcMessage::decl(&config),
        SubagentActivityKind::decl(&config),
        SubagentActivity::decl(&config),
        ChatProtocolScope::decl(&config),
        kivio::chat::protocol::SubagentTimelineStatus::decl(&config),
        kivio::chat::protocol::SubagentTimelineEntry::decl(&config),
        ChatSegmentKind::decl(&config),
        ChatSegmentPhase::decl(&config),
        ChatSegmentPayload::decl(&config),
        ChatToolArtifactPayload::decl(&config),
        ChatToolPayload::decl(&config),
        ChatContextUsagePayload::decl(&config),
        ChatRunRecoveryMetadata::decl(&config),
        ChatTodoStatus::decl(&config),
        ChatTodoItemPayload::decl(&config),
        ChatTodoStatePayload::decl(&config),
        ChatPlanMode::decl(&config),
        ChatPlanStatus::decl(&config),
        ChatPlanStatePayload::decl(&config),
        ChatGoalStatus::decl(&config),
        ChatGoalCriterionPayload::decl(&config),
        ChatGoalStatePayload::decl(&config),
        ChatCompactionBoundaryPayload::decl(&config),
        ChatContextClearBoundaryPayload::decl(&config),
        ChatContextUsageSegmentPayload::decl(&config),
        ChatFileLedgerPayload::decl(&config),
        ChatContextSummaryPayload::decl(&config),
        kivio::chat::types::TurnModelSelection::decl(&config),
        kivio::chat::types::TurnModel::decl(&config),
        kivio::chat::turn_diff::TurnDiffFile::decl(&config),
        kivio::chat::turn_diff::TurnDiffSummary::decl(&config),
        ChatContextStatePayload::decl(&config),
        ChatAskUserOptionPayload::decl(&config),
        ChatAskUserQuestionPayload::decl(&config),
        ChatAskUserPromptPayload::decl(&config),
        ChatRetryStatusPayload::decl(&config),
        ChatRunEvent::decl(&config),
        ChatRunEventEnvelope::decl(&config),
        ChatConversationEvent::decl(&config),
        ChatConversationEventEnvelope::decl(&config),
        ChatProtocolEvent::decl(&config),
        ChatRunStatus::decl(&config),
        ChatSubagentSnapshot::decl(&config),
        ChatCompactionSnapshot::decl(&config),
        ChatPendingInteractionSnapshot::decl(&config),
        ChatWarningSnapshot::decl(&config),
        ChatTerminalSnapshot::decl(&config),
        ChatRunSnapshot::decl(&config),
        ChatRunCursor::decl(&config),
        ChatHistoryCursor::decl(&config),
        ChatRevisionPatch::decl(&config),
        ChatHistoryReplay::decl(&config),
        ChatSyncRequest::decl(&config),
        ChatRunSync::decl(&config),
        ChatSyncResult::decl(&config),
    ];
    format!(
        "// @generated by `npm run protocol:generate`; do not edit.\n\
         export const CHAT_PROTOCOL_VERSION = {CHAT_PROTOCOL_VERSION} as const\n\n\
         export type JsonValue = unknown\n\n{}\n",
        declarations
            .into_iter()
            .map(|declaration| {
                let declaration = declaration
                    .lines()
                    .map(str::trim_end)
                    .collect::<Vec<_>>()
                    .join("\n");
                format!("export {declaration}")
            })
            .collect::<Vec<_>>()
            .join("\n\n")
    )
}

fn bots_typescript(config: &Config) -> String {
    let declarations = [
        BotAvatar::decl(config),
        TidyUpFrequency::decl(config),
        BotConnectorKind::decl(config),
        BotConnectorSessionRouting::decl(config),
        BotTemplateCategory::decl(config),
        BotItemStatus::decl(config),
        BotItemLinkKind::decl(config),
    ]
    .into_iter()
    .map(|declaration| format!("export {declaration}"))
    .collect::<Vec<_>>()
    .join("\n\n");
    let prefix = serde_json::to_string(BOT_KICKOFF_PREFIX).expect("serialize bot kickoff prefix");
    format!(
        "// @generated by `npm run protocol:generate`; do not edit.\n\
         export const BOT_KICKOFF_PREFIX = {prefix} as const\n\n{declarations}\n"
    )
}

fn close_objects(value: &mut Value) {
    match value {
        Value::Object(object) => {
            if object.contains_key("properties")
                || object.get("type").and_then(Value::as_str) == Some("object")
            {
                object.insert("additionalProperties".to_string(), Value::Bool(false));
            }
            for child in object.values_mut() {
                close_objects(child);
            }
        }
        Value::Array(items) => {
            for item in items {
                close_objects(item);
            }
        }
        _ => {}
    }
}

fn constrain_protocol_versions(value: &mut Value) {
    match value {
        Value::Object(object) => {
            if let Some(properties) = object.get_mut("properties").and_then(Value::as_object_mut) {
                if properties.contains_key("protocolVersion") {
                    properties.insert(
                        "protocolVersion".to_string(),
                        serde_json::json!({ "type": "integer", "const": CHAT_PROTOCOL_VERSION }),
                    );
                }
            }
            for child in object.values_mut() {
                constrain_protocol_versions(child);
            }
        }
        Value::Array(items) => {
            for item in items {
                constrain_protocol_versions(item);
            }
        }
        _ => {}
    }
}

fn merge_flattened_envelope(schema: &mut Value, scope: &str) {
    let Some(object) = schema.as_object_mut() else {
        return;
    };
    let Some(mut common) = object
        .remove("properties")
        .and_then(|value| value.as_object().cloned())
    else {
        return;
    };
    common.insert(
        "protocolVersion".to_string(),
        serde_json::json!({ "type": "integer", "const": CHAT_PROTOCOL_VERSION }),
    );
    common.insert(
        "scope".to_string(),
        serde_json::json!({ "type": "string", "const": scope }),
    );
    let common_required = object
        .remove("required")
        .and_then(|value| value.as_array().cloned())
        .unwrap_or_default();
    if let Some(variants) = object.get_mut("oneOf").and_then(Value::as_array_mut) {
        for variant in variants {
            let Some(variant) = variant.as_object_mut() else {
                continue;
            };
            let properties = variant
                .entry("properties")
                .or_insert_with(|| Value::Object(Default::default()));
            if let Some(properties) = properties.as_object_mut() {
                for (name, value) in &common {
                    properties.insert(name.clone(), value.clone());
                }
            }
            let required = variant
                .entry("required")
                .or_insert_with(|| Value::Array(Vec::new()));
            if let Some(required) = required.as_array_mut() {
                for name in &common_required {
                    if !required.contains(name) {
                        required.push(name.clone());
                    }
                }
            }
        }
    }
    object.remove("type");
    object.remove("unevaluatedProperties");
    object.remove("additionalProperties");
}

fn schema() -> String {
    let mut schema = serde_json::to_value(schema_for!(ChatProtocolEvent))
        .expect("chat protocol schema must serialize");
    if let Some(definitions) = schema.get_mut("$defs").and_then(Value::as_object_mut) {
        if let Some(run) = definitions.get_mut("ChatRunEventEnvelope") {
            merge_flattened_envelope(run, "run");
        }
        if let Some(conversation) = definitions.get_mut("ChatConversationEventEnvelope") {
            merge_flattened_envelope(conversation, "conversation");
        }
    }
    close_objects(&mut schema);
    constrain_protocol_versions(&mut schema);
    format!(
        "{}\n",
        serde_json::to_string_pretty(&schema).expect("chat protocol schema must encode")
    )
}

fn sync_schema() -> String {
    let mut schema =
        serde_json::to_value(schema_for!(ChatSyncResult)).expect("chat sync schema must serialize");
    if let Some(definitions) = schema.get_mut("$defs").and_then(Value::as_object_mut) {
        if let Some(run) = definitions.get_mut("ChatRunEventEnvelope") {
            merge_flattened_envelope(run, "run");
        }
    }
    close_objects(&mut schema);
    constrain_protocol_versions(&mut schema);
    format!(
        "{}\n",
        serde_json::to_string_pretty(&schema).expect("chat sync schema must encode")
    )
}

fn write_or_check(path: &Path, expected: &str, check: bool) -> Result<(), String> {
    if check {
        let actual = fs::read_to_string(path).map_err(|_| {
            format!(
                "{} is missing; run npm run protocol:generate",
                path.display()
            )
        })?;
        if actual != expected {
            return Err(format!(
                "{} is stale; run npm run protocol:generate",
                path.display()
            ));
        }
        return Ok(());
    }
    fs::write(path, expected).map_err(|error| format!("write {}: {error}", path.display()))
}

fn verify_strict_deserialization() {
    let valid = serde_json::json!({
        "protocolVersion": CHAT_PROTOCOL_VERSION,
        "scope": "run",
        "conversationId": "conversation",
        "runId": "run",
        "messageId": "message",
        "seq": 1,
        "baseRevision": 0,
        "type": "run_started",
        "recovery": null
    });
    serde_json::from_value::<ChatProtocolEvent>(valid.clone())
        .expect("generated run event must deserialize");
    let mut invalid = valid;
    invalid
        .as_object_mut()
        .expect("wire sample is an object")
        .insert("unexpected".to_string(), Value::Bool(true));
    assert!(
        serde_json::from_value::<ChatProtocolEvent>(invalid).is_err(),
        "protocol objects must reject additional fields"
    );
}

fn main() {
    verify_strict_deserialization();
    let check = std::env::args().any(|argument| argument == "--check");
    let directory = generated_dir();
    if !check {
        fs::create_dir_all(&directory).expect("create generated protocol directory");
    }
    let config = Config::default().with_large_int("number");
    use kivio::chat::media_station::*;
    let media = [
        MediaKind::decl(&config),
        MediaStatus::decl(&config),
        MediaRequest::decl(&config),
        MediaOutput::decl(&config),
        MediaJob::decl(&config),
        MediaDeleteFailure::decl(&config),
        MediaDeleteResult::decl(&config),
    ]
    .into_iter()
    .map(|d| format!("export {d}"))
    .collect::<Vec<_>>()
    .join("\n\n");
    let media = format!("// @generated by `npm run protocol:generate`; do not edit.\n{media}\n");
    use kivio::backup::webdav::*;
    let webdav = [
        WebDavConfig::decl(&config),
        WebDavConfigInput::decl(&config),
        WebDavBackupKind::decl(&config),
        WebDavBackup::decl(&config),
        WebDavDownload::decl(&config),
    ]
    .into_iter()
    .map(|d| {
        format!("export {d}")
            .lines()
            .map(str::trim_end)
            .collect::<Vec<_>>()
            .join("\n")
    })
    .collect::<Vec<_>>()
    .join("\n\n");
    let webdav = format!("// @generated by `npm run protocol:generate`; do not edit.\n{webdav}\n");
    let results = [
        write_or_check(&directory.join("bots.ts"), &bots_typescript(&config), check),
        write_or_check(&directory.join("webdav.ts"), &webdav, check),
        write_or_check(&directory.join("mediaStation.ts"), &media, check),
        write_or_check(&directory.join("chatProtocol.ts"), &typescript(), check),
        write_or_check(
            &directory.join("chatProtocol.schema.json"),
            &schema(),
            check,
        ),
        write_or_check(
            &directory.join("chatSync.schema.json"),
            &sync_schema(),
            check,
        ),
    ];
    for result in results {
        if let Err(error) = result {
            eprintln!("{error}");
            std::process::exit(1);
        }
    }
}
