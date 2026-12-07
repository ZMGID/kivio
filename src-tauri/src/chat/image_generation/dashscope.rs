use super::{
    aspect_ratio_value, fetch_image_url, normalize_model_name, parse_image_data_url,
    post_images_json, AppState, GeneratedImage, ImageGenerationRequest, ModelProvider,
};
use kivio_agent_sdk::model::sse::SseDecoder;
use regex::Regex;
use reqwest::Url;
use serde_json::{json, Value};
use std::sync::LazyLock;

pub(super) fn is_host(base_url: &str) -> bool {
    Url::parse(base_url.trim()).is_ok_and(|url| {
        url.host_str().is_some_and(|host| {
            matches!(
                host,
                "dashscope.aliyuncs.com"
                    | "dashscope-intl.aliyuncs.com"
                    | "dashscope-us.aliyuncs.com"
            ) || host.ends_with(".maas.aliyuncs.com")
        })
    })
}

pub(super) fn is_image_model(name: &str) -> bool {
    static WAN: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^wan[0-9]+\.[0-9]+-image(?:-|$)").unwrap());
    name == "qwen-image"
        || name.starts_with("qwen-image-")
        || name.starts_with("z-image-")
        || WAN.is_match(name)
}

pub(super) fn max_output_images(name: &str) -> u64 {
    if name.starts_with("qwen-image-2.") || name.starts_with("qwen-image-3.") {
        6
    } else if name.starts_with("wan") || name.starts_with("qwen-image-edit-plus") {
        4
    } else {
        1
    }
}

// DashScope tiers specify approximate total pixels, including for portrait and wide images.
fn pixel_size(request: &ImageGenerationRequest) -> Option<String> {
    let edge = match request.size.as_str() {
        "auto" if request.aspect_ratio == "auto" => return None,
        "auto" | "1K" => 1024.0,
        "512" => 512.0,
        "2K" => 2048.0,
        "4K" => 4096.0,
        pixels => return Some(pixels.replace('x', "*")),
    };
    let ratio = aspect_ratio_value(&request.aspect_ratio).sqrt();
    // Stay inside the tier's pixel budget. At the minimum tier round up instead.
    let align = |pixels: f64| {
        let units = pixels / 16.0;
        (if edge == 512.0 {
            units.ceil()
        } else {
            units.floor()
        }) as u32
            * 16
    };
    let width = align(edge * ratio);
    let height = align(edge / ratio);
    Some(format!(
        "{}*{}",
        width.min(height * 8),
        height.min(width * 8)
    ))
}

fn request_body(name: &str, request: &ImageGenerationRequest) -> Result<Value, String> {
    let count = request.input_images.len();
    if count != 0
        && (name.starts_with("z-image-")
            || matches!(name, "qwen-image" | "qwen-image-plus" | "qwen-image-max"))
    {
        return Err(format!("{name} accepts text prompts only"));
    }
    if name.starts_with("qwen-image-3.0") && count > 3 {
        return Err(format!(
            "{name} accepts at most 3 reference images (got {count})"
        ));
    }
    let mut content: Vec<_> = request
        .input_images
        .iter()
        .map(|image| json!({"image": image.data_url()}))
        .collect();
    content.push(json!({"text": request.prompt}));
    let mut parameters = json!({});
    if !name.starts_with("z-image-") {
        parameters["watermark"] = json!(false);
    }
    if name == "wan2.6-image" && count == 0 {
        parameters["stream"] = json!(true);
        parameters["enable_interleave"] = json!(true);
        parameters["max_images"] = json!(request.n);
    } else if !name.starts_with("z-image-") {
        parameters["n"] = json!(request.n);
    }
    if !name.starts_with("wan2.7-") {
        parameters["prompt_extend"] = json!(false);
    }
    if matches!(
        name,
        "qwen-image-3.0" | "qwen-image-3.0-pro" | "qwen-image-2.1-pro" | "qwen-image-2.1-turbo"
    ) {
        parameters["response_format"] = json!("b64_json");
    }
    if let Some(size) = pixel_size(request) {
        parameters["size"] = json!(size);
    }
    Ok(
        json!({"model": name, "input": {"messages": [{"role":"user", "content":content}]}, "parameters": parameters}),
    )
}

pub(super) async fn generate(
    state: &AppState,
    provider: &ModelProvider,
    model: &str,
    request: &ImageGenerationRequest,
    retry_attempts: usize,
    operation: &str,
) -> Result<Vec<GeneratedImage>, String> {
    let url = Url::parse(provider.base_url.trim())
        .and_then(|base| base.join("/api/v1/services/aigc/multimodal-generation/generation"))
        .map_err(|err| format!("Invalid DashScope endpoint: {err}"))?;
    let body = request_body(&normalize_model_name(model), request)?;
    let streaming = body.pointer("/parameters/stream").and_then(Value::as_bool) == Some(true);
    let mut response = post_images_json(
        state,
        provider,
        url.as_str(),
        &body,
        streaming.then_some(("X-DashScope-Sse", "enable")),
        retry_attempts,
        operation,
    )
    .await
    .map_err(|err| crate::chat::recovery_policy::extract_error_detail(&err).unwrap_or(err))?;
    let mut images = Vec::new();
    if streaming {
        let mut decoder = SseDecoder::default();
        while let Some(chunk) = response.chunk().await.map_err(|e| e.to_string())? {
            for event in decoder.push(&chunk).map_err(|e| e.message)? {
                let value: Value = serde_json::from_str(&event)
                    .map_err(|e| format!("Invalid DashScope image event: {e}"))?;
                read_images(state, provider, &value, &mut images).await?;
                if value
                    .pointer("/output/choices/0/finish_reason")
                    .and_then(Value::as_str)
                    == Some("stop")
                {
                    return Ok(images);
                }
            }
        }
        return Err("DashScope image stream ended before completion".into());
    }

    let value: Value = response
        .json()
        .await
        .map_err(|err| format!("Invalid DashScope image response: {err}"))?;
    read_images(state, provider, &value, &mut images).await?;
    Ok(images)
}

async fn read_images(
    state: &AppState,
    provider: &ModelProvider,
    value: &Value,
    images: &mut Vec<GeneratedImage>,
) -> Result<(), String> {
    if let Some(message) = value["message"]
        .as_str()
        .filter(|message| !message.trim().is_empty())
    {
        return Err(format!("DashScope image generation failed: {message}"));
    }
    let choices = value
        .pointer("/output/choices")
        .and_then(Value::as_array)
        .ok_or("DashScope image response missing output.choices")?;
    for choice in choices {
        let Some(parts) = choice.pointer("/message/content").and_then(Value::as_array) else {
            continue;
        };
        for part in parts {
            let Some(image) = part["image"].as_str() else {
                continue;
            };
            let (mime_type, base64) = if image.starts_with("data:") {
                parse_image_data_url(image)?
            } else {
                fetch_image_url(state, provider, image).await?
            };
            images.push(GeneratedImage {
                mime_type,
                base64,
                revised_prompt: None,
            });
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::{
        generate_image_with_provider,
        tests::{images_provider, sample_input_image},
    };
    use super::*;
    #[tokio::test]
    async fn dashscope_native_generation_returns_inline_and_downloaded_artifacts() {
        use axum::response::IntoResponse;
        use base64::{engine::general_purpose::STANDARD, Engine as _};
        const PNG: &str = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAIAAACQd1PeAAAADElEQVR4nGP4z8AAAAMBAQDJ/pLvAAAAAElFTkSuQmCC";
        const WEBP: &str = "UklGRjwAAABXRUJQVlA4IDAAAADQAQCdASoBAAEAAUAmJaACdLoB+AADsAD+8ut//NgVzXPv9//S4P0uD9Lg/9KQAAA=";
        use axum::{
            http::HeaderMap,
            routing::{get, post},
            Json, Router,
        };

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let app = Router::new()
            .route(
                "/api/v1/services/aigc/multimodal-generation/generation",
                post(
                    move |headers: HeaderMap, Json(body): Json<Value>| async move {
                        assert_eq!(headers["authorization"], "Bearer k");
                        assert!(!headers.contains_key("x-dashscope-async"));
                        if body["model"] == "wan2.6-image" {
                            assert_eq!(headers["x-dashscope-sse"], "enable");
                            assert_eq!(body["parameters"]["enable_interleave"], true);
                            assert_eq!(body["parameters"]["stream"], true);
                            assert_eq!(body["parameters"]["max_images"], 2);
                            let image = json!({"output":{"choices":[{"message":{"content":[{"image": PNG}]},"finish_reason":"null"}]}});
                            let stop = json!({"output":{"choices":[{"message":{"content":[]},"finish_reason":"stop"}]}});
                            return ([("content-type","text/event-stream")], format!("data: {image}\n\ndata: {stop}\n\n")).into_response();
                        }
                        if body["model"] == "z-image-turbo" {
                            assert!(body["parameters"].get("response_format").is_none());
                            assert!(body["parameters"].get("size").is_none());
                            let error = Json(json!({"code":"InvalidParameter","message":"rejected prompt","request_id":"id"}));
                            return (axum::http::StatusCode::BAD_REQUEST, error).into_response();
                        }
                        assert_eq!(
                            body,
                            json!({
                                "model": "qwen-image-3.0",
                                "input": {"messages": [{"role": "user", "content": [
                                    {"image": "data:image/png;base64,aGVsbG8="}, {"text": "edit"}
                                ]}]},
                                "parameters": {"size": "1024*1024", "n": 6, "prompt_extend": false,
                                               "watermark": false, "response_format": "b64_json"}
                            })
                        );
                        Json(json!({"output": {"choices": [{"message": {"content": [
                            {"image": PNG},
                            {"image": format!("http://{address}/result")}
                        ]}}]}})).into_response()
                    },
                ),
            )
            .route(
                "/result",
                get(|headers: HeaderMap| async move {
                    assert!(!headers.contains_key("authorization"));
                    ([("content-type", "image/webp")], STANDARD.decode(WEBP).unwrap())
                }),
            );
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let mut state = crate::state::test_app_state();
        let host = "dashscope.aliyuncs.com";
        state.http = reqwest::Client::builder()
            .no_proxy()
            .resolve(host, address)
            .build()
            .unwrap()
            .into();
        let mut provider = images_provider(&format!(
            "http://{host}:{}/compatible-mode/v1/",
            address.port()
        ));
        provider.api_format = "openai_responses".into();
        let result = generate_image_with_provider(
            &state,
            &provider,
            "qwen-image-3.0",
            &json!({"prompt":"edit","n":7,"size":"1024x1024"}),
            &[sample_input_image()],
            1,
            "image test",
        )
        .await
        .unwrap();
        assert_eq!(result.artifacts.len(), 2);
        assert_eq!(result.artifacts[0].data_url, PNG);
        assert_eq!(
            result.artifacts[1].data_url,
            format!("data:image/webp;base64,{WEBP}")
        );
        let result = generate_image_with_provider(
            &state,
            &provider,
            "wan2.6-image",
            &json!({"prompt":"draw","n":2}),
            &[],
            1,
            "image test",
        )
        .await
        .unwrap();
        assert_eq!(result.artifacts[0].data_url, PNG);
        let error = generate_image_with_provider(
            &state,
            &provider,
            "z-image-turbo",
            &json!({"prompt":"draw"}),
            &[],
            1,
            "image test",
        )
        .await
        .err()
        .expect("must report the rejection");
        assert!(
            error.contains("400 Bad Request - rejected prompt"),
            "{error}"
        );
        server.abort();
    }

    #[test]
    fn direct_image_models_use_dashscope_hosts_only() {
        use crate::chat::model_metadata::model_can_generate_images_directly;

        for base in [
            "https://dashscope-intl.aliyuncs.com/compatible-mode/v1",
            "https://ws-123.cn-beijing.maas.aliyuncs.com/api/v1",
        ] {
            let provider = images_provider(base);
            for model in [
                "qwen-image-3.0-pro",
                "wan2.7-image",
                "wan2.7-image-pro",
                "z-image-turbo",
            ] {
                assert!(
                    model_can_generate_images_directly(&provider, model),
                    "{base} / {model}"
                );
            }
            assert!(!model_can_generate_images_directly(&provider, "wan2.7-i2v"));
        }
        let proxy =
            images_provider("https://example.com/dashscope.aliyuncs.com/compatible-mode/v1");
        assert!(!model_can_generate_images_directly(
            &proxy,
            "qwen-image-3.0"
        ));
    }

    #[test]
    fn model_limits_and_optional_wire_parameters() {
        let parsed = |model, size| {
            super::super::parse_request(Some(model), &json!({"prompt":"draw", "size":size, "n":7}))
                .unwrap()
        };
        let wan = request_body("wan2.7-image-pro", &parsed("wan2.7-image-pro", "4K")).unwrap();
        assert_eq!(
            wan["parameters"],
            json!({"n":4, "size":"4096*4096", "watermark":false})
        );
        let mut qwen = parsed("qwen-image-3.0", "512x512");
        assert_eq!(
            request_body("qwen-image-3.0", &qwen).unwrap()["parameters"]["size"],
            "512*512"
        );
        qwen.input_images = vec![sample_input_image(); 4];
        assert!(request_body("qwen-image-3.0", &qwen)
            .unwrap_err()
            .contains("at most 3"));
    }
}
