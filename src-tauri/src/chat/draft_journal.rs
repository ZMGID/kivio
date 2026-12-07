//! 中断草稿的 append-only 日志(对齐 Claude Code / Codex 的会话 JSONL 模式)。
//!
//! 工具轮之间的 crash-safety 草稿原来走「整会话 load → 重写 → fsync → 全局索引重写」,
//! 多对话工具密集并发时是最大的磁盘热点(长对话数 MB × 每轮)。现在每轮只把草稿消息
//! **追加**成一行 JSONL(`conversations/{id}.draft.jsonl`),主会话文件与索引在 run 期间
//! 完全不动:
//!
//! - **追加**:内置轮次记录 SDK 树、来源分支和 UI 草稿，外部轮次记录来源用户消息和 UI 草稿。
//!   兼容旧 `ChatMessage` 行。
//!   不 fsync——追加进页缓存后进程崩溃也不丢,只有掉电才丢,和成熟 CLI 的取舍一致。
//! - **清除**(`clear_draft`):终态写入主文件(`push_assistant_message` 的 mutate 成功)后
//!   只移除当前消息的草稿；恢复时跳过主文件已有的同 id 消息。
//! - **恢复**(`recover_orphan_drafts`):启动时扫残留日志,按**每个 message_id 的最后一行**
//!   合并回会话文件(一次日志可能叠着多条 run 的草稿——panic 后同会话又跑了新 run)。
//!   在 setup 返回前完成恢复，UI run 不会与日志读取/删除并发。
//!
//! 扩展名刻意是 `.jsonl` 而非 `.json`:`storage::conversation_file_ids_in_dir` 的目录
//! 扫描按扩展名过滤,不会把日志当成会话文件。

use std::collections::HashMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use kivio_agent_sdk::agent::{EntryId, SessionHistory, SessionSnapshot};
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Manager};

use super::storage;
use super::types::{ChatMessage, ToolCallStatus};

#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
enum CanonicalDraft {
    Session {
        snapshot: SessionSnapshot,
        source_anchor: Option<EntryId>,
        source_branch_id: String,
        draft: ChatMessage,
    },
    External {
        user_message_id: String,
        draft: ChatMessage,
    },
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(untagged)]
enum DraftEntry {
    Canonical(CanonicalDraft),
    Legacy(ChatMessage),
}

impl DraftEntry {
    fn draft(&self) -> &ChatMessage {
        match self {
            Self::Canonical(
                CanonicalDraft::Session { draft, .. } | CanonicalDraft::External { draft, .. },
            )
            | Self::Legacy(draft) => draft,
        }
    }
}

pub(crate) fn interrupted_snapshot(history: &SessionHistory) -> Result<SessionSnapshot, String> {
    let mut history = history.clone();
    let ancestors: Vec<_> = history
        .active_path()
        .iter()
        .rev()
        .map(|entry| entry.id)
        .collect();
    for leaf in ancestors.into_iter().map(Some).chain(std::iter::once(None)) {
        if history.switch_branch(leaf).is_ok() {
            return history.snapshot();
        }
    }
    Err("Cannot select a complete interrupted history".into())
}

pub(crate) fn append_session_draft(
    app: &AppHandle,
    conversation_id: &str,
    mut draft: ChatMessage,
    mut history: SessionHistory,
    source_anchor: Option<EntryId>,
    source_branch_id: String,
) -> Result<(), String> {
    super::attachments::externalize_message_artifacts(app, conversation_id, &mut draft);
    // A pending call remains an inactive fact; recovery never invents its result.
    let snapshot = interrupted_snapshot(&history)?;
    history = snapshot.into_history();
    super::attachments::externalize_history_media(app, conversation_id, &mut history)?;
    draft.model_messages.clear();
    draft.api_messages.clear();
    let entry = CanonicalDraft::Session {
        snapshot: history.snapshot()?,
        source_anchor,
        source_branch_id,
        draft,
    };
    append_entry(&storage::draft_journal_path(app, conversation_id)?, &entry)
}

fn append_entry(path: &Path, entry: &impl Serialize) -> Result<(), String> {
    // Start a new line even if an earlier append was interrupted mid-write.
    let mut line = String::from("\n");
    line.push_str(&serde_json::to_string(entry).map_err(|error| error.to_string())?);
    line.push('\n');
    append_line(path, &line)
}

/// 超过上限时，只保留每个消息的最后一份完整快照。
const DRAFT_JOURNAL_MAX_BYTES: u64 = 16 * 1024 * 1024;

pub(crate) fn append_draft_at_path(path: &Path, draft: &ChatMessage) -> Result<(), String> {
    let mut line =
        serde_json::to_string(draft).map_err(|e| format!("serialize draft message: {e}"))?;
    line.push('\n');
    append_line(path, &line)
}

fn append_line(path: &Path, line: &str) -> Result<(), String> {
    let oversized = fs::metadata(&path)
        .map(|meta| meta.len() > DRAFT_JOURNAL_MAX_BYTES)
        .unwrap_or(false);
    if oversized {
        let mut content =
            fs::read(path).map_err(|error| format!("read capped draft journal: {error}"))?;
        content.push(b'\n');
        content.extend_from_slice(line.as_bytes());
        replace_entries(path, latest_entries_per_message(&content)?)
    } else {
        let mut file = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .map_err(|e| format!("open draft journal: {e}"))?;
        file.write_all(line.as_bytes())
            .map_err(|e| format!("append draft journal: {e}"))
    }
}

/// A later completed turn can share a journal with an earlier interrupted one.
pub(crate) async fn clear_draft(app: &AppHandle, conversation_id: &str, message_id: &str) {
    let message_id = message_id.to_owned();
    let result = super::repository::repository(app)
        .with_existing_conversation_storage(app, conversation_id, move |app, id| {
            remove_committed_draft(&storage::draft_journal_path(app, id)?, &message_id)
        })
        .await;
    if let Err(error) = result {
        eprintln!("clean committed draft for {conversation_id}: {error}");
    }
}

fn remove_committed_draft(path: &Path, message_id: &str) -> Result<(), String> {
    let content = match fs::read(path) {
        Ok(content) => content,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.to_string()),
    };
    let mut entries = latest_entries_per_message(&content)?;
    let count = entries.len();
    entries.retain(|entry| entry.draft().id != message_id);
    if entries.len() == count {
        return Ok(());
    }
    if entries.is_empty() {
        return fs::remove_file(path).map_err(|error| error.to_string());
    }
    replace_entries(path, entries)
}

fn replace_entries(path: &Path, entries: Vec<DraftEntry>) -> Result<(), String> {
    let mut compacted = String::new();
    for entry in entries {
        compacted.push_str(&serde_json::to_string(&entry).map_err(|error| error.to_string())?);
        compacted.push('\n');
    }
    storage::atomic_write(path, &compacted, "draft journal")
}

pub(crate) fn stop_fence_path(app: &AppHandle, conversation_id: &str) -> Result<PathBuf, String> {
    Ok(storage::draft_journal_path(app, conversation_id)?.with_extension("stopped"))
}

pub(super) fn stop_fences_user_turn(
    app: &AppHandle,
    conversation_id: &str,
    user_message_id: &str,
) -> Result<bool, String> {
    match fs::read_to_string(stop_fence_path(app, conversation_id)?) {
        Ok(stopped_user) => Ok(stopped_user.trim() == user_message_id),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(format!("Cannot read conversation stop marker: {error}")),
    }
}

/// A damaged journal blocks new turns only in its own conversation until restart.
#[derive(Default)]
pub(crate) struct RecoveryFailures(HashMap<String, String>);

pub(crate) fn ensure_run_can_start(app: &AppHandle, conversation_id: &str) -> Result<(), String> {
    if let Some(failures) = app.try_state::<RecoveryFailures>() {
        if let Some(error) = failures.0.get(conversation_id) {
            return Err(format!(
                "上次中断的回复尚未恢复，日志已保留。请在修复存储问题后重启以重试恢复。{error}"
            ));
        }
    }
    Ok(())
}

/// Reconcile before starting workers and admitting UI/CLI sends.
pub(crate) async fn recover_orphan_drafts(app: &AppHandle) -> Result<RecoveryFailures, String> {
    let dir = storage::conversations_dir(app)?;
    let entries = fs::read_dir(&dir).map_err(|error| format!("scan draft journals: {error}"))?;
    let mut journals: HashMap<String, (Option<PathBuf>, Vec<PathBuf>)> = HashMap::new();
    for entry in entries {
        let path = entry
            .map_err(|error| format!("scan draft journals: {error}"))?
            .path();
        let Some(conversation_id) = path
            .file_name()
            .and_then(|name| name.to_str())
            .and_then(|name| name.strip_suffix(".draft.jsonl"))
            .filter(|id| storage::validate_conversation_id(id).is_ok())
        else {
            continue;
        };
        let conversation_id = conversation_id.to_owned();
        journals.entry(conversation_id).or_default().0 = Some(path);
    }
    for (conversation_id, path) in super::stream_journal::pending_paths(app)? {
        journals.entry(conversation_id).or_default().1.push(path);
    }

    let mut failures = RecoveryFailures::default();
    for (conversation_id, (draft, streams)) in journals {
        if let Err(error) = recover_one(app, &conversation_id, draft.as_deref(), &streams).await {
            eprintln!("recover drafts for {conversation_id}: {error}");
            failures.0.insert(conversation_id, error);
        }
    }
    Ok(failures)
}

async fn recover_one(
    app: &AppHandle,
    conversation_id: &str,
    draft: Option<&Path>,
    streams: &[PathBuf],
) -> Result<(), String> {
    let conversation_file = storage::conversation_file_path(app, conversation_id)?;
    if conversation_file
        .try_exists()
        .map_err(|error| error.to_string())?
    {
        let result = crate::chat::repository::repository(app)
            .mutate_if(app, conversation_id, None, |conversation| {
                merge_pending(conversation, draft, streams)
            })
            .await;
        if let Err(error) = result {
            crate::chat::repository::recover_committed(app, error).await?;
        }
    }
    // A committed final message or an explicitly deleted conversation supersedes its journal.
    // Cleanup can be retried at the next launch without publishing a new revision.
    if let Some(path) = draft {
        if let Err(error) = fs::remove_file(path) {
            eprintln!("remove recovered draft {}: {error}", path.display());
        }
    }
    for path in streams {
        if let Err(error) = super::stream_journal::remove_path(path) {
            eprintln!("remove recovered stream {}: {error}", path.display());
        }
    }
    Ok(())
}

fn merge_pending(
    conversation: &mut super::Conversation,
    draft: Option<&Path>,
    streams: &[PathBuf],
) -> Result<bool, String> {
    let bytes = draft
        .map(fs::read)
        .transpose()
        .map_err(|error| format!("read draft: {error}"))?;
    let mut drafts = latest_entries_per_message(bytes.as_deref().unwrap_or_default())?;
    let committed = |id: &str| conversation.messages.iter().any(|message| message.id == id);
    drafts.retain(|entry| !committed(&entry.draft().id));

    let mut recovered = Vec::new();
    for path in streams {
        let id = super::stream_journal::message_id_from_path(&conversation.id, path)
            .ok_or_else(|| format!("Invalid run journal name: {}", path.display()))?;
        if !committed(id) {
            recovered.push(
                super::stream_journal::read(&conversation.id, path)
                    .map_err(|error| format!("{}: {error}", path.display()))?,
            );
        }
    }
    if drafts.is_empty() && recovered.is_empty() {
        return Ok(false);
    }
    recovered.sort_by_key(|stream| stream.order());
    let mut changed = !drafts.is_empty();
    merge_drafts(conversation, drafts)?;
    for stream in recovered {
        changed |= stream.merge(conversation)?;
    }
    Ok(changed)
}

fn merge_drafts(
    conversation: &mut super::Conversation,
    drafts: Vec<DraftEntry>,
) -> Result<(), String> {
    let missing = |entry: &DraftEntry| {
        !conversation
            .messages
            .iter()
            .any(|message| message.id == entry.draft().id)
    };
    let has_canonical = conversation.builtin_history.is_some()
        || drafts.iter().any(|entry| {
            missing(entry) && matches!(entry, DraftEntry::Canonical(CanonicalDraft::Session { .. }))
        });
    if has_canonical
        && drafts
            .iter()
            .any(|entry| missing(entry) && matches!(entry, DraftEntry::Legacy(_)))
    {
        return Err(
            "Legacy draft has no binding in the canonical session; preserving its journal".into(),
        );
    }
    for entry in drafts {
        if conversation
            .messages
            .iter()
            .any(|message| message.id == entry.draft().id)
        {
            continue;
        }
        match entry {
            DraftEntry::Canonical(CanonicalDraft::Session {
                snapshot,
                source_anchor,
                source_branch_id,
                draft,
            }) => {
                super::session_history::commit_interrupted_run(
                    conversation,
                    &draft.id,
                    snapshot.history(),
                    source_anchor,
                    &source_branch_id,
                )?;
                conversation.messages.push(draft);
            }
            DraftEntry::Canonical(CanonicalDraft::External {
                user_message_id,
                mut draft,
            }) => {
                if draft.content.is_empty()
                    && draft.reasoning.is_none()
                    && draft.segments.is_empty()
                    && draft.tool_calls.is_empty()
                    && draft.artifacts.is_empty()
                {
                    continue;
                }
                let Some(user_index) = conversation
                    .messages
                    .iter()
                    .position(|message| message.id == user_message_id && message.role == "user")
                else {
                    // The originating turn was removed.
                    continue;
                };
                for tool in &mut draft.tool_calls {
                    if matches!(
                        tool.status,
                        ToolCallStatus::Running | ToolCallStatus::Pending
                    ) {
                        tool.status = ToolCallStatus::Cancelled;
                    }
                }
                let after = user_index + 1;
                let insert_at = conversation.messages[after..]
                    .iter()
                    .position(|message| message.role == "user")
                    .map_or(conversation.messages.len(), |offset| after + offset);
                if let Some(history) = conversation.builtin_history.as_mut() {
                    history.bindings.entry(draft.id.clone()).or_insert(None);
                }
                conversation.messages.insert(insert_at, draft);
            }
            DraftEntry::Legacy(draft) => conversation.messages.push(draft),
        }
    }
    Ok(())
}

/// 读当前会话的草稿日志（每个 message_id 最后一行）。日志不存在或读失败时返回空。
/// 给同轮工具（例如 mixer 改图）查找主 JSON 里还没有的 artifact。
pub(crate) fn latest_drafts_for(app: &AppHandle, conversation_id: &str) -> Vec<ChatMessage> {
    let Ok(path) = storage::draft_journal_path(app, conversation_id) else {
        return Vec::new();
    };
    let Ok(content) = fs::read(path) else {
        return Vec::new();
    };
    latest_drafts_per_message(content)
}

/// 解析日志:每个 message_id 取最后一行(自包含快照,后写覆盖先写),
/// 保持首次出现的顺序;坏行(崩溃时写了半行)跳过。
pub(crate) fn latest_drafts_per_message(content: impl AsRef<[u8]>) -> Vec<ChatMessage> {
    latest_entries_per_message(content.as_ref())
        .unwrap_or_default()
        .into_iter()
        .map(|entry| entry.draft().clone())
        .collect()
}

fn latest_entries_per_message(content: &[u8]) -> Result<Vec<DraftEntry>, String> {
    let mut order: Vec<String> = Vec::new();
    let mut latest: HashMap<String, DraftEntry> = HashMap::new();
    let mut malformed = false;
    for line in content.split(|byte| *byte == b'\n') {
        if line.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        let entry = match serde_json::from_slice::<DraftEntry>(line) {
            Ok(entry) => entry,
            Err(error) if error.is_data() => {
                return Err(format!("Unsupported draft record: {error}"))
            }
            Err(_) => {
                malformed = true; // An interrupted append can leave a torn JSON or UTF-8 line.
                continue;
            }
        };
        let message = entry.draft();
        if !latest.contains_key(&message.id) {
            order.push(message.id.clone());
        }
        latest.insert(message.id.clone(), entry);
    }
    if latest.is_empty() && malformed && content.ends_with(b"\n") {
        return Err("Draft journal contains no readable complete record".into());
    }
    Ok(order
        .into_iter()
        .filter_map(|id| latest.remove(&id))
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn capped_journal_replaces_read_only_snapshot_without_truncating_it() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("kivio-journal-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("fixture.draft.jsonl");
        let file = fs::File::create(&path).unwrap();
        file.set_len(DRAFT_JOURNAL_MAX_BYTES + 1).unwrap();
        drop(file);
        fs::set_permissions(&path, fs::Permissions::from_mode(0o400)).unwrap();
        let line = format!(
            "{}\n",
            serde_json::to_string(&draft("new", "recoverable")).unwrap()
        );
        let result = append_line(&path, &line);
        assert!(
            result.is_ok(),
            "replace complete snapshot rather than opening old file for truncation: {result:?}"
        );
        let recovered = latest_drafts_per_message(&fs::read_to_string(&path).unwrap());
        assert_eq!(recovered[0].content, "recoverable");
        fs::remove_dir_all(dir).unwrap();
    }

    fn draft(id: &str, content: &str) -> ChatMessage {
        ChatMessage {
            turn_model: None,
            turn_diff: None,
            delegation_task_id: None,
            bot_direct_reply_to: None,
            bot_direct_message: None,
            irc_message: None,
            id: id.to_string(),
            role: "assistant".to_string(),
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
            stream_outcome: Some("interrupted".to_string()),
            usage: None,
            anchor_usage: None,
            cache_pair_input: None,
            cache_pair_read: None,
            run_duration_ms: None,
            group_id: None,
            provider_id: None,
            model: None,
            timestamp: 0,
            degraded: None,
        }
    }

    #[test]
    fn latest_drafts_takes_last_line_per_id_and_skips_bad_lines() {
        let lines = [
            serde_json::to_string(&draft("msg_a", "round 1")).unwrap(),
            "{ broken json".to_string(),
            serde_json::to_string(&draft("msg_b", "other run")).unwrap(),
            serde_json::to_string(&draft("msg_a", "round 2")).unwrap(),
            String::new(),
        ];
        let content = lines.join("\n");
        let drafts = latest_drafts_per_message(&content);
        assert_eq!(drafts.len(), 2);
        assert_eq!(drafts[0].id, "msg_a");
        assert_eq!(drafts[0].content, "round 2");
        assert_eq!(drafts[1].id, "msg_b");
    }

    #[test]
    fn committing_another_turn_retains_the_interrupted_checkpoint_for_restart() {
        let directory = tempfile::tempdir().unwrap();
        let journal = directory.path().join("conv_test.draft.jsonl");
        let partial = CanonicalDraft::External {
            user_message_id: "user".into(),
            draft: draft("msg_interrupted", "pending checkpoint"),
        };
        append_entry(&journal, &partial).unwrap();
        append_entry(&journal, &draft("msg_completed", "old content")).unwrap();
        remove_committed_draft(&journal, "msg_completed").unwrap();
        let mut reopened: super::super::Conversation = serde_json::from_value(serde_json::json!({
            "id": "conv_test", "title":"test", "provider_id":"provider", "model":"model",
            "created_at":1, "updated_at":1, "messages":[
                {"id":"user","role":"user","content":"prompt","timestamp":1},
                {"id":"msg_completed","role":"assistant","content":"final","timestamp":2}
            ]
        }))
        .unwrap();
        assert!(merge_pending(&mut reopened, Some(&journal), &[]).unwrap());
        assert_eq!(reopened.messages.len(), 3);
        assert_eq!(reopened.messages[1].content, "final");
        assert_eq!(reopened.messages[2].content, "pending checkpoint");
        remove_committed_draft(&journal, "msg_interrupted").unwrap();
        assert!(!journal.exists());
    }

    #[test]
    fn latest_drafts_empty_content_yields_nothing() {
        assert!(latest_drafts_per_message("").is_empty());
        assert!(latest_drafts_per_message("\n\n").is_empty());
    }

    #[test]
    fn external_draft_restores_partial_turn_once_even_after_a_torn_utf8_append() {
        let mut conversation: super::super::Conversation =
            serde_json::from_value(serde_json::json!({
                "id":"conv_test", "title":"test", "provider_id":"provider", "model":"model",
                "created_at":1, "updated_at":1,
                "agent_runtime":{"kind":"external","externalAgentId":"codex"},
                "messages":[
                    {"id":"first", "role":"user", "content":"start", "timestamp":1},
                    {"id":"next", "role":"user", "content":"continue", "timestamp":3}
                ]
            }))
            .unwrap();
        let mut partial = draft("msg_partial", "已检查");
        partial.reasoning = Some("正在整理".into());
        partial.tool_calls = serde_json::from_value(serde_json::json!([
            {"id":"read", "name":"Read", "status":"success", "result_preview":"saved result"},
            {"id":"check", "name":"Check", "status":"running"}
        ]))
        .unwrap();
        let directory = tempfile::tempdir().unwrap();
        let journal = directory.path().join("conv.draft.jsonl");
        append_entry(
            &journal,
            &CanonicalDraft::External {
                user_message_id: "first".into(),
                draft: partial,
            },
        )
        .unwrap();
        fs::OpenOptions::new()
            .append(true)
            .open(&journal)
            .unwrap()
            .write_all(b"{\"incomplete\":\"\xe5")
            .unwrap();

        let stream = directory.path().join("conv_test.msg_partial.stream.jsonl");
        fs::write(&stream, b"unrecognized stream header\n").unwrap();
        assert!(merge_pending(
            &mut conversation,
            Some(&journal),
            std::slice::from_ref(&stream)
        )
        .is_err());
        assert_eq!(conversation.messages.len(), 2);
        assert!(merge_pending(&mut conversation, Some(&journal), &[]).unwrap());
        // A surviving unreadable journal for the already committed reply is obsolete.
        assert!(!merge_pending(&mut conversation, Some(&journal), &[stream]).unwrap());
        assert_eq!(conversation.messages.len(), 3);
        let saved = &conversation.messages[1];
        assert_eq!(saved.content, "已检查");
        assert_eq!(saved.reasoning.as_deref(), Some("正在整理"));
        assert_eq!(saved.stream_outcome.as_deref(), Some("interrupted"));
        assert_eq!(saved.tool_calls[0].status, ToolCallStatus::Success);
        assert_eq!(
            saved.tool_calls[0].result_preview.as_deref(),
            Some("saved result")
        );
        assert_eq!(saved.tool_calls[1].status, ToolCallStatus::Cancelled);
        assert_eq!(conversation.messages[2].content, "continue");
        assert!(conversation.builtin_history.is_none());
    }

    #[test]
    fn process_exit_during_compaction_recovers_the_next_model_request_once() {
        use crate::chat::{
            protocol, session_history, stream_journal, CompactionBoundaryRecord, Conversation,
            ConversationContextSummary,
        };
        use kivio_agent_sdk::agent::{session::CompactionPlan, RuntimeMessage};
        const DIRECTORY: &str = "KIVIO_TEST_COMPACTION_WRITER";
        if let Some(root) = std::env::var_os(DIRECTORY) {
            let root = PathBuf::from(root);
            let mut context = tauri::test::mock_context(tauri::test::noop_assets());
            context.config_mut().app.app_directories_override = Some(
                tauri::utils::config::AppDirectoriesOverride::Root(root.clone()),
            );
            let app = tauri::test::mock_builder().build(context).unwrap();
            let mut conversation: Conversation = serde_json::from_value(serde_json::json!({
                "id":"conv_checkpoint", "title":"fixture", "provider_id":"provider", "model":"model",
                "created_at":1, "updated_at":1, "messages":[
                    {"id":"msg_old","role":"user","content":"archived original","timestamp":1},
                    {"id":"msg_answer","role":"assistant","content":"old answer","timestamp":2},
                    {"id":"msg_current","role":"user","content":"keep this follow-up","timestamp":3}
                ]
            })).unwrap();
            session_history::ensure_migrated(&mut conversation).unwrap();
            storage::write_conversation_file_at_path(
                &root.join("conv_checkpoint.sqlite3"),
                conversation.clone(),
            )
            .unwrap();
            let stored = conversation.builtin_history.as_ref().unwrap();
            let mut history = stored.snapshot.clone().into_history();
            let source_anchor = history.active_leaf();
            let first = history
                .context()
                .iter()
                .position(|m| m.text_content() == "archived original")
                .unwrap();
            let end = history
                .context()
                .iter()
                .position(|m| m.text_content() == "keep this follow-up")
                .unwrap();
            history
                .compact(CompactionPlan {
                    covered: first..end,
                    replacement: vec![RuntimeMessage::from("remember prior work")],
                })
                .unwrap();
            let boundary: CompactionBoundaryRecord = serde_json::from_value(serde_json::json!({
                "id":"boundary","summary_content":"remember prior work","source_until_message_id":"msg_answer",
                "display_after_message_id":"msg_current","token_estimate_before":25000,"token_estimate_after":200,"created_at":4,"trigger":"auto"
            })).unwrap();
            let summary: ConversationContextSummary = serde_json::from_value(serde_json::json!({
                "id":"summary","content":"remember prior work","source_until_message_id":"msg_answer","token_estimate_before":25000,
                "token_estimate_after":4,"created_at":4,"provider_id":"summary-provider","model":"summary-model"
            })).unwrap();
            let mut journal = stream_journal::StreamJournal::new(
                app.handle(),
                &conversation,
                protocol::empty_run_snapshot("conv_checkpoint", "run", "msg_reply", 0, None),
                |_| {},
            )
            .unwrap();
            journal
                .record_compaction(&stream_journal::CompactionCheckpoint {
                    snapshot: history.snapshot().unwrap(),
                    source_anchor,
                    source_branch_id: stored.active_branch_id.clone(),
                    records: Some((boundary.clone(), summary)),
                })
                .unwrap();
            if root.ends_with("after_event") {
                journal
                    .record_event(&protocol::ChatRunEvent::CompactionUpdated {
                        phase: "completed".into(),
                        trigger: Some("auto".into()),
                        boundary: Some((&boundary).into()),
                    })
                    .unwrap();
            }
            let journal_path = app
                .path()
                .app_data_dir()
                .unwrap()
                .join("conversations/.stream-drafts/conv_checkpoint.msg_reply.stream.sqlite3");
            fs::write(root.join("journal_path"), journal_path.to_str().unwrap()).unwrap();
            // Never run destructors, checkpoint the WAL on close, or commit the terminal message.
            std::process::exit(73);
        }
        let directory = tempfile::tempdir().unwrap();
        for point in ["before_event", "after_event"] {
            let root = directory.path().join(point);
            fs::create_dir(&root).unwrap();
            let status = std::process::Command::new(std::env::current_exe().unwrap())
                .arg("--exact")
                .arg(format!(
                    "{}::process_exit_during_compaction_recovers_the_next_model_request_once",
                    module_path!().split_once("::").unwrap().1
                ))
                .env(DIRECTORY, &root)
                .status()
                .unwrap();
            assert_eq!(status.code(), Some(73));
            let path = root.join("conv_checkpoint.sqlite3");
            let journals = vec![PathBuf::from(
                fs::read_to_string(root.join("journal_path")).unwrap(),
            )];
            let mut disk = storage::read_conversation_file(&path, "conv_checkpoint").unwrap();
            assert!(merge_pending(&mut disk, None, &journals).unwrap());
            storage::write_conversation_file_at_path(&path, disk).unwrap();
            let mut reopened = storage::read_conversation_file(&path, "conv_checkpoint").unwrap();
            assert!(!merge_pending(&mut reopened, None, &journals).unwrap());
            assert_eq!(reopened.context_state.compression_count, 1);
            assert_eq!(reopened.context_state.compaction_boundaries.len(), 1);
            assert_eq!(
                reopened.context_state.summary.as_ref().unwrap().model,
                "summary-model"
            );
            assert_eq!(reopened.messages[0].content, "archived original");
            let history = session_history::history(&reopened).unwrap();
            let context: Vec<_> = history
                .context()
                .iter()
                .map(RuntimeMessage::text_content)
                .collect();
            assert!(context.contains(&"remember prior work".into()));
            assert!(context.contains(&"keep this follow-up".into()));
            assert!(!context.contains(&"archived original".into()));
        }
    }

    #[test]
    fn canonical_journal_recovers_tools_compaction_and_branches_without_replaying_pending_calls() {
        use crate::chat::model::ModelRole;
        use kivio_agent_sdk::agent::{session::CompactionPlan, RuntimeMessage};
        let mut conversation: super::super::Conversation =
            serde_json::from_value(serde_json::json!({
                "id":"conv", "title":"test", "provider_id":"provider", "model":"model",
                "created_at":1, "updated_at":1,
                "messages":[{"id":"user", "role":"user", "content":"question", "timestamp":1}]
            }))
            .unwrap();
        super::super::session_history::ensure_migrated(&mut conversation).unwrap();
        let state = conversation.builtin_history.as_ref().unwrap();
        let source_anchor = state.snapshot.active_leaf();
        let source_branch_id = state.active_branch_id.clone();
        let mut history = state.snapshot.clone().into_history();
        history.push(RuntimeMessage::text(
            ModelRole::Assistant,
            "inactive answer",
        ));
        let inactive = history.active_leaf();
        history.switch_branch(source_anchor).unwrap();
        for value in [
            serde_json::json!({"role":"assistant","tool_calls":[{"id":"completed","type":"function","function":{"name":"write","arguments":"{}"}}]}),
            serde_json::json!({"role":"tool","tool_call_id":"completed","content":"written once"}),
        ] {
            history.push(RuntimeMessage::from_legacy(value).unwrap());
        }
        history
            .compact(CompactionPlan {
                covered: 1..history.context().len(),
                replacement: vec![RuntimeMessage::text(
                    ModelRole::User,
                    "summary of completed write",
                )],
            })
            .unwrap();
        let complete = history.active_leaf();
        history.push(RuntimeMessage::from_legacy(serde_json::json!({
            "role":"assistant","tool_calls":[{"id":"pending","type":"function","function":{"name":"write","arguments":"{}"}}]
        })).unwrap());
        let expected_entries = history.entries().to_vec();
        assert!(history.snapshot().is_err());
        let snapshot = interrupted_snapshot(&history).unwrap();
        assert_eq!(snapshot.active_leaf(), complete);
        let mut ui = draft("reply", "unfinished reply");
        ui.tool_calls = serde_json::from_value(serde_json::json!([
            {"id":"completed","name":"write","source":"native","arguments":"{}","status":"success","result_preview":"written once"},
            {"id":"pending","name":"write","source":"native","arguments":"{}","status":"cancelled","error":"interrupted"}
        ])).unwrap();
        let entry = DraftEntry::Canonical(CanonicalDraft::Session {
            snapshot,
            source_anchor,
            source_branch_id,
            draft: ui,
        });
        let dir = tempfile::tempdir().unwrap();
        let journal = dir.path().join("conv.draft.jsonl");
        append_line(&journal, &(serde_json::to_string(&entry).unwrap() + "\n")).unwrap();
        let content = fs::read_to_string(&journal).unwrap();
        assert_eq!(latest_drafts_per_message(&content)[0].tool_calls.len(), 2);
        merge_drafts(
            &mut conversation,
            latest_entries_per_message(content.as_bytes()).unwrap(),
        )
        .unwrap();
        let file = dir.path().join("conv.json");
        fs::write(&file, serde_json::to_vec(&conversation).unwrap()).unwrap();
        let reopened: super::super::Conversation =
            serde_json::from_slice(&fs::read(file).unwrap()).unwrap();
        let restored = reopened
            .builtin_history
            .as_ref()
            .unwrap()
            .snapshot
            .history();
        assert_eq!(restored.entries(), expected_entries);
        assert_eq!(restored.active_leaf(), complete);
        assert!(restored.leaves().contains(&inactive.unwrap()));
        assert!(!serde_json::to_string(restored.context())
            .unwrap()
            .contains("pending"));
        assert!(reopened.messages.last().unwrap().model_messages.is_empty());
        assert_eq!(
            reopened.messages.last().unwrap().tool_calls[1].status,
            super::super::ToolCallStatus::Cancelled
        );
        merge_drafts(
            &mut conversation,
            latest_entries_per_message(content.as_bytes()).unwrap(),
        )
        .unwrap();
        assert_eq!(conversation.messages.len(), 2);
    }

    #[test]
    fn mixed_journal_rejects_unbound_legacy_transcript_without_changing_the_conversation() {
        let mut conversation: super::super::Conversation =
            serde_json::from_value(serde_json::json!({
                "id":"conv", "title":"test", "provider_id":"provider", "model":"model",
                "created_at":1, "updated_at":1, "messages":[]
            }))
            .unwrap();
        super::super::session_history::ensure_migrated(&mut conversation).unwrap();
        let state = conversation.builtin_history.as_ref().unwrap();
        let canonical = DraftEntry::Canonical(CanonicalDraft::Session {
            snapshot: state.snapshot.clone(),
            source_anchor: state.snapshot.active_leaf(),
            source_branch_id: state.active_branch_id.clone(),
            draft: draft("new", "canonical"),
        });
        let mut legacy = draft("old", "legacy");
        legacy
            .api_messages
            .push(serde_json::json!({"role":"assistant", "content":"original fact"}));
        let content = format!(
            "{}\n{}\n",
            serde_json::to_string(&legacy).unwrap(),
            serde_json::to_string(&canonical).unwrap()
        );
        let before = serde_json::to_value(&conversation).unwrap();
        assert!(merge_drafts(
            &mut conversation,
            latest_entries_per_message(content.as_bytes()).unwrap(),
        )
        .is_err());
        assert_eq!(serde_json::to_value(&conversation).unwrap(), before);
        assert_eq!(
            latest_drafts_per_message(&content)[0].api_messages,
            legacy.api_messages
        );
    }
}
