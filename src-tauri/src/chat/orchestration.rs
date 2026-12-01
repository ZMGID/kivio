use std::collections::HashSet;

use serde::de::DeserializeOwned;
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tauri::{AppHandle, Emitter, Manager};

use crate::external_agents::{
    delegation::DelegatedAgent, overrides, registry, spawn::external_agent_available,
};
use crate::state::AppState;

use super::commands::catalog::{create_chat_conversation_configured, ConversationLaunch};
use super::commands::interaction::{request_scoped_tool_approval, withdraw_tool_confirm};
use super::orchestration_queue::{
    ChildTask, DelegationDispatch, OrchestrationQueue, QueueStatus, QueuedMessage,
};
use super::repository::{repository, repository_error};
use super::storage::{load_conversation, resolve_conversation_project};
use super::types::{
    AgentPlanMode, AgentRuntimeConfig, AgentRuntimeKind, Conversation, ToolCallRecord,
    ToolCallStatus,
};

static CREATE_CHILD: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
pub(crate) mod inputs;
pub(super) mod threads;
pub(crate) mod workspace;
use inputs::DeliveryInputs;

#[derive(Clone, Copy)]
pub(crate) enum Tool {
    Capabilities,
    CreateThreads,
    List,
    Read,
    Search,
    Update,
    Organize,
    Configure,
    Transfer,
    Wait,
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
pub(super) const WORKSPACE_EVENT_OWNER: &str = "@workspace-event";

pub(crate) async fn enqueue_workspace_event(
    app: &AppHandle,
    conversation_id: &str,
    grant: &str,
    text: &str,
    request_id: &str,
) -> Result<(), String> {
    workspace_source(app, conversation_id, Some(grant), true)?;
    let queue = app.state::<OrchestrationQueue>();
    if !queue.contains_thread(conversation_id) {
        queue.reclaim_thread_capacity(app, VOICE_OWNER).await?;
    }
    let request = format!(
        "event:{:x}",
        Sha256::digest(
            serde_json::to_vec(&[conversation_id, request_id]).map_err(|e| e.to_string())?
        )
    );
    queue.save_with_inputs(
        WORKSPACE_EVENT_OWNER,
        conversation_id,
        text,
        Some(&request),
        Some(grant.to_owned()),
        QueueStatus::Queued,
        false,
        None,
        None,
        Default::default(),
    )?;
    queue.start_worker(app, conversation_id);
    Ok(())
}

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
        mode: threads::SendMode,
        delegation_options: Option<String>,
        wake: bool,
        inputs: DeliveryInputs,
    ) -> Result<QueuedMessage, String> {
        let target = self.target(app, queue, id)?;
        let (voice_scope, wake_grant) = match self {
            Self::Chat { grant, .. } => (None, if wake { grant.map(str::to_owned) } else { None }),
            Self::Voice => {
                if !queue.contains_thread(id) {
                    queue.reclaim_thread_capacity(app, VOICE_OWNER).await?;
                }
                (Some(target_scope_stamp(app, &target)?), None)
            }
        };
        let status = if mode == threads::SendMode::Queue {
            QueueStatus::Queued
        } else {
            QueueStatus::Steering
        };
        if mode != threads::SendMode::Queue && !inputs.empty() {
            return Err("Attachments and structured output require queued delivery".into());
        }
        let (entry, created) = queue.save_with_inputs(
            self.owner(),
            id,
            text,
            request_id,
            voice_scope,
            status,
            delegation_options.is_some(),
            wake_grant,
            delegation_options,
            inputs,
        )?;
        if created && mode != threads::SendMode::Queue {
            return threads::send_now(app, entry, mode, false).await;
        }
        queue.start_worker(app, id);
        Ok(entry)
    }
}

impl Tool {
    const ALL: [Self; 18] = [
        Self::Capabilities,
        Self::CreateThreads,
        Self::List,
        Self::Read,
        Self::Search,
        Self::Update,
        Self::Organize,
        Self::Configure,
        Self::Transfer,
        Self::Wait,
        Self::Launch,
        Self::Send,
        Self::Interrupt,
        Self::Queue,
        Self::Delegate,
        Self::TaskStatus,
        Self::TaskCancel,
        Self::Schedule,
    ];

    pub(crate) const fn name(self) -> &'static str {
        match self {
            Self::Capabilities => "orchestrator_capabilities",
            Self::CreateThreads => "create_threads",
            Self::List => "kivio_thread_list",
            Self::Read => "kivio_thread_read",
            Self::Search => "kivio_thread_search",
            Self::Update => "kivio_thread_update",
            Self::Organize => "kivio_thread_organize",
            Self::Configure => "kivio_thread_configure",
            Self::Transfer => "kivio_thread_transfer",
            Self::Wait => "kivio_thread_wait",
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
        Self::definitions_for_scope(schedule_enabled, true)
    }

    pub(crate) fn definitions_for_scope(
        schedule_enabled: bool,
        writable: bool,
    ) -> impl Iterator<Item = Value> {
        Self::ALL
            .into_iter()
            .filter(move |tool| schedule_enabled || !matches!(tool, Self::Schedule))
            .filter(move |tool| {
                writable
                    || !matches!(
                        tool,
                        Self::Launch
                            | Self::Delegate
                            | Self::CreateThreads
                            | Self::Update
                            | Self::Organize
                            | Self::Send
                            | Self::Interrupt
                            | Self::TaskCancel
                    )
            })
            .map(Self::definition)
    }

    pub(crate) fn definition(self) -> Value {
        let string = || json!({"type":"string", "minLength":1});
        let page_size = || json!({"type":"integer","minimum":1,"maximum":20});
        let (description, mut properties, required) = match self {
            Self::Capabilities => ("List available local agents, configured models, per-model reasoning options, inherited runtime config, delegation depth and the current credential scope. Use search to filter agents and models.", json!({"search":string()}),json!([])),
            Self::CreateThreads => ("Create up to 20 threads. Each item takes a title, optional agent, model, reasoning and optional prompt. A prompt starts a queued turn. Keep request_id to resume the same batch and recover each result.",json!({"threads":{"type":"array","minItems":1,"maxItems":20,"items":{"type":"object","properties":{"title":string(),"prompt":string(),"agent":string(),"provider_id":string(),"model":string(),"reasoning":string(),"project_id":string(),"workspace_strategy":workspace::strategy_schema()},"additionalProperties":false}},"request_id":string()}),json!(["threads"])),
            Self::List => ("List accessible threads, projects, or agents. The agents view shows the native mode and whether choosing it needs confirmation.", json!({"limit":page_size(),"offset":{"type":"integer","minimum":0},"view":{"type":"string","enum":["threads","projects","agents"]},"project_id":string()}), json!([])),
            Self::Read => ("Read thread messages in chronological order. Page backwards using before_id, or forwards using after_id (empty string starts at the beginning). Activity includes tool outcomes, public question answers and attachment metadata. Read more tools for an item using item_id and tool_offset=next_tool_offset. For longer text, supply item_id and text_offset in characters.", json!({"thread_id":string(),"limit":page_size(),"before_id":string(),"after_id":{"type":"string"},"item_id":string(),"text_offset":{"type":"integer","minimum":0},"tool_offset":{"type":"integer","minimum":0},"view":{"enum":["messages","activity"]}}), json!([])),
            Self::Search => ("Find accessible threads by title or message text. Continue using next_offset.", json!({"query":{"type":"string","minLength":1,"maxLength":256},"limit":page_size(),"offset":{"type":"integer","minimum":0}}), json!(["query"])),
            Self::Update => ("Rename a thread or regenerate its title from the first turn.", json!({"thread_id":string(),"action":{"enum":["rename","regenerate_title"]},"title":{"type":"string","minLength":1,"maxLength":200}}), json!(["action"])),
            Self::Organize => ("Pin, archive, snooze, settle, or mark a thread unread. snooze needs an RFC 3339 snoozed_until. Settling a running thread takes effect only when its turn succeeds with no queued work.", json!({"thread_id":string(),"action":{"enum":["pin","unpin","archive","unarchive","snooze","unsnooze","settle","unsettle","mark_unread","mark_read"]},"snoozed_until":string()}), json!(["action"])),
            Self::Configure => ("Read the thread's current provider, model, reasoning level, and permission mode. Set model or reasoning (or \"default\" to clear reasoning override) with the same runtime. For a built-in thread, provider_id may select a configured provider.", json!({"thread_id":string(),"model":string(),"provider_id":string(),"reasoning":string()}), json!([])),
            Self::Transfer => ("Fork a persisted thread at message_id (default latest saved message). merge_back attaches visible text since that fork to the original thread's next message, up to 16,000 characters. status shows transfers and delivery.", json!({"thread_id":string(),"action":{"enum":["fork","merge_back","status"]},"target_thread_id":string(),"message_id":string()}), json!(["action"])),
            Self::Wait => ("Wait for a delegated task_id, a retained run_id, or the currently running replies of a thread (up to 60s). Idle threads return immediately. On timeout, if the result includes `next`, end your turn to receive the completion wake notice instead of polling; without `next`, call again.", json!({"thread_id":string(),"task_id":string(),"run_id":string(),"timeout_ms":{"type":"integer","minimum":1,"maximum":60000}}), json!([])),
            Self::Launch => ("Create a Kivio thread using an agent from the agents view. Optional model and reasoning configure the target model and effort (pass \"default\" to clear inherited reasoning). The default inherits this thread's workspace. Select project_id or a root, existing_worktree or worktree workspace_strategy with one-time approval.", json!({"title":string()}), json!(["title"])),
            Self::Send => ("Send text to an accessible thread. queue (default) starts a new turn when idle. steer requires a runtime accepting mid-turn input. auto tries steering, then queues. restart interrupts the active reply and queues a new turn. request_id deduplicates queued sends.", json!({"thread_id":string(),"text":string(),"request_id":string(),"mode":{"enum":["auto","queue","steer","restart"]}}), json!(["thread_id","text"])),
            Self::Interrupt => ("Stop a specific run or all active replies in an accessible destination thread.", json!({"thread_id":string(),"run_id":string()}), json!(["thread_id"])),
            Self::Queue => ("List, read, edit, cancel, promote_to_steer, or reorder messages in a destination thread's send queue. Only queued messages can change. Reorder before before_id, or omit before_id to move to the end.", json!({"action":{"type":"string","enum":["list","read","edit","cancel","reorder","promote_to_steer"]},"thread_id":string(),"id":string(),"text":string(),"before_id":string(),"limit":page_size(),"offset":{"type":"integer","minimum":0}}), json!(["action"])),
            Self::Delegate => ("Create a child thread and queue an independent task. Default mode=async: chat callers receive a completion wake notice when idle unless wake_on_completion is false; when the receipt includes `next`, continue other work and end your turn instead of polling task_status. Choose an available agent, model, and reasoning (see orchestrator_capabilities; pass \"default\" to clear inherited reasoning), or inherit the current runtime. Use mode=wait (up to 45s) or kivio_thread_wait (up to 60s) only if this turn must block for the result.", json!({"task":string(),"title":string(),"request_id":string(),"wake_on_completion":{"type":"boolean"},"mode":{"enum":["async","wait"]},"timeout_ms":{"type":"integer","minimum":1,"maximum":45000}}), json!(["task"])),
            Self::TaskStatus => ("Read one delegated task or queued message by id. Do not poll a running task when its receipt says completion wakes this thread; end your turn and wait for the wake notice. Reading a finished task marks it delivered. If you must block in the current turn, use kivio_thread_wait.", json!({"task_id":string()}), json!(["task_id"])),
            Self::TaskCancel => ("Cancel a queued or running task by id. For a delegation, also cancel work dispatched inside its child thread and descendants. Finished results are retained.", json!({"task_id":string()}), json!(["task_id"])),
            Self::Schedule => {
                let tool = crate::scheduled_tasks::tools::tool_definition();
                return json!({"name":tool.name,"description":tool.description,"inputSchema":tool.input_schema});
            }
        };
        if matches!(self, Self::Send | Self::Delegate) {
            properties["attachments"] =
                json!({"type":"array","maxItems":4,"items":inputs::UploadedFile::schema()});
            properties["output_schema"] = json!({"type":"object","description":"The recipient must submit JSON matching this schema using kivio_submit_output."});
        }
        if matches!(self, Self::Launch | Self::Delegate) {
            for key in ["project_id", "agent", "provider_id", "model", "reasoning"] {
                properties[key] = string();
            }
            properties["workspace_strategy"] = workspace::strategy_schema();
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
        let dispatch = match (self, caller) {
            (Self::Delegate | Self::CreateThreads, Caller::Chat { source, .. }) => {
                app.try_state::<AppState>().and_then(|state| {
                    state
                        .chat_protocol()
                        .single_running(source, |run| DelegationDispatch {
                            run_id: run.run_id.clone(),
                            message_id: run.message_id.clone(),
                            source_agent_id: None,
                        })
                })
            }
            _ => None,
        };
        self.call_inner(app, caller, arguments, None, dispatch)
            .await
    }

    pub(crate) async fn call_approved_peer_task(
        self,
        app: &AppHandle,
        source: &str,
        grant: &str,
        arguments: Value,
        review: &PeerApproval,
    ) -> Result<Value, String> {
        if !matches!(self, Self::Delegate | Self::TaskStatus | Self::TaskCancel) {
            return Err("Unsupported peer task operation".into());
        }
        workspace_source(app, source, Some(grant), !matches!(self, Self::TaskStatus))?;
        self.call_inner(
            app,
            Caller::Chat {
                source,
                grant: Some(grant),
            },
            arguments,
            Some(review),
            None,
        )
        .await
    }

    async fn call_inner(
        self,
        app: &AppHandle,
        caller: Caller<'_>,
        arguments: Value,
        approved_peer_task: Option<&PeerApproval>,
        dispatch: Option<DelegationDispatch>,
    ) -> Result<Value, String> {
        let wait = matches!(self, Self::Delegate) && arguments["mode"] == "wait";
        if matches!(self, Self::Delegate) && !wait && arguments.get("timeout_ms").is_some() {
            return Err("timeout_ms requires wait mode".into());
        }
        let timeout = std::time::Duration::from_millis(
            arguments["timeout_ms"]
                .as_u64()
                .unwrap_or(10_000)
                .min(45_000),
        );
        let receipt = self
            .execute(app, caller, arguments, approved_peer_task, dispatch)
            .await?;
        if !wait {
            return Ok(receipt);
        }
        let queue = app.state::<OrchestrationQueue>();
        let state = app.state::<AppState>();
        let id = receipt["id"].as_str().ok_or("Missing task receipt")?;
        let thread = receipt["thread_id"].as_str().ok_or("Missing task thread")?;
        let (current, human) = tokio::select! {
            result=queue.wait(caller.owner(),id,timeout) => (result?,false),
            _=state.chat_protocol().wait_for_human_input(thread) => (queue.get(caller.owner(),id)?,true),
        };
        if let Caller::Chat { source, grant } = caller {
            workspace_source(app, source, grant, false)?;
        }
        caller.target(app, &queue, thread)?;
        let pending = current.status.is_pending();
        let entry = if pending {
            current
        } else {
            queue.acknowledge(caller.owner(), id)?
        };
        let mut result = crate::chat::orchestration::receipt(entry)?;
        result["timed_out"] = json!(pending && !human);
        result["awaiting_input"] = json!(pending && human);
        Ok(result)
    }

    async fn execute(
        self,
        app: &AppHandle,
        caller: Caller<'_>,
        arguments: Value,
        approved_peer_task: Option<&PeerApproval>,
        dispatch: Option<DelegationDispatch>,
    ) -> Result<Value, String> {
        let queue = app
            .try_state::<OrchestrationQueue>()
            .ok_or("Orchestration is unavailable")?;
        let definition = self.definition();
        super::tools::schema::validate_arguments(&definition["inputSchema"], &arguments)?;
        if matches!(self, Self::Delegate) && arguments.get("target").is_some() {
            return Err(
                "A linked-environment delegation must be routed by the environment service".into(),
            );
        }
        let action = arguments.get("action").and_then(Value::as_str);
        let read_only = match self {
            Self::Capabilities
            | Self::List
            | Self::Read
            | Self::Search
            | Self::Wait
            | Self::TaskStatus => true,
            Self::Queue => matches!(action, Some("list" | "read")),
            Self::Configure => {
                arguments.get("model").is_none()
                    && arguments.get("provider_id").is_none()
                    && arguments.get("reasoning").is_none()
            }
            Self::Transfer => action == Some("status"),
            Self::Schedule => action == Some("list"),
            _ => false,
        };
        if matches!(self, Self::Schedule) && !crate::scheduled_tasks::tools::mcp_enabled(app) {
            return Err("The schedule tool is disabled".into());
        }
        let mut confirmed_route = None;
        let mut confirmed_workspace = None;
        let preview = if matches!(self, Self::Send | Self::Delegate) {
            Some(DeliveryInputs::approval_arguments(&arguments)?)
        } else {
            None
        };
        let approval_arguments = preview.as_ref().unwrap_or(&arguments);
        let source = if let Caller::Chat { source, grant } = caller {
            let thread = workspace_source(app, source, grant, !read_only)?;
            if matches!(self, Self::CreateThreads) {
                return threads::batch(app, &queue, caller, arguments, dispatch).await;
            }
            if !read_only {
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
                        let request = args
                            .request_id
                            .as_deref()
                            .map(|id| format!("delegate:{id}"));
                        queue.preflight_child_task(source, request.as_deref(), &args.inputs)?;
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
                        if let Some(review) = approved_peer_task {
                            let stamp = delegation_context(app, &thread, route)?;
                            if review.runtime.as_ref() != Some(&stamp) {
                                return Err("The reviewed remote runtime changed".into());
                            }
                            if route.requires_confirmation {
                                confirmed_route = Some(stamp);
                            }
                        } else if route.requires_confirmation {
                            let stamp = delegation_context(app, &thread, route)?;
                            let mut details = approval_arguments.clone();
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
                            approve_once(
                                app,
                                source,
                                super::interaction_state::DELEGATED_RUNTIME_APPROVAL,
                                &details,
                            )
                            .await?;
                            confirmed_route = Some(stamp);
                        }
                    }
                    let strategy: Option<workspace::Strategy> = arguments
                        .get("workspace_strategy")
                        .cloned()
                        .map(parse)
                        .transpose()?;
                    if let Some(proposed) = workspace::prepare(
                        app,
                        &thread,
                        arguments["project_id"].as_str(),
                        strategy.as_ref(),
                    )
                    .await?
                    {
                        if let Some(review) = approved_peer_task {
                            if review.workspace.as_ref() != Some(&proposed) {
                                return Err("The reviewed remote workspace changed".into());
                            }
                        } else {
                            approve_once(
                                app,
                                source,
                                self.name(),
                                &proposed.approval(approval_arguments),
                            )
                            .await?;
                        }
                        confirmed_workspace = Some(proposed);
                    }
                }
                check_grant(app, &load_conversation(app, source)?, grant)?;
            }
            Some(thread)
        } else {
            None
        };
        let owner = caller.owner();
        match self {
            Self::CreateThreads => threads::batch(app, &queue, caller, arguments, dispatch).await,
            Self::Capabilities => {
                let mut agents = Box::pin(Self::List.call(app, caller, json!({"view":"agents"})))
                    .await?["agents"]
                    .take();
                let search = arguments["search"]
                    .as_str()
                    .unwrap_or_default()
                    .trim()
                    .to_lowercase();
                if let Some(rows) = agents.as_array_mut() {
                    let mut matches = Vec::new();
                    for mut agent in std::mem::take(rows) {
                        let id = agent["id"].as_str().unwrap_or_default();
                        let name_matches = search.is_empty()
                            || id.to_lowercase().contains(&search)
                            || agent["name"]
                                .as_str()
                                .is_some_and(|s| s.to_lowercase().contains(&search));
                        if let Some(def) = registry::get_agent_def(id) {
                            let catalog = threads::model_catalog(
                                app,
                                id,
                                source.as_ref().map(|s| s.id.clone()),
                            )
                            .await?;
                            let models: Vec<_> = catalog["models"]
                                .as_array()
                                .into_iter()
                                .flatten()
                                .filter_map(|m| m["id"].as_str())
                                .filter(|model| {
                                    name_matches || model.to_lowercase().contains(&search)
                                })
                                .take(32)
                                .collect();
                            if !name_matches && models.is_empty() {
                                continue;
                            }
                            let config = overrides::agent_config(id).unwrap_or_default();
                            agent["providers"] = json!(config.providers.iter().filter(|p| !p.disabled)
                                .filter(|p| matches!(def.provider_profile, crate::external_agents::types::ProviderProfileStrategy::Dsh|crate::external_agents::types::ProviderProfileStrategy::Pi|crate::external_agents::types::ProviderProfileStrategy::OpenCode) || p.id == config.current_provider)
                                .take(20).map(|p| json!({"id":p.id,"name":p.name})).collect::<Vec<_>>());
                            agent["models"] = json!(models);
                            agent["reasoning"] =
                                json!(threads::catalog_reasoning_choices(&catalog, None));
                            if let Some(by_model) =
                                catalog.get("reasoningByModel").and_then(Value::as_object)
                            {
                                let mapped: serde_json::Map<String, Value> = models
                                    .iter()
                                    .filter_map(|model| {
                                        by_model.get(*model)?;
                                        let choices = threads::catalog_reasoning_choices(
                                            &catalog,
                                            Some(model),
                                        );
                                        Some(((*model).to_owned(), json!(choices)))
                                    })
                                    .collect();
                                if !mapped.is_empty() {
                                    agent["reasoning_by_model"] = Value::Object(mapped);
                                }
                            }
                            if let Some(model) = catalog["currentModel"]
                                .as_str()
                                .filter(|m| !m.is_empty() && *m != "default")
                            {
                                agent["default_model"] = json!(model);
                            }
                            if let Some(reasoning) = catalog["currentReasoning"]
                                .as_str()
                                .filter(|r| !r.is_empty() && !r.eq_ignore_ascii_case("default"))
                            {
                                agent["default_reasoning"] = json!(reasoning);
                            }
                            agent["capabilities"] = json!(def.capabilities());
                        } else if !name_matches {
                            continue;
                        }
                        matches.push(agent);
                    }
                    *rows = matches;
                }
                let state = app.state::<AppState>();
                let settings = state.settings_read();
                let providers: Vec<_> = settings
                    .providers
                    .iter()
                    .filter(|p| p.enabled)
                    .filter_map(|p| {
                        let models: Vec<_> = p
                            .enabled_models
                            .iter()
                            .filter(|m| {
                                m.to_lowercase().contains(&search)
                                    || p.name.to_lowercase().contains(&search)
                            })
                            .take(20)
                            .collect();
                        if models.is_empty() {
                            return None;
                        }
                        let mut row = json!({"id":p.id,"name":p.name,"models":models});
                        let reasoning_by_model: serde_json::Map<String, Value> = models
                            .iter()
                            .filter_map(|model| {
                                let choices = threads::builtin_reasoning_choices(Some(p), model);
                                (!choices.is_empty()).then(|| ((*model).clone(), json!(choices)))
                            })
                            .collect();
                        if !reasoning_by_model.is_empty() {
                            row["reasoning_by_model"] = Value::Object(reasoning_by_model);
                        }
                        Some(row)
                    })
                    .take(20)
                    .collect();
                let max_depth = settings.chat_tools.task_max_recursion_depth;
                drop(settings);
                let depth = source
                    .as_ref()
                    .map(|s| queue.ancestor_grants(&s.id))
                    .transpose()?
                    .map(|v| v.len());
                let inherited = source.as_ref().map(|s| {
                    if s.agent_runtime.is_external() {
                        json!({
                            "agent": s.agent_runtime.external_agent_id.as_deref().unwrap_or("kivio"),
                            "provider_id": s.agent_runtime.external_agent_id.as_deref(),
                            "model": s.agent_runtime.external_model.as_deref(),
                            "reasoning": s.agent_runtime.external_reasoning.as_deref(),
                        })
                    } else {
                        json!({
                            "agent": "kivio",
                            "provider_id": s.provider_id,
                            "model": s.model,
                            "reasoning": s.thinking_level.as_deref(),
                        })
                    }
                });
                Ok(
                    json!({"agents":agents,"providers":providers,"inherited":inherited,"max_delegation_depth":max_depth,"depth":depth,
                    "scope":if source.is_some() {"current_thread_and_direct_children"}else{"visible_active_threads"},
                    "read_only":match (&source, caller) {(Some(s),Caller::Chat{grant,..})=>check_grant(app,s,grant).is_err(),_=>false}}),
                )
            }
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
                let mut result = threads::read(&thread, args)?;
                result["thread"] = thread_info(app, &thread);
                Ok(result)
            }
            Self::Search => threads::search(app, &queue, source.as_ref(), parse(arguments)?).await,
            Self::Update => {
                threads::update(app, &queue, caller, source.as_ref(), parse(arguments)?).await
            }
            Self::Organize => {
                threads::organize(app, &queue, caller, source.as_ref(), parse(arguments)?).await
            }
            Self::Configure => {
                threads::configure(app, &queue, caller, source.as_ref(), parse(arguments)?).await
            }
            Self::Transfer => {
                threads::transfer(app, &queue, caller, source.as_ref(), parse(arguments)?).await
            }
            Self::Wait => {
                threads::wait(app, &queue, caller, source.as_ref(), parse(arguments)?).await
            }
            Self::Launch => {
                let args: Launch = parse(arguments)?;
                let _creation = CREATE_CHILD.lock().await;
                let (id, _) = launch(
                    app,
                    &queue,
                    caller,
                    &args.title,
                    args.route,
                    confirmed_route.as_deref(),
                    confirmed_workspace,
                    None,
                )
                .await?;
                Ok(json!({"thread_id":id}))
            }
            Self::Send => {
                let args: Send = parse(arguments)?;
                let request = args.request_id.as_deref().map(|id| format!("send:{id}"));
                receipt(
                    caller
                        .enqueue(
                            app,
                            &queue,
                            &args.thread_id,
                            &args.text,
                            request.as_deref(),
                            args.mode,
                            None,
                            false,
                            args.inputs,
                        )
                        .await?,
                )
            }
            Self::Interrupt => {
                let args: Interrupt = parse(arguments)?;
                caller.target(app, &queue, &args.thread_id)?;
                let state = app.state::<AppState>();
                let runtime = state.chat_runtime();
                if let Some(run_id) = args.run_id {
                    let interrupted = runtime.cancel_run(&args.thread_id, &run_id);
                    return Ok(
                        json!({"thread_id":args.thread_id,"run_id":run_id,"interrupted":interrupted}),
                    );
                }
                if !runtime.has_active_generation(&args.thread_id)
                    && !runtime.has_active_reply(&args.thread_id)
                {
                    return Ok(json!({"thread_id":args.thread_id,"interrupted":false}));
                }
                let outcome =
                    super::commands::interaction::cancel_stream(app, &args.thread_id).await?;
                Ok(json!({"thread_id":args.thread_id,"interrupted":true,"warning":outcome.warning}))
            }
            Self::Delegate => {
                let args: Delegate = parse(arguments)?;
                args.inputs.validate()?;
                let request = args
                    .request_id
                    .as_deref()
                    .map(|id| format!("delegate:{id}"));
                OrchestrationQueue::validate_submission(&args.task, request.as_deref())?;
                let options = args.options_digest();
                let _creation = CREATE_CHILD.lock().await;
                if let Some(existing) = existing_delegation(app, &queue, caller, &args)? {
                    return receipt(existing);
                }
                let task = ChildTask {
                    text: args.task,
                    request_id: request,
                    options,
                    wake_grant: match caller {
                        Caller::Chat { grant, .. } if args.wake_on_completion.unwrap_or(true) => {
                            grant.map(str::to_owned)
                        }
                        _ => None,
                    },
                    inputs: args.inputs,
                    dispatch,
                };
                let (id, message) = launch(
                    app,
                    &queue,
                    caller,
                    args.title.as_deref().unwrap_or("Delegated task"),
                    args.route,
                    confirmed_route.as_deref(),
                    confirmed_workspace,
                    Some(task),
                )
                .await?;
                queue.start_worker(app, &id);
                receipt(message.ok_or("The delegated message was not published")?)
            }
            Self::TaskStatus | Self::TaskCancel => {
                let args: Task = parse(arguments)?;
                if matches!(self, Self::TaskCancel) {
                    return cancel_task(app, &queue, TaskCancellation::Tool(caller), &args.task_id)
                        .await;
                }
                let mut entry = queue.get(owner, &args.task_id)?;
                if caller.target(app, &queue, &entry.thread_id).is_err() {
                    entry.response = None;
                    entry.output = None;
                } else {
                    entry = queue.acknowledge(owner, &entry.id)?;
                }
                receipt(entry)
            }
            Self::Queue => queue_action(app, &queue, caller, parse(arguments)?).await,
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
    before_id: Option<String>,
    after_id: Option<String>,
    item_id: Option<String>,
    text_offset: Option<usize>,
    tool_offset: Option<usize>,
    #[serde(default)]
    view: threads::ReadView,
}

#[derive(Deserialize)]
struct Launch {
    title: String,
    #[serde(flatten)]
    route: LaunchRoute,
}

#[derive(Deserialize, serde::Serialize)]
pub(super) struct LaunchRoute {
    pub(super) project_id: Option<String>,
    pub(super) agent: Option<String>,
    pub(super) provider_id: Option<String>,
    pub(super) model: Option<String>,
    pub(super) reasoning: Option<String>,
    workspace_strategy: Option<workspace::Strategy>,
}

#[derive(Deserialize)]
struct Interrupt {
    thread_id: String,
    run_id: Option<String>,
}

#[derive(Deserialize)]
struct Send {
    thread_id: String,
    text: String,
    request_id: Option<String>,
    #[serde(default)]
    mode: threads::SendMode,
    #[serde(flatten)]
    inputs: DeliveryInputs,
}

#[derive(Deserialize)]
struct Delegate {
    task: String,
    #[serde(flatten)]
    inputs: DeliveryInputs,
    title: Option<String>,
    request_id: Option<String>,
    wake_on_completion: Option<bool>,
    #[serde(flatten)]
    route: LaunchRoute,
}

impl Delegate {
    fn options_digest(&self) -> String {
        format!(
            "{:x}",
            Sha256::digest(
                json!([
                    self.route,
                    self.title,
                    self.wake_on_completion.unwrap_or(true)
                ])
                .to_string()
            )
        )
    }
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
        || !entry.matches_inputs(&args.inputs)
        || entry
            .delegation_options()
            .is_some_and(|previous| previous != args.options_digest())
        || args
            .route
            .agent
            .as_deref()
            .is_some_and(|requested| requested.trim() != agent)
    {
        return Err("request_id was already used with different delegation arguments".into());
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
    PromoteToSteer {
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
    let running = app
        .state::<AppState>()
        .chat_runtime()
        .has_active_reply(&thread.id);
    json!({
        "id":thread.id,"title":thread.title,"project_id":thread.project_id,
        "running":running,"triage":app.state::<OrchestrationQueue>().triage_status(thread,running),
        "runtime":thread.agent_runtime.external_agent_id.as_deref().unwrap_or("kivio"),
        "run_id":app.state::<AppState>().chat_protocol().single_running_id(&thread.id),
    })
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct DelegatedTaskView {
    status: QueueStatus,
    waiting_for_input: bool,
    error: Option<String>,
}

#[tauri::command]
pub(crate) fn chat_get_delegated_task(
    app: AppHandle,
    conversation_id: String,
    task_id: String,
    thread_id: String,
) -> Result<DelegatedTaskView, String> {
    let queue = app.state::<OrchestrationQueue>();
    let entry = queue.get(&conversation_id, &task_id)?;
    if !entry.is_delegation() || entry.thread_id != thread_id {
        return Err("Delegated task is not in this conversation".into());
    }
    Ok(DelegatedTaskView {
        status: entry.status,
        waiting_for_input: app
            .state::<AppState>()
            .chat_protocol()
            .has_pending_input(&thread_id),
        error: entry.error,
    })
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct DelegationProjection {
    children: Vec<DelegationChildView>,
    parent: Option<DelegationParentView>,
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct DelegationChildView {
    task_id: String,
    thread_id: String,
    parent_message_id: Option<String>,
    title: String,
    runtime: Option<String>,
    model: Option<String>,
    status: QueueStatus,
    waiting_for_input: bool,
    activity: Option<String>,
    result: Option<String>,
    error: Option<String>,
    created_at: i64,
    started_at: Option<i64>,
    finished_at: Option<i64>,
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct DelegationParentView {
    thread_id: String,
    title: String,
    agent_id: Option<String>,
    agent_name: Option<String>,
}

fn runtime_agent_id(runtime: &AgentRuntimeConfig) -> Option<&str> {
    if runtime.is_external() {
        runtime.external_agent_id.as_deref()
    } else {
        Some("kivio")
    }
}

#[tauri::command]
pub(crate) fn chat_get_delegation_projection(
    app: AppHandle,
    conversation_id: String,
) -> Result<DelegationProjection, String> {
    let queue = app.state::<OrchestrationQueue>();
    let (parent, children) = queue.delegation_projection(&conversation_id);
    if parent.is_none() && children.is_empty() {
        return Ok(DelegationProjection {
            children: Vec::new(),
            parent: None,
        });
    }
    let index = super::storage::load_index_or_scan(&app)?;
    let lookup = |id: &str| index.conversations.iter().find(|row| row.id == id);
    let state = app.state::<AppState>();
    let children = children
        .into_iter()
        .map(|child| {
            let header = lookup(&child.thread_id);
            let (waiting_for_input, activity) = if child.status == QueueStatus::Running {
                state
                    .chat_protocol()
                    .single_running(&child.thread_id, |run| {
                        let activity = run.status_note.clone().or_else(|| {
                            run.tools
                                .iter()
                                .rev()
                                .find(|tool| !tool.sensitive && tool.status == "running")
                                .map(|tool| tool.name.clone())
                        });
                        (!run.pending_interactions.is_empty(), activity)
                    })
                    .unwrap_or_default()
            } else {
                (false, None)
            };
            DelegationChildView {
                task_id: child.task_id,
                thread_id: child.thread_id,
                parent_message_id: child.parent_message_id,
                title: header.map(|row| row.title.clone()).unwrap_or(child.title),
                runtime: header
                    .and_then(|row| runtime_agent_id(&row.agent_runtime).map(str::to_owned)),
                model: header.and_then(|row| {
                    if row.agent_runtime.is_external() {
                        row.agent_runtime.external_model.clone()
                    } else {
                        Some(row.model.clone())
                    }
                }),
                status: child.status,
                waiting_for_input,
                activity,
                result: child.result,
                error: child.error,
                created_at: child.created_at,
                started_at: child.started_at,
                finished_at: child.finished_at,
            }
        })
        .collect();
    let parent = parent.map(|origin| {
        let header = lookup(&origin.thread_id);
        let title = header
            .map(|row| row.title.clone())
            .unwrap_or_else(|| origin.thread_id.clone());
        let agent_id = origin.agent_id.or_else(|| {
            header.and_then(|row| runtime_agent_id(&row.agent_runtime).map(str::to_owned))
        });
        let agent_name = agent_id.as_deref().map(|id| {
            registry::get_agent_def(id)
                .map_or(if id == "kivio" { "Kivio" } else { id }, |agent| agent.name)
                .to_owned()
        });
        DelegationParentView {
            thread_id: origin.thread_id,
            title,
            agent_id,
            agent_name,
        }
    });
    Ok(DelegationProjection { children, parent })
}

#[tauri::command]
pub(crate) async fn chat_cancel_delegated_task(
    app: AppHandle,
    conversation_id: String,
    task_id: String,
) -> Result<(), String> {
    let queue = app
        .try_state::<OrchestrationQueue>()
        .ok_or("Orchestration is unavailable")?;
    cancel_task(
        &app,
        &queue,
        TaskCancellation::Desktop(&conversation_id),
        &task_id,
    )
    .await
    .map(|_| ())
}

enum TaskCancellation<'a> {
    Desktop(&'a str),
    Tool(Caller<'a>),
}

async fn cancel_task(
    app: &AppHandle,
    queue: &OrchestrationQueue,
    authority: TaskCancellation<'_>,
    task_id: &str,
) -> Result<Value, String> {
    let _creation = CREATE_CHILD.lock().await;
    let _steering = queue.steering_effects.write().await;
    let (owner, tool_caller) = match &authority {
        TaskCancellation::Desktop(owner) => (*owner, None),
        TaskCancellation::Tool(caller) => (caller.owner(), Some(caller)),
    };
    if let Some(Caller::Chat { source, grant }) = tool_caller {
        let grant = *grant;
        workspace_source(app, source, grant, true)?;
    }
    let entry = queue.get(owner, task_id)?;
    if let Some(caller) = tool_caller {
        caller.target(app, queue, &entry.thread_id)?;
    } else if !entry.is_delegation() {
        return Err("The task is not a delegation".into());
    }
    if !entry.status.is_pending() {
        return receipt(entry);
    }
    let links = if entry.is_delegation() {
        queue.subtree(&entry.thread_id)?
    } else {
        Vec::new()
    };
    if tool_caller.is_some() {
        for (parent, child) in &links {
            verify_target(app, queue, parent, child)?;
        }
    }
    let (result, reservations) = queue.cancel_task(owner, task_id, &links)?;
    let state = app.state::<AppState>();
    for (thread, reservation) in reservations {
        state
            .chat_runtime()
            .cancel_reserved_turn(&thread, Some(&reservation));
    }
    let cancelled_delegation = result.status == QueueStatus::Cancelled && result.is_delegation();
    let mut result = receipt(result)?;
    if cancelled_delegation {
        let mut threads = vec![entry.thread_id];
        threads.extend(links.into_iter().map(|(_, child)| child));
        match crate::app_mcp::remove_thread_watches(app, &threads).await {
            Ok(count) => result["stopped_watches"] = json!(count),
            Err(error) => result["watch_cleanup_warning"] = json!(error),
        }
    }
    Ok(result)
}

pub(crate) async fn prepare_deletion_scope(
    app: &AppHandle,
    roots: &[String],
) -> Result<Vec<String>, String> {
    let Some(queue) = app.try_state::<OrchestrationQueue>() else {
        return Ok(Vec::new());
    };
    let _creation = CREATE_CHILD.lock().await;
    let _steering = queue.steering_effects.write().await;
    let descendants = queue.delegated_descendants(roots);
    let all: HashSet<String> = roots.iter().chain(descendants.iter()).cloned().collect();
    let reservations = queue.cancel_conversations_for_deletion(&all)?;
    let state = app.state::<AppState>();
    for (thread, reservation) in reservations {
        state
            .chat_runtime()
            .cancel_reserved_turn(&thread, Some(&reservation));
    }
    Ok(descendants)
}

pub(crate) fn forget_deleted_conversations(app: &AppHandle, deleted_ids: &HashSet<String>) {
    if deleted_ids.is_empty() {
        return;
    }
    if let Some(queue) = app.try_state::<OrchestrationQueue>() {
        if let Err(error) = queue.forget_conversations(deleted_ids) {
            eprintln!("Failed to forget deleted conversations from orchestration queue: {error}");
        }
    }
}

const RUNNING_TASK_NEXT: &str = "Completion wakes this thread. Do not wait on it or poll it. Continue other work, and end your turn when none is left.";

fn receipt(entry: QueuedMessage) -> Result<Value, String> {
    let work_state = match entry.status {
        QueueStatus::WaitingForChildren => "waiting_for_children",
        status if status.is_pending() => "working",
        _ => "result_available",
    };
    let show_next = entry.is_delegation() && entry.status.is_pending() && entry.wakes_parent();
    let mut payload = json!({"id":entry.id,"thread_id":entry.thread_id,"status":entry.status,"work_state":work_state,"response":entry.response,"response_truncated":entry.response_truncated,"output_submitted":entry.output.is_some(),"output":entry.output.map(|o|o.value),"error":entry.error});
    if show_next {
        payload["next"] = json!(RUNNING_TASK_NEXT);
    }
    Ok(payload)
}

async fn queue_action(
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
        | QueueAction::PromoteToSteer { id }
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
        QueueAction::Cancel { id } => {
            let cancelled = queue.cancel(source, &id)?;
            queue.wake_parents(app);
            receipt(cancelled)
        }
        QueueAction::PromoteToSteer { id } => {
            let entry = queue.reserve_steer(source, &id)?;
            receipt(threads::send_now(app, entry, threads::SendMode::Steer, true).await?)
        }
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
    if thread.archived || super::voice_orchestrator::is_brain_conversation(&thread) {
        return None;
    }
    credential_stamp(app, &thread).ok()
}

pub(super) fn credential_stamp(app: &AppHandle, thread: &Conversation) -> Result<String, String> {
    let scope = json!([
        target_scope_stamp(app, thread)?,
        thread.folder,
        is_read_only(thread)
    ]);
    Ok(format!("{:x}", Sha256::digest(scope.to_string())))
}

pub(crate) fn workspace_source(
    app: &AppHandle,
    source: &str,
    grant: Option<&str>,
    write: bool,
) -> Result<Conversation, String> {
    let thread = load_conversation(app, source)?;
    if thread.archived || super::voice_orchestrator::is_brain_conversation(&thread) {
        return Err("The conversation cannot access workspace tools".into());
    }
    if write {
        check_grant(app, &thread, grant)?;
    } else {
        if Some(credential_stamp(app, &thread)?.as_str()) != grant {
            return Err("The thread's workspace changed. Reopen the CLI session".into());
        }
        let queue = app
            .try_state::<OrchestrationQueue>()
            .ok_or("Orchestration is unavailable")?;
        check_ancestor_grants(app, &queue, &thread)?;
    }
    Ok(thread)
}

fn check_grant(app: &AppHandle, thread: &Conversation, grant: Option<&str>) -> Result<(), String> {
    if is_read_only(thread) || thread.archived || grant.is_none() {
        return Err("The current thread is read-only".into());
    }
    if Some(credential_stamp(app, thread)?.as_str()) != grant {
        return Err("The thread's orchestration scope changed. Reopen the CLI session".into());
    }
    let queue = app
        .try_state::<OrchestrationQueue>()
        .ok_or("Orchestration is unavailable")?;
    check_ancestor_grants(app, &queue, thread)
}

fn registration_scope(app: &AppHandle, thread: &Conversation) -> Result<String, String> {
    Ok(format!("v2:{}", credential_stamp(app, thread)?))
}

fn matches_registration(
    app: &AppHandle,
    thread: &Conversation,
    stamp: &str,
) -> Result<bool, String> {
    if let Some(bound) = stamp.strip_prefix("v2:") {
        return Ok(bound == credential_stamp(app, thread)?);
    }
    Ok(stamp == scope_key(app, thread)?)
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
            || !matches_registration(app, &parent, &scope)?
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
    if !matches_registration(app, caller, &queue.scope(thread).unwrap_or_default())? {
        return Err("The thread's orchestration scope changed".into());
    }
    Ok(())
}

pub(crate) fn accessible_thread(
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

pub(super) fn verify_target(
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
    let workspace_grant = target_scope
        .and_then(|scope| scope.strip_prefix("workspace:"))
        .and_then(|scope| scope.split_once(':'));
    let runtime_grant = match workspace_grant {
        Some((bound, runtime)) => {
            if target_scope_stamp(app, target)? != bound {
                return Err("The approved child workspace or runtime has changed".into());
            }
            (!runtime.is_empty()).then_some(runtime)
        }
        None => target_scope,
    };
    let caller_project = resolve_conversation_project(app, caller)?.map(|project| project.id);
    let target_project = resolve_conversation_project(app, target)?.map(|project| project.id);
    if caller.archived
        || target.archived
        || (workspace_grant.is_none()
            && (caller_project != target_project
                || caller.set_id != target.set_id
                || (caller_project.is_none() && caller.folder != target.folder)
                || caller.worktree != target.worktree))
        || !target.additional_directories.is_empty()
        || super::voice_orchestrator::is_brain_conversation(target)
    {
        return Err("The child thread's workspace or runtime has changed".into());
    }
    if let Some(expected) = runtime_grant {
        let agent = target
            .agent_runtime
            .external_agent_id
            .as_deref()
            .unwrap_or_default();
        let sandbox = target.agent_runtime.external_sandbox.as_deref();
        let route = delegated_agent(caller, agent, &[])?.with_registered_sandbox(sandbox);
        let confirmed = expected.starts_with("confirmed:");
        if sandbox != route.sandbox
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
    if caller.agent_runtime.is_external() && workspace_grant.is_none() {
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
    if owner == WORKSPACE_EVENT_OWNER {
        if app
            .state::<OrchestrationQueue>()
            .owner(&target.id)
            .is_some()
        {
            return Err("A delegated conversation cannot receive a pull request watch".into());
        }
        workspace_source(app, &target.id, expected_voice_scope, true)?;
        return Ok(());
    }
    if let Some(expected) = expected_voice_scope {
        check_voice_target(target)?;
        if target_scope_stamp(app, target)? != expected {
            return Err("The destination thread's orchestration scope changed".into());
        }
        return Ok(());
    }
    let caller = load_conversation(app, owner)?;
    check_ancestor_grants(app, &app.state::<OrchestrationQueue>(), &caller)?;
    if !matches_registration(app, &caller, registration_scope)? {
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
            stamp.as_deref().is_some_and(|stamp| {
                stamp.starts_with("confirmed:")
                    || stamp
                        .strip_prefix("workspace:")
                        .and_then(|s| s.split_once(':'))
                        .is_some_and(|(_, runtime)| runtime.starts_with("confirmed:"))
            })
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
#[derive(Default)]
pub(crate) struct PeerApproval {
    workspace: Option<workspace::LaunchWorkspace>,
    runtime: Option<String>,
    pub(crate) details: Value,
}

pub(crate) async fn peer_approval(
    app: &AppHandle,
    source: &str,
    grant: &str,
    agent: Option<&str>,
    project: Option<&str>,
) -> Result<PeerApproval, String> {
    let thread = workspace_source(app, source, Some(grant), true)?;
    let workspace = workspace::prepare(app, &thread, project, None).await?;
    let mut details = match &workspace {
        Some(workspace) => workspace.approval(&json!({})),
        None => json!({"cwd":crate::external_agents::workspace::resolve_loaded_cwd(app,&thread)?}),
    };
    let mut runtime = None;
    if let Some(agent) = agent.or(thread.agent_runtime.external_agent_id.as_deref()) {
        let queue = app.state::<OrchestrationQueue>();
        let route = delegated_agent(&thread, agent, &granting_callers(app, &queue, &thread)?)?;
        details["agent"] = json!(route.def.id);
        details["sandbox"] = json!(route.sandbox);
        runtime = Some(delegation_context(app, &thread, route)?);
    }
    Ok(PeerApproval {
        workspace,
        runtime,
        details,
    })
}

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
    confirmed_workspace: Option<workspace::LaunchWorkspace>,
    mut task: Option<ChildTask>,
) -> Result<(String, Option<QueuedMessage>), String> {
    let title = title.trim();
    if title.is_empty() || title.chars().count() > 200 {
        return Err("title must contain 1 to 200 characters".into());
    }
    let Caller::Chat { source, grant } = caller else {
        if route.workspace_strategy.is_some() {
            return Err("Explicit worktree strategies require a local CLI conversation".into());
        }
        let Some(task) = task else {
            return super::voice_orchestrator::create_thread(app, title, route, None)
                .await
                .map(|id| (id, None));
        };
        if !queue.has_child_admission(VOICE_OWNER, task.request_id.as_deref()) {
            queue.reclaim_thread_capacity(app, VOICE_OWNER).await?;
        }
        let admission = queue.admit_child(VOICE_OWNER, "", None, Some(task))?;
        let result = async {
            let id =
                super::voice_orchestrator::create_thread(app, title, route, Some(&admission.id))
                    .await?;
            let target = load_conversation(app, &id)?;
            check_voice_target(&target)?;
            let scope = target_scope_stamp(app, &target)?;
            let task = queue.publish_child(&admission, None, Some(scope))?;
            Ok((id, task))
        }
        .await;
        if result.is_err() && conversation_absent(app, &admission.id) {
            queue.discard_child_admission(&admission)?;
        }
        return result;
    };
    queue.check_delegation_depth(app, source)?;
    if !queue.has_child_admission(
        source,
        task.as_ref().and_then(|task| task.request_id.as_deref()),
    ) {
        queue.reclaim_thread_capacity(app, source).await?;
    }
    let parent = load_conversation(app, source)?;
    check_grant(app, &parent, grant)?;
    if let Some(dispatch) = task.as_mut().and_then(|task| task.dispatch.as_mut()) {
        dispatch.source_agent_id = runtime_agent_id(&parent.agent_runtime).map(str::to_owned);
    }
    let approved_workspace = workspace::prepare(
        app,
        &parent,
        route.project_id.as_deref(),
        route.workspace_strategy.as_ref(),
    )
    .await?;
    if approved_workspace != confirmed_workspace {
        return Err("The approved child workspace changed".into());
    }
    let scope = registration_scope(app, &parent)?;
    let selected = route
        .agent
        .as_deref()
        .or(parent.agent_runtime.external_agent_id.as_deref())
        .map(|id| delegated_agent(&parent, id, &granting_callers(app, queue, &parent)?))
        .transpose()?;
    let mut runtime = if let Some(route) = selected {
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
    let mut provider = parent.provider_id.clone();
    let mut model = parent.model.clone();
    let mut thinking_level = if !runtime.is_external() && !parent.agent_runtime.is_external() {
        parent.thinking_level.clone()
    } else {
        None
    };
    if let Some(selection) = threads::select_runtime_config(
        app,
        &parent,
        &runtime,
        route.provider_id.as_deref(),
        route.model.as_deref(),
        route.reasoning.as_deref(),
        true,
    )
    .await?
    {
        if runtime.is_external() {
            if let Some(selected_model) = selection.model {
                runtime.external_model = Some(selected_model);
            }
            runtime.external_reasoning = selection.reasoning;
        } else {
            provider = selection.provider_id;
            if let Some(selected_model) = selection.model {
                model = selected_model;
            }
            thinking_level = selection.reasoning;
        }
    }
    let cwd = parent
        .agent_runtime
        .is_external()
        .then(|| {
            crate::external_agents::workspace::resolve_loaded_cwd(app, &parent)
                .map(|path| path.to_string_lossy().into_owned())
        })
        .transpose()?;
    let project_id = match &approved_workspace {
        Some(workspace) => Some(workspace.project_id.clone()),
        None => resolve_conversation_project(app, &parent)?.map(|project| project.id),
    };
    let changed_workspace = approved_workspace.is_some();
    check_grant(app, &load_conversation(app, source)?, grant)?;
    let workspace_identity = approved_workspace
        .as_ref()
        .map(|workspace| workspace.approval(&json!({})).to_string());
    let admission = queue.admit_child(source, &scope, workspace_identity, task)?;
    let result = async {
        let (cwd, worktree) = match &approved_workspace {
            Some(proposed) => {
                proposed.ensure_registered(app)?;
                let (cwd, worktree) = proposed
                    .checkout_for_admission(&admission.id, admission.recovering)
                    .await?;
                proposed.ensure_registered(app)?;
                (runtime.is_external().then_some(cwd), worktree)
            }
            None => (cwd, parent.worktree.clone()),
        };
        check_grant(app, &load_conversation(app, source)?, grant)?;
        let state = app.state::<AppState>();
        let child = if admission.recovering && !conversation_absent(app, &admission.id) {
            let child = load_conversation(app, &admission.id)?;
            if child.project_id != project_id
                || child.worktree != worktree
                || child.external_cwd != cwd
                || child.provider_id != provider
                || child.model != model
                || child.thinking_level != thinking_level
                || serde_json::to_value(&child.agent_runtime).map_err(|error| error.to_string())?
                    != serde_json::to_value(&runtime).map_err(|error| error.to_string())?
            {
                return Err("The prepared conversation has changed; its data was preserved".into());
            }
            child
        } else {
            create_chat_conversation_configured(
                app,
                state.inner(),
                Some(provider),
                Some(model),
                if changed_workspace {
                    None
                } else {
                    parent.folder.clone()
                },
                project_id,
                if changed_workspace {
                    None
                } else {
                    parent.set_id.clone()
                },
                None,
                false,
                Some(ConversationLaunch {
                    id: admission.id.clone(),
                    title: title.into(),
                    runtime: Some(runtime),
                    thinking_level,
                    cwd,
                    worktree,
                }),
            )
            .await?
        };
        if let Some(workspace) = &approved_workspace {
            workspace.ensure_registered(app)?;
        }
        let runtime_scope = selected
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
        let target_scope = if changed_workspace {
            Some(format!(
                "workspace:{}:{}",
                target_scope_stamp(app, &child)?,
                runtime_scope.as_deref().unwrap_or_default()
            ))
        } else {
            runtime_scope
        };
        check_grant(app, &load_conversation(app, source)?, grant)?;
        verify_workspace(app, &parent, &child, target_scope.as_deref())?;
        let task = queue.publish_child(&admission, target_scope, None)?;
        let _ = app.emit("chat-conversations-changed", ());
        Ok((child.id, task))
    }
    .await;
    if result.is_err()
        && conversation_absent(app, &admission.id)
        && approved_workspace
            .as_ref()
            .is_none_or(|workspace| !workspace.has_created_checkout(&admission.id))
    {
        queue.discard_child_admission(&admission)?;
    }
    result
}

fn conversation_absent(app: &AppHandle, id: &str) -> bool {
    super::storage::conversation_file_path(app, id)
        .ok()
        .and_then(|path| path.try_exists().ok())
        == Some(false)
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

pub(crate) async fn approve_once(
    app: &AppHandle,
    thread: &str,
    tool: &str,
    arguments: &Value,
) -> Result<(), String> {
    let state = app.state::<AppState>();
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
    if !request_scoped_tool_approval(
        app,
        &state,
        thread,
        &run,
        *generation,
        &record,
        &approval.id,
        false,
    )
    .await
    .approved
        || !state
            .chat_runtime()
            .is_generation_active(thread, *generation)
    {
        return Err("The user did not approve the orchestration tool".into());
    }
    Ok(())
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use crate::app_mcp::{issue_chat_credential, ChatMcpClient};
    use crate::external_agents::run::regression_tests::{
        conversation, isolated_peer_test, mcp_call, mcp_initialize, run_peer, with_acp_peer,
    };

    #[test]
    fn desktop_stops_a_delegated_branch_after_the_parent_permission_changes() {
        if isolated_peer_test() {
            return;
        }
        with_acp_peer("cancel-delegation", |app, directory| {
            assert!(app.manage(OrchestrationQueue::load(&directory.join("queue")).unwrap()));
            run_peer(async {
                let mut parent = conversation("conv_stop_parent");
                parent.agent_runtime.external_sandbox = Some("ask".into());
                parent.external_cwd = Some(directory.join("workspace").to_string_lossy().into());
                let mut child = conversation("conv_stop_child");
                child.agent_runtime = parent.agent_runtime.clone();
                child.external_cwd = parent.external_cwd.clone();
                let mut nested = child.clone();
                nested.id = "conv_stop_nested".into();
                for conversation in [&parent, &child, &nested] {
                    repository(app)
                        .create(app, conversation.clone())
                        .await
                        .unwrap();
                }

                let queue = app.state::<OrchestrationQueue>();
                let enqueue = |source: &Conversation, target: &Conversation| {
                    queue
                        .register_scoped_thread(
                            &source.id,
                            &target.id,
                            &registration_scope(app, source).unwrap(),
                            None,
                        )
                        .unwrap();
                    queue
                        .save_submission(
                            &source.id,
                            &target.id,
                            "Controlled task",
                            None,
                            None,
                            QueueStatus::Running,
                            true,
                            None,
                        )
                        .unwrap()
                        .0
                };
                let task = enqueue(&parent, &child);
                let nested_task = enqueue(&child, &nested);
                repository(app)
                    .mutate(app, &parent.id, |thread| {
                        thread.agent_runtime.external_sandbox = Some("full".into());
                        Ok(())
                    })
                    .await
                    .unwrap();

                let grant = credential_grant(app, &parent.id);
                let tool = TaskCancellation::Tool(Caller::Chat {
                    source: &parent.id,
                    grant: grant.as_deref(),
                });
                assert!(cancel_task(app, &queue, tool, &task.id)
                    .await
                    .unwrap_err()
                    .contains("scope changed"));
                assert!(
                    chat_cancel_delegated_task(app.clone(), child.id.clone(), task.id.clone())
                        .await
                        .is_err()
                );
                chat_cancel_delegated_task(app.clone(), parent.id.clone(), task.id.clone())
                    .await
                    .unwrap();
                assert_eq!(
                    queue.get(&parent.id, &task.id).unwrap().status,
                    QueueStatus::Cancelled
                );
                assert_eq!(
                    queue.get(&child.id, &nested_task.id).unwrap().status,
                    QueueStatus::Cancelled
                );
            });
        });
    }

    #[test]
    fn kivio_server_keeps_earlier_cross_cli_grants_after_full_access_inheritance() {
        if isolated_peer_test() {
            return;
        }
        with_acp_peer("registered-runtime", |app, directory| {
            assert!(app.manage(OrchestrationQueue::load(&directory.join("queue")).unwrap()));
            run_peer(async {
                let mut parent = conversation("conv_full_access_parent");
                parent.agent_runtime.external_agent_id = Some("codex".into());
                parent.agent_runtime.external_sandbox = Some("danger-full-access".into());
                parent.external_cwd = Some(directory.join("workspace").to_string_lossy().into());
                let mut child = conversation("conv_preexisting_cross_cli_child");
                child.agent_runtime.external_sandbox = Some("ask".into());
                child.external_cwd = parent.external_cwd.clone();
                repository(app).create(app, parent.clone()).await.unwrap();
                repository(app).create(app, child.clone()).await.unwrap();
                app.state::<OrchestrationQueue>()
                    .register_scoped_thread(
                        &parent.id,
                        &child.id,
                        &registration_scope(app, &parent).unwrap(),
                        Some(target_scope_stamp(app, &child).unwrap()),
                    )
                    .unwrap();
                let lease = issue_chat_credential(app, &parent.id, ChatMcpClient::Standard)
                    .await
                    .unwrap();
                let client = reqwest::Client::builder().no_proxy().build().unwrap();
                mcp_initialize(&client, &lease).await;
                let read_child = || {
                    mcp_call(
                        &client,
                        &lease,
                        "kivio_thread_read",
                        json!({"thread_id":child.id}),
                    )
                };
                let response = read_child().await;
                assert_eq!(response["isError"], false, "{response}");
                repository(app)
                    .mutate(app, &child.id, |thread| {
                        thread.agent_runtime.external_sandbox = Some("full".into());
                        Ok(())
                    })
                    .await
                    .unwrap();
                let response = read_child().await;
                assert_eq!(response["isError"], true, "{response}");
                assert!(
                    response
                        .to_string()
                        .contains("delegated runtime scope changed"),
                    "{response}"
                );
            });
        });
    }
}
