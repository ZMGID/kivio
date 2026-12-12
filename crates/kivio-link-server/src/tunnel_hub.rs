use axum::body::Body;
use axum::extract::ws::{CloseFrame, Message as AxumWsMessage, WebSocket};
use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode};
use axum::response::Response;
use bytes::Bytes;
use futures::{SinkExt, Stream, StreamExt};
use kivio_link_proto::{
    StreamWindow, TunnelFrame, WsTunnelFrameKind, DEFAULT_INITIAL_STREAM_WINDOW,
    TUNNEL_IDLE_PING_INTERVAL_SECS, TUNNEL_PROTOCOL_VERSION,
};
use parking_lot::{Mutex, RwLock};
use std::collections::HashMap;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;
use tokio::sync::{mpsc, Notify};

use crate::crypto::now_epoch_ms;
use crate::db::LinkDatabase;
use crate::error::ApiError;

#[derive(Debug)]
pub enum InboundStreamEvent {
    HttpResponseStart {
        status: u16,
        headers: Vec<(String, String)>,
        end_stream: bool,
    },
    HttpResponseBody {
        data: Vec<u8>,
        end_stream: bool,
    },
    WsOpenAck {
        status: u16,
        selected_subprotocol: Option<String>,
        headers: Vec<(String, String)>,
    },
    WsFrame {
        frame_kind: WsTunnelFrameKind,
        data: Vec<u8>,
    },
    WsClose {
        code: Option<u16>,
        reason: Option<String>,
    },
    Reset {
        reason: String,
    },
    TunnelClosed,
}

#[derive(Debug)]
struct StreamFlowState {
    window: Mutex<StreamWindow>,
    notify: Notify,
    closed: AtomicBool,
}

impl StreamFlowState {
    fn new(initial_window: u32) -> Self {
        Self {
            window: Mutex::new(StreamWindow::new(initial_window)),
            notify: Notify::new(),
            closed: AtomicBool::new(false),
        }
    }

    fn credit_send(&self, delta: u32) {
        let _ = self.window.lock().credit_send_window(delta);
        self.notify.notify_waiters();
    }

    fn mark_closed(&self) {
        self.closed.store(true, Ordering::SeqCst);
        self.notify.notify_waiters();
    }

    fn record_consumed(&self, bytes: usize) -> Option<u32> {
        self.window.lock().record_consumed(bytes)
    }
}

struct RegisteredStream {
    inbound_tx: mpsc::UnboundedSender<InboundStreamEvent>,
    flow: Arc<StreamFlowState>,
}

pub struct TunnelSession {
    pub environment_id: String,
    pub user_id: String,
    pub generation: i64,
    outbound_tx: mpsc::Sender<TunnelFrame>,
    shutdown_tx: mpsc::Sender<()>,
    next_stream_id: AtomicU32,
    streams: Mutex<HashMap<u32, RegisteredStream>>,
    closed: AtomicBool,
}

impl std::fmt::Debug for TunnelSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TunnelSession")
            .field("environment_id", &self.environment_id)
            .field("generation", &self.generation)
            .finish_non_exhaustive()
    }
}

pub struct ActiveTunnelStream {
    pub stream_id: u32,
    session: Arc<TunnelSession>,
    inbound_rx: mpsc::UnboundedReceiver<InboundStreamEvent>,
    flow: Arc<StreamFlowState>,
    finished_cleanly: bool,
}

impl Drop for ActiveTunnelStream {
    fn drop(&mut self) {
        self.session.remove_stream(self.stream_id);
        if !self.finished_cleanly && !self.session.is_closed() {
            let _ = self.session.outbound_tx.try_send(TunnelFrame::StreamReset {
                stream_id: self.stream_id,
                reason: "stream_dropped".to_string(),
            });
        }
    }
}

impl ActiveTunnelStream {
    pub fn poll_recv_event(&mut self, cx: &mut Context<'_>) -> Poll<Option<InboundStreamEvent>> {
        let Poll::Ready(maybe_evt) = self.inbound_rx.poll_recv(cx) else {
            return Poll::Pending;
        };
        let Some(evt) = maybe_evt else {
            return Poll::Ready(None);
        };
        match &evt {
            InboundStreamEvent::HttpResponseStart {
                end_stream: true, ..
            }
            | InboundStreamEvent::HttpResponseBody {
                end_stream: true, ..
            }
            | InboundStreamEvent::WsClose { .. }
            | InboundStreamEvent::Reset { .. }
            | InboundStreamEvent::TunnelClosed => {
                self.finished_cleanly = true;
            }
            _ => {}
        }
        let consumed_len = match &evt {
            InboundStreamEvent::HttpResponseBody { data, .. }
            | InboundStreamEvent::WsFrame { data, .. } => data.len(),
            _ => 0,
        };
        if consumed_len > 0 {
            if let Some(delta) = self.flow.record_consumed(consumed_len) {
                let _ = self
                    .session
                    .outbound_tx
                    .try_send(TunnelFrame::StreamWindowUpdate {
                        stream_id: self.stream_id,
                        delta_bytes: delta,
                    });
            }
        }
        Poll::Ready(Some(evt))
    }

    pub async fn recv(&mut self) -> Option<InboundStreamEvent> {
        let evt = self.inbound_rx.recv().await?;
        match &evt {
            InboundStreamEvent::HttpResponseStart {
                end_stream: true, ..
            }
            | InboundStreamEvent::HttpResponseBody {
                end_stream: true, ..
            }
            | InboundStreamEvent::WsClose { .. }
            | InboundStreamEvent::Reset { .. }
            | InboundStreamEvent::TunnelClosed => {
                self.finished_cleanly = true;
            }
            _ => {}
        }
        let consumed_len = match &evt {
            InboundStreamEvent::HttpResponseBody { data, .. }
            | InboundStreamEvent::WsFrame { data, .. } => data.len(),
            _ => 0,
        };
        if consumed_len > 0 {
            if let Some(delta) = self.flow.record_consumed(consumed_len) {
                let _ = self
                    .session
                    .outbound_tx
                    .send(TunnelFrame::StreamWindowUpdate {
                        stream_id: self.stream_id,
                        delta_bytes: delta,
                    })
                    .await;
            }
        }
        Some(evt)
    }

    pub async fn send_http_request_body_chunk(
        &self,
        mut data: &[u8],
        end_stream: bool,
    ) -> Result<(), String> {
        if data.is_empty() {
            return self
                .session
                .send_frame(TunnelFrame::HttpRequestBody {
                    stream_id: self.stream_id,
                    data: Vec::new(),
                    end_stream,
                })
                .await;
        }
        while !data.is_empty() {
            let budget = self.acquire_send_budget(data.len()).await?;
            let (chunk, rest) = data.split_at(budget);
            data = rest;
            let is_last = data.is_empty() && end_stream;
            self.session
                .send_frame(TunnelFrame::HttpRequestBody {
                    stream_id: self.stream_id,
                    data: chunk.to_vec(),
                    end_stream: is_last,
                })
                .await?;
        }
        Ok(())
    }

    pub async fn send_ws_frame(
        &self,
        frame_kind: WsTunnelFrameKind,
        data: Vec<u8>,
    ) -> Result<(), String> {
        if !data.is_empty() {
            let mut remaining = data.len();
            while remaining > 0 {
                let granted = self.acquire_send_budget(remaining).await?;
                remaining -= granted;
            }
        }
        self.session
            .send_frame(TunnelFrame::WsFrame {
                stream_id: self.stream_id,
                frame_kind,
                data,
            })
            .await
    }

    pub async fn send_ws_close(&mut self, code: Option<u16>, reason: Option<String>) {
        self.finished_cleanly = true;
        let _ = self
            .session
            .send_frame(TunnelFrame::WsClose {
                stream_id: self.stream_id,
                code,
                reason,
            })
            .await;
    }

    async fn acquire_send_budget(&self, wanted: usize) -> Result<usize, String> {
        loop {
            if self.flow.closed.load(Ordering::SeqCst) || self.session.is_closed() {
                return Err("tunnel stream closed while awaiting flow-control window".to_string());
            }
            let notified = self.flow.notify.notified();
            {
                let mut guard = self.flow.window.lock();
                let granted = guard.consume_send_budget(wanted);
                if granted > 0 {
                    return Ok(granted);
                }
            }
            tokio::time::timeout(Duration::from_secs(30), notified)
                .await
                .map_err(|_| "timed out waiting for tunnel stream window update".to_string())?;
        }
    }
}

impl TunnelSession {
    pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::SeqCst)
    }

    pub fn open_stream(self: &Arc<Self>) -> Result<ActiveTunnelStream, String> {
        if self.is_closed() {
            return Err("tunnel session is closed".to_string());
        }
        let mut guard = self.streams.lock();
        let mut stream_id = self.next_stream_id.fetch_add(1, Ordering::Relaxed);
        if stream_id == 0 {
            stream_id = self.next_stream_id.fetch_add(1, Ordering::Relaxed);
        }
        let (inbound_tx, inbound_rx) = mpsc::unbounded_channel();
        let flow = Arc::new(StreamFlowState::new(DEFAULT_INITIAL_STREAM_WINDOW));
        guard.insert(
            stream_id,
            RegisteredStream {
                inbound_tx,
                flow: Arc::clone(&flow),
            },
        );
        drop(guard);

        Ok(ActiveTunnelStream {
            stream_id,
            session: Arc::clone(self),
            inbound_rx,
            flow,
            finished_cleanly: false,
        })
    }

    pub async fn send_frame(&self, frame: TunnelFrame) -> Result<(), String> {
        self.outbound_tx
            .send(frame)
            .await
            .map_err(|_| "tunnel connection closed".to_string())
    }

    fn remove_stream(&self, stream_id: u32) {
        if let Some(reg) = self.streams.lock().remove(&stream_id) {
            reg.flow.mark_closed();
        }
    }

    fn handle_inbound_frame(&self, frame: TunnelFrame) {
        match frame {
            TunnelFrame::Hello { .. } | TunnelFrame::Pong { .. } => {}
            TunnelFrame::Ping { seq, sent_at_ms } => {
                let _ = self.outbound_tx.try_send(TunnelFrame::Pong {
                    seq,
                    sent_at_ms,
                    echoed_at_ms: now_epoch_ms(),
                });
            }
            TunnelFrame::HttpResponseStart {
                stream_id,
                status,
                headers,
                end_stream,
            } => {
                let tx = self
                    .streams
                    .lock()
                    .get(&stream_id)
                    .map(|r| r.inbound_tx.clone());
                if let Some(tx) = tx {
                    let _ = tx.send(InboundStreamEvent::HttpResponseStart {
                        status,
                        headers,
                        end_stream,
                    });
                }
            }
            TunnelFrame::HttpResponseBody {
                stream_id,
                data,
                end_stream,
            } => {
                let tx = self
                    .streams
                    .lock()
                    .get(&stream_id)
                    .map(|r| r.inbound_tx.clone());
                if let Some(tx) = tx {
                    let _ = tx.send(InboundStreamEvent::HttpResponseBody { data, end_stream });
                }
            }
            TunnelFrame::WsOpenAck {
                stream_id,
                status,
                selected_subprotocol,
                headers,
            } => {
                let tx = self
                    .streams
                    .lock()
                    .get(&stream_id)
                    .map(|r| r.inbound_tx.clone());
                if let Some(tx) = tx {
                    let _ = tx.send(InboundStreamEvent::WsOpenAck {
                        status,
                        selected_subprotocol,
                        headers,
                    });
                }
            }
            TunnelFrame::WsFrame {
                stream_id,
                frame_kind,
                data,
            } => {
                let tx = self
                    .streams
                    .lock()
                    .get(&stream_id)
                    .map(|r| r.inbound_tx.clone());
                if let Some(tx) = tx {
                    let _ = tx.send(InboundStreamEvent::WsFrame { frame_kind, data });
                }
            }
            TunnelFrame::WsClose {
                stream_id,
                code,
                reason,
            } => {
                let reg = self.streams.lock().remove(&stream_id);
                if let Some(reg) = reg {
                    reg.flow.mark_closed();
                    let _ = reg.inbound_tx.send(InboundStreamEvent::WsClose { code, reason });
                }
            }
            TunnelFrame::StreamWindowUpdate {
                stream_id,
                delta_bytes,
            } => {
                if stream_id == 0 {
                    return;
                }
                let flow = self
                    .streams
                    .lock()
                    .get(&stream_id)
                    .map(|r| Arc::clone(&r.flow));
                if let Some(flow) = flow {
                    flow.credit_send(delta_bytes);
                }
            }
            TunnelFrame::StreamReset { stream_id, reason } => {
                let reg = self.streams.lock().remove(&stream_id);
                if let Some(reg) = reg {
                    reg.flow.mark_closed();
                    let _ = reg.inbound_tx.send(InboundStreamEvent::Reset { reason });
                }
            }
            // Host-originated HttpRequest* / WsOpen are unused on outbound host -> relay sockets.
            TunnelFrame::HttpRequestStart { .. }
            | TunnelFrame::HttpRequestBody { .. }
            | TunnelFrame::WsOpen { .. } => {}
        }
    }

    fn close_all_streams(&self) {
        self.closed.store(true, Ordering::SeqCst);
        let drained: Vec<(u32, RegisteredStream)> = self.streams.lock().drain().collect();
        for (_, reg) in drained {
            reg.flow.mark_closed();
            let _ = reg.inbound_tx.send(InboundStreamEvent::TunnelClosed);
        }
        let _ = self.shutdown_tx.try_send(());
    }
}

#[derive(Debug, Default, Clone)]
pub struct TunnelHub {
    sessions: Arc<RwLock<HashMap<String, Arc<TunnelSession>>>>,
}

impl TunnelHub {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn get(&self, environment_id: &str) -> Option<Arc<TunnelSession>> {
        self.sessions
            .read()
            .get(environment_id)
            .filter(|s| !s.is_closed())
            .cloned()
    }

    /// Returns the total count of active non-closed reverse tunnel sessions without exposing any environment IDs.
    pub fn active_count(&self) -> usize {
        self.sessions
            .read()
            .values()
            .filter(|s| !s.is_closed())
            .count()
    }

    /// Returns the set of environment IDs with an active non-closed reverse tunnel (for private loopback admin view).
    pub fn active_environment_ids(&self) -> std::collections::HashSet<String> {
        self.sessions
            .read()
            .iter()
            .filter(|(_, s)| !s.is_closed())
            .map(|(id, _)| id.clone())
            .collect()
    }

    pub fn disconnect_environment(&self, environment_id: &str) {
        if let Some(old) = self.sessions.write().remove(environment_id) {
            old.close_all_streams();
        }
    }

    /// Registers a newly upgraded host WebSocket tunnel and drives its read/write/heartbeat loop until disconnect.
    pub async fn run_host_tunnel_socket(
        &self,
        db: LinkDatabase,
        environment_id: String,
        user_id: String,
        generation: i64,
        ws: WebSocket,
        on_ready: impl FnOnce(Arc<TunnelSession>),
    ) {
        let (outbound_tx, mut outbound_rx) = mpsc::channel::<TunnelFrame>(512);
        let (shutdown_tx, mut shutdown_rx) = mpsc::channel::<()>(1);

        let session = Arc::new(TunnelSession {
            environment_id: environment_id.clone(),
            user_id: user_id.clone(),
            generation,
            outbound_tx,
            shutdown_tx,
            next_stream_id: AtomicU32::new(1),
            streams: Mutex::new(HashMap::new()),
            closed: AtomicBool::new(false),
        });

        // Replace any superseded socket from an earlier generation.
        if let Some(prev) = self
            .sessions
            .write()
            .insert(environment_id.clone(), Arc::clone(&session))
        {
            prev.close_all_streams();
        }

        // Queue initial Hello frame.
        let _ = session
            .send_frame(TunnelFrame::Hello {
                protocol_version: TUNNEL_PROTOCOL_VERSION,
                environment_id: environment_id.clone(),
                generation,
                initial_stream_window: DEFAULT_INITIAL_STREAM_WINDOW,
            })
            .await;

        on_ready(Arc::clone(&session));

        let (mut ws_sink, mut ws_stream) = ws.split();
        let ping_seq = AtomicU64::new(1);
        let mut ping_interval =
            tokio::time::interval(Duration::from_secs(TUNNEL_IDLE_PING_INTERVAL_SECS));
        ping_interval.tick().await; // skip immediate tick

        loop {
            tokio::select! {
                _ = shutdown_rx.recv() => {
                    let _ = ws_sink.close().await;
                    break;
                }
                maybe_out = outbound_rx.recv() => {
                    let Some(frame) = maybe_out else {
                        break;
                    };
                    let bin = frame.encode_binary();
                    if ws_sink.send(AxumWsMessage::Binary(Bytes::from(bin))).await.is_err() {
                        break;
                    }
                }
                _ = ping_interval.tick() => {
                    let seq = ping_seq.fetch_add(1, Ordering::Relaxed);
                    let ping = TunnelFrame::Ping {
                        seq,
                        sent_at_ms: now_epoch_ms(),
                    };
                    if ws_sink
                        .send(AxumWsMessage::Binary(Bytes::from(ping.encode_binary())))
                        .await
                        .is_err()
                    {
                        break;
                    }
                }
                maybe_in = ws_stream.next() => {
                    let Some(Ok(msg)) = maybe_in else {
                        break;
                    };
                    match msg {
                        AxumWsMessage::Binary(bytes) => {
                            if let Ok(frame) = TunnelFrame::decode_ws_message(true, &bytes) {
                                session.handle_inbound_frame(frame);
                            }
                        }
                        AxumWsMessage::Text(text) => {
                            if let Ok(frame) = TunnelFrame::decode_ws_message(false, text.as_bytes()) {
                                session.handle_inbound_frame(frame);
                            }
                        }
                        AxumWsMessage::Ping(payload) => {
                            if ws_sink.send(AxumWsMessage::Pong(payload)).await.is_err() {
                                break;
                            }
                        }
                        AxumWsMessage::Pong(_) => {}
                        AxumWsMessage::Close(_) => {
                            break;
                        }
                    }
                }
            }
        }

        session.close_all_streams();
        {
            let mut guard = self.sessions.write();
            if guard
                .get(&environment_id)
                .is_some_and(|cur| cur.generation == generation)
            {
                guard.remove(&environment_id);
            }
        }
        let _ = db.mark_tunnel_disconnected_if_generation(&user_id, &environment_id, generation);
    }

    /// Sends an internal JSON POST request (e.g., `/api/v1/cloud/mint` or `/api/v1/cloud/health`)
    /// directly over an environment's multiplexed tunnel and collects the response bytes.
    pub async fn post_json_over_tunnel(
        &self,
        environment_id: &str,
        path_and_query: &str,
        extra_headers: Vec<(String, String)>,
        json_body: Vec<u8>,
        timeout: Duration,
    ) -> Result<(u16, Vec<u8>), TunnelDispatchError> {
        self.dispatch_buffered_http(
            environment_id,
            "POST",
            path_and_query,
            {
                let mut h = vec![
                    ("content-type".to_string(), "application/json".to_string()),
                    ("accept".to_string(), "application/json".to_string()),
                ];
                h.extend(extra_headers);
                h
            },
            json_body,
            timeout,
        )
        .await
    }

    pub async fn dispatch_buffered_http(
        &self,
        environment_id: &str,
        method: &str,
        path_and_query: &str,
        headers: Vec<(String, String)>,
        body: Vec<u8>,
        timeout: Duration,
    ) -> Result<(u16, Vec<u8>), TunnelDispatchError> {
        let Some(session) = self.get(environment_id) else {
            return Err(TunnelDispatchError::Offline);
        };
        let mut stream = session
            .open_stream()
            .map_err(|_| TunnelDispatchError::Offline)?;

        let fut = async {
            let end_on_start = body.is_empty();
            session
                .send_frame(TunnelFrame::HttpRequestStart {
                    stream_id: stream.stream_id,
                    method: method.to_string(),
                    path_and_query: path_and_query.to_string(),
                    headers,
                    end_stream: end_on_start,
                })
                .await
                .map_err(|_| TunnelDispatchError::Offline)?;
            if !end_on_start {
                stream
                    .send_http_request_body_chunk(&body, true)
                    .await
                    .map_err(TunnelDispatchError::Protocol)?;
            }

            let mut status: Option<u16> = None;
            let mut out = Vec::new();
            while let Some(evt) = stream.recv().await {
                match evt {
                    InboundStreamEvent::HttpResponseStart {
                        status: st,
                        end_stream,
                        ..
                    } => {
                        status = Some(st);
                        if end_stream {
                            break;
                        }
                    }
                    InboundStreamEvent::HttpResponseBody { data, end_stream } => {
                        if out.len().saturating_add(data.len()) > 4 * 1_048_576 {
                            return Err(TunnelDispatchError::Protocol(
                                "internal tunnel response exceeded 4 MiB cap".to_string(),
                            ));
                        }
                        out.extend_from_slice(&data);
                        if end_stream {
                            break;
                        }
                    }
                    InboundStreamEvent::Reset { reason } => {
                        return Err(TunnelDispatchError::Protocol(reason));
                    }
                    InboundStreamEvent::TunnelClosed => {
                        return Err(TunnelDispatchError::Offline);
                    }
                    _ => {}
                }
            }
            let Some(st) = status else {
                return Err(TunnelDispatchError::Protocol(
                    "tunnel closed before HttpResponseStart".to_string(),
                ));
            };
            Ok((st, out))
        };

        tokio::time::timeout(timeout, fut)
            .await
            .map_err(|_| TunnelDispatchError::Timeout)?
    }
}

#[derive(Debug)]
pub enum TunnelDispatchError {
    Offline,
    Timeout,
    Protocol(String),
}

/// Streams a live HTTP response body from an `ActiveTunnelStream` directly into an Axum `Body`.
/// Holding `ActiveTunnelStream` inside the stream guarantees `StreamReset` cleanup if the client drops!
pub struct TunnelHttpResponseStream {
    stream: ActiveTunnelStream,
    done: bool,
}

impl TunnelHttpResponseStream {
    pub fn new(stream: ActiveTunnelStream, already_done: bool) -> Self {
        Self {
            stream,
            done: already_done,
        }
    }
}

impl Stream for TunnelHttpResponseStream {
    type Item = Result<Bytes, std::io::Error>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        if self.done {
            return Poll::Ready(None);
        }
        loop {
            match self.stream.poll_recv_event(cx) {
                Poll::Pending => return Poll::Pending,
                Poll::Ready(None) => {
                    self.done = true;
                    return Poll::Ready(None);
                }
                Poll::Ready(Some(evt)) => match evt {
                    InboundStreamEvent::HttpResponseBody { data, end_stream } => {
                        if end_stream {
                            self.done = true;
                        }
                        if data.is_empty() && end_stream {
                            return Poll::Ready(None);
                        }
                        if !data.is_empty() {
                            return Poll::Ready(Some(Ok(Bytes::from(data))));
                        }
                    }
                    InboundStreamEvent::Reset { reason } => {
                        self.done = true;
                        return Poll::Ready(Some(Err(std::io::Error::new(
                            std::io::ErrorKind::ConnectionReset,
                            reason,
                        ))));
                    }
                    InboundStreamEvent::TunnelClosed => {
                        self.done = true;
                        return Poll::Ready(Some(Err(std::io::Error::new(
                            std::io::ErrorKind::BrokenPipe,
                            "host tunnel disconnected",
                        ))));
                    }
                    _ => {}
                },
            }
        }
    }
}

///Forwards a streaming HTTP request over an `ActiveTunnelStream` and builds the streaming Axum `Response`.
pub async fn forward_streaming_http_over_tunnel(
    session: Arc<TunnelSession>,
    method: String,
    path_and_query: String,
    headers: Vec<(String, String)>,
    req_body: Body,
    offline_reason: Option<String>,
) -> Result<Response, ApiError> {
    let mut tunnel_stream = session.open_stream().map_err(|_| {
        ApiError::tunnel_unavailable("tunnel_down", offline_reason.clone(), "Host tunnel offline.")
    })?;
    let stream_id = tunnel_stream.stream_id;

    session
        .send_frame(TunnelFrame::HttpRequestStart {
            stream_id,
            method,
            path_and_query,
            headers,
            end_stream: false,
        })
        .await
        .map_err(|_| {
            ApiError::tunnel_unavailable(
                "tunnel_down",
                offline_reason.clone(),
                "Host tunnel closed.",
            )
        })?;

    // Stream request body chunks concurrently while waiting for response start (supports full-duplex HTTP).
    let mut body_stream = req_body.into_data_stream();
    while let Some(chunk_res) = body_stream.next().await {
        let chunk =
            chunk_res.map_err(|e| ApiError::bad_request("invalid_body", e.to_string()))?;
        if !chunk.is_empty() {
            tunnel_stream
                .send_http_request_body_chunk(&chunk, false)
                .await
                .map_err(|e| ApiError::tunnel_unavailable("tunnel_down", None, e))?;
        }
    }
    tunnel_stream
        .send_http_request_body_chunk(&[], true)
        .await
        .map_err(|e| ApiError::tunnel_unavailable("tunnel_down", None, e))?;

    // Await HttpResponseStart
    let start_evt = tokio::time::timeout(Duration::from_secs(60), tunnel_stream.recv())
        .await
        .map_err(|_| ApiError::tunnel_timeout("Timed out waiting for host HTTP response headers."))?
        .ok_or_else(|| {
            ApiError::tunnel_unavailable(
                "tunnel_down",
                None,
                "Host tunnel closed before sending response.",
            )
        })?;

    match start_evt {
        InboundStreamEvent::HttpResponseStart {
            status,
            headers: res_headers,
            end_stream,
        } => {
            let status_code = StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_GATEWAY);
            let mut header_map = HeaderMap::new();
            for (k, v) in res_headers {
                if is_hop_by_hop_header(&k) {
                    continue;
                }
                if let (Ok(name), Ok(val)) = (
                    HeaderName::from_bytes(k.as_bytes()),
                    HeaderValue::from_str(&v),
                ) {
                    header_map.append(name, val);
                }
            }
            let body = if end_stream {
                tunnel_stream.finished_cleanly = true;
                Body::empty()
            } else {
                Body::from_stream(TunnelHttpResponseStream::new(tunnel_stream, false))
            };
            let mut response = Response::new(body);
            *response.status_mut() = status_code;
            *response.headers_mut() = header_map;
            Ok(response)
        }
        InboundStreamEvent::Reset { reason } => Err(ApiError::tunnel_unavailable(
            "origin_unreachable",
            None,
            format!("Host reset stream: {reason}"),
        )),
        _ => Err(ApiError::tunnel_unavailable(
            "invalid_response",
            None,
            "Unexpected tunnel frame awaiting HTTP response start.",
        )),
    }
}

/// Bridges an upgraded client `WebSocket` bidirectionally with an already-acknowledged `ActiveTunnelStream`.
pub async fn bridge_client_websocket_over_tunnel(
    mut client_ws: WebSocket,
    mut tunnel_stream: ActiveTunnelStream,
) {
    loop {
        tokio::select! {
            maybe_client = client_ws.recv() => {
                let Some(Ok(msg)) = maybe_client else {
                    tunnel_stream.send_ws_close(Some(1000), None).await;
                    break;
                };
                match msg {
                    AxumWsMessage::Text(text) => {
                        if tunnel_stream
                            .send_ws_frame(WsTunnelFrameKind::Text, text.as_bytes().to_vec())
                            .await
                            .is_err()
                        {
                            break;
                        }
                    }
                    AxumWsMessage::Binary(bin) => {
                        if tunnel_stream
                            .send_ws_frame(WsTunnelFrameKind::Binary, bin.to_vec())
                            .await
                            .is_err()
                        {
                            break;
                        }
                    }
                    AxumWsMessage::Ping(data) => {
                        if tunnel_stream
                            .send_ws_frame(WsTunnelFrameKind::Ping, data.to_vec())
                            .await
                            .is_err()
                        {
                            break;
                        }
                    }
                    AxumWsMessage::Pong(data) => {
                        if tunnel_stream
                            .send_ws_frame(WsTunnelFrameKind::Pong, data.to_vec())
                            .await
                            .is_err()
                        {
                            break;
                        }
                    }
                    AxumWsMessage::Close(close_opt) => {
                        let (code, reason) = match close_opt {
                            Some(cf) => (Some(cf.code), Some(cf.reason.to_string())),
                            None => (Some(1000), None),
                        };
                        tunnel_stream.send_ws_close(code, reason).await;
                        break;
                    }
                }
            }
            maybe_tunnel = tunnel_stream.recv() => {
                let Some(evt) = maybe_tunnel else {
                    let _ = client_ws.send(AxumWsMessage::Close(None)).await;
                    break;
                };
                match evt {
                    InboundStreamEvent::WsFrame { frame_kind, data } => {
                        let out_msg = match frame_kind {
                            WsTunnelFrameKind::Text => match String::from_utf8(data) {
                                Ok(s) => AxumWsMessage::Text(s.into()),
                                Err(e) => AxumWsMessage::Binary(Bytes::from(e.into_bytes())),
                            },
                            WsTunnelFrameKind::Binary => AxumWsMessage::Binary(Bytes::from(data)),
                            WsTunnelFrameKind::Ping => AxumWsMessage::Ping(Bytes::from(data)),
                            WsTunnelFrameKind::Pong => AxumWsMessage::Pong(Bytes::from(data)),
                        };
                        if client_ws.send(out_msg).await.is_err() {
                            break;
                        }
                    }
                    InboundStreamEvent::WsClose { code, reason } => {
                        let cf = code.map(|c| CloseFrame {
                            code: c,
                            reason: reason.unwrap_or_default().into(),
                        });
                        let _ = client_ws.send(AxumWsMessage::Close(cf)).await;
                        break;
                    }
                    InboundStreamEvent::Reset { .. } | InboundStreamEvent::TunnelClosed => {
                        let _ = client_ws.send(AxumWsMessage::Close(None)).await;
                        break;
                    }
                    _ => {}
                }
            }
        }
    }
}

pub fn is_hop_by_hop_header(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "connection"
            | "keep-alive"
            | "proxy-authenticate"
            | "proxy-authorization"
            | "te"
            | "trailer"
            | "transfer-encoding"
            | "upgrade"
            | "sec-websocket-key"
            | "sec-websocket-version"
            | "sec-websocket-extensions"
            | "sec-websocket-accept"
    )
}
