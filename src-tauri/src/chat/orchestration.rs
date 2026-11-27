use serde::de::DeserializeOwned;
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tauri::{AppHandle, Emitter, Manager};

use crate::external_agents::{
    delegation::DelegatedAgent, overrides, registry, types::RuntimeAgentDef,
};
use crate::state::AppState;

use super::commands::catalog::create_chat_conversation_internal;
use super::commands::interaction::{request_tool_approval, withdraw_tool_confirm};
use super::orchestration_queue::{OrchestrationQueue, QueueStatus, QueuedMessage};
use super::repository::{repository, repository_error};
use super::storage::{load_conversation, resolve_conversation_project};
use super::types::{
    AgentPlanMode, AgentRuntimeConfig, AgentRuntimeKind, Conversation, ToolCallRecord,
    ToolCallStatus,
};

static CREATE_CHILD: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[derive(Clone, Copy)]
pub(crate) enum Tool {
    List,
    Read,
    Launch,
    Send,
    Interrupt,
    Queue,
    Delegate,
    TaskStatus,
    TaskCancel,
    Schedule,
}

pub(crate) const VOICE_OWNER: &str = "@voice-orchestration";

#[derive(Clone, Copy)]
pub(crate) enum Caller<'a> {
    Chat {
        source: &'a str,
        grant: Option<&'a str>,
    },
    Voice,
}

impl Caller<'_> {
    fn owner(&self) -> &str {
        match self {
            Self::Chat { source, .. } => source,
            Self::Voice => VOICE_OWNER,
        }
    }

    fn target(
        &self,
        app: &AppHandle,
        queue: &OrchestrationQueue,
        id: &str,
    ) -> Result<Conversation, String> {
        match self {
            Self::Chat { source, .. } => verify_target(app, queue, source, id),
            Self::Voice => {
                let target = load_conversation(app, id)?;
                check_voice_target(&target)?;
                Ok(target)
            }
        }
    }

    async fn enqueue(
        &self,
        app: &AppHandle,
        queue: &OrchestrationQueue,
        id: &str,
        text: &str,
        request_id: Option<&str>,
    ) -> Result<QueuedMessage, String> {
        let target = self.target(app, queue, id)?;
        match self {
            Self::Chat { source, .. } => queue.enqueue(app, source, id, text, request_id),
            Self::Voice => {
                queue
                    .enqueue_voice(app, id, text, request_id, target_scope_stamp(app, &target)?)
                    .await
            }
        }
    }
}

impl Tool {
    const ALL: [Self; 10] = [
        Self::List,
        Self::Read,
        Self::Launch,
        Self::Send,
        Self::Interrupt,
        Self::Queue,
        Self::Delegate,
        Self::TaskStatus,
        Self::TaskCancel,
        Self::Schedule,
    ];

    fn name(self) -> &'static str {
        match self {
            Self::List => "kivio_thread_list",
            Self::Read => "kivio_thread_read",
            Self::Launch => "kivio_thread_launch",
            Self::Send => "kivio_thread_send",
            Self::Interrupt => "kivio_thread_interrupt",
            Self::Queue => "kivio_thread_queue",
            Self::Delegate => "delegate_task",
            Self::TaskStatus => "task_status",
            Self::TaskCancel => "task_cancel",
            Self::Schedule => crate::scheduled_tasks::tools::TOOL_NAME,
        }
    }

    pub(crate) fn find(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|tool| tool.name() == name)
    }

    pub(crate) fn definitions(schedule_enabled: bool) -> impl Iterator<Item = Value> {
        Self::ALL
            .into_iter()
            .filter(move |tool| schedule_enabled || !matches!(tool, Self::Schedule))
            .map(Self::definition)
    }

    fn definition(self) -> Value {
        let string = || json!({"type":"string", "minLength":1});
        let page_size = || json!({"type":"integer","minimum":1,"maximum":20});
        let (description, mut properties, required) = match self {
            Self::List => ("List accessible threads, projects, or agents. The agents view shows the native mode and whether choosing it needs confirmation.", json!({"limit":page_size(),"offset":{"type":"integer","minimum":0},"view":{"type":"string","enum":["threads","projects","agents"]},"project_id":string()}), json!([])),
            Self::Read => ("Read recent user and assistant messages from an accessible thread.", json!({"thread_id":string(),"limit":page_size()}), json!([])),
            Self::Launch => ("Create a Kivio thread using an agent from the agents view. A conversation-bound caller inherits its workspace. Send the first message separately.", json!({"title":string()}), json!(["title"])),
            Self::Send => ("Queue a text message for an accessible destination thread. It runs after the destination becomes idle. Use task_status with the returned id to read its result.", json!({"thread_id":string(),"text":string(),"request_id":string()}), json!(["thread_id","text"])),
            Self::Interrupt => ("Stop the active reply in an accessible destination thread.", json!({"thread_id":string()}), json!(["thread_id"])),
            Self::Queue => ("List, read, edit, cancel, or reorder messages in a destination thread's send queue. Only queued messages can change. Reorder before before_id, or omit before_id to move to the end.", json!({"action":{"type":"string","enum":["list","read","edit","cancel","reorder"]},"thread_id":string(),"id":string(),"text":string(),"before_id":string(),"limit":page_size(),"offset":{"type":"integer","minimum":0}}), json!(["action"])),
            Self::Delegate => ("Create a thread and queue an independent task. Choose any available agent ID from the agents view of kivio_thread_list, or omit it to inherit the current runtime. Chat stays in the current workspace. Supply a self-contained task with no secrets. Use task_status with the returned id.", json!({"task":string(),"title":string(),"request_id":string()}), json!(["task"])),
            Self::TaskStatus => ("Get the state and result of an exact delegated task or queued message by its id.", json!({"task_id":string()}), json!(["task_id"])),
            Self::TaskCancel => ("Cancel a delegated task that is still queued. Use kivio_thread_interrupt to stop an active reply.", json!({"task_id":string()}), json!(["task_id"])),
            Self::Schedule => {
                let tool = crate::scheduled_tasks::tools::tool_definition();
                return json!({"name":tool.name,"description":tool.description,"inputSchema":tool.input_schema});
            }
        };
        if matches!(self, Self::Launch | Self::Delegate) {
            for key in ["project_id", "agent", "provider_id", "model"] {
                properties[key] = string();
            }
        }
        json!({
            "name":self.name(),"description":description,
            "inputSchema":{"type":"object","properties":properties,"required":required,"additionalProperties":false},
        })
    }

    pub(crate) async fn call(
        self,
        app: &AppHandle,
        caller: Caller<'_>,
        arguments: Value,
    ) -> Result<Value, String> {
        let queue = app
            .try_state::<OrchestrationQueue>()
            .ok_or("Orchestration is unavailable")?;
        let definition = self.definition();
        super::tools::schema::validate_arguments(&definition["inputSchema"], &arguments)?;
        let action = arguments.get("action").and_then(Value::as_str);
        let read_only = match self {
            Self::List | Self::Read | Self::TaskStatus => true,
            Self::Queue => matches!(action, Some("list" | "read")),
            Self::Schedule => action == Some("list"),
            _ => false,
        };
        if matches!(self, Self::Schedule) && !crate::scheduled_tasks::tools::mcp_enabled(app) {
            return Err("The schedule tool is disabled".into());
        }
        let mut confirmed_route = None;
        let source = if let Caller::Chat { source, grant } = caller {
            let thread = load_conversation(app, source)?;
            if super::voice_orchestrator::is_brain_conversation(&thread) {
                return Err("A chat credential cannot control the voice orchestrator".into());
            }
            if matches!(self, Self::Launch | Self::Delegate)
                && ["project_id", "provider_id", "model"]
                    .iter()
                    .any(|key| arguments.get(key).is_some())
            {
                return Err("Chat-created threads inherit the current workspace and cannot override the provider or model".into());
            }
            if !read_only {
                check_grant(app, &thread, grant)?;
                if matches!(self, Self::Schedule) {
                    if queue.owner(source).is_some() {
                        return Err("Managed child threads can only list scheduled tasks".into());
                    }
                    if crate::scheduled_tasks::service(app).is_scheduled_conversation_busy(source) {
                        return Err("A scheduled turn cannot modify scheduled tasks".into());
                    }
                }
                if matches!(self, Self::Launch | Self::Delegate) {
                    queue.check_delegation_depth(app, source)?;
                    if matches!(self, Self::Delegate) {
                        let args: Delegate = parse(arguments.clone())?;
                        if let Some(result) = existing_delegation(app, &queue, caller, &args)? {
                            return receipt(result);
                        }
                    }
                    if let Some(agent) = arguments
                        .get("agent")
                        .and_then(Value::as_str)
                        .or(thread.agent_runtime.external_agent_id.as_deref())
                    {
                        let ancestors = granting_callers(app, &queue, &thread)?;
                        let route = delegated_agent(&thread, agent, &ancestors)?;
                        if !external_agent_available(route.def, true).await {
                            return Err(format!("External CLI agent is unavailable: {agent}"));
                        }
                        if route.requires_confirmation {
                            let stamp = delegation_context(app, &thread, route)?;
                            let mut details = arguments.clone();
                            details["agent"] = json!(route.def.name);
                            details["sandbox"] = json!(route.sandbox);
                            details["sandbox_label"] = json!(route
                                .def
                                .sandbox_options
                                .iter()
                                .find(|(id, _)| Some(*id) == route.sandbox)
                                .map(|(_, label)| *label));
                            details["cwd"] =
                                json!(crate::external_agents::workspace::resolve_loaded_cwd(
                                    app, &thread
                                )?);
                            approve(
                                app,
                                source,
                                super::interaction_state::DELEGATED_RUNTIME_APPROVAL,
                                &details,
                            )
                            .await?;
                            confirmed_route = Some(stamp);
                        }
                    }
                }
                if confirmed_route.is_none() {
                    approve(app, source, self.name(), &arguments).await?;
                }
                check_grant(app, &load_conversation(app, source)?, grant)?;
            }
            Some(thread)
        } else {
            None
        };
        let owner = caller.owner();
        match self {
            Self::List => {
                let args: ThreadList = parse(arguments)?;
                let limit = args.page.limit()?;
                if let Some(source) = source {
                    if args.view == ThreadListView::Agents && args.project_id.is_none() {
                        let agents = match caller {
                            Caller::Chat { grant, .. }
                                if check_grant(app, &source, grant).is_ok()
                                    && queue.check_delegation_depth(app, &source.id).is_ok() =>
                            {
                                available_agents(
                                    Some(&source),
                                    &granting_callers(app, &queue, &source)?,
                                )
                                .await
                            }
                            _ => Vec::new(),
                        };
                        return Ok(json!({"agents":agents}));
                    }
                    if args.view != ThreadListView::Threads || args.project_id.is_some() {
                        return Err("Chat can only list threads in its orchestration scope".into());
                    }
                    let mut ids = vec![source.id.clone()];
                    ids.extend(queue.children(&source.id).into_iter().rev());
                    let page = ids.iter().skip(args.page.offset).take(limit);
                    let next_offset = args.page.offset.saturating_add(limit);
                    let threads: Vec<_> = page
                        .filter_map(|id| accessible_thread(app, &queue, &source, id).ok())
                        .map(|thread| thread_info(app, &thread))
                        .collect();
                    return Ok(
                        json!({"threads":threads, "next_offset": (next_offset < ids.len()).then_some(next_offset)}),
                    );
                }
                use super::voice_orchestrator as voice;
                match args.view {
                    ThreadListView::Threads => {
                        voice::list_threads(app, args.page.offset, limit, args.project_id).await
                    }
                    ThreadListView::Projects => Ok(json!({"projects": voice::list_projects(app)?})),
                    ThreadListView::Agents => {
                        Ok(json!({"agents": available_agents(None, &[]).await}))
                    }
                }
            }
            Self::Read => {
                let args: Read = parse(arguments)?;
                let thread = match source {
                    Some(source) => {
                        let id = args.thread_id.as_deref().unwrap_or(&source.id);
                        accessible_thread(app, &queue, &source, id)?
                    }
                    None => caller.target(
                        app,
                        &queue,
                        args.thread_id
                            .as_deref()
                            .ok_or("thread_id is required for voice")?,
                    )?,
                };
                let limit = bounded_limit(args.limit)?;
                let mut messages: Vec<_> = thread.messages.iter().rev()
                    .filter(|item| matches!(item.role.as_str(), "user" | "assistant"))
                    .take(limit)
                    .map(|item| json!({"id":item.id,"role":item.role,"text":item.content.chars().take(2_000).collect::<String>()}))
                    .collect();
                messages.reverse();
                Ok(json!({"thread":thread_info(app,&thread),"messages":messages}))
            }
            Self::Launch => {
                let args: Launch = parse(arguments)?;
                let _creation = CREATE_CHILD.lock().await;
                let id = launch(
                    app,
                    &queue,
                    caller,
                    &args.title,
                    args.route,
                    confirmed_route.as_deref(),
                )
                .await?;
                Ok(json!({"thread_id":id}))
            }
            Self::Send => {
                let args: Send = parse(arguments)?;
                let request = args.request_id.as_deref().map(|id| format!("send:{id}"));
                receipt(
                    caller
                        .enqueue(app, &queue, &args.thread_id, &args.text, request.as_deref())
                        .await?,
                )
            }
            Self::Interrupt => {
                let args: Interrupt = parse(arguments)?;
                caller.target(app, &queue, &args.thread_id)?;
                let outcome =
                    super::commands::interaction::cancel_stream(app, &args.thread_id).await?;
                Ok(json!({"thread_id":args.thread_id,"interrupted":true,"warning":outcome.warning}))
            }
            Self::Delegate => {
                let args: Delegate = parse(arguments)?;
                let request = args
                    .request_id
                    .as_deref()
                    .map(|id| format!("delegate:{id}"));
                OrchestrationQueue::validate_submission(&args.task, request.as_deref())?;
                let _creation = CREATE_CHILD.lock().await;
                if let Some(existing) = existing_delegation(app, &queue, caller, &args)? {
                    return receipt(existing);
                }
                let id = launch(
                    app,
                    &queue,
                    caller,
                    args.title.as_deref().unwrap_or("Delegated task"),
                    args.route,
                    confirmed_route.as_deref(),
                )
                .await?;
                receipt(
                    caller
                        .enqueue(app, &queue, &id, &args.task, request.as_deref())
                        .await?,
                )
            }
            Self::TaskStatus | Self::TaskCancel => {
                let args: Task = parse(arguments)?;
                let mut entry = queue.get(owner, &args.task_id)?;
                if caller.target(app, &queue, &entry.thread_id).is_err() {
                    entry.response = None;
                }
                receipt(if matches!(self, Self::TaskCancel) {
                    queue.cancel(owner, &args.task_id)?
                } else {
                    entry
                })
            }
            Self::Queue => queue_action(app, &queue, caller, parse(arguments)?),
            Self::Schedule => {
                let source = source.ok_or("Scheduled tasks require a conversation-bound caller")?;
                let restricted = is_read_only(&source);
                crate::scheduled_tasks::tools::call_mcp(app, &source.id, restricted, arguments)
            }
        }
    }
}

#[derive(Deserialize)]
struct Page {
    limit: Option<usize>,
    #[serde(default)]
    offset: usize,
}

impl Page {
    fn limit(&self) -> Result<usize, String> {
        bounded_limit(self.limit)
    }
}

#[derive(Deserialize)]
struct ThreadList {
    #[serde(flatten)]
    page: Page,
    #[serde(default)]
    view: ThreadListView,
    project_id: Option<String>,
}

#[derive(Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum ThreadListView {
    #[default]
    Threads,
    Projects,
    Agents,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Read {
    thread_id: Option<String>,
    limit: Option<usize>,
}

#[derive(Deserialize)]
struct Launch {
    title: String,
    #[serde(flatten)]
    route: LaunchRoute,
}

#[derive(Deserialize)]
pub(super) struct LaunchRoute {
    pub(super) project_id: Option<String>,
    pub(super) agent: Option<String>,
    pub(super) provider_id: Option<String>,
    pub(super) model: Option<String>,
}

#[derive(Deserialize)]
struct Interrupt {
    thread_id: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Send {
    thread_id: String,
    text: String,
    request_id: Option<String>,
}

#[derive(Deserialize)]
struct Delegate {
    task: String,
    title: Option<String>,
    request_id: Option<String>,
    #[serde(flatten)]
    route: LaunchRoute,
}

fn existing_delegation(
    app: &AppHandle,
    queue: &OrchestrationQueue,
    caller: Caller<'_>,
    args: &Delegate,
) -> Result<Option<QueuedMessage>, String> {
    let Some(entry) = args
        .request_id
        .as_deref()
        .and_then(|id| queue.lookup_request(caller.owner(), &format!("delegate:{id}")))
    else {
        return Ok(None);
    };
    let target = caller.target(app, queue, &entry.thread_id)?;
    let agent = target
        .agent_runtime
        .external_agent_id
        .as_deref()
        .unwrap_or("kivio");
    if !entry.matches_original_text(&args.task)
        || args
            .route
            .agent
            .as_deref()
            .is_some_and(|requested| requested.trim() != agent)
    {
        return Err("request_id was already used for a different task or agent".into());
    }
    Ok(Some(entry))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Task {
    task_id: String,
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
enum QueueAction {
    List {
        thread_id: String,
        limit: Option<usize>,
        #[serde(default)]
        offset: usize,
    },
    Read {
        id: String,
    },
    Edit {
        id: String,
        text: String,
    },
    Cancel {
        id: String,
    },
    Reorder {
        id: String,
        before_id: Option<String>,
    },
}

fn parse<T: DeserializeOwned>(value: Value) -> Result<T, String> {
    serde_json::from_value(value).map_err(|error| format!("Invalid arguments: {error}"))
}

fn bounded_limit(limit: Option<usize>) -> Result<usize, String> {
    let limit = limit.unwrap_or(8);
    if !(1..=20).contains(&limit) {
        return Err("limit must be between 1 and 20".into());
    }
    Ok(limit)
}

fn thread_info(app: &AppHandle, thread: &Conversation) -> Value {
    json!({
        "id":thread.id,"title":thread.title,"project_id":thread.project_id,
        "running":app.state::<AppState>().chat_runtime().has_active_reply(&thread.id),
        "runtime":thread.agent_runtime.external_agent_id.as_deref().unwrap_or("kivio"),
    })
}

fn receipt(entry: QueuedMessage) -> Result<Value, String> {
    Ok(
        json!({"id":entry.id,"thread_id":entry.thread_id,"status":entry.status,"response":entry.response,"response_truncated":entry.response_truncated,"error":entry.error}),
    )
}

fn queue_action(
    app: &AppHandle,
    queue: &OrchestrationQueue,
    caller: Caller<'_>,
    action: QueueAction,
) -> Result<Value, String> {
    let source = caller.owner();
    let id = match &action {
        QueueAction::List {
            thread_id,
            limit,
            offset,
        } => {
            caller.target(app, queue, thread_id)?;
            let limit = bounded_limit(*limit)?;
            let items: Vec<_> = queue
                .list(source, thread_id)?
                .into_iter()
                .filter(|item| item.status == QueueStatus::Queued)
                .collect();
            let total = items.len();
            let messages: Vec<_> = items.into_iter().skip(*offset).take(limit).map(|item| {
                json!({"id": item.id, "status":item.status, "preview":item.text.chars().take(200).collect::<String>()})
            }).collect();
            let next = offset.saturating_add(messages.len());
            return Ok(json!({"messages":messages,"next_offset":(next < total).then_some(next)}));
        }
        QueueAction::Read { id }
        | QueueAction::Edit { id, .. }
        | QueueAction::Cancel { id }
        | QueueAction::Reorder { id, .. } => id,
    };
    let entry = queue.get(source, id)?;
    caller.target(app, queue, &entry.thread_id)?;
    match action {
        QueueAction::List { .. } => unreachable!(),
        QueueAction::Read { .. } => Ok(
            json!({"id":entry.id,"thread_id":entry.thread_id,"text":entry.text,"status":entry.status}),
        ),
        QueueAction::Edit { id, text } => receipt(queue.edit(source, &id, &text)?),
        QueueAction::Cancel { id } => receipt(queue.cancel(source, &id)?),
        QueueAction::Reorder { id, before_id } => {
            receipt(queue.reorder(source, &id, before_id.as_deref())?)
        }
    }
}

fn is_read_only(thread: &Conversation) -> bool {
    thread.agent_plan_state.mode == AgentPlanMode::Plan
        || thread.agent_runtime.is_chat()
        || matches!(
            thread.agent_runtime.external_sandbox.as_deref(),
            Some("plan" | "read-only" | "readonly" | "read_only")
        )
}

fn scope_key(app: &AppHandle, thread: &Conversation) -> Result<String, String> {
    let project = resolve_conversation_project(app, thread)?.map(|project| project.id);
    let cwd = thread
        .agent_runtime
        .is_external()
        .then(|| {
            let path = crate::external_agents::workspace::resolve_loaded_cwd(app, thread)?;
            Ok::<_, String>(
                path.canonicalize()
                    .unwrap_or(path)
                    .to_string_lossy()
                    .into_owned(),
            )
        })
        .transpose()?;
    let scope = json!({
        "project":project,"set":thread.set_id,"worktree":thread.worktree,"cwd":cwd,
        "runtime":thread.agent_runtime.kind,"agent":thread.agent_runtime.external_agent_id,
        "sandbox":thread.agent_runtime.external_sandbox,"preset":thread.agent_runtime.external_agent_preset,
    });
    Ok(format!("{:x}", Sha256::digest(scope.to_string())))
}

pub(crate) fn credential_grant(app: &AppHandle, id: &str) -> Option<String> {
    let thread = load_conversation(app, id).ok()?;
    if is_read_only(&thread) || thread.archived {
        return None;
    }
    scope_key(app, &thread).ok()
}

fn check_grant(app: &AppHandle, thread: &Conversation, grant: Option<&str>) -> Result<(), String> {
    if is_read_only(thread) || thread.archived || grant.is_none() {
        return Err("The current thread is read-only".into());
    }
    if Some(scope_key(app, thread)?.as_str()) != grant {
        return Err("The thread's orchestration scope changed. Reopen the CLI session".into());
    }
    check_ancestor_grants(app, &app.state::<OrchestrationQueue>(), thread)
}

fn check_ancestor_grants(
    app: &AppHandle,
    queue: &OrchestrationQueue,
    caller: &Conversation,
) -> Result<(), String> {
    let mut child = std::borrow::Cow::Borrowed(caller);
    for (owner, scope, target_scope) in queue.ancestor_grants(&caller.id)? {
        let parent = load_conversation(app, &owner)?;
        let disabled = [&parent, child.as_ref()].iter().any(|thread| {
            thread
                .agent_runtime
                .external_agent_id
                .as_deref()
                .is_some_and(crate::external_agents::overrides::is_disabled)
        });
        if disabled
            || is_read_only(&parent)
            || is_read_only(&child)
            || scope != scope_key(app, &parent)?
        {
            return Err("An ancestor's orchestration scope changed".into());
        }
        verify_workspace(app, &parent, &child, target_scope.as_deref())?;
        child = std::borrow::Cow::Owned(parent);
    }
    Ok(())
}

fn check_scope(
    app: &AppHandle,
    queue: &OrchestrationQueue,
    caller: &Conversation,
    thread: &str,
) -> Result<(), String> {
    if queue.owner(thread).as_deref() != Some(caller.id.as_str()) {
        return Err("Thread is outside the current orchestration scope".into());
    }
    if queue.scope(thread).as_deref() != Some(scope_key(app, caller)?.as_str()) {
        return Err("The thread's orchestration scope changed".into());
    }
    Ok(())
}

fn accessible_thread(
    app: &AppHandle,
    queue: &OrchestrationQueue,
    source: &Conversation,
    thread: &str,
) -> Result<Conversation, String> {
    if thread == source.id {
        return Ok(source.clone());
    }
    verify_target(app, queue, &source.id, thread)
}

fn verify_target(
    app: &AppHandle,
    queue: &OrchestrationQueue,
    source: &str,
    thread: &str,
) -> Result<Conversation, String> {
    let caller = load_conversation(app, source)?;
    check_scope(app, queue, &caller, thread)?;
    check_ancestor_grants(app, queue, &caller)?;
    let target = load_conversation(app, thread)?;
    verify_workspace(app, &caller, &target, queue.target_scope(thread).as_deref())?;
    Ok(target)
}

fn verify_workspace(
    app: &AppHandle,
    caller: &Conversation,
    target: &Conversation,
    target_scope: Option<&str>,
) -> Result<(), String> {
    let caller_project = resolve_conversation_project(app, caller)?.map(|project| project.id);
    let target_project = resolve_conversation_project(app, target)?.map(|project| project.id);
    if caller.archived
        || target.archived
        || caller_project != target_project
        || caller.set_id != target.set_id
        || (caller_project.is_none() && caller.folder != target.folder)
        || caller.worktree != target.worktree
        || !target.additional_directories.is_empty()
        || super::voice_orchestrator::is_brain_conversation(target)
    {
        return Err("The child thread's workspace or runtime has changed".into());
    }
    if let Some(expected) = target_scope {
        let agent = target
            .agent_runtime
            .external_agent_id
            .as_deref()
            .unwrap_or_default();
        let route = delegated_agent(caller, agent, &[])?;
        let confirmed = expected.starts_with("confirmed:");
        if target.agent_runtime.external_sandbox.as_deref() != route.sandbox
            || overrides::is_disabled(agent)
            || (!confirmed && (route.inherit || route.requires_confirmation))
            || child_delegation_stamp(app, caller, target, route, confirmed)? != expected
        {
            return Err("The child thread's delegated runtime scope changed".into());
        }
    } else if target.agent_runtime.kind != caller.agent_runtime.kind
        || target.agent_runtime.external_agent_id != caller.agent_runtime.external_agent_id
        || target.agent_runtime.external_agent_preset != caller.agent_runtime.external_agent_preset
        || target.agent_runtime.external_sandbox != caller.agent_runtime.external_sandbox
    {
        return Err("The child thread's runtime has changed".into());
    }
    if caller.agent_runtime.is_external() {
        let caller_cwd = crate::external_agents::workspace::resolve_loaded_cwd(app, caller)?;
        let target_cwd = crate::external_agents::workspace::resolve_loaded_cwd(app, target)?;
        if !crate::external_agents::import::paths_match(
            &caller_cwd.to_string_lossy(),
            &target_cwd.to_string_lossy(),
        ) {
            return Err("The child thread's working directory has changed".into());
        }
    }
    Ok(())
}

fn check_voice_target(target: &Conversation) -> Result<(), String> {
    if target.archived || super::voice_orchestrator::is_brain_conversation(target) {
        return Err("The thread cannot be controlled from voice".into());
    }
    Ok(())
}

fn target_scope_stamp(app: &AppHandle, target: &Conversation) -> Result<String, String> {
    let stamp = json!({
        "workspace": scope_key(app, target)?,
        "project_root": resolve_conversation_project(app, target)?.and_then(|project| project.root_path),
        "directories": target.additional_directories,
        "mode": target.agent_plan_state.mode,
    });
    Ok(format!("{:x}", Sha256::digest(stamp.to_string())))
}

pub(super) fn authorize_delivery_target(
    app: &AppHandle,
    owner: &str,
    registration_scope: &str,
    target_scope: Option<&str>,
    expected_voice_scope: Option<&str>,
    target: &Conversation,
) -> Result<(), String> {
    if let Some(expected) = expected_voice_scope {
        check_voice_target(target)?;
        if target_scope_stamp(app, target)? != expected {
            return Err("The destination thread's orchestration scope changed".into());
        }
        return Ok(());
    }
    let caller = load_conversation(app, owner)?;
    check_ancestor_grants(app, &app.state::<OrchestrationQueue>(), &caller)?;
    if registration_scope != scope_key(app, &caller)? {
        return Err("The thread's orchestration scope changed".into());
    }
    verify_workspace(app, &caller, target, target_scope)?;
    if is_read_only(&caller) || is_read_only(target) {
        return Err("The sender or target thread is read-only".into());
    }
    Ok(())
}

fn granting_callers(
    app: &AppHandle,
    queue: &OrchestrationQueue,
    parent: &Conversation,
) -> Result<Vec<AgentRuntimeConfig>, String> {
    queue
        .ancestor_grants(&parent.id)?
        .into_iter()
        .filter(|(_, _, stamp)| {
            stamp
                .as_deref()
                .is_some_and(|stamp| stamp.starts_with("confirmed:"))
        })
        .map(|(owner, _, _)| load_conversation(app, &owner).map(|ancestor| ancestor.agent_runtime))
        .collect()
}

fn delegated_agent<'a>(
    parent: &'a Conversation,
    agent: &str,
    granting_callers: &[AgentRuntimeConfig],
) -> Result<DelegatedAgent<'a>, String> {
    let target = registry::get_agent_def(agent.trim()).ok_or("Unknown external CLI agent")?;
    let source = parent
        .agent_runtime
        .external_agent_id
        .as_deref()
        .filter(|_| parent.agent_runtime.is_external())
        .and_then(registry::get_agent_def)
        .ok_or("An external CLI agent is required for a cross-runtime delegation")?;
    let mut route = source.delegate_to(parent.agent_runtime.external_sandbox.as_deref(), target);
    // Consent is for one child. A later child must also fit the callers whose limits were widened.
    for caller in granting_callers {
        let def = caller
            .external_agent_id
            .as_deref()
            .and_then(registry::get_agent_def)
            .ok_or("Missing ancestor CLI agent")?;
        let preset = if route.inherit {
            parent.agent_runtime.external_agent_preset.as_deref()
        } else {
            None
        };
        let same_authority = def.id == target.id
            && caller.external_sandbox.as_deref() == route.sandbox
            && caller.external_agent_preset.as_deref() == preset;
        if !same_authority && !def.permits_target(caller.external_sandbox.as_deref(), route) {
            route.requires_confirmation = true;
        }
    }
    Ok(route)
}

pub(super) async fn external_agent_available(def: &RuntimeAgentDef, local_only: bool) -> bool {
    !overrides::is_disabled(def.id)
        && crate::external_agents::spawn::resolve_binary(def)
            .await
            .is_some_and(|path| !local_only || !crate::external_agents::wsl::is_wsl_target(path))
}

async fn available_agents(
    parent: Option<&Conversation>,
    granting_callers: &[AgentRuntimeConfig],
) -> Vec<Value> {
    let mut agents = Vec::new();
    if parent.is_none() {
        agents.push(json!({"id":"kivio","name":"Kivio Agent"}));
    }
    let detected = futures::future::join_all(registry::AGENT_DEFS.iter().map(|def| async move {
        let route = match parent {
            Some(parent) => Some(delegated_agent(parent, def.id, granting_callers).ok()?),
            None => None,
        };
        if !external_agent_available(def, parent.is_some()).await {
            return None;
        }
        let mode = match route {
            Some(route) => route.sandbox,
            None => parent.and_then(|p| p.agent_runtime.external_sandbox.as_deref()),
        };
        Some(json!({"id":def.id,"name":def.name,"sandbox":mode,
            "requires_confirmation":route.is_some_and(|route| route.requires_confirmation)}))
    }))
    .await;
    agents.extend(detected.into_iter().flatten());
    agents
}

// Bind a wider native mode to the caller, the workspace and both CLI configurations.
fn delegation_context(
    app: &AppHandle,
    caller: &Conversation,
    route: DelegatedAgent,
) -> Result<String, String> {
    let source = caller
        .agent_runtime
        .external_agent_id
        .as_deref()
        .ok_or("Missing calling CLI")?;
    let runtime_config = |id| {
        let mut config = overrides::agent_config(id).unwrap_or_default();
        config.custom_models.clear();
        for provider in &mut config.providers {
            provider.remark.clear();
            provider.model_metadata_json.clear();
        }
        config
    };
    let context = (
        scope_key(app, caller)?,
        source,
        runtime_config(source),
        route.def.id,
        route.sandbox,
        runtime_config(route.def.id),
    );
    Ok(format!(
        "{:x}",
        Sha256::digest(serde_json::to_vec(&context).map_err(|e| e.to_string())?)
    ))
}

fn child_delegation_stamp(
    app: &AppHandle,
    caller: &Conversation,
    target: &Conversation,
    route: DelegatedAgent<'_>,
    confirmed: bool,
) -> Result<String, String> {
    let scope = target_scope_stamp(app, target)?;
    if confirmed {
        return Ok(format!(
            "confirmed:{}:{scope}",
            delegation_context(app, caller, route)?
        ));
    }
    Ok(scope)
}

async fn launch(
    app: &AppHandle,
    queue: &OrchestrationQueue,
    caller: Caller<'_>,
    title: &str,
    route: LaunchRoute,
    confirmed_route: Option<&str>,
) -> Result<String, String> {
    let title = title.trim();
    if title.is_empty() || title.chars().count() > 200 {
        return Err("title must contain 1 to 200 characters".into());
    }
    let Caller::Chat { source, grant } = caller else {
        return super::voice_orchestrator::create_thread(app, title, route).await;
    };
    queue.check_delegation_depth(app, source)?;
    queue.reclaim_thread_capacity(app, source).await?;
    let parent = load_conversation(app, source)?;
    check_grant(app, &parent, grant)?;
    let scope = scope_key(app, &parent)?;
    let selected = route
        .agent
        .as_deref()
        .or(parent.agent_runtime.external_agent_id.as_deref())
        .map(|id| delegated_agent(&parent, id, &granting_callers(app, queue, &parent)?))
        .transpose()?;
    let runtime = if let Some(route) = selected {
        if !external_agent_available(route.def, true).await {
            return Err(format!(
                "External CLI agent is unavailable: {}",
                route.def.id
            ));
        }
        if route.requires_confirmation
            && confirmed_route != Some(delegation_context(app, &parent, route)?.as_str())
        {
            return Err("The scope of the delegated runtime approval changed".into());
        }
        if route.inherit {
            parent.agent_runtime.clone()
        } else {
            AgentRuntimeConfig {
                kind: AgentRuntimeKind::External,
                external_agent_id: Some(route.def.id.into()),
                external_sandbox: route.sandbox.map(str::to_owned),
                ..Default::default()
            }
        }
    } else {
        parent.agent_runtime.clone()
    };
    let cwd = parent
        .agent_runtime
        .is_external()
        .then(|| {
            crate::external_agents::workspace::resolve_loaded_cwd(app, &parent)
                .map(|path| path.to_string_lossy().into_owned())
        })
        .transpose()?;
    let project = resolve_conversation_project(app, &parent)?;
    let state = app.state::<AppState>();
    let thread = create_chat_conversation_internal(
        app,
        state.inner(),
        Some(parent.provider_id.clone()),
        Some(parent.model.clone()),
        parent.folder.clone(),
        project.map(|project| project.id),
        parent.set_id.clone(),
        None,
        false,
    )
    .await?;
    let child = repository(app)
        .mutate(app, &thread.id, |child| {
            child.title = title.into();
            child.agent_runtime = runtime;
            child.external_cwd = cwd;
            child.worktree = parent.worktree.clone();
            Ok(())
        })
        .await
        .map_err(repository_error)?;
    let target_scope = selected
        .filter(|route| !route.inherit || route.requires_confirmation)
        .map(|route| {
            let scope = target_scope_stamp(app, &child)?;
            Ok::<_, String>(
                match confirmed_route.filter(|_| route.requires_confirmation) {
                    Some(grant) => format!("confirmed:{grant}:{scope}"),
                    None => scope,
                },
            )
        })
        .transpose()?;
    verify_workspace(app, &parent, &child, target_scope.as_deref())?;
    queue.register_scoped_thread(source, &thread.id, &scope, target_scope)?;
    let _ = app.emit("chat-conversations-changed", ());
    Ok(thread.id)
}

struct Approval<'a> {
    app: &'a AppHandle,
    id: String,
}

impl Drop for Approval<'_> {
    fn drop(&mut self) {
        if self
            .app
            .state::<AppState>()
            .chat_interactions()
            .cancel_tool_approval(&self.id)
        {
            withdraw_tool_confirm(self.app, &self.id);
        }
    }
}

async fn approve(
    app: &AppHandle,
    thread: &str,
    tool: &str,
    arguments: &Value,
) -> Result<(), String> {
    let state = app.state::<AppState>();
    if tool != super::interaction_state::DELEGATED_RUNTIME_APPROVAL
        && state.settings_read().chat_tools.approval_policy == "auto"
    {
        return Ok(());
    }
    let run = state
        .chat_protocol()
        .single_running_id(thread)
        .ok_or("No active turn can display a tool approval")?;
    let generations = state.chat_runtime().active_generation_ids(thread);
    let [generation] = generations.as_slice() else {
        return Err("No unique active turn for tool approval".into());
    };
    let approval = Approval {
        app,
        id: uuid::Uuid::new_v4().to_string(),
    };
    let record: ToolCallRecord = parse(json!({
        "id":approval.id,"name":tool,"source":"mcp","server_id":crate::app_mcp::SERVER_NAME,
        "arguments":arguments.to_string(),"status":ToolCallStatus::Running,"sensitive":true,
    }))?;
    if !request_tool_approval(
        app,
        &state,
        thread,
        &run,
        *generation,
        &record,
        &approval.id,
    )
    .await
        || !state
            .chat_runtime()
            .is_generation_active(thread, *generation)
    {
        return Err("The user did not approve the orchestration tool".into());
    }
    Ok(())
}
