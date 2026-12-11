use super::*;
use crate::external_agents::replay_tests::{fixture, ready, Step, DEADLINE};

#[test]
fn claude_replay_peer() {
    use std::io::{BufRead, Write};

    let Ok(name) = std::env::var("KIVIO_BATCH_B_CLAUDE_REPLAY") else {
        return;
    };
    let mut input = std::io::stdin().lock().lines();
    println!("KIVIO_REPLAY_READY");
    std::io::stdout().flush().unwrap();
    for step in fixture(&name) {
        match step {
            Step::Expect { frame } => {
                let line = input.next().unwrap().unwrap();
                let actual: Value = serde_json::from_str(&line).unwrap();
                assert_eq!(actual["type"], frame["type"]);
                if frame["type"] == "user" {
                    let content = &actual["message"]["content"];
                    let prompt = content.as_str().or_else(|| {
                        let blocks = content.as_array()?;
                        if let [block] = blocks.as_slice() {
                            block["text"].as_str()
                        } else {
                            None
                        }
                    });
                    assert_eq!(prompt, frame["message"]["content"][0]["text"].as_str());
                    assert_eq!(actual["message"]["role"], "user");
                } else {
                    assert_eq!(
                        actual["response"]["request_id"],
                        frame["response"]["request_id"]
                    );
                    assert_eq!(actual["response"]["subtype"], frame["response"]["subtype"]);
                }
            }
            Step::Emit { frame } => {
                println!("{frame}");
                std::io::stdout().flush().unwrap();
            }
        }
    }
    std::fs::write(
        std::env::var_os("KIVIO_REPLAY_RECEIPT").unwrap(),
        "complete",
    )
    .unwrap();
    std::process::exit(0);
}

#[tokio::test]
async fn offline_replay_claude_recorded_approval_fails_closed_and_disconnect_keeps_delivery_uncertain(
) {
    for (fixture_name, disconnected) in [
        ("claude-recorded-approval", false),
        ("claude-disconnect", true),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let receipt = dir.path().join("receipt");
        let mut child = crate::external_agents::spawn::AgentChild::spawn(
            tokio::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "external_agents::session::claude_stream::replay_tests::claude_replay_peer",
                    "--nocapture",
                ])
                .env("KIVIO_BATCH_B_CLAUDE_REPLAY", fixture_name)
                .env("KIVIO_REPLAY_RECEIPT", &receipt)
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .no_console_window()
                .kill_on_drop(true),
        )
        .unwrap();
        let stdin = child.stdin.take().unwrap();
        let mut reader = BufReader::new(child.stdout.take().unwrap()).lines();
        ready(&mut reader).await;
        let mut session = ClaudeStreamJsonSession {
            stdin,
            reader,
            stderr_tail: Some(crate::external_agents::spawn::spawn_stderr_tail(
                child.stderr.take(),
            )),
            child,
            chat_mcp_config: None,
            handler: create_stream_handler(StreamFormat::ClaudeStreamJson),
            session_id: String::new(),
            active_model: None,
            active_permission_mode:
                crate::external_agents::providers::claude::DEFAULT_PERMISSION_MODE.to_string(),
            active_effort: String::new(),
            stale_frames_left: 0,
            idle_handler: None,
            idle_wake_text: String::new(),
            idle_wake_usage: None,
        };
        // Background-task bookkeeping can finish while a separate wake reply is streaming.
        if !disconnected {
            for frame in [
                json!({"type":"system","subtype":"init","model":"claude-opus"}),
                json!({"type":"assistant","message":{"content":[{"type":"text","text":"Background finished."}]}}),
                json!({"type":"result","origin":{"kind":"task-notification"},"num_turns":0,"result":""}),
            ] {
                assert!(matches!(
                    session.classify_idle_stream_frame(&frame),
                    IdlePump::Quiet
                ));
            }
            let final_frame = json!({"type":"result","origin":{"kind":"task-notification"},"num_turns":1,"result":"Background finished."});
            assert!(matches!(session.classify_idle_stream_frame(&final_frame),
                IdlePump::Side(IdleSideEffect::WakeMessage { text, model: Some(model), .. })
                    if text == "Background finished." && model == "claude-opus"));
        }
        let (events, mut output) = mpsc::channel(64);
        let (_commands, mut control) = mpsc::channel(8);
        let delivery = TurnDelivery::default();
        let result = timeout(
            DEADLINE,
            session.run_turn(
                &delivery,
                "probe",
                None,
                Some("off"),
                None,
                &[],
                &events,
                &mut control,
                None,
                None,
            ),
        )
        .await
        .unwrap();
        assert!(delivery.possibly_sent());
        assert_eq!(result.is_err(), disconnected, "{result:?}");
        let mut text = String::new();
        while let Ok(event) = output.try_recv() {
            if let UnifiedAgentEvent::TextDelta { delta } = event {
                text.push_str(&delta);
            }
        }
        assert_eq!(
            text,
            if disconnected {
                ""
            } else {
                "permission unavailable"
            }
        );
        assert!(timeout(DEADLINE, session.child.wait())
            .await
            .unwrap()
            .unwrap()
            .success());
        session.close().await;
        assert_eq!(std::fs::read_to_string(receipt).unwrap(), "complete");
    }
}
