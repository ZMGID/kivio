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
                || details.contains("mcp_kivio-server_tool_search")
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

fn verify_delegation(source_agent: &str, target_agent: &str, sandbox: &str) {
    assert!(
        std::env::var_os("KIVIO_TEST_MCP_BRIDGE").is_some_and(|path| Path::new(&path).is_file())
    );
    with_acp_peer("live-tools", |app, directory| {
        assert!(app.manage(OrchestrationQueue::load(&directory.join("queue")).unwrap()));
        let state = app.state::<AppState>();
        state.update_settings_for_test(|s| s.chat_tools.approval_policy = "auto".into());
        tauri::async_runtime::block_on(async {
            tokio::time::timeout(Duration::from_secs(300),async{
                let thread_id=format!("conv_live_delegate_{source_agent}");
                let id=thread_id.as_str();
                let mut parent=conversation(id);
                parent.external_cwd=Some(directory.join("workspace").to_string_lossy().into_owned());
                parent.agent_runtime.external_agent_id=Some(source_agent.into());
                parent.agent_runtime.external_sandbox=Some(sandbox.into());
                repository(app).create(app,parent).await.unwrap();
                let params=json!({"name":"delegate_task","arguments":{
                    "agent":target_agent,"request_id":"live-structured","output_schema":{"type":"object","properties":{"sum":{"type":"integer"}},"required":["sum"],"additionalProperties":false},
                    "task":"Compute 17 + 24. Use Kivio-server tool_call with name kivio_submit_output and arguments {value:{sum:41}}. Read no files, use no shell or other tools. Then reply done."
                }});
                let prompt=format!("Use Kivio-server tool_call with exactly these arguments: {params}. Delegate once, read no files and run no commands. Reply only with the task id. When you later receive the task completion notification, call task_status and reply exactly LIVE_SUM_41 if its validated output sum is 41.");
                let send=send_automation_message_when_idle(app,id,|_|Ok(Some((format!("msg_{}",uuid::Uuid::new_v4()),prompt))),&|_,_|Ok(()));
                tokio::pin!(send);
                let (_,outcome)=loop{
                    tokio::select!{
                        result=&mut send=>break result.unwrap().unwrap(),
                        _=tokio::time::sleep(Duration::from_millis(350))=>answer_fixture_approvals(app,id,target_agent).await
                    }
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
