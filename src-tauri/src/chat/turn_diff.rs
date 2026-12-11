//! Per-turn workspace file change summary and unified patch capture.
//!
//! Design invariants:
//! 1. **Zero `.git` mutation**: All temporary index files and newly hashed blobs live in an OS
//!    temp directory (`TempTurnDiffDir`) wired to `<git_common_dir>/objects` via
//!    `objects/info/alternates`. The user's `.git/index`, `.git/objects`, and `.git/refs` are
//!    never modified, and fsmonitor / split-index side effects are disabled per invocation.
//! 2. **Conversation-scoped attribution**:
//!    - Turns with no workspace-mutating tool calls (pure Q&A, interrupted research, read/search
//!      tools, or read/verification shell commands) immediately produce `None`.
//!    - Turns that only used explicit file-mutation tools scope both the summary and stored unified
//!      patch strictly to the repository paths touched by those tool calls.
//!    - Turns with unbounded mutations (mutating shell scripts, subagents, external tools) exclude
//!      files concurrently modified by peer Kivio conversations in the same repository as well as
//!      upstream commits imported via `git fetch` / `git pull`.
//! 3. **Non-blocking baseline & bounded work**: Pre-turn baseline capture runs on `spawn_blocking`
//!    concurrently with model/CLI startup; dirty repositories skip untracked files > 2 MiB and
//!    truncate stored unified patches at 512 KiB.

use std::collections::{HashMap, HashSet, VecDeque};
use std::fs;
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::{LazyLock, Mutex};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tauri::AppHandle;
use wait_timeout::ChildExt;

const TURN_DIFF_PREFIX: &str = "turndiff-";
const GIT_TIMEOUT_SECS: u64 = 5;
const MAX_UNTRACKED_FILE_BYTES: u64 = 2 * 1024 * 1024;
const MAX_PATCH_BYTES: usize = 512 * 1024;
const MAX_LISTED_FILES: usize = 200;
const ADD_BATCH_SIZE: usize = 100;
const PATCH_PATHSPEC_BATCH_CHARS: usize = 16_000;
/// Prefix every explicit pathspec so git treats it literally: a tracked `app/[id]/page.tsx`
/// would otherwise be globbed and pull in unrelated siblings that the turn filter excluded.
const LITERAL_PATHSPEC_PREFIX: &str = ":(literal)";
const MAX_PEER_MUTATION_ENTRIES: usize = 2_048;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema, ts_rs::TS)]
#[serde(rename_all = "camelCase")]
#[ts(rename_all = "camelCase")]
pub struct TurnDiffFile {
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub old_path: Option<String>,
    /// `"A"` | `"M"` | `"D"` | `"R"`
    pub status: String,
    pub additions: usize,
    pub deletions: usize,
    #[serde(default)]
    pub binary: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema, ts_rs::TS)]
#[serde(rename_all = "camelCase")]
#[ts(rename_all = "camelCase")]
pub struct TurnDiffSummary {
    pub total_files: usize,
    pub additions: usize,
    pub deletions: usize,
    #[serde(default)]
    pub files: Vec<TurnDiffFile>,
    #[serde(default)]
    pub truncated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub diff_id: Option<String>,
}

pub fn is_valid_turn_diff_id(id: &str) -> bool {
    let Some(uuid) = id.strip_prefix(TURN_DIFF_PREFIX) else {
        return false;
    };
    uuid::Uuid::parse_str(uuid).is_ok_and(|parsed| parsed.hyphenated().to_string() == uuid)
}

#[derive(Debug, Clone)]
struct ActiveRepoTurn {
    conversation_id: String,
    repo_key: String,
    workdir: PathBuf,
    repo_root: PathBuf,
}

#[derive(Debug, Clone)]
struct PeerMutationRecord {
    seq: u64,
    conversation_id: String,
    repo_key: String,
    path_key: String,
}

#[derive(Default)]
struct PeerMutationTracker {
    next_seq: u64,
    next_token: u64,
    active_turns: HashMap<u64, ActiveRepoTurn>,
    mutations: VecDeque<PeerMutationRecord>,
}

impl PeerMutationTracker {
    fn register_turn(
        &mut self,
        conversation_id: String,
        repo_key: String,
        workdir: PathBuf,
        repo_root: PathBuf,
    ) -> (u64, u64) {
        self.next_token = self.next_token.wrapping_add(1);
        let token = self.next_token;
        let baseline_seq = self.next_seq;
        self.active_turns.insert(
            token,
            ActiveRepoTurn {
                conversation_id,
                repo_key,
                workdir,
                repo_root,
            },
        );
        (token, baseline_seq)
    }

    fn unregister_turn(&mut self, token: u64) {
        self.active_turns.remove(&token);
    }

    fn record_paths<'a>(
        &mut self,
        conversation_id: &str,
        repo_key: &str,
        paths: impl IntoIterator<Item = &'a str>,
    ) {
        for raw in paths {
            let key = normalize_match_key(raw);
            if key.is_empty() {
                continue;
            }
            self.next_seq = self.next_seq.saturating_add(1);
            self.mutations.push_back(PeerMutationRecord {
                seq: self.next_seq,
                conversation_id: conversation_id.to_string(),
                repo_key: repo_key.to_string(),
                path_key: key,
            });
            while self.mutations.len() > MAX_PEER_MUTATION_ENTRIES {
                self.mutations.pop_front();
            }
        }
    }

    fn peer_mutated_keys_since(
        &self,
        repo_key: &str,
        conversation_id: &str,
        baseline_seq: u64,
    ) -> HashSet<String> {
        self.mutations
            .iter()
            .filter(|item| {
                item.seq > baseline_seq
                    && item.repo_key == repo_key
                    && item.conversation_id != conversation_id
            })
            .map(|item| item.path_key.clone())
            .collect()
    }
}

static PEER_TRACKER: LazyLock<Mutex<PeerMutationTracker>> =
    LazyLock::new(|| Mutex::new(PeerMutationTracker::default()));

struct ActiveTurnRegistration {
    token: u64,
}

impl Drop for ActiveTurnRegistration {
    fn drop(&mut self) {
        if let Ok(mut tracker) = PEER_TRACKER.lock() {
            tracker.unregister_turn(self.token);
        }
    }
}

/// Observe live protocol events so explicit file-writing tools record path ownership immediately,
/// even before a concurrent conversation's turn finishes.
pub(crate) fn observe_protocol(event: &crate::chat::protocol::ChatProtocolEvent) {
    let crate::chat::protocol::ChatProtocolEvent::Run(envelope) = event else {
        return;
    };
    let crate::chat::protocol::ChatRunEvent::ToolUpdated { tool } = &envelope.event else {
        return;
    };
    if matches!(tool.status.as_str(), "error" | "pending") {
        return;
    }
    let record = crate::chat::ToolCallRecord {
        id: tool.id.clone(),
        name: tool.name.clone(),
        source: tool.source.clone(),
        server_id: tool.server_id.clone(),
        arguments: tool.arguments_preview.clone(),
        status: crate::chat::ToolCallStatus::Success,
        result_preview: tool.result_preview.clone(),
        error: tool.error.clone(),
        duration_ms: tool.duration_ms,
        started_at: tool.started_at,
        completed_at: tool.completed_at,
        round: tool.round,
        sensitive: tool.sensitive,
        artifacts: Vec::new(),
        trace_id: tool.trace_id.clone(),
        span_id: tool.span_id.clone(),
        structured_content: tool.structured_content.clone(),
    };
    observe_tool_update(&envelope.conversation_id, &record);
}

fn observe_tool_update(conversation_id: &str, tool: &crate::chat::ToolCallRecord) {
    if conversation_id.is_empty() {
        return;
    }
    let active_contexts: Vec<(String, PathBuf, PathBuf)> = {
        let Ok(tracker) = PEER_TRACKER.lock() else {
            return;
        };
        tracker
            .active_turns
            .values()
            .filter(|turn| turn.conversation_id == conversation_id)
            .map(|turn| {
                (
                    turn.repo_key.clone(),
                    turn.workdir.clone(),
                    turn.repo_root.clone(),
                )
            })
            .collect()
    };
    if active_contexts.is_empty() {
        return;
    }
    for (repo_key, workdir, repo_root) in active_contexts {
        let extracted = extract_explicit_tool_paths(tool, &workdir, &repo_root);
        if extracted.repo_paths.is_empty() {
            continue;
        }
        if let Ok(mut tracker) = PEER_TRACKER.lock() {
            tracker.record_paths(
                conversation_id,
                &repo_key,
                extracted.repo_paths.iter().map(String::as_str),
            );
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum TurnMutationScope {
    /// No tool in this turn could mutate workspace files.
    None,
    /// Only explicit file-mutation tools ran; restrict diff capture strictly to these paths.
    Paths {
        repo_paths: HashSet<String>,
        outside_repo_touched: bool,
    },
    /// Potentially mutating shell/subagent/external tools ran.
    Unbounded {
        explicit_repo_paths: HashSet<String>,
        had_file_tools: bool,
    },
}

pub(crate) struct TurnDiffCapture {
    pub summary: TurnDiffSummary,
    pub patch: Option<String>,
}

struct TempTurnDiffDir {
    path: PathBuf,
}

impl TempTurnDiffDir {
    fn create() -> Option<Self> {
        let path = std::env::temp_dir().join(format!("kivio-turndiff-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&path).ok()?;
        Some(Self { path })
    }

    fn objects_dir(&self) -> PathBuf {
        self.path.join("objects")
    }
}

impl Drop for TempTurnDiffDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

pub(crate) struct TurnDiffBaseline {
    conversation_id: String,
    isolated_worktree: bool,
    workdir: PathBuf,
    repo_root: PathBuf,
    repo_key: String,
    git_dir: PathBuf,
    common_objects_dir: PathBuf,
    scratch: TempTurnDiffDir,
    pre_tree: String,
    start_head: Option<String>,
    captured_at_secs: u64,
    baseline_seq: u64,
    _registration: Option<ActiveTurnRegistration>,
}

pub(crate) fn spawn_baseline(
    conversation_id: &str,
    workdir: Option<PathBuf>,
    isolated_worktree: bool,
) -> Option<tauri::async_runtime::JoinHandle<Option<TurnDiffBaseline>>> {
    let dir = workdir.filter(|p| !p.as_os_str().is_empty())?;
    let conv_id = conversation_id.to_string();
    Some(tauri::async_runtime::spawn_blocking(move || {
        capture_baseline_sync(&conv_id, &dir, isolated_worktree)
    }))
}

pub(crate) async fn finish_turn_diff(
    app: &AppHandle,
    conversation_id: &str,
    baseline_task: Option<tauri::async_runtime::JoinHandle<Option<TurnDiffBaseline>>>,
    tool_calls: &[crate::chat::ToolCallRecord],
) -> Option<TurnDiffSummary> {
    let baseline = baseline_task?.await.ok()??;
    let scope = classify_turn_mutation_scope(tool_calls, &baseline.workdir, &baseline.repo_root);
    match &scope {
        TurnMutationScope::None => return None,
        TurnMutationScope::Paths { repo_paths, .. } => {
            if !repo_paths.is_empty() && !conversation_id.is_empty() {
                if let Ok(mut tracker) = PEER_TRACKER.lock() {
                    tracker.record_paths(
                        conversation_id,
                        &baseline.repo_key,
                        repo_paths.iter().map(String::as_str),
                    );
                }
            }
        }
        TurnMutationScope::Unbounded {
            explicit_repo_paths,
            ..
        } => {
            if !explicit_repo_paths.is_empty() && !conversation_id.is_empty() {
                if let Ok(mut tracker) = PEER_TRACKER.lock() {
                    tracker.record_paths(
                        conversation_id,
                        &baseline.repo_key,
                        explicit_repo_paths.iter().map(String::as_str),
                    );
                }
            }
        }
    }

    let capture =
        tauri::async_runtime::spawn_blocking(move || finish_capture_sync(baseline, scope))
            .await
            .ok()??;

    let mut summary = capture.summary;
    if let Some(patch) = capture.patch.filter(|p| !p.trim().is_empty()) {
        let diff_id = format!("{TURN_DIFF_PREFIX}{}", uuid::Uuid::new_v4());
        let saved_id = diff_id.clone();
        if crate::chat::repository::repository(app)
            .with_existing_conversation_storage(app, conversation_id, move |app, id| {
                write_turn_diff_patch(app, id, &saved_id, &patch)
            })
            .await
            .is_ok()
        {
            summary.diff_id = Some(diff_id);
        }
    }
    Some(summary)
}

fn write_turn_diff_patch(
    app: &AppHandle,
    conversation_id: &str,
    diff_id: &str,
    patch: &str,
) -> Result<(), String> {
    if !is_valid_turn_diff_id(diff_id) {
        return Err("无效的差异附件标识".to_string());
    }
    let attachments_dir =
        crate::chat::storage::conversation_attachments_path(app, conversation_id)?;
    fs::create_dir_all(&attachments_dir)
        .map_err(|e| format!("无法创建附件目录 {}: {e}", attachments_dir.display()))?;
    let final_path = attachments_dir.join(format!("{diff_id}.patch"));
    let temp_path = attachments_dir.join(format!(".{diff_id}.patch.tmp.{}", uuid::Uuid::new_v4()));
    let write_res = (|| -> Result<(), String> {
        let mut file =
            fs::File::create(&temp_path).map_err(|e| format!("无法写入差异临时文件: {e}"))?;
        file.write_all(patch.as_bytes())
            .map_err(|e| format!("无法写入差异内容: {e}"))?;
        file.sync_all()
            .map_err(|e| format!("无法同步差异文件: {e}"))?;
        drop(file);
        fs::rename(&temp_path, &final_path).map_err(|e| format!("无法落盘差异文件: {e}"))?;
        Ok(())
    })();
    if write_res.is_err() {
        let _ = fs::remove_file(&temp_path);
    }
    write_res
}

#[tauri::command]
pub(crate) async fn chat_get_turn_diff(
    app: AppHandle,
    conversation_id: String,
    diff_id: String,
) -> Result<String, String> {
    if !is_valid_turn_diff_id(&diff_id) {
        return Err("无效的差异附件标识".to_string());
    }
    crate::chat::repository::repository(&app)
        .with_existing_conversation_storage(&app, &conversation_id, move |app, id| {
            let attachments_dir = crate::chat::storage::conversation_attachments_path(app, id)?;
            let path = attachments_dir.join(format!("{diff_id}.patch"));
            fs::read_to_string(&path).map_err(|e| format!("读取本轮差异失败: {e}"))
        })
        .await
}

// ---------------------------------------------------------------------------
// Tool Mutation Attribution
// ---------------------------------------------------------------------------

fn fold_ident(raw: &str) -> String {
    raw.chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

fn clean_raw_path(raw: &str) -> &str {
    let trimmed = raw.trim();
    trimmed
        .strip_prefix(r"\\?\")
        .or_else(|| trimmed.strip_prefix("//?/"))
        .unwrap_or(trimmed)
}

fn normalize_lexical_path(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                if !matches!(
                    out.components().next_back(),
                    Some(Component::RootDir | Component::Prefix(_)) | None
                ) {
                    out.pop();
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

fn normalize_posix_slashes(path: &Path) -> String {
    normalize_lexical_path(path)
        .to_string_lossy()
        .replace('\\', "/")
        .trim_end_matches('/')
        .to_string()
}

fn normalize_repo_key(repo_root: &Path) -> String {
    let resolved =
        fs::canonicalize(repo_root).unwrap_or_else(|_| normalize_lexical_path(repo_root));
    let mut text = clean_raw_path(&resolved.to_string_lossy())
        .replace('\\', "/")
        .trim_end_matches('/')
        .to_string();
    if cfg!(any(windows, target_os = "macos")) {
        text.make_ascii_lowercase();
    }
    text
}

fn normalize_match_key(repo_rel_path: &str) -> String {
    let cleaned = clean_raw_path(repo_rel_path)
        .replace('\\', "/")
        .trim_start_matches("./")
        .trim_matches('/')
        .to_string();
    if cfg!(any(windows, target_os = "macos")) {
        cleaned.to_lowercase()
    } else {
        cleaned
    }
}

enum RepoPathResolution {
    Inside(String),
    Outside,
}

fn resolve_tool_repo_path(
    raw: &str,
    workdir: &Path,
    repo_root: &Path,
) -> Option<RepoPathResolution> {
    let cleaned = clean_raw_path(raw);
    if cleaned.is_empty() {
        return None;
    }
    let raw_path = Path::new(cleaned);
    let joined = if raw_path.is_absolute() {
        normalize_lexical_path(raw_path)
    } else {
        normalize_lexical_path(&workdir.join(raw_path))
    };

    let candidate_str = normalize_posix_slashes(&joined);
    let root_str = normalize_posix_slashes(repo_root);
    if let Some(rel) = strip_repo_prefix(&candidate_str, &root_str) {
        return if rel.is_empty() {
            None
        } else {
            Some(RepoPathResolution::Inside(rel))
        };
    }

    // Fallback for symlinked workdirs (e.g. macOS /var -> /private/var)
    if let Ok(canon_root) = fs::canonicalize(repo_root) {
        let canon_root_str = clean_raw_path(&canon_root.to_string_lossy())
            .replace('\\', "/")
            .trim_end_matches('/')
            .to_string();
        let canon_candidate = canonicalize_existing_prefix(&joined);
        let canon_candidate_str = clean_raw_path(&canon_candidate.to_string_lossy())
            .replace('\\', "/")
            .trim_end_matches('/')
            .to_string();
        if let Some(rel) = strip_repo_prefix(&canon_candidate_str, &canon_root_str) {
            return if rel.is_empty() {
                None
            } else {
                Some(RepoPathResolution::Inside(rel))
            };
        }
    }

    Some(RepoPathResolution::Outside)
}

fn canonicalize_existing_prefix(path: &Path) -> PathBuf {
    let mut cur = path;
    let mut tail: Vec<std::ffi::OsString> = Vec::new();
    while !cur.exists() {
        let Some(name) = cur.file_name() else {
            return path.to_path_buf();
        };
        tail.push(name.to_os_string());
        let Some(parent) = cur.parent() else {
            return path.to_path_buf();
        };
        cur = parent;
    }
    let Ok(mut base) = fs::canonicalize(cur) else {
        return path.to_path_buf();
    };
    for part in tail.into_iter().rev() {
        base.push(part);
    }
    base
}

fn strip_repo_prefix(candidate: &str, root: &str) -> Option<String> {
    if root.is_empty() {
        return None;
    }
    if candidate == root {
        return Some(String::new());
    }
    if let Some(rest) = candidate
        .strip_prefix(root)
        .and_then(|s| s.strip_prefix('/'))
    {
        return Some(rest.trim_matches('/').to_string());
    }
    if cfg!(any(windows, target_os = "macos")) {
        let cand_fold = candidate.to_lowercase();
        let root_fold = root.to_lowercase();
        if cand_fold == root_fold {
            return Some(String::new());
        }
        if cand_fold.starts_with(&root_fold) && candidate.as_bytes().get(root.len()) == Some(&b'/')
        {
            return Some(candidate[root.len() + 1..].trim_matches('/').to_string());
        }
    }
    None
}

#[derive(Default)]
struct ExtractedToolPaths {
    is_explicit_file_tool: bool,
    repo_paths: HashSet<String>,
    outside_repo_touched: bool,
}

impl ExtractedToolPaths {
    fn push_raw(&mut self, raw: &str, workdir: &Path, repo_root: &Path) {
        if let Some(res) = resolve_tool_repo_path(raw, workdir, repo_root) {
            match res {
                RepoPathResolution::Inside(rel) => {
                    self.repo_paths.insert(rel);
                }
                RepoPathResolution::Outside => {
                    self.outside_repo_touched = true;
                }
            }
        }
    }
}

fn parse_json_object(raw: &str) -> Option<serde_json::Map<String, Value>> {
    match serde_json::from_str::<Value>(raw).ok()? {
        Value::Object(map) => Some(map),
        _ => None,
    }
}

fn is_kivio_mcp_call(tool: &crate::chat::ToolCallRecord) -> bool {
    if tool
        .server_id
        .as_deref()
        .is_some_and(|s| s.eq_ignore_ascii_case("kivio-server") || s.eq_ignore_ascii_case("kivio"))
    {
        return true;
    }
    let lower = tool.name.trim().to_ascii_lowercase();
    lower.starts_with("mcp__kivio-server__")
        || lower.starts_with("mcp__kivio__")
        || lower.starts_with("mcp_kivio-server_")
        || lower.starts_with("mcp_kivio_")
        || lower.starts_with("kivio-server/")
        || lower.starts_with("kivio/")
}

fn structured_is_noop_or_failed(structured: Option<&serde_json::Map<String, Value>>) -> bool {
    let Some(obj) = structured else {
        return false;
    };
    if obj.get("toolDraft").is_some_and(Value::is_object) {
        return false;
    }
    obj.get("ok") == Some(&Value::Bool(false))
        || obj.get("targetTouched") == Some(&Value::Bool(false))
        || obj.get("target_touched") == Some(&Value::Bool(false))
        || obj.get("operation").and_then(Value::as_str) == Some("noop")
}

fn collect_patch_header_paths(
    patch_text: &str,
    out: &mut ExtractedToolPaths,
    workdir: &Path,
    repo_root: &Path,
) {
    for line in patch_text.lines() {
        let trimmed = line.trim();
        for prefix in [
            "*** Update File: ",
            "*** Add File: ",
            "*** Delete File: ",
            "*** Move to: ",
        ] {
            if let Some(rest) = trimmed.strip_prefix(prefix) {
                out.push_raw(rest.trim(), workdir, repo_root);
            }
        }
        for prefix in ["--- a/", "+++ b/"] {
            if let Some(rest) = trimmed.strip_prefix(prefix) {
                let path = rest.split('\t').next().unwrap_or(rest).trim();
                if path != "/dev/null" {
                    out.push_raw(path, workdir, repo_root);
                }
            }
        }
    }
}

fn collect_paths_from_arg_map(
    map: &serde_json::Map<String, Value>,
    out: &mut ExtractedToolPaths,
    workdir: &Path,
    repo_root: &Path,
) {
    for key in [
        "path",
        "Path",
        "file_path",
        "filePath",
        "notebook_path",
        "notebookPath",
        "target_file",
        "TargetFile",
        "relative_path",
        "relativePath",
        "AbsolutePath",
        "absolute_path",
        "source",
        "src",
        "from",
        "old_path",
        "oldPath",
        "destination",
        "dest",
        "to",
        "new_path",
        "newPath",
        "move_path",
        "movePath",
    ] {
        if let Some(val) = map.get(key).and_then(Value::as_str) {
            out.push_raw(val, workdir, repo_root);
        }
    }
    if let Some(paths) = map.get("paths").and_then(Value::as_array) {
        for p in paths.iter().filter_map(Value::as_str) {
            out.push_raw(p, workdir, repo_root);
        }
    }
    if let Some(changes) = map.get("changes").and_then(Value::as_array) {
        for change in changes.iter().filter_map(Value::as_object) {
            collect_paths_from_arg_map(change, out, workdir, repo_root);
            if let Some(kind_obj) = change.get("kind").and_then(Value::as_object) {
                collect_paths_from_arg_map(kind_obj, out, workdir, repo_root);
            }
        }
    }
    if let Some(files) = map.get("files").and_then(Value::as_array) {
        for file in files.iter().filter_map(Value::as_object) {
            if file.get("operation").and_then(Value::as_str) == Some("noop") {
                continue;
            }
            collect_paths_from_arg_map(file, out, workdir, repo_root);
        }
    }
    for patch_key in ["patch", "input", "diff"] {
        if let Some(patch_str) = map.get(patch_key).and_then(Value::as_str) {
            if patch_str.contains("*** ") || patch_str.contains("+++ b/") {
                collect_patch_header_paths(patch_str, out, workdir, repo_root);
            }
        }
    }
}

fn acp_frame<'a>(
    structured: Option<&'a serde_json::Map<String, Value>>,
    args: Option<&'a serde_json::Map<String, Value>>,
) -> Option<&'a serde_json::Map<String, Value>> {
    for candidate in [structured, args].into_iter().flatten() {
        if matches!(
            candidate.get("sessionUpdate").and_then(Value::as_str),
            Some("tool_call" | "tool_call_update")
        ) {
            return Some(candidate);
        }
    }
    None
}

fn resolve_acp_action_name(frame: &serde_json::Map<String, Value>, fallback_name: &str) -> String {
    if let Some(name) = frame
        .get("_meta")
        .and_then(Value::as_object)
        .and_then(|m| m.get("x.ai/tool"))
        .and_then(Value::as_object)
        .and_then(|x| x.get("name"))
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
    {
        return name.trim().to_string();
    }
    for key in ["toolName", "name"] {
        if let Some(name) = frame
            .get(key)
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
        {
            return name.trim().to_string();
        }
    }
    if let Some(variant) = frame
        .get("rawInput")
        .or_else(|| frame.get("args"))
        .and_then(Value::as_object)
        .and_then(|i| i.get("variant"))
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
    {
        return variant.trim().to_string();
    }
    let title = frame
        .get("title")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(fallback_name)
        .trim();
    if let Some(action) = parse_title_tool_prefix(title) {
        return action;
    }
    match frame.get("kind").and_then(Value::as_str) {
        Some("read") => "read".to_string(),
        Some("edit") => "edit".to_string(),
        Some("delete") => "delete".to_string(),
        Some("move") => "move".to_string(),
        Some("execute") => "run_command".to_string(),
        Some("search") => "grep".to_string(),
        Some("fetch") => "web_fetch".to_string(),
        Some("think") => "think".to_string(),
        _ => fallback_name.to_string(),
    }
}

fn parse_title_tool_prefix(title: &str) -> Option<String> {
    let lower = title.trim().to_ascii_lowercase();
    for prefix in ["running ", "run "] {
        if let Some(rest) = lower.strip_prefix(prefix) {
            let token = rest.trim_end_matches('?').trim();
            if !token.is_empty() && token.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
                return Some(token.to_string());
            }
        }
    }
    if lower.starts_with("apply patch") || lower.starts_with("apply_patch") {
        return Some("apply_patch".to_string());
    }
    let first = lower
        .split(|c: char| c.is_whitespace() || c == ':')
        .next()
        .unwrap_or("");
    match first {
        "read" | "read_file" | "view_file" | "edit" | "edit_file" | "write" | "write_file"
        | "delete" | "move" | "grep" | "glob" | "glob_files" | "search_files" | "list_dir"
        | "web_search" | "websearch" | "web_fetch" | "webfetch" | "fetch" => {
            Some(first.to_string())
        }
        _ => None,
    }
}

fn is_explicit_file_tool_folded(
    folded: &str,
    args: Option<&serde_json::Map<String, Value>>,
) -> bool {
    if folded == "strreplaceeditor" {
        return args.and_then(|m| m.get("command")).and_then(Value::as_str) != Some("view");
    }
    matches!(
        folded,
        "write"
            | "writefile"
            | "writetofile"
            | "edit"
            | "editfile"
            | "multiedit"
            | "notebookedit"
            | "applypatch"
            | "patch"
            | "replace"
            | "strreplacefile"
            | "searchreplace"
            | "hashlineedit"
            | "replacefilecontent"
            | "multireplacefilecontent"
            | "filechange"
            | "delete"
            | "deletefile"
            | "removefile"
            | "move"
            | "movefile"
            | "rename"
            | "renamefile"
            | "copy"
            | "copyfile"
    )
}

fn is_shell_tool_folded(folded: &str) -> bool {
    matches!(
        folded,
        "bash"
            | "pwsh"
            | "powershell"
            | "cmd"
            | "shell"
            | "terminal"
            | "runcommand"
            | "runshellcommand"
            | "runterminalcmd"
            | "runterminalcommand"
            | "commandexecution"
    )
}

fn is_readonly_tool_folded(folded: &str) -> bool {
    matches!(
        folded,
        "read"
            | "readfile"
            | "viewfile"
            | "readmanyfiles"
            | "readmediafile"
            | "hashlineread"
            | "codexreadfile"
            | "notebookread"
            | "readimage"
            | "viewimage"
            | "imageview"
            | "viewfileoutline"
            | "viewcodeitem"
            | "cordisinspect"
            | "grep"
            | "grepsearch"
            | "hashlinegrep"
            | "codexgrepfiles"
            | "searchfiles"
            | "codesearch"
            | "glob"
            | "globfiles"
            | "findbyname"
            | "listdir"
            | "listdirectory"
            | "list"
            | "codexlistdir"
            | "websearch"
            | "searchweb"
            | "googlewebsearch"
            | "googlesearch"
            | "xsearch"
            | "webfetch"
            | "fetchurl"
            | "webextract"
            | "readurlcontent"
            | "webfindinpage"
            | "todowrite"
            | "todoread"
            | "settodolist"
            | "todolist"
            | "updatesteps"
            | "updatefocus"
            | "updatetopic"
            | "askuser"
            | "askuserquestion"
            | "askquestion"
            | "question"
            | "clarify"
            | "enterplanmode"
            | "exitplanmode"
            | "planenter"
            | "planexit"
            | "saveplan"
            | "skill"
            | "activateskill"
            | "skillview"
            | "skillslist"
            | "memorysearch"
            | "sessionsearch"
            | "toolsearch"
            | "searchtool"
            | "htmlrender"
            | "htmlpreview"
            | "present"
            | "presentartifacts"
            | "mixervisions"
            | "mixervision"
            | "visionanalyze"
            | "imagegen"
            | "imagegeneration"
            | "generateimage"
            | "videogen"
            | "imagetovideo"
            | "referencetovideo"
            | "lsp"
            | "think"
            | "sleep"
            | "clock"
            | "wait"
            | "nativetaskwait"
            | "waitagent"
            | "waittasks"
            | "waitfor"
            | "waitcommandsorsubagents"
            | "taskoutput"
            | "gettaskoutput"
            | "getcommandorsubagentoutput"
            | "readbackgroundoutput"
            | "commandstatus"
            | "managetask"
            | "listbackgroundprocesses"
            | "process"
            | "processmanage"
            | "joboutput"
            | "joblist"
            | "jobkill"
            | "killtask"
            | "killcommandorsubagent"
            | "killterminalcommand"
            | "taskstop"
            | "taskget"
            | "getgoal"
            | "creategoal"
            | "updategoal"
            | "reportgoalprogress"
            // `delegate_task` 不在这里：子代理默认继承同一个 checkout，能在父轮"只委派"时改动
            // 工作区文件（与 `task`/`agent`/`invoke_subagent` 一致），否则父轮会显示"本轮无改动"。
            | "orchestratorcapabilities"
            | "taskstatus"
            | "listmcpresources"
            | "readmcpresource"
            | "listmcpresourcestool"
            | "readmcpresourcetool"
            | "searchmarketplace"
            | "listpluginaccounts"
            | "listsubagentmodels"
            | "usersteer"
            | "userfollowup"
    )
}

fn extract_explicit_tool_paths(
    tool: &crate::chat::ToolCallRecord,
    workdir: &Path,
    repo_root: &Path,
) -> ExtractedToolPaths {
    let mut out = ExtractedToolPaths::default();
    if matches!(
        tool.status,
        crate::chat::ToolCallStatus::Error | crate::chat::ToolCallStatus::Pending
    ) || is_kivio_mcp_call(tool)
    {
        return out;
    }

    let structured = tool.structured_content.as_ref().and_then(Value::as_object);
    if structured_is_noop_or_failed(structured) {
        return out;
    }

    let args = parse_json_object(&tool.arguments);
    let frame = acp_frame(structured, args.as_ref());
    let effective_name = match frame {
        Some(f) => resolve_acp_action_name(f, &tool.name),
        None => parse_title_tool_prefix(&tool.name).unwrap_or_else(|| tool.name.clone()),
    };
    let folded = fold_ident(&effective_name);

    // Structured file payloads (Kivio native write/edit/delete/move/copy & Codex fileChange)
    if let Some(obj) = structured.filter(|o| !o.get("toolDraft").is_some_and(Value::is_object)) {
        if obj.get("files").is_some_and(Value::is_array) {
            out.is_explicit_file_tool = true;
            collect_paths_from_arg_map(obj, &mut out, workdir, repo_root);
        } else if obj.contains_key("additions") || obj.contains_key("removals") {
            for key in ["resolvedPath", "resolved_path", "path"] {
                if let Some(p) = obj.get(key).and_then(Value::as_str) {
                    out.is_explicit_file_tool = true;
                    out.push_raw(p, workdir, repo_root);
                }
            }
        }
    }

    let effective_args = frame
        .and_then(|f| f.get("rawInput").or_else(|| f.get("args")))
        .and_then(Value::as_object)
        .or(args.as_ref());

    if is_explicit_file_tool_folded(&folded, effective_args) {
        out.is_explicit_file_tool = true;
        if let Some(map) = effective_args {
            collect_paths_from_arg_map(map, &mut out, workdir, repo_root);
        }
        if let Some(f) = frame {
            if let Some(locs) = f.get("locations").and_then(Value::as_array) {
                for loc in locs.iter().filter_map(Value::as_object) {
                    if let Some(p) = loc.get("path").and_then(Value::as_str) {
                        out.push_raw(p, workdir, repo_root);
                    }
                }
            }
            if let Some(files) = f
                .get("rawOutput")
                .and_then(Value::as_object)
                .and_then(|r| r.get("metadata"))
                .and_then(Value::as_object)
                .and_then(|m| m.get("files"))
                .and_then(Value::as_array)
            {
                for file in files.iter().filter_map(Value::as_object) {
                    collect_paths_from_arg_map(file, &mut out, workdir, repo_root);
                }
            }
            // Title fallback like "Edit src/foo.ts"
            let title = f
                .get("title")
                .and_then(Value::as_str)
                .unwrap_or(&tool.name)
                .trim();
            if out.repo_paths.is_empty() && !out.outside_repo_touched {
                if let Some((_, rest)) = title.split_once([' ', ':']) {
                    let candidate = rest.trim();
                    if !candidate.is_empty() {
                        out.push_raw(candidate, workdir, repo_root);
                    }
                }
            }
        } else if out.repo_paths.is_empty() && !out.outside_repo_touched {
            if let Some((_, rest)) = tool.name.trim().split_once([' ', ':']) {
                let candidate = rest.trim();
                if !candidate.is_empty() {
                    out.push_raw(candidate, workdir, repo_root);
                }
            }
        }
    }

    out
}

pub(crate) fn classify_turn_mutation_scope(
    calls: &[crate::chat::ToolCallRecord],
    workdir: &Path,
    repo_root: &Path,
) -> TurnMutationScope {
    let mut repo_paths = HashSet::new();
    let mut outside_repo_touched = false;
    let mut had_file_tools = false;
    let mut unbounded = false;

    for call in calls {
        if matches!(
            call.status,
            crate::chat::ToolCallStatus::Error | crate::chat::ToolCallStatus::Pending
        ) || is_kivio_mcp_call(call)
        {
            continue;
        }
        let structured = call.structured_content.as_ref().and_then(Value::as_object);
        if structured_is_noop_or_failed(structured) {
            continue;
        }

        let explicit = extract_explicit_tool_paths(call, workdir, repo_root);
        if explicit.is_explicit_file_tool {
            had_file_tools = true;
            if explicit.repo_paths.is_empty() && !explicit.outside_repo_touched {
                // Explicit file mutation tool without an extractable path -> fall back safely.
                unbounded = true;
            } else {
                repo_paths.extend(explicit.repo_paths);
                outside_repo_touched |= explicit.outside_repo_touched;
            }
            continue;
        }

        let args = parse_json_object(&call.arguments);
        let frame = acp_frame(structured, args.as_ref());
        let effective_name = match frame {
            Some(f) => resolve_acp_action_name(f, &call.name),
            None => parse_title_tool_prefix(&call.name).unwrap_or_else(|| call.name.clone()),
        };
        let folded = fold_ident(&effective_name);

        if is_readonly_tool_folded(&folded) {
            continue;
        }

        if is_shell_tool_folded(&folded) {
            let effective_args = frame
                .and_then(|f| f.get("rawInput").or_else(|| f.get("args")))
                .and_then(Value::as_object)
                .or(args.as_ref());
            if is_codex_readonly_command_actions(effective_args) {
                continue;
            }
            let cmd = extract_shell_command_text(effective_args, frame);
            if cmd.as_deref().is_some_and(is_non_mutating_shell_command) {
                continue;
            }
            unbounded = true;
            continue;
        }

        // Subagents (`task`, `agent`, `invoke_subagent`), `eval`, or unknown third-party MCP tools
        unbounded = true;
    }

    if unbounded {
        TurnMutationScope::Unbounded {
            explicit_repo_paths: repo_paths,
            had_file_tools,
        }
    } else if had_file_tools {
        TurnMutationScope::Paths {
            repo_paths,
            outside_repo_touched,
        }
    } else {
        TurnMutationScope::None
    }
}

fn is_codex_readonly_command_actions(args: Option<&serde_json::Map<String, Value>>) -> bool {
    let Some(actions) = args
        .and_then(|m| m.get("commandActions"))
        .and_then(Value::as_array)
        .filter(|a| !a.is_empty())
    else {
        return false;
    };
    actions.iter().all(|item| {
        matches!(
            item.as_object()
                .and_then(|o| o.get("type"))
                .and_then(Value::as_str),
            Some("read" | "listFiles" | "search")
        )
    })
}

fn extract_shell_command_text(
    args: Option<&serde_json::Map<String, Value>>,
    frame: Option<&serde_json::Map<String, Value>>,
) -> Option<String> {
    if let Some(map) = args {
        for key in [
            "command",
            "CommandLine",
            "commandLine",
            "command_line",
            "cmd",
        ] {
            if let Some(text) = map
                .get(key)
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
            {
                return Some(text.trim().to_string());
            }
            if let Some(arr) = map.get(key).and_then(Value::as_array) {
                let parts: Vec<&str> = arr.iter().filter_map(Value::as_str).collect();
                if let [shell, flag, inner] = parts.as_slice() {
                    let sh = shell.to_ascii_lowercase();
                    if (sh.ends_with("bash")
                        || sh.ends_with("sh")
                        || sh.ends_with("zsh")
                        || sh.ends_with("pwsh")
                        || sh.ends_with("powershell")
                        || sh.ends_with("powershell.exe")
                        || sh.ends_with("cmd.exe"))
                        && matches!(*flag, "-c" | "-lc" | "-Command" | "-command" | "/c" | "/C")
                    {
                        return Some(inner.trim().to_string());
                    }
                }
                if !parts.is_empty() {
                    return Some(parts.join(" "));
                }
            }
        }
    }
    frame
        .and_then(|f| f.get("title"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// Conservatively identifies shell commands that only inspect files or run read-only checks/tests
/// without writing workspace source files (e.g., `rg`, `git status`, `tsc --noEmit`, `vitest run`,
/// `cargo check`, `cargo test`, `eslint` without `--fix`).
pub(crate) fn is_non_mutating_shell_command(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.contains('\n') || trimmed.contains('\r') {
        return false;
    }
    let sanitized = strip_benign_redirections(trimmed);
    if sanitized.contains('>')
        || sanitized.contains('<')
        || sanitized.contains('`')
        || sanitized.contains("$(")
    {
        return false;
    }
    let Some(segments) = split_shell_segments(&sanitized, false) else {
        return false;
    };
    !segments.is_empty() && segments.iter().all(|seg| is_non_mutating_segment(seg))
}

fn strip_benign_redirections(input: &str) -> String {
    let mut s = input.to_string();
    for pat in [
        "2>&1",
        "1>&2",
        "&>/dev/null",
        "2>/dev/null",
        "1>/dev/null",
        ">/dev/null",
        "2> /dev/null",
        "> /dev/null",
        "2>$null",
        "1>$null",
        ">$null",
        "2> $null",
        "> $null",
    ] {
        s = s.replace(pat, " ");
    }
    s
}

pub(crate) fn split_shell_segments(
    input: &str,
    allow_background: bool,
) -> Option<Vec<Vec<String>>> {
    let mut segments: Vec<Vec<String>> = Vec::new();
    let mut current_tokens: Vec<String> = Vec::new();
    let mut token = String::new();
    let mut quote: Option<char> = None;
    let mut chars = input.chars().peekable();

    while let Some(ch) = chars.next() {
        if let Some(q) = quote {
            if ch == '\\' && q == '"' {
                if let Some(escaped) = chars.next() {
                    token.push(escaped);
                    continue;
                }
            }
            if ch == q {
                quote = None;
            } else {
                token.push(ch);
            }
            continue;
        }
        match ch {
            '\'' | '"' => quote = Some(ch),
            '\\' => {
                if let Some(next) = chars.next() {
                    token.push(next);
                } else {
                    token.push('\\');
                }
            }
            c if c.is_ascii_whitespace() && c != '\n' => {
                if !token.is_empty() {
                    current_tokens.push(std::mem::take(&mut token));
                }
            }
            ';' | '\n' => {
                if !token.is_empty() {
                    current_tokens.push(std::mem::take(&mut token));
                }
                if !current_tokens.is_empty() {
                    segments.push(std::mem::take(&mut current_tokens));
                }
            }
            '|' => {
                if chars.peek() == Some(&'|') {
                    let _ = chars.next();
                }
                if !token.is_empty() {
                    current_tokens.push(std::mem::take(&mut token));
                }
                if !current_tokens.is_empty() {
                    segments.push(std::mem::take(&mut current_tokens));
                }
            }
            '&' => {
                let conjunction = chars.peek() == Some(&'&');
                if conjunction || allow_background {
                    if conjunction {
                        chars.next();
                    }
                    if !token.is_empty() {
                        current_tokens.push(std::mem::take(&mut token));
                    }
                    if !current_tokens.is_empty() {
                        segments.push(std::mem::take(&mut current_tokens));
                    }
                } else {
                    // Backgrounding `&` is treated conservatively as non-trivial
                    return None;
                }
            }
            _ => token.push(ch),
        }
    }
    if quote.is_some() {
        return None;
    }
    if !token.is_empty() {
        current_tokens.push(token);
    }
    if !current_tokens.is_empty() {
        segments.push(current_tokens);
    }
    Some(segments)
}

pub(crate) fn is_env_assignment(tok: &str) -> bool {
    let Some((name, _)) = tok.split_once('=') else {
        return false;
    };
    !name.is_empty()
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        && !name.chars().next().unwrap().is_ascii_digit()
}

fn strip_exec_basename(cmd: &str) -> String {
    let base = cmd
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(cmd)
        .to_ascii_lowercase();
    base.strip_suffix(".exe")
        .or_else(|| base.strip_suffix(".cmd"))
        .or_else(|| base.strip_suffix(".ps1"))
        .unwrap_or(&base)
        .to_string()
}

fn has_mutating_check_flag(args: &[String]) -> bool {
    args.iter().any(|arg| {
        matches!(
            arg.as_str(),
            "--fix"
                | "--fix-dry-run=false"
                | "-u"
                | "--update"
                | "--update-snapshots"
                | "--write"
                | "-w"
                | "--in-place"
                | "-i"
        ) || arg.starts_with("--output")
            || arg.starts_with("--out")
    })
}

fn is_non_mutating_segment(tokens: &[String]) -> bool {
    let mut idx = 0;
    while idx < tokens.len() && is_env_assignment(&tokens[idx]) {
        idx += 1;
    }
    if idx >= tokens.len() {
        return true;
    }
    let head = strip_exec_basename(&tokens[idx]);
    let rest = &tokens[idx + 1..];

    // cd / Set-Location / chcp prelude in compound commands
    if matches!(
        head.as_str(),
        "cd" | "pushd" | "popd" | "set-location" | "chcp"
    ) {
        return true;
    }

    // Pure inspection / search / listing commands
    if matches!(
        head.as_str(),
        "rg" | "grep"
            | "egrep"
            | "fgrep"
            | "ag"
            | "ls"
            | "dir"
            | "pwd"
            | "whoami"
            | "which"
            | "where"
            | "type"
            | "cat"
            | "head"
            | "tail"
            | "wc"
            | "stat"
            | "file"
            | "echo"
            | "true"
            | "false"
            | "get-childitem"
            | "get-content"
            | "get-item"
            | "get-itemproperty"
            | "get-location"
            | "select-string"
            | "select-object"
            | "where-object"
            | "measure-object"
            | "format-table"
            | "format-list"
            | "out-string"
            | "write-output"
            | "test-path"
    ) {
        return true;
    }

    if head == "git" {
        return is_readonly_git_invocation(rest);
    }

    if head == "npx" || head == "bunx" {
        let mut sub_idx = 0;
        while sub_idx < rest.len() && rest[sub_idx].starts_with('-') {
            sub_idx += 1;
        }
        if sub_idx >= rest.len() {
            return false;
        }
        return is_non_mutating_segment(&rest[sub_idx..]);
    }

    if matches!(head.as_str(), "tsc" | "vue-tsc") {
        return rest
            .iter()
            .any(|a| a.eq_ignore_ascii_case("--noemit") || a.eq_ignore_ascii_case("-noemit"));
    }

    if matches!(
        head.as_str(),
        "vitest" | "jest" | "pytest" | "pyright" | "mypy" | "ruff"
    ) {
        if head == "ruff" {
            return rest.first().is_some_and(|s| s == "check") && !has_mutating_check_flag(rest);
        }
        return !has_mutating_check_flag(rest);
    }

    if matches!(head.as_str(), "eslint" | "oxlint" | "biome") {
        if head == "biome" {
            return matches!(
                rest.first().map(String::as_str),
                Some("check" | "lint" | "ci")
            ) && !has_mutating_check_flag(rest);
        }
        return !has_mutating_check_flag(rest);
    }

    if head == "node" {
        return rest
            .iter()
            .any(|a| a == "--test" || a == "--check" || a == "-v" || a == "--version")
            && !has_mutating_check_flag(rest);
    }

    if head == "cargo" {
        let sub = rest
            .iter()
            .find(|a| !a.starts_with('-'))
            .map(String::as_str);
        return match sub {
            Some("check" | "test" | "bench" | "metadata" | "tree" | "version") => {
                !has_mutating_check_flag(rest)
            }
            Some("clippy") => !has_mutating_check_flag(rest),
            Some("fmt") => rest.iter().any(|a| a == "--check"),
            _ => false,
        };
    }

    if head == "go" {
        return matches!(
            rest.first().map(String::as_str),
            Some("test" | "vet" | "version")
        ) && !has_mutating_check_flag(rest);
    }

    if matches!(head.as_str(), "npm" | "pnpm" | "yarn" | "bun") {
        return is_readonly_package_script(rest);
    }

    false
}

fn is_readonly_package_script(args: &[String]) -> bool {
    if has_mutating_check_flag(args) {
        return false;
    }
    let mut i = 0;
    while i < args.len() {
        let tok = args[i].as_str();
        if matches!(
            tok,
            "-C" | "--prefix" | "--dir" | "--filter" | "-w" | "--workspace"
        ) {
            i += 2;
            continue;
        }
        if tok.starts_with('-') {
            i += 1;
            continue;
        }
        if tok == "test" || tok == "t" {
            return true;
        }
        if tok == "run" || tok == "run-script" {
            let Some(script) = args.get(i + 1).map(|s| s.to_ascii_lowercase()) else {
                return false;
            };
            return is_readonly_script_name(&script);
        }
        return is_readonly_script_name(&tok.to_ascii_lowercase());
    }
    false
}

fn is_readonly_script_name(script: &str) -> bool {
    if script.contains("generate")
        || script.contains("sync")
        || script.contains("write")
        || script.contains("fix")
        || script.contains("format")
        || script.contains("fmt")
        || script.contains("build")
    {
        return false;
    }
    script == "test"
        || script.starts_with("test:")
        || script == "typecheck"
        || script.starts_with("typecheck:")
        || script == "lint"
        || script.starts_with("lint:")
        || script == "check"
        || script.ends_with(":check")
}

fn is_readonly_git_invocation(args: &[String]) -> bool {
    let mut i = 0;
    while i < args.len() {
        let tok = args[i].as_str();
        if matches!(tok, "-C" | "-c" | "--git-dir" | "--work-tree") {
            i += 2;
            continue;
        }
        if tok.starts_with('-') {
            i += 1;
            continue;
        }
        let sub_args = &args[i + 1..];
        return match tok {
            "status" | "diff" | "diff-tree" | "diff-index" | "diff-files" | "log" | "show"
            | "grep" | "ls-files" | "ls-tree" | "rev-parse" | "rev-list" | "shortlog"
            | "describe" | "blame" | "cat-file" | "for-each-ref" | "name-rev" | "merge-base"
            | "version" => !sub_args.iter().any(|a| a.starts_with("--output")),
            "branch" => sub_args.iter().all(|a| {
                matches!(
                    a.as_str(),
                    "-a" | "--all"
                        | "-r"
                        | "--remotes"
                        | "-v"
                        | "-vv"
                        | "--list"
                        | "--show-current"
                )
            }),
            _ => false,
        };
    }
    false
}

// ---------------------------------------------------------------------------
// Git Process & Tree Snapshot Execution
// ---------------------------------------------------------------------------

fn configure_git_command(command: &mut Command) {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        unsafe {
            command.pre_exec(|| {
                if libc::setsid() == -1 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x08000000;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x00000200;
        command.creation_flags(CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP);
    }
}

fn kill_git_process_tree(pid: u32, child: &mut Child) {
    #[cfg(unix)]
    unsafe {
        libc::kill(-(pid as libc::pid_t), libc::SIGKILL);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x08000000;
        let _ = Command::new("taskkill")
            .args(["/T", "/F", "/PID", &pid.to_string()])
            .creation_flags(CREATE_NO_WINDOW)
            .output();
    }
    let _ = child.kill();
    let _ = child.wait();
}

fn run_git_raw(
    workdir: &Path,
    args: &[&str],
    extra_env: &[(&str, &Path)],
    stdin_bytes: Option<&[u8]>,
) -> Option<Output> {
    let mut command = Command::new("git");
    configure_git_command(&mut command);
    command
        .args([
            "-c",
            "gc.auto=0",
            "-c",
            "maintenance.auto=false",
            "-c",
            "core.fsmonitor=false",
            "-c",
            "core.splitIndex=false",
            "-c",
            "splitIndex.sharedIndexExpire=never",
        ])
        .args(args)
        .current_dir(workdir)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("LC_ALL", "C")
        .stdin(if stdin_bytes.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (key, value) in extra_env {
        command.env(key, value);
    }
    let mut child = command.spawn().ok()?;
    if let Some(bytes) = stdin_bytes {
        if let Some(mut stdin) = child.stdin.take() {
            let _ = stdin.write_all(bytes);
        }
    }
    const MAX_CAPTURE_BYTES: u64 = 4 * 1024 * 1024;
    let mut stdout_pipe = child.stdout.take()?;
    let mut stderr_pipe = child.stderr.take()?;
    let stdout_reader = thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = (&mut stdout_pipe)
            .take(MAX_CAPTURE_BYTES)
            .read_to_end(&mut buf);
        let _ = std::io::copy(&mut stdout_pipe, &mut std::io::sink());
        buf
    });
    let stderr_reader = thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = (&mut stderr_pipe)
            .take(MAX_CAPTURE_BYTES)
            .read_to_end(&mut buf);
        let _ = std::io::copy(&mut stderr_pipe, &mut std::io::sink());
        buf
    });
    let pid = child.id();
    let status = match child.wait_timeout(Duration::from_secs(GIT_TIMEOUT_SECS)) {
        Ok(Some(status)) => status,
        _ => {
            kill_git_process_tree(pid, &mut child);
            let _ = stdout_reader.join();
            let _ = stderr_reader.join();
            return None;
        }
    };
    let stdout = stdout_reader.join().ok()?;
    let stderr = stderr_reader.join().ok()?;
    Some(Output {
        status,
        stdout,
        stderr,
    })
}

fn resolve_git_path(base: &Path, raw: &str) -> PathBuf {
    let p = Path::new(raw.trim());
    if p.is_absolute() {
        p.to_path_buf()
    } else {
        base.join(p)
    }
}

fn ensure_scratch_object_store(
    scratch: &TempTurnDiffDir,
    common_objects_dir: &Path,
) -> Option<PathBuf> {
    let objects = scratch.objects_dir();
    let info_dir = objects.join("info");
    let pack_dir = objects.join("pack");
    fs::create_dir_all(&info_dir).ok()?;
    fs::create_dir_all(&pack_dir).ok()?;
    let alternates = info_dir.join("alternates");
    if !alternates.exists() {
        let normalized = common_objects_dir.to_string_lossy().replace('\\', "/");
        fs::write(&alternates, format!("{normalized}\n")).ok()?;
    }
    Some(objects)
}

fn read_head_commit_oid(repo_root: &Path) -> Option<String> {
    let out = run_git_raw(
        repo_root,
        &["rev-parse", "--verify", "--quiet", "HEAD^{commit}"],
        &[],
        None,
    )?;
    if !out.status.success() {
        return None;
    }
    let oid = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (!oid.is_empty()).then_some(oid)
}

fn capture_tree_oid(
    repo_root: &Path,
    git_dir: &Path,
    common_objects_dir: &Path,
    scratch: &TempTurnDiffDir,
    index_name: &str,
) -> Option<String> {
    let status_out = run_git_raw(
        repo_root,
        &["status", "--porcelain=v1", "-z", "-uall"],
        &[],
        None,
    )?;
    if !status_out.status.success() {
        return None;
    }

    // Fast path: clean working tree & index -> HEAD^{tree} (or empty tree on unborn HEAD).
    if status_out.stdout.is_empty() {
        if let Some(head_out) = run_git_raw(
            repo_root,
            &["rev-parse", "--verify", "--quiet", "HEAD^{tree}"],
            &[],
            None,
        ) {
            if head_out.status.success() {
                let oid = String::from_utf8_lossy(&head_out.stdout).trim().to_string();
                if !oid.is_empty() {
                    return Some(oid);
                }
            }
        }
        let objects = ensure_scratch_object_store(scratch, common_objects_dir)?;
        let empty = run_git_raw(
            repo_root,
            &["hash-object", "-t", "tree", "-w", "--stdin"],
            &[("GIT_OBJECT_DIRECTORY", &objects)],
            Some(b""),
        )?;
        if !empty.status.success() {
            return None;
        }
        let oid = String::from_utf8_lossy(&empty.stdout).trim().to_string();
        return (!oid.is_empty()).then_some(oid);
    }

    let objects = ensure_scratch_object_store(scratch, common_objects_dir)?;
    let temp_index = scratch.path.join(index_name);
    let real_index = git_dir.join("index");
    let _ = fs::remove_file(&temp_index);
    if real_index.is_file() {
        fs::copy(&real_index, &temp_index).ok()?;
    }

    let env = [
        ("GIT_INDEX_FILE", temp_index.as_path()),
        ("GIT_OBJECT_DIRECTORY", objects.as_path()),
        ("GIT_QUARANTINE_PATH", objects.as_path()),
    ];

    // Stage tracked modifications and deletions against the temp index.
    if real_index.is_file() {
        let update = run_git_raw(repo_root, &["add", "-u", "--", "."], &env, None)?;
        if !update.status.success() {
            return None;
        }
    }

    // Stage untracked files (excluding nested git directories and oversized blobs).
    let untracked = parse_untracked_from_porcelain_z(&status_out.stdout, repo_root);
    for chunk in untracked.chunks(ADD_BATCH_SIZE) {
        // Literal pathspec: status output is authoritative, but `git add` would still glob a
        // path like `app/[id]/page.tsx` and stage unrelated siblings.
        let owned: Vec<String> = chunk
            .iter()
            .map(|path| format!("{LITERAL_PATHSPEC_PREFIX}{path}"))
            .collect();
        let mut args: Vec<&str> = Vec::with_capacity(owned.len() + 2);
        args.push("add");
        args.push("--");
        args.extend(owned.iter().map(String::as_str));
        let added = run_git_raw(repo_root, &args, &env, None)?;
        if !added.status.success() {
            return None;
        }
    }

    let tree_out = run_git_raw(repo_root, &["write-tree"], &env, None)?;
    let _ = fs::remove_file(&temp_index);
    if !tree_out.status.success() {
        return None;
    }
    let oid = String::from_utf8_lossy(&tree_out.stdout).trim().to_string();
    (!oid.is_empty()).then_some(oid)
}

fn parse_untracked_from_porcelain_z(raw: &[u8], repo_root: &Path) -> Vec<String> {
    let mut paths = Vec::new();
    let mut iter = raw.split(|&b| b == 0);
    while let Some(entry) = iter.next() {
        if entry.len() < 4 {
            continue;
        }
        let status = &entry[..2];
        // Rename/copy entries in porcelain v1 -z consume an extra NUL-terminated old path.
        if matches!(status[0], b'R' | b'C') || matches!(status[1], b'R' | b'C') {
            let _ = iter.next();
            continue;
        }
        if status != b"??" {
            continue;
        }
        let Ok(rel) = std::str::from_utf8(&entry[3..]) else {
            continue;
        };
        if rel.is_empty() || rel.ends_with('/') {
            continue;
        }
        let full = repo_root.join(rel);
        if let Ok(meta) = fs::symlink_metadata(&full) {
            if meta.is_dir() || (meta.is_file() && meta.len() > MAX_UNTRACKED_FILE_BYTES) {
                continue;
            }
        }
        paths.push(rel.to_string());
    }
    paths
}

fn capture_baseline_sync(
    conversation_id: &str,
    workdir: &Path,
    isolated_worktree: bool,
) -> Option<TurnDiffBaseline> {
    if !workdir.is_dir() {
        return None;
    }
    let rev = run_git_raw(
        workdir,
        &[
            "rev-parse",
            "--show-toplevel",
            "--git-dir",
            "--git-common-dir",
        ],
        &[],
        None,
    )?;
    if !rev.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&rev.stdout);
    let mut lines = text.lines();
    let repo_root = resolve_git_path(workdir, lines.next()?);
    let git_dir = resolve_git_path(workdir, lines.next()?);
    let common_dir = resolve_git_path(workdir, lines.next()?);
    let common_objects_dir = common_dir.join("objects");
    if !repo_root.is_dir() || !common_objects_dir.is_dir() {
        return None;
    }

    let captured_at_secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let start_head = read_head_commit_oid(&repo_root);
    let scratch = TempTurnDiffDir::create()?;
    let pre_tree = capture_tree_oid(
        &repo_root,
        &git_dir,
        &common_objects_dir,
        &scratch,
        "index-pre",
    )?;
    let repo_key = normalize_repo_key(&repo_root);
    let (registration, baseline_seq) = if conversation_id.is_empty() {
        (None, 0)
    } else if let Ok(mut tracker) = PEER_TRACKER.lock() {
        let (token, seq) = tracker.register_turn(
            conversation_id.to_string(),
            repo_key.clone(),
            workdir.to_path_buf(),
            repo_root.clone(),
        );
        (Some(ActiveTurnRegistration { token }), seq)
    } else {
        (None, 0)
    };

    Some(TurnDiffBaseline {
        conversation_id: conversation_id.to_string(),
        isolated_worktree,
        workdir: workdir.to_path_buf(),
        repo_root,
        repo_key,
        git_dir,
        common_objects_dir,
        scratch,
        pre_tree,
        start_head,
        captured_at_secs,
        baseline_seq,
        _registration: registration,
    })
}

fn empty_zero_capture() -> TurnDiffCapture {
    TurnDiffCapture {
        summary: TurnDiffSummary {
            total_files: 0,
            additions: 0,
            deletions: 0,
            files: Vec::new(),
            truncated: false,
            diff_id: None,
        },
        patch: None,
    }
}

fn file_matches_key_set(file: &TurnDiffFile, keys: &HashSet<String>) -> bool {
    if keys.contains(&normalize_match_key(&file.path)) {
        return true;
    }
    file.old_path
        .as_deref()
        .is_some_and(|old| keys.contains(&normalize_match_key(old)))
}

/// When `HEAD` moved during an unbounded turn (e.g. `git pull` / `git fetch` + merge/rebase),
/// compute the set of paths authored locally rather than delivered by remote fetch reflogs.
fn list_authored_match_keys_if_head_moved(
    baseline: &TurnDiffBaseline,
    post_tree: &str,
    env: &[(&str, &Path)],
) -> Option<HashSet<String>> {
    let start_head = baseline.start_head.as_deref()?;
    let end_head = read_head_commit_oid(&baseline.repo_root)?;
    if start_head == end_head {
        return None;
    }

    let since_arg = format!("--since=@{}", baseline.captured_at_secs);
    let reflog_out = run_git_raw(
        &baseline.repo_root,
        &[
            "-c",
            "log.showSignature=false",
            "log",
            "--walk-reflogs",
            "--all",
            &since_arg,
            "--format=%H %gD %gs",
        ],
        env,
        None,
    )?;
    if !reflog_out.status.success() {
        return None;
    }

    let mut fetched_tips = HashSet::new();
    let mut created_here = HashSet::new();
    for line in String::from_utf8_lossy(&reflog_out.stdout).lines() {
        let mut parts = line.splitn(3, ' ');
        let commit = parts.next().unwrap_or("");
        let selector = parts.next().unwrap_or("");
        let subject = parts.next().unwrap_or("");
        if commit.is_empty() {
            continue;
        }
        if selector.starts_with("refs/remotes/") {
            if subject != "update by push" {
                fetched_tips.insert(commit.to_string());
            }
        } else if !is_ref_move_subject(subject) {
            created_here.insert(commit.to_string());
        }
    }
    if fetched_tips.is_empty() {
        return None;
    }

    let mut rev_stdin = String::new();
    for tip in &fetched_tips {
        rev_stdin.push_str(tip);
        rev_stdin.push('\n');
    }
    rev_stdin.push('^');
    rev_stdin.push_str(start_head);
    rev_stdin.push('\n');
    let imported_out = run_git_raw(
        &baseline.repo_root,
        &["rev-list", &since_arg, "--stdin"],
        env,
        Some(rev_stdin.as_bytes()),
    )?;
    if !imported_out.status.success() {
        return None;
    }
    let imported_commits: HashSet<String> = String::from_utf8_lossy(&imported_out.stdout)
        .lines()
        .map(str::trim)
        .filter(|c| !c.is_empty() && !created_here.contains(*c))
        .map(str::to_string)
        .collect();
    if imported_commits.is_empty() {
        return None;
    }

    let mut authored = HashSet::new();
    // Working tree deltas at turn start and turn end always belong to local state.
    for (a, b) in [
        (start_head, baseline.pre_tree.as_str()),
        (&end_head, post_tree),
    ] {
        if let Some(out) = run_git_raw(
            &baseline.repo_root,
            &[
                "diff-tree",
                "-r",
                "--name-only",
                "-z",
                "--no-commit-id",
                a,
                b,
            ],
            env,
            None,
        ) {
            if out.status.success() {
                for raw in out.stdout.split(|&b| b == 0) {
                    if let Ok(p) = std::str::from_utf8(raw) {
                        let key = normalize_match_key(p);
                        if !key.is_empty() {
                            authored.insert(key);
                        }
                    }
                }
            }
        }
    }

    let range = format!("{start_head}..{end_head}");
    if let Some(recent_out) = run_git_raw(
        &baseline.repo_root,
        &["rev-list", &since_arg, &range],
        env,
        None,
    ) {
        if recent_out.status.success() {
            let own_commits: Vec<&str> = std::str::from_utf8(&recent_out.stdout)
                .unwrap_or("")
                .lines()
                .map(str::trim)
                .filter(|c| !c.is_empty() && !imported_commits.contains(*c))
                .collect();
            if !own_commits.is_empty() {
                let stdin = format!("{}\n", own_commits.join("\n"));
                if let Some(paths_out) = run_git_raw(
                    &baseline.repo_root,
                    &[
                        "-c",
                        "log.showSignature=false",
                        "log",
                        "--no-walk=unsorted",
                        "--stdin",
                        "--format=",
                        "--diff-merges=remerge",
                        "--name-only",
                        "-z",
                    ],
                    env,
                    Some(stdin.as_bytes()),
                ) {
                    if paths_out.status.success() {
                        for raw in paths_out.stdout.split(|&b| b == 0) {
                            if let Ok(p) = std::str::from_utf8(raw) {
                                let key = normalize_match_key(p);
                                if !key.is_empty() {
                                    authored.insert(key);
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    Some(authored)
}

fn is_ref_move_subject(subject: &str) -> bool {
    let lower = subject.to_ascii_lowercase();
    lower.starts_with("checkout:")
        || lower.starts_with("pull")
        || lower.starts_with("merge ")
        || lower.starts_with("Fast-forward")
        || lower.starts_with("fast-forward")
        || lower.starts_with("reset:")
        || lower.starts_with("rebase")
}

fn capture_patch_for_files(
    repo_root: &Path,
    pre_tree: &str,
    post_tree: &str,
    env: &[(&str, &Path)],
    filter_files: Option<&[TurnDiffFile]>,
) -> (Option<String>, bool) {
    let Some(subset) = filter_files else {
        let Some(patch_out) = run_git_raw(
            repo_root,
            &[
                "-c",
                "core.quotePath=false",
                "diff-tree",
                "-p",
                "-M",
                "--unified=3",
                "--no-commit-id",
                pre_tree,
                post_tree,
            ],
            env,
            None,
        ) else {
            return (None, false);
        };
        if !patch_out.status.success() {
            return (None, false);
        }
        let raw_patch = String::from_utf8_lossy(&patch_out.stdout).into_owned();
        let (clipped, clipped_flag) = truncate_utf8_lines(raw_patch, MAX_PATCH_BYTES);
        return (Some(clipped), clipped_flag);
    };

    if subset.is_empty() {
        return (None, false);
    }

    // Batch pathspecs to stay well below Windows's 32,767-char command-line limit.
    // Paths are passed as `:(literal)` pathspecs: git otherwise globs them, so a tracked file
    // named `app/[id]/page.tsx` would also pull in every sibling that matches the pattern
    // (e.g. `app/i/page.tsx`) — i.e. changes the turn filter deliberately excluded.
    let mut batches: Vec<Vec<String>> = Vec::new();
    let mut current: Vec<String> = Vec::new();
    let mut chars_used = 0usize;
    for file in subset {
        let extra = file.path.len()
            + file.old_path.as_ref().map_or(0, |o| o.len() + 4)
            + 4
            + LITERAL_PATHSPEC_PREFIX.len() * 2;
        if !current.is_empty() && chars_used + extra > PATCH_PATHSPEC_BATCH_CHARS {
            batches.push(std::mem::take(&mut current));
            chars_used = 0;
        }
        if let Some(old) = file.old_path.as_deref() {
            current.push(format!("{LITERAL_PATHSPEC_PREFIX}{old}"));
        }
        current.push(format!("{LITERAL_PATHSPEC_PREFIX}{}", file.path));
        chars_used += extra;
    }
    if !current.is_empty() {
        batches.push(current);
    }

    let mut combined = String::new();
    for batch in batches {
        let mut args: Vec<&str> = vec![
            "-c",
            "core.quotePath=false",
            "diff-tree",
            "-p",
            "-M",
            "--unified=3",
            "--no-commit-id",
            pre_tree,
            post_tree,
            "--",
        ];
        args.extend(batch.iter().map(String::as_str));
        let Some(patch_out) = run_git_raw(repo_root, &args, env, None) else {
            return (None, false);
        };
        if !patch_out.status.success() {
            return (None, false);
        }
        combined.push_str(&String::from_utf8_lossy(&patch_out.stdout));
        if combined.len() > MAX_PATCH_BYTES {
            let (clipped, _) = truncate_utf8_lines(combined, MAX_PATCH_BYTES);
            return (Some(clipped), true);
        }
    }
    let (clipped, clipped_flag) = truncate_utf8_lines(combined, MAX_PATCH_BYTES);
    (Some(clipped), clipped_flag)
}

fn finish_capture_sync(
    baseline: TurnDiffBaseline,
    scope: TurnMutationScope,
) -> Option<TurnDiffCapture> {
    let (had_file_tools, outside_repo_only) = match &scope {
        TurnMutationScope::None => return None,
        TurnMutationScope::Paths {
            repo_paths,
            outside_repo_touched,
        } => {
            if repo_paths.is_empty() {
                // Only paths outside this Git repo were touched -> return None so frontend
                // tool-call fallback can display outside-repo edits without claiming repo changes.
                return if *outside_repo_touched {
                    None
                } else {
                    Some(empty_zero_capture())
                };
            }
            (true, false)
        }
        TurnMutationScope::Unbounded { had_file_tools, .. } => (*had_file_tools, false),
    };
    let _ = outside_repo_only;

    let post_tree = capture_tree_oid(
        &baseline.repo_root,
        &baseline.git_dir,
        &baseline.common_objects_dir,
        &baseline.scratch,
        "index-post",
    )?;
    if post_tree == baseline.pre_tree {
        return had_file_tools.then_some(empty_zero_capture());
    }

    let objects = ensure_scratch_object_store(&baseline.scratch, &baseline.common_objects_dir)?;
    let env = [("GIT_OBJECT_DIRECTORY", objects.as_path())];

    let raw_out = run_git_raw(
        &baseline.repo_root,
        &[
            "diff-tree",
            "-r",
            "-M",
            "--raw",
            "-z",
            "--no-commit-id",
            &baseline.pre_tree,
            &post_tree,
        ],
        &env,
        None,
    )?;
    let numstat_out = run_git_raw(
        &baseline.repo_root,
        &[
            "diff-tree",
            "-r",
            "-M",
            "--numstat",
            "-z",
            "--no-commit-id",
            &baseline.pre_tree,
            &post_tree,
        ],
        &env,
        None,
    )?;
    if !raw_out.status.success() || !numstat_out.status.success() {
        return None;
    }

    let status_map = parse_raw_status_z(&raw_out.stdout);
    let raw_all_files = parse_numstat_z(&numstat_out.stdout, &status_map);
    let unfiltered_count = raw_all_files.len();

    let retained_files: Vec<TurnDiffFile> = match &scope {
        TurnMutationScope::None => return None,
        TurnMutationScope::Paths { repo_paths, .. } => {
            let allowed_keys: HashSet<String> =
                repo_paths.iter().map(|p| normalize_match_key(p)).collect();
            raw_all_files
                .into_iter()
                .filter(|file| file_matches_key_set(file, &allowed_keys))
                .collect()
        }
        TurnMutationScope::Unbounded {
            explicit_repo_paths,
            ..
        } => {
            let explicit_keys: HashSet<String> = explicit_repo_paths
                .iter()
                .map(|p| normalize_match_key(p))
                .collect();
            let peer_excluded = if baseline.isolated_worktree || baseline.conversation_id.is_empty()
            {
                HashSet::new()
            } else {
                PEER_TRACKER
                    .lock()
                    .ok()
                    .map(|tracker| {
                        tracker.peer_mutated_keys_since(
                            &baseline.repo_key,
                            &baseline.conversation_id,
                            baseline.baseline_seq,
                        )
                    })
                    .unwrap_or_default()
            };
            let authored_keys = list_authored_match_keys_if_head_moved(&baseline, &post_tree, &env);

            raw_all_files
                .into_iter()
                .filter(|file| {
                    if file_matches_key_set(file, &explicit_keys) {
                        return true;
                    }
                    if !peer_excluded.is_empty() && file_matches_key_set(file, &peer_excluded) {
                        return false;
                    }
                    if let Some(authored) = &authored_keys {
                        if !file_matches_key_set(file, authored) {
                            return false;
                        }
                    }
                    true
                })
                .collect()
        }
    };

    if retained_files.is_empty() {
        return had_file_tools.then_some(empty_zero_capture());
    }

    let filtered_subset = retained_files.len() < unfiltered_count;
    let (patch, patch_truncated) = capture_patch_for_files(
        &baseline.repo_root,
        &baseline.pre_tree,
        &post_tree,
        &env,
        filtered_subset.then_some(retained_files.as_slice()),
    );

    let total_files = retained_files.len();
    let additions: usize = retained_files.iter().map(|f| f.additions).sum();
    let deletions: usize = retained_files.iter().map(|f| f.deletions).sum();
    let mut files = retained_files;
    let files_truncated = files.len() > MAX_LISTED_FILES;
    if files_truncated {
        files.truncate(MAX_LISTED_FILES);
    }

    Some(TurnDiffCapture {
        summary: TurnDiffSummary {
            total_files,
            additions,
            deletions,
            files,
            truncated: files_truncated || patch_truncated,
            diff_id: None,
        },
        patch,
    })
}

fn parse_raw_status_z(stdout: &[u8]) -> HashMap<String, (String, Option<String>)> {
    let mut map = HashMap::new();
    let mut parts = stdout.split(|&b| b == 0).filter(|s| !s.is_empty());
    while let Some(meta_bytes) = parts.next() {
        let Ok(meta) = std::str::from_utf8(meta_bytes) else {
            continue;
        };
        if !meta.starts_with(':') {
            continue;
        }
        let status_token = meta.split_whitespace().last().unwrap_or("M");
        let letter = status_token
            .chars()
            .next()
            .map(|ch| match ch {
                'A' | 'D' | 'R' | 'C' => ch.to_string(),
                _ => "M".to_string(),
            })
            .unwrap_or_else(|| "M".to_string());
        let Some(first_bytes) = parts.next() else {
            break;
        };
        let Ok(first_path) = std::str::from_utf8(first_bytes) else {
            continue;
        };
        if matches!(letter.as_str(), "R" | "C") {
            let Some(second_bytes) = parts.next() else {
                break;
            };
            if let Ok(second_path) = std::str::from_utf8(second_bytes) {
                map.insert(
                    second_path.to_string(),
                    (letter, Some(first_path.to_string())),
                );
            }
        } else {
            map.insert(first_path.to_string(), (letter, None));
        }
    }
    map
}

fn parse_numstat_z(
    stdout: &[u8],
    status_map: &HashMap<String, (String, Option<String>)>,
) -> Vec<TurnDiffFile> {
    let mut files = Vec::new();
    let mut parts = stdout.split(|&b| b == 0);
    while let Some(entry_bytes) = parts.next() {
        if entry_bytes.is_empty() {
            continue;
        }
        let Ok(entry) = std::str::from_utf8(entry_bytes) else {
            continue;
        };
        let mut tabs = entry.splitn(3, '\t');
        let Some(add_raw) = tabs.next() else {
            continue;
        };
        let Some(del_raw) = tabs.next() else {
            continue;
        };
        let Some(inline_path) = tabs.next() else {
            continue;
        };
        let binary = add_raw == "-" || del_raw == "-";
        let additions = add_raw.parse::<usize>().unwrap_or(0);
        let deletions = del_raw.parse::<usize>().unwrap_or(0);

        let (path, numstat_old) = if inline_path.is_empty() {
            let Some(old_bytes) = parts.next() else {
                break;
            };
            let Some(new_bytes) = parts.next() else {
                break;
            };
            let Ok(old_p) = std::str::from_utf8(old_bytes) else {
                continue;
            };
            let Ok(new_p) = std::str::from_utf8(new_bytes) else {
                continue;
            };
            (new_p.to_string(), Some(old_p.to_string()))
        } else {
            (inline_path.to_string(), None)
        };

        let (status, old_path) = match status_map.get(&path) {
            Some((st, old)) => (st.clone(), old.clone().or(numstat_old)),
            None => (
                if numstat_old.is_some() {
                    "R".to_string()
                } else {
                    "M".to_string()
                },
                numstat_old,
            ),
        };
        files.push(TurnDiffFile {
            path,
            old_path,
            status,
            additions,
            deletions,
            binary,
        });
    }
    files
}

fn truncate_utf8_lines(text: String, max_bytes: usize) -> (String, bool) {
    if text.len() <= max_bytes {
        return (text, false);
    }
    let mut end = max_bytes;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    if let Some(newline) = text[..end].rfind('\n') {
        end = newline + 1;
    }
    (text[..end].to_string(), true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chat::{ToolCallRecord, ToolCallStatus};

    fn git(dir: &Path, args: &[&str]) {
        let out = Command::new("git")
            .args(["-c", "gc.auto=0", "-c", "maintenance.auto=false"])
            .args(args)
            .current_dir(dir)
            .env("GIT_TERMINAL_PROMPT", "0")
            .output()
            .expect("git must run");
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
    }

    fn init_repo() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        git(dir.path(), &["init"]);
        git(dir.path(), &["config", "user.email", "test@example.com"]);
        git(dir.path(), &["config", "user.name", "Test"]);
        git(dir.path(), &["config", "gc.auto", "0"]);
        git(dir.path(), &["config", "maintenance.auto", "false"]);
        dir
    }

    fn make_tool(name: &str, args: serde_json::Value) -> ToolCallRecord {
        ToolCallRecord {
            id: format!("tc-{}", uuid::Uuid::new_v4()),
            name: name.to_string(),
            source: "native".to_string(),
            server_id: None,
            arguments: args.to_string(),
            status: ToolCallStatus::Success,
            result_preview: None,
            error: None,
            duration_ms: None,
            started_at: None,
            completed_at: None,
            round: 0,
            sensitive: false,
            artifacts: Vec::new(),
            trace_id: None,
            span_id: None,
            structured_content: None,
        }
    }

    fn list_git_objects(git_dir: &Path) -> Vec<PathBuf> {
        let mut items = Vec::new();
        let objects = git_dir.join("objects");
        if let Ok(entries) = fs::read_dir(&objects) {
            for entry in entries.flatten() {
                let p = entry.path();
                if p.is_dir() {
                    if let Ok(sub) = fs::read_dir(&p) {
                        for item in sub.flatten() {
                            items.push(item.path());
                        }
                    }
                } else {
                    items.push(p);
                }
            }
        }
        items.sort();
        items
    }

    #[test]
    fn turn_diff_id_validation_rejects_traversal_and_uppercase() {
        let valid = format!("turndiff-{}", uuid::Uuid::new_v4());
        assert!(is_valid_turn_diff_id(&valid));
        assert!(!is_valid_turn_diff_id("turndiff-../../etc/passwd"));
        assert!(!is_valid_turn_diff_id("turndiff-not-a-uuid"));
        assert!(!is_valid_turn_diff_id(&valid.to_uppercase()));
        assert!(!is_valid_turn_diff_id(
            "htmlrender-12345678-1234-4234-8234-123456789abc"
        ));
    }

    #[test]
    fn captures_net_changes_without_mutating_repo_git_dir() {
        let repo = init_repo();
        fs::write(repo.path().join("keep.txt"), "line1\nline2\n").unwrap();
        fs::write(repo.path().join("remove.txt"), "bye\n").unwrap();
        git(repo.path(), &["add", "."]);
        git(repo.path(), &["commit", "-m", "initial"]);

        let git_dir = repo.path().join(".git");
        let index_before = fs::read(git_dir.join("index")).unwrap();
        let objects_before = list_git_objects(&git_dir);

        let baseline = capture_baseline_sync("conv-1", repo.path(), false).expect("baseline");
        let scratch_path = baseline.scratch.path.clone();
        assert!(scratch_path.exists());

        // Modify keep.txt twice (net +2 -1), delete remove.txt, add new.txt
        fs::write(repo.path().join("keep.txt"), "line1\ntemp\n").unwrap();
        fs::write(repo.path().join("keep.txt"), "line1\nupdated\nextra\n").unwrap();
        fs::remove_file(repo.path().join("remove.txt")).unwrap();
        fs::write(repo.path().join("new.txt"), "hello\n").unwrap();

        let tools = vec![
            make_tool("edit", serde_json::json!({ "path": "keep.txt" })),
            make_tool("delete", serde_json::json!({ "path": "remove.txt" })),
            make_tool("write", serde_json::json!({ "path": "new.txt" })),
        ];
        let scope = classify_turn_mutation_scope(&tools, repo.path(), repo.path());
        let capture = finish_capture_sync(baseline, scope).expect("capture");
        assert!(!scratch_path.exists(), "scratch dir must clean up on drop");

        // Verify .git/index and .git/objects are completely untouched
        assert_eq!(fs::read(git_dir.join("index")).unwrap(), index_before);
        assert_eq!(list_git_objects(&git_dir), objects_before);

        assert_eq!(capture.summary.total_files, 3);
        assert_eq!(capture.summary.additions, 3);
        assert_eq!(capture.summary.deletions, 2);

        let by_path: HashMap<_, _> = capture
            .summary
            .files
            .iter()
            .map(|f| (f.path.as_str(), f))
            .collect();
        assert_eq!(by_path["keep.txt"].status, "M");
        assert_eq!(
            (by_path["keep.txt"].additions, by_path["keep.txt"].deletions),
            (2, 1)
        );
        assert_eq!(by_path["remove.txt"].status, "D");
        assert_eq!(by_path["new.txt"].status, "A");
        assert!(capture
            .patch
            .as_deref()
            .unwrap_or("")
            .contains("diff --git"));
    }

    #[test]
    fn excludes_pre_existing_dirty_files_and_handles_reverted_turn_edits() {
        let repo = init_repo();
        fs::write(repo.path().join("dirty.txt"), "v1\n").unwrap();
        fs::write(repo.path().join("target.txt"), "original\n").unwrap();
        git(repo.path(), &["add", "."]);
        git(repo.path(), &["commit", "-m", "initial"]);

        fs::write(repo.path().join("dirty.txt"), "v2_before_turn\n").unwrap();
        fs::write(repo.path().join("pre_untracked.txt"), "already_here\n").unwrap();

        let baseline = capture_baseline_sync("conv-1", repo.path(), false).expect("baseline");
        fs::write(repo.path().join("target.txt"), "changed\n").unwrap();
        fs::write(repo.path().join("target.txt"), "original\n").unwrap();

        let tools = vec![make_tool(
            "edit",
            serde_json::json!({ "path": "target.txt" }),
        )];
        let scope = classify_turn_mutation_scope(&tools, repo.path(), repo.path());
        let capture = finish_capture_sync(baseline, scope).expect("zero summary when tools ran");
        assert_eq!(capture.summary.total_files, 0);
        assert!(capture.patch.is_none());
    }

    #[test]
    fn ignores_unrelated_changes_when_turn_only_reads_or_runs_tests() {
        let repo = init_repo();
        fs::write(repo.path().join("other.ts"), "export const a = 1\n").unwrap();
        git(repo.path(), &["add", "."]);
        git(repo.path(), &["commit", "-m", "initial"]);

        let baseline =
            capture_baseline_sync("conv-readonly", repo.path(), false).expect("baseline");
        // Another conversation or IDE modifies other.ts while this turn only reads & runs vitest
        fs::write(repo.path().join("other.ts"), "export const a = 2\n").unwrap();

        let tools = vec![
            make_tool("read", serde_json::json!({ "path": "other.ts" })),
            make_tool(
                "bash",
                serde_json::json!({ "command": "git status --short && npx vitest run 2>&1" }),
            ),
            make_tool("bash", serde_json::json!({ "command": "tsc --noEmit" })),
        ];
        let scope = classify_turn_mutation_scope(&tools, repo.path(), repo.path());
        assert_eq!(scope, TurnMutationScope::None);
        assert!(finish_capture_sync(baseline, scope).is_none());
    }

    #[test]
    fn scopes_diff_and_patch_to_this_turns_files_even_with_concurrent_edits_and_test_runs() {
        let repo = init_repo();
        fs::write(repo.path().join("mine.ts"), "const x = 1\n").unwrap();
        fs::write(repo.path().join("other_conv.ts"), "const y = 1\n").unwrap();
        git(repo.path(), &["add", "."]);
        git(repo.path(), &["commit", "-m", "initial"]);

        let baseline = capture_baseline_sync("conv-a", repo.path(), false).expect("baseline");
        // Both files change during the turn, and conv-a also runs vitest + tsc --noEmit
        fs::write(repo.path().join("mine.ts"), "const x = 2\nconst z = 3\n").unwrap();
        fs::write(
            repo.path().join("other_conv.ts"),
            "const y = 999\nconst leaked = true\n",
        )
        .unwrap();

        let tools = vec![
            make_tool("Edit", serde_json::json!({ "file_path": "mine.ts" })),
            make_tool(
                "Bash",
                serde_json::json!({ "command": "npm run typecheck && vitest run" }),
            ),
        ];
        let scope = classify_turn_mutation_scope(&tools, repo.path(), repo.path());
        let capture = finish_capture_sync(baseline, scope).expect("capture");

        assert_eq!(capture.summary.total_files, 1);
        assert_eq!(capture.summary.files[0].path, "mine.ts");
        assert_eq!(capture.summary.additions, 2);
        assert_eq!(capture.summary.deletions, 1);
        let patch = capture.patch.expect("patch");
        assert!(patch.contains("mine.ts"));
        assert!(
            !patch.contains("other_conv.ts"),
            "patch must not include other conversation's file: {patch}"
        );
    }

    #[test]
    fn excludes_live_peer_conversation_mutations_even_during_unbounded_shell_turn() {
        let repo = init_repo();
        fs::write(repo.path().join("peer.rs"), "fn peer() {}\n").unwrap();
        fs::write(repo.path().join("script_gen.rs"), "fn gen() {}\n").unwrap();
        git(repo.path(), &["add", "."]);
        git(repo.path(), &["commit", "-m", "initial"]);

        let baseline_a = capture_baseline_sync("conv-peer-a", repo.path(), false).expect("a");
        let baseline_b = capture_baseline_sync("conv-peer-b", repo.path(), false).expect("b");

        // Peer conversation A edits peer.rs and emits live tool update before B finishes
        fs::write(repo.path().join("peer.rs"), "fn peer() { let _ = 1; }\n").unwrap();
        let peer_tool = make_tool("write", serde_json::json!({ "path": "peer.rs" }));
        observe_tool_update("conv-peer-a", &peer_tool);

        // Conversation B runs a mutating shell script that modifies script_gen.rs
        fs::write(
            repo.path().join("script_gen.rs"),
            "fn gen() { let _ = 2; }\n",
        )
        .unwrap();
        let b_tools = vec![make_tool(
            "bash",
            serde_json::json!({ "command": "python generate.py" }),
        )];
        let b_scope = classify_turn_mutation_scope(&b_tools, repo.path(), repo.path());
        let capture_b = finish_capture_sync(baseline_b, b_scope).expect("capture b");

        assert_eq!(capture_b.summary.total_files, 1);
        assert_eq!(capture_b.summary.files[0].path, "script_gen.rs");
        assert!(!capture_b.patch.unwrap_or_default().contains("peer.rs"));

        // And A still gets its own peer.rs change!
        let a_scope = classify_turn_mutation_scope(&[peer_tool], repo.path(), repo.path());
        let capture_a = finish_capture_sync(baseline_a, a_scope).expect("capture a");
        assert_eq!(capture_a.summary.total_files, 1);
        assert_eq!(capture_a.summary.files[0].path, "peer.rs");
    }

    #[test]
    fn captures_changes_even_when_agent_commits_during_turn_or_on_unborn_head() {
        let repo = init_repo();
        let baseline =
            capture_baseline_sync("conv-1", repo.path(), false).expect("unborn baseline");
        fs::write(repo.path().join("first.rs"), "fn main() {}\n").unwrap();
        git(repo.path(), &["add", "first.rs"]);
        git(repo.path(), &["commit", "-m", "agent committed"]);

        let tools = vec![make_tool(
            "bash",
            serde_json::json!({ "command": "git add first.rs && git commit -m msg" }),
        )];
        let scope = classify_turn_mutation_scope(&tools, repo.path(), repo.path());
        let capture = finish_capture_sync(baseline, scope).expect("captured committed turn");
        assert_eq!(capture.summary.total_files, 1);
        assert_eq!(capture.summary.files[0].path, "first.rs");
        assert_eq!(capture.summary.files[0].status, "A");
        assert_eq!(capture.summary.additions, 1);
    }

    #[test]
    fn non_git_directory_returns_none() {
        let dir = tempfile::tempdir().unwrap();
        assert!(capture_baseline_sync("conv-1", dir.path(), false).is_none());
    }

    #[test]
    fn preserves_utf8_unicode_paths_in_summary_and_patch() {
        let repo = init_repo();
        let baseline = capture_baseline_sync("conv-1", repo.path(), false).expect("baseline");
        fs::write(repo.path().join("中文说明.md"), "# 标题\n").unwrap();

        let tools = vec![make_tool(
            "write",
            serde_json::json!({ "path": "中文说明.md" }),
        )];
        let scope = classify_turn_mutation_scope(&tools, repo.path(), repo.path());
        let capture = finish_capture_sync(baseline, scope).expect("capture");
        assert_eq!(capture.summary.files.len(), 1);
        assert_eq!(capture.summary.files[0].path, "中文说明.md");
        let patch = capture.patch.expect("patch");
        assert!(
            patch.contains("中文说明.md"),
            "patch must not octal-escape UTF-8 path: {patch}"
        );
    }
}
