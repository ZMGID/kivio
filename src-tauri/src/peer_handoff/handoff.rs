//! Cross-machine conversation + uncommitted Git workspace live migration (`ThreadHandoff`).
//!
//! Coordinates:
//! 1. Inspecting matching repositories on linked peers by canonical Git remote identity
//!    (with optional auto-clone when missing),
//! 2. Packaging the source conversation's unpushed commits, staged index, dirty working tree,
//!    untracked files, and subagent branches into a `<= 50 MiB` Git bundle (`HandoffGit::pack`),
//! 3. Streaming bundle upload (`POST /peer/v1/handoff/upload-bundle`) with SHA-256 verification,
//! 4. Atomic worktree restoration (`HandoffGit::apply`), bounded conversation + attachment +
//!    subagent summary import (`POST /peer/v1/handoff/import`) with full `undo` rollback on failure,
//! 5. Marking the source conversation read-only with `{ movedToEnvironmentId, movedToLabel, movedToThreadId }`,
//! 6. Local user `adopt` on the destination host to lift `linkOrigin` fencing.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::{
    body::Bytes,
    http::{header, HeaderMap, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use base64::{engine::general_purpose::STANDARD, Engine as _};
use chrono::Utc;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use super::git::{
    moved_subagent_branch, resolve_canonical_repo_identity, HandoffApplyInput, HandoffExtra,
    HandoffExtraInput, HandoffGit, HandoffPackInput, HandoffPackage, HandoffSubagentBranch,
    MAX_HANDOFF_BUNDLE_BYTES, MOVED_BRANCH_PREFIX,
};
use super::store::{
    assert_not_fenced, ensure_private_dir, peer_http_client, probe_timeout_for_url,
    AuthenticatedIncomingLink, ConversationLinkOrigin, ConversationMovedSource,
    ConversationMovedTarget, PeerAccessLevel, PeerLinkErrorReason, PeerLinkStore,
    LINK_EXPIRES_AT_HEADER, LINK_LABEL_HEADER, MODE_LIMIT_HEADER, SENDER_THREAD_HEADER,
};

pub const HANDOFF_INSPECT_REPO_PATH: &str = "/peer/v1/handoff/inspect-repo";
pub const HANDOFF_UPLOAD_BUNDLE_PATH: &str = "/peer/v1/handoff/upload-bundle";
pub const HANDOFF_IMPORT_PATH: &str = "/peer/v1/handoff/import";

pub const HANDOFF_ID_HEADER: &str = "x-kivio-handoff-id";
pub const BUNDLE_SHA256_HEADER: &str = "x-kivio-bundle-sha256";

const PENDING_UPLOAD_TTL_MS: i64 = 15 * 60 * 1000;
const MAX_IMPORTED_MESSAGES: usize = 2_000;
const MAX_IMPORTED_MESSAGE_CHARS: usize = 200_000;
const MAX_IMPORTED_MESSAGES_BYTES: usize = 4 * 1024 * 1024;
const MAX_CARRIED_ATTACHMENT_BYTES: usize = 10 * 1024 * 1024;
const MAX_SINGLE_ATTACHMENT_BYTES: u64 = 4 * 1024 * 1024;
const MAX_SUBAGENTS_CARRIED: usize = 500;
const MAX_SUBAGENT_REPORT_CHARS: usize = 8_000;
const MAX_SUBAGENT_TOTAL_CHARS: usize = 150_000;

const DEFAULT_CONTINUATION_WITH_GIT: &str = "This conversation was just moved here from another machine, with its conversation history and uncommitted Git workspace. Continue where it left off.";
const DEFAULT_CONTINUATION_NO_GIT: &str = "This conversation was moved here from another machine with its conversation history. Continue where it left off.";
const LFS_GUIDANCE_NOTICE: &str = " Note: Git LFS files in this checkout arrived as pointers. Pull LFS objects only from a trusted remote already configured on this machine.";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct HandoffProjectChoice {
    pub id: String,
    pub name: String,
    pub root_path: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ThreadHandoffOption {
    pub environment_id: Uuid,
    pub label: String,
    pub status: String,
    pub access: PeerAccessLevel,
    pub eligible: bool,
    pub project_id: Option<String>,
    pub project_selection_required: bool,
    pub project_choices: Vec<HandoffProjectChoice>,
    pub can_auto_clone: bool,
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadHandoffOptionsResponse {
    pub thread_id: String,
    pub canonical_repo_key: Option<String>,
    pub remote_url: Option<String>,
    pub can_pack_git: bool,
    pub options: Vec<ThreadHandoffOption>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadHandoffStartInput {
    pub thread_id: String,
    pub environment_id: Uuid,
    #[serde(default)]
    pub project_id: Option<String>,
    #[serde(default)]
    pub auto_clone: bool,
    #[serde(default)]
    pub auto_clone_parent_dir: Option<String>,
    #[serde(default)]
    pub continuation_prompt: Option<String>,
    #[serde(default)]
    pub resume_on_arrival: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ThreadHandoffStatus {
    /// `"pending" | "departing" | "departed" | "failed"`
    pub state: String,
    pub handoff_id: String,
    pub moved_to_environment_id: String,
    pub moved_to_label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub moved_to_thread_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    #[serde(default)]
    pub lfs: bool,
    #[serde(default)]
    pub fenced: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportedAttachmentPayload {
    pub id: String,
    pub attachment_type: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text_content: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bytes_base64: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportedMessagePayload {
    pub id: String,
    pub role: String,
    pub content: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<String>,
    pub timestamp: i64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<ImportedAttachmentPayload>,
}

#[derive(Debug, Clone)]
pub struct SourceSubagentSummary {
    pub title: String,
    pub status: String,
    pub prompt: String,
    pub report: String,
    pub worktree_path: Option<PathBuf>,
    pub branch: Option<String>,
}

#[derive(Debug, Clone)]
pub struct SourceThreadSnapshot {
    pub id: String,
    pub title: String,
    pub archived: bool,
    pub is_busy: bool,
    pub has_running_subagents: bool,
    pub link_origin: Option<ConversationLinkOrigin>,
    pub moved_to: Option<ConversationMovedTarget>,
    pub project_id: Option<String>,
    pub project_name: Option<String>,
    pub cwd: Option<PathBuf>,
    pub tracked_folders: Vec<(PathBuf, String)>,
    pub carried_subagent_branches: Vec<String>,
    pub subagents: Vec<SourceSubagentSummary>,
    pub messages: Vec<ImportedMessagePayload>,
    pub provider_id: String,
    pub model: String,
    pub agent_runtime: crate::chat::AgentRuntimeConfig,
    pub caller_mode_ceiling: PeerAccessLevel,
}

#[derive(Debug, Clone)]
pub struct ArrivingThreadImport {
    pub handoff_id: String,
    pub source_environment_id: String,
    pub source_label: String,
    pub source_thread_id: String,
    pub project_id: Option<String>,
    pub title: String,
    pub provider_id: String,
    pub model: String,
    pub agent_runtime: crate::chat::AgentRuntimeConfig,
    pub effective_access: PeerAccessLevel,
    pub link_origin: ConversationLinkOrigin,
    pub worktree_path: Option<PathBuf>,
    pub branch: Option<String>,
    pub subagent_branches: Vec<String>,
    pub messages: Vec<ImportedMessagePayload>,
    pub continuation_prompt: String,
    pub resume_on_arrival: bool,
}

/// Domain adapter so `ThreadHandoff` works identically against Tauri `AppHandle` storage
/// and standalone multi-instance TCP + temporary Git repository integration tests.
pub trait HandoffHostBackend: Send + Sync + 'static {
    fn list_projects(&self) -> Result<Vec<HandoffProjectChoice>, String>;

    fn can_auto_clone(&self) -> bool;

    fn auto_clone_repository<'a>(
        &'a self,
        remote_url: &'a str,
        parent_dir: Option<&'a str>,
        preferred_name: &'a str,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<HandoffProjectChoice, String>> + Send + 'a>,
    >;

    fn load_source_thread<'a>(
        &'a self,
        thread_id: &'a str,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<SourceThreadSnapshot, String>> + Send + 'a>,
    >;

    fn mark_source_departed<'a>(
        &'a self,
        thread_id: &'a str,
        moved: ConversationMovedTarget,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), String>> + Send + 'a>>;

    fn import_arriving_thread<'a>(
        &'a self,
        arriving: ArrivingThreadImport,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<String, String>> + Send + 'a>>;

    fn adopt_fenced_thread<'a>(
        &'a self,
        thread_id: &'a str,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<bool, String>> + Send + 'a>>;
}

// ============================================================================
// Production Tauri AppHandle Implementation of HandoffHostBackend
// ============================================================================

pub struct AppHandoffHostBackend {
    app: tauri::AppHandle,
    store: PeerLinkStore,
}

impl AppHandoffHostBackend {
    pub fn new(app: tauri::AppHandle, store: PeerLinkStore) -> Self {
        Self { app, store }
    }

    fn default_clone_parent(&self) -> Option<PathBuf> {
        if let Ok(projects) = crate::chat::storage::get_projects(&self.app) {
            for proj in projects {
                if let Some(root) = proj.root_path {
                    if let Some(parent) = Path::new(&root).parent() {
                        if parent.is_dir() {
                            return Some(parent.to_path_buf());
                        }
                    }
                }
            }
        }
        use tauri::Manager as _;
        let dir = self.app.path().app_data_dir().ok()?.join("projects");
        let _ = fs::create_dir_all(&dir);
        Some(dir)
    }
}

impl HandoffHostBackend for AppHandoffHostBackend {
    fn list_projects(&self) -> Result<Vec<HandoffProjectChoice>, String> {
        let projects = crate::chat::storage::get_projects(&self.app)?;
        Ok(projects
            .into_iter()
            .filter_map(|p| {
                let root = p.root_path?.trim().to_owned();
                (!root.is_empty()).then_some(HandoffProjectChoice {
                    id: p.id,
                    name: p.name,
                    root_path: root,
                })
            })
            .collect())
    }

    fn can_auto_clone(&self) -> bool {
        self.default_clone_parent().is_some()
    }

    fn auto_clone_repository<'a>(
        &'a self,
        remote_url: &'a str,
        parent_dir: Option<&'a str>,
        preferred_name: &'a str,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<HandoffProjectChoice, String>> + Send + 'a>,
    > {
        Box::pin(async move {
            let parent = match parent_dir.map(str::trim).filter(|s| !s.is_empty()) {
                Some(explicit) => PathBuf::from(explicit),
                None => self
                    .default_clone_parent()
                    .ok_or_else(|| "No destination parent folder available for auto-clone.".to_string())?,
            };
            let clean_base = sanitize_folder_slug(preferred_name);
            let mut folder_name = clean_base.clone();
            let mut suffix = 2u32;
            while parent.join(&folder_name).exists()
                || crate::chat::storage::find_project_by_name(&self.app, &folder_name)?
                    .is_some()
            {
                folder_name = format!("{clean_base}-{suffix}");
                suffix += 1;
            }
            let cloned = crate::chat::project_clone::clone_project(
                &self.app,
                remote_url,
                &parent.to_string_lossy(),
                &folder_name,
            )
            .await?;
            Ok(HandoffProjectChoice {
                id: cloned.id,
                name: cloned.name,
                root_path: cloned.root_path.unwrap_or_default(),
            })
        })
    }

    fn load_source_thread<'a>(
        &'a self,
        thread_id: &'a str,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<SourceThreadSnapshot, String>> + Send + 'a>,
    > {
        Box::pin(async move {
            use tauri::Manager as _;
            let conv = crate::chat::storage::load_conversation(&self.app, thread_id)?;
            let is_busy = self
                .app
                .try_state::<crate::state::AppState>()
                .is_some_and(|st| {
                    st.chat_protocol().single_running_id(thread_id).is_some()
                        || st.chat_runtime().has_active_reply(thread_id)
                });

            let project = crate::chat::storage::resolve_conversation_project(&self.app, &conv)?;
            let cwd = if let Some(wt) = &conv.worktree {
                Some(PathBuf::from(&wt.path))
            } else if let Some(ext) = &conv.external_cwd {
                Some(PathBuf::from(ext))
            } else {
                project
                    .as_ref()
                    .and_then(|p| p.root_path.as_ref())
                    .map(PathBuf::from)
            };

            let tracked_folders: Vec<(PathBuf, String)> = conv
                .additional_directories
                .iter()
                .map(|d| (PathBuf::from(&d.path), d.display_name().to_owned()))
                .collect();

            // Gather subagent records & delegated child threads
            let mut has_running_subagents = false;
            let mut subagents = Vec::new();
            if let Ok(records) =
                crate::chat::sub_agent::lifecycle::discover(&self.app, thread_id).await
            {
                for rec in records {
                    if rec.status == crate::chat::sub_agent::registry::AgentStatus::Running {
                        has_running_subagents = true;
                    }
                    subagents.push(SourceSubagentSummary {
                        title: rec.display_name.clone(),
                        status: format!("{:?}", rec.status).to_ascii_lowercase(),
                        prompt: rec
                            .activity
                            .clone()
                            .unwrap_or_else(|| rec.agent_type.clone()),
                        report: fs::read_to_string(&rec.output_file).unwrap_or_default(),
                        worktree_path: None,
                        branch: None,
                    });
                }
            }

            let attachments_dir =
                crate::chat::storage::conversation_attachments_path(&self.app, thread_id).ok();
            let messages = extract_bounded_messages(&conv.messages, attachments_dir.as_deref());

            let peer_meta = self.store.get_thread_metadata(thread_id).unwrap_or_default();

            let caller_mode_ceiling = if crate::chat::orchestration::is_read_only(&conv)
                || peer_meta.moved_to.is_some()
            {
                PeerAccessLevel::ReadOnly
            } else if peer_meta
                .link_origin
                .as_ref()
                .is_some_and(|o| o.is_fenced())
            {
                peer_meta
                    .link_origin
                    .as_ref()
                    .map(|o| o.access)
                    .unwrap_or(PeerAccessLevel::WorkspaceWrite)
            } else {
                PeerAccessLevel::FullAccess
            };

            Ok(SourceThreadSnapshot {
                id: conv.id,
                title: conv.title,
                archived: conv.archived,
                is_busy,
                has_running_subagents,
                link_origin: peer_meta.link_origin,
                moved_to: peer_meta.moved_to,
                project_id: project.as_ref().map(|p| p.id.clone()).or(conv.project_id),
                project_name: project.map(|p| p.name),
                cwd,
                tracked_folders,
                carried_subagent_branches: peer_meta.moved_subagent_branches,
                subagents,
                messages,
                provider_id: conv.provider_id,
                model: conv.model,
                agent_runtime: conv.agent_runtime,
                caller_mode_ceiling,
            })
        })
    }

    fn mark_source_departed<'a>(
        &'a self,
        thread_id: &'a str,
        moved: ConversationMovedTarget,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), String>> + Send + 'a>> {
        Box::pin(async move {
            use tauri::Emitter as _;
            let payload_event = json!({
                "threadId": thread_id,
                "state": "departed",
                "movedTo": moved,
            });
            self.store.update_thread_metadata(thread_id, |meta| {
                meta.moved_to = Some(moved);
            })?;
            crate::chat::repository::repository(&self.app)
                .mutate(&self.app, thread_id, move |conv| {
                    conv.updated_at = chrono::Local::now().timestamp();
                    Ok(())
                })
                .await
                .map_err(crate::chat::repository::repository_error)?;
            let _ = self.app.emit("kivio-peer-handoff-changed", payload_event);
            Ok(())
        })
    }

    fn import_arriving_thread<'a>(
        &'a self,
        arriving: ArrivingThreadImport,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<String, String>> + Send + 'a>>
    {
        Box::pin(async move {
            use tauri::Emitter as _;
            let new_id = format!("conv_moved_{}", Uuid::new_v4().simple());
            let now = chrono::Local::now().timestamp();

            let mut runtime = arriving.agent_runtime;
            clamp_runtime_to_access(&mut runtime, arriving.effective_access);

            let att_dir =
                crate::chat::storage::conversation_attachments_dir(&self.app, &new_id)?;
            let mut chat_messages = Vec::with_capacity(arriving.messages.len());
            for m in arriving.messages {
                let mut saved_atts = Vec::new();
                for att in m.attachments {
                    if let Some(raw_b64) = att.bytes_base64 {
                        if let Ok(bytes) = STANDARD.decode(raw_b64) {
                            let safe_name = sanitize_attachment_filename(&att.name);
                            let rel_name = format!("{}_{}", Uuid::new_v4().simple(), safe_name);
                            let dest = att_dir.join(&rel_name);
                            if fs::write(&dest, &bytes).is_ok() {
                                saved_atts.push(crate::chat::Attachment {
                                    id: att.id,
                                    attachment_type: att.attachment_type,
                                    name: att.name,
                                    path: rel_name,
                                    content: None,
                                });
                            }
                        }
                    } else if att.text_content.is_some() {
                        saved_atts.push(crate::chat::Attachment {
                            id: att.id,
                            attachment_type: att.attachment_type,
                            name: att.name,
                            path: "memory://".into(),
                            content: att.text_content,
                        });
                    }
                }
                chat_messages.push(crate::chat::ChatMessage {
                    turn_model: None,
                    turn_diff: None,
                    id: m.id,
                    role: m.role,
                    content: m.content,
                    delegation_task_id: None,
                    bot_direct_message: None,
                    bot_direct_reply_to: None,
                    irc_message: None,
                    attachments: saved_atts,
                    reasoning: m.reasoning,
                    artifacts: Vec::new(),
                    tool_calls: Vec::new(),
                    segments: Vec::new(),
                    agent_plan: None,
                    api_messages: Vec::new(),
                    model_messages: Vec::new(),
                    active_skill_id: None,
                    run_entry: None,
                    stream_outcome: Some("completed".into()),
                    run_duration_ms: None,
                    degraded: None,
                    usage: None,
                    anchor_usage: None,
                    cache_pair_input: None,
                    cache_pair_read: None,
                    group_id: None,
                    provider_id: None,
                    model: None,
                    timestamp: m.timestamp,
                });
            }

            let worktree = arriving.worktree_path.as_ref().map(|wt| {
                crate::chat::types::ConversationWorktree {
                    path: wt.to_string_lossy().into_owned(),
                    branch: arriving
                        .branch
                        .clone()
                        .unwrap_or_else(|| format!("handoff/{}", &arriving.handoff_id[..8.min(arriving.handoff_id.len())])),
                }
            });
            let external_cwd = arriving
                .worktree_path
                .as_ref()
                .map(|wt| wt.to_string_lossy().into_owned());

            let conv = crate::chat::Conversation {
                id: new_id.clone(),
                revision: 0,
                goal_state: None,
                agent_runtime: runtime,
                builtin_history: None,
                external_history: None,
                agent_handoffs: Vec::new(),
                external_cwd,
                worktree,
                runtime_locked: false,
                title: arriving.title,
                provider_id: arriving.provider_id,
                model: arriving.model,
                messages: chat_messages,
                active_skill_id: None,
                assistant_id: None,
                assistant_snapshot: None,
                created_at: now,
                updated_at: now,
                pinned: false,
                archived: false,
                folder: None,
                project_id: arriving.project_id,
                set_id: None,
                bot_id: None,
                context_state: Default::default(),
                agent_todo_state: Default::default(),
                agent_plan_state: Default::default(),
                knowledge_base_ids: Vec::new(),
                force_knowledge_search: false,
                additional_directories: Vec::new(),
                thinking_level: None,
                web_search_mode: None,
                reply_models: Vec::new(),
                group_selections: HashMap::new(),
                forked_from: None,
            };

            crate::chat::repository::repository(&self.app)
                .create(&self.app, conv)
                .await
                .map_err(crate::chat::repository::repository_error)?;

            let moved_from = ConversationMovedSource {
                handoff_id: arriving.handoff_id.clone(),
                source_environment_id: arriving.source_environment_id,
                source_label: arriving.source_label,
                source_thread_id: arriving.source_thread_id,
                moved_at: now,
            };
            let link_origin = arriving.link_origin;
            let sub_branches = arriving.subagent_branches;
            self.store.update_thread_metadata(&new_id, |meta| {
                meta.link_origin = Some(link_origin);
                meta.moved_from = Some(moved_from);
                meta.moved_subagent_branches = sub_branches;
            })?;

            if arriving.resume_on_arrival && !arriving.continuation_prompt.trim().is_empty() {
                if let Some(grant) =
                    crate::chat::orchestration::credential_grant(&self.app, &new_id)
                {
                    let _ = crate::chat::orchestration::enqueue_workspace_event(
                        &self.app,
                        &new_id,
                        &grant,
                        arriving.continuation_prompt.trim(),
                        &format!("handoff-continue:{}", arriving.handoff_id),
                    )
                    .await;
                }
            }

            let _ = self.app.emit(
                "kivio-peer-handoff-changed",
                json!({ "threadId": new_id, "state": "arrived" }),
            );
            Ok(new_id)
        })
    }

    fn adopt_fenced_thread<'a>(
        &'a self,
        thread_id: &'a str,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<bool, String>> + Send + 'a>> {
        Box::pin(async move {
            use tauri::Emitter as _;
            let _ = crate::chat::storage::load_conversation(&self.app, thread_id)?;
            let existing = self.store.get_thread_metadata(thread_id).unwrap_or_default();
            if existing.link_origin.is_none() {
                return Err("This conversation did not arrive from a linked environment.".into());
            }
            let mut changed = false;
            self.store.update_thread_metadata(thread_id, |meta| {
                if let Some(origin) = meta.link_origin.as_mut() {
                    if origin.fenced {
                        origin.fenced = false;
                        changed = true;
                    }
                }
            })?;
            if changed {
                let _ = self.app.emit(
                    "kivio-peer-handoff-changed",
                    json!({ "threadId": thread_id, "state": "adopted" }),
                );
            }
            Ok(changed)
        })
    }
}

// ============================================================================
// Headless / Multi-Instance Test Implementation of HandoffHostBackend
// ============================================================================

#[derive(Clone)]
pub struct HeadlessHandoffBackend {
    pub projects_root: PathBuf,
    pub projects: Arc<Mutex<Vec<HandoffProjectChoice>>>,
    pub threads: Arc<Mutex<HashMap<String, SourceThreadSnapshot>>>,
    pub fail_import_reason: Arc<Mutex<Option<String>>>,
}

impl HeadlessHandoffBackend {
    pub fn new(projects_root: PathBuf) -> Self {
        let _ = fs::create_dir_all(&projects_root);
        Self {
            projects_root,
            projects: Arc::new(Mutex::new(Vec::new())),
            threads: Arc::new(Mutex::new(HashMap::new())),
            fail_import_reason: Arc::new(Mutex::new(None)),
        }
    }

    pub fn register_project(&self, id: &str, name: &str, root_path: &Path) {
        self.projects.lock().push(HandoffProjectChoice {
            id: id.to_owned(),
            name: name.to_owned(),
            root_path: root_path.to_string_lossy().into_owned(),
        });
    }

    pub fn upsert_thread(&self, thread: SourceThreadSnapshot) {
        self.threads.lock().insert(thread.id.clone(), thread);
    }

    pub fn get_thread(&self, thread_id: &str) -> Option<SourceThreadSnapshot> {
        self.threads.lock().get(thread_id).cloned()
    }

    pub fn set_fail_import(&self, reason: Option<String>) {
        *self.fail_import_reason.lock() = reason;
    }
}

impl HandoffHostBackend for HeadlessHandoffBackend {
    fn list_projects(&self) -> Result<Vec<HandoffProjectChoice>, String> {
        Ok(self.projects.lock().clone())
    }

    fn can_auto_clone(&self) -> bool {
        true
    }

    fn auto_clone_repository<'a>(
        &'a self,
        remote_url: &'a str,
        parent_dir: Option<&'a str>,
        preferred_name: &'a str,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<HandoffProjectChoice, String>> + Send + 'a>,
    > {
        Box::pin(async move {
            let parent = parent_dir
                .map(PathBuf::from)
                .unwrap_or_else(|| self.projects_root.clone());
            fs::create_dir_all(&parent).map_err(|e| e.to_string())?;
            let slug = sanitize_folder_slug(preferred_name);
            let dest = parent.join(format!("{slug}-{}", &Uuid::new_v4().simple().to_string()[..6]));
            let out = tokio::process::Command::new("git")
                .args(["-c", "protocol.ext.allow=never", "clone", "--", remote_url])
                .arg(&dest)
                .env("GIT_TERMINAL_PROMPT", "0")
                .output()
                .await
                .map_err(|e| format!("git clone failed: {e}"))?;
            if !out.status.success() {
                return Err(format!(
                    "git clone failed: {}",
                    String::from_utf8_lossy(&out.stderr).trim()
                ));
            }
            let choice = HandoffProjectChoice {
                id: format!("proj_{}", Uuid::new_v4().simple()),
                name: slug,
                root_path: dest.to_string_lossy().into_owned(),
            };
            self.projects.lock().push(choice.clone());
            Ok(choice)
        })
    }

    fn load_source_thread<'a>(
        &'a self,
        thread_id: &'a str,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<SourceThreadSnapshot, String>> + Send + 'a>,
    > {
        Box::pin(async move {
            self.threads
                .lock()
                .get(thread_id)
                .cloned()
                .ok_or_else(|| format!("Thread {thread_id} not found."))
        })
    }

    fn mark_source_departed<'a>(
        &'a self,
        thread_id: &'a str,
        moved: ConversationMovedTarget,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), String>> + Send + 'a>> {
        Box::pin(async move {
            let mut guard = self.threads.lock();
            let thread = guard
                .get_mut(thread_id)
                .ok_or_else(|| format!("Thread {thread_id} not found."))?;
            thread.moved_to = Some(moved);
            thread.caller_mode_ceiling = PeerAccessLevel::ReadOnly;
            Ok(())
        })
    }

    fn import_arriving_thread<'a>(
        &'a self,
        arriving: ArrivingThreadImport,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<String, String>> + Send + 'a>>
    {
        Box::pin(async move {
            if let Some(reason) = self.fail_import_reason.lock().clone() {
                return Err(reason);
            }
            let new_id = format!("conv_moved_{}", Uuid::new_v4().simple());
            let mut runtime = arriving.agent_runtime;
            clamp_runtime_to_access(&mut runtime, arriving.effective_access);
            let mut msgs = arriving.messages;
            if arriving.resume_on_arrival && !arriving.continuation_prompt.trim().is_empty() {
                msgs.push(ImportedMessagePayload {
                    id: format!("msg_{}", Uuid::new_v4()),
                    role: "user".into(),
                    content: arriving.continuation_prompt,
                    reasoning: None,
                    timestamp: Utc::now().timestamp_millis(),
                    attachments: Vec::new(),
                });
            }
            let snap = SourceThreadSnapshot {
                id: new_id.clone(),
                title: arriving.title,
                archived: false,
                is_busy: false,
                has_running_subagents: false,
                link_origin: Some(arriving.link_origin.clone()),
                moved_to: None,
                project_id: arriving.project_id,
                project_name: None,
                cwd: arriving.worktree_path,
                tracked_folders: Vec::new(),
                carried_subagent_branches: arriving.subagent_branches,
                subagents: Vec::new(),
                messages: msgs,
                provider_id: arriving.provider_id,
                model: arriving.model,
                agent_runtime: runtime,
                caller_mode_ceiling: arriving.effective_access,
            };
            self.threads.lock().insert(new_id.clone(), snap);
            Ok(new_id)
        })
    }

    fn adopt_fenced_thread<'a>(
        &'a self,
        thread_id: &'a str,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<bool, String>> + Send + 'a>> {
        Box::pin(async move {
            let mut guard = self.threads.lock();
            let thread = guard
                .get_mut(thread_id)
                .ok_or_else(|| format!("Thread {thread_id} not found."))?;
            let Some(origin) = thread.link_origin.as_mut() else {
                return Err("Thread was not created from a linked environment.".into());
            };
            let was_fenced = origin.fenced;
            origin.fenced = false;
            thread.caller_mode_ceiling = PeerAccessLevel::FullAccess;
            Ok(was_fenced)
        })
    }
}

// ============================================================================
// Pending Bundle Uploads & ThreadHandoff Engine
// ============================================================================

#[allow(dead_code)]
#[derive(Debug, Clone)]
struct PendingBundleUpload {
    link_id: Uuid,
    handoff_id: String,
    bundle_path: PathBuf,
    size_bytes: u64,
    expires_at_ms: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InspectRepoRequest {
    pub canonical_repo_key: Option<String>,
    pub remote_url: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InspectRepoResponse {
    pub matches: Vec<HandoffProjectChoice>,
    pub can_auto_clone: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteBundleRef {
    pub upload_id: String,
    pub branch: Option<String>,
    pub tip: String,
    pub snapshot: String,
    #[serde(default)]
    pub subagent_branches: Vec<HandoffSubagentBranch>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteImportRequest {
    pub handoff_id: String,
    pub source_environment_id: String,
    pub source_label: String,
    pub source_thread_id: String,
    #[serde(default)]
    pub project_id: Option<String>,
    #[serde(default)]
    pub auto_clone: bool,
    #[serde(default)]
    pub auto_clone_parent_dir: Option<String>,
    #[serde(default)]
    pub remote_url: Option<String>,
    #[serde(default)]
    pub preferred_project_name: Option<String>,
    pub title: String,
    pub provider_id: String,
    pub model: String,
    pub agent_runtime: crate::chat::AgentRuntimeConfig,
    pub messages: Vec<ImportedMessagePayload>,
    pub continuation_prompt: String,
    #[serde(default)]
    pub resume_on_arrival: bool,
    #[serde(default)]
    pub bundle: Option<RemoteBundleRef>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteImportResponse {
    pub thread_id: String,
    pub environment_id: Uuid,
    pub label: String,
    pub worktree_path: Option<String>,
    pub branch: Option<String>,
    pub fenced: bool,
}

#[derive(Clone)]
pub struct ThreadHandoffManager {
    store: PeerLinkStore,
    git: HandoffGit,
    backend: Arc<dyn HandoffHostBackend>,
    uploads: Arc<Mutex<HashMap<String, PendingBundleUpload>>>,
    in_flight: Arc<Mutex<HashMap<String, String>>>,
}

impl ThreadHandoffManager {
    pub fn new(
        store: PeerLinkStore,
        git: HandoffGit,
        backend: Arc<dyn HandoffHostBackend>,
    ) -> Self {
        Self {
            store,
            git,
            backend,
            uploads: Arc::new(Mutex::new(HashMap::new())),
            in_flight: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    pub fn git(&self) -> &HandoffGit {
        &self.git
    }

    pub fn backend(&self) -> &Arc<dyn HandoffHostBackend> {
        &self.backend
    }

    /// Inspects all linked peers to determine where `thread_id` can migrate (matching projects
    /// by canonical Git remote identity, or offering `canAutoClone` when missing).
    pub async fn options(&self, thread_id: &str) -> Result<ThreadHandoffOptionsResponse, String> {
        let source = self.backend.load_source_thread(thread_id).await?;
        let repo_identity = match &source.cwd {
            Some(cwd) => resolve_canonical_repo_identity(cwd).await,
            None => None,
        };
        let can_pack_git = match &source.cwd {
            Some(cwd) => self.git.can_pack(cwd).await,
            None => true,
        };
        let canonical_key = repo_identity.as_ref().map(|r| r.canonical_key.clone());
        let remote_url = repo_identity.and_then(|r| r.remote_url);

        let links = self.store.list_outgoing().await;
        let mut options = Vec::with_capacity(links.len());

        for summary in links {
            let env_id = summary.link.environment_id;
            let label = summary.link.label.clone();
            let access = summary.link.access;
            let status = summary.status.clone();

            if status != "reachable" {
                options.push(ThreadHandoffOption {
                    environment_id: env_id,
                    label,
                    status: status.clone(),
                    access,
                    eligible: false,
                    project_id: None,
                    project_selection_required: false,
                    project_choices: Vec::new(),
                    can_auto_clone: false,
                    reason: Some(if status == "expired" {
                        "The peer link expired.".into()
                    } else {
                        "Peer is currently unreachable.".into()
                    }),
                });
                continue;
            }
            if !access.can_write() {
                options.push(ThreadHandoffOption {
                    environment_id: env_id,
                    label,
                    status,
                    access,
                    eligible: false,
                    project_id: None,
                    project_selection_required: false,
                    project_choices: Vec::new(),
                    can_auto_clone: false,
                    reason: Some("Read-only peer links cannot accept migrated conversations.".into()),
                });
                continue;
            }
            if source.cwd.is_some() && !can_pack_git {
                options.push(ThreadHandoffOption {
                    environment_id: env_id,
                    label,
                    status,
                    access,
                    eligible: false,
                    project_id: None,
                    project_selection_required: false,
                    project_choices: Vec::new(),
                    can_auto_clone: false,
                    reason: Some(
                        "This conversation's folder is not a Git repository with a commit.".into(),
                    ),
                });
                continue;
            }

            if source.cwd.is_none() {
                options.push(ThreadHandoffOption {
                    environment_id: env_id,
                    label,
                    status,
                    access,
                    eligible: true,
                    project_id: None,
                    project_selection_required: false,
                    project_choices: Vec::new(),
                    can_auto_clone: false,
                    reason: None,
                });
                continue;
            }

            match self
                .inspect_remote_repo(env_id, canonical_key.clone(), remote_url.clone())
                .await
            {
                Ok(inspected) => {
                    if inspected.matches.len() == 1 {
                        options.push(ThreadHandoffOption {
                            environment_id: env_id,
                            label,
                            status,
                            access,
                            eligible: true,
                            project_id: Some(inspected.matches[0].id.clone()),
                            project_selection_required: false,
                            project_choices: inspected.matches,
                            can_auto_clone: false,
                            reason: None,
                        });
                    } else if inspected.matches.len() > 1 {
                        options.push(ThreadHandoffOption {
                            environment_id: env_id,
                            label,
                            status,
                            access,
                            eligible: true,
                            project_id: None,
                            project_selection_required: true,
                            project_choices: inspected.matches,
                            can_auto_clone: false,
                            reason: Some(
                                "Multiple matching repositories exist on that machine; choose one."
                                    .into(),
                            ),
                        });
                    } else {
                        let can_clone = inspected.can_auto_clone
                            && access == PeerAccessLevel::FullAccess
                            && remote_url.is_some();
                        options.push(ThreadHandoffOption {
                            environment_id: env_id,
                            label,
                            status,
                            access,
                            eligible: can_clone,
                            project_id: None,
                            project_selection_required: !can_clone,
                            project_choices: Vec::new(),
                            can_auto_clone: can_clone,
                            reason: Some(if can_clone {
                                "Repository not yet registered there; Kivio can auto-clone it during handoff.".into()
                            } else {
                                "No project on that machine matches this Git repository.".into()
                            }),
                        });
                    }
                }
                Err(err) => {
                    options.push(ThreadHandoffOption {
                        environment_id: env_id,
                        label,
                        status,
                        access,
                        eligible: false,
                        project_id: None,
                        project_selection_required: false,
                        project_choices: Vec::new(),
                        can_auto_clone: false,
                        reason: Some(err),
                    });
                }
            }
        }

        Ok(ThreadHandoffOptionsResponse {
            thread_id: thread_id.to_owned(),
            canonical_repo_key: canonical_key,
            remote_url,
            can_pack_git,
            options,
        })
    }

    async fn inspect_remote_repo(
        &self,
        environment_id: Uuid,
        canonical_repo_key: Option<String>,
        remote_url: Option<String>,
    ) -> Result<InspectRepoResponse, String> {
        let resolved = self
            .store
            .resolve(environment_id)
            .await
            .map_err(|e| e.message)?;
        let client = peer_http_client(&resolved.url);
        let resp = client
            .post(format!("{}{HANDOFF_INSPECT_REPO_PATH}", resolved.url))
            .bearer_auth(&resolved.token)
            .timeout(probe_timeout_for_url(&resolved.url))
            .json(&InspectRepoRequest {
                canonical_repo_key,
                remote_url,
            })
            .send()
            .await
            .map_err(|e| format!("Failed to inspect destination repositories: {e}"))?;
        if !resp.status().is_success() {
            let status = resp.status().as_u16();
            let detail = resp
                .json::<Value>()
                .await
                .ok()
                .and_then(|v| v["message"].as_str().map(str::to_owned))
                .unwrap_or_else(|| format!("HTTP {status}"));
            return Err(detail);
        }
        self.store.record_outgoing_expiry_header(
            environment_id,
            resp.headers()
                .get(LINK_EXPIRES_AT_HEADER)
                .and_then(|v| v.to_str().ok()),
        );
        resp.json::<InspectRepoResponse>()
            .await
            .map_err(|e| format!("Invalid destination repository response: {e}"))
    }

    /// Executes a live conversation + uncommitted Git workspace handoff to `input.environment_id`.
    pub async fn start(
        &self,
        input: ThreadHandoffStartInput,
    ) -> Result<ThreadHandoffStatus, String> {
        let source = self.backend.load_source_thread(&input.thread_id).await?;
        if source.archived {
            return Err("Unarchive the conversation before moving it to another machine.".into());
        }
        assert_not_fenced(
            source.link_origin.as_ref(),
            "move a fenced conversation on to another environment before local user adoption",
        )?;
        if let Some(moved) = &source.moved_to {
            return Err(format!(
                "This conversation already moved to {} ({}).",
                moved.moved_to_label, moved.moved_to_thread_id
            ));
        }
        if source.is_busy {
            return Err(
                "The conversation is currently running a turn. Stop or wait for it to finish before moving."
                    .into(),
            );
        }
        if source.has_running_subagents {
            return Err(
                "Background subagents are still working in this conversation. Wait for them to finish or stop them first."
                    .into(),
            );
        }

        let handoff_id = Uuid::new_v4().simple().to_string();
        {
            let mut active = self.in_flight.lock();
            if active.contains_key(&input.thread_id) {
                return Err("A handoff for this conversation is already in progress.".into());
            }
            active.insert(input.thread_id.clone(), handoff_id.clone());
        }

        let outcome = self.execute_departure(&source, &input, &handoff_id).await;
        self.in_flight.lock().remove(&input.thread_id);
        outcome
    }

    async fn execute_departure(
        &self,
        source: &SourceThreadSnapshot,
        input: &ThreadHandoffStartInput,
        handoff_id: &str,
    ) -> Result<ThreadHandoffStatus, String> {
        let resolved = self
            .store
            .resolve(input.environment_id)
            .await
            .map_err(|e| e.message)?;
        if !resolved.link.access.can_write() {
            return Err(format!(
                "The link to {} is read-only and cannot receive migrated conversations.",
                resolved.link.label
            ));
        }

        let repo_identity = match &source.cwd {
            Some(cwd) => resolve_canonical_repo_identity(cwd).await,
            None => None,
        };
        let remote_url = repo_identity.as_ref().and_then(|r| r.remote_url.clone());

        // Resolve destination project ID if source is backed by a Git checkout.
        let mut target_project_id = input.project_id.clone();
        if source.cwd.is_some() && target_project_id.is_none() && !input.auto_clone {
            let inspected = self
                .inspect_remote_repo(
                    input.environment_id,
                    repo_identity.as_ref().map(|r| r.canonical_key.clone()),
                    remote_url.clone(),
                )
                .await?;
            if inspected.matches.len() == 1 {
                target_project_id = Some(inspected.matches[0].id.clone());
            } else if inspected.matches.is_empty() {
                return Err(
                    "Destination machine does not have a matching Git repository. Enable autoClone or select a destination project."
                        .into(),
                );
            } else {
                return Err(
                    "Multiple projects on the destination machine match this repository; specify projectId."
                        .into(),
                );
            }
        }

        // Package Git bundle if the conversation has a working directory.
        let temp_dir = tempfile::Builder::new()
            .prefix("kivio-handoff-")
            .tempdir()
            .map_err(|e| format!("Failed to create temporary handoff directory: {e}"))?;

        let mut extra_inputs = Vec::new();
        for br in &source.carried_subagent_branches {
            extra_inputs.push(HandoffExtraInput {
                branch: br.clone(),
                cwd: None,
            });
        }
        let mut seen_checkouts = Vec::new();
        for sub in source.subagents.iter().rev() {
            if let Some(wt) = &sub.worktree_path {
                if Some(wt) != source.cwd.as_ref() && !seen_checkouts.contains(wt) {
                    let branch_name =
                        moved_subagent_branch(handoff_id, seen_checkouts.len(), sub.branch.as_deref());
                    seen_checkouts.push(wt.clone());
                    extra_inputs.push(HandoffExtraInput {
                        branch: branch_name,
                        cwd: Some(wt.clone()),
                    });
                }
            }
        }

        let packed: Option<HandoffPackage> = match &source.cwd {
            Some(cwd) => Some(
                self.git
                    .pack(HandoffPackInput {
                        cwd: cwd.clone(),
                        handoff_id: handoff_id.to_owned(),
                        out_dir: temp_dir.path().to_path_buf(),
                        tracked_folders: source.tracked_folders.clone(),
                        extras: extra_inputs,
                    })
                    .await
                    .map_err(|e| e.to_string())?,
            ),
            None => None,
        };

        let remote_bundle = match &packed {
            Some(pkg) => {
                let upload_id = self
                    .upload_bundle_to_peer(&resolved.url, &resolved.token, handoff_id, pkg)
                    .await?;
                let subagent_branches = pkg
                    .extras
                    .iter()
                    .filter_map(|e| {
                        e.commit.as_ref().map(|commit| HandoffSubagentBranch {
                            branch: e.branch.clone(),
                            commit: commit.clone(),
                        })
                    })
                    .collect();
                Some(RemoteBundleRef {
                    upload_id,
                    branch: pkg.branch.clone(),
                    tip: pkg.tip.clone(),
                    snapshot: pkg.snapshot.clone(),
                    subagent_branches,
                })
            }
            None => None,
        };

        let extras_slice = packed.as_ref().map(|p| p.extras.as_slice()).unwrap_or(&[]);
        let report_texts = synthesize_subagent_reports(&source.subagents, extras_slice);
        let mut carried_messages = source.messages.clone();
        let now_ts = Utc::now().timestamp_millis();
        for (idx, rep) in report_texts.into_iter().enumerate() {
            carried_messages.push(ImportedMessagePayload {
                id: format!("msg_handoff_subagents_{handoff_id}_{idx}"),
                role: "assistant".into(),
                content: rep,
                reasoning: None,
                timestamp: now_ts,
                attachments: Vec::new(),
            });
        }

        let has_lfs = packed.as_ref().is_some_and(|p| {
            p.lfs || p.extras.iter().any(|e| e.commit.is_some() && e.lfs)
        });
        let base_continuation = input
            .continuation_prompt
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(if remote_bundle.is_some() {
                DEFAULT_CONTINUATION_WITH_GIT
            } else {
                DEFAULT_CONTINUATION_NO_GIT
            });
        let continuation_prompt = if has_lfs {
            format!("{base_continuation}{LFS_GUIDANCE_NOTICE}")
        } else {
            base_continuation.to_owned()
        };

        let preferred_project_name = source
            .project_name
            .clone()
            .or_else(|| {
                source
                    .cwd
                    .as_ref()
                    .and_then(|p| p.file_name())
                    .map(|n| n.to_string_lossy().into_owned())
            })
            .unwrap_or_else(|| "migrated-repo".into());

        let import_req = RemoteImportRequest {
            handoff_id: handoff_id.to_owned(),
            source_environment_id: self.store.environment_id().to_string(),
            source_label: self.store.label(),
            source_thread_id: source.id.clone(),
            project_id: target_project_id,
            auto_clone: input.auto_clone,
            auto_clone_parent_dir: input.auto_clone_parent_dir.clone(),
            remote_url: remote_url.or_else(|| packed.as_ref().and_then(|p| p.base_remote_url.clone())),
            preferred_project_name: Some(preferred_project_name),
            title: source.title.clone(),
            provider_id: source.provider_id.clone(),
            model: source.model.clone(),
            agent_runtime: source.agent_runtime.clone(),
            messages: carried_messages,
            continuation_prompt,
            resume_on_arrival: input.resume_on_arrival,
            bundle: remote_bundle,
        };

        let client = peer_http_client(&resolved.url);
        let resp = client
            .post(format!("{}{HANDOFF_IMPORT_PATH}", resolved.url))
            .bearer_auth(&resolved.token)
            .header(MODE_LIMIT_HEADER, source.caller_mode_ceiling.as_str())
            .timeout(std::time::Duration::from_secs(120))
            .json(&import_req)
            .send()
            .await
            .map_err(|e| format!("Destination peer stopped answering during handoff import: {e}"))?;

        if !resp.status().is_success() {
            let status = resp.status().as_u16();
            let detail = resp
                .json::<Value>()
                .await
                .ok()
                .and_then(|v| v["message"].as_str().or_else(|| v["error"].as_str()).map(str::to_owned))
                .unwrap_or_else(|| format!("HTTP {status}"));
            return Err(format!("Destination refused handoff: {detail}"));
        }

        self.store.record_outgoing_expiry_header(
            input.environment_id,
            resp.headers()
                .get(LINK_EXPIRES_AT_HEADER)
                .and_then(|v| v.to_str().ok()),
        );
        self.store.record_outgoing_outcome(input.environment_id, None);

        let imported: RemoteImportResponse = resp
            .json()
            .await
            .map_err(|e| format!("Unreadable handoff import response: {e}"))?;

        let moved_target = ConversationMovedTarget {
            handoff_id: handoff_id.to_owned(),
            moved_to_environment_id: imported.environment_id.to_string(),
            moved_to_label: imported.label.clone(),
            moved_to_thread_id: imported.thread_id.clone(),
            moved_at: Utc::now().timestamp(),
        };
        self.backend
            .mark_source_departed(&source.id, moved_target)
            .await?;

        Ok(ThreadHandoffStatus {
            state: "departed".into(),
            handoff_id: handoff_id.to_owned(),
            moved_to_environment_id: imported.environment_id.to_string(),
            moved_to_label: imported.label,
            moved_to_thread_id: Some(imported.thread_id),
            worktree_path: imported.worktree_path,
            branch: imported.branch,
            lfs: has_lfs,
            fenced: imported.fenced,
            last_error: None,
        })
    }

    async fn upload_bundle_to_peer(
        &self,
        peer_url: &str,
        token: &str,
        handoff_id: &str,
        packed: &HandoffPackage,
    ) -> Result<String, String> {
        let bytes = fs::read(&packed.bundle_path)
            .map_err(|e| format!("Failed to read packaged Git bundle: {e}"))?;
        if bytes.len() as u64 > MAX_HANDOFF_BUNDLE_BYTES {
            return Err("Bundle exceeds 50 MiB limit.".into());
        }
        let sha_hex = format!("{:x}", Sha256::digest(&bytes));
        let client = peer_http_client(peer_url);
        let resp = client
            .post(format!("{peer_url}{HANDOFF_UPLOAD_BUNDLE_PATH}"))
            .bearer_auth(token)
            .header(header::CONTENT_TYPE, "application/x-git-bundle")
            .header(HANDOFF_ID_HEADER, handoff_id)
            .header(BUNDLE_SHA256_HEADER, sha_hex)
            .timeout(std::time::Duration::from_secs(120))
            .body(bytes)
            .send()
            .await
            .map_err(|e| format!("Failed to upload Git bundle to peer: {e}"))?;

        if !resp.status().is_success() {
            let status = resp.status().as_u16();
            let detail = resp
                .json::<Value>()
                .await
                .ok()
                .and_then(|v| v["message"].as_str().map(str::to_owned))
                .unwrap_or_else(|| format!("HTTP {status}"));
            return Err(format!("Peer rejected bundle upload: {detail}"));
        }
        let body: Value = resp
            .json()
            .await
            .map_err(|_| "Peer returned invalid upload receipt.".to_string())?;
        body["uploadId"]
            .as_str()
            .map(str::to_owned)
            .ok_or_else(|| "Missing uploadId in peer upload receipt.".into())
    }

    pub fn cancel(&self, thread_id: &str, handoff_id: Option<&str>) -> Result<bool, String> {
        let mut active = self.in_flight.lock();
        if let Some(current) = active.get(thread_id) {
            if handoff_id.is_none_or(|id| id == current) {
                active.remove(thread_id);
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Lifts `linkOrigin` fencing on a conversation that arrived over a restricted peer link,
    /// turning it into a normal host-owned conversation when confirmed by the local user.
    pub async fn adopt(&self, thread_id: &str) -> Result<bool, String> {
        self.backend.adopt_fenced_thread(thread_id).await
    }

    // ---- Receiving Peer HTTP Handlers ----

    fn admit_peer_write(&self, headers: &HeaderMap) -> Result<AuthenticatedIncomingLink, Response> {
        if headers.contains_key(header::ORIGIN) {
            return Err(handoff_error_response(
                StatusCode::FORBIDDEN,
                "origin_not_allowed",
                "Peer routes reject browser Origin headers.",
            ));
        }
        let auth = headers
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok());
        let mode_limit = headers.get(MODE_LIMIT_HEADER).and_then(|v| v.to_str().ok());
        let link_label = headers.get(LINK_LABEL_HEADER).and_then(|v| v.to_str().ok());
        let sender_thread = headers
            .get(SENDER_THREAD_HEADER)
            .and_then(|v| v.to_str().ok());

        let admitted = self
            .store
            .authenticate_incoming(auth, mode_limit, link_label, sender_thread)
            .map_err(|err| {
                let status = if err.reason == PeerLinkErrorReason::PermissionDenied {
                    StatusCode::UNAUTHORIZED
                } else {
                    StatusCode::FORBIDDEN
                };
                handoff_error_response(status, err.reason.as_str(), &err.message)
            })?;

        if !admitted.effective_access.can_write() {
            return Err(handoff_error_response(
                StatusCode::FORBIDDEN,
                "read_only_link",
                "This peer link or caller mode ceiling is read-only and cannot import conversations.",
            ));
        }
        Ok(admitted)
    }

    pub async fn handle_inspect_repo_http(
        &self,
        headers: HeaderMap,
        req: InspectRepoRequest,
    ) -> Response {
        let admitted = match self.admit_peer_write(&headers) {
            Ok(ok) => ok,
            Err(resp) => return resp,
        };
        let projects = match self.backend.list_projects() {
            Ok(p) => p,
            Err(err) => {
                return handoff_error_response(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "project_list_failed",
                    &err,
                );
            }
        };

        let target_key = req.canonical_repo_key.as_deref().or_else(|| {
            req.remote_url
                .as_deref()
                .and_then(|_| None)
        });
        let derived_key = if target_key.is_none() {
            req.remote_url
                .as_deref()
                .and_then(super::git::normalize_canonical_git_url)
        } else {
            None
        };
        let expected_key = target_key.or(derived_key.as_deref());

        let mut matches = Vec::new();
        if let Some(key) = expected_key {
            for proj in projects {
                if let Some(id) = resolve_canonical_repo_identity(Path::new(&proj.root_path)).await
                {
                    if id.canonical_key == key {
                        matches.push(proj);
                    }
                }
            }
        }

        let can_auto_clone = self.backend.can_auto_clone()
            && admitted.effective_access == PeerAccessLevel::FullAccess;
        with_expiry_header(
            Json(InspectRepoResponse {
                matches,
                can_auto_clone,
            })
            .into_response(),
            &admitted.expires_at_rfc3339,
        )
    }

    pub async fn handle_upload_bundle_http(&self, headers: HeaderMap, body: Bytes) -> Response {
        let admitted = match self.admit_peer_write(&headers) {
            Ok(ok) => ok,
            Err(resp) => return resp,
        };
        if body.is_empty() {
            return handoff_error_response(
                StatusCode::BAD_REQUEST,
                "empty_bundle",
                "Uploaded Git bundle is empty.",
            );
        }
        if body.len() as u64 > MAX_HANDOFF_BUNDLE_BYTES {
            return handoff_error_response(
                StatusCode::PAYLOAD_TOO_LARGE,
                "bundle_too_large",
                "Git bundle exceeds 50 MiB handoff limit.",
            );
        }
        let Some(handoff_id) = headers
            .get(HANDOFF_ID_HEADER)
            .and_then(|v| v.to_str().ok())
            .map(str::trim)
            .filter(|s| !s.is_empty() && s.len() <= 128 && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '-'))
        else {
            return handoff_error_response(
                StatusCode::BAD_REQUEST,
                "missing_handoff_id",
                "Missing or invalid X-Kivio-Handoff-Id header.",
            );
        };

        if let Some(expected_sha) = headers
            .get(BUNDLE_SHA256_HEADER)
            .and_then(|v| v.to_str().ok())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let actual_sha = format!("{:x}", Sha256::digest(&body));
            if !actual_sha.eq_ignore_ascii_case(expected_sha) {
                return handoff_error_response(
                    StatusCode::BAD_REQUEST,
                    "bundle_checksum_mismatch",
                    "Uploaded Git bundle SHA-256 digest did not match X-Kivio-Bundle-Sha256.",
                );
            }
        }

        let uploads_dir = self.store.kivio_link_dir().join("pending_uploads");
        if let Err(err) = ensure_private_dir(&uploads_dir) {
            return handoff_error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "storage_error",
                &err,
            );
        }

        let upload_id = format!("upload_{}", Uuid::new_v4().simple());
        let bundle_path = uploads_dir.join(format!("{upload_id}.bundle"));
        if let Err(err) =
            crate::chat::storage::atomic_write_bytes(&bundle_path, &body, "handoff bundle")
        {
            return handoff_error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "storage_error",
                &err,
            );
        }

        let now_ms = Utc::now().timestamp_millis();
        {
            let mut guard = self.uploads.lock();
            guard.retain(|_, up| {
                if up.expires_at_ms <= now_ms {
                    let _ = fs::remove_file(&up.bundle_path);
                    false
                } else {
                    true
                }
            });
            guard.insert(
                upload_id.clone(),
                PendingBundleUpload {
                    link_id: admitted.link_id,
                    handoff_id: handoff_id.to_owned(),
                    bundle_path,
                    size_bytes: body.len() as u64,
                    expires_at_ms: now_ms + PENDING_UPLOAD_TTL_MS,
                },
            );
        }

        with_expiry_header(
            Json(json!({
                "uploadId": upload_id,
                "sizeBytes": body.len(),
            }))
            .into_response(),
            &admitted.expires_at_rfc3339,
        )
    }

    pub async fn handle_import_http(
        &self,
        headers: HeaderMap,
        req: RemoteImportRequest,
    ) -> Response {
        let admitted = match self.admit_peer_write(&headers) {
            Ok(ok) => ok,
            Err(resp) => return resp,
        };

        let idemp_key = format!("handoff:{}:{}", req.source_thread_id, req.handoff_id);
        if let Some(cached) = self.store.get_idempotency_receipt(admitted.link_id, &idemp_key) {
            return with_expiry_header(Json(cached).into_response(), &admitted.expires_at_rfc3339);
        }

        // Resolve or auto-clone destination project when needed.
        let mut chosen_project: Option<HandoffProjectChoice> = None;
        if let Some(pid) = &req.project_id {
            match self.backend.list_projects() {
                Ok(list) => {
                    chosen_project = list.into_iter().find(|p| &p.id == pid);
                    if chosen_project.is_none() {
                        return handoff_error_response(
                            StatusCode::BAD_REQUEST,
                            "project_not_found",
                            &format!("Destination project {pid} does not exist."),
                        );
                    }
                }
                Err(err) => {
                    return handoff_error_response(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        "project_list_failed",
                        &err,
                    );
                }
            }
        } else if req.auto_clone {
            if admitted.effective_access != PeerAccessLevel::FullAccess {
                return handoff_error_response(
                    StatusCode::FORBIDDEN,
                    "link_fenced",
                    "Auto-cloning a new repository on the destination requires a full-access peer link.",
                );
            }
            let Some(remote_url) = req.remote_url.as_deref() else {
                return handoff_error_response(
                    StatusCode::BAD_REQUEST,
                    "missing_remote_url",
                    "Cannot auto-clone without a Git remote URL.",
                );
            };
            let pref_name = req
                .preferred_project_name
                .as_deref()
                .unwrap_or("migrated-repo");
            match self
                .backend
                .auto_clone_repository(
                    remote_url,
                    req.auto_clone_parent_dir.as_deref(),
                    pref_name,
                )
                .await
            {
                Ok(cloned) => chosen_project = Some(cloned),
                Err(err) => {
                    return handoff_error_response(
                        StatusCode::BAD_REQUEST,
                        "auto_clone_failed",
                        &err,
                    );
                }
            }
        }

        let mut applied_workspace = None;
        if let Some(bundle_ref) = &req.bundle {
            let Some(proj) = &chosen_project else {
                return handoff_error_response(
                    StatusCode::BAD_REQUEST,
                    "project_required",
                    "A destination project is required to apply a Git workspace bundle.",
                );
            };
            let now_ms = Utc::now().timestamp_millis();
            let pending_upload = {
                let mut guard = self.uploads.lock();
                guard
                    .remove(&bundle_ref.upload_id)
                    .filter(|u| u.expires_at_ms > now_ms)
            };
            let Some(upload) = pending_upload else {
                return handoff_error_response(
                    StatusCode::BAD_REQUEST,
                    "upload_not_found",
                    "Uploaded Git bundle was not found or expired. Retry the handoff.",
                );
            };
            let _cleanup_bundle = TempUploadFileCleanup(upload.bundle_path.clone());
            if upload.link_id != admitted.link_id || upload.handoff_id != req.handoff_id {
                return handoff_error_response(
                    StatusCode::FORBIDDEN,
                    "upload_owner_mismatch",
                    "Only the peer link that uploaded a bundle may import it.",
                );
            }

            let repo_root = PathBuf::from(&proj.root_path);
            let worktree_path = match allocate_handoff_worktree_path(
                &repo_root,
                bundle_ref.branch.as_deref(),
                &req.handoff_id,
            ) {
                Ok(p) => p,
                Err(err) => {
                    return handoff_error_response(
                        StatusCode::BAD_REQUEST,
                        "worktree_path_invalid",
                        &err,
                    );
                }
            };

            let fenced = admitted.effective_access.is_fenced();
            match self
                .git
                .apply(HandoffApplyInput {
                    repo_root,
                    worktree_path,
                    handoff_id: req.handoff_id.clone(),
                    bundle_path: upload.bundle_path.clone(),
                    branch: bundle_ref.branch.clone(),
                    tip: bundle_ref.tip.clone(),
                    snapshot: bundle_ref.snapshot.clone(),
                    fenced,
                    extras: bundle_ref.subagent_branches.clone(),
                })
                .await
            {
                Ok(applied) => applied_workspace = Some(applied),
                Err(err) => {
                    return handoff_error_response(
                        StatusCode::CONFLICT,
                        err.code(),
                        &err.to_string(),
                    );
                }
            }
        }

        let link_origin = admitted.link_origin();
        let fenced = link_origin.fenced;
        let subagent_branch_names = req
            .bundle
            .as_ref()
            .map(|b| {
                b.subagent_branches
                    .iter()
                    .map(|sb| sb.branch.clone())
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();

        let arriving = ArrivingThreadImport {
            handoff_id: req.handoff_id.clone(),
            source_environment_id: req.source_environment_id,
            source_label: req.source_label,
            source_thread_id: req.source_thread_id,
            project_id: chosen_project.as_ref().map(|p| p.id.clone()),
            title: req.title,
            provider_id: req.provider_id,
            model: req.model,
            agent_runtime: req.agent_runtime,
            effective_access: admitted.effective_access,
            link_origin,
            worktree_path: applied_workspace.as_ref().map(|a| a.worktree_path.clone()),
            branch: applied_workspace.as_ref().and_then(|a| a.branch.clone()),
            subagent_branches: subagent_branch_names,
            messages: req.messages,
            continuation_prompt: req.continuation_prompt,
            resume_on_arrival: req.resume_on_arrival,
        };

        let new_thread_id = match self.backend.import_arriving_thread(arriving).await {
            Ok(id) => id,
            Err(err) => {
                // CRITICAL ATOMICITY: Undo the created worktree and branch refs so zero Git residue remains!
                if let Some(applied) = applied_workspace {
                    applied.undo.rollback().await;
                }
                return handoff_error_response(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "thread_import_failed",
                    &err,
                );
            }
        };

        let response_payload = RemoteImportResponse {
            thread_id: new_thread_id,
            environment_id: self.store.environment_id(),
            label: self.store.label(),
            worktree_path: applied_workspace
                .as_ref()
                .map(|a| a.worktree_path.to_string_lossy().into_owned()),
            branch: applied_workspace.and_then(|a| a.branch),
            fenced,
        };
        if let Ok(receipt_val) = serde_json::to_value(&response_payload) {
            self.store
                .put_idempotency_receipt(admitted.link_id, idemp_key, receipt_val);
        }

        with_expiry_header(
            Json(response_payload).into_response(),
            &admitted.expires_at_rfc3339,
        )
    }
}

struct TempUploadFileCleanup(PathBuf);

impl Drop for TempUploadFileCleanup {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

fn allocate_handoff_worktree_path(
    repo_root: &Path,
    branch: Option<&str>,
    handoff_id: &str,
) -> Result<PathBuf, String> {
    let repo_name = repo_root
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "Cannot determine repository folder name.".to_string())?;
    let parent = repo_root
        .parent()
        .ok_or_else(|| "Repository sits at filesystem root; cannot create sibling worktree.".to_string())?;
    let container = parent.join(format!("{repo_name}-worktrees"));

    let raw_slug = branch
        .unwrap_or("")
        .replace(['/', '\\'], "-")
        .trim()
        .to_owned();
    let safe_slug: String = raw_slug
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        .collect();
    let safe_slug = safe_slug.trim_matches(['.', '-', ' ']);
    let short_id = &handoff_id[..8.min(handoff_id.len())];
    let folder_base = if safe_slug.is_empty() {
        format!("handoff-{short_id}")
    } else {
        safe_slug.to_owned()
    };

    let preferred = container.join(&folder_base);
    if !preferred.exists() {
        return Ok(preferred);
    }
    Ok(container.join(format!("{folder_base}-{short_id}")))
}

fn extract_bounded_messages(
    messages: &[crate::chat::ChatMessage],
    attachments_dir: Option<&Path>,
) -> Vec<ImportedMessagePayload> {
    let mut selected = Vec::new();
    let mut total_msg_bytes = 0usize;
    let mut total_att_bytes = 0usize;

    for msg in messages.iter().rev() {
        if selected.len() >= MAX_IMPORTED_MESSAGES {
            break;
        }
        if !matches!(msg.role.as_str(), "user" | "assistant") {
            continue;
        }
        if msg.delegation_task_id.is_some() || msg.irc_message.is_some() {
            continue;
        }
        if msg.content.trim().is_empty() && msg.attachments.is_empty() {
            continue;
        }

        let text: String = msg.content.chars().take(MAX_IMPORTED_MESSAGE_CHARS).collect();
        let reasoning = msg
            .reasoning
            .as_ref()
            .map(|r| r.chars().take(32_000).collect::<String>());

        let mut carried_atts = Vec::new();
        for att in &msg.attachments {
            if att.path == "memory://" || att.content.is_some() {
                let content_len = att.content.as_ref().map_or(0, String::len);
                if total_att_bytes + content_len <= MAX_CARRIED_ATTACHMENT_BYTES {
                    total_att_bytes += content_len;
                    carried_atts.push(ImportedAttachmentPayload {
                        id: att.id.clone(),
                        attachment_type: att.attachment_type.clone(),
                        name: att.name.clone(),
                        text_content: att.content.clone(),
                        bytes_base64: None,
                    });
                }
            } else if let Some(dir) = attachments_dir {
                let candidate = dir.join(&att.path);
                if let Ok(meta) = fs::metadata(&candidate) {
                    if meta.is_file()
                        && meta.len() <= MAX_SINGLE_ATTACHMENT_BYTES
                        && total_att_bytes + (meta.len() as usize) <= MAX_CARRIED_ATTACHMENT_BYTES
                    {
                        if let Ok(bytes) = fs::read(&candidate) {
                            total_att_bytes += bytes.len();
                            carried_atts.push(ImportedAttachmentPayload {
                                id: att.id.clone(),
                                attachment_type: att.attachment_type.clone(),
                                name: att.name.clone(),
                                text_content: None,
                                bytes_base64: Some(STANDARD.encode(bytes)),
                            });
                        }
                    }
                }
            }
        }

        let est_bytes = text.len() + reasoning.as_ref().map_or(0, String::len) + 128;
        if !selected.is_empty() && total_msg_bytes + est_bytes > MAX_IMPORTED_MESSAGES_BYTES {
            break;
        }
        total_msg_bytes += est_bytes;
        selected.push(ImportedMessagePayload {
            id: msg.id.clone(),
            role: msg.role.clone(),
            content: text,
            reasoning,
            timestamp: msg.timestamp,
            attachments: carried_atts,
        });
    }
    selected.reverse();
    selected
}

fn synthesize_subagent_reports(
    subagents: &[SourceSubagentSummary],
    extras: &[HandoffExtra],
) -> Vec<String> {
    if subagents.is_empty() && extras.is_empty() {
        return Vec::new();
    }
    let by_cwd: HashMap<String, &HandoffExtra> = extras
        .iter()
        .filter_map(|e| e.cwd.as_ref().map(|c| (c.clone(), e)))
        .collect();

    let mut budget = MAX_SUBAGENT_TOTAL_CHARS;
    let mut sections = Vec::new();
    for sub in subagents.iter().rev().take(MAX_SUBAGENTS_CARRIED) {
        let moved = sub
            .worktree_path
            .as_ref()
            .and_then(|p| by_cwd.get(&p.to_string_lossy().into_owned()))
            .copied();
        let where_note = moved.and_then(describe_moved_checkout);
        let heading = format!(
            "## {} ({})",
            sub.title.chars().take(200).collect::<String>(),
            sub.status
        );
        let task_text: String = sub.prompt.trim().chars().take(2_000).collect();
        let report_text: String = if sub.report.trim().is_empty() {
            "No final report recorded.".into()
        } else {
            sub.report
                .trim()
                .chars()
                .take(MAX_SUBAGENT_REPORT_CHARS)
                .collect()
        };
        let mut parts = vec![heading, format!("Task: {task_text}")];
        if let Some(w) = where_note {
            parts.push(w);
        }
        parts.push(report_text);
        let section = parts.join("\n\n");
        if section.len() > budget {
            break;
        }
        budget -= section.len();
        sections.push(section);
    }

    let carried_branches: Vec<String> = extras
        .iter()
        .filter(|e| e.commit.is_some())
        .map(|e| {
            if e.lfs {
                format!("{} (Git LFS pointers)", e.branch)
            } else {
                e.branch.clone()
            }
        })
        .collect();

    let mut header_lines = vec![
        "Subagents started before this conversation moved remained on the source machine; their latest reports are summarized below.".to_owned(),
    ];
    if !carried_branches.is_empty() {
        let joined = carried_branches.join(", ");
        if joined.len() <= 4_000 {
            header_lines.push(format!("Subagent branches carried with this move: {joined}."));
        } else {
            header_lines.push(format!(
                "This move carried {} subagent branches under `{MOVED_BRANCH_PREFIX}*`.",
                carried_branches.len()
            ));
        }
    }

    let mut out = vec![header_lines.join("\n\n")];
    for sec in sections {
        if out.last().is_some_and(|last| last.len() + sec.len() < 12_000) {
            if let Some(last) = out.last_mut() {
                last.push_str("\n\n");
                last.push_str(&sec);
            }
        } else {
            out.push(sec);
        }
    }
    out
}

fn describe_moved_checkout(extra: &HandoffExtra) -> Option<String> {
    if let Some(pushed) = &extra.pushed_commit {
        return Some(format!("Its work is already on the remote at commit {pushed}."));
    }
    if let Some(left) = &extra.left {
        return Some(format!("Its work stayed on the source machine: {left}"));
    }
    let _commit = extra.commit.as_ref()?;
    if extra.separate_index {
        Some(format!(
            "Its checkout arrived here as branch `{}` (tip holds the working tree; parent commit holds the staged index).",
            extra.branch
        ))
    } else if extra.uncommitted {
        Some(format!(
            "Its checkout arrived here as branch `{}` (tip commit holds uncommitted edits).",
            extra.branch
        ))
    } else {
        Some(format!("Its checkout arrived here as branch `{}`.", extra.branch))
    }
}

fn clamp_runtime_to_access(
    runtime: &mut crate::chat::AgentRuntimeConfig,
    access: PeerAccessLevel,
) {
    if access == PeerAccessLevel::FullAccess {
        return;
    }
    if !access.can_write() {
        runtime.external_sandbox = Some("read-only".into());
        return;
    }
    if runtime.is_external() {
        let agent_id = runtime.external_agent_id.as_deref().unwrap_or("");
        let safe_mode = match (agent_id, access) {
            ("codex" | "dsh", _) => "workspace-write",
            ("antigravity", PeerAccessLevel::WorkspaceWrite) => "sandbox",
            ("antigravity", _) => "accept-edits",
            ("claude", _) => "default",
            ("grok", PeerAccessLevel::WorkspaceWrite) => "strict",
            ("grok", _) => "ask",
            ("opencode", _) => "build",
            _ => "workspace-write",
        };
        runtime.external_sandbox = Some(safe_mode.into());
    }
}

fn sanitize_folder_slug(raw: &str) -> String {
    let cleaned: String = raw
        .trim()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_') {
                c
            } else {
                '-'
            }
        })
        .collect();
    let trimmed = cleaned.trim_matches('-');
    if trimmed.is_empty() {
        "migrated-repo".into()
    } else {
        trimmed.chars().take(64).collect()
    }
}

fn sanitize_attachment_filename(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
        .collect();
    let trimmed = cleaned.trim_matches('.');
    if trimmed.is_empty() {
        "attachment.bin".into()
    } else {
        trimmed.chars().take(80).collect()
    }
}

fn handoff_error_response(status: StatusCode, code: &str, message: &str) -> Response {
    let mut resp = (status, Json(json!({ "error": code, "message": message }))).into_response();
    resp.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    resp
}

fn with_expiry_header(mut resp: Response, expires_at_rfc3339: &str) -> Response {
    resp.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    if let Ok(val) = HeaderValue::from_str(expires_at_rfc3339) {
        resp.headers_mut().insert(
            axum::http::HeaderName::from_static(LINK_EXPIRES_AT_HEADER),
            val,
        );
    }
    resp
}
