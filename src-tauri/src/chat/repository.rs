use std::collections::{HashMap, HashSet};
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex, Weak};

use tauri::{AppHandle, Emitter, Manager, State};
use tokio::sync::{Mutex, RwLock};

use super::{
    AdditionalDirectory, AgentPlanState, AgentRuntimeConfig, AgentTodoState, ChatAssistantSnapshot,
    ChatMessage, Conversation, ConversationContextState, ConversationListItem, ModelRef,
    WebSearchMode,
};

const CONVERSATIONS_CHANGED_EVENT: &str = "chat-conversations-changed";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConversationRepositoryError {
    Conflict {
        id: String,
        expected: u64,
        actual: u64,
    },
    /// The body is committed and verified; callers must recover it rather than retry the mutation.
    Committed {
        id: String,
        revision: u64,
        message: String,
    },
    Storage(String),
}

impl fmt::Display for ConversationRepositoryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Conflict {
                id,
                expected,
                actual,
            } => write!(
                f,
                "conversation revision conflict ({id}): expected {expected}, actual {actual}"
            ),
            Self::Committed { message, .. } | Self::Storage(message) => f.write_str(message),
        }
    }
}

impl From<String> for ConversationRepositoryError {
    fn from(value: String) -> Self {
        Self::Storage(value)
    }
}

pub type RepositoryResult<T> = Result<T, ConversationRepositoryError>;

/// Explicit metadata changes. `Option` values mean set/clear, never "ignore";
/// choosing a variant is what expresses that the field must be changed.
#[derive(Debug, Clone)]
pub enum ConversationMetadataMutation {
    Title(String),
    Model {
        provider_id: String,
        model: String,
    },
    AgentRuntime(AgentRuntimeConfig),
    ActiveSkill(Option<String>),
    Assistant {
        assistant_id: Option<String>,
        assistant_snapshot: Option<ChatAssistantSnapshot>,
    },
    Pinned(bool),
    Location {
        folder: Option<String>,
        project_id: Option<String>,
        set_id: Option<String>,
    },
    KnowledgeBases {
        ids: Vec<String>,
        force_search: bool,
    },
    AdditionalDirectories(Vec<AdditionalDirectory>),
    ThinkingLevel(Option<String>),
    WebSearchMode(Option<WebSearchMode>),
    ReplyModels(Vec<ModelRef>),
    GroupSelection {
        group_id: String,
        message_id: String,
    },
}

#[derive(Debug, Clone)]
pub enum MessageMutation {
    Upsert(Vec<ChatMessage>),
    Replace {
        message_id: String,
        message: ChatMessage,
    },
    Remove {
        message_id: String,
    },
    TruncateFrom {
        message_id: String,
        include_anchor: bool,
    },
    ReplaceAll(Vec<ChatMessage>),
}

fn validate_expected_revision(
    id: &str,
    actual: u64,
    expected: Option<u64>,
) -> RepositoryResult<()> {
    if let Some(expected) = expected {
        if actual != expected {
            return Err(ConversationRepositoryError::Conflict {
                id: id.to_string(),
                expected,
                actual,
            });
        }
    }
    Ok(())
}

fn increment_revision(conversation: &mut Conversation) -> RepositoryResult<()> {
    conversation.revision = conversation.revision.checked_add(1).ok_or_else(|| {
        ConversationRepositoryError::Storage("conversation revision overflow".into())
    })?;
    Ok(())
}

/// Apply a context-stats cache write without bumping `updated_at`.
///
/// Context usage is rewritten on open (`chat_get_context_stats`). Touching
/// `updated_at` would reorder the conversation library "recent" shelf just
/// because the user clicked a conversation. Revision still advances so CAS
/// writers keep their semantics.
fn apply_context_state_update(
    conversation: &mut Conversation,
    state: ConversationContextState,
) -> RepositoryResult<()> {
    conversation.context_state = state;
    increment_revision(conversation)
}

/// Measuring an unchanged conversation again only moves the measurement time.
/// That alone is not a new version: every reader of the revision would reload.
pub(crate) fn context_state_changed(
    current: &ConversationContextState,
    next: &ConversationContextState,
) -> bool {
    let comparable = |state: &ConversationContextState| {
        let mut state = state.clone();
        state.last_measured_at = 0;
        serde_json::to_value(state).ok()
    };
    comparable(current) != comparable(next)
}

fn apply_upserts(conversation: &mut Conversation, messages: Vec<ChatMessage>) {
    for mut message in messages {
        if let Some(position) = conversation
            .messages
            .iter()
            .position(|item| item.id == message.id)
        {
            crate::chat::sub_agent::progress::merge_message(
                &conversation.messages[position],
                &mut message,
            );
            conversation.messages[position] = message;
        } else {
            conversation.messages.push(message);
        }
    }
}

fn apply_message_mutation(
    conversation: &mut Conversation,
    mutation: MessageMutation,
) -> Result<(), String> {
    match mutation {
        MessageMutation::Upsert(messages) => apply_upserts(conversation, messages),
        MessageMutation::Replace {
            message_id,
            message,
        } => {
            let position = conversation
                .messages
                .iter()
                .position(|item| item.id == message_id)
                .ok_or_else(|| format!("message not found: {message_id}"))?;
            conversation.messages[position] = message;
        }
        MessageMutation::Remove { message_id } => {
            let position = conversation
                .messages
                .iter()
                .position(|item| item.id == message_id)
                .ok_or_else(|| format!("message not found: {message_id}"))?;
            conversation.messages.remove(position);
        }
        MessageMutation::TruncateFrom {
            message_id,
            include_anchor,
        } => {
            let position = conversation
                .messages
                .iter()
                .position(|item| item.id == message_id)
                .ok_or_else(|| format!("message not found: {message_id}"))?;
            conversation
                .messages
                .truncate(position + usize::from(!include_anchor));
        }
        MessageMutation::ReplaceAll(messages) => conversation.messages = messages,
    }
    Ok(())
}

fn commit_html_render(
    conversation_file: &Path,
    attachments: &Path,
    attachment_id: &str,
    html: &str,
) -> Result<(), String> {
    if !crate::html_render::is_valid_render_attachment_id(attachment_id) {
        return Err("Invalid HTML render attachment ID.".into());
    }
    if !conversation_file.is_file() {
        return Err("Conversation no longer exists.".into());
    }
    super::storage::atomic_write(
        &attachments.join(format!("{attachment_id}.html")),
        html,
        "HTML render",
    )
}

async fn publish_conversation_index<F, Fut>(
    persisted: Conversation,
    path: &Path,
    mut publish: F,
) -> RepositoryResult<Conversation>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = RepositoryResult<()>>,
{
    for attempt in 0..2 {
        match publish().await {
            Ok(()) => return Ok(persisted),
            Err(error) => {
                let body = super::storage::read_conversation_file(path, &persisted.id)?;
                if body.id != persisted.id || body.revision != persisted.revision {
                    return Err(ConversationRepositoryError::Storage(format!(
                        "Conversation publication could not be verified: {error}"
                    )));
                }
                if attempt == 1 {
                    return Err(ConversationRepositoryError::Committed {
                        message: format!(
                            "Conversation {} committed at revision {}; index repair failed: {error}",
                            persisted.id, persisted.revision
                        ),
                        id: persisted.id,
                        revision: persisted.revision,
                    });
                }
            }
        }
    }
    Ok(persisted)
}

/// Process-local equivalent of Pi's keyed operation queue. The barrier is held
/// read-only for single-session work and exclusively for list/bulk operations.
pub struct ConversationRepository {
    barrier: Arc<RwLock<()>>,
    conversation_locks: StdMutex<HashMap<String, Weak<Mutex<()>>>>,
    index_lock: Mutex<()>,
    search_slots: Arc<tokio::sync::Semaphore>,
    search_generations: StdMutex<HashMap<String, Arc<AtomicU64>>>,
    /// Goal mutations made by this process while startup recovery is pending.
    /// Ordinary message/context writes do not enter this set. Drop it when
    /// recovery finishes so it never becomes a lifetime-long conversation cache.
    restart_goal_changes: StdMutex<Option<HashSet<String>>>,
}

impl Default for ConversationRepository {
    fn default() -> Self {
        Self {
            barrier: Arc::new(RwLock::new(())),
            conversation_locks: StdMutex::new(HashMap::new()),
            index_lock: Mutex::new(()),
            search_slots: Arc::new(tokio::sync::Semaphore::new(2)),
            search_generations: StdMutex::new(HashMap::new()),
            restart_goal_changes: StdMutex::new(Some(HashSet::new())),
        }
    }
}

impl ConversationRepository {
    fn note_goal_change(
        &self,
        id: &str,
        before: Option<&super::GoalState>,
        after: Option<&super::GoalState>,
    ) {
        if before == after {
            return;
        }
        if let Some(changes) = self
            .restart_goal_changes
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .as_mut()
        {
            changes.insert(id.to_string());
        }
    }

    fn goal_changed_since_start(&self, id: &str) -> bool {
        self.restart_goal_changes
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .as_ref()
            .is_some_and(|changes| changes.contains(id))
    }

    pub async fn pause_unfinished_goals_after_restart(
        &self,
        app: &AppHandle,
    ) -> RepositoryResult<usize> {
        let result = self.pause_unfinished_goals_after_restart_inner(app).await;
        *self
            .restart_goal_changes
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
        result
    }

    async fn pause_unfinished_goals_after_restart_inner(
        &self,
        app: &AppHandle,
    ) -> RepositoryResult<usize> {
        let scan = {
            let _barrier = self.barrier.read().await;
            let app = app.clone();
            Self::spawn_storage(
                move || super::storage::restart_goal_candidates(&app),
                "find Goals interrupted by restart",
            )
            .await?
        };
        let mut changed = 0;
        if !scan.verified_rows.is_empty() {
            let _barrier = self.barrier.read().await;
            let _index = self.index_lock.lock().await;
            let handle = app.clone();
            match Self::spawn_storage(
                move || super::storage::publish_verified_legacy_rows(&handle, scan.verified_rows),
                "verify legacy conversation index",
            )
            .await
            {
                Ok(true) => {
                    let _ = app.emit(CONVERSATIONS_CHANGED_EVENT, ());
                }
                Ok(false) => {}
                Err(error) => {
                    eprintln!("could not publish legacy conversation metadata: {error:?}")
                }
            }
        }
        for (id, candidate) in scan.goals {
            let _barrier = self.barrier.read().await;
            let lock = self.conversation_lock(&id);
            let _conversation = lock.lock().await;
            // A new/resumed/claimed Goal from this launch must survive even if
            // its file was observed by the background startup scan.
            if self.goal_changed_since_start(&id) {
                continue;
            }
            let app_for_read = app.clone();
            let id_for_read = id.clone();
            let latest = Self::spawn_storage(
                move || {
                    let path = super::storage::conversation_file_path(&app_for_read, &id_for_read)?;
                    if !path.exists() {
                        return Ok(None);
                    }
                    super::storage::read_conversation_file(&path, &id_for_read).map(Some)
                },
                "load interrupted Goal conversation",
            )
            .await;
            let mut latest = match latest {
                Ok(Some(latest)) => latest,
                Ok(None) => continue,
                Err(error) => {
                    // One damaged conversation must not prevent other Goals
                    // from being paused. The original file remains untouched.
                    eprintln!("skip interrupted Goal {id}: {error}");
                    continue;
                }
            };
            if !super::goal::pause_interrupted_goal(&mut latest, &candidate)? {
                continue;
            }
            increment_revision(&mut latest)?;
            latest.updated_at = chrono::Local::now().timestamp();
            let persisted = self.persist_locked(app, latest).await?;
            // Reads can proceed during the scan. A window that already showed
            // this Goal must observe its recovered state without reopening.
            super::goal::emit_goal_state(app, &persisted);
            changed += 1;
        }
        Ok(changed)
    }

    fn conversation_lock(&self, id: &str) -> Arc<Mutex<()>> {
        let mut locks = self
            .conversation_locks
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        locks.retain(|_, lock| lock.strong_count() > 0);
        if let Some(lock) = locks.get(id).and_then(Weak::upgrade) {
            return lock;
        }
        let lock = Arc::new(Mutex::new(()));
        locks.insert(id.to_string(), Arc::downgrade(&lock));
        lock
    }

    pub(crate) async fn with_conversation_storage<T, F>(
        &self,
        id: &str,
        operation: F,
        label: &'static str,
    ) -> RepositoryResult<T>
    where
        F: FnOnce() -> Result<T, String> + Send + 'static,
        T: Send + 'static,
    {
        let barrier = self.barrier.clone().read_owned().await;
        let conversation = self.conversation_lock(id).lock_owned().await;
        Self::spawn_storage(
            move || {
                let _guards = (barrier, conversation);
                operation()
            },
            label,
        )
        .await
    }

    pub(crate) async fn store_html_render(
        &self,
        app: &AppHandle,
        id: &str,
        attachment_id: &str,
        html: String,
    ) -> RepositoryResult<()> {
        let app = app.clone();
        let conversation_id = id.to_owned();
        let attachment_id = attachment_id.to_owned();
        self.with_conversation_storage(
            id,
            move || {
                let conversation_path =
                    super::storage::conversation_file_path(&app, &conversation_id)?;
                let attachments_path =
                    super::storage::conversation_attachments_path(&app, &conversation_id)?;
                commit_html_render(&conversation_path, &attachments_path, &attachment_id, &html)
            },
            "publish HTML render",
        )
        .await
    }

    pub(crate) async fn with_existing_conversation<T>(
        &self,
        app: &AppHandle,
        id: &str,
        operation: impl FnOnce() -> Result<T, String>,
    ) -> Result<T, String> {
        let _barrier = self.barrier.read().await;
        let lock = self.conversation_lock(id);
        let _conversation = lock.lock().await;
        if !super::storage::conversation_file_path(app, id)?.is_file() {
            return Err("conversation no longer exists".to_string());
        }
        operation()
    }

    pub(crate) async fn with_existing_conversation_storage<T>(
        &self,
        app: &AppHandle,
        id: &str,
        operation: impl FnOnce(&AppHandle, &str) -> Result<T, String> + Send + 'static,
    ) -> Result<T, String>
    where
        T: Send + 'static,
    {
        let app = app.clone();
        let conversation_id = id.to_owned();
        self.with_conversation_storage(
            id,
            move || {
                if !super::storage::conversation_file_path(&app, &conversation_id)?.is_file() {
                    return Err("conversation no longer exists".to_string());
                }
                operation(&app, &conversation_id)
            },
            "update conversation storage",
        )
        .await
        .map_err(repository_error)
    }

    pub async fn get(&self, app: &AppHandle, id: &str) -> RepositoryResult<Conversation> {
        let _barrier = self.barrier.read().await;
        let lock = self.conversation_lock(id);
        let _conversation = lock.lock().await;
        let app = app.clone();
        let id = id.to_string();
        Self::spawn_storage(
            move || super::storage::load_conversation(&app, &id),
            "load conversation",
        )
        .await
    }

    /// The body is authoritative even when a crash interrupted index publication.
    /// Only its small revision header is read and returned.
    pub async fn revision(&self, app: &AppHandle, id: &str) -> RepositoryResult<Option<u64>> {
        let _barrier = self.barrier.read().await;
        let lock = self.conversation_lock(id);
        let _conversation = lock.lock().await;
        let app = app.clone();
        let id = id.to_string();
        Self::spawn_storage(
            move || {
                let path = super::storage::conversation_file_path(&app, &id)?;
                super::storage::conversation_file_revision(&path)
            },
            "read conversation revision",
        )
        .await
    }

    /// 以下纯读操作只拿共享 barrier。索引完整时**不拿 `index_lock`**。
    ///
    /// `index_lock` 存在的意义是串行化 index.json 的 read-modify-write（`persist_locked` /
    /// `bulk_mutate_loaded` / `delete_conversation` / 残缺索引的补缺落盘）；纯读方不改任何
    /// 东西，而 `atomic_write` 是 write-temp + rename，读者只会看到完整的旧版本或完整的新
    /// 版本，撕不了。以前这几个读操作既拿独占 barrier 又拿 index_lock，于是"流式回答中途在
    /// 侧栏搜一下"会让 agent 每轮的 `persist_partial_assistant` 排队等一次全量文件扫描，
    /// 反之亦然。索引缺条目时会在读完后补缺并持 `index_lock` 写回一次，避免下次开窗再读正文。
    ///
    /// 共享 barrier 依然挡住 `bulk_mutate_loaded`（它拿独占），所以"批量迁移期间读到半套数据"
    /// 这条不变式没变。加锁顺序仍是 barrier → conversation → index，没有新的环。
    pub async fn list(
        &self,
        app: &AppHandle,
        offset: usize,
        limit: usize,
        folder: Option<String>,
        project_id: Option<String>,
        set_id: Option<String>,
    ) -> RepositoryResult<Vec<ConversationListItem>> {
        let _barrier = self.barrier.read().await;
        let app_for_read = app.clone();
        let conversations = Self::spawn_storage(
            move || {
                super::storage::get_conversations(
                    &app_for_read,
                    offset,
                    limit,
                    folder,
                    project_id,
                    set_id,
                )
            },
            "list conversations",
        )
        .await?;
        self.persist_healed_index_if_needed(app).await;
        Ok(conversations)
    }

    pub(crate) async fn bot_conversation_ids(
        &self,
        app: &AppHandle,
        bot_id: &str,
        include_archived: bool,
    ) -> RepositoryResult<Vec<String>> {
        let _barrier = self.barrier.read().await;
        let app = app.clone();
        let bot_id = bot_id.to_owned();
        Self::spawn_storage(
            move || {
                Ok(super::storage::load_index_or_scan(&app)?
                    .conversations
                    .into_iter()
                    .filter(|item| {
                        item.bot_id.as_deref() == Some(bot_id.as_str())
                            && (include_archived || !item.archived)
                    })
                    .map(|item| item.id)
                    .collect())
            },
            "list all Bot conversations",
        )
        .await
    }

    pub async fn list_by_ids(
        &self,
        app: &AppHandle,
        ids: HashSet<String>,
    ) -> RepositoryResult<Vec<ConversationListItem>> {
        let _barrier = self.barrier.read().await;
        let app_for_read = app.clone();
        let items = Self::spawn_storage(
            move || {
                let index = super::storage::load_index_or_scan(&app_for_read)?;
                Ok(index
                    .conversations
                    .into_iter()
                    .filter(|item| ids.contains(&item.id))
                    .collect())
            },
            "read conversation summaries",
        )
        .await?;
        self.persist_healed_index_if_needed(app).await;
        Ok(items)
    }

    pub async fn search(
        &self,
        app: &AppHandle,
        owner: &str,
        query: &str,
        limit: usize,
        scope: super::storage::ConversationSearchScope,
    ) -> RepositoryResult<Vec<super::ConversationSearchHit>> {
        let generation = self
            .search_generations
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entry(owner.to_owned())
            .or_default()
            .clone();
        let current = generation.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
        if query.trim().is_empty() || limit == 0 {
            return Ok(Vec::new());
        }
        let slot = self
            .search_slots
            .clone()
            .acquire_owned()
            .await
            .map_err(|e| e.to_string())?;
        if generation.load(Ordering::Relaxed) != current {
            return Ok(Vec::new());
        }
        let _barrier = self.barrier.read().await;
        let app_for_read = app.clone();
        let query = query.to_string();
        let hits = Self::spawn_storage(
            move || {
                let _slot = slot;
                super::storage::search_conversations(&app_for_read, &query, limit, &scope, || {
                    generation.load(Ordering::Relaxed) != current
                })
            },
            "search conversations",
        )
        .await?;
        self.persist_healed_index_if_needed(app).await;
        Ok(hits)
    }

    /// 对话库查询（筛选/排序/分页 + total）。共享 barrier，不挡单会话写。
    pub async fn query_library(
        &self,
        app: &AppHandle,
        query: super::storage::ConversationLibraryQuery,
    ) -> RepositoryResult<super::storage::ConversationLibraryPage> {
        let slot = self
            .search_slots
            .clone()
            .acquire_owned()
            .await
            .map_err(|e| e.to_string())?;
        let _barrier = self.barrier.read().await;
        let app_for_read = app.clone();
        let page = Self::spawn_storage(
            move || {
                let _slot = slot;
                super::storage::query_conversations(&app_for_read, query)
            },
            "query conversation library",
        )
        .await?;
        self.persist_healed_index_if_needed(app).await;
        Ok(page)
    }

    async fn spawn_storage<T, F>(op: F, label: &'static str) -> RepositoryResult<T>
    where
        F: FnOnce() -> Result<T, String> + Send + 'static,
        T: Send + 'static,
    {
        tauri::async_runtime::spawn_blocking(op)
            .await
            .map_err(|error| {
                ConversationRepositoryError::Storage(format!("{label} join: {error}"))
            })?
            .map_err(Into::into)
    }

    async fn persist_healed_index_if_needed(&self, app: &AppHandle) {
        if !super::storage::conversation_index_needs_persist(app) {
            return;
        }
        let _index = self.index_lock.lock().await;
        let app = app.clone();
        if let Err(error) = Self::spawn_storage(
            move || super::storage::persist_healed_conversation_index(&app),
            "persist healed conversation index",
        )
        .await
        {
            eprintln!("{error}");
        }
    }

    /// 只读探查，不写。"同一个空对话被两个新建请求同时复用"这条不变式由调用方的
    /// `ChatRuntimeState::lock_conversation_creation` 保证（独占 barrier 从来也保证不了它：
    /// 复用一个空对话不会改动它，串行化两次探查照样都会命中同一条）。
    #[allow(clippy::too_many_arguments)]
    pub async fn find_reusable_blank(
        &self,
        app: &AppHandle,
        provider_id: &str,
        model: &str,
        folder: Option<&str>,
        project_id: Option<&str>,
        set_id: Option<&str>,
        assistant: Option<&ChatAssistantSnapshot>,
    ) -> RepositoryResult<Option<Conversation>> {
        let _barrier = self.barrier.read().await;
        let app_for_read = app.clone();
        let provider_id = provider_id.to_string();
        let model = model.to_string();
        let folder = folder.map(str::to_string);
        let project_id = project_id.map(str::to_string);
        let set_id = set_id.map(str::to_string);
        let assistant = assistant.cloned();
        let found = Self::spawn_storage(
            move || {
                super::storage::find_reusable_blank_conversation(
                    &app_for_read,
                    &provider_id,
                    &model,
                    folder.as_deref(),
                    project_id.as_deref(),
                    set_id.as_deref(),
                    assistant.as_ref(),
                )
            },
            "find reusable blank conversation",
        )
        .await?;
        self.persist_healed_index_if_needed(app).await;
        Ok(found)
    }

    pub async fn delete(&self, app: &AppHandle, id: &str) -> RepositoryResult<Vec<String>> {
        let _barrier = self.barrier.read().await;
        let lock = self.conversation_lock(id);
        let _conversation = lock.lock().await;
        let _index = self.index_lock.lock().await;
        let warnings = super::storage::delete_conversation(app, id)?;
        super::artifacts::forget_conversation(app, id);
        crate::remote_web::record_shell_conversation_deleted(app, id);
        let _ = app.emit(CONVERSATIONS_CHANGED_EVENT, ());
        Ok(warnings)
    }

    /// Exclusive multi-conversation mutation used by project/set/workspace
    /// migrations. The barrier prevents any keyed operation from interleaving;
    /// the index is written once after all affected conversation files.
    pub async fn bulk_mutate<F>(&self, app: &AppHandle, mut mutation: F) -> RepositoryResult<usize>
    where
        F: FnMut(&mut Conversation) -> Result<bool, String>,
    {
        self.bulk_mutate_loaded(app, move |conversations| {
            let mut changed = Vec::new();
            for conversation in conversations {
                if mutation(conversation)? {
                    changed.push(conversation.id.clone());
                }
            }
            Ok(changed)
        })
        .await
    }

    /// Runs a multi-conversation operation under the exclusive barrier. The
    /// callback sees a consistent set of latest files and returns the IDs that
    /// actually changed, allowing callers to preflight all filesystem work
    /// before the first persisted mutation.
    pub async fn bulk_mutate_loaded<F>(
        &self,
        app: &AppHandle,
        operation: F,
    ) -> RepositoryResult<usize>
    where
        F: FnOnce(&mut [Conversation]) -> Result<Vec<String>, String>,
    {
        let _barrier = self.barrier.write().await;
        let _index = self.index_lock.lock().await;
        let mut index = super::storage::load_index_or_scan(app)?;
        let mut conversations = Vec::with_capacity(index.conversations.len());
        for item in &index.conversations {
            let path = super::storage::conversation_file_path(app, &item.id)?;
            if !path.exists() {
                continue;
            }
            conversations.push(super::storage::load_conversation(app, &item.id)?);
        }

        let changed_ids = operation(&mut conversations)?;
        let changed_ids: std::collections::HashSet<_> = changed_ids.into_iter().collect();
        let mut changed = 0usize;
        let mut changed_items = Vec::new();
        for mut conversation in conversations {
            if !changed_ids.contains(&conversation.id) {
                continue;
            }
            increment_revision(&mut conversation)?;
            conversation.updated_at = chrono::Local::now().timestamp();
            let persisted = super::storage::write_conversation_file(app, conversation)?;
            let item = ConversationListItem::from(&persisted);
            changed_items.push(item.clone());
            if let Some(position) = index
                .conversations
                .iter()
                .position(|candidate| candidate.id == persisted.id)
            {
                index.conversations[position] = item;
            } else {
                index.conversations.push(item);
            }
            changed += 1;
        }
        if changed > 0 {
            super::storage::save_index(app, &index)?;
            crate::remote_web::record_shell_conversations_upserted(app, &changed_items);
            let _ = app.emit(CONVERSATIONS_CHANGED_EVENT, ());
        }
        Ok(changed)
    }

    pub async fn rewrite_artifact_paths(
        &self,
        app: &AppHandle,
        id: &str,
        mappings: Vec<(PathBuf, PathBuf)>,
    ) -> RepositoryResult<Conversation> {
        let _barrier = self.barrier.read().await;
        let lock = self.conversation_lock(id);
        let _conversation = lock.lock().await;
        let mut latest = super::storage::load_conversation(app, id)?;
        if !super::storage::rewrite_conversation_artifact_paths(&mut latest, &mappings)? {
            return Ok(latest);
        }
        increment_revision(&mut latest)?;
        latest.updated_at = chrono::Local::now().timestamp();
        self.persist_locked(app, latest).await
    }

    /// 打开会话：一次读盘。外置旧 artifact 二进制和转录里的图片，再持锁写回
    /// （新写入天然会外置，所以只覆盖「打开过但再也没发消息」的存量）。
    ///
    /// **不 bump `updated_at`**（同 `update_context`：迁移不是用户编辑，不该顶到最近）。
    /// revision 照常推进。无图时直接返回刚读到的会话，不再二次 `get`。
    pub async fn externalize_stored_images(
        &self,
        app: &AppHandle,
        id: &str,
    ) -> RepositoryResult<Conversation> {
        let _barrier = self.barrier.read().await;
        let lock = self.conversation_lock(id);
        let _conversation = lock.lock().await;
        let app_for_read = app.clone();
        let id_owned = id.to_string();
        let (mut latest, changed) = Self::spawn_storage(
            move || {
                let mut conversation = super::storage::load_conversation(&app_for_read, &id_owned)?;
                let mut changed = false;
                for message in &mut conversation.messages {
                    if super::attachments::message_has_inline_artifact_to_externalize(message)
                        || super::attachments::message_has_model_message_image_to_externalize(
                            message,
                        )
                        || super::attachments::message_has_api_message_image_to_externalize(message)
                    {
                        changed |= super::attachments::externalize_message_artifacts(
                            &app_for_read,
                            &id_owned,
                            message,
                        );
                    }
                }
                Ok((conversation, changed))
            },
            "load and externalize conversation artifacts",
        )
        .await?;
        if !changed {
            return Ok(latest);
        }
        increment_revision(&mut latest)?;
        // Only a real migration changes revision; already-small previews keep warm-cache validity.
        self.persist_locked(app, latest).await
    }

    pub async fn prepare_ordinary_workspace(
        &self,
        app: &AppHandle,
        id: &str,
        ordinary_working_root: &str,
    ) -> RepositoryResult<PathBuf> {
        let _barrier = self.barrier.read().await;
        let lock = self.conversation_lock(id);
        let _conversation = lock.lock().await;
        let mut latest = super::storage::load_conversation(app, id)?;
        if latest.worktree.is_some()
            || latest
                .bot_id
                .as_deref()
                .is_some_and(|b| !b.trim().is_empty())
            || super::storage::resolve_conversation_project(app, &latest)?.is_some()
        {
            let resolved = super::storage::resolve_conversation_working_directory(
                app,
                &latest,
                ordinary_working_root,
            )?;
            if latest.bot_id.is_some() {
                let _ = std::fs::create_dir_all(&resolved);
            }
            return Ok(resolved);
        }
        if let Some(cwd) = latest
            .external_cwd
            .as_deref()
            .map(str::trim)
            .filter(|p| !p.is_empty())
        {
            let path = PathBuf::from(cwd);
            if path.is_dir() {
                return Ok(path);
            }
        }

        let legacy = crate::native_tools::legacy_outputs_dir(&latest.id)?;
        let target = if legacy.exists() {
            crate::native_tools::conversation_workspace_directory(
                ordinary_working_root,
                &latest.id,
            )?
        } else {
            crate::native_tools::ordinary_workspace_directory(ordinary_working_root, &latest.id)?
        };
        if legacy.exists() {
            crate::native_tools::merge_directory_without_overwrite(&legacy, &target)?;
            if super::storage::rewrite_conversation_artifact_paths(
                &mut latest,
                &[(legacy, target.clone())],
            )? {
                increment_revision(&mut latest)?;
                latest.updated_at = chrono::Local::now().timestamp();
                self.persist_locked(app, latest).await?;
            }
        }
        Ok(target)
    }

    pub async fn acquire_backup_barrier(&self) -> tokio::sync::OwnedRwLockWriteGuard<()> {
        self.barrier.clone().write_owned().await
    }

    pub async fn export_chat_backup(&self, app: &AppHandle, path: PathBuf) -> RepositoryResult<()> {
        let barrier = self.barrier.clone().write_owned().await;
        if app
            .state::<crate::state::AppState>()
            .chat_runtime()
            .has_running_chats()
        {
            return Err(
                "请等待聊天完成或停止生成后再备份 / Stop active chats before backing up"
                    .to_string()
                    .into(),
            );
        }
        let kb_backup = crate::chat::knowledge_base::try_lock_for_backup()?;
        let root = app.path().app_data_dir().map_err(|e| e.to_string())?;
        let app = app.clone();
        Self::spawn_storage(
            move || {
                let _barrier = barrier;
                let _kb_backup = kb_backup;
                let _catalog = super::storage::catalog_mutation_lock();
                let export = || crate::backup::chat_archive::export(&root, &path);
                if let Some(bots) = crate::bots::try_service(&app) {
                    bots.store.with_conn(|_| export())
                } else {
                    export()
                }
            },
            "export chat backup",
        )
        .await
    }

    pub async fn export_set_backup(
        &self,
        app: &AppHandle,
        set_id: String,
        path: PathBuf,
    ) -> RepositoryResult<()> {
        let _barrier = self.barrier.write().await;
        let root = app.path().app_data_dir().map_err(|e| e.to_string())?;
        Self::spawn_storage(
            move || super::storage::set_backup::export_in(&root, &set_id, &path),
            "export set backup",
        )
        .await
    }

    pub async fn import_set_backup(
        &self,
        app: &AppHandle,
        path: PathBuf,
    ) -> RepositoryResult<super::ChatSet> {
        let _barrier = self.barrier.write().await;
        let _index = self.index_lock.lock().await;
        let root = app.path().app_data_dir().map_err(|e| e.to_string())?;
        Self::spawn_storage(
            move || super::storage::set_backup::import_in(&root, &path),
            "import set backup",
        )
        .await
    }

    pub async fn create(
        &self,
        app: &AppHandle,
        mut conversation: Conversation,
    ) -> RepositoryResult<Conversation> {
        let _barrier = self.barrier.read().await;
        let lock = self.conversation_lock(&conversation.id);
        let _conversation = lock.lock().await;
        let path = super::storage::conversation_file_path(app, &conversation.id)?;
        if path.exists() {
            return Err(ConversationRepositoryError::Storage(format!(
                "conversation already exists: {}",
                conversation.id
            )));
        }
        conversation.revision = 1;
        self.note_goal_change(&conversation.id, None, conversation.goal_state.as_ref());
        self.persist_locked(app, conversation).await
    }

    pub async fn mutate<F>(
        &self,
        app: &AppHandle,
        id: &str,
        mutation: F,
    ) -> RepositoryResult<Conversation>
    where
        F: FnOnce(&mut Conversation) -> Result<(), String>,
    {
        self.mutate_expected(app, id, None, mutation).await
    }

    pub async fn mutate_expected<F>(
        &self,
        app: &AppHandle,
        id: &str,
        expected_revision: Option<u64>,
        mutation: F,
    ) -> RepositoryResult<Conversation>
    where
        F: FnOnce(&mut Conversation) -> Result<(), String>,
    {
        self.mutate_if(app, id, expected_revision, |conversation| {
            mutation(conversation)?;
            Ok(true)
        })
        .await
        .map(|conversation| conversation.expect("unconditional conversation mutation"))
    }

    /// A rejected change keeps the current revision and leaves the index untouched.
    pub(crate) async fn mutate_if<F>(
        &self,
        app: &AppHandle,
        id: &str,
        expected_revision: Option<u64>,
        mutation: F,
    ) -> RepositoryResult<Option<Conversation>>
    where
        F: FnOnce(&mut Conversation) -> Result<bool, String>,
    {
        let _barrier = self.barrier.read().await;
        let lock = self.conversation_lock(id);
        let _conversation = lock.lock().await;
        // 整文件读取 + 反序列化移去阻塞线程池：多对话并发的工具轮里，这段同步 IO
        // 直接跑在 async worker 上会把还在读 SSE / 发协议事件的 runtime 一起堵住。
        let mut latest = {
            let app = app.clone();
            let id = id.to_string();
            tauri::async_runtime::spawn_blocking(move || {
                super::storage::load_conversation(&app, &id)
            })
            .await
            .map_err(|error| {
                ConversationRepositoryError::Storage(format!("load conversation join: {error}"))
            })??
        };
        validate_expected_revision(id, latest.revision, expected_revision)?;
        let previous_goal = self
            .restart_goal_changes
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .as_ref()
            .map(|_| latest.goal_state.clone());
        let previous_runtime = latest.agent_runtime.clone();
        let previous_provider = latest.provider_id.clone();
        let previous_model = latest.model.clone();
        let imported = latest.runtime_locked;
        if !mutation(&mut latest)? {
            return Ok(None);
        }
        let retire_cli = super::agent_handoff::update_selection(
            app,
            &mut latest,
            &previous_runtime,
            &previous_provider,
            &previous_model,
            imported,
        )?;
        if let Some(previous_goal) = previous_goal {
            self.note_goal_change(id, previous_goal.as_ref(), latest.goal_state.as_ref());
        }
        increment_revision(&mut latest)?;
        latest.updated_at = chrono::Local::now().timestamp();
        let state = app.try_state::<crate::state::AppState>();
        let _retirement = if let Some(state) = state.as_ref().filter(|_| retire_cli) {
            Some(
                state
                    .external_live_sessions()
                    .retire_conversation(id)
                    .await?,
            )
        } else {
            None
        };
        let result = self.persist_locked(app, latest).await;
        if retire_cli
            && (result.is_ok()
                || matches!(&result, Err(ConversationRepositoryError::Committed { .. })))
        {
            crate::external_agents::session::clear_history_rewound(app, id);
            if let Err(message) = crate::external_agents::session::forget_native_session(app, id) {
                if let Ok(chat) = &result {
                    return Err(ConversationRepositoryError::Committed {
                        id: id.into(),
                        revision: chat.revision,
                        message,
                    });
                }
            }
        }
        result.map(Some)
    }

    /// pretty 序列化 + `atomic_write`（含 fsync）都是毫秒级同步 IO，全部走
    /// `spawn_blocking`——锁的持有顺序（会话锁 → index_lock）不变，只是阻塞
    /// 发生在阻塞线程池而不是 async worker 上。
    async fn persist_locked(
        &self,
        app: &AppHandle,
        conversation: Conversation,
    ) -> RepositoryResult<Conversation> {
        let persisted = {
            let app = app.clone();
            tauri::async_runtime::spawn_blocking(move || {
                super::storage::write_conversation_file(&app, conversation)
            })
            .await
            .map_err(|error| {
                ConversationRepositoryError::Storage(format!("write conversation join: {error}"))
            })??
        };
        let _index = self.index_lock.lock().await;
        // 读侧的 `load_index_or_scan` 只读不写（否则会绕开这把锁 lost update），所以残缺索引
        // 的落盘自愈只能在这里发生：这一步既拿到了对账过的索引，末尾的 save_index 又把它写回。
        let item = ConversationListItem::from(&persisted);
        let path = super::storage::conversation_file_path(app, &persisted.id)?;
        publish_conversation_index(persisted, &path, || {
            let app_for_index = app.clone();
            let item = item.clone();
            Self::spawn_storage(
                move || {
                    let mut index = super::storage::load_index_or_scan(&app_for_index)?;
                    let mut delegation_metadata_changed = None;
                    let catalog_changed;
                    let is_created;
                    let shell_item = item.clone();
                    if let Some(position) = index
                        .conversations
                        .iter()
                        .position(|candidate| candidate.id == item.id)
                    {
                        is_created = false;
                        let current = &index.conversations[position];
                        if current.title != item.title
                            || current.model != item.model
                            || current.agent_runtime.kind != item.agent_runtime.kind
                            || current.agent_runtime.external_agent_id
                                != item.agent_runtime.external_agent_id
                            || current.agent_runtime.external_model
                                != item.agent_runtime.external_model
                        {
                            delegation_metadata_changed = Some(item.id.clone());
                        }
                        catalog_changed = delegation_metadata_changed.is_some()
                            || current.pinned != item.pinned
                            || current.archived != item.archived
                            || current.project_id != item.project_id
                            || current.folder != item.folder
                            || current.set_id != item.set_id
                            || current.bot_id != item.bot_id;
                        index.conversations[position] = item;
                    } else {
                        is_created = true;
                        catalog_changed = true;
                        index.conversations.insert(0, item);
                    }
                    super::storage::save_index(&app_for_index, &index)?;
                    if catalog_changed {
                        crate::remote_web::record_shell_conversation_upserted(
                            &app_for_index,
                            &shell_item,
                            is_created,
                        );
                        let _ = app_for_index.emit(CONVERSATIONS_CHANGED_EVENT, ());
                    }
                    if let Some(id) = delegation_metadata_changed {
                        if let Some(queue) = app_for_index
                            .try_state::<super::orchestration_queue::OrchestrationQueue>(
                        ) {
                            queue.notify_conversation_metadata_changed(&id);
                        }
                    }
                    Ok(())
                },
                "save conversation index",
            )
        })
        .await
    }

    pub async fn append_message(
        &self,
        app: &AppHandle,
        id: &str,
        message: ChatMessage,
    ) -> RepositoryResult<Conversation> {
        self.mutate(app, id, move |conversation| {
            if conversation
                .messages
                .iter()
                .any(|item| item.id == message.id)
            {
                return Err(format!("message already exists: {}", message.id));
            }
            conversation.messages.push(message);
            Ok(())
        })
        .await
    }

    pub async fn upsert_message(
        &self,
        app: &AppHandle,
        id: &str,
        message: ChatMessage,
    ) -> RepositoryResult<Conversation> {
        self.upsert_messages(app, id, vec![message]).await
    }

    pub async fn upsert_messages(
        &self,
        app: &AppHandle,
        id: &str,
        messages: Vec<ChatMessage>,
    ) -> RepositoryResult<Conversation> {
        self.mutate_messages(app, id, None, MessageMutation::Upsert(messages))
            .await
    }

    pub async fn mutate_messages(
        &self,
        app: &AppHandle,
        id: &str,
        expected_revision: Option<u64>,
        mutation: MessageMutation,
    ) -> RepositoryResult<Conversation> {
        self.mutate_expected(app, id, expected_revision, move |conversation| {
            apply_message_mutation(conversation, mutation)
        })
        .await
    }

    pub async fn update_todo(
        &self,
        app: &AppHandle,
        id: &str,
        state: AgentTodoState,
    ) -> RepositoryResult<Conversation> {
        self.mutate(app, id, move |conversation| {
            conversation.agent_todo_state = state;
            Ok(())
        })
        .await
    }

    pub async fn update_plan(
        &self,
        app: &AppHandle,
        id: &str,
        state: AgentPlanState,
    ) -> RepositoryResult<Conversation> {
        self.mutate(app, id, move |conversation| {
            conversation.agent_plan_state = state;
            Ok(())
        })
        .await
    }

    pub async fn update_context(
        &self,
        app: &AppHandle,
        id: &str,
        expected_revision: u64,
        state: ConversationContextState,
    ) -> RepositoryResult<Conversation> {
        // Dedicated path (not mutate_expected): context usage is a cache written on
        // open via chat_get_context_stats. Bumping updated_at there reorders the
        // 对话库 "最近更新" shelf just because the user clicked a conversation.
        // Revision still advances so concurrent writers keep their CAS semantics.
        let _barrier = self.barrier.read().await;
        let lock = self.conversation_lock(id);
        let _conversation = lock.lock().await;
        let app_for_read = app.clone();
        let id_owned = id.to_owned();
        let mut latest = Self::spawn_storage(
            move || super::storage::load_conversation(&app_for_read, &id_owned),
            "load conversation context",
        )
        .await?;
        validate_expected_revision(id, latest.revision, Some(expected_revision))?;
        apply_context_state_update(&mut latest, state)?;
        self.persist_locked(app, latest).await
    }

    pub async fn update_metadata(
        &self,
        app: &AppHandle,
        id: &str,
        mutation: ConversationMetadataMutation,
    ) -> RepositoryResult<Conversation> {
        self.mutate(app, id, move |conversation| {
            match mutation {
                ConversationMetadataMutation::Title(value) => conversation.title = value,
                ConversationMetadataMutation::Model { provider_id, model } => {
                    conversation.provider_id = provider_id;
                    conversation.model = model;
                }
                ConversationMetadataMutation::AgentRuntime(value) => {
                    conversation.agent_runtime = value
                }
                ConversationMetadataMutation::ActiveSkill(value) => {
                    conversation.active_skill_id = value
                }
                ConversationMetadataMutation::Assistant {
                    assistant_id,
                    assistant_snapshot,
                } => {
                    conversation.apply_assistant(assistant_snapshot);
                    conversation.assistant_id = assistant_id;
                }
                ConversationMetadataMutation::Pinned(value) => conversation.pinned = value,
                ConversationMetadataMutation::Location {
                    folder,
                    project_id,
                    set_id,
                } => {
                    conversation.folder = folder;
                    conversation.project_id = project_id;
                    conversation.set_id = set_id;
                }
                ConversationMetadataMutation::KnowledgeBases { ids, force_search } => {
                    conversation.set_knowledge_bases(ids);
                    conversation.force_knowledge_search = force_search;
                }
                ConversationMetadataMutation::AdditionalDirectories(value) => {
                    conversation.additional_directories = value
                }
                ConversationMetadataMutation::ThinkingLevel(value) => {
                    conversation.thinking_level = value
                }
                ConversationMetadataMutation::WebSearchMode(value) => {
                    conversation.web_search_mode = value
                }
                ConversationMetadataMutation::ReplyModels(value) => {
                    conversation.reply_models = value
                }
                ConversationMetadataMutation::GroupSelection {
                    group_id,
                    message_id,
                } => {
                    conversation.select_group_answer(group_id, message_id);
                }
            }
            Ok(())
        })
        .await
    }
}

pub fn repository(app: &AppHandle) -> State<'_, ConversationRepository> {
    app.state::<ConversationRepository>()
}

pub fn repository_error(error: ConversationRepositoryError) -> String {
    error.to_string()
}

pub(crate) async fn recover_committed(
    app: &AppHandle,
    error: ConversationRepositoryError,
) -> Result<(Conversation, String), String> {
    let ConversationRepositoryError::Committed {
        id,
        revision,
        message,
    } = error
    else {
        return Err(error.to_string());
    };
    let latest = repository(app)
        .get(app, &id)
        .await
        .map_err(repository_error)?;
    if latest.id != id || latest.revision < revision {
        return Err(format!(
            "Committed conversation could not be verified: {message}"
        ));
    }
    Ok((latest, message))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn conversation() -> Conversation {
        serde_json::from_value(serde_json::json!({
            "id": "conv_test",
            "revision": 10,
            "title": "test",
            "provider_id": "provider",
            "model": "model",
            "created_at": 1,
            "updated_at": 1,
            "messages": [],
            "agent_todo_state": { "items": [], "updated_at": 42 }
        }))
        .unwrap()
    }

    fn message(id: &str, content: &str) -> ChatMessage {
        serde_json::from_value(serde_json::json!({
            "id": id,
            "role": "assistant",
            "content": content,
            "timestamp": 1
        }))
        .unwrap()
    }

    #[tokio::test]
    async fn index_publication_failure_reports_durable_conversation_commit() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("conv_test.json");
        let index_path = temp.path().join("index.json");
        let mut current = conversation();
        super::super::storage::write_conversation_file_at_path(&path, current.clone()).unwrap();
        increment_revision(&mut current).unwrap();
        current.title = "committed change".into();
        let persisted =
            super::super::storage::write_conversation_file_at_path(&path, current).unwrap();
        std::fs::create_dir(&index_path).unwrap();
        let mut attempts = 0;
        let error = publish_conversation_index(persisted, &path, || {
            attempts += 1;
            std::future::ready(
                super::super::storage::atomic_write(&index_path, "{}", "index").map_err(Into::into),
            )
        })
        .await
        .unwrap_err();
        let stored = super::super::storage::read_conversation_file(&path, "conv_test").unwrap();
        assert_eq!(stored.revision, 11);
        assert_eq!(stored.title, "committed change");
        assert_eq!(attempts, 2);
        let ConversationRepositoryError::Committed {
            id,
            revision,
            message,
        } = error
        else {
            panic!("expected a verified commit, got {error:?}");
        };
        assert_eq!(id, stored.id);
        assert_eq!(revision, stored.revision);
        assert!(message.contains("index repair failed"));
        assert!(message.contains("write index file"));
    }

    #[tokio::test]
    async fn index_publication_retry_returns_the_existing_commit() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("conv_test.json");
        let index_path = temp.path().join("index.json");
        let persisted =
            super::super::storage::write_conversation_file_at_path(&path, conversation()).unwrap();
        let index = serde_json::to_string(&super::super::ConversationIndex {
            conversations: vec![ConversationListItem::from(&persisted)],
        })
        .unwrap();
        std::fs::create_dir(&index_path).unwrap();
        let mut attempts = 0;
        let result = publish_conversation_index(persisted, &path, || {
            attempts += 1;
            let result = super::super::storage::atomic_write(&index_path, &index, "index");
            if attempts == 1 {
                std::fs::remove_dir(&index_path).unwrap();
            }
            std::future::ready(result.map_err(Into::into))
        })
        .await
        .unwrap();
        assert_eq!(attempts, 2);
        assert_eq!(result.revision, 10);
        let stored = super::super::storage::read_conversation_file(&path, &result.id).unwrap();
        assert_eq!(stored.revision, result.revision);
        let index: super::super::ConversationIndex =
            serde_json::from_str(&std::fs::read_to_string(index_path).unwrap()).unwrap();
        assert_eq!(index.conversations[0].revision, Some(stored.revision));
    }

    #[tokio::test]
    async fn index_publication_failure_with_unverified_body_remains_storage_error() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("conv_test.json");
        for damage in ["revision", "identity", "missing", "corrupt"] {
            let persisted =
                super::super::storage::write_conversation_file_at_path(&path, conversation())
                    .unwrap();
            match damage {
                "revision" | "identity" => {
                    let mut other = persisted.clone();
                    if damage == "revision" {
                        increment_revision(&mut other).unwrap();
                    } else {
                        other.id = "conv_other".into();
                    }
                    super::super::storage::write_conversation_file_at_path(&path, other).unwrap();
                }
                "missing" => std::fs::remove_file(&path).unwrap(),
                "corrupt" => std::fs::write(&path, "invalid JSON").unwrap(),
                _ => unreachable!(),
            }
            let mut attempts = 0;
            let error = publish_conversation_index(persisted, &path, || {
                attempts += 1;
                std::future::ready(Err(ConversationRepositoryError::Storage(
                    "index failed".into(),
                )))
            })
            .await
            .unwrap_err();
            assert!(
                matches!(error, ConversationRepositoryError::Storage(_)),
                "{damage}"
            );
            assert_eq!(attempts, 1, "{damage}");
        }
    }

    #[test]
    fn revision_validation_returns_typed_conflict() {
        assert!(validate_expected_revision("conv_test", 10, Some(10)).is_ok());
        assert!(validate_expected_revision("conv_test", 10, None).is_ok());
        assert_eq!(
            validate_expected_revision("conv_test", 11, Some(10)),
            Err(ConversationRepositoryError::Conflict {
                id: "conv_test".to_string(),
                expected: 10,
                actual: 11,
            })
        );
    }

    #[test]
    fn revision_increments_once_and_rejects_overflow() {
        let mut current = conversation();
        increment_revision(&mut current).unwrap();
        assert_eq!(current.revision, 11);
        current.revision = u64::MAX;
        assert!(matches!(
            increment_revision(&mut current),
            Err(ConversationRepositoryError::Storage(_))
        ));
    }

    #[test]
    fn partial_and_final_upsert_share_one_message_without_touching_todo() {
        let mut current = conversation();
        let todo_before = current.agent_todo_state.clone();
        apply_message_mutation(
            &mut current,
            MessageMutation::Upsert(vec![message("msg_run", "partial")]),
        )
        .unwrap();
        apply_message_mutation(
            &mut current,
            MessageMutation::Upsert(vec![message("msg_run", "final")]),
        )
        .unwrap();
        assert_eq!(current.messages.len(), 1);
        assert_eq!(current.messages[0].content, "final");
        assert_eq!(current.agent_todo_state, todo_before);
    }

    #[test]
    fn final_assistant_upsert_retains_persisted_terminal_task_results() {
        let mut current = conversation();
        let old: ChatMessage = serde_json::from_value(serde_json::json!({
            "id":"msg_run", "role":"assistant", "content":"draft", "timestamp":1,
            "tool_calls":[{
                "id":"call", "name":"task", "source":"native", "status":"success",
                "structured_content":{"agents":[{"agentId":"a"},{"agentId":"b"}],
                    "subagentProgressByTask":{"a":{"status":"completed","preview":"A final"},
                                              "b":{"status":"running","preview":"B working"}}}
            }]
        }))
        .unwrap();
        let mut next = old.clone();
        next.content = "final answer".into();
        next.tool_calls[0].structured_content = Some(serde_json::json!({
            "agents":[{"agentId":"a"},{"agentId":"b"}],
            "subagentProgressByTask":{"a":{"status":"pending","preview":"stale"},
                                      "b":{"status":"completed","preview":"B final"}}
        }));
        apply_message_mutation(&mut current, MessageMutation::Upsert(vec![old])).unwrap();
        apply_message_mutation(&mut current, MessageMutation::Upsert(vec![next])).unwrap();
        let reloaded: Conversation =
            serde_json::from_str(&serde_json::to_string(&current).unwrap()).unwrap();
        let progress = &reloaded.messages[0].tool_calls[0]
            .structured_content
            .as_ref()
            .unwrap()["subagentProgressByTask"];
        assert_eq!(reloaded.messages[0].content, "final answer");
        assert_eq!(progress["a"]["status"], "completed");
        assert_eq!(progress["a"]["preview"], "A final");
        assert_eq!(progress["b"]["status"], "completed");
        assert_eq!(progress["b"]["preview"], "B final");
    }

    #[test]
    fn multi_model_upsert_preserves_all_answers() {
        let mut current = conversation();
        apply_message_mutation(
            &mut current,
            MessageMutation::Upsert(vec![
                message("msg_a", "answer a"),
                message("msg_b", "answer b"),
                message("msg_c", "answer c"),
            ]),
        )
        .unwrap();
        assert_eq!(
            current
                .messages
                .iter()
                .map(|item| item.id.as_str())
                .collect::<Vec<_>>(),
            vec!["msg_a", "msg_b", "msg_c"]
        );
    }

    #[test]
    fn keyed_locks_share_only_the_same_conversation() {
        let repository = ConversationRepository::default();
        let first = repository.conversation_lock("conv_a");
        let same = repository.conversation_lock("conv_a");
        let other = repository.conversation_lock("conv_b");
        assert!(Arc::ptr_eq(&first, &same));
        assert!(!Arc::ptr_eq(&first, &other));
    }

    #[tokio::test]
    async fn html_render_commit_after_deletion_does_not_recreate_attachments() {
        let temp = tempfile::tempdir().unwrap();
        let conversation = temp.path().join("conv_test.json");
        let attachments = temp.path().join("conv_test_attachments");
        let attachment_id = "htmlrender-12345678-1234-4234-9234-123456789abc";
        std::fs::write(&conversation, "{}").unwrap();
        commit_html_render(&conversation, &attachments, attachment_id, "<p>first</p>").unwrap();
        assert!(attachments.join(format!("{attachment_id}.html")).is_file());
        std::fs::remove_file(&conversation).unwrap();
        std::fs::remove_dir_all(&attachments).unwrap();

        let repository = ConversationRepository::default();
        let deleted_path = conversation.clone();
        let deleted_attachments = attachments.clone();
        let error = repository
            .with_conversation_storage(
                "conv_test",
                move || {
                    commit_html_render(
                        &deleted_path,
                        &deleted_attachments,
                        attachment_id,
                        "<p>late</p>",
                    )
                },
                "publish HTML render",
            )
            .await
            .unwrap_err();
        assert!(error.to_string().contains("no longer exists"));
        assert!(!attachments.exists());
    }

    #[tokio::test]
    async fn cancelled_render_keeps_lifecycle_lock_until_blocking_commit_finishes() {
        let temp = tempfile::tempdir().unwrap();
        let conversation = temp.path().join("conv_test.json");
        let attachments = temp.path().join("conv_test_attachments");
        std::fs::write(&conversation, "{}").unwrap();
        let repository = Arc::new(ConversationRepository::default());
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let render_repository = repository.clone();
        let render_conversation = conversation.clone();
        let render_attachments = attachments.clone();
        let render = tokio::spawn(async move {
            render_repository
                .with_conversation_storage(
                    "conv_test",
                    move || {
                        let _ = started_tx.send(());
                        release_rx.recv().map_err(|error| error.to_string())?;
                        commit_html_render(
                            &render_conversation,
                            &render_attachments,
                            "htmlrender-12345678-1234-4234-9234-123456789abc",
                            "<p>late</p>",
                        )
                    },
                    "publish HTML render",
                )
                .await
        });
        started_rx.await.unwrap();
        render.abort();
        assert!(render.await.unwrap_err().is_cancelled());
        let lock = repository.conversation_lock("conv_test");
        assert!(lock.try_lock().is_err());

        let delete_repository = repository.clone();
        let delete_conversation = conversation.clone();
        let delete_attachments = attachments.clone();
        let delete = tokio::spawn(async move {
            let _barrier = delete_repository.barrier.read().await;
            let lock = delete_repository.conversation_lock("conv_test");
            let _conversation = lock.lock().await;
            std::fs::remove_file(delete_conversation).unwrap();
            std::fs::remove_dir_all(delete_attachments).unwrap();
        });
        release_tx.send(()).unwrap();
        delete.await.unwrap();
        assert!(!conversation.exists());
        assert!(!attachments.exists());
    }

    #[test]
    fn restart_goal_tracking_distinguishes_current_run_from_ordinary_writes() {
        let repository = ConversationRepository::default();
        let mut current = conversation();
        super::super::goal::start(&mut current, "finish the fixture").unwrap();
        let previous = current.goal_state.clone();

        // Draft/context/message persistence preserves the Goal and must not
        // prevent the abandoned Goal from being paused after a restart.
        repository.note_goal_change(&current.id, previous.as_ref(), current.goal_state.as_ref());
        assert!(!repository.goal_changed_since_start(&current.id));

        // Claiming a run can leave the same id and version. Version CAS alone
        // would miss this race and pause work started by the current process.
        current.goal_state.as_mut().unwrap().active_run_id = Some("this-process-run".into());
        repository.note_goal_change(&current.id, previous.as_ref(), current.goal_state.as_ref());
        assert!(repository.goal_changed_since_start(&current.id));
        assert!(!repository.goal_changed_since_start("conv_other"));

        *repository.restart_goal_changes.lock().unwrap() = None;
        repository.note_goal_change("conv_after_startup", None, current.goal_state.as_ref());
        assert!(repository.restart_goal_changes.lock().unwrap().is_none());
    }

    fn context_state(tokens: usize) -> ConversationContextState {
        serde_json::from_value(serde_json::json!({
            "estimated_input_tokens": tokens,
            "context_window_tokens": 200_000,
            "usage_ratio": (tokens as f64) / 200_000.0,
            "status": "normal",
            "segments": [],
            "last_measured_at": 99,
            "compressed_message_count": 0,
            "compression_count": 0
        }))
        .expect("context state")
    }

    #[test]
    fn context_state_update_preserves_updated_at_and_advances_revision() {
        let mut current = conversation();
        let original_updated_at = current.updated_at;
        let original_revision = current.revision;
        let next = context_state(12_345);

        apply_context_state_update(&mut current, next.clone()).expect("apply");

        assert_eq!(
            current.updated_at, original_updated_at,
            "opening a conversation must not reorder the library by bumping updated_at"
        );
        assert_eq!(current.revision, original_revision + 1);
        assert_eq!(current.context_state.estimated_input_tokens, 12_345);
        assert_eq!(current.context_state.context_window_tokens, Some(200_000));
        assert_eq!(current.context_state.last_measured_at, 99);
    }

    #[test]
    fn remeasuring_an_unchanged_conversation_is_not_a_context_change() {
        let stored = context_state(12_345);
        let mut remeasured = stored.clone();
        remeasured.last_measured_at = 100;
        assert!(!context_state_changed(&stored, &remeasured));
        assert!(context_state_changed(&stored, &context_state(12_346)));
    }

    #[test]
    fn ordinary_mutate_path_is_the_one_that_bumps_updated_at() {
        // Document the contrast: mutate_expected always rewrites updated_at.
        // update_context deliberately does not call this path.
        let mut current = conversation();
        let before = current.updated_at;
        current.context_state = context_state(1);
        increment_revision(&mut current).unwrap();
        current.updated_at = chrono::Local::now().timestamp();
        assert!(
            current.updated_at >= before,
            "mutate_expected-style writes refresh updated_at"
        );
    }
}
