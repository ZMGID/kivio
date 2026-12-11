use super::*;
use crate::app_mcp::{one_header, same_secret, stopped, validate_request_origin, BODY_TIMEOUT};
use crate::chat::orchestration::Tool;
use crate::peer_handoff::{
    ensure_service, format_rfc3339_ms,
    relay::{
        history_admitted_thread_http, item_admitted_thread_http, stream_admitted_thread_http,
        AppThreadReadBackend, PeerThreadEventHub, PeerThreadHistoryPage, PeerThreadItemDetail,
        PeerThreadSnapshot, ThreadReadBackend,
    },
    AuthenticatedIncomingLink, ConversationLinkOrigin, LinkedSenderThread, PeerAccessLevel,
    LINK_EXPIRES_AT_HEADER, MODE_LIMIT_HEADER, PEER_LINK_RENEWAL_STEP_MS, PEER_LINK_TTL_MS,
    SENDER_THREAD_HEADER,
};
use axum::{
    body::{to_bytes, Body},
    http::{header, HeaderValue, Method, Request, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use std::sync::atomic::{AtomicBool, Ordering};
use tokio::sync::watch;

#[derive(Clone)]
pub(super) enum Anchor {
    Conversation {
        app: AppHandle,
        thread: String,
        grant: String,
        name: String,
    },
    HostLevel {
        app: AppHandle,
        name: String,
    },
    #[cfg(test)]
    Fixture,
}

impl Anchor {
    fn name(&self) -> &str {
        match self {
            Self::Conversation { name, .. } | Self::HostLevel { name, .. } => name,
            #[cfg(test)]
            Self::Fixture => "Test workspace",
        }
    }

    fn app(&self) -> Option<&AppHandle> {
        match self {
            Self::Conversation { app, .. } | Self::HostLevel { app, .. } => Some(app),
            #[cfg(test)]
            Self::Fixture => None,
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
            Self::HostLevel { app, .. } => {
                tool.call(app, orchestration::Caller::Voice, args).await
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
    expires_at_ms: i64,
    peer_environment_id: Option<Uuid>,
    peer_label: String,
}

struct Link {
    id: Uuid,
    anchor: Anchor,
    access: Mutex<PeerAccessLevel>,
    repeatable_task: Option<String>,
    credential: Mutex<Credential>,
    revoked: AtomicBool,
    revocation_tx: watch::Sender<bool>,
    tasks: tokio::sync::Mutex<HashMap<Uuid, Job>>,
    job_index: Mutex<HashMap<Uuid, (Option<String>, String)>>,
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

    fn mark_revoked(&self) {
        self.revoked.store(true, Ordering::Release);
        let _ = self.revocation_tx.send(true);
    }

    fn renew_sliding_expiry(&self) -> String {
        let mut cred = self.credential.lock();
        let now_ms = Utc::now().timestamp_millis();
        let target_ms = now_ms + PEER_LINK_TTL_MS;
        if target_ms - cred.expires_at_ms >= PEER_LINK_RENEWAL_STEP_MS {
            cred.expires = Instant::now() + SESSION_TTL;
            cred.expires_at_ms = target_ms;
        }
        format_rfc3339_ms(cred.expires_at_ms)
    }

    fn to_authenticated(
        &self,
        mode_limit: Option<PeerAccessLevel>,
        sender_thread: Option<LinkedSenderThread>,
    ) -> AuthenticatedIncomingLink {
        let base_access = *self.access.lock();
        let effective_access = base_access.narrow(mode_limit);
        let expires_rfc = self.renew_sliding_expiry();
        let cred = self.credential.lock();
        let anchor_thread_id = match &self.anchor {
            Anchor::Conversation { thread, .. } => Some(thread.clone()),
            _ => None,
        };
        AuthenticatedIncomingLink {
            link_id: self.id,
            peer_environment_id: cred.peer_environment_id,
            peer_label: cred.peer_label.clone(),
            link_access: base_access,
            effective_access,
            anchor_thread_id,
            repeatable_task: self.repeatable_task.clone(),
            expires_at_ms: cred.expires_at_ms,
            expires_at_rfc3339: expires_rfc,
            sender_thread,
            revocation_rx: self.revocation_tx.subscribe(),
        }
    }
}

struct PersistentJobBucket {
    link_id: Uuid,
    peer_label: String,
    anchor: Anchor,
    repeatable_task: Option<String>,
    tasks: tokio::sync::Mutex<HashMap<Uuid, Job>>,
    job_index: Mutex<HashMap<Uuid, (Option<String>, String)>>,
}

struct Job {
    approval: orchestration::PeerApproval,
    route: PeerRoute,
    text: String,
    title: Option<String>,
    request: Option<String>,
    output_schema: Option<Value>,
    link_origin: Option<ConversationLinkOrigin>,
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
pub(in crate::app_mcp) struct Host {
    links: Mutex<HashMap<Uuid, Arc<Link>>>,
    persistent_jobs: Mutex<HashMap<Uuid, Arc<PersistentJobBucket>>>,
    event_hub: PeerThreadEventHub,
}

impl Host {
    fn links(&self) -> parking_lot::MutexGuard<'_, HashMap<Uuid, Arc<Link>>> {
        let mut links = self.links.lock();
        links.retain(|_, l| l.alive());
        links
    }

    pub(super) fn event_hub(&self) -> &PeerThreadEventHub {
        &self.event_hub
    }

    pub(in crate::app_mcp) fn publish_protocol_event(
        &self,
        event: &crate::chat::protocol::ChatProtocolEvent,
    ) {
        self.event_hub.publish_chat_protocol_event(event);
    }

    pub(super) fn resolve_job_sync(
        &self,
        link_id: Uuid,
        job_id: Uuid,
    ) -> Option<(Option<String>, String)> {
        let link_opt = self.links().get(&link_id).cloned();
        if let Some(link) = link_opt {
            if let Some(found) = link.job_index.lock().get(&job_id).cloned() {
                return Some(found);
            }
        }
        let buckets = self.persistent_jobs.lock();
        buckets
            .get(&link_id)
            .and_then(|b| b.job_index.lock().get(&job_id).cloned())
    }

    pub(super) fn close(&self) {
        for (_, link) in self.links.lock().drain() {
            link.mark_revoked();
        }
        self.persistent_jobs.lock().clear();
    }

    #[allow(dead_code)]
    pub(super) fn invite(
        &self,
        host: &str,
        anchor: Anchor,
        repeatable_task: Option<String>,
    ) -> Result<Value, String> {
        self.invite_with_access(host, anchor, repeatable_task, PeerAccessLevel::FullAccess)
    }

    pub(super) fn invite_with_access(
        &self,
        host: &str,
        anchor: Anchor,
        repeatable_task: Option<String>,
        access: PeerAccessLevel,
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
        let (revocation_tx, _) = watch::channel(false);
        let now_ms = Utc::now().timestamp_millis();
        links.insert(
            id,
            Arc::new(Link {
                id,
                anchor,
                access: Mutex::new(access),
                repeatable_task,
                credential: Mutex::new(Credential {
                    token,
                    paired: false,
                    expires: Instant::now() + INVITE_TTL,
                    expires_at_ms: now_ms + (INVITE_TTL.as_millis() as i64),
                    peer_environment_id: None,
                    peer_label: "Linked environment".into(),
                }),
                revoked: AtomicBool::new(false),
                revocation_tx,
                tasks: Default::default(),
                job_index: Default::default(),
            }),
        );
        Ok(json!({"id":id,"invitation":code,"port":port,"access":access}))
    }

    pub(super) fn revoke(&self, id: Uuid) -> bool {
        let mut removed = self.links.lock().remove(&id).is_some_and(|l| {
            l.mark_revoked();
            true
        });
        removed |= self.persistent_jobs.lock().remove(&id).is_some();
        removed
    }

    fn authorize(&self, authorization: &str) -> Option<Arc<Link>> {
        let token = authorization.strip_prefix("Bearer ")?;
        self.links()
            .values()
            .find(|l| same_secret(&l.credential.lock().token, token))
            .cloned()
    }

    fn authorize_paired(
        &self,
        authorization: &str,
        mode_limit: Option<PeerAccessLevel>,
        sender_thread: Option<LinkedSenderThread>,
    ) -> Option<(Arc<Link>, AuthenticatedIncomingLink)> {
        let link = self.authorize(authorization)?;
        if !link.credential.lock().paired || !link.alive() {
            return None;
        }
        let admitted = link.to_authenticated(mode_limit, sender_thread);
        Some((link, admitted))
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
                .map(|(id, j)| {
                    json!({
                        "id": id,
                        "title": j.title,
                        "text": j.text,
                        "output_schema": j.output_schema,
                        "route": j.route,
                        "execution": j.approval.details
                    })
                })
                .collect::<Vec<_>>();
            result.push(json!({
                "id": link.id,
                "name": link.anchor.name(),
                "access": *link.access.lock(),
                "paired": link.credential.lock().paired,
                "repeatable_task": link.repeatable_task,
                "tasks": tasks
            }));
        }

        let buckets: Vec<_> = self.persistent_jobs.lock().values().cloned().collect();
        for bucket in buckets {
            let tasks = bucket
                .tasks
                .lock()
                .await
                .iter()
                .filter(|(_, j)| matches!(j.phase, Phase::Review))
                .map(|(id, j)| {
                    json!({
                        "id": id,
                        "title": j.title,
                        "text": j.text,
                        "output_schema": j.output_schema,
                        "route": j.route,
                        "execution": j.approval.details
                    })
                })
                .collect::<Vec<_>>();
            if !tasks.is_empty() {
                result.push(json!({
                    "id": bucket.link_id,
                    "name": bucket.peer_label,
                    "paired": true,
                    "repeatable_task": bucket.repeatable_task,
                    "tasks": tasks
                }));
            }
        }
        result
    }

    pub(super) async fn decide(
        &self,
        link_id: Uuid,
        id: Uuid,
        approve: bool,
    ) -> Result<Value, String> {
        let link_opt = self.links().get(&link_id).cloned();
        if let Some(link) = link_opt {
            let mut tasks = link.tasks.lock().await;
            link.require_active()?;
            let job = tasks.get_mut(&id).ok_or("Task no longer exists")?;
            if !matches!(job.phase, Phase::Review) {
                return Err("Task no longer awaits approval".into());
            }
            if approve {
                submit(&link.anchor, id, job, &link.job_index, &self.event_hub).await?;
            } else {
                job.phase = Phase::Declined;
                link.job_index
                    .lock()
                    .insert(id, (None, "declined".to_owned()));
                publish_job_status(
                    &link.anchor,
                    &self.event_hub,
                    &id.to_string(),
                    Vec::new(),
                    "declined",
                );
            }
            return Ok(json!({"id":id,"status":job.phase.label()}));
        }

        let bucket = self
            .persistent_jobs
            .lock()
            .get(&link_id)
            .cloned()
            .ok_or("Link expired")?;
        if let Some(app) = bucket.anchor.app() {
            if let Ok(svc) = ensure_service(app) {
                if !svc.store().is_incoming_active(link_id) {
                    return Err("Link expired".into());
                }
            }
        }
        let mut tasks = bucket.tasks.lock().await;
        let job = tasks.get_mut(&id).ok_or("Task no longer exists")?;
        if !matches!(job.phase, Phase::Review) {
            return Err("Task no longer awaits approval".into());
        }
        if approve {
            submit(&bucket.anchor, id, job, &bucket.job_index, &self.event_hub).await?;
        } else {
            job.phase = Phase::Declined;
            bucket
                .job_index
                .lock()
                .insert(id, (None, "declined".to_owned()));
            publish_job_status(
                &bucket.anchor,
                &self.event_hub,
                &id.to_string(),
                Vec::new(),
                "declined",
            );
        }
        Ok(json!({"id":id,"status":job.phase.label()}))
    }

    async fn action(
        &self,
        link: &Link,
        authorization: &str,
        mode_limit: Option<PeerAccessLevel>,
        sender_thread: Option<LinkedSenderThread>,
        action: Action,
    ) -> Result<(Value, String), String> {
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
            if let Action::Pair {
                client_environment_id,
                client_label,
                requested_access,
                ..
            } = &action
            {
                if credential.paired {
                    return Err("Pairing already completed".into());
                }
                let mut access_guard = link.access.lock();
                if let Some(req_access) = requested_access {
                    if *req_access > *access_guard {
                        return Err("Requested access exceeds invitation ceiling".into());
                    }
                    *access_guard = access_guard.narrow(Some(*req_access));
                }
                let granted_access = *access_guard;
                drop(access_guard);

                credential.token = secret();
                credential.expires = Instant::now() + SESSION_TTL;
                credential.expires_at_ms = Utc::now().timestamp_millis() + PEER_LINK_TTL_MS;
                credential.paired = true;
                credential.peer_environment_id = *client_environment_id;
                if let Some(lbl) = client_label.as_deref().map(str::trim).filter(|s| !s.is_empty())
                {
                    credential.peer_label = lbl.chars().take(120).collect();
                }
                let expires_rfc = format_rfc3339_ms(credential.expires_at_ms);
                return Ok((
                    json!({
                        "id": link.id,
                        "token": credential.token,
                        "name": link.anchor.name(),
                        "access": granted_access,
                        "expiresAt": expires_rfc,
                        "repeatable_task": link.repeatable_task,
                    }),
                    expires_rfc,
                ));
            }
            if !credential.paired {
                return Err("Pair this invitation first".into());
            }
        }

        let admitted = link.to_authenticated(mode_limit, sender_thread);
        let expires_rfc = admitted.expires_at_rfc3339.clone();

        match action {
            Action::Pair { .. } => unreachable!(),
            Action::Ping => Ok((
                json!({
                    "online": true,
                    "effectiveAccess": admitted.effective_access,
                }),
                expires_rfc,
            )),
            Action::Unlink => Ok((json!({"revoked": self.revoke(link.id)}), expires_rfc)),
            other => {
                let value = execute_peer_action(
                    &link.anchor,
                    link.repeatable_task.as_deref(),
                    &link.tasks,
                    &link.job_index,
                    &self.event_hub,
                    &admitted,
                    other,
                    || link.require_active(),
                    false,
                )
                .await?;
                Ok((value, expires_rfc))
            }
        }
    }

    pub(super) async fn action_for_persistent(
        &self,
        app: &AppHandle,
        admitted: AuthenticatedIncomingLink,
        action: Action,
    ) -> Result<Value, String> {
        let anchor = resolve_persistent_anchor(app, &admitted)?;
        let bucket = {
            let mut guard = self.persistent_jobs.lock();
            guard
                .entry(admitted.link_id)
                .or_insert_with(|| {
                    Arc::new(PersistentJobBucket {
                        link_id: admitted.link_id,
                        peer_label: admitted.peer_label.clone(),
                        anchor: anchor.clone(),
                        repeatable_task: admitted.repeatable_task.clone(),
                        tasks: Default::default(),
                        job_index: Default::default(),
                    })
                })
                .clone()
        };

        let link_id = admitted.link_id;
        let auto_approve = admitted.effective_access == PeerAccessLevel::FullAccess;
        execute_peer_action(
            &anchor,
            admitted.repeatable_task.as_deref(),
            &bucket.tasks,
            &bucket.job_index,
            &self.event_hub,
            &admitted,
            action,
            || {
                let svc = ensure_service(app)?;
                if svc.store().is_incoming_active(link_id) {
                    Ok(())
                } else {
                    Err("Expired or revoked link".into())
                }
            },
            auto_approve,
        )
        .await
    }
}

fn resolve_persistent_anchor(
    app: &AppHandle,
    admitted: &AuthenticatedIncomingLink,
) -> Result<Anchor, String> {
    if let Some(tid) = admitted.anchor_thread_id.as_deref() {
        let grant = orchestration::credential_grant(app, tid)
            .ok_or("The anchored conversation is no longer writable")?;
        let conv = workspace_source(app, tid, Some(&grant), false)?;
        return Ok(Anchor::Conversation {
            app: app.clone(),
            thread: tid.to_owned(),
            grant,
            name: conv.title,
        });
    }
    let label = ensure_service(app)
        .map(|s| s.store().label())
        .unwrap_or_else(|_| "Kivio Host".into());
    Ok(Anchor::HostLevel {
        app: app.clone(),
        name: label,
    })
}

#[allow(clippy::too_many_arguments)]
async fn execute_peer_action<F>(
    anchor: &Anchor,
    repeatable_task: Option<&str>,
    tasks_lock: &tokio::sync::Mutex<HashMap<Uuid, Job>>,
    job_index: &Mutex<HashMap<Uuid, (Option<String>, String)>>,
    event_hub: &PeerThreadEventHub,
    admitted: &AuthenticatedIncomingLink,
    action: Action,
    require_active: F,
    auto_approve_full_access: bool,
) -> Result<Value, String>
where
    F: Fn() -> Result<(), String>,
{
    match action {
        Action::Pair { .. } | Action::Ping | Action::Unlink => {
            Err("Unsupported action in task dispatcher".into())
        }
        Action::Catalog { name, arguments } => match anchor {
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
                require_active()?;
                Ok(value)
            }
            Anchor::HostLevel { app, .. } => {
                let value = if name == "orchestrator_capabilities" {
                    let definition = Tool::Capabilities.definition();
                    validate_arguments(&definition["inputSchema"], &arguments)?;
                    Box::pin(Tool::Capabilities.call(
                        app,
                        orchestration::Caller::Voice,
                        arguments,
                    ))
                    .await?
                } else if name == "kivio_project_list" {
                    let offset = arguments["offset"].as_u64().unwrap_or(0) as usize;
                    let limit = arguments["limit"].as_u64().unwrap_or(50).clamp(1, 100) as usize;
                    let all = crate::chat::storage::get_projects(app)?;
                    let page: Vec<Value> = all
                        .into_iter()
                        .skip(offset)
                        .take(limit)
                        .map(|p| {
                            json!({
                                "id": p.id,
                                "name": p.name,
                                "root_path": p.root_path,
                                "description": p.description,
                            })
                        })
                        .collect();
                    json!({ "projects": page })
                } else if name == "kivio_project_read" {
                    let pid = arguments["project_id"]
                        .as_str()
                        .ok_or("project_id is required")?;
                    let found = crate::chat::storage::get_projects(app)?
                        .into_iter()
                        .find(|p| p.id == pid)
                        .ok_or("Project not found")?;
                    json!({
                        "id": found.id,
                        "name": found.name,
                        "root_path": found.root_path,
                        "description": found.description,
                    })
                } else {
                    return Err("Unknown remote catalog".into());
                };
                require_active()?;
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
            if !admitted.effective_access.can_write() {
                return Err(
                    "This peer link or caller mode is read-only and cannot start remote tasks"
                        .into(),
                );
            }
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
            require_active()?;
            let approval = match anchor {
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
                Anchor::HostLevel { .. } => Default::default(),
                #[cfg(test)]
                Anchor::Fixture => Default::default(),
            };
            let mut tasks = tasks_lock.lock().await;
            require_active()?;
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
                link_origin: Some(admitted.link_origin()),
                phase: Phase::Review,
            });
            job_index
                .lock()
                .insert(id, (None, "awaiting_approval".to_owned()));

            let matches_repeatable = repeatable_task == Some(job.text.as_str())
                && job.route.is_default()
                && job.title.is_none()
                && job.output_schema.is_none();

            if matches_repeatable || auto_approve_full_access {
                if let Err(error) = submit(anchor, id, job, job_index, event_hub).await {
                    tasks.remove(&id);
                    job_index.lock().remove(&id);
                    return Err(error);
                }
            } else if let Some(app) = anchor.app() {
                let _ = app.emit_to("chat", "kivio-peer-review", "task");
            }
            Ok(json!({"id":id,"status":job.phase.label()}))
        }
        Action::Status { id }
        | Action::Cancel { id }
        | Action::Read { id, .. }
        | Action::Wait { id, .. } => {
            let cancel = matches!(action, Action::Cancel { .. });
            if cancel && !admitted.effective_access.can_write() {
                return Err("This peer link or caller mode is read-only".into());
            }
            let mut tasks = tasks_lock.lock().await;
            require_active()?;
            let job = tasks.get_mut(&id).ok_or("Unknown task for this link")?;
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
                let child_thread = thread.clone();
                drop(tasks);
                let result = anchor.call(tool, args, &Default::default()).await?;
                require_active()?;
                if let Some(status_str) = result["status"].as_str() {
                    job_index
                        .lock()
                        .insert(id, (Some(child_thread.clone()), status_str.to_owned()));
                    if cancel {
                        publish_job_status(
                            anchor,
                            event_hub,
                            &child_thread,
                            vec![id.to_string()],
                            status_str,
                        );
                    }
                }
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
                job_index
                    .lock()
                    .insert(id, (None, "cancelled".to_owned()));
                publish_job_status(anchor, event_hub, &id.to_string(), Vec::new(), "cancelled");
            }
            Ok(json!({"id":id,"status":job.phase.label()}))
        }
    }
}

async fn submit(
    anchor: &Anchor,
    id: Uuid,
    job: &mut Job,
    job_index: &Mutex<HashMap<Uuid, (Option<String>, String)>>,
    event_hub: &PeerThreadEventHub,
) -> Result<(), String> {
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

    // Persist `linkOrigin` fencing metadata on the newly created child conversation.
    if let (Some(app), Some(origin)) = (anchor.app(), job.link_origin.clone()) {
        if let Ok(svc) = ensure_service(app) {
            let _ = svc.store().update_thread_metadata(&thread, |meta| {
                meta.link_origin = Some(origin);
            });
        }
    }

    job.phase = Phase::Submitted {
        task,
        thread: thread.clone(),
    };
    #[cfg(test)]
    let initial_status = if matches!(anchor, Anchor::Fixture) {
        "completed"
    } else {
        "running"
    };
    #[cfg(not(test))]
    let initial_status = "running";

    job_index
        .lock()
        .insert(id, (Some(thread.clone()), initial_status.to_owned()));
    publish_job_status(
        anchor,
        event_hub,
        &thread,
        vec![id.to_string()],
        initial_status,
    );
    Ok(())
}

fn publish_job_status(
    anchor: &Anchor,
    host_hub: &PeerThreadEventHub,
    thread_id: &str,
    aliases: Vec<String>,
    status: &str,
) {
    host_hub.publish_status(thread_id, aliases.clone(), status, None, None, None);
    if let Some(app) = anchor.app() {
        if let Some(svc) = app.try_state::<Arc<crate::peer_handoff::PeerHandoffService>>() {
            svc.event_hub()
                .publish_status(thread_id, aliases, status, None, None, None);
        }
    }
}

struct HostLinkReadBackend {
    link: Arc<Link>,
}

impl HostLinkReadBackend {
    fn app_backend(&self) -> Option<AppThreadReadBackend> {
        let app = self.link.anchor.app()?.clone();
        let link = Arc::clone(&self.link);
        let resolver = Arc::new(move |_link_id: Uuid, job_id: Uuid| {
            link.job_index.lock().get(&job_id).cloned()
        });
        Some(AppThreadReadBackend::new(app, Some(resolver)))
    }
}

impl ThreadReadBackend for HostLinkReadBackend {
    fn read_snapshot(
        &self,
        admitted: &AuthenticatedIncomingLink,
        requested_thread: &str,
    ) -> Result<Option<PeerThreadSnapshot>, String> {
        if let Some(app_backend) = self.app_backend() {
            return app_backend.read_snapshot(admitted, requested_thread);
        }
        #[cfg(test)]
        {
            let job_id = Uuid::parse_str(requested_thread).ok();
            let entry = job_id.and_then(|jid| self.link.job_index.lock().get(&jid).cloned());
            let Some((thread_opt, status)) = entry else {
                if requested_thread == "local-child" {
                    return Ok(Some(fixture_snapshot("local-child", "completed")));
                }
                return Ok(None);
            };
            let tid = thread_opt.unwrap_or_else(|| requested_thread.to_owned());
            Ok(Some(fixture_snapshot(&tid, &status)))
        }
        #[cfg(not(test))]
        {
            Ok(None)
        }
    }

    fn read_history_page(
        &self,
        admitted: &AuthenticatedIncomingLink,
        requested_thread: &str,
        cursor: Option<&str>,
        limit: usize,
    ) -> Result<Option<PeerThreadHistoryPage>, String> {
        if let Some(app_backend) = self.app_backend() {
            return app_backend.read_history_page(admitted, requested_thread, cursor, limit);
        }
        #[cfg(test)]
        {
            let Some(snap) = self.read_snapshot(admitted, requested_thread)? else {
                return Ok(None);
            };
            Ok(Some(PeerThreadHistoryPage {
                thread_id: snap.thread_id,
                messages: snap.messages,
                next_cursor: None,
                has_more: false,
            }))
        }
        #[cfg(not(test))]
        {
            let _ = (admitted, requested_thread, cursor, limit);
            Ok(None)
        }
    }

    fn read_item_detail(
        &self,
        admitted: &AuthenticatedIncomingLink,
        requested_thread: &str,
        item_id: &str,
    ) -> Result<Option<PeerThreadItemDetail>, String> {
        if let Some(app_backend) = self.app_backend() {
            return app_backend.read_item_detail(admitted, requested_thread, item_id);
        }
        #[cfg(test)]
        {
            let Some(snap) = self.read_snapshot(admitted, requested_thread)? else {
                return Ok(None);
            };
            if let Some(msg) = snap.messages.iter().find(|m| m.id == item_id) {
                return Ok(Some(PeerThreadItemDetail {
                    thread_id: snap.thread_id,
                    item_id: item_id.to_owned(),
                    kind: "message".into(),
                    item: serde_json::to_value(msg).unwrap_or(Value::Null),
                }));
            }
            Ok(Some(PeerThreadItemDetail {
                thread_id: snap.thread_id,
                item_id: item_id.to_owned(),
                kind: "not_found".into(),
                item: Value::Null,
            }))
        }
        #[cfg(not(test))]
        {
            let _ = (admitted, requested_thread, item_id);
            Ok(None)
        }
    }
}

#[cfg(test)]
fn fixture_snapshot(thread_id: &str, status: &str) -> PeerThreadSnapshot {
    use crate::peer_handoff::relay::PeerThreadMessageSummary;
    let completed = status == "completed";
    let messages = if completed {
        vec![PeerThreadMessageSummary {
            id: "msg-fixture-1".into(),
            role: "assistant".into(),
            content: "two-peer result".into(),
            reasoning: None,
            model: None,
            provider_id: None,
            stream_outcome: Some("completed".into()),
            tool_call_ids: Vec::new(),
            timestamp: Utc::now().timestamp_millis(),
        }]
    } else {
        Vec::new()
    };
    PeerThreadSnapshot {
        thread_id: thread_id.to_owned(),
        title: "Test workspace".into(),
        status: status.to_owned(),
        revision: u64::from(completed),
        updated_at: Utc::now().timestamp_millis(),
        messages,
        has_more_history: false,
        history_cursor: None,
        active_run: None,
        output: None,
        response: completed.then(|| "two-peer result".to_owned()),
        error: None,
    }
}

fn parse_query_map(query: Option<&str>) -> HashMap<String, String> {
    let mut map = HashMap::new();
    let Some(raw) = query else {
        return map;
    };
    for pair in raw.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        let key = percent_encoding::percent_decode_str(k)
            .decode_utf8_lossy()
            .into_owned();
        let val = percent_encoding::percent_decode_str(v)
            .decode_utf8_lossy()
            .into_owned();
        map.insert(key, val);
    }
    map
}

fn parse_mode_limit_header(headers: &axum::http::HeaderMap) -> Result<Option<PeerAccessLevel>, ()> {
    let Some(raw) = one_header(headers, MODE_LIMIT_HEADER)? else {
        return Ok(None);
    };
    PeerAccessLevel::parse_header(raw).map(Some).ok_or(())
}

pub(in crate::app_mcp) async fn endpoint<B>(
    state: &ServerState<B>,
    request: Request<Body>,
) -> Response {
    if let Err(status) = validate_request_origin(state, &request) {
        return status.into_response();
    }

    let path = request.uri().path().to_owned();
    if matches!(
        path.as_str(),
        "/peer/v1/thread-stream" | "/peer/v1/thread-history" | "/peer/v1/thread-item"
    ) {
        if request.method() != Method::GET {
            return StatusCode::METHOD_NOT_ALLOWED.into_response();
        }
        let Ok(mode_limit) = parse_mode_limit_header(request.headers()) else {
            return StatusCode::BAD_REQUEST.into_response();
        };
        let sender_thread = one_header(request.headers(), SENDER_THREAD_HEADER)
            .ok()
            .flatten()
            .and_then(LinkedSenderThread::decode_header);
        let Some(authorization) = one_header(request.headers(), "authorization")
            .ok()
            .flatten()
        else {
            return StatusCode::UNAUTHORIZED.into_response();
        };
        let Some((link, admitted)) =
            state
                .peers
                .host
                .authorize_paired(authorization, mode_limit, sender_thread)
        else {
            return StatusCode::UNAUTHORIZED.into_response();
        };
        let query_params = parse_query_map(request.uri().query());
        let Some(requested_thread) = query_params
            .get("thread")
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
        else {
            return StatusCode::BAD_REQUEST.into_response();
        };
        let backend: Arc<dyn ThreadReadBackend> =
            Arc::new(HostLinkReadBackend { link: link.clone() });
        return match path.as_str() {
            "/peer/v1/thread-stream" => {
                let active_link = link.clone();
                let is_active: Arc<dyn Fn() -> bool + Send + Sync> =
                    Arc::new(move || active_link.alive());
                stream_admitted_thread_http(
                    admitted,
                    is_active,
                    state.peers.host.event_hub().clone(),
                    backend,
                    requested_thread,
                )
                .await
            }
            "/peer/v1/thread-history" => {
                history_admitted_thread_http(admitted, backend, requested_thread, &query_params)
            }
            "/peer/v1/thread-item" => {
                item_admitted_thread_http(admitted, backend, requested_thread, &query_params)
            }
            _ => unreachable!(),
        };
    }

    if path != super::PATH {
        return StatusCode::NOT_FOUND.into_response();
    }
    if request.method() != Method::POST {
        return StatusCode::METHOD_NOT_ALLOWED.into_response();
    }
    let content_type_ok = one_header(request.headers(), "content-type")
        .ok()
        .flatten()
        .and_then(|v| v.split(';').next())
        .is_some_and(|ct| ct.trim().eq_ignore_ascii_case("application/json"));
    if !content_type_ok {
        return StatusCode::UNSUPPORTED_MEDIA_TYPE.into_response();
    }
    let Ok(mode_limit) = parse_mode_limit_header(request.headers()) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let sender_thread = one_header(request.headers(), SENDER_THREAD_HEADER)
        .ok()
        .flatten()
        .and_then(LinkedSenderThread::decode_header);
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
        _ = stopped(state.shutdown.subscribe()) => StatusCode::SERVICE_UNAVAILABLE.into_response(),
        result = tokio::time::timeout(
            Duration::from_secs(65),
            state.peers.host.action(&link, &authorization, mode_limit, sender_thread, action)
        ) => match result {
            Ok(Ok((value, expires_rfc))) => {
                let mut resp = Json(value).into_response();
                resp.headers_mut()
                    .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
                if let Ok(hv) = HeaderValue::from_str(&expires_rfc) {
                    resp.headers_mut().insert(
                        axum::http::HeaderName::from_static(LINK_EXPIRES_AT_HEADER),
                        hv,
                    );
                }
                resp
            }
            Ok(Err(_)) => StatusCode::CONFLICT.into_response(),
            Err(_) => StatusCode::REQUEST_TIMEOUT.into_response(),
        }
    }
}
