use std::{collections::HashMap, time::Duration};

use axum::{
    body::{to_bytes, Body},
    http::{Method, Request, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use parking_lot::Mutex;
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tauri::AppHandle;

use crate::{
    automation::workflow,
    chat::orchestration::{approve_once, workspace_source},
};

pub(super) const PREFIX: &str = "/hooks/workflow/";

pub(super) fn handles(name: &str, arguments: &Value) -> bool {
    name == workflow::NAME
        && matches!(
            arguments["action"].as_str(),
            Some("hooks" | "hook_create" | "hook_revoke")
        )
}

#[derive(Clone)]
struct Binding {
    app: AppHandle,
    source: String,
    grant: String,
    workflow: String,
    revision: String,
}

impl Binding {
    fn valid(&self) -> bool {
        workspace_source(&self.app, &self.source, Some(&self.grant), true).is_ok()
            && workflow::hook_revision(&self.app, &self.source, &self.workflow)
                .is_ok_and(|revision| revision == self.revision)
    }
}

#[derive(Default)]
pub(super) struct WorkflowHooks(Mutex<HashMap<[u8; 32], Binding>>);

impl WorkflowHooks {
    pub(super) fn clear(&self) {
        self.0.lock().clear();
    }

    pub(super) async fn configure(
        &self,
        origin: &str,
        app: &AppHandle,
        source: &str,
        grant: Option<&str>,
        arguments: &Value,
    ) -> Result<Value, String> {
        crate::chat::tools::schema::validate_arguments(
            &workflow::definition()["inputSchema"],
            arguments,
        )?;
        let action = arguments["action"].as_str().ok_or("action is required")?;
        workspace_source(app, source, grant, action != "hooks")?;
        let requested = arguments["workflow"].as_str();
        if action == "hooks" {
            let entries: Vec<_> = self
                .0
                .lock()
                .values()
                .filter(|binding| {
                    binding.source == source
                        && requested.is_none_or(|name| binding.workflow == name)
                })
                .map(|binding| {
                    json!({
                        "workflow":binding.workflow, "active":binding.valid(), "method":"POST",
                    })
                })
                .collect();
            return Ok(json!({"hooks":entries}));
        }
        let workflow = requested.ok_or("workflow is required")?;
        if action == "hook_revoke" {
            let mut hooks = self.0.lock();
            let count = hooks.len();
            hooks.retain(|_, binding| binding.source != source || binding.workflow != workflow);
            return Ok(json!({"revoked":hooks.len() < count}));
        }
        let revision = workflow::hook_revision(app, source, workflow)?;
        approve_once(app, source, workflow::NAME, &json!({
            "action":"hook_create","workflow":workflow,
            "scope":"POST JSON to start this workflow until the definition changes, the grant is revoked, or Kivio exits",
        })).await?;
        workspace_source(app, source, grant, true)?;
        let binding = Binding {
            app: app.clone(),
            source: source.into(),
            grant: grant.ok_or("Missing workspace grant")?.into(),
            workflow: workflow.into(),
            revision,
        };
        if !binding.valid() {
            return Err("The workflow or workspace changed during webhook approval".into());
        }
        self.issue(origin, binding)
    }

    fn issue(&self, origin: &str, binding: Binding) -> Result<Value, String> {
        let mut hooks = self.0.lock();
        hooks.retain(|_, entry| {
            entry.source != binding.source || entry.workflow != binding.workflow
        });
        if hooks.len() >= 128 {
            hooks.retain(|_, entry| entry.valid());
        }
        if hooks.len() >= 128 {
            return Err("Too many active workflow hooks".into());
        }
        let token = uuid::Uuid::new_v4().simple().to_string();
        hooks.insert(Sha256::digest(token.as_bytes()).into(), binding);
        Ok(json!({
            "method":"POST","webhook_url":format!("{origin}{PREFIX}{token}"),
            "body":{"idempotency_key":"unique-key","input":{}}
        }))
    }

    pub(super) async fn receive(&self, request: Request<Body>) -> Response {
        if request.method() != Method::POST {
            return StatusCode::METHOD_NOT_ALLOWED.into_response();
        }
        let Some(token) = request.uri().path().strip_prefix(PREFIX).filter(|token| {
            token.len() == 32 && token.bytes().all(|byte| byte.is_ascii_hexdigit())
        }) else {
            return StatusCode::NOT_FOUND.into_response();
        };
        let key: [u8; 32] = Sha256::digest(token.as_bytes()).into();
        if !self.0.lock().contains_key(&key) {
            return StatusCode::NOT_FOUND.into_response();
        }
        let body = match tokio::time::timeout(
            Duration::from_secs(5),
            to_bytes(request.into_body(), 64 * 1024),
        )
        .await
        {
            Ok(Ok(body)) => body,
            Ok(Err(_)) => return StatusCode::PAYLOAD_TOO_LARGE.into_response(),
            Err(_) => return StatusCode::REQUEST_TIMEOUT.into_response(),
        };
        let Ok(payload) = serde_json::from_slice::<HookPayload>(&body) else {
            return StatusCode::BAD_REQUEST.into_response();
        };
        if payload.idempotency_key.trim().is_empty() || payload.idempotency_key.len() > 128 {
            return StatusCode::BAD_REQUEST.into_response();
        }
        let Some(binding) = self.0.lock().get(&key).cloned() else {
            return StatusCode::NOT_FOUND.into_response();
        };
        if !binding.valid() {
            return StatusCode::GONE.into_response();
        }
        match workflow::start_from_hook(
            &binding.app,
            &binding.source,
            &binding.workflow,
            &binding.revision,
            &payload.idempotency_key,
            payload.input,
        ) {
            Ok(result) => (
                StatusCode::ACCEPTED,
                Json(json!({"run_id":result["run"]["id"]})),
            )
                .into_response(),
            Err(_) => StatusCode::CONFLICT.into_response(),
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct HookPayload {
    idempotency_key: String,
    #[serde(default)]
    input: Value,
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use crate::{
        chat::{orchestration::credential_grant, orchestration_queue::OrchestrationQueue},
        external_agents::run::regression_tests::{
            conversation, isolated_peer_test, run_peer, with_acp_peer,
        },
    };
    use tauri::Manager;

    #[test]
    fn workflow_webhook_posts_are_idempotent_and_bound_to_the_approved_definition() {
        if isolated_peer_test() {
            return;
        }
        with_acp_peer("orchestration", |app, dir| {
            assert!(app.manage(OrchestrationQueue::load(&dir.join("queue")).unwrap()));
            run_peer(async {
                let source = "conv_workflow_hook";
                crate::chat::repository::repository(app)
                    .create(app, conversation(source))
                    .await
                    .unwrap();
                let mut definition = json!({"graph":{"nodes":[
                    {"id":"manual","type":"trigger.manual"},
                    {"id":"set","type":"action.set","data":{"set":{"fields":[{"key":"received","value":"ok"}]}}}
                ],"edges":[{"id":"edge","source":"manual","target":"set"}]}});
                let store = |value| {
                    workflow::dispatch(
                        app,
                        source,
                        json!({
                            "action":"store_set","key":"workflow/receiver","value":value,
                        }),
                    )
                    .unwrap()
                };
                store(definition.clone());
                let server = super::super::start_server::<super::super::AppBackend>()
                    .await
                    .unwrap();
                let state = &server.owner.state;
                let binding = Binding {
                    app: app.clone(),
                    source: source.into(),
                    grant: credential_grant(app, source).unwrap(),
                    workflow: "receiver".into(),
                    revision: workflow::hook_revision(app, source, "receiver").unwrap(),
                };
                let issued = state.workflow_hooks.issue(&state.origin, binding).unwrap();
                let url = issued["webhook_url"].as_str().unwrap();
                let client = reqwest::Client::builder().no_proxy().build().unwrap();
                assert_eq!(
                    client
                        .post(url)
                        .header("Origin", "https://not-kivio.invalid")
                        .send()
                        .await
                        .unwrap()
                        .status(),
                    StatusCode::FORBIDDEN
                );
                let body = json!({"idempotency_key":"retry","input":{"event":1}});
                let submit = || client.post(url).json(&body).send();
                let (first, retry) = tokio::join!(submit(), submit());
                let first = first.unwrap();
                let retry = retry.unwrap();
                assert_eq!(first.status(), StatusCode::ACCEPTED);
                assert_eq!(retry.status(), StatusCode::ACCEPTED);
                let first: Value = first.json().await.unwrap();
                assert_eq!(
                    retry.json::<Value>().await.unwrap()["run_id"],
                    first["run_id"]
                );
                let listed = workflow::dispatch(app, source, json!({"action":"list"})).unwrap();
                assert_eq!(listed["runs"].as_array().unwrap().len(), 1);
                assert_eq!(listed["runs"][0]["id"], first["run_id"]);
                definition["tag"] = json!("changed");
                store(definition);
                assert_eq!(submit().await.unwrap().status(), StatusCode::GONE);
                server.shutdown();
            });
        });
    }
}
