#[allow(dead_code)]
#[path = "../examples/support/mod.rs"]
mod support;

use kivio_agent_sdk::{
    agent::{
        content::ContentKind,
        control::AgentRunHandle,
        events::{AgentEvent, AgentEventKind, EventDelivery},
        provider_runtime::{ModelCall, ModelOutputSink, ModelRuntime, ProviderFuture},
        recovery::{RecoveryDecision, RecoveryInput, RecoverySnapshot},
        run_agent_loop,
        session::{NoSessionPolicy, PolicyFuture, RunSnapshot, SessionPolicy, TurnDecision},
        types::{AgentRunResult, AgentRunStatus},
        AgentRunError, InjectionSources,
    },
    model::{
        FinishReason, GenerateOutput, ModelError, ModelErrorKind, ModelUsage, PendingToolCall,
    },
};
use std::{
    collections::VecDeque,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc, Mutex,
    },
};

struct Model {
    calls: AtomicUsize,
    outputs: Mutex<VecDeque<Result<GenerateOutput, ModelError>>>,
}
impl Model {
    fn new(outputs: Vec<Result<GenerateOutput, ModelError>>) -> Self {
        Self {
            calls: AtomicUsize::new(0),
            outputs: Mutex::new(outputs.into()),
        }
    }
}
impl ModelRuntime for Model {
    fn generate<'a>(
        &'a self,
        call: ModelCall,
        sink: &'a mut dyn ModelOutputSink,
    ) -> ProviderFuture<'a, Result<GenerateOutput, ModelError>> {
        Box::pin(async move {
            sink.request_started(&call);
            self.calls.fetch_add(1, Ordering::SeqCst);
            self.outputs
                .lock()
                .unwrap()
                .pop_front()
                .expect("unexpected model request")
        })
    }
}
fn text(value: &str) -> GenerateOutput {
    GenerateOutput::text(value.into(), None)
}
fn tool() -> GenerateOutput {
    let mut output = text("");
    output.tool_calls.push(PendingToolCall {
        id: "echo-1".into(),
        function_name: "echo".into(),
        arguments: serde_json::json!({"text":"partial work"}),
        arguments_raw: r#"{"text":"partial work"}"#.into(),
        arguments_parse_error: None,
        signature: None,
    });
    output
}
async fn run(model: &Model, policy: &mut dyn SessionPolicy) -> AgentRunResult {
    run_observed(model, policy).await.0
}

#[tokio::test]
async fn tool_requiring_a_checkpoint_cannot_run_without_one() {
    let model = Model::new(vec![Ok(tool()), Ok(text("unexpected answer"))]);
    let mut config = support::config(&model, support::initial_history());
    config.tools[0].checkpoint_before_dispatch = true;
    let executor = Arc::new(support::EchoTool::new(true));
    let control = Arc::new(support::Control::default());
    let result = run_agent_loop(
        config,
        &support::Host,
        executor.clone(),
        &mut NoSessionPolicy,
        &mut InjectionSources::new(),
        &|_: &AgentEvent<'_>| EventDelivery::Accepted,
        support::handle(&control),
    )
    .await;

    assert_eq!(executor.call_count(), 0);
    let Err(AgentRunError::Failed { partial, .. }) = result else {
        panic!("a required checkpoint failure must end the run");
    };
    assert_eq!(model.calls.load(Ordering::SeqCst), 1);
    partial.history.snapshot().unwrap();
}
#[tokio::test]
async fn successful_checkpoint_sees_the_pending_call_before_execution() {
    use kivio_agent_sdk::agent::{host::ToolDispatchCheckpoint, AgentHost, AgentHostFuture};
    struct Checkpoint(Arc<support::EchoTool>, AtomicUsize);
    impl AgentHost for Checkpoint {
        fn checkpoint_tool_dispatch<'a>(
            &'a self,
            checkpoint: ToolDispatchCheckpoint<'a>,
        ) -> AgentHostFuture<'a, Result<(), String>> {
            Box::pin(async move {
                assert_eq!(self.0.call_count(), 0);
                assert_eq!(checkpoint.tool_records.last().unwrap().id, "echo-1");
                assert!(checkpoint.completed_messages.is_empty());
                let history =
                    kivio_agent_sdk::agent::history::export_history(checkpoint.history.context());
                assert_eq!(history.last().unwrap()["tool_calls"][0]["id"], "echo-1");
                self.1.fetch_add(1, Ordering::SeqCst);
                Ok(())
            })
        }
    }
    let model = Model::new(vec![Ok(tool()), Ok(text("complete"))]);
    let mut config = support::config(&model, support::initial_history());
    config.tools[0].checkpoint_before_dispatch = true;
    let executor = Arc::new(support::EchoTool::new(true));
    let checkpoint = Checkpoint(executor.clone(), AtomicUsize::new(0));
    let result = run_agent_loop(
        config,
        &checkpoint,
        executor.clone(),
        &mut NoSessionPolicy,
        &mut InjectionSources::new(),
        &|_: &AgentEvent<'_>| EventDelivery::Accepted,
        support::handle(&Arc::new(support::Control::default())),
    )
    .await
    .unwrap();
    assert_eq!(result.status, AgentRunStatus::Completed);
    assert_eq!(checkpoint.1.load(Ordering::SeqCst), 1);
    assert_eq!(executor.call_count(), 1);
}

async fn run_observed(
    model: &Model,
    policy: &mut dyn SessionPolicy,
) -> (AgentRunResult, Vec<String>) {
    let deltas = Mutex::new(Vec::new());
    let control = Arc::new(support::Control::default());
    let result = run_agent_loop(
        support::config(model, support::initial_history()),
        &support::Host,
        Arc::new(support::EchoTool::new(true)),
        policy,
        &mut InjectionSources::new(),
        &|event: &AgentEvent<'_>| {
            if let AgentEventKind::Content { delta, .. } = &event.kind {
                deltas.lock().unwrap().push((*delta).into());
            }
            EventDelivery::Accepted
        },
        support::handle(&control),
    )
    .await
    .unwrap();
    (result, deltas.into_inner().unwrap())
}
#[derive(Default)]
struct Recovery {
    continue_after: bool,
    retry: bool,
    errors: Vec<ModelError>,
}
impl SessionPolicy for Recovery {
    fn recover(&mut self, run: RecoverySnapshot<'_>, error: &ModelError) -> RecoveryDecision {
        self.errors.push(error.clone());
        if self.retry {
            RecoveryDecision::Retry(RecoveryInput::Reduced(run.history.to_vec()))
        } else {
            RecoveryDecision::Complete("temporary failure notice".into())
        }
    }
    fn finish_turn<'a>(
        &'a mut self,
        run: RunSnapshot<'a>,
        _: AgentRunHandle,
    ) -> PolicyFuture<'a, Result<TurnDecision, String>> {
        Box::pin(async move {
            Ok(
                if self.continue_after
                    && run
                        .history
                        .last()
                        .is_some_and(|m| m.text_content() == "temporary failure notice")
                {
                    TurnDecision::Continue
                } else {
                    TurnDecision::Default
                },
            )
        })
    }
}

#[tokio::test]
async fn empty_planning_variants_retry_and_account_for_both_responses() {
    for (body, reasoning) in [
        ("", None),
        ("", Some("thinking")),
        ("<|DSML|tool_calls></|DSML|tool_calls>", None),
    ] {
        let mut empty = GenerateOutput::text(body.into(), reasoning.map(str::to_owned));
        empty.usage = Some(ModelUsage {
            input_tokens: Some(10),
            output_tokens: Some(2),
            ..Default::default()
        });
        let mut answer = text("retry answer");
        answer.usage = Some(ModelUsage {
            input_tokens: Some(20),
            output_tokens: Some(3),
            ..Default::default()
        });
        let model = Model::new(vec![Ok(empty), Ok(answer)]);
        let result = run(&model, &mut NoSessionPolicy).await;
        assert_eq!(model.calls.load(Ordering::SeqCst), 2);
        assert_eq!(result.content, "retry answer");
        assert_eq!(result.status, AgentRunStatus::Completed);
        let usage = result.usage.unwrap();
        assert_eq!(
            (usage.input_tokens, usage.output_tokens),
            (Some(30), Some(5))
        );
    }
}

#[tokio::test]
async fn consecutive_empty_planning_uses_existing_recovery_with_diagnostics() {
    let mut empty = GenerateOutput::text("".into(), Some("thinking".into()));
    empty.finish_reason = Some(FinishReason::from_openai("stop"));
    empty.usage = Some(ModelUsage {
        input_tokens: Some(20),
        output_tokens: Some(2),
        ..Default::default()
    });
    let model = Model::new(vec![Ok(tool()), Ok(empty.clone()), Ok(empty)]);
    let mut policy = Recovery::default();
    let (result, deltas) = run_observed(&model, &mut policy).await;
    assert!(!deltas.contains(&result.content));
    assert_eq!(model.calls.load(Ordering::SeqCst), 3);
    assert_eq!(result.status, AgentRunStatus::Recovered);
    assert_eq!(result.content, "temporary failure notice");
    assert_eq!(policy.errors.len(), 1);
    let error = &policy.errors[0];
    assert_eq!(error.kind, ModelErrorKind::EmptyResponse);
    for part in [
        "empty assistant response",
        "finish_reason=Stop",
        "text_chars=0",
        "reasoning_chars=8",
        "tool_calls=0",
        "tool_drafts=0",
        "input_tokens=20",
        "output_tokens=2",
    ] {
        assert!(
            error.message.contains(part),
            "{} missing {part}",
            error.message
        );
    }
    assert!(!error.message.contains("thinking"));
    assert_eq!(result.usage.unwrap().input_tokens, Some(40));
    assert!(result
        .segments
        .iter()
        .any(|s| s.text.as_deref() == Some("temporary failure notice")));
}

#[tokio::test]
async fn valid_tool_response_resets_empty_retry_streak() {
    let model = Model::new(vec![
        Ok(text("")),
        Ok(tool()),
        Ok(text("")),
        Ok(text("final answer")),
    ]);
    let result = run(&model, &mut NoSessionPolicy).await;
    assert_eq!(model.calls.load(Ordering::SeqCst), 4);
    assert_eq!(result.content, "final answer");
    assert_eq!(result.tool_records.len(), 1);
}

#[tokio::test]
async fn recovered_answer_continuation_keeps_facts_but_discards_notice_segments() {
    for (synthesis, empty) in [(false, false), (true, false), (true, true)] {
        let mut outputs = vec![Ok(tool())];
        if synthesis {
            outputs.push(Err(ModelError::with_kind(
                "unsupported tools",
                ModelErrorKind::ToolsUnsupported,
            )));
        }
        outputs.extend([
            if empty {
                Ok(text(""))
            } else {
                Err(ModelError::with_kind(
                    "failure",
                    ModelErrorKind::EmptyResponse,
                ))
            },
            Ok(text("final answer")),
        ]);
        let model = Model::new(outputs);
        let (result, deltas) = run_observed(
            &model,
            &mut Recovery {
                continue_after: true,
                ..Default::default()
            },
        )
        .await;
        assert!(!deltas
            .iter()
            .any(|delta| delta == "temporary failure notice"));
        assert_eq!(result.status, AgentRunStatus::Completed);
        assert_eq!(result.content, "final answer");
        assert_eq!(result.tool_records.len(), 1);
        assert!(result.segments.iter().any(|s| s.kind == ContentKind::Tool));
        assert!(result
            .segments
            .iter()
            .any(|s| s.text.as_deref() == Some("final answer")));
        assert!(!result
            .segments
            .iter()
            .any(|s| s.text.as_deref() == Some("temporary failure notice")));
        assert_eq!(
            result
                .generated_history
                .iter()
                .filter(|m| m.text_content() == "temporary failure notice")
                .count(),
            1
        );
        assert!(result
            .generated_history
            .iter()
            .any(|m| m.text_content().contains("partial work")));
    }
}

#[tokio::test]
async fn model_written_recovery_survives_continuation_even_when_it_matches_policy_text() {
    let model = Model::new(vec![
        Ok(tool()),
        Err(ModelError::with_kind(
            "failure",
            ModelErrorKind::EmptyResponse,
        )),
        Ok(text("temporary failure notice")),
        Ok(text("final answer")),
    ]);
    let (result, deltas) = run_observed(
        &model,
        &mut Recovery {
            continue_after: true,
            retry: true,
            ..Default::default()
        },
    )
    .await;
    assert_eq!(result.content, "final answer");
    assert_eq!(result.tool_records.len(), 1);
    assert_eq!(
        deltas
            .iter()
            .filter(|delta| delta.as_str() == "temporary failure notice")
            .count(),
        1
    );
    assert!(result
        .segments
        .iter()
        .any(|s| s.text.as_deref() == Some("temporary failure notice")));
}

#[tokio::test]
async fn image_only_planning_is_a_valid_answer_without_retry() {
    let mut output = text("");
    output
        .images
        .push(kivio_agent_sdk::model::GeneratedImageData {
            mime_type: "image/png".into(),
            data: "aGVsbG8=".into(),
        });
    let model = Model::new(vec![Ok(output)]);
    let result = run(&model, &mut NoSessionPolicy).await;
    assert_eq!(model.calls.load(Ordering::SeqCst), 1);
    assert_eq!(result.status, AgentRunStatus::Completed);
    assert_eq!(result.images.len(), 1);
}

#[tokio::test]
async fn restoring_recovery_keeps_earlier_valid_text_even_if_it_matches_notice() {
    let model = Model::new(vec![
        Ok(text("temporary failure notice")),
        Ok(tool()),
        Err(ModelError::with_kind(
            "failure",
            ModelErrorKind::EmptyResponse,
        )),
        Ok(text("final answer")),
    ]);
    let result = run(
        &model,
        &mut Recovery {
            continue_after: true,
            ..Default::default()
        },
    )
    .await;
    let notices: Vec<_> = result
        .segments
        .iter()
        .filter(|s| s.text.as_deref() == Some("temporary failure notice"))
        .collect();
    assert_eq!(
        notices.len(),
        1,
        "only the earlier valid planning answer remains"
    );
    assert_eq!(
        notices[0].phase,
        kivio_agent_sdk::agent::content::ContentPhase::Plain
    );
}

/// Streams reasoning and a tool draft, then finishes with no usable output.
struct StreamedEmptyThenAnswer {
    calls: AtomicUsize,
}
impl ModelRuntime for StreamedEmptyThenAnswer {
    fn generate<'a>(
        &'a self,
        call: ModelCall,
        sink: &'a mut dyn ModelOutputSink,
    ) -> ProviderFuture<'a, Result<GenerateOutput, ModelError>> {
        Box::pin(async move {
            sink.request_started(&call);
            if self.calls.fetch_add(1, Ordering::SeqCst) == 0 {
                use kivio_agent_sdk::model::StreamPart;
                sink.emit(StreamPart::ReasoningDelta {
                    delta: "half a thought".into(),
                })?;
                sink.emit(StreamPart::ToolCallStart {
                    id: "draft-1".into(),
                    name: "echo".into(),
                })?;
                return Ok(GenerateOutput::text(
                    String::new(),
                    Some("half a thought".into()),
                ));
            }
            Ok(text("retry answer"))
        })
    }
}

#[tokio::test]
async fn empty_retry_withdraws_streamed_reasoning_and_tool_drafts() {
    let model = StreamedEmptyThenAnswer {
        calls: AtomicUsize::new(0),
    };
    let control = Arc::new(support::Control::default());
    let discarded = Mutex::new(Vec::new());
    let result = run_agent_loop(
        support::config(&model, support::initial_history()),
        &support::Host,
        Arc::new(support::EchoTool::new(true)),
        &mut NoSessionPolicy,
        &mut InjectionSources::new(),
        &|event: &AgentEvent<'_>| {
            if let kivio_agent_sdk::agent::events::AgentEventKind::AttemptDiscarded {
                reasoning_chars,
                tool_ids,
                ..
            } = &event.kind
            {
                discarded
                    .lock()
                    .unwrap()
                    .push((*reasoning_chars, tool_ids.clone()));
            }
            EventDelivery::Accepted
        },
        support::handle(&control),
    )
    .await
    .unwrap();
    assert_eq!(model.calls.load(Ordering::SeqCst), 2);
    assert_eq!(result.status, AgentRunStatus::Completed);
    assert_eq!(result.content, "retry answer");
    assert!(result.tool_records.is_empty());
    let discarded = discarded.into_inner().unwrap();
    assert!(
        discarded
            .iter()
            .any(|(chars, tools)| *chars > 0 && tools == &vec!["draft-1".to_string()]),
        "{discarded:?}"
    );
}

/// Delivers one message after the first complete answer, like a sub-agent report.
struct NoticeAfterAnswer {
    role: kivio_agent_sdk::model::ModelRole,
    sent: bool,
}
impl kivio_agent_sdk::agent::InjectionSource for NoticeAfterAnswer {
    fn collect<'a>(
        &'a mut self,
        context: kivio_agent_sdk::agent::InjectionContext<'a>,
        admission: &'a mut kivio_agent_sdk::agent::InjectionAdmission,
    ) -> kivio_agent_sdk::agent::InjectionFuture<
        'a,
        Result<(), kivio_agent_sdk::agent::InjectionError>,
    > {
        Box::pin(async move {
            if self.sent
                || context.boundary != kivio_agent_sdk::agent::InjectionBoundary::BeforeFinish
            {
                return Ok(());
            }
            self.sent = true;
            admission.pending(kivio_agent_sdk::agent::InjectionBatch::new(vec![
                kivio_agent_sdk::agent::host::SessionInput::append(
                    kivio_agent_sdk::agent::RuntimeMessage::text(self.role, "Background job done."),
                ),
            ]));
            Ok(())
        })
    }
}

async fn run_with_notice(
    model: &Model,
    role: kivio_agent_sdk::model::ModelRole,
    policy: &mut Recovery,
) -> AgentRunResult {
    let control = Arc::new(support::Control::default());
    run_agent_loop(
        support::config(model, support::initial_history()),
        &support::Host,
        Arc::new(support::EchoTool::new(true)),
        policy,
        &mut InjectionSources::new().with(NoticeAfterAnswer { role, sent: false }),
        &|_: &AgentEvent<'_>| EventDelivery::Accepted,
        support::handle(&control),
    )
    .await
    .unwrap()
}

#[tokio::test]
async fn empty_reply_to_a_delivered_notice_keeps_the_answer_without_error() {
    let model = Model::new(vec![Ok(tool()), Ok(text("final answer")), Ok(text(""))]);
    let mut policy = Recovery::default();
    let result = run_with_notice(
        &model,
        kivio_agent_sdk::model::ModelRole::Developer,
        &mut policy,
    )
    .await;
    assert_eq!(
        model.calls.load(Ordering::SeqCst),
        3,
        "no retry for nothing-to-add"
    );
    assert_eq!(result.status, AgentRunStatus::Completed);
    assert!(policy.errors.is_empty(), "{:?}", policy.errors);
    assert_eq!(result.tool_records.len(), 1);
    let texts: Vec<_> = result
        .segments
        .iter()
        .filter(|s| s.kind == ContentKind::Text)
        .filter_map(|s| s.text.as_deref())
        .collect();
    assert_eq!(texts, ["final answer"]);
}

#[tokio::test]
async fn empty_reply_to_user_input_still_retries() {
    let model = Model::new(vec![
        Ok(tool()),
        Ok(text("final answer")),
        Ok(text("")),
        Ok(text("follow-up answer")),
    ]);
    let mut policy = Recovery::default();
    let result =
        run_with_notice(&model, kivio_agent_sdk::model::ModelRole::User, &mut policy).await;
    assert_eq!(model.calls.load(Ordering::SeqCst), 4);
    assert_eq!(result.status, AgentRunStatus::Completed);
    assert_eq!(result.content, "follow-up answer");
}

#[tokio::test]
async fn reasoning_only_length_stop_at_output_cap_fails_without_empty_retry() {
    let mut truncated = GenerateOutput::text(String::new(), Some("runaway thought".into()));
    truncated.finish_reason = Some(FinishReason::from_openai("length"));
    truncated.usage = Some(ModelUsage {
        input_tokens: Some(508_060),
        output_tokens: Some(262_144),
        ..Default::default()
    });
    let model = Model::new(vec![Ok(truncated)]);
    let mut config = support::config(&model, support::initial_history());
    config.options.max_tokens = 262_144;
    let control = Arc::new(support::Control::default());
    let err = run_agent_loop(
        config,
        &support::Host,
        Arc::new(support::EchoTool::new(true)),
        &mut NoSessionPolicy,
        &mut InjectionSources::new(),
        &|_: &AgentEvent<'_>| EventDelivery::Accepted,
        support::handle(&control),
    )
    .await
    .expect_err("length stop at output cap must fail instead of succeeding");

    assert_eq!(
        model.calls.load(Ordering::SeqCst),
        1,
        "length stop at output cap must not repeat as a flaky empty response"
    );
    let AgentRunError::Failed {
        cause: kivio_agent_sdk::agent::AgentFailure::Model { source, .. },
        ..
    } = err
    else {
        panic!("expected model failure, got {err:?}");
    };
    assert_eq!(source.kind, ModelErrorKind::OutputTruncated);
    for part in [
        "hit the output token limit before producing a visible response",
        "finish_reason=Length",
        "text_chars=0",
        "reasoning_chars=15",
        "input_tokens=508060",
        "output_tokens=262144",
    ] {
        assert!(
            source.message.contains(part),
            "{} missing {part}",
            source.message
        );
    }
}

#[tokio::test]
async fn reasoning_only_length_stop_after_tools_degrades_without_empty_retry() {
    let mut truncated = GenerateOutput::text(String::new(), Some("long thinking".into()));
    truncated.finish_reason = Some(FinishReason::from_openai("length"));
    truncated.usage = Some(ModelUsage {
        input_tokens: Some(50_000),
        output_tokens: Some(8_192),
        ..Default::default()
    });
    let model = Model::new(vec![Ok(tool()), Ok(truncated)]);
    let mut policy = Recovery::default();
    let result = run(&model, &mut policy).await;
    assert_eq!(
        model.calls.load(Ordering::SeqCst),
        2,
        "must not retry empty length stop before entering recovery"
    );
    assert_eq!(result.status, AgentRunStatus::Recovered);
    assert_eq!(policy.errors.len(), 1);
    assert_eq!(policy.errors[0].kind, ModelErrorKind::OutputTruncated);
}

#[tokio::test]
async fn plain_empty_length_stop_preserves_usage_for_billing_and_recovery() {
    let mut truncated = GenerateOutput::text(String::new(), Some("runaway thought".into()));
    truncated.finish_reason = Some(FinishReason::from_openai("length"));
    truncated.usage = Some(ModelUsage {
        input_tokens: Some(12_345),
        output_tokens: Some(4_096),
        ..Default::default()
    });
    let model = Model::new(vec![Ok(truncated)]);
    let mut config = support::config(&model, support::initial_history());
    config.tools.clear();
    config.options.max_tokens = 4_096;
    let control = Arc::new(support::Control::default());
    let err = run_agent_loop(
        config,
        &support::Host,
        Arc::new(support::EchoTool::new(true)),
        &mut NoSessionPolicy,
        &mut InjectionSources::new(),
        &|_: &AgentEvent<'_>| EventDelivery::Accepted,
        support::handle(&control),
    )
    .await
    .expect_err("non-recoverable empty length stop must fail");

    let AgentRunError::Failed {
        cause: kivio_agent_sdk::agent::AgentFailure::Model { source, .. },
        partial,
    } = err
    else {
        panic!("expected model failure, got {err:?}");
    };
    assert_eq!(source.kind, ModelErrorKind::OutputTruncated);
    let usage = partial
        .usage
        .expect("usage must be merged before returning empty_length_stop_error");
    assert_eq!(usage.input_tokens, Some(12_345));
    assert_eq!(usage.output_tokens, Some(4_096));
}

#[tokio::test]
async fn synthesis_length_stop_with_streamed_reasoning_discards_attempt_before_recovery() {
    struct StreamedSynthesisLengthStop {
        calls: AtomicUsize,
    }
    impl ModelRuntime for StreamedSynthesisLengthStop {
        fn generate<'a>(
            &'a self,
            call: ModelCall,
            sink: &'a mut dyn ModelOutputSink,
        ) -> ProviderFuture<'a, Result<GenerateOutput, ModelError>> {
            Box::pin(async move {
                sink.request_started(&call);
                match self.calls.fetch_add(1, Ordering::SeqCst) {
                    0 => Ok(tool()),
                    1 => Err(ModelError::with_kind(
                        "tools unsupported on synthesis",
                        ModelErrorKind::ToolsUnsupported,
                    )),
                    _ => {
                        use kivio_agent_sdk::model::StreamPart;
                        sink.emit(StreamPart::ReasoningDelta {
                            delta: "runaway synthesis reasoning".into(),
                        })?;
                        let mut out = GenerateOutput::text(
                            String::new(),
                            Some("runaway synthesis reasoning".into()),
                        );
                        out.finish_reason = Some(FinishReason::from_openai("length"));
                        out.usage = Some(ModelUsage {
                            input_tokens: Some(1_000),
                            output_tokens: Some(4_096),
                            ..Default::default()
                        });
                        Ok(out)
                    }
                }
            })
        }
    }

    let model = StreamedSynthesisLengthStop {
        calls: AtomicUsize::new(0),
    };
    let mut config = support::config(&model, support::initial_history());
    config.options.max_tokens = 4_096;
    let control = Arc::new(support::Control::default());
    let discarded = Mutex::new(Vec::new());
    let mut policy = Recovery::default();
    let result = run_agent_loop(
        config,
        &support::Host,
        Arc::new(support::EchoTool::new(true)),
        &mut policy,
        &mut InjectionSources::new(),
        &|event: &AgentEvent<'_>| {
            if let AgentEventKind::AttemptDiscarded {
                reasoning_chars, ..
            } = &event.kind
            {
                discarded.lock().unwrap().push(*reasoning_chars);
            }
            EventDelivery::Accepted
        },
        support::handle(&control),
    )
    .await
    .unwrap();
    assert_eq!(result.status, AgentRunStatus::Recovered);
    assert_eq!(policy.errors.len(), 1);
    assert_eq!(policy.errors[0].kind, ModelErrorKind::OutputTruncated);
    let discarded = discarded.into_inner().unwrap();
    assert!(
        discarded.iter().any(|chars| *chars > 0),
        "synthesis empty length stop must discard streamed reasoning before recovery: {discarded:?}"
    );
}

#[tokio::test]
async fn truncation_recovery_retry_preserves_non_truncation_error_kind() {
    use kivio_agent_sdk::agent::session::{
        ContextPreparation, ContextReason, ContextSnapshot, ContextUpdate, PolicyProgress,
        SessionPolicy,
    };
    struct CompactingPolicy;
    impl SessionPolicy for CompactingPolicy {
        fn prepare_context<'a>(
            &'a mut self,
            reason: ContextReason,
            run: ContextSnapshot<'a>,
            _: AgentRunHandle,
            _: &'a dyn PolicyProgress,
        ) -> PolicyFuture<'a, Result<ContextPreparation, String>> {
            Box::pin(async move {
                if matches!(reason, ContextReason::Overflow) {
                    let mut compacted = run.history.to_vec();
                    compacted.push(kivio_agent_sdk::agent::RuntimeMessage::text(
                        kivio_agent_sdk::model::ModelRole::Developer,
                        "compacted summary",
                    ));
                    return Ok(ContextPreparation {
                        update: Some(ContextUpdate::SendView(compacted)),
                        blocked: false,
                    });
                }
                Ok(ContextPreparation::default())
            })
        }
    }

    let mut recoverable_length = GenerateOutput::text("partial".into(), None);
    recoverable_length.finish_reason = Some(FinishReason::from_openai("length"));
    recoverable_length.usage = Some(ModelUsage {
        input_tokens: Some(500),
        output_tokens: Some(100),
        ..Default::default()
    });
    let model = Model::new(vec![
        Ok(recoverable_length),
        Err(ModelError::with_kind(
            "429 too many requests",
            ModelErrorKind::RateLimited,
        )),
    ]);
    let mut config = support::config(&model, support::initial_history());
    config.tools.clear();
    config.options.max_tokens = 4_096;
    let control = Arc::new(support::Control::default());
    let err = run_agent_loop(
        config,
        &support::Host,
        Arc::new(support::EchoTool::new(true)),
        &mut CompactingPolicy,
        &mut InjectionSources::new(),
        &|_: &AgentEvent<'_>| EventDelivery::Accepted,
        support::handle(&control),
    )
    .await
    .expect_err("rate limit after compaction retry must fail");

    let AgentRunError::Failed {
        cause: kivio_agent_sdk::agent::AgentFailure::Model { source, .. },
        ..
    } = err
    else {
        panic!("expected model failure, got {err:?}");
    };
    assert_eq!(
        source.kind,
        ModelErrorKind::RateLimited,
        "non-truncation errors during recovery retry must keep their original kind"
    );
}
