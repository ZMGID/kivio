use std::{
    collections::HashMap,
    time::{Duration, Instant},
};

use axum::{
    body::{to_bytes, Body},
    http::{Method, Request, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use parking_lot::Mutex;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tauri::{AppHandle, Manager};

use crate::{
    chat::{
        orchestration::{approve_once, workspace_source},
        orchestration_queue::OrchestrationQueue,
    },
    scheduled_tasks::{
        self,
        types::{RunTrigger, ScheduledTask},
    },
};

pub(super) const NAME: &str = "kivio_schedule_webhook";
pub(super) const PREFIX: &str = "/hooks/schedule/";

pub(super) fn definition() -> Value {
    json!({"name":NAME,"description":"Enable a loopback POST URL that triggers one existing enabled scheduled task. The URL is returned only at creation and expires on revision change or app exit. POST bodies cannot change the scheduled prompt.","inputSchema":{"type":"object","properties":{"id":{"type":"string","minLength":1},"action":{"enum":["create","status","revoke"]}},"required":["id","action"],"additionalProperties":false}})
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use crate::external_agents::run::regression_tests::{
        conversation, isolated_peer_test, run_peer, with_acp_peer,
    };

    #[test]
    fn posted_webhook_runs_only_its_scheduled_prompt_and_rejects_foreign_origins() {
        if isolated_peer_test() {
            return;
        }
        with_acp_peer("orchestration", |app, dir| {
            assert!(app.manage(OrchestrationQueue::load(&dir.join("queue")).unwrap()));
            assert!(
                app.manage(scheduled_tasks::ScheduledTasks::load(dir.join("schedules")).unwrap())
            );
            app.state::<crate::state::AppState>()
                .update_settings_for_test(|s| s.chat_tools.native_tools.scheduled_tasks = true);
            run_peer(async {
                let source = "conv_webhook_test";
                crate::chat::repository::repository(app)
                    .create(app, conversation(source))
                    .await
                    .unwrap();
                let grant = crate::chat::orchestration::credential_grant(app, source).unwrap();
                let rule = scheduled_tasks::types::ScheduleRule::Webhook;
                let scheduled = scheduled_tasks::service(app)
                    .save(
                        scheduled_tasks::types::ScheduledTaskInput {
                            id: None,
                            name: "Callback".into(),
                            prompt: "Respond with OK".into(),
                            schedule: rule,
                            target: scheduled_tasks::types::TaskTarget::Conversation {
                                conversation_id: source.into(),
                            },
                            enabled: Some(true),
                        },
                        scheduled_tasks::types::TaskSource::Chat,
                        1000,
                    )
                    .unwrap();
                assert_eq!(scheduled.next_run_at, None);
                let server = super::super::start_server::<super::super::AppBackend>()
                    .await
                    .unwrap();
                let listener = &server.owner.state;
                let binding = Binding {
                    app: app.clone(),
                    source: source.into(),
                    grant: grant.clone(),
                    id: scheduled.id.clone(),
                    revision: scheduled.revision,
                    last: None,
                };
                let url = listener.webhooks.issue(&listener.origin, binding).unwrap()
                    ["webhook_url"]
                    .as_str()
                    .unwrap()
                    .to_owned();
                let http = reqwest::Client::builder().no_proxy().build().unwrap();
                assert_eq!(
                    http.get(&url).send().await.unwrap().status(),
                    StatusCode::METHOD_NOT_ALLOWED
                );
                assert_eq!(
                    http.post(&url)
                        .header("Origin", "https://elsewhere.invalid")
                        .send()
                        .await
                        .unwrap()
                        .status(),
                    StatusCode::FORBIDDEN
                );
                let sent = http.post(&url).body("replace prompt").send().await.unwrap();
                assert_eq!(sent.status(), StatusCode::ACCEPTED);
                let reply: Value = sent.json().await.unwrap();
                assert!(scheduled_tasks::service(app)
                    .runs(&scheduled.id)
                    .unwrap()
                    .iter()
                    .any(|r| r.id == reply["run_id"] && r.trigger == RunTrigger::Webhook));
                assert_eq!(
                    scheduled_tasks::service(app)
                        .get(&scheduled.id)
                        .unwrap()
                        .prompt,
                    "Respond with OK"
                );
                assert_eq!(
                    http.post(&url).send().await.unwrap().status(),
                    StatusCode::TOO_MANY_REQUESTS
                );
                listener
                    .webhooks
                    .configure(
                        &listener.origin,
                        app,
                        source,
                        Some(&grant),
                        &json!({"id":scheduled.id,"action":"revoke"}),
                    )
                    .await
                    .unwrap();
                assert_eq!(
                    http.post(&url).send().await.unwrap().status(),
                    StatusCode::NOT_FOUND
                );
                server.shutdown();
            });
        });
    }
}

#[derive(Clone)]
struct Binding {
    app: AppHandle,
    source: String,
    grant: String,
    id: String,
    revision: u64,
    last: Option<Instant>,
}
#[derive(Default)]
pub(super) struct Webhooks(Mutex<HashMap<[u8; 32], Binding>>);

fn task(
    app: &AppHandle,
    source: &str,
    id: &str,
    grant: Option<&str>,
) -> Result<ScheduledTask, String> {
    workspace_source(app, source, grant, true)?;
    let svc = scheduled_tasks::service(app);
    if !scheduled_tasks::tools::mcp_enabled(app)
        || app.state::<OrchestrationQueue>().owner(source).is_some()
    {
        return Err("This conversation cannot publish scheduled tasks".into());
    }
    let task = svc.get(id)?;
    if task.conversation_id != source || !task.enabled {
        return Err("Expected an enabled scheduled task in this conversation".into());
    }
    crate::chat::commands::send::validate_automation_prompt(&task.prompt)?;
    Ok(task)
}

impl Webhooks {
    pub(super) fn clear(&self) {
        self.0.lock().clear();
    }

    pub(super) async fn configure(
        &self,
        origin: &str,
        app: &AppHandle,
        source: &str,
        grant: Option<&str>,
        args: &Value,
    ) -> Result<Value, String> {
        crate::chat::tools::schema::validate_arguments(&definition()["inputSchema"], args)?;
        let id = args["id"].as_str().unwrap();
        let action = args["action"].as_str().unwrap();
        workspace_source(app, source, grant, action != "status")?;
        if action == "create" {
            if scheduled_tasks::service(app).is_scheduled_conversation_busy(source) {
                return Err("A scheduled turn cannot publish a webhook".into());
            }
            let before = task(app, source, id, grant)?;
            approve_once(app,source,NAME,&json!({"task_id":id,"task":before.name,"prompt":before.prompt,"scope":"Trigger this task by POST until revoked or Kivio exits"})).await?;
            let current = task(app, source, id, grant)?;
            if before.revision != current.revision {
                return Err("The scheduled task changed during approval".into());
            }
            let binding = Binding {
                app: app.clone(),
                source: source.into(),
                grant: grant.ok_or("Missing workspace grant")?.into(),
                id: id.into(),
                revision: current.revision,
                last: None,
            };
            return self.issue(origin, binding);
        }
        let mut hooks = self.0.lock();
        let bound = hooks
            .iter()
            .find(|(_, b)| b.source == source && b.id == id)
            .map(|(key, _)| *key);
        if action == "revoke" {
            return Ok(json!({"revoked":bound.and_then(|k|hooks.remove(&k)).is_some()}));
        }
        Ok(
            json!({"active":bound.and_then(|k|hooks.get(&k)).is_some_and(|b|task(app,source,id,Some(&b.grant)).is_ok_and(|t|t.revision==b.revision))}),
        )
    }

    fn issue(&self, origin: &str, binding: Binding) -> Result<Value, String> {
        let mut hooks = self.0.lock();
        hooks.retain(|_, b| b.source != binding.source || b.id != binding.id);
        if hooks.len() >= 128 {
            hooks.retain(|_, b| {
                task(&b.app, &b.source, &b.id, Some(&b.grant))
                    .is_ok_and(|current| current.revision == b.revision)
            });
        }
        if hooks.len() >= 128 {
            return Err("Too many active schedule webhooks".into());
        }
        let token = uuid::Uuid::new_v4().simple().to_string();
        hooks.insert(Sha256::digest(token.as_bytes()).into(), binding);
        Ok(json!({"webhook_url":format!("{origin}{PREFIX}{token}"),"method":"POST"}))
    }

    pub(super) async fn receive(&self, request: Request<Body>) -> Response {
        if request.method() != Method::POST {
            return StatusCode::METHOD_NOT_ALLOWED.into_response();
        }
        let Some(token) = request
            .uri()
            .path()
            .strip_prefix(PREFIX)
            .filter(|t| t.len() == 32 && t.bytes().all(|b| b.is_ascii_hexdigit()))
        else {
            return StatusCode::NOT_FOUND.into_response();
        };
        let key: [u8; 32] = Sha256::digest(token.as_bytes()).into();
        if !self.0.lock().contains_key(&key) {
            return StatusCode::NOT_FOUND.into_response();
        }
        match tokio::time::timeout(Duration::from_secs(5), to_bytes(request.into_body(), 4096))
            .await
        {
            Ok(Ok(_)) => {}
            Ok(Err(_)) => return StatusCode::PAYLOAD_TOO_LARGE.into_response(),
            Err(_) => return StatusCode::REQUEST_TIMEOUT.into_response(),
        }
        let binding = {
            let hooks = self.0.lock();
            let Some(binding) = hooks.get(&key) else {
                return StatusCode::NOT_FOUND.into_response();
            };
            if binding
                .last
                .is_some_and(|at| at.elapsed() < Duration::from_secs(60))
            {
                return StatusCode::TOO_MANY_REQUESTS.into_response();
            }
            binding.clone()
        };
        let Ok(current) = task(
            &binding.app,
            &binding.source,
            &binding.id,
            Some(&binding.grant),
        ) else {
            return StatusCode::GONE.into_response();
        };
        if current.revision != binding.revision {
            return StatusCode::GONE.into_response();
        }
        {
            let mut hooks = self.0.lock();
            let Some(live) = hooks.get_mut(&key) else {
                return StatusCode::NOT_FOUND.into_response();
            };
            if live.revision != binding.revision {
                return StatusCode::GONE.into_response();
            }
            if live
                .last
                .is_some_and(|at| at.elapsed() < Duration::from_secs(60))
            {
                return StatusCode::TOO_MANY_REQUESTS.into_response();
            }
            live.last = Some(Instant::now());
        }
        match scheduled_tasks::start_run(&binding.app, current, RunTrigger::Webhook, None) {
            Ok(run) => (StatusCode::ACCEPTED, Json(json!({"run_id":run.id}))).into_response(),
            Err(_) => {
                if let Some(live) = self.0.lock().get_mut(&key) {
                    live.last = None;
                }
                StatusCode::CONFLICT.into_response()
            }
        }
    }
}
