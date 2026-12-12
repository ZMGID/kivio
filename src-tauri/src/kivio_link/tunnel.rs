//! Host `Kivio Link` Connector, Ed25519 Cloud Endpoints (`/api/v1/cloud/{link-proof,mint,health}`),
//! Multiplexed Outbound Reverse Tunnel Client (`TunnelFrame` Binary v1 + Text JSON),
//! Unattended `kivio link --for <email>` Claim Loop, 1-Minute `update-restart` Handoff Marker,
//! Redacted `AgentAwareness` Push Publisher, and `RelayClientLedger` Orphan Process Reaper.

use std::collections::HashMap;
use std::fs;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{HeaderName, HeaderValue, Method, Request};
use axum::Router;
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use chrono::Utc;
use futures::{SinkExt, StreamExt};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::sync::{mpsc, watch};
use tokio_tungstenite::tungstenite::{client::IntoClientRequest, Message as WsMessage};
use tokio_util::sync::CancellationToken;
use tower_service::Service;
use ts_rs::TS;
use uuid::Uuid;

use super::auth::EnvironmentAuthStore;
use super::crypto::{
    env_issuer, host_request_email_digest, host_request_verification_code, normalize_relay_issuer,
    verify_relay_ed25519_jwt, EnvironmentSigningKey, ACTIVITY_PUBLISH_TYP, HEALTH_REQUEST_TYP,
    HEALTH_RESPONSE_TYP, HOST_REQUEST_TYP, LINK_PROOF_TYP, MINT_REQUEST_TYP, MINT_RESPONSE_TYP,
    TUNNEL_AUTH_TYP,
};
use super::environment::{EnvironmentDescriptorService, ExecutionEnvironmentDescriptor};
use super::storage::{ensure_private_dir, kivio_link_dir, read_private_json, write_private_json};

pub const DEFAULT_KIVIO_LINK_URL: &str = "https://api.eastforceglobal.com/kivio-link";
pub const CLOUD_LINK_CONFIG_FILE: &str = "cloud_link.json";
pub const UPDATE_RESTART_MARKER_FILE: &str = "update_restart.json";
pub const RELAY_CLIENTS_DIR: &str = "relay-clients";
pub const UPDATE_RESTART_TTL_MS: i64 = 60_000;
pub const INITIAL_TUNNEL_STREAM_WINDOW: u32 = 262_144;

/// Marker extension injected on HTTP requests dispatched in-process from the authenticated
/// outbound `Kivio Link` reverse tunnel so `server.rs` trusts `X-Kivio-Original-Url` /
/// `X-Forwarded-*` headers for DPoP `htu` reconstruction and skips LAN-only `Host` rejection.
#[derive(Clone, Debug)]
pub struct TrustedTunnelExtension;

// ============================================================================
// 1. TunnelFrame Wire Protocol (Binary v1 & Text JSON, matching @link-server #12 & #15)
// ============================================================================

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
pub enum TunnelFrame {
    #[serde(rename_all = "camelCase")]
    Hello {
        protocol_version: u32,
        environment_id: String,
        generation: i64,
        initial_stream_window: u32,
    },
    #[serde(rename_all = "camelCase")]
    Ping { seq: u64, sent_at_ms: i64 },
    #[serde(rename_all = "camelCase")]
    Pong {
        seq: u64,
        sent_at_ms: i64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        echoed_at_ms: Option<i64>,
    },
    #[serde(rename_all = "camelCase")]
    HttpRequestStart {
        stream_id: u32,
        method: String,
        path_and_query: String,
        headers: Vec<[String; 2]>,
        end_stream: bool,
    },
    #[serde(rename_all = "camelCase")]
    HttpRequestBody {
        stream_id: u32,
        #[serde(default)]
        data_base64: String,
        end_stream: bool,
        #[serde(skip)]
        raw_bytes: Option<Vec<u8>>,
    },
    #[serde(rename_all = "camelCase")]
    HttpResponseStart {
        stream_id: u32,
        status: u16,
        headers: Vec<[String; 2]>,
        end_stream: bool,
    },
    #[serde(rename_all = "camelCase")]
    HttpResponseBody {
        stream_id: u32,
        #[serde(default)]
        data_base64: String,
        end_stream: bool,
        #[serde(skip)]
        raw_bytes: Option<Vec<u8>>,
    },
    #[serde(rename_all = "camelCase")]
    WsOpen {
        stream_id: u32,
        path_and_query: String,
        headers: Vec<[String; 2]>,
        #[serde(default)]
        subprotocols: Vec<String>,
    },
    #[serde(rename_all = "camelCase")]
    WsOpenAck {
        stream_id: u32,
        status: u16,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        selected_subprotocol: Option<String>,
        #[serde(default)]
        headers: Vec<[String; 2]>,
    },
    #[serde(rename_all = "camelCase")]
    WsFrame {
        stream_id: u32,
        frame_kind: String,
        #[serde(default)]
        data_base64: String,
        #[serde(skip)]
        raw_bytes: Option<Vec<u8>>,
    },
    #[serde(rename_all = "camelCase")]
    WsClose {
        stream_id: u32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        code: Option<u16>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
    #[serde(rename_all = "camelCase")]
    StreamWindowUpdate { stream_id: u32, delta_bytes: u32 },
    #[serde(rename_all = "camelCase")]
    StreamReset { stream_id: u32, reason: String },
}

impl TunnelFrame {
    pub fn payload_bytes(&self) -> Result<Vec<u8>, String> {
        match self {
            Self::HttpRequestBody {
                data_base64,
                raw_bytes,
                ..
            }
            | Self::HttpResponseBody {
                data_base64,
                raw_bytes,
                ..
            }
            | Self::WsFrame {
                data_base64,
                raw_bytes,
                ..
            } => {
                if let Some(raw) = raw_bytes {
                    return Ok(raw.clone());
                }
                if data_base64.is_empty() {
                    return Ok(Vec::new());
                }
                URL_SAFE_NO_PAD
                    .decode(data_base64)
                    .or_else(|_| base64::engine::general_purpose::STANDARD.decode(data_base64))
                    .map_err(|e| format!("decode tunnel payload base64: {e}"))
            }
            _ => Ok(Vec::new()),
        }
    }

    pub fn http_request_body(stream_id: u32, bytes: Vec<u8>, end_stream: bool) -> Self {
        let data_base64 = URL_SAFE_NO_PAD.encode(&bytes);
        Self::HttpRequestBody {
            stream_id,
            data_base64,
            end_stream,
            raw_bytes: Some(bytes),
        }
    }

    pub fn http_response_body(stream_id: u32, bytes: Vec<u8>, end_stream: bool) -> Self {
        let data_base64 = URL_SAFE_NO_PAD.encode(&bytes);
        Self::HttpResponseBody {
            stream_id,
            data_base64,
            end_stream,
            raw_bytes: Some(bytes),
        }
    }

    pub fn ws_frame(stream_id: u32, frame_kind: &str, bytes: Vec<u8>) -> Self {
        let data_base64 = URL_SAFE_NO_PAD.encode(&bytes);
        Self::WsFrame {
            stream_id,
            frame_kind: frame_kind.to_owned(),
            data_base64,
            raw_bytes: Some(bytes),
        }
    }

    /// Encodes Binary v1 layout: `[1u8][tag:u8][stream_id:u32 BE][meta_len:u32 BE][meta_json][raw_payload]`
    pub fn encode_binary(&self) -> Result<Vec<u8>, String> {
        let (tag, stream_id, meta, raw): (u8, u32, Value, Vec<u8>) = match self {
            Self::Hello {
                protocol_version,
                environment_id,
                generation,
                initial_stream_window,
            } => (
                1,
                0,
                json!({
                    "protocolVersion": protocol_version,
                    "environmentId": environment_id,
                    "generation": generation,
                    "initialStreamWindow": initial_stream_window,
                }),
                Vec::new(),
            ),
            Self::Ping { seq, sent_at_ms } => (
                2,
                0,
                json!({ "seq": seq, "sentAtMs": sent_at_ms }),
                Vec::new(),
            ),
            Self::Pong {
                seq,
                sent_at_ms,
                echoed_at_ms,
            } => (
                3,
                0,
                json!({
                    "seq": seq,
                    "sentAtMs": sent_at_ms,
                    "echoedAtMs": echoed_at_ms.unwrap_or_else(|| Utc::now().timestamp_millis()),
                }),
                Vec::new(),
            ),
            Self::HttpRequestStart {
                stream_id,
                method,
                path_and_query,
                headers,
                end_stream,
            } => (
                4,
                *stream_id,
                json!({
                    "method": method,
                    "pathAndQuery": path_and_query,
                    "headers": headers,
                    "endStream": end_stream,
                }),
                Vec::new(),
            ),
            Self::HttpRequestBody {
                stream_id,
                end_stream,
                ..
            } => (
                5,
                *stream_id,
                json!({ "endStream": end_stream }),
                self.payload_bytes()?,
            ),
            Self::HttpResponseStart {
                stream_id,
                status,
                headers,
                end_stream,
            } => (
                6,
                *stream_id,
                json!({
                    "status": status,
                    "headers": headers,
                    "endStream": end_stream,
                }),
                Vec::new(),
            ),
            Self::HttpResponseBody {
                stream_id,
                end_stream,
                ..
            } => (
                7,
                *stream_id,
                json!({ "endStream": end_stream }),
                self.payload_bytes()?,
            ),
            Self::WsOpen {
                stream_id,
                path_and_query,
                headers,
                subprotocols,
            } => (
                8,
                *stream_id,
                json!({
                    "pathAndQuery": path_and_query,
                    "headers": headers,
                    "subprotocols": subprotocols,
                }),
                Vec::new(),
            ),
            Self::WsOpenAck {
                stream_id,
                status,
                selected_subprotocol,
                headers,
            } => (
                9,
                *stream_id,
                json!({
                    "status": status,
                    "selectedSubprotocol": selected_subprotocol,
                    "headers": headers,
                }),
                Vec::new(),
            ),
            Self::WsFrame {
                stream_id,
                frame_kind,
                ..
            } => (
                10,
                *stream_id,
                json!({ "frameKind": frame_kind }),
                self.payload_bytes()?,
            ),
            Self::WsClose {
                stream_id,
                code,
                reason,
            } => (
                11,
                *stream_id,
                json!({ "code": code, "reason": reason }),
                Vec::new(),
            ),
            Self::StreamWindowUpdate {
                stream_id,
                delta_bytes,
            } => (
                12,
                *stream_id,
                json!({ "deltaBytes": delta_bytes }),
                Vec::new(),
            ),
            Self::StreamReset { stream_id, reason } => {
                (13, *stream_id, json!({ "reason": reason }), Vec::new())
            }
        };

        let meta_bytes = serde_json::to_vec(&meta).map_err(|e| e.to_string())?;
        let mut out = Vec::with_capacity(10 + meta_bytes.len() + raw.len());
        out.push(1u8);
        out.push(tag);
        out.extend_from_slice(&stream_id.to_be_bytes());
        out.extend_from_slice(&(meta_bytes.len() as u32).to_be_bytes());
        out.extend_from_slice(&meta_bytes);
        out.extend_from_slice(&raw);
        Ok(out)
    }

    pub fn decode_binary(buf: &[u8]) -> Result<Self, String> {
        if buf.len() < 10 {
            return Err("tunnel binary frame shorter than 10-byte header".into());
        }
        if buf[0] != 1 {
            return Err(format!(
                "unsupported tunnel binary frame version {}",
                buf[0]
            ));
        }
        let tag = buf[1];
        let stream_id = u32::from_be_bytes([buf[2], buf[3], buf[4], buf[5]]);
        let meta_len = u32::from_be_bytes([buf[6], buf[7], buf[8], buf[9]]) as usize;
        if buf.len() < 10 + meta_len {
            return Err("tunnel binary frame truncated inside metadata".into());
        }
        let meta: Value = serde_json::from_slice(&buf[10..10 + meta_len])
            .map_err(|e| format!("parse tunnel frame meta JSON: {e}"))?;
        let raw = buf[10 + meta_len..].to_vec();

        let str_field = |k: &str| {
            meta.get(k)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned()
        };
        let headers_field = || -> Vec<[String; 2]> {
            serde_json::from_value(meta.get("headers").cloned().unwrap_or_else(|| json!([])))
                .unwrap_or_default()
        };

        Ok(match tag {
            1 => Self::Hello {
                protocol_version: meta["protocolVersion"].as_u64().unwrap_or(1) as u32,
                environment_id: str_field("environmentId"),
                generation: meta["generation"].as_i64().unwrap_or(0),
                initial_stream_window: meta["initialStreamWindow"]
                    .as_u64()
                    .unwrap_or(INITIAL_TUNNEL_STREAM_WINDOW as u64)
                    as u32,
            },
            2 => Self::Ping {
                seq: meta["seq"].as_u64().unwrap_or(0),
                sent_at_ms: meta["sentAtMs"].as_i64().unwrap_or(0),
            },
            3 => Self::Pong {
                seq: meta["seq"].as_u64().unwrap_or(0),
                sent_at_ms: meta["sentAtMs"].as_i64().unwrap_or(0),
                echoed_at_ms: meta.get("echoedAtMs").and_then(Value::as_i64),
            },
            4 => Self::HttpRequestStart {
                stream_id,
                method: str_field("method"),
                path_and_query: str_field("pathAndQuery"),
                headers: headers_field(),
                end_stream: meta["endStream"].as_bool().unwrap_or(false),
            },
            5 => Self::HttpRequestBody {
                stream_id,
                data_base64: String::new(),
                end_stream: meta["endStream"].as_bool().unwrap_or(false),
                raw_bytes: Some(raw),
            },
            6 => Self::HttpResponseStart {
                stream_id,
                status: meta["status"].as_u64().unwrap_or(500) as u16,
                headers: headers_field(),
                end_stream: meta["endStream"].as_bool().unwrap_or(false),
            },
            7 => Self::HttpResponseBody {
                stream_id,
                data_base64: String::new(),
                end_stream: meta["endStream"].as_bool().unwrap_or(false),
                raw_bytes: Some(raw),
            },
            8 => Self::WsOpen {
                stream_id,
                path_and_query: str_field("pathAndQuery"),
                headers: headers_field(),
                subprotocols: serde_json::from_value(
                    meta.get("subprotocols")
                        .cloned()
                        .unwrap_or_else(|| json!([])),
                )
                .unwrap_or_default(),
            },
            9 => Self::WsOpenAck {
                stream_id,
                status: meta["status"].as_u64().unwrap_or(101) as u16,
                selected_subprotocol: meta
                    .get("selectedSubprotocol")
                    .and_then(Value::as_str)
                    .map(str::to_owned),
                headers: headers_field(),
            },
            10 => Self::WsFrame {
                stream_id,
                frame_kind: str_field("frameKind"),
                data_base64: String::new(),
                raw_bytes: Some(raw),
            },
            11 => Self::WsClose {
                stream_id,
                code: meta.get("code").and_then(Value::as_u64).map(|v| v as u16),
                reason: meta
                    .get("reason")
                    .and_then(Value::as_str)
                    .map(str::to_owned),
            },
            12 => Self::StreamWindowUpdate {
                stream_id,
                delta_bytes: meta["deltaBytes"].as_u64().unwrap_or(0) as u32,
            },
            13 => Self::StreamReset {
                stream_id,
                reason: str_field("reason"),
            },
            other => return Err(format!("unknown tunnel binary tag {other}")),
        })
    }

    pub fn decode_ws_message(msg: &WsMessage) -> Result<Option<Self>, String> {
        match msg {
            WsMessage::Binary(bytes) => Self::decode_binary(bytes).map(Some),
            WsMessage::Text(text) => serde_json::from_str::<Self>(text.as_str())
                .map(Some)
                .map_err(|e| format!("parse tunnel JSON frame: {e}")),
            WsMessage::Ping(_) | WsMessage::Pong(_) => Ok(None),
            WsMessage::Close(_) => Err("tunnel closed".into()),
            WsMessage::Frame(_) => Ok(None),
        }
    }
}

// ============================================================================
// 2. Stored Cloud Link State, Update-Restart Marker & Host Snapshot
// ============================================================================

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(rename_all = "camelCase")]
pub struct CloudEndpointUrls {
    pub http_base_url: String,
    pub ws_base_url: String,
    #[serde(default = "default_provider_kind")]
    pub provider_kind: String,
}

fn default_provider_kind() -> String {
    "kivio_tunnel".into()
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(rename_all = "camelCase")]
pub struct PendingHostRequestInfo {
    pub request_id: String,
    pub email: String,
    pub verification_code: String,
    pub expires_at: i64,
    pub relay_url: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct StoredCloudLinkConfig {
    pub enabled: bool,
    pub relay_url: String,
    pub relay_issuer: Option<String>,
    pub cloud_user_id: Option<String>,
    pub cloud_mint_public_key: Option<String>,
    pub environment_credential: Option<String>,
    pub tunnel_connect_url: Option<String>,
    pub endpoint: Option<CloudEndpointUrls>,
    pub label: Option<String>,
    pub hold_webhooks_while_offline: bool,
    pub notifications_enabled: bool,
    pub pending_host_request: Option<PendingHostRequestInfo>,
}

impl Default for StoredCloudLinkConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            relay_url: DEFAULT_KIVIO_LINK_URL.into(),
            relay_issuer: None,
            cloud_user_id: None,
            cloud_mint_public_key: None,
            environment_credential: None,
            tunnel_connect_url: None,
            endpoint: None,
            label: None,
            hold_webhooks_while_offline: false,
            notifications_enabled: true,
            pending_host_request: None,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(rename_all = "camelCase")]
pub struct KivioLinkHostConfigView {
    pub enabled: bool,
    pub relay_url: String,
    pub require_connect_device_approval: bool,
    pub hold_webhooks_while_offline: bool,
    pub notifications_enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub custom_label: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(rename_all = "camelCase")]
pub struct KivioLinkHostSnapshot {
    pub environment_id: String,
    pub host_key_thumbprint: String,
    pub enabled: bool,
    pub linked: bool,
    pub tunnel_connected: bool,
    pub tunnel_generation: Option<i64>,
    pub relay_url: String,
    pub cloud_user_id: Option<String>,
    pub linked_email: Option<String>,
    pub endpoint: Option<CloudEndpointUrls>,
    pub tunnel_endpoint: Option<CloudEndpointUrls>,
    pub label: String,
    pub config: KivioLinkHostConfigView,
    pub require_connect_device_approval: bool,
    pub hold_webhooks_while_offline: bool,
    pub notifications_enabled: bool,
    pub pending_host_request: Option<PendingHostRequestInfo>,
    pub approved_devices: Vec<super::auth::ApprovedConnectDevice>,
    pub pending_device_approvals: Vec<super::auth::PendingConnectDeviceApproval>,
    pub pending_devices: Vec<super::auth::PendingConnectDeviceApproval>,
    pub last_error: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct KivioLinkHostUpdateInput {
    pub enabled: Option<bool>,
    pub relay_url: Option<String>,
    #[serde(alias = "customLabel", alias = "custom_label")]
    pub label: Option<String>,
    pub require_connect_device_approval: Option<bool>,
    pub hold_webhooks_while_offline: Option<bool>,
    pub notifications_enabled: Option<bool>,
    pub cloud_token: Option<String>,
    pub for_email: Option<String>,
    pub unlink: Option<bool>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct UpdateRestartMarker {
    expires_at_ms: i64,
}

/// Writes a 1-minute `update-restart` handoff marker so `kivio-link-server` keeps the tunnel
/// allocation alive across an application update restart.
pub fn write_update_restart_marker(app_data_dir: &Path) -> Result<(), String> {
    let path = kivio_link_dir(app_data_dir).join(UPDATE_RESTART_MARKER_FILE);
    let expires_at_ms = Utc::now().timestamp_millis() + UPDATE_RESTART_TTL_MS;
    write_private_json(
        &path,
        &UpdateRestartMarker { expires_at_ms },
        "update_restart",
    )
}

pub fn consume_update_restart_marker(app_data_dir: &Path) -> bool {
    let path = kivio_link_dir(app_data_dir).join(UPDATE_RESTART_MARKER_FILE);
    let marker: Option<UpdateRestartMarker> =
        read_private_json(&path, "update_restart").ok().flatten();
    let _ = fs::remove_file(&path);
    marker.is_some_and(|m| m.expires_at_ms > Utc::now().timestamp_millis())
}

// ============================================================================
// 3. RelayClientLedger (`kivio_link/relay-clients/<pid>.json` orphan reaper)
// ============================================================================

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RecordedProcessIdentity {
    pub pid: u32,
    pub start_time: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
struct RelayClientLedgerEntry {
    version: u8,
    client: RecordedProcessIdentity,
    owner: RecordedProcessIdentity,
}

#[derive(Clone, Debug)]
struct ObservedProcess {
    start_time: String,
    command: String,
    zombie: bool,
}

pub struct RelayClientLedger {
    dir: PathBuf,
    owner: Option<RecordedProcessIdentity>,
}

impl RelayClientLedger {
    pub fn initialize_and_reap(app_data_dir: &Path) -> Self {
        let dir = kivio_link_dir(app_data_dir).join(RELAY_CLIENTS_DIR);
        let _ = ensure_private_dir(&dir);
        let owner_pid = std::process::id();
        let owner = observe_process(owner_pid).and_then(|obs| {
            (!obs.zombie).then_some(RecordedProcessIdentity {
                pid: owner_pid,
                start_time: obs.start_time,
                command: None,
            })
        });
        let ledger = Self { dir, owner };
        ledger.reap_orphans();
        ledger
    }

    pub fn track_child(&self, child_pid: u32) -> Option<PathBuf> {
        let owner = self.owner.as_ref()?;
        let obs = observe_process(child_pid)?;
        if obs.zombie || obs.command.is_empty() {
            return None;
        }
        let path = self.dir.join(format!("{child_pid}.json"));
        let entry = RelayClientLedgerEntry {
            version: 1,
            client: RecordedProcessIdentity {
                pid: child_pid,
                start_time: obs.start_time,
                command: Some(obs.command),
            },
            owner: owner.clone(),
        };
        write_private_json(&path, &entry, "relay_client_entry").ok()?;
        Some(path)
    }

    pub fn forget_child(entry_path: &Path) {
        let _ = fs::remove_file(entry_path);
    }

    pub fn reap_orphans(&self) {
        let Ok(entries) = fs::read_dir(&self.dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if !name.ends_with(".json")
                || !name[..name.len() - 5].bytes().all(|b| b.is_ascii_digit())
            {
                continue;
            }
            if let Ok(Some(record)) =
                read_private_json::<RelayClientLedgerEntry>(&path, "relay_client_entry")
            {
                if compare_process(&record.owner) != ProcessMatch::Gone {
                    continue;
                }
                if stop_orphan_process(&record.client) {
                    let _ = fs::remove_file(&path);
                }
            } else {
                let _ = fs::remove_file(&path);
            }
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ProcessMatch {
    Same,
    Gone,
    Unknown,
}

fn compare_process(expected: &RecordedProcessIdentity) -> ProcessMatch {
    match observe_process(expected.pid) {
        None => {
            if process_exists(expected.pid) {
                ProcessMatch::Unknown
            } else {
                ProcessMatch::Gone
            }
        }
        Some(obs) => {
            if !obs.zombie
                && obs.start_time == expected.start_time
                && expected
                    .command
                    .as_ref()
                    .is_none_or(|cmd| cmd == &obs.command)
            {
                ProcessMatch::Same
            } else {
                ProcessMatch::Gone
            }
        }
    }
}

#[cfg(unix)]
fn process_exists(pid: u32) -> bool {
    let rc = unsafe { libc::kill(pid as libc::pid_t, 0) };
    if rc == 0 {
        return true;
    }
    std::io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH)
}

#[cfg(not(unix))]
fn process_exists(_pid: u32) -> bool {
    false
}

fn stop_orphan_process(client: &RecordedProcessIdentity) -> bool {
    let mut state = compare_process(client);
    if state != ProcessMatch::Same {
        return state == ProcessMatch::Gone;
    }
    #[cfg(unix)]
    for sig in [libc::SIGTERM, libc::SIGKILL] {
        unsafe {
            let _ = libc::kill(client.pid as libc::pid_t, sig);
        }
        for _ in 0..40 {
            std::thread::sleep(Duration::from_millis(50));
            state = compare_process(client);
            if state != ProcessMatch::Same {
                break;
            }
        }
        if state != ProcessMatch::Same {
            break;
        }
    }
    state == ProcessMatch::Gone
}

#[cfg(target_os = "macos")]
fn observe_process(pid: u32) -> Option<ObservedProcess> {
    let out = std::process::Command::new("/bin/ps")
        .args([
            "-ww",
            "-o",
            "pid=,stat=,lstart=,args=",
            "-p",
            &pid.to_string(),
        ])
        .env("LC_ALL", "C")
        .env("TZ", "UTC")
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let re = regex::Regex::new(
        r"^\s*(\d+)\s+(\S+)\s+(\w{3}\s+\w{3}\s+\d{1,2}\s+\d{2}:\d{2}:\d{2}\s+\d{4})\s+(.*)$",
    )
    .ok()?;
    for line in text.lines() {
        if let Some(caps) = re.captures(line) {
            if caps.get(1)?.as_str().parse::<u32>().ok()? == pid {
                return Some(ObservedProcess {
                    zombie: caps.get(2)?.as_str().starts_with('Z'),
                    start_time: caps.get(3)?.as_str().to_owned(),
                    command: caps.get(4)?.as_str().trim_end().to_owned(),
                });
            }
        }
    }
    None
}

#[cfg(target_os = "linux")]
fn observe_process(pid: u32) -> Option<ObservedProcess> {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let close_paren = stat.rfind(')')?;
    let fields: Vec<&str> = stat[close_paren + 1..].split_whitespace().collect();
    let start_time = fields.get(19)?.to_string();
    let cmdline = fs::read_to_string(format!("/proc/{pid}/cmdline")).ok()?;
    let command = cmdline.trim_end_matches('\0').replace('\0', " ");
    Some(ObservedProcess {
        start_time,
        command,
        zombie: fields.first().copied() == Some("Z"),
    })
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn observe_process(_pid: u32) -> Option<ObservedProcess> {
    None
}

// ============================================================================
// 4. Host Kivio Link Cloud Service & Outbound Reverse Tunnel Connector
// ============================================================================

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CloudSignedProofBody {
    pub proof: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CloudLinkProofRequest {
    pub relay_issuer: String,
    #[serde(default)]
    pub challenge: Option<String>,
    #[serde(default)]
    pub nonce: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RelayHealthRequestClaims {
    environment_id: String,
    nonce: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RelayMintRequestClaims {
    environment_id: String,
    #[serde(default)]
    client_proof_key_thumbprint: Option<String>,
    #[serde(default)]
    cnf: Option<Value>,
    nonce: String,
}

#[derive(Default)]
struct ConnectorRuntime {
    tunnel_connected: bool,
    tunnel_generation: Option<i64>,
    last_error: Option<String>,
    local_ws_port: Option<u16>,
    local_router: Option<Router>,
    worker_cancel: Option<CancellationToken>,
    internal_ws_secret: String,
}

pub struct KivioLinkHostConnector {
    app_data_dir: PathBuf,
    signing_key: EnvironmentSigningKey,
    descriptor_service: Arc<EnvironmentDescriptorService>,
    auth_store: Arc<EnvironmentAuthStore>,
    #[allow(dead_code)]
    ledger: RelayClientLedger,
    config: Mutex<StoredCloudLinkConfig>,
    runtime: Mutex<ConnectorRuntime>,
    reconcile_tx: watch::Sender<u64>,
    snapshot_listener: Mutex<Option<Arc<dyn Fn(KivioLinkHostSnapshot) + Send + Sync>>>,
}

impl KivioLinkHostConnector {
    pub fn load(
        app_data_dir: PathBuf,
        descriptor_service: Arc<EnvironmentDescriptorService>,
        auth_store: Arc<EnvironmentAuthStore>,
    ) -> Result<Arc<Self>, String> {
        let dir = kivio_link_dir(&app_data_dir);
        ensure_private_dir(&dir)?;
        let signing_key = EnvironmentSigningKey::load_or_init(&app_data_dir)?;
        let ledger = RelayClientLedger::initialize_and_reap(&app_data_dir);
        let config: StoredCloudLinkConfig =
            read_private_json(&dir.join(CLOUD_LINK_CONFIG_FILE), "cloud_link")?.unwrap_or_default();
        let (reconcile_tx, _) = watch::channel(0u64);
        let internal_ws_secret = Uuid::new_v4().to_string();

        let svc = Arc::new(Self {
            app_data_dir,
            signing_key,
            descriptor_service,
            auth_store,
            ledger,
            config: Mutex::new(config),
            runtime: Mutex::new(ConnectorRuntime {
                internal_ws_secret,
                ..Default::default()
            }),
            reconcile_tx,
            snapshot_listener: Mutex::new(None),
        });
        Ok(svc)
    }

    pub fn set_snapshot_listener(
        &self,
        listener: Arc<dyn Fn(KivioLinkHostSnapshot) + Send + Sync>,
    ) {
        *self.snapshot_listener.lock() = Some(listener);
    }

    fn notify_snapshot_changed(&self) {
        let listener = self.snapshot_listener.lock().clone();
        if let Some(listener) = listener {
            listener(self.snapshot());
        }
    }

    pub fn signing_key(&self) -> &EnvironmentSigningKey {
        &self.signing_key
    }

    pub fn internal_ws_secret(&self) -> String {
        self.runtime.lock().internal_ws_secret.clone()
    }

    pub fn attach_local_server(self: &Arc<Self>, router: Router, local_ws_port: Option<u16>) {
        let should_spawn = {
            let mut rt = self.runtime.lock();
            rt.local_router = Some(router);
            rt.local_ws_port = local_ws_port;
            if rt.worker_cancel.is_none() {
                let cancel = CancellationToken::new();
                rt.worker_cancel = Some(cancel);
                true
            } else {
                false
            }
        };
        self.bump_reconcile();
        if should_spawn {
            if let Ok(handle) = tokio::runtime::Handle::try_current() {
                let this = Arc::clone(self);
                handle.spawn(async move {
                    this.run_background_loop().await;
                });
            }
        }
    }

    pub fn shutdown(&self) {
        let cancel = self.runtime.lock().worker_cancel.take();
        if let Some(cancel) = cancel {
            cancel.cancel();
        }
        self.runtime.lock().tunnel_connected = false;
    }

    pub fn snapshot(&self) -> KivioLinkHostSnapshot {
        let cfg = self.config.lock().clone();
        let (tunnel_connected, tunnel_generation, last_error) = {
            let rt = self.runtime.lock();
            (
                rt.tunnel_connected,
                rt.tunnel_generation,
                rt.last_error.clone(),
            )
        };
        let now_ms = Utc::now().timestamp_millis();
        let req_approval = self.auth_store.require_connect_device_approval();
        let pending_approvals = self.auth_store.pending_device_approvals(now_ms);
        let custom_label = cfg.label.clone();
        let effective_label = custom_label
            .clone()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "Kivio Host".to_owned());
        KivioLinkHostSnapshot {
            environment_id: self.descriptor_service.environment_id().to_owned(),
            host_key_thumbprint: self.signing_key.host_key_thumbprint().to_owned(),
            enabled: cfg.enabled,
            linked: cfg.environment_credential.is_some() && cfg.cloud_mint_public_key.is_some(),
            tunnel_connected,
            tunnel_generation,
            relay_url: cfg.relay_url.clone(),
            cloud_user_id: cfg.cloud_user_id.clone(),
            linked_email: cfg.cloud_user_id,
            endpoint: cfg.endpoint.clone(),
            tunnel_endpoint: cfg.endpoint,
            label: effective_label,
            config: KivioLinkHostConfigView {
                enabled: cfg.enabled,
                relay_url: cfg.relay_url,
                require_connect_device_approval: req_approval,
                hold_webhooks_while_offline: cfg.hold_webhooks_while_offline,
                notifications_enabled: cfg.notifications_enabled,
                custom_label,
            },
            require_connect_device_approval: req_approval,
            hold_webhooks_while_offline: cfg.hold_webhooks_while_offline,
            notifications_enabled: cfg.notifications_enabled,
            pending_host_request: cfg.pending_host_request,
            approved_devices: self.auth_store.approved_devices(),
            pending_devices: pending_approvals.clone(),
            pending_device_approvals: pending_approvals,
            last_error,
        }
    }

    pub async fn generate_link_proof(
        &self,
        relay_issuer: &str,
        challenge: Option<&str>,
        nonce: Option<&str>,
    ) -> Result<String, String> {
        let descriptor = self.descriptor_service.descriptor(None).await;
        let now = Utc::now().timestamp();
        let env_id = descriptor.environment_id.clone();
        let nonce_val = nonce
            .map(str::to_owned)
            .unwrap_or_else(|| Uuid::new_v4().to_string());
        let mut claims = json!({
            "iss": env_issuer(&env_id),
            "aud": normalize_relay_issuer(relay_issuer),
            "sub": env_id,
            "jti": Uuid::new_v4().to_string(),
            "iat": now,
            "exp": now + 300,
            "environmentId": descriptor.environment_id,
            "environmentPublicKey": self.signing_key.public_key_pem(),
            "descriptor": descriptor,
            "nonce": nonce_val,
            "scopes": ["environment:link"],
        });
        if let Some(ch) = challenge {
            claims["challenge"] = Value::String(ch.to_owned());
        }
        self.signing_key.sign_jwt(LINK_PROOF_TYP, &claims)
    }

    pub async fn handle_cloud_health(
        &self,
        body: CloudSignedProofBody,
    ) -> Result<Value, (u16, String)> {
        let (pub_key, relay_issuer) = {
            let cfg = self.config.lock();
            let Some(pk) = cfg.cloud_mint_public_key.clone() else {
                return Err((401, "Environment is not linked to Kivio Link".into()));
            };
            let iss = cfg
                .relay_issuer
                .clone()
                .unwrap_or_else(|| normalize_relay_issuer(&cfg.relay_url));
            (pk, iss)
        };

        let env_id = self.descriptor_service.environment_id().to_owned();
        let now_sec = Utc::now().timestamp();
        let now_ms = Utc::now().timestamp_millis();
        let (claims, jti): (RelayHealthRequestClaims, String) = verify_relay_ed25519_jwt(
            &body.proof,
            &pub_key,
            HEALTH_REQUEST_TYP,
            Some(&relay_issuer),
            Some(&env_issuer(&env_id)),
            now_sec,
            300,
        )
        .map_err(|e| (401, e.message))?;

        if claims.environment_id != env_id {
            return Err((
                401,
                "Environment ID mismatch in cloud health request".into(),
            ));
        }
        if !self
            .auth_store
            .consume_cloud_replay_guard("health", &claims.nonce, &jti, now_ms)
        {
            return Err((
                409,
                "Cloud health request nonce/jti already consumed".into(),
            ));
        }

        let bound = self
            .runtime
            .lock()
            .local_ws_port
            .map(|p| SocketAddr::from(([0, 0, 0, 0], p)));
        let descriptor = self.descriptor_service.descriptor(bound).await;
        let checked_at = Utc::now().to_rfc3339();
        let resp_claims = json!({
            "iss": env_issuer(&env_id),
            "aud": relay_issuer,
            "sub": env_id,
            "jti": Uuid::new_v4().to_string(),
            "iat": now_sec,
            "exp": now_sec + 120,
            "environmentId": env_id,
            "requestNonce": claims.nonce,
            "status": "online",
            "descriptor": descriptor,
            "checkedAt": checked_at,
        });
        let proof = self
            .signing_key
            .sign_jwt(HEALTH_RESPONSE_TYP, &resp_claims)
            .map_err(|e| (500, e))?;

        Ok(json!({
            "environmentId": env_id,
            "status": "online",
            "descriptor": descriptor,
            "checkedAt": checked_at,
            "proof": proof,
        }))
    }

    pub async fn handle_cloud_mint(
        &self,
        body: CloudSignedProofBody,
    ) -> Result<Value, (u16, String)> {
        let (pub_key, relay_issuer) = {
            let cfg = self.config.lock();
            let Some(pk) = cfg.cloud_mint_public_key.clone() else {
                return Err((401, "Environment is not linked to Kivio Link".into()));
            };
            let iss = cfg
                .relay_issuer
                .clone()
                .unwrap_or_else(|| normalize_relay_issuer(&cfg.relay_url));
            (pk, iss)
        };

        let env_id = self.descriptor_service.environment_id().to_owned();
        let now = Utc::now();
        let now_sec = now.timestamp();
        let now_ms = now.timestamp_millis();

        let (claims, jti): (RelayMintRequestClaims, String) = verify_relay_ed25519_jwt(
            &body.proof,
            &pub_key,
            MINT_REQUEST_TYP,
            Some(&relay_issuer),
            Some(&env_issuer(&env_id)),
            now_sec,
            300,
        )
        .map_err(|e| (401, e.message))?;

        if claims.environment_id != env_id {
            return Err((401, "Environment ID mismatch in cloud mint request".into()));
        }
        let client_thumbprint = claims
            .client_proof_key_thumbprint
            .or_else(|| {
                claims
                    .cnf
                    .as_ref()
                    .and_then(|c| c.get("jkt"))
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            })
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| {
                (
                    400,
                    "Missing clientProofKeyThumbprint in mint request".into(),
                )
            })?;

        if !self
            .auth_store
            .consume_cloud_replay_guard("mint", &claims.nonce, &jti, now_ms)
        {
            return Err((409, "Cloud mint request nonce/jti already consumed".into()));
        }

        let (credential, expires_at_ms) = self
            .auth_store
            .issue_cloud_connect_credential(&client_thumbprint, now);
        let expires_at_iso = chrono::DateTime::from_timestamp_millis(expires_at_ms)
            .unwrap_or(now)
            .to_rfc3339();

        let resp_claims = json!({
            "iss": env_issuer(&env_id),
            "aud": relay_issuer,
            "sub": env_id,
            "jti": Uuid::new_v4().to_string(),
            "iat": now_sec,
            "exp": now_sec + 120,
            "environmentId": env_id,
            "clientProofKeyThumbprint": client_thumbprint,
            "requestNonce": claims.nonce,
            "credential": credential,
            "expiresAt": expires_at_iso,
        });
        let proof = self
            .signing_key
            .sign_jwt(MINT_RESPONSE_TYP, &resp_claims)
            .map_err(|e| (500, e))?;

        Ok(json!({
            "credential": credential,
            "expiresAt": expires_at_iso,
            "expiresAtMs": expires_at_ms,
            "proof": proof,
        }))
    }

    pub async fn update_host_config(
        self: &Arc<Self>,
        input: KivioLinkHostUpdateInput,
    ) -> Result<KivioLinkHostSnapshot, String> {
        if let Some(req_approval) = input.require_connect_device_approval {
            self.auth_store
                .set_require_connect_device_approval(req_approval)?;
        }

        if input.unlink == Some(true) {
            let prev = self.config.lock().clone();
            if let (Some(token), Some(env_id)) = (
                input.cloud_token.as_deref(),
                Some(self.descriptor_service.environment_id()),
            ) {
                let client = reqwest::Client::builder()
                    .timeout(Duration::from_secs(10))
                    .build()
                    .ok();
                if let Some(client) = client {
                    let _ = client
                        .delete(format!(
                            "{}/api/v1/environments/{}",
                            prev.relay_url.trim_end_matches('/'),
                            env_id
                        ))
                        .bearer_auth(token)
                        .send()
                        .await;
                }
            }
            let next = StoredCloudLinkConfig {
                enabled: false,
                relay_url: prev.relay_url,
                label: prev.label,
                ..Default::default()
            };
            self.save_config(next)?;
            self.runtime.lock().last_error = None;
            self.bump_reconcile();
            return Ok(self.snapshot());
        }

        let mut cfg = self.config.lock().clone();
        if let Some(relay_url) = input
            .relay_url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            cfg.relay_url = normalize_relay_issuer(relay_url);
        }
        if let Some(ref label) = input.label {
            let trimmed = label.trim();
            cfg.label = (!trimmed.is_empty()).then(|| trimmed.to_owned());
        }
        if let Some(hold) = input.hold_webhooks_while_offline {
            cfg.hold_webhooks_while_offline = hold;
        }
        if let Some(notif) = input.notifications_enabled {
            cfg.notifications_enabled = notif;
        }
        if let Some(enabled) = input.enabled {
            cfg.enabled = enabled;
        }

        let prefs_dirty = input.label.is_some()
            || input.hold_webhooks_while_offline.is_some()
            || input.notifications_enabled.is_some();

        // Direct link with user's Kivio Link account token!
        if let Some(cloud_token) = input
            .cloud_token
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let linked = self
                .perform_direct_link(&cfg.relay_url, cloud_token, &cfg)
                .await?;
            cfg = linked;
            cfg.enabled = input.enabled.unwrap_or(true);
        } else if let Some(email) = input
            .for_email
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let pending = self
                .create_unattended_host_request(&cfg.relay_url, email)
                .await?;
            cfg.pending_host_request = Some(pending);
            cfg.enabled = input.enabled.unwrap_or(true);
        } else if prefs_dirty {
            if let Some(cred) = cfg.environment_credential.as_deref() {
                let env_id = self.descriptor_service.environment_id();
                if let Ok(client) = build_relay_http_client(&cfg.relay_url, Duration::from_secs(10))
                {
                    let base = normalize_relay_issuer(&cfg.relay_url);
                    let _ = client
                        .post(format!("{base}/api/v1/environments/{env_id}/preferences"))
                        .bearer_auth(cred)
                        .json(&json!({
                            "label": cfg.label,
                            "holdWebhooksWhileOffline": cfg.hold_webhooks_while_offline,
                            "notificationsEnabled": cfg.notifications_enabled,
                        }))
                        .send()
                        .await;
                }
            }
        }

        self.save_config(cfg)?;
        self.bump_reconcile();
        Ok(self.snapshot())
    }

    async fn perform_direct_link(
        &self,
        relay_url: &str,
        cloud_token: &str,
        base_cfg: &StoredCloudLinkConfig,
    ) -> Result<StoredCloudLinkConfig, String> {
        let client = build_relay_http_client(relay_url, Duration::from_secs(15))?;
        let base = normalize_relay_issuer(relay_url);

        // Fetch `/api/v1/health` to discover `relayIssuer` and `cloudMintPublicKey`
        let health_resp = client
            .get(format!("{base}/api/v1/health"))
            .send()
            .await
            .map_err(|e| format!("reach Kivio Link relay {base}: {e}"))?;
        if !health_resp.status().is_success() {
            return Err(format!(
                "Kivio Link relay health returned HTTP {}",
                health_resp.status()
            ));
        }
        let health_json: Value = health_resp
            .json()
            .await
            .map_err(|e| format!("parse Kivio Link health: {e}"))?;
        let relay_issuer = health_json
            .get("relayIssuer")
            .and_then(Value::as_str)
            .unwrap_or(&base)
            .to_owned();
        let health_mint_pk = health_json
            .get("cloudMintPublicKey")
            .and_then(Value::as_str)
            .map(str::to_owned);

        // Optional link-challenge if endpoint exists
        let challenge = match client
            .post(format!("{base}/api/v1/environments/link-challenge"))
            .bearer_auth(cloud_token)
            .json(&json!({}))
            .send()
            .await
        {
            Ok(resp) if resp.status().is_success() => {
                resp.json::<Value>().await.ok().and_then(|v| {
                    v.get("challenge")
                        .and_then(Value::as_str)
                        .map(str::to_owned)
                })
            }
            _ => None,
        };

        let proof = self
            .generate_link_proof(&relay_issuer, challenge.as_deref(), None)
            .await?;

        let link_resp = client
            .post(format!("{base}/api/v1/environments/link"))
            .bearer_auth(cloud_token)
            .json(&json!({
                "proof": proof,
                "label": base_cfg.label,
                "managedTunnelsEnabled": true,
                "notificationsEnabled": base_cfg.notifications_enabled,
                "holdWebhooksWhileOffline": base_cfg.hold_webhooks_while_offline,
            }))
            .send()
            .await
            .map_err(|e| format!("link environment with Kivio Link: {e}"))?;
        if !link_resp.status().is_success() {
            let status = link_resp.status();
            let text = link_resp.text().await.unwrap_or_default();
            return Err(format!(
                "Kivio Link /environments/link failed ({status}): {text}"
            ));
        }
        let body: Value = link_resp
            .json()
            .await
            .map_err(|e| format!("parse link response: {e}"))?;

        Ok(apply_link_response(
            base_cfg,
            &base,
            &relay_issuer,
            health_mint_pk,
            &body,
        ))
    }

    async fn create_unattended_host_request(
        &self,
        relay_url: &str,
        email: &str,
    ) -> Result<PendingHostRequestInfo, String> {
        let client = build_relay_http_client(relay_url, Duration::from_secs(15))?;
        let base = normalize_relay_issuer(relay_url);
        let descriptor = self.descriptor_service.descriptor(None).await;
        let env_id = descriptor.environment_id.clone();
        let now = Utc::now().timestamp();
        let address_digest = host_request_email_digest(email);

        let claims = json!({
            "iss": env_issuer(&env_id),
            "aud": base,
            "sub": env_id,
            "jti": Uuid::new_v4().to_string(),
            "iat": now,
            "exp": now + 300,
            "action": "create",
            "environmentId": env_id,
            "environmentPublicKey": self.signing_key.public_key_pem(),
            "address": email.trim(),
            "addressDigest": address_digest,
            "email": email.trim(),
            "managedTunnelsEnabled": true,
            "reported": {
                "hostName": descriptor.label,
                "platform": descriptor.platform.os,
                "arch": descriptor.platform.arch,
                "version": descriptor.server_version,
            }
        });
        let proof = self.signing_key.sign_jwt(HOST_REQUEST_TYP, &claims)?;
        let resp = client
            .post(format!("{base}/api/v1/host-requests"))
            .json(&json!({ "proof": proof }))
            .send()
            .await
            .map_err(|e| format!("submit host request: {e}"))?;
        if !resp.status().is_success() {
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            return Err(format!(
                "Kivio Link host-requests failed ({status}): {text}"
            ));
        }
        let body: Value = resp
            .json()
            .await
            .map_err(|e| format!("parse host-request response: {e}"))?;
        let request_id = body
            .get("requestId")
            .or_else(|| body.get("id"))
            .and_then(Value::as_str)
            .ok_or_else(|| "missing requestId in host-requests response".to_owned())?
            .to_owned();
        let verification_code = body
            .get("verificationCode")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .unwrap_or_else(|| {
                host_request_verification_code(&request_id, self.signing_key.host_key_thumbprint())
            });
        let expires_at = body
            .get("expiresAt")
            .and_then(|v| {
                v.as_i64().or_else(|| {
                    v.as_str()
                        .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
                        .map(|dt| dt.timestamp_millis())
                })
            })
            .unwrap_or_else(|| Utc::now().timestamp_millis() + 7 * 86_400_000);

        Ok(PendingHostRequestInfo {
            request_id,
            email: email.trim().to_owned(),
            verification_code,
            expires_at,
            relay_url: base,
        })
    }

    /// Publishes a strictly redacted `AgentAwareness` status update (`running` / `waiting_for_approval` /
    /// `waiting_for_input` / `completed` / `failed` / `null`) signed with `ACTIVITY_PUBLISH_TYP`.
    /// Zero prompts, code, tool parameters, or raw error messages ever leave the host!
    pub fn observe_protocol_for_awareness(&self, event: &crate::chat::protocol::ChatProtocolEvent) {
        let cfg = self.config.lock().clone();
        if !cfg.enabled || !cfg.notifications_enabled {
            return;
        }
        let (Some(cred), Some(relay_issuer)) = (
            cfg.environment_credential.clone(),
            cfg.relay_issuer
                .clone()
                .or_else(|| Some(normalize_relay_issuer(&cfg.relay_url))),
        ) else {
            return;
        };

        let env_id = self.descriptor_service.environment_id().to_owned();
        let host_label = cfg.label.clone().unwrap_or_else(|| "Kivio Host".into());
        let (thread_id, state_val): (String, Option<Value>) = match event {
            crate::chat::protocol::ChatProtocolEvent::Run(env) => {
                use crate::chat::protocol::ChatRunEvent;
                let phase_headline_detail: Option<(&str, &str, Option<&str>)> = match &env.event {
                    ChatRunEvent::RunStarted { .. } => Some(("running", "Agent running", None)),
                    ChatRunEvent::ToolApprovalRequested { .. }
                    | ChatRunEvent::SessionConsentRequested => {
                        Some(("waiting_for_approval", "Waiting for approval", None))
                    }
                    ChatRunEvent::UserPromptRequested { .. } => {
                        Some(("waiting_for_input", "Waiting for input", None))
                    }
                    ChatRunEvent::ToolApprovalWithdrawn { .. }
                    | ChatRunEvent::UserPromptResolved { .. } => {
                        Some(("running", "Agent running", None))
                    }
                    ChatRunEvent::RunCompleted { .. } => {
                        Some(("completed", "Turn completed", None))
                    }
                    ChatRunEvent::RunFailed { .. } => {
                        Some(("failed", "Turn failed", Some("The agent run failed.")))
                    }
                    ChatRunEvent::RunCancelled { .. } => None,
                    _ => return,
                };
                let tid = env.conversation_id.clone();
                let st = phase_headline_detail.map(|(phase, headline, detail)| {
                    let mut obj = json!({
                        "environmentId": env_id,
                        "threadId": tid,
                        "projectTitle": host_label,
                        "threadTitle": "Active Session",
                        "phase": phase,
                        "headline": headline,
                        "modelTitle": "Kivio Agent",
                        "updatedAt": Utc::now().to_rfc3339(),
                    });
                    if let (Some(detail_text), Some(map)) = (detail, obj.as_object_mut()) {
                        map.insert("detail".into(), Value::String(detail_text.to_owned()));
                    }
                    obj
                });
                (tid, st)
            }
            _ => return,
        };

        let now_sec = Utc::now().timestamp();
        let claims = json!({
            "iss": env_issuer(&env_id),
            "aud": relay_issuer,
            "sub": env_id,
            "jti": Uuid::new_v4().to_string(),
            "iat": now_sec,
            "exp": now_sec + 120,
            "environmentId": env_id,
            "threadId": thread_id,
            "state": state_val,
        });
        let Ok(proof) = self.signing_key.sign_jwt(ACTIVITY_PUBLISH_TYP, &claims) else {
            return;
        };
        let relay_url_for_task = cfg.relay_url.clone();
        let url = format!(
            "{}/api/v1/activity/publish",
            cfg.relay_url.trim_end_matches('/')
        );
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                if let Ok(client) =
                    build_relay_http_client(&relay_url_for_task, Duration::from_secs(8))
                {
                    let _ = client
                        .post(url)
                        .bearer_auth(cred)
                        .json(&json!({
                            "environmentId": env_id,
                            "threadId": thread_id,
                            "state": state_val,
                            "proof": proof,
                        }))
                        .send()
                        .await;
                }
            });
        }
    }

    fn save_config(&self, cfg: StoredCloudLinkConfig) -> Result<(), String> {
        let path = kivio_link_dir(&self.app_data_dir).join(CLOUD_LINK_CONFIG_FILE);
        write_private_json(&path, &cfg, "cloud_link")?;
        *self.config.lock() = cfg;
        Ok(())
    }

    fn bump_reconcile(&self) {
        let next = *self.reconcile_tx.borrow() + 1;
        let _ = self.reconcile_tx.send(next);
    }

    async fn run_background_loop(self: Arc<Self>) {
        let cancel = {
            let rt = self.runtime.lock();
            match rt.worker_cancel.clone() {
                Some(c) => c,
                None => return,
            }
        };
        let mut rx = self.reconcile_tx.subscribe();
        let mut backoff = Duration::from_secs(1);

        loop {
            if cancel.is_cancelled() {
                break;
            }
            let cfg = self.config.lock().clone();
            if !cfg.enabled {
                let was_connected = {
                    let mut rt = self.runtime.lock();
                    let prev = rt.tunnel_connected;
                    rt.tunnel_connected = false;
                    prev
                };
                if was_connected {
                    self.notify_snapshot_changed();
                }
                tokio::select! {
                    _ = cancel.cancelled() => break,
                    _ = rx.changed() => {
                        backoff = Duration::from_secs(1);
                        continue;
                    }
                }
            }

            // 1. If waiting on `--for <email>` host request approval, poll and claim!
            if cfg.environment_credential.is_none() {
                if let Some(pending) = &cfg.pending_host_request {
                    match self.poll_and_claim_host_request(&cfg, pending).await {
                        Ok(Some(linked_cfg)) => {
                            let _ = self.save_config(linked_cfg);
                            self.notify_snapshot_changed();
                            backoff = Duration::from_secs(1);
                            continue;
                        }
                        Ok(None) => {}
                        Err(err) => {
                            self.runtime.lock().last_error = Some(err);
                            self.notify_snapshot_changed();
                        }
                    }
                    tokio::select! {
                        _ = cancel.cancelled() => break,
                        _ = rx.changed() => continue,
                        _ = tokio::time::sleep(Duration::from_secs(4)) => continue,
                    }
                } else {
                    tokio::select! {
                        _ = cancel.cancelled() => break,
                        _ = rx.changed() => continue,
                    }
                }
            }

            // 2. Connect outbound multiplexed reverse tunnel!
            match self.run_single_tunnel_session(&cfg, &cancel, &mut rx).await {
                Ok(()) => {
                    backoff = Duration::from_secs(1);
                }
                Err(err) => {
                    {
                        let mut rt = self.runtime.lock();
                        rt.tunnel_connected = false;
                        rt.last_error = Some(err);
                    }
                    self.notify_snapshot_changed();
                    tokio::select! {
                        _ = cancel.cancelled() => break,
                        _ = rx.changed() => {
                            backoff = Duration::from_secs(1);
                        }
                        _ = tokio::time::sleep(backoff) => {
                            backoff = (backoff * 2).min(Duration::from_secs(30));
                        }
                    }
                }
            }
        }
        self.runtime.lock().tunnel_connected = false;
        self.notify_snapshot_changed();
    }

    async fn poll_and_claim_host_request(
        &self,
        cfg: &StoredCloudLinkConfig,
        pending: &PendingHostRequestInfo,
    ) -> Result<Option<StoredCloudLinkConfig>, String> {
        let client = build_relay_http_client(&pending.relay_url, Duration::from_secs(10))?;
        let base = normalize_relay_issuer(&pending.relay_url);
        let env_id = self.descriptor_service.environment_id().to_owned();
        let now = Utc::now().timestamp();
        let poll_proof = self.signing_key.sign_jwt(
            HOST_REQUEST_TYP,
            &json!({
                "iss": env_issuer(&env_id),
                "aud": base,
                "sub": env_id,
                "jti": Uuid::new_v4().to_string(),
                "iat": now,
                "exp": now + 120,
                "action": "poll",
                "requestId": pending.request_id,
                "environmentId": env_id,
            }),
        )?;
        let resp = client
            .get(format!(
                "{base}/api/v1/host-requests/{}",
                pending.request_id
            ))
            .header("X-Kivio-Host-Proof", &poll_proof)
            .send()
            .await
            .map_err(|e| format!("poll host request: {e}"))?;
        if !resp.status().is_success() {
            return Ok(None);
        }
        let body: Value = resp.json().await.map_err(|e| e.to_string())?;
        let Some(challenge) = body
            .get("challenge")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        else {
            return Ok(None);
        };

        let link_proof = self
            .generate_link_proof(&base, Some(challenge), None)
            .await?;
        let claim_resp = client
            .post(format!(
                "{base}/api/v1/host-requests/{}/link",
                pending.request_id
            ))
            .json(&json!({ "proof": link_proof }))
            .send()
            .await
            .map_err(|e| format!("claim approved host request: {e}"))?;
        if !claim_resp.status().is_success() {
            return Err(format!(
                "claim host request returned HTTP {}",
                claim_resp.status()
            ));
        }
        let claim_body: Value = claim_resp.json().await.map_err(|e| e.to_string())?;
        let mut next = apply_link_response(cfg, &base, &base, None, &claim_body);
        next.pending_host_request = None;
        Ok(Some(next))
    }

    async fn run_single_tunnel_session(
        &self,
        cfg: &StoredCloudLinkConfig,
        cancel: &CancellationToken,
        reconcile_rx: &mut watch::Receiver<u64>,
    ) -> Result<(), String> {
        let Some(cred) = cfg.environment_credential.as_deref() else {
            return Ok(());
        };
        let ws_url = cfg
            .tunnel_connect_url
            .clone()
            .unwrap_or_else(|| derive_ws_url(&cfg.relay_url, "/api/v1/tunnel/connect"));
        let env_id = self.descriptor_service.environment_id().to_owned();
        let relay_issuer = cfg
            .relay_issuer
            .clone()
            .unwrap_or_else(|| normalize_relay_issuer(&cfg.relay_url));
        let update_restart = consume_update_restart_marker(&self.app_data_dir);
        let now_sec = Utc::now().timestamp();
        let tunnel_proof = self.signing_key.sign_jwt(
            TUNNEL_AUTH_TYP,
            &json!({
                "iss": env_issuer(&env_id),
                "aud": relay_issuer,
                "sub": env_id,
                "jti": Uuid::new_v4().to_string(),
                "iat": now_sec,
                "exp": now_sec + 120,
                "environmentId": env_id,
                "updateRestart": update_restart,
            }),
        )?;

        let mut request = ws_url
            .as_str()
            .into_client_request()
            .map_err(|e| format!("invalid tunnel URL {ws_url}: {e}"))?;
        request.headers_mut().insert(
            "authorization",
            HeaderValue::from_str(&format!("Bearer {cred}"))
                .map_err(|_| "invalid environment credential header".to_owned())?,
        );
        request.headers_mut().insert(
            "x-kivio-tunnel-proof",
            HeaderValue::from_str(&tunnel_proof)
                .map_err(|_| "invalid tunnel proof header".to_owned())?,
        );

        let (ws_stream, _) = tokio::time::timeout(
            Duration::from_secs(15),
            tokio_tungstenite::connect_async(request),
        )
        .await
        .map_err(|_| format!("connect timeout to {ws_url}"))?
        .map_err(|e| format!("tunnel connect failed: {e}"))?;

        let (router, local_ws_port, internal_ws_secret) = {
            let mut rt = self.runtime.lock();
            rt.tunnel_connected = true;
            rt.last_error = None;
            (
                rt.local_router.clone(),
                rt.local_ws_port,
                rt.internal_ws_secret.clone(),
            )
        };
        let Some(router) = router else {
            return Err("local host router not attached yet".into());
        };
        self.notify_snapshot_changed();

        if cfg.hold_webhooks_while_offline {
            let wake_relay = cfg.relay_url.clone();
            let wake_cred = cred.to_owned();
            let wake_env_id = env_id.clone();
            tokio::spawn(async move {
                if let Ok(client) = build_relay_http_client(&wake_relay, Duration::from_secs(8)) {
                    let base = normalize_relay_issuer(&wake_relay);
                    let _ = client
                        .post(format!(
                            "{base}/api/v1/environments/{wake_env_id}/hooks/wake"
                        ))
                        .bearer_auth(wake_cred)
                        .send()
                        .await;
                }
            });
        }

        let (mut ws_sink, mut ws_source) = ws_stream.split();
        let (out_tx, mut out_rx) = mpsc::channel::<TunnelFrame>(256);

        send_tunnel_frame(
            &mut ws_sink,
            &TunnelFrame::Hello {
                protocol_version: 1,
                environment_id: env_id.clone(),
                generation: 0,
                initial_stream_window: INITIAL_TUNNEL_STREAM_WINDOW,
            },
        )
        .await?;

        let mut http_streams: HashMap<u32, PendingInboundHttp> = HashMap::new();
        let mut ws_streams: HashMap<u32, mpsc::Sender<TunnelFrame>> = HashMap::new();
        let mut ping_seq = 0u64;
        let mut ping_interval = tokio::time::interval(Duration::from_secs(25));
        ping_interval.tick().await;

        let res = loop {
            tokio::select! {
                _ = cancel.cancelled() => break Ok(()),
                _ = reconcile_rx.changed() => break Ok(()),
                _ = ping_interval.tick() => {
                    ping_seq += 1;
                    let frame = TunnelFrame::Ping {
                        seq: ping_seq,
                        sent_at_ms: Utc::now().timestamp_millis(),
                    };
                    if send_tunnel_frame(&mut ws_sink, &frame).await.is_err() {
                        break Err("tunnel ping write failed".into());
                    }
                }
                Some(out_frame) = out_rx.recv() => {
                    if send_tunnel_frame(&mut ws_sink, &out_frame).await.is_err() {
                        break Err("tunnel outbound frame write failed".into());
                    }
                }
                incoming = ws_source.next() => {
                    let Some(msg) = incoming else {
                        break Err("tunnel socket EOF".into());
                    };
                    let msg = msg.map_err(|e| format!("tunnel read error: {e}"))?;
                    let Some(frame) = TunnelFrame::decode_ws_message(&msg)? else {
                        continue;
                    };
                    match frame {
                        TunnelFrame::Hello { generation, .. } => {
                            self.runtime.lock().tunnel_generation = Some(generation);
                        }
                        TunnelFrame::Ping { seq, sent_at_ms } => {
                            let _ = out_tx.try_send(TunnelFrame::Pong {
                                seq,
                                sent_at_ms,
                                echoed_at_ms: Some(Utc::now().timestamp_millis()),
                            });
                        }
                        TunnelFrame::Pong { .. } | TunnelFrame::StreamWindowUpdate { .. } => {}
                        TunnelFrame::HttpRequestStart {
                            stream_id,
                            method,
                            path_and_query,
                            headers,
                            end_stream,
                        } => {
                            if end_stream {
                                spawn_local_http_forward(
                                    router.clone(),
                                    out_tx.clone(),
                                    stream_id,
                                    method,
                                    path_and_query,
                                    headers,
                                    Vec::new(),
                                );
                            } else {
                                http_streams.insert(
                                    stream_id,
                                    PendingInboundHttp {
                                        method,
                                        path_and_query,
                                        headers,
                                        body: Vec::new(),
                                    },
                                );
                            }
                        }
                        TunnelFrame::HttpRequestBody {
                            stream_id,
                            end_stream,
                            ..
                        } => {
                            let chunk = frame.payload_bytes()?;
                            if !chunk.is_empty() {
                                let _ = out_tx.try_send(TunnelFrame::StreamWindowUpdate {
                                    stream_id,
                                    delta_bytes: chunk.len() as u32,
                                });
                            }
                            if let Some(mut pending) = http_streams.remove(&stream_id) {
                                pending.body.extend_from_slice(&chunk);
                                if end_stream {
                                    spawn_local_http_forward(
                                        router.clone(),
                                        out_tx.clone(),
                                        stream_id,
                                        pending.method,
                                        pending.path_and_query,
                                        pending.headers,
                                        pending.body,
                                    );
                                } else {
                                    http_streams.insert(stream_id, pending);
                                }
                            }
                        }
                        TunnelFrame::WsOpen {
                            stream_id,
                            path_and_query,
                            headers,
                            subprotocols,
                        } => {
                            let (stream_tx, stream_rx) = mpsc::channel(128);
                            ws_streams.insert(stream_id, stream_tx);
                            spawn_local_ws_forward(
                                local_ws_port,
                                internal_ws_secret.clone(),
                                out_tx.clone(),
                                stream_rx,
                                stream_id,
                                path_and_query,
                                headers,
                                subprotocols,
                            );
                        }
                        TunnelFrame::WsFrame { stream_id, .. } => {
                            if let Some(tx) = ws_streams.get(&stream_id) {
                                let len = frame.payload_bytes().map(|b| b.len()).unwrap_or(0);
                                if len > 0 {
                                    let _ = out_tx.try_send(TunnelFrame::StreamWindowUpdate {
                                        stream_id,
                                        delta_bytes: len as u32,
                                    });
                                }
                                let _ = tx.send(frame).await;
                            }
                        }
                        TunnelFrame::WsClose { stream_id, .. } => {
                            if let Some(tx) = ws_streams.remove(&stream_id) {
                                let _ = tx.send(frame).await;
                            }
                        }
                        TunnelFrame::StreamReset { stream_id, .. } => {
                            http_streams.remove(&stream_id);
                            ws_streams.remove(&stream_id);
                        }
                        _ => {}
                    }
                }
            }
        };

        self.runtime.lock().tunnel_connected = false;
        self.notify_snapshot_changed();
        res
    }
}

struct PendingInboundHttp {
    method: String,
    path_and_query: String,
    headers: Vec<[String; 2]>,
    body: Vec<u8>,
}

async fn send_tunnel_frame<S>(sink: &mut S, frame: &TunnelFrame) -> Result<(), String>
where
    S: futures::Sink<WsMessage> + Unpin,
    S::Error: std::fmt::Display,
{
    let bin = frame.encode_binary()?;
    sink.send(WsMessage::Binary(bin.into()))
        .await
        .map_err(|e| e.to_string())
}

fn spawn_local_http_forward(
    mut router: Router,
    out_tx: mpsc::Sender<TunnelFrame>,
    stream_id: u32,
    method: String,
    path_and_query: String,
    headers: Vec<[String; 2]>,
    body_bytes: Vec<u8>,
) {
    tokio::spawn(async move {
        let path = if path_and_query.starts_with('/') {
            path_and_query
        } else {
            format!("/{path_and_query}")
        };
        let parsed_method = Method::from_bytes(method.as_bytes()).unwrap_or(Method::GET);
        let mut builder = Request::builder().method(parsed_method).uri(&path);
        for [k, v] in &headers {
            if let (Ok(name), Ok(val)) = (
                HeaderName::from_bytes(k.as_bytes()),
                HeaderValue::from_str(v),
            ) {
                builder = builder.header(name, val);
            }
        }
        let Ok(mut req) = builder.body(Body::from(body_bytes)) else {
            let _ = out_tx
                .send(TunnelFrame::StreamReset {
                    stream_id,
                    reason: "invalid_http_request".into(),
                })
                .await;
            return;
        };
        req.extensions_mut()
            .insert(ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 0))));
        req.extensions_mut().insert(TrustedTunnelExtension);

        let resp = match router.call(req).await {
            Ok(resp) => resp,
            Err(infallible) => match infallible {},
        };

        let status = resp.status().as_u16();
        let resp_headers: Vec<[String; 2]> = resp
            .headers()
            .iter()
            .filter_map(|(k, v)| Some([k.as_str().to_owned(), v.to_str().ok()?.to_owned()]))
            .collect();

        let mut body_stream = resp.into_body().into_data_stream();
        let first_chunk = body_stream.next().await;
        match first_chunk {
            None => {
                let _ = out_tx
                    .send(TunnelFrame::HttpResponseStart {
                        stream_id,
                        status,
                        headers: resp_headers,
                        end_stream: true,
                    })
                    .await;
            }
            Some(Ok(first_bytes)) => {
                let _ = out_tx
                    .send(TunnelFrame::HttpResponseStart {
                        stream_id,
                        status,
                        headers: resp_headers,
                        end_stream: false,
                    })
                    .await;
                let mut prev = first_bytes.to_vec();
                while let Some(next_item) = body_stream.next().await {
                    match next_item {
                        Ok(next_bytes) => {
                            if !prev.is_empty() {
                                for piece in prev.chunks(64 * 1024) {
                                    if out_tx
                                        .send(TunnelFrame::http_response_body(
                                            stream_id,
                                            piece.to_vec(),
                                            false,
                                        ))
                                        .await
                                        .is_err()
                                    {
                                        return;
                                    }
                                }
                            }
                            prev = next_bytes.to_vec();
                        }
                        Err(_) => break,
                    }
                }
                let chunks: Vec<&[u8]> = if prev.is_empty() {
                    vec![&[]]
                } else {
                    prev.chunks(64 * 1024).collect()
                };
                let last_idx = chunks.len() - 1;
                for (idx, piece) in chunks.into_iter().enumerate() {
                    if out_tx
                        .send(TunnelFrame::http_response_body(
                            stream_id,
                            piece.to_vec(),
                            idx == last_idx,
                        ))
                        .await
                        .is_err()
                    {
                        return;
                    }
                }
            }
            Some(Err(_)) => {
                let _ = out_tx
                    .send(TunnelFrame::HttpResponseStart {
                        stream_id,
                        status: 502,
                        headers: vec![],
                        end_stream: true,
                    })
                    .await;
            }
        }
    });
}

#[allow(clippy::too_many_arguments)]
fn spawn_local_ws_forward(
    local_ws_port: Option<u16>,
    internal_ws_secret: String,
    out_tx: mpsc::Sender<TunnelFrame>,
    mut in_rx: mpsc::Receiver<TunnelFrame>,
    stream_id: u32,
    path_and_query: String,
    headers: Vec<[String; 2]>,
    subprotocols: Vec<String>,
) {
    tokio::spawn(async move {
        let Some(port) = local_ws_port else {
            let _ = out_tx
                .send(TunnelFrame::WsOpenAck {
                    stream_id,
                    status: 503,
                    selected_subprotocol: None,
                    headers: vec![],
                })
                .await;
            return;
        };
        let path = if path_and_query.starts_with('/') {
            path_and_query
        } else {
            format!("/{path_and_query}")
        };
        let local_url = format!("ws://127.0.0.1:{port}{path}");
        let Ok(mut req) = local_url.as_str().into_client_request() else {
            let _ = out_tx
                .send(TunnelFrame::WsOpenAck {
                    stream_id,
                    status: 400,
                    selected_subprotocol: None,
                    headers: vec![],
                })
                .await;
            return;
        };
        for [k, v] in &headers {
            let lower = k.to_ascii_lowercase();
            // Keep WebSocket handshake headers owned by tungstenite while forwarding auth/origin/prefix headers!
            if matches!(
                lower.as_str(),
                "host"
                    | "connection"
                    | "upgrade"
                    | "sec-websocket-key"
                    | "sec-websocket-version"
                    | "sec-websocket-extensions"
            ) {
                continue;
            }
            if let (Ok(name), Ok(val)) = (
                HeaderName::from_bytes(k.as_bytes()),
                HeaderValue::from_str(v),
            ) {
                req.headers_mut().insert(name, val);
            }
        }
        if !subprotocols.is_empty() {
            if let Ok(val) = HeaderValue::from_str(&subprotocols.join(", ")) {
                req.headers_mut().insert("sec-websocket-protocol", val);
            }
        }
        if let Ok(secret_val) = HeaderValue::from_str(&internal_ws_secret) {
            req.headers_mut()
                .insert("x-kivio-trusted-tunnel", secret_val);
        }

        match tokio_tungstenite::connect_async(req).await {
            Ok((local_ws, handshake_resp)) => {
                let selected = handshake_resp
                    .headers()
                    .get("sec-websocket-protocol")
                    .and_then(|v| v.to_str().ok())
                    .map(str::to_owned);
                if out_tx
                    .send(TunnelFrame::WsOpenAck {
                        stream_id,
                        status: 101,
                        selected_subprotocol: selected,
                        headers: vec![],
                    })
                    .await
                    .is_err()
                {
                    return;
                }
                let (mut local_sink, mut local_source) = local_ws.split();
                loop {
                    tokio::select! {
                        Some(frame) = in_rx.recv() => match frame {
                            TunnelFrame::WsFrame { ref frame_kind, .. } => {
                                let Ok(bytes) = frame.payload_bytes() else { break };
                                let msg = match frame_kind.as_str() {
                                    "text" => match String::from_utf8(bytes) {
                                        Ok(s) => WsMessage::Text(s.into()),
                                        Err(e) => WsMessage::Binary(e.into_bytes().into()),
                                    },
                                    "ping" => WsMessage::Ping(bytes.into()),
                                    "pong" => WsMessage::Pong(bytes.into()),
                                    _ => WsMessage::Binary(bytes.into()),
                                };
                                if local_sink.send(msg).await.is_err() {
                                    break;
                                }
                            }
                            TunnelFrame::WsClose { .. } => {
                                let _ = local_sink.send(WsMessage::Close(None)).await;
                                break;
                            }
                            _ => {}
                        },
                        local_msg = local_source.next() => match local_msg {
                            Some(Ok(WsMessage::Text(text))) => {
                                if out_tx.send(TunnelFrame::ws_frame(stream_id, "text", text.as_bytes().to_vec())).await.is_err() {
                                    break;
                                }
                            }
                            Some(Ok(WsMessage::Binary(bin))) => {
                                if out_tx.send(TunnelFrame::ws_frame(stream_id, "binary", bin.to_vec())).await.is_err() {
                                    break;
                                }
                            }
                            Some(Ok(WsMessage::Ping(bin))) => {
                                if out_tx.send(TunnelFrame::ws_frame(stream_id, "ping", bin.to_vec())).await.is_err() {
                                    break;
                                }
                            }
                            Some(Ok(WsMessage::Pong(bin))) => {
                                if out_tx.send(TunnelFrame::ws_frame(stream_id, "pong", bin.to_vec())).await.is_err() {
                                    break;
                                }
                            }
                            Some(Ok(WsMessage::Close(close_opt))) => {
                                let _ = out_tx.send(TunnelFrame::WsClose {
                                    stream_id,
                                    code: close_opt.as_ref().map(|c| c.code.into()),
                                    reason: close_opt.map(|c| c.reason.to_string()),
                                }).await;
                                break;
                            }
                            Some(Ok(WsMessage::Frame(_))) => {}
                            Some(Err(_)) | None => {
                                let _ = out_tx.send(TunnelFrame::WsClose {
                                    stream_id,
                                    code: Some(1000),
                                    reason: None,
                                }).await;
                                break;
                            }
                        }
                    }
                }
            }
            Err(tokio_tungstenite::tungstenite::Error::Http(resp)) => {
                let _ = out_tx
                    .send(TunnelFrame::WsOpenAck {
                        stream_id,
                        status: resp.status().as_u16(),
                        selected_subprotocol: None,
                        headers: vec![],
                    })
                    .await;
            }
            Err(_) => {
                let _ = out_tx
                    .send(TunnelFrame::WsOpenAck {
                        stream_id,
                        status: 502,
                        selected_subprotocol: None,
                        headers: vec![],
                    })
                    .await;
            }
        }
    });
}

fn build_relay_http_client(base_url: &str, timeout: Duration) -> Result<reqwest::Client, String> {
    let lower = base_url.trim().to_ascii_lowercase();
    let is_loopback = lower.starts_with("http://127.0.0.1")
        || lower.starts_with("https://127.0.0.1")
        || lower.starts_with("http://localhost")
        || lower.starts_with("https://localhost")
        || lower.starts_with("http://[::1]")
        || lower.starts_with("https://[::1]");
    let mut builder = reqwest::Client::builder().timeout(timeout);
    if is_loopback {
        builder = builder.no_proxy();
    }
    builder
        .build()
        .map_err(|e| format!("build HTTP client: {e}"))
}

fn derive_ws_url(http_base: &str, suffix_path: &str) -> String {
    let trimmed = http_base.trim().trim_end_matches('/');
    let ws_base = if let Some(rest) = trimmed.strip_prefix("https://") {
        format!("wss://{rest}")
    } else if let Some(rest) = trimmed.strip_prefix("http://") {
        format!("ws://{rest}")
    } else {
        trimmed.to_owned()
    };
    format!("{ws_base}/{}", suffix_path.trim_start_matches('/'))
}

fn apply_link_response(
    base_cfg: &StoredCloudLinkConfig,
    relay_url: &str,
    default_issuer: &str,
    fallback_mint_pk: Option<String>,
    body: &Value,
) -> StoredCloudLinkConfig {
    let endpoint = body.get("endpoint").and_then(|ep| {
        let http = ep.get("httpBaseUrl")?.as_str()?.to_owned();
        let ws = ep
            .get("wsBaseUrl")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .unwrap_or_else(|| derive_ws_url(&http, ""));
        let kind = ep
            .get("providerKind")
            .and_then(Value::as_str)
            .unwrap_or("kivio_tunnel")
            .to_owned();
        Some(CloudEndpointUrls {
            http_base_url: http,
            ws_base_url: ws,
            provider_kind: kind,
        })
    });
    StoredCloudLinkConfig {
        enabled: true,
        relay_url: relay_url.to_owned(),
        relay_issuer: body
            .get("relayIssuer")
            .and_then(Value::as_str)
            .map(normalize_relay_issuer)
            .or_else(|| Some(normalize_relay_issuer(default_issuer))),
        cloud_user_id: body
            .get("cloudUserId")
            .and_then(Value::as_str)
            .map(str::to_owned),
        cloud_mint_public_key: body
            .get("cloudMintPublicKey")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .or(fallback_mint_pk),
        environment_credential: body
            .get("environmentCredential")
            .and_then(Value::as_str)
            .map(str::to_owned),
        tunnel_connect_url: body
            .get("tunnelConnectUrl")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .or_else(|| Some(derive_ws_url(relay_url, "/api/v1/tunnel/connect"))),
        endpoint,
        label: body
            .get("label")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .or_else(|| base_cfg.label.clone()),
        hold_webhooks_while_offline: base_cfg.hold_webhooks_while_offline,
        notifications_enabled: base_cfg.notifications_enabled,
        pending_host_request: None,
    }
}

#[allow(dead_code)]
fn _keep_descriptor_import(_: &ExecutionEnvironmentDescriptor) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tunnel_frame_binary_v1_and_json_roundtrip_all_13_variants() {
        let frames = vec![
            TunnelFrame::Hello {
                protocol_version: 1,
                environment_id: "env-1".into(),
                generation: 7,
                initial_stream_window: 262_144,
            },
            TunnelFrame::Ping {
                seq: 9,
                sent_at_ms: 123_456,
            },
            TunnelFrame::Pong {
                seq: 9,
                sent_at_ms: 123_456,
                echoed_at_ms: Some(123_460),
            },
            TunnelFrame::HttpRequestStart {
                stream_id: 3,
                method: "POST".into(),
                path_and_query: "/oauth/token".into(),
                headers: vec![["content-type".into(), "application/json".into()]],
                end_stream: false,
            },
            TunnelFrame::http_response_body(3, b"{\"ok\":true}".to_vec(), true),
            TunnelFrame::WsOpen {
                stream_id: 5,
                path_and_query: "/ws/v1?ticket=abc".into(),
                headers: vec![],
                subprotocols: vec![],
            },
            TunnelFrame::WsOpenAck {
                stream_id: 5,
                status: 101,
                selected_subprotocol: None,
                headers: vec![],
            },
            TunnelFrame::ws_frame(5, "text", b"{\"_tag\":\"Ping\"}".to_vec()),
            TunnelFrame::WsClose {
                stream_id: 5,
                code: Some(1000),
                reason: Some("normal".into()),
            },
            TunnelFrame::StreamWindowUpdate {
                stream_id: 5,
                delta_bytes: 4096,
            },
            TunnelFrame::StreamReset {
                stream_id: 5,
                reason: "cancelled".into(),
            },
        ];

        for frame in frames {
            let bin = frame.encode_binary().unwrap();
            let decoded_bin = TunnelFrame::decode_binary(&bin).unwrap();
            assert_eq!(
                frame.payload_bytes().unwrap(),
                decoded_bin.payload_bytes().unwrap()
            );

            let json_str = serde_json::to_string(&frame).unwrap();
            let decoded_json = TunnelFrame::decode_ws_message(&WsMessage::Text(json_str.into()))
                .unwrap()
                .unwrap();
            assert_eq!(
                frame.payload_bytes().unwrap(),
                decoded_json.payload_bytes().unwrap()
            );
        }
    }

    #[test]
    fn update_restart_marker_is_consumed_once() {
        let dir = tempfile::tempdir().unwrap();
        assert!(!consume_update_restart_marker(dir.path()));
        write_update_restart_marker(dir.path()).unwrap();
        assert!(consume_update_restart_marker(dir.path()));
        assert!(!consume_update_restart_marker(dir.path()));
    }

    #[tokio::test]
    async fn awareness_defaults_enabled_and_publishes_redacted_completed_failed_and_cancel_clear() {
        use axum::{extract::State, routing::post, Json, Router};
        use std::sync::Arc;
        use tokio::sync::Mutex as AsyncMutex;

        assert!(
            StoredCloudLinkConfig::default().notifications_enabled,
            "StoredCloudLinkConfig must default notifications_enabled to true"
        );

        let received = Arc::new(AsyncMutex::new(Vec::<Value>::new()));
        let app =
            Router::new()
                .route(
                    "/api/v1/activity/publish",
                    post(
                        |State(store): State<Arc<AsyncMutex<Vec<Value>>>>,
                         Json(body): Json<Value>| async move {
                            store.lock().await.push(body);
                            Json(json!({ "ok": true }))
                        },
                    ),
                )
                .with_state(Arc::clone(&received));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let dir = tempfile::tempdir().unwrap();
        let desc = Arc::new(
            EnvironmentDescriptorService::new(dir.path().to_path_buf(), "Studio Host".into())
                .unwrap(),
        );
        let auth = Arc::new(EnvironmentAuthStore::load_or_init(dir.path()).unwrap());
        let connector = KivioLinkHostConnector::load(dir.path().to_path_buf(), desc, auth).unwrap();

        let relay_url = format!("http://{addr}");
        connector
            .save_config(StoredCloudLinkConfig {
                enabled: true,
                relay_url: relay_url.clone(),
                relay_issuer: Some(relay_url),
                environment_credential: Some("env-cred-test".into()),
                label: Some("Studio Host".into()),
                ..Default::default()
            })
            .unwrap();

        use crate::chat::protocol::{
            ChatProtocolEvent, ChatProtocolScope, ChatRunEvent, ChatRunEventEnvelope,
            CHAT_PROTOCOL_VERSION,
        };
        let mk_run_ev = |event: ChatRunEvent| {
            ChatProtocolEvent::Run(ChatRunEventEnvelope {
                protocol_version: CHAT_PROTOCOL_VERSION,
                scope: ChatProtocolScope::Run,
                conversation_id: "conv_awareness_1".into(),
                run_id: "run_1".into(),
                seq: 1,
                base_revision: 1,
                message_id: "msg_1".into(),
                event,
            })
        };

        connector.observe_protocol_for_awareness(&mk_run_ev(ChatRunEvent::RunCompleted {
            full: String::new(),
            conversation_revision: 2,
        }));
        connector.observe_protocol_for_awareness(&mk_run_ev(ChatRunEvent::RunFailed {
            error: "sensitive /Users/private/secret_key stacktrace".into(),
            full: String::new(),
            conversation_revision: 2,
        }));
        connector.observe_protocol_for_awareness(&mk_run_ev(ChatRunEvent::RunCancelled {
            full: String::new(),
            conversation_revision: 2,
        }));

        tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                if received.lock().await.len() >= 3 {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("3 awareness updates published");

        let payloads = received.lock().await.clone();
        let phases: Vec<Option<String>> = payloads
            .iter()
            .map(|p| {
                p.get("state")
                    .and_then(|s| s.get("phase"))
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            })
            .collect();
        assert!(phases.contains(&Some("completed".into())));
        assert!(phases.contains(&Some("failed".into())));
        assert!(phases.contains(&None));

        let raw_serialized = serde_json::to_string(&payloads).unwrap();
        assert!(
            !raw_serialized.contains("secret_key"),
            "failed run awareness must redact raw error strings"
        );
    }
}
