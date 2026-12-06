use super::*;
use crate::app_mcp::{complete_tool_call, issue_chat_credential, CatalogCall, ChatMcpClient};
use crate::chat::{
    knowledge_base as kb,
    orchestration_queue::OrchestrationQueue,
    protocol::{finish_run, register_run},
    repository::repository,
};
use crate::external_agents::run::regression_tests::{
    conversation, isolated_peer_test, mcp_call, mcp_initialize, mcp_rpc, run_peer, with_acp_peer,
};
use crate::settings::WebSearchProvider;
use axum::{routing::post, Json, Router};
use reqwest::StatusCode;
use tokio::sync::oneshot;

fn indexed_library(app: &AppHandle) -> String {
    let library = kb::create_library(app, "Manual", "fixture", "embed").unwrap();
    let document = serde_json::from_value(
        json!({"id":"manual","name":"manual.md","status":"ready","createdAt":1}),
    )
    .unwrap();
    kb::insert_doc(app, &library.id, &document).unwrap();
    let db =
        kb::store::open_db(&kb::kb_root(app).unwrap().join(&library.id).join("store.db")).unwrap();
    let chunk = serde_json::from_value(json!({"id":"manual_chunk","docId":"manual","docName":"manual.md","text":"Kivio marigold specification","embedding":[1.0,0.0]})).unwrap();
    kb::store::replace_doc_chunks(&db, "manual", 2, &[chunk]).unwrap();
    library.id
}

async fn configure_services(app: &AppHandle) -> tokio::task::JoinHandle<()> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let fixture = Router::new()
        .route("/search", post(|| async { Json(json!({"results":[{"title":"Manual","url":"https://example.org/manual","content":"SearXNG fixture"}]})) }))
        .route("/extract", post(|| async { Json(json!({"results":[{"url":"https://example.org/manual","raw_content":"Kivio extract fixture"}]})) }))
        .route("/v1/images/generations", post(|Json(request): Json<Value>| async move {
            assert_eq!(request["model"], "gpt-image-1");
            assert_eq!(request["prompt"], "a marigold");
            Json(json!({"data":[{"b64_json":"iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAIAAACQd1PeAAAADElEQVR4nGP4P0ECAAQ5Aag6nmGjAAAAAElFTkSuQmCC"}]}))
        }));
    let host = tokio::spawn(async move { axum::serve(listener, fixture).await.unwrap() });
    let state = app.state::<AppState>();
    state.update_settings_for_test(|settings| {
        settings.retry_enabled = false;
        let native = &mut settings.chat_tools.native_tools;
        native.web_search = true;
        native.web_fetch = true;
        native.knowledge_search = true;
        let web = &mut settings.lens.web_search;
        web.provider = WebSearchProvider::Searxng;
        web.searxng_base_url = origin.clone();
        web.fetch_provider = Some(WebSearchProvider::Tavily);
        web.tavily_base_url = origin.clone();
        web.tavily_api_key = "fixture".into();
        settings.providers.push(serde_json::from_value(json!({"id":"fixture","name":"Fixture","baseUrl":format!("{origin}/v1"),"apiKeys":["fixture"],"apiFormat":"openai_chat"})).unwrap());
        settings.default_models.image_generation.provider_id = "fixture".into();
        settings.default_models.image_generation.model = "gpt-image-1".into();
        settings.knowledge_base.hybrid_enabled = true;
        settings.knowledge_base.weight_vector = 0.;
        settings.knowledge_base.weight_keyword = 1.;
        settings.knowledge_base.min_score = 0.;
    });
    host
}

#[test]
fn configured_kivio_services_are_discovered_and_called_over_mcp() {
    if isolated_peer_test() {
        return;
    }
    with_acp_peer("kivio-services", |app, dir| {
        app.manage(OrchestrationQueue::load(&dir.join("queue")).unwrap());
        run_peer(async {
            let host = configure_services(app).await;
            let state = app.state::<AppState>();
            let source = "conv_service_owner";
            let mut chat = conversation(source);
            chat.external_cwd = Some(dir.join("workspace").to_string_lossy().into_owned());
            chat.knowledge_base_ids.push(indexed_library(app));
            repository(app).create(app, chat).await.unwrap();
            register_run(app, source, "service_run", "image_message", 0);
            let runtime = state.chat_runtime();
            let generation = runtime.begin_generation(source);
            assert!(runtime.try_register_reply(source, "service_run", Some(generation)));
            let lease = issue_chat_credential(app, source, ChatMcpClient::Standard)
                .await
                .unwrap();
            let client = reqwest::Client::builder().no_proxy().build().unwrap();
            mcp_initialize(&client, &lease).await;
            let list = mcp_rpc(
                &client,
                &lease,
                json!({"jsonrpc":"2.0","id":10,"method":"tools/list"}),
            )
            .await;
            let names = mcp_rpc(&client,&lease,json!({"jsonrpc":"2.0","id":11,"method":"tools/call","params":{"name":"tool_search","arguments":{"query":"","names_only":true}}})).await;
            for service in Service::ALL {
                assert!(names["result"]["structuredContent"]["names"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|name| name == service.name()));
                assert!(!list["result"]["tools"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|tool| tool["name"] == service.name()));
            }
            let search = mcp_call(
                &client,
                &lease,
                "kivio_web_search",
                json!({"query":"Manual"}),
            )
            .await;
            assert_eq!(
                search["structuredContent"]["citations"][0]["title"], "Manual",
                "{search}"
            );
            let fetch = mcp_call(
                &client,
                &lease,
                "kivio_web_fetch",
                json!({"url":"https://example.org/manual"}),
            )
            .await;
            assert!(
                fetch["content"][0]["text"]
                    .as_str()
                    .unwrap()
                    .contains("Kivio extract fixture"),
                "{fetch}"
            );
            let hits = mcp_call(
                &client,
                &lease,
                "kivio_knowledge_search",
                json!({"query":"marigold"}),
            )
            .await;
            assert_eq!(
                hits["structuredContent"]["hits"][0]["docName"], "manual.md",
                "{hits}"
            );
            assert!(
                mcp_call(
                    &client,
                    &lease,
                    "kivio_knowledge_search",
                    json!({"query":"secret","kb_ids":["foreign"]})
                )
                .await["isError"]
                    == true
            );
            let bad = mcp_call(
                &client,
                &lease,
                "kivio_generate_image",
                json!({"prompt":"edit","paths":["unmounted"]}),
            )
            .await;
            assert_eq!(bad["isError"], true);
            let image = mcp_rpc(&client,&lease,json!({"jsonrpc":"2.0","id":12,"method":"tools/call","params":{"name":"kivio_generate_image","arguments":{"prompt":"a marigold"}}})).await;
            let file = &image["result"]["structuredContent"]["images"][0];
            let id = file["id"].as_str().unwrap_or_else(|| panic!("{image}"));
            let bytes = std::fs::read(file["path"].as_str().unwrap()).unwrap();
            assert!(bytes.starts_with(b"\x89PNG"));
            assert!(artifacts::resolve(app, source, id).is_ok());
            assert!(artifacts::resolve(app, "conv_other", id).is_err());
            assert!(image["result"]["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains(&format!("artifact://{id}")));
            state.update_settings_for_test(|settings| {
                let web = &mut settings.lens.web_search;
                web.provider = WebSearchProvider::Exa;
                web.exa_api_key.clear();
                web.fetch_provider = None;
            });
            repository(app)
                .mutate(app, source, |conversation| {
                    conversation.web_search_providers =
                        Some(crate::chat::types::WebSearchProviderOverride {
                            provider: Some(WebSearchProvider::Searxng),
                            fetch_provider: Some(WebSearchProvider::Tavily),
                        });
                    Ok(())
                })
                .await
                .unwrap();
            let search = mcp_call(
                &client,
                &lease,
                "kivio_web_search",
                json!({"query":"Manual"}),
            )
            .await;
            assert_eq!(
                search["structuredContent"]["citations"][0]["title"], "Manual",
                "{search}"
            );
            let fetch = mcp_call(
                &client,
                &lease,
                "kivio_web_fetch",
                json!({"url":"https://example.org/manual"}),
            )
            .await;
            assert!(
                fetch["content"][0]["text"]
                    .as_str()
                    .unwrap()
                    .contains("Kivio extract fixture"),
                "{fetch}"
            );
            state.update_settings_for_test(|s| s.chat_tools.native_tools.web_search = false);
            assert_eq!(
                mcp_call(
                    &client,
                    &lease,
                    "kivio_web_search",
                    json!({"query":"Manual"})
                )
                .await["isError"],
                true
            );
            let attached = state.chat_protocol().take_cli_artifacts("service_run");
            assert_eq!(attached.len(), 1);
            assert_eq!(attached[0].id.as_deref(), Some(id));
            host.abort();
        });
    });
}

#[test]
fn staged_mcp_images_are_discarded_when_the_request_or_turn_ends() {
    if isolated_peer_test() {
        return;
    }
    with_acp_peer("late-kivio-images", |app, dir| {
        app.manage(OrchestrationQueue::load(&dir.join("queue")).unwrap());
        run_peer(async {
            use crate::app_mcp::Backend;

            let host = configure_services(app).await;
            let source = "conv_late_images";
            let mut chat = conversation(source);
            chat.external_cwd = Some(dir.join("workspace").to_string_lossy().into_owned());
            repository(app).create(app, chat).await.unwrap();
            let state = app.state::<AppState>();
            let protocol = state.chat_protocol();
            let runtime = state.chat_runtime();
            let attachment_dir =
                crate::chat::storage::conversation_attachments_path(app, source).unwrap();
            let works_dir = app.path().app_data_dir().unwrap().join("artifacts");
            let client = reqwest::Client::builder().no_proxy().build().unwrap();
            let name = Service::GenerateImage.name();
            let arguments = json!({"prompt":"a marigold"});
            for run in [
                "cancel-request",
                "revoke",
                "stop-generation",
                "drain-reply",
                "timeout",
            ] {
                let generation = runtime.begin_generation(source);
                assert!(runtime.try_register_reply(source, run, Some(generation)));
                register_run(app, source, run, "image_message", 0);
                let credential = issue_chat_credential(app, source, ChatMcpClient::Standard)
                    .await
                    .unwrap();
                mcp_initialize(&client, &credential).await;
                let session = credential._lease.session.clone();
                let (cancel, cancelled) = oneshot::channel();
                session
                    .control
                    .lock()
                    .unwrap()
                    .calls
                    .insert("42".into(), Some(cancel));
                let staged = session.backend.call(name, &arguments).await.unwrap();
                assert_eq!(std::fs::read_dir(&attachment_dir).unwrap().count(), 0);
                assert_eq!(
                    std::fs::read_dir(works_dir.join("records"))
                        .unwrap()
                        .count(),
                    0
                );

                match run {
                    "cancel-request" => {
                        assert!(mcp_rpc(&client, &credential, json!({"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":42}})).await.is_null());
                        cancelled.await.unwrap();
                    }
                    "revoke" => drop(credential),
                    "stop-generation" => assert!(runtime.cancel_run(source, run)),
                    "drain-reply" => assert!(protocol.take_cli_artifacts(run).is_empty()),
                    "timeout" => {}
                    _ => unreachable!(),
                }
                let deadline = if run == "timeout" {
                    Instant::now()
                } else {
                    Instant::now() + std::time::Duration::from_secs(1)
                };
                let result = complete_tool_call(
                    &session,
                    "42",
                    CatalogCall::Invoke {
                        name,
                        arguments: &arguments,
                    },
                    staged,
                    deadline,
                );
                match run {
                    "cancel-request" => assert!(matches!(result, Err(StatusCode::ACCEPTED))),
                    "revoke" => assert!(matches!(result, Err(StatusCode::UNAUTHORIZED))),
                    "timeout" => {
                        assert!(matches!(result, Ok(Err(error)) if error.contains("timed out")))
                    }
                    _ => assert!(
                        matches!(result, Ok(Err(error)) if error.contains("ended before image delivery"))
                    ),
                }
                assert!(protocol.take_cli_artifacts(run).is_empty());
                assert_eq!(std::fs::read_dir(&attachment_dir).unwrap().count(), 0);
                assert_eq!(
                    std::fs::read_dir(works_dir.join("records"))
                        .unwrap()
                        .count(),
                    0
                );
                assert!(!std::fs::read_dir(&works_dir)
                    .unwrap()
                    .flatten()
                    .any(|entry| entry.path().is_file()));
                finish_run(app, run, "done", "", 0);
                runtime.finish_reply_generation(source, run, generation);
            }
            host.abort();
        });
    });
}

#[test]
#[ignore = "requires an installed CLI and its model connection"]
fn installed_cli_saves_kivio_image_in_its_reply() {
    use crate::chat::commands::send::{send_automation_message_when_idle, AutomationTurnOutcome};
    use crate::external_agents::run::regression_tests::live_orchestration_test::{
        configure_installed_clis, handle_approvals,
    };

    let agent = std::env::var("KIVIO_TEST_MCP_AGENT").expect("select CLI");
    with_acp_peer("kivio-image", |app, dir| {
        app.manage(OrchestrationQueue::load(&dir.join("queue")).unwrap());
        configure_installed_clis(app, &[&agent]);
        tauri::async_runtime::block_on(async {
            let host = configure_services(app).await;
            let source = "conv_installed_cli_image";
            let mut chat = conversation(source);
            chat.external_cwd = Some(dir.join("workspace").to_string_lossy().into_owned());
            chat.agent_runtime.external_agent_id = Some(agent.clone());
            repository(app).create(app, chat).await.unwrap();
            let prompt = "Use Kivio-server tool_search to find kivio_generate_image, then call that Kivio service with the exact prompt 'a marigold'. Include its artifact link in your final response. Only use Kivio MCP tools.";
            let send = send_automation_message_when_idle(
                app,
                source,
                |_| {
                    Ok(Some((
                        format!("msg_{}", uuid::Uuid::new_v4()),
                        prompt.into(),
                    )))
                },
                &|_, _| Ok(()),
            );
            let (_, outcome) = tokio::select! {
                result = tokio::time::timeout(std::time::Duration::from_secs(150), send) => result.expect("CLI timed out").unwrap().unwrap(),
                _ = handle_approvals(app, source, &agent) => unreachable!(),
            };
            match outcome {
                AutomationTurnOutcome::Completed(_) => {}
                AutomationTurnOutcome::Failed(detail) => panic!("{agent} failed: {detail}"),
                AutomationTurnOutcome::Interrupted => panic!("{agent} interrupted"),
            }
            let chat = repository(app).get(app, source).await.unwrap();
            let message = chat.messages.last().unwrap();
            assert_eq!(
                message.artifacts.len(),
                1,
                "{agent} reply: {}",
                message.content
            );
            let image = &message.artifacts[0];
            assert!(message.content.contains(image.id.as_deref().unwrap()));
            assert!(std::path::Path::new(image.path.as_deref().unwrap()).is_file());
            host.abort();
        });
    });
}
