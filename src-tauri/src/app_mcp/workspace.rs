use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::Deserialize;
use serde_json::{json, Value};
use tauri::{AppHandle, Manager};

use crate::chat::{
    commands::interaction::{background_task_rows, request_external_background_stop},
    orchestration::{approve, approve_once, workspace_source},
    storage::{self, resolve_conversation_project, update_project},
    types::{ChatProject, Conversation},
};
use crate::dock::git::GitBranchesResponse;
use crate::state::AppState;

#[derive(Clone, Copy)]
enum WorkspaceTool {
    ProjectList,
    ProjectRead,
    ProjectCreate,
    ProjectUpdate,
    ProjectDelete,
    ProjectClone,
    WorktreeStatus,
    WorktreeList,
    WorktreeHandoff,
    BackgroundList,
    BackgroundWait,
    WorkflowStop,
    Workflow,
}

impl WorkspaceTool {
    const ALL: [Self; 13] = [
        Self::ProjectList,
        Self::ProjectRead,
        Self::ProjectCreate,
        Self::ProjectUpdate,
        Self::ProjectDelete,
        Self::ProjectClone,
        Self::WorktreeStatus,
        Self::WorktreeList,
        Self::WorktreeHandoff,
        Self::BackgroundList,
        Self::BackgroundWait,
        Self::WorkflowStop,
        Self::Workflow,
    ];

    fn name(self) -> &'static str {
        match self {
            Self::ProjectList => "kivio_project_list",
            Self::ProjectRead => "kivio_project_read",
            Self::ProjectCreate => "kivio_project_create",
            Self::ProjectUpdate => "kivio_project_update",
            Self::ProjectDelete => "kivio_project_delete",
            Self::ProjectClone => "kivio_project_clone",
            Self::WorktreeStatus => "kivio_worktree_status",
            Self::WorktreeList => "kivio_worktree_list",
            Self::WorktreeHandoff => "kivio_worktree_handoff",
            Self::BackgroundList => "kivio_background_list",
            Self::BackgroundWait => "kivio_background_wait",
            Self::WorkflowStop => "kivio_workflow_stop",
            Self::Workflow => crate::automation::workflow::NAME,
        }
    }

    fn writes(self) -> bool {
        matches!(
            self,
            Self::ProjectCreate
                | Self::ProjectUpdate
                | Self::ProjectDelete
                | Self::ProjectClone
                | Self::WorktreeHandoff
                | Self::WorkflowStop
        )
    }

    fn definition(self) -> Value {
        let project_id = json!({"type":"string","minLength":1,"description":"Defaults to this thread's project."});
        let (description, properties, required) = match self {
            Self::ProjectList => (
                "List registered Kivio projects and their workspace roots.",
                json!({"offset":{"type":"integer","minimum":0},"limit":{"type":"integer","minimum":1,"maximum":100}}),
                json!([]),
            ),
            Self::ProjectRead => (
                "Read a registered project by project_id, or default to this thread's project.",
                json!({"project_id":project_id}),
                json!([]),
            ),
            Self::ProjectCreate => (
                "Register a project at an existing root_path. Use create_root=true to create a same-name folder below the selected parent. Omit root_path to start a managed project with Git. Requires one-time approval.",
                json!({
                    "name":{"type":"string","minLength":1,"maxLength":200},
                    "description":{"type":"string"}, "color":{"type":"string"},
                    "root_path":{"type":"string","minLength":1}, "create_root":{"type":"boolean"}
                }),
                json!(["name"]),
            ),
            Self::ProjectUpdate => (
                "Update a registered project's name, description, color or workspace root. Omitted fields stay unchanged. Cross-project writes and workspace root changes require one-time approval.",
                json!({
                    "project_id":project_id,
                    "name":{"type":"string","minLength":1},
                    "description":{"type":["string","null"]},
                    "color":{"type":["string","null"]},
                    "root_path":{"type":["string","null"]}
                }),
                json!([]),
            ),
            Self::ProjectDelete => (
                "Delete a registered project's metadata and detach its conversations. The workspace files stay on disk. Nonempty projects require force=true and one-time approval.",
                json!({"project_id":project_id,"force":{"type":"boolean"}}),
                json!(["project_id"]),
            ),
            Self::ProjectClone => (
                "Clone a Git repository into parent_dir/name and register it as a new project. The selected destination must be new. Requires one-time approval.",
                json!({
                    "url":{"type":"string","minLength":1},"parent_dir":{"type":"string","minLength":1},
                    "name":{"type":"string","minLength":1,"maxLength":200}
                }),
                json!(["url","parent_dir","name"]),
            ),
            Self::WorktreeStatus => (
                "Report this thread's worktree binding, effective working directory and project root.",
                json!({}),
                json!([]),
            ),
            Self::WorktreeList => (
                "List branches and linked worktree checkout paths. Defaults to this CLI thread's repository. Pass project_id for another registered project.",
                json!({
                    "project_id":project_id,
                    "query":{"type":"string"},
                    "ref_kind":{"type":"string","enum":["local","remote"]},
                    "offset":{"type":"integer","minimum":0},
                    "limit":{"type":"integer","minimum":1,"maximum":100}
                }),
                json!([]),
            ),
            Self::WorktreeHandoff => (
                "Move this local CLI thread to a new worktree after its current reply ends. Requires one-time approval. Use continuation_prompt to resume work after the move. Check kivio_worktree_status for the outcome.",
                json!({
                    "base_ref":{"type":"string","minLength":1,"maxLength":255},
                    "branch":{"type":"string","minLength":1,"maxLength":255},
                    "start_from_origin":{"type":"boolean"},
                    "continuation_prompt":{"type":"string","minLength":1,"maxLength":120000}
                }),
                json!([]),
            ),
            Self::BackgroundList => (
                "List this thread's background tasks and their current states. The local_workflow kind identifies a Claude workflow.",
                json!({}),
                json!([]),
            ),
            Self::BackgroundWait => (
                "Wait up to timeout_seconds for these background tasks in this thread. Returns current state and unknown IDs.",
                json!({
                    "task_ids":{
                        "type":"array","minItems":1,"maxItems":20,"uniqueItems":true,
                        "items":{"type":"string","minLength":1,"maxLength":128}
                    },
                    "timeout_seconds":{"type":"integer","minimum":0,"maximum":30}
                }),
                json!(["task_ids"]),
            ),
            Self::WorkflowStop => (
                "Request that Claude stop a running workflow in this thread. Use the local_workflow task ID from kivio_background_list.",
                json!({"task_id":{"type":"string","minLength":1,"maxLength":128}}),
                json!(["task_id"]),
            ),
            Self::Workflow => return crate::automation::workflow::definition(),
        };
        json!({
            "name": self.name(),
            "description": description,
            "inputSchema": {"type":"object","properties":properties,"required":required,"additionalProperties":false},
            "annotations": {"readOnlyHint": !self.writes(), "destructiveHint": self.writes()},
        })
    }
}

pub(super) fn definitions(writable: bool) -> impl Iterator<Item = Value> {
    WorkspaceTool::ALL
        .into_iter()
        .filter(move |tool| writable || !tool.writes())
        .map(WorkspaceTool::definition)
}

pub(super) async fn call(
    app: &AppHandle,
    source: &str,
    grant: Option<&str>,
    name: &str,
    arguments: Value,
) -> Option<Result<Value, String>> {
    let tool = WorkspaceTool::ALL
        .into_iter()
        .find(|tool| tool.name() == name)?;
    Some(execute(app, source, grant, tool, arguments).await)
}

async fn execute(
    app: &AppHandle,
    source: &str,
    grant: Option<&str>,
    tool: WorkspaceTool,
    arguments: Value,
) -> Result<Value, String> {
    crate::chat::tools::schema::validate_arguments(&tool.definition()["inputSchema"], &arguments)?;
    let writes = tool.writes()
        || (matches!(tool, WorkspaceTool::Workflow)
            && crate::automation::workflow::writes(&arguments));
    let thread = workspace_source(app, source, grant, writes)?;
    match tool {
        WorkspaceTool::ProjectList => {
            let offset = arguments["offset"].as_u64().unwrap_or_default() as usize;
            let limit = arguments["limit"].as_u64().unwrap_or(30) as usize;
            let projects = storage::load_project_index(app)?.projects;
            let next = offset.saturating_add(limit);
            Ok(
                json!({"projects":projects.iter().skip(offset).take(limit).collect::<Vec<_>>(),
                "next_offset":(next < projects.len()).then_some(next)}),
            )
        }
        WorkspaceTool::ProjectRead => {
            let project = selected_project(app, &thread, arguments["project_id"].as_str())?;
            Ok(json!({"project": project}))
        }
        WorkspaceTool::ProjectCreate => create_project(app, source, grant, arguments).await,
        WorkspaceTool::ProjectUpdate => {
            let requested = arguments["project_id"].as_str();
            let selected = selected_project(app, &thread, requested)?;
            let root_set = arguments.get("root_path").is_some();
            let root = arguments["root_path"]
                .as_str()
                .map(existing_directory)
                .transpose()?;
            if ["name", "description", "color", "root_path"]
                .iter()
                .all(|field| arguments.get(*field).is_none())
            {
                return Err("Supply at least one project field to update".into());
            }
            let current = resolve_conversation_project(app, &thread)?;
            let mut details = arguments.clone();
            details["project"] = json!(selected.name);
            details["cwd"] = json!(selected.root_path);
            if root_set {
                details["root_path"] = json!(root);
            }
            if root_set
                || current
                    .as_ref()
                    .is_none_or(|project| project.id != selected.id)
            {
                approve_once(app, source, tool.name(), &details).await?;
            } else {
                approve(app, source, tool.name(), &details).await?;
            }
            workspace_source(app, source, grant, true)?;
            require_same_project(app, &selected)?;
            if arguments["root_path"]
                .as_str()
                .map(existing_directory)
                .transpose()?
                != root
            {
                return Err("The approved project directory changed".into());
            }
            let project = update_project(
                app,
                &selected.id,
                arguments["name"].as_str().map(str::to_owned),
                arguments["description"].as_str().map(str::to_owned),
                arguments.get("description").is_some(),
                arguments["color"].as_str().map(str::to_owned),
                arguments.get("color").is_some(),
                root.map(|path| path.to_string_lossy().into_owned()),
                root_set,
            )
            .await?;
            Ok(json!({"project": project}))
        }
        WorkspaceTool::ProjectDelete => {
            let target = selected_project(app, &thread, arguments["project_id"].as_str())?;
            let force = arguments["force"].as_bool().unwrap_or(false);
            require_empty_project(app, &target, force)?;
            let details = json!({"project_id":target.id,"project":target.name,"cwd":target.root_path,"force":force,"preserve_workspace_files":true});
            approve_once(app, source, tool.name(), &details).await?;
            workspace_source(app, source, grant, true)?;
            require_same_project(app, &target)?;
            require_empty_project(app, &target, force)?;
            storage::delete_project(app, &target.id).await?;
            Ok(json!({"deleted":target.id,"workspace_preserved":true}))
        }
        WorkspaceTool::ProjectClone => clone_project(app, source, grant, arguments).await,
        WorkspaceTool::WorktreeStatus => {
            let cwd = crate::external_agents::workspace::resolve_loaded_cwd(app, &thread)?;
            let project = resolve_conversation_project(app, &thread)?;
            Ok(json!({
                "attached": thread.worktree.is_some(),
                "worktree": thread.worktree,
                "cwd": cwd,
                "project_root": project.and_then(|project| project.root_path),
                "handoff":crate::chat::orchestration::workspace::handoff_status(source),
            }))
        }
        WorkspaceTool::WorktreeList => {
            let selected = arguments["project_id"]
                .as_str()
                .map(|id| storage::find_project_by_id(app, id))
                .transpose()?;
            let cwd = match selected.as_ref() {
                Some(project) => {
                    crate::external_agents::workspace::project_cli_root(project.clone())?
                }
                None => crate::external_agents::workspace::resolve_loaded_cwd(app, &thread)?,
            };
            let options: WorktreeList =
                serde_json::from_value(arguments).map_err(|error| error.to_string())?;
            let branches =
                crate::dock::git::worktree_branch_refs(cwd.to_string_lossy().into_owned()).await?;
            workspace_source(app, source, grant, false)?;
            if let Some(project) = selected {
                require_same_project(app, &project)?;
            }
            Ok(worktree_page(branches, options))
        }
        WorkspaceTool::WorktreeHandoff => {
            crate::chat::orchestration::workspace::queue_handoff(app, source, grant, arguments)
                .await
        }
        WorkspaceTool::BackgroundList => {
            let state = app.state::<AppState>();
            Ok(json!({"tasks": background_task_rows(&state, Some(source))}))
        }
        WorkspaceTool::BackgroundWait => {
            let options: BackgroundWait =
                serde_json::from_value(arguments).map_err(|error| error.to_string())?;
            let state = app.state::<AppState>();
            let deadline =
                tokio::time::Instant::now() + Duration::from_secs(options.timeout_seconds);
            loop {
                workspace_source(app, source, grant, false)?;
                let tasks = background_task_rows(&state, Some(source));
                let (matched, unmatched) = match_background_tasks(&tasks, &options.task_ids);
                let running = matched.iter().any(|row| row["status"] == "running");
                let now = tokio::time::Instant::now();
                if !running || now >= deadline {
                    return Ok(
                        json!({"tasks": matched, "unmatched": unmatched, "timed_out": running}),
                    );
                }
                tokio::time::sleep_until(deadline.min(now + Duration::from_millis(250))).await;
            }
        }
        WorkspaceTool::WorkflowStop => {
            let task_id = arguments["task_id"].as_str().ok_or("task_id is required")?;
            let state = app.state::<AppState>();
            if !state
                .external_background_tasks()
                .lookup_stop(source, task_id)
                .is_some_and(|task| task.kind == "local_workflow" && task.status == "running")
            {
                return Err("No running Claude workflow with that task ID in this thread".into());
            }
            approve(app, source, tool.name(), &arguments).await?;
            workspace_source(app, source, grant, true)?;
            if !request_external_background_stop(&state, source, task_id, Some("local_workflow"))
                .await?
            {
                return Err("No running Claude workflow with that task ID in this thread".into());
            }
            Ok(json!({"task_id": task_id, "stop_requested": true}))
        }
        WorkspaceTool::Workflow => {
            if writes {
                approve(app, source, tool.name(), &arguments).await?;
                workspace_source(app, source, grant, true)?;
            }
            crate::automation::workflow::dispatch(app, source, arguments)
        }
    }
}

fn selected_project(
    app: &AppHandle,
    thread: &Conversation,
    requested: Option<&str>,
) -> Result<ChatProject, String> {
    match requested {
        Some(id) => storage::find_project_by_id(app, id),
        None => resolve_conversation_project(app, thread)?.ok_or_else(|| {
            "This thread has no project. Pass project_id from kivio_project_list".into()
        }),
    }
}

fn require_same_project(app: &AppHandle, before: &ChatProject) -> Result<(), String> {
    let project = storage::find_project_by_id(app, &before.id)?;
    if project.name != before.name || project.root_path != before.root_path {
        return Err("The approved project target changed".into());
    }
    Ok(())
}

fn require_empty_project(
    app: &AppHandle,
    project: &ChatProject,
    force: bool,
) -> Result<(), String> {
    if !force
        && storage::load_index_or_scan(app)?
            .conversations
            .iter()
            .any(|thread| {
                thread.project_id.as_deref() == Some(project.id.as_str())
                    || (thread.project_id.is_none()
                        && thread.folder.as_deref() == Some(project.name.as_str()))
            })
    {
        return Err(
            "This project has conversations. Set force=true to detach them and delete its metadata"
                .into(),
        );
    }
    Ok(())
}

fn existing_directory(raw: &str) -> Result<PathBuf, String> {
    let path = Path::new(raw.trim());
    if !path.is_absolute() || !path.is_dir() {
        return Err("Select an existing absolute directory".into());
    }
    path.canonicalize()
        .map(crate::utils::strip_windows_verbatim_prefix)
        .map_err(|error| format!("Resolve project directory: {error}"))
}

fn selected_new_directory(raw: &str, name: &str) -> Result<PathBuf, String> {
    let path = Path::new(raw.trim());
    if path.file_name().and_then(|value| value.to_str()) != Some(name) {
        return Err("The new folder must match the project name".into());
    }
    let parent = path
        .parent()
        .and_then(|path| path.to_str())
        .ok_or("Select a parent directory")?;
    let target = existing_directory(parent)?.join(name);
    if target.exists() {
        return Err("The selected project folder already exists".into());
    }
    Ok(target)
}

async fn create_project(
    app: &AppHandle,
    source: &str,
    grant: Option<&str>,
    arguments: Value,
) -> Result<Value, String> {
    let name = arguments["name"].as_str().ok_or("name is required")?.trim();
    let supplied = arguments["root_path"].as_str();
    let create_root = supplied.is_none() || arguments["create_root"].as_bool().unwrap_or(false);
    if create_root {
        storage::validate_folder_name(name)?;
    }
    let managed = app
        .path()
        .app_data_dir()
        .map_err(|error| error.to_string())?
        .join("projects");
    let resolve = || match supplied {
        Some(path) if create_root => selected_new_directory(path, name),
        Some(path) => existing_directory(path),
        None => Ok(managed.join(name)),
    };
    let root = resolve()?;
    let mut details = arguments.clone();
    details["cwd"] = json!(root);
    details["create_root"] = json!(create_root);
    approve_once(app, source, WorkspaceTool::ProjectCreate.name(), &details).await?;
    workspace_source(app, source, grant, true)?;
    if resolve()? != root {
        return Err("The approved project directory changed".into());
    }
    if supplied.is_none() {
        std::fs::create_dir_all(&managed)
            .map_err(|error| format!("Create managed project directory: {error}"))?;
        let parent = existing_directory(&managed.to_string_lossy())?;
        let app_root = managed
            .parent()
            .ok_or("Managed project directory is unavailable")?
            .canonicalize()
            .map(crate::utils::strip_windows_verbatim_prefix)
            .map_err(|error| error.to_string())?;
        if parent.parent() != Some(app_root.as_path()) {
            return Err("Managed projects directory leaves the application data root".into());
        }
    }
    let now = chrono::Utc::now().timestamp();
    let project = ChatProject {
        id: format!("proj_{}", uuid::Uuid::new_v4()),
        name: name.into(),
        root_path: Some(root.to_string_lossy().into_owned()),
        description: arguments["description"].as_str().map(str::to_owned),
        color: arguments["color"].as_str().map(str::to_owned),
        created_at: now,
        updated_at: now,
    };
    let mode = if create_root {
        storage::ProjectRoot::NewFolder
    } else {
        storage::ProjectRoot::UniqueExisting
    };
    let project = storage::register_project(&storage::projects_file_path(app)?, project, mode)?;
    let init_error = if supplied.is_none() {
        crate::dock::git::initialize_managed_project(root, name.to_owned())
            .await
            .err()
    } else {
        None
    };
    Ok(json!({"project":project,"init_error":init_error}))
}

async fn clone_project(
    app: &AppHandle,
    source: &str,
    grant: Option<&str>,
    arguments: Value,
) -> Result<Value, String> {
    let raw_parent = arguments["parent_dir"]
        .as_str()
        .ok_or("parent_dir is required")?;
    let parent = existing_directory(raw_parent)?;
    let name = arguments["name"].as_str().ok_or("name is required")?.trim();
    storage::validate_folder_name(name)?;
    let url = crate::chat::project_clone::normalize_clone_url(
        arguments["url"].as_str().ok_or("url is required")?,
    )?;
    let destination = parent.join(name);
    if destination.exists() {
        return Err("The selected project folder already exists".into());
    }
    approve_once(
        app,
        source,
        WorkspaceTool::ProjectClone.name(),
        &json!({"url":url,"name":name,"cwd":destination}),
    )
    .await?;
    workspace_source(app, source, grant, true)?;
    if existing_directory(raw_parent)? != parent {
        return Err("The approved project destination changed".into());
    }
    let project = crate::chat::project_clone::clone_project_checked(
        app,
        &url,
        &parent.to_string_lossy(),
        name,
        || {
            workspace_source(app, source, grant, true)?;
            if existing_directory(raw_parent)? != parent {
                return Err("The approved project destination changed".into());
            }
            Ok(())
        },
    )
    .await?;
    Ok(json!({"project":project}))
}

#[derive(Deserialize)]
struct WorktreeList {
    query: Option<String>,
    ref_kind: Option<RefKind>,
    #[serde(default)]
    offset: usize,
    #[serde(default = "default_ref_limit")]
    limit: usize,
}

fn default_ref_limit() -> usize {
    30
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum RefKind {
    Local,
    Remote,
}

fn worktree_page(branches: GitBranchesResponse, options: WorktreeList) -> Value {
    let query = options.query.unwrap_or_default().trim().to_lowercase();
    let local = branches.branches.into_iter().filter(|branch|
        !matches!(options.ref_kind, Some(RefKind::Remote)) && branch.name.to_lowercase().contains(&query)
    ).map(|branch| json!({
        "name":branch.name,"ref_kind":"local","current":branch.current,"worktree_path":branch.worktree_path,
    }));
    let remote = branches
        .remote_branches
        .into_iter()
        .filter(|branch| {
            !matches!(options.ref_kind, Some(RefKind::Local))
                && branch.name.to_lowercase().contains(&query)
        })
        .map(|branch| {
            json!({
                "name":branch.name,"ref_kind":"remote","remote":branch.remote,"worktree_path":null,
            })
        });
    let mut refs: Vec<_> = local
        .chain(remote)
        .skip(options.offset)
        .take(options.limit + 1)
        .collect();
    let next_offset =
        (refs.len() > options.limit).then_some(options.offset.saturating_add(options.limit));
    refs.truncate(options.limit);
    json!({"refs": refs, "default_branch": branches.default_branch, "next_offset": next_offset})
}

#[derive(Deserialize)]
struct BackgroundWait {
    task_ids: Vec<String>,
    #[serde(default = "default_wait_seconds")]
    timeout_seconds: u64,
}

fn default_wait_seconds() -> u64 {
    10
}

fn match_background_tasks<'a, 'b>(
    rows: &'a [Value],
    ids: &'b [String],
) -> (Vec<&'a Value>, Vec<&'b str>) {
    let mut matched = Vec::new();
    let mut unmatched = Vec::new();
    for id in ids {
        match rows.iter().find(|row| row["id"] == id.as_str()) {
            Some(row) => matched.push(row),
            None => unmatched.push(id.as_str()),
        }
    }
    (matched, unmatched)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[tokio::test]
    async fn loopback_projects_and_worktrees_respect_the_chat_credential() {
        use crate::app_mcp::{issue_chat_credential, ChatMcpClient, KivioServer};
        use crate::chat::{orchestration_queue::OrchestrationQueue, storage};
        use crate::settings::Settings;
        use tauri::utils::config::AppDirectoriesOverride;

        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("repo");
        let linked = temp.path().join("linked checkout");
        let git = |dir: &std::path::Path, args: &[&str]| {
            let output = std::process::Command::new("git")
                .current_dir(dir)
                .args(args)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
        };
        std::fs::create_dir(&root).unwrap();
        git(&root, &["init", "--quiet", "--initial-branch=main"]);
        git(
            &root,
            &[
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.com",
                "commit",
                "--quiet",
                "--allow-empty",
                "-m",
                "init",
            ],
        );
        git(
            &root,
            &[
                "worktree",
                "add",
                "--quiet",
                "-b",
                "task",
                linked.to_str().unwrap(),
            ],
        );

        let mut context = tauri::test::mock_context(tauri::test::noop_assets());
        context.config_mut().app.app_directories_override =
            Some(AppDirectoriesOverride::Root(temp.path().join("app")));
        let mut settings = Settings::default();
        settings.chat_tools.approval_policy = "auto".into();
        let app = tauri::Builder::<tauri::Wry>::default()
            .any_thread()
            .manage(AppState::new_headless(settings, temp.path().join("usage")))
            .manage(OrchestrationQueue::load(&temp.path().join("queue")).unwrap())
            .manage(crate::chat::repository::ConversationRepository::default())
            .manage(KivioServer::default())
            .build(context)
            .unwrap();
        let app = app.handle();
        assert!(app.path().app_data_dir().unwrap().starts_with(temp.path()));
        for (id, dir) in [("proj_caller", root.as_path()), ("proj_other", temp.path())] {
            storage::create_project(
                app,
                ChatProject {
                    id: id.into(),
                    name: id.into(),
                    description: None,
                    color: None,
                    root_path: Some(dir.to_string_lossy().into_owned()),
                    created_at: 0,
                    updated_at: 0,
                },
            )
            .unwrap();
        }
        let id = "conv_scoped_project";
        let mut conversation = json!({
            "id":id, "title":"Project", "provider_id":"test", "model":"test",
            "messages":[], "created_at":0, "updated_at":0, "project_id":"proj_caller",
            "agent_runtime":{"kind":"external","externalAgentId":"codex","externalSandbox":"workspace-write"}
        });
        let path = storage::conversation_file_path(app, id).unwrap();
        std::fs::write(&path, conversation.to_string()).unwrap();

        let client = reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(5))
            .build()
            .unwrap();
        let request = |credential: &crate::app_mcp::McpCredential, body: Value| {
            client
                .post(&credential.url)
                .header("Authorization", &credential.authorization)
                .json(&body)
        };
        let initialize = |credential: &crate::app_mcp::McpCredential| {
            let init = request(
                credential,
                json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{
                    "protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"workspace test","version":"1"}
                }}),
            );
            let ready = request(
                credential,
                json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
            );
            async move {
                assert!(init.send().await.unwrap().status().is_success());
                assert!(ready.send().await.unwrap().status().is_success());
            }
        };
        let call = |credential: &crate::app_mcp::McpCredential, name: &str, args: Value| {
            let request = request(
                credential,
                json!({"jsonrpc":"2.0","id":2,"method":"tools/call",
                    "params":{"name":name,"arguments":args}}),
            );
            async move { request.send().await.unwrap().json::<Value>().await.unwrap()["result"].clone() }
        };

        let credential = issue_chat_credential(app, id, ChatMcpClient::Standard)
            .await
            .unwrap();
        initialize(&credential).await;
        let listed = call(&credential, "kivio_project_list", json!({})).await;
        assert_eq!(
            listed["structuredContent"]["projects"]
                .as_array()
                .unwrap()
                .len(),
            2
        );
        assert_eq!(
            listed["structuredContent"]["projects"][1]["id"],
            "proj_caller"
        );
        let selected = call(
            &credential,
            "kivio_project_read",
            json!({"project_id":"proj_other"}),
        )
        .await;
        assert_eq!(selected["structuredContent"]["project"]["id"], "proj_other");
        assert_eq!(
            call(
                &credential,
                "kivio_project_update",
                json!({"project_id":"proj_other","description":"Needs a one-time approval"}),
            )
            .await["isError"],
            true
        );
        let updated = call(
            &credential,
            "kivio_project_update",
            json!({"description":"Updated over MCP"}),
        )
        .await;
        assert_eq!(
            updated["structuredContent"]["project"]["description"],
            "Updated over MCP"
        );
        assert_eq!(
            storage::find_project_by_id(app, "proj_caller")
                .unwrap()
                .description
                .as_deref(),
            Some("Updated over MCP")
        );
        assert_eq!(
            storage::find_project_by_id(app, "proj_other")
                .unwrap()
                .description,
            None
        );

        let refs = call(
            &credential,
            "tool_call",
            json!({"name":"kivio_worktree_list",
            "arguments":{"query":"task","ref_kind":"local"}}),
        )
        .await;
        let entry = &refs["structuredContent"]["refs"][0];
        assert_eq!(entry["name"], "task");
        assert_eq!(
            std::fs::canonicalize(entry["worktree_path"].as_str().unwrap()).unwrap(),
            std::fs::canonicalize(&linked).unwrap(),
        );
        let status = call(&credential, "kivio_worktree_status", json!({})).await;
        assert_eq!(status["structuredContent"]["attached"], false);
        assert_eq!(
            std::fs::canonicalize(status["structuredContent"]["cwd"].as_str().unwrap()).unwrap(),
            std::fs::canonicalize(&root).unwrap(),
        );
        let denied = call(
            &credential,
            "kivio_worktree_list",
            json!({"workdir":linked}),
        )
        .await;
        assert_eq!(denied["isError"], true);

        let store = call(
            &credential,
            "kivio_workflow",
            json!({
                "action":"store_set","key":"workflow/check","value":{"graph":{
                    "nodes":[
                        {"id":"trigger","type":"trigger.manual"},
                        {"id":"produce","type":"action.set","data":{"set":{"fields":[
                            {"key":"message","value":"{{json.input.request.message}}"}
                        ]}}}
                    ],
                    "edges":[{"id":"edge","source":"trigger","target":"produce"}]
                }}
            }),
        )
        .await;
        assert_eq!(store["isError"], false);
        let started = call(&credential, "kivio_workflow", json!({
            "action":"start","workflow":"check","idempotency_key":"loopback-check","input":{"message":"CLI scope"}
        })).await;
        let run_id = started["structuredContent"]["run"]["id"].as_str().unwrap();
        let completed = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let result = call(
                    &credential,
                    "kivio_workflow",
                    json!({"action":"read","run_id":run_id}),
                )
                .await;
                let status = &result["structuredContent"]["run"]["status"];
                if status != "running" {
                    break result;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .unwrap();
        assert_eq!(completed["structuredContent"]["run"]["status"], "succeeded");
        assert!(completed["structuredContent"]["steps"][1]["output"]
            .as_str()
            .unwrap()
            .contains("CLI scope"));

        use crate::chat::protocol::{register_run, ChatPendingInteractionSnapshot};
        fn approval_run_id(thread: &str) -> String {
            format!("approval-{thread}")
        }
        async fn allow_scope(app: &AppHandle, thread: &str) {
            let state = app.state::<AppState>();
            let run_id = approval_run_id(thread);
            tokio::time::timeout(Duration::from_secs(5), async {
                loop {
                    let pending = state
                        .chat_protocol()
                        .running_snapshot(thread, &run_id, "approval-message")
                        .unwrap_or_else(|| panic!("No approval run was registered for {thread}"))
                        .pending_interactions;
                    if let Some(ChatPendingInteractionSnapshot::ToolApprovalRequested {
                        interaction_id,
                        ..
                    }) = pending.first()
                    {
                        crate::chat::commands::interaction::chat_confirm_tool_call(
                            app.clone(),
                            state.clone(),
                            interaction_id.clone(),
                            true,
                            None,
                            None,
                        )
                        .unwrap();
                        return;
                    }
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .unwrap();
        }
        let launch_id = "conv_launch_workspace";
        let mut launch_source = conversation.clone();
        launch_source["id"] = json!(launch_id);
        launch_source["agent_runtime"] = json!({"kind":"builtin"});
        std::fs::write(
            storage::conversation_file_path(app, launch_id).unwrap(),
            launch_source.to_string(),
        )
        .unwrap();
        let launch_credential = issue_chat_credential(app, launch_id, ChatMcpClient::Standard)
            .await
            .unwrap();
        initialize(&launch_credential).await;
        let state = app.state::<AppState>();
        state.chat_runtime().begin_generation(launch_id);
        register_run(
            app,
            launch_id,
            &approval_run_id(launch_id),
            "approval-message",
            0,
        );
        let denied = call(&launch_credential, "kivio_thread_launch",
            json!({"title":"Forbidden","workspace_strategy":{"type":"existing_worktree","worktree_path":temp.path()}})).await;
        assert_eq!(denied["isError"], true);

        for (strategy, expected_branch) in [
            (json!({"type":"root"}), None),
            (
                json!({"type":"existing_worktree","worktree_path":&linked,"branch":"task"}),
                Some("task"),
            ),
            (
                json!({"type":"worktree","base_ref":"main","branch":"new-child"}),
                Some("new-child"),
            ),
        ] {
            let launch = call(
                &launch_credential,
                "kivio_thread_launch",
                json!({"title":"Approved workspace","project_id":"proj_caller","workspace_strategy":strategy}),
            );
            let (result, ()) = tokio::join!(launch, allow_scope(app, launch_id));
            assert_eq!(result["isError"], false, "{result}");
            let child_id = result["structuredContent"]["thread_id"].as_str().unwrap();
            let child = storage::load_conversation(app, child_id).unwrap();
            assert_eq!(
                child
                    .worktree
                    .as_ref()
                    .map(|worktree| worktree.branch.as_str()),
                expected_branch
            );
            assert_eq!(
                call(
                    &launch_credential,
                    "kivio_thread_read",
                    json!({"thread_id":child_id})
                )
                .await["isError"],
                false
            );
            if let Some(worktree) = child.worktree {
                let saved_path = storage::conversation_file_path(app, child_id).unwrap();
                let mut raw: Value =
                    serde_json::from_str(&std::fs::read_to_string(&saved_path).unwrap()).unwrap();
                raw["worktree"]["branch"] = json!(format!("changed-{}", worktree.branch));
                std::fs::write(saved_path, raw.to_string()).unwrap();
                assert_eq!(
                    call(
                        &launch_credential,
                        "kivio_thread_read",
                        json!({"thread_id":child_id})
                    )
                    .await["isError"],
                    true
                );
            }
        }

        let queue = app.state::<OrchestrationQueue>();
        queue.fill_attachment_quota_for_test();
        let descendants = queue.children(launch_id);
        let conversations = storage::load_index_or_scan(app)
            .unwrap()
            .conversations
            .len();
        let worktrees = root.with_file_name("repo-worktrees");
        let checkouts = std::fs::read_dir(&worktrees).unwrap().count();
        let task = json!({
            "task":"Inspect the project","request_id":"full-attachments",
            "workspace_strategy":{"type":"worktree","base_ref":"main","branch":"quota-test"},
            "attachments":[{"name":"notes.txt","data_base64":"c2VjcmV0"}]
        });
        for _ in 0..2 {
            let rejected = call(&launch_credential, "delegate_task", task.clone()).await;
            assert_eq!(rejected["isError"], true, "{rejected}");
            assert!(
                rejected["content"][0]["text"]
                    .as_str()
                    .unwrap()
                    .contains("8 MiB"),
                "{rejected}"
            );
            assert_eq!(queue.children(launch_id), descendants);
            assert_eq!(
                storage::load_index_or_scan(app)
                    .unwrap()
                    .conversations
                    .len(),
                conversations
            );
            assert_eq!(std::fs::read_dir(&worktrees).unwrap().count(), checkouts);
        }
        let refs = call(
            &launch_credential,
            "kivio_worktree_list",
            json!({"query":"quota-test"}),
        )
        .await;
        assert_eq!(refs["structuredContent"]["refs"], json!([]));

        let extra = temp.path().join("registered");
        std::fs::create_dir(&extra).unwrap();
        std::fs::write(extra.join("keep.txt"), "keep").unwrap();
        let register = call(
            &launch_credential,
            "kivio_project_create",
            json!({"name":"Registered from CLI","root_path":&extra}),
        );
        let (created, ()) = tokio::join!(register, allow_scope(app, launch_id));
        let created_id = created["structuredContent"]["project"]["id"]
            .as_str()
            .unwrap();
        let delete = call(
            &launch_credential,
            "kivio_project_delete",
            json!({"project_id":created_id}),
        );
        let (deleted, ()) = tokio::join!(delete, allow_scope(app, launch_id));
        assert_eq!(deleted["structuredContent"]["workspace_preserved"], true);
        assert_eq!(
            std::fs::read_to_string(extra.join("keep.txt")).unwrap(),
            "keep"
        );

        let generation = state.chat_runtime().begin_generation(id);
        let handoff_run_id = approval_run_id(id);
        let active_reply =
            crate::chat::commands::ChatReplyGuard::try_new(&state, id, &handoff_run_id, generation)
                .unwrap();
        register_run(app, id, &handoff_run_id, "approval-message", 0);
        let handoff = call(
            &credential,
            "kivio_worktree_handoff",
            json!({"base_ref":"main","branch":"handoff"}),
        );
        let (accepted, ()) = tokio::join!(handoff, allow_scope(app, id));
        assert_eq!(accepted["structuredContent"]["handoff"]["status"], "queued");
        assert!(storage::load_conversation(app, id)
            .unwrap()
            .worktree
            .is_none());
        drop(active_reply);
        let moved = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let latest = storage::load_conversation(app, id).unwrap();
                if latest.worktree.is_some() {
                    break latest;
                }
                let pending = crate::chat::orchestration::workspace::handoff_status(id);
                assert_ne!(pending["status"], "failed", "{pending}");
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        assert_eq!(moved.worktree.as_ref().unwrap().branch, "handoff");
        assert!(Path::new(&moved.worktree.as_ref().unwrap().path).is_dir());
        assert_eq!(
            moved.external_cwd.as_deref(),
            Some(moved.worktree.as_ref().unwrap().path.as_str())
        );
        assert!(moved.external_history.is_some());
        assert_eq!(
            call(&credential, "kivio_project_list", json!({})).await["isError"],
            true
        );

        conversation = serde_json::to_value(moved).unwrap();
        conversation["agent_runtime"]["externalSandbox"] = json!("read-only");
        std::fs::write(path, conversation.to_string()).unwrap();
        let stale = call(&credential, "kivio_project_list", json!({})).await;
        assert_eq!(stale["isError"], true);
        let read_only = issue_chat_credential(app, id, ChatMcpClient::Standard)
            .await
            .unwrap();
        initialize(&read_only).await;
        assert_eq!(
            call(&read_only, "kivio_project_read", json!({})).await["isError"],
            false
        );
        let hidden: Value = request(
            &read_only,
            json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{
                "name":"kivio_project_update","arguments":{"description":"Rejected"}
            }}),
        )
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
        assert_eq!(hidden["error"]["code"], -32602);
        assert_eq!(hidden["error"]["message"], "Unknown tool");
        assert_eq!(
            storage::find_project_by_id(app, "proj_caller")
                .unwrap()
                .description
                .as_deref(),
            Some("Updated over MCP")
        );
    }

    #[test]
    fn project_and_worktree_tools_reject_ungranted_locations() {
        use crate::chat::tools::schema::validate_arguments;

        for (tool, arguments) in [
            (WorkspaceTool::ProjectUpdate, json!({"cwd": "/outside"})),
            (
                WorkspaceTool::ProjectList,
                json!({"environment_id": "other"}),
            ),
            (WorkspaceTool::WorktreeList, json!({"workdir": "/outside"})),
            (WorkspaceTool::WorktreeStatus, json!({"thread_id": "other"})),
        ] {
            assert!(validate_arguments(&tool.definition()["inputSchema"], &arguments).is_err());
        }
        let schema = WorkspaceTool::ProjectUpdate.definition()["inputSchema"].clone();
        assert!(validate_arguments(&schema, &json!({"description": null})).is_ok());
    }

    #[tokio::test]
    async fn workflow_stop_sends_only_the_selected_conversations_workflow_to_its_actor() {
        use crate::external_agents::session::live::{
            LaunchConfig, LiveSession, SessionCommand, SessionControl, SessionIdentity,
        };
        use std::sync::{atomic::AtomicBool, Arc};

        let app = crate::state::test_app_state();
        let (sender, mut commands) = tokio::sync::mpsc::channel(4);
        let control = SessionControl::spawn(sender, std::future::pending());
        let identity = SessionIdentity::from_control(&control);
        app.external_live_sessions().register(
            "caller".into(),
            LiveSession {
                control,
                _chat_credential: None,
                agent_id: "claude".into(),
                cwd: "/workspace".into(),
                launch_config: LaunchConfig::default(),
                last_activity: std::time::Instant::now(),
                child_pid: None,
                turns_served: 1,
                busy: Arc::new(AtomicBool::new(false)),
            },
        );
        for (id, kind) in [("workflow", "local_workflow"), ("shell", "local_bash")] {
            app.external_background_tasks()
                .upsert_external_background_task(
                    "caller",
                    &identity,
                    id,
                    "running",
                    Some(kind),
                    None,
                    None,
                );
        }
        let rows = background_task_rows(&app, Some("caller"));
        let task_id = |kind: &str| {
            rows.iter().find(|row| row["kind"] == kind).unwrap()["id"]
                .as_str()
                .unwrap()
        };
        let workflow = task_id("local_workflow");
        let shell = task_id("local_bash");
        let kind = Some("local_workflow");
        assert!(background_task_rows(&app, Some("other")).is_empty());
        assert!(
            !request_external_background_stop(&app, "other", workflow, kind)
                .await
                .unwrap()
        );
        assert!(
            !request_external_background_stop(&app, "caller", shell, kind)
                .await
                .unwrap()
        );
        assert!(commands.try_recv().is_err());
        assert!(
            request_external_background_stop(&app, "caller", workflow, kind)
                .await
                .unwrap()
        );
        assert!(matches!(
            commands.try_recv().unwrap(),
            SessionCommand::StopTask { task_id } if task_id == "workflow"
        ));
        let rows = background_task_rows(&app, Some("caller"));
        let ids = ["unknown".to_owned(), workflow.to_owned(), shell.to_owned()];
        let (matched, unmatched) = match_background_tasks(&rows, &ids);
        assert_eq!(unmatched, ["unknown"]);
        assert_eq!(matched[0]["status"], "stopped");
        assert_eq!(matched[1]["status"], "running");
    }
}
