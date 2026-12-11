use super::*;
use crate::external_agents::replay_tests::{pipe_peer, ready, DEADLINE};

#[tokio::test]
async fn offline_replay_recorded_codex_turn_emits_text_usage_and_delivery() {
    let dir = tempfile::tempdir().unwrap();
    let receipt = dir.path().join("receipt");
    let mut child = pipe_peer("codex-real-turn", &receipt);
    let stdin = child.stdin.take().unwrap();
    let mut reader = BufReader::new(child.stdout.take().unwrap()).lines();
    ready(&mut reader).await;
    let mut session = CodexAppServerSession {
        stdin,
        reader,
        stderr_tail: crate::external_agents::spawn::spawn_stderr_tail(child.stderr.take()),
        child,
        thread_id: "01a0d5eb-f0c0-7481-a417-5e8871805cbc".into(),
        cwd: "/replay".into(),
        cli_bin: std::env::current_exe().unwrap(),
        next_id: 3,
        emitted_tools: HashSet::new(),
        active_turn_id: None,
        seen_turn_ids: HashSet::new(),
        child_threads: CodexChildThreads::default(),
        approval_policy: json!("never"), // This recorded turn used the legacy full-access policy.
        sandbox_policy: json!({"type":"dangerFullAccess"}),
        plan_mode: false,
        thread_model: None,
        service_tier: None,
        workspace_write_policy: None,
        pending_sandbox: None,
        pending_service_tier: None,
        mcp_config: json!({}),
        developer_instructions: String::new(),
        pending_developer_instructions: None,
        pending_mentions: Vec::new(),
    };
    let delivery = TurnDelivery::default();
    let (events, mut output) = mpsc::channel(64);
    let (_commands, mut control) = mpsc::channel(8);
    timeout(
        DEADLINE,
        session.run_turn(
            &delivery,
            "Respond with the following text: fixture simple ok",
            None,
            None,
            &[],
            &[],
            &events,
            &mut control,
            None,
            None,
        ),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(delivery.possibly_sent());
    let mut text = String::new();
    let mut completed = Vec::new();
    let mut usage = None;
    while let Ok(event) = output.try_recv() {
        match event {
            UnifiedAgentEvent::TextItemDelta { delta, phase, .. } => {
                assert_eq!(phase, Some(crate::chat::ChatMessageSegmentPhase::Answer));
                text.push_str(&delta);
            }
            UnifiedAgentEvent::TextItemCompleted { id, text, .. } => completed.push((id, text)),
            UnifiedAgentEvent::Usage { usage: value } => usage = Some(value),
            _ => {}
        }
    }
    assert_eq!(text, "fixture simple ok");
    assert_eq!(
        completed,
        [(
            "msg_08fda0295ef7a774016ab5bd70c40887d080d27158f71dce50".to_string(),
            "fixture simple ok".to_string()
        )]
    );
    let usage = usage.expect("recorded native usage");
    assert_eq!(usage.total_tokens, Some(22737));
    assert_eq!(usage.output_tokens, Some(7));
    assert!(timeout(DEADLINE, session.child.wait())
        .await
        .unwrap()
        .unwrap()
        .success());
    session.close().await;
    assert_eq!(std::fs::read_to_string(receipt).unwrap(), "complete");
}

#[test]
fn retry_replay_replaces_the_abandoned_preview_and_preserves_a_specific_failure() {
    let mut events = Vec::new();
    let mut seen = HashSet::new();
    let mut state = CodexTurnState::default();
    let frames = [
        (
            "item/started",
            json!({"item":{"type":"agentMessage","id":"first","phase":"final_answer"}}),
        ),
        (
            "item/agentMessage/delta",
            json!({"itemId":"first","delta":"abandoned"}),
        ),
        (
            "error",
            json!({"willRetry":true,"error":{"message":"upstream","codexErrorInfo":{"responseTooManyFailedAttempts":{"httpStatusCode":429}}}}),
        ),
        (
            "item/agentMessage/delta",
            json!({"itemId":"first","delta":"late"}),
        ),
        (
            "item/started",
            json!({"item":{"type":"agentMessage","id":"second","phase":"final_answer"}}),
        ),
        (
            "item/agentMessage/delta",
            json!({"itemId":"second","delta":"fresh"}),
        ),
        (
            "turn/completed",
            json!({"turn":{"status":"failed","error":{"message":"failed","codexErrorInfo":"other"}}}),
        ),
    ];
    let mut outcome = CodexMapResult::Continue;
    for (method, params) in frames {
        outcome = map_codex_notification(method, &params, &mut seen, &mut state, &mut |event| {
            events.push(event)
        });
    }
    let mut text = std::collections::BTreeMap::<String, String>::new();
    for event in events {
        match event {
            UnifiedAgentEvent::TextItemDelta { id, delta, .. } => {
                text.entry(id).or_default().push_str(&delta)
            }
            UnifiedAgentEvent::TextItemCompleted {
                id, text: value, ..
            } => {
                text.insert(id, value);
            }
            _ => {}
        }
    }
    assert_eq!(text.values().cloned().collect::<String>(), "fresh");
    assert!(matches!(outcome, CodexMapResult::TurnFailed(message)
        if message.contains("responseTooManyFailedAttempts") && message.contains("\"httpStatusCode\":429")));
}
