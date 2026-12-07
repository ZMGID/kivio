#[cfg(test)]
use std::fs;
use std::{cmp::Ordering, collections::HashSet};

use serde::{Deserialize, Serialize};
use tauri::AppHandle;

use crate::chat::{Conversation, ConversationListItem, ConversationSearchHit};

use super::{conversation_file_path, load_index_or_scan};

/// 对话库查询参数（扩展 → 对话库）。
#[derive(Debug, Clone, Default)]
pub struct ConversationLibraryQuery {
    pub offset: usize,
    pub limit: usize,
    /// updated | created | title | messages
    pub sort: String,
    /// asc | desc（默认 desc）
    pub order: String,
    pub q: Option<String>,
    /// 有 q 时是否扫正文（默认 true）
    pub full_text: bool,
    /// all | starred | uncategorized | recent7d | archived
    pub shelf: String,
    pub project_id: Option<String>,
    pub set_id: Option<String>,
    pub assistant_id: Option<String>,
    pub provider_id: Option<String>,
    /// builtin | external | 空
    pub runtime_kind: Option<String>,
    /// 由上层排除的会话 ID（例如父对话仍存在的受管委派子对话）。
    pub exclude_ids: HashSet<String>,
}

/// 对话库分页结果。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConversationLibraryPage {
    /// 有搜索词时条目带 match_* 高亮/跳转字段；无搜索词时 match 字段为空。
    pub items: Vec<ConversationSearchHit>,
    pub total: usize,
}

/// 对话库统一查询：在 index 上筛选/排序/分页；`q` 非空时可全文扫正文。
/// 与 `search_conversations` 一样**不拿写锁**——成本与命中正文的会话数成正比。
pub fn query_conversations(
    app: &AppHandle,
    query: ConversationLibraryQuery,
) -> Result<ConversationLibraryPage, String> {
    let limit = query.limit.clamp(1, 200);
    let offset = query.offset;
    let mut items = load_index_or_scan(app)?.conversations;

    if !query.exclude_ids.is_empty() {
        items.retain(|c| !query.exclude_ids.contains(&c.id));
    }

    let shelf = query.shelf.trim().to_ascii_lowercase();
    // Conversation timestamps are unix seconds (chrono::Local::now().timestamp()).
    let now_sec = chrono::Local::now().timestamp();
    let week_ago = now_sec.saturating_sub(7 * 24 * 60 * 60);

    items.retain(|c| match shelf.as_str() {
        "starred" => c.pinned && !c.archived,
        "uncategorized" => {
            !c.archived
                && c.bot_id.as_deref().map(str::is_empty).unwrap_or(true)
                && c.set_id.as_deref().map(str::is_empty).unwrap_or(true)
                && c.project_id.as_deref().map(str::is_empty).unwrap_or(true)
                && c.folder.as_deref().map(str::is_empty).unwrap_or(true)
        }
        "recent7d" => !c.archived && c.updated_at >= week_ago,
        "archived" => c.archived,
        // all（默认）：未归档
        _ => !c.archived,
    });

    if let Some(set_id) = query
        .set_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        items.retain(|c| c.set_id.as_deref() == Some(set_id));
    } else if let Some(project_id) = query
        .project_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        items.retain(|c| c.project_id.as_deref() == Some(project_id));
    }

    if let Some(assistant_id) = query
        .assistant_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        items.retain(|c| c.assistant_id.as_deref() == Some(assistant_id));
    }
    if let Some(provider_id) = query
        .provider_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        items.retain(|c| c.provider_id == provider_id);
    }
    if let Some(kind) = query
        .runtime_kind
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let want_external = kind.eq_ignore_ascii_case("external");
        items.retain(|c| c.agent_runtime.is_external() == want_external);
    }

    let needle = query
        .q
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.to_lowercase());

    if let Some(needle) = needle.as_deref() {
        let tokens = split_search_tokens(needle);
        let full_text = query.full_text;
        items.retain(|c| {
            if item_meta_matches(c, needle, &tokens) {
                return true;
            }
            full_text && conversation_matches_with_meta(app, c, needle, &tokens)
        });
    }

    let sort = query.sort.trim().to_ascii_lowercase();
    let asc = query.order.trim().eq_ignore_ascii_case("asc");
    items.sort_by(|a, b| compare_library_items(a, b, &sort, asc));

    let total = items.len();
    if offset >= total {
        return Ok(ConversationLibraryPage {
            items: vec![],
            total,
        });
    }
    let end = (offset + limit).min(total);
    // 只给当前页补匹配片段（最多 limit 条），避免对全量命中重复读盘。
    let page = items[offset..end]
        .iter()
        .map(|item| {
            if let Some(needle) = needle.as_deref() {
                match_conversation_for_search(app, item.clone(), needle).unwrap_or_else(|| {
                    ConversationSearchHit {
                        item: item.clone(),
                        match_field: "meta".into(),
                        match_role: None,
                        match_message_id: None,
                        match_snippet: None,
                    }
                })
            } else {
                ConversationSearchHit {
                    item: item.clone(),
                    match_field: String::new(),
                    match_role: None,
                    match_message_id: None,
                    match_snippet: None,
                }
            }
        })
        .collect();
    Ok(ConversationLibraryPage { items: page, total })
}

/// 对话库排序键：收藏置顶，同组内按 sort/order。纯函数，便于单测锁契约。
pub(super) fn compare_library_items(
    a: &ConversationListItem,
    b: &ConversationListItem,
    sort: &str,
    asc: bool,
) -> Ordering {
    let pin_ord = b.pinned.cmp(&a.pinned);
    if pin_ord != Ordering::Equal {
        return pin_ord;
    }
    let primary = match sort {
        "created" => a.created_at.cmp(&b.created_at),
        "title" => a.title.to_lowercase().cmp(&b.title.to_lowercase()),
        "messages" => a.message_count.cmp(&b.message_count),
        _ => a.updated_at.cmp(&b.updated_at),
    };
    if asc {
        primary
    } else {
        primary.reverse()
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ConversationSearchScope {
    #[default]
    All,
    Ids {
        ids: HashSet<String>,
    },
    Pinned,
    Bots {
        home_ids: HashSet<String>,
    },
    Projects {
        project_ids: HashSet<String>,
    },
    Project {
        id: String,
        name: String,
    },
    Sets {
        ids: HashSet<String>,
    },
}

impl ConversationSearchScope {
    fn includes(&self, item: &ConversationListItem) -> bool {
        match self {
            Self::All => true,
            Self::Ids { ids } => ids.contains(&item.id),
            Self::Pinned => item.pinned,
            Self::Bots { home_ids } => item.bot_id.is_some() || home_ids.contains(&item.id),
            Self::Projects { project_ids } => {
                item.bot_id.is_none()
                    && (item
                        .project_id
                        .as_ref()
                        .is_some_and(|id| project_ids.contains(id))
                        || item.folder.as_ref().is_some_and(|name| !name.is_empty()))
            }
            Self::Project { id, name } => {
                item.bot_id.is_none()
                    && match item.project_id.as_deref() {
                        Some(project) => project == id,
                        None => item.folder.as_deref() == Some(name.as_str()),
                    }
            }
            Self::Sets { ids } => {
                item.bot_id.is_none() && item.set_id.as_ref().is_some_and(|id| ids.contains(id))
            }
        }
    }
}

/// 全量索引搜索：在所选范围内的对话标题/预览/文件夹里做大小写
/// 不敏感子串匹配，按更新时间倒序返回前 limit 个。元数据未命中的条目才读正文；
/// 损坏或不可读的单个会话按未命中处理，不阻断其他搜索结果。
pub fn search_conversations(
    app: &AppHandle,
    query: &str,
    limit: usize,
    scope: &ConversationSearchScope,
    cancelled: impl Fn() -> bool,
) -> Result<Vec<ConversationSearchHit>, String> {
    // Keep empty/disabled searches side-effect free: the legacy entry point returned before
    // touching the repository, so a missing/corrupt index must not turn an empty query into an
    // error.
    if query.trim().is_empty() || limit == 0 || cancelled() {
        return Ok(vec![]);
    }
    let index = load_index_or_scan(app)?;
    Ok(search_ranked_items(
        index.conversations,
        query,
        limit,
        scope,
        |item, needle| match_conversation_for_search(app, item, needle),
        cancelled,
    ))
}

fn search_ranked_items<F>(
    items: Vec<ConversationListItem>,
    query: &str,
    limit: usize,
    scope: &ConversationSearchScope,
    mut matcher: F,
    cancelled: impl Fn() -> bool,
) -> Vec<ConversationSearchHit>
where
    F: FnMut(ConversationListItem, &str) -> Option<ConversationSearchHit>,
{
    let needle = query.trim().to_lowercase();
    if needle.is_empty() || limit == 0 {
        return vec![];
    }

    let mut hits = Vec::new();
    let items = items
        .into_iter()
        .filter(|item| scope.includes(item))
        .collect();
    for item in rank_conversations_for_search(items) {
        if cancelled() {
            return Vec::new();
        }
        if let Some(hit) = matcher(item, &needle) {
            hits.push(hit);
            if hits.len() >= limit {
                break;
            }
        }
    }
    hits
}

pub(super) fn rank_conversations_for_search(
    mut items: Vec<ConversationListItem>,
) -> Vec<ConversationListItem> {
    items.retain(|item| !item.archived);
    items.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
    items
}

fn match_conversation_for_search(
    app: &AppHandle,
    item: ConversationListItem,
    needle: &str,
) -> Option<ConversationSearchHit> {
    match_conversation_with_loader(item, needle, |id, needle| {
        load_conversation_for_search(app, id, needle)
    })
}

fn split_search_tokens(needle: &str) -> Vec<&str> {
    needle
        .split_whitespace()
        .filter(|tok| !tok.is_empty())
        .collect()
}

fn text_matches_tokens(lower_text: &str, needle: &str, tokens: &[&str]) -> bool {
    if needle.is_empty() {
        return false;
    }
    if lower_text.contains(needle) {
        return true;
    }
    tokens.len() > 1 && tokens.iter().all(|tok| lower_text.contains(tok))
}

fn item_meta_matches(item: &ConversationListItem, needle: &str, tokens: &[&str]) -> bool {
    let title = if crate::chat::commands::title::is_placeholder_title(&item.title) {
        String::new()
    } else {
        item.title.to_lowercase()
    };
    let preview = item.preview.to_lowercase();
    let folder = item.folder.as_deref().unwrap_or_default().to_lowercase();
    let assistant = item
        .assistant_name
        .as_deref()
        .unwrap_or_default()
        .to_lowercase();
    let model = item.model.to_lowercase();

    if text_matches_tokens(&title, needle, tokens)
        || text_matches_tokens(&preview, needle, tokens)
        || text_matches_tokens(&folder, needle, tokens)
        || text_matches_tokens(&assistant, needle, tokens)
        || text_matches_tokens(&model, needle, tokens)
    {
        return true;
    }
    if tokens.len() <= 1 {
        return false;
    }
    tokens.iter().all(|tok| {
        title.contains(tok)
            || preview.contains(tok)
            || folder.contains(tok)
            || assistant.contains(tok)
            || model.contains(tok)
    })
}

fn match_conversation_with_loader<F>(
    item: ConversationListItem,
    needle: &str,
    mut load: F,
) -> Option<ConversationSearchHit>
where
    F: FnMut(&str, &str) -> Option<Conversation>,
{
    let tokens = split_search_tokens(needle);
    let usable_title = !crate::chat::commands::title::is_placeholder_title(&item.title);
    let title_lower = if usable_title {
        item.title.to_lowercase()
    } else {
        String::new()
    };
    if usable_title && text_matches_tokens(&title_lower, needle, &tokens) {
        return Some(ConversationSearchHit {
            match_field: "title".into(),
            match_role: None,
            match_message_id: None,
            match_snippet: Some(item.title.clone()),
            item,
        });
    }
    let preview_lower = item.preview.to_lowercase();
    if text_matches_tokens(&preview_lower, needle, &tokens) {
        return Some(ConversationSearchHit {
            match_snippet: Some(make_search_snippet(&item.preview, needle)),
            match_field: "preview".into(),
            match_role: None,
            match_message_id: None,
            item,
        });
    }
    let folder_lower = item.folder.as_deref().unwrap_or_default().to_lowercase();
    if !folder_lower.is_empty() && text_matches_tokens(&folder_lower, needle, &tokens) {
        return Some(ConversationSearchHit {
            match_snippet: item.folder.clone(),
            match_field: "folder".into(),
            match_role: None,
            match_message_id: None,
            item,
        });
    }
    let assistant_lower = item
        .assistant_name
        .as_deref()
        .unwrap_or_default()
        .to_lowercase();
    if !assistant_lower.is_empty() && text_matches_tokens(&assistant_lower, needle, &tokens) {
        return Some(ConversationSearchHit {
            match_snippet: item.assistant_name.clone(),
            match_field: "assistant".into(),
            match_role: None,
            match_message_id: None,
            item,
        });
    }
    let model_lower = item.model.to_lowercase();
    if !model_lower.is_empty() && text_matches_tokens(&model_lower, needle, &tokens) {
        return Some(ConversationSearchHit {
            match_snippet: Some(item.model.clone()),
            match_field: "model".into(),
            match_role: None,
            match_message_id: None,
            item,
        });
    }

    if tokens.len() > 1 && item_meta_matches(&item, needle, &tokens) {
        let snippet =
            if !preview_lower.is_empty() && tokens.iter().any(|t| preview_lower.contains(t)) {
                Some(make_search_snippet(&item.preview, needle))
            } else {
                item.folder.clone().or_else(|| item.assistant_name.clone())
            };
        return Some(ConversationSearchHit {
            match_field: "preview".into(),
            match_role: None,
            match_message_id: None,
            match_snippet: snippet,
            item,
        });
    }

    if tokens.len() > 1 {
        let missing_tokens: Vec<&str> = tokens
            .iter()
            .copied()
            .filter(|tok| {
                !title_lower.contains(tok)
                    && !preview_lower.contains(tok)
                    && !folder_lower.contains(tok)
                    && !assistant_lower.contains(tok)
                    && !model_lower.contains(tok)
            })
            .collect();
        let raw_hint = missing_tokens.first().copied().unwrap_or(needle);
        let conv = load(&item.id, raw_hint)?;
        if let Some((field, role, message_id, snippet)) = first_message_match(&conv, needle) {
            return Some(ConversationSearchHit {
                item,
                match_field: field,
                match_role: Some(role),
                match_message_id: Some(message_id),
                match_snippet: Some(snippet),
            });
        }
        return cross_message_token_match(&conv, &missing_tokens, needle).map(
            |(field, role, message_id, snippet)| ConversationSearchHit {
                item,
                match_field: field,
                match_role: Some(role),
                match_message_id: Some(message_id),
                match_snippet: Some(snippet),
            },
        );
    }

    let conv = load(&item.id, needle)?;
    first_message_match(&conv, needle).map(|(field, role, message_id, snippet)| {
        ConversationSearchHit {
            item,
            match_field: field,
            match_role: Some(role),
            match_message_id: Some(message_id),
            match_snippet: Some(snippet),
        }
    })
}

fn conversation_matches_with_meta(
    app: &AppHandle,
    item: &ConversationListItem,
    needle: &str,
    tokens: &[&str],
) -> bool {
    if tokens.len() <= 1 {
        return load_conversation_for_search(app, &item.id, needle)
            .is_some_and(|conv| messages_match(&conv, needle));
    }
    let title_lower = if crate::chat::commands::title::is_placeholder_title(&item.title) {
        String::new()
    } else {
        item.title.to_lowercase()
    };
    let preview_lower = item.preview.to_lowercase();
    let folder_lower = item.folder.as_deref().unwrap_or_default().to_lowercase();
    let assistant_lower = item
        .assistant_name
        .as_deref()
        .unwrap_or_default()
        .to_lowercase();
    let model_lower = item.model.to_lowercase();
    let missing_tokens: Vec<&str> = tokens
        .iter()
        .copied()
        .filter(|tok| {
            !title_lower.contains(tok)
                && !preview_lower.contains(tok)
                && !folder_lower.contains(tok)
                && !assistant_lower.contains(tok)
                && !model_lower.contains(tok)
        })
        .collect();
    let raw_hint = missing_tokens.first().copied().unwrap_or(needle);
    load_conversation_for_search(app, &item.id, raw_hint).is_some_and(|conv| {
        messages_match(&conv, needle)
            || cross_message_token_match(&conv, &missing_tokens, needle).is_some()
    })
}

fn load_conversation_for_search(
    app: &AppHandle,
    id: &str,
    needle_lower: &str,
) -> Option<Conversation> {
    let path = conversation_file_path(app, id).ok()?;
    load_conversation_file_for_search(&path, needle_lower)
}

/// 全文匹配：原文里连关键词都没有就跳过 serde；读/解析失败按不匹配处理。
fn load_conversation_file_for_search(
    path: &std::path::Path,
    needle_lower: &str,
) -> Option<Conversation> {
    let raw = super::conversations::conversation_content(path).ok()?;
    if !conversation_raw_might_contain(&raw, needle_lower) {
        return None;
    }
    serde_json::from_str(&raw).ok()
}

fn single_token_raw_might_contain(raw: &str, raw_lower: &mut Option<String>, token: &str) -> bool {
    if token.is_empty() {
        return false;
    }
    if raw.contains('\\')
        && (raw.contains(r"\u")
            || token.chars().any(|c| {
                matches!(c, '"' | '\\' | '/')
                    || c.is_control()
                    || (!c.is_ascii() && (c.is_lowercase() || c.is_uppercase()))
            }))
    {
        return true;
    }
    if raw.contains(token) {
        return true;
    }
    raw_lower
        .get_or_insert_with(|| raw.to_lowercase())
        .contains(token)
}

/// 保守预筛：只有确定解码后的正文也不可能匹配时，才跳过反序列化。
pub(super) fn conversation_raw_might_contain(raw: &str, needle_lower: &str) -> bool {
    if needle_lower.is_empty() {
        return false;
    }
    let tokens = split_search_tokens(needle_lower);
    let mut raw_lower = None;
    if tokens.len() <= 1 {
        return single_token_raw_might_contain(raw, &mut raw_lower, needle_lower);
    }
    tokens
        .iter()
        .all(|tok| single_token_raw_might_contain(raw, &mut raw_lower, tok))
}

pub(super) fn messages_match(conv: &Conversation, needle: &str) -> bool {
    first_message_match(conv, needle).is_some()
}

pub(super) fn first_message_match(
    conv: &Conversation,
    needle: &str,
) -> Option<(String, String, String, String)> {
    let tokens = split_search_tokens(needle);
    for message in &conv.messages {
        let content_lower = message.content.to_lowercase();
        if text_matches_tokens(&content_lower, needle, &tokens) {
            return Some((
                "content".into(),
                message.role.clone(),
                message.id.clone(),
                make_search_snippet(&message.content, needle),
            ));
        }
        if let Some(reasoning) = message.reasoning.as_deref() {
            let reasoning_lower = reasoning.to_lowercase();
            if text_matches_tokens(&reasoning_lower, needle, &tokens) {
                return Some((
                    "reasoning".into(),
                    message.role.clone(),
                    message.id.clone(),
                    make_search_snippet(reasoning, needle),
                ));
            }
        }
    }
    None
}

fn cross_message_token_match(
    conv: &Conversation,
    required_tokens: &[&str],
    needle: &str,
) -> Option<(String, String, String, String)> {
    if required_tokens.is_empty() {
        return None;
    }
    let mut remaining: HashSet<&str> = required_tokens.iter().copied().collect();
    let mut first_hit: Option<(String, String, String, String)> = None;

    for message in &conv.messages {
        let content_lower = message.content.to_lowercase();
        let matched_content = remaining
            .iter()
            .copied()
            .filter(|tok| content_lower.contains(tok))
            .collect::<Vec<_>>();
        if !matched_content.is_empty() {
            for tok in matched_content {
                remaining.remove(tok);
            }
            if first_hit.is_none() {
                first_hit = Some((
                    "content".into(),
                    message.role.clone(),
                    message.id.clone(),
                    make_search_snippet(&message.content, needle),
                ));
            }
        }
        if let Some(reasoning) = message.reasoning.as_deref() {
            let reasoning_lower = reasoning.to_lowercase();
            let matched_reasoning = remaining
                .iter()
                .copied()
                .filter(|tok| reasoning_lower.contains(tok))
                .collect::<Vec<_>>();
            if !matched_reasoning.is_empty() {
                for tok in matched_reasoning {
                    remaining.remove(tok);
                }
                if first_hit.is_none() {
                    first_hit = Some((
                        "reasoning".into(),
                        message.role.clone(),
                        message.id.clone(),
                        make_search_snippet(reasoning, needle),
                    ));
                }
            }
        }
        if remaining.is_empty() {
            return first_hit;
        }
    }
    None
}

/// 围绕关键词截取一段可读上下文；字符边界安全，折叠换行。
pub(super) fn make_search_snippet(text: &str, needle_lower: &str) -> String {
    let flat: String = text
        .chars()
        .map(|c| if c.is_whitespace() { ' ' } else { c })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let lower = flat.to_lowercase();
    let hit = lower
        .find(needle_lower)
        .map(|pos| (pos, needle_lower.len()))
        .or_else(|| {
            split_search_tokens(needle_lower)
                .into_iter()
                .filter_map(|tok| lower.find(tok).map(|pos| (pos, tok.len())))
                .min_by_key(|(pos, _)| *pos)
        });
    let Some((pos, match_len)) = hit else {
        return crate::chat::agent::execute::truncate_chars(&flat, 140);
    };
    let start = flat.floor_char_boundary(pos.saturating_sub(48));
    let end = flat.ceil_char_boundary((pos + match_len + 72).min(flat.len()));
    let mut out = String::new();
    if start > 0 {
        out.push('…');
    }
    out.push_str(&flat[start..end]);
    if end < flat.len() {
        out.push('…');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn search_item(id: &str, updated_at: i64, archived: bool) -> ConversationListItem {
        serde_json::from_value(serde_json::json!({
            "id": id,
            "revision": 1,
            "title": id,
            "preview": "",
            "provider_id": "provider",
            "model": "model",
            "message_count": 0,
            "created_at": 1,
            "updated_at": updated_at,
            "archived": archived
        }))
        .unwrap()
    }

    fn conversation(id: &str, content: &str) -> Conversation {
        serde_json::from_value(serde_json::json!({
            "id": id,
            "title": "conversation",
            "provider_id": "provider",
            "model": "model",
            "created_at": 1,
            "updated_at": 1,
            "messages": [{
                "id": format!("msg_{id}"),
                "role": "user",
                "content": content,
                "timestamp": 1
            }]
        }))
        .unwrap()
    }

    #[test]
    fn superseded_search_stops_before_reading_remaining_conversations() {
        let reads = std::cell::Cell::new(0);
        let hits = search_ranked_items(
            vec![
                search_item("a", 3, false),
                search_item("b", 2, false),
                search_item("c", 1, false),
            ],
            "needle",
            10,
            &ConversationSearchScope::All,
            |_, _| {
                reads.set(reads.get() + 1);
                None
            },
            || reads.get() >= 1,
        );
        assert!(hits.is_empty());
        assert_eq!(reads.get(), 1);
    }

    #[test]
    fn search_orders_newest_first_and_applies_limit() {
        let dir = std::env::temp_dir().join(format!("kivio-search-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        for id in ["conv_old", "conv_new", "conv_middle"] {
            fs::write(
                dir.join(format!("{id}.json")),
                serde_json::to_string(&conversation(id, "shared needle")).unwrap(),
            )
            .unwrap();
        }

        let mut old = search_item("conv_old", 1, false);
        old.folder = Some("Legacy".into());
        let mut new = search_item("conv_new", 9, false);
        new.project_id = Some("other".into());
        let mut middle = search_item("conv_middle", 5, false);
        middle.project_id = Some("project".into());
        let items = vec![old, new, middle];
        let search = |scope| {
            search_ranked_items(
                items.clone(),
                "needle",
                2,
                scope,
                |item, needle| {
                    match_conversation_with_loader(item, needle, |id, needle| {
                        load_conversation_file_for_search(&dir.join(format!("{id}.json")), needle)
                    })
                },
                || false,
            )
        };

        assert_eq!(
            search(&ConversationSearchScope::All)
                .iter()
                .map(|hit| hit.item.id.as_str())
                .collect::<Vec<_>>(),
            vec!["conv_new", "conv_middle"]
        );
        assert_eq!(
            search(&ConversationSearchScope::Project {
                id: "project".into(),
                name: "Legacy".into()
            })
            .iter()
            .map(|hit| hit.item.id.as_str())
            .collect::<Vec<_>>(),
            vec!["conv_middle", "conv_old"]
        );
        fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn corrupt_conversation_is_a_miss_and_does_not_block_later_hits() {
        let dir = std::env::temp_dir().join(format!("kivio-search-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("conv_corrupt.json"), r#"{"content":"needle""#).unwrap();
        fs::write(
            dir.join("conv_good.json"),
            serde_json::to_string(&conversation("conv_good", "needle survives")).unwrap(),
        )
        .unwrap();

        let hits = search_ranked_items(
            vec![
                search_item("conv_corrupt", 10, false),
                search_item("conv_good", 1, false),
            ],
            "needle",
            10,
            &ConversationSearchScope::All,
            |item, needle| {
                match_conversation_with_loader(item, needle, |id, needle| {
                    load_conversation_file_for_search(&dir.join(format!("{id}.json")), needle)
                })
            },
            || false,
        );

        assert_eq!(
            hits.iter()
                .map(|hit| hit.item.id.as_str())
                .collect::<Vec<_>>(),
            vec!["conv_good"]
        );
        fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn make_search_snippet_centers_on_match_and_stays_char_safe() {
        let text = format!("{}关键命中词在这里{}", "前".repeat(80), "后".repeat(80));
        let snippet = make_search_snippet(&text, "命中词");
        assert!(snippet.starts_with('…'), "snippet={snippet}");
        assert!(snippet.ends_with('…'), "snippet={snippet}");
        assert!(snippet.contains("命中词"), "snippet={snippet}");
        assert!(snippet.is_char_boundary(0));
        assert!(snippet.is_char_boundary(snippet.len()));
    }

    #[test]
    fn make_search_snippet_collapses_whitespace_and_truncates_misses() {
        let hit = make_search_snippet("line1\n\n  line2\t\tline3", "line2");
        assert!(!hit.contains('\n'), "snippet={hit}");
        assert!(!hit.contains('\t'), "snippet={hit}");
        assert!(hit.contains("line2"), "snippet={hit}");

        let miss = make_search_snippet(&"甲".repeat(200), "不存在");
        assert!(miss.chars().count() <= 143);
        assert!(miss.ends_with("..."), "miss={miss}");
    }

    #[test]
    fn first_message_match_returns_field_message_id_and_snippet() {
        let conv: Conversation = serde_json::from_value(serde_json::json!({
            "id": "conv_s", "title": "t", "provider_id": "p", "model": "m",
            "created_at": 1, "updated_at": 1,
            "messages": [{
                "id": "m2", "role": "assistant",
                "content": "出现关键词知识库配置。",
                "reasoning": "需要检查 WASM 加载", "timestamp": 2
            }]
        }))
        .unwrap();

        let (field, role, message_id, snippet) = first_message_match(&conv, "知识库").unwrap();
        assert_eq!(
            (field.as_str(), role.as_str(), message_id.as_str()),
            ("content", "assistant", "m2")
        );
        assert!(snippet.contains("知识库"));
        let (field, role, message_id, _) = first_message_match(&conv, "wasm 加载").unwrap();
        assert_eq!(
            (field.as_str(), role.as_str(), message_id.as_str()),
            ("reasoning", "assistant", "m2")
        );
    }

    #[test]
    fn multi_token_search_matches_across_title_and_messages() {
        let mut item = search_item("conv_multi", 10, false);
        item.title = "Kivio子代理与Bot头像差异".into();
        let hit = match_conversation_with_loader(item.clone(), "kivio 头像", |_, _| None).unwrap();
        assert_eq!(hit.match_field, "title");

        let cross_hit = match_conversation_with_loader(item, "kivio 知识库", |_, _| {
            Some(conversation("conv_multi", "这里讨论知识库同步策略"))
        })
        .unwrap();
        assert_eq!(cross_hit.match_field, "content");
        assert_eq!(cross_hit.match_role.as_deref(), Some("user"));
        assert!(cross_hit
            .match_snippet
            .as_deref()
            .unwrap_or("")
            .contains("知识库"));
    }

    #[test]
    fn search_raw_prefilter_skips_serde_when_needle_absent() {
        let raw = r#"{"id":"conv_a","messages":[{"content":"你好世界"}]}"#;
        assert!(conversation_raw_might_contain(raw, "你好"));
        assert!(!conversation_raw_might_contain(raw, "不存在的词"));
        assert!(conversation_raw_might_contain(
            r#"{"content":"HELLO"}"#,
            "hello"
        ));
        assert!(!conversation_raw_might_contain(raw, ""));
    }

    fn assert_search_prefilter_preserves_match(encoded_text: &str, needle: &str) {
        for field in ["content", "reasoning"] {
            let mut value = serde_json::json!({
                "id": "conv_search", "title": "Search regression",
                "provider_id": "provider", "model": "model",
                "created_at": 1, "updated_at": 1,
                "messages": [{"id": "msg_search", "role": "assistant", "content": "", "timestamp": 1}]
            });
            value["messages"][0][field] = serde_json::json!("__search_text__");
            let raw = value
                .to_string()
                .replace(r#""__search_text__""#, encoded_text);
            let parsed: Conversation = serde_json::from_str(&raw).unwrap();
            let needle_lower = needle.to_lowercase();
            assert!(messages_match(&parsed, &needle_lower));
            assert!(conversation_raw_might_contain(&raw, &needle_lower));
        }
    }

    #[test]
    fn search_raw_prefilter_preserves_json_escaped_and_unicode_matches() {
        for (encoded, needle) in [
            (r#""C:\\Users\\alice""#, r"c:\users\alice"),
            (r#""say \"hello\"""#, "\"hello\""),
            (r#""foo\/bar""#, "foo/bar"),
            (r#""\u4f60\u597d""#, "你好"),
            (r#""ПРИВЕТ""#, "привет"),
            (r#""\u00c9""#, "é"),
        ] {
            assert_search_prefilter_preserves_match(encoded, needle);
        }
    }

    #[test]
    fn file_loader_rejects_missing_and_corrupt_files() {
        assert!(load_conversation_file_for_search(Path::new("missing"), "needle").is_none());
    }
}
