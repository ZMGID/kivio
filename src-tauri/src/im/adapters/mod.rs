//! Platform adapters isolated at the external-protocol Seam.
//!
//! Each adapter handles only its own transport protocol (WSS/HTTP Long-Polling, auth,
//! framing, media download/upload, streaming card/draft updates) and emits normalized
//! [`ImInboundMessage`] events back to [`super::router`].

mod dingtalk;
mod discord;
pub mod feishu;
pub mod imessage;
mod kook;
pub mod matrix;
pub mod mattermost;
mod onebot;
pub mod qq;
mod slack;
pub mod telegram;
pub mod wechat;
pub mod wecom;
pub mod ws;

use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use super::types::{
    ImApprovalAction, ImChannelConfig, ImChannelSecrets, ImChannelStatus, ImInboundMessage,
    ImOutboundTarget, ImPendingAttachment, ImPlatform, ImTestResult,
};

pub const IM_MAX_ATTACHMENT_BYTES: usize = 25 * 1024 * 1024;
const IM_MAX_UPLOAD_BYTES: usize = 10 * 1024 * 1024;

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Runtime event pushed from an adapter back into `ImGateway`.
#[derive(Debug)]
pub enum AdapterEvent {
    Status {
        status: ImChannelStatus,
        error: Option<String>,
        bot_username: Option<String>,
        reconnect_attempt: u32,
    },
    Inbound(ImInboundMessage),
    CursorUpdate {
        key: String,
        value: String,
    },
}

/// Active streaming reply handle. A platform can decline streaming for an individual target.
pub struct StreamHandle {
    pub platform_id: String,
    pub draft_id: i64,
    pub used_fallback_message: bool,
}

/// Shared outbound and lifecycle contract across IM platforms.
pub trait ImOutboundClient: Send + Sync {
    fn platform(&self) -> ImPlatform;

    fn supports_markdown(&self) -> bool {
        true
    }

    /// Render the message for this platform. A follow-up can carry a reply token
    /// required by the transport even when it omits the quoted message ID.
    fn send_text<'a>(
        &'a self,
        target: &'a ImOutboundTarget,
        text: &'a str,
    ) -> BoxFuture<'a, Result<(), String>>;

    fn send_typing<'a>(&'a self, _target: &'a ImOutboundTarget) -> BoxFuture<'a, ()> {
        Box::pin(async {})
    }

    fn send_reaction<'a>(
        &'a self,
        _target: &'a ImOutboundTarget,
        _emoji: &'a str,
    ) -> BoxFuture<'a, ()> {
        Box::pin(async {})
    }

    fn stop_typing<'a>(&'a self, _target: &'a ImOutboundTarget) -> BoxFuture<'a, ()> {
        Box::pin(async {})
    }

    fn download_pending_attachment<'a>(
        &'a self,
        _pending: &'a ImPendingAttachment,
        _inbox_dir: &'a Path,
    ) -> BoxFuture<'a, Result<Option<super::types::ImInboundAttachment>, String>> {
        Box::pin(async { Ok(None) })
    }

    fn start_stream<'a>(
        &'a self,
        _target: &'a ImOutboundTarget,
        _initial_text: &'a str,
    ) -> BoxFuture<'a, Result<Option<StreamHandle>, String>> {
        Box::pin(async { Ok(None) })
    }

    fn update_stream<'a>(
        &'a self,
        _target: &'a ImOutboundTarget,
        _handle: &'a mut StreamHandle,
        _full_text: &'a str,
    ) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async { Ok(()) })
    }

    fn finish_stream<'a>(
        &'a self,
        target: &'a ImOutboundTarget,
        _handle: StreamHandle,
        final_text: &'a str,
    ) -> BoxFuture<'a, Result<(), String>> {
        self.send_text(target, final_text)
    }

    fn send_approval_prompt<'a>(
        &'a self,
        target: &'a ImOutboundTarget,
        text: &'a str,
        _actions: &'a [ImApprovalAction],
    ) -> BoxFuture<'a, Result<(), String>> {
        self.send_text(target, text)
    }

    /// A successful result means the adapter delivered the file to the platform.
    fn send_media_file<'a>(
        &'a self,
        _target: &'a ImOutboundTarget,
        _file_path: &'a Path,
        _caption: Option<&'a str>,
    ) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async { Err("此渠道暂不支持发送媒体文件".into()) })
    }
}

pub struct ChannelRuntimeContext {
    pub config: ImChannelConfig,
    pub secrets: ImChannelSecrets,
    pub http: reqwest::Client,
    pub inbox_dir: PathBuf,
    pub initial_cursor: Option<String>,
}

/// Spawn the platform's inbound transport loop and return its outbound client.
pub fn spawn_adapter(
    ctx: ChannelRuntimeContext,
    events_tx: mpsc::UnboundedSender<AdapterEvent>,
    cancel: CancellationToken,
) -> Result<Arc<dyn ImOutboundClient>, String> {
    #[cfg(not(target_os = "macos"))]
    if ctx.config.platform == ImPlatform::Imessage {
        return Ok(imessage::spawn(ctx, events_tx, cancel));
    }
    ctx.secrets.validate_for(ctx.config.platform)?;
    ctx.config
        .platform_options
        .validate_options_for(ctx.config.platform)?;
    match ctx.config.platform {
        ImPlatform::Telegram => Ok(telegram::spawn(ctx, events_tx, cancel)),
        ImPlatform::Feishu => Ok(feishu::spawn(ctx, events_tx, cancel)),
        ImPlatform::Wecom => Ok(wecom::spawn(ctx, events_tx, cancel)),
        ImPlatform::Wechat => Ok(wechat::spawn(ctx, events_tx, cancel)),
        ImPlatform::Qq => Ok(qq::spawn(ctx, events_tx, cancel)),
        ImPlatform::Dingtalk => Ok(dingtalk::spawn(ctx, events_tx, cancel)),
        ImPlatform::Discord => Ok(discord::spawn(ctx, events_tx, cancel)),
        ImPlatform::Slack => Ok(slack::spawn(ctx, events_tx, cancel)),
        ImPlatform::Onebot => onebot::spawn(ctx, events_tx, cancel),
        ImPlatform::Kook => Ok(kook::spawn(ctx, events_tx, cancel)),
        ImPlatform::Mattermost => mattermost::spawn(ctx, events_tx, cancel),
        ImPlatform::Matrix => matrix::spawn(ctx, events_tx, cancel),
        ImPlatform::Imessage => Ok(imessage::spawn(ctx, events_tx, cancel)),
    }
}

/// Active credential & connectivity test without persisting a running loop.
pub async fn test_connection(
    http: &reqwest::Client,
    platform: ImPlatform,
    secrets: &ImChannelSecrets,
    options: &super::types::ImPlatformOptions,
) -> ImTestResult {
    if let Err(error) = secrets
        .validate_for(platform)
        .and_then(|()| options.validate_options_for(platform))
    {
        return connection_test_result(Err(error));
    }
    match platform {
        ImPlatform::Telegram => telegram::test_connection(http, secrets).await,
        ImPlatform::Feishu => feishu::test_connection(http, secrets, options).await,
        ImPlatform::Wecom => wecom::test_connection(secrets).await,
        ImPlatform::Wechat => wechat::test_connection(http, secrets, options).await,
        ImPlatform::Qq => qq::test_connection(http, secrets, options).await,
        ImPlatform::Dingtalk => dingtalk::test_connection(http, secrets).await,
        ImPlatform::Discord => discord::test_connection(http, secrets).await,
        ImPlatform::Slack => slack::test_connection(http, secrets).await,
        ImPlatform::Onebot => onebot::test_connection(options, secrets).await,
        ImPlatform::Kook => kook::test_connection(http, secrets).await,
        ImPlatform::Mattermost => mattermost::test_connection(http, secrets, options).await,
        ImPlatform::Matrix => matrix::test_connection(http, secrets, options).await,
        ImPlatform::Imessage => imessage::test_connection(options).await,
    }
}

fn connection_test_result(result: Result<String, String>) -> ImTestResult {
    match result {
        Ok(name) => ImTestResult {
            ok: true,
            message: format!("连接成功：{name}"),
            bot_username: Some(name),
        },
        Err(message) => ImTestResult {
            ok: false,
            message,
            bot_username: None,
        },
    }
}

fn emit_connected(events: &mpsc::UnboundedSender<AdapterEvent>, bot_username: &str) {
    let _ = events.send(AdapterEvent::Status {
        status: ImChannelStatus::Connected,
        error: None,
        bot_username: Some(bot_username.to_owned()),
        reconnect_attempt: 0,
    });
}

/// The REST origin and Bearer credential shared by the self-hosted adapters.
struct AuthenticatedServer {
    http: reqwest::Client,
    base: reqwest::Url,
    token: String,
}

impl AuthenticatedServer {
    fn new(
        http: reqwest::Client,
        options: &super::types::ImPlatformOptions,
        secrets: &ImChannelSecrets,
        platform: ImPlatform,
    ) -> Result<Self, String> {
        options.validate_options_for(platform)?;
        secrets.validate_for(platform)?;
        let mut base = reqwest::Url::parse(options.server_url.as_deref().unwrap_or("").trim())
            .map_err(|_| "无效的服务器地址")?;
        base.set_path(&base.path().trim_end_matches('/').to_owned());
        base.set_query(None);
        let token = secrets.bot_token.as_deref().unwrap_or("").trim().to_owned();
        Ok(Self { http, base, token })
    }

    fn url(&self, segments: &[&str]) -> reqwest::Url {
        let mut url = self.base.clone();
        url.path_segments_mut()
            .expect("validated HTTP URL")
            .pop_if_empty()
            .extend(segments.iter().copied());
        url
    }

    fn request(&self, method: reqwest::Method, segments: &[&str]) -> reqwest::RequestBuilder {
        self.request_with_query(method, segments, &[])
    }

    fn request_with_query(
        &self,
        method: reqwest::Method,
        segments: &[&str],
        query: &[(&str, &str)],
    ) -> reqwest::RequestBuilder {
        let mut url = self.url(segments);
        if !query.is_empty() {
            url.query_pairs_mut().extend_pairs(query);
        }
        self.http
            .request(method, url)
            .bearer_auth(&self.token)
            .timeout(Duration::from_secs(20))
    }
}

async fn im_http_response(request: reqwest::RequestBuilder) -> Result<reqwest::Response, String> {
    let response = request.send().await.map_err(im_http_error)?;
    if response.status().is_success() {
        Ok(response)
    } else {
        Err(format!("服务器请求失败 ({})", response.status()))
    }
}

async fn im_http_json<T: serde::de::DeserializeOwned>(
    request: reqwest::RequestBuilder,
) -> Result<T, String> {
    im_http_response(request)
        .await?
        .json()
        .await
        .map_err(im_http_error)
}

fn im_http_error(error: reqwest::Error) -> String {
    error.without_url().to_string()
}

async fn save_pending_attachment(
    pending: &ImPendingAttachment,
    inbox_dir: &Path,
    bytes: &[u8],
) -> Result<Option<super::types::ImInboundAttachment>, String> {
    let local_path = save_inbox_media(inbox_dir, &pending.file_name, bytes).await?;
    Ok(Some(super::types::ImInboundAttachment {
        file_name: pending.file_name.clone(),
        local_path: local_path.to_string_lossy().into_owned(),
        mime_type: pending.mime_type.clone(),
    }))
}

/// Platform-supplied download and webhook URLs must stay on their validated host.
static UNREDIRECTED_HTTP: crate::network_proxy::SharedHttp =
    crate::network_proxy::SharedHttp::live(|| {
        crate::network_proxy::client_builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .expect("build IM HTTP client without redirects")
    });

fn platform_https_url(raw: &str) -> Option<reqwest::Url> {
    let url = reqwest::Url::parse(raw).ok()?;
    (url.scheme() == "https"
        && url.host_str().is_some()
        && url.port().is_none()
        && url.username().is_empty()
        && url.password().is_none()
        && url.fragment().is_none())
    .then_some(url)
}

async fn reconnect_websocket<F>(
    events: &mpsc::UnboundedSender<AdapterEvent>,
    cancel: CancellationToken,
    mut connect: impl FnMut() -> F,
) where
    F: Future<Output = Result<(), String>>,
{
    let mut attempt: u32 = 0;
    loop {
        let started = tokio::time::Instant::now();
        let result = tokio::select! {
            _ = cancel.cancelled() => return,
            _ = events.closed() => return,
            result = connect() => result,
        };
        if started.elapsed() >= Duration::from_secs(60) {
            attempt = 0;
        }
        attempt = attempt.saturating_add(1);
        if events
            .send(AdapterEvent::Status {
                status: ImChannelStatus::Reconnecting,
                error: result.err(),
                bot_username: None,
                reconnect_attempt: attempt,
            })
            .is_err()
        {
            return;
        }
        tokio::select! {
            _ = cancel.cancelled() => return,
            _ = events.closed() => return,
            _ = tokio::time::sleep(ws::backoff_delay(attempt)) => {}
        }
    }
}

pub(super) async fn read_local_media(path: &Path, limit: usize) -> Result<Vec<u8>, String> {
    use tokio::io::AsyncReadExt;

    let mut bytes = Vec::new();
    tokio::fs::File::open(path)
        .await
        .map_err(|err| format!("读取媒体文件失败: {err}"))?
        .take(limit as u64 + 1)
        .read_to_end(&mut bytes)
        .await
        .map_err(|err| format!("读取媒体文件失败: {err}"))?;
    if bytes.len() > limit {
        return Err(format!("附件超过 {limit} 字节上限"));
    }
    Ok(bytes)
}

/// Bound the decoded response body even when the server omits Content-Length.
pub async fn read_response_bytes_limited(
    mut resp: reqwest::Response,
    max_bytes: usize,
) -> Result<Vec<u8>, String> {
    let too_large = || format!("附件超过 {max_bytes} 字节上限");
    if resp
        .content_length()
        .is_some_and(|len| len > max_bytes as u64)
    {
        return Err(too_large());
    }

    let mut bytes = Vec::new();
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|err| err.without_url().to_string())?
    {
        if chunk.len() > max_bytes - bytes.len() {
            return Err(too_large());
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

fn sanitize_inbox_filename(preferred_name: &str) -> String {
    const MAX_STEM_CHARS: usize = 100;
    const MAX_EXT_CHARS: usize = 16;

    let safe_base: String = preferred_name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let trimmed = safe_base.trim_matches('.');
    let ts = chrono::Utc::now().timestamp_millis();
    let uid = uuid::Uuid::new_v4().simple().to_string();
    let suffix = &uid[..8];
    if trimmed.is_empty() {
        return format!("im_{ts}_{suffix}.bin");
    }
    let (raw_stem, raw_ext) = match trimmed.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() && !ext.is_empty() => (stem, Some(ext)),
        _ => (trimmed, None),
    };
    let stem: String = raw_stem
        .trim_end_matches('.')
        .chars()
        .take(MAX_STEM_CHARS)
        .collect();
    let ext: Option<String> = raw_ext
        .map(|ext| ext.chars().take(MAX_EXT_CHARS).collect::<String>())
        .filter(|ext| !ext.is_empty());
    match (stem.is_empty(), ext) {
        (true, Some(ext)) => format!("im_{ts}_{suffix}.{ext}"),
        (true, None) => format!("im_{ts}_{suffix}.bin"),
        (false, Some(ext)) => format!("{ts}_{suffix}_{stem}.{ext}"),
        (false, None) => format!("{ts}_{suffix}_{stem}"),
    }
}

/// Save inbound media bytes cleanly inside `<bot_home>/inbox/im/<sanitized_name>`.
pub async fn save_inbox_media(
    inbox_dir: &Path,
    preferred_name: &str,
    bytes: &[u8],
) -> Result<PathBuf, String> {
    tokio::fs::create_dir_all(inbox_dir)
        .await
        .map_err(|e| format!("create im inbox dir: {e}"))?;
    let file_name = sanitize_inbox_filename(preferred_name);
    let dest = inbox_dir.join(file_name);
    tokio::fs::write(&dest, bytes)
        .await
        .map_err(|e| format!("write im attachment: {e}"))?;
    Ok(dest)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn save_inbox_media_caps_long_names_and_avoids_same_ms_collisions() {
        let dir = tempfile::tempdir().unwrap();
        let long_name = format!("{}.{}", "a".repeat(300), "x".repeat(40));
        let first = save_inbox_media(dir.path(), &long_name, b"one")
            .await
            .unwrap();
        let second = save_inbox_media(dir.path(), &long_name, b"two")
            .await
            .unwrap();
        assert_ne!(first, second);
        for (path, expected) in [(&first, b"one".as_slice()), (&second, b"two".as_slice())] {
            let name = path.file_name().unwrap().to_str().unwrap();
            assert!(name.len() < 200, "filename too long: {name}");
            assert!(name.ends_with(&format!(".{}", "x".repeat(16))));
            assert_eq!(tokio::fs::read(path).await.unwrap(), expected);
        }
    }
}

#[cfg(test)]
pub(super) async fn mock_http(app: axum::Router) -> reqwest::Url {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    reqwest::Url::parse(&url).unwrap()
}

#[cfg(test)]
fn test_runtime_context(
    platform: ImPlatform,
    platform_options: super::types::ImPlatformOptions,
    secrets: ImChannelSecrets,
    inbox_dir: PathBuf,
) -> ChannelRuntimeContext {
    ChannelRuntimeContext {
        config: ImChannelConfig {
            id: "channel".into(),
            platform,
            bot_id: "bot".into(),
            display_name: "Test channel".into(),
            enabled: true,
            credential_ref: "channel".into(),
            identity_fingerprint: None,
            session_routing: Default::default(),
            group_policy: Default::default(),
            allowed_senders: Vec::new(),
            require_pairing: true,
            stream_reply: false,
            proactive_push: false,
            proactive_chat_id: None,
            platform_options,
            created_at: 0,
            updated_at: 0,
        },
        secrets,
        http: reqwest::Client::builder().no_proxy().build().unwrap(),
        inbox_dir,
        initial_cursor: None,
    }
}
