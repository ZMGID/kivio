use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tauri::{AppHandle, Emitter, Manager};
use uuid::Uuid;

use super::commands::send::{
    send_automation_with_inputs, validate_automation_prompt, AutomationTurnOutcome,
};
use super::orchestration::inputs::DeliveryInputs;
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
const DELEGATED_RESULT_INLINE_BYTES: usize = 16_000;
pub(crate) const QUESTION_WAKE_OWNER: &str = "@question-wake";
pub(crate) const CROSS_SCOPE_PREFIX: &str = "cross:";
pub(crate) const QUESTION_SCOPE_PREFIX: &str = "question:";

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum QueueStatus {
    Queued,
    Steering,
    WaitingForChildren,
    Running,
    Completed,
    Failed,
    Cancelled,
    Interrupted,
}

impl QueueStatus {
    pub(crate) fn is_pending(self) -> bool {
        matches!(
            self,
            Self::Queued | Self::Steering | Self::Running | Self::WaitingForChildren
        )
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub(crate) struct QueuedMessage {
    pub(crate) id: String,
    pub(crate) owner: String,
    pub(crate) thread_id: String,
    pub(crate) text: String,
    pub(crate) status: QueueStatus,
    #[serde(default, skip_serializing_if = "DeliveryInputs::empty")]
    inputs: DeliveryInputs,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) output: Option<SubmittedOutput>,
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
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    delegated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    wake_grant: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    parent_task_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) dispatch: Option<DelegationDispatch>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    delivering_notice: bool,
    #[serde(skip)]
    reservation: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
struct Request {
    id: String,
    text_sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    inputs_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    delegation_options: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub(crate) struct SubmittedOutput {
    pub(crate) value: serde_json::Value,
}

impl SubmittedOutput {
    fn validated(schema: &serde_json::Value, value: serde_json::Value) -> Result<Self, String> {
        if value.to_string().len() > 32768 {
            return Err("Structured output exceeds 32 KiB".into());
        }
        crate::chat::tools::schema::validate_arguments(schema, &value)?;
        Ok(Self { value })
    }
}

impl QueuedMessage {
    fn automatic_item_bot(&self) -> Option<&str> {
        if self.owner == super::orchestration::BOT_EVENT_OWNER
            && self
                .request
                .as_ref()?
                .id
                .starts_with(super::orchestration::BOT_EVENT_REQUEST_PREFIX)
        {
            self.voice_scope.as_deref()?.strip_prefix("bot:")
        } else {
            None
        }
    }

    fn peer_completion_task_id(&self) -> Option<String> {
        if self.owner != super::orchestration::WORKSPACE_EVENT_OWNER {
            return None;
        }
        let first_line = self.text.lines().next()?;
        let rest = first_line.strip_prefix("Delegated task ")?;
        let task = rest
            .strip_suffix(COMPLETION_SUFFIX)
            .or_else(|| rest.strip_suffix(" has ended."))?;
        task.starts_with("peer:").then(|| task.to_owned())
    }

    pub(super) fn question_wake_parts(&self) -> Option<(&str, &str, &str, &str)> {
        if self.owner != QUESTION_WAKE_OWNER {
            return None;
        }
        let rest = self
            .voice_scope
            .as_deref()?
            .strip_prefix(QUESTION_SCOPE_PREFIX)?;
        let mut parts = rest.splitn(4, ':');
        Some((parts.next()?, parts.next()?, parts.next()?, parts.next()?))
    }

    #[allow(clippy::too_many_arguments)]
    fn new(
        snapshot: &Snapshot,
        owner: &str,
        thread: &str,
        text: &str,
        request_id: Option<&str>,
        voice_scope: Option<String>,
        status: QueueStatus,
        delegated: bool,
        wake_grant: Option<String>,
        delegation_options: Option<String>,
        inputs: DeliveryInputs,
    ) -> Self {
        let now = now_ms();
        Self {
            id: if owner == super::orchestration::BOT_EVENT_OWNER {
                request_id
                    .and_then(|id| id.strip_prefix(super::orchestration::BOT_PEER_REQUEST_PREFIX))
                    .map(str::to_owned)
            } else if owner == QUESTION_WAKE_OWNER {
                request_id
                    .and_then(|id| id.strip_prefix("question-wake:"))
                    .and_then(|rest| rest.split_once(':'))
                    .map(|(parent, interaction_id)| {
                        question_wake_message_id(parent, interaction_id)
                    })
            } else {
                None
            }
            .unwrap_or_else(|| format!("msg_{}", Uuid::new_v4())),
            owner: owner.into(),
            thread_id: thread.into(),
            text: text.into(),
            output: None,
            status,
            created_at: now,
            updated_at: now,
            started_at: None,
            finished_at: None,
            response: None,
            response_truncated: false,
            error: None,
            voice_scope,
            delegated,
            parent_task_id: wake_grant
                .as_ref()
                .and_then(|_| snapshot.active_task(owner)),
            dispatch: None,
            wake_grant,
            delivering_notice: false,
            reservation: None,
            request: request_id.map(|id| Request {
                id: id.into(),
                text_sha256: text_sha256(text),
                inputs_sha256: inputs.digest(),
                delegation_options,
            }),
            inputs,
        }
    }

    pub(super) fn delegation_options(&self) -> Option<&str> {
        self.request.as_ref()?.delegation_options.as_deref()
    }

    pub(super) fn matches_inputs(&self, inputs: &DeliveryInputs) -> bool {
        self.request
            .as_ref()
            .and_then(|request| request.inputs_sha256.as_ref())
            == inputs.digest().as_ref()
    }
    pub(super) fn is_delegation(&self) -> bool {
        self.delegated
            || self
                .request
                .as_ref()
                .is_some_and(|r| r.id.starts_with("delegate:"))
    }

    pub(super) fn wakes_parent(&self) -> bool {
        self.wake_grant.is_some()
    }

    fn projected_status(&self, waiting: &HashSet<&str>) -> QueueStatus {
        if self.status == QueueStatus::Completed && waiting.contains(self.id.as_str()) {
            QueueStatus::WaitingForChildren
        } else {
            self.status
        }
    }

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

    fn finish_reply(&mut self, text: String, waiting: bool) {
        let schema = self.inputs.output_schema.take();
        if let Some(schema) = schema
            .as_ref()
            .filter(|_| !waiting && self.output.is_none())
        {
            let parsed = serde_json::from_str(&text)
                .map_err(|_| "The final reply must be a single JSON value".to_owned())
                .and_then(|value| SubmittedOutput::validated(schema, value));
            match parsed {
                Ok(output) => self.output = Some(output),
                Err(error) => {
                    self.finish(
                        QueueStatus::Failed,
                        Some(format!(
                            "The requested structured output was not delivered: {error}"
                        )),
                    );
                    return;
                }
            }
        }
        let (text, truncated) = bounded_text(text, MAX_RESPONSE_BYTES);
        self.response = Some(text);
        self.response_truncated = truncated;
        self.finish(QueueStatus::Completed, None);
        if waiting {
            self.inputs.output_schema = schema;
        }
    }

    fn finish(&mut self, status: QueueStatus, error: Option<String>) {
        self.inputs = DeliveryInputs::default();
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
    fn delegation(&self) -> Option<&QueuedMessage> {
        self.messages
            .iter()
            .find(|message| message.owner == self.owner && message.is_delegation())
    }

    // Keep the first receipt as the dispatch identity, even when a later send runs in its thread.
    fn delegation_turns(
        &self,
        waiting: &HashSet<&str>,
    ) -> Option<(&QueuedMessage, &QueuedMessage)> {
        let original = self.delegation()?;
        let owned = self.messages.iter().filter(|m| m.owner == self.owner);
        let current = owned
            .clone()
            .find(|m| m.status == QueueStatus::Running)
            .or_else(|| owned.clone().find(|m| m.status.is_pending()))
            .or_else(|| {
                owned
                    .clone()
                    .find(|m| m.projected_status(waiting) == QueueStatus::WaitingForChildren)
            })
            // A successful mid-turn steer is only a delivery receipt. It never started a turn.
            .or_else(|| {
                owned
                    .filter(|m| {
                        m.status != QueueStatus::Completed
                            || m.started_at.is_some()
                            || m.id == original.id
                    })
                    .max_by_key(|m| m.started_at.unwrap_or(m.created_at))
            })
            .unwrap_or(original);
        Some((original, current))
    }

    fn oldest_finished(&self, snapshot: &Snapshot) -> Option<(usize, Option<i64>)> {
        // The first delegation is the thread's receipt. The thread quota bounds these receipts.
        let retained = (self.owner != VOICE_OWNER)
            .then(|| self.delegation())
            .flatten()
            .map(|message| message.id.as_str());
        self.messages
            .iter()
            .enumerate()
            .filter(|(_, message)| {
                !message.status.is_pending()
                    && retained != Some(message.id.as_str())
                    && message.wake_grant.is_none()
                    && !snapshot.waiting_for_children(message)
            })
            .map(|(index, message)| (index, message.finished_at))
            .min_by_key(|(_, finished_at)| *finished_at)
    }
}

#[derive(Clone, Default, Serialize, Deserialize)]
struct Snapshot {
    threads: BTreeMap<String, ThreadQueue>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    child_admissions: BTreeMap<String, ChildAdmission>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    transfers: Vec<ContextTransfer>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    batches: Vec<CreationBatch>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    triage: BTreeMap<String, ThreadTriage>,
}

#[derive(Clone, Serialize, Deserialize)]
struct ChildAdmission {
    owner: String,
    scope: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    workspace: Option<String>,
    task: Option<QueuedMessage>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct DelegationDispatch {
    pub run_id: String,
    pub message_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_agent_id: Option<String>,
}

pub(super) struct DelegationOrigin {
    pub thread_id: String,
    pub agent_id: Option<String>,
}

pub(super) struct DelegationSummary {
    pub task_id: String,
    pub current_task_id: String,
    pub thread_id: String,
    pub parent_message_id: Option<String>,
    pub title: String,
    pub created_at: i64,
    pub turn: DelegationTurn,
    pub original_turn: Option<DelegationTurn>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct DelegationTurn {
    pub status: QueueStatus,
    pub result: Option<String>,
    pub error: Option<String>,
    pub started_at: Option<i64>,
    pub finished_at: Option<i64>,
}

impl DelegationTurn {
    fn from_message(message: &QueuedMessage, waiting: &HashSet<&str>) -> Self {
        let status = message.projected_status(waiting);
        let waiting = status == QueueStatus::WaitingForChildren;
        Self {
            status,
            result: if waiting {
                None
            } else {
                message
                    .output
                    .as_ref()
                    .map(|output| bounded_text(output.value.to_string(), 2048).0)
                    .or_else(|| {
                        message
                            .response
                            .as_ref()
                            .map(|text| bounded_text(text.clone(), 2048).0)
                    })
            },
            error: message.error.clone(),
            started_at: message.started_at,
            finished_at: if waiting { None } else { message.finished_at },
        }
    }
}

pub(super) struct ChildTask {
    pub text: String,
    pub request_id: Option<String>,
    pub options: String,
    pub wake_grant: Option<String>,
    pub inputs: DeliveryInputs,
    pub dispatch: Option<DelegationDispatch>,
}

pub(super) struct AdmittedChild {
    pub id: String,
    pub recovering: bool,
}

#[derive(Clone, Default, Serialize, Deserialize)]
pub(super) struct ThreadTriage {
    pub(super) unread: bool,
    pub(super) snoozed_until: Option<i64>,
    settled: Option<Settlement>,
}

#[derive(Clone, Serialize, Deserialize)]
struct Settlement {
    user: Option<String>,
    after_turn: bool,
}

impl ThreadTriage {
    pub(super) fn set_settled(&mut self, thread: &super::types::Conversation, after_turn: bool) {
        self.settled = Some(Settlement {
            user: thread
                .messages
                .iter()
                .rev()
                .find(|m| m.role == "user")
                .map(|m| m.id.clone()),
            after_turn,
        });
    }
    pub(super) fn unsettle(&mut self) {
        self.settled = None;
    }
    fn empty(&self) -> bool {
        !self.unread && self.snoozed_until.is_none() && self.settled.is_none()
    }
}

#[derive(Clone, Serialize, Deserialize)]
struct CreationBatch {
    owner: String,
    request: String,
    digest: String,
    items: Vec<Option<serde_json::Value>>,
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct ContextTransfer {
    pub(super) id: String,
    pub(super) source: String,
    pub(super) target: String,
    pub(super) message_id: String,
    pub(super) text: String,
    pub(super) target_scope: String,
    pub(super) delivered_to: Option<String>,
}

impl ContextTransfer {
    pub(super) fn filename(&self) -> String {
        format!("Kivio context {}.txt", self.id)
    }
}

impl Snapshot {
    fn waiting_for_children(&self, job: &QueuedMessage) -> bool {
        job.status == QueueStatus::Completed && self.pending_children(&job.id)
    }

    fn pending_children(&self, id: &str) -> bool {
        self.pending_child_parents().any(|parent| parent == id)
    }

    fn pending_child_parents(&self) -> impl Iterator<Item = &str> {
        self.threads
            .values()
            .flat_map(|q| &q.messages)
            .filter(|child| child.wake_grant.is_some())
            .filter_map(|child| child.parent_task_id.as_deref())
    }

    fn reported(&self, job: &QueuedMessage) -> QueuedMessage {
        let mut result = job.clone();
        if self.waiting_for_children(job) {
            result.status = QueueStatus::WaitingForChildren;
            result.response = None;
            result.output = None;
            result.finished_at = None;
        }
        result
    }

    fn active_task(&self, thread: &str) -> Option<String> {
        self.threads
            .get(thread)
            .and_then(|q| q.messages.iter().find(|m| m.status == QueueStatus::Running))
            .map(|m| m.id.clone())
            .or_else(|| {
                self.threads
                    .values()
                    .flat_map(|q| &q.messages)
                    .find(|m| m.owner == thread && m.delivering_notice)
                    .and_then(|m| m.parent_task_id.clone())
            })
    }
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
        if self.threads.len() + self.child_admissions.len() >= MAX_THREADS
            || (parent != VOICE_OWNER
                && self
                    .threads
                    .keys()
                    .filter(|id| id.as_str() != root && self.root(id) == Ok(root))
                    .count()
                    + self
                        .child_admissions
                        .values()
                        .filter(|entry| self.root(&entry.owner) == Ok(root))
                        .count()
                    >= MAX_DESCENDANTS_PER_ROOT)
        {
            return Err("The orchestration thread limit has been reached".into());
        }
        Ok(())
    }

    fn check_attachment_capacity(&self, bytes: usize) -> Result<(), String> {
        if bytes > 0
            && bytes
                + self
                    .threads
                    .values()
                    .flat_map(|queue| &queue.messages)
                    .chain(
                        self.child_admissions
                            .values()
                            .filter_map(|entry| entry.task.as_ref()),
                    )
                    .map(|message| message.inputs.bytes())
                    .sum::<usize>()
                > 8 * 1024 * 1024
        {
            return Err("Queued attachments have reached the 8 MiB limit".into());
        }
        Ok(())
    }

    fn global_eviction(&self) -> Result<Option<(String, usize)>, String> {
        let total = self
            .threads
            .values()
            .map(|queue| queue.messages.len())
            .sum::<usize>()
            + self
                .child_admissions
                .values()
                .filter(|entry| entry.task.is_some())
                .count();
        if total < MAX_RECORDS {
            return Ok(None);
        }
        self.threads
            .iter()
            .filter_map(|(id, queue)| {
                let (index, finished_at) = queue.oldest_finished(self)?;
                Some((id, index, finished_at))
            })
            .min_by_key(|(_, _, finished_at)| *finished_at)
            .map(|(id, index, _)| Some((id.clone(), index)))
            .ok_or_else(|| "The orchestration queue is full".into())
    }

    fn evict(&mut self, eviction: Option<(String, usize)>) {
        if let Some((thread, index)) = eviction {
            self.threads
                .get_mut(&thread)
                .unwrap()
                .messages
                .remove(index);
        }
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

    fn next_queued_index(&self, thread: &str, bots: Option<&crate::bots::Bots>) -> Option<usize> {
        let messages = &self.threads.get(thread)?.messages;
        if let Some(priority) = messages.iter().position(|message| {
            message.status == QueueStatus::Queued && message.owner == QUESTION_WAKE_OWNER
        }) {
            return Some(priority);
        }
        messages.iter().position(|message| {
            message.status == QueueStatus::Queued
                && !message.automatic_item_bot().is_some_and(|bot_id| {
                    bots.and_then(|bots| bots.store.get_bot(bot_id).ok())
                        .is_some_and(|bot| bot.paused)
                })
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
    active_waiters: Mutex<HashMap<(String, String), usize>>,
    changed: tokio::sync::Notify,
    projection_changed: tokio::sync::watch::Sender<()>,
    // Order a subtree cancellation against in-flight native steering receipts.
    pub(super) steering_effects: tokio::sync::RwLock<()>,
}

pub(crate) struct TaskWaitGuard<'a> {
    queue: &'a OrchestrationQueue,
    key: (String, String),
}

impl Drop for TaskWaitGuard<'_> {
    fn drop(&mut self) {
        let mut waiters = self.queue.active_waiters.lock().unwrap();
        if let Some(count) = waiters.get_mut(&self.key) {
            if *count <= 1 {
                waiters.remove(&self.key);
            } else {
                *count -= 1;
            }
        }
    }
}

impl OrchestrationQueue {
    pub(super) fn update_triage(
        &self,
        id: &str,
        edit: impl FnOnce(&mut ThreadTriage),
    ) -> Result<(), String> {
        let mut state = self.state.lock().unwrap();
        if !state.snapshot.triage.contains_key(id) && state.snapshot.triage.len() >= MAX_THREADS * 4
        {
            return Err("Too many organized threads".into());
        }
        self.commit(&mut state, |snapshot| {
            let marks = snapshot.triage.entry(id.to_owned()).or_default();
            edit(marks);
            if marks.empty() {
                snapshot.triage.remove(id);
            }
        })
    }

    pub(super) fn has_triage(&self, id: &str) -> bool {
        self.state.lock().unwrap().snapshot.triage.contains_key(id)
    }

    pub(super) fn mark_viewed(&self, id: &str) -> Result<bool, String> {
        let mut state = self.state.lock().unwrap();
        if !state.snapshot.triage.get(id).is_some_and(|m| m.unread) {
            return Ok(false);
        }
        self.commit(&mut state, |snapshot| {
            let marks = snapshot.triage.get_mut(id).unwrap();
            marks.unread = false;
            if marks.empty() {
                snapshot.triage.remove(id);
            }
            true
        })
    }

    pub(super) fn triage_status(
        &self,
        thread: &super::types::Conversation,
        active: bool,
    ) -> serde_json::Value {
        let state = self.state.lock().unwrap();
        let marks = state.snapshot.triage.get(&thread.id);
        let settled = marks
            .and_then(|m| m.settled.as_ref())
            .is_some_and(|settled| {
                let last = thread.messages.iter().rposition(|m| m.role == "user");
                let pending = state.snapshot.threads.get(&thread.id).is_some_and(|q| {
                    q.messages
                        .iter()
                        .any(|m| m.status.is_pending() || state.snapshot.waiting_for_children(m))
                });
                !active
                    && !pending
                    && last.map(|i| &thread.messages[i].id) == settled.user.as_ref()
                    && (!settled.after_turn
                        || last.is_some_and(|i| {
                            thread.messages[i + 1..].iter().any(|m| {
                                m.role == "assistant"
                                    && m.stream_outcome.as_deref() == Some("completed")
                            })
                        }))
            });
        serde_json::json!({"settled":settled,"unread":marks.is_some_and(|m|m.unread),"snoozed_until":marks.and_then(|m|m.snoozed_until).filter(|t|*t>now_ms())})
    }
    pub(super) fn batch_item(
        &self,
        owner: &str,
        request: &str,
        digest: &str,
        count: usize,
        index: usize,
    ) -> Result<Option<serde_json::Value>, String> {
        let mut state = self.state.lock().unwrap();
        let existing = state
            .snapshot
            .batches
            .iter()
            .position(|b| b.owner == owner && b.request == request);
        if let Some(at) = existing {
            let batch = &state.snapshot.batches[at];
            if batch.digest != digest || batch.items.len() != count {
                return Err("request_id already refers to a different creation batch".into());
            }
            if let Some(result) = &batch.items[index] {
                return Ok(Some(result.clone()));
            }
        }
        self.commit(&mut state,|snapshot|{
            let at=existing.unwrap_or_else(||{
                if snapshot.batches.len()>=64 {snapshot.batches.remove(0);}
                snapshot.batches.push(CreationBatch{owner:owner.into(),request:request.into(),digest:digest.into(),items:vec![None;count]});
                snapshot.batches.len()-1
            });
            snapshot.batches[at].items[index]=Some(serde_json::json!({"index":index,"status":"interrupted","error":"The outcome of this creation was not recorded. Check the thread list before retrying this item."}));
            None
        })
    }

    pub(super) fn finish_batch_item(
        &self,
        owner: &str,
        request: &str,
        index: usize,
        result: &serde_json::Value,
    ) -> Result<(), String> {
        let mut state = self.state.lock().unwrap();
        let at = state
            .snapshot
            .batches
            .iter()
            .position(|b| b.owner == owner && b.request == request)
            .ok_or("Creation batch missing")?;
        self.commit(&mut state, |snapshot| {
            snapshot.batches[at].items[index] = Some(result.clone())
        })
    }
    pub(super) fn transfers(&self, thread: &str) -> Vec<ContextTransfer> {
        self.state
            .lock()
            .unwrap()
            .snapshot
            .transfers
            .iter()
            .filter(|t| t.source == thread || t.target == thread)
            .cloned()
            .collect()
    }

    pub(super) fn store_transfer(
        &self,
        transfer: ContextTransfer,
    ) -> Result<ContextTransfer, String> {
        let mut state = self.state.lock().unwrap();
        if let Some(existing) = state
            .snapshot
            .transfers
            .iter()
            .find(|t| t.id == transfer.id)
        {
            return Ok(existing.clone());
        }
        if state
            .snapshot
            .transfers
            .iter()
            .any(|t| t.target == transfer.target && t.delivered_to.is_none())
        {
            return Err("The destination already has pending context to consume".into());
        }
        if state.snapshot.transfers.len() >= MAX_THREADS
            && !state
                .snapshot
                .transfers
                .iter()
                .any(|t| t.delivered_to.is_some())
        {
            return Err("Too many pending context transfers".into());
        }
        self.commit(&mut state, |snapshot| {
            if snapshot.transfers.len() >= MAX_THREADS {
                if let Some(index) = snapshot
                    .transfers
                    .iter()
                    .position(|t| t.delivered_to.is_some())
                {
                    snapshot.transfers.remove(index);
                }
            }
            snapshot.transfers.push(transfer.clone());
            transfer
        })
    }

    pub(super) fn consume_transfer(&self, id: &str, message_id: &str) -> Result<(), String> {
        let mut state = self.state.lock().unwrap();
        self.commit(&mut state, |snapshot| {
            if let Some(entry) = snapshot
                .transfers
                .iter_mut()
                .find(|t| t.id == id && t.delivered_to.is_none())
            {
                entry.delivered_to = Some(message_id.to_owned());
                entry.text.clear();
            }
        })
    }
    pub(crate) fn load(directory: &Path) -> Result<Self, String> {
        let path = directory.join(FILE_NAME);
        let mut snapshot = Self::read_snapshot(&path)?;
        let mut recovered = false;
        for message in snapshot
            .threads
            .values_mut()
            .flat_map(|thread| thread.messages.iter_mut())
        {
            // Earlier versions failed a paused item's unclaimed queue entry. A job
            // with no start time has never appended chat input and keeps its original ID.
            if message.status == QueueStatus::Failed
                && message.started_at.is_none()
                && message.automatic_item_bot().is_some()
                && message
                    .error
                    .as_deref()
                    .is_some_and(|error| error.starts_with("Bot ") && error.ends_with(" is paused"))
            {
                message.status = QueueStatus::Queued;
                message.finished_at = None;
                message.error = None;
                recovered = true;
            }
            if matches!(message.status, QueueStatus::Running | QueueStatus::Steering) {
                message.finish(
                    QueueStatus::Interrupted,
                    Some("Kivio stopped before recording this turn's result".into()),
                );
                recovered = true;
            }
            if message.delivering_notice {
                message.delivering_notice = false;
                message.reservation = None;
                recovered = true;
            }
        }
        if recovered {
            Self::persist(&path, &snapshot)?;
        }
        Ok(Self {
            path,
            active_waiters: Default::default(),
            changed: Default::default(),
            projection_changed: tokio::sync::watch::channel(()).0,
            steering_effects: Default::default(),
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

    fn read_snapshot(path: &Path) -> Result<Snapshot, String> {
        match fs::read(path) {
            Ok(raw) => serde_json::from_slice(&raw)
                .map_err(|error| format!("Decode orchestration queue: {error}")),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(Snapshot::default()),
            Err(error) => Err(format!("Read orchestration queue: {error}")),
        }
    }

    pub(crate) fn reconcile_restored_bot_mail(root: &Path, retained: &Path) -> Result<(), String> {
        let path = root.join("orchestration").join(FILE_NAME);
        let raw = match fs::read(&path) {
            Ok(raw) => raw,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(format!("Read pre-restore orchestration queue: {error}")),
        };
        let old_queue = retained.join(FILE_NAME);
        let mut snapshot: Snapshot = match serde_json::from_slice(&raw) {
            Ok(snapshot) => snapshot,
            Err(error) => {
                eprintln!("Retaining the unreadable pre-restore orchestration queue: {error}");
                fs::rename(path, old_queue).map_err(|error| error.to_string())?;
                return Ok(());
            }
        };
        let mut changed = false;
        for thread in snapshot.threads.values_mut() {
            let old_len = thread.messages.len();
            thread.messages.retain(|message| {
                message.owner != super::orchestration::BOT_EVENT_OWNER
                    || !message.request.as_ref().is_some_and(|request| {
                        request
                            .id
                            .starts_with(super::orchestration::BOT_PEER_REQUEST_PREFIX)
                    })
            });
            changed |= thread.messages.len() != old_len;
        }
        if changed {
            if !old_queue.try_exists().map_err(|error| error.to_string())? {
                super::storage::atomic_write_bytes(
                    &old_queue,
                    &raw,
                    "pre-restore orchestration queue",
                )?;
            }
            Self::persist(&path, &snapshot)?;
        }
        Ok(())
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
        self.changed.notify_waiters();
        self.projection_changed.send_replace(());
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
        if state.snapshot.child_admissions.contains_key(child) {
            return Err("This thread has an active creation admission".into());
        }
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

    pub(super) fn preflight_child_task(
        &self,
        owner: &str,
        request_id: Option<&str>,
        inputs: &DeliveryInputs,
    ) -> Result<(), String> {
        inputs.validate()?;
        let state = self.state.lock().unwrap();
        if request_id.is_some_and(|id| {
            state.snapshot.child_admissions.values().any(|entry| {
                entry.owner == owner
                    && entry
                        .task
                        .as_ref()
                        .and_then(|task| task.request.as_ref())
                        .is_some_and(|request| request.id == id)
            })
        }) {
            return Ok(());
        }
        state.snapshot.check_attachment_capacity(inputs.bytes())?;
        state.snapshot.global_eviction()?;
        Ok(())
    }

    pub(super) fn has_child_admission(&self, owner: &str, request_id: Option<&str>) -> bool {
        let state = self.state.lock().unwrap();
        request_id.is_some_and(|id| {
            state.snapshot.child_admissions.values().any(|entry| {
                entry.owner == owner
                    && entry
                        .task
                        .as_ref()
                        .and_then(|task| task.request.as_ref())
                        .is_some_and(|request| request.id == id)
            })
        })
    }

    pub(super) fn admit_child(
        &self,
        owner: &str,
        scope: &str,
        workspace: Option<String>,
        task: Option<ChildTask>,
    ) -> Result<AdmittedChild, String> {
        if let Some(task) = &task {
            Self::validate_submission(&task.text, task.request_id.as_deref())?;
            task.inputs.validate()?;
        }
        let mut state = self.state.lock().unwrap();
        if let Some((task, request_id)) = task
            .as_ref()
            .and_then(|task| task.request_id.as_deref().map(|id| (task, id)))
        {
            if let Some((id, admission, previous)) = state
                .snapshot
                .child_admissions
                .iter()
                .filter(|(_, admission)| admission.owner == owner)
                .filter_map(|(id, admission)| Some((id, admission, admission.task.as_ref()?)))
                .find(|(_, _, message)| {
                    message
                        .request
                        .as_ref()
                        .is_some_and(|request| request.id == request_id)
                })
            {
                if admission.scope != scope
                    || admission.workspace != workspace
                    || !previous.matches_original_text(&task.text)
                    || !previous.matches_inputs(&task.inputs)
                    || previous.delegation_options() != Some(task.options.as_str())
                {
                    return Err("request_id already refers to a different child preparation".into());
                }
                return Ok(AdmittedChild {
                    id: id.clone(),
                    recovering: true,
                });
            }
        }
        state.snapshot.check_thread_capacity(owner)?;
        let id = format!("conv_{}", Uuid::new_v4());
        let eviction = match &task {
            Some(task) => {
                state
                    .snapshot
                    .check_attachment_capacity(task.inputs.bytes())?;
                state.snapshot.global_eviction()?
            }
            None => None,
        };
        let message = task.map(|task| {
            let mut message = QueuedMessage::new(
                &state.snapshot,
                owner,
                &id,
                &task.text,
                task.request_id.as_deref(),
                None,
                QueueStatus::Queued,
                true,
                task.wake_grant,
                Some(task.options),
                task.inputs,
            );
            message.dispatch = task.dispatch;
            message
        });
        self.commit(&mut state, |snapshot| {
            snapshot.evict(eviction);
            snapshot.child_admissions.insert(
                id.clone(),
                ChildAdmission {
                    owner: owner.to_owned(),
                    scope: scope.to_owned(),
                    workspace,
                    task: message,
                },
            );
        })?;
        Ok(AdmittedChild {
            id,
            recovering: false,
        })
    }

    pub(super) fn publish_child(
        &self,
        admission: &AdmittedChild,
        target_scope: Option<String>,
        voice_scope: Option<String>,
    ) -> Result<Option<QueuedMessage>, String> {
        let mut state = self.state.lock().unwrap();
        if state.snapshot.threads.contains_key(&admission.id)
            || !state.snapshot.child_admissions.contains_key(&admission.id)
        {
            return Err("The child preparation changed before delivery".into());
        }
        self.commit(&mut state, |snapshot| {
            let mut entry = snapshot.child_admissions.remove(&admission.id).unwrap();
            if let Some(message) = &mut entry.task {
                message.voice_scope = voice_scope;
            }
            let result = entry.task.clone();
            snapshot.threads.insert(
                admission.id.clone(),
                ThreadQueue {
                    owner: entry.owner,
                    scope: entry.scope,
                    target_scope,
                    messages: entry.task.into_iter().collect(),
                },
            );
            result
        })
    }

    pub(super) fn discard_child_admission(&self, admission: &AdmittedChild) -> Result<(), String> {
        let mut state = self.state.lock().unwrap();
        self.commit(&mut state, |snapshot| {
            snapshot.child_admissions.remove(&admission.id);
        })
    }

    #[cfg(test)]
    pub(crate) fn fill_attachment_quota_for_test(&self) {
        use super::orchestration::inputs::UploadedFile;

        let owner = "conv_quota_fixture_owner";
        let child = "conv_quota_fixture_child";
        self.register_scoped_thread(owner, child, "", None).unwrap();
        let inputs = DeliveryInputs {
            attachments: (0..4)
                .map(|index| UploadedFile {
                    name: format!("attachment-{index}.txt"),
                    data_base64: "A".repeat(512 * 1024),
                })
                .collect(),
            output_schema: None,
        };
        for _ in 0..4 {
            self.save_with_inputs(
                owner,
                child,
                "Fill test capacity",
                None,
                None,
                QueueStatus::Queued,
                false,
                None,
                None,
                inputs.clone(),
            )
            .unwrap();
        }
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
                .filter(|id| {
                    threads.len() + state.snapshot.child_admissions.len() >= MAX_THREADS
                        || state.snapshot.root(id) == Ok(root)
                })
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

    pub(crate) fn delegation_owners(&self) -> BTreeMap<String, String> {
        let state = self.state.lock().unwrap();
        let snapshot = &state.snapshot;
        snapshot
            .threads
            .iter()
            .filter(|(_, thread)| thread.owner != VOICE_OWNER && thread.delegation().is_some())
            .map(|(child, thread)| (child.clone(), thread.owner.clone()))
            .chain(
                snapshot
                    .child_admissions
                    .iter()
                    .filter(|(_, admission)| {
                        admission.owner != VOICE_OWNER
                            && admission
                                .task
                                .as_ref()
                                .is_some_and(QueuedMessage::is_delegation)
                    })
                    .map(|(child, admission)| (child.clone(), admission.owner.clone())),
            )
            .collect()
    }

    /// Returns all transitive delegated child conversations owned by `roots`,
    /// ordered deepest-first so deleting children before their parent cannot
    /// expose surviving descendants if deletion fails partway through.
    pub(crate) fn delegated_descendants(&self, roots: &[String]) -> Vec<String> {
        let owners = self.delegation_owners();
        if owners.is_empty() || roots.is_empty() {
            return Vec::new();
        }
        let mut by_owner: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
        for (child, owner) in &owners {
            by_owner
                .entry(owner.as_str())
                .or_default()
                .push(child.as_str());
        }
        let mut visited: HashSet<&str> = roots.iter().map(String::as_str).collect();
        let mut frontier: Vec<&str> = roots.iter().map(String::as_str).collect();
        let mut ordered = Vec::new();
        while !frontier.is_empty() {
            let mut next = Vec::new();
            for parent in frontier {
                if let Some(children) = by_owner.get(parent) {
                    for &child in children {
                        if visited.insert(child) {
                            ordered.push(child.to_owned());
                            next.push(child);
                        }
                    }
                }
            }
            frontier = next;
        }
        ordered.reverse();
        ordered
    }

    pub(crate) fn cancel_conversations_for_deletion(
        &self,
        ids: &HashSet<String>,
    ) -> Result<Vec<(String, String)>, String> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let mut state = self.state.lock().unwrap();
        let has_changes = {
            let snapshot = &state.snapshot;
            snapshot
                .child_admissions
                .iter()
                .any(|(child, admission)| ids.contains(child) || ids.contains(&admission.owner))
                || snapshot.threads.iter().any(|(thread, queue)| {
                    let thread_removed = ids.contains(thread);
                    queue.messages.iter().any(|message| {
                        let affected = thread_removed || ids.contains(&message.owner);
                        affected
                            && (message.wake_grant.is_some()
                                || message.delivering_notice
                                || (thread_removed
                                    && (message.status.is_pending()
                                        || snapshot.waiting_for_children(message))))
                    })
                })
        };
        if !has_changes {
            return Ok(Vec::new());
        }
        self.commit(&mut state, |snapshot| {
            let mut reservations = Vec::new();
            let waiting: HashSet<_> = snapshot
                .threads
                .values()
                .flat_map(|q| &q.messages)
                .filter(|m| m.wake_grant.is_some())
                .filter_map(|m| m.parent_task_id.clone())
                .collect();
            snapshot
                .child_admissions
                .retain(|child, admission| !ids.contains(child) && !ids.contains(&admission.owner));
            for (thread, queue) in &mut snapshot.threads {
                let thread_removed = ids.contains(thread);
                for message in &mut queue.messages {
                    let owner_removed = ids.contains(&message.owner);
                    if !thread_removed && !owner_removed {
                        continue;
                    }
                    message.wake_grant = None;
                    if message.delivering_notice {
                        if let Some(token) = message.reservation.take() {
                            reservations.push((message.owner.clone(), token));
                        }
                        message.delivering_notice = false;
                    }
                    if thread_removed
                        && (message.status.is_pending() || waiting.contains(&message.id))
                    {
                        message.finish(QueueStatus::Cancelled, None);
                        if let Some(reservation) = message.reservation.take() {
                            reservations.push((message.thread_id.clone(), reservation));
                        }
                    }
                }
            }
            reservations
        })
    }

    pub(crate) fn forget_conversations(&self, ids: &HashSet<String>) -> Result<(), String> {
        if ids.is_empty() {
            return Ok(());
        }
        let mut state = self.state.lock().unwrap();
        let has_changes = {
            let snapshot = &state.snapshot;
            ids.iter().any(|id| {
                snapshot.threads.contains_key(id)
                    || snapshot.child_admissions.contains_key(id)
                    || snapshot.triage.contains_key(id)
            }) || snapshot
                .child_admissions
                .values()
                .any(|admission| ids.contains(&admission.owner))
                || snapshot
                    .transfers
                    .iter()
                    .any(|t| ids.contains(&t.source) || ids.contains(&t.target))
                || snapshot.batches.iter().any(|b| ids.contains(&b.owner))
                || snapshot.threads.values().any(|q| {
                    q.messages.iter().any(|m| {
                        ids.contains(&m.owner) && (m.wake_grant.is_some() || m.delivering_notice)
                    })
                })
        };
        if !has_changes {
            return Ok(());
        }
        self.commit(&mut state, |snapshot| {
            snapshot.threads.retain(|id, _| !ids.contains(id));
            snapshot
                .child_admissions
                .retain(|child, admission| !ids.contains(child) && !ids.contains(&admission.owner));
            snapshot
                .transfers
                .retain(|t| !ids.contains(&t.source) && !ids.contains(&t.target));
            snapshot.batches.retain(|b| !ids.contains(&b.owner));
            snapshot.triage.retain(|id, _| !ids.contains(id));
            for message in snapshot
                .threads
                .values_mut()
                .flat_map(|q| &mut q.messages)
                .filter(|m| ids.contains(&m.owner))
            {
                message.wake_grant = None;
                message.delivering_notice = false;
                message.reservation = None;
            }
        })
    }

    pub(super) fn pending_delegation_parents(&self) -> BTreeSet<String> {
        let state = self.state.lock().unwrap();
        let snapshot = &state.snapshot;
        let waiting = snapshot.pending_child_parents().collect::<HashSet<_>>();
        snapshot
            .threads
            .values()
            .filter(|thread| {
                thread.owner != VOICE_OWNER
                    && thread
                        .delegation_turns(&waiting)
                        .is_some_and(|(_, task)| task.projected_status(&waiting).is_pending())
            })
            .map(|thread| thread.owner.clone())
            .collect()
    }

    pub(super) fn delegation_projection(
        &self,
        conversation: &str,
    ) -> (Option<DelegationOrigin>, Vec<DelegationSummary>) {
        let state = self.state.lock().unwrap();
        let snapshot = &state.snapshot;
        let parent = snapshot
            .threads
            .get(conversation)
            .filter(|thread| thread.owner != VOICE_OWNER)
            .map(|thread| DelegationOrigin {
                thread_id: thread.owner.clone(),
                agent_id: thread
                    .delegation()
                    .and_then(|message| message.dispatch.as_ref()?.source_agent_id.clone()),
            });
        let waiting = snapshot.pending_child_parents().collect::<HashSet<_>>();
        let mut children: Vec<_> = snapshot
            .threads
            .values()
            .filter(|thread| thread.owner == conversation)
            .filter_map(|thread| thread.delegation_turns(&waiting))
            .map(|(message, current)| DelegationSummary {
                task_id: message.id.clone(),
                current_task_id: current.id.clone(),
                thread_id: message.thread_id.clone(),
                parent_message_id: message
                    .dispatch
                    .as_ref()
                    .map(|origin| origin.message_id.clone()),
                title: message.text.chars().take(120).collect(),
                created_at: message.created_at,
                turn: DelegationTurn::from_message(current, &waiting),
                original_turn: (message.id != current.id)
                    .then(|| DelegationTurn::from_message(message, &waiting)),
            })
            .collect();
        children.sort_by(|a, b| (a.created_at, &a.task_id).cmp(&(b.created_at, &b.task_id)));
        (parent, children)
    }

    pub(super) fn contains_thread(&self, thread: &str) -> bool {
        self.state
            .lock()
            .unwrap()
            .snapshot
            .threads
            .contains_key(thread)
    }

    pub(super) fn reserve_steer(&self, owner: &str, id: &str) -> Result<QueuedMessage, String> {
        let mut state = self.state.lock().unwrap();
        let (thread, index) = state.snapshot.message_location(owner, id)?;
        state.snapshot.threads[&thread].messages[index].require_queued()?;
        if !state.snapshot.threads[&thread].messages[index]
            .inputs
            .empty()
        {
            return Err(
                "A message carrying files or an output schema must run as a new turn".into(),
            );
        }
        self.commit(&mut state, |snapshot| {
            let message = &mut snapshot.threads.get_mut(&thread).unwrap().messages[index];
            message.status = QueueStatus::Steering;
            message.updated_at = now_ms();
            message.clone()
        })
    }

    pub(super) fn settle_steer(
        &self,
        owner: &str,
        id: &str,
        status: QueueStatus,
        error: Option<String>,
        followup_wake_grant: Option<String>,
    ) -> Result<QueuedMessage, String> {
        let mut state = self.state.lock().unwrap();
        let (thread, index) = state.snapshot.message_location(owner, id)?;
        let message = &state.snapshot.threads[&thread].messages[index];
        if message.status != QueueStatus::Steering {
            return Ok(message.clone());
        }
        self.commit(&mut state, |snapshot| {
            let parent_task_id = snapshot.active_task(owner);
            let message = &mut snapshot.threads.get_mut(&thread).unwrap().messages[index];
            if status == QueueStatus::Queued {
                message.status = status;
                message.updated_at = now_ms();
                if let Some(grant) = followup_wake_grant {
                    message.delegated = true;
                    message.wake_grant = Some(grant);
                    if message.parent_task_id.is_none() {
                        message.parent_task_id = parent_task_id;
                    }
                }
            } else {
                message.finish(status, error);
            }
            message.clone()
        })
    }

    pub(crate) fn check_delegation_depth(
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

    /// A restarted/deferred direct delivery may reuse its message ID after its previous
    /// execution has terminated. Active jobs retain exclusive ownership of the ID.
    pub(crate) fn release_finished_direct_attempt(&self, id: &str) -> Result<(), String> {
        if !id.starts_with(crate::bots::direct::PREFIX) {
            return Err("Invalid direct message id".into());
        }
        let mut state = self.state.lock().unwrap();
        let Some(job) = state.snapshot.request(
            super::orchestration::BOT_EVENT_OWNER,
            &format!("bot-peer:{id}"),
        ) else {
            return Ok(());
        };
        if job.status.is_pending() {
            return Err("上一次投递仍在执行".into());
        }
        let thread = job.thread_id.clone();
        self.commit(&mut state, |snapshot| {
            snapshot
                .threads
                .get_mut(&thread)
                .unwrap()
                .messages
                .retain(|m| m.id != id);
        })
    }

    pub(crate) fn lookup_request(&self, owner: &str, request_id: &str) -> Option<QueuedMessage> {
        self.state
            .lock()
            .unwrap()
            .snapshot
            .request(owner, request_id)
            .cloned()
    }

    #[cfg(test)]
    fn save_enqueued(
        &self,
        owner: &str,
        thread: &str,
        text: &str,
        request_id: Option<&str>,
    ) -> Result<QueuedMessage, String> {
        self.save_submission(
            owner,
            thread,
            text,
            request_id,
            None,
            QueueStatus::Queued,
            false,
            None,
        )
        .map(|(message, _)| message)
    }

    #[cfg(test)]
    pub(super) fn save_submission(
        &self,
        owner: &str,
        thread: &str,
        text: &str,
        request_id: Option<&str>,
        voice_scope: Option<String>,
        initial_status: QueueStatus,
        delegated: bool,
        wake_grant: Option<String>,
    ) -> Result<(QueuedMessage, bool), String> {
        self.save_with_inputs(
            owner,
            thread,
            text,
            request_id,
            voice_scope,
            initial_status,
            delegated,
            wake_grant,
            None,
            DeliveryInputs::default(),
        )
    }

    pub(super) fn save_with_inputs(
        &self,
        owner: &str,
        thread: &str,
        text: &str,
        request_id: Option<&str>,
        voice_scope: Option<String>,
        initial_status: QueueStatus,
        delegated: bool,
        wake_grant: Option<String>,
        delegation_options: Option<String>,
        inputs: DeliveryInputs,
    ) -> Result<(QueuedMessage, bool), String> {
        Self::validate_submission(text, request_id)?;
        inputs.validate()?;
        let mut state = self.state.lock().unwrap();
        if state.snapshot.child_admissions.contains_key(thread) {
            return Err("The thread workspace is still being prepared".into());
        }
        let queue = if voice_scope.is_some() {
            let queue = state.snapshot.threads.get(thread);
            if queue.is_none() {
                state.snapshot.check_thread_capacity(VOICE_OWNER)?;
            }
            queue
        } else {
            Some(state.snapshot.thread(owner, thread)?)
        };
        if let Some(existing) = request_id.and_then(|id| state.snapshot.request(owner, id)) {
            return if existing.thread_id == thread
                && existing.matches_original_text(text)
                && existing.matches_inputs(&inputs)
                && existing.delegation_options() == delegation_options.as_deref()
            {
                Ok((existing.clone(), false))
            } else {
                Err("request_id already refers to a different message".into())
            };
        }
        state.snapshot.check_attachment_capacity(inputs.bytes())?;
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
        let evict = if let Some(queue) =
            queue.filter(|queue| queue.messages.len() - pending >= MAX_HISTORY_PER_THREAD)
        {
            Some(
                queue
                    .oldest_finished(&state.snapshot)
                    .map(|(index, _)| (thread.to_string(), index))
                    .ok_or("Pending completion notifications fill the thread history")?,
            )
        } else {
            state.snapshot.global_eviction()?
        };
        let message = QueuedMessage::new(
            &state.snapshot,
            owner,
            thread,
            text,
            request_id,
            voice_scope,
            initial_status,
            delegated,
            wake_grant,
            delegation_options,
            inputs,
        );
        self.commit(&mut state, |snapshot| {
            snapshot.evict(evict);
            snapshot
                .threads
                .entry(thread.into())
                .or_insert_with(|| ThreadQueue {
                    owner: VOICE_OWNER.into(),
                    scope: String::new(),
                    target_scope: None,
                    messages: Vec::new(),
                })
                .messages
                .push(message.clone());
            (message, true)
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

    pub(crate) fn list_submitted(&self, owner: &str, thread: &str) -> Vec<QueuedMessage> {
        let state = self.state.lock().unwrap();
        state
            .snapshot
            .threads
            .get(thread)
            .into_iter()
            .flat_map(|queue| &queue.messages)
            .filter(|message| message.owner == owner)
            .cloned()
            .collect()
    }

    pub(crate) fn sender_thread_id(&self, thread: &str, message_id: &str) -> Option<String> {
        let state = self.state.lock().unwrap();
        let owner = &state
            .snapshot
            .threads
            .get(thread)?
            .messages
            .iter()
            .find(|message| message.id == message_id)?
            .owner;
        (!owner.starts_with('@')).then(|| owner.clone())
    }

    pub(crate) fn should_create_followup_delegation(&self, owner: &str, thread: &str) -> bool {
        let state = self.state.lock().unwrap();
        let Some(queue) = state
            .snapshot
            .threads
            .get(thread)
            .filter(|q| q.owner == owner && q.delegation().is_some())
        else {
            return false;
        };
        !queue.messages.iter().any(|m| {
            m.owner == owner && (m.status.is_pending() || state.snapshot.waiting_for_children(m))
        })
    }

    pub(crate) fn acknowledge_completed_child_on_read(
        &self,
        parent: &str,
        child_thread: &str,
    ) -> Result<bool, String> {
        let ids: Vec<String> = {
            let state = self.state.lock().unwrap();
            let Some(queue) = state
                .snapshot
                .threads
                .get(child_thread)
                .filter(|q| q.owner == parent)
            else {
                return Ok(false);
            };
            queue
                .messages
                .iter()
                .filter(|m| {
                    m.owner == parent
                        && !m.status.is_pending()
                        && m.wake_grant.is_some()
                        && !m.delivering_notice
                        && !m.response_truncated
                        && !state.snapshot.waiting_for_children(m)
                })
                .map(|m| m.id.clone())
                .collect()
        };
        let mut acked = false;
        for id in ids {
            let _ = self.acknowledge(parent, &id)?;
            acked = true;
        }
        Ok(acked)
    }

    pub(crate) fn has_pending_delegated_work(&self, thread: &str) -> bool {
        let state = self.state.lock().unwrap();
        let own_pending = state.snapshot.threads.get(thread).is_some_and(|q| {
            q.messages
                .iter()
                .any(|m| m.status.is_pending() || state.snapshot.waiting_for_children(m))
        });
        if own_pending {
            return true;
        }
        state.snapshot.threads.values().any(|q| {
            q.owner == thread
                && q.messages.iter().any(|m| {
                    m.owner == thread
                        && (m.status.is_pending()
                            || m.wake_grant.is_some()
                            || m.delivering_notice
                            || state.snapshot.waiting_for_children(m))
                })
        })
    }

    pub(crate) fn owes_structured_output(&self, thread: &str) -> bool {
        self.has_active_output_schema(thread)
    }

    pub(crate) fn latest_submitted_output(&self, thread: &str) -> Option<serde_json::Value> {
        let state = self.state.lock().unwrap();
        state
            .snapshot
            .threads
            .get(thread)?
            .messages
            .iter()
            .rev()
            .find_map(|m| m.output.as_ref().map(|o| o.value.clone()))
    }

    pub(crate) fn guard_task_wait(&self, owner: &str, task_id: &str) -> TaskWaitGuard<'_> {
        let key = (owner.to_owned(), task_id.to_owned());
        *self
            .active_waiters
            .lock()
            .unwrap()
            .entry(key.clone())
            .or_insert(0) += 1;
        TaskWaitGuard { queue: self, key }
    }

    pub(crate) fn has_active_waiter(&self, owner: &str, task_id: &str) -> bool {
        self.active_waiters
            .lock()
            .unwrap()
            .get(&(owner.to_owned(), task_id.to_owned()))
            .copied()
            .unwrap_or(0)
            > 0
    }

    pub(crate) fn get(&self, owner: &str, id: &str) -> Result<QueuedMessage, String> {
        let state = self.state.lock().unwrap();
        let (thread, index) = state.snapshot.message_location(owner, id)?;
        Ok(state
            .snapshot
            .reported(&state.snapshot.threads[&thread].messages[index]))
    }

    pub(crate) fn is_delegation_ref_active(&self, owner: &str, target_ref: &str) -> bool {
        if let Ok(msg) = self.get(owner, target_ref) {
            if msg.status.is_pending() {
                return true;
            }
        }
        if let Ok(msgs) = self.list(owner, target_ref) {
            if msgs.iter().any(|m| m.status.is_pending()) {
                return true;
            }
        }
        false
    }

    pub(crate) fn delegation_thread_id(&self, target_ref: &str) -> Option<String> {
        let trimmed = target_ref.trim();
        if trimmed.is_empty() {
            return None;
        }
        if trimmed.starts_with("conv_") {
            return Some(trimmed.to_string());
        }
        let state = self.state.lock().unwrap();
        for (thread_id, record) in &state.snapshot.threads {
            if record.messages.iter().any(|m| m.id == trimmed) {
                return Some(thread_id.clone());
            }
        }
        None
    }

    pub(crate) fn pending_owned_delegation(
        &self,
        owner: &str,
        child_thread: &str,
    ) -> Option<(String, bool)> {
        let state = self.state.lock().unwrap();
        let queue = state
            .snapshot
            .threads
            .get(child_thread)
            .filter(|q| q.owner == owner)?;
        queue
            .messages
            .iter()
            .rev()
            .find(|m| {
                m.owner == owner
                    && m.is_delegation()
                    && (m.status.is_pending() || state.snapshot.waiting_for_children(m))
            })
            .map(|m| (m.id.clone(), m.wakes_parent()))
    }

    pub(crate) async fn wait_until(
        &self,
        deadline: tokio::time::Instant,
        mut predicate: impl FnMut() -> bool,
    ) -> bool {
        loop {
            let changed = self.changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            if predicate() {
                return true;
            }
            if tokio::time::timeout_at(deadline, changed).await.is_err() {
                return predicate();
            }
        }
    }

    pub(crate) async fn wait(
        &self,
        owner: &str,
        id: &str,
        timeout: std::time::Duration,
    ) -> Result<QueuedMessage, String> {
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            let changed = self.changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            let message = self.get(owner, id)?;
            if !message.status.is_pending() {
                return Ok(message);
            }
            if tokio::time::timeout_at(deadline, changed).await.is_err() {
                return self.get(owner, id);
            }
        }
    }

    pub(super) fn acknowledge(&self, owner: &str, id: &str) -> Result<QueuedMessage, String> {
        let mut state = self.state.lock().unwrap();
        let (thread, index) = state.snapshot.message_location(owner, id)?;
        let message = &state.snapshot.threads[&thread].messages[index];
        if message.status.is_pending()
            || message.wake_grant.is_none()
            || message.delivering_notice
            || state.snapshot.waiting_for_children(message)
        {
            return Ok(state.snapshot.reported(message));
        }
        self.commit(&mut state, |snapshot| {
            let message = &mut snapshot.threads.get_mut(&thread).unwrap().messages[index];
            message.wake_grant = None;
            let result = message.clone();
            // Another turn may explicitly collect the last child instead of receiving a notice.
            if let Some(parent_id) = result
                .parent_task_id
                .as_deref()
                .filter(|id| !snapshot.pending_children(id))
            {
                if let Some(parent) = snapshot.threads.get_mut(owner).and_then(|q| {
                    q.messages.iter_mut().find(|m| {
                        m.id == parent_id
                            && m.status == QueueStatus::Completed
                            && m.inputs.output_schema.is_some()
                    })
                }) {
                    let text = parent.response.take().unwrap_or_default();
                    parent.finish_reply(text, false);
                }
            }
            result
        })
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

    pub(super) fn subtree(&self, root: &str) -> Result<Vec<(String, String)>, String> {
        let state = self.state.lock().unwrap();
        let mut links = vec![];
        for (id, q) in &state.snapshot.threads {
            if state
                .snapshot
                .ancestors(id)?
                .iter()
                .any(|ancestor| ancestor.owner == root)
            {
                links.push((q.owner.clone(), id.clone()));
            }
        }
        Ok(links)
    }

    pub(super) fn cancel_task(
        &self,
        owner: &str,
        id: &str,
        links: &[(String, String)],
    ) -> Result<(QueuedMessage, Vec<(String, String)>), String> {
        let mut state = self.state.lock().unwrap();
        let (thread, index) = state.snapshot.message_location(owner, id)?;
        let requested = &state.snapshot.threads[&thread].messages[index];
        if !requested.status.is_pending() && !state.snapshot.waiting_for_children(requested) {
            return Ok((requested.clone(), Vec::new()));
        }
        let delegated = state.snapshot.threads[&thread].messages[index].is_delegation();
        let cancel_thread = |m: &QueuedMessage| {
            m.id == id
                || (delegated
                    && ((m.owner == owner && m.thread_id == thread)
                        || links
                            .iter()
                            .any(|(parent, child)| m.owner == *parent && m.thread_id == *child)))
        };
        self.commit(&mut state, |snapshot| {
            let mut reservations = vec![];
            let mut cancelled_task_ids = HashSet::new();
            let waiting: HashSet<_> = snapshot
                .threads
                .values()
                .flat_map(|q| &q.messages)
                .filter(|m| m.wake_grant.is_some())
                .filter_map(|m| m.parent_task_id.clone())
                .collect();
            for message in snapshot
                .threads
                .values_mut()
                .flat_map(|q| &mut q.messages)
                .filter(|m| cancel_thread(m))
            {
                cancelled_task_ids.insert(message.id.clone());
                message.wake_grant = None;
                if message.delivering_notice {
                    if let Some(token) = message.reservation.take() {
                        reservations.push((message.owner.clone(), token));
                    }
                    message.delivering_notice = false;
                }
                if message.status.is_pending() || waiting.contains(&message.id) {
                    message.finish(QueueStatus::Cancelled, None);
                    if let Some(reservation) = message.reservation.take() {
                        reservations.push((message.thread_id.clone(), reservation));
                    }
                }
            }
            for message in snapshot.threads.values_mut().flat_map(|q| &mut q.messages) {
                if message.status == QueueStatus::Queued
                    && message
                        .question_wake_parts()
                        .is_some_and(|(_, _, task_id, _)| cancelled_task_ids.contains(task_id))
                {
                    message.finish(QueueStatus::Cancelled, None);
                }
            }
            (
                snapshot.threads[&thread].messages[index].clone(),
                reservations,
            )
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
        let mut projection_changed = self.projection_changed.subscribe();
        let app_for_projection = app.clone();
        tauri::async_runtime::spawn(async move {
            while projection_changed.changed().await.is_ok() {
                let parents = app_for_projection
                    .state::<Self>()
                    .pending_delegation_parents();
                let _ = app_for_projection.emit("chat-delegation-changed", parents);
            }
        });
        let (threads, interrupted_direct) = {
            let state = self.state.lock().unwrap();
            let queues = &state.snapshot.threads;
            let threads: Vec<_> = queues.keys().cloned().collect();
            let interrupted_direct: Vec<_> = queues
                .values()
                .flat_map(|q| &q.messages)
                .filter(|job| {
                    job.owner == super::orchestration::BOT_EVENT_OWNER
                        && job.id.starts_with(crate::bots::direct::PREFIX)
                        && job.status == QueueStatus::Interrupted
                })
                .cloned()
                .collect();
            (threads, interrupted_direct)
        };
        if let Some(bots) = crate::bots::try_service(app) {
            for job in interrupted_direct {
                if let Err(error) = crate::bots::direct::settle_round(&bots.store, &job) {
                    eprintln!("[bots] recover direct round: {error}");
                }
            }
        }
        for thread in threads {
            self.start_worker(app, &thread);
        }
        self.wake_parents(app);
    }

    pub(super) fn notify_conversation_metadata_changed(&self, id: &str) {
        let state = self.state.lock().unwrap();
        let threads = &state.snapshot.threads;
        if threads.contains_key(id) || threads.values().any(|thread| thread.owner == id) {
            self.projection_changed.send_replace(());
        }
    }

    pub(crate) fn on_child_question_requested(
        &self,
        app: &AppHandle,
        child_thread_id: &str,
        _run_id: &str,
        interaction_id: &str,
    ) {
        let candidate = {
            let mut state = self.state.lock().unwrap();
            let Some(queue) = state
                .snapshot
                .threads
                .get(child_thread_id)
                .filter(|q| q.owner != VOICE_OWNER)
            else {
                return;
            };
            let parent_id = queue.owner.clone();
            let Some(task) = queue
                .messages
                .iter()
                .find(|m| m.owner == parent_id && m.is_delegation() && m.status.is_pending())
            else {
                return;
            };
            let task_id = task.id.clone();
            let wake_grant = task.wake_grant.clone();
            let worker = format!("qwake:{parent_id}:{interaction_id}");
            if !state.workers.insert(worker.clone()) {
                return;
            }
            Some((parent_id, task_id, wake_grant, worker))
        };
        let Some((parent_id, task_id, wake_grant, worker)) = candidate else {
            return;
        };
        if self.has_active_waiter(&parent_id, &task_id) {
            self.state.lock().unwrap().workers.remove(&worker);
            return;
        }
        let app = app.clone();
        let child_thread = child_thread_id.to_owned();
        let interaction = interaction_id.to_owned();
        tauri::async_runtime::spawn(async move {
            let queue = app.state::<OrchestrationQueue>();
            let result = queue
                .deliver_question_wake(
                    &app,
                    &parent_id,
                    &child_thread,
                    &task_id,
                    &interaction,
                    wake_grant,
                )
                .await;
            queue.state.lock().unwrap().workers.remove(&worker);
            if let Err(error) = result {
                eprintln!(
                    "Cannot deliver delegated question wake {interaction} to {parent_id}: {error}"
                );
            }
        });
    }

    async fn deliver_question_wake(
        &self,
        app: &AppHandle,
        parent: &str,
        child_thread: &str,
        task_id: &str,
        interaction_id: &str,
        wake_grant: Option<String>,
    ) -> Result<(), String> {
        if self.has_active_waiter(parent, task_id) {
            return Ok(());
        }
        let app_state = app.state::<crate::state::AppState>();
        if !app_state
            .chat_interactions()
            .is_public_question_pending(interaction_id)
        {
            return Ok(());
        }
        let Some(grant) =
            wake_grant.or_else(|| super::orchestration::credential_grant(app, parent))
        else {
            return Ok(());
        };
        let target = super::orchestration::workspace_source(app, parent, Some(&grant), true)?;
        super::orchestration::verify_target(app, self, parent, child_thread)?;
        if parent_turn_stopped_by_user(app, parent, &target)? {
            return Ok(());
        }
        let prompt = format!(
            "Delegated task {task_id} is blocked on a question and cannot continue until it is answered. Read it with kivio_pending_request (action=\"read\", thread_id=\"{child_thread}\", id=\"{interaction_id}\"). Answer it with action=\"respond\" when the answer follows from the task or the user's instructions; otherwise ask the user, then answer it. If it is no longer pending, it was answered or dismissed."
        );
        let steer_id = question_wake_message_id(parent, interaction_id);
        if try_confirmed_mailbox_steer(app, parent, &steer_id, &prompt).await {
            return Ok(());
        }
        if !app_state
            .chat_interactions()
            .is_public_question_pending(interaction_id)
            || self.has_active_waiter(parent, task_id)
        {
            return Ok(());
        }
        if !self.contains_thread(parent) {
            self.reclaim_thread_capacity(app, VOICE_OWNER).await?;
        }
        let request = format!("question-wake:{parent}:{interaction_id}");
        let scope =
            format!("{QUESTION_SCOPE_PREFIX}{grant}:{child_thread}:{task_id}:{interaction_id}");
        let _ = self.save_with_inputs(
            QUESTION_WAKE_OWNER,
            parent,
            &prompt,
            Some(&request),
            Some(scope),
            QueueStatus::Queued,
            false,
            None,
            None,
            Default::default(),
        )?;
        self.start_worker(app, parent);
        Ok(())
    }

    pub(crate) fn on_child_question_resolved(&self, _app: &AppHandle, interaction_id: &str) {
        let mut state = self.state.lock().unwrap();
        let has_match = state
            .snapshot
            .threads
            .values()
            .flat_map(|q| &q.messages)
            .any(|m| {
                m.status == QueueStatus::Queued
                    && m.question_wake_parts()
                        .is_some_and(|(_, _, _, qid)| qid == interaction_id)
            });
        if !has_match {
            return;
        }
        let _ = self.commit(&mut state, |snapshot| {
            for message in snapshot.threads.values_mut().flat_map(|q| &mut q.messages) {
                if message.status == QueueStatus::Queued
                    && message
                        .question_wake_parts()
                        .is_some_and(|(_, _, _, qid)| qid == interaction_id)
                {
                    message.finish(QueueStatus::Cancelled, None);
                }
            }
        });
    }

    pub(crate) fn catch_up_after_wait_timeout(
        &self,
        app: &AppHandle,
        _parent: &str,
        child_thread: &str,
    ) {
        let state = app.state::<crate::state::AppState>();
        if let Some(run_id) = state.chat_protocol().single_running_id(child_thread) {
            for question in state.chat_interactions().questions_for_run(&run_id) {
                if let Some(interaction_id) = question["id"].as_str() {
                    self.on_child_question_requested(app, child_thread, &run_id, interaction_id);
                }
            }
        }
        self.wake_parents(app);
    }

    pub(crate) fn wake_parents(&self, app: &AppHandle) {
        let parents: BTreeSet<String> = {
            let state = self.state.lock().unwrap();
            state
                .snapshot
                .threads
                .values()
                .flat_map(|q| &q.messages)
                .filter(|m| {
                    !m.status.is_pending()
                        && m.wake_grant.is_some()
                        && !state.snapshot.waiting_for_children(m)
                        && !self.has_active_waiter(&m.owner, &m.id)
                })
                .map(|m| m.owner.clone())
                .collect()
        };
        let mut state = self.state.lock().unwrap();
        for parent in parents {
            let worker = format!("wake-parent:{parent}");
            if !state.workers.insert(worker.clone()) {
                continue;
            }
            let app = app.clone();
            tauri::async_runtime::spawn(async move {
                let queue = app.state::<OrchestrationQueue>();
                let result = queue.deliver_parent_notices(&app, &parent).await;
                queue.state.lock().unwrap().workers.remove(&worker);
                if let Err(error) = result {
                    eprintln!("Cannot deliver orchestration completion to {parent}: {error}");
                } else {
                    queue.wake_parents(&app);
                }
            });
        }
    }

    fn collect_due_notices(&self, parent: &str) -> Vec<QueuedMessage> {
        let mut due: Vec<QueuedMessage> = {
            let state = self.state.lock().unwrap();
            state
                .snapshot
                .threads
                .values()
                .flat_map(|q| &q.messages)
                .filter(|m| {
                    m.owner == parent
                        && !m.status.is_pending()
                        && m.wake_grant.is_some()
                        && !m.delivering_notice
                        && !state.snapshot.waiting_for_children(m)
                })
                .cloned()
                .collect()
        };
        due.retain(|m| !self.has_active_waiter(parent, &m.id));
        due.sort_by_key(|m| (m.finished_at.unwrap_or(m.created_at), m.id.clone()));
        due
    }

    fn check_job_notice_eligibility(
        &self,
        app: &AppHandle,
        parent: &str,
        target: &super::types::Conversation,
        job: &QueuedMessage,
    ) -> Result<(), String> {
        let grant = job
            .wake_grant
            .as_deref()
            .ok_or("Completion was acknowledged")?;
        super::orchestration::workspace_source(app, parent, Some(grant), true)?;
        super::orchestration::verify_target(app, self, parent, &job.thread_id)?;
        if parent_turn_stopped_by_user(app, parent, target)? {
            return Err("The user stopped the parent turn".into());
        }
        Ok(())
    }

    fn format_completion_wake_prompt(&self, app: &AppHandle, jobs: &[QueuedMessage]) -> String {
        Self::format_completion_wake_prompt_with_titles(jobs, |thread_id| {
            super::storage::load_conversation(app, thread_id)
                .ok()
                .map(|c| c.title)
        })
    }

    fn format_completion_wake_prompt_with_titles(
        jobs: &[QueuedMessage],
        title_of: impl Fn(&str) -> Option<String>,
    ) -> String {
        let header = if jobs.len() == 1 {
            format!("{LOCAL_COMPLETION_PREFIX}{} has ended.", jobs[0].id)
        } else {
            let ids: Vec<&str> = jobs.iter().map(|j| j.id.as_str()).collect();
            format!(
                "Kivio task completion notification. Delegated tasks {} have ended.",
                ids.join(", ")
            )
        };
        let mut remaining_bytes = DELEGATED_RESULT_INLINE_BYTES;
        let mut blocks = Vec::with_capacity(jobs.len());
        let mut all_inlined = true;
        for job in jobs {
            let title = title_of(&job.thread_id).filter(|t| !t.trim().is_empty());
            let status = match job.status {
                QueueStatus::Completed => "completed",
                QueueStatus::Failed => "failed",
                QueueStatus::Cancelled => "cancelled",
                QueueStatus::Interrupted => "interrupted",
                _ => "settled",
            };
            let label = match title {
                Some(title) => format!(
                    "Delegated task {} ({}) in child thread {} [{}]",
                    job.id,
                    title.replace('\n', " "),
                    job.thread_id,
                    status
                ),
                None => format!(
                    "Delegated task {} in child thread {} [{}]",
                    job.id, job.thread_id, status
                ),
            };
            let mut body_parts = Vec::new();
            if let Some(out) = &job.output {
                let formatted = serde_json::to_string_pretty(&out.value)
                    .unwrap_or_else(|_| out.value.to_string());
                body_parts.push(format!("Validated output:\n{formatted}"));
            }
            if let Some(resp) = job.response.as_deref().filter(|s| !s.trim().is_empty()) {
                let duplicate_json = job
                    .output
                    .as_ref()
                    .and_then(|out| {
                        serde_json::from_str::<serde_json::Value>(resp)
                            .ok()
                            .map(|v| v == out.value)
                    })
                    .unwrap_or(false);
                if !duplicate_json {
                    body_parts.push(resp.to_owned());
                }
            }
            if let Some(err) = job.error.as_deref().filter(|s| !s.trim().is_empty()) {
                body_parts.push(format!("Error: {err}"));
            }
            let raw_body = body_parts.join("\n\n");
            let safe_body =
                raw_body.replace("</delegated_task_result>", "<\\/delegated_task_result>");
            let candidate = format!(
                "{label}:\n<delegated_task_result task_id=\"{}\">\n{safe_body}\n</delegated_task_result>",
                job.id
            );
            if !job.response_truncated
                && !safe_body.is_empty()
                && candidate.len() <= remaining_bytes
            {
                remaining_bytes -= candidate.len();
                blocks.push(candidate);
            } else {
                all_inlined = false;
                blocks.push(format!(
                    "{label}. Read task_status with task_id \"{}\" for the result.",
                    job.id
                ));
            }
        }
        let footer = if all_inlined {
            "\n\n(Full result delivered inline above; Read task_status only if you need raw task metadata.)"
        } else {
            ""
        };
        format!("{header}\n\n{}{footer}", blocks.join("\n\n"))
    }

    async fn deliver_parent_notices(&self, app: &AppHandle, parent: &str) -> Result<(), String> {
        let initial_due = self.collect_due_notices(parent);
        if initial_due.is_empty() {
            return Ok(());
        }
        let target_snapshot = match super::storage::load_conversation(app, parent) {
            Ok(conv) => conv,
            Err(err) => {
                let ids: Vec<String> = initial_due.iter().map(|j| j.id.clone()).collect();
                let _ = self.settle_notice_batch(parent, &ids, None);
                return Err(err);
            }
        };
        let mut eligible_initial = Vec::new();
        let mut invalid_ids = Vec::new();
        for job in initial_due {
            if self
                .check_job_notice_eligibility(app, parent, &target_snapshot, &job)
                .is_ok()
            {
                eligible_initial.push(job);
            } else {
                invalid_ids.push(job.id);
            }
        }
        if !invalid_ids.is_empty() {
            let _ = self.settle_notice_batch(parent, &invalid_ids, None);
        }
        if eligible_initial.is_empty() {
            return Ok(());
        }

        // Mailbox steer into an active top-level parent turn when supported; if unconsumed at turn
        // exit (`isUndeliveredMailboxSteer`), fall back to an idle continuation turn.
        if eligible_initial.iter().all(|j| j.parent_task_id.is_none()) {
            let steer_wake_id = completion_message_id(&eligible_initial[0].id);
            let steer_prompt = self.format_completion_wake_prompt(app, &eligible_initial);
            if try_confirmed_mailbox_steer(app, parent, &steer_wake_id, &steer_prompt).await {
                let steered_ids: Vec<String> =
                    eligible_initial.iter().map(|j| j.id.clone()).collect();
                self.settle_notice_batch(parent, &steered_ids, None)?;
                return Ok(());
            }
        }

        let claimed_ids: Mutex<Vec<String>> = Mutex::new(Vec::new());
        let primary_task_id: Mutex<Option<String>> = Mutex::new(None);
        let mut recovered = None;
        let send = send_automation_with_inputs(
            app,
            parent,
            |reservation| {
                let target = super::storage::load_conversation(app, parent)?;
                let due = self.collect_due_notices(parent);
                if due.is_empty() {
                    return Ok(None);
                }
                let mut valid = Vec::new();
                let mut rejected = Vec::new();
                for job in due {
                    if self
                        .check_job_notice_eligibility(app, parent, &target, &job)
                        .is_ok()
                    {
                        valid.push(job);
                    } else {
                        rejected.push(job.id);
                    }
                }
                if !rejected.is_empty() {
                    let _ = self.settle_notice_batch(parent, &rejected, None);
                }
                if valid.is_empty() {
                    return Ok(None);
                }
                let first_id = valid[0].id.clone();
                let wake_id = completion_message_id(&first_id);
                if target.messages.iter().any(|m| m.id == wake_id) {
                    let reply = serde_json::json!({"conversation":target});
                    recovered = Some(
                        super::commands::send::automation_turn_outcome(&reply, &wake_id)
                            .unwrap_or(AutomationTurnOutcome::Interrupted),
                    );
                    *claimed_ids.lock().unwrap() = vec![first_id];
                    return Ok(None);
                }
                let batch_ids: Vec<String> = valid.iter().map(|j| j.id.clone()).collect();
                let actually_claimed = self.begin_notice_batch(parent, &batch_ids, reservation)?;
                if actually_claimed.is_empty() {
                    return Ok(None);
                }
                valid.retain(|j| actually_claimed.contains(&j.id));
                let first_claimed = valid[0].id.clone();
                let wake_id = completion_message_id(&first_claimed);
                let mut prompt = self.format_completion_wake_prompt(app, &valid);
                {
                    let state = self.state.lock().unwrap();
                    if let Some(parent_task) = state.snapshot.active_task(parent).and_then(|task| {
                        state
                            .snapshot
                            .threads
                            .get(parent)?
                            .messages
                            .iter()
                            .find(|m| m.id == task && m.output.is_none())
                    }) {
                        prompt = parent_task.inputs.prompt(prompt);
                    }
                }
                *primary_task_id.lock().unwrap() = Some(first_claimed);
                *claimed_ids.lock().unwrap() = actually_claimed;
                Ok(Some((wake_id, prompt)))
            },
            &|_, target| {
                let ids = claimed_ids.lock().unwrap().clone();
                let Some(first) = ids.first() else {
                    return Err("Completion batch empty".into());
                };
                let job = self.get(parent, first)?;
                self.check_job_notice_eligibility(app, parent, target, &job)
            },
            |_| {
                Ok((
                    DeliveryInputs::default(),
                    primary_task_id.lock().unwrap().clone(),
                ))
            },
        )
        .await;
        let ids = claimed_ids.into_inner().unwrap();
        let result = match send {
            Ok(outcome) => outcome,
            Err(error) => {
                let _ = self.abort_notice_batch(parent, &ids);
                return Err(error);
            }
        };
        if ids.is_empty() {
            return Ok(());
        }
        self.settle_notice_batch(
            parent,
            &ids,
            result.map(|(_, outcome)| outcome).or(recovered),
        )
    }

    fn abort_notice_batch(&self, owner: &str, ids: &[String]) -> Result<(), String> {
        if ids.is_empty() {
            return Ok(());
        }
        let mut state = self.state.lock().unwrap();
        let locations: Vec<(String, usize)> = ids
            .iter()
            .filter_map(|id| state.snapshot.message_location(owner, id).ok())
            .filter(|(thread, index)| {
                state.snapshot.threads[thread].messages[*index].delivering_notice
            })
            .collect();
        if locations.is_empty() {
            return Ok(());
        }
        self.commit(&mut state, |snapshot| {
            for (thread, index) in locations {
                let child = &mut snapshot.threads.get_mut(&thread).unwrap().messages[index];
                child.delivering_notice = false;
                child.reservation = None;
            }
        })
    }

    #[cfg(test)]
    fn begin_notice(&self, owner: &str, id: &str, reservation: &str) -> Result<bool, String> {
        self.begin_notice_batch(owner, &[id.to_owned()], reservation)
            .map(|claimed| !claimed.is_empty())
    }

    #[cfg(test)]
    fn settle_notice(
        &self,
        owner: &str,
        id: &str,
        outcome: Option<AutomationTurnOutcome>,
    ) -> Result<(), String> {
        self.settle_notice_batch(owner, &[id.to_owned()], outcome)
    }

    fn begin_notice_batch(
        &self,
        owner: &str,
        ids: &[String],
        reservation: &str,
    ) -> Result<Vec<String>, String> {
        let mut state = self.state.lock().unwrap();
        let locations: Vec<(String, usize, String)> = ids
            .iter()
            .filter_map(|id| {
                let (thread, index) = state.snapshot.message_location(owner, id).ok()?;
                state.snapshot.threads[&thread].messages[index]
                    .wake_grant
                    .as_ref()?;
                Some((thread, index, id.clone()))
            })
            .collect();
        if locations.is_empty() {
            return Ok(Vec::new());
        }
        self.commit(&mut state, |snapshot| {
            let mut claimed = Vec::with_capacity(locations.len());
            for (thread, index, id) in locations {
                let child = &mut snapshot.threads.get_mut(&thread).unwrap().messages[index];
                child.delivering_notice = true;
                child.reservation = Some(reservation.to_owned());
                claimed.push(id);
            }
            claimed
        })
    }

    fn settle_notice_batch(
        &self,
        owner: &str,
        ids: &[String],
        outcome: Option<AutomationTurnOutcome>,
    ) -> Result<(), String> {
        if ids.is_empty() {
            return Ok(());
        }
        let mut state = self.state.lock().unwrap();
        self.commit(&mut state, |snapshot| {
            let mut parent_tasks: Vec<(String, bool)> = Vec::new();
            for id in ids {
                let Ok((thread, index)) = snapshot.message_location(owner, id) else {
                    continue;
                };
                let child = &mut snapshot.threads.get_mut(&thread).unwrap().messages[index];
                if child.wake_grant.is_none() {
                    continue;
                }
                let parent_task = child.parent_task_id.clone();
                let delivered = child.delivering_notice && child.wake_grant.is_some();
                child.wake_grant = None;
                child.delivering_notice = false;
                child.reservation = None;
                if let Some(parent_id) = parent_task {
                    if let Some(existing) =
                        parent_tasks.iter_mut().find(|(pid, _)| *pid == parent_id)
                    {
                        existing.1 |= delivered;
                    } else {
                        parent_tasks.push((parent_id, delivered));
                    }
                }
            }
            for (parent_id, delivered) in parent_tasks {
                let waiting = snapshot.pending_children(&parent_id);
                if let Some(parent) = snapshot.threads.get_mut(owner).and_then(|q| {
                    q.messages
                        .iter_mut()
                        .find(|m| m.id == parent_id && m.status == QueueStatus::Completed)
                }) {
                    if !delivered && waiting {
                        continue;
                    }
                    match &outcome {
                        Some(AutomationTurnOutcome::Completed(text)) => {
                            parent.finish_reply(text.clone(), waiting)
                        }
                        Some(AutomationTurnOutcome::Failed(error)) => {
                            parent.finish(QueueStatus::Failed, Some(error.clone()))
                        }
                        _ => parent.finish(
                            QueueStatus::Interrupted,
                            Some("The task completion turn stopped".into()),
                        ),
                    }
                }
            }
        })
    }

    pub(crate) fn resume_bot_item_mail(&self, app: &AppHandle, bot_id: &str) {
        let threads: Vec<_> = self
            .state
            .lock()
            .unwrap()
            .snapshot
            .threads
            .iter()
            .filter(|(_, queue)| {
                queue.messages.iter().any(|message| {
                    message.status == QueueStatus::Queued
                        && message.automatic_item_bot() == Some(bot_id)
                })
            })
            .map(|(thread, _)| thread.clone())
            .collect();
        for thread in threads {
            self.start_worker(app, &thread);
        }
    }

    pub(super) fn start_worker(&self, app: &AppHandle, thread: &str) {
        let mut state = self.state.lock().unwrap();
        if state
            .snapshot
            .next_queued_index(thread, crate::bots::try_service(app).as_deref())
            .is_none()
            || !state.workers.insert(thread.to_string())
        {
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
        let bots = crate::bots::try_service(app);
        loop {
            {
                let mut state = self.state.lock().unwrap();
                let stale_question_index = state
                    .snapshot
                    .next_queued_index(thread, bots.as_deref())
                    .filter(|&index| {
                        let msg = &state.snapshot.threads[thread].messages[index];
                        msg.question_wake_parts()
                            .is_some_and(|(_, child, task_id, qid)| {
                                !app.state::<crate::state::AppState>()
                                    .chat_interactions()
                                    .is_public_question_pending(qid)
                                    || !state.snapshot.threads.get(child).is_some_and(|q| {
                                        q.messages
                                            .iter()
                                            .any(|m| m.id == task_id && m.status.is_pending())
                                    })
                            })
                    });
                if let Some(index) = stale_question_index {
                    self.commit(&mut state, |snapshot| {
                        snapshot.threads.get_mut(thread).unwrap().messages[index]
                            .finish(QueueStatus::Cancelled, None);
                    })?;
                    continue;
                }
                if state
                    .snapshot
                    .next_queued_index(thread, bots.as_deref())
                    .is_none()
                {
                    state.workers.remove(thread);
                    return Ok(());
                }
            }
            let mut rejected_direct = None;
            let sent = send_automation_with_inputs(
                app,
                thread,
                |reservation| {
                    let id = {
                        let state = self.state.lock().unwrap();
                        state
                            .snapshot
                            .next_queued_index(thread, bots.as_deref())
                            .map(|index| state.snapshot.threads[thread].messages[index].id.clone())
                    };
                    let Some(id) = id else { return Ok(None) };
                    let authorized = super::storage::load_conversation(app, thread)
                        .and_then(|target| self.check_delivery(app, &id, &target));
                    if authorized.is_err() && id.starts_with(crate::bots::direct::PREFIX) {
                        rejected_direct = Some(id.clone());
                    }
                    self.claim_for_reservation(
                        thread,
                        Some(&id),
                        authorized,
                        Some(reservation),
                        bots.as_deref(),
                    )
                },
                &|id, target| self.check_delivery(app, id, target),
                |id| {
                    self.state
                        .lock()
                        .unwrap()
                        .snapshot
                        .threads
                        .get(thread)
                        .and_then(|q| {
                            q.messages
                                .iter()
                                .find(|m| m.id == id && m.status == QueueStatus::Running)
                        })
                        .map(|m| (m.inputs.clone(), m.peer_completion_task_id()))
                        .ok_or_else(|| "Message is no longer running".into())
                },
            )
            .await?;
            if let Some((id, outcome)) = sent {
                // A retry reuses this ID. Keep its previous queue result and mailbox receipt together.
                let _admission = if id.starts_with(crate::bots::direct::PREFIX) {
                    Some(crate::bots::direct::admission_lock(app).await)
                } else {
                    None
                };
                self.finish_turn(thread, &id, outcome)?;
                crate::bots::peer::notify_queue_settled(app, &id);
            } else if let Some(id) = rejected_direct {
                let _admission = crate::bots::direct::admission_lock(app).await;
                crate::bots::direct::finish_round(app, &id);
            }
            self.wake_parents(app);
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
            let ancestors = state.snapshot.ancestors(&target.id)?;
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
                .map(|job| {
                    job.owner != VOICE_OWNER
                        && (job.owner != QUESTION_WAKE_OWNER || !ancestors.is_empty())
                });
            let workspace_only = queued_by_chat == Some(true)
                && ancestors.iter().any(|link| link.target_scope.is_some());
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

    pub(crate) fn has_active_output_schema(&self, thread: &str) -> bool {
        let state = self.state.lock().unwrap();
        let parent = state
            .snapshot
            .threads
            .values()
            .flat_map(|q| &q.messages)
            .find(|m| m.owner == thread && m.delivering_notice && m.wake_grant.is_some())
            .and_then(|m| m.parent_task_id.as_deref());
        state.snapshot.threads.get(thread).is_some_and(|q| {
            q.messages.iter().any(|m| {
                m.inputs.output_schema.is_some()
                    && m.output.is_none()
                    && (m.status == QueueStatus::Running
                        || (Some(m.id.as_str()) == parent && m.status == QueueStatus::Completed))
            })
        })
    }

    pub(crate) fn submit_output(
        &self,
        thread: &str,
        message_id: &str,
        value: serde_json::Value,
    ) -> Result<String, String> {
        let mut state = self.state.lock().unwrap();
        // The notice turn is a continuation of its parent task. Only that notice's
        // live user-message ID can submit against the original output contract.
        let parent = state
            .snapshot
            .threads
            .values()
            .flat_map(|q| &q.messages)
            .find(|m| {
                m.owner == thread
                    && m.delivering_notice
                    && m.wake_grant.is_some()
                    && completion_message_id(&m.id) == message_id
            })
            .and_then(|m| m.parent_task_id.as_deref());
        let index = state
            .snapshot
            .threads
            .get(thread)
            .and_then(|q| {
                q.messages.iter().position(|m| {
                    (m.id == message_id && m.status == QueueStatus::Running)
                        || (Some(m.id.as_str()) == parent && m.status == QueueStatus::Completed)
                })
            })
            .ok_or("This turn has no running task requesting an output")?;
        let message = &state.snapshot.threads[thread].messages[index];
        let id = message.id.clone();
        let schema = message
            .inputs
            .output_schema
            .as_ref()
            .ok_or("This task did not request structured output")?;
        let output = SubmittedOutput::validated(schema, value)?;
        if let Some(previous) = &message.output {
            if previous.value == output.value {
                return Ok(id);
            }
            return Err("This task already submitted a different output".into());
        }
        self.commit(&mut state, |snapshot| {
            snapshot.threads.get_mut(thread).unwrap().messages[index].output = Some(output);
            id
        })
    }

    pub(super) fn check_delivery(
        &self,
        app: &AppHandle,
        id: &str,
        target: &super::types::Conversation,
    ) -> Result<(), String> {
        let (owner, registration_scope, target_scope, voice_scope, queue_gates_pause) = {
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
            if message.owner == super::orchestration::BOT_EVENT_OWNER
                && crate::bots::peer::is_retired_relay_prompt(
                    &message.text,
                    target.bot_id.is_some(),
                )
            {
                return Err("旧版 Bot 转发已停用".into());
            }
            if !message.status.is_pending() {
                return Err("The message is no longer pending".into());
            }
            if message.voice_scope.is_none() && message.owner != queue.owner {
                return Err("The queued message has lost its orchestration owner".into());
            }
            (
                message.owner.clone(),
                queue.scope.clone(),
                queue.target_scope.clone(),
                message.voice_scope.clone(),
                message.automatic_item_bot().is_some(),
            )
        };
        if owner == super::orchestration::BOT_EVENT_OWNER
            && id.starts_with(crate::bots::direct::PREFIX)
        {
            // This check is also called by the external CLI launcher after the input
            // is durable. Mailbox admission belongs to the chat append transaction.
            let bot_id = voice_scope
                .as_deref()
                .and_then(|grant| grant.strip_prefix("bot:"))
                .ok_or("Missing direct message recipient grant")?;
            crate::bots::routing::validate_binding(target, bot_id)?;
        }
        super::orchestration::authorize_delivery_target(
            app,
            &owner,
            &registration_scope,
            target_scope.as_deref(),
            voice_scope.as_deref(),
            target,
            queue_gates_pause,
        )
    }

    #[cfg(test)]
    fn claim_next(
        &self,
        thread: &str,
        expected_id: Option<&str>,
        authorized: Result<(), String>,
    ) -> Result<Option<(String, String)>, String> {
        self.claim_for_reservation(thread, expected_id, authorized, None, None)
    }

    fn claim_for_reservation(
        &self,
        thread: &str,
        expected_id: Option<&str>,
        authorized: Result<(), String>,
        reservation: Option<&str>,
        bots: Option<&crate::bots::Bots>,
    ) -> Result<Option<(String, String)>, String> {
        let mut state = self.state.lock().unwrap();
        let Some(index) = state.snapshot.next_queued_index(thread, bots) else {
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
            message.reservation = reservation.map(str::to_owned);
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
        let Some(index) = queue.messages.iter().position(|message| message.id == id) else {
            return Err("The running message could not be found".into());
        };
        if queue.messages[index].status == QueueStatus::Cancelled {
            return Ok(());
        }
        if queue.messages[index].status != QueueStatus::Running {
            return Err("The message was not running".into());
        }
        let saved = self.commit(&mut state, |snapshot| {
            let waiting = snapshot.pending_children(id);
            let message = &mut snapshot.threads.get_mut(thread).unwrap().messages[index];
            match outcome {
                AutomationTurnOutcome::Completed(text) => message.finish_reply(text, waiting),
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
            let settled_now = !snapshot.threads[thread].messages[index].status.is_pending();
            if settled_now {
                for qwake in snapshot.threads.values_mut().flat_map(|q| &mut q.messages) {
                    if qwake.status == QueueStatus::Queued
                        && qwake
                            .question_wake_parts()
                            .is_some_and(|(_, _, task_id, _)| task_id == id)
                    {
                        qwake.finish(QueueStatus::Cancelled, None);
                    }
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

fn parent_turn_stopped_by_user(
    app: &AppHandle,
    parent: &str,
    target: &super::types::Conversation,
) -> Result<bool, String> {
    if app
        .state::<crate::state::AppState>()
        .sub_agents
        .user_interrupted(parent)
    {
        return Ok(true);
    }
    Ok(target
        .messages
        .iter()
        .rev()
        .find(|m| m.role == "user")
        .map(|m| super::draft_journal::stop_fences_user_turn(app, parent, &m.id))
        .transpose()?
        .unwrap_or(false))
}

async fn try_confirmed_mailbox_steer(
    app: &AppHandle,
    target_id: &str,
    steer_id: &str,
    prompt: &str,
) -> bool {
    let state = app.state::<crate::state::AppState>();
    if state.chat_protocol().has_pending_input(target_id) {
        return false;
    }
    let has_external = state
        .external_live_sessions()
        .injection_control(target_id)
        .is_some();
    let has_builtin = state.chat_runtime().has_active_generation(target_id);
    if !has_external && !has_builtin {
        return false;
    }
    let Some(run_id) = state.chat_protocol().single_running_id(target_id) else {
        return false;
    };
    let accepted = super::commands::interaction::chat_steer_message(
        state.clone(),
        target_id.to_owned(),
        steer_id.to_owned(),
        prompt.to_owned(),
        None,
        None,
    )
    .await
    .unwrap_or(false);
    if !accepted {
        return false;
    }
    let steer_tool_id = format!("steer_{steer_id}");
    if state
        .chat_protocol()
        .wait_for_steer_or_run_end(target_id, &run_id, &steer_tool_id)
        .await
    {
        return true;
    }
    super::storage::load_conversation(app, target_id)
        .ok()
        .is_some_and(|conv| {
            conv.messages
                .iter()
                .rev()
                .take(3)
                .any(|m| m.tool_calls.iter().any(|t| t.id == steer_tool_id))
        })
}

pub(crate) fn question_wake_message_id(parent: &str, interaction_id: &str) -> String {
    let digest = Sha256::digest(format!("kivio-question-wake:{parent}:{interaction_id}"));
    let mut bytes = [0_u8; 16];
    bytes.copy_from_slice(&digest[..16]);
    format!("msg_{}", Uuid::from_bytes(bytes))
}

pub(crate) fn completion_message_id(task_id: &str) -> String {
    let digest = Sha256::digest(format!("kivio-completion:{task_id}"));
    let mut bytes = [0_u8; 16];
    bytes.copy_from_slice(&digest[..16]);
    format!("msg_{}", Uuid::from_bytes(bytes))
}

const LOCAL_COMPLETION_PREFIX: &str = "Kivio task completion notification. Delegated task ";
const COMPLETION_SUFFIX: &str = " has ended. Read task_status for the result.";

/// Older wakes have no source field, but their persisted message ID is derived from the task.
pub(super) fn local_completion_task_id<'a>(id: &str, content: &'a str) -> Option<&'a str> {
    let line = content
        .strip_prefix(LOCAL_COMPLETION_PREFIX)?
        .lines()
        .next()?;
    let task = line
        .strip_suffix(COMPLETION_SUFFIX)
        .or_else(|| line.strip_suffix(" has ended."))?;
    (completion_message_id(task) == id).then_some(task)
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

    #[test]
    fn child_admission_resumes_with_one_identity_and_publishes_its_task_atomically() {
        let dir = tempfile::tempdir().unwrap();
        let queue = OrchestrationQueue::load(dir.path()).unwrap();
        let task = |options: &str, message_id: &str| ChildTask {
            text: "Keep the same task".into(),
            request_id: Some("delegate:once".into()),
            options: options.into(),
            wake_grant: None,
            inputs: DeliveryInputs::default(),
            dispatch: Some(DelegationDispatch {
                run_id: format!("run-{message_id}"),
                message_id: message_id.into(),
                source_agent_id: Some("codex".into()),
            }),
        };
        let first = queue
            .admit_child(
                "parent",
                "scope",
                Some("repo".into()),
                Some(task("opts", "original")),
            )
            .unwrap();
        assert!(!first.recovering);
        assert!(queue.children("parent").is_empty());
        assert_eq!(queue.delegation_owners()[&first.id], "parent");
        assert!(queue.lookup_request("parent", "delegate:once").is_none());
        drop(queue);

        let queue = OrchestrationQueue::load(dir.path()).unwrap();
        assert!(queue
            .admit_child(
                "parent",
                "scope",
                Some("repo".into()),
                Some(task("changed", "replay"))
            )
            .is_err());
        assert!(queue
            .admit_child(
                "parent",
                "scope",
                Some("another repo".into()),
                Some(task("opts", "replay"))
            )
            .is_err());
        let resumed = queue
            .admit_child(
                "parent",
                "scope",
                Some("repo".into()),
                Some(task("opts", "replay")),
            )
            .unwrap();
        assert!(resumed.recovering);
        assert_eq!(resumed.id, first.id);
        let receipt = queue
            .publish_child(&resumed, Some("target scope".into()), None)
            .unwrap()
            .unwrap();
        assert_eq!(queue.delegation_owners()[&first.id], "parent");
        assert_eq!(queue.children("parent"), vec![first.id]);
        assert_eq!(
            queue.pending_delegation_parents(),
            BTreeSet::from(["parent".into()])
        );
        assert_eq!(
            queue.lookup_request("parent", "delegate:once").unwrap().id,
            receipt.id
        );
        assert_eq!(
            receipt
                .dispatch
                .as_ref()
                .map(|origin| origin.run_id.as_str()),
            Some("run-original")
        );
        assert!(queue.publish_child(&resumed, None, None).is_err());
        queue
            .claim_next(&resumed.id, None, Ok(()))
            .unwrap()
            .unwrap();
        queue
            .finish_turn(
                &resumed.id,
                &receipt.id,
                AutomationTurnOutcome::Completed("result".into()),
            )
            .unwrap();
        assert!(queue.pending_delegation_parents().is_empty());
        for index in 0..MAX_HISTORY_PER_THREAD {
            let work = queue
                .save_enqueued("parent", &resumed.id, &format!("later {index}"), None)
                .unwrap();
            queue
                .claim_next(&resumed.id, None, Ok(()))
                .unwrap()
                .unwrap();
            queue
                .finish_turn(
                    &resumed.id,
                    &work.id,
                    AutomationTurnOutcome::Completed("later result".into()),
                )
                .unwrap();
        }
        drop(queue);

        let queue = OrchestrationQueue::load(dir.path()).unwrap();
        let (_, children) = queue.delegation_projection("parent");
        assert_eq!(children.len(), 1);
        assert_eq!(children[0].task_id, receipt.id);
        assert_eq!(children[0].parent_message_id.as_deref(), Some("original"));
        assert_eq!(children[0].turn.status, QueueStatus::Completed);
        assert_eq!(children[0].turn.result.as_deref(), Some("later result"));
        assert_eq!(
            children[0]
                .original_turn
                .as_ref()
                .unwrap()
                .result
                .as_deref(),
            Some("result")
        );
        let origin = queue.delegation_projection(&resumed.id).0.unwrap();
        assert_eq!(origin.thread_id, "parent");
        assert_eq!(origin.agent_id.as_deref(), Some("codex"));
    }

    #[test]
    fn chat_restore_clears_stale_bot_mail_receipts_and_preserves_other_queue_entries() {
        let root = tempfile::tempdir().unwrap();
        let archive_dir = tempfile::tempdir().unwrap();
        let archive = archive_dir.path().join("chat.zip");
        let queue_dir = root.path().join("orchestration");
        let owner = super::super::orchestration::BOT_EVENT_OWNER;
        crate::backup::chat_archive::export(root.path(), &archive).unwrap();

        let queue = OrchestrationQueue::load(&queue_dir).unwrap();
        let request = "bot-peer:work-request";
        let (work, _) = queue
            .save_submission(
                owner,
                "recipient",
                "work request",
                Some(request),
                Some("bot:recipient".into()),
                QueueStatus::Queued,
                false,
                None,
            )
            .unwrap();
        queue
            .claim_next("recipient", None, Ok(()))
            .unwrap()
            .unwrap();
        queue
            .finish_turn(
                "recipient",
                &work.id,
                AutomationTurnOutcome::Completed("result after backup".into()),
            )
            .unwrap();
        let (kickoff, _) = queue
            .save_submission(
                owner,
                "recipient",
                "kickoff",
                Some("bot-kickoff:recipient"),
                Some("bot:recipient".into()),
                QueueStatus::Queued,
                false,
                None,
            )
            .unwrap();
        drop(queue);

        crate::backup::chat_archive::prepare(root.path(), &archive).unwrap();
        crate::backup::chat_archive::restore_at_startup(root.path()).unwrap();
        let restored = OrchestrationQueue::load(&queue_dir).unwrap();
        assert!(restored.lookup_request(owner, request).is_none());
        assert_eq!(
            restored.get(owner, &kickoff.id).unwrap().status,
            QueueStatus::Queued
        );
    }

    #[test]
    fn direct_attempt_resumes_with_its_original_message_id_only_after_termination() {
        let dir = tempfile::tempdir().unwrap();
        let id = format!("{}{}", crate::bots::direct::PREFIX, Uuid::new_v4());
        let request = format!("bot-peer:{id}");
        let enqueue = |queue: &OrchestrationQueue, target: &str| {
            queue
                .save_submission(
                    super::super::orchestration::BOT_EVENT_OWNER,
                    target,
                    "A private message",
                    Some(&request),
                    Some("bot:recipient".into()),
                    QueueStatus::Queued,
                    false,
                    None,
                )
                .unwrap()
        };
        let queue = OrchestrationQueue::load(dir.path()).unwrap();
        assert_eq!(enqueue(&queue, "topic").0.id, id);
        drop(queue);
        let queue = OrchestrationQueue::load(dir.path()).unwrap();
        assert!(!enqueue(&queue, "topic").1);
        assert!(queue.release_finished_direct_attempt(&id).is_err());
        assert!(queue
            .claim_next("topic", Some(&id), Ok(()))
            .unwrap()
            .is_some());
        assert!(queue.release_finished_direct_attempt(&id).is_err());
        drop(queue);
        let queue = OrchestrationQueue::load(dir.path()).unwrap();
        assert_eq!(
            queue
                .lookup_request(super::super::orchestration::BOT_EVENT_OWNER, &request)
                .unwrap()
                .status,
            QueueStatus::Interrupted
        );
        queue.release_finished_direct_attempt(&id).unwrap();
        let (attempt, created) = enqueue(&queue, "rebound-topic");
        assert!(created);
        assert_eq!(attempt.id, id);
        assert_eq!(attempt.thread_id, "rebound-topic");
        assert!(!enqueue(&queue, "rebound-topic").1);
    }

    fn queue_at(directory: &Path) -> OrchestrationQueue {
        let queue = OrchestrationQueue::load(directory).unwrap();
        queue.register_thread("parent", "child").unwrap();
        queue
    }

    fn enqueue(queue: &OrchestrationQueue, text: &str) -> QueuedMessage {
        queue.save_enqueued("parent", "child", text, None).unwrap()
    }

    #[test]
    fn scoped_output_is_validated_once_and_survives_restart() {
        use serde_json::json;
        let dir = tempfile::tempdir().unwrap();
        let queue = queue_at(dir.path());
        let inputs = DeliveryInputs {
            attachments: Vec::new(),
            output_schema: Some(
                json!({"type":"object","required":["count"],"properties":{"count":{"type":"integer"}}}),
            ),
        };
        let (task, _) = queue
            .save_with_inputs(
                "parent",
                "child",
                "count",
                Some("count-job"),
                None,
                QueueStatus::Queued,
                false,
                None,
                None,
                inputs.clone(),
            )
            .unwrap();
        assert!(queue
            .submit_output("child", &task.id, json!({"count":3}))
            .is_err());
        queue.claim_next("child", None, Ok(())).unwrap();
        assert!(queue
            .submit_output("other", &task.id, json!({"count":3}))
            .is_err());
        assert!(queue
            .submit_output("child", &task.id, json!({"count":"three"}))
            .is_err());
        queue
            .submit_output("child", &task.id, json!({"count":3}))
            .unwrap();
        queue
            .submit_output("child", &task.id, json!({"count":3}))
            .unwrap();
        assert!(queue
            .submit_output("child", &task.id, json!({"count":4}))
            .is_err());
        queue
            .finish_turn(
                "child",
                &task.id,
                AutomationTurnOutcome::Completed("done".into()),
            )
            .unwrap();
        drop(queue);
        let restored = OrchestrationQueue::load(dir.path()).unwrap();
        let done = restored.get("parent", &task.id).unwrap();
        assert_eq!(done.output.as_ref().unwrap().value, json!({"count":3}));
        assert!(done.matches_inputs(&inputs));
        assert!(restored
            .save_enqueued("parent", "child", "count", Some("count-job"))
            .is_err());
    }

    #[test]
    fn structured_fallback_validates_ordered_replies_and_retains_null_after_restart() {
        use serde_json::json;
        let dir = tempfile::tempdir().unwrap();
        let queue = queue_at(dir.path());
        let mut ids = Vec::new();
        let oversized = format!("\"{}\"", "a".repeat(32768));
        for (schema, body, accepted) in [
            (json!({"type":"null"}), "null", true),
            (json!({"type":"integer"}), "text and 5", false),
            (json!({"type":"integer"}), "true", false),
            (json!({"type":"string"}), oversized.as_str(), false),
            (json!({"type":"integer"}), "  5  ", true),
        ] {
            let inputs = DeliveryInputs {
                output_schema: Some(schema),
                ..Default::default()
            };
            let (entry, _) = queue
                .save_with_inputs(
                    "parent",
                    "child",
                    "reply",
                    None,
                    None,
                    QueueStatus::Queued,
                    false,
                    None,
                    None,
                    inputs,
                )
                .unwrap();
            ids.push((entry.id, body.to_owned(), accepted));
        }
        for (id, body, _) in &ids {
            assert_eq!(
                queue.claim_next("child", None, Ok(())).unwrap().unwrap().0,
                *id
            );
            queue
                .finish_turn("child", id, AutomationTurnOutcome::Completed(body.clone()))
                .unwrap();
        }
        let restored = OrchestrationQueue::load(dir.path()).unwrap();
        for (id, body, accepted) in &ids {
            let job = restored.get("parent", id).unwrap();
            if *accepted {
                assert_eq!(job.status, QueueStatus::Completed);
                assert_eq!(
                    job.output.unwrap().value,
                    serde_json::from_str::<serde_json::Value>(body).unwrap()
                );
            } else {
                assert_eq!(job.status, QueueStatus::Failed);
                assert!(job.output.is_none());
            }
        }
    }

    #[test]
    fn structured_parent_contract_survives_child_continuation_and_restart() {
        use serde_json::json;
        for explicit in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let queue = queue_at(dir.path());
            queue.register_thread("child", "nested").unwrap();
            let schema = json!({"type":"integer"});
            let (outer, _) = queue
                .save_with_inputs(
                    "parent",
                    "child",
                    "outer",
                    None,
                    None,
                    QueueStatus::Queued,
                    true,
                    None,
                    None,
                    DeliveryInputs {
                        output_schema: Some(schema),
                        ..Default::default()
                    },
                )
                .unwrap();
            queue.claim_next("child", None, Ok(())).unwrap();
            let (inner, _) = queue
                .save_submission(
                    "child",
                    "nested",
                    "inner",
                    None,
                    None,
                    QueueStatus::Queued,
                    true,
                    Some("grant".into()),
                )
                .unwrap();
            queue
                .finish_turn(
                    "child",
                    &outer.id,
                    AutomationTurnOutcome::Completed("Delegated".into()),
                )
                .unwrap();
            queue.claim_next("nested", None, Ok(())).unwrap();
            queue
                .finish_turn(
                    "nested",
                    &inner.id,
                    AutomationTurnOutcome::Completed("Ready".into()),
                )
                .unwrap();
            drop(queue);
            let queue = OrchestrationQueue::load(dir.path()).unwrap();
            assert_eq!(
                queue.get("parent", &outer.id).unwrap().status,
                QueueStatus::WaitingForChildren
            );
            let notice = completion_message_id(&inner.id);
            assert!(queue.submit_output("child", &notice, json!(2)).is_err());
            queue
                .begin_notice("child", &inner.id, "reservation")
                .unwrap();
            if explicit {
                assert!(queue
                    .submit_output("child", &notice, json!("wrong"))
                    .is_err());
                assert_eq!(
                    queue.submit_output("child", &notice, json!(2)).unwrap(),
                    outer.id
                );
            }
            queue
                .settle_notice(
                    "child",
                    &inner.id,
                    Some(AutomationTurnOutcome::Completed("3".into())),
                )
                .unwrap();
            let queue = OrchestrationQueue::load(dir.path()).unwrap();
            let result = queue.get("parent", &outer.id).unwrap();
            assert_eq!(result.status, QueueStatus::Completed);
            assert_eq!(
                result.output.unwrap().value,
                if explicit { json!(2) } else { json!(3) }
            );
        }
    }

    #[test]
    fn parent_projection_tracks_the_followup_after_a_delegated_turn_is_interrupted() {
        let dir = tempfile::tempdir().unwrap();
        let queue = queue_at(dir.path());
        let original = queue
            .save_enqueued("parent", "child", "Design", Some("delegate:design"))
            .unwrap();
        queue.claim_next("child", None, Ok(())).unwrap();
        queue
            .finish_turn("child", &original.id, AutomationTurnOutcome::Interrupted)
            .unwrap();
        let next = enqueue(&queue, "Change direction");
        let projection = || queue.delegation_projection("parent").1.remove(0);
        assert_eq!(projection().turn.status, QueueStatus::Queued);
        queue.claim_next("child", Some(&next.id), Ok(())).unwrap();
        let steer = enqueue(&queue, "One more detail");
        queue.reserve_steer("parent", &steer.id).unwrap();
        queue
            .settle_steer("parent", &steer.id, QueueStatus::Completed, None, None)
            .unwrap();
        assert_eq!(projection().turn.status, QueueStatus::Running);
        assert_eq!(projection().task_id, original.id);
        assert_eq!(projection().current_task_id, next.id);
        assert!(projection().turn.error.is_none());
        assert!(projection().turn.finished_at.is_none());
        assert!(queue.pending_delegation_parents().contains("parent"));
        queue
            .finish_turn(
                "child",
                &next.id,
                AutomationTurnOutcome::Completed("New design".into()),
            )
            .unwrap();
        assert_eq!(projection().turn.result.as_deref(), Some("New design"));
        assert!(queue.pending_delegation_parents().is_empty());
        let queued = enqueue(&queue, "Another change");
        queue.cancel("parent", &queued.id).unwrap();
        assert_eq!(projection().turn.status, QueueStatus::Cancelled);
        assert_eq!(
            queue.get("parent", &original.id).unwrap().status,
            QueueStatus::Interrupted
        );
    }

    #[test]
    fn finished_delegation_cancel_never_cancels_later_work_in_the_same_thread() {
        for completed in [true, false] {
            let dir = tempfile::tempdir().unwrap();
            let queue = queue_at(dir.path());
            let (first, _) = queue
                .save_submission(
                    "parent",
                    "child",
                    "first",
                    None,
                    None,
                    QueueStatus::Queued,
                    true,
                    None,
                )
                .unwrap();
            if completed {
                queue.claim_next("child", None, Ok(())).unwrap();
                queue
                    .finish_turn(
                        "child",
                        &first.id,
                        AutomationTurnOutcome::Completed("done".into()),
                    )
                    .unwrap();
            } else {
                queue.cancel_task("parent", &first.id, &[]).unwrap();
            }
            let next = enqueue(&queue, "next");
            queue
                .claim_for_reservation("child", Some(&next.id), Ok(()), Some("next-run"), None)
                .unwrap();
            let (original, reservations) = queue.cancel_task("parent", &first.id, &[]).unwrap();
            assert_eq!(
                original.status,
                if completed {
                    QueueStatus::Completed
                } else {
                    QueueStatus::Cancelled
                }
            );
            assert!(reservations.is_empty());
            assert_eq!(
                queue.get("parent", &next.id).unwrap().status,
                QueueStatus::Running
            );
        }
    }

    #[tokio::test]
    async fn exact_wait_wakes_for_completion_and_preserves_completion_ack_across_restart() {
        let dir = tempfile::tempdir().unwrap();
        let queue = queue_at(dir.path());
        let (task, _) = queue
            .save_submission(
                "parent",
                "child",
                "work",
                None,
                None,
                QueueStatus::Queued,
                true,
                Some("grant".into()),
            )
            .unwrap();
        let timeout = std::time::Duration::from_millis(1);
        assert_eq!(
            queue
                .wait("parent", &task.id, timeout)
                .await
                .unwrap()
                .status,
            QueueStatus::Queued
        );
        assert!(queue.wait("stranger", &task.id, timeout).await.is_err());
        queue.claim_next("child", None, Ok(())).unwrap();
        let (result, ()) = tokio::join!(
            queue.wait("parent", &task.id, std::time::Duration::from_secs(2)),
            async {
                tokio::task::yield_now().await;
                queue
                    .finish_turn(
                        "child",
                        &task.id,
                        AutomationTurnOutcome::Completed("final answer".into()),
                    )
                    .unwrap();
            }
        );
        assert_eq!(result.unwrap().response.as_deref(), Some("final answer"));
        let reopened = OrchestrationQueue::load(dir.path()).unwrap();
        assert_eq!(
            reopened
                .get("parent", &task.id)
                .unwrap()
                .wake_grant
                .as_deref(),
            Some("grant")
        );
        reopened.acknowledge("parent", &task.id).unwrap();
        assert!(OrchestrationQueue::load(dir.path())
            .unwrap()
            .get("parent", &task.id)
            .unwrap()
            .wake_grant
            .is_none());
    }

    #[test]
    fn cancelling_a_delegation_preserves_foreign_queue_entries_and_sibling_runs() {
        let dir = tempfile::tempdir().unwrap();
        let queue = queue_at(dir.path());
        queue.register_thread("child", "nested").unwrap();
        queue.register_thread("parent", "sibling").unwrap();
        let (task, _) = queue
            .save_submission(
                "parent",
                "child",
                "task",
                None,
                None,
                QueueStatus::Queued,
                true,
                Some("grant".into()),
            )
            .unwrap();
        queue
            .claim_for_reservation("child", Some(&task.id), Ok(()), Some("this-run"), None)
            .unwrap();
        let nested = queue
            .save_enqueued("child", "nested", "nested", None)
            .unwrap();
        let sibling = queue
            .save_enqueued("parent", "sibling", "separate", None)
            .unwrap();
        let (voice, _) = queue
            .save_submission(
                VOICE_OWNER,
                "child",
                "different issuer",
                None,
                Some("v".into()),
                QueueStatus::Queued,
                false,
                None,
            )
            .unwrap();
        let links = queue.subtree("child").unwrap();
        let (cancelled, runs) = queue.cancel_task("parent", &task.id, &links).unwrap();
        assert_eq!(runs, vec![("child".to_owned(), "this-run".to_owned())]);
        assert_eq!(cancelled.status, QueueStatus::Cancelled);
        assert!(cancelled.wake_grant.is_none());
        queue
            .finish_turn(
                "child",
                &task.id,
                AutomationTurnOutcome::Completed("late".into()),
            )
            .unwrap();
        assert_eq!(
            queue.get("child", &nested.id).unwrap().status,
            QueueStatus::Cancelled
        );
        assert_eq!(
            queue.get("parent", &sibling.id).unwrap().status,
            QueueStatus::Queued
        );
        assert_eq!(
            queue.get(VOICE_OWNER, &voice.id).unwrap().status,
            QueueStatus::Queued
        );
        assert!(queue
            .cancel_task("parent", &task.id, &links)
            .unwrap()
            .1
            .is_empty());
    }

    #[test]
    fn a_steer_reservation_prevents_double_delivery_and_survives_a_crash() {
        let dir = tempfile::tempdir().unwrap();
        let queue = queue_at(dir.path());
        let entry = enqueue(&queue, "guide");
        queue.reserve_steer("parent", &entry.id).unwrap();
        assert!(queue.claim_next("child", None, Ok(())).unwrap().is_none());
        queue
            .settle_steer("parent", &entry.id, QueueStatus::Queued, None, None)
            .unwrap();
        queue.reserve_steer("parent", &entry.id).unwrap();
        assert_eq!(
            OrchestrationQueue::load(dir.path())
                .unwrap()
                .get("parent", &entry.id)
                .unwrap()
                .status,
            QueueStatus::Interrupted
        );
    }

    #[test]
    fn delegated_result_waits_for_nested_work_and_uses_the_woken_turns_answer() {
        let dir = tempfile::tempdir().unwrap();
        let queue = queue_at(dir.path());
        queue.register_thread("child", "nested").unwrap();
        let outer = queue
            .save_enqueued("parent", "child", "outer", Some("delegate:outer"))
            .unwrap();
        queue.claim_next("child", None, Ok(())).unwrap();
        let (inner, _) = queue
            .save_submission(
                "child",
                "nested",
                "inner",
                None,
                None,
                QueueStatus::Queued,
                true,
                Some("grant".into()),
            )
            .unwrap();
        queue
            .finish_turn(
                "child",
                &outer.id,
                AutomationTurnOutcome::Completed("started child".into()),
            )
            .unwrap();
        assert_eq!(
            queue.get("parent", &outer.id).unwrap().status,
            QueueStatus::WaitingForChildren
        );
        assert!(queue.get("parent", &outer.id).unwrap().response.is_none());
        assert_eq!(
            queue.pending_delegation_parents(),
            BTreeSet::from(["parent".into(), "child".into()])
        );
        queue.claim_next("nested", None, Ok(())).unwrap();
        queue
            .finish_turn(
                "nested",
                &inner.id,
                AutomationTurnOutcome::Completed("child answer".into()),
            )
            .unwrap();
        let queue = OrchestrationQueue::load(dir.path()).unwrap();
        assert_eq!(
            queue.get("parent", &outer.id).unwrap().status,
            QueueStatus::WaitingForChildren
        );
        assert!(queue.begin_notice("child", &inner.id, "wake-run").unwrap());
        assert_eq!(
            queue.pending_delegation_parents(),
            BTreeSet::from(["parent".into()])
        );
        queue.acknowledge("child", &inner.id).unwrap();
        assert_eq!(
            queue.get("parent", &outer.id).unwrap().status,
            QueueStatus::WaitingForChildren
        );
        queue
            .settle_notice(
                "child",
                &inner.id,
                Some(AutomationTurnOutcome::Completed("combined answer".into())),
            )
            .unwrap();
        assert_eq!(
            queue.get("parent", &outer.id).unwrap().response.as_deref(),
            Some("combined answer")
        );
        assert!(queue.pending_delegation_parents().is_empty());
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
    fn paused_item_mail_survives_restart_and_owner_input_passes_it() {
        use super::super::orchestration::BOT_EVENT_OWNER;
        use crate::bots::types::{BotCreateInput, BotUpdateInput};

        let dir = tempfile::tempdir().unwrap();
        let bots = crate::bots::Bots::load(dir.path().join("bots")).unwrap();
        let (bot, _) = bots
            .store
            .create_bot(BotCreateInput {
                name: "Reader".into(),
                ..Default::default()
            })
            .unwrap();
        let queue = queue_at(dir.path());
        let enqueue_event = |key, grant| {
            queue
                .save_submission(
                    BOT_EVENT_OWNER,
                    "child",
                    key,
                    Some(key),
                    Some(grant),
                    QueueStatus::Queued,
                    false,
                    None,
                )
                .unwrap()
                .0
        };
        let legacy = enqueue_event("bot-event:old-completion", format!("bot:{}", bot.id));
        // Simulate a pre-upgrade rejection that never reached chat admission.
        queue
            .claim_next(
                "child",
                Some(&legacy.id),
                Err("Bot Reader is paused".into()),
            )
            .unwrap();
        let automatic = enqueue_event("bot-event:completion", format!("bot:{}", bot.id));
        let owner = enqueue_event("bot-event:comment", format!("bot_owner:{}", bot.id));
        let pause = |paused| {
            bots.store
                .update_bot(
                    &bot.id,
                    BotUpdateInput {
                        paused: Some(paused),
                        ..Default::default()
                    },
                )
                .unwrap();
        };
        pause(true);
        let claim = |queue: &OrchestrationQueue, expected: &str| {
            queue
                .claim_for_reservation("child", Some(expected), Ok(()), Some("turn"), Some(&bots))
                .unwrap()
                .map(|(id, _)| id)
        };
        assert_eq!(claim(&queue, &automatic.id), None);
        assert_eq!(claim(&queue, &owner.id).as_deref(), Some(owner.id.as_str()));
        queue
            .finish_turn(
                "child",
                &owner.id,
                AutomationTurnOutcome::Completed("done".into()),
            )
            .unwrap();
        assert_eq!(
            queue.get(BOT_EVENT_OWNER, &automatic.id).unwrap().status,
            QueueStatus::Queued
        );

        drop(queue);
        let queue = OrchestrationQueue::load(dir.path()).unwrap();
        assert_eq!(claim(&queue, &legacy.id), None);
        pause(false);
        for job in [&legacy, &automatic] {
            assert_eq!(claim(&queue, &job.id).as_deref(), Some(job.id.as_str()));
            queue
                .finish_turn(
                    "child",
                    &job.id,
                    AutomationTurnOutcome::Completed("done".into()),
                )
                .unwrap();
        }
        drop(queue);
        let queue = OrchestrationQueue::load(dir.path()).unwrap();
        assert_eq!(claim(&queue, &automatic.id), None);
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

    #[test]
    fn delegated_descendants_orders_deepest_first_and_skips_independent_and_voice_threads() {
        let dir = tempfile::tempdir().unwrap();
        let queue = OrchestrationQueue::load(dir.path()).unwrap();

        // Delegated tree: parent -> child -> grandchild, plus an in-flight admission.
        let child = queue
            .admit_child(
                "parent",
                "scope",
                None,
                Some(ChildTask {
                    text: "child work".into(),
                    request_id: Some("delegate:child".into()),
                    options: "{}".into(),
                    wake_grant: Some("grant".into()),
                    inputs: DeliveryInputs::default(),
                    dispatch: None,
                }),
            )
            .unwrap();
        queue.publish_child(&child, None, None).unwrap();

        let grandchild = queue
            .admit_child(
                &child.id,
                "scope",
                None,
                Some(ChildTask {
                    text: "grandchild work".into(),
                    request_id: Some("delegate:grandchild".into()),
                    options: "{}".into(),
                    wake_grant: Some("grant".into()),
                    inputs: DeliveryInputs::default(),
                    dispatch: None,
                }),
            )
            .unwrap();
        queue.publish_child(&grandchild, None, None).unwrap();

        let admitted = queue
            .admit_child(
                "parent",
                "scope",
                None,
                Some(ChildTask {
                    text: "in-flight child".into(),
                    request_id: Some("delegate:admitted".into()),
                    options: "{}".into(),
                    wake_grant: None,
                    inputs: DeliveryInputs::default(),
                    dispatch: None,
                }),
            )
            .unwrap();

        // Independently launched (non-delegation) and voice-owned threads must be excluded.
        queue.register_thread("parent", "launched").unwrap();
        queue
            .save_enqueued("parent", "launched", "manual follow-up", None)
            .unwrap();
        let voice = queue
            .admit_child(
                VOICE_OWNER,
                "",
                None,
                Some(ChildTask {
                    text: "voice work".into(),
                    request_id: Some("delegate:voice".into()),
                    options: "{}".into(),
                    wake_grant: None,
                    inputs: DeliveryInputs::default(),
                    dispatch: None,
                }),
            )
            .unwrap();
        queue.publish_child(&voice, None, None).unwrap();

        let descendants = queue.delegated_descendants(&["parent".into()]);
        assert_eq!(descendants.len(), 3);
        assert_eq!(descendants[0], grandchild.id);
        assert!(descendants[1..].contains(&child.id));
        assert!(descendants[1..].contains(&admitted.id));
        assert!(!descendants.contains(&"launched".to_string()));
        assert!(!descendants.contains(&voice.id));

        // Providing both parent and child as roots omits roots without duplicating grandchild.
        let combined = queue.delegated_descendants(&["parent".into(), child.id.clone()]);
        assert_eq!(combined.len(), 2);
        assert!(combined.contains(&grandchild.id));
        assert!(combined.contains(&admitted.id));
    }

    #[test]
    fn deletion_prepare_and_forget_cancel_pending_work_and_clean_queue_state() {
        let dir = tempfile::tempdir().unwrap();
        let queue = OrchestrationQueue::load(dir.path()).unwrap();

        let child = queue
            .admit_child(
                "parent",
                "scope",
                None,
                Some(ChildTask {
                    text: "child work".into(),
                    request_id: Some("delegate:child".into()),
                    options: "{}".into(),
                    wake_grant: Some("grant".into()),
                    inputs: DeliveryInputs::default(),
                    dispatch: None,
                }),
            )
            .unwrap();
        let child_msg = queue.publish_child(&child, None, None).unwrap().unwrap();
        assert_eq!(
            queue
                .claim_for_reservation(
                    &child.id,
                    Some(&child_msg.id),
                    Ok(()),
                    Some("res-child"),
                    None
                )
                .unwrap(),
            Some((child_msg.id.clone(), "child work".into()))
        );

        let admitted = queue
            .admit_child(
                "parent",
                "scope",
                None,
                Some(ChildTask {
                    text: "pending admission".into(),
                    request_id: Some("delegate:admitted".into()),
                    options: "{}".into(),
                    wake_grant: None,
                    inputs: DeliveryInputs::default(),
                    dispatch: None,
                }),
            )
            .unwrap();

        // Independent thread where parent queued a message; deleting parent must not cancel it.
        queue.register_thread("parent", "launched").unwrap();
        let launched_msg = queue
            .save_enqueued("parent", "launched", "keep running", None)
            .unwrap();

        queue
            .store_transfer(ContextTransfer {
                id: "xfer-1".into(),
                source: "parent".into(),
                target: child.id.clone(),
                message_id: "m1".into(),
                text: "ctx".into(),
                target_scope: "scope".into(),
                delivered_to: None,
            })
            .unwrap();
        queue.update_triage("parent", |t| t.unread = true).unwrap();
        queue.update_triage(&child.id, |t| t.unread = true).unwrap();
        queue
            .batch_item("parent", "batch-1", "digest", 1, 0)
            .unwrap();

        let ids = HashSet::from(["parent".into(), child.id.clone(), admitted.id.clone()]);
        let reservations = queue.cancel_conversations_for_deletion(&ids).unwrap();
        assert_eq!(reservations, vec![(child.id.clone(), "res-child".into())]);
        assert_eq!(
            queue.get("parent", &child_msg.id).unwrap().status,
            QueueStatus::Cancelled
        );
        // Thread ownership remains intact until files are actually deleted.
        assert_eq!(
            queue.delegation_owners().get(&child.id).map(String::as_str),
            Some("parent")
        );
        // Unrelated launched thread stays queued.
        assert_eq!(
            queue.get("parent", &launched_msg.id).unwrap().status,
            QueueStatus::Queued
        );

        queue.forget_conversations(&ids).unwrap();
        drop(queue);

        let reopened = OrchestrationQueue::load(dir.path()).unwrap();
        assert!(!reopened.contains_thread(&child.id));
        assert!(reopened.delegation_owners().is_empty());
        assert!(reopened.transfers("parent").is_empty());
        assert!(!reopened.has_triage("parent"));
        assert!(!reopened.has_triage(&child.id));
        assert!(reopened.contains_thread("launched"));
        assert_eq!(
            reopened.get("parent", &launched_msg.id).unwrap().status,
            QueueStatus::Queued
        );
    }

    #[test]
    fn omnidirectional_cross_thread_queueing_preserves_parent_lineage_and_isolates_senders() {
        let dir = tempfile::tempdir().unwrap();
        let queue = OrchestrationQueue::load(dir.path()).unwrap();
        queue
            .register_scoped_thread("parent", "child_a", "scope-parent", None)
            .unwrap();
        queue
            .register_scoped_thread("parent", "child_b", "scope-parent", None)
            .unwrap();

        // Child A sends back to top-level parent via cross-scope without turning parent into a child.
        let (to_parent, created) = queue
            .save_submission(
                "child_a",
                "parent",
                "[Kivio: the agent in thread \"child_a\" (\"Child A\") sent this message, not the user.]\n\nNeed API token format",
                Some("send:c2p"),
                Some(format!("{CROSS_SCOPE_PREFIX}stamp_a:stamp_parent")),
                QueueStatus::Queued,
                false,
                None,
            )
            .unwrap();
        assert!(created);
        assert_eq!(queue.owner("parent"), None);
        assert_eq!(
            queue.sender_thread_id("parent", &to_parent.id).as_deref(),
            Some("child_a")
        );
        assert_eq!(queue.list_submitted("child_a", "parent").len(), 1);
        assert!(queue.list_submitted("child_b", "parent").is_empty());

        // Child A sends to sibling Child B without overriding Child B's owner ("parent").
        let (to_sibling, _) = queue
            .save_submission(
                "child_a",
                "child_b",
                "[Kivio: the agent in thread \"child_a\" (\"Child A\") sent this message, not the user.]\n\nSchema ready",
                Some("send:c2s"),
                Some(format!("{CROSS_SCOPE_PREFIX}stamp_a:stamp_b")),
                QueueStatus::Queued,
                false,
                None,
            )
            .unwrap();
        assert_eq!(queue.owner("child_b").as_deref(), Some("parent"));
        assert_eq!(
            queue.sender_thread_id("child_b", &to_sibling.id).as_deref(),
            Some("child_a")
        );
        // Ancestor walk remains acyclic.
        assert_eq!(queue.ancestor_grants("child_a").unwrap().len(), 1);
        assert_eq!(queue.ancestor_grants("child_b").unwrap().len(), 1);
        assert!(queue.ancestor_grants("parent").unwrap().is_empty());
    }

    #[test]
    fn omnidirectional_question_wake_takes_priority_lane_and_cancels_when_stale() {
        let dir = tempfile::tempdir().unwrap();
        let queue = OrchestrationQueue::load(dir.path()).unwrap();
        queue
            .register_scoped_thread("parent", "child", "scope-parent", None)
            .unwrap();
        let (delegated_task, _) = queue
            .save_submission(
                "parent",
                "child",
                "Deploy service",
                None,
                None,
                QueueStatus::Running,
                true,
                Some("grant_parent".into()),
            )
            .unwrap();

        // Normal cross-thread message queued on parent first.
        let (normal_msg, _) = queue
            .save_submission(
                "peer",
                "parent",
                "Background ping",
                None,
                Some(format!("{CROSS_SCOPE_PREFIX}peer:parent")),
                QueueStatus::Queued,
                false,
                None,
            )
            .unwrap();
        // Priority question wake arrives second on parent.
        let q_scope = format!(
            "{QUESTION_SCOPE_PREFIX}grant_parent:child:{}:ask_1",
            delegated_task.id
        );
        let (q_wake, _) = queue
            .save_submission(
                QUESTION_WAKE_OWNER,
                "parent",
                "Delegated task blocked on question ask_1",
                Some("question-wake:parent:ask_1"),
                Some(q_scope),
                QueueStatus::Queued,
                false,
                None,
            )
            .unwrap();
        // Sender attribution ignores internal @question-wake owner.
        assert_eq!(queue.sender_thread_id("parent", &q_wake.id), None);

        // Priority check: @question-wake claims ahead of earlier normal FIFO items!
        let q2_scope = format!(
            "{QUESTION_SCOPE_PREFIX}grant_parent:child:{}:ask_2",
            delegated_task.id
        );
        let (q_wake_2, _) = queue
            .save_submission(
                QUESTION_WAKE_OWNER,
                "parent",
                "Delegated task blocked on question ask_2",
                Some("question-wake:parent:ask_2"),
                Some(q2_scope),
                QueueStatus::Queued,
                false,
                None,
            )
            .unwrap();

        // Resolving ask_1 before drain cancels q_wake automatically!
        {
            let mut state = queue.state.lock().unwrap();
            queue
                .commit(&mut state, |snapshot| {
                    for msg in snapshot.threads.values_mut().flat_map(|q| &mut q.messages) {
                        if msg.status == QueueStatus::Queued
                            && msg
                                .question_wake_parts()
                                .is_some_and(|(_, _, _, qid)| qid == "ask_1")
                        {
                            msg.finish(QueueStatus::Cancelled, None);
                        }
                    }
                })
                .unwrap();
        }
        assert_eq!(
            queue.get(QUESTION_WAKE_OWNER, &q_wake.id).unwrap().status,
            QueueStatus::Cancelled
        );

        // Next claimed item on parent is q_wake_2 (ahead of normal_msg)!
        let claimed = queue.claim_next("parent", None, Ok(())).unwrap().unwrap();
        assert_eq!(claimed.0, q_wake_2.id);

        // Enqueue a third question wake, then finish the delegated child task -> cancels remaining queued question wakes!
        let q3_scope = format!(
            "{QUESTION_SCOPE_PREFIX}grant_parent:child:{}:ask_3",
            delegated_task.id
        );
        let (q_wake_3, _) = queue
            .save_submission(
                QUESTION_WAKE_OWNER,
                "parent",
                "Delegated task blocked on question ask_3",
                Some("question-wake:parent:ask_3"),
                Some(q3_scope),
                QueueStatus::Queued,
                false,
                None,
            )
            .unwrap();
        queue
            .finish_turn(
                "child",
                &delegated_task.id,
                AutomationTurnOutcome::Completed("Done".into()),
            )
            .unwrap();
        assert_eq!(
            queue.get(QUESTION_WAKE_OWNER, &q_wake_3.id).unwrap().status,
            QueueStatus::Cancelled
        );
        assert_eq!(
            queue.get("peer", &normal_msg.id).unwrap().status,
            QueueStatus::Queued
        );
    }

    #[test]
    fn omnidirectional_batched_inline_completion_followup_and_wait_guard() {
        let dir = tempfile::tempdir().unwrap();
        let queue = OrchestrationQueue::load(dir.path()).unwrap();
        queue
            .register_scoped_thread("parent", "child_1", "scope", None)
            .unwrap();
        queue
            .register_scoped_thread("parent", "child_2", "scope", None)
            .unwrap();
        queue
            .register_scoped_thread("parent", "child_big", "scope", None)
            .unwrap();

        let schema = serde_json::json!({
            "type": "object",
            "properties": {"ok": {"type": "boolean"}},
            "required": ["ok"],
            "additionalProperties": false
        });
        let (job1, _) = queue
            .save_with_inputs(
                "parent",
                "child_1",
                "Check status",
                None,
                None,
                QueueStatus::Running,
                true,
                Some("grant".into()),
                None,
                DeliveryInputs {
                    attachments: Vec::new(),
                    output_schema: Some(schema),
                },
            )
            .unwrap();
        queue
            .submit_output("child_1", &job1.id, serde_json::json!({"ok": true}))
            .unwrap();
        queue
            .finish_turn(
                "child_1",
                &job1.id,
                AutomationTurnOutcome::Completed(
                    "Check passed.\n/plan should stay literal inside result".into(),
                ),
            )
            .unwrap();

        let (job2, _) = queue
            .save_submission(
                "parent",
                "child_2",
                "Small sibling",
                None,
                None,
                QueueStatus::Running,
                true,
                Some("grant".into()),
            )
            .unwrap();
        queue
            .finish_turn(
                "child_2",
                &job2.id,
                AutomationTurnOutcome::Completed("Sibling summary".into()),
            )
            .unwrap();

        let (job_big, _) = queue
            .save_submission(
                "parent",
                "child_big",
                "Large report",
                None,
                None,
                QueueStatus::Running,
                true,
                Some("grant".into()),
            )
            .unwrap();
        queue
            .finish_turn(
                "child_big",
                &job_big.id,
                AutomationTurnOutcome::Completed("X".repeat(17_000)),
            )
            .unwrap();

        // Active waiter suppresses due notice collection for job1 while held.
        {
            let _guard = queue.guard_task_wait("parent", &job1.id);
            assert!(queue.has_active_waiter("parent", &job1.id));
            let due_while_waiting = queue.collect_due_notices("parent");
            assert!(!due_while_waiting.iter().any(|j| j.id == job1.id));
            assert_eq!(due_while_waiting.len(), 2);
        }
        assert!(!queue.has_active_waiter("parent", &job1.id));

        let due = queue.collect_due_notices("parent");
        assert_eq!(due.len(), 3);

        // Oversized middle item falls back to task_status without starving smaller siblings!
        let ordered = vec![due[0].clone(), due[2].clone(), due[1].clone()];
        let prompt =
            OrchestrationQueue::format_completion_wake_prompt_with_titles(&ordered, |id| {
                Some(format!("Title {id}"))
            });
        assert!(prompt.contains(&format!("<delegated_task_result task_id=\"{}\">", job1.id)));
        assert!(prompt.contains("Validated output:\n{\n  \"ok\": true\n}"));
        assert!(prompt.contains(&format!("<delegated_task_result task_id=\"{}\">", job2.id)));
        assert!(prompt.contains(&format!(
            "Read task_status with task_id \"{}\" for the result.",
            job_big.id
        )));
        // Slash commands inside <delegated_task_result> must never trip validate_automation_prompt!
        validate_automation_prompt(&prompt).unwrap();
        let single_prompt =
            OrchestrationQueue::format_completion_wake_prompt_with_titles(&ordered[..1], |_| None);
        assert_eq!(
            local_completion_task_id(&completion_message_id(&job1.id), &single_prompt),
            Some(job1.id.as_str())
        );

        // Reading a settled child untruncated acknowledges its completion notice, and sending a new
        // turn to that settled child qualifies as a follow-up delegation.
        assert!(queue.should_create_followup_delegation("parent", "child_1"));
        assert!(queue
            .acknowledge_completed_child_on_read("parent", "child_1")
            .unwrap());
        assert!(!queue
            .collect_due_notices("parent")
            .iter()
            .any(|j| j.id == job1.id));

        // Auto-steer fallback promotes to follow-up delegation with wake_grant.
        let (auto_entry, _) = queue
            .save_submission(
                "parent",
                "child_1",
                "Follow up",
                None,
                None,
                QueueStatus::Steering,
                false,
                None,
            )
            .unwrap();
        let settled = queue
            .settle_steer(
                "parent",
                &auto_entry.id,
                QueueStatus::Queued,
                None,
                Some("grant_followup".into()),
            )
            .unwrap();
        assert!(settled.is_delegation());
        assert!(settled.wakes_parent());
    }
}

// Wry requires the main thread on macOS. The desktop live check covers this path there.
#[cfg(all(test, not(target_os = "macos")))]
#[path = "orchestration_queue_direct_tests.rs"]
mod direct_tests;
