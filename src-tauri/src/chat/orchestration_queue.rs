use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tauri::{AppHandle, Manager};
use uuid::Uuid;

use super::commands::send::{
    send_automation_message_when_idle, validate_automation_prompt, AutomationTurnOutcome,
};
use super::orchestration::VOICE_OWNER;
use super::storage::atomic_write;

const FILE_NAME: &str = "orchestration-queue.json";
const MAX_THREADS: usize = 256;
const MAX_DESCENDANTS_PER_ROOT: usize = 32;
const MAX_PENDING_PER_THREAD: usize = 16;
const MAX_HISTORY_PER_THREAD: usize = 32;
const MAX_RECORDS: usize = 512;
const MAX_TEXT_BYTES: usize = 16 * 1024;
const MAX_RESPONSE_BYTES: usize = 32 * 1024;
const MAX_ERROR_BYTES: usize = 2048;
const MAX_REQUEST_ID_BYTES: usize = 128;

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum QueueStatus {
    Queued,
    Running,
    Completed,
    Failed,
    Cancelled,
    Interrupted,
}

impl QueueStatus {
    fn is_pending(self) -> bool {
        matches!(self, Self::Queued | Self::Running)
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub(crate) struct QueuedMessage {
    pub(crate) id: String,
    pub(crate) owner: String,
    pub(crate) thread_id: String,
    pub(crate) text: String,
    pub(crate) status: QueueStatus,
    pub(crate) created_at: i64,
    pub(crate) updated_at: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) started_at: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) finished_at: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) response: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) response_truncated: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    request: Option<Request>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    voice_scope: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
struct Request {
    id: String,
    text_sha256: String,
}

impl QueuedMessage {
    pub(crate) fn matches_original_text(&self, text: &str) -> bool {
        self.request
            .as_ref()
            .is_some_and(|request| request.text_sha256 == text_sha256(text))
    }

    fn require_queued(&self) -> Result<(), String> {
        match self.status {
            QueueStatus::Queued => Ok(()),
            QueueStatus::Running => Err("This message has already started".into()),
            _ => Err("This message is no longer queued".into()),
        }
    }

    fn finish(&mut self, status: QueueStatus, error: Option<String>) {
        let now = now_ms();
        self.status = status;
        self.error = error.map(|text| bounded_text(text, MAX_ERROR_BYTES).0);
        self.finished_at = Some(now);
        self.updated_at = now;
    }
}

#[derive(Clone, Serialize, Deserialize)]
struct ThreadQueue {
    owner: String,
    #[serde(default)]
    scope: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    target_scope: Option<String>,
    messages: Vec<QueuedMessage>,
}

impl ThreadQueue {
    fn oldest_finished(&self) -> Option<(usize, Option<i64>)> {
        self.messages
            .iter()
            .enumerate()
            .filter(|(_, message)| !message.status.is_pending())
            .map(|(index, message)| (index, message.finished_at))
            .min_by_key(|(_, finished_at)| *finished_at)
    }
}

#[derive(Clone, Default, Serialize, Deserialize)]
struct Snapshot {
    threads: BTreeMap<String, ThreadQueue>,
}

impl Snapshot {
    fn ancestors(&self, thread: &str) -> Result<Vec<&ThreadQueue>, String> {
        let mut current = thread;
        let mut ancestors = Vec::new();
        let mut visited = HashSet::new();
        while let Some(queue) = self.threads.get(current) {
            if queue.owner == VOICE_OWNER {
                break;
            }
            if !visited.insert(current) {
                return Err("A thread cannot be its own ancestor".into());
            }
            ancestors.push(queue);
            current = &queue.owner;
        }
        Ok(ancestors)
    }

    fn root<'a>(&'a self, thread: &'a str) -> Result<&'a str, String> {
        Ok(self
            .ancestors(thread)?
            .last()
            .map_or(thread, |link| link.owner.as_str()))
    }

    fn check_thread_capacity(&self, parent: &str) -> Result<(), String> {
        let root = self.root(parent)?;
        if self.threads.len() >= MAX_THREADS
            || (parent != VOICE_OWNER
                && self
                    .threads
                    .keys()
                    .filter(|id| id.as_str() != root && self.root(id) == Ok(root))
                    .take(MAX_DESCENDANTS_PER_ROOT)
                    .count()
                    >= MAX_DESCENDANTS_PER_ROOT)
        {
            return Err("The orchestration thread limit has been reached".into());
        }
        Ok(())
    }

    fn thread(&self, owner: &str, thread: &str) -> Result<&ThreadQueue, String> {
        self.threads
            .get(thread)
            .filter(|queue| queue.owner == owner)
            .ok_or_else(|| "The thread is not registered to this owner".into())
    }

    fn message_location(&self, owner: &str, id: &str) -> Result<(String, usize), String> {
        self.threads
            .iter()
            .find_map(|(thread_id, queue)| {
                let index = queue
                    .messages
                    .iter()
                    .position(|message| message.owner == owner && message.id == id)?;
                Some((thread_id.clone(), index))
            })
            .ok_or_else(|| "Queued message not found".into())
    }

    fn request(&self, owner: &str, request_id: &str) -> Option<&QueuedMessage> {
        self.threads
            .values()
            .flat_map(|thread| thread.messages.iter())
            .find(|message| {
                message.owner == owner
                    && message
                        .request
                        .as_ref()
                        .is_some_and(|request| request.id == request_id)
            })
    }

    fn pending_in_thread(&self, thread: &str) -> bool {
        self.threads.get(thread).is_some_and(|queue| {
            queue
                .messages
                .iter()
                .any(|message| message.status == QueueStatus::Queued)
        })
    }
}

struct QueueState {
    snapshot: Snapshot,
    workers: HashSet<String>,
}

pub(crate) struct OrchestrationQueue {
    path: PathBuf,
    state: Mutex<QueueState>,
}

impl OrchestrationQueue {
    pub(crate) fn load(directory: &Path) -> Result<Self, String> {
        let path = directory.join(FILE_NAME);
        let mut snapshot: Snapshot = match fs::read(&path) {
            Ok(raw) => serde_json::from_slice(&raw)
                .map_err(|error| format!("Decode orchestration queue: {error}"))?,
            Err(error) if error.kind() == ErrorKind::NotFound => Snapshot::default(),
            Err(error) => return Err(format!("Read orchestration queue: {error}")),
        };
        let mut interrupted = false;
        for message in snapshot
            .threads
            .values_mut()
            .flat_map(|thread| thread.messages.iter_mut())
            .filter(|message| message.status == QueueStatus::Running)
        {
            message.finish(
                QueueStatus::Interrupted,
                Some("Kivio stopped before recording this turn's result".into()),
            );
            interrupted = true;
        }
        if interrupted {
            Self::persist(&path, &snapshot)?;
        }
        Ok(Self {
            path,
            state: Mutex::new(QueueState {
                snapshot,
                workers: HashSet::new(),
            }),
        })
    }

    fn persist(path: &Path, snapshot: &Snapshot) -> Result<(), String> {
        let text = serde_json::to_string(snapshot).map_err(|error| error.to_string())?;
        atomic_write(path, &text, "orchestration queue")
    }

    fn commit<T>(
        &self,
        state: &mut QueueState,
        update: impl FnOnce(&mut Snapshot) -> T,
    ) -> Result<T, String> {
        let mut candidate = state.snapshot.clone();
        let result = update(&mut candidate);
        Self::persist(&self.path, &candidate)?;
        state.snapshot = candidate;
        Ok(result)
    }

    #[cfg(test)]
    fn register_thread(&self, parent: &str, child: &str) -> Result<(), String> {
        self.register_scoped_thread(parent, child, "", None)
    }

    pub(crate) fn register_scoped_thread(
        &self,
        parent: &str,
        child: &str,
        scope: &str,
        target_scope: Option<String>,
    ) -> Result<(), String> {
        let mut state = self.state.lock().unwrap();
        let threads = &state.snapshot.threads;
        if let Some(existing) = threads.get(child) {
            return if existing.owner == parent
                && existing.scope == scope
                && existing.target_scope == target_scope
            {
                Ok(())
            } else {
                Err("The thread already belongs to another orchestration scope".into())
            };
        }
        if parent == child
            || state
                .snapshot
                .ancestors(parent)?
                .iter()
                .any(|q| q.owner == child)
        {
            return Err("A thread cannot be its own ancestor".into());
        }
        state.snapshot.check_thread_capacity(parent)?;
        self.commit(&mut state, |snapshot| {
            snapshot.threads.insert(
                child.to_string(),
                ThreadQueue {
                    owner: parent.to_string(),
                    scope: scope.to_string(),
                    target_scope,
                    messages: Vec::new(),
                },
            );
        })
    }

    pub(crate) async fn reclaim_thread_capacity(
        &self,
        app: &AppHandle,
        parent: &str,
    ) -> Result<(), String> {
        self.reclaim_capacity(parent, |thread| async move {
            super::repository::repository(app)
                .revision(app, &thread)
                .await
        })
        .await
    }

    async fn reclaim_capacity<F, E>(
        &self,
        parent: &str,
        mut read_revision: impl FnMut(String) -> F,
    ) -> Result<(), String>
    where
        F: std::future::Future<Output = Result<Option<u64>, E>>,
    {
        let candidates = {
            let state = self.state.lock().unwrap();
            if state.snapshot.check_thread_capacity(parent).is_ok() {
                return Ok(());
            }
            let root = state.snapshot.root(parent)?;
            let threads = &state.snapshot.threads;
            threads
                .keys()
                .filter(|id| threads.len() >= MAX_THREADS || state.snapshot.root(id) == Ok(root))
                .cloned()
                .collect::<Vec<_>>()
        };
        let mut deleted = HashSet::new();
        for thread in candidates {
            if matches!(read_revision(thread.clone()).await, Ok(None)) {
                deleted.insert(thread);
            }
        }
        let mut state = self.state.lock().unwrap();
        if !deleted.is_empty() {
            // A surviving descendant still needs every grant up to its root.
            let snapshot = &state.snapshot;
            let survivors: Vec<_> = snapshot
                .threads
                .keys()
                .filter(|id| !deleted.contains(*id))
                .collect();
            for thread in survivors {
                for link in snapshot.ancestors(thread)? {
                    deleted.remove(&link.owner);
                }
            }
        }
        if !deleted.is_empty() {
            self.commit(&mut state, |snapshot| {
                snapshot
                    .threads
                    .retain(|thread, _| !deleted.contains(thread));
            })?;
        }
        state.snapshot.check_thread_capacity(parent)
    }

    pub(crate) fn children(&self, parent: &str) -> Vec<String> {
        self.state
            .lock()
            .unwrap()
            .snapshot
            .threads
            .iter()
            .filter(|(_, queue)| queue.owner == parent)
            .map(|(id, _)| id.clone())
            .collect()
    }

    pub(super) fn check_delegation_depth(
        &self,
        app: &AppHandle,
        parent: &str,
    ) -> Result<(), String> {
        let limit = app
            .state::<crate::state::AppState>()
            .settings_read()
            .chat_tools
            .task_max_recursion_depth;
        let state = self.state.lock().unwrap();
        let depth = state.snapshot.ancestors(parent)?.len();
        if limit >= 0 && depth >= limit as usize {
            return Err(format!(
                "Task recursion depth limit reached (depth {depth}, maximum {limit})"
            ));
        }
        Ok(())
    }

    pub(super) fn ancestor_grants(
        &self,
        thread: &str,
    ) -> Result<Vec<(String, String, Option<String>)>, String> {
        let state = self.state.lock().unwrap();
        Ok(state
            .snapshot
            .ancestors(thread)?
            .into_iter()
            .map(|link| {
                (
                    link.owner.clone(),
                    link.scope.clone(),
                    link.target_scope.clone(),
                )
            })
            .collect())
    }

    pub(crate) fn owner(&self, thread: &str) -> Option<String> {
        self.state
            .lock()
            .unwrap()
            .snapshot
            .threads
            .get(thread)
            .filter(|queue| queue.owner != VOICE_OWNER)
            .map(|queue| queue.owner.clone())
    }

    pub(crate) fn scope(&self, thread: &str) -> Option<String> {
        self.state
            .lock()
            .unwrap()
            .snapshot
            .threads
            .get(thread)
            .filter(|queue| !queue.scope.is_empty())
            .map(|queue| queue.scope.clone())
    }

    pub(crate) fn target_scope(&self, thread: &str) -> Option<String> {
        self.state
            .lock()
            .unwrap()
            .snapshot
            .threads
            .get(thread)?
            .target_scope
            .clone()
    }

    pub(crate) fn lookup_request(&self, owner: &str, request_id: &str) -> Option<QueuedMessage> {
        self.state
            .lock()
            .unwrap()
            .snapshot
            .request(owner, request_id)
            .cloned()
    }

    pub(crate) fn enqueue(
        &self,
        app: &AppHandle,
        owner: &str,
        thread: &str,
        text: &str,
        request_id: Option<&str>,
    ) -> Result<QueuedMessage, String> {
        let message = self.save_enqueued(owner, thread, text, request_id)?;
        self.start_worker(app, thread);
        Ok(message)
    }

    fn save_enqueued(
        &self,
        owner: &str,
        thread: &str,
        text: &str,
        request_id: Option<&str>,
    ) -> Result<QueuedMessage, String> {
        self.save_submission(owner, thread, text, request_id, None)
    }

    pub(crate) async fn enqueue_voice(
        &self,
        app: &AppHandle,
        thread: &str,
        text: &str,
        request_id: Option<&str>,
        scope: String,
    ) -> Result<QueuedMessage, String> {
        let owner = VOICE_OWNER;
        let registered = self
            .state
            .lock()
            .unwrap()
            .snapshot
            .threads
            .contains_key(thread);
        if !registered {
            self.reclaim_thread_capacity(app, owner).await?;
        }
        let message = self.save_submission(owner, thread, text, request_id, Some(scope))?;
        self.start_worker(app, thread);
        Ok(message)
    }

    fn save_submission(
        &self,
        owner: &str,
        thread: &str,
        text: &str,
        request_id: Option<&str>,
        voice_scope: Option<String>,
    ) -> Result<QueuedMessage, String> {
        Self::validate_submission(text, request_id)?;
        let mut state = self.state.lock().unwrap();
        let queue = if voice_scope.is_some() {
            let queue = state.snapshot.threads.get(thread);
            if queue.is_none() {
                state.snapshot.check_thread_capacity(owner)?;
            }
            queue
        } else {
            Some(state.snapshot.thread(owner, thread)?)
        };
        if let Some(existing) = request_id.and_then(|id| state.snapshot.request(owner, id)) {
            return if existing.thread_id == thread && existing.matches_original_text(text) {
                Ok(existing.clone())
            } else {
                Err("request_id already refers to a different message".into())
            };
        }
        let pending = queue
            .into_iter()
            .flat_map(|queue| &queue.messages)
            .filter(|message| message.status.is_pending())
            .count();
        if pending >= MAX_PENDING_PER_THREAD {
            return Err(format!(
                "A thread can hold {MAX_PENDING_PER_THREAD} pending messages"
            ));
        }
        let total: usize = state
            .snapshot
            .threads
            .values()
            .map(|queue| queue.messages.len())
            .sum();
        let evict = if let Some(queue) =
            queue.filter(|queue| queue.messages.len() - pending >= MAX_HISTORY_PER_THREAD)
        {
            queue
                .oldest_finished()
                .map(|(index, _)| (thread.to_string(), index))
        } else if total >= MAX_RECORDS {
            Some(
                state
                    .snapshot
                    .threads
                    .iter()
                    .filter_map(|(id, queue)| {
                        let (index, finished_at) = queue.oldest_finished()?;
                        Some((id, index, finished_at))
                    })
                    .min_by_key(|(_, _, finished_at)| *finished_at)
                    .map(|(id, index, _)| (id.clone(), index))
                    .ok_or("The orchestration queue is full")?,
            )
        } else {
            None
        };
        let now = now_ms();
        let message = QueuedMessage {
            id: format!("msg_{}", Uuid::new_v4()),
            owner: owner.to_string(),
            thread_id: thread.to_string(),
            text: text.to_string(),
            status: QueueStatus::Queued,
            created_at: now,
            updated_at: now,
            started_at: None,
            finished_at: None,
            response: None,
            response_truncated: false,
            error: None,
            voice_scope,
            request: request_id.map(|id| Request {
                id: id.to_string(),
                text_sha256: text_sha256(text),
            }),
        };
        self.commit(&mut state, |snapshot| {
            if let Some((evicted_thread, index)) = evict {
                snapshot
                    .threads
                    .get_mut(&evicted_thread)
                    .unwrap()
                    .messages
                    .remove(index);
            }
            snapshot
                .threads
                .entry(thread.into())
                .or_insert_with(|| ThreadQueue {
                    owner: owner.into(),
                    scope: String::new(),
                    target_scope: None,
                    messages: Vec::new(),
                })
                .messages
                .push(message.clone());
            message
        })
    }

    pub(crate) fn validate_submission(text: &str, request_id: Option<&str>) -> Result<(), String> {
        validate_text(text)?;
        if request_id.is_some_and(|id| id.trim().is_empty() || id.len() > MAX_REQUEST_ID_BYTES) {
            return Err(format!(
                "request_id must contain 1 to {MAX_REQUEST_ID_BYTES} bytes"
            ));
        }
        Ok(())
    }

    pub(crate) fn list(&self, owner: &str, thread: &str) -> Result<Vec<QueuedMessage>, String> {
        let state = self.state.lock().unwrap();
        let queue = if owner == VOICE_OWNER {
            state.snapshot.threads.get(thread)
        } else {
            Some(state.snapshot.thread(owner, thread)?)
        };
        Ok(queue
            .into_iter()
            .flat_map(|queue| &queue.messages)
            .filter(|message| message.owner == owner)
            .cloned()
            .collect())
    }

    pub(crate) fn get(&self, owner: &str, id: &str) -> Result<QueuedMessage, String> {
        let state = self.state.lock().unwrap();
        let (thread, index) = state.snapshot.message_location(owner, id)?;
        Ok(state.snapshot.threads[&thread].messages[index].clone())
    }

    pub(crate) fn edit(&self, owner: &str, id: &str, text: &str) -> Result<QueuedMessage, String> {
        validate_text(text)?;
        let mut state = self.state.lock().unwrap();
        let (thread, index) = state.snapshot.message_location(owner, id)?;
        let message = &state.snapshot.threads[&thread].messages[index];
        message.require_queued()?;
        if message.text == text {
            return Ok(message.clone());
        }
        self.commit(&mut state, |snapshot| {
            let message = &mut snapshot.threads.get_mut(&thread).unwrap().messages[index];
            message.text = text.to_string();
            message.updated_at = now_ms();
            message.clone()
        })
    }

    pub(crate) fn cancel(&self, owner: &str, id: &str) -> Result<QueuedMessage, String> {
        let mut state = self.state.lock().unwrap();
        let (thread, index) = state.snapshot.message_location(owner, id)?;
        let message = &state.snapshot.threads[&thread].messages[index];
        if message.status == QueueStatus::Cancelled {
            return Ok(message.clone());
        }
        message.require_queued()?;
        self.commit(&mut state, |snapshot| {
            let message = &mut snapshot.threads.get_mut(&thread).unwrap().messages[index];
            message.finish(QueueStatus::Cancelled, None);
            message.clone()
        })
    }

    pub(crate) fn reorder(
        &self,
        owner: &str,
        id: &str,
        before_id: Option<&str>,
    ) -> Result<QueuedMessage, String> {
        let mut state = self.state.lock().unwrap();
        let (thread, from) = state.snapshot.message_location(owner, id)?;
        let queue = &state.snapshot.threads[&thread].messages;
        queue[from].require_queued()?;
        let before = if let Some(before_id) = before_id {
            queue
                .iter()
                .position(|message| {
                    message.owner == owner
                        && message.id == before_id
                        && message.status == QueueStatus::Queued
                })
                .ok_or("The reference message must be queued in the same thread")?
        } else {
            queue.len()
        };
        let to = before - usize::from(before > from);
        if from == to {
            return Ok(queue[from].clone());
        }
        self.commit(&mut state, |snapshot| {
            let queue = &mut snapshot.threads.get_mut(&thread).unwrap().messages;
            let mut message = queue.remove(from);
            message.updated_at = now_ms();
            queue.insert(to, message.clone());
            message
        })
    }

    pub(crate) fn resume(&self, app: &AppHandle) {
        let threads: Vec<String> = self
            .state
            .lock()
            .unwrap()
            .snapshot
            .threads
            .keys()
            .cloned()
            .collect();
        for thread in threads {
            self.start_worker(app, &thread);
        }
    }

    fn start_worker(&self, app: &AppHandle, thread: &str) {
        let mut state = self.state.lock().unwrap();
        if !state.snapshot.pending_in_thread(thread) || !state.workers.insert(thread.to_string()) {
            return;
        }
        let thread = thread.to_string();
        let app = app.clone();
        tauri::async_runtime::spawn(async move {
            let queue = app.state::<OrchestrationQueue>();
            if let Err(error) = queue.drain(&app, &thread).await {
                queue.state.lock().unwrap().workers.remove(&thread);
                eprintln!("Cannot persist orchestration queue for {thread}: {error}");
            }
        });
    }

    async fn drain(&self, app: &AppHandle, thread: &str) -> Result<(), String> {
        loop {
            {
                let mut state = self.state.lock().unwrap();
                if !state.snapshot.pending_in_thread(thread) {
                    state.workers.remove(thread);
                    return Ok(());
                }
            }
            let sent = send_automation_message_when_idle(
                app,
                thread,
                || {
                    let id = {
                        let state = self.state.lock().unwrap();
                        state
                            .snapshot
                            .threads
                            .get(thread)
                            .and_then(|queue| {
                                queue
                                    .messages
                                    .iter()
                                    .find(|job| job.status == QueueStatus::Queued)
                            })
                            .map(|message| message.id.clone())
                    };
                    let Some(id) = id else { return Ok(None) };
                    let authorized = super::storage::load_conversation(app, thread)
                        .and_then(|target| self.check_delivery(app, &id, &target));
                    self.claim_next(thread, Some(&id), authorized)
                },
                &|id, target| self.check_delivery(app, id, target),
            )
            .await?;
            if let Some((id, outcome)) = sent {
                self.finish_turn(thread, &id, outcome)?;
            }
        }
    }

    pub(crate) fn delegated_workspace_only(
        &self,
        app: &AppHandle,
        target: &super::types::Conversation,
        binary: &std::path::Path,
    ) -> Result<bool, String> {
        let Some(message) = target
            .messages
            .iter()
            .rev()
            .find(|message| message.role == "user")
        else {
            return Ok(false);
        };
        let (queued_by_chat, workspace_only) = {
            let state = self.state.lock().unwrap();
            let queued_by_chat = state
                .snapshot
                .threads
                .get(&target.id)
                .and_then(|queue| {
                    queue
                        .messages
                        .iter()
                        .find(|job| job.status == QueueStatus::Running && job.id == message.id)
                })
                .map(|job| job.voice_scope.is_none());
            let workspace_only = queued_by_chat == Some(true)
                && state
                    .snapshot
                    .ancestors(&target.id)?
                    .iter()
                    .any(|link| link.target_scope.is_some());
            (queued_by_chat, workspace_only)
        };
        if let Some(local_only) = queued_by_chat {
            let agent = target
                .agent_runtime
                .external_agent_id
                .as_deref()
                .unwrap_or_default();
            if local_only
                && (crate::external_agents::wsl::is_wsl_target(binary)
                    || crate::external_agents::overrides::is_disabled(agent))
            {
                return Err("The delegated CLI must be enabled and installed locally".into());
            }
            self.check_delivery(app, &message.id, target)?;
        }
        Ok(workspace_only)
    }

    fn check_delivery(
        &self,
        app: &AppHandle,
        id: &str,
        target: &super::types::Conversation,
    ) -> Result<(), String> {
        let (owner, registration_scope, target_scope, voice_scope) = {
            let state = self.state.lock().unwrap();
            let queue = state
                .snapshot
                .threads
                .get(&target.id)
                .ok_or("The queue was removed")?;
            let message = queue
                .messages
                .iter()
                .find(|message| message.id == id)
                .ok_or("The queued message was removed")?;
            if message.voice_scope.is_none() && message.owner != queue.owner {
                return Err("The queued message has lost its orchestration owner".into());
            }
            (
                message.owner.clone(),
                queue.scope.clone(),
                queue.target_scope.clone(),
                message.voice_scope.clone(),
            )
        };
        super::orchestration::authorize_delivery_target(
            app,
            &owner,
            &registration_scope,
            target_scope.as_deref(),
            voice_scope.as_deref(),
            target,
        )
    }

    fn claim_next(
        &self,
        thread: &str,
        expected_id: Option<&str>,
        authorized: Result<(), String>,
    ) -> Result<Option<(String, String)>, String> {
        let mut state = self.state.lock().unwrap();
        let Some(index) = state.snapshot.threads.get(thread).and_then(|queue| {
            queue
                .messages
                .iter()
                .position(|message| message.status == QueueStatus::Queued)
        }) else {
            return Ok(None);
        };
        if expected_id.is_some_and(|id| state.snapshot.threads[thread].messages[index].id != id) {
            return Ok(None);
        }
        self.commit(&mut state, |snapshot| {
            let message = &mut snapshot.threads.get_mut(thread).unwrap().messages[index];
            if let Err(error) = authorized {
                message.finish(QueueStatus::Failed, Some(error));
                return None;
            }
            let now = now_ms();
            message.status = QueueStatus::Running;
            message.started_at = Some(now);
            message.updated_at = now;
            Some((message.id.clone(), message.text.clone()))
        })
    }

    fn finish_turn(
        &self,
        thread: &str,
        id: &str,
        outcome: AutomationTurnOutcome,
    ) -> Result<(), String> {
        let mut state = self.state.lock().unwrap();
        let Some(queue) = state.snapshot.threads.get(thread) else {
            return Ok(());
        };
        let Some(index) = queue
            .messages
            .iter()
            .position(|message| message.id == id && message.status == QueueStatus::Running)
        else {
            return Err("The running message could not be found".into());
        };
        let saved = self.commit(&mut state, |snapshot| {
            let message = &mut snapshot.threads.get_mut(thread).unwrap().messages[index];
            match outcome {
                AutomationTurnOutcome::Completed(text) => {
                    let (response, truncated) = bounded_text(text, MAX_RESPONSE_BYTES);
                    message.response = Some(response);
                    message.response_truncated = truncated;
                    message.finish(QueueStatus::Completed, None);
                }
                AutomationTurnOutcome::Failed(error) => {
                    message.finish(QueueStatus::Failed, Some(error));
                }
                AutomationTurnOutcome::Interrupted => {
                    message.finish(
                        QueueStatus::Interrupted,
                        Some("The chat turn stopped".into()),
                    );
                }
            }
        });
        if let Err(error) = &saved {
            state.snapshot.threads.get_mut(thread).unwrap().messages[index].finish(
                QueueStatus::Interrupted,
                Some(format!("Could not record the chat turn result: {error}")),
            );
        }
        saved
    }
}

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

fn validate_text(text: &str) -> Result<(), String> {
    if text.len() > MAX_TEXT_BYTES {
        return Err(format!("Message text exceeds {MAX_TEXT_BYTES} bytes"));
    }
    validate_automation_prompt(text)
}

fn text_sha256(text: &str) -> String {
    format!("{:x}", Sha256::digest(text.as_bytes()))
}

fn bounded_text(mut text: String, limit: usize) -> (String, bool) {
    if text.len() <= limit {
        return (text, false);
    }
    let mut end = limit;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text.truncate(end);
    (text, true)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn queue_at(directory: &Path) -> OrchestrationQueue {
        let queue = OrchestrationQueue::load(directory).unwrap();
        queue.register_thread("parent", "child").unwrap();
        queue
    }

    fn enqueue(queue: &OrchestrationQueue, text: &str) -> QueuedMessage {
        queue.save_enqueued("parent", "child", text, None).unwrap()
    }

    #[test]
    fn persisted_fifo_can_be_edited_reordered_and_cancelled_before_admission() {
        let dir = tempfile::tempdir().unwrap();
        let queue = queue_at(dir.path());
        let first = enqueue(&queue, "first");
        let second = enqueue(&queue, "second");
        let cancelled = enqueue(&queue, "omit this");

        queue.edit("parent", &second.id, "edited").unwrap();
        queue
            .reorder("parent", &second.id, Some(&first.id))
            .unwrap();
        queue.cancel("parent", &cancelled.id).unwrap();
        drop(queue);

        let queue = OrchestrationQueue::load(dir.path()).unwrap();
        assert_eq!(
            queue.claim_next("child", None, Ok(())).unwrap(),
            Some((second.id.clone(), "edited".into()))
        );
        assert!(queue.cancel("parent", &second.id).is_err());
        assert!(queue.edit("parent", &second.id, "too late").is_err());
        queue
            .finish_turn(
                "child",
                &second.id,
                AutomationTurnOutcome::Completed("answer".into()),
            )
            .unwrap();
        assert_eq!(
            queue.claim_next("child", None, Ok(())).unwrap(),
            Some((first.id.clone(), "first".into()))
        );
        assert_eq!(
            queue.get("parent", &second.id).unwrap().response.as_deref(),
            Some("answer")
        );
        assert_eq!(
            queue.get("parent", &cancelled.id).unwrap().status,
            QueueStatus::Cancelled
        );
        assert!(queue.claim_next("child", None, Ok(())).unwrap().is_none());
    }

    #[test]
    fn restart_fences_admitted_messages_and_reuses_request_id() {
        let dir = tempfile::tempdir().unwrap();
        let queue = queue_at(dir.path());
        let admitted = queue
            .save_enqueued("parent", "child", "original", Some("retry-1"))
            .unwrap();
        queue.edit("parent", &admitted.id, "updated").unwrap();
        let pending = enqueue(&queue, "next");
        assert_eq!(
            queue.claim_next("child", None, Ok(())).unwrap().unwrap(),
            (admitted.id.clone(), "updated".into())
        );
        drop(queue);

        let queue = OrchestrationQueue::load(dir.path()).unwrap();
        let retry = queue
            .save_enqueued("parent", "child", "original", Some("retry-1"))
            .unwrap();
        assert_eq!(retry.id, admitted.id);
        assert_eq!(retry.status, QueueStatus::Interrupted);
        assert!(retry.started_at.is_some() && retry.finished_at.is_some());
        assert!(queue
            .save_enqueued("parent", "child", "changed", Some("retry-1"))
            .is_err());
        assert_eq!(
            queue.claim_next("child", None, Ok(())).unwrap(),
            Some((pending.id.clone(), "next".into()))
        );
        queue
            .finish_turn(
                "child",
                &pending.id,
                AutomationTurnOutcome::Completed("next result".into()),
            )
            .unwrap();
        drop(queue);

        let queue = OrchestrationQueue::load(dir.path()).unwrap();
        assert_eq!(
            queue.get("parent", &retry.id).unwrap().finished_at,
            retry.finished_at
        );
        assert_eq!(
            queue
                .get("parent", &pending.id)
                .unwrap()
                .response
                .as_deref(),
            Some("next result")
        );
        assert!(queue.claim_next("child", None, Ok(())).unwrap().is_none());
    }

    #[test]
    fn direct_owners_cannot_read_mutate_or_reorder_other_threads() {
        let dir = tempfile::tempdir().unwrap();
        let queue = queue_at(dir.path());
        queue.register_thread("child", "grandchild").unwrap();
        queue
            .register_thread("other-parent", "other-child")
            .unwrap();
        queue.register_thread("parent", "sibling").unwrap();
        assert!(queue.register_thread("grandchild", "parent").is_err());
        assert!(queue.register_thread("other-parent", "child").is_err());
        assert_eq!(queue.children("parent"), ["child", "sibling"]);
        assert_eq!(queue.owner("grandchild").as_deref(), Some("child"));
        assert!(queue
            .save_enqueued("parent", "grandchild", "skip permissions", None)
            .is_err());
        assert!(queue.list("parent", "other-child").is_err());

        let child_item = enqueue(&queue, "my work");
        let sibling_item = queue
            .save_enqueued("parent", "sibling", "same owner", None)
            .unwrap();
        let other_item = queue
            .save_enqueued("other-parent", "other-child", "their work", None)
            .unwrap();
        assert!(queue.get("parent", &other_item.id).is_err());
        assert!(queue.edit("parent", &other_item.id, "changed").is_err());
        assert!(queue.cancel("parent", &other_item.id).is_err());
        assert!(queue
            .reorder("parent", &child_item.id, Some(&sibling_item.id))
            .is_err());
        assert_eq!(
            queue.claim_next("other-child", None, Ok(())).unwrap(),
            Some((other_item.id, "their work".into()))
        );
    }

    #[test]
    fn denied_delivery_fails_its_head_without_claiming_or_cancelling_another_thread() {
        let dir = tempfile::tempdir().unwrap();
        let queue = queue_at(dir.path());
        queue.register_thread("parent", "sibling").unwrap();
        let denied = enqueue(&queue, "no longer allowed");
        let other = queue
            .save_enqueued("parent", "sibling", "continue normally", None)
            .unwrap();
        assert_eq!(
            queue
                .claim_next("child", None, Err("authorization changed".into()))
                .unwrap(),
            None
        );
        let rejected = queue.get("parent", &denied.id).unwrap();
        assert_eq!(rejected.status, QueueStatus::Failed);
        assert_eq!(rejected.error.as_deref(), Some("authorization changed"));
        assert_eq!(rejected.started_at, None);
        assert_eq!(
            queue.get("parent", &other.id).unwrap().status,
            QueueStatus::Queued
        );
    }

    #[test]
    fn failed_save_does_not_publish_or_claim_a_mutation() {
        let dir = tempfile::tempdir().unwrap();
        let queue = queue_at(dir.path());
        let item = enqueue(&queue, "original");
        let taken = dir.path().join("kept.json");
        fs::rename(&queue.path, &taken).unwrap();
        fs::create_dir(&queue.path).unwrap();

        assert!(queue.edit("parent", &item.id, "replacement").is_err());
        assert!(queue.claim_next("child", None, Ok(())).is_err());
        let current = queue.get("parent", &item.id).unwrap();
        assert_eq!(current.text, "original");
        assert_eq!(current.status, QueueStatus::Queued);
        fs::remove_dir(&queue.path).unwrap();
        fs::rename(&taken, &queue.path).unwrap();
        let reopened = OrchestrationQueue::load(dir.path()).unwrap();
        assert_eq!(
            reopened.get("parent", &item.id).unwrap().status,
            QueueStatus::Queued
        );
    }

    #[test]
    fn pending_limit_keeps_sibling_work_independent() {
        let dir = tempfile::tempdir().unwrap();
        let queue = queue_at(dir.path());
        queue.register_thread("parent", "sibling").unwrap();
        let first = enqueue(&queue, "first");
        for index in 1..MAX_PENDING_PER_THREAD {
            enqueue(&queue, &format!("payload {index}"));
        }
        assert!(queue
            .save_enqueued("parent", "child", "over limit", None)
            .is_err());
        let sibling = queue
            .save_enqueued("parent", "sibling", "independent", None)
            .unwrap();
        queue.cancel("parent", &first.id).unwrap();
        assert!(queue
            .save_enqueued("parent", "child", "new slot", None)
            .is_ok());
        assert_eq!(
            queue.get("parent", &sibling.id).unwrap().status,
            QueueStatus::Queued
        );
    }

    #[tokio::test]
    async fn capacity_reclaims_confirmed_deletion_and_keeps_unreadable_targets() {
        let dir = tempfile::tempdir().unwrap();
        let queue = queue_at(dir.path());
        for index in 1..MAX_DESCENDANTS_PER_ROOT {
            queue
                .register_thread("parent", &format!("child-{index}"))
                .unwrap();
        }
        assert!(queue.register_thread("parent", "new-child").is_err());

        queue
            .reclaim_capacity("parent", |thread| async move {
                match thread.as_str() {
                    "child" => Ok(None),
                    "child-1" => Err("unreadable"),
                    _ => Ok(Some(1)),
                }
            })
            .await
            .unwrap();
        queue.register_thread("parent", "new-child").unwrap();
        let reopened = OrchestrationQueue::load(dir.path()).unwrap();
        assert_eq!(reopened.owner("child"), None);
        assert_eq!(reopened.owner("child-1").as_deref(), Some("parent"));
        assert_eq!(reopened.owner("new-child").as_deref(), Some("parent"));
        assert_eq!(reopened.children("parent").len(), MAX_DESCENDANTS_PER_ROOT);
    }

    #[test]
    fn global_capacity_evicts_oldest_result_for_a_new_thread_without_dropping_pending_work() {
        let dir = tempfile::tempdir().unwrap();
        let queue = queue_at(dir.path());
        let pending = queue
            .save_enqueued("parent", "child", "retain", None)
            .unwrap();
        queue.register_thread("other-parent", "new-thread").unwrap();
        {
            let mut state = queue.state.lock().unwrap();
            queue
                .commit(&mut state, |snapshot| {
                    for index in 0..MAX_RECORDS - 1 {
                        let thread = format!("finished-{}", index / MAX_HISTORY_PER_THREAD);
                        let mut message = pending.clone();
                        message.id = format!("finished-{index}");
                        message.thread_id = thread.clone();
                        message.finish(QueueStatus::Completed, None);
                        message.finished_at = Some(index as i64);
                        snapshot
                            .threads
                            .entry(thread)
                            .or_insert_with(|| ThreadQueue {
                                owner: "parent".into(),
                                scope: String::new(),
                                target_scope: None,
                                messages: Vec::new(),
                            })
                            .messages
                            .push(message);
                    }
                })
                .unwrap();
        }

        let fresh = queue
            .save_enqueued("other-parent", "new-thread", "new work", None)
            .unwrap();
        let reopened = OrchestrationQueue::load(dir.path()).unwrap();
        assert_eq!(
            reopened.get("other-parent", &fresh.id).unwrap().status,
            QueueStatus::Queued
        );
        assert_eq!(
            reopened.get("parent", &pending.id).unwrap().status,
            QueueStatus::Queued
        );
        assert!(reopened.get("parent", "finished-0").is_err());
        assert_eq!(
            reopened.get("parent", "finished-1").unwrap().status,
            QueueStatus::Completed
        );
    }

    #[tokio::test]
    async fn nested_work_shares_the_root_budget_and_preserves_a_surviving_childs_ancestry() {
        let dir = tempfile::tempdir().unwrap();
        let queue = queue_at(dir.path());
        queue.register_thread("child", "grandchild").unwrap();
        for index in 2..MAX_DESCENDANTS_PER_ROOT {
            queue
                .register_thread("parent", &format!("sibling-{index}"))
                .unwrap();
        }
        assert!(queue.register_thread("child", "over-budget").is_err());
        assert!(queue
            .reclaim_capacity("child", |thread| async move {
                Ok::<_, String>((thread != "child").then_some(1))
            })
            .await
            .is_err());
        assert_eq!(queue.owner("child").as_deref(), Some("parent"));
        assert_eq!(queue.owner("grandchild").as_deref(), Some("child"));
        queue
            .reclaim_capacity("parent", |thread| async move {
                Ok::<_, String>((thread != "child" && thread != "grandchild").then_some(1))
            })
            .await
            .unwrap();
        queue.register_thread("parent", "replacement").unwrap();
        assert_eq!(queue.owner("child"), None);
        assert_eq!(queue.owner("grandchild"), None);
    }

    #[test]
    fn registered_scope_is_persistent_and_cannot_be_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let queue = queue_at(dir.path());
        queue
            .register_scoped_thread("parent", "scoped-child", "original-scope", None)
            .unwrap();
        drop(queue);

        let queue = OrchestrationQueue::load(dir.path()).unwrap();
        assert_eq!(
            queue.scope("scoped-child").as_deref(),
            Some("original-scope")
        );
        assert_eq!(queue.scope("child"), None);
        assert!(queue
            .register_scoped_thread("parent", "scoped-child", "original-scope", None)
            .is_ok());
        assert!(queue
            .register_scoped_thread("parent", "scoped-child", "different-scope", None)
            .is_err());
    }
}
