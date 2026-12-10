//! Shared TLS WebSocket dialer and reconnect backoff for IM long connections.

use std::time::Duration;

use rand::Rng;
use reqwest::{header, Client, StatusCode, Upgraded, Url};
use tokio_tungstenite::tungstenite::{
    handshake::{client::generate_key, derive_accept_key},
    protocol::Role,
};
use tokio_tungstenite::WebSocketStream;

use crate::network_proxy::{client_builder, SharedHttp};

pub type WsStream = WebSocketStream<Upgraded>;

static HANDSHAKE_HTTP: SharedHttp = SharedHttp::live(|| {
    client_builder()
        .http1_only()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .expect("build WebSocket handshake client")
});

/// Use the shared HTTP client's proxy and TLS policy for the HTTP/1.1 upgrade.
pub async fn connect_wss(raw_url: &str) -> Result<WsStream, String> {
    let mut url = Url::parse(raw_url).map_err(|_| "无效的 WebSocket 地址".to_string())?;
    if url.scheme() != "wss" || url.set_scheme("https").is_err() {
        return Err("WebSocket 地址必须使用 wss://".into());
    }

    tokio::time::timeout(Duration::from_secs(20), upgrade(&HANDSHAKE_HTTP.get(), url))
        .await
        .map_err(|_| "WebSocket 连接超时".to_string())?
}

async fn upgrade(client: &Client, url: Url) -> Result<WsStream, String> {
    let key = generate_key();
    let expected_accept = derive_accept_key(key.as_bytes());
    let response = client
        .get(url)
        .header(header::CONNECTION, "Upgrade")
        .header(header::UPGRADE, "websocket")
        .header(header::SEC_WEBSOCKET_VERSION, "13")
        .header(header::SEC_WEBSOCKET_KEY, key)
        .send()
        .await
        .map_err(|err| format!("WebSocket 连接失败: {}", err.without_url()))?;
    let headers = response.headers();
    let has_token = |name, expected: &str| {
        headers.get_all(name).iter().any(|value| {
            value.to_str().is_ok_and(|value| {
                value
                    .split(',')
                    .any(|token| token.trim().eq_ignore_ascii_case(expected))
            })
        })
    };
    if response.status() != StatusCode::SWITCHING_PROTOCOLS
        || !has_token(header::CONNECTION, "upgrade")
        || !has_token(header::UPGRADE, "websocket")
        || headers
            .get(header::SEC_WEBSOCKET_ACCEPT)
            .map(|value| value.as_bytes())
            != Some(expected_accept.as_bytes())
        || headers.contains_key(header::SEC_WEBSOCKET_PROTOCOL)
        || headers.contains_key(header::SEC_WEBSOCKET_EXTENSIONS)
    {
        return Err(format!("WebSocket 握手响应无效 ({})", response.status()));
    }

    let socket = response
        .upgrade()
        .await
        .map_err(|err| format!("WebSocket 协议升级失败: {}", err.without_url()))?;
    Ok(WebSocketStream::from_raw_socket(socket, Role::Client, None).await)
}

/// Exponential backoff with a 60-second base cap and ±20% jitter.
pub fn backoff_delay(attempt: u32) -> Duration {
    let shift = attempt.saturating_sub(1).min(6);
    let millis = (1u64 << shift).min(60) * 1_000;
    Duration::from_millis(rand::thread_rng().gen_range(millis * 8 / 10..=millis * 12 / 10))
}

#[cfg(test)]
mod tests {
    use futures::{SinkExt, StreamExt};
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio::net::TcpListener;
    use tokio_tungstenite::{accept_async, tungstenite::Message};

    use super::*;

    #[tokio::test]
    async fn upgraded_http_connection_exchanges_websocket_frames() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = Url::parse(&format!("http://{}/socket", listener.local_addr().unwrap())).unwrap();
        let server = tokio::spawn(async move {
            let mut ws = accept_async(listener.accept().await.unwrap().0)
                .await
                .unwrap();
            assert_eq!(ws.next().await.unwrap().unwrap(), Message::text("ping"));
            ws.send(Message::text("pong")).await.unwrap();
        });
        let client = Client::builder().no_proxy().http1_only().build().unwrap();
        let mut ws = upgrade(&client, url).await.unwrap();
        ws.send(Message::text("ping")).await.unwrap();
        assert_eq!(ws.next().await.unwrap().unwrap(), Message::text("pong"));
        server.await.unwrap();
    }

    #[tokio::test]
    async fn secure_websocket_handshake_reaches_configured_http_connect_proxy() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let proxy =
            reqwest::Proxy::all(format!("http://{}", listener.local_addr().unwrap())).unwrap();
        let server = tokio::spawn(async move {
            let mut stream = BufReader::new(listener.accept().await.unwrap().0);
            let mut line = String::new();
            stream.read_line(&mut line).await.unwrap();
            assert_eq!(line, "CONNECT example.invalid:443 HTTP/1.1\r\n");
            loop {
                line.clear();
                if stream.read_line(&mut line).await.unwrap() == 0 || line == "\r\n" {
                    break;
                }
            }
            stream
                .get_mut()
                .write_all(
                    b"HTTP/1.1 407 Proxy Authentication Required\r\nContent-Length: 0\r\n\r\n",
                )
                .await
                .unwrap();
        });
        let client = Client::builder()
            .no_proxy()
            .proxy(proxy)
            .http1_only()
            .build()
            .unwrap();
        let url = Url::parse("https://example.invalid/socket").unwrap();
        assert!(
            tokio::time::timeout(Duration::from_secs(3), upgrade(&client, url))
                .await
                .unwrap()
                .is_err()
        );
        tokio::time::timeout(Duration::from_secs(3), server)
            .await
            .unwrap()
            .unwrap();
    }
}
