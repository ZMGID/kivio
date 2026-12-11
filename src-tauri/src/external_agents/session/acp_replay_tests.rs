use super::*;
use crate::external_agents::replay_tests::{pipe_peer, play, ready, DEADLINE};

#[tokio::test]
async fn antigravity_internal_task_echo_stays_out_of_live_and_imported_replies() {
    let notice = concat!(
        "user\nThe following is a <SYSTEM_MESSAGE> not actually sent by the user. ",
        "It is provided by the system as important information to pay attention to.\n\n",
        "<SYSTEM_MESSAGE>\n[Message] timestamp=2000-01-01T00:00:00Z sender=example/task-304 ",
        "priority=MESSAGE_PRIORITY_HIGH content=Task finished with result:\n",
        "Command exited with code 0.\n</SYSTEM_MESSAGE>",
    );
    let reply = format!(
        "正在等待本地验证完成。\n{notice}\n本地验证已通过。<SYSTEM_MESSAGE> 是一个标签。\nuser"
    );
    let update = |kind: &str, text: &str| json!({"sessionUpdate": kind, "content": {"type": "text", "text": text}});
    let expected = "正在等待本地验证完成。\n\n本地验证已通过。<SYSTEM_MESSAGE> 是一个标签。\nuser";
    let ci_started = json!({
        "sessionUpdate":"tool_call", "toolCallId":"ci", "kind":"execute",
        "title":"gh run view 123", "status":"in_progress"
    });
    let ci_finished = json!({
        "sessionUpdate":"tool_call_update", "toolCallId":"ci", "status":"completed",
        "content":[], "rawOutput":{"exit_code":0,"output":"Command exited with code 0.\n\nCommand output:\n\r\r⣾\r\r⣽\r\r⣻\r\u{1b}[32m149813148840 browser-tests: completed / success\u{1b}[0m\r\n"}
    });
    let pr_finished = json!({
        "sessionUpdate":"tool_call", "toolCallId":"pr", "kind":"execute",
        "title":"gh pr view 123", "status":"completed",
        "rawOutput":{"exit_code":1,"output":"Command exited with code 1.\n\nCommand output:\nPull request not found\r\n"}
    });
    let expected_ci_output = "Command exited with code 0.\n\nCommand output:\n149813148840 browser-tests: completed / success\n";
    let expected_pr_output =
        "Command exited with code 1.\n\nCommand output:\nPull request not found\n";
    let (host, mut peer) = tokio::io::duplex(16384);
    let (host_read, mut host_write) = tokio::io::split(host);
    let mut reader = BufReader::new(host_read).lines();
    let (events, mut output) = mpsc::channel(64);
    let (_commands, mut control) = mpsc::channel(1);
    let mut catalog = AcpModelCatalog::default();
    let tools = ManagedAcpTools::default();
    let live = acp_read_prompt(
        &mut reader,
        &mut host_write,
        None,
        7,
        "ours",
        AcpPromptTail::AntigravityWake,
        None,
        &tools,
        &mut catalog,
        None,
        &events,
        &mut control,
        None,
    );
    let replay = async {
        let split_start = reply.find("user\nThe following").unwrap() + 2;
        let split_end = reply.find("</SYSTEM_MESSAGE>").unwrap() + 6;
        for frame in [
            ci_started.clone(),
            ci_finished.clone(),
            pr_finished.clone(),
            update("agent_message_chunk", &reply[..split_start]),
            update("agent_message_chunk", &reply[split_start..split_end]),
            update("agent_message_chunk", &reply[split_end..]),
        ] {
            write_rpc_line(
                &mut peer,
                json!({
                    "jsonrpc": "2.0", "method": "session/update", "params": {
                        "sessionId": "ours", "update": frame
                    }
                }),
            )
            .await
            .unwrap();
        }
        write_rpc_result(&mut peer, &json!(7), json!({"stopReason": "end_turn"}))
            .await
            .unwrap();
    };
    let (result, ()) = timeout(DEADLINE, async { tokio::join!(live, replay) })
        .await
        .unwrap();
    result.unwrap();
    let observed: Vec<_> = std::iter::from_fn(|| output.try_recv().ok()).collect();
    let visible: String = observed
        .iter()
        .filter_map(|event| match event {
            UnifiedAgentEvent::TextDelta { delta } => Some(delta.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(visible, expected);
    assert!(matches!(
        &observed[..5],
        [
            UnifiedAgentEvent::ToolUse { id: ci, .. },
            UnifiedAgentEvent::ToolUse { id: ci_meta, .. },
            UnifiedAgentEvent::ToolResult { tool_use_id: ci_result, content: ci_output, is_error: false, .. },
            UnifiedAgentEvent::ToolUse { id: pr, .. },
            UnifiedAgentEvent::ToolResult { tool_use_id: pr_result, content: pr_output, is_error: true, .. }
        ] if ci == "ci" && ci_meta == ci && ci_result == ci && ci_output == expected_ci_output
            && pr == "pr" && pr_result == pr && pr_output == expected_pr_output
    ));

    let updates = [
        update("user_message_chunk", notice),
        ci_started,
        ci_finished,
        pr_finished,
        update("agent_message_chunk", &reply),
    ];
    let imported = crate::external_agents::import_history::parse_antigravity_acp_updates(&updates);
    assert_eq!(imported.len(), 2);
    assert_eq!(imported[0].message.content, notice);
    assert_eq!(imported[1].message.content, expected);
    let answer = &imported[1].message;
    assert_eq!(
        answer.segments.last().unwrap().text.as_deref(),
        Some(expected)
    );
    assert_eq!(
        answer.tool_calls[0].status,
        crate::chat::types::ToolCallStatus::Success
    );
    assert_eq!(
        answer.tool_calls[0].result_preview.as_deref(),
        Some(expected_ci_output)
    );
    assert_eq!(
        answer.tool_calls[1].status,
        crate::chat::types::ToolCallStatus::Error
    );
    assert_eq!(
        answer.tool_calls[1].error.as_deref(),
        Some(expected_pr_output)
    );
    let other_agent = crate::external_agents::import_history::parse_acp_updates(&updates);
    assert_eq!(other_agent[1].message.content, reply);
}

#[test]
fn antigravity_reply_filter_handles_bare_and_unterminated_system_notices() {
    let mut filter = AntigravityReplyText::default();
    let bare = concat!(
        "进度同步完成。\r\n",
        "The following is a <SYSTEM_MESSAGE> not actually sent by the user. ",
        "It is provided by the system as important information to pay attention to.\r\n\r\n",
        "<SYSTEM_MESSAGE>\r\n[Message] timestamp=2026-12-11T08:30:35Z sender=task-400 ",
        "content=still running without closing tag",
    );
    let mut out = String::new();
    let chars: Vec<char> = bare.chars().collect();
    for chunk in chars.chunks(5) {
        let piece: String = chunk.iter().collect();
        out.push_str(&filter.push(&piece));
    }
    out.push_str(&filter.finish());
    assert_eq!(out, "进度同步完成。\n");
}

#[tokio::test]
async fn offline_replay_grok_subagent_finishes_in_the_launching_turns_card() {
    let dir = tempfile::tempdir().unwrap();
    let receipt = dir.path().join("receipt");
    let mut child = pipe_peer("acp-adapted-grok-subagent", &receipt);
    let stdin = child.stdin.take().unwrap();
    let mut reader = BufReader::new(child.stdout.take().unwrap()).lines();
    ready(&mut reader).await;
    let mut session = AcpSession {
        stdin,
        reader,
        stderr_tail: crate::external_agents::spawn::spawn_stderr_tail(child.stderr.take()),
        child,
        agent_id: "grok".into(),
        session_id: "00000000-0000-4000-8000-000000000001".into(),
        prompt_tail: AcpPromptTail::None,
        grok_subagents: Some(GrokSubagents::default()),
        permission_fallback: None,
        kivio_tools: ManagedAcpTools::default(),
        _opencode_mcp_config: None,
        supports_load: true,
        next_id: 7,
        model_config_id: None,
        reasoning_config_id: None,
        reasoning_supports_default: false,
        reasoning_via_config_only: false,
        current_model: None,
        default_model: None,
        current_reasoning: None,
        default_reasoning: None,
        mode_state: Value::Null,
        current_mode: None,
        model_catalog: AcpModelCatalog::default(),
        terminals: None,
        pending_fallback_instructions: None,
    };
    let (late, mut late_output) = mpsc::unbounded_channel();
    session.set_late_subagent_sink(std::sync::Arc::new(move |event| {
        late.send(event).unwrap();
    }));
    let control = spawn_acp_session_actor(session);
    let send = |prompt: &str| {
        let (events, output) = mpsc::channel(16);
        let (done, result) = tokio::sync::oneshot::channel();
        let cmd = SessionCommand::RunTurn {
            delivery: TurnDelivery::default(),
            cancelled: None,
            prompt: prompt.into(),
            model: None,
            reasoning: None,
            sandbox: None,
            images: vec![],
            extra_writable_roots: vec![],
            events,
            done,
            approvals: None,
        };
        (cmd, output, result)
    };
    let (cmd, mut output, result) = send("Replay the background subagent");
    control.send(cmd).await.unwrap();
    timeout(DEADLINE, result).await.unwrap().unwrap().unwrap();
    let card_id = match output.try_recv().unwrap() {
        UnifiedAgentEvent::ToolUse { id, name, input } => {
            assert_eq!(name, "subagent");
            assert_eq!(input["provider"], "grok");
            assert_eq!(input["description"], "Sleep then reply done");
            id
        }
        event => panic!("expected subagent card, got {event:?}"),
    };
    while let Ok(event) = output.try_recv() {
        assert!(
            matches!(event, UnifiedAgentEvent::Usage { .. }),
            "{event:?}"
        );
    }
    let progress = timeout(DEADLINE, late_output.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(
        matches!(progress, UnifiedAgentEvent::SubagentProgress { task_id, status, steps, .. }
        if task_id == card_id && status == "running" && steps == ["run_terminal_command"])
    );
    let finished = timeout(DEADLINE, late_output.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(
        matches!(finished, UnifiedAgentEvent::SubagentProgress { task_id, status, preview, .. }
        if task_id == card_id && status == "completed" && preview == "SUBAGENT_DONE")
    );
    let (cmd, mut output, result) = send("Next ordinary prompt");
    control.send(cmd).await.unwrap();
    timeout(DEADLINE, result).await.unwrap().unwrap().unwrap();
    assert!(output.try_recv().is_err());
    assert!(late_output.try_recv().is_err());
    timeout(DEADLINE, control.finished()).await.unwrap();
    assert_eq!(std::fs::read_to_string(receipt).unwrap(), "complete");
}

#[tokio::test]
async fn offline_replay_adapted_grok_acp_turn_uses_production_reader() {
    let (host, peer) = tokio::io::duplex(65536);
    let (host_read, mut host_write) = tokio::io::split(host);
    let (peer_read, peer_write) = tokio::io::split(peer);
    let mut reader = BufReader::new(host_read).lines();
    let mut terminals = AcpTerminalHost::new(std::env::temp_dir());
    let (events, mut output) = mpsc::channel(128);
    let (_commands, mut control) = mpsc::channel(8);
    let mut catalog = AcpModelCatalog::default();
    let kivio_tools = ManagedAcpTools::default();
    let run = acp_read_prompt(
        &mut reader,
        &mut host_write,
        Some(&mut terminals),
        7,
        "00000000-0000-4000-8000-000000000001",
        AcpPromptTail::None,
        None,
        &kivio_tools,
        &mut catalog,
        None,
        &events,
        &mut control,
        None,
    );
    let peer = play("acp-adapted-grok-turn", peer_read, peer_write);
    let (result, ()) = timeout(DEADLINE, async { tokio::join!(run, peer) })
        .await
        .unwrap();
    result.unwrap();
    let mut text = String::new();
    let mut thinking = String::new();
    while let Ok(event) = output.try_recv() {
        match event {
            UnifiedAgentEvent::TextDelta { delta } => text.push_str(&delta),
            UnifiedAgentEvent::ThinkingDelta { delta } => thinking.push_str(&delta),
            _ => {}
        }
    }
    assert_eq!(text, "fixture simple ok");
    assert!(!thinking.is_empty());
}

#[tokio::test]
async fn grok_handshake_model_notifications_supply_usage_only_prompt_capacity() {
    let (host, mut peer) = tokio::io::duplex(8192);
    let (host_read, mut host_write) = tokio::io::split(host);
    let mut reader = BufReader::new(host_read).lines();
    let mut terminals = AcpTerminalHost::new(std::env::temp_dir());
    let (events, mut output) = mpsc::channel(8);
    let (_commands, mut control) = mpsc::channel(1);
    let mut catalog = AcpModelCatalog::default();

    // Grok sends the unscoped catalog and a scoped model_changed before session/new returns its id.
    let advertised = json!({"currentModelId":"launch","availableModels":[
        {"modelId":"launch","_meta":{"totalContextTokens":500000}},
        {"modelId":"native","_meta":{"totalContextTokens":64000}}
    ]});
    let changed = |sid, model| {
        json!({"jsonrpc":"2.0","method":"_x.ai/session_notification",
        "params":{"sessionId":sid,"update":{"sessionUpdate":"model_changed","model_id":model}}})
    };
    let used = json!({"jsonrpc":"2.0","method":"session/update","params":{
        "sessionId":"ours","update":{"sessionUpdate":"usage_update","used":16000}
    }});
    for (reply_id, advertised, model, expected) in [
        (2, advertised, "native", 64_000),
        (
            4,
            json!({"availableModels":[{"modelId":"selected","_meta":{"totalContextTokens":128000}}]}),
            "selected",
            128_000,
        ),
    ] {
        write_rpc_line(
            &mut peer,
            json!({"jsonrpc":"2.0","method":"_x.ai/models/update","params":advertised}),
        )
        .await
        .unwrap();
        write_rpc_line(&mut peer, changed("ours", model))
            .await
            .unwrap();
        write_rpc_line(&mut peer, changed("other", "launch"))
            .await
            .unwrap();
        let (known_session, requested, reply) = if reply_id == 2 {
            (None, None, json!({"sessionId":"ours"}))
        } else {
            (Some("ours"), Some("alias"), json!({}))
        };
        write_rpc_result(&mut peer, &json!(reply_id), reply)
            .await
            .unwrap();
        acp_read_until_id(
            &mut reader,
            &mut host_write,
            Some(&mut terminals),
            catalog.handshake(known_session, requested),
            reply_id,
            DEADLINE,
        )
        .await
        .unwrap()
        .into_result()
        .unwrap();

        write_rpc_line(&mut peer, used.clone()).await.unwrap();
        write_rpc_result(
            &mut peer,
            &json!(reply_id + 1),
            json!({"stopReason":"end_turn"}),
        )
        .await
        .unwrap();
        acp_read_prompt(
            &mut reader,
            &mut host_write,
            Some(&mut terminals),
            reply_id + 1,
            "ours",
            AcpPromptTail::None,
            None,
            &ManagedAcpTools::default(),
            &mut catalog,
            None,
            &events,
            &mut control,
            None,
        )
        .await
        .unwrap();
        assert!(
            matches!(output.try_recv(), Ok(UnifiedAgentEvent::Usage { usage })
            if usage.context_tokens == Some(16000) && usage.context_window_tokens == Some(expected))
        );
    }
}
