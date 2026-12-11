mod support;

use kivio_agent_sdk::model::{
    gemini::{GeminiConfig, GeminiProvider},
    responses::{OpenAiResponsesConfig, OpenAiResponsesProvider},
    GenerateRequest, LanguageModelProvider, ModelErrorKind, ModelMessage, ModelRole, StreamPart,
};
use serde_json::json;
use support::{event, Response, Server};

fn request() -> GenerateRequest {
    GenerateRequest {
        model: "test-model".into(),
        system: String::new(),
        tools: vec![],
        messages: vec![ModelMessage::text(ModelRole::User, "hello")],
        options: Default::default(),
        metadata: Default::default(),
    }
}

#[tokio::test]
async fn chat_failed_and_missing_finish_reasons_never_complete_partial_answers() {
    for (reason, kind, retry) in [
        (
            Some("content_filter"),
            ModelErrorKind::ContentModeration,
            false,
        ),
        (Some("network_error"), ModelErrorKind::Transport, true),
        (Some("upstream_failure"), ModelErrorKind::Other, false),
        (None, ModelErrorKind::Transport, true),
    ] {
        let chunk = json!({"choices":[{"delta":{"content":"partial"},"finish_reason":reason}]});
        let body = json!({"choices":[{"message":{"content":"partial"},"finish_reason":reason}]});
        let server = Server::start(vec![
            Response::Json(body),
            Response::Sse(event(chunk) + "data: [DONE]\n\n"),
        ])
        .await;
        let provider = server.provider();
        let mut events = Vec::new();
        for result in [
            provider.generate(request()).await,
            provider
                .stream(request(), &mut |part| {
                    events.push(part);
                    Ok(())
                })
                .await,
        ] {
            let error = result.expect_err("partial answer was reported as complete");
            assert_eq!(error.partial_text.as_deref(), Some("partial"));
            assert_eq!(error.kind, kind);
            assert_eq!(error.is_retryable_stream_error(), retry);
            assert_eq!(error.provider_code.as_deref(), reason);
        }
        assert!(events
            .iter()
            .any(|p| matches!(p, StreamPart::TextDelta { delta } if delta == "partial")));
        assert!(!events
            .iter()
            .any(|p| matches!(p, StreamPart::Finish { .. })));
    }
}

#[tokio::test]
async fn chat_commits_the_finished_choice_while_the_usage_connection_stays_open() {
    let wire = event(json!({"choices":[{"delta":{"content":"answer"},"finish_reason":"stop"}]}))
        + &event(json!({"choices":[],"usage":{"prompt_tokens":12,"completion_tokens":4}}))
        + &event(json!({"choices":[{"delta":{"content":"after finish"}}]}));
    let server = Server::start(vec![Response::Hold(wire)]).await;
    let provider = server.provider();
    let output = tokio::time::timeout(
        std::time::Duration::from_secs(1),
        provider.stream(request(), &mut |_| Ok(())),
    )
    .await
    .expect("a finished choice must not wait for the proxy to close")
    .unwrap();
    assert_eq!(output.text, "answer");
    assert_eq!(output.usage.unwrap().output_tokens, Some(4));
}

#[tokio::test]
async fn responses_message_ids_and_phases_survive_history_for_the_original_provider() {
    use kivio_agent_sdk::{
        agent::history::RuntimeMessage,
        model::responses::{
            decode_responses_body_at_endpoint, request_body, OpenAiResponsesOptions,
        },
    };
    let items = [
        json!({"type":"message","role":"assistant","status":"completed","id":"msg_a","phase":"commentary","content":[{"type":"output_text","text":"Checking.","annotations":[]}]}),
        json!({"type":"message","role":"assistant","status":"completed","id":"msg_b","phase":"final_answer","content":[{"type":"output_text","text":"Done.","annotations":[]}]}),
    ];
    let response = json!({"status":"completed","output":items});
    let mut added = items[0].clone();
    added["content"] = json!([]);
    let wire = event(json!({"type":"response.output_item.added","output_index":0,"item":added}))
        + &event(
            json!({"type":"response.output_text.delta","item_id":"msg_a","content_index":0,"delta":"Checking."}),
        )
        + &event(
            json!({"type":"response.output_text.done","item_id":"msg_a","content_index":0,"text":"Checking."}),
        )
        + &event(json!({"type":"response.output_item.done","output_index":1,"item":items[1]}))
        + &event(
            json!({"type":"response.completed","response":{"status":"completed","output":[]}}),
        );
    let official: reqwest::Url = "https://api.openai.com/v1/responses".parse().unwrap();
    let collected = decode_responses_body_at_endpoint(
        &response.to_string(),
        "official fixture",
        "test-model",
        Some(&official),
    )
    .unwrap();
    let server = Server::start_at(
        "/responses",
        vec![Response::Json(response), Response::Sse(wire)],
    )
    .await;
    let provider = OpenAiResponsesProvider::new(
        reqwest::Client::new(),
        OpenAiResponsesConfig::new(server.endpoint.clone()),
    );
    for (origin, output) in [
        (official.clone(), collected),
        (
            server.endpoint.clone(),
            provider.generate(request()).await.unwrap(),
        ),
        (
            server.endpoint.clone(),
            provider.stream(request(), &mut |_| Ok(())).await.unwrap(),
        ),
    ] {
        assert_eq!(output.text, "Checking.Done.");
        let legacy = RuntimeMessage::model(output.replay_message())
            .to_legacy()
            .remove(0);
        let restored = RuntimeMessage::from_legacy(legacy).unwrap();
        let mut next = request();
        next.messages = vec![restored.model_message().unwrap().clone()];
        for (endpoint, same) in [
            (origin, true),
            ("https://other.example/v1/responses".parse().unwrap(), false),
        ] {
            let input = request_body(
                &next,
                false,
                &OpenAiResponsesOptions {
                    endpoint: Some(endpoint),
                    ..Default::default()
                },
            )["input"]
                .clone();
            if same {
                let input = input.as_array().unwrap();
                assert_eq!(input.len(), items.len());
                for (actual, expected) in input.iter().zip(&items) {
                    for field in ["type", "role", "id", "phase"] {
                        assert_eq!(actual[field], expected[field]);
                    }
                    assert_eq!(actual["content"][0]["text"], expected["content"][0]["text"]);
                }
            } else {
                assert_eq!(input.as_array().unwrap().len(), 1);
                assert_eq!(input[0]["content"][0]["text"], "Checking.Done.");
                assert_ne!(input[0]["id"], "msg_a");
                assert!(input[0].get("phase").is_none());
            }
        }
    }
}

#[tokio::test]
async fn responses_only_delivers_confirmed_tool_calls() {
    let item = json!({"id":"fc_a","call_id":"call_a","type":"function_call",
        "name":"lookup","arguments":"{}","status":"completed"});
    let added = event(json!({"type":"response.output_item.added","item":{
        "id":"fc_a","call_id":"call_a","name":"lookup","type":"function_call","arguments":""}}));
    let done = event(json!({"type":"response.output_item.done","item":item}));
    let partial = event(
        json!({"type":"response.function_call_arguments.delta","item_id":"fc_a","delta":"{}"}),
    );
    let completed = |output| {
        event(
            json!({"type":"response.completed","response":{"status":"completed","output":output}}),
        )
    };
    for (stream, expected) in [
        (added.clone() + &partial + &completed(json!([])), false),
        (done.clone() + &completed(json!([item])), true),
        (added + &completed(json!([item])), true),
        (completed(json!([item])), true),
    ] {
        let server = Server::start_at("/responses", vec![Response::Sse(stream)]).await;
        let provider = OpenAiResponsesProvider::new(
            reqwest::Client::new(),
            OpenAiResponsesConfig::new(server.endpoint.clone()),
        );
        let mut events = vec![];
        let result = provider
            .stream(request(), &mut |part| {
                events.push(part);
                Ok(())
            })
            .await;
        if expected {
            let output = result.unwrap();
            assert_eq!(output.finish_reason.unwrap().legacy_name(), "tool_calls");
            assert_eq!(output.tool_calls.len(), 1);
            assert_eq!(output.tool_calls[0].id, "call_a");
            assert_eq!(output.tool_calls[0].arguments, json!({}));
        } else {
            assert!(
                result.is_err(),
                "unconfirmed arguments must not be executable"
            );
        }
        assert_eq!(
            events
                .iter()
                .filter(|part| matches!(part, StreamPart::ToolCallDone { .. }))
                .count(),
            usize::from(expected)
        );
    }
}

#[tokio::test]
async fn responses_recovers_missing_visible_text_from_the_terminal_snapshot() {
    let terminal = event(
        json!({"type":"response.completed","response":{"status":"completed","output":[
            {"type":"message","id":"msg_a","content":[{"type":"output_text","text":"hello "},{"type":"refusal","refusal":"world"}]}
        ]}}),
    );
    for prefix in ["", "hel", "hello "] {
        let delta =
            event(json!({"type":"response.output_text.delta","item_id":"msg_a","delta":prefix}));
        let server = Server::start_at("/responses", vec![Response::Sse(delta + &terminal)]).await;
        let provider = OpenAiResponsesProvider::new(
            reqwest::Client::new(),
            OpenAiResponsesConfig::new(server.endpoint.clone()),
        );
        let mut visible = String::new();
        let output = provider
            .stream(request(), &mut |part| {
                if let StreamPart::TextDelta { delta } = part {
                    visible.push_str(&delta);
                }
                Ok(())
            })
            .await
            .unwrap();
        assert_eq!(output.text, "hello world");
        assert_eq!(visible, output.text);
    }
}

#[tokio::test]
async fn responses_buffered_rejects_an_unfinished_call_in_a_completed_turn() {
    let unfinished = json!({"type":"function_call","id":"fc_a","call_id":"call_a",
        "name":"lookup","arguments":"{}","status":"in_progress"});
    let server = Server::start_at("/responses", vec![
        Response::Json(json!({"status":"completed","output":[unfinished]})),
        Response::Json(json!({"status":"incomplete","incomplete_details":{"reason":"max_output_tokens"},"output":[unfinished]})),
    ]).await;
    let provider = OpenAiResponsesProvider::new(
        reqwest::Client::new(),
        OpenAiResponsesConfig::new(server.endpoint.clone()),
    );
    assert!(provider.generate(request()).await.is_err());
    let truncated = provider.generate(request()).await.unwrap();
    assert_eq!(truncated.finish_reason.unwrap().legacy_name(), "length");
    assert_eq!(truncated.tool_calls.len(), 1);
}

#[tokio::test]
async fn gemini_blocked_responses_are_errors_in_both_delivery_modes() {
    for value in [
        json!({"promptFeedback":{"blockReason":"SAFETY"}}),
        json!({"candidates":[{"content":{"parts":[{"functionCall":{"name":"echo","args":{}}}]},"finishReason":"SAFETY"}]}),
        json!({"candidates":[{"finishReason":"MALFORMED_FUNCTION_CALL"}]}),
    ] {
        let server = Server::start_paths(
            "/gemini",
            vec![
                "/gemini/models/test-model:generateContent".into(),
                "/gemini/models/test-model:streamGenerateContent?alt=sse".into(),
            ],
            vec![
                Response::Json(value.clone()),
                Response::Sse(event(value.clone())),
            ],
        )
        .await;
        let provider = GeminiProvider::new(
            reqwest::Client::builder().no_proxy().build().unwrap(),
            GeminiConfig::new(server.endpoint.clone()),
        );
        let buffered = provider.generate(request()).await;
        let mut events = vec![];
        let streamed = provider
            .stream(request(), &mut |part| {
                events.push(part);
                Ok(())
            })
            .await;
        for result in [buffered, streamed] {
            let error = result.expect_err("blocked output must not succeed");
            assert_eq!(
                error.kind,
                if value.to_string().contains("SAFETY") {
                    ModelErrorKind::ContentModeration
                } else {
                    ModelErrorKind::Other
                }
            );
        }
        assert!(!events.iter().any(|part| matches!(
            part,
            StreamPart::Finish { .. } | StreamPart::ToolCallStart { .. }
        )));
    }
}

#[tokio::test]
async fn gemini_continuation_keeps_partial_text_and_trailing_usage() {
    let candidate = json!({"content":{"parts":[{"text":"partial"}]},"finishReason":"CONTINUATION"});
    let usage = json!({"promptTokenCount":100,"candidatesTokenCount":5,"thoughtsTokenCount":70,"totalTokenCount":175});
    let value = json!({"candidates":[candidate],"usageMetadata":usage});
    let wire = event(json!({"usageMetadata":{"promptTokenCount":100}}))
        + &event(json!({"candidates":[candidate],"usageMetadata":{"candidatesTokenCount":2}}))
        + &event(
            json!({"usageMetadata":{"candidatesTokenCount":5,"thoughtsTokenCount":70,"totalTokenCount":175}}),
        );
    let server = Server::start_paths(
        "/gemini",
        vec![
            "/gemini/models/test-model:generateContent".into(),
            "/gemini/models/test-model:streamGenerateContent?alt=sse".into(),
        ],
        vec![Response::Json(value), Response::Hold(wire)],
    )
    .await;
    let provider = GeminiProvider::new(
        reqwest::Client::builder().no_proxy().build().unwrap(),
        GeminiConfig::new(server.endpoint.clone()),
    );
    for output in [
        provider.generate(request()).await.unwrap(),
        provider.stream(request(), &mut |_| Ok(())).await.unwrap(),
    ] {
        assert_eq!(output.text, "partial");
        assert_eq!(
            output.finish_reason.unwrap().kind,
            kivio_agent_sdk::model::FinishKind::Length
        );
        let usage = output.usage.unwrap();
        assert_eq!(usage.input_tokens, Some(100));
        assert_eq!(usage.output_tokens, Some(75));
        assert_eq!(usage.reasoning_tokens, Some(70));
    }
}

#[tokio::test]
async fn responses_refusal_is_visible_once_in_both_delivery_modes() {
    for deltas in [false, true] {
        let message = json!({"type":"message","id":"msg_a","role":"assistant","content":[{"type":"refusal","refusal":"Cannot help."}]});
        let response = json!({"status":"completed","output":[message]});
        let mut wire = String::new();
        if deltas {
            wire.push_str(&event(json!({"type":"response.refusal.delta","item_id":"msg_a","content_index":0,"delta":"Cannot "})));
            wire.push_str(&event(json!({"type":"response.refusal.delta","item_id":"msg_a","content_index":0,"delta":"help."})));
        }
        wire.push_str(&event(json!({"type":"response.refusal.done","item_id":"msg_a","content_index":0,"refusal":"Cannot help."})));
        wire.push_str(&event(
            json!({"type":"response.output_item.done","item":message}),
        ));
        wire.push_str(&event(
            json!({"type":"response.completed","response":response}),
        ));
        let server = Server::start_at(
            "/responses",
            vec![Response::Json(response), Response::Sse(wire)],
        )
        .await;
        let provider = OpenAiResponsesProvider::new(
            reqwest::Client::builder().no_proxy().build().unwrap(),
            OpenAiResponsesConfig::new(server.endpoint.clone()),
        );
        assert_eq!(
            provider.generate(request()).await.unwrap().text,
            "Cannot help."
        );
        let mut visible = String::new();
        let output = provider
            .stream(request(), &mut |part| {
                if let StreamPart::TextDelta { delta } = part {
                    visible.push_str(&delta);
                }
                Ok(())
            })
            .await
            .unwrap();
        assert_eq!(output.text, "Cannot help.");
        assert_eq!(visible, "Cannot help.");
    }
}

#[tokio::test]
async fn grok_length_continuation_keeps_partial_text_and_ordered_output() {
    use kivio_agent_sdk::model::{responses::ResponsesFormat, FinishKind, MessagePart};

    let items = [
        json!({"type":"web_search_call","id":"ws_1","status":"completed","action":{"type":"search","query":"q"}}),
        json!({"type":"reasoning","id":"rs_1","encrypted_content":"cipher","summary":[]}),
        json!({"type":"message","role":"assistant","id":"msg_1","status":"completed","content":[{"type":"output_text","text":"found","annotations":[]}]}),
        json!({"type":"message","role":"assistant","id":"msg_2","status":"incomplete","content":[{"type":"output_text","text":" partial","annotations":[]}]}),
    ];
    let unfinished = json!({"type":"function_call","id":"fc_1","call_id":"call_1",
        "name":"lookup","arguments":"","status":"incomplete"});
    for (streamed, with_search, with_call) in [
        (false, true, false),
        (true, true, false),
        (false, true, true),
        (true, false, true),
    ] {
        let mut expected = items[usize::from(!with_search)..].to_vec();
        if with_call {
            expected.push(unfinished.clone());
        }
        let first = json!({"status":"incomplete","incomplete_details":{"reason":"max_output_tokens"},"output":expected});
        let reply = if streamed {
            Response::Sse(
                event(
                    json!({"type":"response.output_item.done","output_index":if with_search { 2 } else { 1 },"item":items[2]}),
                ) + &event(json!({"type":"response.incomplete","response":first})),
            )
        } else {
            Response::Json(first)
        };
        let server = Server::start_at("/v1/responses", vec![
                reply,
                Response::Json(json!({"status":"completed","output":[
                    {"type":"message","role":"assistant","content":[{"type":"output_text","text":"continued"}]}
                ]})),
            ]).await;
        let mut config = OpenAiResponsesConfig::new(server.endpoint.clone());
        config.options.format = ResponsesFormat::Xai;
        let provider = OpenAiResponsesProvider::new(
            reqwest::Client::builder().no_proxy().build().unwrap(),
            config,
        );
        let mut next = request();
        next.model = "grok-4.7".into();
        let output = if streamed {
            let mut visible = String::new();
            let output = provider
                .stream(next.clone(), &mut |part| {
                    match part {
                        StreamPart::TextDelta { delta } => visible.push_str(&delta),
                        StreamPart::ToolCallDone { .. } => {
                            panic!("unfinished call marked ready")
                        }
                        _ => {}
                    }
                    Ok(())
                })
                .await
                .unwrap();
            assert_eq!(visible, "found partial");
            output
        } else {
            provider.generate(next.clone()).await.unwrap()
        };
        assert_eq!(output.text, "found partial");
        assert_eq!(
            output.finish_reason.as_ref().unwrap().kind,
            FinishKind::Length
        );
        next.messages.push(output.replay_message());
        if with_call {
            assert_eq!(output.tool_calls.len(), 1);
            next.messages.push(ModelMessage {
                role: ModelRole::Tool,
                content: vec![MessagePart::ToolResult {
                    tool_call_id: "call_1".into(),
                    content: "Truncated call, retry.".into(),
                    is_error: true,
                    artifacts: vec![],
                }],
            });
        }
        next.messages
            .push(ModelMessage::text(ModelRole::User, "Continue"));
        assert_eq!(provider.generate(next).await.unwrap().text, "continued");
        let requests = server.requests.lock().unwrap();
        assert_eq!(requests[1].body["store"], false);
        let input = requests[1].body["input"].as_array().unwrap();
        assert_eq!(&input[1..1 + expected.len()], expected);
        let last = input.last().unwrap();
        assert_eq!(last["role"], "user");
        assert_eq!(last["content"][0]["text"], "Continue");
        if with_call {
            assert_eq!(input[1 + expected.len()]["call_id"], "call_1");
        }
    }
}

#[tokio::test]
async fn responses_incomplete_distinguishes_limits_from_errors() {
    for reason in ["max_output_tokens", "content_filter", "unknown_reason"] {
        let value =
            json!({"status":"incomplete","incomplete_details":{"reason":reason},"output":[]});
        let server = Server::start_at(
            "/responses",
            vec![
                Response::Json(value.clone()),
                Response::Sse(event(
                    json!({"type":"response.incomplete","response":value}),
                )),
            ],
        )
        .await;
        let provider = OpenAiResponsesProvider::new(
            reqwest::Client::builder().no_proxy().build().unwrap(),
            OpenAiResponsesConfig::new(server.endpoint.clone()),
        );
        for result in [
            provider.generate(request()).await,
            provider.stream(request(), &mut |_| Ok(())).await,
        ] {
            if reason == "max_output_tokens" {
                assert_eq!(
                    result.unwrap().finish_reason.unwrap().kind,
                    kivio_agent_sdk::model::FinishKind::Length
                );
            } else {
                let error = result.expect_err("non-length incomplete response must fail");
                assert_eq!(
                    error.kind,
                    if reason == "content_filter" {
                        ModelErrorKind::ContentModeration
                    } else {
                        ModelErrorKind::Other
                    }
                );
                assert!(error.message.contains(reason));
            }
        }
    }
}

#[test]
fn known_routes_select_limit_and_cache_fields_without_changing_unknown_gateways() {
    use kivio_agent_sdk::model::{
        openai::{self, CacheRetention, OpenAiChatOptions},
        responses::{self, OpenAiResponsesOptions},
    };
    for (model, supported) in [
        ("gpt-5-2025-08-07", false),
        ("gpt-5.5-2026-04-23", false),
        ("gpt-5.6", true),
        ("gpt-6.1-sol", true),
        ("claude-sonnet-4.6", false),
    ] {
        assert_eq!(
            openai::supports_explicit_prompt_cache(model),
            supported,
            "{model}"
        );
    }
    let mut request = request();
    request.model = "o3".into();
    request.options.max_tokens = 123;
    for (url, modern) in [
        ("https://api.openai.com/v1", true),
        ("https://gateway.example/v1", false),
    ] {
        let options = OpenAiChatOptions {
            endpoint: Some(url.parse().unwrap()),
            ..Default::default()
        };
        let body = openai::request_body(&request, false, &options);
        assert_eq!(
            body[if modern {
                "max_completion_tokens"
            } else {
                "max_tokens"
            }],
            123
        );
        assert!(body
            .get(if modern {
                "max_tokens"
            } else {
                "max_completion_tokens"
            })
            .is_none());
    }
    request.model = "anthropic/claude-sonnet-4.6".into();
    let options = OpenAiChatOptions {
        endpoint: Some("https://openrouter.ai/api/v1".parse().unwrap()),
        cache_retention: Some(CacheRetention::Long),
        prompt_cache_key: Some("conversation".into()),
        prompt_cache_retention: Some("24h".into()),
        ..Default::default()
    };
    let body = openai::request_body(&request, true, &options);
    assert_eq!(
        body["cache_control"],
        json!({"type":"ephemeral","ttl":"1h"})
    );
    assert!(body.get("prompt_cache_retention").is_none());
    let unknown = OpenAiChatOptions {
        endpoint: Some("https://gateway.example/v1".parse().unwrap()),
        ..options.clone()
    };
    let body = openai::request_body(&request, true, &unknown);
    assert!(body.get("cache_control").is_none());
    assert_eq!(body["prompt_cache_retention"], "24h");
    request.model = "gpt-5.6".into();
    for (retention, expected) in [
        (CacheRetention::None, json!({"mode":"explicit"})),
        (CacheRetention::Short, json!({"ttl":"30m"})),
        (CacheRetention::Long, json!({"ttl":"12h"})),
    ] {
        let options = OpenAiResponsesOptions {
            endpoint: Some("https://api.openai.com/v1".parse().unwrap()),
            cache_retention: Some(retention),
            prompt_cache_key: Some("conversation".into()),
            prompt_cache_retention: Some("24h".into()),
            ..Default::default()
        };
        let body = responses::request_body(&request, true, &options);
        assert_eq!(body["prompt_cache_options"], expected);
        let chat = openai::request_body(
            &request,
            true,
            &OpenAiChatOptions {
                endpoint: options.endpoint.clone(),
                cache_retention: Some(retention),
                ..Default::default()
            },
        );
        assert_eq!(
            chat["prompt_cache_options"],
            if retention == CacheRetention::None {
                json!({"mode":"explicit"})
            } else {
                json!({"ttl":"30m"})
            }
        );
        assert!(body.get("prompt_cache_retention").is_none());
    }
    request.options.provider_options = json!({"max_completion_tokens":456});
    request.model = "o3".into();
    let body = openai::request_body(
        &request,
        false,
        &OpenAiChatOptions {
            endpoint: Some("https://api.openai.com/v1".parse().unwrap()),
            ..Default::default()
        },
    );
    assert_eq!(body["max_completion_tokens"], 456);
}

#[tokio::test]
async fn responses_reasoning_replays_only_to_its_source() {
    use kivio_agent_sdk::model::{
        model_messages_from_openai_messages, openai_messages_from_model_messages,
        responses::ResponsesFormat, MessagePart,
    };
    let reasoning = json!({
        "type":"reasoning", "id":"rs_1", "summary":[], "encrypted_content":"opaque"
    });
    let call = json!({
        "type":"function_call", "id":"fc_1", "call_id":"call_1", "name":"echo", "arguments":"{}"
    });
    let first = json!({"status":"completed","output":[reasoning, call]});
    let final_response = || {
        Response::Json(json!({"status":"completed","output":[
            {"type":"message","role":"assistant","content":[{"type":"output_text","text":"done"}]}
        ]}))
    };
    for (format, model, streamed, should_replay) in [
        (ResponsesFormat::Xai, "grok-4.7", true, true),
        (ResponsesFormat::OpenAi, "gpt-5.6", false, true),
        (ResponsesFormat::Xai, "grok-4.3", true, false),
    ] {
        let server = Server::start_at(
            "/v1/responses",
            vec![
                if streamed {
                    Response::Sse(
                        [
                            json!({"type":"response.output_item.added","item":call}),
                            json!({"type":"response.output_item.done","item":call}),
                            json!({"type":"response.completed","response":first}),
                        ]
                        .into_iter()
                        .map(event)
                        .collect(),
                    )
                } else {
                    Response::Json(first.clone())
                },
                final_response(),
                final_response(),
                final_response(),
                final_response(),
            ],
        )
        .await;
        let other = Server::start_at("/v1/responses", vec![final_response()]).await;
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let provider = |server: &Server, format, provider_id: &str| {
            let mut config = OpenAiResponsesConfig::new(server.endpoint.clone());
            config.options.format = format;
            config.options.provider_id = Some(provider_id.into());
            OpenAiResponsesProvider::new(client.clone(), config)
        };
        let mut next = request();
        next.model = model.into();
        let original = provider(&server, format, "original");
        let output = if streamed {
            original.stream(next.clone(), &mut |_| Ok(())).await
        } else {
            original.generate(next.clone()).await
        }
        .unwrap();
        let history = openai_messages_from_model_messages(&[output.replay_message()]);
        next.messages
            .extend(model_messages_from_openai_messages(history));
        next.messages.push(ModelMessage {
            role: ModelRole::Tool,
            content: vec![MessagePart::ToolResult {
                tool_call_id: "call_1".into(),
                content: "ok".into(),
                is_error: false,
                artifacts: vec![],
            }],
        });
        assert_eq!(original.generate(next.clone()).await.unwrap().text, "done");
        provider(&server, format, "other")
            .generate(next.clone())
            .await
            .unwrap();
        let mut switched_model = next.clone();
        switched_model.model = "another-model".into();
        original.generate(switched_model).await.unwrap();
        let switched_format = match format {
            ResponsesFormat::OpenAi => ResponsesFormat::Xai,
            ResponsesFormat::Xai => ResponsesFormat::OpenAi,
        };
        provider(&server, switched_format, "original")
            .generate(next.clone())
            .await
            .unwrap();
        provider(&other, format, "original")
            .generate(next)
            .await
            .unwrap();
        let requests = server.requests.lock().unwrap();
        let replay = requests[1].body["input"].as_array().unwrap();
        let reasoning_items: Vec<_> = replay
            .iter()
            .filter(|item| item["type"] == "reasoning")
            .collect();
        if should_replay {
            assert_eq!(reasoning_items, vec![&reasoning], "{model}");
            let index = replay.iter().position(|item| item == &reasoning).unwrap();
            assert_eq!(replay[index + 1]["type"], "function_call");
            assert_eq!(replay[index + 2]["type"], "function_call_output");
        } else {
            assert!(reasoning_items.is_empty(), "{model}");
        }
        let other_requests = other.requests.lock().unwrap();
        for request in requests[2..].iter().chain(other_requests.iter()) {
            let input = request.body["input"].as_array().unwrap();
            assert!(
                input.iter().all(|item| item["type"] != "reasoning"),
                "{model}"
            );
            assert!(
                input
                    .iter()
                    .any(|item| item["type"] == "function_call_output"),
                "{model}"
            );
        }
    }
}

#[tokio::test]
async fn deepseek_responses_replays_its_plaintext_reasoning() {
    use kivio_agent_sdk::model::{
        model_messages_from_openai_messages, openai_messages_from_model_messages,
        responses::{self, OpenAiResponsesOptions},
        MessagePart,
    };
    let reasoning = json!({
        "type":"reasoning", "id":"rs_ds",
        "content":[{"type":"reasoning_text","text":"Look for the result."}],
        "summary":[]
    });
    let message = json!({
        "type":"message", "id":"msg_ds", "role":"assistant",
        "content":[{"type":"output_text","text":"Here it is."}]
    });
    let first = json!({"status":"completed","output":[reasoning, message]});
    let sse = [
        json!({"type":"response.reasoning_text.delta","item_id":"rs_ds","delta":"Look for the result."}),
        json!({"type":"response.output_item.done","item":reasoning}),
        json!({"type":"response.output_text.delta","item_id":"msg_ds","delta":"Here it is."}),
        json!({"type":"response.completed","response":first}),
    ].into_iter().map(event).collect::<String>();
    let endpoint = "https://api.deepseek.com/responses".parse().unwrap();
    let options = OpenAiResponsesOptions {
        provider_id: Some("deepseek".into()),
        endpoint: Some(endpoint),
        prompt_cache_key: Some("conversation".into()),
        prompt_cache_retention: Some("24h".into()),
        ..Default::default()
    };
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    for streamed in [false, true] {
        // The transport fixture records HTTP payloads on loopback. The codec
        // receives the official logical endpoint, as in the desktop transport.
        let server = Server::start_at(
            "/responses",
            vec![
                if streamed {
                    Response::Sse(sse.clone())
                } else {
                    Response::Json(first.clone())
                },
                Response::Json(first.clone()),
                Response::Json(first.clone()),
                Response::Json(first.clone()),
            ],
        )
        .await;
        let post = |request: &GenerateRequest, stream, options: &OpenAiResponsesOptions| {
            client
                .post(server.endpoint.clone())
                .json(&responses::request_body(request, stream, options))
                .send()
        };
        let mut request = request();
        request.model = "deepseek-flash".into();
        request.options.thinking_enabled = true;
        request.options.thinking_level = Some("low".into());
        let raw = post(&request, streamed, &options)
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        let mut output = responses::decode_responses_body_at_endpoint(
            &raw,
            "DeepSeek",
            &request.model,
            options.endpoint.as_ref(),
        )
        .unwrap();
        responses::bind_output_provenance(
            &mut output,
            options.format,
            options.provider_id.as_deref(),
            options.endpoint.as_ref(),
        );
        let history = openai_messages_from_model_messages(&[output.replay_message()]);
        let mut restored = model_messages_from_openai_messages(history);
        let image = |data: &str| MessagePart::Image {
            mime_type: "image/png".into(),
            data: data.into(),
            path: None,
            detail: None,
        };
        restored[0].content.push(image("YXNzaXN0YW50"));
        request.messages.extend(restored);
        request.messages.push(ModelMessage {
            role: ModelRole::User,
            content: vec![image("dXNlcg==")],
        });
        assert!(!kivio_agent_sdk::model::openai::request_body(
            &request,
            false,
            &Default::default()
        )
        .to_string()
        .contains("Look for the result."));
        post(&request, false, &options)
            .await
            .unwrap()
            .error_for_status()
            .unwrap();
        for target in [
            "https://api.openai.com/v1/responses",
            "https://gateway.example/responses",
        ] {
            post(
                &request,
                false,
                &OpenAiResponsesOptions {
                    endpoint: Some(target.parse().unwrap()),
                    ..options.clone()
                },
            )
            .await
            .unwrap()
            .error_for_status()
            .unwrap();
        }
        let recorded = server.requests.lock().unwrap();
        let input = recorded[1].body["input"].as_array().unwrap();
        let reasoning_items: Vec<_> = input
            .iter()
            .filter(|item| item["type"] == "reasoning")
            .collect();
        assert_eq!(reasoning_items, vec![&reasoning]);
        assert_eq!(output.reasoning.as_deref(), Some("Look for the result."));
        assert!(input
            .iter()
            .any(|item| item["role"] == "user" && item["content"][0]["type"] == "input_image"));
        assert!(input.iter().all(|item| item["role"] != "assistant"
            || item["content"]
                .as_array()
                .unwrap()
                .iter()
                .all(|part| part["type"] != "input_image")));
        for field in ["include", "prompt_cache_key", "prompt_cache_retention"] {
            assert!(recorded[0].body.get(field).is_none(), "{field}");
        }
        assert_eq!(recorded[0].body["reasoning"], json!({"effort":"low"}));
        for request in &recorded[2..] {
            assert!(!request.body.to_string().contains("Look for the result."));
        }
    }
}

#[tokio::test]
async fn reasoning_details_survive_stream_history_and_scoped_replay() {
    use kivio_agent_sdk::model::{
        model_messages_from_openai_messages,
        openai::{OpenAiChatConfig, OpenAiChatProvider},
        openai_messages_from_model_messages,
    };
    let details = json!([
        {"type":"reasoning.text","index":0,"id":"r0","text":"Think twice","signature":"signed","format":"anthropic-claude-v1"},
        {"type":"reasoning.encrypted","index":1,"id":"r1","data":"opaque"}
    ]);
    let tool = json!({"id":"call_1","type":"function","function":{"name":"echo","arguments":"{}"}});
    let response = json!({"choices":[{"message":{"role":"assistant","content":null,"reasoning_details":details,"tool_calls":[tool]},"finish_reason":"tool_calls"}]});
    let wire = [
        json!({"choices":[{"delta":{"reasoning_details":[{"type":"reasoning.text","index":0,"id":"r0","text":"Think "}]}}]}),
        json!({"choices":[{"delta":{"reasoning_details":[{"type":"reasoning.text","index":0,"text":"twice","signature":"signed","format":"anthropic-claude-v1"},details[1]]}}]}),
        json!({"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call_1","type":"function","function":{"name":"echo","arguments":"{}"}}]},"finish_reason":"tool_calls"}]})
    ].into_iter().map(event).collect::<String>();
    for stream in [false, true] {
        let server = Server::start(vec![if stream {
            Response::Sse(wire.clone())
        } else {
            Response::Json(response.clone())
        }])
        .await;
        let mut config = OpenAiChatConfig::new(server.endpoint.clone());
        config.options.provider_id = Some("original".into());
        let provider = OpenAiChatProvider::new(
            reqwest::Client::builder().no_proxy().build().unwrap(),
            config,
        );
        let output = if stream {
            provider.stream(request(), &mut |_| Ok(())).await
        } else {
            provider.generate(request()).await
        }
        .unwrap();
        assert_eq!(output.reasoning.as_deref(), Some("Think twice"));
        let history = openai_messages_from_model_messages(&[output.replay_message()]);
        let restored = model_messages_from_openai_messages(history);
        for (provider_id, model, expected) in [
            ("original", "test-model", true),
            ("other", "test-model", false),
            ("original", "other-model", false),
        ] {
            let server = Server::start(vec![Response::Json(json!({"choices":[{"message":{"role":"assistant","content":"done"},"finish_reason":"stop"}]}))]).await;
            let mut config = OpenAiChatConfig::new(server.endpoint.clone());
            config.options.provider_id = Some(provider_id.into());
            let provider = OpenAiChatProvider::new(
                reqwest::Client::builder().no_proxy().build().unwrap(),
                config,
            );
            let mut next = request();
            next.model = model.into();
            next.messages.extend(restored.clone());
            next.messages.push(ModelMessage {
                role: ModelRole::Tool,
                content: vec![kivio_agent_sdk::model::MessagePart::ToolResult {
                    tool_call_id: "call_1".into(),
                    content: "ok".into(),
                    is_error: false,
                    artifacts: vec![],
                }],
            });
            provider.generate(next).await.unwrap();
            let requests = server.requests.lock().unwrap();
            let assistant = requests[0].body["messages"]
                .as_array()
                .unwrap()
                .iter()
                .find(|m| m["role"] == "assistant")
                .unwrap();
            if expected {
                assert_eq!(assistant["reasoning_details"], details);
            } else {
                assert!(assistant.get("reasoning_details").is_none());
            }
        }
    }
}

#[tokio::test]
async fn cache_write_ttl_survives_partial_usage_frames() {
    use kivio_agent_sdk::model::{
        anthropic::{AnthropicMessagesConfig, AnthropicMessagesProvider},
        openai::{OpenAiChatConfig, OpenAiChatProvider},
    };
    let wire = [
        json!({"choices":[{"delta":{"content":"ok"}}],"usage":{"prompt_tokens":100,"prompt_tokens_details":{"cached_tokens":60,"cache_write_tokens":30,"cache_write_tokens_details":{"ttl_30m_tokens":20,"ttl_12h_tokens":10}}}}),
        json!({"choices":[{"delta":{},"finish_reason":"stop"}],"usage":{"completion_tokens":5}}),
    ].into_iter().map(event).collect::<String>();
    let server = Server::start(vec![Response::Sse(wire)]).await;
    let provider = OpenAiChatProvider::new(
        reqwest::Client::builder().no_proxy().build().unwrap(),
        OpenAiChatConfig::new(server.endpoint.clone()),
    );
    let usage = provider
        .stream(request(), &mut |_| Ok(()))
        .await
        .unwrap()
        .usage
        .unwrap();
    assert_eq!(usage.cache_creation_input_tokens, Some(30));
    assert_eq!(usage.cache_creation_input_tokens_long, Some(10));
    let wire = [
        json!({"type":"message_start","message":{"role":"assistant","content":[],"usage":{"input_tokens":10,"cache_read_input_tokens":60,"cache_creation_input_tokens":30,"cache_creation":{"ephemeral_5m_input_tokens":20,"ephemeral_1h_input_tokens":10}}}}),
        json!({"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":5}}),
        json!({"type":"message_stop"}),
    ].into_iter().map(event).collect::<String>();
    let server = Server::start(vec![Response::Sse(wire)]).await;
    let provider = AnthropicMessagesProvider::new(
        reqwest::Client::builder().no_proxy().build().unwrap(),
        AnthropicMessagesConfig::new(server.endpoint.clone()),
    );
    let usage = provider
        .stream(request(), &mut |_| Ok(()))
        .await
        .unwrap()
        .usage
        .unwrap();
    assert_eq!(usage.cache_creation_input_tokens, Some(30));
    assert_eq!(usage.cache_creation_input_tokens_long, Some(10));
}

#[tokio::test]
async fn responses_failed_and_cancelled_never_emit_success() {
    for (status, kind) in [
        ("failed", ModelErrorKind::Other),
        ("cancelled", ModelErrorKind::Cancelled),
    ] {
        let response = json!({"status":status,"output":[]});
        let server = Server::start(vec![
            Response::Json(response.clone()),
            Response::Sse(event(
                json!({"type":format!("response.{status}"),"response":response}),
            )),
        ])
        .await;
        let provider = OpenAiResponsesProvider::new(
            reqwest::Client::builder().no_proxy().build().unwrap(),
            OpenAiResponsesConfig::new(server.endpoint.clone()),
        );
        let mut events = vec![];
        for result in [
            provider.generate(request()).await,
            provider
                .stream(request(), &mut |part| {
                    events.push(part);
                    Ok(())
                })
                .await,
        ] {
            assert_eq!(result.unwrap_err().kind, kind);
        }
        assert!(!events
            .iter()
            .any(|part| matches!(part, StreamPart::Finish { .. })));
    }
}

#[tokio::test]
async fn chat_replays_gemini_tool_extra_content_and_reasoning_fields_only_to_source() {
    use kivio_agent_sdk::model::{
        model_messages_from_openai_messages,
        openai::{OpenAiChatConfig, OpenAiChatProvider},
        openai_messages_from_model_messages,
    };

    let expected_details = json!([
        {"type":"reasoning.text","index":0,"id":"r0","text":"Inspecting files","signature":"sig-detail"},
        {"type":"reasoning.text","index":1,"text":"","signature":"sig-only"}
    ]);
    let buffered = json!({"choices":[{
        "message":{
            "role":"assistant",
            "content":null,
            "reasoning_details":expected_details,
            "tool_calls":[
                {
                    "id":"call_1",
                    "type":"function",
                    "function":{"name":"read","arguments":"{\"path\":\"Shell.tsx\"}"},
                    "extra_content":{"google":{"thought_signature":"sig-google-1"}}
                },
                {
                    "id":"call_2",
                    "type":"function",
                    "function":{"name":"read","arguments":"{\"path\":\"main.tsx\"}"},
                    "thought_signature":"sig-direct-2"
                }
            ]
        },
        "finish_reason":"tool_calls"
    }]});
    let streamed = [
        // First delta carries an empty signature placeholder; later delta supplies the real signature.
        json!({"choices":[{"delta":{"reasoning_details":[{"type":"reasoning.text","index":0,"id":"r0","text":"Inspecting ","signature":""}]}}]}),
        json!({"choices":[{"delta":{"reasoning_details":[
            {"type":"reasoning.text","index":0,"text":"files","signature":"sig-detail"},
            {"type":"reasoning.text","index":1,"signature":"sig-only"}
        ]}}]}),
        json!({"choices":[{"delta":{"tool_calls":[
            {"index":0,"id":"call_1","type":"function","function":{"name":"read","arguments":"{\"path\":"},"extra_content":{"google":{"thought_signature":"sig-google-1"}}},
            {"index":1,"id":"call_2","type":"function","function":{"name":"read","arguments":"{\"path\":\"main.tsx\"}"},"thought_signature":"sig-direct-2"}
        ]}}]}),
        // Empty continuation metadata must not clobber the captured signature.
        json!({"choices":[{"delta":{"tool_calls":[
            {"index":0,"function":{"arguments":"\"Shell.tsx\"}"},"extra_content":{"google":{"thought_signature":""}}}
        ]},"finish_reason":"tool_calls"}]})
    ]
    .into_iter()
    .map(event)
    .collect::<String>()
        + "data: [DONE]\n\n";

    for is_stream in [false, true] {
        let server = Server::start(vec![if is_stream {
            Response::Sse(streamed.clone())
        } else {
            Response::Json(buffered.clone())
        }])
        .await;
        let mut config = OpenAiChatConfig::new(server.endpoint.clone());
        config.options.provider_id = Some("gemini-proxy".into());
        let provider = OpenAiChatProvider::new(
            reqwest::Client::builder().no_proxy().build().unwrap(),
            config,
        );
        let mut req = request();
        req.model = "gemini-4-neon".into();
        let output = if is_stream {
            provider.stream(req.clone(), &mut |_| Ok(())).await
        } else {
            provider.generate(req.clone()).await
        }
        .unwrap();
        assert_eq!(output.reasoning.as_deref(), Some("Inspecting files"));
        let stored = openai_messages_from_model_messages(&[output.replay_message()]);
        let restored = model_messages_from_openai_messages(stored);

        for (provider_id, model, same_origin) in [
            ("gemini-proxy", "gemini-4-neon", true),
            ("other-proxy", "gemini-4-neon", false),
            ("gemini-proxy", "other-model", false),
        ] {
            let server = Server::start(vec![Response::Json(json!({
                "choices":[{"message":{"role":"assistant","content":"done"},"finish_reason":"stop"}]
            }))])
            .await;
            let mut config = OpenAiChatConfig::new(server.endpoint.clone());
            config.options.provider_id = Some(provider_id.into());
            let provider = OpenAiChatProvider::new(
                reqwest::Client::builder().no_proxy().build().unwrap(),
                config,
            );
            let mut next = request();
            next.model = model.into();
            next.messages.extend(restored.clone());
            for id in ["call_1", "call_2"] {
                next.messages.push(ModelMessage {
                    role: ModelRole::Tool,
                    content: vec![kivio_agent_sdk::model::MessagePart::ToolResult {
                        tool_call_id: id.into(),
                        content: "ok".into(),
                        is_error: false,
                        artifacts: vec![],
                    }],
                });
            }
            provider.generate(next).await.unwrap();
            let requests = server.requests.lock().unwrap();
            let assistant = requests[0].body["messages"]
                .as_array()
                .unwrap()
                .iter()
                .find(|m| m["role"] == "assistant")
                .unwrap();
            if same_origin {
                assert_eq!(assistant["reasoning_details"], expected_details);
                assert!(
                    assistant.get("reasoning_content").is_none(),
                    "structured reasoning_details must not duplicate unsigned reasoning_content"
                );
                assert_eq!(
                    assistant["tool_calls"][0]["extra_content"]["google"]["thought_signature"],
                    "sig-google-1"
                );
                assert_eq!(
                    assistant["tool_calls"][1]["thought_signature"],
                    "sig-direct-2"
                );
            } else {
                let raw = serde_json::to_string(assistant).unwrap();
                assert!(!raw.contains("sig-detail"));
                assert!(!raw.contains("sig-only"));
                assert!(!raw.contains("sig-google-1"));
                assert!(!raw.contains("sig-direct-2"));
                assert_eq!(assistant["reasoning_content"], "Inspecting files");
            }
        }
    }

    // Plain `reasoning` + `reasoning_opaque` + message-level `extra_content` also preserve wire field names.
    let opaque_wire = [
        json!({"choices":[{"delta":{"reasoning":"Step 1","reasoning_opaque":"opaque-tok"}}]}),
        json!({"choices":[{"delta":{"content":"Ready","extra_content":{"google":{"thought_signature":"sig-msg"}}},"finish_reason":"stop"}]})
    ]
    .into_iter()
    .map(event)
    .collect::<String>()
        + "data: [DONE]\n\n";
    let server = Server::start(vec![
        Response::Sse(opaque_wire),
        Response::Json(json!({"choices":[{"message":{"role":"assistant","content":"ok"},"finish_reason":"stop"}]})),
    ])
    .await;
    let mut config = OpenAiChatConfig::new(server.endpoint.clone());
    config.options.provider_id = Some("gemini-proxy".into());
    let provider = OpenAiChatProvider::new(
        reqwest::Client::builder().no_proxy().build().unwrap(),
        config,
    );
    let mut first_req = request();
    first_req.model = "gemini-4-neon".into();
    let first_out = provider
        .stream(first_req.clone(), &mut |_| Ok(()))
        .await
        .unwrap();
    first_req.messages.push(first_out.replay_message());
    first_req
        .messages
        .push(ModelMessage::text(ModelRole::User, "next"));
    provider.generate(first_req).await.unwrap();
    let requests = server.requests.lock().unwrap();
    let assistant = requests[1].body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["role"] == "assistant")
        .unwrap();
    assert_eq!(assistant["reasoning"], "Step 1");
    assert!(assistant.get("reasoning_content").is_none());
    assert_eq!(assistant["reasoning_opaque"], "opaque-tok");
    assert_eq!(
        assistant["extra_content"]["google"]["thought_signature"],
        "sig-msg"
    );
}

#[tokio::test]
async fn chat_split_terminal_frames_and_malformed_stops_match_gateway_streams() {
    // 1. Proxy splits a terminal Gemini frame into an empty signature chunk with finish_reason="stop"
    // followed by the visible payload chunk with finish_reason="stop" and usage.
    let split_wire = [
        json!({"choices":[{"delta":{"role":"assistant","content":""},"finish_reason":"stop"}]}),
        json!({"choices":[{"delta":{"content":"Shell and main analyzed"},"finish_reason":"stop"}],"usage":{"prompt_tokens":13517,"completion_tokens":155}}),
    ]
    .into_iter()
    .map(event)
    .collect::<String>()
        + "data: [DONE]\n\n";
    let server = Server::start(vec![Response::Sse(split_wire)]).await;
    let provider = server.provider();
    let output = provider.stream(request(), &mut |_| Ok(())).await.unwrap();
    assert_eq!(output.text, "Shell and main analyzed");
    assert_eq!(output.usage.unwrap().output_tokens, Some(155));

    // 2. Empty stop carrying native_finish_reason="MALFORMED_RESPONSE" is flagged as a retryable stream error.
    let malformed_json = json!({
        "choices":[{"message":{"role":"assistant","content":""},"finish_reason":"stop","native_finish_reason":"MALFORMED_RESPONSE"}],
        "usage":{"prompt_tokens":100,"completion_tokens":42}
    });
    let malformed_sse = event(json!({
        "choices":[{"delta":{"reasoning_content":"partial thought"},"finish_reason":"stop","native_finish_reason":"MALFORMED_RESPONSE"}]
    })) + "data: [DONE]\n\n";
    let server = Server::start(vec![
        Response::Json(malformed_json),
        Response::Sse(malformed_sse),
    ])
    .await;
    let provider = server.provider();
    for res in [
        provider.generate(request()).await,
        provider.stream(request(), &mut |_| Ok(())).await,
    ] {
        let err = res.expect_err("empty malformed stop must fail for retry");
        assert!(err.is_retryable_stream_error(), "{err}");
        assert!(err.message.contains("MALFORMED_RESPONSE"), "{err}");
    }

    // 3. Native Gemini MALFORMED_RESPONSE is also retryable.
    let gemini_malformed =
        json!({"candidates":[{"content":{"parts":[]},"finishReason":"MALFORMED_RESPONSE"}]});
    let server = Server::start_paths(
        "/gemini",
        vec!["/gemini/models/test-model:streamGenerateContent?alt=sse".into()],
        vec![Response::Sse(event(gemini_malformed))],
    )
    .await;
    let gemini = GeminiProvider::new(
        reqwest::Client::builder().no_proxy().build().unwrap(),
        GeminiConfig::new(server.endpoint.clone()),
    );
    let err = gemini
        .stream(request(), &mut |_| Ok(()))
        .await
        .expect_err("native Gemini MALFORMED_RESPONSE must fail");
    assert!(err.is_retryable_stream_error(), "{err}");
}
