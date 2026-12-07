//! 工作区看板（Workspace Board）的唯一持久化与投影负责人。
//!
//! 负责：
//! - 看板状态列定义（名称、色调、图标、顺序）、列宽、排序与显示偏好的规范化与持久化（`{app_data_dir}/workspace_board.json`）；
//! - 单个或批量工作区卡片元数据（所属状态列、置顶、手动顺序、显示别名、备注、归档）的原子更新与删除列回退迁移；
//! - 汇总已登记项目、磁盘 Git 工作树（`git worktree list --porcelain`）与关联项目对话，先输出目录与对话快照，再按项目返回 Git 工作树与状态；
//! - 从看板列或现有工作树一键创建新工作树 / 新对话，并写入目标列状态。

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, Weak};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tauri::{AppHandle, Emitter, Manager, State};
use uuid::Uuid;

use crate::chat::commands::catalog::{create_chat_conversation_configured, ConversationLaunch};
use crate::chat::commands::title::PLACEHOLDER_CONVERSATION_TITLE;
use crate::chat::storage::{self, atomic_write};
use crate::chat::types::{
    AgentRuntimeConfig, ChatProject, ConversationListItem, ConversationWorktree,
};
use crate::dock::git::{self, DiscoveredGitWorktree};
use crate::state::AppState;

pub const WORKSPACE_BOARD_CHANGED_EVENT: &str = "workspace-board-changed";

pub const DEFAULT_WORKSPACE_STATUS_ID: &str = "in-progress";
pub const WORKSPACE_BOARD_COLUMN_WIDTH_DEFAULT: u16 = 304;
pub const WORKSPACE_BOARD_COLUMN_WIDTH_MIN: u16 = 240;
pub const WORKSPACE_BOARD_COLUMN_WIDTH_MAX: u16 = 520;

const MAX_STATUS_LABEL_CHARS: usize = 32;
const MAX_DISPLAY_NAME_CHARS: usize = 80;
const MAX_COMMENT_CHARS: usize = 500;

pub const VALID_STATUS_COLORS: &[&str] = &[
    "neutral", "blue", "sky", "violet", "amber", "emerald", "rose", "zinc",
];

pub const VALID_STATUS_ICONS: &[&str] = &[
    "circle",
    "circle-dot",
    "circle-dashed",
    "circle-ellipsis",
    "git-pull-request",
    "timer",
    "flag",
    "circle-alert",
    "circle-pause",
    "circle-play",
    "circle-check",
    "ban",
];

fn board_mutation_lock() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn board_file_path(app: &AppHandle) -> Result<PathBuf, String> {
    let base = app
        .path()
        .app_data_dir()
        .map_err(|e| format!("app_data_dir unavailable: {e}"))?;
    if !base.exists() {
        fs::create_dir_all(&base).map_err(|e| format!("create app_data_dir: {e}"))?;
    }
    Ok(base.join("workspace_board.json"))
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceStatusDefinition {
    pub id: String,
    /// 内置默认列在用户未重命名时保存为空串，由前端按当前界面语言展示；用户自定义或重命名后存实际文本。
    #[serde(default)]
    pub label: String,
    pub color: String,
    pub icon: String,
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum WorkspaceBoardSortBy {
    #[default]
    Recent,
    Manual,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceBoardConfig {
    pub statuses: Vec<WorkspaceStatusDefinition>,
    #[serde(default = "default_column_width")]
    pub column_width: u16,
    #[serde(default)]
    pub sort_by: WorkspaceBoardSortBy,
    #[serde(default)]
    pub show_archived: bool,
    #[serde(default)]
    pub hide_empty_workspaces: bool,
}

fn default_column_width() -> u16 {
    WORKSPACE_BOARD_COLUMN_WIDTH_DEFAULT
}

impl Default for WorkspaceBoardConfig {
    fn default() -> Self {
        Self {
            statuses: default_workspace_statuses(),
            column_width: WORKSPACE_BOARD_COLUMN_WIDTH_DEFAULT,
            sort_by: WorkspaceBoardSortBy::Recent,
            show_archived: false,
            hide_empty_workspaces: false,
        }
    }
}

pub fn default_workspace_statuses() -> Vec<WorkspaceStatusDefinition> {
    vec![
        WorkspaceStatusDefinition {
            id: "todo".to_string(),
            label: String::new(),
            color: "neutral".to_string(),
            icon: "circle".to_string(),
        },
        WorkspaceStatusDefinition {
            id: "in-progress".to_string(),
            label: String::new(),
            color: "amber".to_string(),
            icon: "circle-dot".to_string(),
        },
        WorkspaceStatusDefinition {
            id: "in-review".to_string(),
            label: String::new(),
            color: "violet".to_string(),
            icon: "git-pull-request".to_string(),
        },
        WorkspaceStatusDefinition {
            id: "done".to_string(),
            label: String::new(),
            color: "emerald".to_string(),
            icon: "circle-check".to_string(),
        },
    ]
}

fn default_visual_for_status(id: &str) -> (&'static str, &'static str) {
    match id {
        "todo" => ("neutral", "circle"),
        "in-progress" => ("amber", "circle-dot"),
        "in-review" => ("violet", "git-pull-request"),
        "done" | "completed" => ("emerald", "circle-check"),
        _ => ("neutral", "circle-dot"),
    }
}

fn is_builtin_status_id(id: &str) -> bool {
    matches!(id, "todo" | "in-progress" | "in-review" | "done")
}

fn slugify_status_id(raw: &str) -> String {
    let mut out = String::new();
    let mut prev_dash = false;
    for ch in raw.trim().chars() {
        let lower = ch.to_ascii_lowercase();
        if lower.is_ascii_alphanumeric() || lower == '_' {
            out.push(lower);
            prev_dash = false;
        } else if !prev_dash && !out.is_empty() {
            out.push('-');
            prev_dash = true;
        }
    }
    let trimmed = out.trim_matches('-');
    if trimmed.is_empty() {
        "status".to_string()
    } else if trimmed == "completed" {
        "done".to_string()
    } else {
        trimmed.to_string()
    }
}

fn unique_status_id(base: &str, used: &HashSet<String>) -> String {
    if !used.contains(base) {
        return base.to_string();
    }
    for idx in 2..200 {
        let candidate = format!("{base}-{idx}");
        if !used.contains(&candidate) {
            return candidate;
        }
    }
    format!("status-{}", Uuid::new_v4().simple())
}

fn sanitize_collapsed_text(raw: &str, max_chars: usize) -> String {
    raw.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(max_chars)
        .collect()
}

pub fn clamp_column_width(width: u16) -> u16 {
    width.clamp(
        WORKSPACE_BOARD_COLUMN_WIDTH_MIN,
        WORKSPACE_BOARD_COLUMN_WIDTH_MAX,
    )
}

pub fn normalize_workspace_statuses(
    raw: Vec<WorkspaceStatusDefinition>,
) -> Vec<WorkspaceStatusDefinition> {
    let mut out = Vec::new();
    let mut used = HashSet::new();

    for (idx, item) in raw.into_iter().enumerate() {
        let seed = if item.id.trim().is_empty() {
            &item.label
        } else {
            &item.id
        };
        let base_id = slugify_status_id(seed);
        let id = unique_status_id(&base_id, &used);
        used.insert(id.clone());

        let label = sanitize_collapsed_text(&item.label, MAX_STATUS_LABEL_CHARS);
        let label = if label.is_empty() && !is_builtin_status_id(&id) {
            format!("Status {}", out.len() + 1)
        } else {
            label
        };

        let (default_color, default_icon) = default_visual_for_status(&id);
        let color = if VALID_STATUS_COLORS.contains(&item.color.as_str()) {
            item.color
        } else if is_builtin_status_id(&id) {
            default_color.to_string()
        } else {
            VALID_STATUS_COLORS[idx % VALID_STATUS_COLORS.len()].to_string()
        };
        let icon = if VALID_STATUS_ICONS.contains(&item.icon.as_str()) {
            item.icon
        } else {
            default_icon.to_string()
        };

        out.push(WorkspaceStatusDefinition {
            id,
            label,
            color,
            icon,
        });
    }

    if out.is_empty() {
        default_workspace_statuses()
    } else {
        out
    }
}

pub fn resolve_default_status_id(statuses: &[WorkspaceStatusDefinition]) -> String {
    if statuses.iter().any(|s| s.id == DEFAULT_WORKSPACE_STATUS_ID) {
        DEFAULT_WORKSPACE_STATUS_ID.to_string()
    } else {
        statuses
            .first()
            .map(|s| s.id.clone())
            .unwrap_or_else(|| DEFAULT_WORKSPACE_STATUS_ID.to_string())
    }
}

pub fn resolve_workspace_status(
    raw_status: Option<&str>,
    statuses: &[WorkspaceStatusDefinition],
) -> String {
    if let Some(raw) = raw_status {
        let normalized = if raw == "completed" { "done" } else { raw };
        if statuses.iter().any(|s| s.id == normalized) {
            return normalized.to_string();
        }
    }
    resolve_default_status_id(statuses)
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceBoardItemMeta {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    #[serde(default)]
    pub pinned: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub manual_order: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub comment: Option<String>,
    #[serde(default)]
    pub archived: bool,
    #[serde(default)]
    pub updated_at: i64,
}

impl WorkspaceBoardItemMeta {
    fn is_effectively_default(&self, default_status: &str) -> bool {
        let status_is_default = self
            .status
            .as_deref()
            .is_none_or(|status| status == default_status);
        status_is_default
            && !self.pinned
            && self.manual_order.is_none()
            && self.display_name.is_none()
            && self.comment.is_none()
            && !self.archived
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PersistedWorkspaceBoardFile {
    #[serde(default)]
    version: u32,
    #[serde(default)]
    config: WorkspaceBoardConfig,
    #[serde(default)]
    items: BTreeMap<String, WorkspaceBoardItemMeta>,
}

impl PersistedWorkspaceBoardFile {
    fn normalize(&mut self) {
        self.version = 1;
        self.config.statuses =
            normalize_workspace_statuses(std::mem::take(&mut self.config.statuses));
        self.config.column_width = clamp_column_width(self.config.column_width);
    }
}

fn read_board_file(path: &Path) -> Result<PersistedWorkspaceBoardFile, String> {
    if !path.exists() {
        let mut fresh = PersistedWorkspaceBoardFile {
            version: 1,
            config: WorkspaceBoardConfig::default(),
            items: BTreeMap::new(),
        };
        fresh.normalize();
        return Ok(fresh);
    }
    let content =
        fs::read_to_string(path).map_err(|e| format!("read workspace_board.json: {e}"))?;
    let mut parsed: PersistedWorkspaceBoardFile =
        serde_json::from_str(&content).map_err(|e| format!("parse workspace_board.json: {e}"))?;
    parsed.normalize();
    Ok(parsed)
}

fn write_board_file(path: &Path, data: &PersistedWorkspaceBoardFile) -> Result<(), String> {
    let serialized = serde_json::to_string_pretty(data)
        .map_err(|e| format!("serialize workspace_board.json: {e}"))?;
    atomic_write(path, &serialized, "workspace_board")
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceBoardConfigPatch {
    pub statuses: Option<Vec<WorkspaceStatusDefinition>>,
    pub column_width: Option<u16>,
    pub sort_by: Option<WorkspaceBoardSortBy>,
    pub show_archived: Option<bool>,
    pub hide_empty_workspaces: Option<bool>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceBoardItemPatch {
    pub id: String,
    pub status: Option<String>,
    pub pinned: Option<bool>,
    pub manual_order: Option<i64>,
    /// 传空串 `""` 表示清除自定义名称并恢复默认分支/项目名。
    pub display_name: Option<String>,
    /// 传空串 `""` 表示清除备注。
    pub comment: Option<String>,
    pub archived: Option<bool>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceBoardConversation {
    pub id: String,
    pub title: String,
    pub provider_id: String,
    pub model: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent_runtime: Option<AgentRuntimeConfig>,
    pub updated_at: i64,
    pub created_at: i64,
    pub message_count: usize,
    pub pinned: bool,
}

impl From<&ConversationListItem> for WorkspaceBoardConversation {
    fn from(entry: &ConversationListItem) -> Self {
        Self {
            id: entry.id.clone(),
            title: entry.title.clone(),
            provider_id: entry.provider_id.clone(),
            model: entry.model.clone(),
            agent_runtime: Some(entry.agent_runtime.clone()),
            updated_at: entry.updated_at,
            created_at: entry.created_at,
            message_count: entry.message_count,
            pinned: entry.pinned,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceBoardEntry {
    pub id: String,
    pub project_id: String,
    pub project_name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project_color: Option<String>,
    pub path: String,
    pub is_root: bool,
    pub is_git_repo: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub head_sha: Option<String>,
    pub detached: bool,
    pub exists_on_disk: bool,
    pub changed_files: u32,
    pub conflicted_files: u32,
    pub ahead: i32,
    pub behind: i32,
    pub status: String,
    pub pinned: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub manual_order: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub comment: Option<String>,
    pub archived: bool,
    pub last_activity_at: i64,
    pub conversations: Vec<WorkspaceBoardConversation>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceBoardSnapshot {
    pub config: WorkspaceBoardConfig,
    pub projects: Vec<ChatProject>,
    pub workspaces: Vec<WorkspaceBoardEntry>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub cached_git: Vec<WorkspaceBoardEntry>,
}

pub fn compose_workspace_id(project_id: &str, path: &str) -> String {
    serde_json::to_string(&(project_id, path))
        .unwrap_or_else(|_| format!("[\"{project_id}\",\"{path}\"]"))
}

fn normalize_workspace_path(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if let Ok(canon) = fs::canonicalize(trimmed) {
        return crate::utils::strip_windows_verbatim_prefix(canon)
            .to_string_lossy()
            .into_owned();
    }
    let stripped = crate::utils::strip_windows_verbatim_prefix(PathBuf::from(trimmed));
    let text = stripped.to_string_lossy();
    if text.len() > 1 {
        let trimmed_sep = text.trim_end_matches(['/', '\\']);
        if !trimmed_sep.is_empty() && !trimmed_sep.ends_with(':') {
            return trimmed_sep.to_string();
        }
    }
    text.into_owned()
}

fn apply_config_patch(file: &mut PersistedWorkspaceBoardFile, patch: WorkspaceBoardConfigPatch) {
    if let Some(raw_statuses) = patch.statuses {
        let old_statuses = file.config.statuses.clone();
        let next_statuses = normalize_workspace_statuses(raw_statuses);
        let next_ids: HashSet<&str> = next_statuses.iter().map(|s| s.id.as_str()).collect();

        // 与 Orca 一致：删除某状态列时，属于该列的工作区自动落入相邻列，不会悄悄跳回默认列或悬空。
        for (old_idx, old_status) in old_statuses.iter().enumerate() {
            if next_ids.contains(old_status.id.as_str()) {
                continue;
            }
            let fallback_idx = old_idx.min(next_statuses.len().saturating_sub(1));
            let fallback_id = next_statuses[fallback_idx].id.clone();
            for meta in file.items.values_mut() {
                let matches_removed = meta.status.as_deref() == Some(old_status.id.as_str())
                    || (meta.status.is_none() && old_status.id == DEFAULT_WORKSPACE_STATUS_ID);
                if matches_removed {
                    meta.status = Some(fallback_id.clone());
                }
            }
        }
        file.config.statuses = next_statuses;
    }
    if let Some(width) = patch.column_width {
        file.config.column_width = clamp_column_width(width);
    }
    if let Some(sort_by) = patch.sort_by {
        file.config.sort_by = sort_by;
    }
    if let Some(show_archived) = patch.show_archived {
        file.config.show_archived = show_archived;
    }
    if let Some(hide_empty) = patch.hide_empty_workspaces {
        file.config.hide_empty_workspaces = hide_empty;
    }
}

fn apply_item_patches(
    file: &mut PersistedWorkspaceBoardFile,
    patches: Vec<WorkspaceBoardItemPatch>,
    now: i64,
) {
    let default_status = resolve_default_status_id(&file.config.statuses);
    for patch in patches {
        let id = patch.id.trim();
        if id.is_empty() {
            continue;
        }
        let mut entry = file.items.get(id).cloned().unwrap_or_default();
        if let Some(raw_status) = patch.status {
            let resolved = resolve_workspace_status(Some(raw_status.trim()), &file.config.statuses);
            entry.status = Some(resolved);
        }
        if let Some(pinned) = patch.pinned {
            entry.pinned = pinned;
        }
        if let Some(manual_order) = patch.manual_order {
            entry.manual_order = Some(manual_order);
        }
        if let Some(raw_name) = patch.display_name {
            let cleaned = sanitize_collapsed_text(&raw_name, MAX_DISPLAY_NAME_CHARS);
            entry.display_name = (!cleaned.is_empty()).then_some(cleaned);
        }
        if let Some(raw_comment) = patch.comment {
            let trimmed: String = raw_comment.trim().chars().take(MAX_COMMENT_CHARS).collect();
            entry.comment = (!trimmed.is_empty()).then_some(trimmed);
        }
        if let Some(archived) = patch.archived {
            entry.archived = archived;
        }
        entry.updated_at = now;

        if entry.is_effectively_default(&default_status) {
            file.items.remove(id);
        } else {
            file.items.insert(id.to_string(), entry);
        }
    }
}

fn lookup_item_meta<'a>(
    items: &'a BTreeMap<String, WorkspaceBoardItemMeta>,
    canonical_id: &str,
    legacy_raw_id: Option<&str>,
) -> Option<&'a WorkspaceBoardItemMeta> {
    items
        .get(canonical_id)
        .or_else(|| legacy_raw_id.and_then(|legacy| items.get(legacy)))
}

fn workspace_entry(
    board: &PersistedWorkspaceBoardFile,
    project: &ChatProject,
    raw_path: &str,
    path: String,
    is_root: bool,
    exists_on_disk: bool,
) -> WorkspaceBoardEntry {
    let id = compose_workspace_id(&project.id, &path);
    let legacy_id = (raw_path != path).then(|| compose_workspace_id(&project.id, raw_path));
    let meta = lookup_item_meta(&board.items, &id, legacy_id.as_deref());
    let last_activity_at = meta.map_or(0, |m| m.updated_at);
    WorkspaceBoardEntry {
        id,
        project_id: project.id.clone(),
        project_name: project.name.clone(),
        project_color: project.color.clone(),
        exists_on_disk,
        path,
        is_root,
        is_git_repo: !is_root,
        branch: None,
        head_sha: None,
        detached: false,
        changed_files: 0,
        conflicted_files: 0,
        ahead: 0,
        behind: 0,
        status: resolve_workspace_status(
            meta.and_then(|m| m.status.as_deref()),
            &board.config.statuses,
        ),
        pinned: meta.is_some_and(|m| m.pinned),
        manual_order: meta.and_then(|m| m.manual_order),
        display_name: meta.and_then(|m| m.display_name.clone()),
        comment: meta.and_then(|m| m.comment.clone()),
        archived: meta.is_some_and(|m| m.archived),
        last_activity_at: if is_root {
            last_activity_at.max(project.updated_at)
        } else {
            last_activity_at
        },
        conversations: Vec::new(),
    }
}

fn build_snapshot_sync(app: &AppHandle) -> Result<WorkspaceBoardSnapshot, String> {
    let board_file = {
        let _guard = board_mutation_lock();
        read_board_file(&board_file_path(app)?)?
    };
    // Legacy folders without a registered root cannot appear on the board.
    let projects: Vec<_> = storage::load_project_index(app)?
        .projects
        .into_iter()
        .filter(|project| project.root_path.is_some())
        .collect();
    let conv_index = storage::load_index_or_scan(app)?;

    let mut by_project_name = HashMap::new();
    let mut project_roots = HashMap::new();
    let mut workspaces = HashMap::new();
    let mut cached_git = Vec::new();
    let cache_dir = workspace_git_cache_dir(app);
    for project in &projects {
        let Some(raw_root) = project.root_path.as_deref() else {
            continue;
        };
        let path = normalize_workspace_path(raw_root);
        by_project_name.insert(project.name.as_str(), project.id.as_str());
        project_roots.insert(project.id.as_str(), (project, path.clone()));
        let root_exists = Path::new(&path).is_dir();
        let root = workspace_entry(&board_file, project, raw_root, path, true, root_exists);
        if let Some(cached) = cache_dir.as_ref().and_then(|dir| {
            read_project_git_cache(&project_git_cache_path(dir, &project.id), &root.path)
        }) {
            cached_git.extend(project_git_workspaces(
                &board_file,
                project,
                root.clone(),
                cached.worktrees,
            ));
        }
        workspaces.insert(root.id.clone(), root);
    }

    for conv in &conv_index.conversations {
        if conv.archived || conv.set_id.is_some() || conv.bot_id.is_some() {
            continue;
        }
        let resolved_project_id = conv.project_id.as_deref().or_else(|| {
            conv.folder
                .as_deref()
                .map(str::trim)
                .and_then(|folder| by_project_name.get(folder).copied())
        });
        let Some((project, root)) = resolved_project_id.and_then(|id| project_roots.get(id)) else {
            continue;
        };

        let worktree = conv.worktree.as_ref().and_then(|wt| {
            let path = normalize_workspace_path(&wt.path);
            (!path.is_empty() && path != *root).then_some((wt, path))
        });
        let entry = if let Some((wt, path)) = worktree {
            let id = compose_workspace_id(&project.id, &path);
            workspaces.entry(id).or_insert_with(|| {
                let exists = Path::new(&path).is_dir();
                let mut entry =
                    workspace_entry(&board_file, project, wt.path.trim(), path, false, exists);
                let branch = wt.branch.trim();
                entry.branch = (!branch.is_empty()).then(|| branch.to_string());
                entry
            })
        } else {
            let Some(entry) = workspaces.get_mut(&compose_workspace_id(&project.id, root)) else {
                continue;
            };
            entry
        };
        entry.last_activity_at = entry.last_activity_at.max(conv.updated_at);
        entry
            .conversations
            .push(WorkspaceBoardConversation::from(conv));
    }

    let mut workspaces: Vec<_> = workspaces.into_values().collect();
    for ws in &mut workspaces {
        ws.conversations.sort_by(|a, b| {
            b.updated_at
                .cmp(&a.updated_at)
                .then_with(|| a.id.cmp(&b.id))
        });
    }
    workspaces.sort_by(|a, b| {
        b.last_activity_at
            .cmp(&a.last_activity_at)
            .then_with(|| a.project_name.cmp(&b.project_name))
            .then_with(|| b.is_root.cmp(&a.is_root))
            .then_with(|| a.path.cmp(&b.path))
    });
    Ok(WorkspaceBoardSnapshot {
        config: board_file.config,
        projects,
        workspaces,
        cached_git,
    })
}

fn apply_worktree_git(entry: &mut WorkspaceBoardEntry, git: &DiscoveredGitWorktree) {
    entry.branch.clone_from(&git.branch);
    entry.head_sha.clone_from(&git.head_sha);
    entry.detached = git.detached;
    entry.changed_files = git.changed_files;
    entry.conflicted_files = git.conflicted_files;
    entry.ahead = git.ahead;
    entry.behind = git.behind;
}

#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
struct ProjectGitCache {
    root_path: String,
    worktrees: Vec<BoardGitWorktree>,
}

#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
struct BoardGitWorktree {
    path: String,
    git: DiscoveredGitWorktree,
}

fn workspace_git_cache_dir(app: &AppHandle) -> Option<PathBuf> {
    Some(app.path().app_cache_dir().ok()?.join("workspace-board"))
}

fn project_git_cache_path(cache_dir: &Path, project_id: &str) -> PathBuf {
    cache_dir.join(format!(
        "{:x}.v1.json",
        Sha256::digest(project_id.as_bytes())
    ))
}

fn read_project_git_cache(path: &Path, root_path: &str) -> Option<ProjectGitCache> {
    let cached: ProjectGitCache = serde_json::from_slice(&fs::read(path).ok()?).ok()?;
    (cached.root_path == root_path).then_some(cached)
}

fn project_git_scan_lock(project_id: &str) -> Arc<Mutex<()>> {
    static LOCKS: OnceLock<Mutex<HashMap<String, Weak<Mutex<()>>>>> = OnceLock::new();
    let mut locks = LOCKS
        .get_or_init(Mutex::default)
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    locks.retain(|_, lock| lock.strong_count() != 0);
    if let Some(lock) = locks.get(project_id).and_then(Weak::upgrade) {
        return lock;
    }
    let lock = Arc::new(Mutex::new(()));
    locks.insert(project_id.to_string(), Arc::downgrade(&lock));
    lock
}

fn refresh_project_git_cache(
    cache_path: Option<&Path>,
    root_path: &str,
) -> Result<ProjectGitCache, String> {
    let previous = cache_path.and_then(|path| read_project_git_cache(path, root_path));
    let by_path: HashMap<_, _> = previous
        .iter()
        .flat_map(|cached| &cached.worktrees)
        .map(|worktree| (worktree.path.as_str(), &worktree.git))
        .collect();
    let worktrees = git::list_repo_worktrees(root_path)?
        .into_iter()
        .map(|mut git| {
            let path = normalize_workspace_path(&git.path);
            if git::refresh_worktree_status(&mut git).is_err() {
                if let Some(prior) = by_path
                    .get(path.as_str())
                    .filter(|prior| prior.head_sha == git.head_sha && prior.branch == git.branch)
                {
                    git.changed_files = prior.changed_files;
                    git.conflicted_files = prior.conflicted_files;
                    git.ahead = prior.ahead;
                    git.behind = prior.behind;
                }
            }
            BoardGitWorktree { path, git }
        })
        .collect();
    let refreshed = ProjectGitCache {
        root_path: root_path.to_string(),
        worktrees,
    };
    if previous.as_ref() != Some(&refreshed) {
        if let Some(path) = cache_path {
            let result = serde_json::to_vec(&refreshed)
                .map_err(|error| error.to_string())
                .and_then(|bytes| {
                    storage::atomic_write_bytes(path, &bytes, "workspace board Git cache")
                });
            if let Err(error) = result {
                eprintln!("Could not save workspace board Git cache: {error}");
            }
        }
    }
    Ok(refreshed)
}

fn project_git_workspaces(
    board: &PersistedWorkspaceBoardFile,
    project: &ChatProject,
    mut root: WorkspaceBoardEntry,
    worktrees: Vec<BoardGitWorktree>,
) -> Vec<WorkspaceBoardEntry> {
    if worktrees.is_empty() {
        return Vec::new();
    }
    root.is_git_repo = true;
    let root_git = worktrees
        .iter()
        .find(|worktree| worktree.path == root.path)
        .or_else(|| worktrees.iter().find(|worktree| worktree.git.is_primary));
    if let Some(worktree) = root_git {
        apply_worktree_git(&mut root, &worktree.git);
    }

    let mut seen = HashSet::from([root.id.clone()]);
    let mut entries = vec![root];
    for BoardGitWorktree { path, git } in worktrees {
        if path.is_empty() {
            continue;
        }
        let mut entry = workspace_entry(board, project, &git.path, path, false, git.exists_on_disk);
        if !seen.insert(entry.id.clone()) {
            continue;
        }
        // Historical conversations still surface a prunable worktree via the initial catalog.
        if git.prunable && !git.exists_on_disk {
            let legacy_id =
                (git.path != entry.path).then(|| compose_workspace_id(&project.id, &git.path));
            if lookup_item_meta(&board.items, &entry.id, legacy_id.as_deref()).is_none() {
                continue;
            }
        }
        apply_worktree_git(&mut entry, &git);
        entries.push(entry);
    }
    entries
}

fn load_project_git(app: &AppHandle, project_id: &str) -> Result<Vec<WorkspaceBoardEntry>, String> {
    // Serialize refreshes for this project; the first-paint cache read uses the atomic file directly.
    let lock = project_git_scan_lock(project_id);
    let _guard = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let project = storage::find_project_by_id(app, project_id)?;
    let Some(raw_root) = project.root_path.as_deref() else {
        return Ok(Vec::new());
    };
    let root_path = normalize_workspace_path(raw_root);
    let cache_path =
        workspace_git_cache_dir(app).map(|dir| project_git_cache_path(&dir, project_id));
    let discovered = refresh_project_git_cache(cache_path.as_deref(), &root_path)?;
    let board = {
        let _guard = board_mutation_lock();
        read_board_file(&board_file_path(app)?)?
    };

    let root_exists = Path::new(&root_path).is_dir();
    let root = workspace_entry(&board, &project, raw_root, root_path, true, root_exists);
    Ok(project_git_workspaces(
        &board,
        &project,
        root,
        discovered.worktrees,
    ))
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateBoardWorkspaceInput {
    pub project_id: String,
    /// `"new_worktree"` | `"existing_worktree"` | `"root"`
    pub mode: String,
    pub status: Option<String>,
    pub worktree_path: Option<String>,
    pub base_branch: Option<String>,
    pub branch_name: Option<String>,
    pub display_name: Option<String>,
    pub comment: Option<String>,
    #[serde(default = "default_true")]
    pub open_chat: bool,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateBoardWorkspaceResult {
    pub workspace_id: String,
    pub path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub conversation_id: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

#[tauri::command]
pub async fn workspace_board_snapshot(app: AppHandle) -> Result<WorkspaceBoardSnapshot, String> {
    tauri::async_runtime::spawn_blocking(move || build_snapshot_sync(&app))
        .await
        .map_err(|e| format!("workspace_board_snapshot join: {e}"))?
}

#[tauri::command]
pub async fn workspace_board_project_git(
    app: AppHandle,
    project_id: String,
) -> Result<Vec<WorkspaceBoardEntry>, String> {
    tauri::async_runtime::spawn_blocking(move || load_project_git(&app, &project_id))
        .await
        .map_err(|e| format!("workspace_board_project_git join: {e}"))?
}

#[tauri::command]
pub async fn workspace_board_update_config(
    app: AppHandle,
    patch: WorkspaceBoardConfigPatch,
) -> Result<WorkspaceBoardConfig, String> {
    let app_for_emit = app.clone();
    let config = tauri::async_runtime::spawn_blocking(move || {
        let _guard = board_mutation_lock();
        let path = board_file_path(&app)?;
        let mut file = read_board_file(&path)?;
        apply_config_patch(&mut file, patch);
        write_board_file(&path, &file)?;
        Ok::<WorkspaceBoardConfig, String>(file.config)
    })
    .await
    .map_err(|e| format!("workspace_board_update_config join: {e}"))??;
    let _ = app_for_emit.emit(WORKSPACE_BOARD_CHANGED_EVENT, ());
    Ok(config)
}

#[tauri::command]
pub async fn workspace_board_update_items(
    app: AppHandle,
    updates: Vec<WorkspaceBoardItemPatch>,
) -> Result<(), String> {
    if updates.is_empty() {
        return Ok(());
    }
    let app_for_emit = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let _guard = board_mutation_lock();
        let path = board_file_path(&app)?;
        let mut file = read_board_file(&path)?;
        let now = chrono::Local::now().timestamp();
        apply_item_patches(&mut file, updates, now);
        write_board_file(&path, &file)
    })
    .await
    .map_err(|e| format!("workspace_board_update_items join: {e}"))??;
    let _ = app_for_emit.emit(WORKSPACE_BOARD_CHANGED_EVENT, ());
    Ok(())
}

#[tauri::command]
pub async fn workspace_board_create_workspace(
    app: AppHandle,
    state: State<'_, AppState>,
    input: CreateBoardWorkspaceInput,
) -> Result<CreateBoardWorkspaceResult, String> {
    let project = storage::find_project_by_id(&app, input.project_id.trim())?;
    let root_raw = project
        .root_path
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| format!("项目「{}」尚未配置工作目录。", project.name))?
        .to_string();
    let normalized_root = normalize_workspace_path(&root_raw);
    if !Path::new(&normalized_root).is_dir() {
        return Err(format!("项目目录不存在：{normalized_root}"));
    }

    let seed_conv_id = format!("conv_{}", Uuid::new_v4());
    let (target_path, target_branch, attach_worktree) = match input.mode.as_str() {
        "new_worktree" => {
            let root_for_git = normalized_root.clone();
            let base = input
                .base_branch
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            let branch_req = input
                .branch_name
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            let seed = seed_conv_id.clone();
            let (created_path, created_branch) = tauri::async_runtime::spawn_blocking(move || {
                crate::dock::git::create_project_worktree(
                    &root_for_git,
                    &seed,
                    base.as_deref(),
                    branch_req.as_deref(),
                )
            })
            .await
            .map_err(|e| format!("create_project_worktree join: {e}"))??;
            let norm = normalize_workspace_path(&created_path);
            let wt = ConversationWorktree {
                path: norm.clone(),
                branch: created_branch.clone(),
            };
            (norm, Some(created_branch), Some(wt))
        }
        "existing_worktree" => {
            let raw_wt = input
                .worktree_path
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "缺少目标工作树路径。".to_string())?;
            let norm_wt = normalize_workspace_path(raw_wt);
            if !Path::new(&norm_wt).is_dir() {
                return Err(format!("工作树目录不存在：{norm_wt}"));
            }
            let norm_for_git = norm_wt.clone();
            let branch = match input
                .branch_name
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                Some(explicit) => explicit.to_string(),
                None => tauri::async_runtime::spawn_blocking(move || {
                    git::list_repo_worktrees(&norm_for_git)
                        .ok()
                        .and_then(|list| {
                            list.into_iter()
                                .find(|item| normalize_workspace_path(&item.path) == norm_for_git)
                                .and_then(|item| item.branch)
                        })
                        .unwrap_or_else(|| "HEAD".to_string())
                })
                .await
                .map_err(|e| format!("inspect existing worktree join: {e}"))?,
            };
            let attach = (norm_wt != normalized_root).then(|| ConversationWorktree {
                path: norm_wt.clone(),
                branch: branch.clone(),
            });
            (norm_wt, Some(branch), attach)
        }
        "root" => (normalized_root.clone(), None, None),
        other => return Err(format!("不支持的工作区创建模式：{other}")),
    };

    let workspace_id = compose_workspace_id(&project.id, &target_path);
    let created_worktree = input.mode == "new_worktree";
    let mut warnings = Vec::new();

    if input.status.is_some()
        || input.display_name.is_some()
        || input.comment.is_some()
        || input.mode == "new_worktree"
    {
        let app_for_save = app.clone();
        let ws_id = workspace_id.clone();
        let status = input.status.clone();
        let display_name = input.display_name.clone();
        let comment = input.comment.clone();
        let saved = tauri::async_runtime::spawn_blocking(move || {
            let _guard = board_mutation_lock();
            let path = board_file_path(&app_for_save)?;
            let mut file = read_board_file(&path)?;
            let now = chrono::Local::now().timestamp();
            apply_item_patches(
                &mut file,
                vec![WorkspaceBoardItemPatch {
                    id: ws_id,
                    status,
                    pinned: None,
                    manual_order: None,
                    display_name,
                    comment,
                    archived: Some(false),
                }],
                now,
            );
            write_board_file(&path, &file)
        })
        .await
        .unwrap_or_else(|error| Err(format!("Could not save the workspace board: {error}")));
        if let Err(error) = saved {
            if !created_worktree {
                return Err(error);
            }
            warnings.push(error);
        }
    }

    let conversation_id = if input.open_chat {
        let launch = attach_worktree.map(|worktree| ConversationLaunch {
            id: seed_conv_id,
            title: PLACEHOLDER_CONVERSATION_TITLE.to_string(),
            runtime: None,
            thinking_level: None,
            cwd: None,
            worktree: Some(worktree),
            bot_id: None,
        });
        let reuse_blank = launch.is_none();
        let created = create_chat_conversation_configured(
            &app,
            state.inner(),
            None,
            None,
            Some(project.name.clone()),
            Some(project.id.clone()),
            None,
            None,
            reuse_blank,
            launch,
        )
        .await;
        match created {
            Ok(conversation) => Some(conversation.id),
            Err(error) if created_worktree => {
                warnings.push(error);
                None
            }
            Err(error) => return Err(error),
        }
    } else {
        None
    };

    let _ = app.emit(WORKSPACE_BOARD_CHANGED_EVENT, ());
    Ok(CreateBoardWorkspaceResult {
        workspace_id,
        path: target_path,
        branch: target_branch,
        conversation_id,
        warnings,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disk_cache_preserves_worktrees_during_git_failure_and_reconciles_the_next_scan() {
        let temp = tempfile::tempdir().unwrap();
        let repo = temp.path().join("repo");
        let worktree = temp.path().join("worktree");
        let cache_path = project_git_cache_path(&temp.path().join("cache"), "proj_test");
        fs::create_dir(&repo).unwrap();
        let git = |args: &[&str]| {
            let result = std::process::Command::new("git")
                .args([
                    "-c",
                    "user.name=Board Test",
                    "-c",
                    "user.email=board@example.test",
                ])
                .args(["-c", "commit.gpgsign=false"])
                .args(args)
                .env("GIT_CONFIG_GLOBAL", temp.path().join("git-config"))
                .current_dir(&repo)
                .output()
                .unwrap();
            assert!(
                result.status.success(),
                "{args:?}: {}",
                String::from_utf8_lossy(&result.stderr)
            );
        };
        git(&["init", "-b", "main"]);
        fs::write(repo.join("tracked.txt"), "original").unwrap();
        git(&["add", "tracked.txt"]);
        git(&["commit", "-m", "initial"]);
        git(&[
            "worktree",
            "add",
            "-b",
            "feature",
            worktree.to_str().unwrap(),
        ]);
        fs::write(worktree.join("tracked.txt"), "changed").unwrap();

        let root = normalize_workspace_path(repo.to_str().unwrap());
        refresh_project_git_cache(Some(&cache_path), &root).unwrap();
        let reopened = read_project_git_cache(&cache_path, &root).unwrap();
        assert_eq!(reopened.worktrees.len(), 2);
        assert!(reopened.worktrees.iter().any(|worktree| {
            worktree.git.branch.as_deref() == Some("feature") && worktree.git.changed_files == 1
        }));
        assert!(read_project_git_cache(&cache_path, worktree.to_str().unwrap()).is_none());

        let git_dir = repo.join(".git");
        let moved_git_dir = temp.path().join("repo-git");
        fs::rename(&git_dir, &moved_git_dir).unwrap();
        fs::write(&git_dir, "gitdir: ../unavailable\n").unwrap();
        assert!(refresh_project_git_cache(Some(&cache_path), &root).is_err());
        assert_eq!(read_project_git_cache(&cache_path, &root), Some(reopened));
        fs::remove_file(&git_dir).unwrap();
        fs::rename(&moved_git_dir, &git_dir).unwrap();

        git(&["worktree", "remove", "--force", worktree.to_str().unwrap()]);
        refresh_project_git_cache(Some(&cache_path), &root).unwrap();
        let reconciled = read_project_git_cache(&cache_path, &root).unwrap();
        assert_eq!(reconciled.worktrees.len(), 1);
        assert_eq!(reconciled.worktrees[0].git.branch.as_deref(), Some("main"));

        fs::write(&cache_path, "malformed JSON").unwrap();
        assert!(read_project_git_cache(&cache_path, &root).is_none());
        refresh_project_git_cache(Some(&cache_path), &root).unwrap();
        assert_eq!(read_project_git_cache(&cache_path, &root), Some(reconciled));
    }

    #[test]
    fn normalizes_statuses_with_unique_slugs_and_defaults() {
        let normalized = normalize_workspace_statuses(vec![
            WorkspaceStatusDefinition {
                id: "todo".into(),
                label: "".into(),
                color: "invalid".into(),
                icon: "invalid".into(),
            },
            WorkspaceStatusDefinition {
                id: "".into(),
                label: "QA Review".into(),
                color: "sky".into(),
                icon: "flag".into(),
            },
            WorkspaceStatusDefinition {
                id: "".into(),
                label: "QA Review".into(),
                color: "rose".into(),
                icon: "ban".into(),
            },
        ]);
        assert_eq!(normalized.len(), 3);
        assert_eq!(normalized[0].id, "todo");
        assert_eq!(normalized[0].color, "neutral");
        assert_eq!(normalized[0].icon, "circle");
        assert_eq!(normalized[0].label, "");
        assert_eq!(normalized[1].id, "qa-review");
        assert_eq!(normalized[1].label, "QA Review");
        assert_eq!(normalized[2].id, "qa-review-2");
    }

    #[test]
    fn removing_status_migrates_assigned_workspaces_to_neighbor() {
        let mut file = PersistedWorkspaceBoardFile {
            version: 1,
            config: WorkspaceBoardConfig::default(),
            items: BTreeMap::new(),
        };
        apply_item_patches(
            &mut file,
            vec![
                WorkspaceBoardItemPatch {
                    id: "ws-review".into(),
                    status: Some("in-review".into()),
                    ..Default::default()
                },
                WorkspaceBoardItemPatch {
                    id: "ws-done".into(),
                    status: Some("done".into()),
                    ..Default::default()
                },
            ],
            100,
        );
        // 删除末尾的 done 列，应回退到相邻的 in-review；再删 in-review，两者都应落到剩余末列 in-progress。
        let without_done: Vec<_> = file
            .config
            .statuses
            .iter()
            .filter(|s| s.id != "done")
            .cloned()
            .collect();
        apply_config_patch(
            &mut file,
            WorkspaceBoardConfigPatch {
                statuses: Some(without_done),
                ..Default::default()
            },
        );
        assert_eq!(
            file.items.get("ws-done").and_then(|m| m.status.as_deref()),
            Some("in-review")
        );

        let without_review: Vec<_> = file
            .config
            .statuses
            .iter()
            .filter(|s| s.id != "in-review")
            .cloned()
            .collect();
        apply_config_patch(
            &mut file,
            WorkspaceBoardConfigPatch {
                statuses: Some(without_review),
                ..Default::default()
            },
        );
        assert_eq!(
            file.items
                .get("ws-review")
                .and_then(|m| m.status.as_deref()),
            Some("in-progress")
        );
        assert_eq!(
            file.items.get("ws-done").and_then(|m| m.status.as_deref()),
            Some("in-progress")
        );
    }

    #[test]
    fn clearing_all_fields_prunes_default_item_entry() {
        let mut file = PersistedWorkspaceBoardFile {
            version: 1,
            config: WorkspaceBoardConfig::default(),
            items: BTreeMap::new(),
        };
        apply_item_patches(
            &mut file,
            vec![WorkspaceBoardItemPatch {
                id: "ws-1".into(),
                status: Some("todo".into()),
                pinned: Some(true),
                display_name: Some("  Custom   Name ".into()),
                comment: Some(" Check auth ".into()),
                ..Default::default()
            }],
            200,
        );
        let saved = file.items.get("ws-1").expect("saved entry");
        assert_eq!(saved.display_name.as_deref(), Some("Custom Name"));
        assert_eq!(saved.comment.as_deref(), Some("Check auth"));
        assert!(saved.pinned);

        apply_item_patches(
            &mut file,
            vec![WorkspaceBoardItemPatch {
                id: "ws-1".into(),
                status: Some("in-progress".into()),
                pinned: Some(false),
                display_name: Some("".into()),
                comment: Some("   ".into()),
                ..Default::default()
            }],
            201,
        );
        assert!(!file.items.contains_key("ws-1"));
    }
}
