use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{LazyLock, Mutex},
};

use serde::Deserialize;
use serde_json::{json, Value};
use tauri::{AppHandle, Emitter, Manager};

use super::super::{
    storage,
    types::{Conversation, ConversationWorktree},
};
use crate::state::AppState;

static HANDOFFS: LazyLock<Mutex<HashMap<String, Value>>> = LazyLock::new(Default::default);

#[derive(Clone, Deserialize, serde::Serialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Strategy {
    Root {
        branch: Option<String>,
    },
    ExistingWorktree {
        worktree_path: String,
        branch: Option<String>,
    },
    Worktree {
        base_ref: Option<String>,
        branch: Option<String>,
        #[serde(default)]
        start_from_origin: bool,
    },
}

pub(super) fn strategy_schema() -> Value {
    let branch = json!({"type":"string","minLength":1,"maxLength":255});
    json!({
        "oneOf":[
            {"type":"object","required":["type"],"additionalProperties":false,
                "properties":{"type":{"const":"root"},"branch":branch}},
            {"type":"object","required":["type","worktree_path"],"additionalProperties":false,
                "properties":{"type":{"const":"existing_worktree"},"worktree_path":{"type":"string","minLength":1},"branch":branch}},
            {"type":"object","required":["type"],"additionalProperties":false,
                "properties":{"type":{"const":"worktree"},"base_ref":branch,"branch":branch,"start_from_origin":{"type":"boolean"}}}
        ]
    })
}

#[derive(PartialEq)]
pub(super) struct LaunchWorkspace {
    pub(super) project_id: String,
    project_name: String,
    root: PathBuf,
    checkout: Checkout,
}

#[derive(PartialEq)]
enum Checkout {
    Root,
    Existing(ConversationWorktree),
    New {
        base: Option<String>,
        branch: Option<String>,
    },
}

pub(super) async fn prepare(
    app: &AppHandle,
    parent: &Conversation,
    requested_project: Option<&str>,
    strategy: Option<&Strategy>,
) -> Result<Option<LaunchWorkspace>, String> {
    if requested_project.is_none() && strategy.is_none() {
        return Ok(None);
    }
    let project = match requested_project {
        Some(id) => storage::find_project_by_id(app, id)?,
        None => storage::resolve_conversation_project(app, parent)?
            .ok_or("An explicit workspace needs a registered project")?,
    };
    let root = crate::external_agents::workspace::project_cli_root(project.clone())?
        .canonicalize()
        .map(crate::utils::strip_windows_verbatim_prefix)
        .map_err(|error| format!("Resolve the project workspace: {error}"))?;
    let workdir = root.to_string_lossy().into_owned();
    let checkout = match strategy {
        None | Some(Strategy::Root { branch: None }) => Checkout::Root,
        Some(Strategy::Root {
            branch: Some(expected),
        }) => {
            let git = crate::dock::git::dock_git_status(workdir).await?;
            require_repository_root(&root, &git.repo_root)?;
            if git.head != *expected {
                return Err(format!(
                    "The project root is on branch {}, not {expected}",
                    git.head
                ));
            }
            Checkout::Root
        }
        Some(Strategy::ExistingWorktree {
            worktree_path,
            branch,
        }) => {
            let path = PathBuf::from(worktree_path);
            if !path.is_absolute() {
                return Err("Use an absolute worktree path from kivio_worktree_list".into());
            }
            let git = crate::dock::git::dock_git_status(workdir.clone()).await?;
            require_repository_root(&root, &git.repo_root)?;
            let refs = crate::dock::git::worktree_branch_refs(workdir).await?;
            let chosen = refs
                .branches
                .into_iter()
                .find(|item| {
                    item.worktree_path.as_ref().is_some_and(|path| {
                        crate::external_agents::import::paths_match(path, worktree_path)
                    })
                })
                .ok_or("The requested path is not a checked-out worktree of this project")?;
            if branch.as_ref().is_some_and(|branch| *branch != chosen.name) {
                return Err("The requested worktree is on another branch".into());
            }
            let path = path
                .canonicalize()
                .map(crate::utils::strip_windows_verbatim_prefix)
                .map_err(|error| format!("Resolve the chosen worktree: {error}"))?;
            if !chosen.worktree_path.as_ref().is_some_and(|listed| {
                crate::external_agents::import::paths_match(listed, &path.to_string_lossy())
            }) {
                return Err("The selected worktree path changed".into());
            }
            Checkout::Existing(ConversationWorktree {
                path: path.to_string_lossy().into_owned(),
                branch: chosen.name,
            })
        }
        Some(Strategy::Worktree {
            base_ref,
            branch,
            start_from_origin,
        }) => {
            let git = crate::dock::git::dock_git_status(workdir.clone()).await?;
            require_repository_root(&root, &git.repo_root)?;
            let refs = crate::dock::git::worktree_branch_refs(workdir).await?;
            let default = (!refs.default_branch.is_empty()).then_some(refs.default_branch);
            let mut base = base_ref.clone().or(default);
            if *start_from_origin && refs.remotes.iter().any(|remote| remote == "origin") {
                let branch = base
                    .as_deref()
                    .ok_or("Select a base_ref for the origin worktree")?;
                if !branch.starts_with("origin/") && !branch.starts_with("refs/remotes/origin/") {
                    base = Some(format!("refs/remotes/origin/{branch}"));
                }
            }
            Checkout::New {
                base,
                branch: branch.clone(),
            }
        }
    };
    Ok(Some(LaunchWorkspace {
        project_id: project.id,
        project_name: project.name,
        root,
        checkout,
    }))
}

impl LaunchWorkspace {
    pub(super) fn approval(&self, arguments: &Value) -> Value {
        let mut details = arguments.clone();
        details["project"] = json!(self.project_name);
        details["project_id"] = json!(self.project_id);
        match &self.checkout {
            Checkout::Root => details["cwd"] = json!(self.root),
            Checkout::Existing(worktree) => details["cwd"] = json!(worktree.path),
            Checkout::New { base, branch } => {
                let container = self
                    .root
                    .file_name()
                    .and_then(|name| name.to_str())
                    .and_then(|name| {
                        self.root
                            .parent()
                            .map(|parent| parent.join(format!("{name}-worktrees")))
                    });
                details["cwd"] = json!(container);
                details["repository"] = json!(self.root);
                details["base_ref"] = json!(base);
                details["branch"] = json!(branch);
            }
        }
        details
    }

    pub(super) fn ensure_registered(&self, app: &AppHandle) -> Result<(), String> {
        let project = storage::find_project_by_id(app, &self.project_id)?;
        let name = project.name.clone();
        let root = crate::external_agents::workspace::project_cli_root(project)?
            .canonicalize()
            .map(crate::utils::strip_windows_verbatim_prefix)
            .map_err(|error| format!("Resolve the approved workspace: {error}"))?;
        if name != self.project_name || root != self.root {
            return Err("The approved project workspace changed".into());
        }
        Ok(())
    }

    pub(super) async fn checkout(
        &self,
        conversation_id: &str,
    ) -> Result<(String, Option<ConversationWorktree>), String> {
        self.checkout_for_admission(conversation_id, false).await
    }

    pub(super) fn has_created_checkout(&self, conversation_id: &str) -> bool {
        matches!(&self.checkout, Checkout::New { .. })
            && crate::dock::git::managed_worktree_path(&self.root, conversation_id)
                .and_then(|path| path.try_exists().map_err(|error| error.to_string()))
                != Ok(false)
    }

    pub(super) async fn checkout_for_admission(
        &self,
        conversation_id: &str,
        recovering: bool,
    ) -> Result<(String, Option<ConversationWorktree>), String> {
        let root = self.root.to_string_lossy().into_owned();
        let worktree = match &self.checkout {
            Checkout::Root => return Ok((root, None)),
            Checkout::Existing(worktree) => worktree.clone(),
            Checkout::New { base, branch } => {
                let id = conversation_id.to_owned();
                let base = base.clone();
                let branch = branch.clone();
                let (path, branch) = tauri::async_runtime::spawn_blocking(move || {
                    crate::dock::git::prepare_project_worktree(
                        &root,
                        &id,
                        base.as_deref(),
                        branch.as_deref(),
                        recovering,
                    )
                })
                .await
                .map_err(|error| format!("Prepare worktree: {error}"))??;
                ConversationWorktree { path, branch }
            }
        };
        Ok((worktree.path.clone(), Some(worktree)))
    }
}

fn require_repository_root(root: &Path, git_root: &str) -> Result<(), String> {
    if !crate::external_agents::import::paths_match(&root.to_string_lossy(), git_root) {
        return Err(
            "The configured project root must be the Git repository root for worktree operations"
                .into(),
        );
    }
    Ok(())
}

#[derive(Deserialize)]
struct HandoffRequest {
    base_ref: Option<String>,
    branch: Option<String>,
    #[serde(default)]
    start_from_origin: bool,
    continuation_prompt: Option<String>,
}

pub(crate) fn handoff_status(id: &str) -> Value {
    HANDOFFS
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .get(id)
        .cloned()
        .unwrap_or_default()
}

pub(crate) async fn queue_handoff(
    app: &AppHandle,
    source: &str,
    grant: Option<&str>,
    arguments: Value,
) -> Result<Value, String> {
    let request: HandoffRequest =
        serde_json::from_value(arguments.clone()).map_err(|error| error.to_string())?;
    if let Some(prompt) = request.continuation_prompt.as_deref() {
        super::super::commands::send::validate_automation_prompt(prompt)?;
    }
    let thread = super::workspace_source(app, source, grant, true)?;
    check_handoff(app, &thread)?;
    let strategy = Strategy::Worktree {
        base_ref: request.base_ref,
        branch: request.branch,
        start_from_origin: request.start_from_origin,
    };
    let plan = prepare(app, &thread, None, Some(&strategy))
        .await?
        .ok_or("No worktree target")?;
    super::approve_once(
        app,
        source,
        "kivio_worktree_handoff",
        &plan.approval(&arguments),
    )
    .await?;
    super::workspace_source(app, source, grant, true)?;
    let request_id = uuid::Uuid::new_v4().to_string();
    let receipt = json!({"id":request_id,"status":"queued"});
    {
        let mut handoffs = HANDOFFS.lock().unwrap_or_else(|error| error.into_inner());
        if handoffs
            .get(source)
            .is_some_and(|handoff| handoff["status"] == "queued")
        {
            return Err("A worktree handoff is already queued for this thread".into());
        }
        if handoffs.len() >= 128 {
            handoffs.retain(|_, handoff| handoff["status"] == "queued");
            if handoffs.len() >= 128 {
                return Err("Too many worktree handoffs are queued".into());
            }
        }
        handoffs.insert(source.to_owned(), receipt.clone());
    }
    let app = app.clone();
    let source = source.to_owned();
    let grant = grant.map(str::to_owned);
    tauri::async_runtime::spawn(async move {
        let result = finish_handoff(&app, &source, grant.as_deref(), &strategy, plan).await;
        let mut status = match &result {
            Ok(worktree) => json!({"id":request_id,"status":"attached","worktree":worktree}),
            Err(error) => json!({"id":request_id,"status":"failed","error":error}),
        };
        HANDOFFS
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .insert(source.clone(), status.clone());
        if let (Ok(_), Some(prompt)) = (result, request.continuation_prompt) {
            let (_cancel, cancelled) = tokio::sync::watch::channel(false);
            let check_writable =
                || super::workspace_source(&app, &source, grant.as_deref(), true).is_ok();
            if let Err(error) = super::super::commands::send::send_user_message_when_idle(
                &app,
                &source,
                prompt,
                Default::default(),
                cancelled,
                &check_writable,
                &|| {},
                &|| {},
            )
            .await
            {
                status["continuation_error"] = json!(error);
                HANDOFFS
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .insert(source, status);
            }
        }
    });
    Ok(json!({"handoff":receipt}))
}

fn check_handoff(app: &AppHandle, thread: &Conversation) -> Result<(), String> {
    if !thread.agent_runtime.is_external() || thread.worktree.is_some() {
        return Err("Handoff requires a local CLI thread without an attached worktree".into());
    }
    if crate::external_agents::import::load_import_record(app, &thread.id).is_some() {
        return Err("Imported CLI threads retain their original work directory".into());
    }
    if app
        .state::<super::OrchestrationQueue>()
        .owner(&thread.id)
        .is_some()
    {
        return Err("A managed child must keep the workspace granted by its parent".into());
    }
    Ok(())
}

async fn finish_handoff(
    app: &AppHandle,
    source: &str,
    grant: Option<&str>,
    strategy: &Strategy,
    approved: LaunchWorkspace,
) -> Result<ConversationWorktree, String> {
    use super::super::commands::ChatSendReservation;
    use super::super::types::{ExternalHistoryMethod, ExternalHistoryTransition};

    let state = app.state::<AppState>();
    let _reservation = ChatSendReservation::acquire_when_idle(&state, source).await;
    let thread = super::workspace_source(app, source, grant, true)?;
    check_handoff(app, &thread)?;
    let plan = prepare(app, &thread, None, Some(strategy))
        .await?
        .ok_or("No worktree target")?;
    if plan != approved {
        return Err("The approved worktree target changed".into());
    }
    let (cwd, worktree) = plan.checkout(source).await?;
    let worktree = worktree.ok_or("No worktree was created")?;
    plan.ensure_registered(app)?;
    let latest = super::workspace_source(app, source, grant, true)?;
    let _retirement = state
        .external_live_sessions()
        .retire_conversation(source)
        .await?;
    super::repository(app)
        .mutate_expected(app, source, Some(latest.revision), |conversation| {
            conversation.worktree = Some(worktree.clone());
            conversation.external_cwd = Some(cwd);
            conversation.external_history = Some(ExternalHistoryTransition::new(
                conversation,
                ExternalHistoryMethod::ProviderHandoff,
            ));
            crate::external_agents::context::invalidate_external_history_meter(conversation);
            Ok(())
        })
        .await
        .map_err(super::repository_error)?;
    let _ = app.emit("chat-conversations-changed", ());
    Ok(worktree)
}
