use super::*;
use crate::app_mcp::{start_server, AppBackend};

#[tokio::test(start_paused = true)]
async fn expired_invitation_and_link_are_removed() {
    let host = Host::default();
    let invite = host
        .invite("127.0.0.1:19001", Anchor::Fixture, None)
        .unwrap();
    assert_eq!(host.views().await[0]["id"], invite["id"]);
    tokio::time::advance(INVITE_TTL).await;
    assert!(host.views().await.is_empty());
    let outgoing = Outgoing::default();
    let id = Uuid::new_v4();
    outgoing.0.lock().links.insert(
        id,
        Linked {
            connection: Connection {
                port: 19001,
                target_port: 19001,
                token: secret(),
            },
            name: "test".into(),
            repeatable_task: None,
            expires: Instant::now() + SESSION_TTL,
        },
    );
    assert!(outgoing.link(id).is_ok());
    tokio::time::advance(SESSION_TTL).await;
    assert!(outgoing.link(id).is_err());
}

#[tokio::test]
async fn invite_and_link_credentials_are_isolated_single_use_and_revocable() {
    let first = start_server::<AppBackend>().await.unwrap();
    let second = start_server::<AppBackend>().await.unwrap();
    let source = &first.owner.state;
    let target = &second.owner.state;
    assert_ne!(source.host, target.host);
    let forward = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let forwarded_port = forward.local_addr().unwrap().port();
    let destination = target.host.clone();
    let forwarding = tokio::spawn(async move {
        while let Ok((mut local, _)) = forward.accept().await {
            let mut remote = tokio::net::TcpStream::connect(&destination).await.unwrap();
            tokio::spawn(async move {
                let _ = tokio::io::copy_bidirectional(&mut local, &mut remote).await;
            });
        }
    });
    let grant = target
        .peers
        .host
        .invite(
            &target.host,
            Anchor::Fixture,
            Some("Approved repeatable task".into()),
        )
        .unwrap();
    let code = grant["invitation"].as_str().unwrap();
    let (id, linked) = redeem(code, Some(forwarded_port)).await.unwrap();
    assert!(redeem(code, None).await.is_err());
    let source_user = Outgoing::default();
    source_user.0.lock().links.insert(id, linked.clone());
    let args =
        json!({"target":{"environment_id":id},"task":"Add two numbers","request_id":"first"});
    let approved = dispatch(
        &source_user,
        "delegate_task",
        &json!({"target":{"environment_id":id},"task":"Approved repeatable task"}),
    )
    .await
    .unwrap();
    assert_eq!(approved["status"], "submitted");
    let follow = json!({"thread_id":approved["thread_id"]});
    assert_eq!(
        dispatch(&source_user, "kivio_thread_read", &follow)
            .await
            .unwrap()["messages"][0]["text"],
        "two-peer result"
    );
    assert_eq!(
        dispatch(&source_user, "kivio_thread_wait", &follow)
            .await
            .unwrap()["timed_out"],
        false
    );
    assert_eq!(
        dispatch(&source_user, "kivio_thread_interrupt", &follow)
            .await
            .unwrap()["status"],
        "cancelled"
    );
    let routed = json!({"target":{"environment_id":id,"agent":"pi"},"task":"Approved repeatable task","request_id":"routed"});
    let review = dispatch(&source_user, "delegate_task", &routed)
        .await
        .unwrap();
    assert_eq!(review["status"], "awaiting_approval");
    let mut changed = routed;
    changed["target"]["agent"] = json!("codex");
    assert!(dispatch(&source_user, "delegate_task", &changed)
        .await
        .is_err());
    let changed_title=dispatch(&source_user,"delegate_task",&json!({"target":{"environment_id":id},"task":"Approved repeatable task","title":"Other user supplied context"})).await.unwrap();
    assert_eq!(changed_title["status"], "awaiting_approval");
    let receipt = dispatch(&source_user, "delegate_task", &args)
        .await
        .unwrap();
    assert_eq!(receipt["status"], "awaiting_approval");
    assert_eq!(
        dispatch(&source_user, "delegate_task", &args)
            .await
            .unwrap()["id"],
        receipt["id"]
    );
    assert!(dispatch(
        &source_user,
        "delegate_task",
        &json!({"target":{"environment_id":id},"task":"Changed task","request_id":"first"})
    )
    .await
    .is_err());
    assert!(dispatch(&Outgoing::default(), "delegate_task", &args)
        .await
        .is_err());
    let task = receipt["id"]
        .as_str()
        .unwrap()
        .split(':')
        .next_back()
        .unwrap()
        .parse()
        .unwrap();
    let task_args = json!({"task_id":receipt["id"]});
    assert!(dispatch(&Outgoing::default(), "task_status", &task_args)
        .await
        .is_err());
    let other = target
        .peers
        .host
        .invite(&target.host, Anchor::Fixture, None)
        .unwrap();
    let (_, other) = redeem(other["invitation"].as_str().unwrap(), None)
        .await
        .unwrap();
    assert!(other
        .connection
        .post(&Action::Status { id: task })
        .await
        .is_err());
    assert!(other
        .connection
        .post(&Action::Cancel { id: task })
        .await
        .is_err());
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let elsewhere = client
        .post(format!("{}/mcp", target.origin))
        .bearer_auth(&linked.connection.token)
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(elsewhere.status().as_u16(), 401);
    let source_credential = first
        .issue(AppBackend::Test {
            scope: crate::app_mcp::ToolScope::Chat,
        })
        .unwrap();
    let wrong = client
        .post(format!("{}{PATH}", target.origin))
        .header("authorization", &source_credential.authorization)
        .json(&Action::Ping)
        .send()
        .await
        .unwrap();
    assert_eq!(wrong.status().as_u16(), 401);
    for (header, value) in [
        ("origin", "https://unrelated.invalid"),
        ("host", "unrelated.invalid"),
    ] {
        let response = client
            .post(format!("{}{PATH}", target.origin))
            .header(header, value)
            .bearer_auth(&linked.connection.token)
            .json(&Action::Ping)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status().as_u16(), 403);
    }
    target.peers.host.decide(id, task, true).await.unwrap();
    assert_eq!(
        dispatch(&source_user, "task_status", &task_args)
            .await
            .unwrap()["response"],
        "two-peer result"
    );
    assert_eq!(
        dispatch(&source_user, "task_cancel", &task_args)
            .await
            .unwrap()["status"],
        "cancelled"
    );
    let second = dispatch(
        &source_user,
        "delegate_task",
        &json!({"target":{"environment_id":id},"task":"Another task"}),
    )
    .await
    .unwrap();
    let second_id = second["id"]
        .as_str()
        .unwrap()
        .split(':')
        .next_back()
        .unwrap()
        .parse()
        .unwrap();
    assert_eq!(
        linked
            .connection
            .post(&Action::Cancel { id: second_id })
            .await
            .unwrap()["status"],
        "cancelled"
    );
    assert!(target.peers.host.decide(id, second_id, true).await.is_err());
    linked.connection.post(&Action::Unlink).await.unwrap();
    assert!(linked.connection.post(&Action::Ping).await.is_err());
    assert_eq!(
        other.connection.post(&Action::Ping).await.unwrap()["online"],
        true
    );
    assert!(redeem("https://unrelated.invalid", None).await.is_err());
    assert!(dispatch(
        &source_user,
        "delegate_task",
        &json!({"target":{"environment_id":id},"task":"overridden","agent":"other"})
    )
    .await
    .is_err());
    source_user.close();
    assert!(source_user.link(id).is_err());
    forwarding.abort();
}

#[cfg(windows)]
#[test]
fn chat_mcp_delegates_across_two_listeners_with_target_approval() {
    use crate::app_mcp::{issue_chat_credential, ChatMcpClient};
    use crate::chat::repository::repository;
    use crate::external_agents::run::regression_tests::{
        conversation, isolated_peer_test, mcp_call, mcp_initialize, mcp_rpc, mcp_successful,
        run_peer, with_acp_peer,
    };
    if isolated_peer_test() {
        return;
    }
    with_acp_peer("peer-output", |app, dir| {
        assert!(app.manage(OrchestrationQueue::load(&dir.join("queue")).unwrap()));
        run_peer(async {
            let source = "conv_peer_source";
            let target = "conv_peer_target";
            for id in [source, target] {
                let mut thread = conversation(id);
                thread.external_cwd = Some(dir.join("workspace").to_string_lossy().into_owned());
                repository(app).create(app, thread).await.unwrap();
            }
            let lease = issue_chat_credential(app, source, ChatMcpClient::Standard)
                .await
                .unwrap();
            let separate_source = issue_chat_credential(app, source, ChatMcpClient::Standard)
                .await
                .unwrap();
            let client = reqwest::Client::builder().no_proxy().build().unwrap();
            mcp_initialize(&client, &lease).await;
            mcp_initialize(&client, &separate_source).await;
            let search=mcp_rpc(&client,&lease,json!({"id":70,"jsonrpc":"2.0","method":"tools/call","params":{"name":"tool_search","arguments":{"query":"delegate_task"}}})).await;
            let catalog_schema = &search["result"]["structuredContent"]["tools"][0]["inputSchema"];
            assert_eq!(catalog_schema["oneOf"].as_array().unwrap().len(), 2);
            let local_schema_args = json!({"task":"local","agent":"grok"});
            let remote_schema_args = json!({"target":{"environment_id":Uuid::new_v4()},"task":"remote","output_schema":{"type":"integer"}});
            validate_arguments(catalog_schema, &local_schema_args).unwrap();
            validate_arguments(catalog_schema, &remote_schema_args).unwrap();
            for key in [
                "agent",
                "project_id",
                "attachments",
                "provider_id",
                "model",
                "workspace_strategy",
            ] {
                let mut invalid = remote_schema_args.clone();
                invalid[key] = match key {
                    "attachments" => json!([]),
                    "workspace_strategy" => json!({"type":"root"}),
                    _ => json!("other"),
                };
                assert!(
                    validate_arguments(catalog_schema, &invalid).is_err(),
                    "{key}"
                );
            }
            let peer = start_server::<AppBackend>().await.unwrap();
            let receiving = &peer.owner.state;
            let anchor = Anchor::Conversation {
                app: app.clone(),
                thread: target.into(),
                name: "Selected target".into(),
                grant: orchestration::credential_grant(app, target).unwrap(),
            };
            let issued = receiving
                .peers
                .host
                .invite(
                    &receiving.host,
                    anchor,
                    Some("Return the typed peer fixture result".into()),
                )
                .unwrap();
            let request =
                mcp_successful(&client, &lease, LINK, json!({"hint":"My build machine"})).await;
            let owner = app.state::<KivioServer>();
            let local = &owner.server.get().unwrap().owner.state;
            assert_ne!(local.host, receiving.host);
            let linked = connect(
                &local.peers,
                app,
                uuid(&request["request_id"]).unwrap(),
                issued["invitation"].as_str().unwrap(),
                None,
            )
            .await
            .unwrap();
            let env = uuid(&linked["linked"]).unwrap();
            let remote_project = "proj_peer_checkout";
            crate::chat::storage::create_project(
                app,
                crate::chat::ChatProject {
                    id: remote_project.into(),
                    name: "Remote checkout".into(),
                    root_path: Some(dir.join("workspace").to_string_lossy().into_owned()),
                    description: None,
                    color: None,
                    created_at: 0,
                    updated_at: 0,
                },
            )
            .unwrap();
            let catalog = mcp_successful(
                &client,
                &lease,
                "orchestrator_capabilities",
                json!({"environment_id":env,"search":"codex"}),
            )
            .await;
            assert!(catalog["agents"].is_array());
            let projects = mcp_successful(
                &client,
                &lease,
                "kivio_project_list",
                json!({"environment_id":env,"limit":1}),
            )
            .await;
            assert!(projects["projects"].is_array());
            assert_eq!(
                mcp_call(
                    &client,
                    &separate_source,
                    "kivio_project_list",
                    json!({"environment_id":env})
                )
                .await["isError"],
                true
            );
            assert_eq!(
                mcp_successful(&client, &lease, LIST, json!({})).await["environments"][0]["status"],
                "online"
            );
            assert_eq!(
                mcp_successful(&client, &separate_source, LIST, json!({})).await["environments"],
                json!([])
            );
            let receipt=mcp_successful(&client,&lease,"delegate_task",json!({"target":{"environment_id":env,"agent":"grok","project_id":remote_project},"task":"Target-only test prompt","request_id":"test-job"})).await;
            assert_eq!(receipt["status"], "awaiting_approval");
            let follow = json!({"task_id":receipt["id"]});
            assert_eq!(
                mcp_call(&client, &separate_source, "task_cancel", follow.clone()).await["isError"],
                true
            );
            let task = receipt["id"]
                .as_str()
                .unwrap()
                .split(':')
                .next_back()
                .unwrap()
                .parse()
                .unwrap();
            assert_eq!(
                receiving.peers.host.views().await[0]["tasks"][0]["text"],
                "Target-only test prompt"
            );
            let preview = receiving.peers.host.views().await;
            assert_eq!(
                preview[0]["tasks"][0]["execution"]["project_id"],
                remote_project
            );
            assert_eq!(preview[0]["tasks"][0]["execution"]["agent"], "grok");
            receiving.peers.host.decide(env, task, true).await.unwrap();
            let child = json!({"thread_id":receipt["thread_id"],"timeout_ms":10_000});
            let finished = mcp_successful(&client, &lease, "kivio_thread_wait", child).await;
            assert_eq!(finished["timed_out"], false);
            let history = mcp_successful(
                &client,
                &lease,
                "kivio_thread_read",
                json!({"thread_id":receipt["thread_id"]}),
            )
            .await;
            assert!(history["messages"]
                .as_array()
                .unwrap()
                .iter()
                .any(|message| message["text"] == "partial answer"));
            loop {
                let result = mcp_successful(&client, &lease, "task_status", follow.clone()).await;
                match result["status"].as_str().unwrap() {
                    "queued" | "running" => tokio::time::sleep(Duration::from_millis(30)).await,
                    "completed" => {
                        assert_eq!(result["response"], "partial answer");
                        break;
                    }
                    status => panic!("Unexpected peer task status {status}"),
                }
            }
            let typed_prompt = "Return the typed peer fixture result";
            let schema = json!({"type":"object","required":["count"],"properties":{"count":{"type":"integer"}},"additionalProperties":false});
            let mut typed = json!({"target":{"environment_id":env},"task":typed_prompt,"request_id":"peer-schema","output_schema":schema});
            for extra in [
                "agent",
                "project_id",
                "attachments",
                "provider_id",
                "workspace_strategy",
            ] {
                let mut invalid = typed.clone();
                invalid[extra] = json!("not-permitted");
                assert_eq!(
                    mcp_call(&client, &lease, "delegate_task", invalid).await["isError"],
                    true
                );
            }
            let mut invalid = typed.clone();
            invalid["output_schema"] = json!({"type":"not-a-json-type"});
            assert_eq!(
                mcp_call(&client, &lease, "delegate_task", invalid).await["isError"],
                true
            );
            let typed_receipt =
                mcp_successful(&client, &lease, "delegate_task", typed.clone()).await;
            assert_eq!(typed_receipt["status"], "awaiting_approval");
            assert_eq!(
                receiving.peers.host.views().await[0]["tasks"][0]["output_schema"],
                schema
            );
            typed["output_schema"] = json!({"type":"boolean"});
            assert_eq!(
                mcp_call(&client, &lease, "delegate_task", typed).await["isError"],
                true
            );
            let typed_id = typed_receipt["id"]
                .as_str()
                .unwrap()
                .split(':')
                .next_back()
                .unwrap()
                .parse()
                .unwrap();
            receiving
                .peers
                .host
                .decide(env, typed_id, true)
                .await
                .unwrap();
            let typed_follow = json!({"task_id":typed_receipt["id"]});
            let finished =
                mcp_successful(&client, &lease, "kivio_thread_wait", typed_follow.clone()).await;
            assert_eq!(finished["status"], "completed");
            assert_eq!(finished["output"], json!({"count":42}));
            let output = mcp_successful(&client, &lease, "task_status", typed_follow.clone()).await;
            assert_eq!(output["output_submitted"], true);
            assert_eq!(output["output"], json!({"count":42}));
            assert_eq!(
                mcp_call(&client, &separate_source, "task_status", typed_follow).await["isError"],
                true
            );
            let automatic=mcp_successful(&client,&lease,"delegate_task",json!({"target":{"environment_id":env},"task":typed_prompt,"request_id":"automatic"})).await;
            assert_eq!(automatic["status"], "submitted");
            let expected = format!(
                "Delegated task {} has ended.",
                automatic["id"].as_str().unwrap()
            );
            loop {
                let parent = repository(app).get(app, source).await.unwrap();
                if let Some(notice) = parent
                    .messages
                    .iter()
                    .find(|msg| msg.role == "user" && msg.content.contains(&expected))
                {
                    assert_eq!(
                        notice.delegation_task_id.as_deref(),
                        automatic["id"].as_str()
                    );
                    break;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            assert_eq!(
                mcp_successful(&client, &lease, UNLINK, json!({"environment_id":env})).await
                    ["target_revoked"],
                true
            );
            assert_eq!(
                mcp_call(&client, &lease, "task_status", follow).await["isError"],
                true
            );
        });
    });
}
