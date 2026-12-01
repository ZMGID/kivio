use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Weak},
    time::Duration,
};

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tauri::{AppHandle, Emitter, Manager};
use tokio::time::Instant;
use uuid::Uuid;

use super::{AppBackend, KivioServer, ServerState};
use crate::chat::{
    orchestration::{self, workspace_source},
    orchestration_queue::OrchestrationQueue,
    tools::schema::validate_arguments,
};

mod host;
pub(super) use host::endpoint;
use host::{Anchor, Host};
#[cfg(test)]
mod tests;

pub(super) const PATH: &str = "/peer/v1";
const INVITE_TTL: Duration = Duration::from_secs(300);
const SESSION_TTL: Duration = Duration::from_secs(3600);
const MAX_LINKS: usize = 16;
const LIST: &str = "kivio_environment_links";
const LINK: &str = "kivio_environment_link";
const UNLINK: &str = "kivio_environment_unlink";

fn secret() -> String {
    use base64::Engine;
    use rand::RngCore;
    let mut bytes = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut bytes);
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

#[derive(Clone)]
struct Connection {
    port: u16,
    target_port: u16,
    token: String,
}

impl Connection {
    async fn post(&self, action: &Action) -> Result<Value, String> {
        static CLIENT: std::sync::LazyLock<reqwest::Client> = std::sync::LazyLock::new(|| {
            reqwest::Client::builder()
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .expect("peer loopback client")
        });
        let timeout = if matches!(action, Action::Wait { .. } | Action::Catalog { .. }) {
            Duration::from_secs(65)
        } else {
            Duration::from_secs(15)
        };
        let mut response = CLIENT
            .post(format!("http://127.0.0.1:{}{PATH}", self.port))
            .header("host", format!("127.0.0.1:{}", self.target_port))
            .bearer_auth(&self.token)
            .timeout(timeout)
            .json(action)
            .send()
            .await
            .map_err(|_| "Could not reach the linked environment")?;
        if !response.status().is_success() {
            return Err(format!(
                "The linked environment returned HTTP {}",
                response.status().as_u16()
            ));
        }
        let mut body = Vec::new();
        while let Some(bytes) = response
            .chunk()
            .await
            .map_err(|_| "Incomplete peer response")?
        {
            if body.len() + bytes.len() > 256 * 1024 {
                return Err("Peer response is too large".into());
            }
            body.extend_from_slice(&bytes);
        }
        serde_json::from_slice(&body).map_err(|_| "Invalid peer response".into())
    }
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
enum Action {
    Pair,
    Ping,
    Catalog {
        name: String,
        arguments: Value,
    },
    Delegate {
        #[serde(default, skip_serializing_if = "PeerRoute::is_default")]
        route: PeerRoute,
        task: String,
        title: Option<String>,
        request_id: Option<String>,
        output_schema: Option<Value>,
    },
    Status {
        id: Uuid,
    },
    Cancel {
        id: Uuid,
    },
    Read {
        id: Uuid,
        options: Value,
    },
    Wait {
        id: Uuid,
        timeout_ms: u64,
    },
    Unlink,
}

#[derive(Clone)]
struct Linked {
    connection: Connection,
    name: String,
    repeatable_task: Option<String>,
    expires: Instant,
}

#[derive(Default)]
struct Sources {
    links: HashMap<Uuid, Linked>,
    waiting: HashMap<Uuid, HashSet<Uuid>>,
    closed: bool,
}

#[derive(Clone, Default)]
pub(crate) struct Outgoing(Arc<Mutex<Sources>>);

impl Outgoing {
    pub(super) fn close(&self) {
        let links = {
            let mut state = self.0.lock();
            state.closed = true;
            state.waiting.clear();
            std::mem::take(&mut state.links)
        };
        for link in links.into_values() {
            tauri::async_runtime::spawn(async move {
                let _ = link.connection.post(&Action::Unlink).await;
            });
        }
    }
    fn link(&self, id: Uuid) -> Result<Linked, String> {
        self.0
            .lock()
            .links
            .get(&id)
            .filter(|l| l.expires > Instant::now())
            .cloned()
            .ok_or_else(|| "Unknown or expired environment for this CLI session".into())
    }
    fn watch(&self, app: &AppHandle, source: &str, grant: &str, environment: Uuid, job: Uuid) {
        {
            let mut state = self.0.lock();
            if state.closed || !state.links.contains_key(&environment) {
                return;
            }
            if let Some(watched) = state.waiting.get_mut(&environment) {
                watched.insert(job);
                return;
            }
            state.waiting.insert(environment, HashSet::from([job]));
        }
        let outgoing = self.clone();
        let (app, source, grant) = (app.clone(), source.to_owned(), grant.to_owned());
        tauri::async_runtime::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_secs(2)).await;
                let link = outgoing.link(environment);
                let current = {
                    let mut state = outgoing.0.lock();
                    match state.waiting.get(&environment) {
                        Some(jobs) if !jobs.is_empty() && link.is_ok() => jobs.clone(),
                        _ => {
                            state.waiting.remove(&environment);
                            break;
                        }
                    }
                };
                let Ok(link) = link else {
                    break;
                };
                for job in current {
                    let result = match link.connection.post(&Action::Status { id: job }).await {
                        Ok(result) => result,
                        Err(error)
                            if error.ends_with("HTTP 401") || error.ends_with("HTTP 410") =>
                        {
                            outgoing.0.lock().waiting.remove(&environment);
                            break;
                        }
                        Err(_) => continue,
                    };
                    if !terminal(&result) {
                        continue;
                    }
                    let pending = {
                        let state = outgoing.0.lock();
                        state
                            .links
                            .get(&environment)
                            .is_some_and(|l| l.expires > Instant::now())
                            && state
                                .waiting
                                .get(&environment)
                                .is_some_and(|jobs| jobs.contains(&job))
                    };
                    if !pending {
                        continue;
                    }
                    let handle = format!("peer:{environment}:{job}");
                    let notice = format!(
                        "Delegated task {handle} has ended. Read task_status for the result."
                    );
                    if orchestration::enqueue_workspace_event(
                        &app, &source, &grant, &notice, &handle,
                    )
                    .await
                    .is_ok()
                    {
                        if let Some(jobs) = outgoing.0.lock().waiting.get_mut(&environment) {
                            jobs.remove(&job);
                        }
                    }
                }
            }
        });
    }
}

fn terminal(result: &Value) -> bool {
    matches!(
        result["status"].as_str(),
        Some("completed" | "failed" | "cancelled" | "interrupted" | "declined")
    )
}

#[derive(Clone)]
struct Request {
    owner: Weak<Mutex<Sources>>,
    thread: String,
    grant: String,
    hint: String,
    expires: Instant,
}

#[derive(Default)]
pub(super) struct Book {
    host: Host,
    pending: Mutex<HashMap<Uuid, Request>>,
}

impl Book {
    pub(super) fn close(&self) {
        self.host.close();
        self.pending.lock().clear();
    }

    fn requests(&self) -> parking_lot::MutexGuard<'_, HashMap<Uuid, Request>> {
        let mut requests = self.pending.lock();
        requests.retain(|_, r| {
            r.expires > Instant::now() && r.owner.upgrade().is_some_and(|s| !s.lock().closed)
        });
        requests
    }
}

pub(super) fn definitions() -> impl Iterator<Item = Value> {
    let id = json!({"type":"string","format":"uuid"});
    [
        (LIST,"List environments linked to this CLI session and check their status.",json!({}),json!([])),
        (LINK,"Ask the user to link a machine in Kivio Agent settings. Returns pending. Only the user supplies the private invitation and tunnel port.",json!({"hint":{"type":"string","maxLength":120}}),json!([])),
        (UNLINK,"Forget one linked environment and revoke its access when it is reachable.",json!({"environment_id":id}),json!(["environment_id"])),
    ].into_iter().map(|(name,description,properties,required)| json!({"name":name,"description":description,"inputSchema":{"type":"object","properties":properties,"required":required,"additionalProperties":false}}))
}

fn peer_catalog(name: &str) -> bool {
    matches!(
        name,
        "orchestrator_capabilities" | "kivio_project_list" | "kivio_project_read"
    )
}

pub(super) fn handles(name: &str, args: &Value) -> bool {
    matches!(name, LIST | LINK | UNLINK)
        || peer_catalog(name) && args.get("environment_id").is_some()
        || name == "delegate_task" && args.get("target").is_some()
        || matches!(
            name,
            "task_status"
                | "task_cancel"
                | "kivio_thread_read"
                | "kivio_thread_wait"
                | "kivio_thread_interrupt"
        ) && ["task_id", "thread_id"]
            .iter()
            .any(|k| args[k].as_str().is_some_and(|id| id.starts_with("peer:")))
}

fn uuid(value: &Value) -> Result<Uuid, String> {
    value
        .as_str()
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| "Expected an environment or task ID".into())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RemoteTarget {
    environment_id: Uuid,
    #[serde(flatten)]
    route: PeerRoute,
}

#[derive(Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PeerRoute {
    #[serde(skip_serializing_if = "Option::is_none")]
    agent: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    provider_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reasoning: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    project_id: Option<String>,
}
impl PeerRoute {
    fn is_default(&self) -> bool {
        self == &Self::default()
    }
    fn validate(&self) -> bool {
        [
            &self.agent,
            &self.model,
            &self.provider_id,
            &self.project_id,
        ]
        .into_iter()
        .flatten()
        .all(|s| !s.trim().is_empty() && s.len() <= 256)
            && self
                .reasoning
                .as_deref()
                .is_none_or(|s| !s.trim().is_empty() && s.len() <= 64)
    }
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RemoteTask {
    target: RemoteTarget,
    task: String,
    title: Option<String>,
    request_id: Option<String>,
    output_schema: Option<Value>,
    #[serde(rename = "wake_on_completion")]
    _wake_on_completion: Option<bool>,
}

fn remote_delegation_schema() -> Value {
    json!({
        "type":"object","additionalProperties":false,"required":["target","task"],
        "properties":{
            "target":{"type":"object","additionalProperties":false,"required":["environment_id"],"properties":{"environment_id":{"type":"string","format":"uuid"},"agent":{"type":"string","maxLength":256},"model":{"type":"string","maxLength":256},"provider_id":{"type":"string","maxLength":256},"reasoning":{"type":"string","maxLength":64},"project_id":{"type":"string","maxLength":256}}},
            "task":{"type":"string","minLength":1,"maxLength":16384,"description":"Task prompt, at most 16 KiB."},
            "title":{"type":"string","minLength":1,"maxLength":200},
            "request_id":{"type":"string","minLength":1,"maxLength":128},
            "wake_on_completion":{"type":"boolean"},
            "output_schema":{"type":"object","description":"JSON Schema of up to 8 KiB. The target user reviews it with the prompt. The child submits a matching JSON result of up to 32 KiB using kivio_submit_output; read output with task_status."}
        }
    })
}

pub(super) fn include_peer_targets(
    mut definition: Value,
    can_link: bool,
    client: &super::ChatMcpClient,
) -> Value {
    if can_link && definition["name"].as_str().is_some_and(peer_catalog) {
        definition["inputSchema"]["properties"]["environment_id"] = json!({"type":"string","format":"uuid","description":"Query a linked environment instead of this machine."});
    }
    if definition["name"] == "delegate_task" {
        if !can_link {
            return definition;
        }
        let mut remote = remote_delegation_schema();
        if matches!(
            client,
            super::ChatMcpClient::Antigravity | super::ChatMcpClient::Dsh
        ) {
            // Antigravity adds toolSummary to the root before validating direct calls;
            // dsh requires an object root without combining `type: "object"` and `oneOf`.
            definition["inputSchema"]["properties"]["target"] =
                remote["properties"]["target"].take();
        } else {
            let local = definition["inputSchema"].take();
            definition["inputSchema"] = json!({"type":"object","oneOf":[local,remote]});
        }
        let local_help = definition["description"].as_str().unwrap_or_default();
        definition["description"]=json!(format!("{local_help} For a linked environment pass target.environment_id with task, optional title, request_id, wake_on_completion and output_schema. Optional target.agent, target.provider_id, target.model, target.reasoning and target.project_id select the remote runtime, effort and project for review."));
    }
    definition
}

async fn dispatch(outgoing: &Outgoing, name: &str, args: &Value) -> Result<Value, String> {
    if peer_catalog(name) {
        let environment = uuid(&args["environment_id"])?;
        let mut arguments = args.clone();
        arguments
            .as_object_mut()
            .ok_or("Invalid catalog query")?
            .remove("environment_id");
        let link = outgoing.link(environment)?;
        let result = link
            .connection
            .post(&Action::Catalog {
                name: name.into(),
                arguments,
            })
            .await?;
        outgoing.link(environment)?;
        return Ok(result);
    }
    let (environment, action) = match name {
        "delegate_task" => {
            validate_arguments(&remote_delegation_schema(), args)?;
            let task: RemoteTask = serde_json::from_value(args.clone())
                .map_err(|_| "Invalid arguments for linked-environment delegation")?;
            (
                task.target.environment_id,
                Action::Delegate {
                    route: task.target.route,
                    task: task.task,
                    title: task.title,
                    request_id: task.request_id,
                    output_schema: task.output_schema,
                },
            )
        }
        "task_status"
        | "task_cancel"
        | "kivio_thread_read"
        | "kivio_thread_wait"
        | "kivio_thread_interrupt" => {
            let mut options = args
                .as_object()
                .cloned()
                .ok_or("Expected peer task arguments")?;
            let key = match name {
                "task_status" | "task_cancel" => "task_id",
                "kivio_thread_wait" if options.contains_key("task_id") => "task_id",
                _ => "thread_id",
            };
            let handle = options
                .remove(key)
                .ok_or("Expected a linked thread or task ID")?;
            let mut parts = handle.as_str().unwrap_or_default().split(':');
            let (Some("peer"), Some(env), Some(task), None) =
                (parts.next(), parts.next(), parts.next(), parts.next())
            else {
                return Err("Invalid remote task ID".into());
            };
            let id = task.parse().map_err(|_| "Invalid remote task ID")?;
            let action = match name {
                "task_status" if options.is_empty() => Action::Status { id },
                "task_cancel" | "kivio_thread_interrupt" if options.is_empty() => {
                    Action::Cancel { id }
                }
                "kivio_thread_read"
                    if options.keys().all(|s| {
                        matches!(
                            s.as_str(),
                            "limit"
                                | "before_id"
                                | "after_id"
                                | "item_id"
                                | "tool_offset"
                                | "text_offset"
                                | "view"
                        )
                    }) =>
                {
                    Action::Read {
                        id,
                        options: Value::Object(options),
                    }
                }
                "kivio_thread_wait" => {
                    let timeout_ms = options
                        .remove("timeout_ms")
                        .map(|v| {
                            v.as_u64()
                                .filter(|ms| (1..=60_000).contains(ms))
                                .ok_or("Invalid timeout_ms")
                        })
                        .transpose()?
                        .unwrap_or(10_000);
                    if !options.is_empty() {
                        return Err("Unexpected remote wait options".into());
                    }
                    Action::Wait { id, timeout_ms }
                }
                _ => return Err("Unsupported options for this peer operation".into()),
            };
            (env.parse().map_err(|_| "Invalid environment ID")?, action)
        }
        _ => return Err("Unsupported peer operation".into()),
    };
    let link = outgoing.link(environment)?;
    let mut result = link.connection.post(&action).await?;
    outgoing.link(environment)?;
    let task = uuid(&result["id"])?;
    if name != "delegate_task" && terminal(&result) {
        if let Some(jobs) = outgoing.0.lock().waiting.get_mut(&environment) {
            jobs.remove(&task);
        }
    }
    result["id"] = json!(format!("peer:{environment}:{task}"));
    result["thread_id"] = result["id"].clone();
    result["environment_id"] = json!(environment);
    Ok(result)
}

pub(super) async fn call(
    app: &AppHandle,
    source: &str,
    grant: Option<&str>,
    outgoing: &Outgoing,
    name: &str,
    args: &Value,
) -> Result<Value, String> {
    let thread = workspace_source(app, source, grant, true)?;
    if app.state::<OrchestrationQueue>().owner(source).is_some() {
        return Err("Only a top-level CLI conversation can link to another environment".into());
    }
    if let Some(def) = definitions().find(|d| d["name"] == name) {
        validate_arguments(&def["inputSchema"], args)?;
    }
    let server = app.state::<KivioServer>();
    let state = &server
        .server
        .get()
        .ok_or("Kivio-server is unavailable")?
        .owner
        .state;
    match name {
        LINK => {
            let mut requests = state.peers.requests();
            let owner = Arc::downgrade(&outgoing.0);
            let id = if let Some((id, _)) = requests.iter().find(|(_, r)| r.owner.ptr_eq(&owner)) {
                *id
            } else {
                if requests.len() >= MAX_LINKS || outgoing.0.lock().links.len() >= MAX_LINKS {
                    return Err("Environment link capacity reached".into());
                }
                let id = Uuid::new_v4();
                requests.insert(
                    id,
                    Request {
                        owner,
                        thread: thread.id,
                        grant: grant.ok_or("Missing chat grant")?.into(),
                        hint: args["hint"].as_str().unwrap_or_default().into(),
                        expires: Instant::now() + INVITE_TTL,
                    },
                );
                let _ = app.emit_to("chat", "kivio-peer-review", "link");
                id
            };
            Ok(
                json!({"status":"pending","request_id":id,"instructions":"Open Settings > Kivio Agent > Linked environments within five minutes."}),
            )
        }
        LIST => {
            let links = outgoing.0.lock().links.clone();
            let links = futures::future::join_all(links.into_iter().map(|(id, link)| async move {
                let status = if link.expires <= Instant::now() {
                    "expired"
                } else if link.connection.post(&Action::Ping).await.is_ok() {
                    "online"
                } else {
                    "unavailable"
                };
                json!({"environment_id":id,"name":link.name,"status":status,"approved_task":link.repeatable_task})
            }))
            .await;
            Ok(json!({"environments":links}))
        }
        UNLINK => {
            let id = uuid(&args["environment_id"])?;
            let link = outgoing
                .0
                .lock()
                .links
                .remove(&id)
                .ok_or("Unknown linked environment")?;
            Ok(
                json!({"unlinked":id,"target_revoked":link.connection.post(&Action::Unlink).await.is_ok()}),
            )
        }
        _ => {
            if name == "delegate_task" {
                app.state::<OrchestrationQueue>()
                    .check_delegation_depth(app, source)?;
            }
            let receipt = dispatch(outgoing, name, args).await?;
            if name == "delegate_task" && args["wake_on_completion"] != false {
                let env = uuid(&receipt["environment_id"])?;
                let id = receipt["id"]
                    .as_str()
                    .and_then(|s| s.split(':').next_back())
                    .and_then(|s| s.parse().ok())
                    .ok_or("Invalid peer task receipt")?;
                outgoing.watch(app, source, grant.ok_or("Missing CLI scope")?, env, id);
            }
            Ok(receipt)
        }
    }
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum SettingsAction {
    List,
    Targets,
    Invite {
        thread: String,
        repeatable_task: Option<String>,
    },
    Connect {
        request_id: Uuid,
        invitation: String,
        port: Option<u16>,
    },
    Dismiss {
        request_id: Uuid,
    },
    Revoke {
        id: Uuid,
    },
    Decide {
        link_id: Uuid,
        task_id: Uuid,
        approve: bool,
    },
}

async fn connect(
    book: &Book,
    app: &AppHandle,
    request_id: Uuid,
    invitation: &str,
    local: Option<u16>,
) -> Result<Value, String> {
    let request = book
        .requests()
        .get(&request_id)
        .cloned()
        .ok_or("Link request expired")?;
    workspace_source(app, &request.thread, Some(&request.grant), true)?;
    let (id, linked) = redeem(invitation, local).await?;
    let accepted = book
        .requests()
        .remove(&request_id)
        .and_then(|r| r.owner.upgrade())
        .is_some_and(|owner| {
            let mut src = owner.lock();
            if src.closed || src.links.len() >= MAX_LINKS {
                return false;
            }
            src.links.insert(id, linked.clone());
            true
        });
    if !accepted {
        let _ = linked.connection.post(&Action::Unlink).await;
        return Err("The source CLI session or request expired".into());
    }
    let notice =
        format!("The user linked environment {id}. Use kivio_environment_links to check it.");
    let notified = orchestration::enqueue_workspace_event(
        app,
        &request.thread,
        &request.grant,
        &notice,
        &request_id.to_string(),
    )
    .await
    .is_ok();
    Ok(json!({"linked":id,"notified":notified}))
}

async fn redeem(invitation: &str, local: Option<u16>) -> Result<(Uuid, Linked), String> {
    let mut parts = invitation.trim().split('.');
    let (Some("kivio1"), Some(port), Some(token), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err("Invalid Kivio invitation".into());
    };
    let target_port = port
        .parse::<u16>()
        .ok()
        .filter(|p| *p != 0)
        .ok_or("Invalid target port")?;
    if token.len() != 43
        || !token
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        || local == Some(0)
    {
        return Err("Invalid invitation or tunnel port".into());
    }
    let mut connection = Connection {
        port: local.unwrap_or(target_port),
        target_port,
        token: token.into(),
    };
    let result = connection.post(&Action::Pair).await?;
    let id = uuid(&result["id"])?;
    connection.token = result["token"]
        .as_str()
        .filter(|v| v.len() == 43)
        .ok_or("Invalid peer credential")?
        .into();
    let name = result["name"]
        .as_str()
        .ok_or("Invalid peer name")?
        .chars()
        .take(200)
        .collect();
    Ok((
        id,
        Linked {
            connection,
            name,
            repeatable_task: result["repeatable_task"]
                .as_str()
                .filter(|text| text.len() <= 16 * 1024)
                .map(str::to_owned),
            expires: Instant::now() + SESSION_TTL,
        },
    ))
}

#[tauri::command]
pub(crate) async fn kivio_peer_settings(
    app: AppHandle,
    window: tauri::WebviewWindow,
    action: SettingsAction,
) -> Result<Value, String> {
    if window.label() != "chat" {
        return Err("Open Kivio Agent settings in the main window".into());
    }
    if matches!(action, SettingsAction::Targets) {
        use crate::chat::repository::{repository, repository_error};
        let items = repository(&app)
            .list(&app, 0, 200, None, None, None)
            .await
            .map_err(repository_error)?;
        let queue = app.state::<OrchestrationQueue>();
        let targets: Vec<_> = items
            .into_iter()
            .filter(|t| !t.archived && !t.agent_runtime.is_chat() && queue.owner(&t.id).is_none())
            .map(|t| json!({"id":t.id,"name":t.title}))
            .collect();
        return Ok(json!({"targets":targets}));
    }
    let owner = app.state::<KivioServer>();
    if matches!(action, SettingsAction::List) && owner.server.get().is_none() {
        return Ok(json!({"incoming":[],"requests":[]}));
    }
    let server = owner.running().await?;
    let state: &ServerState<AppBackend> = &server.owner.state;
    let book = &state.peers;
    match action {
        SettingsAction::Targets => unreachable!(),
        SettingsAction::List => {
            let requests: Vec<_> = book
                .requests()
                .iter()
                .map(|(id, r)| json!({"id":id,"thread":r.thread,"hint":r.hint}))
                .collect();
            Ok(json!({"requests":requests,"incoming":book.host.views().await}))
        }
        SettingsAction::Invite {
            thread,
            repeatable_task,
        } => {
            let grant = orchestration::credential_grant(&app, &thread)
                .ok_or("Choose a writable conversation")?;
            let anchor = workspace_source(&app, &thread, Some(&grant), true)?;
            let queue = app.state::<OrchestrationQueue>();
            if queue.owner(&thread).is_some() {
                return Err("Choose a top-level conversation".into());
            }
            queue.check_delegation_depth(&app, &thread)?;
            book.host.invite(
                &state.host,
                Anchor::Conversation {
                    app: app.clone(),
                    thread,
                    grant,
                    name: anchor.title,
                },
                repeatable_task,
            )
        }
        SettingsAction::Connect {
            request_id,
            invitation,
            port,
        } => connect(book, &app, request_id, &invitation, port).await,
        SettingsAction::Dismiss { request_id } => {
            Ok(json!({"dismissed":book.requests().remove(&request_id).is_some()}))
        }
        SettingsAction::Revoke { id } => Ok(json!({"revoked":book.host.revoke(id)})),
        SettingsAction::Decide {
            link_id,
            task_id,
            approve,
        } => book.host.decide(link_id, task_id, approve).await,
    }
}
