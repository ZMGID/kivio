import type { ReportedDirectEndpoint } from '../api/environmentContracts'
import type { EnvironmentAuthorizationService } from './authorization'
import { recordServerClock } from './clock'
import { joinBaseUrlPath } from './hostClassification'
import {
  ConnectionBlockedError,
  ConnectionTransientError,
  type ConnectionAttemptError,
  type PreparedConnection,
  type PreparedHttpAuthorization,
} from './model'

export const DEFAULT_SOCKET_ACK_WINDOW = 16
export const DEFAULT_PING_INTERVAL_MS = 5_000
export const DEFAULT_PING_TIMEOUT_MS = 15_000
export const CLIENT_PING_FRAME = '{"_tag":"Ping"}'

export interface WebSocketLike {
  readonly readyState: number
  onopen: ((ev: unknown) => void) | null
  onmessage: ((ev: { readonly data: unknown }) => void) | null
  onclose: ((ev: { readonly code?: number; readonly reason?: string }) => void) | null
  onerror: ((ev: unknown) => void) | null
  send(data: string): void
  close(code?: number, reason?: string): void
}

export type WebSocketFactory = (url: string) => WebSocketLike

export interface SessionHelloPayload {
  readonly protocolVersion: number
  readonly sessionId?: string
  readonly environmentId?: string
  readonly serverTimeMs?: number
  readonly directEndpoints?: ReadonlyArray<ReportedDirectEndpoint>
  readonly ackWindow?: number
}

/**
 * Freeze-safe idle-only client ping state machine (`withIdleOnlyClientPings`).
 *
 * CRITICAL INVARIANT:
 * A ping timeout is ONLY armed AFTER a `{"_tag":"Ping"}` frame has actually been sent.
 * If background tab throttling or mobile suspension freezes timers for minutes, no Ping
 * was sent before wakeup, so waking up sends a Ping first rather than falsely killing a healthy socket!
 */
export class IdleOnlyClientPingController {
  private lastInboundMs: number
  private firstPingSentMs: number | null = null
  private lastPingSentMs: number | null = null
  private timer: ReturnType<typeof setTimeout> | null = null
  private stopped = false

  private readonly pingIntervalMs: number
  private readonly pingTimeoutMs: number
  private readonly probeReplyWindowMs: number
  private readonly now: () => number
  private readonly sendPing: () => void
  private readonly onPingTimeout: () => void

  constructor(options: {
    readonly pingIntervalMs?: number
    readonly pingTimeoutMs?: number
    readonly now?: () => number
    readonly sendPing: () => void
    readonly onPingTimeout: () => void
  }) {
    this.pingIntervalMs = options.pingIntervalMs ?? DEFAULT_PING_INTERVAL_MS
    this.pingTimeoutMs = options.pingTimeoutMs ?? DEFAULT_PING_TIMEOUT_MS
    this.probeReplyWindowMs = Math.min(this.pingIntervalMs, this.pingTimeoutMs)
    this.now = options.now ?? (() => performance.now())
    this.sendPing = options.sendPing
    this.onPingTimeout = options.onPingTimeout
    this.lastInboundMs = this.now()
  }

  start(): void {
    if (this.stopped) return
    this.scheduleNext()
  }

  recordInbound(): void {
    if (this.stopped) return
    this.lastInboundMs = this.now()
    this.firstPingSentMs = null
    this.lastPingSentMs = null
    this.scheduleNext()
  }

  /** Exposed for deterministic unit testing as well as timer callbacks. */
  tick(): void {
    if (this.stopped) return
    if (this.timer !== null) {
      clearTimeout(this.timer)
      this.timer = null
    }
    const now = this.now()
    if (this.firstPingSentMs !== null) {
      const timeoutAt = Math.max(
        this.lastInboundMs + this.pingTimeoutMs,
        this.firstPingSentMs + this.probeReplyWindowMs,
      )
      if (now >= timeoutAt) {
        this.stop()
        this.onPingTimeout()
        return
      }
      const nextPingAt = (this.lastPingSentMs ?? this.firstPingSentMs) + this.pingIntervalMs
      if (now >= nextPingAt) {
        this.lastPingSentMs = now
        this.sendPing()
      }
      this.scheduleNext()
      return
    }

    const nextPingAt = this.lastInboundMs + this.pingIntervalMs
    if (now >= nextPingAt) {
      this.firstPingSentMs = now
      this.lastPingSentMs = now
      this.sendPing()
    }
    this.scheduleNext()
  }

  private scheduleNext(): void {
    if (this.stopped) return
    if (this.timer !== null) {
      clearTimeout(this.timer)
      this.timer = null
    }
    const now = this.now()
    let wakeAt: number
    if (this.firstPingSentMs !== null) {
      const timeoutAt = Math.max(
        this.lastInboundMs + this.pingTimeoutMs,
        this.firstPingSentMs + this.probeReplyWindowMs,
      )
      const nextPingAt = (this.lastPingSentMs ?? this.firstPingSentMs) + this.pingIntervalMs
      wakeAt = Math.min(timeoutAt, nextPingAt)
    } else {
      wakeAt = this.lastInboundMs + this.pingIntervalMs
    }
    const delay = Math.max(1, Math.ceil(wakeAt - now))
    this.timer = setTimeout(() => this.tick(), delay)
  }

  stop(): void {
    if (this.stopped) return
    this.stopped = true
    if (this.timer !== null) {
      clearTimeout(this.timer)
      this.timer = null
    }
  }
}

/**
 * Sliding-window ACK tracker (`wsAckWindow`): batches stream chunk ACKs up to
 * the server-advertised `ackWindow` (capped at 16) to maximize throughput on high-RTT links.
 */
export class SlidingWindowAckTracker {
  private windowSize: number
  private readonly unackedByStream = new Map<string, number>()

  constructor(advertisedWindow?: number) {
    this.windowSize = SlidingWindowAckTracker.resolveWindow(advertisedWindow)
  }

  static resolveWindow(advertised: number | undefined): number {
    if (advertised === undefined || !Number.isFinite(advertised)) return 1
    return Math.max(1, Math.min(Math.floor(advertised), DEFAULT_SOCKET_ACK_WINDOW))
  }

  setWindowSize(advertised: number | undefined): void {
    this.windowSize = SlidingWindowAckTracker.resolveWindow(advertised)
  }

  getWindowSize(): number {
    return this.windowSize
  }

  /** Returns the ACK count to flush immediately, or `0` if still accumulating within window. */
  recordInboundChunk(streamId: string): number {
    if (this.windowSize <= 1) return 1
    const next = (this.unackedByStream.get(streamId) ?? 0) + 1
    if (next >= this.windowSize) {
      this.unackedByStream.set(streamId, 0)
      return next
    }
    this.unackedByStream.set(streamId, next)
    return 0
  }

  clearStream(streamId: string): void {
    this.unackedByStream.delete(streamId)
  }

  clearAll(): void {
    this.unackedByStream.clear()
  }
}

export interface EnvironmentRpcSession {
  readonly prepared: PreparedConnection
  readonly ready: Promise<SessionHelloPayload>
  readonly closed: Promise<ConnectionAttemptError>
  getInboundFrames(): number
  isAwaitingReply(): boolean
  updateHttpAuthorization(nextAuth: PreparedHttpAuthorization): void
  probe(signal?: AbortSignal): Promise<void>
  sendFrame(frame: Record<string, unknown>): void
  subscribeFrames(listener: (frame: Record<string, unknown>) => void): () => void
  onEndpointsReported(listener: (endpoints: ReadonlyArray<ReportedDirectEndpoint>) => void): () => void
  invokeRpc<T = unknown>(
    cmd: string,
    args?: Record<string, unknown>,
    options?: { readonly commandId?: string; readonly signal?: AbortSignal },
  ): Promise<T>
  fetchAuthorized(path: string, init?: RequestInit): Promise<Response>
  close(): void
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null && !Array.isArray(value)
}

export interface OpenRpcSessionOptions {
  readonly prepared: PreparedConnection
  readonly auth: EnvironmentAuthorizationService
  readonly createWebSocket?: WebSocketFactory
  readonly fetchImpl?: typeof fetch
  readonly pingIntervalMs?: number
  readonly pingTimeoutMs?: number
  readonly monotonicNow?: () => number
  readonly wallNow?: () => number
}

export function openEnvironmentRpcSession(options: OpenRpcSessionOptions): EnvironmentRpcSession {
  const { prepared, auth } = options
  const via: 'relay' | 'direct' = prepared.target.kind === 'KivioLink' ? 'relay' : 'direct'
  const wsFactory: WebSocketFactory =
    options.createWebSocket ?? ((url: string) => new WebSocket(url) as unknown as WebSocketLike)
  const fetchFn = options.fetchImpl ?? ((input, init) => fetch(input, init))
  const wallNow = options.wallNow ?? (() => Date.now())

  let currentHttpAuth = prepared.httpAuthorization
  let inboundFrames = 0
  let awaitingReply = false
  let closed = false
  let opened = false
  let pingTimedOut = false
  let probeCounter = 0

  const frameListeners = new Set<(frame: Record<string, unknown>) => void>()
  const endpointListeners = new Set<(endpoints: ReadonlyArray<ReportedDirectEndpoint>) => void>()
  const pendingProbes = new Map<
    string,
    { readonly requestedAtMs: number; readonly resolve: () => void; readonly reject: (err: Error) => void }
  >()
  const partBuffers = new Map<string, string[]>()
  const ackTracker = new SlidingWindowAckTracker(prepared.descriptor?.capabilities.wsAckWindow)

  let resolveReady!: (hello: SessionHelloPayload) => void
  let rejectReady!: (err: ConnectionAttemptError) => void
  let readySettled = false
  const ready = new Promise<SessionHelloPayload>((resolve, reject) => {
    resolveReady = (hello) => {
      if (readySettled) return
      readySettled = true
      resolve(hello)
    }
    rejectReady = (err) => {
      if (readySettled) return
      readySettled = true
      reject(err)
    }
  })

  let resolveClosed!: (err: ConnectionAttemptError) => void
  let closedSettled = false
  const closedPromise = new Promise<ConnectionAttemptError>((resolve) => {
    resolveClosed = (err) => {
      if (closedSettled) return
      closedSettled = true
      resolve(err)
    }
  })
  // Prevent unhandled rejection when caller checks `ready` later
  void ready.catch(() => {})

  const socket = wsFactory(prepared.socketUrl)
  const connectRequestedAtMs = wallNow()

  const sendRaw = (raw: string) => {
    if (!closed && socket.readyState === 1) {
      socket.send(raw)
    }
  }

  const finishWithFailure = (error: ConnectionAttemptError) => {
    if (closed) return
    closed = true
    pingController.stop()
    ackTracker.clearAll()
    partBuffers.clear()
    for (const pending of pendingProbes.values()) {
      pending.reject(error)
    }
    pendingProbes.clear()
    try {
      socket.close()
    } catch {
      // Ignore half-open socket close error
    }
    rejectReady(error)
    resolveClosed(error)
  }

  const pingController = new IdleOnlyClientPingController({
    pingIntervalMs: options.pingIntervalMs,
    pingTimeoutMs: options.pingTimeoutMs,
    now: options.monotonicNow,
    sendPing: () => sendRaw(CLIENT_PING_FRAME),
    onPingTimeout: () => {
      pingTimedOut = true
      finishWithFailure(
        new ConnectionTransientError({
          reason: 'timeout',
          detail: `${prepared.label} stopped responding to WebSocket pings.`,
          hop: via === 'relay' ? 'tunnel' : 'server',
          via,
        }),
      )
    },
  })

  socket.onopen = () => {
    if (closed) return
    opened = true
    pingController.start()
  }

  const handleDecodedFrame = (frame: Record<string, unknown>) => {
    const receivedAtMs = wallNow()

    // 1. Pong / Probe ACK
    if (
      frame._tag === 'Pong' ||
      frame.type === 'pong' ||
      frame._tag === 'ServerProbeAck' ||
      frame.type === 'probe_ack'
    ) {
      const serverTimeMs =
        typeof frame.serverTimeMs === 'number'
          ? frame.serverTimeMs
          : typeof frame.serverTime === 'number'
            ? frame.serverTime
            : undefined
      const probeId =
        typeof frame.probeId === 'string'
          ? frame.probeId
          : typeof frame.id === 'string'
            ? frame.id
            : undefined
      if (probeId && pendingProbes.has(probeId)) {
        const matched = pendingProbes.get(probeId)!
        pendingProbes.delete(probeId)
        if (serverTimeMs !== undefined) {
          recordServerClock(prepared.environmentId, {
            serverTimeMs,
            requestedAtMs: matched.requestedAtMs,
            receivedAtMs,
          })
        }
        matched.resolve()
      } else {
        // Resolve all waiting probes on any Pong/ServerProbeAck
        for (const [id, pending] of Array.from(pendingProbes.entries())) {
          pendingProbes.delete(id)
          if (serverTimeMs !== undefined) {
            recordServerClock(prepared.environmentId, {
              serverTimeMs,
              requestedAtMs: pending.requestedAtMs,
              receivedAtMs,
            })
          }
          pending.resolve()
        }
      }
      return
    }

    // 2. Initial Hello
    if (frame.type === 'hello') {
      const reportedEnvId =
        typeof frame.environmentId === 'string' ? frame.environmentId : undefined
      if (reportedEnvId && reportedEnvId !== prepared.environmentId) {
        finishWithFailure(
          new ConnectionBlockedError({
            reason: 'configuration',
            detail: `Expected environment ${prepared.environmentId}, but WebSocket hello reported ${reportedEnvId}.`,
            hop: 'server',
            via,
          }),
        )
        return
      }
      const serverTimeMs =
        typeof frame.serverTimeMs === 'number'
          ? frame.serverTimeMs
          : typeof frame.serverTime === 'number'
            ? frame.serverTime
            : undefined
      if (serverTimeMs !== undefined) {
        recordServerClock(prepared.environmentId, {
          serverTimeMs,
          requestedAtMs: connectRequestedAtMs,
          receivedAtMs,
        })
      }
      if (typeof frame.ackWindow === 'number') {
        ackTracker.setWindowSize(frame.ackWindow)
      }
      const directEndpoints = Array.isArray(frame.directEndpoints)
        ? (frame.directEndpoints as ReportedDirectEndpoint[])
        : undefined
      if (directEndpoints && directEndpoints.length > 0) {
        for (const listener of endpointListeners) listener(directEndpoints)
      }
      resolveReady({
        protocolVersion: typeof frame.protocolVersion === 'number' ? frame.protocolVersion : 1,
        sessionId: typeof frame.sessionId === 'string' ? frame.sessionId : undefined,
        environmentId: reportedEnvId ?? prepared.environmentId,
        serverTimeMs,
        directEndpoints,
        ackWindow: typeof frame.ackWindow === 'number' ? frame.ackWindow : undefined,
      })
    }

    // 3. Session Revoked
    if (frame.type === 'session_revoked') {
      finishWithFailure(
        new ConnectionBlockedError({
          reason: 'authentication',
          detail: `${prepared.label} revoked this device's session.`,
          hop: 'server',
          via,
          failureCause: 'session_revoked',
        }),
      )
      return
    }

    // 4. Discovery updates
    if (frame.type === 'discovery_updated' && Array.isArray(frame.directEndpoints)) {
      for (const listener of endpointListeners) {
        listener(frame.directEndpoints as ReportedDirectEndpoint[])
      }
    }

    // 5. Sliding-window stream ACK (`shell_ack` + `ack`)
    if (
      frame.type === 'shell_stream' ||
      frame.type === 'shell_snapshot' ||
      frame.type === 'shell_events' ||
      frame.type === 'shell_changes' ||
      frame.type === 'shell_event' ||
      frame.type === 'shell_ancestor_backfill' ||
      frame._tag === 'Chunk'
    ) {
      const streamKey =
        typeof frame.streamId === 'string'
          ? frame.streamId
          : typeof frame.requestId === 'string' || typeof frame.requestId === 'number'
            ? String(frame.requestId)
            : 'shell'
      const flushCount = ackTracker.recordInboundChunk(streamKey)
      if (flushCount > 0) {
        const eventObj = isRecord(frame.event) ? frame.event : null
        const snapObj = isRecord(frame.snapshot) ? frame.snapshot : null
        const itemObj = isRecord(frame.item) ? frame.item : null
        const seq =
          typeof frame.sequence === 'number'
            ? frame.sequence
            : typeof frame.throughSequence === 'number'
              ? frame.throughSequence
              : typeof eventObj?.sequence === 'number'
                ? eventObj.sequence
                : typeof snapObj?.snapshotSequence === 'number'
                  ? snapObj.snapshotSequence
                  : typeof snapObj?.sequence === 'number'
                    ? snapObj.sequence
                    : typeof itemObj?.sequence === 'number'
                      ? itemObj.sequence
                      : undefined
        if (streamKey === 'shell' && seq !== undefined) {
          sendRaw(
            JSON.stringify({
              type: 'shell_ack',
              _tag: 'ShellAck',
              sequence: seq,
              streamId: streamKey,
              count: flushCount,
            }),
          )
        } else {
          sendRaw(
            JSON.stringify({ type: 'ack', _tag: 'Ack', streamId: streamKey, count: flushCount }),
          )
        }
      }
    }

    for (const listener of frameListeners) {
      listener(frame)
    }
  }

  socket.onmessage = (event) => {
    if (closed || typeof event.data !== 'string') return
    inboundFrames += 1
    awaitingReply = false
    pingController.recordInbound()

    let parsed: unknown
    try {
      parsed = JSON.parse(event.data)
    } catch {
      return
    }
    if (!isRecord(parsed)) return

    // Reassemble multi-part frames when server chunks large payloads
    if (parsed._tag === 'FramePart' && typeof parsed.partId === 'string') {
      const buf = partBuffers.get(parsed.partId) ?? []
      if (typeof parsed.chunk === 'string') buf.push(parsed.chunk)
      if (parsed.final === true) {
        partBuffers.delete(parsed.partId)
        try {
          const joined: unknown = JSON.parse(buf.join(''))
          if (isRecord(joined)) handleDecodedFrame(joined)
        } catch {
          // Drop malformed reassembled frame
        }
      } else {
        partBuffers.set(parsed.partId, buf)
      }
      return
    }

    handleDecodedFrame(parsed)
  }

  socket.onerror = () => {
    // Wait for `onclose` which carries the status code
  }

  socket.onclose = (event) => {
    if (closed) return
    if (event.code === 1008) {
      finishWithFailure(
        new ConnectionBlockedError({
          reason: 'authentication',
          detail: event.reason || `${prepared.label} rejected WebSocket session.`,
          hop: 'server',
          via,
          failureCause: 'session_revoked',
        }),
      )
      return
    }
    finishWithFailure(
      new ConnectionTransientError({
        reason: pingTimedOut ? 'timeout' : 'transport',
        detail: !opened
          ? `${prepared.label} could not establish a WebSocket connection.`
          : pingTimedOut
            ? `${prepared.label} stopped responding.`
            : `${prepared.label} disconnected.`,
        hop: via === 'relay' ? 'tunnel' : 'server',
        via,
      }),
    )
  }

  async function fetchAuthorized(path: string, init: RequestInit = {}): Promise<Response> {
    const url = path.startsWith('http://') || path.startsWith('https://')
      ? path
      : joinBaseUrlPath(prepared.httpBaseUrl, path)
    const method = (init.method ?? 'GET').toUpperCase()
    const authHeaders = await auth.buildAuthorizedHttpHeaders(url, method, currentHttpAuth)
    const headers = new Headers(init.headers)
    for (const [k, v] of Object.entries(authHeaders)) {
      headers.set(k, v)
    }
    return fetchFn(url, {
      ...init,
      method,
      headers,
      ...(currentHttpAuth.kind === 'SameOriginCookie' ? { credentials: 'same-origin' } : {}),
    })
  }

  return {
    prepared,
    ready,
    closed: closedPromise,
    getInboundFrames: () => inboundFrames,
    isAwaitingReply: () => awaitingReply,
    updateHttpAuthorization(nextAuth) {
      currentHttpAuth = nextAuth
    },
    probe(signal?: AbortSignal): Promise<void> {
      if (closed) {
        return Promise.reject(
          new ConnectionTransientError({
            reason: 'transport',
            detail: 'Socket already closed.',
            hop: via === 'relay' ? 'tunnel' : 'server',
            via,
          }),
        )
      }
      const id = `probe-${++probeCounter}`
      const requestedAtMs = wallNow()
      return new Promise<void>((resolve, reject) => {
        const onAbort = () => {
          pendingProbes.delete(id)
          reject(new DOMException('Aborted', 'AbortError'))
        }
        signal?.addEventListener('abort', onAbort, { once: true })
        pendingProbes.set(id, {
          requestedAtMs,
          resolve: () => {
            signal?.removeEventListener('abort', onAbort)
            resolve()
          },
          reject: (err) => {
            signal?.removeEventListener('abort', onAbort)
            reject(err)
          },
        })
        awaitingReply = true
        sendRaw(
          JSON.stringify({ _tag: 'ServerProbe', type: 'probe', id, probeId: id, ts: requestedAtMs }),
        )
      })
    },
    sendFrame(frame) {
      awaitingReply = true
      sendRaw(JSON.stringify(frame))
    },
    subscribeFrames(listener) {
      frameListeners.add(listener)
      return () => {
        frameListeners.delete(listener)
      }
    },
    onEndpointsReported(listener) {
      endpointListeners.add(listener)
      return () => {
        endpointListeners.delete(listener)
      }
    },
    async invokeRpc<T = unknown>(
      cmd: string,
      args: Record<string, unknown> = {},
      rpcOptions?: { readonly commandId?: string; readonly signal?: AbortSignal },
    ): Promise<T> {
      const headers: Record<string, string> = { 'Content-Type': 'application/json' }
      if (rpcOptions?.commandId) {
        headers['X-Kivio-Command-Id'] = rpcOptions.commandId
      }
      const res = await fetchAuthorized('/api/v1/rpc', {
        method: 'POST',
        headers,
        body: JSON.stringify({
          cmd,
          args,
          ...(rpcOptions?.commandId ? { commandId: rpcOptions.commandId } : {}),
        }),
        signal: rpcOptions?.signal,
      })
      if (res.ok) {
        const contentType = res.headers.get('content-type') ?? ''
        if (contentType.includes('application/octet-stream')) {
          return (await res.arrayBuffer()) as unknown as T
        }
        if (contentType.includes('application/json')) {
          return (await res.json()) as T
        }
        return null as unknown as T
      }
      const errData: unknown = await res.json().catch(() => null)
      const detail =
        isRecord(errData) && 'error' in errData ? errData.error : `RPC ${cmd} HTTP ${res.status}`
      if (res.status === 401) {
        finishWithFailure(
          new ConnectionBlockedError({
            reason: 'authentication',
            detail: typeof detail === 'string' ? detail : 'Unauthorized',
            httpStatus: 401,
            hop: 'server',
            via,
          }),
        )
      }
      throw detail instanceof Error ? detail : new Error(typeof detail === 'string' ? detail : JSON.stringify(detail))
    },
    fetchAuthorized,
    close() {
      if (closed) return
      closed = true
      pingController.stop()
      ackTracker.clearAll()
      partBuffers.clear()
      for (const pending of pendingProbes.values()) {
        pending.reject(new Error('Session closed'))
      }
      pendingProbes.clear()
      try {
        socket.close(1000, 'client_close')
      } catch {
        // Ignore close error
      }
    },
  }
}
