use super::*;
use crate::chat::commands::send::{send_automation_message_when_idle, AutomationTurnOutcome};
use crate::chat::orchestration_queue::OrchestrationQueue;
use std::time::Duration;

async fn answer_fixture_approvals(app: &AppHandle, thread: &str, target_agent: &str) {
    use crate::chat::protocol::{
        chat_sync_state, ChatPendingInteractionSnapshot, ChatRunSync, ChatSyncRequest,
        CHAT_PROTOCOL_VERSION,
    };
    let runs = chat_sync_state(
        app.clone(),
        ChatSyncRequest {
            protocol_version: CHAT_PROTOCOL_VERSION,
            conversation_id: thread.into(),
            cursors: vec![],
            after: None,
        },
    )
    .await
    .unwrap();
    for run in runs.runs {
        let ChatRunSync::Snapshot { snapshot } = run else {
            continue;
        };
        for pending in snapshot.pending_interactions {
            let ChatPendingInteractionSnapshot::ToolApprovalRequested {
                interaction_id,
                name,
                target,
                arguments_preview,
                ..
            } = pending
            else {
                panic!("Unexpected interaction in CLI fixture")
            };
            let details = format!(
                "{name} {} {arguments_preview}",
                target.as_deref().unwrap_or_default()
            )
            .to_lowercase();
            let approved = (name == crate::chat::interaction_state::DELEGATED_RUNTIME_APPROVAL
                && details.contains(target_agent))
                || name.ends_with("tool_search")
                || name.ends_with("kivio_project_list")
                || name.to_lowercase().ends_with("kivio_generate_image")
                || details.contains("mcp_kivio-server_tool_search")
                || ["delegate_task", "task_status", "orchestrator_capabilities"]
                    .iter()
                    .any(|tool| name.to_lowercase().ends_with(tool))
                || (details.contains("tool_call")
                    && [
                        "delegate_task",
                        "kivio_submit_output",
                        "task_status",
                        "kivio-server",
                    ]
                    .iter()
                    .any(|tool| details.contains(tool)));
            assert!(approved, "Unexpected fixture tool approval: {details}");
            crate::chat::commands::interaction::chat_confirm_tool_call(
                app.clone(),
                app.state::<AppState>(),
                interaction_id,
                true,
                None,
                None,
            )
            .unwrap();
        }
    }
}

pub(crate) async fn handle_approvals(app: &AppHandle, thread: &str, target_agent: &str) {
    loop {
        tokio::time::sleep(Duration::from_millis(350)).await;
        answer_fixture_approvals(app, thread, target_agent).await;
    }
}

#[test]
#[ignore = "requires authenticated Codex and Antigravity CLIs, and KIVIO_TEST_MCP_BRIDGE pointing to the Kivio executable"]
fn installed_codex_delegates_and_receives_antigravity_output() {
    verify_delegation("codex", "antigravity", "workspace-write");
}

#[test]
#[ignore = "requires authenticated Antigravity and Codex CLIs, and KIVIO_TEST_MCP_BRIDGE"]
fn installed_antigravity_delegates_and_receives_codex_output() {
    verify_delegation("antigravity", "codex", "sandbox");
}

pub(crate) fn configure_installed_clis(app: &AppHandle, agents: &[&str]) {
    let state = app.state::<AppState>();
    state.update_settings_for_test(|settings| {
        settings.chat_tools.approval_policy = "auto".into();
        if let Some(path) = std::env::var_os("KIVIO_TEST_CLI_SETTINGS") {
            // Import launch settings only for the CLIs under test, into the isolated workspace.
            let file: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
            for &agent in agents {
                if let Some(config) = file["settings"]["chat"]["externalCliAgents"].get(agent) {
                    settings.chat.external_cli_agents.insert(
                        agent.to_owned(),
                        serde_json::from_value(config.clone()).expect("invalid CLI settings"),
                    );
                }
            }
        }
    });
    crate::external_agents::overrides::sync_from_settings(&state.settings_read());
}

#[test]
#[ignore = "requires configured Claude Code and Pi and KIVIO_TEST_MCP_AGENT selecting the parent CLI"]
fn installed_claude_and_pi_delegate_with_direct_tools() {
    match std::env::var("KIVIO_TEST_MCP_AGENT").as_deref() {
        Ok("claude") => verify_delegation("claude", "pi", "default"),
        Ok("pi") => verify_delegation("pi", "claude", ""),
        _ => panic!("select claude or pi"),
    }
}

#[test]
#[ignore = "requires the installed, configured CLI selected by KIVIO_TEST_MCP_AGENT"]
fn installed_chat_cli_calls_direct_capabilities() {
    let agent = std::env::var("KIVIO_TEST_MCP_AGENT").expect("select an installed CLI");
    verify_direct_tools(&agent, "Call the directly listed Kivio-server orchestrator_capabilities tool with search=codex. Reply with just the scope string returned by the tool. Use no shell, files or other tools.", &["orchestrator_capabilities"], "current_thread_and_direct_children");
}

#[test]
#[ignore = "requires a configured Pi CLI"]
fn installed_pi_calls_a_newly_discovered_tool() {
    verify_direct_tools("pi", "Search Kivio tools for kivio_project_list. Invoke the newly listed kivio_project_list directly. After it returns projects, reply DYNAMIC_LIST_OK.",
        &["tool_search", "kivio_project_list"], "DYNAMIC_LIST_OK");
}

fn verify_direct_tools(agent: &str, prompt: &str, direct: &[&str], expected: &str) {
    with_acp_peer("live-tools", |app, directory| {
        assert!(app.manage(OrchestrationQueue::load(&directory.join("queue")).unwrap()));
        app.manage(crate::app_mcp::TestWireCalls::default());
        configure_installed_clis(app, &[agent]);
        tauri::async_runtime::block_on(async {
            let id = format!("conv_direct_{agent}");
            let mut parent = conversation(&id);
            parent.external_cwd = Some(directory.join("workspace").to_string_lossy().into_owned());
            parent.agent_runtime.external_agent_id = Some(agent.to_owned());
            repository(app).create(app, parent).await.unwrap();
            let send = send_automation_message_when_idle(
                app,
                &id,
                |_| {
                    Ok(Some((
                        format!("msg_{}", uuid::Uuid::new_v4()),
                        prompt.into(),
                    )))
                },
                &|_, _| Ok(()),
            );
            let (_, outcome) = tokio::select! {
                outcome = tokio::time::timeout(Duration::from_secs(180), send) => {
                    outcome.expect("CLI capability check timed out").unwrap().unwrap()
                }
                _ = handle_approvals(app, &id, agent) => unreachable!(),
            };
            match outcome {
                AutomationTurnOutcome::Completed(_) => {}
                AutomationTurnOutcome::Failed(detail) => panic!("{agent} turn failed: {detail}"),
                AutomationTurnOutcome::Interrupted => panic!("{agent} turn interrupted"),
            }
            let stored = repository(app).get(app, &id).await.unwrap();
            let observed = app.state::<crate::app_mcp::TestWireCalls>();
            for name in direct {
                assert!(
                    observed
                        .0
                        .lock()
                        .contains(&(id.clone(), (*name).to_owned())),
                    "{agent} did not call {name} directly"
                );
            }
            assert!(
                stored
                    .messages
                    .iter()
                    .any(|m| m.role == "assistant" && m.content.contains(expected)),
                "{agent} did not report {expected}"
            );
        });
    });
}

fn verify_delegation(source_agent: &str, target_agent: &str, sandbox: &str) {
    assert!(
        std::env::var_os("KIVIO_TEST_MCP_BRIDGE").is_some_and(|path| Path::new(&path).is_file())
    );
    with_acp_peer("live-tools", |app, directory| {
        assert!(app.manage(OrchestrationQueue::load(&directory.join("queue")).unwrap()));
        app.manage(crate::app_mcp::TestWireCalls::default());
        configure_installed_clis(app, &[source_agent, target_agent]);
        tauri::async_runtime::block_on(async {
            tokio::time::timeout(Duration::from_secs(300),async{
                let thread_id=format!("conv_live_delegate_{source_agent}");
                let id=thread_id.as_str();
                let mut parent=conversation(id);
                parent.external_cwd=Some(directory.join("workspace").to_string_lossy().into_owned());
                parent.agent_runtime.external_agent_id=Some(source_agent.into());
                parent.agent_runtime.external_sandbox=(!sandbox.is_empty()).then(|| sandbox.into());
                repository(app).create(app,parent).await.unwrap();
                let params=json!({
                    "agent":target_agent,"request_id":"live-structured","output_schema":{"type":"object","properties":{"sum":{"type":"integer"}},"required":["sum"],"additionalProperties":false},
                    "task":"Compute 17 + 24. Use Kivio-server tool_call with name kivio_submit_output and arguments {value:{sum:41}}. Read no files, use no shell or other tools. Then reply done."
                });
                let prompt=format!("Call the directly listed Kivio-server delegate_task tool with these exact arguments: {params}. Do not use tool_search or tool_call for delegation. Delegate once, read no files and run no commands. Reply only with the task id. When you later receive the task completion notification, call task_status and reply exactly LIVE_SUM_41 if its validated output sum is 41.");
                let send=send_automation_message_when_idle(app,id,|_|Ok(Some((format!("msg_{}",uuid::Uuid::new_v4()),prompt))),&|_,_|Ok(()));
                let (_, outcome) = tokio::select! {
                    result = send => result.unwrap().unwrap(),
                    _ = handle_approvals(app, id, target_agent) => unreachable!(),
                };
                assert!(matches!(outcome,AutomationTurnOutcome::Completed(_)),"Source CLI delegation did not complete");
                let queue=app.state::<OrchestrationQueue>();
                let job=queue.lookup_request(id,"delegate:live-structured").expect("Source CLI must really delegate");
                let client=reqwest::Client::builder().no_proxy().build().unwrap();
                let lease=crate::app_mcp::issue_chat_credential(app,id,crate::app_mcp::ChatMcpClient::Standard).await.unwrap();
                mcp_initialize(&client,&lease).await;
                let mut previous=None;
                loop {
                    answer_fixture_approvals(app,&job.thread_id,target_agent).await;
                    answer_fixture_approvals(app,id,target_agent).await;
                    // Reading task_status acknowledges completion. Observe the queue until Codex receives its own wake.
                    let current=queue.lookup_request(id,"delegate:live-structured").unwrap();
                    if previous.as_ref()!=Some(&current.status){
                        eprintln!("Real delegated task {} transitioned to {:?}",current.id,current.status);
                        previous=Some(current.status);
                    }
                    use crate::chat::orchestration_queue::QueueStatus;
                    match current.status {
                        QueueStatus::Queued|QueueStatus::Running|QueueStatus::WaitingForChildren|QueueStatus::Steering=>{},
                        QueueStatus::Completed=>{
                            let parent=repository(app).get(app,id).await.unwrap();
                            if parent.messages.iter().any(|m|m.role=="assistant" && m.content.trim()=="LIVE_SUM_41"){
                                let observed = app.state::<crate::app_mcp::TestWireCalls>();
                                for name in ["delegate_task","task_status"] {
                                    assert!(observed.0.lock().contains(&(thread_id.clone(),name.to_owned())), "{source_agent} did not call {name} directly");
                                }
                                let status=mcp_successful(&client,&lease,"task_status",json!({"task_id":job.id})).await;
                                assert_eq!(status["output"],json!({"sum":41}));
                                break;
                            }
                        }
                        _=>panic!("Delegated task outcome: {:?} {:?}",current.status,current.error),
                    }
                    tokio::time::sleep(Duration::from_millis(350)).await;
                }
            }).await.expect("Source CLI did not receive the completion notification within five minutes");
        });
    });
}
