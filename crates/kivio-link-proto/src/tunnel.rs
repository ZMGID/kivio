use base64::engine::general_purpose::STANDARD as BASE64_STD;
use base64::Engine;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::fmt;

pub const TUNNEL_PROTOCOL_VERSION: u8 = 1;
pub const DEFAULT_INITIAL_STREAM_WINDOW: u32 = 262_144; // 256 KiB per stream
pub const MAX_TUNNEL_CHUNK_BYTES: usize = 65_536; // 64 KiB max chunk payload
pub const TUNNEL_IDLE_PING_INTERVAL_SECS: u64 = 25;

const TAG_HELLO: u8 = 1;
const TAG_PING: u8 = 2;
const TAG_PONG: u8 = 3;
const TAG_HTTP_REQ_START: u8 = 4;
const TAG_HTTP_REQ_BODY: u8 = 5;
const TAG_HTTP_RES_START: u8 = 6;
const TAG_HTTP_RES_BODY: u8 = 7;
const TAG_WS_OPEN: u8 = 8;
const TAG_WS_OPEN_ACK: u8 = 9;
const TAG_WS_FRAME: u8 = 10;
const TAG_WS_CLOSE: u8 = 11;
const TAG_STREAM_WINDOW_UPDATE: u8 = 12;
const TAG_STREAM_RESET: u8 = 13;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WsTunnelFrameKind {
    Text,
    Binary,
    Ping,
    Pong,
}

mod base64_bytes {
    use super::*;

    pub fn serialize<S: Serializer>(bytes: &[u8], serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&BASE64_STD.encode(bytes))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<u8>, D::Error> {
        let encoded = String::deserialize(deserializer)?;
        BASE64_STD
            .decode(encoded.as_bytes())
            .or_else(|_| {
                base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(encoded.as_bytes())
            })
            .map_err(serde::de::Error::custom)
    }
}

/// Multiplexed reverse-tunnel wire frame (`kivio_tunnel` over WebSocket).
/// Supports BOTH compact v1 binary frames (`encode_binary` / `decode_binary`, zero base64 overhead
/// for HTTP body chunks and raw WebSocket stream payloads) AND JSON text frames via `serde`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
pub enum TunnelFrame {
    #[serde(rename_all = "camelCase")]
    Hello {
        protocol_version: u8,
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
        echoed_at_ms: i64,
    },
    #[serde(rename_all = "camelCase")]
    HttpRequestStart {
        stream_id: u32,
        method: String,
        path_and_query: String,
        headers: Vec<(String, String)>,
        end_stream: bool,
    },
    #[serde(rename_all = "camelCase")]
    HttpRequestBody {
        stream_id: u32,
        #[serde(rename = "dataBase64", with = "base64_bytes")]
        data: Vec<u8>,
        end_stream: bool,
    },
    #[serde(rename_all = "camelCase")]
    HttpResponseStart {
        stream_id: u32,
        status: u16,
        headers: Vec<(String, String)>,
        end_stream: bool,
    },
    #[serde(rename_all = "camelCase")]
    HttpResponseBody {
        stream_id: u32,
        #[serde(rename = "dataBase64", with = "base64_bytes")]
        data: Vec<u8>,
        end_stream: bool,
    },
    #[serde(rename_all = "camelCase")]
    WsOpen {
        stream_id: u32,
        path_and_query: String,
        headers: Vec<(String, String)>,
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
        headers: Vec<(String, String)>,
    },
    #[serde(rename_all = "camelCase")]
    WsFrame {
        stream_id: u32,
        frame_kind: WsTunnelFrameKind,
        #[serde(rename = "dataBase64", with = "base64_bytes")]
        data: Vec<u8>,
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TunnelWireError {
    FrameTooShort,
    UnsupportedVersion(u8),
    UnknownTag(u8),
    MetaBoundsInvalid,
    Json(String),
    WindowOverflow,
}

impl fmt::Display for TunnelWireError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::FrameTooShort => write!(f, "tunnel binary frame shorter than 10-byte header"),
            Self::UnsupportedVersion(v) => write!(f, "unsupported tunnel protocol version {v}"),
            Self::UnknownTag(tag) => write!(f, "unknown tunnel frame tag {tag}"),
            Self::MetaBoundsInvalid => write!(f, "tunnel frame metadata length exceeds buffer"),
            Self::Json(msg) => write!(f, "tunnel frame JSON error: {msg}"),
            Self::WindowOverflow => write!(f, "tunnel stream flow-control window overflow"),
        }
    }
}

impl std::error::Error for TunnelWireError {}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct BinaryHelloMeta {
    protocol_version: u8,
    environment_id: String,
    generation: i64,
    initial_stream_window: u32,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct BinaryPingMeta {
    seq: u64,
    sent_at_ms: i64,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct BinaryPongMeta {
    seq: u64,
    sent_at_ms: i64,
    echoed_at_ms: i64,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct BinaryHttpReqStartMeta {
    method: String,
    path_and_query: String,
    headers: Vec<(String, String)>,
    end_stream: bool,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct BinaryEndStreamMeta {
    end_stream: bool,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct BinaryHttpResStartMeta {
    status: u16,
    headers: Vec<(String, String)>,
    end_stream: bool,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct BinaryWsOpenMeta {
    path_and_query: String,
    headers: Vec<(String, String)>,
    #[serde(default)]
    subprotocols: Vec<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct BinaryWsOpenAckMeta {
    status: u16,
    #[serde(default)]
    selected_subprotocol: Option<String>,
    #[serde(default)]
    headers: Vec<(String, String)>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct BinaryWsFrameMeta {
    frame_kind: WsTunnelFrameKind,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct BinaryWsCloseMeta {
    code: Option<u16>,
    reason: Option<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct BinaryWindowMeta {
    delta_bytes: u32,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct BinaryResetMeta {
    reason: String,
}

fn pack_binary(tag: u8, stream_id: u32, meta_bytes: &[u8], payload: &[u8]) -> Vec<u8> {
    let meta_len = u32::try_from(meta_bytes.len()).expect("tunnel metadata fits u32");
    let mut buf = Vec::with_capacity(10 + meta_bytes.len() + payload.len());
    buf.push(TUNNEL_PROTOCOL_VERSION);
    buf.push(tag);
    buf.extend_from_slice(&stream_id.to_be_bytes());
    buf.extend_from_slice(&meta_len.to_be_bytes());
    buf.extend_from_slice(meta_bytes);
    buf.extend_from_slice(payload);
    buf
}

impl TunnelFrame {
    pub fn stream_id(&self) -> u32 {
        match self {
            Self::Hello { .. } | Self::Ping { .. } | Self::Pong { .. } => 0,
            Self::HttpRequestStart { stream_id, .. }
            | Self::HttpRequestBody { stream_id, .. }
            | Self::HttpResponseStart { stream_id, .. }
            | Self::HttpResponseBody { stream_id, .. }
            | Self::WsOpen { stream_id, .. }
            | Self::WsOpenAck { stream_id, .. }
            | Self::WsFrame { stream_id, .. }
            | Self::WsClose { stream_id, .. }
            | Self::StreamWindowUpdate { stream_id, .. }
            | Self::StreamReset { stream_id, .. } => *stream_id,
        }
    }

    pub fn payload_len(&self) -> usize {
        match self {
            Self::HttpRequestBody { data, .. }
            | Self::HttpResponseBody { data, .. }
            | Self::WsFrame { data, .. } => data.len(),
            _ => 0,
        }
    }

    /// Encodes into compact binary v1 wire layout:
    /// `[version: 1u8][tag: u8][stream_id: u32 BE][meta_len: u32 BE][meta_json][raw_payload]`
    pub fn encode_binary(&self) -> Vec<u8> {
        match self {
            Self::Hello {
                protocol_version,
                environment_id,
                generation,
                initial_stream_window,
            } => {
                let meta = serde_json::to_vec(&BinaryHelloMeta {
                    protocol_version: *protocol_version,
                    environment_id: environment_id.clone(),
                    generation: *generation,
                    initial_stream_window: *initial_stream_window,
                })
                .expect("serialize Hello meta");
                pack_binary(TAG_HELLO, 0, &meta, &[])
            }
            Self::Ping { seq, sent_at_ms } => {
                let meta = serde_json::to_vec(&BinaryPingMeta {
                    seq: *seq,
                    sent_at_ms: *sent_at_ms,
                })
                .expect("serialize Ping meta");
                pack_binary(TAG_PING, 0, &meta, &[])
            }
            Self::Pong {
                seq,
                sent_at_ms,
                echoed_at_ms,
            } => {
                let meta = serde_json::to_vec(&BinaryPongMeta {
                    seq: *seq,
                    sent_at_ms: *sent_at_ms,
                    echoed_at_ms: *echoed_at_ms,
                })
                .expect("serialize Pong meta");
                pack_binary(TAG_PONG, 0, &meta, &[])
            }
            Self::HttpRequestStart {
                stream_id,
                method,
                path_and_query,
                headers,
                end_stream,
            } => {
                let meta = serde_json::to_vec(&BinaryHttpReqStartMeta {
                    method: method.clone(),
                    path_and_query: path_and_query.clone(),
                    headers: headers.clone(),
                    end_stream: *end_stream,
                })
                .expect("serialize HttpRequestStart meta");
                pack_binary(TAG_HTTP_REQ_START, *stream_id, &meta, &[])
            }
            Self::HttpRequestBody {
                stream_id,
                data,
                end_stream,
            } => {
                let meta = serde_json::to_vec(&BinaryEndStreamMeta {
                    end_stream: *end_stream,
                })
                .expect("serialize HttpRequestBody meta");
                pack_binary(TAG_HTTP_REQ_BODY, *stream_id, &meta, data)
            }
            Self::HttpResponseStart {
                stream_id,
                status,
                headers,
                end_stream,
            } => {
                let meta = serde_json::to_vec(&BinaryHttpResStartMeta {
                    status: *status,
                    headers: headers.clone(),
                    end_stream: *end_stream,
                })
                .expect("serialize HttpResponseStart meta");
                pack_binary(TAG_HTTP_RES_START, *stream_id, &meta, &[])
            }
            Self::HttpResponseBody {
                stream_id,
                data,
                end_stream,
            } => {
                let meta = serde_json::to_vec(&BinaryEndStreamMeta {
                    end_stream: *end_stream,
                })
                .expect("serialize HttpResponseBody meta");
                pack_binary(TAG_HTTP_RES_BODY, *stream_id, &meta, data)
            }
            Self::WsOpen {
                stream_id,
                path_and_query,
                headers,
                subprotocols,
            } => {
                let meta = serde_json::to_vec(&BinaryWsOpenMeta {
                    path_and_query: path_and_query.clone(),
                    headers: headers.clone(),
                    subprotocols: subprotocols.clone(),
                })
                .expect("serialize WsOpen meta");
                pack_binary(TAG_WS_OPEN, *stream_id, &meta, &[])
            }
            Self::WsOpenAck {
                stream_id,
                status,
                selected_subprotocol,
                headers,
            } => {
                let meta = serde_json::to_vec(&BinaryWsOpenAckMeta {
                    status: *status,
                    selected_subprotocol: selected_subprotocol.clone(),
                    headers: headers.clone(),
                })
                .expect("serialize WsOpenAck meta");
                pack_binary(TAG_WS_OPEN_ACK, *stream_id, &meta, &[])
            }
            Self::WsFrame {
                stream_id,
                frame_kind,
                data,
            } => {
                let meta = serde_json::to_vec(&BinaryWsFrameMeta {
                    frame_kind: *frame_kind,
                })
                .expect("serialize WsFrame meta");
                pack_binary(TAG_WS_FRAME, *stream_id, &meta, data)
            }
            Self::WsClose {
                stream_id,
                code,
                reason,
            } => {
                let meta = serde_json::to_vec(&BinaryWsCloseMeta {
                    code: *code,
                    reason: reason.clone(),
                })
                .expect("serialize WsClose meta");
                pack_binary(TAG_WS_CLOSE, *stream_id, &meta, &[])
            }
            Self::StreamWindowUpdate {
                stream_id,
                delta_bytes,
            } => {
                let meta = serde_json::to_vec(&BinaryWindowMeta {
                    delta_bytes: *delta_bytes,
                })
                .expect("serialize StreamWindowUpdate meta");
                pack_binary(TAG_STREAM_WINDOW_UPDATE, *stream_id, &meta, &[])
            }
            Self::StreamReset { stream_id, reason } => {
                let meta = serde_json::to_vec(&BinaryResetMeta {
                    reason: reason.clone(),
                })
                .expect("serialize StreamReset meta");
                pack_binary(TAG_STREAM_RESET, *stream_id, &meta, &[])
            }
        }
    }

    pub fn decode_binary(bytes: &[u8]) -> Result<Self, TunnelWireError> {
        if bytes.len() < 10 {
            return Err(TunnelWireError::FrameTooShort);
        }
        let version = bytes[0];
        if version != TUNNEL_PROTOCOL_VERSION {
            return Err(TunnelWireError::UnsupportedVersion(version));
        }
        let tag = bytes[1];
        let stream_id = u32::from_be_bytes([bytes[2], bytes[3], bytes[4], bytes[5]]);
        let meta_len = u32::from_be_bytes([bytes[6], bytes[7], bytes[8], bytes[9]]) as usize;
        let payload_offset = 10usize
            .checked_add(meta_len)
            .ok_or(TunnelWireError::MetaBoundsInvalid)?;
        if payload_offset > bytes.len() {
            return Err(TunnelWireError::MetaBoundsInvalid);
        }
        let meta_slice = &bytes[10..payload_offset];
        let payload = &bytes[payload_offset..];
        let parse_json = |e: serde_json::Error| TunnelWireError::Json(e.to_string());

        match tag {
            TAG_HELLO => {
                let m: BinaryHelloMeta = serde_json::from_slice(meta_slice).map_err(parse_json)?;
                Ok(Self::Hello {
                    protocol_version: m.protocol_version,
                    environment_id: m.environment_id,
                    generation: m.generation,
                    initial_stream_window: m.initial_stream_window,
                })
            }
            TAG_PING => {
                let m: BinaryPingMeta = serde_json::from_slice(meta_slice).map_err(parse_json)?;
                Ok(Self::Ping {
                    seq: m.seq,
                    sent_at_ms: m.sent_at_ms,
                })
            }
            TAG_PONG => {
                let m: BinaryPongMeta = serde_json::from_slice(meta_slice).map_err(parse_json)?;
                Ok(Self::Pong {
                    seq: m.seq,
                    sent_at_ms: m.sent_at_ms,
                    echoed_at_ms: m.echoed_at_ms,
                })
            }
            TAG_HTTP_REQ_START => {
                let m: BinaryHttpReqStartMeta =
                    serde_json::from_slice(meta_slice).map_err(parse_json)?;
                Ok(Self::HttpRequestStart {
                    stream_id,
                    method: m.method,
                    path_and_query: m.path_and_query,
                    headers: m.headers,
                    end_stream: m.end_stream,
                })
            }
            TAG_HTTP_REQ_BODY => {
                let m: BinaryEndStreamMeta =
                    serde_json::from_slice(meta_slice).map_err(parse_json)?;
                Ok(Self::HttpRequestBody {
                    stream_id,
                    data: payload.to_vec(),
                    end_stream: m.end_stream,
                })
            }
            TAG_HTTP_RES_START => {
                let m: BinaryHttpResStartMeta =
                    serde_json::from_slice(meta_slice).map_err(parse_json)?;
                Ok(Self::HttpResponseStart {
                    stream_id,
                    status: m.status,
                    headers: m.headers,
                    end_stream: m.end_stream,
                })
            }
            TAG_HTTP_RES_BODY => {
                let m: BinaryEndStreamMeta =
                    serde_json::from_slice(meta_slice).map_err(parse_json)?;
                Ok(Self::HttpResponseBody {
                    stream_id,
                    data: payload.to_vec(),
                    end_stream: m.end_stream,
                })
            }
            TAG_WS_OPEN => {
                let m: BinaryWsOpenMeta = serde_json::from_slice(meta_slice).map_err(parse_json)?;
                Ok(Self::WsOpen {
                    stream_id,
                    path_and_query: m.path_and_query,
                    headers: m.headers,
                    subprotocols: m.subprotocols,
                })
            }
            TAG_WS_OPEN_ACK => {
                let m: BinaryWsOpenAckMeta =
                    serde_json::from_slice(meta_slice).map_err(parse_json)?;
                Ok(Self::WsOpenAck {
                    stream_id,
                    status: m.status,
                    selected_subprotocol: m.selected_subprotocol,
                    headers: m.headers,
                })
            }
            TAG_WS_FRAME => {
                let m: BinaryWsFrameMeta =
                    serde_json::from_slice(meta_slice).map_err(parse_json)?;
                Ok(Self::WsFrame {
                    stream_id,
                    frame_kind: m.frame_kind,
                    data: payload.to_vec(),
                })
            }
            TAG_WS_CLOSE => {
                let m: BinaryWsCloseMeta =
                    serde_json::from_slice(meta_slice).map_err(parse_json)?;
                Ok(Self::WsClose {
                    stream_id,
                    code: m.code,
                    reason: m.reason,
                })
            }
            TAG_STREAM_WINDOW_UPDATE => {
                let m: BinaryWindowMeta = serde_json::from_slice(meta_slice).map_err(parse_json)?;
                Ok(Self::StreamWindowUpdate {
                    stream_id,
                    delta_bytes: m.delta_bytes,
                })
            }
            TAG_STREAM_RESET => {
                let m: BinaryResetMeta = serde_json::from_slice(meta_slice).map_err(parse_json)?;
                Ok(Self::StreamReset {
                    stream_id,
                    reason: m.reason,
                })
            }
            other => Err(TunnelWireError::UnknownTag(other)),
        }
    }

    pub fn encode_json(&self) -> Result<String, TunnelWireError> {
        serde_json::to_string(self).map_err(|e| TunnelWireError::Json(e.to_string()))
    }

    pub fn decode_json(text: &str) -> Result<Self, TunnelWireError> {
        serde_json::from_str(text).map_err(|e| TunnelWireError::Json(e.to_string()))
    }

    /// Decodes a WebSocket message payload transparently whether the peer sent Binary v1 framing
    /// or UTF-8 JSON text framing.
    pub fn decode_ws_message(is_binary: bool, bytes: &[u8]) -> Result<Self, TunnelWireError> {
        if is_binary {
            if bytes.first() == Some(&b'{') {
                return serde_json::from_slice(bytes)
                    .map_err(|e| TunnelWireError::Json(e.to_string()));
            }
            Self::decode_binary(bytes)
        } else {
            serde_json::from_slice(bytes).map_err(|e| TunnelWireError::Json(e.to_string()))
        }
    }
}

/// Per-stream flow-control window state machine supporting backpressure and automatic window replenishment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StreamWindow {
    initial_window: u32,
    send_available: u32,
    recv_unacked: u32,
}

impl Default for StreamWindow {
    fn default() -> Self {
        Self::new(DEFAULT_INITIAL_STREAM_WINDOW)
    }
}

impl StreamWindow {
    pub fn new(initial_window: u32) -> Self {
        let initial = initial_window.max(1024);
        Self {
            initial_window: initial,
            send_available: initial,
            recv_unacked: 0,
        }
    }

    pub fn send_available(&self) -> u32 {
        self.send_available
    }

    /// Consumes up to `requested` bytes from the send window, returning the permitted chunk size (`0` if window is exhausted).
    pub fn consume_send_budget(&mut self, requested: usize) -> usize {
        let allowed = requested
            .min(MAX_TUNNEL_CHUNK_BYTES)
            .min(self.send_available as usize);
        self.send_available -= allowed as u32;
        allowed
    }

    /// Credits outbound send window upon receiving `StreamWindowUpdate`.
    pub fn credit_send_window(&mut self, delta: u32) -> Result<u32, TunnelWireError> {
        if delta == 0 {
            return Ok(self.send_available);
        }
        self.send_available = self
            .send_available
            .checked_add(delta)
            .ok_or(TunnelWireError::WindowOverflow)?;
        Ok(self.send_available)
    }

    /// Records bytes consumed by local stream reader and returns `Some(delta_bytes)` when a
    /// `StreamWindowUpdate` frame should be emitted (>= 50% of initial window consumed).
    pub fn record_consumed(&mut self, bytes: usize) -> Option<u32> {
        let add = u32::try_from(bytes).unwrap_or(u32::MAX);
        self.recv_unacked = self.recv_unacked.saturating_add(add);
        let threshold = (self.initial_window / 2).max(1);
        if self.recv_unacked >= threshold {
            let delta = self.recv_unacked;
            self.recv_unacked = 0;
            Some(delta)
        } else {
            None
        }
    }
}
