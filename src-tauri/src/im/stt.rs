//! Best-effort transcription of admitted inbound audio attachments.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use futures::{stream, StreamExt};
use reqwest::{multipart, Client, Url};
use serde::Deserialize;

use crate::settings::{ModelProvider, ProviderApiFormat};
use crate::state::AppState;

use super::adapters::{read_local_media, IM_MAX_ATTACHMENT_BYTES};
use super::types::{ImInboundAttachment, ImPlatformOptions};

const CONVERSION_TIMEOUT: Duration = Duration::from_secs(15);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(25);

fn audio_extension(file_name: &str) -> Option<String> {
    Path::new(file_name)
        .extension()?
        .to_str()
        .map(str::to_ascii_lowercase)
}

fn is_audio(attachment: &ImInboundAttachment) -> bool {
    attachment
        .mime_type
        .as_deref()
        .is_some_and(|mime| mime.to_ascii_lowercase().starts_with("audio/"))
        || matches!(
            audio_extension(&attachment.file_name).as_deref(),
            Some("ogg" | "oga" | "mp3" | "wav" | "m4a" | "webm" | "flac" | "opus" | "amr")
        )
}

fn transcription_provider(providers: &[ModelProvider]) -> Option<(&ModelProvider, Url, &str)> {
    providers
        .iter()
        .filter(|provider| {
            provider.enabled
                && matches!(
                    provider.api_format_kind(),
                    ProviderApiFormat::OpenAiChat | ProviderApiFormat::OpenAiResponses
                )
        })
        .filter_map(|provider| {
            let key = provider.preferred_api_key()?;
            let mut url = Url::parse(provider.base_url.trim()).ok()?;
            if !matches!(url.scheme(), "https" | "http")
                || url.host_str().is_none()
                || !url.username().is_empty()
                || url.password().is_some()
            {
                return None;
            }
            let priority = match url.host_str()? {
                "api.openai.com"
                | "api.groq.com"
                | "api.siliconflow.cn"
                | "api.siliconflow.com" => 0,
                _ => 1,
            };
            url.path_segments_mut()
                .ok()?
                .pop_if_empty()
                .extend(["audio", "transcriptions"]);
            url.set_fragment(None);
            Some((priority, (provider, url, key)))
        })
        .min_by_key(|(priority, _)| *priority)
        .map(|(_, selected)| selected)
}

pub(super) async fn append_transcripts(
    state: &AppState,
    options: &ImPlatformOptions,
    attachments: &[ImInboundAttachment],
    text: &mut String,
) {
    if !options.effective_stt_enabled() || !attachments.iter().any(is_audio) {
        return;
    }
    let (http, url, key) = {
        let settings = state.settings_read();
        let Some((provider, url, key)) = transcription_provider(&settings.providers) else {
            return;
        };
        (state.client_for(provider), url, key.to_owned())
    };

    let model = options.effective_stt_model();
    let requests: Vec<_> = attachments
        .iter()
        .filter(|attachment| is_audio(attachment))
        .map(|attachment| transcribe(&http, &url, &key, model, attachment))
        .collect();
    let mut transcripts = stream::iter(requests).buffered(2);
    let deadline = tokio::time::Instant::now() + CONVERSION_TIMEOUT + REQUEST_TIMEOUT;
    while let Ok(Some(result)) = tokio::time::timeout_at(deadline, transcripts.next()).await {
        if let Some(transcript) = result {
            text.truncate(text.trim_end().len());
            if !text.is_empty() {
                text.push_str("\n\n");
            }
            text.push_str("[语音转写] ");
            text.push_str(&transcript);
        }
    }
}

async fn convert_to_wav(input: &Path, input_format: &str) -> Option<(tempfile::TempDir, PathBuf)> {
    let dir = match tempfile::tempdir() {
        Ok(dir) => dir,
        Err(err) => {
            eprintln!("[im/stt] failed to create temp dir for ffmpeg conversion: {err}");
            return None;
        }
    };
    let output = dir.path().join("voice.wav");
    let mut command = tokio::process::Command::new("ffmpeg");
    command
        .args([
            "-nostdin",
            "-loglevel",
            "error",
            "-protocol_whitelist",
            "file",
        ])
        .args(["-f", input_format, "-i"])
        .arg(input)
        .args([
            "-vn",
            "-ac",
            "1",
            "-ar",
            "16000",
            "-c:a",
            "pcm_s16le",
            "-fs",
        ])
        .arg(IM_MAX_ATTACHMENT_BYTES.to_string())
        .arg(&output)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    match tokio::time::timeout(CONVERSION_TIMEOUT, command.status()).await {
        Ok(Ok(status)) if status.success() => Some((dir, output)),
        Ok(Ok(status)) => {
            eprintln!("[im/stt] ffmpeg {input_format} conversion exited with {status}");
            None
        }
        Ok(Err(err)) => {
            eprintln!("[im/stt] failed to invoke ffmpeg for {input_format}: {err}");
            None
        }
        Err(_) => {
            eprintln!("[im/stt] ffmpeg {input_format} conversion timed out");
            None
        }
    }
}

#[derive(Deserialize)]
struct Transcription {
    text: String,
}

async fn transcribe(
    http: &Client,
    url: &Url,
    key: &str,
    model: &str,
    attachment: &ImInboundAttachment,
) -> Option<String> {
    let source = Path::new(&attachment.local_path);
    let converted = match audio_extension(&attachment.file_name).as_deref() {
        Some("amr") => convert_to_wav(source, "amr").await,
        Some("opus") => convert_to_wav(source, "ogg").await,
        _ => None,
    };
    let bytes = match read_local_media(
        converted
            .as_ref()
            .map_or(source, |(_, path)| path.as_path()),
        IM_MAX_ATTACHMENT_BYTES,
    )
    .await
    {
        Ok(bytes) => bytes,
        Err(err) => {
            eprintln!(
                "[im/stt] failed to read audio attachment {}: {err}",
                attachment.file_name
            );
            return None;
        }
    };
    let (name, mime) = if converted.is_some() {
        ("voice.wav", "audio/wav")
    } else {
        (
            attachment.file_name.as_str(),
            attachment
                .mime_type
                .as_deref()
                .unwrap_or("application/octet-stream"),
        )
    };
    let effective_mime = if multipart::Part::bytes(Vec::new()).mime_str(mime).is_ok() {
        mime
    } else {
        eprintln!(
            "[im/stt] invalid mime for {}, falling back to application/octet-stream",
            attachment.file_name
        );
        "application/octet-stream"
    };
    let part = match multipart::Part::bytes(bytes)
        .file_name(name.to_owned())
        .mime_str(effective_mime)
    {
        Ok(part) => part,
        Err(err) => {
            eprintln!(
                "[im/stt] failed to prepare multipart upload for {}: {err}",
                attachment.file_name
            );
            return None;
        }
    };
    let response = match http
        .post(url.clone())
        .bearer_auth(key)
        .timeout(REQUEST_TIMEOUT)
        .multipart(
            multipart::Form::new()
                .part("file", part)
                .text("model", model.to_owned()),
        )
        .send()
        .await
    {
        Ok(resp) => match resp.error_for_status() {
            Ok(ok) => ok,
            Err(err) => {
                eprintln!(
                    "[im/stt] transcription request rejected for {}: {}",
                    attachment.file_name,
                    err.without_url()
                );
                return None;
            }
        },
        Err(err) => {
            eprintln!(
                "[im/stt] transcription request failed for {}: {}",
                attachment.file_name,
                err.without_url()
            );
            return None;
        }
    };
    let transcript = match response.json::<Transcription>().await {
        Ok(body) => body.text,
        Err(err) => {
            eprintln!(
                "[im/stt] failed to parse transcription response for {}: {}",
                attachment.file_name,
                err.without_url()
            );
            return None;
        }
    };
    let transcript = transcript.trim();
    (!transcript.is_empty()).then(|| transcript.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::{ProviderProxyMode, Settings};
    use axum::{
        body::Bytes,
        http::{HeaderMap, StatusCode},
        routing::post,
        Json, Router,
    };
    use serde_json::json;

    fn attachment(dir: &Path, name: &str, mime: Option<&str>) -> ImInboundAttachment {
        ImInboundAttachment {
            file_name: name.to_owned(),
            local_path: dir.join(name).to_string_lossy().into_owned(),
            mime_type: mime.map(str::to_owned),
        }
    }

    fn provider(base: &Url) -> ModelProvider {
        let mut provider: ModelProvider = serde_json::from_value(json!({
            "id": "compatible", "name": "Compatible", "baseUrl": base.as_str(),
            "apiFormat": "openai_chat", "apiKeys": ["unused-key", "active-key"],
            "disabledKeyIndices": [0]
        }))
        .unwrap();
        provider.request.proxy_mode = ProviderProxyMode::Direct;
        provider
    }

    fn state(dir: &Path, providers: Vec<ModelProvider>) -> AppState {
        AppState::new_headless(
            Settings {
                providers,
                ..Settings::default()
            },
            dir.join("usage"),
        )
    }

    #[test]
    fn detects_voice_from_the_mime_type_or_file_extension() {
        for name in [
            "voice.ogg",
            "voice.oga",
            "voice.MP3",
            "voice.wav",
            "voice.m4a",
            "voice.webm",
            "voice.flac",
            "voice.opus",
            "voice.amr",
        ] {
            assert!(
                is_audio(&attachment(
                    Path::new("."),
                    name,
                    Some("application/octet-stream")
                )),
                "{name}"
            );
        }
        assert!(is_audio(&attachment(
            Path::new("."),
            "voice.bin",
            Some("Audio/ogg")
        )));
        assert!(!is_audio(&attachment(
            Path::new("."),
            "screenshot.png",
            Some("image/png")
        )));
        assert!(!is_audio(&attachment(Path::new("."), "voice", None)));
    }

    #[test]
    fn prefers_known_stt_hosts_over_generic_compatible_providers() {
        let generic = provider(&Url::parse("http://127.0.0.1:8080/v1").unwrap());
        let mut unavailable = provider(&Url::parse("https://api.openai.com/v1").unwrap());
        unavailable.disabled_key_indices = vec![0, 1];
        let groq = provider(&Url::parse("https://api.groq.com/openai/v1/").unwrap());
        let providers = [generic, unavailable, groq];
        let (_, endpoint, key) = transcription_provider(&providers).unwrap();
        assert_eq!(
            endpoint.as_str(),
            "https://api.groq.com/openai/v1/audio/transcriptions"
        );
        assert_eq!(key, "active-key");
    }

    #[tokio::test]
    async fn multipart_transcription_enriches_both_text_and_voice_only_turns() {
        let (tx, mut requests) = tokio::sync::mpsc::unbounded_channel();
        let server = Router::new().route(
            "/v1/audio/transcriptions",
            post(move |headers: HeaderMap, body: Bytes| {
                let tx = tx.clone();
                async move {
                    assert_eq!(headers["authorization"], "Bearer active-key");
                    assert!(headers["content-type"]
                        .to_str()
                        .unwrap()
                        .starts_with("multipart/form-data; boundary="));
                    tx.send(String::from_utf8(body.to_vec()).unwrap()).unwrap();
                    Json(json!({"text":"  早上好。  "}))
                }
            }),
        );
        let url = super::super::adapters::mock_http(server)
            .await
            .join("v1/")
            .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let state = state(dir.path(), vec![provider(&url)]);
        let voice = attachment(dir.path(), "voice.ogg", Some("audio/ogg"));
        std::fs::write(&voice.local_path, b"OggS-test-audio").unwrap();
        let options = ImPlatformOptions {
            stt_model: Some("  model-override ".into()),
            ..Default::default()
        };

        for (original, options, model, expected) in [
            (
                "请听一下  ",
                options,
                "model-override",
                "请听一下\n\n[语音转写] 早上好。",
            ),
            (
                " ",
                ImPlatformOptions::default(),
                "whisper-1",
                "[语音转写] 早上好。",
            ),
        ] {
            let mut text = original.to_owned();
            append_transcripts(&state, &options, std::slice::from_ref(&voice), &mut text).await;
            assert_eq!(text, expected);
            let request = requests.try_recv().unwrap();
            assert!(request.contains("name=\"file\"; filename=\"voice.ogg\""));
            assert!(request.contains("Content-Type: audio/ogg"));
            assert!(request.contains("OggS-test-audio"));
            assert!(request.contains(&format!("name=\"model\"\r\n\r\n{model}\r\n")));
        }
        assert_eq!(
            std::fs::read(&voice.local_path).unwrap(),
            b"OggS-test-audio"
        );
    }

    #[tokio::test]
    async fn disabled_stt_and_missing_eligible_provider_skip_http_and_preserve_text() {
        let (tx, mut requests) = tokio::sync::mpsc::unbounded_channel();
        let server = Router::new().route(
            "/audio/transcriptions",
            post(move || {
                let tx = tx.clone();
                async move {
                    tx.send(()).unwrap();
                    Json(json!({"text":"unexpected"}))
                }
            }),
        );
        let url = super::super::adapters::mock_http(server).await;
        let dir = tempfile::tempdir().unwrap();
        let voice = attachment(dir.path(), "voice.wav", None);
        std::fs::write(&voice.local_path, b"wave-data").unwrap();
        let mut unavailable = provider(&url);
        unavailable.enabled = false;
        let mut no_key = provider(&url);
        no_key.api_keys = vec![" ".into()];
        let mut incompatible = provider(&url);
        incompatible.api_format = "anthropic_messages".into();
        let mut text = "existing text".to_owned();

        append_transcripts(
            &state(dir.path(), vec![unavailable, no_key, incompatible]),
            &ImPlatformOptions::default(),
            std::slice::from_ref(&voice),
            &mut text,
        )
        .await;
        append_transcripts(
            &state(dir.path(), vec![provider(&url)]),
            &ImPlatformOptions {
                stt_enabled: Some(false),
                ..Default::default()
            },
            std::slice::from_ref(&voice),
            &mut text,
        )
        .await;
        assert_eq!(text, "existing text");
        assert!(requests.try_recv().is_err());
    }

    #[tokio::test]
    async fn provider_errors_and_blank_transcripts_leave_the_turn_unchanged() {
        use std::sync::{
            atomic::{AtomicUsize, Ordering},
            Arc,
        };

        let calls = Arc::new(AtomicUsize::new(0));
        let server = Router::new().route(
            "/audio/transcriptions",
            post({
                let calls = Arc::clone(&calls);
                move || {
                    let calls = Arc::clone(&calls);
                    async move {
                        let status = if calls.fetch_add(1, Ordering::SeqCst) == 0 {
                            StatusCode::BAD_GATEWAY
                        } else {
                            StatusCode::OK
                        };
                        (status, Json(json!({"text":"  "})))
                    }
                }
            }),
        );
        let url = super::super::adapters::mock_http(server).await;
        let dir = tempfile::tempdir().unwrap();
        let state = state(dir.path(), vec![provider(&url)]);
        let voice = attachment(dir.path(), "voice.wav", None);
        std::fs::write(&voice.local_path, b"wave-data").unwrap();
        for original in ["existing text", ""] {
            let mut text = original.to_owned();
            append_transcripts(
                &state,
                &ImPlatformOptions::default(),
                std::slice::from_ref(&voice),
                &mut text,
            )
            .await;
            assert_eq!(text, original);
        }
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        assert_eq!(std::fs::read(&voice.local_path).unwrap(), b"wave-data");
    }

    #[tokio::test]
    async fn invalid_mime_falls_back_to_octet_stream_for_transcription() {
        let (tx, mut requests) = tokio::sync::mpsc::unbounded_channel();
        let server = Router::new().route(
            "/v1/audio/transcriptions",
            post(move |body: Bytes| {
                let tx = tx.clone();
                async move {
                    tx.send(String::from_utf8_lossy(&body).into_owned())
                        .unwrap();
                    Json(json!({"text": "fallback ok"}))
                }
            }),
        );
        let url = super::super::adapters::mock_http(server)
            .await
            .join("v1/")
            .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let state = state(dir.path(), vec![provider(&url)]);
        let voice = attachment(dir.path(), "voice.wav", Some("not a valid/mime\r\n"));
        std::fs::write(&voice.local_path, b"wave-data").unwrap();
        let mut text = String::new();
        append_transcripts(
            &state,
            &ImPlatformOptions::default(),
            std::slice::from_ref(&voice),
            &mut text,
        )
        .await;
        assert_eq!(text, "[语音转写] fallback ok");
        let body = requests.try_recv().unwrap();
        assert!(body.contains("Content-Type: application/octet-stream"));
    }
}
