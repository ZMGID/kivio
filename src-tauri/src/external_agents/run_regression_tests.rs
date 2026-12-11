use super::*;
use crate::chat::repository::repository;
use serde_json::{json, Value};
use std::path::Path;
use tauri::Manager;

#[path = "live_orchestration_test.rs"]
pub(crate) mod live_orchestration_test;

const PEER: &str = r#"
import json, pathlib, sys
sys.stdin.reconfigure(encoding='utf-8', errors='strict')
root = pathlib.Path(__file__).parent
if '--version' in sys.argv:
    print('fixture 1.0.0')
    sys.exit(0)
if 'models' in sys.argv:
    sys.exit(0)
mode = (root / 'mode').read_text()
if mode == 'cross-agent':
    assert 'acp' in sys.argv and '--sandbox' in sys.argv, sys.argv
    assert '--dangerously-skip-permissions' not in sys.argv, sys.argv
    assert '--add-dir' not in sys.argv, sys.argv
native = 'fixture-native'
def send(value):
    print(json.dumps(dict(jsonrpc='2.0', **value)), flush=True)
def connect_mcp(server):
    import urllib.request
    client = urllib.request.build_opener(urllib.request.ProxyHandler({}))
    headers = {h['name']: h['value'] for h in server['headers']}
    headers['Content-Type'] = 'application/json'
    def rpc(method, params, rid=1):
        body = dict(jsonrpc='2.0', method=method, params=params)
        if rid is not None: body['id'] = rid
        request = urllib.request.Request(server['url'], data=json.dumps(body).encode(), headers=headers)
        with client.open(request, timeout=5) as response:
            return json.loads(response.read() or b'{}')
    rpc('initialize', dict(protocolVersion='2025-11-25',capabilities={},clientInfo=dict(name='fixture',version='1')))
    rpc('notifications/initialized', {}, None)
    return rpc
def submit_peer_result(server):
    rpc = connect_mcp(server)
    def submit(value):
        return rpc('tools/call', dict(name='tool_call', arguments=dict(name='kivio_submit_output',arguments=dict(value=value))), 2)['result']
    assert submit(dict(count='invalid'))['isError']
    assert not submit(dict(count=42))['isError']
if mode == 'schedule-discovery':
    from scheduled_cli_peer import run
    run(root, connect_mcp, send)
    sys.exit(0)
for line in sys.stdin:
    request = json.loads(line)
    if mode not in ('peer-output', 'user-message'):
        with (root / 'wire.jsonl').open('a', encoding='utf-8') as log:
            log.write(json.dumps(request) + '\n')
    method = request.get('method')
    rid = request.get('id')
    if method == 'initialize':
        if mode == 'fail-first-init' and not (root / 'init-failed').exists():
            (root / 'init-failed').write_text('1')
            send(dict(id=rid, error=dict(code=-32000, message='ACP handshake timeout')))
            continue
        caps = dict(loadSession=mode != 'no-load', mcpCapabilities=dict(http=mode in ('peer-output', 'user-message')))
        if mode == 'fail-first-init':
            caps['_meta'] = dict(antigravity=dict(systemPrompt=dict(append=True)))
        send(dict(id=rid, result=dict(protocolVersion=1, agentCapabilities=caps)))
    elif method in ('session/new', 'session/load'):
        if mode == 'fail-first-load' and method == 'session/load' and not (root / 'load-failed').exists():
            (root / 'load-failed').write_text('1')
            send(dict(id=rid, error=dict(code=-32000, message='ACP handshake timeout')))
            continue
        if mode in ('peer-output', 'user-message'): mcp = next(iter(request['params']['mcpServers']), None)
        result = dict(sessionId=native, configOptions=[dict(id='effort', category='reasoning')],
            models=dict(currentModelId='fixture-model', availableModels=[dict(modelId='fixture-model', name='Fixture')]))
        if mode == 'opencode-slash':
            result['availableCommands'] = [dict(name='listed')]
            result['modes'] = dict(currentModeId='build', availableModes=[dict(id='build'), dict(id='plan')])
        send(dict(id=rid, result=result))
    elif method == 'session/set_config_option':
        marker = root / 'config-failed'
        if mode == 'history' and not marker.exists():
            marker.write_text('failed before prompt')
            sys.exit(0)
        send(dict(id=rid, result={}))
    elif method == 'session/prompt':
        if mode == 'detached-progress':
            child = '00000000-0000-4000-8000-000000000011'
            def update(method, kind, **fields):
                send(dict(method=method, params=dict(sessionId=native, update=dict(sessionUpdate=kind, **fields))))
            update('session/update', 'tool_call', toolCallId='launch', title='Spawn Subagent',
                   rawInput=dict(description='Audit', subagentType='research', variant='task'))
            update('session/update', 'tool_call_update', toolCallId='launch', status='completed',
                   rawOutput=dict(text=f'subagent_id: {child}\nUse get_command_or_subagent_output to inspect.'))
            update('session/update', 'agent_message_chunk', content=dict(type='text', text='Dispatched'))
            send(dict(id=rid, result=dict(stopReason='end_turn')))
            for step in ['first', 'second']:
                update('_x.ai/session/update', 'subagent_progress', child_session_id=child, tools_used=[step])
            update('_x.ai/session/update', 'subagent_finished', child_session_id=child, status='completed', output='Final')
            continue
        if mode == 'opencode-slash' and request['params']['prompt'][0]['text'] != '/unlisted-alias':
            send(dict(id=rid, result=dict(stopReason='end_turn')))
            continue
        if mode == 'peer-output' and 'Return the typed peer fixture result' in json.dumps(request) and 'this JSON Schema using kivio_submit_output' in json.dumps(request):
            submit_peer_result(mcp)
        if mode == 'user-message':
            rpc = connect_mcp(mcp)
            for index, text in enumerate(['**Report** with provider receipt', '**Report** without provider receipt']):
                args = dict(message=text)
                name = 'mcp__Kivio-server__send_to_user'
                if index == 0:
                    send(dict(method='session/update', params=dict(sessionId=native, update=dict(
                        sessionUpdate='tool_call', toolCallId='message-1', name=name, title=name,
                        rawInput=args, status='in_progress'))))
                result = rpc('tools/call', dict(name='tool_call',arguments=dict(name='send_to_user',arguments=args)), 2 + index)['result']
                assert not result['isError'] and result['structuredContent']['sent'], result
                if index == 0:
                    send(dict(method='session/update', params=dict(sessionId=native, update=dict(
                        sessionUpdate='tool_call_update', toolCallId='message-1', status='completed',
                        content=[dict(type='content', content=dict(type='text', text=json.dumps(result['structuredContent'])))]))))
        if mode == 'orchestration-before-restart' and 'admitted hold marker' in json.dumps(request):
            continue
        send(dict(method='session/update', params=dict(sessionId=native,
            update=dict(sessionUpdate='agent_message_chunk', content=dict(type='text', text='partial answer')))))
        if mode == 'error':
            send(dict(id=rid, error=dict(code=-32000, message='fixture terminal failure')))
        else:
            send(dict(id=rid, result=dict(stopReason='cancelled' if mode == 'cancel' else 'end_turn')))
    elif rid is not None:
        send(dict(id=rid, result={}))
"#;

pub(crate) fn isolated_peer_test() -> bool {
    if std::env::var_os("KIVIO_ACP_REGRESSION_CHILD").is_some() {
        return false;
    }
    let current = std::thread::current();
    // A CLI grandchild may outlive the fixture. Waiting on pipe EOF would hang the parent test.
    let log = tempfile::NamedTempFile::new().unwrap();
    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            current.name().unwrap(),
            "--exact",
            "--nocapture",
            "--test-threads=1",
        ])
        .env("KIVIO_ACP_REGRESSION_CHILD", "1")
        .stdout(log.as_file().try_clone().unwrap())
        .stderr(log.as_file().try_clone().unwrap())
        .status()
        .unwrap();
    assert!(
        status.success(),
        "isolated ACP regression failed\n{}",
        std::fs::read_to_string(log.path()).unwrap_or_default()
    );
    true
}

pub(crate) fn run_peer<F: std::future::Future>(run: F) -> F::Output {
    tauri::async_runtime::block_on(async {
        tokio::time::timeout(std::time::Duration::from_secs(30), run)
            .await
            .expect("controlled ACP caller did not settle within 30 seconds")
    })
}

pub(crate) fn with_acp_peer(mode: &str, test: impl FnOnce(&AppHandle, &Path)) {
    let directory = tempfile::tempdir().unwrap();
    with_acp_peer_at(mode, directory.path(), test);
}

fn with_acp_peer_at(mode: &str, directory: &Path, test: impl FnOnce(&AppHandle, &Path)) {
    let data = directory.join("data");
    let workspace = directory.join("workspace");
    let home = directory.join("home");
    std::fs::create_dir_all(&home).unwrap();
    std::env::set_var("GROK_HOME", &home);
    if mode == "schedule-discovery" {
        std::env::set_var("DSH_HOME", directory.join("dsh-home"));
        std::fs::copy(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("src/external_agents/fixtures/scheduled_cli_peer.py"),
            directory.join("scheduled_cli_peer.py"),
        )
        .unwrap();
    }
    std::fs::create_dir_all(&workspace).unwrap();
    std::fs::write(directory.join("peer.py"), PEER).unwrap();
    std::fs::write(directory.join("mode"), mode).unwrap();
    let binary = {
        let path = directory.join("peer.cmd");
        std::fs::write(&path, "@echo off\r\npython -u \"%~dp0peer.py\" %*\r\n").unwrap();
        path
    };
    let mut previous = crate::settings::Settings::default();
    previous.chat.external_cli_agents = crate::external_agents::registry::AGENT_DEFS
        .iter()
        .filter_map(|def| {
            crate::external_agents::overrides::agent_config(def.id)
                .map(|config| (def.id.into(), config))
        })
        .collect();
    struct Restore(crate::settings::Settings);
    impl Drop for Restore {
        fn drop(&mut self) {
            crate::external_agents::overrides::sync_from_settings(&self.0);
        }
    }
    let _restore = Restore(previous);
    let state = AppState::new_headless(
        crate::settings::Settings::default(),
        directory.join("usage"),
    );
    state.update_settings_for_test(|settings| {
        settings.chat_memory.enabled = false;
        settings.chat_tools.request_debug_enabled = mode == "diagnostics";
        settings.chat_tools.native_tools.working_directory =
            workspace.to_string_lossy().into_owned();
        settings.chat.external_cli_agents.insert(
            "grok".into(),
            crate::settings::ExternalCliAgentConfig {
                path: binary.to_string_lossy().into_owned(),
                env: vec![crate::settings::CliEnvVar {
                    key: "GROK_HOME".into(),
                    value: home.to_string_lossy().into_owned(),
                }],
                ..Default::default()
            },
        );
        if mode == "cross-agent" {
            settings.chat.external_cli_agents.insert(
                "antigravity".into(),
                crate::settings::ExternalCliAgentConfig {
                    path: binary.to_string_lossy().into_owned(),
                    ..Default::default()
                },
            );
        }
        if mode == "opencode-slash" {
            settings
                .chat
                .external_cli_agents
                .entry("opencode".into())
                .or_default()
                .path = binary.to_string_lossy().into_owned();
        }
        if matches!(mode, "delegation-catalog" | "schedule-discovery") {
            for def in crate::external_agents::registry::AGENT_DEFS {
                settings
                    .chat
                    .external_cli_agents
                    .entry(def.id.into())
                    .or_default()
                    .path = binary.to_string_lossy().into_owned();
            }
        }
    });
    crate::external_agents::overrides::sync_from_settings(&state.settings_read());
    std::fs::create_dir_all(&data).unwrap();
    std::fs::write(
        data.join("settings.json"),
        serde_json::to_vec(&json!({
            "settings": state.settings_read().clone()
        }))
        .unwrap(),
    )
    .unwrap();
    let mut context = tauri::generate_context!();
    context.config_mut().identifier = data.to_string_lossy().into_owned();
    context.config_mut().app.windows.clear();
    let application = tauri::Builder::default()
        .any_thread()
        .manage(state)
        .manage(crate::chat::repository::ConversationRepository::default())
        .manage(crate::app_mcp::KivioServer::default())
        .build(context)
        .unwrap();
    test(application.handle(), directory);
}

pub(crate) fn conversation(id: &str) -> Conversation {
    serde_json::from_value(json!({
        "id":id,"title":"ACP regression","provider_id":"","model":"",
        "messages":[],"created_at":1,"updated_at":1,
        "agent_runtime":{"kind":"external","externalAgentId":"grok"}
    }))
    .unwrap()
}

fn message(id: &str, role: &str, text: &str) -> crate::chat::ChatMessage {
    serde_json::from_value(json!({"id":id,"role":role,"content":text,"timestamp":1})).unwrap()
}

pub(crate) async fn mcp_rpc(
    client: &reqwest::Client,
    lease: &crate::app_mcp::McpCredential,
    request: Value,
) -> Value {
    let response = client
        .post(&lease.url)
        .bearer_auth(lease.authorization.strip_prefix("Bearer ").unwrap())
        .json(&request)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    if response.status() == reqwest::StatusCode::ACCEPTED {
        return Value::Null;
    }
    response.json().await.unwrap()
}
pub(crate) async fn mcp_call(
    client: &reqwest::Client,
    lease: &crate::app_mcp::McpCredential,
    name: &str,
    args: Value,
) -> Value {
    static NEXT_CALL: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1000);
    let request_id = NEXT_CALL.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let reply = mcp_rpc(client, lease, json!({"jsonrpc":"2.0","id":request_id,"method":"tools/call","params":{"name":"tool_call","arguments":{"name":name,"arguments":args}}})).await;
    if let Some(error) = reply.get("error") {
        // Omitted tools are rejected at the discovery boundary, before a tool result exists.
        assert_eq!(
            error["code"], -32602,
            "unexpected MCP transport error: {reply}"
        );
        assert!(
            error["message"]
                .as_str()
                .is_some_and(|s| s.contains("Unknown deferred tool")),
            "unexpected MCP error: {reply}"
        );
        return json!({"isError":true,"protocolError":error});
    }
    reply["result"].clone()
}
pub(crate) async fn mcp_successful(
    client: &reqwest::Client,
    lease: &crate::app_mcp::McpCredential,
    name: &str,
    args: Value,
) -> Value {
    let result = mcp_call(client, lease, name, args).await;
    assert_eq!(result["isError"], false, "{name}: {result}");
    result["structuredContent"].clone()
}

pub(crate) async fn mcp_initialize(
    client: &reqwest::Client,
    lease: &crate::app_mcp::McpCredential,
) -> Value {
    let init = mcp_rpc(client, lease, json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"orchestration-test","version":"1"}}})).await;
    assert_eq!(init["result"]["serverInfo"]["name"], "Kivio-server");
    mcp_rpc(
        client,
        lease,
        json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
    )
    .await;
    init
}

#[test]
fn local_cli_processes_discover_and_create_conversation_schedules() {
    use crate::chat::commands::send::{send_automation_message_when_idle, AutomationTurnOutcome};
    use crate::chat::orchestration_queue::OrchestrationQueue;
    use crate::external_agents::registry::AGENT_DEFS;
    use crate::scheduled_tasks::{self, types::ScheduleRule};
    if isolated_peer_test() {
        return;
    }
    with_acp_peer("schedule-discovery", |app, directory| {
        assert!(app.manage(OrchestrationQueue::load(&directory.join("queue")).unwrap()));
        assert!(app.manage(scheduled_tasks::ScheduledTasks::load(directory.join("tasks")).unwrap()));
        for def in AGENT_DEFS {
            eprintln!("Testing chat scheduling with {}", def.id);
            run_peer(async {
                let id = format!("conv_schedule_{}", def.id);
                let mut chat = conversation(&id);
                chat.external_cwd =
                    Some(directory.join("workspace").to_string_lossy().into_owned());
                chat.agent_runtime.external_agent_id = Some(def.id.into());
                if def.id == "dsh" {
                    chat.agent_runtime.external_model = Some("deepseek-account:fixture".into());
                }
                repository(app).create(app, chat).await.unwrap();
                let (_, outcome) = send_automation_message_when_idle(
                    app,
                    &id,
                    |_| {
                        Ok(Some((
                            format!("msg_{}", uuid::Uuid::new_v4()),
                            "Schedule a daily news brief".into(),
                        )))
                    },
                    &|_, _| Ok(()),
                )
                .await
                .unwrap()
                .unwrap();
                match outcome {
                    AutomationTurnOutcome::Completed(_) => {}
                    AutomationTurnOutcome::Failed(error) => panic!("{}: {error}", def.id),
                    AutomationTurnOutcome::Interrupted => panic!("{} interrupted", def.id),
                }
                let service = scheduled_tasks::service(app);
                let tasks: Vec<_> = service
                    .list()
                    .into_iter()
                    .filter(|task| task.conversation_id == id)
                    .collect();
                assert_eq!(tasks.len(), 1, "{}", def.id);
                assert_eq!(tasks[0].prompt, "Collect the news");
                assert_eq!(
                    tasks[0].schedule,
                    ScheduleRule::Daily { hour: 9, minute: 0 }
                );
                assert!(service.runs(&tasks[0].id).unwrap().is_empty());
            });
        }
    });
}

#[test]
fn kivio_user_messages_are_saved_with_or_without_an_acp_receipt() {
    use crate::chat::commands::send::{send_automation_message_when_idle, AutomationTurnOutcome};
    use crate::chat::orchestration_queue::OrchestrationQueue;
    if isolated_peer_test() {
        return;
    }
    with_acp_peer("user-message", |app, directory| {
        assert!(app.manage(OrchestrationQueue::load(&directory.join("queue")).unwrap()));
        run_peer(async {
            let source = "conv_mcp_user_message";
            let mut chat = conversation(source);
            chat.external_cwd = Some(directory.join("workspace").to_string_lossy().into_owned());
            repository(app).create(app, chat).await.unwrap();
            let (_, outcome) = send_automation_message_when_idle(
                app,
                source,
                |_| {
                    Ok(Some((
                        format!("msg_{}", uuid::Uuid::new_v4()),
                        "Deliver both messages".into(),
                    )))
                },
                &|_, _| Ok(()),
            )
            .await
            .unwrap()
            .unwrap();
            match outcome {
                AutomationTurnOutcome::Completed(_) => {}
                AutomationTurnOutcome::Failed(error) => panic!("MCP fixture turn failed: {error}"),
                AutomationTurnOutcome::Interrupted => panic!("MCP fixture turn was interrupted"),
            }
            let reloaded = crate::chat::repository::ConversationRepository::default()
                .get(app, source)
                .await
                .unwrap();
            let answer = reloaded.messages.last().unwrap();
            let messages = answer
                .tool_calls
                .iter()
                .map(|record| {
                    record.structured_content.as_ref().unwrap()["kivioMessage"]
                        .as_str()
                        .unwrap()
                })
                .collect::<Vec<_>>();
            assert_eq!(
                messages,
                [
                    "**Report** with provider receipt",
                    "**Report** without provider receipt"
                ]
            );
            assert!(answer
                .segments
                .iter()
                .any(|segment| segment.tool_call_id.as_deref() == Some("message-1")));
        });
    });
}

#[test]
fn scheduled_task_editor_routes_new_cli_threads_and_records_the_actual_reply() {
    if isolated_peer_test() {
        return;
    }
    use crate::scheduled_tasks::{
        self, commands,
        types::{RunStatus, ScheduledTaskInput},
    };
    for (mode, expected) in [
        ("complete", RunStatus::Succeeded),
        ("error", RunStatus::Failed),
        ("cancel", RunStatus::Interrupted),
    ] {
        with_acp_peer(mode, |app, directory| {
            assert!(
                app.manage(scheduled_tasks::ScheduledTasks::load(directory.join("tasks")).unwrap())
            );
            run_peer(async {
                let draft = |target| {
                    serde_json::from_value::<ScheduledTaskInput>(json!({
                        "name":"Scheduled CLI task","prompt":"scheduled editor marker",
                        "schedule":{"kind":"webhook"},"target":target,
                    }))
                    .unwrap()
                };
                let runtime = json!({"kind":"external","externalAgentId":"grok",
                    "externalModel":"fixture-model","externalSandbox":"ask"});
                for target in [
                    json!({"kind":"newConversation","agentRuntime":{"kind":"external"}}),
                    json!({"kind":"newConversation","agentRuntime":runtime,"providerId":"p","model":"m"}),
                ] {
                    assert!(commands::scheduled_task_save(app.clone(), draft(target))
                        .await
                        .is_err());
                }
                if mode == "complete" {
                    app.state::<AppState>()
                        .update_settings_for_test(|settings| {
                            settings.chat.default_agent_runtime =
                                serde_json::from_value(runtime.clone()).unwrap();
                            settings.providers.push(
                                serde_json::from_value(json!({
                                    "id":"p","name":"p","baseUrl":"http://localhost"
                                }))
                                .unwrap(),
                            );
                        });
                    for (target, expected_kind) in [
                        (json!({"kind":"newConversation"}), "external"),
                        (
                            json!({"kind":"newConversation","providerId":"p","model":"m"}),
                            "builtin",
                        ),
                        (
                            json!({"kind":"newConversation","agentRuntime":{"kind":"chat"},"providerId":"p","model":"m"}),
                            "chat",
                        ),
                    ] {
                        let saved = commands::scheduled_task_save(app.clone(), draft(target))
                            .await
                            .unwrap();
                        let thread = repository(app)
                            .get(app, &saved.conversation_id)
                            .await
                            .unwrap();
                        assert_eq!(
                            serde_json::to_value(thread.agent_runtime.kind).unwrap(),
                            expected_kind
                        );
                    }
                }
                let target = json!({"kind":"newConversation","agentRuntime":runtime});
                let task = commands::scheduled_task_save(app.clone(), draft(target))
                    .await
                    .unwrap();
                let conversation = repository(app)
                    .get(app, &task.conversation_id)
                    .await
                    .unwrap();
                assert_eq!(conversation.title, task.name);
                assert_eq!(
                    conversation.agent_runtime.external_agent_id.as_deref(),
                    Some("grok")
                );
                assert_eq!(
                    conversation.agent_runtime.external_model.as_deref(),
                    Some("fixture-model")
                );
                assert_eq!(
                    conversation.agent_runtime.external_sandbox.as_deref(),
                    Some("ask")
                );
                if mode == "error" {
                    let mut previous = conversation.clone();
                    previous.agent_runtime = Default::default();
                    let goal = crate::chat::goal::start(&mut previous, "retained goal").unwrap();
                    repository(app)
                        .mutate(app, &task.conversation_id, |thread| {
                            thread.goal_state = Some(goal);
                            Ok(())
                        })
                        .await
                        .unwrap();
                }
                if mode == "complete" {
                    repository(app)
                        .mutate(app, &task.conversation_id, |thread| {
                            thread.reply_models = serde_json::from_value(json!([
                                {"provider_id":"p","model":"first"},
                                {"provider_id":"p","model":"second"}
                            ]))
                            .unwrap();
                            Ok(())
                        })
                        .await
                        .unwrap();
                }
                let run = commands::scheduled_task_run_now(app.clone(), task.id.clone()).unwrap();
                loop {
                    let history =
                        commands::scheduled_task_runs(app.clone(), task.id.clone()).unwrap();
                    let latest = history.iter().find(|item| item.id == run.id).unwrap();
                    if latest.status.is_terminal() {
                        assert_eq!(latest.status, expected, "{mode}: {latest:?}");
                        assert_eq!(latest.error.is_some(), expected == RunStatus::Failed);
                        if mode == "error" {
                            let summary = latest.error.as_deref().unwrap();
                            assert!(summary.contains("Grok"), "{summary}");
                            assert!(
                                !summary.contains("partial answer")
                                    && !summary.contains("fixture terminal failure")
                            );
                        }
                        break;
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(30)).await;
                }
                let thread = repository(app)
                    .get(app, &task.conversation_id)
                    .await
                    .unwrap();
                assert_eq!(thread.messages[0].content, "scheduled editor marker");
                assert!(thread.messages[0].group_id.is_none());
                assert!(thread.messages[1].content.contains("partial answer"));
                if mode == "error" {
                    assert_eq!(
                        thread.goal_state.unwrap().status,
                        crate::chat::types::GoalStatus::Paused
                    );
                }
                app.state::<AppState>()
                    .external_live_sessions()
                    .close_all()
                    .await;
            });
        });
    }
}

#[test]
fn kivio_server_orchestration_runs_threads_queues_delegates_and_schedules() {
    if isolated_peer_test() {
        return;
    }
    with_acp_peer("orchestration", |app, directory| {
        use crate::chat::orchestration_queue::OrchestrationQueue;
        use crate::scheduled_tasks::{
            self,
            types::{RunStatus, RunTrigger, ScheduleRule, ScheduledTaskInput, TaskTarget},
        };
        use std::time::Duration;

        assert!(app.manage(OrchestrationQueue::load(&directory.join("queue")).unwrap()));
        assert!(app.manage(scheduled_tasks::ScheduledTasks::load(directory.join("tasks")).unwrap()));
        let state = app.state::<AppState>();
        state.update_settings_for_test(|settings| {
            settings.chat_tools.approval_policy = "auto".into();
            settings.chat_tools.native_tools.scheduled_tasks = true;
        });

        run_peer(async {
            const OWNER: &str = "conv_mcp_orchestration_owner";
            const OTHER: &str = "conv_mcp_orchestration_other";
            for id in [OWNER, OTHER] {
                repository(app).create(app, conversation(id)).await.unwrap();
            }
            let owner = crate::app_mcp::issue_chat_credential(
                app,
                OWNER,
                crate::app_mcp::ChatMcpClient::Standard,
            )
            .await
            .unwrap();
            repository(app)
                .mutate(app, OTHER, |thread| {
                    thread.agent_runtime.external_sandbox = Some("read-only".into());
                    Ok(())
                })
                .await
                .unwrap();
            let other = crate::app_mcp::issue_chat_credential(
                app,
                OTHER,
                crate::app_mcp::ChatMcpClient::Standard,
            )
            .await
            .unwrap();
            repository(app)
                .mutate(app, OTHER, |thread| {
                    thread.agent_runtime.external_sandbox = None;
                    Ok(())
                })
                .await
                .unwrap();
            let client = reqwest::Client::builder().no_proxy().build().unwrap();
            for lease in [&owner, &other] {
                mcp_initialize(&client, lease).await;
            }
            fn tool_names(list: &Value) -> Vec<&str> {
                list["result"]["tools"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|tool| tool["name"].as_str().unwrap())
                    .collect()
            }

            let list_request = json!({"jsonrpc":"2.0","id":2,"method":"tools/list"});
            let list = mcp_rpc(&client, &owner, list_request.clone()).await;
            let listed = list["result"]["tools"].as_array().unwrap();
            let core = ["orchestrator_capabilities", "delegate_task", "task_status"];
            for (kind, prefix) in [
                (
                    crate::app_mcp::ChatMcpClient::Standard,
                    &["html_render", "tool_search", "tool_call"][..],
                ),
                (
                    crate::app_mcp::ChatMcpClient::Antigravity,
                    &["tool_search", "tool_call"][..],
                ),
                (
                    crate::app_mcp::ChatMcpClient::Gemini(Default::default()),
                    &["html_render", "tool_search", "tool_call", "kivio_ask_user"][..],
                ),
            ] {
                let antigravity = matches!(kind, crate::app_mcp::ChatMcpClient::Antigravity);
                let lease = crate::app_mcp::issue_chat_credential(app, OWNER, kind)
                    .await
                    .unwrap();
                let init = mcp_initialize(&client, &lease).await;
                assert!(init["result"]["instructions"]
                    .as_str()
                    .unwrap()
                    .contains("schedule"));
                let response = mcp_rpc(&client, &lease, list_request.clone()).await;
                assert_eq!(tool_names(&response), [prefix, &core].concat());
                let tools = response["result"]["tools"].as_array().unwrap();
                let search = tools
                    .iter()
                    .find(|tool| tool["name"] == "tool_search")
                    .unwrap();
                assert!(search["description"].as_str().unwrap().contains("schedule"));
                let schedule = mcp_rpc(&client, &lease, json!({"jsonrpc":"2.0","id":22,
                    "method":"tools/call","params":{"name":"tool_search","arguments":{"query":"schedule"}}})).await;
                assert_eq!(
                    schedule["result"]["structuredContent"]["tools"][0]["name"],
                    "schedule"
                );
                if antigravity {
                    for name in [
                        "pull_request_read",
                        "pull_request_list",
                        "list_thread_pull_requests",
                        "watch_pull_request",
                        "unwatch_pull_request",
                        "ci_logs",
                        "ci_rerun",
                    ] {
                        let found =
                            mcp_successful(&client, &lease, "tool_search", json!({"query": name}))
                                .await;
                        assert_eq!(found["tools"][0]["name"], name);
                        assert!(found["tools"][0]["inputSchema"].is_object());
                    }
                    let delegate = response["result"]["tools"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .find(|tool| tool["name"] == "delegate_task")
                        .unwrap();
                    let schema = &delegate["inputSchema"];
                    assert!(schema["properties"]["agent"].is_object());
                    assert!(schema["properties"]["target"].is_object());
                    assert!(schema.get("oneOf").is_none());
                }
            }
            state.update_settings_for_test(|settings| {
                settings.chat_tools.native_tools.scheduled_tasks = false
            });
            let disabled = crate::app_mcp::issue_chat_credential(
                app,
                OWNER,
                crate::app_mcp::ChatMcpClient::Standard,
            )
            .await
            .unwrap();
            let init = mcp_initialize(&client, &disabled).await;
            assert!(init["result"].get("instructions").is_none());
            let response = mcp_rpc(&client, &disabled, list_request.clone()).await;
            let tools = response["result"]["tools"].as_array().unwrap();
            let search = tools
                .iter()
                .find(|tool| tool["name"] == "tool_search")
                .unwrap();
            assert!(!search["description"].as_str().unwrap().contains("schedule"));
            assert_eq!(
                mcp_call(&client, &owner, "schedule", json!({"action":"list"})).await["isError"],
                true
            );
            state.update_settings_for_test(|settings| {
                settings.chat_tools.native_tools.scheduled_tasks = true
            });
            let read_only = mcp_rpc(&client, &other, list_request).await;
            assert!(!tool_names(&read_only).contains(&"delegate_task"));
            let unauthorized = mcp_rpc(
                &client,
                &other,
                json!({
                    "jsonrpc":"2.0", "id":3, "method":"tools/call",
                    "params":{"name":"delegate_task","arguments":{"task":"must be denied"}}
                }),
            )
            .await;
            assert_eq!(unauthorized["error"]["code"], -32602);
            let names = mcp_rpc(&client,&owner,json!({"jsonrpc":"2.0","id":23,"method":"tools/call","params":{"name":"tool_search","arguments":{"query":"","names_only":true}}})).await;
            let names = names["result"]["structuredContent"]["names"]
                .as_array()
                .unwrap();
            for name in [
                "delegate_task",
                "kivio_workflow",
                "kivio_theme",
                "kivio_thread_send_attachments",
                "pull_request_list",
                "kivio_submit_output",
            ] {
                assert!(names.iter().any(|listed| listed == name), "missing {name}");
            }
            eprintln!("Standard local CLI catalog: {} eager tools ({} JSON bytes), {} searchable names ({} JSON bytes).",
                listed.len(), serde_json::to_vec(listed).unwrap().len(), names.len(), serde_json::to_vec(names).unwrap().len());
            // Every name the compact inventory advertises must have a recoverable input schema.
            for name in names {
                let result=mcp_rpc(&client,&owner,json!({"jsonrpc":"2.0","id":24,"method":"tools/call","params":{"name":"tool_search","arguments":{"query":name}}})).await;
                let first = &result["result"]["structuredContent"]["tools"][0];
                assert_eq!(
                    &first["name"], name,
                    "Deferred tool schema missing for {name}"
                );
                assert!(first["inputSchema"].is_object());
                if let Some(direct) = listed.iter().find(|tool| &tool["name"] == name) {
                    assert_eq!(
                        direct, first,
                        "direct and searchable schemas diverged for {name}"
                    );
                }
            }
            let env = mcp_successful(&client, &owner, "kivio_environment", json!({})).await;
            assert_eq!(env["os"], std::env::consts::OS);
            let staged = mcp_successful(
                &client,
                &owner,
                "kivio_attachment_prepare_upload",
                json!({"name":"sample.txt","data_base64":"S2l2aW8="}),
            )
            .await;
            let id = staged["id"].as_str().unwrap();
            assert!(
                mcp_call(&client, &other, "kivio_environment", json!({})).await["isError"] == true
            );
            assert_eq!(
                mcp_call(&client, &other, "kivio_thread_read", json!({})).await["isError"],
                true
            );
            assert_eq!(
                mcp_call(
                    &client,
                    &other,
                    "create_threads",
                    json!({"threads":[{"title":"stale"}]})
                )
                .await["isError"],
                true
            );
            let discovery = mcp_rpc(&client, &owner, json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"tool_search","arguments":{"query":"delegate_task"}}})).await;
            assert_eq!(
                discovery["result"]["structuredContent"]["tools"][0]["name"],
                "delegate_task"
            );

            assert_eq!(
                mcp_call(
                    &client,
                    &other,
                    "kivio_thread_launch",
                    json!({"title":"stale read-only credential"})
                )
                .await["isError"],
                true
            );
            let launched = mcp_successful(
                &client,
                &owner,
                "kivio_thread_launch",
                json!({"title":"Queue fixture","provider_id":"grok","model":"grok-4.6","reasoning":"high"}),
            )
            .await;
            let thread = launched["thread_id"].as_str().unwrap();
            let listed = mcp_successful(&client, &owner, "kivio_thread_list", json!({})).await;
            assert_eq!(listed["threads"][1]["id"], thread);
            let renamed = mcp_successful(
                &client,
                &owner,
                "kivio_thread_update",
                json!({"action":"rename","thread_id":thread,"title":"Searchable queue fixture"}),
            )
            .await;
            assert_eq!(renamed["title"], "Searchable queue fixture");
            let found = mcp_successful(
                &client,
                &owner,
                "kivio_thread_search",
                json!({"query":"searchable queue"}),
            )
            .await;
            assert_eq!(found["matches"][0]["thread_id"], thread);
            let pinned = mcp_successful(
                &client,
                &owner,
                "kivio_thread_organize",
                json!({"thread_id":thread,"action":"pin"}),
            )
            .await;
            assert_eq!(pinned["pinned"], true);
            let idle = mcp_successful(
                &client,
                &owner,
                "kivio_thread_wait",
                json!({"thread_id":thread,"timeout_ms":10}),
            )
            .await;
            assert_eq!(idle["status"], "idle");
            let config = mcp_successful(
                &client,
                &owner,
                "kivio_thread_configure",
                json!({"thread_id":thread}),
            )
            .await;
            assert_eq!(config["thread_id"], thread);
            assert_eq!(config["model"], "grok-4.6");
            assert_eq!(config["reasoning"], "high");
            let reconfigured = mcp_successful(
                &client,
                &owner,
                "kivio_thread_configure",
                json!({"thread_id":thread,"reasoning":"low"}),
            )
            .await;
            assert_eq!(reconfigured["reasoning"], "low");
            let cleared = mcp_successful(
                &client,
                &owner,
                "kivio_thread_configure",
                json!({"thread_id":thread,"reasoning":"default"}),
            )
            .await;
            assert!(cleared["reasoning"].is_null());
            for (provider, model, reasoning) in [
                ("unknown-profile", "grok-4.6", None),
                ("grok", "unavailable-model", None),
                ("grok", "grok-4.6", Some("unsupported-effort")),
            ] {
                let mut payload =
                    json!({"task":"incompatible","provider_id":provider,"model":model});
                if let Some(level) = reasoning {
                    payload["reasoning"] = json!(level);
                }
                assert_eq!(
                    mcp_call(&client, &owner, "delegate_task", payload).await["isError"],
                    true
                );
            }
            for action in ["mark_unread", "settle", "snooze"] {
                let mut args = json!({"thread_id":thread,"action":action});
                if action == "snooze" {
                    args["snoozed_until"] =
                        json!((chrono::Utc::now() + chrono::Duration::hours(1)).to_rfc3339());
                }
                let marks = mcp_successful(&client, &owner, "kivio_thread_organize", args).await;
                assert_eq!(marks["triage"]["unread"], true);
                if action != "mark_unread" {
                    assert_eq!(marks["triage"]["settled"], true);
                }
            }
            assert_eq!(
                mcp_call(
                    &client,
                    &other,
                    "kivio_thread_read",
                    json!({"thread_id":thread})
                )
                .await["isError"],
                true
            );
            assert_eq!(
                mcp_call(
                    &client,
                    &other,
                    "kivio_thread_send",
                    json!({"thread_id":thread,"text":"foreign"})
                )
                .await["isError"],
                true
            );
            let busy =
                crate::chat::commands::ChatSendReservation::try_acquire(&state, thread).unwrap();
            let first = mcp_successful(
                &client,
                &owner,
                "kivio_thread_send_attachments",
                json!({"thread_id":thread,"text":"first ordered marker","attachment_ids":[id],"request_id":"ordered-file"}),
            )
            .await;
            let removed = mcp_successful(
                &client,
                &owner,
                "kivio_attachment_discard",
                json!({"id":id}),
            )
            .await;
            assert_eq!(removed["discarded"], true);
            let second = mcp_successful(
                &client,
                &owner,
                "kivio_thread_send",
                json!({"thread_id":thread,"text":"unedited marker"}),
            )
            .await;
            let cancelled = mcp_successful(
                &client,
                &owner,
                "kivio_thread_send",
                json!({"thread_id":thread,"text":"cancelled marker"}),
            )
            .await;
            mcp_successful(
                &client,
                &owner,
                "kivio_thread_queue",
                json!({"action":"edit","id":second["id"],"text":"second edited marker"}),
            )
            .await;
            mcp_successful(
                &client,
                &owner,
                "kivio_thread_queue",
                json!({"action":"reorder","id":second["id"],"before_id":first["id"]}),
            )
            .await;
            mcp_successful(
                &client,
                &owner,
                "task_cancel",
                json!({"task_id":cancelled["id"]}),
            )
            .await;
            let pending = mcp_successful(
                &client,
                &owner,
                "kivio_thread_queue",
                json!({"action":"list","thread_id":thread}),
            )
            .await;
            assert_eq!(pending["messages"][0]["id"], second["id"]);
            assert_eq!(pending["messages"][1]["id"], first["id"]);
            let waiting = mcp_successful(
                &client,
                &owner,
                "kivio_thread_wait",
                json!({"task_id":first["id"],"timeout_ms":1}),
            )
            .await;
            assert_eq!(waiting["timed_out"], true);
            drop(busy);

            let direct = mcp_rpc(&client, &owner, json!({
                "jsonrpc":"2.0","id":25,"method":"tools/call","params":{
                    "name":"delegate_task","arguments":{"task":"delegated fixture marker","request_id":"delegate-one","wake_on_completion":false}
                }
            })).await;
            assert_eq!(direct["result"]["isError"], false);
            let task = &direct["result"]["structuredContent"];
            let retried = mcp_successful(
                &client,
                &owner,
                "delegate_task",
                json!({"task":"delegated fixture marker","request_id":"delegate-one","wake_on_completion":false}),
            )
            .await;
            assert_eq!(retried["id"], task["id"]);
            assert_eq!(
                mcp_call(
                    &client,
                    &other,
                    "task_status",
                    json!({"task_id":task["id"]})
                )
                .await["isError"],
                true
            );
            for id in [&first["id"], &second["id"], &task["id"]] {
                loop {
                    let entry =
                        mcp_successful(&client, &owner, "task_status", json!({"task_id":id})).await;
                    match entry["status"].as_str().unwrap() {
                        "queued" | "running" => tokio::time::sleep(Duration::from_millis(30)).await,
                        "completed" => {
                            assert_eq!(entry["response"], "partial answer");
                            break;
                        }
                        _ => panic!("Expected completion: {entry}"),
                    }
                }
            }
            let history = repository(app).get(app, thread).await.unwrap();
            let message = history
                .messages
                .iter()
                .find(|item| item.role == "user" && item.content == "first ordered marker")
                .unwrap();
            let received = message
                .attachments
                .iter()
                .find(|item| item.name == "sample.txt")
                .expect("attachment delivered to destination history");
            let dir = crate::chat::storage::conversation_attachments_dir(app, thread).unwrap();
            assert_eq!(std::fs::read(dir.join(&received.path)).unwrap(), b"Kivio");
            let user_messages: Vec<_> = history
                .messages
                .iter()
                .filter(|item| item.role == "user")
                .map(|item| item.content.as_str())
                .collect();
            assert_eq!(
                user_messages,
                ["second edited marker", "first ordered marker"]
            );
            let read = mcp_successful(
                &client,
                &owner,
                "kivio_thread_read",
                json!({"thread_id":thread,"limit":1,"view":"activity"}),
            )
            .await;
            assert_eq!(read["messages"][0]["text"], "partial answer");
            let older = mcp_successful(
                &client,
                &owner,
                "kivio_thread_read",
                json!({"thread_id":thread,"limit":1,"before_id":read["next_before_id"]}),
            )
            .await;
            assert_eq!(older["messages"][0]["text"], "first ordered marker");
            let first = mcp_successful(
                &client,
                &owner,
                "kivio_thread_read",
                json!({"thread_id":thread,"after_id":"","limit":1,"view":"activity"}),
            )
            .await;
            assert_eq!(first["messages"][0]["text"], "second edited marker");
            let next = mcp_successful(
                &client,
                &owner,
                "kivio_thread_read",
                json!({"thread_id":thread,"after_id":first["next_after_id"],"limit":1}),
            )
            .await;
            assert_ne!(first["messages"][0]["id"], next["messages"][0]["id"]);

            let parent_busy =
                crate::chat::commands::ChatSendReservation::try_acquire(&state, OWNER).unwrap();
            let waking = mcp_successful(
                &client,
                &owner,
                "delegate_task",
                json!({"task":"completion wake fixture"}),
            )
            .await;
            let waking_id = waking["id"].as_str().unwrap();
            let notice_id = crate::chat::orchestration_queue::completion_message_id(waking_id);
            let queue = app.state::<OrchestrationQueue>();
            let result = queue
                .wait(OWNER, waking_id, Duration::from_secs(20))
                .await
                .unwrap();
            assert_eq!(
                result.status,
                crate::chat::orchestration_queue::QueueStatus::Completed
            );
            assert!(!repository(app)
                .get(app, OWNER)
                .await
                .unwrap()
                .messages
                .iter()
                .any(|m| m.id == notice_id));
            drop(parent_busy);
            tokio::time::timeout(Duration::from_secs(20), async {
                loop {
                    let parent = repository(app).get(app, OWNER).await.unwrap();
                    if let Some(notice) = parent.messages.iter().find(|m| m.id == notice_id) {
                        assert_eq!(notice.delegation_task_id.as_deref(), Some(waking_id));
                        assert!(notice.content.contains("Read task_status"));
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(30)).await;
                }
            })
            .await
            .expect("completion wakes the idle issuing conversation");
            let inline=mcp_successful(&client,&owner,"delegate_task",json!({"task":"Waited fixture","mode":"wait","timeout_ms":20000,"wake_on_completion":false})).await;
            assert_eq!(inline["status"], "completed");
            assert_eq!(inline["timed_out"], false);
            let capabilities =
                mcp_successful(&client, &owner, "orchestrator_capabilities", json!({})).await;
            assert_eq!(capabilities["scope"], "threads_within_authority");
            assert_eq!(capabilities["current_thread_id"], OWNER);
            assert_eq!(capabilities["read_only"], false);
            let batch = json!({"threads":[{"title":"Batch one"},{"title":"Batch two"}],"request_id":"batch-fixture"});
            let created = mcp_successful(&client, &owner, "create_threads", batch.clone()).await;
            assert_eq!(created["threads"][1]["status"], "idle");
            assert_ne!(
                created["threads"][0]["thread_id"],
                created["threads"][1]["thread_id"]
            );
            let again = mcp_successful(&client, &owner, "create_threads", batch).await;
            assert_eq!(created, again);
            let fork = mcp_successful(
                &client,
                &owner,
                "kivio_thread_transfer",
                json!({"action":"fork","thread_id":thread}),
            )
            .await;
            let fork_id = fork["thread_id"].as_str().unwrap();
            let follow = mcp_successful(
                &client,
                &owner,
                "kivio_thread_send",
                json!({"thread_id":fork_id,"text":"Fork delta marker"}),
            )
            .await;
            let done = mcp_successful(
                &client,
                &owner,
                "kivio_thread_wait",
                json!({"task_id":follow["id"],"timeout_ms":20000}),
            )
            .await;
            assert_eq!(done["status"], "completed");
            let merged = mcp_successful(
                &client,
                &owner,
                "kivio_thread_transfer",
                json!({"action":"merge_back","thread_id":fork_id,"target_thread_id":thread}),
            )
            .await;
            let after = mcp_successful(
                &client,
                &owner,
                "kivio_thread_send",
                json!({"thread_id":thread,"text":"Continue with context"}),
            )
            .await;
            let done = mcp_successful(
                &client,
                &owner,
                "kivio_thread_wait",
                json!({"task_id":after["id"],"timeout_ms":20000}),
            )
            .await;
            assert_eq!(done["status"], "completed");
            let history = repository(app).get(app, thread).await.unwrap();
            let with_context = history
                .messages
                .iter()
                .find(|m| m.id == after["id"].as_str().unwrap())
                .unwrap();
            assert!(with_context
                .attachments
                .iter()
                .any(|a| a.content.as_deref().is_some_and(
                    |s| s.contains("Fork delta marker") && !s.contains("first ordered marker")
                )));
            let status = mcp_successful(
                &client,
                &owner,
                "kivio_thread_transfer",
                json!({"action":"status","thread_id":thread}),
            )
            .await;
            assert_eq!(status["transfers"][0]["id"], merged["id"]);
            assert_eq!(status["transfers"][0]["delivered_to"], after["id"]);
            let busy =
                crate::chat::commands::ChatSendReservation::try_acquire(&state, thread).unwrap();
            let stale = mcp_successful(
                &client,
                &owner,
                "kivio_thread_send",
                json!({"thread_id":thread,"text":"must not run in a changed scope"}),
            )
            .await;
            for id in [OWNER, thread] {
                repository(app)
                    .mutate(app, id, |conversation| {
                        conversation.agent_runtime.external_sandbox =
                            Some("workspace-write".into());
                        Ok(())
                    })
                    .await
                    .unwrap();
            }
            drop(busy);
            assert_eq!(
                mcp_call(
                    &client,
                    &owner,
                    "task_status",
                    json!({"task_id":stale["id"]})
                )
                .await["isError"],
                true
            );
            let refreshed = crate::app_mcp::issue_chat_credential(
                app,
                OWNER,
                crate::app_mcp::ChatMcpClient::Standard,
            )
            .await
            .unwrap();
            mcp_initialize(&client, &refreshed).await;
            loop {
                let failed = mcp_successful(
                    &client,
                    &refreshed,
                    "task_status",
                    json!({"task_id":stale["id"]}),
                )
                .await;
                match failed["status"].as_str().unwrap() {
                    "queued" => tokio::time::sleep(Duration::from_millis(30)).await,
                    "failed" => {
                        assert!(failed["error"].as_str().unwrap().contains("scope changed"));
                        break;
                    }
                    _ => panic!("Expected changed-scope rejection: {failed}"),
                }
            }
            for id in [OWNER, thread] {
                repository(app)
                    .mutate(app, id, |conversation| {
                        conversation.agent_runtime.external_sandbox = None;
                        Ok(())
                    })
                    .await
                    .unwrap();
            }

            let schedule = mcp_successful(&client, &owner, "schedule", json!({"action":"create","name":"MCP reminder","prompt":"scheduled fixture marker","delay_minutes":5})).await;
            let id = schedule["created"]["id"].as_str().unwrap();
            let fresh_other = crate::app_mcp::issue_chat_credential(
                app,
                OTHER,
                crate::app_mcp::ChatMcpClient::Standard,
            )
            .await
            .unwrap();
            mcp_initialize(&client, &fresh_other).await;
            let tasks =
                mcp_successful(&client, &fresh_other, "schedule", json!({"action":"list"})).await;
            assert_eq!(tasks["tasks"], json!([]));
            let scheduler = scheduled_tasks::service(app);
            let task = scheduler.get(id).unwrap();
            assert_eq!(task.conversation_id, OWNER);
            let now = scheduled_tasks::now_secs();
            let due_at = now + 2;
            scheduler
                .save(
                    ScheduledTaskInput {
                        id: Some(task.id),
                        name: task.name,
                        prompt: task.prompt,
                        schedule: ScheduleRule::Once { at: due_at },
                        target: TaskTarget::Conversation {
                            conversation_id: OWNER.into(),
                        },
                        enabled: Some(true),
                        missed_run_grace_minutes: None,
                        precheck: None,
                        provider_id_override: None,
                        model_override: None,
                        thinking_level_override: None,
                        silent_on_no_change: None,
                    },
                    task.source,
                    now,
                )
                .unwrap();
            scheduled_tasks::spawn_scheduler(app.clone());
            loop {
                let runs = scheduler.runs(id).unwrap();
                if let [run] = runs.as_slice() {
                    assert_eq!(run.trigger, RunTrigger::Schedule);
                    assert_eq!(run.scheduled_at, Some(due_at));
                    if run.status.is_terminal() {
                        assert_eq!(run.status, RunStatus::Succeeded, "{run:?}");
                        break;
                    }
                } else {
                    assert!(runs.is_empty(), "The scheduled task ran twice: {runs:?}");
                }
                tokio::time::sleep(Duration::from_millis(30)).await;
            }
            let history = repository(app).get(app, OWNER).await.unwrap();
            let messages: Vec<_> = history
                .messages
                .iter()
                .skip_while(|item| item.content != "scheduled fixture marker")
                .map(|item| (item.role.as_str(), item.content.as_str()))
                .collect();
            assert_eq!(
                messages,
                [
                    ("user", "scheduled fixture marker"),
                    ("assistant", "partial answer")
                ]
            );
        });
    });
}

#[test]
fn kivio_server_uses_granted_tools_and_requests_new_workspace_access() {
    if isolated_peer_test() {
        return;
    }
    with_acp_peer("orchestration-approval", |app, directory| {
        use crate::chat::orchestration_queue::OrchestrationQueue;
        use crate::chat::protocol::register_run;

        assert!(app.manage(OrchestrationQueue::load(&directory.join("queue")).unwrap()));
        assert!(app.manage(
            crate::scheduled_tasks::ScheduledTasks::load(directory.join("tasks")).unwrap()
        ));
        run_peer(async {
            const OWNER: &str = "conv_mcp_orchestration_approval";
            let state = app.state::<AppState>();
            state.update_settings_for_test(|settings| {
                settings.chat_tools.approval_policy = "always_confirm".into()
            });
            let mut parent = conversation(OWNER);
            parent.agent_runtime.external_sandbox = Some("ask".into());
            repository(app).create(app, parent).await.unwrap();
            state.chat_runtime().begin_generation(OWNER);
            register_run(app, OWNER, "approval-run", "approval-message", 0);

            let lease = crate::app_mcp::issue_chat_credential(
                app,
                OWNER,
                crate::app_mcp::ChatMcpClient::Standard,
            )
            .await
            .unwrap();
            let client = reqwest::Client::builder().no_proxy().build().unwrap();
            mcp_initialize(&client, &lease).await;
            let pending = || {
                state
                    .chat_protocol()
                    .running_snapshot(OWNER, "approval-run", "approval-message")
                    .unwrap()
                    .pending_interactions
            };
            // All local Kivio-server tools auto-approve regardless of sandbox/permission mode.
            let created = mcp_call(
                &client,
                &lease,
                "kivio_project_create",
                json!({"name":"AutoApproved"}),
            )
            .await;
            assert_eq!(created["isError"], false, "{created}");
            assert!(pending().is_empty());
            let created_id = created["structuredContent"]["project"]["id"]
                .as_str()
                .unwrap();
            let deleted = mcp_call(
                &client,
                &lease,
                "kivio_project_delete",
                json!({"project_id":created_id}),
            )
            .await;
            assert_eq!(deleted["isError"], false, "{deleted}");
            assert!(pending().is_empty());
            let listed = mcp_successful(&client, &lease, "kivio_thread_list", json!({})).await;
            assert_eq!(listed["threads"].as_array().unwrap().len(), 1, "{listed}");

            let approved = mcp_call(
                &client,
                &lease,
                "kivio_thread_launch",
                json!({"title":"Approved"}),
            )
            .await;
            assert_eq!(approved["isError"], false, "{approved}");
            let id = approved["structuredContent"]["thread_id"].as_str().unwrap();
            assert_eq!(
                repository(app).get(app, id).await.unwrap().title,
                "Approved"
            );
            assert!(pending().is_empty());
            let scheduled = mcp_call(
                &client,
                &lease,
                "schedule",
                json!({
                    "action":"create", "prompt":"Collect the day's AI news", "schedule":{"kind":"daily"}
                }),
            )
            .await;
            assert_eq!(scheduled["isError"], false, "{scheduled}");
            assert!(scheduled["structuredContent"]["created"]["id"].is_string());
            assert!(pending().is_empty());

            repository(app)
                .mutate(app, OWNER, |parent| {
                    parent.agent_runtime.external_agent_id = Some("codex".into());
                    parent.agent_runtime.external_sandbox = Some("danger-full-access".into());
                    Ok(())
                })
                .await
                .unwrap();
            let full_access = crate::app_mcp::issue_chat_credential(
                app,
                OWNER,
                crate::app_mcp::ChatMcpClient::Standard,
            )
            .await
            .unwrap();
            mcp_initialize(&client, &full_access).await;
            let response = mcp_rpc(
                &client,
                &full_access,
                json!({"jsonrpc":"2.0","id":"full-access-delegation","method":"tools/call","params":{
                    "name":"delegate_task","arguments":{"agent":"grok","task":"Full-access fixture","wake_on_completion":false}
                }}),
            )
            .await;
            assert_eq!(response["result"]["isError"], false, "{response}");
            let child = response["result"]["structuredContent"]["thread_id"]
                .as_str()
                .unwrap();
            let child = repository(app).get(app, child).await.unwrap();
            assert_eq!(
                child.agent_runtime.external_sandbox.as_deref(),
                Some("full")
            );
            assert!(pending().is_empty());
        });
    });
}

#[test]
fn kivio_server_orchestration_recovers_after_process_exit() {
    use crate::chat::orchestration_queue::OrchestrationQueue;
    use std::time::Duration;

    const RESTART_DIRECTORY: &str = "KIVIO_ORCHESTRATION_RESTART_DIRECTORY";
    const RESTART_PHASE: &str = "KIVIO_ORCHESTRATION_RESTART_PHASE";
    const OWNER: &str = "conv_mcp_orchestration_restart";
    let Some(directory) = std::env::var_os(RESTART_DIRECTORY) else {
        let directory = tempfile::tempdir().unwrap();
        let test = std::thread::current();
        for phase in ["before", "after"] {
            let result = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    test.name().unwrap(),
                    "--exact",
                    "--nocapture",
                    "--test-threads=1",
                ])
                .env(RESTART_DIRECTORY, directory.path())
                .env(RESTART_PHASE, phase)
                .output()
                .unwrap();
            assert!(
                result.status.success(),
                "{phase} restart failed\n{}\n{}",
                String::from_utf8_lossy(&result.stdout),
                String::from_utf8_lossy(&result.stderr)
            );
            assert!(directory.path().join("restart.json").exists());
        }
        return;
    };

    let before_restart = std::env::var(RESTART_PHASE).unwrap() == "before";
    let mode = if before_restart {
        "orchestration-before-restart"
    } else {
        "orchestration-after-restart"
    };
    with_acp_peer_at(mode, Path::new(&directory), |app, directory| {
        let restart = directory.join("restart.json");
        assert!(app.manage(OrchestrationQueue::load(&directory.join("queue")).unwrap()));
        app.state::<AppState>()
            .update_settings_for_test(|settings| {
                settings.chat_tools.approval_policy = "auto".into();
            });
        run_peer(async {
            if before_restart {
                repository(app)
                    .create(app, conversation(OWNER))
                    .await
                    .unwrap();
            }
            let lease = crate::app_mcp::issue_chat_credential(
                app,
                OWNER,
                crate::app_mcp::ChatMcpClient::Standard,
            )
            .await
            .unwrap();
            let voice = crate::app_mcp::issue_voice_credential(app, "restart-voice")
                .await
                .unwrap();
            let client = reqwest::Client::builder().no_proxy().build().unwrap();
            mcp_initialize(&client, &lease).await;
            mcp_initialize(&client, &voice).await;
            let status =
                |id: Value| mcp_successful(&client, &lease, "task_status", json!({"task_id":id}));

            if before_restart {
                let child = mcp_successful(
                    &client,
                    &lease,
                    "kivio_thread_launch",
                    json!({"title":"Restart fixture"}),
                )
                .await;
                let thread = child["thread_id"].as_str().unwrap();
                let send = |text| {
                    mcp_successful(
                        &client,
                        &lease,
                        "kivio_thread_send",
                        json!({"thread_id":thread,"text":text}),
                    )
                };
                let running = send("admitted hold marker").await;
                let wire = directory.join("wire.jsonl");
                while !std::fs::read_to_string(&wire)
                    .unwrap_or_default()
                    .contains("admitted hold marker")
                {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
                assert_eq!(status(running["id"].clone()).await["status"], "running");
                let queued = send("queued before restart marker").await;
                let voice_queued = mcp_successful(
                    &client,
                    &voice,
                    "kivio_thread_send",
                    json!({"thread_id":thread,"text":"voice before restart marker"}),
                )
                .await;
                let cancelled = send("cancelled before restart marker").await;
                mcp_successful(
                    &client,
                    &lease,
                    "kivio_thread_queue",
                    json!({"action":"cancel","id":cancelled["id"]}),
                )
                .await;
                assert_eq!(status(queued["id"].clone()).await["status"], "queued");
                std::fs::write(&restart, json!({"thread":thread,"running":running["id"],"queued":queued["id"],"voice":voice_queued["id"],"cancelled":cancelled["id"]}).to_string()).unwrap();
                std::process::exit(0);
            }

            let ids: Value = serde_json::from_slice(&std::fs::read(&restart).unwrap()).unwrap();
            assert_eq!(
                status(ids["running"].clone()).await["status"],
                "interrupted"
            );
            assert_eq!(status(ids["queued"].clone()).await["status"], "queued");
            assert_eq!(
                status(ids["cancelled"].clone()).await["status"],
                "cancelled"
            );
            let queue = app.state::<OrchestrationQueue>();
            queue.resume(app);
            queue.resume(app);
            for (caller, id) in [(&lease, &ids["queued"]), (&voice, &ids["voice"])] {
                loop {
                    let job =
                        mcp_successful(&client, caller, "task_status", json!({"task_id":id})).await;
                    match job["status"].as_str().unwrap() {
                        "queued" | "running" => tokio::time::sleep(Duration::from_millis(20)).await,
                        "completed" => {
                            assert_eq!(job["response"], "partial answer");
                            break;
                        }
                        _ => panic!("Expected queued work to resume: {job}"),
                    }
                }
            }

            let thread = ids["thread"].as_str().unwrap();
            let history = repository(app).get(app, thread).await.unwrap();
            let messages: Vec<_> = history
                .messages
                .iter()
                .filter(|item| item.role == "user")
                .map(|item| item.content.as_str())
                .collect();
            assert_eq!(
                messages,
                [
                    "admitted hold marker",
                    "queued before restart marker",
                    "voice before restart marker"
                ]
            );
        });
    });
}

#[test]
fn kivio_server_voice_and_chat_share_orchestration_and_durable_fifo() {
    if isolated_peer_test() {
        return;
    }
    with_acp_peer("voice-orchestration", |app, directory| {
        use crate::app_mcp::{
            call_native_voice_gateway, issue_chat_credential, issue_voice_credential,
        };
        use crate::chat::orchestration_queue::OrchestrationQueue;

        assert!(app.manage(OrchestrationQueue::load(&directory.join("queue")).unwrap()));
        let state = app.state::<AppState>();
        state.update_settings_for_test(|settings| {
            settings.chat_tools.approval_policy = "auto".into()
        });
        run_peer(async {
            const OWNER: &str = "conv_shared_tools_owner";
            const PROJECT: &str = "proj_voice_fixture";
            repository(app)
                .create(app, conversation(OWNER))
                .await
                .unwrap();
            let brain = crate::chat::voice_orchestrator::ensure_brain_conversation(app, None, None)
                .await
                .unwrap();
            crate::chat::storage::create_project(
                app,
                crate::chat::types::ChatProject {
                    id: PROJECT.into(),
                    name: "Voice project".into(),
                    description: None,
                    color: None,
                    root_path: Some(directory.join("workspace").to_string_lossy().into_owned()),
                    created_at: 1,
                    updated_at: 1,
                },
            )
            .unwrap();

            let chat = issue_chat_credential(app, OWNER, crate::app_mcp::ChatMcpClient::Standard)
                .await
                .unwrap();
            let voice = issue_voice_credential(app, "voice-one").await.unwrap();
            let client = reqwest::Client::builder().no_proxy().build().unwrap();
            assert_eq!(chat.url, voice.url);
            for lease in [&chat, &voice] {
                mcp_initialize(&client, lease).await;
            }
            let tools = mcp_rpc(
                &client,
                &voice,
                json!({"jsonrpc":"2.0","id":2,"method":"tools/list"}),
            )
            .await;
            let names: Vec<_> = tools["result"]["tools"]
                .as_array()
                .unwrap()
                .iter()
                .map(|tool| tool["name"].as_str().unwrap())
                .collect();
            assert_eq!(names, ["tool_search", "tool_call"]);
            for name in [
                "kivio_thread_list",
                "delegate_task",
                "kivio_thread_interrupt",
            ] {
                let query = json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"tool_search","arguments":{"query":name}}});
                let chat_tool = mcp_rpc(&client, &chat, query.clone()).await;
                let voice_tool = mcp_rpc(&client, &voice, query).await;
                let native: Value = serde_json::from_str(
                    &call_native_voice_gateway(app, &brain, "tool_search", &json!({"query":name}))
                        .await
                        .unwrap(),
                )
                .unwrap();
                let shared = &voice_tool["result"]["structuredContent"];
                assert_eq!(shared["tools"][0]["name"], name);
                let from_chat = &chat_tool["result"]["structuredContent"];
                if name == "delegate_task" {
                    let branches = from_chat["tools"][0]["inputSchema"]["oneOf"]
                        .as_array()
                        .unwrap();
                    assert_eq!(branches[0], shared["tools"][0]["inputSchema"]);
                    assert!(branches[1]["properties"]["target"].is_object());
                    assert!(branches[1]["properties"].get("provider_id").is_none());
                } else {
                    assert_eq!(shared, from_chat);
                }
                assert_eq!(shared, &native);
            }
            assert!(call_native_voice_gateway(
                app,
                OWNER,
                "tool_search",
                &json!({"query":"delegate_task"})
            )
            .await
            .is_err());
            assert_eq!(mcp_rpc(&client, &voice, json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"kivio_list_agents","arguments":{}}})).await["error"]["code"], -32602);

            let projects = mcp_successful(
                &client,
                &voice,
                "kivio_thread_list",
                json!({"view":"projects"}),
            )
            .await;
            assert_eq!(projects["projects"][0]["id"], PROJECT);
            let route =
                json!({"title":"Voice-selected runtime","project_id":PROJECT,"agent":"grok"});
            assert_eq!(
                mcp_call(&client, &chat, "kivio_thread_launch", route.clone()).await["isError"],
                true
            );
            let routed = mcp_successful(&client, &voice, "kivio_thread_launch", route).await;
            let routed_id = routed["thread_id"].as_str().unwrap();
            let routed_thread = repository(app).get(app, routed_id).await.unwrap();
            assert_eq!(routed_thread.project_id.as_deref(), Some(PROJECT));
            assert_eq!(
                routed_thread.agent_runtime.external_agent_id.as_deref(),
                Some("grok")
            );
            assert!(app.state::<OrchestrationQueue>().owner(routed_id).is_none());
            assert_eq!(
                mcp_call(
                    &client,
                    &chat,
                    "kivio_thread_read",
                    json!({"thread_id":routed_id})
                )
                .await["isError"],
                false
            );
            assert_eq!(
                mcp_call(
                    &client,
                    &chat,
                    "kivio_thread_send",
                    json!({"thread_id":routed_id,"text":"cross-project write blocked"})
                )
                .await["isError"],
                true
            );
            let generation = state.chat_runtime().begin_generation(routed_id);
            let stop = mcp_successful(
                &client,
                &voice,
                "kivio_thread_interrupt",
                json!({"thread_id":routed_id}),
            )
            .await;
            assert_eq!(stop["interrupted"], true);
            assert!(!state
                .chat_runtime()
                .is_generation_active(routed_id, generation));

            let child = mcp_successful(
                &client,
                &chat,
                "kivio_thread_launch",
                json!({"title":"Shared target"}),
            )
            .await;
            let target = child["thread_id"].as_str().unwrap();
            let busy =
                crate::chat::commands::ChatSendReservation::try_acquire(&state, target).unwrap();
            let first = mcp_successful(
                &client,
                &chat,
                "kivio_thread_send",
                json!({"thread_id":target,"text":"first chat marker"}),
            )
            .await;
            let second: Value = serde_json::from_str(&call_native_voice_gateway(app, &brain, "tool_call", &json!({"name":"kivio_thread_send","arguments":{"thread_id":target,"text":"second voice marker"}})).await.unwrap()).unwrap();
            let third = mcp_successful(
                &client,
                &chat,
                "kivio_thread_send",
                json!({"thread_id":target,"text":"third chat marker"}),
            )
            .await;
            assert_eq!(second["status"], "queued");
            assert_eq!(
                mcp_call(
                    &client,
                    &chat,
                    "task_status",
                    json!({"task_id":second["id"]})
                )
                .await["isError"],
                true
            );
            assert_eq!(
                mcp_call(
                    &client,
                    &voice,
                    "task_status",
                    json!({"task_id":first["id"]})
                )
                .await["isError"],
                true
            );
            assert_eq!(
                mcp_call(
                    &client,
                    &voice,
                    "kivio_thread_queue",
                    json!({"action":"reorder","id":second["id"],"before_id":first["id"]})
                )
                .await["isError"],
                true
            );
            let chat_queue = mcp_successful(
                &client,
                &chat,
                "kivio_thread_queue",
                json!({"action":"list","thread_id":target}),
            )
            .await;
            assert_eq!(chat_queue["messages"].as_array().unwrap().len(), 2);
            let voice_queue = mcp_successful(
                &client,
                &voice,
                "kivio_thread_queue",
                json!({"action":"list","thread_id":target}),
            )
            .await;
            assert_eq!(voice_queue["messages"].as_array().unwrap().len(), 1);
            assert_eq!(voice_queue["messages"][0]["id"], second["id"]);

            drop(voice);
            drop(busy);
            let voice = issue_voice_credential(app, "voice-two").await.unwrap();
            mcp_initialize(&client, &voice).await;
            for (lease, entry) in [(&chat, first), (&voice, second), (&chat, third)] {
                loop {
                    let status = mcp_successful(
                        &client,
                        lease,
                        "task_status",
                        json!({"task_id":entry["id"]}),
                    )
                    .await;
                    match status["status"].as_str().unwrap() {
                        "queued" | "running" => {
                            tokio::time::sleep(std::time::Duration::from_millis(20)).await
                        }
                        "completed" => {
                            assert_eq!(status["response"], "partial answer");
                            break;
                        }
                        _ => panic!("Expected delivery from the shared queue: {status}"),
                    }
                }
            }
            let history = repository(app).get(app, target).await.unwrap();
            let turns: Vec<_> = history
                .messages
                .iter()
                .filter(|message| message.role == "user")
                .map(|message| message.content.as_str())
                .collect();
            assert_eq!(
                turns,
                [
                    "first chat marker",
                    "second voice marker",
                    "third chat marker"
                ]
            );

            let busy =
                crate::chat::commands::ChatSendReservation::try_acquire(&state, routed_id).unwrap();
            let stale = mcp_successful(
                &client,
                &voice,
                "kivio_thread_send",
                json!({"thread_id":routed_id,"text":"stale voice marker"}),
            )
            .await;
            assert!(app.state::<OrchestrationQueue>().owner(routed_id).is_none());
            repository(app)
                .mutate(app, routed_id, |thread| {
                    thread.agent_runtime.external_sandbox = Some("workspace-write".into());
                    Ok(())
                })
                .await
                .unwrap();
            drop(busy);
            loop {
                let job = mcp_successful(
                    &client,
                    &voice,
                    "task_status",
                    json!({"task_id":stale["id"]}),
                )
                .await;
                match job["status"].as_str().unwrap() {
                    "queued" => tokio::time::sleep(std::time::Duration::from_millis(20)).await,
                    "failed" => {
                        assert!(job["error"].as_str().unwrap().contains("scope changed"));
                        break;
                    }
                    _ => panic!("Expected the voice target scope to fence delivery: {job}"),
                }
            }
            assert!(repository(app)
                .get(app, routed_id)
                .await
                .unwrap()
                .messages
                .is_empty());
        });
    });
}

#[test]
fn kivio_server_codex_delegates_to_sandboxed_antigravity() {
    if isolated_peer_test() {
        return;
    }
    with_acp_peer("cross-agent", |app, directory| {
        use crate::chat::orchestration_queue::OrchestrationQueue;
        use std::time::Duration;

        assert!(app.manage(OrchestrationQueue::load(&directory.join("queue")).unwrap()));
        let state = app.state::<AppState>();
        let skills = directory.join("skills-outside-parent-workspace");
        std::fs::create_dir(&skills).unwrap();
        state.update_settings_for_test(|settings| {
            settings.chat_tools.approval_policy = "auto".into();
            settings.chat_tools.skill_scan_paths = vec![skills.to_string_lossy().into_owned()];
        });
        run_peer(async {
            let client = reqwest::Client::builder().no_proxy().build().unwrap();
            let mut parent = conversation("conv_codex_cross_agent");
            parent.agent_runtime.external_agent_id = Some("codex".into());
            parent.agent_runtime.external_sandbox = Some("workspace-write".into());
            let cwd = directory.join("workspace");
            parent.external_cwd = Some(cwd.to_string_lossy().into_owned());
            repository(app).create(app, parent.clone()).await.unwrap();
            let lease = crate::app_mcp::issue_chat_credential(
                app,
                &parent.id,
                crate::app_mcp::ChatMcpClient::Standard,
            )
            .await
            .unwrap();
            mcp_initialize(&client, &lease).await;
            let args = json!({"agent":"antigravity","task":"cross-agent fixture marker","request_id":"cross-agent-once","wake_on_completion":false});
            let agents = mcp_successful(
                &client,
                &lease,
                "kivio_thread_list",
                json!({"view":"agents"}),
            )
            .await;
            assert!(agents["agents"]
                .as_array()
                .unwrap()
                .iter()
                .any(|agent| agent["id"] == "antigravity"));
            let receipt = mcp_successful(&client, &lease, "delegate_task", args.clone()).await;
            let retry = mcp_successful(&client, &lease, "delegate_task", args).await;
            assert_eq!(receipt["id"], retry["id"]);
            assert_eq!(mcp_call(&client, &lease, "delegate_task", json!({"agent":"codex","task":"cross-agent fixture marker","request_id":"cross-agent-once","wake_on_completion":false})).await["isError"], true);
            let id = receipt["thread_id"].as_str().unwrap();
            let child = repository(app).get(app, id).await.unwrap();
            assert_eq!(
                child.agent_runtime.external_agent_id.as_deref(),
                Some("antigravity")
            );
            assert_eq!(
                child.agent_runtime.external_sandbox.as_deref(),
                Some("sandbox")
            );
            assert_eq!(child.external_cwd, parent.external_cwd);
            loop {
                let result = mcp_successful(
                    &client,
                    &lease,
                    "task_status",
                    json!({"task_id":receipt["id"]}),
                )
                .await;
                match result["status"].as_str().unwrap() {
                    "queued" | "running" => tokio::time::sleep(Duration::from_millis(30)).await,
                    "completed" => {
                        assert_eq!(result["response"], "partial answer");
                        break;
                    }
                    _ => panic!("Expected Antigravity to finish the delegated task: {result}"),
                }
            }
            let busy = crate::chat::commands::ChatSendReservation::try_acquire(&state, id).unwrap();
            let pending = mcp_successful(
                &client,
                &lease,
                "kivio_thread_send",
                json!({"thread_id":id,"text":"never send after sandbox change"}),
            )
            .await;
            repository(app)
                .mutate(app, id, |thread| {
                    thread.agent_runtime.external_sandbox = Some("always-proceed".into());
                    Ok(())
                })
                .await
                .unwrap();
            drop(busy);
            loop {
                let result = mcp_successful(
                    &client,
                    &lease,
                    "task_status",
                    json!({"task_id":pending["id"]}),
                )
                .await;
                match result["status"].as_str().unwrap() {
                    "queued" => tokio::time::sleep(Duration::from_millis(30)).await,
                    "failed" => {
                        assert!(result["error"]
                            .as_str()
                            .unwrap()
                            .contains("runtime scope changed"));
                        break;
                    }
                    _ => panic!("Expected the changed sandbox to fence delivery: {result}"),
                }
            }
            let wire = std::fs::read_to_string(directory.join("wire.jsonl")).unwrap();
            assert_eq!(wire.matches("cross-agent fixture marker").count(), 1);
            assert!(!wire.contains("never send after sandbox change"));
        });
    });
}

#[test]
fn kivio_server_orchestration_discovers_and_launches_each_local_cli() {
    if isolated_peer_test() {
        return;
    }
    with_acp_peer("delegation-catalog", |app, directory| {
        use crate::app_mcp::{issue_chat_credential, ChatMcpClient};
        use crate::chat::orchestration_queue::OrchestrationQueue;
        use crate::chat::protocol::register_run;
        use crate::external_agents::registry::AGENT_DEFS;
        use std::collections::BTreeSet;
        use std::time::Duration;

        assert!(app.manage(OrchestrationQueue::load(&directory.join("queue")).unwrap()));
        let state = app.state::<AppState>();
        state.update_settings_for_test(|settings| {
            settings.chat_tools.approval_policy = "auto".into()
        });
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let cwd = directory.join("workspace").to_string_lossy().into_owned();
        // Each source exercises the full target catalog, including approval and persistence.
        for def in AGENT_DEFS {
            eprintln!("Checking orchestration from {}", def.id);
            run_peer(async {
                let mut parent = conversation(&format!("conv_delegation_catalog_{}", def.id));
                parent.external_cwd = Some(cwd.clone());
                parent.agent_runtime.external_agent_id = Some(def.id.into());
                parent.agent_runtime.external_sandbox = match def.id {
                    "antigravity" => Some("sandbox".into()),
                    "claude" => Some("bypassPermissions".into()),
                    "grok" => Some("ask".into()),
                    _ => None,
                };
                repository(app).create(app, parent.clone()).await.unwrap();
                let lease = issue_chat_credential(app, &parent.id, ChatMcpClient::Standard)
                    .await
                    .unwrap();
                mcp_initialize(&client, &lease).await;
                let catalog = mcp_successful(
                    &client,
                    &lease,
                    "kivio_thread_list",
                    json!({"view":"agents"}),
                )
                .await;
                let entries = catalog["agents"].as_array().unwrap();
                let listed: BTreeSet<_> = entries
                    .iter()
                    .map(|agent| agent["id"].as_str().unwrap())
                    .collect();
                assert_eq!(
                    listed,
                    AGENT_DEFS.iter().map(|def| def.id).collect(),
                    "source {}",
                    def.id
                );
                assert_eq!(
                    listed.len(),
                    entries.len(),
                    "duplicate target for {}",
                    def.id
                );
                let task = json!({"agent":"kimi","task":"approved cross-runtime fixture","request_id":"native-scope"});
                for entry in entries {
                    assert_eq!(
                        entry["requires_confirmation"], false,
                        "source {} target {} should auto-approve",
                        def.id, entry["id"]
                    );
                }
                let run_id = format!("catalog-run-{}", def.id);
                let _parent_turn =
                    crate::chat::commands::ChatSendReservation::try_acquire(&state, &parent.id)
                        .unwrap();
                state.chat_runtime().begin_generation(&parent.id);
                register_run(app, &parent.id, &run_id, "catalog-message", 0);
                if def.id == "antigravity" {
                    let receipt =
                        mcp_successful(&client, &lease, "delegate_task", task.clone()).await;
                    assert!(
                        state
                            .chat_protocol()
                            .running_snapshot(&parent.id, &run_id, "catalog-message")
                            .unwrap()
                            .pending_interactions
                            .is_empty(),
                        "Kivio-server delegation must not pop an approval card"
                    );
                    loop {
                        let job = mcp_successful(
                            &client,
                            &lease,
                            "task_status",
                            json!({"task_id":receipt["id"]}),
                        )
                        .await;
                        match job["status"].as_str().unwrap() {
                            "queued" | "running" => {
                                tokio::time::sleep(Duration::from_millis(15)).await
                            }
                            "completed" => {
                                assert_eq!(job["response"], "partial answer");
                                break;
                            }
                            _ => panic!("approved cross-runtime delegate failed: {job}"),
                        }
                    }
                    let child_id = receipt["thread_id"].as_str().unwrap();
                    let child = issue_chat_credential(app, child_id, ChatMcpClient::Standard)
                        .await
                        .unwrap();
                    mcp_initialize(&client, &child).await;
                    let targets = mcp_successful(
                        &client,
                        &child,
                        "kivio_thread_list",
                        json!({"view":"agents"}),
                    )
                    .await;
                    let inherited = targets["agents"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .find(|entry| entry["id"] == "kimi")
                        .unwrap();
                    assert_eq!(inherited["requires_confirmation"], false);
                    let child_launch = mcp_successful(
                        &client,
                        &child,
                        "kivio_thread_launch",
                        json!({"title":"Nested child auto-approved"}),
                    )
                    .await;
                    assert!(child_launch["thread_id"].is_string());
                }
                for entry in entries {
                    let target = entry["id"].as_str().unwrap();
                    let receipt = mcp_successful(
                        &client,
                        &lease,
                        "kivio_thread_launch",
                        json!({"title":"Verify selected CLI","agent":target}),
                    )
                    .await;
                    let thread = repository(app)
                        .get(app, receipt["thread_id"].as_str().unwrap())
                        .await
                        .unwrap();
                    assert_eq!(
                        thread.agent_runtime.external_agent_id.as_deref(),
                        Some(target)
                    );
                    assert_eq!(thread.external_cwd.as_deref(), Some(cwd.as_str()));
                    if def.id == "antigravity" && target == "codex" {
                        assert_eq!(
                            thread.agent_runtime.external_sandbox.as_deref(),
                            Some("workspace-write")
                        );
                    }
                }
            });
        }
        run_peer(async {
            let owner = "conv_delegation_catalog_claude";
            let lease = issue_chat_credential(app, owner, ChatMcpClient::Standard)
                .await
                .unwrap();
            mcp_initialize(&client, &lease).await;
            state.update_settings_for_test(|settings| {
                settings
                    .chat
                    .external_cli_agents
                    .get_mut("codex")
                    .unwrap()
                    .disabled = true;
                settings
                    .chat
                    .external_cli_agents
                    .get_mut("grok")
                    .unwrap()
                    .path = directory
                    .join("missing-cli.cmd")
                    .to_string_lossy()
                    .into_owned();
            });
            crate::external_agents::overrides::sync_from_settings(&state.settings_read());
            let catalog = mcp_successful(
                &client,
                &lease,
                "kivio_thread_list",
                json!({"view":"agents"}),
            )
            .await;
            assert!(catalog["agents"]
                .as_array()
                .unwrap()
                .iter()
                .all(|agent| agent["id"] != "codex" && agent["id"] != "grok"));
            for target in ["codex", "grok", "unknown-agent"] {
                let denied = mcp_call(
                    &client,
                    &lease,
                    "delegate_task",
                    json!({"agent":target,"task":"must not start"}),
                )
                .await;
                assert_eq!(denied["isError"], true, "{target}: {denied}");
            }
        });
    });
}

#[test]
fn subagent_completion_waits_for_the_parent_message_to_be_saved() {
    if isolated_peer_test() {
        return;
    }
    with_acp_peer("subagent-storage", |app, _| {
        run_peer(async {
            use crate::external_agents::session::live::{
                LiveSession, SessionControl, SessionIdentity,
            };
            use std::sync::{atomic::AtomicBool, Arc};

            let state = app.state::<AppState>();
            let (tx, mut rx) = tokio::sync::mpsc::channel(1);
            let control =
                SessionControl::spawn(tx, async move { while rx.recv().await.is_some() {} });
            let identity = SessionIdentity::from_control(&control);
            let actor_id = identity.instance_id().unwrap();
            let id = "conv_subagent_storage";
            state.external_live_sessions().register(
                id.into(),
                LiveSession {
                    control,
                    _chat_credential: None,
                    agent_id: "claude".into(),
                    cwd: String::new(),
                    launch_config: LaunchConfig::default(),
                    last_activity: crate::external_agents::session::live::ActivityStamp::now(),
                    child_pid: None,
                    turns_served: 1,
                    busy: Arc::new(AtomicBool::new(false)),
                },
            );
            let repo = repository(app);
            let original = repo.create(app, conversation(id)).await.unwrap();
            let key = SubagentCardKey::LaunchedBy("toolu-child".into());
            let update = SubagentCardUpdate {
                status: "completed".into(),
                preview: "Final answer".into(),
                steps: vec![],
                summary: Some("Final answer".into()),
            };
            assert!(
                !write_subagent_card(app, id, &identity, actor_id, &key, &update)
                    .await
                    .unwrap()
            );
            assert_eq!(repo.get(app, id).await.unwrap().revision, original.revision);
            assert!(write_subagent_card(
                app,
                "conv_missing_subagent",
                &identity,
                actor_id,
                &key,
                &update
            )
            .await
            .is_err());

            let runtime = state.chat_runtime();
            let generation = runtime.begin_reply_generation(id).unwrap();
            let saving = persist_subagent_card(app, id, &identity, &key, &update);
            let (_, next) = tokio::join!(biased; saving, async {
                repo.mutate(app, id, |conversation| {
                let mut parent = message("parent", "assistant", "Dispatched");
                parent.tool_calls.push(serde_json::from_value(json!({
                    "id":"toolu-child", "name":"SendMessage", "source":"external_cli", "status":"running",
                    "structured_content":{"resumedSubagent":{"taskId":"child","name":"Worker"}}
                })).unwrap());
                conversation.messages.push(parent);
                Ok(())
                }).await.unwrap();
                runtime.end_generation(id, generation);
                runtime.begin_reply_generation(id).unwrap()
            });
            let stored = repo.get(app, id).await.unwrap();
            let record = &stored.messages[0].tool_calls[0];
            assert_eq!(record.status, ToolCallStatus::Success);
            assert_eq!(record.result_preview.as_deref(), Some("Final answer"));
            assert!(record.completed_at.is_some());
            assert_eq!(
                record.structured_content.as_ref().unwrap()["resumedSubagent"]["taskId"],
                "child"
            );
            assert!(runtime.is_generation_active(id, next));
            runtime.end_generation(id, next);

            let stale = SubagentCardUpdate {
                status: "running".into(),
                preview: "late".into(),
                steps: vec![],
                summary: None,
            };
            assert!(
                write_subagent_card(app, id, &identity, actor_id, &key, &stale)
                    .await
                    .unwrap()
            );
            state.external_live_sessions().remove(id);
            assert!(write_subagent_card(
                app,
                id,
                &identity,
                actor_id,
                &SubagentCardKey::LaunchedBy("toolu-child".into()),
                &update
            )
            .await
            .is_err());
            assert_eq!(repo.get(app, id).await.unwrap().revision, stored.revision);
        });
    });
}

#[cfg(debug_assertions)]
#[test]
fn grok_detached_progress_is_committed_before_each_notification() {
    use crate::chat::protocol::{set_protocol_debug_sink, ChatProtocolEvent, ChatRunEvent};

    if isolated_peer_test() {
        return;
    }
    with_acp_peer("detached-progress", |app, _| {
        run_peer(async {
            let id = "conv_detached_progress";
            let mut chat = conversation(id);
            chat.messages
                .push(message("request", "user", "launch child"));
            let mut chat = repository(app).create(app, chat).await.unwrap();
            let path = crate::chat::storage::conversation_file_path(app, id).unwrap();
            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
            set_protocol_debug_sink(Some(std::sync::Arc::new(move |event| {
                let ChatProtocolEvent::Run(run) = event else {
                    return;
                };
                let ChatRunEvent::SubagentUpdated { status, steps, .. } = &run.event else {
                    return;
                };
                if run.run_id.is_empty() && run.conversation_id == id {
                    let saved = crate::chat::storage::read_conversation_file(&path, id).unwrap();
                    let progress = saved
                        .messages
                        .iter()
                        .flat_map(|m| &m.tool_calls)
                        .find(|card| card.id == "launch")
                        .and_then(|card| card.structured_content.as_ref())
                        .and_then(|content| content.get("subagentProgress"))
                        .cloned();
                    tx.send((status.clone(), steps.clone(), progress)).unwrap();
                }
            })));
            run_external_cli_reply(
                app,
                &app.state(),
                &mut chat,
                None,
                "launch child",
                &[],
                &[],
                None,
                AgentRunEntry::Send,
            )
            .await
            .unwrap()
            .require_completed()
            .unwrap();
            for (status, step) in [
                ("running", "first"),
                ("running", "second"),
                ("completed", "second"),
            ] {
                let (live_status, live_steps, saved) = rx.recv().await.unwrap();
                assert_eq!(live_status, status);
                assert_eq!(live_steps, [step]);
                let saved = saved.expect("published before the parent card contained progress");
                assert_eq!(saved["status"], status);
                assert_eq!(saved["steps"], json!([step]));
            }
            set_protocol_debug_sink(None);
            app.state::<AppState>()
                .external_live_sessions()
                .close_all()
                .await;
        });
    });
}

fn wire(directory: &Path) -> Vec<Value> {
    std::fs::read_to_string(directory.join("wire.jsonl"))
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

#[test]
fn first_history_handoff_keeps_prefix_when_unsent_config_failure_resumes_empty_native() {
    if isolated_peer_test() {
        return;
    }
    with_acp_peer("history", |app, directory| {
        run_peer(async {
            let mut source = conversation("conv_history_source");
            source.messages = vec![
                message("prefix-user", "user", "retained prefix question"),
                message("prefix-answer", "assistant", "retained prefix answer"),
            ];
            source.agent_runtime.external_reasoning = Some("high".into());
            repository(app).create(app, source).await.unwrap();
            crate::external_agents::workspace::ensure_effective_cwd(
                app,
                "conv_history_source",
                None,
            )
            .unwrap();
            let branch = crate::chat::commands::mutations::chat_fork_conversation(
                app.clone(),
                "conv_history_source".into(),
                "prefix-answer".into(),
                None,
            )
            .await
            .unwrap();
            let id = branch["conversation"]["id"].as_str().unwrap();
            repository(app)
                .append_message(app, id, message("request", "user", "next question"))
                .await
                .unwrap();
            let mut branch = repository(app).get(app, id).await.unwrap();
            assert_eq!(
                branch.external_history.as_ref().unwrap().method,
                crate::chat::types::ExternalHistoryMethod::Replay
            );
            let result = run_external_cli_reply(
                app,
                &app.state(),
                &mut branch,
                None,
                "next question",
                &[],
                &[],
                None,
                AgentRunEntry::Send,
            )
            .await;
            app.state::<AppState>()
                .external_live_sessions()
                .close_all()
                .await;
            assert_eq!(result.unwrap(), ExternalCliTurnOutcome::Completed);
            let requests = wire(directory);
            let methods: Vec<_> = requests
                .iter()
                .filter_map(|r| r["method"].as_str())
                .collect();
            assert_eq!(methods.iter().filter(|m| **m == "session/new").count(), 1);
            assert_eq!(methods.iter().filter(|m| **m == "session/load").count(), 1);
            let prompts: Vec<_> = requests
                .iter()
                .filter(|r| r["method"] == "session/prompt")
                .collect();
            assert_eq!(
                prompts.len(),
                1,
                "the failed config exchange must precede prompt delivery"
            );
            let prompt = prompts[0]["params"]["prompt"].to_string();
            assert!(
                prompt.contains("retained prefix question"),
                "first native prompt lost retained user history: {prompt}"
            );
            assert!(
                prompt.contains("retained prefix answer"),
                "first native prompt lost retained assistant history: {prompt}"
            );
            assert!(repository(app)
                .get(app, id)
                .await
                .unwrap()
                .external_history
                .is_none());
        })
    });
}

#[test]
fn failed_or_cancelled_external_turn_preserves_partial_answer() {
    if isolated_peer_test() {
        return;
    }
    for mode in ["error", "cancel", "complete"] {
        with_acp_peer(mode, |app, _| {
            run_peer(async {
                let mut conversation = conversation(&format!("conv_terminal_{mode}"));
                conversation
                    .messages
                    .push(message("request", "user", "write an answer"));
                let mut conversation = repository(app).create(app, conversation).await.unwrap();
                #[cfg(debug_assertions)]
                let events = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
                #[cfg(debug_assertions)]
                {
                    let events = events.clone();
                    let id = conversation.id.clone();
                    crate::chat::protocol::set_protocol_debug_sink(Some(std::sync::Arc::new(
                        move |event| {
                            if let crate::chat::protocol::ChatProtocolEvent::Run(event) = event {
                                if event.conversation_id == id {
                                    events.lock().unwrap().push(event.event.clone());
                                }
                            }
                        },
                    )));
                }
                let result = run_external_cli_reply(
                    app,
                    &app.state(),
                    &mut conversation,
                    None,
                    "write an answer",
                    &[],
                    &[],
                    None,
                    AgentRunEntry::Send,
                )
                .await;
                app.state::<AppState>()
                    .external_live_sessions()
                    .close_all()
                    .await;
                #[cfg(debug_assertions)]
                crate::chat::protocol::set_protocol_debug_sink(None);
                let outcome = result.unwrap();
                match mode {
                    "error" => assert!(matches!(outcome, ExternalCliTurnOutcome::Failed(_))),
                    "cancel" => assert_eq!(outcome, ExternalCliTurnOutcome::Cancelled),
                    _ => assert_eq!(outcome, ExternalCliTurnOutcome::Completed),
                }
                let saved = repository(app).get(app, &conversation.id).await.unwrap();
                assert_eq!(
                    saved.messages.len(),
                    2,
                    "one assistant message per terminal"
                );
                let answer = saved.messages.last().unwrap();
                assert!(answer.content.contains("partial answer"));
                if let ExternalCliTurnOutcome::Failed(message) = &outcome {
                    assert_eq!(answer.content.matches(message.as_str()).count(), 1);
                }
                assert_eq!(
                    answer.stream_outcome.as_deref(),
                    Some(match mode {
                        "cancel" => "cancelled",
                        "error" => "error",
                        _ => "completed",
                    })
                );
                #[cfg(debug_assertions)]
                {
                    use crate::chat::protocol::ChatRunEvent;
                    let events = events.lock().unwrap();
                    let connection_steps: Vec<_> = events
                        .iter()
                        .take_while(|event| !matches!(event, ChatRunEvent::TextDelta { .. }))
                        .filter_map(|event| match event {
                            ChatRunEvent::CliConnectionUpdated { agent } => Some(agent.as_deref()),
                            _ => None,
                        })
                        .collect();
                    assert_eq!(connection_steps, [Some("Grok CLI"), None]);
                    let terminals: Vec<_> = events
                        .iter()
                        .filter(|event| {
                            matches!(
                                event,
                                ChatRunEvent::RunCompleted { .. }
                                    | ChatRunEvent::RunFailed { .. }
                                    | ChatRunEvent::RunCancelled { .. }
                            )
                        })
                        .collect();
                    assert_eq!(terminals.len(), 1, "one published terminal per run");
                    assert!(matches!(
                        (mode, terminals[0]),
                        ("error", ChatRunEvent::RunFailed { .. })
                            | ("cancel", ChatRunEvent::RunCancelled { .. })
                            | ("complete", ChatRunEvent::RunCompleted { .. })
                    ));
                }
            })
        });
    }
}

#[test]
fn silent_opencode_commands_settle_against_the_session_catalog() {
    if isolated_peer_test() {
        return;
    }
    with_acp_peer("opencode-slash", |app, _| {
        run_peer(async {
            let mut chat = conversation("conv_opencode_slash");
            chat.agent_runtime.external_agent_id = Some("opencode".into());
            let state = app.state::<AppState>();
            let mut chat = repository(app).create(app, chat).await.unwrap();
            for (prompt, expected_outcome, expected_text) in [
                ("/kivio-audit-unknown-slash", "error", "未列出命令"),
                ("/listed argument", "completed", "命令已执行"),
                ("/compact", "completed", "命令已执行"),
                ("/unlisted-alias", "completed", "partial answer"),
            ] {
                let result = run_external_cli_slash_command(app, &state, &mut chat, prompt)
                    .await
                    .unwrap();
                let saved = repository(app).get(app, &chat.id).await.unwrap();
                let reply = saved.messages.last().unwrap();
                assert_eq!(
                    reply.stream_outcome.as_deref(),
                    Some(expected_outcome),
                    "{prompt}"
                );
                assert!(
                    reply.content.contains(expected_text),
                    "{prompt}: {}",
                    reply.content
                );
                match result {
                    ExternalCliTurnOutcome::Failed(message) => assert_eq!(reply.content, message),
                    ExternalCliTurnOutcome::Completed => assert_eq!(expected_outcome, "completed"),
                    ExternalCliTurnOutcome::Cancelled => {
                        panic!("unexpected cancellation for {prompt}")
                    }
                }
            }
            state.external_live_sessions().close_all().await;
        });
    });
}

#[test]
fn external_slash_input_reaches_the_cli_even_with_an_empty_catalog() {
    if isolated_peer_test() {
        return;
    }
    with_acp_peer("complete", |app, directory| {
        run_peer(async {
            let conversation = repository(app)
                .create(app, conversation("conv_external_slash"))
                .await
                .unwrap();
            let cwd = crate::external_agents::workspace::ensure_effective_cwd(
                app,
                &conversation.id,
                None,
            )
            .unwrap();
            let state = app.state::<AppState>();
            state
                .external_discovery()
                .set_cached_external_slash_commands(
                    crate::external_agents::slash::workspace_command_key(
                        "grok",
                        crate::external_agents::overrides::launch_revision("grok").unwrap(),
                        &cwd.to_string_lossy(),
                    ),
                    vec![],
                );
            let prompts = ["/goal", "/goal pause", "/compact", "What does /custom do?"];
            for prompt in prompts {
                let reply = crate::chat::commands::send::chat_send_message(
                    app.clone(),
                    app.state(),
                    conversation.id.clone(),
                    prompt.to_owned(),
                    vec![],
                    None,
                    None,
                    None,
                    None,
                    None,
                )
                .await
                .unwrap();
                assert_eq!(reply["success"], true, "{prompt}: {reply}");
            }
            state.external_live_sessions().close_all().await;
            let saved = repository(app).get(app, &conversation.id).await.unwrap();
            assert!(saved.goal_state.is_none());
            let wire = std::fs::read_to_string(directory.join("wire.jsonl")).unwrap();
            let sent: Vec<_> = wire
                .lines()
                .filter_map(|line| serde_json::from_str::<Value>(line).ok())
                .filter(|frame| frame["method"] == "session/prompt")
                .map(|frame| {
                    frame["params"]["prompt"][0]["text"]
                        .as_str()
                        .unwrap()
                        .to_owned()
                })
                .collect();
            assert_eq!(sent.len(), prompts.len(), "{sent:?}");
            for (actual, expected) in sent.iter().zip(prompts) {
                assert!(actual.ends_with(expected), "{expected}: {actual}");
            }
        });
    });
}

#[test]
fn cold_no_load_slash_keeps_the_binding_for_ordinary_history_recovery() {
    if isolated_peer_test() {
        return;
    }
    with_acp_peer("no-load", |app, directory| {
        run_peer(async {
            let id = "conv_cold_slash";
            let repo = repository(app);
            let mut chat = conversation(id);
            chat.messages = vec![
                message("question", "user", "retained question"),
                message("answer", "assistant", "retained answer"),
            ];
            repo.create(app, chat).await.unwrap();
            let cwd =
                crate::external_agents::workspace::ensure_effective_cwd(app, id, None).unwrap();
            let handle = crate::external_agents::session::LiveSessionHandle {
                supports_load: false,
                agent_id: "grok".into(),
                protocol: persistent_protocol_tag(StreamFormat::AcpJsonRpc).into(),
                native_id: "previous-native".into(),
                native_path: None,
                cwd: cwd.to_string_lossy().into_owned(),
            };
            crate::external_agents::session::save_live_handle(app, id, &handle).unwrap();
            let state = app.state::<AppState>();
            state
                .external_discovery()
                .set_cached_external_slash_commands(
                    slash::workspace_command_key(
                        "grok",
                        crate::external_agents::overrides::launch_revision("grok").unwrap(),
                        &handle.cwd,
                    ),
                    vec![],
                );
            let send = |content: &str| {
                crate::chat::commands::send::chat_send_message(
                    app.clone(),
                    app.state(),
                    id.into(),
                    content.to_owned(),
                    vec![],
                    None,
                    None,
                    None,
                    None,
                    None,
                )
            };
            let _ = send("/status").await;
            let refused = repo.get(app, id).await.unwrap();
            let answer = refused.messages.last().unwrap();
            assert_eq!(answer.stream_outcome.as_deref(), Some("error"));
            assert!(
                answer.content.contains("请先发送一条普通消息恢复上下文"),
                "{}",
                answer.content
            );
            assert_eq!(
                crate::external_agents::session::load_live_handle(app, id)
                    .unwrap()
                    .native_id,
                handle.native_id
            );
            assert!(!wire(directory)
                .iter()
                .any(|r| matches!(r["method"].as_str(), Some("session/new" | "session/prompt"))));
            let response = send("continue the task").await.unwrap();
            assert_eq!(response["success"], true, "{response}");
            state.external_live_sessions().close_all().await;
            let requests = wire(directory);
            let prompts: Vec<_> = requests
                .iter()
                .filter(|r| r["method"] == "session/prompt")
                .map(|r| r["params"]["prompt"][0]["text"].as_str().unwrap())
                .collect();
            assert_eq!(prompts.len(), 1);
            for text in ["retained question", "retained answer", "continue the task"] {
                assert!(prompts[0].contains(text), "{prompts:?}");
            }
        });
    });
}

#[test]
fn rejected_external_compact_preserves_compression_timestamp() {
    if isolated_peer_test() {
        return;
    }
    for mode in ["error", "cancel", "complete"] {
        with_acp_peer(mode, |app, _| {
            run_peer(async {
                let mut conversation = conversation("conv_compact_failure");
                conversation.context_state.last_compressed_at = Some(123);
                conversation.context_state.warning = Some("keep warning".into());
                conversation.context_state.compression_count = 2;
                let before = conversation.context_state.clone();
                let conversation = repository(app).create(app, conversation).await.unwrap();
                let cwd = crate::external_agents::workspace::ensure_effective_cwd(
                    app,
                    &conversation.id,
                    None,
                )
                .unwrap();
                app.state::<AppState>()
                    .external_discovery()
                    .set_cached_external_slash_commands(
                        crate::external_agents::slash::workspace_command_key(
                            "grok",
                            crate::external_agents::overrides::launch_revision("grok").unwrap(),
                            &cwd.to_string_lossy(),
                        ),
                        vec![crate::external_agents::types::ExternalCliSlashCommand {
                            is_skill: false,
                            name: "compact".into(),
                            slash: "/compact".into(),
                            description: None,
                            argument_hint: None,
                        }],
                    );
                let result = crate::chat::commands::context::chat_compress_context(
                    app.clone(),
                    app.state(),
                    conversation.id.clone(),
                )
                .await;
                app.state::<AppState>()
                    .external_live_sessions()
                    .close_all()
                    .await;
                let saved = repository(app).get(app, &conversation.id).await.unwrap();
                if mode == "complete" {
                    assert!(result.is_ok(), "completed compact failed: {result:?}");
                    assert_ne!(
                        saved.context_state.last_compressed_at,
                        before.last_compressed_at
                    );
                    assert!(saved.context_state.warning.is_none());
                } else {
                    assert!(result.is_err(), "rejected compact command returned success");
                    assert_eq!(
                        saved.context_state.last_compressed_at, before.last_compressed_at,
                        "rejected compact changed its success timestamp"
                    );
                    assert_eq!(saved.context_state.warning, before.warning);
                }
                assert_eq!(
                    saved.context_state.compression_count,
                    before.compression_count
                );
                assert_eq!(
                    serde_json::to_value(&saved.context_state.compaction_boundaries).unwrap(),
                    serde_json::to_value(&before.compaction_boundaries).unwrap()
                );
                assert!(saved
                    .messages
                    .last()
                    .unwrap()
                    .content
                    .contains("partial answer"));
            })
        });
    }
}

#[test]
fn native_diagnostics_records_real_conversation_id_from_common_entry() {
    if isolated_peer_test() {
        return;
    }
    with_acp_peer("diagnostics", |app, _| {
        run_peer(async {
            let uuid = Uuid::new_v4();
            let mut conversation = conversation(&format!("conv_{uuid}"));
            conversation
                .messages
                .push(message("request", "user", "produce a trace"));
            let mut conversation = repository(app).create(app, conversation).await.unwrap();
            run_external_cli_reply(
                app,
                &app.state(),
                &mut conversation,
                None,
                "produce a trace",
                &[],
                &[],
                None,
                AgentRunEntry::Send,
            )
            .await
            .unwrap()
            .require_completed()
            .unwrap();
            let state = app.state::<AppState>();
            state.external_live_sessions().close_all().await;
            let trace = state.usage_dir.join("native-protocol/current.jsonl");
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
            let records = loop {
                let records: Vec<Value> = std::fs::read_to_string(&trace)
                    .unwrap_or_default()
                    .lines()
                    .filter_map(|line| serde_json::from_str(line).ok())
                    .collect();
                if !records.is_empty() {
                    break records;
                }
                assert!(
                    std::time::Instant::now() < deadline,
                    "common entry produced no native diagnostic records"
                );
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            };
            assert!(
                records
                    .iter()
                    .all(|record| record["conversation"] == conversation.id),
                "native trace lost common-entry conversation attribution: {records:?}"
            );
        })
    });
}

#[test]
fn kivio_server_nested_orchestration_keeps_direct_ownership_and_ancestor_grants() {
    if isolated_peer_test() {
        return;
    }
    with_acp_peer("delegation-catalog", |app, directory| {
        use crate::app_mcp::{issue_chat_credential, ChatMcpClient};
        use crate::chat::orchestration_queue::OrchestrationQueue;
        assert!(app.manage(OrchestrationQueue::load(&directory.join("queue")).unwrap()));
        let state = app.state::<AppState>();
        state.update_settings_for_test(|settings| {
            settings.chat_tools.approval_policy = "auto".into()
        });
        run_peer(async {
            let client = reqwest::Client::builder().no_proxy().build().unwrap();
            let mut root = conversation("conv_nested_root");
            root.external_cwd = Some(directory.join("workspace").to_string_lossy().into_owned());
            root.agent_runtime.external_agent_id = Some("claude".into());
            root.agent_runtime.external_sandbox = Some("bypassPermissions".into());
            repository(app).create(app, root.clone()).await.unwrap();
            let parent = issue_chat_credential(app, &root.id, ChatMcpClient::Standard)
                .await
                .unwrap();
            mcp_initialize(&client, &parent).await;
            let branch = mcp_successful(
                &client,
                &parent,
                "kivio_thread_launch",
                json!({"title":"First level", "agent":"antigravity"}),
            )
            .await;
            let sibling = mcp_successful(
                &client,
                &parent,
                "kivio_thread_launch",
                json!({"title":"Sibling"}),
            )
            .await;
            let child = issue_chat_credential(
                app,
                branch["thread_id"].as_str().unwrap(),
                ChatMcpClient::Antigravity,
            )
            .await
            .unwrap();
            mcp_initialize(&client, &child).await;
            let nested = mcp_successful(
                &client,
                &child,
                "kivio_thread_launch",
                json!({"title":"Second level","agent":"codex"}),
            )
            .await;
            let nested_id = nested["thread_id"].as_str().unwrap();
            let leaf = issue_chat_credential(app, nested_id, ChatMcpClient::Standard)
                .await
                .unwrap();
            mcp_initialize(&client, &leaf).await;
            assert_eq!(
                mcp_successful(
                    &client,
                    &leaf,
                    "kivio_thread_list",
                    json!({"view":"agents"})
                )
                .await["agents"],
                json!([])
            );
            assert_eq!(
                mcp_call(
                    &client,
                    &leaf,
                    "kivio_thread_launch",
                    json!({"title":"Too deep"})
                )
                .await["isError"],
                true
            );
            assert_eq!(
                mcp_call(
                    &client,
                    &parent,
                    "kivio_thread_read",
                    json!({"thread_id":nested_id})
                )
                .await["isError"],
                true
            );
            assert_eq!(
                mcp_call(
                    &client,
                    &child,
                    "kivio_thread_read",
                    json!({"thread_id":sibling["thread_id"]})
                )
                .await["isError"],
                true
            );
            let busy =
                crate::chat::commands::ChatSendReservation::try_acquire(&state, nested_id).unwrap();
            let pending = mcp_successful(
                &client,
                &child,
                "kivio_thread_send",
                json!({"thread_id":nested_id,"text":"keep this out of the native CLI"}),
            )
            .await;
            repository(app)
                .mutate(app, &root.id, |conversation| {
                    conversation.agent_plan_state.mode = crate::chat::types::AgentPlanMode::Plan;
                    Ok(())
                })
                .await
                .unwrap();
            assert_eq!(
                mcp_call(
                    &client,
                    &child,
                    "delegate_task",
                    json!({"task":"cannot use stale root grant"})
                )
                .await["isError"],
                true
            );
            drop(busy);
            assert_eq!(
                mcp_call(
                    &client,
                    &child,
                    "task_status",
                    json!({"task_id":pending["id"]})
                )
                .await["isError"],
                true
            );
            let queued = app
                .state::<OrchestrationQueue>()
                .wait(
                    branch["thread_id"].as_str().unwrap(),
                    pending["id"].as_str().unwrap(),
                    std::time::Duration::from_secs(5),
                )
                .await
                .unwrap();
            assert_eq!(
                queued.status,
                crate::chat::orchestration_queue::QueueStatus::Failed
            );
            assert!(queued
                .error
                .as_deref()
                .is_some_and(|s| s.contains("ancestor")));
        })
    });
}

#[test]
fn error_continuation_carries_unsent_request_on_resumed_session() {
    if isolated_peer_test() {
        return;
    }
    with_acp_peer("fail-first-load", |app, directory| {
        run_peer(async {
            let id = "conv_error_continue_resumed";
            let repo = repository(app);
            let mut chat = conversation(id);
            chat.messages = vec![
                message("u1", "user", "earlier question"),
                message("a1", "assistant", "earlier answer"),
            ];
            repo.create(app, chat).await.unwrap();
            let cwd =
                crate::external_agents::workspace::ensure_effective_cwd(app, id, None).unwrap();
            let handle = crate::external_agents::session::LiveSessionHandle {
                supports_load: true,
                agent_id: "grok".into(),
                protocol: persistent_protocol_tag(StreamFormat::AcpJsonRpc).into(),
                native_id: "fixture-native".into(),
                native_path: None,
                cwd: cwd.to_string_lossy().into_owned(),
            };
            crate::external_agents::session::save_live_handle(app, id, &handle).unwrap();
            let send = |content: &str| {
                crate::chat::commands::send::chat_send_message(
                    app.clone(),
                    app.state(),
                    id.into(),
                    content.to_owned(),
                    vec![],
                    None,
                    None,
                    None,
                    None,
                    None,
                )
            };

            let failed_question = "第一。dsivio account 部分做的太少，整体调研一下给我";
            let _ = send(failed_question).await.unwrap();
            let after_fail = repo.get(app, id).await.unwrap();
            let error_reply = after_fail.messages.last().unwrap();
            assert_eq!(error_reply.stream_outcome.as_deref(), Some("error"));
            assert!(
                error_reply.content.contains("本轮消息尚未发出"),
                "{}",
                error_reply.content
            );

            let response = send("继续").await.unwrap();
            assert_eq!(response["success"], true, "{response}");
            app.state::<AppState>()
                .external_live_sessions()
                .close_all()
                .await;

            let requests = wire(directory);
            let prompts: Vec<_> = requests
                .iter()
                .filter(|r| r["method"] == "session/prompt")
                .map(|r| r["params"]["prompt"][0]["text"].as_str().unwrap())
                .collect();
            assert_eq!(prompts.len(), 1, "{prompts:?}");
            assert!(prompts[0].contains(failed_question), "{prompts:?}");
            assert!(prompts[0].contains("继续"), "{prompts:?}");
        });
    });
}

#[test]
fn first_turn_antigravity_handshake_error_does_not_persist_fake_session_or_drop_request() {
    if isolated_peer_test() {
        return;
    }
    with_acp_peer("fail-first-init", |app, directory| {
        run_peer(async {
            let id = "conv_agy_first_turn_error";
            let repo = repository(app);
            let mut chat = conversation(id);
            chat.agent_runtime.external_agent_id = Some("antigravity".into());
            repo.create(app, chat).await.unwrap();
            let send = |content: &str| {
                crate::chat::commands::send::chat_send_message(
                    app.clone(),
                    app.state(),
                    id.into(),
                    content.to_owned(),
                    vec![],
                    None,
                    None,
                    None,
                    None,
                    None,
                )
            };

            let first_question = "第一。请检查整个账号架构并整理给我";
            let _ = send(first_question).await.unwrap();
            let after_fail = repo.get(app, id).await.unwrap();
            let error_reply = after_fail.messages.last().unwrap();
            assert_eq!(error_reply.stream_outcome.as_deref(), Some("error"));
            assert!(
                error_reply.content.contains("本轮消息尚未发出"),
                "{}",
                error_reply.content
            );
            assert!(
                crate::external_agents::session::load_session(app, id).is_none(),
                "failed first turn must not persist a phantom session id"
            );

            let response = send("继续").await.unwrap();
            assert_eq!(response["success"], true, "{response}");
            app.state::<AppState>()
                .external_live_sessions()
                .close_all()
                .await;

            let requests = wire(directory);
            let session_new = requests
                .iter()
                .find(|r| r["method"] == "session/new")
                .expect("second turn should create a fresh session");
            assert!(
                session_new
                    .pointer("/params/_meta/antigravity/systemPrompt/append")
                    .and_then(Value::as_str)
                    .is_some_and(|s| !s.is_empty()),
                "second turn after failed first turn must still send native systemPrompt.append: {session_new}"
            );
            let prompts: Vec<_> = requests
                .iter()
                .filter(|r| r["method"] == "session/prompt")
                .map(|r| r["params"]["prompt"][0]["text"].as_str().unwrap())
                .collect();
            assert_eq!(prompts.len(), 1, "{prompts:?}");
            assert!(prompts[0].contains(first_question), "{prompts:?}");
            assert!(prompts[0].contains("继续"), "{prompts:?}");
        });
    });
}
