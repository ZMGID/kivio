use super::*;
use crate::external_agents::replay_tests::{pipe_peer, ready, DEADLINE};

#[tokio::test]
async fn offline_replay_recorded_pi_turn_emits_text_usage_and_delivery() {
    use crate::external_agents::diagnostics::NativeDiagnostics;
    use crate::external_agents::session::live::{SessionCommand, TurnDelivery};
    use crate::external_agents::types::StreamFormat;

    let dir = tempfile::tempdir().unwrap();
    let receipt = dir.path().join("receipt");
    let (_diagnostics, capture, trace) = NativeDiagnostics::test_capture(StreamFormat::PiRpc);
    let actor = capture
        .scope_spawn(async {
            let mut child = pipe_peer("pi-real-turn", &receipt);
            let stdin = Arc::new(Mutex::new(child.stdin.take().unwrap()));
            let mut reader = BufReader::new(child.stdout.take().unwrap()).lines();
            ready(&mut reader).await;
            let stderr = crate::external_agents::spawn::spawn_stderr_tail(child.stderr.take());
            spawn_pi_rpc_session_actor(PiRpcSession {
                _mcp_extension: None,
                child,
                stdin,
                reader: Arc::new(Mutex::new(reader)),
                session_id: "replay-session".into(),
                resumed: false,
                selection: PiSelection::default(),
                default_selection: PiSelection::default(),
                stderr_tail: Arc::new(Mutex::new(String::new())),
                _stderr_task: tokio::spawn(async move {
                    let _ = stderr.await;
                }),
            })
        })
        .await;
    let _generation = actor
        .observe_generation(17)
        .expect("captured actor connection");
    let delivery = TurnDelivery::default();
    let (events, mut output) = mpsc::channel(64);
    let (done, completion) = oneshot::channel();
    actor
        .send(SessionCommand::RunTurn {
            delivery: delivery.clone(),
            cancelled: None,
            prompt: "Respond with the following text: fixture simple ok".into(),
            model: None,
            reasoning: None,
            sandbox: None,
            images: vec![],
            extra_writable_roots: vec![],
            events,
            done,
            approvals: None,
        })
        .await
        .unwrap();
    timeout(DEADLINE, completion)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(delivery.possibly_sent());
    let mut events = Vec::new();
    while let Ok(event) = output.try_recv() {
        events.push(event);
    }
    let text: String = events
        .iter()
        .filter_map(|event| match event {
            UnifiedAgentEvent::TextDelta { delta }
            | UnifiedAgentEvent::TextItemDelta { delta, .. } => Some(delta.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(text, "fixture simple ok");
    assert!(events.iter().any(|event| matches!(event, UnifiedAgentEvent::Usage { usage } if usage.total_tokens == Some(1814) && usage.output_tokens == Some(28))));
    timeout(DEADLINE, actor.finished()).await.unwrap();
    assert_eq!(std::fs::read_to_string(receipt).unwrap(), "complete");
    let records: Vec<Value> = trace
        .try_iter()
        .map(|(_, line)| serde_json::from_slice(&line).unwrap())
        .collect();
    let frames: Vec<_> = records
        .iter()
        .filter(|record| record["event"] == "frame")
        .collect();
    for kind in ["prompt", "message_update", "agent_end"] {
        assert!(
            frames
                .iter()
                .any(|record| record["kind"] == kind && record["observed_during_generation"] == 17),
            "missing Pi actor trace for {kind}"
        );
    }
    let connection = frames[0]["connection"].clone();
    assert!(frames
        .iter()
        .all(|record| record["connection"] == connection));
    let serialized = serde_json::to_string(&records).unwrap();
    assert!(!serialized.contains("fixture simple ok"));
    assert!(!serialized.contains("The user wants me"));
}

#[tokio::test]
async fn pi_replay_survives_extension_output_and_auto_compaction_retry() {
    let frames = [
        "extension initialized",
        r#"{"type":"agent_start"}"#,
        r#"{"type":"message_update","assistantMessageEvent":{"type":"error","reason":"error"}}"#,
        r#"{"type":"turn_end","message":{"stopReason":"error","errorMessage":"context overflow"}}"#,
        r#"{"type":"compaction_start"}"#,
        r#"{"type":"compaction_end","willRetry":true,"result":{"tokensBefore":900,"estimatedTokensAfter":100}}"#,
        r#"{"type":"extension_error","extensionPath":"notice.mjs","event":"turn_end","error":"extension warning"}"#,
        r#"{"type":"extension_ui_request","method":"setStatus","statusText":"\u001b[31mRendering\u001b[0m"}"#,
        r#"{"type":"extension_ui_request","method":"setStatus","statusText":""}"#,
        r#"{"type":"message_end","message":{"role":"custom","display":true,"content":"custom notice"}}"#,
        r#"{"type":"message_update","assistantMessageEvent":{"type":"thinking_start","contentIndex":0}}"#,
        r#"{"type":"message_update","assistantMessageEvent":{"type":"thinking_delta","contentIndex":0,"delta":"stale"}} "#,
        r#"{"type":"message_update","assistantMessageEvent":{"type":"thinking_start","contentIndex":0}}"#,
        r#"{"type":"message_update","assistantMessageEvent":{"type":"thinking_delta","contentIndex":0,"delta":"fresh reasoning"}}"#,
        r#"{"type":"message_update","assistantMessageEvent":{"type":"thinking_end","contentIndex":0}}"#,
        r#"{"type":"message_update","assistantMessageEvent":{"type":"text_delta","delta":"recovered"}}"#,
        r#"{"type":"agent_settled","aborted":false}"#,
    ].join("\n") + "\n";
    let mut reader = BufReader::new(frames.as_bytes()).lines();
    let stdin = Arc::new(Mutex::new(tokio::io::sink()));
    let mut events = Vec::new();
    drain_pi_rpc_lines(
        &mut reader,
        &stdin,
        &mut |event| events.push(event),
        None,
        None,
        || false,
        None,
        false,
        true,
    )
    .await
    .unwrap();
    let mut notices = Vec::new();
    let mut thinking = String::new();
    let mut answer = String::new();
    for event in events {
        match event {
            UnifiedAgentEvent::Error { message } => panic!("recovered turn failed: {message}"),
            UnifiedAgentEvent::StatusNote { text } => notices.push(text),
            UnifiedAgentEvent::ThinkingDelta { delta } => thinking.push_str(&delta),
            UnifiedAgentEvent::TextDelta { delta } => answer.push_str(&delta),
            _ => {}
        }
    }
    assert_eq!(thinking, "fresh reasoning");
    assert_eq!(answer, "recovered");
    assert!(notices
        .iter()
        .any(|note| note.contains("notice.mjs · turn_end · extension warning")));
    assert!(notices.ends_with(&[
        "Rendering".to_owned(),
        String::new(),
        "custom notice".to_owned()
    ]));
}

#[tokio::test(start_paused = true)]
async fn manual_compaction_abort_settles_with_or_without_a_compact_response() {
    for responsive in [true, false] {
        let (stdout, mut peer_stdout) = tokio::io::duplex(1024);
        let mut reader = BufReader::new(stdout).lines();
        let stdin = Arc::new(Mutex::new(tokio::io::sink()));
        peer_stdout
            .write_all(b"{\"type\":\"compaction_start\"}\n")
            .await
            .unwrap();
        if responsive {
            peer_stdout.write_all(concat!(
                "{\"type\":\"compaction_end\",\"reason\":\"manual\",\"aborted\":true}\n",
                "{\"type\":\"response\",\"id\":1,\"command\":\"compact\",\"success\":false,\"error\":\"Interrupted\"}\n",
            ).as_bytes()).await.unwrap();
        }
        let mut events = Vec::new();
        let result = timeout(
            Duration::from_secs(6),
            drain_pi_rpc_lines(
                &mut reader,
                &stdin,
                &mut |event| events.push(event),
                None,
                None,
                || !responsive,
                None,
                true,
                true,
            ),
        )
        .await
        .expect("manual compact drains within the cancel deadline");
        let expected = if responsive {
            "cancelled"
        } else {
            crate::external_agents::session::live::CANCELLED_SESSION_LOST
        };
        assert_eq!(result, Err(expected.to_owned()));
        assert!(
            matches!(events.last(), Some(UnifiedAgentEvent::StatusNote { text }) if text.is_empty())
        );
        assert!(!events.iter().any(|event| matches!(
            event,
            UnifiedAgentEvent::Error { .. } | UnifiedAgentEvent::CliCompacted { .. }
        )));
        drop(peer_stdout);
    }
}
