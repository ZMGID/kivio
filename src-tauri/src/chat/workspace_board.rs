//! 工作区看板（Workspace Board）的唯一持久化与投影负责人。
//!
//! 负责：
//! - 看板状态列定义（名称、色调、图标、顺序）、列宽、排序与显示偏好的规范化与持久化（`{app_data_dir}/workspace_board.json`）；
//! - 单个或批量工作区卡片元数据（所属状态列、置顶、手动顺序、显示别名、备注、归档）的原子更新与删除列回退迁移；
//! - 汇总已登记项目、磁盘 Git 工作树（`git worktree list --porcelain`）与关联项目对话，输出前端直接消费的完整看板快照；
//! - 从看板列或现有工作树一键创建新工作树 / 新对话，并写入目标列状态。

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, Manager, State};
use uuid::Uuid;

use crate::chat::commands::catalog::{create_chat_conversation_configured, ConversationLaunch};
use crate::chat::commands::title::PLACEHOLDER_CONVERSATION_TITLE;
use crate::chat::storage::{self, atomic_write};
use crate::chat::types::{
    AgentRuntimeConfig, ChatProject, ConversationListItem, ConversationWorktree,
};
use crate::dock::git::DiscoveredGitWorktree;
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
        self.config.statuses = normalize_workspace_statuses(std::mem::take(&mut self.config.statuses));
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
    let content = fs::read_to_string(path).map_err(|e| format!("read workspace_board.json: {e}"))?;
    let mut parsed: PersistedWorkspaceBoardFile = serde_json::from_str(&content)
        .map_err(|e| format!("parse workspace_board.json: {e}"))?;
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

fn apply_config_patch(
    file: &mut PersistedWorkspaceBoardFile,
    patch: WorkspaceBoardConfigPatch,
) {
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

fn build_snapshot_sync(app: &AppHandle) -> Result<WorkspaceBoardSnapshot, String> {
    let board_file = {
        let _guard = board_mutation_lock();
        read_board_file(&board_file_path(app)?)?
    };
    let all_projects = storage::get_projects(app)?;
    let conv_index = storage::load_index_or_scan(app)?;

    let active_projects: Vec<(ChatProject, String, String)> = all_projects
        .into_iter()
        .filter_map(|project| {
            let raw = project.root_path.as_deref()?.trim();
            if raw.is_empty() {
                return None;
            }
            let normalized = normalize_workspace_path(raw);
            if normalized.is_empty() {
                return None;
            }
            let raw_owned = raw.to_string();
            Some((project, raw_owned, normalized))
        })
        .collect();

    // 并行探测各项目的 Git worktrees 与状态，避免串行阻塞。
    let git_by_project_id: HashMap<String, Option<Vec<DiscoveredGitWorktree>>> =
        std::thread::scope(|scope| {
            let handles: Vec<_> = active_projects
                .iter()
                .map(|(project, _, normalized_root)| {
                    let project_id = project.id.clone();
                    let root = normalized_root.clone();
                    scope.spawn(move || {
                        (
                            project_id,
                            crate::dock::git::list_repo_worktrees_summary(&root),
                        )
                    })
                })
                .collect();
            handles
                .into_iter()
                .filter_map(|h| h.join().ok())
                .collect()
        });

    let mut by_project_name = HashMap::new();
    let mut project_roots = HashMap::new();
    for (project, raw_root, normalized_root) in &active_projects {
        by_project_name.insert(project.name.as_str(), project.id.as_str());
        project_roots.insert(
            project.id.as_str(),
            (project, raw_root.as_str(), normalized_root.as_str()),
        );
    }

    // 初始化工作区表：主目录 + Git 发现的所有附加 worktree
    let mut workspace_map: HashMap<String, WorkspaceBoardEntry> = HashMap::new();
    let mut workspace_order_keys: Vec<String> = Vec::new();

    for (project, raw_root, normalized_root) in &active_projects {
        let root_id = compose_workspace_id(&project.id, normalized_root);
        let legacy_root_id = (raw_root != normalized_root)
            .then(|| compose_workspace_id(&project.id, raw_root));
        let discovered = git_by_project_id
            .get(&project.id)
            .and_then(|opt| opt.as_ref());

        let root_git = discovered.and_then(|list| {
            list.iter()
                .find(|wt| normalize_workspace_path(&wt.path) == *normalized_root)
                .or_else(|| list.iter().find(|wt| wt.is_primary))
        });

        let root_meta = lookup_item_meta(
            &board_file.items,
            &root_id,
            legacy_root_id.as_deref(),
        );
        workspace_order_keys.push(root_id.clone());
        workspace_map.insert(
            root_id.clone(),
            WorkspaceBoardEntry {
                id: root_id,
                project_id: project.id.clone(),
                project_name: project.name.clone(),
                project_color: project.color.clone(),
                path: normalized_root.clone(),
                is_root: true,
                is_git_repo: discovered.is_some(),
                branch: root_git.and_then(|g| g.branch.clone()),
                head_sha: root_git.and_then(|g| g.head_sha.clone()),
                detached: root_git.is_some_and(|g| g.detached),
                exists_on_disk: Path::new(normalized_root).is_dir(),
                changed_files: root_git.map_or(0, |g| g.changed_files),
                conflicted_files: root_git.map_or(0, |g| g.conflicted_files),
                ahead: root_git.map_or(0, |g| g.ahead),
                behind: root_git.map_or(0, |g| g.behind),
                status: resolve_workspace_status(
                    root_meta.and_then(|m| m.status.as_deref()),
                    &board_file.config.statuses,
                ),
                pinned: root_meta.is_some_and(|m| m.pinned),
                manual_order: root_meta.and_then(|m| m.manual_order),
                display_name: root_meta.and_then(|m| m.display_name.clone()),
                comment: root_meta.and_then(|m| m.comment.clone()),
                archived: root_meta.is_some_and(|m| m.archived),
                last_activity_at: root_meta
                    .map(|m| m.updated_at)
                    .unwrap_or(0)
                    .max(project.updated_at),
                conversations: Vec::new(),
            },
        );

        if let Some(worktrees) = discovered {
            for wt in worktrees {
                let wt_norm = normalize_workspace_path(&wt.path);
                if wt_norm.is_empty() || wt_norm == *normalized_root {
                    continue;
                }
                let wt_id = compose_workspace_id(&project.id, &wt_norm);
                if workspace_map.contains_key(&wt_id) {
                    continue;
                }
                let legacy_wt_id = (wt.path != wt_norm)
                    .then(|| compose_workspace_id(&project.id, &wt.path));
                let meta = lookup_item_meta(
                    &board_file.items,
                    &wt_id,
                    legacy_wt_id.as_deref(),
                );
                // 已被 Git 标记 prunable 且磁盘目录已删除、也没有关联对话的工作树后面若无对话则跳过。
                if wt.prunable && !wt.exists_on_disk && meta.is_none() {
                    continue;
                }
                workspace_order_keys.push(wt_id.clone());
                workspace_map.insert(
                    wt_id.clone(),
                    WorkspaceBoardEntry {
                        id: wt_id,
                        project_id: project.id.clone(),
                        project_name: project.name.clone(),
                        project_color: project.color.clone(),
                        path: wt_norm,
                        is_root: false,
                        is_git_repo: true,
                        branch: wt.branch.clone(),
                        head_sha: wt.head_sha.clone(),
                        detached: wt.detached,
                        exists_on_disk: wt.exists_on_disk,
                        changed_files: wt.changed_files,
                        conflicted_files: wt.conflicted_files,
                        ahead: wt.ahead,
                        behind: wt.behind,
                        status: resolve_workspace_status(
                            meta.and_then(|m| m.status.as_deref()),
                            &board_file.config.statuses,
                        ),
                        pinned: meta.is_some_and(|m| m.pinned),
                        manual_order: meta.and_then(|m| m.manual_order),
                        display_name: meta.and_then(|m| m.display_name.clone()),
                        comment: meta.and_then(|m| m.comment.clone()),
                        archived: meta.is_some_and(|m| m.archived),
                        last_activity_at: meta.map_or(0, |m| m.updated_at),
                        conversations: Vec::new(),
                    },
                );
            }
        }
    }

    // 归入各工作区的对话（同时补齐已被移除 git worktree 但仍有历史对话的工作区）
    for conv in &conv_index.conversations {
        if conv.archived || conv.set_id.is_some() || conv.bot_id.is_some() {
            continue;
        }
        let resolved_project_id = conv
            .project_id
            .as_deref()
            .or_else(|| {
                conv.folder
                    .as_deref()
                    .map(str::trim)
                    .and_then(|folder| by_project_name.get(folder).copied())
            });
        let Some(project_id) = resolved_project_id else {
            continue;
        };
        let Some((project, _, normalized_root)) = project_roots.get(project_id).copied() else {
            continue;
        };

        let target_id = match conv.worktree.as_ref() {
            Some(wt) if !wt.path.trim().is_empty() => {
                let wt_norm = normalize_workspace_path(&wt.path);
                if wt_norm.is_empty() || wt_norm == normalized_root {
                    compose_workspace_id(&project.id, normalized_root)
                } else {
                    let wt_id = compose_workspace_id(&project.id, &wt_norm);
                    if !workspace_map.contains_key(&wt_id) {
                        let raw_trimmed = wt.path.trim();
                        let legacy_id = (raw_trimmed != wt_norm)
                            .then(|| compose_workspace_id(&project.id, raw_trimmed));
                        let meta = lookup_item_meta(
                            &board_file.items,
                            &wt_id,
                            legacy_id.as_deref(),
                        );
                        workspace_order_keys.push(wt_id.clone());
                        workspace_map.insert(
                            wt_id.clone(),
                            WorkspaceBoardEntry {
                                id: wt_id.clone(),
                                project_id: project.id.clone(),
                                project_name: project.name.clone(),
                                project_color: project.color.clone(),
                                path: wt_norm.clone(),
                                is_root: false,
                                is_git_repo: true,
                                branch: (!wt.branch.trim().is_empty())
                                    .then(|| wt.branch.trim().to_string()),
                                head_sha: None,
                                detached: false,
                                exists_on_disk: Path::new(&wt_norm).is_dir(),
                                changed_files: 0,
                                conflicted_files: 0,
                                ahead: 0,
                                behind: 0,
                                status: resolve_workspace_status(
                                    meta.and_then(|m| m.status.as_deref()),
                                    &board_file.config.statuses,
                                ),
                                pinned: meta.is_some_and(|m| m.pinned),
                                manual_order: meta.and_then(|m| m.manual_order),
                                display_name: meta.and_then(|m| m.display_name.clone()),
                                comment: meta.and_then(|m| m.comment.clone()),
                                archived: meta.is_some_and(|m| m.archived),
                                last_activity_at: meta.map_or(0, |m| m.updated_at),
                                conversations: Vec::new(),
                            },
                        );
                    }
                    wt_id
                }
            }
            _ => compose_workspace_id(&project.id, normalized_root),
        };

        if let Some(entry) = workspace_map.get_mut(&target_id) {
            entry.last_activity_at = entry.last_activity_at.max(conv.updated_at);
            entry.conversations.push(WorkspaceBoardConversation::from(conv));
        }
    }

    let mut workspaces: Vec<WorkspaceBoardEntry> = workspace_order_keys
        .into_iter()
        .filter_map(|key| workspace_map.remove(&key))
        .collect();

    for ws in &mut workspaces {
        ws.conversations
            .sort_by(|a, b| b.updated_at.cmp(&a.updated_at).then_with(|| a.id.cmp(&b.id)));
        if let Some(latest_conv) = ws.conversations.first() {
            ws.last_activity_at = ws.last_activity_at.max(latest_conv.updated_at);
        }
    }

    workspaces.sort_by(|a, b| {
        b.last_activity_at
            .cmp(&a.last_activity_at)
            .then_with(|| a.project_name.cmp(&b.project_name))
            .then_with(|| b.is_root.cmp(&a.is_root))
            .then_with(|| a.path.cmp(&b.path))
    });

    let projects = active_projects.into_iter().map(|(p, _, _)| p).collect();
    Ok(WorkspaceBoardSnapshot {
        config: board_file.config,
        projects,
        workspaces,
    })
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
}

#[tauri::command]
pub async fn workspace_board_snapshot(app: AppHandle) -> Result<WorkspaceBoardSnapshot, String> {
    tauri::async_runtime::spawn_blocking(move || build_snapshot_sync(&app))
        .await
        .map_err(|e| format!("workspace_board_snapshot join: {e}"))?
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
                    crate::dock::git::list_repo_worktrees_summary(&norm_for_git)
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
        tauri::async_runtime::spawn_blocking(move || {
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
        .map_err(|e| format!("save created workspace meta join: {e}"))??;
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
        .await?;
        Some(created.id)
    } else {
        None
    };

    let _ = app.emit(WORKSPACE_BOARD_CHANGED_EVENT, ());
    Ok(CreateBoardWorkspaceResult {
        workspace_id,
        path: target_path,
        branch: target_branch,
        conversation_id,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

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
            file.items.get("ws-review").and_then(|m| m.status.as_deref()),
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
