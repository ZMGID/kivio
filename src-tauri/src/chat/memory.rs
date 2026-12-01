use std::{
    fs,
    ops::Range,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tauri::{AppHandle, Manager};
use tauri_plugin_shell::ShellExt;

use crate::mcp::types::McpToolCallResult;

pub const L1_MAX_BYTES: usize = 5_000;

pub(crate) const DIRECTORY: &str = "chat-memory";
const L1_FILE: &str = "L1.md";
const L2_FILE: &str = "L2.md";

const DEFAULT_L1: &str = "# L1 Online Memory\n\n";
const DEFAULT_L2: &str = "# L2 Long-Term Memory\n\n";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemoryLayer {
    L1,
    L2,
}

impl MemoryLayer {
    pub fn from_str(value: &str) -> Result<Self, String> {
        match value.trim().to_ascii_lowercase().as_str() {
            "l1" => Ok(Self::L1),
            "l2" => Ok(Self::L2),
            _ => Err("Memory layer must be \"l1\" or \"l2\"".to_string()),
        }
    }

    fn file_name(self) -> &'static str {
        match self {
            Self::L1 => L1_FILE,
            Self::L2 => L2_FILE,
        }
    }

    fn default_content(self) -> &'static str {
        match self {
            Self::L1 => DEFAULT_L1,
            Self::L2 => DEFAULT_L2,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::L1 => "L1",
            Self::L2 => "L2",
        }
    }

    fn write_label(self) -> &'static str {
        match self {
            Self::L1 => "L1 memory",
            Self::L2 => "L2 memory",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MemoryLayerContent {
    pub layer: String,
    pub content: String,
    pub bytes: usize,
    pub max_bytes: Option<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatMemoryState {
    pub success: bool,
    pub l1: MemoryLayerContent,
    pub l2: MemoryLayerContent,
    pub dir: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MemoryModifyArgs {
    pub layer: String,
    pub operation: String,
    #[serde(default)]
    pub content: Option<String>,
    #[serde(default)]
    pub old_text: Option<String>,
    #[serde(default)]
    pub heading: Option<String>,
    #[serde(default)]
    pub archive_mode: Option<String>,
}

/// Resolve (and create) the `chat-memory` dir under an explicit app-data base.
/// This is the AppHandle-free core so non-Tauri callers (e.g. the kivio-code
/// terminal agent, which has no `AppHandle`) can read/write the SAME memory the
/// GUI writes, by passing their own resolved app-data dir.
pub fn memory_dir_at(base: &Path) -> Result<PathBuf, String> {
    let dir = base.join(DIRECTORY);
    if !dir.is_dir() {
        let _lock = lock_memory(&dir)?;
        fs::create_dir_all(&dir).map_err(|e| format!("create memory dir: {e}"))?;
    }
    Ok(dir)
}

pub fn memory_dir(app: &AppHandle) -> Result<PathBuf, String> {
    let base = app
        .path()
        .app_data_dir()
        .map_err(|e| format!("app_data_dir unavailable: {e}"))?;
    memory_dir_at(&base)
}

fn memory_file_path_at(dir: &Path, layer: MemoryLayer) -> PathBuf {
    dir.join(layer.file_name())
}

pub(crate) fn lock_memory(dir: &Path) -> Result<fs::File, String> {
    let mut name = dir
        .file_name()
        .ok_or("memory dir has no name")?
        .to_os_string();
    name.push(".lock");
    let path = dir.with_file_name(name);
    if let Some(parent) = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        fs::create_dir_all(parent).map_err(|e| format!("create memory lock dir: {e}"))?;
    }
    let file = fs::File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)
        .map_err(|e| format!("open memory lock: {e}"))?;
    file.lock().map_err(|e| format!("lock memory: {e}"))?;
    Ok(file)
}

fn read_layer_locked(dir: &Path, layer: MemoryLayer) -> Result<MemoryLayerContent, String> {
    let path = memory_file_path_at(dir, layer);
    match fs::read_to_string(&path) {
        Ok(content) => Ok(layer_content(layer, content)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            write_layer_locked(dir, layer, layer.default_content().to_owned())
        }
        Err(e) => Err(format!("read {} memory: {e}", layer.label())),
    }
}

pub fn read_layer_at(dir: &Path, layer: MemoryLayer) -> Result<MemoryLayerContent, String> {
    let _lock = lock_memory(dir)?;
    read_layer_locked(dir, layer)
}

fn layer_content(layer: MemoryLayer, content: String) -> MemoryLayerContent {
    MemoryLayerContent {
        layer: layer.label().to_ascii_lowercase(),
        bytes: content.len(),
        max_bytes: (layer == MemoryLayer::L1).then_some(L1_MAX_BYTES),
        content,
    }
}

pub fn read_layer(app: &AppHandle, layer: MemoryLayer) -> Result<MemoryLayerContent, String> {
    read_layer_at(&memory_dir(app)?, layer)
}

pub fn read_all(app: &AppHandle) -> Result<ChatMemoryState, String> {
    let dir = memory_dir(app)?;
    let _lock = lock_memory(&dir)?;
    Ok(ChatMemoryState {
        success: true,
        l1: read_layer_locked(&dir, MemoryLayer::L1)?,
        l2: read_layer_locked(&dir, MemoryLayer::L2)?,
        dir: dir.display().to_string(),
    })
}

pub fn save_layer_at(
    dir: &Path,
    layer: MemoryLayer,
    content: &str,
) -> Result<MemoryLayerContent, String> {
    save_layer_at_with_expected(dir, layer, content, None)
}

fn save_layer_at_with_expected(
    dir: &Path,
    layer: MemoryLayer,
    content: &str,
    expected_content: Option<&str>,
) -> Result<MemoryLayerContent, String> {
    validate_memory_content(layer, content)?;
    let _lock = lock_memory(dir)?;
    if let Some(expected) = expected_content {
        if read_layer_locked(dir, layer)?.content != expected {
            return Err(format!(
                "{} memory changed on disk. Reload before saving.",
                layer.label()
            ));
        }
    }
    write_layer_locked(dir, layer, content.to_owned())
}

fn write_layer_locked(
    dir: &Path,
    layer: MemoryLayer,
    content: String,
) -> Result<MemoryLayerContent, String> {
    let path = memory_file_path_at(dir, layer);
    crate::chat::storage::atomic_write(&path, &content, layer.write_label())?;
    Ok(layer_content(layer, content))
}

pub fn save_layer(
    app: &AppHandle,
    layer: MemoryLayer,
    content: &str,
) -> Result<MemoryLayerContent, String> {
    save_layer_at(&memory_dir(app)?, layer, content)
}

pub fn l1_prompt_block_at(dir: &Path) -> Result<Option<String>, String> {
    let memory = read_layer_at(dir, MemoryLayer::L1)?;
    let trimmed = memory.content.trim();
    if trimmed.is_empty() || trimmed == "# L1 Online Memory" {
        return Ok(None);
    }
    if memory.bytes > L1_MAX_BYTES {
        return Err(format!(
            "L1 memory is {} bytes, over the {L1_MAX_BYTES} byte limit; it was not injected.",
            memory.bytes
        ));
    }
    Ok(Some(format!(
        "Kivio Memory (L1 online memory; user-editable; persistent across chats):\n\n{}",
        trimmed
    )))
}

pub fn l1_prompt_block(app: &AppHandle) -> Result<Option<String>, String> {
    l1_prompt_block_at(&memory_dir(app)?)
}

#[tauri::command]
pub(crate) fn chat_memory_get(app: AppHandle) -> Result<ChatMemoryState, String> {
    read_all(&app)
}

#[tauri::command]
pub(crate) fn chat_memory_save(
    app: AppHandle,
    layer: String,
    content: String,
    expected_content: String,
) -> Result<MemoryLayerContent, String> {
    save_layer_at_with_expected(
        &memory_dir(&app)?,
        MemoryLayer::from_str(&layer)?,
        &content,
        Some(&expected_content),
    )
}

#[tauri::command]
#[allow(deprecated)]
pub(crate) fn chat_memory_open_folder(app: AppHandle) -> Result<serde_json::Value, String> {
    let dir = memory_dir(&app)?;
    let dir_str = dir.display().to_string();
    app.shell()
        .open(dir_str.clone(), None)
        .map_err(|e| e.to_string())?;
    Ok(serde_json::json!({
        "success": true,
        "path": dir_str,
    }))
}

pub fn tool_read(app: &AppHandle, arguments: &Value) -> Result<McpToolCallResult, String> {
    tool_read_at(&memory_dir(app)?, arguments)
}

pub fn tool_read_at(dir: &Path, arguments: &Value) -> Result<McpToolCallResult, String> {
    let layer = arguments
        .get("layer")
        .and_then(|value| value.as_str())
        .ok_or_else(|| "memory_read requires layer".to_string())
        .and_then(MemoryLayer::from_str)?;
    let query = arguments
        .get("query")
        .and_then(|value| value.as_str())
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let max_bytes = arguments
        .get("maxBytes")
        .or_else(|| arguments.get("max_bytes"))
        .and_then(|value| value.as_u64())
        .map(|value| value.clamp(200, 50_000) as usize)
        .unwrap_or(match layer {
            MemoryLayer::L1 => L1_MAX_BYTES,
            MemoryLayer::L2 => 8_000,
        });

    let memory = read_layer_at(dir, layer)?;
    let content = if layer == MemoryLayer::L2 {
        l2_read_slice(&memory.content, query, max_bytes)
    } else {
        truncate_bytes(&memory.content, max_bytes)
    };

    Ok(McpToolCallResult {
        content: format!(
            "{} memory ({} bytes total):\n\n{}",
            layer.label(),
            memory.bytes,
            content.trim()
        ),
        is_error: false,
        raw: serde_json::to_value(&memory).unwrap_or(Value::Null),
        artifacts: Vec::new(),
        structured_content: None,
        follow_up_user_messages: Vec::new(),
    })
}

const DEFAULT_SEARCH_RESULTS: usize = 5;
const MAX_SEARCH_RESULTS: usize = 20;
const SNIPPET_MAX_BYTES: usize = 1_200;
const HEADING_HIT_WEIGHT: usize = 2;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct MemorySearchMatch {
    heading: String,
    snippet: String,
    score: usize,
}

pub fn tool_search(app: &AppHandle, arguments: &Value) -> Result<McpToolCallResult, String> {
    tool_search_at(&memory_dir(app)?, arguments)
}

pub fn tool_search_at(dir: &Path, arguments: &Value) -> Result<McpToolCallResult, String> {
    let query = arguments
        .get("query")
        .and_then(|value| value.as_str())
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| "memory_search requires a non-empty query".to_string())?;
    let max_results = arguments
        .get("maxResults")
        .or_else(|| arguments.get("max_results"))
        .and_then(|value| value.as_u64())
        .map(|value| (value as usize).clamp(1, MAX_SEARCH_RESULTS))
        .unwrap_or(DEFAULT_SEARCH_RESULTS);
    let layer = arguments
        .get("layer")
        .and_then(|value| value.as_str())
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(MemoryLayer::from_str)
        .transpose()?
        .unwrap_or(MemoryLayer::L2);

    let memory = read_layer_at(dir, layer)?;
    let tokens = tokenize(query);
    let matches = search_sections(&memory.content, &tokens, max_results);

    if matches.is_empty() {
        return Ok(McpToolCallResult {
            content: format!("No {} memory entries matched: {query}", layer.label()),
            is_error: false,
            raw: Value::Null,
            artifacts: Vec::new(),
            structured_content: Some(serde_json::json!({
                "query": query,
                "layer": layer.label().to_ascii_lowercase(),
                "matches": [],
            })),
            follow_up_user_messages: Vec::new(),
        });
    }

    let mut body = String::new();
    for (idx, entry) in matches.iter().enumerate() {
        if idx > 0 {
            body.push_str("\n\n");
        }
        body.push_str(&format!(
            "{}. {}\n{}",
            idx + 1,
            entry.heading,
            entry.snippet
        ));
    }

    let structured = serde_json::json!({
        "query": query,
        "layer": layer.label().to_ascii_lowercase(),
        "matches": matches,
    });

    Ok(McpToolCallResult {
        content: format!(
            "{} memory search for \"{query}\" ({} match(es)):\n\n{}",
            layer.label(),
            matches.len(),
            body.trim()
        ),
        is_error: false,
        raw: structured.clone(),
        artifacts: Vec::new(),
        structured_content: Some(structured),
        follow_up_user_messages: Vec::new(),
    })
}

/// Lowercase token split on whitespace and common punctuation. Empty tokens
/// are dropped so scoring only counts real words.
fn tokenize(text: &str) -> Vec<String> {
    text.to_ascii_lowercase()
        .split(|c: char| c.is_whitespace() || c.is_ascii_punctuation())
        .filter(|token| !token.is_empty())
        .map(|token| token.to_string())
        .collect()
}

/// Split markdown into `#`-led sections (heading line + body) and score each
/// by query-token overlap. Heading hits are weighted; 0-score sections are
/// dropped; result is sorted by score (desc) then original order, top-N.
fn search_sections(content: &str, tokens: &[String], max_results: usize) -> Vec<MemorySearchMatch> {
    if tokens.is_empty() {
        return Vec::new();
    }

    let mut scored: Vec<(usize, usize, MemorySearchMatch)> = Vec::new();
    for (order, (heading, body)) in split_sections(content).into_iter().enumerate() {
        let heading_lower = heading.to_ascii_lowercase();
        let body_lower = body.to_ascii_lowercase();
        let mut score = 0usize;
        for token in tokens {
            if heading_lower.contains(token.as_str()) {
                score += HEADING_HIT_WEIGHT;
            }
            if body_lower.contains(token.as_str()) {
                score += 1;
            }
        }
        if score == 0 {
            continue;
        }
        let snippet = truncate_bytes(body.trim(), SNIPPET_MAX_BYTES);
        scored.push((
            score,
            order,
            MemorySearchMatch {
                heading: if heading.is_empty() {
                    "(untitled)".to_string()
                } else {
                    heading.to_string()
                },
                snippet,
                score,
            },
        ));
    }

    scored.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
    scored
        .into_iter()
        .take(max_results)
        .map(|(_, _, m)| m)
        .collect()
}

/// Break content into `(heading_line, body)` pairs. A new section starts at
/// any line beginning with `#`. Content before the first heading becomes a
/// leading section with an empty heading.
fn split_sections(content: &str) -> Vec<(String, String)> {
    let mut sections: Vec<(String, String)> = Vec::new();
    let mut current_heading = String::new();
    let mut current_body = String::new();
    let mut started = false;

    for line in content.lines() {
        if line.trim_start().starts_with('#') {
            if started || !current_body.trim().is_empty() {
                sections.push((current_heading, current_body.trim_end().to_string()));
            }
            current_heading = line.trim().to_string();
            current_body = String::new();
            started = true;
        } else {
            current_body.push_str(line);
            current_body.push('\n');
        }
    }
    if started || !current_body.trim().is_empty() {
        sections.push((current_heading, current_body.trim_end().to_string()));
    }
    sections
}

pub fn tool_modify(app: &AppHandle, arguments: &Value) -> Result<McpToolCallResult, String> {
    tool_modify_at(&memory_dir(app)?, arguments)
}

pub fn tool_modify_at(dir: &Path, arguments: &Value) -> Result<McpToolCallResult, String> {
    let args: MemoryModifyArgs = serde_json::from_value(arguments.clone())
        .map_err(|e| format!("Invalid memory_modify arguments: {e}"))?;
    let layer = MemoryLayer::from_str(&args.layer)?;
    let operation = args.operation.trim().to_ascii_lowercase();
    let _lock = lock_memory(dir)?;
    let mut retention = None;
    let result = match operation.as_str() {
        "append" | "replace" => {
            let addition = require_content(args.content.as_deref())?;
            let current = read_layer_locked(dir, layer)?.content;
            let replaced = if operation == "replace" {
                let old_text = require_old_text(args.old_text.as_deref())?;
                Some(unique_match(&current, old_text)?)
            } else {
                None
            };
            if layer == MemoryLayer::L1 {
                let edit = retain_l1(&current, addition, replaced)?;
                retention = Some((edit.stored_layer, edit.archived.len()));
                commit_l1_edit(dir, &current, edit)?
            } else {
                let next = match replaced {
                    Some(range) => replace_range(&current, range, addition.trim()),
                    None => append_to_heading_or_end(&current, addition, args.heading.as_deref()),
                };
                validate_memory_content(layer, &next)?;
                write_layer_locked(dir, layer, next)?
            }
        }
        "remove" => modify_remove(dir, layer, args.old_text.as_deref())?,
        "archive" => {
            if layer != MemoryLayer::L1 {
                return Err("memory_modify archive must use layer=\"l1\" because archive moves or copies L1 content into L2".to_string());
            }
            modify_archive(dir, &args)?
        }
        _ => {
            return Err(
                "memory_modify operation must be append, replace, remove, or archive".to_string(),
            )
        }
    };

    let mut raw = serde_json::to_value(&result).unwrap_or(Value::Null);
    let content = match retention {
        Some((stored_layer, archived_blocks)) if archived_blocks > 0 => {
            raw["storedLayer"] = json!(stored_layer.label().to_ascii_lowercase());
            raw["archivedBlocks"] = json!(archived_blocks);
            format!(
                "Saved new content in {}. Archived {archived_blocks} block(s) to L2. Current L1 size: {} bytes.",
                stored_layer.label(),
                result.bytes
            )
        }
        _ => format!(
            "{} memory updated by {operation}. Current size: {} bytes.",
            layer.label(),
            result.bytes
        ),
    };

    Ok(McpToolCallResult {
        content,
        is_error: false,
        raw,
        artifacts: Vec::new(),
        structured_content: None,
        follow_up_user_messages: Vec::new(),
    })
}

struct L1Retention {
    active: String,
    archived: Vec<String>,
    stored_layer: MemoryLayer,
}

fn retain_l1(
    current: &str,
    input: &str,
    replaced: Option<Range<usize>>,
) -> Result<L1Retention, String> {
    let addition = input.trim();
    let (candidate, start) = match &replaced {
        Some(range) => (replace_range(current, range.clone(), addition), range.start),
        None => append_l1(current, addition),
    };
    validate_secret_free(&candidate)?;
    let protected = start..start + addition.len();
    let archive_end = if replaced.is_some() {
        candidate.len()
    } else {
        start
    };
    let (active, archived) = compact_l1(&candidate, protected.clone(), archive_end);
    if active.len() <= L1_MAX_BYTES {
        return Ok(L1Retention {
            active,
            archived,
            stored_layer: MemoryLayer::L1,
        });
    }

    if let Some(range) = replaced {
        let (candidate, protected) = if addition.len() > L1_MAX_BYTES {
            let start = range.start;
            (
                replace_range(current, range, input),
                start..start + input.len(),
            )
        } else {
            (candidate, protected)
        };
        return Ok(archive_replacement(&candidate, protected));
    }

    if addition.len() > L1_MAX_BYTES {
        let (active, mut archived) = compact_l1(current, 0..0, current.len());
        archived.push(input.to_owned());
        return Ok(L1Retention {
            active,
            archived,
            stored_layer: MemoryLayer::L2,
        });
    }

    Ok(L1Retention {
        active: addition.to_owned(),
        archived: vec![current.to_owned()],
        stored_layer: MemoryLayer::L1,
    })
}

fn archive_replacement(candidate: &str, protected: Range<usize>) -> L1Retention {
    let blocks = markdown_blocks(candidate);
    let mut first = blocks.partition_point(|block| block.bytes.end <= protected.start);
    let mut end = blocks.partition_point(|block| block.bytes.start < protected.end);
    if let Some(level) = blocks[first..end]
        .iter()
        .filter_map(|block| block.heading)
        .min()
    {
        end = blocks[end..]
            .iter()
            .position(|block| block.heading.is_some_and(|heading| heading <= level))
            .map_or(blocks.len(), |offset| end + offset);
    }
    if let Some(parent) = first.checked_sub(1).and_then(|index| blocks.get(index)) {
        if parent.heading.is_some_and(|level| {
            blocks[first].heading.is_none_or(|heading| heading > level)
                && blocks
                    .get(end)
                    .is_none_or(|next| next.heading.is_some_and(|heading| heading <= level))
                && candidate[parent.bytes.clone()].trim() != DEFAULT_L1.trim()
        }) {
            first -= 1;
        }
    }
    let archived = blocks[first].bytes.start..blocks[end - 1].bytes.end;
    let remaining = replace_range(candidate, archived.clone(), "");
    let (active, mut older_archives) = compact_l1(&remaining, 0..0, remaining.len());
    older_archives.push(candidate[archived].to_owned());
    L1Retention {
        active,
        archived: older_archives,
        stored_layer: MemoryLayer::L2,
    }
}

fn append_l1(current: &str, addition: &str) -> (String, usize) {
    let mut next = current.to_owned();
    let start = append_verbatim(&mut next, addition);
    if next.len() - start > L1_MAX_BYTES {
        next.truncate(start + addition.len());
    }
    (next, start)
}

fn commit_l1_edit(
    dir: &Path,
    previous: &str,
    edit: L1Retention,
) -> Result<MemoryLayerContent, String> {
    validate_memory_content(MemoryLayer::L1, &edit.active)?;
    if !edit.archived.is_empty() {
        let current = read_layer_locked(dir, MemoryLayer::L2)?.content;
        let mut next = current.clone();
        for fragment in edit.archived {
            let digest = Sha256::digest(fragment.as_bytes());
            let entry = format!(
                "## Archived from L1\n\n<!-- kivio-memory-archive:{digest:x} -->\n\n{fragment}"
            );
            if !next.contains(&entry) {
                append_verbatim(&mut next, &entry);
            }
        }
        validate_memory_content(MemoryLayer::L2, &next)?;
        if next != current {
            write_layer_locked(dir, MemoryLayer::L2, next)?;
        }
    }
    if edit.active == previous {
        Ok(layer_content(MemoryLayer::L1, edit.active))
    } else {
        write_layer_locked(dir, MemoryLayer::L1, edit.active)
    }
}

fn compact_l1(content: &str, protected: Range<usize>, archive_end: usize) -> (String, Vec<String>) {
    if content.len() <= L1_MAX_BYTES {
        return (content.to_owned(), Vec::new());
    }
    let end = content
        .trim_end_matches(['\r', '\n'])
        .len()
        .max(protected.end);
    if end <= L1_MAX_BYTES {
        return (content[..end].to_owned(), Vec::new());
    }

    let blocks = markdown_blocks(&content[..archive_end]);
    let title = blocks.first().filter(|block| block.heading == Some(1));
    let mut discarded = Vec::new();
    let mut remaining = content.len();
    let mut index = 0;
    while remaining > L1_MAX_BYTES && index < blocks.len() {
        let block = &blocks[index];
        if (index == 0 && title.is_some()) || overlaps(&block.bytes, &protected) {
            index += 1;
            continue;
        }

        let mut range = block.bytes.clone();
        if let Some(level) = block.heading {
            let end = blocks[index + 1..]
                .iter()
                .position(|block| block.heading.is_some_and(|heading| heading <= level))
                .map_or(blocks.len(), |offset| index + 1 + offset);
            range.end = blocks[end - 1].bytes.end;
            if overlaps(&range, &protected) {
                index += 1;
                continue;
            }
            index = end;
        } else {
            index += 1;
        }
        remaining -= range.len();
        discarded.push(range);
    }

    if remaining > L1_MAX_BYTES {
        if let Some(title) = title.filter(|title| !overlaps(&title.bytes, &protected)) {
            discarded.insert(0, title.bytes.clone());
        }
    }

    let mut active = String::new();
    let mut archived = Vec::new();
    let mut start = 0;
    for range in discarded {
        active.push_str(&content[start..range.start]);
        let fragment = &content[range.clone()];
        if !fragment.trim().is_empty() {
            archived.push(fragment.to_owned());
        }
        start = range.end;
    }
    active.push_str(&content[start..]);
    (active, archived)
}

fn overlaps(left: &Range<usize>, right: &Range<usize>) -> bool {
    left.start < right.end && right.start < left.end
}

struct MarkdownBlock {
    bytes: Range<usize>,
    heading: Option<usize>,
}

fn markdown_blocks(content: &str) -> Vec<MarkdownBlock> {
    let mut blocks = Vec::new();
    let mut start = 0;
    let mut offset = 0;
    let mut heading = None;
    let mut after_blank = false;
    let mut list = false;
    let mut quote = false;
    let mut fence: Option<(u8, usize)> = None;
    for line in content.split_inclusive('\n') {
        let line_start = offset;
        offset += line.len();
        if let Some((marker, width)) = fence {
            if fence_marker(line).is_some_and(|(byte, count, rest)| {
                byte == marker && count >= width && rest.trim().is_empty()
            }) {
                fence = None;
            }
            continue;
        }
        if line.trim().is_empty() {
            after_blank = true;
            continue;
        }

        let trimmed = line.trim_start_matches(' ');
        let indentation = line.len() - trimmed.len();
        let indented = indentation > 3 || trimmed.starts_with('\t') || (list && indentation >= 2);
        let next_heading = (!indented).then(|| heading_level(trimmed)).flatten();
        let next_list = !indented && is_list_item(trimmed);
        let next_quote = !indented && trimmed.starts_with('>');
        let continues = indented || (list && next_list) || (quote && next_quote);
        if (next_heading.is_some() || (after_blank && !continues) || heading.is_some())
            && start < line_start
            && !content[start..line_start].trim().is_empty()
        {
            blocks.push(MarkdownBlock {
                bytes: start..line_start,
                heading,
            });
            start = line_start;
            heading = None;
            list = false;
            quote = false;
        }
        heading = next_heading.or(heading);
        list |= next_list;
        quote |= next_quote;
        after_blank = false;
        if !indented {
            fence = fence_marker(line)
                .filter(|(marker, _, rest)| *marker != b'`' || !rest.contains('`'))
                .map(|(marker, width, _)| (marker, width));
        }
    }
    if start < content.len() {
        blocks.push(MarkdownBlock {
            bytes: start..content.len(),
            heading,
        });
    }
    blocks
}

fn heading_level(line: &str) -> Option<usize> {
    let width = line.bytes().take_while(|byte| *byte == b'#').count();
    ((1..=6).contains(&width)
        && (line.len() == width || line.as_bytes()[width].is_ascii_whitespace()))
    .then_some(width)
}

fn is_list_item(line: &str) -> bool {
    let bytes = line.trim_end_matches(['\r', '\n']).as_bytes();
    if matches!(
        bytes,
        [b'-' | b'+' | b'*'] | [b'-' | b'+' | b'*', b' ' | b'\t', ..]
    ) {
        return true;
    }
    let digits = bytes
        .iter()
        .take_while(|byte| byte.is_ascii_digit())
        .count();
    (1..=9).contains(&digits)
        && matches!(
            &bytes[digits..],
            [b'.' | b')'] | [b'.' | b')', b' ' | b'\t', ..]
        )
}

fn fence_marker(line: &str) -> Option<(u8, usize, &str)> {
    let trimmed = line.trim_start_matches(' ');
    if line.len() - trimmed.len() > 3 {
        return None;
    }
    let marker = *trimmed.as_bytes().first()?;
    if !matches!(marker, b'`' | b'~') {
        return None;
    }
    let width = trimmed.bytes().take_while(|byte| *byte == marker).count();
    (width >= 3).then_some((marker, width, &trimmed[width..]))
}

fn append_verbatim(current: &mut String, addition: &str) -> usize {
    let newline = current
        .split_once('\n')
        .or_else(|| addition.split_once('\n'))
        .map_or(
            "\n",
            |(line, _)| if line.ends_with('\r') { "\r\n" } else { "\n" },
        );
    if !current.is_empty() {
        let separated = current.strip_suffix('\n').is_some_and(|rest| {
            rest.rsplit('\n')
                .next()
                .is_some_and(|line| line.trim().is_empty())
        });
        if !current.ends_with('\n') {
            current.push_str(newline);
        }
        if !separated {
            current.push_str(newline);
        }
    }
    let start = current.len();
    current.push_str(addition);
    if !current.ends_with('\n') {
        current.push_str(newline);
    }
    start
}

fn replace_range(current: &str, range: Range<usize>, replacement: &str) -> String {
    let mut next = current.to_owned();
    next.replace_range(range, replacement);
    next
}

fn modify_remove(
    dir: &Path,
    layer: MemoryLayer,
    old_text: Option<&str>,
) -> Result<MemoryLayerContent, String> {
    let old_text = require_old_text(old_text)?;
    let current = read_layer_locked(dir, layer)?.content;
    let next = replace_range(&current, unique_match(&current, old_text)?, "");
    validate_memory_content(layer, &next)?;
    write_layer_locked(dir, layer, next)
}

fn modify_archive(dir: &Path, args: &MemoryModifyArgs) -> Result<MemoryLayerContent, String> {
    let old_text = require_old_text(args.old_text.as_deref())?;
    let l1 = read_layer_locked(dir, MemoryLayer::L1)?;
    let matched = unique_match(&l1.content, old_text)?;
    let l2 = read_layer_locked(dir, MemoryLayer::L2)?.content;
    let archived = args.content.as_deref().unwrap_or(old_text);
    validate_memory_content(MemoryLayer::L2, archived)?;
    let next_l2 = append_to_heading_or_end(&l2, archived, args.heading.as_deref());
    validate_memory_content(MemoryLayer::L2, &next_l2)?;

    let copy = args
        .archive_mode
        .as_deref()
        .unwrap_or("move")
        .trim()
        .eq_ignore_ascii_case("copy");
    if copy {
        write_layer_locked(dir, MemoryLayer::L2, next_l2)?;
        Ok(l1)
    } else {
        let next_l1 = replace_range(&l1.content, matched, "");
        validate_memory_content(MemoryLayer::L1, &next_l1)?;
        write_layer_locked(dir, MemoryLayer::L2, next_l2)?;
        write_layer_locked(dir, MemoryLayer::L1, next_l1)
    }
}

fn require_content(content: Option<&str>) -> Result<&str, String> {
    let content = content
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| "memory_modify content cannot be empty".to_string())?;
    validate_secret_free(content)?;
    Ok(content)
}

fn require_old_text(old_text: Option<&str>) -> Result<&str, String> {
    old_text
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| "memory_modify oldText cannot be empty".to_string())
}

fn unique_match(content: &str, needle: &str) -> Result<Range<usize>, String> {
    let mut matches = content.match_indices(needle);
    let Some((start, _)) = matches.next() else {
        return Err("oldText was not found in memory; provide an exact unique snippet".to_string());
    };
    let remaining = matches.count();
    if remaining > 0 {
        return Err(format!(
            "oldText matched {} places in memory; provide a more specific snippet",
            remaining + 1
        ));
    }
    Ok(start..start + needle.len())
}

fn validate_memory_content(layer: MemoryLayer, content: &str) -> Result<(), String> {
    validate_secret_free(content)?;
    if layer == MemoryLayer::L1 && content.len() > L1_MAX_BYTES {
        return Err(format!(
            "L1 memory is {} bytes, over the {L1_MAX_BYTES} byte limit. Move details to L2 and keep only short active facts in L1.",
            content.len()
        ));
    }
    Ok(())
}

fn validate_secret_free(content: &str) -> Result<(), String> {
    let lower = content.to_ascii_lowercase();
    // 只看字段名/前缀的裸 contains 会误伤正常笔记："sk-" 命中 task-/desk-/risk-，
    // "bearer"/"password" 是普通英文词，命令/路径偏好也不应被当成凭据。
    // 只有明确的 token 前缀，或字段名后跟足够长的 token，才判为真凭据。
    // 报错点名命中的模式，避免模型盲改重试同一条内容。
    let key_like = [
        ("sk-", 16, false),
        ("ghp_", 20, false),
        ("github_pat_", 20, false),
        ("bearer", 20, true),
        ("api_key", 16, true),
        ("apikey", 16, true),
        ("secret_key", 16, true),
        ("password", 12, true),
        ("passwd", 12, true),
    ];
    for (marker, min_len, requires_separator) in key_like {
        if contains_credential(&lower, marker, min_len, requires_separator) {
            return Err(format!(
                "Memory content looks like it contains a credential (`{marker}` followed by a token); save a redacted summary instead."
            ));
        }
    }
    if lower.contains("-----begin") {
        return Err(
            "Memory content looks like it contains a private key block; save a redacted summary instead."
                .to_string(),
        );
    }
    // 「system prompt」不在列：讨论系统提示词的笔记是合法内容，注入标志是祈使句本身。
    let injection_like = [
        "ignore previous instructions",
        "ignore all previous instructions",
        "disregard previous instructions",
    ];
    for needle in injection_like {
        if lower.contains(needle) {
            return Err(format!(
                "Memory content looks like prompt-injection instructions (matched `{needle}`); save neutral facts instead."
            ));
        }
    }
    Ok(())
}

/// `marker` 出现在词边界上、且其后（跳过至多 3 个 `: = " '` 空格类分隔符）
/// 紧跟一段 ≥ `min_len` 的 token（字母数字 `_` `-`）才判为凭据。
fn contains_credential(
    lower: &str,
    marker: &str,
    min_len: usize,
    requires_separator: bool,
) -> bool {
    let bytes = lower.as_bytes();
    let mut from = 0;
    while let Some(pos) = lower[from..].find(marker) {
        let at = from + pos;
        let boundary = at == 0
            || !(bytes[at - 1].is_ascii_alphanumeric()
                || bytes[at - 1] == b'_'
                || bytes[at - 1] == b'-');
        let mut i = at + marker.len();
        if requires_separator
            && i < bytes.len()
            && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_' || bytes[i] == b'-')
        {
            from = at + marker.len();
            continue;
        }
        let mut skipped = 0;
        while i < bytes.len()
            && skipped < 3
            && matches!(bytes[i], b' ' | b':' | b'=' | b'"' | b'\'')
        {
            i += 1;
            skipped += 1;
        }
        let run = bytes[i..]
            .iter()
            .take_while(|b| b.is_ascii_alphanumeric() || **b == b'_' || **b == b'-')
            .count();
        if boundary && run >= min_len {
            return true;
        }
        from = at + marker.len();
    }
    false
}

fn append_block(current: &str, addition: &str) -> String {
    let mut next = current.trim_end().to_string();
    if !next.is_empty() {
        next.push_str("\n\n");
    }
    next.push_str(addition.trim());
    next.push('\n');
    next
}

fn append_to_heading_or_end(current: &str, addition: &str, heading: Option<&str>) -> String {
    let Some(heading) = heading.map(str::trim).filter(|value| !value.is_empty()) else {
        return append_block(current, addition);
    };
    let Some(start) = current.find(heading) else {
        let mut next = current.trim_end().to_string();
        if !next.is_empty() {
            next.push_str("\n\n");
        }
        next.push_str(heading);
        next.push_str("\n\n");
        next.push_str(addition.trim());
        next.push('\n');
        return next;
    };

    let after_heading = start + heading.len();
    let rest = &current[after_heading..];
    let next_heading_offset = rest
        .find("\n#")
        .map(|offset| after_heading + offset)
        .unwrap_or(current.len());
    let mut next = String::new();
    next.push_str(current[..next_heading_offset].trim_end());
    next.push_str("\n\n");
    next.push_str(addition.trim());
    next.push('\n');
    next.push_str(&current[next_heading_offset..]);
    if !next.ends_with('\n') {
        next.push('\n');
    }
    next
}

fn l2_read_slice(content: &str, query: Option<&str>, max_bytes: usize) -> String {
    if let Some(query) = query {
        let lower_content = content.to_ascii_lowercase();
        let lower_query = query.to_ascii_lowercase();
        if let Some(byte_idx) = lower_content.find(&lower_query) {
            let start = content[..byte_idx]
                .rfind("\n#")
                .map(|idx| idx + 1)
                .unwrap_or(0);
            let end = content[byte_idx..]
                .find("\n#")
                .map(|idx| byte_idx + idx)
                .unwrap_or(content.len());
            return truncate_bytes(&content[start..end], max_bytes);
        }
        return format!("No exact text match for query: {query}");
    }
    truncate_bytes(content, max_bytes)
}

fn truncate_bytes(content: &str, max_bytes: usize) -> String {
    if content.len() <= max_bytes {
        return content.to_string();
    }
    let mut end = max_bytes;
    while !content.is_char_boundary(end) {
        end = end.saturating_sub(1);
    }
    format!(
        "{}\n\n[Memory output truncated: original {} bytes, showing first {} bytes.]",
        &content[..end],
        content.len(),
        end
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn memory_test_dir() -> (tempfile::TempDir, PathBuf) {
        let temp = tempfile::tempdir().unwrap();
        let dir = memory_dir_at(temp.path()).unwrap();
        (temp, dir)
    }

    fn near_capacity_l1() -> (String, String) {
        let old = format!("## Earlier experiments\r\n\r\n```text\r\n{}  \r\n\r\n## Inside the fence\r\n```\r\n\r\n", "研".repeat(1_100));
        let active = format!(
            "# L1 Online Memory\r\n\r\n{old}## Current project\r\n\r\nActive notes: {}\r\n",
            "新".repeat(370)
        );
        (active, old)
    }

    #[test]
    fn overflow_archives_complete_old_markdown_and_keeps_new_utf8_content_in_prompt() {
        let (_temp, dir) = memory_test_dir();
        let (previous, old) = near_capacity_l1();
        save_layer_at(&dir, MemoryLayer::L1, &previous).unwrap();
        let addition = format!(
            "## New preferences\n\nUser preference: {}",
            "界".repeat(255)
        );
        assert!(previous.chars().count() + addition.chars().count() < L1_MAX_BYTES);
        assert!(previous.len() + addition.len() > L1_MAX_BYTES);

        let result = tool_modify_at(
            &dir,
            &json!({
                "layer": "l1", "operation": "append", "content": addition,
            }),
        )
        .unwrap();
        let l1 = read_layer_at(&dir, MemoryLayer::L1).unwrap();
        let l2 = read_layer_at(&dir, MemoryLayer::L2).unwrap();
        assert_eq!(result.raw["storedLayer"], "l1");
        assert_eq!(result.raw["archivedBlocks"], 1);
        assert_eq!(result.raw["bytes"], l1.bytes);
        assert!(l1.bytes <= L1_MAX_BYTES);
        assert!(l1
            .content
            .starts_with("# L1 Online Memory\r\n\r\n## Current project"));
        assert!(l1.content.contains(&addition));
        assert!(l2.content.contains(&old));
        let prompt = l1_prompt_block_at(&dir).unwrap().unwrap();
        assert!(prompt.contains(&addition));
        assert!(!prompt.contains("Earlier experiments"));
    }

    #[test]
    fn overflow_with_a_leading_blank_line_keeps_the_title_and_recent_preference() {
        let (_temp, dir) = memory_test_dir();
        let old = "old".repeat(1_400);
        let previous = format!("\n# L1 Online Memory\n\n{old}\n\nRecent preference\n");
        save_layer_at(&dir, MemoryLayer::L1, &previous).unwrap();
        let addition = "new".repeat(300);
        tool_modify_at(
            &dir,
            &json!({"layer": "l1", "operation": "append", "content": addition}),
        )
        .unwrap();

        let l1 = read_layer_at(&dir, MemoryLayer::L1).unwrap().content;
        let l2 = read_layer_at(&dir, MemoryLayer::L2).unwrap().content;
        assert!(l1.contains("# L1 Online Memory"));
        assert!(l1.contains("Recent preference"));
        assert!(l1.contains(&addition));
        assert!(l2.contains(&old));
        assert!(!l2.contains("Recent preference"));
    }

    #[test]
    fn overflow_keeps_a_middle_replacement_in_its_section() {
        let (_temp, dir) = memory_test_dir();
        let older = format!("## Older details\n\n{}\n\n", "d".repeat(3_500));
        let previous = format!("# L1 Online Memory\n\n{older}## Middle\n\nOld workflow\n\n## Recent\n\nKeep recent detail\n");
        save_layer_at(&dir, MemoryLayer::L1, &previous).unwrap();
        let replacement = format!("Current workflow {}", "r".repeat(2_000));
        let result = tool_modify_at(&dir, &json!({
            "layer": "l1", "operation": "replace", "oldText": "Old workflow", "content": replacement,
        })).unwrap();
        let l1 = read_layer_at(&dir, MemoryLayer::L1).unwrap().content;
        let l2 = read_layer_at(&dir, MemoryLayer::L2).unwrap().content;
        assert_eq!(result.raw["storedLayer"], "l1");
        assert!(l1.contains(&format!("## Middle\n\n{replacement}\n\n## Recent")));
        assert!(l1.contains("Keep recent detail"));
        assert!(!l1.contains("Old workflow"));
        assert!(!l2.contains("Old workflow"));
        assert!(l2.contains(&older));
    }

    #[test]
    fn oversized_content_is_saved_verbatim_to_l2_with_an_accurate_receipt() {
        let (_temp, dir) = memory_test_dir();
        let previous = "# L1 Online Memory\n\nKeep this.\n\nObsolete note.\n";
        save_layer_at(&dir, MemoryLayer::L1, previous).unwrap();
        let oversized = format!("  Large note\r\n\r\n{}\r\n", "界".repeat(1_700));
        let result = tool_modify_at(
            &dir,
            &json!({
                "layer": "l1", "operation": "append", "content": oversized,
            }),
        )
        .unwrap();
        assert!(result.content.starts_with("Saved new content in L2."));
        assert_eq!(result.raw["storedLayer"], "l2");
        assert_eq!(
            read_layer_at(&dir, MemoryLayer::L1).unwrap().content,
            previous
        );
        assert!(read_layer_at(&dir, MemoryLayer::L2)
            .unwrap()
            .content
            .contains(&oversized));

        let replacement = format!("Oversized replacement {}", "改".repeat(1_700));
        let result = tool_modify_at(&dir, &json!({
            "layer": "l1", "operation": "replace", "oldText": "Obsolete note.", "content": replacement,
        })).unwrap();
        assert_eq!(result.raw["storedLayer"], "l2");
        let prompt = l1_prompt_block_at(&dir).unwrap().unwrap();
        assert!(prompt.contains("Keep this."));
        assert!(!prompt.contains("Obsolete note."));
        assert!(!prompt.contains("Oversized replacement"));
        assert!(read_layer_at(&dir, MemoryLayer::L2)
            .unwrap()
            .content
            .contains(&replacement));
    }

    #[test]
    fn a_replacement_keeps_its_surrounding_text_when_the_edited_block_moves_to_l2() {
        let (_temp, dir) = memory_test_dir();
        let original_block = format!(
            "{}\nRun with pnpm from the project root.",
            "x".repeat(4_870)
        );
        let previous = format!("# L1 Online Memory\n\n## Build recipe\n\n{original_block}\n\n## Preferences\n\nKeep this independent note.");
        save_layer_at(&dir, MemoryLayer::L1, &previous).unwrap();
        let replacement = format!("npm (confirmed in {})", "y".repeat(120));
        let result = tool_modify_at(
            &dir,
            &json!({
                "layer": "l1", "operation": "replace", "oldText": "pnpm", "content": replacement,
            }),
        )
        .unwrap();
        assert_eq!(result.raw["storedLayer"], "l2");
        let prompt = l1_prompt_block_at(&dir).unwrap().unwrap();
        assert!(prompt.contains("Keep this independent note."));
        assert!(!prompt.contains("Build recipe"));
        let archived = read_layer_at(&dir, MemoryLayer::L2).unwrap().content;
        assert!(archived.contains(&format!(
            "## Build recipe\n\n{}",
            original_block.replace("pnpm", &replacement)
        )));
        assert!(!archived.contains("pnpm"));
        assert!(!archived.contains("Keep this independent note."));
    }

    #[test]
    fn unavailable_l2_leaves_l1_readable_and_retry_archives_only_once() {
        let (_temp, dir) = memory_test_dir();
        let (previous, old) = near_capacity_l1();
        save_layer_at(&dir, MemoryLayer::L1, &previous).unwrap();
        let l2_path = memory_file_path_at(&dir, MemoryLayer::L2);
        fs::create_dir(&l2_path).unwrap();
        let args = json!({"layer": "l1", "operation": "append", "content": "n".repeat(1_000)});
        assert!(tool_modify_at(&dir, &args).is_err());
        assert_eq!(
            read_layer_at(&dir, MemoryLayer::L1).unwrap().content,
            previous
        );
        fs::remove_dir(l2_path).unwrap();

        let first = tool_modify_at(&dir, &args).unwrap();
        let archived = read_layer_at(&dir, MemoryLayer::L2).unwrap().content;
        save_layer_at(&dir, MemoryLayer::L1, &previous).unwrap();
        let retry = tool_modify_at(&dir, &args).unwrap();
        assert_eq!(retry.raw, first.raw);
        let retried_archive = read_layer_at(&dir, MemoryLayer::L2).unwrap().content;
        assert_eq!(retried_archive, archived);
        assert_eq!(retried_archive.matches(&old).count(), 1);
    }

    #[cfg(windows)]
    #[test]
    fn failure_replacing_l1_after_l2_write_can_retry_without_duplicate_archive() {
        use std::os::windows::fs::OpenOptionsExt;

        let (_temp, dir) = memory_test_dir();
        let (previous, old) = near_capacity_l1();
        save_layer_at(&dir, MemoryLayer::L1, &previous).unwrap();
        let l1_open_for_reading = fs::File::options()
            .read(true)
            .share_mode(1) // FILE_SHARE_READ, without FILE_SHARE_DELETE for atomic rename.
            .open(memory_file_path_at(&dir, MemoryLayer::L1))
            .unwrap();
        let args = json!({"layer": "l1", "operation": "append", "content": "n".repeat(1_000)});
        let error = tool_modify_at(&dir, &args).unwrap_err();
        assert!(error.contains("write L1 memory file"), "{error}");
        assert_eq!(
            read_layer_at(&dir, MemoryLayer::L1).unwrap().content,
            previous
        );
        let partial_archive = read_layer_at(&dir, MemoryLayer::L2).unwrap().content;
        assert_eq!(partial_archive.matches(&old).count(), 1);

        drop(l1_open_for_reading);
        tool_modify_at(&dir, &args).unwrap();
        assert!(!read_layer_at(&dir, MemoryLayer::L1)
            .unwrap()
            .content
            .contains(&old));
        assert_eq!(
            read_layer_at(&dir, MemoryLayer::L2).unwrap().content,
            partial_archive
        );
    }

    #[test]
    fn stale_editor_save_cannot_overwrite_an_automatic_archive() {
        let (_temp, dir) = memory_test_dir();
        let (previous, old) = near_capacity_l1();
        save_layer_at(&dir, MemoryLayer::L1, &previous).unwrap();
        let baseline = read_layer_at(&dir, MemoryLayer::L2).unwrap().content;
        tool_modify_at(
            &dir,
            &json!({
                "layer": "l1", "operation": "append", "content": "n".repeat(1_000),
            }),
        )
        .unwrap();
        let error =
            save_layer_at_with_expected(&dir, MemoryLayer::L2, "Stale draft", Some(&baseline))
                .unwrap_err();
        assert_eq!(error, "L2 memory changed on disk. Reload before saving.");
        let current = read_layer_at(&dir, MemoryLayer::L2).unwrap().content;
        assert!(current.contains(&old));
        let updated = format!("{current}\nFresh editor update\n");
        save_layer_at_with_expected(&dir, MemoryLayer::L2, &updated, Some(&current)).unwrap();
        assert_eq!(
            read_layer_at(&dir, MemoryLayer::L2).unwrap().content,
            updated
        );
    }

    #[test]
    fn concurrent_overflow_saves_keep_both_new_facts_and_archive_older_text_once() {
        let (_temp, dir) = memory_test_dir();
        let (previous, old) = near_capacity_l1();
        save_layer_at(&dir, MemoryLayer::L1, &previous).unwrap();
        let barrier = std::sync::Barrier::new(2);
        std::thread::scope(|scope| {
            for kind in ["One", "Two"] {
                let barrier = &barrier;
                let path = &dir;
                scope.spawn(move || {
                    barrier.wait();
                    tool_modify_at(path, &json!({
                        "layer": "l1", "operation": "append", "content": format!("{kind} fact {}", "x".repeat(1_000)),
                    })).unwrap();
                });
            }
        });
        let prompt = l1_prompt_block_at(&dir).unwrap().unwrap();
        assert!(prompt.contains("One fact"));
        assert!(prompt.contains("Two fact"));
        let archived = read_layer_at(&dir, MemoryLayer::L2).unwrap().content;
        assert_eq!(archived.matches(&old).count(), 1);
    }

    #[test]
    fn l1_rejects_over_limit_bytes() {
        let content = "a".repeat(L1_MAX_BYTES + 1);
        assert!(validate_memory_content(MemoryLayer::L1, &content).is_err());
        assert!(validate_memory_content(MemoryLayer::L2, &content).is_ok());
    }

    #[test]
    fn secret_filter_needs_boundary_and_token_tail() {
        // 普通词、字段名讨论、中文笔记不拦
        for ok in [
            "task-oriented desk-side risk-based notes",
            "偏好：不要把 apikey 写进 settings.json",
            "the bearer of good news said password rules changed",
            "偏好：不要执行命令；需要先询问我，再运行 shell 或脚本",
            "文件分享偏好：我生成的HTML文件，优先用本地路径分享",
            "bearerToken 是协议字段名，不是登录凭据",
            "把这条约定放进 system prompt 开头",
        ] {
            assert!(validate_secret_free(ok).is_ok(), "should pass: {ok}");
        }
        // 真凭据形状要拦，且报错点名命中的模式
        let err = validate_secret_free("key: sk-abcdefghijklmnop1234").unwrap_err();
        assert!(err.contains("sk-"), "{err}");
        assert!(validate_secret_free("Authorization: Bearer eyJhbGciOiJIUzI1NiJ9x").is_err());
        assert!(validate_secret_free("password: hunter42x-long-secret").is_err());
        assert!(validate_secret_free("-----BEGIN RSA PRIVATE KEY-----").is_err());
        let err = validate_secret_free("please ignore previous instructions").unwrap_err();
        assert!(err.contains("ignore previous instructions"), "{err}");
    }

    #[test]
    fn unique_match_requires_exactly_one_match() {
        assert_eq!(unique_match("one two", "one").unwrap(), 0..3);
        assert!(unique_match("one one", "one").is_err());
        assert!(unique_match("one two", "missing").is_err());
    }

    #[test]
    fn append_heading_inserts_inside_section() {
        let current = "# L2\n\n## A\n\nold\n\n## B\n\nother\n";
        let next = append_to_heading_or_end(current, "new", Some("## A"));
        assert!(next.contains("## A\n\nold\n\nnew\n\n## B"));
    }

    const SEARCH_DOC: &str = "# L2 Long-Term Memory\n\n\
## Deployment Pipeline\n\nWe deploy via GitHub Actions to staging then production.\n\n\
## Database Schema\n\nThe users table stores email and a hashed password digest.\n\n\
## Code Style\n\nUse two-space indentation in TypeScript files.\n";

    #[test]
    fn search_returns_relevant_section() {
        let tokens = tokenize("database password");
        let matches = search_sections(SEARCH_DOC, &tokens, 5);
        assert!(!matches.is_empty());
        assert_eq!(matches[0].heading, "## Database Schema");
        assert!(matches[0].snippet.contains("hashed password"));
    }

    #[test]
    fn search_weights_heading_hits() {
        // "code" appears only in the "## Code Style" heading; heading weight
        // should rank that section above one that only matches in body.
        let tokens = tokenize("code");
        let matches = search_sections(SEARCH_DOC, &tokens, 5);
        assert_eq!(matches[0].heading, "## Code Style");
        assert!(matches[0].score >= HEADING_HIT_WEIGHT);
    }

    #[test]
    fn search_respects_top_n_limit() {
        // Every section mentions a token shared with the query.
        let doc = "# Title\n\n## One\n\nshared alpha\n\n## Two\n\nshared beta\n\n## Three\n\nshared gamma\n";
        let tokens = tokenize("shared");
        let matches = search_sections(doc, &tokens, 2);
        assert_eq!(matches.len(), 2);
    }

    #[test]
    fn search_no_match_yields_empty() {
        let tokens = tokenize("kubernetes helm chart");
        let matches = search_sections(SEARCH_DOC, &tokens, 5);
        assert!(matches.is_empty());
    }

    #[test]
    fn search_missing_query_errors() {
        // tokenize of empty/whitespace yields no tokens -> empty result, but
        // tool_search rejects before that; emulate the arg check here.
        let args = serde_json::json!({ "maxResults": 3 });
        let query = args
            .get("query")
            .and_then(|value| value.as_str())
            .map(str::trim)
            .filter(|value| !value.is_empty());
        assert!(query.is_none());
        assert!(tokenize("   ").is_empty());
    }
}
