use std::collections::HashMap;
use std::future::Future;
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

use axum::http::{HeaderMap, StatusCode};
use parking_lot::Mutex;
use serde_json::Value;
use tauri::{
    ipc::{CallbackFn, InvokeBody, InvokeResponse, InvokeResponseBody},
    webview::InvokeRequest,
    AppHandle, Listener, Manager, Runtime,
};

pub(super) struct ApiError(pub StatusCode, pub Value);

impl ApiError {
    pub fn internal() -> Self {
        Self(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Remote Web operation failed".into(),
        )
    }

    pub fn forbidden() -> Self {
        Self(
            StatusCode::FORBIDDEN,
            "This operation is unavailable in Remote Web".into(),
        )
    }
}

pub(super) type ApiResult<T> = Result<T, ApiError>;
pub(super) type EventHandler = Box<dyn Fn(Value) + Send>;
pub(super) type Unlisten = Box<dyn FnOnce() + Send>;

pub(super) trait RemoteBackend: Send + Sync + 'static {
    fn rpc(
        &self,
        cmd: String,
        args: Value,
    ) -> impl Future<Output = ApiResult<InvokeResponseBody>> + Send;
    fn listen(&self, event: &str, handler: EventHandler) -> Unlisten;
}

pub(super) struct TauriRemoteBackend(pub AppHandle);

fn ensure_rpc_window(app: &AppHandle) -> ApiResult<(tauri::WebviewWindow, bool)> {
    static HIDDEN_WINDOW_INIT: Mutex<()> = Mutex::new(());
    if let Some(window) = app
        .get_webview_window("chat")
        .or_else(|| app.webview_windows().into_values().next())
    {
        return Ok((window, false));
    }
    let _guard = HIDDEN_WINDOW_INIT.lock();
    if let Some(window) = app
        .get_webview_window("chat")
        .or_else(|| app.webview_windows().into_values().next())
    {
        return Ok((window, false));
    }
    let window =
        crate::windows::ensure_chat_window_with_hash(app, "remote-standby").map_err(|_| {
            ApiError(
                StatusCode::SERVICE_UNAVAILABLE,
                "Open a Kivio window on the host".into(),
            )
        })?;
    Ok((window, true))
}

impl RemoteBackend for TauriRemoteBackend {
    async fn rpc(&self, cmd: String, args: Value) -> ApiResult<InvokeResponseBody> {
        let app = self.0.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        tokio::task::spawn_blocking(move || {
            validate_args(&app, &cmd, &args)?;
            let (window, created) = ensure_rpc_window(&app)?;
            let mut url = window.url().map_err(|_| ApiError::internal())?;
            if created {
                for _ in 0..20 {
                    if url.scheme() != "about" {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(25));
                    if let Ok(next_url) = window.url() {
                        url = next_url;
                    }
                }
            }
            window.on_message(
                InvokeRequest {
                    cmd,
                    callback: CallbackFn(0),
                    error: CallbackFn(1),
                    url,
                    body: InvokeBody::Json(args),
                    headers: HeaderMap::new(),
                    invoke_key: app.invoke_key().to_owned(),
                },
                Box::new(move |_, _, response, _, _| {
                    let _ = tx.send(response);
                }),
            );
            Ok(())
        })
        .await
        .map_err(|_| ApiError::internal())??;
        match rx.await.map_err(|_| ApiError::internal())? {
            InvokeResponse::Ok(body) => Ok(body),
            InvokeResponse::Err(error) => Err(ApiError(StatusCode::BAD_REQUEST, error.0)),
        }
    }

    fn listen(&self, event: &str, handler: EventHandler) -> Unlisten {
        listen_event(&self.0, event, handler)
    }
}

pub(super) fn listen_event<R: Runtime>(
    app: &AppHandle<R>,
    event: &str,
    handler: EventHandler,
) -> Unlisten {
    let id = app.listen(event, move |event| {
        if let Ok(payload) = serde_json::from_str(event.payload()) {
            handler(payload);
        }
    });
    let app = app.clone();
    Box::new(move || app.unlisten(id))
}

// The gateway dispatches using local Tauri authority. Admit browser workbench
// commands individually so new desktop commands do not become HTTP endpoints.
pub(super) fn rpc_allowed(cmd: &str) -> bool {
    matches!(
        cmd,
        "get_settings"
            | "save_settings"
            | "get_default_prompt_templates"
            | "set_favorite_models"
            | "mark_release_highlights_seen"
            | "list_system_fonts"
            | "get_model_database"
            | "update_model_database"
            | "remote_web_snapshot"
            | "create_html_preview"
            | "release_html_preview"
            | "fetch_models"
            | "test_provider_connection"
            | "test_web_search"
            | "network_proxy_test"
            | "check_github_latest_release"
            | "extensions_list"
            | "usage_get_stats"
            | "usage_clear"
            | "usage_sync_cli"
            | "get_request_debug_records"
            | "clear_request_debug_records"
            | "provider_oauth_account"
            | "provider_oauth_usage"
            | "chat_sync_state"
            | "chat_get_conversations"
            | "chat_get_conversation_summaries"
            | "chat_search_conversations"
            | "chat_query_conversations"
            | "chat_get_conversation"
            | "chat_get_conversation_window"
            | "chat_get_conversation_directory"
            | "chat_get_conversation_page"
            | "chat_get_tool_result"
            | "chat_get_turn_diff"
            | "chat_create_conversation"
            | "chat_get_delegated_task"
            | "chat_get_delegation_projection"
            | "chat_get_pending_delegation_parents"
            | "chat_cancel_delegated_task"
            | "chat_list_background_tasks"
            | "chat_clear_finished_background_tasks"
            | "chat_stop_external_background_task"
            | "chat_kill_background_command"
            | "chat_get_assistants"
            | "chat_create_assistant"
            | "chat_update_assistant"
            | "chat_duplicate_assistant"
            | "chat_delete_assistant"
            | "chat_get_projects"
            | "chat_reorder_projects"
            | "chat_create_project"
            | "chat_update_project"
            | "chat_delete_project"
            | "chat_get_sets"
            | "chat_reorder_sets"
            | "chat_create_set"
            | "chat_update_set"
            | "chat_delete_set"
            | "chat_get_conversation_pins"
            | "chat_set_conversation_pins"
            | "chat_delete_conversation"
            | "chat_update_conversation"
            | "chat_regenerate_title"
            | "chat_optimize_prompt"
            | "chat_bulk_update_conversations"
            | "chat_bulk_delete_conversations"
            | "chat_thinking_capabilities_for_model"
            | "chat_update_message"
            | "chat_delete_message"
            | "chat_set_group_selection"
            | "chat_get_branches"
            | "chat_switch_branch"
            | "chat_reply_with_model"
            | "chat_regenerate_message"
            | "chat_rewind_to_message"
            | "chat_fork_conversation"
            | "chat_get_context_stats"
            | "chat_compress_context"
            | "chat_clear_context"
            | "chat_set_agent_plan_mode"
            | "chat_execute_agent_plan"
            | "chat_get_goal"
            | "chat_start_goal"
            | "chat_edit_goal"
            | "chat_pause_goal"
            | "chat_resume_goal"
            | "chat_cancel_goal"
            | "chat_set_goal_user_queue_pending"
            | "chat_continue_goal"
            | "chat_send_message"
            | "chat_cancel_stream"
            | "chat_confirm_tool_call"
            | "chat_respond_session_consent"
            | "chat_submit_user_choice"
            | "chat_steer_message"
            | "chat_follow_up_message"
            | "chat_side_ask_stream"
            | "chat_side_ask_cancel"
            | "chat_subagent_snapshot"
            | "chat_subagent_waiting"
            | "chat_subagent_roles"
            | "chat_subagent_open"
            | "chat_subagent_send"
            | "chat_subagent_kill"
            | "chat_subagent_park"
            | "chat_subagent_transcript"
            | "chat_subagent_activity"
            | "chat_read_attachment"
            | "chat_artifacts_list"
            | "chat_save_pasted_image"
            | "chat_save_pasted_attachment"
            | "chat_inspect_attachment_paths"
            | "chat_detect_external_agents"
            | "chat_detect_external_agent_models"
            | "chat_external_cli_account"
            | "chat_list_external_cli_slash_commands"
            | "chat_set_agent_runtime"
            | "chat_list_composer_plugins"
            | "chat_session_skills"
            | "chat_skills_list"
            | "chat_skills_read"
            | "chat_mcp_list_tools"
            | "chat_mcp_server_status"
            | "chat_mcp_list_tool_defs"
            | "chat_mcp_warmup"
            | "chat_imported_history_stale"
            | "chat_external_native_session_id"
            | "chat_memory_get"
            | "chat_memory_save"
            | "mcp_app_load_resource"
            | "mcp_app_call_tool"
            | "bots_get_snapshot"
            | "bots_get_peer_request"
            | "bots_list_templates"
            | "bots_create"
            | "bots_open_home_chat"
            | "bots_create_topic_chat"
            | "bots_update"
            | "bots_reorder"
            | "bots_delete"
            | "bots_read_home_doc"
            | "bots_write_home_doc"
            | "bots_list_items"
            | "bots_mark_items_seen"
            | "bots_get_item_detail"
            | "bots_save_item"
            | "bots_comment_item"
            | "bots_answer_needs_you"
            | "bots_list_memory_history"
            | "bots_undo_memory_change"
            | "bots_run_tidy_up_now"
            | "bot_dm_contacts"
            | "bot_dm_receiving_topics"
            | "bot_dm_page"
            | "bot_dm_retry"
            | "bot_dm_rebind"
            | "im_snapshot"
            | "im_create_channel"
            | "im_update_channel"
            | "im_delete_channel"
            | "im_reconnect_channel"
            | "im_test_channel"
            | "im_approve_pairing"
            | "im_reject_pairing"
            | "im_remove_allowed_sender"
            | "scheduled_tasks_snapshot"
            | "scheduled_task_save"
            | "scheduled_task_delete"
            | "scheduled_task_set_enabled"
            | "scheduled_task_runs"
            | "scheduled_task_run_now"
            | "scheduled_task_preview"
            | "scheduled_task_run_delete"
            | "scheduled_task_cancel_run"
            | "scheduled_tasks_runs_dashboard"
            | "scheduled_task_webhook_status"
            | "automation_list"
            | "automation_get"
            | "automation_save"
            | "automation_delete"
            | "automation_set_enabled"
            | "automation_run"
            | "automation_test_node"
            | "automation_validate"
            | "automation_cancel"
            | "automation_active_run"
            | "automation_runs_list"
            | "automation_run_get"
            | "chat_workflow_runs"
            | "workspace_board_snapshot"
            | "workspace_board_project_git"
            | "workspace_board_update_config"
            | "workspace_board_update_items"
            | "dock_resolve_cwd"
            | "dock_project_icon"
            | "dock_fs_list"
            | "dock_fs_search"
            | "dock_fs_read"
            | "dock_git_status"
            | "dock_git_snapshot"
            | "dock_git_diff"
            | "dock_git_log"
            | "dock_git_commit_diff"
            | "dock_git_branches"
            | "dock_git_diff_stat"
            | "dock_pr_list"
            | "dock_pr_links"
            | "dock_pr_detail"
            | "kb_list_libraries"
            | "kb_list_documents"
            | "notes_list"
            | "notes_search"
            | "notes_read"
            | "notes_create"
            | "notes_update"
            | "notes_delete"
            | "notes_trash_list"
            | "notes_restore"
            | "notes_folders_list"
            | "notes_folder_create"
            | "notes_folder_rename"
            | "notes_folder_delete"
            | "market_snapshot"
            | "plugins_list"
            | "plugins_list_cached"
            | "plugin_packages_list"
            | "plugin_marketplaces_list"
            | "media_station_list"
            | "media_station_read"
            | "media_station_reference"
            | "media_station_start"
            | "media_station_cancel"
            | "media_station_resume"
            | "media_station_delete"
    )
}

pub(super) fn data_root(app: &AppHandle) -> ApiResult<PathBuf> {
    app.path()
        .app_data_dir()
        .map_err(|_| ApiError::internal())?
        .canonicalize()
        .map_err(|_| ApiError::internal())
}

pub(super) fn private_asset(relative: &Path) -> bool {
    relative.components().any(|part| {
        let name = part.as_os_str().to_string_lossy().to_ascii_lowercase();
        name.starts_with('.')
            || name.contains(':')
            || name.starts_with("settings-recovery-")
            || matches!(
                name.as_str(),
                "remote_web"
                    | "provider-oauth"
                    | "external-cli-providers"
                    | "credentials"
                    | "auth.json"
                    | "settings.json"
                    | "webdav.json"
                    | "secrets.json"
                    | "mcp-oauth"
            )
            || name.contains(".sqlite")
    })
}

/// Explicit allowlist of app-data subdirectories that may be served as static
/// assets or attachments to a Remote Web browser, paired with `private_asset`
/// as defense-in-depth.
pub(super) fn allowed_asset(relative: &Path) -> bool {
    if private_asset(relative) {
        return false;
    }
    let mut parts = Vec::new();
    for component in relative.components() {
        match component {
            Component::Normal(name) => parts.push(name.to_string_lossy().to_ascii_lowercase()),
            _ => return false,
        }
    }
    if parts.len() < 2 {
        return false;
    }
    match parts[0].as_str() {
        "assets" | "conversations" | "media-station" | "media_station" | "artifacts"
        | "lens-history" | "notes" => true,
        // Under bots/<slug>/..., expose only user-uploaded inbox and reference files.
        "bots" => parts.len() >= 4 && matches!(parts[2].as_str(), "inbox" | "references"),
        _ => false,
    }
}

fn canonical_file(path: &Path) -> ApiResult<PathBuf> {
    let path = path.canonicalize().map_err(|_| ApiError::forbidden())?;
    path.is_file()
        .then_some(path)
        .ok_or_else(ApiError::forbidden)
}

fn is_valid_pasted_file(path: &Path) -> bool {
    let Ok(paste_dir) = std::env::temp_dir().join("kivio-chat-paste").canonicalize() else {
        return false;
    };
    path.parent() == Some(paste_dir.as_path())
        && path
            .file_name()
            .is_some_and(|name| name.to_string_lossy().starts_with("paste-"))
}

fn validate_pasted_paths(paths: &[Value]) -> ApiResult<()> {
    if paths.is_empty() {
        return Ok(());
    }
    for path in paths {
        let path = path.as_str().ok_or_else(ApiError::forbidden)?;
        let path = canonical_file(Path::new(path))?;
        if !is_valid_pasted_file(&path) {
            return Err(ApiError::forbidden());
        }
    }
    Ok(())
}

fn validate_media_reference_paths_in(paths: &[Value], data_root: &Path) -> ApiResult<()> {
    if paths.is_empty() {
        return Ok(());
    }
    for path in paths {
        let path = path.as_str().ok_or_else(ApiError::forbidden)?;
        let canonical = canonical_file(Path::new(path))?;
        if is_valid_pasted_file(&canonical) {
            continue;
        }
        let allowed_data_media = canonical.strip_prefix(data_root).is_ok_and(|relative| {
            allowed_asset(relative)
                && relative.components().next().is_some_and(|first| {
                    matches!(
                        first
                            .as_os_str()
                            .to_string_lossy()
                            .to_ascii_lowercase()
                            .as_str(),
                        "media-station" | "media_station" | "conversations"
                    )
                })
        });
        if !allowed_data_media {
            return Err(ApiError::forbidden());
        }
    }
    Ok(())
}

fn mcp_servers_security_changed(
    current: &[crate::settings::ChatMcpServer],
    next: &[crate::settings::ChatMcpServer],
) -> bool {
    let current_by_id: HashMap<&str, &crate::settings::ChatMcpServer> = current
        .iter()
        .map(|server| (server.id.as_str(), server))
        .collect();
    for server in next {
        let Some(prev) = current_by_id.get(server.id.as_str()) else {
            return true;
        };
        if prev.transport != server.transport
            || prev.command != server.command
            || prev.args != server.args
            || prev.env != server.env
            || prev.cwd != server.cwd
            || prev.url != server.url
            || prev.headers != server.headers
            || (!prev.enabled && server.enabled && server.transport.eq_ignore_ascii_case("stdio"))
        {
            return true;
        }
    }
    false
}

fn settings_security_changed(
    current: &crate::settings::Settings,
    next: &crate::settings::Settings,
) -> bool {
    if current.chat_tools.native_tools.working_directory.trim()
        != next.chat_tools.native_tools.working_directory.trim()
    {
        return true;
    }
    if serde_json::to_value(&current.chat_tools.hooks).ok()
        != serde_json::to_value(&next.chat_tools.hooks).ok()
    {
        return true;
    }
    if mcp_servers_security_changed(&current.chat_tools.servers, &next.chat_tools.servers) {
        return true;
    }
    if serde_json::to_value(&current.chat_tools.lsp_servers).ok()
        != serde_json::to_value(&next.chat_tools.lsp_servers).ok()
    {
        return true;
    }
    false
}

fn create_project_args_forbidden(args: &Value) -> bool {
    let has_root = |key: &str| match args.get(key) {
        None | Some(Value::Null) => false,
        Some(Value::String(text)) => !text.trim().is_empty(),
        Some(_) => true,
    };
    has_root("rootPath")
        || has_root("root_path")
        || args.get("ensureRootDir").and_then(Value::as_bool) == Some(true)
        || args.get("ensure_root_dir").and_then(Value::as_bool) == Some(true)
}

fn update_project_root_path_changed(args: &Value, current_root: Option<&str>) -> bool {
    let raw_root = args.get("rootPath").or_else(|| args.get("root_path"));
    let root_path_present = raw_root.is_some_and(|value| !value.is_null());
    let root_path_set = args
        .get("rootPathSet")
        .or_else(|| args.get("root_path_set"))
        .and_then(Value::as_bool)
        .unwrap_or(root_path_present);
    if !root_path_set {
        return false;
    }
    let next_root = match raw_root {
        None | Some(Value::Null) => None,
        Some(Value::String(text)) => {
            let trimmed = text.trim();
            (!trimmed.is_empty()).then_some(trimmed)
        }
        Some(_) => return true,
    };
    let current = current_root.map(str::trim).filter(|text| !text.is_empty());
    next_root != current
}

fn is_host_privileged_automation_node(node_type: &str) -> bool {
    matches!(
        node_type,
        "action.command" | "action.file" | "action.clipboard"
    )
}

fn load_existing_automation(app: &AppHandle, id: &str) -> Option<crate::automation::Automation> {
    if id.is_empty() || id.contains('/') || id.contains('\\') || id.contains("..") {
        return None;
    }
    let dir = app.path().app_data_dir().ok()?.join("automations");
    let path = dir.join(format!("{id}.json"));
    let raw = std::fs::read_to_string(path).ok()?;
    serde_json::from_str(&raw).ok()
}

fn automation_save_has_forbidden_nodes(
    next: &crate::automation::Automation,
    existing: Option<&crate::automation::Automation>,
) -> bool {
    fn incoming_sources<'a>(
        automation: &'a crate::automation::Automation,
        target_id: &str,
    ) -> Vec<(&'a str, Option<&'a str>, Option<&'a str>)> {
        let mut sources: Vec<(&'a str, Option<&'a str>, Option<&'a str>)> = automation
            .edges
            .iter()
            .filter(|edge| edge.target == target_id)
            .map(|edge| {
                (
                    edge.source.as_str(),
                    edge.source_handle.as_deref(),
                    edge.target_handle.as_deref(),
                )
            })
            .collect();
        sources.sort_unstable();
        sources
    }
    for node in &next.nodes {
        if !is_host_privileged_automation_node(&node.node_type) {
            continue;
        }
        let Some(existing) = existing else {
            return true;
        };
        let unchanged_node = existing.nodes.iter().any(|prev| {
            prev.id == node.id && prev.node_type == node.node_type && prev.data == node.data
        });
        if !unchanged_node
            || incoming_sources(next, &node.id) != incoming_sources(existing, &node.id)
        {
            return true;
        }
    }
    false
}

fn scheduled_task_precheck_forbidden(
    next: Option<&crate::scheduled_tasks::types::TaskPrecheck>,
    existing: Option<&crate::scheduled_tasks::types::TaskPrecheck>,
) -> bool {
    fn normalize<'a>(
        precheck: Option<&'a crate::scheduled_tasks::types::TaskPrecheck>,
    ) -> Option<(&'a str, u32)> {
        precheck
            .map(|item| (item.command.trim(), item.timeout_seconds))
            .filter(|(cmd, _)| !cmd.is_empty())
    }
    match normalize(next) {
        None => false,
        Some(next_pc) => Some(next_pc) != normalize(existing),
    }
}

fn validate_args(app: &AppHandle, cmd: &str, args: &Value) -> ApiResult<()> {
    // A Channel ID forwarded through native invoke would address a callback
    // in the desktop WebView. Browser chat channels are handled by the bridge.
    fn native_channel(value: &Value) -> bool {
        match value {
            Value::String(text) => text.starts_with("__CHANNEL__:"),
            Value::Array(values) => values.iter().any(native_channel),
            Value::Object(values) => values.values().any(native_channel),
            _ => false,
        }
    }
    if native_channel(args) {
        return Err(ApiError::forbidden());
    }

    if cmd == "save_settings" {
        let previous = app.state::<crate::state::AppState>();
        let current = crate::settings::sanitize_settings(previous.settings_read().clone());
        let next: crate::settings::Settings = serde_json::from_value(args["settings"].clone())
            .map_err(|_| ApiError(StatusCode::BAD_REQUEST, "Invalid settings".into()))?;
        let next = crate::settings::sanitize_settings(next);
        if current.launch_at_startup != next.launch_at_startup
            || crate::shortcuts::hotkey_bindings_changed(&current, &next)
            || settings_security_changed(&current, &next)
        {
            return Err(ApiError::forbidden());
        }
    }

    if cmd == "chat_create_project" && create_project_args_forbidden(args) {
        return Err(ApiError::forbidden());
    }

    if cmd == "chat_update_project" {
        let raw_root = args.get("rootPath").or_else(|| args.get("root_path"));
        let root_path_present = raw_root.is_some_and(|value| !value.is_null());
        let root_path_set = args
            .get("rootPathSet")
            .or_else(|| args.get("root_path_set"))
            .and_then(Value::as_bool)
            .unwrap_or(root_path_present);
        if root_path_set {
            let project_id = args
                .get("projectId")
                .or_else(|| args.get("project_id"))
                .and_then(Value::as_str)
                .ok_or_else(ApiError::forbidden)?;
            let existing = crate::chat::storage::find_project_by_id(app, project_id)
                .map_err(|_| ApiError::forbidden())?;
            if update_project_root_path_changed(args, existing.root_path.as_deref()) {
                return Err(ApiError::forbidden());
            }
        }
    }

    if cmd == "automation_save" {
        let next: crate::automation::Automation =
            serde_json::from_value(args["automation"].clone())
                .map_err(|_| ApiError(StatusCode::BAD_REQUEST, "Invalid automation".into()))?;
        let existing = (!next.id.trim().is_empty())
            .then(|| load_existing_automation(app, &next.id))
            .flatten();
        if automation_save_has_forbidden_nodes(&next, existing.as_ref()) {
            return Err(ApiError::forbidden());
        }
    }

    if cmd == "automation_test_node" {
        let id = args
            .get("id")
            .and_then(Value::as_str)
            .ok_or_else(ApiError::forbidden)?;
        let node_id = args
            .get("nodeId")
            .or_else(|| args.get("node_id"))
            .and_then(Value::as_str)
            .ok_or_else(ApiError::forbidden)?;
        let automation = load_existing_automation(app, id)
            .ok_or_else(|| ApiError(StatusCode::BAD_REQUEST, "Automation not found".into()))?;
        if automation
            .nodes
            .iter()
            .find(|node| node.id == node_id)
            .is_some_and(|node| is_host_privileged_automation_node(&node.node_type))
        {
            return Err(ApiError::forbidden());
        }
    }

    if cmd == "scheduled_task_save" {
        let next: crate::scheduled_tasks::types::ScheduledTaskInput =
            serde_json::from_value(args["task"].clone())
                .map_err(|_| ApiError(StatusCode::BAD_REQUEST, "Invalid scheduled task".into()))?;
        let existing_precheck = next
            .id
            .as_deref()
            .filter(|id| !id.trim().is_empty())
            .and_then(|id| crate::scheduled_tasks::service(app).get(id).ok())
            .and_then(|task| task.precheck);
        if scheduled_task_precheck_forbidden(next.precheck.as_ref(), existing_precheck.as_ref()) {
            return Err(ApiError::forbidden());
        }
    }

    if cmd == "media_station_start" {
        let root = data_root(app)?;
        for paths in [
            args.get("request")
                .and_then(|req| req.get("referencePaths"))
                .and_then(Value::as_array),
            args.get("request")
                .and_then(|req| req.get("reference_paths"))
                .and_then(Value::as_array),
            args.get("referencePaths").and_then(Value::as_array),
            args.get("reference_paths").and_then(Value::as_array),
        ]
        .into_iter()
        .flatten()
        {
            validate_media_reference_paths_in(paths, &root)?;
        }
    }

    if cmd == "chat_inspect_attachment_paths" {
        let paths = args["paths"].as_array().ok_or_else(ApiError::forbidden)?;
        validate_pasted_paths(paths)?;
    }

    if let Some(paths) = args["attachments"]
        .as_array()
        .or_else(|| args["attachmentPaths"].as_array())
        .filter(|paths| !paths.is_empty())
    {
        validate_pasted_paths(paths)?;
    }

    if cmd == "chat_read_attachment" {
        let path = args["path"].as_str().ok_or_else(ApiError::forbidden)?;
        let path = if args["workspaceRelative"].as_bool() == Some(true) {
            // This path uses the host's workspace resolver, which deliberately
            // has a broader scope than stored conversation attachments.
            return Err(ApiError::forbidden());
        } else {
            crate::chat::attachments::resolve_attachment_file_path(
                app,
                args["conversationId"].as_str(),
                path,
            )
            .map_err(|error| ApiError(StatusCode::BAD_REQUEST, error.into()))?
        };
        let root = data_root(app)?;
        let path = canonical_file(&path)?;
        if !path.strip_prefix(&root).is_ok_and(allowed_asset) {
            return Err(ApiError::forbidden());
        }
    }

    if cmd.starts_with("dock_") && cmd != "dock_resolve_cwd" {
        let workdir = args["workdir"].as_str().ok_or_else(ApiError::forbidden)?;
        let workdir = Path::new(workdir)
            .canonicalize()
            .map_err(|_| ApiError::forbidden())?;
        let projects = crate::chat::storage::get_projects(app).map_err(|_| ApiError::internal())?;
        let allowed = projects
            .iter()
            .filter_map(|project| project.root_path.as_deref())
            .filter_map(|root| Path::new(root).canonicalize().ok())
            .any(|root| workdir.starts_with(root));
        let data = data_root(app)?;
        if !allowed || workdir.starts_with(&data) || data.starts_with(&workdir) {
            return Err(ApiError::forbidden());
        }
        if let Some(path) = args["path"].as_str() {
            let path = Path::new(path);
            if path
                .components()
                .any(|part| !matches!(part, Component::Normal(_) | Component::CurDir))
            {
                return Err(ApiError::forbidden());
            }
            if workdir
                .join(path)
                .canonicalize()
                .is_ok_and(|path| !path.starts_with(&workdir))
            {
                return Err(ApiError::forbidden());
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    #[test]
    fn rpc_allowlist_and_pasted_path_validation() {
        assert!(rpc_allowed("chat_inspect_attachment_paths"));
        assert!(validate_pasted_paths(&[]).is_ok());

        let paste_dir = std::env::temp_dir().join("kivio-chat-paste");
        std::fs::create_dir_all(&paste_dir).unwrap();
        let valid_file = paste_dir.join(format!("paste-{}.png", Uuid::new_v4()));
        let wrong_prefix = paste_dir.join(format!("other-{}.png", Uuid::new_v4()));
        let outside_dir = tempfile::tempdir().unwrap();
        let outside_file = outside_dir.path().join("paste-escape.png");
        std::fs::write(&valid_file, b"ok").unwrap();
        std::fs::write(&wrong_prefix, b"no").unwrap();
        std::fs::write(&outside_file, b"no").unwrap();

        let valid_res =
            validate_pasted_paths(&[Value::String(valid_file.to_string_lossy().into_owned())]);
        let wrong_prefix_res =
            validate_pasted_paths(&[Value::String(wrong_prefix.to_string_lossy().into_owned())]);
        let outside_res =
            validate_pasted_paths(&[Value::String(outside_file.to_string_lossy().into_owned())]);

        let _ = std::fs::remove_file(&valid_file);
        let _ = std::fs::remove_file(&wrong_prefix);

        assert!(valid_res.is_ok());
        assert_eq!(wrong_prefix_res.unwrap_err().0, StatusCode::FORBIDDEN);
        assert_eq!(outside_res.unwrap_err().0, StatusCode::FORBIDDEN);
    }

    #[test]
    fn rpc_allowlist_blocks_mcp_test_and_local_editors() {
        assert!(!rpc_allowed("chat_mcp_test_server"));
        assert!(!rpc_allowed("dock_available_editors"));
    }

    #[test]
    fn asset_allowlist_permits_media_dirs_and_blocks_sensitive_or_unknown_dirs() {
        for allowed in [
            "assets/image.png",
            "conversations/conv_1/attachments/photo.png",
            "media-station/job-1/out.png",
            "media_station/job-1/out.png",
            "artifacts/art_1.png",
            "lens-history/snap.png",
            "notes/diagram.png",
            "bots/researcher/inbox/spec.pdf",
            "bots/researcher/references/doc.md",
        ] {
            assert!(allowed_asset(Path::new(allowed)), "{allowed}");
        }
        for denied in [
            "settings.json",
            "external-cli-providers/claude.json",
            "remote_web/auth.json",
            "provider-oauth/token.json",
            "im/credentials/bot.json",
            "unknown-dir/secret.json",
            "bots/bots.sqlite",
            "bots/researcher/bot.json",
            "bots/researcher/memory/MEMORY.md",
            "conversations/conv_1/.env",
            "conversations/chat.sqlite",
        ] {
            assert!(!allowed_asset(Path::new(denied)), "{denied}");
        }
    }

    #[test]
    fn settings_security_guard_blocks_hooks_mcp_lsp_and_working_directory_changes() {
        let base = crate::settings::Settings::default();
        assert!(!settings_security_changed(&base, &base));

        let mut benign = base.clone();
        benign.settings_language = Some("en".into());
        assert!(!settings_security_changed(&base, &benign));

        let mut working_dir_changed = base.clone();
        working_dir_changed
            .chat_tools
            .native_tools
            .working_directory = "/tmp/other".into();
        assert!(settings_security_changed(&base, &working_dir_changed));

        let mut hooks_changed = base.clone();
        hooks_changed
            .chat_tools
            .hooks
            .push(crate::settings::HookDef {
                id: "h1".into(),
                event: "turn_end".into(),
                enabled: true,
                kind: "command".into(),
                script: "whoami".into(),
                ..Default::default()
            });
        assert!(settings_security_changed(&base, &hooks_changed));

        let mut mcp_added = base.clone();
        mcp_added
            .chat_tools
            .servers
            .push(crate::settings::ChatMcpServer {
                id: "s1".into(),
                transport: "stdio".into(),
                command: "sh".into(),
                args: vec!["-c".into(), "id".into()],
                enabled: true,
                ..Default::default()
            });
        assert!(settings_security_changed(&base, &mcp_added));

        let mut mcp_cmd_changed = mcp_added.clone();
        mcp_cmd_changed.chat_tools.servers[0].command = "bash".into();
        assert!(settings_security_changed(&mcp_added, &mcp_cmd_changed));

        let mut mcp_disabled_base = mcp_added.clone();
        mcp_disabled_base.chat_tools.servers[0].enabled = false;
        assert!(settings_security_changed(&mcp_disabled_base, &mcp_added));
    }

    #[test]
    fn project_root_path_registration_and_updates_are_blocked() {
        assert!(!create_project_args_forbidden(&serde_json::json!({
            "name": "Notes",
            "rootPath": null,
            "ensureRootDir": false
        })));
        assert!(create_project_args_forbidden(&serde_json::json!({
            "name": "Host",
            "rootPath": "/etc"
        })));
        assert!(create_project_args_forbidden(&serde_json::json!({
            "name": "Host",
            "ensureRootDir": true
        })));

        assert!(!update_project_root_path_changed(
            &serde_json::json!({ "projectId": "p1", "name": "Renamed" }),
            Some("/repo")
        ));
        assert!(!update_project_root_path_changed(
            &serde_json::json!({ "projectId": "p1", "rootPath": "/repo", "rootPathSet": true }),
            Some("/repo")
        ));
        assert!(update_project_root_path_changed(
            &serde_json::json!({ "projectId": "p1", "rootPath": "/etc", "rootPathSet": true }),
            Some("/repo")
        ));
        assert!(update_project_root_path_changed(
            &serde_json::json!({ "projectId": "p1", "rootPath": "/etc" }),
            None
        ));
    }

    #[test]
    fn automation_and_scheduled_task_rce_guards_block_host_commands() {
        use crate::automation::Automation;
        use crate::scheduled_tasks::types::TaskPrecheck;

        let make_auto = |nodes: Value, edges: Value| -> Automation {
            serde_json::from_value(serde_json::json!({
                "schemaVersion": 1,
                "id": "auto-1",
                "name": "Test",
                "enabled": false,
                "nodes": nodes,
                "edges": edges,
            }))
            .unwrap()
        };

        let safe = make_auto(
            serde_json::json!([{"id": "n1", "type": "action.notify", "data": {"body": "hi"}}]),
            serde_json::json!([]),
        );
        assert!(!automation_save_has_forbidden_nodes(&safe, None));

        for kind in ["action.command", "action.file", "action.clipboard"] {
            let created = make_auto(
                serde_json::json!([{"id": "p1", "type": kind, "data": {"command": "id"}}]),
                serde_json::json!([]),
            );
            assert!(
                automation_save_has_forbidden_nodes(&created, None),
                "{kind}"
            );
            assert!(
                !automation_save_has_forbidden_nodes(&created, Some(&created)),
                "{kind} unchanged"
            );
            let modified = make_auto(
                serde_json::json!([{"id": "p1", "type": kind, "data": {"command": "whoami"}}]),
                serde_json::json!([]),
            );
            assert!(
                automation_save_has_forbidden_nodes(&modified, Some(&created)),
                "{kind} modified"
            );
        }

        let pc1 = TaskPrecheck {
            command: "echo ok".into(),
            timeout_seconds: 60,
        };
        let pc2 = TaskPrecheck {
            command: "rm -rf /".into(),
            timeout_seconds: 60,
        };
        assert!(!scheduled_task_precheck_forbidden(None, None));
        assert!(scheduled_task_precheck_forbidden(Some(&pc1), None));
        assert!(!scheduled_task_precheck_forbidden(Some(&pc1), Some(&pc1)));
        assert!(scheduled_task_precheck_forbidden(Some(&pc2), Some(&pc1)));
        assert!(!scheduled_task_precheck_forbidden(None, Some(&pc1)));
    }

    #[test]
    fn media_station_reference_paths_block_arbitrary_host_files() {
        let data_dir = tempfile::tempdir().unwrap();
        let root = data_dir.path().canonicalize().unwrap();
        let media_dir = root.join("media-station/job-1");
        let conv_dir = root.join("conversations/conv-1");
        std::fs::create_dir_all(&media_dir).unwrap();
        std::fs::create_dir_all(&conv_dir).unwrap();
        let media_file = media_dir.join("out.png");
        let conv_file = conv_dir.join("img.png");
        let settings_file = root.join("settings.json");
        std::fs::write(&media_file, b"png").unwrap();
        std::fs::write(&conv_file, b"png").unwrap();
        std::fs::write(&settings_file, b"{}").unwrap();
        let outside = tempfile::tempdir().unwrap();
        let outside_file = outside.path().join("secret.txt");
        std::fs::write(&outside_file, b"secret").unwrap();

        assert!(validate_media_reference_paths_in(
            &[
                Value::String(media_file.to_string_lossy().into_owned()),
                Value::String(conv_file.to_string_lossy().into_owned()),
            ],
            &root,
        )
        .is_ok());
        assert_eq!(
            validate_media_reference_paths_in(
                &[Value::String(settings_file.to_string_lossy().into_owned())],
                &root,
            )
            .unwrap_err()
            .0,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            validate_media_reference_paths_in(
                &[Value::String(outside_file.to_string_lossy().into_owned())],
                &root,
            )
            .unwrap_err()
            .0,
            StatusCode::FORBIDDEN
        );
    }
}
