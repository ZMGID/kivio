use super::*;
use crate::app_mcp::{one_header, same_secret, stopped, validate_request_origin, BODY_TIMEOUT};
use crate::chat::orchestration::Tool;
use axum::{
    body::{to_bytes, Body},
    http::{Method, Request, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use std::sync::atomic::{AtomicBool, Ordering};

pub(super) enum Anchor {
    Conversation {
        app: AppHandle,
        thread: String,
        grant: String,
        name: String,
    },
    #[cfg(test)]
    Fixture,
}

impl Anchor {
    fn name(&self) -> &str {
        match self {
            Self::Conversation { name, .. } => name,
            #[cfg(test)]
            Self::Fixture => "Test workspace",
        }
    }
    async fn call(
        &self,
        tool: Tool,
        args: Value,
        review: &orchestration::PeerApproval,
    ) -> Result<Value, String> {
        match self {
            Self::Conversation {
                app, thread, grant, ..
            } => {
                if matches!(tool, Tool::Read | Tool::Wait) {
                    workspace_source(app, thread, Some(grant), false)?;
                    return tool
                        .call(
                            app,
                            orchestration::Caller::Chat {
                                source: thread,
                                grant: Some(grant),
                            },
                            args,
                        )
                        .await;
                }
                tool.call_approved_peer_task(app, thread, grant, args, review)
                    .await
            }
            #[cfg(test)]
            Self::Fixture => Ok(match tool {
                Tool::Delegate => {
                    json!({"id":"local-job","thread_id":"local-child","status":"queued"})
                }
                Tool::Read => json!({"messages":[{"role":"assistant","text":"two-peer result"}]}),
                Tool::Wait => {
                    json!({"status":"completed","timed_out":false,"response":"two-peer result"})
                }
                Tool::TaskStatus => {
                    json!({"id":"local-job","status":"completed","response":"two-peer result"})
                }
                Tool::TaskCancel => json!({"id":"local-job","status":"cancelled"}),
                _ => return Err("Unsupported fixture action".into()),
            }),
        }
    }
}

struct Credential {
    token: String,
    paired: bool,
    expires: Instant,
}
struct Link {
    id: Uuid,
    anchor: Anchor,
    repeatable_task: Option<String>,
    credential: Mutex<Credential>,
    revoked: AtomicBool,
    tasks: tokio::sync::Mutex<HashMap<Uuid, Job>>,
}
impl Link {
    fn alive(&self) -> bool {
        !self.revoked.load(Ordering::Acquire) && self.credential.lock().expires > Instant::now()
    }
    fn require_active(&self) -> Result<(), String> {
        if self.alive() && self.credential.lock().paired {
            Ok(())
        } else {
            Err("Expired or revoked link".into())
        }
    }
}
struct Job {
    approval: orchestration::PeerApproval,
    route: PeerRoute,
    text: String,
    title: Option<String>,
    request: Option<String>,
    output_schema: Option<Value>,
    phase: Phase,
}
enum Phase {
    Review,
    Declined,
    Cancelled,
    Submitted { task: String, thread: String },
}
impl Phase {
    fn label(&self) -> &'static str {
        match self {
            Self::Review => "awaiting_approval",
            Self::Declined => "declined",
            Self::Cancelled => "cancelled",
            Self::Submitted { .. } => "submitted",
        }
    }
}

#[derive(Default)]
pub(super) struct Host(Mutex<HashMap<Uuid, Arc<Link>>>);
impl Host {
    fn links(&self) -> parking_lot::MutexGuard<'_, HashMap<Uuid, Arc<Link>>> {
        let mut links = self.0.lock();
        links.retain(|_, l| l.alive());
        links
    }
    pub(super) fn close(&self) {
        for (_, link) in self.0.lock().drain() {
            link.revoked.store(true, Ordering::Release);
        }
    }
    pub(super) fn invite(
        &self,
        host: &str,
        anchor: Anchor,
        repeatable_task: Option<String>,
    ) -> Result<Value, String> {
        if repeatable_task
            .as_ref()
            .is_some_and(|text| text.trim().is_empty() || text.len() > 16 * 1024)
        {
            return Err("Approved task must be 1 to 16384 bytes".into());
        }
        let mut links = self.links();
        if links.len() >= MAX_LINKS {
            return Err("Revoke an existing invitation or link first".into());
        }
        let port = host
            .strip_prefix("127.0.0.1:")
            .ok_or("Invalid peer listener")?;
        let id = Uuid::new_v4();
        let token = secret();
        let code = format!("kivio1.{port}.{token}");
        links.insert(
            id,
            Arc::new(Link {
                id,
                anchor,
                repeatable_task,
                credential: Mutex::new(Credential {
                    token,
                    paired: false,
                    expires: Instant::now() + INVITE_TTL,
                }),
                revoked: AtomicBool::new(false),
                tasks: Default::default(),
            }),
        );
        Ok(json!({"id":id,"invitation":code,"port":port}))
    }
    pub(super) fn revoke(&self, id: Uuid) -> bool {
        self.0.lock().remove(&id).is_some_and(|l| {
            l.revoked.store(true, Ordering::Release);
            true
        })
    }
    fn authorize(&self, authorization: &str) -> Option<Arc<Link>> {
        let token = authorization.strip_prefix("Bearer ")?;
        self.links()
            .values()
            .find(|l| same_secret(&l.credential.lock().token, token))
            .cloned()
    }
    pub(super) async fn views(&self) -> Vec<Value> {
        let links: Vec<_> = self.links().values().cloned().collect();
        let mut result = Vec::new();
        for link in links {
            let tasks = link
                .tasks
                .lock()
                .await
                .iter()
                .filter(|(_, j)| matches!(j.phase, Phase::Review))
                .map(|(id, j)| json!({"id":id,"title":j.title,"text":j.text,"output_schema":j.output_schema,"route":j.route,"execution":j.approval.details}))
                .collect::<Vec<_>>();
            result.push(json!({"id":link.id,"name":link.anchor.name(),"paired":link.credential.lock().paired,"repeatable_task":link.repeatable_task,"tasks":tasks}));
        }
        result
    }
    pub(super) async fn decide(
        &self,
        link_id: Uuid,
        id: Uuid,
        approve: bool,
    ) -> Result<Value, String> {
        let link = self.links().get(&link_id).cloned().ok_or("Link expired")?;
        let mut tasks = link.tasks.lock().await;
        link.require_active()?;
        let job = tasks.get_mut(&id).ok_or("Task no longer exists")?;
        if !matches!(job.phase, Phase::Review) {
            return Err("Task no longer awaits approval".into());
        }
        if approve {
            submit(&link.anchor, id, job).await?;
        } else {
            job.phase = Phase::Declined;
        }
        Ok(json!({"id":id,"status":job.phase.label()}))
    }
    async fn action(
        &self,
        link: &Link,
        authorization: &str,
        action: Action,
    ) -> Result<Value, String> {
        {
            let mut credential = link.credential.lock();
            if link.revoked.load(Ordering::Acquire)
                || credential.expires <= Instant::now()
                || !same_secret(
                    authorization.strip_prefix("Bearer ").unwrap_or_default(),
                    &credential.token,
                )
            {
                return Err("Expired peer credential".into());
            }
            if matches!(action, Action::Pair) {
                if credential.paired {
                    return Err("Pairing already completed".into());
                }
                credential.token = secret();
                credential.expires = Instant::now() + SESSION_TTL;
                credential.paired = true;
                return Ok(
                    json!({"id":link.id,"token":credential.token,"name":link.anchor.name(),"repeatable_task":link.repeatable_task}),
                );
            }
            if !credential.paired {
                return Err("Pair this invitation first".into());
            }
        }
        match action {
            Action::Pair => unreachable!(),
            Action::Ping => Ok(json!({"online":true})),
            Action::Unlink => Ok(json!({"revoked":self.revoke(link.id)})),
            Action::Catalog { name, arguments } => match &link.anchor {
                Anchor::Conversation {
                    app, thread, grant, ..
                } => {
                    let value = if name == "orchestrator_capabilities" {
                        let definition = Tool::Capabilities.definition();
                        validate_arguments(&definition["inputSchema"], &arguments)?;
                        Box::pin(Tool::Capabilities.call(
                            app,
                            orchestration::Caller::Chat {
                                source: thread,
                                grant: Some(grant),
                            },
                            arguments,
                        ))
                        .await?
                    } else if matches!(name.as_str(), "kivio_project_list" | "kivio_project_read") {
                        Box::pin(crate::app_mcp::workspace::call(
                            app,
                            thread,
                            Some(grant),
                            &name,
                            arguments,
                        ))
                        .await
                        .ok_or("Unknown catalog")??
                    } else {
                        return Err("Unknown remote catalog".into());
                    };
                    link.require_active()?;
                    Ok(value)
                }
                #[cfg(test)]
                Anchor::Fixture => Err("No fixture catalog".into()),
            },
            Action::Delegate {
                route,
                task,
                title,
                request_id,
                output_schema,
            } => {
                orchestration::inputs::DeliveryInputs {
                    output_schema: output_schema.clone(),
                    ..Default::default()
                }
                .validate()?;
                if !route.validate()
                    || task.trim().is_empty()
                    || task.len() > 16 * 1024
                    || title
                        .as_ref()
                        .is_some_and(|s| s.trim().is_empty() || s.chars().count() > 200)
                    || request_id
                        .as_ref()
                        .is_some_and(|s| s.trim().is_empty() || s.len() > 128)
                {
                    return Err("Invalid remote task".into());
                }
                link.require_active()?;
                let approval = match &link.anchor {
                    Anchor::Conversation {
                        app, thread, grant, ..
                    } => {
                        orchestration::peer_approval(
                            app,
                            thread,
                            grant,
                            route.agent.as_deref(),
                            route.project_id.as_deref(),
                        )
                        .await?
                    }
                    #[cfg(test)]
                    Anchor::Fixture => Default::default(),
                };
                let mut tasks = link.tasks.lock().await;
                link.require_active()?;
                if request_id.is_some() {
                    if let Some((id, job)) = tasks.iter().find(|(_, j)| j.request == request_id) {
                        if job.route != route
                            || job.text != task
                            || job.title != title
                            || job.output_schema != output_schema
                        {
                            return Err("Request ID was already used with different content".into());
                        }
                        return Ok(json!({"id":id,"status":job.phase.label()}));
                    }
                }
                if tasks.len() >= 32 {
                    return Err("Task capacity reached for this link".into());
                }
                let id = Uuid::new_v4();
                let job = tasks.entry(id).or_insert(Job {
                    approval,
                    route,
                    text: task,
                    title,
                    request: request_id,
                    output_schema,
                    phase: Phase::Review,
                });
                if link.repeatable_task.as_deref() == Some(job.text.as_str())
                    && job.route.is_default()
                    && job.title.is_none()
                    && job.output_schema.is_none()
                {
                    if let Err(error) = submit(&link.anchor, id, job).await {
                        tasks.remove(&id);
                        return Err(error);
                    }
                } else {
                    match &link.anchor {
                        Anchor::Conversation { app, .. } => {
                            let _ = app.emit_to("chat", "kivio-peer-review", "task");
                        }
                        #[cfg(test)]
                        Anchor::Fixture => {}
                    }
                }
                Ok(json!({"id":id,"status":job.phase.label()}))
            }
            Action::Status { id }
            | Action::Cancel { id }
            | Action::Read { id, .. }
            | Action::Wait { id, .. } => {
                let mut tasks = link.tasks.lock().await;
                link.require_active()?;
                let job = tasks.get_mut(&id).ok_or("Unknown task for this link")?;
                let cancel = matches!(action, Action::Cancel { .. });
                if let Phase::Submitted { task, thread } = &job.phase {
                    let (tool, args) = match action {
                        Action::Read { options, .. } => {
                            let mut options =
                                options.as_object().cloned().ok_or("Invalid read options")?;
                            if !options.keys().all(|s| {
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
                            }) {
                                return Err("Unsupported read options".into());
                            }
                            options.insert("thread_id".into(), json!(thread));
                            (Tool::Read, Value::Object(options))
                        }
                        Action::Wait { timeout_ms, .. } if (1..=60_000).contains(&timeout_ms) => {
                            (Tool::Wait, json!({"task_id":task,"timeout_ms":timeout_ms}))
                        }
                        Action::Cancel { .. } => (Tool::TaskCancel, json!({"task_id":task})),
                        Action::Status { .. } => (Tool::TaskStatus, json!({"task_id":task})),
                        _ => return Err("Invalid peer action".into()),
                    };
                    drop(tasks);
                    let result = link.anchor.call(tool, args, &Default::default()).await?;
                    link.require_active()?;
                    let mut receipt = json!({"id":id,"status":result["status"]});
                    for field in [
                        "response",
                        "response_truncated",
                        "output",
                        "output_submitted",
                        "error",
                        "work_state",
                        "next",
                        "messages",
                        "next_before_id",
                        "next_after_id",
                        "timed_out",
                    ] {
                        if let Some(value) = result.get(field) {
                            receipt[field] = value.clone();
                        }
                    }
                    return Ok(receipt);
                }
                if cancel && matches!(job.phase, Phase::Review) {
                    job.phase = Phase::Cancelled;
                }
                Ok(json!({"id":id,"status":job.phase.label()}))
            }
        }
    }
}

async fn submit(anchor: &Anchor, id: Uuid, job: &mut Job) -> Result<(), String> {
    let mut args =
        json!({"task":job.text,"request_id":format!("peer-{id}"),"wake_on_completion":false});
    if let Value::Object(fields) = serde_json::to_value(&job.route).map_err(|e| e.to_string())? {
        args.as_object_mut().unwrap().extend(fields);
    }
    if let Some(title) = &job.title {
        args["title"] = json!(title);
    }
    if let Some(schema) = &job.output_schema {
        args["output_schema"] = schema.clone();
    }
    let result = anchor.call(Tool::Delegate, args, &job.approval).await?;
    let task = result["id"]
        .as_str()
        .ok_or("Missing delegated task receipt")?
        .to_owned();
    let thread = result["thread_id"]
        .as_str()
        .ok_or("Missing delegated child thread")?
        .to_owned();
    job.phase = Phase::Submitted { task, thread };
    Ok(())
}

pub(in crate::app_mcp) async fn endpoint<B>(
    state: &ServerState<B>,
    request: Request<Body>,
) -> Response {
    if let Err(status) = validate_request_origin(state, &request) {
        return status.into_response();
    }
    if request.method() != Method::POST {
        return StatusCode::METHOD_NOT_ALLOWED.into_response();
    }
    if one_header(request.headers(), "content-type").ok().flatten() != Some("application/json") {
        return StatusCode::UNSUPPORTED_MEDIA_TYPE.into_response();
    }
    let Some(authorization) = one_header(request.headers(), "authorization")
        .ok()
        .flatten()
        .map(str::to_owned)
    else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    let Some(link) = state.peers.host.authorize(&authorization) else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    let Ok(_slot) = state.call_slots.clone().try_acquire_owned() else {
        return StatusCode::TOO_MANY_REQUESTS.into_response();
    };
    let bytes =
        match tokio::time::timeout(BODY_TIMEOUT, to_bytes(request.into_body(), 96 * 1024)).await {
            Ok(Ok(bytes)) => bytes,
            Ok(Err(_)) => return StatusCode::PAYLOAD_TOO_LARGE.into_response(),
            Err(_) => return StatusCode::REQUEST_TIMEOUT.into_response(),
        };
    let Ok(action) = serde_json::from_slice(&bytes) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    tokio::select! {
        biased;
        _=stopped(state.shutdown.subscribe())=>StatusCode::SERVICE_UNAVAILABLE.into_response(),
        result=tokio::time::timeout(Duration::from_secs(65),state.peers.host.action(&link,&authorization,action))=>match result{
            Ok(Ok(value))=>Json(value).into_response(),Ok(Err(_))=>StatusCode::CONFLICT.into_response(),Err(_)=>StatusCode::REQUEST_TIMEOUT.into_response(),
        }
    }
}
