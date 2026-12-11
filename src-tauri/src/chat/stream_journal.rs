//! Run events that reached the chat projection. The run hub appends a coalesced
//! update before advancing its sequence or publishing it to a subscriber.

mod store;
pub(super) use store::TextReader;

use std::fs::{self, File};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Manager};

use super::protocol::{self, ChatRunEvent, ChatRunRecoveryMetadata, ChatRunSnapshot};
use super::{
    ChatMessageSegment, ChatMessageSegmentKind, ChatMessageSegmentPhase, Conversation,
    ToolCallRecord, ToolCallStatus,
};
use crate::mcp::types::ChatToolArtifact;

const SUFFIX: &str = ".stream.sqlite3";
const LEGACY_SUFFIX: &str = ".stream.jsonl";

#[derive(Serialize, Deserialize)]
struct Header {
    message_id: String,
    user_message_id: Option<String>,
    group: Option<ChatRunRecoveryMetadata>,
    provider_id: String,
    model: String,
    #[serde(default)]
    started_at: i64,
}

#[derive(Serialize, Deserialize)]
pub(super) struct CompactionCheckpoint {
    pub records: Option<(
        super::CompactionBoundaryRecord,
        super::ConversationContextSummary,
    )>,
    pub source_branch_id: String,
    pub source_anchor: Option<kivio_agent_sdk::agent::EntryId>,
    pub snapshot: kivio_agent_sdk::agent::SessionSnapshot,
}

#[derive(Serialize)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
enum RecordRef<'a> {
    Event(&'a ChatRunEvent),
    Artifacts(&'a [ChatToolArtifact]),
    HostMessage(&'a ToolCallRecord),
}

#[derive(Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
enum Record {
    Event(ChatRunEvent),
    Artifacts(Vec<ChatToolArtifact>),
    HostMessage(ToolCallRecord),
}

pub(super) struct StreamJournal {
    store: store::Store,
    failed: bool,
    on_failure: Option<Box<dyn FnOnce(String) + Send>>,
}

impl StreamJournal {
    pub(super) fn new<R: tauri::Runtime>(
        app: &AppHandle<R>,
        conversation: &Conversation,
        snapshot: ChatRunSnapshot,
        on_failure: impl FnOnce(String) + Send + 'static,
    ) -> Result<Self, String> {
        let path = journal_path(app, &conversation.id, &snapshot.message_id)?;
        let header = Header {
            message_id: snapshot.message_id.clone(),
            user_message_id: conversation
                .messages
                .iter()
                .rev()
                .find(|m| m.role == "user")
                .map(|m| m.id.clone()),
            group: snapshot.recovery.clone(),
            provider_id: conversation.provider_id.clone(),
            model: conversation.model.clone(),
            started_at: chrono::Utc::now().timestamp_millis(),
        };
        Ok(Self {
            store: store::Store::create(&path, header, snapshot)
                .map_err(|e| format!("Cannot start run history: {e}"))?,
            failed: false,
            on_failure: Some(Box::new(on_failure)),
        })
    }

    pub(super) fn text_reader(&self) -> Result<TextReader, String> {
        self.store
            .text_reader()
            .map_err(|e| format!("Opening committed run text failed: {e}"))
    }

    pub(super) fn has_failed(&self) -> bool {
        self.failed
    }

    pub(super) fn record_event(&mut self, event: &ChatRunEvent) -> Result<(), String> {
        // A secret-entry form is transient and cannot be answered after restart.
        if matches!(event, ChatRunEvent::UserPromptRequested { prompt, .. }
            if prompt.questions.iter().any(|q| q.is_secret == Some(true)))
        {
            return Ok(());
        }
        if matches!(
            event,
            ChatRunEvent::TextDelta { .. }
                | ChatRunEvent::ReasoningDelta { .. }
                | ChatRunEvent::TextSegmentReplaced { .. }
                | ChatRunEvent::StreamAttemptDiscarded { .. }
                | ChatRunEvent::ToolUpdated { .. }
                | ChatRunEvent::UserPromptRequested { .. }
                | ChatRunEvent::UserPromptResolved { .. }
                | ChatRunEvent::ToolApprovalRequested { .. }
                | ChatRunEvent::ToolApprovalWithdrawn { .. }
                | ChatRunEvent::TodoUpdated { .. }
                | ChatRunEvent::PlanUpdated { .. }
                | ChatRunEvent::CompactionUpdated { .. }
                | ChatRunEvent::SubagentUpdated { .. }
                | ChatRunEvent::RunCancelled { .. }
                | ChatRunEvent::RunCompleted { .. }
                | ChatRunEvent::RunFailed { .. }
        ) {
            self.append(RecordRef::Event(event))?;
        }
        Ok(())
    }

    pub(super) fn record_artifacts(
        &mut self,
        artifacts: &[ChatToolArtifact],
    ) -> Result<(), String> {
        if artifacts.is_empty() {
            return Ok(());
        }
        self.append(RecordRef::Artifacts(artifacts))
    }

    pub(super) fn record_host_message(&mut self, message: &ToolCallRecord) -> Result<(), String> {
        self.append(RecordRef::HostMessage(message))
    }

    pub(super) fn record_compaction(
        &mut self,
        checkpoint: &CompactionCheckpoint,
    ) -> Result<(), String> {
        if self.failed {
            return Err("Run history journal is unavailable".into());
        }
        self.store
            .checkpoint_compaction(checkpoint)
            .map_err(|error| format!("Writing compaction checkpoint failed: {error}"))
    }

    fn append(&mut self, record: RecordRef<'_>) -> Result<(), String> {
        if self.failed {
            return Err("Run history journal is unavailable".into());
        }
        self.store.append(record).map_err(|error| {
            self.failed = true;
            let error = format!("Writing run history journal failed: {error}");
            if let Some(on_failure) = self.on_failure.take() {
                on_failure(error.clone());
            }
            error
        })
    }
}

fn directory<R: tauri::Runtime>(app: &AppHandle<R>) -> Result<PathBuf, String> {
    app.path()
        .app_data_dir()
        .map(|path| path.join("conversations").join(".stream-drafts"))
        .map_err(|error| error.to_string())
}

pub(super) fn message_id_from_path<'a>(conversation_id: &str, path: &'a Path) -> Option<&'a str> {
    let name = path.file_name()?.to_str()?;
    let stem = name
        .strip_suffix(SUFFIX)
        .or_else(|| name.strip_suffix(LEGACY_SUFFIX))?;
    let (id, message_id) = stem.split_once('.')?;
    (id == conversation_id && valid_message_id(message_id)).then_some(message_id)
}

pub(super) fn pending_paths(app: &AppHandle) -> Result<Vec<(String, PathBuf)>, String> {
    let entries = match fs::read_dir(directory(app)?) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e.to_string()),
    };
    let mut paths = Vec::new();
    for entry in entries {
        let path = entry.map_err(|e| e.to_string())?.path();
        if let Some((id, _)) = path
            .file_name()
            .and_then(|s| s.to_str())
            .and_then(|s| s.split_once('.'))
        {
            if super::storage::validate_conversation_id(id).is_ok()
                && message_id_from_path(id, &path).is_some()
            {
                paths.push((id.to_owned(), path));
            }
        }
    }
    Ok(paths)
}

pub(super) fn find_artifact(
    app: &AppHandle,
    conversation_id: &str,
    artifact_id: &str,
) -> Option<ChatToolArtifact> {
    pending_paths(app)
        .unwrap_or_default()
        .into_iter()
        .filter(|(id, _)| id == conversation_id)
        .filter_map(|(_, path)| read(conversation_id, &path).ok())
        .find_map(|stream| {
            stream
                .artifacts
                .into_iter()
                .chain(
                    stream
                        .host_messages
                        .into_iter()
                        .flat_map(|tool| tool.artifacts),
                )
                .chain(
                    stream
                        .snapshot
                        .tools
                        .into_iter()
                        .flat_map(|tool| tool.artifacts)
                        .map(recovered_artifact),
                )
                .find(|artifact| artifact.id.as_deref() == Some(artifact_id))
        })
}

pub(super) fn clear_conversation(app: &AppHandle, conversation_id: &str) {
    for (_, path) in pending_paths(app)
        .unwrap_or_default()
        .into_iter()
        .filter(|(id, _)| id == conversation_id)
    {
        let _ = remove_path(&path);
    }
}

fn journal_path<R: tauri::Runtime>(
    app: &AppHandle<R>,
    conversation_id: &str,
    message_id: &str,
) -> Result<PathBuf, String> {
    super::storage::validate_conversation_id(conversation_id)?;
    if !valid_message_id(message_id) {
        return Err("Invalid reply message ID".into());
    }
    Ok(directory(app)?.join(format!("{conversation_id}.{message_id}{SUFFIX}")))
}

fn valid_message_id(message_id: &str) -> bool {
    message_id.starts_with("msg_")
        && message_id
            .bytes()
            .all(|ch| ch.is_ascii_alphanumeric() || b"_-".contains(&ch))
}

pub(super) fn remove_path(path: &Path) -> std::io::Result<()> {
    fs::remove_file(path)?;
    if path.extension().is_some_and(|ext| ext == "sqlite3") {
        for suffix in ["-shm", "-wal", "-journal"] {
            let mut sidecar = path.as_os_str().to_owned();
            sidecar.push(suffix);
            if let Err(e) = fs::remove_file(sidecar) {
                if e.kind() != std::io::ErrorKind::NotFound {
                    return Err(e);
                }
            }
        }
    }
    Ok(())
}

pub(crate) fn clear<R: tauri::Runtime>(
    app: &AppHandle<R>,
    conversation_id: &str,
    message_id: &str,
) {
    if let Ok(path) = journal_path(app, conversation_id, message_id) {
        let _ = remove_path(&path);
    }
}

pub(super) struct RecoveredStream {
    header: Header,
    snapshot: ChatRunSnapshot,
    artifacts: Vec<ChatToolArtifact>,
    host_messages: Vec<ToolCallRecord>,
    checkpoint: Option<CompactionCheckpoint>,
    boundaries: Vec<super::CompactionBoundaryRecord>,
}

pub(super) fn read(conversation_id: &str, path: &Path) -> Result<RecoveredStream, String> {
    let id = message_id_from_path(conversation_id, path).ok_or("Invalid stream journal path")?;
    let stream = if path.extension().is_some_and(|ext| ext == "sqlite3") {
        store::read(path).map_err(|e| e.to_string())?
    } else {
        read_legacy(conversation_id, path)?
    };
    if stream.header.message_id != id
        || stream.snapshot.conversation_id != conversation_id
        || stream.snapshot.message_id != id
    {
        return Err("Stream journal identity mismatch".into());
    }
    Ok(stream)
}

fn read_legacy(conversation_id: &str, path: &Path) -> Result<RecoveredStream, String> {
    let file = File::open(path).map_err(|e| e.to_string())?;
    let mut reader = BufReader::new(file);
    let mut line = Vec::new();
    reader
        .read_until(b'\n', &mut line)
        .map_err(|e| e.to_string())?;
    let header: Header = serde_json::from_slice(&line).map_err(|e| e.to_string())?;
    let mut snapshot = protocol::empty_run_snapshot(
        conversation_id,
        "",
        &header.message_id,
        0,
        header.group.clone(),
    );
    let mut artifacts = Vec::new();
    let mut host_messages = Vec::new();

    loop {
        line.clear();
        if reader
            .read_until(b'\n', &mut line)
            .map_err(|e| e.to_string())?
            == 0
        {
            break;
        }
        match serde_json::from_slice::<Record>(&line) {
            Ok(Record::Event(event)) => protocol::fold_snapshot(&mut snapshot, &event, true),
            Ok(Record::Artifacts(files)) => artifacts.extend(files),
            Ok(Record::HostMessage(message)) => host_messages.push(message),
            Err(_) if !line.ends_with(b"\n") => break, // A force-quit can tear the last line.
            Err(e) => return Err(e.to_string()),
        }
    }
    Ok(RecoveredStream {
        header,
        snapshot,
        artifacts,
        host_messages,
        checkpoint: None,
        boundaries: Vec::new(),
    })
}

impl RecoveredStream {
    pub(super) fn order(&self) -> (i64, u32) {
        (
            self.header.started_at,
            self.header
                .group
                .as_ref()
                .map_or(0, |group| group.arm_index),
        )
    }

    pub(super) fn merge(self, conversation: &mut Conversation) -> Result<bool, String> {
        let Self {
            header,
            snapshot,
            artifacts,
            host_messages,
            checkpoint,
            boundaries,
        } = self;
        let Some(anchor) = header.user_message_id.as_deref().and_then(|id| {
            conversation
                .messages
                .iter()
                .position(|message| message.id == id && message.role == "user")
        }) else {
            return Ok(false);
        };
        let added_model = header
            .group
            .as_ref()
            .filter(|group| group.active_arm_count == Some(1) && group.arm_index > 0);
        // Older writers left the journal behind after publishing the added answer.
        // Its absence from a later revision means the user has since removed it.
        if added_model.is_some()
            && matches!(&snapshot.terminal,
            Some(protocol::ChatTerminalSnapshot::RunCompleted { conversation_revision, .. })
                if conversation.revision >= *conversation_revision)
        {
            return Ok(false);
        }
        // Arm journals are independent. Recover their paths under the shared user anchor,
        // while the selected answer alone owns the conversation's context meter and boundary.
        let selected = header.group.as_ref().is_none_or(|group| {
            conversation
                .group_selections
                .get(&group.group_id)
                .map_or(group.arm_index == 0, |id| id == &header.message_id)
        });
        let has_checkpoint = checkpoint.is_some();
        if let Some(checkpoint) = checkpoint {
            let Some(stored) = conversation.builtin_history.as_ref() else {
                return Err("Compaction checkpoint requires canonical conversation history".into());
            };
            if stored.active_branch_id != checkpoint.source_branch_id {
                return Ok(false);
            }
            let source = checkpoint.snapshot.history();
            let current = stored.snapshot.history().active_path();
            let candidate = source.active_path();
            // A later tool draft already includes this exact compaction and its tail.
            if !current.starts_with(&candidate) {
                if header.group.is_none() && !candidate.starts_with(&current) {
                    return Err("Compaction checkpoint diverges from the saved conversation".into());
                }
                super::session_history::commit_completed_run(
                    conversation,
                    &header.message_id,
                    source,
                    checkpoint.source_anchor,
                    selected,
                )?;
            }
            if selected {
                super::commands::context::apply_run_compaction(
                    conversation,
                    boundaries,
                    checkpoint.records.map(|(_, summary)| summary),
                );
            }
        }
        if let Some(todo) = snapshot.todo_state {
            if todo.updated_at >= conversation.agent_todo_state.updated_at {
                use super::{AgentTodoItem, AgentTodoState, AgentTodoStatus};
                use protocol::ChatTodoStatus;
                conversation.agent_todo_state = AgentTodoState {
                    updated_at: todo.updated_at,
                    items: todo
                        .items
                        .into_iter()
                        .map(|item| AgentTodoItem {
                            id: item.id,
                            content: item.content,
                            description: item.description,
                            status: match item.status {
                                ChatTodoStatus::Pending => AgentTodoStatus::Pending,
                                ChatTodoStatus::InProgress => AgentTodoStatus::InProgress,
                                ChatTodoStatus::Completed => AgentTodoStatus::Completed,
                                ChatTodoStatus::Cancelled => AgentTodoStatus::Cancelled,
                            },
                            blocks: item.blocks,
                            blocked_by: item.blocked_by,
                            owner: item.owner,
                        })
                        .collect(),
                };
            }
        }

        if let Some(plan) = snapshot.plan_state {
            use super::{AgentPlanMode, AgentPlanState, AgentPlanStatus};
            use protocol::{ChatPlanMode, ChatPlanStatus};
            if plan.updated_at >= conversation.agent_plan_state.updated_at {
                conversation.agent_plan_state = AgentPlanState {
                    document: plan.document,
                    mode: match plan.mode {
                        ChatPlanMode::Act => AgentPlanMode::Act,
                        ChatPlanMode::Plan => AgentPlanMode::Plan,
                    },
                    status: match plan.status {
                        ChatPlanStatus::Empty => AgentPlanStatus::Empty,
                        ChatPlanStatus::Draft => AgentPlanStatus::Draft,
                        ChatPlanStatus::Approved => AgentPlanStatus::Approved,
                    },
                    plan: plan.plan,
                    updated_at: plan.updated_at,
                };
            }
        }
        if let Some(protocol::ChatCompactionSnapshot::CompactionUpdated {
            boundary: Some(boundary),
            ..
        }) = snapshot.compaction.filter(|_| selected && !has_checkpoint)
        {
            let state = &mut conversation.context_state;
            if !state
                .compaction_boundaries
                .iter()
                .any(|item| item.id == boundary.id)
            {
                state.compression_count = state.compression_count.saturating_add(1);
                state.last_compressed_at = state.last_compressed_at.max(Some(boundary.created_at));
                state
                    .compaction_boundaries
                    .push(super::CompactionBoundaryRecord {
                        id: boundary.id,
                        source_until_message_id: boundary.source_until_message_id,
                        display_after_message_id: boundary.display_after_message_id,
                        token_estimate_before: boundary.token_estimate_before as usize,
                        token_estimate_after: boundary.token_estimate_after as usize,
                        summary_content: boundary.summary_content,
                        trigger: boundary.trigger,
                        created_at: boundary.created_at,
                    });
            }
        }

        if snapshot.run_id.is_empty()
            && snapshot.content.is_empty()
            && snapshot.reasoning.is_empty()
            && snapshot.tools.is_empty()
            && snapshot.segments.is_empty()
            && artifacts.is_empty()
            && host_messages.is_empty()
        {
            return Ok(true);
        }

        let mut tools: Vec<_> = snapshot.tools.into_iter().map(recovered_tool).collect();
        for pending in snapshot.pending_interactions {
            if let Some(tool) = interrupted_request(pending) {
                if let Some(existing) = tools.iter_mut().find(|item| item.id == tool.id) {
                    if existing.status == ToolCallStatus::Cancelled
                        && tool.structured_content.is_some()
                    {
                        existing.structured_content = tool.structured_content;
                    }
                } else {
                    tools.push(tool);
                }
            }
        }
        crate::external_agents::run::merge_cli_messages(&mut tools, host_messages);
        let mut segments: Vec<_> = snapshot
            .segments
            .into_iter()
            .map(recovered_segment)
            .collect();
        let existing_index = conversation
            .messages
            .iter()
            .position(|m| m.id == header.message_id);
        let mut content = snapshot.content;
        let mut reasoning = (!snapshot.reasoning.is_empty()).then_some(snapshot.reasoning);
        if let Some(index) = existing_index {
            let existing = &conversation.messages[index];
            for previous in &existing.tool_calls {
                if let Some(tool) = tools.iter_mut().find(|tool| tool.id == previous.id) {
                    // Stream events carry only an argument preview.
                    tool.arguments.clone_from(&previous.arguments);
                } else {
                    tools.push(previous.clone());
                }
            }
            for previous in &existing.segments {
                if !segments.iter().any(|segment| segment.id == previous.id) {
                    segments.push(previous.clone());
                }
            }
            if content.is_empty() {
                content.clone_from(&existing.content);
            }
            if reasoning.is_none() {
                reasoning.clone_from(&existing.reasoning);
            }
        }
        if !conversation.agent_runtime.is_external()
            && segments
                .iter()
                .any(|segment| segment.kind == ChatMessageSegmentKind::Text)
        {
            // The flat stream includes planning text from every completed tool round.
            // Let the message builder collect only the answer-eligible segments.
            content.clear();
            // The SDK labels live text ToolLoop until it knows whether a round calls tools.
            let last_tool_round = tools
                .iter()
                .map(|tool| tool.round)
                .chain(
                    segments
                        .iter()
                        .filter(|segment| segment.kind == ChatMessageSegmentKind::Tool)
                        .filter_map(|segment| segment.round),
                )
                .max();
            let open_round = segments
                .iter()
                .filter_map(|segment| segment.round)
                .max()
                .filter(|round| Some(*round) > last_tool_round);
            for segment in &mut segments {
                if segment.kind == ChatMessageSegmentKind::Text
                    && segment.phase == ChatMessageSegmentPhase::ToolLoop
                    && segment.round.is_some()
                    && segment.round == open_round
                {
                    segment.phase = ChatMessageSegmentPhase::PartialAnswer;
                }
            }
        }
        let outcome = match &snapshot.terminal {
            Some(protocol::ChatTerminalSnapshot::RunCompleted { .. }) => "completed",
            Some(protocol::ChatTerminalSnapshot::RunCancelled { .. }) => "cancelled",
            Some(protocol::ChatTerminalSnapshot::RunFailed { error, .. }) => {
                if content.is_empty() && segments.is_empty() {
                    content.clone_from(error);
                }
                "error"
            }
            None => "interrupted",
        };
        for tool in &mut tools {
            cancel_pending_question(tool);
        }
        let after = anchor + 1;
        let insert_at = conversation.messages[after..]
            .iter()
            .position(|message| message.role == "user")
            .map_or(conversation.messages.len(), |offset| after + offset);
        let sibling_end = added_model.and_then(|group| {
            let end = existing_index
                .filter(|index| (after..insert_at).contains(index))
                .unwrap_or(insert_at);
            super::commands::mutations::restore_added_model_group(
                &mut conversation.messages[after..end],
                group,
                &header.provider_id,
                &header.model,
            )
            .map(|offset| after + offset)
        });
        let group = header.group.map(|g| (g.group_id, g.provider_id, g.model));
        let mut recovered = super::commands::build_assistant_message(
            header.message_id,
            content,
            reasoning,
            artifacts,
            tools,
            Vec::new(),
            segments,
            None,
            None,
            Some(outcome),
            None,
            None,
            None,
            group,
        );
        recovered.model_messages.clear();
        recovered.api_messages.clear();
        recovered.timestamp = header.started_at / 1000;
        recovered.provider_id.get_or_insert(header.provider_id);
        recovered.model.get_or_insert(header.model);

        if let Some(index) = existing_index {
            super::sub_agent::progress::merge_message(
                &conversation.messages[index],
                &mut recovered,
            );
        }
        for update in snapshot.subagents {
            restore_subagent(&mut recovered, update);
        }

        if !conversation.agent_runtime.is_external()
            && ((insert_at == conversation.messages.len() && recovered.group_id.is_none())
                || sibling_end.is_some()
                || (has_checkpoint && recovered.group_id.is_some()))
            && outcome != "error"
            && !recovered.content.trim().is_empty()
        {
            let user_id = conversation.messages[anchor].id.clone();
            super::session_history::recover_answer(
                conversation,
                &user_id,
                &recovered.id,
                &recovered.content,
                sibling_end.is_some() || !selected,
            )?;
        }

        if let Some(index) = existing_index {
            let existing = &mut conversation.messages[index];
            if recovered.group_id.is_some() {
                existing.group_id = recovered.group_id;
                existing.provider_id = recovered.provider_id;
                existing.model = recovered.model;
            }
            existing.stream_outcome = recovered.stream_outcome;
            existing.content = recovered.content;
            existing.reasoning = recovered.reasoning;
            existing.segments = recovered.segments;
            existing.tool_calls = recovered.tool_calls;
            for artifact in recovered.artifacts {
                if !existing
                    .artifacts
                    .iter()
                    .any(|old| old.id == artifact.id && old.path == artifact.path)
                {
                    existing.artifacts.push(artifact);
                }
            }
            return Ok(true);
        }

        if let Some(history) = conversation.builtin_history.as_mut() {
            history.bindings.entry(recovered.id.clone()).or_insert(None);
        }
        conversation
            .messages
            .insert(sibling_end.unwrap_or(insert_at), recovered);
        Ok(true)
    }
}

fn restore_subagent(message: &mut super::ChatMessage, update: protocol::ChatSubagentSnapshot) {
    use super::sub_agent::progress::{merge_tool, TaskProgressRecord};
    let protocol::ChatSubagentSnapshot::SubagentUpdated {
        parent_tool_call_id,
        external_session_id,
        task_id,
        name,
        model,
        generation,
        child_run_id,
        progress,
        depth,
        status,
        preview,
        steps,
    } = update;
    let interrupted = matches!(status.as_str(), "pending" | "running");
    let status = if interrupted {
        "aborted".into()
    } else {
        status
    };
    if external_session_id.is_none() {
        if let Some(tool) = message
            .tool_calls
            .iter_mut()
            .find(|tool| tool.source == "native" && tool.id == parent_tool_call_id)
        {
            merge_tool(
                tool,
                &TaskProgressRecord {
                    timeline: None,
                    message_id: Some(message.id.clone()),
                    tool_call_id: parent_tool_call_id,
                    task_id,
                    name,
                    model,
                    generation,
                    run_id: child_run_id,
                    progress,
                    depth,
                    status,
                    preview,
                    steps,
                },
                interrupted,
            );
            return;
        }
    }

    let Some(tool) = message.tool_calls.iter_mut().rfind(|tool| {
        if tool.source != "external_cli" {
            return false;
        }
        let data = tool.structured_content.as_ref();
        let field = |key: &str| {
            data.and_then(|value| value.get(key))
                .and_then(serde_json::Value::as_str)
        };
        if external_session_id
            .as_deref()
            .is_some_and(|session| field("externalSessionId") != Some(session))
        {
            return false;
        }
        if parent_tool_call_id.is_empty() {
            field("backgroundTaskId") == Some(task_id.as_str())
                || field("childSessionId") == Some(task_id.as_str())
        } else {
            tool.id == parent_tool_call_id
        }
    }) else {
        return;
    };
    let data = tool
        .structured_content
        .get_or_insert_with(|| serde_json::json!({}));
    let Some(object) = data.as_object_mut() else {
        return;
    };
    let previous = object.get("subagentProgress");
    if previous
        .and_then(|value| value.get("status"))
        .and_then(serde_json::Value::as_str)
        .is_some_and(|status| {
            matches!(
                status,
                "completed" | "failed" | "aborted" | "cancelled" | "stopped"
            )
        })
    {
        return;
    }

    let saved_status = match tool.status {
        ToolCallStatus::Success => Some("completed"),
        ToolCallStatus::Error => Some("failed"),
        ToolCallStatus::Skipped => Some("cancelled"),
        _ => None,
    }
    .filter(|_| interrupted);
    let status = saved_status.unwrap_or(&status);
    let preview = saved_status
        .and(tool.result_preview.clone())
        .or(preview)
        .or_else(|| {
            previous
                .and_then(|value| value.get("preview"))
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned)
        });
    let steps = if steps.is_empty() {
        previous
            .and_then(|value| value.get("steps"))
            .cloned()
            .unwrap_or_else(|| serde_json::json!([]))
    } else {
        serde_json::json!(steps)
    };
    object.insert(
        "subagentProgress".into(),
        serde_json::json!({
            "taskId": task_id, "name": name, "model": model, "status": status,
            "preview": preview, "steps": steps, "depth": depth,
        }),
    );
    tool.status = match status {
        "aborted" | "cancelled" | "stopped" => ToolCallStatus::Cancelled,
        "failed" => ToolCallStatus::Error,
        "completed" => ToolCallStatus::Success,
        _ => return,
    };
    if preview.is_some() {
        tool.result_preview = preview;
    }
}

fn recovered_segment(segment: protocol::ChatSegmentPayload) -> ChatMessageSegment {
    use protocol::{ChatSegmentKind, ChatSegmentPhase};
    ChatMessageSegment {
        id: segment.id,
        kind: match segment.kind {
            ChatSegmentKind::Text => ChatMessageSegmentKind::Text,
            ChatSegmentKind::Reasoning => ChatMessageSegmentKind::Reasoning,
            ChatSegmentKind::Tool => ChatMessageSegmentKind::Tool,
            ChatSegmentKind::Subagent(entry) => ChatMessageSegmentKind::Subagent(entry),
        },
        phase: match segment.phase {
            ChatSegmentPhase::Auxiliary => ChatMessageSegmentPhase::Auxiliary,
            ChatSegmentPhase::Plain => ChatMessageSegmentPhase::Plain,
            ChatSegmentPhase::ToolLoop => ChatMessageSegmentPhase::ToolLoop,
            ChatSegmentPhase::Synthesis => ChatMessageSegmentPhase::Synthesis,
            ChatSegmentPhase::Answer => ChatMessageSegmentPhase::Answer,
            ChatSegmentPhase::PartialAnswer => ChatMessageSegmentPhase::PartialAnswer,
        },
        order: segment.order,
        round: segment.round,
        step_number: segment.step_number,
        text: segment.text,
        tool_call_id: segment.tool_call_id,
    }
}

fn recovered_artifact(artifact: protocol::ChatToolArtifactPayload) -> ChatToolArtifact {
    ChatToolArtifact {
        id: artifact.id,
        path: artifact.path,
        name: artifact.name,
        data_url: artifact.data_url,
        mime_type: artifact.mime_type,
        size_bytes: artifact.size_bytes,
    }
}

fn interrupted_request(
    request: protocol::ChatPendingInteractionSnapshot,
) -> Option<ToolCallRecord> {
    use protocol::ChatPendingInteractionSnapshot::*;
    let (id, name, source, server_id, arguments, sensitive, structured_content) = match request {
        ToolApprovalRequested {
            tool_call_id,
            name,
            source,
            server_id,
            arguments_preview,
            sensitivity,
            ..
        } => (
            tool_call_id,
            name,
            source,
            server_id,
            arguments_preview,
            sensitivity == "sensitive",
            None,
        ),
        UserPromptRequested {
            tool_call_id,
            name,
            source,
            structured_content,
            ..
        } => (
            tool_call_id,
            name,
            source,
            None,
            String::new(),
            false,
            structured_content,
        ),
        SessionConsentRequested => return None,
    };
    Some(ToolCallRecord {
        id,
        name,
        source,
        server_id,
        arguments,
        sensitive,
        structured_content,
        status: ToolCallStatus::Cancelled,
        result_preview: None,
        error: None,
        duration_ms: None,
        started_at: None,
        completed_at: None,
        round: 0,
        artifacts: Vec::new(),
        trace_id: None,
        span_id: None,
    })
}

fn cancel_pending_question(tool: &mut ToolCallRecord) {
    if tool.status == ToolCallStatus::Cancelled {
        if let Some(phase) = tool
            .structured_content
            .as_mut()
            .and_then(|v| v.pointer_mut("/askUser/phase"))
        {
            if phase.as_str() == Some(super::ask_user::ASK_USER_PHASE_AWAITING) {
                *phase = super::ask_user::ASK_USER_PHASE_CANCELLED.into();
            }
        }
    }
}

fn recovered_tool(tool: protocol::ChatToolPayload) -> ToolCallRecord {
    ToolCallRecord {
        id: tool.id,
        name: tool.name,
        source: tool.source,
        server_id: tool.server_id,
        arguments: tool.arguments_preview,
        status: match tool.status.as_str() {
            "success" => ToolCallStatus::Success,
            "error" => ToolCallStatus::Error,
            "skipped" => ToolCallStatus::Skipped,
            _ => ToolCallStatus::Cancelled,
        },
        result_preview: tool.result_preview,
        error: tool.error,
        started_at: tool.started_at,
        completed_at: tool.completed_at,
        duration_ms: tool.duration_ms,
        round: tool.round,
        sensitive: tool.sensitive,
        artifacts: tool.artifacts.into_iter().map(recovered_artifact).collect(),
        trace_id: tool.trace_id,
        span_id: tool.span_id,
        structured_content: tool.structured_content,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interrupted_stream_retains_early_text_and_deduplicates_a_host_acknowledgement() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("conv_test.msg_test.stream.sqlite3");
        let header = Header {
            message_id: "msg_test".into(),
            user_message_id: Some("msg_user".into()),
            group: None,
            provider_id: "fixture".into(),
            model: "fixture".into(),
            started_at: 1000,
        };
        let snapshot = protocol::empty_run_snapshot("conv_test", "run", "msg_test", 1, None);
        let mut journal = StreamJournal {
            store: store::Store::create(&path, header, snapshot).unwrap(),
            failed: false,
            on_failure: None,
        };
        let text = "开头".repeat(100_000);
        journal
            .record_event(&ChatRunEvent::TextDelta {
                delta: text.clone(),
                segment: None,
            })
            .unwrap();
        journal
            .record_event(&ChatRunEvent::TextDelta {
                delta: "末尾".into(),
                segment: None,
            })
            .unwrap();
        let host: ToolCallRecord = serde_json::from_value(serde_json::json!({
            "id":"host-message", "name":"send_to_user", "status":"success",
            "structured_content":{"kivioMessage":"delivered"}
        }))
        .unwrap();
        journal.record_host_message(&host).unwrap();
        let mut receipt = host.clone();
        receipt.id = "provider-call".into();
        receipt.structured_content = Some(serde_json::json!({
            "kivioMcpResult": {"sent": true, "message_id": "host-message"}
        }));
        journal
            .record_event(&super::super::agent_presentation::project_tool_event(
                &receipt,
            ))
            .unwrap();
        // Fail between inserting the event and updating its visible text. A second
        // connection must see only the last successful transaction.
        let reader = rusqlite::Connection::open(&path).unwrap();
        reader.execute_batch("CREATE TRIGGER reject_text BEFORE INSERT ON text_parts BEGIN SELECT RAISE(ABORT, 'disk fault'); END").unwrap();
        let event_count = || {
            reader
                .query_row("SELECT COUNT(*) FROM events", [], |row| {
                    row.get::<_, i64>(0)
                })
                .unwrap()
        };
        let before = event_count();
        assert!(journal
            .record_event(&ChatRunEvent::TextDelta {
                delta: "uncommitted".into(),
                segment: None
            })
            .is_err());
        assert_eq!(event_count(), before);
        drop(journal);

        let mut conversation: Conversation = serde_json::from_value(serde_json::json!({
            "id":"conv_test","title":"fixture","provider_id":"fixture","model":"fixture",
            "created_at":1,"updated_at":1,
            "agent_runtime":{"kind":"external","externalAgentId":"codex"},
            "messages":[{"id":"msg_user","role":"user","content":"fixture","timestamp":1}]
        }))
        .unwrap();
        read("conv_test", &path)
            .unwrap()
            .merge(&mut conversation)
            .unwrap();
        let restored = &conversation.messages[1];
        assert_eq!(restored.stream_outcome.as_deref(), Some("interrupted"));
        assert_eq!(restored.content, format!("{text}末尾"));
        assert_eq!(restored.tool_calls.len(), 1);
        assert_eq!(restored.tool_calls[0].id, "provider-call");
        assert_eq!(
            restored.tool_calls[0].structured_content,
            host.structured_content
        );
    }
    #[test]
    fn corrected_stream_recovers_only_visible_segments_and_closes_an_open_question() {
        use protocol::{
            ChatAskUserPromptPayload, ChatSegmentKind, ChatSegmentPayload, ChatSegmentPhase,
        };
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("conv_test.msg_test.stream.sqlite3");
        let header = Header {
            message_id: "msg_test".into(),
            user_message_id: Some("msg_user".into()),
            group: None,
            provider_id: "p".into(),
            model: "m".into(),
            started_at: 1000,
        };
        let mut store = store::Store::create(
            &path,
            header,
            protocol::empty_run_snapshot("conv_test", "run", "msg_test", 1, None),
        )
        .unwrap();
        let segment = |id: &str, order| {
            Some(ChatSegmentPayload {
                id: id.into(),
                kind: ChatSegmentKind::Text,
                phase: ChatSegmentPhase::Answer,
                order,
                step_number: None,
                round: None,
                text: None,
                tool_call_id: None,
            })
        };
        for event in [
            ChatRunEvent::TextDelta {
                delta: "初稿".into(),
                segment: segment("a", 0),
            },
            ChatRunEvent::TextSegmentReplaced {
                segment_id: "a".into(),
                text: "已校正".into(),
                content: "已校正".into(),
            },
            ChatRunEvent::TextDelta {
                delta: "重试".into(),
                segment: segment("b", 1),
            },
            ChatRunEvent::StreamAttemptDiscarded {
                text_chars: 2,
                reasoning_chars: 0,
                segment_ids: vec!["b".into()],
                tool_ids: vec![],
            },
            ChatRunEvent::TextDelta {
                delta: "。".into(),
                segment: segment("a", 0),
            },
            ChatRunEvent::UserPromptRequested {
                interaction_id: "q".into(),
                tool_call_id: "tool-q".into(),
                name: "ask_user".into(),
                source: "external_cli".into(),
                prompt: ChatAskUserPromptPayload {
                    title: Some("继续吗？".into()),
                    questions: vec![],
                },
                structured_content: Some(
                    serde_json::json!({"askUser":{"phase":"awaiting","title":"继续吗？"}}),
                ),
            },
        ] {
            store.append(RecordRef::Event(&event)).unwrap();
        }
        let mut conversation: Conversation = serde_json::from_value(serde_json::json!({
            "id":"conv_test","title":"fixture","provider_id":"p","model":"m","created_at":1,"updated_at":1,
            "agent_runtime":{"kind":"external","externalAgentId":"claude"},
            "messages":[{"id":"msg_user","role":"user","content":"fixture","timestamp":1}]
        })).unwrap();
        read("conv_test", &path)
            .unwrap()
            .merge(&mut conversation)
            .unwrap();
        let answer = &conversation.messages[1];
        assert_eq!(answer.content, "已校正。");
        assert!(!answer.segments.iter().any(|s| s.id == "b"));
        let tool = &answer.tool_calls[0];
        assert_eq!(tool.status, ToolCallStatus::Cancelled);
        assert_eq!(
            tool.structured_content.as_ref().unwrap()["askUser"]["phase"],
            "cancelled"
        );
    }

    #[test]
    fn added_model_reopens_in_the_original_answer_group_only_while_unsettled() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("conv_test.msg_second.stream.sqlite3");
        let group = ChatRunRecoveryMetadata {
            group_id: "grp_test".into(),
            group_size: 2,
            active_arm_count: Some(1),
            arm_index: 1,
            provider_id: "provider_b".into(),
            model: "model_b".into(),
        };
        let snapshot =
            protocol::empty_run_snapshot("conv_test", "run", "msg_second", 1, Some(group.clone()));
        let header = Header {
            message_id: "msg_second".into(),
            user_message_id: Some("msg_user".into()),
            group: Some(group),
            provider_id: "provider_a".into(),
            model: "model_a".into(),
            started_at: 1000,
        };
        let mut store = store::Store::create(&path, header, snapshot).unwrap();
        store
            .append(RecordRef::Event(&ChatRunEvent::TextDelta {
                delta: "second".into(),
                segment: None,
            }))
            .unwrap();
        let original: Conversation = serde_json::from_value(serde_json::json!({
            "id":"conv_test", "title":"", "provider_id":"provider_a", "model":"model_a",
            "created_at":1, "updated_at":1,
            "messages":[
                {"id":"msg_user","role":"user","content":"question","timestamp":1},
                {"id":"msg_first","role":"assistant","content":"first","timestamp":1}
            ]
        }))
        .unwrap();
        let mut interrupted = original.clone();
        super::super::session_history::ensure_migrated(&mut interrupted).unwrap();
        read("conv_test", &path)
            .unwrap()
            .merge(&mut interrupted)
            .unwrap();
        assert_eq!(
            interrupted.messages[1].group_id.as_deref(),
            Some("grp_test")
        );
        assert_eq!(interrupted.messages[1].model.as_deref(), Some("model_a"));
        assert_eq!(
            interrupted.messages[2].group_id,
            interrupted.messages[1].group_id
        );
        assert_eq!(interrupted.messages[2].content, "second");
        let selected_answer = |conversation: &Conversation| {
            conversation
                .builtin_history
                .as_ref()
                .unwrap()
                .snapshot
                .history()
                .context()
                .last()
                .unwrap()
                .text_content()
        };
        assert_eq!(selected_answer(&interrupted), "first");
        super::super::session_history::select_group_answer(
            &mut interrupted,
            "grp_test",
            "msg_second",
        )
        .unwrap();
        assert_eq!(selected_answer(&interrupted), "second");

        // Older installations kept the completed journal even after deleting this answer.
        store
            .append(RecordRef::Event(&ChatRunEvent::RunCompleted {
                full: "second".into(),
                conversation_revision: 2,
            }))
            .unwrap();
        drop(store);
        let mut deleted = original;
        deleted.revision = 3;
        assert!(!read("conv_test", &path)
            .unwrap()
            .merge(&mut deleted)
            .unwrap());
        assert_eq!(deleted.messages.len(), 2);
        assert!(deleted.messages[1].group_id.is_none());
    }

    #[test]
    fn old_stream_with_torn_last_record_still_recovers() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("conv_test.msg_test.stream.jsonl");
        let header = r#"{"message_id":"msg_test","user_message_id":"msg_user","group":null,"provider_id":"p","model":"m"}"#;
        let event = serde_json::to_string(&RecordRef::Event(&ChatRunEvent::TextDelta {
            delta: "already shown".into(),
            segment: None,
        }))
        .unwrap();
        fs::write(&path, format!("{header}\n{event}\n{{")).unwrap();
        assert_eq!(
            read("conv_test", &path).unwrap().snapshot.content,
            "already shown"
        );
    }

    #[test]
    fn incremental_segment_replacement_and_long_terminal_preserve_all_lanes_without_event_json_bloat(
    ) {
        use protocol::{ChatRunStatus, ChatSegmentKind, ChatSegmentPayload, ChatSegmentPhase};
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("conv_test.msg_long.stream.sqlite3");
        let header = Header {
            message_id: "msg_long".into(),
            user_message_id: Some("msg_user".into()),
            group: None,
            provider_id: "p".into(),
            model: "m".into(),
            started_at: 1000,
        };
        let mut store = store::Store::create(
            &path,
            header,
            protocol::empty_run_snapshot("conv_test", "run", "msg_long", 1, None),
        )
        .unwrap();
        let seg = |id: &str, kind, order| {
            Some(ChatSegmentPayload {
                id: id.into(),
                kind,
                phase: ChatSegmentPhase::Answer,
                order,
                step_number: None,
                round: None,
                text: None,
                tool_call_id: None,
            })
        };
        store
            .append(RecordRef::Event(&ChatRunEvent::ReasoningDelta {
                delta: "思考过程".into(),
                segment: seg("r1", ChatSegmentKind::Reasoning, 0),
            }))
            .unwrap();
        store
            .append(RecordRef::Event(&ChatRunEvent::TextDelta {
                delta: "第一段初稿".into(),
                segment: seg("t1", ChatSegmentKind::Text, 1),
            }))
            .unwrap();
        store
            .append(RecordRef::Event(&ChatRunEvent::TextDelta {
                delta: "第二段保留".into(),
                segment: seg("t2", ChatSegmentKind::Text, 2),
            }))
            .unwrap();
        store
            .append(RecordRef::Event(&ChatRunEvent::TextSegmentReplaced {
                segment_id: "t1".into(),
                text: "第一段定稿".into(),
                content: "第一段定稿第二段保留".into(),
            }))
            .unwrap();
        // Long answers (>512 bytes) omit `full` on terminal events; text_parts must remain intact.
        store
            .append(RecordRef::Event(&ChatRunEvent::RunCompleted {
                full: String::new(),
                conversation_revision: 5,
            }))
            .unwrap();
        drop(store);

        let reader = rusqlite::Connection::open(&path).unwrap();
        let non_delivery_bytes: i64 = reader
            .query_row(
                "SELECT COALESCE(SUM(LENGTH(record)), 0) FROM events WHERE sequence NOT IN (SELECT sequence FROM deliveries)",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(non_delivery_bytes, 0);

        let recovered = read("conv_test", &path).unwrap();
        assert_eq!(recovered.snapshot.status, ChatRunStatus::Completed);
        assert_eq!(recovered.snapshot.reasoning, "思考过程");
        assert_eq!(recovered.snapshot.content, "第一段定稿第二段保留");
        assert_eq!(
            recovered
                .snapshot
                .segments
                .iter()
                .map(|item| (item.id.as_str(), item.text.as_deref().unwrap_or("")))
                .collect::<Vec<_>>(),
            vec![
                ("r1", "思考过程"),
                ("t1", "第一段定稿"),
                ("t2", "第二段保留"),
            ]
        );
    }
}
