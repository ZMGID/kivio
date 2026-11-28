//! Newline-delimited MCP transport for ACP agents that spawn a local MCP server.

use std::collections::HashMap;
use std::io;
use std::process::ExitCode;
use std::time::Duration;

use futures::future::{AbortHandle, Abortable};
use futures::stream::{FuturesUnordered, StreamExt};
use reqwest::header::{HeaderValue, ACCEPT, AUTHORIZATION, CONTENT_TYPE};
use reqwest::{Client, StatusCode, Url};
use serde_json::{json, Value};
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt};
use tokio_util::codec::{FramedRead, LinesCodec};

use super::{CONNECTION_TIMEOUT, MAX_CALLS, MAX_CHAT_BODY};

pub const STDIO_MCP_BRIDGE_ARG: &str = "--kivio-acp-mcp-bridge";
pub(crate) const URL_ENV: &str = "KIVIO_ACP_MCP_URL";
pub(crate) const AUTH_ENV: &str = "KIVIO_ACP_MCP_AUTHORIZATION";

pub fn run_stdio_mcp_bridge() -> ExitCode {
    let result = (|| {
        let url = std::env::var(URL_ENV).map_err(|_| "Missing MCP endpoint")?;
        let authorization = std::env::var(AUTH_ENV).map_err(|_| "Missing MCP credential")?;
        let bridge = StdioBridge::new(&url, &authorization)?;
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|_| "Cannot start MCP bridge runtime")?;
        let result = runtime.block_on(bridge.run(tokio::io::stdin(), tokio::io::stdout()));
        // Tokio's stdin reader can still be blocked if stdout failed first.
        runtime.shutdown_background();
        result.map_err(|_| "MCP bridge stdio closed or invalid")
    })();
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("Kivio MCP bridge: {error}");
            ExitCode::FAILURE
        }
    }
}

pub(super) struct StdioBridge {
    client: Client,
    url: Url,
    authorization: HeaderValue,
}

impl StdioBridge {
    pub(super) fn new(url: &str, authorization: &str) -> Result<Self, &'static str> {
        let url = Url::parse(url).map_err(|_| "Invalid MCP endpoint")?;
        if url.scheme() != "http"
            || url.host_str() != Some("127.0.0.1")
            || url.port().is_none()
            || url.path() != "/mcp"
            || !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
        {
            return Err("MCP endpoint must be on local loopback");
        }
        let mut authorization =
            HeaderValue::from_str(authorization).map_err(|_| "Invalid MCP credential")?;
        authorization.set_sensitive(true);
        let client = Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(5))
            .timeout(CONNECTION_TIMEOUT)
            .build()
            .map_err(|_| "Cannot start MCP HTTP client")?;
        Ok(Self {
            client,
            url,
            authorization,
        })
    }

    pub(super) async fn run(
        &self,
        stdin: impl AsyncRead + Unpin,
        mut stdout: impl AsyncWrite + Unpin,
    ) -> io::Result<()> {
        let mut lines = FramedRead::new(stdin, LinesCodec::new_with_max_length(MAX_CHAT_BODY + 1));
        let mut pending = FuturesUnordered::new();
        let mut calls: HashMap<String, AbortHandle> = HashMap::new();
        loop {
            tokio::select! {
                line = lines.next() => {
                    let Some(line) = line else { return Ok(()) };
                    let line = line.map_err(io::Error::other)?;
                    if line.trim().is_empty() {
                        continue;
                    }
                    let Ok(message) = serde_json::from_str::<Value>(&line) else {
                        write_response(&mut stdout, rpc_error(Value::Null, -32700, "Parse error")).await?;
                        continue;
                    };
                    let method = message.get("method").and_then(Value::as_str);
                    let id = method.and(message.get("id")).cloned();
                    let rpc = message["jsonrpc"].as_str() == Some("2.0");
                    if let (true, Some("tools/call"), Some(id)) =
                        (rpc, method, id.as_ref().filter(|id| super::valid_id(id)))
                    {
                        let key = id.to_string();
                        if calls.contains_key(&key) {
                            write_response(&mut stdout, rpc_error(id.clone(), -32600, "Duplicate request ID")).await?;
                            continue;
                        }
                        if calls.len() >= MAX_CALLS {
                            write_response(&mut stdout, rpc_error(id.clone(), -32000, "Too many concurrent tool calls")).await?;
                            continue;
                        }
                        let (abort, registration) = AbortHandle::new_pair();
                        calls.insert(key.clone(), abort);
                        let call = self.forward(line, Some(id.clone()));
                        pending.push(async move {
                            (key, Abortable::new(call, registration).await.unwrap_or_default())
                        });
                        continue;
                    }
                    if rpc && method == Some("notifications/cancelled") && id.is_none() {
                        if let Some(call) = message.pointer("/params/requestId").and_then(|id| calls.get(&id.to_string())) {
                            call.abort();
                        }
                    }
                    // The handshake must reach HTTP in input order. Tool calls use separate futures
                    // so cancellations can get through even when a tool is waiting for the user.
                    for reply in self.forward(line, id).await {
                        write_response(&mut stdout, reply).await?;
                    }
                }
                Some((key, reply)) = pending.next(), if !pending.is_empty() => {
                    calls.remove(&key);
                    for reply in reply {
                        write_response(&mut stdout, reply).await?;
                    }
                }
            }
        }
    }

    async fn forward(&self, line: String, id: Option<Value>) -> Vec<Value> {
        let response = self
            .client
            .post(self.url.clone())
            .header(AUTHORIZATION, self.authorization.clone())
            .header(CONTENT_TYPE, "application/json")
            .header(ACCEPT, "application/json, text/event-stream")
            .body(line)
            .send()
            .await;
        let error = match response {
            Ok(response) if response.status() == StatusCode::ACCEPTED => return Vec::new(),
            Ok(response)
                if matches!(response.status(), StatusCode::OK | StatusCode::BAD_REQUEST) =>
            {
                if response
                    .headers()
                    .get(CONTENT_TYPE)
                    .and_then(|v| v.to_str().ok())
                    .is_some_and(|v| v.starts_with("text/event-stream"))
                {
                    if let Ok(body) = response.text().await {
                        let frames: Result<Vec<Value>, _> = body
                            .lines()
                            .filter_map(|line| line.strip_prefix("data:"))
                            .map(|data| serde_json::from_str(data.trim_start()))
                            .collect();
                        if let Ok(frames) = frames {
                            if frames.last().and_then(|v| v.get("id")) == id.as_ref() {
                                return frames;
                            }
                        }
                    }
                    return id
                        .map(|id| rpc_error(id, -32000, "Invalid Kivio-server event stream"))
                        .into_iter()
                        .collect();
                }
                match response.json().await {
                    Ok(reply) => return vec![reply],
                    Err(_) => "Invalid Kivio-server response".to_owned(),
                }
            }
            Ok(response) => format!("Kivio-server returned HTTP {}", response.status().as_u16()),
            Err(_) => "Kivio-server connection failed".to_owned(),
        };
        id.map(|id| rpc_error(id, -32000, &error))
            .into_iter()
            .collect()
    }
}

fn rpc_error(id: Value, code: i32, message: &str) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
}

async fn write_response(stdout: &mut (impl AsyncWrite + Unpin), reply: Value) -> io::Result<()> {
    let mut line = serde_json::to_vec(&reply)?;
    line.push(b'\n');
    stdout.write_all(&line).await?;
    stdout.flush().await
}
