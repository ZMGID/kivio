use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Weak},
    time::Duration,
};

use chrono::Utc;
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
use crate::peer_handoff::{
    self, assert_not_fenced, ensure_service, format_rfc3339_ms, peer_http_client,
    probe_timeout_for_url, resolve_fencing_origin_in_app, scoped_idempotency_key,
    spawn_event_driven_task_watcher, AuthenticatedIncomingLink, LinkedSenderThread,
    PeerAccessLevel, PeerLinkCreateInput, PeerThreadStreamItem, LINK_EXPIRES_AT_HEADER,
    LINK_LABEL_HEADER, MODE_LIMIT_HEADER, SENDER_THREAD_HEADER,
};

mod host;
pub(super) use host::endpoint;
use host::{Anchor, Host};
#[cfg(test)]
mod tests;

pub(super) const PATH: &str = "/peer/v1";
pub(super) const SUBPATH_PREFIX: &str = "/peer/v1/";
const INVITE_TTL: Duration = Duration::from_secs(300);
/// 30-day sliding TTL for paired peer sessions.
const SESSION_TTL: Duration = Duration::from_secs(30 * 24 * 3600);
const MAX_LINKS: usize = 32;
const LIST: &str = "kivio_environment_links";
const LINK: &str = "kivio_environment_link";
const UNLINK: &str = "kivio_environment_unlink";

fn secret() -> String {
    peer_handoff::store::generate_secret_token()
}

#[derive(Clone)]
struct Connection {
    port: u16,
    target_port: u16,
    token: String,
}

impl Connection {
    async fn post(&self, action: &Action) -> Result<Value, String> {
        self.post_with_headers(action, None, None).await
    }

    async fn post_with_headers(
        &self,
        action: &Action,
        mode_limit: Option<PeerAccessLevel>,
        sender_thread: Option<&LinkedSenderThread>,
    ) -> Result<Value, String> {
        let base = format!("http://127.0.0.1:{}", self.port);
        let client = peer_http_client(&base);
        let timeout = if matches!(action, Action::Wait { .. } | Action::Catalog { .. }) {
            Duration::from_secs(65)
        } else {
            Duration::from_secs(15)
        };
        let mut req = client
            .post(format!("{base}{PATH}"))
            .header("host", format!("127.0.0.1:{}", self.target_port))
            .bearer_auth(&self.token)
            .timeout(timeout);
        if let Some(limit) = mode_limit {
            req = req.header(MODE_LIMIT_HEADER, limit.as_str());
        }
        if let Some(sender) = sender_thread {
            req = req.header(SENDER_THREAD_HEADER, sender.encode_header());
        }
        let mut response = req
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

    /// Subscribes to `/peer/v1/thread-stream?thread=<job>` over the loopback peer connection,
    /// returning immediately when a terminal status arrives instead of blind 2s polling.
    async fn wait_sse_terminal(&self, job: Uuid) -> Result<Option<String>, bool> {
        let base = format!("http://127.0.0.1:{}", self.port);
        let client = peer_http_client(&base);
        let resp = tokio::time::timeout(
            Duration::from_secs(5),
            client
                .get(format!("{base}{PATH}/thread-stream?thread={job}"))
                .header("host", format!("127.0.0.1:{}", self.target_port))
                .header("accept", "text/event-stream")
                .bearer_auth(&self.token)
                .send(),
        )
        .await
        .map_err(|_| false)?
        .map_err(|_| false)?;

        let status_code = resp.status().as_u16();
        if status_code == 401 || status_code == 410 {
            return Err(true);
        }
        if status_code != 200 {
            return Err(false);
        }

        let mut resp = resp;
        let mut buf = Vec::new();
        loop {
            match tokio::time::timeout(
                peer_handoff::DEFAULT_SILENT_STREAM_TIMEOUT,
                resp.chunk(),
            )
            .await
            {
                Ok(Ok(Some(chunk))) => {
                    buf.extend_from_slice(&chunk);
                    while let Some(pos) = buf.windows(2).position(|w| w == b"\n\n") {
                        let block: Vec<u8> = buf.drain(..pos + 2).collect();
                        let text = String::from_utf8_lossy(&block[..pos]);
                        let mut event_type = "";
                        let mut data_lines = Vec::new();
                        for line in text.lines() {
                            let line = line.trim_end_matches('\r');
                            if let Some(ev) = line.strip_prefix("event:") {
                                event_type = ev.trim();
                            } else if let Some(d) = line.strip_prefix("data:") {
                                data_lines.push(d.trim_start());
                            }
                        }
                        if event_type == "thread" || event_type.is_empty() {
                            let payload = data_lines.join("\n");
                            if let Ok(item) =
                                serde_json::from_str::<PeerThreadStreamItem>(&payload)
                            {
                                if let Some(term) = item.terminal_status() {
                                    return Ok(Some(term.to_owned()));
                                }
                            }
                        }
                    }
                }
                _ => return Ok(None),
            }
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub(crate) enum Action {
    Pair {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pairing_code: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        client_environment_id: Option<Uuid>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        client_label: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        requested_access: Option<PeerAccessLevel>,
    },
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
    waiting: HashMap<(Uuid, Uuid), ()>,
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
        // Note: Persistent links in `kivio_link/peers.json` survive CLI session restarts!
        // Only ephemeral loopback session links owned directly by `Outgoing` are unlinked on CLI drop.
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

    /// Event-driven completion watcher using `PeerThreadRelay` SSE streaming with clean
    /// status-check fallback (replacing the legacy 2-second blind polling loop).
    fn watch(&self, app: &AppHandle, source: &str, grant: &str, environment: Uuid, job: Uuid) {
        {
            let mut state = self.0.lock();
            if state.closed {
                return;
            }
            let has_local = state.links.contains_key(&environment);
            let has_persistent = ensure_service(app)
                .ok()
                .and_then(|svc| svc.store().get_outgoing(environment))
                .is_some();
            if !has_local && !has_persistent {
                return;
            }
            if state.waiting.contains_key(&(environment, job)) {
                return;
            }
            state.waiting.insert((environment, job), ());
        }

        let outgoing = self.clone();
        let (app_clone, source_owned, grant_owned) =
            (app.clone(), source.to_owned(), grant.to_owned());

        // If backed by a persistent multi-route `PeerHandoffService` link, use `spawn_event_driven_task_watcher`.
        if outgoing.link(environment).is_err() {
            if let Ok(svc) = ensure_service(app) {
                let relay = svc.relay_client().clone();
                let store = svc.store().clone();
                let outgoing_check = outgoing.clone();
                let outgoing_done = outgoing.clone();
                let fallback_store = store.clone();
                spawn_event_driven_task_watcher(
                    relay,
                    environment,
                    job.to_string(),
                    move || {
                        let store = fallback_store.clone();
                        let outgoing_check = outgoing_check.clone();
                        async move {
                            if outgoing_check.0.lock().closed
                                || !outgoing_check
                                    .0
                                    .lock()
                                    .waiting
                                    .contains_key(&(environment, job))
                            {
                                return Err(true);
                            }
                            match post_persistent_peer_action(
                                &store,
                                environment,
                                &Action::Status { id: job },
                                None,
                                None,
                            )
                            .await
                            {
                                Ok(res) => Ok(res["status"].as_str().map(str::to_owned)),
                                Err(e) if e.contains("HTTP 401") || e.contains("HTTP 403") || e.contains("expired") => {
                                    Err(true)
                                }
                                Err(_) => Ok(None),
                            }
                        }
                    },
                    move |_term_status| async move {
                        let still_waiting = outgoing_done
                            .0
                            .lock()
                            .waiting
                            .remove(&(environment, job))
                            .is_some();
                        if !still_waiting {
                            return;
                        }
                        let handle = format!("peer:{environment}:{job}");
                        let notice = format!(
                            "Delegated task {handle} has ended. Read task_status for the result."
                        );
                        let _ = orchestration::enqueue_workspace_event(
                            &app_clone,
                            &source_owned,
                            &grant_owned,
                            &notice,
                            &handle,
                        )
                        .await;
                    },
                );
                return;
            }
        }

        // Loopback link: stream SSE `/peer/v1/thread-stream` first, with clean status fallback.
        tauri::async_runtime::spawn(async move {
            let mut backoff = Duration::from_millis(250);
            loop {
                let is_still_waiting = outgoing
                    .0
                    .lock()
                    .waiting
                    .contains_key(&(environment, job));
                if !is_still_waiting {
                    break;
                }
                let Ok(link) = outgoing.link(environment) else {
                    outgoing.0.lock().waiting.remove(&(environment, job));
                    break;
                };

                // First check current status or subscribe via real-time SSE stream.
                let mut reached_terminal = false;
                match link.connection.wait_sse_terminal(job).await {
                    Ok(Some(_term)) => reached_terminal = true,
                    Err(true) => {
                        outgoing.0.lock().waiting.remove(&(environment, job));
                        break;
                    }
                    _ => {}
                }

                if !reached_terminal {
                    match link.connection.post(&Action::Status { id: job }).await {
                        Ok(result) if terminal(&result) => reached_terminal = true,
                        Err(error)
                            if error.ends_with("HTTP 401") || error.ends_with("HTTP 410") =>
                        {
                            outgoing.0.lock().waiting.remove(&(environment, job));
                            break;
                        }
                        _ => {}
                    }
                }

                if reached_terminal {
                    let pending = outgoing
                        .0
                        .lock()
                        .links
                        .get(&environment)
                        .is_some_and(|l| l.expires > Instant::now())
                        && outgoing
                            .0
                            .lock()
                            .waiting
                            .contains_key(&(environment, job));
                    if pending {
                        let handle = format!("peer:{environment}:{job}");
                        let notice = format!(
                            "Delegated task {handle} has ended. Read task_status for the result."
                        );
                        if orchestration::enqueue_workspace_event(
                            &app_clone,
                            &source_owned,
                            &grant_owned,
                            &notice,
                            &handle,
                        )
                        .await
                        .is_ok()
                        {
                            outgoing.0.lock().waiting.remove(&(environment, job));
                            break;
                        }
                    } else {
                        break;
                    }
                }

                tokio::time::sleep(backoff).await;
                backoff = (backoff * 2).min(Duration::from_secs(2));
            }
        });
    }
}

async fn post_persistent_peer_action(
    store: &peer_handoff::PeerLinkStore,
    environment_id: Uuid,
    action: &Action,
    mode_limit: Option<PeerAccessLevel>,
    sender_thread: Option<&LinkedSenderThread>,
) -> Result<Value, String> {
    let resolved = store.resolve(environment_id).await.map_err(|e| e.message)?;
    let client = peer_http_client(&resolved.url);
    let timeout = if matches!(action, Action::Wait { .. } | Action::Catalog { .. }) {
        Duration::from_secs(65)
    } else {
        probe_timeout_for_url(&resolved.url).max(Duration::from_secs(15))
    };
    let self_label_enc = percent_encoding::utf8_percent_encode(
        &store.label(),
        percent_encoding::NON_ALPHANUMERIC,
    )
    .to_string();

    let mut req = client
        .post(format!("{}{PATH}", resolved.url))
        .bearer_auth(&resolved.token)
        .header(LINK_LABEL_HEADER, self_label_enc)
        .timeout(timeout);
    if let Some(limit) = mode_limit {
        req = req.header(MODE_LIMIT_HEADER, limit.as_str());
    }
    if let Some(sender) = sender_thread {
        req = req.header(SENDER_THREAD_HEADER, sender.encode_header());
    }

    let mut response = req.json(action).send().await.map_err(|e| {
        let msg = format!("Could not reach {}: {e}", resolved.link.label);
        store.record_outgoing_outcome(environment_id, Some(msg.clone()));
        msg
    })?;

    if !response.status().is_success() {
        let code = response.status().as_u16();
        let err_msg = format!("The linked environment returned HTTP {code}");
        store.record_outgoing_outcome(environment_id, Some(err_msg.clone()));
        return Err(err_msg);
    }

    store.record_outgoing_outcome(environment_id, None);
    store.record_outgoing_expiry_header(
        environment_id,
        response
            .headers()
            .get(LINK_EXPIRES_AT_HEADER)
            .and_then(|v| v.to_str().ok()),
    );

    let mut body = Vec::new();
    while let Some(bytes) = response
        .chunk()
        .await
        .map_err(|_| "Incomplete peer response")?
    {
        if body.len() + bytes.len() > 512 * 1024 {
            return Err("Peer response is too large".into());
        }
        body.extend_from_slice(&bytes);
    }
    serde_json::from_slice(&body).map_err(|_| "Invalid peer response".into())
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
    pub(super) host: Host,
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
        (LIST,"List environments linked to this host or CLI session and check their reachability.",json!({}),json!([])),
        (LINK,"Ask the user to link a machine in Kivio settings. Returns pending.",json!({"hint":{"type":"string","maxLength":120}}),json!([])),
        (UNLINK,"Forget one linked environment immediately and revoke its session on the peer when reachable.",json!({"environment_id":id}),json!(["environment_id"])),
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

#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PeerRoute {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
}

impl PeerRoute {
    pub(crate) fn is_default(&self) -> bool {
        self == &Self::default()
    }
    pub(crate) fn validate(&self) -> bool {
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
            definition["inputSchema"]["properties"]["target"] =
                remote["properties"]["target"].take();
        } else {
            let local = definition["inputSchema"].take();
            definition["inputSchema"] = json!({"type":"object","oneOf":[local,remote]});
        }
        let local_help = definition["description"].as_str().unwrap_or_default();
        definition["description"] = json!(format!("{local_help} For a linked environment pass target.environment_id with task, optional title, request_id, wake_on_completion and output_schema. Optional target.agent, target.provider_id, target.model, target.reasoning and target.project_id select the remote runtime, effort and project for review."));
    }
    definition
}

fn build_action(
    name: &str,
    args: &Value,
    request_namespace: Option<&str>,
) -> Result<(Uuid, Action), String> {
    if peer_catalog(name) {
        let environment = uuid(&args["environment_id"])?;
        let mut arguments = args.clone();
        arguments
            .as_object_mut()
            .ok_or("Invalid catalog query")?
            .remove("environment_id");
        return Ok((
            environment,
            Action::Catalog {
                name: name.into(),
                arguments,
            },
        ));
    }
    match name {
        "delegate_task" => {
            validate_arguments(&remote_delegation_schema(), args)?;
            let task: RemoteTask = serde_json::from_value(args.clone())
                .map_err(|_| "Invalid arguments for linked-environment delegation")?;
            let namespaced_req = match (request_namespace, task.request_id) {
                (Some(ns), Some(req)) => Some(scoped_idempotency_key(ns, &req)),
                (None, req) => req,
                (Some(_), None) => None,
            };
            Ok((
                task.target.environment_id,
                Action::Delegate {
                    route: task.target.route,
                    task: task.task,
                    title: task.title,
                    request_id: namespaced_req,
                    output_schema: task.output_schema,
                },
            ))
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
            Ok((env.parse().map_err(|_| "Invalid environment ID")?, action))
        }
        _ => Err("Unsupported peer operation".into()),
    }
}

async fn dispatch(outgoing: &Outgoing, name: &str, args: &Value) -> Result<Value, String> {
    let (environment, action) = build_action(name, args, None)?;
    let link = outgoing.link(environment)?;
    let mut result = link.connection.post(&action).await?;
    outgoing.link(environment)?;
    if peer_catalog(name) {
        return Ok(result);
    }
    let task = uuid(&result["id"])?;
    if name != "delegate_task" && terminal(&result) {
        outgoing.0.lock().waiting.remove(&(environment, task));
    }
    result["id"] = json!(format!("peer:{environment}:{task}"));
    result["thread_id"] = result["id"].clone();
    result["environment_id"] = json!(environment);
    Ok(result)
}

async fn dispatch_with_app(
    app: &AppHandle,
    source_thread: &crate::chat::Conversation,
    outgoing: &Outgoing,
    name: &str,
    args: &Value,
) -> Result<Value, String> {
    let mode_limit = infer_caller_mode_limit(app, source_thread);
    let svc_opt = ensure_service(app).ok();
    let env_candidate = if peer_catalog(name) {
        uuid(&args["environment_id"]).ok()
    } else if name == "delegate_task" {
        uuid(&args["target"]["environment_id"]).ok()
    } else {
        ["task_id", "thread_id"]
            .iter()
            .find_map(|k| args[k].as_str())
            .and_then(|s| s.strip_prefix("peer:"))
            .and_then(|rest| rest.split(':').next())
            .and_then(|e| e.parse::<Uuid>().ok())
    };

    // Prefer session-scoped loopback link if explicitly paired for this session, otherwise use
    // durable multi-route `PeerHandoffService` (`kivio_link/peers.json`).
    if let Some(env_id) = env_candidate {
        if outgoing.link(env_id).is_err() {
            if let Some(svc) = svc_opt.filter(|s| s.store().get_outgoing(env_id).is_some()) {
                let ns = format!("thread:{}", source_thread.id);
                let (environment, action) = build_action(name, args, Some(&ns))?;
                let sender = LinkedSenderThread {
                    environment_id: svc.store().environment_id().to_string(),
                    thread_id: source_thread.id.clone(),
                    title: source_thread.title.clone(),
                };
                let mut result = post_persistent_peer_action(
                    svc.store(),
                    environment,
                    &action,
                    Some(mode_limit),
                    Some(&sender),
                )
                .await?;
                if peer_catalog(name) {
                    return Ok(result);
                }
                let task = uuid(&result["id"])?;
                if name != "delegate_task" && terminal(&result) {
                    outgoing.0.lock().waiting.remove(&(environment, task));
                }
                result["id"] = json!(format!("peer:{environment}:{task}"));
                result["thread_id"] = result["id"].clone();
                result["environment_id"] = json!(environment);
                return Ok(result);
            }
        }
    }

    dispatch(outgoing, name, args).await
}

fn infer_caller_mode_limit(
    app: &AppHandle,
    thread: &crate::chat::Conversation,
) -> PeerAccessLevel {
    if orchestration::is_read_only(thread)
        || peer_handoff::thread_moved_to_in_app(app, &thread.id).is_some()
    {
        return PeerAccessLevel::ReadOnly;
    }
    if thread.agent_runtime.is_external() {
        return match thread.agent_runtime.external_sandbox.as_deref() {
            Some("plan" | "read-only" | "readonly" | "read_only") => PeerAccessLevel::ReadOnly,
            Some("workspace-write" | "sandbox" | "strict") => PeerAccessLevel::WorkspaceWrite,
            Some("default" | "acceptEdits" | "accept-edits" | "ask" | "auto") => {
                PeerAccessLevel::ApprovalRequired
            }
            _ => PeerAccessLevel::FullAccess,
        };
    }
    PeerAccessLevel::FullAccess
}

pub(super) async fn call(
    app: &AppHandle,
    source: &str,
    grant: Option<&str>,
    outgoing: &Outgoing,
    name: &str,
    args: &Value,
) -> Result<Value, String> {
    let thread = workspace_source(app, source, grant, !peer_catalog(name) && name != LIST)?;
    // Enforce `linkOrigin` fence: fenced peer-created conversations can NEVER use this host's peer links!
    let fencing_origin = resolve_fencing_origin_in_app(app, source)?;
    assert_not_fenced(
        fencing_origin.as_ref(),
        "use this environment's peer links or create chained environment links",
    )?;

    if app.state::<OrchestrationQueue>().owner(source).is_some() {
        return Err("Only a top-level conversation can link to another environment".into());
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
                json!({"status":"pending","request_id":id,"instructions":"Open Settings > Kivio Link & Environments within five minutes."}),
            )
        }
        LIST => {
            let session_links = outgoing.0.lock().links.clone();
            let mut environments = Vec::new();
            let mut seen = HashSet::new();

            for (id, link) in session_links {
                seen.insert(id);
                let status = if link.expires <= Instant::now() {
                    "expired"
                } else if link.connection.post(&Action::Ping).await.is_ok() {
                    "online"
                } else {
                    "unavailable"
                };
                environments.push(json!({
                    "environment_id": id,
                    "name": link.name,
                    "status": status,
                    "approved_task": link.repeatable_task,
                }));
            }

            // Include durable 30-day multi-route `PeerLinks` when linked directly for this conversation/host
            if !session_links_only_mode(app) {
                if let Ok(svc) = ensure_service(app) {
                    for summary in svc.store().list_outgoing().await {
                        if seen.insert(summary.link.environment_id) {
                            let status = match summary.status.as_str() {
                                "reachable" => "online",
                                "expired" => "expired",
                                _ => "unavailable",
                            };
                            environments.push(json!({
                                "environment_id": summary.link.environment_id,
                                "name": summary.link.label,
                                "label": summary.link.label,
                                "status": status,
                                "access": summary.link.access,
                                "urls": summary.link.urls,
                                "expiresAt": summary.link.expires_at,
                                "lastError": summary.link.last_error,
                                "approved_task": summary.link.repeatable_task,
                            }));
                        }
                    }
                }
            }
            Ok(json!({"environments": environments}))
        }
        UNLINK => {
            let id = uuid(&args["environment_id"])?;
            let removed_local = outgoing.0.lock().links.remove(&id);
            if let Some(link) = removed_local {
                let revoked = link.connection.post(&Action::Unlink).await.is_ok();
                return Ok(json!({"unlinked": id, "target_revoked": revoked}));
            }
            if let Ok(svc) = ensure_service(app) {
                let (removed, ended_there) = svc.store().unlink_outgoing(id).await?;
                if removed {
                    return Ok(json!({"unlinked": id, "target_revoked": ended_there}));
                }
            }
            Err("Unknown linked environment".into())
        }
        _ => {
            if name == "delegate_task" {
                app.state::<OrchestrationQueue>()
                    .check_delegation_depth(app, source)?;
            }
            let receipt = dispatch_with_app(app, &thread, outgoing, name, args).await?;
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

fn session_links_only_mode(app: &AppHandle) -> bool {
    // When running legacy per-credential isolation unit tests without a persisted `PeerHandoffService`
    // explicitly initialized, avoid leaking links across separate test credentials.
    app.try_state::<Arc<peer_handoff::PeerHandoffService>>()
        .is_none()
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub(crate) enum SettingsAction {
    List,
    Targets,
    Invite {
        #[serde(default)]
        thread: Option<String>,
        #[serde(default)]
        access: Option<PeerAccessLevel>,
        #[serde(default)]
        urls: Option<Vec<String>>,
        #[serde(default)]
        repeatable_task: Option<String>,
    },
    Link {
        url: String,
        #[serde(default)]
        alternate_urls: Vec<String>,
        pairing_code: String,
        #[serde(default)]
        access: Option<PeerAccessLevel>,
        #[serde(default)]
        expected_environment_id: Option<Uuid>,
        #[serde(default)]
        expected_label: Option<String>,
        #[serde(default)]
        request_id: Option<Uuid>,
    },
    Unlink {
        environment_id: Uuid,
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
    let result = connection
        .post(&Action::Pair {
            pairing_code: None,
            client_environment_id: None,
            client_label: None,
            requested_access: None,
        })
        .await?;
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
    action: SettingsAction,
) -> Result<Value, String> {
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

    let handoff_svc = ensure_service(&app)?;
    let owner = app.state::<KivioServer>();

    match action {
        SettingsAction::Targets => unreachable!(),
        SettingsAction::List => {
            let outgoing = handoff_svc.store().list_outgoing().await;
            let mut incoming = handoff_svc.store().incoming_views();
            let mut requests = Vec::new();
            if let Some(server) = owner.server.get() {
                let book = &server.owner.state.peers;
                requests.extend(
                    book.requests()
                        .iter()
                        .map(|(id, r)| json!({"id":id,"thread":r.thread,"hint":r.hint})),
                );
                incoming.extend(book.host.views().await);
            }
            Ok(json!({
                "requests": requests,
                "incoming": incoming,
                "outgoing": outgoing,
            }))
        }
        SettingsAction::Invite {
            thread,
            access,
            urls,
            repeatable_task,
        } => {
            // If `urls` or `access` is passed without requiring loopback-only `kivio1`, issue a
            // durable multi-route pairing invitation in `PeerHandoffService`.
            if urls.is_some() || thread.is_none() {
                let anchor_name = match &thread {
                    Some(tid) => {
                        let grant = orchestration::credential_grant(&app, tid)
                            .ok_or("Choose a writable conversation")?;
                        let anchor = workspace_source(&app, tid, Some(&grant), true)?;
                        let queue = app.state::<OrchestrationQueue>();
                        if queue.owner(tid).is_some() {
                            return Err("Choose a top-level conversation".into());
                        }
                        queue.check_delegation_depth(&app, tid)?;
                        anchor.title
                    }
                    None => handoff_svc.store().label(),
                };
                let mut resolved_urls = urls.unwrap_or_default();
                if resolved_urls.is_empty() {
                    if let Some(gw) =
                        app.try_state::<Arc<crate::remote_web::RemoteWebGateway>>()
                    {
                        if let Some(ep) = gw.kivio_link().connector().snapshot().endpoint {
                            if !ep.http_base_url.trim().is_empty() {
                                resolved_urls.push(ep.http_base_url);
                            }
                        }
                        let snap = gw.snapshot(chrono::Utc::now());
                        if snap.running {
                            if snap.config.bind_mode
                                == crate::remote_web::types::RemoteWebBindMode::Lan
                            {
                                for u in snap.network.lan_urls {
                                    if !resolved_urls.contains(&u) {
                                        resolved_urls.push(u);
                                    }
                                }
                            }
                            if !resolved_urls.contains(&snap.network.local_url) {
                                resolved_urls.push(snap.network.local_url);
                            }
                        }
                    }
                }
                let inv = handoff_svc.store().create_invite(
                    access.unwrap_or_default(),
                    thread,
                    anchor_name,
                    repeatable_task,
                    resolved_urls,
                )?;
                return Ok(json!({
                    "id": inv.invite_id,
                    "environmentId": handoff_svc.store().environment_id(),
                    "label": handoff_svc.store().label(),
                    "invitation": inv.code,
                    "urls": inv.urls,
                    "access": inv.access,
                    "expiresAt": format_rfc3339_ms(inv.expires_at_ms),
                }));
            }

            let thread = thread.ok_or("Choose a writable conversation")?;
            let server = owner.running().await?;
            let state: &ServerState<AppBackend> = &server.owner.state;
            let book = &state.peers;
            let grant = orchestration::credential_grant(&app, &thread)
                .ok_or("Choose a writable conversation")?;
            let anchor = workspace_source(&app, &thread, Some(&grant), true)?;
            let queue = app.state::<OrchestrationQueue>();
            if queue.owner(&thread).is_some() {
                return Err("Choose a top-level conversation".into());
            }
            queue.check_delegation_depth(&app, &thread)?;
            book.host.invite_with_access(
                &state.host,
                Anchor::Conversation {
                    app: app.clone(),
                    thread,
                    grant,
                    name: anchor.title,
                },
                repeatable_task,
                access.unwrap_or_default(),
            )
        }
        SettingsAction::Link {
            url,
            alternate_urls,
            pairing_code,
            access,
            expected_environment_id,
            expected_label,
            request_id,
        } => {
            let (record, already_linked) = handoff_svc
                .store()
                .link_peer(
                    PeerLinkCreateInput {
                        url,
                        alternate_urls,
                        pairing_code,
                        access: access.unwrap_or_default(),
                        expected_environment_id,
                        expected_label,
                    },
                    false,
                )
                .await
                .map_err(|e| e.message)?;

            let mut notified = false;
            if let (Some(req_id), Some(server)) = (request_id, owner.server.get()) {
                let pending_req = server.owner.state.peers.requests().remove(&req_id);
                if let Some(req) = pending_req {
                    let notice = format!(
                        "The user linked environment {} ({}). Use kivio_environment_links to inspect it.",
                        record.label, record.environment_id
                    );
                    notified = orchestration::enqueue_workspace_event(
                        &app,
                        &req.thread,
                        &req.grant,
                        &notice,
                        &req_id.to_string(),
                    )
                    .await
                    .is_ok();
                }
            }

            Ok(json!({
                "link": {
                    "environmentId": record.environment_id,
                    "label": record.label,
                    "urls": record.urls,
                    "access": record.access,
                    "status": "reachable",
                    "linkedAt": record.linked_at,
                    "expiresAt": record.expires_at,
                    "lastReachedAt": record.last_reached_at,
                    "lastError": record.last_error,
                },
                "alreadyLinked": already_linked,
                "notified": notified,
            }))
        }
        SettingsAction::Unlink { environment_id } => {
            let (removed, ended_there) = handoff_svc
                .store()
                .unlink_outgoing(environment_id)
                .await?;
            Ok(json!({ "removed": removed, "endedThere": ended_there }))
        }
        SettingsAction::Connect {
            request_id,
            invitation,
            port,
        } => {
            let server = owner.running().await?;
            connect(&server.owner.state.peers, &app, request_id, &invitation, port).await
        }
        SettingsAction::Dismiss { request_id } => {
            let Some(server) = owner.server.get() else {
                return Ok(json!({"dismissed": false}));
            };
            Ok(json!({"dismissed": server.owner.state.peers.requests().remove(&request_id).is_some()}))
        }
        SettingsAction::Revoke { id } => {
            let mut revoked = handoff_svc.store().revoke_incoming(id);
            if let Some(server) = owner.server.get() {
                revoked |= server.owner.state.peers.host.revoke(id);
            }
            Ok(json!({"revoked": revoked}))
        }
        SettingsAction::Decide {
            link_id,
            task_id,
            approve,
        } => {
            let server = owner.running().await?;
            server
                .owner
                .state
                .peers
                .host
                .decide(link_id, task_id, approve)
                .await
        }
    }
}

pub(super) fn resolve_host_job(
    book: &Book,
    link_id: Uuid,
    job_id: Uuid,
) -> Option<(Option<String>, String)> {
    book.host.resolve_job_sync(link_id, job_id)
}

pub(super) async fn dispatch_persistent_incoming_action(
    book: &Book,
    app: &AppHandle,
    admitted: AuthenticatedIncomingLink,
    payload: Value,
) -> Result<Value, String> {
    let action: Action =
        serde_json::from_value(payload).map_err(|_| "Invalid peer action payload")?;
    book.host.action_for_persistent(app, admitted, action).await
}
