import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { createMemoryCredentialVault, EnvironmentAuthorizationService } from './authorization'
import {
  getServerClockOffset,
  observeServerTime,
  recordServerClock,
  resetServerClocksForTest,
  toServerClock,
} from './clock'
import type { ConnectionDriver, EnvironmentConnectionLease, RouteCheck, RoutePreflight } from './driver'
import type { ConnectionCatalogEntry, PreparedConnection } from './model'
import {
  CLIENT_PING_FRAME,
  IdleOnlyClientPingController,
  openEnvironmentRpcSession,
  SlidingWindowAckTracker,
  type EnvironmentRpcSession,
  type WebSocketLike,
} from './session'
import { EnvironmentSupervisor } from './supervisor'

class MockWebSocket implements WebSocketLike {
  readyState = 0
  onopen: ((ev: unknown) => void) | null = null
  onmessage: ((ev: { readonly data: unknown }) => void) | null = null
  onclose: ((ev: { readonly code?: number; readonly reason?: string }) => void) | null = null
  onerror: ((ev: unknown) => void) | null = null
  readonly sent: string[] = []

  open(): void {
    this.readyState = 1
    this.onopen?.({})
  }

  receive(frame: unknown): void {
    this.onmessage?.({ data: typeof frame === 'string' ? frame : JSON.stringify(frame) })
  }

  send(data: string): void {
    this.sent.push(data)
  }

  close(code = 1000, reason = ''): void {
    this.readyState = 3
    this.onclose?.({ code, reason })
  }
}

describe('Freeze-Safe Idle Pings, Sliding-Window ACK, Server Clock & 3-Way Mobile Resume Race', () => {
  beforeEach(() => {
    vi.useFakeTimers()
    resetServerClocksForTest()
  })

  afterEach(() => {
    vi.useRealTimers()
  })

  it('IdleOnlyClientPingController NEVER kills a socket after a frozen background timer before sending a Ping', () => {
    let monoNow = 0
    let pingsSent = 0
    let timedOut = 0

    const controller = new IdleOnlyClientPingController({
      pingIntervalMs: 5_000,
      pingTimeoutMs: 15_000,
      now: () => monoNow,
      sendPing: () => {
        pingsSent += 1
      },
      onPingTimeout: () => {
        timedOut += 1
      },
    })

    controller.start()

    // Simulate mobile app suspension freezing JS timers for 10 full minutes (600,000ms)
    monoNow = 600_000
    controller.tick()

    // Must send a Ping first, NEVER immediately time out!
    expect(pingsSent).toBe(1)
    expect(timedOut).toBe(0)

    // If server replies within probeReplyWindowMs (5,000ms), socket stays alive and resets ping state
    monoNow = 602_000
    controller.recordInbound()
    monoNow = 606_000
    controller.tick()
    expect(timedOut).toBe(0)

    // Now if another Ping is sent at 607_000 and NO reply arrives past timeout window:
    monoNow = 607_500
    controller.tick()
    expect(pingsSent).toBe(2)
    monoNow = 625_000
    controller.tick()
    expect(timedOut).toBe(1)
    controller.stop()
  })

  it('SlidingWindowAckTracker batches stream chunk ACKs up to server window (capped at 16)', () => {
    const tracker = new SlidingWindowAckTracker(32)
    expect(tracker.getWindowSize()).toBe(16)

    for (let i = 1; i <= 15; i += 1) {
      expect(tracker.recordInboundChunk('shell-1')).toBe(0)
    }
    expect(tracker.recordInboundChunk('shell-1')).toBe(16)
    expect(tracker.recordInboundChunk('shell-1')).toBe(0)
  })

  it('calibrates RTT-compensated per-environment server clock and reassembles multi-part WS frames', async () => {
    recordServerClock('env-clock', {
      requestedAtMs: 1_000,
      receivedAtMs: 1_200, // clamped to [1000, 1200] -> 5100 - 1200 = +3900
      serverTimeMs: 5_100,
    })
    expect(getServerClockOffset('env-clock')).toBe(3_900)
    expect(toServerClock('env-clock', 2_000)).toBe(5_900)

    observeServerTime('env-clock', 12_500, 2_500)
    expect(getServerClockOffset('env-clock')).toBe(10_000)

    const mockWs = new MockWebSocket()
    const auth = new EnvironmentAuthorizationService({
      vault: createMemoryCredentialVault(),
    })
    const prepared: PreparedConnection = {
      environmentId: 'env-ws',
      label: 'WS Host',
      target: { kind: 'Direct', environmentId: 'env-ws', label: 'WS Host', connectionId: 'c1' },
      httpBaseUrl: 'https://host.example.com',
      socketUrl: 'wss://host.example.com/ws/v1',
      httpAuthorization: { kind: 'Bearer', token: 'tok-1' },
    }

    const receivedFrames: Array<Record<string, unknown>> = []
    const session = openEnvironmentRpcSession({
      prepared,
      auth,
      createWebSocket: () => mockWs,
    })
    session.subscribeFrames((f) => receivedFrames.push(f))

    mockWs.open()
    mockWs.receive({
      type: 'hello',
      protocolVersion: 1,
      environmentId: 'env-ws',
      ackWindow: 4,
    })
    const hello = await session.ready
    expect(hello.environmentId).toBe('env-ws')
    receivedFrames.length = 0

    // Multi-part frame reassembly (`partId` + `chunk` + `final`)
    const fullJson = JSON.stringify({ type: 'shell_event', kind: 'cursor', sequence: 42 })
    mockWs.receive({ _tag: 'FramePart', partId: 'f-1', chunk: fullJson.slice(0, 18), final: false })
    expect(receivedFrames).toHaveLength(0)
    mockWs.receive({ _tag: 'FramePart', partId: 'f-1', chunk: fullJson.slice(18), final: true })
    expect(receivedFrames).toEqual([{ type: 'shell_event', kind: 'cursor', sequence: 42 }])

    // Client probe resolves on Pong
    const probePromise = session.probe()
    const lastSent = JSON.parse(mockWs.sent[mockWs.sent.length - 1]!) as { probeId?: string }
    expect(CLIENT_PING_FRAME).toContain('Ping')
    mockWs.receive({ _tag: 'Pong', probeId: lastSent.probeId })
    await probePromise
    session.close()
  })

  it('3-way mobile resume race: 0ms live probe win increments confirmedResumes and cancels 150ms replacement dial', async () => {
    const entry: ConnectionCatalogEntry = {
      target: { kind: 'Direct', environmentId: 'env-mobile', label: 'Studio', connectionId: 'c1' },
      profile: {
        kind: 'DirectProfile',
        connectionId: 'c1',
        environmentId: 'env-mobile',
        label: 'Studio',
        httpBaseUrl: 'https://studio.ts.net',
        wsBaseUrl: 'wss://studio.ts.net',
      },
      enabled: true,
    }

    const prepared: PreparedConnection = {
      environmentId: 'env-mobile',
      label: 'Studio',
      target: entry.target,
      httpBaseUrl: 'https://studio.ts.net',
      socketUrl: 'wss://studio.ts.net/ws/v1',
      httpAuthorization: { kind: 'Bearer', token: 'tok' },
    }

    let probeDelayMs = 30
    let connectCalls = 0

    const makeSession = (delayGetter: () => number): EnvironmentRpcSession => ({
      prepared,
      ready: Promise.resolve({ protocolVersion: 1, environmentId: 'env-mobile' }),
      closed: new Promise(() => {}),
      getInboundFrames: () => 10,
      isAwaitingReply: () => false,
      updateHttpAuthorization: vi.fn(),
      probe: vi.fn(
        () =>
          new Promise<void>((resolve) => {
            setTimeout(resolve, delayGetter())
          }),
      ),
      sendFrame: vi.fn(),
      subscribeFrames: () => () => {},
      onEndpointsReported: () => () => {},
      invokeRpc: vi.fn(async () => ({}) as never),
      fetchAuthorized: vi.fn(async () => new Response('{}', { status: 200 })),
      close: vi.fn(),
    })

    const liveSession = makeSession(() => probeDelayMs)
    const replacementSession = makeSession(() => 10)

    const driver: ConnectionDriver = {
      connect: vi.fn(async (_e, reportProgress): Promise<EnvironmentConnectionLease> => {
        connectCalls += 1
        const chosenSession = connectCalls === 1 ? liveSession : replacementSession
        reportProgress({ stage: 'opening', prepared, session: chosenSession })
        return {
          prepared,
          session: chosenSession,
          cleanup: vi.fn(),
          refusedRouteIds: [],
        }
      }),
      preflight: vi.fn(async (): Promise<RoutePreflight> => 'ready'),
      checkHost: vi.fn(async (): Promise<RouteCheck> => 'answered'),
    }

    const supervisor = new EnvironmentSupervisor({ entry, driver })
    await vi.advanceTimersByTimeAsync(5)
    expect(supervisor.getSession()).toBe(liveSession)
    expect(connectCalls).toBe(1)

    // Case A: Live socket responds in 30ms (< 150ms replacement head-start) -> zero replacement dial!
    const wakeupFast = supervisor.wakeup('application-active-probe')
    await vi.advanceTimersByTimeAsync(40)
    await wakeupFast
    expect(connectCalls).toBe(1)
    expect(supervisor.getSession()).toBe(liveSession)
    expect(supervisor.getState().confirmedResumes).toBe(1)

    // Case B: Half-open TCP socket hangs after sleep (probe takes 10s), replacement dials at 150ms and swaps cleanly with zero flicker!
    probeDelayMs = 10_000
    const wakeupFrozen = supervisor.wakeup('application-active-probe')
    await vi.advanceTimersByTimeAsync(200)
    await wakeupFrozen
    expect(connectCalls).toBe(2)
    expect(supervisor.getSession()).toBe(replacementSession)
    expect(supervisor.getState().phase).toBe('connected')

    supervisor.dispose()
  })
})
