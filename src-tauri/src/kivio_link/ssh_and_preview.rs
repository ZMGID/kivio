//! Desktop SSH Environment Gateway (`ssh -N -L` + remote `kivio up` bootstrap/reuse
//! tracking `managed` vs `external` ownership) & Desktop Remote `localhost` SOCKS5 /
//! Port-Forward Preview Loopback Tunnel (verifying local OS user UID via `/usr/sbin/lsof`
//! on macOS and `/proc/net/tcp` on Linux, tunnelling over `/api/v1/preview/tunnel`, and
//! NEVER falling back to local `localhost`!).

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::ws::{Message as AxumWsMessage, WebSocket};
use futures::{SinkExt, StreamExt};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_tungstenite::tungstenite::{client::IntoClientRequest, Message as WsMessage};
use tokio_util::sync::CancellationToken;
use ts_rs::TS;
use uuid::Uuid;

pub const PORT_REFUSED_HEADER: &str = "x-kivio-tunnel-port-refused";
pub const LEGACY_PORT_REFUSED_HEADER: &str = "x-t3-tunnel-port-refused";

const SOCKS5_VERSION: u8 = 5;
const SOCKS5_CMD_CONNECT: u8 = 1;
const SOCKS5_REPLY_SUCCEEDED: u8 = 0;
const SOCKS5_REPLY_FAILURE: u8 = 1;
const SOCKS5_REPLY_NOT_ALLOWED: u8 = 2;
const SOCKS5_REPLY_CMD_NOT_SUPPORTED: u8 = 7;
const SOCKS5_REPLY_ATYP_NOT_SUPPORTED: u8 = 8;
const MAX_FORWARD_CONNECTIONS: usize = 64;

// ============================================================================
// 1. OS User UID Loopback Socket Ownership Verification (macOS `lsof` & Linux `/proc/net/tcp`)
// ============================================================================

pub fn parse_linux_proc_net_owner(
    tables: &[&str],
    client: SocketAddr,
    listener: SocketAddr,
) -> Option<u32> {
    fn hex_endpoints(addr: SocketAddr) -> Vec<String> {
        let hex_port = format!("{:04X}", addr.port());
        match addr.ip() {
            IpAddr::V4(v4) => {
                let o = v4.octets();
                let le = format!("{:02X}{:02X}{:02X}{:02X}", o[3], o[2], o[1], o[0]);
                vec![
                    format!("{le}:{hex_port}"),
                    format!("0000000000000000FFFF0000{le}:{hex_port}"),
                ]
            }
            IpAddr::V6(v6) => {
                if let Some(v4) = v6.to_ipv4_mapped() {
                    let o = v4.octets();
                    let le = format!("{:02X}{:02X}{:02X}{:02X}", o[3], o[2], o[1], o[0]);
                    return vec![
                        format!("{le}:{hex_port}"),
                        format!("0000000000000000FFFF0000{le}:{hex_port}"),
                    ];
                }
                let raw = v6.octets();
                let mut hex = String::with_capacity(32);
                for word in raw.chunks_exact(4) {
                    hex.push_str(&format!(
                        "{:02X}{:02X}{:02X}{:02X}",
                        word[3], word[2], word[1], word[0]
                    ));
                }
                vec![format!("{hex}:{hex_port}")]
            }
        }
    }

    let client_ends = hex_endpoints(client);
    let listener_ends = hex_endpoints(listener);
    for table in tables {
        for line in table.lines().skip(1) {
            let cols: Vec<&str> = line.split_whitespace().collect();
            if cols.len() >= 8 {
                let local = cols[1].to_ascii_uppercase();
                let remote = cols[2].to_ascii_uppercase();
                if client_ends.contains(&local) && listener_ends.contains(&remote) {
                    return cols[7].parse::<u32>().ok();
                }
            }
        }
    }
    None
}

pub fn parse_macos_lsof_owner(output: &str, client: SocketAddr, listener: SocketAddr) -> Option<u32> {
    let plain_ip = |ip: IpAddr| match ip {
        IpAddr::V6(v6) => v6
            .to_ipv4_mapped()
            .map_or_else(|| format!("[{v6}]"), |v4| v4.to_string()),
        IpAddr::V4(v4) => v4.to_string(),
    };
    let expected = format!(
        "n{}:{}->{}:{}",
        plain_ip(client.ip()),
        client.port(),
        plain_ip(listener.ip()),
        listener.port()
    );
    let mut current_uid = None;
    for raw in output.lines() {
        let line = raw.trim();
        if line.starts_with('p') {
            current_uid = None;
        } else if let Some(uid_str) = line.strip_prefix('u') {
            current_uid = uid_str.parse::<u32>().ok();
        } else if line == expected {
            return current_uid;
        }
    }
    None
}

pub async fn verify_local_os_user_socket_owner(client: SocketAddr, listener: SocketAddr) -> bool {
    #[cfg(target_os = "macos")]
    {
        let current_uid = unsafe { libc::geteuid() };
        let plain_client_ip = match client.ip() {
            IpAddr::V6(v6) => v6
                .to_ipv4_mapped()
                .map_or_else(|| v6.to_string(), |v4| v4.to_string()),
            IpAddr::V4(v4) => v4.to_string(),
        };
        let target_arg = format!("-iTCP@{plain_client_ip}:{}", client.port());
        let Ok(Ok(out)) = tokio::time::timeout(
            Duration::from_secs(5),
            tokio::process::Command::new("/usr/sbin/lsof")
                .args(["-nP", &target_arg, "-F", "un"])
                .stdin(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .output(),
        )
        .await
        else {
            return false;
        };
        let text = String::from_utf8_lossy(&out.stdout);
        return parse_macos_lsof_owner(&text, client, listener) == Some(current_uid);
    }

    #[cfg(target_os = "linux")]
    {
        let current_uid = unsafe { libc::geteuid() };
        let t4 = tokio::fs::read_to_string("/proc/net/tcp")
            .await
            .unwrap_or_default();
        let t6 = tokio::fs::read_to_string("/proc/net/tcp6")
            .await
            .unwrap_or_default();
        return parse_linux_proc_net_owner(&[&t4, &t6], client, listener) == Some(current_uid);
    }

    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        let _ = (client, listener);
        true
    }
}

// ============================================================================
// 2. Host `/api/v1/preview/tunnel` TCP <-> WebSocket Bridge
// ============================================================================

/// Connects to `127.0.0.1:<port>` (or `[::1]:<port>`) on the host BEFORE WS upgrade so
/// `ConnectionRefused` can return `502` with `X-Kivio-Tunnel-Port-Refused: 1`.
pub async fn dial_host_preview_loopback(port: u16) -> Result<TcpStream, std::io::Error> {
    match tokio::time::timeout(
        Duration::from_secs(3),
        TcpStream::connect((Ipv4Addr::LOCALHOST, port)),
    )
    .await
    {
        Ok(Ok(stream)) => Ok(stream),
        Ok(Err(err_v4)) => match tokio::time::timeout(
            Duration::from_secs(2),
            TcpStream::connect((Ipv6Addr::LOCALHOST, port)),
        )
        .await
        {
            Ok(Ok(stream)) => Ok(stream),
            _ => Err(err_v4),
        },
        Err(_) => Err(std::io::Error::new(
            std::io::ErrorKind::TimedOut,
            "connect to host loopback timed out",
        )),
    }
}

pub async fn pump_axum_preview_ws(mut ws: WebSocket, tcp: TcpStream) {
    let (mut tcp_read, mut tcp_write) = tcp.into_split();
    let mut buf = vec![0u8; 32 * 1024];
    loop {
        tokio::select! {
            read_res = tcp_read.read(&mut buf) => match read_res {
                Ok(0) | Err(_) => {
                    let _ = ws.send(AxumWsMessage::Close(None)).await;
                    break;
                }
                Ok(n) => {
                    if ws.send(AxumWsMessage::Binary(buf[..n].to_vec().into())).await.is_err() {
                        break;
                    }
                }
            },
            ws_msg = ws.recv() => match ws_msg {
                Some(Ok(AxumWsMessage::Binary(bytes))) => {
                    if tcp_write.write_all(&bytes).await.is_err() {
                        break;
                    }
                }
                Some(Ok(AxumWsMessage::Text(text))) => {
                    if tcp_write.write_all(text.as_bytes()).await.is_err() {
                        break;
                    }
                }
                Some(Ok(AxumWsMessage::Ping(_) | AxumWsMessage::Pong(_))) => {}
                _ => break,
            }
        }
    }
}

// ============================================================================
// 3. Desktop Remote `localhost` SOCKS5 & Port-Forward Preview Loopback Tunnel
// ============================================================================

fn socks5_reply(code: u8) -> [u8; 10] {
    [SOCKS5_VERSION, code, 0, 1, 0, 0, 0, 0, 0, 0]
}

pub fn is_loopback_target_host(host: &str) -> bool {
    let trimmed = host.trim().trim_end_matches('.').to_ascii_lowercase();
    let bare = trimmed
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(&trimmed);
    if bare == "localhost" || bare.ends_with(".localhost") {
        return true;
    }
    bare.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

#[derive(Debug, Eq, PartialEq)]
pub enum Socks5ConnectTarget {
    LoopbackPort(u16),
    Refused(u8),
}

async fn read_socks5_loopback_connect(stream: &mut TcpStream) -> std::io::Result<Option<Socks5ConnectTarget>> {
    let mut hdr = [0u8; 2];
    stream.read_exact(&mut hdr).await?;
    if hdr[0] != SOCKS5_VERSION {
        let _ = stream.write_all(&[SOCKS5_VERSION, 0xff]).await;
        return Ok(None);
    }
    let nmethods = hdr[1] as usize;
    let mut methods = vec![0u8; nmethods];
    stream.read_exact(&mut methods).await?;
    if !methods.contains(&0) {
        let _ = stream.write_all(&[SOCKS5_VERSION, 0xff]).await;
        return Ok(None);
    }
    stream.write_all(&[SOCKS5_VERSION, 0]).await?;

    let mut req_head = [0u8; 4];
    stream.read_exact(&mut req_head).await?;
    if req_head[0] != SOCKS5_VERSION || req_head[1] != SOCKS5_CMD_CONNECT {
        return Ok(Some(Socks5ConnectTarget::Refused(
            SOCKS5_REPLY_CMD_NOT_SUPPORTED,
        )));
    }
    let is_loopback = match req_head[3] {
        1 => {
            let mut v4 = [0u8; 4];
            stream.read_exact(&mut v4).await?;
            Ipv4Addr::from(v4).is_loopback()
        }
        4 => {
            let mut v6 = [0u8; 16];
            stream.read_exact(&mut v6).await?;
            Ipv6Addr::from(v6).is_loopback()
        }
        3 => {
            let mut len = [0u8; 1];
            stream.read_exact(&mut len).await?;
            let mut domain = vec![0u8; len[0] as usize];
            stream.read_exact(&mut domain).await?;
            let host = String::from_utf8_lossy(&domain);
            is_loopback_target_host(&host)
        }
        _ => {
            return Ok(Some(Socks5ConnectTarget::Refused(
                SOCKS5_REPLY_ATYP_NOT_SUPPORTED,
            )));
        }
    };
    let mut port_buf = [0u8; 2];
    stream.read_exact(&mut port_buf).await?;
    let port = u16::from_be_bytes(port_buf);
    if !is_loopback || port == 0 {
        return Ok(Some(Socks5ConnectTarget::Refused(
            SOCKS5_REPLY_NOT_ALLOWED,
        )));
    }
    Ok(Some(Socks5ConnectTarget::LoopbackPort(port)))
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(rename_all = "camelCase")]
pub struct PreviewTunnelInfo {
    pub tunnel_id: String,
    pub environment_id: String,
    pub mode: String, // "socks5" | "port_forward"
    pub local_port: u16,
    #[serde(default)]
    pub remote_port: u16,
    pub local_url: String,
    pub local_socks_addr: String,
    #[serde(default)]
    pub active_connections: usize,
    pub created_at: i64,
}

#[derive(Clone, Debug)]
pub struct RemotePreviewDialConfig {
    /// Full WS endpoint of the remote environment's `/api/v1/preview/tunnel`
    /// (e.g. `ws://192.168.1.50:3773/api/v1/preview/tunnel` or `wss://.../t/<envId>/api/v1/preview/tunnel`).
    pub preview_ws_url: String,
    pub bearer_token: Option<String>,
    pub dpop_token: Option<String>,
    pub cookie: Option<String>,
}

struct RunningPreviewTunnel {
    info: PreviewTunnelInfo,
    cancel: CancellationToken,
    task: tokio::task::JoinHandle<()>,
}

pub struct PreviewTunnelManager {
    tunnels: Mutex<HashMap<String, RunningPreviewTunnel>>,
}

impl Default for PreviewTunnelManager {
    fn default() -> Self {
        Self {
            tunnels: Mutex::new(HashMap::new()),
        }
    }
}

impl PreviewTunnelManager {
    pub fn list(&self) -> Vec<PreviewTunnelInfo> {
        let mut items: Vec<_> = self
            .tunnels
            .lock()
            .values()
            .map(|t| t.info.clone())
            .collect();
        items.sort_by(|a, b| a.tunnel_id.cmp(&b.tunnel_id));
        items
    }

    pub async fn close(&self, tunnel_id: &str) -> bool {
        let removed = self.tunnels.lock().remove(tunnel_id);
        if let Some(running) = removed {
            running.cancel.cancel();
            running.task.abort();
            let _ = running.task.await;
            true
        } else {
            false
        }
    }

    pub fn shutdown_all(&self) {
        let entries: Vec<_> = self.tunnels.lock().drain().collect();
        for (_, running) in entries {
            running.cancel.cancel();
            running.task.abort();
        }
    }

    /// Starts a local SOCKS5 loopback proxy for `environment_id` that routes ONLY loopback
    /// targets (`localhost`, `127.0.0.1`, `::1`) from the current OS user UID to the remote
    /// host's `/api/v1/preview/tunnel?port=<port>`, NEVER falling back to local `localhost`!
    pub async fn open_socks5_tunnel(
        &self,
        environment_id: String,
        preferred_local_port: Option<u16>,
        dial: RemotePreviewDialConfig,
    ) -> Result<PreviewTunnelInfo, String> {
        let bind_port = preferred_local_port.unwrap_or(0);
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, bind_port))
            .await
            .map_err(|e| format!("bind local SOCKS5 preview listener: {e}"))?;
        let local_addr = listener.local_addr().map_err(|e| e.to_string())?;
        let tunnel_id = format!("socks5-{environment_id}-{}", local_addr.port());
        let info = PreviewTunnelInfo {
            tunnel_id: tunnel_id.clone(),
            environment_id,
            mode: "socks5".into(),
            local_port: local_addr.port(),
            remote_port: 0,
            local_url: format!("socks5://127.0.0.1:{}", local_addr.port()),
            local_socks_addr: format!("127.0.0.1:{}", local_addr.port()),
            active_connections: 0,
            created_at: chrono::Utc::now().timestamp_millis(),
        };

        let cancel = CancellationToken::new();
        let cancel_loop = cancel.clone();
        let task = tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = cancel_loop.cancelled() => break,
                    accepted = listener.accept() => {
                        let Ok((mut tcp, peer_addr)) = accepted else { continue };
                        let dial_cfg = dial.clone();
                        tokio::spawn(async move {
                            if !verify_local_os_user_socket_owner(peer_addr, local_addr).await {
                                let _ = tcp.write_all(&[SOCKS5_VERSION, 0xff]).await;
                                return;
                            }
                            let Ok(Some(target)) = tokio::time::timeout(
                                Duration::from_secs(5),
                                read_socks5_loopback_connect(&mut tcp),
                            ).await.unwrap_or(Ok(None)) else {
                                return;
                            };
                            let port = match target {
                                Socks5ConnectTarget::LoopbackPort(p) => p,
                                Socks5ConnectTarget::Refused(code) => {
                                    let _ = tcp.write_all(&socks5_reply(code)).await;
                                    return;
                                }
                            };
                            match dial_remote_preview_ws(&dial_cfg, port).await {
                                Ok(ws) => {
                                    if tcp.write_all(&socks5_reply(SOCKS5_REPLY_SUCCEEDED)).await.is_ok() {
                                        pump_client_tcp_and_ws(tcp, ws).await;
                                    }
                                }
                                Err(_) => {
                                    // Strictly refuse — NEVER fall back to local machine's localhost!
                                    let _ = tcp.write_all(&socks5_reply(SOCKS5_REPLY_FAILURE)).await;
                                }
                            }
                        });
                    }
                }
            }
        });

        self.tunnels.lock().insert(
            tunnel_id,
            RunningPreviewTunnel {
                info: info.clone(),
                cancel,
                task,
            },
        );
        Ok(info)
    }

    /// Starts a dedicated local TCP port forward `127.0.0.1:<localPort>` -> remote `localhost:<remotePort>`
    /// (verifying local OS user UID and ensuring no IPv6 `[::1]` collision or same-machine loop!).
    pub async fn open_port_forward(
        &self,
        environment_id: String,
        remote_port: u16,
        preferred_local_port: Option<u16>,
        dial: RemotePreviewDialConfig,
    ) -> Result<PreviewTunnelInfo, String> {
        if remote_port == 0 {
            return Err("remotePort must be between 1 and 65535".into());
        }
        // Same-machine loopback loop prevention probe: bind a temporary nonce probe port here
        // and verify the remote environment doesn't reach OUR probe listener!
        if probes_same_machine_loopback(&dial).await? {
            return Err(format!(
                "Environment {environment_id} runs on this computer; localhost:{remote_port} already reaches it directly."
            ));
        }

        let desired = preferred_local_port.unwrap_or(remote_port);
        let listener = match bind_loopback_avoiding_ipv6_collision(desired).await {
            Ok(l) => l,
            Err(_) if preferred_local_port.is_none() => {
                bind_loopback_avoiding_ipv6_collision(0).await?
            }
            Err(e) => return Err(e),
        };
        let local_addr = listener.local_addr().map_err(|e| e.to_string())?;
        let tunnel_id = format!("fwd-{environment_id}-{remote_port}");
        // Replace existing forward for same key if present
        let _ = self.close(&tunnel_id).await;

        let info = PreviewTunnelInfo {
            tunnel_id: tunnel_id.clone(),
            environment_id,
            mode: "port_forward".into(),
            local_port: local_addr.port(),
            remote_port,
            local_url: format!("http://localhost:{}", local_addr.port()),
            local_socks_addr: format!("127.0.0.1:{}", local_addr.port()),
            active_connections: 0,
            created_at: chrono::Utc::now().timestamp_millis(),
        };

        let cancel = CancellationToken::new();
        let cancel_loop = cancel.clone();
        let active_conns = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let task = tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = cancel_loop.cancelled() => break,
                    accepted = listener.accept() => {
                        let Ok((tcp, peer_addr)) = accepted else { continue };
                        if active_conns.load(std::sync::atomic::Ordering::Relaxed) >= MAX_FORWARD_CONNECTIONS {
                            drop(tcp);
                            continue;
                        }
                        let active = Arc::clone(&active_conns);
                        active.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        let dial_cfg = dial.clone();
                        tokio::spawn(async move {
                            struct Guard(Arc<std::sync::atomic::AtomicUsize>);
                            impl Drop for Guard {
                                fn drop(&mut self) {
                                    self.0.fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
                                }
                            }
                            let _g = Guard(active);
                            if !verify_local_os_user_socket_owner(peer_addr, local_addr).await {
                                return;
                            }
                            if let Ok(ws) = dial_remote_preview_ws(&dial_cfg, remote_port).await {
                                pump_client_tcp_and_ws(tcp, ws).await;
                            }
                        });
                    }
                }
            }
        });

        self.tunnels.lock().insert(
            tunnel_id,
            RunningPreviewTunnel {
                info: info.clone(),
                cancel,
                task,
            },
        );
        Ok(info)
    }
}

async fn bind_loopback_avoiding_ipv6_collision(port: u16) -> Result<TcpListener, String> {
    for _ in 0..8 {
        let v4 = TcpListener::bind((Ipv4Addr::LOCALHOST, port))
            .await
            .map_err(|e| format!("bind 127.0.0.1:{port}: {e}"))?;
        let actual_port = v4.local_addr().map_err(|e| e.to_string())?.port();
        // Verify no local IPv6 `[::1]:actual_port` server is already answering `localhost`!
        if TcpListener::bind((Ipv6Addr::LOCALHOST, actual_port))
            .await
            .is_ok()
        {
            return Ok(v4);
        }
        if port != 0 {
            return Err(format!(
                "Port {actual_port} is already bound on IPv6 [::1] on this machine"
            ));
        }
    }
    Err("Could not find an ephemeral loopback port free on both IPv4 and IPv6".into())
}

enum PreviewDialFailure {
    PortRefusedOnRemote,
    TunnelError(String),
}

async fn dial_remote_preview_ws(
    cfg: &RemotePreviewDialConfig,
    remote_port: u16,
) -> Result<
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<TcpStream>>,
    PreviewDialFailure,
> {
    let sep = if cfg.preview_ws_url.contains('?') {
        '&'
    } else {
        '?'
    };
    let full_url = format!("{}{}port={remote_port}", cfg.preview_ws_url, sep);
    let mut req = full_url
        .as_str()
        .into_client_request()
        .map_err(|e| PreviewDialFailure::TunnelError(e.to_string()))?;

    if let Some(bearer) = &cfg.bearer_token {
        if let Ok(v) = axum::http::HeaderValue::from_str(&format!("Bearer {bearer}")) {
            req.headers_mut().insert("authorization", v);
        }
    } else if let Some(dpop_tok) = &cfg.dpop_token {
        if let Ok(v) = axum::http::HeaderValue::from_str(&format!("DPoP {dpop_tok}")) {
            req.headers_mut().insert("authorization", v);
        }
    }
    if let Some(cookie) = &cfg.cookie {
        if let Ok(v) = axum::http::HeaderValue::from_str(cookie) {
            req.headers_mut().insert("cookie", v);
        }
    }

    match tokio::time::timeout(
        Duration::from_secs(10),
        tokio_tungstenite::connect_async(req),
    )
    .await
    {
        Ok(Ok((ws, _))) => Ok(ws),
        Ok(Err(tokio_tungstenite::tungstenite::Error::Http(resp))) => {
            if resp.headers().contains_key(PORT_REFUSED_HEADER)
                || resp.headers().contains_key(LEGACY_PORT_REFUSED_HEADER)
            {
                Err(PreviewDialFailure::PortRefusedOnRemote)
            } else {
                Err(PreviewDialFailure::TunnelError(format!(
                    "preview tunnel HTTP {}",
                    resp.status()
                )))
            }
        }
        Ok(Err(err)) => Err(PreviewDialFailure::TunnelError(err.to_string())),
        Err(_) => Err(PreviewDialFailure::TunnelError("preview tunnel connect timeout".into())),
    }
}

async fn probes_same_machine_loopback(cfg: &RemotePreviewDialConfig) -> Result<bool, String> {
    let probe_listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .await
        .map_err(|e| e.to_string())?;
    let probe_port = probe_listener.local_addr().map_err(|e| e.to_string())?.port();
    let nonce = Uuid::new_v4().to_string();
    let expected = nonce.clone();

    let (arrived_tx, arrived_rx) = tokio::sync::oneshot::channel::<bool>();
    tokio::spawn(async move {
        if let Ok(Ok((mut sock, _))) =
            tokio::time::timeout(Duration::from_secs(3), probe_listener.accept()).await
        {
            let mut buf = vec![0u8; expected.len()];
            if sock.read_exact(&mut buf).await.is_ok() && buf == expected.as_bytes() {
                let _ = arrived_tx.send(true);
                return;
            }
        }
        let _ = arrived_tx.send(false);
    });

    match dial_remote_preview_ws(cfg, probe_port).await {
        Err(PreviewDialFailure::PortRefusedOnRemote) => Ok(false),
        Err(PreviewDialFailure::TunnelError(e)) => Err(format!(
            "Cannot verify remote preview tunnel reachability: {e}"
        )),
        Ok(mut ws) => {
            let _ = ws
                .send(WsMessage::Binary(nonce.into_bytes().into()))
                .await;
            let same = tokio::time::timeout(Duration::from_secs(2), arrived_rx)
                .await
                .ok()
                .and_then(Result::ok)
                .unwrap_or(false);
            let _ = ws.close(None).await;
            Ok(same)
        }
    }
}

async fn pump_client_tcp_and_ws(
    tcp: TcpStream,
    ws: tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<TcpStream>>,
) {
    let (mut tcp_read, mut tcp_write) = tcp.into_split();
    let (mut ws_sink, mut ws_source) = ws.split();
    let mut buf = vec![0u8; 32 * 1024];

    loop {
        tokio::select! {
            read_res = tcp_read.read(&mut buf) => match read_res {
                Ok(0) | Err(_) => {
                    let _ = ws_sink.send(WsMessage::Close(None)).await;
                    break;
                }
                Ok(n) => {
                    if ws_sink.send(WsMessage::Binary(buf[..n].to_vec().into())).await.is_err() {
                        break;
                    }
                }
            },
            ws_msg = ws_source.next() => match ws_msg {
                Some(Ok(WsMessage::Binary(bytes))) => {
                    if tcp_write.write_all(&bytes).await.is_err() {
                        break;
                    }
                }
                Some(Ok(WsMessage::Text(text))) => {
                    if tcp_write.write_all(text.as_bytes()).await.is_err() {
                        break;
                    }
                }
                Some(Ok(WsMessage::Ping(_) | WsMessage::Pong(_))) => {}
                _ => break,
            }
        }
    }
}

// ============================================================================
// 4. Desktop SSH Environment Gateway (`SshEnvironmentManager`)
// ============================================================================

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DesktopSshEnvironmentTarget {
    #[serde(alias = "hostname")]
    pub host: String,
    #[serde(default, alias = "username", skip_serializing_if = "Option::is_none")]
    pub user: Option<String>,
    #[serde(default, alias = "port", skip_serializing_if = "Option::is_none")]
    pub ssh_port: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_port: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identity_file: Option<String>,
    #[serde(
        default,
        alias = "remoteKivioPath",
        alias = "remote_kivio_path",
        skip_serializing_if = "Option::is_none"
    )]
    pub remote_kivio_bin: Option<String>,
    #[serde(default, alias = "alias", skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DesktopSshEnvironmentConnection {
    pub connection_id: String,
    pub target: DesktopSshEnvironmentTarget,
    pub environment_id: String,
    pub label: String,
    pub ownership: String, // "managed" | "external"
    pub local_port: u16,
    pub remote_port: u16,
    pub http_base_url: String,
    pub ws_base_url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pairing_code: Option<String>,
}

struct ActiveSshTunnel {
    info: DesktopSshEnvironmentConnection,
    child: tokio::process::Child,
}

pub struct SshEnvironmentManager {
    connections: tokio::sync::Mutex<HashMap<String, ActiveSshTunnel>>,
}

impl Default for SshEnvironmentManager {
    fn default() -> Self {
        Self {
            connections: tokio::sync::Mutex::new(HashMap::new()),
        }
    }
}

impl SshEnvironmentManager {
    pub async fn list(&self) -> Vec<DesktopSshEnvironmentConnection> {
        let mut guard = self.connections.lock().await;
        guard.retain(|_, entry| entry.child.try_wait().ok().flatten().is_none());
        let mut list: Vec<_> = guard.values().map(|e| e.info.clone()).collect();
        list.sort_by(|a, b| a.connection_id.cmp(&b.connection_id));
        list
    }

    pub async fn disconnect(&self, connection_id: &str) -> bool {
        let removed = self.connections.lock().await.remove(connection_id);
        if let Some(mut entry) = removed {
            let _ = entry.child.kill().await;
            let _ = entry.child.wait().await;
            true
        } else {
            false
        }
    }

    pub async fn shutdown_all(&self) {
        let drained: Vec<_> = self.connections.lock().await.drain().collect();
        for (_, mut entry) in drained {
            let _ = entry.child.kill().await;
            let _ = entry.child.wait().await;
        }
    }

    pub async fn connect(
        &self,
        target: DesktopSshEnvironmentTarget,
    ) -> Result<DesktopSshEnvironmentConnection, String> {
        let host = target.host.trim();
        if host.is_empty()
            || host.starts_with('-')
            || host.bytes().any(|b| b.is_ascii_whitespace() || b == b'\0')
        {
            return Err("Invalid SSH target host".into());
        }
        if let Some(user) = target.user.as_deref() {
            if user.starts_with('-') || user.bytes().any(|b| b.is_ascii_whitespace() || b == b'\0')
            {
                return Err("Invalid SSH username".into());
            }
        }

        let destination = match target.user.as_deref().map(str::trim).filter(|u| !u.is_empty()) {
            Some(user) => format!("{user}@{host}"),
            None => host.to_owned(),
        };
        let remote_port = target.remote_port.unwrap_or(3773);
        let remote_bin = target
            .remote_kivio_bin
            .as_deref()
            .map(str::trim)
            .filter(|b| !b.is_empty())
            .unwrap_or("kivio");

        let mut base_args: Vec<String> = vec![
            "-o".into(),
            "BatchMode=yes".into(),
            "-o".into(),
            "ConnectTimeout=15".into(),
            "-o".into(),
            "ServerAliveInterval=15".into(),
            "-o".into(),
            "ServerAliveCountMax=3".into(),
        ];
        if let Some(port) = target.ssh_port {
            base_args.push("-p".into());
            base_args.push(port.to_string());
        }
        if let Some(id_file) = target
            .identity_file
            .as_deref()
            .map(str::trim)
            .filter(|p| !p.is_empty())
        {
            if !PathBuf::from(id_file).exists() {
                return Err(format!("SSH identity file does not exist: {id_file}"));
            }
            base_args.push("-i".into());
            base_args.push(id_file.to_owned());
        }

        // 1. Probe remote host: reuse existing `kivio` (`external`) or bootstrap `kivio up` (`managed`)
        let quoted_bin = shell_single_quote(remote_bin);
        let remote_script = format!(
            "set -e; \
             if curl -fsS --max-time 2 http://127.0.0.1:{remote_port}/api/v1/descriptor >/dev/null 2>&1; then \
               OWNERSHIP='external'; \
             else \
               nohup {quoted_bin} up --port {remote_port} >/tmp/kivio-ssh-up-{remote_port}.log 2>&1 </dev/null & \
               OWNERSHIP='managed'; \
               i=0; while [ $i -lt 50 ]; do \
                 if curl -fsS --max-time 1 http://127.0.0.1:{remote_port}/api/v1/descriptor >/dev/null 2>&1; then break; fi; \
                 sleep 0.2; i=$((i+1)); \
               done; \
             fi; \
             PAIR_OUT=$({quoted_bin} pair --url http://127.0.0.1:{remote_port} --json 2>/dev/null || echo '{{}}'); \
             printf '{{\"ownership\":\"%s\",\"pair\":%s}}\\n' \"$OWNERSHIP\" \"$PAIR_OUT\""
        );

        let mut bootstrap_cmd = tokio::process::Command::new("ssh");
        bootstrap_cmd
            .args(&base_args)
            .arg("--")
            .arg(&destination)
            .arg(&remote_script)
            .stdin(std::process::Stdio::null());
        let boot_out = tokio::time::timeout(Duration::from_secs(30), bootstrap_cmd.output())
            .await
            .map_err(|_| "SSH remote bootstrap timed out".to_owned())?
            .map_err(|e| format!("failed to spawn ssh: {e}"))?;
        if !boot_out.status.success() {
            let stderr = String::from_utf8_lossy(&boot_out.stderr);
            return Err(format!("SSH remote bootstrap failed: {}", stderr.trim()));
        }
        let boot_stdout = String::from_utf8_lossy(&boot_out.stdout);
        let last_line = boot_stdout
            .lines()
            .rev()
            .find(|l| l.trim().starts_with('{'))
            .unwrap_or("{}");
        let boot_json: Value = serde_json::from_str(last_line).unwrap_or_default();
        let ownership = boot_json
            .get("ownership")
            .and_then(Value::as_str)
            .unwrap_or("external")
            .to_owned();
        let pairing_code = boot_json
            .get("pair")
            .and_then(|p| p.get("code").or_else(|| p.get("credential")))
            .and_then(Value::as_str)
            .map(str::to_owned);

        // 2. Pick an unused local loopback port and start `ssh -N -L`
        let temp_listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .await
            .map_err(|e| format!("allocate local SSH forward port: {e}"))?;
        let local_port = temp_listener
            .local_addr()
            .map_err(|e| e.to_string())?
            .port();
        drop(temp_listener);

        let mut forward_cmd = tokio::process::Command::new("ssh");
        forward_cmd
            .args(&base_args)
            .args([
                "-N",
                "-o",
                "ExitOnForwardFailure=yes",
                "-L",
                &format!("127.0.0.1:{local_port}:127.0.0.1:{remote_port}"),
                "--",
                &destination,
            ])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true);

        let mut child = forward_cmd
            .spawn()
            .map_err(|e| format!("spawn ssh port-forward: {e}"))?;

        // 3. Wait for `/api/v1/descriptor` through the forwarded local port
        let client = reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(2))
            .build()
            .map_err(|e| e.to_string())?;
        let http_base_url = format!("http://127.0.0.1:{local_port}");
        let ws_base_url = format!("ws://127.0.0.1:{local_port}");
        let mut descriptor_json: Option<Value> = None;
        for _ in 0..40 {
            if let Ok(Some(status)) = child.try_wait() {
                return Err(format!("SSH port-forward exited early ({status})"));
            }
            if let Ok(resp) = client
                .get(format!("{http_base_url}/api/v1/descriptor"))
                .send()
                .await
            {
                if resp.status().is_success() {
                    if let Ok(val) = resp.json::<Value>().await {
                        descriptor_json = Some(val);
                        break;
                    }
                }
            }
            tokio::time::sleep(Duration::from_millis(150)).await;
        }
        let Some(desc) = descriptor_json else {
            let _ = child.kill().await;
            return Err("Timed out waiting for remote Kivio descriptor over SSH tunnel".into());
        };

        let environment_id = desc
            .get("environmentId")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let label = target
            .label
            .clone()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| desc.get("label").and_then(Value::as_str).map(str::to_owned))
            .unwrap_or_else(|| destination.clone());
        let connection_id = format!("ssh-{}-{remote_port}", Uuid::new_v4());

        let info = DesktopSshEnvironmentConnection {
            connection_id: connection_id.clone(),
            target,
            environment_id,
            label,
            ownership,
            local_port,
            remote_port,
            http_base_url,
            ws_base_url,
            pairing_code,
        };
        self.connections
            .lock()
            .await
            .insert(connection_id, ActiveSshTunnel { info: info.clone(), child });
        Ok(info)
    }
}

fn shell_single_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn socket_owner_parsers_match_macos_lsof_and_linux_proc_net_tcp() {
        let client: SocketAddr = "127.0.0.1:54321".parse().unwrap();
        let listener: SocketAddr = "127.0.0.1:9999".parse().unwrap();

        let lsof_out = "p1234\nu501\nn127.0.0.1:54321->127.0.0.1:9999\n";
        assert_eq!(parse_macos_lsof_owner(lsof_out, client, listener), Some(501));

        // 127.0.0.1 in little-endian hex = 0100007F; 54321 = D431; 9999 = 270F
        let proc_tcp = "\
  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode
   0: 0100007F:D431 0100007F:270F 01 00000000:00000000 00:00000000 00000000  1000        0 12345 1 0000000000000000 20 4 30 10 -1\n";
        assert_eq!(
            parse_linux_proc_net_owner(&[proc_tcp], client, listener),
            Some(1000)
        );
    }

    #[tokio::test]
    async fn socks5_preview_tunnel_verifies_uid_routes_remote_loopback_and_never_falls_back_locally() {
        // 1. Start a simulated "remote host" TCP service on a port + a simulated `/api/v1/preview/tunnel` WS server!
        let remote_web_app = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let remote_app_port = remote_web_app.local_addr().unwrap().port();
        tokio::spawn(async move {
            while let Ok((mut s, _)) = remote_web_app.accept().await {
                let mut buf = [0u8; 64];
                let n = s.read(&mut buf).await.unwrap_or(0);
                let reply = format!("REMOTE_OK:{}", String::from_utf8_lossy(&buf[..n]));
                let _ = s.write_all(reply.as_bytes()).await;
            }
        });

        // Also bind a LOCAL trap listener on another port to prove SOCKS5 NEVER falls back to local localhost when remote fails!
        let local_trap = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let local_trap_port = local_trap.local_addr().unwrap().port();
        tokio::spawn(async move {
            while let Ok((mut s, _)) = local_trap.accept().await {
                let _ = s.write_all(b"LOCAL_TRAP_SHOULD_NEVER_BE_REACHED").await;
            }
        });

        // Simulated remote `/api/v1/preview/tunnel` Axum server:
        // allows ONLY `remote_app_port`, refuses `local_trap_port` (simulating remote port closed while local port is open!)
        let ws_router = axum::Router::new().route(
            "/api/v1/preview/tunnel",
            axum::routing::get(
                move |axum::extract::Query(q): axum::extract::Query<HashMap<String, String>>,
                      ws: axum::extract::ws::WebSocketUpgrade| async move {
                    let port: u16 = q
                        .get("port")
                        .and_then(|p| p.parse().ok())
                        .unwrap_or(0);
                    if port != remote_app_port {
                        return (
                            axum::http::StatusCode::BAD_GATEWAY,
                            [(PORT_REFUSED_HEADER, "1")],
                            "refused",
                        )
                            .into_response();
                    }
                    use axum::response::IntoResponse;
                    let tcp = dial_host_preview_loopback(port).await.unwrap();
                    ws.on_upgrade(move |socket| pump_axum_preview_ws(socket, tcp))
                },
            ),
        );
        let ws_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let ws_addr = ws_listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(ws_listener, ws_router).await;
        });

        let mgr = PreviewTunnelManager::default();
        let info = mgr
            .open_socks5_tunnel(
                "env-remote".into(),
                None,
                RemotePreviewDialConfig {
                    preview_ws_url: format!("ws://{ws_addr}/api/v1/preview/tunnel"),
                    bearer_token: Some("tok".into()),
                    dpop_token: None,
                    cookie: None,
                },
            )
            .await
            .unwrap();

        // Case A: SOCKS5 CONNECT to `localhost:<remote_app_port>` -> succeeds via WS tunnel!
        {
            let mut client = TcpStream::connect(("127.0.0.1", info.local_port))
                .await
                .unwrap();
            client.write_all(&[5, 1, 0]).await.unwrap();
            let mut greet = [0u8; 2];
            client.read_exact(&mut greet).await.unwrap();
            assert_eq!(greet, [5, 0]);

            let domain = b"localhost";
            let mut req = vec![5, 1, 0, 3, domain.len() as u8];
            req.extend_from_slice(domain);
            req.extend_from_slice(&remote_app_port.to_be_bytes());
            client.write_all(&req).await.unwrap();

            let mut reply = [0u8; 10];
            client.read_exact(&mut reply).await.unwrap();
            assert_eq!(reply[1], SOCKS5_REPLY_SUCCEEDED);

            client.write_all(b"ping").await.unwrap();
            let mut out = [0u8; 32];
            let n = client.read(&mut out).await.unwrap();
            assert_eq!(&out[..n], b"REMOTE_OK:ping");
        }

        // Case B: Non-loopback target (`example.com:80`) -> SOCKS5_REPLY_NOT_ALLOWED (0x02)!
        {
            let mut client = TcpStream::connect(("127.0.0.1", info.local_port))
                .await
                .unwrap();
            client.write_all(&[5, 1, 0]).await.unwrap();
            let mut greet = [0u8; 2];
            client.read_exact(&mut greet).await.unwrap();
            let domain = b"example.com";
            let mut req = vec![5, 1, 0, 3, domain.len() as u8];
            req.extend_from_slice(domain);
            req.extend_from_slice(&80u16.to_be_bytes());
            client.write_all(&req).await.unwrap();
            let mut reply = [0u8; 10];
            client.read_exact(&mut reply).await.unwrap();
            assert_eq!(reply[1], SOCKS5_REPLY_NOT_ALLOWED);
        }

        // Case C: Remote port closed while `local_trap_port` is open locally -> SOCKS5_REPLY_FAILURE (0x01), NEVER touches local trap!
        {
            let mut client = TcpStream::connect(("127.0.0.1", info.local_port))
                .await
                .unwrap();
            client.write_all(&[5, 1, 0]).await.unwrap();
            let mut greet = [0u8; 2];
            client.read_exact(&mut greet).await.unwrap();
            let domain = b"localhost";
            let mut req = vec![5, 1, 0, 3, domain.len() as u8];
            req.extend_from_slice(domain);
            req.extend_from_slice(&local_trap_port.to_be_bytes());
            client.write_all(&req).await.unwrap();
            let mut reply = [0u8; 10];
            client.read_exact(&mut reply).await.unwrap();
            assert_eq!(reply[1], SOCKS5_REPLY_FAILURE);
        }

        mgr.shutdown_all();
    }
}
